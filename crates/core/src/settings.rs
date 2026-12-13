//! App preferences in `~/.config/salutations/settings.ini`.

use std::path::PathBuf;
use std::sync::Mutex;

use crate::offline::{Download, Refresh, TimeUnit, Window};

const READ: &str = "read";
const REMOTE: &str = "remote-content";
const ACCOUNTS: &str = "accounts";
const WINDOW: &str = "window";
const BACKGROUND: &str = "background";
const NOTIFY: &str = "notifications";
const VIEW: &str = "view";
const AVATARS: &str = "avatars";
const CRYPTO: &str = "encryption";
const MAIL_APP: &str = "default-mail-app";
const UNIFIED: &str = "unified-inbox";
/// Followed by the account UID: one group per account.
const COMPOSE: &str = "compose:";
/// Followed by the account UID.
const SYNC: &str = "sync:";
/// Followed by the account UID.
const FOLDERS: &str = "folders:";
/// The account's own row among the collapsed sidebar rows; no folder has
/// this name.
pub const COLLAPSED_ACCOUNT: &str = "/";

/// How an account checks and downloads, besides what its EDS source keeps.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SyncPrefs {
    /// On metered connections; None is the same as otherwise.
    pub metered_refresh: Option<Refresh>,
    pub metered_download: Option<Download>,
    /// "Download From" is Never. The source's window is kept for when it
    /// is set again.
    pub never_download: bool,
    /// Nothing automatic happens while Power Saver is on.
    pub pause_power_save: bool,
}

fn refresh_key(r: Refresh) -> String {
    match r {
        Refresh::Minutes(m) => m.to_string(),
        Refresh::Never => "never".into(),
    }
}

fn refresh_from_key(k: &str) -> Option<Refresh> {
    if k == "never" { Some(Refresh::Never) } else { k.parse().ok().filter(|m| *m > 0).map(Refresh::Minutes) }
}

fn download_key(d: Download) -> String {
    match d {
        Download::Never => "never".into(),
        Download::Within(Window::AllTime) => "all".into(),
        Download::Within(Window::Last(unit, n)) => {
            let u = match unit {
                TimeUnit::Days => "d",
                TimeUnit::Weeks => "w",
                TimeUnit::Months => "m",
                TimeUnit::Years => "y",
            };
            format!("{n}{u}")
        }
    }
}

fn download_from_key(k: &str) -> Option<Download> {
    match k {
        "never" => return Some(Download::Never),
        "all" => return Some(Download::Within(Window::AllTime)),
        _ => {}
    }
    let (n, u) = k.split_at(k.len().checked_sub(1)?);
    let unit = match u {
        "d" => TimeUnit::Days,
        "w" => TimeUnit::Weeks,
        "m" => TimeUnit::Months,
        "y" => TimeUnit::Years,
        _ => return None,
    };
    n.parse().ok().filter(|n| *n > 0).map(|n| Download::Within(Window::Last(unit, n)))
}

/// How an account's new messages start.
#[derive(Debug, Clone, PartialEq)]
pub struct ComposePrefs {
    pub format: crate::compose::Format,
    pub signature: String,
    /// The signature for rich text, as HTML; empty uses `signature`.
    pub signature_html: String,
    pub include_signature: bool,
    /// The signature goes above the quoted message instead of at the end.
    pub signature_above: bool,
    /// Fingerprint of the OpenPGP key that signs; None turns signing,
    /// encryption, and key sharing off for the account.
    pub signing_key: Option<String>,
    /// New messages and forwards start with Sign & Encrypt.
    pub encrypt_new: bool,
    /// Replies to encrypted messages start with Sign & Encrypt.
    pub encrypt_replies: bool,
    /// Send the public key in an Autocrypt header.
    pub autocrypt: bool,
    /// Also attach the public key; only while `autocrypt` is on.
    pub attach_key: AttachKey,
    /// Days before the signing key expires to start reminding; 0 is never.
    pub expiry_warning_days: u32,
    /// The signing key's expiry not to remind about again, from
    /// [`ComposePrefs::expiry_tag`]; at most one.
    pub quiet_expiries: Vec<String>,
    /// The last reminder: the key's fingerprint and the day, as
    /// "FINGERPRINT@YYYY-MM-DD".
    pub expiry_reminded: String,
}

