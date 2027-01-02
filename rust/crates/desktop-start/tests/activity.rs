//! Activity in the app that runs: the rounds, the switch, and what an earlier version left.

mod support;

use cashpilot_desktop_app::{DesktopApp, SHUTDOWN_WAIT};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};
use support::docker::FakeDocker;
use support::*;
use tokio::runtime::Handle;

const ENGINE: &str = "ENGINE-1";
const EARNER: &str = "cashpilot-earner";
const PROBE: &str = "cashpilot-activity-probe-";
/// The app waits for the end of a helper container, and removes it.
const WAIT: &str = "of a probe: /wait?";
const DELETE: &str = "of a probe: DELETE /containers/";
const DAY: i64 = 24 * 60 * 60;
/// What the service talks to in these tests: a mail server of the documentation.
const REMOTE: &str = "203.0.113.25";

/// What a helper container prints about the service.
fn measured() -> String {
    json!({
        "v": 1, "netns": "net:[1]", "classified": true,
        "snmp_end": {
            "tcp": {"ActiveOpens": 10, "PassiveOpens": 2, "AttemptFails": 1, "EstabResets": 0, "CurrEstab": 3},
            "udp": {"InDatagrams": 5, "OutDatagrams": 6},
        },
        "summary": {
            "est_max": 3, "syn_sent_max": 0, "udp_bound": 1, "listen_ports": [], "remotes_total": 1,
            "truncated": false, "out": [["tcp", REMOTE, 25, "public", 2, {"est": 1}]], "in": [],
        },
    })
    .to_string()
}

fn docker() -> FakeDocker {
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    docker.prints(&measured());
    docker
}

fn start_with(
    docker: &FakeDocker,
    dir: &Path,
    each: fn(&Arc<DesktopApp>, &'static str),
) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.activity.next = |_| Duration::from_millis(50);
    parts.each_round = each;
    let app = with_parts(parts);
    app.desktop
        .start(options(dir, false), &Handle::current(), &a_turn())
        .unwrap();
    app
}

/// The rounds come one after the other without the 5 minutes between them.
fn start(docker: &FakeDocker, dir: &Path) -> Started {
    start_with(docker, dir, |_, _| {})
}

/// A folder whose database is complete, as the takeover leaves it, with `rows` and the switch.
async fn taken_over(dir: &Path, on: bool, rows: &str) {
    let none = FakeDocker::new(ENGINE);
    let app = support::start(&none, dir, false);
    app.in_order().await;
    app.close().await;
    db(dir).execute_batch(rows).unwrap();
    let config = std::fs::read(dir.join("config.json")).unwrap();
    let mut config: Value = serde_json::from_slice(&config).unwrap();
    config["activityEnabled"] = json!(on);
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
}

fn ago(seconds: i64) -> i64 {
    chrono::Utc::now().timestamp() - seconds
}

fn address(ip: &str, seconds: i64) -> String {
    let at = ago(seconds);
    format!(
        "INSERT INTO activity_dest_raw (container, window_end, dir, proto, ip, port, class)
         VALUES ('c', {at}, 'out', 'tcp', '{ip}', 443, 'public');"
    )
}

fn addresses(dir: &Path) -> Vec<String> {
    let db = db(dir);
    let mut all = db
        .prepare("SELECT ip FROM activity_dest_raw ORDER BY ip")
        .unwrap();
    let all = all.query_map([], |row| row.get(0)).unwrap();
    all.map(Result::unwrap).collect()
}

fn count(dir: &Path, table: &str) -> i64 {
    let all = format!("SELECT COUNT(*) FROM {table}");
    db(dir).query_row(&all, [], |row| row.get(0)).unwrap()
}

fn is_in_a_file(dir: &Path, text: &str) -> bool {
    ["", "-wal"].iter().any(|end| {
        let file = dir.join(format!("data/cashpilot-desktop.db{end}"));
        let bytes = std::fs::read(file).unwrap_or_default();
        bytes.windows(text.len()).any(|w| w == text.as_bytes())
    })
}

fn probes(docker: &FakeDocker) -> Vec<String> {
    let all = docker.names().into_keys();
    all.filter(|n| n.starts_with(PROBE)).collect()
}

/// As the app and an earlier version name themselves: the computer and the data folder.
fn worker(dir: &Path) -> String {
    let host = cashpilot_desktop_app::device_hostname();
    cashpilot_desktop_activity::activity_worker_id(&host, dir.join("data").to_str().unwrap())
}

fn probe_of(worker: &str) -> Value {
    json!({"Labels": {
        "cashpilot.managed": null, "cashpilot.runtime": null,
        "cashpilot.probe": "activity", "cashpilot.probe.worker": worker,
    }})
}

