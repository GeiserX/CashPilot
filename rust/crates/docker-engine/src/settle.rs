//! Image-update check period: watch a replacement for `settle_seconds` and say why it
//! failed, the marks that let recovery undo an update the app never finished judging,
//! and the removal of the old build after a pass.
//!
//! Ports Go `internal/runtime/imageupdate.go:32-56, 186-401` (`settle`, `settleProblem`,
//! `failureSignal`, `signalScan`, `removeOldImage`) and `internal/runtime/settling.go`
//! (`settlingMarks`).

use crate::api::{ApiInspectResponse, DeployContext, encode_seg, inspect_raw, map_transport_err};
use crate::session::EngineSession;
use crate::transport::DEFAULT_REQUEST_TIMEOUT;
use cashpilot_desktop_app::{ContainerError, remove_note, write_note};
use http::{Method, StatusCode};
use regex::bytes::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Internal label hint carrying the catalog's log failure signals for the check period.
/// Stripped before the container is created, like every `cashpilot.internal.*` hint.
pub const LABEL_HEALTH_SIGNALS_HINT: &str = "cashpilot.internal.health_signals";

/// Prefix of the error an update deploy returns when its new container failed the check
/// period and the old one was put back (Go `ImageUpdateUndone`, `imageupdate.go:170-175`).
/// `ContainerError` has no variant for it, so the caller matches this prefix.
pub const IMAGE_UPDATE_UNDONE_PREFIX: &str = "image update undone: ";

/// Report whether `err` is an update whose new build failed its check and was undone. Go
/// reads it by type (`errors.As(err, &undone)`, app_image_updates.go:291-293): only the
/// `Failed` the engine builds for it, with the prefix at its start, is one.
pub fn is_image_update_undone(err: &ContainerError) -> bool {
    matches!(err, ContainerError::Failed(msg) if msg.starts_with(IMAGE_UPDATE_UNDONE_PREFIX))
}

/// One catalog failure signal judged in the check period (Go `catalog.HealthSignal`,
/// filtered to those `failureSignal` keeps: not idle, no window, a pattern).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettleSignal {
    pub means: String,
    pub pattern: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unless: String,
}

/// Timing of a check period (Go `settlePoll`, `settleGrace`, `settleLookTimeout`).
#[derive(Debug, Clone, Copy)]
pub struct SettleTiming {
    pub poll: Duration,
    pub grace: Duration,
    pub look_timeout: Duration,
}

impl Default for SettleTiming {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(5),
            grace: Duration::from_secs(30),
            look_timeout: Duration::from_secs(30),
        }
    }
}

/// Longest log line the check keeps (Go `settleLineBytes`, 1 MiB).
const SETTLE_LINE_BYTES: usize = 1 << 20;

/// What the mark of a container name says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unfinished {
    /// There is no mark.
    No,
    /// A deploy did not see its replacement through. `ran`: the container that it set aside
    /// ran before. `made`: the ID of the replacement, once Docker had said it. Only that one
    /// may be removed as the replacement.
    Deploy { ran: bool, made: Option<String> },
    /// An undo that the LAN fence crate's recovery recorded, with the IDs of the containers
    /// it is about, or a mark that cannot be read. Not for this crate to act on.
    Other,
}

/// The content of a mark whose set-aside container did not run before. An empty mark is of
/// one that did. The LAN fence crate's recovery reads it too.
const DID_NOT_RUN: &str = "stopped";

/// The content of a mark from when the replacement exists. The LAN fence crate's recovery
/// reads it too.
#[derive(Serialize, Deserialize)]
struct Made {
    ran: bool,
    made: String,
}

/// Marks of replacements still in their check period (Go `settlingMarks`). With a
/// folder they survive a restart; without one they live in memory only.
#[derive(Debug, Default)]
pub struct SettlingMarks {
    inner: Mutex<SettlingState>,
}

#[derive(Debug, Default)]
struct SettlingState {
    dir: Option<PathBuf>,
    mem: BTreeMap<String, String>,
}

