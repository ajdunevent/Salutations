//! Label accounts: Gmail, Proton Mail Bridge, and Fastmail organized by
//! labels keep each message once and show one IMAP folder per label, so a
//! message is in several folders.
//! Which folders are labels, where each message is, and which IMAP copies
//! and moves change its labels.

use std::collections::HashMap;

use crate::SpecialFolders;
use crate::camel::{FolderInfoFlags as F, FolderNode};

/// How an account's folders behave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LabelModel {
    #[default]
    Folders,
    Gmail,
    ProtonBridge,
    /// Fastmail organized by labels: every folder the user made is a
    /// label, and Archive holds the messages with none.
    Fastmail,
}

impl LabelModel {
    pub fn key(self) -> &'static str {
        match self {
            LabelModel::Folders => "folders",
            LabelModel::Gmail => "gmail",
            LabelModel::ProtonBridge => "proton",
            LabelModel::Fastmail => "fastmail",
        }
    }

    pub fn from_key(k: &str) -> Option<Self> {
        match k {
            "folders" => Some(LabelModel::Folders),
            "gmail" => Some(LabelModel::Gmail),
            "proton" => Some(LabelModel::ProtonBridge),
            "fastmail" => Some(LabelModel::Fastmail),
            _ => None,
        }
    }

    pub fn labels(self) -> bool {
        self != LabelModel::Folders
    }

    pub fn name(self) -> &'static str {
        match self {
            LabelModel::Folders => "Folders",
            LabelModel::Gmail => "Gmail",
            LabelModel::ProtonBridge => "Proton Mail Bridge",
            LabelModel::Fastmail => "Fastmail",
        }
    }
}

/// Bridge's top-level placeholders; constants in its code, never
/// translated.
pub const PROTON_FOLDERS: &str = "Folders";
pub const PROTON_LABELS: &str = "Labels";

fn noselect(n: &FolderNode) -> bool {
    n.flags.contains(F::NOSELECT)
}

fn folder_type(n: &FolderNode) -> u32 {
    n.flags.bits() & (0x3f << 10)
}

/// Fastmail's folder of messages waiting to be sent later; read only.
pub const FASTMAIL_SCHEDULED: &str = "Scheduled";

/// Proton's own address domains.
const PROTON_DOMAINS: [&str; 4] = ["proton.me", "protonmail.com", "pm.me", "protonmail.ch"];

/// The model the account's server calls for. `nodes` is the top of the
/// folder tree, None before it has loaded. Proton is known by Bridge's
/// placeholders, and with a custom domain also by a folder with a type.
/// Fastmail's IMAP is the same either way, so `fastmail_labels` is the
/// user's choice.
pub fn detect(gmail: bool, fastmail_labels: bool, address: Option<&str>, nodes: Option<&[FolderNode]>) -> LabelModel {
    if gmail {
        return LabelModel::Gmail;
    }
    if fastmail_labels {
        return LabelModel::Fastmail;
    }
    let Some(nodes) = nodes else { return LabelModel::Folders };
    let proton_address = address
        .and_then(|a| a.rsplit_once('@'))
        .is_some_and(|(_, d)| PROTON_DOMAINS.iter().any(|p| d.trim().eq_ignore_ascii_case(p)));
    let placeholder = |name: &str| nodes.iter().any(|n| n.full_name == name && noselect(n));
    let typed = nodes.iter().any(|n| folder_type(n) != 0);
    if placeholder(PROTON_FOLDERS) && placeholder(PROTON_LABELS) && (proton_address || typed) {
        LabelModel::ProtonBridge
    } else {
        LabelModel::Folders
    }
}

/// What a folder of a label account is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Class {
    /// Holds every message: All Mail.
    Store = 0,
    /// Trash and Junk.
    Bin = 1,
    /// Proton: a message's one real folder. Fastmail: Archive.
    Place = 2,
    /// Labels the provider manages: Gmail's Inbox, Sent, Drafts, and
    /// Starred; Proton's Starred; Fastmail's Inbox, Sent, Drafts, and
    /// Scheduled.
    SystemLabel = 3,
    UserLabel = 4,
    /// Gmail's Important: applied and removed like the user's labels, but
    /// not theirs to rename or delete.
    Important = 5,
}

impl Class {
    pub fn from_u8(v: u8) -> Option<Class> {
        [Class::Store, Class::Bin, Class::Place, Class::SystemLabel, Class::UserLabel, Class::Important]
            .into_iter()
            .find(|c| *c as u8 == v)
    }

