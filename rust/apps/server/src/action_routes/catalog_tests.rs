//! Check the service files through the same helpers that build a real deployment.
use super::{deployment, load_catalog, merge};
use cashpilot_deployment_api::{assess, deploy_risk, drift::shlex_split};
use cashpilot_i18n::Catalog as Messages;
use cashpilot_payouts::{Cashout, Rates, Tier, detect};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

fn entry(slug: &str) -> &'static Value {
    load_catalog()
        .get(slug)
        .unwrap_or_else(|| panic!("missing {slug}"))
        .data()
}
static EN: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../../app/i18n/en.json")).unwrap()
});
fn messages() -> Messages<'static> {
    Messages::web("en", &EN, &EN)
}

fn check(slug: &str, key: &str, value: &str, ok: bool) {
    let d = &entry(slug)["docker"];
    let field = deployment::rows(&d["env"])
        .iter()
        .find(|v| v["key"] == key)
        .unwrap_or_else(|| panic!("{slug} {key}"));
    assert!(field["pattern"].is_string(), "{slug} {key}");
    let vars = BTreeMap::from([(key.to_owned(), value.to_owned())]);
    assert_eq!(
        deployment::validate_vars(d, &vars, "en").is_ok(),
        ok,
        "{slug} {key}: {value}"
    );
}

#[test]
fn deploy_patterns_accept_only_the_documented_values() {
    let one = format!("0x{}", "a".repeat(40));
    let two = format!("0x{}", "B".repeat(40));
    let key = "BEE_WITHDRAWAL_ADDRESSES_WHITELIST";
    for value in [&one, &format!("{one} {two}")] {
        check("swarm-bee", key, value, true)
    }
    for value in [
        format!("{one},{two}"),
        one[1..].to_owned(),
        one[2..].to_owned(),
        one[..41].to_owned(),
    ] {
        check("swarm-bee", key, &value, false)
    }
    for name in [
        "krxExample123",
        "KRXExample123",
        "krxExample123.worker",
        "examplewallet123",
    ] {
        check(
            "kryptex-tari-randomx",
            "KRYPTEX_USERNAME",
            name,
            matches!(name, "krxExample123" | "KRXExample123"),
        );
    }
    for (k, v, ok) in [
        ("WORKER_NAME", "rig-2", true),
        ("WORKER_NAME", "bad!", false),
        ("KRYPTEX_EMAIL", "first.last+mining@example.co.uk", true),
        ("KRYPTEX_EMAIL", "not-an-email", false),
    ] {
        check("kryptex-pearl", k, v, ok);
    }
    // An Ethereum address can share the Cyprus-1 prefix. The guide warns about it.
    check(
        "kryptex-quai",
        "WALLET",
        "0x00000000219ab540356cBB839Cbe05303d7705Fa",
        true,
    );
    for prefix in ["0x013a", "0x0080", "0xabab"] {
        check(
            "kryptex-quai",
            "WALLET",
            &format!("{prefix}{}", "ab".repeat(18)),
            false,
        );
    }
}

fn args(slug: &str, values: &[(&str, &str)]) -> Vec<String> {
    let d = &entry(slug)["docker"];
    let mut env: BTreeMap<_, _> = deployment::rows(&d["env"])
        .iter()
        .map(|v| {
            (
                deployment::text(&v["key"]).to_owned(),
                deployment::text(&v["default"]).to_owned(),
            )
        })
        .collect();
    for &(k, v) in values {
        env.insert(k.to_owned(), v.to_owned());
    }
    let cmd = merge::filled_catalog_command(d["command"].as_str().unwrap(), &env).unwrap();
    shlex_split(&cmd).unwrap()
}

