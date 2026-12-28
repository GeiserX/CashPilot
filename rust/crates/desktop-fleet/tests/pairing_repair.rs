//! Startup repair of a publication that stopped between its `config.json` marker and
//! its `pairing.json` write (Go `internal/config/pairing.go:102-112`, which has none).

use cashpilot_desktop_app::traits::{
    FakeCatalogProvider, FakeContainerRuntime, FakeLanFence, FakePairingEnroller,
    FakeSchedulerProvider, FakeServiceRegistrar, FakeUpstreamProvider,
};
use cashpilot_desktop_app::{
    DesktopApp, Engines, FakeFirewall, FakeKeychain, Keychain, KeychainError, NoopEventSink,
    StartupOptions,
};
use cashpilot_desktop_fleet::{PairingStore, PairingStoreError, PublicationRepair};
use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, DesktopConfig, LEGACY_1X_FILES, PAIRING_FILE, PairingCredential,
    detect_desktop_1x, load_config,
};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_LEGACY_ENROL, ACCOUNT_PAIRING, FALLBACK_PAIRING, FALLBACK_PAIRING_ALT, KEYRING_SERVICE,
    Secret,
};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

const OLD: &str = "http://192.168.1.10:8080";
const NEW: &str = "http://192.168.1.20:8080";

fn cred(worker: &str) -> PairingCredential {
    PairingCredential {
        revision: String::new(),
        worker: worker.to_owned(),
        enrolment: format!("enr-{worker}"),
    }
}

fn config(dir: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(dir.join(CONFIG_FILE)).unwrap()).unwrap()
}

fn marker(dir: &Path) -> String {
    config(dir)["pairingRevision"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

/// A folder with its client identity, paired to `OLD` (revision in the alternate slot),
/// whose next join to `NEW` stopped right after it marked `config.json`.
fn stopped_join(kc: &FakeKeychain, dir: &Path) -> (String, String) {
    ClientIdentity::load_or_init(dir, Some("pc")).unwrap();
    let store = PairingStore::new(dir, kc);
    let old = store.publish_pairing("", OLD, false, cred("wk-1")).unwrap();
    assert!(old.alternate, "a first publication uses the alternate slot");
    store.set_stop_after_marker(true);
    assert!(
        store
            .publish_pairing(&old.revision, NEW, false, cred("wk-2"))
            .is_err()
    );
    let staged = marker(dir);
    assert_ne!(staged, old.revision, "the marker names the new revision");
    assert_eq!(config(dir)["upstreamUrl"], NEW);
    (old.revision, staged)
}

/// The stranded state Go leaves, then the repair at the next start: the staged
/// credential proves the join, so it is adopted with Go's pairing.json bytes.
#[test]
fn a_join_stopped_between_its_two_writes_is_adopted_at_the_next_start() {
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);
    let (old_rev, new_rev) = stopped_join(&kc, dir.path());

    // Before the repair: the old revision is superseded, the new one is not live.
    let store = PairingStore::new(dir.path(), &kc);
    assert!(matches!(
        store.read_pairing_credential(false),
        Err(PairingStoreError::Superseded(p)) if p.revision == old_rev
    ));

    let repaired = store.repair_interrupted_publication(false).unwrap();
    let PublicationRepair::Completed(p) = repaired else {
        panic!("the proven join was not adopted: {repaired:?}");
    };
    assert_eq!(p.revision, new_rev);
    // The revision Go's PublishPairing builds (pairing.go:83-88), in the bytes Go's
    // savePairing writes (compact, omitempty).
    assert_eq!(
        fs::read_to_string(dir.path().join(PAIRING_FILE)).unwrap(),
        format!(r#"{{"revision":"{new_rev}","serverUrl":"{NEW}"}}"#)
    );
    let (live, key) = store.read_pairing_credential(false).unwrap();
    assert_eq!(
        (live.revision.as_str(), live.server_url.as_str()),
        (new_rev.as_str(), NEW)
    );
    assert_eq!(
        (key.worker.as_str(), key.enrolment.as_str()),
        ("wk-2", "enr-wk-2")
    );
    assert!(
        !dir.path().join(FALLBACK_PAIRING_ALT).exists(),
        "the old revision's slot is cleared, as after a whole publication"
    );
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::Nothing,
        "a second start finds nothing to repair"
    );
}

/// A first publication (no pairing.json yet) that stopped after its marker is adopted
/// into the alternate slot, as Go's `Alternate: !current.Alternate` writes it.
#[test]
fn a_first_join_stopped_after_its_marker_is_adopted() {
    let dir = TempDir::new().unwrap();
    ClientIdentity::load_or_init(dir.path(), Some("pc")).unwrap();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);
    store.set_stop_after_marker(true);
    assert!(store.publish_pairing("", NEW, false, cred("wk-1")).is_err());
    assert!(!dir.path().join(PAIRING_FILE).exists());
    let rev = marker(dir.path());

    let store = PairingStore::new(dir.path(), &kc);
    assert!(matches!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::Completed(ref p) if p.revision == rev
    ));
    assert_eq!(
        fs::read_to_string(dir.path().join(PAIRING_FILE)).unwrap(),
        format!(r#"{{"revision":"{rev}","serverUrl":"{NEW}","alternate":true}}"#)
    );
    assert_eq!(
        store.read_pairing_credential(false).unwrap().1.worker,
        "wk-1"
    );
}

