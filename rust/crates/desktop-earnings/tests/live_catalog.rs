//! Integration tests for `LiveEarningsCatalog` and `DesktopOverlay`.
//!
//! Covers:
//! - Every service referral link and code matches `services/**/*.yml`
//! - Every service referral link and code matches the recorded referral fixture
//! - Mysterium carries its `referral.account_fields`
//! - Live ratings from `services/_ratings.yml` are populated (not `"Not rated yet"`)
//! - Desktop overlay safety rules: fixed field list (`native`, `guest`), no `referral`,
//!   no unknown services, no field collision with shared file, server ignores overlay
//! - `guest.refused` refuses `honeygain`, `uprock`, `spide`, `noderr` for Secure VM
//!   and unreadable/unparseable overlay fails closed (refuses ALL apps)
//! - Every live (`active`/`beta`) service Docker image is pinned with `@sha256:`

use cashpilot_catalog::Catalog;
use cashpilot_desktop_earnings::{
    DesktopOverlay, EarningsCatalog, GuestPolicy, LiveEarningsCatalog, OVERLAY_ALLOWED_FIELDS,
    OverlayError,
};
use cashpilot_desktop_obligations::{Rule, When};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("repo root")
}

fn services_dir() -> PathBuf {
    repo_root().join("services")
}

fn overlay_append_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("catalog-overlay/append")
}

fn load_live_catalog() -> LiveEarningsCatalog {
    let shared = Arc::new(Catalog::load(services_dir()).expect("load shared catalog"));
    LiveEarningsCatalog::new(shared, Some(&overlay_append_dir()))
}

fn walk_service_yaml_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read_dir services") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('_') {
            continue;
        }
        if path.is_dir() {
            walk_service_yaml_files(&path, out);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yml" | "yaml")
        ) {
            out.push(path);
        }
    }
}

/// Every service's `signup_url` and `referral_code` in `LiveEarningsCatalog`
/// matches the raw YAML in `services/**/*.yml` verbatim.
#[test]
fn every_referral_link_and_code_matches_yaml() {
    let cat = load_live_catalog();
    let mut files = Vec::new();
    walk_service_yaml_files(&services_dir(), &mut files);
    files.sort();
    let mut service_count = 0usize;

    for path in &files {
        let raw = fs::read(path).expect("read service yaml");
        let doc: Value = serde_norway::from_slice(&raw).expect("parse service yaml");
        let Some(slug) = doc.get("slug").and_then(|v| v.as_str()) else {
            continue;
        };
        service_count += 1;
        let expected_url = doc
            .pointer("/referral/signup_url")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let expected_code = doc
            .pointer("/referral/code")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let meta = cat
            .get(slug)
            .unwrap_or_else(|| panic!("missing service {slug} in LiveEarningsCatalog"));
        assert_eq!(
            meta.signup_url, expected_url,
            "referral signup_url mismatch for {slug}"
        );
        assert_eq!(
            meta.referral_code, expected_code,
            "referral code mismatch for {slug}"
        );
    }
    assert_eq!(
        service_count, 81,
        "expected 81 service YAML files, found {service_count}"
    );
}

/// Every service's referral link and code matches the recorded referral
/// fixture with zero missing, extra, or changed entries.
#[test]
fn referral_fixture_matches_catalog() {
    let cat = load_live_catalog();
    let fixture_raw = include_str!("fixtures/referrals.json");
    let fixture: BTreeMap<String, Value> =
        serde_json::from_str(fixture_raw).expect("parse referrals.json");
    assert_eq!(
        fixture.len(),
        81,
        "expected 81 services in referral fixture"
    );

    let live_list = cat.list();
    let live_by_slug: BTreeMap<String, _> =
        live_list.into_iter().map(|m| (m.slug.clone(), m)).collect();

    let missing: Vec<&String> = fixture
        .keys()
        .filter(|slug| !live_by_slug.contains_key(*slug))
        .collect();
    let extra: Vec<&String> = live_by_slug
        .keys()
        .filter(|slug| !fixture.contains_key(*slug))
        .collect();
    assert!(
        missing.is_empty(),
        "services present in fixture missing from live catalog: {missing:?}"
    );
    assert!(
        extra.is_empty(),
        "extra services in live catalog not in fixture: {extra:?}"
    );

    for (slug, expected) in &fixture {
        let expected_url = expected
            .get("signup_url")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let expected_code = expected.get("code").and_then(|v| v.as_str()).unwrap_or("");
        let meta = &live_by_slug[slug];
        assert_eq!(
            meta.signup_url, expected_url,
            "referral signup_url drifted from fixture for {slug}"
        );
        assert_eq!(
            meta.referral_code, expected_code,
            "referral code drifted from fixture for {slug}"
        );
    }
}

