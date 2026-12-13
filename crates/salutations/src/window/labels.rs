//! Labels in Gmail, Proton Mail Bridge, and Fastmail accounts: chips on
//! messages, the label picker, the label filter and the label view, and
//! the IMAP copies, moves, and expunges that change a message's labels.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use salutations_core::Settings;
use salutations_core::labels::{self, Action, Class, LabelModel, Layout, Located, Message, Refusal, Step, StepKind};

use super::{AccountCtl, OpenFolder, Window};
use crate::folder_object::{ALL_MAIL_ROW, FolderObject};
use crate::mail::camel;
use crate::message_list::{Filter, Source};
use crate::remote;

/// The Gmail folder that holds the user's labels in the folder pane; it
/// exists only there.
pub(super) const LABELS_GROUP: &str = "\u{1}labels";

thread_local! {
    static RELOAD_QUEUED: Cell<bool> = const { Cell::new(false) };
    /// The user's labels on the search results so far, for the label bar.
    static SEARCH_LABELS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    /// The search's results were narrowed by labels.
    static SEARCH_NARROWED: Cell<bool> = const { Cell::new(false) };
}

impl Window {
    pub(super) fn connect_labels(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.list.set_label_lookup(move |folder, hash| weak.upgrade().map(|this| this.user_labels(folder, hash)).unwrap_or_default());
        let weak = Rc::downgrade(self);
        self.viewer.connect_label(move |full| {
            let Some(this) = weak.upgrade() else { return };
            let Some((folder, uid)) = this.viewer.target() else { return };
            let Some(ctl) = this.account_of(&folder) else { return };
            this.change_labels(vec![(ctl, folder, uid)], Vec::new(), vec![full]);
        });
        let weak = Rc::downgrade(self);
        self.label_bar.connect_change(move |labels| {
            if let Some(this) = weak.upgrade() {
                this.label_filter_changed(labels);
            }
        });
        let weak = Rc::downgrade(self);
        self.label_button.connect_toggled(move |b| {
            let Some(this) = weak.upgrade() else { return };
            let on = b.is_active();
            if Settings::get().label_bar != on {
                let mut s = Settings::get();
                s.label_bar = on;
                let _ = s.save();
            }
            // Hidden, the bar's chips clear, so no label filter is active
            // out of sight.
            if !on {
                if this.label_view_open() && !this.list.filter().labels.is_empty() {
                    this.leave_label_view();
                } else if !this.list.filter().labels.is_empty() {
                    let f = Filter { labels: Vec::new(), ..this.list.filter() };
                    this.list.set_filter(f);
                    this.update_filter();
                    this.rerun_search();
                }
            }
            this.update_label_bar();
        });
    }

    /// The account of `folder` when it is a label account.
    fn label_account(&self, folder: &camel::Folder) -> Option<(Rc<AccountCtl>, Layout)> {
        let ctl = self.account_of(folder)?;
        let layout = ctl.eng.layout();
        layout.model.labels().then_some((ctl, layout))
    }

    /// The labels on a message: (full name, title), the user's by title,
    /// then Gmail's Important.
    pub(super) fn user_labels(&self, folder: &camel::Folder, hash: u64) -> Vec<(String, String)> {
        let Some((ctl, layout)) = self.label_account(folder) else { return Vec::new() };
        let mut out: Vec<(String, String)> = remote::copies(ctl.uid(), hash)
            .iter()
            .filter_map(|(i, _)| layout.folders.get(*i as usize))
            .filter(|f| f.class.is_label())
            .map(|f| (f.full_name.clone(), f.title.clone()))
            .collect();
        // Before the catalog has the message, its own folder says one label.
        if let Some(name) = folder.full_name()
            && let Some(f) = layout.folder(&name).filter(|f| f.class.is_label())
            && !out.iter().any(|(n, _)| *n == f.full_name)
        {
            out.push((f.full_name.clone(), f.title.clone()));
        }
        out.sort_by_key(|(f, t)| labels::order_key(f, t));
        out.dedup();
        out
    }

    /// The message as the planner sees it.
    fn label_message(ctl: &AccountCtl, layout: &Layout, folder: &camel::Folder, uid: &str) -> Message {
        let hash = folder.message_info(uid).map_or(0, |i| i.message_id());
        let copies = remote::copies(ctl.uid(), hash)
            .into_iter()
            .filter_map(|(i, u)| Some(Located { folder: layout.folders.get(i as usize)?.full_name.clone(), uid: u }))
            .collect();
        let shown = Located { folder: folder.full_name().map(|n| n.to_string()).unwrap_or_default(), uid: uid.to_string() };
        Message { shown, copies }
    }

