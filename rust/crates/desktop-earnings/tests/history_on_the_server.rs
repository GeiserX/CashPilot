//! What the server shows after a Desktop app handed over the earnings from before it joined:
//! no day counts twice and none gets lost. Everything goes through the real routes.

mod server;

use axum::http::StatusCode;
use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_earnings::history::{
    AccountImporter, ImportError, ImportPayload, ImportResponse, PairingGate, PushOutcome,
    PushRequest,
};
use cashpilot_desktop_earnings::store::{self, StoredEarnings};
use cashpilot_desktop_earnings::testing::{Harness, started};
use cashpilot_desktop_runtime::config::CONFIG_LOCK_FILE;
use chrono::{Duration, Utc};
use rusqlite::params;
use serde_json::{Value, json};
use server::{Server, secret};
use std::fs::File;
use std::sync::Mutex;
use tempfile::TempDir;

const SLUG: &str = "honeygain";
const ACCOUNT: &str = "4f0a5a4e-6a52-4d0b-9c1d-2b7c0a9d1e55";

/// The UTC day `back` days before today.
fn day(back: i64) -> String {
    (Utc::now().date_naive() - Duration::days(back)).to_string()
}

/// The same day as the dashboard writes it.
fn label(back: i64) -> String {
    let day = Utc::now().date_naive() - Duration::days(back);
    day.format("%b %d").to_string()
}

/// A reading as the Desktop app sends it. One from before accounts were kept names none.
fn reading(back: i64, balance: f64, account: &str) -> Value {
    let mut row = json!({"slug": SLUG, "balance": balance, "date": day(back), "currency": "USD", "fx_rate_usd": 1.0});
    if !account.is_empty() {
        row["account_id"] = json!(account);
    }
    row
}

async fn import(env: &Server, key: &str, client: &str, rows: &[Value]) {
    let sent = json!({"client_id": client, "readings": rows});
    let answer = env.post("/api/workers/earnings-import", key, sent).await;
    assert_eq!(answer["imported"], rows.len(), "{answer}");
}

/// What the dashboard shows: the total, and the earnings of each day that has any.
#[derive(Debug, PartialEq)]
struct Shown {
    total: f64,
    days: Vec<(String, f64)>,
    rows: i64,
}

fn cents(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

async fn shown(env: &Server) -> Shown {
    let total = env.get("/api/earnings/summary").await;
    let daily = env.get("/api/earnings/daily?days=30").await;
    let days = daily
        .as_array()
        .unwrap_or_else(|| panic!("no list of days: {daily}"))
        .iter()
        .map(|d| {
            (
                d["date"].as_str().unwrap().to_owned(),
                cents(d["amount"].as_f64().unwrap()),
            )
        })
        .filter(|(_, amount)| *amount != 0.0)
        .collect();
    Shown {
        total: cents(
            total["total"]
                .as_f64()
                .unwrap_or_else(|| panic!("no total: {total}")),
        ),
        days,
        rows: env.store.with_connection(|c| {
            c.query_row("SELECT count(*) FROM earnings", [], |r| r.get(0))
                .unwrap()
        }),
    }
}

/// A server that this computer joined under `id`, and the key it got.
fn joined(id: &str) -> (Server, String) {
    let env = Server::started(None, &[]);
    let key = secret("worker");
    let sealed = env.store.fernet().encrypt_value(&key).unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO workers
             (client_id, name, url, status, containers, system_info, api_key_enc, key_confirmed)
             VALUES (?1, ?1, '', 'online', '[]', ?2, ?3, 1)",
            params![id, r#"{"os": "macos", "device_type": "desktop"}"#, sealed],
        )
        .unwrap();
    });
    (env, key)
}

