//! Reminders that accounts' signing keys expire soon: when the window opens
//! and once a day, all in one dialog.

use salutations_core::crypto::{self, OwnKey};
use salutations_core::ComposePrefs;

use super::*;

const DAY: i64 = 86_400;

/// A key to remind about, with the accounts whose identities sign with it, as
/// (UID, name).
struct Due {
    key: OwnKey,
    until: i64,
    accounts: Vec<(String, String)>,
}

fn now() -> i64 {
    glib::real_time() / 1_000_000
}

fn today() -> String {
    glib::DateTime::now_local().and_then(|d| d.format("%F")).map(|s| s.to_string()).unwrap_or_default()
}

/// The keys due a reminder among `accounts`, given as (UID, name, prefs),
/// at `now` on `today`.
fn due_keys(keys: &[OwnKey], accounts: &[(String, String, ComposePrefs)], now: i64, today: &str) -> Vec<Due> {
    let mut due: Vec<Due> = Vec::new();
    for (uid, name, prefs) in accounts {
        for (fpr, days) in prefs.signing_keys() {
            if days == 0 {
                continue;
            }
            let Some(key) = keys.iter().find(|k| k.fingerprint.eq_ignore_ascii_case(&fpr)) else { continue };
            let Some(until) = key.usable_until.filter(|_| key.usable_at(now)) else { continue };
            let soon = until - now <= i64::from(days) * DAY;
            let quiet = prefs.quiets(&key.fingerprint, until);
            let tag = format!("{}@{today}", key.fingerprint);
            let reminded = prefs.expiry_reminded.split(';').any(|r| r == tag);
            if !soon || quiet || reminded {
                continue;
            }
            match due.iter_mut().find(|d| d.key.fingerprint == key.fingerprint) {
                Some(d) => d.accounts.push((uid.clone(), name.clone())),
                None => due.push(Due { key: key.clone(), until, accounts: vec![(uid.clone(), name.clone())] }),
            }
        }
    }
    due
}

/// The local date of `t`, in days since 1970-01-01.
fn local_day(t: i64) -> i64 {
    glib::DateTime::from_unix_local(t)
        .and_then(|d| glib::DateTime::from_utc(d.year(), d.month(), d.day_of_month(), 0, 0, 0.0))
        .map_or(t, |d| d.to_unix())
        .div_euclid(DAY)
}

/// When `until` is, counted in calendar days from `now`.
fn in_days(now: i64, until: i64) -> String {
    match local_day(until) - local_day(now) {
        ..=0 => "today".into(),
        1 => "tomorrow".into(),
        n => format!("in {n} days"),
    }
}

impl Window {
    /// Checks now, and starts the daily checks on the first call. Called as
    /// accounts load, which can be after the window opens.
    pub(super) fn watch_key_expiry(self: &Rc<Self>) {
        self.remind_key_expiry();
        if self.expiry_watch.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        // The wall clock is compared hourly: GLib's timers pause while the
        // computer sleeps.
        glib::timeout_add_seconds_local(3600, move || {
            let Some(this) = weak.upgrade() else { return glib::ControlFlow::Break };
            if now() >= this.expiry_next.get() {
                this.remind_key_expiry();
            }
            glib::ControlFlow::Continue
        });
    }

