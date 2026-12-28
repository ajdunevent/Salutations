//! Addresses as shown: the domain lowercased, since a capital I and a small
//! l are the same glyph in Adwaita's font, and a little space inside letter
//! pairs that pass for one letter (rn for m, cl for d, vv for w).

use gtk::glib;

/// 0.5 px at 96 dpi, in Pango's 1/1024 points.
const SPACE: i32 = 384;

const PAIRS: [&str; 3] = ["rn", "cl", "vv"];

/// `email` with its domain lowercased; the part before "@" can be
/// case-sensitive, so it stays.
pub fn plain(email: &str) -> String {
    match email.rsplit_once('@') {
        Some((local, domain)) => format!("{local}@{}", domain.to_lowercase()),
        None => email.to_string(),
    }
}

/// `text` escaped as Pango markup, with the space inside each pair.
pub fn spaced(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    for (i, c) in chars.iter().enumerate() {
        let e = glib::markup_escape_text(&c.to_string());
        let pair: String = chars[i..chars.len().min(i + 2)].iter().collect();
        if PAIRS.iter().any(|p| pair.eq_ignore_ascii_case(p)) {
            out.push_str(&format!("<span letter_spacing=\"{SPACE}\">{e}</span>"));
        } else {
            out.push_str(&e);
        }
    }
    out
}

/// [`plain`] as markup, spaced.
pub fn markup(email: &str) -> String {
    spaced(&plain(email))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spacing_and_case() {
        assert_eq!(plain("Me@PayPaI.Example"), "Me@paypai.example");
        assert_eq!(spaced("rnx<"), "<span letter_spacing=\"384\">r</span>nx&lt;");
        assert_eq!(markup("a@CL.example"), "a@<span letter_spacing=\"384\">c</span>l.example");
    }
}