/// Nobody switched it on, so Docker is only asked once, for what an earlier run can have left.
#[tokio::test]
async fn it_is_off_and_measures_nothing_until_the_user_switches_it_on() {
    static ROUNDS: AtomicUsize = AtomicUsize::new(0);
    let dir = tempfile::tempdir().unwrap();
    let docker = docker();
    let app = start_with(&docker, dir.path(), |_, name| {
        ROUNDS.fetch_add(usize::from(name == "activity"), SeqCst);
    });
    until("some rounds", || ROUNDS.load(SeqCst) > 3).await;
    let activity = app.desktop.activity().unwrap();
    let shown = activity.get_activity(1).unwrap();
    assert!(!shown.enabled);
    assert_eq!((shown.containers.len(), shown.round.at), (0, 0));
    assert_eq!(sweeps(&docker), 1, "{:?}", docker.requests());

    assert!(activity.set_activity_enabled(true).await.unwrap().enabled);
    // The alert is the last thing that a round writes.
    until("an alert", || {
        !activity.get_activity(1).unwrap().alerts.is_empty()
    })
    .await;
    let shown = activity.get_activity(1).unwrap();
    assert_eq!(shown.containers[0].container, EARNER);
    assert_eq!(shown.containers[0].status, "ok");
    assert_eq!(shown.round.worker_status, "ok");
    assert_eq!(shown.alerts.len(), 1, "one alert for the mail");
    let detail = activity.get_activity_detail(EARNER, 1).unwrap();
    assert_eq!(detail.raw[0].ip, REMOTE);
    app.close().await;
    assert_eq!(probes(&docker), [""; 0]);
    // The address is on the page and nowhere else.
    assert!(!app.events.said().contains(REMOTE), "{}", app.events.said());
    assert_eq!(app.events.errors(), [""; 0]);
}

/// The totals and the alerts stay, and the next start has the switch as it was left.
#[tokio::test]
async fn switching_it_off_deletes_the_addresses_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    taken_over(dir, true, "").await;
    let docker = docker();
    let app = start(&docker, dir);
    until("an address", || !addresses(dir).is_empty()).await;
    let activity = app.desktop.activity().unwrap();
    assert!(!activity.set_activity_enabled(false).await.unwrap().enabled);
    assert_eq!(addresses(dir), [""; 0]);
    assert!(!is_in_a_file(dir, REMOTE));
    let kept = ["activity_samples", "activity_hourly", "activity_alerts"];
    let before = kept.map(|table| count(dir, table));
    assert!(before.iter().all(|n| *n > 0), "{before:?}");
    // A round that ran then stores nothing.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(kept.map(|table| count(dir, table)), before);
    assert_eq!(addresses(dir), [""; 0]);
    app.close().await;

    let app = start(&docker, dir);
    let activity = app.desktop.activity().unwrap();
    assert!(!activity.get_activity(1).unwrap().enabled);
    let gone = activity.delete_activity_data().unwrap();
    assert_eq!((gone.containers.len(), gone.alerts.len()), (0, 0));
    assert_eq!(kept.map(|table| count(dir, table)), [0; 3]);
    app.close().await;
}

/// The switch, the history and the alerts of an earlier version stay, and its probe goes. An
/// address goes after a day, and at once where Activity is off.
#[tokio::test]
async fn what_an_earlier_version_left_is_kept() {
    for on in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let at = ago(3600);
        let rows = format!(
            "INSERT INTO activity_samples (container, window_end, status) VALUES ('c', {at}, 'ok');
             INSERT INTO activity_hourly (container, hour, dim, value, sightings)
             VALUES ('c', {at} / 3600 * 3600, 'port', 'tcp/443', 7);
             INSERT INTO activity_alerts (kind, subject, message, created_at)
             VALUES ('activity_lan', 'c:lan', 'it looked around', {at});"
        );
        let old = address("203.0.113.71", DAY + 60) + &address("203.0.113.72", 40 * DAY);
        let young = address("198.51.100.1", DAY - 600) + &address("198.51.100.2", 0);
        taken_over(dir, on, &[rows, old, young].concat()).await;
        assert!(is_in_a_file(dir, "203.0.113.7"));

        let docker = FakeDocker::new(ENGINE);
        let (left, other) = (format!("{PROBE}left"), format!("{PROBE}other"));
        docker.add(&left, "", "running", probe_of(&worker(dir)));
        docker.add(&other, "", "running", probe_of("somebody else"));

        let app = start(&docker, dir);
        let stay: &[&str] = match on {
            true => &["198.51.100.1", "198.51.100.2"],
            false => &[],
        };
        until("deletion of the addresses", || addresses(dir) == stay).await;
        until("empty log", || !is_in_a_file(dir, "203.0.113.7")).await;
        until("end of the old probe", || {
            probes(&docker) == [other.clone()]
        })
        .await;
        let shown = app.desktop.activity().unwrap().get_activity(1).unwrap();
        assert_eq!(shown.enabled, on);
        assert_eq!(shown.containers[0].container, "c");
        assert_eq!(shown.containers[0].top_ports[0].sightings, 7);
        assert_eq!(shown.alerts[0].message, "it looked around");
        assert_eq!(app.events.errors(), [""; 0]);
        app.close().await;
    }
}

