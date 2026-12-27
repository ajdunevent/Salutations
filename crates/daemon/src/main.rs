//! Salutations' background process. It owns the mail accounts, keeps them
//! synced, notifies about new mail, and runs the rules; the window is
//! a separate process it starts on demand, so GTK, WebKit, and the GPU
//! driver are not loaded while no window is open.

mod daemon;
mod images;
mod inbox;
mod labels;
mod notify;
mod outbox;
mod people;
mod placeholder;
mod related;
mod status;
mod update;

use std::cell::RefCell;
use std::rc::Rc;

use gio::prelude::*;
use salutations_core::camel::prelude::*;
use salutations_core::edataserver::SourceRegistry;
use salutations_core::engine::Engine;
use salutations_core::{APP_ID, Session, Settings};

use daemon::Daemon;

/// Starts without a window; used by autostart.
pub(crate) const BACKGROUND: &str = "--background";
/// Takes over from a running older version.
const REPLACE: &str = "--gapplication-replace";

fn main() -> glib::ExitCode {
    salutations_core::debug::init();
    if let Err(e) = salutations_core::init() {
        eprintln!("Salutations cannot start: {e}");
        return glib::ExitCode::FAILURE;
    }
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let replace = args.iter().any(|a| a == REPLACE);
    let args: Vec<std::ffi::OsString> = args.into_iter().filter(|a| a != REPLACE).collect();
    let mut flags = gio::ApplicationFlags::HANDLES_COMMAND_LINE | gio::ApplicationFlags::ALLOW_REPLACEMENT;
    if replace {
        flags |= gio::ApplicationFlags::REPLACE;
    }
    let app = gio::Application::new(Some(APP_ID), flags);
    let daemon: Rc<RefCell<Option<Rc<Daemon>>>> = Rc::default();
    let d = daemon.clone();
    app.connect_startup(move |app| {
        lock_data_dir();
        let registry = match SourceRegistry::new_sync(None::<&gio::Cancellable>) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("Cannot reach the Evolution Data Server account registry: {e}");
                return;
            }
        };
        let session = Session::new(&registry, &salutations_core::data_dir(), &salutations_core::cache_dir());
        session.set_online(true);
        let people = people::People::start(salutations_core::contacts::Contacts::new(&registry));
        let engine = Engine::new(registry, session);
        let this = Daemon::new(app, engine.clone(), people);
        this.watch_updates();
        this.export_quit();
        let weak = std::rc::Rc::downgrade(&this);
        on_termination(Box::new(move || {
            if let Some(d) = weak.upgrade() {
                d.app_quit();
            }
        }));
        engine.start();
        *d.borrow_mut() = Some(this);
    });
    let d = daemon.clone();
    app.connect_activate(move |_| {
        if let Some(d) = d.borrow().clone() {
            d.show_window();
        }
    });
    // Every launch comes here, the first one and those handed over from
    // a second process: --background (autostart), --compose, mailto: links
    // and .eml files to import.
    let (d, first) = (daemon.clone(), std::cell::Cell::new(true));
    app.connect_command_line(move |app, cmd| {
        let Some(d) = d.borrow().clone() else {
            app.quit();
            return glib::ExitCode::FAILURE;
        };
        let mut background = false;
        let mut compose = None;
        let mut files = Vec::new();
        for arg in cmd.arguments().iter().skip(1) {
            let text = arg.to_string_lossy();
            if text == BACKGROUND {
                background = true;
            } else if text == "--compose" {
                compose.get_or_insert(String::new());
            } else if text.starts_with("mailto:") {
                compose = Some(text.to_string());
            } else if !text.starts_with("--") {
                files.push(cmd.create_file_for_arg(arg).path().map(|p| p.to_string_lossy().to_string()).unwrap_or_default());
            }
        }
        let starting = first.replace(false);
        files.retain(|f| !f.is_empty());
        if !files.is_empty() && compose.is_none() && !background {
            d.open_files(files);
            return glib::ExitCode::SUCCESS;
        }
        let hidden = background && starting && Settings::get().run_in_background;
        if !hidden && !(background && !starting) {
            d.show_window();
        }
        if let Some(link) = compose {
            d.emit("compose", link.to_variant());
        }
        if !files.is_empty() {
            d.emit("open", files.to_variant());
        }
        glib::ExitCode::SUCCESS
    });
    let d = daemon.clone();
    app.connect_shutdown(move |_| {
        if let Some(d) = d.borrow().as_ref() {
            d.shutdown();
        }
        stop_sandbox_gnupg();
    });
    if !replace && app.register(None::<&gio::Cancellable>).is_ok() && app.is_remote() && take_over(&app) {
        use std::os::unix::process::CommandExt;
        if let Ok(exe) = std::env::current_exe() {
            let e = std::process::Command::new(exe).args(&args[1..]).exec();
            eprintln!("Salutations cannot restart: {e}");
        }
    }
    let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    app.run_with_args(&args)
}