impl SettlingMarks {
    /// Keep the marks in `dir` (Go `SetSettlingDir`; Go wires `<data>/image_update_settling`).
    pub fn set_dir(&self, dir: PathBuf) {
        if let Ok(mut st) = self.inner.lock() {
            st.dir = Some(dir);
        }
    }

    /// Record that a deploy replaces `name`, and whether the container it sets aside `ran`.
    pub fn mark_deploy(&self, name: &str, ran: bool) -> Result<(), String> {
        self.write(name, if ran { "" } else { DID_NOT_RUN })
    }

    /// Add to `name`'s mark that the deploy made the container `id` as the replacement.
    pub fn mark_made(&self, name: &str, ran: bool, id: &str) -> Result<(), String> {
        let made = Made {
            ran,
            made: id.to_owned(),
        };
        let content = serde_json::to_string(&made).map_err(|e| e.to_string())?;
        self.write(name, &content)
    }

    /// Set `name`'s mark, without a content.
    pub fn mark(&self, name: &str) -> Result<(), String> {
        self.write(name, "")
    }

    fn write(&self, name: &str, content: &str) -> Result<(), String> {
        let mut st = self
            .inner
            .lock()
            .map_err(|_| "settling marks poisoned".to_owned())?;
        match st.dir.clone() {
            None => {
                st.mem.insert(name.to_owned(), content.to_owned());
                Ok(())
            }
            Some(dir) => write_note(&dir, name, content)
                .map_err(|e| format!("write settling mark for {name} in {}: {e}", dir.display())),
        }
    }

    /// Take `name`'s mark away. No mark is not an error.
    pub fn clear(&self, name: &str) -> Result<(), String> {
        let mut st = self
            .inner
            .lock()
            .map_err(|_| "settling marks poisoned".to_owned())?;
        match st.dir.clone() {
            None => {
                st.mem.remove(name);
                Ok(())
            }
            Some(dir) => {
                remove_note(&dir, name).map_err(|e| format!("remove settling mark for {name}: {e}"))
            }
        }
    }

    /// Every name that has a mark.
    pub fn all(&self) -> Result<BTreeSet<String>, String> {
        let st = self
            .inner
            .lock()
            .map_err(|_| "settling marks poisoned".to_owned())?;
        let Some(dir) = &st.dir else {
            return Ok(st.mem.keys().cloned().collect());
        };
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
            Err(e) => return Err(format!("read {}: {e}", dir.display())),
        };
        entries
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            // One that was never finished is no mark.
            .filter(|name| !matches!(name, Ok(name) if name.contains('+')))
            .collect::<Result<_, _>>()
            .map_err(|e| format!("read {}: {e}", dir.display()))
    }

    /// Whether `name` has a mark. One that cannot be read counts as there.
    pub fn pending(&self, name: &str) -> bool {
        self.unfinished(name) != Unfinished::No
    }

    /// What `name`'s mark says.
    pub fn unfinished(&self, name: &str) -> Unfinished {
        let Ok(st) = self.inner.lock() else {
            return Unfinished::Other;
        };
        let content = match &st.dir {
            None => st.mem.get(name).cloned(),
            Some(dir) => match std::fs::read_to_string(dir.join(name)) {
                Ok(content) => Some(content),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return Unfinished::Other,
            },
        };
        match content.as_deref() {
            None => Unfinished::No,
            Some("") => Unfinished::Deploy {
                ran: true,
                made: None,
            },
            Some(DID_NOT_RUN) => Unfinished::Deploy {
                ran: false,
                made: None,
            },
            Some(text) => match serde_json::from_str::<Made>(text) {
                Ok(Made { ran, made }) if !made.is_empty() => Unfinished::Deploy {
                    ran,
                    made: Some(made),
                },
                _ => Unfinished::Other,
            },
        }
    }
}

