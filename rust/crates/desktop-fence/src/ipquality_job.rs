//! Port of Go `app_ipquality.go` (R43), the hourly IP-checks job: a first look 30
//! seconds after the start, then one an hour and one on each kick; each run does
//! nothing while IP checks are off, runs one at a time across the window and the
//! helper (a lock file), and turning IP checks off cancels the run in progress. The
//! list engine itself (Go `internal/ipquality`) is the [`IpqEngine`] seam.

use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_runtime::lock_wait::HeldLock;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Go app_ipquality.go:24-27.
pub const IPQ_CHECK_EVERY: Duration = Duration::from_secs(3600);
pub const IPQ_FIRST_CHECK: Duration = Duration::from_secs(30);
/// Go `ipquality.ModeOff`.
pub const MODE_OFF: &str = "off";
/// Go `ipquality.ErrBusy`.
pub const ERR_BUSY: &str = "a list refresh is already running";
/// Go `activity.ErrDownloadBusy` (activity/ipgeo.go:57).
pub const ERR_DOWNLOAD_BUSY: &str = "a download is already running";

/// Go `ipquality.Engine`, the calls the job makes.
pub trait IpqEngine: Send + Sync {
    /// Go `Due`: the lists to download now.
    fn due(&self) -> Vec<String>;
    /// Go `Refresh`: per-list errors, and an error for the whole run.
    fn refresh<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        due: &'a [String],
    ) -> BoxFuture<'a, (BTreeMap<String, String>, Option<String>)>;
}

/// Go `activity` network table, the calls the job makes.
pub trait NetworkTable: Send + Sync {
    fn needs_refresh(&self) -> bool;
    fn refresh<'a>(&'a self, cancel: &'a CancellationToken) -> BoxFuture<'a, Result<(), String>>;
}

/// One run at a time in this process (Go `ipqRun`).
static IPQ_RUN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Go `filelock.Acquire(ctx, path, 0)`: one try, never a wait.
pub fn try_file_lock(path: &Path) -> Option<HeldLock> {
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .ok()?;
    f.try_lock().ok()?;
    Some(HeldLock::of(f))
}

/// One loop of the job.
struct Running {
    /// Asks the loop to end; only `stop` cancels it.
    cancel: CancellationToken,
    /// Cancelled when the loop is gone, however it ended.
    ended: CancellationToken,
    /// The `stop` calls that wait for it. No other loop takes its place before each of
    /// them has returned.
    stops: usize,
}

/// One `stop` that waits, counted out when it returns or is dropped.
struct Stopping<'a>(&'a Mutex<Option<Running>>);

impl Drop for Stopping<'_> {
    fn drop(&mut self) {
        if let Ok(mut running) = self.0.lock()
            && let Some(r) = running.as_mut()
        {
            r.stops = r.stops.saturating_sub(1);
        }
    }
}

/// The job's state (Go `ipqState`).
pub struct IpQuality {
    pub data_dir: PathBuf,
    pub engine: Option<Arc<dyn IpqEngine>>,
    pub geo: Option<Arc<dyn NetworkTable>>,
    mode: Arc<dyn Fn() -> String + Send + Sync>,
    cancel_run: Mutex<Option<CancellationToken>>,
    kick: Mutex<Option<tokio::sync::mpsc::Sender<()>>>,
    running: Mutex<Option<Running>>,
    pub log: Mutex<Vec<String>>,
}

impl IpQuality {
    pub fn new(data_dir: PathBuf, mode: impl Fn() -> String + Send + Sync + 'static) -> Self {
        Self {
            data_dir,
            engine: None,
            geo: None,
            mode: Arc::new(mode),
            cancel_run: Mutex::new(None),
            kick: Mutex::new(None),
            running: Mutex::new(None),
            log: Mutex::new(Vec::new()),
        }
    }

    fn mode(&self) -> String {
        crate::ipquality::mode(&(self.mode)()).into()
    }

    fn logf(&self, line: String) {
        self.log.lock().unwrap().push(line);
    }

