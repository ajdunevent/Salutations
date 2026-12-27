use std::path::Path;

use camel::{prelude::*, subclass::prelude::*};
use edataserver::prelude::*;
use edataserver::{SourceCamel, SourceCredentialsProvider, SourceRegistry};
use glib::subclass::types::ObjectSubclassIsExt;

pub(crate) mod imp {
    use std::sync::OnceLock;

    use super::*;

    #[derive(Default)]
    pub struct Session {
        pub registry: OnceLock<SourceRegistry>,
        pub credentials: OnceLock<SourceCredentialsProvider>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Session {
        const NAME: &'static str = "SalutationsSession";
        type Type = super::Session;
        type ParentType = camel::Session;
    }

    impl ObjectImpl for Session {}

    impl SessionImpl for Session {
        fn add_service(
            &self,
            uid: &str,
            protocol: &str,
            type_: camel::ProviderType,
        ) -> Result<camel::Service, glib::Error> {
            let service = self.parent_add_service(uid, protocol, type_)?;
            let registry = self.registry();
            if let Some(source) = registry.ref_source(uid) {
                // Provider settings live on the source carrying the
                // protocol's Camel extension, which can be an ancestor.
                let settings_source = SourceCamel::extension_name(protocol)
                    .and_then(|ext| registry.find_extension(&source, &ext))
                    .unwrap_or(source);
                settings_source.camel_configure_service(&service);
                settings_source
                    .bind_property("display-name", &service, "display-name")
                    .sync_create()
                    .build();
            }
            Ok(service)
        }

        fn authenticate_sync(
            &self,
            service: &camel::Service,
            mechanism: Option<&str>,
            cancellable: Option<&gio::Cancellable>,
        ) -> Result<(), glib::Error> {
            crate::auth::authenticate_sync(self, service, mechanism, cancellable)
        }

        fn trust_prompt(
            &self,
            service: &camel::Service,
            _certificate: &gio::TlsCertificate,
            errors: gio::TlsCertificateFlags,
        ) -> camel::ffi::CamelCertTrust {
            crate::trust::decide(self.registry(), service, errors)
        }

        fn oauth2_access_token_sync(
            &self,
            service: &camel::Service,
            cancellable: Option<&gio::Cancellable>,
        ) -> Result<(glib::GString, i32), glib::Error> {
            crate::auth::oauth2_access_token_sync(self, service, cancellable)
        }
    }

    impl Session {
        pub fn registry(&self) -> &SourceRegistry {
            self.registry.get().expect("registry is set in Session::new")
        }

        pub fn credentials(&self) -> &SourceCredentialsProvider {
            self.credentials
                .get()
                .expect("credentials provider is set in Session::new")
        }
    }
}

glib::wrapper! {
    /// The one `CamelSession` of the process. It owns every account's
    /// store and transport and resolves their settings and credentials
    /// through the EDS source registry.
    pub struct Session(ObjectSubclass<imp::Session>) @extends camel::Session;
}

// Camel locks its session internally and calls it from worker threads.
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

impl Session {
    pub fn new(registry: &SourceRegistry, data_dir: &Path, cache_dir: &Path) -> Self {
        let session: Self = glib::Object::builder()
            .property("user-data-dir", data_dir.to_string_lossy().as_ref())
            .property("user-cache-dir", cache_dir.to_string_lossy().as_ref())
            .build();
        let imp = session.imp();
        imp.registry
            .set(registry.clone())
            .expect("new session has no registry");
        imp.credentials
            .set(SourceCredentialsProvider::new(registry))
            .expect("new session has no credentials provider");
        crate::downsync::install(&session);
        session
    }

    pub fn registry(&self) -> &SourceRegistry {
        self.imp().registry()
    }

