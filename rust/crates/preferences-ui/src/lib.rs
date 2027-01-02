//! Read-only settings and cash-out history from host-supplied GET responses.
#![forbid(unsafe_code)]

use cashpilot_i18n::{Catalog, LANGUAGES, decimal, direction};
use chrono::NaiveDate;
use leptos::{either::Either, prelude::*};
use serde_json::Value;
use std::sync::LazyLock;

pub const CSS: &str = include_str!("screens.css");

// Some hosts only ship the dashboard catalog. Use the same English labels
// from app/i18n for keys omitted entirely from the supplied catalog.
static EN: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("en.json")).expect("preferences messages"));

fn label<'a>(messages: &'a Catalog<'_>, key: &str) -> &'a str {
    messages
        .lookup(key)
        .or_else(|| EN[key].as_str())
        .unwrap_or_default()
}

/// Render a preferences response or, when `payouts` is true, a payout list.
/// The two responses can also be supplied together as in fixtures/screens.json.
pub fn screen(data: &Value, messages: &Catalog<'_>, payouts: bool) -> impl IntoView + use<> {
    screen_with_import(data, messages, payouts, None)
}

/// The web settings page also has a local anchor for the import explanation.
pub fn screen_with_import(
    data: &Value,
    messages: &Catalog<'_>,
    payouts: bool,
    import: Option<(String, String)>,
) -> impl IntoView + use<> {
    let locale = messages.locale();
    let (heading, content) = if payouts {
        let history = data.get("payouts").unwrap_or(data);
        let confirmed = group(&history["confirmed"], messages, "payouts.state.recorded");
        let probable = group(
            &history["probable"],
            messages,
            "settings.notify.kind.payouts",
        );
        ("payouts.heading", Either::Left((confirmed, probable)))
    } else {
        let prefs = data.get("preferences").unwrap_or(data);
        ("settings.heading", Either::Right(settings(prefs, messages)))
    };
    view! {
        <main class="cp-preferences" lang=locale dir=direction(locale)>
            <h1>{label(messages, heading).to_owned()}</h1>
            {content}
            {import.map(|(heading, summary)| view! {
                <section id="set-import" aria-labelledby="h-import">
                    <h2 id="h-import">{heading}</h2>
                    <p>{summary}</p>
                </section>
            })}
        </main>
    }
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn categories(value: &Value, messages: &Catalog<'_>) -> Option<String> {
    // The store keeps an opaque string. Only decode the wizard's array of IDs.
    let ids = serde_json::from_str::<Vec<String>>(value.as_str()?).ok()?;
    if ids.is_empty() {
        return Some(label(messages, "app.cat.none_listed").to_owned());
    }
    let names: Vec<_> = ids
        .iter()
        .map(|id| {
            let key = match id.as_str() {
                "bandwidth" => "setup.category.bandwidth",
                "compute" => "setup.category.compute",
                "depin" => "setup.category.depin",
                "mining" => "setup.category.mining",
                "sensors" => "setup.category.sensors",
                "storage" => "setup.category.storage",
                _ => "app.status.unknown",
            };
            label(messages, key)
        })
        .collect();
    if messages.lookup("i18n.list_and").is_some() && messages.lookup("i18n.list_sep").is_some() {
        Some(messages.join_and(&names))
    } else {
        Some(Catalog::web("en", &EN, &Value::Null).join_and(&names))
    }
}

fn settings(data: &Value, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let t = |key: &str| label(messages, key).to_owned();
    let language = match data.get("language") {
        Some(Value::Null) => Some(t("lang.auto")),
        Some(Value::String(code)) => LANGUAGES
            .iter()
            .find(|(id, _)| *id == code.as_str())
            .map(|(_, name)| name.to_string()),
        _ => None,
    };
    let theme = match data.get("theme") {
        Some(Value::Null) => Some(t("app.env.default")),
        Some(value) => text(value)
            .filter(|id| matches!(*id, "classic" | "dark" | "light" | "sunrise" | "warm"))
            .map(str::to_owned),
        None => None,
    };
    let mode = text(&data["setup_mode"])
        .filter(|id| matches!(*id, "fresh" | "monitoring" | "mixed"))
        .map(str::to_owned);
    // GET returns a boolean for defaults and a SQLite integer for stored rows.
    let flag = &data["setup_completed"];
    let status = match (flag.as_bool(), flag.as_i64()) {
        (Some(true), _) | (_, Some(1)) => t("onboarding.step.done"),
        (Some(false), _) | (_, Some(0)) => t("app.coll.incomplete"),
        _ => t("app.status.unknown"),
    };
    let fields = [
        ("lang.label", language),
        ("base.theme", theme),
        (
            "activity.raw.time",
            text(&data["timezone"]).map(str::to_owned),
        ),
        ("setup.step.setup", mode),
        ("app.col.status", Some(status)),
        (
            "setup.step.categories",
            categories(&data["selected_categories"], messages),
        ),
    ];
    let entries = fields
        .into_iter()
        .map(|(label, value)| {
            let value = value.unwrap_or_else(|| t("app.status.unknown"));
            view! { <div><dt>{t(label)}</dt><dd><bdi>{value}</bdi></dd></div> }
        })
        .collect_view();
    view! { <dl>{entries}</dl> }
}

fn day(timestamp: &Value) -> Option<String> {
    // Manual entries use noon UTC. Keep the recorded calendar day everywhere.
    let date = timestamp.as_str()?.split([' ', 'T']).next()?;
    let parsed = date.parse::<NaiveDate>().ok()?;
    (date.len() == 10 && parsed.to_string() == date && !date.starts_with("0000"))
        .then(|| date.to_owned())
}

fn amount(value: &Value, currency: Option<&str>, locale: &str) -> Option<String> {
    let number = value.as_f64()?;
    if let Some(code) = currency.filter(|code| cashpilot_pricing::is_iso4217_fiat(code)) {
        let formatted = cashpilot_pricing::format_native_fiat(number, code);
        let localized = if decimal(locale, 0.0, 1).contains(',') {
            formatted.replace('.', ",")
        } else {
            formatted
        };
        return Some(localized);
    }
    let digits = number
        .to_string()
        .split_once('.')
        .map_or(0, |(_, frac)| frac.len());
    Some(decimal(locale, number, digits.max(2)))
}

fn row(item: &Value, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let unknown = label(messages, "app.status.unknown");
    let platform = text(&item["platform"]).unwrap_or(unknown).to_owned();
    let method = text(&item["method"]).map(|s| view! { <small><bdi>{s.to_owned()}</bdi></small> });
    let date = match day(&item["detected_at"]) {
        Some(day) => {
            let datetime = day.clone();
            Either::Left(view! { <time datetime=datetime dir="ltr">{day}</time> })
        }
        None => Either::Right(unknown.to_owned()),
    };
    let currency_raw = text(&item["currency"]);
    let number = amount(&item["amount"], currency_raw, messages.locale())
        .unwrap_or_else(|| unknown.to_owned());
    let currency = currency_raw.unwrap_or(unknown).to_owned();
    view! {
        <tr>
            <th scope="row"><bdi>{platform}</bdi>{method}</th>
            <td>{date}</td>
            <td class="cp-native"><bdi dir="ltr">{format!("{number} {currency}")}</bdi></td>
        </tr>
    }
}

fn group(items: &Value, messages: &Catalog<'_>, key: &str) -> impl IntoView + use<> {
    let t = |key: &str| label(messages, key).to_owned();
    let title = t(key);
    let list = items.as_array();
    let count = list.map(|items| view! { <span>{items.len()}</span> });
    let body = match list {
        Some(items) if !items.is_empty() => {
            let rows = items.iter().map(|item| row(item, messages)).collect_view();
            Either::Left(view! {
                <table aria-label=title.clone()>
                    <thead>
                        <tr>
                            <th scope="col">{t("payouts.col.service")}</th>
                            <th scope="col">{t("fleet.updates.col.when")}</th>
                            <th scope="col" class="cp-native">{t("app.cashout.amount")}</th>
                        </tr>
                    </thead>
                    <tbody>{rows}</tbody>
                </table>
            })
        }
        _ => {
            let message = if list.is_some() {
                t("app.cat.none_listed")
            } else {
                t("app.cashout.load_failed")
            };
            Either::Right(view! { <p>{message}</p> })
        }
    };
    view! { <section><h2>{title}" "{count}</h2>{body}</section> }
}
