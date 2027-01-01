use super::*;
use chrono::{NaiveDate, Utc};

fn sample() -> Value {
    json!({"slug":"acme","name":"Acme","category":"bandwidth","description":"Example","status":"active","docker":{"image":""},"website":"https://www.acme.io","cashout":{"dashboard_url":"https://dash.acme.io/pay"},"referral":{"signup_url":"https://join.acme.io/?ref=x"}})
}

fn load(s: &Value) -> Catalog {
    let bytes = serde_json::to_vec(s).unwrap();
    Catalog::load_entries([("bandwidth/acme.yml".into(), bytes.as_slice())], None).unwrap()
}
fn rejected(s: &Value) {
    let c = load(s);
    assert!(
        c.services().is_empty() && !c.diagnostics().is_empty(),
        "accepted {s}"
    );
}

#[test]
fn each_document_has_one_value_per_key() {
    fn unique(src: &[u8]) -> bool {
        serde_norway::from_slice::<serde_norway::Value>(src).is_ok()
    }
    for svc in CATALOG.services() {
        assert!(unique(svc.source()), "{}", svc.slug())
    }
    assert!(!unique(b"docker:\n  image: one\n  image: two\n"));
}
#[test]
fn file_names_and_docker_fields_are_complete() {
    fn valid(s: &Value, stem: &str) -> bool {
        s["slug"] == stem
            && s.get("website").is_some()
            && s["docker"].get("image").is_some()
            && list(&s["docker"]["volumes"]).iter().all(Value::is_string)
    }
    let mut names = std::collections::HashSet::new();
    for svc in CATALOG.services() {
        assert!(
            valid(
                svc.data(),
                svc.path().file_stem().unwrap().to_str().unwrap()
            ),
            "{}",
            svc.slug()
        );
        assert!(names.insert(svc.slug()), "duplicate {}", svc.slug());
    }
    assert!(!valid(&sample(), "other"));
    let mut bad = sample();
    bad["docker"]["volumes"] = json!([1]);
    assert!(!valid(&bad, "acme"));
    bad["docker"] = json!({});
    assert!(!valid(&bad, "acme"));
}

#[test]
fn priority_is_a_positive_integer() {
    let mut s = sample();
    s["priority"] = json!(3);
    assert!(load(&s).get("acme").is_some());
    for v in [json!("high"), json!(0), json!(-1), json!(true)] {
        s["priority"] = v;
        rejected(&s)
    }
}

#[test]
fn image_overrides_use_catalog_families() {
    let mut s = sample();
    s["docker"]["image_by_arch"] = json!({"arm64":"a","arm":"b","amd64":"c"});
    assert!(load(&s).get("acme").is_some());
    for v in [
        json!("image"),
        json!(["arm64"]),
        json!({"arm64":7}),
        json!({"3":"x"}),
        json!({"aarch64":"x"}),
        json!({"linux/arm64":"x"}),
        json!({"ARM64":"x"}),
    ] {
        s["docker"]["image_by_arch"] = v;
        rejected(&s)
    }
}

#[test]
fn payout_verification_discloses_only_quarter_and_method() {
    let mut s = sample();
    for (q, m) in [
        ("2026-Q1", "crypto"),
        ("2026-Q4", "fiat"),
        ("2027-Q2", "crypto"),
    ] {
        s["payout_verified"] = json!({"quarter":q,"method":m});
        assert!(load(&s).get("acme").is_some());
    }
    for v in list(&json!([
        "2026-Q4",
        null,
        {"quarter":"2026-Q4"},
        {"method":"crypto"},
        {"quarter":"2026-Q5","method":"crypto"},
        {"quarter":"2026-11","method":"crypto"},
        {"quarter":"2026-Q4","method":"paypal"},
        {"quarter":"2026-Q4","method":"crypto","amount":"$20"},
        {"quarter":"2026-Q4","method":"crypto","tx_hash":"example"},
        {"quarter":"2026-Q4","method":"fiat","usd":15.5}
    ])) {
        s["payout_verified"] = v.clone();
        rejected(&s);
    }
}
#[test]
fn payout_unverified_is_boolean() {
    for v in [json!("true"), json!("yes"), json!(1), Value::Null] {
        let mut s = sample();
        s["payout_unverified"] = v;
        rejected(&s)
    }
}

