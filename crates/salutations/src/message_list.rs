//! The message list: threads as summary rows that expand while one of their
//! messages is selected.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use crate::mail::camel::{self, prelude::*};

use crate::message_object::{Away, MessageObject, Person, RowData, RowKind};
use salutations_core::ipc;

const SEEN: u32 = camel::MessageFlags::SEEN.bits();
const FLAGGED: u32 = camel::MessageFlags::FLAGGED.bits();
const DELETED: u32 = camel::MessageFlags::DELETED.bits();
const ATTACHMENTS: u32 = camel::MessageFlags::ATTACHMENTS.bits();
const ANSWERED: u32 = camel::MessageFlags::ANSWERED.bits();
/// The IMAP keyword for a forwarded message.
pub const FORWARDED: &str = "$Forwarded";

/// Space kept free of hover buttons at a row's right edge: a hovered
/// overlay scrollbar's width.
const SCROLLBAR_ROOM: i32 = 14;

/// Avatar layers drawn solid before the stack switches to fading.
const STACK_MAX: usize = 4;

#[derive(Debug, Clone)]
struct Msg {
    /// The list's key for the message (see [`MessageList::key`]).
    uid: String,
    /// The UID in its folder.
    raw: String,
    /// Index into the list's sources.
    src: usize,
    from: Person,
    date: i64,
    subject: String,
    preview: String,
    flags: u32,
    important: bool,
    forwarded: bool,
    verified: Option<Option<String>>,
    /// The summary's hash of the Message-ID; 0 without one.
    hash: u64,
    /// The user's labels on the message: full name and title.
    labels: Vec<(String, String)>,
    /// Listed with its thread from another folder of the account.
    away: Option<AwayMsg>,
}

#[derive(Debug, Clone)]
struct AwayMsg {
    path: String,
    icon: String,
    /// In Drafts.
    draft: bool,
}

#[derive(Debug, Clone)]
struct Thread {
    key: String,
    src: usize,
    /// In list order.
    msgs: Vec<Msg>,
}

impl Thread {
    /// The newest message in the list's own folder.
    fn newest(&self, newest_first: bool) -> &Msg {
        let found = if newest_first { self.own().next() } else { self.own().last() };
        found.unwrap_or(&self.msgs[0])
    }

    /// The messages in the list's own folder; actions and unread state
    /// leave the others out.
    fn own(&self) -> impl DoubleEndedIterator<Item = &Msg> {
        self.msgs.iter().filter(|m| m.away.is_none())
    }
}

/// A folder the list shows; the Unified Inbox has several.
#[derive(Clone)]
pub struct Source {
    pub folder: camel::Folder,
    /// The account's addresses, never counted as thread participants.
    pub own: Vec<String>,
    /// Shown by each row's date when there are several sources.
    pub label: Option<String>,
}

#[derive(Default)]
struct State {
    sources: Vec<Source>,
    threads: Vec<Thread>,
    expanded: Option<String>,
    newest_first: bool,
    threaded: bool,
    /// Position and row of the previous selection, to tell which way the
    /// cursor moved onto a summary row.
    last: Option<(u32, MessageObject)>,
}

type OpenHandler = Rc<dyn Fn(Option<(camel::Folder, String)>)>;
type ModeHandler = Rc<dyn Fn(bool)>;
/// Gets the messages a drag carries (UIDs, whole thread) and returns its
/// content, or None to refuse the drag.
type DragHandler = Rc<dyn Fn(camel::Folder, Vec<String>, bool) -> Option<gtk::gdk::ContentProvider>>;

pub struct MessageList {
    pub widget: gtk::ScrolledWindow,
    view: gtk::ListView,
    store: gio::ListStore,
    selection: gtk::SingleSelection,
    state: RefCell<State>,
    suppress: Cell<bool>,
    /// Rows changed since the last frame, so row positions are stale.
    settling: Rc<Cell<bool>>,
    /// The current selection change comes from a navigation key, not a
    /// click or tap. Reset after the key event.
    key_nav: Cell<bool>,
    /// Phone layout: the list is the only pane shown.
    compact: Cell<bool>,
    /// Bound row widgets, for keeping a row's screen position while rows
    /// above it are removed.
    rows: RefCell<HashMap<MessageObject, (glib::WeakRef<gtk::Widget>, glib::SignalHandlerId)>>,
    /// Row heights by shape, for placeholders.
    heights: Rc<RefCell<HashMap<Shape, i32>>>,
    on_open: RefCell<Option<OpenHandler>>,
    on_activate: RefCell<Option<Rc<dyn Fn()>>>,
    /// Selection mode: rows show checkboxes and clicks check messages.
    select_mode: Cell<bool>,
    /// Selection mode came from a right click, long press, or menu key,
    /// so it ends when nothing is left checked.
    quick_select: Cell<bool>,
    /// UIDs of the checked messages in the current folder.
    checked: RefCell<HashSet<String>>,
    /// Verification results read from offline copies, by UID; cleared
    /// with the folder.
    verified_cache: RefCell<HashMap<String, Option<String>>>,
    /// Asks the window to enter or leave selection mode.
    on_mode: RefCell<Option<ModeHandler>>,
    /// Called after the checked set changes.
    on_checked: RefCell<Option<Rc<dyn Fn()>>>,
    /// Shift+↑/↓ is moving the cursor: the row it lands on gets checked.
    extend: Cell<bool>,
    on_drag: RefCell<Option<DragHandler>>,
    /// Status shown instead of the preview, by UID (waiting drafts).
    notes: RefCell<HashMap<String, String>>,
    /// Messages left out of the list: those whose move is waiting for the
    /// server.
    hidden: RefCell<Option<HiddenFilter>>,
    filter: RefCell<Filter>,
    /// A message's user labels in a label account, as (full name, title).
    label_lookup: RefCell<Option<LabelLookup>>,
    /// Several sources may hold copies of one message, listed once.
    merge: Cell<bool>,
    /// The user labels on the listed messages before the label filter.
    present: RefCell<Vec<(String, String)>>,
    /// A row's quick action: the action, the row's messages, and whether
    /// they are a whole thread.
    on_quick: RefCell<Option<QuickHandler>>,
    /// The open folder is the archive, where Archive is not offered.
    in_archive: Cell<bool>,
    /// The open folder's messages are not to be changed: no quick actions.
    read_only: Cell<bool>,
    /// Messages that matched the filter since it was chosen. They stay
    /// listed after no longer matching, so reading a message in Unread
    /// does not take it out from under the user.
    kept: RefCell<HashSet<String>>,
    /// Messages of each source's threads in other folders, by the source's
    /// (account, folder); see [`crate::remote::related`].
    related: RefCell<HashMap<(String, String), Vec<crate::remote::Related>>>,
    /// Bumped by each request for `related`, so an older answer is dropped.
    related_gen: Cell<u64>,
    /// A folder's path and icon, by account and full name.
    folder_lookup: RefCell<Option<FolderLookup>>,
    me: RefCell<std::rc::Weak<MessageList>>,
}

type FolderLookup = Rc<dyn Fn(&str, &str) -> Option<(String, String)>>;
type HiddenFilter = Rc<dyn Fn(&camel::Folder, &str) -> bool>;
type LabelLookup = Rc<dyn Fn(&camel::Folder, u64) -> Vec<(String, String)>>;
type QuickHandler = Rc<dyn Fn(Quick, camel::Folder, Vec<String>, bool)>;

pub fn parse_from(raw: &str) -> Person {
    let addr = camel::InternetAddress::new();
    if addr.unformat(raw) > 0
        && let Some((name, email)) = addr.get(0)
    {
        return Person {
            name: name.map(|n| n.to_string()).unwrap_or_default(),
            email: email.map(|e| e.to_string()).unwrap_or_default(),
        };
    }
    Person { name: raw.to_string(), email: String::new() }
}

/// Which messages the list shows: each layer that is on narrows it.
/// Cleared when the folder changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub unread: bool,
    pub starred: bool,
    pub attachments: bool,
    /// Label folders by full name: a message passes with all of them.
    pub labels: Vec<String>,
}

impl Filter {
    pub fn active(&self) -> bool {
        self.unread || self.starred || self.attachments || !self.labels.is_empty()
    }

    fn matches(&self, m: &Msg) -> bool {
        let flags = m.flags;
        if (self.unread && flags & SEEN != 0) || (self.starred && flags & FLAGGED == 0) || (self.attachments && flags & ATTACHMENTS == 0) {
            return false;
        }
        self.labels.iter().all(|l| m.labels.iter().any(|(f, _)| f == l))
    }
}

/// The buttons a row shows under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quick {
    Read,
    Star,
    Archive,
    Delete,
}

/// What "Select read" and its siblings pick.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Read,
    Unread,
    Starred,
    Unstarred,
}

impl Kind {
    pub fn matches(self, unread: bool, starred: bool) -> bool {
        match self {
            Kind::Read => !unread,
            Kind::Unread => unread,
            Kind::Starred => starred,
            Kind::Unstarred => !starred,
        }
    }
}

fn msg_from_info(info: &camel::MessageInfo) -> Option<Msg> {
    let flags = info.flags();
    if flags & DELETED != 0 {
        return None;
    }
    let date = match info.date_received() {
        d if d > 0 => d,
        _ => info.date_sent(),
    };
    let uid = info.uid()?.to_string();
    Some(Msg {
        raw: uid.clone(),
        uid,
        src: 0,
        from: parse_from(&info.from().unwrap_or_default()),
        date,
        subject: info.subject().map(|s| s.to_string()).unwrap_or_default(),
        preview: info.preview().map(|p| salutations_core::render::clean_preview(&p)).unwrap_or_default(),
        flags,
        // Present only when Camel keeps these headers in the summary (see
        // salutations_core::summary_headers).
        important: salutations_core::compose::is_important(
            info.user_header("Importance").as_deref(),
            info.user_header("X-Priority").as_deref(),
        ),
        forwarded: camel::message_info_user_flag(info, FORWARDED),
        verified: info.user_header("Authentication-Results").map(|h| {
            let email = parse_from(&info.from().unwrap_or_default()).email;
            salutations_core::verify::parse(&h).verified_domain(&email)
        }),
        hash: info.message_id(),
        labels: Vec::new(),
        away: None,
    })
}

fn msg_from_related(info: &ipc::Info, away: AwayMsg) -> Option<Msg> {
    if info.flags & DELETED != 0 {
        return None;
    }
    Some(Msg {
        uid: info.uid.clone(),
        raw: info.uid.clone(),
        src: 0,
        from: parse_from(&info.from),
        date: if info.date_received > 0 { info.date_received } else { info.date_sent },
        subject: info.subject.clone(),
        preview: salutations_core::render::clean_preview(&info.preview),
        flags: info.flags,
        important: false,
        forwarded: false,
        verified: None,
        hash: info.message_id,
        labels: Vec::new(),
        away: Some(away),
    })
}

/// The list key of message `uid` of another folder, joining the thread of
/// source `src`.
fn away_key(src: usize, folder: &str, uid: &str) -> String {
    format!("\u{1e}{src}\u{1e}{folder}\u{1e}{uid}")
}

fn parse_away_key(key: &str) -> Option<(usize, &str, &str)> {
    let (src, rest) = key.strip_prefix('\u{1e}')?.split_once('\u{1e}')?;
    let (folder, uid) = rest.rsplit_once('\u{1e}')?;
    Some((src.parse().ok()?, folder, uid))
}

