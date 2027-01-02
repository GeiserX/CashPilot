//! B01-B04, B06, B07 and B10 on fakes of the app, the service layer and the dialogs,
//! over the real Desktop schema. Each test ports a Go test from CashPilot-Desktop
//! 9aeb83bc and keeps its expectations: `state_backup_binding_test.go`,
//! `restore_binding_test.go` and `income_export_test.go`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cashpilot_backup::{OpenCredential, SealTarget};
use cashpilot_desktop_backup::compose::export_compose;
use cashpilot_desktop_backup::host::{
    AppContext, BackupServices, Dialogs, OpenDialog, RestoreHold, SaveDialog, StateRead,
};
use cashpilot_desktop_backup::income::{
    IncomeHistory, PayoutRow, RatesError, ServiceReport, export_income_csv,
};
use cashpilot_desktop_backup::restore::{
    RestoreFiles, choose_restore_file, discard_partial_restore, unfinished_restores,
};
use cashpilot_desktop_backup::split::MAX_ARCHIVE_ENTRIES;
use cashpilot_desktop_backup::state::{
    backup_file_host, confirm_state_backup, export_state_backup, exported_state_id,
    state_backup_rows, undo_state_backup,
};
use cashpilot_desktop_backup::status::{STATE_CONFIRMED, STATE_NONE, Volume, judge};
use cashpilot_desktop_backup::store;
use cashpilot_earnings::Day;
use cashpilot_income_export::Rates;
use cashpilot_store_desktop::Store;
use rusqlite::{Connection, Transaction, params};
use serde_json::{Map, Value};

/// 2026-03-10T12:00:00Z, the clock of Go's income tests.
const NOW: i64 = 1_773_144_000;

struct App {
    store: Store,
    /// The only way to a change.
    writer: RefCell<Store>,
    now: i64,
    errors: RefCell<Vec<(String, String)>>,
    _dir: tempfile::TempDir,
}

impl App {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let app = Self {
            store,
            writer: RefCell::new(Store::open(dir.path()).unwrap()),
            now: NOW,
            errors: RefCell::new(Vec::new()),
            _dir: dir,
        };
        for slug in ["keeper", "plain"] {
            app.deploy(slug);
        }
        app
    }

    fn deploy(&self, slug: &str) {
        self.store
            .connection()
            .execute(
                "INSERT INTO deployments(slug, container_id, name, image, status, runtime, \
                 created_at, updated_at) VALUES(?1, '', ?2, '', 'running', 'existing-docker', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                params![slug, format!("cashpilot-{slug}")],
            )
            .unwrap();
    }

    fn undeploy(&self, slug: &str) {
        self.store
            .connection()
            .execute("DELETE FROM deployments WHERE slug = ?1", params![slug])
            .unwrap();
    }

    fn conn(&self) -> &Connection {
        self.store.connection()
    }
}

impl AppContext for App {
    fn ready(&self) -> Result<(), String> {
        Ok(())
    }
    fn locale(&self) -> String {
        "en".to_owned()
    }
    fn now(&self) -> i64 {
        self.now
    }
    fn hostname(&self) -> String {
        "Box One".to_owned()
    }
    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> T) -> Result<T, String> {
        // A change that goes around `write` fails here.
        let conn = self.store.connection();
        conn.pragma_update(None, "query_only", true).unwrap();
        let out = f(conn);
        conn.pragma_update(None, "query_only", false).unwrap();
        Ok(out)
    }
    fn write<T>(
        &self,
        mut op: impl FnMut(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, String> {
        let mut store = self.writer.borrow_mut();
        let done = store.write(|tx| op(tx).map_err(Into::into));
        done.map_err(|e| e.to_string())
    }
    fn credentials(&self, _slug: &str) -> Result<BTreeMap<String, String>, String> {
        Ok(BTreeMap::new())
    }
    fn change<T>(&self, step: impl FnOnce() -> T) -> Result<T, String> {
        Ok(step())
    }
    fn emit_error(&self, scope: &str, err: &str) {
        self.errors
            .borrow_mut()
            .push((scope.to_owned(), err.to_owned()));
    }
    fn with_explicit_credential_saves_lock<R>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, u64>) -> Result<R, String>,
    ) -> Result<R, String> {
        f(&mut BTreeMap::new())
    }
}

/// Go's test catalog: `keeper` keeps a node identity, `plain` keeps nothing.
struct Services {
    payload: RefCell<Vec<u8>>,
    /// The fingerprint at the read, and the one every later lookup sees.
    read: RefCell<String>,
    named: RefCell<Result<String, String>>,
    reads: Cell<usize>,
    deployed: RefCell<Vec<String>>,
    holds: RefCell<Vec<RestoreHold>>,
    discards: Cell<usize>,
}

impl Services {
    fn new(payload: Vec<u8>) -> Self {
        Self {
            payload: RefCell::new(payload),
            read: RefCell::new("fp".to_owned()),
            named: RefCell::new(Ok("fp".to_owned())),
            reads: Cell::new(0),
            deployed: RefCell::new(Vec::new()),
            holds: RefCell::new(Vec::new()),
            discards: Cell::new(0),
        }
    }
}

