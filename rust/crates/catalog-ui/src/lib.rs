//! Provider browsing and selection for the web shell and desktop WebView.
//! The host owns routing, authorization and any later setup steps.
#![forbid(unsafe_code)]

mod model;

pub use model::{CatalogView, Provider, project, valid_slug};

use cashpilot_i18n::{Catalog, decimal, direction, format_message};
use leptos::prelude::*;
use model::CATEGORIES;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub const CSS: &str = include_str!("catalog.css");

// Both shells may ship a reduced message table. Keep the referenced subset
// of app/i18n/en.json so missing families never appear as raw keys.
static ENGLISH: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("en.json")).expect("catalog messages"));

fn message(messages: &Catalog<'_>, key: &str, params: &Value) -> String {
    if messages.lookup(key).is_some() {
        messages.t(key, params)
    } else {
        format_message("en", ENGLISH[key].as_str().unwrap_or(key), params)
    }
}

fn text(messages: &Catalog<'_>, key: &str) -> String {
    message(messages, key, &Value::Null)
}

// Follow pages-api's mount syntax. Never accept a scheme or authority.
fn mount(base: &str) -> &str {
    let path = base.trim().trim_end_matches('/');
    if path.len() <= 200
        && path.strip_prefix('/').is_some_and(|tail| {
            tail.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
            })
        })
    {
        path
    } else {
        ""
    }
}

fn category_label(messages: &Catalog<'_>, category: &str) -> String {
    text(messages, &format!("catalog.filter.{category}"))
}

struct SearchEntry {
    category: Option<&'static str>,
    terms: String,
}

impl SearchEntry {
    fn new(provider: &Provider, messages: &Catalog<'_>) -> Self {
        let category = provider.category;
        let label = category
            .map(|key| category_label(messages, key))
            .unwrap_or_default();
        let terms = format!(
            "{} {} {} {label}",
            provider.slug, provider.name, provider.description
        )
        .to_lowercase();
        Self { category, terms }
    }

    fn matches(&self, query: &str, category: &str) -> bool {
        (category.is_empty() || self.category == Some(category)) && self.terms.contains(query)
    }
}

fn card(
    provider: Provider,
    messages: &Catalog<'_>,
    base: &str,
    setup: bool,
    can_setup: bool,
) -> impl IntoView + use<> {
    let selectable = can_setup && !provider.manual_only;
    let category = provider.category.map(|key| category_label(messages, key));
    let grade = provider.grade.map(|grade| {
        message(
            messages,
            "onboarding.providers.grade",
            &json!({"grade": grade}),
        )
    });
    let deployed = provider
        .deployed
        .then(|| text(messages, "app.dep.deployed"));
    let external = provider
        .manual_only
        .then(|| text(messages, "app.status.external"));
    let warning = provider
        .third_party_image
        .then(|| text(messages, "app.cat.third_party_image"));
    let select = (setup && selectable).then(|| view! {
        <input type="checkbox" name="service" value=provider.slug.clone() checked=provider.selected/>
    });
    let add = (!setup && selectable).then(|| {
        let href = format!("{base}/setup?service={}", provider.slug);
        let label = message(
            messages,
            "app.cat.add_name",
            &json!({"name": provider.name}),
        );
        view! {
            <a class="cp-catalog-add" href=href aria-label=label>{text(messages, "app.cat.add")}</a>
        }
    });
    let description = (!provider.description.is_empty()).then(|| {
        view! {
            <p dir="auto">{provider.description}</p>
        }
    });
    let name = if let Some(input) = select {
        view! { <label>{input}<bdi>{provider.name}</bdi></label> }.into_any()
    } else {
        view! { <bdi>{provider.name}</bdi> }.into_any()
    };
    view! {
        <div class="cp-catalog-title">
            <h2>{name}</h2>
            {add}
        </div>
        <div class="cp-catalog-facts">
            {category.map(|value| view! { <span>{value}</span> })}
            {grade.map(|value| view! { <span>{value}</span> })}
            {deployed.map(|value| view! { <span class="cp-catalog-deployed">{value}</span> })}
            {external.map(|value| view! { <span>{value}</span> })}
            {warning.map(|value| view! { <span class="cp-catalog-warning">{value}</span> })}
        </div>
        {description}
    }
}

