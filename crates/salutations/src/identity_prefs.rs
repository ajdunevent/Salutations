//! An account's From identities in Preferences: the list, and a page for
//! each with its name, address, signature, and signing key.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use salutations_core::compose::{self, Format};
use salutations_core::crypto::OwnKey;
use salutations_core::{Account, Address, AttachKey, Crypto, Follow, IdentityPrefs, Settings, Signature};

use crate::preferences::{key_picker, key_summary, save_compose, KeyChoice, FORMATS, WARN_DAYS};

const PLAIN_NOTE: &str = "For Markdown and plain text messages";
const RICH_NOTE: &str = "For rich text messages. If it is left blank, the plain text signature is used.";

/// Which identity a page is for.
#[derive(Clone)]
enum Which {
    /// The account's own, whose address comes from Online Accounts.
    Own,
    /// Another, by lowercased address.
    Alias(String),
    /// Not saved yet: following the default, or a copy of the identity
    /// given (None: the account's own).
    New,
    Copy(Option<String>),
}

impl Which {
    fn alias(&self) -> Option<&str> {
        match self {
            Which::Alias(a) => Some(a),
            _ => None,
        }
    }
}

const TITLE: &str = "Identities";

/// Default identity in a group of its own (with two or more, as Default
/// account), then one row per identity and Add identity. Rebuilt whenever
/// they are shown again, so they follow the pages. The title goes on the
/// first group shown.
pub(crate) fn groups(dialog: &adw::PreferencesDialog, account: &Account) -> Vec<adw::PreferencesGroup> {
    let defaults = adw::PreferencesGroup::new();
    let group = adw::PreferencesGroup::new();
    let rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::default();
    let dialog = dialog.downgrade();
    let fill: Rc<dyn Fn()> = {
        let (defaults, group, account, rows) = (defaults.clone(), group.clone(), account.clone(), rows.clone());
        Rc::new(move || {
            for r in rows.borrow_mut().drain(..) {
                if let Some(g) = r.ancestor(adw::PreferencesGroup::static_type()).and_downcast::<adw::PreferencesGroup>() {
                    g.remove(&r);
                }
            }
            let prefs = Settings::get().compose_for(&account.uid);
            let mut list: Vec<(Which, Address)> = vec![(Which::Own, account.sender())];
            list.extend(account.aliases().into_iter().map(|a| (Which::Alias(a.email.to_ascii_lowercase()), a)));
            let several = list.len() > 1;
            defaults.set_visible(several);
            let (titled, plain) = if several { (&defaults, &group) } else { (&group, &defaults) };
            titled.set_title(TITLE);
            plain.set_title("");
            if several {
                let names: Vec<String> = list.iter().map(|(_, a)| a.email.clone()).collect();
                let default = adw::ComboRow::builder()
                    .title("Default identity")
                    .subtitle("Used for new messages")
                    .model(&gtk::StringList::new(&names.iter().map(String::as_str).collect::<Vec<_>>()))
                    .selected(list.iter().position(|(w, _)| prefs.is_default(w.alias())).unwrap_or(0) as u32)
                    .build();
                let (uid, aliases) = (account.uid.clone(), list.iter().map(|(w, _)| w.alias().map(str::to_string)).collect::<Vec<_>>());
                default.connect_selected_notify(move |row| {
                    if let Some(alias) = aliases.get(row.selected() as usize) {
                        save_compose(&uid, |p| p.set_default(alias.as_deref()));
                    }
                });
                defaults.add(&default);
                rows.borrow_mut().push(default.upcast());
            }
            for (which, address) in list {
                let (title, subtitle) = match address.name.as_deref().filter(|n| !n.trim().is_empty()) {
                    Some(n) => (n.to_string(), address.email.clone()),
                    None => (address.email.clone(), String::new()),
                };
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&title))
                    .subtitle(glib::markup_escape_text(&subtitle))
                    .activatable(true)
                    .build();
                row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                let (dialog, account) = (dialog.clone(), account.clone());
                row.connect_activated(move |_| {
                    if let Some(d) = dialog.upgrade() {
                        d.push_subpage(&page(&d, &account, which.clone()));
                    }
                });
                group.add(&row);
                rows.borrow_mut().push(row.upcast());
            }
            let add = adw::ButtonRow::builder().title("_Add identity").use_underline(true).start_icon_name("list-add-symbolic").build();
            let (dialog, account) = (dialog.clone(), account.clone());
            add.connect_activated(move |_| {
                if let Some(d) = dialog.upgrade() {
                    d.push_subpage(&add_page(&d, &account));
                }
            });
            group.add(&add);
            rows.borrow_mut().push(add.upcast());
        })
    };
    fill();
    // Coming back from an identity's page.
    group.connect_map(move |_| fill());
    vec![defaults, group]
}

