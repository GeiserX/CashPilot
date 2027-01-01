use super::*;
use std::collections::BTreeSet;

static TABLE: LazyLock<Value> =
    LazyLock::new(|| serde_norway::from_str(include_str!("providers.yml")).unwrap());
fn table(section: &str) -> &'static serde_json::Map<String, Value> {
    let rows = TABLE[section].as_object().unwrap();
    assert!(!rows.is_empty(), "{section}");
    rows
}
fn guide(slug: &str) -> String {
    fs::read_to_string(root().join(format!("docs/guides/{slug}.md")))
        .unwrap_or_else(|_| panic!("missing guide for {slug}"))
}

#[test]
fn published_provider_facts() {
    for (slug, values) in table("facts") {
        let s = entry(slug);
        for (path, expected) in values.as_object().unwrap() {
            assert_eq!(s.pointer(path), Some(expected), "{slug} {path}");
        }
    }
    let mut bad = entry("bitping").clone();
    bad["cashout"]["min_exclusive"] = json!(false);
    assert_ne!(
        bad.pointer("/cashout/min_exclusive"),
        Some(&TABLE["facts"]["bitping"]["/cashout/min_exclusive"])
    );
}

#[test]
fn provider_explanations() {
    let agrees = |v: &Value, parts: &Value| {
        !list(parts).is_empty()
            && list(parts)
                .iter()
                .all(|p| text(v).contains(p.as_str().unwrap()))
    };
    for (slug, fields) in table("contains") {
        for (path, parts) in fields.as_object().unwrap() {
            assert!(
                agrees(entry(slug).pointer(path).unwrap_or(&Value::Null), parts),
                "{slug} {path}"
            );
        }
    }
    assert!(!agrees(
        &json!("Old payment network"),
        &TABLE["contains"]["nodle"]["/cashout/notes"]
    ));
}

#[test]
fn referral_codes_and_destinations() {
    let pair = |s: &Value| json!([s["referral"]["code"], s["referral"]["signup_url"]]);
    let expected = table("referrals");
    for (slug, values) in expected {
        assert_eq!(&pair(entry(slug)), values, "{slug}");
    }
    for svc in CATALOG.services() {
        if svc.data()["referral"].get("code").is_some() {
            assert!(
                expected.contains_key(svc.slug()),
                "add {} to the referral table",
                svc.slug()
            )
        }
    }
    let bad =
        json!({"referral":{"code":"other","signup_url":"https://pool.kryptex.com/?ref=other"}});
    assert_ne!(pair(&bad), expected["kryptex-pearl"]);
}

#[test]
fn required_reminders() {
    let keeps = |s: &Value, ids: &Value| {
        !list(ids).is_empty()
            && list(ids)
                .iter()
                .all(|id| list(&s["obligations"]).iter().any(|rule| &rule["id"] == id))
    };
    for (slug, ids) in table("reminders") {
        assert!(keeps(entry(slug), ids), "{slug}")
    }
    let mut bad = entry("honeygain").clone();
    bad["obligations"].as_array_mut().unwrap().pop();
    assert!(!keeps(&bad, &TABLE["reminders"]["honeygain"]));
}

