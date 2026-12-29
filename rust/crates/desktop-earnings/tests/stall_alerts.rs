//! E12 binding vectors from Go `stall_alerts_test.go` at `9aeb83bc`. The
//! catalog's honeygain declares share 0.05, 10 MB an hour, 12 hours; earnapp
//! declares no check.

use cashpilot_desktop_app::ContainerInfo;
use cashpilot_desktop_earnings::ServiceMeta;
use cashpilot_desktop_earnings::stall::{
    ListedCopy, MB, Spec, StallAlert, StallAlerts, TrafficStall, UsageHour, last_whole_hour,
    stall_hook, stall_notifications,
};
use cashpilot_desktop_earnings::testing::{Harness, started};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const NOW: i64 = 1_800_000_000 / 3600 * 3600 + 1500;

fn copy_name(slug: &str, n: i64) -> String {
    if n == 1 {
        format!("cashpilot-{slug}")
    } else {
        format!("cashpilot-{slug}-{n}")
    }
}

/// Go `sent`: copy `n` sent `per_hour` bytes in each of the `hours` whole hours
/// that end at the last whole hour before `now`. Later rows replace earlier ones.
fn sent(rows: &mut Vec<UsageHour>, slug: &str, n: i64, now: i64, hours: i64, per_hour: i64) {
    let last = last_whole_hour(now);
    for i in 0..hours {
        let hour = last - 3600 * i;
        let container = copy_name(slug, n);
        rows.retain(|r| !(r.container == container && r.hour == hour));
        rows.push(UsageHour {
            container,
            slug: slug.into(),
            hour,
            tx_bytes: Some(per_hour),
            net_seconds: 3600.0,
        });
    }
    rows.sort_by(|a, b| (&a.container, a.hour).cmp(&(&b.container, b.hour)));
}

fn listing(slug: &str, n: i64, status: &[(i64, &str)]) -> Vec<ListedCopy> {
    (1..=n)
        .map(|i| ListedCopy {
            slug: slug.into(),
            name: copy_name(slug, i),
            status: status
                .iter()
                .find(|(k, _)| *k == i)
                .map_or("running", |(_, s)| s)
                .into(),
            instance: i,
            proxy_id: 0,
        })
        .collect()
}

fn specs() -> BTreeMap<String, Option<Spec>> {
    BTreeMap::from([
        (
            "honeygain".to_owned(),
            Some(Spec {
                share: 0.05,
                peer_min_bytes: 10.0 * MB,
                hours: 12,
            }),
        ),
        ("earnapp".to_owned(), None),
    ])
}

fn names() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("honeygain".to_owned(), "Honeygain".to_owned()),
        ("earnapp".to_owned(), "EarnApp".to_owned()),
    ])
}

fn check(s: &StallAlerts, infos: &[ListedCopy], rows: &[UsageHour], now: i64) {
    s.check("en", infos, &specs(), &names(), Some(rows), false, now);
}

#[test]
fn stall_raises_one_alert_for_the_quiet_copy() {
    let mut rows = vec![];
    sent(&mut rows, "honeygain", 1, NOW, 12, 30_000_000);
    sent(&mut rows, "honeygain", 2, NOW, 12, 20_000);
    sent(&mut rows, "honeygain", 3, NOW, 12, 30_000_000);
    let s = StallAlerts::default();
    for i in 0..3 {
        check(&s, &listing("honeygain", 3, &[]), &rows, NOW + 60 * i);
    }
    let got = s.current();
    assert_eq!(got.len(), 1);
    let al = &got[0];
    assert_eq!(
        (
            al.slug.as_str(),
            al.service.as_str(),
            al.container.as_str(),
            al.copy,
            al.hours
        ),
        ("honeygain", "Honeygain", "cashpilot-honeygain-2", 2, 12)
    );
    assert_eq!(al.since, last_whole_hour(NOW) - 11 * 3600);
    for part in [
        "Honeygain copy 2 (cashpilot-honeygain-2)",
        "under 0.1 MB an hour for 12 hours",
        "30.0 MB an hour",
        "Look at its logs",
        "does not restart it",
    ] {
        assert!(al.message.contains(part), "{:?} lacks {part:?}", al.message);
    }
    let v = serde_json::to_value(al).unwrap();
    for key in [
        "slug",
        "service",
        "container",
        "copy",
        "proxyId",
        "since",
        "hours",
        "message",
    ] {
        assert!(v.get(key).is_some(), "Go JSON key {key}");
    }
}

