//! A thread's subject without the reply and forward prefixes its messages
//! gathered ("Re: AW: Fwd: Plans" is "Plans").

/// Reply and forward prefixes clients write, lowercased. Single letters
/// (Italian "R:" and "I:") are left out: they start ordinary subjects.
const PREFIXES: &[&str] = &[
    "re", "fw", "fwd", "ref", "aw", "wg", "sv", "vs", "vb", "vl", "fs", "antw", "doorst", "odp", "pd", "res", "enc", "rv",
    "rif", "tr", "vá", "továbbítás", "ynt", "ilt", "i\u{307}lt", "atb", "pārs", "bls", "trs", "yml", "απ", "σχετ", "πρθ",
    "השב", "תשובה", "הועבר", "העברה", "رد", "إعادة توجيه", "回复", "回覆", "转发", "轉寄", "பதில்", "முன்னனுப்பு",
];

/// The length of a prefix at the start of `s`, its colon and the spaces
/// after it included: a word from [`PREFIXES`], an optional count
/// ("[2]", "(2)", "^2"), and a colon, full-width or not.
fn prefix_len(s: &str) -> Option<usize> {
    let colon = s.char_indices().take(24).find(|&(_, c)| c == ':' || c == '：')?.0;
    let mut word = s[..colon].trim_end();
    word = word.strip_suffix('.').unwrap_or(word);
    if let Some(open) = word.rfind(['[', '(']) {
        let close = if word[open..].starts_with('[') { ']' } else { ')' };
        if word.ends_with(close) && word[open + 1..word.len() - 1].chars().all(|c| c.is_ascii_digit()) {
            word = &word[..open];
        }
    } else if let Some(caret) = word.rfind('^')
        && word[caret + 1..].chars().all(|c| c.is_ascii_digit())
    {
        word = &word[..caret];
    }
    let word = word.trim_end().to_lowercase();
    if !PREFIXES.contains(&word.as_str()) {
        return None;
    }
    let after = colon + s[colon..].chars().next()?.len_utf8();
    Some(after + (s[after..].len() - s[after..].trim_start().len()))
}

/// `subject` without its leading reply and forward prefixes. Mailing-list
/// tags ("[garden-club]") stay, each once, with the prefixes between and
/// after them gone. A subject that is nothing but prefixes stays as it is.
pub fn thread_subject(subject: &str) -> String {
    let mut rest = subject.trim();
    let mut tags: Vec<&str> = Vec::new();
    loop {
        if let Some(n) = prefix_len(rest) {
            rest = &rest[n..];
        } else if rest.starts_with('[')
            && let Some(end) = rest.find(']')
        {
            let tag = &rest[..=end];
            if !tags.contains(&tag) {
                tags.push(tag);
            }
            rest = rest[end + 1..].trim_start();
        } else {
            break;
        }
    }
    if rest.is_empty() {
        return subject.trim().to_string();
    }
    if tags.is_empty() { rest.to_string() } else { format!("{} {rest}", tags.join(" ")) }
}

#[cfg(test)]
mod tests {
    use super::thread_subject as t;

    #[test]
    fn strips_repeated_prefixes_in_any_case() {
        assert_eq!(t("Re: RE: fwd: FW:Plans"), "Plans");
        assert_eq!(t("Re : Plans"), "Plans");
        assert_eq!(t("AW: SV: Antw: Plans"), "Plans");
        assert_eq!(t("Re[2]: Re(3): Re^4: Plans"), "Plans");
        assert_eq!(t("回复：计划"), "计划");
        assert_eq!(t("ΑΠ: Σχέδια"), "Σχέδια");
        assert_eq!(t("İLT: Plan"), "Plan");
        assert_eq!(t("Atb.: Plāns"), "Plāns");
    }

    #[test]
    fn leaves_ordinary_subjects_alone() {
        assert_eq!(t("Plans"), "Plans");
        assert_eq!(t("Reading list"), "Reading list");
        assert_eq!(t("R: plans"), "R: plans");
        assert_eq!(t("Meeting: Tuesday"), "Meeting: Tuesday");
        assert_eq!(t("Re:"), "Re:");
        assert_eq!(t(""), "");
    }

    #[test]
    fn keeps_list_tags_once() {
        assert_eq!(t("[garden-club] Re: Plots"), "[garden-club] Plots");
        assert_eq!(t("Re: [garden-club] AW: [garden-club] Plots"), "[garden-club] Plots");
        assert_eq!(t("[PATCH] Fix"), "[PATCH] Fix");
    }
}
