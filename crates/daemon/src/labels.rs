//! The label catalog of each label account: which catalogued folders hold
//! each message, read from Camel's summaries and kept current by their
//! change signals and a refresh of those folders after syncs.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gio::prelude::*;
use salutations_core::camel::{self, prelude::*};
use salutations_core::debug::log;
use salutations_core::engine::{self, AccountState};
use salutations_core::ipc::Info;
use salutations_core::Settings;
use salutations_core::labels::{self, Catalog, Layout, StepKind};

use crate::daemon::{DELETED, Daemon, Handoff, SEEN};

#[derive(Default)]
pub(crate) struct LabelState {
    pub layout: RefCell<Layout>,
    catalog: RefCell<Catalog>,
    /// Catalogued folders held open, by full name, with their handler.
    open: RefCell<HashMap<String, (camel::Folder, glib::SignalHandlerId)>>,
    /// Every catalogued folder was refreshed this session.
    pub ready: Cell<bool>,
    /// Catalogued folders refreshed this session.
    refreshed: RefCell<HashSet<String>>,
    /// Which half of the folders the next background pass refreshes.
    half: Cell<usize>,
    passing: Cell<bool>,
    /// Bumped when the layout changes, so a loading run that is out of
    /// date stops.
    generation: Cell<u64>,
    /// Messages whose copies changed since the last event.
    pending: RefCell<HashSet<u64>>,
    emitting: Cell<bool>,
    /// The server's greeting was Gluon's: asked once a session.
    gluon: Cell<Option<Option<bool>>>,
    /// Folders were let go for a rename, move, or delete: the next tree
    /// is applied even if it is the same.
    released: Cell<bool>,
    /// Folders were opened while a pass ran, so another pass follows.
    pass_again: Cell<bool>,
    /// The account's address when its type was last worked out; None
    /// before then.
    pub address: RefCell<Option<Option<String>>>,
}

impl LabelState {
    fn copies(&self, hash: u64) -> Vec<(u32, String)> {
        if hash == 0 {
            return Vec::new();
        }
        self.catalog.borrow().copies(hash).iter().map(|(f, u)| (*f as u32, u.to_string())).collect()
    }
}

impl Daemon {
    pub(crate) fn labels(&self, account: &str) -> Rc<LabelState> {
        self.label_states.borrow_mut().entry(account.to_string()).or_default().clone()
    }

    /// Follows a new folder tree: classifies the folders and opens the
    /// catalogued ones not yet open. True when the layout changed.
    pub(crate) fn update_labels(self: &Rc<Self>, acct: &Rc<AccountState>, nodes: &[camel::FolderNode]) -> bool {
        let fastmail_labels = acct.account.is_fastmail() && Settings::get().organizes_by_labels(acct.uid());
        let address = acct.account.address().unwrap_or_default();
        *self.labels(acct.uid()).address.borrow_mut() = Some(acct.account.address());
        let known = salutations_core::proton::known(&address);
        let mut proton_mail = known;
        // Only a tree that could be Bridge's sends the domain to DNS.
        if labels::bridge_placeholders(nodes) {
            let (this, a) = (self.clone(), acct.clone());
            glib::spawn_future_local(async move {
                if salutations_core::proton::look_up(&address).await.is_some_and(|p| Some(p) != known) {
                    this.send_tree(&a).await;
                }
            });
            proton_mail = salutations_core::proton::either(known, || self.gluon(acct));
        }
        let model = labels::detect(acct.account.is_gmail(), fastmail_labels, proton_mail, Some(nodes));
        let special = acct.special().unwrap_or_default();
        let layout = Layout::new(model, labels::classify(model, nodes, &special));
        self.apply_layout(acct, layout)
    }