    /// Returns the IMAP store for `account`, creating it on first use.
    pub fn store(&self, account: &crate::Account) -> Result<camel::Store, glib::Error> {
        let session = self.upcast_ref::<camel::Session>();
        let service = match session.ref_service(&account.uid) {
            Some(service) => service,
            None => session.add_service(
                &account.uid,
                &account.backend_name,
                camel::ProviderType::Store,
            )?,
        };
        service.downcast::<camel::Store>().map_err(|_| {
            glib::Error::new(
                camel::ServiceError::Invalid,
                &format!("{} is not a mail store", account.uid),
            )
        })
    }

    /// Connects `store`. Blocks; call from a worker thread.
    pub fn connect(
        &self,
        store: &camel::Store,
        cancellable: Option<&gio::Cancellable>,
    ) -> Result<(), glib::Error> {
        // An IMAPX store can start offline while the session is online;
        // connect_sync() on it then fails with "You must be working online".
        match store.dynamic_cast_ref::<camel::OfflineStore>() {
            Some(offline) => offline.set_online_sync(true, cancellable),
            None => store.connect_sync(cancellable),
        }
    }

    /// Opens INBOX of a connected store whose folder tree has been
    /// fetched. Blocks; call from a worker thread.
    pub fn inbox(
        &self,
        store: &camel::Store,
        cancellable: Option<&gio::Cancellable>,
    ) -> Result<camel::Folder, glib::Error> {
        store
            .folder_sync("INBOX", camel::StoreGetFolderFlags::empty(), cancellable)?
            .ok_or_else(|| glib::Error::new(camel::StoreError::NoFolder, "Account has no INBOX"))
    }

    /// Fetches the folder tree of a connected store. Blocks; call from a
    /// worker thread. Folders such as INBOX cannot be opened on a new
    /// account until this has run once.
    pub fn folders(
        &self,
        store: &camel::Store,
        cancellable: Option<&gio::Cancellable>,
    ) -> Result<Vec<camel::FolderNode>, glib::Error> {
        let flags = camel::StoreGetFolderInfoFlags::RECURSIVE
            | camel::StoreGetFolderInfoFlags::SUBSCRIBED;
        Ok(store
            .folder_info_sync(None, flags, cancellable)?
            .map(|fi| fi.to_nodes())
            .unwrap_or_default())
    }

    /// Connects `store` without the offline store's "go online" step,
    /// which opens every folder for offline sync and, before the folder
    /// list is known, makes IMAPX send a LIST per folder.
    ///
    /// An offline store counts as offline until Camel has checked that its
    /// host is reachable, and IMAPX then refuses to connect; the check is
    /// made first. A store left offline (created while the session was
    /// offline) still goes through set_online().
    pub async fn connect_future(&self, store: &camel::Store) -> Result<(), glib::Error> {
        if store.connection_status() == camel::ServiceConnectionStatus::Connected {
            return Ok(());
        }
        let Some(offline) = store.dynamic_cast_ref::<camel::OfflineStore>() else {
            return store.connect_future(PRIORITY).await;
        };
        if store.is::<camel::NetworkService>() {
            let s = store.clone();
            // The answer is also stored on the service; only that matters.
            let _ = gio::spawn_blocking(move || {
                use glib::translate::ToGlibPtr;
                let Some(net) = s.dynamic_cast_ref::<camel::NetworkService>() else { return };
                let mut error = std::ptr::null_mut();
                unsafe {
                    camel::ffi::camel_network_service_can_reach_sync(
                        net.to_glib_none().0,
                        std::ptr::null_mut(),
                        &mut error,
                    );
                    if !error.is_null() {
                        glib::ffi::g_error_free(error);
                    }
                }
            })
            .await;
        }
        if offline.is_online() {
            store.connect_future(PRIORITY).await
        } else {
            offline.set_online_future(true, PRIORITY).await
        }
    }

