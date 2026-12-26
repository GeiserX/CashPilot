//! E18 vectors from Go `upstream_accounts_test.go` at `9aeb83bc`.

use cashpilot_desktop_app::{BoxFuture, ERR_SETTINGS_LOCKED};
use cashpilot_desktop_earnings::history::{
    AccountImporter, IMPORT_LOCK_FILE, ImportError, ImportPayload, ImportReading, ImportResponse,
    PairingGate, PushOutcome, PushRequest, UPSTREAM_HISTORY_DAYS,
};
use cashpilot_desktop_earnings::store::{self, StoredEarnings};
use cashpilot_desktop_earnings::testing::{Harness, started};
use cashpilot_desktop_runtime::config::CONFIG_LOCK_FILE;
use fs2::FileExt;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::{Instant, sleep};

/// 2026-11-02T12:00:00Z.
const NOW_MS: i64 = 1_793_620_800_000;
const CLIENT: &str = "desktop";

fn app(dir: &TempDir) -> Harness {
    started(dir.path(), vec![], NOW_MS, &[], &[])
}

/// Go `saveAccountReading`: a successful reading under the account `handle` names.
fn save_account_reading(h: &Harness, platform: &str, handle: &str, balance: f64) -> String {
    h.desktop
        .with_store_and_key_mut(|s, key| {
            s.write(|tx| {
                let account_id = store::account_id(tx, key, platform, handle)?;
                let mut rec = StoredEarnings {
                    account_id: account_id.clone(),
                    platform: platform.into(),
                    balance,
                    currency: "USD".into(),
                    created_at: "2026-11-02 11:00:00".into(),
                    ..Default::default()
                };
                store::insert_earnings(tx, &mut rec)?;
                Ok(account_id)
            })
            .unwrap()
        })
        .unwrap()
}

fn pending(h: &Harness, target: &str) -> usize {
    h.desktop
        .with_store(|s| {
            cashpilot_desktop_accounts::pending(
                s.connection(),
                target,
                CLIENT,
                UPSTREAM_HISTORY_DAYS,
                NOW_MS / 1000,
            )
            .unwrap()
            .rows
            .len()
        })
        .unwrap()
}

/// Go `newImportStub`: records each payload and answers with `answer`, or by
/// default imports everything.
#[derive(Default)]
struct Stub {
    received: Mutex<Vec<(String, String, ImportPayload)>>,
    answer: Mutex<Option<Result<ImportResponse, ImportError>>>,
}

impl AccountImporter for Stub {
    fn import<'a>(
        &'a self,
        server_url: &'a str,
        token: &'a str,
        payload: &'a ImportPayload,
    ) -> BoxFuture<'a, Result<ImportResponse, ImportError>> {
        self.received.lock().unwrap().push((
            server_url.to_owned(),
            token.to_owned(),
            payload.clone(),
        ));
        let answer = self.answer.lock().unwrap().clone().unwrap_or_else(|| {
            Ok(ImportResponse {
                status: "ok".into(),
                imported: payload.readings.len(),
                ..Default::default()
            })
        });
        Box::pin(async move { answer })
    }
}

/// The pairing on disk: its revision; refused pairings are recorded.
struct Gate {
    revision: String,
    refused: Mutex<Vec<String>>,
}

impl Gate {
    fn current() -> Self {
        Self {
            revision: String::new(),
            refused: Mutex::default(),
        }
    }
}

impl PairingGate for Gate {
    fn still_current(&self, revision: &str) -> bool {
        revision == self.revision
    }

    fn refused(&self, revision: &str, _server_url: &str) {
        self.refused.lock().unwrap().push(revision.to_owned());
    }
}

async fn push(
    h: &Harness,
    dir: &TempDir,
    stub: &Stub,
    gate: &Gate,
    url: &str,
    revision: &str,
) -> PushOutcome {
    h.earnings
        .push_account_history(
            stub,
            gate,
            &PushRequest {
                data_dir: dir.path(),
                server_url: url,
                client_id: CLIENT,
                worker_key: "own-key",
                revision,
            },
        )
        .await
}

const URL: &str = "http://server.test";

