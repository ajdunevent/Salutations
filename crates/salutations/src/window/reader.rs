//! Messages in windows of their own: `.eml` files opened with Salutations,
//! and messages popped out of the message view.

use super::*;

const FROM_FILE: &str = "not for a message opened from a file";

thread_local! {
    static READERS: RefCell<Vec<Rc<Reader>>> = const { RefCell::new(Vec::new()) };
}

type ReaderAction = Box<dyn Fn(&Rc<Window>, &Rc<Reader>)>;

struct Reader {
    window: adw::ApplicationWindow,
    viewer: Rc<Viewer>,
    buttons: ActionButtons,
    banner: adw::Banner,
    file: Option<gio::File>,
    /// A message in an account: its folder and UID.
    live: RefCell<Option<(camel::Folder, String)>>,
    watch: RefCell<Option<crate::remote::HandlerId>>,
    /// Being moved within Salutations: followed to its new place.
    moving: Cell<bool>,
}

pub(super) fn any_open() -> bool {
    READERS.with_borrow(|r| !r.is_empty())
}

fn showing(folder: &camel::Folder, uids: &[String]) -> Vec<Rc<Reader>> {
    READERS.with_borrow(|list| {
        list.iter()
            .filter(|r| r.live.borrow().as_ref().is_some_and(|(f, u)| f == folder && uids.contains(u)))
            .cloned()
            .collect()
    })
}

pub(super) fn moving(folder: &camel::Folder, uids: &[String]) {
    for r in showing(folder, uids) {
        r.moving.set(true);
    }
}

pub(super) fn move_failed(folder: &camel::Folder, uids: &[String]) {
    for r in showing(folder, uids) {
        r.moving.set(false);
    }
}

pub(super) fn gone(folder: &camel::Folder, uids: &[String]) {
    for r in showing(folder, uids) {
        r.window.close();
    }
}

impl Window {
    /// Opens each file in a reader window.
    pub(super) fn open_files(self: &Rc<Self>, files: Vec<gio::File>) {
        for file in files {
            let this = self.clone();
            glib::spawn_future_local(async move {
                let reader = this.new_reader(Some(file.clone()), None);
                match read_message(&file).await {
                    Ok(msg) => {
                        reader.set_title(msg.subject().as_deref());
                        reader.viewer.show_file(msg, file.uri().to_string());
                    }
                    Err(e) => reader.viewer.show_error(&format!("Cannot open {}: {e}", display_name(&file))),
                }
            });
        }
    }

    /// Opens the shown message in a reader window.
    pub(super) fn pop_out(self: &Rc<Self>) {
        let Some((folder, uid)) = self.viewer.current() else { return };
        let reader = self.new_reader(None, Some((folder.clone(), uid.clone())));
        reader.set_title(folder.message_info(&uid).and_then(|i| i.subject()).as_deref());
        reader.viewer.show(folder, uid);
    }

    /// Readers of moved messages show them in their new place.
    pub(super) fn reader_moved(self: &Rc<Self>, from: &camel::Folder, uids: &[String], to: &camel::Folder, new_uids: &[Option<String>]) {
        for (uid, new) in uids.iter().zip(new_uids) {
            for r in showing(from, std::slice::from_ref(uid)) {
                r.moving.set(false);
                match new {
                    Some(new) => self.retarget(&r, to.clone(), new.clone()),
                    None => r.window.close(),
                }
            }
        }
    }

    /// From now on, shows the message at its place in an account: a
    /// file's imported copy, or a moved message.
    fn retarget(self: &Rc<Self>, r: &Rc<Reader>, folder: camel::Folder, uid: String) {
        let old = r.live.replace(Some((folder.clone(), uid.clone())));
        if let (Some((old, _)), Some(id)) = (old.as_ref(), r.watch.borrow_mut().take()) {
            old.disconnect(id);
        }
        if old.is_none() {
            self.reader_actions(r);
        } else {
            self.reader_place(r);
        }
        self.watch_live(r);
        r.viewer.show(folder, uid);
    }