    /// Async form of [`Session::folders`]. Without `refresh` the cached tree
    /// is returned with no server traffic. With it, IMAPX lists every folder
    /// with its counts; it does that on any online call without FAST, so
    /// REFRESH alone would not avoid the round trip.
    pub async fn folders_future(
        &self,
        store: &camel::Store,
        refresh: bool,
    ) -> Result<Vec<camel::FolderNode>, glib::Error> {
        // NO_VIRTUAL: Camel otherwise adds its own virtual Trash and Junk
        // beside the server's.
        let mut flags = camel::StoreGetFolderInfoFlags::RECURSIVE
            | camel::StoreGetFolderInfoFlags::SUBSCRIBED
            | camel::StoreGetFolderInfoFlags::NO_VIRTUAL;
        flags |= if refresh {
            camel::StoreGetFolderInfoFlags::REFRESH
        } else {
            camel::StoreGetFolderInfoFlags::FAST
        };
        let mut nodes = store.folder_info_future(None, flags, PRIORITY).await?.map(|fi| fi.to_nodes()).unwrap_or_default();
        if let Some(uid) = store.uid() {
            crate::hidden::mark(&uid, &mut nodes, refresh);
        }
        Ok(nodes)
    }

    /// Which folders the server marks as Sent, Drafts, Archive, Junk, and
    /// Trash (RFC 6154 SPECIAL-USE, else well-known names). Camel's folder
    /// info carries no type for these on IMAP, only for INBOX.
    pub async fn special_folders(&self, store: &camel::Store) -> Result<SpecialFolders, glib::Error> {
        let store = store.clone();
        let setup = gio::spawn_blocking(move || store.initial_setup_sync(None::<&gio::Cancellable>))
            .await
            .map_err(|_| glib::Error::new(gio::IOErrorEnum::Failed, "Folder setup thread panicked"))??;
        let get = |key: &str| setup.get(key).map(|v| folder_path(v));
        Ok(SpecialFolders {
            sent: get("Submission:Mail Submission:sent-folder:f"),
            drafts: get("Submission:Mail Composition:drafts-folder:f"),
            archive: get("Account:Mail Account:archive-folder:f"),
            junk: get("Backend:Imapx Backend:real-junk-path:s"),
            trash: get("Backend:Imapx Backend:real-trash-path:s"),
            chosen: 0,
            detected: Default::default(),
        })
    }

    /// Opens a folder by full name. INBOX must be opened through this,
    /// never `camel_store_get_inbox_folder_sync()` (see data/DEVELOPMENT.md).
    pub async fn folder_future(
        &self,
        store: &camel::Store,
        full_name: &str,
    ) -> Result<camel::Folder, glib::Error> {
        store
            .folder_future(full_name, camel::StoreGetFolderFlags::empty(), PRIORITY)
            .await?
            .ok_or_else(|| {
                glib::Error::new(camel::StoreError::NoFolder, &format!("No folder {full_name}"))
            })
    }
}

const PRIORITY: i32 = glib::ffi::G_PRIORITY_DEFAULT;

/// Gmail's Sent folder in `nodes`, by its name in any language, when
/// Camel names none: Camel leaves it out for Gmail, which files sent
/// messages itself (see [`crate::Account::is_gmail`]). A folder
/// that has another role is passed over: a few translations are wrong, and
/// one names Trash.
pub fn gmail_sent(nodes: &[camel::FolderNode], special: &SpecialFolders) -> Option<String> {
    fn walk<'a>(nodes: &'a [camel::FolderNode], out: &mut Vec<&'a str>) {
        for n in nodes {
            out.push(&n.full_name);
            walk(&n.children, out);
        }
    }
    let mut names = Vec::new();
    walk(nodes, &mut names);
    let taken = [&special.drafts, &special.trash, &special.junk, &special.archive];
    names
        .into_iter()
        .filter(|n| crate::gmail_names::SENT.contains(n))
        .find(|n| !taken.iter().any(|t| t.as_deref() == Some(*n)))
        .map(str::to_string)
}

/// A special-use folder's role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Sent,
    Drafts,
    Archive,
    Junk,
    Trash,
}

impl Role {
    pub const ALL: [Role; 5] = [Role::Sent, Role::Drafts, Role::Archive, Role::Junk, Role::Trash];

    fn bit(self) -> u32 {
        1 << self as u32
    }