impl MessageList {
    pub fn new() -> Rc<Self> {
        let store = gio::ListStore::new::<MessageObject>();
        let selection = gtk::SingleSelection::builder()
            .model(&store)
            .autoselect(false)
            .can_unselect(true)
            .build();
        let view = gtk::ListView::builder().model(&selection).build();
        let widget = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&view)
            .build();
        let this = Rc::new(Self {
            widget,
            view,
            store,
            selection,
            state: RefCell::new(State { newest_first: true, threaded: true, ..Default::default() }),
            suppress: Cell::new(false),
            settling: Rc::new(Cell::new(false)),
            key_nav: Cell::new(false),
            compact: Cell::new(false),
            rows: RefCell::new(HashMap::new()),
            heights: Rc::default(),
            on_open: RefCell::new(None),
            on_activate: RefCell::new(None),
            select_mode: Cell::new(false),
            quick_select: Cell::new(false),
            checked: RefCell::new(HashSet::new()),
            verified_cache: RefCell::new(HashMap::new()),
            on_mode: RefCell::new(None),
            on_checked: RefCell::new(None),
            extend: Cell::new(false),
            on_drag: RefCell::new(None),
            notes: RefCell::new(HashMap::new()),
            hidden: RefCell::new(None),
            filter: RefCell::new(Filter::default()),
            label_lookup: RefCell::new(None),
            merge: Cell::new(false),
            present: RefCell::new(Vec::new()),
            on_quick: RefCell::new(None),
            in_archive: Cell::new(false),
            read_only: Cell::new(false),
            kept: RefCell::new(HashSet::new()),
            related: RefCell::new(HashMap::new()),
            related_gen: Cell::new(0),
            folder_lookup: RefCell::new(None),
            me: RefCell::new(std::rc::Weak::new()),
        });
        *this.me.borrow_mut() = Rc::downgrade(&this);
        this.view.set_factory(Some(&this.factory()));
        if let Some(settings) = gtk::Settings::default() {
            for property in ["gtk-font-name", "gtk-xft-dpi"] {
                let heights = this.heights.clone();
                settings.connect_notify_local(Some(property), move |_, _| heights.borrow_mut().clear());
            }
        }
        // Rows are rebuilt so their times follow a 12/24-hour switch.
        let weak = Rc::downgrade(&this);
        crate::clock::connect_changed(move || {
            if let Some(this) = weak.upgrade() {
                let keep = this.selected_uid();
                this.rebuild(keep, true);
            }
        });
        let weak = Rc::downgrade(&this);
        this.selection.connect_selected_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.selection_changed();
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&this);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            use gtk::gdk::Key as K;
            if [K::Up, K::Down, K::KP_Up, K::KP_Down, K::Page_Up, K::Page_Down, K::Home, K::End].contains(&key) {
                this.key_nav.set(true);
                let weak = Rc::downgrade(&this);
                glib::idle_add_local_once(move || {
                    if let Some(this) = weak.upgrade() {
                        this.key_nav.set(false);
                    }
                });
            }
            if let Some(p) = this.selection_key(key, mods) {
                return p;
            }
            // The context-menu keys start selection mode with the current
            // message checked, as a right click does.
            let menu_key = key == K::Menu || (key == K::F10 && mods == gtk::gdk::ModifierType::SHIFT_MASK);
            if menu_key {
                if let Some(row) = this.selection.selected_item().and_downcast::<MessageObject>() {
                    this.select_row(&row);
                }
                return glib::Propagation::Stop;
            }
            if !mods.is_empty() {
                return glib::Propagation::Proceed;
            }
            match key {
                gtk::gdk::Key::Left | gtk::gdk::Key::KP_Left => this.jump_in_thread(false),
                gtk::gdk::Key::Right | gtk::gdk::Key::KP_Right => this.jump_in_thread(true),
                _ => glib::Propagation::Proceed,
            }
        });
        this.view.add_controller(keys);
        let weak = Rc::downgrade(&this);
        this.view.connect_activate(move |_, pos| {
            let Some(this) = weak.upgrade() else { return };
            // A summary row is not a message; its double click only expands.
            let summary = this
                .store
                .item(pos)
                .and_downcast::<MessageObject>()
                .is_some_and(|o| o.data().kind == RowKind::Summary);
            if summary {
                return;
            }
            // Compact keyboard navigation only highlights; Enter opens.
            if this.compact.get() {
                this.key_nav.set(false);
                this.open_selected();
            }
            if let Some(cb) = this.on_activate.borrow().clone() {
                cb();
            }
        });
        this
    }

    pub fn connect_quick(&self, f: impl Fn(Quick, camel::Folder, Vec<String>, bool) + 'static) {
        *self.on_quick.borrow_mut() = Some(Rc::new(f));
    }

    pub fn set_in_archive(&self, on: bool) {
        self.in_archive.set(on);
    }

    pub fn set_read_only(&self, on: bool) {
        self.read_only.set(on);
    }

    fn quick(&self, row: &MessageObject, action: Quick) {
        let d = row.data();
        let (uids, thread) = match &d.uid {
            Some(uid) => (vec![uid.clone()], false),
            None => (self.thread_uids(&d.thread), true),
        };
        let cb = self.on_quick.borrow().clone();
        if let Some(cb) = cb
            && let Some((folder, uids)) = self.locate_all(&uids)
        {
            cb(action, folder, uids, thread);
        }
    }

    pub fn filter(&self) -> Filter {
        self.filter.borrow().clone()
    }

    pub fn set_filter(&self, filter: Filter) {
        if *self.filter.borrow() == filter {
            return;
        }
        *self.filter.borrow_mut() = filter;
        self.kept.borrow_mut().clear();
        self.reload(self.selected_uid());
        self.reveal_selected();
    }

    /// Reads each message's user labels with `f`; without it, messages
    /// have none.
    pub fn set_label_lookup(&self, f: impl Fn(&camel::Folder, u64) -> Vec<(String, String)> + 'static) {
        *self.label_lookup.borrow_mut() = Some(Rc::new(f));
    }

    /// The user labels on the listed messages, by title, ignoring the
    /// label filter.
    pub fn labels_present(&self) -> Vec<(String, String)> {
        self.present.borrow().clone()
    }

    pub fn is_empty(&self) -> bool {
        self.store.n_items() == 0
    }

    /// Called with the number of rows whenever it changes.
    pub fn connect_rows(&self, f: impl Fn(u32) + 'static) {
        self.store.connect_items_changed(move |store, _, _, _| f(store.n_items()));
    }

    /// Leaves out the messages `f` returns true for, from the next reload.
    pub fn set_hidden_filter(&self, f: impl Fn(&camel::Folder, &str) -> bool + 'static) {
        *self.hidden.borrow_mut() = Some(Rc::new(f));
    }

    /// Called with the folder and UID of the message to show, or None when
    /// nothing is selected.
    pub fn connect_open(&self, f: impl Fn(Option<(camel::Folder, String)>) + 'static) {
        *self.on_open.borrow_mut() = Some(Rc::new(f));
    }

    /// Enter or double click on a message row.
    pub fn connect_activate(&self, f: impl Fn() + 'static) {
        *self.on_activate.borrow_mut() = Some(Rc::new(f));
    }

    /// Starts selection mode, if it is off, and checks `row` (a whole
    /// thread for a thread's summary row); unchecks it when it is checked.
    fn select_row(&self, row: &MessageObject) {
        let (uids, _, selecting) = self.row_targets(row);
        if selecting {
            // `uids` is then every checked message; only this row's go.
            let d = row.data();
            let own = match &d.uid {
                Some(uid) => vec![uid.clone()],
                None => self.thread_uids(&d.thread),
            };
            let mut c = self.checked.borrow_mut();
            for u in &own {
                c.remove(u);
            }
            drop(c);
            self.sync_checks();
            return;
        }
        if !self.select_mode.get() {
            self.request_mode(true);
            // After the request: entering clears it.
            self.quick_select.set(true);
        }
        self.check(&uids);
    }

    /// Shows `notes` in place of those messages' previews, in italics.
    pub fn set_notes(&self, notes: HashMap<String, String>) {
        if *self.notes.borrow() == notes {
            return;
        }
        self.notes.replace(notes);
        for (row, (holder, _)) in self.rows.borrow().iter() {
            if let Some(holder) = holder.upgrade() {
                self.apply_note(row, &holder);
            }
        }
    }

    fn apply_note(&self, row: &MessageObject, holder: &gtk::Widget) {
        let note = row.data().uid.as_ref().and_then(|u| self.notes.borrow().get(u).cloned());
        let Some(widget) = holder_row(holder) else { return };
        let mut stack = vec![widget.clone()];
        while let Some(w) = stack.pop() {
            if w.has_css_class("preview")
                && let Some(label) = w.downcast_ref::<gtk::Label>()
            {
                match &note {
                    Some(n) => label.set_label(n),
                    None => label.set_label(&row.data().preview),
                }
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                c = child.next_sibling();
                stack.push(child);
            }
        }
        if note.is_some() {
            widget.add_css_class("waiting");
        } else {
            widget.remove_css_class("waiting");
        }
    }

    /// A row is dragged with the mouse or touchpad.
    pub fn connect_drag(&self, f: impl Fn(camel::Folder, Vec<String>, bool) -> Option<gtk::gdk::ContentProvider> + 'static) {
        *self.on_drag.borrow_mut() = Some(Rc::new(f));
    }

    /// The messages a menu or drag on `row` acts on, whether they are a
    /// whole thread, and whether they are the checked set.
    fn row_targets(&self, row: &MessageObject) -> (Vec<String>, bool, bool) {
        let d = row.data();
        if d.away.is_some() {
            return (Vec::new(), false, false);
        }
        let (uids, thread) = match &d.uid {
            Some(uid) => (vec![uid.clone()], false),
            None => (self.thread_uids(&d.thread), true),
        };
        let all_checked = !uids.is_empty() && {
            let checked = self.checked.borrow();
            uids.iter().all(|u| checked.contains(u))
        };
        // In selection mode a checked row stands for every checked message.
        if self.select_mode.get() && all_checked {
            return (self.checked_uids(), false, true);
        }
        (uids, thread, false)
    }

    /// The message to show after `uids` of `folder` leave the list: the
    /// next one in list order, else the previous one.
    pub fn neighbor(&self, folder: &camel::Folder, uids: &[String]) -> Option<String> {
        let uids: Vec<String> = uids.iter().filter_map(|u| self.key(folder, u)).collect();
        let st = self.state.borrow();
        let order: Vec<&str> = st.threads.iter().flat_map(|t| t.own().map(|m| m.uid.as_str())).collect();
        let last = order.iter().rposition(|u| uids.iter().any(|x| x == u))?;
        let first = order.iter().position(|u| uids.iter().any(|x| x == u))?;
        order[last + 1..]
            .iter()
            .chain(order[..first].iter().rev())
            .find(|u| !uids.iter().any(|x| x == *u))
            .map(|u| u.to_string())
    }

    /// Selects and opens `uid`, expanding its thread.
    pub fn open_uid(&self, uid: &str) {
        let key = {
            let st = self.state.borrow();
            st.threads
                .iter()
                .find(|t| t.msgs.len() > 1 && t.msgs.iter().any(|m| m.uid == uid))
                .map(|t| t.key.clone())
        };
        let expanded = self.state.borrow().expanded.clone();
        if expanded.is_some() && expanded != key {
            self.collapse(None);
        }
        if let Some(k) = &key
            && let Some(summary) = self.summary_position(k)
        {
            self.expand_if_needed(k, summary);
        }
        let pos = (0..self.store.n_items()).find(|&i| {
            self.store
                .item(i)
                .and_downcast::<MessageObject>()
                .is_some_and(|o| o.data().uid.as_deref() == Some(uid))
        });
        if let Some(pos) = pos {
            self.select(pos);
            self.emit_open(self.locate(uid));
        }
    }

    /// Selects and opens message `uid` of `folder`, when the list shows it.
    pub fn open_message(&self, folder: &camel::Folder, uid: &str) {
        if let Some(key) = self.key(folder, uid) {
            self.open_uid(&key);
        }
    }

    /// Phone layout: tapping a thread only expands it, and keyboard
    /// navigation highlights rows without opening them, so no message is
    /// loaded (and marked read) out of sight.
    pub fn set_compact(&self, compact: bool) {
        self.compact.set(compact);
    }

    /// Clears the selection without opening or clearing anything.
    pub fn unselect(&self) {
        self.suppress.set(true);
        self.selection.set_selected(gtk::INVALID_LIST_POSITION);
        self.suppress.set(false);
        self.state.borrow_mut().last = None;
    }

    /// Called with true or false when a key or click asks to enter or leave
    /// selection mode; the window then calls [`MessageList::set_select_mode`].
    pub fn connect_mode_request(&self, f: impl Fn(bool) + 'static) {
        *self.on_mode.borrow_mut() = Some(Rc::new(f));
    }

    pub fn connect_checked(&self, f: impl Fn() + 'static) {
        *self.on_checked.borrow_mut() = Some(Rc::new(f));
    }

    fn request_mode(&self, on: bool) {
        let cb = self.on_mode.borrow().clone();
        match cb {
            Some(cb) => cb(on),
            None => self.set_select_mode(on),
        }
    }

    pub fn select_mode(&self) -> bool {
        self.select_mode.get()
    }

    /// Entering keeps the open message's row as the cursor and checks
    /// nothing; leaving clears the checks and the cursor.
    pub fn set_select_mode(&self, on: bool) {
        if self.select_mode.replace(on) == on {
            return;
        }
        self.quick_select.set(false);
        if on {
            self.view.add_css_class("selection-mode");
        } else {
            self.view.remove_css_class("selection-mode");
            self.checked.borrow_mut().clear();
            self.unselect();
        }
        self.sync_checks();
    }


    pub fn checked_uids(&self) -> Vec<String> {
        self.checked.borrow().iter().cloned().collect()
    }

    /// The checked messages as (folder, UID).
    pub fn checked(&self) -> Vec<(camel::Folder, String)> {
        self.checked.borrow().iter().filter_map(|k| self.locate(k)).collect()
    }

    /// Checks `uids` in addition to those already checked.
    pub fn check(&self, uids: &[String]) {
        self.checked.borrow_mut().extend(uids.iter().cloned());
        self.sync_checks();
    }

    /// Checks or unchecks every message in the folder, expanded or not.
    pub fn set_all_checked(&self, on: bool) {
        {
            let st = self.state.borrow();
            let mut checked = self.checked.borrow_mut();
            checked.clear();
            if on {
                checked.extend(st.threads.iter().flat_map(|t| t.own().map(|m| m.uid.clone())));
            }
        }
        self.sync_checks();
    }

    /// Checks exactly the messages of `kind`, expanded or not.
    pub fn check_kind(&self, kind: Kind) {
        {
            let st = self.state.borrow();
            let mut checked = self.checked.borrow_mut();
            checked.clear();
            let all = st.threads.iter().flat_map(|t| t.own());
            checked.extend(all.filter(|m| kind.matches(m.flags & SEEN == 0, m.flags & FLAGGED != 0)).map(|m| m.uid.clone()));
        }
        self.sync_checks();
    }

    /// Updates every row's checkbox from the checked set and notifies.
    fn sync_checks(&self) {
        {
            let st = self.state.borrow();
            let checked = self.checked.borrow();
            for i in 0..self.store.n_items() {
                let Some(row) = self.store.item(i).and_downcast::<MessageObject>() else { continue };
                let d = row.data();
                let (all, some) = match &d.uid {
                    Some(uid) => {
                        let c = checked.contains(uid);
                        (c, c)
                    }
                    None => {
                        let t = st.threads.iter().find(|t| t.key == d.thread);
                        let n = t.map_or(0, |t| t.own().filter(|m| checked.contains(&m.uid)).count());
                        let total = t.map_or(0, |t| t.own().count());
                        (n == total && total > 0, n > 0)
                    }
                };
                if row.checked() != all {
                    row.set_checked(all);
                }
                if row.inconsistent() != (some && !all) {
                    row.set_inconsistent(some && !all);
                }
            }
        }
        let cb = self.on_checked.borrow().clone();
        if let Some(cb) = cb {
            cb();
        }
        if self.quick_select.get() && self.select_mode.get() && self.checked.borrow().is_empty() {
            self.request_mode(false);
        }
    }

    fn thread_uids(&self, key: &str) -> Vec<String> {
        self.state
            .borrow()
            .threads
            .iter()
            .find(|t| t.key == key)
            .map(|t| t.own().map(|m| m.uid.clone()).collect())
            .unwrap_or_default()
    }

    fn position_of(&self, row: &MessageObject) -> Option<u32> {
        (0..self.store.n_items()).find(|&i| self.store.item(i).and_downcast::<MessageObject>().as_ref() == Some(row))
    }

    /// Moves the cursor (the list's selection, which opens nothing in
    /// selection mode) without running selection_changed().
    fn set_cursor(&self, row: &MessageObject) {
        if let Some(p) = self.position_of(row) {
            self.suppress.set(true);
            self.selection.set_selected(p);
            self.suppress.set(false);
            self.view.scroll_to(p, gtk::ListScrollFlags::FOCUS, None);
            self.state.borrow_mut().last = Some((p, row.clone()));
        }
    }

    /// Collapses the expanded thread when `row` is outside it, keeping
    /// `row` where it is on screen.
    fn collapse_unless_in(&self, row: &MessageObject) {
        let expanded = self.state.borrow().expanded.clone();
        if expanded.is_some_and(|k| k != row.data().thread) {
            self.collapse(Some(row));
        }
    }

    /// Selection mode: the cursor landed on `row` from the keyboard or a
    /// click the list handled itself. Summary rows behave as in reading
    /// mode, without opening anything: ↓ onto one enters the thread at its
    /// first message, ↑ from its first message leaves it.
    fn cursor_moved(&self, pos: u32, row: &MessageObject) {
        let d = row.data().clone();
        let last = self.state.borrow().last.clone();
        let mut target = row.clone();
        if d.kind == RowKind::Summary {
            let open_here = self.state.borrow().expanded.as_deref() == Some(d.thread.as_str());
            let came_up = last.as_ref().is_some_and(|(p, l)| *p == pos + 1 && l.data().thread == d.thread);
            if open_here && came_up {
                self.collapse(None);
                if pos == 0 {
                    self.set_cursor(row);
                    return;
                }
                match self.store.item(pos - 1).and_downcast::<MessageObject>() {
                    Some(above) => return self.land_cursor(&above),
                    None => return,
                }
            }
            if !open_here {
                self.collapse(None);
            }
            let Some(summary) = self.summary_position(&d.thread) else { return };
            let summary = self.expand_if_needed(&d.thread, summary).unwrap_or(summary);
            let from_below = last.as_ref().is_some_and(|(p, _)| *p > pos);
            let child = if from_below { summary + d.count as u32 } else { summary + 1 };
            match self.store.item(child).and_downcast::<MessageObject>() {
                Some(c) => target = c,
                None => return,
            }
        } else {
            self.collapse_unless_in(row);
        }
        self.set_cursor(&target);
        if self.extend.get()
            && let Some(uid) = target.data().uid.clone()
        {
            self.checked.borrow_mut().insert(uid);
            self.sync_checks();
        }
    }

    fn land_cursor(&self, row: &MessageObject) {
        let Some(p) = self.position_of(row) else { return };
        self.cursor_moved(p, row);
    }

    /// Selection keys, handled before the list's own: Space, Shift+↑/↓,
    /// Ctrl+A, Shift+Ctrl+A, and Escape.
    fn selection_key(&self, key: gtk::gdk::Key, mods: gtk::gdk::ModifierType) -> Option<glib::Propagation> {
        use gtk::gdk::{Key as K, ModifierType as M};
        let ctrl = mods.contains(M::CONTROL_MASK);
        let shift = mods.contains(M::SHIFT_MASK);
        let stop = Some(glib::Propagation::Stop);
        match key {
            K::a | K::A if ctrl => {
                self.request_mode(true);
                self.set_all_checked(!shift);
                stop
            }
            K::Escape if self.select_mode.get() => {
                self.request_mode(false);
                stop
            }
            K::space | K::KP_Space if mods.is_empty() => {
                let row = self.selection.selected_item().and_downcast::<MessageObject>()?;
                let uid = row.data().uid.clone()?;
                self.request_mode(true);
                self.toggle(&uid);
                stop
            }
            K::Up | K::Down | K::KP_Up | K::KP_Down if shift && !ctrl => {
                // Checks the starting message, then lets the list move the
                // cursor; cursor_moved() checks where it lands.
                if let Some(uid) = self.selected_uid() {
                    self.request_mode(true);
                    self.checked.borrow_mut().insert(uid);
                    self.sync_checks();
                }
                if !self.select_mode.get() {
                    return None;
                }
                self.extend.set(true);
                let delta: i64 = if matches!(key, K::Up | K::KP_Up) { -1 } else { 1 };
                let pos = self.selection.selected() as i64 + delta;
                if pos >= 0 && (pos as u32) < self.store.n_items() {
                    self.selection.set_selected(pos as u32);
                }
                self.extend.set(false);
                stop
            }
            _ => None,
        }
    }

    fn toggle(&self, uid: &str) {
        {
            let mut c = self.checked.borrow_mut();
            if !c.remove(uid) {
                c.insert(uid.to_string());
            }
        }
        self.sync_checks();
    }

    /// Checks every message of `key`'s thread, or unchecks them all when
    /// all were already checked.
    fn toggle_thread(&self, key: &str) {
        let uids = self.thread_uids(key);
        {
            let mut c = self.checked.borrow_mut();
            if uids.iter().all(|u| c.contains(u)) {
                for u in &uids {
                    c.remove(u);
                }
            } else {
                c.extend(uids);
            }
        }
        self.sync_checks();
    }

    /// A click on `row` in selection mode, or with Ctrl or Shift held.
    /// `on_check` is a click on a summary row's checkbox.
    fn row_clicked(&self, row: &MessageObject, on_check: bool, ctrl: bool, shift: bool) {
        if !self.select_mode.get() {
            // Ctrl- or Shift-click from reading mode keeps the open message.
            let open = self.selected_uid();
            self.request_mode(true);
            if let Some(uid) = open {
                self.checked.borrow_mut().insert(uid);
            }
        }
        let d = row.data().clone();
        if shift {
            self.check_range(row);
            return;
        }
        let _ = ctrl;
        match d.kind {
            RowKind::Summary => {
                let open_here = self.state.borrow().expanded.as_deref() == Some(d.thread.as_str());
                if !open_here {
                    self.collapse(None);
                    if let Some(p) = self.summary_position(&d.thread) {
                        self.expand(&d.thread);
                        if let Some(r) = self.store.item(p).and_downcast::<MessageObject>() {
                            self.set_cursor(&r);
                        }
                    }
                    if !on_check {
                        self.sync_checks();
                        return;
                    }
                }
                self.toggle_thread(&d.thread);
            }
            RowKind::Single | RowKind::Child => {
                self.collapse_unless_in(row);
                self.set_cursor(row);
                if let Some(uid) = d.uid.as_ref().filter(|_| d.away.is_none()) {
                    self.toggle(uid);
                }
            }
        }
    }

    /// Shift-click: checks every message from the cursor to `row`,
    /// including all messages of collapsed threads in between.
    fn check_range(&self, row: &MessageObject) {
        let Some(to) = self.position_of(row) else { return };
        let from = self.state.borrow().last.as_ref().map_or(to, |(p, _)| *p);
        let (a, b) = (from.min(to), from.max(to));
        let expanded = self.state.borrow().expanded.clone();
        let mut add = Vec::new();
        for i in a..=b {
            let Some(r) = self.store.item(i).and_downcast::<MessageObject>() else { continue };
            let d = r.data();
            match (&d.uid, d.kind) {
                (Some(uid), _) if d.away.is_none() => add.push(uid.clone()),
                (None, RowKind::Summary) if expanded.as_deref() != Some(d.thread.as_str()) => {
                    add.extend(self.thread_uids(&d.thread));
                }
                _ => {}
            }
        }
        self.checked.borrow_mut().extend(add);
        self.set_cursor(row);
        self.sync_checks();
    }

    /// The folder shown, when the list shows exactly one.
    pub fn folder(&self) -> Option<camel::Folder> {
        let st = self.state.borrow();
        match st.sources.as_slice() {
            [s] => Some(s.folder.clone()),
            _ => None,
        }
    }

    pub fn shows(&self, folder: &camel::Folder) -> bool {
        self.state.borrow().sources.iter().any(|s| &s.folder == folder)
    }

    /// The list's key for message `uid` of `folder`: the UID itself when
    /// the list shows one folder.
    pub fn key(&self, folder: &camel::Folder, uid: &str) -> Option<String> {
        let st = self.state.borrow();
        let src = st.sources.iter().position(|s| &s.folder == folder)?;
        Some(make_key(st.sources.len(), src, uid))
    }

    /// The folder and UID of the message with list key `key`.
    pub fn locate(&self, key: &str) -> Option<(camel::Folder, String)> {
        let st = self.state.borrow();
        if let Some((src, folder, uid)) = parse_away_key(key) {
            let account = st.sources.get(src)?.folder.account_uid().to_string();
            drop(st);
            return Some((camel::Folder::open_sync(&account, folder).ok()?, uid.to_string()));
        }
        if let [s] = st.sources.as_slice() {
            return Some((s.folder.clone(), key.to_string()));
        }
        let (src, uid) = key.split_once('\u{1f}')?;
        let s = st.sources.get(src.parse::<usize>().ok()?)?;
        Some((s.folder.clone(), uid.to_string()))
    }

    /// The folder of `keys` and their UIDs, when they are all in one folder.
    fn locate_all(&self, keys: &[String]) -> Option<(camel::Folder, Vec<String>)> {
        let mut folder = None;
        let mut uids = Vec::new();
        for k in keys {
            let (f, u) = self.locate(k)?;
            if folder.as_ref().is_some_and(|x| x != &f) {
                return None;
            }
            folder = Some(f);
            uids.push(u);
        }
        folder.map(|f| (f, uids))
    }

    pub fn set_folder(&self, folder: Option<&camel::Folder>, own: Vec<String>) {
        let sources = folder.map(|f| vec![Source { folder: f.clone(), own, label: None }]).unwrap_or_default();
        self.set_sources(sources);
    }

    /// Lists `sources` with `filter`; a message held by several of them
    /// is listed once when `merge`.
    pub fn set_sources_filtered(&self, sources: Vec<Source>, merge: bool, filter: Filter) {
        self.merge.set(merge);
        {
            let mut st = self.state.borrow_mut();
            st.sources = sources;
            self.verified_cache.borrow_mut().clear();
            *self.filter.borrow_mut() = filter;
            self.kept.borrow_mut().clear();
            st.expanded = None;
            st.last = None;
        }
        self.checked.borrow_mut().clear();
        if self.select_mode.get() {
            self.request_mode(false);
        }
        self.reload(None);
        self.emit_open(None);
        self.request_related();
    }

    pub fn set_sources(&self, sources: Vec<Source>) {
        self.merge.set(false);
        {
            let mut st = self.state.borrow_mut();
            st.sources = sources;
            self.verified_cache.borrow_mut().clear();
            *self.filter.borrow_mut() = Filter::default();
            self.kept.borrow_mut().clear();
            st.expanded = None;
            st.last = None;
        }
        self.checked.borrow_mut().clear();
        if self.select_mode.get() {
            self.request_mode(false);
        }
        self.reload(None);
        self.emit_open(None);
        self.request_related();
    }

    pub fn set_order(&self, newest_first: bool, threaded: bool) {
        let keep = self.selected_uid();
        {
            let mut st = self.state.borrow_mut();
            st.newest_first = newest_first;
            st.threaded = threaded;
        }
        self.reload(keep);
        self.reveal_selected();
        self.request_related();
    }

    /// Looks up the folder path and icon shown on messages from other
    /// folders.
    pub fn set_folder_lookup(&self, f: impl Fn(&str, &str) -> Option<(String, String)> + 'static) {
        *self.folder_lookup.borrow_mut() = Some(Rc::new(f));
    }

    /// Asks again for the threads' messages in other folders of `account`.
    pub fn refresh_related(&self, account: &str) {
        if self.state.borrow().sources.iter().any(|s| s.folder.account_uid() == account) {
            self.request_related();
        }
    }

    fn request_related(&self) {
        let Some(this) = self.me.borrow().upgrade() else { return };
        let generation = self.related_gen.get() + 1;
        self.related_gen.set(generation);
        let (sources, threaded) = {
            let st = self.state.borrow();
            (st.sources.iter().map(|s| s.folder.clone()).collect::<Vec<_>>(), st.threaded)
        };
        if !threaded {
            return;
        }
        glib::spawn_future_local(async move {
            let mut found = Vec::new();
            for f in &sources {
                let list = crate::remote::related(f).await;
                found.push(((f.account_uid().to_string(), f.full_name().map(|n| n.to_string()).unwrap_or_default()), list));
            }
            if this.related_gen.get() != generation {
                return;
            }
            let changed = {
                let mut related = this.related.borrow_mut();
                let mut changed = false;
                for (k, list) in found {
                    if related.get(&k) != Some(&list) {
                        related.insert(k, list);
                        changed = true;
                    }
                }
                changed
            };
            if changed {
                this.reload(this.selected_uid());
            }
        });
    }

    fn reveal_selected(&self) {
        let p = self.selection.selected();
        if p != gtk::INVALID_LIST_POSITION {
            self.view.scroll_to(p, gtk::ListScrollFlags::NONE, None);
        }
    }

    pub fn selected_uid(&self) -> Option<String> {
        self.selection
            .selected_item()
            .and_downcast::<MessageObject>()
            .and_then(|o| o.data().uid.clone())
    }

    /// Rebuilds the rows from the folder summary, keeping `keep` selected
    /// (and its thread expanded) when it still exists.
    pub fn reload(&self, keep: Option<String>) {
        self.rebuild(keep, false);
    }

    /// `all` replaces every row, even those that look unchanged.
    fn rebuild(&self, keep: Option<String>, all: bool) {
        self.load_threads();
        {
            let st = self.state.borrow();
            let all: HashSet<&str> = st.threads.iter().flat_map(|t| t.msgs.iter().map(|m| m.uid.as_str())).collect();
            self.checked.borrow_mut().retain(|u| all.contains(u.as_str()));
        }
        let keep_thread = keep.as_ref().and_then(|uid| {
            let st = self.state.borrow();
            st.threads
                .iter()
                .find(|t| t.msgs.len() > 1 && t.msgs.iter().any(|m| &m.uid == uid))
                .map(|t| t.key.clone())
        });
        self.state.borrow_mut().expanded = keep_thread;
        let new = self.build_rows();
        let old: Vec<MessageObject> =
            (0..self.store.n_items()).filter_map(|i| self.store.item(i).and_downcast()).collect();
        let same = |a: &MessageObject, b: &MessageObject| !all && a.same_as(b);
        let head = old.iter().zip(&new).take_while(|(a, b)| same(a, b)).count();
        let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| same(a, b)).count();
        // GTK scrolls to the first row when the focused row goes away, so
        // focus moves first to the row that will take its place.
        let focus = self.view.root().and_then(|r| r.focus());
        let item_widget = |o: &MessageObject| self.rows.borrow().get(o).and_then(|(h, _)| h.upgrade()).and_then(|h| h.parent());
        let focused = focus.and_then(|f| old.iter().position(|o| item_widget(o).as_ref() == Some(&f)));
        if focused.is_some_and(|p| p >= head && p < old.len() - tail)
            && let Some(w) = old[..head].last().or(old[old.len() - tail..].first()).and_then(item_widget)
        {
            w.grab_focus();
        }
        if head + tail < old.len().max(new.len()) && !self.settling.replace(true) {
            let settling = self.settling.clone();
            after_paint(self.view.upcast_ref(), move || settling.set(false));
        }
        self.suppress.set(true);
        self.store.splice(head as u32, (old.len() - head - tail) as u32, &new[head..new.len() - tail]);
        let rows: Vec<MessageObject> = old[..head]
            .iter()
            .chain(&new[head..new.len() - tail])
            .chain(&old[old.len() - tail..])
            .cloned()
            .collect();
        let pos = keep.and_then(|uid| {
            rows.iter()
                .position(|r| r.data().uid.as_deref() == Some(uid.as_str()))
        });
        match pos {
            Some(p) => {
                self.selection.set_selected(p as u32);
                self.state.borrow_mut().last = Some((p as u32, rows[p].clone()));
            }
            None => {
                self.selection.set_selected(gtk::INVALID_LIST_POSITION);
                self.state.borrow_mut().last = None;
            }
        }
        self.suppress.set(false);
        self.sync_checks();
    }

    /// Applies new flags from `folder`'s summary to existing rows, and
    /// reloads when a preview arrived.
    pub fn refresh_flags(&self, folder: &camel::Folder, uids: &[String]) {
        let uids: Vec<String> = uids.iter().filter_map(|u| self.key(folder, u)).collect();
        let mut touched_threads = Vec::new();
        let mut previews = false;
        {
            let mut st = self.state.borrow_mut();
            for t in st.threads.iter_mut() {
                for m in t.msgs.iter_mut() {
                    if uids.contains(&m.uid) {
                        let info = folder.message_info(&m.raw);
                        m.flags = folder.message_flags(&m.raw);
                        m.forwarded = info.as_ref().is_some_and(|i| camel::message_info_user_flag(i, FORWARDED));
                        previews |= m.preview.is_empty() && info.and_then(|i| i.preview()).is_some_and(|p| !p.is_empty());
                        touched_threads.push(t.key.clone());
                    }
                }
            }
        }
        if previews {
            self.reload(self.selected_uid());
            return;
        }
        let st = self.state.borrow();
        for i in 0..self.store.n_items() {
            let Some(row) = self.store.item(i).and_downcast::<MessageObject>() else { continue };
            let d = row.data();
            match d.kind {
                RowKind::Summary if touched_threads.contains(&d.thread) => {
                    if let Some(t) = st.threads.iter().find(|t| t.key == d.thread) {
                        row.set_unread(t.own().any(|m| m.flags & SEEN == 0));
                        row.set_starred(t.own().any(|m| m.flags & FLAGGED != 0));
                        row.set_answered(t.own().any(|m| m.flags & ANSWERED != 0));
                        row.set_forwarded(t.own().any(|m| m.forwarded));
                    }
                }
                RowKind::Single | RowKind::Child => {
                    if let Some(m) = d
                        .uid
                        .as_ref()
                        .filter(|u| uids.contains(u))
                        .and_then(|u| st.threads.iter().find(|t| t.key == d.thread)?.msgs.iter().find(|m| &m.uid == u))
                    {
                        row.set_unread(m.flags & SEEN == 0);
                        row.set_starred(m.flags & FLAGGED != 0);
                        row.set_answered(m.flags & ANSWERED != 0);
                        row.set_forwarded(m.forwarded);
                    }
                }
                _ => {}
            }
        }
    }

    fn load_threads(&self) {
        let mut st = self.state.borrow_mut();
        let sources = st.sources.clone();
        let (newest_first, threaded) = (st.newest_first, st.threaded);
        let hidden = self.hidden.borrow().clone();
        let lookup = self.label_lookup.borrow().clone();
        let n = sources.len();
        let mut threads: Vec<Thread> = Vec::new();
        for (src, source) in sources.iter().enumerate() {
            let folder = &source.folder;
            let shown = |uid: &str| !hidden.as_ref().is_some_and(|h| h(folder, uid));
            let tag = |mut m: Msg| {
                m.src = src;
                m.uid = make_key(n, src, &m.raw);
                if let Some(l) = &lookup {
                    m.labels = l(folder, m.hash);
                }
                m
            };
            if threaded {
                threads.extend(camel::thread_folder(folder).into_iter().filter_map(|root| {
                    let msgs: Vec<Msg> =
                        root.flatten().iter().filter_map(msg_from_info).filter(|m| shown(&m.raw)).map(tag).collect();
                    let key = make_key(n, src, root.info.uid()?.as_str());
                    (!msgs.is_empty()).then_some(Thread { key, src, msgs })
                }));
            } else {
                threads.extend(
                    folder
                        .uids()
                        .iter()
                        .filter_map(|uid| folder.message_info(uid))
                        .filter_map(|info| msg_from_info(&info))
                        .filter(|m| shown(&m.raw))
                        .map(tag)
                        .map(|m| Thread { key: m.uid.clone(), src, msgs: vec![m] }),
                );
            }
        }
        // Copies of one message in several sources are listed once.
        if self.merge.get() && n > 1 {
            let mut seen = HashSet::new();
            for t in threads.iter_mut() {
                t.msgs.retain(|m| m.hash == 0 || seen.insert(m.hash));
            }
            threads.retain(|t| !t.msgs.is_empty());
        }
        {
            let mut present: Vec<(String, String)> = Vec::new();
            for m in threads.iter().flat_map(|t| &t.msgs) {
                for l in &m.labels {
                    if !present.contains(l) {
                        present.push(l.clone());
                    }
                }
            }
            present.sort_by_key(|(f, t)| salutations_core::labels::order_key(f, t));
            *self.present.borrow_mut() = present;
        }
        // A thread is listed whole when any of its messages passes.
        let filter = self.filter.borrow().clone();
        if filter.active() {
            let mut kept = self.kept.borrow_mut();
            threads.retain(|t| {
                let hit = t.msgs.iter().any(|m| filter.matches(m) || kept.contains(&m.uid));
                if hit {
                    kept.extend(t.msgs.iter().filter(|m| filter.matches(m)).map(|m| m.uid.clone()));
                }
                hit
            });
        }
        if threaded {
            self.attach_related(&mut threads, &sources);
        }
        for t in threads.iter_mut() {
            t.msgs.sort_by_key(|m| m.date);
            if newest_first {
                t.msgs.reverse();
            }
        }
        threads.sort_by_key(|t| t.newest(newest_first).date);
        if newest_first {
            threads.reverse();
        }
        st.threads = threads;
    }

    /// Adds each thread's messages from other folders.
    fn attach_related(&self, threads: &mut [Thread], sources: &[Source]) {
        let related = self.related.borrow();
        if related.is_empty() {
            return;
        }
        let lookup = self.folder_lookup.borrow().clone();
        let n = sources.len();
        let by_key: HashMap<String, usize> = threads.iter().enumerate().map(|(i, t)| (t.key.clone(), i)).collect();
        let mut listed: HashSet<u64> = threads.iter().flat_map(|t| t.msgs.iter().map(|m| m.hash)).filter(|&h| h != 0).collect();
        for (src, source) in sources.iter().enumerate() {
            let account = source.folder.account_uid();
            let name = source.folder.full_name().map(|n| n.to_string()).unwrap_or_default();
            let Some(list) = related.get(&(account.to_string(), name)) else { continue };
            for (root, folder, role, info) in list {
                let Some(&i) = by_key.get(&make_key(n, src, root)) else { continue };
                if info.message_id != 0 && !listed.insert(info.message_id) {
                    continue;
                }
                let (path, icon) = lookup
                    .as_ref()
                    .and_then(|l| l(account, folder))
                    .unwrap_or_else(|| (folder.clone(), "folder-symbolic".to_string()));
                let away = AwayMsg { path, icon, draft: role == "drafts" };
                let Some(mut m) = msg_from_related(info, away) else { continue };
                m.src = src;
                m.uid = away_key(src, folder, &info.uid);
                threads[i].msgs.push(m);
            }
        }
    }

    fn build_rows(&self) -> Vec<MessageObject> {
        let st = self.state.borrow();
        // Labels the filter asks for are on every row, so rows leave them out.
        let filtered = self.filter.borrow().labels.clone();
        let mut rows = Vec::new();
        for t in &st.threads {
            let source = &st.sources[t.src];
            let label = source.label.as_deref();
            let pills = |msgs: &[&Msg]| -> Vec<String> {
                let mut out: Vec<(String, String)> = Vec::new();
                for m in msgs {
                    for (f, title) in &m.labels {
                        if !filtered.contains(f) && !out.iter().any(|(_, t)| t == title) {
                            out.push((f.clone(), title.clone()));
                        }
                    }
                }
                out.sort_by_key(|(f, t)| salutations_core::labels::order_key(f, t));
                out.into_iter().map(|(_, t)| t).collect()
            };
            let with = |row: MessageObject, labels: Vec<String>| {
                if labels.is_empty() {
                    return row;
                }
                let mut d = row.data().clone();
                d.labels = labels;
                MessageObject::new(d, row.unread(), row.starred()).responded(row.answered(), row.forwarded())
            };
            if t.msgs.len() == 1 {
                rows.push(with(single_row(&t.msgs[0], RowKind::Single, &t.key, label), pills(&[&t.msgs[0]])));
                continue;
            }
            let all: Vec<&Msg> = t.msgs.iter().collect();
            rows.push(with(summary_row(t, st.newest_first, &source.own, label), pills(&all)));
            if st.expanded.as_deref() == Some(t.key.as_str()) {
                rows.extend(t.msgs.iter().map(|m| with(single_row(m, RowKind::Child, &t.key, label), pills(&[m]))));
            }
        }
        rows
    }

    fn summary_position(&self, key: &str) -> Option<u32> {
        (0..self.store.n_items()).find(|&i| {
            self.store
                .item(i)
                .and_downcast::<MessageObject>()
                .is_some_and(|o| o.data().kind == RowKind::Summary && o.data().thread == key)
        })
    }

    /// Inserts the thread's messages under its summary row; returns the
    /// summary's position.
    fn expand(&self, key: &str) -> Option<u32> {
        let pos = self.summary_position(key)?;
        let children: Vec<MessageObject> = {
            let st = self.state.borrow();
            let t = st.threads.iter().find(|t| t.key == key)?;
            let label = st.sources[t.src].label.as_deref();
            t.msgs.iter().map(|m| single_row(m, RowKind::Child, key, label)).collect()
        };
        self.store.splice(pos + 1, 0, &children);
        self.state.borrow_mut().expanded = Some(key.to_string());
        Some(pos)
    }

    /// Removes the expanded thread's message rows, keeping `anchor` at the
    /// same height on screen when rows above it disappear.
    fn collapse(&self, anchor: Option<&MessageObject>) {
        let Some(key) = self.state.borrow_mut().expanded.take() else { return };
        let Some(pos) = self.summary_position(&key) else { return };
        let mut n = 0;
        while let Some(o) = self.store.item(pos + 1 + n).and_downcast::<MessageObject>() {
            if o.data().kind != RowKind::Child || o.data().thread != key {
                break;
            }
            n += 1;
        }
        let before = anchor.and_then(|a| self.row_y(a));
        self.store.splice(pos + 1, n, &[] as &[MessageObject]);
        if let (Some(a), Some(y0)) = (anchor.cloned(), before) {
            let view = self.view.clone();
            let scrolled = self.widget.clone();
            let rows = self.rows.borrow().get(&a).map(|(w, _)| w.clone());
            glib::idle_add_local_once(move || {
                let Some(w) = rows.and_then(|w| w.upgrade()) else { return };
                if let Some(p) = w.compute_point(&view, &gtk::graphene::Point::new(0.0, 0.0)) {
                    let adj = scrolled.vadjustment();
                    adj.set_value(adj.value() + (p.y() as f64 - y0));
                }
            });
        }
    }

    fn row_y(&self, row: &MessageObject) -> Option<f64> {
        let w = self.rows.borrow().get(row)?.0.upgrade()?;
        w.compute_point(&self.view, &gtk::graphene::Point::new(0.0, 0.0))
            .map(|p| p.y() as f64)
    }

    fn select(&self, pos: u32) {
        self.suppress.set(true);
        self.selection.set_selected(pos);
        self.suppress.set(false);
        let row = self.store.item(pos).and_downcast::<MessageObject>();
        if self.settling.get() {
            // GTK keeps a row it scrolls to where it was drawn last, which
            // would push the rows above it down.
            let (view, store, row) = (self.view.clone(), self.store.clone(), row.clone());
            after_paint(self.view.upcast_ref(), move || {
                if let Some(p) = (0..store.n_items()).find(|&i| store.item(i).and_downcast::<MessageObject>() == row) {
                    view.scroll_to(p, gtk::ListScrollFlags::FOCUS, None);
                }
            });
        } else {
            self.view.scroll_to(pos, gtk::ListScrollFlags::FOCUS, None);
        }
        if let Some(row) = row {
            self.state.borrow_mut().last = Some((pos, row));
        }
    }

    fn selection_changed(&self) {
        if self.suppress.get() {
            return;
        }
        let pos = self.selection.selected();
        let Some(row) = self.selection.selected_item().and_downcast::<MessageObject>() else {
            self.state.borrow_mut().last = None;
            self.emit_open(None);
            return;
        };
        let d = row.data().clone();
        let expanded = self.state.borrow().expanded.clone();
        if self.select_mode.get() {
            self.cursor_moved(pos, &row);
            return;
        }
        match d.kind {
            RowKind::Summary => {
                let key_nav = self.key_nav.get();
                let last = self.state.borrow().last.clone();
                let open_here = expanded.as_deref() == Some(d.thread.as_str());
                let came_up = key_nav
                    && last.as_ref().is_some_and(|(p, last)| {
                        *p == pos + 1 && last.data().kind == RowKind::Child && last.data().thread == d.thread
                    });
                if open_here && !key_nav {
                    // A tap on an open thread's summary changes nothing.
                    match last {
                        Some((p, _)) => {
                            self.suppress.set(true);
                            self.selection.set_selected(p);
                            self.suppress.set(false);
                        }
                        None => self.unselect(),
                    }
                    return;
                }
                if self.compact.get() && !key_nav {
                    if expanded.is_some() {
                        self.collapse(None);
                    }
                    if let Some(summary) = self.summary_position(&d.thread) {
                        self.expand_if_needed(&d.thread, summary);
                    }
                    self.unselect();
                    return;
                }
                if came_up && open_here {
                    // ↑ from the thread's first message leaves the thread.
                    if pos == 0 {
                        self.select(1);
                        return;
                    }
                    self.collapse(None);
                    self.land_on(pos - 1);
                    return;
                }
                let mut summary = pos;
                if expanded.as_deref().is_some_and(|k| k != d.thread) {
                    self.collapse(None);
                    summary = self.summary_position(&d.thread).unwrap_or(pos);
                }
                let Some(summary) = self.expand_if_needed(&d.thread, summary) else { return };
                let offset = {
                    let st = self.state.borrow();
                    st.threads
                        .iter()
                        .find(|t| t.key == d.thread)
                        .and_then(|t| {
                            let own = |m: &Msg| m.away.is_none();
                            if st.newest_first { t.msgs.iter().position(own) } else { t.msgs.iter().rposition(own) }
                        })
                        .unwrap_or(0)
                };
                let target = summary + 1 + offset as u32;
                self.select(target);
                self.open_selected();
            }
            RowKind::Single | RowKind::Child => {
                if expanded.is_some_and(|k| k != d.thread) {
                    self.collapse(Some(&row));
                    if let Some(p) = (0..self.store.n_items()).find(|&i| {
                        self.store.item(i).and_downcast::<MessageObject>().as_ref() == Some(&row)
                    }) {
                        self.select(p);
                    }
                } else {
                    self.state.borrow_mut().last = Some((pos, row.clone()));
                }
                self.open_selected();
            }
        }
    }

    /// Selects `pos` as if the user had moved there, so a summary row
    /// expands.
    fn land_on(&self, pos: u32) {
        self.state.borrow_mut().last = None;
        self.suppress.set(true);
        self.selection.set_selected(pos);
        self.suppress.set(false);
        self.selection_changed();
    }

    /// ← and →: the top or bottom message of the expanded thread.
    fn jump_in_thread(&self, bottom: bool) -> glib::Propagation {
        let Some(row) = self.selection.selected_item().and_downcast::<MessageObject>() else {
            return glib::Propagation::Proceed;
        };
        if row.data().kind != RowKind::Child {
            return glib::Propagation::Stop;
        }
        let Some(summary) = self.summary_position(&row.data().thread) else {
            return glib::Propagation::Stop;
        };
        let count = self
            .state
            .borrow()
            .threads
            .iter()
            .find(|t| t.key == row.data().thread)
            .map_or(0, |t| t.msgs.len() as u32);
        let target = if bottom { summary + count } else { summary + 1 };
        if target != self.selection.selected() && count > 0 {
            self.select(target);
            self.open_selected();
        }
        glib::Propagation::Stop
    }

    fn expand_if_needed(&self, key: &str, summary: u32) -> Option<u32> {
        if self.state.borrow().expanded.as_deref() == Some(key) {
            return Some(summary);
        }
        self.expand(key)
    }

    fn open_selected(&self) {
        if self.compact.get() && self.key_nav.get() {
            return;
        }
        let Some(key) = self.selected_uid() else { return self.emit_open(None) };
        if let Some((src, folder, uid)) = parse_away_key(&key) {
            let Some(account) = self.state.borrow().sources.get(src).map(|s| s.folder.account_uid().to_string()) else { return };
            let Some(this) = self.me.borrow().upgrade() else { return };
            let (folder, uid) = (folder.to_string(), uid.to_string());
            glib::spawn_future_local(async move {
                let Ok(f) = camel::Folder::open(&account, &folder).await else { return };
                if this.selected_uid().as_deref() == Some(key.as_str()) {
                    this.emit_open(Some((f, uid)));
                }
            });
            return;
        }
        let target = self.locate(&key);
        self.emit_open(target);
    }

    fn emit_open(&self, target: Option<(camel::Folder, String)>) {
        let cb = self.on_open.borrow().clone();
        if let Some(cb) = cb {
            cb(target);
        }
    }

    fn factory(self: &Rc<Self>) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        let weak = Rc::downgrade(self);
        factory.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("list item");
            let holder = crate::row_holder::RowHolder::new();
            holder.add_overlay(&quick_actions(weak.clone(), item, &holder));
            let (fill_list, fill_item) = (weak.clone(), item.downgrade());
            holder.connect_fill(move |holder| {
                let (Some(this), Some(row)) =
                    (fill_list.upgrade(), fill_item.upgrade().and_then(|i| i.item()).and_downcast::<MessageObject>())
                else {
                    return;
                };
                this.fill(&row, holder);
            });
            // Capture phase, so a claimed press never reaches the list's handler
            // and moves the selection.
            let click = gtk::GestureClick::new();
            click.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = weak.clone();
            let ctx_weak = weak.clone();
            let ctx_drag = weak.clone();
            let item_weak = item.downgrade();
            let h = holder.downgrade();
            // A claimed press acts on release, so a long press (which ends
            // the same touch) can replace it.
            let pending: Rc<Cell<Option<(bool, bool, bool)>>> = Rc::new(Cell::new(None));
            let long_fired = Rc::new(Cell::new(false));
            // A tap on the highlighted row changes no selection, so it opens
            // the row itself.
            let tapped_selected = Rc::new(Cell::new(false));
            let (p, lf, ts, press_item) = (pending.clone(), long_fired.clone(), tapped_selected.clone(), item.downgrade());
            click.connect_pressed(move |g, n, x, y| {
                p.set(None);
                lf.set(false);
                ts.set(false);
                let (Some(this), Some(holder)) = (weak.upgrade(), h.upgrade()) else { return };
                let mods = g.current_event_state();
                let ctrl = mods.contains(gtk::gdk::ModifierType::CONTROL_MASK);
                let shift = mods.contains(gtk::gdk::ModifierType::SHIFT_MASK);
                if !this.select_mode.get() && !ctrl && !shift {
                    ts.set(
                        n == 1
                            && this.compact.get()
                            && press_item.upgrade().and_then(|i| i.item()).is_some_and(|i| Some(i) == this.selection.selected_item()),
                    );
                    return;
                }
                g.set_state(gtk::EventSequenceState::Claimed);
                if n > 1 {
                    return;
                }
                let on_check = row_check(holder.upcast_ref())
                    .filter(|_| this.select_mode.get())
                    .and_then(|c| c.compute_bounds(&holder))
                    .is_some_and(|b| b.contains_point(&gtk::graphene::Point::new(x as f32, y as f32)));
                p.set(Some((on_check, ctrl, shift)));
            });
            let (p, lf, w2) = (pending.clone(), long_fired.clone(), ctx_weak.clone());
            click.connect_released(move |_, _, _, _| {
                let (Some(this), Some(item)) = (w2.upgrade(), item_weak.upgrade()) else { return };
                let Some(row) = item.item().and_downcast::<MessageObject>() else { return };
                if tapped_selected.take() && !lf.get() && row.data().kind != RowKind::Summary {
                    this.key_nav.set(false);
                    this.open_selected();
                    return;
                }
                if let Some((on_check, ctrl, shift)) = p.take()
                    && !lf.get()
                {
                    this.row_clicked(&row, on_check, ctrl, shift);
                }
            });
            holder.add_controller(click.clone());
            let menu_click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
            let long_press = gtk::GestureLongPress::builder().touch_only(true).build();
            long_press.set_propagation_phase(gtk::PropagationPhase::Capture);
            let lf = long_fired.clone();
            long_press.connect_pressed(move |_, _, _| lf.set(true));
            for (gesture, w, item_weak, h) in [
                (menu_click.upcast_ref::<gtk::Gesture>().clone(), ctx_weak.clone(), item.downgrade(), holder.downgrade()),
                (long_press.upcast_ref::<gtk::Gesture>().clone(), ctx_weak, item.downgrade(), holder.downgrade()),
            ] {
                // There is no context menu: a right click or long press
                // starts selection mode with the row checked, or toggles
                // the row's check in selection mode.
                let fire = move |g: &gtk::Gesture| {
                    let (Some(this), Some(item), Some(_)) = (w.upgrade(), item_weak.upgrade(), h.upgrade()) else {
                        return;
                    };
                    let Some(row) = item.item().and_downcast::<MessageObject>() else { return };
                    g.set_state(gtk::EventSequenceState::Claimed);
                    this.select_row(&row);
                };
                if let Some(c) = gesture.downcast_ref::<gtk::GestureClick>() {
                    c.connect_pressed(move |g, _, _, _| fire(g.upcast_ref()));
                } else if let Some(l) = gesture.downcast_ref::<gtk::GestureLongPress>() {
                    l.connect_pressed(move |g, _, _| fire(g.upcast_ref()));
                }
                holder.add_controller(gesture);
            }
            // Grouped (both on the holder), so the long press sees the touch
            // that the claimed click holds.
            long_press.group_with(&click);
            let drag = drag_source(ctx_drag, item, long_fired);
            holder.add_controller(drag.clone());
            drag.group_with(&click);
            item.set_child(Some(&holder));
        });
        let weak = Rc::downgrade(self);
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("list item");
            let Some(row) = item.item().and_downcast::<MessageObject>() else { return };
            let holder = item.child().and_downcast::<crate::row_holder::RowHolder>().expect("row holder");
            let Some(this) = weak.upgrade() else { return };
            let height = this.heights.borrow().get(&Shape::of(&row)).copied();
            match height {
                Some(h) => holder.set_placeholder(h),
                None => this.fill(&row, &holder),
            }
            let h = holder.downgrade();
            let handler = row.connect_unread_notify(move |r| {
                if let Some(w) = h.upgrade().and_then(|h| h.row()) {
                    set_unread_class(&w, r.unread());
                }
            });
            {
                let old = this
                    .rows
                    .borrow_mut()
                    .insert(row.clone(), (holder.upcast_ref::<gtk::Widget>().downgrade(), handler));
                if let Some((_, h)) = old {
                    row.disconnect(h);
                }
            }
        });
        let weak = Rc::downgrade(self);
        factory.connect_unbind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("list item");
            if let (Some(this), Some(row)) = (weak.upgrade(), item.item().and_downcast::<MessageObject>())
                && let Some((_, h)) = this.rows.borrow_mut().remove(&row)
            {
                row.disconnect(h);
            }
        });
        factory
    }

    /// Makes `row`'s widgets in `holder` and records its shape's height.
    fn fill(self: &Rc<Self>, row: &MessageObject, holder: &crate::row_holder::RowHolder) {
        let widget = row_widget(row);
        holder.set_child(Some(&widget));
        self.apply_note(row, holder.upcast_ref());
        self.check_verification(row, &widget);
        let (min, nat, _, _) = holder.measure(gtk::Orientation::Vertical, -1);
        self.heights.borrow_mut().insert(Shape::of(row), min.max(nat));
    }
}

