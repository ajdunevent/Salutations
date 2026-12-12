use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use salutations_core::edataserver::SourceRegistry;
use salutations_core::offline::{self, Download, OfflineSync, Refresh, TimeUnit, Window as AgeWindow};
use salutations_core::crypto::{self, KeyState, OwnKey};
use salutations_core::{Account, Settings};

pub use crate::folder_prefs::FolderHooks;

/// What the Accounts page needs about one account.
pub struct AccountEntry {
    pub account: Account,
    /// Folder full names with their displayed paths, in tree order.
    pub folders: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountChange {
    /// What is kept offline, or how far back.
    Offline,
    /// The check interval.
    Refresh,
    /// The accounts' order, saved in Settings.
    Order,
    /// Server push on or off; applies on reconnecting.
    Push,
    /// Metered, Power Saver, or Never download settings, kept by Salutations.
    Sync,
}

/// Called with an account UID after one of its settings changes.
pub type AccountChanged = Rc<dyn Fn(&str, AccountChange)>;

thread_local! {
    static LISTENERS: RefCell<Vec<Box<dyn Fn()>>> = const { RefCell::new(Vec::new()) };
    /// Each account's "Include in Unified Inbox", shown while the Unified
    /// Inbox is on.
    static UNIFIED_ROWS: RefCell<Vec<glib::WeakRef<gtk::Widget>>> = const { RefCell::new(Vec::new()) };
}

/// Saves a change to the settings and tells the listeners.
fn save_settings(f: impl FnOnce(&mut Settings)) {
    let mut s = Settings::get();
    f(&mut s);
    if let Err(e) = s.save() {
        glib::g_warning!("salutations", "Could not save settings: {}", e);
    }
    LISTENERS.with(|l| l.borrow().iter().for_each(|f| f()));
}

/// `f` runs after every saved change made in the dialog.
pub fn connect_changed(f: impl Fn() + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

/// How long a shown message waits before it is marked read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadDelay {
    Seconds(u32),
    /// When a reply or forward is sent.
    OnResponse,
    Never,
}

impl ReadDelay {
    const PRESETS: [ReadDelay; 7] = [
        ReadDelay::Seconds(0),
        ReadDelay::Seconds(2),
        ReadDelay::Seconds(5),
        ReadDelay::Seconds(10),
        ReadDelay::Seconds(30),
        ReadDelay::OnResponse,
        ReadDelay::Never,
    ];

    fn label(self) -> String {
        match self {
            ReadDelay::Never => "Never".into(),
            ReadDelay::OnResponse => "On reply or forward".into(),
            ReadDelay::Seconds(0) => "Immediately".into(),
            ReadDelay::Seconds(1) => "After 1 second".into(),
            ReadDelay::Seconds(n) => format!("After {n} seconds"),
        }
    }
}

/// How many new messages per account get notifications of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotifyLimit {
    Count(u32),
    All,
}

impl NotifyLimit {
    const PRESETS: [NotifyLimit; 5] =
        [NotifyLimit::Count(0), NotifyLimit::Count(4), NotifyLimit::Count(8), NotifyLimit::Count(12), NotifyLimit::All];

    fn label(self) -> String {
        match self {
            NotifyLimit::Count(0) => "None".into(),
            NotifyLimit::Count(n) => n.to_string(),
            NotifyLimit::All => "All".into(),
        }
    }
}

/// A row of presets whose last entry is the "off" choice (Never, All
/// Time), with "Custom" inserted before it, or at `custom_at`. A spin row
/// under it, shown only while Custom is selected, holds the custom number.
/// A current value that is not a preset opens as Custom with its number, so
/// the dialog never shows a value other than the one in use.
struct PresetRow<T> {
    combo: adw::ComboRow,
    spin: adw::SpinRow,
    presets: RefCell<Vec<T>>,
    /// Where "Custom" is in the combo's list; None without Custom.
    custom_at: std::cell::Cell<Option<usize>>,
    label: Box<dyn Fn(T) -> String>,
    /// Set while `reset` rebuilds the list, which is not a user's choice.
    resetting: std::cell::Cell<bool>,
}

impl<T: Copy + PartialEq + 'static> PresetRow<T> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        title: &str,
        subtitle: Option<&str>,
        presets: &[T],
        label: impl Fn(T) -> String + 'static,
        current: T,
        custom_title: &str,
        custom_value: Option<f64>,
        range: (f64, f64),
    ) -> Self {
        Self::with_custom_at(title, subtitle, presets, label, current, custom_title, custom_value, range, presets.len() - 1)
    }

    /// Like `new`, with "Custom" at index `custom_at` of the list.
    #[allow(clippy::too_many_arguments)]
    fn with_custom_at(
        title: &str,
        subtitle: Option<&str>,
        presets: &[T],
        label: impl Fn(T) -> String + 'static,
        current: T,
        custom_title: &str,
        custom_value: Option<f64>,
        range: (f64, f64),
        custom_at: usize,
    ) -> Self {
        let combo = adw::ComboRow::builder().title(title).build();
        if let Some(s) = subtitle {
            combo.set_subtitle(s);
        }
        let spin = adw::SpinRow::builder()
            .title(custom_title)
            .adjustment(&gtk::Adjustment::new(range.0, range.0, range.1, 1.0, 10.0, 0.0))
            .build();
        // Styled as a child of the row above, like an expander row's.
        spin.add_css_class("preset-custom");
        let row = PresetRow {
            combo,
            spin,
            presets: RefCell::new(Vec::new()),
            custom_at: Default::default(),
            label: Box::new(label),
            resetting: Default::default(),
        };
        row.fill(presets, Some(custom_at), current, custom_value);
        row
    }

    /// Lists `presets` with "Custom" at `custom_at`, showing `current`.
    fn fill(&self, presets: &[T], custom_at: Option<usize>, current: T, custom_value: Option<f64>) {
        let mut labels: Vec<String> = presets.iter().map(|p| (self.label)(*p)).collect();
        let custom_at = custom_at.map(|c| c.min(labels.len()));
        if let Some(c) = custom_at {
            labels.insert(c, "Custom".into());
        }
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let selected = match (presets.iter().position(|p| *p == current), custom_at) {
            (Some(i), Some(c)) if i >= c => i + 1,
            (Some(i), _) => i,
            (None, Some(c)) => c,
            (None, None) => 0,
        };
        *self.presets.borrow_mut() = presets.to_vec();
        self.custom_at.set(custom_at);
        self.combo.set_model(Some(&gtk::StringList::new(&labels)));
        self.combo.set_selected(selected as u32);
        if let Some(v) = custom_value {
            let adj = self.spin.adjustment();
            self.spin.set_value(v.clamp(adj.lower(), adj.upper()));
        }
        self.spin.set_visible(custom_at == Some(selected));
    }

    /// Replaces the choices, without reporting it as a change. `max` is
    /// the largest custom number.
    fn reset(&self, presets: &[T], custom_at: Option<usize>, current: T, custom_value: Option<f64>, max: f64) {
        self.resetting.set(true);
        self.spin.adjustment().set_upper(max);
        self.fill(presets, custom_at, current, custom_value);
        self.resetting.set(false);
    }

    fn is_custom(&self) -> bool {
        self.custom_at.get() == Some(self.combo.selected() as usize)
    }

    /// The chosen value, with `from_number` making a custom one.
    fn value(&self, from_number: &impl Fn(f64) -> T) -> T {
        let i = self.combo.selected() as usize;
        let presets = self.presets.borrow();
        match self.custom_at.get() {
            Some(c) if i == c => from_number(self.spin.value()),
            Some(c) if i > c => presets[i - 1],
            _ => presets[i.min(presets.len() - 1)],
        }
    }

    /// Styled as a child of the row above, its custom row a level deeper.
    fn nested(&self) -> &Self {
        self.combo.add_css_class("preset-custom");
        self.spin.add_css_class("preset-nested");
        self
    }

    fn add_to(&self, group: &adw::PreferencesGroup) {
        group.add(&self.combo);
        group.add(&self.spin);
    }

    /// `on_change` gets each new value; connected after setup, so opening
    /// the dialog saves nothing.
    fn connect(self: Rc<Self>, from_number: impl Fn(f64) -> T + 'static, on_change: impl Fn(T) + 'static) {
        let from_number = Rc::new(from_number);
        let on_change = Rc::new(on_change);
        let (this, f, cb) = (self.clone(), from_number.clone(), on_change.clone());
        self.combo.connect_selected_notify(move |_| {
            if this.resetting.get() {
                return;
            }
            this.spin.set_visible(this.is_custom());
            cb(this.value(&*f));
        });
        let this = self.clone();
        self.spin.connect_value_notify(move |_| {
            if !this.resetting.get() && this.is_custom() {
                on_change(this.value(&*from_number));
            }
        });
    }
}

