use edataserver::prelude::*;
use edataserver::{
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_GOA, E_SOURCE_EXTENSION_MAIL_ACCOUNT,
    E_SOURCE_EXTENSION_MAIL_IDENTITY, Source, SourceAuthentication, SourceMailAccount, SourceMailIdentity,
    SourceRegistry,
};

/// An IMAP account from GNOME Online Accounts.
#[derive(Debug, Clone)]
pub struct Account {
    pub uid: String,
    /// Camel provider protocol; "imapx" for every listed account.
    pub backend_name: String,
    pub source: Source,
    registry: SourceRegistry,
}

impl Account {
    /// The name shown for the account. Read from the source each time:
    /// the registry updates its source objects in place, and GOA renames
    /// reach the mail account through the collection.
    pub fn display_name(&self) -> String {
        self.source.display_name().map(|n| n.to_string()).unwrap_or_default()
    }

    /// Gmail files each sent message in its Sent folder itself, so a copy
    /// saved there would be a second one; puts its special folders inside
    /// "[Gmail]"; and shows each message in every folder for its labels
    /// and in All Mail. Known from the account's IMAP host, as Camel tells
    /// Gmail apart, so it holds before the server answers.
    pub fn is_gmail(&self) -> bool {
        self.imap_host().is_some_and(|h| is_gmail_host(&h))
    }

    /// Fastmail, known from the IMAP host, which custom domains share.
    pub fn is_fastmail(&self) -> bool {
        self.imap_host().is_some_and(|h| is_fastmail_host(&h))
    }

    /// A folder whose messages are not to be changed: Fastmail's
    /// Scheduled, which holds messages waiting to be sent.
    pub fn read_only_folder(&self, path: &str) -> bool {
        path == crate::labels::FASTMAIL_SCHEDULED && self.is_fastmail()
    }

    /// The IMAP server's host name.
    pub fn imap_host(&self) -> Option<String> {
        self.source
            .extension::<SourceAuthentication>(E_SOURCE_EXTENSION_AUTHENTICATION)
            .and_then(|a| a.host())
            .map(|h| h.to_string())
    }
}

/// Camel's test for a Gmail server (camel_imapx_store_is_gmail_server).
fn is_gmail_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host.contains(".gmail.com") || host.contains(".googlemail.com")
}

fn is_fastmail_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "fastmail.com" || host.ends_with(".fastmail.com")
}

const IMAP_BACKEND: &str = "imapx";

impl Account {
    /// The mail identity source: name, address, aliases, and the SMTP
    /// transport. Looked up each time: the registry can add it after the
    /// account.
    pub fn identity(&self) -> Option<Source> {
        let uid = self.source.extension::<SourceMailAccount>(E_SOURCE_EXTENSION_MAIL_ACCOUNT)?.identity_uid()?;
        self.registry.ref_source(&uid)
    }

    /// The account's own address, from its mail identity, lowercased.
    pub fn address(&self) -> Option<String> {
        self.identity_ext()?.address().map(|a| a.to_ascii_lowercase())
    }

    fn identity_ext(&self) -> Option<SourceMailIdentity> {
        self.identity()?.extension::<SourceMailIdentity>(E_SOURCE_EXTENSION_MAIL_IDENTITY)
    }

    /// The name and address mail is sent from by default.
    pub fn sender(&self) -> crate::Address {
        let id = self.identity_ext();
        crate::Address {
            name: id.as_ref().and_then(|i| i.name()).map(|n| n.to_string()).filter(|n| !n.trim().is_empty()),
            email: id
                .as_ref()
                .and_then(|i| i.address())
                .map(|a| a.to_string())
                .unwrap_or_default(),
        }
    }

    /// Other From addresses the user set for the account (the identity's
    /// aliases).
    pub fn aliases(&self) -> Vec<crate::Address> {
        let raw = self.identity_ext().and_then(|i| i.aliases()).map(|a| a.to_string()).unwrap_or_default();
        crate::compose::parse_addresses(&raw).unwrap_or_default()
    }

    /// Renames the account's own identity. Online Accounts overwrites the
    /// name only while it still matches the one it last set.
    pub fn set_sender_name(&self, name: &str) {
        if let Some(id) = self.identity_ext() {
            id.set_name(Some(name).filter(|n| !n.trim().is_empty()));
            if let Some(source) = self.identity()
                && let Err(e) = crate::offline::write_source(&source)
            {
                glib::g_warning!("salutations", "Cannot save the name: {}", e);
            }
        }
    }