impl ComposePrefs {
    /// `fingerprint` expiring at `until`; a later expiry is a new tag, so
    /// reminders return once the key is extended.
    pub fn expiry_tag(fingerprint: &str, until: i64) -> String {
        format!("{fingerprint}@{until}")
    }

    /// Reminders about `fingerprint` expiring at `until` were turned off.
    pub fn quiets(&self, fingerprint: &str, until: i64) -> bool {
        let tag = Self::expiry_tag(fingerprint, until);
        self.quiet_expiries.iter().any(|t| t.eq_ignore_ascii_case(&tag))
    }
}

impl Default for ComposePrefs {
    fn default() -> Self {
        Self {
            format: crate::compose::Format::Markdown,
            signature: String::new(),
            signature_html: String::new(),
            include_signature: true,
            signature_above: false,
            signing_key: None,
            encrypt_new: false,
            encrypt_replies: true,
            autocrypt: true,
            attach_key: AttachKey::Never,
            expiry_warning_days: 30,
            quiet_expiries: Vec::new(),
            expiry_reminded: String::new(),
        }
    }
}

/// When the public key is attached to messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachKey {
    Always,
    WhenProtected,
    Never,
}

/// What to do with keys that trusted messages carry for their senders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportKeys {
    Always,
    Prompt,
    Never,
}

macro_rules! keyed {
    ($t:ty, $($v:ident => $k:literal),*) => {
        impl $t {
            pub fn key(self) -> &'static str {
                match self { $(Self::$v => $k),* }
            }
            pub fn from_key(k: &str) -> Option<Self> {
                match k { $($k => Some(Self::$v),)* _ => None }
            }
        }
    };
}
keyed!(AttachKey, Always => "always", WhenProtected => "when-protected", Never => "never");
keyed!(ImportKeys, Always => "always", Prompt => "prompt", Never => "never");

