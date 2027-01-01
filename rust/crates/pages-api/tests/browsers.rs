//! The browsers pages for each role, with workers that answer, are silent, are old or are newer.
#![cfg(feature = "ssr")]

use async_trait::async_trait;
use axum::{
    Extension,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_desktop_instances::{DesktopInstance, InstanceId, Provider};
use cashpilot_pages_api::{
    Caller, Fixture,
    browsers::{Answer, Browsers, Refusal, Source, WorkerBrowsers},
    routes_protected,
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

#[derive(Default)]
struct Fleet {
    workers: Vec<WorkerBrowsers>,
    problem: Option<Refusal>,
    asked: AtomicUsize,
}

#[async_trait]
impl Browsers for Fleet {
    async fn all(&self, _: &str) -> Result<Vec<WorkerBrowsers>, Refusal> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        match &self.problem {
            Some(problem) => Err(problem.clone()),
            None => Ok(self.workers.clone()),
        }
    }
    async fn one(
        &self,
        worker_id: i64,
        id: &InstanceId,
        _: &str,
    ) -> Result<DesktopInstance, Refusal> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if let Some(problem) = &self.problem {
            return Err(problem.clone());
        }
        let worker = self.workers.iter().find(|w| w.worker_id == worker_id);
        let found = worker.and_then(|worker| match &worker.answer {
            Answer::Browsers(all) => all.iter().find(|one| one.id == *id).cloned(),
            _ => None,
        });
        found.ok_or_else(|| Refusal {
            status: StatusCode::NOT_FOUND,
            text: "There is no such browser.".into(),
        })
    }
    fn provider(&self, slug: &str) -> Option<Provider> {
        (slug == "grass").then(|| Provider {
            name: "Grass".into(),
            one_per_household: true,
            ..Provider::default()
        })
    }
}

fn checks() -> Vec<Value> {
    [
        "network",
        "sandbox",
        "container",
        "remote_control",
        "policy",
        "socket_proxy",
    ]
    .map(|id| json!({"id": id, "outcome": "pass", "detail": "ok"}))
    .to_vec()
}

fn browser(id: &str, more: Value) -> DesktopInstance {
    let mut one = json!({
        "id": id, "name": format!("Chrome {id}"), "status": "running", "route": {"via": "fenced"},
        "update_available": true,
        "extensions": [{"slug": "grass", "extension_id": "ilehaonighjijnmpnagapkhpcdbhclfg",
                        "installed": true, "auth": "logged_in"}],
        "security": {"posture": "proven_safe", "checked_at": 1_800_000_000,
                     "checks": checks()},
    });
    for (key, value) in more.as_object().unwrap() {
        one[key] = value.clone();
    }
    serde_json::from_value(one).unwrap()
}

fn worker(worker_id: i64, answer: Answer) -> WorkerBrowsers {
    WorkerBrowsers {
        worker_id,
        worker_name: format!("box{worker_id}"),
        answer,
    }
}

fn fleet() -> Fleet {
    Fleet {
        workers: vec![
            worker(1, Answer::Browsers(vec![browser("default", json!({}))])),
            worker(2, Answer::Silent),
            worker(3, Answer::TooOld),
        ],
        ..Fleet::default()
    }
}

/// Somebody with this role who signed in, or nobody.
async fn ask(
    fleet: &Arc<Fleet>,
    path: &str,
    role: Option<&str>,
    fixture: Value,
    language: &str,
) -> (StatusCode, Option<String>, String) {
    ask_as(fleet, path, role.map(|role| (1, role)), fixture, language).await
}

async fn ask_as(
    fleet: &Arc<Fleet>,
    path: &str,
    caller: Option<(i64, &str)>,
    fixture: Value,
    language: &str,
) -> (StatusCode, Option<String>, String) {
    let mut request = Request::get(path)
        .header(header::ACCEPT_LANGUAGE, language)
        .extension(Fixture(fixture));
    if let Some((uid, role)) = caller {
        request = request.extension(Caller {
            uid,
            role: role.to_owned(),
        });
    }
    let response = routes_protected()
        .layer(Extension(Source(fleet.clone())))
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let location = parts.headers.get(header::LOCATION);
    let bytes = to_bytes(body, 1 << 20).await.unwrap();
    (
        parts.status,
        location.map(|to| to.to_str().unwrap().to_owned()),
        String::from_utf8(bytes.to_vec()).unwrap(),
    )
}

async fn get(fleet: Fleet, path: &str, role: &str) -> (StatusCode, String) {
    let (status, _, html) = ask(&Arc::new(fleet), path, Some(role), json!({}), "en").await;
    (status, html)
}