/// Closing cancels a round in the middle, and waits until its container is gone.
#[tokio::test]
async fn closing_during_a_round_leaves_no_probe() {
    for held in [
        "after /containers/create?name=cashpilot-activity",
        WAIT,
        "of a probe: /logs?",
    ] {
        let dir = tempfile::tempdir().unwrap();
        taken_over(dir.path(), true, "").await;
        let docker = docker();
        docker.hold(held);
        let app = start(&docker, dir.path());
        docker.arrived(held).await;
        assert_eq!(probes(&docker).len(), 1, "{held}");
        app.close().await;
        assert_eq!(probes(&docker), [""; 0], "{held}");
        assert_eq!(count(dir.path(), "activity_samples"), 0, "{held}");
        docker.let_go(held);
    }
}

/// How many times it looked for helper containers.
fn sweeps(docker: &FakeDocker) -> usize {
    let all = docker.requests();
    all.iter().filter(|r| r.contains("cashpilot.probe")).count()
}

/// The user switched it off, so the log of a helper that stayed may not stay either. Also when
/// Docker comes later. While another app has one, each round looks once, because that app can
/// crash. When it is gone too, nobody looks again.
#[tokio::test]
async fn a_left_probe_goes_also_while_it_is_off() {
    static ROUNDS: AtomicUsize = AtomicUsize::new(0);
    for down in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        taken_over(dir, false, "").await;
        let docker = docker();
        let (left, other) = (format!("{PROBE}left"), format!("{PROBE}other"));
        docker.add(&left, "", "exited", probe_of(&worker(dir)));
        let mut others = probe_of("somebody else");
        others["FinishedAt"] = json!("2026-12-25T00:00:00Z");
        docker.add(&other, "", "running", others);
        docker.set_down(down);
        let app = start_with(&docker, dir, |_, name| {
            ROUNDS.fetch_add(usize::from(name == "activity"), SeqCst);
        });
        let rounds = async |n: usize| {
            let after = ROUNDS.load(SeqCst) + n;
            until("some rounds", || ROUNDS.load(SeqCst) >= after).await;
        };
        if down {
            rounds(3).await;
            assert_eq!(probes(&docker).len(), 2);
            docker.set_down(false);
        }
        until("end of the probe", || probes(&docker) == [other.clone()]).await;
        rounds(2).await;
        let (round, before) = (ROUNDS.load(SeqCst), sweeps(&docker));
        rounds(5).await;
        let looks = sweeps(&docker) - before;
        let most = ROUNDS.load(SeqCst) - round + 1;
        assert!(
            (4..=most).contains(&looks),
            "{looks} of {most}, down: {down}"
        );
        assert_eq!(probes(&docker), [other.as_str()]);

        docker.set_status(&other, "exited");
        until("end of the other probe", || probes(&docker).is_empty()).await;
        rounds(2).await;
        let before = sweeps(&docker);
        rounds(5).await;
        assert_eq!(sweeps(&docker), before, "down: {down}");
        assert_eq!(app.events.errors(), [""; 0]);
        app.close().await;
    }
}

/// The round in which the user switches it off cannot remove its helper. A later look does.
#[tokio::test]
async fn the_probe_of_the_last_round_goes_after_the_switch() {
    const REMOVE: &str = "DELETE /containers/";
    let dir = tempfile::tempdir().unwrap();
    taken_over(dir.path(), true, "").await;
    let docker = docker();
    docker.hold(WAIT);
    let app = start(&docker, dir.path());
    docker.arrived(WAIT).await;
    let activity = app.desktop.activity().unwrap();
    activity.set_activity_enabled(false).await.unwrap();
    docker.refuse(REMOVE);
    docker.let_go(WAIT);
    until("a refused removal", || docker.asked(REMOVE)).await;
    assert_eq!(probes(&docker).len(), 1);
    docker.refuse_nothing();
    until("end of the probe", || probes(&docker).is_empty()).await;
    app.close().await;
}

/// The next round is far away in these.
fn start_slow(docker: &FakeDocker, dir: &Path) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.activity.next = |_| Duration::from_secs(3600);
    let app = with_parts(parts);
    app.desktop
        .start(options(dir, false), &Handle::current(), &a_turn())
        .unwrap();
    app
}

