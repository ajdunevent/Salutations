//! Whether Proton receives an address's mail: one of its own domains, or a
//! custom domain whose MX records point at it, which every bridge in front
//! of it shares; or whether the server greets as Gluon, the IMAP library
//! Proton Mail Bridge is built on.

use gio::prelude::*;
use std::cell::RefCell;
use std::collections::HashSet;

/// Proton's own address domains.
const PROTON_DOMAINS: &[&str] = &["proton.me", "protonmail.com", "pm.me", "protonmail.ch"];

thread_local! {
    static LOOKING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Domains looked up this session.
    static CHECKED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

fn domain(address: &str) -> Option<String> {
    address.rsplit_once('@').map(|(_, d)| d.trim().trim_end_matches('.').to_ascii_lowercase()).filter(|d| !d.is_empty())
}

/// An MX host of Proton's.
pub fn proton_mx(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "protonmail.ch" || host.ends_with(".protonmail.ch")
}

fn cache_path() -> std::path::PathBuf {
    crate::cache_dir().join("proton-domains.ini")
}

/// The last answer for `domain`, kept for starting offline.
fn cached(domain: &str) -> Option<bool> {
    let kf = glib::KeyFile::new();
    kf.load_from_file(cache_path(), glib::KeyFileFlags::NONE).ok()?;
    kf.boolean("domains", domain).ok()
}

fn remember(domain: &str, proton: bool) {
    let kf = glib::KeyFile::new();
    let path = cache_path();
    let _ = kf.load_from_file(&path, glib::KeyFileFlags::NONE);
    kf.set_boolean("domains", domain, proton);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = kf.save_to_file(&path);
}

/// What is known now: Proton's own domains, else the last lookup, which
/// is None when there was none.
pub fn known(address: &str) -> Option<bool> {
    let domain = domain(address)?;
    if PROTON_DOMAINS.contains(&domain.as_str()) {
        return Some(true);
    }
    cached(&domain)
}

/// Looks the domain's MX records up once a session, since a domain can
/// move to Proton or away; the new answer, or None when nothing was looked
/// up or the lookup failed (offline, say).
pub async fn look_up(address: &str) -> Option<bool> {
    let domain = domain(address)?;
    if PROTON_DOMAINS.contains(&domain.as_str()) || CHECKED.with(|c| c.borrow().contains(&domain)) {
        return None;
    }
    if !LOOKING.with(|l| l.borrow_mut().insert(domain.clone())) {
        return None;
    }
    let records = gio::Resolver::default().lookup_records_future(&domain, gio::ResolverRecordType::Mx).await;
    LOOKING.with(|l| l.borrow_mut().remove(&domain));
    let proton = match records {
        Ok(records) => records.iter().any(|r| r.get::<(u16, String)>().is_some_and(|(_, host)| proton_mx(&host))),
        // A domain without MX records is no Proton domain.
        Err(e) if e.matches(gio::ResolverError::NotFound) => false,
        Err(_) => return None,
    };
    CHECKED.with(|c| c.borrow_mut().insert(domain.clone()));
    remember(&domain, proton);
    Some(proton)
}

/// Proton if the domain or the server's greeting says so. A domain whose
/// MX records point elsewhere can still be Proton's behind an inbound
/// filter, so only the greeting says no; with neither known, None.
pub fn either(domain: Option<bool>, greeting: impl FnOnce() -> Option<bool>) -> Option<bool> {
    if domain == Some(true) { domain } else { greeting() }
}

/// Gluon's greeting is "<name> <version> - gluon session ID <n>"; the name
/// is the application's own.
pub fn is_gluon(greeting: &str) -> bool {
    let letters: String = greeting.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    letters.contains("gluonsessionid")
}

/// Pont's greeting is "Pont <version> ready", after the response code.
pub fn is_pont(greeting: &str) -> bool {
    let text = greeting.rsplit_once(']').map_or(greeting, |(_, t)| t);
    let text = text.trim_start().strip_prefix("* OK").unwrap_or(text);
    let words: Vec<String> =
        text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_ascii_lowercase).collect();
    words.first().is_some_and(|w| w == "pont") && words.last().is_some_and(|w| w == "ready")
}