/// The day of the upgrade has a last reading without an account and one with it, and both go to
/// the server. For the server these are two services with a first balance each, so what came in
/// between the two readings is missing from that day: 3.0 instead of 3.5. The balance is right
/// and nothing counts twice. Once the server joins the two, both sides here are the same.
#[tokio::test]
async fn the_day_of_the_upgrade_counts_once_and_can_show_less() {
    let before = [(5, 10.0), (4, 12.0), (3, 15.0)];
    let after = [(3, 15.5), (2, 17.0), (1, 20.0)];
    let (env, key) = joined("desk");
    let old: Vec<Value> = before.iter().map(|&(d, b)| reading(d, b, "")).collect();
    let new: Vec<Value> = after.iter().map(|&(d, b)| reading(d, b, ACCOUNT)).collect();
    import(&env, &key, "desk", &old).await;
    import(&env, &key, "desk", &new).await;
    let both = shown(&env).await;

    // The same earnings on a computer that always knew the account.
    let (one, key) = joined("desk");
    let all: Vec<Value> = [(5, 10.0), (4, 12.0), (3, 15.5), (2, 17.0), (1, 20.0)]
        .iter()
        .map(|&(d, b)| reading(d, b, ACCOUNT))
        .collect();
    import(&one, &key, "desk", &all).await;
    let once = shown(&one).await;
    assert_eq!((both.total, once.total), (20.0, 20.0));
    let days =
        |upgrade: f64| [(4, 2.0), (3, upgrade), (2, 1.5), (1, 3.0)].map(|(d, a)| (label(d), a));
    assert_eq!(once.days, days(3.5));
    assert_eq!(both.days, days(3.0));
}

/// The server moves the earnings with the client ID, and the app then sends them again under
/// the new one. The last day before the move is sent under both.
#[tokio::test]
async fn a_new_client_id_neither_doubles_nor_loses_a_day() {
    let new_id = "0123456789abcdef0123456789abcdef";
    let rows = |b: f64| {
        [
            reading(3, 10.0, ""),
            reading(3, 10.0, ACCOUNT),
            reading(2, 14.0, ACCOUNT),
            reading(1, 17.0, ACCOUNT),
            reading(0, b, ACCOUNT),
        ]
    };
    let (env, key) = joined("Desk of the user");
    import(&env, &key, "Desk of the user", &rows(18.0)).await;
    let beat = json!({
        "name": "Desk of the user", "client_id": "Desk of the user", "new_client_id": new_id,
        "containers": [], "system_info": {"os": "macos", "device_type": "desktop"},
    });
    let answer = env.post("/api/workers/heartbeat", &key, beat).await;
    assert_eq!(answer["client_id"], new_id, "{answer}");
    let moved = shown(&env).await;
    // The day of the move has a newer balance when it goes out again.
    import(&env, &key, new_id, &rows(19.0)).await;
    let again = shown(&env).await;

    let (one, key) = joined(new_id);
    import(&one, &key, new_id, &rows(18.0)).await;
    assert_eq!(moved, shown(&one).await);
    import(&one, &key, new_id, &rows(19.0)).await;
    let once = shown(&one).await;
    assert_eq!(again, once);
    assert_eq!(once.rows, 5);
}

/// The way to the server. It counts the rows of each request, and `before` runs at each of them.
/// With `cut` the link ends when the server took a request, while a save keeps the settings here.
struct Route<'t> {
    env: &'t Server,
    key: &'t str,
    requests: Mutex<Vec<usize>>,
    before: Box<dyn Fn() + Send + Sync + 't>,
    cut: Option<&'t TempDir>,
    save: Mutex<Option<File>>,
}

impl<'t> Route<'t> {
    fn to(env: &'t Server, key: &'t str) -> Self {
        Self {
            env,
            key,
            requests: Mutex::default(),
            before: Box::new(|| ()),
            cut: None,
            save: Mutex::default(),
        }
    }
}

impl AccountImporter for Route<'_> {
    fn import<'a>(
        &'a self,
        _server_url: &'a str,
        _token: &'a str,
        payload: &'a ImportPayload,
    ) -> BoxFuture<'a, Result<ImportResponse, ImportError>> {
        Box::pin(async move {
            (self.before)();
            self.requests.lock().unwrap().push(payload.readings.len());
            let sent = serde_json::to_value(payload).unwrap();
            let path = "/api/workers/earnings-import";
            match self.env.try_post(path, self.key, sent).await {
                (StatusCode::OK, answer) => {
                    if let Some(dir) = self.cut {
                        let save = File::create(dir.path().join(CONFIG_LOCK_FILE)).unwrap();
                        save.lock().unwrap();
                        *self.save.lock().unwrap() = Some(save);
                    }
                    Ok(serde_json::from_value(answer).unwrap())
                }
                (StatusCode::UNPROCESSABLE_ENTITY, _) => Err(ImportError::Invalid),
                (other, _) => Err(ImportError::Other(other.to_string())),
            }
        })
    }
}

