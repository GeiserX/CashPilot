//! A container that Docker keeps starting again (Go `internal/health/crash_loop_test.go`,
//! `last_exit_secrets_test.go`).

use cashpilot_desktop_app::{BoxFuture, i18n};
use cashpilot_desktop_health::{
    Deployed, ExitCause, HealthSignal, Report, RunFacts, RunWindowReader, ServiceLookup, State,
    WindowCache, classify_exit, collect,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio_util::sync::CancellationToken;

/// A client that got a wrong password: it panics, and Go prints its trace.
const REFUSED: &str = "2026-12-15T18:50:41Z connecting to the provider
panic: Invalid user or password. [recovered, repanicked]

goroutine 1 [running]:
main.main()
\t/build/connect/errors.go:41 +0x1d
github.com/urnetwork/connect.(*Client).Error(...)
\t/build/connect/client.go:212
exit status 2
";

#[derive(Default)]
struct Runs {
    text: String,
    windows: Mutex<Vec<(String, SystemTime, SystemTime)>>,
}

impl RunWindowReader for Runs {
    fn run_window_logs<'a>(
        &'a self,
        _: &'a str,
        id: &'a str,
        since: SystemTime,
        until: SystemTime,
        _: usize,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        let mut asked = self.windows.lock().unwrap();
        asked.push((id.to_owned(), since, until));
        Box::pin(async { Ok(self.text.clone()) })
    }
}

struct NoSignals;

impl ServiceLookup for NoSignals {
    fn signals(&self, _: &str) -> Option<Vec<HealthSignal>> {
        None
    }
}

fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_789_660)
}

fn ago(secs: u64) -> Option<SystemTime> {
    Some(now() - Duration::from_secs(secs))
}

fn ahead(secs: u64) -> Option<SystemTime> {
    Some(now() + Duration::from_secs(secs))
}

fn run(id: &str, status: &str, restarts: i64, started: Option<SystemTime>) -> Option<RunFacts> {
    Some(RunFacts {
        slug: "urnetwork".to_owned(),
        container_id: id.to_owned(),
        status: status.to_owned(),
        restart_count: restarts,
        started_at: started,
        finished_at: None,
        read_at: Some(now()),
    })
}

fn ended(restarts: i64) -> Option<RunFacts> {
    let run = run("c1", "restarting", restarts, ago(5)).unwrap();
    let finished_at = ago(4);
    Some(RunFacts { finished_at, ..run })
}

/// The verdict on a row that says `state` about the container `id`.
async fn verdict(text: &str, state: &str, id: &str, run: Option<RunFacts>) -> (Report, Arc<Runs>) {
    let text = text.to_owned();
    let runs = Arc::new(Runs {
        text,
        ..Runs::default()
    });
    let cache = WindowCache::with_clock_and_lan(Arc::new(now), Arc::new(|_| String::new()));
    let row = Deployed {
        slug: "urnetwork".to_owned(),
        container_state: state.to_owned(),
        runtime: "docker".to_owned(),
        container_id: id.to_owned(),
        run,
    };
    let windows: Arc<dyn RunWindowReader> = runs.clone();
    let mut got = collect(
        &cache,
        None,
        None,
        Some(windows),
        None,
        None,
        Some(&NoSignals),
        &[row],
        "en",
        CancellationToken::new(),
    )
    .await;
    (got.remove("urnetwork").unwrap(), runs)
}

fn text(key: &str) -> String {
    i18n::t("en", key, &[])
}

/// A container that is "running" for a second per restart is failing, with the kind of its last
/// error. While it runs, that error is not called the cause of an exit.
#[tokio::test]
async fn a_loop_is_failing_and_says_what_kind_of_error_it_was() {
    let cases = [
        (REFUSED, "login"),
        (
            "panic: 429 Too Many Requests: Too many recent sign-in attempts",
            "rateLimited",
        ),
        (
            "level=error msg=\"dial tcp: lookup api.example.net: no such host\"\n",
            "network",
        ),
        ("FATAL: could not open /data/state.db\n", "other"),
    ];
    for (log, cause) in cases {
        let (got, runs) = verdict(log, "running", "c1", run("c1", "running", 9, ago(2))).await;
        assert_eq!((got.state, got.looping), (State::Failing, true), "{cause}");
        assert!(got.reasons.contains(&text("go.health.restarting")));
        let printed = text(&format!("go.health.running.{cause}"));
        assert!(got.reasons.contains(&printed), "{:?}", got.reasons);
        let window = ("c1".to_owned(), ago(2).unwrap(), now());
        assert_eq!(*runs.windows.lock().unwrap(), [window]);

        let (got, runs) = verdict(log, "running", "c1", ended(3)).await;
        let stopped = text(&format!("go.health.exit.{cause}"));
        assert!(got.reasons.contains(&stopped), "{:?}", got.reasons);
        assert!(!got.reasons.contains(&printed));
        let window = ("c1".to_owned(), ago(5).unwrap(), ago(4).unwrap());
        assert_eq!(*runs.windows.lock().unwrap(), [window]);
    }
}