#[tokio::test]
async fn account_history_is_imported_then_confirmed() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let first = save_account_reading(&h, "honeygain", "a@example.com", 10.0);
    save_account_reading(&h, "honeygain", "b@example.com", 20.0);
    let (stub, gate) = (Stub::default(), Gate::current());
    let out = push(&h, &dir, &stub, &gate, &format!("{URL}/"), "").await;
    assert!(
        matches!(out, PushOutcome::Confirmed { skipped: 0, .. }),
        "{out:?}"
    );
    let received = stub.received.lock().unwrap().clone();
    assert_eq!(received.len(), 1);
    let (target, token, payload) = &received[0];
    assert_eq!((target.as_str(), token.as_str()), (URL, "own-key"));
    assert_eq!(payload.client_id, CLIENT);
    assert_eq!(payload.readings.len(), 2);
    let ids: std::collections::BTreeSet<_> = payload
        .readings
        .iter()
        .map(|r| r.account_id.clone())
        .collect();
    assert!(ids.contains(&first) && ids.len() == 2);
    // Go JSON of one reading: no fx rate was captured, so none is sent.
    let v = serde_json::to_value(&payload.readings[0]).unwrap();
    assert_eq!(v["slug"], "honeygain");
    assert_eq!(v["date"], "2026-11-02");
    assert_eq!(v["currency"], "USD");
    assert!(v.get("fx_rate_usd").is_none());
    assert_eq!(pending(&h, URL), 0);
    assert_eq!(
        push(&h, &dir, &stub, &gate, URL, "").await,
        PushOutcome::NothingPending
    );
    assert_eq!(stub.received.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn account_history_skipped_providers_still_confirm() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_account_reading(&h, "honeygain", "a@example.com", 10.0);
    save_account_reading(&h, "a-provider-the-server-lacks", "a@example.com", 5.0);
    let stub = Stub::default();
    *stub.answer.lock().unwrap() = Some(Ok(ImportResponse {
        status: "ok".into(),
        imported: 1,
        skipped: Some(vec!["a-provider-the-server-lacks".into()]),
        ..Default::default()
    }));
    let out = push(&h, &dir, &stub, &Gate::current(), URL, "").await;
    assert!(
        matches!(out, PushOutcome::Confirmed { skipped: 1, .. }),
        "{out:?}"
    );
    assert_eq!(pending(&h, URL), 0);
}

#[tokio::test]
async fn account_history_is_kept_when_the_import_fails() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_account_reading(&h, "honeygain", "a@example.com", 10.0);
    let stub = Stub::default();
    *stub.answer.lock().unwrap() = Some(Err(ImportError::Other("500".into())));
    let out = push(&h, &dir, &stub, &Gate::current(), URL, "").await;
    assert!(matches!(out, PushOutcome::ImportFailed(_)));
    assert_eq!(stub.received.lock().unwrap().len(), 1);
    assert_eq!(pending(&h, URL), 1);
}

#[tokio::test]
async fn account_history_is_kept_when_the_server_takes_less() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_account_reading(&h, "honeygain", "a@example.com", 10.0);
    save_account_reading(&h, "repocket", "a@example.com", 5.0);
    let stub = Stub::default();
    *stub.answer.lock().unwrap() = Some(Ok(ImportResponse {
        status: "ok".into(),
        imported: 1,
        ..Default::default()
    }));
    let out = push(&h, &dir, &stub, &Gate::current(), URL, "").await;
    assert_eq!(
        out,
        PushOutcome::Incomplete {
            imported: 1,
            total: 2
        }
    );
    assert_eq!(pending(&h, URL), 2);
}

#[tokio::test]
async fn account_history_stops_when_the_pairing_changed() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_account_reading(&h, "honeygain", "a@example.com", 10.0);
    let stub = Stub::default();
    let out = push(&h, &dir, &stub, &Gate::current(), URL, "an older revision").await;
    assert_eq!(out, PushOutcome::PairingChanged);
    assert!(stub.received.lock().unwrap().is_empty());
    assert_eq!(pending(&h, URL), 1);
}

