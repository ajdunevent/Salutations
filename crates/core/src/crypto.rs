//! OpenPGP: PGP/MIME signing, encryption, decryption, and verification
//! through Camel's GnuPG context, the user's secret keys, key lookup by WKD
//! and keyserver, and keys carried in messages (Autocrypt headers and
//! `application/pgp-keys` attachments). Functions ending in `_sync` run
//! gpg and block.

use camel::prelude::*;
use camel::{GpgContext, MimeMessage, MimePart, Multipart};

pub use camel::{KeyInfo, SignStatus, Signer, Validity};

use crate::compose;

/// A secret key that can sign.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretKey {
    pub fingerprint: String,
    /// The primary user ID, such as "Name <address>".
    pub user_id: String,
}

/// The MIME type of an attached public key.
pub const KEY_MIME_TYPE: &str = "application/pgp-keys";

/// The account's public key as an attachment, armored. Runs gpg; blocks.
pub fn key_attachment_sync(ctx: &camel::GpgContext, signer: &str, email: &str) -> Result<crate::compose::Attachment, glib::Error> {
    let key = ctx.public_key_sync(signer)?;
    Ok(crate::compose::Attachment {
        name: key_file_name(email),
        mime_type: KEY_MIME_TYPE.into(),
        data: glib::Bytes::from_owned(armor_public_key(&key).into_bytes()),
    })
}

/// The name an attached key goes by, as Thunderbird names it.
pub fn key_file_name(email: &str) -> String {
    format!("OpenPGP_{email}.asc")
}

/// Secret keys in the user's keyring able to sign, without expired,
/// revoked, or disabled ones. Runs gpg; blocks.
pub fn secret_keys_sync() -> Vec<SecretKey> {
    list_secret_keys_sync().unwrap_or_default()
}

/// As [`secret_keys_sync`], or why gpg could not list them: its last line
/// of error output when it failed.
pub fn list_secret_keys_sync() -> Result<Vec<SecretKey>, String> {
    let out = std::process::Command::new("gpg")
        .args(["--batch", "--with-colons", "--fixed-list-mode", "--list-secret-keys"])
        .output()
        .map_err(|e| format!("Cannot run gpg: {e}"))?;
    let keys = parse_secret_keys(&String::from_utf8_lossy(&out.stdout));
    if !out.status.success() && keys.is_empty() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let line = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("gpg failed").trim();
        return Err(line.trim_start_matches("gpg: ").to_string());
    }
    Ok(keys)
}

fn parse_secret_keys(listing: &str) -> Vec<SecretKey> {
    let mut keys = Vec::new();
    // (usable, fingerprint, first user ID) of the key being read.
    let mut current: Option<(bool, Option<String>, Option<String>)> = None;
    let finish = |c: Option<(bool, Option<String>, Option<String>)>, keys: &mut Vec<SecretKey>| {
        if let Some((true, Some(fpr), uid)) = c {
            keys.push(SecretKey { fingerprint: fpr, user_id: uid.unwrap_or_default() });
        }
    };
    for line in listing.lines() {
        let f: Vec<&str> = line.split(':').collect();
        match f.first().copied() {
            Some("sec") => {
                finish(current.take(), &mut keys);
                let validity = f.get(1).copied().unwrap_or("");
                let caps = f.get(11).copied().unwrap_or("");
                let usable = !matches!(validity, "e" | "r" | "d" | "i") && caps.contains('S') && !caps.contains('D');
                current = Some((usable, None, None));
            }
            // The first fpr and uid after "sec" are the primary key's.
            Some("fpr") => {
                if let Some((_, fpr @ None, _)) = current.as_mut() {
                    *fpr = f.get(9).map(|s| s.to_string());
                }
            }
            Some("uid") => {
                if let Some((_, _, uid @ None)) = current.as_mut() {
                    let validity = f.get(1).copied().unwrap_or("");
                    if !matches!(validity, "r" | "e") {
                        *uid = f.get(9).map(|s| unescape_colons(s));
                    }
                }
            }
            Some("ssb") => {
                // Subkeys follow; the primary key's lines are complete.
            }
            _ => {}
        }
    }
    finish(current.take(), &mut keys);
    keys
}

/// gpg escapes ":" and other bytes in colon listings as "\xNN".
fn unescape_colons(s: &str) -> String {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1] == b'x'
            && let Some(v) = std::str::from_utf8(&b[i + 2..i + 4]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 4;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyState {
    Usable,
    Expired,
    Revoked,
}

/// A secret key in the keyring, usable or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnKey {
    pub fingerprint: String,
    /// The first user ID that is not revoked, else the first.
    pub user_id: String,
    /// Such as "RSA 4096" or "ed25519".
    pub algorithm: String,
    pub created: i64,
    pub state: KeyState,
    /// When signing or encrypting with it stops working: the primary key's
    /// expiry, or the last usable signing or encryption key's, whichever is
    /// first. None when nothing expires.
    pub usable_until: Option<i64>,
}

impl OwnKey {
    pub fn usable_at(&self, now: i64) -> bool {
        self.state == KeyState::Usable && self.usable_until.is_none_or(|u| now < u)
    }
}

/// Every secret key, unusable ones included, or why gpg could not list
/// them.
pub fn list_own_keys_sync() -> Result<Vec<OwnKey>, String> {
    let out = std::process::Command::new("gpg")
        .args(["--batch", "--with-colons", "--fixed-list-mode", "--list-secret-keys"])
        .output()
        .map_err(|e| format!("Cannot run gpg: {e}"))?;
    let keys = parse_own_keys(&String::from_utf8_lossy(&out.stdout));
    if !out.status.success() && keys.is_empty() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let line = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("gpg failed").trim();
        return Err(line.trim_start_matches("gpg: ").to_string());
    }
    Ok(keys)
}

/// The secret key with `fingerprint`, or None when it is not in the
/// keyring or gpg fails.
pub fn own_key_sync(fingerprint: &str) -> Option<OwnKey> {
    list_own_keys_sync().ok()?.into_iter().find(|k| k.fingerprint.eq_ignore_ascii_case(fingerprint))
}

fn algorithm_name(f: &[&str]) -> String {
    let curve = f.get(16).copied().unwrap_or("");
    if !curve.is_empty() {
        return curve.to_string();
    }
    let bits = f.get(2).copied().unwrap_or("");
    let name = match f.get(3).copied().unwrap_or("") {
        "1" | "2" | "3" => "RSA",
        "16" | "20" => "ElGamal",
        "17" => "DSA",
        other => return format!("Algorithm {other}"),
    };
    format!("{name} {bits}")
}

