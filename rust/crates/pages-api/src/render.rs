use crate::{
    navigation::{Page, Role},
    providers::{Provider, providers},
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

static THEMES: LazyLock<Value> = LazyLock::new(read_themes);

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

pub(super) fn messages(code: &str) -> Catalog<'static> {
    Catalog::web(code, table(SOURCE), table(code))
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

fn shortcut(page: Page) -> &'static str {
    match page {
        Page::Dashboard => "d",
        Page::Fleet => "f",
        Page::Catalog => "c",
        Page::Payouts => "p",
        Page::Activity => "n",
        Page::Settings => "s",
        Page::Setup => "a",
        Page::Import | Page::Onboarding => unreachable!("not a navigation link"),
    }
}

fn header_view(
    active: Page,
    role: Role,
    base: &str,
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let nav = role.navigation();
    let tabs = nav
        .tabs
        .iter()
        .map(|&page| {
            let class = if page == active {
                "sidebar-link active"
            } else {
                "sidebar-link"
            };
            view! {
                <a href=format!("{base}{}", page.path()) class=class data-key=shortcut(page)
                    aria-current=(page == active).then_some("page")>
                    {text(messages, &format!("base.nav.{}", id(page)))}
                </a>
            }
        })
        .collect_view();
    let add = nav.add_service.map(|page| {
        let label = text(messages, "base.add_service");
        let accessible = label.clone();
        let class = if page == active {
            "btn btn-primary btn-sm topbar-add active"
        } else {
            "btn btn-primary btn-sm topbar-add"
        };
        view! {
            <a href=format!("{base}{}", page.path()) class=class data-key=shortcut(page)
                aria-label=accessible aria-current=(page == active).then_some("page")>
                <span aria-hidden="true">"+"</span><span class="topbar-add-label">{label}</span>
            </a>
        }
    });
    let badge = match role {
        Role::Owner => Some("owner"),
        Role::Writer => Some("writer"),
        Role::Viewer => Some("viewer"),
        Role::Reader => Some("reader"),
        Role::Other => None,
    }.map(|name| view! {
        <span class=format!("badge badge-{name}")>{text(messages, &format!("base.role.{name}"))}</span>
    });
    view! {
        <header class="topbar">
            <a href=format!("{base}/") class="topbar-brand" aria-label=text(messages, "base.home")>"CashPilot"</a>
            <nav class="topnav" aria-label=text(messages, "base.nav.aria")>{tabs}</nav>
            <div class="topbar-right">{add}{badge}</div>
        </header>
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

fn content(
    page: Page,
    base: &str,
    messages: &Catalog<'_>,
    data: &Value,
    providers: Option<Vec<Provider>>,
) -> impl IntoView + use<> {
    match page {
        Page::Onboarding => {
            return onboarding(base, messages, providers.unwrap_or_default()).into_any();
        }
        Page::Catalog | Page::Setup => {
            return cashpilot_catalog_ui::screen(data, messages, base, page == Page::Setup)
                .into_any();
        }
        Page::Fleet | Page::Activity => {
            return cashpilot_fleet_ui::screen(data, messages, page == Page::Activity).into_any();
        }
        Page::Payouts => return cashpilot_preferences_ui::screen(data, messages, true).into_any(),
        Page::Dashboard => {
            if let Ok(snapshot) = serde_json::from_value::<Data>(data.clone()) {
                let (snapshot, labels) = project(&snapshot, messages);
                return view! { <Dashboard snapshot=snapshot labels=labels/> }.into_any();
            }
        }
        Page::Settings => {
            let import = (
                text(messages, "settings.index.import"),
                text(messages, "settings.import.sum"),
            );
            return cashpilot_preferences_ui::screen_with_import(
                data,
                messages,
                false,
                Some(import),
            )
            .into_any();
        }
        Page::Import => unreachable!("redirect handled by the host"),
    }
    view! {
        <main class="page-content">
            <h1 class="page-title">{text(messages, &format!("{}.heading", id(page)))}</h1>
        </main>
    }
    .into_any()
}

pub(super) fn document(
    page: Page,
    role: Role,
    base: &str,
    theme: &'static str,
    messages: &Catalog<'_>,
    data: &Value,
) -> std::io::Result<String> {
    // A provider list that cannot be read is a server error, never a panic.
    let rows = match page {
        Page::Onboarding => Some(providers(messages.locale())?),
        _ => None,
    };
    Ok(Owner::new().with(|| {
        let first_run = page == Page::Onboarding;
        let bar = (!first_run).then(|| header_view(page, role, base, messages));
        let body = content(page, base, messages, data, rows);
        let title = text(messages, &format!("{}.title", id(page)));
        let lang = messages.locale();
        let css = match page {
            Page::Dashboard => Some(DASHBOARD_CSS),
            Page::Fleet | Page::Activity => Some(cashpilot_fleet_ui::CSS),
            Page::Catalog | Page::Setup => Some(cashpilot_catalog_ui::CSS),
            Page::Settings | Page::Payouts => Some(cashpilot_preferences_ui::CSS),
            _ => None,
        }
        .map(|styles| view! { <style>{styles}</style> });
        let html = view! {
            <html lang=lang dir=direction(lang) data-theme=theme data-theme-fallback=first_run>
                <head>
                    <meta charset="utf-8"/>
                    <meta name="cp-base" content=base.to_owned()/>
                    <meta name="viewport" content="width=device-width, initial-scale=1"/>
                    <title>{title}</title>
                    <link rel="stylesheet" href=format!("{base}/static/css/style.css")/>
                    {css}
                </head>
                <body data-page=id(page)>
                    <div class="main-content">{bar}{body}</div>
                </body>
            </html>
        }
        .to_html();
        format!("<!doctype html>{html}")
    }))
}