/// What a row's height depends on.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Shape {
    kind: RowKind,
    avatars: usize,
    location: bool,
    labels: bool,
}

impl Shape {
    fn of(row: &MessageObject) -> Self {
        let d = row.data();
        Shape {
            kind: d.kind,
            avatars: if d.kind == RowKind::Summary { stack_people(d).0.len() } else { 1 },
            location: d.location.is_some(),
            labels: !d.labels.is_empty(),
        }
    }
}

/// Runs `f` once after the next frame is drawn.
fn after_paint(widget: &gtk::Widget, f: impl FnOnce() + 'static) {
    let Some(clock) = widget.frame_clock() else { return f() };
    let id: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::default();
    let (slot, f) = (id.clone(), RefCell::new(Some(f)));
    *id.borrow_mut() = Some(clock.connect_after_paint(move |clock| {
        if let Some(id) = slot.borrow_mut().take() {
            clock.disconnect(id);
        }
        if let Some(f) = f.borrow_mut().take() {
            f();
        }
    }));
    widget.queue_draw();
}

/// Read, Star, Archive, and Delete at the top right of a row while the
/// pointer is on it; never for touch, and not in selection mode. They act
/// on the row's messages, whatever is selected.
fn quick_actions(list: std::rc::Weak<MessageList>, item: &gtk::ListItem, holder: &crate::row_holder::RowHolder) -> gtk::Box {
    let bar = gtk::Box::builder()
        .spacing(2)
        .halign(gtk::Align::End)
        // Clear of the overlay scrollbar, which widens under the pointer
        // and covered the rightmost button.
        .margin_end(SCROLLBAR_ROOM)
        .valign(gtk::Align::Start)
        .visible(false)
        .css_classes(["quick-actions"])
        .build();
    let button = |action: Quick| {
        let b = gtk::Button::builder().css_classes(["flat", "circular"]).can_focus(false).build();
        let (list, item) = (list.clone(), item.downgrade());
        b.connect_clicked(move |_| {
            let (Some(this), Some(item)) = (list.upgrade(), item.upgrade()) else { return };
            if let Some(row) = item.item().and_downcast::<MessageObject>() {
                this.quick(&row, action);
            }
        });
        bar.append(&b);
        b
    };
    let read = button(Quick::Read);
    let star = button(Quick::Star);
    let archive = button(Quick::Archive);
    archive.set_icon_name("salutations-archive-symbolic");
    archive.set_tooltip_text(Some("Archive"));
    let delete = button(Quick::Delete);
    delete.set_icon_name("user-trash-symbolic");
    delete.set_tooltip_text(Some("Trash"));
    let motion = gtk::EventControllerMotion::new();
    let (b, item, h) = (bar.clone(), item.downgrade(), holder.downgrade());
    let show = move |c: &gtk::EventControllerMotion| {
        let touch = c.current_event_device().is_some_and(|d| d.source() == gtk::gdk::InputSource::Touchscreen);
        let (Some(this), Some(item)) = (list.upgrade(), item.upgrade()) else { return };
        let Some(row) = item.item().and_downcast::<MessageObject>() else { return };
        let Some(holder) = h.upgrade() else { return };
        if touch || this.select_mode.get() || this.read_only.get() {
            b.set_visible(false);
            holder.set_covered(None);
            return;
        }
        let (icon, tip) = if row.unread() {
            ("salutations-mark-read-symbolic", "Mark as read")
        } else {
            ("mail-unread-symbolic", "Mark as unread")
        };
        // Motion calls this often; setting the same icon rebuilds it.
        if read.icon_name().as_deref() != Some(icon) {
            read.set_icon_name(icon);
            read.set_tooltip_text(Some(tip));
        }
        let (icon, tip) = if row.starred() { ("starred-symbolic", "Unstar") } else { ("salutations-non-starred-symbolic", "Star") };
        if star.icon_name().as_deref() != Some(icon) {
            star.set_icon_name(icon);
            star.set_tooltip_text(Some(tip));
        }
        archive.set_visible(!this.in_archive.get());
        b.set_visible(true);
        let width = b.measure(gtk::Orientation::Horizontal, -1).1;
        let height = b.measure(gtk::Orientation::Vertical, width).1;
        holder.set_covered(Some((width as f32, height as f32)));
    };
    let show2 = show.clone();
    motion.connect_enter(move |c, _, _| show(c));
    // After a click the row's state changed; the icons follow it.
    motion.connect_motion(move |c, _, _| show2(c));
    let (b, h) = (bar.clone(), holder.downgrade());
    motion.connect_leave(move |_| {
        b.set_visible(false);
        if let Some(h) = h.upgrade() {
            h.set_covered(None);
        }
    });
    holder.add_controller(motion);
    bar
}

