//! Local dashboard, setup and tray IPC. Ordinary browser builds never enter this module.
use super::{
    Header,
    desktop_accounts::{self, Request, Review},
    desktop_pages::{Route, navigation, settings_navigation},
    desktop_state::{
        Failure, ReleaseNotice, State, TakeoverBanner, TakeoverView, merge_takeover_status,
        release_notice, takeover_view,
    },
};
use cashpilot_account_ui::ReviewResult;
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

async fn register_event(event: &str, callback: JsValue) -> Result<Function, JsValue> {
    let host = Reflect::get(&js_sys::global(), &"__TAURI__".into())?;
    let events = Reflect::get(&host, &"event".into())?;
    let listen = Reflect::get(&events, &"listen".into())?.dyn_into::<Function>()?;
    let registration = listen.call2(&events, &event.into(), &callback)?;
    JsFuture::from(registration.dyn_into::<Promise>()?)
        .await?
        .dyn_into()
}

fn parse_takeover_payload(value: &JsValue) -> Option<TakeoverBanner> {
    let state = Reflect::get(value, &"state".into()).ok()?.as_string()?;
    let reason = Reflect::get(value, &"reason".into())
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let detail = Reflect::get(value, &"detail".into())
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    Some(TakeoverBanner {
        state,
        reason,
        detail,
    })
}

struct TakeoverListeners {
    stops: RefCell<Vec<Function>>,
}

impl Drop for TakeoverListeners {
    fn drop(&mut self) {
        for stop in self.stops.get_mut().drain(..) {
            detach(stop);
        }
    }
}

fn apply_takeover_update(banner: RwSignal<Option<TakeoverBanner>>, incoming: TakeoverBanner) {
    banner.update(|cur| {
        let next = merge_takeover_status(cur.take(), incoming);
        *cur = Some(next);
    });
}

fn watch_takeover(banner: RwSignal<Option<TakeoverBanner>>) {
    let holder = Rc::new(TakeoverListeners {
        stops: RefCell::new(Vec::new()),
    });
    let weak = Rc::downgrade(&holder);
    let _guard = StoredValue::new_local(holder);

    // Await BOTH event listener registrations BEFORE pulling `takeover_status`
    // so no `takeover:result` event can be missed between pull and listen, and
    // apply the forward-only merge rule so a late `pending` never overwrites
    // `done` or `refused`.
    spawn_local(async move {
        for event_name in ["takeover:progress", "takeover:result"] {
            let weak_cb = weak.clone();
            let cb = Closure::<dyn Fn(JsValue)>::new(move |event: JsValue| {
                if weak_cb.upgrade().is_none() {
                    return;
                }
                if let Ok(payload) = Reflect::get(&event, &"payload".into())
                    && let Some(parsed) = parse_takeover_payload(&payload)
                {
                    apply_takeover_update(banner, parsed);
                }
            });
            let stop = register_event(event_name, cb.into_js_value()).await.ok();
            if let Some(active) = weak.upgrade() {
                if let Some(stop) = stop {
                    active.stops.borrow_mut().push(stop);
                }
            } else {
                if let Some(stop) = stop {
                    detach(stop);
                }
                return;
            }
        }

        match invoke_command("takeover_status").await {
            Ok(value) => {
                if let Some(parsed) = parse_takeover_payload(&value)
                    && weak.upgrade().is_some()
                {
                    apply_takeover_update(banner, parsed);
                } else if weak.upgrade().is_some() {
                    apply_takeover_update(
                        banner,
                        TakeoverBanner {
                            state: "refused".to_owned(),
                            reason: "status_unavailable".to_owned(),
                            detail: "CashPilot Desktop returned an invalid startup status."
                                .to_owned(),
                        },
                    );
                }
            }
            Err(_) if weak.upgrade().is_some() => {
                apply_takeover_update(
                    banner,
                    TakeoverBanner {
                        state: "refused".to_owned(),
                        reason: "status_unavailable".to_owned(),
                        detail: "Could not read CashPilot Desktop startup status.".to_owned(),
                    },
                );
            }
            Err(_) => {}
        }
    });
}

// The release note (Go `release:changed` in main.ts and `renderReleaseNotice`): read
// it from the app state, again on each event, and close it through the host.
fn read_release_notice(notice: RwSignal<Option<ReleaseNotice>>) {
    spawn_local(async move {
        let Ok(value) = invoke_command("get_app_state").await else {
            return;
        };
        let Some(json) = JSON::stringify(&value).ok().and_then(|v| v.as_string()) else {
            return;
        };
        if let Ok(state) = serde_json::from_str::<serde_json::Value>(&json) {
            let _ = notice.try_set(release_notice(&state));
        }
    });
}

fn watch_release_notice(notice: RwSignal<Option<ReleaseNotice>>) {
    let holder = Rc::new(TakeoverListeners {
        stops: RefCell::new(Vec::new()),
    });
    let weak = Rc::downgrade(&holder);
    let _guard = StoredValue::new_local(holder);
    let alive = weak.clone();
    let callback = Closure::<dyn Fn()>::new(move || {
        if alive.upgrade().is_some() {
            read_release_notice(notice);
        }
    });
    spawn_local(async move {
        let stop = register_event("release:changed", callback.into_js_value())
            .await
            .ok();
        match (weak.upgrade(), stop) {
            (Some(active), Some(stop)) => {
                active.stops.borrow_mut().push(stop);
                // Registration must complete before the initial read so an event
                // cannot land in the gap and leave the notice stale.
                read_release_notice(notice);
            }
            (None, Some(stop)) => detach(stop),
            _ => {}
        }
    });
}