    /// Shown on messages and chosen in the picker: the user's labels and
    /// Gmail's Important.
    pub fn is_label(self) -> bool {
        matches!(self, Class::UserLabel | Class::Important)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelFolder {
    pub full_name: String,
    /// The label's name as shown: its path, without Proton's "Labels/".
    pub title: String,
    pub class: Class,
}

fn gmail_child(full_name: &str) -> bool {
    full_name.starts_with("[Gmail]/") || full_name.starts_with("[Google Mail]/")
}

/// How labels are listed: the user's by title, then Gmail's Important,
/// the only label in "[Gmail]".
pub fn order_key(full_name: &str, title: &str) -> (bool, String) {
    (gmail_child(full_name), title.to_lowercase())
}

fn classify_one(model: LabelModel, n: &FolderNode, special: &SpecialFolders) -> Option<Class> {
    if noselect(n) {
        return None;
    }
    let name = n.full_name.as_str();
    let is = |f: &Option<String>| f.as_deref().is_some_and(|f| f.eq_ignore_ascii_case(name));
    if folder_type(n) == F::TYPE_ALL.bits() {
        return Some(Class::Store);
    }
    if is(&special.trash) || is(&special.junk) {
        return Some(Class::Bin);
    }
    match model {
        LabelModel::Folders => None,
        LabelModel::Gmail => {
            let system = name.eq_ignore_ascii_case("INBOX") || is(&special.sent) || is(&special.drafts) || n.flags.contains(F::FLAGGED);
            // Camel drops "\Important"; with "\All" kept, Important is the
            // one folder in "[Gmail]" left without a role or type.
            Some(match () {
                _ if system => Class::SystemLabel,
                _ if gmail_child(name) => Class::Important,
                _ => Class::UserLabel,
            })
        }
        LabelModel::ProtonBridge => {
            if name.starts_with(&format!("{PROTON_LABELS}/")) {
                Some(Class::UserLabel)
            } else if n.flags.contains(F::FLAGGED) {
                Some(Class::SystemLabel)
            } else {
                Some(Class::Place)
            }
        }
        LabelModel::Fastmail => {
            let system = name.eq_ignore_ascii_case("INBOX") || is(&special.sent) || is(&special.drafts) || name == FASTMAIL_SCHEDULED;
            Some(match () {
                _ if system => Class::SystemLabel,
                _ if is(&special.archive) => Class::Place,
                _ => Class::UserLabel,
            })
        }
    }
}

fn title(model: LabelModel, full_name: &str) -> String {
    let path = match model {
        LabelModel::ProtonBridge => full_name.strip_prefix(&format!("{PROTON_LABELS}/")).unwrap_or(full_name),
        _ => full_name,
    };
    path.to_string()
}

/// Every selectable folder of the tree with its class, in tree order;
/// empty for a folder account.
pub fn classify(model: LabelModel, nodes: &[FolderNode], special: &SpecialFolders) -> Vec<LabelFolder> {
    fn walk(model: LabelModel, nodes: &[FolderNode], special: &SpecialFolders, out: &mut Vec<LabelFolder>) {
        for n in nodes {
            if let Some(class) = classify_one(model, n, special) {
                out.push(LabelFolder { full_name: n.full_name.clone(), title: title(model, &n.full_name), class });
            }
            walk(model, &n.children, special, out);
        }
    }
    let mut out = Vec::new();
    if model.labels() {
        walk(model, nodes, special, &mut out);
    }
    // Without "\All" (an unpatched Camel) All Mail cannot be told from
    // Important, so neither is.
    let important: Vec<usize> = out.iter().enumerate().filter(|(_, f)| f.class == Class::Important).map(|(i, _)| i).collect();
    let known = important.len() == 1 && out.iter().any(|f| f.class == Class::Store);
    for i in important {
        if known {
            let f = &mut out[i];
            f.title = f.full_name.rsplit('/').next().unwrap_or(&f.full_name).to_string();
        } else {
            out[i].class = Class::SystemLabel;
        }
    }
    out
}

/// The account's label folders and what they are.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    pub model: LabelModel,
    pub folders: Vec<LabelFolder>,
}

impl Layout {
    pub fn new(model: LabelModel, folders: Vec<LabelFolder>) -> Layout {
        Layout { model, folders }
    }

    pub fn class_of(&self, full_name: &str) -> Option<Class> {
        self.folder(full_name).map(|f| f.class)
    }

    pub fn folder(&self, full_name: &str) -> Option<&LabelFolder> {
        self.folders.iter().find(|f| f.full_name.eq_ignore_ascii_case(full_name))
    }

    pub fn index_of(&self, full_name: &str) -> Option<usize> {
        self.folders.iter().position(|f| f.full_name.eq_ignore_ascii_case(full_name))
    }

    /// All Mail.
    pub fn store(&self) -> Option<&str> {
        self.folders.iter().find(|f| f.class == Class::Store).map(|f| f.full_name.as_str())
    }

    pub fn user_labels(&self) -> impl Iterator<Item = &LabelFolder> {
        self.folders.iter().filter(|f| f.class == Class::UserLabel)
    }

    pub fn is_user_label(&self, full_name: &str) -> bool {
        self.class_of(full_name) == Some(Class::UserLabel)
    }

    /// The user's labels, then Gmail's Important.
    pub fn labels(&self) -> impl Iterator<Item = &LabelFolder> {
        self.user_labels().chain(self.folders.iter().filter(|f| f.class == Class::Important))
    }

    pub fn is_label(&self, full_name: &str) -> bool {
        self.class_of(full_name).is_some_and(Class::is_label)
    }

    /// Folders whose members the catalog follows: those an action needs to
    /// find a message in. Gmail: Inbox and the user's labels; Proton: the
    /// real folders, Trash and Junk among them, and the user's labels;
    /// Fastmail: every folder All Mail shows.
    pub fn catalogued(&self, folder: &LabelFolder) -> bool {
        match (self.model, folder.class) {
            (_, Class::UserLabel | Class::Important) => true,
            (LabelModel::Gmail, Class::SystemLabel) => folder.full_name.eq_ignore_ascii_case("INBOX"),
            (LabelModel::ProtonBridge, Class::Place | Class::Bin) => true,
            (LabelModel::Fastmail, Class::Place) => true,
            (LabelModel::Fastmail, Class::SystemLabel) => folder.full_name != FASTMAIL_SCHEDULED,
            _ => false,
        }
    }

    /// Fastmail's All Mail, which IMAP lacks: every message outside Trash,
    /// Junk, and Scheduled, from the folders that hold them.
    pub fn all_mail(&self) -> Vec<&str> {
        if self.model != LabelModel::Fastmail {
            return Vec::new();
        }
        self.folders.iter().filter(|f| self.catalogued(f)).map(|f| f.full_name.as_str()).collect()
    }

    /// Searched last: each holds copies of messages kept elsewhere too.
    pub fn view_only(&self, full_name: &str) -> bool {
        match self.class_of(full_name) {
            Some(Class::Store | Class::Important) => true,
            Some(Class::SystemLabel) => self.model != LabelModel::Fastmail && !full_name.eq_ignore_ascii_case("INBOX"),
            _ => false,
        }
    }

