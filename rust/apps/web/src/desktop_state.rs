//! Desktop request and presentation state, also exercised by native unit tests.
use super::{catalog::dashboard_catalog, dashboard_view};
use cashpilot_dashboard::Dashboard;
use cashpilot_i18n::{Catalog, direction, supported};
use leptos::prelude::*;

#[derive(Clone, Copy, Debug)]
pub(super) enum Failure {
    NoHost,
    Failed,
    Invalid,
}

#[derive(Clone, Copy)]
pub(super) struct Request {
    generation: u64,
    pub command: &'static str,
}

impl Request {
    pub fn first(self) -> bool {
        self.generation == 1
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Idle,
    Loading,
    Refreshed,
    Failed(Failure),
}

pub(super) struct State {
    catalog: Catalog<'static>,
    snapshot: Option<Dashboard>,
    generation: u64,
    phase: Phase,
}

impl State {
    pub fn new(webview_locale: &str) -> Self {
        Self {
            catalog: dashboard_catalog(webview_locale),
            snapshot: None,
            generation: 0,
            phase: Phase::Idle,
        }
    }

    pub fn locale(&self) -> &'static str {
        self.catalog.locale()
    }

    fn busy(&self) -> bool {
        matches!(self.phase, Phase::Loading)
    }

    pub fn begin(&mut self) -> Option<Request> {
        if self.busy() {
            return None;
        }
        self.generation += 1;
        self.phase = Phase::Loading;
        Some(Request {
            generation: self.generation,
            command: if self.snapshot.is_some() {
                "refresh_dashboard"
            } else {
                "demo_dashboard"
            },
        })
    }

    fn current(&self, request: Request) -> bool {
        self.busy() && self.generation == request.generation
    }

    pub fn select_locale(
        &mut self,
        request: Request,
        native: Option<&str>,
    ) -> Option<&'static str> {
        if !request.first() || !self.current(request) {
            return None;
        }
        if let Some(locale) = native.and_then(supported) {
            self.catalog = dashboard_catalog(locale);
        }
        Some(self.locale())
    }

    pub fn finish(&mut self, request: Request, result: Result<Dashboard, Failure>) {
        if !self.current(request) {
            return;
        }
        self.phase = match result {
            Ok(data) => {
                if self.snapshot.replace(data).is_some() {
                    Phase::Refreshed
                } else {
                    Phase::Idle
                }
            }
            Err(error) => Phase::Failed(error),
        };
    }

    fn label(&self, key: &str) -> String {
        self.catalog.lookup(key).unwrap_or_default().to_owned()
    }

    fn action(&self) -> String {
        let key = if matches!(self.phase, Phase::Failed(_)) {
            "app.retry"
        } else {
            "dashboard.refresh"
        };
        self.label(key)
    }

    fn status(&self) -> String {
        match self.phase {
            Phase::Loading => self.label("dashboard.cred.loading"),
            Phase::Refreshed => self.label("app.services.refreshed"),
            _ => String::new(),
        }
    }

    fn alert(&self) -> Option<impl IntoView + use<>> {
        let Phase::Failed(failure) = self.phase else {
            return None;
        };
        let message = if self.snapshot.is_some() {
            self.label("app.stats.refresh_failed")
        } else {
            self.catalog.t(
                "app.load_failed",
                &serde_json::json!({"error": self.catalog.lookup("dashboard.heading")}),
            )
        };
        // The catalogs have no diagnostics for a missing bridge or a malformed reply.
        let detail = match failure {
            Failure::NoHost => {
                Some("The desktop host is unavailable. Open this demo in CashPilot Desktop.")
            }
            Failure::Invalid => Some("CashPilot Desktop returned an invalid demo dashboard."),
            Failure::Failed => None,
        };
        Some(view! {
            {message}
            {detail.map(|text| view! { " " <bdi lang="en" dir="ltr">{text}</bdi> })}
        })
    }
}