/// Mysterium carries `referral.account_fields = ["email", "password"]` (what they decide:
/// `tests/in_use.rs`); known providers carry their live rating from `services/_ratings.yml`
/// instead of `"Not rated yet"`.
#[test]
fn mysterium_referral_account_fields_and_live_ratings() {
    let cat = load_live_catalog();
    let myst = cat.get("mysterium").expect("mysterium meta");
    assert_eq!(
        myst.referral_account_fields,
        vec!["email".to_owned(), "password".to_owned()]
    );
    assert!(
        myst.signup_url.contains("referral_code="),
        "mysterium signup_url must keep referral code"
    );

    // Live ratings from `_ratings.yml`: honeygain is rated (not "Not rated yet").
    let hg = cat.get("honeygain").expect("honeygain meta");
    let grade = hg
        .rating
        .get("grade")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !grade.is_empty() && grade != "Not rated yet",
        "expected live rating grade for honeygain from _ratings.yml, got {grade:?}"
    );
}

/// Overlay fixed field list (`native`, `guest`), referral rejection, unknown service
/// rejection, shared-field collision rejection, and server catalog ignoring the overlay.
#[test]
fn overlay_enforces_fixed_fields_no_collision_no_unknown_no_referral_and_server_ignores_it() {
    assert_eq!(OVERLAY_ALLOWED_FIELDS, &["native", "guest"]);

    let shared = Arc::new(Catalog::load(services_dir()).expect("load shared catalog"));

    // Shipped Desktop overlay loads cleanly with all 10 entries.
    let shipped = DesktopOverlay::load(&overlay_append_dir(), &shared).expect("shipped overlay");
    assert_eq!(shipped.len(), 10);

    // Server `cashpilot_catalog::Catalog` ignores the desktop overlay: shared raw docs
    // have no `guest` or `native` injected by the desktop overlay.
    for slug in ["honeygain", "uprock", "spide", "noderr", "wipter", "teneo"] {
        let shared_svc = shared.get(slug).expect("shared service");
        assert!(
            shared_svc.data().get("guest").is_none(),
            "shared catalog must not expose desktop overlay `guest` for {slug}"
        );
        assert!(
            shared_svc.data().get("native").is_none(),
            "shared catalog must not expose desktop overlay `native` for {slug}"
        );
    }

    // 1. Disallowed `referral` field in overlay -> OverlayError::ReferralDisallowed.
    {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("honeygain.yml"),
            "referral:\n  signup_url: https://example.invalid\n",
        )
        .unwrap();
        let err = DesktopOverlay::load(dir.path(), &shared).unwrap_err();
        assert_eq!(
            err,
            OverlayError::ReferralDisallowed {
                slug: "honeygain".to_owned()
            }
        );
    }

    // 2. Disallowed arbitrary field outside fixed list -> OverlayError::DisallowedField.
    {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("honeygain.yml"), "custom_extra: true\n").unwrap();
        let err = DesktopOverlay::load(dir.path(), &shared).unwrap_err();
        assert_eq!(
            err,
            OverlayError::DisallowedField {
                slug: "honeygain".to_owned(),
                field: "custom_extra".to_owned()
            }
        );
    }

    // 3. Unknown service slug -> OverlayError::UnknownService.
    {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("nonexistent-service.yml"),
            "guest:\n  refused: terms\n",
        )
        .unwrap();
        let err = DesktopOverlay::load(dir.path(), &shared).unwrap_err();
        assert_eq!(
            err,
            OverlayError::UnknownService {
                slug: "nonexistent-service".to_owned()
            }
        );
    }

    // 4. Field collision with shared service YAML -> OverlayError::FieldCollision.
    // Copy `services/_categories.yml` + `honeygain.yml` with an added `native:` block.
    {
        let svc_dir = TempDir::new().unwrap();
        let cat_dir = svc_dir.path().join("bandwidth");
        fs::create_dir_all(&cat_dir).unwrap();
        for entry in fs::read_dir(services_dir()).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_file() && entry.file_name().to_string_lossy().starts_with('_') {
                fs::copy(&path, svc_dir.path().join(entry.file_name())).unwrap();
            }
        }
        let mut hg = fs::read_to_string(services_dir().join("bandwidth/honeygain.yml")).unwrap();
        hg.push_str("\nnative:\n  env: []\n");
        fs::write(cat_dir.join("honeygain.yml"), hg).unwrap();
        let mini_shared = Catalog::load(svc_dir.path()).expect("mini shared catalog");

        let ov_dir = TempDir::new().unwrap();
        fs::write(ov_dir.path().join("honeygain.yml"), "native:\n  env: []\n").unwrap();
        let err = DesktopOverlay::load(ov_dir.path(), &mini_shared).unwrap_err();
        assert_eq!(
            err,
            OverlayError::FieldCollision {
                slug: "honeygain".to_owned(),
                field: "native".to_owned()
            }
        );
    }
}