    fn remind_key_expiry(self: &Rc<Self>) {
        self.expiry_next.set(now() + DAY);
        let settings = Settings::get();
        let accounts: Vec<(String, String, ComposePrefs)> = self
            .accounts
            .borrow()
            .iter()
            .map(|c| (c.account.uid.clone(), c.account.display_name(), settings.compose_for(&c.account.uid)))
            .filter(|(_, _, p)| p.signing_keys().iter().any(|(_, days)| *days > 0))
            .collect();
        if accounts.is_empty() {
            return;
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let keys = gio::spawn_blocking(crypto::list_own_keys_sync).await.ok().and_then(Result::ok).unwrap_or_default();
            let due = due_keys(&keys, &accounts, now(), &today());
            if !due.is_empty() {
                this.show_expiry_reminder(due);
            }
        });
    }

    /// One dialog for every key due. With another dialog open, the keys are
    /// rechecked a minute later, so an answered reminder is not repeated.
    fn show_expiry_reminder(self: &Rc<Self>, due: Vec<Due>) {
        if self.window.visible_dialog().is_some() {
            let weak = Rc::downgrade(self);
            glib::timeout_add_seconds_local_once(60, move || {
                if let Some(this) = weak.upgrade() {
                    this.remind_key_expiry();
                }
            });
            return;
        }
        let heading = if due.len() == 1 { "Signing key expires soon" } else { "Signing keys expire soon" };
        let dialog = adw::AlertDialog::new(Some(heading), None);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 18);
        let mut checks = Vec::new();
        let at = now();
        for d in &due {
            let names: Vec<String> = d.accounts.iter().map(|(_, n)| n.clone()).collect();
            let text = format!(
                "Key {} ({}) for {} expires {}, on {}.",
                crate::viewer::short_key(&d.key.fingerprint),
                d.key.user_id,
                super::unified::join_names(&names),
                in_days(at, d.until),
                crate::clock::day(d.until)
            );
            let item = gtk::Box::new(gtk::Orientation::Vertical, 6);
            item.append(&gtk::Label::builder().label(text).wrap(true).xalign(0.0).build());
            let check = gtk::CheckButton::with_label("Remind me about this expiration again");
            check.set_active(true);
            item.append(&check);
            column.append(&item);
            checks.push(check);
        }
        dialog.set_extra_child(Some(&column));
        dialog.add_response("ok", "_OK");
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("ok");
        dialog.connect_response(None, move |_, _| {
            let day = today();
            for (d, check) in due.iter().zip(&checks) {
                let quiet = !check.is_active();
                for (uid, _) in &d.accounts {
                    crate::preferences::save_compose(uid, |p| {
                        // Today's reminders, one per key.
                        let mut reminded: Vec<String> =
                            p.expiry_reminded.split(';').filter(|r| r.ends_with(&format!("@{day}"))).map(str::to_string).collect();
                        reminded.push(format!("{}@{day}", d.key.fingerprint));
                        p.expiry_reminded = reminded.join(";");
                        if quiet {
                            // One per key: an earlier expiry's tag goes.
                            let prefix = format!("{}@", d.key.fingerprint);
                            p.quiet_expiries.retain(|t| !t.starts_with(&prefix));
                            p.quiet_expiries.push(ComposePrefs::expiry_tag(&d.key.fingerprint, d.until));
                        }
                    });
                }
            }
        });
        dialog.present(Some(&self.window));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use salutations_core::crypto::KeyState;

    fn key(until: Option<i64>) -> OwnKey {
        OwnKey {
            fingerprint: "FPR".into(),
            user_id: "A <a@example.org>".into(),
            algorithm: "RSA 4096".into(),
            created: 0,
            state: KeyState::Usable,
            usable_until: until,
        }
    }

    fn account(days: u32, quiet: &[&str], reminded: &str) -> (String, String, ComposePrefs) {
        let prefs = ComposePrefs {
            own: salutations_core::IdentityPrefs {
                crypto: salutations_core::Follow::Own(salutations_core::Crypto {
                    signing_key: Some("FPR".into()),
                    expiry_warning_days: days,
                    ..Default::default()
                }),
                ..Default::default()
            },
            quiet_expiries: quiet.iter().map(|s| s.to_string()).collect(),
            expiry_reminded: reminded.into(),
            ..Default::default()
        };
        ("uid".into(), "Work".into(), prefs)
    }

    #[test]
    fn which_keys_are_due() {
        let now = 1_000 * DAY;
        let soon = [key(Some(now + 10 * DAY))];
        assert_eq!(due_keys(&soon, &[account(30, &[], "")], now, "2026-12-08").len(), 1);
        // Outside the warning period, never expiring, or expired.
        assert!(due_keys(&soon, &[account(2, &[], "")], now, "2026-12-08").is_empty());
        assert!(due_keys(&[key(None)], &[account(30, &[], "")], now, "2026-12-08").is_empty());
        assert!(due_keys(&[key(Some(now - 1))], &[account(30, &[], "")], now, "2026-12-08").is_empty());
        // Turned off per expiry; once a day.
        let tag = ComposePrefs::expiry_tag("FPR", now + 10 * DAY);
        assert!(due_keys(&soon, &[account(30, &[&tag], "")], now, "2026-12-08").is_empty());
        assert_eq!(due_keys(&[key(Some(now + 11 * DAY))], &[account(30, &[&tag], "")], now, "2026-12-08").len(), 1);
        assert!(due_keys(&soon, &[account(30, &[], "FPR@2026-12-08")], now, "2026-12-08").is_empty());
        assert_eq!(due_keys(&soon, &[account(30, &[], "FPR@2026-12-07")], now, "2026-12-08").len(), 1);
        // A key two accounts share is one reminder.
        let due = due_keys(&soon, &[account(30, &[], ""), account(14, &[], "")], now, "2026-12-08");
        assert_eq!((due.len(), due[0].accounts.len()), (1, 2));
    }

    #[test]
    fn day_counts() {
        let at = |day: i32, hour: i32| glib::DateTime::from_local(2026, 12, day, hour, 0, 0.0).unwrap().to_unix();
        assert_eq!(in_days(at(11, 1), at(11, 23)), "today");
        assert_eq!(in_days(at(11, 23), at(12, 1)), "tomorrow");
        assert_eq!(in_days(at(11, 23), at(14, 0)), "in 3 days");
    }
}
