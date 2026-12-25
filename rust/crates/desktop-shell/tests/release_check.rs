//! L24 and L25 against the Go vectors of `internal/releasecheck/releasecheck_test.go`
//! and `app_release_check_test.go` at `9aeb83bc`, with the repository moved to the
//! lockstep `GeiserX/CashPilot` and a `CashPilot-Desktop-*` asset required.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use cashpilot_desktop_runtime::config::{DesktopConfig, load_config, save_config};
use cashpilot_desktop_shell::release::{
    self, Release, ReleaseChecker, ReleaseFetcher, ReleaseNotice, UpdateCheck, due, newer, parse,
};
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PAGE: &str = "https://github.com/GeiserX/CashPilot/releases/tag/v2.4.0";

fn body(tag: &str, html: &str) -> String {
    format!(
        r#"{{"tag_name":"{tag}","html_url":"{html}","assets":[{{"name":"docker-compose.yml"}},{{"name":"CashPilot-Desktop-linux-amd64.tar.gz"}}]}}"#
    )
}

#[test]
fn parse_accepts_a_plain_release_with_a_desktop_asset() {
    let r = parse(body("v2.4.0", PAGE).as_bytes()).unwrap();
    assert_eq!(
        r,
        Release {
            tag: "v2.4.0".into(),
            url: PAGE.into()
        }
    );
}

