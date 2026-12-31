//! L24 and L25 against the Go vectors of `internal/releasecheck/releasecheck_test.go`
//! and `app_release_check_test.go` at `9aeb83bc`, with the repository moved to the
//! lockstep `GeiserX/CashPilot`, and the checksum file and the archive of this system
//! required.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use cashpilot_desktop_runtime::config::{DesktopConfig, load_config, save_config};
use cashpilot_desktop_shell::release::{
    self, Fetched, MAX_BODY, Release, ReleaseChecker, ReleaseFetcher, ReleaseNotice, UpdateCheck,
    due, newer, parse,
};
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PAGE: &str = "https://github.com/GeiserX/CashPilot/releases/tag/v2.4.0";

const ARCHIVE: &str = "CashPilot-Desktop-linux-amd64.tar.gz";
const SUMS: &str = "CashPilot-Desktop-SHA256SUMS";

/// One release of the list. Each file is its name, state and size.
fn entry(tag: &str, html: &str, files: &[(&str, &str, u64)]) -> serde_json::Value {
    let assets: Vec<_> = files
        .iter()
        .map(|(name, state, size)| serde_json::json!({"name": name, "state": state, "size": size}))
        .collect();
    serde_json::json!({"tag_name": tag, "html_url": html, "draft": false, "prerelease": false, "assets": assets})
}

fn complete(tag: &str) -> serde_json::Value {
    let files = [
        ("docker-compose.yml", "uploaded", 9),
        (ARCHIVE, "uploaded", 9),
        (SUMS, "uploaded", 9),
    ];
    entry(tag, &release_of(tag).url, &files)
}

fn server_only(tag: &str) -> serde_json::Value {
    let files = [
        ("docker-compose.yml", "uploaded", 9),
        ("SHA256SUMS", "uploaded", 9),
    ];
    entry(tag, &release_of(tag).url, &files)
}

fn list(entries: &[serde_json::Value]) -> String {
    serde_json::Value::from(entries).to_string()
}

fn offered(entries: &[serde_json::Value]) -> Option<String> {
    let found = parse(list(entries).as_bytes(), ARCHIVE).unwrap();
    found.map(|release| release.tag)
}

#[test]
fn the_highest_version_that_is_complete_is_offered() {
    let release = parse(list(&[complete("v2.4.0")]).as_bytes(), ARCHIVE).unwrap();
    assert_eq!(release, Some(release_of("v2.4.0")));
    // A server-only release above it, and a fix for an older version that came later.
    let entries = [
        server_only("v4.10.1"),
        complete("v3.7.9"),
        complete("v4.2.0"),
        complete("v4.10.0"),
        complete("v4.9.3"),
    ];
    assert_eq!(offered(&entries), Some("v4.10.0".into()));
    assert_eq!(
        offered(&[server_only("v4.0.3"), server_only("v4.0.0")]),
        None
    );
    assert_eq!(offered(&[]), None);
}

#[test]
fn only_a_published_plain_version_counts() {
    let with = |key: &str| {
        let mut release = complete("v9.0.0");
        release[key] = true.into();
        release
    };
    for other in [
        complete("v9.0.0-rc1"),
        complete("9.0.0"),
        complete("v09.0.0"),
        complete("v9.0"),
        complete("v1234567890.0.0"),
        with("draft"),
        with("prerelease"),
    ] {
        let entries = [other, complete("v2.4.0")];
        assert_eq!(offered(&entries), Some("v2.4.0".into()), "{entries:?}");
    }
}

#[test]
fn a_release_counts_only_when_the_checksums_and_this_archive_are_complete() {
    const UP: &str = "uploaded";
    let cases: [&[(&str, &str, u64)]; 12] = [
        &[],
        &[(ARCHIVE, UP, 9)],
        &[(ARCHIVE, "starter", 0)],
        &[(SUMS, UP, 9)],
        &[("CashPilot-Desktop-provenance.intoto.jsonl", "starter", 0)],
        &[(ARCHIVE, "starter", 9), (SUMS, UP, 9)],
        &[(ARCHIVE, UP, 9), (SUMS, "starter", 9)],
        &[(ARCHIVE, UP, 0), (SUMS, UP, 9)],
        &[(ARCHIVE, UP, 9), (SUMS, UP, 0)],
        &[(ARCHIVE, UP, 9), ("SHA256SUMS", UP, 9)],
        &[
            ("cashpilot-desktop-linux-amd64.tar.gz", UP, 9),
            (SUMS, UP, 9),
        ],
        &[
            ("CashPilot-Desktop-darwin-arm64.zip", UP, 9),
            ("CashPilot-Desktop-linux-arm64.tar.gz", UP, 9),
            (SUMS, UP, 9),
        ],
    ];
    for files in cases {
        let entries = [entry("v4.0.1", PAGE, files)];
        assert_eq!(offered(&entries), None, "{files:?}");
    }
}

