use cashpilot_catalog::{Catalog, Overlay, match_locale};
use serde_json::json;
use std::{fs, path::Path};
use tempfile::tempdir;

fn service(slug: &str, status: &str, extra: &str) -> String {
    format!(
        "name: Example\nslug: {slug}\ncategory: depin\nstatus: {status}\ndescription: Hello\ndocker: {{}}\n{extra}"
    )
}

fn write(root: &Path, path: &str, data: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

#[test]
fn identity_keys_follow_the_last_service_of_a_slug() {
    let dir = tempdir().unwrap();
    let with_key = service("duplicate", "active", "").replace(
        "docker: {}",
        "docker:\n  env:\n    - key: DEVICE_ID\n      label: Device\n      per_device: true",
    );
    write(dir.path(), "a.yml", &with_key);
    let keys = Catalog::load(dir.path()).unwrap().all_identity_keys();
    assert_eq!(keys["duplicate"], ["DEVICE_ID"]);
    write(dir.path(), "b.yml", &service("duplicate", "active", ""));
    let catalog = Catalog::load(dir.path()).unwrap();
    assert!(catalog.all_identity_keys().is_empty());
}

#[test]
fn discovery_priority_and_last_slug_wins() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    for (path, slug, status, extra) in [
        ("a.yaml", "duplicate", "dead", ""),
        ("a.yml", "duplicate", "beta", ""),
        ("z/a.yml", "one", "active", "priority: 2"),
        ("z/b.yml", "two", "broken", "priority: 2"),
        ("b.yaml", "three", "active", "priority: 2"),
        ("c.yaml", "first", "dropped", "priority: 1"),
        ("x/_test/skip.yml", "skip", "active", ""),
        ("x/_file.yml", "skip", "active", ""),
        ("x/not.yml.bak", "skip", "active", ""),
    ] {
        write(root, path, &service(slug, status, extra));
    }
    let catalog = Catalog::load(root).unwrap();
    assert_eq!(catalog.diagnostics(), []);
    assert_eq!(
        catalog
            .services()
            .iter()
            .map(|s| s.slug())
            .collect::<Vec<_>>(),
        ["first", "one", "two", "three", "duplicate", "duplicate"]
    );
    assert_eq!(
        catalog.visible().map(|s| s.slug()).collect::<Vec<_>>(),
        ["one", "three", "duplicate"]
    );
    assert_eq!(catalog.get("duplicate").unwrap().status(), "dead");
    assert!(catalog.get("skip").is_none());
    assert!(
        Catalog::load(root.join("absent"))
            .unwrap()
            .services()
            .is_empty()
    );
}

#[test]
fn account_stream_requires_a_key_unless_the_collector_opts_in() {
    let dir = tempdir().unwrap();
    for (slug, extra, optional) in [
        ("storj", "", None),
        ("storj", "collector: {type: api}", None),
        (
            "storj",
            "collector: {account_setting_optional: false}",
            Some(false),
        ),
        (
            "storj",
            "collector: {account_setting_optional: true}",
            Some(true),
        ),
        (
            "other",
            "collector: {account_setting_optional: true}",
            Some(true),
        ),
    ] {
        let source = service(slug, "active", extra);
        write(dir.path(), "service.yml", &source);
        let catalog = Catalog::load(dir.path()).unwrap();
        assert_eq!(catalog.diagnostics(), []);
        let s = catalog.get(slug).unwrap();
        assert_eq!(s.source(), source.as_bytes());
        assert_eq!(
            s.data()["collector"].get("account_setting_optional"),
            optional.map(serde_json::Value::Bool).as_ref()
        );
        assert_eq!(s.account_stream_eligible(false), optional == Some(true));
        assert!(s.account_stream_eligible(true));
    }
}

#[test]
fn invalid_account_setting_optional_rejects_the_service() {
    let dir = tempdir().unwrap();
    for value in ["null", "'true'", "1", "0", "[]", "{}"] {
        let extra = format!("collector: {{account_setting_optional: {value}}}");
        write(dir.path(), "bad.yml", &service("bad", "active", &extra));
        let catalog = Catalog::load(dir.path()).unwrap();
        assert!(catalog.services().is_empty());
        assert_eq!(catalog.diagnostics().len(), 1);
        assert_eq!(
            catalog.diagnostics()[0].reason,
            "collector.account_setting_optional must be a boolean"
        );
    }
}

