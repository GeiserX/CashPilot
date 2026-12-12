//! Local dashboard, setup and tray IPC. Ordinary browser builds never enter this module.
use super::{
    Header,
    desktop_pages::{Route, navigation},
    desktop_state::{Failure, State},
};
use cashpilot_dashboard::Dashboard;
use cashpilot_i18n::{direction, resolve_desktop};
use cashpilot_pages_api::navigation::Page;
use js_sys::{Array, Function, JSON, Object, Promise, Reflect};
use leptos::prelude::*;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{Element, HtmlElement, MouseEvent};

// The event is only a wakeup. The native flag is authoritative and combines
// simultaneous launches. Keep at most one read and one pending wakeup.
struct SetupListener {
    route: RwSignal<Route>,
    reading: Cell<bool>,
    pending: Cell<bool>,
    stop: RefCell<Option<Function>>,
}

impl SetupListener {
    fn wake(self: &Rc<Self>) {
        self.pending.set(true);
        if self.reading.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        spawn_local(async move {
            while let Some(listener) = weak.upgrade() {
                if !listener.pending.replace(false) {
                    listener.reading.set(false);
                    break;
                }
                drop(listener);
                let requested = invoke_command("take_setup_resume").await;
                if requested.ok().and_then(|v| v.as_bool()) == Some(true)
                    && let Some(listener) = weak.upgrade()
                {
                    Route::resume_setup(listener.route);
                }
            }
        });
    }
}

fn detach(stop: Function) {
    if let Ok(value) = stop.call0(&JsValue::UNDEFINED) {
        spawn_local(async move {
            let _ = JsFuture::from(Promise::resolve(&value)).await;
        });
    }
}

impl Drop for SetupListener {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.get_mut().take() {
            detach(stop);
        }
    }
}

async fn register(callback: JsValue) -> Result<Function, JsValue> {
    let host = Reflect::get(&js_sys::global(), &"__TAURI__".into())?;
    let events = Reflect::get(&host, &"event".into())?;
    let listen = Reflect::get(&events, &"listen".into())?.dyn_into::<Function>()?;
    let registration = listen.call2(&events, &"setup:resume".into(), &callback)?;
    JsFuture::from(registration.dyn_into::<Promise>()?)
        .await?
        .dyn_into()
}

fn watch_setup_resume(route: RwSignal<Route>) {
    let listener = Rc::new(SetupListener {
        route,
        reading: Cell::new(true),
        pending: Cell::new(false),
        stop: RefCell::new(None),
    });
    let weak = Rc::downgrade(&listener);
    let target = weak.clone();
    let callback = Closure::<dyn Fn()>::new(move || {
        if let Some(active) = target.upgrade() {
            active.wake();
        }
    });
    // JS owns the callback until unlisten. A late delivery has only a weak reference.
    let _guard = StoredValue::new_local(listener);
    spawn_local(async move {
        let stop = register(callback.into_js_value()).await.ok();
        if let Some(active) = weak.upgrade() {
            *active.stop.borrow_mut() = stop;
            active.reading.set(false);
            active.wake();
        } else if let Some(stop) = stop {
            detach(stop);
        }
    });
}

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

fn bridge() -> Result<(JsValue, Function), Failure> {
    let tauri =
        Reflect::get(&js_sys::global(), &"__TAURI__".into()).map_err(|_| Failure::NoHost)?;
    let core = Reflect::get(&tauri, &"core".into()).map_err(|_| Failure::NoHost)?;
    let invoke = Reflect::get(&core, &"invoke".into())
        .and_then(|value| value.dyn_into::<Function>())
        .map_err(|_| Failure::NoHost)?;
    Ok((core, invoke))
}

async fn invoke_command(command: &str) -> Result<JsValue, Failure> {
    let (core, invoke) = bridge()?;
    let promise = invoke
        .call1(&core, &command.into())
        .map_err(|_| Failure::Failed)?
        .dyn_into::<Promise>()
        .map_err(|_| Failure::Invalid)?;
    JsFuture::from(promise).await.map_err(|_| Failure::Failed)
}