#[tokio::test]
async fn account_history_suspends_a_refused_pairing() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_account_reading(&h, "honeygain", "a@example.com", 10.0);
    let stub = Stub::default();
    *stub.answer.lock().unwrap() = Some(Err(ImportError::Unauthorized));
    let gate = Gate::current();
    assert_eq!(
        push(&h, &dir, &stub, &gate, URL, "").await,
        PushOutcome::Refused
    );
    assert_eq!(gate.refused.lock().unwrap().len(), 1);
    assert_eq!(pending(&h, URL), 1);
}

#[tokio::test]
async fn account_history_waits_for_the_other_importer() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_account_reading(&h, "honeygain", "a@example.com", 10.0);
    let held = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.path().join(IMPORT_LOCK_FILE))
        .unwrap();
    held.lock_exclusive().unwrap();
    let stub = Stub::default();
    assert_eq!(
        push(&h, &dir, &stub, &Gate::current(), URL, "").await,
        PushOutcome::LockBusy
    );
    assert!(stub.received.lock().unwrap().is_empty());
    FileExt::unlock(&held).unwrap();
}

#[tokio::test]
async fn account_history_with_nothing_to_send_posts_nothing() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let stub = Stub::default();
    assert_eq!(
        push(&h, &dir, &stub, &Gate::current(), URL, "").await,
        PushOutcome::NothingPending
    );
    assert!(stub.received.lock().unwrap().is_empty());
}

/// A server for the whole history: it answers with `answers` first. After that it takes
/// everything, or with `today` it refuses a request with a later day, as the real one does.
/// `before` runs at each request, with the number of it.
#[derive(Default)]
struct Hub<'t> {
    stub: Stub,
    answers: Mutex<VecDeque<Result<ImportResponse, ImportError>>>,
    today: Option<&'static str>,
    before: Option<Box<dyn Fn(usize) + Send + Sync + 't>>,
}

impl AccountImporter for Hub<'_> {
    fn import<'a>(
        &'a self,
        server_url: &'a str,
        token: &'a str,
        payload: &'a ImportPayload,
    ) -> BoxFuture<'a, Result<ImportResponse, ImportError>> {
        if let Some(before) = &self.before {
            before(self.stub.received.lock().unwrap().len());
        }
        let next = self.answers.lock().unwrap().pop_front();
        let later = |today: &str| payload.readings.iter().any(|r| r.date.as_str() > today);
        let refused = self.today.is_some_and(later);
        let next = next.or_else(|| refused.then_some(Err(ImportError::Invalid)));
        *self.stub.answer.lock().unwrap() = next;
        self.stub.import(server_url, token, payload)
    }
}

impl Hub<'_> {
    /// Every row that arrived since the last call: how many in each request, and the rows.
    fn got(&self) -> (Vec<usize>, Vec<ImportReading>) {
        let all = std::mem::take(&mut *self.stub.received.lock().unwrap());
        let long = all.iter().map(|(_, _, p)| p.readings.len()).collect();
        (
            long,
            all.into_iter().flat_map(|(_, _, p)| p.readings).collect(),
        )
    }
}

/// `count` services without an account, one reading each, from an older version.
fn save_unnamed(h: &Harness, count: usize) {
    let write = |s: &mut cashpilot_store_desktop::Store| {
        s.write(|tx| {
            for i in 0..count {
                let mut rec = StoredEarnings {
                    platform: format!("service-{i}"),
                    balance: 1.0,
                    currency: "USD".into(),
                    created_at: "2026-10-30 11:00:00".into(),
                    fx_rate_usd: (i == 0).then_some(1.0),
                    ..Default::default()
                };
                store::insert_earnings(tx, &mut rec)?;
            }
            Ok(())
        })
        .unwrap();
    };
    h.desktop.with_store_mut(write).unwrap();
}

fn config(dir: &TempDir) -> Value {
    let raw = std::fs::read_to_string(dir.path().join("config.json")).unwrap_or("{}".into());
    serde_json::from_str(&raw).unwrap()
}

fn set_config(dir: &TempDir, key: &str, value: &str) {
    let mut now = config(dir);
    now[key] = value.into();
    std::fs::write(dir.path().join("config.json"), now.to_string()).unwrap();
}