    /// Whether the account's server greeted as Gluon, asked once a session;
    /// None until it answers.
    fn gluon(self: &Rc<Self>, acct: &Rc<AccountState>) -> Option<bool> {
        let ls = self.labels(acct.uid());
        if let Some(answer) = ls.gluon.get() {
            return answer;
        }
        ls.gluon.set(Some(None));
        let (this, acct) = (self.clone(), acct.clone());
        glib::spawn_future_local(async move {
            let Some(store) = acct.store() else { return };
            let answer = salutations_core::proton::gluon_server(&this.engine.registry, &store, &acct.account).await;
            log(&format!("{}: Gluon's greeting: {answer:?}", acct.uid()));
            this.labels(acct.uid()).gluon.set(Some(answer));
            if answer.is_some() {
                this.send_tree(&acct).await;
            }
        });
        None
    }

    fn apply_layout(self: &Rc<Self>, acct: &Rc<AccountState>, layout: Layout) -> bool {
        let ls = self.labels(acct.uid());
        if !ls.released.replace(false) && *ls.layout.borrow() == layout {
            return false;
        }
        log(&format!("{}: {} label folders as {}", acct.uid(), layout.folders.len(), layout.model.key()));
        ls.generation.set(ls.generation.get() + 1);
        let old = ls.layout.replace(layout.clone());
        let catalog = std::mem::take(&mut *ls.catalog.borrow_mut());
        *ls.catalog.borrow_mut() = catalog.rebuilt(&old.folders, &layout.folders);
        let wanted: HashSet<String> = layout.folders.iter().filter(|f| layout.catalogued(f)).map(|f| f.full_name.clone()).collect();
        let gone: Vec<String> = ls.open.borrow().keys().filter(|k| !wanted.contains(*k)).cloned().collect();
        for name in gone {
            if let Some((f, h)) = ls.open.borrow_mut().remove(&name) {
                f.disconnect(h);
            }
        }
        ls.refreshed.borrow_mut().retain(|f| wanted.contains(f));
        let missing: Vec<String> = layout
            .folders
            .iter()
            .filter(|f| layout.catalogued(f) && !ls.open.borrow().contains_key(&f.full_name))
            .map(|f| f.full_name.clone())
            .collect();
        if missing.is_empty() {
            // Copies in folders that went are gone from the catalog.
            self.emit("labels_loaded", acct.uid().to_string().to_variant());
        } else {
            ls.ready.set(false);
            let (this, acct, generation) = (self.clone(), acct.clone(), ls.generation.get());
            glib::spawn_future_local(async move {
                for name in missing {
                    if this.labels(acct.uid()).generation.get() != generation {
                        return;
                    }
                    if let Err(e) = this.open_label_folder(&acct, &name).await {
                        log(&format!("{}: cannot read label folder {name}: {}", acct.uid(), e.message()));
                    }
                }
                this.emit("labels_loaded", acct.uid().to_string().to_variant());
                // A folder tree may come before the first sync.
                if acct.state() == engine::SyncState::Idle && acct.store().is_some_and(|s| s.connection_status() == camel::ServiceConnectionStatus::Connected) {
                    let ls = this.labels(acct.uid());
                    ls.pass_again.set(ls.passing.get());
                    this.label_pass(&acct);
                }
            });
        }
        true
    }

    async fn open_label_folder(self: &Rc<Self>, acct: &Rc<AccountState>, name: &str) -> Result<(), glib::Error> {
        let folder = match acct.inbox().filter(|_| name.eq_ignore_ascii_case("INBOX")) {
            Some(f) => f,
            None => {
                let store = self.engine.store_for(acct)?;
                self.engine.session.folder_future(&store, name).await?
            }
        };
        let ls = self.labels(acct.uid());
        let Some(index) = ls.layout.borrow().index_of(name) else { return Ok(()) };
        if ls.open.borrow().contains_key(name) {
            return Ok(());
        }
        let weak = glib::thread_guard::ThreadGuard::new((Rc::downgrade(self), acct.uid().to_string(), name.to_string()));
        let handler = folder.connect_changed(move |folder, changes| {
            let (this, account, name) = weak.get_ref();
            let Some(this) = this.upgrade() else { return };
            this.label_folder_changed(account, name, folder, changes);
        });
        let entries: Vec<(u32, u64)> = folder
            .uids()
            .iter()
            .filter_map(|u| Some((labels::parse_uid(u)?, folder.message_info(u)?.message_id())))
            .collect();
        // The window asks for copies again once every folder is read.
        ls.catalog.borrow_mut().set_folder(index, entries);
        ls.open.borrow_mut().insert(name.to_string(), (folder, handler));
        Ok(())
    }