/// The keyservers recipients' keys are looked up on, in order. Both
/// publish an address only after its owner confirms it.
pub const DEFAULT_KEYSERVERS: [&str; 2] = ["hkps://keys.openpgp.org", "hkps://keys.mailvelope.com"];

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Mark a message read after it has been shown for `mark_read_delay`.
    pub mark_read: bool,
    /// Seconds; 0 marks it read as soon as it is shown.
    pub mark_read_delay: u32,
    /// With `mark_read`: instead of after a delay, when a reply to or
    /// forward of the message is sent.
    pub read_on_response: bool,
    /// Plain-text mail in the monospace font instead of the interface font.
    pub plain_monospace: bool,
    /// Markdown's formatting marks show everywhere in the composer instead
    /// of around the cursor.
    pub show_markdown_marks: bool,
    /// Ask before opening any link. Links whose text names another site
    /// ask regardless.
    pub confirm_links: bool,
    /// The link dialog's "Remove site tracking" choice, kept from its last
    /// use. Also applies when links open without asking.
    pub remove_tracking: bool,
    /// Lowercased From addresses whose remote content always loads.
    pub remote_senders: Vec<String>,
    /// Lowercased domains whose remote content always loads.
    pub remote_domains: Vec<String>,
    /// Allowed remote content is fetched without known tracking parameters
    /// and parameters carrying the account's address.
    pub remote_strip: bool,
    /// Account UIDs in the order the user set; accounts not listed follow,
    /// by name.
    pub account_order: Vec<String>,
    /// The account for `mailto:` links and other messages started outside
    /// a folder; None or a missing account means the first.
    pub default_account: Option<String>,
    /// The first run's note about the default mail app was shown.
    pub default_app_asked: bool,
    /// The widest the message list may be, in sp, once the user has
    /// dragged its edge.
    pub list_width: Option<f64>,
    /// In wide windows the message goes below the list rather than beside
    /// it; narrow windows show one pane either way.
    pub message_below: bool,
    /// The message view shows two lines of headers; the user's last choice.
    pub compact_headers: bool,
    /// Messages moved to Trash or Junk are marked read first.
    pub read_on_delete: bool,
    pub read_on_junk: bool,
    /// Opt-in avatar sources; each sends requests about senders.
    pub avatar_bimi: bool,
    pub avatar_libravatar: bool,
    pub avatar_gravatar: bool,
    /// The list's height in px when the message is below it, once the
    /// user has dragged the divider.
    pub list_height: Option<i32>,
    /// Closing the window keeps Salutations running.
    pub run_in_background: bool,
    /// Start hidden at login; needs `run_in_background`.
    pub autostart: bool,
    /// Account UIDs whose notifications make no sound.
    pub silent_accounts: Vec<String>,
    /// New messages shown as notifications of their own per account; more
    /// are combined into one. None shows every message on its own; 0
    /// always combines.
    pub notification_limit: Option<u32>,
    /// The Unified Inbox is shown, with two or more accounts in it.
    pub unified_inbox: bool,
    /// Account UIDs left out of the Unified Inbox.
    pub unified_excluded: Vec<String>,
    /// The message list's sort menu, for every folder.
    pub newest_first: bool,
    pub threaded: bool,
    /// Per account UID.
    pub compose: std::collections::BTreeMap<String, ComposePrefs>,
    /// Per account UID.
    pub sync: std::collections::BTreeMap<String, SyncPrefs>,
    /// Per account, the folders new mail is notified for; absent means
    /// INBOX only.
    pub notify_folders: std::collections::BTreeMap<String, Vec<String>>,
    /// Per account, the sidebar rows the user collapsed: folders by full
    /// name, and [`COLLAPSED_ACCOUNT`] for the account's own row.
    pub collapsed: std::collections::BTreeMap<String, Vec<String>>,
    /// Fastmail accounts organized by labels rather than folders, by UID.
    pub organized_by_labels: Vec<String>,
    /// The label filter bar is shown.
    pub label_bar: bool,
    pub import_keys: ImportKeys,
    /// Tried in order after the recipient's WKD; empty for WKD alone.
    pub keyservers: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mark_read: true,
            mark_read_delay: 2,
            read_on_response: false,
            plain_monospace: false,
            show_markdown_marks: false,
            confirm_links: true,
            remove_tracking: true,
            remote_senders: Vec::new(),
            remote_domains: Vec::new(),
            remote_strip: false,
            account_order: Vec::new(),
            default_account: None,
            default_app_asked: false,
            list_width: None,
            message_below: false,
            compact_headers: false,
            read_on_delete: true,
            read_on_junk: true,
            avatar_bimi: false,
            avatar_libravatar: false,
            avatar_gravatar: false,
            list_height: None,
            run_in_background: false,
            autostart: false,
            silent_accounts: Vec::new(),
            notification_limit: Some(4),
            unified_inbox: false,
            unified_excluded: Vec::new(),
            newest_first: true,
            threaded: true,
            compose: Default::default(),
            sync: Default::default(),
            notify_folders: Default::default(),
            collapsed: Default::default(),
            organized_by_labels: Vec::new(),
            label_bar: false,
            import_keys: ImportKeys::Prompt,
            keyservers: DEFAULT_KEYSERVERS.map(String::from).to_vec(),
        }
    }
}

pub fn path() -> PathBuf {
    glib::user_config_dir().join("salutations").join("settings.ini")
}

static CURRENT: Mutex<Option<Settings>> = Mutex::new(None);