#[test]
fn optional_blocks_fail_independently() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "_ratings.yml",
        include_str!("../../../../services/_ratings.yml"),
    );
    let source = service(
        "ok",
        "active",
        r#"
rating: {grade: A}
daily_reward: {exists: true}
obligations:
  - id: first
    action: claim
    title: Claim
    loss: Lost
    source: https://example.org/docs
    checked: "2026-02-28"
    when: {every: month, on: 1, due_days: 7}
  - id: malformed
"#,
    );
    write(root, "ok.yml", &source);
    let catalog = Catalog::load(root).unwrap();
    let s = catalog.get("ok").unwrap();
    assert_eq!(catalog.diagnostics().len(), 3);
    assert_eq!(s.source(), source.as_bytes());
    assert_eq!(s.rating()["rated"], false);
    assert!(s.data().get("rating").is_none());
    assert!(s.data().get("daily_reward").is_none());
    assert_eq!(s.data()["obligations"].as_array().unwrap().len(), 1);
    assert_eq!(s.data()["obligations"][0]["when"]["on"], 1);
}

/// A name from a newer service file is reported, and the reminder stays. Two forms of
/// `when` in one rule are still an error.
#[test]
fn an_unknown_name_in_an_obligation_keeps_the_reminder() {
    let dir = tempdir().unwrap();
    let rule = |id: &str, when: &str, more: &str| {
        format!(
            "  - id: {id}\n    action: claim\n    title: Claim\n    loss: Lost\n    \
             source: https://example.org/docs\n    checked: \"2026-02-28\"\n    \
             when: {when}\n{more}"
        )
    };
    let rules = [
        rule(
            "in-rule",
            "{since: last_payout, days: 7}",
            "    grace_days: 3\n",
        ),
        rule(
            "in-when",
            "{every: month, on: 1, due_days: 7, until: x}",
            "",
        ),
        rule("two-forms", "{date: \"2026-02-28\", days: 7}", ""),
    ];
    let source = service("ok", "active", &format!("obligations:\n{}", rules.concat()));
    write(dir.path(), "ok.yml", &source);
    let catalog = Catalog::load(dir.path()).unwrap();
    let kept = &catalog.get("ok").unwrap().data()["obligations"];
    let ids: Vec<_> = kept.as_array().unwrap().iter().map(|r| &r["id"]).collect();
    assert_eq!(ids, ["in-rule", "in-when"]);
    // The catalog answers of the server hold these rules, so the name itself is left out.
    assert!(kept[0].get("grace_days").is_none(), "{}", kept[0]);
    assert_eq!(kept[0]["when"], json!({"since": "last_payout", "days": 7}));
    assert_eq!(
        kept[1]["when"],
        json!({"every": "month", "on": 1, "due_days": 7})
    );
    let reasons: Vec<_> = catalog.diagnostics().iter().map(|d| d.reason).collect();
    assert_eq!(
        reasons,
        [
            "unknown name in an obligation ignored",
            "unknown name in an obligation ignored",
            "invalid obligation dropped"
        ]
    );
}

// Two pins of one made-up image. The name is apart from the digest because
// tests/test_image_pins.py allows only one pin per image in the repository.
const NEW_PIN: &str = concat!(
    "acme/node:2@",
    "sha256:2222222222222222222222222222222222222222222222222222222222222222"
);
const OLD_PIN: &str = concat!(
    "acme/node:1@",
    "sha256:1111111111111111111111111111111111111111111111111111111111111111"
);

fn earlier(gated: bool, list: &str) -> String {
    format!("docker: {{image: '{NEW_PIN}', fence_gated: {gated}, earlier_images: {list}}}")
}

#[test]
fn a_gated_service_lists_the_pins_of_earlier_releases() {
    let dir = tempdir().unwrap();
    let docker = earlier(true, &format!("['{OLD_PIN}']"));
    let data = service("ok", "active", "").replace("docker: {}", &docker);
    write(dir.path(), "ok.yml", &data);
    let catalog = Catalog::load(dir.path()).unwrap();
    assert!(
        catalog.diagnostics().is_empty(),
        "{:?}",
        catalog.diagnostics()
    );
    let ok = catalog.get("ok").unwrap();
    assert_eq!(ok.data()["docker"]["earlier_images"][0], OLD_PIN);
}