/// The reverse case: the marker names a join no staged credential proves (the key was
/// lost). As Go's rollback does, config.json names pairing.json's revision, server and
/// mode again, so the old pairing stays live with its own key, and nothing is deleted.
#[test]
fn a_marker_with_no_proving_credential_is_rolled_back() {
    // A join whose staged key is gone.
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);
    let (old_rev, _) = stopped_join(&kc, dir.path());
    fs::remove_file(dir.path().join(FALLBACK_PAIRING)).unwrap();
    let pairing_before = fs::read(dir.path().join(PAIRING_FILE)).unwrap();
    let store = PairingStore::new(dir.path(), &kc);
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::RolledBack
    );
    assert_eq!(marker(dir.path()), old_rev);
    assert_eq!(config(dir.path())["upstreamUrl"], OLD);
    assert_eq!(config(dir.path())["mode"], "follower");
    assert_eq!(
        fs::read(dir.path().join(PAIRING_FILE)).unwrap(),
        pairing_before
    );
    assert!(
        dir.path().join(FALLBACK_PAIRING_ALT).exists(),
        "the old key is kept"
    );
    let (live, key) = store.read_pairing_credential(false).unwrap();
    assert_eq!((live.revision, key.worker.as_str()), (old_rev, "wk-1"));
}

/// A Leave stages no credential, so a Leave that stopped after its marker is completed,
/// as the desktop start completes it and Go's next start publishes it again
/// (`mode.go:411-430`). It adopts nothing; the slot of the pairing it left is cleared.
#[test]
fn a_stopped_leave_is_completed() {
    let dir = TempDir::new().unwrap();
    ClientIdentity::load_or_init(dir.path(), Some("pc")).unwrap();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);
    let old = store.publish_pairing("", OLD, false, cred("wk-1")).unwrap();
    store.set_stop_after_marker(true);
    let empty = PairingCredential {
        revision: String::new(),
        worker: String::new(),
        enrolment: String::new(),
    };
    assert!(
        store
            .publish_pairing(&old.revision, "", false, empty)
            .is_err()
    );
    let left = marker(dir.path());
    assert_ne!(left, old.revision);

    let store = PairingStore::new(dir.path(), &kc);
    let PublicationRepair::Completed(p) = store.repair_interrupted_publication(true).unwrap()
    else {
        panic!("a stopped Leave must be completed");
    };
    assert_eq!(p.revision, left);
    // Go's bytes: lead (no server), `alternate` back to false, and the Leave's
    // `left && firewallRuleNeeded` (`mode.go:356`).
    assert_eq!(
        fs::read_to_string(dir.path().join(PAIRING_FILE)).unwrap(),
        format!(r#"{{"revision":"{left}","serverUrl":"","removeFirewall":true}}"#)
    );
    assert_eq!(config(dir.path())["mode"], "lead");
    assert!(
        !dir.path().join(FALLBACK_PAIRING_ALT).exists(),
        "the left pairing's key is cleared"
    );
    assert_eq!(
        store.repair_interrupted_publication(true).unwrap(),
        PublicationRepair::Nothing
    );
}