/// Asks a running older version to quit, so this launch can take over,
/// and waits for it to let go of the name. Versions without the replace
/// action cannot be asked and keep serving.
fn take_over(app: &gio::Application) -> bool {
    if !app.has_action(update::REPLACE_ACTION) {
        return false;
    }
    let running = app.action_state(update::VERSION_ACTION).and_then(|v| v.get::<String>());
    if !running.is_none_or(|v| older(&v, env!("CARGO_PKG_VERSION"))) {
        return false;
    }
    app.activate_action(update::REPLACE_ACTION, None);
    let Some(bus) = app.dbus_connection() else { return false };
    let _ = bus.flush_sync(None::<&gio::Cancellable>);
    let deadline = std::time::Instant::now() + update::LAUNCH_WAIT + std::time::Duration::from_secs(1);
    while std::time::Instant::now() < deadline {
        let owned = bus
            .call_sync(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "NameHasOwner",
                Some(&(APP_ID,).to_variant()),
                Some(glib::VariantTy::new("(b)").expect("type")),
                gio::DBusCallFlags::NONE,
                1000,
                None::<&gio::Cancellable>,
            )
            .ok()
            .and_then(|r| r.child_value(0).get::<bool>());
        if owned == Some(false) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// Whether version `a` comes before `b`, comparing the numbers in order.
fn older(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> {
        v.split('.').map(|p| p.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parts(a), parts(b));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x < y;
        }
    }
    false
}

/// Waits for a version that is handing over to release Camel's store.
fn lock_data_dir() {
    let dir = salutations_core::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let Ok(file) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("daemon.lock")) else { return };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(_) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(e) => {
                eprintln!("Salutations' data is still locked by another process: {e}");
                break;
            }
        }
    }
    // Held until the process exits.
    std::mem::forget(file);
}


/// Hands memory glibc keeps after frees back to the system; without it
/// the process stays as large as its busiest moment.
pub(crate) fn trim_memory() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }
    // SAFETY: malloc_trim only releases free heap pages.
    unsafe {
        malloc_trim(0);
    }
}

/// The sandbox's own gpg-agent and scdaemon outlive Salutations and keep
/// the sandbox running.
fn stop_sandbox_gnupg() {
    let _ = std::process::Command::new("gpgconf")
        .args(["--kill", "all"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::older;

    #[test]
    fn versions_compare_by_number() {
        assert!(older("0.1.9", "0.1.10"));
        assert!(older("0.9.1", "0.10.0"));
        assert!(older("0.9", "0.9.1"));
        assert!(!older("0.9.2", "0.9.2"));
        assert!(!older("1.0.0", "0.9.9"));
    }
}

unsafe extern "C" {
    fn g_unix_signal_add_full(
        priority: std::ffi::c_int,
        signum: std::ffi::c_int,
        handler: glib::ffi::GSourceFunc,
        data: glib::ffi::gpointer,
        notify: glib::ffi::GDestroyNotify,
    ) -> std::ffi::c_uint;
}

/// Runs `f` on the main loop for SIGHUP, SIGINT, and SIGTERM (the same
/// numbers on every Linux architecture). glib-rs 0.22 has no wrapper.
fn on_termination(f: Box<dyn Fn()>) {
    unsafe extern "C" fn call(data: glib::ffi::gpointer) -> glib::ffi::gboolean {
        unsafe { (*(data as *const Box<dyn Fn()>))() };
        glib::ffi::GTRUE
    }
    let data = Box::into_raw(Box::new(f)) as glib::ffi::gpointer;
    for signum in [1, 2, 15] {
        unsafe { g_unix_signal_add_full(glib::ffi::G_PRIORITY_DEFAULT, signum, Some(call), data, None) };
    }
}