impl BackupServices for Services {
    fn service_name(&self, slug: &str) -> String {
        match slug {
            "keeper" => "Keeper".to_owned(),
            "plain" => "Plain".to_owned(),
            other => other.to_owned(),
        }
    }
    fn critical_volumes(&self, slug: &str) -> Vec<Volume> {
        if slug != "keeper" {
            return Vec::new();
        }
        vec![Volume {
            target: "/var/lib/keeper".to_owned(),
            holds: "The node identity. Lose it and the held balance goes with it.".to_owned(),
        }]
    }
    fn state_fingerprint(&self, _slug: &str) -> Result<String, String> {
        self.named.borrow().clone()
    }
    fn read_state(&self, _slug: &str) -> Result<StateRead, String> {
        self.reads.set(self.reads.get() + 1);
        Ok(StateRead {
            payload: self.payload.borrow().clone(),
            targets: vec!["/var/lib/keeper".to_owned()],
            fingerprint: self.read.borrow().clone(),
        })
    }
    fn restore_volumes(&self, slug: &str) -> Result<BTreeMap<String, String>, String> {
        let mut m = BTreeMap::new();
        if slug == "keeper" {
            m.insert("/var/lib/keeper".to_owned(), "keeper-data".to_owned());
        }
        Ok(m)
    }
    fn restore_refusal(
        &self,
        slug: &str,
        _credentials: &BTreeMap<String, String>,
    ) -> Result<String, String> {
        if self.holds.borrow().iter().any(|h| h.slug == slug) {
            return Ok(format!(
                "A restore of {} did not finish.",
                self.service_name(slug)
            ));
        }
        if self.deployed.borrow().iter().any(|d| d == slug) {
            return Ok("deployed here".to_owned());
        }
        Ok(String::new())
    }
    fn unfinished_restores(&self) -> Result<Vec<RestoreHold>, String> {
        Ok(self.holds.borrow().clone())
    }
    fn discard_restore(&self, slug: &str) -> Result<(), String> {
        let mut holds = self.holds.borrow_mut();
        let before = holds.len();
        holds.retain(|h| h.slug != slug);
        if holds.len() == before {
            return Err(format!("no unfinished restore of {slug}"));
        }
        self.discards.set(self.discards.get() + 1);
        Ok(())
    }
}

#[derive(Default)]
struct FakeDialogs {
    save_to: RefCell<String>,
    open: RefCell<String>,
    saves: RefCell<Vec<SaveDialog>>,
    opens: Cell<usize>,
}

impl Dialogs for FakeDialogs {
    fn save(&self, opts: &SaveDialog) -> Result<String, String> {
        self.saves.borrow_mut().push(opts.clone());
        Ok(self.save_to.borrow().clone())
    }
    fn open(&self, _opts: &OpenDialog) -> Result<String, String> {
        self.opens.set(self.opens.get() + 1);
        Ok(self.open.borrow().clone())
    }
}

/// Go `dirsTar`: `n` folder entries under `keeper/`.
fn dirs_tar(n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..n {
        let mut b = [0u8; 512];
        let name = format!("keeper/{i}/");
        b[..name.len()].copy_from_slice(name.as_bytes());
        b[100..108].copy_from_slice(b"0000755\0");
        b[108..116].copy_from_slice(b"0000000\0");
        b[116..124].copy_from_slice(b"0000000\0");
        b[124..136].copy_from_slice(b"00000000000\0");
        b[136..148].copy_from_slice(b"00000000000\0");
        b[156] = b'5';
        b[257..265].copy_from_slice(b"ustar\x0000");
        b[148..156].copy_from_slice(b"        ");
        let sum: u32 = b.iter().map(|c| u32::from(*c)).sum();
        b[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&b);
    }
    out.extend_from_slice(&[0u8; 1024]);
    out
}

/// A passphrase built at run time (Go's tests type a fixed phrase).
fn pass() -> String {
    "horse-battery-".repeat(2)
}

fn slugs() -> Vec<String> {
    vec!["keeper".to_owned(), "plain".to_owned()]
}

fn dest(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().canonicalize().unwrap().join("keeper.cpbackup")
}

// Go TestStateBackupRowsFollowConfirmations (B01, B02).
#[test]
fn rows_follow_confirmations() {
    let app = App::new();
    let services = Services::new(dirs_tar(1));
    let rows = state_backup_rows(&app, &services, &slugs());
    assert_eq!(rows.len(), 1, "{rows:?}");
    let r = &rows[0];
    assert_eq!(r.slug, "keeper");
    assert_eq!(r.state, STATE_NONE);
    assert_eq!(r.volumes[0].target, "/var/lib/keeper");
    assert!(r.volumes[0].holds.contains("node identity"));
    assert!(r.tracks_changes);

    confirm_state_backup(&app, &services, "keeper").unwrap();
    let got = &state_backup_rows(&app, &services, &slugs())[0];
    assert_eq!(got.state, STATE_CONFIRMED);
    assert_eq!(got.method, "manual");
    assert_eq!(got.confirmed_at, "2026-03-10T12:00:00Z");

    undo_state_backup(&app, "keeper").unwrap();
    assert_eq!(
        state_backup_rows(&app, &services, &slugs())[0].state,
        STATE_NONE
    );
}

// Go TestStateBackupRowsBoundFingerprintLookup: an unreadable fingerprint gives a
// row without change tracking.
#[test]
fn an_unknown_fingerprint_tracks_no_changes() {
    let app = App::new();
    let services = Services::new(dirs_tar(1));
    *services.named.borrow_mut() = Err("deadline exceeded".to_owned());
    let rows = state_backup_rows(&app, &services, &slugs());
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].tracks_changes);
}