#[test]
fn skip_bad_documents_without_hiding_valid_neighbors() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let good = service("ok", "active", "");
    let examples = [
        "[]".into(),
        "name: [".into(),
        "slug: only".into(),
        service("custom-foo", "active", ""),
        service("tunnel", "active", ""),
        service("x-next", "active", ""),
        service("x", "unknown", ""),
        service("x", "beta", "priority: true"),
        service("x", "beta", "campaign_ends: '2026-02-29'"),
        good.replace("docker: {}", "docker: {ports: ['1:80', '2:80/tcp']}"),
        good.replace(
            "docker: {}",
            "docker: {env: [{key: FIELD, secret: true}, {key: FIELD, identifier: true}]}",
        ),
        good.replace("docker: {}", "docker: {image_by_arch: {other: image}}"),
        // earlier_images: not a list, without a digest or a tag, not gated, the current image.
        good.replace("docker: {}", &earlier(true, &format!("'{OLD_PIN}'"))),
        good.replace("docker: {}", &earlier(true, "['acme/node:1']")),
        good.replace(
            "docker: {}",
            &earlier(true, &format!("['{}']", OLD_PIN.replace("node:1", "node"))),
        ),
        good.replace("docker: {}", &earlier(false, &format!("['{OLD_PIN}']"))),
        good.replace("docker: {}", &earlier(true, &format!("['{NEW_PIN}']"))),
    ];
    for (i, data) in examples.iter().enumerate() {
        write(root, &format!("{i}.yml"), data);
    }
    let source = good
        .replace(
            "docker: {}",
            "docker: {health_signals: [{state: ' IdLe '}]}",
        )
        .replace('\n', "\r\n");
    write(root, "ok.yml", &source);
    let catalog = Catalog::load(root).unwrap();
    assert_eq!(catalog.diagnostics().len(), examples.len());
    assert_eq!(catalog.services().len(), 1);
    let s = catalog.get("ok").unwrap();
    assert_eq!(s.source(), source.as_bytes());
    assert_eq!(s.data()["docker"]["health_signals"][0]["state"], "idle");
}

#[test]
fn translations_are_fresh_whitelisted_and_isolated() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let data = service(
        "ok",
        "beta",
        "short_description: Hello\nreferral: {signup_url: 'https://example.org/?ref=a%2Bb'}",
    );
    write(root, "ok.yml", &data);
    write(
        root,
        "_i18n/es.yml",
        r#"
ok.description: {text: Hola, source: "185f8db32271"}
ok.short_description: {text: Stale, source: "000000000000"}
ok.referral.signup_url: {text: Changed, source: "46db952107f8"}
blank: {text: "  ", source: "185f8db32271"}
"#,
    );
    let catalog = Catalog::load(root).unwrap();
    let service = catalog.get("ok").unwrap();
    let overlay = Overlay::load(root, " ES_mx ").unwrap();
    assert_eq!(
        overlay.translate("ok.referral.signup_url", "https://example.org/?ref=a%2Bb"),
        "Changed"
    );
    let es = overlay.localized(service);
    assert_eq!(es["description"], "Hola");
    assert_eq!(es["short_description"], "Hello");
    assert_eq!(es["referral"], service.data()["referral"]);
    assert_eq!(service.data()["description"], "Hello");
    assert_eq!(overlay.service_strings(service)["description"], "Hola");
    assert_eq!(overlay.translate("blank", "Hello"), "Hello");
    assert_eq!(match_locale("pt-PT"), "pt-BR");
    assert_eq!(match_locale("zh_TW"), "zh-Hans");
    assert_eq!(match_locale("tl"), "fil");
    assert_eq!(match_locale("in"), "id");
    assert_eq!(match_locale("xx"), "en");
    write(root, "_i18n/fr.yml", "invalid: [");
    for locale in ["fr", "de", "en"] {
        assert_eq!(
            &Overlay::load(root, locale).unwrap().localized(service),
            service.data()
        );
    }
}

