//! Creating a folder inside a placeholder (a `\Noselect` folder such as
//! Proton Mail Bridge's "Labels"): Camel's IMAPX creates it at the top
//! level instead, so the mailbox is created through IMAPX's connection
//! manager, which the provider module exports but Camel's API does not.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

use glib::translate::*;
use salutations_core::camel;

unsafe extern "C" {
    fn dlopen(file: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

const RTLD_LAZY: c_int = 1;
const RTLD_NOLOAD: c_int = 4;

/// The IMAPX provider module, already loaded by Camel.
fn provider() -> Option<*mut c_void> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    let path = maps.lines().filter_map(|l| l.split_whitespace().nth(5)).find(|p| p.ends_with("/libcamelimapx.so"))?;
    let path = CString::new(path).ok()?;
    let handle = unsafe { dlopen(path.as_ptr(), RTLD_LAZY | RTLD_NOLOAD) };
    (!handle.is_null()).then_some(handle)
}

fn symbol<T>(handle: *mut c_void, name: &str) -> Option<T> {
    let name = CString::new(name).ok()?;
    let p = unsafe { dlsym(handle, name.as_ptr()) };
    // SAFETY: T is the function pointer type of the named C function.
    (!p.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
}

fn failed(msg: &str) -> glib::Error {
    glib::Error::new(gio::IOErrorEnum::NotSupported, msg)
}

type Ptr = *mut c_void;

/// Creates `name` inside the placeholder `parent` (a folder path, "/"
/// between levels). Blocks.
pub(crate) fn create_inside(store: &camel::Store, parent: &str, name: &str) -> Result<(), glib::Error> {
    let handle = provider().ok_or_else(|| failed("Camel's IMAP provider is not loaded"))?;
    let conn_manager: unsafe extern "C" fn(Ptr) -> Ptr =
        symbol(handle, "camel_imapx_store_get_conn_manager").ok_or_else(|| failed("No IMAPX connection manager"))?;
    let ref_namespaces: unsafe extern "C" fn(Ptr) -> Ptr =
        symbol(handle, "camel_imapx_store_ref_namespaces").ok_or_else(|| failed("No IMAPX namespaces"))?;
    let response_list: unsafe extern "C" fn(Ptr) -> *mut glib::ffi::GList =
        symbol(handle, "camel_imapx_namespace_response_list").ok_or_else(|| failed("No IMAPX namespaces"))?;
    let get_separator: unsafe extern "C" fn(Ptr) -> c_char =
        symbol(handle, "camel_imapx_namespace_get_separator").ok_or_else(|| failed("No IMAPX namespaces"))?;
    let get_prefix: unsafe extern "C" fn(Ptr) -> *const c_char =
        symbol(handle, "camel_imapx_namespace_get_prefix").ok_or_else(|| failed("No IMAPX namespaces"))?;
    let create: unsafe extern "C" fn(Ptr, *const c_char, *mut gio::ffi::GCancellable, *mut *mut glib::ffi::GError) -> glib::ffi::gboolean =
        symbol(handle, "camel_imapx_conn_manager_create_mailbox_sync").ok_or_else(|| failed("No IMAPX mailbox creation"))?;
    let store_ptr: *mut camel::ffi::CamelStore = store.to_glib_none().0;
    let store_ptr = store_ptr as Ptr;
    unsafe {
        let response = ref_namespaces(store_ptr);
        if response.is_null() {
            return Err(failed("The server's namespaces are not known yet"));
        }
        let list = response_list(response);
        let (separator, prefix) = if list.is_null() {
            ('/', String::new())
        } else {
            let first = (*list).data as Ptr;
            let sep = get_separator(first) as u8 as char;
            let prefix = CStr::from_ptr(get_prefix(first)).to_string_lossy().to_string();
            (if sep == '\0' { '/' } else { sep }, prefix)
        };
        glib::ffi::g_list_free_full(list, Some(gobject_unref));
        glib::gobject_ffi::g_object_unref(response as *mut glib::gobject_ffi::GObject);
        if name.contains(separator) {
            return Err(glib::Error::new(gio::IOErrorEnum::InvalidFilename, &format!("The name cannot contain “{separator}”")));
        }
        let mailbox = format!("{prefix}{}{separator}{name}", parent.replace('/', &separator.to_string()));
        let mailbox = CString::new(mailbox).map_err(|_| failed("Bad name"))?;
        let mut error = std::ptr::null_mut();
        let ok = create(conn_manager(store_ptr), mailbox.as_ptr(), std::ptr::null_mut(), &mut error);
        if ok == glib::ffi::GFALSE {
            return Err(if error.is_null() { failed("Cannot create the folder") } else { from_glib_full(error) });
        }
    }
    Ok(())
}

unsafe extern "C" fn gobject_unref(p: glib::ffi::gpointer) {
    unsafe { glib::gobject_ffi::g_object_unref(p as *mut glib::gobject_ffi::GObject) };
}