/// A first join (no pairing.json yet) that stopped after its marker with no proof goes
/// back to the exact config.json it started from, as Go's rollback restores the
/// marker, server and mode it found.
#[test]
fn a_first_join_with_no_proof_returns_to_the_pre_join_config() {
    let dir = TempDir::new().unwrap();
    ClientIdentity::load_or_init(dir.path(), Some("pc")).unwrap();
    let before = serde_json::to_vec_pretty(&DesktopConfig {
        mode: "lead".to_owned(),
        first_run_complete: true,
        ..DesktopConfig::default()
    })
    .unwrap();
    fs::write(dir.path().join(CONFIG_FILE), &before).unwrap();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);
    store.set_stop_after_marker(true);
    assert!(store.publish_pairing("", NEW, false, cred("wk-1")).is_err());
    assert_eq!(config(dir.path())["mode"], "follower");
    fs::remove_file(dir.path().join(FALLBACK_PAIRING_ALT)).unwrap();

    let store = PairingStore::new(dir.path(), &kc);
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::RolledBack
    );
    assert_eq!(fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
    assert!(!dir.path().join(PAIRING_FILE).exists());
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::Nothing
    );
}

/// A 1.x carry-over (Go `mode.go:411-464`) republishes the server config.json already
/// names. Stopped after its marker with no proof, it keeps that 1.x server and mode:
/// config.json is back to the exact bytes it had, and the 1.x credential file stays,
/// so the carry-over can run again.
#[test]
fn an_unproven_1x_carry_over_keeps_the_1x_server() {
    let dir = TempDir::new().unwrap();
    ClientIdentity::load_or_init(dir.path(), Some("pc")).unwrap();
    let legacy = dir.path().join(".upstream_enrolment_key");
    fs::write(&legacy, ["legacy", "enrol", "value"].join("-")).unwrap();
    let before = serde_json::to_vec_pretty(&DesktopConfig {
        mode: "follower".to_owned(),
        upstream_url: NEW.to_owned(),
        first_run_complete: true,
        ..DesktopConfig::default()
    })
    .unwrap();
    fs::write(dir.path().join(CONFIG_FILE), &before).unwrap();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);
    store.set_stop_after_marker(true);
    assert!(store.publish_pairing("", NEW, false, cred("wk-1")).is_err());
    assert_ne!(marker(dir.path()), "");
    fs::remove_file(dir.path().join(FALLBACK_PAIRING_ALT)).unwrap();

    let store = PairingStore::new(dir.path(), &kc);
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::RolledBack
    );
    assert_eq!(fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
    assert!(legacy.exists(), "the 1.x credential stays for the retry");
    assert!(!dir.path().join(PAIRING_FILE).exists());
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::Nothing
    );
}

