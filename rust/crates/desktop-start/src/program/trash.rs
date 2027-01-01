//! Retire this LaunchAgent only after seeing this running executable in the user's Trash.
//! A missing path alone is also normal during an update or a move.

use super::{PAUSE, bundle_of};
use cashpilot_desktop_runtime::{
    helper::{
        DEFAULT_LABEL, HelperManager, OsHelperManager, RegistrationBinding, RegistrationLock,
        RunningHelper,
    },
    process_probe::{LiveProcessProbe, look_at_pid},
    takeover::{HelperRegistrar, OsHelperRegistrar},
};
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const GRACE: Duration = Duration::from_secs(5 * 60);

pub(crate) struct Watch {
    exe: PathBuf,
    file: File,
    bundle: PathBuf,
    parent_id: (u64, u64),
    trash: PathBuf,
    since: Option<Instant>,
    last: Instant,
}

fn location() -> Option<PathBuf> {
    match look_at_pid(std::process::id() as i32) {
        LiveProcessProbe::Alive(process) => Some(process.exe_path.into()),
        _ => None,
    }
}

impl Watch {
    pub(crate) fn new(exe: &Path) -> Option<Self> {
        if location()?.as_path() != exe {
            return None;
        }
        Self::at(exe, PathBuf::from(std::env::var_os("HOME")?).join(".Trash"))
    }

    fn at(exe: &Path, trash: PathBuf) -> Option<Self> {
        let bundle = bundle_of(exe)?;
        let parent = fs::metadata(bundle.parent()?).ok()?;
        Some(Self {
            exe: exe.to_owned(),
            file: File::open(exe).ok()?,
            bundle,
            parent_id: (parent.dev(), parent.ino()),
            trash,
            since: None,
            last: Instant::now(),
        })
    }

    fn absent(&self) -> bool {
        if !fs::symlink_metadata(&self.bundle)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return false;
        }
        let Some(parent) = self.bundle.parent() else {
            return false;
        };
        fs::metadata(parent).is_ok_and(|m| (m.dev(), m.ino()) == self.parent_id)
            && fs::read_dir(parent).is_ok()
    }

    fn in_trash(&self, current: Option<&Path>) -> bool {
        match current {
            Some(path) => {
                path.file_name() == self.exe.file_name()
                    && bundle_of(path)
                        .is_some_and(|bundle| bundle.parent() == Some(self.trash.as_path()))
            }
            // An emptied Trash counts only after a positive sighting and a confirmed unlink.
            None => self.since.is_some() && self.file.metadata().is_ok_and(|m| m.nlink() == 0),
        }
    }

    fn due(&mut self, now: Instant, current: impl FnOnce() -> Option<PathBuf>) -> bool {
        if now.duration_since(self.last) > PAUSE * 2 {
            self.since = None;
        }
        self.last = now;
        if !self.absent() || !self.in_trash(current().as_deref()) {
            self.since = None;
            return false;
        }
        now.duration_since(*self.since.get_or_insert(now)) >= GRACE
    }

    fn ours(&self, app_dir: &Path) -> bool {
        let manager = OsHelperManager::new(app_dir);
        matches!(manager.running_helper(Duration::from_secs(3)), Ok(Some(RunningHelper::Process(pid))) if pid == std::process::id())
            && matches!(
                manager.registration_binding(app_dir),
                Ok(Some(RegistrationBinding::ThisFolder))
            )
            && matches!(OsHelperRegistrar::new(app_dir).registered_exe(), Ok(Some(name)) if Path::new(&name) == self.exe)
    }

    pub(crate) fn ready(&mut self, app_dir: &Path) -> Option<RegistrationLock> {
        if !self.due(Instant::now(), location) {
            return None;
        }
        let lock = OsHelperManager::new(app_dir)
            .try_lock_registration()
            .ok()??;
        (self.ours(app_dir) && self.absent() && self.in_trash(location().as_deref()))
            .then_some(lock)
    }

    /// Keep the account lock through bootout. launchd may end this process during that call.
    pub(crate) fn retire(&self, app_dir: &Path, _lock: RegistrationLock) {
        if !self.ours(app_dir) || !self.absent() || !self.in_trash(location().as_deref()) {
            return;
        }
        let Some(home) = self.trash.parent() else {
            return;
        };
        let plist = home
            .join("Library/LaunchAgents")
            .join(format!("{DEFAULT_LABEL}.plist"));
        if let Err(error) = fs::remove_file(plist) {
            eprintln!("background helper: could not remove its login item: {error}");
            return;
        }
        if let Err(error) = OsHelperManager::new(app_dir).stop() {
            eprintln!("background helper: could not unload its login item: {error}");
        }
        std::process::exit(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_continuous_evidence_of_trash_retires_the_helper() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("Applications");
        let app = parent.join("Example.app");
        let exe = app.join("Contents/MacOS/example");
        let trash = dir.path().join(".Trash");
        let moved = trash.join("Example 2.app");
        let there = moved.join("Contents/MacOS/example");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::create_dir(&trash).unwrap();
        fs::write(&exe, "program").unwrap();
        let mut watch = Watch::at(&exe, trash).unwrap();
        let mut now = Instant::now();
        fs::rename(&app, &moved).unwrap();
        for path in [
            None,
            Some(dir.path().join("Moved.app/Contents/MacOS/example")),
        ] {
            for _ in 0..20 {
                now += PAUSE;
                assert!(!watch.due(now, || path.clone()));
            }
        }
        assert!(!watch.due(now, || Some(there.clone())));
        now += GRACE;
        assert!(
            !watch.due(now, || Some(there.clone())),
            "a gap starts the wait over"
        );
        fs::create_dir(&app).unwrap();
        assert!(
            !watch.due(now, || Some(there.clone())),
            "an update has arrived"
        );
        fs::remove_dir(&app).unwrap();
        let away = dir.path().join("away");
        fs::rename(&parent, &away).unwrap();
        assert!(!watch.due(now, || Some(there.clone())), "disk unavailable");
        fs::rename(&away, &parent).unwrap();
        for _ in 0..15 {
            now += PAUSE;
            assert!(!watch.due(now, || Some(there.clone())));
        }
        now += PAUSE;
        assert!(watch.due(now, || Some(there.clone())));
        fs::remove_dir_all(&moved).unwrap();
        assert!(watch.due(now, || None), "Trash emptied after a sighting");
        watch.since = None;
        assert!(!watch.due(now, || None), "an unlink alone proves nothing");
    }
}