    fn new_reader(self: &Rc<Self>, file: Option<gio::File>, live: Option<(camel::Folder, String)>) -> Rc<Reader> {
        let viewer = Viewer::new();
        viewer.set_gpg(self.gpg.clone());
        viewer.set_untrusted(file.is_some());
        if let Some(ctx) = self.contact_ctx.borrow().clone() {
            viewer.set_contact_ctx(ctx);
        }
        let weak = Rc::downgrade(self);
        viewer.set_own_addresses(move |folder| {
            let Some(this) = weak.upgrade() else { return Vec::new() };
            this.account_of(folder).map(|c| std::iter::once(c.account.sender()).chain(c.account.aliases()).collect()).unwrap_or_default()
        });
        let weak = Rc::downgrade(self);
        viewer.set_account_address(move |folder| {
            let this = weak.upgrade()?;
            this.account_of(folder).and_then(|c| c.account.address())
        });

        let header = adw::HeaderBar::builder().show_title(false).build();
        let buttons = ActionButtons::new();
        header.pack_start(&buttons.start);
        let more = gio::Menu::new();
        more.append(Some("_Print…"), Some("win.print"));
        more.append(Some("_Save as file…"), Some("win.save-message"));
        more.append(Some("Create _rule…"), Some("win.create-rule"));
        header.pack_end(&gtk::MenuButton::builder().icon_name("view-more-symbolic").tooltip_text("More").menu_model(&more).build());
        header.pack_end(&buttons.end);
        let banner = adw::Banner::new("");
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.add_top_bar(&banner);
        view.set_content(Some(&viewer.widget));
        view.add_bottom_bar(&adw::Clamp::builder().maximum_size(720).tightening_threshold(720).child(&reply_bar()).build());
        let window = adw::ApplicationWindow::builder()
            .application(&self.window.application().expect("application"))
            .default_width(820)
            .default_height(720)
            .content(&view)
            .build();

        let reader = Rc::new(Reader {
            window,
            viewer,
            buttons,
            banner,
            file,
            live: RefCell::new(live),
            watch: RefCell::new(None),
            moving: Cell::new(false),
        });
        self.reader_actions(&reader);
        self.watch_live(&reader);
        self.install_reader(&reader);
        READERS.with_borrow_mut(|r| r.push(reader.clone()));
        reader.window.present();
        reader
    }

    /// The window's actions, for a file or for a message in an account.
    fn reader_actions(self: &Rc<Self>, reader: &Rc<Reader>) {
        let group = gio::SimpleActionGroup::new();
        let add = |name: &str, enabled: bool, f: ReaderAction| {
            let a = gio::SimpleAction::new(name, None);
            a.set_enabled(enabled);
            let (w, r) = (Rc::downgrade(self), Rc::downgrade(reader));
            a.connect_activate(move |_, _| {
                if let (Some(w), Some(r)) = (w.upgrade(), r.upgrade()) {
                    r.banner.set_revealed(false);
                    f(&w, &r);
                }
            });
            group.add_action(&a);
        };
        let live = reader.live.borrow().is_some();
        add("print", true, Box::new(|_, r| r.viewer.print()));
        add("save-message", true, Box::new(|_, r| r.viewer.save_message()));
        add("create-rule", live, Box::new(|w, r| {
            let (w, r) = (w.clone(), r.clone());
            glib::spawn_future_local(async move {
                let host = r.window.clone().upcast();
                w.create_rule_from(&r.viewer, &host).await;
            });
        }));
        let reply = |all: bool| -> ReaderAction {
            Box::new(move |w, r| {
                if let Some(src) = w.reply_source(&r.viewer) {
                    w.window.present();
                    w.reply_with(src, all, None);
                }
            })
        };
        add("reply", true, reply(false));
        add("reply-all", true, reply(true));
        let forward = |attach: bool| -> ReaderAction {
            Box::new(move |w, r| {
                if let Some(src) = w.reply_source(&r.viewer) {
                    w.window.present();
                    w.forward_with(src, attach);
                }
            })
        };
        add("forward", true, forward(false));
        add("forward-attachment", true, forward(true));
        if live {
            for (name, op) in [
                ("move", Op::Move),
                ("archive", Op::Archive),
                ("junk", Op::Junk),
                ("not-junk", Op::NotJunk),
                ("restore", Op::Restore),
                ("delete", Op::Delete),
                ("trash", Op::Trash),
                ("delete-permanently", Op::DeletePermanently),
                ("toggle-read", Op::Read),
                ("toggle-star", Op::Star),
            ] {
                add(name, true, Box::new(move |w, r| {
                    if let Some(t) = w.reader_target(r) {
                        *w.dialog_host.borrow_mut() = Some(r.window.clone().upcast());
                        w.request(op, t);
                        r.update_flags();
                    }
                }));
            }
            for name in ["archive", "junk", "trash"] {
                reader.buttons.set_reason(name, None);
            }
            reader.buttons.set_move_tooltip("Move to folder");
        } else {
            add("move", true, Box::new(|w, r| {
                let Some(file) = r.file.clone() else { return };
                let (rw, ww) = (Rc::downgrade(r), Rc::downgrade(w));
                let report: import::ImportReport = Rc::new(move |text: String, at| {
                    let Some(r) = rw.upgrade() else { return };
                    r.banner.set_title(&text);
                    r.banner.set_revealed(true);
                    if let (Some((folder, uid)), Some(w)) = (at, ww.upgrade()) {
                        w.retarget(&r, folder, uid);
                    }
                });
                w.import_over(r.window.clone().upcast(), vec![file], None, report);
            }));
            for name in ["archive", "junk", "delete", "toggle-read", "toggle-star"] {
                add(name, false, Box::new(|_, _| {}));
            }
            for name in ["archive", "junk", "trash"] {
                reader.buttons.set_reason(name, Some(FROM_FILE));
            }
            reader.buttons.set_move_tooltip("Import to folder");
        }
        reader.window.insert_action_group("win", Some(&group));
        self.reader_place(reader);
    }

