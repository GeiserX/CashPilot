//! Offline shell for the shared dashboard. SSR and hydration consume exactly
//! the same deterministic inputs. No service or WebView API is required.
pub mod demo;

use cashpilot_ui::Dashboard;
use leptos::prelude::*;

#[component]
pub fn App() -> impl IntoView {
    view! {
        <header>"CashPilot" <span>"Offline demo"</span></header>
        <Dashboard snapshot=demo::snapshot() labels=demo::labels()/>
    }
}

#[cfg(feature = "ssr")]
pub fn render_document(hydrate: bool) -> String {
    let body = Owner::new().with(|| view! { <App/> }.to_html());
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
    #[cfg(feature = "csr")]
    leptos::mount::mount_to_body(|| view! { <App/> });
    #[cfg(feature = "hydrate")]
    leptos::mount::hydrate_body(|| view! { <App/> });
}

#[cfg(any(
    all(feature = "csr", feature = "hydrate"),
    all(feature = "ssr", any(feature = "csr", feature = "hydrate"))
))]
compile_error!(
    "Select one rendering mode. For wasm use --no-default-features with csr or hydrate."
);