/// Whether the account's IMAP server greets as Gluon or Pont, from a
/// connection of its own that only reads the greeting; None when it could
/// not be asked.
/// A certificate that fails is accepted only as Online Accounts allows.
pub async fn gluon_server(registry: &edataserver::SourceRegistry, store: &crate::camel::Store, account: &crate::Account) -> Option<bool> {
    let (host, port, tls) = crate::offline::server(registry, account)?;
    let client = gio::SocketClient::new();
    client.set_timeout(10);
    if tls == Some(true) {
        client.set_tls(true);
        let accept = crate::trust::accepts_errors(registry, store.upcast_ref(), false) == Some(true);
        client.connect_event(move |_, event, _, conn| {
            if event == gio::SocketClientEvent::TlsHandshaking
                && let Some(tls) = conn.and_then(|c| c.downcast_ref::<gio::TlsClientConnection>())
            {
                tls.connect_accept_certificate(move |_, _, _| accept);
            }
        });
    }
    let conn = client.connect_to_host_future(&host, port).await.ok()?;
    let reader = gio::DataInputStream::new(&conn.input_stream());
    let line = reader.read_line_utf8_future(glib::Priority::DEFAULT).await.ok().flatten();
    let _ = conn.output_stream().write_all_future(b"g1 LOGOUT\r\n".to_vec(), glib::Priority::DEFAULT).await;
    let _ = conn.close_future(glib::Priority::DEFAULT).await;
    let line = line?;
    Some(is_gluon(&line) || is_pont(&line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mx_hosts() {
        assert!(proton_mx("mail.protonmail.ch."));
        assert!(proton_mx("MAILSEC.protonmail.ch"));
        assert!(!proton_mx("protonmail.ch.example.org"));
        assert!(!proton_mx("notprotonmail.ch"));
    }

    #[test]
    fn either_says_proton() {
        assert_eq!(either(Some(true), || Some(false)), Some(true));
        // MX points at a filter in front of Proton.
        assert_eq!(either(Some(false), || Some(true)), Some(true));
        assert_eq!(either(Some(false), || Some(false)), Some(false));
        assert_eq!(either(Some(false), || None), None);
        assert_eq!(either(None, || None), None);
    }

    #[test]
    fn gluon_greetings() {
        assert!(is_gluon("* OK [CAPABILITY IMAP4rev1 IDLE] Proton Mail Bridge 03.27.02 - gluon session ID 142"));
        assert!(is_gluon("* OK [CAPABILITY IMAP4rev1] Some Fork 1.0 - Gluon session id 7"));
        assert!(!is_gluon("* OK [CAPABILITY IMAP4rev1] Dovecot ready."));
    }

    #[test]
    fn pont_greetings() {
        assert!(is_pont("* OK [CAPABILITY IMAP4rev1 MOVE AUTH=PLAIN] Pont 0.1.0 ready"));
        assert!(is_pont("* OK [CAPABILITY IMAP4rev1] Pont ready"));
        assert!(is_pont("* OK PONT 2 ready."));
        assert!(!is_pont("* OK [CAPABILITY IMAP4rev1] Pontoon ready"));
        assert!(!is_pont("* OK [CAPABILITY IMAP4rev1] Dovecot ready."));
        assert!(!is_pont("* OK [CAPABILITY IMAP4rev1] Pont is not ready yet"));
    }

    #[test]
    fn own_domains() {
        assert_eq!(known("me@PM.me"), Some(true));
        assert_eq!(domain("me@Example.ORG."), Some("example.org".into()));
        assert_eq!(domain("nobody"), None);
    }
}