/// Drags a row's messages, or the checked ones from a checked row, onto a
/// folder. Mouse and touchpad only: on touch a long press selects.
fn drag_source(list: std::rc::Weak<MessageList>, item: &gtk::ListItem, suppress_click: Rc<Cell<bool>>) -> gtk::DragSource {
    let drag = gtk::DragSource::new();
    drag.set_actions(gtk::gdk::DragAction::MOVE);
    // In selection mode the row's click claims presses in the capture
    // phase, so a bubble-phase drag would never see the motion.
    drag.set_propagation_phase(gtk::PropagationPhase::Capture);
    let item_weak = item.downgrade();
    let label: Rc<RefCell<String>> = Rc::default();
    let l = label.clone();
    drag.connect_prepare(move |src, _, _| {
        let touch = src
            .current_event_device()
            .is_some_and(|d| d.source() == gtk::gdk::InputSource::Touchscreen);
        if touch {
            return None;
        }
        let (this, item) = (list.upgrade()?, item_weak.upgrade()?);
        let row = item.item().and_downcast::<MessageObject>()?;
        let (uids, thread, _) = this.row_targets(&row);
        if uids.is_empty() {
            return None;
        }
        *l.borrow_mut() = match (thread, uids.len()) {
            (false, 1) => {
                let s = row.data().subject.clone();
                if s.is_empty() { "(No subject)".into() } else { s }
            }
            (_, n) => format!("{n} messages"),
        };
        let cb = this.on_drag.borrow().clone()?;
        let (folder, uids) = this.locate_all(&uids)?;
        cb(folder, uids, thread)
    });
    drag.connect_drag_begin(move |_, d| {
        // The press that started the drag must not also check the row.
        suppress_click.set(true);
        let text = gtk::Label::new(Some(label.borrow().as_str()));
        text.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.set_max_width_chars(40);
        text.add_css_class("drag-label");
        gtk::DragIcon::for_drag(d).set_child(Some(&text));
    });
    drag
}