    /// Where a message can be moved to: the Inbox, Trash, and Junk for
    /// Gmail and Fastmail; any real folder for Proton.
    pub fn is_place(&self, full_name: &str, special: &SpecialFolders) -> bool {
        let is = |f: &Option<String>| f.as_deref().is_some_and(|f| f.eq_ignore_ascii_case(full_name));
        match self.model {
            LabelModel::Folders => true,
            LabelModel::Gmail | LabelModel::Fastmail => full_name.eq_ignore_ascii_case("INBOX") || is(&special.trash) || is(&special.junk),
            LabelModel::ProtonBridge => matches!(self.class_of(full_name), Some(Class::Place | Class::Bin)),
        }
    }
}

/// Which catalogued folders hold each message, by the summary's hash of
/// its Message-ID. Messages without a Message-ID are left out.
#[derive(Debug, Default)]
pub struct Catalog {
    /// Per folder of the layout: (UID, hash), sorted by UID.
    members: Vec<Vec<(u32, u64)>>,
    by_hash: HashMap<u64, Vec<(u16, u32)>>,
}

/// IMAP UIDs are 32-bit numbers, kept by Camel as strings.
pub fn parse_uid(uid: &str) -> Option<u32> {
    uid.parse().ok()
}

impl Catalog {
    pub fn new(folders: usize) -> Catalog {
        Catalog { members: vec![Vec::new(); folders], by_hash: HashMap::new() }
    }

    /// A catalog for new folders, keeping what was known of each folder
    /// still there by name.
    pub fn rebuilt(mut self, old: &[LabelFolder], new: &[LabelFolder]) -> Catalog {
        let mut out = Catalog::new(new.len());
        for (i, f) in new.iter().enumerate() {
            if let Some(j) = old.iter().position(|o| o.full_name == f.full_name)
                && let Some(m) = self.members.get_mut(j)
            {
                out.set_folder(i, std::mem::take(m));
            }
        }
        out
    }

    fn unlink(&mut self, folder: u16, uid: u32, hash: u64) {
        if let Some(list) = self.by_hash.get_mut(&hash) {
            list.retain(|c| *c != (folder, uid));
            if list.is_empty() {
                self.by_hash.remove(&hash);
            }
        }
    }

    /// Replaces a folder's members; returns the hashes whose copies changed.
    pub fn set_folder(&mut self, folder: usize, mut entries: Vec<(u32, u64)>) -> Vec<u64> {
        entries.retain(|e| e.1 != 0);
        entries.sort_unstable();
        entries.dedup();
        let Some(old) = self.members.get_mut(folder).map(std::mem::take) else { return Vec::new() };
        let f = folder as u16;
        let mut changed = Vec::new();
        for &(uid, hash) in &old {
            if entries.binary_search(&(uid, hash)).is_err() {
                self.unlink(f, uid, hash);
                changed.push(hash);
            }
        }
        for &(uid, hash) in &entries {
            if old.binary_search(&(uid, hash)).is_err() {
                self.by_hash.entry(hash).or_default().push((f, uid));
                changed.push(hash);
            }
        }
        entries.shrink_to_fit();
        self.members[folder] = entries;
        changed.sort_unstable();
        changed.dedup();
        changed
    }

    /// Adds or updates one message; returns its hash when anything changed.
    pub fn add(&mut self, folder: usize, uid: u32, hash: u64) -> Option<u64> {
        let f = folder as u16;
        let list = self.members.get_mut(folder)?;
        match list.binary_search_by_key(&uid, |e| e.0) {
            Ok(i) if list[i].1 == hash => return None,
            Ok(i) => {
                let old = list[i].1;
                if hash == 0 {
                    list.remove(i);
                } else {
                    list[i].1 = hash;
                }
                self.unlink(f, uid, old);
            }
            Err(i) if hash != 0 => list.insert(i, (uid, hash)),
            Err(_) => return None,
        }
        if hash != 0 {
            self.by_hash.entry(hash).or_default().push((f, uid));
        }
        Some(hash)
    }

    /// Removes one message by UID; returns its hash.
    pub fn remove(&mut self, folder: usize, uid: u32) -> Option<u64> {
        let list = self.members.get_mut(folder)?;
        let i = list.binary_search_by_key(&uid, |e| e.0).ok()?;
        let (_, hash) = list.remove(i);
        self.unlink(folder as u16, uid, hash);
        Some(hash)
    }

    /// The folders (by index) holding the message and its UID in each.
    pub fn copies(&self, hash: u64) -> &[(u16, u32)] {
        self.by_hash.get(&hash).map_or(&[], |v| v.as_slice())
    }

    /// A folder's messages: (UID, hash), sorted by UID.
    pub fn members(&self, folder: usize) -> &[(u32, u64)] {
        self.members.get(folder).map_or(&[], |m| m.as_slice())
    }

    pub fn hash_of(&self, folder: usize, uid: u32) -> Option<u64> {
        let list = self.members.get(folder)?;
        list.binary_search_by_key(&uid, |e| e.0).ok().map(|i| list[i].1)
    }
}

/// A message in one folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    pub folder: String,
    pub uid: String,
}

/// A message as an action sees it: the copy the user acted on and the
/// copies the catalog knows.
#[derive(Debug, Clone)]
pub struct Message {
    pub shown: Located,
    pub copies: Vec<Located>,
}

impl Message {
    fn copy_in(&self, folder: &str) -> Option<&Located> {
        std::iter::once(&self.shown).chain(&self.copies).find(|c| c.folder.eq_ignore_ascii_case(folder))
    }

    fn has(&self, folder: &str) -> bool {
        self.copy_in(folder).is_some()
    }