/// The server that has the rows without an account, by the settings.
fn mark(dir: &TempDir) -> String {
    let mark = &config(dir)["upstreamHistoryPushedTo"];
    mark.as_str().unwrap_or_default().to_owned()
}

fn rows_here(h: &Harness) -> i64 {
    let count = |s: &cashpilot_store_desktop::Store| {
        let sql = "SELECT count(*) FROM earnings";
        s.connection().query_row(sql, [], |r| r.get(0)).unwrap()
    };
    h.desktop.with_store(count).unwrap()
}

async fn push_all(
    h: &Harness,
    dir: &TempDir,
    hub: &Hub<'_>,
    gate: &Gate,
    url: &str,
    accounts: bool,
) -> Vec<PushOutcome> {
    let request = PushRequest {
        data_dir: dir.path(),
        server_url: url,
        client_id: CLIENT,
        worker_key: "",
        revision: &gate.revision,
    };
    h.earnings.push_history(hub, gate, &request, accounts).await
}

const NOTHING: PushOutcome = PushOutcome::NothingPending;

/// The rows without an account go out once, and those with one only to a server that keeps the
/// accounts apart. No row here goes away.
#[tokio::test]
async fn the_history_goes_out_once_in_two_steps() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_unnamed(&h, 2);
    let account = save_account_reading(&h, "honeygain", "a@example.com", 10.0);
    let (hub, gate) = (Hub::default(), Gate::current());
    let url = format!("{URL}/");
    let done = push_all(&h, &dir, &hub, &gate, &url, false).await;
    let sent = |sent, skipped| PushOutcome::HandedOver {
        sent,
        skipped,
        later: 0,
    };
    assert_eq!(done, [sent(2, 0)]);
    let (_, rows) = hub.got();
    let of = |r: &ImportReading| (r.slug.clone(), r.account_id.clone(), r.fx_rate_usd);
    let known: Vec<_> = rows.iter().map(of).collect();
    let row = |slug: &str, rate| (slug.to_owned(), String::new(), rate);
    assert_eq!(known, [row("service-0", Some(1.0)), row("service-1", None)]);
    assert_eq!(rows[0].date, "2026-10-30");
    // A rate that is not known is left out, never sent as 0.
    let sent = serde_json::to_value(&rows[1]).unwrap();
    assert!(sent.get("fx_rate_usd").is_none(), "{sent}");
    assert_eq!(mark(&dir), URL);

    let done = push_all(&h, &dir, &hub, &gate, &url, true).await;
    assert!(
        matches!(done[..], [NOTHING, PushOutcome::Confirmed { .. }]),
        "{done:?}"
    );
    let (_, rows) = hub.got();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].account_id, account);
    let done = push_all(&h, &dir, &hub, &gate, &url, true).await;
    assert_eq!(done, [NOTHING, NOTHING]);
    assert!(hub.got().0.is_empty());
    assert_eq!(rows_here(&h), 3);
}

/// An earlier version noted the server that got them. Its note can end with a slash, and an
/// address can have a login, which goes neither out nor into the note.
#[tokio::test]
async fn a_server_that_has_the_history_does_not_get_it_again() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_unnamed(&h, 1);
    let (hub, gate) = (Hub::default(), Gate::current());
    let word = ["made", "up"].join("-");
    let with_login = URL.replace("//", &format!("//me:{word}@"));
    for noted in [URL.to_owned(), format!("{URL}/"), with_login.clone()] {
        set_config(&dir, "upstreamHistoryPushedTo", &noted);
        for url in [URL, with_login.as_str()] {
            let done = push_all(&h, &dir, &hub, &gate, url, false).await;
            assert_eq!(done, [NOTHING]);
        }
    }
    set_config(&dir, "upstreamHistoryPushedTo", "http://other.test");
    push_all(&h, &dir, &hub, &gate, &with_login, false).await;
    assert_eq!(hub.stub.received.lock().unwrap()[0].0, URL);
    assert_eq!(mark(&dir), URL);
}

#[tokio::test]
async fn a_thousand_rows_go_out_in_one_request() {
    for (count, requests) in [(1000, vec![1000]), (1001, vec![1000, 1])] {
        let dir = TempDir::new().unwrap();
        let h = app(&dir);
        save_unnamed(&h, count);
        let hub = Hub::default();
        push_all(&h, &dir, &hub, &Gate::current(), URL, false).await;
        assert_eq!(hub.got().0, requests);
        assert_eq!(mark(&dir), URL);
    }
}