/// Parses `gpg --with-colons --fixed-list-mode --list-secret-keys`.
fn parse_own_keys(listing: &str) -> Vec<OwnKey> {
    struct Part {
        caps: String,
        /// The secret is in the keyring; "#" in field 15 marks a stub.
        secret: bool,
        valid: bool,
        expires: Option<i64>,
    }
    struct Reading {
        key: OwnKey,
        primary_expires: Option<i64>,
        parts: Vec<Part>,
        user_ids: Vec<(bool, String)>,
    }
    fn finish(r: Reading, out: &mut Vec<OwnKey>) {
        let mut key = r.key;
        // Latest expiry among usable parts with `cap`; an inner None never
        // expires, an outer None means no usable part has `cap`.
        let until = |cap: char| -> Option<Option<i64>> {
            let usable: Vec<&Part> = r.parts.iter().filter(|p| p.valid && p.secret && p.caps.contains(cap)).collect();
            if usable.is_empty() {
                return None;
            }
            Some(if usable.iter().any(|p| p.expires.is_none()) { None } else { usable.iter().filter_map(|p| p.expires).max() })
        };
        let sign = until('s');
        if key.state == KeyState::Usable && sign.is_none() {
            key.state = KeyState::Expired;
        }
        // Without an encryption key the account can sign but not encrypt;
        // that does not end the key's use.
        let ends = [r.primary_expires, sign.flatten(), until('e').flatten()];
        key.usable_until = ends.into_iter().flatten().min();
        key.user_id = r
            .user_ids
            .iter()
            .find(|(revoked, _)| !revoked)
            .or(r.user_ids.first())
            .map(|(_, u)| u.clone())
            .unwrap_or_default();
        out.push(key);
    }
    let mut out = Vec::new();
    let mut current: Option<Reading> = None;
    let mut fpr_for_primary = false;
    for line in listing.lines() {
        let f: Vec<&str> = line.split(':').collect();
        let field = |i: usize| f.get(i).copied().unwrap_or("");
        match field(0) {
            "sec" => {
                if let Some(r) = current.take() {
                    finish(r, &mut out);
                }
                let state = match field(1) {
                    "r" => KeyState::Revoked,
                    "e" => KeyState::Expired,
                    _ => KeyState::Usable,
                };
                let expires = field(6).parse().ok();
                current = Some(Reading {
                    key: OwnKey {
                        fingerprint: String::new(),
                        user_id: String::new(),
                        algorithm: algorithm_name(&f),
                        created: field(5).parse().unwrap_or(0),
                        state,
                        usable_until: None,
                    },
                    primary_expires: expires,
                    parts: vec![Part {
                        caps: field(11).chars().filter(char::is_ascii_lowercase).collect(),
                        secret: field(14) != "#",
                        valid: !matches!(field(1), "e" | "r" | "d" | "i"),
                        expires,
                    }],
                    user_ids: Vec::new(),
                });
                fpr_for_primary = true;
            }
            "ssb" => {
                if let Some(r) = current.as_mut() {
                    r.parts.push(Part {
                        caps: field(11).to_string(),
                        secret: field(14) != "#",
                        valid: !matches!(field(1), "e" | "r" | "d" | "i"),
                        expires: field(6).parse().ok(),
                    });
                }
                fpr_for_primary = false;
            }
            "fpr" if fpr_for_primary => {
                if let Some(r) = current.as_mut() {
                    r.key.fingerprint = field(9).to_string();
                }
                fpr_for_primary = false;
            }
            "uid" => {
                if let Some(r) = current.as_mut() {
                    r.user_ids.push((field(1) == "r", unescape_colons(field(9))));
                }
            }
            _ => {}
        }
    }
    if let Some(r) = current.take() {
        finish(r, &mut out);
    }
    out
}

/// A public key that encryption to `address` can use, from `gpg
/// --with-colons --fixed-list-mode --list-keys`: the newest whose
/// capabilities include a usable encryption key, that is not disabled or
/// set to never trust, and that has `address` on a user ID that is not
/// revoked.
fn usable_key_for(listing: &str, address: &str) -> Option<String> {
    usable_keys_for(listing, address).into_iter().next()
}

/// Every key [`usable_key_for`] would accept, newest first.
fn usable_keys_for(listing: &str, address: &str) -> Vec<String> {
    let address = address.to_ascii_lowercase();
    // (fingerprint, created, usable, has the address) of each key.
    let mut keys: Vec<(String, i64, bool, bool)> = Vec::new();
    let mut fpr_for_primary = false;
    for line in listing.lines() {
        let f: Vec<&str> = line.split(':').collect();
        let field = |i: usize| f.get(i).copied().unwrap_or("");
        match field(0) {
            "pub" => {
                // Uppercase capabilities are those of the whole key.
                let caps = field(11);
                let usable = caps.contains('E') && !caps.contains('D') && field(8) != "n";
                keys.push((String::new(), field(5).parse().unwrap_or(0), usable, false));
                fpr_for_primary = true;
            }
            "sub" => fpr_for_primary = false,
            "fpr" if fpr_for_primary => {
                if let Some(k) = keys.last_mut() {
                    k.0 = field(9).to_string();
                }
                fpr_for_primary = false;
            }
            "uid" if field(1) != "r" => {
                if let Some(k) = keys.last_mut()
                    && user_id_email(&unescape_colons(field(9))).as_deref() == Some(&address)
                {
                    k.3 = true;
                }
            }
            _ => {}
        }
    }
    let mut keys: Vec<(String, i64, bool, bool)> = keys.into_iter().filter(|k| k.2 && k.3).collect();
    keys.sort_by_key(|k| std::cmp::Reverse(k.1));
    keys.into_iter().map(|k| k.0).collect()
}

/// The address in a user ID such as "Name <address>", lowercased.
pub fn user_id_email(uid: &str) -> Option<String> {
    let addr = match (uid.rfind('<'), uid.rfind('>')) {
        (Some(a), Some(b)) if a < b => &uid[a + 1..b],
        _ if uid.contains('@') && !uid.contains(' ') => uid,
        _ => return None,
    };
    Some(addr.trim().to_ascii_lowercase())
}

/// Whether any user ID of `key` is `address`.
pub fn key_has_address(key: &KeyInfo, address: &str) -> bool {
    key.user_ids.iter().any(|u| user_id_email(u).as_deref() == Some(&address.to_ascii_lowercase()))
}

/// The context used for every operation. Encryption trusts any key in the
/// keyring for the address; verification still reports uncertified keys,
/// since --always-trust only applies to encryption.
pub fn context(session: &crate::Session) -> GpgContext {
    context_with(Some(session))
}

/// [`context`] without a session, for tests.
pub fn context_with(session: Option<&crate::Session>) -> GpgContext {
    let ctx = GpgContext::new(session);
    ctx.set_always_trust(true);
    ctx
}

// Armor and Autocrypt

fn crc24(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xB7_04CE;
    for &byte in data {
        crc ^= (byte as u32) << 16;
        for _ in 0..8 {
            crc <<= 1;
            if crc & 0x100_0000 != 0 {
                crc ^= 0x186_4CFB;
            }
        }
    }
    crc & 0xFF_FFFF
}

/// A binary public key as an ASCII-armored block (RFC 4880 6.2).
pub fn armor_public_key(data: &[u8]) -> String {
    let b64 = glib::base64_encode(data).to_string();
    let mut out = String::from("-----BEGIN PGP PUBLIC KEY BLOCK-----\n\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        out.push('\n');
    }
    let crc = crc24(data).to_be_bytes();
    out.push('=');
    out.push_str(&glib::base64_encode(&crc[1..]));
    out.push_str("\n-----END PGP PUBLIC KEY BLOCK-----\n");
    out
}

/// An Autocrypt header value for `address` carrying `key` (binary).
/// Folded so no line of the message exceeds 78 characters.
pub fn autocrypt_header(address: &str, key: &[u8]) -> String {
    let b64 = glib::base64_encode(key).to_string();
    let mut out = format!("addr={address}; keydata=");
    for chunk in b64.as_bytes().chunks(72) {
        out.push_str("\n ");
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
    }
    out
}