    /// The message as it will be once `steps` are done, for planning the
    /// next action on it; new copies' UIDs are not known, and a shown copy
    /// that is gone has no folder.
    pub fn apply(&mut self, steps: &[Step]) {
        for s in steps {
            let at = |c: &Located| c.folder.eq_ignore_ascii_case(&s.from) && c.uid == s.uid;
            let to = match s.kind {
                StepKind::Copy => {
                    self.copies.push(Located { folder: s.to.clone(), uid: String::new() });
                    continue;
                }
                StepKind::Move => Located { folder: s.to.clone(), uid: String::new() },
                StepKind::Expunge => Located { folder: String::new(), uid: String::new() },
            };
            if at(&self.shown) {
                self.shown = to.clone();
            }
            self.copies.retain(|c| !at(c));
            if !to.folder.is_empty() {
                self.copies.push(to);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    AddLabel(String),
    RemoveLabel(String),
    Archive,
    /// To a real folder: Inbox, Trash, or Junk for Gmail and Fastmail;
    /// any for Proton.
    Move(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Copy,
    Move,
    /// Deleted for good, leaving the message's other copies: moved to
    /// Trash and expunged there, since IMAPX sends a message marked
    /// deleted anywhere else to Trash.
    Expunge,
}

/// One IMAP copy, move, or expunge; `to` is empty for an expunge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub from: String,
    pub uid: String,
    pub to: String,
    pub kind: StepKind,
}

/// Why an action cannot be done here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Gmail without All Mail in IMAP, and nothing else to move to.
    NoStore,
    /// Proton: the message's real folder is not known.
    NoPlace,
    /// Gmail: Archive needs the Inbox label.
    NotInInbox,
    /// In Trash or Junk, labels are not shown.
    InBin,
    /// Not a destination of this account.
    NotAPlace,
    /// Fastmail: a message's last label goes, and there is no Archive to
    /// keep it in.
    NoArchive,
    /// Fastmail: which copies each message has is not known yet.
    Reading,
}

impl Refusal {
    pub fn reason(self) -> &'static str {
        match self {
            Refusal::NoStore => "Show All Mail in IMAP in Gmail's settings to remove a message's last label here",
            Refusal::NoPlace => "Cannot tell which folder this message is in",
            Refusal::NotInInbox => "This message is not in the Inbox",
            Refusal::InBin => "Labels cannot be changed in Trash or Junk",
            Refusal::NotAPlace => "Labels are not folders to move to",
            Refusal::NoArchive => "This account has no Archive folder to keep the message in",
            Refusal::Reading => "Labels are still being read; try again in a moment",
        }
    }
}

/// The IMAP steps for `action` on `msg`. Removing a label is always a
/// move: Camel's real-trash setting sends a message marked deleted outside
/// Trash to Trash, which on Gmail would take it from every label.
pub fn plan(layout: &Layout, special: &SpecialFolders, msg: &Message, action: &Action) -> Result<Vec<Step>, Refusal> {
    let in_bin = layout.class_of(&msg.shown.folder) == Some(Class::Bin);
    let step = |c: &Located, to: &str, copy: bool| Step {
        from: c.folder.clone(),
        uid: c.uid.clone(),
        to: to.to_string(),
        kind: if copy { StepKind::Copy } else { StepKind::Move },
    };
    match layout.model {
        LabelModel::Folders => match action {
            Action::Move(to) => Ok(vec![step(&msg.shown, to, false)]),
            _ => Err(Refusal::NotAPlace),
        },
        LabelModel::Gmail => match action {
            Action::AddLabel(label) => {
                if in_bin {
                    return Err(Refusal::InBin);
                }
                if msg.has(label) {
                    return Ok(Vec::new());
                }
                Ok(vec![step(&msg.shown, label, true)])
            }
            Action::RemoveLabel(label) => {
                if in_bin {
                    return Err(Refusal::InBin);
                }
                let Some(copy) = msg.copy_in(label) else { return Ok(Vec::new()) };
                let to = gmail_elsewhere(layout, msg, label).ok_or(Refusal::NoStore)?;
                Ok(vec![step(copy, &to, false)])
            }
            Action::Archive => {
                let copy = msg.copy_in("INBOX").ok_or(Refusal::NotInInbox)?;
                let to = gmail_elsewhere(layout, msg, "INBOX").ok_or(Refusal::NoStore)?;
                Ok(vec![step(copy, &to, false)])
            }
            Action::Move(to) => {
                if !layout.is_place(to, special) {
                    return Err(Refusal::NotAPlace);
                }
                if to.eq_ignore_ascii_case("INBOX") && !in_bin {
                    if msg.has("INBOX") {
                        return Ok(Vec::new());
                    }
                    return Ok(vec![step(&msg.shown, to, true)]);
                }
                Ok(vec![step(&msg.shown, to, false)])
            }
        },
        LabelModel::ProtonBridge => {
            let place = std::iter::once(&msg.shown)
                .chain(&msg.copies)
                .find(|c| matches!(layout.class_of(&c.folder), Some(Class::Place | Class::Bin)));
            match action {
                Action::AddLabel(label) => {
                    if in_bin {
                        return Err(Refusal::InBin);
                    }
                    if msg.has(label) {
                        return Ok(Vec::new());
                    }
                    Ok(vec![step(place.unwrap_or(&msg.shown), label, true)])
                }
                Action::RemoveLabel(label) => {
                    if in_bin {
                        return Err(Refusal::InBin);
                    }
                    let Some(copy) = msg.copy_in(label) else { return Ok(Vec::new()) };
                    let place = place.ok_or(Refusal::NoPlace)?;
                    Ok(vec![step(copy, &place.folder, false)])
                }
                Action::Archive => {
                    let to = special.archive.clone().ok_or(Refusal::NotAPlace)?;
                    let place = place.ok_or(Refusal::NoPlace)?;
                    if place.folder.eq_ignore_ascii_case(&to) {
                        return Ok(Vec::new());
                    }
                    Ok(vec![step(place, &to, false)])
                }
                Action::Move(to) => {
                    if !layout.is_place(to, special) {
                        return Err(Refusal::NotAPlace);
                    }
                    let place = place.ok_or(Refusal::NoPlace)?;
                    if place.folder.eq_ignore_ascii_case(to) {
                        return Ok(Vec::new());
                    }
                    Ok(vec![step(place, to, false)])
                }
            }
        }
        LabelModel::Fastmail => fastmail_plan(layout, special, msg, action, in_bin),
    }
}

fn expunge(c: &Located) -> Step {
    Step { from: c.folder.clone(), uid: c.uid.clone(), to: String::new(), kind: StepKind::Expunge }
}

/// Fastmail keeps one copy per label, Inbox and Sent among them, and
/// Archive for messages with none. A label goes by expunging its copy; the
/// last one goes to Archive instead, so the message stays in All Mail.
fn fastmail_plan(layout: &Layout, special: &SpecialFolders, msg: &Message, action: &Action, in_bin: bool) -> Result<Vec<Step>, Refusal> {
    let mv = |c: &Located, to: &str| Step { from: c.folder.clone(), uid: c.uid.clone(), to: to.to_string(), kind: StepKind::Move };
    let cp = |c: &Located, to: &str| Step { from: c.folder.clone(), uid: c.uid.clone(), to: to.to_string(), kind: StepKind::Copy };
    let archive = special.archive.as_deref();
    // Copies only planned so far have no UID to act on.
    let archived = archive.and_then(|a| msg.copy_in(a)).filter(|c| !c.uid.is_empty());
    // The shown copy first, unless it is gone.
    let mut homes: Vec<&Located> = Vec::new();
    for c in std::iter::once(&msg.shown).chain(&msg.copies) {
        if !c.folder.is_empty()
            && layout.class_of(&c.folder) != Some(Class::Bin)
            && !homes.iter().any(|h| h.folder.eq_ignore_ascii_case(&c.folder) && h.uid == c.uid)
        {
            homes.push(c);
        }
    }
    let source = homes.iter().copied().find(|h| !h.uid.is_empty()).unwrap_or(&msg.shown);
    let elsewhere = |leaving: &str| homes.iter().any(|h| !h.folder.eq_ignore_ascii_case(leaving));
    let take = |copy: &Located| -> Result<Vec<Step>, Refusal> {
        if copy.uid.is_empty() {
            Ok(Vec::new())
        } else if elsewhere(&copy.folder) {
            Ok(vec![expunge(copy)])
        } else {
            Ok(vec![mv(copy, archive.ok_or(Refusal::NoArchive)?)])
        }
    };
    match action {
        Action::AddLabel(label) => {
            if in_bin {
                return Err(Refusal::InBin);
            }
            if msg.has(label) {
                return Ok(Vec::new());
            }
            // Archive holds only messages without labels.
            Ok(vec![match archived {
                Some(c) => mv(c, label),
                None => cp(source, label),
            }])
        }
        Action::RemoveLabel(label) => {
            if in_bin {
                return Err(Refusal::InBin);
            }
            match msg.copy_in(label) {
                Some(copy) => take(copy),
                None => Ok(Vec::new()),
            }
        }
        Action::Archive => take(msg.copy_in("INBOX").ok_or(Refusal::NotInInbox)?),
        Action::Move(to) => {
            if !layout.is_place(to, special) {
                return Err(Refusal::NotAPlace);
            }
            if in_bin {
                if msg.shown.folder.eq_ignore_ascii_case(to) {
                    return Ok(Vec::new());
                }
                return Ok(vec![mv(&msg.shown, to)]);
            }
            if to.eq_ignore_ascii_case("INBOX") {
                if msg.has("INBOX") {
                    return Ok(Vec::new());
                }
                return Ok(vec![match archived {
                    Some(c) => mv(c, to),
                    None => cp(source, to),
                }]);
            }
            // Trash and Junk: one copy goes there, and the rest are gone,
            // as Fastmail's own delete leaves it.
            let mut steps = vec![mv(source, to)];
            steps.extend(homes.iter().filter(|h| !std::ptr::eq(**h, source) && !h.uid.is_empty()).map(|h| expunge(h)));
            Ok(steps)
        }
    }
}

/// Where Gmail can move a message's copy in `leaving` without the message
/// losing its last label: All Mail, else another label it has.
fn gmail_elsewhere(layout: &Layout, msg: &Message, leaving: &str) -> Option<String> {
    if let Some(store) = layout.store() {
        return Some(store.to_string());
    }
    std::iter::once(&msg.shown)
        .chain(&msg.copies)
        .map(|c| c.folder.as_str())
        .find(|f| !f.eq_ignore_ascii_case(leaving) && matches!(layout.class_of(f), Some(Class::UserLabel | Class::SystemLabel | Class::Important)))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, flags: F) -> FolderNode {
        FolderNode { full_name: name.into(), display_name: name.rsplit('/').next().unwrap().into(), flags, unread: 0, total: 0, children: vec![] }
    }