    /// The identity for `alias` (None: the account's own), when it exists.
    pub fn identity_address(&self, alias: Option<&str>) -> Option<crate::Address> {
        match alias {
            None => Some(self.sender()),
            Some(a) => self.aliases().into_iter().find(|x| x.email.eq_ignore_ascii_case(a)),
        }
    }

    /// Replaces the aliases; the registry writes the source to disk.
    pub fn set_aliases(&self, aliases: &[crate::Address]) {
        if let Some(id) = self.identity_ext() {
            let text = crate::compose::format_addresses(aliases);
            id.set_aliases((!text.is_empty()).then_some(text.as_str()));
            if let Some(source) = self.identity()
                && let Err(e) = crate::offline::write_source(&source)
            {
                glib::g_warning!("salutations", "Cannot save aliases: {}", e);
            }
        }
    }

    /// The account's address and its aliases, lowercased.
    pub fn own_addresses(&self) -> Vec<String> {
        let mut own: Vec<String> = self.address().into_iter().collect();
        own.push(self.sender().email.to_ascii_lowercase());
        own.extend(self.aliases().into_iter().map(|a| a.email.to_ascii_lowercase()));
        own.sort();
        own.dedup();
        own.retain(|a| !a.is_empty());
        own
    }

    /// The UID of the SMTP transport source, from the identity's Mail
    /// Submission extension.
    pub fn transport_uid(&self) -> Option<String> {
        let ext = self
            .identity()?
            .extension::<edataserver::SourceExtension>(edataserver::E_SOURCE_EXTENSION_MAIL_SUBMISSION)?;
        ext.property::<Option<String>>("transport-uid").filter(|u| !u.is_empty())
    }
}

impl Account {
    fn from_source(registry: &SourceRegistry, source: Source) -> Option<Self> {
        let ext = source.extension::<SourceMailAccount>(E_SOURCE_EXTENSION_MAIL_ACCOUNT)?;
        let backend_name = ext.backend_name()?;
        if backend_name != IMAP_BACKEND {
            return None;
        }
        // Only GOA accounts are listed; their collection source carries
        // the GOA extension. SALUTATIONS_ANY_ACCOUNT=1 lifts this for
        // testing against hand-written EDS sources.
        if registry.find_extension(&source, E_SOURCE_EXTENSION_GOA).is_none()
            && std::env::var_os("SALUTATIONS_ANY_ACCOUNT").is_none()
        {
            return None;
        }
        Some(Self {
            uid: source.uid()?.into(),
            backend_name: backend_name.into(),
            source,
            registry: registry.clone(),
        })
    }
}

/// Enabled GOA mail accounts. GOA disables an account's mail source when
/// its Mail switch is off, so those are excluded.
pub fn mail_accounts(registry: &SourceRegistry) -> Vec<Account> {
    let mut accounts: Vec<_> = registry
        .list_enabled(Some(E_SOURCE_EXTENSION_MAIL_ACCOUNT))
        .into_iter()
        .filter_map(|source| Account::from_source(registry, source))
        .collect();
    accounts.sort_by_key(|a| a.display_name().to_lowercase());
    accounts
}

/// Calls `f` whenever a mail account or identity source is added, removed,
/// enabled, disabled, or changed. Signals arrive on the registry's main
/// context.
pub fn watch_mail_accounts<F: Fn(&SourceRegistry) + Send + Sync + 'static>(
    registry: &SourceRegistry,
    f: F,
) -> Vec<glib::SignalHandlerId> {
    let f = std::sync::Arc::new(f);
    let filter = move |f: std::sync::Arc<F>| {
        move |registry: &SourceRegistry, source: &Source| {
            if source.has_extension(E_SOURCE_EXTENSION_MAIL_ACCOUNT) || source.has_extension(E_SOURCE_EXTENSION_MAIL_IDENTITY) {
                f(registry);
            }
        }
    };
    vec![
        registry.connect_source_added(filter(f.clone())),
        registry.connect_source_removed(filter(f.clone())),
        registry.connect_source_enabled(filter(f.clone())),
        registry.connect_source_disabled(filter(f.clone())),
        registry.connect_source_changed(filter(f)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gmail_hosts() {
        assert!(is_gmail_host("imap.gmail.com"));
        assert!(is_gmail_host("IMAP.GoogleMail.com"));
        assert!(!is_gmail_host("imap.fastmail.com"));
        assert!(!is_gmail_host("gmail.example.org"));
    }

    #[test]
    fn fastmail_hosts() {
        assert!(is_fastmail_host("imap.fastmail.com"));
        assert!(is_fastmail_host("IMAP.FastMail.com"));
        assert!(!is_fastmail_host("fastmail.com.example.org"));
        assert!(!is_fastmail_host("notfastmail.com"));
    }
}