/// A first join stopped after its marker with no proof, in a folder with no 1.x files,
/// while another folder of the OS account left the shared 1.x enrolment account behind.
/// That account is no evidence the publication was a carry-over: the folder goes back to
/// the not-joined state, and the next start does not take it for a 1.x folder. Only an
/// untagged credential staged for the marker's revision, which a Go 2.x carry-over writes
/// before its marker (Go `pairing.go:97-106`), keeps the 1.x server.
#[test]
fn first_join_ignores_another_folders_legacy_keychain() {
    let stopped_first_join = |base: &DesktopConfig, kc: &FakeKeychain| {
        let dir = TempDir::new().unwrap();
        ClientIdentity::load_or_init(dir.path(), Some("pc")).unwrap();
        let before = serde_json::to_vec_pretty(base).unwrap();
        fs::write(dir.path().join(CONFIG_FILE), &before).unwrap();
        kc.set(
            KEYRING_SERVICE,
            ACCOUNT_LEGACY_ENROL,
            &Secret::new(["legacy", "enrol", "value"].join("-")),
        )
        .unwrap();
        let store = PairingStore::new(dir.path(), kc);
        store.set_stop_after_marker(true);
        assert!(store.publish_pairing("", NEW, false, cred("wk-1")).is_err());
        assert!(!dir.path().join(PAIRING_FILE).exists());
        fs::remove_file(dir.path().join(FALLBACK_PAIRING_ALT)).unwrap();
        (dir, before)
    };

    // Another folder's leftover: a full rollback, and no 1.x refusal afterwards.
    let kc = FakeKeychain::new(true);
    let (dir, before) = stopped_first_join(
        &DesktopConfig {
            mode: "lead".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        },
        &kc,
    );
    let store = PairingStore::new(dir.path(), &kc);
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::RolledBack
    );
    assert_eq!(fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
    let (cfg, _) = load_config(dir.path()).unwrap();
    assert_eq!(
        (
            cfg.pairing_revision.as_str(),
            cfg.upstream_url.as_str(),
            cfg.mode.as_str()
        ),
        ("", "", "lead")
    );
    assert_eq!(detect_desktop_1x(dir.path(), &cfg), None);

    // A malformed record for the marker's revision is not Go's: Go writes `worker` and
    // `enrolment` as strings (`pairing.go:26-30`). The same full rollback, and the next
    // start finds nothing to repair and no 1.x folder.
    for (worker, enrolment) in [
        (serde_json::json!({}), serde_json::json!("")),
        (serde_json::json!(""), serde_json::json!(5)),
        (serde_json::Value::Null, serde_json::json!("")),
    ] {
        let kc = FakeKeychain::new(true);
        let (dir, before) = stopped_first_join(
            &DesktopConfig {
                mode: "lead".to_owned(),
                first_run_complete: true,
                ..DesktopConfig::default()
            },
            &kc,
        );
        let malformed = serde_json::json!({
            "revision": marker(dir.path()),
            "worker": worker,
            "enrolment": enrolment,
        });
        fs::write(
            dir.path().join(FALLBACK_PAIRING_ALT),
            serde_json::to_vec(&malformed).unwrap(),
        )
        .unwrap();
        let store = PairingStore::new(dir.path(), &kc);
        for expected in [PublicationRepair::RolledBack, PublicationRepair::Nothing] {
            assert_eq!(
                store.repair_interrupted_publication(false).unwrap(),
                expected,
                "{malformed}"
            );
            assert_eq!(
                fs::read(dir.path().join(CONFIG_FILE)).unwrap(),
                before,
                "{malformed}"
            );
            let (cfg, _) = load_config(dir.path()).unwrap();
            assert_eq!(detect_desktop_1x(dir.path(), &cfg), None, "{malformed}");
        }
    }

    // A Go 2.x carry-over: an untagged credential staged for the marker's revision.
    let kc = FakeKeychain::new(true);
    let (dir, before) = stopped_first_join(
        &DesktopConfig {
            mode: "follower".to_owned(),
            upstream_url: NEW.to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        },
        &kc,
    );
    let go_staged = serde_json::json!({
        "revision": marker(dir.path()),
        "worker": "",
        "enrolment": "",
    });
    fs::write(
        dir.path().join(FALLBACK_PAIRING_ALT),
        serde_json::to_vec(&go_staged).unwrap(),
    )
    .unwrap();
    let store = PairingStore::new(dir.path(), &kc);
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::RolledBack
    );
    assert_eq!(fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
    let (cfg, _) = load_config(dir.path()).unwrap();
    assert_eq!(
        (cfg.pairing_revision.as_str(), cfg.upstream_url.as_str()),
        ("", NEW)
    );
}