/// Without the note everything goes out again, also what the server took already.
#[tokio::test]
async fn a_break_in_the_middle_leaves_no_note() {
    let taken = |imported| {
        Ok(ImportResponse {
            status: "ok".into(),
            imported,
            ..Default::default()
        })
    };
    let failed = || ImportError::Other("HTTP 500".into());
    let less = PushOutcome::Incomplete {
        imported: 0,
        total: 1,
    };
    for (second, end) in [
        (Err(failed()), PushOutcome::ImportFailed("HTTP 500".into())),
        (Err(ImportError::Unauthorized), PushOutcome::Refused),
        (Err(ImportError::Unsupported), PushOutcome::TooOld),
        (taken(0), less),
    ] {
        let dir = TempDir::new().unwrap();
        let h = app(&dir);
        save_unnamed(&h, 1001);
        save_account_reading(&h, "honeygain", "a@example.com", 10.0);
        let hub = Hub::default();
        *hub.answers.lock().unwrap() = [taken(1000), second].into();
        let ends = matches!(end, PushOutcome::Refused | PushOutcome::TooOld);
        let done = push_all(&h, &dir, &hub, &Gate::current(), URL, true).await;
        assert_eq!(done[0], end);
        assert_eq!(done.len(), if ends { 1 } else { 2 }, "{done:?}");
        assert_eq!(mark(&dir), "", "{end:?}");
        hub.got();
        push_all(&h, &dir, &hub, &Gate::current(), URL, false).await;
        assert_eq!(hub.got().0, [1000, 1], "{end:?}");
        assert_eq!((mark(&dir).as_str(), rows_here(&h)), (URL, 1002));
    }
}

/// A leave or another join between two requests ends it, and one during the last request leaves
/// no note, because the note would belong to the new join.
#[tokio::test]
async fn another_join_ends_the_transfer() {
    for (at, requests) in [(0, vec![1000]), (1, vec![1000, 1])] {
        let dir = TempDir::new().unwrap();
        let h = app(&dir);
        save_unnamed(&h, 1001);
        let here = &dir;
        let hub = Hub {
            before: Some(Box::new(move |n| {
                if n == at {
                    set_config(here, "pairingRevision", "another");
                }
            })),
            ..Hub::default()
        };
        let done = h
            .earnings
            .push_history(
                &hub,
                &OnDisk(&dir),
                &PushRequest {
                    data_dir: dir.path(),
                    server_url: URL,
                    client_id: CLIENT,
                    worker_key: "",
                    revision: "",
                },
                true,
            )
            .await;
        assert_eq!(done, [PushOutcome::PairingChanged]);
        assert_eq!((hub.got().0, mark(&dir)), (requests, String::new()));
    }
}

/// The join that the settings name.
struct OnDisk<'t>(&'t TempDir);

impl PairingGate for OnDisk<'_> {
    fn still_current(&self, revision: &str) -> bool {
        let now = &config(self.0)["pairingRevision"];
        now.as_str().unwrap_or_default() == revision
    }

    fn refused(&self, _revision: &str, _server_url: &str) {}
}

#[tokio::test]
async fn a_setting_that_is_saved_meanwhile_stays() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_unnamed(&h, 1);
    let here = &dir;
    let hub = Hub {
        before: Some(Box::new(|_| set_config(here, "displayCurrency", "EUR"))),
        ..Hub::default()
    };
    push_all(&h, &dir, &hub, &Gate::current(), URL, false).await;
    assert_eq!(config(&dir)["displayCurrency"], "EUR");
    assert_eq!(mark(&dir), URL);
}

#[tokio::test]
async fn an_app_that_closes_ends_the_transfer() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_unnamed(&h, 1001);
    let app = &h.desktop;
    let hub = Hub {
        before: Some(Box::new(move |_| app.cancel())),
        ..Hub::default()
    };
    let done = push_all(&h, &dir, &hub, &Gate::current(), URL, true).await;
    assert_eq!(done, [PushOutcome::PairingChanged]);
    assert_eq!((hub.got().0, mark(&dir)), (vec![1000], String::new()));
}

