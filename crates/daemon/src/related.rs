//! Messages of a folder's threads that are in the account's other folders,
//! such as the user's replies in Sent, read from Camel's saved lists
//! without opening those folders.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use salutations_core::camel::{self, prelude::*};
use salutations_core::engine::{self, AccountState};
use salutations_core::labels::LabelModel;
use salutations_core::{Role, ipc};

use crate::daemon::{Daemon, Handoff};

/// How many never-synced folders are fetched per check.
const SPREAD: usize = 3;
const HOUR: std::time::Duration = std::time::Duration::from_secs(3600);

/// A folder's saved message IDs (UID, Message-ID hash, references), with
/// the marker they were read at.
pub(crate) struct FolderIds {
    marker: Option<(i64, i64, i64)>,
    list: Vec<(String, u64, Box<[u64]>)>,
}

/// A message from elsewhere: the root UID of the thread it joins, its
/// folder, the folder's role ("inbox", "sent", "drafts", "archive", or
/// empty), and its summary.
pub(crate) type Related = (String, String, String, ipc::Info);

impl Daemon {
    pub(crate) async fn related(&self, acct: &Rc<AccountState>, folder: &camel::Folder) -> Result<Vec<Related>, glib::Error> {
        let source = folder.full_name().map(|n| n.to_string()).unwrap_or_default();
        // Each message of the folder's threads, and each it replies to,
        // by summary hash, to its thread's root.
        let (mut own, mut replied): (HashMap<u64, String>, HashMap<u64, String>) = (HashMap::new(), HashMap::new());
        fn walk(n: &camel::ThreadNode, root: &str, own: &mut HashMap<u64, String>, replied: &mut HashMap<u64, String>) {
            let id = n.info.message_id();
            if id != 0 {
                own.insert(id, root.to_string());
            }
            for r in camel::store_db::references(&n.info) {
                replied.entry(r).or_insert_with(|| root.to_string());
            }
            for c in &n.children {
                walk(c, root, own, replied);
            }
        }
        for root in camel::thread_folder(folder) {
            let Some(uid) = root.info.uid().map(|u| u.to_string()) else { continue };
            walk(&root, &uid, &mut own, &mut replied);
        }
        if own.is_empty() {
            return Ok(Vec::new());
        }
        let folders = self.related_folders(acct, &source).await?;
        let store = self.engine.store_for(acct)?;
        // An open folder's changes reach the database only when it is saved.
        for f in store.dup_opened_folders() {
            let name = f.full_name().map(|n| n.to_string()).unwrap_or_default();
            if folders.iter().any(|(n, _)| *n == name) {
                let _ = f.save_summary();
            }
        }
        let cached: Vec<Option<Arc<FolderIds>>> = {
            let ids = self.related_ids.borrow();
            folders.iter().map(|(n, _)| ids.get(&(acct.uid().to_string(), n.clone())).cloned()).collect()
        };
        let job = Handoff((store, folders, own, replied, cached));
        let found = gio::spawn_blocking(move || {
            let Handoff((store, folders, own, replied, cached)) = job;
            let mut seen: HashSet<u64> = own.keys().copied().collect();
            let mut out: Vec<Related> = Vec::new();
            let mut fresh = Vec::new();
            for ((name, role), cached) in folders.into_iter().zip(cached) {
                // Only a folder whose saved list changed is read again.
                let marker = camel::store_db::marker(&store, &name);
                let ids = match cached {
                    Some(c) if c.marker == marker => c,
                    _ => {
                        let mut list = Vec::new();
                        let _ = camel::store_db::read_ids(&store, &name, |uid, id, refs| {
                            if id != 0 {
                                list.push((uid.to_string(), id, refs.into_boxed_slice()));
                            }
                        });
                        let ids = Arc::new(FolderIds { marker, list });
                        fresh.push((name.clone(), ids.clone()));
                        ids
                    }
                };
                for (uid, id, refs) in &ids.list {
                    if seen.contains(id) {
                        continue;
                    }
                    let root = replied.get(id).or_else(|| refs.iter().find_map(|x| own.get(x)));
                    let Some(root) = root else { continue };
                    let Some(r) = camel::store_db::read_message(&store, &name, uid) else { continue };
                    seen.insert(*id);
                    out.push((
                        root.clone(),
                        name.clone(),
                        role.clone(),
                        ipc::Info {
                            uid: r.uid,
                            flags: r.flags,
                            from: r.from,
                            to: r.to,
                            cc: r.cc,
                            subject: r.subject,
                            preview: r.preview,
                            date_sent: r.date_sent,
                            date_received: r.date_received,
                            message_id: r.message_id,
                            ..Default::default()
                        },
                    ));
                }
            }
            Handoff((out, fresh))
        })
        .await
        .map_err(|_| glib::Error::new(gio::IOErrorEnum::Failed, "Reading other folders failed"))?;
        let (out, fresh) = found.0;
        {
            let extra = self.extra(acct.uid());
            let mut hits = extra.related_hits.borrow_mut();
            hits.clear();
            for (_, folder, _, _) in &out {
                *hits.entry(folder.clone()).or_default() += 1;
            }
        }
        if self.shown.borrow().folders.iter().any(|(a, _)| a == acct.uid()) {
            let mut ids = self.related_ids.borrow_mut();
            for (name, f) in fresh {
                ids.insert((acct.uid().to_string(), name), f);
            }
        }
        Ok(out)
    }

