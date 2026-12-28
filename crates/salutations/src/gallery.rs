//! A window of its own showing a message's image attachments, one at a
//! time, with swiping, zoom, and animation.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use salutations_core::compose::Attachment;

use crate::glycin;
use crate::mail::camel;

const MAX_ZOOM: f64 = 16.0;
const ZOOM_STEP: f64 = 1.25;
/// The previous and next buttons hide after the pointer rests this long.
const BUTTONS_HIDE: Duration = Duration::from_secs(2);

/// The message the images came from.
#[derive(Clone, PartialEq)]
pub struct Source {
    account: String,
    folder: String,
    uid: String,
}

impl Source {
    /// Without a folder, for a message opened from a file.
    pub fn new(folder: Option<&camel::Folder>, uid: &str) -> Source {
        Source {
            account: folder.map(|f| f.account_uid().to_string()).unwrap_or_default(),
            folder: folder.and_then(|f| f.full_name()).map(|n| n.to_string()).unwrap_or_default(),
            uid: uid.to_string(),
        }
    }
}

pub fn is_image(a: &Attachment) -> bool {
    let mime = a.mime_type.to_ascii_lowercase();
    if mime.starts_with("image/") {
        return true;
    }
    if mime != "application/octet-stream" {
        return false;
    }
    let (guess, _) = gio::content_type_guess(Some(a.name.as_str()), None);
    gio::content_type_get_mime_type(&guess).is_some_and(|m| m.starts_with("image/"))
}

thread_local! {
    static GALLERY: RefCell<Option<Rc<Gallery>>> = const { RefCell::new(None) };
}

/// Shows `images` from the window holding `from`, at `index`, in the one
/// image window, replacing what it showed.
pub fn show(from: &impl IsA<gtk::Widget>, source: Source, images: Vec<Attachment>, index: usize) {
    let Some(origin) = from.root().and_downcast::<gtk::Window>() else { return };
    let gallery = GALLERY.with(|g| g.borrow().clone()).unwrap_or_else(|| {
        let g = Gallery::new(&origin);
        GALLERY.with(|cell| *cell.borrow_mut() = Some(g.clone()));
        g
    });
    gallery.set_origin(&origin);
    gallery.load(source, images, index);
    gallery.window.present();
    // GTK focuses the first button, the Save menu, whose focus ring the
    // arrow keys then showed; the keys need no focus.
    let w = gallery.window.downgrade();
    glib::idle_add_local_once(move || {
        if let Some(w) = w.upgrade() {
            gtk::prelude::GtkWindowExt::set_focus(&w, None::<&gtk::Widget>);
        }
    });
}

/// Closes the image window when its message was trashed, deleted, or
/// marked as junk.
pub fn message_gone(folder: &camel::Folder, uids: &[String]) {
    let Some(g) = GALLERY.with(|g| g.borrow().clone()) else { return };
    let gone = g.source.borrow().as_ref().is_some_and(|s| {
        let here = Source::new(Some(folder), "");
        !s.account.is_empty() && s.account == here.account && s.folder == here.folder && uids.contains(&s.uid)
    });
    if gone {
        g.window.close();
    }
}

struct Gallery {
    window: adw::ApplicationWindow,
    title: adw::WindowTitle,
    carousel: adw::Carousel,
    prev: gtk::Button,
    next: gtk::Button,
    save: gtk::MenuButton,
    pages: RefCell<Vec<Rc<Page>>>,
    source: RefCell<Option<Source>>,
    origin: RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
    hide_buttons: RefCell<Option<glib::SourceId>>,
    /// Lit while a swipe pulls past the first or last image: before the
    /// first, after the last.
    glows: [gtk::Box; 2],
    /// Where the swipe started, or the touchpad's travel so far.
    swipe: Cell<Option<(f64, bool)>>,
    fade: RefCell<Option<adw::TimedAnimation>>,
}

/// How far a pull lights the edge fully, in px.
const GLOW_PULL: f64 = 160.0;

