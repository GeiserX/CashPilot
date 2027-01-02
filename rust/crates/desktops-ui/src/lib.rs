//! The browsers page, the viewer page and the list to pick a browser from. They only draw: a
//! button carries its action in `data-action`, and the host's script sends it.
//!
//! `can_manage` is whether the signed-in person may change things (an owner or a writer). Without
//! it no button, no list and no delete part is in the page. The routes check it again.
#![forbid(unsafe_code)]

use cashpilot_desktop_instances::{
    AuthState, CheckId, CheckOutcome, DesktopInstance, ExtensionState, InstanceStatus, Provider,
    Route, SecurityPosture, SecurityScorecard, is_web_page,
};
use cashpilot_i18n::{Catalog, direction};
use chrono::DateTime;
use leptos::prelude::*;
use serde_json::{Value, json};

pub const CSS: &str = include_str!("desktops.css");

/// One worker and what it answered.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkerDesktops {
    pub worker_id: i64,
    pub worker_name: String,
    /// `None` when the worker did not answer.
    pub desktops: Option<Vec<DesktopInstance>>,
}

/// `None` for a number that is no date.
fn date(unix: i64) -> Option<String> {
    let at = DateTime::from_timestamp(unix, 0)?;
    Some(at.format("%Y-%m-%d %H:%M UTC").to_string())
}

/// Every browser of every worker.
pub fn screen(
    workers: &[WorkerDesktops],
    can_manage: bool,
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let t = |key: &str| messages.t(key, &Value::Null);
    let many = workers.len() > 1;
    let silent: Vec<_> = workers
        .iter()
        .filter(|worker| worker.desktops.is_none())
        .map(|worker| {
            let params = json!({"worker": worker.worker_name});
            view! { <p class="cpb-warning" role="status">{messages.t("desktops.unreachable", &params)}</p> }
        })
        .collect();
    let cards: Vec<_> =
        workers
            .iter()
            .flat_map(|worker| {
                let place = many.then_some(worker.worker_name.as_str());
                worker.desktops.iter().flatten().map(move |desktop| {
                    card(worker.worker_id, place, desktop, can_manage, messages)
                })
            })
            .collect();
    let empty =
        (cards.is_empty() && silent.is_empty()).then(|| view! { <p>{t("desktops.empty")}</p> });
    let locale = messages.locale();
    view! {
        <main class="cp-browsers" lang=locale dir=direction(locale)>
            <header>
                <h1>{t("desktops.heading")}</h1>
                {can_manage.then(|| view! {
                    <button type="button" class="btn btn-primary" data-action="add">{t("desktops.add")}</button>
                })}
            </header>
            {silent}
            {empty}
            {cards}
        </main>
    }
}

fn card(
    worker_id: i64,
    worker: Option<&str>,
    desktop: &DesktopInstance,
    can_manage: bool,
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let t = |key: &str| messages.t(key, &Value::Null);
    let status = match desktop.status {
        InstanceStatus::Stopped => "stopped",
        InstanceStatus::Starting => "starting",
        InstanceStatus::Running => "running",
        InstanceStatus::Held => "held",
        InstanceStatus::Error => "error",
        InstanceStatus::Unknown => "unknown",
    };
    let running = desktop.status == InstanceStatus::Running;
    // Nobody knows whether the last one runs, so it gets both buttons.
    let can_stop = matches!(
        desktop.status,
        InstanceStatus::Running | InstanceStatus::Starting | InstanceStatus::Unknown
    );
    let can_start = !can_stop || desktop.status == InstanceStatus::Unknown;
    let route = match desktop.route {
        Route::Fenced => t("desktops.route.fenced"),
        Route::Proxy { proxy_id } => messages.t("desktops.route.proxy", &json!({"id": proxy_id})),
        Route::Unknown => t("desktops.route.unknown"),
    };
    let extensions = if desktop.extensions.is_empty() {
        view! { <p class="cpb-muted">{t("desktops.extensions.none")}</p> }.into_any()
    } else {
        let rows: Vec<_> = desktop
            .extensions
            .iter()
            .map(|extension| {
                let (state, text) = sign_in(extension, messages);
                let provider = &extension.provider;
                let name = name_of(&extension.slug, provider);
                view! {
                    <li data-service=extension.slug.clone()>
                        <span>{name}</span>
                        " "
                        <span class="cpb-state" data-state=state>{text}</span>
                        {provider_notice(&extension.slug, provider, messages)}
                    </li>
                }
            })
            .collect();
        view! { <ul>{rows}</ul> }.into_any()
    };
    // The worker sends none for a browser that does not run, and none is shown for one.
    let shield = desktop
        .security
        .as_ref()
        .filter(|_| running)
        .map(|card| shield(card, can_manage, messages));
    let actions = can_manage.then(|| {
        view! {
            <div class="cpb-actions">
                {running.then(|| view! {
                    <button type="button" class="btn btn-primary" data-action="view">{t("desktops.view")}</button>
                })}
                {can_start.then(|| view! {
                    <button type="button" class="btn" data-action="start">{t("desktops.start")}</button>
                })}
                {can_stop.then(|| view! {
                    <button type="button" class="btn" data-action="stop">{t("desktops.stop")}</button>
                })}
                {desktop.update_available.then(|| view! {
                    <button type="button" class="btn" data-action="update-image">{t("desktops.update")}</button>
                })}
                <details>
                    <summary>{t("desktops.delete")}</summary>
                    <button type="button" class="btn" data-action="delete">{t("desktops.delete.keep")}</button>
                    <p>{t("desktops.delete.profile_note")}</p>
                    <button type="button" class="btn btn-danger" data-action="delete-with-profile">
                        {t("desktops.delete.profile")}
                    </button>
                </details>
            </div>
        }
    });
    view! {
        <article data-worker-id=worker_id data-desktop-id=desktop.id.to_string() aria-label=desktop.name.clone()>
            <header>
                <h2 dir="auto">{desktop.name.clone()}</h2>
                // i18n-keys: desktops.status.running, desktops.status.stopped, desktops.status.starting, desktops.status.held, desktops.status.error, desktops.status.unknown
                <span class="cpb-state" data-state=status>{t(&format!("desktops.status.{status}"))}</span>
            </header>
            <p class="cpb-muted">
                {worker.map(|name| format!("{name} · "))}
                {route}
                {desktop.chrome_version.as_ref().map(|version| format!(" · Chrome {version}"))}
            </p>
            {desktop.status_detail.clone().map(|why| view! { <p class="cpb-warning">{why}</p> })}
            {desktop.warnings.iter().cloned().map(|text| view! { <p class="cpb-warning" role="status">{text}</p> }).collect::<Vec<_>>()}
            {extensions}
            {shield}
            {actions}
        </article>
    }
}

