//! Markdown in the composer shown formatted. Emphasis, strikethrough, code,
//! and heading sizes are text tags; list markers, quote marks, rules, and
//! table pipes give way to what [`ComposeView`] draws; and the marks of the
//! construct or line at the cursor show for editing. "Show all Markdown
//! formatting marks" keeps every mark and draws nothing.
//!
//! Hidden marks are shrunk to no size. The `invisible` property makes GTK
//! abort with "Byte index N is off the end of the line" (GNOME/gtk#8346,
//! unfixed in GTK 4.24.2); `invisible_text_canary` below shows when a GTK
//! release has the fix.
//! The tags sit on top of GtkSourceView's Markdown highlighting, which
//! keeps its colors and the spell checker's no-check regions.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib, pango};
use salutations_core::compose::{self, Align, ItemKind, MarkdownLayout, StyleKind};

use crate::compose_view::{ComposeView, Ornament, QUOTE_STEP};

const HIDDEN: &str = "md-hidden";
/// Table pipes: shrunk like hidden marks, and carrying the cells' padding as
/// letter spacing, which is absolute and so survives the shrinking.
const PIPE: &str = "md-pipe";
const TABLE: &str = "md-table";
const DIM: &str = "md-dim";
/// Plain text over all of it, beneath Salutations' other styles: only what
/// the parser messages are sent with recognizes gets styled.
/// GtkSourceView's looser Markdown rules color "#word" as a heading, for one.
const BASE: &str = "md-base";
/// List markers, in the text's color.
const MARKER: &str = "md-marker";
const CODE_BLOCK: &str = "md-code-block";
/// A link reference definition, dimmed while the cursor is away from it
/// and its links.
const DEFINITION: &str = "md-definition";
/// A definition and the links that use it, while the cursor is in one.
const REFERENCE: &str = "md-reference";
/// Space above a hidden rule's line, which the shrunken text leaves
/// without height, to keep its drawn line a line apart from the next.
const RULE_LINE: &str = "md-rule-line";
const LINK: &str = "md-link";
/// A link whose address has no scheme, in a warning color.
const RELATIVE_LINK: &str = "md-relative-link";
/// Heading sizes, H1 first.
const HEADING_SCALES: [f64; 6] = [1.6, 1.4, 1.25, 1.15, 1.05, 1.0];
const LIST_STEP: i32 = 24;

pub struct MarkdownMarks {
    view: ComposeView,
    buffer: gtk::TextBuffer,
    text: RefCell<String>,
    layout: RefCell<MarkdownLayout>,
    markdown: Cell<bool>,
    /// Padding and paragraph tags made so far, by name.
    made: RefCell<HashSet<String>>,
    /// The tags the text alone calls for, from the last edit.
    statics: RefCell<Tags>,
    /// The tags of the pass being laid out.
    want: RefCell<Tags>,
    /// The first line of the list item holding the cursor.
    item: Cell<Option<usize>>,
}

/// Ranges by tag name, as character offsets.
type Tags = HashMap<String, Vec<(usize, usize)>>;

/// `ranges` sorted, with overlapping and touching ones joined.
fn merged(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|(a, b)| a < b);
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The parts of `a` outside `b`; both sorted and disjoint.
fn subtract(a: &[(usize, usize)], b: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut j = 0;
    for &(mut start, end) in a {
        while j < b.len() && b[j].1 <= start {
            j += 1;
        }
        let mut k = j;
        while k < b.len() && b[k].0 < end {
            if b[k].0 > start {
                out.push((start, b[k].0));
            }
            start = start.max(b[k].1);
            k += 1;
        }
        if start < end {
            out.push((start, end));
        }
    }
    out
}

fn style_tag(kind: StyleKind) -> String {
    match kind {
        StyleKind::Strong => "md-strong".into(),
        StyleKind::Emphasis => "md-emphasis".into(),
        StyleKind::Strike => "md-strike".into(),
        StyleKind::Code => "md-code".into(),
        StyleKind::Heading(n) => format!("md-h{n}"),
        StyleKind::Link { relative: false } => LINK.into(),
        StyleKind::Link { relative: true } => RELATIVE_LINK.into(),
    }
}

/// Salutations' style tags, lowest first. They sit above GtkSourceView's,
/// whose colors suit code more than a message; hidden marks above all.
fn ours() -> Vec<String> {
    std::iter::once(BASE.to_string())
        .chain((1..=HEADING_SCALES.len()).map(|n| format!("md-h{n}")))
        .chain(["md-strong", "md-emphasis", "md-strike", "md-code", CODE_BLOCK, MARKER, LINK, RELATIVE_LINK, DIM, DEFINITION, REFERENCE, PIPE, HIDDEN].map(String::from))
        .collect()
}

/// Spacing for a cell: before its text and after it, by alignment.
fn split(extra: f32, align: Align) -> (f32, f32) {
    match align {
        Align::Right => (extra, 0.0),
        Align::Center => ((extra / 2.0).floor(), extra - (extra / 2.0).floor()),
        Align::Left | Align::None => (0.0, extra),
    }
}

