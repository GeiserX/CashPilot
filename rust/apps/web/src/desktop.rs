//! Local dashboard and tray IPC on mount. Ordinary browser builds never enter this module.
use super::{Header, catalog::dashboard_catalog, dashboard_view};
use cashpilot_dashboard::Dashboard;
use cashpilot_i18n::{direction, resolve_desktop};
use js_sys::{Array, Function, JSON, Object, Promise, Reflect};
use leptos::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};

const NO_HOST: &str = "The desktop host is unavailable. Open this demo in CashPilot Desktop.";
const FAILED: &str = "CashPilot Desktop could not load the demo dashboard.";
const INVALID: &str = "CashPilot Desktop returned an invalid demo dashboard.";

fn webview_locale() -> &'static str {
    let navigator =
        Reflect::get(&js_sys::global(), &"navigator".into()).unwrap_or(JsValue::UNDEFINED);
    let mut tags = Vec::new();
    if let Some(languages) = Reflect::get(&navigator, &"languages".into())
        .ok()
        .and_then(|value| value.dyn_into::<Array>().ok())
    {
        tags.extend(languages.iter().filter_map(|value| value.as_string()));
    }
    // Older WebViews may expose only the singular language property.
    if tags.is_empty() {
        tags.extend(
            Reflect::get(&navigator, &"language".into())
                .ok()
                .and_then(|language| language.as_string()),
        );
    }
    let ordered: Vec<_> = tags.iter().map(String::as_str).collect();
    resolve_desktop("", &[], &ordered)
}

fn sync_tray_locale(core: &JsValue, invoke: &Function, locale: &str) {
    let args = Object::new();
    if Reflect::set(&args, &"locale".into(), &locale.into()).is_err() {
        return;
    }
    // An older host may reject this command. Never delay or fail the dashboard.
    if let Ok(promise) = invoke
        .call2(core, &"set_tray_locale".into(), &args)
        .and_then(|value| value.dyn_into::<Promise>())
    {
        spawn_local(async move {
            let _ = JsFuture::from(promise).await;
        });
    }
}

async fn demo_dashboard(locale: &str) -> Result<Dashboard, &'static str> {
    // Resolve window.__TAURI__.core.invoke at runtime so a missing global
    // produces a visible error even when the assets open in a plain browser.
    let tauri = Reflect::get(&js_sys::global(), &"__TAURI__".into()).map_err(|_| NO_HOST)?;
    let core = Reflect::get(&tauri, &"core".into()).map_err(|_| NO_HOST)?;
    let invoke = Reflect::get(&core, &"invoke".into())
        .map_err(|_| NO_HOST)?
        .dyn_into::<Function>()
        .map_err(|_| NO_HOST)?;
    sync_tray_locale(&core, &invoke, locale);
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
    let locale = webview_locale();
    let catalog = dashboard_catalog(locale);
    let doc = document();
    if let Some(root) = doc.document_element() {
        let _ = root.set_attribute("lang", catalog.locale());
        let _ = root.set_attribute("dir", direction(catalog.locale()));
    }
    let heading = catalog.lookup("dashboard.heading").unwrap_or_default();
    doc.set_title(&format!("CashPilot · {heading}"));

    let (result, set_result) = signal(None);
    spawn_local(async move {
        set_result.set(Some(demo_dashboard(locale).await));
    });
    let content = move || {
        result.with(|state| match state {
            None => view! {
                <main class="cp-dashboard">
                    <p class="cp-total" role="status">
                        {catalog.lookup("dashboard.cred.loading").unwrap_or_default().to_owned()}
                    </p>
                </main>
            }
            .into_any(),
            Some(Err(message)) => {
                let error = catalog.t(
                    "app.load_failed",
                    &serde_json::json!({"error": catalog.lookup("dashboard.heading")}),
                );
                view! {
                    <main class="cp-dashboard">
                        <p class="cp-total cp-warning" role="alert">
                            {error} " " <bdi lang="en" dir="ltr">{*message}</bdi>
                        </p>
                    </main>
                }
                .into_any()
            }
            Some(Ok(data)) => dashboard_view(data, &catalog).into_any(),
        })
    };
    view! { <Header/> {content} }
}