#[test]
fn an_answer_that_is_not_a_whole_list_is_an_error() {
    let whole = list(&[complete("v2.4.0"), complete("v2.3.0")]);
    let mut bodies = vec![
        String::new(),
        "not json".to_owned(),
        "null".to_owned(),
        r#"{"message":"Not Found"}"#.to_owned(),
        complete("v2.4.0").to_string(),
        whole[..whole.len() - 1].to_owned(),
        whole[..whole.len() / 2].to_owned(),
        r#"[{"tag_name":123}]"#.to_owned(),
    ];
    for key in ["tag_name", "html_url", "draft", "prerelease", "assets"] {
        let mut release = complete("v2.4.0");
        release.as_object_mut().unwrap().remove(key);
        bodies.push(list(&[release]));
    }
    for body in bodies {
        assert!(parse(body.as_bytes(), ARCHIVE).is_err(), "{body} was read");
    }
}

#[test]
fn only_the_published_systems_have_an_archive() {
    for (os, arch, want) in [
        (
            "macos",
            "aarch64",
            Some("CashPilot-Desktop-darwin-arm64.zip"),
        ),
        (
            "macos",
            "x86_64",
            Some("CashPilot-Desktop-darwin-amd64.zip"),
        ),
        (
            "linux",
            "aarch64",
            Some("CashPilot-Desktop-linux-arm64.tar.gz"),
        ),
        ("linux", "x86_64", Some(ARCHIVE)),
        (
            "windows",
            "x86_64",
            Some("CashPilot-Desktop-windows-amd64-setup.exe"),
        ),
        (
            "windows",
            "aarch64",
            Some("CashPilot-Desktop-windows-arm64-setup.exe"),
        ),
        ("windows", "x86", None),
        ("linux", "riscv64", None),
        ("linux", "arm", None),
        ("freebsd", "x86_64", None),
        ("", "", None),
    ] {
        assert_eq!(release::archive_for(os, arch), want, "{os} {arch}");
    }
}

/// This build looks for its own file, and a system without one never asks.
#[tokio::test(flavor = "current_thread")]
async fn this_build_asks_for_its_own_archive_or_not_at_all() {
    let want = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("CashPilot-Desktop-darwin-arm64.zip")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("CashPilot-Desktop-darwin-amd64.zip")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("CashPilot-Desktop-linux-arm64.tar.gz")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("CashPilot-Desktop-linux-amd64.tar.gz")
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        Some("CashPilot-Desktop-windows-arm64-setup.exe")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("CashPilot-Desktop-windows-amd64-setup.exe")
    } else {
        None
    };
    assert_eq!(release::own_archive(), want);
    for archive in [
        want,
        Some("CashPilot-Desktop-darwin-arm64.zip"),
        Some(ARCHIVE),
        None,
    ] {
        let dir = app_dir();
        let stub = Stub::new("v2.4.0");
        let checker = ReleaseChecker::new(dir.path(), archive);
        let asked = checker.run(&stub, go_now(), &noop).await;
        assert_eq!(asked, archive.is_some());
        assert_eq!(stub.hits(), usize::from(archive.is_some()), "{archive:?}");
        assert_eq!(stub.asked.lock().unwrap().as_deref(), archive);
    }
}