/// A first join from a folder with no client ID yet stages its credential with no owner
/// tag, as Go 2.x does, but it is this build's: it carries this build's origin. So with
/// another folder's shared 1.x enrolment account in the keychain and no 1.x file here,
/// the stopped join is no carry-over. The folder goes back to the not-joined state, and
/// neither this start nor the next takes it for a 1.x folder (Go has no repair; its
/// publication order is `pairing.go:97-112`).
#[test]
fn an_untagged_first_join_this_build_staged_is_no_1x_carry_over() {
    let dir = TempDir::new().unwrap();
    let before = serde_json::to_vec_pretty(&DesktopConfig {
        mode: "lead".to_owned(),
        first_run_complete: true,
        ..DesktopConfig::default()
    })
    .unwrap();
    fs::write(dir.path().join(CONFIG_FILE), &before).unwrap();
    let kc = FakeKeychain::new(true);
    kc.set(
        KEYRING_SERVICE,
        ACCOUNT_LEGACY_ENROL,
        &Secret::new(["legacy", "enrol", "value"].join("-")),
    )
    .unwrap();
    let store = PairingStore::new(dir.path(), &kc);
    store.set_stop_after_marker(true);
    assert!(store.publish_pairing("", NEW, false, cred("wk-1")).is_err());
    let staged: Value =
        serde_json::from_slice(&fs::read(dir.path().join(FALLBACK_PAIRING_ALT)).unwrap()).unwrap();
    assert_eq!(staged["revision"], marker(dir.path()).as_str());
    assert!(staged.get("owner").is_none(), "no client ID, no owner tag");

    for start in 0..2 {
        let repaired = PairingStore::new(dir.path(), &kc)
            .repair_interrupted_publication(false)
            .unwrap();
        let expected = if start == 0 {
            PublicationRepair::RolledBack
        } else {
            PublicationRepair::Nothing
        };
        assert_eq!(repaired, expected, "start {start}");
        assert_eq!(
            fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap(),
            String::from_utf8(before.clone()).unwrap(),
            "start {start}: config.json is back to its exact earlier bytes"
        );
        let (cfg, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            detect_desktop_1x(dir.path(), &cfg),
            None,
            "start {start}: not a 1.x folder"
        );
    }
}

/// A staged credential for the marker's revision but tagged for another folder (or
/// with this folder's owner unknown) proves nothing: rolled back, never adopted.
#[test]
fn a_staged_credential_of_another_owner_is_never_adopted() {
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);
    let (old_rev, new_rev) = stopped_join(&kc, dir.path());
    let staged = dir.path().join(FALLBACK_PAIRING);
    let mut c: Value = serde_json::from_str(&fs::read_to_string(&staged).unwrap()).unwrap();
    assert_eq!(c["revision"], new_rev.as_str());
    assert!(
        c["owner"].as_str().unwrap().contains('@'),
        "publication tags its key"
    );
    c["owner"] = Value::from("another-id@/another/folder");
    fs::write(&staged, c.to_string()).unwrap();

    let store = PairingStore::new(dir.path(), &kc);
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::RolledBack
    );
    assert_eq!(marker(dir.path()), old_rev);
    assert!(staged.exists(), "another folder's key is left alone");

    // This folder's own tag, but its client identity is gone: the owner is unknown.
    let dir = TempDir::new().unwrap();
    let (_, _) = stopped_join(&kc, dir.path());
    fs::remove_dir_all(dir.path().join("data")).unwrap();
    assert_eq!(
        PairingStore::new(dir.path(), &kc)
            .repair_interrupted_publication(false)
            .unwrap(),
        PublicationRepair::RolledBack
    );
}

/// The desktop app stages a tagged credential in the shared entry. It proves the join
/// when it is this folder's; a keychain that cannot be read changes nothing.
#[test]
fn a_tagged_shared_entry_proves_the_join_and_a_locked_keychain_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);
    let (_, new_rev) = stopped_join(&kc, dir.path());
    let staged = dir.path().join(FALLBACK_PAIRING);
    let raw = fs::read_to_string(&staged).unwrap();
    fs::remove_file(&staged).unwrap();
    kc.set(KEYRING_SERVICE, ACCOUNT_PAIRING, &Secret::new(raw))
        .unwrap();
    let config_before = fs::read(dir.path().join(CONFIG_FILE)).unwrap();

    kc.set_get_error(Some(KeychainError::LockedOrDenied("locked".to_owned())));
    let store = PairingStore::new(dir.path(), &kc);
    assert!(store.repair_interrupted_publication(false).is_err());
    assert_eq!(
        fs::read(dir.path().join(CONFIG_FILE)).unwrap(),
        config_before
    );

    kc.set_get_error(None);
    assert!(matches!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::Completed(ref p) if p.revision == new_rev
    ));
}