/// Render one main landmark. `base` is the host's root-relative mount prefix.
/// SSR hosts should round-trip GET parameters `q`, `category` and repeated
/// `service` via the envelope accepted by [project]. CSR filters in place.
/// Checked inputs remain in the form when a filter hides their card.
pub fn screen(
    data: &Value,
    messages: &Catalog<'_>,
    base: &str,
    setup: bool,
) -> impl IntoView + use<> {
    let CatalogView {
        providers,
        query,
        category,
        can_setup,
    } = project(data);
    let base = mount(base);
    let locale = messages.locale();
    let title = text(
        messages,
        if setup {
            "setup.heading"
        } else {
            "catalog.heading"
        },
    );
    let action = format!("{base}/{}", if setup { "setup" } else { "catalog" });
    let options = CATEGORIES
        .into_iter()
        .filter(|key| {
            category == Some(*key)
                || providers
                    .iter()
                    .any(|provider| provider.category == Some(*key))
        })
        .map(|key| {
            let selected = category == Some(key);
            view! {
                <option value=key selected=selected>{category_label(messages, key)}</option>
            }
        })
        .collect_view();

    let entries: Vec<_> = providers
        .iter()
        .map(|p| SearchEntry::new(p, messages))
        .collect();
    let (search, set_search) = signal(query.to_lowercase());
    let (kind, set_kind) = signal(category.unwrap_or_default().to_owned());
    let visible = Memo::new(move |_| {
        let query = search.get();
        let category = kind.get();
        entries
            .iter()
            .map(|entry| entry.matches(&query, &category))
            .collect::<Vec<_>>()
    });
    let cards = providers
        .into_iter()
        .enumerate()
        .map(|(index, provider)| {
            let slug = provider.slug.clone();
            view! {
                <li data-slug=slug hidden=move || visible.with(|rows| !rows[index])>
                    {card(provider, messages, base, setup, can_setup)}
                </li>
            }
        })
        .collect_view();

    let services = text(messages, "setup.step.services");
    let empty = text(messages, "app.cat.no_match");
    let status = move || {
        let count = visible.with(|rows| rows.iter().filter(|&&shown| shown).count());
        if count == 0 {
            empty.clone()
        } else {
            format!("{services} · {}", decimal(locale, count as f64, 0))
        }
    };
    let legend = (setup && can_setup).then(|| {
        view! {
            <legend>{text(messages, "setup.services.title")}</legend>
            <input type="hidden" name="picked" value="1"/>
        }
    });
    let submit = cfg!(any(feature = "ssr", feature = "hydrate")).then(|| {
        view! {
            <button type="submit">{text(messages, "catalog.search")}</button>
        }
    });
    view! {
        <main class="cp-catalog" lang=locale dir=direction(locale)>
            <h1>{title}</h1>
            <form method="get" action=action on:submit=move |event| event.prevent_default()>
                <div class="cp-catalog-filters" role="search">
                    <label>
                        {text(messages, "catalog.search")}
                        <input type="search" name="q" value=query
                            on:input=move |event| set_search.set(event_target_value(&event).trim().to_lowercase())/>
                    </label>
                    <label>
                        {text(messages, "app.detail.category")}
                        <select name="category" on:change=move |event| set_kind.set(event_target_value(&event))>
                            <option value="">{text(messages, "catalog.filter.all")}</option>
                            {options}
                        </select>
                    </label>
                    {submit}
                </div>
                <p class="cp-catalog-status" role="status" aria-atomic="true">{status}</p>
                <fieldset>
                    {legend}
                    <ul role="list">{cards}</ul>
                </fieldset>
            </form>
        </main>
    }
}