/// The other identities' addresses, lowercased, and the account's own.
fn taken(account: &Account, except: Option<&str>) -> Vec<String> {
    let mut all: Vec<String> = account.address().into_iter().collect();
    all.extend(account.aliases().into_iter().map(|a| a.email.to_ascii_lowercase()).filter(|a| Some(a.as_str()) != except));
    all
}

/// One address typed into an entry, when it parses and is not `taken`.
fn typed_address(text: &str, taken: &[String]) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.contains(',') || text.contains('<') {
        return None;
    }
    let parsed = compose::parse_addresses(text).ok()?;
    let [one] = parsed.as_slice() else { return None };
    let email = one.email.trim().to_string();
    (email.contains('@') && !taken.contains(&email.to_ascii_lowercase())).then_some(email)
}

/// Add identity: a new one, or a copy of one of the account's.
fn add_page(dialog: &adw::PreferencesDialog, account: &Account) -> adw::NavigationPage {
    let content = adw::PreferencesPage::new();
    let dialog = dialog.downgrade();
    let row = |title: &str, subtitle: &str, which: Which| {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(title))
            .subtitle(glib::markup_escape_text(subtitle))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let (dialog, account) = (dialog.clone(), account.clone());
        row.connect_activated(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.push_subpage(&page(&d, &account, which.clone()));
            }
        });
        row
    };
    let fresh = adw::PreferencesGroup::new();
    fresh.add(&row("New identity", "Start from a blank slate", Which::New));
    content.add(&fresh);
    let copies = adw::PreferencesGroup::builder()
        .title("Copy an identity")
        .description("Everything but the address is copied")
        .build();
    let list = std::iter::once((None, account.sender())).chain(account.aliases().into_iter().map(|a| (Some(a.email.to_ascii_lowercase()), a)));
    for (alias, a) in list {
        let name = a.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| a.email.clone());
        copies.add(&row(&name, &a.email, Which::Copy(alias)));
    }
    content.add(&copies);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&content));
    adw::NavigationPage::builder().title("Add identity").child(&view).build()
}

