//! What the helper has to tell the user, and says only once. Nobody reads the helper, so it stays
//! in a file of the data folder until a window shows it.
//!
//! Go shows such a text only in the process that has it, so there it is lost.

use cashpilot_desktop_app::{AppEvent, DesktopApp, EventSink};
use cashpilot_desktop_earnings::redact_url_secrets;
use cashpilot_desktop_runtime::crypto::write_private_atomic;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// A JSON list of texts, the oldest first.
pub const UNREAD_FILE: &str = "data/unread.json";
/// The bell has room for as many.
const MOST: usize = 20;

/// The events of the helper. They also go to `to`.
pub struct ForTheWindow {
    file: PathBuf,
    to: Arc<dyn EventSink>,
    one: Mutex<()>,
}

impl ForTheWindow {
    pub fn new(app_dir: &Path, to: Arc<dyn EventSink>) -> Self {
        Self {
            file: app_dir.join(UNREAD_FILE),
            to,
            one: Mutex::new(()),
        }
    }

    fn keep(&self, text: &str) -> io::Result<()> {
        let text = without_secrets(text);
        let _one = self.one.lock().unwrap_or_else(PoisonError::into_inner);
        let mut texts = read(&self.file)?;
        if texts.contains(&text) {
            return Ok(());
        }
        texts.push(text);
        let too_many = texts.len().saturating_sub(MOST);
        texts.drain(..too_many);
        write_private_atomic(&self.file, &serde_json::to_vec(&texts)?)
    }
}

impl EventSink for ForTheWindow {
    fn emit(&self, event: AppEvent) {
        // What was changed in Docker, or could not be, and an old key that the user can remove.
        // A window finds the reasons of all other events again when it starts.
        let once = match &event {
            AppEvent::Error { scope, error } if scope == "containers" => Some(error),
            AppEvent::Notice { scope, message } if scope == "pairing" => Some(message),
            _ => None,
        };
        if let Some(text) = once
            && let Err(e) = self.keep(text)
        {
            eprintln!("background helper: cannot keep a message for the window: {e}");
        }
        self.to.emit(event);
    }
}

/// `text` without the login and the key of each address.
pub(crate) fn without_secrets(text: &str) -> String {
    redact_url_secrets(&without_logins(text))
}

/// `text` without the user and the password of each address. A message of Docker can name a proxy.
fn without_logins(text: &str) -> String {
    let mut parts = text.split("://");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let ends = |c: char| c.is_whitespace() || "/?#\"'<>".contains(c);
        let host = part.find(ends).unwrap_or(part.len());
        let login = part[..host].rfind('@').map_or(0, |at| at + 1);
        out.push_str("://");
        out.push_str(&part[login..]);
    }
    out
}

/// A file that is damaged has nothing to show. One that cannot be read may have, so it is an error.
fn read(file: &Path) -> io::Result<Vec<String>> {
    match std::fs::read(file) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Put what the helper kept in the bell of this window. The window has its turn, so no helper
/// writes meanwhile. The file goes last: after a crash the user reads a text twice, not never. A
/// window that closes meanwhile has no bell for the rest, so the file stays for the next one.
pub(crate) fn show(app: &DesktopApp, app_dir: &Path) -> io::Result<()> {
    let file = app_dir.join(UNREAD_FILE);
    for text in read(&file)? {
        if !app.tell(&text) {
            return Ok(());
        }
    }
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_desktop_app::NoopEventSink;

    fn error(scope: &str, error: &str) -> AppEvent {
        let (scope, error) = (scope.to_owned(), error.to_owned());
        AppEvent::Error { scope, error }
    }

    #[test]
    fn a_text_is_kept_once_and_the_newest_stay() {
        let dir = tempfile::tempdir().unwrap();
        let events = ForTheWindow::new(dir.path(), Arc::new(NoopEventSink));
        events.emit(error("catalog", "comes again"));
        let file = dir.path().join(UNREAD_FILE);
        assert!(!file.exists());
        let (scope, message) = ("pairing".to_owned(), "an old key".to_owned());
        events.emit(AppEvent::Notice { scope, message });
        events.emit(error("containers", "undone"));
        events.emit(error("containers", "undone"));
        assert_eq!(read(&file).unwrap(), ["an old key", "undone"]);
        for n in 0..MOST {
            events.emit(error("containers", &n.to_string()));
        }
        let kept = read(&file).unwrap();
        assert_eq!((kept.len(), kept[0].as_str()), (MOST, "0"));
    }

    #[test]
    fn a_kept_text_has_no_login_and_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let events = ForTheWindow::new(dir.path(), Arc::new(NoopEventSink));
        let hidden = ["hid", "den"].concat();
        let said =
            format!("no answer (http://me:{hidden}@proxy:8080/a?token={hidden}), mail a@b.c");
        events.emit(error("containers", &said));
        assert_eq!(
            read(&dir.path().join(UNREAD_FILE)).unwrap(),
            ["no answer (http://proxy:8080/a?token=REDACTED mail a@b.c"]
        );
    }

    /// A damaged file does not stop the next text, and one that cannot be read is not written over.
    #[test]
    fn a_damaged_file_begins_anew_and_an_unreadable_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        let events = ForTheWindow::new(dir.path(), Arc::new(NoopEventSink));
        let file = dir.path().join(UNREAD_FILE);
        std::fs::create_dir_all(&file).unwrap();
        assert!(events.keep("undone").is_err());
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, "[\"cut o").unwrap();
        events.keep("undone").unwrap();
        assert_eq!(read(&file).unwrap(), ["undone"]);
    }
}