#[test]
fn provider_images_and_env_fields() {
    for (slug, repo) in [
        ("traffmonetizer", "traffmonetizer/cli_v2"),
        ("proxybase", "ghcr.io/proxybaseorg/peer-cli"),
        ("proxybase-xyz", "ghcr.io/proxybasehq/proxybase-cli"),
    ] {
        let docker = &entry(slug)["docker"];
        let pin = Regex::new(&format!(
            r"^{}:[A-Za-z0-9_][A-Za-z0-9_.-]{{0,127}}@sha256:[0-9a-f]{{64}}$",
            regex::escape(repo)
        ))
        .unwrap();
        assert!(pin.is_match(text(&docker["image"])), "{slug}");
        assert!(!pin.is_match(&format!("{repo}:v1")));
        assert!(
            list(&docker["platforms"]).contains(&json!("linux/arm64")),
            "{slug}"
        );
    }
    let arch = &entry("traffmonetizer")["docker"]["image_by_arch"];
    assert_eq!(arch.as_object().unwrap().len(), 2);
    for (key, tag) in [("arm64", "arm64v8"), ("arm", "arm32v7")] {
        assert!(
            text(&arch[key]).starts_with(&format!("traffmonetizer/cli_v2:{tag}@sha256:")),
            "{key}"
        )
    }
    for (slug, key, n) in [("repocket", "RP_API_KEY", 1), ("proxybase", "ID", 2)] {
        let s = entry(slug);
        assert_eq!(list(&s["docker"]["env"]).len(), n, "{slug}");
        for flag in ["secret", "required"] {
            assert_eq!(field(s, key)[flag], true, "{slug} {flag}")
        }
    }
    let proxy = entry("proxybase");
    assert_eq!(field(proxy, "NAME")["required"], true);
    assert!(!text(&proxy["website"]).contains("proxybase.io"));
    assert!(!any_text(&proxy["docker"]["env"], &|s| s.contains("proxybase.io")));
    let whitelist = field(entry("swarm-bee"), "BEE_WITHDRAWAL_ADDRESSES_WHITELIST");
    assert_eq!(whitelist["required"], false);
    assert_eq!(whitelist["default"], "");
    let honey = entry("honeygain");
    assert!(honey.get("priority").is_none());
    let page = guide("honeygain");
    assert!(page.contains("| Payment methods | Paypal, Giftcard, Crypto |"));
    assert!(page.contains(&format!(
        "| Minimum payout | {} |",
        text(&honey["payment"]["minimum_payout"])
    )));
}

#[test]
fn credential_hints_survive_the_html_sanitizer() {
    for slug in ["earnapp", "honeygain", "anyone-protocol"] {
        assert!(
            !text(&entry(slug)["collector"]["credential_hint"]).is_empty(),
            "{slug}"
        )
    }
    let tags = Regex::new(r"<\s*([A-Za-z]+)").unwrap();
    let safe = |hint: &str| {
        tags.captures_iter(hint).all(|cap| {
            matches!(
                cap[1].to_lowercase().as_str(),
                "a" | "b" | "code" | "br" | "i" | "strong" | "em"
            )
        }) && hint
            .split_once("<a ")
            .is_none_or(|(_, tail)| !tail.contains("cat /var/lib/anon/fingerprint"))
    };
    assert!(safe(text(
        &entry("anyone-protocol")["collector"]["credential_hint"]
    )));
    assert!(!safe("<div>example</div>"));
    assert!(!safe("<a href='#'>cat /var/lib/anon/fingerprint</a>"));
}

#[test]
fn retired_projects_never_link_to_reused_domains() {
    let links = Regex::new(r"(?:https?://|www\.)[^\s)\]>]+").unwrap();
    for (slug, domains) in [
        ("network3", &["network3.io", "network3.ai"][..]),
        ("koii", &["koii.network"]),
        ("gaganode", &["gaganode.com"]),
    ] {
        let s = entry(slug);
        let has_domain = |t: &str| domains.iter().any(|d| t.contains(d));
        assert!(has_domain(text(&s["website"])), "{slug}");
        assert!(
            text(&s["referral"]["signup_url"]).is_empty()
                && text(&s["cashout"]["dashboard_url"]).is_empty(),
            "{slug}"
        );
        let links_back = |page: &str| links.find_iter(page).any(|m| has_domain(m.as_str()));
        assert!(!links_back(&guide(slug)), "{slug}");
        assert!(links_back(text(&s["website"])), "{slug}");
    }
}

