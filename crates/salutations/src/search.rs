//! The search bar and its results. The window runs the searches; this
//! module shows the query, the scope, and the hits.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use crate::mail::camel;

use salutations_core::search_query::{self, State, Term};

use crate::message_list::{hit_row, row_widget, set_unread_class};
use crate::message_object::MessageObject;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Folder,
    Account,
    All,
}

type QueryHandler = Rc<dyn Fn(String, Scope)>;
type OpenHandler = Rc<dyn Fn(camel::Folder, String)>;

pub struct Search {
    pub bar: gtk::SearchBar,
    pub entry: gtk::SearchEntry,
    /// The entry, the "+" menu, and the pills, framed as one field.
    field: gtk::Box,
    pills: adw::WrapBox,
    terms: RefCell<Vec<Term>>,
    /// Operators that fit the word being typed.
    suggest: gtk::Popover,
    suggest_list: gtk::ListBox,
    /// Set while the entry's text is changed here.
    rewriting: Cell<bool>,
    /// For the pills' buttons.
    me: RefCell<std::rc::Weak<Search>>,
    scope: adw::ToggleGroup,
    pub results: gtk::ScrolledWindow,
    store: gio::ListStore,
    selection: gtk::SingleSelection,
    /// Result key (see [`key`]) to its folder and UID.
    hits: RefCell<HashMap<String, (camel::Folder, String)>>,
    /// Message-ID hashes shown per account, for accounts whose folders
    /// hold copies of one message (Gmail's labels and All Mail).
    shown: RefCell<HashSet<(String, u64)>>,
    on_query: RefCell<Option<QueryHandler>>,
    on_open: RefCell<Option<OpenHandler>>,
    suppress: Cell<bool>,
    /// Selection mode: rows show checkboxes and a tap checks.
    select_mode: Rc<Cell<bool>>,
    /// The bound rows' checkboxes, shown in selection mode.
    checks: Rc<RefCell<Vec<glib::WeakRef<gtk::Widget>>>>,
    on_checked: RefCell<Option<Rc<dyn Fn()>>>,
    /// Asks the window to enter or leave selection mode.
    on_mode: RefCell<Option<ModeRequest>>,
    /// Selection mode was entered by a right click or long press, so it
    /// ends when nothing is left checked.
    quick_select: Cell<bool>,
    /// Set by a long press, whose release must not also count as a tap.
    long_fired: Rc<Cell<bool>>,
    view: gtk::ListView,
}

type ModeRequest = Rc<dyn Fn(bool)>;
type RowAction = Rc<dyn Fn(&MessageObject)>;

/// Identifies a result across folders and accounts.
pub fn key(account: &str, folder: &str, uid: &str) -> String {
    format!("{account}\u{1f}{folder}\u{1f}{uid}")
}