impl Settings {
    /// The settings as last loaded or saved in this process.
    /// Reads the file again on the next `get`, after another process
    /// changed it.
    pub fn reload() {
        *CURRENT.lock().unwrap() = None;
    }

    pub fn get() -> Settings {
        let mut cur = CURRENT.lock().unwrap();
        cur.get_or_insert_with(Self::load).clone()
    }

    fn load() -> Settings {
        let mut s = Settings::default();
        let kf = glib::KeyFile::new();
        if kf.load_from_file(path(), glib::KeyFileFlags::NONE).is_err() {
            return s;
        }
        if let Ok(v) = kf.boolean(READ, "mark-read") {
            s.mark_read = v;
        }
        if let Ok(v) = kf.integer(READ, "delay") {
            s.mark_read_delay = v.clamp(0, 86_400) as u32;
        }
        s.read_on_response = kf.boolean(READ, "on-response").unwrap_or(false);
        if let Ok(v) = kf.boolean(READ, "plain-monospace") {
            s.plain_monospace = v;
        }
        if let Ok(v) = kf.boolean(READ, "confirm-links") {
            s.confirm_links = v;
        }
        if let Ok(v) = kf.boolean(READ, "remove-tracking") {
            s.remove_tracking = v;
        }
        let list = |key: &str| {
            kf.string_list(REMOTE, key)
                .map(|l| {
                    l.iter()
                        .map(|v| v.to_ascii_lowercase())
                        .filter(|v| !v.is_empty())
                        .collect()
                })
                .unwrap_or_default()
        };
        s.remote_senders = list("senders");
        s.remote_domains = list("domains");
        s.remote_strip = kf.boolean(REMOTE, "strip-tracking").unwrap_or(false);
        s.account_order = kf
            .string_list(ACCOUNTS, "order")
            .map(|l| l.iter().map(|v| v.to_string()).filter(|v| !v.is_empty()).collect())
            .unwrap_or_default();
        s.default_account = kf.string(ACCOUNTS, "default").ok().map(|v| v.to_string()).filter(|v| !v.is_empty());
        s.default_app_asked = kf.boolean(MAIL_APP, "asked").unwrap_or(false);
        s.run_in_background = kf.boolean(BACKGROUND, "run").unwrap_or(false);
        s.autostart = kf.boolean(BACKGROUND, "autostart").unwrap_or(false);
        s.silent_accounts = kf
            .string_list(NOTIFY, "silent")
            .map(|l| l.iter().map(|v| v.to_string()).filter(|v| !v.is_empty()).collect())
            .unwrap_or_default();
        // -1 means no limit.
        if let Ok(n) = kf.integer(NOTIFY, "limit") {
            s.notification_limit = u32::try_from(n).ok();
        }
        s.unified_inbox = kf.boolean(UNIFIED, "enabled").unwrap_or(false);
        s.unified_excluded = kf
            .string_list(UNIFIED, "excluded")
            .map(|l| l.iter().map(|v| v.to_string()).filter(|v| !v.is_empty()).collect())
            .unwrap_or_default();
        s.newest_first = kf.boolean(VIEW, "newest-first").unwrap_or(true);
        s.show_markdown_marks = kf.boolean(VIEW, "markdown-marks").unwrap_or(false);
        s.threaded = kf.boolean(VIEW, "threaded").unwrap_or(true);
        s.label_bar = kf.boolean(VIEW, "label-bar").unwrap_or(false);
        s.list_width = kf.double(WINDOW, "list-width").ok().filter(|w| w.is_finite() && *w > 0.0);
        s.message_below = kf.boolean(VIEW, "message-below").unwrap_or(false);
        s.compact_headers = kf.boolean(VIEW, "compact-headers").unwrap_or(false);
        s.read_on_delete = kf.boolean(READ, "on-delete").unwrap_or(true);
        s.read_on_junk = kf.boolean(READ, "on-junk").unwrap_or(true);
        s.avatar_bimi = kf.boolean(AVATARS, "bimi").unwrap_or(false);
        s.avatar_libravatar = kf.boolean(AVATARS, "libravatar").unwrap_or(false);
        s.avatar_gravatar = kf.boolean(AVATARS, "gravatar").unwrap_or(false);
        s.list_height = kf.integer(WINDOW, "list-height").ok().filter(|h| *h > 0);
        for group in kf.groups().iter() {
            let Some(uid) = group.strip_prefix(SYNC).filter(|u| !u.is_empty()) else { continue };
            let prefs = SyncPrefs {
                metered_refresh: kf.string(group, "metered-refresh").ok().and_then(|k| refresh_from_key(&k)),
                metered_download: kf.string(group, "metered-download").ok().and_then(|k| download_from_key(&k)),
                never_download: kf.boolean(group, "never-download").unwrap_or(false),
                pause_power_save: kf.boolean(group, "pause-power-save").unwrap_or(false),
            };
            s.sync.insert(uid.to_string(), prefs);
        }
        for group in kf.groups().iter() {
            let Some(uid) = group.strip_prefix(FOLDERS).filter(|u| !u.is_empty()) else { continue };
            if let Ok(list) = kf.string_list(group, "notify") {
                s.notify_folders.insert(uid.to_string(), list.iter().map(|f| f.to_string()).collect());
            }
            if let Ok(list) = kf.string_list(group, "collapsed") {
                s.collapsed.insert(uid.to_string(), list.iter().map(|f| f.to_string()).collect());
            }
            if kf.string(group, "organize").is_ok_and(|v| v == "labels") {
                s.organized_by_labels.push(uid.to_string());
            }
        }
        for group in kf.groups().iter() {
            let Some(uid) = group.strip_prefix(COMPOSE).filter(|u| !u.is_empty()) else { continue };
            let d = ComposePrefs::default();
            let prefs = ComposePrefs {
                format: kf
                    .string(group, "format")
                    .ok()
                    .and_then(|f| crate::compose::Format::from_key(&f))
                    .unwrap_or(d.format),
                signature: kf.string(group, "signature").map(|s| s.to_string()).unwrap_or_default(),
                signature_html: kf.string(group, "signature-html").map(|s| s.to_string()).unwrap_or_default(),
                include_signature: kf.boolean(group, "include-signature").unwrap_or(d.include_signature),
                signature_above: kf.boolean(group, "signature-above").unwrap_or(d.signature_above),
                signing_key: kf.string(group, "signing-key").ok().map(|s| s.to_string()).filter(|s| !s.is_empty()),
                // Before the two switches: "encrypt" was always, on-reply, or never.
                encrypt_new: kf
                    .boolean(group, "encrypt-new")
                    .unwrap_or_else(|_| kf.string(group, "encrypt").is_ok_and(|v| v == "always")),
                encrypt_replies: kf
                    .boolean(group, "encrypt-replies")
                    .unwrap_or_else(|_| kf.string(group, "encrypt").map_or(d.encrypt_replies, |v| v != "never")),
                autocrypt: kf.boolean(group, "autocrypt").unwrap_or(d.autocrypt),
                attach_key: kf.string(group, "attach-key").ok().and_then(|s| AttachKey::from_key(&s)).unwrap_or(d.attach_key),
                expiry_warning_days: kf
                    .integer(group, "expiry-warning-days")
                    .ok()
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(d.expiry_warning_days),
                quiet_expiries: kf
                    .string_list(group, "quiet-expiries")
                    .map(|l| l.iter().map(|s| s.to_string()).filter(|s| !s.is_empty()).collect())
                    .unwrap_or_default(),
                expiry_reminded: kf.string(group, "expiry-reminded").map(|s| s.to_string()).unwrap_or_default(),
            };
            s.compose.insert(uid.to_string(), prefs);
        }
        if let Some(v) = kf.string(CRYPTO, "import-keys").ok().and_then(|s| ImportKeys::from_key(&s)) {
            s.import_keys = v;
        }
        if let Some(list) = keyservers_from(&kf) {
            s.keyservers = list;
        }
        s
    }

