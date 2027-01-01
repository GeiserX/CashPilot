//! Whether an update replaced the program that this process runs.
//!
//! The helper runs for weeks, and an update of the files does not end it. launchd and systemd start
//! it again when it ends, so it only has to end once the new program is ready to run.

use cashpilot_desktop_runtime::takeover::CheckReport;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

/// The pause between two looks at the files.
const PAUSE: Duration = Duration::from_secs(20);
/// How many looks in a row have to see the same new files. A copy that still runs changes them.
const SAME: u32 = 3;
/// After this many inconclusive signature checks, give the same files a longer pause.
const SIGNATURE_TRIES: u32 = 3;
/// How many looks to skip after a new program that did not answer.
const AFTER_A_FAILURE: u32 = 30;
/// How long each question to the new program may take.
const ANSWER: Duration = Duration::from_secs(20);

/// Every file with its size, time and number. A file that is replaced by one of the same size and
/// time still has another number, where the system has numbers.
type Files = Vec<(PathBuf, u64, Option<SystemTime>, u64)>;

/// What the new program says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Works,
    /// No signature verdict yet. Keep running this version and check again soon.
    Retry,
    /// Why this version goes on.
    No(String),
}

/// Ask the new program. It ends early, with any answer, once the flag is true.
type Ask = dyn Fn(&AtomicBool) -> Answer + Send + Sync;

/// A question that is open. It takes up to twice [`ANSWER`], and nobody waits for it.
struct Asked {
    answer: mpsc::Receiver<Answer>,
    end: Arc<AtomicBool>,
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.end.store(true, Ordering::Relaxed);
    }
}

pub struct OwnProgram {
    /// The program file, or the whole bundle on macOS.
    root: PathBuf,
    at_start: Option<Files>,
    seen: Option<Files>,
    times: u32,
    signature_misses: u32,
    skip: u32,
    next: Instant,
    pause: Duration,
    ask: Arc<Ask>,
    asked: Option<Asked>,
    /// The files that are `seen` said that they work.
    works: bool,
    /// What was refused, and why. It is said once.
    refused: Option<(Files, String)>,
}

impl OwnProgram {
    /// `exe` is the path that the service manager starts, and `app_dir` the folder it works on.
    pub fn new(exe: &Path, app_dir: &Path) -> Self {
        let (program, folder) = (exe.to_owned(), app_dir.to_owned());
        let bundle = bundle_of(exe);
        let ask = {
            let bundle = bundle.clone();
            move |end: &AtomicBool| match &bundle {
                Some(bundle) => after_signature(verify_bundle(bundle, end), || {
                    ask_program(&program, &folder, end)
                }),
                None => ask_program(&program, &folder, end),
            }
        };
        let root = bundle.unwrap_or_else(|| exe.to_owned());
        Self::with(root, PAUSE, ask)
    }

    /// The same with a pause and a question of its own.
    pub fn with(
        root: PathBuf,
        pause: Duration,
        ask: impl Fn(&AtomicBool) -> Answer + Send + Sync + 'static,
    ) -> Self {
        Self {
            at_start: files(&root),
            root,
            seen: None,
            times: 0,
            signature_misses: 0,
            skip: 0,
            next: Instant::now() + pause,
            pause,
            ask: Arc::new(ask),
            asked: None,
            works: false,
            refused: None,
        }
    }

