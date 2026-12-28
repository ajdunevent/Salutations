//! Tiles laid out in rows, wrapping at the width given. Collapsed, only the
//! first two rows are shown; the owner learns how many rows there are and
//! how many tiles are hidden after each layout, to offer Show All.

use std::cell::{Cell, RefCell};

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

const SPACING: i32 = 6;
const COLLAPSED_ROWS: usize = 2;

type Overflow = Box<dyn Fn(usize, usize)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct TileGrid {
        pub tiles: RefCell<Vec<gtk::Widget>>,
        pub expanded: Cell<bool>,
        /// The last tile takes the rest of its row (a text entry after
        /// recipient pills); it starts a new row below this width.
        pub stretch_last: Cell<Option<i32>>,
        /// Rows and hidden tiles last reported.
        pub reported: Cell<(usize, usize)>,
        pub on_overflow: RefCell<Option<Overflow>>,
        /// With two or more tiles, each takes at most half a row, squeezed
        /// with [`squeeze`] as far as needed first.
        pub two_columns: Cell<bool>,
        /// Each tile's squeeze level, changed only between layouts: GTK
        /// keeps a widget's old measurements when it changes during one.
        pub levels: RefCell<Vec<u8>>,
        pub wanted: RefCell<Vec<u8>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TileGrid {
        const NAME: &'static str = "SalutationsTileGrid";
        type Type = super::TileGrid;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for TileGrid {
        fn dispose(&self) {
            for t in self.tiles.take() {
                t.unparent();
            }
        }
    }

    impl TileGrid {
        /// Each tile's row and width at `width`, and the row height.
        pub fn layout(&self, width: i32) -> (Vec<(usize, i32)>, i32) {
            let mut out = Vec::new();
            let (mut row, mut x, mut height) = (0usize, 0i32, 0i32);
            let tiles = self.tiles.borrow();
            let last = tiles.len().saturating_sub(1);
            let half = (self.two_columns.get() && tiles.len() > 1 && width > 0).then(|| (width - SPACING) / 2);
            let levels = self.levels.borrow();
            let mut wanted = Vec::with_capacity(tiles.len());
            for (i, t) in tiles.iter().enumerate() {
                let (min, mut nat, _, _) = t.measure(gtk::Orientation::Horizontal, -1);
                if self.two_columns.get() {
                    let full = nat + SAVED[levels.get(i).copied().unwrap_or(0) as usize];
                    let level = match half {
                        Some(half) => (0..SAVED.len()).find(|&l| full - SAVED[l] <= half).unwrap_or(SAVED.len() - 1),
                        None if width > 0 => 0,
                        None => levels.get(i).copied().unwrap_or(0) as usize,
                    };
                    nat = full - SAVED[level];
                    wanted.push(level as u8);
                }
                let cap = half.unwrap_or(width);
                let mut w = if width > 0 { nat.min(cap).max(min) } else { nat };
                if let Some(least) = self.stretch_last.get().filter(|_| i == last && width > 0) {
                    let rest = width - x;
                    w = if rest >= least.max(min) { rest } else { width };
                }
                if x > 0 && width > 0 && x + w > width {
                    row += 1;
                    x = 0;
                }
                out.push((row, w));
                x += w + SPACING;
                height = height.max(t.measure(gtk::Orientation::Vertical, w).1);
            }
            drop(levels);
            // Measured without a width, nothing tells how much to squeeze.
            if self.two_columns.get() && width > 0 && *self.wanted.borrow() != wanted {
                *self.wanted.borrow_mut() = wanted;
                let obj = self.obj().downgrade();
                glib::idle_add_local_once(move || {
                    let Some(o) = obj.upgrade() else { return };
                    let imp = o.imp();
                    let wanted = imp.wanted.borrow().clone();
                    if *imp.levels.borrow() == wanted {
                        return;
                    }
                    for (t, l) in imp.tiles.borrow().iter().zip(&wanted) {
                        squeeze(t, *l);
                    }
                    *imp.levels.borrow_mut() = wanted;
                    o.queue_resize();
                });
            }
            (out, height)
        }

        fn limit(&self) -> usize {
            if self.expanded.get() { usize::MAX } else { COLLAPSED_ROWS }
        }
    }

    impl WidgetImpl for TileGrid {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let tiles = self.tiles.borrow();
            if orientation == gtk::Orientation::Horizontal {
                let min = tiles.iter().map(|t| t.measure(orientation, -1).0).max().unwrap_or(0);
                let nat: i32 = tiles.iter().map(|t| t.measure(orientation, -1).1 + SPACING).sum::<i32>() - SPACING;
                return (min, nat.max(min), -1, -1);
            }
            drop(tiles);
            let (rows, height) = self.layout(for_size);
            let n = rows.last().map_or(0, |(r, _)| r + 1).min(self.limit()) as i32;
            let h = if n == 0 { 0 } else { n * height + (n - 1) * SPACING };
            (h, h, -1, -1)
        }

        fn size_allocate(&self, width: i32, given: i32, _baseline: i32) {
            let (rows, height) = self.layout(width);
            let limit = self.limit();
            // Rows sit in the middle of a taller allocation (a field row).
            let shown = rows.last().map_or(0, |(r, _)| r + 1).min(limit) as i32;
            let top = ((given - (shown * height + (shown - 1).max(0) * SPACING)) / 2).max(0);
            let mut hidden = 0;
            let (mut x, mut current) = (0, 0);
            for (t, (row, w)) in self.tiles.borrow().iter().zip(&rows) {
                if *row != current {
                    current = *row;
                    x = 0;
                }
                let show = *row < limit;
                t.set_child_visible(show);
                if show {
                    let y = top + *row as i32 * (height + SPACING);
                    t.size_allocate(&gtk::Allocation::new(x, y, *w, height), -1);
                } else {
                    hidden += 1;
                }
                x += w + SPACING;
            }
            let total = rows.last().map_or(0, |(r, _)| r + 1);
            if self.reported.replace((total, hidden)) != (total, hidden) {
                // The owner changes other widgets, which cannot happen
                // during this allocation.
                let obj = self.obj().downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(o) = obj.upgrade() {
                        let (total, hidden) = o.imp().reported.get();
                        if let Some(f) = o.imp().on_overflow.borrow().as_ref() {
                            f(total, hidden);
                        }
                    }
                });
            }
        }
    }
}