#[test]
fn stall_alerts_each_quiet_copy() {
    let mut rows = vec![];
    for (n, per_hour) in [(1, 30_000_000), (2, 0), (3, 25_000_000), (4, 100_000)] {
        sent(&mut rows, "honeygain", n, NOW, 12, per_hour);
    }
    let s = StallAlerts::default();
    check(&s, &listing("honeygain", 4, &[]), &rows, NOW);
    let got = s.current();
    assert_eq!(got.iter().map(|a| a.copy).collect::<Vec<_>>(), [2, 4]);
}

#[test]
fn stall_clears_when_traffic_comes_back() {
    let mut rows = vec![];
    sent(&mut rows, "honeygain", 1, NOW, 12, 30_000_000);
    sent(&mut rows, "honeygain", 2, NOW, 12, 0);
    let s = StallAlerts::default();
    check(&s, &listing("honeygain", 2, &[]), &rows, NOW);
    assert_eq!(s.current().len(), 1);
    let later = NOW + 3600;
    sent(&mut rows, "honeygain", 1, later, 1, 30_000_000);
    check(&s, &listing("honeygain", 2, &[]), &rows, later);
    assert_eq!(
        s.current().len(),
        1,
        "an hour with no reading cleared the alert"
    );
    let later = later + 3600;
    sent(&mut rows, "honeygain", 1, later, 1, 30_000_000);
    sent(&mut rows, "honeygain", 2, later, 1, 5_000_000);
    check(&s, &listing("honeygain", 2, &[]), &rows, later);
    assert!(s.current().is_empty());
}

#[test]
fn stall_ignores_a_service_without_the_block() {
    let mut rows = vec![];
    sent(&mut rows, "earnapp", 1, NOW, 24, 30_000_000);
    sent(&mut rows, "earnapp", 2, NOW, 24, 0);
    let s = StallAlerts::default();
    check(&s, &listing("earnapp", 2, &[]), &rows, NOW);
    assert!(s.current().is_empty());
}

#[test]
fn stall_skips_stopped_copies() {
    let mut rows = vec![];
    sent(&mut rows, "honeygain", 1, NOW, 12, 30_000_000);
    sent(&mut rows, "honeygain", 2, NOW, 12, 0);
    let s = StallAlerts::default();
    check(&s, &listing("honeygain", 2, &[(2, "exited")]), &rows, NOW);
    assert!(s.current().is_empty());
    check(
        &s,
        &listing("honeygain", 2, &[(2, "restarting")]),
        &rows,
        NOW,
    );
    assert!(s.current().is_empty());
    check(&s, &listing("honeygain", 2, &[]), &rows, NOW);
    assert_eq!(s.current().len(), 1);
    // A restarting copy keeps its alert; a stopped one clears it.
    check(
        &s,
        &listing("honeygain", 2, &[(2, "restarting")]),
        &rows,
        NOW,
    );
    assert_eq!(s.current().len(), 1);
    check(&s, &listing("honeygain", 2, &[(2, "exited")]), &rows, NOW);
    assert!(s.current().is_empty());
    // A copy gone from the list clears.
    check(&s, &listing("honeygain", 2, &[]), &rows, NOW);
    assert_eq!(s.current().len(), 1);
    check(&s, &listing("honeygain", 1, &[]), &rows, NOW);
    assert!(s.current().is_empty());
}