#[test]
fn miner_versions_and_defaults() {
    for (slug, end) in [("xmrig", "/src/donate.h"), ("srbminer-multi", "/README.md")] {
        let s = entry(slug);
        let pin = Regex::new(&format!(
            r"^drumsergio/cashpilot-{slug}:(\d+\.\d+\.\d+)-r[1-9]\d*@sha256:[0-9a-f]{{64}}$"
        ))
        .unwrap();
        let version = pin
            .captures(text(&s["docker"]["image"]))
            .unwrap_or_else(|| panic!("{slug} pin"));
        let prefix = if slug == "xmrig" { "/v" } else { "/blob/" };
        assert!(
            text(&s["mining"]["dev_fee_source"])
                .ends_with(&format!("{prefix}{}{end}", &version[1])),
            "{slug}"
        );
    }
    let s = entry("srbminer-multi");
    assert_ne!(s["docker"]["gpu"]["rocm"], true);
    assert_eq!(
        text(&field(s, "ALGO")["pattern"])
            .split('|')
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["pearlhash", "progpow_zano", "kawpow"])
    );
    let script = fs::read_to_string(root().join("images/srbminer-multi/entrypoint.sh")).unwrap();
    let cache = script
        .lines()
        .find_map(|l| l.strip_prefix("cache="))
        .unwrap();
    let [mount] = list(&s["docker"]["volumes"]) else {
        panic!("SRBMiner cache")
    };
    assert_eq!(text(mount).split_once(':').unwrap().1, cache);
    for pool in ["ocean", "supportxmr"] {
        assert!(entry(pool).get("mining").is_none(), "{pool}")
    }
    let xmrig = entry("xmrig");
    assert!(xmrig["collector"].get("accrual").is_none());
    for slug in ["unmineable", "kryptex-xmr", "kryptex-tari-randomx"] {
        assert_eq!(
            entry(slug)["docker"]["image"],
            xmrig["docker"]["image"],
            "{slug}"
        )
    }
    let um = entry("unmineable");
    for path in ["/cashout/min_amount", "/payout/chain", "/payment/currency"] {
        assert!(um.pointer(path).is_none(), "{path}")
    }
    let page = guide("unmineable");
    for part in [
        "#cashpilot-club",
        "0.75%",
        "unMineable pays CashPilotClub's maintainer a commission",
    ] {
        assert!(page.contains(part), "{part}")
    }
}