/// A search result row; `key` identifies it among the results.
pub fn hit_row(info: &camel::MessageInfo, key: &str, location: Option<String>) -> Option<MessageObject> {
    let m = msg_from_info(info)?;
    let row = single_row(&m, RowKind::Single, key, None);
    let mut data = row.data().clone();
    data.location = location;
    Some(MessageObject::new(data, m.flags & SEEN == 0, m.flags & FLAGGED != 0).responded(m.flags & ANSWERED != 0, m.forwarded))
}

fn single_row(m: &Msg, kind: RowKind, thread: &str, account: Option<&str>) -> MessageObject {
    MessageObject::new(
        RowData {
            kind,
            thread: thread.to_string(),
            uid: Some(m.uid.clone()),
            sender: m.from.display().to_string(),
            participants: vec![m.from.clone()],
            me: None,
            date: m.date,
            subject: m.subject.clone(),
            preview: m.preview.clone(),
            count: 1,
            attachment: m.flags & ATTACHMENTS != 0,
            important: m.important,
            location: None,
            account: account.map(str::to_string),
            verified: m.verified.clone(),
            logos: Vec::new(),
            labels: Vec::new(),
            away: m.away.as_ref().map(|a| Away { path: a.path.clone(), icon: a.icon.clone() }),
            draft: m.away.as_ref().is_some_and(|a| a.draft),
        },
        m.away.is_none() && m.flags & SEEN == 0,
        m.away.is_none() && m.flags & FLAGGED != 0,
    )
    .responded(m.away.is_none() && m.flags & ANSWERED != 0, m.away.is_none() && m.forwarded)
}

