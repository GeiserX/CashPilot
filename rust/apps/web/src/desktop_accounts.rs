//! One local review at a time. Never retain an action for retry.
use super::desktop_pages::{ACCOUNT_TITLE, messages};
use cashpilot_account_ui::{Response, ReviewResult};
use leptos::prelude::*;

// Match the account renderer's limit so invalid replies offer a fresh read.
const MAX_CSV_BYTES: usize = 16 * 1024;

pub(super) struct Request {
    generation: u64,
    action: Option<Response>,
}

impl Request {
    pub fn arguments(&self) -> String {
        serde_json::json!({ "action": &self.action }).to_string()
    }

    fn accepts(&self, result: &ReviewResult) -> bool {
        if !result.screen.valid()
            || !result.report.balance_usd.is_finite()
            || !result.report.accrued_usd.is_finite()
            || result.report.income_csv.len() > MAX_CSV_BYTES
        {
            return false;
        }
        match (&self.action, &result.screen.preview) {
            (Some(Response::Preview(selection)), Some(preview)) => {
                let returned = &preview.selection;
                selection.scope == returned.scope
                    && selection.ids.len() == returned.ids.len()
                    && selection.ids.iter().all(|id| returned.ids.contains(id))
            }
            (Some(Response::Preview(_)), None) => false,
            _ => result.screen.preview.is_none(),
        }
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Closed,
    Loading,
    Ready(Box<ReviewResult>),
    Failed,
}

#[derive(Default)]
pub(super) struct Review {
    phase: Phase,
    generation: u64,
    pending: Option<u64>,
}

impl Review {
    pub fn open(&mut self) -> Option<Request> {
        if !matches!(self.phase, Phase::Closed) {
            return None;
        }
        self.start(None)
    }

    pub fn close(&mut self) {
        self.phase = Phase::Closed;
    }

    pub fn submit(&mut self, generation: u64, action: Option<Response>) -> Option<Request> {
        if generation != self.generation {
            return None;
        }
        let allowed = match (&self.phase, &action) {
            (Phase::Failed, None) => true,
            (Phase::Ready(result), Some(response)) => match (&result.screen.preview, response) {
                (None, Response::Preview(_)) => true,
                (Some(preview), Response::Cancel { key }) => key == &preview.key,
                (Some(preview), Response::Confirm { key, selection }) => {
                    key == &preview.key && selection == &preview.selection
                }
                _ => false,
            },
            _ => false,
        };
        if !allowed {
            return None;
        }
        self.start(action)
    }

    fn start(&mut self, action: Option<Response>) -> Option<Request> {
        self.generation += 1;
        self.phase = Phase::Loading;
        // A previous visit may still be changing the host's list. Wait for it
        // to settle before asking for new handles, even across rapid re-entry.
        if self.pending.is_some() {
            return None;
        }
        self.pending = Some(self.generation);
        Some(Request {
            generation: self.generation,
            action,
        })
    }

