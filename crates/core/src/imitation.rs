//! Addresses that may imitate others: domains whose letters from other
//! alphabets (or Latin look-alikes such as a dotless ı) each pass for an
//! ASCII letter, by Unicode's confusables data (UTS #39), and sender names
//! that show an address other than the sender's.

use unicode_security::skeleton;

/// The ASCII domain `domain` may imitate, when it has letters outside ASCII
/// that all have ASCII look-alikes: "раylane.example" (with Cyrillic р and
/// а) gives "paylane.example". `domain` may be in Unicode or in its
/// `xn--` form. None for ASCII domains and for those whose other letters
/// look like no ASCII ones (such as "пример.example").
pub fn imitated_domain(domain: &str) -> Option<String> {
    let unicode = glib::hostname_to_unicode(domain.trim().trim_end_matches('.')).map(|s| s.to_string()).unwrap_or_else(|| domain.to_string());
    if unicode.is_ascii() {
        return None;
    }
    let mut out = Vec::new();
    for label in unicode.split('.') {
        if label.is_ascii() {
            out.push(label.to_string());
            continue;
        }
        let mapped: String = label.chars().map(|c| if c.is_ascii() { c.to_string() } else { skeleton(&c.to_string()).collect() }).collect();
        if !mapped.is_ascii() {
            return None;
        }
        out.push(mapped.to_ascii_lowercase());
    }
    let imitated = out.join(".");
    (imitated != unicode.to_ascii_lowercase()).then_some(imitated)
}

/// The letters of `domain` (in Unicode) that pass for ASCII ones: each
/// one's position, counted in characters, and the letters it passes for.
/// Empty when [`imitated_domain`] is None.
pub fn disguised_letters(domain: &str) -> (String, Vec<(usize, String)>) {
    let unicode = glib::hostname_to_unicode(domain.trim().trim_end_matches('.')).map(|s| s.to_string()).unwrap_or_else(|| domain.to_string());
    if imitated_domain(&unicode).is_none() {
        return (unicode, Vec::new());
    }
    let letters = unicode
        .chars()
        .enumerate()
        .filter(|(_, c)| !c.is_ascii() && *c != '.')
        .map(|(i, c)| (i, skeleton(&c.to_string()).collect::<String>().to_ascii_lowercase()))
        .collect();
    (unicode, letters)
}

/// `domain`'s real, ASCII form: its `xn--` labels.
pub fn ascii_domain(domain: &str) -> String {
    glib::hostname_to_ascii(domain).map(|s| s.to_string()).unwrap_or_else(|| domain.to_string())
}

/// `uri` with its host in its real, ASCII form, and how many bytes longer
/// that made it; everything after the host keeps its place, shifted by that.
pub fn real_uri(uri: &str) -> (String, isize) {
    let Some(scheme_end) = uri.find("://").map(|i| i + 3) else { return (uri.to_string(), 0) };
    let rest = &uri[scheme_end..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host_start = authority.rfind('@').map_or(0, |i| i + 1);
    let host_end = authority[host_start..].rfind(':').map_or(authority.len(), |i| host_start + i);
    let host = &authority[host_start..host_end];
    let ascii = ascii_domain(host);
    let start = scheme_end + host_start;
    let out = format!("{}{}{}", &uri[..start], ascii, &uri[start + host.len()..]);
    let delta = out.len() as isize - uri.len() as isize;
    (out, delta)
}

/// An address the sender's name shows that is not the sender's own, as in
/// "support@bank.example <x7@relay.example>".
pub fn spoofed_name(name: &str, email: &str) -> Option<String> {
    name.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '(' | ')' | '"' | '\'' | ',' | ';' | '[' | ']'))
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .find(|w| w.split_once('@').is_some_and(|(l, d)| !l.is_empty() && d.contains('.')))
        .filter(|w| !w.eq_ignore_ascii_case(email.trim()))
        .map(str::to_string)
}

/// What the sender `name <email>` may be imitating: an address in its name,
/// else the domain its own domain passes for.
pub fn imitated_sender(name: &str, email: &str) -> Option<String> {
    spoofed_name(name, email).or_else(|| imitated_domain(email.rsplit_once('@')?.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_and_whole_script() {
        assert_eq!(imitated_domain("раylane.example").as_deref(), Some("paylane.example"));
        assert_eq!(imitated_domain("xn--ylane-3ve5i.example").as_deref(), Some("paylane.example"));
        assert_eq!(imitated_domain("оаѕіѕ.example").as_deref(), Some("oasis.example"));
        assert_eq!(imitated_domain("paypaı.example").as_deref(), Some("paypai.example"));
    }

    #[test]
    fn ordinary_domains() {
        for d in ["paylane.example", "пример.рф", "東京tokyo.jp", "münchen.de", "мойbank.example", "xn--e1afmkfd.xn--p1ai"] {
            assert_eq!(imitated_domain(d), None, "{d}");
        }
    }

    #[test]
    fn letters() {
        let (shown, letters) = disguised_letters("xn--ylane-3ve5i.example");
        assert_eq!(shown, "раylane.example");
        assert_eq!(letters, vec![(0, "p".to_string()), (1, "a".to_string())]);
        assert!(disguised_letters("пример.рф").1.is_empty());
    }

    #[test]
    fn real_form() {
        assert_eq!(ascii_domain("раylane.example"), "xn--ylane-3ve5i.example");
    }

    #[test]
    fn real_uris() {
        assert_eq!(real_uri("https://раylane.example/account?id=1"), ("https://xn--ylane-3ve5i.example/account?id=1".to_string(), 6));
        assert_eq!(real_uri("https://me@раylane.example:8443/").0, "https://me@xn--ylane-3ve5i.example:8443/");
    }

    #[test]
    fn names() {
        assert_eq!(spoofed_name("support@bank.example", "x7@relay.example").as_deref(), Some("support@bank.example"));
        assert_eq!(spoofed_name("\"Bank (support@bank.example)\"", "x7@relay.example").as_deref(), Some("support@bank.example"));
        assert_eq!(spoofed_name("Support@Bank.example", "support@bank.example"), None);
        assert_eq!(spoofed_name("Priya Natarajan", "priya@example.org"), None);
        assert_eq!(spoofed_name("Me @ home", "me@example.org"), None);
        assert_eq!(imitated_sender("Paylane", "service@раylane.example").as_deref(), Some("paylane.example"));
    }
}