/// The list, without the menus around it.
fn live(html: &str) -> &str {
    let start = html.find(r#"id="browsers-live""#).expect("the list");
    &html[start..start + html[start..].find("</main>").expect("its end")]
}

#[tokio::test]
async fn signed_out_gets_nothing_and_no_worker_is_asked() {
    let fleet = Arc::new(fleet());
    for path in ["/browsers", "/browsers/1/default", "/browsers/target/grass"] {
        let (status, _, body) = ask(&fleet, path, None, json!({}), "en").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert!(!body.contains("Chrome"), "{body}");
    }
    assert_eq!(fleet.asked.load(Ordering::SeqCst), 0);
}

/// The server draws the list itself, so the API's refusal of a key does not protect it.
#[tokio::test]
async fn an_api_key_and_an_unknown_role_get_nothing_and_no_worker_is_asked() {
    let fleet = Arc::new(fleet());
    for path in ["/browsers", "/browsers/1/default", "/browsers/target/grass"] {
        for caller in [
            // The read-only key, the fleet key and the admin key.
            (0, "reader"),
            (0, "fleet"),
            (0, "owner"),
            (1, "reader"),
            (1, "fleet"),
            (1, "a role from the future"),
        ] {
            let (status, to, body) = ask_as(&fleet, path, Some(caller), json!({}), "en").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{caller:?} {path}");
            assert_eq!(to, None);
            assert!(body.contains("Sign in to the dashboard"), "{body}");
            for secret in ["Chrome", "box1", "grass"] {
                assert!(!body.contains(secret), "{caller:?} {path}: {body}");
            }
        }
    }
    assert_eq!(fleet.asked.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_browsers_tab_is_the_active_one_on_both_pages() {
    for (path, role) in [
        ("/browsers", "owner"),
        ("/browsers", "writer"),
        ("/browsers", "viewer"),
        ("/browsers/1/default", "owner"),
    ] {
        let (status, html) = get(fleet(), path, role).await;
        assert_eq!(status, StatusCode::OK);
        let nav = html.split_once("<nav ").unwrap().1;
        let nav = nav.split_once("</nav>").unwrap().0;
        let active: Vec<&str> = nav
            .split("<a ")
            .skip(1)
            .map(|link| link.split('>').next().unwrap())
            .filter(|link| link.contains(" active\""))
            .collect();
        assert_eq!(active.len(), 1, "{role} {path}: {active:?}");
        assert!(active[0].contains(r#"href="/browsers""#), "{active:?}");
    }
}

#[tokio::test]
async fn an_owner_and_a_writer_get_every_action() {
    for role in ["owner", "writer"] {
        let (status, html) = get(fleet(), "/browsers", role).await;
        assert_eq!(status, StatusCode::OK);
        for action in [
            "add",
            "view",
            "stop",
            "update-image",
            "verify",
            "copy-proof",
            "delete",
            "delete-with-profile",
        ] {
            let action = format!(r#"data-action="{action}""#);
            assert!(live(&html).contains(&action), "{role} {action}");
        }
        // Only the worker that answered can get a new browser.
        assert!(html.contains(r#"<option value="1">box1</option>"#));
        assert!(!html.contains(r#"<option value="2""#) && !html.contains(r#"<option value="3""#));
        assert!(html.contains("/static/js/browsers.js"));
    }
}

/// Where somebody makes a browser, the page names its connection and offers no proxy.
#[tokio::test]
async fn whoever_makes_a_browser_reads_which_connection_it_uses() {
    for path in ["/browsers", "/browsers/target/grass"] {
        let (status, html) = get(fleet(), path, "owner").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains(
                "The browser uses the connection of its server. It cannot use a proxy yet."
            ),
            "{path}"
        );
        assert!(!html.contains(r#"name="route""#), "{path}");
    }
}

#[tokio::test]
async fn a_viewer_sees_the_state_and_nothing_to_press() {
    let (status, html) = get(fleet(), "/browsers", "viewer").await;
    assert_eq!(status, StatusCode::OK);
    let list = live(&html);
    for state in [
        "Chrome default",
        "Running",
        "Signed in",
        "Proven safe",
        "box2",
    ] {
        assert!(list.contains(state), "{state} is missing");
    }
    for control in [
        "data-action",
        "<button",
        "<form",
        "<select",
        "<input",
        "data-proof",
    ] {
        assert!(!list.contains(control), "{control}: {list}");
    }
    assert!(!html.contains(r#"id="browser-add""#));
}

#[tokio::test]
async fn a_viewer_gets_no_screen_and_no_choice_of_a_browser() {
    let fleet = Arc::new(fleet());
    let role = Some("viewer");
    let fixture = json!({"base_path": "/behind/proxy"});
    let (status, to, _) = ask(&fleet, "/browsers/1/default", role, fixture, "en").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(to.as_deref(), Some("/behind/proxy/browsers"));
    let (status, _, _) = ask(&fleet, "/browsers/target/grass", role, json!({}), "en").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(fleet.asked.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_silent_worker_and_an_old_one_are_named_apart() {
    let (_, html) = get(fleet(), "/browsers", "owner").await;
    assert!(html.contains("box2 does not answer"));
    assert!(html.contains("box3 is older than 4.1"));
    assert!(!html.contains("box3 does not answer"));
}

#[tokio::test]
async fn a_list_that_cannot_be_read_is_not_an_empty_one() {
    let broken = Fleet {
        problem: Some(Refusal {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            text: "The <list> could not be read.".into(),
        }),
        ..Fleet::default()
    };
    let (status, html) = get(broken, "/browsers", "owner").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(html.contains("The &lt;list&gt; could not be read."));
    assert!(!html.contains("No browsers yet"));
    let (status, html) = get(Fleet::default(), "/browsers", "owner").await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("No browsers yet"));
    assert!(html.contains("No server can run a browser now."));
}

/// A newer worker can have states this server has no word for.
#[tokio::test]
async fn an_unknown_state_is_not_proven_and_the_others_still_show() {
    let newer = browser(
        "newer",
        json!({
            "status": "hibernating",
            "extensions": [{"slug": "grass", "extension_id": "ilehaonighjijnmpnagapkhpcdbhclfg",
                            "installed": true, "auth": "half_signed_in"}],
        }),
    );
    // All that this server knows passed, and one thing more did not say "pass".
    let mut more = checks();
    more.push(json!({"id": "quantum", "outcome": "fine", "detail": ""}));
    let shield = browser(
        "shield",
        json!({
            "security": {"posture": "blessed", "checked_at": 1_800_000_000, "checks": more},
        }),
    );
    let all = vec![newer, shield, browser("default", json!({}))];
    let workers = vec![worker(1, Answer::Browsers(all))];
    for role in ["owner", "viewer"] {
        let fleet = Fleet {
            workers: workers.clone(),
            ..Fleet::default()
        };
        let (status, html) = get(fleet, "/browsers", role).await;
        assert_eq!(status, StatusCode::OK);
        let cards: Vec<&str> = live(&html).split("<article").skip(1).collect();
        assert_eq!(cards.len(), 3, "{role}");
        for (card, name) in cards.iter().zip(["newer", "shield", "default"]) {
            assert!(card.contains(&format!("Chrome {name}")));
            assert_eq!(card.contains("Proven safe"), name == "default", "{card}");
        }
        assert!(!cards[0].contains("Signed in"), "{}", cards[0]);
        assert!(cards[2].contains("Signed in"));
    }
}

#[tokio::test]
async fn the_screen_page_has_our_viewer_or_says_why_not() {
    let (status, html) = get(fleet(), "/browsers/1/default", "owner").await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains(r#"id="cpb-screen""#) && html.contains(r#"data-worker-id="1""#));
    assert!(html.contains(r#"<script type="module" src="/static/js/browser_view.js"#));
    for (path, problem) in [
        ("/browsers/1/gone", None),
        (
            "/browsers/1/default",
            Some((StatusCode::CONFLICT, "Too <old>.")),
        ),
    ] {
        let mut fleet = fleet();
        fleet.problem = problem.map(|(status, text)| Refusal {
            status,
            text: text.into(),
        });
        let (status, html) = get(fleet, path, "owner").await;
        let (want, text) = problem
            .map_or((StatusCode::NOT_FOUND, "There is no such browser."), |_| {
                (StatusCode::CONFLICT, "Too &lt;old&gt;.")
            });
        assert_eq!(status, want);
        assert!(html.contains(text), "{path}");
        assert!(!html.contains("browser_view.js") && !html.contains("cpb-screen\""));
        assert!(html.contains(r#"href="/browsers""#));
    }
    for path in ["/browsers/x/default", "/browsers/1/No%20Id"] {
        assert_eq!(
            get(self::fleet(), path, "owner").await.0,
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test]
async fn only_an_extension_of_the_catalog_gets_the_choice_and_the_warning_comes_first() {
    let mut empty = fleet();
    empty.workers[0].answer = Answer::Browsers(vec![]);
    let (status, html) = get(empty, "/browsers/target/grass", "owner").await;
    assert_eq!(status, StatusCode::OK);
    let warning = html.find("Run only one Grass for each household").unwrap();
    assert!(warning < html.find("<select").unwrap());
    assert!(html.contains(r#"data-action="addToBrowser" data-a1="grass""#));
    assert!(html.contains(r#"value="1/""#) && !html.contains(r#"value="2/""#));

    let (status, html) = get(fleet(), "/browsers/target/honeygain", "owner").await;
    assert_eq!((status, html.as_str()), (StatusCode::NOT_FOUND, ""));

    let (_, html) = get(Fleet::default(), "/browsers/target/grass", "owner").await;
    assert!(html.contains("No server can run a browser now."));
    assert!(!html.contains("addToBrowser"));
}

#[tokio::test]
async fn the_pages_keep_the_proxys_path_and_the_direction_of_the_language() {
    let fleet = Arc::new(fleet());
    let fixture = json!({"base_path": "/behind/proxy"});
    for path in ["/browsers", "/browsers/1/default"] {
        let (_, _, html) = ask(&fleet, path, Some("owner"), fixture.clone(), "ar").await;
        assert!(html.contains(r#"<html lang="ar" dir="rtl""#), "{path}");
        for link in html.split("href=\"/").chain(html.split("src=\"/")).skip(1) {
            let own = link.starts_with("behind/proxy") || link.starts_with("<!DOCTYPE");
            assert!(own, "{path}: {}", &link[..40.min(link.len())]);
        }
    }
}