impl Gallery {
    fn new(origin: &gtk::Window) -> Rc<Gallery> {
        let title = adw::WindowTitle::new("", "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        let open = gtk::Button::builder().icon_name("document-open-symbolic").tooltip_text("Open in app").build();
        open.set_action_name(Some("gallery.open"));
        let save = gtk::MenuButton::builder().icon_name("document-save-symbolic").tooltip_text("Save").build();
        header.pack_end(&open);
        header.pack_end(&save);

        let carousel = adw::Carousel::builder().allow_scroll_wheel(false).hexpand(true).vexpand(true).build();
        let arrow = |icon: &str, tip: &str, align: gtk::Align| {
            let b = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tip)
                .halign(align)
                .valign(gtk::Align::Center)
                .margin_start(12)
                .margin_end(12)
                .visible(false)
                .focus_on_click(false)
                .build();
            b.add_css_class("osd");
            b.add_css_class("circular");
            b
        };
        let prev = arrow("go-previous-symbolic", "Previous image", gtk::Align::Start);
        let next = arrow("go-next-symbolic", "Next image", gtk::Align::End);
        let overlay = gtk::Overlay::builder().child(&carousel).build();
        let glow = |side: &str, align: gtk::Align| {
            let g = gtk::Box::builder().halign(align).can_target(false).opacity(0.0).css_classes(["edge-glow", side]).build();
            overlay.add_overlay(&g);
            g
        };
        let glows = [glow("start", gtk::Align::Start), glow("end", gtk::Align::End)];
        overlay.add_overlay(&prev);
        overlay.add_overlay(&next);

        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&overlay));
        let window = adw::ApplicationWindow::builder()
            .default_width(960)
            .default_height(720)
            .content(&view)
            .build();
        window.add_css_class("gallery");
        dark_style();
        if let Some(app) = origin.application() {
            window.set_application(Some(&app));
        }

        let this = Rc::new(Gallery {
            window,
            title,
            carousel,
            prev,
            next,
            save,
            pages: RefCell::new(Vec::new()),
            source: RefCell::new(None),
            origin: RefCell::new(None),
            hide_buttons: RefCell::new(None),
            glows,
            swipe: Cell::new(None),
            fade: RefCell::new(None),
        });
        this.install(&overlay);
        this
    }

    fn install(self: &Rc<Self>, overlay: &gtk::Overlay) {
        let group = gio::SimpleActionGroup::new();
        for name in ["open", "save", "save-all", "previous", "next", "zoom-in", "zoom-out", "zoom-fit"] {
            let a = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            a.connect_activate(move |_, _| {
                if let Some(this) = weak.upgrade() {
                    this.activate(name);
                }
            });
            group.add_action(&a);
        }
        self.window.insert_action_group("gallery", Some(&group));
        self.prev.set_action_name(Some("gallery.previous"));
        self.next.set_action_name(Some("gallery.next"));

        let keys = gtk::ShortcutController::new();
        // Before the focused button, which takes the arrow keys to move focus.
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        for (trigger, action) in [
            ("Left", "gallery.previous"),
            ("Right", "gallery.next"),
            ("<Control>plus", "gallery.zoom-in"),
            ("<Control>equal", "gallery.zoom-in"),
            ("<Control>minus", "gallery.zoom-out"),
            ("<Control>0", "gallery.zoom-fit"),
            ("<Control>s", "gallery.save"),
        ] {
            keys.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string(trigger),
                Some(gtk::NamedAction::new(action)),
            ));
        }
        let weak = self.window.downgrade();
        keys.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::CallbackAction::new(move |_, _| {
                if let Some(w) = weak.upgrade() {
                    w.close();
                }
                glib::Propagation::Stop
            })),
        ));
        self.window.add_controller(keys);

        let weak = Rc::downgrade(self);
        self.carousel.connect_page_changed(move |_, index| {
            if let Some(this) = weak.upgrade() {
                this.page_changed(index as usize);
            }
        });

        // The carousel stops at its ends without a sign; the swipe is
        // followed from raw events, since the carousel claims it and GTK
        // then cancels other gestures.
        let raw = gtk::EventControllerLegacy::new();
        raw.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        raw.connect_event(move |_, event| {
            if let Some(this) = weak.upgrade() {
                this.follow_swipe(event);
            }
            glib::Propagation::Proceed
        });
        overlay.add_controller(raw);

        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        // Hiding the buttons reports motion at the same spot, which showed
        // them again.
        let last = Cell::new((f64::NAN, f64::NAN));
        motion.connect_motion(move |c, x, y| {
            if last.replace((x, y)) == (x, y) {
                return;
            }
            let pointer = c.current_event_device().is_some_and(|d| d.source() != gdk::InputSource::Touchscreen);
            if let (Some(this), true) = (weak.upgrade(), pointer) {
                this.show_buttons();
            }
        });
        let weak = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(this) = weak.upgrade() {
                this.hide_buttons();
            }
        });
        overlay.add_controller(motion);

        let weak = Rc::downgrade(self);
        self.window.connect_close_request(move |_| {
            if let Some(this) = weak.upgrade() {
                this.pages.borrow_mut().clear();
                if let Some((w, id)) = this.origin.borrow_mut().take()
                    && let Some(w) = w.upgrade()
                {
                    w.disconnect(id);
                }
            }
            GALLERY.with(|g| g.borrow_mut().take());
            glib::Propagation::Proceed
        });
    }

    /// Closes with the window it was opened from.
    fn set_origin(self: &Rc<Self>, origin: &gtk::Window) {
        if let Some((w, id)) = self.origin.borrow_mut().take()
            && let Some(w) = w.upgrade()
        {
            w.disconnect(id);
        }
        let weak = self.window.downgrade();
        let id = origin.connect_close_request(move |_| {
            if let Some(w) = weak.upgrade() {
                w.close();
            }
            glib::Propagation::Proceed
        });
        *self.origin.borrow_mut() = Some((origin.downgrade(), id));
    }

    fn load(self: &Rc<Self>, source: Source, images: Vec<Attachment>, index: usize) {
        for page in self.pages.borrow_mut().drain(..) {
            self.carousel.remove(&page.widget);
        }
        let menu = gio::Menu::new();
        menu.append(Some("Save image…"), Some("gallery.save"));
        if images.len() > 1 {
            menu.append(Some("Save all images…"), Some("gallery.save-all"));
        }
        self.save.set_menu_model(Some(&menu));
        let pages: Vec<Rc<Page>> = images.into_iter().map(Page::new).collect();
        for page in &pages {
            self.carousel.append(&page.widget);
        }
        *self.pages.borrow_mut() = pages;
        *self.source.borrow_mut() = Some(source);
        let index = index.min(self.pages.borrow().len().saturating_sub(1));
        if let Some(page) = self.pages.borrow().get(index) {
            self.carousel.scroll_to(&page.widget, false);
        }
        self.page_changed(index);
    }

    fn follow_swipe(self: &Rc<Self>, event: &gdk::Event) {
        use gdk::EventType as T;
        let zoomed = self.pages.borrow().get(self.current()).is_some_and(|p| p.zoom.get().is_some());
        let x = || event.position().map(|(x, _)| x).unwrap_or(0.0);
        match event.event_type() {
            T::TouchBegin => self.swipe.set(Some((x(), false))),
            T::ButtonPress if event.downcast_ref::<gdk::ButtonEvent>().is_some_and(|b| b.button() == gdk::BUTTON_PRIMARY) => {
                self.swipe.set(Some((x(), false)))
            }
            T::TouchUpdate | T::MotionNotify => {
                if let Some((start, false)) = self.swipe.get()
                    && !zoomed
                {
                    self.set_pull(x() - start);
                }
            }
            T::Scroll => {
                let Some(scroll) = event.downcast_ref::<gdk::ScrollEvent>() else { return };
                if scroll.unit() != gdk::ScrollUnit::Surface || zoomed {
                    return;
                }
                if scroll.is_stop() {
                    self.release_pull();
                    return;
                }
                let (dx, _) = scroll.deltas();
                let travel = match self.swipe.get() {
                    Some((t, true)) => t - dx,
                    _ => -dx,
                };
                self.swipe.set(Some((travel, true)));
                self.set_pull(travel);
            }
            T::TouchEnd | T::TouchCancel | T::ButtonRelease => self.release_pull(),
            _ => {}
        }
    }

    /// Lights the edge for a swipe `dx` px long (rightward positive), when
    /// it pulls past the first or last image.
    fn set_pull(&self, dx: f64) {
        if let Some(a) = self.fade.borrow_mut().take() {
            a.pause();
        }
        let (index, n) = (self.current(), self.pages.borrow().len());
        let start = if dx > 0.0 && index == 0 { dx } else { 0.0 };
        let end = if dx < 0.0 && index + 1 >= n { -dx } else { 0.0 };
        for (g, pull) in self.glows.iter().zip([start, end]) {
            show_glow(g, (pull / GLOW_PULL).min(1.0));
        }
    }

    fn release_pull(self: &Rc<Self>) {
        self.swipe.set(None);
        let lit: Vec<(gtk::Box, f64)> = self.glows.iter().map(|g| (g.clone(), g.opacity())).filter(|(_, o)| *o > 0.0).collect();
        if lit.is_empty() {
            return;
        }
        let target = adw::CallbackAnimationTarget::new(move |p| {
            for (g, from) in &lit {
                show_glow(g, from * (1.0 - p));
            }
        });
        let a = adw::TimedAnimation::builder().widget(&self.window).value_from(0.0).value_to(1.0).duration(320).target(&target).build();
        a.set_easing(adw::Easing::EaseOutCubic);
        a.play();
        *self.fade.borrow_mut() = Some(a);
    }

    fn current(&self) -> usize {
        self.carousel.position().round().max(0.0) as usize
    }

    fn page_changed(&self, index: usize) {
        let pages = self.pages.borrow();
        let n = pages.len();
        for (i, page) in pages.iter().enumerate() {
            if i.abs_diff(index) <= 1 {
                page.load();
            } else {
                page.unload();
            }
            if i != index {
                page.set_zoom(None, None);
            }
            page.set_active(i == index);
        }
        let Some(page) = pages.get(index) else { return };
        self.title.set_title(&page.data.name);
        self.title.set_subtitle(&if n > 1 { format!("{} of {}", index + 1, n) } else { String::new() });
        self.window.set_title(Some(&page.data.name));
        self.prev.set_sensitive(index > 0);
        self.next.set_sensitive(index + 1 < n);
    }

    fn show_buttons(self: &Rc<Self>) {
        if self.pages.borrow().len() > 1 {
            self.prev.set_visible(true);
            self.next.set_visible(true);
        }
        if let Some(id) = self.hide_buttons.borrow_mut().take() {
            id.remove();
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(BUTTONS_HIDE, move || {
            if let Some(this) = weak.upgrade() {
                this.hide_buttons.borrow_mut().take();
                this.hide_buttons();
            }
        });
        *self.hide_buttons.borrow_mut() = Some(id);
    }

    fn hide_buttons(&self) {
        // Kept while the pointer is on one of them.
        if self.prev.is_visible() && (self.prev.contains_pointer() || self.next.contains_pointer()) {
            return;
        }
        self.prev.set_visible(false);
        self.next.set_visible(false);
    }

    fn activate(self: &Rc<Self>, name: &str) {
        let index = self.current();
        let pages = self.pages.borrow().clone();
        let Some(page) = pages.get(index) else { return };
        match name {
            "open" => crate::viewer::open_in_app(&self.window, page.data.clone()),
            "save" => crate::viewer::save_one(&self.window, page.data.clone(), "Save image"),
            "save-all" => crate::viewer::save_many(&self.window, pages.iter().map(|p| p.data.clone()).collect(), "Save images to"),
            "previous" | "next" => {
                let to = if name == "previous" { index.checked_sub(1) } else { Some(index + 1) };
                if let Some(p) = to.and_then(|i| pages.get(i)) {
                    self.carousel.scroll_to(&p.widget, true);
                }
            }
            "zoom-in" => page.step_zoom(ZOOM_STEP),
            "zoom-out" => page.step_zoom(1.0 / ZOOM_STEP),
            "zoom-fit" => page.set_zoom(None, None),
            _ => {}
        }
    }
}