#[test]
fn parse_refuses_anything_but_a_published_plain_tag() {
    let with_asset = |extra: &str| {
        format!(r#"{{{extra},"assets":[{{"name":"CashPilot-Desktop-linux-amd64.tar.gz"}}]}}"#)
    };
    for b in [
        with_asset(r#""tag_name":"v2.4.0-rc1""#),
        with_asset(r#""tag_name":"2.4.0""#),
        with_asset(r#""tag_name":"v02.4.0""#),
        with_asset(r#""tag_name":"v2.4""#),
        with_asset(r#""tag_name":"v1234567890.0.0""#),
        with_asset(r#""tag_name":"v2.4.0","draft":true"#),
        with_asset(r#""tag_name":"v2.4.0","prerelease":true"#),
        with_asset(r#""tag_name":123"#),
        "not json".to_owned(),
    ] {
        assert!(parse(b.as_bytes()).is_err(), "{b} parsed");
    }
}

#[test]
fn parse_refuses_a_release_without_a_desktop_download() {
    // The lockstep release is a Desktop release only when it carries Desktop files.
    for b in [
        r#"{"tag_name":"v4.0.0"}"#,
        r#"{"tag_name":"v4.0.0","assets":[]}"#,
        r#"{"tag_name":"v4.0.0","assets":[{"name":"docker-compose.yml"},{"name":"SHA256SUMS"}]}"#,
        r#"{"tag_name":"v4.0.0","assets":[{"name":"cashpilot-desktop-linux.tar.gz"}]}"#,
    ] {
        let err = parse(b.as_bytes()).unwrap_err();
        assert!(err.contains("CashPilot-Desktop-"), "{b}: {err}");
    }
}

#[test]
fn parse_never_keeps_a_link_outside_the_releases() {
    for link in [
        "https://evil.example/releases/",
        "https://github.com/GeiserX/CashPilot/issues/1",
        "https://github.com/GeiserX/CashPilot-evil/releases/",
        "https://github.com/GeiserX/CashPilot-Desktop/releases/tag/v2.4.0",
        "javascript:alert(1)",
        "https://github.com/GeiserX/CashPilot/releases/x\\\" onclick=\\\"y",
        "",
    ] {
        let r = parse(body("v2.4.0", link).as_bytes()).unwrap();
        assert_eq!(r.url, PAGE, "html_url {link:?} kept");
    }
}

#[test]
fn newer_matches_go() {
    for (latest, current, want) in [
        ("v2.10.0", "2.9.0", true),
        ("v2.4.0", "2.3.0", true),
        ("v3.0.0", "2.99.99", true),
        ("v2.3.1", "2.3.0", true),
        ("v2.3.0", "2.3.0", false),
        ("v2.3.0", "2.4.0", false),
        ("v2.4.0", "", false),
        ("v2.4.0", "dev", false),
        ("", "2.3.0", false),
        ("v2.4.0-rc1", "2.3.0", false),
        ("v4.0.0", "v2.3.0", true),
    ] {
        assert_eq!(
            newer(latest, current),
            want,
            "newer({latest:?}, {current:?})"
        );
    }
}

fn go_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap()
}

#[test]
fn due_matches_go() {
    let now = go_now();
    let stamp = |d: ChronoDuration| release::stamp(now + d);
    for (last, want) in [
        (String::new(), true),
        ("garbage".to_owned(), true),
        (
            stamp(-ChronoDuration::hours(23) - ChronoDuration::minutes(59)),
            false,
        ),
        (stamp(-ChronoDuration::hours(24)), true),
        (stamp(-ChronoDuration::hours(48)), true),
        (stamp(ChronoDuration::hours(1)), true),
        (stamp(ChronoDuration::zero()), false),
    ] {
        assert_eq!(due(&last, now), want, "due({last:?})");
    }
    assert_eq!(release::stamp(now), "2026-12-09T12:00:00Z");
}

/// A one-shot HTTP server that reads the whole request before it answers.
async fn serve_once(
    status: &'static str,
    reply: String,
) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            req.extend_from_slice(&buf[..n]);
        }
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        sock.shutdown().await.ok();
        String::from_utf8_lossy(&req).into_owned()
    });
    (format!("http://{addr}"), task)
}

#[tokio::test(flavor = "current_thread")]
async fn fetch_sends_only_the_two_headers() {
    let (base, task) = serve_once("200 OK", body("v2.4.0", PAGE)).await;
    let client = release::http_client().unwrap();
    let r = release::fetch(&client, &format!("{base}/latest"))
        .await
        .unwrap();
    assert_eq!(r.tag, "v2.4.0");
    let req = task.await.unwrap();
    let mut lines = req.split("\r\n");
    assert_eq!(lines.next().unwrap(), "GET /latest HTTP/1.1");
    let mut saw_ua = false;
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':').unwrap();
        match name.to_ascii_lowercase().as_str() {
            "user-agent" => {
                assert_eq!(value.trim(), "CashPilotClub-Desktop");
                saw_ua = true;
            }
            "accept" => assert_eq!(value.trim(), "application/vnd.github+json"),
            "host" | "accept-encoding" => {}
            other => panic!("unexpected header {other}: {value}"),
        }
    }
    assert!(saw_ua);
}

#[tokio::test(flavor = "current_thread")]
async fn fetch_treats_any_other_status_as_an_error() {
    let (base, task) = serve_once("403 Forbidden", String::new()).await;
    let client = release::http_client().unwrap();
    assert!(release::fetch(&client, &base).await.is_err());
    task.await.unwrap();
}

/// After a rename GitHub answers the old name with a 301 to the repository's ID.
#[tokio::test(flavor = "current_thread")]
async fn fetch_follows_a_renamed_repository() {
    let (new, second) = serve_once("200 OK", body("v2.4.0", PAGE)).await;
    let moved: &'static str =
        format!("301 Moved Permanently\r\nLocation: {new}/repositories/1/releases/latest").leak();
    let (old, first) = serve_once(moved, String::new()).await;
    let client = release::http_client().unwrap();
    let r = release::fetch(&client, &old).await.unwrap();
    assert_eq!(r.tag, "v2.4.0");
    first.await.unwrap();
    assert!(
        second
            .await
            .unwrap()
            .starts_with("GET /repositories/1/releases/latest ")
    );
}

struct Stub {
    hits: AtomicUsize,
    answer: Mutex<Result<Release, String>>,
}

impl Stub {
    fn new(tag: &str) -> Self {
        Self {
            hits: AtomicUsize::new(0),
            answer: Mutex::new(Ok(release_of(tag))),
        }
    }
    fn set(&self, answer: Result<Release, String>) {
        *self.answer.lock().unwrap() = answer;
    }
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

fn release_of(tag: &str) -> Release {
    Release {
        tag: tag.into(),
        url: format!("https://github.com/GeiserX/CashPilot/releases/tag/{tag}"),
    }
}

impl ReleaseFetcher for Stub {
    fn fetch(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Release, String>> + Send + '_>>
    {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let answer = self.answer.lock().unwrap().clone();
        Box::pin(async move { answer })
    }
}

fn app_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    save_config(dir.path(), &DesktopConfig::default()).unwrap();
    dir
}

fn notice(dir: &std::path::Path, version: &str) -> Option<ReleaseNotice> {
    release::release_notice_at(dir, version)
}

fn noop() {}

#[tokio::test(flavor = "current_thread")]
async fn two_checks_in_one_day_ask_github_once() {
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path());
    let stub = Stub::new("v2.4.0");
    let mut now = go_now();
    checker.run(&stub, now, &noop).await;
    now += ChronoDuration::hours(23);
    checker.run(&stub, now, &noop).await;
    assert_eq!(stub.hits(), 1);
    now += ChronoDuration::hours(1);
    checker.run(&stub, now, &noop).await;
    assert_eq!(stub.hits(), 2, "a day later");
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_check_still_counts_for_the_day() {
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path());
    let stub = Stub::new("v2.4.0");
    stub.set(Err("releasecheck: GitHub answered 403".into()));
    let mut now = go_now();
    assert!(checker.run(&stub, now, &noop).await);
    now += ChronoDuration::hours(1);
    stub.set(Ok(release_of("v2.4.0")));
    checker.run(&stub, now, &noop).await;
    assert_eq!(stub.hits(), 1, "hits after a refused request");
    assert_eq!(notice(dir.path(), "v2.3.0"), None);
    // The claim is on disk with Go's field name and stamp.
    let (cfg, _) = load_config(dir.path()).unwrap();
    assert_eq!(
        cfg.extra["updateCheck"],
        serde_json::json!({"lastCheck": "2026-12-09T12:00:00Z"})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn off_asks_nothing() {
    let dir = app_dir();
    let (mut cfg, _) = load_config(dir.path()).unwrap();
    cfg.extra
        .insert("updateCheckOff".into(), serde_json::Value::Bool(true));
    save_config(dir.path(), &cfg).unwrap();
    let checker = ReleaseChecker::new(dir.path());
    let stub = Stub::new("v2.4.0");
    assert!(!checker.run(&stub, go_now(), &noop).await);
    assert_eq!(stub.hits(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn notice_shows_only_when_newer_and_not_dismissed() {
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path());
    let stub = Stub::new("v2.4.0");
    let announced = AtomicUsize::new(0);
    let announce = || {
        announced.fetch_add(1, Ordering::SeqCst);
    };
    let mut now = go_now();
    checker.run(&stub, now, &announce).await;
    assert_eq!(announced.load(Ordering::SeqCst), 1);
    let n = notice(dir.path(), "v2.3.0").expect("a notice");
    assert_eq!(
        n,
        ReleaseNotice {
            version: "2.4.0".into(),
            url: "https://github.com/GeiserX/CashPilot/releases/tag/v2.4.0".into()
        }
    );
    // Go's JSON shape for GetAppState.releaseNotice.
    assert_eq!(
        serde_json::to_value(&n).unwrap(),
        serde_json::json!({"version":"2.4.0","url":"https://github.com/GeiserX/CashPilot/releases/tag/v2.4.0"})
    );
    release::dismiss_release_notice(dir.path(), &n.version).unwrap();
    assert_eq!(
        notice(dir.path(), "v2.3.0"),
        None,
        "a dismissed notice came back"
    );
    let (cfg, _) = load_config(dir.path()).unwrap();
    let state: UpdateCheck = release::read_state(&cfg).unwrap();
    assert_eq!(state.dismissed, "v2.4.0");

    stub.set(Ok(release_of("v2.5.0")));
    now += ChronoDuration::hours(25);
    checker.run(&stub, now, &announce).await;
    assert_eq!(announced.load(Ordering::SeqCst), 2);
    assert_eq!(
        notice(dir.path(), "v2.3.0").map(|n| n.version),
        Some("2.5.0".into())
    );
    assert_eq!(notice(dir.path(), "v2.5.0"), None, "the running version");
    assert_eq!(notice(dir.path(), ""), None, "a build without a version");
}

#[tokio::test(flavor = "current_thread")]
async fn turning_the_check_off_hides_the_notice_and_on_brings_it_back() {
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path());
    checker.run(&Stub::new("v2.4.0"), go_now(), &noop).await;
    assert!(notice(dir.path(), "2.3.0").is_some());
    let (mut cfg, _) = load_config(dir.path()).unwrap();
    cfg.extra
        .insert("updateCheckOff".into(), serde_json::Value::Bool(true));
    save_config(dir.path(), &cfg).unwrap();
    assert_eq!(notice(dir.path(), "2.3.0"), None);
    cfg.extra.remove("updateCheckOff");
    save_config(dir.path(), &cfg).unwrap();
    assert!(notice(dir.path(), "2.3.0").is_some());
}

#[tokio::test(flavor = "current_thread")]
async fn a_result_another_claim_superseded_is_dropped() {
    // Go saveReleaseResult: a later claim by another window supersedes this result.
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path());
    struct Racing<'a> {
        dir: &'a std::path::Path,
    }
    impl ReleaseFetcher for Racing<'_> {
        fn fetch(
            &self,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Release, String>> + Send + '_>>
        {
            let (mut cfg, _) = load_config(self.dir).unwrap();
            cfg.extra.insert(
                "updateCheck".into(),
                serde_json::json!({"lastCheck":"2026-12-09T12:00:01Z"}),
            );
            save_config(self.dir, &cfg).unwrap();
            Box::pin(async { Ok(release_of("v2.4.0")) })
        }
    }
    let announced = AtomicUsize::new(0);
    let announce = || {
        announced.fetch_add(1, Ordering::SeqCst);
    };
    checker
        .run(&Racing { dir: dir.path() }, go_now(), &announce)
        .await;
    assert_eq!(announced.load(Ordering::SeqCst), 0);
    assert_eq!(notice(dir.path(), "2.3.0"), None);
}

#[test]
fn dismiss_accepts_a_bare_or_a_v_version() {
    let dir = app_dir();
    release::dismiss_release_notice(dir.path(), "v4.1.0").unwrap();
    let (cfg, _) = load_config(dir.path()).unwrap();
    assert_eq!(
        cfg.extra["updateCheck"],
        serde_json::json!({"dismissed":"v4.1.0"})
    );
    release::dismiss_release_notice(dir.path(), "4.2.0").unwrap();
    let (cfg, _) = load_config(dir.path()).unwrap();
    assert_eq!(
        cfg.extra["updateCheck"],
        serde_json::json!({"dismissed":"v4.2.0"})
    );
}

#[test]
fn an_unreadable_state_shows_nothing_and_claims_nothing() {
    let dir = app_dir();
    let (mut cfg, _) = load_config(dir.path()).unwrap();
    cfg.extra
        .insert("updateCheck".into(), serde_json::json!("not an object"));
    save_config(dir.path(), &cfg).unwrap();
    assert_eq!(notice(dir.path(), "2.3.0"), None);
    assert!(release::dismiss_release_notice(dir.path(), "4.1.0").is_err());
}

/// Go passes the window's context to the request (`app_release_check.go:91`): quitting
/// stops a slow request at once, and the day stays claimed.
#[tokio::test(flavor = "current_thread")]
async fn cancelling_stops_the_request_in_flight() {
    struct Hanging(Mutex<Option<tokio::sync::oneshot::Sender<()>>>);
    impl ReleaseFetcher for Hanging {
        fn fetch(
            &self,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Release, String>> + Send + '_>>
        {
            // The user quits while the request waits on GitHub.
            if let Some(quit) = self.0.lock().unwrap().take() {
                let _ = quit.send(());
            }
            Box::pin(std::future::pending())
        }
    }
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path());
    let (quit, quitting) = tokio::sync::oneshot::channel();
    let fetcher = Hanging(Mutex::new(Some(quit)));
    let cancelled = async {
        let _ = quitting.await;
    };
    let done = checker.run_now_until(&fetcher, &noop, cancelled).await;
    assert_eq!(done, None, "the request in flight must stop");
    let (cfg, _) = load_config(dir.path()).unwrap();
    let state = release::read_state(&cfg).unwrap();
    assert!(!state.last_check.is_empty(), "the day stays claimed");
    assert!(state.latest.is_empty());

    // Not cancelled: the same call runs to the end.
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path());
    let stub = Stub::new("v2.4.0");
    let done = checker
        .run_now_until(&stub, &noop, std::future::pending())
        .await;
    assert_eq!(done, Some(true));
    assert_eq!(stub.hits(), 1);
}

#[tokio::test]
async fn cancelling_is_seen_while_another_process_holds_the_config_lock() {
    let dir = app_dir();
    std::fs::create_dir_all(dir.path()).unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.path().join("config.json.lock"))
        .unwrap();
    lock.lock().unwrap();
    // The holder lets go after 3 s; a blocking wait would return only then.
    let holder = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(3));
        drop(lock);
    });
    let checker = ReleaseChecker::new(dir.path());
    let stub = Stub::new("v2.4.0");
    let started = std::time::Instant::now();
    let cancelled = tokio::time::sleep(std::time::Duration::from_millis(100));
    let done = checker.run_now_until(&stub, &noop, cancelled).await;
    assert_eq!(done, None);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "cancelling waited for the lock: {:?}",
        started.elapsed()
    );
    assert_eq!(stub.hits(), 0);
    holder.join().unwrap();
}