/// The dialog's height from the main window's: all of it up to 685 px,
/// 685 px up to 720 px, and 95% above that. Fixed, so it never changes
/// between pages or as rows appear.
fn dialog_height(window_height: i32) -> i32 {
    match window_height {
        ..=685 => window_height,
        686..=720 => 685,
        h => (h as f64 * 0.95).round() as i32,
    }
}

pub fn show(
    parent: &impl IsA<gtk::Widget>,
    registry: &SourceRegistry,
    accounts: Vec<AccountEntry>,
    on_account: AccountChanged,
    apply_rule: crate::rule_editor::ApplyRule,
    folder_hooks: FolderHooks,
    open: Option<(&str, Option<&str>)>,
) {
    let (open_account, open_folder) = (open.map(|(a, _)| a), open.and_then(|(_, f)| f));
    let settings = Settings::get();
    let current = match (settings.mark_read, settings.read_on_response) {
        (false, _) => ReadDelay::Never,
        (true, true) => ReadDelay::OnResponse,
        (true, false) => ReadDelay::Seconds(settings.mark_read_delay),
    };
    // Custom goes after the delays, before On reply or forward and Never.
    let read = Rc::new(PresetRow::with_custom_at(
        "Mark messages as read",
        None,
        &ReadDelay::PRESETS,
        ReadDelay::label,
        current,
        "Seconds",
        Some(settings.mark_read_delay as f64),
        (0.0, 86_400.0),
        ReadDelay::PRESETS.len() - 2,
    ));
    let read_delete = adw::SwitchRow::builder()
        .title("Mark as read when deleting")
        .active(settings.read_on_delete)
        .build();
    let read_junk = adw::SwitchRow::builder()
        .title("Mark as read when moving to Junk")
        .active(settings.read_on_junk)
        .build();
    let strip = adw::SwitchRow::builder()
        .title("Remove some basic tracking from remote content")
        .subtitle("Removes known tracking codes and your address from the addresses of remote content. Some content may not load.")
        .active(settings.remote_strip)
        .build();
    let mono = adw::SwitchRow::builder()
        .title("Use monospace font for plain-text messages")
        .active(settings.plain_monospace)
        .build();
    let marks = adw::SwitchRow::builder()
        .title("Show all Markdown formatting marks")
        .subtitle("Otherwise they show only where the cursor is")
        .active(settings.show_markdown_marks)
        .build();
    let writing = adw::PreferencesGroup::builder().title("Writing").build();
    writing.add(&marks);
    let confirm = adw::SwitchRow::builder()
        .title("Confirm before opening links")
        .subtitle("Links misrepresenting their destinations will always require confirmation")
        .active(settings.confirm_links)
        .build();
    let position = adw::ComboRow::builder()
        .title("Message position")
        .subtitle("In wide windows; narrow windows show one at a time")
        .model(&gtk::StringList::new(&["Beside the list", "Below the list"]))
        .selected(settings.message_below as u32)
        .build();
    let unified = adw::SwitchRow::builder()
        .title("Unified Inbox")
        .subtitle("Show the Inboxes of several accounts together")
        .active(settings.unified_inbox)
        .build();
    unified.connect_active_notify(|row| {
        let on = row.is_active();
        UNIFIED_ROWS.with(|r| {
            r.borrow_mut().retain(|w| w.upgrade().inspect(|row| row.set_visible(on)).is_some());
        });
        save_settings(|st| st.unified_inbox = on);
    });
    let group = adw::PreferencesGroup::builder().title("Reading").build();
    group.add(&unified);
    group.add(&position);
    read.add_to(&group);
    group.add(&read_delete);
    group.add(&read_junk);
    group.add(&mono);
    group.add(&confirm);
    group.add(&strip);
    group.add(&remote_allowed_row());
    let background = adw::SwitchRow::builder()
        .title("Run in background")
        .subtitle("Keep checking for new mail after the window is closed")
        .active(settings.run_in_background)
        .build();
    let autostart = adw::SwitchRow::builder()
        .title("Start at login")
        .subtitle("Start in the background when you log in")
        .active(settings.autostart && settings.run_in_background)
        .sensitive(settings.run_in_background)
        .build();
    let limit_now = settings.notification_limit.map_or(NotifyLimit::All, NotifyLimit::Count);
    let limit = Rc::new(PresetRow::with_custom_at(
        "Concurrent notifications",
        Some("New messages beyond this are combined into one notification"),
        &NotifyLimit::PRESETS,
        NotifyLimit::label,
        limit_now,
        "Maximum number",
        settings.notification_limit.map(|n| n.max(1) as f64),
        (1.0, 999.0),
        NotifyLimit::PRESETS.len(),
    ));
    let notify_group = adw::PreferencesGroup::builder().title("Notifications").build();
    limit.add_to(&notify_group);
    let import = adw::ComboRow::builder()
        .title("Import keys from messages")
        .subtitle("Only from messages verified as coming from their sender")
        .model(&gtk::StringList::new(&["Always", "Prompt", "Never"]))
        .selected(match settings.import_keys {
            salutations_core::ImportKeys::Always => 0,
            salutations_core::ImportKeys::Prompt => 1,
            salutations_core::ImportKeys::Never => 2,
        })
        .build();
    let crypto_group = adw::PreferencesGroup::builder().title("Encryption").build();
    crypto_group.add(&import);
    crypto_group.add(&keyservers_row());
    let bimi = adw::SwitchRow::builder()
        .title("Brand logos (BIMI)")
        .subtitle("For senders that pass verification; the logo comes from the sender's own server")
        .active(settings.avatar_bimi)
        .build();
    let libravatar = adw::SwitchRow::builder()
        .title("Libravatar")
        .subtitle("Sends a hash of each sender's address to Libravatar or the sender's own avatar server")
        .active(settings.avatar_libravatar)
        .build();
    let gravatar = adw::SwitchRow::builder()
        .title("Gravatar")
        .subtitle("Sends a hash of each sender's address to Gravatar")
        .active(settings.avatar_gravatar)
        .build();
    let avatar_group = adw::PreferencesGroup::builder()
        .title("Online avatars")
        .description("Used only for senders without a photo in the address books, an OpenPGP photo, or a picture in their mail, and never in Junk")
        .build();
    avatar_group.add(&bimi);
    avatar_group.add(&libravatar);
    avatar_group.add(&gravatar);
    let background_group = adw::PreferencesGroup::builder().title("System").build();
    background_group.add(&background);
    background_group.add(&autostart);
    let page = adw::PreferencesPage::builder().title("General").icon_name("emblem-system-symbolic").build();
    page.add(&group);
    page.add(&writing);
    page.add(&avatar_group);
    page.add(&notify_group);
    page.add(&crypto_group);
    page.add(&background_group);
    let dialog = adw::PreferencesDialog::new();
    dialog.add(&page);
    // The account's row, to open its settings at once.
    let mut open_row = None;
    if !accounts.is_empty() {
        let (page, rows) = accounts_page(&dialog, registry, accounts, on_account, apply_rule, &folder_hooks);
        dialog.add(&page);
        if let Some(uid) = open_account {
            dialog.set_visible_page(&page);
            open_row = rows.borrow().iter().find(|(u, ..)| u == uid).map(|(_, row, ..)| row.clone());
        }
    }
    dialog.set_content_height(dialog_height(parent.as_ref().height()));

    let save = Rc::new(move |f: &dyn Fn(&mut Settings)| {
        let mut s = Settings::get();
        f(&mut s);
        if let Err(e) = s.save() {
            glib::g_warning!("salutations", "Could not save settings: {}", e);
        }
        LISTENERS.with(|l| l.borrow().iter().for_each(|f| f()));
    });
    let s = save.clone();
    strip.connect_active_notify(move |row| {
        let on = row.is_active();
        s(&|st: &mut Settings| st.remote_strip = on);
    });
    for (row, junk) in [(&read_delete, false), (&read_junk, true)] {
        let s = save.clone();
        row.connect_active_notify(move |row| {
            let on = row.is_active();
            s(&|st: &mut Settings| if junk { st.read_on_junk = on } else { st.read_on_delete = on });
        });
    }
    for (row, which) in [(&bimi, 0), (&libravatar, 1), (&gravatar, 2)] {
        let s = save.clone();
        row.connect_active_notify(move |row| {
            let on = row.is_active();
            s(&|st: &mut Settings| match which {
                0 => st.avatar_bimi = on,
                1 => st.avatar_libravatar = on,
                _ => st.avatar_gravatar = on,
            });
        });
    }
    let s = save.clone();
    position.connect_selected_notify(move |row| {
        let below = row.selected() == 1;
        s(&|st: &mut Settings| st.message_below = below);
    });
    let s = save.clone();
    read.connect(
        |n| ReadDelay::Seconds(n as u32),
        move |d| {
            s(&|st: &mut Settings| match d {
                ReadDelay::Never => st.mark_read = false,
                ReadDelay::OnResponse => {
                    st.mark_read = true;
                    st.read_on_response = true;
                }
                ReadDelay::Seconds(n) => {
                    st.mark_read = true;
                    st.read_on_response = false;
                    st.mark_read_delay = n;
                }
            })
        },
    );
    let s = save.clone();
    import.connect_selected_notify(move |row| {
        let v = match row.selected() {
            0 => salutations_core::ImportKeys::Always,
            1 => salutations_core::ImportKeys::Prompt,
            _ => salutations_core::ImportKeys::Never,
        };
        s(&|st: &mut Settings| st.import_keys = v);
    });
    let s = save.clone();
    limit.connect(
        |n| NotifyLimit::Count(n as u32),
        move |l| {
            s(&|st: &mut Settings| {
                st.notification_limit = match l {
                    NotifyLimit::Count(n) => Some(n),
                    NotifyLimit::All => None,
                }
            })
        },
    );
    let s = save.clone();
    let a = autostart.clone();
    background.connect_active_notify(move |row| {
        let on = row.is_active();
        a.set_sensitive(on);
        if !on {
            a.set_active(false);
        }
        s(&|st: &mut Settings| st.run_in_background = on);
        crate::background::apply_autostart();
    });
    let s = save.clone();
    autostart.connect_active_notify(move |row| {
        let on = row.is_active();
        s(&|st: &mut Settings| st.autostart = on);
        crate::background::apply_autostart();
    });
    let s = save.clone();
    marks.connect_active_notify(move |row| {
        let on = row.is_active();
        s(&|st: &mut Settings| st.show_markdown_marks = on);
    });
    let s = save.clone();
    mono.connect_active_notify(move |row| {
        let on = row.is_active();
        s(&|st: &mut Settings| st.plain_monospace = on);
    });
    confirm.connect_active_notify(move |row| {
        let on = row.is_active();
        save(&|st: &mut Settings| st.confirm_links = on);
    });
    dialog.present(Some(parent));
    if let Some(row) = open_row {
        row.emit_activate();
    }
    if let (Some(uid), Some(path)) = (open_account, open_folder) {
        crate::folder_prefs::open_at(&dialog, uid, path, &folder_hooks);
    }
}