#[test]
fn kryptex_fees_logins_and_pools() {
    let mut caches = BTreeSet::new();
    for (name, row) in table("kryptex") {
        let slug = format!("kryptex-{name}");
        let s = entry(&slug);
        let [ticker, fee, pool_fee, algo, host] = list(row) else {
            panic!("{slug} pool row")
        };
        let d = &s["docker"];
        let m = &s["mining"];
        let note = text(&m["pool_fee_note"]);
        let command = text(&d["command"]);
        let agrees = |s: &Value| {
            s["payment"]["currency"] == *ticker
                && s["mining"]["dev_fee_percent"] == *fee
                && text(&s["mining"]["pool_fee_note"]).contains(text(pool_fee))
        };
        assert!(agrees(s), "{slug}");
        let mut bad = s.clone();
        bad["mining"]["dev_fee_percent"] = json!(9);
        assert!(!agrees(&bad));
        assert_eq!(s["collector"]["type"], "manual", "{slug}");
        assert!(m.get("payout_model").is_none(), "{slug}");
        if name != "quai" {
            assert_eq!(s["payment"]["crypto_token"], "BTC", "{slug}");
            assert_eq!(s["payout"]["model"], "internal", "{slug}");
            assert_eq!(s["cashout"]["method"], "redirect", "{slug}");
        }
        let host = text(host);
        match text(algo) {
            "lolminer" | "randomx" => {
                assert_eq!(
                    s["website"],
                    format!("https://pool.kryptex.com/{host}"),
                    "{slug}"
                );
                assert!(note.ends_with(text(pool_fee)), "{slug}");
                if algo == "lolminer" {
                    assert_eq!(d["image"], "", "{slug}");
                    assert_eq!(s["requirements"]["gpu"], true, "{slug}");
                    assert_eq!(s["rating"]["verdicts"]["terms_fit"], "fair", "{slug}");
                    let page = guide(&slug);
                    let intro = page.split("```sh").next().unwrap();
                    for part in ["`MINING_USERNAME`", "32", "`A-Z`", "`a-z`", "`0-9`"] {
                        assert!(intro.contains(part), "{slug} {part}")
                    }
                    let mut rest = page.as_str();
                    for step in [
                        "sha256sum -c -",
                        "tar -xzf lolMiner_v1.98a_Lin64.tar.gz",
                        "cd 1.98a",
                        "./lolMiner --algo",
                        "--user MINING_USERNAME/Worker1",
                    ] {
                        rest = rest
                            .split_once(step)
                            .unwrap_or_else(|| panic!("{slug} {step}"))
                            .1
                    }
                } else {
                    assert!(!command.contains("--coin=XMR"))
                }
            }
            "krig" => {
                assert_eq!(
                    d["image"],
                    entry("kryptex-pearl")["docker"]["image"],
                    "{slug}"
                );
                let (coin, extra) = if name == "quantus" {
                    ("--coin quantus ", " --no-intel")
                } else {
                    ("", "")
                };
                assert_eq!(
                    command,
                    format!(
                        "{coin}--url stratum+ssl://{host} --user ${{KRYPTEX_EMAIL}}/${{WORKER_NAME}} --no-rocm{extra}"
                    ),
                    "{slug}"
                );
            }
            algorithm => {
                assert_eq!(
                    d["image"],
                    entry("srbminer-multi")["docker"]["image"],
                    "{slug}"
                );
                assert!(
                    text(&m["dev_fee_source"]).ends_with("/blob/3.9.0/README.md"),
                    "{slug}"
                );
                assert!(
                    note.contains(&format!("SRBMiner-Multi charges a {fee}% miner fee")),
                    "{slug}"
                );
                assert!(
                    list(&s["rating"]["cons"])
                        .iter()
                        .any(|v| text(&v["text"]).contains(&format!("{fee}%"))
                            && text(&v["text"]).contains("miner fee")),
                    "{slug}"
                );
                let cache = text(&d["volumes"][0]);
                assert!(
                    cache.ends_with(":/var/lib/srbminer") && caches.insert(cache),
                    "{slug}"
                );
                let user = if name == "quai" {
                    "WALLET"
                } else {
                    "KRYPTEX_EMAIL"
                };
                assert_eq!(
                    command,
                    format!(
                        "--disable-cpu --algorithm {algorithm} --pool {host} --tls true --wallet ${{{user}}}/${{WORKER_NAME}} --log-file /dev/stdout"
                    ),
                    "{slug}"
                );
            }
        }
    }
    assert_ne!(
        entry("kryptex-quantus")["docker"]["volumes"],
        entry("kryptex-pearl")["docker"]["volumes"]
    );
    let q = entry("kryptex-quai");
    assert_eq!(
        list(&q["docker"]["env"])
            .iter()
            .map(|v| text(&v["key"]))
            .collect::<Vec<_>>(),
        ["WALLET", "WORKER_NAME"]
    );
    assert!(any_text(&q["rating"]["cons"], &|v| v
        .contains("does not convert Quai to Bitcoin yet")));
    for phrase in [
        "Cyprus-1",
        "The check covers only the format and shard",
        "Pelagus or Koala",
    ] {
        assert!(
            text(&field(q, "WALLET")["description"]).contains(phrase),
            "{phrase}"
        )
    }
    let page = guide("kryptex-quai")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for phrase in [
        "Kryptex pays only to Cyprus-1",
        "CashPilotClub checks only the address format and shard",
        "an Ethereum address can look the same and would lose the payouts",
    ] {
        assert!(page.contains(phrase), "{phrase}")
    }
}

