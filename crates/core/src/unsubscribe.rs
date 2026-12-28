//! Unsubscribing from mailing lists: RFC 2369's `List-Unsubscribe`, RFC
//! 8058's one-click `List-Unsubscribe-Post`, and the list's name from RFC
//! 2919's `List-Id`.

use soup::prelude::*;

use crate::camel;
use crate::mailto::{self, Mailto};

/// How a list can be left, best first.
#[derive(Debug, Clone, PartialEq)]
pub enum Method {
    /// An HTTPS POST that unsubscribes without a page (RFC 8058).
    OneClick(String),
    /// A message to the list's address.
    Mail(Mailto),
    /// A page that opens in the browser.
    Web(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct List {
    /// The description in `List-Id`, if any.
    pub name: Option<String>,
    pub method: Method,
}

/// The list a message came from and the best way to leave it. HTTPS needs
/// `trusted`: the provider found that the sender's domain sent it, so the
/// address cannot be a forger's.
pub fn parse(list_id: Option<&str>, unsubscribe: Option<&str>, post: Option<&str>, trusted: bool) -> Option<List> {
    let uris = uris(unsubscribe?);
    let https = uris.iter().find(|u| u.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")));
    let one_click = post.is_some_and(|p| p.trim().eq_ignore_ascii_case("List-Unsubscribe=One-Click"));
    // A single plain recipient: no Cc or Bcc rides along.
    let mail = uris
        .iter()
        .filter_map(|u| mailto::parse(u))
        .find(|m| m.cc.is_empty() && m.bcc.is_empty() && !m.to.is_empty() && !m.to.contains(','));
    let method = match (https.filter(|_| trusted), mail) {
        (Some(u), _) if one_click => Method::OneClick(u.clone()),
        (_, Some(m)) => Method::Mail(m),
        (Some(u), None) => Method::Web(u.clone()),
        (None, None) => return None,
    };
    Some(List { name: list_id.and_then(name), method })
}

/// The `<…>` entries, in order.
fn uris(header: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = header;
    while let Some(start) = rest.find('<') {
        let Some(len) = rest[start + 1..].find('>') else { break };
        let uri: String = rest[start + 1..start + 1 + len].chars().filter(|c| !c.is_whitespace()).collect();
        if !uri.is_empty() {
            out.push(uri);
        }
        rest = &rest[start + 1 + len + 1..];
    }
    out
}

/// The phrase before `<id>`, decoded and unquoted.
fn name(list_id: &str) -> Option<String> {
    let phrase = list_id.split('<').next()?.trim();
    let decoded = decode(phrase);
    let s = decoded.trim().trim_matches('"').trim();
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    (!s.is_empty()).then_some(s)
}

fn decode(s: &str) -> String {
    let Ok(c) = std::ffi::CString::new(s) else { return s.to_string() };
    unsafe {
        let p = camel::ffi::camel_header_decode_string(c.as_ptr(), std::ptr::null());
        if p.is_null() {
            return s.to_string();
        }
        let out = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
        glib::ffi::g_free(p.cast());
        out
    }
}

/// The host of `uri`, for saying where a request goes.
pub fn host(uri: &str) -> String {
    glib::Uri::parse(uri, glib::UriFlags::NONE)
        .ok()
        .and_then(|u| u.host())
        .map(|h| h.to_string())
        .unwrap_or_default()
}

thread_local! {
    static SESSION: soup::Session = {
        // RFC 8058 forbids cookies and other context with the POST; the
        // session has no cookie jar and Soup sends no referrer.
        let s = soup::Session::new();
        s.set_timeout(30);
        s.set_user_agent(concat!("Salutations/", env!("CARGO_PKG_VERSION")));
        s
    };
}

/// Sends RFC 8058's one-click POST to `url`.
pub async fn one_click(url: &str) -> Result<(), glib::Error> {
    let msg = soup::Message::new("POST", url).map_err(|e| glib::Error::new(gio::IOErrorEnum::InvalidArgument, &e.to_string()))?;
    let body = glib::Bytes::from_static(b"List-Unsubscribe=One-Click");
    msg.set_request_body_from_bytes(Some("application/x-www-form-urlencoded"), Some(&body));
    // A redirect after a POST leads to a page for people, not a result.
    msg.add_flags(soup::MessageFlags::NO_REDIRECT);
    let session = SESSION.with(|s| s.clone());
    session.send_and_read_future(&msg, glib::Priority::DEFAULT).await?;
    match msg.status_code() {
        200..=399 => Ok(()),
        n => Err(glib::Error::new(gio::IOErrorEnum::Failed, &format!("the list’s server answered {n}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: &str = "<mailto:leave@lists.example?subject=unsubscribe>, <https://lists.example/u/abc>";

    #[test]
    fn one_click_needs_post_and_trust() {
        let l = parse(None, Some(BOTH), Some("List-Unsubscribe=One-Click"), true).unwrap();
        assert_eq!(l.method, Method::OneClick("https://lists.example/u/abc".into()));
        let l = parse(None, Some(BOTH), Some("List-Unsubscribe=One-Click"), false).unwrap();
        assert!(matches!(l.method, Method::Mail(m) if m.to == "leave@lists.example" && m.subject == "unsubscribe"));
    }

    #[test]
    fn mail_before_web() {
        let l = parse(None, Some(BOTH), None, true).unwrap();
        assert!(matches!(l.method, Method::Mail(_)));
        let l = parse(None, Some("<https://lists.example/u/abc>"), None, true).unwrap();
        assert_eq!(l.method, Method::Web("https://lists.example/u/abc".into()));
        assert_eq!(parse(None, Some("<https://lists.example/u/abc>"), None, false), None);
        assert_eq!(parse(None, Some("<http://lists.example/u>"), None, true), None);
    }

    #[test]
    fn mail_with_extra_recipients_is_refused() {
        assert_eq!(parse(None, Some("<mailto:a@lists.example?bcc=b@x.example>"), None, true), None);
        assert_eq!(parse(None, Some("<mailto:a@lists.example?to=b@x.example>"), None, true), None);
    }

    #[test]
    fn names() {
        assert_eq!(name("Northwind Outfitters <news.northwind.example>").as_deref(), Some("Northwind Outfitters"));
        assert_eq!(name("\"Trail news\" <trail.lists.example>").as_deref(), Some("Trail news"));
        assert_eq!(name("=?utf-8?q?Caf=C3=A9_news?= <cafe.example>").as_deref(), Some("Café news"));
        assert_eq!(name("<bare.lists.example>"), None);
    }

    #[test]
    fn folded_uri() {
        assert_eq!(uris("<https://lists.example/u/\r\n abc>"), vec!["https://lists.example/u/abc".to_string()]);
    }
}