fn window_days(w: AgeWindow) -> Option<f64> {
    match w {
        AgeWindow::Last(TimeUnit::Days, n) => Some(n as f64),
        AgeWindow::Last(TimeUnit::Weeks, n) => Some((n * 7) as f64),
        _ => None,
    }
}

/// The Accounts page. With one account its settings are on the page;
/// with more, each account is a row that opens a page of its own, and the
/// rows' arrows set the order.
fn accounts_page(
    dialog: &adw::PreferencesDialog,
    registry: &SourceRegistry,
    accounts: Vec<AccountEntry>,
    on_account: AccountChanged,
    apply_rule: crate::rule_editor::ApplyRule,
    folder_hooks: &FolderHooks,
) -> (adw::PreferencesPage, Rc<RefCell<Vec<AccountRow>>>) {
    let page = adw::PreferencesPage::builder()
        .title("Accounts")
        .icon_name("system-users-symbolic")
        .build();
    let notice = adw::PreferencesGroup::builder()
        .description("Availability of mail accounts is managed in Online Accounts")
        .build();
    notice.add(
        &adw::ButtonRow::builder()
            .title("Open _Online Accounts")
            .use_underline(true)
            .end_icon_name("adw-external-link-symbolic")
            .action_name("app.online-accounts")
            .build(),
    );
    page.add(&notice);
    if accounts.len() == 1 {
        let entry = accounts.into_iter().next().expect("one account");
        let title = entry.account.display_name();
        let account = entry.account.clone();
        let folders = entry.folders.clone();
        page.add(&receiving_group(registry, entry, &title, on_account));
        page.add(&crate::folder_prefs::folders_group(dialog, &account.uid, folder_hooks));
        for g in sending_groups(&account) {
            page.add(&g);
        }
        page.add(&crate::rule_editor::group(&account.uid, folders, apply_rule));
        return (page, Rc::default());
    }
    // Where mailto: links and other messages started outside a folder
    // come from.
    let names: Vec<String> = accounts.iter().map(|e| e.account.display_name()).collect();
    let uids: Vec<String> = accounts.iter().map(|e| e.account.uid.clone()).collect();
    let current = Settings::get().default_account;
    let default = adw::ComboRow::builder()
        .title("Default account")
        .subtitle("Used for email links and new messages started outside Salutations")
        .model(&gtk::StringList::new(&names.iter().map(String::as_str).collect::<Vec<_>>()))
        .selected(current.and_then(|c| uids.iter().position(|u| *u == c)).unwrap_or(0) as u32)
        .build();
    default.connect_selected_notify(move |row| {
        let mut st = Settings::get();
        st.default_account = uids.get(row.selected() as usize).cloned();
        if let Err(e) = st.save() {
            glib::g_warning!("salutations", "Could not save settings: {}", e);
        }
    });
    let defaults = adw::PreferencesGroup::new();
    defaults.add(&default);
    page.add(&defaults);
    let list = adw::PreferencesGroup::new();
    page.add(&list);
    // Each account's row in display order, for the up and down buttons.
    let rows: Rc<RefCell<Vec<AccountRow>>> = Rc::default();
    let reorder = {
        let (rows, list, on_account) = (rows.clone(), list.clone(), on_account.clone());
        Rc::new(move |uid: &str, delta: isize| {
            let mut r = rows.borrow_mut();
            let Some(i) = r.iter().position(|(u, ..)| u == uid) else { return };
            let j = i as isize + delta;
            if j < 0 || j as usize >= r.len() {
                return;
            }
            r.swap(i, j as usize);
            // A group only appends, so the rows are added again in order.
            for (_, row, ..) in r.iter() {
                list.remove(row);
            }
            for (k, (_, row, up, down)) in r.iter().enumerate() {
                list.add(row);
                up.set_sensitive(k > 0);
                down.set_sensitive(k + 1 < r.len());
            }
            let mut st = Settings::get();
            st.account_order = r.iter().map(|(u, ..)| u.clone()).collect();
            if let Err(e) = st.save() {
                glib::g_warning!("salutations", "Could not save settings: {}", e);
            }
            drop(r);
            on_account(uid, AccountChange::Order);
        })
    };
    let count = accounts.len();
    for (index, entry) in accounts.into_iter().enumerate() {
        let name = entry.account.display_name();
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&name))
            .subtitle(glib::markup_escape_text(entry.account.address.as_deref().unwrap_or("")))
            .activatable(true)
            .build();
        let up = gtk::Button::builder()
            .icon_name("go-up-symbolic")
            .tooltip_text("Move up")
            .sensitive(index > 0)
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let down = gtk::Button::builder()
            .icon_name("go-down-symbolic")
            .tooltip_text("Move down")
            .sensitive(index + 1 < count)
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        for (button, delta) in [(&up, -1), (&down, 1)] {
            let (reorder, uid) = (reorder.clone(), entry.account.uid.clone());
            button.connect_clicked(move |_| reorder(&uid, delta));
        }
        row.add_suffix(&up);
        row.add_suffix(&down);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        list.add(&row);
        rows.borrow_mut().push((entry.account.uid.clone(), row.clone(), up, down));
        // The subpage is built when first opened and kept.
        let subpage: RefCell<Option<adw::NavigationPage>> = RefCell::new(None);
        let entry = RefCell::new(Some(entry));
        let (dialog, registry, on_account) = (dialog.downgrade(), registry.clone(), on_account.clone());
        let (apply_rule, hooks) = (apply_rule.clone(), folder_hooks.clone());
        row.connect_activated(move |_| {
            let Some(dialog) = dialog.upgrade() else { return };
            let page = subpage
                .borrow_mut()
                .get_or_insert_with(|| {
                    let entry = entry.borrow_mut().take().expect("built once");
                    account_subpage(&dialog, &registry, entry, on_account.clone(), apply_rule.clone(), &hooks)
                })
                .clone();
            dialog.push_subpage(&page);
        });
    }
    (page, rows)
}

