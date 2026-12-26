//! The earnings from before the join, on their way to the server: `desktop-earnings` has the rows,
//! and `desktop-fleet` the link.

use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_earnings::EarningsApp;
use cashpilot_desktop_earnings::history::{
    AccountImporter, ImportError, ImportPayload, ImportResponse, PairingGate, PushOutcome,
    PushRequest,
};
use cashpilot_desktop_fleet::{ConfirmedLink, HistoryFn, TransportError};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use tokio::runtime::Handle;

struct Link(ConfirmedLink);

impl AccountImporter for Link {
    fn import<'a>(
        &'a self,
        _server_url: &'a str,
        _token: &'a str,
        payload: &'a ImportPayload,
    ) -> BoxFuture<'a, Result<ImportResponse, ImportError>> {
        Box::pin(async move {
            let unreadable = |_| ImportError::Other("the answer cannot be read".to_owned());
            let sent = serde_json::to_value(payload).map_err(unreadable)?;
            let answer = self.0.send(&sent).await.map_err(|e| match e {
                TransportError::Status { code: 401, .. } => ImportError::Unauthorized,
                TransportError::Status { code: 404, .. } => ImportError::Unsupported,
                TransportError::Status { code, .. } => ImportError::Other(format!("HTTP {code}")),
                // The text of the others can have the address.
                _ => ImportError::Other("the server did not answer".to_owned()),
            })?;
            serde_json::from_value(answer).map_err(unreadable)
        })
    }
}

impl PairingGate for Link {
    fn still_current(&self, _revision: &str) -> bool {
        self.0.still_current()
    }

    /// The server also refuses an ID that the other process moved on from meanwhile. So only the
    /// next heartbeat decides whether it still accepts the key.
    fn refused(&self, _revision: &str, _server_url: &str) {}
}

/// What the heartbeats call. `dir` is the folder of the app.
pub(crate) fn hand_over(dir: PathBuf, earnings: Arc<OnceLock<Weak<EarningsApp>>>) -> HistoryFn {
    // The last thing that the log has, because the same fault can come back every minute.
    let told = Arc::new(Mutex::new(String::new()));
    Arc::new(move |link| {
        let earnings = earnings.get().and_then(Weak::upgrade);
        let (data, told) = (dir.join("data"), Arc::clone(&told));
        Box::pin(async move {
            // Without it the app is still starting. The next heartbeat comes in a minute.
            let Some(earnings) = earnings else {
                return true;
            };
            let runtime = Handle::current();
            // It reads the whole history from the disk, so not on this async worker.
            let sent = tokio::task::spawn_blocking(move || {
                runtime.block_on(push(&earnings, Link(link), data))
            });
            let Ok(done) = sent.await else {
                return true;
            };
            let news = done.iter().filter_map(line).collect::<Vec<_>>().join("; ");
            let mut told = told.lock().unwrap();
            if !news.is_empty() && *told != news {
                eprintln!("history: {news}");
            }
            *told = news;
            !done.contains(&PushOutcome::TooOld)
        })
    })
}

async fn push(earnings: &EarningsApp, link: Link, data: PathBuf) -> Vec<PushOutcome> {
    let request = PushRequest {
        data_dir: &data,
        server_url: &link.0.server_url,
        client_id: &link.0.client_id,
        // The link has the key.
        worker_key: "",
        revision: link.0.revision(),
    };
    let accounts = link.0.accounts;
    earnings
        .push_history(&link, &link, &request, accounts)
        .await
}

/// One line for the log, with numbers only.
fn line(done: &PushOutcome) -> Option<String> {
    Some(match done {
        PushOutcome::LockBusy
        | PushOutcome::NothingPending
        | PushOutcome::PairingChanged
        | PushOutcome::HandedOver { sent: 0, .. } => return None,
        PushOutcome::HandedOver { sent, skipped } => {
            format!("{sent} days sent, {skipped} of services that the server does not know")
        }
        PushOutcome::Confirmed { skipped, .. } => {
            format!("days of accounts sent, {skipped} of services that the server does not know")
        }
        PushOutcome::Incomplete { imported, total } => {
            format!("the server took {imported} of {total} days, so they go out again")
        }
        PushOutcome::TooOld => "the server is too old to take it".to_owned(),
        PushOutcome::Refused => "the server refused it".to_owned(),
        PushOutcome::ImportFailed(e) => format!("not sent: {e}"),
        PushOutcome::ReadFailed(e) | PushOutcome::ConfirmFailed(e) => format!("failed here: {e}"),
    })
}