    pub fn label(self) -> &'static str {
        match self {
            Role::Sent => "Sent",
            Role::Drafts => "Drafts",
            Role::Archive => "Archive",
            Role::Junk => "Junk",
            Role::Trash => "Trash",
        }
    }
}

/// Full names of the account's special-use folders.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpecialFolders {
    pub sent: Option<String>,
    pub drafts: Option<String>,
    pub archive: Option<String>,
    pub junk: Option<String>,
    pub trash: Option<String>,
    /// Roles (bits of [`Role`]) the user chose; the server's answer does
    /// not replace them.
    pub chosen: u32,
    /// Each role's folder as the server and Salutations' own checks give
    /// it, before the user's choices, indexed by [`Role`]: what
    /// "Automatic" means.
    pub detected: [Option<String>; 5],
}

fn special_path() -> std::path::PathBuf {
    crate::data_dir().join("special-folders.ini")
}

fn roles_path() -> std::path::PathBuf {
    glib::user_config_dir().join("salutations").join("folder-roles.ini")
}

impl SpecialFolders {
    /// In [`Role`]'s order.
    const KEYS: [&'static str; 5] = ["sent", "drafts", "archive", "junk", "trash"];

    fn fields(&mut self) -> [&mut Option<String>; 5] {
        [&mut self.sent, &mut self.drafts, &mut self.archive, &mut self.junk, &mut self.trash]
    }

    /// The server's answer, keeping the folders the user chose.
    pub fn merged(mut self, saved: Option<&SpecialFolders>) -> SpecialFolders {
        self.detected = Role::ALL.map(|r| self.get(r).map(str::to_string));
        if let Some(saved) = saved {
            for role in Role::ALL {
                if saved.chosen & role.bit() != 0 {
                    self.set(role, saved.get(role).map(str::to_string));
                }
            }
        }
        self
    }

    pub fn get(&self, role: Role) -> Option<&str> {
        match role {
            Role::Sent => self.sent.as_deref(),
            Role::Drafts => self.drafts.as_deref(),
            Role::Archive => self.archive.as_deref(),
            Role::Junk => self.junk.as_deref(),
            Role::Trash => self.trash.as_deref(),
        }
    }

    /// Gives `role` to `folder` (None: no folder), as the user's choice.
    pub fn set(&mut self, role: Role, folder: Option<String>) {
        *self.field(role) = folder;
        self.chosen |= role.bit();
    }

    /// The role `folder` has, if any.
    pub fn role_of(&self, folder: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| self.get(*r).is_some_and(|f| f.eq_ignore_ascii_case(folder)))
    }

