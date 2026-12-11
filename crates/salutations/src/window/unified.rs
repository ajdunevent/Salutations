//! The Unified Inbox: the Inboxes of several accounts in one list.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::{AccountCtl, OpenFolder, Window};
use crate::folder_object::SyncState;
use crate::mail::camel;
use crate::message_list::Source;
use salutations_core::Settings;

/// "A", "A and B", "A, B, and C".
pub(super) fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

impl Window {
    /// The Unified Inbox is shown whenever it is turned on, however many
    /// accounts have arrived: on a cold start the registry delivers them
    /// one by one, after the window has chosen what to open.
    pub(super) fn unified_shown(&self) -> bool {
        Settings::get().unified_inbox
    }

    /// The accounts in the Unified Inbox; empty while it is not shown.
    pub(super) fn unified_accounts(&self) -> Vec<Rc<AccountCtl>> {
        let settings = Settings::get();
        if !settings.unified_inbox {
            return Vec::new();
        }
        self.accounts.borrow().iter().filter(|c| !settings.unified_excluded.contains(&c.account.uid)).cloned().collect()
    }

    /// The account for messages started outside a folder.
    pub(super) fn default_account(&self) -> Option<Rc<AccountCtl>> {
        let accounts = self.accounts.borrow();
        Settings::get()
            .default_account
            .and_then(|d| accounts.iter().find(|c| c.account.uid == d).cloned())
            .or_else(|| accounts.first().cloned())
    }

    /// After the accounts or the settings change: the row comes or goes,
    /// and an open Unified Inbox follows the accounts in it.
    pub(super) fn update_unified(self: &Rc<Self>) {
        let shown = self.unified_shown();
        let included = self.unified_accounts();
        let store = &self.folders.accounts;
        let present = store.item(0).is_some_and(|o| &o == self.unified.upcast_ref::<glib::Object>());
        if !shown && present {
            store.remove(0);
        } else if shown && !present {
            self.folders.insert_top(&self.unified);
        }
        let selected = self.folders.selected().is_some_and(|o| o.unified());
        if !shown {
            if selected || self.open.borrow().as_ref().is_some_and(|o| o.unified) {
                let inbox = self.accounts.borrow().first().and_then(|c| c.obj.find("INBOX"));
                if let Some(obj) = inbox {
                    self.folders.select(&obj);
                }
            }
        } else if self.open.borrow().is_none() && (selected || self.folders.selected().is_none()) {
            // Before anything is open, or while the Unified Inbox waits for
            // its first account: it opens, and each account joins as it
            // arrives.
            if selected {
                self.open_unified();
            } else {
                self.folders.select(&self.unified);
            }
        } else {
            let open = self.open.borrow().as_ref().filter(|o| o.unified).map(|o| o.parts.iter().map(|(c, ..)| c.clone()).collect::<Vec<_>>());
            if let Some(open) = open
                && !(open.len() == included.len() && open.iter().zip(&included).all(|(a, b)| Rc::ptr_eq(a, b)))
            {
                self.open_unified();
            }
        }
        self.update_unified_state();
    }