    /// Plans `action` for each message of the target; the steps, or why
    /// one message cannot have it.
    pub(super) fn plan_label_action(&self, t: &super::Target, action: &Action) -> Result<Vec<Step>, Refusal> {
        copies_known(&t.account)?;
        let layout = t.account.eng.layout();
        let special = t.account.eng.special().unwrap_or_default();
        let mut steps = Vec::new();
        for uid in &t.uids {
            let msg = Self::label_message(&t.account, &layout, &t.folder, uid);
            steps.extend(labels::plan(&layout, &special, &msg, action)?);
        }
        Ok(steps)
    }

    /// Archive, Move, Junk, and Trash in a label account: each message's
    /// copy that the action needs is moved (or, for Gmail's Inbox, copied),
    /// queued with an undo like any move. Fastmail's copies that go are
    /// deleted for good; its Archive is undone by copying another copy back
    /// to the Inbox.
    pub(super) async fn label_transfer(self: &Rc<Self>, t: &super::Target, action: Action, verb: &str) {
        // A move takes the copies it knows; the rest stay as they are.
        if !matches!(action, Action::Move(_))
            && let Err(r) = copies_known(&t.account)
        {
            self.toast(r.reason(), false);
            return;
        }
        let layout = t.account.eng.layout();
        let special = t.account.eng.special().unwrap_or_default();
        let unread_before = self.unread_before.take();
        let mut groups: Vec<TransferGroup> = Vec::new();
        let mut refused = None;
        // Per expunged Inbox copy, a copy that stays.
        let mut stays: HashMap<String, (String, String)> = HashMap::new();
        for uid in &t.uids {
            let msg = Self::label_message(&t.account, &layout, &t.folder, uid);
            match labels::plan(&layout, &special, &msg, &action) {
                Ok(steps) => {
                    for s in steps {
                        if s.kind == StepKind::Expunge
                            && action == Action::Archive
                            && let Some(c) = std::iter::once(&msg.shown)
                                .chain(&msg.copies)
                                .find(|c| !c.folder.eq_ignore_ascii_case(&s.from) && layout.class_of(&c.folder) != Some(Class::Bin))
                        {
                            stays.insert(s.uid.clone(), (c.folder.clone(), c.uid.clone()));
                        }
                        match groups.iter_mut().find(|(f, to, k, _)| *f == s.from && *to == s.to && *k == s.kind) {
                            Some((_, _, _, list)) => list.push((uid.clone(), s.uid)),
                            None => groups.push((s.from, s.to, s.kind, vec![(uid.clone(), s.uid)])),
                        }
                    }
                }
                Err(r) => refused = refused.or(Some(r)),
            }
        }
        if let Some(r) = refused {
            self.toast(r.reason(), false);
        }
        let here = t.folder.full_name().map(|n| n.to_string()).unwrap_or_default();
        let gmail = layout.model == LabelModel::Gmail;
        for (from, to, kind, pairs) in groups {
            let copy = kind == StepKind::Copy;
            let folder = if from.eq_ignore_ascii_case(&here) {
                t.folder.clone()
            } else {
                let Ok(store) = self.engine.store_for(&t.account.eng) else { continue };
                match self.session.folder_future(&store, &from).await {
                    Ok(f) => f,
                    Err(e) => {
                        self.toast(&format!("Cannot open {from}: {}", e.message()), false);
                        continue;
                    }
                }
            };
            let uids: Vec<String> = pairs.iter().map(|(_, u)| u.clone()).collect();
            *self.unread_before.borrow_mut() =
                pairs.iter().filter(|(shown, _)| unread_before.contains(shown)).map(|(_, u)| u.clone()).collect();
            let sub = super::Target { account: t.account.clone(), folder, uids, thread: t.thread };
            if kind == StepKind::Expunge {
                let Some(trash) = special.trash.clone() else {
                    self.toast("This account has no Trash to delete copies through", false);
                    continue;
                };
                if action == Action::Archive {
                    let back = pairs.iter().filter_map(|(_, u)| stays.get(u).cloned()).collect();
                    let job = self.enqueue_as(&sub, &trash, true, false, super::UndoKind::CopyFrom(back));
                    self.push_undo(&from, verb, pairs.len(), super::Undo::Queued(job));
                } else {
                    // The copy moved to Trash or Junk is what undo restores.
                    self.enqueue_as(&sub, &trash, true, false, super::UndoKind::Back);
                }
                continue;
            }
            let undo = match (gmail, copy, &action) {
                (true, false, Action::Archive) => super::UndoKind::CopyBack,
                (true, true, _) => layout.store().map_or(super::UndoKind::Back, |s| super::UndoKind::MoveTo(s.to_string())),
                _ => super::UndoKind::Back,
            };
            let job = self.enqueue_as(&sub, &to, false, copy, undo);
            // Restore brings a Gmail message back to the Inbox when it had
            // the Inbox label, else to All Mail.
            if gmail && special.trash.as_deref().is_some_and(|tr| tr.eq_ignore_ascii_case(&to)) {
                let mut inbox = Vec::new();
                let mut store = Vec::new();
                for (shown, _) in &pairs {
                    let msg = Self::label_message(&t.account, &layout, &t.folder, shown);
                    let id = t.folder.message_info(shown).map_or(0, |i| i.message_id());
                    let in_inbox = std::iter::once(&msg.shown).chain(&msg.copies).any(|c| c.folder.eq_ignore_ascii_case("INBOX"));
                    if in_inbox { inbox.push(id) } else { store.push(id) }
                }
                salutations_core::origins::record(&t.account.account.uid, "INBOX", &inbox);
                if let Some(s) = layout.store() {
                    salutations_core::origins::record(&t.account.account.uid, s, &store);
                }
            }
            self.push_undo(&to, verb, pairs.len(), super::Undo::Queued(job));
        }
    }