// Go TestConfirmRefusesAServiceWithNothingToBackUp (B01).
#[test]
fn confirm_refuses_nothing_to_back_up_and_not_deployed() {
    let app = App::new();
    let services = Services::new(dirs_tar(1));
    assert!(confirm_state_backup(&app, &services, "plain").is_err());
    app.undeploy("keeper");
    assert!(confirm_state_backup(&app, &services, "keeper").is_err());
    assert!(store::state_backup(app.conn(), "keeper").unwrap().is_none());
    // Control: deployed again, it confirms.
    app.deploy("keeper");
    confirm_state_backup(&app, &services, "keeper").unwrap();
}

// Go TestExportRefusesBadSecretsBeforeAsking (B03).
#[test]
fn export_refuses_bad_secrets_before_the_dialog() {
    let app = App::new();
    let services = Services::new(dirs_tar(1));
    let dialogs = FakeDialogs::default();
    let p = pass();
    let other = format!("{}X", &p[..p.len() - 1]);
    let key = "ab".repeat(32);
    for (name, a, b, k) in [
        ("passphrases differ", p.as_str(), other.as_str(), ""),
        ("too short", "short", "short", ""),
        ("both given", p.as_str(), p.as_str(), key.as_str()),
        ("neither given", "", "", ""),
    ] {
        assert!(
            export_state_backup(&app, &services, &dialogs, "keeper", a, b, k).is_err(),
            "{name}: accepted"
        );
    }
    assert!(export_state_backup(&app, &services, &dialogs, "plain", &p, &p, "").is_err());
    assert_eq!(
        dialogs.saves.borrow().len(),
        0,
        "the dialog opened for a refused export"
    );
    assert_eq!(services.reads.get(), 0);

    // Control: good input reaches the dialog, and dismissing it is not an error.
    let path = export_state_backup(&app, &services, &dialogs, "keeper", &p, &p, "").unwrap();
    assert_eq!(path, "");
    let saves = dialogs.saves.borrow();
    assert_eq!(saves.len(), 1);
    assert_eq!(
        saves[0].default_filename,
        "cashpilot-keeper-Box-One-20260310.cpbackup"
    );
    assert_eq!(saves[0].filters[0].pattern, "*.cpbackup");
    assert!(store::state_backup(app.conn(), "keeper").unwrap().is_none());
}

// Go TestExportRefusesWhatRestoreRefuses (B03).
#[test]
fn export_refuses_what_restore_refuses() {
    let app = App::new();
    let services = Services::new(dirs_tar(MAX_ARCHIVE_ENTRIES + 1));
    let dialogs = FakeDialogs::default();
    let dir = tempfile::tempdir().unwrap();
    let dest = dest(&dir);
    *dialogs.save_to.borrow_mut() = dest.to_string_lossy().into_owned();
    let p = pass();
    let err = export_state_backup(&app, &services, &dialogs, "keeper", &p, &p, "").unwrap_err();
    assert!(err.message.contains("entry cap"), "{err}");
    assert!(!dest.exists());
    assert!(store::state_backup(app.conn(), "keeper").unwrap().is_none());

    // Control: a restorable payload is saved, recorded and confirmed.
    *services.payload.borrow_mut() = dirs_tar(3);
    let path = export_state_backup(&app, &services, &dialogs, "keeper", &p, &p, "").unwrap();
    assert_eq!(Path::new(&path), dest);
    let bundle = std::fs::read(&dest).unwrap();
    let opened = cashpilot_backup::open_bundle(&bundle, OpenCredential::Passphrase(&p)).unwrap();
    assert_eq!(opened, dirs_tar(3));
    let header = cashpilot_backup::read_header(&bundle).unwrap();
    let meta = header.metadata.unwrap();
    assert_eq!(meta["slug"], "keeper");
    assert_eq!(meta["worker"], "Box One");
    assert_eq!(meta["targets"], serde_json::json!(["/var/lib/keeper"]));
    let c = store::state_backup(app.conn(), "keeper").unwrap().unwrap();
    assert_eq!((c.method.as_str(), c.state_id.as_str()), ("export", "fp"));
    let sum = sha_hex(&bundle);
    assert_eq!(
        store::exported_backup(app.conn(), &sum).unwrap().as_deref(),
        Some("keeper")
    );
    // No temporary file is left beside it.
    let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(names.len(), 1);
}