trait PointerInside {
    fn contains_pointer(&self) -> bool;
}

impl PointerInside for gtk::Button {
    fn contains_pointer(&self) -> bool {
        self.state_flags().contains(gtk::StateFlags::PRELIGHT)
    }
}

/// One image: decoded while it or a neighbour is shown, animated while
/// shown.
struct Page {
    data: Attachment,
    widget: gtk::Stack,
    scrolled: gtk::ScrolledWindow,
    picture: gtk::Picture,
    /// Out while a frame is being read.
    image: RefCell<Option<glycin::Image>>,
    size: Cell<(f64, f64)>,
    loaded: Cell<bool>,
    active: Cell<bool>,
    animating: Cell<bool>,
    /// Bumped when the image is dropped, so late results are ignored.
    generation: Cell<u32>,
    /// Scale of image pixels; None fits the image to the window.
    zoom: Cell<Option<f64>>,
    pointer: Cell<(f64, f64)>,
    anchor: Cell<Option<(f64, f64, f64, f64)>>,
    pinch: Cell<(f64, f64, f64)>,
    pan: Cell<(f64, f64)>,
}

impl Page {
    fn new(data: Attachment) -> Rc<Page> {
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::ScaleDown)
            .can_shrink(true)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .build();
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .kinetic_scrolling(false)
            .child(&picture)
            .hexpand(true)
            .vexpand(true)
            .build();
        let spinner = adw::Spinner::builder().width_request(32).height_request(32).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
        let open = gtk::Button::builder().label("Open in app").halign(gtk::Align::Center).build();
        open.add_css_class("pill");
        open.set_action_name(Some("gallery.open"));
        let failed = adw::StatusPage::builder().icon_name("image-missing-symbolic").title("Can't show this image").child(&open).build();
        // Pages that don't expand get only their natural width in a carousel.
        let widget = gtk::Stack::builder().hexpand(true).vexpand(true).build();
        widget.add_named(&spinner, Some("loading"));
        widget.add_named(&scrolled, Some("image"));
        widget.add_named(&failed, Some("failed"));
        let page = Rc::new(Page {
            data,
            widget,
            scrolled,
            picture,
            image: RefCell::new(None),
            size: Cell::new((0.0, 0.0)),
            loaded: Cell::new(false),
            active: Cell::new(false),
            animating: Cell::new(false),
            generation: Cell::new(0),
            zoom: Cell::new(None),
            pointer: Cell::new((0.0, 0.0)),
            anchor: Cell::new(None),
            pinch: Cell::new((1.0, 0.0, 0.0)),
            pan: Cell::new((0.0, 0.0)),
        });
        page.install();
        page
    }

    fn install(self: &Rc<Self>) {
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |_, x, y| {
            if let Some(this) = weak.upgrade() {
                this.pointer.set((x, y));
            }
        });
        self.scrolled.add_controller(motion);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        scroll.connect_scroll(move |c, _, dy| {
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            // A touchpad's two-finger scroll swipes between images.
            let wheel = c.unit() == gdk::ScrollUnit::Wheel;
            if !(wheel || c.current_event_state().contains(gdk::ModifierType::CONTROL_MASK)) || dy == 0.0 {
                return glib::Propagation::Proceed;
            }
            let (x, y) = this.pointer.get();
            this.set_zoom(Some(this.scale() * ZOOM_STEP.powf(-dy)), Some((x, y)));
            glib::Propagation::Stop
        });
        self.scrolled.add_controller(scroll);

        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, n, x, y| {
            let Some(this) = weak.upgrade() else { return };
            if n != 2 {
                return;
            }
            match this.zoom.get() {
                Some(_) => this.set_zoom(None, None),
                None => this.set_zoom(Some((this.fit() * 2.0).max(1.0)), Some((x, y))),
            }
        });
        self.scrolled.add_controller(click);

        let pinch = gtk::GestureZoom::new();
        let weak = Rc::downgrade(self);
        pinch.connect_begin(move |g, _| {
            let Some(this) = weak.upgrade() else { return };
            let (x, y) = g.bounding_box_center().unwrap_or(this.pointer.get());
            this.pinch.set((this.scale(), x, y));
        });
        let weak = Rc::downgrade(self);
        pinch.connect_scale_changed(move |_, scale| {
            let Some(this) = weak.upgrade() else { return };
            let (base, x, y) = this.pinch.get();
            this.set_zoom(Some(base * scale), Some((x, y)));
        });
        self.scrolled.add_controller(pinch);

        let drag = gtk::GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |g, _, _| {
            let Some(this) = weak.upgrade() else { return };
            let touch = g.device().is_some_and(|d| d.source() == gdk::InputSource::Touchscreen);
            if this.zoom.get().is_none() || touch {
                g.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            this.pan.set((this.scrolled.hadjustment().value(), this.scrolled.vadjustment().value()));
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_update(move |_, dx, dy| {
            let Some(this) = weak.upgrade() else { return };
            let (h, v) = this.pan.get();
            this.scrolled.hadjustment().set_value(h - dx);
            this.scrolled.vadjustment().set_value(v - dy);
        });
        self.scrolled.add_controller(drag);

        // A new zoom's scroll position can only be set once the adjustments
        // know the new size.
        let weak = Rc::downgrade(self);
        self.scrolled.hadjustment().connect_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                if this.zoom.get().is_none() {
                    this.set_margins(this.margin());
                }
                this.apply_anchor();
            }
        });
    }

    fn load(self: &Rc<Self>) {
        if self.loaded.get() {
            return;
        }
        self.loaded.set(true);
        self.widget.set_visible_child_name("loading");
        let generation = self.generation.get();
        let bytes = self.data.data.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                let image = glycin::Image::load(&bytes)?;
                let frame = image.next_frame()?;
                Ok::<_, glib::Error>((image, frame))
            })
            .await;
            let Some(this) = weak.upgrade() else { return };
            if this.generation.get() != generation {
                return;
            }
            match result {
                Ok(Ok((image, glycin::SendFrame(frame)))) => {
                    let (w, h) = image.size();
                    this.size.set((w.max(1) as f64, h.max(1) as f64));
                    this.picture.set_paintable(Some(&frame.texture));
                    this.widget.set_visible_child_name("image");
                    *this.image.borrow_mut() = Some(image);
                    if let Some(delay) = frame.delay {
                        this.animate(delay);
                    }
                }
                Ok(Err(e)) => {
                    glib::g_warning!("salutations", "Cannot show {}: {}", this.data.name, e.message());
                    this.widget.set_visible_child_name("failed");
                }
                Err(_) => this.widget.set_visible_child_name("failed"),
            }
        });
    }

    fn unload(&self) {
        if !self.loaded.get() {
            return;
        }
        self.generation.set(self.generation.get().wrapping_add(1));
        self.loaded.set(false);
        self.animating.set(false);
        self.image.borrow_mut().take();
        self.picture.set_paintable(None::<&gdk::Paintable>);
    }

    fn set_active(self: &Rc<Self>, active: bool) {
        let was = self.active.replace(active);
        if active && !was && self.image.borrow().is_some() && !self.animating.get() {
            self.animate(Duration::ZERO);
        }
    }

    /// Shows the following frames while the page is shown; a still image
    /// stops at its first.
    fn animate(self: &Rc<Self>, first: Duration) {
        if self.animating.get() || !self.active.get() {
            return;
        }
        self.animating.set(true);
        let generation = self.generation.get();
        let weak: Weak<Page> = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut delay = first;
            loop {
                glib::timeout_future(delay).await;
                let Some(this) = weak.upgrade() else { return };
                if this.generation.get() != generation || !this.active.get() {
                    this.animating.set(false);
                    return;
                }
                let Some(image) = this.image.borrow_mut().take() else {
                    this.animating.set(false);
                    return;
                };
                drop(this);
                let (image, frame) = gio::spawn_blocking(move || {
                    let frame = image.next_frame();
                    (image, frame)
                })
                .await
                .expect("frame thread");
                let Some(this) = weak.upgrade() else { return };
                if this.generation.get() != generation {
                    return;
                }
                *this.image.borrow_mut() = Some(image);
                match frame {
                    Ok(glycin::SendFrame(f)) => {
                        this.picture.set_paintable(Some(&f.texture));
                        match f.delay {
                            Some(d) => delay = d,
                            None => {
                                this.animating.set(false);
                                return;
                            }
                        }
                    }
                    Err(_) => {
                        this.animating.set(false);
                        return;
                    }
                }
            }
        });
    }

    /// The scale that fits the image in the page, never enlarging it.
    fn fit(&self) -> f64 {
        let (w, h) = self.size.get();
        let margin = 2.0 * self.margin() as f64;
        let (aw, ah) = ((self.scrolled.width() as f64 - margin).max(1.0), (self.scrolled.height() as f64 - margin).max(1.0));
        (aw / w).min(ah / h).min(1.0)
    }

    /// Black on every side of a fitted image, so it does not look cut off.
    fn margin(&self) -> i32 {
        if self.scrolled.width() < 600 { 12 } else { 24 }
    }

    fn set_margins(&self, m: i32) {
        let p = &self.picture;
        if p.margin_top() != m || p.margin_start() != m {
            p.set_margin_top(m);
            p.set_margin_bottom(m);
            p.set_margin_start(m);
            p.set_margin_end(m);
        }
    }

    fn scale(&self) -> f64 {
        self.zoom.get().unwrap_or_else(|| self.fit())
    }

    fn step_zoom(&self, factor: f64) {
        let (w, h) = (self.scrolled.width() as f64, self.scrolled.height() as f64);
        self.set_zoom(Some(self.scale() * factor), Some((w / 2.0, h / 2.0)));
    }

    /// Zooms keeping the image point at `at`, in page coordinates, in
    /// place; a scale at or below the fit fits the image again.
    fn set_zoom(&self, zoom: Option<f64>, at: Option<(f64, f64)>) {
        if self.size.get().0 <= 0.0 {
            return;
        }
        let fit = self.fit();
        let zoom = zoom.map(|z| z.min(MAX_ZOOM)).filter(|z| *z > fit + 1e-3);
        let carousel = self.widget.ancestor(adw::Carousel::static_type()).and_downcast::<adw::Carousel>();
        let Some(z) = zoom else {
            self.zoom.set(None);
            self.anchor.set(None);
            self.picture.set_size_request(-1, -1);
            self.set_margins(self.margin());
            self.picture.set_content_fit(gtk::ContentFit::ScaleDown);
            self.picture.set_halign(gtk::Align::Fill);
            self.picture.set_valign(gtk::Align::Fill);
            self.scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Never);
            // Its touch panning took touches from the carousel's swipe.
            self.scrolled.set_kinetic_scrolling(false);
            if let Some(c) = carousel {
                c.set_interactive(true);
            }
            return;
        };
        let old = self.scale();
        let (h, v) = (self.scrolled.hadjustment().value(), self.scrolled.vadjustment().value());
        let (x, y) = at.unwrap_or((self.scrolled.width() as f64 / 2.0, self.scrolled.height() as f64 / 2.0));
        let (w, ht) = self.size.get();
        // Where the point is on the image, before the change.
        let (pw, ph) = (w * old, ht * old);
        let (ox, oy) = (((self.scrolled.width() as f64 - pw) / 2.0).max(0.0), ((self.scrolled.height() as f64 - ph) / 2.0).max(0.0));
        let (ix, iy) = ((h + x - ox) / old, (v + y - oy) / old);
        self.zoom.set(Some(z));
        self.anchor.set(Some((ix, iy, x, y)));
        self.set_margins(0);
        self.picture.set_content_fit(gtk::ContentFit::Fill);
        // Centred, or the viewport stretches an image smaller than itself.
        self.picture.set_halign(gtk::Align::Center);
        self.picture.set_valign(gtk::Align::Center);
        self.picture.set_size_request((w * z).round() as i32, (ht * z).round() as i32);
        self.scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        self.scrolled.set_kinetic_scrolling(true);
        if let Some(c) = carousel {
            c.set_interactive(false);
        }
        self.apply_anchor();
    }

    fn apply_anchor(&self) {
        let (Some((ix, iy, x, y)), Some(z)) = (self.anchor.get(), self.zoom.get()) else { return };
        let (h, v) = (self.scrolled.hadjustment(), self.scrolled.vadjustment());
        let (w, ht) = self.size.get();
        if h.upper() < (w * z).floor() - 1.0 && w * z > self.scrolled.width() as f64 {
            return;
        }
        h.set_value(ix * z - x);
        v.set_value(iy * z - y);
        if v.upper() >= (ht * z).floor() - 1.0 || ht * z <= self.scrolled.height() as f64 {
            self.anchor.set(None);
        }
    }
}

