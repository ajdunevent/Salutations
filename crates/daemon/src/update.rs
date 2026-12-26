//! Restarting as the newer version once Flatpak has installed one, at a
//! moment when nothing would be lost or shown.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gio::prelude::*;
use salutations_core::Settings;
use salutations_core::debug::log;

use crate::daemon::Daemon;

/// Created in the running version's /app once a newer one is installed.
const UPDATED: &str = "/app/.updated";
/// Created when the app is uninstalled.
const REMOVED: &str = "/app/.removed";
/// Flatpak is still finishing the update when the file appears.
const SETTLE: Duration = Duration::from_secs(5);
const RECHECK: Duration = Duration::from_secs(60);
/// How long the started version is given to take the name.
const TAKEOVER: Duration = Duration::from_secs(30);
/// How long a launch waiting to take over is given.
pub const LAUNCH_WAIT: Duration = Duration::from_secs(2);

const FLATPAK_PORTAL: &str = "org.freedesktop.portal.Flatpak";
const FLATPAK_PATH: &str = "/org/freedesktop/portal/Flatpak";
const SPAWN_LATEST_VERSION: u32 = 2;

pub const VERSION_ACTION: &str = "version";
pub const REPLACE_ACTION: &str = "replace";

#[derive(Default)]
pub struct Update {
    monitor: RefCell<Option<gio::FileMonitor>>,
    settling: RefCell<Option<glib::SourceId>>,
    recheck: RefCell<Option<glib::SourceId>>,
    outdated: Cell<bool>,
    /// When a newer launch asked to take over.
    launch: Cell<Option<std::time::Instant>>,
    replacing: Cell<bool>,
    busy: Cell<u32>,
}

/// Work that must finish before a restart; counted while alive.
pub struct Busy(Weak<Daemon>);

impl Drop for Busy {
    fn drop(&mut self) {
        let Some(d) = self.0.upgrade() else { return };
        d.update.busy.set(d.update.busy.get().saturating_sub(1));
        let weak = self.0.clone();
        glib::idle_add_local_once(move || {
            if let Some(d) = weak.upgrade() {
                d.try_replace();
            }
        });
    }
}

impl Daemon {
    pub(crate) fn busy(self: &Rc<Self>) -> Busy {
        self.update.busy.set(self.update.busy.get() + 1);
        Busy(Rc::downgrade(self))
    }

    pub(crate) fn replacing(&self) -> bool {
        self.update.replacing.get()
    }

    /// Exports the running version and the action a newer launch uses to
    /// take over, and starts watching for an installed update.
    pub(crate) fn watch_updates(self: &Rc<Self>) {
        let version = gio::SimpleAction::new_stateful(VERSION_ACTION, None, &env!("CARGO_PKG_VERSION").to_variant());
        version.set_enabled(false);
        self.app.add_action(&version);
        let replace = gio::SimpleAction::new(REPLACE_ACTION, None);
        let weak = Rc::downgrade(self);
        replace.connect_activate(move |_, _| {
            let Some(this) = weak.upgrade() else { return };
            log("a newer version was launched");
            this.update.outdated.set(true);
            this.update.launch.set(Some(std::time::Instant::now()));
            this.try_replace();
            this.schedule_recheck();
        });
        self.app.add_action(&replace);

        let file = gio::File::for_path(UPDATED);
        let monitor = match file.monitor_file(gio::FileMonitorFlags::NONE, None::<&gio::Cancellable>) {
            Ok(m) => m,
            Err(e) => {
                log(&format!("cannot watch for updates: {}", e.message()));
                return;
            }
        };
        let weak = Rc::downgrade(self);
        monitor.connect_changed(move |_, _, _, _| {
            if let Some(this) = weak.upgrade() {
                this.check_updated();
            }
        });
        *self.update.monitor.borrow_mut() = Some(monitor);
        self.check_updated();
    }

    fn check_updated(self: &Rc<Self>) {
        if self.update.outdated.get() || self.update.settling.borrow().is_some() || !std::path::Path::new(UPDATED).exists() {
            return;
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(SETTLE, move || {
            let Some(this) = weak.upgrade() else { return };
            this.update.settling.borrow_mut().take();
            log("a newer version is installed");
            this.update.outdated.set(true);
            this.try_replace();
            this.schedule_recheck();
        });
        *self.update.settling.borrow_mut() = Some(id);
    }

    fn schedule_recheck(self: &Rc<Self>) {
        if self.update.recheck.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local(RECHECK, move || {
            let Some(this) = weak.upgrade() else { return glib::ControlFlow::Break };
            this.try_replace();
            glib::ControlFlow::Continue
        });
        *self.update.recheck.borrow_mut() = Some(id);
    }

    /// Nothing is under way that a restart would cut short or show.
    /// Notifications count, since their buttons answer only the process
    /// that showed them.
    fn quiet(&self) -> bool {
        !self.window_open() && self.update.busy.get() == 0 && !self.notifier.shown()
    }

    pub(crate) fn try_replace(self: &Rc<Self>) {
        let u = &self.update;
        if !u.outdated.get() || u.replacing.get() || !self.quiet() || std::path::Path::new(REMOVED).exists() {
            return;
        }
        let launched = u.launch.get().is_some_and(|t| t.elapsed() < LAUNCH_WAIT);
        if launched {
            log("handing over to the newer launch");
            u.replacing.set(true);
            self.quit();
            return;
        }
        if !Settings::get().run_in_background {
            return;
        }
        u.replacing.set(true);
        log("restarting as the newer version");
        self.save_summaries();
        let this = self.clone();
        glib::spawn_future_local(async move {
            match spawn_latest().await {
                Ok(()) => {
                    glib::timeout_future(TAKEOVER).await;
                    log("the newer version did not take over");
                }
                Err(e) => log(&format!("cannot start the newer version: {}", e.message())),
            }
            this.update.replacing.set(false);
        });
    }
}

/// Starts the newest installed version in the background; it takes the
/// application's name, which makes this process quit.
async fn spawn_latest() -> Result<(), glib::Error> {
    let bus = gio::bus_get_future(gio::BusType::Session).await?;
    let bytes = |s: &str| {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        v
    };
    let empty = |ty: &str| glib::Variant::parse(Some(glib::VariantTy::new(ty).expect("type")), "{}").expect("empty dict");
    let argv = vec![bytes("salutations"), bytes(crate::BACKGROUND), bytes("--gapplication-replace")];
    let parameters = glib::Variant::tuple_from_iter([
        bytes("/").to_variant(),
        argv.to_variant(),
        empty("a{uh}"),
        empty("a{ss}"),
        SPAWN_LATEST_VERSION.to_variant(),
        glib::VariantDict::new(None).end(),
    ]);
    bus.call_future(
        Some(FLATPAK_PORTAL),
        FLATPAK_PATH,
        FLATPAK_PORTAL,
        "Spawn",
        Some(&parameters),
        Some(glib::VariantTy::new("(u)").expect("type")),
        gio::DBusCallFlags::NONE,
        10_000,
    )
    .await?;
    Ok(())
}