    /// Whether `op` on every target is a label account's: Archive in Gmail
    /// and Fastmail removes the Inbox label, and Proton acts on each
    /// message's real folder.
    pub(super) fn uses_labels(&self, t: &super::Target) -> bool {
        t.account.eng.label_model().labels()
    }

    /// Every message is in a label account; for the Label button.
    pub(super) fn label_accounts_only(&self, msgs: &[(camel::Folder, String)]) -> bool {
        !msgs.is_empty() && msgs.iter().all(|(f, _)| self.label_account(f).is_some())
    }

    pub(super) fn update_viewer_labels(&self) {
        let Some((folder, uid)) = self.viewer.target() else {
            self.viewer.set_labels(None);
            return;
        };
        let Some((_, layout)) = self.label_account(&folder) else {
            self.viewer.set_labels(None);
            return;
        };
        if folder.full_name().is_some_and(|n| layout.class_of(&n) == Some(Class::Bin)) {
            self.viewer.set_labels(None);
            return;
        }
        let hash = folder.message_info(&uid).map_or(0, |i| i.message_id());
        self.viewer.set_labels(Some(&self.user_labels(&folder, hash)));
    }

    /// The background process says these messages' labels changed.
    pub(super) fn labels_changed(self: &Rc<Self>, account: &str) {
        let shown = self.open.borrow().as_ref().is_some_and(|o| o.parts.iter().any(|(c, ..)| c.uid() == account));
        if shown && !RELOAD_QUEUED.replace(true) {
            let weak = Rc::downgrade(self);
            glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
                RELOAD_QUEUED.set(false);
                if let Some(this) = weak.upgrade() {
                    this.list.reload(this.list.selected_uid());
                    this.update_label_bar();
                    this.update_filter_empty();
                }
            });
        }
        if self.viewer.target().is_some_and(|(f, _)| self.account_of(&f).is_some_and(|c| c.uid() == account)) {
            self.update_viewer_labels();
            self.update_targets();
        }
    }

    /// The account's catalog was read: copies of messages listed before
    /// are asked for again.
    pub(super) fn labels_loaded(self: &Rc<Self>, account: &str) {
        let folders: Vec<camel::Folder> = self
            .open
            .borrow()
            .as_ref()
            .map(|o| o.parts.iter().filter(|(c, ..)| c.uid() == account).map(|(_, f, _)| f.clone()).collect())
            .unwrap_or_default();
        let mut hashes: Vec<u64> = Vec::new();
        for f in &folders {
            hashes.extend(f.uids().iter().filter_map(|u| f.message_info(u)).map(|i| i.message_id()).filter(|h| *h != 0));
        }
        if let Some((f, u)) = self.viewer.target()
            && let Some(i) = f.message_info(&u)
        {
            hashes.push(i.message_id());
        }
        hashes.sort_unstable();
        hashes.dedup();
        let (this, account) = (self.clone(), account.to_string());
        glib::spawn_future_local(async move {
            remote::refresh_copies(&account, hashes).await;
            this.labels_changed(&account);
        });
    }

    /// The label account the list shows, if one.
    fn open_label_account(&self) -> Option<Rc<AccountCtl>> {
        let open = self.open.borrow();
        let o = open.as_ref()?;
        if o.unified {
            return None;
        }
        o.account.eng.label_model().labels().then(|| o.account.clone())
    }

    pub(super) fn label_view_open(&self) -> bool {
        self.open.borrow().as_ref().is_some_and(|o| o.labels)
    }

    /// The tag button shows for label accounts, but not for a search of
    /// all accounts, since labels belong to one account; the bar while it
    /// is on or the label view is filtering, with a pill per label present.
    pub(super) fn update_label_bar(&self) {
        let results = self.showing_results();
        let ctl = self.open_label_account().filter(|_| !(results && self.search.scope() == crate::search::Scope::All));
        self.label_button.set_visible(ctl.is_some());
        let Some(ctl) = ctl else {
            self.label_bar.revealer.set_reveal_child(false);
            return;
        };
        // Fastmail's All Mail is the label view without labels.
        let view = self.label_view_open() && !self.list.filter().labels.is_empty();
        // The label view shows the bar, and the button says so.
        if view && !self.label_button.is_active() {
            self.label_button.set_active(true);
        }
        let on = self.label_button.is_active() || view;
        self.label_bar.revealer.set_reveal_child(on);
        if !on {
            return;
        }
        let filter = self.list.filter();
        let layout = ctl.eng.layout();
        let mut labels: Vec<(String, String)> = if results {
            SEARCH_LABELS.with_borrow(|l| l.clone())
        } else if view {
            layout.labels().map(|f| (f.full_name.clone(), f.title.clone())).collect()
        } else {
            self.list.labels_present()
        };
        for f in filter.labels.iter().filter_map(|l| layout.folder(l)) {
            if !labels.iter().any(|(n, _)| *n == f.full_name) {
                labels.push((f.full_name.clone(), f.title.clone()));
            }
        }
        self.label_bar.set(labels, &filter.labels);
    }

    fn label_filter_changed(self: &Rc<Self>, labels: Vec<String>) {
        if self.label_view_open() {
            let ctl = self.open.borrow().as_ref().map(|o| o.account.clone());
            match ctl {
                Some(_) if labels.is_empty() => self.leave_label_view(),
                Some(ctl) => self.open_label_view(&ctl, labels),
                None => {}
            }
            return;
        }
        let mut f = self.list.filter();
        f.labels = labels;
        self.list.set_filter(f);
        self.update_filter();
        self.rerun_search();
    }

    /// Searches again for the labels now chosen.
    pub(super) fn rerun_search(self: &Rc<Self>) {
        if self.showing_results() {
            self.run_search(self.search.query(), self.search.scope());
        }
    }

    pub(super) fn clear_search_labels(&self) {
        SEARCH_LABELS.with_borrow_mut(|l| l.clear());
        SEARCH_NARROWED.set(false);
    }

    /// Whether the search's results were narrowed by labels, so another
    /// folder's filter calls for searching again.
    pub(super) fn search_narrowed(&self) -> bool {
        SEARCH_NARROWED.get()
    }

    /// The search hits in `folder` that have every chosen label, in This
    /// folder and This account; their labels are added to the bar's.
    pub(super) fn label_hits(&self, ctl: &Rc<AccountCtl>, folder: &camel::Folder, uids: Vec<String>, scope: crate::search::Scope) -> Vec<String> {
        if scope == crate::search::Scope::All || !ctl.eng.label_model().labels() {
            return uids;
        }
        let chosen = self.list.filter().labels;
        if !chosen.is_empty() {
            SEARCH_NARROWED.set(true);
        }
        let mut found: Vec<(String, String)> = Vec::new();
        let kept: Vec<String> = uids
            .into_iter()
            .filter(|uid| {
                let hash = folder.message_info(uid).map_or(0, |i| i.message_id());
                let labels = self.user_labels(folder, hash);
                let keep = chosen.iter().all(|c| labels.iter().any(|(f, _)| f == c));
                if keep {
                    found.extend(labels);
                }
                keep
            })
            .collect();
        let changed = SEARCH_LABELS.with_borrow_mut(|l| {
            let before = l.len();
            for f in found {
                if !l.contains(&f) {
                    l.push(f);
                }
            }
            l.sort_by_key(|(f, t)| labels::order_key(f, t));
            l.len() != before
        });
        if changed {
            self.update_label_bar();
        }
        kept
    }

    /// All Mail filtered by labels: the label folders' own messages,
    /// combined, since All Mail's summary is the largest of all. Without
    /// labels, Fastmail's All Mail: its folders, each message once.
    pub(super) fn open_label_view(self: &Rc<Self>, ctl: &Rc<AccountCtl>, labels: Vec<String>) {
        let layout = ctl.eng.layout();
        if labels.is_empty() && layout.model != LabelModel::Fastmail {
            return;
        }
        if self.list.select_mode() {
            self.window.change_action_state("select-mode", &false.to_variant());
        }
        self.title.set_title(&self.label_view_title(ctl));
        self.title.set_subtitle(&ctl.account.display_name());
        crate::people::set_junk_shown(false);
        // The first label's folder holds every message that can pass.
        let (names, obj): (Vec<String>, _) = match labels.first() {
            Some(first) => (vec![first.clone()], self.folders.selected().filter(|o| o.account_uid() == ctl.uid()).or_else(|| ctl.obj.find(first))),
            None => (layout.all_mail().into_iter().map(str::to_string).collect(), ctl.obj.find(ALL_MAIL_ROW)),
        };
        let Some(obj) = obj else { return };
        let (this, ctl) = (self.clone(), ctl.clone());
        let handle = glib::spawn_future_local(async move {
            let Ok(store) = this.engine.store_for(&ctl.eng) else { return };
            let mut opened = Vec::new();
            for n in &names {
                match this.session.folder_future(&store, n).await {
                    Ok(f) => opened.push(f),
                    Err(e) => glib::g_warning!("salutations", "Cannot open {n}: {e}"),
                }
            }
            if opened.is_empty() {
                return;
            }
            if let Some(old) = this.open.borrow_mut().take() {
                old.disconnect();
            }
            let parts: Vec<(Rc<AccountCtl>, camel::Folder, remote::HandlerId)> = opened
                .iter()
                .map(|folder| {
                    let weak = glib::thread_guard::ThreadGuard::new(Rc::downgrade(&this));
                    let handler = folder.connect_changed(move |folder, changes| {
                        if let Some(this) = weak.get_ref().upgrade() {
                            this.folder_changed(folder, changes);
                        }
                    });
                    (ctl.clone(), folder.clone(), handler)
                })
                .collect();
            let sources = opened.iter().map(|f| Source { folder: f.clone(), own: ctl.account.address.clone(), label: None }).collect();
            this.list.set_in_archive(false);
            this.list.set_read_only(false);
            this.list.set_sources_filtered(sources, true, Filter { labels, ..Default::default() });
            this.engine.set_open(&opened);
            *this.open.borrow_mut() =
                Some(OpenFolder { account: ctl.clone(), obj, folder: opened[0].clone(), parts, unified: false, labels: true });
            this.report_shown();
            this.update_filter();
            this.update_title();
            this.rerun_search();
            this.update_pause_banner();
            this.update_empty_banner();
            this.update_outbox_notes();
            for f in opened {
                let _ = f.refresh_info_future(glib::ffi::G_PRIORITY_DEFAULT).await;
            }
        });
        *self.opening.borrow_mut() = Some(handle);
    }

    /// All Mail's name, or "Labels" when the account does not show it.
    pub(super) fn label_view_title(&self, ctl: &AccountCtl) -> String {
        let layout = ctl.eng.layout();
        let row = if layout.model == LabelModel::Fastmail { Some(ALL_MAIL_ROW) } else { layout.store() };
        row.and_then(|s| ctl.obj.find(s)).map_or_else(|| "Labels".to_string(), |o| o.title())
    }

    /// Without a label left: All Mail itself, or the Inbox when the
    /// account does not show All Mail.
    pub(super) fn leave_label_view(self: &Rc<Self>) {
        let Some(ctl) = self.open.borrow().as_ref().map(|o| o.account.clone()) else { return };
        let layout = ctl.eng.layout();
        let store = if layout.model == LabelModel::Fastmail { Some(ALL_MAIL_ROW.to_string()) } else { layout.store().map(str::to_string) };
        let target = store.and_then(|s| ctl.obj.find(&s)).or_else(|| ctl.obj.find("INBOX"));
        if let Some(obj) = target {
            // Opening it anew, even when it is the row selected.
            if let Some(old) = self.open.borrow_mut().take() {
                old.disconnect();
            }
            self.folders.select(&obj);
            self.open_folder(&obj);
        }
    }

    /// Adds and removes labels on each message. Copies and moves run in
    /// order, per account; nothing is undone, and the chips are the
    /// feedback.
    pub(super) fn change_labels(self: &Rc<Self>, msgs: Vec<(Rc<AccountCtl>, camel::Folder, String)>, add: Vec<String>, remove: Vec<String>) {
        let mut by_account: Vec<(Rc<AccountCtl>, Vec<Step>)> = Vec::new();
        let mut refused: Option<Refusal> = None;
        for (ctl, folder, uid) in msgs {
            let layout = ctl.eng.layout();
            if !layout.model.labels() {
                continue;
            }
            if let Err(r) = copies_known(&ctl) {
                refused = refused.or(Some(r));
                continue;
            }
            let special = ctl.eng.special().unwrap_or_default();
            let mut msg = Self::label_message(&ctl, &layout, &folder, &uid);
            let actions = add.iter().map(|l| Action::AddLabel(l.clone())).chain(remove.iter().map(|l| Action::RemoveLabel(l.clone())));
            for a in actions {
                match labels::plan(&layout, &special, &msg, &a) {
                    Ok(steps) => {
                        // Fastmail's removals depend on the copies left.
                        if layout.model == LabelModel::Fastmail {
                            msg.apply(&steps);
                        }
                        match by_account.iter_mut().find(|(c, _)| Rc::ptr_eq(c, &ctl)) {
                            Some((_, list)) => list.extend(steps),
                            None => by_account.push((ctl.clone(), steps)),
                        }
                    }
                    Err(r) => refused = refused.or(Some(r)),
                }
            }
        }
        if let Some(r) = refused {
            self.toast(&format!("Some labels were not changed: {}", r.reason().to_lowercase()), false);
        }
        for (ctl, steps) in by_account {
            let this = self.clone();
            glib::spawn_future_local(async move {
                if let Err(e) = this.run_steps(&ctl, steps).await {
                    this.toast(&format!("Cannot change labels: {e}"), false);
                }
            });
        }
    }

    /// Runs steps grouped by source, destination, and kind, in order.
    pub(super) async fn run_steps(self: &Rc<Self>, ctl: &Rc<AccountCtl>, steps: Vec<Step>) -> Result<(), String> {
        let mut groups: Vec<(String, String, StepKind, Vec<String>)> = Vec::new();
        for s in steps {
            match groups.last_mut() {
                Some((f, t, k, uids)) if *f == s.from && *t == s.to && *k == s.kind => uids.push(s.uid),
                _ => groups.push((s.from, s.to, s.kind, vec![s.uid])),
            }
        }
        for (from, to, kind, uids) in groups {
            crate::debug::log(&format!("labels: {kind:?} {uids:?} from {from} to {to}"));
            match kind {
                StepKind::Expunge => remote::expunge_copies(ctl.uid(), &from, uids).await,
                _ => remote::transfer(ctl.uid(), &from, uids, &to, kind == StepKind::Move).await.map(|_| ()),
            }
            .map_err(|e| bridge_refusal(ctl, &e))?;
        }
        // The label folders' counts in the folder pane.
        self.engine.refresh_folders(&ctl.eng).await;
        Ok(())
    }

    /// The "Labels" dialog for the messages acted on.
    pub(super) fn open_label_picker(self: &Rc<Self>) {
        let targets = self.current_targets();
        let Some(ctl) = targets.first().map(|t| t.account.clone()) else { return };
        if targets.iter().any(|t| !Rc::ptr_eq(&t.account, &ctl)) || !ctl.eng.label_model().labels() {
            return;
        }
        let layout = ctl.eng.layout();
        let msgs: Vec<(camel::Folder, String)> = targets.iter().flat_map(|t| t.uids.iter().map(|u| (t.folder.clone(), u.clone()))).collect();
        let labels: Vec<(String, String)> = {
            let mut l: Vec<(String, String)> = layout.labels().map(|f| (f.full_name.clone(), f.title.clone())).collect();
            l.sort_by_key(|(f, t)| labels::order_key(f, t));
            l
        };
        let mut counts: HashMap<String, usize> = HashMap::new();
        for (f, u) in &msgs {
            let hash = f.message_info(u).map_or(0, |i| i.message_id());
            for (full, _) in self.user_labels(f, hash) {
                *counts.entry(full).or_default() += 1;
            }
        }
        let n = msgs.len();
        let has: HashMap<String, crate::labels::Has> = counts
            .into_iter()
            .map(|(k, c)| (k, if c >= n { crate::labels::Has::All } else { crate::labels::Has::Some }))
            .collect();
        let reading = !ctl.eng.labels_ready();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let Some(picked) = crate::labels::pick(&this.window, labels, has, reading).await else { return };
            let mut add = picked.add;
            for name in picked.create {
                match this.create_label(&ctl, &name).await {
                    Some(full) => add.push(full),
                    None => return,
                }
            }
            let list: Vec<(Rc<AccountCtl>, camel::Folder, String)> = msgs.into_iter().map(|(f, u)| (ctl.clone(), f, u)).collect();
            this.change_labels(list, add, picked.remove);
        });
    }

    /// Makes a label: a top-level folder in Gmail and Fastmail, under
    /// "Labels" in Proton. Its full name.
    async fn create_label(self: &Rc<Self>, ctl: &Rc<AccountCtl>, name: &str) -> Option<String> {
        let parent = (ctl.eng.label_model() == LabelModel::ProtonBridge).then_some("Labels");
        let full = parent.map_or_else(|| name.to_string(), |p| format!("{p}/{name}"));
        let store = self.engine.store_for(&ctl.eng).ok()?;
        let (s, n, p) = (store.clone(), name.to_string(), parent.map(str::to_string));
        let made = gtk::gio::spawn_blocking(move || s.create_folder_sync(p.as_deref(), &n, None::<&gtk::gio::Cancellable>))
            .await
            .unwrap_or_else(|_| Err(glib::Error::new(gtk::gio::IOErrorEnum::Failed, "Cannot create the label")));
        if let Err(e) = made {
            self.toast(&format!("Cannot create the label {name}: {}", e.message()), false);
            return None;
        }
        self.engine.refresh_folders(&ctl.eng).await;
        Some(full)
    }

    /// The folder pane's tree for a label account, without Starred and
    /// with labels last: Gmail's and Fastmail's user labels in a "Labels"
    /// group of their own; Proton's "Folders" and "Labels" after the other
    /// folders. Fastmail's All Mail takes Archive's place.
    pub(super) fn group_labels(ctl: &AccountCtl, nodes: &[camel::FolderNode]) -> Vec<camel::FolderNode> {
        let layout = ctl.eng.layout();
        // Starred is a view of starred messages kept elsewhere; the Starred
        // filter shows them in each folder.
        let kept: Vec<camel::FolderNode>;
        let nodes = if layout.model.labels() {
            kept = nodes
                .iter()
                .filter(|n| !(n.flags.contains(camel::FolderInfoFlags::FLAGGED) && layout.class_of(&n.full_name) == Some(Class::SystemLabel)))
                .cloned()
                .collect();
            &kept[..]
        } else {
            nodes
        };
        match layout.model {
            LabelModel::Folders => nodes.to_vec(),
            LabelModel::ProtonBridge => {
                let rank = |n: &camel::FolderNode| match n.full_name.as_str() {
                    labels::PROTON_FOLDERS => 1,
                    labels::PROTON_LABELS => 2,
                    _ => 0,
                };
                let mut out = nodes.to_vec();
                out.sort_by_key(rank);
                out
            }
            LabelModel::Gmail => {
                // A nested label whose parent is no label itself has a
                // placeholder parent, which goes into the group with it.
                fn has_label(layout: &Layout, n: &camel::FolderNode) -> bool {
                    layout.is_user_label(&n.full_name) || n.children.iter().any(|c| has_label(layout, c))
                }
                let goes = |n: &camel::FolderNode| {
                    layout.is_label(&n.full_name)
                        || (n.flags.contains(camel::FolderInfoFlags::NOSELECT)
                            && !n.full_name.starts_with("[Gmail]")
                            && !n.full_name.starts_with("[Google Mail]")
                            && has_label(&layout, n))
                };
                let (mut labels, mut out): (Vec<camel::FolderNode>, Vec<camel::FolderNode>) = nodes.iter().cloned().partition(goes);
                // Important after the user's labels.
                labels.sort_by_key(|n| layout.class_of(&n.full_name) == Some(Class::Important));
                with_label_group(&mut out, labels);
                out
            }
            LabelModel::Fastmail => {
                let archive = ctl.eng.special().and_then(|s| s.archive);
                let (labels, rest): (Vec<camel::FolderNode>, Vec<camel::FolderNode>) = nodes.iter().cloned().partition(|n| layout.is_label(&n.full_name));
                let mut out: Vec<camel::FolderNode> = Vec::new();
                for n in rest {
                    if archive.as_deref() == Some(n.full_name.as_str()) {
                        out.push(camel::FolderNode {
                            full_name: ALL_MAIL_ROW.to_string(),
                            display_name: "All Mail".to_string(),
                            flags: camel::FolderInfoFlags::TYPE_ALL | camel::FolderInfoFlags::SUBSCRIBED,
                            unread: -1,
                            total: -1,
                            children: Vec::new(),
                        });
                    } else {
                        out.push(n);
                    }
                }
                with_label_group(&mut out, labels);
                out
            }
        }
    }

    /// Tag icons for the labels and the rows that hold them: one tag for a
    /// label, stacked tags for a row that is no label itself.
    pub(super) fn label_icons(ctl: &AccountCtl) {
        fn walk(layout: &Layout, store: &gtk::gio::ListStore) {
            for o in (0..store.n_items()).filter_map(|i| store.item(i).and_downcast::<FolderObject>()) {
                let icon = if layout.is_label(&o.full_name()) { "salutations-label-symbolic" } else { "salutations-labels-symbolic" };
                o.set_icon_name(icon);
                walk(layout, o.children());
            }
        }
        let layout = ctl.eng.layout();
        let group = match layout.model {
            LabelModel::Folders => return,
            LabelModel::Gmail | LabelModel::Fastmail => LABELS_GROUP,
            LabelModel::ProtonBridge => labels::PROTON_LABELS,
        };
        if let Some(o) = ctl.obj.find(group) {
            o.set_icon_name("salutations-labels-symbolic");
            walk(&layout, o.children());
        }
    }

    /// Opens the label view for a label's row in the folder pane; false
    /// for other rows.
    pub(super) fn open_label_row(self: &Rc<Self>, obj: &FolderObject) -> bool {
        let Some(ctl) = self.accounts.borrow().iter().find(|c| c.account.uid == obj.account_uid()).cloned() else { return false };
        let all_mail = obj.full_name() == ALL_MAIL_ROW;
        if !all_mail && !ctl.eng.layout().is_label(&obj.full_name()) {
            return false;
        }
        // A rebuilt tree selects the label's new row: the view stays.
        if let Some(o) = self.open.borrow_mut().as_mut()
            && o.labels
            && Rc::ptr_eq(&o.account, &ctl)
            && o.obj.full_name() == obj.full_name()
        {
            o.obj = obj.clone();
            return true;
        }
        self.unified_empty.set_visible(false);
        self.open_label_view(&ctl, if all_mail { Vec::new() } else { vec![obj.full_name()] });
        true
    }
}

