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
    fn camel_store_db_get_folder_id(db: *mut c_void, folder_name: *const c_char) -> u32;
    fn camel_store_db_read_message(
        db: *mut c_void,
        folder_name: *const c_char,
        uid: *const c_char,
        out_record: *mut ffi::CamelStoreDBMessageRecord,
        error: *mut *mut glib::ffi::GError,
    ) -> glib::ffi::gboolean;
    fn camel_store_db_message_record_clear(record: *mut ffi::CamelStoreDBMessageRecord);
    fn camel_db_exec_select(
        db: *mut c_void,
        stmt: *const c_char,
        callback: Option<unsafe extern "C" fn(glib::ffi::gpointer, i32, *mut *mut c_char, *mut *mut c_char) -> glib::ffi::gboolean>,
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

fn record(r: &ffi::CamelStoreDBMessageRecord) -> Record {
    let (message_id, references) = parse_part(&text(r.part));
    Record {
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
    }
}

fn db(store: &impl IsA<crate::Store>) -> *mut c_void {
    unsafe { camel_store_get_db(store.as_ref().to_glib_none().0) }
}

/// Runs `sql` on the store's database, calling `f` with each row's
/// columns.
fn select(store: &impl IsA<crate::Store>, sql: &str, mut f: impl FnMut(&[Option<&str>])) -> Result<(), glib::Error> {
    unsafe extern "C" fn each(data: glib::ffi::gpointer, n: i32, values: *mut *mut c_char, _names: *mut *mut c_char) -> glib::ffi::gboolean {
        unsafe {
            let f = &mut *(data as *mut &mut dyn FnMut(&[Option<&str>]));
            let cols: Vec<Option<&str>> = (0..n.max(0) as usize)
                .map(|i| {
                    let p = *values.add(i);
                    if p.is_null() { None } else { std::ffi::CStr::from_ptr(p).to_str().ok() }
                })
                .collect();
            f(&cols);
        }
        glib::ffi::GTRUE
    }
    let db = db(store);
    if db.is_null() {
        return Ok(());
    }
    let mut dynf: &mut dyn FnMut(&[Option<&str>]) = &mut f;
    let mut error = std::ptr::null_mut();
    unsafe {
        let ok = camel_db_exec_select(
            db,
            sql.to_glib_none().0,
            Some(each),
            &mut dynf as *mut &mut dyn FnMut(&[Option<&str>]) as glib::ffi::gpointer,
            &mut error,
        );
        if ok == glib::ffi::GFALSE && !error.is_null() { Err(from_glib_full(error)) } else { Ok(()) }
    }
}

/// The table holding `folder_name`'s saved messages, if it has one.
fn table(store: &impl IsA<crate::Store>, folder_name: &str) -> Option<String> {
    let db = db(store);
    if db.is_null() {
        return None;
    }
    let id = unsafe { camel_store_db_get_folder_id(db, folder_name.to_glib_none().0) };
    (id != 0).then(|| format!("messages_{id}"))
}

/// A value that changes whenever `folder_name`'s saved messages are added,
/// removed, or have their flags or previews changed; None without any.
pub fn marker(store: &impl IsA<crate::Store>, folder_name: &str) -> Option<(i64, i64, i64)> {
    let table = table(store, folder_name)?;
    let mut out = None;
    let sql = format!("SELECT COUNT(*), IFNULL(MAX(rowid), 0), IFNULL(SUM(flags), 0) + IFNULL(SUM(LENGTH(preview)), 0) FROM '{table}'");
    let n = |v: Option<&str>| v.and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    select(store, &sql, |c| out = Some((n(c.first().copied().flatten()), n(c.get(1).copied().flatten()), n(c.get(2).copied().flatten())))).ok()?;
    out
}

/// Calls `f` with each saved message's UID, Message-ID hash, and
/// references; much cheaper than [`read_messages`].
pub fn read_ids(store: &impl IsA<crate::Store>, folder_name: &str, mut f: impl FnMut(&str, u64, Vec<u64>)) -> Result<(), glib::Error> {
    let Some(table) = table(store, folder_name) else { return Ok(()) };
    select(store, &format!("SELECT uid, part FROM '{table}'"), |c| {
        if let [Some(uid), part] = c {
            let (id, refs) = parse_part(part.unwrap_or(""));
            f(uid, id, refs);
        }
    })
}

/// One saved message of `folder_name`.
pub fn read_message(store: &impl IsA<crate::Store>, folder_name: &str, uid: &str) -> Option<Record> {
    let db = db(store);
    if db.is_null() {
        return None;
    }
    unsafe {
        let mut r: ffi::CamelStoreDBMessageRecord = std::mem::zeroed();
        let mut error = std::ptr::null_mut();
        let ok = camel_store_db_read_message(db, folder_name.to_glib_none().0, uid.to_glib_none().0, &mut r, &mut error);
        if !error.is_null() {
            glib::ffi::g_error_free(error);
        }
        let out = (ok != glib::ffi::GFALSE).then(|| record(&r));
        camel_store_db_message_record_clear(&mut r);
        out
    }
}

/// Calls `f` with each message saved for `folder_name`, from disk, without
/// opening the folder.
pub fn read_messages(store: &impl IsA<crate::Store>, folder_name: &str, mut f: impl FnMut(Record)) -> Result<(), glib::Error> {
    unsafe extern "C" fn each(_db: *mut c_void, r: *const ffi::CamelStoreDBMessageRecord, data: glib::ffi::gpointer) -> glib::ffi::gboolean {
        unsafe {
            let f = &mut *(data as *mut &mut dyn FnMut(Record));
            f(record(&*r));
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
