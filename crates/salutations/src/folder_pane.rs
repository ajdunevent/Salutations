//! The account and folder tree.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use crate::mail::camel;

use crate::folder_object::{FolderObject, SyncState};

/// What a message row drag carries; it never leaves the process.
#[derive(Clone, glib::Boxed)]
#[boxed_type(name = "SalutationsDraggedMessages")]
pub struct DraggedMessages {
    pub account_uid: String,
    pub folder: camel::Folder,
    pub uids: Vec<String>,
    /// From a thread's summary row: all of its messages.
    pub thread: bool,
}

/// What a folder row drag carries; it never leaves the process.
#[derive(Clone, glib::Boxed)]
#[boxed_type(name = "SalutationsDraggedFolder")]
pub struct DraggedFolder {
    pub account_uid: String,
    pub full_name: String,
}

/// What a drop on a folder or account row brings.
pub enum Dropped {
    Messages(DraggedMessages),
    /// A folder, to go under the row's folder, or to the top for an
    /// account row.
    Folder(DraggedFolder),
}

/// How long a drag must rest on a collapsed row before it expands.
const EXPAND_DELAY_MS: u64 = 700;

pub struct FolderPane {
    pub widget: gtk::ScrolledWindow,
    pub accounts: gio::ListStore,
    tree: gtk::TreeListModel,
    selection: gtk::SingleSelection,
    view: gtk::ListView,
}