fn summary_row(t: &Thread, newest_first: bool, own: &[String], account: Option<&str>) -> MessageObject {
    let newest = t.newest(newest_first);
    let by_recency: Vec<&Msg> = if newest_first {
        t.msgs.iter().collect()
    } else {
        t.msgs.iter().rev().collect()
    };
    let mut participants: Vec<Person> = Vec::new();
    let mut me = None;
    for m in by_recency {
        let email = m.from.email.to_ascii_lowercase();
        if own.contains(&email) {
            me.get_or_insert_with(|| m.from.clone());
            continue;
        }
        if !participants.iter().any(|p| p.email.eq_ignore_ascii_case(&email)) {
            participants.push(m.from.clone());
        }
    }
    if participants.is_empty() {
        participants.push(newest.from.clone());
        me = None;
    }
    // A forged message from the same address can join a thread, so one
    // unverified message keeps the logo off.
    let logos: Vec<Option<String>> = participants
        .iter()
        .map(|p| {
            let mut domains = t.own().filter(|m| m.from.email.eq_ignore_ascii_case(&p.email)).map(|m| m.verified.clone().flatten());
            let first = domains.next().flatten()?;
            domains.all(|d| d.as_deref() == Some(first.as_str())).then_some(first)
        })
        .collect();
    let sender = sender_line(&participants, me.is_some());
    MessageObject::new(
        RowData {
            kind: RowKind::Summary,
            thread: t.key.clone(),
            uid: None,
            sender,
            participants,
            me,
            date: newest.date,
            subject: salutations_core::subject::thread_subject(&newest.subject),
            preview: newest.preview.clone(),
            count: t.msgs.len(),
            attachment: t.msgs.iter().any(|m| m.flags & ATTACHMENTS != 0),
            important: t.msgs.iter().any(|m| m.important),
            location: None,
            account: account.map(str::to_string),
            verified: None,
            logos,
            labels: Vec::new(),
            away: None,
            draft: t.msgs.iter().any(|m| m.away.as_ref().is_some_and(|a| a.draft)),
        },
        t.own().any(|m| m.flags & SEEN == 0),
        t.own().any(|m| m.flags & FLAGGED != 0),
    )
    .responded(t.own().any(|m| m.flags & ANSWERED != 0), t.own().any(|m| m.forwarded))
}

