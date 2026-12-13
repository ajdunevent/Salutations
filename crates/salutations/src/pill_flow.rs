//! Rows of compact toggle pills, each placed in the first row with room
//! for it. Pills past the last row go into a menu at its end.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::gio;

type ToggleHandler = Rc<dyn Fn(&str, bool)>;

const SPACING: i32 = 6;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PillFlow {
        pub max_rows: Cell<usize>,
        /// Key and button of each pill, in order.
        pub pills: RefCell<Vec<(String, gtk::ToggleButton)>>,
        pub more: RefCell<Option<gtk::MenuButton>>,
        /// Pills in the menu, by index, from the last allocation.
        pub hidden: RefCell<Vec<usize>>,
        pub tooltip: RefCell<Option<String>>,
        pub updating: Cell<bool>,
        pub on_toggled: RefCell<Option<ToggleHandler>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PillFlow {
        const NAME: &'static str = "SalutationsPillFlow";
        type Type = super::PillFlow;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for PillFlow {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for PillFlow {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let obj = self.obj();
            let more = obj.more();
            let pills = self.pills.borrow();
            if orientation == gtk::Orientation::Horizontal {
                let more_width = more.measure(orientation, -1).1;
                let min = pills.iter().map(|(_, p)| p.measure(orientation, -1).0).max().unwrap_or(0).max(more_width);
                let natural =
                    pills.iter().map(|(_, p)| p.measure(orientation, -1).1).sum::<i32>() + SPACING * (pills.len() as i32 - 1).max(0);
                return (min, natural.max(min), -1, -1);
            }
            drop(pills);
            let width = if for_size < 0 { i32::MAX } else { for_size };
            let rows = obj.place(width).0;
            let height = rows.iter().map(|r| r.height).sum::<i32>() + SPACING * (rows.len() as i32 - 1).max(0);
            (height, height, -1, -1)
        }

        fn size_allocate(&self, width: i32, _height: i32, _baseline: i32) {
            let obj = self.obj();
            let (rows, hidden) = obj.place(width);
            for &i in &hidden {
                if let Some((_, p)) = self.pills.borrow().get(i) {
                    p.set_child_visible(false);
                }
            }
            let more = obj.more();
            more.set_child_visible(!hidden.is_empty());
            let mut y = 0;
            for row in rows {
                let mut x = 0;
                for (w, cw) in &row.items {
                    w.set_child_visible(true);
                    w.size_allocate(&gtk::Allocation::new(x, y, *cw, row.height), -1);
                    x += cw + SPACING;
                }
                y += row.height + SPACING;
            }
            *self.hidden.borrow_mut() = hidden;
        }
    }
}

glib::wrapper! {
    pub struct PillFlow(ObjectSubclass<imp::PillFlow>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

struct Row {
    items: Vec<(gtk::Widget, i32)>,
    /// Index of each pill in `items`; None for the menu button.
    pills: Vec<Option<usize>>,
    used: i32,
    height: i32,
}

impl Row {
    fn push(&mut self, w: gtk::Widget, width: i32, height: i32, pill: Option<usize>) {
        self.used += if self.items.is_empty() { width } else { SPACING + width };
        self.height = self.height.max(height);
        self.items.push((w, width));
        self.pills.push(pill);
    }

    fn room(&self, width: i32, limit: i32) -> bool {
        self.used + if self.items.is_empty() { width } else { SPACING + width } <= limit
    }
}

impl PillFlow {
    pub fn new(max_rows: usize) -> Self {
        let this: Self = glib::Object::new();
        this.imp().max_rows.set(max_rows.max(1));
        let more = gtk::MenuButton::builder()
            .icon_name("pan-down-symbolic")
            .tooltip_text("More labels")
            .css_classes(["pill-more"])
            .build();
        more.set_parent(&this);
        let weak = this.downgrade();
        more.set_create_popup_func(move |b| {
            if let Some(this) = weak.upgrade() {
                this.fill_menu(b);
            }
        });
        *this.imp().more.borrow_mut() = Some(more);
        this
    }

    fn more(&self) -> gtk::MenuButton {
        self.imp().more.borrow().clone().expect("menu button")
    }

    /// The tooltip of every pill.
    pub fn set_pill_tooltip(&self, text: Option<&str>) {
        *self.imp().tooltip.borrow_mut() = text.map(str::to_string);
        for (_, p) in self.imp().pills.borrow().iter() {
            p.set_tooltip_text(text);
        }
    }

    /// Called with a pill's key when the user turns it on or off.
    pub fn connect_toggled(&self, f: impl Fn(&str, bool) + 'static) {
        *self.imp().on_toggled.borrow_mut() = Some(Rc::new(f));
    }

    /// Shows a pill per (key, title, on), in order.
    pub fn set_pills(&self, pills: &[(String, String, bool)]) {
        let imp = self.imp();
        imp.updating.set(true);
        let same = {
            let old = imp.pills.borrow();
            old.len() == pills.len()
                && old.iter().zip(pills).all(|((k, b), (key, title, _))| k == key && b.label().is_some_and(|l| l == *title))
        };
        if same {
            for ((_, b), (_, _, on)) in imp.pills.borrow().iter().zip(pills) {
                b.set_active(*on);
            }
        } else {
            for (_, b) in imp.pills.take() {
                b.unparent();
            }
            let more = self.more();
            let mut list = Vec::new();
            for (key, title, on) in pills {
                let b = gtk::ToggleButton::builder().label(title.as_str()).active(*on).css_classes(["pill", "compact-pill"]).build();
                b.set_tooltip_text(imp.tooltip.borrow().as_deref());
                if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    l.set_max_width_chars(30);
                }
                let weak = self.downgrade();
                let k = key.clone();
                b.connect_toggled(move |b| {
                    let Some(this) = weak.upgrade() else { return };
                    if this.imp().updating.get() {
                        return;
                    }
                    let f = this.imp().on_toggled.borrow().clone();
                    if let Some(f) = f {
                        f(&k, b.is_active());
                    }
                });
                b.insert_before(self, Some(&more));
                list.push((key.clone(), b));
            }
            *imp.pills.borrow_mut() = list;
            self.queue_resize();
        }
        imp.updating.set(false);
    }

    /// Rows for `width`, at most `max_rows` of them, and the pills left
    /// for the menu, which then ends the last row.
    fn place(&self, width: i32) -> (Vec<Row>, Vec<usize>) {
        let imp = self.imp();
        let max = imp.max_rows.get();
        let mut rows: Vec<Row> = Vec::new();
        let mut hidden = Vec::new();
        for (i, (_, p)) in imp.pills.borrow().iter().enumerate() {
            let w = p.measure(gtk::Orientation::Horizontal, -1).1.min(width);
            let h = p.measure(gtk::Orientation::Vertical, w).1;
            if let Some(r) = rows.iter_mut().find(|r| r.room(w, width)) {
                r.push(p.clone().upcast(), w, h, Some(i));
            } else if rows.len() < max {
                let mut r = Row { items: Vec::new(), pills: Vec::new(), used: 0, height: 0 };
                r.push(p.clone().upcast(), w, h, Some(i));
                rows.push(r);
            } else {
                hidden.push(i);
            }
        }
        if !hidden.is_empty() {
            let more = self.more();
            let w = more.measure(gtk::Orientation::Horizontal, -1).1.min(width);
            let h = more.measure(gtk::Orientation::Vertical, w).1;
            let last = rows.last_mut().expect("a row");
            while !last.room(w, width) && !last.items.is_empty() {
                last.items.pop();
                if let Some(Some(i)) = last.pills.pop() {
                    hidden.push(i);
                }
                last.used = last.items.iter().map(|(_, w)| *w).sum::<i32>() + SPACING * (last.items.len() as i32 - 1).max(0);
            }
            last.push(more.upcast(), w, h, None);
            hidden.sort_unstable();
        }
        (rows, hidden)
    }

    /// The menu of pills that did not fit, as check items.
    fn fill_menu(&self, button: &gtk::MenuButton) {
        let imp = self.imp();
        let menu = gio::Menu::new();
        let group = gio::SimpleActionGroup::new();
        for &i in imp.hidden.borrow().iter() {
            let Some((_, p)) = imp.pills.borrow().get(i).cloned() else { continue };
            let name = format!("pill{i}");
            let action = gio::SimpleAction::new_stateful(&name, None, &p.is_active().to_variant());
            action.connect_change_state(move |a, v| {
                if let Some(on) = v.and_then(|v| v.get::<bool>()) {
                    a.set_state(&on.to_variant());
                    p.set_active(on);
                }
            });
            group.add_action(&action);
            let title = imp.pills.borrow()[i].1.label().unwrap_or_default().replace('_', "__");
            menu.append(Some(&title), Some(&format!("pills.{name}")));
        }
        button.insert_action_group("pills", Some(&group));
        button.set_menu_model(Some(&menu));
    }
}