impl FolderPane {
    /// `on_folder` gets each newly selected folder; `on_pick` runs when the
    /// user clicks or activates a folder row, even the selected one;
    /// `on_sync` gets an account row's sync button presses; `on_drop` gets
    /// messages or a folder dropped on a row; `on_files` gets files dropped
    /// on a folder; `movable` says which folders can be dragged.
    pub fn new(
        on_folder: impl Fn(&FolderObject) + 'static,
        on_pick: impl Fn() + 'static,
        on_sync: impl Fn(&FolderObject, &gtk::Button) + 'static,
        on_drop: impl Fn(&FolderObject, Dropped) + 'static,
        on_files: impl Fn(&FolderObject, Vec<gio::File>) + 'static,
        on_menu: impl Fn(&FolderObject, &gtk::Widget, f64, f64) + 'static,
        movable: impl Fn(&FolderObject) -> bool + 'static,
    ) -> Rc<Self> {
        let movable: Rc<dyn Fn(&FolderObject) -> bool> = Rc::new(movable);
        let on_menu: MenuHandler = Rc::new(on_menu);
        let on_drop: DropHandler = Rc::new(on_drop);
        let on_files: FilesHandler = Rc::new(on_files);
        let on_pick = Rc::new(on_pick);
        let accounts = gio::ListStore::new::<FolderObject>();
        let tree = gtk::TreeListModel::new(accounts.clone(), false, true, |item| {
            // An account's folders arrive after its row exists, so accounts
            // always get their (possibly empty) child model. Folder rows are
            // rebuilt whenever the tree changes. Hidden folders are left
            // out with their subfolders.
            let obj = item.downcast_ref::<FolderObject>()?;
            let filter = gtk::CustomFilter::new(|o| !o.downcast_ref::<FolderObject>().is_some_and(|f| f.hidden()));
            let shown = gtk::FilterListModel::new(Some(obj.children().clone()), Some(filter));
            (obj.is_account() || shown.n_items() > 0).then(|| shown.upcast())
        });
        remember_expansion(&tree);
        let selection = gtk::SingleSelection::builder()
            .model(&tree)
            .autoselect(false)
            .can_unselect(true)
            .build();
        let factory = gtk::SignalListItemFactory::new();
        let pick = on_pick.clone();
        factory.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("list item");
            let expander = gtk::TreeExpander::builder().indent_for_icon(true).build();
            let click = gtk::GestureClick::new();
            let weak = item.downgrade();
            let pick = pick.clone();
            click.connect_released(move |_, _, _, _| {
                if weak.upgrade().is_some_and(|i| is_folder_row(&i)) {
                    pick();
                }
            });
            expander.add_controller(click);
            // A right click or long press asks for the folder's menu.
            let menu_click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
            let long = gtk::GestureLongPress::builder().touch_only(true).build();
            for gesture in [menu_click.upcast_ref::<gtk::Gesture>().clone(), long.upcast_ref::<gtk::Gesture>().clone()] {
                let (weak, on_menu) = (item.downgrade(), on_menu.clone());
                let fire = move |g: &gtk::Gesture, x: f64, y: f64| {
                    let Some(item) = weak.upgrade() else { return };
                    let Some(obj) = item.item().and_downcast::<gtk::TreeListRow>().and_then(|r| r.item()).and_downcast::<FolderObject>()
                    else {
                        return;
                    };
                    let Some(w) = g.widget() else { return };
                    g.set_state(gtk::EventSequenceState::Claimed);
                    on_menu(&obj, &w, x, y);
                };
                if let Some(c) = gesture.downcast_ref::<gtk::GestureClick>() {
                    c.connect_pressed(move |g, _, x, y| fire(g.upcast_ref(), x, y));
                } else if let Some(l) = gesture.downcast_ref::<gtk::GestureLongPress>() {
                    l.connect_pressed(move |g, x, y| fire(g.upcast_ref(), x, y));
                }
                expander.add_controller(gesture);
            }
            expander.add_controller(drop_target(item, on_drop.clone()));
            expander.add_controller(folder_drag(item, movable.clone()));
            expander.add_controller(file_drop_target(item, on_files.clone()));
            item.set_child(Some(&expander));
        });
        let on_sync = Rc::new(on_sync);
        // Each bound row's handler saving its folding, by list item.
        let watching: Rc<RefCell<Vec<Watched>>> = Rc::default();
        let w = watching.clone();
        factory.connect_unbind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("list item");
            let mut list = w.borrow_mut();
            let (gone, kept): (Vec<_>, Vec<_>) = list.drain(..).partition(|(i, ..)| i.upgrade().is_none_or(|i| &i == item));
            *list = kept;
            drop(list);
            for (_, row, h) in gone {
                row.disconnect(h);
            }
        });
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("list item");
            let Some(row) = item.item().and_downcast::<gtk::TreeListRow>() else { return };
            if let Some(h) = save_expansion(&row) {
                watching.borrow_mut().push((item.downgrade(), row.clone(), h));
            }
            let Some(obj) = row.item().and_downcast::<FolderObject>() else { return };
            let expander = item.child().and_downcast::<gtk::TreeExpander>().expect("expander");
            expander.set_list_row(Some(&row));
            // The Unified Inbox's icon takes the expander's place.
            expander.set_indent_for_icon(!obj.unified());
            expander.set_child(Some(&row_widget(&obj, on_sync.clone())));
            item.set_selectable(obj.unified() || (!obj.is_account() && obj.selectable()));
            item.set_activatable(true);
        });
        let view = gtk::ListView::builder()
            .model(&selection)
            .factory(&factory)
            .css_classes(["navigation-sidebar"])
            .build();
        view.connect_activate(move |view, pos| {
            let Some(row) = view.model().and_then(|m| m.item(pos)).and_downcast::<gtk::TreeListRow>() else {
                return;
            };
            match row.item().and_downcast::<FolderObject>() {
                Some(o) if o.is_account() || (!o.unified() && !o.selectable()) => row.set_expanded(!row.is_expanded()),
                Some(_) => on_pick(),
                None => {}
            }
        });
        let on_folder = Rc::new(on_folder);
        selection.connect_selected_item_notify(move |sel| {
            if let Some(obj) = sel
                .selected_item()
                .and_downcast::<gtk::TreeListRow>()
                .and_then(|r| r.item().and_downcast::<FolderObject>())
                .filter(|o| !o.is_account())
            {
                on_folder(&obj);
            }
        });
        let widget = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&view)
            .build();
        let view = view.clone();
        Rc::new(Self { widget, accounts, tree, selection, view })
    }

    /// Selects a folder row without the user's involvement.
    pub fn select(&self, obj: &FolderObject) {
        for i in 0..self.tree.n_items() {
            if self
                .tree
                .item(i)
                .and_downcast::<gtk::TreeListRow>()
                .and_then(|r| r.item())
                .is_some_and(|o| &o == obj.upcast_ref::<glib::Object>())
            {
                self.selection.set_selected(i);
                return;
            }
        }
    }

    /// Adds a row at the top; GTK keeps the rows in view where they were,
    /// so a pane scrolled to the top would hide it.
    pub fn insert_top(&self, obj: &FolderObject) {
        let at_top = self.widget.vadjustment().value() == 0.0;
        self.accounts.insert(0, obj);
        if at_top {
            self.view.scroll_to(0, gtk::ListScrollFlags::NONE, None);
        }
    }

    pub fn selected(&self) -> Option<FolderObject> {
        self.selection
            .selected_item()
            .and_downcast::<gtk::TreeListRow>()
            .and_then(|r| r.item().and_downcast())
    }
}