fn sha_hex(data: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// Go TestExportConfirmsOnlyTheStateItRead (B03).
#[test]
fn export_confirms_only_the_state_it_read() {
    let earlier = 1_767_323_045; // 2026-01-02T03:04:05Z
    for (name, read, named, confirms, want) in [
        ("same state", "fp-A", "fp-A", true, "fp-A"),
        ("read B while the name showed A", "fp-B", "fp-A", false, ""),
        ("redeployed onto a new volume", "fp-A", "fp-new", false, ""),
        ("container gone afterwards", "fp-A", "", false, ""),
        ("unknown at the read only", "", "fp-new", false, ""),
        ("unknown throughout", "", "", true, ""),
    ] {
        let app = App::new();
        let services = Services::new(dirs_tar(3));
        *services.read.borrow_mut() = read.to_owned();
        *services.named.borrow_mut() = Ok(named.to_owned());
        let dialogs = FakeDialogs::default();
        let dir = tempfile::tempdir().unwrap();
        let dest = dest(&dir);
        *dialogs.save_to.borrow_mut() = dest.to_string_lossy().into_owned();
        app.write(|tx| store::confirm_state_backup(tx, "keeper", "fp-A", "manual", earlier))
            .unwrap();

        let p = pass();
        let got = export_state_backup(&app, &services, &dialogs, "keeper", &p, &p, "");
        let bundle = std::fs::read(&dest).unwrap_or_else(|e| panic!("{name}: file gone: {e}"));
        let opened =
            cashpilot_backup::open_bundle(&bundle, OpenCredential::Passphrase(&p)).unwrap();
        assert_eq!(opened, dirs_tar(3), "{name}");
        let c = store::state_backup(app.conn(), "keeper").unwrap().unwrap();
        if confirms {
            assert_eq!(Path::new(&got.unwrap()), dest, "{name}");
            assert_eq!(
                (c.method.as_str(), c.state_id.as_str()),
                ("export", want),
                "{name}"
            );
            continue;
        }
        let err = got.unwrap_err();
        assert_eq!(
            err.path.as_deref().map(Path::new),
            Some(dest.as_path()),
            "{name}"
        );
        assert!(
            err.message.contains(&*dest.to_string_lossy()),
            "{name}: {err}"
        );
        assert_eq!(
            c.method, "manual",
            "{name}: the export rewrote the confirmation"
        );
        assert_eq!(c.state_id, "fp-A");
        assert_eq!(c.confirmed_at, Some(earlier));
        if !named.is_empty() && named != "fp-A" {
            assert_ne!(
                judge(Some(&c), named, earlier + 3600),
                STATE_CONFIRMED,
                "{name}"
            );
        }
    }
}

// Go `exportedStateID` and `unsafeFileChars`, the helpers B03 names its file and its
// confirmation with.
#[test]
fn export_helpers_match_go() {
    assert_eq!(exported_state_id("a", Ok("a")), ("a".to_owned(), true));
    assert_eq!(exported_state_id("a", Ok("b")), ("a".to_owned(), false));
    assert_eq!(exported_state_id("a", Err(())), (String::new(), false));
    assert_eq!(exported_state_id("", Ok("")), (String::new(), true));
    assert_eq!(exported_state_id("", Err(())), (String::new(), true));
    assert_eq!(exported_state_id("", Ok("b")), (String::new(), false));
    assert_eq!(backup_file_host("Box One"), "Box-One");
    assert_eq!(backup_file_host("  a//b..c_d  "), "a-b..c_d");
    assert_eq!(backup_file_host("ñandú"), "and");
    assert_eq!(backup_file_host("///"), "desktop");
    assert_eq!(backup_file_host(""), "desktop");
}

fn keeper_file(dir: &tempfile::TempDir, worker: &str) -> String {
    let mut meta = Map::new();
    meta.insert("slug".into(), Value::from("keeper"));
    meta.insert("worker".into(), Value::from(worker));
    meta.insert("targets".into(), serde_json::json!(["/var/lib/keeper"]));
    let p = pass();
    let bundle = cashpilot_backup::seal(&dirs_tar(2), SealTarget::Passphrase(&p), meta).unwrap();
    let path = dir.path().join(format!("keeper-{worker}.cpbackup"));
    std::fs::write(&path, bundle).unwrap();
    path.to_string_lossy().into_owned()
}

fn add_fleet_device(app: &App, name: &str, services: &str) {
    app.conn()
        .execute(
            "INSERT INTO fleet_devices(name, kind, services, created_at, updated_at) \
             VALUES(?1, 'worker', ?2, '', '')",
            params![name, services],
        )
        .unwrap();
}

// Go TestRestoreOfAForeignFileNeedsTheNameTyped (the B04 preview).
#[test]
fn a_foreign_file_needs_the_name_typed() {
    let app = App::new();
    app.undeploy("keeper");
    let services = Services::new(dirs_tar(1));
    let dialogs = FakeDialogs::default();
    let files = RestoreFiles::default();
    let dir = tempfile::tempdir().unwrap();
    *dialogs.open.borrow_mut() = keeper_file(&dir, "some-box");
    let p = choose_restore_file(&app, &services, &dialogs, &files)
        .unwrap()
        .unwrap();
    assert!(!p.known && p.ok && p.needs_name, "{p:?}");
    assert_eq!(
        (p.slug.as_str(), p.service.as_str(), p.made_on.as_str()),
        ("keeper", "Keeper", "some-box")
    );
    assert_eq!(p.container, "cashpilot-keeper");
    let creates = p.creates.clone().unwrap();
    assert_eq!(creates.len(), 1);
    assert_eq!(
        (creates[0].target.as_str(), creates[0].volume.as_str()),
        ("/var/lib/keeper", "keeper-data")
    );
    assert_eq!(p.runs_on.as_deref(), Some(&[][..]));
    // The token is redeemed once.
    let chosen = files.take(&p.token, NOW).unwrap();
    assert_eq!(chosen.slug, "keeper");
    assert_eq!(chosen.sha256, p.sha256);
    assert!(files.take(&p.token, NOW).is_none());
}

// Go TestRestoreOfAnExportedFileNeedsNoName and ...WhileTheFleetRunsTheService (B04).
#[test]
fn an_exported_file_is_known_until_the_fleet_runs_it() {
    let app = App::new();
    let services = Services::new(dirs_tar(2));
    let dialogs = FakeDialogs::default();
    let dir = tempfile::tempdir().unwrap();
    let dest = dest(&dir);
    *dialogs.save_to.borrow_mut() = dest.to_string_lossy().into_owned();
    let p = pass();
    export_state_backup(&app, &services, &dialogs, "keeper", &p, &p, "").unwrap();
    app.undeploy("keeper");

    let files = RestoreFiles::default();
    *dialogs.open.borrow_mut() = dest.to_string_lossy().into_owned();
    let pv = choose_restore_file(&app, &services, &dialogs, &files)
        .unwrap()
        .unwrap();
    assert!(pv.known && pv.ok && !pv.needs_name, "{pv:?}");

    // One byte more is another file.
    let mut data = std::fs::read(&dest).unwrap();
    data.push(0);
    let altered = dir.path().join("altered.cpbackup");
    std::fs::write(&altered, data).unwrap();
    *dialogs.open.borrow_mut() = altered.to_string_lossy().into_owned();
    let pv = choose_restore_file(&app, &services, &dialogs, &files)
        .unwrap()
        .unwrap();
    assert!(!pv.known, "a changed file counted as the app's own export");

    add_fleet_device(&app, "Worker-B", r#"["keeper"]"#);
    add_fleet_device(&app, "Worker-C", r#"["other"]"#);
    *dialogs.open.borrow_mut() = dest.to_string_lossy().into_owned();
    let pv = choose_restore_file(&app, &services, &dialogs, &files)
        .unwrap()
        .unwrap();
    assert!(pv.known && pv.ok && pv.needs_name, "{pv:?}");
    assert_eq!(pv.runs_on, Some(vec!["Worker-B".to_owned()]));
}

// Go restoreCheck: a foreign file made on a machine the fleet says runs the service
// is refused, whatever the case of its name.
#[test]
fn a_foreign_file_from_a_machine_that_runs_the_service_is_refused() {
    let app = App::new();
    app.undeploy("keeper");
    add_fleet_device(&app, "Worker-B", r#"["keeper"]"#);
    let services = Services::new(dirs_tar(1));
    let dialogs = FakeDialogs::default();
    let dir = tempfile::tempdir().unwrap();
    *dialogs.open.borrow_mut() = keeper_file(&dir, "worker-b");
    let files = RestoreFiles::default();
    let pv = choose_restore_file(&app, &services, &dialogs, &files)
        .unwrap()
        .unwrap();
    assert!(!pv.ok && pv.why.contains("Worker-B"), "{pv:?}");
}

// Go TestRestoreRefusesWhenTheFleetCannotBeRead (B04).
#[test]
fn an_unreadable_fleet_refuses() {
    let app = App::new();
    app.undeploy("keeper");
    let services = Services::new(dirs_tar(1));
    let dialogs = FakeDialogs::default();
    let dir = tempfile::tempdir().unwrap();
    *dialogs.open.borrow_mut() = keeper_file(&dir, "Other-Box");
    let files = RestoreFiles::default();
    let pv = choose_restore_file(&app, &services, &dialogs, &files)
        .unwrap()
        .unwrap();
    assert!(pv.ok, "control: {pv:?}");
    // A service list that does not read is not an empty fleet.
    add_fleet_device(&app, "Worker-B", "not json");
    let pv = choose_restore_file(&app, &services, &dialogs, &files)
        .unwrap()
        .unwrap();
    assert!(
        !pv.ok
            && pv
                .why
                .contains("could not read which fleet machines run Keeper"),
        "{pv:?}"
    );
    assert!(pv.runs_on.is_none());
    app.conn().execute("DROP TABLE fleet_devices", []).unwrap();
    let pv = choose_restore_file(&app, &services, &dialogs, &files)
        .unwrap()
        .unwrap();
    assert!(
        !pv.ok && pv.why.contains("could not read which fleet machines"),
        "{pv:?}"
    );
}

// Go TestRestoreRefusesAKeySealedFile and TestChooseRestoreFileDismissed (B04).
#[test]
fn a_key_sealed_file_is_refused_and_a_dismissed_dialog_is_nothing() {
    let app = App::new();
    let services = Services::new(dirs_tar(1));
    let dialogs = FakeDialogs::default();
    let files = RestoreFiles::default();
    assert!(
        choose_restore_file(&app, &services, &dialogs, &files)
            .unwrap()
            .is_none()
    );

    let (_, public) = cashpilot_backup::generate_recipient_keypair().unwrap();
    let mut meta = Map::new();
    meta.insert("slug".into(), Value::from("keeper"));
    let bundle = cashpilot_backup::seal(
        &dirs_tar(1),
        SealTarget::RecipientPublicKeyHex(&public),
        meta,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sealed.cpbackup");
    std::fs::write(&path, bundle).unwrap();
    *dialogs.open.borrow_mut() = path.to_string_lossy().into_owned();
    let err = choose_restore_file(&app, &services, &dialogs, &files).unwrap_err();
    assert!(err.message.contains("sealed to a key"), "{err}");

    std::fs::write(&path, b"not a backup").unwrap();
    let err = choose_restore_file(&app, &services, &dialogs, &files).unwrap_err();
    assert_eq!(err.message, "backup: not a CashPilot Club backup file");
}

// Go TestAnUnfinishedRestoreHoldsTheService, its B06 and B07 half.
#[test]
fn an_unfinished_restore_is_listed_until_discarded() {
    let app = App::new();
    app.undeploy("keeper");
    let services = Services::new(dirs_tar(1));
    let mut volumes = BTreeMap::new();
    volumes.insert("keeper-data".to_owned(), "/var/lib/keeper".to_owned());
    services.holds.borrow_mut().push(RestoreHold {
        slug: "keeper".to_owned(),
        volumes,
        started_at: NOW - 60,
    });
    let list = unfinished_restores(&app, &services).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(
        (list[0].slug.as_str(), list[0].service.as_str()),
        ("keeper", "Keeper")
    );
    assert_eq!(list[0].volumes, ["keeper-data"]);
    assert_eq!(list[0].started_at, "2026-03-10T11:59:00Z");

    // While held, a preview says the restore did not finish.
    let dialogs = FakeDialogs::default();
    let dir = tempfile::tempdir().unwrap();
    *dialogs.open.borrow_mut() = keeper_file(&dir, "");
    let pv = choose_restore_file(&app, &services, &dialogs, &RestoreFiles::default())
        .unwrap()
        .unwrap();
    assert!(!pv.ok && pv.why.contains("did not finish"), "{pv:?}");

    discard_partial_restore(&app, &services, "keeper").unwrap();
    assert_eq!(services.discards.get(), 1);
    assert!(unfinished_restores(&app, &services).unwrap().is_empty());
    assert!(app.errors.borrow().is_empty());
    let err = discard_partial_restore(&app, &services, "keeper").unwrap_err();
    assert!(err.message.contains("keeper"));
    assert_eq!(
        app.errors.borrow().len(),
        1,
        "a failed discard is reported to the window"
    );
    assert_eq!(app.errors.borrow()[0].0, "restore");
}

struct NoHistory {
    rates_asked: Cell<usize>,
}

impl IncomeHistory for NoHistory {
    fn history(
        &self,
        _start: Option<Day>,
        _end: Day,
    ) -> Result<(Vec<ServiceReport>, Vec<PayoutRow>), String> {
        Ok((Vec::new(), Vec::new()))
    }
    fn daily_fiat_rates(&self, _c: &str, _f: Day, _e: Day) -> Result<Rates, RatesError> {
        self.rates_asked.set(self.rates_asked.get() + 1);
        Err(RatesError::Failed)
    }
}

// Go TestExportIncomeCSVValidatesInputsBeforeDialog (B10).
#[test]
fn income_export_validates_before_the_dialog() {
    let app = App::new();
    let history = NoHistory {
        rates_asked: Cell::new(0),
    };
    let dialogs = FakeDialogs::default();
    for (name, start, end, cur) in [
        ("bad start", "2026-13-01", "2026-03-10", "USD"),
        ("bad end", "2026-03-01", "not-a-date", "USD"),
        ("future end", "2026-03-01", "2026-03-11", "USD"),
        ("start after end", "2026-03-05", "2026-03-04", "USD"),
        ("bad currency", "2026-03-01", "2026-03-10", "US"),
    ] {
        let err = export_income_csv(&app, &history, &dialogs, start, end, cur).unwrap_err();
        assert!(!err.message.is_empty(), "{name}");
        assert!(
            !err.message.starts_with("go."),
            "{name}: untranslated key {err}"
        );
    }
    assert!(
        dialogs.saves.borrow().is_empty(),
        "the dialog opened for invalid input"
    );
}

// Go TestExportIncomeCSVCancelWritesNothing, then the same export saved (B10).
#[test]
fn income_export_cancel_writes_nothing_and_a_save_writes_the_header() {
    let app = App::new();
    let history = NoHistory {
        rates_asked: Cell::new(0),
    };
    let dialogs = FakeDialogs::default();
    assert_eq!(
        export_income_csv(&app, &history, &dialogs, "", "", "USD").unwrap(),
        ""
    );
    assert_eq!(dialogs.saves.borrow().len(), 1);
    assert!(dialogs.saves.borrow()[0].default_filename.ends_with(".csv"));
    assert_eq!(dialogs.saves.borrow()[0].filters[0].pattern, "*.csv");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("income.csv");
    *dialogs.save_to.borrow_mut() = path.to_string_lossy().into_owned();
    let got =
        export_income_csv(&app, &history, &dialogs, "2026-03-01", "2026-03-10", "usd").unwrap();
    assert_eq!(Path::new(&got), path);
    let raw = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        raw.lines().next().unwrap(),
        "date,period_start,kind,service,coin,amount,usd_rate,usd_value,local_currency,local_rate,local_value,method"
    );
    assert_eq!(history.rates_asked.get(), 0, "USD needs no fiat rates");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

fn save_income(path: &Path) -> Result<String, String> {
    let history = NoHistory {
        rates_asked: Cell::new(0),
    };
    let dialogs = FakeDialogs::default();
    *dialogs.save_to.borrow_mut() = path.to_string_lossy().into_owned();
    export_income_csv(&App::new(), &history, &dialogs, "", "", "").map_err(|e| e.message)
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The file of an earlier export is replaced whole, and an export that fails keeps it.
#[test]
fn an_export_that_fails_keeps_the_earlier_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("income.csv");
    let earlier = "x".repeat(4096);
    std::fs::write(&path, &earlier).unwrap();
    let access = std::fs::metadata(&path).unwrap().permissions();
    let mut closed = access.clone();
    closed.set_readonly(true);
    std::fs::set_permissions(&path, closed).unwrap();
    assert!(save_income(&path).is_err(), "the user protected the file");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), earlier);
    assert_eq!(names(dir.path()), ["income.csv"]);

    std::fs::set_permissions(&path, access).unwrap();
    save_income(&path).unwrap();
    assert!(std::fs::read_to_string(&path).unwrap().starts_with("date,"));
    assert_eq!(names(dir.path()), ["income.csv"]);

    // A folder is in the way: the new file is complete, and it cannot take its place.
    let taken = dir.path().join("taken.csv");
    std::fs::create_dir(&taken).unwrap();
    std::fs::write(taken.join("inside"), "kept").unwrap();
    assert!(save_income(&taken).is_err());
    assert_eq!(names(dir.path()), ["income.csv", "taken.csv"]);
    assert_eq!(
        std::fs::read_to_string(taken.join("inside")).unwrap(),
        "kept"
    );
}

#[cfg(unix)]
#[test]
fn a_replaced_export_is_for_the_user_only_and_a_link_stays() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("income.csv");
    let link = dir.path().join("link.csv");
    std::fs::write(&path, "earlier").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let before = std::fs::File::open(&path).unwrap();
    save_income(&link).unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(std::fs::read_to_string(&path).unwrap().starts_with("date,"));
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // Whoever has the earlier file open still reads all of it: nobody emptied it.
    assert_eq!(std::io::read_to_string(before).unwrap(), "earlier");
}

/// As when a program opens the link and writes: the file appears where the link points.
#[cfg(unix)]
#[test]
fn an_export_through_a_link_to_a_new_file_makes_that_file() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let is_link = |name: &str| std::fs::symlink_metadata(at(name)).unwrap().is_symlink();
    std::fs::create_dir(at("sub")).unwrap();
    symlink("sub/second.csv", at("first.csv")).unwrap();
    symlink("../income.csv", at("sub/second.csv")).unwrap();
    save_income(&at("first.csv")).unwrap();
    assert!(is_link("first.csv") && is_link("sub/second.csv"));
    assert!(!is_link("income.csv"));
    let made = std::fs::read_to_string(at("income.csv")).unwrap();
    assert!(made.starts_with("date,"));

    // Nothing can be written there, so the export fails and the link still stays.
    symlink("missing/income.csv", at("nowhere.csv")).unwrap();
    symlink("circle.csv", at("circle.csv")).unwrap();
    for name in ["nowhere.csv", "circle.csv"] {
        assert!(save_income(&at(name)).is_err(), "{name}");
        assert!(is_link(name), "{name}");
    }

    // 40 links are followed, and one more is not.
    symlink("end.csv", at("1.csv")).unwrap();
    for link in 2..=41 {
        symlink(format!("{}.csv", link - 1), at(&format!("{link}.csv"))).unwrap();
    }
    assert!(save_income(&at("41.csv")).is_err());
    assert!(!at("end.csv").exists());
    save_income(&at("40.csv")).unwrap();
    assert!(!is_link("end.csv") && is_link("1.csv") && is_link("40.csv"));
}

fn save_backup(
    app: &App,
    path: &Path,
) -> Result<String, cashpilot_desktop_backup::state::BindingError> {
    let services = Services::new(dirs_tar(1));
    let dialogs = FakeDialogs::default();
    *dialogs.save_to.borrow_mut() = path.to_string_lossy().into_owned();
    let key = "ab".repeat(32);
    export_state_backup(app, &services, &dialogs, "keeper", "", "", &key)
}

/// Each screen shows its own text, and nothing counts as saved.
#[test]
fn a_file_that_cannot_be_written_is_told_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let taken = dir.path().join("taken");
    std::fs::create_dir(&taken).unwrap();
    std::fs::write(taken.join("inside"), "kept").unwrap();
    let app = App::new();
    for path in [taken.clone(), dir.path().join("missing").join("file")] {
        let income = save_income(&path).unwrap_err();
        assert!(
            income.starts_with("Could not save the income CSV: "),
            "{income}"
        );
        let backup = save_backup(&app, &path).unwrap_err();
        assert!(
            backup.message.starts_with("could not save the backup: "),
            "{backup}"
        );
        assert_eq!(backup.path, None);
        assert!(store::state_backup(app.conn(), "keeper").unwrap().is_none());
        assert_eq!(names(dir.path()), ["taken"]);
        assert_eq!(names(&taken), ["inside"]);
    }
}