    pub fn save(&self) -> Result<(), glib::Error> {
        let kf = glib::KeyFile::new();
        kf.set_boolean(READ, "mark-read", self.mark_read);
        kf.set_integer(READ, "delay", self.mark_read_delay as i32);
        kf.set_boolean(READ, "on-response", self.read_on_response);
        kf.set_boolean(READ, "plain-monospace", self.plain_monospace);
        kf.set_boolean(READ, "confirm-links", self.confirm_links);
        kf.set_boolean(READ, "remove-tracking", self.remove_tracking);
        // GKeyFile's list format: items separated by ";", read back with
        // string_list().
        kf.set_string(REMOTE, "senders", &self.remote_senders.join(";"));
        kf.set_string(REMOTE, "domains", &self.remote_domains.join(";"));
        kf.set_boolean(REMOTE, "strip-tracking", self.remote_strip);
        kf.set_string(ACCOUNTS, "order", &self.account_order.join(";"));
        kf.set_string(ACCOUNTS, "default", self.default_account.as_deref().unwrap_or(""));
        kf.set_boolean(MAIL_APP, "asked", self.default_app_asked);
        kf.set_boolean(UNIFIED, "enabled", self.unified_inbox);
        kf.set_string(UNIFIED, "excluded", &self.unified_excluded.join(";"));
        kf.set_boolean(VIEW, "newest-first", self.newest_first);
        kf.set_boolean(VIEW, "markdown-marks", self.show_markdown_marks);
        kf.set_boolean(VIEW, "threaded", self.threaded);
        kf.set_boolean(VIEW, "label-bar", self.label_bar);
        kf.set_boolean(BACKGROUND, "run", self.run_in_background);
        kf.set_boolean(BACKGROUND, "autostart", self.autostart);
        kf.set_string(NOTIFY, "silent", &self.silent_accounts.join(";"));
        kf.set_integer(NOTIFY, "limit", self.notification_limit.map_or(-1, |n| n.min(i32::MAX as u32) as i32));
        if let Some(w) = self.list_width {
            kf.set_double(WINDOW, "list-width", w);
        }
        kf.set_boolean(VIEW, "message-below", self.message_below);
        kf.set_boolean(VIEW, "compact-headers", self.compact_headers);
        kf.set_boolean(READ, "on-delete", self.read_on_delete);
        kf.set_boolean(READ, "on-junk", self.read_on_junk);
        kf.set_boolean(AVATARS, "bimi", self.avatar_bimi);
        kf.set_boolean(AVATARS, "libravatar", self.avatar_libravatar);
        kf.set_boolean(AVATARS, "gravatar", self.avatar_gravatar);
        if let Some(h) = self.list_height {
            kf.set_integer(WINDOW, "list-height", h);
        }
        for (uid, p) in &self.compose {
            let group = format!("{COMPOSE}{uid}");
            kf.set_string(&group, "format", p.format.key());
            kf.set_string(&group, "signature", &p.signature);
            kf.set_string(&group, "signature-html", &p.signature_html);
            kf.set_boolean(&group, "include-signature", p.include_signature);
            kf.set_boolean(&group, "signature-above", p.signature_above);
            kf.set_string(&group, "signing-key", p.signing_key.as_deref().unwrap_or(""));
            kf.set_boolean(&group, "encrypt-new", p.encrypt_new);
            kf.set_boolean(&group, "encrypt-replies", p.encrypt_replies);
            kf.set_boolean(&group, "autocrypt", p.autocrypt);
            kf.set_string(&group, "attach-key", p.attach_key.key());
            kf.set_integer(&group, "expiry-warning-days", p.expiry_warning_days as i32);
            kf.set_string(&group, "quiet-expiries", &p.quiet_expiries.join(";"));
            kf.set_string(&group, "expiry-reminded", &p.expiry_reminded);
        }
        for (uid, p) in &self.sync {
            let group = format!("{SYNC}{uid}");
            // An absent key is "Same as Above".
            if let Some(r) = p.metered_refresh {
                kf.set_string(&group, "metered-refresh", &refresh_key(r));
            }
            if let Some(d) = p.metered_download {
                kf.set_string(&group, "metered-download", &download_key(d));
            }
            kf.set_boolean(&group, "never-download", p.never_download);
            kf.set_boolean(&group, "pause-power-save", p.pause_power_save);
        }
        for (uid, list) in &self.notify_folders {
            kf.set_value(&format!("{FOLDERS}{uid}"), "notify", &raw_list(list));
        }
        for (uid, list) in &self.collapsed {
            kf.set_value(&format!("{FOLDERS}{uid}"), "collapsed", &raw_list(list));
        }
        for uid in &self.organized_by_labels {
            kf.set_string(&format!("{FOLDERS}{uid}"), "organize", "labels");
        }
        kf.set_string(CRYPTO, "import-keys", self.import_keys.key());
        kf.set_value(CRYPTO, "keyservers", &raw_list(&self.keyservers));
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        kf.save_to_file(&p)?;
        *CURRENT.lock().unwrap() = Some(self.clone());
        Ok(())
    }