pub(super) fn content(
    state: RwSignal<State>,
    request: impl Fn() + Send + Sync + 'static,
) -> impl IntoView {
    let busy = move || state.with(State::busy);
    let locale = move || state.with(|s| s.catalog.locale());
    view! {
        <div class="cp-dashboard cp-actions" lang=locale dir=move || direction(locale())>
            <button type="button" disabled=busy on:click=move |_| request()>
                {move || state.with(State::action)}
            </button>
            <span role="status" aria-atomic="true">{move || state.with(State::status)}</span>
            <span class="cp-warning" role="alert">{move || state.with(State::alert)}</span>
        </div>
        <div aria-busy=move || busy().to_string()>
            {move || state.with(|s| s.snapshot.as_ref().map(|data| dashboard_view(data, &s.catalog)))}
        </div>
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TakeoverBanner {
    pub(crate) state: String,
    pub(crate) reason: String,
    pub(crate) detail: String,
}

/// Presentation decision for the top-level desktop view based on takeover status.
/// Normal UI (`Done`) is ONLY shown once takeover status is explicitly confirmed `"done"`.
/// Before status is known (`None`) or while `"pending"`, the normal UI stays hidden.
/// `Done` keeps the takeover's detail (a background helper still pending, rows kept
/// verbatim) as a notice shown above the normal UI; it is empty when there is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TakeoverView {
    Done { notice: String },
    Pending(String),
    Refused { reason: String, detail: String },
}

/// The note that a newer Desktop release is out (Go `ReleaseNotice`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReleaseNotice {
    pub(crate) version: String,
    pub(crate) url: String,
}