fn dismiss_release_notice(notice: RwSignal<Option<ReleaseNotice>>, version: String) {
    // Only the note goes; the page stays as it is.
    notice.set(None);
    let Ok((core, invoke)) = bridge() else { return };
    let args = Object::new();
    if Reflect::set(&args, &"version".into(), &version.as_str().into()).is_err() {
        return;
    }
    if let Ok(promise) = invoke
        .call2(&core, &"dismiss_release_notice".into(), &args)
        .and_then(|value| value.dyn_into::<Promise>())
    {
        spawn_local(async move {
            let _ = JsFuture::from(promise).await;
            read_release_notice(notice);
        });
    }
}

async fn register(callback: JsValue) -> Result<Function, JsValue> {
    register_event("setup:resume", callback).await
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

async fn account_review(request: &Request) -> Option<ReviewResult> {
    let (core, invoke) = bridge().ok()?;
    let args = JSON::parse(&request.arguments()).ok()?;
    let promise = invoke
        .call2(&core, &"demo_accounts".into(), &args)
        .ok()?
        .dyn_into::<Promise>()
        .ok()?;
    let payload = JsFuture::from(promise).await.ok()?;
    let json = JSON::stringify(&payload).ok()?.as_string()?;
    serde_json::from_str(&json).ok()
}

fn load_accounts(review: RwSignal<Review>, mut request: Request) {
    spawn_local(async move {
        loop {
            let result = account_review(&request).await;
            let Some(next) = review.try_update(|s| s.finish(&request, result)).flatten() else {
                break;
            };
            request = next;
        }
    });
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

fn focus_screen() {
    if let Some(screen) = document()
        .get_element_by_id("cp-screen")
        .and_then(|node| node.dyn_into::<HtmlElement>().ok())
    {
        let _ = screen.focus();
    }
}

pub(super) fn app() -> impl IntoView {
    let state = RwSignal::new(State::new(webview_locale()));
    let route = RwSignal::new(Route::initial());
    let review = RwSignal::new(Review::default());
    let takeover = RwSignal::new(None::<TakeoverBanner>);
    let submit = move |generation, action| {
        if route.try_get_untracked() == Some(Route::Accounts)
            && let Some(request) = review
                .try_update(|s| s.submit(generation, action))
                .flatten()
        {
            // The activated control is about to be replaced with a new screen.
            focus_screen();
            load_accounts(review, request);
        }
    };
    // Dashboard completions must not reset a different page's local controls.
    let locale = Memo::new(move |_| state.with(State::locale));
    let heading = Memo::new(move |_| route.with(|r| r.heading(locale.get())));
    let release = RwSignal::new(None::<ReleaseNotice>);
    watch_takeover(takeover);
    watch_setup_resume(route);
    watch_release_notice(release);
    // The host answers the app state once startup is done.
    Effect::new(move |_| {
        if matches!(
            takeover_view(takeover.get().as_ref()),
            TakeoverView::Done { .. }
        ) {
            read_release_notice(release);
        }
    });
    load(state);
    Effect::new(move |previous: Option<Route>| {
        let doc = document();
        let current = route.get();
        if let Some(root) = doc.document_element() {
            let _ = root.set_attribute("lang", locale.get());
            let _ = root.set_attribute("dir", direction(locale.get()));
        }
        doc.set_title(&format!("CashPilot · {}", heading.get()));
        if current.page() == Some(Page::Catalog) {
            use_fragment_links();
        }
        let previous = previous.unwrap_or_else(Route::initial);
        if previous != current {
            if current == Route::Accounts {
                if let Some(request) = review.try_update(Review::open).flatten() {
                    load_accounts(review, request);
                }
            } else if previous == Route::Accounts {
                review.update(Review::close);
            }
            focus_screen();
        }
        current
    });
    view! {
        <Header/>
        {move || match takeover_view(takeover.get().as_ref()) {
            TakeoverView::Refused { reason, detail } => view! {
                <div id="cp-screen" role="alert" lang="en" tabindex="-1">
                    <h1>"CashPilot Desktop startup refused"</h1>
                    <p>{format!("Reason: {reason}")}</p>
                    // The language of the user, which this page does not know. The rest is English.
                    <p lang="" dir="auto">{detail}</p>
                </div>
            }.into_any(),
            TakeoverView::Pending(detail) => view! {
                <div id="cp-screen" role="status" aria-live="polite" lang="en" tabindex="-1">
                    <h1>"Preparing CashPilot Desktop..."</h1>
                    <p>{detail}</p>
                </div>
            }.into_any(),
            TakeoverView::Done { notice } => view! {
                {(!notice.is_empty()).then(|| view! {
                    <p class="cp-warning" role="status" lang="" dir="auto">{notice}</p>
                })}
                {move || release.get().map(|note| {
                    let version = note.version.clone();
                    view! {
                        <p class="cp-release-notice" role="status" lang="en">
                            {format!("CashPilotClub Desktop {} is out. What's new: ", note.version)}
                            <span class="cp-release-url">{note.url}</span>
                            " "
                            <button type="button" aria-label="Dismiss" title="Dismiss"
                                on:click=move |_| dismiss_release_notice(release, version.clone())>
                                "×"
                            </button>
                        </p>
                    }
                })}
                {move || navigation(locale.get(), route)}
                <div id="cp-screen" role="group" tabindex="-1" aria-label=move || heading.get()
                    lang=move || route.with(|r| (*r == Route::Accounts).then_some("en"))
                    on:click=move |event| follow_link(event, route)>
                    {move || settings_navigation(route)}
                    {move || match route.get() {
                        Route::Accounts => desktop_accounts::content(review, locale.get(), submit).into_any(),
                        owner => owner.screen(locale.get(), state, move || load(state)).into_any(),
                    }}
                </div>
            }.into_any(),
        }}
    }
}