/// What a pass over the direct containers did, by container ID.
#[derive(Debug, Default)]
pub struct HoldMarks {
    /// The containers that got the restart policy `no`. Docker cannot tell that `no` from
    /// one the user set, and only the first one is given back.
    pub(crate) policy: SettlingMarks,
    /// Stopped ones that the fence's guard could not be told about. Not in the same files:
    /// each of the two comes and goes alone, and a file for both would have to be written
    /// again to take one away.
    pub(crate) untold: SettlingMarks,
    /// Those that could not be written either. In memory only, so that the guard is told as
    /// soon as it can be, and the user sees them until then.
    unsaved: SettlingMarks,
}

impl HoldMarks {
    /// Whether there is certainly no mark.
    pub(crate) fn is_empty(&self) -> bool {
        matches!(self.all(), Ok(all) if all.is_empty())
    }

    /// Note that the container `id` is stopped and the guard does not know.
    pub(crate) fn note_untold(&self, id: &str) {
        if self.untold.mark(id).is_err() {
            let _ = self.unsaved.mark(id);
        }
    }

    /// A note that cannot be read counts as one.
    pub(crate) fn is_untold(&self, id: &str) -> bool {
        self.unsaved.pending(id) || self.untold.pending(id)
    }

    /// The guard knows by now, or the container was started since.
    pub(crate) fn told(&self, id: &str) -> Result<(), String> {
        self.unsaved.clear(id)?;
        self.untold.clear(id)
    }

    /// The containers that are stopped without the guard knowing.
    pub(crate) fn open_stops(&self) -> Result<BTreeSet<String>, String> {
        let mut open = self.untold.all()?;
        open.extend(self.unsaved.all()?);
        Ok(open)
    }

    pub(crate) fn all(&self) -> Result<BTreeSet<String>, ContainerError> {
        let mut all = self.policy.all().map_err(ContainerError::Failed)?;
        all.extend(self.open_stops().map_err(ContainerError::Failed)?);
        Ok(all)
    }

    /// Drop the marks of the container `id`, which is gone.
    pub(crate) fn forget(&self, id: &str) -> Result<(), String> {
        self.policy.clear(id)?;
        self.told(id)
    }
}

/// Watch container `id` for `seconds`, polled as `ctx.timing` says. `Ok` when it passed;
/// `Failed` says why it failed, `Cancelled` when `ctx.cancel` came first (Go `settle`,
/// `imageupdate.go:188-220`). `since_unix` is when it was started, less a second; the log
/// is read from then on.
///
/// A cancel is taken between looks, never during one, so the undo runs on a connection
/// with no request left in flight. Go cuts the look instead (imageupdate.go:196, :214-216);
/// either way a cancel that comes before the final look passed undoes the update.
pub async fn settle(
    session: &EngineSession,
    id: &str,
    name: &str,
    signals: &[SettleSignal],
    seconds: u32,
    since_unix: i64,
    ctx: DeployContext<'_>,
) -> Result<(), ContainerError> {
    let (timing, cancel) = (ctx.timing, ctx.cancel);
    let deadline = Instant::now() + Duration::from_secs(u64::from(seconds));
    loop {
        let started = Instant::now();
        // The log is judged once, on a look after the period: an unless line written late
        // in the period still cancels a failure line before it.
        let is_final = started >= deadline;
        let look = tokio::time::timeout(
            timing.look_timeout,
            settle_problem(session, id, signals, since_unix, is_final),
        )
        .await;
        // A look cut off by its timer, or one whose request failed, may have closed the
        // pinned connection. The next request, the next look's or the rollback's, then goes
        // on over a new checked one (`EngineSession::request`), as Go's pooled client does
        // (imageupdate.go:197-199, runtime.go:323).
        let (problem, seen) = look.unwrap_or_default();
        if !problem.is_empty() {
            // Go go.runtime.update.failed.
            return Err(ContainerError::Failed(format!(
                "The new {name} {problem} within its {seconds} s check, so it was undone"
            )));
        }
        if cancel.is_cancelled() {
            return Err(ContainerError::Cancelled);
        }
        if is_final && seen {
            return Ok(());
        }
        let now = Instant::now();
        if now >= deadline + timing.grace {
            // Go go.runtime.update.unreadable.
            return Err(ContainerError::Failed(format!(
                "Docker did not describe the new {name} at the end of its {seconds} s check, so it was undone"
            )));
        }
        let wait = if now < deadline {
            timing.poll.min(deadline - now)
        } else {
            timing.poll
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ContainerError::Cancelled),
            () = tokio::time::sleep(wait) => {}
        }
    }
}