/// What `icacls` saves is the same text in every language of Windows.
#[cfg(windows)]
fn access_to(dir: &Path, file: &str) -> String {
    icacls(dir, &[file, "/save", "saved-access"]);
    let saved = dir.join("saved-access");
    let raw = std::fs::read(&saved).unwrap();
    std::fs::remove_file(saved).unwrap();
    let (units, _) = raw.as_chunks::<2>();
    let units = units.iter().map(|unit| u16::from_le_bytes(*unit));
    let text: String = char::decode_utf16(units)
        .map(|c| c.unwrap_or('?'))
        .collect();
    let rules = text.lines().find(|line| line.starts_with("D:"));
    rules.expect("the access rules").trim().to_owned()
}

#[cfg(windows)]
fn icacls(dir: &Path, args: &[&str]) {
    let mut run = std::process::Command::new("icacls");
    let done = run.current_dir(dir).args(args).output().unwrap();
    assert!(done.status.success(), "icacls: {}", done.status);
}

#[cfg(windows)]
#[test]
fn a_shared_folder_opens_no_export_and_no_backup_to_others() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    // Everybody may read what is made in this folder.
    icacls(dir.path(), &[".", "/grant", "*S-1-1-0:(OI)(CI)(R)"]);
    let for_everybody = |file: &str| access_to(dir.path(), file).contains(";;;WD)");
    let for_the_user_only = |file: &str| {
        let access = access_to(dir.path(), file);
        // One rule of its own, full access, and the folder adds none.
        assert!(access.starts_with("D:P"), "{file}: {access}");
        assert_eq!(access.matches('(').count(), 1, "{file}: {access}");
        assert!(access.contains("(A;;FA;;;"), "{file}: {access}");
        assert!(!for_everybody(file), "{file}: {access}");
    };
    let app = App::new();
    let save = |file: &str| {
        let path = dir.path().join(file);
        match file {
            "income.csv" => save_income(&path),
            _ => save_backup(&app, &path).map_err(|e| e.message),
        }
    };
    for file in ["income.csv", "keeper.cpbackup"] {
        let path = dir.path().join(file);
        // A new file, then over one that is for the user only already.
        for _ in 0..2 {
            save(file).unwrap();
            for_the_user_only(file);
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "earlier").unwrap();
        assert!(for_everybody(file), "a plain file is readable here");

        // Another program has it open and lets nobody replace it.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        assert!(save(file).is_err());
        drop(held);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "earlier");

        save(file).unwrap();
        for_the_user_only(file);
        assert_ne!(std::fs::read(&path).unwrap(), b"earlier");
    }
    assert_eq!(names(dir.path()), ["income.csv", "keeper.cpbackup"]);
}