/// An account UID, its row, and the row's up and down buttons.
type AccountRow = (String, adw::ActionRow, gtk::Button, gtk::Button);
type Refill = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

fn account_subpage(
    dialog: &adw::PreferencesDialog,
    registry: &SourceRegistry,
    entry: AccountEntry,
    on_account: AccountChanged,
    apply_rule: crate::rule_editor::ApplyRule,
    folder_hooks: &FolderHooks,
) -> adw::NavigationPage {
    let name = entry.account.display_name();
    let account = entry.account.clone();
    let folders = entry.folders.clone();
    let page = adw::PreferencesPage::new();
    let settings = Settings::get();
    let include = adw::SwitchRow::builder()
        .title("Include in Unified Inbox")
        .active(!settings.unified_excluded.contains(&account.uid))
        .build();
    let uid = account.uid.clone();
    include.connect_active_notify(move |row| {
        let on = row.is_active();
        save_settings(|st| {
            st.unified_excluded.retain(|u| *u != uid);
            if !on {
                st.unified_excluded.push(uid.clone());
            }
        });
    });
    let unified = adw::PreferencesGroup::builder().visible(settings.unified_inbox).build();
    unified.add(&include);
    UNIFIED_ROWS.with(|r| r.borrow_mut().push(unified.upcast_ref::<gtk::Widget>().downgrade()));
    page.add(&unified);
    page.add(&receiving_group(registry, entry, "Receiving", on_account));
    page.add(&crate::folder_prefs::folders_group(dialog, &account.uid, folder_hooks));
    for g in sending_groups(&account) {
        page.add(&g);
    }
    page.add(&crate::rule_editor::group(&account.uid, folders, apply_rule));
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&page));
    adw::NavigationPage::builder().title(&name).child(&view).build()
}

pub(crate) fn save_compose(uid: &str, f: impl FnOnce(&mut salutations_core::ComposePrefs)) {
    let mut st = Settings::get();
    let mut prefs = st.compose_for(uid);
    f(&mut prefs);
    st.compose.insert(uid.to_string(), prefs);
    if let Err(e) = st.save() {
        glib::g_warning!("salutations", "Could not save settings: {}", e);
    }
}

const FORMATS: [salutations_core::compose::Format; 3] = {
    use salutations_core::compose::Format;
    [Format::Rich, Format::Markdown, Format::Plain]
};

/// Default format, From aliases, and the signature.
fn sending_groups(account: &Account) -> Vec<adw::PreferencesGroup> {
    use salutations_core::compose::{self, Format};
    let prefs = Settings::get().compose_for(&account.uid);
    let uid = account.uid.clone();

    let sending = adw::PreferencesGroup::builder().title("Sending").build();
    let format = adw::ComboRow::builder()
        .title("Default format")
        .model(&gtk::StringList::new(&FORMATS.map(Format::label)))
        .selected(FORMATS.iter().position(|f| *f == prefs.format).unwrap_or(1) as u32)
        .build();
    sending.add(&format);
    {
        let uid = uid.clone();
        format.connect_selected_notify(move |row| {
            let f = FORMATS.get(row.selected() as usize).copied().unwrap_or_default();
            save_compose(&uid, |p| p.format = f);
        });
    }
    let aliases = adw::ExpanderRow::builder()
        .title("Other from addresses")
        .build();
    sending.add(&aliases);
    let add = adw::EntryRow::builder().title("Add an address").show_apply_button(true).build();
    let rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::default();
    let refill: Refill = Rc::default();
    let fill = {
        let (account, aliases, add, rows, refill) = (account.clone(), aliases.clone(), add.clone(), rows.clone(), refill.clone());
        Rc::new(move || {
            for r in rows.borrow_mut().drain(..) {
                aliases.remove(&r);
            }
            if add.parent().is_some() {
                aliases.remove(&add);
            }
            let list = account.aliases();
            for (i, a) in list.iter().enumerate() {
                let row = adw::ActionRow::builder().title(glib::markup_escape_text(&compose::format_address(a))).build();
                let remove = gtk::Button::builder()
                    .icon_name("edit-delete-symbolic")
                    .tooltip_text("Remove")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let (account, refill) = (account.clone(), refill.clone());
                remove.connect_clicked(move |_| {
                    let mut list = account.aliases();
                    if i < list.len() {
                        list.remove(i);
                    }
                    account.set_aliases(&list);
                    let f = refill.borrow().clone();
                    if let Some(f) = f {
                        glib::idle_add_local_once(move || f());
                    }
                });
                row.add_suffix(&remove);
                aliases.add_row(&row);
                rows.borrow_mut().push(row);
            }
            aliases.add_row(&add);
        })
    };
    *refill.borrow_mut() = Some(fill.clone());
    fill();
    {
        let (account, fill) = (account.clone(), fill.clone());
        add.connect_apply(move |row| {
            let text = row.text().to_string();
            match compose::parse_addresses(&text) {
                Ok(new) if !new.is_empty() => {
                    let mut list = account.aliases();
                    for a in new {
                        if !list.iter().any(|x| x.email.eq_ignore_ascii_case(&a.email)) {
                            list.push(a);
                        }
                    }
                    account.set_aliases(&list);
                    row.set_text("");
                    row.remove_css_class("error");
                    fill();
                }
                _ => row.add_css_class("error"),
            }
        });
    }

    const PLAIN_NOTE: &str = "For Markdown and plain text messages";
    const RICH_NOTE: &str = "For rich text messages. If it is left blank, the plain text signature is used.";
    let signature = adw::PreferencesGroup::builder().title("Signature").build();
    let buffer = gtk::TextBuffer::new(None);
    buffer.set_text(&prefs.signature);
    let text = gtk::TextView::builder()
        .buffer(&buffer)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(12)
        .right_margin(12)
        .height_request(120)
        .accepts_tab(false)
        .css_classes(["signature-text"])
        .build();
    {
        let uid = uid.clone();
        let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
        buffer.connect_changed(move |b| {
            if let Some(id) = pending.borrow_mut().take() {
                id.remove();
            }
            let (uid, b, p) = (uid.clone(), b.clone(), pending.clone());
            *pending.borrow_mut() = Some(glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
                p.borrow_mut().take();
                let (s, e) = b.bounds();
                let text = b.text(&s, &e, false).to_string();
                save_compose(&uid, |p| p.signature = text);
            }));
        });
    }
    let editor = crate::rich_editor::RichEditor::new();
    editor.web.set_vexpand(false);
    editor.web.set_size_request(-1, 120);
    editor.set_html(&prefs.signature_html);
    let bar = crate::rich_editor::FormatBar::new(&editor);
    bar.widget.set_margin_start(6);
    bar.widget.set_margin_top(6);
    bar.widget.set_margin_bottom(6);
    let rich_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    rich_box.append(&bar.widget);
    rich_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    rich_box.append(&editor.web);
    let stack = gtk::Stack::builder().vhomogeneous(false).build();
    stack.add_named(&text, Some("plain"));
    stack.add_named(&rich_box, Some("rich"));
    let kinds = adw::ToggleGroup::builder().hexpand(true).homogeneous(true).build();
    kinds.add(adw::Toggle::builder().name("plain").label("Plain text").build());
    kinds.add(adw::Toggle::builder().name("rich").label("Rich text").build());
    kinds.set_margin_start(6);
    kinds.set_margin_end(6);
    kinds.set_margin_top(6);
    kinds.set_margin_bottom(6);
    let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
    card.add_css_class("card");
    card.set_overflow(gtk::Overflow::Hidden);
    card.append(&kinds);
    card.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    card.append(&stack);
    signature.add(&card);
    {
        let (stack, group) = (stack.clone(), signature.clone());
        let show = move |name: &str| {
            stack.set_visible_child_name(name);
            group.set_description(Some(if name == "rich" { RICH_NOTE } else { PLAIN_NOTE }));
        };
        let start = if prefs.format == Format::Rich { "rich" } else { "plain" };
        kinds.set_active_name(Some(start));
        show(start);
        kinds.connect_active_name_notify(move |k| show(k.active_name().as_deref().unwrap_or("plain")));
    }
    {
        let uid = uid.clone();
        let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
        let weak = Rc::downgrade(&editor);
        editor.connect_changed(move || {
            if let Some(id) = pending.borrow_mut().take() {
                id.remove();
            }
            let (uid, weak, p) = (uid.clone(), weak.clone(), pending.clone());
            *pending.borrow_mut() = Some(glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
                p.borrow_mut().take();
                let Some(e) = weak.upgrade() else { return };
                let html = e.html();
                // An editor emptied by hand keeps a line break.
                let html = if compose::html_to_text(&html).trim().is_empty() && !html.contains("<img") { String::new() } else { html };
                save_compose(&uid, |p| p.signature_html = html);
            }));
        });
    }
    // The card's handler keeps the editor for as long as the card lives.
    card.connect_destroy(move |_| {
        let _ = &editor;
    });
    let options = adw::PreferencesGroup::new();
    let include = adw::SwitchRow::builder()
        .title("Include signature by default")
        .active(prefs.include_signature)
        .build();
    options.add(&include);
    {
        let uid = uid.clone();
        include.connect_active_notify(move |row| {
            let on = row.is_active();
            save_compose(&uid, |p| p.include_signature = on);
        });
    }
    let position = adw::ComboRow::builder()
        .title("Signature position")
        .model(&gtk::StringList::new(&["Below quotes", "Above quotes"]))
        .selected(if prefs.signature_above { 1 } else { 0 })
        .build();
    options.add(&position);
    position.connect_selected_notify(move |row| {
        let above = row.selected() == 1;
        save_compose(&uid, |p| p.signature_above = above);
    });
    vec![sending, signature, options, encryption_group(account)]
}