impl PairingGate for Route<'_> {
    fn still_current(&self, _revision: &str) -> bool {
        self.save.lock().unwrap().is_none()
    }

    fn refused(&self, _revision: &str, _server_url: &str) {}
}

/// A reading of the app on the day `back` days before today.
fn record(h: &Harness, back: i64, balance: f64, handle: &str) {
    let write = |s: &mut cashpilot_store_desktop::Store, key: &_| {
        s.write(|tx| {
            let account_id = match handle {
                "" => String::new(),
                _ => store::account_id(tx, key, SLUG, handle)?,
            };
            let mut row = StoredEarnings {
                account_id,
                platform: SLUG.into(),
                balance,
                currency: "USD".into(),
                created_at: format!("{} 11:00:00", day(back)),
                ..Default::default()
            };
            store::insert_earnings(tx, &mut row)?;
            Ok(())
        })
        .unwrap();
    };
    h.desktop.with_store_and_key_mut(write).unwrap();
}

/// What the app does after a heartbeat that the server confirmed.
async fn hand_over(h: &Harness, dir: &TempDir, env: &Server, key: &str) -> Vec<PushOutcome> {
    hand_over_by(h, dir, &Route::to(env, key)).await
}

async fn hand_over_by(h: &Harness, dir: &TempDir, route: &Route<'_>) -> Vec<PushOutcome> {
    let request = PushRequest {
        data_dir: dir.path(),
        server_url: "http://server.test",
        client_id: "desk",
        worker_key: "",
        revision: "",
    };
    h.earnings.push_history(route, route, &request, true).await
}

/// A join, a leave, some days alone, and a join to the same server: it shows the same as when
/// everything had come at once, with the days in between.
#[tokio::test]
async fn a_second_join_to_the_same_server_changes_no_day_and_brings_the_new_ones() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![], Utc::now().timestamp_millis(), &[], &[]);
    let account = "a@example.com";
    for (back, balance, handle) in [(6, 10.0, ""), (5, 12.0, ""), (4, 15.0, account)] {
        record(&h, back, balance, handle);
    }
    let (env, key) = joined("desk");
    let done = hand_over(&h, &dir, &env, &key).await;
    assert!(
        matches!(
            done[..],
            [
                PushOutcome::HandedOver {
                    sent: 2,
                    skipped: 0,
                    later: 0
                },
                PushOutcome::Confirmed {
                    skipped: 0,
                    later: 0,
                    ..
                }
            ]
        ),
        "{done:?}"
    );
    let first = shown(&env).await;
    assert_eq!((first.total, first.rows), (15.0, 3));

    record(&h, 3, 17.0, account);
    record(&h, 2, 20.0, account);
    // What a join does to the note.
    let config = dir.path().join("config.json");
    let mut now: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(now["upstreamHistoryPushedTo"], "http://server.test");
    now["upstreamHistoryPushedTo"] = json!("");
    std::fs::write(&config, now.to_string()).unwrap();
    hand_over(&h, &dir, &env, &key).await;
    let again = shown(&env).await;
    assert_eq!((again.total, again.rows), (20.0, 5));
    assert!(again.days.contains(&(label(3), 2.0)), "{again:?}");
    assert!(again.days.contains(&(label(2), 3.0)), "{again:?}");

    // Another server gets everything at once.
    let (fresh, key) = joined("desk");
    std::fs::write(&config, now.to_string()).unwrap();
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute("DELETE FROM main.earnings_imports", [])?;
                Ok(())
            })
            .unwrap();
        })
        .unwrap();
    hand_over(&h, &dir, &fresh, &key).await;
    assert_eq!(shown(&fresh).await, again);
}

