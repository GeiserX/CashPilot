//! The stored readings of a service that its provider ended, in the answer to the window.

use cashpilot_desktop_app::*;
use std::sync::Arc;
use tempfile::TempDir;

const GOOD: &str = "2026-11-24T10:00:00Z";
const LATER: &str = "2026-12-20T10:00:00Z";

/// `ended-good` and `lives` have a good reading and then a failed one, `ended-never` has
/// only failed ones.
fn app(dir: &TempDir) -> DesktopApp {
    let engines = Engines {
        keychain: Arc::new(FakeKeychain::default()),
        ..Engines::product()
    };
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    let mut opts = StartupOptions::new(dir.path());
    opts.discontinued = ["ended-good", "ended-never"].map(str::to_owned).into();
    app.startup(opts).unwrap();
    app.with_store_mut(|store| {
        store.write(|tx| {
            for (platform, balance, error, at) in [
                ("ended-good", 4.5, "", GOOD),
                ("lives", 7.0, "", GOOD),
                ("ended-good", 0.0, "HTTP 403", LATER),
                ("ended-never", 0.0, "HTTP 403", LATER),
                ("lives", 0.0, "HTTP 500", LATER),
            ] {
                tx.execute(
                    "INSERT INTO earnings(platform, balance, currency, error, created_at) \
                     VALUES (?1, ?2, 'USD', ?3, ?4)",
                    (platform, balance, error, at),
                )?;
            }
            Ok(())
        })
    })
    .unwrap()
    .unwrap();
    app
}

/// Every stored reading, column by column.
fn stored(app: &DesktopApp) -> Vec<(i64, String, f64, String, String)> {
    app.with_store(|s| {
        let sql = "SELECT id, platform, balance, error, created_at FROM earnings ORDER BY id";
        let mut read = s.connection().prepare(sql).unwrap();
        let rows = read.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        });
        rows.unwrap().map(Result::unwrap).collect()
    })
    .unwrap()
}

#[tokio::test]
async fn only_an_ended_service_shows_its_last_good_reading_after_an_error() {
    let dir = TempDir::new().unwrap();
    let app = app(&dir);
    let before = stored(&app);
    assert_eq!(before.len(), 5);

    let state = app.get_app_state().await.unwrap();
    let sent: Vec<_> = state
        .earnings
        .iter()
        .map(|e| (&*e.platform, e.balance, &*e.error, &*e.created_at))
        .collect();
    // `ended-never` is not there: no reading is not a balance of zero.
    let expected = [
        ("ended-good", 4.5, "", GOOD),
        ("lives", 0.0, "HTTP 500", LATER),
    ];
    assert_eq!(sent, expected);
    assert_eq!(stored(&app), before, "the history stays as it is");
}

#[tokio::test]
async fn the_alert_about_a_failed_read_stops_only_for_an_ended_service() {
    let dir = TempDir::new().unwrap();
    let app = app(&dir);
    let state = app.get_app_state().await.unwrap();
    for bell in [state.notifications, app.notifications().await.unwrap()] {
        let errors: Vec<_> = bell.iter().filter(|n| n.level == "error").collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].message, "HTTP 500");
        assert!(errors[0].title.contains("lives"));
    }
}