/// What is wrong with the new container now, or `""`; `seen` is false when Docker did not
/// describe it or did not return its log (Go `settleProblem`, `imageupdate.go:226-260`).
async fn settle_problem(
    session: &EngineSession,
    id: &str,
    signals: &[SettleSignal],
    since_unix: i64,
    logs: bool,
) -> (String, bool) {
    let got: ApiInspectResponse = match inspect_raw(session, id).await {
        Ok(got) => got,
        Err(ContainerError::NotFound(_)) => return ("is gone".to_owned(), true),
        Err(_) => return (String::new(), false),
    };
    let st = &got.state;
    if st.running.is_none() {
        // Docker did not say it, which is no reason to undo the update.
        return (String::new(), false);
    }
    if st.running == Some(false) || st.restarting {
        return (format!("stopped ({})", st.status), true);
    }
    if got.restart_count > 0 {
        return (
            format!(
                "crashed and was restarted by Docker ({}x)",
                got.restart_count
            ),
            true,
        );
    }
    if st.health.as_ref().is_some_and(|h| h.status == "unhealthy") {
        return (
            "is reported unhealthy by its image's own health check".to_owned(),
            true,
        );
    }
    if !logs {
        return (String::new(), true);
    }
    match failure_signal(session, id, signals, since_unix).await {
        None => (String::new(), false),
        Some(means) if !means.is_empty() => (format!("logged a known failure ({means})"), true),
        Some(_) => (String::new(), true),
    }
}

/// Meaning of the first catalog failure signal in the log since `since_unix`, `""` for
/// none, `None` when the log could not be read (Go `failureSignal`, `imageupdate.go:268-299`).
async fn failure_signal(
    session: &EngineSession,
    id: &str,
    signals: &[SettleSignal],
    since_unix: i64,
) -> Option<String> {
    let mut scan = SignalScan::new(signals);
    if scan.signals.is_empty() {
        return Some(String::new());
    }
    let path = format!(
        "/containers/{}/logs?stdout=1&stderr=1&since={since_unix}",
        encode_seg(id)
    );
    // The log is judged piece by piece as it arrives, never held whole: only the line
    // being read is kept, up to SETTLE_LINE_BYTES (Go reads `ContainerLogs` through
    // `demuxLog` into `signalScan`, imageupdate.go:285-298).
    let mut demux = LogDemux::default();
    let status = session
        .request_each_chunk(Method::GET, &path, DEFAULT_REQUEST_TIMEOUT, &mut |chunk| {
            demux.feed(chunk, &mut scan);
        })
        .await
        .ok()?;
    if !status.is_success() || !demux.finish(&mut scan) || scan.overlong {
        return None;
    }
    scan.flush();
    Some(scan.found())
}

struct ScannedSignal {
    means: String,
    pattern: Regex,
    unless: Option<Regex>,
    hit: bool,
    unless_hit: bool,
}

/// Judges a log line by line (Go `signalScan`, `imageupdate.go:308-352`).
struct SignalScan {
    signals: Vec<ScannedSignal>,
    line: Vec<u8>,
    overlong: bool,
}

impl SignalScan {
    fn new(signals: &[SettleSignal]) -> Self {
        let mut out = Vec::new();
        for s in signals {
            if s.pattern.is_empty() {
                continue;
            }
            let Ok(pattern) = Regex::new(&format!("(?i){}", s.pattern)) else {
                continue;
            };
            let unless = if s.unless.is_empty() {
                None
            } else {
                Regex::new(&format!("(?i){}", s.unless)).ok()
            };
            out.push(ScannedSignal {
                means: s.means.clone(),
                pattern,
                unless,
                hit: false,
                unless_hit: false,
            });
        }
        Self {
            signals: out,
            line: Vec::new(),
            overlong: false,
        }
    }