pub fn format_date(ts: i64) -> String {
    let Ok(dt) = glib::DateTime::from_unix_local(ts) else { return String::new() };
    let Ok(now) = glib::DateTime::now_local() else { return String::new() };
    let days = |d: &glib::DateTime| d.ymd();
    let (y, m, d) = days(&dt);
    let (ny, nm, nd) = days(&now);
    let skeleton = if (y, m, d) == (ny, nm, nd) {
        return crate::clock::time(ts);
    } else if now.difference(&dt).as_seconds() < 7 * 86_400 {
        if now.add_days(-1).ok().map(|yd| days(&yd)) == Some((y, m, d)) {
            return salutations_core::dates::yesterday();
        }
        "EEE"
    } else if y == ny {
        "MMMd"
    } else {
        "yMMMd"
    };
    salutations_core::dates::format(ts, skeleton)
}

impl MessageList {
    /// For a message the summary has no verification result for, reads it
    /// from the copy downloaded for offline use, if there is one, so a
    /// BIMI logo can show on it. Never asks the server.
    fn check_verification(self: &Rc<Self>, row: &MessageObject, widget: &gtk::Widget) {
        let d = row.data();
        if d.verified.is_some() || d.kind == RowKind::Summary || d.away.is_some() || !salutations_core::Settings::get().avatar_bimi {
            return;
        }
        let (Some(uid), Some(person)) = (d.uid.clone(), d.participants.first().cloned()) else { return };
        let Some((folder, raw)) = self.locate(&uid) else { return };
        let Some(avatar) = find_avatar(widget) else { return };
        if let Some(found) = self.verified_cache.borrow().get(&uid) {
            if let Some(domain) = found {
                crate::people::bind(&avatar, &person.name, &person.email, !crate::people::junk_shown(), Some(domain));
            }
            return;
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let job = SendFolder(folder);
            let u = raw;
            let header = gio::spawn_blocking(move || {
                let SendFolder(folder) = job;
                cached_header(&folder, &u, "Authentication-Results")
            })
            .await
            .ok()
            .flatten();
            let domain = header.and_then(|h| salutations_core::verify::parse(&h).verified_domain(&person.email));
            this.verified_cache.borrow_mut().insert(uid, domain.clone());
            if let Some(domain) = domain
                && avatar.root().is_some()
            {
                crate::people::bind(&avatar, &person.name, &person.email, !crate::people::junk_shown(), Some(&domain));
            }
        });
    }
}

fn make_key(sources: usize, src: usize, uid: &str) -> String {
    if sources == 1 { uid.to_string() } else { format!("{src}\u{1f}{uid}") }
}