    fn with_children(mut n: FolderNode, children: Vec<FolderNode>) -> FolderNode {
        n.children = children;
        n
    }

    fn gmail_tree() -> Vec<FolderNode> {
        vec![
            node("INBOX", F::TYPE_INBOX),
            with_children(
                node("[Gmail]", F::NOSELECT),
                vec![
                    node("[Gmail]/All Mail", F::TYPE_ALL),
                    node("[Gmail]/Drafts", F::empty()),
                    node("[Gmail]/Important", F::empty()),
                    node("[Gmail]/Sent Mail", F::empty()),
                    node("[Gmail]/Spam", F::empty()),
                    node("[Gmail]/Starred", F::FLAGGED),
                    node("[Gmail]/Trash", F::empty()),
                ],
            ),
            with_children(node("Work", F::empty()), vec![node("Work/Clients", F::empty())]),
        ]
    }

    fn gmail_special() -> SpecialFolders {
        SpecialFolders {
            sent: Some("[Gmail]/Sent Mail".into()),
            drafts: Some("[Gmail]/Drafts".into()),
            junk: Some("[Gmail]/Spam".into()),
            trash: Some("[Gmail]/Trash".into()),
            ..Default::default()
        }
    }

    fn proton_tree() -> Vec<FolderNode> {
        vec![
            node("INBOX", F::TYPE_INBOX),
            node("Archive", F::TYPE_ARCHIVE),
            node("All Mail", F::TYPE_ALL),
            node("Sent", F::TYPE_SENT),
            node("Spam", F::TYPE_JUNK),
            node("Starred", F::FLAGGED),
            node("Trash", F::TYPE_TRASH),
            with_children(node("Folders", F::NOSELECT), vec![node("Folders/Receipts", F::empty())]),
            with_children(node("Labels", F::NOSELECT), vec![node("Labels/Travel", F::empty())]),
        ]
    }

    fn proton_special() -> SpecialFolders {
        SpecialFolders {
            sent: Some("Sent".into()),
            archive: Some("Archive".into()),
            junk: Some("Spam".into()),
            trash: Some("Trash".into()),
            ..Default::default()
        }
    }

