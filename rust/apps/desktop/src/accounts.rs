use std::sync::{Arc, Mutex};

use cashpilot_account_demo::Demo;
use cashpilot_account_ui::{Response, Screen};
use tauri::async_runtime;

const WORKER_FAILED: &str = "demo-accounts-worker-failed";
const DISPATCH_FAILED: &str = "demo-accounts-dispatch-failed";

#[derive(Default)]
pub struct Accounts(Arc<Mutex<Option<Demo>>>);

impl Accounts {
    pub async fn dispatch(&self, action: Option<Response>) -> Result<Screen, &'static str> {
        let session = Arc::clone(&self.0);
        async_runtime::spawn_blocking(move || {
            // Hold one lock through initialization and dispatch so concurrent
            // first requests share a demo. A rejected action leaves it in place.
            let mut slot = session.lock().map_err(|_| WORKER_FAILED)?;
            let demo = match slot.as_mut() {
                Some(demo) => demo,
                None => slot.insert(Demo::new().map_err(|_| "demo-accounts-init-failed")?),
            };
            demo.dispatch(action).map_err(|_| DISPATCH_FAILED)
        })
        .await
        .map_err(|_| WORKER_FAILED)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_account_ui::{Scope, Selection};

    #[test]
    fn first_read_initializes_only_this_app() {
        let accounts = Accounts::default();
        let other = Accounts::default();
        assert!(accounts.0.lock().unwrap().is_none());
        let screen = async_runtime::block_on(accounts.dispatch(None)).unwrap();
        assert!(!screen.accounts.is_empty());
        assert!(accounts.0.lock().unwrap().is_some());
        assert!(other.0.lock().unwrap().is_none());
    }

    #[test]
    fn rejected_preview_returns_a_fixed_error_and_leaves_the_demo_available() {
        let accounts = Accounts::default();
        let invalid = Response::Preview(Selection {
            ids: vec!["unknown-account".into()],
            scope: Scope::Future,
        });
        let result = async_runtime::block_on(accounts.dispatch(Some(invalid)));
        assert!(matches!(result, Err(DISPATCH_FAILED)));
        assert!(accounts.0.lock().unwrap().is_some());
        assert!(async_runtime::block_on(accounts.dispatch(None)).is_ok());
    }
}