/// The choices for "Warn before key expiry", in days; 0 is None.
const WARN_DAYS: [(u32, &str); 5] = [(0, "None"), (2, "2 days"), (14, "14 days"), (30, "30 days"), (90, "90 days")];

/// The key's line in the picker: algorithm, creation, and expiry or why
/// it cannot be used.
fn key_details(k: &OwnKey) -> String {
    let use_line = match (k.state, k.usable_until) {
        (KeyState::Revoked, _) => "Revoked".to_string(),
        (KeyState::Expired, Some(t)) => format!("Expired {}", crate::clock::day(t)),
        (KeyState::Expired, None) => "Expired".to_string(),
        (KeyState::Usable, Some(t)) if !k.usable_at(glib::real_time() / 1_000_000) => format!("Expired {}", crate::clock::day(t)),
        (KeyState::Usable, Some(t)) => format!("Expires {}", crate::clock::day(t)),
        (KeyState::Usable, None) => "No expiry".to_string(),
    };
    format!("{} · Created {} · {use_line}", k.algorithm, crate::clock::day(k.created))
}

/// The Signing key row's subtitle, as markup.
fn key_summary(keys: &[OwnKey], fingerprint: Option<&str>) -> String {
    let Some(f) = fingerprint else { return "None".into() };
    let id = crate::viewer::short_key(f);
    match keys.iter().find(|k| k.fingerprint.eq_ignore_ascii_case(f)) {
        Some(k) => glib::markup_escape_text(&format!("{}\n{}\n{id}", k.user_id, key_details(k))).to_string(),
        None => format!("Missing key · {id}"),
    }
}

/// A dialog listing None and the usable secret keys, those with `address`
/// first, plus `current` when it is not usable; choosing one closes it.
fn key_picker(parent: &impl IsA<gtk::Widget>, keys: &[OwnKey], current: Option<&str>, address: Option<&str>, pick: impl Fn(Option<String>) + 'static) {
    let now = glib::real_time() / 1_000_000;
    let mut shown: Vec<&OwnKey> =
        keys.iter().filter(|k| k.usable_at(now) || current.is_some_and(|c| k.fingerprint.eq_ignore_ascii_case(c))).collect();
    shown.sort_by_key(|k| salutations_core::crypto::user_id_email(&k.user_id).as_deref() != address);
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    let row = |title: &str, subtitle: &str, on: bool| {
        let r = adw::ActionRow::builder().title(title).subtitle(subtitle).activatable(true).build();
        let check = gtk::Image::from_icon_name("object-select-symbolic");
        // Kept in place when hidden, so the titles line up.
        check.set_opacity(if on { 1.0 } else { 0.0 });
        r.add_prefix(&check);
        list.append(&r);
    };
    row("None", "Signing, encryption, and key sharing off", current.is_none());
    let mut choices: Vec<Option<String>> = vec![None];
    for k in &shown {
        let on = current.is_some_and(|c| k.fingerprint.eq_ignore_ascii_case(c));
        let subtitle = format!("{}\n{}", key_details(k), crate::viewer::short_key(&k.fingerprint));
        row(&glib::markup_escape_text(&k.user_id), &glib::markup_escape_text(&subtitle), on);
        choices.push(Some(k.fingerprint.clone()));
    }
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    column.append(&list);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&gtk::ScrolledWindow::builder().child(&column).propagate_natural_height(true).build()));
    let dialog = adw::Dialog::builder().title("Signing key").content_width(480).child(&view).build();
    let d = dialog.clone();
    list.connect_row_activated(move |_, r| {
        if let Some(choice) = choices.get(r.index() as usize) {
            pick(choice.clone());
        }
        d.close();
    });
    dialog.present(Some(parent));
}

