//! Invariants of the shipped service files, beyond the schema accepted at runtime.
use cashpilot_catalog::Catalog;
use regex::Regex;
use serde_json::{Value, json};
use std::{fs, path::Path, sync::LazyLock};

#[path = "facts/earnings.rs"]
mod earnings;
#[path = "facts/providers.rs"]
mod providers;
#[path = "facts/schema.rs"]
mod schema;
#[cfg(unix)]
#[path = "facts/start.rs"]
mod start;

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let catalog = Catalog::load(root().join("services")).unwrap();
    assert_eq!(catalog.diagnostics(), []);
    assert!(catalog.services().len() > 50);
    catalog
});
fn entry(slug: &str) -> &'static Value {
    CATALOG
        .get(slug)
        .unwrap_or_else(|| panic!("missing service {slug}"))
        .data()
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn field<'a>(s: &'a Value, key: &str) -> &'a Value {
    list(&s["docker"]["env"])
        .iter()
        .find(|v| v["key"] == key)
        .unwrap_or_else(|| panic!("{} missing {key}", s["slug"]))
}
fn any_text(v: &Value, matches: &impl Fn(&str) -> bool) -> bool {
    match v {
        Value::Object(o) => o.iter().any(|(k, x)| {
            !matches!(k.as_str(), "command" | "entrypoint" | "health_probe") && any_text(x, matches)
        }),
        Value::Array(a) => a.iter().any(|x| any_text(x, matches)),
        Value::String(s) => matches(s),
        _ => false,
    }
}

#[test]
fn dollar_minimums_use_usd_even_for_token_payouts() {
    fn valid(s: &Value) -> bool {
        let minimum = text(&s["payment"]["minimum_payout"]).trim().to_uppercase();
        let c = &s["cashout"];
        c["min_amount"].is_null()
            || !(minimum.starts_with('$') || minimum.contains("USD"))
            || text(&c["currency"]).trim().eq_ignore_ascii_case("USD")
    }
    let mut tokens = 0;
    for svc in CATALOG.services() {
        let s = svc.data();
        assert!(valid(s), "{}", svc.slug());
        if s["cashout"]["currency"]
            .as_str()
            .is_some_and(|c| !c.is_empty() && c != "USD")
        {
            tokens += 1
        }
    }
    assert!(tokens >= 10);
    let mut bad = entry("proxybase-xyz").clone();
    bad["cashout"]["currency"] = json!("USDC");
    assert!(!valid(&bad));
}

#[test]
fn account_flag_is_boolean() {
    let valid = |s: &Value| s["referral"].get("account").is_none_or(Value::is_boolean);
    for svc in CATALOG.services() {
        assert!(valid(svc.data()), "{}", svc.slug())
    }
    assert!(!valid(&json!({"referral":{"account":"false"}})));
}

#[test]
fn no_account_claims_match_the_signup_flow() {
    let re = Regex::new(r"(?i)\bno (?:sign-?up or )?account\b|\bno sign-?up\b").unwrap();
    let claims = |s: &Value, rating: &Value| {
        let mut found = false;
        let mut ok = true;
        for value in [
            "name",
            "category",
            "description",
            "short_description",
            "platforms",
            "disclosure",
            "earnings",
            "payment",
            "cashout",
            "route_refusal",
        ]
        .map(|k| &s[k])
        .into_iter()
        .chain([
            rating,
            &s["docker"]["env"],
            &s["docker"]["setup"],
            &s["referral"]["bonus"],
        ]) {
            found |= any_text(value, &|t| re.is_match(t));
            ok &= !any_text(value, &|t| {
                re.is_match(t) && t.to_lowercase().contains("needed at all")
            });
        }
        (found, ok && (!found || s["referral"]["account"] == false))
    };
    let mut named = Vec::new();
    for svc in CATALOG.visible() {
        let (found, ok) = claims(svc.data(), svc.rating());
        assert!(ok, "{}", svc.slug());
        if found {
            named.push(svc.slug())
        }
    }
    for slug in [
        "anyone-protocol",
        "golem",
        "proxybase-xyz",
        "sentinel-dvpn",
        "sia-hostd",
        "storj",
    ] {
        assert!(named.contains(&slug), "{slug}")
    }
    assert_eq!(
        claims(
            &json!({"docker":{"env":[{"description":"No sign-up"}]}}),
            &Value::Null
        ),
        (true, false)
    );
}