impl Window {
    /// Bridge's "Folders" and "Labels", which hold no messages and cannot
    /// change.
    pub(super) fn proton_placeholder(ctl: &AccountCtl, path: &str) -> bool {
        ctl.eng.label_model() == LabelModel::ProtonBridge && (path == labels::PROTON_FOLDERS || path == labels::PROTON_LABELS)
    }

    /// Where a folder made at the top goes: Bridge allows none there, so
    /// inside "Folders".
    pub(super) fn top_parent(ctl: &AccountCtl) -> Option<&'static str> {
        (ctl.eng.label_model() == LabelModel::ProtonBridge).then_some(labels::PROTON_FOLDERS)
    }

    /// The row whose new children are labels: Gmail's label group, and
    /// Proton's "Labels".
    pub(super) fn label_parent_row(ctl: &AccountCtl, path: &str) -> bool {
        path == LABELS_GROUP || (ctl.eng.label_model() == LabelModel::ProtonBridge && path == labels::PROTON_LABELS)
    }

    /// Why a folder cannot go under `parent` (empty: the top level) in a
    /// label account.
    pub(super) fn label_move_refusal(ctl: &AccountCtl, path: &str, parent: &str) -> Option<&'static str> {
        let layout = ctl.eng.layout();
        match layout.model {
            LabelModel::Folders => None,
            LabelModel::Gmail | LabelModel::Fastmail => {
                let label = |p: &str| p.is_empty() || layout.is_user_label(p);
                (layout.is_user_label(path) && !label(parent)).then_some("labels can only go under other labels")
            }
            LabelModel::ProtonBridge => {
                if layout.is_user_label(path) {
                    Some("Proton Mail labels stay inside Labels")
                } else if !salutations_core::within(parent, labels::PROTON_FOLDERS) {
                    Some("Proton Mail Bridge keeps folders inside Folders")
                } else {
                    None
                }
            }
        }
    }
}