fn sign_in(extension: &ExtensionState, messages: &Catalog<'_>) -> (&'static str, String) {
    let state = match (extension.installed, extension.auth) {
        (Some(false), _) => "not_installed",
        // Without a sign of the extension a sign-in proves nothing.
        (None, _) | (_, AuthState::Unknown) => "unknown",
        (Some(true), AuthState::LoggedIn) => "logged_in",
        (Some(true), AuthState::Expired) => "expired",
        (Some(true), AuthState::LoggedOut) => "logged_out",
    };
    // i18n-keys: desktops.auth.not_installed, desktops.auth.unknown, desktops.auth.logged_in, desktops.auth.expired, desktops.auth.logged_out
    let mut text = messages.t(&format!("desktops.auth.{state}"), &Value::Null);
    if state == "logged_in"
        && let Some(at) = extension.expires_at.and_then(date)
    {
        let until = messages.t("desktops.auth.until", &json!({"date": at}));
        text = format!("{text}, {until}");
    }
    (state, text)
}

fn shield(
    card: &SecurityScorecard,
    can_manage: bool,
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let t = |key: &str| messages.t(key, &Value::Null);
    let posture = match card.posture {
        SecurityPosture::ProvenSafe => "proven_safe",
        SecurityPosture::FencedUnverified => "fenced_unverified",
        SecurityPosture::Unverified => "unverified",
        SecurityPosture::Degraded => "degraded",
        SecurityPosture::Unfenced => "unfenced",
    };
    let rows: Vec<_> = card
        .checks
        .iter()
        .map(|check| {
            let name = match check.id {
                CheckId::Network => "network",
                CheckId::Sandbox => "sandbox",
                CheckId::Container => "container",
                CheckId::RemoteControl => "remote_control",
                CheckId::Policy => "policy",
                CheckId::SocketProxy => "socket_proxy",
                CheckId::Unknown => "unknown",
            };
            let outcome = match check.outcome {
                CheckOutcome::Pass => "pass",
                CheckOutcome::Unverified => "unverified",
                CheckOutcome::Degraded => "degraded",
                CheckOutcome::Unfenced => "unfenced",
            };
            view! {
                // i18n-keys: desktops.check.network, desktops.check.sandbox, desktops.check.container, desktops.check.remote_control, desktops.check.policy, desktops.check.socket_proxy, desktops.check.unknown
                <dt>{t(&format!("desktops.check.{name}"))}</dt>
                <dd title=check.detail.clone() data-state=outcome>
                    // i18n-keys: desktops.outcome.pass, desktops.outcome.unverified, desktops.outcome.degraded, desktops.outcome.unfenced
                    {t(&format!("desktops.outcome.{outcome}"))}
                </dd>
            }
        })
        .collect();
    let checked = date(card.checked_at).map(|at| {
        let text = messages.t("desktops.checked_at", &json!({"date": at}));
        view! { <p class="cpb-muted">{text}</p> }
    });
    let actions = can_manage.then(|| {
        let proof = serde_json::to_string_pretty(card).unwrap_or_default();
        view! {
            <button type="button" class="btn" data-action="verify">{t("desktops.verify")}</button>
            <button type="button" class="btn" data-action="copy-proof" data-proof=proof>
                {t("desktops.copy_proof")}
            </button>
        }
    });
    view! {
        <details class="cpb-shield" data-state=posture>
            // i18n-keys: desktops.posture.proven_safe, desktops.posture.fenced_unverified, desktops.posture.unverified, desktops.posture.degraded, desktops.posture.unfenced
            <summary>{t(&format!("desktops.posture.{posture}"))}</summary>
            <dl>{rows}</dl>
            {checked}
            {actions}
        </details>
    }
}