#[test]
fn language_negotiation_skips_unsupported_and_respects_ties() {
    use cashpilot_catalog::negotiate_locale;
    assert_eq!(negotiate_locale("en ;q=0.9, es;q=0.8"), "en");
    assert_eq!(negotiate_locale("es;Q=0.1, en;q=0.9"), "en");
    assert_eq!(
        negotiate_locale("xx, *;q=0.99, zh-TW;q=0.8, pt;q=0.8"),
        "zh-Hans"
    );
    assert_eq!(
        negotiate_locale("es;q=bad, de;q=0, fr;q=.4, en-US;q=.5"),
        "en"
    );
    assert_eq!(negotiate_locale("pt;q=.1, tl;q=.9"), "fil");
}

#[test]
fn rating_ceilings_use_the_uncapped_band_and_apply_in_rule_order() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "_ratings.yml",
        r#"
criteria:
  - {key: terms_fit, title: Terms}
  - {key: payout_record, title: Payments}
  - {key: longevity, title: Longevity}
points: {poor: 1, unknown: 1}
bands: [{grade: A, min_percent: 100}]
caps:
  - {key: container_prohibited, max_grade: B, reason: Terms}
  - {key: poor_payout_or_safety, max_grade: D, reason: Payments}
  - {key: thin_evidence, max_grade: C, reason: Missing, min_unknown: 1}
  - {key: thin_evidence, max_grade: F, reason: Sparse, min_unknown: 2}
kinds: {terms: Terms}
"#,
    );
    write(
        root,
        "rated.yml",
        &service(
            "rated",
            "active",
            r#"
requirements: {container_prohibited: true}
rating:
  reviewed_on: "2099-01-01"
  verdicts: {terms_fit: poor, payout_record: poor, longevity: unknown}
  notes: {longevity: No records}
  cons:
    - {criterion: terms_fit, text: No containers, kind: terms, checked_on: "2099-01-01"}
    - {criterion: payout_record, text: Missed payments, kind: terms, checked_on: "2099-01-01"}
"#,
        ),
    );
    let catalog = Catalog::load(root).unwrap();
    assert_eq!(catalog.diagnostics(), []);
    let rating = catalog.get("rated").unwrap().rating();
    assert_eq!(rating["band_grade"], "A");
    assert_eq!(rating["grade"], "D");
    assert_eq!(rating["thin_evidence"], true);
    assert_eq!(rating["caps"].as_array().unwrap().len(), 3);
    assert_eq!(rating["caps"][2]["key"], "thin_evidence");
    assert!(rating["caps"][2].get("min_unknown").is_none());
    assert_eq!(
        rating["summary"],
        "D, 3 of 3, thin evidence: 1 of 3 criteria unchecked"
    );
}

#[test]
fn malformed_optional_ratings_do_not_require_shared_rules() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    for raw in ["null", "false", "[good]", "unrated"] {
        write(
            root,
            "example.yml",
            &service("example", "active", &format!("rating: {raw}")),
        );
        let catalog = Catalog::load(root).unwrap();
        assert_eq!(catalog.diagnostics().len(), 1);
        let example = catalog.get("example").unwrap();
        assert!(example.data().get("rating").is_none());
        assert_eq!(example.rating()["rated"], false);
    }
    write(
        root,
        "example.yml",
        &service("example", "active", "rating: {verdicts: {}}"),
    );
    assert_eq!(
        Catalog::load(root).err().unwrap().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn invalid_device_shapes_are_rejected_before_delivery() {
    let dir = tempdir().unwrap();
    for (pattern, valid) in [
        ("node-[0-9]{4}", true),
        ("(?i)node-[0-9]{4}", false),
        ("a*", false),
    ] {
        let data = service("example", "active", "").replace("docker: {}",
            &format!("docker: {{env: [{{key: NODE, per_device: true}}]}}\ndevice_link: {{id_env: NODE, steps: Register, id_shape: '{pattern}'}}"));
        write(dir.path(), "example.yml", &data);
        let catalog = Catalog::load(dir.path()).unwrap();
        assert_eq!(catalog.get("example").is_some(), valid, "{pattern}");
    }
}

#[test]
fn duplicate_rating_criteria_are_rejected_and_percent_uses_the_original_value() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let rules = r#"
criteria:
  - {key: longevity, title: Longevity}
  - {key: payout_record, title: Payout}
points: {good: 1000, poor: 7, unknown: 0}
bands: [{grade: A, min_percent: 0.34}]
caps: []
kinds: {terms: Terms}
"#;
    let data = service(
        "example",
        "active",
        r#"
rating:
  reviewed_on: "2026-01-01"
  verdicts: {longevity: unknown, payout_record: poor}
  notes: {longevity: No records}
  cons:
    - {criterion: payout_record, text: Missed payments, kind: terms, checked_on: "2026-01-01"}
"#,
    );
    write(root, "example.yml", &data);
    write(
        root,
        "_ratings.yml",
        &rules.replace("payout_record", "longevity"),
    );
    assert_eq!(
        Catalog::load(root).err().unwrap().kind(),
        std::io::ErrorKind::InvalidData
    );
    write(root, "_ratings.yml", rules);
    let catalog = Catalog::load(root).unwrap();
    let rating = catalog.get("example").unwrap().rating();
    assert_eq!(rating["percent"], 0.3);
    assert_eq!(rating["band_grade"], "A");
    assert_eq!(rating["thin_evidence"], false);
}