    fn label_folder_changed(self: &Rc<Self>, account: &str, name: &str, folder: &camel::Folder, changes: &camel::FolderChanges) {
        let ls = self.labels(account);
        let Some(index) = ls.layout.borrow().index_of(name) else { return };
        let mut touched = Vec::new();
        {
            let mut catalog = ls.catalog.borrow_mut();
            for u in changes.added.iter().chain(&changes.changed) {
                let Some(uid) = labels::parse_uid(u) else { continue };
                let hash = folder.message_info(u).map_or(0, |i| i.message_id());
                let old = catalog.hash_of(index, uid);
                if let Some(h) = catalog.add(index, uid, hash) {
                    touched.push(h);
                    touched.extend(old);
                }
            }
            for u in &changes.removed {
                if let Some(h) = labels::parse_uid(u).and_then(|uid| catalog.remove(index, uid)) {
                    touched.push(h);
                }
            }
        }
        touched.retain(|h| *h != 0);
        if touched.is_empty() {
            return;
        }
        ls.pending.borrow_mut().extend(touched);
        if !ls.emitting.replace(true) {
            let (this, account) = (self.clone(), account.to_string());
            glib::idle_add_local_once(move || {
                let ls = this.labels(&account);
                ls.emitting.set(false);
                let hashes: Vec<u64> = ls.pending.borrow_mut().drain().collect();
                let data: Vec<(u64, Vec<(u32, String)>)> = hashes.into_iter().map(|h| (h, ls.copies(h))).collect();
                this.emit("labels", (account, data).to_variant());
            });
        }
    }

    /// After a sync: the first time, refreshes every catalogued folder;
    /// later, half of those nothing else refreshes, alternating.
    pub(crate) fn label_pass(self: &Rc<Self>, acct: &Rc<AccountState>) {
        let ls = self.labels(acct.uid());
        if !ls.layout.borrow().model.labels() || ls.passing.get() {
            return;
        }
        let connected = |a: &AccountState| a.store().is_some_and(|s| s.connection_status() == camel::ServiceConnectionStatus::Connected);
        if self.engine.paused(acct) || engine::metered() || !connected(acct) {
            return;
        }
        let first = !ls.ready.get();
        let folders: Vec<(String, camel::Folder)> = {
            let open = ls.open.borrow();
            let refreshed = ls.refreshed.borrow();
            let mut list: Vec<(String, camel::Folder)> = open
                .iter()
                // INBOX is refreshed by every sync.
                .filter(|(n, _)| !n.eq_ignore_ascii_case("INBOX"))
                .filter(|(n, (f, _))| if first { !refreshed.contains(*n) } else { !salutations_core::offline::folder_synced(f) })
                .map(|(n, (f, _))| (n.clone(), f.clone()))
                .collect();
            list.sort_by(|a, b| a.0.cmp(&b.0));
            if !first {
                let half = ls.half.get();
                ls.half.set(1 - half);
                list = list.into_iter().enumerate().filter(|(i, _)| i % 2 == half).map(|(_, f)| f).collect();
            }
            list
        };
        ls.passing.set(true);
        let (this, acct, generation) = (self.clone(), acct.clone(), ls.generation.get());
        glib::spawn_future_local(async move {
            let ls = this.labels(acct.uid());
            for (name, folder) in folders {
                if ls.generation.get() != generation || this.engine.paused(&acct) || engine::metered() {
                    break;
                }
                if acct.state() == engine::SyncState::Syncing || !connected(&acct) {
                    break;
                }
                let job = Handoff(folder);
                let done = gio::spawn_blocking(move || {
                    let Handoff(f) = job;
                    f.refresh_info_sync(None::<&gio::Cancellable>)
                })
                .await;
                if let Ok(Err(e)) = done {
                    log(&format!("{}: cannot refresh label folder {name}: {}", acct.uid(), e.message()));
                    continue;
                }
                ls.refreshed.borrow_mut().insert(name);
            }
            ls.passing.set(false);
            if ls.pass_again.replace(false) {
                this.label_pass(&acct);
                return;
            }
            if ls.generation.get() != generation {
                return;
            }
            let all = {
                let layout = ls.layout.borrow();
                let refreshed = ls.refreshed.borrow();
                layout.folders.iter().filter(|f| layout.catalogued(f) && !f.full_name.eq_ignore_ascii_case("INBOX")).all(|f| refreshed.contains(&f.full_name))
            };
            if all && !ls.ready.replace(true) {
                log(&format!("{}: labels read", acct.uid()));
                this.emit("account", this.account_info(&acct).to_variant());
            }
        });
    }