/// The account's OpenPGP key, when it encrypts automatically, and how its
/// public key is shared.
fn encryption_group(account: &Account) -> adw::PreferencesGroup {
    use salutations_core::AttachKey;
    let prefs = Settings::get().compose_for(&account.uid);
    let uid = account.uid.clone();
    let group = adw::PreferencesGroup::builder().title("Encryption").build();
    let key = adw::ActionRow::builder().title("Signing key").subtitle("None").build();
    let select = gtk::Button::builder().label("Select key…").valign(gtk::Align::Center).build();
    key.add_suffix(&select);
    key.set_activatable_widget(Some(&select));
    group.add(&key);
    let encrypt_new = adw::SwitchRow::builder()
        .title("Encrypt new messages automatically")
        .active(prefs.encrypt_new)
        .build();
    group.add(&encrypt_new);
    let encrypt_replies = adw::SwitchRow::builder()
        .title("Encrypt replies to encrypted messages")
        .active(prefs.encrypt_replies)
        // Replies are encrypted anyway while new messages are.
        .visible(!prefs.encrypt_new)
        .build();
    group.add(&encrypt_replies);
    let autocrypt = adw::SwitchRow::builder()
        .title("Include public key in messages")
        .subtitle("via Autocrypt")
        .active(prefs.autocrypt)
        .build();
    group.add(&autocrypt);
    let attach = adw::ComboRow::builder()
        .title("Also include as an attachment")
        .subtitle("Supports older clients")
        .model(&gtk::StringList::new(&["Always", "When signed", "Never"]))
        .selected(match prefs.attach_key {
            AttachKey::Always => 0,
            AttachKey::WhenProtected => 1,
            AttachKey::Never => 2,
        })
        .visible(prefs.autocrypt)
        .build();
    // Styled as a child of the switch above.
    attach.add_css_class("preset-custom");
    group.add(&attach);
    let warn = adw::ComboRow::builder()
        .title("Warn before key expiry")
        .model(&gtk::StringList::new(&WARN_DAYS.iter().map(|(_, l)| *l).collect::<Vec<_>>()))
        .selected(WARN_DAYS.iter().position(|(d, _)| *d == prefs.expiry_warning_days).unwrap_or(3) as u32)
        .build();
    group.add(&warn);
    {
        let uid = uid.clone();
        warn.connect_selected_notify(move |row| {
            let days = WARN_DAYS.get(row.selected() as usize).map_or(0, |(d, _)| *d);
            save_compose(&uid, |p| p.expiry_warning_days = days);
        });
    }
    let quiet = adw::ActionRow::builder().visible(false).build();
    let turn_on = gtk::Button::builder().label("Turn on").valign(gtk::Align::Center).build();
    quiet.add_suffix(&turn_on);
    group.add(&quiet);
    // The keys are listed by gpg, so the rows fill in once it answers.
    let keys: Rc<RefCell<Vec<OwnKey>>> = Rc::default();
    let show_quiet = {
        let (quiet, uid, keys) = (quiet.clone(), uid.clone(), keys.clone());
        Rc::new(move |fingerprint: Option<&str>| {
            let prefs = Settings::get().compose_for(&uid);
            let keys = keys.borrow();
            let until = |f: &str| keys.iter().find(|k| k.fingerprint.eq_ignore_ascii_case(f)).and_then(|k| k.usable_until);
            let off = fingerprint.filter(|f| until(f).is_some_and(|t| prefs.quiets(f, t)));
            quiet.set_visible(off.is_some());
            if let Some(f) = off {
                quiet.set_title(&format!("Reminders off for {}", crate::viewer::short_key(f)));
            }
        })
    };
    {
        let (uid, quiet) = (uid.clone(), quiet.clone());
        turn_on.connect_clicked(move |_| {
            save_compose(&uid, |p| p.quiet_expiries.clear());
            quiet.set_visible(false);
        });
    }
    let dependents: Vec<gtk::Widget> = vec![
        encrypt_new.clone().upcast(),
        encrypt_replies.clone().upcast(),
        autocrypt.clone().upcast(),
        attach.clone().upcast(),
        warn.clone().upcast(),
    ];
    let has_key = prefs.signing_key.is_some();
    for d in &dependents {
        d.set_sensitive(has_key);
    }

    let chosen = Rc::new(RefCell::new(prefs.signing_key.clone()));
    {
        let (key, keys, chosen, show_quiet) = (key.downgrade(), keys.clone(), chosen.clone(), show_quiet.clone());
        glib::spawn_future_local(async move {
            let listed = gio::spawn_blocking(salutations_core::crypto::list_own_keys_sync)
                .await
                .unwrap_or_else(|_| Err("gpg failed".into()));
            let Some(key) = key.upgrade() else { return };
            match listed {
                Ok(listed) => {
                    *keys.borrow_mut() = listed;
                    key.set_subtitle(&key_summary(&keys.borrow(), chosen.borrow().as_deref()));
                    show_quiet(chosen.borrow().as_deref());
                }
                // Without gpg's reason a failed listing looks like a missing key.
                Err(why) => key.set_subtitle(&format!("Cannot list keys: {}", glib::markup_escape_text(&why))),
            }
        });
    }
    {
        let (row, address) = (key.clone(), account.address.clone());
        let (uid, deps) = (uid.clone(), dependents.clone());
        select.connect_clicked(move |button| {
            let (listed, current) = (keys.borrow().clone(), chosen.borrow().clone());
            let (row, keys, chosen, uid, deps) = (row.clone(), keys.clone(), chosen.clone(), uid.clone(), deps.clone());
            let show_quiet = show_quiet.clone();
            let pick = move |fingerprint: Option<String>| {
                for d in &deps {
                    d.set_sensitive(fingerprint.is_some());
                }
                row.set_subtitle(&key_summary(&keys.borrow(), fingerprint.as_deref()));
                show_quiet(fingerprint.as_deref());
                save_compose(&uid, |p| p.signing_key = fingerprint.clone());
                *chosen.borrow_mut() = fingerprint;
            };
            key_picker(button, &listed, current.as_deref(), address.as_deref(), pick);
        });
    }
    {
        let (uid, replies) = (uid.clone(), encrypt_replies.clone());
        encrypt_new.connect_active_notify(move |row| {
            let on = row.is_active();
            save_compose(&uid, |p| p.encrypt_new = on);
            replies.set_visible(!on);
        });
    }
    {
        let uid = uid.clone();
        encrypt_replies.connect_active_notify(move |row| {
            let on = row.is_active();
            save_compose(&uid, |p| p.encrypt_replies = on);
        });
    }
    {
        let (uid, attach) = (uid.clone(), attach.clone());
        autocrypt.connect_active_notify(move |row| {
            let on = row.is_active();
            attach.set_visible(on);
            save_compose(&uid, |p| p.autocrypt = on);
        });
    }
    attach.connect_selected_notify(move |row| {
        let v = match row.selected() {
            0 => AttachKey::Always,
            1 => AttachKey::WhenProtected,
            _ => AttachKey::Never,
        };
        save_compose(&uid, |p| p.attach_key = v);
    });
    group
}

/// Changes the account's Salutations-kept sync settings and saves them.
fn update_sync(uid: &str, on_change: &AccountChanged, f: impl FnOnce(&mut salutations_core::SyncPrefs)) {
    let mut st = Settings::get();
    f(st.sync.entry(uid.to_string()).or_default());
    if let Err(e) = st.save() {
        glib::g_warning!("salutations", "Could not save settings: {}", e);
        return;
    }
    on_change(uid, AccountChange::Sync);
}