/// A path on this site, and the start page for anything else. A browser reads `//host` and
/// `/\\host` as another site, and drops line breaks and tabs before it looks.
fn local_path(path: &str) -> &str {
    let outside = !path.starts_with('/')
        || path.starts_with("//")
        || path.contains(|c: char| c == '\\' || c.is_control());
    if outside { "/" } else { path }
}

/// The page around noVNC. The host's script draws the screen into `#cpb-screen`. Only for
/// people who may manage browsers: the host checks that before it draws this. `back` is a path
/// on this site.
pub fn viewer(
    worker_id: i64,
    desktop: &DesktopInstance,
    back: &str,
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let locale = messages.locale();
    let name = messages.t("desktops.viewer.label", &json!({"name": desktop.name}));
    view! {
        <main class="cp-browsers cpb-viewer" lang=locale dir=direction(locale)>
            <header>
                <a href=local_path(back).to_owned()>{messages.t("desktops.viewer.back", &Value::Null)}</a>
                <h1 dir="auto">{desktop.name.clone()}</h1>
            </header>
            <div
                id="cpb-screen"
                role="application"
                aria-label=name
                data-worker-id=worker_id
                data-desktop-id=desktop.id.to_string()
            ></div>
        </main>
    }
}

fn name_of(slug: &str, provider: &Provider) -> String {
    let name = match provider.name.as_str() {
        "" => slug,
        name => name,
    };
    name.to_owned()
}

/// What the owner must know before the extension is added and while it is there. In plain
/// sight, and nothing at all when the terms allow servers and set no limit: that is not a
/// recommendation from the provider, so the page does not make it look like one.
pub fn provider_notice(
    slug: &str,
    provider: &Provider,
    messages: &Catalog<'_>,
) -> Option<impl IntoView + use<>> {
    let name = name_of(slug, provider);
    let silent = !provider.terms_allow_servers();
    let lines: Vec<_> = [
        (silent, "desktops.terms.not_addressed"),
        (
            provider.limited_to_one(),
            "desktops.terms.one_per_household",
        ),
        (
            provider.home_connection_only,
            "desktops.terms.home_connection_only",
        ),
    ]
    .into_iter()
    .filter(|(applies, _)| *applies)
    .map(|(_, key)| {
        let text = messages.t(key, &json!({"name": name}));
        view! { <p class="cpb-warning">{text}</p> }
    })
    .collect();
    if lines.is_empty() {
        return None;
    }
    // A worker sends this, so only a web address becomes a link.
    let source = provider
        .terms
        .as_ref()
        .filter(|terms| is_web_page(&terms.source))
        .map(|terms| {
            let params = json!({"name": name, "date": terms.checked_on});
            let text = messages.t("desktops.terms.source", &params);
            view! {
                <p class="cpb-muted">
                    <a href=terms.source.clone() target="_blank" rel="noopener noreferrer">{text}</a>
                </p>
            }
        });
    Some(view! { <div class="cpb-terms" role="note">{lines}{source}</div> })
}

/// Where to add the extension of `slug`, and what its provider's terms mean for the owner.
/// The best browser is chosen already: one that runs and
/// does not have it, then one that does not run. A value is `<worker>/<browser>`, and
/// `<worker>/` asks for a new browser there. Without `can_manage` only the terms are shown.
pub fn target(
    workers: &[WorkerDesktops],
    slug: &str,
    provider: &Provider,
    can_manage: bool,
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let mut options: Vec<(u8, String, String)> = Vec::new();
    for worker in workers {
        let Some(desktops) = &worker.desktops else {
            continue;
        };
        for desktop in desktops {
            // It is there already, and a second copy earns nothing.
            if desktop.extensions.iter().any(|e| e.slug == slug) {
                continue;
            }
            let rank = u8::from(desktop.status != InstanceStatus::Running);
            let params = json!({"name": desktop.name, "worker": worker.worker_name});
            options.push((
                rank,
                format!("{}/{}", worker.worker_id, desktop.id),
                messages.t("desktops.target.option", &params),
            ));
        }
        let params = json!({"worker": worker.worker_name});
        options.push((
            2,
            format!("{}/", worker.worker_id),
            messages.t("desktops.target.new", &params),
        ));
    }
    // Stable, so workers keep their order inside a rank.
    options.sort_by_key(|(rank, ..)| *rank);
    let options: Vec<_> = options
        .into_iter()
        .enumerate()
        .map(|(n, (_, value, text))| view! { <option value=value selected=n == 0>{text}</option> })
        .collect();
    view! {
        {provider_notice(slug, provider, messages)}
        {can_manage.then(|| view! {
            <label class="cpb-target">
                {messages.t("desktops.target.label", &Value::Null)}
                <select name="target">{options}</select>
            </label>
        })}
    }
}