    #[test]
    fn detection() {
        let proton = proton_tree();
        assert_eq!(detect(true, false, None, None), LabelModel::Gmail);
        // Wherever Bridge runs, with a custom domain too.
        assert_eq!(detect(false, false, Some("me@proton.me"), Some(&proton)), LabelModel::ProtonBridge);
        assert_eq!(detect(false, false, Some("me@example.org"), Some(&proton)), LabelModel::ProtonBridge);
        let untyped: Vec<FolderNode> =
            proton.iter().map(|n| FolderNode { flags: F::from_bits_retain(n.flags.bits() & !(0x3f << 10)), ..n.clone() }).collect();
        assert_eq!(detect(false, false, Some("me@PM.me"), Some(&untyped)), LabelModel::ProtonBridge);
        assert_eq!(detect(false, false, Some("me@example.org"), Some(&untyped)), LabelModel::Folders);
        // Lookalikes: a "Labels" that holds messages.
        let plain = vec![node("INBOX", F::TYPE_INBOX), node("Labels", F::empty()), node("Folders", F::NOSELECT)];
        assert_eq!(detect(false, false, Some("me@proton.me"), Some(&plain)), LabelModel::Folders);
        assert_eq!(detect(false, false, Some("me@proton.me"), None), LabelModel::Folders);
        assert_eq!(detect(false, true, Some("me@example.org"), None), LabelModel::Fastmail);
    }

    fn classes(model: LabelModel, tree: &[FolderNode], special: &SpecialFolders) -> Vec<(String, Class)> {
        classify(model, tree, special).into_iter().map(|f| (f.full_name, f.class)).collect()
    }

    #[test]
    fn gmail_classes() {
        let c = classes(LabelModel::Gmail, &gmail_tree(), &gmail_special());
        let of = |n: &str| c.iter().find(|(f, _)| f == n).map(|(_, c)| *c);
        assert_eq!(of("INBOX"), Some(Class::SystemLabel));
        assert_eq!(of("[Gmail]"), None);
        assert_eq!(of("[Gmail]/All Mail"), Some(Class::Store));
        assert_eq!(of("[Gmail]/Trash"), Some(Class::Bin));
        assert_eq!(of("[Gmail]/Spam"), Some(Class::Bin));
        assert_eq!(of("[Gmail]/Sent Mail"), Some(Class::SystemLabel));
        assert_eq!(of("[Gmail]/Drafts"), Some(Class::SystemLabel));
        assert_eq!(of("[Gmail]/Starred"), Some(Class::SystemLabel));
        assert_eq!(of("[Gmail]/Important"), Some(Class::Important));
        let layout = Layout::new(LabelModel::Gmail, classify(LabelModel::Gmail, &gmail_tree(), &gmail_special()));
        assert_eq!(layout.folder("[Gmail]/Important").unwrap().title, "Important");
        assert_eq!(layout.labels().last().map(|f| f.full_name.as_str()), Some("[Gmail]/Important"));
        // Without "\All", or before the roles are known, it is not told apart.
        let unpatched: Vec<FolderNode> = gmail_tree()
            .into_iter()
            .map(|mut n| {
                for c in &mut n.children {
                    c.flags.remove(F::TYPE_ALL);
                }
                n
            })
            .collect();
        let c = classes(LabelModel::Gmail, &unpatched, &gmail_special());
        assert!(!c.iter().any(|(_, k)| *k == Class::Important));
        let c = classes(LabelModel::Gmail, &gmail_tree(), &SpecialFolders::default());
        assert!(!c.iter().any(|(_, k)| *k == Class::Important));
        assert_eq!(of("Work"), Some(Class::UserLabel));
        assert_eq!(of("Work/Clients"), Some(Class::UserLabel));
        let layout = Layout::new(LabelModel::Gmail, classify(LabelModel::Gmail, &gmail_tree(), &gmail_special()));
        assert_eq!(layout.folder("Work/Clients").unwrap().title, "Work/Clients");
        // A folder the user made Trash is a bin.
        let mut s = gmail_special();
        s.trash = Some("Work".into());
        assert_eq!(classes(LabelModel::Gmail, &gmail_tree(), &s).iter().find(|(f, _)| f == "Work").unwrap().1, Class::Bin);
        assert!(classify(LabelModel::Folders, &gmail_tree(), &gmail_special()).is_empty());
    }

    #[test]
    fn proton_classes() {
        let c = classes(LabelModel::ProtonBridge, &proton_tree(), &proton_special());
        let of = |n: &str| c.iter().find(|(f, _)| f == n).map(|(_, c)| *c);
        assert_eq!(of("INBOX"), Some(Class::Place));
        assert_eq!(of("Archive"), Some(Class::Place));
        assert_eq!(of("Sent"), Some(Class::Place));
        assert_eq!(of("All Mail"), Some(Class::Store));
        assert_eq!(of("Starred"), Some(Class::SystemLabel));
        assert_eq!(of("Trash"), Some(Class::Bin));
        assert_eq!(of("Folders"), None);
        assert_eq!(of("Folders/Receipts"), Some(Class::Place));
        assert_eq!(of("Labels/Travel"), Some(Class::UserLabel));
        let layout = Layout::new(LabelModel::ProtonBridge, classify(LabelModel::ProtonBridge, &proton_tree(), &proton_special()));
        assert_eq!(layout.folder("Labels/Travel").unwrap().title, "Travel");
    }

    #[test]
    fn catalog() {
        let mut c = Catalog::new(3);
        assert_eq!(c.set_folder(0, vec![(2, 20), (1, 10), (3, 0)]), vec![10, 20]);
        c.set_folder(1, vec![(7, 10)]);
        assert_eq!(c.copies(10), &[(0, 1), (1, 7)]);
        assert_eq!(c.copies(0), &[]);
        // A changed message, a removed one, an added one.
        assert_eq!(c.add(0, 2, 30), Some(30));
        assert_eq!(c.copies(20), &[]);
        assert_eq!(c.add(0, 2, 30), None);
        assert_eq!(c.remove(1, 7), Some(10));
        assert_eq!(c.copies(10), &[(0, 1)]);
        assert_eq!(c.add(2, 5, 10), Some(10));
        assert_eq!(c.hash_of(2, 5), Some(10));
        // Replacing a folder drops those no longer in it.
        assert_eq!(c.set_folder(0, vec![(2, 30)]), vec![10]);
        assert_eq!(c.copies(10), &[(2, 5)]);
        // Shared Message-IDs share copies.
        c.add(1, 9, 30);
        assert_eq!(c.copies(30).len(), 2);
        // A rebuild keeps folders by name.
        let f = |n: &str| LabelFolder { full_name: n.into(), title: n.into(), class: Class::UserLabel };
        let old = vec![f("A"), f("B"), f("C")];
        let new = vec![f("C"), f("A")];
        let c = c.rebuilt(&old, &new);
        assert_eq!(c.copies(10), &[(0, 5)]);
        assert_eq!(c.copies(30), &[(1, 2)]);
    }