impl MarkdownMarks {
    pub fn new(view: &ComposeView) -> Rc<Self> {
        let buffer = view.buffer();
        let table = buffer.tag_table();
        let add = |tag: gtk::TextTag| {
            table.add(&tag);
        };
        // GTK draws a fully transparent foreground as opaque; the scale hides.
        add(gtk::TextTag::builder().name(HIDDEN).scale(0.0).build());
        add(gtk::TextTag::builder().name(PIPE).scale(0.0).build());
        add(gtk::TextTag::builder().name(TABLE).family("monospace").wrap_mode(gtk::WrapMode::None).build());
        add(gtk::TextTag::builder().name(DIM).build());
        add(gtk::TextTag::builder()
            .name(BASE)
            .weight(400)
            .style(pango::Style::Normal)
            .underline(pango::Underline::None)
            .strikethrough(false)
            .build());
        add(gtk::TextTag::builder().name("md-strong").weight(700).build());
        add(gtk::TextTag::builder().name("md-emphasis").style(pango::Style::Italic).build());
        add(gtk::TextTag::builder().name("md-strike").strikethrough(true).build());
        add(gtk::TextTag::builder().name("md-code").family("monospace").build());
        add(gtk::TextTag::builder().name(CODE_BLOCK).family("monospace").build());
        add(gtk::TextTag::builder().name(RULE_LINE).build());
        add(gtk::TextTag::builder().name(DEFINITION).build());
        add(gtk::TextTag::builder().name(REFERENCE).build());
        add(gtk::TextTag::builder().name(MARKER).weight(400).build());
        add(gtk::TextTag::builder().name(LINK).underline(pango::Underline::Single).build());
        add(gtk::TextTag::builder().name(RELATIVE_LINK).underline(pango::Underline::Single).build());
        for (i, scale) in HEADING_SCALES.iter().enumerate() {
            add(gtk::TextTag::builder().name(format!("md-h{}", i + 1)).scale(*scale).weight(700).build());
        }
        let this = Rc::new(MarkdownMarks {
            view: view.clone(),
            buffer,
            text: RefCell::default(),
            layout: RefCell::default(),
            markdown: Cell::new(false),
            made: RefCell::default(),
            statics: RefCell::default(),
            want: RefCell::default(),
            item: Cell::new(None),
        });
        let weak = Rc::downgrade(&this);
        view.connect_toggle(move |mark| {
            if let Some(this) = weak.upgrade() {
                this.toggle(mark);
            }
        });
        let style = adw::StyleManager::default();
        for property in ["dark", "accent-color"] {
            let weak = Rc::downgrade(&this);
            style.connect_notify_local(Some(property), move |_, _| {
                if let Some(this) = weak.upgrade() {
                    this.paint();
                }
            });
        }
        let weak = Rc::downgrade(&this);
        view.connect_overflow(move |_| {
            if let Some(this) = weak.upgrade() {
                this.cursor_moved();
            }
        });
        this
    }

    fn range(&self, start: usize, end: usize) -> (gtk::TextIter, gtk::TextIter) {
        (self.buffer.iter_at_offset(start as i32), self.buffer.iter_at_offset(end as i32))
    }

    fn tag(&self, name: &str, range: (usize, usize)) {
        if range.0 < range.1 {
            self.want.borrow_mut().entry(name.to_string()).or_default().push(range);
        }
    }