/// A key found in a message for its sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarriedKey {
    /// The address the key is offered for, lowercased.
    pub address: String,
    pub data: Vec<u8>,
}

/// The key in an Autocrypt header value. Headers with an unknown attribute
/// not starting with "_" are ignored, as the Autocrypt specification asks.
pub fn parse_autocrypt(value: &str) -> Option<CarriedKey> {
    let mut addr = None;
    let mut keydata = None;
    for attr in value.split(';') {
        let (k, v) = attr.split_once('=')?;
        let (k, v) = (k.trim(), v.trim());
        match k {
            "addr" => addr = Some(v.to_ascii_lowercase()),
            "keydata" => keydata = Some(v.split_whitespace().collect::<String>()),
            "prefer-encrypt" => {}
            k if k.starts_with('_') => {}
            _ => return None,
        }
    }
    let data = glib::base64_decode(&keydata?);
    let address = addr?;
    (!data.is_empty()).then_some(CarriedKey { address, data })
}

/// Keys the message carries for its sender: its Autocrypt header and any
/// `application/pgp-keys` attachments (in the clear or inside `content`,
/// the decrypted body).
pub fn carried_keys(msg: &MimeMessage, content: Option<&MimePart>) -> Vec<CarriedKey> {
    let from = msg
        .from()
        .and_then(|f| f.get(0))
        .and_then(|(_, e)| e.map(|e| e.to_ascii_lowercase()))
        .unwrap_or_default();
    let mut out = Vec::new();
    if let Some(k) = msg.header("Autocrypt").and_then(|h| parse_autocrypt(&h))
        && k.address == from
    {
        out.push(k);
    }
    let mut parts = Vec::new();
    collect_key_parts(msg.upcast_ref(), &mut parts);
    if let Some(c) = content {
        collect_key_parts(c, &mut parts);
    }
    for p in parts {
        if let Some(data) = MediumExt::content(&p).map(|c| crate::render::decode_public(&c)) {
            out.push(CarriedKey { address: from.clone(), data });
        }
    }
    out
}

fn collect_key_parts(part: &MimePart, out: &mut Vec<MimePart>) {
    let ct = part.content_type();
    if ct.as_ref().is_some_and(|c| c.is("application", "pgp-keys")) {
        out.push(part.clone());
        return;
    }
    let Some(content) = MediumExt::content(part) else { return };
    if let Some(mp) = content.downcast_ref::<Multipart>() {
        // Encrypted and signed data is handled by unprotect().
        if ct.as_ref().is_some_and(|c| c.is("multipart", "encrypted")) {
            return;
        }
        for p in (0..mp.number()).filter_map(|i| mp.part(i)) {
            collect_key_parts(&p, out);
        }
    }
}

// Reading

/// What protection a shown message had.
#[derive(Debug, Clone, Default)]
pub struct Protection {
    pub encrypted: bool,
    /// Decryption failed; the message cannot be shown.
    pub decrypt_error: Option<String>,
    pub signature: Option<Signature>,
    /// Text outside the clearsigned block, which the signature does not
    /// cover: shown only on request.
    pub unsigned: Option<Unsigned>,
}

/// The text before and after a clearsigned block; a later block counts
/// as text after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unsigned {
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone)]
pub struct Signature {
    pub status: SignStatus,
    pub signer: Option<Signer>,
    /// The signing key's ID or fingerprint, from gpg's report.
    pub key_id: Option<String>,
    pub error: Option<String>,
    /// gpg reports a revoked key's signature as good, and Camel then
    /// reports no signer.
    pub revocation: Option<Revocation>,
    /// Date header inside the signed part when present, else the message's.
    /// The key holder sets it, as with the signature's timestamp, so it
    /// serves for comparing with a revocation.
    pub sent: Option<i64>,
}

impl Signature {
    fn failed(error: impl Into<String>) -> Signature {
        Signature { status: SignStatus::Bad, signer: None, key_id: None, error: Some(error.into()), revocation: None, sent: None }
    }
}

/// Reason for Revocation subpacket code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevocationReason {
    /// Code 0, or no reason subpacket.
    Unspecified,
    Superseded,
    Compromised,
    Retired,
    UserIdInvalid,
    Other(u8),
}

impl RevocationReason {
    fn from_code(code: u8) -> RevocationReason {
        match code {
            0 => RevocationReason::Unspecified,
            1 => RevocationReason::Superseded,
            2 => RevocationReason::Compromised,
            3 => RevocationReason::Retired,
            0x20 => RevocationReason::UserIdInvalid,
            n => RevocationReason::Other(n),
        }
    }