/// Another program that has the settings locked until [`Self::release`]. After five real seconds it
/// lets go by itself, so that a transfer that waits without a limit fails its test and does not
/// hang.
struct OtherProgram(mpsc::Sender<()>, JoinHandle<()>);

impl OtherProgram {
    fn locks(dir: &TempDir) -> Self {
        let file = std::fs::File::create(dir.path().join(CONFIG_LOCK_FILE)).unwrap();
        file.lock().unwrap();
        let (release, released) = mpsc::channel();
        let holds = std::thread::spawn(move || {
            let _ = released.recv_timeout(Duration::from_secs(5));
            file.unlock().unwrap();
        });
        Self(release, holds)
    }

    fn release(self) {
        let _ = self.0.send(());
        self.1.join().unwrap();
    }
}

/// The clock of these two tests jumps over each pause, so the 15 seconds take no real time.
#[tokio::test(start_paused = true)]
async fn settings_that_stay_locked_leave_no_note_and_the_rows_go_out_again() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_unnamed(&h, 1);
    let (hub, gate) = (Hub::default(), Gate::current());
    let other = OtherProgram::locks(&dir);
    let start = Instant::now();
    let done = push_all(&h, &dir, &hub, &gate, URL, false).await;
    let waited = start.elapsed().as_secs();
    other.release();
    let locked = PushOutcome::ConfirmFailed(ERR_SETTINGS_LOCKED.to_owned());
    assert_eq!(done, [locked]);
    assert_eq!(waited, 15);
    assert_eq!((hub.got().0, mark(&dir)), (vec![1], String::new()));

    let done = push_all(&h, &dir, &hub, &gate, URL, false).await;
    let sent = PushOutcome::HandedOver {
        sent: 1,
        skipped: 0,
        later: 0,
    };
    assert_eq!(done, [sent]);
    assert_eq!((hub.got().0, mark(&dir).as_str()), (vec![1], URL));
    let live = h.desktop.live_config().unwrap();
    assert_eq!(live.upstream_history_pushed_to, URL);
}

/// Another join, or an app that closes, ends the wait for the settings at once.
#[tokio::test(start_paused = true)]
async fn the_wait_for_locked_settings_ends_with_the_link_and_with_the_app() {
    for app_closes in [false, true] {
        let dir = TempDir::new().unwrap();
        let h = app(&dir);
        save_unnamed(&h, 1);
        let (hub, gate) = (Hub::default(), OnDisk(&dir));
        let request = PushRequest {
            data_dir: dir.path(),
            server_url: URL,
            client_id: CLIENT,
            worker_key: "",
            revision: "",
        };
        let other = OtherProgram::locks(&dir);
        let start = Instant::now();
        let ends = async {
            sleep(Duration::from_secs(1)).await;
            if app_closes {
                h.desktop.cancel();
            } else {
                set_config(&dir, "pairingRevision", "another");
            }
        };
        let push = h.earnings.push_history(&hub, &gate, &request, true);
        let (done, ()) = tokio::join!(push, ends);
        let waited = start.elapsed();
        other.release();
        assert_eq!(done, [PushOutcome::PairingChanged], "{app_closes}");
        assert!(waited < Duration::from_secs(2), "{app_closes} {waited:?}");
        assert_eq!((hub.got().0, mark(&dir)), (vec![1], String::new()));
    }
}