    /// The folders whose new mail is notified, INBOX unless set.
    pub fn notify_folders_for(&self, account_uid: &str) -> Vec<String> {
        self.notify_folders.get(account_uid).cloned().unwrap_or_else(|| vec!["INBOX".to_string()])
    }

    /// Follows a folder renamed or moved from `old` to `new`.
    pub fn folder_renamed(&mut self, account_uid: &str, old: &str, new: &str) {
        for map in [&mut self.notify_folders, &mut self.collapsed] {
            if let Some(list) = map.get_mut(account_uid) {
                for f in list.iter_mut() {
                    if let Some(p) = crate::renamed_path(f, old, new) {
                        *f = p;
                    }
                }
            }
        }
    }

    /// Forgets a deleted folder and its subfolders.
    pub fn folder_deleted(&mut self, account_uid: &str, path: &str) {
        for map in [&mut self.notify_folders, &mut self.collapsed] {
            if let Some(list) = map.get_mut(account_uid) {
                list.retain(|f| !crate::within(f, path));
            }
        }
    }

    pub fn is_collapsed(&self, account_uid: &str, path: &str) -> bool {
        self.collapsed.get(account_uid).is_some_and(|l| l.iter().any(|f| f == path))
    }

    /// Remembers whether the sidebar row `path` is collapsed; true when
    /// that changed.
    pub fn set_collapsed(&mut self, account_uid: &str, path: &str, collapsed: bool) -> bool {
        let list = self.collapsed.entry(account_uid.to_string()).or_default();
        let had = list.iter().any(|f| f == path);
        if collapsed && !had {
            list.push(path.to_string());
        } else if !collapsed && had {
            list.retain(|f| f != path);
        }
        had != collapsed
    }