#[test]
fn parse_refuses_releases_from_another_repository() {
    for link in [
        "https://evil.example/releases/",
        "https://github.com/GeiserX/CashPilot/issues/1",
        "https://github.com/GeiserX/CashPilot-evil/releases/",
        "https://github.com/GeiserX/CashPilot-Desktop/releases/tag/v2.4.0",
        "https://github.com/GeiserX/CashPilot-Club.evil/releases/tag/v2.4.0",
        "https://github.com/GeiserX/CashPilot-Club/releases/../../other/releases/1",
        "javascript:alert(1)",
        "https://github.com/GeiserX/CashPilot/releases/x\" onclick=\"y",
        "",
    ] {
        let mut release = complete("v2.4.0");
        release["html_url"] = link.into();
        assert!(
            parse(list(&[release]).as_bytes(), ARCHIVE).is_err(),
            "{link}"
        );
        assert_eq!(release::page_url("v2.4.0", link), PAGE);
    }
    for api in [
        serde_json::json!("https://api.github.com/repos/other/CashPilot/releases/1"),
        serde_json::json!("https://api.github.com/repos/GeiserX/CashPilot-Clubx/releases/1"),
        serde_json::Value::Null,
    ] {
        let mut wrong = server_only("v2.3.0");
        wrong["url"] = api;
        assert!(parse(list(&[complete("v2.4.0"), wrong]).as_bytes(), ARCHIVE).is_err());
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

/// Not `/latest`: a release for the server only would hide the newest Desktop version.
#[test]
fn the_check_reads_the_list_of_releases() {
    assert_eq!(
        release::RELEASES_URL,
        "https://api.github.com/repositories/1191597368/releases?per_page=30"
    );
}

/// A one-shot HTTP server that reads the whole request before it answers.
async fn serve_once(
    status: &'static str,
    reply: String,
    promised: usize,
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
            promised
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        sock.shutdown().await.ok();
        String::from_utf8_lossy(&req).into_owned()
    });
    (format!("http://{addr}"), task)
}