    /// Where `tag` is in the buffer.
    fn tagged(&self, tag: &gtk::TextTag) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut iter = self.buffer.start_iter();
        if !iter.has_tag(tag) && !iter.forward_to_tag_toggle(Some(tag)) {
            return out;
        }
        loop {
            let start = iter.offset() as usize;
            iter.forward_to_tag_toggle(Some(tag));
            out.push((start, iter.offset() as usize));
            if !iter.forward_to_tag_toggle(Some(tag)) {
                return out;
            }
        }
    }

    /// Gives the buffer the pass's tags, changing only what differs: each
    /// change lays its lines out again.
    fn commit(&self) {
        let mut want = self.want.take();
        let table = self.buffer.tag_table();
        let names: HashSet<String> = Self::static_tags()
            .chain([HIDDEN, PIPE, RULE_LINE, DEFINITION, REFERENCE].map(String::from))
            .chain(self.made.borrow().iter().cloned())
            .chain(want.keys().cloned())
            .collect();
        for name in names {
            let Some(tag) = table.lookup(&name) else { continue };
            let now = self.tagged(&tag);
            let wanted = merged(want.remove(&name).unwrap_or_default());
            for (start, end) in subtract(&now, &wanted) {
                let (a, b) = self.range(start, end);
                self.buffer.remove_tag(&tag, &a, &b);
            }
            for (start, end) in subtract(&wanted, &now) {
                let (a, b) = self.range(start, end);
                self.buffer.apply_tag(&tag, &a, &b);
            }
        }
    }

    fn static_tags() -> impl Iterator<Item = String> {
        [BASE, TABLE, DIM, "md-strong", "md-emphasis", "md-strike", "md-code", CODE_BLOCK, MARKER, LINK, RELATIVE_LINK]
            .into_iter()
            .map(String::from)
            .chain((1..=HEADING_SCALES.len()).map(|n| format!("md-h{n}")))
    }

    /// The colors of the style tags: the text's for headings, markers, and
    /// code, the accent for links, and Adwaita's warning color for links
    /// without a scheme.
    fn paint(&self) {
        let fg = self.view.color();
        let manager = adw::StyleManager::default();
        let dark = manager.is_dark();
        let with = |alpha: f32| gdk::RGBA::new(fg.red(), fg.green(), fg.blue(), alpha);
        let warning = gdk::RGBA::parse(if dark { "#f8e45c" } else { "#9c6e03" }).unwrap_or(fg);
        let table = self.buffer.tag_table();
        let set = |name: &str, color: gdk::RGBA| {
            if let Some(tag) = table.lookup(name)
                && tag.foreground_rgba().as_ref() != Some(&color)
            {
                tag.set_foreground_rgba(Some(&color));
            }
        };
        let set_background = |name: &str, color: gdk::RGBA| {
            if let Some(tag) = table.lookup(name)
                && tag.background_rgba().as_ref() != Some(&color)
            {
                tag.set_background_rgba(Some(&color));
            }
        };
        set(BASE, fg);
        for n in 1..=HEADING_SCALES.len() {
            set(&format!("md-h{n}"), fg);
        }
        for name in [MARKER, CODE_BLOCK, "md-code"] {
            set(name, fg);
        }
        set(DIM, with(0.5));
        set(DEFINITION, with(0.5));
        let accent = manager.accent_color().to_rgba();
        set_background(REFERENCE, gdk::RGBA::new(accent.red(), accent.green(), accent.blue(), 0.2));
        set(LINK, manager.accent_color().to_standalone_rgba(dark));
        set(RELATIVE_LINK, warning);
        set_background("md-code", with(0.08));
    }

    /// A tag made on first use, and remembered for [`Self::commit`].
    fn made_tag(&self, name: String, build: impl FnOnce() -> gtk::TextTag) -> String {
        let table = self.buffer.tag_table();
        if table.lookup(&name).is_none() {
            table.add(&build());
        }
        self.made.borrow_mut().insert(name.clone());
        name
    }

    fn pad_tag(&self, px: f32) -> String {
        let units = (px * pango::SCALE as f32).round() as i32;
        self.made_tag(format!("md-pad-{units}"), || gtk::TextTag::builder().name(format!("md-pad-{units}")).letter_spacing(units).build())
    }

    /// Margins in pixels; `right` is None to keep the view's.
    fn paragraph_tag(&self, left: i32, indent: i32, right: Option<i32>) -> String {
        let name = format!("md-par-{left}-{indent}-{}", right.unwrap_or(-1));
        self.made_tag(name.clone(), || {
            let tag = gtk::TextTag::builder().name(name.as_str()).left_margin(left).indent(indent).build();
            if let Some(r) = right {
                tag.set_right_margin(r);
            }
            tag
        })
    }

    /// Puts Salutations' tags above every other, in the order of [`ours`];
    /// GtkSourceView adds its tags as it highlights, above those added
    /// before. Nothing changes when they are in place, since each change
    /// lays the text out again.
    fn raise_ours(&self) {
        let table = self.buffer.tag_table();
        let tags: Vec<gtk::TextTag> = ours().iter().filter_map(|n| table.lookup(n)).collect();
        let top = table.size() - tags.len() as i32;
        if tags.iter().enumerate().all(|(i, t)| t.priority() == top + i as i32) {
            return;
        }
        // Each moved to the top in turn ends below the ones after it.
        for tag in &tags {
            tag.set_priority(table.size() - 1);
        }
    }

    /// The pixel width of `text` in the view's font, or its monospace.
    fn width(&self, text: &str, mono: bool) -> f32 {
        let layout = self.view.create_pango_layout(Some(text));
        if mono {
            let attrs = pango::AttrList::new();
            attrs.insert(pango::AttrString::new_family("monospace"));
            layout.set_attributes(Some(&attrs));
        }
        layout.size().0 as f32 / pango::SCALE as f32
    }

    /// The height of a line of `text` at `scale`, in pixels.
    fn line_height(&self, text: &str, scale: f64) -> i32 {
        let layout = self.view.create_pango_layout(Some(text));
        let attrs = pango::AttrList::new();
        attrs.insert(pango::AttrFloat::new_scale(scale));
        layout.set_attributes(Some(&attrs));
        layout.pixel_size().1
    }

    /// After an edit or a change of format. `text` is the buffer's whole
    /// text, with a character for each image, so offsets match.
    pub fn text_changed(self: &Rc<Self>, text: &str, markdown: bool) {
        self.want.borrow_mut().clear();
        self.statics.borrow_mut().clear();
        self.markdown.set(markdown);
        *self.text.borrow_mut() = text.to_string();
        if !markdown {
            *self.layout.borrow_mut() = MarkdownLayout::default();
            self.cursor_moved();
            return;
        }
        let layout = compose::markdown_layout(text);
        for s in layout.styles.iter().filter(|s| !matches!(s.kind, StyleKind::Heading(_))) {
            self.tag(&style_tag(s.kind), (s.start, s.end));
        }
        self.paint();
        self.tag(BASE, (0, text.chars().count()));
        for item in &layout.blocks.items {
            self.tag(MARKER, item.marker);
        }
        for c in &layout.blocks.code {
            self.tag(CODE_BLOCK, c.lines);
            for f in &c.fences {
                self.tag(DIM, *f);
            }
        }
        for t in &layout.blocks.tables {
            let (start, end) = (t.rows[0].line.0, t.rows.last().map_or(0, |r| r.line.1));
            self.tag(TABLE, (start, end));
            for cell in &t.rows[0].cells {
                self.tag("md-strong", cell.text);
            }
        }
        *self.layout.borrow_mut() = layout;
        *self.statics.borrow_mut() = self.want.take();
        self.cursor_moved();
    }

    /// Heading sizes, except for a Setext heading whose underline is on the
    /// cursor's line: "-" under text starts one, and "- item" makes it a
    /// list instead.
    fn style_headings(&self, at: usize) {
        let chars: Vec<char> = self.text.borrow().chars().collect();
        for s in &self.layout.borrow().styles {
            let StyleKind::Heading(_) = s.kind else { continue };
            let Some(body) = chars.get(s.start..s.end) else { continue };
            // A Setext underline of one "-" or "=" on the cursor's line may
            // be a list marker being typed.
            let typing = body.iter().rposition(|c| *c == '\n').is_some_and(|i| {
                let underline: String = body[i + 1..].iter().collect();
                (s.start + i + 1..=s.end).contains(&at) && underline.trim().chars().count() == 1
            });
            if !typing {
                self.tag(&style_tag(s.kind), (s.start, s.end));
            }
        }
    }

    /// Lays out every mark and drawing for the cursor where it is.
    pub fn cursor_moved(self: &Rc<Self>) {
        *self.want.borrow_mut() = self.statics.borrow().clone();
        self.place_marks();
        self.commit();
    }

    fn place_marks(self: &Rc<Self>) {
        if !self.markdown.get() {
            self.view.set_empty_line_margin(0);
            self.view.set_ornaments(Vec::new());
            self.view.set_content_width(0);
            return;
        }
        let cursor = self.buffer.iter_at_mark(&self.buffer.get_insert());
        let at = cursor.offset() as usize;
        self.note_item(at);
        self.style_headings(at);
        if salutations_core::Settings::get().show_markdown_marks {
            self.view.set_ornaments(Vec::new());
            self.view.set_content_width(0);
            self.overflow_margins(&BTreeMap::new(), &[]);
            return;
        }
        self.raise_ours();
        let layout = self.layout.borrow();
        let on_line = |(start, end): (usize, usize)| (start..=end).contains(&at);
        // The definition the cursor is in, or that the link it is in uses.
        let within = |(a, b): (usize, usize)| (a..=b).contains(&at);
        let definition = layout
            .references
            .iter()
            .find(|r| within(r.link))
            .map(|r| r.definition)
            .or_else(|| layout.definitions.iter().copied().find(|d| within(*d)));
        let linked: Vec<(usize, usize)> = layout.references.iter().filter(|r| Some(r.definition) == definition).map(|r| r.link).collect();
        for d in &layout.definitions {
            if Some(*d) != definition {
                self.tag(DEFINITION, *d);
            }
        }
        if let Some(d) = definition
            && !linked.is_empty()
        {
            for range in linked.iter().chain([&d]) {
                self.tag(REFERENCE, *range);
            }
        }
        let mut hide: Vec<(usize, usize)> = Vec::new();
        for m in &layout.marks {
            if !within((m.start, m.end)) && !linked.contains(&(m.start, m.end)) {
                hide.extend(m.ranges.iter().copied());
            }
        }
        let mut ornaments = Vec::new();
        // Each line's left margin beyond the view's, and how far its first
        // line starts left of that.
        let mut lines: BTreeMap<usize, (i32, i32)> = BTreeMap::new();
        let blocks = &layout.blocks;
        let text = self.text.borrow();
        let chars: Vec<char> = text.chars().collect();
        let slice = |a: usize, b: usize| chars.get(a..b).map(|c| c.iter().collect::<String>()).unwrap_or_default();
        // On the cursor's line, marks before the text hang left of it, so
        // the text holds still as they show.
        let hang_of = |a: usize, b: usize, room: i32| (self.width(&slice(a, b), false).round() as i32).min(room);
        let mut quote_px: HashMap<usize, (i32, usize)> = HashMap::new();
        for q in &blocks.quotes {
            let px = q.depth as i32 * QUOTE_STEP;
            quote_px.insert(q.line.0, (px, q.marker.1));
            if on_line(q.line) {
                lines.insert(q.line.0, (px, hang_of(q.line.0, q.marker.1, px)));
            } else {
                lines.insert(q.line.0, (px, 0));
                hide.push(q.marker);
                ornaments.push(Ornament::Quote { line: q.line.0, depth: q.depth });
            }
        }
        // A line directly under an item, while the cursor is on it and it
        // has no text, holds the item's continuation margin.
        let held = |start: usize| -> Option<i32> {
            let above = blocks.items.iter().filter(|i| start > 0 && (i.line.0..=i.end).contains(&(start - 1))).max_by_key(|i| i.depth)?;
            Some(quote_px.get(&above.line.0).map_or(0, |q| q.0) + (above.depth as i32 + 1) * LIST_STEP)
        };
        for item in &blocks.items {
            let left = (item.depth as i32 + 1) * LIST_STEP;
            let shown = on_line(item.line);
            // The quote marks before the item, if it is in a quote.
            let after_quote = quote_px.get(&item.line.0).map_or(item.line.0, |q| q.1);
            let quote = quote_px.get(&item.line.0).map_or(0, |q| q.0);
            // A marker alone on the cursor's line may still become other
            // text, as "*" becomes "**" and "-" becomes "---", so it is
            // plain text, held under an item where the line started.
            if shown && slice(item.marker.1, item.line.1).trim().is_empty() {
                if let Some(margin) = held(item.line.0) {
                    lines.insert(item.line.0, (margin, hang_of(item.line.0, after_quote, margin)));
                }
                continue;
            }
            let hang = match (item.kind, shown) {
                (_, true) => hang_of(item.line.0, item.marker.1, quote + left),
                (ItemKind::Number { .. }, false) => {
                    hide.push((after_quote, item.marker.0));
                    self.width(&slice(item.marker.0, item.marker.1), false).round() as i32
                }
                (ItemKind::Bullet, false) => {
                    hide.push((after_quote, item.marker.1));
                    ornaments.push(Ornament::Bullet { at: item.marker.1, depth: item.depth });
                    0
                }
                (ItemKind::Task { checked, mark }, false) => {
                    hide.push((after_quote, item.marker.1));
                    ornaments.push(Ornament::Task { at: item.marker.1, mark, checked });
                    0
                }
            };
            lines.insert(item.line.0, (quote + left, if shown { hang } else { hang.min(left) }));
            // Its other lines line up with its text.
            let mut line = item.line.1 + 1;
            while line <= item.end {
                let end = chars[line..].iter().position(|c| *c == '\n').map_or(chars.len(), |i| line + i);
                let quote_end = quote_px.get(&line).map_or(line, |q| q.1);
                let lead = chars[quote_end..end].iter().take_while(|c| matches!(c, ' ' | '\t')).count();
                let margin = quote_px.get(&line).map_or(0, |q| q.0) + left;
                if on_line((line, end)) {
                    lines.insert(line, (margin, hang_of(line, quote_end, margin)));
                } else {
                    hide.push((quote_end, quote_end + lead));
                    lines.insert(line, (margin, 0));
                }
                line = end + 1;
            }
        }
        if cursor.ends_line() && cursor.starts_line()
            && let Some(margin) = held(at)
        {
            lines.entry(at).or_insert((margin, 0));
        }
        for c in &blocks.code {
            ornaments.push(Ornament::Code { start: c.lines.0, end: c.lines.1 });
            if !on_line(c.lines) {
                hide.extend(c.fences.iter().copied());
            }
        }
        if let Some(tag) = self.buffer.tag_table().lookup(RULE_LINE) {
            let above = self.line_height("-", 1.0) - self.line_height("-", 0.0);
            if tag.pixels_above_lines() != above {
                tag.set_pixels_above_lines(above);
            }
        }
        for r in &blocks.rules {
            if !on_line(*r) {
                hide.push(*r);
                self.tag(RULE_LINE, *r);
                ornaments.push(Ornament::Rule { line: r.0 });
            }
        }
        let hidden_now = hide.clone();
        let hidden_in = |(a, b): (usize, usize)| -> String {
            (a..b).filter(|i| !hidden_now.iter().any(|(s, e)| (*s..*e).contains(i))).filter_map(|i| chars.get(i)).collect()
        };
        let mut content_width = 0.0f32;
        let mut table_lines: Vec<(usize, usize)> = Vec::new();
        for t in &blocks.tables {
            table_lines.extend(t.rows.iter().map(|r| r.line));
            table_lines.push(t.delimiter);
            let rows: Vec<_> = t.rows.iter().filter(|r| !on_line(r.line)).collect();
            let columns = t.rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
            let mut widths = vec![0.0f32; columns];
            let measured: Vec<Vec<f32>> = rows
                .iter()
                .map(|r| r.cells.iter().map(|c| self.width(&hidden_in(c.span), true)).collect())
                .collect();
            for row in &measured {
                for (j, w) in row.iter().enumerate() {
                    widths[j] = widths[j].max(*w);
                }
            }
            // Padding per pipe: (before its center, all).
            let mut pads: BTreeMap<usize, (f32, f32)> = BTreeMap::new();
            for (row, sizes) in rows.iter().zip(&measured) {
                for (j, (cell, w)) in row.cells.iter().zip(sizes).enumerate() {
                    let align = t.aligns.get(j).copied().unwrap_or(Align::None);
                    let (lead, trail) = split(widths[j] - w, align);
                    if let Some(p) = cell.before {
                        pads.entry(p).or_default().1 += lead;
                    }
                    if let Some(p) = cell.after {
                        let pad = pads.entry(p).or_default();
                        pad.0 += trail;
                        pad.1 += trail;
                    }
                    for p in [cell.before, cell.after].into_iter().flatten() {
                        self.tag(PIPE, (p, p + 1));
                    }
                }
                let raw = self.width(&hidden_in(row.line), true);
                let added: f32 = row.cells.iter().flat_map(|c| [c.before, c.after]).flatten().collect::<HashSet<_>>().iter().map(|p| pads.get(p).map_or(0.0, |x| x.1)).sum();
                let left = lines.get(&row.line.0).map_or(0, |l| l.0);
                content_width = content_width.max(raw + added + left as f32);
            }
            for (p, (_, all)) in &pads {
                if *all > 0.0 {
                    let name = self.pad_tag(*all);
                    self.tag(&name, (*p, p + 1));
                }
            }
            let header = (!on_line(t.delimiter)).then_some(t.delimiter.0);
            if header.is_some() {
                hide.push(t.delimiter);
            }
            // The column lines come from the row with the most pipes.
            let guide = rows.iter().max_by_key(|r| r.cells.iter().flat_map(|c| [c.before, c.after]).flatten().count());
            if let Some(guide) = guide {
                let mut pipes: Vec<usize> = guide.cells.iter().flat_map(|c| [c.before, c.after]).flatten().collect();
                pipes.dedup();
                let pipes = pipes.into_iter().map(|p| pads.get(&p).map_or((p, 0.0, 0.0), |x| (p, x.0, x.1))).collect();
                ornaments.push(Ornament::Table { pipes, rows: rows.iter().map(|r| r.line.0).collect(), header });
            }
        }
        for range in &hide {
            self.tag(HIDDEN, *range);
        }
        let margins = self.view.base_left_margin() + self.view.right_margin();
        self.view.set_content_width(if content_width > 0.0 { content_width.ceil() as i32 + margins + 2 } else { 0 });
        self.view.set_ornaments(ornaments);
        drop(text);
        drop(layout);
        self.overflow_margins(&lines, &table_lines);
    }

    /// Applies the paragraph margins in `lines`, and while a table makes
    /// the view wider than the window, a right margin on every line outside
    /// tables, so text wraps at the window's edge.
    ///
    /// Every line gets a tag, its line break included, so an empty line can
    /// be indented; an empty last line, which has no character to tag, is
    /// moved with [`ComposeView::set_empty_line_margin`].
    fn overflow_margins(&self, lines: &BTreeMap<usize, (i32, i32)>, tables: &[(usize, usize)]) {
        let overflow = self.view.overflow();
        let (base_left, base_right) = (self.view.base_left_margin(), self.view.right_margin());
        let mut last_left = 0;
        for n in 0..self.buffer.line_count() {
            let Some(line) = self.buffer.iter_at_line(n) else { continue };
            let next = self.buffer.iter_at_line(n + 1).unwrap_or_else(|| self.buffer.end_iter());
            let (start, end) = (line.offset() as usize, next.offset() as usize);
            let in_table = tables.iter().any(|(a, b)| (*a..=*b).contains(&start));
            let (left, hang) = lines.get(&start).copied().unwrap_or((0, 0));
            let right = (overflow > 0 && !in_table).then_some(base_right + overflow);
            if line == next {
                last_left = left;
            } else {
                // Pango's negative indent indents the lines after the first,
                // so the margin moves left and the indent restores it.
                let name = self.paragraph_tag(base_left + left - hang, -hang, right);
                self.tag(&name, (start, end));
            }
        }
        self.view.set_empty_line_margin(last_left);
    }

    /// Notes the list item holding the cursor at `at`; leaving one
    /// renumbers its list.
    fn note_item(self: &Rc<Self>, at: usize) {
        let now = self
            .layout
            .borrow()
            .blocks
            .items
            .iter()
            .filter(|i| (i.line.0..=i.end).contains(&at))
            .max_by_key(|i| i.depth)
            .map(|i| i.line.0);
        let before = self.item.replace(now);
        if let Some(left) = before
            && before != now
        {
            let weak = Rc::downgrade(self);
            // Deferred: the buffer is still reporting the cursor's move.
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade() {
                    this.renumber(left);
                }
            });
        }
    }

    /// Renumbers the list holding the item whose first line starts at
    /// `line`, and turns the tabs before its markers into spaces, as one
    /// undoable step.
    fn renumber(&self, line: usize) {
        if !self.markdown.get() {
            return;
        }
        let (start, end) = self.buffer.bounds();
        let text = self.buffer.slice(&start, &end, true).to_string();
        let layout = compose::markdown_layout(&text);
        let Some(list) = layout.blocks.items.iter().filter(|i| (i.line.0..=i.end).contains(&line)).max_by_key(|i| i.depth).map(|i| i.list)
        else {
            return;
        };
        // A marker alone on the cursor's line may not be meant as an item
        // yet, so the list waits until it has text or the cursor leaves.
        let at = self.buffer.iter_at_mark(&self.buffer.get_insert()).offset() as usize;
        let chars: Vec<char> = text.chars().collect();
        let unsure = layout.blocks.items.iter().filter(|i| i.list == list).any(|i| {
            (i.line.0..=i.line.1).contains(&at) && chars.get(i.marker.1..i.line.1).is_some_and(|rest| rest.iter().all(|c| c.is_whitespace()))
        });
        if unsure {
            return;
        }
        let mut fixes = compose::renumbering(&text, &layout.blocks, list);
        fixes.extend(compose::detabbing(&text, &layout.blocks, list));
        fixes.sort();
        if fixes.is_empty() {
            return;
        }
        self.buffer.begin_user_action();
        for (a, b, digits) in fixes.iter().rev() {
            let (mut s, mut e) = self.range(*a, *b);
            self.buffer.delete(&mut s, &mut e);
            self.buffer.insert(&mut s, digits);
        }
        self.buffer.end_user_action();
    }

    /// Ticks or unticks the task whose box holds `mark`.
    fn toggle(&self, mark: usize) {
        let (mut s, mut e) = self.range(mark, mark + 1);
        let next = if s.char() == ' ' { "x" } else { " " };
        self.buffer.begin_user_action();
        self.buffer.delete(&mut s, &mut e);
        self.buffer.insert(&mut s, next);
        self.buffer.end_user_action();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_arithmetic() {
        assert_eq!(merged(vec![(5, 7), (0, 2), (2, 3), (6, 9), (4, 4)]), vec![(0, 3), (5, 9)]);
        assert_eq!(subtract(&[(0, 10), (12, 14)], &[(2, 3), (5, 13)]), vec![(0, 2), (3, 5), (13, 14)]);
        assert_eq!(subtract(&[(0, 4)], &[]), vec![(0, 4)]);
        assert_eq!(subtract(&[(2, 4)], &[(0, 9)]), vec![]);
    }

    /// Needs a display; run with `cargo test -p salutations hides_and_reveals
    /// -- --ignored`, under Broadway (`gtk4-broadwayd :5 &` and
    /// `GDK_BACKEND=broadway BROADWAY_DISPLAY=:5`) where there is none.
    /// One test per process: gtk-rs panics when a second test thread
    /// initializes GTK.
    #[test]
    #[ignore]
    fn hides_and_reveals() {
        gtk::init().expect("a display");
        let buffer = sourceview5::Buffer::new(None);
        let view = ComposeView::with_buffer(&buffer);
        let marks = MarkdownMarks::new(&view);
        let text = "# Head\n\n**bold** and `code`";
        buffer.set_text(text);
        buffer.place_cursor(&buffer.end_iter());
        marks.text_changed(text, true);
        let has = |offset: i32, name: &str| buffer.iter_at_offset(offset).has_tag(&buffer.tag_table().lookup(name).unwrap());
        // The cursor ends the code span, so its backticks show.
        assert!(has(0, "md-h1") && has(0, HIDDEN));
        assert!(has(8, HIDDEN) && has(10, "md-strong") && !has(10, HIDDEN));
        assert!(!has(21, HIDDEN) && !has(26, HIDDEN) && has(22, "md-code"));
        buffer.place_cursor(&buffer.iter_at_offset(3));
        marks.cursor_moved();
        assert!(!has(0, HIDDEN) && has(8, HIDDEN) && has(21, HIDDEN) && has(26, HIDDEN));
        // Touching the end of a span counts as within it.
        buffer.place_cursor(&buffer.iter_at_offset(16));
        marks.cursor_moved();
        assert!(!has(8, HIDDEN) && !has(14, HIDDEN) && has(0, HIDDEN));
        // Shrunk marks stay visible text to GTK, so the visible index of a
        // line's end is its byte length (GNOME/gtk#8346 aborts otherwise).
        for line in 0..buffer.line_count() {
            let mut at = buffer.iter_at_line(line).expect("line");
            let mut end = at;
            if !end.ends_line() {
                end.forward_to_line_end();
            }
            let bytes = at.slice(&end).len() as i32;
            at.set_visible_line_index(bytes);
            assert_eq!(at.line(), line);
        }
        // Plain text and Rich text carry none of the tags.
        marks.text_changed(text, false);
        assert!(!has(0, "md-h1") && !has(0, HIDDEN));
    }

    fn settle() {
        let ctx = glib::MainContext::default();
        while ctx.iteration(false) {}
    }

    fn setup(text: &str) -> (sourceview5::Buffer, Rc<MarkdownMarks>) {
        gtk::init().expect("a display");
        let buffer = sourceview5::Buffer::new(None);
        let view = ComposeView::with_buffer(&buffer);
        let marks = MarkdownMarks::new(&view);
        buffer.set_text(text);
        let weak = Rc::downgrade(&marks);
        buffer.connect_changed(move |b| {
            if let Some(m) = weak.upgrade() {
                let (s, e) = b.bounds();
                m.text_changed(&b.slice(&s, &e, true), true);
            }
        });
        let (s, e) = buffer.bounds();
        marks.text_changed(&buffer.slice(&s, &e, true), true);
        (buffer, marks)
    }

    fn text(buffer: &sourceview5::Buffer) -> String {
        let (s, e) = buffer.bounds();
        buffer.text(&s, &e, true).to_string()
    }

    /// Needs a display, as `hides_and_reveals` does.
    #[test]
    #[ignore]
    fn lists_renumber_and_tasks_toggle() {
        use sourceview5::prelude::*;
        let (buffer, marks) = setup("1. a\n1. b\n1. c\n\nend");
        // Renumbered once the cursor leaves an item, not while it is in one.
        buffer.place_cursor(&buffer.iter_at_offset(2));
        marks.cursor_moved();
        settle();
        assert_eq!(text(&buffer), "1. a\n1. b\n1. c\n\nend");
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        settle();
        assert_eq!(text(&buffer), "1. a\n2. b\n3. c\n\nend");
        // One undo step puts the typed numbers back.
        buffer.undo();
        assert_eq!(text(&buffer), "1. a\n1. b\n1. c\n\nend");

        // Tabs before a list's markers become spaces with the numbers.
        let (buffer, marks) = setup("- a\n\t- b\n\nend");
        buffer.place_cursor(&buffer.iter_at_offset(7));
        marks.cursor_moved();
        settle();
        assert_eq!(text(&buffer), "- a\n\t- b\n\nend");
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        settle();
        assert_eq!(text(&buffer), "- a\n    - b\n\nend");

        // "1." typed on a new line in the list waits; once it has text and
        // the cursor leaves, the list is renumbered.
        let (buffer, marks) = setup("1. a\n2. b\n1.");
        buffer.place_cursor(&buffer.iter_at_offset(8));
        marks.cursor_moved();
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        settle();
        assert_eq!(text(&buffer), "1. a\n2. b\n1.");
        buffer.insert(&mut buffer.end_iter(), " c");
        marks.cursor_moved();
        settle();
        assert_eq!(text(&buffer), "1. a\n2. b\n1. c");
        buffer.place_cursor(&buffer.start_iter());
        marks.cursor_moved();
        settle();
        assert_eq!(text(&buffer), "1. a\n2. b\n3. c");

        let (buffer, marks) = setup("- [ ] call\n\nend");
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        marks.toggle(3);
        assert_eq!(text(&buffer), "- [x] call\n\nend");
        marks.toggle(3);
        assert_eq!(text(&buffer), "- [ ] call\n\nend");
    }

    #[test]
    #[ignore]
    fn cursor_line_shows_its_marks() {
        let (buffer, marks) = setup("- item\n> quote\n\n---\n\nend");
        let hidden = |offset: i32| buffer.iter_at_offset(offset).has_tag(&buffer.tag_table().lookup(HIDDEN).unwrap());
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        assert!(hidden(0) && hidden(7) && hidden(16), "marker, quote mark, and rule hidden");
        let drawn = || marks.view.imp_ornaments();
        assert!(drawn().iter().any(|o| matches!(o, Ornament::Bullet { .. })));
        buffer.place_cursor(&buffer.iter_at_offset(3));
        marks.cursor_moved();
        assert!(!hidden(0) && hidden(7));
        assert!(!drawn().iter().any(|o| matches!(o, Ornament::Bullet { .. })));
        buffer.place_cursor(&buffer.iter_at_offset(17));
        marks.cursor_moved();
        assert!(!hidden(16) && !drawn().iter().any(|o| matches!(o, Ornament::Rule { .. })));
    }

    #[test]
    #[ignore]
    fn new_line_in_open_code_block_is_code() {
        let (buffer, marks) = setup("```\nfoo");
        buffer.place_cursor(&buffer.end_iter());
        buffer.insert_at_cursor("\n");
        marks.cursor_moved();
        let drawn = marks.view.imp_ornaments();
        assert!(drawn.contains(&Ornament::Code { start: 0, end: 8 }), "{drawn:?}");
    }

    #[test]
    #[ignore]
    fn vertical_marks_hide_away_from_the_cursor() {
        let (buffer, marks) = setup("Title\n===\n\n```\ncode\n```\n\n---\n***\n___\n\nend");
        let hidden = |offset: i32| buffer.iter_at_offset(offset).has_tag(&buffer.tag_table().lookup(HIDDEN).unwrap());
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        assert!(hidden(6) && hidden(11) && hidden(20), "underline and fences hidden");
        // Shown with the cursor on the heading, and in the block.
        buffer.place_cursor(&buffer.iter_at_offset(2));
        marks.cursor_moved();
        assert!(!hidden(6) && hidden(11));
        buffer.place_cursor(&buffer.iter_at_offset(17));
        marks.cursor_moved();
        assert!(!hidden(11) && !hidden(20) && hidden(6));
        // Hidden rules keep their lines' height.
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        settle();
        let ys: Vec<i32> = [25, 29, 33, 37].iter().map(|o| marks.view.line_yrange(&buffer.iter_at_offset(*o)).0).collect();
        let shown = marks.view.line_yrange(&buffer.iter_at_offset(37)).1;
        assert!(ys.windows(2).all(|w| (w[1] - w[0] - shown).abs() <= 1), "{ys:?} {shown}");
    }

    #[test]
    #[ignore]
    fn reference_links_light_up_together() {
        let (buffer, marks) = setup("See [docs][1] and [1][].\n\n[1]: https://a.example\n[1]: https://b.example\n\nend");
        let has = |offset: i32, name: &str| buffer.iter_at_offset(offset).has_tag(&buffer.tag_table().lookup(name).unwrap());
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        assert!(has(26, DEFINITION) && has(49, DEFINITION) && !has(26, REFERENCE));
        assert!(has(4, HIDDEN) && has(18, HIDDEN));
        // In one link: both links and the definition they use light up,
        // and the links show their marks.
        buffer.place_cursor(&buffer.iter_at_offset(6));
        marks.cursor_moved();
        assert!(!has(26, DEFINITION) && has(26, REFERENCE) && has(6, REFERENCE) && has(19, REFERENCE));
        assert!(!has(4, HIDDEN) && !has(18, HIDDEN) && has(49, DEFINITION) && !has(49, REFERENCE));
        // In the definition: the same.
        buffer.place_cursor(&buffer.iter_at_offset(30));
        marks.cursor_moved();
        assert!(has(26, REFERENCE) && has(6, REFERENCE) && !has(4, HIDDEN));
        // In the ignored second definition: undimmed, nothing lit.
        buffer.place_cursor(&buffer.iter_at_offset(55));
        marks.cursor_moved();
        assert!(!has(49, DEFINITION) && !has(49, REFERENCE) && has(26, DEFINITION) && has(4, HIDDEN));
    }

    #[test]
    #[ignore]
    fn quote_lines_show_raw_on_the_cursor() {
        let (buffer, marks) = setup("> > quote\n> > more\n\nend");
        let window = gtk::Window::new();
        window.set_child(Some(&marks.view));
        window.present();
        let hidden = |offset: i32| buffer.iter_at_offset(offset).has_tag(&buffer.tag_table().lookup(HIDDEN).unwrap());
        let quotes = || marks.view.imp_ornaments().into_iter().filter_map(|o| if let Ornament::Quote { line, .. } = o { Some(line) } else { None }).collect::<Vec<_>>();
        let text_x = || {
            settle();
            marks.view.iter_location(&buffer.iter_at_offset(4)).x()
        };
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        assert!(hidden(0) && quotes() == vec![0, 10]);
        let away = text_x();
        // On the line: its marks show, no bars or veil, and the text holds.
        buffer.place_cursor(&buffer.iter_at_offset(6));
        marks.cursor_moved();
        assert!(!hidden(0) && hidden(10) && quotes() == vec![10]);
        assert_eq!(text_x(), away);
        window.close();
        // An item in a quote: its marker and the quote's both hang.
        let (buffer, marks) = setup("> - item\n\nend");
        let window = gtk::Window::new();
        window.set_child(Some(&marks.view));
        window.present();
        let text_x = || {
            settle();
            marks.view.iter_location(&buffer.iter_at_offset(4)).x()
        };
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        let away = text_x();
        buffer.place_cursor(&buffer.iter_at_offset(6));
        marks.cursor_moved();
        assert_eq!(text_x(), away);
        window.close();
    }

    #[test]
    #[ignore]
    fn unfinished_lines_stay_plain() {
        let (buffer, marks) = setup("Title\n-");
        let has = |offset: i32, name: &str| buffer.iter_at_offset(offset).has_tag(&buffer.tag_table().lookup(name).unwrap());
        // "-" being typed under text: neither a heading nor a list yet.
        buffer.place_cursor(&buffer.end_iter());
        marks.cursor_moved();
        assert!(!has(0, "md-h2"));
        // Once the cursor leaves the underline, it is a heading.
        buffer.place_cursor(&buffer.iter_at_offset(2));
        marks.cursor_moved();
        assert!(has(0, "md-h2"));
        // A longer underline keeps the heading with the cursor on it.
        for (text, heading) in [("Title\n---", "md-h2"), ("Title\n==", "md-h1"), ("Title\n- ", "")] {
            let (buffer, marks) = setup(text);
            buffer.place_cursor(&buffer.end_iter());
            marks.cursor_moved();
            let styled = ["md-h1", "md-h2"].iter().find(|h| buffer.iter_at_offset(0).has_tag(&buffer.tag_table().lookup(h).unwrap()));
            assert_eq!(styled.copied().unwrap_or(""), heading, "{text:?}");
        }

        // A lone marker on the cursor's line is not formatted as a list.
        for lone in ["*", "- ", "1.", "- [ ]"] {
            let (buffer, marks) = setup(&format!("{lone}\n\nend"));
            buffer.place_cursor(&buffer.iter_at_offset(lone.chars().count() as i32));
            marks.cursor_moved();
            let hidden = buffer.iter_at_offset(0).has_tag(&buffer.tag_table().lookup(HIDDEN).unwrap());
            let drawn = marks.view.imp_ornaments();
            assert!(!hidden && drawn.is_empty(), "{lone:?}: {drawn:?}");
            assert!(!indented(&buffer, &marks), "{lone:?} indented");
        }
        // With its first character of text, it is.
        let (buffer, marks) = setup("- a\n\nend");
        buffer.place_cursor(&buffer.iter_at_offset(3));
        marks.cursor_moved();
        assert!(indented(&buffer, &marks));
    }

    /// Whether the first line's margin is beyond the view's.
    fn indented(buffer: &sourceview5::Buffer, marks: &MarkdownMarks) -> bool {
        let base = marks.view.base_left_margin();
        buffer.iter_at_offset(0).tags().iter().any(|t| t.name().is_some_and(|n| n.starts_with("md-par-")) && t.left_margin() > base)
    }

    #[test]
    #[ignore]
    fn our_tags_stay_on_top() {
        let (buffer, marks) = setup("# Head\n\n[a](b)\n\nend");
        let table = buffer.tag_table();
        // GtkSourceView adds tags as it highlights; one added later sits
        // above everything until Salutations' are raised again.
        table.add(&gtk::TextTag::builder().name("late").foreground("red").build());
        marks.cursor_moved();
        let names = ours();
        let top = table.size() - names.len() as i32;
        for (i, name) in names.iter().enumerate() {
            assert_eq!(table.lookup(name).unwrap().priority(), top + i as i32, "{name}");
        }
        assert!(buffer.iter_at_offset(9).has_tag(&table.lookup(RELATIVE_LINK).unwrap()));

        // "#word" is no heading: plain text, whatever GtkSourceView makes of it.
        let (buffer, _marks) = setup("#should this be teal?\n\n# Heading");
        let has = |offset: i32, name: &str| buffer.iter_at_offset(offset).has_tag(&buffer.tag_table().lookup(name).unwrap());
        assert!(has(0, BASE) && !has(0, "md-h1") && has(25, "md-h1"));
    }

    /// Types `typed` after `start` a character at a time, checking that the
    /// new line's first character stays at the item text's column until
    /// the item has text of its own.
    fn steady_typing(start: &str, typed: &str) -> Vec<i32> {
        gtk::init().expect("a display");
        let buffer = sourceview5::Buffer::new(None);
        let view = ComposeView::with_buffer(&buffer);
        view.set_left_margin(12);
        let marks = MarkdownMarks::new(&view);
        let window = gtk::Window::new();
        window.set_child(Some(&view));
        window.present();
        buffer.set_text(start);
        let update = || {
            let (s, e) = buffer.bounds();
            marks.text_changed(&buffer.slice(&s, &e, true), true);
            settle();
        };
        buffer.place_cursor(&buffer.end_iter());
        update();
        let line = buffer.line_count() - 1;
        let mut xs = Vec::new();
        let x = |b: &sourceview5::Buffer| view.iter_location(&b.iter_at_line(line).unwrap()).x();
        xs.push(x(&buffer));
        for c in typed.chars() {
            buffer.insert_at_cursor(&c.to_string());
            update();
            xs.push(x(&buffer));
        }
        window.close();
        xs
    }

    #[test]
    #[ignore]
    fn new_item_lines_hold_still() {
        // The text of "1. a" starts at this column; the new line starts
        // there, empty and through "2", "2." and "2. ", and its marker moves
        // into the margin only with "x".
        gtk::init().expect("a display");
        let xs = steady_typing("1. a\n", "2. x");
        let column = xs[0];
        assert!(column > 12, "{xs:?}");
        assert!(xs[..4].iter().all(|x| *x == column), "{xs:?}");
        assert!(xs[4] < column, "{xs:?}");
        // The same for a bullet: steady through "-" and "- ".
        let xs = steady_typing("- a\n", "- x");
        assert!(xs[..3].iter().all(|x| *x == xs[0]) && xs[0] > 12, "{xs:?}");
        // A bullet under a numbered item: steady through "*", "* " and
        // "*x"; with "* x" its marker moves into the margin.
        let xs = steady_typing("1. a\n", "* x");
        assert!(xs[..3].iter().all(|x| *x == column) && xs[3] < column, "{xs:?}");
        let xs = steady_typing("1. a\n", "*x");
        assert!(xs.iter().all(|x| *x == column), "{xs:?}");
        // A nested item indented with a tab.
        steady_typing("", "* b\n\t* b");
        // Not under an item: the far left.
        let xs = steady_typing("text\n", "2. x");
        assert!(xs.iter().all(|x| *x == 12), "{xs:?}");
    }

    /// Aborts with SIGABRT while GTK has GNOME/gtk#8346. Once it passes,
    /// the hiding tag can use `invisible` instead of shrinking.
    #[test]
    #[ignore]
    fn invisible_text_canary() {
        gtk::init().expect("a display");
        let buffer = gtk::TextBuffer::new(None);
        let tag = gtk::TextTag::builder().invisible(true).build();
        buffer.tag_table().add(&tag);
        buffer.set_text("abcdef\nghijkl\n");
        buffer.apply_tag(&tag, &buffer.iter_at_offset(2), &buffer.iter_at_offset(4));
        let mut at = buffer.iter_at_line(0).expect("line 0");
        at.set_visible_line_index(6);
        assert!(at.line() <= 1);
    }
}