/// A glow `amount` (0 to 1) bright, widening with it.
fn show_glow(g: &gtk::Box, amount: f64) {
    g.set_opacity(amount);
    g.set_width_request((24.0 + 56.0 * amount).round() as i32);
}

/// The viewer is dark in either style.
fn dark_style() {
    thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
    if DONE.replace(true) {
        return;
    }
    let Some(display) = gdk::Display::default() else { return };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(DARK);
    gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
}

// From libadwaita's dark stylesheet. Colours derived from others are
// computed at :root, so they are declared again.
const DARK: &str = "window.gallery .edge-glow.start {
  background: radial-gradient(ellipse 100% 60% at 0% 50%, color-mix(in srgb, var(--accent-bg-color) 35%, transparent), transparent 70%),
    linear-gradient(to right, color-mix(in srgb, var(--accent-bg-color) 12%, transparent), transparent);
}
window.gallery .edge-glow.end {
  background: radial-gradient(ellipse 100% 60% at 100% 50%, color-mix(in srgb, var(--accent-bg-color) 35%, transparent), transparent 70%),
    linear-gradient(to left, color-mix(in srgb, var(--accent-bg-color) 12%, transparent), transparent);
}
window.gallery {
  --standalone-color-oklab: max(l, 0.85) a b;
  --accent-color: oklab(from var(--accent-bg-color) var(--standalone-color-oklab));
  --destructive-color: oklab(from var(--destructive-bg-color) var(--standalone-color-oklab));
  --success-color: oklab(from var(--success-bg-color) var(--standalone-color-oklab));
  --warning-color: oklab(from var(--warning-bg-color) var(--standalone-color-oklab));
  --error-color: oklab(from var(--error-bg-color) var(--standalone-color-oklab));
  --window-bg-color: #222226; --window-fg-color: white;
  --view-bg-color: #1d1d20; --view-fg-color: white;
  --headerbar-bg-color: #2e2e32; --headerbar-fg-color: white; --headerbar-border-color: white;
  --headerbar-backdrop-color: #222226; --headerbar-shade-color: rgb(0 0 6 / 36%);
  --headerbar-darker-shade-color: rgb(0 0 12 / 90%);
  --card-bg-color: rgb(255 255 255 / 8%); --card-fg-color: white; --card-shade-color: rgb(0 0 6 / 36%);
  --dialog-bg-color: #36363a; --dialog-fg-color: white;
  --popover-bg-color: #36363a; --popover-fg-color: white; --popover-shade-color: rgb(0 0 6 / 25%);
  --thumbnail-bg-color: #39393d; --thumbnail-fg-color: white;
  --shade-color: rgb(0 0 6 / 25%); --scrollbar-outline-color: rgb(0 0 12 / 95%);
  --active-toggle-bg-color: rgb(255 255 255 / 20%); --active-toggle-fg-color: white;
}
";