/// The server took the days, and the link ended before the app could note it. So the next link
/// sends them again, and the server still has each day once, with its amount.
#[tokio::test]
async fn days_that_go_out_again_after_the_link_ended_count_once() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![], Utc::now().timestamp_millis(), &[], &[]);
    let rows = [
        (6, 10.0, ""),
        (5, 12.0, ""),
        (4, 15.0, ""),
        (3, 17.0, HANDLE),
        (2, 20.0, HANDLE),
    ];
    for (back, balance, handle) in rows {
        record(&h, back, balance, handle);
    }
    let noted = || {
        let config = std::fs::read(dir.path().join("config.json")).unwrap_or(b"{}".into());
        let config: Value = serde_json::from_slice(&config).unwrap();
        config["upstreamHistoryPushedTo"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let (env, key) = joined("desk");
    let ends = Route {
        cut: Some(&dir),
        ..Route::to(&env, &key)
    };
    let done = hand_over_by(&h, &dir, &ends).await;
    assert_eq!(done, [PushOutcome::PairingChanged]);
    assert_eq!((noted(), arrived(&env).len()), (String::new(), 3));
    let first = shown(&env).await;
    assert_eq!((first.total, first.rows), (15.0, 3));
    drop(ends);

    let next = Route::to(&env, &key);
    hand_over_by(&h, &dir, &next).await;
    assert_eq!(*next.requests.lock().unwrap(), [3, 2]);
    assert_eq!(noted(), "http://server.test");
    assert_eq!(arrived(&env), rows.map(|(d, b, _)| (day(d), b)));
    let both = shown(&env).await;
    let days = [(5, 2.0), (4, 3.0), (2, 3.0)].map(|(d, a)| (label(d), a));
    assert_eq!(
        (both.total, both.rows, &both.days[..]),
        (20.0, 5, &days[..])
    );
    assert_eq!(hand_over_by(&h, &dir, &next).await, NOTHING);

    // A server that got every day once shows the same.
    let (once, key) = joined("desk");
    for unnamed in [true, false] {
        let of_step = rows
            .iter()
            .filter(|(.., handle)| handle.is_empty() == unnamed);
        let account = if unnamed { "" } else { ACCOUNT };
        let sent: Vec<Value> = of_step.map(|&(d, b, _)| reading(d, b, account)).collect();
        import(&once, &key, "desk", &sent).await;
    }
    assert_eq!(shown(&once).await, both);
}

/// The days that the server has, and their balances: first of the rows without an account.
fn arrived(env: &Server) -> Vec<(String, f64)> {
    env.store.with_connection(|c| {
        let sql = "SELECT date, balance FROM earnings ORDER BY account_id <> '', date";
        let mut rows = c.prepare(sql).unwrap();
        let rows = rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    })
}

const HANDLE: &str = "a@example.com";
const NOTHING: [PushOutcome; 2] = [PushOutcome::NothingPending, PushOutcome::NothingPending];

fn left_out(done: &[PushOutcome]) -> Vec<usize> {
    let later = |o: &PushOutcome| match o {
        PushOutcome::HandedOver { later, .. } | PushOutcome::Confirmed { later, .. } => *later,
        other => panic!("{other:?}"),
    };
    done.iter().map(later).collect()
}

/// The clock was ahead once and is right again. The false days never arrive, every other day
/// does, also the good reading before a false one, and nothing goes out a second time.
#[tokio::test]
async fn a_clock_that_was_ahead_costs_only_its_own_readings() {
    let dir = TempDir::new().unwrap();
    let now = Utc::now().timestamp_millis();
    let h = started(dir.path(), vec![], now, &[], &[]);
    for (back, balance, handle) in [
        (4, 10.0, ""),
        (-2, 11.0, ""),
        (3, 12.0, ""),
        (2, 13.0, HANDLE),
        (1, 14.0, HANDLE),
        (-2, 15.0, HANDLE),
        (1, 16.0, HANDLE),
        (-3, 17.0, HANDLE),
    ] {
        record(&h, back, balance, handle);
    }
    let (env, key) = joined("desk");
    let route = Route::to(&env, &key);
    let done = hand_over_by(&h, &dir, &route).await;
    let all = [(4, 10.0), (3, 12.0), (2, 13.0), (1, 16.0)].map(|(d, b)| (day(d), b));
    assert_eq!(arrived(&env), all, "{done:?}");
    assert_eq!(left_out(&done), [1, 2]);
    // All rows, those up to today, and the first later day by itself: the server refuses it.
    assert_eq!(*route.requests.lock().unwrap(), [3, 2, 1, 4, 2, 1]);

    let again = Route::to(&env, &key);
    assert_eq!(hand_over_by(&h, &dir, &again).await, NOTHING);
    assert!(again.requests.lock().unwrap().is_empty());

    // A new reading goes out alone, and the false ones stay away.
    record(&h, 0, 18.0, HANDLE);
    hand_over_by(&h, &dir, &again).await;
    assert_eq!(*again.requests.lock().unwrap(), [1]);
    let days = arrived(&env);
    assert_eq!(days[4..], [(day(0), 18.0)]);
}

/// The clock is behind now, so good readings look later than today. The server knows better.
#[tokio::test]
async fn a_clock_that_is_behind_costs_nothing() {
    let dir = TempDir::new().unwrap();
    let behind = Utc::now() - Duration::days(3);
    let h = started(dir.path(), vec![], behind.timestamp_millis(), &[], &[]);
    let rows = [
        (4, 10.0, ""),
        (1, 11.0, ""),
        (3, 12.0, HANDLE),
        (1, 13.0, HANDLE),
        (0, 14.0, HANDLE),
    ];
    for (back, balance, handle) in rows {
        record(&h, back, balance, handle);
    }
    let (env, key) = joined("desk");
    let route = Route::to(&env, &key);
    let done = hand_over_by(&h, &dir, &route).await;
    assert_eq!(arrived(&env), rows.map(|(d, b, _)| (day(d), b)));
    assert_eq!(left_out(&done), [0, 0]);
    assert_eq!(*route.requests.lock().unwrap(), [2, 3]);
}

/// The day changes while the history goes out. What was read a second into the new day is of
/// today, also when a false day makes the server refuse the request.
#[tokio::test]
async fn a_reading_just_after_midnight_is_not_lost() {
    let dir = TempDir::new().unwrap();
    let midnight = Utc::now().date_naive().and_hms_opt(0, 0, 0).unwrap();
    let midnight = midnight.and_utc().timestamp_millis();
    let h = started(dir.path(), vec![], midnight - 1000, &[], &[]);
    for (back, balance) in [(1, 10.0), (0, 11.0), (-2, 12.0)] {
        record(&h, back, balance, "");
        record(&h, back, balance + 10.0, HANDLE);
    }
    let (env, key) = joined("desk");
    let new = Mutex::new(Some(()));
    let route = Route {
        before: Box::new(|| {
            h.clock.set_ms(midnight + 1000);
            // One more is written after the app read what it sends.
            if new.lock().unwrap().take().is_none() {
                return;
            }
            h.desktop
                .with_store_mut(|s| {
                    s.write(|tx| {
                        let sql = "INSERT INTO earnings(platform, balance, currency, account_id, created_at)
                                   VALUES (?1, 22, 'USD', ?2, ?3)";
                        tx.execute(sql, params!["earnapp", ACCOUNT, format!("{} 00:00:01", day(0))])?;
                        Ok(())
                    })
                    .unwrap();
                })
                .unwrap();
        }),
        ..Route::to(&env, &key)
    };
    let done = hand_over_by(&h, &dir, &route).await;
    assert_eq!(left_out(&done), [1, 1]);
    hand_over_by(&h, &dir, &route).await;
    let all = [(1, 10.0), (0, 11.0), (1, 20.0), (0, 21.0), (0, 22.0)];
    let mut days = arrived(&env);
    days.sort_by(|a, b| a.1.total_cmp(&b.1));
    assert_eq!(days, all.map(|(d, b)| (day(d), b)));
}