/// `guest.refused` blocks `honeygain`, `uprock` (`terms`), `spide`, `noderr`
/// (`unsigned`) from Secure VM; allowed guest apps (`wipter`, `teneo`, `grass`,
/// `passiveapp`, `theta-edge`) pass; unreadable or unparseable overlay fails closed
/// and blocks ALL apps.
#[test]
fn guest_refused_blocks_four_apps_and_unreadable_overlay_blocks_all() {
    let cat = load_live_catalog();
    let overlay = cat.overlay().expect("valid overlay");

    for (slug, reason) in [
        ("honeygain", "terms"),
        ("uprock", "terms"),
        ("spide", "unsigned"),
        ("noderr", "unsigned"),
    ] {
        assert_eq!(
            overlay.get(slug).map(|e| &e.guest_policy),
            Some(&GuestPolicy::Refused(reason.to_owned())),
            "expected guest.refused={reason} for {slug}"
        );
        let err = cat
            .allow_secure_vm(slug)
            .expect_err(&format!("{slug} must be refused for Secure VM"));
        assert!(
            err.contains(reason),
            "refusal for {slug} should cite reason {reason}, got: {err}"
        );
    }

    for allowed_slug in ["wipter", "teneo", "grass", "passiveapp", "theta-edge"] {
        assert!(
            cat.allow_secure_vm(allowed_slug).is_ok(),
            "{allowed_slug} should be allowed for Secure VM"
        );
    }

    // Unreadable / missing overlay directory -> fail-closed: NO app allowed.
    let shared = Arc::new(Catalog::load(services_dir()).expect("shared catalog"));
    let missing_dir = TempDir::new().unwrap();
    let missing_path = missing_dir.path().join("does-not-exist");
    assert!(DesktopOverlay::load(&missing_path, &shared).is_err());
    let fail_closed_missing = LiveEarningsCatalog::new(Arc::clone(&shared), Some(&missing_path));
    for slug in ["wipter", "teneo", "honeygain", "uprock"] {
        assert!(
            fail_closed_missing.allow_secure_vm(slug).is_err(),
            "missing overlay must refuse {slug}"
        );
    }

    // Unparseable YAML in overlay -> fail-closed: NO app allowed.
    let bad_dir = TempDir::new().unwrap();
    fs::write(bad_dir.path().join("wipter.yml"), "guest: [unclosed\n").unwrap();
    assert!(DesktopOverlay::load(bad_dir.path(), &shared).is_err());
    let fail_closed_parse = LiveEarningsCatalog::new(shared, Some(bad_dir.path()));
    for slug in ["wipter", "teneo", "honeygain"] {
        assert!(
            fail_closed_parse.allow_secure_vm(slug).is_err(),
            "unparseable overlay must refuse {slug}"
        );
    }
}