    /// Whether another program is in its place, whole and able to start. A program that is
    /// missing or still copied is no new one. Cheap to ask often: it looks after each pause only,
    /// and does not wait for the answer of the new program.
    pub fn is_replaced(&mut self) -> bool {
        if let Some(asked) = &self.asked {
            let answer = match asked.answer.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return false,
                Ok(answer) => answer,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Answer::No("the question failed".to_owned())
                }
            };
            self.asked = None;
            match answer {
                Answer::Works => self.works = true,
                Answer::Retry => {
                    self.signature_misses += 1;
                    if self.signature_misses == SIGNATURE_TRIES {
                        self.refuse("its signature check did not finish".to_owned());
                    }
                    self.next = Instant::now() + self.pause;
                    return false;
                }
                Answer::No(why) => self.refuse(why),
            }
        }
        if self.works {
            // A step can have been in the way since, and the next update can be here.
            if files(&self.root) == self.seen {
                return true;
            }
            (self.works, self.seen) = (false, None);
        }
        if Instant::now() < self.next {
            return false;
        }
        self.next = Instant::now() + self.pause;
        // Not known what this process runs: nothing can be compared with it.
        let Some(at_start) = &self.at_start else {
            return false;
        };
        let now = files(&self.root).filter(|now| now != at_start);
        if self.skip > 0 {
            // A later update need not wait for a previous signature check.
            if self.signature_misses < SIGNATURE_TRIES
                || self.refused.as_ref().map(|(files, _)| files) == now.as_ref()
            {
                self.skip -= 1;
                return false;
            }
            self.skip = 0;
        }
        if now.is_some() && now == self.seen {
            self.times += 1;
        } else {
            self.times = 1;
            self.signature_misses = 0;
        }
        self.seen = now;
        if self.seen.is_some() && self.times >= SAME {
            self.ask();
        }
        false
    }

    /// End an open question. A later look asks again.
    pub fn stop_asking(&mut self) {
        self.asked = None;
    }

    fn ask(&mut self) {
        let (tell, answer) = mpsc::channel();
        let end = Arc::new(AtomicBool::new(false));
        let (ask, ends) = (Arc::clone(&self.ask), Arc::clone(&end));
        let asks = std::thread::Builder::new()
            .name("new program".to_owned())
            .spawn(move || drop(tell.send(ask(&ends))));
        // Without a thread the answer is that the question failed.
        drop(asks);
        self.asked = Some(Asked { answer, end });
    }

    /// The reason can go away, so it is asked again later. It is said once for the same files.
    fn refuse(&mut self, why: String) {
        let refused = self.seen.take().map(|files| (files, why));
        if let Some((_, why)) = &refused
            && self.refused != refused
        {
            eprintln!(
                "background helper: {} is new, but {why}. This version goes on",
                self.root.display()
            );
            self.refused = refused;
        }
        self.skip = AFTER_A_FAILURE;
    }
}

/// `X.app` for `X.app/Contents/MacOS/program`.
fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let contents = exe.parent().filter(|dir| dir.ends_with("Contents/MacOS"))?;
    let bundle = contents.parent()?.parent()?;
    let is_app = bundle.extension().is_some_and(|ext| ext == "app");
    is_app.then(|| bundle.to_owned())
}

/// The seal of a bundle names every file in it, so a half copied one does not pass.
fn verify_bundle(bundle: &Path, end: &AtomicBool) -> Option<bool> {
    let mut codesign = Command::new("/usr/bin/codesign");
    codesign
        .args(["--verify", "--deep", "--strict"])
        .arg(bundle);
    let (code, _) = run(&mut codesign, end)?;
    code.map(|status| status == 0)
}

fn after_signature(verified: Option<bool>, ask: impl FnOnce() -> Answer) -> Answer {
    match verified {
        Some(true) => ask(),
        Some(false) => Answer::No("its signature is not whole".to_owned()),
        None => Answer::Retry,
    }
}

/// The new program starts, reads this folder and has nothing against it.
fn ask_program(program: &Path, app_dir: &Path, end: &AtomicBool) -> Answer {
    let mut check = Command::new(program);
    check.args(["--check", "--json", "--data-dir"]).arg(app_dir);
    read_answer(run(&mut check, end))
}

/// The report has to be there: a program that does not know the question ends with 2 as well,
/// which is the code of a report with warnings only. A warning is no reason to stay.
fn read_answer(ended: Option<(Option<i32>, String)>) -> Answer {
    let report = ended.and_then(|(code, said)| {
        let report: CheckReport = serde_json::from_str(&said).ok()?;
        (code == Some(report.exit_code.into())).then_some(report)
    });
    match report {
        Some(report) if matches!(report.exit_code, 0 | 2) => Answer::Works,
        Some(report) => {
            let refusals = report.findings.iter().filter(|f| f.level == "refuse");
            let why: Vec<&str> = refusals.map(|f| f.message.as_str()).collect();
            Answer::No(format!("it refuses this folder: {}", why.join(" ")))
        }
        None => Answer::No("it does not start".to_owned()),
    }
}