#[test]
fn stall_check_leaves_the_copies_to_a_server_that_judges_them() {
    let mut rows = vec![];
    sent(&mut rows, "honeygain", 1, NOW, 12, 30_000_000);
    sent(&mut rows, "honeygain", 2, NOW, 12, 0);
    let s = StallAlerts::default();
    check(&s, &listing("honeygain", 2, &[]), &rows, NOW);
    assert_eq!(s.current().len(), 1);
    s.check(
        "en",
        &listing("honeygain", 2, &[]),
        &specs(),
        &names(),
        Some(&rows),
        true,
        NOW,
    );
    assert!(s.current().is_empty());
}

#[test]
fn a_failed_usage_read_decides_nothing() {
    let mut rows = vec![];
    sent(&mut rows, "honeygain", 1, NOW, 12, 30_000_000);
    sent(&mut rows, "honeygain", 2, NOW, 12, 0);
    let s = StallAlerts::default();
    check(&s, &listing("honeygain", 2, &[]), &rows, NOW);
    s.check(
        "en",
        &listing("honeygain", 2, &[]),
        &specs(),
        &names(),
        None,
        false,
        NOW,
    );
    assert_eq!(s.current().len(), 1);
}

/// Go `stallNotifications` (`stall_alerts.go:251-261`) and its place in the
/// bell (`app.go:2525`): one warning per alert, titled by service and copy,
/// with the alert's message.
#[tokio::test]
async fn a_stall_reaches_the_notification_bell_as_a_warning() {
    let mut rows = vec![];
    sent(&mut rows, "honeygain", 1, NOW, 12, 30_000_000);
    sent(&mut rows, "honeygain", 2, NOW, 12, 20_000);
    let dir = tempfile::TempDir::new().unwrap();
    let h = cashpilot_desktop_earnings::testing::started(dir.path(), vec![], NOW * 1000, &[], &[]);
    // The alerts the app holds for its usage sampler, as Go's `App.stalls`.
    let s = h.earnings.stalls();
    check(s, &listing("honeygain", 2, &[]), &rows, NOW);
    let current = s.current();
    assert_eq!(current.len(), 1);

    let want = serde_json::json!([{
        "level": "warning",
        "title": "Honeygain copy 2: almost no traffic",
        "message": current[0].message,
    }]);
    let got = serde_json::to_value(stall_notifications("en", &current)).unwrap();
    assert_eq!(got, want);

    // The stored alert data is rendered again when the active locale changes,
    // without another usage sample or stall check.
    let spanish = stall_notifications("es", &current);
    assert!(spanish[0].message.contains("ha enviado"));
    assert!(spanish[0].message.contains("copia 2"));

    let stall_rows = |bell: Vec<cashpilot_desktop_app::Notification>| {
        bell.into_iter()
            .filter(|n| n.title.ends_with("almost no traffic"))
            .collect::<Vec<_>>()
    };
    let bell = stall_rows(h.desktop.notifications().await.unwrap());
    assert_eq!(serde_json::to_value(&bell).unwrap(), want);

    // The stall clears once the copy carries traffic again, and the bell follows.
    let later = NOW + 3600;
    sent(&mut rows, "honeygain", 1, later, 1, 30_000_000);
    sent(&mut rows, "honeygain", 2, later, 1, 5_000_000);
    check(s, &listing("honeygain", 2, &[]), &rows, later);
    assert!(s.current().is_empty());
    assert!(stall_rows(h.desktop.notifications().await.unwrap()).is_empty());
}

#[test]
fn a_deserialized_stall_alert_uses_its_stored_message() {
    let alert = StallAlert {
        service: "Honeygain".to_owned(),
        copy: 2,
        message: "stored alert text".to_owned(),
        message_data: None,
        ..StallAlert::default()
    };
    let notifications = stall_notifications("es", &[alert]);
    assert_eq!(notifications[0].message, "stored alert text");
    assert!(notifications[0].title.contains("Honeygain"));
    assert!(notifications[0].title.contains("copia 2"));
}

