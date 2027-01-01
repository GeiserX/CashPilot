#![cfg(feature = "ssr")]

use cashpilot_desktop_instances::*;
use cashpilot_desktops_ui::*;
use cashpilot_i18n::Catalog;
use leptos::prelude::*;
use serde_json::Value;

fn desktop(id: &str, status: InstanceStatus) -> DesktopInstance {
    DesktopInstance {
        id: InstanceId::new(id).unwrap(),
        name: format!("Browser {id}"),
        status,
        status_detail: None,
        status_reason: None,
        warnings: vec![],
        route: Route::Fenced,
        extensions: vec![],
        security: Some(SecurityScorecard::new(vec![], 1_800_000_000)),
        chrome_version: None,
        update_available: false,
    }
}

fn extension(slug: &str, auth: AuthState) -> ExtensionState {
    let id = ExtensionId::new("flemjfpeajijmofcpgfgckfbmomdflck").unwrap();
    ExtensionState {
        auth,
        installed: Some(true),
        expires_at: Some(1_800_000_000),
        ..ExtensionState::unknown(slug, id, provider(slug))
    }
}

/// As the catalog has them, and `homely` for a provider that pays only for a home connection.
fn provider(slug: &str) -> Provider {
    let allows = slug == "titan";
    Provider {
        name: format!("{}{}", slug[..1].to_uppercase(), &slug[1..]),
        terms: Some(ProviderTerms {
            state: if allows {
                TermsState::AllowsServers
            } else {
                TermsState::NotAddressed
            },
            source: format!("https://{slug}.example/terms"),
            checked_on: "2027-01-01".into(),
        }),
        one_per_household: !allows,
        home_connection_only: slug == "homely",
    }
}

fn worker(id: i64, desktops: Option<Vec<DesktopInstance>>) -> WorkerDesktops {
    WorkerDesktops {
        worker_id: id,
        worker_name: format!("box{id}"),
        desktops,
    }
}