    fn write(&mut self, data: &[u8]) {
        for &b in data {
            if b == b'\n' {
                self.flush();
                continue;
            }
            if self.line.len() >= SETTLE_LINE_BYTES {
                self.overlong = true;
                continue;
            }
            self.line.push(b);
        }
    }

    fn flush(&mut self) {
        if self.line.is_empty() {
            return;
        }
        for sig in &mut self.signals {
            sig.hit = sig.hit || sig.pattern.is_match(&self.line);
            sig.unless_hit =
                sig.unless_hit || sig.unless.as_ref().is_some_and(|u| u.is_match(&self.line));
        }
        self.line.clear();
    }

    fn found(&self) -> String {
        self.signals
            .iter()
            .find(|s| s.hit && !s.unless_hit)
            .map(|s| s.means.clone())
            .unwrap_or_default()
    }
}

/// Copies a container log into a `SignalScan` without Docker's 8-byte frame headers, as
/// the log arrives; a log that is not framed is copied as it is (Go `demuxLog`,
/// `imageupdate.go:356-378`).
#[derive(Default)]
struct LogDemux {
    /// Bytes of a frame header read so far.
    header: Vec<u8>,
    /// Bytes still to come in the current frame.
    left: usize,
    /// The log is not framed: everything goes through.
    raw: bool,
}

impl LogDemux {
    fn feed(&mut self, mut data: &[u8], scan: &mut SignalScan) {
        while !data.is_empty() {
            if self.raw {
                scan.write(data);
                return;
            }
            if self.left > 0 {
                let take = self.left.min(data.len());
                scan.write(&data[..take]);
                self.left -= take;
                data = &data[take..];
                continue;
            }
            let take = (8 - self.header.len()).min(data.len());
            self.header.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.header.len() < 8 {
                return;
            }
            let h = std::mem::take(&mut self.header);
            if h[0] > 2 || h[1..4] != [0, 0, 0] {
                // Go peeks 8 bytes, finds no frame and copies the rest as it is.
                self.raw = true;
                scan.write(&h);
                continue;
            }
            self.left = u32::from_be_bytes([h[4], h[5], h[6], h[7]]) as usize;
        }
    }

    /// End of the log. False when it ends inside a frame: Go's `io.CopyN` then fails and
    /// the log reads as not returned.
    fn finish(&mut self, scan: &mut SignalScan) -> bool {
        if self.left > 0 {
            return false;
        }
        // Fewer than 8 bytes at the end: Go copies them as they are.
        let rest = std::mem::take(&mut self.header);
        scan.write(&rest);
        true
    }
}

