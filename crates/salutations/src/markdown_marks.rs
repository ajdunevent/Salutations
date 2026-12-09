//! Markdown in the composer shown formatted: emphasis, strikethrough, code,
//! and heading sizes as text tags, and the marks that make them hidden
//! except around the cursor or with "Show all markdown formatting marks".
//!
//! Hidden marks are shrunk to no size and made transparent. The `invisible`
//! property makes GTK abort with "Byte index N is off the end of the line"
//! (GNOME/gtk#8346, unfixed in GTK 4.24.2); `invisible_text_canary` below
//! shows when a GTK release has the fix.
//! The tags sit on top of GtkSourceView's Markdown highlighting, which
//! keeps its colors and the spell checker's no-check regions.

use std::cell::RefCell;

use gtk::prelude::*;
use salutations_core::compose::{self, MarkdownLayout, StyleKind};

const HIDDEN: &str = "md-hidden";
/// Heading sizes, H1 first.
const HEADING_SCALES: [f64; 6] = [1.6, 1.4, 1.25, 1.15, 1.05, 1.0];

pub struct MarkdownMarks {
    buffer: gtk::TextBuffer,
    layout: RefCell<MarkdownLayout>,
}

fn style_tag(kind: StyleKind) -> String {
    match kind {
        StyleKind::Strong => "md-strong".into(),
        StyleKind::Emphasis => "md-emphasis".into(),
        StyleKind::Strike => "md-strike".into(),
        StyleKind::Code => "md-code".into(),
        StyleKind::Heading(n) => format!("md-h{n}"),
    }
}

impl MarkdownMarks {
    pub fn new(buffer: &impl IsA<gtk::TextBuffer>) -> Self {
        let buffer = buffer.upcast_ref::<gtk::TextBuffer>().clone();
        let table = buffer.tag_table();
        let add = |tag: gtk::TextTag| {
            table.add(&tag);
        };
        add(gtk::TextTag::builder().name(HIDDEN).scale(0.0).foreground_rgba(&gtk::gdk::RGBA::TRANSPARENT).build());
        add(gtk::TextTag::builder().name("md-strong").weight(700).build());
        add(gtk::TextTag::builder().name("md-emphasis").style(gtk::pango::Style::Italic).build());
        add(gtk::TextTag::builder().name("md-strike").strikethrough(true).build());
        add(gtk::TextTag::builder().name("md-code").family("monospace").build());
        for (i, scale) in HEADING_SCALES.iter().enumerate() {
            add(gtk::TextTag::builder().name(format!("md-h{}", i + 1)).scale(*scale).weight(700).build());
        }
        MarkdownMarks { buffer, layout: RefCell::default() }
    }

    /// Puts the hiding tag above every other, heading sizes and
    /// GtkSourceView's colors included; GtkSourceView adds its tags as it
    /// highlights, above those added before.
    fn raise_hidden(&self) {
        let table = self.buffer.tag_table();
        if let Some(tag) = table.lookup(HIDDEN) {
            tag.set_priority(table.size() - 1);
        }
    }

    fn range(&self, start: usize, end: usize) -> (gtk::TextIter, gtk::TextIter) {
        (self.buffer.iter_at_offset(start as i32), self.buffer.iter_at_offset(end as i32))
    }

    fn clear(&self, names: impl IntoIterator<Item = String>) {
        let (start, end) = self.buffer.bounds();
        for name in names {
            self.buffer.remove_tag_by_name(&name, &start, &end);
        }
    }

    fn all_tags() -> impl Iterator<Item = String> {
        [HIDDEN, "md-strong", "md-emphasis", "md-strike", "md-code"]
            .into_iter()
            .map(String::from)
            .chain((1..=HEADING_SCALES.len()).map(|n| format!("md-h{n}")))
    }

    /// After an edit or a change of format. `text` is the buffer's whole
    /// text, with a character for each image, so offsets match.
    pub fn text_changed(&self, text: &str, markdown: bool) {
        self.clear(Self::all_tags());
        if !markdown {
            *self.layout.borrow_mut() = MarkdownLayout::default();
            return;
        }
        let layout = compose::markdown_layout(text);
        for s in &layout.styles {
            let (a, b) = self.range(s.start, s.end);
            self.buffer.apply_tag_by_name(&style_tag(s.kind), &a, &b);
        }
        *self.layout.borrow_mut() = layout;
        self.cursor_moved();
    }

    /// Hides every construct's marks except those of constructs around the
    /// cursor.
    pub fn cursor_moved(&self) {
        self.clear([HIDDEN.to_string()]);
        if salutations_core::Settings::get().show_markdown_marks {
            return;
        }
        self.raise_hidden();
        let at = self.buffer.iter_at_mark(&self.buffer.get_insert()).offset() as usize;
        for m in &self.layout.borrow().marks {
            if (m.start..=m.end).contains(&at) {
                continue;
            }
            for (start, end) in &m.ranges {
                let (a, b) = self.range(*start, *end);
                self.buffer.apply_tag_by_name(HIDDEN, &a, &b);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a display; run with `cargo test -p salutations hides_and_reveals
    /// -- --ignored`, under Broadway (`gtk4-broadwayd :5 &` and
    /// `GDK_BACKEND=broadway BROADWAY_DISPLAY=:5`) where there is none.
    #[test]
    #[ignore]
    fn hides_and_reveals() {
        gtk::init().expect("a display");
        let buffer = gtk::TextBuffer::new(None);
        let marks = MarkdownMarks::new(&buffer);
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
