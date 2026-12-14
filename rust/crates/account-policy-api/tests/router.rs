use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_account_policy_api::{Action, AuditDecision, Caller, Denial, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const OWN: &str = "/api/users/me/password";
const SET: &str = "/api/users/8/password";
const BAD_ID: &str = "/api/users/invalid/password";

fn request(path: &str, uid: i64, role: &str, facts: Value) -> Request<Body> {
    Request::post(path)
        .extension(Caller {
            uid,
            role: role.into(),
        })
        .extension(Fixture(facts))
        .body(Body::empty())
        .unwrap()
}

async fn check(req: Request<Body>, code: u16) -> (Value, AuditDecision) {
    let actor = req.extensions().get::<Caller>().map(|c| c.uid);
    let response = routes().oneshot(req).await.unwrap();
    assert_eq!(response.status().as_u16(), code);
    let decision = *response.extensions().get::<AuditDecision>().unwrap();
    assert_eq!(decision.actor_id, actor);
    assert_eq!(decision.outcome.is_ok(), code == 200);
    let bytes = to_bytes(response.into_body(), 2048).await.unwrap();
    (serde_json::from_slice(&bytes).unwrap(), decision)
}

#[tokio::test]
async fn replay_documented_examples() {
    let block = include_str!("../README.md")
        .split("```json")
        .nth(1)
        .unwrap();
    let rows: Vec<Value> = serde_json::from_str(block.split("```").next().unwrap()).unwrap();
    for row in rows {
        let path = row["path"].as_str().unwrap();
        let req = request(
            path,
            row["caller"]["uid"].as_i64().unwrap(),
            row["caller"]["role"].as_str().unwrap(),
            row["fixture"].clone(),
        );
        assert_eq!(req.method().as_str(), row["method"].as_str().unwrap());
        let (body, decision) = check(req, row["status"].as_u64().unwrap() as u16).await;
        assert_eq!(body, row["response"]);
        assert_eq!(
            decision.action,
            if path == OWN {
                Action::ChangeOwn
            } else {
                Action::SetFor(Some(8))
            }
        );
    }
}

#[tokio::test]
async fn access_precedes_path_and_fixture_validation() {
    for path in [OWN, BAD_ID] {
        let req = Request::post(path).body(Body::empty()).unwrap();
        assert_eq!(
            check(req, 401).await.0,
            json!({"detail":"Not authenticated"})
        );
        for (role, message) in [
            ("reader", "Read-only token"),
            ("fleet", "The fleet key only enrolls workers"),
        ] {
            let req = request(path, 7, role, Value::Null);
            assert_eq!(check(req, 403).await.0, json!({"detail":message}));
        }
    }
    for role in ["writer", "viewer"] {
        let req = request(BAD_ID, 7, role, Value::Null);
        assert_eq!(
            check(req, 403).await.0,
            json!({"detail":"Owner access required"})
        );
    }
    let (body, audit) = check(request(BAD_ID, 7, "owner", Value::Null), 422).await;
    assert_eq!(body["detail"][0]["loc"], json!(["path", "user_id"]));
    assert_eq!(audit.outcome, Err(Denial::InvalidId));
}

#[tokio::test]
async fn self_lookup_and_verdict_order() {
    let req = request(OWN, 0, "owner", json!({"target":null}));
    assert_eq!(
        check(req, 400).await.0,
        json!({"detail":"API-key sessions cannot change a password"})
    );
    let req = request(OWN, 7, "writer", json!({"target":null,"current_ok":false}));
    assert_eq!(check(req, 404).await.0, json!({"detail":"User not found"}));
    for (length, message) in [
        (9, "Password must be at least 10 characters"),
        (10, "New password must differ from the current password"),
    ] {
        let req = request(
            OWN,
            7,
            "writer",
            json!({"target":{"id":7,"role":"writer"},"current_ok":true,"length":length,"differs":false,"status":"applied"}),
        );
        assert_eq!(check(req, 400).await.0, json!({"detail":message}));
    }
}

#[tokio::test]
async fn owner_guard_before_length_and_after_lookup() {
    for uid in [0, -1] {
        let req = request(
            SET,
            uid,
            "owner",
            json!({"target":{"id":8,"role":"owner"},"length":9,"status":"applied"}),
        );
        assert_eq!(check(req, 403).await.1.outcome, Err(Denial::OwnerProtected));
    }
    let mut facts = json!({"target":{"id":8,"role":"viewer"},"length":9,"status":"applied"});
    assert_eq!(
        check(request(SET, 0, "owner", facts.clone()), 400)
            .await
            .1
            .outcome,
        Err(Denial::TooShort)
    );
    facts["length"] = json!(10);
    assert_eq!(
        check(request(SET, 0, "owner", facts.clone()), 200).await.0,
        json!({"status":"password_set"})
    );
    facts["status"] = json!("missing");
    for fixture in [facts, json!({"target":null})] {
        assert_eq!(
            check(request(SET, 0, "owner", fixture), 404)
                .await
                .1
                .outcome,
            Err(Denial::UserMissing)
        );
    }
}

#[tokio::test]
async fn unsupported_or_unbound_input_never_succeeds() {
    let facts = json!({"target":{"id":7,"role":"owner"},"length":10,"current_ok":true,"differs":true,"status":"applied"});
    for key in ["target", "current_ok", "length", "differs", "status"] {
        let mut partial = facts.clone();
        partial.as_object_mut().unwrap().remove(key);
        assert_eq!(
            check(request(OWN, 7, "owner", partial), 501)
                .await
                .1
                .outcome,
            Err(Denial::Unsupported)
        );
    }
    for (key, value) in [
        ("extra", json!(true)),
        ("length", json!(-1)),
        ("status", json!("unknown")),
        ("status", json!({"applied":null})),
        ("target", json!({"id":7,"role":{"owner":null}})),
        ("current_ok", json!(1)),
        ("target", json!({"id":9,"role":"viewer"})),
    ] {
        let mut invalid = facts.clone();
        invalid[key] = value;
        assert_eq!(
            check(request(OWN, 7, "owner", invalid), 422).await.0,
            json!({"detail":"Invalid account policy facts."})
        );
    }
    let mut req = request(OWN, 7, "owner", facts.clone());
    req.extensions_mut().remove::<Fixture>();
    check(req, 501).await;
    let mut req = request(OWN, 7, "owner", facts.clone());
    *req.body_mut() = Body::from("{}");
    check(req, 501).await;
    check(
        request(&format!("{OWN}?extra=1"), 7, "owner", facts.clone()),
        501,
    )
    .await;
    check(request(OWN, 7, "unknown", facts), 501).await;
    let req = request(
        SET,
        7,
        "owner",
        json!({"target":{"id":8,"role":"viewer"},"length":10,"current_ok":true,"status":"applied"}),
    );
    check(req, 422).await;
}

#[tokio::test]
async fn unsupported_method_never_replays_a_decision() {
    let mut req = request(
        SET,
        7,
        "owner",
        json!({"target":{"id":8,"role":"viewer"},"length":10,"status":"applied"}),
    );
    *req.method_mut() = axum::http::Method::GET;
    let response = routes().oneshot(req).await.unwrap();
    assert_eq!(response.status().as_u16(), 405);
    assert!(response.extensions().get::<AuditDecision>().is_none());
}