/// The desktop app's policy for a computer with no Secret Service, shared
/// (`staged_keychain_entry`). A staged slot whose fallback file is gone or holds only
/// whitespace cannot be checked while the keychain reports itself unavailable: the
/// repair changes nothing and is no error, on this start and the next. A start that
/// can read the keychain completes the join when the keychain proves it and rolls it
/// back when it does not. A fallback file that holds a value is the store: when it does
/// not prove the join, the join rolls back on the first start.
#[test]
fn a_headless_join_with_no_fallback_value_waits_for_a_readable_keychain() {
    let unavailable = || Some(KeychainError::Unavailable("no Secret Service".to_owned()));
    for fallback in [None, Some(" \n")] {
        for proven in [true, false] {
            let case = format!("fallback {fallback:?}, keychain proof {proven}");
            let dir = TempDir::new().unwrap();
            let kc = FakeKeychain::new(false);
            let (old_rev, new_rev) = stopped_join(&kc, dir.path());
            let staged = dir.path().join(FALLBACK_PAIRING);
            let raw = fs::read_to_string(&staged).unwrap();
            if proven {
                kc.set(KEYRING_SERVICE, ACCOUNT_PAIRING, &Secret::new(raw))
                    .unwrap();
            }
            match fallback {
                Some(blank) => fs::write(&staged, blank).unwrap(),
                None => fs::remove_file(&staged).unwrap(),
            }
            kc.set_get_error(unavailable());
            let config_before = fs::read(dir.path().join(CONFIG_FILE)).unwrap();
            let pairing_before = fs::read(dir.path().join(PAIRING_FILE)).unwrap();
            let store = PairingStore::new(dir.path(), &kc);
            for attempt in 0..2 {
                assert_eq!(
                    store.repair_interrupted_publication(false),
                    Ok(PublicationRepair::Unchecked),
                    "{case}: start {attempt}"
                );
                assert_eq!(
                    fs::read(dir.path().join(CONFIG_FILE)).unwrap(),
                    config_before,
                    "{case}: start {attempt} keeps the marker"
                );
                assert_eq!(
                    fs::read(dir.path().join(PAIRING_FILE)).unwrap(),
                    pairing_before,
                    "{case}: start {attempt} keeps pairing.json"
                );
            }

            kc.set_get_error(None);
            let repaired = store.repair_interrupted_publication(false).unwrap();
            if proven {
                assert!(
                    matches!(repaired, PublicationRepair::Completed(ref p) if p.revision == new_rev),
                    "{case}: {repaired:?}"
                );
            } else {
                assert_eq!(repaired, PublicationRepair::RolledBack, "{case}");
                assert_eq!(marker(dir.path()), old_rev, "{case}");
            }
        }
    }

    // A readable fallback that does not prove the join: the fallback is the store, so
    // the unavailable keychain changes nothing and the join rolls back at once.
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(false);
    let (old_rev, _) = stopped_join(&kc, dir.path());
    let staged = dir.path().join(FALLBACK_PAIRING);
    let mut c: Value = serde_json::from_str(&fs::read_to_string(&staged).unwrap()).unwrap();
    c["owner"] = Value::from("another-id@/another/folder");
    fs::write(&staged, c.to_string()).unwrap();
    kc.set_get_error(unavailable());
    assert_eq!(
        PairingStore::new(dir.path(), &kc).repair_interrupted_publication(false),
        Ok(PublicationRepair::RolledBack)
    );
    assert_eq!(marker(dir.path()), old_rev);
}

