//! Fleet offline/reap threshold and `sweep_stale_fleet_devices` tests.

use cashpilot_desktop_fleet::{
    FLEET_OFFLINE_AFTER_MOBILE_SECS, FLEET_OFFLINE_AFTER_SECS, FLEET_REAP_AFTER_SECS, FleetDevice,
    fleet_offline_after_secs, list_fleet_devices, sweep_stale_fleet_devices, upsert_fleet_device,
};
use cashpilot_store_desktop::Store;
use chrono::{DateTime, Duration, TimeZone, Utc};
use tempfile::TempDir;

fn open_test_store() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    (dir, store)
}

fn dev(name: &str, kind: &str, status: &str, last_seen: String) -> FleetDevice {
    FleetDevice {
        name: name.to_owned(),
        kind: kind.to_owned(),
        status: status.to_owned(),
        last_seen,
        ..Default::default()
    }
}

fn rfc3339(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Canonical fleet time constants match the expected worker, mobile, and reap thresholds.
#[test]
fn canonical_fleet_time_constants_reexported() {
    assert_eq!(FLEET_OFFLINE_AFTER_SECS, 180);
    assert_eq!(FLEET_OFFLINE_AFTER_MOBILE_SECS, 45 * 60);
    assert_eq!(FLEET_REAP_AFTER_SECS, 60 * 60);
    assert_eq!(fleet_offline_after_secs("worker"), 180);
    assert_eq!(fleet_offline_after_secs("mobile"), 45 * 60);
}

fn sweep_in_write(
    store: &mut Store,
    offline_after_secs: i64,
    mobile_offline_after_secs: i64,
    reap_after_secs: i64,
    now: DateTime<Utc>,
) -> (u64, u64) {
    store
        .write(|tx| {
            sweep_stale_fleet_devices(
                tx,
                offline_after_secs,
                mobile_offline_after_secs,
                reap_after_secs,
                now,
            )
            .map_err(cashpilot_store_desktop::Error::Unsupported)
        })
        .unwrap()
}

/// Worker offline after 180s, mobile still online at 30m and offline after
/// 45m, offline device reaped after 1h, never-connected untouched, second sweep
/// returns `(0, 0)`.
#[test]
fn sweep_worker_and_mobile_thresholds_and_reap_idempotence() {
    let (_dir, mut store) = open_test_store();
    let conn = store.connection();
    let now = Utc.with_ymd_and_hms(2026, 12, 23, 12, 0, 0).unwrap();

    // Workers: 179s stays online, 181s flips offline.
    upsert_fleet_device(
        conn,
        dev(
            "worker-fresh",
            "worker",
            "online",
            rfc3339(now - Duration::seconds(179)),
        ),
    )
    .unwrap();
    upsert_fleet_device(
        conn,
        dev(
            "worker-stale",
            "worker",
            "online",
            rfc3339(now - Duration::seconds(181)),
        ),
    )
    .unwrap();

    // Mobile: 31m and 44m59s stay online (would have failed under old 30m constant),
    // 45m01s flips offline.
    upsert_fleet_device(
        conn,
        dev(
            "phone-31m",
            "mobile",
            "online",
            rfc3339(now - Duration::minutes(31)),
        ),
    )
    .unwrap();
    upsert_fleet_device(
        conn,
        dev(
            "phone-44m59s",
            "mobile",
            "online",
            rfc3339(now - Duration::seconds(45 * 60 - 1)),
        ),
    )
    .unwrap();
    upsert_fleet_device(
        conn,
        dev(
            "phone-stale",
            "mobile",
            "online",
            rfc3339(now - Duration::seconds(45 * 60 + 1)),
        ),
    )
    .unwrap();

    // Already-offline devices: 59m59s survives, 60m01s is reaped.
    upsert_fleet_device(
        conn,
        dev(
            "offline-keep",
            "worker",
            "offline",
            rfc3339(now - Duration::seconds(60 * 60 - 1)),
        ),
    )
    .unwrap();
    upsert_fleet_device(
        conn,
        dev(
            "offline-reap",
            "worker",
            "offline",
            rfc3339(now - Duration::seconds(60 * 60 + 1)),
        ),
    )
    .unwrap();

    // Never-connected placeholders must never be offlined or reaped.
    upsert_fleet_device(
        conn,
        dev(
            "never-connected",
            "worker",
            "pending",
            "not connected yet".to_owned(),
        ),
    )
    .unwrap();
    upsert_fleet_device(conn, dev("empty-seen", "worker", "offline", String::new())).unwrap();

    let (offlined, reaped) = sweep_in_write(
        &mut store,
        FLEET_OFFLINE_AFTER_SECS,
        FLEET_OFFLINE_AFTER_MOBILE_SECS,
        FLEET_REAP_AFTER_SECS,
        now,
    );
    assert_eq!(offlined, 2, "worker-stale + phone-stale offlined");
    assert_eq!(reaped, 1, "offline-reap deleted");

    let devices = list_fleet_devices(store.connection()).unwrap();
    let status_of = |name: &str| {
        devices
            .iter()
            .find(|d| d.name == name)
            .map(|d| d.status.as_str())
    };
    assert_eq!(status_of("worker-fresh"), Some("online"));
    assert_eq!(status_of("worker-stale"), Some("offline"));
    assert_eq!(status_of("phone-31m"), Some("online"));
    assert_eq!(status_of("phone-44m59s"), Some("online"));
    assert_eq!(status_of("phone-stale"), Some("offline"));
    assert_eq!(status_of("offline-keep"), Some("offline"));
    assert_eq!(status_of("offline-reap"), None);
    assert_eq!(status_of("never-connected"), Some("pending"));
    assert_eq!(status_of("empty-seen"), Some("offline"));

    // Second sweep at the same timestamp is idempotent.
    let second = sweep_in_write(
        &mut store,
        FLEET_OFFLINE_AFTER_SECS,
        FLEET_OFFLINE_AFTER_MOBILE_SECS,
        FLEET_REAP_AFTER_SECS,
        now,
    );
    assert_eq!(second, (0, 0));
}

/// Timezone offsets and fractional seconds in `last_seen` compare in UTC.
#[test]
fn sweep_handles_offset_and_fractional_timestamps() {
    let (_dir, mut store) = open_test_store();
    let conn = store.connection();
    // now = 12:00:00Z, worker cutoff = 11:57:00Z
    let now = Utc.with_ymd_and_hms(2026, 12, 23, 12, 0, 0).unwrap();

    // 13:56:59+02:00 == 11:56:59Z (< 11:57:00Z) -> must flip offline even though
    // raw text "13:56:59" > "11:57:00".
    upsert_fleet_device(
        conn,
        dev(
            "worker-offset-stale",
            "worker",
            "online",
            "2026-12-23T13:56:59+02:00".to_owned(),
        ),
    )
    .unwrap();

    let (offlined, reaped) = sweep_in_write(
        &mut store,
        FLEET_OFFLINE_AFTER_SECS,
        FLEET_OFFLINE_AFTER_MOBILE_SECS,
        FLEET_REAP_AFTER_SECS,
        now,
    );
    assert_eq!((offlined, reaped), (1, 0));
}