/// How often to check, push, sound, and what to keep offline.
fn receiving_group(registry: &SourceRegistry, entry: AccountEntry, title: &str, on_account: AccountChanged) -> adw::PreferencesGroup {
    let current = offline::read(registry, &entry.account).unwrap_or(offline::DEFAULT);
    let current_refresh = offline::read_refresh(registry, &entry.account).unwrap_or(offline::DEFAULT_REFRESH);
    let group = adw::PreferencesGroup::builder().title(glib::markup_escape_text(title)).build();
    let check = Rc::new(PresetRow::new(
        "Check for new mail",
        None,
        &Refresh::PRESETS,
        Refresh::label,
        current_refresh,
        "Minutes",
        match current_refresh {
            Refresh::Minutes(m) => Some(m as f64),
            Refresh::Never => None,
        },
        (1.0, 1440.0),
    ));
    check.add_to(&group);
    {
        let (registry, account, on_change) = (registry.clone(), entry.account.clone(), on_account.clone());
        check.connect(
            |n| Refresh::Minutes(n as u32),
            move |r| match offline::write_refresh(&registry, &account, r) {
                Ok(()) => on_change(&account.uid, AccountChange::Refresh),
                Err(e) => glib::g_warning!("salutations", "Cannot save the check interval: {}", e),
            },
        );
    }
    let prefs = Settings::get().sync_for(&entry.account.uid);
    let mut metered_checks = vec![None];
    metered_checks.extend(Refresh::PRESETS.iter().map(|r| Some(*r)));
    let metered_check = Rc::new(PresetRow::new(
        "On metered connections",
        None,
        &metered_checks,
        |r: Option<Refresh>| r.map_or_else(|| "Same as above".into(), Refresh::label),
        prefs.metered_refresh,
        "Minutes",
        // Custom starts from the interval above.
        match prefs.metered_refresh.unwrap_or(current_refresh) {
            Refresh::Minutes(m) => Some(m as f64),
            Refresh::Never => None,
        },
        (1.0, 1440.0),
    ));
    metered_check.nested().add_to(&group);
    {
        let (uid, on_change) = (entry.account.uid.clone(), on_account.clone());
        metered_check.connect(
            |n| Some(Refresh::Minutes(n as u32)),
            move |r| update_sync(&uid, &on_change, |p| p.metered_refresh = r),
        );
    }
    let pause = adw::SwitchRow::builder().title("Pause in power save mode").active(prefs.pause_power_save).build();
    pause.add_css_class("preset-custom");
    group.add(&pause);
    {
        let (uid, on_change) = (entry.account.uid.clone(), on_account.clone());
        pause.connect_active_notify(move |row| {
            let on = row.is_active();
            update_sync(&uid, &on_change, |p| p.pause_power_save = on);
        });
    }

    let push = adw::SwitchRow::builder()
        .title("Receive server push messages")
        .active(offline::read_push(registry, &entry.account))
        .build();
    group.add(&push);
    {
        let (registry, account, on_change) = (registry.clone(), entry.account.clone(), on_account.clone());
        push.connect_active_notify(move |row| {
            if !row.is_sensitive() {
                return;
            }
            match offline::write_push(&registry, &account, row.is_active()) {
                Ok(()) => on_change(&account.uid, AccountChange::Push),
                Err(e) => glib::g_warning!("salutations", "Cannot save the push setting: {}", e),
            }
        });
    }
    // Greyed out when the server answers that it cannot push.
    if let Some((host, port, tls)) = offline::server(registry, &entry.account) {
        let row = push.downgrade();
        glib::spawn_future_local(async move {
            if salutations_core::push::supported(&host, port, tls).await == Some(false)
                && let Some(row) = row.upgrade()
            {
                row.set_sensitive(false);
                row.set_active(false);
                row.set_subtitle("Not supported by the server");
            }
        });
    }
    let sound = adw::SwitchRow::builder()
        .title("Notification sound")
        .active(!Settings::get().silent_accounts.contains(&entry.account.uid))
        .build();
    group.add(&sound);
    {
        let uid = entry.account.uid.clone();
        sound.connect_active_notify(move |row| {
            let mut st = Settings::get();
            st.silent_accounts.retain(|u| *u != uid);
            if !row.is_active() {
                st.silent_accounts.push(uid.clone());
            }
            if let Err(e) = st.save() {
                glib::g_warning!("salutations", "Could not save settings: {}", e);
            }
        });
    }

    // A window set elsewhere in months or years has no exact number of
    // days; it is listed as an entry of its own.
    let mut windows = AgeWindow::PRESETS.to_vec();
    if !windows.contains(&current.window) && window_days(current.window).is_none() {
        windows.insert(windows.len() - 1, current.window);
    }
    let mut downloads: Vec<Download> = windows.iter().map(|w| Download::Within(*w)).collect();
    downloads.push(Download::Never);
    let current_download = if prefs.never_download { Download::Never } else { Download::Within(current.window) };
    // Custom goes before All Time and Never.
    let custom_at = downloads.len() - 2;
    let age = Rc::new(PresetRow::with_custom_at(
        "Download from",
        None,
        &downloads,
        Download::label,
        current_download,
        "Days",
        window_days(current.window),
        (1.0, 3650.0),
        custom_at,
    ));
    age.add_to(&group);
    let mut metered_downloads = vec![None];
    metered_downloads.extend(downloads.iter().map(|d| Some(*d)));
    let metered_window = match prefs.metered_download {
        Some(Download::Within(w)) => window_days(w),
        _ => window_days(current.window),
    };
    let metered_age = Rc::new(PresetRow::with_custom_at(
        "On metered connections",
        None,
        &metered_downloads,
        |d: Option<Download>| d.map_or_else(|| "Same as above".into(), Download::label),
        prefs.metered_download,
        "Days",
        metered_window,
        (1.0, 3650.0),
        custom_at + 1,
    ));
    metered_age.nested().add_to(&group);
    {
        let (uid, on_change) = (entry.account.uid.clone(), on_account.clone());
        metered_age.clone().connect(
            |n| Some(Download::Within(AgeWindow::Last(TimeUnit::Days, n as i32))),
            move |d| update_sync(&uid, &on_change, |p| p.metered_download = d),
        );
    }
    // The metered row offers nothing wider than the row above; narrowing
    // that one narrows a wider metered choice to match.
    let constrain = {
        let (metered_age, downloads) = (metered_age.clone(), downloads.clone());
        let (uid, on_change) = (entry.account.uid.clone(), on_account.clone());
        Rc::new(move |normal: Download| {
            let Ok(now) = glib::DateTime::now_utc() else { return };
            let limit = normal.reach(&now);
            let mut list = vec![None];
            list.extend(downloads.iter().filter(|d| d.reach(&now) <= limit).map(|d| Some(*d)));
            // Custom goes before All Time, or before Never when All Time is
            // too wide; there is no Custom when only Never fits.
            let custom_at = (limit > 0)
                .then(|| {
                    list.iter()
                        .position(|d| *d == Some(Download::Within(AgeWindow::AllTime)))
                        .or_else(|| list.iter().position(|d| *d == Some(Download::Never)))
                })
                .flatten();
            let max_days = match normal {
                Download::Within(AgeWindow::AllTime) => 3650.0,
                _ => (limit / 86_400).clamp(1, 3650) as f64,
            };
            let current = Settings::get().sync_for(&uid).metered_download;
            let new = match current {
                Some(d) if d.reach(&now) > limit => Some(normal),
                c => c,
            };
            let days = match new {
                Some(Download::Within(w)) => window_days(w),
                _ => None,
            };
            metered_age.reset(&list, custom_at, new, days, max_days);
            if new != current {
                update_sync(&uid, &on_change, |p| p.metered_download = new);
            }
        })
    };
    constrain(current_download);
    let scope = adw::ComboRow::builder()
        .title("Download messages in")
        .model(&gtk::StringList::new(&["All folders", "Specific folders"]))
        .selected(if current.all_folders { 0 } else { 1 })
        .build();
    group.add(&scope);

    let save = {
        let registry = registry.clone();
        let account = entry.account.clone();
        let scope = scope.clone();
        let age = age.clone();
        let on_account = on_account.clone();
        Rc::new(move || {
            let download = age.value(&|n| Download::Within(AgeWindow::Last(TimeUnit::Days, n as i32)));
            // Never keeps the window in use for when it is set again.
            let window = match download {
                Download::Within(w) => w,
                Download::Never => offline::read(&registry, &account).map_or(offline::DEFAULT.window, |s| s.window),
            };
            let never = download == Download::Never;
            let mut st = Settings::get();
            if st.sync_for(&account.uid).never_download != never {
                st.sync.entry(account.uid.clone()).or_default().never_download = never;
                if let Err(e) = st.save() {
                    glib::g_warning!("salutations", "Could not save settings: {}", e);
                }
            }
            let sync = OfflineSync { all_folders: scope.selected() == 0, window };
            if let Err(e) = offline::write(&registry, &account, &sync) {
                glib::g_warning!("salutations", "Cannot save offline settings: {}", e);
                return;
            }
            on_account(&account.uid, AccountChange::Offline);
        })
    };
    let s = save.clone();
    scope.connect_selected_notify(move |_| s());
    age.connect(
        |n| Download::Within(AgeWindow::Last(TimeUnit::Days, n as i32)),
        move |d| {
            save();
            constrain(d);
        },
    );

    group
}

/// The keyservers, in lookup order, each editable in place with buttons to
/// move it up or down and remove it, and a row to add one. Collapsed, the
/// row lists them.
fn keyservers_row() -> adw::ExpanderRow {
    let expander = adw::ExpanderRow::builder().title("Keyservers").build();
    let add = adw::EntryRow::builder().title("Add a keyserver").show_apply_button(true).build();
    let rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::default();
    let refill: Refill = Rc::default();
    // Saves `list` and rebuilds the rows, after the handler that changed it
    // returns: removing a row from inside its handler is unsafe.
    let store = {
        let refill = refill.clone();
        Rc::new(move |list: Vec<String>| {
            let mut settings = Settings::get();
            settings.keyservers = list;
            if let Err(e) = settings.save() {
                glib::g_warning!("salutations", "Could not save settings: {}", e);
            }
            let f = refill.borrow().clone();
            if let Some(f) = f {
                glib::idle_add_local_once(move || f());
            }
        })
    };
    let fill = {
        let (expander, add, rows, store) = (expander.clone(), add.clone(), rows.clone(), store.clone());
        Rc::new(move || {
            for r in rows.borrow_mut().drain(..) {
                expander.remove(&r);
            }
            if add.parent().is_some() {
                expander.remove(&add);
            }
            let list = Settings::get().keyservers;
            let labels: Vec<&str> = list.iter().map(|k| crypto::keyserver_label(k)).collect();
            expander.set_subtitle(&if labels.is_empty() { "None, WKD only".to_string() } else { glib::markup_escape_text(&labels.join(", ")).to_string() });
            for (i, server) in list.iter().enumerate() {
                let row = adw::EntryRow::builder().text(server).show_apply_button(true).build();
                let button = |icon: &str, tip: &str, sensitive: bool| {
                    gtk::Button::builder()
                        .icon_name(icon)
                        .tooltip_text(tip)
                        .sensitive(sensitive)
                        .valign(gtk::Align::Center)
                        .css_classes(["flat"])
                        .build()
                };
                let up = button("go-up-symbolic", "Move up", i > 0);
                let down = button("go-down-symbolic", "Move down", i + 1 < list.len());
                let remove = button("edit-delete-symbolic", "Remove", true);
                let changed = |change: fn(&mut Vec<String>, usize)| {
                    let (list, store) = (list.clone(), store.clone());
                    move |_: &gtk::Button| {
                        let mut list = list.clone();
                        change(&mut list, i);
                        store(list);
                    }
                };
                up.connect_clicked(changed(|l, i| l.swap(i - 1, i)));
                down.connect_clicked(changed(|l, i| l.swap(i, i + 1)));
                remove.connect_clicked(changed(|l, i| {
                    l.remove(i);
                }));
                {
                    let (list, store) = (list.clone(), store.clone());
                    // Cleared, the server is removed; changed to another in
                    // the list, the copy goes.
                    row.connect_apply(move |row| {
                        let mut list = list.clone();
                        match crypto::keyserver_address(&row.text()) {
                            Some(new) if !list.iter().enumerate().any(|(j, k)| j != i && *k == new) => list[i] = new,
                            _ => {
                                list.remove(i);
                            }
                        }
                        store(list);
                    });
                }
                for b in [&up, &down, &remove] {
                    row.add_suffix(b);
                }
                expander.add_row(&row);
                rows.borrow_mut().push(row.upcast());
            }
            expander.add_row(&add);
        })
    };
    *refill.borrow_mut() = Some(fill.clone());
    fill();
    add.connect_apply(move |row| {
        let Some(new) = crypto::keyserver_address(&row.text()) else { return };
        let mut list = Settings::get().keyservers;
        if !list.contains(&new) {
            list.push(new);
        }
        row.set_text("");
        store(list);
    });
    expander
}