fn page(dialog: &adw::PreferencesDialog, account: &Account, which: Which) -> adw::NavigationPage {
    let prefs = Settings::get().compose_for(&account.uid);
    let uid = account.uid.clone();
    let alias = which.alias().map(str::to_string);
    let is_new = matches!(which, Which::New | Which::Copy(_));
    let is_default = !is_new && prefs.is_default(alias.as_deref());
    let current = match &which {
        Which::New => None,
        // Its name; the address must be a new one.
        Which::Copy(source) => {
            account.identity_address(source.as_deref()).map(|a| Address { name: a.name, email: String::new() })
        }
        _ => account.identity_address(alias.as_deref()),
    };
    let draft = Rc::new(RefCell::new(match &which {
        Which::New => IdentityPrefs::default(),
        // The default follows nothing, so a copy of it gets its values.
        Which::Copy(source) if prefs.is_default(source.as_deref()) => {
            let id = prefs.identity(source.as_deref());
            IdentityPrefs { format: Follow::Own(id.format), signature: Follow::Own(id.signature), crypto: Follow::Own(id.crypto) }
        }
        Which::Copy(source) => prefs.entry(source.as_deref()),
        _ => prefs.entry(alias.as_deref()),
    }));
    // The address the page's values are saved under, once it has one.
    let address: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(alias.clone()));
    let commit: Rc<dyn Fn()> = {
        let (uid, draft, address, own) = (uid.clone(), draft.clone(), address.clone(), matches!(which, Which::Own));
        Rc::new(move || {
            if is_new {
                return;
            }
            let key = if own { None } else { address.borrow().clone() };
            let value = draft.borrow().clone();
            save_compose(&uid, |p| p.set_entry(key.as_deref(), value));
        })
    };

    let content = adw::PreferencesPage::new();
    let names = adw::PreferencesGroup::new();
    let name = adw::EntryRow::builder()
        .title("Name")
        .text(current.as_ref().and_then(|a| a.name.clone()).unwrap_or_default())
        .show_apply_button(!is_new)
        .build();
    names.add(&name);
    let address_row = adw::EntryRow::builder()
        .title("Address")
        .text(current.as_ref().map(|a| a.email.clone()).unwrap_or_default())
        .show_apply_button(!is_new)
        .input_purpose(gtk::InputPurpose::Email)
        .build();
    if matches!(which, Which::Own) {
        let row = adw::ActionRow::builder()
            .title("Address")
            .subtitle(glib::markup_escape_text(&address_row.text()))
            .css_classes(["property"])
            .build();
        let lock = gtk::Image::from_icon_name("action-unavailable-symbolic");
        lock.set_tooltip_text(Some("Set in Online Accounts"));
        lock.add_css_class("dim-label");
        row.add_suffix(&lock);
        names.add(&row);
    } else {
        names.add(&address_row);
    }
    content.add(&names);

    if !is_new {
        let (account, which, address) = (account.clone(), which.clone(), address.clone());
        name.connect_apply(move |row| {
            let text = row.text().trim().to_string();
            if text.is_empty() {
                row.add_css_class("error");
                return;
            }
            row.remove_css_class("error");
            match &which {
                Which::Own => account.set_sender_name(&text),
                _ => {
                    let Some(a) = address.borrow().clone() else { return };
                    let mut list = account.aliases();
                    if let Some(x) = list.iter_mut().find(|x| x.email.eq_ignore_ascii_case(&a)) {
                        x.name = Some(text);
                    }
                    account.set_aliases(&list);
                }
            }
        });
    }
    if let (Which::Alias(_), false) = (&which, is_new) {
        let (account, address, uid) = (account.clone(), address.clone(), uid.clone());
        address_row.connect_apply(move |row| {
            let Some(old) = address.borrow().clone() else { return };
            let Some(new) = typed_address(&row.text(), &taken(&account, Some(&old))) else {
                row.add_css_class("error");
                return;
            };
            row.remove_css_class("error");
            let mut list = account.aliases();
            if let Some(x) = list.iter_mut().find(|x| x.email.eq_ignore_ascii_case(&old)) {
                x.email = new.clone();
            }
            account.set_aliases(&list);
            save_compose(&uid, |p| p.rename_alias(&old, &new));
            *address.borrow_mut() = Some(new.to_ascii_lowercase());
        });
    }

    let default_identity = prefs.default();
    let follows = !is_default;

    // Default format: its own, or the default identity's.
    let sending = adw::PreferencesGroup::builder().title("Sending").build();
    let mut format_names: Vec<String> = Vec::new();
    if follows {
        format_names.push("Same as default".to_string());
    }
    format_names.extend(FORMATS.iter().map(|f| f.label().to_string()));
    let format_row = adw::ComboRow::builder()
        .title("Default format")
        .model(&gtk::StringList::new(&format_names.iter().map(String::as_str).collect::<Vec<_>>()))
        .build();
    let offset = usize::from(follows);
    format_row.set_selected(match &draft.borrow().format {
        Follow::Own(f) => (FORMATS.iter().position(|x| x == f).unwrap_or(1) + offset) as u32,
        Follow::Default => 0,
    });
    {
        let (draft, commit) = (draft.clone(), commit.clone());
        format_row.connect_selected_notify(move |row| {
            let i = row.selected() as usize;
            draft.borrow_mut().format =
                if follows && i == 0 { Follow::Default } else { Follow::Own(FORMATS.get(i - offset).copied().unwrap_or_default()) };
            commit();
        });
    }
    sending.add(&format_row);
    content.add(&sending);

    // Signature: its own, or the default identity's, with whether and where
    // it goes.
    let signature = adw::PreferencesGroup::builder().title("Signature").build();
    let follow_signature = adw::SwitchRow::builder()
        .title("Same as default identity")
        .active(follows && draft.borrow().signature == Follow::Default)
        .visible(follows)
        .build();
    signature.add(&follow_signature);
    let shown = match &draft.borrow().signature {
        Follow::Own(s) => s.clone(),
        Follow::Default => default_identity.signature.clone(),
    };
    let sig_state = Rc::new(RefCell::new(shown.clone()));
    let save_sig: Rc<dyn Fn()> = {
        let (draft, commit, sig_state) = (draft.clone(), commit.clone(), sig_state.clone());
        Rc::new(move || {
            draft.borrow_mut().signature = Follow::Own(sig_state.borrow().clone());
            commit();
        })
    };
    let edited: Rc<dyn Fn(Signature)> = {
        let (sig_state, save_sig) = (sig_state.clone(), save_sig.clone());
        Rc::new(move |s: Signature| {
            {
                let mut st = sig_state.borrow_mut();
                st.plain = s.plain;
                st.html = s.html;
            }
            save_sig();
        })
    };
    let rich_first = default_identity.format == Format::Rich;
    let (card, _) = signature_card(&signature, &shown, rich_first, edited);
    card.set_margin_top(12);
    signature.add(&card);
    content.add(&signature);
    let sig_options = adw::PreferencesGroup::new();
    let include = adw::SwitchRow::builder().title("Include signature by default").active(shown.include).build();
    sig_options.add(&include);
    let position = adw::ComboRow::builder()
        .title("Signature position")
        .model(&gtk::StringList::new(&["Below quotes", "Above quotes"]))
        .selected(u32::from(shown.above))
        .build();
    sig_options.add(&position);
    content.add(&sig_options);
    {
        let (sig_state, save_sig) = (sig_state.clone(), save_sig.clone());
        include.connect_active_notify(move |row| {
            sig_state.borrow_mut().include = row.is_active();
            save_sig();
        });
    }
    {
        let (sig_state, save_sig) = (sig_state.clone(), save_sig.clone());
        position.connect_selected_notify(move |row| {
            sig_state.borrow_mut().above = row.selected() == 1;
            save_sig();
        });
    }
    let show_sig = {
        let (card, sig_options) = (card.clone(), sig_options.clone());
        move |own: bool| {
            card.set_visible(own);
            sig_options.set_visible(own);
        }
    };
    show_sig(!follow_signature.is_active());
    {
        let (draft, commit, save_sig) = (draft.clone(), commit.clone(), save_sig.clone());
        follow_signature.connect_active_notify(move |row| {
            let follow = row.is_active();
            show_sig(!follow);
            // Turned off, it starts from what was shown: the default's.
            if follow {
                draft.borrow_mut().signature = Follow::Default;
                commit();
            } else {
                save_sig();
            }
        });
    }

    // Encryption: its own settings, or the default identity's.
    let encryption = adw::PreferencesGroup::builder().title("Encryption").build();
    let follow_crypto = adw::SwitchRow::builder()
        .title("Same as default identity")
        .active(follows && draft.borrow().crypto == Follow::Default)
        .visible(follows)
        .build();
    encryption.add(&follow_crypto);
    let crypto: Crypto = match &draft.borrow().crypto {
        Follow::Own(c) => c.clone(),
        Follow::Default => default_identity.crypto.clone(),
    };
    let crypto_state = Rc::new(RefCell::new(crypto.clone()));
    let save_crypto: Rc<dyn Fn()> = {
        let (draft, commit, crypto_state) = (draft.clone(), commit.clone(), crypto_state.clone());
        Rc::new(move || {
            draft.borrow_mut().crypto = Follow::Own(crypto_state.borrow().clone());
            commit();
        })
    };
    let key_row = adw::ActionRow::builder().title("Signing key").subtitle("None").build();
    let select = gtk::Button::builder().label("Select key…").valign(gtk::Align::Center).build();
    key_row.add_suffix(&select);
    key_row.set_activatable_widget(Some(&select));
    encryption.add(&key_row);
    let encrypt_new = adw::SwitchRow::builder().title("Encrypt new messages automatically").active(crypto.encrypt_new).build();
    encryption.add(&encrypt_new);
    let encrypt_replies = adw::SwitchRow::builder()
        .title("Encrypt replies to encrypted messages")
        .active(crypto.encrypt_replies)
        .build();
    encryption.add(&encrypt_replies);
    let autocrypt = adw::SwitchRow::builder()
        .title("Include public key in messages")
        .subtitle("via Autocrypt")
        .active(crypto.autocrypt)
        .build();
    encryption.add(&autocrypt);
    let attach = adw::ComboRow::builder()
        .title("Also include as an attachment")
        .subtitle("Supports older clients")
        .model(&gtk::StringList::new(&["Always", "When signed", "Never"]))
        .selected(match crypto.attach_key {
            AttachKey::Always => 0,
            AttachKey::WhenProtected => 1,
            AttachKey::Never => 2,
        })
        .build();
    // Styled as a child of the switch above.
    attach.add_css_class("preset-custom");
    encryption.add(&attach);
    let warn = adw::ComboRow::builder()
        .title("Warn before key expiry")
        .model(&gtk::StringList::new(&WARN_DAYS.iter().map(|(_, l)| *l).collect::<Vec<_>>()))
        .selected(WARN_DAYS.iter().position(|(d, _)| *d == crypto.expiry_warning_days).unwrap_or(3) as u32)
        .build();
    encryption.add(&warn);
    let quiet = adw::ActionRow::builder().visible(false).build();
    let turn_on = gtk::Button::builder().label("Turn on").valign(gtk::Align::Center).build();
    quiet.add_suffix(&turn_on);
    encryption.add(&quiet);
    content.add(&encryption);

    let keys: Rc<RefCell<Vec<OwnKey>>> = Rc::default();
    // The rows below the switch, shown while the identity has its own
    // settings; those after the key apply only with a key.
    let own_rows: Vec<gtk::Widget> =
        vec![key_row.clone().upcast(), encrypt_new.clone().upcast(), encrypt_replies.clone().upcast(), autocrypt.clone().upcast(), warn.clone().upcast()];
    let refresh: Rc<dyn Fn()> = {
        let (key_row, keys, crypto_state, follow_crypto, uid) = (key_row.clone(), keys.clone(), crypto_state.clone(), follow_crypto.clone(), uid.clone());
        let (encrypt_new, encrypt_replies, autocrypt, attach, warn, quiet) =
            (encrypt_new.clone(), encrypt_replies.clone(), autocrypt.clone(), attach.clone(), warn.clone(), quiet.clone());
        Rc::new(move || {
            let own = !follow_crypto.is_active();
            let c = crypto_state.borrow().clone();
            for w in &own_rows {
                w.set_visible(own);
            }
            attach.set_visible(own && c.autocrypt);
            // Replies are encrypted anyway while new messages are.
            encrypt_replies.set_visible(own && !c.encrypt_new);
            let has_key = c.signing_key.is_some();
            for w in [encrypt_new.upcast_ref::<gtk::Widget>(), encrypt_replies.upcast_ref(), autocrypt.upcast_ref(), attach.upcast_ref(), warn.upcast_ref()] {
                w.set_sensitive(has_key);
            }
            key_row.set_subtitle(&key_summary(&keys.borrow(), c.signing_key.as_deref()));
            let prefs = Settings::get().compose_for(&uid);
            let keys = keys.borrow();
            let off = c
                .signing_key
                .as_deref()
                .and_then(|f| keys.iter().find(|k| k.fingerprint.eq_ignore_ascii_case(f)))
                .and_then(|k| k.usable_until.filter(|t| prefs.quiets(&k.fingerprint, *t)).map(|_| k.fingerprint.clone()));
            quiet.set_visible(own && off.is_some());
            if let Some(f) = off {
                quiet.set_title(&format!("Reminders off for {}", crate::viewer::short_key(&f)));
            }
        })
    };
    {
        let (key_row, keys, refresh) = (key_row.downgrade(), keys.clone(), refresh.clone());
        glib::spawn_future_local(async move {
            let listed = gio::spawn_blocking(salutations_core::crypto::list_own_keys_sync)
                .await
                .unwrap_or_else(|_| Err("gpg failed".into()));
            let Some(row) = key_row.upgrade() else { return };
            match listed {
                Ok(listed) => {
                    *keys.borrow_mut() = listed;
                    refresh();
                }
                Err(why) => row.set_subtitle(&format!("Cannot list keys: {}", glib::markup_escape_text(&why))),
            }
        });
    }
    refresh();
    {
        let (crypto_state, save_crypto, refresh, keys) = (crypto_state.clone(), save_crypto.clone(), refresh.clone(), keys.clone());
        let address_row = address_row.clone();
        select.connect_clicked(move |button| {
            let listed = keys.borrow().clone();
            let current = KeyChoice::Key(crypto_state.borrow().signing_key.clone());
            let (crypto_state, save_crypto, refresh) = (crypto_state.clone(), save_crypto.clone(), refresh.clone());
            let pick = move |choice: KeyChoice| {
                if let KeyChoice::Key(k) = choice {
                    crypto_state.borrow_mut().signing_key = k;
                }
                save_crypto();
                refresh();
            };
            let typed = address_row.text().trim().to_ascii_lowercase();
            key_picker(button, &listed, current, false, Some(typed.as_str()).filter(|t| !t.is_empty()), pick);
        });
    }
    {
        let set = |f: fn(&mut Crypto, bool)| {
            let (crypto_state, save_crypto, refresh) = (crypto_state.clone(), save_crypto.clone(), refresh.clone());
            move |row: &adw::SwitchRow| {
                f(&mut crypto_state.borrow_mut(), row.is_active());
                save_crypto();
                refresh();
            }
        };
        encrypt_new.connect_active_notify(set(|c, on| c.encrypt_new = on));
        encrypt_replies.connect_active_notify(set(|c, on| c.encrypt_replies = on));
        autocrypt.connect_active_notify(set(|c, on| c.autocrypt = on));
    }
    {
        let (crypto_state, save_crypto) = (crypto_state.clone(), save_crypto.clone());
        attach.connect_selected_notify(move |row| {
            crypto_state.borrow_mut().attach_key = match row.selected() {
                0 => AttachKey::Always,
                1 => AttachKey::WhenProtected,
                _ => AttachKey::Never,
            };
            save_crypto();
        });
    }
    {
        let (crypto_state, save_crypto) = (crypto_state.clone(), save_crypto.clone());
        warn.connect_selected_notify(move |row| {
            crypto_state.borrow_mut().expiry_warning_days = WARN_DAYS.get(row.selected() as usize).map_or(0, |(d, _)| *d);
            save_crypto();
        });
    }
    {
        let (uid, quiet, crypto_state) = (uid.clone(), quiet.clone(), crypto_state.clone());
        turn_on.connect_clicked(move |_| {
            let Some(fpr) = crypto_state.borrow().signing_key.clone() else { return };
            let prefix = format!("{fpr}@");
            save_compose(&uid, |p| p.quiet_expiries.retain(|t| !t.to_ascii_uppercase().starts_with(&prefix.to_ascii_uppercase())));
            quiet.set_visible(false);
        });
    }
    {
        let (draft, commit, save_crypto, refresh) = (draft.clone(), commit.clone(), save_crypto.clone(), refresh.clone());
        follow_crypto.connect_active_notify(move |row| {
            // Turned off, it starts from what was shown: the default's.
            if row.is_active() {
                draft.borrow_mut().crypto = Follow::Default;
                commit();
            } else {
                save_crypto();
            }
            refresh();
        });
    }

    let view = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    view.add_top_bar(&header);
    view.set_content(Some(&content));
    let title = match (&which, &current) {
        (Which::New | Which::Copy(_), _) => "New identity".to_string(),
        (_, Some(a)) => a.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| a.email.clone()),
        _ => String::new(),
    };
    let nav = adw::NavigationPage::builder().title(&title).child(&view).build();

    if is_new {
        let save = gtk::Button::builder().label("Save").css_classes(["suggested-action"]).sensitive(false).build();
        header.pack_end(&save);
        let valid = {
            let (name, address_row, account) = (name.clone(), address_row.clone(), account.clone());
            move || {
                let has_name = !name.text().trim().is_empty();
                (has_name, typed_address(&address_row.text(), &taken(&account, None)))
            }
        };
        let update = {
            let (save, valid) = (save.clone(), valid.clone());
            move || {
                let (has_name, address) = valid();
                save.set_sensitive(has_name && address.is_some());
            }
        };
        {
            let update = update.clone();
            name.connect_changed(move |_| update());
        }
        address_row.connect_changed(move |_| update());
        let (account, draft, dialog) = (account.clone(), draft.clone(), dialog.downgrade());
        let name = name.clone();
        save.connect_clicked(move |_| {
            let (true, Some(email)) = valid() else { return };
            let mut list = account.aliases();
            list.push(Address { name: Some(name.text().trim().to_string()), email: email.clone() });
            account.set_aliases(&list);
            let value = draft.borrow().clone();
            save_compose(&account.uid, |p| p.set_entry(Some(&email), value));
            // Back past Add identity too.
            if let Some(d) = dialog.upgrade() {
                d.pop_subpage();
                d.pop_subpage();
            }
        });
        return nav;
    }

    if let Which::Alias(_) = which {
        let actions = adw::PreferencesGroup::new();
        let remove = adw::ButtonRow::builder().title("_Remove identity…").use_underline(true).build();
        remove.add_css_class("destructive-action");
        actions.add(&remove);
        content.add(&actions);
        let (account, address, dialog) = (account.clone(), address.clone(), dialog.downgrade());
        remove.connect_activated(move |row| {
            let Some(a) = address.borrow().clone() else { return };
            let alert = adw::AlertDialog::new(
                Some(&format!("Remove identity “{a}”?")),
                Some("Its format, signature, and encryption settings are removed too."),
            );
            alert.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
            alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
            alert.set_default_response(Some("cancel"));
            let (account, dialog) = (account.clone(), dialog.clone());
            alert.connect_response(Some("remove"), move |_, _| {
                let mut list = account.aliases();
                list.retain(|x| !x.email.eq_ignore_ascii_case(&a));
                account.set_aliases(&list);
                save_compose(&account.uid, |p| p.remove_alias(&a));
                if let Some(d) = dialog.upgrade() {
                    d.pop_subpage();
                }
            });
            alert.present(Some(row));
        });
    }
    nav
}