/// An unreadable or invalid client ID can neither prove nor disprove the join: the
/// repair fails and changes nothing, and the next start, with the ID readable again,
/// adopts the join.
#[test]
fn an_unreadable_client_id_changes_nothing_and_the_next_start_retries() {
    for broken in ["a folder", "not JSON"] {
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let (_, new_rev) = stopped_join(&kc, dir.path());
        let id_file = dir.path().join("data").join(".client_id");
        let id_bytes = fs::read(&id_file).unwrap();
        fs::remove_file(&id_file).unwrap();
        if broken == "a folder" {
            fs::create_dir(&id_file).unwrap();
        } else {
            fs::write(&id_file, "{not json").unwrap();
        }
        let config_before = fs::read(dir.path().join(CONFIG_FILE)).unwrap();
        let pairing_before = fs::read(dir.path().join(PAIRING_FILE)).unwrap();
        let store = PairingStore::new(dir.path(), &kc);
        assert!(
            store.repair_interrupted_publication(false).is_err(),
            "{broken}: must fail closed"
        );
        assert_eq!(
            fs::read(dir.path().join(CONFIG_FILE)).unwrap(),
            config_before,
            "{broken}"
        );
        assert_eq!(
            fs::read(dir.path().join(PAIRING_FILE)).unwrap(),
            pairing_before,
            "{broken}"
        );
        assert!(dir.path().join(FALLBACK_PAIRING).exists(), "{broken}");

        if broken == "a folder" {
            fs::remove_dir(&id_file).unwrap();
        }
        fs::write(&id_file, &id_bytes).unwrap();
        assert!(matches!(
            store.repair_interrupted_publication(false).unwrap(),
            PublicationRepair::Completed(ref p) if p.revision == new_rev
        ));
    }
}

/// A URL-only join stages a credential with no keys (Go `pairing.go:97-101`); with its
/// revision and this folder's tag it proves the join like any other.
#[test]
fn a_url_only_join_is_adopted() {
    let dir = TempDir::new().unwrap();
    ClientIdentity::load_or_init(dir.path(), Some("pc")).unwrap();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);
    store.set_stop_after_marker(true);
    let empty = PairingCredential {
        revision: String::new(),
        worker: String::new(),
        enrolment: String::new(),
    };
    assert!(store.publish_pairing("", NEW, false, empty).is_err());
    let rev = marker(dir.path());
    assert!(matches!(
        PairingStore::new(dir.path(), &kc).repair_interrupted_publication(false).unwrap(),
        PublicationRepair::Completed(ref p) if p.revision == rev && p.server_url == NEW
    ));
}

/// A consistent folder, and a 1.x save (empty marker), are left byte for byte.
#[test]
fn nothing_is_repaired_when_the_marker_agrees_or_is_empty() {
    let dir = TempDir::new().unwrap();
    ClientIdentity::load_or_init(dir.path(), Some("pc")).unwrap();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);
    store.publish_pairing("", OLD, false, cred("wk-1")).unwrap();
    let before = fs::read(dir.path().join(CONFIG_FILE)).unwrap();
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::Nothing
    );
    assert_eq!(fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);

    let mut c = config(dir.path());
    c["pairingRevision"] = Value::from("");
    fs::write(dir.path().join(CONFIG_FILE), c.to_string()).unwrap();
    let before = fs::read(dir.path().join(CONFIG_FILE)).unwrap();
    assert_eq!(
        store.repair_interrupted_publication(false).unwrap(),
        PublicationRepair::Nothing
    );
    assert_eq!(fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
}

/// A whole start of the app on `dir`.
fn start(dir: &Path, kc: &Arc<FakeKeychain>) -> Result<(), String> {
    let app = DesktopApp::new(
        Engines {
            runtime: Arc::new(FakeContainerRuntime::default()),
            lan_fence: Arc::new(FakeLanFence::default()),
            keychain: Arc::clone(kc) as Arc<dyn Keychain>,
            registrar: Arc::new(FakeServiceRegistrar::default()),
            firewall: Arc::new(FakeFirewall::default()),
            pairing: Arc::new(FakePairingEnroller::default()),
            catalog: Arc::new(FakeCatalogProvider::default()),
            scheduler: Arc::new(FakeSchedulerProvider::default()),
            upstream: Arc::new(FakeUpstreamProvider::default()),
        },
        Arc::new(NoopEventSink),
    );
    let started = app.startup(StartupOptions::new(dir)).map(|_| ());
    app.shutdown().unwrap();
    started
}

