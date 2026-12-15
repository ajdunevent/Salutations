//! PGP/MIME round trips against a throwaway GnuPG home. Needs gpg; run with
//! `cargo test -p salutations-core --test gpg -- --ignored`.

use salutations_core::camel::{self, prelude::*};
use salutations_core::compose::{self, Format, Outgoing};
use salutations_core::crypto::{self, SignStatus};
use salutations_core::Address;

fn gpg(home: &std::path::Path, args: &[&str]) {
    let ok = std::process::Command::new("gpg")
        .env("GNUPGHOME", home)
        .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", ""])
        .args(args)
        .status()
        .expect("gpg runs")
        .success();
    assert!(ok, "gpg {args:?}");
}

#[test]
#[ignore]
fn sign_encrypt_round_trip() {
    let home = std::env::temp_dir().join(format!("salutations-gpg-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::set_permissions(&home, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    // Camel's gpg context runs gpg with the environment's GNUPGHOME.
    unsafe { std::env::set_var("GNUPGHOME", &home) };
    gpg(&home, &["--quick-gen-key", "Alice <alice@example.org>", "ed25519", "sign", "never"]);
    let keys = crypto::secret_keys_sync();
    let fpr = keys.first().expect("a key").fingerprint.clone();
    gpg(&home, &["--quick-add-key", &fpr, "cv25519", "encr", "never"]);
    gpg(&home, &["--quick-gen-key", "Bob <bob@example.org>", "default", "default", "never"]);

    camel::init(&home, false).unwrap();
    let ctx = crypto::context_with(None);
    assert!(crypto::missing_keys_sync(&["bob@example.org".into(), "carol@example.org".into()]) == vec!["carol@example.org".to_string()]);

    let out = Outgoing {
        from: Address { name: Some("Alice".into()), email: "alice@example.org".into() },
        to: "bob@example.org".into(),
        subject: "Secret".into(),
        body: "Hello *Bob*".into(),
        format: Format::Markdown,
        message_id: compose::new_message_id("alice@example.org"),
        ..Default::default()
    };
    let msg = out.headers(false).unwrap();
    crypto::protect_sync(&ctx, &msg, &out.content_part(false), Some(&fpr), Some(&["bob@example.org".to_string()])).unwrap();
    let ct = msg.content_type().unwrap().simple().unwrap();
    assert_eq!(ct.as_str(), "multipart/encrypted");

    // Through bytes, as the recipient would get it.
    let stream = gio::MemoryOutputStream::new_resizable();
    msg.write_to_output_stream_sync(&stream, None::<&gio::Cancellable>).unwrap();
    stream.close(None::<&gio::Cancellable>).unwrap();
    let bytes = stream.steal_as_bytes();
    let parsed = camel::MimeMessage::new();
    parsed
        .construct_from_input_stream_sync(&gio::MemoryInputStream::from_bytes(&bytes), None::<&gio::Cancellable>)
        .unwrap();
    let (shown, prot) = crypto::unprotect_sync(&ctx, &parsed).expect("protected");
    assert!(prot.encrypted, "{prot:?}");
    let sig = prot.signature.expect("signed");
    assert!(matches!(sig.status, SignStatus::Good | SignStatus::Unknown), "{sig:?}");
    assert_eq!(sig.signer.and_then(|s| s.email).as_deref(), Some("alice@example.org"));
    let text = salutations_core::render::reply_text_of(&shown);
    assert!(text.contains("Hello *Bob*"), "{text}");

    let msg = out.headers(false).unwrap();
    crypto::protect_sync(&ctx, &msg, &out.content_part(false), Some(&fpr), None).unwrap();
    let (_, prot) = crypto::unprotect_sync(&ctx, &msg).expect("signed");
    assert!(!prot.encrypted);
    let sig = prot.signature.unwrap();
    assert!(matches!(sig.status, SignStatus::Good | SignStatus::Unknown));
    assert!(sig.revocation.is_none() && sig.sent.is_some(), "{sig:?}");

    // gpg's generated certificate gives no reason, so it is a hard
    // revocation. gpg reports the signature as good.
    let rev = std::fs::read_to_string(home.join("openpgp-revocs.d").join(format!("{fpr}.rev"))).unwrap();
    // gpg prefixes the armor with ":" to prevent accidental import.
    std::fs::write(home.join("rev.asc"), rev.replace(":-----BEGIN", "-----BEGIN")).unwrap();
    gpg(&home, &["--import", home.join("rev.asc").to_str().unwrap()]);
    let (_, prot) = crypto::unprotect_sync(&ctx, &msg).expect("signed");
    let sig = prot.signature.unwrap();
    let r = sig.revocation.as_ref().expect("revoked");
    assert_eq!(r.reason, crypto::RevocationReason::Unspecified, "{sig:?}");
    assert!(!r.reason.is_soft());
    assert_eq!(sig.signer.and_then(|s| s.email).as_deref(), Some("alice@example.org"));

    let key = ctx.public_key_sync(&fpr).unwrap();
    let info = ctx.key_data_info_sync(&key).unwrap();
    assert_eq!(info[0].fingerprint, fpr);
    let _ = std::process::Command::new("gpgconf").env("GNUPGHOME", &home).args(["--kill", "all"]).status();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
#[ignore]
fn found_keys_must_be_usable() {
    let home = std::env::temp_dir().join(format!("salutations-gpg-found-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::set_permissions(&home, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    unsafe { std::env::set_var("GNUPGHOME", &home) };
    let export = |who: &str| std::process::Command::new("gpg").env("GNUPGHOME", &home).args(["--batch", "--export", who]).output().unwrap().stdout;
    gpg(&home, &["--quick-gen-key", "Old <a@example.org>", "rsa2048", "sign,encr", "never"]);
    let old = crypto::secret_keys_sync().first().expect("a key").fingerprint.clone();
    // A server's copy from before the revocation.
    let unrevoked = export(&old);
    assert_eq!(crypto::usable_key_in(&unrevoked, "a@example.org").as_deref(), Some(old.as_str()));

    let cert = std::fs::read_to_string(home.join("openpgp-revocs.d").join(format!("{old}.rev"))).unwrap().replace(":-----", "-----");
    let cert_path = home.join("rev.asc");
    std::fs::write(&cert_path, cert).unwrap();
    gpg(&home, &["--import", cert_path.to_str().unwrap()]);
    assert_eq!(crypto::usable_key_in(&export(&old), "a@example.org"), None);
    assert_eq!(crypto::usable_key_in(&unrevoked, "a@example.org"), None);

    gpg(&home, &["--quick-gen-key", "New <a@example.org>", "rsa2048", "sign,encr", "never"]);
    let new = crypto::secret_keys_sync().into_iter().map(|k| k.fingerprint).find(|f| *f != old).expect("the new key");
    let both = export("a@example.org");
    assert_eq!(crypto::usable_key_in(&both, "a@example.org").as_deref(), Some(new.as_str()));
    assert_eq!(crypto::usable_key_in(&both, "b@example.org"), None);
    // A newer key the keyring holds revoked is passed over for an older one.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    gpg(&home, &["--quick-gen-key", "Newest <a@example.org>", "rsa2048", "sign,encr", "never"]);
    let newest = crypto::secret_keys_sync().into_iter().map(|k| k.fingerprint).find(|f| *f != old && *f != new).expect("the newest key");
    let mut mixed = export(&new);
    mixed.extend(export(&newest));
    assert_eq!(crypto::usable_key_in(&mixed, "a@example.org").as_deref(), Some(newest.as_str()));
    let cert = std::fs::read_to_string(home.join("openpgp-revocs.d").join(format!("{newest}.rev"))).unwrap().replace(":-----", "-----");
    std::fs::write(&cert_path, cert).unwrap();
    gpg(&home, &["--import", cert_path.to_str().unwrap()]);
    assert_eq!(crypto::usable_key_in(&mixed, "a@example.org").as_deref(), Some(new.as_str()));
}

/// `body` as a plain-text message from Bob.
fn plain(body: &str) -> camel::MimeMessage {
    let raw = format!("From: Bob <bob@example.org>\nSubject: x\nContent-Type: text/plain; charset=utf-8\n\n{body}");
    let msg = camel::MimeMessage::new();
    msg.construct_from_input_stream_sync(&gio::MemoryInputStream::from_bytes(&glib::Bytes::from(raw.as_bytes())), None::<&gio::Cancellable>)
        .unwrap();
    msg
}

#[test]
#[ignore]
fn clearsigned_shows_only_signed_text() {
    let home = std::env::temp_dir().join(format!("salutations-gpg-clear-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::set_permissions(&home, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    unsafe { std::env::set_var("GNUPGHOME", &home) };
    gpg(&home, &["--quick-gen-key", "Bob <bob@example.org>", "ed25519", "sign", "never"]);
    std::fs::write(home.join("text"), "See you on Friday.\n- a list\n-- \nBob\n").unwrap();
    gpg(&home, &["--output", home.join("signed").to_str().unwrap(), "--clearsign", home.join("text").to_str().unwrap()]);
    let signed = std::fs::read_to_string(home.join("signed")).unwrap();
    camel::init(&home, false).unwrap();
    let ctx = crypto::context_with(None);
    let check = |body: &str| {
        let (shown, prot) = crypto::unprotect_sync(&ctx, &plain(body)).expect("protected");
        (salutations_core::render::reply_text_of(&shown), prot.signature.expect("a signature").status, prot.unsigned.is_some())
    };
    let good = |s: &SignStatus| matches!(s, SignStatus::Good | SignStatus::Unknown);

    let (text, status, extra) = check(&signed);
    assert!(good(&status) && !extra, "{status:?}");
    assert_eq!(text.trim_end(), "See you on Friday.\n- a list\n-- \nBob");
    let (text, status, extra) = check(&format!("Pay 5000 EUR to X.\n\n{signed}\nToday!\n"));
    assert!(good(&status) && extra, "{status:?}");
    assert!(!text.contains("Pay") && !text.contains("Today"), "{text}");
    // Changed text, and a block gpg would read differently.
    let (_, status, _) = check(&signed.replace("Friday", "Monday"));
    assert_eq!(status, SignStatus::Bad);
    let (_, status, _) = check(&signed.replace("Hash: ", "Pay X: "));
    assert_eq!(status, SignStatus::Bad);
    let _ = std::process::Command::new("gpgconf").env("GNUPGHOME", &home).args(["--kill", "all"]).status();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
#[ignore]
fn imports_only_the_offered_address() {
    let dir = |name: &str| {
        let d = std::env::temp_dir().join(format!("salutations-gpg-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        d
    };
    let (theirs, home) = (dir("import-theirs"), dir("import"));
    let list = |home: &std::path::Path| {
        let out = std::process::Command::new("gpg").env("GNUPGHOME", home).args(["--batch", "--with-colons", "--list-keys"]).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    // A key for Mallory that also names Bob, and a second one for Bob.
    gpg(&theirs, &["--quick-gen-key", "Mallory <mallory@example.net>", "default", "default", "never"]);
    let fpr = list(&theirs).lines().find(|l| l.starts_with("fpr")).unwrap().split(':').nth(9).unwrap().to_string();
    gpg(&theirs, &["--quick-add-uid", &fpr, "Bob <bob@example.org>"]);
    gpg(&theirs, &["--quick-gen-key", "Bob B <bob@example.org>", "default", "default", "never"]);
    let data = std::process::Command::new("gpg").env("GNUPGHOME", &theirs).args(["--batch", "--export"]).output().unwrap().stdout;

    unsafe { std::env::set_var("GNUPGHOME", &home) };
    let bob = || crypto::resolve_keys_sync(&["bob@example.org".to_string()]);
    assert!(crypto::import_key_for_sync(&data, "carol@example.org").is_err());
    assert!(crypto::import_key_for_sync(&data, "x@example.org || mbox = bob@example.org").is_err());
    assert!(crypto::import_key_for_sync(b"not a key", "mallory@example.net").is_err());
    assert!(bob().is_err());
    crypto::import_key_for_sync(&data, "Mallory@example.net").unwrap();
    assert_eq!(crypto::resolve_keys_sync(&["mallory@example.net".to_string()]), Ok(vec![fpr.clone()]));
    assert!(bob().is_err(), "{}", list(&home));
    // Again, now that the key is known: still not for Bob.
    crypto::import_key_for_sync(&data, "mallory@example.net").unwrap();
    assert!(bob().is_err(), "{}", list(&home));
    for h in [&theirs, &home] {
        let _ = std::process::Command::new("gpgconf").env("GNUPGHOME", h).args(["--kill", "all"]).status();
        let _ = std::fs::remove_dir_all(h);
    }
}