    /// Refreshes the folders that the shown folders' threads look in, so
    /// their saved lists are current: Sent and Drafts after every check,
    /// and up to [`SPREAD`] of the others, each at most hourly, not on
    /// metered connections or in Power Saver. Inbox and watched folders are
    /// refreshed by the check itself. Nothing while no window shows the
    /// account.
    pub(crate) fn refresh_related_folders(self: &Rc<Self>, acct: &Rc<AccountState>) {
        let shown: Vec<String> =
            self.shown.borrow().folders.iter().filter(|(a, _)| a == acct.uid()).map(|(_, p)| p.clone()).collect();
        if shown.is_empty() || self.engine.paused(acct) {
            return;
        }
        let extra = self.extra(acct.uid());
        let others = !engine::metered() && !engine::power_saver();
        let all_mail = self.labels(acct.uid()).layout.borrow().store().map(str::to_string);
        // Checks land a few seconds early or late.
        let every = match self.engine.refresh_now(acct) {
            salutations_core::offline::Refresh::Minutes(m) => std::time::Duration::from_secs(u64::from(m) * 60).saturating_sub(std::time::Duration::from_secs(30)),
            salutations_core::offline::Refresh::Never => HOUR,
        };
        let (this, acct) = (self.clone(), acct.clone());
        glib::spawn_future_local(async move {
            let Ok(store) = this.engine.store_for(&acct) else { return };
            let mut always: Vec<String> = Vec::new();
            let mut due: Vec<(String, String)> = Vec::new();
            for s in &shown {
                let Ok(list) = this.related_folders(&acct, s).await else { continue };
                for (f, role) in list {
                    let watched = f.eq_ignore_ascii_case("INBOX") || extra.watches.borrow().contains_key(&f);
                    if watched || shown.contains(&f) || always.contains(&f) || due.iter().any(|(n, _)| *n == f) {
                        continue;
                    }
                    if role == "sent" || role == "drafts" {
                        always.push(f);
                    } else if others && extra.related_refreshed.borrow().get(&f).is_none_or(|t| t.elapsed() >= every) {
                        due.push((f, role));
                    }
                }
            }
            // Archive and All Mail hold most of a thread's older messages,
            // then come the folders that added to threads last time; those
            // never refreshed go before those refreshed longest ago.
            let rank = |(f, role): &(String, String)| {
                let tier = if role == "archive" || all_mail.as_deref() == Some(f.as_str()) {
                    0
                } else if extra.related_hits.borrow().get(f).is_some_and(|n| *n > 0) {
                    1
                } else {
                    2
                };
                let age = extra.related_refreshed.borrow().get(f).map(|t| std::cmp::Reverse(t.elapsed()));
                (tier, age.is_some(), age)
            };
            due.sort_by_key(|d| rank(d));
            // Camel skips the fetch for an unchanged synced folder after
            // one STATUS; a folder never synced fetches every header.
            let mut new = 0;
            due.retain(|(f, _)| {
                if camel::store_db::marker(&store, f).is_some() {
                    return true;
                }
                new += 1;
                new <= SPREAD
            });
            for (f, _) in &due {
                extra.related_refreshed.borrow_mut().insert(f.clone(), std::time::Instant::now());
            }
            let names: Vec<String> = always.into_iter().chain(due.into_iter().map(|(f, _)| f)).collect();
            for name in names {
                if let Ok(f) = this.engine.session.folder_future(&store, &name).await
                    && f.refresh_info_future(glib::ffi::G_PRIORITY_LOW).await.is_ok()
                {
                    let _ = f.save_summary();
                }
            }
            this.emit("related", acct.uid().to_variant());
        });
    }

