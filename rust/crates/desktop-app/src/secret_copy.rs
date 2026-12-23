//! Copying a saved key. The window names what it wants and learns only whether it was
//! copied; the text goes from here to the clipboard.
//!
//! The clipboard is emptied two minutes later and at a normal exit, when nothing else was
//! copied since. After a crash the key stays there. While it is there, every program of
//! this user can read it.

use crate::app::DesktopApp;
use crate::i18n;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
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

/// The clipboard did not do it. It says no more, so it cannot hold the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardFailed;

/// The system clipboard, or a stand-in for it in a test.
pub trait SecretClipboard: Send + Sync {
    /// Whether our window is the one the user works in.
    fn window_in_front(&self) -> bool;
    /// Put `text` in, marked as secret where the system has such a mark. `Err` when the
    /// clipboard did not take it.
    fn put(&self, text: &str) -> Result<Copied, ClipboardFailed>;
    /// Empty the clipboard when it still holds what [`Self::put`] put there. It finds that
    /// out without reading the content. `Err` when it could not be emptied.
    fn empty(&self) -> Result<(), ClipboardFailed>;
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
    /// The number of copies so far. A newer copy gets its own two minutes.
    copies: AtomicU64,
}

impl SecretCopier {
    pub fn new(app: Arc<DesktopApp>, clipboard: Arc<dyn SecretClipboard>) -> Self {
        Self {
            app,
            clipboard,
            copies: AtomicU64::new(0),
        }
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
        let copied = self
            .clipboard
            .put(&secret)
            .map_err(|ClipboardFailed| self.text("go.app.copy.failed"))?;
        Ok((copied, self.copies.fetch_add(1, Ordering::SeqCst) + 1))
    }

    /// Wait, then empty the clipboard, unless a newer copy has taken over. The user is
    /// told when the key could not be removed.
    pub async fn empty_later(&self, copy: u64) {
        tokio::time::sleep(CLEAR_AFTER).await;
        for _ in 0..EMPTY_TRIES {
            if self.copies.load(Ordering::SeqCst) != copy || self.clipboard.empty().is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        self.app
            .emit_error("clipboard", &self.text("go.app.copy.notEmptied"));
    }

    /// At exit: nobody is left to empty the clipboard later.
    pub fn empty_now(&self) {
        if self.copies.load(Ordering::SeqCst) > 0 && self.clipboard.empty().is_err() {
            eprintln!("CashPilotClub Desktop: the clipboard could not be emptied at exit");
        }
    }
}
