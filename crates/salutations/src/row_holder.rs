//! A message row with its hover buttons overlaid. While they show, the row
//! under them is hidden and the text running up to them fades out, so a
//! long sender name does not show through the buttons.

use std::cell::{Cell, RefCell};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

/// How far before the buttons the fade starts.
const FADE: f32 = 32.0;

mod imp {
    use super::*;

    pub type Fill = Box<dyn Fn(&super::RowHolder)>;

    #[derive(Default)]
    pub struct RowHolder {
        /// The row, first among the children; the buttons come after it.
        pub main: RefCell<Option<gtk::Widget>>,
        /// The buttons' width and height while they show.
        pub covered: Cell<Option<(f32, f32)>>,
        /// No row yet; it is made when the holder first comes on screen.
        pub pending: Cell<bool>,
        pub on_fill: RefCell<Option<Fill>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RowHolder {
        const NAME: &'static str = "SalutationsRowHolder";
        type Type = super::RowHolder;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for RowHolder {
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for RowHolder {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (mut min, mut nat) = (0, 0);
            let mut c = self.obj().first_child();
            while let Some(child) = c {
                if child.should_layout() {
                    let (m, n, _, _) = child.measure(orientation, for_size);
                    min = min.max(m);
                    nat = nat.max(n);
                }
                c = child.next_sibling();
            }
            (min, nat, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let obj = self.obj();
            // ListView allocates only the rows on screen. Filling clears
            // `pending`; while the item is between rows it stays, for the
            // next row bound.
            if self.pending.get()
                && let Some(fill) = self.on_fill.borrow().as_ref()
            {
                fill(&obj);
            }
            let mut c = obj.first_child();
            while let Some(child) = c {
                if child.should_layout() {
                    child.allocate(width, height, baseline, None);
                }
                c = child.next_sibling();
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (Some((bw, bh)), Some(main)) = (self.covered.get(), self.main.borrow().clone()) else {
                return self.parent_snapshot(snapshot);
            };
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let start = (w - bw - FADE).max(0.0);
            let opaque = gdk::RGBA::BLACK;
            let clear = gdk::RGBA::TRANSPARENT;
            // The mask: everything below the buttons' band, and that band up
            // to where the fade starts; the fade; nothing under the buttons.
            snapshot.push_mask(gsk::MaskMode::Alpha);
            snapshot.append_color(&opaque, &graphene::Rect::new(0.0, bh, w, (h - bh).max(0.0)));
            snapshot.append_color(&opaque, &graphene::Rect::new(0.0, 0.0, start, bh));
            snapshot.append_linear_gradient(
                &graphene::Rect::new(start, 0.0, FADE, bh),
                &graphene::Point::new(start, 0.0),
                &graphene::Point::new(start + FADE, 0.0),
                &[gsk::ColorStop::new(0.0, opaque), gsk::ColorStop::new(1.0, clear)],
            );
            snapshot.pop();
            obj.snapshot_child(&main, snapshot);
            snapshot.pop();
            let mut c = obj.first_child();
            while let Some(child) = c {
                if child != main {
                    obj.snapshot_child(&child, snapshot);
                }
                c = child.next_sibling();
            }
        }
    }
}

glib::wrapper! {
    pub struct RowHolder(ObjectSubclass<imp::RowHolder>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl RowHolder {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// The row, if it has been made.
    pub fn row(&self) -> Option<gtk::Widget> {
        self.imp().main.borrow().clone()
    }

    /// Drops the row and stands in for it at `height` until shown.
    pub fn set_placeholder(&self, height: i32) {
        self.set_child(None::<&gtk::Widget>);
        self.set_size_request(-1, height);
        self.imp().pending.set(true);
        // GTK skips size_allocate for a widget whose size did not change,
        // and only that fills a placeholder.
        self.queue_allocate();
    }

    /// Makes the row when a placeholder first comes on screen.
    pub fn connect_fill(&self, f: impl Fn(&Self) + 'static) {
        *self.imp().on_fill.borrow_mut() = Some(Box::new(f));
    }

    /// Replaces the row.
    pub fn set_child(&self, child: Option<&impl IsA<gtk::Widget>>) {
        if self.imp().pending.take() {
            self.set_size_request(-1, -1);
        }
        if let Some(old) = self.imp().main.take() {
            old.unparent();
        }
        if let Some(c) = child {
            c.insert_after(self, None::<&gtk::Widget>);
            *self.imp().main.borrow_mut() = Some(c.clone().upcast());
        }
    }

    /// Adds a widget over the row: the buttons.
    pub fn add_overlay(&self, w: &impl IsA<gtk::Widget>) {
        w.insert_before(self, None::<&gtk::Widget>);
    }

    /// The buttons' size while they show; None when they are hidden.
    pub fn set_covered(&self, covered: Option<(f32, f32)>) {
        if self.imp().covered.replace(covered) != covered {
            self.queue_draw();
        }
    }
}