/// An older version noted the address with a login in it. Everything goes out once more, and then
/// the database has the address only without one.
#[tokio::test]
async fn the_database_keeps_no_login_of_the_server_address() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_account_reading(&h, "honeygain", "a@example.com", 10.0);
    let word = ["made", "up"].join("-");
    let with_login = URL.replace("//", &format!("//me:{word}@"));
    let old = |s: &mut cashpilot_store_desktop::Store| {
        s.write(|tx| {
            let note = "INSERT INTO main.earnings_imports(target, client, through_id)
                        VALUES (?1, ?2, 99), ('http://other.test', ?2, 1)";
            tx.execute(note, [with_login.as_str(), CLIENT])?;
            Ok(())
        })
        .unwrap();
    };
    h.desktop.with_store_mut(old).unwrap();
    let (stub, gate) = (Stub::default(), Gate::current());
    let done = push(&h, &dir, &stub, &gate, &with_login, "").await;
    assert!(matches!(done, PushOutcome::Confirmed { .. }), "{done:?}");
    assert_eq!(stub.received.lock().unwrap()[0].0, URL);
    let noted = |s: &cashpilot_store_desktop::Store| {
        let sql = "SELECT target FROM main.earnings_imports ORDER BY target";
        let mut rows = s.connection().prepare(sql).unwrap();
        let rows = rows.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.map(Result::unwrap).collect::<Vec<_>>()
    };
    let noted = h.desktop.with_store(noted).unwrap();
    assert_eq!(noted, ["http://other.test", URL]);
    let done = push(&h, &dir, &stub, &gate, &with_login, "").await;
    assert_eq!(done, PushOutcome::NothingPending);
}

const UUID: &str = "4f0a5a4e-6a52-4d0b-9c1d-2b7c0a9d1e55";

/// A row as another version could have left it: this one does not write such a balance.
fn put(h: &Harness, balance: f64, account: &str, at: &str) {
    let write = |s: &mut cashpilot_store_desktop::Store| {
        s.write(|tx| {
            let sql = "INSERT INTO earnings(platform, balance, currency, account_id, created_at)
                       VALUES ('honeygain', ?1, 'USD', ?2, ?3)";
            tx.execute(sql, rusqlite::params![balance, account, at])?;
            Ok(())
        })
        .unwrap();
    };
    h.desktop.with_store_mut(write).unwrap();
}

/// JSON has no such number, so the server would refuse the whole request.
#[tokio::test]
async fn a_balance_that_is_not_finite_never_leaves_the_computer() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    for account in ["", UUID] {
        for (day, balance) in [
            ("2026-10-30", 1.0),
            ("2026-10-31", f64::INFINITY),
            ("2026-11-01", f64::NEG_INFINITY),
            ("2026-11-02", 2.0),
        ] {
            put(&h, balance, account, &format!("{day} 11:00:00"));
        }
    }
    let hub = Hub::default();
    push_all(&h, &dir, &hub, &Gate::current(), URL, true).await;
    let sent: Vec<f64> = hub.got().1.iter().map(|r| r.balance).collect();
    assert_eq!(sent, [1.0, 2.0, 1.0, 2.0]);
    let done = push_all(&h, &dir, &hub, &Gate::current(), URL, true).await;
    assert_eq!(done, [NOTHING, NOTHING]);
}

/// Only an answer that refuses the rows brings a second request, and only when there are rows to
/// leave out. Everything else ends as before, and the next heartbeat sends all of them again.
#[tokio::test]
async fn only_refused_rows_of_a_later_day_bring_a_second_request() {
    let refused = || PushOutcome::ImportFailed("HTTP 422".into());
    let other = || ImportError::Other("HTTP 500".into());
    let failed = || PushOutcome::ImportFailed("HTTP 500".into());
    let invalid = ImportError::Invalid;
    for (later, answers, end, requests) in [
        (true, vec![other()], failed(), vec![2]),
        (
            true,
            vec![ImportError::Unsupported],
            PushOutcome::TooOld,
            vec![2],
        ),
        (
            true,
            vec![ImportError::Unauthorized],
            PushOutcome::Refused,
            vec![2],
        ),
        (false, vec![invalid.clone()], refused(), vec![1]),
        (
            true,
            vec![invalid.clone(), invalid.clone()],
            refused(),
            vec![2, 1],
        ),
        (true, vec![invalid, other()], failed(), vec![2, 1]),
    ] {
        // The rows without an account, and then those with one.
        for account in ["", UUID] {
            let dir = TempDir::new().unwrap();
            let h = app(&dir);
            put(&h, 1.0, account, "2026-11-01 11:00:00");
            if later {
                put(&h, 2.0, account, "2026-11-04 11:00:00");
            }
            let hub = Hub::default();
            *hub.answers.lock().unwrap() = answers.iter().cloned().map(Err).collect();
            let done = push_all(&h, &dir, &hub, &Gate::current(), URL, true).await;
            assert!(done.contains(&end), "{done:?}");
            assert_eq!(hub.got().0, requests, "{end:?}");

            // Nothing was noted, so all of them go out again, and this time the server takes them.
            push_all(&h, &dir, &hub, &Gate::current(), URL, true).await;
            assert_eq!(hub.got().0, [requests[0]], "{end:?}");
            let done = push_all(&h, &dir, &hub, &Gate::current(), URL, true).await;
            assert_eq!(done, [NOTHING, NOTHING]);
        }
    }
}