/// The note in a `get_app_state` answer. A note with no version or no link shows
/// nothing (Go `renderReleaseNotice`).
pub(crate) fn release_notice(app_state: &serde_json::Value) -> Option<ReleaseNotice> {
    let note = app_state.get("releaseNotice")?;
    let field = |name| {
        note.get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    Some(ReleaseNotice {
        version: field("version")?,
        url: field("url")?,
    })
}

pub(crate) fn takeover_view(status: Option<&TakeoverBanner>) -> TakeoverView {
    match status {
        Some(s) if s.state == "done" => TakeoverView::Done {
            notice: s.detail.clone(),
        },
        Some(s) if matches!(s.state.as_str(), "refused" | "failed") => TakeoverView::Refused {
            reason: if s.reason.is_empty() && s.state == "failed" {
                "startup_failed".to_owned()
            } else {
                s.reason.clone()
            },
            detail: s.detail.clone(),
        },
        Some(s) => TakeoverView::Pending(s.detail.clone()),
        None => TakeoverView::Pending("Checking CashPilot Desktop status...".to_owned()),
    }
}

/// Forward-only merge rule for desktop takeover status updates.
///
/// States only move forward: once `done`, `refused`, or `failed` has been observed, a late
/// `pending` update (for example from an in-flight `takeover_status` pull or an
/// out-of-order `takeover:progress` event) must never overwrite the terminal
/// state.
pub(crate) fn merge_takeover_status(
    current: Option<TakeoverBanner>,
    incoming: TakeoverBanner,
) -> TakeoverBanner {
    match current {
        Some(existing)
            if matches!(existing.state.as_str(), "done" | "refused" | "failed")
                && incoming.state == "pending" =>
        {
            existing
        }
        _ => incoming,
    }
}

#[cfg(all(test, feature = "ssr"))]
mod tests {
    use super::*;
    use serde_json::json;

    fn reading(name: &str) -> Dashboard {
        serde_json::from_value(json!({ "services": [{"name": name, "balance": 0}] })).unwrap()
    }

    fn render(state: RwSignal<State>) -> String {
        content(state, || {}).to_html()
    }

    #[test]
    fn the_release_notice_is_read_from_the_app_state_as_go_shows_it() {
        let url = "https://github.com/GeiserX/CashPilot/releases/tag/v4.1.0";
        assert_eq!(
            release_notice(&json!({"releaseNotice": {"version": "4.1.0", "url": url}})),
            Some(ReleaseNotice {
                version: "4.1.0".to_owned(),
                url: url.to_owned(),
            })
        );
        for state in [
            json!({}),
            json!({"releaseNotice": null}),
            json!({"releaseNotice": {"version": "", "url": url}}),
            json!({"releaseNotice": {"version": "4.1.0"}}),
        ] {
            assert_eq!(release_notice(&state), None, "{state}");
        }
    }

    #[test]
    fn only_canonical_host_codes_override_webview_negotiation() {
        for (native, expected) in [
            (Some("zh-Hans"), "zh-Hans"),
            (Some("ar"), "ar"),
            (Some("en"), "en"),
            (Some("fr-FR"), "es"),
            (Some(""), "es"),
            (None, "es"),
        ] {
            let mut state = State::new("es");
            let initial = state.begin().unwrap();
            let locale = state.select_locale(initial, native).unwrap();
            assert_eq!(locale, expected);
            assert_eq!(
                state.label("dashboard.heading"),
                dashboard_catalog(expected)
                    .lookup("dashboard.heading")
                    .unwrap()
            );
        }
    }

    #[test]
    fn initial_failure_retries_the_snapshot_and_ignores_late_callbacks() {
        let mut state = State::new("es");
        let initial = state.begin().unwrap();
        assert!(initial.first());
        assert_eq!(initial.command, "demo_dashboard");
        assert!(state.begin().is_none());
        state.finish(initial, Err(Failure::NoHost));
        assert!(state.snapshot.is_none());
        assert_eq!(state.action(), "Reintentar");
        let retry = state.begin().unwrap();
        assert!(!retry.first());
        assert_eq!(retry.command, "demo_dashboard");
        assert!(state.select_locale(initial, Some("en")).is_none());
        state.finish(initial, Ok(reading("stale")));
        assert!(state.busy());
        assert!(state.snapshot.is_none());
        state.finish(retry, Ok(reading("current")));
        state.finish(retry, Err(Failure::Invalid));
        assert_eq!(state.action(), "Recargar");
        assert_eq!(state.snapshot, Some(reading("current")));
    }

    #[test]
    fn missing_host_localizes_the_alert_and_isolates_the_diagnostic() {
        Owner::new().with(|| {
            let mut state = State::new("ar");
            let request = state.begin().unwrap();
            state.finish(request, Err(Failure::NoHost));
            let html = render(RwSignal::new(state));
            for text in [
                r#"lang="ar""#,
                r#"dir="rtl""#,
                r#"role="alert""#,
                r#"<bdi lang="en" dir="ltr">"#,
                "The desktop host is unavailable",
                "لوحة التحكم",
            ] {
                assert!(html.contains(text), "missing {text}");
            }
            assert!(!html.contains("<table"));
        });
    }

    #[test]
    fn refresh_retains_rows_on_failure_and_replaces_them_on_success() {
        Owner::new().with(|| {
            let state = RwSignal::new(State::new("en"));
            let initial = state.try_update(State::begin).flatten().unwrap();
            state.update(|s| {
                s.select_locale(initial, Some("es")).unwrap();
                s.finish(initial, Ok(reading("First")));
            });
            let refresh = state.try_update(State::begin).flatten().unwrap();
            assert_eq!(refresh.command, "refresh_dashboard");
            assert!(state.try_update(State::begin).flatten().is_none());
            let pending = render(state);
            for text in [
                "First",
                "disabled",
                "aria-busy=\"true\"",
                "role=\"status\"",
                "Cargando",
            ] {
                assert!(pending.contains(text), "missing {text}");
            }
            state.update(|s| s.finish(refresh, Err(Failure::Failed)));
            let failed = render(state);
            for text in [
                "First",
                "role=\"alert\"",
                "No se pudo actualizar el panel",
                "Reintentar",
            ] {
                assert!(failed.contains(text), "missing {text}");
            }
            assert!(!failed.contains("disabled"));
            let retry = state.try_update(State::begin).flatten().unwrap();
            assert_eq!(retry.command, "refresh_dashboard");
            state.update(|s| {
                s.finish(refresh, Ok(reading("Late")));
                assert_eq!(s.snapshot, Some(reading("First")));
                s.finish(retry, Ok(reading("Second")));
            });
            let updated = render(state);
            for text in [
                "Second",
                "Recargar",
                "Servicios actualizados",
                "aria-busy=\"false\"",
            ] {
                assert!(updated.contains(text), "missing {text}");
            }
            for text in [
                "First",
                "Late",
                "Reintentar",
                "No se pudo actualizar el panel",
            ] {
                assert!(!updated.contains(text), "unexpected {text}");
            }
        });
    }

    #[test]
    fn takeover_status_merge_only_moves_forward_never_regresses_to_pending() {
        let pending = TakeoverBanner {
            state: "pending".to_owned(),
            reason: "in_progress".to_owned(),
            detail: "Checking...".to_owned(),
        };
        let done = TakeoverBanner {
            state: "done".to_owned(),
            reason: "ok".to_owned(),
            detail: String::new(),
        };
        let refused = TakeoverBanner {
            state: "refused".to_owned(),
            reason: "old_helper_alive".to_owned(),
            detail: "Backup required".to_owned(),
        };

        assert_eq!(merge_takeover_status(None, pending.clone()), pending);
        assert_eq!(
            merge_takeover_status(Some(pending.clone()), done.clone()),
            done
        );
        assert_eq!(
            merge_takeover_status(Some(pending.clone()), refused.clone()),
            refused
        );
        // Late `pending` must NEVER overwrite `done` or `refused`.
        assert_eq!(
            merge_takeover_status(Some(done.clone()), pending.clone()),
            done
        );
        assert_eq!(
            merge_takeover_status(Some(refused.clone()), pending),
            refused
        );
    }

    #[test]
    fn takeover_view_hides_normal_ui_until_done() {
        assert!(matches!(takeover_view(None), TakeoverView::Pending(_)));
        assert!(matches!(
            takeover_view(Some(&TakeoverBanner {
                state: "pending".to_owned(),
                reason: "in_progress".to_owned(),
                detail: "Migrating...".to_owned(),
            })),
            TakeoverView::Pending(_)
        ));
        assert!(matches!(
            takeover_view(Some(&TakeoverBanner {
                state: "refused".to_owned(),
                reason: "old_helper_alive".to_owned(),
                detail: "Backup required".to_owned(),
            })),
            TakeoverView::Refused { .. }
        ));
        assert_eq!(
            takeover_view(Some(&TakeoverBanner {
                state: "done".to_owned(),
                reason: "ok".to_owned(),
                detail: String::new(),
            })),
            TakeoverView::Done {
                notice: String::new()
            }
        );
    }

    /// CodeRabbit #1434 takeover.rs:2549 (r18): a `Done` takeover whose background
    /// helper is still pending keeps the normal UI and carries the pending note as a
    /// notice, until a later status without it.
    #[test]
    fn done_view_keeps_the_pending_helper_notice() {
        let pending = "this folder's background helper registration is still pending";
        assert_eq!(
            takeover_view(Some(&TakeoverBanner {
                state: "done".to_owned(),
                reason: "ok".to_owned(),
                detail: pending.to_owned(),
            })),
            TakeoverView::Done {
                notice: pending.to_owned()
            }
        );
    }

    #[test]
    fn startup_failure_is_terminal_and_not_overwritten_by_late_pending() {
        let pending = TakeoverBanner {
            state: "pending".to_owned(),
            reason: "in_progress".to_owned(),
            detail: "Checking...".to_owned(),
        };
        let refused_startup = TakeoverBanner {
            state: "refused".to_owned(),
            reason: "startup_failed".to_owned(),
            detail: "config unreadable".to_owned(),
        };
        assert_eq!(
            takeover_view(Some(&refused_startup)),
            TakeoverView::Refused {
                reason: "startup_failed".to_owned(),
                detail: "config unreadable".to_owned(),
            }
        );
        assert_eq!(
            merge_takeover_status(Some(refused_startup.clone()), pending.clone()),
            refused_startup
        );

        let failed_startup = TakeoverBanner {
            state: "failed".to_owned(),
            reason: "startup_failed".to_owned(),
            detail: "db locked".to_owned(),
        };
        assert_eq!(
            takeover_view(Some(&failed_startup)),
            TakeoverView::Refused {
                reason: "startup_failed".to_owned(),
                detail: "db locked".to_owned(),
            }
        );
        assert_eq!(
            merge_takeover_status(Some(failed_startup.clone()), pending),
            failed_startup
        );
    }
}