#[test]
fn collector_keys_are_documented_and_hints_are_in_use() {
    const KEYS: &[&str] = &[
        "type",
        "notes",
        "per_node_earnings",
        "credential_hint",
        "credential_lifetime",
        "durable_alternative",
        "quiet_days",
        "node_read",
        "accrual",
        "account_setting_optional",
    ];
    let schema = fs::read_to_string(root().join("services/_schema.yml")).unwrap();
    let block = schema.split_once("# collector:").unwrap().1;
    let end = Regex::new(r"(?m)^# [a-z_]+:")
        .unwrap()
        .find(block)
        .map_or(block.len(), |m| m.start());
    for key in [
        "type",
        "notes",
        "credential_hint",
        "per_node_earnings",
        "quiet_days",
        "accrual",
        "account_setting_optional",
    ] {
        assert!(block[..end].contains(&format!("#   {key}:")), "{key}")
    }
    let valid = |v: &Value| {
        v.as_object()
            .is_none_or(|o| o.keys().all(|key| KEYS.contains(&key.as_str())))
    };
    let mut hints = 0;
    for svc in CATALOG.services() {
        let c = &svc.data()["collector"];
        assert!(valid(c), "{}", svc.slug());
        hints += usize::from(!text(&c["credential_hint"]).is_empty());
    }
    assert!(hints >= 10);
    assert!(!valid(&json!({"credentials":"hidden hint"})));
}

#[test]
fn collector_notes_only_name_endpoints_in_the_live_reader() {
    let endpoint = Regex::new(r"/v\d+/[\w/-]+(?:\.[\w-]+)*").unwrap();
    let agrees =
        |notes: &str, src: &str| endpoint.find_iter(notes).all(|m| src.contains(m.as_str()));
    let mut checked = 0;
    for provider in cashpilot_collectors::PROVIDERS {
        let Some(svc) = CATALOG.get(provider.slug) else {
            continue;
        };
        let notes = text(&svc.data()["collector"]["notes"]);
        if !endpoint.is_match(notes) {
            continue;
        }
        let src = fs::read_to_string(root().join(format!(
            "rust/crates/collectors-live/src/providers/{}.rs",
            provider.slug
        )))
        .unwrap();
        assert!(agrees(notes, &src), "{}", provider.slug);
        checked += 1;
    }
    assert!(checked >= 5);
    assert!(!agrees("/v1/users/tokens", "/v2/users/tokens"));
}

#[test]
fn priorities_are_unique_and_live() {
    fn valid(s: &Value, seen: &mut std::collections::HashSet<u64>) -> bool {
        s["priority"]
            .as_u64()
            .is_none_or(|p| matches!(text(&s["status"]), "active" | "beta") && seen.insert(p))
    }
    let mut seen = std::collections::HashSet::new();
    assert_eq!(CATALOG.services()[0].slug(), "bytelixir");
    for svc in CATALOG.services() {
        assert!(valid(svc.data(), &mut seen), "{}", svc.slug())
    }
    assert!(!valid(entry("bytelixir"), &mut seen));
    assert!(!valid(&json!({"priority":999,"status":"dead"}), &mut seen));
}

#[test]
fn browser_patterns_compile_with_unicode_sets() {
    let script = r#"
 const [fields, cases] = JSON.parse(process.argv[1]);
 for (const [name, pattern] of fields) {
   try {
     const check = new RegExp('^(?:' + pattern + ')$', 'v');
     for (const [sample, expected] of cases[name] || []) {
       if (check.test(sample) !== expected) throw Error('unexpected match');
     }
   } catch (error) {
     console.error(name, error.message);
     process.exitCode = 1;
   }
 }
 "#;
    let cases = json!({"kryptex-pearl.WORKER_NAME":[["rig-2",true],["bad!",false]],"kryptex-pearl.KRYPTEX_EMAIL":[["first.last+mining@example.co.uk",true],["not-an-email",false]]});
    let mut fields = Vec::new();
    for svc in CATALOG.services() {
        for var in list(&svc.data()["docker"]["env"]) {
            if let Some(p) = var["pattern"].as_str() {
                fields.push((format!("{}.{}", svc.slug(), text(&var["key"])), p))
            }
        }
    }
    assert!(fields.len() > 10);
    for key in cases.as_object().unwrap().keys() {
        assert!(fields.iter().any(|(k, _)| k == key), "{key}")
    }
    let run = |fields: Value| {
        std::process::Command::new("node")
            .args(["-e", script, &json!([fields, cases]).to_string()])
            .output()
            .expect("Node.js with RegExp v support")
    };
    let output = run(json!(fields));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let broken = run(json!([["bad.WORKER_NAME", "[a-z-]+"]]));
    assert!(
        !broken.status.success()
            && String::from_utf8_lossy(&broken.stderr).contains("bad.WORKER_NAME")
    );
}