/// Every live (`active` / `beta`) service with a Docker image has it pinned by `@sha256:`.
#[test]
fn every_live_service_image_is_pinned() {
    let mut files = Vec::new();
    walk_service_yaml_files(&services_dir(), &mut files);
    files.sort();

    let mut checked = 0usize;
    for path in &files {
        let raw = fs::read(path).expect("read service yaml");
        let doc: Value = serde_norway::from_slice(&raw).expect("parse service yaml");
        let status = doc.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if status != "active" && status != "beta" {
            continue;
        }
        let image = doc
            .pointer("/docker/image")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if image.is_empty() {
            continue;
        }
        let slug = doc.get("slug").and_then(|v| v.as_str()).unwrap_or("?");
        assert!(
            image.contains("@sha256:"),
            "live service {slug} ({status}) has unpinned image: {image}"
        );
        checked += 1;
    }
    assert!(
        checked > 20,
        "expected at least 20 live Docker images checked, got {checked}"
    );
}

#[test]
fn invalid_guest_refuses_every_service() {
    let shared = Arc::new(Catalog::load(services_dir()).unwrap());
    let dir = TempDir::new().unwrap();
    fs::copy(
        overlay_append_dir().join("depin/grass.yml"),
        dir.path().join("grass.yml"),
    )
    .unwrap();
    for bad in [
        "refused: terms\n  refused: unsigned",
        "refused: true",
        "refused: [terms]",
        "refused:",
        "Refused: terms",
        "windows:",
        "windows: {process: false}",
        "typo: true",
    ] {
        fs::write(dir.path().join("wipter.yml"), format!("guest:\n  {bad}\n")).unwrap();
        let live = LiveEarningsCatalog::new(shared.clone(), Some(dir.path()));
        assert!(
            live.overlay().is_err() && live.allow_secure_vm("grass").is_err(),
            "{bad}"
        );
    }
    fs::write(dir.path().join("wipter.yml"), "guest: {refused: terms}").unwrap();
    fs::create_dir(dir.path().join("extra")).unwrap();
    fs::copy(
        overlay_append_dir().join("depin/wipter.yml"),
        dir.path().join("extra/wipter.yml"),
    )
    .unwrap();
    assert!(DesktopOverlay::load(dir.path(), &shared).is_err());
}

#[test]
fn a_custom_service_does_not_replace_a_shipped_one() {
    let live = load_live_catalog();
    let count = live.list().len();
    live.upsert_custom(live.get("honeygain").unwrap());
    assert_eq!(live.list().len(), count);
}

#[test]
fn custom_services_can_be_upserted_replaced_and_removed() {
    let live = load_live_catalog();
    let base_count = live.list().len();
    let box_meta = cashpilot_desktop_earnings::ServiceMeta {
        slug: "custom-box".into(),
        name: "Box".into(),
        status: "active".into(),
        ..Default::default()
    };
    live.upsert_custom(box_meta);
    assert_eq!(live.list().len(), base_count + 1);
    let got = live.get("custom-box").unwrap();
    assert_eq!(got.name, "Box");
    assert!(got.custom);

    // Removing a shipped slug is a no-op.
    live.remove_custom("honeygain");
    assert!(live.get("honeygain").is_some());

    live.remove_custom("custom-box");
    assert!(live.get("custom-box").is_none());
    assert_eq!(live.list().len(), base_count);

    live.set_custom(vec![
        cashpilot_desktop_earnings::ServiceMeta {
            slug: "custom-one".into(),
            name: "One".into(),
            status: "active".into(),
            ..Default::default()
        },
        live.get("honeygain").unwrap(),
    ]);
    assert_eq!(live.list().len(), base_count + 1);
    assert_eq!(live.get("custom-one").unwrap().name, "One");
    assert!(live.get("custom-one").unwrap().custom);

    live.set_custom(Vec::new());
    assert!(live.get("custom-one").is_none());
    assert_eq!(live.list().len(), base_count);
}