/// A folder handed to a worker thread; Camel folders are thread-safe.
struct SendFolder(camel::Folder);
unsafe impl Send for SendFolder {}

/// The first `name` header of message `uid` from the offline copy only.
fn cached_header(folder: &camel::Folder, uid: &str, name: &str) -> Option<String> {
    folder.cached_header(uid, name)
}

/// The avatar in a row widget.
fn find_avatar(w: &gtk::Widget) -> Option<adw::Avatar> {
    if let Some(a) = w.downcast_ref::<adw::Avatar>() {
        return Some(a.clone());
    }
    let mut c = w.first_child();
    while let Some(child) = c {
        if let Some(a) = find_avatar(&child) {
            return Some(a);
        }
        c = child.next_sibling();
    }
    None
}

/// "Priya and 2 others": the newest sender other than the user, and
/// everyone else. With one other person, the user is not counted.
fn sender_line(others: &[Person], me: bool) -> String {
    let people = others.len() + usize::from(me);
    let rest = if people >= 3 { people - 1 } else { others.len().saturating_sub(1) };
    let first = others.first().map(Person::display).unwrap_or_default();
    match rest {
        0 => first.to_string(),
        1 => format!("{first} and 1 other"),
        n => format!("{first} and {n} others"),
    }
}

/// A summary row's stack: the others, newest first, then the user at the
/// bottom while there is room; the user is the first left out. With a
/// logo domain for each, and whether some were left out.
fn stack_people(d: &RowData) -> (Vec<(Person, Option<String>)>, bool) {
    let mut people: Vec<(Person, Option<String>)> =
        d.participants.iter().cloned().zip(d.logos.iter().cloned().chain(std::iter::repeat(None))).collect();
    if let Some(me) = &d.me {
        people.push((me.clone(), None));
    }
    let more = people.len() > STACK_MAX;
    people.truncate(STACK_MAX);
    (people, more)
}

/// Avatars for a summary row: newest on top, older ones peeking out below,
/// the user last. When some are left out, the layers under the top one
/// fade.
/// What a sender may be imitating, for the warning in its avatar's place.
fn imitating(name: &str, email: &str) -> Option<String> {
    salutations_core::imitation::imitated_sender(name, email)
}

fn warning_avatar(size: i32, imitated: &str) -> gtk::Widget {
    let w = gtk::Image::from_icon_name("dialog-warning-symbolic");
    w.set_pixel_size(size / 2);
    w.set_size_request(size, size);
    w.set_valign(gtk::Align::Start);
    w.add_css_class("imitating");
    w.set_tooltip_text(Some(&format!("This sender may be imitating {imitated}")));
    w.upcast()
}

pub fn avatar_stack(d: &RowData) -> gtk::Widget {
    let (people, fade) = stack_people(d);
    let count = people.len();
    let step = if count > 1 { (32 / (count as i32 - 1)).min(10) } else { 0 };
    let fixed = gtk::Fixed::new();
    fixed.add_css_class("avatar-stack");
    fixed.set_size_request(40, 32 + step * (count as i32 - 1));
    fixed.set_valign(gtk::Align::Start);
    let opacity = [1.0, 0.55, 0.3, 0.15];
    for k in (0..count).rev() {
        let (p, logo) = &people[k];
        let av = crate::people::avatar_verified(32, &p.name, &p.email, logo.as_deref());
        av.set_show_initials(k == 0);
        if fade {
            av.set_opacity(opacity[k]);
        }
        fixed.put(&av, 4.0, (k as i32 * step) as f64);
    }
    fixed.upcast()
}

/// The selection checkbox inside a row holder.
fn row_check(holder: &gtk::Widget) -> Option<gtk::Widget> {
    let slot = holder_row(holder)?.first_child()?;
    slot.last_child().filter(|c| c.has_css_class("row-check"))
}

/// The row inside a row holder; None while it is a placeholder.
fn holder_row(holder: &gtk::Widget) -> Option<gtk::Widget> {
    holder.downcast_ref::<crate::row_holder::RowHolder>()?.row()
}

pub fn row_widget(row: &MessageObject) -> gtk::Widget {
    let d = row.data();
    let outer = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    outer.add_css_class("message-row");
    outer.set_hexpand(true);
    // Shown over the avatar in selection mode. Drawn only; the row's click
    // gesture decides what a click does.
    let check = gtk::CheckButton::builder()
        .can_target(false)
        .can_focus(false)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .css_classes(["row-check", "selection-mode"])
        .build();
    row.bind_property("checked", &check, "active").sync_create().build();
    row.bind_property("inconsistent", &check, "inconsistent").sync_create().build();
    let avatar: gtk::Widget = match d.kind {
        RowKind::Summary => avatar_stack(d),
        RowKind::Child => {
            outer.add_css_class("child");
            let p = &d.participants[0];
            match imitating(&p.name, &p.email) {
                Some(w) => warning_avatar(32, &w),
                None => crate::people::avatar_verified(32, &p.name, &p.email, d.verified.clone().flatten().as_deref()).upcast(),
            }
        }
        RowKind::Single => {
            let p = &d.participants[0];
            match imitating(&p.name, &p.email) {
                Some(w) => warning_avatar(40, &w),
                None => crate::people::avatar_verified(40, &p.name, &p.email, d.verified.clone().flatten().as_deref()).upcast(),
            }
        }
    };
    avatar.add_css_class("row-avatar");
    let slot = gtk::Overlay::builder().child(&avatar).valign(gtk::Align::Start).build();
    slot.add_overlay(&check);
    if d.kind == RowKind::Child {
        slot.set_margin_start(28);
    }
    outer.append(&slot);

    let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    col.set_hexpand(true);
    let line = |left: &gtk::Label, right: Option<&gtk::Widget>| {
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        left.set_hexpand(true);
        left.set_xalign(0.0);
        left.set_ellipsize(gtk::pango::EllipsizeMode::End);
        b.append(left);
        if let Some(r) = right {
            b.append(r);
        }
        b
    };
    let sender = gtk::Label::new(Some(&d.sender));
    sender.add_css_class("sender");
    let date = gtk::Label::new(Some(&format_date(d.date)));
    date.add_css_class("date");
    date.add_css_class("caption");
    date.add_css_class("dimmed");
    let when = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    if let Some(account) = &d.account {
        let a = gtk::Label::builder()
            .label(format!("{account} ·"))
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(16)
            .build();
        a.add_css_class("caption");
        a.add_css_class("dimmed");
        when.append(&a);
    }
    if let Some(away) = &d.away {
        let i = gtk::Image::from_icon_name(&away.icon);
        let where_ = format!("In {}", away.path);
        i.set_tooltip_text(Some(&where_));
        i.update_property(&[gtk::accessible::Property::Label(&where_)]);
        i.add_css_class("dimmed");
        when.append(&i);
        outer.add_css_class("away");
    }
    if d.draft {
        outer.add_css_class("draft");
    }
    when.append(&date);
    if d.important {
        let i = gtk::Image::from_icon_name("salutations-important-symbolic");
        i.set_tooltip_text(Some("High importance"));
        when.append(&i);
    }
    col.append(&line(&sender, Some(when.upcast_ref())));

    if d.kind != RowKind::Child {
        let subject = gtk::Label::new(Some(if d.subject.is_empty() { "(No subject)" } else { &d.subject }));
        subject.add_css_class("subject");
        subject.set_xalign(0.0);
        subject.set_ellipsize(gtk::pango::EllipsizeMode::End);
        subject.set_hexpand(true);
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        b.append(&subject);
        if d.kind == RowKind::Summary {
            let badge = gtk::Label::new(Some(&d.count.to_string()));
            badge.add_css_class("thread-count");
            badge.set_valign(gtk::Align::Center);
            b.append(&badge);
        }
        col.append(&b);
    }

    let preview = gtk::Label::new(Some(&d.preview));
    preview.add_css_class("preview");
    preview.add_css_class("caption");
    let icons = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    if d.attachment {
        let i = gtk::Image::from_icon_name("mail-attachment-symbolic");
        i.set_tooltip_text(Some("Has attachments"));
        icons.append(&i);
    }
    for (icon, tip, property) in [("mail-replied-symbolic", "Replied", "answered"), ("mail-forward-symbolic", "Forwarded", "forwarded")] {
        let i = gtk::Image::from_icon_name(icon);
        i.set_tooltip_text(Some(tip));
        row.bind_property(property, &i, "visible").sync_create().build();
        icons.append(&i);
    }
    let star = gtk::Image::from_icon_name("starred-symbolic");
    star.set_tooltip_text(Some("Starred"));
    row.bind_property("starred", &star, "visible").sync_create().build();
    icons.append(&star);
    icons.add_css_class("dimmed");
    icons.add_css_class("row-icons");
    preview.set_xalign(0.0);
    preview.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let preview_line = crate::pill_line::PillLine::new(&preview, crate::pill_line::pills(&d.labels).as_ref(), PREVIEW_KEEP);
    preview_line.set_hexpand(true);
    let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bottom.append(&preview_line);
    bottom.append(&icons);
    col.append(&bottom);
    if let Some(loc) = &d.location {
        let l = gtk::Label::builder()
            .label(loc)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        l.add_css_class("caption");
        l.add_css_class("dimmed");
        col.append(&l);
    }
    outer.append(&col);

    let w: gtk::Widget = outer.upcast();
    set_unread_class(&w, row.unread());
    w
}

/// How far a row's preview shortens before its label pills give way.
const PREVIEW_KEEP: i32 = 72;

pub fn set_unread_class(w: &gtk::Widget, unread: bool) {
    if unread {
        w.add_css_class("unread");
    } else {
        w.remove_css_class("unread");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(others: &[&str], me: bool) -> RowData {
        let p = |n: &str| Person { name: n.to_string(), email: format!("{n}@example.org") };
        RowData {
            kind: RowKind::Summary,
            thread: "1".into(),
            uid: None,
            sender: String::new(),
            participants: others.iter().map(|n| p(n)).collect(),
            me: me.then(|| p("me")),
            date: 0,
            subject: String::new(),
            preview: String::new(),
            count: 2,
            attachment: false,
            important: false,
            location: None,
            account: None,
            verified: None,
            logos: Vec::new(),
            labels: Vec::new(),
            away: None,
            draft: false,
        }
    }

    fn names(d: &RowData) -> (Vec<String>, bool) {
        let (people, more) = stack_people(d);
        (people.into_iter().map(|(p, _)| p.name).collect(), more)
    }

    #[test]
    fn sender_line_counts_the_user_from_three_people() {
        let p = |n: &str| Person { name: n.to_string(), email: format!("{n}@example.org") };
        assert_eq!(sender_line(&[p("Priya")], true), "Priya");
        assert_eq!(sender_line(&[p("Priya"), p("Sam")], true), "Priya and 2 others");
        assert_eq!(sender_line(&[p("Priya"), p("Sam")], false), "Priya and 1 other");
        assert_eq!(sender_line(&[p("Priya"), p("Sam"), p("Elena")], true), "Priya and 3 others");
        assert_eq!(sender_line(&[p("Priya")], false), "Priya");
    }

    #[test]
    fn user_is_bottom_of_the_stack_and_first_left_out() {
        assert_eq!(names(&summary(&["a", "b"], true)), (vec!["a".into(), "b".into(), "me".into()], false));
        assert_eq!(names(&summary(&["a", "b", "c"], true)), (vec!["a".into(), "b".into(), "c".into(), "me".into()], false));
        assert_eq!(names(&summary(&["a", "b", "c", "d"], true)), (vec!["a".into(), "b".into(), "c".into(), "d".into()], true));
        assert_eq!(names(&summary(&["a"], false)), (vec!["a".into()], false));
    }
}
