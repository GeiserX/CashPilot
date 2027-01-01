//! The browsers page, the viewer page and the list to pick a browser from. They only draw: a
//! button carries its action in `data-action`, and the host's script sends it.
#![forbid(unsafe_code)]

use cashpilot_desktop_instances::{
    AuthState, CheckId, CheckOutcome, DesktopInstance, ExtensionState, InstanceStatus, Provider,
    Route, SecurityPosture, SecurityScorecard,
};
use cashpilot_i18n::{Catalog, direction, format_message};
use chrono::DateTime;
use leptos::prelude::*;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub const CSS: &str = include_str!("desktops.css");

// The English texts, for a host whose catalog does not have them yet.
static EN: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("en.json")).expect("desktops messages"));

/// One worker and what it answered.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkerDesktops {
    pub worker_id: i64,
    pub worker_name: String,
    /// `None` when the worker did not answer.
    pub desktops: Option<Vec<DesktopInstance>>,
}

fn label(messages: &Catalog<'_>, key: &str, params: Value) -> String {
    if messages.lookup(key).is_some() {
        messages.t(key, &params)
    } else {
        format_message("en", EN[key].as_str().unwrap_or(key), &params)
    }
}

fn date(unix: i64) -> String {
    DateTime::from_timestamp(unix, 0)
        .map(|at| at.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_default()
}

/// Every browser of every worker.
pub fn screen(workers: &[WorkerDesktops], messages: &Catalog<'_>) -> impl IntoView + use<> {
    let t = |key: &str| label(messages, key, Value::Null);
    let many = workers.len() > 1;
    let silent: Vec<_> = workers
        .iter()
        .filter(|worker| worker.desktops.is_none())
        .map(|worker| {
            let params = json!({"worker": worker.worker_name});
            view! { <p class="cpb-warning" role="status">{label(messages, "desktops.unreachable", params)}</p> }
        })
        .collect();
    let cards: Vec<_> = workers
        .iter()
        .flat_map(|worker| {
            let place = many.then_some(worker.worker_name.as_str());
            worker
                .desktops
                .iter()
                .flatten()
                .map(move |desktop| card(worker.worker_id, place, desktop, messages))
        })
        .collect();
    let empty =
        (cards.is_empty() && silent.is_empty()).then(|| view! { <p>{t("desktops.empty")}</p> });
    let locale = messages.locale();
    view! {
        <main class="cp-browsers" lang=locale dir=direction(locale)>
            <header>
                <h1>{t("desktops.heading")}</h1>
                <button type="button" class="btn btn-primary" data-action="add">{t("desktops.add")}</button>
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
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let t = |key: &str| label(messages, key, Value::Null);
    let status = match desktop.status {
        InstanceStatus::Stopped => "stopped",
        InstanceStatus::Starting => "starting",
        InstanceStatus::Running => "running",
        InstanceStatus::Held => "held",
        InstanceStatus::Error => "error",
    };
    let running = desktop.status == InstanceStatus::Running;
    let up = running || desktop.status == InstanceStatus::Starting;
    let route = match desktop.route {
        Route::Fenced => t("desktops.route.fenced"),
        Route::Proxy { proxy_id } => {
            label(messages, "desktops.route.proxy", json!({"id": proxy_id}))
        }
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
        .map(|card| shield(card, messages));
    let (toggle, toggle_text) = if up {
        ("stop", t("desktops.stop"))
    } else {
        ("start", t("desktops.start"))
    };
    view! {
        <article data-worker-id=worker_id data-desktop-id=desktop.id.to_string() aria-label=desktop.name.clone()>
            <header>
                <h2 dir="auto">{desktop.name.clone()}</h2>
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
            <div class="cpb-actions">
                {running.then(|| view! {
                    <button type="button" class="btn btn-primary" data-action="view">{t("desktops.view")}</button>
                })}
                <button type="button" class="btn" data-action=toggle>{toggle_text}</button>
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
        </article>
    }
}

fn sign_in(extension: &ExtensionState, messages: &Catalog<'_>) -> (&'static str, String) {
    let state = match (extension.installed, extension.auth) {
        (Some(false), _) => "not_installed",
        (_, AuthState::LoggedIn) => "logged_in",
        (_, AuthState::Expired) => "expired",
        (_, AuthState::LoggedOut) => "logged_out",
        (_, AuthState::Unknown) => "unknown",
    };
    let mut text = label(messages, &format!("desktops.auth.{state}"), Value::Null);
    if let (AuthState::LoggedIn, Some(at)) = (extension.auth, extension.expires_at)
        && state == "logged_in"
    {
        let until = label(messages, "desktops.auth.until", json!({"date": date(at)}));
        text = format!("{text}, {until}");
    }
    (state, text)
}

fn shield(card: &SecurityScorecard, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let t = |key: &str| label(messages, key, Value::Null);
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
            };
            let outcome = match check.outcome {
                CheckOutcome::Pass => "pass",
                CheckOutcome::Unverified => "unverified",
                CheckOutcome::Degraded => "degraded",
                CheckOutcome::Unfenced => "unfenced",
            };
            view! {
                <dt>{t(&format!("desktops.check.{name}"))}</dt>
                <dd title=check.detail.clone() data-state=outcome>
                    {t(&format!("desktops.outcome.{outcome}"))}
                </dd>
            }
        })
        .collect();
    let proof = serde_json::to_string_pretty(card).unwrap_or_default();
    let checked = label(
        messages,
        "desktops.checked_at",
        json!({"date": date(card.checked_at)}),
    );
    view! {
        <details class="cpb-shield" data-state=posture>
            <summary>{t(&format!("desktops.posture.{posture}"))}</summary>
            <dl>{rows}</dl>
            <p class="cpb-muted">{checked}</p>
            <button type="button" class="btn" data-action="verify">{t("desktops.verify")}</button>
            <button type="button" class="btn" data-action="copy-proof" data-proof=proof>
                {t("desktops.copy_proof")}
            </button>
        </details>
    }
}

/// The page around noVNC. The host's script draws the screen into `#cpb-screen`.
pub fn viewer(
    worker_id: i64,
    desktop: &DesktopInstance,
    back: &str,
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let locale = messages.locale();
    let name = label(
        messages,
        "desktops.viewer.label",
        json!({"name": desktop.name}),
    );
    view! {
        <main class="cp-browsers cpb-viewer" lang=locale dir=direction(locale)>
            <header>
                <a href=back.to_owned()>{label(messages, "desktops.viewer.back", Value::Null)}</a>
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
            provider.one_per_household,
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
        let text = label(messages, key, json!({"name": name}));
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
        .filter(|terms| terms.source.starts_with("https://"))
        .map(|terms| {
            let params = json!({"name": name, "date": terms.checked_on});
            let text = label(messages, "desktops.terms.source", params);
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
/// `<worker>/` asks for a new browser there.
pub fn target(
    workers: &[WorkerDesktops],
    slug: &str,
    provider: &Provider,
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
                label(messages, "desktops.target.option", params),
            ));
        }
        let params = json!({"worker": worker.worker_name});
        options.push((
            2,
            format!("{}/", worker.worker_id),
            label(messages, "desktops.target.new", params),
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
        <label class="cpb-target">
            {label(messages, "desktops.target.label", Value::Null)}
            <select name="target">{options}</select>
        </label>
    }
}
