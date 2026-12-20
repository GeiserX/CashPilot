//! E18 vectors from Go `upstream_accounts_test.go` at `9aeb83bc`.

use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_earnings::history::{
    AccountImporter, IMPORT_LOCK_FILE, ImportError, ImportPayload, ImportResponse, PairingGate,
    PushOutcome, PushRequest, UPSTREAM_HISTORY_DAYS,
};
use cashpilot_desktop_earnings::store::{self, StoredEarnings};
use cashpilot_desktop_earnings::testing::{Harness, started};
use fs2::FileExt;
use std::sync::Mutex;
use tempfile::TempDir;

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