    /// The role detection gives `folder`, if any.
    pub fn detected_role_of(&self, folder: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| self.detected[*r as usize].as_deref().is_some_and(|f| f.eq_ignore_ascii_case(folder)))
    }

    /// The roles whose choice concerns `folder`: chosen for it, or taken
    /// from it when detection gives it to `folder`.
    fn chosen_about(&self, folder: &str) -> Vec<Role> {
        let is = |f: Option<&str>| f.is_some_and(|f| f.eq_ignore_ascii_case(folder));
        Role::ALL
            .into_iter()
            .filter(|r| self.chosen & r.bit() != 0 && (is(self.get(*r)) || is(self.detected[*r as usize].as_deref())))
            .collect()
    }

    /// Whether `folder`'s role is the user's choice.
    pub fn is_chosen(&self, folder: &str) -> bool {
        !self.chosen_about(folder).is_empty()
    }

    /// Gives `folder` back to detection: each choice concerning it is
    /// dropped, and its role takes detection's folder, which may take the
    /// role from a folder the user chose.
    pub fn automatic(&mut self, folder: &str) {
        for role in self.chosen_about(folder) {
            self.chosen &= !role.bit();
            let detected = self.detected[role as usize].clone();
            *self.field(role) = detected;
        }
    }

    fn field(&mut self, role: Role) -> &mut Option<String> {
        match role {
            Role::Sent => &mut self.sent,
            Role::Drafts => &mut self.drafts,
            Role::Archive => &mut self.archive,
            Role::Junk => &mut self.junk,
            Role::Trash => &mut self.trash,
        }
    }

    /// Follows a folder renamed or moved from `old` to `new`.
    pub fn renamed(&mut self, old: &str, new: &str) {
        let follow = |field: &mut Option<String>| {
            if let Some(p) = field.as_deref().and_then(|f| crate::renamed_path(f, old, new)) {
                *field = Some(p);
            }
        };
        self.fields().into_iter().for_each(follow);
        self.detected.iter_mut().for_each(follow);
    }

    /// The folders saved for `account_uid` by an earlier session, so the
    /// tree can be ordered and given icons before the server answers. Roles
    /// the user chose are in the config folder, the rest in the data folder.
    pub fn load(account_uid: &str) -> Option<SpecialFolders> {
        let kf = glib::KeyFile::new();
        let saved = kf.load_from_file(special_path(), glib::KeyFileFlags::NONE).is_ok() && kf.has_group(account_uid);
        let roles = glib::KeyFile::new();
        let _ = roles.load_from_file(roles_path(), glib::KeyFileFlags::NONE);
        if !saved && !roles.has_group(account_uid) {
            return None;
        }
        let mut s = SpecialFolders::default();
        if saved {
            for (key, field) in Self::KEYS.iter().zip(s.fields()) {
                *field = kf.string(account_uid, key).ok().map(|v| v.to_string()).filter(|v| !v.is_empty());
            }
            for role in Role::ALL {
                let key = format!("detected-{}", Self::KEYS[role as usize]);
                s.detected[role as usize] = kf.string(account_uid, &key).ok().map(|v| v.to_string()).filter(|v| !v.is_empty());
            }
        }
        if roles.has_group(account_uid) {
            for role in Role::ALL {
                if let Ok(v) = roles.string(account_uid, Self::KEYS[role as usize]) {
                    s.chosen |= role.bit();
                    s.set(role, Some(v.to_string()).filter(|v| !v.is_empty()));
                }
            }
        } else {
            // Up to 0.9, choices were kept with the detected folders.
            s.chosen = kf.integer(account_uid, "chosen").map(|v| v as u32).unwrap_or(0);
            if kf.boolean(account_uid, "archive-chosen").unwrap_or(false) {
                s.chosen |= Role::Archive.bit();
            }
            if s.chosen != 0 {
                let _ = s.save_roles(account_uid);
            }
        }
        Some(s)
    }

    pub fn save(&self, account_uid: &str) -> Result<(), glib::Error> {
        self.save_roles(account_uid)?;
        let kf = glib::KeyFile::new();
        let path = special_path();
        let _ = kf.load_from_file(&path, glib::KeyFileFlags::KEEP_COMMENTS);
        let mut s = self.clone();
        for (key, field) in Self::KEYS.iter().zip(s.fields()) {
            kf.set_string(account_uid, key, field.as_deref().unwrap_or(""));
        }
        for role in Role::ALL {
            let key = format!("detected-{}", Self::KEYS[role as usize]);
            kf.set_string(account_uid, &key, self.detected[role as usize].as_deref().unwrap_or(""));
        }
        let _ = kf.remove_key(account_uid, "chosen");
        let _ = kf.remove_key(account_uid, "archive-chosen");
        crate::stored::stamp(&kf);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        kf.save_to_file(&path)
    }

    /// The roles the user chose, an empty value for one chosen as None.
    fn save_roles(&self, account_uid: &str) -> Result<(), glib::Error> {
        let kf = glib::KeyFile::new();
        let path = roles_path();
        let _ = kf.load_from_file(&path, glib::KeyFileFlags::KEEP_COMMENTS);
        let _ = kf.remove_group(account_uid);
        for role in Role::ALL {
            if self.chosen & role.bit() != 0 {
                kf.set_string(account_uid, Self::KEYS[role as usize], self.get(role).unwrap_or(""));
            }
        }
        crate::stored::stamp(&kf);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        kf.save_to_file(&path)
    }
}

