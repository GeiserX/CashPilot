use crate::{
    layout::Layout,
    navigation::Page,
    providers::{Provider, providers},
};
use axum::{
    http::StatusCode,
    response::{Html, IntoResponse, Response},
};
use cashpilot_dashboard::{Dashboard as Data, view::project};
use cashpilot_i18n::{Catalog, LANGUAGES, SOURCE, direction};
use cashpilot_ui::{DASHBOARD_CSS, Dashboard};
use leptos::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    sync::{LazyLock, OnceLock},
};

static RESOURCES: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Read page text, themes and languages from another server checkout's `app`
/// folder. A replay tool calls this once, before its first request, so pages
/// render from the same files as the Python app it is compared with. The
/// server never calls it and keeps the compile-time bundled files. Returns
/// false when the folder was already chosen.
pub fn use_page_resources(app: std::path::PathBuf) -> bool {
    RESOURCES.set(app).is_ok()
}

fn read_themes() -> Value {
    let raw = match RESOURCES.get() {
        Some(app) => fs::read(app.join("themes.json")).expect("read override themes.json"),
        None => cashpilot_bundled_assets::themes_json().to_vec(),
    };
    serde_json::from_slice(&raw).expect("parse themes.json")
}

fn read_locale(code: &str) -> Value {
    let raw = match RESOURCES.get() {
        Some(app) => fs::read(app.join(format!("i18n/{code}.json"))).expect("read override locale"),
        None => cashpilot_bundled_assets::locale_json(code)
            .expect("missing bundled locale")
            .to_vec(),
    };
    serde_json::from_slice(&raw).expect("parse locale json")
}

pub(super) static THEMES: LazyLock<Value> = LazyLock::new(read_themes);

pub(super) fn theme(saved: Option<&str>) -> &'static str {
    THEMES["themes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .find(|&id| Some(id) == saved)
        .unwrap_or_else(|| THEMES["default"].as_str().unwrap())
}

static TABLES: LazyLock<HashMap<&'static str, OnceLock<Value>>> = LazyLock::new(|| {
    LANGUAGES
        .into_iter()
        .map(|(code, _)| (code, OnceLock::new()))
        .collect()
});

pub(super) fn installed(code: &str) -> bool {
    if !TABLES.contains_key(code) {
        return false;
    }
    match RESOURCES.get() {
        Some(app) => app.join(format!("i18n/{code}.json")).is_file(),
        None => cashpilot_bundled_assets::locale_json(code).is_some(),
    }
}

fn table(code: &str) -> &'static Value {
    TABLES[code].get_or_init(|| read_locale(code))
}

// Verifying the translation source stamps is independent of the request.
pub(super) fn messages(code: &str) -> &'static Catalog<'static> {
    static CATALOGS: LazyLock<HashMap<&str, OnceLock<Catalog<'static>>>> = LazyLock::new(|| {
        LANGUAGES
            .into_iter()
            .map(|(code, _)| (code, OnceLock::new()))
            .collect()
    });
    CATALOGS[code].get_or_init(|| Catalog::web(code, table(SOURCE), table(code)))
}

fn text(messages: &Catalog<'_>, key: &str) -> String {
    messages.t(key, &Value::Null)
}

fn id(page: Page) -> &'static str {
    if page == Page::Dashboard {
        "dashboard"
    } else {
        &page.path()[1..]
    }
}

