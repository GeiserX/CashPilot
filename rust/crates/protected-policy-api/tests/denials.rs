use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_protected_policy_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const SERVICE: &str = "/api/services/demo/test-credentials";
const BACKUP: &str = "/api/payout-registry/demo/backup-export";
const FLEET: &str = "/api/fleet/api-key/reveal";
const EXPORT: &str = "/api/identities/export";
const IDENTITY: &str = "/api/identities/7/reveal";
const WALLET: &str = "/api/services/demo/wallet-seed/reveal";
const VM: &str = "/api/workers/7/secure-vm/commands";
const ENCRYPTION: &str = "/api/settings/encryption-key/reveal";
const ALL: [&str; 8] = [
    SERVICE, BACKUP, FLEET, EXPORT, IDENTITY, WALLET, VM, ENCRYPTION,
];
const OWNER: Option<(&str, i64)> = Some(("owner", 1));
const UNSUPPORTED: &str = "Protected operation unsupported: provider not linked";

async fn denial(path: &str, actor: Option<(&str, i64)>, facts: Value, expected: u16) -> Value {
    let method = if path.starts_with("/api/workers/") {
        "GET"
    } else {
        "POST"
    };
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .unwrap();
    if let Some((role, uid)) = actor {
        request.extensions_mut().insert(Caller {
            uid,
            role: role.into(),
        });
    }
    if !facts.is_null() {
        request.extensions_mut().insert(Fixture(facts));
    }
    let response = routes().oneshot(request).await.unwrap();
    assert!(!response.status().is_success(), "{path}");
    assert_eq!(response.status().as_u16(), expected, "{path}");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body.as_object().unwrap().len(), 1);
    body.get("detail").unwrap().clone()
}

#[tokio::test]
async fn every_route_checks_role_before_observations() {
    for path in ALL {
        assert_eq!(
            denial(path, None, Value::Null, 401).await,
            "Not authenticated"
        );
        for (role, detail) in [
            ("reader", "Read-only token"),
            ("fleet", "The fleet key only enrolls workers"),
            ("viewer", "Owner access required"),
            ("writer", "Owner access required"),
            ("other", "Owner access required"),
        ] {
            assert_eq!(
                denial(path, Some((role, 1)), json!({"unknown":true}), 403).await,
                detail
            );
        }
    }
    for path in [EXPORT, IDENTITY, WALLET] {
        for uid in [0, -1] {
            assert_eq!(
                denial(path, Some(("owner", uid)), Value::Null, 403).await,
                "Sign in to the dashboard as the owner to see device ids"
            );
        }
    }
    assert_eq!(
        denial(FLEET, Some(("owner", 0)), Value::Null, 501).await,
        UNSUPPORTED
    );
}

#[tokio::test]
async fn every_eligible_operation_still_fails_closed() {
    let fixture = json!({
        "public_slug":"demo","known_service":true,"identity_ids":[7],
        "body_object":true,"option_count":1,"critical_state":true,"worker_id":7,
        "wallet_supported":true,"recent_reveals":4,"step_up":"confirmed","ui":"eligible",
        "workers":[{"id":7,"kind":"host","receiving":true,"state_backup":true,
                    "runs_service":true,"wallet_feature":true}]
    });
    for path in ALL {
        assert_eq!(denial(path, OWNER, fixture.clone(), 501).await, UNSUPPORTED);
        assert_eq!(
            denial(path, OWNER, json!({"unexpected":true}), 501).await,
            UNSUPPORTED
        );
    }
}

#[tokio::test]
async fn visibility_and_integer_errors_do_not_echo_request_input() {
    assert_eq!(
        denial(SERVICE, OWNER, json!({"public_slug":"demo"}), 404).await,
        "Unknown service 'demo'"
    );
    assert_eq!(
        denial(SERVICE, OWNER, json!({"public_slug":"other"}), 501).await,
        UNSUPPORTED
    );
    assert_eq!(
        denial(IDENTITY, OWNER, json!({"identity_ids":[8]}), 404).await,
        "No such device id"
    );
    for (path, loc, field) in [
        ("/api/identities/invalid/reveal", "path", "identity_id"),
        (
            "/api/workers/invalid/secure-vm/commands",
            "path",
            "worker_id",
        ),
        (
            "/api/services/demo/wallet-seed/reveal?worker_id=invalid",
            "query",
            "worker_id",
        ),
    ] {
        assert_eq!(
            denial(path, None, Value::Null, 401).await,
            "Not authenticated"
        );
        assert_eq!(
            denial(path, OWNER, Value::Null, 422).await,
            json!([{
                "type":"int_parsing","loc":[loc,field],
                "msg":"Input should be a valid integer, unable to parse string as an integer"
            }])
        );
    }
}

