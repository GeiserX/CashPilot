//! Local desktop navigation and bundled owner samples.
use super::desktop_state::{State, content};
use cashpilot_i18n::{Catalog, SOURCE, direction};
use cashpilot_pages_api::navigation::{Page, Role};
use leptos::prelude::*;
use serde_json::Value;
use std::sync::LazyLock;

static MESSAGES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/screens.json")))
        .expect("build script emitted invalid screen catalogs")
});
static CATALOG: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../crates/catalog-ui/fixtures/catalog.json"
    ))
    .expect("invalid catalog demo")
});
static PREFERENCES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../crates/preferences-ui/fixtures/screens.json"
    ))
    .expect("invalid preferences demo")
});
static FLEET: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../crates/fleet-ui/fixtures/screens.json"
    ))
    .expect("invalid fleet demo")
});

pub(super) fn messages(locale: &'static str) -> Catalog<'static> {
    Catalog::web(locale, &MESSAGES[SOURCE], &MESSAGES[locale])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Route {
    Page(Page),
    Setup(String),
    Accounts,
}

pub(super) const ACCOUNT_TITLE: &str = "Synthetic account review";

impl Route {
    pub fn initial() -> Self {
        Self::Page(Page::Dashboard)
    }

    pub fn page(&self) -> Option<Page> {
        match self {
            Self::Page(page) => Some(*page),
            Self::Setup(_) => Some(Page::Setup),
            Self::Accounts => None,
        }
    }

    pub fn resume_setup(route: RwSignal<Self>) {
        if let Some(page) = Role::Owner.navigation().add_service {
            Self::navigate(route, page);
        }
    }

    fn navigate(route: RwSignal<Self>, page: Page) {
        // Even writing an identical route remounts the shared checkbox form.
        if route.try_with_untracked(|current| current.page() != Some(page)) == Some(true) {
            route.set(Self::Page(page));
        }
    }

    fn switch_review(route: RwSignal<Self>, reviewing: bool) {
        match (reviewing, route.try_get_untracked()) {
            (false, Some(Self::Page(Page::Settings))) => route.set(Self::Accounts),
            (true, Some(Self::Accounts)) => route.set(Self::Page(Page::Settings)),
            _ => {}
        }
    }

    // Only accept the sibling component's exact link format and a selectable
    // fixture row. No path, service or query is ever sent to the host.
    pub fn setup_link(href: &str) -> Option<Self> {
        let page = Role::Owner.navigation().add_service?;
        let slug = href
            .strip_prefix('#')
            .unwrap_or(href)
            .strip_prefix(page.path())?
            .strip_prefix("?service=")?;
        let data = cashpilot_catalog_ui::project(&CATALOG);
        let provider = data
            .providers
            .into_iter()
            .find(|p| data.can_setup && !p.manual_only && p.slug == slug)?;
        Some(Self::Setup(provider.slug))
    }

    pub fn heading(&self, locale: &'static str) -> String {
        let Some(page) = self.page() else {
            return ACCOUNT_TITLE.to_owned();
        };
        let key = match page {
            Page::Dashboard => "dashboard.heading",
            Page::Fleet => "fleet.heading",
            Page::Catalog => "catalog.heading",
            Page::Setup => "setup.heading",
            Page::Settings => "settings.heading",
            Page::Payouts => "payouts.heading",
            Page::Activity => "activity.heading",
            Page::Onboarding | Page::Import => unreachable!("outside owner navigation"),
        };
        messages(locale).lookup(key).unwrap().to_owned()
    }

    pub fn screen<F: Fn() + Send + Sync + 'static>(
        &self,
        locale: &'static str,
        state: RwSignal<State>,
        refresh: F,
    ) -> impl IntoView + use<F> {
        let page = self.page().expect("owner page");
        if page == Page::Dashboard {
            return content(state, refresh).into_any();
        }
        let labels = messages(locale);
        match page {
            Page::Catalog | Page::Setup => {
                let mut data = (*CATALOG).clone();
                if let Self::Setup(slug) = self {
                    data["service"] = Value::String(slug.clone());
                }
                cashpilot_catalog_ui::screen(&data, &labels, "", page == Page::Setup).into_any()
            }
            Page::Settings | Page::Payouts => {
                cashpilot_preferences_ui::screen(&PREFERENCES, &labels, page == Page::Payouts)
                    .into_any()
            }
            Page::Fleet | Page::Activity => {
                cashpilot_fleet_ui::screen(&FLEET, &labels, page == Page::Activity).into_any()
            }
            _ => unreachable!("outside owner navigation"),
        }
    }
}

pub(super) fn navigation(locale: &'static str, route: RwSignal<Route>) -> impl IntoView {
    let labels = messages(locale);
    let nav = Role::Owner.navigation();
    let buttons = nav
        .tabs
        .iter()
        .copied()
        .chain(nav.add_service)
        .map(|page| {
            let key = match page {
                Page::Dashboard => "base.nav.dashboard",
                Page::Fleet => "base.nav.fleet",
                Page::Catalog => "base.nav.catalog",
                Page::Payouts => "base.nav.payouts",
                Page::Activity => "base.nav.activity",
                Page::Settings => "base.nav.settings",
                Page::Setup => "base.add_service",
                Page::Onboarding | Page::Import => unreachable!("outside owner navigation"),
            };
            let current = move || route.with(|r| (r.page() == Some(page)).then_some("page"));
            view! {
                <button type="button" aria-controls="cp-screen" aria-current=current
                    on:click=move |_| Route::navigate(route, page)>
                    {labels.lookup(key).unwrap().to_owned()}
                </button>
            }
        })
        .collect_view();
    view! {
        <nav class="cp-dashboard cp-nav" lang=locale dir=direction(locale)
            aria-label=labels.lookup("base.nav.aria").unwrap().to_owned()>
            {buttons}
        </nav>
    }
}

// Settings and account-ui each provide a complete main landmark.
pub(super) fn settings_navigation(route: RwSignal<Route>) -> impl IntoView {
    let reviewing = match route.get() {
        Route::Page(Page::Settings) => false,
        Route::Accounts => true,
        _ => return None,
    };
    let label = if reviewing {
        "Back to Settings"
    } else {
        ACCOUNT_TITLE
    };
    Some(view! {
        <nav class="cp-dashboard cp-nav" lang="en" dir="ltr" aria-label="Account example">
            <button type="button" aria-controls="cp-screen"
                on:click=move |_| Route::switch_review(route, reviewing)>{label}</button>
            {reviewing.then(|| view! { <strong aria-current="page">{ACCOUNT_TITLE}</strong> })}
            <span>"This isolated example uses synthetic accounts. It cannot read or change dashboard service data."</span>
        </nav>
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_state::Failure;
    use cashpilot_i18n::LANGUAGES;

    fn page(page: Page) -> Route {
        Route::Page(page)
    }

    #[test]
    fn owner_navigation_is_local_ordered_and_marks_one_current_page() {
        Owner::new().with(|| {
            let route = RwSignal::new(Route::initial());
            let nav = Role::Owner.navigation();
            for (active, current) in nav.tabs.iter().copied().chain(nav.add_service).enumerate() {
                route.set(page(current));
                let html = navigation("es", route).to_html();
                assert!(html.contains(r#"aria-label="Principal""#));
                assert!(!html.contains("href="));
                let buttons: Vec<_> = html.split("<button ").skip(1).collect();
                assert_eq!(buttons.len(), 7);
                for (index, label) in [
                    "Panel",
                    "Flota",
                    "Catálogo",
                    "Pagos",
                    "Actividad",
                    "Ajustes",
                    "Añadir servicio",
                ]
                .into_iter()
                .enumerate()
                {
                    let button = buttons[index];
                    assert!(button.contains(label), "{button}");
                    assert!(button.contains(r#"aria-controls="cp-screen""#));
                    assert_eq!(button.contains(r#"aria-current="page""#), index == active);
                }
            }
        });
    }

    #[test]
    fn account_review_is_a_local_settings_destination_with_its_own_title() {
        Owner::new().with(|| {
            let route = RwSignal::new(Route::initial());
            assert!(!settings_navigation(route).to_html().contains(ACCOUNT_TITLE));
            Route::navigate(route, Page::Settings);
            let settings = settings_navigation(route).to_html();
            assert!(settings.contains(ACCOUNT_TITLE));
            assert!(settings.contains(r#"aria-controls="cp-screen""#));
            assert!(!settings.contains("href="));
            Route::switch_review(route, false);
            Route::switch_review(route, false);
            assert_eq!(route.get_untracked().heading("es"), ACCOUNT_TITLE);
            let nav = navigation("es", route).to_html();
            assert!(!nav.contains("aria-current"));
            let back = settings_navigation(route).to_html();
            assert!(back.contains("Back to Settings"));
            assert!(back.contains(r#"aria-current="page""#));
            assert!(!back.contains("href="));
            Route::switch_review(route, true);
            assert_eq!(route.get_untracked(), page(Page::Settings));
            Route::resume_setup(route);
            Route::switch_review(route, true);
            Route::switch_review(route, false);
            assert_eq!(route.get_untracked(), page(Page::Setup));
        });
    }

    #[test]
    fn picker_catalogs_include_stamped_messages_for_all_screens() {
        assert_eq!(MESSAGES.as_object().unwrap().len(), LANGUAGES.len());
        for (locale, _) in LANGUAGES {
            let labels = messages(locale);
            for key in [
                "base.nav.aria",
                "base.nav.dashboard",
                "catalog.search",
                "setup.services.title",
                "settings.heading",
                "payouts.heading",
                "fleet.heading",
                "activity.heading",
                "i18n.list_and",
            ] {
                assert!(MESSAGES[locale].get(key).is_some(), "{locale} {key}");
                assert!(labels.lookup(key).is_some(), "{locale} {key}");
            }
            assert!(labels.lookup("dashboard.refresh").is_none());
        }
        let mut stale = MESSAGES["es"].clone();
        stale["base.nav.catalog"]["source"] = Value::from("stale");
        let labels = Catalog::web("es", &MESSAGES[SOURCE], &stale);
        assert_eq!(labels.lookup("base.nav.catalog"), Some("Catalog"));
        assert_eq!(labels.lookup("base.nav.fleet"), Some("Flota"));
    }

    #[test]
    fn each_demo_screen_has_its_own_localized_landmark_and_fixture() {
        Owner::new().with(|| {
            let state = RwSignal::new(State::new("ar"));
            let nav = navigation("ar", RwSignal::new(Route::initial())).to_html();
            assert!(nav.contains(r#"dir="rtl""#));
            assert!(nav.contains("الكتالوج"));
            for (target, marker) in [
                (Page::Catalog, "Sample Storage"),
                (Page::Setup, r#"type="checkbox""#),
                (Page::Fleet, "2025-12-30 03:00:00 UTC"),
                (Page::Activity, "3+"),
                (Page::Payouts, "demo-bandwidth"),
                (Page::Settings, "Europe/Madrid"),
            ] {
                let route = page(target);
                let html = route.screen("ar", state, || {}).to_html();
                assert_eq!(html.matches("<main ").count(), 1);
                assert_eq!(html.matches("<h1").count(), 1);
                for text in [r#"lang="ar""#, r#"dir="rtl""#, &route.heading("ar"), marker] {
                    assert!(html.contains(text), "{target:?} missing {text}");
                }
                assert!(!html.contains("://"));
                assert!(!html.contains("cp-actions"));
            }
        });
    }

    #[test]
    fn catalog_links_preselect_only_the_requested_demo_service() {
        Owner::new().with(|| {
            let state = RwSignal::new(State::new("en"));
            let catalog = page(Page::Catalog).screen("en", state, || {}).to_html();
            let links: Vec<_> = catalog
                .split("href=\"")
                .skip(1)
                .map(|tail| tail.split('"').next().unwrap())
                .collect();
            assert_eq!(
                links,
                [
                    "/setup?service=sample-storage",
                    "/setup?service=sample-compute"
                ]
            );
            for href in links {
                let route = Route::setup_link(href).unwrap();
                assert_eq!(
                    Route::setup_link(&format!("#{href}")).as_ref(),
                    Some(&route)
                );
                assert_eq!(route.page(), Some(Page::Setup));
                let setup = route.screen("en", state, || {}).to_html();
                let selected: Vec<_> = setup
                    .split("<input ")
                    .skip(1)
                    .map(|input| input.split('>').next().unwrap())
                    .filter(|input| input.contains("checked"))
                    .collect();
                assert_eq!(selected.len(), 1);
                assert!(selected[0].contains(href.split_once('=').unwrap().1));
            }
            for invalid in [
                "//setup?service=sample-storage",
                "/setup?service=sample-sensors",
                "/setup?service=missing",
                "/setup?service=sample-storage&x=1",
                "/settings",
            ] {
                assert!(Route::setup_link(invalid).is_none());
            }
        });
    }

    #[test]
    fn resume_opens_the_owner_setup_form_without_a_service() {
        Owner::new().with(|| {
            let route = RwSignal::new(Route::initial());
            let state = RwSignal::new(State::new("es"));
            for start in [
                page(Page::Dashboard),
                page(Page::Catalog),
                page(Page::Settings),
                Route::Accounts,
            ] {
                route.set(start);
                Route::resume_setup(route);
                let setup = route.get_untracked();
                assert_eq!(setup, page(Page::Setup));
                let html = setup.screen("es", state, || {}).to_html();
                assert!(html.contains(&setup.heading("es")));
                assert!(html.contains(r#"type="checkbox""#));
                let nav = navigation("es", route).to_html();
                let active = nav
                    .split("<button ")
                    .skip(1)
                    .find(|button| button.contains(r#"aria-current="page""#))
                    .unwrap();
                assert!(active.contains("Añadir servicio"));
            }
        });
    }

    #[test]
    fn repeated_resume_does_not_invalidate_the_mounted_setup_form() {
        Owner::new().with(|| {
            for setup in [
                page(Page::Setup),
                Route::setup_link("#/setup?service=sample-compute").unwrap(),
            ] {
                let route = RwSignal::new(setup.clone());
                // Count route invalidations, including writes of the same value.
                let renders = Memo::new(move |previous: Option<&usize>| {
                    route.track();
                    previous.copied().unwrap_or_default() + 1
                });
                assert_eq!(renders.get_untracked(), 1);
                Route::resume_setup(route);
                Route::resume_setup(route);
                assert_eq!(route.get_untracked(), setup);
                assert_eq!(renders.get_untracked(), 1);
                Route::navigate(route, Page::Fleet);
                assert_eq!(renders.get_untracked(), 2);
            }
        });
    }

    #[test]
    fn leaving_the_dashboard_neither_cancels_nor_restarts_refresh() {
        Owner::new().with(|| {
            let state = RwSignal::new(State::new("en"));
            let home = Route::initial();
            assert_eq!(home.page(), Some(Page::Dashboard));
            let request = state.try_update(State::begin).flatten().unwrap();
            assert!(
                home.screen("en", state, || {})
                    .to_html()
                    .contains("aria-busy=\"true\"")
            );
            state.update(|s| s.finish(request, Ok(Default::default())));
            let refresh = state.try_update(State::begin).flatten().unwrap();
            assert_eq!(refresh.command, "refresh_dashboard");
            let other = page(Page::Fleet).screen("en", state, || {}).to_html();
            assert!(!other.contains("aria-busy"));
            assert!(state.try_update(State::begin).flatten().is_none());
            state.update(|s| s.finish(refresh, Err(Failure::Failed)));
            let restored = home.screen("en", state, || {}).to_html();
            assert!(restored.contains("No services deployed yet"));
            assert!(restored.contains("Retry"));
            assert!(restored.contains(r#"role="alert""#));
        });
    }
}
