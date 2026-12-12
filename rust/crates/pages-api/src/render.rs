use crate::{
    navigation::{Page, Role},
    providers::providers,
};
use cashpilot_catalog_api::shipped_services;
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

// Reuse the server checkout layout supported by catalog-api. The only file
// names come from the language registry and the built-in theme specification.
fn resource(name: &str) -> std::path::PathBuf {
    shipped_services().parent().unwrap().join("app").join(name)
}

fn read_json(name: &str) -> Value {
    serde_json::from_slice(&fs::read(resource(name)).expect("read shipped page resource"))
        .expect("parse shipped page resource")
}

static THEMES: LazyLock<Value> = LazyLock::new(|| read_json("themes.json"));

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
    TABLES.contains_key(code) && resource(&format!("i18n/{code}.json")).is_file()
}

fn table(code: &str) -> &'static Value {
    TABLES[code].get_or_init(|| {
        let mut table = read_json(&format!("i18n/{code}.json"));
        table.as_object_mut().unwrap().retain(|key, _| {
            key.ends_with(".heading")
                || key.ends_with(".title")
                || key.starts_with("base.nav.")
                || key.starts_with("base.role.")
                || key.starts_with("onboarding.providers.")
                || key.starts_with("app.status.")
                || key.starts_with("app.col.")
                || matches!(
                    key.as_str(),
                    "api.not_authenticated"
                        | "api.owner_access_required"
                        | "base.home"
                        | "base.add_service"
                        | "settings.index.import"
                        | "settings.import.sum"
                        | "onboarding.welcome.lede"
                        | "onboarding.done.add"
                        | "dashboard.money.balance"
                        | "dashboard.money.no_readings"
                        | "app.coll.incomplete"
                        | "app.row.no_reading"
                        | "app.services.empty_title"
                )
        });
        table
    })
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

fn onboarding(base: &str, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let rows = providers(messages.locale())
        .into_iter()
        .map(|p| {
            let grade = (!p.grade.is_empty())
                .then(|| messages.t("onboarding.providers.grade", &json!({"grade": p.grade})));
            let bonus = (!p.bonus.is_empty())
                .then(|| messages.t("onboarding.providers.bonus", &json!({"bonus": p.bonus})));
            let code = (!p.code_entry.is_empty())
                .then(|| messages.t("onboarding.providers.code", &json!({"code": p.code_entry})));
            view! {
                <li class="onboarding-provider-row" data-slug=p.slug>
                    <div class="onboarding-provider-info">
                        <span class="onboarding-provider-name">{p.name}</span>
                        {grade.map(|g| view! { <span class="badge badge-running">{g}</span> })}
                        <span class="badge badge-category">{p.category}</span>
                        {bonus.map(|b| view! { <div class="onboarding-provider-bonus">{b}</div> })}
                        {code.map(|c| view! { <div class="onboarding-provider-code">{c}</div> })}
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
    dashboard: &Value,
) -> impl IntoView + use<> {
    if page == Page::Onboarding {
        return onboarding(base, messages).into_any();
    }
    if page == Page::Dashboard
        && let Ok(data) = serde_json::from_value::<Data>(dashboard.clone())
    {
        let (snapshot, labels) = project(&data, messages);
        return view! { <Dashboard snapshot=snapshot labels=labels/> }.into_any();
    }
    let import = (page == Page::Settings).then(|| {
        view! {
            <section id="set-import" aria-labelledby="h-import">
                <h2 id="h-import">{text(messages, "settings.index.import")}</h2>
                <p>{text(messages, "settings.import.sum")}</p>
            </section>
        }
    });
    view! {
        <main class="page-content">
            <h1 class="page-title">{text(messages, &format!("{}.heading", id(page)))}</h1>
            {import}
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
    dashboard: &Value,
) -> String {
    Owner::new().with(|| {
        let first_run = page == Page::Onboarding;
        let bar = (!first_run).then(|| header_view(page, role, base, messages));
        let body = content(page, base, messages, dashboard);
        let title = text(messages, &format!("{}.title", id(page)));
        let lang = messages.locale();
        let css = (page == Page::Dashboard).then(|| view! { <style>{DASHBOARD_CSS}</style> });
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
    })
}