    /// Go `startIPQuality` (app_ipquality.go:84-113), with the waits as parameters. There
    /// is never more than one loop: one already running goes on as it is, and while a
    /// `stop` waits for one to end nothing starts. Answers whether the job runs now;
    /// after `false`, start again once `stop` has returned. It never waits, so a check
    /// may call it.
    pub fn start(self: &Arc<Self>, first: Duration, every: Duration) -> bool {
        let mut running = self.running.lock().unwrap();
        if let Some(r) = running.as_ref()
            && (r.stops > 0 || !r.ended.is_cancelled())
        {
            return !r.cancel.is_cancelled();
        }
        let cancel = CancellationToken::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(1);
        *self.kick.lock().unwrap() = Some(tx);
        let me = Arc::clone(self);
        let loop_cancel = cancel.clone();
        let ended = CancellationToken::new();
        let on_end = ended.clone().drop_guard();
        tokio::spawn(async move {
            let _on_end = on_end;
            let mut wait = first;
            // A kick channel whose sender is gone only stops kicking: it must not read
            // as a kick on every turn of the loop.
            let mut kicks = true;
            loop {
                tokio::select! {
                    _ = loop_cancel.cancelled() => return,
                    _ = tokio::time::sleep(wait) => {}
                    kick = rx.recv(), if kicks => {
                        if kick.is_none() {
                            kicks = false;
                            continue;
                        }
                    }
                }
                me.check(&loop_cancel).await;
                wait = every;
            }
        });
        *running = Some(Running {
            cancel,
            ended,
            stops: 0,
        });
        true
    }

    /// Go `stopIPQuality`: returns when no loop runs, for every caller. A check must not
    /// call it: it would wait for itself, as in Go.
    pub async fn stop(&self) {
        let (ended, _stopping) = {
            let mut running = self.running.lock().unwrap();
            let Some(r) = running.as_mut() else {
                return;
            };
            r.cancel.cancel();
            r.stops += 1;
            (r.ended.clone(), Stopping(&self.running))
        };
        ended.cancelled().await;
    }

    /// Go `ipqKick`: a check at once; one already asked for is enough.
    pub fn kick(&self) {
        if let Some(tx) = self.kick.lock().unwrap().as_ref() {
            let _ = tx.try_send(());
        }
    }

    /// Go `ipqCancelRun`: IP checks were turned off.
    pub fn cancel_run(&self) {
        if let Some(c) = self.cancel_run.lock().unwrap().as_ref() {
            c.cancel();
        }
    }

    /// Go `ipqCheck` (app_ipquality.go:128-175).
    pub async fn check(&self, parent: &CancellationToken) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        if self.mode() == MODE_OFF {
            return;
        }
        let Ok(_run) = IPQ_RUN.try_lock() else {
            return;
        };
        let cancel = parent.child_token();
        *self.cancel_run.lock().unwrap() = Some(cancel.clone());
        let _clear = ClearOnDrop(&self.cancel_run);
        // Read again now that a save to off can cancel this run.
        if self.mode() == MODE_OFF {
            return;
        }
        let Some(_lock) = try_file_lock(&self.data_dir.join("ipquality.lock")) else {
            return;
        };
        let due = engine.due();
        if !due.is_empty() {
            let (errs, err) = engine.refresh(&cancel, &due).await;
            if let Some(err) = err
                && err != ERR_BUSY
            {
                self.logf(format!("IP checks: {err}"));
            }
            for (id, err) in errs {
                self.logf(format!("IP checks: list {id} not refreshed: {err}"));
            }
        }
        if cancel.is_cancelled() || self.mode() == MODE_OFF {
            return;
        }
        if let Some(geo) = &self.geo
            && geo.needs_refresh()
            && let Err(err) = geo.refresh(&cancel).await
            && err != ERR_DOWNLOAD_BUSY
        {
            self.logf(format!("IP checks: network table not refreshed: {err}"));
        }
    }
}

struct ClearOnDrop<'a>(&'a Mutex<Option<CancellationToken>>);

