//! One local IPC request on mount. Ordinary browser builds never enter this module.
use super::{Header, dashboard_view};
use cashpilot_dashboard::Dashboard;
use js_sys::{Function, JSON, Promise, Reflect};
use leptos::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};

const NO_HOST: &str = "The desktop host is unavailable. Open this demo in CashPilot Desktop.";
const FAILED: &str = "CashPilot Desktop could not load the demo dashboard.";
const INVALID: &str = "CashPilot Desktop returned an invalid demo dashboard.";

async fn demo_dashboard() -> Result<Dashboard, &'static str> {
    // Resolve window.__TAURI__.core.invoke at runtime so a missing global
    // produces a visible error even when the assets open in a plain browser.
    let tauri = Reflect::get(&js_sys::global(), &"__TAURI__".into()).map_err(|_| NO_HOST)?;
    let core = Reflect::get(&tauri, &"core".into()).map_err(|_| NO_HOST)?;
    let invoke = Reflect::get(&core, &"invoke".into())
        .map_err(|_| NO_HOST)?
        .dyn_into::<Function>()
        .map_err(|_| NO_HOST)?;
    let promise = invoke
        .call1(&core, &JsValue::from_str("demo_dashboard"))
        .map_err(|_| FAILED)?
        .dyn_into::<Promise>()
        .map_err(|_| INVALID)?;
    let payload = JsFuture::from(promise).await.map_err(|_| FAILED)?;
    let json = JSON::stringify(&payload)
        .map_err(|_| INVALID)?
        .as_string()
        .ok_or(INVALID)?;
    serde_json::from_str(&json).map_err(|_| INVALID)
}

pub(super) fn app() -> impl IntoView {
    let (result, set_result) = signal(None);
    spawn_local(async move {
        set_result.set(Some(demo_dashboard().await));
    });
    let content = move || {
        result.with(|state| match state {
            None => view! {
                <main class="cp-dashboard">
                    <p class="cp-total" role="status">"Loading demo dashboard…"</p>
                </main>
            }
            .into_any(),
            Some(Err(message)) => view! {
                <main class="cp-dashboard">
                    <p class="cp-total cp-warning" role="alert">{*message}</p>
                </main>
            }
            .into_any(),
            Some(Ok(data)) => dashboard_view(data).into_any(),
        })
    };
    view! { <Header/> {content} }
}