fn html<V: IntoView>(draw: impl FnOnce(&Catalog<'_>) -> V) -> String {
    let english: Value =
        serde_json::from_str(include_str!("../../../../app/i18n/en.json")).unwrap();
    let messages = Catalog::web("en", &english, &Value::Null);
    Owner::new().with(|| draw(&messages).into_view().to_html())
}

#[test]
fn a_shield_needs_a_running_browser_and_never_says_fenced_unchecked() {
    let running = html(|m| {
        screen(
            &[worker(
                1,
                Some(vec![desktop("one", InstanceStatus::Running)]),
            )],
            true,
            m,
        )
    });
    assert!(running.contains("cpb-shield"));
    assert!(running.contains("Not checked yet"));
    assert!(!running.contains("Fenced"), "{running}");
    for status in [
        InstanceStatus::Stopped,
        InstanceStatus::Held,
        InstanceStatus::Error,
    ] {
        let page = html(|m| screen(&[worker(1, Some(vec![desktop("one", status)]))], true, m));
        assert!(!page.contains("cpb-shield"), "{status:?}");
        assert!(!page.contains("data-action=\"view\""), "{status:?}");
        assert!(page.contains("data-action=\"start\""), "{status:?}");
    }
}

#[test]
fn deleting_the_logins_is_its_own_named_button() {
    let page = html(|m| {
        screen(
            &[worker(
                1,
                Some(vec![desktop("one", InstanceStatus::Stopped)]),
            )],
            true,
            m,
        )
    });
    assert!(page.contains("Delete the browser, keep its logins"));
    assert!(page.contains("Delete the browser and its logins"));
    assert_eq!(
        page.matches("data-action=\"delete-with-profile\"").count(),
        1
    );
}

#[test]
fn sign_in_states_and_a_silent_worker_are_said() {
    let mut one = desktop("one", InstanceStatus::Running);
    one.extensions = vec![
        extension("grass", AuthState::LoggedIn),
        extension("dawn", AuthState::Expired),
        extension("titan", AuthState::Unknown),
    ];
    let page = html(|m| screen(&[worker(1, Some(vec![one])), worker(2, None)], true, m));
    for text in [
        "Signed in, until 2027-01-15 08:00 UTC",
        "Sign-in expired",
        "Sign-in state unknown",
        "box2 does not answer",
        "box1",
    ] {
        assert!(page.contains(text), "{text}: {page}");
    }
    assert!(!page.contains("No browsers yet"));
    assert!(html(|m| screen(&[worker(1, Some(vec![]))], true, m)).contains("No browsers yet"));
}

/// Before the extension is added, and on the card of a browser that has it.
#[test]
fn the_owner_reads_what_the_terms_leave_open() {
    const SILENT: &str = "do not say whether servers or containers are allowed.";
    const RISK: &str = "could limit or close your account.";
    let places = |slug: &str, provider: &Provider| {
        let mut one = desktop("one", InstanceStatus::Stopped);
        let mut has_it = extension(slug, AuthState::Unknown);
        has_it.provider = provider.clone();
        one.extensions = vec![has_it];
        [
            html(|m| target(&[worker(1, Some(vec![]))], slug, provider, true, m)),
            html(|m| screen(&[worker(1, Some(vec![one]))], true, m)),
        ]
    };
    for (slug, name) in [("grass", "Grass"), ("dawn", "Dawn"), ("homely", "Homely")] {
        for page in places(slug, &provider(slug)) {
            for text in [
                SILENT,
                &format!("{name} {RISK}"),
                &format!(
                    "Run only one {name} for each household (the same public internet address)."
                ),
                &format!("href=\"https://{slug}.example/terms\""),
                "read on 2027-01-01",
            ] {
                assert!(page.contains(text), "{slug}: {text}: {page}");
            }
            assert_eq!(
                page.contains("Do not use a VPN or a data centre"),
                slug == "homely"
            );
            // In plain sight: in no tooltip and in nothing that must be opened first.
            let before = page.split("role=\"note\"").next().unwrap();
            let open = |tag: &str| before.matches(tag).count();
            assert_eq!(open("<details"), open("</details>"), "{slug}");
            for attribute in page.split("title=\"").skip(1) {
                assert!(!attribute.split('"').next().unwrap().contains("servers"));
            }
        }
    }
    for page in places("titan", &provider("titan")) {
        assert!(!page.contains("role=\"note\""), "{page}");
        assert!(!page.contains("allow"), "no hint of an approval: {page}");
    }
    // Without the terms nobody knows, so the warning is there.
    for page in places("new", &Provider::default()) {
        assert!(page.contains(SILENT) && page.contains(&format!("new {RISK}")));
        assert!(page.contains("Run only one new"), "{page}");
    }
    // The same when the terms say yes without a page that shows it.
    let mut unproven = provider("titan");
    unproven.terms.as_mut().unwrap().source = String::new();
    for page in places("titan", &unproven) {
        assert!(page.contains(SILENT) && page.contains("Run only one Titan"));
    }
    let mut bad = provider("grass");
    bad.terms.as_mut().unwrap().source = "javascript:alert(1)".into();
    for page in places("grass", &bad) {
        assert!(!page.contains("javascript:"), "{page}");
    }
}

/// The one check of what a reader gets. Every state, so that no button hides in one of them.
#[test]
fn a_reader_gets_no_button_no_list_and_no_delete_part() {
    for status in [
        InstanceStatus::Stopped,
        InstanceStatus::Starting,
        InstanceStatus::Running,
        InstanceStatus::Held,
        InstanceStatus::Error,
        InstanceStatus::Unknown,
    ] {
        let mut one = desktop("one", status);
        one.update_available = true;
        one.extensions = vec![extension("grass", AuthState::LoggedIn)];
        let workers = [worker(1, Some(vec![one]))];
        for can_manage in [true, false] {
            let page = html(|m| screen(&workers, can_manage, m));
            let parts = html(|m| target(&workers, "dawn", &provider("dawn"), can_manage, m));
            for control in ["<button", "data-action", "Delete"] {
                assert_eq!(page.contains(control), can_manage, "{status:?} {control}");
            }
            let proof = can_manage && status == InstanceStatus::Running;
            assert_eq!(page.contains("data-proof"), proof, "{status:?}");
            for control in ["<select", "<option", "<label"] {
                assert_eq!(parts.contains(control), can_manage, "{status:?} {control}");
            }
            // Both still read what there is.
            assert!(page.contains("Browser one") && page.contains("could limit"));
            assert!(parts.contains("Run only one Dawn"));
        }
    }
}

#[test]
fn nothing_unknown_looks_proven() {
    let states = |installed, auth, expires_at| {
        let mut one = desktop("one", InstanceStatus::Running);
        let mut has_it = extension("grass", auth);
        has_it.installed = installed;
        has_it.expires_at = expires_at;
        one.extensions = vec![has_it];
        html(|m| screen(&[worker(1, Some(vec![one]))], true, m))
    };
    for auth in [
        AuthState::LoggedIn,
        AuthState::Expired,
        AuthState::LoggedOut,
        AuthState::Unknown,
    ] {
        assert!(states(None, auth, None).contains("Sign-in state unknown"));
        assert!(states(Some(false), auth, None).contains("Not installed yet"));
    }
    let odd = states(Some(true), AuthState::LoggedIn, Some(i64::MAX));
    assert!(odd.contains("Signed in") && !odd.contains("until"));

    let mut one = desktop("one", InstanceStatus::Unknown);
    one.route = Route::Unknown;
    let page = html(|m| screen(&[worker(1, Some(vec![one]))], true, m));
    assert!(page.contains("Connection not known") && !page.contains("own connection"));
    assert!(!page.contains("cpb-shield") && !page.contains("data-action=\"view\""));
    assert!(page.contains("data-action=\"start\"") && page.contains("data-action=\"stop\""));
}

#[test]
fn the_way_back_stays_on_this_site() {
    let one = desktop("one", InstanceStatus::Running);
    let back = |path: &str| {
        let page = html(|m| viewer(1, &one, path, m));
        let href = page.split("href=\"").nth(1).unwrap();
        href.split('"').next().unwrap().to_owned()
    };
    assert_eq!(back("/browsers?worker=1"), "/browsers?worker=1");
    for outside in [
        "javascript:alert(1)",
        "//evil.example",
        "/\\evil.example",
        "/\t/evil.example",
        "https://evil.example",
        "browsers",
        "",
    ] {
        assert_eq!(back(outside), "/", "{outside:?}");
    }
}

#[test]
fn names_from_outside_are_escaped() {
    let mut one = desktop("one", InstanceStatus::Error);
    one.name = "<script>alert(1)</script>".into();
    one.status_detail = Some("<img src=x>".into());
    one.warnings = vec!["<img src=y> first".into(), "second".into()];
    let page = html(|m| screen(&[worker(1, Some(vec![one.clone()]))], true, m));
    let view = html(|m| viewer(1, &one, "/browsers", m));
    assert!(!page.contains("<script>") && !page.contains("<img"));
    assert!(page.contains("&lt;img src=y&gt; first") && page.contains("second"));
    assert!(!view.contains("<script>"));
}

#[test]
fn the_best_browser_is_picked_already() {
    let mut has_it = desktop("has", InstanceStatus::Running);
    has_it.extensions = vec![extension("grass", AuthState::Unknown)];
    let workers = [
        worker(
            1,
            Some(vec![has_it, desktop("off", InstanceStatus::Stopped)]),
        ),
        worker(2, Some(vec![desktop("on", InstanceStatus::Running)])),
        worker(3, None),
    ];
    let page = html(|m| target(&workers, "grass", &provider("grass"), true, m));
    let values: Vec<_> = page
        .split("value=\"")
        .skip(1)
        .map(|part| part.split('"').next().unwrap())
        .collect();
    assert_eq!(values, ["2/on", "1/off", "1/", "2/"]);
    assert_eq!(page.matches(" selected").count(), 1);
    let first = page.split("<option").nth(1).unwrap();
    assert!(first.contains(" selected") && first.contains("2/on"));
}

#[test]
fn a_name_has_its_own_direction_and_names_its_card() {
    let mut named = desktop("one", InstanceStatus::Running);
    named.name = "متصفح".into();
    let list = html(|m| screen(&[worker(1, Some(vec![named.clone()]))], true, m));
    assert!(list.contains(r#"aria-label="متصفح""#), "{list}");
    assert!(list.contains(r#"<h2 dir="auto">متصفح"#), "{list}");
    let page = html(|m| viewer(1, &named, "/browsers", m));
    assert!(page.contains(r#"<h1 dir="auto">متصفح"#), "{page}");
}