#[tokio::test(flavor = "current_thread")]
async fn fetch_sends_only_the_two_headers() {
    let (base, task) = {
        let reply = list(&[complete("v2.4.0")]);
        let size = reply.len();
        serve_once("200 OK", reply, size).await
    };
    let client = release::http_client().unwrap();
    let r = release::fetch(&client, &format!("{base}/releases?per_page=30"), ARCHIVE)
        .await
        .unwrap();
    assert_eq!(r, Some(release_of("v2.4.0")));
    let req = task.await.unwrap();
    let mut lines = req.split("\r\n");
    assert_eq!(lines.next().unwrap(), "GET /releases?per_page=30 HTTP/1.1");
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
async fn an_answer_that_says_nothing_about_the_releases_keeps_the_offer() {
    let good = list(&[complete("v9.0.0")]);
    let half = good[..good.len() / 2].to_owned();
    let long = format!("[{}]", " ".repeat(MAX_BODY - 2));
    let size = good.len();
    for (status, reply, promised) in [
        ("404 Not Found", good.clone(), size),
        ("403 Forbidden", good.clone(), size),
        ("500 Internal Server Error", good.clone(), size),
        // The connection ends before the whole answer is there.
        ("200 OK", half.clone(), size),
        ("200 OK", half.clone(), half.len()),
        // A whole list, but as long as the limit.
        ("200 OK", long, MAX_BODY),
    ] {
        let dir = app_dir();
        let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
        checker.run(&Stub::new("v2.4.0"), go_now(), &noop).await;
        let before = notice(dir.path(), "2.3.0");
        assert!(before.is_some());
        let (base, task) = serve_once(status, reply, promised).await;
        let fetcher = release::GithubFetcher::new(base).unwrap();
        let told = AtomicUsize::new(0);
        let announce = || {
            told.fetch_add(1, Ordering::SeqCst);
        };
        let later = go_now() + ChronoDuration::hours(25);
        assert!(checker.run(&fetcher, later, &announce).await);
        task.await.unwrap();
        assert_eq!(notice(dir.path(), "2.3.0"), before, "{status}, {promised}");
        assert_eq!(told.load(Ordering::SeqCst), 0);
    }
}

/// A list that was read is the truth, also when it has nothing to offer any more.
#[tokio::test(flavor = "current_thread")]
async fn an_offer_that_was_taken_back_goes_away() {
    let mut unfinished = complete("v2.5.0");
    unfinished["assets"][1]["state"] = "starter".into();
    for (now, want) in [
        (vec![server_only("v2.5.0"), complete("v2.4.0")], "2.4.0"),
        (vec![unfinished, complete("v2.4.0")], "2.4.0"),
        (vec![complete("v2.4.0")], "2.4.0"),
        // Nothing is left, or only the running version and older ones.
        (vec![server_only("v2.5.0")], ""),
        (vec![], ""),
        (vec![complete("v2.3.0"), complete("v2.2.0")], ""),
    ] {
        let dir = app_dir();
        let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
        checker.run(&Stub::new("v2.5.0"), go_now(), &noop).await;
        release::dismiss_release_notice(dir.path(), "2.1.0").unwrap();
        assert_eq!(notice(dir.path(), "2.3.0").unwrap().version, "2.5.0");
        let reply = list(&now);
        let size = reply.len();
        let (base, task) = serve_once("200 OK", reply, size).await;
        let fetcher = release::GithubFetcher::new(base).unwrap();
        let told = AtomicUsize::new(0);
        let announce = || {
            told.fetch_add(1, Ordering::SeqCst);
        };
        let later = go_now() + ChronoDuration::hours(25);
        assert!(checker.run(&fetcher, later, &announce).await);
        task.await.unwrap();
        let shown = notice(dir.path(), "2.3.0").map_or(String::new(), |n| n.version);
        assert_eq!(shown, want, "{now:?}");
        assert_eq!(told.load(Ordering::SeqCst), 1, "the window was not told");
        let (cfg, _) = load_config(dir.path()).unwrap();
        assert_eq!(release::read_state(&cfg).unwrap().dismissed, "v2.1.0");
    }
}

/// After a rename GitHub answers the old name with a 301 to the repository's ID.
#[tokio::test(flavor = "current_thread")]
async fn fetch_follows_a_renamed_repository() {
    let page = PAGE.replace("CashPilot", "CashPilot-Club");
    let mut renamed = complete("v2.4.0");
    renamed["html_url"] = page.clone().into();
    renamed["url"] = "https://api.github.com/repos/GeiserX/CashPilot-Club/releases/1".into();
    let reply = list(&[renamed]);
    let size = reply.len();
    let (new, second) = serve_once("200 OK", reply, size).await;
    let moved: &'static str = format!(
        "301 Moved Permanently\r\nLocation: {new}/repositories/1191597368/releases?per_page=30"
    )
    .leak();
    let (old, first) = serve_once(moved, String::new(), 0).await;
    let client = release::http_client().unwrap();
    let r = release::fetch(&client, &old, ARCHIVE).await.unwrap();
    assert_eq!(r.unwrap().url, page);
    first.await.unwrap();
    assert!(
        second
            .await
            .unwrap()
            .starts_with("GET /repositories/1191597368/releases?per_page=30 ")
    );
}

struct Stub {
    hits: AtomicUsize,
    asked: Mutex<Option<String>>,
    answer: Mutex<Result<Option<Release>, String>>,
}

impl Stub {
    fn new(tag: &str) -> Self {
        Self {
            hits: AtomicUsize::new(0),
            asked: Mutex::new(None),
            answer: Mutex::new(Ok(Some(release_of(tag)))),
        }
    }
    fn set(&self, answer: Result<Option<Release>, String>) {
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
        archive: ARCHIVE.into(),
    }
}

impl ReleaseFetcher for Stub {
    fn fetch<'a>(&'a self, archive: &'a str) -> Fetched<'a> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        *self.asked.lock().unwrap() = Some(archive.to_owned());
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
    let (cfg, _) = load_config(dir).unwrap();
    release::release_notice(&cfg, version, Some(ARCHIVE))
}

fn noop() {}

