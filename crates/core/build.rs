//! Links libebook for contact completion (see src/contacts.rs), and ICU
//! for dates (see src/dates.rs).

use std::io::Write;

fn main() {
    pkg_config::Config::new()
        .atleast_version("3.56")
        .probe("libebook-1.2")
        .expect("libebook-1.2 from pkg-config");
    let icu = pkg_config::Config::new().probe("icu-i18n").expect("icu-i18n from pkg-config");
    // ICU's C functions carry its major version in their names.
    let major = icu.version.split('.').next().unwrap_or_default().to_string();
    let f = |name: &str| format!("    #[link_name = \"{name}_{major}\"]\n");
    let decls = [
        ("udatpg_open", "pub fn udatpg_open(locale: *const c_char, status: *mut i32) -> *mut c_void;"),
        (
            "udatpg_getBestPattern",
            "pub fn udatpg_getBestPattern(g: *mut c_void, skeleton: *const u16, len: i32, best: *mut u16, cap: i32, status: *mut i32) -> i32;",
        ),
        (
            "udat_open",
            "pub fn udat_open(time: i32, date: i32, locale: *const c_char, tz: *const u16, tz_len: i32, pattern: *const u16, pattern_len: i32, status: *mut i32) -> *mut c_void;",
        ),
        ("udat_format", "pub fn udat_format(f: *mut c_void, date: f64, out: *mut u16, cap: i32, pos: *mut c_void, status: *mut i32) -> i32;"),
        (
            "ureldatefmt_open",
            "pub fn ureldatefmt_open(locale: *const c_char, nf: *mut c_void, width: i32, caps: i32, status: *mut i32) -> *mut c_void;",
        ),
        ("ureldatefmt_close", "pub fn ureldatefmt_close(f: *mut c_void);"),
        (
            "ureldatefmt_format",
            "pub fn ureldatefmt_format(f: *mut c_void, offset: f64, unit: i32, out: *mut u16, cap: i32, status: *mut i32) -> i32;",
        ),
    ];
    let mut out = String::from("use std::ffi::{c_char, c_void};\nunsafe extern \"C\" {\n");
    for (name, decl) in decls {
        out.push_str(&f(name));
        out.push_str("    ");
        out.push_str(decl);
        out.push('\n');
    }
    out.push_str("}\n");
    let path = std::path::Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("icu.rs");
    std::fs::File::create(path).and_then(|mut file| file.write_all(out.as_bytes())).expect("write icu.rs");
}
