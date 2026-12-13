//! A label and extra widgets that are dropped whole when they do not fit:
//! a message row's preview and its label pills, at the right, once the
//! preview is down to `keep` pixels.

use std::cell::{Cell, RefCell};

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

const SPACING: i32 = 6;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PillLine {
        pub main: RefCell<Option<gtk::Widget>>,
        pub extra: RefCell<Option<gtk::Widget>>,
        pub keep: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PillLine {
        const NAME: &'static str = "SalutationsPillLine";
        type Type = super::PillLine;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for PillLine {
        fn dispose(&self) {
            for w in [self.main.take(), self.extra.take()].into_iter().flatten() {
                w.unparent();
            }
        }
    }

    impl WidgetImpl for PillLine {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let main = self.main.borrow().clone();
            let extra = self.extra.borrow().clone();
            let m = main.as_ref().map_or((0, 0, -1, -1), |w| w.measure(orientation, -1));
            let e = extra.as_ref().filter(|w| w.is_visible()).map(|w| w.measure(orientation, -1));
            match orientation {
                gtk::Orientation::Horizontal => {
                    let nat = m.1 + e.map_or(0, |e| e.1 + SPACING);
                    (m.0, nat, -1, -1)
                }
                _ => {
                    let e = e.unwrap_or((0, 0, -1, -1));
                    (m.0.max(e.0), m.1.max(e.1), m.2, m.3)
                }
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let main = self.main.borrow().clone();
            let extra = self.extra.borrow().clone();
            let Some(main) = main else { return };
            let (_, main_nat, _, _) = main.measure(gtk::Orientation::Horizontal, -1);
            let extra = extra.filter(|w| w.is_visible());
            let extra_nat = extra.as_ref().map_or(0, |w| w.measure(gtk::Orientation::Horizontal, -1).1);
            let keep = main_nat.min(self.keep.get());
            let fits = extra.is_some() && keep + SPACING + extra_nat <= width;
            if let Some(e) = &extra {
                e.set_child_visible(fits);
            }
            if fits {
                let e = extra.expect("checked");
                let (_, eh, _, _) = e.measure(gtk::Orientation::Vertical, extra_nat);
                let x = width - extra_nat;
                main.allocate(x - SPACING, height, baseline, None);
                let y = (height - eh).max(0) / 2;
                e.allocate(extra_nat, eh.min(height), -1, Some(gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(x as f32, y as f32))));
            } else {
                main.allocate(width, height, baseline, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct PillLine(ObjectSubclass<imp::PillLine>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PillLine {
    pub fn new(main: &impl IsA<gtk::Widget>, extra: Option<&impl IsA<gtk::Widget>>, keep: i32) -> Self {
        let this: Self = glib::Object::new();
        this.imp().keep.set(keep);
        main.set_parent(&this);
        *this.imp().main.borrow_mut() = Some(main.clone().upcast());
        if let Some(e) = extra {
            e.set_parent(&this);
            *this.imp().extra.borrow_mut() = Some(e.clone().upcast());
        }
        this
    }
}

/// A label's name as a small rounded pill.
pub fn pill(title: &str, small: bool) -> gtk::Label {
    let l = gtk::Label::builder()
        .label(title)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .max_width_chars(if small { 14 } else { 24 })
        .valign(gtk::Align::Center)
        .build();
    l.add_css_class("label-pill");
    if small {
        l.add_css_class("caption");
    }
    l
}

/// Up to two labels' pills, then "+N" for the rest.
pub fn pills(titles: &[String]) -> Option<gtk::Box> {
    if titles.is_empty() {
        return None;
    }
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    for t in titles.iter().take(2) {
        b.append(&pill(t, true));
    }
    if titles.len() > 2 {
        let more = pill(&format!("+{}", titles.len() - 2), true);
        more.set_tooltip_text(Some(&titles[2..].join(", ")));
        b.append(&more);
    }
    Some(b)
}