    pub fn organizes_by_labels(&self, account_uid: &str) -> bool {
        self.organized_by_labels.iter().any(|u| u == account_uid)
    }

    pub fn set_organized_by_labels(&mut self, account_uid: &str, on: bool) {
        self.organized_by_labels.retain(|u| u != account_uid);
        if on {
            self.organized_by_labels.push(account_uid.to_string());
        }
    }

    pub fn sync_for(&self, account_uid: &str) -> SyncPrefs {
        self.sync.get(account_uid).copied().unwrap_or_default()
    }

    /// The account's compose preferences, defaults when never set.
    pub fn compose_for(&self, account_uid: &str) -> ComposePrefs {
        self.compose.get(account_uid).cloned().unwrap_or_default()
    }

    pub fn allows_remote(&self, from: &crate::Address) -> bool {
        let email = from.email.to_ascii_lowercase();
        self.remote_senders.contains(&email)
            || from.domain().is_some_and(|d| self.remote_domains.contains(&d))
    }
}

/// A GKeyFile list, written raw: glib's bindings have no
/// set_string_list, and set_string would escape the separators.
pub(crate) fn raw_list(items: &[String]) -> String {
    items
        .iter()
        .map(|i| format!("{};", i.replace('\\', "\\\\").replace(';', "\\;").replace('\t', "\\t").replace('\n', "\\n")))
        .collect()
}