/// A source folder, destination, the kind of step, and each message's
/// shown UID with the UID that moves.
type TransferGroup = (String, String, StepKind, Vec<(String, String)>);

/// Fastmail's labels change by which copies a message has, so they must
/// all be known.
fn copies_known(ctl: &AccountCtl) -> Result<(), Refusal> {
    if ctl.eng.label_model() == LabelModel::Fastmail && !ctl.eng.labels_ready() { Err(Refusal::Reading) } else { Ok(()) }
}

/// Puts the labels in the pane's "Labels" group, at the end.
fn with_label_group(out: &mut Vec<camel::FolderNode>, labels: Vec<camel::FolderNode>) {
    if !labels.is_empty() {
        out.push(camel::FolderNode {
            full_name: LABELS_GROUP.to_string(),
            display_name: "Labels".to_string(),
            // Shown, as a subscribed folder is.
            flags: camel::FolderInfoFlags::NOSELECT | camel::FolderInfoFlags::SUBSCRIBED,
            unread: -1,
            total: -1,
            children: labels,
        });
    }
}

/// Bridge refuses some moves outright, such as into All Mail.
fn bridge_refusal(ctl: &AccountCtl, e: &glib::Error) -> String {
    if ctl.eng.label_model() == LabelModel::ProtonBridge && e.message().to_ascii_lowercase().contains("not allowed") {
        "Proton Mail Bridge does not allow this".to_string()
    } else {
        e.message().to_string()
    }
}

impl AccountCtl {
    fn uid(&self) -> &str {
        &self.account.uid
    }
}