    /// The account's label fields for the window.
    pub(crate) fn label_info(&self, account: &str) -> (String, Vec<(String, String, u8)>, bool) {
        let ls = self.labels(account);
        let layout = ls.layout.borrow();
        let folders = layout.folders.iter().map(|f| (f.full_name.clone(), f.title.clone(), f.class as u8)).collect();
        (layout.model.key().to_string(), folders, ls.ready.get())
    }

    /// Adds each message's catalogued copies.
    pub(crate) fn decorate(&self, account: &str, infos: &mut [Info]) {
        let Some(ls) = self.label_states.borrow().get(account).cloned() else { return };
        if !ls.layout.borrow().model.labels() {
            return;
        }
        for i in infos {
            i.copies = ls.copies(i.message_id);
        }
    }

    pub(crate) fn label_copies(&self, account: &str, hashes: &[u64]) -> Vec<(u64, Vec<(u32, String)>)> {
        let ls = self.labels(account);
        hashes.iter().map(|h| (*h, ls.copies(*h))).collect()
    }

    /// Read and star set on one copy of a message in a label account go to
    /// its other catalogued copies too: the server shares them, but
    /// Camel's summaries of the other folders would stay stale.
    pub(crate) fn share_flags(&self, account: &str, folder: &camel::Folder, list: &[(String, u32, u32)]) {
        const SHARED: u32 = camel::MessageFlags::SEEN.bits() | camel::MessageFlags::FLAGGED.bits();
        let Some(ls) = self.label_states.borrow().get(account).cloned() else { return };
        if !ls.layout.borrow().model.labels() {
            return;
        }
        let here = folder.full_name().map(|n| n.to_string()).unwrap_or_default();
        let names: Vec<String> = ls.layout.borrow().folders.iter().map(|f| f.full_name.clone()).collect();
        let open = ls.open.borrow();
        for (u, mask, set) in list {
            let mask = mask & SHARED;
            if mask == 0 {
                continue;
            }
            let Some(hash) = folder.message_info(u).map(|i| i.message_id()).filter(|h| *h != 0) else { continue };
            for (f, uid) in ls.catalog.borrow().copies(hash) {
                let Some(name) = names.get(*f as usize) else { continue };
                if *name == here {
                    continue;
                }
                if let Some((other, _)) = open.get(name) {
                    let uid = uid.to_string();
                    if other.message_flags(&uid) & mask != set & mask {
                        other.set_message_flags(&uid, mask, set & mask);
                    }
                }
            }
        }
    }

    /// The message as the planner sees it: where it is and its catalogued
    /// copies.
    pub(crate) fn label_message(&self, account: &str, folder: &camel::Folder, uid: &str) -> labels::Message {
        let ls = self.labels(account);
        let layout = ls.layout.borrow();
        let hash = folder.message_info(uid).map_or(0, |i| i.message_id());
        let copies = ls
            .copies(hash)
            .into_iter()
            .filter_map(|(i, u)| Some(labels::Located { folder: layout.folders.get(i as usize)?.full_name.clone(), uid: u }))
            .collect();
        let shown = labels::Located { folder: folder.full_name().map(|n| n.to_string()).unwrap_or_default(), uid: uid.to_string() };
        labels::Message { shown, copies }
    }