/// The exit code and what it printed. `None`: it did not start, or did not end in time.
fn run(command: &mut Command, end: &AtomicBool) -> Option<(Option<i32>, String)> {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(command, CREATE_NO_WINDOW);
    }
    let quiet = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = quiet.spawn().ok()?;
    let mut out = child.stdout.take()?;
    // Read meanwhile, because a full pipe would hold the program.
    let said = std::thread::spawn(move || {
        let mut said = String::new();
        out.read_to_string(&mut said).map(|_| said)
    });
    let began = Instant::now();
    while began.elapsed() < ANSWER && !end.load(Ordering::Relaxed) {
        match child.try_wait() {
            Ok(Some(status)) => return Some((status.code(), said.join().ok()?.ok()?)),
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// `None` when something cannot be read, as in the middle of an update.
fn files(root: &Path) -> Option<Files> {
    let mut all = Files::new();
    let mut open = vec![root.to_owned()];
    while let Some(path) = open.pop() {
        // The program itself may be a link that an update points somewhere else.
        let meta = if path == root {
            std::fs::metadata(&path)
        } else {
            std::fs::symlink_metadata(&path)
        };
        let meta = meta.ok()?;
        if meta.is_dir() {
            for entry in std::fs::read_dir(&path).ok()? {
                open.push(entry.ok()?.path());
            }
        } else {
            all.push((path, meta.len(), meta.modified().ok(), number(&meta)));
        }
    }
    all.sort();
    Some(all)
}

#[cfg(unix)]
fn number(meta: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(meta)
}

#[cfg(not(unix))]
fn number(_: &std::fs::Metadata) -> u64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    struct World {
        dir: tempfile::TempDir,
        asked: Arc<AtomicU32>,
        works: Arc<AtomicBool>,
        program: OwnProgram,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/program"), "one").unwrap();
        let (asked, works) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(true)));
        let answer = {
            let (asked, works) = (asked.clone(), works.clone());
            move |_: &AtomicBool| {
                asked.fetch_add(1, Ordering::SeqCst);
                if works.load(Ordering::SeqCst) {
                    Answer::Works
                } else {
                    Answer::No("it is broken".to_owned())
                }
            }
        };
        let root = dir.path().to_owned();
        World {
            program: OwnProgram::with(root, Duration::ZERO, answer),
            dir,
            asked,
            works,
        }
    }

    impl World {
        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.dir.path().join(name), text).unwrap();
        }
        /// The answers of this many looks.
        fn looks(&mut self, n: u32) -> Vec<bool> {
            let mut look = || {
                let mut replaced = self.program.is_replaced();
                while self.program.asked.is_some() {
                    std::thread::sleep(Duration::from_millis(1));
                    replaced = self.program.is_replaced();
                }
                replaced
            };
            (0..n).map(|_| look()).collect()
        }
    }

    #[test]
    fn a_new_program_counts_when_it_stays_the_same_and_starts() {
        let mut w = world();
        assert_eq!(w.looks(5), [false; 5]);
        // Any file of the bundle, not only the program. Each look of a copy that goes on differs.
        for part in ["n", "ne", "new"] {
            w.write("resource", part);
            assert_eq!(w.looks(2), [false; 2], "{part}");
        }
        assert_eq!(
            w.asked.load(Ordering::SeqCst),
            0,
            "it was started half copied"
        );
        assert_eq!(w.looks(1), [true]);
        assert_eq!(w.asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_missing_program_and_the_same_one_are_not_new() {
        let mut w = world();
        let program = w.dir.path().join("sub");
        let away = tempfile::tempdir().unwrap();
        let root = w.dir.path().to_owned();
        w.program.root = root.join("sub");
        w.program.at_start = files(&root.join("sub"));
        std::fs::rename(&program, away.path().join("sub")).unwrap();
        assert_eq!(w.looks(5), [false; 5]);
        std::fs::rename(away.path().join("sub"), &program).unwrap();
        assert_eq!(w.looks(5), [false; 5]);
        assert_eq!(w.asked.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_new_program_that_does_not_start_is_left_alone_for_a_while() {
        let mut w = world();
        w.works.store(false, Ordering::SeqCst);
        w.write("sub/program", "broken");
        assert_eq!(w.looks(2 + AFTER_A_FAILURE), vec![false; 2 + 30]);
        assert_eq!(w.asked.load(Ordering::SeqCst), 1);
        let (_, why) = w.program.refused.clone().unwrap();
        assert_eq!(why, "it is broken");
        w.works.store(true, Ordering::SeqCst);
        assert_eq!(w.looks(3), [false, false, true]);
    }

    #[test]
    fn a_signature_timeout_retries_on_the_next_look_without_starting_the_program() {
        let mut w = world();
        let attempts = w.asked.clone();
        w.program.ask = Arc::new(move |_| {
            let pass = attempts.fetch_add(1, Ordering::SeqCst);
            after_signature((pass > 0).then_some(true), || {
                assert_ne!(pass, 0, "an unchecked program ran");
                Answer::Works
            })
        });
        w.write("sub/program", "new program");
        assert_eq!(w.looks(SAME), vec![false; SAME as usize]);
        assert!(w.program.refused.is_none());
        assert_eq!(w.asked.load(Ordering::SeqCst), 1);
        assert_eq!(w.looks(1), [true]);
        assert_eq!(w.asked.load(Ordering::SeqCst), 2);
        assert!(matches!(
            after_signature(Some(false), || panic!("a rejected program ran")),
            Answer::No(_)
        ));
    }

    #[test]
    fn three_signature_timeouts_back_off_only_for_the_same_files() {
        let mut w = world();
        let attempts = w.asked.clone();
        w.program.ask = Arc::new(move |_| {
            attempts.fetch_add(1, Ordering::SeqCst);
            after_signature(None, || panic!("an unchecked program ran"))
        });
        w.write("sub/program", "second");
        w.looks(SAME + 1);
        assert_eq!(w.asked.load(Ordering::SeqCst), 2);
        w.write("sub/program", "a different update");
        w.looks(SAME + 1);
        assert_eq!(w.asked.load(Ordering::SeqCst), 4);
        assert!(w.program.refused.is_none());
        w.looks(1);
        assert_eq!(w.asked.load(Ordering::SeqCst), 5);
        let (_, why) = w.program.refused.as_ref().unwrap();
        assert_eq!(why, "its signature check did not finish");
        w.looks(AFTER_A_FAILURE);
        assert_eq!(w.asked.load(Ordering::SeqCst), 5);
        w.looks(SAME + 2);
        assert_eq!(w.asked.load(Ordering::SeqCst), 8);
        w.write("resource", "another update during the pause");
        w.looks(SAME);
        assert_eq!(w.asked.load(Ordering::SeqCst), 9);
    }

    /// The new program works, but a step was in the way until the next update came.
    #[test]
    fn a_program_that_changes_after_its_answer_is_asked_again() {
        let mut w = world();
        // Another length than before: two writes can get the same time, and Windows has no number.
        w.write("sub/program", "second");
        assert_eq!(w.looks(4), [false, false, true, true]);
        w.write("sub/program", "three, still copied");
        assert_eq!(w.looks(3), [false, false, true]);
        assert_eq!(w.asked.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn only_a_report_without_a_refusal_lets_the_new_program_in() {
        let report = |exit_code: u8, findings: serde_json::Value| {
            let report = serde_json::json!({
                "exitCode": exit_code, "appDir": "/a", "backupNeeded": false,
                "plannedSteps": [], "findings": findings,
            });
            report.to_string()
        };
        let finding = |level: &str| serde_json::json!([{ "level": level, "code": "c", "message": "No room." }]);
        let ready = report(0, serde_json::json!([]));
        let answer = |code: i32, said: &str| read_answer(Some((Some(code), said.to_owned())));
        assert_eq!(answer(0, &ready), Answer::Works);
        assert_eq!(answer(2, &report(2, finding("warn"))), Answer::Works);
        let refused = "it refuses this folder: No room.".to_owned();
        assert_eq!(
            answer(1, &report(1, finding("refuse"))),
            Answer::No(refused)
        );
        // An option that it does not know, a crash after the report, and no answer in time.
        let broken = Answer::No("it does not start".to_owned());
        assert_eq!(answer(2, ""), broken);
        assert_eq!(answer(101, &ready), broken);
        assert_eq!(read_answer(None), broken);
    }

    /// A question that is not needed any more does not go on for its whole time.
    #[cfg(unix)]
    #[test]
    fn a_question_ends_when_it_is_told_to() {
        let began = Instant::now();
        let mut long = Command::new("/bin/sleep");
        assert_eq!(run(long.arg("15"), &AtomicBool::new(true)), None);
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_bundle_is_looked_at_as_a_whole() {
        let exe = Path::new("/Applications/a.app/Contents/MacOS/A b");
        assert_eq!(bundle_of(exe), Some("/Applications/a.app".into()));
        for alone in ["/usr/bin/a", "/x/Contents/MacOS/a", "/a.app/a"] {
            assert_eq!(bundle_of(Path::new(alone)), None, "{alone}");
        }
    }
}