// Go TestExportComposeWritesTheFileTheUserChose and the two after it (S25).
#[test]
fn a_compose_file_is_saved_where_the_user_chooses() {
    const BODY: &str = "services:\n";
    let app = App::new();
    let dialogs = FakeDialogs::default();
    assert_eq!(export_compose(&app, &dialogs, BODY).unwrap(), "");
    let asked = dialogs.saves.borrow()[0].clone();
    assert_eq!(asked.title, "Save compose file");
    assert_eq!(asked.default_filename, "docker-compose.yml");
    let filter = &asked.filters[0];
    assert_eq!(filter.display_name, "Compose files (*.yml, *.yaml)");
    assert_eq!(filter.pattern, "*.yml;*.yaml");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mine.yml");
    let chosen = path.to_string_lossy().into_owned();
    *dialogs.save_to.borrow_mut() = chosen.clone();
    assert_eq!(export_compose(&app, &dialogs, BODY).unwrap(), chosen);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), BODY);

    // The user protected the file. It stays whole, and the user reads why.
    let access = std::fs::metadata(&path).unwrap().permissions();
    let mut closed = access.clone();
    closed.set_readonly(true);
    std::fs::set_permissions(&path, closed).unwrap();
    let failed = export_compose(&app, &dialogs, "new").unwrap_err();
    assert!(
        failed.starts_with("could not save the compose file: "),
        "{failed}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), BODY);
    std::fs::set_permissions(&path, access).unwrap();
    assert_eq!(names(dir.path()), ["mine.yml"]);
}