impl Search {
    pub fn new() -> Rc<Self> {
        let entry = gtk::SearchEntry::builder()
            .placeholder_text("Search mail")
            .hexpand(true)
            .build();
        // Shorter labels when the full ones do not fit; both groups share
        // the choice.
        let group = |labels: [&str; 3]| {
            let g = adw::ToggleGroup::new();
            for (name, label) in ["folder", "account", "all"].into_iter().zip(labels) {
                g.add(adw::Toggle::builder().name(name).label(label).build());
            }
            g.set_active_name(Some("folder"));
            g.add_css_class("round");
            g.set_homogeneous(true);
            g
        };
        let scope = group(["This folder", "This account", "All accounts"]);
        let short = group(["Folder", "Account", "All"]);
        scope.bind_property("active-name", &short, "active-name").bidirectional().sync_create().build();
        let scopes = crate::fit_stack::FitStack::new(vec![scope.clone().upcast(), short.clone().upcast()]);
        let menu = gio::Menu::new();
        for (label, target) in [("from:", "from:"), ("to:", "to:"), ("subject:", "subject:")] {
            menu.append(Some(label), Some(&format!("search.insert::{target}")));
        }
        let states = gio::Menu::new();
        for st in State::ALL {
            states.append(Some(st.key()), Some(&format!("search.add::is:{}", st.key())));
        }
        menu.append_submenu(Some("is:"), &states);
        menu.append(Some("has:attachment"), Some("search.add::has:attachment"));
        menu.append(Some("before:"), Some("search.date::before"));
        menu.append(Some("after:"), Some("search.date::after"));
        let add = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add a search condition")
            .popover(&gtk::PopoverMenu::builder().menu_model(&menu).halign(gtk::Align::End).build())
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        top.append(&entry);
        top.append(&add);
        let pills = adw::WrapBox::builder().child_spacing(6).line_spacing(6).visible(false).build();
        pills.add_css_class("search-pills");
        let field = gtk::Box::new(gtk::Orientation::Vertical, 0);
        field.add_css_class("search-field");
        field.append(&top);
        field.append(&pills);
        let suggest_list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Browse).css_classes(["suggestions"]).build();
        let suggest = gtk::Popover::builder()
            .child(&suggest_list)
            .autohide(false)
            .has_arrow(false)
            .can_focus(false)
            .position(gtk::PositionType::Bottom)
            .halign(gtk::Align::Start)
            .build();
        suggest.set_parent(&field);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 6);
        column.append(&field);
        column.append(&scopes);
        let clamp = adw::Clamp::builder().maximum_size(520).child(&column).build();
        let bar = gtk::SearchBar::builder().child(&clamp).show_close_button(false).build();
        bar.connect_entry(&entry);

        let store = gio::ListStore::new::<MessageObject>();
        let sorted = gtk::SortListModel::new(
            Some(store.clone()),
            Some(gtk::CustomSorter::new(|a, b| {
                let da = a.downcast_ref::<MessageObject>().map_or(0, |o| o.data().date);
                let db = b.downcast_ref::<MessageObject>().map_or(0, |o| o.data().date);
                db.cmp(&da).into()
            })),
        );
        let selection = gtk::SingleSelection::builder()
            .model(&sorted)
            .autoselect(false)
            .can_unselect(true)
            .build();
        let view = gtk::ListView::builder().model(&selection).build();
        let factory = gtk::SignalListItemFactory::new();
        let select_mode: Rc<Cell<bool>> = Rc::default();
        let checks: Rc<RefCell<Vec<glib::WeakRef<gtk::Widget>>>> = Rc::default();
        let (selecting, bound) = (select_mode.clone(), checks.clone());
        let on_context: Rc<RefCell<Option<RowAction>>> = Rc::default();
        let long_fired: Rc<Cell<bool>> = Rc::default();
        let (context, fired) = (on_context.clone(), long_fired.clone());
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("list item");
            let Some(row) = item.item().and_downcast::<MessageObject>() else { return };
            let widget = row_widget(&row);
            if let Some(check) = widget.first_child().filter(|c| c.has_css_class("row-check")) {
                check.set_visible(selecting.get());
                let mut bound = bound.borrow_mut();
                bound.retain(|w| w.upgrade().is_some());
                bound.push(check.downgrade());
            }
            let w = widget.downgrade();
            row.connect_unread_notify(move |r| {
                if let Some(w) = w.upgrade() {
                    set_unread_class(&w, r.unread());
                }
            });
            // As in the message list: a right click or long press checks
            // the row, entering selection mode, or toggles its check.
            let menu_click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
            let long_press = gtk::GestureLongPress::builder().touch_only(true).build();
            long_press.set_propagation_phase(gtk::PropagationPhase::Capture);
            for gesture in [menu_click.upcast::<gtk::Gesture>(), long_press.upcast::<gtk::Gesture>()] {
                let (context, fired, row) = (context.clone(), fired.clone(), row.downgrade());
                let fire = move |g: &gtk::Gesture| {
                    let (Some(row), Some(cb)) = (row.upgrade(), context.borrow().clone()) else { return };
                    g.set_state(gtk::EventSequenceState::Claimed);
                    if g.is::<gtk::GestureLongPress>() {
                        fired.set(true);
                    }
                    cb(&row);
                };
                if let Some(c) = gesture.downcast_ref::<gtk::GestureClick>() {
                    c.connect_pressed(move |g, _, _, _| fire(g.upcast_ref()));
                } else if let Some(l) = gesture.downcast_ref::<gtk::GestureLongPress>() {
                    l.connect_pressed(move |g, _, _| fire(g.upcast_ref()));
                }
                widget.add_controller(gesture);
            }
            item.set_child(Some(&widget));
        });
        view.set_factory(Some(&factory));
        let empty = adw::StatusPage::builder()
            .icon_name("system-search-symbolic")
            .title("No results")
            .build();
        empty.add_css_class("compact");
        let stack = gtk::Stack::new();
        stack.add_named(&view, Some("list"));
        stack.add_named(&empty, Some("empty"));
        let results = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&stack)
            .build();
        let s = stack.clone();
        sorted.connect_items_changed(move |m, _, _, _| {
            s.set_visible_child_name(if m.n_items() == 0 { "empty" } else { "list" });
        });
        stack.set_visible_child_name("empty");

        let this = Rc::new(Self {
            bar,
            entry,
            field,
            pills,
            terms: RefCell::new(Vec::new()),
            suggest,
            suggest_list,
            rewriting: Cell::new(false),
            me: RefCell::new(std::rc::Weak::new()),
            scope,
            results,
            store,
            selection,
            hits: RefCell::new(HashMap::new()),
            shown: RefCell::new(HashSet::new()),
            on_query: RefCell::new(None),
            on_open: RefCell::new(None),
            suppress: Cell::new(false),
            select_mode,
            checks,
            on_checked: RefCell::new(None),
            on_mode: RefCell::new(None),
            quick_select: Cell::new(false),
            long_fired,
            view: view.clone(),
        });
        let weak = Rc::downgrade(&this);
        this.entry.connect_search_changed(move |_| {
            if let Some(this) = weak.upgrade()
                && !this.rewriting.get()
            {
                this.emit_query();
            }
        });
        let weak = Rc::downgrade(&this);
        this.entry.connect_changed(move |_| {
            if let Some(this) = weak.upgrade()
                && !this.rewriting.get()
            {
                this.take_terms(false);
                this.update_suggestions();
            }
        });
        let weak = Rc::downgrade(&this);
        this.entry.connect_activate(move |_| {
            if let Some(this) = weak.upgrade() {
                if this.suggest.is_visible() && this.accept_suggestion() {
                    return;
                }
                this.take_terms(true);
            }
        });
        let weak = Rc::downgrade(&this);
        this.entry.connect_stop_search(move |_| {
            if let Some(this) = weak.upgrade() {
                this.suggest.popdown();
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&this);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            this.key(key)
        });
        this.entry.add_controller(keys);
        let weak = Rc::downgrade(&this);
        this.suggest_list.connect_row_activated(move |_, row| {
            if let Some(this) = weak.upgrade() {
                this.suggest_list.select_row(Some(row));
                this.accept_suggestion();
            }
        });
        this.install_actions(&add);
        let weak = Rc::downgrade(&this);
        *on_context.borrow_mut() = Some(Rc::new(move |row: &MessageObject| {
            let Some(this) = weak.upgrade() else { return };
            if this.select_mode.get() {
                row.set_checked(!row.checked());
            } else {
                this.request_mode(true);
                // After the request: entering clears it.
                this.quick_select.set(true);
                row.set_checked(true);
            }
            this.emit_checked();
        }));
        let weak = Rc::downgrade(&this);
        this.scope.connect_active_name_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.emit_query();
            }
        });
        let weak = Rc::downgrade(&this);
        this.selection.connect_selected_notify(move |sel| {
            let Some(this) = weak.upgrade() else { return };
            if this.suppress.get() {
                return;
            }
            let Some(row) = sel.selected_item().and_downcast::<MessageObject>() else { return };
            if this.long_fired.take() {
                let this = this.clone();
                glib::idle_add_local_once(move || this.unselect());
                return;
            }
            if this.select_mode.get() {
                // A tap checks or unchecks; nothing opens.
                row.set_checked(!row.checked());
                let this = this.clone();
                glib::idle_add_local_once(move || {
                    this.unselect();
                    this.emit_checked();
                });
                return;
            }
            let hit = this.hits.borrow().get(&row.data().thread).cloned();
            let cb = this.on_open.borrow().clone();
            if let (Some((folder, uid)), Some(cb)) = (hit, cb) {
                cb(folder, uid);
            }
        });
        this
    }

    /// The pills' operators, then the typed text.
    pub fn query(&self) -> String {
        let mut words: Vec<String> = self.terms.borrow().iter().map(Term::text).collect();
        let text = self.entry.text().trim().to_string();
        if !text.is_empty() {
            words.push(text);
        }
        words.join(" ")
    }

    /// Empties the text and removes the pills.
    pub fn reset(&self) {
        self.rewriting.set(true);
        self.entry.set_text("");
        self.rewriting.set(false);
        self.terms.borrow_mut().clear();
        self.show_pills();
        self.suggest.popdown();
    }

    /// Turns finished operators in the text into pills: every word but
    /// the one being typed, or all of them with `all`.
    fn take_terms(&self, all: bool) {
        let text = self.entry.text().to_string();
        let mut words = search_query::words(&text);
        let open = !all && !text.ends_with(char::is_whitespace);
        let last = if open { words.pop() } else { None };
        let mut taken = false;
        words.retain(|w| match Term::parse(w) {
            Some(t) => {
                let mut terms = self.terms.borrow_mut();
                if !terms.contains(&t) {
                    terms.push(t);
                }
                taken = true;
                false
            }
            None => true,
        });
        if !taken {
            return;
        }
        let mut rest = words.join(" ");
        match last {
            Some(l) => {
                if !rest.is_empty() {
                    rest.push(' ');
                }
                rest.push_str(&l);
            }
            None if !rest.is_empty() => rest.push(' '),
            None => {}
        }
        self.set_text(&rest);
        self.show_pills();
        self.emit_query();
    }

    fn set_text(&self, text: &str) {
        self.rewriting.set(true);
        self.entry.set_text(text);
        self.entry.set_position(-1);
        self.rewriting.set(false);
    }

    fn add_term(&self, t: Term) {
        {
            let mut terms = self.terms.borrow_mut();
            if terms.contains(&t) {
                return;
            }
            terms.push(t);
        }
        self.show_pills();
        self.emit_query();
    }

    fn show_pills(&self) {
        while let Some(c) = self.pills.first_child() {
            self.pills.remove(&c);
        }
        let terms = self.terms.borrow().clone();
        for (i, t) in terms.iter().enumerate() {
            let label = gtk::Button::builder().label(t.label()).tooltip_text("Edit").css_classes(["flat"]).build();
            let close = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text("Remove")
                .css_classes(["flat", "circular"])
                .build();
            let pill = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            pill.add_css_class("search-pill");
            pill.append(&label);
            pill.append(&close);
            let (entry, me) = (self.entry.clone(), self.me());
            label.connect_clicked(move |_| {
                let Some(this) = me.upgrade() else { return };
                let t = this.remove_term(i);
                let text = this.entry.text().trim().to_string();
                let mut next = t.map(|t| t.text()).unwrap_or_default();
                // Values are edited at the end, where the cursor goes.
                if !text.is_empty() {
                    next = format!("{text} {next}");
                }
                this.set_text(&next);
                entry.grab_focus();
                entry.set_position(-1);
                this.emit_query();
            });
            let me = self.me();
            close.connect_clicked(move |_| {
                if let Some(this) = me.upgrade() {
                    this.remove_term(i);
                    this.emit_query();
                }
            });
            self.pills.append(&pill);
        }
        self.pills.set_visible(!terms.is_empty());
        self.field.set_css_classes(if terms.is_empty() { &["search-field"] } else { &["search-field", "with-pills"] });
    }

    fn remove_term(&self, i: usize) -> Option<Term> {
        let t = {
            let mut terms = self.terms.borrow_mut();
            (i < terms.len()).then(|| terms.remove(i))
        };
        self.show_pills();
        t
    }

    fn me(&self) -> std::rc::Weak<Self> {
        self.me.borrow().clone()
    }

    /// The word at the end of the text, when the cursor is there.
    fn typed_word(&self) -> Option<String> {
        let text = self.entry.text().to_string();
        if text.ends_with(char::is_whitespace) || usize::try_from(self.entry.position()).ok() != Some(text.chars().count()) {
            return None;
        }
        search_query::words(&text).pop()
    }

    fn update_suggestions(&self) {
        while let Some(c) = self.suggest_list.first_child() {
            self.suggest_list.remove(&c);
        }
        let word = self.typed_word().map(|w| w.to_ascii_lowercase()).unwrap_or_default();
        let candidates = search_query::OPERATORS
            .iter()
            .map(|o| o.to_string())
            .chain(State::ALL.iter().map(|s| format!("is:{}", s.key())))
            .filter(|c| (word.len() >= 2 || word.contains(':')) && c.starts_with(&word) && *c != word);
        let mut any = false;
        for c in candidates {
            let row = gtk::Label::builder().label(&c).xalign(0.0).css_classes(["monospace"]).build();
            self.suggest_list.append(&row);
            any = true;
        }
        if any {
            self.suggest_list.select_row(self.suggest_list.row_at_index(0).as_ref());
            self.suggest.popup();
        } else {
            self.suggest.popdown();
        }
    }

    /// Replaces the typed word with the chosen operator; a complete one
    /// becomes a pill.
    fn accept_suggestion(&self) -> bool {
        let Some(row) = self.suggest_list.selected_row() else { return false };
        let Some(choice) = row.child().and_downcast::<gtk::Label>().map(|l| l.text().to_string()) else { return false };
        self.suggest.popdown();
        let text = self.entry.text().to_string();
        let mut words = search_query::words(&text);
        words.pop();
        match Term::parse(&choice) {
            Some(t) => {
                self.set_text(&words.join(" "));
                self.add_term(t);
            }
            None => {
                words.push(choice);
                self.set_text(&words.join(" "));
            }
        }
        true
    }

    fn key(&self, key: gtk::gdk::Key) -> glib::Propagation {
        use gtk::gdk::Key;
        if self.suggest.is_visible() {
            let step = match key {
                Key::Down => 1,
                Key::Up => -1,
                Key::Tab => return if self.accept_suggestion() { glib::Propagation::Stop } else { glib::Propagation::Proceed },
                Key::Escape => {
                    self.suggest.popdown();
                    return glib::Propagation::Stop;
                }
                _ => 0,
            };
            if step != 0 {
                let n = self.suggest_list.selected_row().map_or(0, |r| r.index()) + step;
                if let Some(r) = self.suggest_list.row_at_index(n.max(0)) {
                    self.suggest_list.select_row(Some(&r));
                }
                return glib::Propagation::Stop;
            }
        }
        if key == Key::BackSpace && self.entry.position() == 0 && !self.terms.borrow().is_empty() {
            let last = self.terms.borrow().len() - 1;
            self.remove_term(last);
            self.emit_query();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }

    fn install_actions(self: &Rc<Self>, add: &gtk::MenuButton) {
        *self.me.borrow_mut() = Rc::downgrade(self);
        let group = gio::SimpleActionGroup::new();
        let insert = gio::SimpleAction::new("insert", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        insert.connect_activate(move |_, v| {
            let (Some(this), Some(op)) = (weak.upgrade(), v.and_then(|v| v.str().map(str::to_string))) else { return };
            let text = this.entry.text().trim().to_string();
            this.set_text(&if text.is_empty() { op } else { format!("{text} {op}") });
            this.entry.grab_focus();
            this.entry.set_position(-1);
        });
        group.add_action(&insert);
        let term = gio::SimpleAction::new("add", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        term.connect_activate(move |_, v| {
            if let (Some(this), Some(t)) = (weak.upgrade(), v.and_then(|v| v.str().and_then(Term::parse))) {
                this.add_term(t);
            }
        });
        group.add_action(&term);
        let date = gio::SimpleAction::new("date", Some(glib::VariantTy::STRING));
        let (weak, anchor) = (Rc::downgrade(self), add.downgrade());
        date.connect_activate(move |_, v| {
            let (Some(this), Some(anchor), Some(kind)) = (weak.upgrade(), anchor.upgrade(), v.and_then(|v| v.str().map(str::to_string))) else {
                return;
            };
            this.pick_date(&anchor, kind == "before");
        });
        group.add_action(&date);
        self.field.insert_action_group("search", Some(&group));
    }

    /// A calendar under the "+" button; picking a day adds the condition.
    fn pick_date(self: &Rc<Self>, anchor: &gtk::MenuButton, before: bool) {
        let calendar = gtk::Calendar::new();
        let title = gtk::Label::builder().label(if before { "Sent before" } else { "Sent on or after" }).css_classes(["heading"]).build();
        let column = gtk::Box::new(gtk::Orientation::Vertical, 6);
        column.append(&title);
        column.append(&calendar);
        let pop = gtk::Popover::builder().child(&column).halign(gtk::Align::End).build();
        pop.set_parent(anchor);
        pop.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        let weak = Rc::downgrade(self);
        let p = pop.downgrade();
        calendar.connect_day_selected(move |c| {
            let d = c.date();
            let day = format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day_of_month());
            if let Some(this) = weak.upgrade() {
                this.add_term(if before { Term::Before(day) } else { Term::After(day) });
            }
            if let Some(p) = p.upgrade() {
                p.popdown();
            }
        });
        pop.popup();
    }

    pub fn scope(&self) -> Scope {
        match self.scope.active_name().as_deref() {
            Some("account") => Scope::Account,
            Some("all") => Scope::All,
            _ => Scope::Folder,
        }
    }

    fn emit_query(&self) {
        let cb = self.on_query.borrow().clone();
        if let Some(cb) = cb {
            cb(self.query(), self.scope());
        }
    }

    /// Called after the text or the scope changes.
    pub fn connect_query(&self, f: impl Fn(String, Scope) + 'static) {
        *self.on_query.borrow_mut() = Some(Rc::new(f));
    }

    /// Called with a result the user picked.
    pub fn connect_open(&self, f: impl Fn(camel::Folder, String) + 'static) {
        *self.on_open.borrow_mut() = Some(Rc::new(f));
    }

    pub fn clear(&self) {
        let had = !self.checked().is_empty();
        self.hits.borrow_mut().clear();
        self.shown.borrow_mut().clear();
        self.suppress.set(true);
        self.store.remove_all();
        self.suppress.set(false);
        if had {
            self.emit_checked();
        }
    }

    fn rows(&self) -> Vec<MessageObject> {
        (0..self.store.n_items()).filter_map(|i| self.store.item(i).and_downcast::<MessageObject>()).collect()
    }


    /// Shows or hides the checkboxes; leaving selection mode unchecks all.
    pub fn set_select_mode(&self, on: bool) {
        self.select_mode.set(on);
        self.quick_select.set(false);
        if on {
            self.view.add_css_class("selection-mode");
        } else {
            self.view.remove_css_class("selection-mode");
        }
        if !on {
            for r in self.rows() {
                r.set_checked(false);
            }
        }
        for c in self.checks.borrow().iter().filter_map(|w| w.upgrade()) {
            c.set_visible(on);
        }
    }

    /// The checked results, as folders and UIDs.
    pub fn checked(&self) -> Vec<(camel::Folder, String)> {
        let hits = self.hits.borrow();
        self.rows().iter().filter(|r| r.checked()).filter_map(|r| hits.get(&r.data().thread).cloned()).collect()
    }

    pub fn set_all_checked(&self, on: bool) {
        for r in self.rows() {
            r.set_checked(on);
        }
        self.emit_checked();
    }

    /// Checks exactly the results of `kind`.
    pub fn check_kind(&self, kind: crate::message_list::Kind) {
        for r in self.rows() {
            r.set_checked(kind.matches(r.unread(), r.starred()));
        }
        self.emit_checked();
    }

    /// Called when a right click or long press asks to enter selection
    /// mode, or the last such check is removed.
    pub fn connect_mode_request(&self, f: impl Fn(bool) + 'static) {
        *self.on_mode.borrow_mut() = Some(Rc::new(f) as ModeRequest);
    }

    fn request_mode(&self, on: bool) {
        let cb = self.on_mode.borrow().clone();
        match cb {
            Some(cb) => cb(on),
            None => self.set_select_mode(on),
        }
    }

    /// Called when the checked results change.
    pub fn connect_checked(&self, f: impl Fn() + 'static) {
        *self.on_checked.borrow_mut() = Some(Rc::new(f));
    }

    fn emit_checked(&self) {
        if self.quick_select.get() && self.select_mode.get() && self.checked().is_empty() {
            self.request_mode(false);
        }
        let cb = self.on_checked.borrow().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    /// While results are checked the query and scope cannot change.
    pub fn set_locked(&self, locked: bool) {
        self.field.set_sensitive(!locked);
        // Both versions sit in one parent; disabling it covers both.
        if let Some(p) = self.scope.parent() {
            p.set_sensitive(!locked);
        }
    }

    /// Adds results not shown yet. `location` labels them with their
    /// folder when the scope goes beyond the open one. With `copies`, a
    /// message whose Message-ID already shows for the account is a copy
    /// and left out; one without a Message-ID always shows.
    pub fn add(&self, account: &str, folder: &camel::Folder, uids: &[String], location: Option<&str>, copies: bool) {
        let name = folder.full_name().map(|n| n.to_string()).unwrap_or_default();
        let mut rows = Vec::new();
        {
            let mut hits = self.hits.borrow_mut();
            let mut shown = self.shown.borrow_mut();
            for uid in uids {
                let k = key(account, &name, uid);
                if hits.contains_key(&k) {
                    continue;
                }
                let Some(info) = folder.message_info(uid) else { continue };
                let Some(row) = hit_row(&info, &k, location.map(str::to_string)) else { continue };
                let id = info.message_id();
                if copies && id != 0 && !shown.insert((account.to_string(), id)) {
                    continue;
                }
                hits.insert(k, (folder.clone(), uid.clone()));
                rows.push(row);
            }
        }
        self.suppress.set(true);
        self.store.extend_from_slice(&rows);
        self.suppress.set(false);
    }

    /// Drops results that left their folder.
    pub fn remove(&self, folder: &camel::Folder, uids: &[String]) {
        let gone: Vec<String> = self
            .hits
            .borrow()
            .iter()
            .filter(|(_, (f, u))| f == folder && uids.contains(u))
            .map(|(k, _)| k.clone())
            .collect();
        self.hits.borrow_mut().retain(|k, _| !gone.contains(k));
        let checked_gone = self.rows().iter().any(|r| r.checked() && gone.contains(&r.data().thread));
        self.suppress.set(true);
        self.store.retain(|o| {
            o.downcast_ref::<MessageObject>()
                .is_none_or(|m| !gone.contains(&m.data().thread))
        });
        self.suppress.set(false);
        if checked_gone {
            self.emit_checked();
        }
    }

    /// Updates read and star state after flag changes.
    pub fn refresh_flags(&self) {
        let hits = self.hits.borrow();
        for i in 0..self.store.n_items() {
            let Some(row) = self.store.item(i).and_downcast::<MessageObject>() else { continue };
            if let Some((folder, uid)) = hits.get(&row.data().thread) {
                let flags = folder.message_flags(uid);
                row.set_unread(flags & camel::MessageFlags::SEEN.bits() == 0);
                row.set_starred(flags & camel::MessageFlags::FLAGGED.bits() != 0);
            }
        }
    }

    pub fn unselect(&self) {
        self.suppress.set(true);
        self.selection.set_selected(gtk::INVALID_LIST_POSITION);
        self.suppress.set(false);
    }
}