fn row_of(item: &gtk::ListItem) -> Option<(gtk::TreeListRow, FolderObject)> {
    let row = item.item().and_downcast::<gtk::TreeListRow>()?;
    let obj = row.item().and_downcast::<FolderObject>()?;
    Some((row, obj))
}

fn dragged(target: &gtk::DropTarget) -> Option<Dropped> {
    let value = target.value()?;
    value
        .get::<DraggedMessages>()
        .map(Dropped::Messages)
        .or_else(|_| value.get::<DraggedFolder>().map(Dropped::Folder))
        .ok()
}

/// Whether the row `obj` takes the drop: messages go to any folder but
/// their own, in any account; a folder goes under another folder of its
/// account (not itself or one of its own) or to the account's top level,
/// where it is not already.
fn accepts(obj: &FolderObject, d: &Dropped) -> bool {
    if obj.full_name() == crate::folder_object::ALL_MAIL_ROW {
        return false;
    }
    match d {
        Dropped::Messages(m) => {
            !obj.is_account()
                && !obj.unified()
                && !(obj.account_uid() == m.account_uid && m.folder.full_name().as_deref() == Some(obj.full_name().as_str()))
        }
        Dropped::Folder(f) => {
            let parent = f.full_name.rsplit_once('/').map_or("", |(p, _)| p);
            obj.account_uid() == f.account_uid
                && !salutations_core::within(&obj.full_name(), &f.full_name)
                && if obj.is_account() { !parent.is_empty() } else { obj.full_name() != parent }
        }
    }
}

/// Starts a drag of a folder row, with the mouse or touchpad only: on
/// touch a long press opens the row's menu.
fn folder_drag(item: &gtk::ListItem, movable: Rc<dyn Fn(&FolderObject) -> bool>) -> gtk::DragSource {
    let drag = gtk::DragSource::new();
    drag.set_actions(gdk::DragAction::MOVE);
    let weak = item.downgrade();
    let label: Rc<RefCell<String>> = Rc::default();
    let l = label.clone();
    drag.connect_prepare(move |src, _, _| {
        if src.current_event_device().is_some_and(|d| d.source() == gdk::InputSource::Touchscreen) {
            return None;
        }
        let (_, obj) = row_of(&weak.upgrade()?)?;
        if obj.is_account() || obj.unified() || !movable(&obj) {
            return None;
        }
        *l.borrow_mut() = obj.title();
        let value = DraggedFolder { account_uid: obj.account_uid(), full_name: obj.full_name() }.to_value();
        Some(gdk::ContentProvider::for_value(&value))
    });
    drag.connect_drag_begin(move |_, d| {
        let text = gtk::Label::new(Some(label.borrow().as_str()));
        text.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.set_max_width_chars(40);
        text.add_css_class("drag-label");
        gtk::DragIcon::for_drag(d).set_child(Some(&text));
    });
    drag
}

/// The settings key of a sidebar row, None for rows that never fold.
fn collapse_key(obj: &FolderObject) -> Option<(String, String)> {
    if obj.unified() {
        None
    } else if obj.is_account() {
        Some((obj.account_uid(), salutations_core::settings::COLLAPSED_ACCOUNT.to_string()))
    } else {
        Some((obj.account_uid(), obj.full_name()))
    }
}

/// Rows start expanded; those the user collapsed stay collapsed, here and
/// after restarts and rebuilt trees. Rows come and go with the model, so
/// the collapsing waits for the model to settle.
fn remember_expansion(tree: &gtk::TreeListModel) {
    tree.connect_items_changed(move |tree, pos, _, added| {
        let st = salutations_core::Settings::get();
        let fold: Vec<FolderObject> = (pos..pos + added)
            .filter_map(|i| tree.item(i).and_downcast::<gtk::TreeListRow>())
            .filter(|row| row.is_expanded())
            .filter_map(|row| row.item().and_downcast::<FolderObject>())
            .filter(|o| collapse_key(o).is_some_and(|(a, p)| st.is_collapsed(&a, &p)))
            .collect();
        if fold.is_empty() {
            return;
        }
        let tree = tree.downgrade();
        glib::idle_add_local_once(move || {
            let Some(tree) = tree.upgrade() else { return };
            let mut i = 0;
            while i < tree.n_items() {
                if let Some(row) = tree.item(i).and_downcast::<gtk::TreeListRow>()
                    && row.is_expanded()
                    && row.item().is_some_and(|o| fold.iter().any(|f| f.upcast_ref::<glib::Object>() == &o))
                {
                    row.set_expanded(false);
                }
                i += 1;
            }
        });
    });
}