#[test]
fn packaged_overlay() {
    let live = LiveEarningsCatalog::new(Arc::new(Catalog::load(services_dir()).unwrap()), None);
    assert_eq!(live.overlay().unwrap().len(), 10);
    live.allow_secure_vm("grass").unwrap();
}

#[test]
fn required_spaces_are_blank() {
    let live = load_live_catalog();
    assert!(!live.required_credentials_met(
        "proxylite",
        &BTreeMap::from([("USER_ID".into(), "   ".into())])
    ));
}

/// Every obligation in the service files arrives whole: a rule that is dropped, or a
/// field that is lost under another name, is a reminder the user never gets.
#[test]
fn every_obligation_arrives_with_all_its_fields() {
    let cat = load_live_catalog();
    let mut files = Vec::new();
    walk_service_yaml_files(&services_dir(), &mut files);
    let mut count = 0;
    const RULE: [&str; 10] = [
        "id",
        "action",
        "title",
        "loss",
        "how",
        "url",
        "when",
        "warn_days",
        "source",
        "checked",
    ];
    const WHEN: [&str; 6] = ["date", "every", "on", "due_days", "since", "days"];
    for path in files {
        let raw: Value = serde_norway::from_slice(&fs::read(&path).unwrap()).unwrap();
        let slug = raw["slug"].as_str().unwrap();
        let written = raw["obligations"].as_array().cloned().unwrap_or_default();
        let read = cat.get(slug).unwrap().obligations;
        assert_eq!(read.len(), written.len(), "{slug}");
        for (rule, raw) in read.iter().zip(&written) {
            count += 1;
            // The app ignores a name that it does not know, so a misspelled one is found here.
            let names =
                |v: &Value| -> Vec<String> { v.as_object().unwrap().keys().cloned().collect() };
            for name in names(raw) {
                assert!(RULE.contains(&name.as_str()), "{slug}: {name}");
            }
            for name in names(&raw["when"]) {
                assert!(WHEN.contains(&name.as_str()), "{slug}: when.{name}");
            }
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            let days = |v: &Value| v.as_i64().unwrap_or_default();
            let when = &raw["when"];
            let expected = Rule {
                id: text(&raw["id"]),
                action: text(&raw["action"]),
                title: text(&raw["title"]),
                loss: text(&raw["loss"]),
                how: text(&raw["how"]),
                url: text(&raw["url"]),
                when: When {
                    date: text(&when["date"]),
                    every: text(&when["every"]),
                    on: days(&when["on"]),
                    due_days: days(&when["due_days"]),
                    since: text(&when["since"]),
                    days: days(&when["days"]),
                },
                warn_days: raw["warn_days"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(days)
                    .collect(),
                source: text(&raw["source"]),
                checked: text(&raw["checked"]),
            };
            assert_eq!(rule, &expected, "{slug}");
        }
    }
    assert!(count >= 7, "only {count} obligations found");

    let myst = &cat.get("mysterium").unwrap().obligations[0];
    assert_eq!((myst.when.on, myst.when.due_days), (1, 30));
    assert_eq!(myst.warn_days, [30, 7]);
}

/// The stall check of every service file arrives, with its own numbers.
#[test]
fn every_traffic_stall_block_arrives() {
    use cashpilot_desktop_earnings::stall::{TrafficStall, spec_of};
    let cat = load_live_catalog();
    let honeygain = cat.get("honeygain").unwrap();
    assert_eq!(
        honeygain.traffic_stall,
        Some(TrafficStall {
            share: 0.05,
            peer_min_mb_per_hour: 10.0,
            hours: 12,
        })
    );
    for svc in cat.shared_catalog().services() {
        let declared = svc.data().pointer("/docker/traffic_stall").is_some();
        let read = spec_of(cat.get(svc.slug()).unwrap().traffic_stall).is_some();
        assert_eq!(read, declared, "{}", svc.slug());
    }
}
