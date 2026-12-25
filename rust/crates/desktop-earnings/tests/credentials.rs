//! K01–K03 vectors from Go `app_credentials_test.go` and
//! `app_credential_check_test.go` at `9aeb83bc`. The clock is 2026-12-09 12:00 UTC.

use cashpilot_desktop_earnings::credentials::{
    CHECK_COOLDOWN, CHECK_OK, CHECK_SLUGS, CHECK_UNSUPPORTED,
};
use cashpilot_desktop_earnings::testing::{Harness, started_with_checker};
use cashpilot_desktop_earnings::{
    CheckResult, EnvField, FakeCredentialChecker, ServiceMeta, store,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use tempfile::TempDir;

/// 2026-12-09T12:00:00Z.
const NOW_MS: i64 = 1_796_817_600_000;

fn env(key: &str, secret: bool) -> EnvField {
    EnvField {
        key: key.into(),
        secret,
        ..Default::default()
    }
}

fn services() -> Vec<ServiceMeta> {
    let svc = |slug: &str, docker_env: Vec<EnvField>| ServiceMeta {
        slug: slug.into(),
        name: slug.into(),
        status: "active".into(),
        docker_env,
        ..Default::default()
    };
    vec![
        svc(
            "honeygain",
            vec![
                env("HONEYGAIN_EMAIL", false),
                env("HONEYGAIN_PASSWORD", true),
            ],
        ),
        svc(
            "traffmonetizer",
            vec![
                env("TRAFFMONETIZER_TOKEN", true),
                env("TRAFFMONETIZER_DEVICE_NAME", false),
            ],
        ),
        svc("vast-ai", vec![env("VAST_API_KEY", true)]),
        svc("earnapp", vec![]),
        svc(
            "iproyal",
            vec![
                env("IPROYALPAWNS_EMAIL", false),
                env("IPROYALPAWNS_PASSWORD", true),
            ],
        ),
    ]
}

fn app(dir: &TempDir) -> (Harness, Arc<FakeCredentialChecker>) {
    let checker = Arc::new(FakeCredentialChecker::default());
    *checker.answer.lock().unwrap() = CheckResult::outcome(CHECK_OK);
    let h = started_with_checker(
        dir.path(),
        services(),
        NOW_MS,
        &[],
        &[],
        Some(Arc::clone(&checker) as Arc<_>),
    );
    (h, checker)
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// A value no secret scanner reads as one: built at run time.
fn invented(tag: &str) -> String {
    ["invented", "test", tag].join("-")
}

fn stored(h: &Harness, slug: &str) -> BTreeMap<String, String> {
    h.desktop.get_credentials(slug).unwrap()
}

#[test]
fn get_credentials_reports_only_presence_for_secrets() {
    let dir = TempDir::new().unwrap();
    let (h, _) = app(&dir);
    let secret = invented("secret");
    h.earnings
        .save_credentials(
            "honeygain",
            &map(&[
                ("HONEYGAIN_EMAIL", "public test setting"),
                ("HONEYGAIN_PASSWORD", &secret),
            ]),
        )
        .unwrap();
    let shown = h.earnings.get_credentials("honeygain").unwrap();
    let encoded = serde_json::to_string(&shown).unwrap();
    assert!(!encoded.contains(&secret));
    let v: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(v["values"]["HONEYGAIN_EMAIL"], "public test setting");
    assert!(v["values"].get("HONEYGAIN_PASSWORD").is_none());
    assert_eq!(v["savedSecrets"]["HONEYGAIN_PASSWORD"], true);
}

#[test]
fn save_keeps_a_blank_secret_and_replaces_a_typed_one() {
    let dir = TempDir::new().unwrap();
    let (h, _) = app(&dir);
    let first = invented("first");
    h.earnings
        .save_credentials(
            "honeygain",
            &map(&[
                ("HONEYGAIN_EMAIL", "a@example.com"),
                ("HONEYGAIN_PASSWORD", &first),
            ]),
        )
        .unwrap();
    h.earnings
        .save_credentials(
            "honeygain",
            &map(&[
                ("HONEYGAIN_EMAIL", "b@example.com"),
                ("HONEYGAIN_PASSWORD", ""),
            ]),
        )
        .unwrap();
    let got = stored(&h, "honeygain");
    assert_eq!(got["HONEYGAIN_PASSWORD"], first);
    assert_eq!(got["HONEYGAIN_EMAIL"], "b@example.com");
    let second = invented("second");
    h.earnings
        .save_credentials(
            "honeygain",
            &map(&[
                ("HONEYGAIN_EMAIL", "b@example.com"),
                ("HONEYGAIN_PASSWORD", &second),
            ]),
        )
        .unwrap();
    assert_eq!(stored(&h, "honeygain")["HONEYGAIN_PASSWORD"], second);
    assert_eq!(h.earnings.explicit_saves("honeygain"), 3);
}

#[test]
fn ordinary_settings_save_keeps_legacy_collector_token() {
    let dir = TempDir::new().unwrap();
    let (h, _) = app(&dir);
    let token = invented("legacy");
    h.earnings
        .save_credentials(
            "traffmonetizer",
            &map(&[
                ("token", &token),
                ("TRAFFMONETIZER_DEVICE_NAME", "old-name"),
            ]),
        )
        .unwrap();
    h.earnings
        .save_credentials(
            "traffmonetizer",
            &map(&[
                ("TRAFFMONETIZER_TOKEN", ""),
                ("TRAFFMONETIZER_DEVICE_NAME", "new-name"),
            ]),
        )
        .unwrap();
    let got = stored(&h, "traffmonetizer");
    assert_eq!(got.get("token"), Some(&token));
    assert_eq!(
        got.get("TRAFFMONETIZER_TOKEN")
            .map(String::as_str)
            .unwrap_or(""),
        ""
    );
    assert_eq!(got["TRAFFMONETIZER_DEVICE_NAME"], "new-name");
}

#[tokio::test]
async fn credential_check_accepts_a_working_login_and_saves_nothing() {
    let dir = TempDir::new().unwrap();
    let (h, checker) = app(&dir);
    let before = stored(&h, "honeygain");
    let got = h
        .earnings
        .test_service_credentials(
            "honeygain",
            &map(&[
                ("HONEYGAIN_EMAIL", "a@example.com"),
                ("HONEYGAIN_PASSWORD", &invented("pw")),
            ]),
        )
        .await
        .unwrap();
    assert_eq!(got.outcome, CHECK_OK);
    assert_eq!(checker.calls.lock().unwrap().len(), 1);
    assert_eq!(stored(&h, "honeygain"), before);
    let rows = h
        .desktop
        .with_store(|s| store::list_latest_earnings(s.connection()))
        .unwrap();
    assert!(rows.is_empty());
    // Go JSON: retryAfter is left out when zero.
    assert_eq!(
        serde_json::to_value(&got).unwrap(),
        serde_json::json!({"outcome":"ok"})
    );
}

#[tokio::test]
async fn credential_check_uses_the_saved_secret_for_a_blank_field() {
    let dir = TempDir::new().unwrap();
    let (h, checker) = app(&dir);
    let saved = invented("saved");
    h.earnings
        .save_credentials(
            "honeygain",
            &map(&[
                ("HONEYGAIN_EMAIL", "old@example.com"),
                ("HONEYGAIN_PASSWORD", &saved),
            ]),
        )
        .unwrap();
    h.earnings
        .test_service_credentials(
            "honeygain",
            &map(&[
                ("HONEYGAIN_EMAIL", "new@example.com"),
                ("HONEYGAIN_PASSWORD", ""),
            ]),
        )
        .await
        .unwrap();
    let calls = checker.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1["HONEYGAIN_EMAIL"], "new@example.com");
    assert_eq!(calls[0].1["HONEYGAIN_PASSWORD"], saved);
}

#[tokio::test]
async fn credential_check_cooldown() {
    let dir = TempDir::new().unwrap();
    let (h, checker) = app(&dir);
    let form = map(&[
        ("HONEYGAIN_EMAIL", "a@example.com"),
        ("HONEYGAIN_PASSWORD", &invented("pw")),
    ]);
    h.earnings
        .test_service_credentials("honeygain", &form)
        .await
        .unwrap();
    h.clock.advance_ms(5_000);
    let got = h
        .earnings
        .test_service_credentials("honeygain", &form)
        .await
        .unwrap();
    assert_eq!(
        (got.outcome.as_str(), got.retry_after),
        (CHECK_COOLDOWN, 15)
    );
    assert_eq!(
        serde_json::to_value(&got).unwrap(),
        serde_json::json!({"outcome":"cooldown","retryAfter":15})
    );
    assert_eq!(checker.calls.lock().unwrap().len(), 1);
    let other = h
        .earnings
        .test_service_credentials("vast-ai", &map(&[("VAST_API_KEY", "k")]))
        .await
        .unwrap();
    assert_ne!(other.outcome, CHECK_COOLDOWN);
    h.clock.advance_ms(15_000);
    let again = h
        .earnings
        .test_service_credentials("honeygain", &form)
        .await
        .unwrap();
    assert_ne!(again.outcome, CHECK_COOLDOWN);
}

#[tokio::test]
async fn credential_check_refuses_a_service_without_a_safe_check() {
    let dir = TempDir::new().unwrap();
    let (h, checker) = app(&dir);
    for slug in ["iproyal", "earnapp", "repocket", "storj", "no-such-service"] {
        let got = h
            .earnings
            .test_service_credentials(
                slug,
                &map(&[
                    ("IPROYALPAWNS_EMAIL", "a@example.com"),
                    ("IPROYALPAWNS_PASSWORD", "pw"),
                ]),
            )
            .await
            .unwrap();
        assert_eq!(got.outcome, CHECK_UNSUPPORTED, "{slug}");
    }
    assert!(checker.calls.lock().unwrap().is_empty());
}

#[test]
fn checkable_services_are_gos_list() {
    assert_eq!(
        CHECK_SLUGS,
        [
            "bitping",
            "grass",
            "honeygain",
            "idlepay",
            "proxyrack",
            "traffmonetizer",
            "vast-ai"
        ]
    );
}

/// Nobody signs in at a provider that ended its service, not even for a check.
#[tokio::test]
async fn credential_check_sends_nothing_for_a_service_that_ended() {
    for (status, outcome, sent) in [("dead", CHECK_UNSUPPORTED, 0), ("broken", CHECK_OK, 1)] {
        let dir = TempDir::new().unwrap();
        let (h, checker) = app(&dir);
        let mut honeygain = services().remove(0);
        honeygain.status = status.into();
        h.catalog.insert(honeygain);
        let form = map(&[
            ("HONEYGAIN_EMAIL", "a@example.com"),
            ("HONEYGAIN_PASSWORD", &invented("pw")),
        ]);
        let got = h.earnings.test_service_credentials("honeygain", &form);
        assert_eq!(got.await.unwrap().outcome, outcome, "{status}");
        assert_eq!(checker.calls.lock().unwrap().len(), sent, "{status}");
    }
}