/// The keyserver list in `kf`, or None for the defaults. Before 0.7.2 one
/// server was kept, under "keyserver"; one other than the old default
/// becomes the whole list.
fn keyservers_from(kf: &glib::KeyFile) -> Option<Vec<String>> {
    if let Ok(list) = kf.string_list(CRYPTO, "keyservers") {
        return Some(list.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect());
    }
    let old = kf.string(CRYPTO, "keyserver").ok()?;
    let old = old.trim();
    (!old.is_empty() && old != DEFAULT_KEYSERVERS[0]).then(|| vec![old.to_string()])
}

#[cfg(test)]
mod keyserver_tests {
    use super::*;

    fn read(ini: &str) -> Option<Vec<String>> {
        let kf = glib::KeyFile::new();
        kf.load_from_data(ini, glib::KeyFileFlags::NONE).expect("parses");
        keyservers_from(&kf)
    }

    #[test]
    fn keyserver_list() {
        let group = format!("[{CRYPTO}]\n");
        assert_eq!(read(&format!("{group}keyservers=hkps://a.example;hkps://b.example;\n")), Some(vec!["hkps://a.example".into(), "hkps://b.example".into()]));
        // Emptied in Preferences: WKD alone.
        assert_eq!(read(&format!("{group}keyservers=\n")), Some(vec![]));
        // The single server kept before 0.7.2.
        assert_eq!(read(&format!("{group}keyserver=hkps://keyserver.ubuntu.com\n")), Some(vec!["hkps://keyserver.ubuntu.com".into()]));
        assert_eq!(read(&format!("{group}keyserver=hkps://keys.openpgp.org\n")), None);
        assert_eq!(read(&group), None);
        // What is saved reads back.
        let kf = glib::KeyFile::new();
        kf.set_value(CRYPTO, "keyservers", &raw_list(&[]));
        assert_eq!(keyservers_from(&kf), Some(vec![]));
    }
}

#[cfg(test)]
mod sync_tests {
    use super::*;

    #[test]
    fn keys() {
        for d in [Download::Never, Download::Within(Window::AllTime), Download::Within(Window::Last(TimeUnit::Days, 90))] {
            assert_eq!(download_from_key(&download_key(d)), Some(d));
        }
        for r in [Refresh::Never, Refresh::Minutes(15)] {
            assert_eq!(refresh_from_key(&refresh_key(r)), Some(r));
        }
        assert_eq!(download_from_key("x"), None);
    }
}

#[cfg(test)]
mod collapsed_tests {
    use super::*;

    #[test]
    fn rows_round_trip() {
        // The window's label group has a control character in its name.
        let rows = vec![COLLAPSED_ACCOUNT.to_string(), "\u{1}labels".to_string(), "Work;Clients".to_string()];
        let kf = glib::KeyFile::new();
        kf.set_value("folders:a", "collapsed", &raw_list(&rows));
        let text = kf.to_data();
        let back = glib::KeyFile::new();
        back.load_from_data(&text, glib::KeyFileFlags::NONE).unwrap();
        let read: Vec<String> = back.string_list("folders:a", "collapsed").unwrap().iter().map(|s| s.to_string()).collect();
        assert_eq!(read, rows);
    }
}