    /// Plans `action` for each of `uids`; steps for those it applies to.
    /// `added`: labels just put on some of them, which the catalog may not
    /// know of yet.
    pub(crate) fn plan_labels(
        &self,
        acct: &AccountState,
        folder: &camel::Folder,
        uids: &[String],
        action: &labels::Action,
        added: &[(String, Vec<String>)],
    ) -> Vec<labels::Step> {
        let layout = self.labels(acct.uid()).layout.borrow().clone();
        let special = acct.special().unwrap_or_default();
        let mut steps = Vec::new();
        for u in uids {
            let mut msg = self.label_message(acct.uid(), folder, u);
            for (label, list) in added {
                if list.contains(u) && !msg.copies.iter().any(|c| c.folder == *label) {
                    msg.copies.push(labels::Located { folder: label.clone(), uid: String::new() });
                }
            }
            match labels::plan(&layout, &special, &msg, action) {
                Ok(s) => steps.extend(s),
                Err(r) => log(&format!("{}: rules: {action:?} not done: {}", acct.uid(), r.reason())),
            }
        }
        steps
    }

    /// Runs steps in order, grouped by source, destination, and kind.
    pub(crate) async fn run_label_steps(self: &Rc<Self>, acct: &AccountState, steps: Vec<labels::Step>) -> bool {
        let mut groups: Vec<(String, String, StepKind, Vec<String>)> = Vec::new();
        for s in steps {
            match groups.last_mut() {
                Some((f, t, k, uids)) if *f == s.from && *t == s.to && *k == s.kind => uids.push(s.uid),
                _ => groups.push((s.from, s.to, s.kind, vec![s.uid])),
            }
        }
        let mut ok = true;
        for (from, to, kind, uids) in groups {
            if kind == StepKind::Expunge {
                if let Err(e) = self.expunge_copies(acct, &from, uids).await {
                    log(&format!("{}: rules: deleting copies in {from} failed: {}", acct.uid(), e.message()));
                    ok = false;
                }
                continue;
            }
            let copy = kind == StepKind::Copy;
            let (Ok(src), Ok(dest)) = (self.folder(acct.uid(), &from).await, self.folder(acct.uid(), &to).await) else {
                ok = false;
                continue;
            };
            self.expect(acct.uid(), &to, uids.iter().filter_map(|u| crate::daemon::message_key(&src, u)));
            let job = Handoff((src, dest, uids));
            let done = gio::spawn_blocking(move || {
                let Handoff((src, dest, list)) = job;
                src.transfer_messages_to_sync(&list, &dest, !copy, None::<&gio::Cancellable>).map(|_| ())
            })
            .await;
            if !matches!(done, Ok(Ok(()))) {
                log(&format!("{}: rules: {} from {from} to {to} failed", acct.uid(), if copy { "copy" } else { "move" }));
                ok = false;
            }
        }
        ok
    }

    /// Deletes copies of messages for good, leaving their other copies:
    /// moved to Trash and expunged there.
    pub(crate) async fn expunge_copies(self: &Rc<Self>, acct: &AccountState, from: &str, uids: Vec<String>) -> Result<(), glib::Error> {
        let failed = |m: &str| glib::Error::new(gio::IOErrorEnum::Failed, m);
        let trash = acct.special().and_then(|s| s.trash).ok_or_else(|| failed("The account has no Trash"))?;
        let src = self.folder(acct.uid(), from).await?;
        let dest = self.folder(acct.uid(), &trash).await?;
        let keys: Vec<crate::daemon::MessageKey> = uids.iter().filter_map(|u| crate::daemon::message_key(&src, u)).collect();
        let before: HashSet<String> = dest.uids().iter().map(|u| u.to_string()).collect();
        self.expect(acct.uid(), &trash, keys.iter().cloned());
        let job = Handoff((src, dest.clone(), uids));
        let moved = gio::spawn_blocking(move || {
            let Handoff((src, dest, list)) = job;
            src.transfer_messages_to_sync(&list, &dest, true, None::<&gio::Cancellable>)
        })
        .await
        .map_err(|_| failed("Moving to Trash failed"))??;
        let mut found: Vec<String> = moved.into_iter().flatten().collect();
        // IMAPX does not always report the new UIDs.
        if found.len() != keys.len() {
            let mut keys = keys;
            found = dest
                .uids()
                .iter()
                .map(|u| u.to_string())
                .filter(|u| !before.contains(u))
                .filter(|u| {
                    let Some(k) = crate::daemon::message_key(&dest, u) else { return false };
                    let Some(i) = keys.iter().position(|x| *x == k) else { return false };
                    keys.swap_remove(i);
                    true
                })
                .collect();
        }
        dest.freeze();
        for u in &found {
            dest.set_message_flags(u, DELETED | SEEN, DELETED | SEEN);
        }
        dest.thaw();
        dest.synchronize_future(true, glib::ffi::G_PRIORITY_DEFAULT).await
    }