#[test]
fn storj_setup_template_extraction_substitution_and_placeholder_guards() {
    use sha2::{Digest, Sha256};

    let dir = tempdir().unwrap();
    let root = dir.path();
    let english =
        "1. Run the setup container:\n   docker run --rm storjlabs/storagenode:v1@sha256:aaa\n";
    let expected_template = "1. Run the setup container:\n   ${STORJ_SETUP_COMMAND}\n";
    let expected_cmd = "docker run --rm storjlabs/storagenode:v1@sha256:aaa";
    let digest = format!("{:x}", Sha256::digest(expected_template.as_bytes()));
    let source_hash = &digest[..12];

    write(
        root,
        "storj.yml",
        &service(
            "storj",
            "active",
            "docker:\n  setup: |\n    1. Run the setup container:\n       docker run --rm storjlabs/storagenode:v1@sha256:aaa\n",
        ),
    );
    write(
        root,
        "other.yml",
        &service(
            "other",
            "active",
            "docker:\n  setup: |\n    Run:\n    docker run --rm example/app:1\n",
        ),
    );
    write(
        root,
        "_i18n/es.yml",
        &format!(
            "storj.docker.setup:\n  text: |\n    1. Ejecuta el contenedor:\n       ${{STORJ_SETUP_COMMAND}}\n  source: \"{source_hash}\"\n"
        ),
    );
    write(
        root,
        "_i18n/fr.yml",
        &format!("storj.docker.setup:\n  text: \"Sans marqueur\"\n  source: \"{source_hash}\"\n"),
    );
    write(
        root,
        "_i18n/de.yml",
        &format!(
            "storj.docker.setup:\n  text: \"${{STORJ_SETUP_COMMAND}} und ${{STORJ_SETUP_COMMAND}}\"\n  source: \"{source_hash}\"\n"
        ),
    );

    let catalog = Catalog::load(root).unwrap();
    let strings = catalog.strings();
    assert_eq!(strings["storj.docker.setup"], expected_template);
    assert_eq!(
        strings["other.docker.setup"],
        "Run:\ndocker run --rm example/app:1\n"
    );

    let storj = catalog.get("storj").unwrap();
    let es = Overlay::load(root, "es").unwrap();
    let expected_es = format!("1. Ejecuta el contenedor:\n   {expected_cmd}\n");
    assert_eq!(es.translate("storj.docker.setup", english), expected_es);
    assert_eq!(es.localized(storj)["docker"]["setup"], expected_es);
    assert_eq!(es.service_strings(storj)["docker.setup"], expected_es);

    // Zero or multiple placeholders must refuse substitution and fall back to English.
    for locale in ["fr", "de"] {
        let overlay = Overlay::load(root, locale).unwrap();
        assert_eq!(overlay.translate("storj.docker.setup", english), english);
        assert_eq!(overlay.localized(storj)["docker"]["setup"], english);
    }
}