    /// Counts unread mail in the Unified Inbox whenever an Inbox's count
    /// changes; the account's folder rows are rebuilt from time to time.
    pub(super) fn watch_inbox_count(self: &Rc<Self>, ctl: &Rc<AccountCtl>) {
        let Some(inbox) = ctl.obj.find("INBOX") else { return };
        let weak = Rc::downgrade(self);
        inbox.connect_unread_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.update_unified_state();
            }
        });
        self.update_unified_state();
    }

    /// The row's unread count and its sync button's state.
    pub(super) fn update_unified_state(&self) {
        let included = self.unified_accounts();
        let unread: i32 = included.iter().filter_map(|c| c.obj.find("INBOX")).map(|o| o.unread().max(0)).sum();
        self.unified.set_unread(unread);
        let states: Vec<SyncState> = included.iter().map(|c| c.obj.sync_state()).collect();
        let state = [SyncState::Error, SyncState::Offline, SyncState::Syncing]
            .into_iter()
            .find(|s| states.contains(s))
            .unwrap_or(SyncState::Idle);
        let failing: Vec<String> =
            included.iter().filter(|c| c.obj.sync_state() == SyncState::Error).map(|c| c.account.display_name()).collect();
        let message = match failing.as_slice() {
            [] => String::new(),
            [_] => included.iter().find(|c| c.obj.sync_state() == SyncState::Error).map(|c| c.obj.sync_message()).unwrap_or_default(),
            _ => format!("{} can't connect", join_names(&failing)),
        };
        self.unified.set_sync_message(message.as_str());
        self.unified.set_sync_state(state);
    }

    /// The Unified Inbox's sync button: cancels while any account syncs,
    /// otherwise syncs them all.
    pub(super) fn unified_sync_pressed(&self) {
        let included = self.unified_accounts();
        let syncing = included.iter().any(|c| c.obj.sync_state() == SyncState::Syncing);
        for c in included {
            if syncing {
                if c.obj.sync_state() == SyncState::Syncing {
                    self.engine.cancel_sync(&c.eng);
                }
            } else {
                self.engine.sync(&c.eng);
            }
        }
    }

    pub(super) fn open_unified(self: &Rc<Self>) {
        let included = self.unified_accounts();
        // With no account in it yet, the list is empty: a note says why when
        // every account there is has been excluded; otherwise the accounts
        // are still arriving.
        if included.is_empty() {
            if let Some(old) = self.open.borrow_mut().take() {
                old.disconnect();
            }
            self.title.set_title(&self.unified.title());
            self.title.set_subtitle("");
            self.list.set_sources(Vec::new());
            self.engine.set_open(&[]);
            self.update_pause_banner();
            self.update_empty_banner();
            self.update_outbox_notes();
            self.unified_empty.set_visible(!self.accounts.borrow().is_empty());
            return;
        }
        self.unified_empty.set_visible(false);
        if self.list.select_mode() {
            self.window.change_action_state("select-mode", &false.to_variant());
        }
        self.title.set_title(&self.unified.title());
        self.title.set_subtitle("");
        crate::people::set_junk_shown(false);
        let this = self.clone();
        let handle = glib::spawn_future_local(async move {
            let mut opened = Vec::new();
            for ctl in &included {
                let Ok(store) = this.engine.store_for(&ctl.eng) else { continue };
                match this.session.folder_future(&store, "INBOX").await {
                    Ok(f) => opened.push((ctl.clone(), f)),
                    Err(e) => glib::g_warning!("salutations", "Cannot open {}'s Inbox: {}", ctl.account.uid, e),
                }
            }
            // Accounts that arrived meanwhile reopen the Unified Inbox with
            // them; that later opening shows it.
            let now = this.unified_accounts();
            let changed = now.len() != included.len() || !now.iter().zip(&included).all(|(a, b)| Rc::ptr_eq(a, b));
            if changed || this.folders.selected().as_ref() != Some(&this.unified) || opened.is_empty() {
                return;
            }
            if let Some(old) = this.open.borrow_mut().take() {
                old.disconnect();
            }
            let parts: Vec<(Rc<AccountCtl>, camel::Folder, crate::remote::HandlerId)> = opened
                .into_iter()
                .map(|(ctl, folder)| {
                    // Camel emits "changed" from an idle on the session's
                    // main context, which is this thread's.
                    let weak = glib::thread_guard::ThreadGuard::new(Rc::downgrade(&this));
                    let handler = folder.connect_changed(move |folder, changes| {
                        if let Some(this) = weak.get_ref().upgrade() {
                            this.folder_changed(folder, changes);
                        }
                    });
                    (ctl, folder, handler)
                })
                .collect();
            let sources = parts
                .iter()
                .map(|(ctl, folder, _)| Source {
                    folder: folder.clone(),
                    own: ctl.account.address.clone(),
                    label: Some(ctl.account.display_name()),
                })
                .collect();
            this.list.set_in_archive(false);
            this.list.set_sources(sources);
            if let Some(a) = this.window.lookup_action("filter").and_downcast::<gtk::gio::SimpleAction>() {
                a.set_state(&"all".to_variant());
            }
            this.update_filter();
            let folders: Vec<camel::Folder> = parts.iter().map(|(_, f, _)| f.clone()).collect();
            this.engine.set_open(&folders);
            let (account, folder) = (parts[0].0.clone(), parts[0].1.clone());
            *this.open.borrow_mut() = Some(OpenFolder { account, obj: this.unified.clone(), folder, parts, unified: true });
            this.report_shown();
            this.update_pause_banner();
            this.update_empty_banner();
            this.update_outbox_notes();
            if this.showing_results() && this.search.scope() == crate::search::Scope::Folder {
                this.run_search(this.search.query(), crate::search::Scope::Folder);
            }
            for f in folders {
                let _ = f.refresh_info_future(glib::ffi::G_PRIORITY_DEFAULT).await;
            }
        });
        *self.opening.borrow_mut() = Some(handle);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_take_a_serial_comma() {
        let n = |v: &[&str]| super::join_names(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(n(&["Work"]), "Work");
        assert_eq!(n(&["Work", "Home"]), "Work and Home");
        assert_eq!(n(&["Work", "Home", "School"]), "Work, Home, and School");
    }
}