/// Delete the image the replaced container ran, never by force. Returns why it stays, `""`
/// when it went or was already gone (Go `removeOldImage`, `imageupdate.go:382-394`).
pub async fn remove_old_image(session: &EngineSession, image_id: &str) -> String {
    let path = format!("/images/{}", encode_seg(image_id));
    let resp = match session
        .request(Method::DELETE, &path, None, None, Duration::from_secs(120))
        .await
    {
        Ok(resp) => resp,
        Err(err) => return map_transport_err(err).to_string(),
    };
    match resp.status {
        s if s.is_success() || s == StatusCode::NOT_FOUND => String::new(),
        StatusCode::CONFLICT => "another container still uses it".to_owned(), // go.runtime.update.imageInUse
        s => format!("Docker refused to delete it ({s})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R5-m2: only the engine's own `Failed` with the prefix at its start is an undone
    /// update (Go `errors.As`, app_image_updates.go:291-293); another variant, or the
    /// prefix inside a message, is not.
    #[test]
    fn undone_update_is_read_by_variant_and_leading_prefix() {
        assert!(is_image_update_undone(&ContainerError::Failed(format!(
            "{IMAGE_UPDATE_UNDONE_PREFIX}it stopped"
        ))));
        assert!(!is_image_update_undone(&ContainerError::Conflict(format!(
            "{IMAGE_UPDATE_UNDONE_PREFIX}it stopped"
        ))));
        assert!(!is_image_update_undone(&ContainerError::Failed(format!(
            "pull failed: {IMAGE_UPDATE_UNDONE_PREFIX}it stopped"
        ))));
    }

    fn sig(means: &str, pattern: &str, unless: &str) -> SettleSignal {
        SettleSignal {
            means: means.to_owned(),
            pattern: pattern.to_owned(),
            unless: unless.to_owned(),
        }
    }

    fn demux_all(raw: &[u8], scan: &mut SignalScan) -> bool {
        let mut demux = LogDemux::default();
        demux.feed(raw, scan);
        demux.finish(scan)
    }

    #[test]
    fn signal_scan_matches_go_unless_and_case_rules() {
        // Go failureSignal compiles "(?i)"+pattern and an unless anywhere in the period
        // cancels the signal (imageupdate.go:268-299, 336-352).
        let signals = vec![sig("login failed", "invalid credentials", "retrying ok")];
        let mut scan = SignalScan::new(&signals);
        assert!(demux_all(
            b"boot\nINVALID Credentials for user\n",
            &mut scan
        ));
        scan.flush();
        assert_eq!(scan.found(), "login failed");

        let mut scan = SignalScan::new(&signals);
        let mut framed = Vec::new();
        for line in [&b"invalid credentials\n"[..], &b"Retrying OK\n"[..]] {
            framed.extend_from_slice(&[1, 0, 0, 0]);
            framed.extend_from_slice(&(line.len() as u32).to_be_bytes());
            framed.extend_from_slice(line);
        }
        assert!(demux_all(&framed, &mut scan));
        scan.flush();
        assert_eq!(scan.found(), "", "a later unless line cancels the signal");
    }

    /// D3. The log is judged as it arrives, so a frame split across reads is judged the
    /// same as a whole one, and a log that ends inside a frame reads as not returned, as
    /// Go's `io.CopyN` fails in `demuxLog` (imageupdate.go:356-378, 292-294).
    #[test]
    fn log_demux_judges_split_frames_and_refuses_a_cut_frame() {
        let signals = vec![sig("login failed", "invalid credentials", "")];
        let mut framed = Vec::new();
        for line in [&b"boot\n"[..], &b"invalid credentials\n"[..]] {
            framed.extend_from_slice(&[2, 0, 0, 0]);
            framed.extend_from_slice(&(line.len() as u32).to_be_bytes());
            framed.extend_from_slice(line);
        }
        let mut scan = SignalScan::new(&signals);
        let mut demux = LogDemux::default();
        for b in &framed {
            demux.feed(std::slice::from_ref(b), &mut scan);
        }
        assert!(demux.finish(&mut scan));
        scan.flush();
        assert_eq!(scan.found(), "login failed");

        let mut scan = SignalScan::new(&signals);
        assert!(!demux_all(&framed[..framed.len() - 3], &mut scan));

        // Not framed, and shorter than one header: copied as it is.
        let mut scan = SignalScan::new(&signals);
        assert!(demux_all(b"invalid credentials", &mut scan));
        scan.flush();
        assert_eq!(scan.found(), "login failed");
        let mut scan = SignalScan::new(&signals);
        assert!(demux_all(b"oops", &mut scan));
    }

    #[test]
    fn settling_marks_persist_in_their_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let marks = SettlingMarks::default();
        marks.set_dir(tmp.path().join("image_update_settling"));
        assert!(!marks.pending("cashpilot-honeygain"));
        marks.mark("cashpilot-honeygain").unwrap();
        // A second set of marks on the same folder (an app restart) still sees it.
        let after_restart = SettlingMarks::default();
        after_restart.set_dir(tmp.path().join("image_update_settling"));
        assert!(after_restart.pending("cashpilot-honeygain"));
        after_restart.clear("cashpilot-honeygain").unwrap();
        assert!(!marks.pending("cashpilot-honeygain"));
        after_restart.clear("cashpilot-honeygain").unwrap();
    }
}