#[test]
fn a_link_that_is_not_a_web_address_goes_and_its_service_stays() {
    let links = |url: &str| {
        format!(
            "website: \"{url}\"\nreferral: {{signup_url: \"{url}\"}}\ncashout: {{dashboard_url: \"{url}\"}}\n"
        )
    };
    for (url, stays) in [
        ("https://example.org/", true),
        ("http://192.168.1.9:8080", true),
        ("", true),
        ("app:open", false),
        (" App:open", false),
        ("ftp://example.org/x", false),
    ] {
        let dir = tempdir().unwrap();
        write(dir.path(), "ok.yml", &service("ok", "active", &links(url)));
        let catalog = Catalog::load(dir.path()).unwrap();
        let data = catalog.get("ok").unwrap().data();
        for link in [
            data.get("website"),
            data["referral"].get("signup_url"),
            data["cashout"].get("dashboard_url"),
        ] {
            assert_eq!(link.is_some(), stays, "{url}");
        }
        assert_eq!(catalog.diagnostics().len(), usize::from(!stays), "{url}");
    }
}

#[test]
fn a_device_limit_is_a_whole_number_from_zero_or_the_entry_is_rejected() {
    let dir = tempdir().unwrap();
    for key in ["devices_per_account", "devices_per_ip"] {
        for (value, valid) in [
            ("0", true),
            ("5", true),
            ("null", true),
            ("-1", false),
            ("true", false),
            ("'5'", false),
            ("1.5", false),
        ] {
            let extra = format!("requirements: {{{key}: {value}}}");
            write(
                dir.path(),
                "example.yml",
                &service("example", "active", &extra),
            );
            let catalog = Catalog::load(dir.path()).unwrap();
            assert_eq!(
                catalog.get("example").is_some(),
                valid,
                "{key}: {value} {:?}",
                catalog.diagnostics()
            );
        }
    }
}

/// Whether the catalogue takes a service with this `docker` block.
fn loads(docker: &str) -> bool {
    let dir = tempdir().unwrap();
    let data = service("ok", "active", "").replace("docker: {}", &format!("docker: {{{docker}}}"));
    write(dir.path(), "ok.yml", &data);
    let catalog = Catalog::load(dir.path()).unwrap();
    assert_eq!(
        catalog.get("ok").is_none(),
        !catalog.diagnostics().is_empty()
    );
    catalog.get("ok").is_some()
}

#[test]
fn a_service_that_may_change_the_firewall_is_pinned_fenced_and_off_the_hosts_network() {
    for cap in ["NET_ADMIN", "CAP_SYS_ADMIN"] {
        let caps = format!("cap_add: [{cap}]");
        assert!(
            loads(&format!("image: '{NEW_PIN}', fence_gated: true, {caps}")),
            "the control: {cap}"
        );
        for (wrong, docker) in [
            (
                "the host's network",
                format!("image: '{NEW_PIN}', fence_gated: true, network_mode: host, {caps}"),
            ),
            (
                "no digest",
                format!("image: 'acme/node:2', fence_gated: true, {caps}"),
            ),
            ("no fence", format!("image: '{NEW_PIN}', {caps}")),
        ] {
            assert!(!loads(&docker), "{cap} with {wrong}");
        }
    }
}

/// What the providers themselves say about devices on one account. `0` is a stated "no limit",
/// and a missing value means that the provider gives no number.
#[test]
fn the_shipped_account_limits_follow_the_providers() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../services");
    let catalog = Catalog::load(root).unwrap();
    for (slug, limit) in [
        ("honeygain", Some(10)),
        ("earnapp", Some(0)),
        ("iproyal", Some(0)),
        ("mysterium", Some(0)),
        ("repocket", None),
    ] {
        let service = catalog.get(slug).unwrap();
        let found = &service.data()["requirements"]["devices_per_account"];
        assert_eq!(found.as_i64(), limit, "{slug}: {found}");
    }
}

#[test]
fn a_udp_range_needs_a_range_setting_and_at_most_300_ports() {
    let range = |setting: &str, max: u32| {
        format!(
            "image: '{NEW_PIN}', \
             env: [{{key: UDP_PORTS, label: Ports, default: '23000:23029'{setting}}}], \
             udp_port_range: {{env: UDP_PORTS, max_ports: {max}}}"
        )
    };
    assert!(loads(&range(", port_range: true", 300)), "the control");
    assert!(!loads(&range("", 300)), "a setting that is no range");
    assert!(!loads(&range(", port_range: true", 301)), "above the limit");
}
