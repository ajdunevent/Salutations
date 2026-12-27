//! The format version written into every file Salutations keeps, so a
//! later version can tell which format it reads.

pub const VERSION: i32 = 1;

/// The group holding the version in key files; no account UID is this.
pub const GROUP: &str = "format";

/// The first line of line-based files.
pub const HEADER: &str = "# format 1\n";

pub fn stamp(kf: &glib::KeyFile) {
    kf.set_integer(GROUP, "version", VERSION);
}

/// The file's version: 0 for files written before versions.
pub fn version(kf: &glib::KeyFile) -> i32 {
    kf.integer(GROUP, "version").unwrap_or(0)
}

/// The lines of a line-based file, without the header. Only the header
/// itself is skipped: a Message-ID can start with "#".
pub fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|l| !(l.starts_with("# format ") && l[9..].parse::<i32>().is_ok()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn header_is_skipped() {
        let text = format!("{}a\n#b\n", super::HEADER);
        assert_eq!(super::lines(&text).collect::<Vec<_>>(), ["a", "#b"]);
    }
}