#[tokio::test]
async fn what_is_not_a_loop_now_is_not_called_one_and_costs_no_read() {
    let not = [
        ("recovered", run("c1", "running", 10, ago(600))),
        ("never restarted", run("c1", "running", 0, ago(2))),
        ("restarted once", run("c1", "running", 1, ago(2))),
        ("restarting once", run("c1", "restarting", 1, ago(2))),
        ("another container", run("old", "running", 9, ago(2))),
        ("far in the future", run("c1", "running", 9, ahead(3600))),
        ("no start", run("c1", "running", 9, None)),
        ("exited", run("c1", "exited", 9, ago(2))),
        ("not asked", None),
    ];
    for (name, facts) in not {
        let (got, runs) = verdict(REFUSED, "running", "c1", facts).await;
        assert_eq!(
            (got.state, got.looping),
            (State::NotChecked, false),
            "{name}"
        );
        assert!(runs.windows.lock().unwrap().is_empty(), "{name}");
    }
    let full = "0123456789abcdef0123456789abcdef";
    let loops = [
        ("young", "c1", run("c1", "running", 2, ago(40))),
        ("restarting", "c1", run("c1", "restarting", 2, ago(3))),
        ("a clock ahead", "c1", run("c1", "running", 2, ahead(3))),
        ("a short ID", &full[..12], run(full, "running", 3, ago(1))),
    ];
    for (name, id, facts) in loops {
        let (got, _) = verdict("", "running", id, facts).await;
        assert_eq!((got.state, got.looping), (State::Failing, true), "{name}");
    }
}

/// Without an answer of Docker the row's "restarting" counts, but there is no run to read. An
/// answer that says something else beats the row.
#[tokio::test]
async fn the_word_of_the_row_counts_only_without_an_answer() {
    let (got, runs) = verdict(REFUSED, "restarting", "c1", None).await;
    assert_eq!((got.state, got.looping), (State::Failing, false));
    assert!(runs.windows.lock().unwrap().is_empty());
    let (got, _) = verdict("", "restarting", "c1", run("c1", "running", 9, ago(600))).await;
    assert_eq!(got.state, State::NotChecked);
    let (got, _) = verdict("", "running", "c1", run("c1", "exited", 0, None)).await;
    assert_eq!(got.reasons, [text("go.health.notRunning")]);
}

/// The log is another program's. A token, a password or a recovery phrase can stand on the very
/// line it ends with, so no word of it gets into the report.
#[tokio::test]
async fn no_word_of_the_log_gets_into_the_report() {
    let words = ["zq", "vk", "xw", "qj"].map(|w| w.repeat(3)).join(" ");
    let lines = [
        format!("panic: login failed: Bearer {words}"),
        format!("fatal: invalid password {words}"),
        format!("error: wallet phrase rejected: {words}"),
    ];
    for line in lines {
        for facts in [run("c1", "running", 9, ago(2)), ended(9)] {
            let (got, _) = verdict(&line, "running", "c1", facts).await;
            let shown = serde_json::to_string(&got).unwrap();
            assert_eq!(got.reasons.len(), 3, "{shown}");
            let leaked = words.split(' ').any(|word| shown.contains(word));
            assert!(!leaked, "{shown}");
        }
    }
}

#[test]
fn the_last_error_line_decides_and_a_trace_does_not() {
    let cases = [
        (REFUSED, Some(ExitCause::Login)),
        (
            "starting\nFATAL: could not open /data/key\nbye\n",
            Some(ExitCause::Other),
        ),
        (
            "Error: unauthorized\nError: 429 too many requests\r\n",
            Some(ExitCause::RateLimited),
        ),
        (
            "error: dial tcp 10.0.0.1:443: connect: connection refused\n",
            Some(ExitCause::Network),
        ),
        ("all good\nshutting down\n", None),
        ("", None),
        ("\tat /src/errors.go:12 invalid password\n", None),
    ];
    for (log, want) in cases {
        assert_eq!(classify_exit(log), want, "{log}");
    }
}

/// Only a loop is in the answer to the window, as in Go (`omitempty`).
#[tokio::test]
async fn the_window_reads_looping_only_for_a_loop() {
    let (got, _) = verdict("", "running", "c1", run("c1", "running", 9, ago(2))).await;
    assert_eq!(serde_json::to_value(&got).unwrap()["looping"], true);
    let (got, _) = verdict("", "running", "c1", None).await;
    let shown = serde_json::to_value(&got).unwrap();
    assert!(shown.get("looping").is_none(), "{shown}");
}
