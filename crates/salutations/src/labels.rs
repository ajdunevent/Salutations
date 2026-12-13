//! Label widgets: the label filter bar under the list's header and the
//! label picker.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

type ChangeHandler = Rc<dyn Fn(Vec<String>)>;

/// A pill per label; the list shows messages with all of the chosen
/// labels.
pub struct LabelFilterBar {
    pub revealer: gtk::Revealer,
    pills: crate::pill_flow::PillFlow,
    active: RefCell<Vec<String>>,
    on_change: RefCell<Option<ChangeHandler>>,
}

impl LabelFilterBar {
    pub fn new() -> Rc<Self> {
        let pills = crate::pill_flow::PillFlow::new(3);
        pills.set_hexpand(true);
        pills.add_css_class("label-bar");
        let revealer = gtk::Revealer::builder().transition_type(gtk::RevealerTransitionType::SlideDown).child(&pills).build();
        let this = Rc::new(LabelFilterBar { revealer, pills: pills.clone(), active: RefCell::new(Vec::new()), on_change: RefCell::new(None) });
        let weak = Rc::downgrade(&this);
        pills.connect_toggled(move |full, on| {
            let Some(this) = weak.upgrade() else { return };
            {
                let mut a = this.active.borrow_mut();
                a.retain(|x| x != full);
                if on {
                    a.push(full.to_string());
                }
            }
            let f = this.on_change.borrow().clone();
            let active = this.active.borrow().clone();
            if let Some(f) = f {
                f(active);
            }
        });
        this
    }

    /// Called with the chosen labels.
    pub fn connect_change(&self, f: impl Fn(Vec<String>) + 'static) {
        *self.on_change.borrow_mut() = Some(Rc::new(f));
    }

    /// Shows a pill for each of `labels`, those in `active` on.
    pub fn set(&self, labels: Vec<(String, String)>, active: &[String]) {
        let mut labels = labels;
        // Chosen labels keep their pills when no listed message has them.
        for a in active {
            if !labels.iter().any(|(f, _)| f == a) {
                labels.push((a.clone(), a.clone()));
            }
        }
        let pills: Vec<(String, String, bool)> = labels
            .into_iter()
            .map(|(f, t)| {
                let on = active.contains(&f);
                (f, t, on)
            })
            .collect();
        self.pills.set_pills(&pills);
        *self.active.borrow_mut() = active.to_vec();
    }
}

/// A picker row: the label's full name (or a new label's name), its box,
/// its starting state, and whether it is new.
type PickerRow = (String, gtk::CheckButton, Has, bool);

/// A label's state across the messages the picker acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Has {
    All,
    Some,
    None,
}

/// What the picker changes: labels to add and remove by full name, and
/// names of labels to create and add.
#[derive(Debug, Default)]
pub struct Picked {
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub create: Vec<String>,
}