fn sync_tray_locale(locale: &str) {
    let Ok((core, invoke)) = bridge() else { return };
    let args = Object::new();
    if Reflect::set(&args, &"locale".into(), &locale.into()).is_err() {
        return;
    }
    // An older host may reject this command. Never delay or fail the dashboard.
    if let Ok(promise) = invoke
        .call2(&core, &"set_tray_locale".into(), &args)
        .and_then(|value| value.dyn_into::<Promise>())
    {
        spawn_local(async move {
            let _ = JsFuture::from(promise).await;
        });
    }
}

async fn dashboard(command: &str) -> Result<Dashboard, Failure> {
    let payload = invoke_command(command).await?;
    let json = JSON::stringify(&payload)
        .map_err(|_| Failure::Invalid)?
        .as_string()
        .ok_or(Failure::Invalid)?;
    serde_json::from_str(&json).map_err(|_| Failure::Invalid)
}

fn load(state: RwSignal<State>) {
    // Claim the request synchronously, before even a second click can start IPC.
    let Some(request) = state.try_update(State::begin).flatten() else {
        return;
    };
    spawn_local(async move {
        if request.first() {
            let native = invoke_command("desktop_locale")
                .await
                .ok()
                .and_then(|v| v.as_string());
            // A disposed owner or superseded request must never change the document or tray.
            let Some(locale) = state
                .try_update(|s| s.select_locale(request, native.as_deref()))
                .flatten()
            else {
                return;
            };
            sync_tray_locale(locale);
        }
        let result = dashboard(request.command).await;
        let _ = state.try_update(|s| s.finish(request, result));
    });
}

// Keep even copied links and modified clicks inside the current document.
// The shared catalog also prevents its search form's default GET in CSR.
fn use_fragment_links() {
    let Ok(links) = document().query_selector_all("#cp-screen a[href^='/']") else {
        return;
    };
    for index in 0..links.length() {
        if let Some(link) = links.item(index).and_then(|n| n.dyn_into::<Element>().ok())
            && let Some(href) = link.get_attribute("href")
        {
            let _ = link.set_attribute("href", &format!("#{href}"));
        }
    }
}

fn follow_link(event: MouseEvent, route: RwSignal<Route>) {
    let Some(link) = event
        .target()
        .and_then(|node| node.dyn_into::<Element>().ok())
        .and_then(|node| node.closest("a").ok().flatten())
    else {
        return;
    };
    event.prevent_default();
    if let Some(href) = link.get_attribute("href")
        && let Some(next) = Route::setup_link(&href)
    {
        route.set(next);
    }
}

pub(super) fn app() -> impl IntoView {
    let state = RwSignal::new(State::new(webview_locale()));
    let route = RwSignal::new(Route::initial());
    // Dashboard completions must not reset a different page's local controls.
    let locale = Memo::new(move |_| state.with(State::locale));
    let heading = Memo::new(move |_| route.with(|r| r.heading(locale.get())));
    watch_setup_resume(route);
    load(state);
    Effect::new(move |previous: Option<Page>| {
        let doc = document();
        let page = route.with(|r| r.page);
        if let Some(root) = doc.document_element() {
            let _ = root.set_attribute("lang", locale.get());
            let _ = root.set_attribute("dir", direction(locale.get()));
        }
        doc.set_title(&format!("CashPilot · {}", heading.get()));
        if page == Page::Catalog {
            use_fragment_links();
        }
        if previous.unwrap_or(Page::Dashboard) != page
            && let Some(screen) = doc
                .get_element_by_id("cp-screen")
                .and_then(|node| node.dyn_into::<HtmlElement>().ok())
        {
            let _ = screen.focus();
        }
        page
    });
    view! {
        <Header/>
        {move || navigation(locale.get(), route)}
        <div id="cp-screen" role="group" tabindex="-1" aria-label=move || heading.get()
            on:click=move |event| follow_link(event, route)>
            {move || route.with(|r| r.screen(locale.get(), state, move || load(state)))}
        </div>
    }
}