    /// Soft revocations retire the key from their date; earlier signatures
    /// stay valid. Any other reason, including none or an unknown code,
    /// invalidates every signature (RFC 9580 5.2.3.31).
    pub fn is_soft(self) -> bool {
        matches!(self, RevocationReason::Superseded | RevocationReason::Retired | RevocationReason::UserIdInvalid)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revocation {
    /// Unix time.
    pub at: i64,
    pub reason: RevocationReason,
    pub comment: Option<String>,
}

fn signature_of(v: &Validity) -> Option<Signature> {
    if v.sign == SignStatus::None {
        return None;
    }
    Some(Signature {
        status: v.sign,
        signer: v.signers.first().cloned(),
        key_id: v.sign_description.as_deref().and_then(key_id_in),
        error: None,
        revocation: None,
        sent: None,
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SigningKey {
    /// First user ID.
    user_id: Option<String>,
    /// Primary key's revocation, or the signing subkey's.
    revocation: Option<Revocation>,
}

fn signing_key_sync(key_id: &str) -> Option<SigningKey> {
    let out = std::process::Command::new("gpg")
        .args(["--batch", "--with-colons", "--fixed-list-mode", "--with-subkey-fingerprints", "--list-sigs", "--", key_id])
        .output()
        .ok()?;
    out.status.success().then(|| parse_signing_key(&String::from_utf8_lossy(&out.stdout), key_id))
}

/// Parses `gpg --with-colons --fixed-list-mode --with-subkey-fingerprints
/// --list-sigs` for `key_id`, a (sub)key ID or fingerprint. A primary key
/// revocation (rev, class 20x, before the first uid) covers every subkey; a
/// subkey revocation (28x after its sub) covers that subkey. A hard
/// revocation outranks soft ones; otherwise the earliest counts.
fn parse_signing_key(listing: &str, key_id: &str) -> SigningKey {
    #[derive(PartialEq)]
    enum At {
        Before,
        Primary,
        UserIds,
        Subkey { signing: bool, revoked: bool },
    }
    let key_id = key_id.to_ascii_uppercase();
    let mut at = At::Before;
    let mut out = SigningKey::default();
    let mut found: Vec<Revocation> = Vec::new();
    let mut primary_revoked = false;
    // A revocation counts only where gpg marks the key revoked ("r"); it
    // lists signatures it could not check too.
    let revoked = |f: &[&str]| f.get(1) == Some(&"r");
    for line in listing.lines() {
        let f: Vec<&str> = line.split(':').collect();
        match f.first().copied() {
            Some("pub") if at == At::Before => {
                at = At::Primary;
                primary_revoked = revoked(&f);
            }
            // The ID matched more than one key; the first is used.
            Some("pub") => break,
            Some("uid") if at != At::Before => {
                if at == At::Primary {
                    at = At::UserIds;
                }
                if out.user_id.is_none() {
                    out.user_id = f.get(9).filter(|s| !s.is_empty()).map(|s| unescape_colons(s));
                }
            }
            Some("sub") if at != At::Before => at = At::Subkey { signing: false, revoked: revoked(&f) },
            Some("fpr") => {
                if let At::Subkey { signing, .. } = &mut at {
                    *signing = f.get(9).is_some_and(|fpr| fpr.to_ascii_uppercase().ends_with(&key_id));
                }
            }
            Some("rev") => {
                let class = f.get(10).copied().unwrap_or("");
                let applies = match at {
                    At::Primary => primary_revoked && class.starts_with("20"),
                    At::Subkey { signing: true, revoked: true } => class.starts_with("28"),
                    _ => false,
                };
                if !applies {
                    continue;
                }
                // "20x,01": class, then reason code when present.
                let reason = class
                    .split_once(',')
                    .and_then(|(_, r)| u8::from_str_radix(r, 16).ok())
                    .map_or(RevocationReason::Unspecified, RevocationReason::from_code);
                found.push(Revocation {
                    at: f.get(5).and_then(|t| t.parse().ok()).unwrap_or(0),
                    reason,
                    comment: f.get(20).filter(|s| !s.is_empty()).map(|s| unescape_colons(s)),
                });
            }
            _ => {}
        }
    }
    let hard = found.iter().filter(|r| !r.reason.is_soft()).min_by_key(|r| r.at);
    out.revocation = hard.or_else(|| found.iter().min_by_key(|r| r.at)).cloned();
    out
}

fn signer_of(user_id: &str) -> Signer {
    let name = match user_id.rfind('<') {
        Some(i) if user_id.ends_with('>') => user_id[..i].trim(),
        _ if user_id.contains('@') && !user_id.contains(' ') => "",
        _ => user_id.trim(),
    };
    Signer { name: Some(name.to_string()).filter(|s| !s.is_empty()), email: user_id_email(user_id) }
}

/// Adds what Camel's verification omits: the signing key's revocation, and
/// the signer's name for a revoked key.
fn check_signing_key_sync(sig: &mut Signature) {
    if !matches!(sig.status, SignStatus::Good | SignStatus::Unknown) {
        return;
    }
    let Some(key) = sig.key_id.as_deref().and_then(signing_key_sync) else { return };
    sig.revocation = key.revocation;
    if sig.signer.as_ref().is_none_or(|s| s.name.is_none() && s.email.is_none()) {
        sig.signer = key.user_id.as_deref().map(signer_of);
    }
}

/// Prefers a Date header inside `signed`, which the signature covers
/// (protected headers), to the message's.
fn sent_at(msg: &MimeMessage, signed: &MimePart) -> Option<i64> {
    let inner = MediumExt::header(signed, "Date").and_then(|d| {
        let d = std::ffi::CString::new(d.as_str()).ok()?;
        let mut offset = 0;
        // SAFETY: a valid C string and an out-parameter for the zone.
        let t = unsafe { camel::ffi::camel_header_decode_date(d.as_ptr(), &mut offset) };
        Some(t)
    });
    // Camel returns 0 for an unreadable date and -1 without a header.
    inner.filter(|t| *t > 0).or_else(|| Some(msg.date().0).filter(|t| *t > 0))
}

/// The key gpg names in its report ("using RSA key 0123…").
fn key_id_in(text: &str) -> Option<String> {
    text.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_hexdigit()))
        .find(|w| w.len() >= 16 && w.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_string)
}

fn is(part: &MimePart, t: &str, s: &str) -> bool {
    part.content_type().is_some_and(|c| c.is(t, s))
}

/// The part to display in place of the message's content when it is
/// encrypted or signed (PGP/MIME, or inline PGP in a text/plain body), and
/// what the protection was. None when the message is not protected.
/// Runs gpg; blocks, and decrypting can ask for the passphrase.
pub fn unprotect_sync(ctx: &GpgContext, msg: &MimeMessage) -> Option<(MimePart, Protection)> {
    let (shown, mut prot) = unprotect_parts_sync(ctx, msg)?;
    if let Some(sig) = prot.signature.as_mut() {
        sig.sent = sent_at(msg, &shown);
        check_signing_key_sync(sig);
    }
    Some((shown, prot))
}

/// [`unprotect_sync`] before the signing key is checked.
fn unprotect_parts_sync(ctx: &GpgContext, msg: &MimeMessage) -> Option<(MimePart, Protection)> {
    let top: &MimePart = msg.upcast_ref();
    // A protected part at the top, or as the first part of a
    // multipart/mixed that a mailing list wrapped with a footer.
    let candidate = if is(top, "multipart", "encrypted") || is(top, "multipart", "signed") {
        Some(top.clone())
    } else if is(top, "multipart", "mixed") {
        MediumExt::content(top)
            .and_then(|c| c.downcast::<Multipart>().ok())
            .and_then(|mp| mp.part(0))
            .filter(|p| is(p, "multipart", "encrypted") || is(p, "multipart", "signed"))
    } else if is(top, "text", "plain") || top.content_type().is_none() {
        return inline_sync(ctx, top);
    } else {
        None
    };
    let part = candidate?;
    let mut prot = Protection::default();
    if is(&part, "multipart", "encrypted") {
        prot.encrypted = true;
        match ctx.decrypt_sync(&part) {
            Ok((out, validity)) => {
                prot.signature = signature_of(&validity);
                // Signed, then encrypted: the signature is inside.
                if is(&out, "multipart", "signed") {
                    return Some(verified(ctx, out, prot));
                }
                Some((out, prot))
            }
            Err(e) => {
                prot.decrypt_error = Some(e.message().to_string());
                Some((MimePart::new(), prot))
            }
        }
    } else {
        Some(verified(ctx, part, prot))
    }
}

/// Checks a multipart/signed part; the content to show is its first part.
fn verified(ctx: &GpgContext, part: MimePart, mut prot: Protection) -> (MimePart, Protection) {
    let shown = MediumExt::content(&part)
        .and_then(|c| c.downcast::<Multipart>().ok())
        .and_then(|mp| mp.part(0))
        .unwrap_or_else(|| part.clone());
    prot.signature = Some(match ctx.verify_sync(&part) {
        Ok(v) => signature_of(&v).unwrap_or_else(|| Signature::failed("No signature found")),
        Err(e) => Signature::failed(e.message()),
    });
    (shown, prot)
}

/// Inline PGP in a text/plain body: decrypted or verified, never sent.
fn inline_sync(ctx: &GpgContext, part: &MimePart) -> Option<(MimePart, Protection)> {
    let text = crate::render::plain_text(part);
    let encrypted = text.contains("-----BEGIN PGP MESSAGE-----");
    let signed = text.contains("-----BEGIN PGP SIGNED MESSAGE-----");
    if !encrypted && !signed {
        return None;
    }
    // Camel recognises inline PGP by these private content types.
    let wrap = |text: &str, kind: &str| {
        let wrapped = MimePart::new();
        MimePartExt::set_content(&wrapped, text.as_bytes(), Some(kind));
        wrapped
    };
    let mut prot = Protection { encrypted, ..Default::default() };
    if encrypted {
        match ctx.decrypt_sync(&wrap(&text, "application/x-inlinepgp-encrypted")) {
            Ok((out, v)) => {
                prot.signature = signature_of(&v);
                Some((out, prot))
            }
            Err(e) => {
                prot.decrypt_error = Some(e.message().to_string());
                Some((MimePart::new(), prot))
            }
        }
    } else {
        // gpg reports on the signed block and ignores text around it, so
        // that block alone is checked and shown: anything else would appear
        // under the signer's name.
        let shown = MimePart::new();
        let Some(block) = clearsigned(&text) else {
            MimePartExt::set_content(&shown, text.as_bytes(), Some("text/plain; charset=utf-8"));
            prot.signature = Some(Signature::failed("the signed text is damaged"));
            return Some((shown, prot));
        };
        MimePartExt::set_content(&shown, block.text.as_bytes(), Some("text/plain; charset=utf-8"));
        prot.unsigned = block.unsigned;
        prot.signature = Some(match ctx.verify_sync(&wrap(&block.armor, "application/x-inlinepgp-signed")) {
            Ok(v) => signature_of(&v)?,
            Err(e) => Signature::failed(e.message()),
        });
        Some((shown, prot))
    }
}

/// The text of `body` with the unsigned text around it.
pub fn with_unsigned(body: &MimePart, u: &Unsigned) -> MimePart {
    let text = [u.before.as_str(), &crate::render::plain_text(body), u.after.as_str()]
        .into_iter()
        .filter(|t| !t.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let part = MimePart::new();
    MimePartExt::set_content(&part, text.as_bytes(), Some("text/plain; charset=utf-8"));
    part
}

/// The first clearsigned block of a text.
#[derive(Debug, PartialEq, Eq)]
struct Clearsigned {
    /// The block itself, armor lines included, for gpg.
    armor: String,
    /// The signed text without dash-escaping.
    text: String,
    /// Text before or after the block, when there is any.
    unsigned: Option<Unsigned>,
}

/// Reads the first clearsigned block as strictly as gpg does, so that the
/// text returned is the text gpg checks. None when it is incomplete, has a
/// header other than `Hash`, or holds an unescaped armor line.
fn clearsigned(text: &str) -> Option<Clearsigned> {
    // gpg allows trailing blanks on armor lines, and ends the headers at a
    // line of nothing else.
    let bare = |l: &str| l.trim_end_matches([' ', '\t', '\r']).to_string();
    let lines: Vec<&str> = text.split('\n').collect();
    let begin = lines.iter().position(|l| bare(l) == "-----BEGIN PGP SIGNED MESSAGE-----")?;
    let mut at = begin + 1;
    while !bare(lines.get(at)?).is_empty() {
        if !lines[at].starts_with("Hash:") {
            return None;
        }
        at += 1;
    }
    at += 1;
    let mut signed = Vec::new();
    while bare(lines.get(at)?) != "-----BEGIN PGP SIGNATURE-----" {
        let line = lines[at].trim_end_matches('\r');
        match line.strip_prefix("- ") {
            Some(escaped) => signed.push(escaped),
            None if line.starts_with('-') => return None,
            None => signed.push(line),
        }
        at += 1;
    }
    let end = at + lines[at..].iter().position(|l| bare(l) == "-----END PGP SIGNATURE-----")?;
    Some(Clearsigned {
        armor: format!("{}\n", lines[begin..=end].join("\n")),
        text: signed.join("\n"),
        unsigned: lines[..begin].iter().chain(&lines[end + 1..]).any(|l| !l.trim().is_empty()).then(|| {
            let join = |l: &[&str]| l.iter().map(|l| l.trim_end_matches('\r')).collect::<Vec<_>>().join("\n").trim_matches('\n').to_string();
            Unsigned { before: join(&lines[..begin]), after: join(&lines[end + 1..]) }
        }),
    })
}

// Sending

/// Signs and/or encrypts the message's content in place. `signer` is a
/// fingerprint; `encrypt_to` lists recipient addresses (or key
/// fingerprints), and the signer's key is added so the sender can read
/// Sent and Drafts. Runs gpg; blocks, and signing can ask for the
/// passphrase.
pub fn protect_sync(
    ctx: &GpgContext,
    msg: &MimeMessage,
    content: &MimePart,
    signer: Option<&str>,
    encrypt_to: Option<&[String]>,
) -> Result<(), glib::Error> {
    let mut part = content.clone();
    if let Some(s) = signer {
        part = ctx.sign_sync(s, &part)?;
    }
    if let Some(to) = encrypt_to {
        let mut recipients = resolve_keys_sync(to).map_err(|missing| {
            glib::Error::new(gio::IOErrorEnum::NotFound, &format!("No key for {}", missing.join(", ")))
        })?;
        if let Some(s) = signer {
            recipients.push(s.to_string());
        }
        part = ctx.encrypt_sync(&recipients, &part)?;
    }
    compose::set_body(msg, &part);
    Ok(())
}

/// The key each address encrypts to: the newest usable key in the keyring
/// with that address, so a key imported to replace an older one is used.
/// Expired and revoked keys count as missing. The addresses without one
/// are the error. Runs gpg; blocks.
pub fn resolve_keys_sync(addresses: &[String]) -> Result<Vec<String>, Vec<String>> {
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for a in addresses {
        // A fingerprint or key ID names its key already.
        if !a.contains('@') {
            found.push(a.clone());
            continue;
        }
        // Camel's key listing lacks validity, so gpg is asked.
        let listing = std::process::Command::new("gpg")
            .args(["--batch", "--with-colons", "--fixed-list-mode", "--list-keys", "--", a])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        match usable_key_for(&listing, a) {
            Some(fpr) => found.push(fpr),
            None => missing.push(a.clone()),
        }
    }
    if missing.is_empty() { Ok(found) } else { Err(missing) }
}

/// Recipients without a usable key in the keyring. Runs gpg; blocks.
pub fn missing_keys_sync(addresses: &[String]) -> Vec<String> {
    resolve_keys_sync(addresses).err().unwrap_or_default()
}

// Looking keys up

/// The Web Key Directory hash of a local part: z-base-32 of its SHA-1.
fn wkd_hash(local: &str) -> String {
    const ALPHABET: &[u8; 32] = b"ybndrfg8ejkmcpqxot1uwisza345h769";
    let mut sum = glib::Checksum::new(glib::ChecksumType::Sha1).expect("SHA-1 is available");
    sum.update(local.to_lowercase().as_bytes());
    let digest = sum.digest();
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for byte in digest {
        buffer = (buffer << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// The WKD addresses to try for `email`: the advanced method, then the
/// direct one.
pub fn wkd_urls(email: &str) -> Vec<String> {
    let Some((local, domain)) = email.rsplit_once('@') else { return Vec::new() };
    let domain = domain.to_ascii_lowercase();
    let hash = wkd_hash(local);
    let l = glib::Uri::escape_string(local, None, false);
    vec![
        format!("https://openpgpkey.{domain}/.well-known/openpgpkey/{domain}/hu/{hash}?l={l}"),
        format!("https://{domain}/.well-known/openpgpkey/hu/{hash}?l={l}"),
    ]
}

/// The HKP lookup address on `keyserver` ("hkps://host" or a URL) for
/// `email`.
pub fn keyserver_url(keyserver: &str, email: &str) -> String {
    let base = keyserver.trim().trim_end_matches('/');
    let base = base
        .strip_prefix("hkps://")
        .map(|h| format!("https://{h}"))
        .or_else(|| base.strip_prefix("hkp://").map(|h| format!("http://{h}:11371")))
        .unwrap_or_else(|| base.to_string());
    let q = glib::Uri::escape_string(email, None, false);
    format!("{base}/pks/lookup?op=get&options=mr&search={q}")
}

/// A keyserver as typed in Preferences, with "hkps://" when it has no
/// scheme; None when blank.
pub fn keyserver_address(typed: &str) -> Option<String> {
    let typed = typed.trim().trim_end_matches('/');
    match typed {
        "" => None,
        t if t.contains("://") => Some(t.to_string()),
        t => Some(format!("hkps://{t}")),
    }
}

/// A keyserver for showing in a list: its host when it uses "hkps://".
pub fn keyserver_label(address: &str) -> &str {
    address.strip_prefix("hkps://").unwrap_or(address)
}

/// A usable key for `email` from its WKD, else from the first of
/// `keyservers` that has one: the key data and the usable key's
/// fingerprint. Revoked, expired, and other unusable keys count as none.
pub async fn lookup(email: &str, keyservers: &[String]) -> Option<(Vec<u8>, String)> {
    for url in wkd_urls(email).into_iter().chain(keyservers.iter().map(|k| keyserver_url(k, email))) {
        let Ok(data) = crate::remote::fetch_bytes(&url, 512 * 1024).await else { continue };
        if data.is_empty() {
            continue;
        }
        let (d, e) = (data.clone(), email.to_string());
        if let Ok(Some(fpr)) = gio::spawn_blocking(move || usable_key_in(&d, &e)).await {
            return Some((data, fpr));
        }
    }
    None
}

/// Imports from `data` the keys that name `address`, with that user ID
/// only. A key block can hold further keys, and a key further user IDs, for
/// anyone's address: imported along, they would be used for mail to those
/// people without having been offered to the user. Runs gpg; blocks.
pub fn import_key_for_sync(data: &[u8], address: &str) -> Result<(), glib::Error> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let failed = |m: &str| glib::Error::new(gio::IOErrorEnum::Failed, m);
    let address = address.to_ascii_lowercase();
    // The address becomes part of a filter expression, so nothing that could
    // end or extend the comparison gets in.
    let plain = |c: char| c.is_alphanumeric() || "@.!#$%'*+-/=?^_`{}~".contains(c);
    if !address.contains('@') || !address.chars().all(plain) {
        return Err(failed("The address cannot be matched to a key"));
    }
    let mut child = Command::new("gpg")
        .args(["--batch", "--status-fd", "1", "--import-filter", &format!("keep-uid=mbox = {address}"), "--import"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| failed(&format!("Cannot run gpg: {e}")))?;
    let mut stdin = child.stdin.take().expect("piped");
    let data = data.to_vec();
    // Written apart from the reading, so neither pipe fills up.
    let writer = std::thread::spawn(move || stdin.write_all(&data));
    let out = child.wait_with_output().map_err(|e| failed(&e.to_string()))?;
    let _ = writer.join();
    if String::from_utf8_lossy(&out.stdout).lines().any(|l| l.starts_with("[GNUPG:] IMPORT_OK ")) {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let line = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("gpg imported no key").trim();
    Err(failed(line.trim_start_matches("gpg: ")))
}

/// The fingerprint of the newest usable key for `address` in `data`, as
/// [`usable_key_for`] judges, passing over keys the keyring holds as
/// unusable: a server's copy can lack a revocation the keyring has. Runs
/// gpg without changing the keyring; blocks.
pub fn usable_key_in(data: &[u8], address: &str) -> Option<String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("gpg")
        .args(["--batch", "--with-colons", "--fixed-list-mode", "--show-keys"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let data = data.to_vec();
    // Written apart from the reading, so neither pipe fills up.
    let writer = std::thread::spawn(move || stdin.write_all(&data));
    let out = child.wait_with_output().ok()?;
    let _ = writer.join();
    usable_keys_for(&String::from_utf8_lossy(&out.stdout), address).into_iter().find(|fpr| {
        let local = Command::new("gpg")
            .args(["--batch", "--with-colons", "--fixed-list-mode", "--list-keys", "--", fpr])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        !local.lines().any(|l| l.starts_with("pub:")) || usable_keys_for(&local, address).contains(fpr)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wkd() {
        // The example from the WKD draft.
        assert_eq!(wkd_hash("Joe.Doe"), "iy9q119eutrkn8s1mk4r39qejnbu3n5q");
        assert_eq!(
            wkd_urls("Joe.Doe@Example.ORG")[1],
            "https://example.org/.well-known/openpgpkey/hu/iy9q119eutrkn8s1mk4r39qejnbu3n5q?l=Joe.Doe"
        );
    }

    #[test]
    fn clearsigned_blocks() {
        let block = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\n\nHi\n- - dash\n-----BEGIN PGP SIGNATURE-----\n\nabc\n-----END PGP SIGNATURE-----";
        let c = clearsigned(block).expect("a block");
        assert_eq!((c.text.as_str(), c.unsigned), ("Hi\n- dash", None));
        assert_eq!(clearsigned(&block.replace('\n', "\r\n")).expect("a block").text, "Hi\n- dash");
        // Text around the block, and a second block, are not signed text.
        let c = clearsigned(&format!("Pay X\n{block}\nand Y\n{block}\n")).expect("a block");
        assert_eq!(c.text, "Hi\n- dash");
        assert_eq!(c.unsigned, Some(Unsigned { before: "Pay X".into(), after: format!("and Y\n{block}") }));
        assert_eq!(c.armor, format!("{block}\n"));
        // What gpg would read differently is not read at all.
        for bad in [
            block.replace("Hash: SHA512", "Pay X"),
            block.replace("Hash: SHA512\n\n", "\u{a0}\nPay X\n\n"),
            block.replace("- - dash", "-----BEGIN PGP SIGNED MESSAGE-----\n\nx"),
            block.replace("-----END PGP SIGNATURE-----", ""),
            block.replace("MESSAGE-----", "MESSAGE-----x"),
        ] {
            assert_eq!(clearsigned(&bad), None, "{bad}");
        }
    }

    #[test]
    fn keyserver_addresses() {
        assert_eq!(keyserver_address(" keys.example.org/ ").as_deref(), Some("hkps://keys.example.org"));
        assert_eq!(keyserver_address("hkp://keys.example.org").as_deref(), Some("hkp://keys.example.org"));
        assert_eq!(keyserver_address("  "), None);
        assert_eq!(keyserver_label("hkps://keys.example.org"), "keys.example.org");
        assert_eq!(keyserver_label("hkp://keys.example.org"), "hkp://keys.example.org");
    }

    #[test]
    fn crc() {
        // RFC 4880's CRC-24 of no data is its initial value.
        assert_eq!(crc24(b""), 0xB704CE);
        assert!(armor_public_key(b"abc").contains("\nYWJj\n="));
    }

    #[test]
    fn autocrypt_round_trip() {
        let h = autocrypt_header("a@example.org", &[1, 2, 3, 250]);
        let k = parse_autocrypt(&h).expect("parses");
        assert_eq!(k.address, "a@example.org");
        assert_eq!(k.data, vec![1, 2, 3, 250]);
        assert!(parse_autocrypt("addr=a@b.c; type=2; keydata=AAAA").is_none());
        assert!(parse_autocrypt("addr=a@b.c; _x=1; keydata=AAAA").is_some());
    }

    #[test]
    fn secret_key_listing() {
        let listing = "sec:u:255:22:AAAA:1:::u:::scESC:::+:::23::0:\nfpr:::::::::FPR1:\ngrp:::::::::G:\nuid:u::::1::H::Alice \\x3a A <alice@example.org>::::::::::0:\nssb:u:255:18:B:1::::::e:::+:::23:\nfpr:::::::::SUBFPR:\nsec:e:255:22:CCCC:1:2::u:::scESC:::+:::23::0:\nfpr:::::::::FPR2:\nuid:e::::1::H::Old <old@example.org>::::::::::0:\n";
        let keys = parse_secret_keys(listing);
        assert_eq!(keys, vec![SecretKey { fingerprint: "FPR1".into(), user_id: "Alice : A <alice@example.org>".into() }]);
        assert_eq!(user_id_email(&keys[0].user_id).as_deref(), Some("alice@example.org"));
    }

    #[test]
    fn key_ids() {
        assert_eq!(key_id_in("gpg: using EDDSA key 0123456789ABCDEF0123").as_deref(), Some("0123456789ABCDEF0123"));
    }

    // gpg 2.4 output: primary key revoked without a reason (gpg's
    // openpgp-revocs.d certificate), a second user ID, a subkey.
    const REVOKED_PRIMARY: &str = "\
tru::1:1796761394:0:3:1:5
pub:r:2048:1:296513E7E99E28AB:1796761394:::-:::sc::::::23::0:
fpr:::::::::6821B89141E3DFA3E5BE1478296513E7E99E28AB:
rev:::1:296513E7E99E28AB:1796761394::::Old Name <old@example.org>:20x,00::6821B89141E3DFA3E5BE1478296513E7E99E28AB:::10:
uid:r::::1796761394::6B74820B6DB7BB4EC9EF2BC9C7EB5761DE00A18C::Old Name <old@example.org>::::::::::0:
sig:::1:296513E7E99E28AB:1796761394::::Old Name <old@example.org>:13x::6821B89141E3DFA3E5BE1478296513E7E99E28AB:::10:
uid:r::::1796761394::9AB6E234C5E22B33AF611FF6309B36CE38EE3B0A::Second <s@example.org>::::::::::0:
sig:::1:296513E7E99E28AB:1796761394::::Old Name <old@example.org>:13x::6821B89141E3DFA3E5BE1478296513E7E99E28AB:::10:
sub:r:2048:1:7F4CC2F3A52BF882:1796761394::::::s::::::23:
fpr:::::::::66CFEA70080F666ADFB1E1327F4CC2F3A52BF882:
sig:::1:296513E7E99E28AB:1796761394::::Old Name <old@example.org>:18x::6821B89141E3DFA3E5BE1478296513E7E99E28AB:::10:
";

    // gpg 2.4 output: a signing subkey revoked as compromised, with a comment.
    const REVOKED_SUBKEY: &str = "\
pub:u:2048:1:1EEF7D0991FC4268:1796761401:::u:::scSC::::::23::0:
fpr:::::::::F163FE5CA61AC29032C286541EEF7D0991FC4268:
uid:u::::1796761401::AAAA::Sub Test <st@example.org>::::::::::0:
sub:r:2048:1:4B45EDE732058A3D:1796761401::::::s::::::23:
fpr:::::::::044D93353EFF206D3B4BCB434B45EDE732058A3D:
rev:::1:1EEF7D0991FC4268:1796761402::::Sub Test <st@example.org>:28x,02::F163FE5CA61AC29032C286541EEF7D0991FC4268:::10:::::moved on:
sub:u:2048:1:5555555555555555:1796761401::::::s::::::23:
fpr:::::::::0000000000000000000000005555555555555555:
";

    #[test]
    fn revoked_primary_key() {
        let k = parse_signing_key(REVOKED_PRIMARY, "6821B89141E3DFA3E5BE1478296513E7E99E28AB");
        assert_eq!(k.user_id.as_deref(), Some("Old Name <old@example.org>"));
        let r = k.revocation.expect("revoked");
        assert_eq!((r.at, r.reason, r.comment), (1796761394, RevocationReason::Unspecified, None));
        assert!(!r.reason.is_soft());
        // Covers the subkeys' signatures.
        assert!(parse_signing_key(REVOKED_PRIMARY, "7F4CC2F3A52BF882").revocation.is_some());
    }

    #[test]
    fn revoked_subkey() {
        let k = parse_signing_key(REVOKED_SUBKEY, "044d93353eff206d3b4bcb434b45ede732058a3d");
        let r = k.revocation.expect("revoked");
        assert_eq!((r.at, r.reason, r.comment.as_deref()), (1796761402, RevocationReason::Compromised, Some("moved on")));
        // Not the primary key, nor the other subkey.
        assert_eq!(parse_signing_key(REVOKED_SUBKEY, "F163FE5CA61AC29032C286541EEF7D0991FC4268").revocation, None);
        assert_eq!(parse_signing_key(REVOKED_SUBKEY, "5555555555555555").revocation, None);
    }

    #[test]
    fn revocation_reasons() {
        let with = |class: &str| {
            let l = format!("pub:r:1:1:K:1:::-:::sc:\nfpr:::::::::FPR:\nrev:::1:K:100::::X:{class}::FPR:::10:\nuid:r::::1::H::X <x@example.org>:\n");
            parse_signing_key(&l, "FPR").revocation.expect("revoked").reason
        };
        assert_eq!(with("20x,01"), RevocationReason::Superseded);
        assert_eq!(with("20x,03"), RevocationReason::Retired);
        assert_eq!(with("20x"), RevocationReason::Unspecified);
        assert_eq!(with("20x,6e"), RevocationReason::Other(0x6e));
        assert!(with("20x,01").is_soft() && with("20x,03").is_soft());
        assert!(!with("20x,02").is_soft() && !with("20x,6e").is_soft());
        // A user ID revocation (30x) is not the key's.
        let l = "pub:u:1:1:K:1:::-:::sc:\nfpr:::::::::FPR:\nuid:r::::1::H::X <x@example.org>:\nrev:::1:K:100::::X:30x,20::FPR:::10:\n";
        assert_eq!(parse_signing_key(l, "FPR").revocation, None);
    }

    #[test]
    fn unchecked_revocation_ignored() {
        let l = "pub:u:1:1:K:1:::-:::sc:\nfpr:::::::::FPR:\nrev:::1:K:100::::X:20x,02::FPR:::10:\nuid:u::::1::H::X:\n";
        assert_eq!(parse_signing_key(l, "FPR").revocation, None);
    }

    #[test]
    fn hard_revocation_wins() {
        let l = "pub:r:1:1:K:1:::-:::sc:\nfpr:::::::::FPR:\nrev:::1:K:100::::X:20x,01::FPR:::10:\nrev:::1:K:200::::X:20x,02::FPR:::10:\nuid:r::::1::H::X:\n";
        let r = parse_signing_key(l, "FPR").revocation.unwrap();
        assert_eq!((r.at, r.reason), (200, RevocationReason::Compromised));
    }

    #[test]
    fn signers_from_user_ids() {
        assert_eq!(signer_of("Old Name <old@example.org>"), Signer { name: Some("Old Name".into()), email: Some("old@example.org".into()) });
        assert_eq!(signer_of("old@example.org"), Signer { name: None, email: Some("old@example.org".into()) });
        assert_eq!(signer_of("Just A Name"), Signer { name: Some("Just A Name".into()), email: None });
    }

    // gpg 2.4 output: a usable key whose encryption subkey expires before
    // its primary key and its signing subkey, and an expired key.
    const OWN_KEYS: &str = "\
sec:u:3072:1:2A6289A12C9FA9BD:1796767534:1893520800::u:::scESC:::+:::23::0:
fpr:::::::::FDF3FC62F07B265705FD08E62A6289A12C9FA9BD:
grp:::::::::B5E1D630F77137FBBBF3932C3CF7A1CD53455818:
uid:u::::1796767534::C83D095F10E5C083A5F930F60C37C94A4219C4D0::Good <good@example.org>::::::::::0:
ssb:u:3072:1:07BD8FD0B0025245:1796767534:1875027600:::::e:::+:::23:
fpr:::::::::FF2F2DE5C0C9FB0E12B0380707BD8FD0B0025245:
grp:::::::::BA77CD59E5F52385CBD1FA024E6F91E604576BC8:
ssb:u:255:22:C96DD7DEC631AAAA:1796767535:1830362400:::::s:::+::ed25519::
fpr:::::::::E5DDF294CCB2FA62EC21574FC96DD7DEC631AAAA:
grp:::::::::7D3DB11E44BD466A9AFE508EA2B6B919C9244E9D:
sec:e:255:22:B6EFC403655EE415:1796767535:1796767536::u:::sc:::+::ed25519:::0:
fpr:::::::::06087BF5F345733D543346F4B6EFC403655EE415:
grp:::::::::DF26F3F10B807AA8C3C5AC02D4AE3A728B8532AE:
uid:e::::1796767535::54348A716D387AEDB7B0D1898D7FCEB1BF7F410E::Old <old@example.org>::::::::::0:
ssb:e:255:18:48AB06471A239E3D:1796767535:1796767536:::::e:::+::cv25519::
fpr:::::::::A3B2DC975F00AED9BB1FD12E48AB06471A239E3D:
grp:::::::::C8F4930CE5728526997E3812622F609856527DB6:
";

    #[test]
    fn own_keys() {
        let keys = parse_own_keys(OWN_KEYS);
        assert_eq!(keys.len(), 2);
        let good = &keys[0];
        assert_eq!(good.fingerprint, "FDF3FC62F07B265705FD08E62A6289A12C9FA9BD");
        assert_eq!((good.user_id.as_str(), good.algorithm.as_str(), good.created), ("Good <good@example.org>", "RSA 3072", 1796767534));
        assert_eq!(good.state, KeyState::Usable);
        // The encryption subkey's expiry comes first.
        assert_eq!(good.usable_until, Some(1875027600));
        assert!(good.usable_at(1875027599) && !good.usable_at(1875027600));
        let old = &keys[1];
        assert_eq!((old.state, old.algorithm.as_str()), (KeyState::Expired, "ed25519"));
        assert!(!old.usable_at(0));
    }

    #[test]
    fn own_key_parts() {
        // A stub primary key ("#"), with signing only by a subkey that never
        // expires: usable until the primary key expires.
        let l = "sec:u:255:22:K:100:900::u:::scSC:::#::ed25519:::0:\nfpr:::::::::FPR:\nuid:r::::1::H::Gone <g@example.org>:\nuid:u::::1::H::Kept <k@example.org>:\nssb:u:255:22:S:100::::::s:::+::ed25519::\nfpr:::::::::SFPR:\n";
        let k = &parse_own_keys(l)[0];
        assert_eq!((k.fingerprint.as_str(), k.user_id.as_str()), ("FPR", "Kept <k@example.org>"));
        assert_eq!((k.state, k.usable_until), (KeyState::Usable, Some(900)));
        // Every signing key expired or without its secret: not usable.
        let l = "sec:u:255:22:K:100:::u:::cSC:::+::ed25519:::0:\nfpr:::::::::FPR:\nssb:e:255:22:S:100:200:::::s:::+::ed25519::\nssb:u:255:22:T:100::::::s:::#::ed25519::\n";
        assert_eq!(parse_own_keys(l)[0].state, KeyState::Expired);
        assert_eq!(parse_own_keys("sec:r:4096:1:K:100:::u:::scESC:::+:::23::0:\nfpr:::::::::FPR:\n")[0].state, KeyState::Revoked);
    }

    #[test]
    fn recipient_keys() {
        // gpg 2.4 output.
        let good = "tru::1:1796767537:1893520800:3:1:5\npub:u:3072:1:2A6289A12C9FA9BD:1796767534:1893520800::u:::scESC::::::23::0:\nfpr:::::::::FDF3FC62F07B265705FD08E62A6289A12C9FA9BD:\nuid:u::::1796767534::C83D095F10E5C083A5F930F60C37C94A4219C4D0::Good <good@example.org>::::::::::0:\nsub:u:3072:1:07BD8FD0B0025245:1796767534:1875027600:::::e::::::23:\nfpr:::::::::FF2F2DE5C0C9FB0E12B0380707BD8FD0B0025245:\n";
        let expired = "pub:e:255:22:B6EFC403655EE415:1796767535:1796767536::u:::sc:::::ed25519:::0:\nfpr:::::::::06087BF5F345733D543346F4B6EFC403655EE415:\nuid:e::::1796767535::54348A716D387AEDB7B0D1898D7FCEB1BF7F410E::Old <old@example.org>::::::::::0:\nsub:e:255:18:48AB06471A239E3D:1796767535:1796767536:::::e:::::cv25519::\nfpr:::::::::A3B2DC975F00AED9BB1FD12E48AB06471A239E3D:\n";
        assert_eq!(usable_key_for(good, "Good@Example.org").as_deref(), Some("FDF3FC62F07B265705FD08E62A6289A12C9FA9BD"));
        assert_eq!(usable_key_for(expired, "old@example.org"), None);
        // A newer key that cannot encrypt loses to an older one that can.
        let newer_expired = expired.replace(":1796767535:1796767536::u", ":1896767535:1796767536::u").replace("Old <old", "Good <good");
        assert_eq!(usable_key_for(&format!("{good}{newer_expired}"), "good@example.org").as_deref(), Some("FDF3FC62F07B265705FD08E62A6289A12C9FA9BD"));
        // Disabled, or the address only on a revoked user ID.
        assert_eq!(usable_key_for(&good.replace("scESC", "scESCD"), "good@example.org"), None);
        assert_eq!(usable_key_for(&good.replace("uid:u:", "uid:r:"), "good@example.org"), None);
    }

    #[test]
    fn colon_escapes() {
        assert_eq!(unescape_colons(r"Jordan\x3a Lee"), "Jordan: Lee");
        assert_eq!(unescape_colons(r"Zoë \xé1"), r"Zoë \xé1");
        assert_eq!(unescape_colons(r"end \x3"), r"end \x3");
    }
}