/// The plain and rich text signature editors with a switch between them,
/// filled with `start`; `edited` gets both after each change. Returns the
/// card and a function reading what it holds.
fn signature_card(
    group: &adw::PreferencesGroup,
    start: &Signature,
    rich_first: bool,
    edited: Rc<dyn Fn(Signature)>,
) -> (gtk::Box, impl Fn() -> Signature + Clone + 'static) {
    let buffer = gtk::TextBuffer::new(None);
    buffer.set_text(&start.plain);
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
    let editor = crate::rich_editor::RichEditor::new();
    editor.web.set_vexpand(false);
    editor.web.set_size_request(-1, 120);
    editor.set_html(&start.html);
    let html = Rc::new(RefCell::new(start.html.clone()));
    let read = {
        let (buffer, html) = (buffer.clone(), html.clone());
        move || {
            let (s, e) = buffer.bounds();
            Signature { plain: buffer.text(&s, &e, false).to_string(), html: html.borrow().clone(), ..Default::default() }
        }
    };
    {
        let (read, edited) = (read.clone(), edited.clone());
        let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
        buffer.connect_changed(move |_| {
            if let Some(id) = pending.borrow_mut().take() {
                id.remove();
            }
            let (read, edited, p) = (read.clone(), edited.clone(), pending.clone());
            *pending.borrow_mut() = Some(glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
                p.borrow_mut().take();
                edited(read());
            }));
        });
    }
    {
        let (read, html) = (read.clone(), html.clone());
        let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
        let weak = Rc::downgrade(&editor);
        editor.connect_changed(move || {
            if let Some(id) = pending.borrow_mut().take() {
                id.remove();
            }
            let (read, edited, html, weak, p) = (read.clone(), edited.clone(), html.clone(), weak.clone(), pending.clone());
            *pending.borrow_mut() = Some(glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
                p.borrow_mut().take();
                let Some(e) = weak.upgrade() else { return };
                let h = e.html();
                // An editor emptied by hand keeps a line break.
                *html.borrow_mut() = if compose::html_to_text(&h).trim().is_empty() && !h.contains("<img") { String::new() } else { h };
                edited(read());
            }));
        });
    }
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
    {
        let (stack, group, card_ref) = (stack.clone(), group.clone(), card.downgrade());
        let show = move |name: &str| {
            stack.set_visible_child_name(name);
            let visible = card_ref.upgrade().is_some_and(|c| c.is_visible());
            group.set_description(visible.then_some(if name == "rich" { RICH_NOTE } else { PLAIN_NOTE }));
        };
        let start = if rich_first { "rich" } else { "plain" };
        kinds.set_active_name(Some(start));
        show(start);
        let show2 = show.clone();
        kinds.connect_active_name_notify(move |k| show2(k.active_name().as_deref().unwrap_or("plain")));
        let kinds2 = kinds.clone();
        card.connect_visible_notify(move |_| show(kinds2.active_name().as_deref().unwrap_or("plain")));
    }
    // The card's handler keeps the editor for as long as the card lives.
    card.connect_destroy(move |_| {
        let _ = &editor;
    });
    (card, read)
}