/// The join and the leave that the tests below stop.
fn changes() -> [(&'static str, PairingCredential); 2] {
    let none = PairingCredential {
        revision: String::new(),
        worker: String::new(),
        enrolment: String::new(),
    };
    [(NEW, cred("wk-2")), ("", none)]
}

/// An earlier version can leave its pairing files beside a pairing that is complete. The next
/// join or leave can stop after it marks `config.json`, and the next start completes it.
#[test]
fn a_start_completes_a_stopped_change_in_a_folder_that_had_old_files() {
    for (server, credential) in changes() {
        let dir = TempDir::new().unwrap();
        ClientIdentity::load_or_init(dir.path(), Some("pc")).unwrap();
        let kc = Arc::new(FakeKeychain::new(true));
        let store = PairingStore::new(dir.path(), kc.as_ref());
        let old = store.publish_pairing("", OLD, false, cred("wk-1")).unwrap();
        for name in LEGACY_1X_FILES {
            fs::write(dir.path().join(name), "leftover").unwrap();
        }
        assert_eq!(start(dir.path(), &kc), Ok(()), "{server:?}: before");

        store.set_stop_after_marker(true);
        let stopped = store.publish_pairing(&old.revision, server, false, credential);
        assert!(stopped.is_err());
        let new = marker(dir.path());
        assert_ne!(new, old.revision);
        assert_eq!(start(dir.path(), &kc), Ok(()), "{server:?}: after");
        let now = store.read_pairing().unwrap().unwrap();
        assert_eq!((now.revision, now.server_url.as_str()), (new, server));
    }
}

/// When an old file cannot be removed, the change stops before it marks `config.json`. So the
/// folder still opens, with the pairing that it had.
#[test]
fn an_old_file_that_stays_stops_the_change_and_the_folder_still_opens() {
    for (server, credential) in changes() {
        for name in LEGACY_1X_FILES {
            let dir = TempDir::new().unwrap();
            ClientIdentity::load_or_init(dir.path(), Some("pc")).unwrap();
            let kc = Arc::new(FakeKeychain::new(true));
            let store = PairingStore::new(dir.path(), kc.as_ref());
            let old = store.publish_pairing("", OLD, false, cred("wk-1")).unwrap();
            // A folder that is not empty: no system removes it as a file.
            fs::create_dir_all(dir.path().join(name).join("kept")).unwrap();

            store.set_stop_after_marker(true);
            let result = store.publish_pairing(&old.revision, server, false, credential.clone());
            assert_eq!(start(dir.path(), &kc), Ok(()), "{server:?}, {name}");
            assert!(result.unwrap_err().to_string().contains(name));
            assert_eq!(marker(dir.path()), old.revision);
            let (live, key) = store.read_pairing_credential(false).unwrap();
            assert_eq!((live, key.worker.as_str()), (old, "wk-1"));
        }
    }
}

/// A folder of Desktop 1.x is still refused and stays as it is. So does one whose first
/// pairing stopped: that pairing keeps the old files until it is complete.
#[test]
fn a_start_still_refuses_a_desktop_1x_folder() {
    for stopped in [false, true] {
        let dir = TempDir::new().unwrap();
        let kc = Arc::new(FakeKeychain::new(true));
        let settings = format!(r#"{{"firstRunComplete":true,"upstreamUrl":"{OLD}"}}"#);
        fs::write(dir.path().join(CONFIG_FILE), settings).unwrap();
        for name in LEGACY_1X_FILES {
            fs::write(dir.path().join(name), "1").unwrap();
        }
        if stopped {
            let store = PairingStore::new(dir.path(), kc.as_ref());
            store.set_stop_after_marker(true);
            let result = store.publish_pairing("", NEW, false, cred("wk-1"));
            assert!(result.is_err());
            assert_ne!(marker(dir.path()), "");
        }
        let before = fs::read(dir.path().join(CONFIG_FILE)).unwrap();
        let why = start(dir.path(), &kc).unwrap_err();
        assert!(why.contains("Desktop 1.x"), "{why}");
        assert_eq!(fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
        for name in LEGACY_1X_FILES {
            assert_eq!(fs::read_to_string(dir.path().join(name)).unwrap(), "1");
        }
    }
}