#[test]
fn mining_guide_lists_both_fees_in_alphabetical_order() {
    let page = fs::read_to_string(root().join("docs/mining.md")).unwrap();
    let section = page
        .split_once("## Kryptex Pool coins")
        .unwrap()
        .1
        .split("\n## ")
        .next()
        .unwrap();
    assert!(
        section.contains("We have not measured net earnings") && section.contains("ranks nothing")
    );
    let rows: Vec<_> = section
        .lines()
        .filter(|l| l.starts_with("| ") && l.contains("guides/"))
        .collect();
    assert!(
        rows.iter()
            .map(|r| r.split('|').nth(1).unwrap().trim())
            .is_sorted()
    );
    let coins: Vec<_> = CATALOG
        .services()
        .iter()
        .filter(|s| s.slug().starts_with("kryptex-"))
        .collect();
    assert_eq!(rows.len(), coins.len());
    for svc in coins {
        let slug = svc.slug();
        let row = rows
            .iter()
            .find(|r| r.contains(&format!("(guides/{slug}.md)")))
            .unwrap_or_else(|| panic!("{slug}"));
        let agrees = |line: &str| {
            let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
            let m = &svc.data()["mining"];
            cells.len() > 3
                && cells[2] == format!("{}%", m["dev_fee_percent"].as_f64().unwrap())
                && cells[3]
                    .split_whitespace()
                    .next()
                    .is_some_and(|fee| text(&m["pool_fee_note"]).contains(fee))
        };
        assert!(agrees(row), "{slug}");
        assert!(!agrees(&row.replace('%', " percent")), "{slug}");
    }
}

#[test]
fn translated_pool_guides_disclose_referrals() {
    let pools = [
        "kryptex-conflux",
        "kryptex-nexa",
        "kryptex-tari-cuckaroo29",
        "kryptex-tari-randomx",
    ];
    let mut checked = 0;
    for locale in fs::read_dir(root().join("docs/i18n")).unwrap() {
        let locale = locale.unwrap();
        let dir = locale.path().join("guides");
        if !dir.is_dir() {
            continue;
        }
        let mut disclosures = BTreeSet::new();
        let strings: Value = serde_json::from_slice(
            &fs::read(
                root()
                    .join("app/i18n")
                    .join(locale.file_name())
                    .with_extension("json"),
            )
            .unwrap(),
        )
        .unwrap();
        disclosures.insert(format!(
            "<small>{}</small>",
            text(&strings["app.ref.note"]["text"])
        ));
        for file in fs::read_dir(&dir).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_none_or(|ext| ext != "md")
                || pools.contains(&path.file_stem().unwrap().to_str().unwrap())
            {
                continue;
            }
            let guide = fs::read_to_string(path).unwrap();
            disclosures.extend(
                guide
                    .lines()
                    .filter(|l| l.starts_with("<small>") && l.ends_with("</small>"))
                    .map(str::to_owned),
            );
        }
        for slug in pools {
            let path = dir.join(format!("{slug}.md"));
            if !path.exists() {
                continue;
            }
            let page = fs::read_to_string(&path).unwrap();
            let disclosed = |page: &str| page.lines().any(|l| disclosures.contains(l));
            assert!(disclosed(&page), "{}", path.display());
            assert!(!disclosed("Missing disclosure"));
            checked += 1;
        }
    }
    assert!(checked > 0);
}

#[test]
fn storj_reports_dollars_even_when_the_payout_token_is_usdc() {
    use cashpilot_collectors::{Context, Input, Response, parse};
    let response = |path: &str, json| Response {
        method: "GET".into(),
        path_suffix: path.into(),
        status: 200,
        json,
        text: None,
        final_path: None,
    };
    let read = |data| {
        parse(
            "storj",
            Input::new(
                json!({}),
                None,
                Context::default(),
                vec![
                    response("/api/sno/estimated-payout", data),
                    response("/api/sno/", json!({})),
                ],
            ),
        )
        .unwrap()
    };
    let out = read(json!({"currentMonth":{"diskSpacePayout":350}}));
    assert_eq!(out.balance, Some(3.5));
    assert_eq!(out.currency.as_deref(), Some("USD"));
    assert_ne!(
        out.currency.as_deref(),
        entry("storj")["payment"]["currency"].as_str()
    );
}