#[test]
fn miners_require_pinned_images_fee_source_and_hosting_note() {
    let mut s = sample();
    s["category"] = json!("mining");
    let x = entry("xmrig");
    s["docker"]["image"] = x["docker"]["image"].clone();
    s["requirements"] = json!({"hosting_note":"Check terms."});
    rejected(&s);
    s["mining"] = x["mining"].clone();
    s["mining"]["dev_fee_percent"] = json!(0);
    assert!(load(&s).get("acme").is_some());
    for patch in list(&json!([
        {"dev_fee_percent":null},
        {"dev_fee_percent":true},
        {"dev_fee_percent":"1"},
        {"dev_fee_percent":-1},
        {"dev_fee_percent":11},
        {"hardware":"cpu"},
        {"dev_fee_source":"http://example.com"},
        {"dev_fee_source":"https://["},
        {"pool_fee_note":0}
    ])) {
        let mut bad = s.clone();
        bad["mining"]
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        rejected(&bad);
    }
    let mut bad = s.clone();
    bad["mining"]
        .as_object_mut()
        .unwrap()
        .remove("dev_fee_percent");
    rejected(&bad);
    for invalid in [".nan", ".inf"] {
        let raw = serde_norway::to_string(&s)
            .unwrap()
            .replace("dev_fee_percent: 0", &format!("dev_fee_percent: {invalid}"));
        assert!(raw.contains(invalid));
        assert!(
            Catalog::load_entries([("mining/acme.yml".into(), raw.as_bytes())], None)
                .unwrap()
                .services()
                .is_empty()
        );
    }
    bad = s.clone();
    bad["requirements"] = json!({});
    rejected(&bad);
    s["docker"]["image_by_arch"] = json!({"arm64":"example/miner:1.2.3"});
    rejected(&s);
}

#[test]
fn dated_obligations_expire_after_thirty_days() {
    fn expired(when: &Value, now: NaiveDate) -> bool {
        when.get("date")
            .is_some_and(|d| (now - text(d).parse::<NaiveDate>().unwrap()).num_days() > 30)
    }
    let date = json!({"date":"2027-01-22"});
    assert!(!expired(&date, "2027-02-21".parse().unwrap()));
    assert!(expired(&date, "2027-02-22".parse().unwrap()));
    let today = Utc::now().date_naive();
    for svc in CATALOG.services() {
        if let Some(rules) = svc.data().get("obligations") {
            assert!(!list(rules).is_empty(), "{}", svc.slug());
            for r in list(rules) {
                assert!(!expired(&r["when"], today), "{} {}", svc.slug(), r["id"])
            }
        }
    }
}

#[test]
fn invalid_or_duplicate_obligations_leave_the_valid_reminder() {
    let rule = json!({"id":"claim-thing","action":"claim","title":"Claim your thing","loss":"The provider keeps it.","url":"https://app.acme.io/claim","when":{"date":"2027-01-22"},"source":"https://acme.io/terms","checked":"2026-11-24"});
    let mut s = sample();
    for url in [
        "https://acme.io/x",
        "https://dash.acme.io/pay",
        "https://join.acme.io/y",
    ] {
        s["obligations"] = json!([rule]);
        s["obligations"][0]["url"] = json!(url);
        let c = load(&s);
        assert_eq!(c.diagnostics(), []);
        assert_eq!(
            c.get("acme").unwrap().data()["obligations"],
            s["obligations"]
        );
    }
    let when: Value = serde_norway::from_str("{every: month, on: 1, due_days: 30}").unwrap();
    s["obligations"][0]["when"] = when;
    assert_eq!(
        load(&s).get("acme").unwrap().data()["obligations"][0]["when"]["on"],
        1
    );
    for change in list(&json!([
        {"id":"claim-thing"},
        {"action":"check"},
        {"id":"Claim_Thing"},
        {"title":"x".repeat(81)},
        {"title":"Claim {amount}"},
        {"loss":"Lost <b>forever</b>"},
        {"how":"Use {{ link }}"},
        {"url":"https://acme-claim.io/drop"},
        {"url":"http://app.acme.io/claim"},
        {"source":"acme.io/terms"},
        {"checked":"24 Nov 2026"},
        {"when":{"date":"2027-02-30"}},
        {"when":{"date":"2027-01-22","since":"last_payout","days":3}},
        {"when":{"since":"first_login","days":30}},
        {"when":{"since":"last_payout","days":0}},
        {"when":{"every":"month","on":31,"due_days":30}},
        {"when":{"every":"week","on":1,"due_days":3}},
        {"warn_days":[7,30]},
        {"warn_days":[30,30]},
        {"warn_days":[30,-1]},
        {"warn_days":[]}
    ])) {
        let mut bad = rule.clone();
        bad["id"] = json!("second");
        bad.as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        s["obligations"] = json!([rule, bad]);
        let c = load(&s);
        assert_eq!(c.diagnostics().len(), 1, "{change}");
        assert_eq!(
            c.get("acme").unwrap().data()["obligations"],
            json!([rule]),
            "{change}"
        );
    }
}

