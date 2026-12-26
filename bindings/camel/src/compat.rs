//! Calls whose C API changed in Camel 3.58. The declarations are written
//! by hand because the generated ones only describe the version the
//! bindings were made from.

use std::ffi::{c_char, c_void};

use glib::translate::*;

use crate::ffi;

unsafe extern "C" {
    fn camel_folder_dup_uids(folder: *mut ffi::CamelFolder) -> *mut glib::ffi::GPtrArray;
    fn camel_folder_dup_uncached_uids(
        folder: *mut ffi::CamelFolder,
        uids: *mut glib::ffi::GPtrArray,
        error: *mut *mut glib::ffi::GError,
    ) -> *mut glib::ffi::GPtrArray;
    fn camel_folder_search_sync(
        folder: *mut ffi::CamelFolder,
        expression: *const c_char,
        out_uids: *mut *mut glib::ffi::GPtrArray,
        cancellable: *mut gio::ffi::GCancellable,
        error: *mut *mut glib::ffi::GError,
    ) -> glib::ffi::gboolean;
    fn camel_folder_save_state(folder: *mut ffi::CamelFolder);
    fn camel_folder_get_state_filename(folder: *mut ffi::CamelFolder) -> *const c_char;
    fn camel_folder_thread_new(
        folder: *mut ffi::CamelFolder,
        uids: *mut glib::ffi::GPtrArray,
        flags: u32,
    ) -> *mut c_void;
    fn camel_folder_thread_get_tree(thread: *mut c_void) -> *mut c_void;
    fn camel_folder_thread_node_get_item(node: *mut c_void) -> *mut c_void;
    fn camel_folder_thread_node_get_child(node: *mut c_void) -> *mut c_void;
    fn camel_folder_thread_node_get_next(node: *mut c_void) -> *mut c_void;
}

/// Copies the strings of a `GPtrArray` of UIDs.
pub(crate) unsafe fn strings(array: *mut glib::ffi::GPtrArray) -> Vec<String> {
    if array.is_null() {
        return Vec::new();
    }
    unsafe {
        let len = (*array).len as usize;
        let data = (*array).pdata as *const *const c_char;
        (0..len)
            .filter_map(|i| {
                let p = *data.add(i);
                (!p.is_null()).then(|| glib::GStr::from_ptr(p).to_string())
            })
            .collect()
    }
}

pub(crate) unsafe fn uids(folder: *mut ffi::CamelFolder) -> Vec<String> {
    unsafe {
        let array = camel_folder_dup_uids(folder);
        let out = strings(array);
        if !array.is_null() {
            glib::ffi::g_ptr_array_unref(array);
        }
        out
    }
}

pub(crate) unsafe fn uncached(folder: *mut ffi::CamelFolder, uids: &[String]) -> Result<Vec<String>, glib::Error> {
    unsafe {
        let array = glib::ffi::g_ptr_array_new_with_free_func(Some(glib::ffi::g_free));
        for uid in uids {
            let p: *mut c_char = uid.as_str().to_glib_full();
            glib::ffi::g_ptr_array_add(array, p as glib::ffi::gpointer);
        }
        let mut error = std::ptr::null_mut();
        let out = camel_folder_dup_uncached_uids(folder, array, &mut error);
        // The result can point at the strings in `array`.
        let uncached = strings(out);
        if !out.is_null() {
            glib::ffi::g_ptr_array_unref(out);
        }
        glib::ffi::g_ptr_array_unref(array);
        if error.is_null() { Ok(uncached) } else { Err(from_glib_full(error)) }
    }
}

pub(crate) unsafe fn search(
    folder: *mut ffi::CamelFolder,
    expression: *const c_char,
    cancellable: *mut gio::ffi::GCancellable,
) -> Result<Vec<String>, glib::Error> {
    unsafe {
        let mut error = std::ptr::null_mut();
        let mut array = std::ptr::null_mut();
        let ok = camel_folder_search_sync(folder, expression, &mut array, cancellable, &mut error);
        let out = strings(array);
        if !array.is_null() {
            glib::ffi::g_ptr_array_unref(array);
        }
        if ok == glib::ffi::GFALSE {
            return Err(from_glib_full(error));
        }
        Ok(out)
    }
}

pub(crate) unsafe fn save_state(folder: *mut ffi::CamelFolder) {
    unsafe {
        camel_folder_save_state(folder);
    }
}

pub(crate) unsafe fn state_filename(folder: *mut ffi::CamelFolder) -> Option<String> {
    unsafe {
        let p = camel_folder_get_state_filename(folder);
        (!p.is_null()).then(|| glib::GStr::from_ptr(p).to_string())
    }
}

/// A thread tree as nested message infos, roots in summary order. Nodes
/// without a message are dropped and their children promoted.
pub(crate) unsafe fn thread(folder: *mut ffi::CamelFolder) -> Vec<crate::ThreadNode> {
    unsafe {
        // Flags 0: by Message-ID and References only, unsorted.
        let thread = camel_folder_thread_new(folder, std::ptr::null_mut(), 0);
        if thread.is_null() {
            return Vec::new();
        }
        let out = collect(camel_folder_thread_get_tree(thread));
        glib::gobject_ffi::g_object_unref(thread as *mut _);
        out
    }
}

unsafe fn collect(mut node: *mut c_void) -> Vec<crate::ThreadNode> {
    let mut out = Vec::new();
    while !node.is_null() {
        unsafe {
            let item = camel_folder_thread_node_get_item(node) as *mut ffi::CamelMessageInfo;
            push(&mut out, item, collect(camel_folder_thread_node_get_child(node)));
            node = camel_folder_thread_node_get_next(node);
        }
    }
    out
}

unsafe fn push(out: &mut Vec<crate::ThreadNode>, item: *mut ffi::CamelMessageInfo, children: Vec<crate::ThreadNode>) {
    if item.is_null() {
        out.extend(children);
    } else {
        out.push(crate::ThreadNode {
            info: unsafe { from_glib_none(item) },
            children,
        });
    }
}

/// Frees the `transferred_uids` array of `camel_folder_transfer_messages_to_sync()`
/// after copying it.
pub(crate) unsafe fn take_transferred(array: *mut glib::ffi::GPtrArray) -> Vec<Option<String>> {
    if array.is_null() {
        return Vec::new();
    }
    unsafe {
        let len = (*array).len as usize;
        let data = (*array).pdata as *const *mut c_char;
        let out = (0..len)
            .map(|i| {
                let p = *data.add(i);
                (!p.is_null()).then(|| glib::GStr::from_ptr(p).to_string())
            })
            .collect();
        glib::ffi::g_ptr_array_unref(array);
        out
    }
}