/// Setup values of type `f` are `folder://ACCOUNT-UID/escaped/path`; type
/// `s` values are plain paths.
fn folder_path(value: &str) -> String {
    let Some(rest) = value.strip_prefix("folder://") else {
        return value.to_string();
    };
    let path = rest.split_once('/').map_or("", |(_, p)| p);
    glib::uri_unescape_string(path, None::<&str>)
        .map(|s| s.to_string())
        .unwrap_or_else(|| path.to_string())
}

#[cfg(test)]
mod gmail_tests {
    use super::*;

    fn folder(full_name: &str, children: Vec<camel::FolderNode>) -> camel::FolderNode {
        camel::FolderNode {
            full_name: full_name.to_string(),
            display_name: full_name.rsplit('/').next().unwrap_or_default().to_string(),
            flags: camel::FolderInfoFlags::empty(),
            unread: 0,
            total: 0,
            children,
        }
    }

    fn gmail(names: &[&str]) -> Vec<camel::FolderNode> {
        let children = names.iter().map(|n| folder(n, Vec::new())).collect();
        vec![folder("INBOX", Vec::new()), folder("[Gmail]", children)]
    }

    #[test]
    fn finds_gmail_sent_in_any_language() {
        let none = SpecialFolders::default();
        let english = gmail(&["[Gmail]/Drafts", "[Gmail]/Sent Mail", "[Gmail]/Trash"]);
        assert_eq!(gmail_sent(&english, &none).as_deref(), Some("[Gmail]/Sent Mail"));
        let german = gmail(&["[Google Mail]/Entwürfe", "[Google Mail]/Gesendet"]);
        assert_eq!(gmail_sent(&german, &none).as_deref(), Some("[Google Mail]/Gesendet"));
        // A label the user made is not Sent.
        assert_eq!(gmail_sent(&[folder("Sent Mail", Vec::new())], &none), None);
        // The Nepali translation names Trash; a folder with a role is
        // passed over.
        let nepali = gmail(&["[Gmail]/रद्दीटोकरी"]);
        let trash = SpecialFolders { trash: Some("[Gmail]/रद्दीटोकरी".into()), ..Default::default() };
        assert_eq!(gmail_sent(&nepali, &trash), None);
    }
}

#[cfg(test)]
mod automatic_tests {
    use super::*;

    fn detected() -> SpecialFolders {
        SpecialFolders { sent: Some("Sent Mail".into()), trash: Some("Trash".into()), ..Default::default() }
    }

    #[test]
    fn none_chosen_then_automatic() {
        // "None" chosen for Sent Mail, then detection gives it Sent.
        let mut saved = SpecialFolders::default();
        saved.set(Role::Sent, None);
        let mut s = detected().merged(Some(&saved));
        assert_eq!(s.sent, None);
        assert!(s.is_chosen("Sent Mail"));
        assert_eq!(s.detected_role_of("Sent Mail"), Some(Role::Sent));
        assert!(!s.is_chosen("Trash"));
        s.automatic("Sent Mail");
        assert_eq!(s.sent.as_deref(), Some("Sent Mail"));
        assert!(!s.is_chosen("Sent Mail"));
    }

    #[test]
    fn automatic_takes_the_role_back() {
        // Sent chosen for another folder: Sent Mail shows None, and
        // Automatic on it gives Sent back, taking it from Outbox.
        let mut saved = SpecialFolders::default();
        saved.set(Role::Sent, Some("Outbox".into()));
        let mut s = detected().merged(Some(&saved));
        assert_eq!(s.role_of("Sent Mail"), None);
        assert!(s.is_chosen("Sent Mail") && s.is_chosen("Outbox"));
        s.automatic("Sent Mail");
        assert_eq!(s.sent.as_deref(), Some("Sent Mail"));
        assert!(!s.is_chosen("Outbox"));
        // A folder no choice concerns is left alone.
        let before = s.clone();
        s.automatic("Receipts");
        assert_eq!(s, before);
    }
}