#[tokio::test]
async fn consent_denials_are_structured_and_ordered() {
    let zero = Some(("owner", 0));
    assert_eq!(
        denial(ENCRYPTION, zero, Value::Null, 403).await["error"],
        "step_up_required"
    );
    assert_eq!(
        denial(ENCRYPTION, zero, json!({"step_up":"confirmed"}), 403).await["error"],
        "step_up_api_key"
    );
    for (path, prompt) in [
        (
            ENCRYPTION,
            "The key decrypts every credential CashPilotClub stores. Enter your password to show it.",
        ),
        (
            EXPORT,
            "The download holds every device id in full, and these ids let whoever has them claim the device. Enter your password to continue.",
        ),
        (
            WALLET,
            "Whoever sees the seed phrase can spend this wallet. Enter your password to see it.",
        ),
    ] {
        let mut facts = json!({"public_slug":"demo","body_object":true,"wallet_supported":true,
            "workers":[{"id":7,"kind":"host","receiving":true,"wallet_feature":true}]});
        assert_eq!(
            denial(path, OWNER, facts.clone(), 403).await,
            json!({"error":"step_up_required","message":prompt})
        );
        facts["step_up"] = json!("failed");
        assert_eq!(
            denial(path, OWNER, facts.clone(), 403).await,
            json!({"error":"step_up_failed","message":"The password is not correct."})
        );
        facts["step_up"] = json!("limited");
        assert_eq!(
            denial(path, OWNER, facts, 429).await,
            "Too many login attempts. Try again in a few minutes."
        );
    }
}

#[tokio::test]
async fn backup_validation_precedes_worker_checks() {
    let mut facts = json!({"public_slug":"demo"});
    assert_eq!(
        denial(BACKUP, OWNER, facts.clone(), 400).await,
        "Expected a JSON object."
    );
    facts["body_object"] = json!(true);
    facts["invalid_types"] = json!(true);
    assert_eq!(
        denial(BACKUP, OWNER, facts.clone(), 400).await,
        "The passphrase and the public key must be text."
    );
    facts["invalid_types"] = json!(false);
    for n in [0, 2] {
        facts["option_count"] = json!(n);
        assert_eq!(
            denial(BACKUP, OWNER, facts.clone(), 400).await,
            "Give either a passphrase or a recipient public key, not both."
        );
    }
    facts["option_count"] = json!(1);
    facts["confirmation_required"] = json!(true);
    assert_eq!(
        denial(BACKUP, OWNER, facts.clone(), 400).await,
        "The two passphrases differ. Type it again."
    );
    facts["confirmation_matches"] = json!(true);
    assert_eq!(
        denial(BACKUP, OWNER, facts.clone(), 404).await,
        "This service keeps no irreplaceable state to back up."
    );
    facts["critical_state"] = json!(true);
    assert_eq!(
        denial(BACKUP, OWNER, facts.clone(), 400).await,
        "worker_id must be a number."
    );
    facts["worker_id"] = json!(7);
    facts["workers"] = json!([{"id":7,"kind":"android","runs_service":true}]);
    assert_eq!(
        denial(BACKUP, OWNER, facts.clone(), 404).await,
        "That box does not run this service."
    );
    facts["workers"][0]["kind"] = json!("host");
    assert_eq!(
        denial(BACKUP, OWNER, facts, 409).await,
        "This worker is too old to export backups. Update the worker first."
    );
}

#[tokio::test]
async fn wallet_capability_and_rate_precede_consent() {
    assert_eq!(
        denial(WALLET, OWNER, Value::Null, 422).await,
        json!([{"type":"missing","loc":["body"],"msg":"Field required"}])
    );
    assert_eq!(
        denial(
            WALLET,
            OWNER,
            json!({"body_object":true,"invalid_types":true}),
            422
        )
        .await,
        json!([{"type":"string_type","loc":["body","step_up_password"],"msg":"Input should be a valid string"}])
    );
    let mut facts = json!({"public_slug":"demo","body_object":true,"recent_reveals":5});
    assert_eq!(
        denial(WALLET, OWNER, facts.clone(), 404).await,
        "demo keeps no wallet seed"
    );
    facts["wallet_supported"] = json!(true);
    facts["workers"] = json!([{"id":7,"kind":"desktop","receiving":true}]);
    assert_eq!(
        denial(WALLET, OWNER, facts.clone(), 503).await,
        "No workers online that can receive commands"
    );
    facts["workers"] =
        json!([{"id":7,"kind":"host","receiving":true},{"id":8,"kind":"host","receiving":true}]);
    assert_eq!(
        denial(WALLET, OWNER, facts.clone(), 400).await,
        "worker_id is required (multiple workers online)"
    );
    let explicit = "/api/services/demo/wallet-seed/reveal?worker_id=7";
    denial(explicit, OWNER, facts.clone(), 409).await;
    facts["workers"][0]["wallet_feature"] = json!(true);
    assert_eq!(
        denial(explicit, OWNER, facts, 429).await,
        "Too many seed reveals. Try again in an hour."
    );
}

#[tokio::test]
async fn vm_host_and_ui_classifications_only() {
    assert_eq!(
        denial(VM, OWNER, Value::Null, 404).await,
        "Worker not found"
    );
    for kind in ["desktop", "android", "vm"] {
        assert_eq!(
            denial(VM, OWNER, json!({"workers":[{"id":7,"kind":kind}]}), 400).await,
            "This worker cannot host a Secure VM."
        );
    }
    let mut facts =
        json!({"workers":[{"id":7,"kind":"host","label":1},{"id":8,"kind":"host","label":1}]});
    assert_eq!(
        denial(VM, OWNER, facts.clone(), 409).await,
        "Two workers are called Box 1. Rename one, so that a Secure VM can tell which computer is its host."
    );
    facts["workers"][1]["kind"] = json!("vm");
    for ui in ["invalid", "ipv6", "public_http"] {
        facts["ui"] = json!(ui);
        denial(VM, OWNER, facts.clone(), 400).await;
    }
    facts["workers"][0]["has_vm"] = json!(true);
    assert_eq!(denial(VM, OWNER, facts, 501).await, UNSUPPORTED);
}