/// A bound list item's row and the handler saving its folding.
type Watched = (glib::WeakRef<gtk::ListItem>, gtk::TreeListRow, glib::SignalHandlerId);

/// Saves a row's folding when the user changes it.
fn save_expansion(row: &gtk::TreeListRow) -> Option<glib::SignalHandlerId> {
    let key = row.item().and_downcast::<FolderObject>().as_ref().and_then(collapse_key)?;
    Some(row.connect_expanded_notify(move |row| {
        // A row taken out of the tree, under a parent being collapsed,
        // reports itself collapsed too.
        if row.item().is_none() || !row.is_expandable() {
            return;
        }
        let mut st = salutations_core::Settings::get();
        if st.set_collapsed(&key.0, &key.1, !row.is_expanded())
            && let Err(e) = st.save()
        {
            glib::g_warning!("salutations", "Could not save settings: {}", e);
        }
    }))
}

/// Takes message and folder drags; a collapsed row expands after the
/// drag rests on it.
fn drop_target(item: &gtk::ListItem, on_drop: DropHandler) -> gtk::DropTarget {
    let target = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::MOVE);
    target.set_types(&[DraggedMessages::static_type(), DraggedFolder::static_type()]);
    // The value is needed before the drop to refuse the messages' own folder.
    target.set_preload(true);
    let timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let stop = {
        let timer = timer.clone();
        move || {
            if let Some(id) = timer.borrow_mut().take() {
                id.remove();
            }
        }
    };
    let action = {
        let item = item.downgrade();
        move |t: &gtk::DropTarget| {
            let ok = item
                .upgrade()
                .and_then(|i| row_of(&i))
                .zip(dragged(t))
                .is_some_and(|((_, obj), d)| accepts(&obj, &d));
            if ok { gdk::DragAction::MOVE } else { gdk::DragAction::empty() }
        }
    };
    let (item_weak, t2, a) = (item.downgrade(), timer.clone(), action.clone());
    target.connect_enter(move |t, _, _| {
        if let Some(id) = t2.borrow_mut().take() {
            id.remove();
        }
        let (item, tw, timer) = (item_weak.clone(), t.downgrade(), t2.clone());
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(EXPAND_DELAY_MS), move || {
            timer.borrow_mut().take();
            let (Some(item), Some(t)) = (item.upgrade(), tw.upgrade()) else { return };
            let (Some((row, _)), Some(_)) = (row_of(&item), dragged(&t)) else { return };
            if row.is_expandable() && !row.is_expanded() {
                row.set_expanded(true);
            }
        });
        *t2.borrow_mut() = Some(id);
        a(t)
    });
    target.connect_motion(move |t, _, _| action(t));
    let s = stop.clone();
    target.connect_leave(move |_| s());
    let item = item.downgrade();
    target.connect_drop(move |_, value, _, _| {
        stop();
        let Some(item) = item.upgrade() else { return false };
        let dropped = match value.get::<DraggedMessages>() {
            Ok(m) => Dropped::Messages(m),
            Err(_) => match value.get::<DraggedFolder>() {
                Ok(f) => Dropped::Folder(f),
                Err(_) => return false,
            },
        };
        let Some((_, obj)) = row_of(&item) else { return false };
        if !accepts(&obj, &dropped) {
            return false;
        }
        on_drop(&obj, dropped);
        true
    });
    target
}