/// The "Labels" dialog: a checkbox per label, a search, and a row that
/// creates a label from the search text. Only boxes the user changed are
/// applied.
pub async fn pick(parent: &impl IsA<gtk::Widget>, labels: Vec<(String, String)>, has: HashMap<String, Has>, reading: bool) -> Option<Picked> {
    let dialog = adw::Dialog::builder().title("Labels").content_width(360).content_height(480).build();
    let cancel = gtk::Button::with_mnemonic("_Cancel");
    let apply = gtk::Button::builder().label("_Apply").use_underline(true).css_classes(["suggested-action"]).build();
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&apply);
    let search = gtk::SearchEntry::builder().placeholder_text("Search or create a label").margin_start(12).margin_end(12).margin_top(6).margin_bottom(6).build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .valign(gtk::Align::Start)
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(12)
        .build();
    let scroller = gtk::ScrolledWindow::builder().child(&list).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    if reading {
        let banner = adw::Banner::builder().title("Still reading labels; some may not be shown").revealed(true).build();
        content.append(&banner);
    }
    content.append(&search);
    content.append(&scroller);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&content));
    dialog.set_child(Some(&view));

    let rows: Rc<RefCell<Vec<PickerRow>>> = Rc::default();
    let add_row = {
        let (list, rows) = (list.clone(), rows.clone());
        move |full: String, title: String, start: Has, new: bool| -> gtk::CheckButton {
            let check = gtk::CheckButton::builder().valign(gtk::Align::Center).build();
            match start {
                Has::All => check.set_active(true),
                Has::Some => check.set_inconsistent(true),
                Has::None => {}
            }
            // A mixed box becomes checked, then unchecked.
            check.connect_toggled(|c| c.set_inconsistent(false));
            let row = adw::ActionRow::builder().title(glib::markup_escape_text(&title).as_str()).activatable_widget(&check).build();
            row.add_prefix(&check);
            // Before the create row, once it is there.
            list.insert(&row, rows.borrow().len() as i32);
            rows.borrow_mut().push((full, check.clone(), start, new));
            check
        }
    };
    for (full, title) in &labels {
        add_row(full.clone(), title.clone(), has.get(full).copied().unwrap_or(Has::None), false);
    }
    let create = adw::ActionRow::builder().activatable(true).visible(false).build();
    create.add_prefix(&gtk::Image::from_icon_name("list-add-symbolic"));
    list.append(&create);
    // Whether the search text names a label that does not exist yet.
    let creatable = {
        let rows = rows.clone();
        let titles: Vec<String> = labels.iter().map(|(_, t)| t.to_lowercase()).collect();
        Rc::new(move |text: &str| {
            let lower = text.to_lowercase();
            let known = titles.contains(&lower) || rows.borrow().iter().any(|(f, _, _, new)| *new && f.to_lowercase() == lower);
            !text.is_empty() && !text.contains('/') && !known
        })
    };
    {
        let (list, create, creatable) = (list.clone(), create.clone(), creatable.clone());
        search.connect_search_changed(move |e| {
            let text = e.text().trim().to_string();
            let lower = text.to_lowercase();
            let mut i = 0;
            while let Some(row) = list.row_at_index(i) {
                if row != *create.upcast_ref::<gtk::ListBoxRow>() {
                    let title = row.downcast_ref::<adw::ActionRow>().map(|r| r.title().to_lowercase()).unwrap_or_default();
                    row.set_visible(lower.is_empty() || title.contains(&lower));
                }
                i += 1;
            }
            create.set_visible(creatable(&text));
            create.set_title(&format!("Create label ‘{}’", glib::markup_escape_text(&text)));
        });
    }
    let make = {
        let (search, add_row, creatable) = (search.clone(), add_row.clone(), creatable.clone());
        Rc::new(move || {
            let name = search.text().trim().to_string();
            if creatable(&name) {
                add_row(name.clone(), name, Has::None, true).set_active(true);
                search.set_text("");
            }
        })
    };
    {
        let make = make.clone();
        create.connect_activated(move |_| make());
    }
    // Enter creates the label without waiting for the search to settle.
    search.connect_activate(move |_| make());
    let result: Rc<RefCell<Option<Picked>>> = Rc::default();
    let (tx, rx) = futures_channel::oneshot::channel::<()>();
    let tx = Rc::new(RefCell::new(Some(tx)));
    {
        let (dialog, tx) = (dialog.clone(), tx.clone());
        cancel.connect_clicked(move |_| {
            dialog.close();
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(());
            }
        });
    }
    {
        let (dialog, tx, rows, result) = (dialog.clone(), tx.clone(), rows.clone(), result.clone());
        apply.connect_clicked(move |_| {
            let mut picked = Picked::default();
            for (full, check, start, new) in rows.borrow().iter() {
                let now = if check.is_inconsistent() { Has::Some } else if check.is_active() { Has::All } else { Has::None };
                if now == *start {
                    continue;
                }
                match (now, new) {
                    (Has::All, true) => picked.create.push(full.clone()),
                    (Has::All, false) => picked.add.push(full.clone()),
                    (Has::None, false) => picked.remove.push(full.clone()),
                    _ => {}
                }
            }
            *result.borrow_mut() = Some(picked);
            dialog.close();
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(());
            }
        });
    }
    {
        let tx = tx.clone();
        dialog.connect_closed(move |_| {
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(());
            }
        });
    }
    dialog.present(Some(parent));
    search.grab_focus();
    let _ = rx.await;
    result.take()
}
