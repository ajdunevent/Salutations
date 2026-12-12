//! The composer's text view: a GtkSourceView that draws what a text tag
//! cannot, over the marks [`crate::markdown_marks`] hides. List bullets,
//! task boxes, quote bars, code boxes, rules, and table grids are painted
//! in `snapshot_layer`, which works in buffer coordinates.

use std::cell::{Cell, RefCell};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

/// Where the bullet's center sits left of the item's text.
const BULLET_GAP: f32 = 12.0;
const BULLET_RADIUS: f32 = 3.0;
const BOX_SIZE: f32 = 12.0;
pub const QUOTE_STEP: i32 = 16;
const QUOTE_BAR: f32 = 3.0;

/// Something to draw, at character offsets in the buffer.
#[derive(Debug, Clone, PartialEq)]
pub enum Ornament {
    /// Left of the text starting at `at`; the shape follows `depth`.
    Bullet { at: usize, depth: usize },
    /// A task box left of the text at `at`; `mark` is the character the
    /// click toggles.
    Task { at: usize, mark: usize, checked: bool },
    /// Bars for `depth` quote levels beside the line starting at `line`,
    /// and its text dimmed.
    Quote { line: usize, depth: usize },
    /// A box behind the lines from `start` to `end`.
    Code { start: usize, end: usize },
    Rule { line: usize },
    /// Column lines through the pipes at `pipes`, given as (offset, padding
    /// before the pipe, all its padding), along each row line in `rows`, a
    /// frame, and the header rule across the `header` line when shown.
    Table { pipes: Vec<(usize, f32, f32)>, rows: Vec<usize>, header: Option<usize> },
}

impl Ornament {
    /// The first and last offsets it is drawn beside.
    fn span(&self) -> (usize, usize) {
        match self {
            Ornament::Bullet { at, .. } | Ornament::Task { at, .. } => (*at, *at),
            Ornament::Quote { line, .. } | Ornament::Rule { line } => (*line, *line),
            Ornament::Code { start, end } => (*start, *end),
            Ornament::Table { pipes, rows, header } => {
                let all = || pipes.iter().map(|p| p.0).chain(rows.iter().copied()).chain(*header);
                (all().min().unwrap_or(0), all().max().unwrap_or(0))
            }
        }
    }
}

type Callback<T> = RefCell<Option<Box<dyn Fn(T)>>>;

mod imp {
    use super::*;
    use sourceview5::subclass::prelude::*;

    #[derive(Default)]
    pub struct ComposeView {
        pub ornaments: RefCell<Vec<Ornament>>,
        /// The widest table's width, margins included; the view asks for
        /// at least this much, so the composer scrolls sideways.
        pub content_width: Cell<i32>,
        /// How much wider than the visible area the view is.
        pub overflow: Cell<i32>,
        pub on_overflow: Callback<i32>,
        /// Task boxes as last drawn, in buffer coordinates.
        pub boxes: RefCell<Vec<(graphene::Rect, usize)>>,
        pub on_toggle: Callback<usize>,
        /// Margin added to the view's own for an empty last line; see
        /// [`super::ComposeView::set_empty_line_margin`].
        pub extra_left: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ComposeView {
        const NAME: &'static str = "SalutationsComposeView";
        type Type = super::ComposeView;
        type ParentType = sourceview5::View;
    }

    impl ObjectImpl for ComposeView {
        fn constructed(&self) {
            self.parent_constructed();
            let click = gtk::GestureClick::new();
            click.set_propagation_phase(gtk::PropagationPhase::Capture);
            let view = self.obj().downgrade();
            click.connect_pressed(move |g, _, x, y| {
                let Some(view) = view.upgrade() else { return };
                let (bx, by) = view.window_to_buffer_coords(gtk::TextWindowType::Widget, x as i32, y as i32);
                let point = graphene::Point::new(bx as f32, by as f32);
                let hit = view.imp().boxes.borrow().iter().find(|(r, _)| r.contains_point(&point)).map(|(_, m)| *m);
                if let Some(mark) = hit {
                    g.set_state(gtk::EventSequenceState::Claimed);
                    if let Some(f) = view.imp().on_toggle.borrow().as_ref() {
                        f(mark);
                    }
                }
            });
            self.obj().add_controller(click);
        }
    }

