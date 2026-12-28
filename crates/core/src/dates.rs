//! Dates and times in the user's regional format (`LC_TIME`, which GNOME's
//! Formats setting sets), through the runtime's ICU.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CString, c_void};

mod ffi {
    include!(concat!(env!("OUT_DIR"), "/icu.rs"));
}

const UDAT_PATTERN: i32 = -2;
const UDAT_STYLE_LONG: i32 = 0;
const UDAT_REL_UNIT_DAY: i32 = 4;
const UDISPCTX_CAPITALIZATION_NONE: i32 = 1 << 8;

/// The locale dates follow: the first of `LC_ALL`, `LC_TIME`, and `LANG`
/// that is set, as glibc picks it.
fn locale() -> CString {
    let raw = ["LC_ALL", "LC_TIME", "LANG"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    let name = raw.split(['.', '@']).next().unwrap_or_default();
    let name = if name.is_empty() || name == "C" || name == "POSIX" { "en_US_POSIX" } else { name };
    CString::new(name).unwrap_or_default()
}

struct Formatters {
    locale: CString,
    generator: *mut c_void,
    by_skeleton: HashMap<String, *mut c_void>,
}

thread_local! {
    static FORMATTERS: RefCell<Option<Formatters>> = const { RefCell::new(None) };
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn read(buf: &[u16], len: i32, status: i32) -> Option<String> {
    (status <= 0 && len >= 0).then(|| String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]))
}

impl Formatters {
    fn new(locale: CString) -> Formatters {
        let mut status = 0;
        let generator = unsafe { ffi::udatpg_open(locale.as_ptr(), &mut status) };
        Formatters { locale, generator: if status > 0 { std::ptr::null_mut() } else { generator }, by_skeleton: HashMap::new() }
    }

    fn format(&mut self, secs: i64, skeleton: &str) -> String {
        if self.generator.is_null() {
            return String::new();
        }
        let fmt = match self.by_skeleton.get(skeleton) {
            Some(p) => *p,
            None => {
                let s = utf16(skeleton);
                let mut best = [0u16; 128];
                let mut status = 0;
                let len = unsafe { ffi::udatpg_getBestPattern(self.generator, s.as_ptr(), s.len() as i32, best.as_mut_ptr(), 128, &mut status) };
                if status > 0 {
                    return String::new();
                }
                let fmt = unsafe {
                    ffi::udat_open(UDAT_PATTERN, UDAT_PATTERN, self.locale.as_ptr(), std::ptr::null(), -1, best.as_ptr(), len, &mut status)
                };
                if status > 0 || fmt.is_null() {
                    return String::new();
                }
                self.by_skeleton.insert(skeleton.to_string(), fmt);
                fmt
            }
        };
        let mut out = [0u16; 256];
        let mut status = 0;
        let len = unsafe { ffi::udat_format(fmt, secs as f64 * 1000.0, out.as_mut_ptr(), 256, std::ptr::null_mut(), &mut status) };
        read(&out, len, status).unwrap_or_default()
    }
}

/// `secs` (Unix time) in the local time zone, laid out for the user's
/// region from an ICU skeleton such as `yMMMd` or `EEEyMMMdhm`.
pub fn format(secs: i64, skeleton: &str) -> String {
    FORMATTERS.with(|cell| cell.borrow_mut().get_or_insert_with(|| Formatters::new(locale())).format(secs, skeleton))
}

/// A time of day, on a 12- or 24-hour clock as the desktop says.
pub fn time(secs: i64, twelve_hour: bool) -> String {
    format(secs, if twelve_hour { "hm" } else { "Hm" })
}

/// "Yesterday" in the user's language, capitalized to stand alone.
pub fn yesterday() -> String {
    let locale = locale();
    let mut status = 0;
    let f = unsafe { ffi::ureldatefmt_open(locale.as_ptr(), std::ptr::null_mut(), UDAT_STYLE_LONG, UDISPCTX_CAPITALIZATION_NONE, &mut status) };
    if status > 0 || f.is_null() {
        return "Yesterday".to_string();
    }
    let mut out = [0u16; 64];
    let len = unsafe { ffi::ureldatefmt_format(f, -1.0, UDAT_REL_UNIT_DAY, out.as_mut_ptr(), 64, &mut status) };
    unsafe { ffi::ureldatefmt_close(f) };
    let s = read(&out, len, status).unwrap_or_else(|| "yesterday".to_string());
    let mut c = s.chars();
    c.next().map(|first| first.to_uppercase().chain(c).collect()).unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Dec 25, 2026, 18:00 UTC: the same day in every zone from UTC-12 to +5.
    const XMAS: i64 = 1798221600;

    #[test]
    fn regions() {
        let run = |loc: &str| Formatters::new(CString::new(loc).unwrap()).format(XMAS, "yMMMd");
        assert_eq!(run("en_US"), "Dec 25, 2026");
        assert_eq!(run("en_GB"), "25 Dec 2026");
        assert_eq!(run("de_DE"), "25. Dez. 2026");
        assert_eq!(run("en_US_POSIX"), "Dec 25, 2026");
    }
}
