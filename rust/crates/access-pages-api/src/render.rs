use crate::Page;
use cashpilot_catalog_api::shipped_services;
use cashpilot_i18n::{Catalog, LANGUAGES, SOURCE, direction, resolve_available};
use leptos::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    sync::{LazyLock, OnceLock},
};

static TABLES: LazyLock<HashMap<&'static str, OnceLock<Value>>> = LazyLock::new(|| {
    LANGUAGES
        .into_iter()
        .map(|(code, _)| (code, OnceLock::new()))
        .collect()
});

fn table(code: &str) -> &'static Value {
    TABLES[code].get_or_init(|| {
        let file = shipped_services()
            .parent()
            .unwrap()
            .join(format!("app/i18n/{code}.json"));
        let mut data: Value = fs::read(file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if let Some(map) = data.as_object_mut() {
            map.retain(|key, _| {
                key.starts_with("auth.")
                    || key.starts_with("api.first_run_setup_")
                    || matches!(
                        key.as_str(),
                        "api.not_authenticated" | "lang.label" | "lang.auto"
                    )
            });
        }
        data
    })
}

pub(super) fn messages(language: Option<&str>) -> Catalog<'static> {
    let code = resolve_available(None, None, language, |code| table(code).is_object());
    Catalog::web(code, table(SOURCE), table(code))
}

fn field(
    id: &'static str,
    label: String,
    kind: &'static str,
    placeholder: Option<String>,
) -> impl IntoView {
    view! {
        <div class="form-group">
            <label class="form-label" for=id>{label}</label>
            <input class="form-input" id=id name=id type=kind placeholder=placeholder
                disabled required autocomplete="off"/>
        </div>
    }
}

struct Heading {
    title: &'static str,
    subtitle: &'static str,
}

fn heading(page: Page, has_error: bool) -> Heading {
    match page {
        Page::Login => Heading {
            title: "auth.login.title",
            subtitle: "auth.login.subtitle",
        },
        Page::FirstOwner | Page::OwnerConflict => Heading {
            title: "auth.register.first.title",
            subtitle: "auth.register.first.subtitle",
        },
        Page::AddUser => Heading {
            title: "auth.register.add.title",
            subtitle: if has_error {
                "auth.register.add.subtitle_short"
            } else {
                "auth.register.add.subtitle"
            },
        },
    }
}

pub(super) fn document(
    page: Page,
    base: &str,
    messages: &Catalog<'_>,
    error: Option<&str>,
) -> String {
    Owner::new().with(|| {
        let t = |key: &str| messages.t(key, &Value::Null);
        let lang = messages.locale();
        let login = page == Page::Login;
        let first = page == Page::FirstOwner;
        let Heading { title, subtitle } = heading(page, error.is_some());
        let button = t(if login { title } else { "auth.register.button" });
        let action = if login { "/login" } else { "/register" };
        let options = LANGUAGES.into_iter().map(|(code, name)| view! {
            <option value=code lang=code dir=direction(code)>{name}</option>
        }).collect_view();
        let alert = error.map(|key| view! { <div class="auth-error" role="alert">{t(key)}</div> });
        let note = first.then(|| view! { <div class="gate-note">{t("auth.first_owner")}</div> });
        let setup = first.then(|| field("setup_token", t("auth.setup_token"), "text", Some(t("auth.setup_token.ph"))));
        let confirm = (!login).then(|| field("password_confirm", t("auth.password_confirm"), "password", None));
        // Only the shipped, source-checked translation supplies markup.
        let sign_in = (!login && !first).then(|| {
            let link = messages.t("auth.have_account_html", &json!({"base":base}));
            view! { <p class="gate-foot-note" inner_html=link></p> }
        });
        let recovery = login.then(|| view! { <p class="gate-foot-note">{t("auth.forgot")}</p> });
        let html = view! {
            <html lang=lang dir=direction(lang) data-theme="classic" data-theme-fallback=true>
                <head>
                    <meta charset="utf-8"/>
                    <meta name="cp-base" content=base.to_owned()/>
                    <meta name="viewport" content="width=device-width, initial-scale=1"/>
                    <meta name="color-scheme" content="dark light"/>
                    <title>{format!("{} - CashPilot", t(title))}</title>
                    <link rel="icon" type="image/svg+xml" href=format!("{base}/static/favicon.svg")/>
                    <link rel="stylesheet" href=format!("{base}/static/css/style.css")/>
                </head>
                <body class="gate">
                    <header class="gate-bar">
                        <span class="topbar-brand">"CashPilot"</span>
                        <label class="lang-picker">
                            <span class="lang-picker-title">{t("lang.label")}</span>
                            <select class="form-input lang-picker-select" disabled>
                                <option value="auto" selected>{t("lang.auto")}</option>
                                {options}
                            </select>
                        </label>
                    </header>
                    <main class="gate-main">
                        <div class="gate-panel">
                            <h1 class="gate-title">{button.clone()}</h1>
                            <p class="gate-lede">{t(subtitle)}</p>
                            {alert}
                            {note}
                            <form method="POST" action=format!("{base}{action}") autocomplete="off">
                                {setup}
                                {field("username", t("auth.username"), "text", None)}
                                {field("password", t("auth.password"), "password", None)}
                                {confirm}
                                <button type="submit" class="btn btn-primary btn-lg gate-submit" disabled>{button}</button>
                            </form>
                            {recovery}
                            {sign_in}
                        </div>
                    </main>
                </body>
            </html>
        }.to_html();
        format!("<!doctype html>{html}")
    })
}