/// A service that its provider ended is in neither the list nor the bell; one that lives is
/// in both.
#[tokio::test]
async fn a_stall_of_an_ended_service_is_told_nowhere() {
    for (status, alerts) in [("dead", 0), ("active", 1)] {
        let mut rows = vec![];
        sent(&mut rows, "honeygain", 1, NOW, 12, 30_000_000);
        sent(&mut rows, "honeygain", 2, NOW, 12, 20_000);
        let dir = tempfile::TempDir::new().unwrap();
        let service = cashpilot_desktop_earnings::ServiceMeta {
            slug: "honeygain".into(),
            name: "Honeygain".into(),
            status: status.into(),
            ..Default::default()
        };
        let services = vec![service];
        let h = cashpilot_desktop_earnings::testing::started(
            dir.path(),
            services,
            NOW * 1000,
            &[],
            &[],
        );
        let s = h.earnings.stalls();
        check(s, &listing("honeygain", 2, &[]), &rows, NOW);
        assert_eq!(s.current().len(), alerts, "{status}");
        for bell in [
            h.desktop.notifications().await.unwrap(),
            h.desktop.get_app_state().await.unwrap().notifications,
        ] {
            let told = bell
                .iter()
                .filter(|n| n.title.ends_with("almost no traffic"));
            assert_eq!(told.count(), alerts, "{status}");
        }
    }
}

/// Honeygain with its check and EarnApp without one, as the catalog declares them, and `rows`
/// in the app's own usage table.
fn app_with(dir: &std::path::Path, rows: &[UsageHour]) -> Harness {
    let service = |slug: &str, name: &str, traffic_stall| ServiceMeta {
        slug: slug.into(),
        name: name.into(),
        traffic_stall,
        ..Default::default()
    };
    let services = vec![
        service("honeygain", "Honeygain", Some(TrafficStall::default())),
        service("earnapp", "EarnApp", None),
    ];
    let h = started(dir, services, NOW * 1000, &[], &[]);
    h.desktop
        .with_store_mut(|store| {
            for r in rows {
                store
                    .connection()
                    .execute(
                        "INSERT INTO usage_hourly (container, hour, slug, beats, tx_bytes, net_seconds) \
                         VALUES (?1, ?2, ?3, 12, ?4, ?5)",
                        (&r.container, r.hour, &r.slug, r.tx_bytes, r.net_seconds),
                    )
                    .unwrap();
            }
        })
        .unwrap();
    h
}

fn unit(slug: &str, n: u32, status: &str) -> ContainerInfo {
    ContainerInfo {
        slug: slug.into(),
        name: copy_name(slug, i64::from(n)),
        status: status.into(),
        instance: n,
        ..Default::default()
    }
}

/// A copy behind a proxy, as the sampler lists it.
fn proxied(slug: &str, proxy_id: i64) -> ContainerInfo {
    ContainerInfo {
        slug: slug.into(),
        name: format!("cashpilot-{slug}-p{proxy_id}"),
        status: "running".into(),
        proxy_id,
        ..Default::default()
    }
}

/// The hook reads the rules from the catalog and the hours from the app's own table, as far
/// back as a stall is counted.
#[tokio::test]
async fn the_hook_judges_a_reading_with_the_catalog_and_the_stored_hours() {
    let mut rows = vec![];
    for slug in ["honeygain", "earnapp"] {
        sent(&mut rows, slug, 1, NOW, 168, 30_000_000);
        sent(&mut rows, slug, 2, NOW, 168, 20_000);
    }
    let dir = tempfile::TempDir::new().unwrap();
    let h = app_with(dir.path(), &rows);
    let hook = stall_hook(Arc::clone(&h.earnings), |_| false);
    let units = ["honeygain", "earnapp"]
        .map(|slug| [unit(slug, 1, "running"), unit(slug, 2, "running")])
        .concat();
    hook(&units, NOW);
    let got = h.earnings.stalls().current();
    assert_eq!(got.len(), 1, "{got:?}");
    let al = &got[0];
    assert_eq!(
        (al.service.as_str(), al.container.as_str(), al.copy),
        ("Honeygain", "cashpilot-honeygain-2", 2)
    );
    assert_eq!(al.hours, 168);
    let bell = h.desktop.notifications().await.unwrap();
    assert!(
        bell.iter()
            .any(|n| n.title == "Honeygain copy 2: almost no traffic")
    );
}

