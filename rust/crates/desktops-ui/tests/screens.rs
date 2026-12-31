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
        ..ExtensionState::unknown(slug, id)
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
    let empty = Value::Null;
    let messages = Catalog::web("en", &empty, &empty);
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
        let page = html(|m| screen(&[worker(1, Some(vec![desktop("one", status)]))], m));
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
    let page = html(|m| screen(&[worker(1, Some(vec![one])), worker(2, None)], m));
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
    assert!(html(|m| screen(&[worker(1, Some(vec![]))], m)).contains("No browsers yet"));
}

#[test]
fn names_from_outside_are_escaped() {
    let mut one = desktop("one", InstanceStatus::Error);
    one.name = "<script>alert(1)</script>".into();
    one.status_detail = Some("<img src=x>".into());
    let page = html(|m| screen(&[worker(1, Some(vec![one.clone()]))], m));
    let view = html(|m| viewer(1, &one, "/browsers", m));
    assert!(!page.contains("<script>") && !page.contains("<img"));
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
    let page = html(|m| target(&workers, "grass", m));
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
