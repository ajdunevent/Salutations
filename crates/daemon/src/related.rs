//! Messages of a folder's threads that are in the account's other folders,
//! such as the user's replies in Sent, read from Camel's saved lists
//! without opening those folders.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use salutations_core::camel::{self, prelude::*};
use salutations_core::engine::{self, AccountState};
use salutations_core::labels::LabelModel;
use salutations_core::{Role, ipc};

use crate::daemon::{Daemon, Handoff};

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
        let job = Handoff((store, folders, own, replied));
        let found = gio::spawn_blocking(move || {
            let Handoff((store, folders, own, replied)) = job;
            let mut seen: HashSet<u64> = own.keys().copied().collect();
            let mut out: Vec<Related> = Vec::new();
            for (name, role) in folders {
                let _ = camel::store_db::read_messages(&store, &name, |r| {
                    if r.message_id == 0 || seen.contains(&r.message_id) {
                        return;
                    }
                    let root = replied.get(&r.message_id).or_else(|| r.references.iter().find_map(|x| own.get(x)));
                    let Some(root) = root else { return };
                    seen.insert(r.message_id);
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
                });
            }
            Handoff(out)
        })
        .await
        .map_err(|_| glib::Error::new(gio::IOErrorEnum::Failed, "Reading other folders failed"))?;
        Ok(found.0)
    }

    /// Refreshes the folders that the shown folders' threads look in, so
    /// their saved lists are current: Sent and Drafts after every check,
    /// the others at most hourly, and not on metered connections or in
    /// Power Saver. Nothing while no window shows the account.
    pub(crate) fn refresh_related_folders(self: &Rc<Self>, acct: &Rc<AccountState>) {
        let shown: Vec<String> =
            self.shown.borrow().folders.iter().filter(|(a, _)| a == acct.uid()).map(|(_, p)| p.clone()).collect();
        if shown.is_empty() || self.engine.paused(acct) {
            return;
        }
        let extra = self.extra(acct.uid());
        let full = !engine::metered()
            && !engine::power_saver()
            && extra.related_full.get().is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(3600));
        let (this, acct) = (self.clone(), acct.clone());
        glib::spawn_future_local(async move {
            let Ok(store) = this.engine.store_for(&acct) else { return };
            let mut names: Vec<String> = Vec::new();
            for s in &shown {
                let Ok(list) = this.related_folders(&acct, s).await else { continue };
                for (f, role) in list {
                    let watched = f.eq_ignore_ascii_case("INBOX") || extra.watches.borrow().contains_key(&f);
                    if (full || role == "sent" || role == "drafts") && !watched && !shown.contains(&f) && !names.contains(&f) {
                        names.push(f);
                    }
                }
            }
            if full {
                extra.related_full.set(Some(std::time::Instant::now()));
            }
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