    pub fn finish(&mut self, request: &Request, result: Option<ReviewResult>) -> Option<Request> {
        if self.pending != Some(request.generation) {
            return None;
        }
        self.pending = None;
        if matches!(self.phase, Phase::Closed) {
            return None;
        }
        if self.generation != request.generation {
            return self.start(None);
        }
        self.phase = match result {
            Some(data) if request.accepts(&data) => Phase::Ready(Box::new(data)),
            _ => Phase::Failed,
        };
        None
    }
}

pub(super) fn content(
    review: RwSignal<Review>,
    locale: &'static str,
    submit: impl Fn(u64, Option<Response>) + Send + Sync + 'static,
) -> impl IntoView {
    review.with(|state| {
        let generation = state.generation;
        match &state.phase {
            Phase::Ready(data) => {
                let respond = Callback::new(move |response| submit(generation, Some(response)));
                cashpilot_account_ui::review(data, &messages(locale), respond).into_any()
            }
            Phase::Failed => {
                view! {
                    <main class="cp-accounts" lang="en" dir="ltr">
                        <h1>{ACCOUNT_TITLE}</h1>
                        <p role="alert">
                            "The account review could not be updated. Reload the list to check the current groups."
                        </p>
                        <button type="button" on:click=move |_| submit(generation, None)>
                            "Reload account list"
                        </button>
                    </main>
                }.into_any()
            }
            Phase::Closed | Phase::Loading => {
                view! {
                    <main class="cp-accounts" lang="en" dir="ltr" aria-busy="true">
                        <h1>{ACCOUNT_TITLE}</h1>
                        <p role="status">"Loading synthetic accounts…"</p>
                    </main>
                }.into_any()
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_pages::{Route, settings_navigation};
    use serde_json::{Value, json};

    fn example() -> ReviewResult {
        let screen: Value = serde_json::from_str(include_str!(
            "../../../crates/account-ui/fixtures/screen.json"
        ))
        .unwrap();
        serde_json::from_value(json!({
            "screen": screen,
            "report": {
                "balance_usd": 24.0,
                "accrued_usd": 4.0,
                "income_csv": "service,amount\nrepocket,4.00\n"
            }
        }))
        .unwrap()
    }

    fn list() -> ReviewResult {
        let mut data = example();
        data.screen.preview = None;
        data
    }

    fn args(request: &Request) -> Value {
        serde_json::from_str(&request.arguments()).unwrap()
    }

    fn render(review: RwSignal<Review>) -> String {
        let route = RwSignal::new(Route::Accounts);
        let html = view! {
            {settings_navigation(route)}
            {content(review, "en", |_, _| {})}
        }
        .to_html();
        assert_eq!(html.matches("<main ").count(), 1);
        assert_eq!(html.matches("<h1").count(), 1);
        assert!(html.contains("Back to Settings"));
        assert!(html.contains("synthetic accounts"));
        assert!(html.contains("dashboard service data"));
        html
    }

    #[test]
    fn reentry_waits_for_old_call_and_ignores_late_results() {
        let mut state = Review::default();
        let old = state.open().unwrap();
        assert!(state.open().is_none());
        assert_eq!(args(&old), json!({"action": null}));
        state.close();
        assert!(state.open().is_none());
        assert!(state.open().is_none());
        let fresh = state.finish(&old, Some(list())).unwrap();
        assert_eq!(args(&fresh), json!({"action": null}));
        assert!(matches!(state.phase, Phase::Loading));
        assert!(state.finish(&old, None).is_none());
        assert!(matches!(state.phase, Phase::Loading));
        assert!(state.finish(&fresh, Some(list())).is_none());
        assert!(state.finish(&fresh, None).is_none());
        assert!(matches!(state.phase, Phase::Ready(_)));
        state.close();
        let last = state.open().unwrap();
        state.close();
        assert!(state.finish(&last, None).is_none());
        assert!(matches!(state.phase, Phase::Closed));
    }

    #[test]
    fn preview_and_cancel_each_use_one_snapshot() {
        let mut state = Review::default();
        let mut list = example();
        let preview = list.screen.preview.take().unwrap();
        let first = state.open().unwrap();
        state.finish(&first, Some(list.clone()));
        let action = Response::Preview(preview.selection.clone());
        let request = state
            .submit(first.generation, Some(action.clone()))
            .unwrap();
        assert_eq!(
            args(&request),
            json!({"action": {"preview": preview.selection}})
        );
        assert!(
            state
                .submit(first.generation, Some(action.clone()))
                .is_none()
        );
        state.finish(&request, Some(example()));
        assert!(state.submit(first.generation, Some(action)).is_none());
        assert!(
            state
                .submit(
                    request.generation,
                    Some(Response::Cancel {
                        key: "previous-review".into(),
                    })
                )
                .is_none()
        );
        let cancel = Response::Cancel {
            key: preview.key.clone(),
        };
        let request = state.submit(request.generation, Some(cancel)).unwrap();
        assert_eq!(
            args(&request),
            json!({"action": {"cancel": {"key": preview.key}}})
        );
        state.finish(&request, Some(list));
        assert!(matches!(state.phase, Phase::Ready(data) if data.screen.preview.is_none()));
    }

    #[test]
    fn approval_failure_drops_the_proposal_and_only_reloads_the_list() {
        Owner::new().with(|| {
            let review = RwSignal::new(Review::default());
            let mut list = example();
            let preview = list.screen.preview.take().unwrap();
            let initial = review.try_update(Review::open).flatten().unwrap();
            assert!(render(review).contains(r#"aria-busy="true""#));
            review.update(|s| {
                s.finish(&initial, Some(list.clone()));
            });
            assert!(render(review).contains("<fieldset"));
            let request = review
                .try_update(|s| {
                    s.submit(
                        initial.generation,
                        Some(Response::Preview(preview.selection.clone())),
                    )
                })
                .flatten()
                .unwrap();
            review.update(|s| {
                s.finish(&request, Some(example()));
            });
            let proposed = render(review);
            assert!(proposed.contains("cpa-approval"));
            assert!(proposed.contains("repocket,4.00"));
            let confirm = Response::Confirm {
                key: preview.key.clone(),
                selection: preview.selection.clone(),
            };
            let approval = review
                .try_update(|s| s.submit(request.generation, Some(confirm.clone())))
                .flatten()
                .unwrap();
            assert_eq!(
                args(&approval),
                json!({"action": {"confirm": {
                    "key": preview.key, "selection": preview.selection,
                }}})
            );
            assert!(!render(review).contains("cpa-approval"));
            review.update(|s| {
                assert!(s.finish(&approval, None).is_none());
                assert!(
                    s.submit(request.generation, Some(confirm.clone()))
                        .is_none()
                );
                assert!(s.submit(approval.generation, Some(confirm)).is_none());
            });
            let failed = render(review);
            assert!(failed.contains(r#"role="alert""#));
            assert!(failed.contains("Reload account list"));
            assert!(!failed.contains("cpa-approval"));
            assert!(!failed.contains("repocket,4.00"));
            assert!(!failed.contains("<input"));
            let reload = review
                .try_update(|s| s.submit(approval.generation, None))
                .flatten()
                .unwrap();
            assert_eq!(args(&reload), json!({"action": null}));
            review.update(|s| {
                list.report.income_csv = "service,amount\nrepocket,2.00\n".into();
                list.report.balance_usd = 12.0;
                list.report.accrued_usd = 2.0;
                s.finish(&reload, Some(list));
            });
            let reloaded = render(review);
            assert!(reloaded.contains("<fieldset"));
            assert!(reloaded.contains("repocket,2.00"));
            assert!(!reloaded.contains("repocket,4.00"));
        });
    }

    #[test]
    fn invalid_screen_or_report_requires_a_fresh_read() {
        let mut invalid = list();
        invalid.screen.accounts[0].key.clear();
        let mut bad_balance = list();
        bad_balance.report.balance_usd = f64::NAN;
        let mut bad_accrual = list();
        bad_accrual.report.accrued_usd = f64::INFINITY;
        let mut oversized = list();
        oversized.report.income_csv = "x".repeat(MAX_CSV_BYTES + 1);
        for result in [invalid, bad_balance, bad_accrual, oversized] {
            let mut state = Review::default();
            let initial = state.open().unwrap();
            assert!(state.finish(&initial, Some(result)).is_none());
            assert!(matches!(state.phase, Phase::Failed));
            let reload = state.submit(initial.generation, None).unwrap();
            assert_eq!(args(&reload), json!({"action": null}));
        }
    }

    #[test]
    fn unexpected_proposals_are_never_restored_on_list_load() {
        let mut state = Review::default();
        let first = state.open().unwrap();
        state.finish(&first, Some(example()));
        assert!(matches!(state.phase, Phase::Failed));
    }
}