glib::wrapper! {
    pub struct TileGrid(ObjectSubclass<imp::TileGrid>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for TileGrid {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl TileGrid {
    pub fn set_tiles(&self, tiles: Vec<gtk::Widget>) {
        // Tiles kept from before stay parented, so a focused one keeps focus.
        for t in self.imp().tiles.take() {
            if !tiles.contains(&t) {
                t.unparent();
            }
        }
        for t in tiles.iter().rev() {
            if t.parent().as_ref() != Some(self.upcast_ref()) {
                t.set_parent(self);
            }
            // Child order sets focus and drawing order.
            t.insert_before(self, self.first_child().as_ref());
        }
        if self.imp().two_columns.get() {
            for t in &tiles {
                squeeze(t, 0);
            }
        }
        *self.imp().levels.borrow_mut() = vec![0; tiles.len()];
        self.imp().wanted.borrow_mut().clear();
        *self.imp().tiles.borrow_mut() = tiles;
        self.queue_resize();
    }

    /// See `stretch_last`; also never collapses.
    pub fn set_stretch_last(&self, least: i32) {
        self.imp().stretch_last.set(Some(least));
        self.imp().expanded.set(true);
    }

    pub fn set_expanded(&self, on: bool) {
        self.imp().expanded.set(on);
        self.queue_resize();
    }

    pub fn is_expanded(&self) -> bool {
        self.imp().expanded.get()
    }

    /// See `two_columns`.
    pub fn set_two_columns(&self, on: bool) {
        self.imp().two_columns.set(on);
        self.queue_resize();
    }

    /// Called with the number of rows and of hidden tiles when they change.
    pub fn connect_overflow(&self, f: impl Fn(usize, usize) + 'static) {
        *self.imp().on_overflow.borrow_mut() = Some(Box::new(f));
    }
}

/// A tile's type icon and its name and size, for a file of `mime` named
/// `name`. Full-color icons: themes rarely have symbolic ones for every type.
pub fn file_label(name: &str, size: Option<&str>, mime: &str) -> gtk::Box {
    use gtk::gio;
    // Saved drafts and some senders label every file octet-stream.
    let kind = match gio::content_type_from_mime_type(mime) {
        Some(k) if !gio::content_type_is_unknown(&k) && mime != "application/octet-stream" => k,
        _ => gio::content_type_guess(Some(name), None).0,
    };
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    b.add_css_class("file-label");
    let icon = gtk::Image::from_gicon(&gio::content_type_get_icon(&kind));
    icon.set_pixel_size(32);
    icon.add_css_class("file-icon");
    b.append(&icon);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    text.set_valign(gtk::Align::Center);
    // Shortened before the extension, which stays.
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 6 => name.split_at(i),
        _ => (name, ""),
    };
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    line.set_tooltip_text(Some(name));
    line.append(&gtk::Label::builder().label(stem).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).max_width_chars(20).build());
    if !ext.is_empty() {
        line.append(&gtk::Label::new(Some(ext)));
    }
    text.append(&line);
    if let Some(size) = size {
        text.append(&gtk::Label::builder().label(size).xalign(0.0).css_classes(["size", "dimmed"]).build());
    }
    b.append(&text);
    b
}

/// The width each squeeze level saves: less padding (12 + 2 px), then a
/// smaller icon, less space after it, and less padding (8 + 4 + 2 + 2 px).
/// Kept in step with [`squeeze`].
const SAVED: [i32; 3] = [0, 14, 30];

/// Sets an attachment tile's padding (its first and last child's margins,
/// which take effect at once, as style classes do not) and icon size for
/// squeeze `level`.
fn squeeze(tile: &gtk::Widget, level: u8) {
    // Flat buttons in tiles have 2 px side padding (style.css), so level 0
    // adds the rest of a button's usual 10 px to the start.
    let (start, end, vertical) = match level {
        0 => (18, 6, 6),
        1 => (6, 4, 4),
        _ => (4, 2, 4),
    };
    if let (Some(first), Some(last)) = (tile.first_child(), tile.last_child()) {
        first.set_margin_start(start);
        last.set_margin_end(end);
        for c in [&first, &last] {
            c.set_margin_top(vertical);
            c.set_margin_bottom(vertical);
        }
    }
    fn find(w: &gtk::Widget, class: &str) -> Option<gtk::Widget> {
        if w.has_css_class(class) {
            return Some(w.clone());
        }
        let mut c = w.first_child();
        while let Some(x) = c {
            if let Some(f) = find(&x, class) {
                return Some(f);
            }
            c = x.next_sibling();
        }
        None
    }
    if let Some(icon) = find(tile, "file-icon").and_downcast::<gtk::Image>() {
        icon.set_pixel_size(if level < 2 { 32 } else { 24 });
    }
    if let Some(b) = find(tile, "file-label").and_downcast::<gtk::Box>() {
        b.set_spacing(if level < 2 { 8 } else { 4 });
    }
}
