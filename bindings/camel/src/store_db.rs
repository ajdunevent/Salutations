//! Reading a store's saved message lists (Camel 3.58's `CamelStoreDB`)
//! without opening the folders. Declared by hand, as in `compat`.

use std::ffi::{c_char, c_void};

use glib::prelude::*;
use glib::translate::*;

use crate::ffi;

unsafe extern "C" {
    fn camel_store_get_db(store: *mut ffi::CamelStore) -> *mut c_void;
    fn camel_store_db_read_messages(
        db: *mut c_void,
        folder_name: *const c_char,
        func: Option<unsafe extern "C" fn(*mut c_void, *const ffi::CamelStoreDBMessageRecord, glib::ffi::gpointer) -> glib::ffi::gboolean>,
        user_data: glib::ffi::gpointer,
        error: *mut *mut glib::ffi::GError,
    ) -> glib::ffi::gboolean;
}

/// One saved message of a folder.
#[derive(Debug, Clone, Default)]
pub struct Record {
    pub uid: String,
    pub flags: u32,
    pub date_sent: i64,
    pub date_received: i64,
    pub subject: String,
    pub from: String,
    pub to: String,
    pub cc: String,
    pub preview: String,
    /// The Message-ID's summary hash, 0 when the message has none.
    pub message_id: u64,
    /// Hashes of the messages it replies to (In-Reply-To, References).
    pub references: Vec<u64>,
}

fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { glib::GStr::from_ptr(p).to_string() } }
}

/// Camel keeps a summary ID as two 32-bit halves over one 64-bit value.
fn join(hi: u32, lo: u32) -> u64 {
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&hi.to_ne_bytes());
    bytes[4..].copy_from_slice(&lo.to_ne_bytes());
    u64::from_ne_bytes(bytes)
}

/// The `part` column: the Message-ID's halves, a count, then each
/// reference's halves.
pub fn parse_part(part: &str) -> (u64, Vec<u64>) {
    let n: Vec<u32> = part.split_ascii_whitespace().filter_map(|s| s.parse().ok()).collect();
    let id = match n.as_slice() {
        [hi, lo, ..] => join(*hi, *lo),
        _ => 0,
    };
    let count = n.get(2).copied().unwrap_or(0) as usize;
    let refs = n.get(3..).unwrap_or_default().as_chunks::<2>().0.iter().take(count).map(|[hi, lo]| join(*hi, *lo)).collect();
    (id, refs)
}

/// Calls `f` with each message saved for `folder_name`, from disk, without
/// opening the folder.
pub fn read_messages(store: &impl IsA<crate::Store>, folder_name: &str, mut f: impl FnMut(Record)) -> Result<(), glib::Error> {
    unsafe extern "C" fn each(_db: *mut c_void, r: *const ffi::CamelStoreDBMessageRecord, data: glib::ffi::gpointer) -> glib::ffi::gboolean {
        unsafe {
            let f = &mut *(data as *mut &mut dyn FnMut(Record));
            let r = &*r;
            let (message_id, references) = parse_part(&text(r.part));
            f(Record {
                uid: text(r.uid),
                flags: r.flags,
                date_sent: r.dsent,
                date_received: r.dreceived,
                subject: text(r.subject),
                from: text(r.from),
                to: text(r.to),
                cc: text(r.cc),
                preview: text(r.preview),
                message_id,
                references,
            });
        }
        glib::ffi::GTRUE
    }
    unsafe {
        let db = camel_store_get_db(store.as_ref().to_glib_none().0);
        if db.is_null() {
            return Ok(());
        }
        let mut dynf: &mut dyn FnMut(Record) = &mut f;
        let mut error = std::ptr::null_mut();
        let ok = camel_store_db_read_messages(
            db,
            folder_name.to_glib_none().0,
            Some(each),
            &mut dynf as *mut &mut dyn FnMut(Record) as glib::ffi::gpointer,
            &mut error,
        );
        if ok == glib::ffi::GFALSE && !error.is_null() { Err(from_glib_full(error)) } else { Ok(()) }
    }
}

/// Hashes of the messages `info` replies to.
pub fn references(info: &impl IsA<crate::MessageInfo>) -> Vec<u64> {
    unsafe {
        let a = ffi::camel_message_info_dup_references(info.as_ref().to_glib_none().0);
        if a.is_null() {
            return Vec::new();
        }
        let len = (*a).len as usize;
        let data = (*a).data as *const u64;
        let out = (0..len).map(|i| *data.add(i)).collect();
        glib::ffi::g_array_unref(a);
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn part_parses() {
        let (id, refs) = super::parse_part("2156547039 2045442757 3 595629758 3161677838 595629758 3161677838 929070242 2973550924");
        assert_eq!(id, super::join(2156547039, 2045442757));
        assert_eq!(refs.len(), 3);
        assert_eq!(refs[2], super::join(929070242, 2973550924));
        assert_eq!(super::parse_part("1 2 0"), (super::join(1, 2), vec![]));
        assert_eq!(super::parse_part(""), (0, vec![]));
    }
}