    /// Fastmail's Scheduled is hidden the first time it is seen; the user
    /// can show it again.
    pub(crate) fn hide_scheduled(self: &Rc<Self>, acct: &Rc<AccountState>, nodes: &[camel::FolderNode]) {
        let name = labels::FASTMAIL_SCHEDULED;
        if !acct.account.is_fastmail() || !nodes.iter().any(|n| n.full_name == name) || salutations_core::hidden::hidden_by_default(acct.uid(), name) {
            return;
        }
        let (this, acct) = (self.clone(), acct.clone());
        glib::spawn_future_local(async move {
            let Ok(store) = this.engine.store_for(&acct) else { return };
            // Offline, it is tried again with the next tree.
            if let Err(e) = Self::set_subscribed(&store, name, false).await {
                log(&format!("{}: cannot hide {name}: {}", acct.uid(), e.message()));
                return;
            }
            salutations_core::hidden::hid(acct.uid(), name);
            salutations_core::hidden::set_hidden_by_default(acct.uid(), name);
            this.engine.refresh_folders(&acct).await;
        });
    }

    /// Fastmail: the messages in `path` and its labels that have no copy
    /// anywhere else, by folder; deleting the labels would delete them.
    pub(crate) fn sole_copies(&self, account: &str, path: &str) -> Vec<(String, Vec<String>)> {
        let ls = self.labels(account);
        let layout = ls.layout.borrow();
        if layout.model != labels::LabelModel::Fastmail {
            return Vec::new();
        }
        let catalog = ls.catalog.borrow();
        let doomed = |i: u16| layout.folders.get(i as usize).is_some_and(|f| salutations_core::within(&f.full_name, path));
        let mut out = Vec::new();
        for (i, f) in layout.folders.iter().enumerate() {
            if !layout.is_user_label(&f.full_name) || !doomed(i as u16) {
                continue;
            }
            let uids: Vec<String> = catalog
                .members(i)
                .iter()
                .filter(|(_, h)| catalog.copies(*h).iter().all(|(j, _)| doomed(*j)))
                .map(|(u, _)| u.to_string())
                .collect();
            if !uids.is_empty() {
                out.push((f.full_name.clone(), uids));
            }
        }
        // A message in two of the labels goes to Archive once.
        let mut seen: HashSet<u64> = HashSet::new();
        for (name, uids) in &mut out {
            let Some(i) = layout.index_of(name) else { continue };
            uids.retain(|u| labels::parse_uid(u).and_then(|u| catalog.hash_of(i, u)).is_none_or(|h| seen.insert(h)));
        }
        out.retain(|(_, uids)| !uids.is_empty());
        out
    }

    pub(crate) fn is_label_account(&self, account: &str) -> bool {
        self.labels(account).layout.borrow().model.labels()
    }

    /// Stops following an account's labels, for a folder about to be
    /// renamed or deleted: its held copy would keep the old name.
    pub(crate) fn release_label_folders(&self, account: &str, path: &str) {
        let ls = self.labels(account);
        let names: Vec<String> = ls.open.borrow().keys().filter(|n| salutations_core::within(n, path)).cloned().collect();
        for n in names {
            if let Some((f, h)) = ls.open.borrow_mut().remove(&n) {
                f.disconnect(h);
            }
        }
        // The next tree opens them again, under their new names if they
        // have them; their copies leave the catalog.
        ls.released.set(true);
    }
}