    impl WidgetImpl for ComposeView {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (min, nat, a, b) = self.parent_measure(orientation, for_size);
            if orientation == gtk::Orientation::Horizontal {
                let wide = self.content_width.get();
                return (min.max(wide), nat.max(wide), a, b);
            }
            (min, nat, a, b)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            let view = self.obj();
            let visible = view
                .ancestor(gtk::ScrolledWindow::static_type())
                .and_downcast::<gtk::ScrolledWindow>()
                .map_or(width, |s| s.hadjustment().page_size() as i32);
            let overflow = (width - visible).max(0);
            if overflow != self.overflow.replace(overflow) {
                // Retagging during allocation would allocate again.
                let view = view.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(view) = view.upgrade()
                        && let Some(f) = view.imp().on_overflow.borrow().as_ref()
                    {
                        f(view.imp().overflow.get());
                    }
                });
            }
        }
    }

    impl TextViewImpl for ComposeView {
        fn snapshot_layer(&self, layer: gtk::TextViewLayer, snapshot: gtk::Snapshot) {
            match layer {
                gtk::TextViewLayer::BelowText => self.draw_below(&snapshot),
                gtk::TextViewLayer::AboveText => self.draw_above(&snapshot),
                _ => {}
            }
            self.parent_snapshot_layer(layer, snapshot);
        }
    }

    impl ViewImpl for ComposeView {}

    impl ComposeView {
        fn iter(&self, offset: usize) -> gtk::TextIter {
            self.obj().buffer().iter_at_offset(offset as i32)
        }

        /// The top and height of the line holding `offset`, wrapped lines
        /// included.
        fn line_y(&self, offset: usize) -> (f32, f32) {
            let (y, h) = self.obj().line_yrange(&self.iter(offset));
            (y as f32, h as f32)
        }

        /// The left and right of the text column, in buffer coordinates.
        fn column(&self) -> (f32, f32) {
            let view = self.obj();
            let rect = view.visible_rect();
            (view.base_left_margin() as f32, (rect.x() + rect.width() - view.right_margin()) as f32)
        }

        /// The ornaments beside the lines in view.
        fn shown(&self) -> Vec<Ornament> {
            let view = self.obj();
            let rect = view.visible_rect();
            let top = view.iter_at_location(rect.x(), rect.y()).map_or(0, |mut i| {
                i.set_line_offset(0);
                i.offset() as usize
            });
            let bottom = view.iter_at_location(rect.x(), rect.y() + rect.height()).map_or(usize::MAX, |mut i| {
                i.forward_to_line_end();
                i.offset() as usize
            });
            self.ornaments.borrow().iter().filter(|o| o.span().1 >= top && o.span().0 <= bottom).cloned().collect()
        }

        fn colors(&self) -> (gdk::RGBA, gdk::RGBA, gdk::RGBA) {
            let fg = self.obj().color();
            let with = |a: f32| gdk::RGBA::new(fg.red(), fg.green(), fg.blue(), a);
            (with(0.55), with(0.25), with(0.06))
        }

        fn background(&self) -> gdk::RGBA {
            use sourceview5::prelude::*;
            let buffer = self.obj().buffer().downcast::<sourceview5::Buffer>().ok();
            buffer
                .and_then(|b| b.style_scheme())
                .and_then(|s| s.style("text"))
                .and_then(|s| s.background())
                .and_then(|c| gdk::RGBA::parse(c.as_str()).ok())
                .unwrap_or_else(|| {
                    if adw::StyleManager::default().is_dark() { gdk::RGBA::new(0.12, 0.12, 0.12, 1.0) } else { gdk::RGBA::WHITE }
                })
        }

        fn draw_below(&self, snapshot: &gtk::Snapshot) {
            let (_, _, fill) = self.colors();
            let (left, right) = self.column();
            for o in &self.shown() {
                if let Ornament::Code { start, end } = o {
                    let (top, _) = self.line_y(*start);
                    let (y, h) = self.line_y(*end);
                    let rect = graphene::Rect::new(left - 6.0, top - 2.0, right - left + 12.0, y + h - top + 4.0);
                    let rounded = gsk::RoundedRect::from_rect(rect, 6.0);
                    snapshot.push_rounded_clip(&rounded);
                    snapshot.append_color(&fill, &rect);
                    snapshot.pop();
                }
            }
        }

        fn draw_above(&self, snapshot: &gtk::Snapshot) {
            let (strong, faint, _) = self.colors();
            let accent = adw::StyleManager::default().accent_color_rgba();
            let (left, right) = self.column();
            let mut boxes = Vec::new();
            for o in &self.shown() {
                match o {
                    Ornament::Bullet { at, depth } => {
                        let loc = self.obj().iter_location(&self.iter(*at));
                        let (y, h) = (loc.y() as f32, loc.height() as f32);
                        let (cx, cy) = (loc.x() as f32 - BULLET_GAP, y + h / 2.0);
                        let r = BULLET_RADIUS;
                        let rect = graphene::Rect::new(cx - r, cy - r, 2.0 * r, 2.0 * r);
                        match depth % 3 {
                            0 => {
                                snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(rect, r));
                                snapshot.append_color(&strong, &rect);
                                snapshot.pop();
                            }
                            1 => {
                                let rounded = gsk::RoundedRect::from_rect(rect, r);
                                snapshot.append_border(&rounded, &[1.2; 4], &[strong; 4]);
                            }
                            _ => snapshot.append_color(&strong, &graphene::Rect::new(cx - r + 0.5, cy - r + 0.5, 2.0 * r - 1.0, 2.0 * r - 1.0)),
                        }
                    }
                    Ornament::Task { at, mark, checked } => {
                        let loc = self.obj().iter_location(&self.iter(*at));
                        let cy = loc.y() as f32 + loc.height() as f32 / 2.0;
                        let x = loc.x() as f32 - BULLET_GAP - BOX_SIZE / 2.0;
                        let rect = graphene::Rect::new(x, cy - BOX_SIZE / 2.0, BOX_SIZE, BOX_SIZE);
                        let rounded = gsk::RoundedRect::from_rect(rect, 3.0);
                        if *checked {
                            snapshot.push_rounded_clip(&rounded);
                            snapshot.append_color(&accent, &rect);
                            snapshot.pop();
                            let tick = gsk::PathBuilder::new();
                            tick.move_to(x + 2.5, cy);
                            tick.line_to(x + 5.0, cy + 2.8);
                            tick.line_to(x + 9.5, cy - 3.0);
                            snapshot.append_stroke(&tick.to_path(), &gsk::Stroke::new(1.8), &gdk::RGBA::WHITE);
                        } else {
                            snapshot.append_border(&rounded, &[1.4; 4], &[strong; 4]);
                        }
                        // A little larger than drawn, so clicks need not be exact.
                        boxes.push((graphene::Rect::new(x - 3.0, cy - BOX_SIZE / 2.0 - 3.0, BOX_SIZE + 6.0, BOX_SIZE + 6.0), *mark));
                    }
                    Ornament::Quote { line, depth } => {
                        let (y, h) = self.line_y(*line);
                        // The text dimmed as in the message view.
                        let mut veil = self.background();
                        veil.set_alpha(0.25);
                        snapshot.append_color(&veil, &graphene::Rect::new(left, y, right - left, h));
                        for k in 0..*depth {
                            let x = left + (k as i32 * QUOTE_STEP) as f32 + 2.0;
                            snapshot.append_color(&faint, &graphene::Rect::new(x, y, QUOTE_BAR, h));
                        }
                    }
                    Ornament::Rule { line } => {
                        let (y, h) = self.line_y(*line);
                        snapshot.append_color(&faint, &graphene::Rect::new(left, y + h / 2.0 - 0.5, right - left, 1.0));
                    }
                    Ornament::Table { pipes, rows, header } => {
                        let columns: Vec<f32> = pipes
                            .iter()
                            .map(|(at, before, all)| {
                                // Letter spacing widens the pipe's box; the
                                // rest is the pipe.
                                let loc = self.obj().iter_location(&self.iter(*at));
                                loc.x() as f32 + before + (loc.width() as f32 - all) / 2.0
                            })
                            .collect();
                        let (Some(first), Some(last)) = (columns.first().copied(), columns.last().copied()) else { continue };
                        for row in rows {
                            let (y, h) = self.line_y(*row);
                            for x in &columns {
                                snapshot.append_color(&faint, &graphene::Rect::new(x - 0.5, y, 1.0, h));
                            }
                        }
                        let edges: Vec<(f32, f32)> = rows.iter().map(|r| self.line_y(*r)).collect();
                        let top = edges.iter().map(|(y, _)| *y).fold(f32::MAX, f32::min);
                        let bottom = edges.iter().map(|(y, h)| y + h).fold(f32::MIN, f32::max);
                        if top < bottom {
                            snapshot.append_color(&faint, &graphene::Rect::new(first - 0.5, top, last - first + 1.0, 1.0));
                            snapshot.append_color(&faint, &graphene::Rect::new(first - 0.5, bottom - 1.0, last - first + 1.0, 1.0));
                        }
                        if let Some(at) = header {
                            let (y, h) = self.line_y(*at);
                            snapshot.append_color(&strong, &graphene::Rect::new(first - 0.5, y + h / 2.0 - 0.5, last - first + 1.0, 1.0));
                        }
                    }
                    Ornament::Code { .. } => {}
                }
            }
            *self.boxes.borrow_mut() = boxes;
        }
    }
}