    fn at(folder: &str, uid: &str) -> Located {
        Located { folder: folder.into(), uid: uid.into() }
    }

    fn mv(from: &str, uid: &str, to: &str) -> Step {
        Step { from: from.into(), uid: uid.into(), to: to.into(), kind: StepKind::Move }
    }

    fn cp(from: &str, uid: &str, to: &str) -> Step {
        Step { from: from.into(), uid: uid.into(), to: to.into(), kind: StepKind::Copy }
    }

    fn gone(from: &str, uid: &str) -> Step {
        Step { from: from.into(), uid: uid.into(), to: String::new(), kind: StepKind::Expunge }
    }

    #[test]
    fn gmail_plans() {
        let special = gmail_special();
        let layout = Layout::new(LabelModel::Gmail, classify(LabelModel::Gmail, &gmail_tree(), &special));
        let msg = Message { shown: at("Work", "5"), copies: vec![at("INBOX", "1"), at("Work", "5")] };
        let p = |a: Action| plan(&layout, &special, &msg, &a);
        assert_eq!(p(Action::AddLabel("Work/Clients".into())), Ok(vec![cp("Work", "5", "Work/Clients")]));
        assert_eq!(p(Action::AddLabel("Work".into())), Ok(vec![]));
        assert_eq!(p(Action::RemoveLabel("Work".into())), Ok(vec![mv("Work", "5", "[Gmail]/All Mail")]));
        assert_eq!(p(Action::Archive), Ok(vec![mv("INBOX", "1", "[Gmail]/All Mail")]));
        assert_eq!(p(Action::Move("INBOX".into())), Ok(vec![]));
        assert_eq!(p(Action::Move("[Gmail]/Trash".into())), Ok(vec![mv("Work", "5", "[Gmail]/Trash")]));
        assert_eq!(p(Action::Move("Work/Clients".into())), Err(Refusal::NotAPlace));
        // Not in the Inbox: Archive is refused; Move to Inbox copies.
        let out = Message { shown: at("Work", "5"), copies: vec![at("Work", "5")] };
        assert_eq!(plan(&layout, &special, &out, &Action::Archive), Err(Refusal::NotInInbox));
        assert_eq!(plan(&layout, &special, &out, &Action::Move("INBOX".into())), Ok(vec![cp("Work", "5", "INBOX")]));
        // From Trash, Move to Inbox moves; labels are not changed there.
        let trashed = Message { shown: at("[Gmail]/Trash", "3"), copies: vec![] };
        assert_eq!(plan(&layout, &special, &trashed, &Action::Move("INBOX".into())), Ok(vec![mv("[Gmail]/Trash", "3", "INBOX")]));
        assert_eq!(plan(&layout, &special, &trashed, &Action::AddLabel("Work".into())), Err(Refusal::InBin));
        // All Mail hidden: removal goes to another label, or is refused.
        let hidden = Layout::new(LabelModel::Gmail, layout.folders.iter().filter(|f| f.class != Class::Store).cloned().collect());
        assert_eq!(plan(&hidden, &special, &msg, &Action::RemoveLabel("Work".into())), Ok(vec![mv("Work", "5", "INBOX")]));
        assert_eq!(plan(&hidden, &special, &out, &Action::RemoveLabel("Work".into())), Err(Refusal::NoStore));
    }

    #[test]
    fn proton_plans() {
        let special = proton_special();
        let layout = Layout::new(LabelModel::ProtonBridge, classify(LabelModel::ProtonBridge, &proton_tree(), &special));
        let msg = Message { shown: at("Labels/Travel", "8"), copies: vec![at("INBOX", "4"), at("Labels/Travel", "8")] };
        let p = |a: Action| plan(&layout, &special, &msg, &a);
        assert_eq!(p(Action::RemoveLabel("Labels/Travel".into())), Ok(vec![mv("Labels/Travel", "8", "INBOX")]));
        assert_eq!(p(Action::Archive), Ok(vec![mv("INBOX", "4", "Archive")]));
        assert_eq!(p(Action::Move("Folders/Receipts".into())), Ok(vec![mv("INBOX", "4", "Folders/Receipts")]));
        assert_eq!(p(Action::Move("Trash".into())), Ok(vec![mv("INBOX", "4", "Trash")]));
        assert_eq!(p(Action::Move("All Mail".into())), Err(Refusal::NotAPlace));
        let lost = Message { shown: at("Labels/Travel", "8"), copies: vec![] };
        assert_eq!(plan(&layout, &special, &lost, &Action::RemoveLabel("Labels/Travel".into())), Err(Refusal::NoPlace));
        assert_eq!(plan(&layout, &special, &lost, &Action::Archive), Err(Refusal::NoPlace));
        let inbox = Message { shown: at("INBOX", "4"), copies: vec![] };
        assert_eq!(plan(&layout, &special, &inbox, &Action::AddLabel("Labels/Travel".into())), Ok(vec![cp("INBOX", "4", "Labels/Travel")]));
    }

    fn fastmail_tree() -> Vec<FolderNode> {
        vec![
            node("INBOX", F::TYPE_INBOX),
            node("Archive", F::TYPE_ARCHIVE),
            node("Drafts", F::TYPE_DRAFTS),
            node("Scheduled", F::NOINFERIORS),
            node("Sent", F::TYPE_SENT),
            node("Spam", F::TYPE_JUNK),
            with_children(node("Work", F::empty()), vec![node("Work/Clients", F::empty())]),
            node("Trash", F::TYPE_TRASH),
        ]
    }