#[test]
fn daily_reward_requires_dated_terms_and_an_own_domain_for_dashboard_claims() {
    let mut s = sample();
    let reward = json!({"exists":true,"what":"A prize once a day.","window":"day","claim":"dashboard","url":"https://dash.acme.io/pot","checked":"2026-12-09","auto_claim":{"verdict":"forbidden","source":"https://acme.io/terms","clause":"no bots","checked":"2026-12-09"}});
    let check = |s: &Value, valid: bool| {
        let c = load(s);
        let kept = c.get("acme").unwrap().data().get("daily_reward");
        assert_eq!(kept.is_some(), valid, "{}", s["daily_reward"]);
        assert_eq!(c.diagnostics().is_empty(), valid);
    };
    s["daily_reward"] = reward.clone();
    check(&s, true);
    for patch in list(&json!([
        {"exists":"yes"},
        {"what":""},
        {"what":"x".repeat(161)},
        {"what":"Claim at {url}"},
        {"what":"<b>prize</b>"},
        {"how":"x".repeat(241)},
        {"window":"week"},
        {"window":["day"]},
        {"claim":["dashboard"]},
        {"window":"rolling"},
        {"window":"rolling","hours":0},
        {"window":"rolling","hours":745},
        {"window":"rolling","hours":true},
        {"window":"day","hours":24},
        {"claim":"email"},
        {"url":"http://dash.acme.io/pot"},
        {"url":"https://acme-claim.io/pot"},
        {"checked":"2026-13-01"},
        {"checked":20261209},
        {"source":"http://acme.io/pot"},
        {"auto_claim":null},
        {"auto_claim":"allowed"},
        {"url":"https://[acme.io/pot"},
        {"confidence":"high"}
    ])) {
        s["daily_reward"] = reward.clone();
        s["daily_reward"]
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        check(&s, false);
    }
    for patch in list(&json!([
        {"source":"https://[acme.io/terms"},
        {"verdict":["allowed"]},
        {"verdict":"maybe"},
        {"source":"https://"},
        {"checked":"yesterday"},
        {"clause":"x".repeat(401)},
        {"override":true}
    ])) {
        s["daily_reward"] = reward.clone();
        s["daily_reward"]["auto_claim"]
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        check(&s, false);
    }
    for bad in [json!("yes"), json!(["exists"]), Value::Null] {
        s["daily_reward"] = bad;
        check(&s, false)
    }
    s["daily_reward"] = json!({"exists":false,"checked":"2026-12-09"});
    check(&s, true);
    s["daily_reward"]["what"] = json!("x");
    check(&s, false);
    s["daily_reward"] = reward.clone();
    s["daily_reward"].as_object_mut().unwrap().remove("url");
    check(&s, false);
    s["daily_reward"]["claim"] = json!("app");
    check(&s, true);
    s["daily_reward"]["auto_claim"]
        .as_object_mut()
        .unwrap()
        .remove("clause");
    check(&s, false);
    for verdict in ["unknown", "allowed"] {
        s["daily_reward"]["auto_claim"]["verdict"] = json!(verdict);
        check(&s, true)
    }
    s["daily_reward"]
        .as_object_mut()
        .unwrap()
        .remove("auto_claim");
    check(&s, false);
    s["daily_reward"] = reward;
    for url in ["https://www.acme.io/pot", "https://dashboard.acme.io/pot"] {
        s["daily_reward"]["url"] = json!(url);
        check(&s, true)
    }
    s["website"] = json!("https://acme.co.uk");
    s["daily_reward"]["url"] = json!("https://attacker.co.uk/pot");
    check(&s, false);
}

#[test]
fn only_mysterium_allows_auto_claim() {
    // Terms reviewed 2026-12-09. A forbidden verdict must retain its actual clause.
    let valid = |s: &Value| {
        (s["daily_reward"]["auto_claim"]["verdict"] == "allowed") == (s["slug"] == "mysterium")
    };
    let mut count = 0;
    for svc in CATALOG.services() {
        count += usize::from(svc.data().get("daily_reward").is_some());
        assert!(valid(svc.data()), "{}", svc.slug());
    }
    assert!(count >= 7);
    let mut bad = entry("honeygain").clone();
    bad["daily_reward"]["auto_claim"]["verdict"] = json!("allowed");
    assert!(!valid(&bad));
}

#[test]
fn translate_daily_instructions_but_keep_the_original_clause() {
    let valid = |strings: &serde_json::Map<String, Value>| {
        ["what", "how"]
            .iter()
            .all(|k| strings.contains_key(&format!("honeygain.daily_reward.{k}")))
            && !strings.keys().any(|k| k.contains("auto_claim"))
    };
    let mut strings = CATALOG.strings();
    assert!(valid(&strings));
    strings.insert(
        "honeygain.daily_reward.auto_claim.clause".into(),
        json!("translated"),
    );
    assert!(!valid(&strings));
}