/// Who comes from an earlier version and never switches it on keeps no old address, and does not
/// wait for the first round.
#[tokio::test]
async fn the_start_deletes_the_addresses_while_it_is_off() {
    let dir = tempfile::tempdir().unwrap();
    let rows = address("203.0.113.71", DAY + 60) + &address("198.51.100.1", 0);
    taken_over(dir.path(), false, &rows).await;
    let docker = FakeDocker::new(ENGINE);
    let app = start_slow(&docker, dir.path());
    until("deletion", || addresses(dir.path()).is_empty()).await;
    until("empty log", || !is_in_a_file(dir.path(), "203.0.113.7")).await;
    app.close().await;
}

/// Docker does not answer at all: at the start, and also later.
#[tokio::test]
async fn without_docker_an_address_goes_after_a_day_too() {
    let dir = tempfile::tempdir().unwrap();
    let rows = address("203.0.113.71", DAY + 60) + &address("198.51.100.1", 0);
    taken_over(dir.path(), true, &rows).await;
    let docker = FakeDocker::new(ENGINE);
    docker.set_down(true);
    let app = start_slow(&docker, dir.path());
    until("deletion", || addresses(dir.path()) == ["198.51.100.1"]).await;
    app.close().await;
}

/// Closing during a round of a Docker that hangs cuts the removal of the probe short. The next
/// start removes that probe, and leaves the one of somebody else alone.
#[tokio::test]
async fn a_docker_that_hangs_does_not_keep_the_app_open() {
    let dir = tempfile::tempdir().unwrap();
    taken_over(dir.path(), true, "").await;
    let docker = docker();
    let other = format!("{PROBE}other");
    docker.add(&other, "", "running", probe_of("somebody else"));
    docker.hold(WAIT);
    docker.hold(DELETE);
    let app = start(&docker, dir.path());
    docker.arrived(WAIT).await;
    let began = Instant::now();
    let desktop = Arc::clone(&app.desktop.app);
    let closed = tokio::task::spawn_blocking(move || desktop.shutdown());
    closed.await.unwrap().unwrap();
    let took = began.elapsed();
    println!("closed after {took:?}");
    // The cut is at 2 seconds. Without it the app waits for the whole SHUTDOWN_WAIT. A busy
    // computer needs the time between.
    assert!(took < SHUTDOWN_WAIT * 4 / 5, "{took:?}");
    let left = probes(&docker);
    let left: Vec<_> = left.iter().filter(|name| **name != other).collect();
    assert_eq!(left.len(), 1, "it hangs");
    let left = docker.id(left[0]).unwrap();

    let next = start_slow(&docker, dir.path());
    until("end of the probe", || probes(&docker) == [other.clone()]).await;
    assert!(docker.asked(&format!("DELETE /containers/{left}")));
    next.close().await;
    docker.let_go(WAIT);
    docker.let_go(DELETE);
}

/// Another app on the same Docker does its rounds and leaves the probe of this one alone.
#[tokio::test]
async fn two_apps_do_not_remove_the_probes_of_each_other() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    taken_over(one.path(), true, "").await;
    taken_over(two.path(), true, "").await;
    let docker = docker();
    docker.hold(WAIT);
    let first = start(&docker, one.path());
    docker.arrived(WAIT).await;
    let running = probes(&docker);
    assert_eq!(running.len(), 1);
    let second = start(&docker, two.path());
    let activity = second.desktop.activity().unwrap();
    until("a round of the second", || {
        !activity.get_activity(1).unwrap().containers.is_empty()
    })
    .await;
    second.close().await;
    assert_eq!(probes(&docker), running);
    docker.let_go(WAIT);
    let activity = first.desktop.activity().unwrap();
    until("the end of the first round", || {
        activity.get_activity(1).unwrap().round.at > 0
    })
    .await;
    let shown = activity.get_activity(1).unwrap();
    assert_eq!(shown.containers[0].status, "ok");
    first.close().await;
}

/// Another program saves the settings for a moment. The switch waits, and everything else goes on.
#[tokio::test]
async fn the_switch_waits_for_another_program_that_has_the_settings() {
    let dir = tempfile::tempdir().unwrap();
    let docker = docker();
    let app = start(&docker, dir.path());
    app.in_order().await;
    let lock = std::fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.path().join("config.json.lock"))
        .unwrap();
    lock.lock().unwrap();
    let activity = Arc::clone(app.desktop.activity().unwrap());
    let on = Handle::current();
    let switch =
        tokio::task::spawn_blocking(move || on.block_on(activity.set_activity_enabled(true)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!switch.is_finished());
    let activity = app.desktop.activity().unwrap();
    assert!(!activity.get_activity(1).unwrap().enabled);
    lock.unlock().unwrap();
    assert!(switch.await.unwrap().unwrap().enabled);
    app.close().await;
}

/// Before the app is ready, and after its end, a command says so.
#[tokio::test]
async fn without_an_app_there_is_no_activity() {
    let docker = docker();
    let app = put_together(docker.port);
    assert!(app.desktop.activity().is_err());
}