/// Senders and domains whose remote content is always shown, each with a
/// remove button, and Remove All, which also forgets the messages allowed
/// one at a time.
fn remote_allowed_row() -> adw::ExpanderRow {
    let expander = adw::ExpanderRow::builder().title("Remote content allowed for").build();
    let rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::default();
    let refill: Refill = Rc::default();
    let fill = {
        let (expander, rows, refill) = (expander.clone(), rows.clone(), refill.clone());
        Rc::new(move || {
            for r in rows.borrow_mut().drain(..) {
                expander.remove(&r);
            }
            let settings = Settings::get();
            let mut entries: Vec<(String, bool)> = settings.remote_domains.iter().map(|d| (d.clone(), true)).collect();
            entries.extend(settings.remote_senders.iter().map(|e| (e.clone(), false)));
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let count = |n: usize, one: &str, many: &str| match n {
                0 => None,
                1 => Some(format!("1 {one}")),
                n => Some(format!("{n} {many}")),
            };
            let parts: Vec<String> = [
                count(settings.remote_senders.len(), "sender", "senders"),
                count(settings.remote_domains.len(), "domain", "domains"),
            ]
            .into_iter()
            .flatten()
            .collect();
            expander.set_subtitle(&if parts.is_empty() { "No senders or domains".to_string() } else { parts.join(", ") });
            for (value, domain) in entries {
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&value))
                    .subtitle(if domain { "Domain" } else { "Sender" })
                    .build();
                let remove = gtk::Button::builder()
                    .icon_name("edit-delete-symbolic")
                    .tooltip_text("Remove")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let refill = refill.clone();
                remove.connect_clicked(move |_| {
                    let mut settings = Settings::get();
                    if domain {
                        settings.remote_domains.retain(|d| *d != value);
                    } else {
                        settings.remote_senders.retain(|e| *e != value);
                    }
                    if let Err(e) = settings.save() {
                        glib::g_warning!("salutations", "Could not save settings: {}", e);
                    }
                    let f = refill.borrow().clone();
                    // Removing the row from inside its handler is unsafe.
                    if let Some(f) = f {
                        glib::idle_add_local_once(move || f());
                    }
                });
                row.add_suffix(&remove);
                expander.add_row(&row);
                rows.borrow_mut().push(row.upcast());
            }
        })
    };
    let all = gtk::Button::builder()
        .label("Remove all")
        .valign(gtk::Align::Center)
        .css_classes(["flat", "destructive-action"])
        .build();
    {
        let fill = fill.clone();
        all.connect_clicked(move |button| {
            let dialog = adw::AlertDialog::new(
                Some("Remove all?"),
                Some("Remote content will be blocked again for every sender, domain, and message."),
            );
            dialog.add_responses(&[("cancel", "_Cancel"), ("remove", "_Remove all")]);
            dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
            dialog.set_close_response("cancel");
            let fill = fill.clone();
            dialog.connect_response(Some("remove"), move |_, _| {
                let mut settings = Settings::get();
                settings.remote_domains.clear();
                settings.remote_senders.clear();
                if let Err(e) = settings.save() {
                    glib::g_warning!("salutations", "Could not save settings: {}", e);
                }
                salutations_core::allowed::clear();
                fill();
            });
            dialog.present(Some(button));
        });
    }
    expander.add_suffix(&all);
    *refill.borrow_mut() = Some(fill.clone());
    fill();
    expander
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heights() {
        assert_eq!(dialog_height(600), 600);
        assert_eq!(dialog_height(685), 685);
        assert_eq!(dialog_height(700), 685);
        assert_eq!(dialog_height(720), 685);
        assert_eq!(dialog_height(800), 760);
    }

    /// Needs a display. Settings go to a temporary folder.
    #[test]
    #[ignore]
    fn keyserver_list_edits() {
        let dir = std::env::temp_dir().join(format!("salutations-keyservers-{}", std::process::id()));
        // SAFETY: set before any thread reads the environment.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
        gtk::init().expect("a display");
        assert!(salutations_core::settings::path().starts_with(&dir));
        let settle = || while glib::MainContext::default().iteration(false) {};
        let row = keyservers_row();
        let window = gtk::Window::new();
        let list = gtk::ListBox::new();
        list.append(&row);
        window.set_child(Some(&list));
        window.present();
        row.set_expanded(true);
        settle();
        let servers = || Settings::get().keyservers;
        assert_eq!(servers(), vec!["hkps://keys.openpgp.org", "hkps://keys.mailvelope.com"]);
        assert_eq!(row.subtitle(), "keys.openpgp.org, keys.mailvelope.com");
        // Widgets of a type under `w`, in order.
        fn under<T: IsA<gtk::Widget>>(w: &gtk::Widget, out: &mut Vec<T>) {
            let mut c = w.first_child();
            while let Some(child) = c {
                c = child.next_sibling();
                match child.clone().downcast::<T>() {
                    Ok(t) => out.push(t),
                    Err(child) => under(&child, out),
                }
            }
        }
        let entries = || {
            let mut out: Vec<adw::EntryRow> = Vec::new();
            under(row.upcast_ref(), &mut out);
            out
        };
        // Up, down, and remove.
        let buttons = |e: &adw::EntryRow| {
            let mut out: Vec<gtk::Button> = Vec::new();
            under(e.upcast_ref(), &mut out);
            out.retain(|b| b.icon_name().is_some_and(|i| i.starts_with("go-") || i.starts_with("edit-delete")));
            out
        };
        let rows = entries();
        assert_eq!(rows.len(), 3, "two servers and the add row");
        let first = buttons(&rows[0]);
        assert_eq!(first.len(), 3);
        assert!(!first[0].is_sensitive() && first[1].is_sensitive(), "the first cannot move up");
        // Down on the first swaps them.
        first[1].emit_clicked();
        settle();
        assert_eq!(servers(), vec!["hkps://keys.mailvelope.com", "hkps://keys.openpgp.org"]);
        // Added without a scheme: hkps.
        let rows = entries();
        rows[2].set_text("keyserver.ubuntu.com");
        rows[2].emit_by_name::<()>("apply", &[]);
        settle();
        assert_eq!(servers()[2], "hkps://keyserver.ubuntu.com");
        assert_eq!(row.subtitle(), "keys.mailvelope.com, keys.openpgp.org, keyserver.ubuntu.com");
        // Edited to a copy of another: the copy goes.
        let rows = entries();
        rows[2].set_text("keys.openpgp.org");
        rows[2].emit_by_name::<()>("apply", &[]);
        settle();
        assert_eq!(servers(), vec!["hkps://keys.mailvelope.com", "hkps://keys.openpgp.org"]);
        // Removed, all of them: WKD only.
        for _ in 0..2 {
            buttons(&entries()[0])[2].emit_clicked();
            settle();
        }
        assert!(servers().is_empty());
        assert_eq!(row.subtitle(), "None, WKD only");
        window.close();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
