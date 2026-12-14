// Leptos resolves the nested desktop panels in the native SSR tests.
#![recursion_limit = "256"]

//! Offline dashboard shell. Only the desktop CSR build uses WebView IPC.
pub mod demo;

#[cfg(any(feature = "ssr", all(target_arch = "wasm32", feature = "desktop")))]
mod catalog;

#[cfg(all(target_arch = "wasm32", feature = "desktop"))]
mod desktop;

#[cfg(any(
    all(test, feature = "ssr"),
    all(target_arch = "wasm32", feature = "desktop")
))]
mod desktop_state;

#[cfg(any(
    all(test, feature = "ssr"),
    all(target_arch = "wasm32", feature = "desktop")
))]
mod desktop_accounts;

#[cfg(any(
    all(test, feature = "ssr"),
    all(target_arch = "wasm32", feature = "desktop")
))]
mod desktop_pages;

use cashpilot_ui::Dashboard;
use leptos::prelude::*;

#[component]
fn Header() -> impl IntoView {
    // The synthetic-data marker has no equivalent in the web catalogs.
    view! { <header>"CashPilot" <span lang="en" dir="ltr">"Offline demo"</span></header> }
}

#[component]
pub fn App() -> impl IntoView {
    view! {
        <Header/>
        <Dashboard snapshot=demo::snapshot() labels=demo::labels()/>
    }
}

#[cfg(any(feature = "ssr", all(target_arch = "wasm32", feature = "desktop")))]
fn dashboard_view(
    data: &cashpilot_dashboard::Dashboard,
    catalog: &cashpilot_i18n::Catalog<'_>,
) -> impl IntoView + use<> {
    let (snapshot, labels) = cashpilot_dashboard::view::project(data, catalog);
    view! { <Dashboard snapshot=snapshot labels=labels/> }
}

/// Render the host's synthetic dashboard in English.
#[cfg(feature = "ssr")]
pub fn render_dashboard(data: &cashpilot_dashboard::Dashboard) -> String {
    render_dashboard_localized(data, cashpilot_i18n::SOURCE)
}

/// Render a standalone, script-free dashboard. Regional tags use the matching
/// picker language. Unsupported tags and stale or missing messages use English.
#[cfg(feature = "ssr")]
pub fn render_dashboard_localized(data: &cashpilot_dashboard::Dashboard, locale: &str) -> String {
    let catalog = catalog::dashboard_catalog(locale);
    let body = Owner::new().with(|| view! { <Header/> {dashboard_view(data, &catalog)} }.to_html());
    let title = catalog.lookup("dashboard.heading").unwrap_or_default();
    document(body, false, catalog.locale(), title)
}

#[cfg(feature = "ssr")]
pub fn render_document(hydrate: bool) -> String {
    let body = Owner::new().with(|| view! { <App/> }.to_html());
    document(body, hydrate, cashpilot_i18n::SOURCE, "Offline demo")
}

#[cfg(feature = "ssr")]
fn document(body: String, hydrate: bool, language: &str, title: &str) -> String {
    // Only canonical picker codes reach the attributes. Treat the title as text.
    let dir = cashpilot_i18n::direction(language);
    let title = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let script = if hydrate {
        include_str!("../script.html").trim()
    } else {
        ""
    };
    format!(
        r#"<!doctype html><html lang="{language}" dir="{dir}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>CashPilot · {title}</title><style>{}{}</style>{script}</head><body>{body}</body></html>"#,
        include_str!("../shell.css"),
        cashpilot_ui::DASHBOARD_CSS,
    )
}

#[cfg(all(target_arch = "wasm32", any(feature = "csr", feature = "hydrate")))]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    #[cfg(feature = "desktop")]
    leptos::mount::mount_to_body(desktop::app);
    #[cfg(all(feature = "csr", not(feature = "desktop")))]
    leptos::mount::mount_to_body(|| view! { <App/> });
    #[cfg(feature = "hydrate")]
    leptos::mount::hydrate_body(|| view! { <App/> });
}

#[cfg(any(
    all(feature = "csr", feature = "hydrate"),
    all(feature = "ssr", any(feature = "csr", feature = "hydrate"))
))]
compile_error!(
    "Select one rendering mode. For wasm use --no-default-features with csr, desktop or hydrate."
);
