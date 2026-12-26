//! The money part of the state that the window reads.

use cashpilot_desktop_earnings::testing::{Harness, started, started_with_checker};
use cashpilot_desktop_earnings::{FakeCredentialChecker, ServiceMeta, credentials::CHECK_SLUGS};
use tempfile::TempDir;

/// 2026-12-09T12:00:00Z.
const NOW_MS: i64 = 1_796_817_600_000;

fn app(dir: &TempDir) -> Harness {
    let service = |slug: &str, status: &str| ServiceMeta {
        slug: slug.into(),
        name: slug.into(),
        status: status.into(),
        ..Default::default()
    };
    let services = vec![service("honeygain", "active"), service("bitping", "dead")];
    started(dir.path(), services, NOW_MS, &[], &[("EUR", 0.5)])
}

fn balance(h: &Harness, slug: &str, day: &str, balance: f64) {
    let write = |s: &mut cashpilot_store_desktop::Store| {
        s.write(|tx| {
            tx.execute(
                "INSERT INTO earnings(platform, balance, currency, created_at) \
                 VALUES(?1, ?2, 'USD', ?3)",
                rusqlite::params![slug, balance, format!("{day}T10:00:00Z")],
            )?;
            Ok(())
        })
    };
    h.desktop.with_store_mut(write).unwrap().unwrap();
}

#[tokio::test]
async fn the_state_has_the_money_the_fields_and_the_checks() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    balance(&h, "honeygain", "2026-12-08", 3.0);
    balance(&h, "honeygain", "2026-12-09", 5.0);
    balance(&h, "bitping", "2026-12-01", 2.0);

    // Nothing reads this one any more, so a failed read is not its last word.
    balance(&h, "a-service", "2026-12-01", 0.0);
    let failed = "INSERT INTO earnings(platform, balance, currency, error, created_at) \
                  VALUES('a-service', 0, 'USD', 'refused', '2026-12-02T10:00:00Z')";
    let write = |s: &mut cashpilot_store_desktop::Store| s.write(|tx| Ok(tx.execute(failed, [])?));
    h.desktop.with_store_mut(write).unwrap().unwrap();

    let state = h.earnings.get_app_state().await.unwrap();
    assert!(state.earnings.iter().all(|e| e.error.is_empty()));
    let rows: Vec<_> = state
        .earnings
        .iter()
        .map(|e| (e.platform.as_str(), e.balance))
        .collect();
    assert_eq!(
        rows,
        [("a-service", 0.0), ("bitping", 2.0), ("honeygain", 5.0)]
    );

    // The state has what the command of its own answers, to the last field.
    let own = h.earnings.get_earnings_summary().unwrap();
    assert_eq!(
        serde_json::to_value(&state.summary).unwrap(),
        serde_json::to_value(&own).unwrap()
    );
    assert_eq!((own.total, own.today), (7.0, 2.0));
    assert!(!state.summary.fiat_currencies.is_empty());

    assert!(state.balance_readers.contains(&"honeygain".to_owned()));
    assert!(!state.collector_fields["bitping"].is_empty());
    assert!(CHECK_SLUGS.contains(&"bitping"));
    assert!(state.credential_checks.contains(&"honeygain".to_owned()));
    assert!(
        !state.credential_checks.contains(&"bitping".to_owned()),
        "it ended"
    );
}

/// A login inside the server's address stays on this computer.
#[tokio::test]
async fn the_address_of_the_server_has_no_login_in_it() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let (user, word) = ("pilot", ["invented", "word"].join("-"));
    let path = dir
        .path()
        .join(cashpilot_desktop_runtime::config::CONFIG_FILE);
    let mut cfg: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    cfg["mode"] = "follower".into();
    cfg["upstreamUrl"] = format!("https://{user}:{word}@club.example.com/").into();
    std::fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();

    let state = h.earnings.get_app_state().await.unwrap();
    assert!(state.reminders.joined);
    assert_eq!(state.balance_readers, [""; 0], "the server reads them");
    assert_eq!(state.reminders.server_url, "https://club.example.com");
    let reminders = h.earnings.get_reminders().unwrap();
    assert_eq!(reminders.server_url, "https://club.example.com");
    assert!(!serde_json::to_string(&state).unwrap().contains(&word));
}

/// Something else uses the database for a while. The other tasks of the window go on.
fn does_not_stop_the_worker<T>(h: &Harness, command: impl Future<Output = Result<T, String>>) {
    let desktop = std::sync::Arc::clone(&h.desktop);
    let (held, ready) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let other = std::thread::spawn(move || {
        desktop.with_store(|_| {
            held.send(()).unwrap();
            // The end comes from the other task, or after a time when nothing runs it.
            wait.recv_timeout(std::time::Duration::from_secs(5)).is_ok()
        })
    });
    ready.recv().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (answer, ()) = tokio::join!(command, async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let _ = release.send(());
        });
        assert!(answer.is_ok());
    });
    assert_eq!(
        other.join().unwrap(),
        Ok(true),
        "the other task ran too late"
    );
}

#[test]
fn the_reads_of_the_database_do_not_stop_the_worker() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    does_not_stop_the_worker(&h, h.earnings.get_app_state());
}

#[test]
fn a_login_check_does_not_stop_the_worker() {
    let dir = TempDir::new().unwrap();
    let checker = std::sync::Arc::new(FakeCredentialChecker::default());
    let service = ServiceMeta {
        slug: "honeygain".into(),
        status: "active".into(),
        ..Default::default()
    };
    let h = started_with_checker(
        dir.path(),
        vec![service],
        NOW_MS,
        &[],
        &[],
        Some(checker.clone()),
    );
    let values = Default::default();
    does_not_stop_the_worker(
        &h,
        h.earnings.test_service_credentials("honeygain", &values),
    );
    assert_eq!(checker.calls.lock().unwrap().len(), 1, "it was asked");
}