#[test]
fn payout_fields_cannot_replace_the_pool_or_referral() {
    let wallet = format!("4{}", "A".repeat(94));
    check("xmrig", "WALLET", &wallet, true);
    let bad = format!("{wallet} --donate-level=9");
    check("xmrig", "WALLET", &bad, false);
    let cmd = args("xmrig", &[("WALLET", &bad)]);
    assert!(cmd.contains(&"--donate-level=1".into()) && !cmd.contains(&"--donate-level=9".into()));
    for suffix in [
        ".other#someone-else",
        "#someone-else",
        " --url=stratum+tcp://example.org:3333",
    ] {
        check("unmineable", "WALLET", &format!("{wallet}{suffix}"), false)
    }
    check("unmineable", "WALLET", &format!("XMR:{wallet}"), false);
    for (k, v) in [
        ("WORKER_NAME", "rig#someone-else"),
        ("WORKER_NAME", "rig.two"),
        ("PAYOUT_COIN", "XMR:other"),
        ("PAYOUT_COIN", "X"),
    ] {
        check("unmineable", k, v, false)
    }
    let address = format!("0x{}", "ab".repeat(20));
    let cmd = args(
        "unmineable",
        &[
            ("PAYOUT_COIN", "SHIB"),
            ("WALLET", &address),
            ("WORKER_NAME", "rig-1"),
        ],
    );
    assert_eq!(
        cmd.iter()
            .filter(|v| v.starts_with("--user="))
            .cloned()
            .collect::<Vec<_>>(),
        [format!("--user=SHIB:{address}.rig-1#cashpilot-club")]
    );
}

#[test]
fn srbminer_addresses_and_default_tls_command() {
    let slug = "srbminer-multi";
    let pearl = format!("prl1p{}", "q".repeat(58));
    for address in [
        pearl.clone(),
        format!("Zx{}", "A".repeat(95)),
        format!("R{}", "a".repeat(33)),
    ] {
        check(slug, "WALLET", &address, true)
    }
    for address in [
        format!("{pearl} --algorithm kawpow"),
        format!("{pearl}.other-rig"),
        format!("0x{}", "a".repeat(40)),
    ] {
        check(slug, "WALLET", &address, false)
    }
    for (k, v) in [
        ("WALLET", "--algorithm"),
        ("WALLET", "prl1PQQQQQQQQQ"),
        ("WALLET", "prl1qqqqqqqqqb"),
        ("ALGO", "randomx"),
        ("ALGO", "pearlhash --tls false"),
        ("POOL_URL", "-o:1200"),
        ("POOL_URL", "pool.example:1200 --wallet x"),
        ("POOL_URL", "stratum+tcp://pool.example:1200"),
        ("POOL_TLS", "yes"),
        ("WORKER_NAME", "rig 01"),
    ] {
        check(slug, k, v, false)
    }
    assert_eq!(
        args(slug, &[("WALLET", &pearl), ("WORKER_NAME", "rig-01")]),
        [
            "--disable-cpu",
            "--algorithm",
            "pearlhash",
            "--pool",
            "pearl.herominers.com:1200",
            "--wallet",
            &format!("{pearl}.rig-01"),
            "--tls",
            "true",
            "--log-file",
            "/dev/stdout"
        ]
    );
}

#[test]
fn bitping_redeploy_corrects_the_target_of_the_same_volume() {
    let spec = |path: &str| json!({"image":"bitping/bitpingd","env":{},"volumes":{"bitping-data":{"bind":path,"mode":"rw"}}});
    let d = &entry("bitping")["docker"];
    let catalog = spec(d["volumes"][0].as_str().unwrap().split_once(':').unwrap().1);
    let old = spec("/root/.bitping");
    assert_ne!(old["volumes"], catalog["volumes"]);
    let (merged, _) = merge::merge_recorded_spec(
        &catalog,
        &old,
        &BTreeMap::new(),
        &merge::volume_env_keys_by_target(d),
    );
    assert_eq!(merged["volumes"], spec("/root/.bitpingd")["volumes"]);
}

fn preflight(s: &Value, network: &str) -> Value {
    let f = json!({"workers":[{"id":1,"status":"online","system_info":{"egress_network_type":network}}]});
    assess(s, load_catalog(), &messages(), &f, Some(1), "", None)
}
#[test]
fn residential_only_warns_on_hosting_even_without_an_explicit_vps_flag() {
    let warns = |s: &Value| {
        deployment::rows(&preflight(s, "hosting")["findings"])
            .iter()
            .any(|f| deployment::text(&f["message"]).contains("hosted/VPS server"))
    };
    let mut both = BTreeSet::new();
    let mut count = 0;
    let mut inferred = 0;
    for svc in load_catalog().services() {
        let s = svc.data();
        let req = &s["requirements"];
        if req["residential_ip"] != true {
            continue;
        }
        if req["vps_ip"] == true {
            both.insert(svc.slug());
            assert!(!warns(s), "{}", svc.slug());
        } else {
            count += 1;
            inferred += usize::from(req["vps_ip"].is_null());
            assert!(warns(s), "{}", svc.slug())
        }
    }
    assert_eq!(both, BTreeSet::from(["antgain", "earnfm", "idlepay"]));
    assert!(count >= 20 && inferred > 0);
    for slug in ["packetstream", "honeygain"] {
        assert!(warns(entry(slug)), "{slug}")
    }
    for (req, expected) in [
        (json!({"residential_ip":true,"vps_ip":true}), false),
        (json!({"residential_ip":true}), true),
        (json!({"residential_ip":false}), false),
        (json!({}), false),
        (Value::Null, false),
    ] {
        let mut s = entry("honeygain").clone();
        s["requirements"] = req;
        assert_eq!(warns(&s), expected)
    }
}

