//! Offline dashboard shell. Only the desktop CSR build uses WebView IPC.
pub mod demo;

#[cfg(all(target_arch = "wasm32", feature = "desktop"))]
mod desktop;

use cashpilot_ui::Dashboard;
use leptos::prelude::*;

#[component]
fn Header() -> impl IntoView {
    view! { <header>"CashPilot" <span>"Offline demo"</span></header> }
}

#[component]
pub fn App() -> impl IntoView {
    view! {
        <Header/>
        <Dashboard snapshot=demo::snapshot() labels=demo::labels()/>
    }
}

#[cfg(any(feature = "ssr", all(target_arch = "wasm32", feature = "desktop")))]
fn dashboard_view(data: &cashpilot_dashboard::Dashboard) -> impl IntoView + use<> {
    use cashpilot_i18n::Catalog;
    use serde_json::Value;
    use std::sync::LazyLock;

    static ENGLISH: LazyLock<Value> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../../app/i18n/en.json"))
            .expect("the bundled English web catalog must be valid JSON")
    });
    let catalog = Catalog::web("en", &ENGLISH, &Value::Null);
    let (snapshot, labels) = cashpilot_dashboard::view::project(data, &catalog);
    view! { <Dashboard snapshot=snapshot labels=labels/> }
}

/// Render the host's synthetic dashboard as a standalone, script-free document.
/// The shared component renders names, units and catalog messages as text.
#[cfg(feature = "ssr")]
pub fn render_dashboard(data: &cashpilot_dashboard::Dashboard) -> String {
    let body = Owner::new().with(|| view! { <Header/> {dashboard_view(data)} }.to_html());
    document(body, false)
}

#[cfg(feature = "ssr")]
pub fn render_document(hydrate: bool) -> String {
    let body = Owner::new().with(|| view! { <App/> }.to_html());
    document(body, hydrate)
}

#[cfg(feature = "ssr")]
fn document(body: String, hydrate: bool) -> String {
    let script = if hydrate {
        include_str!("../script.html").trim()
    } else {
        ""
    };
    format!(
        r#"<!doctype html><html lang="en" dir="ltr"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>CashPilot · Offline demo</title><style>{}{}</style>{script}</head><body>{body}</body></html>"#,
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