/// A refused request goes out once more by itself, and the note comes after the last one.
#[tokio::test]
async fn of_many_requests_only_the_refused_one_is_repeated() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_unnamed(&h, 1001);
    let later = |s: &mut cashpilot_store_desktop::Store| {
        s.write(|tx| {
            for i in 0..1000 {
                let sql = "INSERT INTO earnings(platform, balance, currency, created_at)
                           VALUES (?1, 1, 'USD', '2026-11-04 11:00:00')";
                tx.execute(sql, [format!("service-{i}")])?;
            }
            Ok(())
        })
        .unwrap();
    };
    h.desktop.with_store_mut(later).unwrap();
    let here = &dir;
    let hub = Hub {
        today: Some("2026-11-02"),
        before: Some(Box::new(move |_| assert_eq!(mark(here), ""))),
        ..Hub::default()
    };
    // The second one fails when it goes out again.
    let first = Ok(ImportResponse {
        status: "ok".into(),
        imported: 1000,
        ..Default::default()
    });
    let failed = ImportError::Other("HTTP 500".into());
    *hub.answers.lock().unwrap() = [first, Err(ImportError::Invalid), Err(failed)].into();
    let done = push_all(&h, &dir, &hub, &Gate::current(), URL, false).await;
    assert_eq!(done, [PushOutcome::ImportFailed("HTTP 500".into())]);
    assert_eq!(
        (hub.got().0, mark(&dir)),
        (vec![1000, 1000, 1], String::new())
    );

    let done = push_all(&h, &dir, &hub, &Gate::current(), URL, false).await;
    let end = PushOutcome::HandedOver {
        sent: 1001,
        skipped: 0,
        later: 1000,
    };
    assert_eq!(done, [end]);
    // The later day of the second one goes out by itself. The last one is only that day, so it
    // does not go out again.
    assert_eq!(hub.got().0, [1000, 1000, 1, 999, 1]);
    assert_eq!((mark(&dir).as_str(), rows_here(&h)), (URL, 2001));
}

/// The clock here is a day behind: it is the server that says which day is too late.
#[tokio::test]
async fn a_day_that_only_the_clock_here_calls_later_arrives() {
    for account in ["", UUID] {
        let dir = TempDir::new().unwrap();
        let h = app(&dir);
        // Not in the order of the days.
        for (balance, day) in [(4.0, "05"), (1.0, "01"), (3.0, "04"), (2.0, "03")] {
            put(&h, balance, account, &format!("2026-11-{day} 11:00:00"));
        }
        let hub = Hub {
            today: Some("2026-11-03"),
            ..Hub::default()
        };
        let done = push_all(&h, &dir, &hub, &Gate::current(), URL, true).await;
        let ended = done.iter().any(|end| match end {
            PushOutcome::HandedOver { sent, later, .. } => (*sent, *later) == (2, 2),
            PushOutcome::Confirmed { later, .. } => *later == 2,
            _ => false,
        });
        assert!(ended, "{done:?}");

        let (requests, rows) = hub.got();
        assert_eq!(requests, [4, 1, 1, 1]);
        // After the day that the server refuses, no later one goes out.
        let alone: Vec<&str> = rows[4..].iter().map(|r| r.date.as_str()).collect();
        assert_eq!(alone, ["2026-11-01", "2026-11-03", "2026-11-04"]);

        // It is over: the next look finds nothing to send, and every row is still here.
        let done = push_all(&h, &dir, &hub, &Gate::current(), URL, true).await;
        assert_eq!(done, [NOTHING, NOTHING]);
        assert_eq!(rows_here(&h), 4);
    }
}