#[test]
fn miners_explain_resource_sharing_hosting_and_who_holds_the_payout() {
    let catalog = load_catalog();
    for svc in catalog.services() {
        let s = svc.data();
        let slug = svc.slug();
        if !s["mining"].is_object() || deployment::text(&s["docker"]["image"]).is_empty() {
            continue;
        }
        let risk = deploy_risk(s, &messages());
        assert_eq!(
            risk["mining"]["payout_model"], s["payout"]["model"],
            "{slug}"
        );
        assert_eq!(
            risk["mining"]["dev_fee_percent"], s["mining"]["dev_fee_percent"],
            "{slug}"
        );
        for network in ["hosting", "residential", ""] {
            let out = preflight(s, network);
            assert_eq!(out["blocking"], false, "{slug}");
            assert_eq!(
                deployment::rows(&out["findings"])
                    .iter()
                    .any(|f| f["kind"] == "hosting_note"
                        && f["message"] == s["requirements"]["hosting_note"]),
                network == "hosting",
                "{slug}"
            );
        }
        let out = assess(
            s,
            catalog,
            &messages(),
            &json!({"deployments":[{"slug":slug}]}),
            None,
            "",
            None,
        );
        let mentions = |phrase: &str| {
            deployment::rows(&out["findings"])
                .iter()
                .any(|f| deployment::text(&f["message"]).contains(phrase))
        };
        let gpu = s["requirements"]["gpu"] == true;
        assert_eq!(mentions("only one copy can run"), gpu, "{slug}");
        assert_eq!(mentions("shares its CPU"), !gpu, "{slug}");
        assert!(!mentions("shares the same connection"), "{slug}");
    }
}

#[test]
fn minimums_use_the_coin_and_the_declared_threshold() {
    for (slug, prev, now, amount, below) in [
        ("herominers-prl", 1.25, 0.25, 1.0, 1.24999999),
        ("herominers-quantus", 0.2, 0.05, 0.15, 0.15),
    ] {
        let c = &entry(slug)["cashout"];
        let policy = Cashout {
            min_amount: c["min_amount"].as_f64(),
            currency: c["currency"].as_str().unwrap(),
            ..Default::default()
        };
        let drop = |before| {
            detect(
                Some(before),
                now,
                Some(policy),
                policy.currency,
                None,
                Rates::default(),
            )
        };
        assert_eq!(drop(prev).unwrap().amount, amount, "{slug}");
        assert!(drop(below).is_none(), "{slug}");
    }
    let c = &entry("proxybase-xyz")["cashout"];
    let policy = Cashout {
        min_amount: c["min_amount"].as_f64(),
        currency: c["currency"].as_str().unwrap(),
        ..Default::default()
    };
    assert_eq!(
        policy.min_payout_in("USD", Tier::AfterFirst, Rates::default()),
        Some(1.0)
    );
    let token = Cashout {
        currency: "STORJ",
        min_amount: Some(4.0),
        ..Default::default()
    };
    assert_eq!(
        token.min_payout_in("USD", Tier::AfterFirst, Rates::default()),
        None
    );
    let rates = Rates {
        usd_per_token: &[("STORJ", 0.25)],
        ..Default::default()
    };
    assert_eq!(
        token.min_payout_in("USD", Tier::AfterFirst, rates),
        Some(1.0)
    );
    for pair in [
        ("PRL", "pearl-2"),
        ("QTC", "quantus"),
        ("QUAI", "quai-network"),
        ("RVN", "ravencoin"),
        ("ERG", "ergo"),
        ("XEL", "xelis"),
    ] {
        assert!(
            cashpilot_server_jobs::CRYPTO_IDS.contains(&pair),
            "{pair:?}"
        )
    }
}