impl Drop for ClearOnDrop<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Engine {
        refreshes: AtomicUsize,
        due: Vec<String>,
    }

    impl IpqEngine for Engine {
        fn due(&self) -> Vec<String> {
            self.due.clone()
        }
        fn refresh<'a>(
            &'a self,
            _c: &'a CancellationToken,
            _due: &'a [String],
        ) -> BoxFuture<'a, (BTreeMap<String, String>, Option<String>)> {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                (
                    [("spamhaus".to_owned(), "HTTP 503".to_owned())].into(),
                    None,
                )
            })
        }
    }

    /// Only one refresh runs in a process ([`IPQ_RUN`]), so these tests take turns.
    static REFRESHES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// A refresh that goes on until the test lets it end.
    struct Held {
        entered: AtomicUsize,
        gate: tokio::sync::Semaphore,
    }

    impl IpqEngine for Held {
        fn due(&self) -> Vec<String> {
            vec!["spamhaus".into()]
        }
        fn refresh<'a>(
            &'a self,
            _c: &'a CancellationToken,
            _due: &'a [String],
        ) -> BoxFuture<'a, (BTreeMap<String, String>, Option<String>)> {
            self.entered.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                let _ = self.gate.acquire().await;
                (BTreeMap::new(), None)
            })
        }
    }

    async fn turns() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    /// A job whose first check is in its refresh.
    async fn in_a_refresh(dir: &Path) -> (Arc<IpQuality>, Arc<Held>) {
        let engine = Arc::new(Held {
            entered: AtomicUsize::new(0),
            gate: tokio::sync::Semaphore::new(0),
        });
        let mut job = IpQuality::new(dir.to_path_buf(), || "on".to_owned());
        job.engine = Some(engine.clone());
        let job = Arc::new(job);
        job.start(IPQ_FIRST_CHECK, IPQ_CHECK_EVERY);
        turns().await;
        job.kick();
        turns().await;
        assert_eq!(engine.entered.load(Ordering::SeqCst), 1);
        (job, engine)
    }

    fn stopping(job: &Arc<IpQuality>) -> tokio::task::JoinHandle<()> {
        let job = job.clone();
        tokio::spawn(async move { job.stop().await })
    }

    #[tokio::test]
    async fn a_start_while_stopping_leaves_no_loop_behind() {
        let _turn = REFRESHES.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (job, engine) = in_a_refresh(dir.path()).await;
        let stop = stopping(&job);
        turns().await;
        assert!(!stop.is_finished(), "stop waits for the check");
        let started = job.start(IPQ_FIRST_CHECK, IPQ_CHECK_EVERY);
        engine.gate.add_permits(100);
        stop.await.unwrap();
        turns().await;
        job.kick();
        turns().await;
        assert_eq!(
            engine.entered.load(Ordering::SeqCst),
            1,
            "nothing runs after stop"
        );
        assert!(!started, "and the caller was told");
        assert!(job.start(IPQ_FIRST_CHECK, IPQ_CHECK_EVERY));
        turns().await;
        job.kick();
        turns().await;
        assert_eq!(engine.entered.load(Ordering::SeqCst), 2);
        job.stop().await;
    }

    // The loop is gone and the `stop` that waited for it has not run again yet.
    #[tokio::test]
    async fn no_loop_starts_before_a_waiting_stop_has_returned() {
        let _turn = REFRESHES.lock().await;
        for dropped in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (job, engine) = in_a_refresh(dir.path()).await;
            let mut stop = Box::pin(job.stop());
            assert!(
                tokio::time::timeout(Duration::from_millis(5), &mut stop)
                    .await
                    .is_err()
            );
            let ended = job.running.lock().unwrap().as_ref().unwrap().ended.clone();
            engine.gate.add_permits(100);
            ended.cancelled().await;
            assert!(
                !job.start(IPQ_FIRST_CHECK, IPQ_CHECK_EVERY),
                "a stop still waits"
            );
            if dropped {
                drop(stop);
            } else {
                stop.await;
            }
            job.kick();
            turns().await;
            assert_eq!(engine.entered.load(Ordering::SeqCst), 1, "no loop runs");
            assert!(job.start(IPQ_FIRST_CHECK, IPQ_CHECK_EVERY));
            turns().await;
            job.kick();
            turns().await;
            assert_eq!(engine.entered.load(Ordering::SeqCst), 2);
            job.stop().await;
        }
    }

    #[tokio::test]
    async fn every_stop_waits_for_the_loop() {
        let _turn = REFRESHES.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (job, engine) = in_a_refresh(dir.path()).await;
        // One that gives up waiting does not lose the loop for the next ones.
        assert!(
            tokio::time::timeout(Duration::from_millis(5), job.stop())
                .await
                .is_err()
        );
        let (one, two) = (stopping(&job), stopping(&job));
        turns().await;
        assert!(!one.is_finished() && !two.is_finished());
        engine.gate.add_permits(100);
        one.await.unwrap();
        two.await.unwrap();
        job.stop().await;
    }

    // Go app_ipquality_test.go: the first look after 30 s, then hourly, a kick at
    // once, nothing while off, and stop waits for the loop.
    #[tokio::test(start_paused = true)]
    async fn the_job_runs_at_gos_times() {
        let _turn = REFRESHES.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let mode = Arc::new(Mutex::new("on".to_owned()));
        let m = mode.clone();
        let engine = Arc::new(Engine {
            refreshes: AtomicUsize::new(0),
            due: vec!["spamhaus".into()],
        });
        let mut job = IpQuality::new(dir.path().to_path_buf(), move || m.lock().unwrap().clone());
        job.engine = Some(engine.clone());
        let job = Arc::new(job);
        job.start(IPQ_FIRST_CHECK, IPQ_CHECK_EVERY);
        let settle = || async {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        };
        // Let the loop arm its first wait before the clock moves.
        settle().await;
        tokio::time::advance(Duration::from_secs(29)).await;
        settle().await;
        assert_eq!(engine.refreshes.load(Ordering::SeqCst), 0);
        tokio::time::advance(Duration::from_secs(1)).await;
        settle().await;
        assert_eq!(engine.refreshes.load(Ordering::SeqCst), 1);
        assert_eq!(
            *job.log.lock().unwrap(),
            ["IP checks: list spamhaus not refreshed: HTTP 503"]
        );
        job.kick();
        settle().await;
        assert_eq!(engine.refreshes.load(Ordering::SeqCst), 2);
        *mode.lock().unwrap() = MODE_OFF.into();
        tokio::time::advance(IPQ_CHECK_EVERY).await;
        settle().await;
        assert_eq!(
            engine.refreshes.load(Ordering::SeqCst),
            2,
            "nothing is downloaded while off"
        );
        *mode.lock().unwrap() = "on".into();
        tokio::time::advance(IPQ_CHECK_EVERY).await;
        settle().await;
        assert_eq!(engine.refreshes.load(Ordering::SeqCst), 3);
        job.stop().await;
        job.kick();
        settle().await;
        assert_eq!(
            engine.refreshes.load(Ordering::SeqCst),
            3,
            "a stopped job runs nothing"
        );
    }

    // Go keeps the kick channel with the running job (app_ipquality.go:85-117): a
    // sender that is gone is no kick, so the loop waits for its timer instead of
    // running a check on every turn. Each check reads the mode once while off.
    #[tokio::test(start_paused = true)]
    async fn a_closed_kick_channel_is_not_a_kick() {
        let dir = tempfile::tempdir().unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let r = reads.clone();
        let mut job = IpQuality::new(dir.path().to_path_buf(), move || {
            r.fetch_add(1, Ordering::SeqCst);
            MODE_OFF.to_owned()
        });
        job.engine = Some(Arc::new(Engine {
            refreshes: AtomicUsize::new(0),
            due: Vec::new(),
        }));
        let job = Arc::new(job);
        job.start(IPQ_FIRST_CHECK, IPQ_CHECK_EVERY);
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        *job.kick.lock().unwrap() = None;
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            reads.load(Ordering::SeqCst),
            0,
            "a dropped sender runs no check"
        );
        tokio::time::advance(IPQ_FIRST_CHECK).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        job.stop().await;
    }

    // A second start must not leave a loop that `stop` cannot reach. Each check reads
    // the mode once while off.
    #[tokio::test(start_paused = true)]
    async fn a_second_start_leaves_one_loop_that_stop_ends() {
        let dir = tempfile::tempdir().unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let r = reads.clone();
        let mut job = IpQuality::new(dir.path().to_path_buf(), move || {
            r.fetch_add(1, Ordering::SeqCst);
            MODE_OFF.to_owned()
        });
        job.engine = Some(Arc::new(Engine {
            refreshes: AtomicUsize::new(0),
            due: Vec::new(),
        }));
        let job = Arc::new(job);
        let settle = || async {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        };
        job.start(IPQ_FIRST_CHECK, IPQ_CHECK_EVERY);
        job.start(IPQ_FIRST_CHECK, IPQ_CHECK_EVERY);
        settle().await;
        job.kick();
        settle().await;
        assert_eq!(reads.load(Ordering::SeqCst), 1, "a kick still reaches it");
        job.stop().await;
        tokio::time::advance(IPQ_CHECK_EVERY * 2).await;
        settle().await;
        assert_eq!(reads.load(Ordering::SeqCst), 1, "nothing runs after stop");
        // A stopped job starts again.
        job.start(IPQ_FIRST_CHECK, IPQ_CHECK_EVERY);
        settle().await;
        tokio::time::advance(IPQ_FIRST_CHECK).await;
        settle().await;
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        job.stop().await;
    }

    #[test]
    fn one_process_holds_the_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ipquality.lock");
        let held = try_file_lock(&p).unwrap();
        assert!(try_file_lock(&p).is_none());
        drop(held);
        assert!(try_file_lock(&p).is_some());
    }
}