glib::wrapper! {
    pub struct ComposeView(ObjectSubclass<imp::ComposeView>)
        @extends sourceview5::View, gtk::TextView, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable, gtk::ConstraintTarget, gtk::Scrollable;
}

impl ComposeView {
    pub fn with_buffer(buffer: &sourceview5::Buffer) -> Self {
        glib::Object::builder().property("buffer", buffer).build()
    }

    pub fn set_ornaments(&self, ornaments: Vec<Ornament>) {
        if *self.imp().ornaments.borrow() != ornaments {
            *self.imp().ornaments.borrow_mut() = ornaments;
            self.queue_draw();
        }
    }

    pub fn set_content_width(&self, width: i32) {
        if self.imp().content_width.replace(width) != width {
            self.queue_resize();
        }
    }

    /// The left margin set for the view, without the part added for an
    /// empty last line.
    pub fn base_left_margin(&self) -> i32 {
        self.left_margin() - self.imp().extra_left.get()
    }

    /// Moves an empty last line `extra` pixels right. It has no character
    /// to carry a tag, and GTK applies no indent to an empty line, but the
    /// view's margin does reach it; every other line carries its margin in
    /// a tag, so only that line moves.
    pub fn set_empty_line_margin(&self, extra: i32) {
        let old = self.imp().extra_left.replace(extra);
        if old != extra {
            self.set_left_margin(self.left_margin() - old + extra);
        }
    }

    #[cfg(test)]
    pub fn imp_ornaments(&self) -> Vec<Ornament> {
        self.imp().ornaments.borrow().clone()
    }

    /// How much wider than the visible area the view is.
    pub fn overflow(&self) -> i32 {
        self.imp().overflow.get()
    }

    pub fn connect_overflow(&self, f: impl Fn(i32) + 'static) {
        *self.imp().on_overflow.borrow_mut() = Some(Box::new(f));
    }

    /// `f` gets the offset of the task mark clicked.
    pub fn connect_toggle(&self, f: impl Fn(usize) + 'static) {
        *self.imp().on_toggle.borrow_mut() = Some(Box::new(f));
    }
}