    /// Tells the window to ask again after mail was filed or sent. Gmail
    /// files sent mail itself, so its Sent is refreshed first.
    pub(crate) fn related_changed(self: &Rc<Self>, acct: &Rc<AccountState>, sent: bool) {
        let (this, acct) = (self.clone(), acct.clone());
        glib::spawn_future_local(async move {
            if sent
                && acct.account.is_gmail()
                && let Some(name) = acct.special().and_then(|s| s.sent)
                && let Ok(f) = this.folder(acct.uid(), &name).await
            {
                let _ = f.refresh_info_future(glib::ffi::G_PRIORITY_DEFAULT).await;
            }
            // A draft is saved as often as every 30 s while typing, so
            // changes within 2 s are told as one.
            if !this.related_pending.borrow_mut().insert(acct.uid().to_string()) {
                return;
            }
            glib::timeout_future(std::time::Duration::from_secs(2)).await;
            this.related_pending.borrow_mut().remove(acct.uid());
            this.emit("related", acct.uid().to_variant());
        });
    }

    /// Where a folder's threads look for their other messages, with
    /// folder roles ("inbox", "sent", "drafts", "archive", or empty): every
    /// folder but this one, Trash, and Junk; in Gmail and Proton, whose
    /// All Mail holds every copy their labels do, only Inbox, Sent, Drafts,
    /// and All Mail. Sent, Drafts, and Inbox come first, so a message found
    /// there too is shown as being there.
    async fn related_folders(&self, acct: &Rc<AccountState>, source: &str) -> Result<Vec<(String, String)>, glib::Error> {
        let store = self.engine.store_for(acct)?;
        let nodes = self.engine.session.folders_future(&store, false).await?;
        let special = acct.special().unwrap_or_default();
        let all_mail = {
            let ls = self.labels(acct.uid());
            let layout = ls.layout.borrow();
            matches!(layout.model, LabelModel::Gmail | LabelModel::ProtonBridge).then(|| layout.store().map(str::to_string)).flatten()
        };
        let mut all = Vec::new();
        fn walk(nodes: &[camel::FolderNode], out: &mut Vec<String>) {
            for n in nodes {
                if !n.flags.contains(camel::FolderInfoFlags::NOSELECT) {
                    out.push(n.full_name.clone());
                }
                walk(&n.children, out);
            }
        }
        walk(&nodes, &mut all);
        let mut out: Vec<(String, String)> = all
            .into_iter()
            .filter(|f| f != source)
            .filter_map(|f| {
                let inbox = f.eq_ignore_ascii_case("INBOX");
                let role = special.role_of(&f);
                let wanted = match &all_mail {
                    Some(a) => inbox || *a == f || matches!(role, Some(Role::Sent | Role::Drafts)),
                    None => !matches!(role, Some(Role::Trash | Role::Junk)),
                };
                let key = match role {
                    _ if inbox => "inbox",
                    Some(Role::Sent) => "sent",
                    Some(Role::Drafts) => "drafts",
                    Some(Role::Archive) => "archive",
                    _ => "",
                };
                wanted.then(|| (f, key.to_string()))
            })
            .collect();
        out.sort_by_key(|(_, role)| match role.as_str() {
            "sent" => 0,
            "drafts" => 1,
            "inbox" => 2,
            _ => 3,
        });
        Ok(out)
    }
}