/// A new file is for every program that may read the files of the user, as the one of Go.
#[cfg(unix)]
#[test]
fn a_new_compose_file_has_the_rights_of_a_new_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mode = |name: &str| {
        let file = std::fs::metadata(dir.path().join(name)).unwrap();
        file.permissions().mode() & 0o777
    };
    let export = |name: &str| {
        let dialogs = FakeDialogs::default();
        *dialogs.save_to.borrow_mut() = dir.path().join(name).to_string_lossy().into_owned();
        export_compose(&App::new(), &dialogs, "new")
    };
    std::fs::write(dir.path().join("plain"), "").unwrap();
    export("mine.yml").unwrap();
    assert_eq!(mode("mine.yml"), mode("plain") & 0o644);
    // Through a link to a file that is not there yet.
    std::os::unix::fs::symlink("behind.yml", dir.path().join("link.yml")).unwrap();
    export("link.yml").unwrap();
    assert_eq!(mode("behind.yml"), mode("plain") & 0o644);
    let all = ["behind.yml", "link.yml", "mine.yml", "plain"];
    assert_eq!(names(dir.path()), all);
}

/// Another program can read the file to run it, and still can after a new export. Whoever reads
/// the earlier one meanwhile gets all of it.
#[cfg(unix)]
#[test]
fn a_replaced_compose_file_keeps_its_rights() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mine.yml");
    std::fs::write(&path, "earlier").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let before = std::fs::File::open(&path).unwrap();
    let dialogs = FakeDialogs::default();
    *dialogs.save_to.borrow_mut() = path.to_string_lossy().into_owned();
    export_compose(&App::new(), &dialogs, "new").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o644);
    assert_eq!(std::io::read_to_string(before).unwrap(), "earlier");
}