fn onboarding(
    base: &str,
    messages: &Catalog<'_>,
    providers: Vec<Provider>,
) -> impl IntoView + use<> {
    let rows = providers
        .into_iter()
        .map(|p| {
            let grade = (!p.grade.is_empty())
                .then(|| messages.t("onboarding.providers.grade", &json!({"grade": p.grade})));
            let bonus = (!p.bonus.is_empty())
                .then(|| messages.t("onboarding.providers.bonus", &json!({"bonus": p.bonus})));
            // As app/templates/onboarding.html on main: the code as text to type, and a copy button.
            let code = (!p.code_entry.is_empty()).then(|| {
                let params = json!({"name": p.name, "code": p.code_entry});
                let label = messages.t("app.ref.copy_label", &params);
                view! {
                    <div class="onboarding-provider-code">
                        <span inner_html=messages.t("app.ref.type_code_html", &params)></span>
                        <button type="button" class="btn btn-ghost btn-sm" data-action="copyReferralCode"
                            data-a1="event" data-code=p.code_entry.clone() aria-label=label.clone() title=label>
                            {text(messages, "app.ref.copy")}
                        </button>
                        <span role="status"></span>
                    </div>
                }
            });
            view! {
                <li class="onboarding-provider-row" data-slug=p.slug>
                    <div class="onboarding-provider-info">
                        <span class="onboarding-provider-name">{p.name}</span>
                        {grade.map(|g| view! { <span class="badge badge-running">{g}</span> })}
                        <span class="badge badge-category">{p.category}</span>
                        {bonus.map(|b| view! { <div class="onboarding-provider-bonus">{b}</div> })}
                        {code}
                    </div>
                    <a href=p.signup_url target="_blank" rel="noopener noreferrer">
                        {text(messages, "onboarding.providers.signup")}
                    </a>
                </li>
            }
        })
        .collect_view();
    view! {
        <main>
            <h1>{text(messages, "onboarding.welcome.title")}</h1>
            <p>{text(messages, "onboarding.welcome.lede")}</p>
            <h2>{text(messages, "onboarding.providers.title")}</h2>
            <p>{text(messages, "onboarding.providers.lede")}</p>
            <ul class="onboarding-providers">{rows}</ul>
            <p>{text(messages, "onboarding.providers.disclosure")}</p>
            <a href=format!("{base}/setup")>{text(messages, "onboarding.done.add")}</a>
        </main>
    }
}

pub(super) fn first_run(base: &str, lang: &'static str) -> Response {
    let Ok(rows) = providers(lang) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
    };
    let messages = messages(lang);
    let html = Owner::new().with(|| {
        let body = onboarding(base, messages, rows);
        let title = text(messages, "onboarding.title");
        view! {
            <html lang=lang dir=direction(lang) data-theme=theme(None) data-theme-fallback=true>
                <head>
                    <meta charset="utf-8"/>
                    <meta name="cp-base" content=base.to_owned()/>
                    <meta name="viewport" content="width=device-width, initial-scale=1"/>
                    <title>{title}</title>
                    <link rel="stylesheet" href=format!("{base}/static/css/style.css")/>
                </head>
                <body data-page="onboarding">
                    <div class="main-content">{body}</div>
                </body>
            </html>
        }
        .to_html()
    });
    Html(format!("<!doctype html>{html}")).into_response()
}

// The live pages hydrate their own data via the 3.x JavaScript clients.
pub(super) fn interactive(page: Page, layout: &Layout<'_>) -> Response {
    layout.page(&format!("{}.html", id(page)))
}

// The standalone replay host can supply a precomputed Leptos snapshot.
pub(super) fn document(page: Page, layout: &Layout<'_>, data: &Value) -> Response {
    let catalog = messages(layout.locale);
    if page == Page::Dashboard {
        let Ok(snapshot) = serde_json::from_value::<Data>(data.clone()) else {
            return interactive(page, layout);
        };
        let (snapshot, labels) = project(&snapshot, catalog);
        let panel =
            Owner::new().with(|| view! { <Dashboard snapshot=snapshot labels=labels/> }.to_html());
        return layout.panel(
            "dashboard",
            text(catalog, "dashboard.title"),
            DASHBOARD_CSS,
            panel,
        );
    }
    let (panel, css) = Owner::new().with(|| match page {
        Page::Catalog | Page::Setup => (
            cashpilot_catalog_ui::screen(data, catalog, layout.base, page == Page::Setup).to_html(),
            cashpilot_catalog_ui::CSS,
        ),
        Page::Fleet | Page::Activity => (
            cashpilot_fleet_ui::screen(data, catalog, page == Page::Activity).to_html(),
            cashpilot_fleet_ui::CSS,
        ),
        Page::Payouts => (
            cashpilot_preferences_ui::screen(data, catalog, true).to_html(),
            cashpilot_preferences_ui::CSS,
        ),
        Page::Settings => {
            let import = (
                text(catalog, "settings.index.import"),
                text(catalog, "settings.import.sum"),
            );
            (
                cashpilot_preferences_ui::screen_with_import(data, catalog, false, Some(import))
                    .to_html(),
                cashpilot_preferences_ui::CSS,
            )
        }
        Page::Dashboard | Page::Import | Page::Onboarding => unreachable!("handled by the host"),
    });
    layout.panel(
        id(page),
        text(catalog, &format!("{}.title", id(page))),
        css,
        panel,
    )
}