    fn fastmail_special() -> SpecialFolders {
        SpecialFolders {
            sent: Some("Sent".into()),
            drafts: Some("Drafts".into()),
            archive: Some("Archive".into()),
            junk: Some("Spam".into()),
            trash: Some("Trash".into()),
            ..Default::default()
        }
    }

    #[test]
    fn fastmail_classes() {
        let special = fastmail_special();
        let c = classes(LabelModel::Fastmail, &fastmail_tree(), &special);
        let of = |n: &str| c.iter().find(|(f, _)| f == n).map(|(_, c)| *c);
        assert_eq!(of("INBOX"), Some(Class::SystemLabel));
        assert_eq!(of("Sent"), Some(Class::SystemLabel));
        assert_eq!(of("Scheduled"), Some(Class::SystemLabel));
        assert_eq!(of("Archive"), Some(Class::Place));
        assert_eq!(of("Trash"), Some(Class::Bin));
        assert_eq!(of("Work"), Some(Class::UserLabel));
        assert_eq!(of("Work/Clients"), Some(Class::UserLabel));
        let layout = Layout::new(LabelModel::Fastmail, classify(LabelModel::Fastmail, &fastmail_tree(), &special));
        assert_eq!(layout.all_mail(), vec!["INBOX", "Archive", "Drafts", "Sent", "Work", "Work/Clients"]);
        assert!(!layout.view_only("Sent"));
        assert!(layout.is_place("Spam", &special) && !layout.is_place("Archive", &special) && !layout.is_place("Scheduled", &special));
    }

    #[test]
    fn fastmail_plans() {
        let special = fastmail_special();
        let layout = Layout::new(LabelModel::Fastmail, classify(LabelModel::Fastmail, &fastmail_tree(), &special));
        let msg = Message { shown: at("Work", "5"), copies: vec![at("INBOX", "1"), at("Work", "5")] };
        let p = |a: Action| plan(&layout, &special, &msg, &a);
        assert_eq!(p(Action::AddLabel("Work/Clients".into())), Ok(vec![cp("Work", "5", "Work/Clients")]));
        assert_eq!(p(Action::AddLabel("Work".into())), Ok(vec![]));
        // Another copy stays: the label's copy is expunged.
        assert_eq!(p(Action::RemoveLabel("Work".into())), Ok(vec![gone("Work", "5")]));
        assert_eq!(p(Action::Archive), Ok(vec![gone("INBOX", "1")]));
        assert_eq!(p(Action::Move("INBOX".into())), Ok(vec![]));
        // Trash: one copy, and no other left behind.
        assert_eq!(p(Action::Move("Trash".into())), Ok(vec![mv("Work", "5", "Trash"), gone("INBOX", "1")]));
        assert_eq!(p(Action::Move("Work/Clients".into())), Err(Refusal::NotAPlace));
        assert_eq!(p(Action::Move("Scheduled".into())), Err(Refusal::NotAPlace));
        // The last copy goes to Archive, and comes back out of it.
        let inbox = Message { shown: at("INBOX", "1"), copies: vec![at("INBOX", "1")] };
        assert_eq!(plan(&layout, &special, &inbox, &Action::Archive), Ok(vec![mv("INBOX", "1", "Archive")]));
        let archived = Message { shown: at("Archive", "9"), copies: vec![at("Archive", "9")] };
        assert_eq!(plan(&layout, &special, &archived, &Action::AddLabel("Work".into())), Ok(vec![mv("Archive", "9", "Work")]));
        assert_eq!(plan(&layout, &special, &archived, &Action::Move("INBOX".into())), Ok(vec![mv("Archive", "9", "INBOX")]));
        assert_eq!(plan(&layout, &special, &archived, &Action::Archive), Err(Refusal::NotInInbox));
        let labelled = Message { shown: at("Work", "5"), copies: vec![at("Work", "5")] };
        assert_eq!(plan(&layout, &special, &labelled, &Action::RemoveLabel("Work".into())), Ok(vec![mv("Work", "5", "Archive")]));
        let mut none = special.clone();
        none.archive = None;
        assert_eq!(plan(&layout, &none, &labelled, &Action::RemoveLabel("Work".into())), Err(Refusal::NoArchive));
        // Sent counts as a place the message is kept.
        let sent = Message { shown: at("Work", "5"), copies: vec![at("Sent", "2"), at("Work", "5")] };
        assert_eq!(plan(&layout, &special, &sent, &Action::RemoveLabel("Work".into())), Ok(vec![gone("Work", "5")]));
        // A label added and the other taken off: the new copy stays.
        let mut one = labelled.clone();
        let add = plan(&layout, &special, &one, &Action::AddLabel("Travel".into())).unwrap();
        one.apply(&add);
        assert_eq!(plan(&layout, &special, &one, &Action::RemoveLabel("Work".into())), Ok(vec![gone("Work", "5")]));
        // Both labels off, shown in the first: the second's copy is the
        // last, and goes to Archive.
        let mut two = Message { shown: at("Work", "5"), copies: vec![at("Work", "5"), at("Work/Clients", "2")] };
        let first = plan(&layout, &special, &two, &Action::RemoveLabel("Work".into())).unwrap();
        assert_eq!(first, vec![gone("Work", "5")]);
        two.apply(&first);
        assert_eq!(plan(&layout, &special, &two, &Action::RemoveLabel("Work/Clients".into())), Ok(vec![mv("Work/Clients", "2", "Archive")]));
        assert_eq!(plan(&layout, &special, &two, &Action::AddLabel("Travel".into())), Ok(vec![cp("Work/Clients", "2", "Travel")]));
        // In Trash: out again by one move; labels are not changed there.
        let trashed = Message { shown: at("Trash", "3"), copies: vec![] };
        assert_eq!(plan(&layout, &special, &trashed, &Action::Move("INBOX".into())), Ok(vec![mv("Trash", "3", "INBOX")]));
        assert_eq!(plan(&layout, &special, &trashed, &Action::AddLabel("Work".into())), Err(Refusal::InBin));
    }
}
