use std::sync::{Arc, Mutex};

use cashpilot_account_demo::Demo;
use cashpilot_account_ui::{Response, ReviewResult};
use tauri::async_runtime;

const WORKER_FAILED: &str = "demo-accounts-worker-failed";
const DISPATCH_FAILED: &str = "demo-accounts-dispatch-failed";
const REPORT_FAILED: &str = "demo-accounts-report-failed";

#[derive(Default)]
pub struct Accounts(Arc<Mutex<Option<Demo>>>);

impl Accounts {
    pub async fn dispatch(&self, action: Option<Response>) -> Result<ReviewResult, &'static str> {
        let session = Arc::clone(&self.0);
        async_runtime::spawn_blocking(move || {
            // Keep other actions out until the committed report matches this screen.
            let mut slot = session.lock().map_err(|_| WORKER_FAILED)?;
            let demo = match slot.as_mut() {
                Some(demo) => demo,
                None => slot.insert(Demo::new().map_err(|_| "demo-accounts-init-failed")?),
            };
            let screen = demo.dispatch(action).map_err(|_| DISPATCH_FAILED)?;
            // A confirmation may already have committed. Never replay it on failure.
            let report = demo.report().map_err(|_| REPORT_FAILED)?;
            Ok(ReviewResult { screen, report })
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
        let result = async_runtime::block_on(accounts.dispatch(None)).unwrap();
        assert!(!result.screen.accounts.is_empty());
        assert!(!result.report.income_csv.is_empty());
        assert!(accounts.0.lock().unwrap().is_some());
        assert!(other.0.lock().unwrap().is_none());
    }

    #[test]
    fn preview_keeps_committed_totals_until_history_is_confirmed() {
        let accounts = Accounts::default();
        let send = |action| async_runtime::block_on(accounts.dispatch(action)).unwrap();
        let initial = send(None);
        assert_eq!(initial.report.balance_usd, 24.0);
        assert_eq!(initial.report.accrued_usd, 4.0);
        let selection = Selection {
            ids: initial
                .screen
                .accounts
                .into_iter()
                .map(|row| row.key)
                .collect(),
            scope: Scope::History,
        };
        let proposed = send(Some(Response::Preview(selection)));
        assert_eq!(proposed.report, initial.report);
        let preview = proposed.screen.preview.unwrap();
        let confirmed = send(Some(Response::Confirm {
            key: preview.key,
            selection: preview.selection,
        }));
        assert!(confirmed.screen.preview.is_none());
        assert_eq!(confirmed.report.balance_usd, 12.0);
        assert_eq!(confirmed.report.accrued_usd, 2.0);
        assert_ne!(confirmed.report.income_csv, initial.report.income_csv);
        assert_eq!(send(None).report, confirmed.report);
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