    /// A live message's reader closes once the message leaves its folder,
    /// unless Salutations is moving it.
    fn watch_live(self: &Rc<Self>, reader: &Rc<Reader>) {
        let Some((folder, uid)) = reader.live.borrow().clone() else { return };
        let weak = Rc::downgrade(reader);
        let id = folder.connect_changed(move |_, changes| {
            let Some(r) = weak.upgrade() else { return };
            if !changes.removed.contains(&uid) {
                r.update_flags();
            } else if !r.moving.get() {
                r.window.close();
            }
        });
        *reader.watch.borrow_mut() = Some(id);
    }

    fn install_reader(self: &Rc<Self>, reader: &Rc<Reader>) {
        let keys = gtk::ShortcutController::new();
        keys.set_scope(gtk::ShortcutScope::Managed);
        let weak = reader.window.downgrade();
        keys.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("<Control>w"),
            Some(gtk::CallbackAction::new(move |_, _| {
                if let Some(w) = weak.upgrade() {
                    w.close();
                }
                glib::Propagation::Stop
            })),
        ));
        reader.window.add_controller(keys);

        let (weak, main) = (Rc::downgrade(reader), Rc::downgrade(self));
        reader.window.connect_close_request(move |_| {
            let Some(r) = weak.upgrade() else { return glib::Propagation::Proceed };
            if let (Some((folder, _)), Some(id)) = (r.live.borrow().as_ref(), r.watch.borrow_mut().take()) {
                folder.disconnect(id);
            }
            READERS.with_borrow_mut(|list| list.retain(|x| !Rc::ptr_eq(x, &r)));
            // Opened only for files, the hidden main window ends the process
            // with the last reader.
            let last = READERS.with_borrow(|list| list.is_empty());
            if let Some(m) = main.upgrade()
                && last
                && !m.window.is_visible()
            {
                let w = m.window.clone();
                glib::idle_add_local_once(move || {
                    // GTK does not close a window that was never shown.
                    if w.is_realized() {
                        w.close();
                    } else {
                        w.destroy();
                    }
                });
            }
            glib::Propagation::Proceed
        });
    }

    fn reader_target(&self, r: &Reader) -> Option<Target> {
        let (folder, uid) = r.live.borrow().clone()?;
        let account = self.account_of(&folder)?;
        Some(Target { account, folder, uids: vec![uid], thread: false })
    }

    fn reader_place(&self, r: &Reader) {
        let Some((folder, _)) = r.live.borrow().clone() else {
            r.buttons.set_place(Place::Ordinary, true);
            r.buttons.set_flags(false, false);
            return;
        };
        if let Some(ctl) = self.account_of(&folder) {
            let has_junk = ctl.eng.special().as_ref().is_some_and(|s| s.junk.is_some());
            r.buttons.set_place(folder_place(&ctl, &folder), has_junk);
        }
        r.update_flags();
    }
}

impl Reader {
    fn set_title(&self, subject: Option<&str>) {
        let subject = subject.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("(No subject)");
        self.window.set_title(Some(subject));
    }

    fn update_flags(&self) {
        let Some((folder, uid)) = self.live.borrow().clone() else { return };
        let flags = folder.message_flags(&uid);
        self.buttons.set_flags(flags & SEEN == 0, flags & FLAGGED != 0);
    }
}

/// Reply, Reply all, and Forward, as under the message view.
fn reply_bar() -> gtk::Box {
    let bar = gtk::Box::builder().homogeneous(true).spacing(6).css_classes(["toolbar"]).build();
    let button = |icon: &str, label: &str, action: &str| {
        let (content, _) = crate::label_bar::content(icon, label, false);
        gtk::Button::builder().child(&content).action_name(action).tooltip_text(label).css_classes(["raised"]).build()
    };
    bar.append(&button("mail-reply-sender-symbolic", "Reply", "win.reply"));
    bar.append(&button("mail-reply-all-symbolic", "Reply all", "win.reply-all"));
    let menu = gio::Menu::new();
    menu.append(Some("Inline"), Some("win.forward"));
    menu.append(Some("As attachment"), Some("win.forward-attachment"));
    let (content, _) = crate::label_bar::content("mail-forward-symbolic", "Forward", false);
    bar.append(&gtk::MenuButton::builder().child(&content).menu_model(&menu).tooltip_text("Forward").css_classes(["raised"]).build());
    bar
}

fn display_name(file: &gio::File) -> String {
    file.basename().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| file.uri().to_string())
}

async fn read_message(file: &gio::File) -> Result<camel::MimeMessage, String> {
    let stream = file.read_future(glib::Priority::DEFAULT).await.map_err(|e| e.message().to_string())?;
    let msg = camel::MimeMessage::new();
    msg.construct_from_input_stream_future(&stream, glib::ffi::G_PRIORITY_DEFAULT)
        .await
        .map_err(|e| e.message().to_string())?;
    if msg.from().is_none() && msg.date().0 == 0 && msg.message_id().is_none() {
        return Err("not an email message".into());
    }
    Ok(msg)
}