/// Takes files from outside, to import into the row's folder.
fn file_drop_target(item: &gtk::ListItem, on_files: FilesHandler) -> gtk::DropTarget {
    let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    let weak = item.downgrade();
    target.connect_enter(move |_, _, _| {
        let folder = weak.upgrade().and_then(|i| row_of(&i)).is_some_and(|(_, obj)| !obj.is_account() && !obj.unified());
        if folder { gdk::DragAction::COPY } else { gdk::DragAction::empty() }
    });
    let item = item.downgrade();
    target.connect_drop(move |_, value, _, _| {
        let (Some(item), Ok(list)) = (item.upgrade(), value.get::<gdk::FileList>()) else { return false };
        let Some((_, obj)) = row_of(&item).filter(|(_, o)| !o.is_account() && !o.unified()) else { return false };
        on_files(&obj, list.files());
        true
    });
    target
}

fn is_folder_row(item: &gtk::ListItem) -> bool {
    item.item()
        .and_downcast::<gtk::TreeListRow>()
        .and_then(|r| r.item().and_downcast::<FolderObject>())
        .is_some_and(|o| !o.is_account())
}

type SyncHandler = Rc<dyn Fn(&FolderObject, &gtk::Button)>;
type MenuHandler = Rc<dyn Fn(&FolderObject, &gtk::Widget, f64, f64)>;
type DropHandler = Rc<dyn Fn(&FolderObject, Dropped)>;
type FilesHandler = Rc<dyn Fn(&FolderObject, Vec<gio::File>)>;

fn row_widget(obj: &FolderObject, on_sync: SyncHandler) -> gtk::Widget {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, if obj.unified() { 4 } else { 10 });
    if !obj.is_account() {
        let icon = gtk::Image::new();
        obj.bind_property("icon-name", &icon, "icon-name").sync_create().build();
        b.append(&icon);
    }
    let title = gtk::Label::new(None);
    obj.bind_property("title", &title, "label").sync_create().build();
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    b.append(&title);
    if obj.is_account() || obj.unified() {
        title.add_css_class("account-name");
    }
    if obj.is_account() {
        b.append(&sync_button(obj, on_sync));
    } else {
        let count = gtk::Label::new(None);
        count.add_css_class("folder-count");
        count.add_css_class("dimmed");
        obj.bind_property("unread", &count, "label")
            .transform_to(|_, n: i32| Some(if n > 0 { n.to_string() } else { String::new() }))
            .sync_create()
            .build();
        b.append(&count);
        if obj.unified() {
            b.append(&sync_button(obj, on_sync));
        }
    }
    b.upcast()
}

fn sync_button(obj: &FolderObject, on_sync: SyncHandler) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("flat");
    button.set_valign(gtk::Align::Center);
    let stack = gtk::Stack::new();
    stack.add_named(&gtk::Image::from_icon_name("view-refresh-symbolic"), Some("idle"));
    stack.add_named(&adw::Spinner::new(), Some("syncing"));
    stack.add_named(&gtk::Image::from_icon_name("network-offline-symbolic"), Some("offline"));
    stack.add_named(&gtk::Image::from_icon_name("dialog-warning-symbolic"), Some("error"));
    button.set_child(Some(&stack));
    let update = {
        let button = button.downgrade();
        let stack = stack.downgrade();
        move |obj: &FolderObject| {
            let (Some(button), Some(stack)) = (button.upgrade(), stack.upgrade()) else { return };
            let title = obj.title();
            let unsent = obj.unsent();
            let (page, tip) = match obj.sync_state() {
                SyncState::Syncing => ("syncing", format!("Syncing {title}; click to cancel")),
                SyncState::Error => ("error", obj.sync_message()),
                _ if unsent == 1 => ("error", "1 message not sent; click for details".to_string()),
                _ if unsent > 1 => ("error", format!("{unsent} messages not sent; click for details")),
                SyncState::Idle => ("idle", format!("Sync {title} now")),
                SyncState::Offline => ("offline", format!("{title} is offline; click to retry")),
            };
            stack.set_visible_child_name(page);
            button.set_tooltip_text(Some(&tip));
            if page == "error" {
                button.add_css_class("warning");
            } else {
                button.remove_css_class("warning");
            }
        }
    };
    update(obj);
    let handlers = std::cell::RefCell::new(vec![obj.connect_sync_state_notify(update.clone()), obj.connect_unsent_notify(update)]);
    let weak = obj.downgrade();
    button.connect_destroy(move |_| {
        if let Some(o) = weak.upgrade() {
            for h in handlers.take() {
                o.disconnect(h);
            }
        }
    });
    let weak = obj.downgrade();
    button.connect_clicked(move |b| {
        if let Some(o) = weak.upgrade() {
            on_sync(&o, b);
        }
    });
    button
}
