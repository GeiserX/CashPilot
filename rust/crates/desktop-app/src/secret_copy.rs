//! Copying a saved key. The window names what it wants and learns only whether it was
//! copied; the text goes from here to the clipboard.
//!
//! The clipboard is emptied two minutes later and at a normal exit, when nothing else was
//! copied since. That can fail, and after a crash nobody does it: then the key stays there.
//! While it is there, every program of this user can read it.

use crate::app::DesktopApp;
use crate::i18n;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// How long a copied key stays in the clipboard. The texts of the screens name this time.
pub const CLEAR_AFTER: Duration = Duration::from_secs(120);
/// Another program can hold the clipboard for a moment, so emptying it is tried again.
const EMPTY_TRIES: u32 = 5;

/// What a snippet shows in place of the fleet key.
pub const KEY_MASK: &str = "••••";

/// What the window can ask for. Any other name fails before a command runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SecretName {
    FleetKey,
    FleetWorkerSnippet,
    FleetMobileSnippet,
}

/// The answer to a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Copied {
    Copied,
    /// Copied, but this system has no mark that keeps it out of a clipboard history.
    CopiedNotMarked,
}

/// The clipboard could not be emptied. It says no more, so it cannot hold the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardFailed;

/// Why nothing was copied. It says no more, so it cannot hold the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotCopied {
    /// Our window was not in front any more when the text was to be written.
    NotInFront,
    /// The clipboard did not take it.
    Failed,
}

/// The system clipboard, or a stand-in for it in a test.
pub trait SecretClipboard: Send + Sync {
    /// Whether our window is the one the user works in.
    fn window_in_front(&self) -> bool;
    /// Put `text` in, marked as secret where the system has such a mark. It looks again
    /// whether our window is in front, right before it writes: the user can go to another
    /// program while the key is read. The number is the one of this copy ([`LastCopy`]).
    fn put(&self, text: &str) -> Result<(Copied, u64), NotCopied>;
    /// Empty the clipboard when it still holds what [`Self::put`] put there, and `copy` is
    /// the last one. `None` stands for the last one, whichever it is. It finds that out
    /// without reading the content. `Err` when it could not be emptied.
    fn empty(&self, copy: Option<u64>) -> Result<(), ClipboardFailed>;
    /// The number of the last copy; 0 before the first one.
    fn last_copy(&self) -> u64;
}

/// The last copy: its number, and how its clipboard recognises it. A copy and its number
/// come in one step, and so do the look at the number and the emptying, so an old timer
/// never takes a newer copy for its own.
#[derive(Debug)]
pub struct LastCopy<H> {
    number: u64,
    held: Option<H>,
}

impl<H> Default for LastCopy<H> {
    fn default() -> Self {
        Self {
            number: 0,
            held: None,
        }
    }
}

impl<H> LastCopy<H> {
    pub fn number(&self) -> u64 {
        self.number
    }

    /// Run `write`, and give what it wrote the next number.
    pub fn put<E>(
        &mut self,
        write: impl FnOnce() -> Result<(Copied, H), E>,
    ) -> Result<(Copied, u64), E> {
        let (copied, held) = write()?;
        self.held = Some(held);
        self.number += 1;
        Ok((copied, self.number))
    }

    /// Run `empty` when `copy` is still the last one, or is `None`. After it worked there is
    /// nothing left to empty, so the next call does not open the clipboard again.
    pub fn empty<E>(
        &mut self,
        copy: Option<u64>,
        empty: impl FnOnce(&H) -> Result<(), E>,
    ) -> Result<(), E> {
        match &self.held {
            Some(held) if copy.is_none_or(|copy| copy == self.number) => empty(held)?,
            _ => return Ok(()),
        }
        self.held = None;
        Ok(())
    }
}

/// The lines another computer needs to report here, with `key` in them: (worker, mobile).
/// The window gets them with [`KEY_MASK`], the clipboard with the real key.
pub fn fleet_snippets(ui_url: &str, key: &str, hostname_prefix: &str) -> (String, String) {
    let start = format!("CASHPILOT_UI_URL={ui_url}\nCASHPILOT_API_KEY={key}\n");
    (
        format!(
            "{start}CASHPILOT_WORKER_NAME={hostname_prefix}-worker\nCASHPILOT_WORKER_URL=http://<worker-lan-ip>:8081"
        ),
        format!("{start}Device type: mobile"),
    )
}

/// Copies keys and empties the clipboard after them.
pub struct SecretCopier {
    app: Arc<DesktopApp>,
    clipboard: Arc<dyn SecretClipboard>,
}

impl SecretCopier {
    pub fn new(app: Arc<DesktopApp>, clipboard: Arc<dyn SecretClipboard>) -> Self {
        Self { app, clipboard }
    }

    fn text(&self, key: &str) -> String {
        let locale = self.app.active_locale().unwrap_or_else(i18n::current);
        i18n::t(&locale, key, &[])
    }

    /// Copy one saved key. On success the caller runs [`Self::empty_later`] with the
    /// number that comes back.
    pub fn copy(&self, name: SecretName) -> Result<(Copied, u64), String> {
        // No proof of a click, but a page in the background copies nothing.
        if !self.clipboard.window_in_front() {
            return Err(self.text("go.app.copy.notInFront"));
        }
        let secret = self
            .app
            .secret_to_copy(name)?
            .ok_or_else(|| self.text("go.app.copy.noKey"))?;
        self.clipboard.put(&secret).map_err(|why| {
            self.text(match why {
                NotCopied::NotInFront => "go.app.copy.notInFront",
                NotCopied::Failed => "go.app.copy.failed",
            })
        })
    }

    /// Wait, then empty the clipboard, unless a newer copy has taken over. The user is
    /// told when the key may still be there.
    pub async fn empty_later(&self, copy: u64) {
        tokio::time::sleep(CLEAR_AFTER).await;
        for attempt in 0..EMPTY_TRIES {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            // The clipboard can make its caller wait. That is no work for an async thread.
            let clipboard = Arc::clone(&self.clipboard);
            let done = tokio::task::spawn_blocking(move || {
                clipboard.empty(Some(copy)).is_ok() || clipboard.last_copy() != copy
            });
            if done.await.unwrap_or(false) {
                return;
            }
        }
        self.app
            .emit_error("clipboard", &self.text("go.app.copy.notEmptied"));
    }

    /// At exit: nobody is left to empty the clipboard later.
    pub fn empty_now(&self) {
        if self.clipboard.empty(None).is_err() {
            eprintln!(
                "CashPilot Club Desktop: the clipboard could not be emptied at exit, a copied key may still be there"
            );
        }
    }
}