#[tokio::test(flavor = "current_thread")]
async fn two_checks_in_one_day_ask_github_once() {
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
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
    let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
    let stub = Stub::new("v2.4.0");
    stub.set(Err("releasecheck: GitHub answered 403".into()));
    let mut now = go_now();
    assert!(checker.run(&stub, now, &noop).await);
    now += ChronoDuration::hours(1);
    stub.set(Ok(Some(release_of("v2.4.0"))));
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
    let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
    let stub = Stub::new("v2.4.0");
    assert!(!checker.run(&stub, go_now(), &noop).await);
    assert_eq!(stub.hits(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn notice_shows_only_when_newer_and_not_dismissed() {
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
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

    stub.set(Ok(Some(release_of("v2.5.0"))));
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

/// The stored release follows the same rule as a fresh answer.
#[tokio::test(flavor = "current_thread")]
async fn a_stored_release_shows_only_in_a_build_that_uses_its_archive() {
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
    let mut release = release_of("v4.0.1");
    release.archive = release::own_archive().unwrap_or("none").to_owned();
    let stub = Stub::new("v4.0.1");
    stub.set(Ok(Some(release)));
    checker.run(&stub, go_now(), &noop).await;
    let (mut cfg, _) = load_config(dir.path()).unwrap();
    // This build: a note where a release has a download for it.
    assert_eq!(
        release::release_notice_at(dir.path(), "4.0.0").is_some(),
        release::own_archive().is_some()
    );
    let shown = |cfg: &DesktopConfig, archive| {
        release::release_notice(cfg, "4.0.0", archive).map(|n| n.version)
    };
    let stored = |cfg: &mut DesktopConfig, extra: serde_json::Value| {
        let mut state = serde_json::json!({"latest": "v4.0.1", "url": PAGE});
        state
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        cfg.extra.insert("updateCheck".into(), state);
    };
    stored(&mut cfg, serde_json::json!({"archive": ARCHIVE}));
    assert_eq!(shown(&cfg, Some(ARCHIVE)), Some("4.0.1".into()));
    let other = Some("CashPilot-Desktop-darwin-arm64.zip");
    assert_eq!(shown(&cfg, other), None, "from another computer");
    assert_eq!(shown(&cfg, None), None, "an unknown system");
    // Stored by a check that did not look at the files.
    stored(&mut cfg, serde_json::json!({}));
    assert_eq!(shown(&cfg, Some(ARCHIVE)), None, "an older check");
    assert_eq!(shown(&cfg, None), None);
}

/// A tag that an older check stored becomes a note when its files are complete.
#[tokio::test(flavor = "current_thread")]
async fn a_known_tag_is_announced_when_its_files_are_seen_complete() {
    let dir = app_dir();
    let (mut cfg, _) = load_config(dir.path()).unwrap();
    let release = release_of("v2.4.0");
    cfg.extra.insert(
        "updateCheck".into(),
        serde_json::json!({"latest": release.tag, "url": release.url}),
    );
    save_config(dir.path(), &cfg).unwrap();
    assert_eq!(notice(dir.path(), "2.3.0"), None);
    let announced = AtomicUsize::new(0);
    let announce = || {
        announced.fetch_add(1, Ordering::SeqCst);
    };
    ReleaseChecker::new(dir.path(), Some(ARCHIVE))
        .run(&Stub::new("v2.4.0"), go_now(), &announce)
        .await;
    assert_eq!(announced.load(Ordering::SeqCst), 1);
    assert!(notice(dir.path(), "2.3.0").is_some());
}

#[tokio::test(flavor = "current_thread")]
async fn turning_the_check_off_hides_the_notice_and_on_brings_it_back() {
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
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
    let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
    struct Racing<'a> {
        dir: &'a std::path::Path,
    }
    impl ReleaseFetcher for Racing<'_> {
        fn fetch<'a>(&'a self, _: &'a str) -> Fetched<'a> {
            let (mut cfg, _) = load_config(self.dir).unwrap();
            cfg.extra.insert(
                "updateCheck".into(),
                serde_json::json!({"lastCheck":"2026-12-09T12:00:01Z"}),
            );
            save_config(self.dir, &cfg).unwrap();
            Box::pin(async { Ok(Some(release_of("v2.4.0"))) })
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
        fn fetch<'a>(&'a self, _: &'a str) -> Fetched<'a> {
            // The user quits while the request waits on GitHub.
            if let Some(quit) = self.0.lock().unwrap().take() {
                let _ = quit.send(());
            }
            Box::pin(std::future::pending())
        }
    }
    let dir = app_dir();
    let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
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
    let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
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
    let checker = ReleaseChecker::new(dir.path(), Some(ARCHIVE));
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