/// A server that judges this computer's own copies does not see the proxied ones, so those
/// stay judged here. The hook asks with the time of the reading.
#[test]
fn the_hook_leaves_only_the_own_copies_to_the_server() {
    let mut rows = vec![];
    sent(&mut rows, "honeygain", 1, NOW, 12, 30_000_000);
    sent(&mut rows, "honeygain", 2, NOW, 12, 0);
    let mut behind_proxy = vec![];
    sent(&mut behind_proxy, "honeygain", 1, NOW, 12, 10_000);
    for r in &mut behind_proxy {
        r.container = "cashpilot-honeygain-p3".into();
    }
    rows.extend(behind_proxy);
    let dir = tempfile::TempDir::new().unwrap();
    let h = app_with(dir.path(), &rows);
    let judges = Arc::new(AtomicBool::new(false));
    let asked = Arc::clone(&judges);
    let hook = stall_hook(Arc::clone(&h.earnings), move |now| {
        assert_eq!(now, NOW);
        asked.load(Ordering::SeqCst)
    });
    let units = [
        unit("honeygain", 1, "running"),
        unit("honeygain", 2, "running"),
        proxied("honeygain", 3),
    ];
    let found = || {
        let alerts = h.earnings.stalls().current();
        let ids = alerts.iter().map(|al| (al.copy, al.proxy_id));
        ids.collect::<Vec<_>>()
    };
    hook(&units, NOW);
    assert_eq!(found(), [(0, 3), (2, 0)]);
    judges.store(true, Ordering::SeqCst);
    hook(&units, NOW);
    assert_eq!(found(), [(0, 3)]);
}

/// Hours that cannot be read decide nothing: an alert stays, also for a copy that stopped.
#[test]
fn the_hook_changes_nothing_when_the_hours_cannot_be_read() {
    let mut rows = vec![];
    sent(&mut rows, "honeygain", 1, NOW, 12, 30_000_000);
    sent(&mut rows, "honeygain", 2, NOW, 12, 0);
    let dir = tempfile::TempDir::new().unwrap();
    let h = app_with(dir.path(), &rows);
    let hook = stall_hook(Arc::clone(&h.earnings), |_| false);
    let running = [
        unit("honeygain", 1, "running"),
        unit("honeygain", 2, "running"),
    ];
    hook(&running, NOW);
    assert_eq!(h.earnings.stalls().current().len(), 1);
    h.desktop
        .with_store_mut(|store| {
            store
                .connection()
                .execute_batch("ALTER TABLE usage_hourly RENAME TO usage_hourly_away")
                .unwrap();
        })
        .unwrap();
    let stopped = [
        unit("honeygain", 1, "running"),
        unit("honeygain", 2, "exited"),
    ];
    hook(&stopped, NOW);
    assert_eq!(h.earnings.stalls().current().len(), 1);
}

/// Two quiet copies through two proxies both have copy 0. They are listed by proxy, so two
/// reads of the same alerts never differ.
#[test]
fn proxied_copies_are_listed_by_proxy() {
    let mut rows = vec![];
    sent(&mut rows, "honeygain", 1, NOW, 12, 30_000_000);
    sent(&mut rows, "honeygain", 2, NOW, 12, 30_000_000);
    sent(&mut rows, "honeygain", 3, NOW, 12, 30_000_000);
    let mut units = listing("honeygain", 3, &[]);
    for proxy_id in [3, 7, 10] {
        let copy = proxied("honeygain", proxy_id);
        let mut mine = vec![];
        sent(&mut mine, "honeygain", 1, NOW, 12, 0);
        for r in &mut mine {
            r.container.clone_from(&copy.name);
        }
        rows.extend(mine);
        units.push(ListedCopy {
            slug: copy.slug,
            name: copy.name,
            status: copy.status,
            instance: 0,
            proxy_id,
        });
    }
    let s = StallAlerts::default();
    check(&s, &units, &rows, NOW);
    let ids: Vec<i64> = s.current().iter().map(|al| al.proxy_id).collect();
    assert_eq!(ids, [3, 7, 10]);
}
