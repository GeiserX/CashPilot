use super::*;
use regex::Regex;
use serde_json::json;
use std::sync::LazyLock;

static CATALOG: LazyLock<Catalog> =
    LazyLock::new(|| Catalog::load(root().join("services")).unwrap());
fn service(slug: &str) -> Value {
    serde_norway::from_slice(CATALOG.get(slug).unwrap().source()).unwrap()
}

#[test]
fn help_does_not_run_the_command() -> Result<()> {
    for flag in ["-h", "--help"] {
        assert!(run(vec![flag.into()], &mut 2)?);
        for &(cmd, _) in COMMANDS {
            assert!(run(vec![cmd.into(), flag.into()], &mut 2)?, "{cmd}");
        }
        assert!(run(vec!["unknown".into(), flag.into()], &mut 2).is_err());
    }
    let mut code = 2;
    assert!(run(vec!["new-service".into(), "--force".into()], &mut code).is_err());
    assert_eq!(code, 2);
    Ok(())
}

#[test]
fn shipped_catalog_and_generated_files_match() -> Result<()> {
    for cmd in [
        "validate-catalog",
        "check-guides",
        "generate-readme-tables",
        "generate-ratings-page",
        "sync-docs-nav",
        "check-catalog-intake",
        "referral-check",
    ] {
        let mut args = vec![cmd.to_owned()];
        if cmd.starts_with("generate-") || cmd == "sync-docs-nav" {
            args.push("--check".into())
        }
        if cmd == "referral-check" {
            args.push("--strict".into())
        }
        assert!(run(args, &mut 2)?, "{cmd}");
    }
    Ok(())
}
#[test]
fn payout_models_addresses_and_wallet_mounts() {
    let mut wallets = 0;
    assert!(CATALOG.services().len() >= 40);
    for svc in CATALOG.services() {
        let s = service(svc.slug());
        let p = &s["payout"];
        let d = &s["docker"];
        let model = text(&p["model"]);
        assert!(
            matches!(model, "external" | "internal" | "minted" | "unknown"),
            "{}",
            svc.slug()
        );
        if let Some(key) = p.get("address_env") {
            assert_eq!(model, "external");
            assert!(list(&d["env"]).iter().any(|e| &e["key"] == key))
        }
        if model == "unknown" {
            for k in ["address_env", "address_source", "chain"] {
                assert!(p.get(k).is_none())
            }
        }
        for key in [
            "private_key",
            "privatekey",
            "seed_phrase",
            "mnemonic",
            "secret_key",
            "keystore",
        ] {
            assert!(!p.to_string().to_lowercase().contains(key))
        }
        if model == "minted" && present(&d["image"]) {
            wallets += 1;
            let mounts = list(&d["critical_volumes"]);
            assert!(!mounts.is_empty());
            for mount in mounts {
                let target = text(&mount["target"]);
                assert!(
                    !target.is_empty()
                        && list(&d["volumes"]).iter().any(|v| text(v).contains(target))
                )
            }
        }
    }
    assert!(wallets > 0);
    let storj = service("storj");
    assert_eq!(storj["payout"]["model"], "external");
    assert_eq!(storj["payout"]["address_env"], "WALLET");
    let myst = service("mysterium");
    assert_eq!(myst["payout"]["model"], "external");
    assert_eq!(myst["payout"]["address_source"], "manual");
    assert!(myst["payout"].get("address_env").is_none());
    for slug in ["salad", "traffmonetizer", "proxybase"] {
        assert_eq!(service(slug)["payout"]["model"], "internal")
    }
    for slug in ["proxybase-xyz", "nosana"] {
        assert_eq!(service(slug)["payout"]["model"], "minted")
    }
    assert!(!present(&service("proxybase")["docker"]["volumes"]));
    assert!(present(
        &service("proxybase-xyz")["docker"]["critical_volumes"]
    ));
    assert_eq!(service("salad")["payout"]["chain"], "none");
    assert!(service("traffmonetizer")["payout"].get("chain").is_none());
    let notes = text(&service("urnetwork")["payout"]["notes"]).to_lowercase();
    for fact in [
        "settlement v2 credits accumulate without expiry",
        "urnetwork covers fees for automatic payouts and eligible claim now requests",
        "self-claims use an evm gas key funded with tao",
    ] {
        assert!(notes.contains(fact))
    }
}
#[test]
fn similar_names_distinguish_wallets() {
    let mut pairs = 0;
    for a in CATALOG.services() {
        for b in CATALOG.services() {
            if a.slug() >= b.slug() {
                continue;
            }
            let (a, b) = (a.data(), b.data());
            let x = text(&a["name"]).trim().to_lowercase();
            let y = text(&b["name"]).trim().to_lowercase();
            if x.is_empty() || y.is_empty() || !(x.starts_with(&y) || y.starts_with(&x)) {
                continue;
            }
            pairs += 1;
            let holds = |s: &Value| present(&s["docker"]["critical_volumes"]);
            if holds(a) == holds(b) {
                continue;
            }
            let desc = text(&(if holds(a) { a } else { b })["short_description"]).to_lowercase();
            assert!(
                ["wallet", "key", "seed"]
                    .iter()
                    .any(|word| desc.contains(word))
            );
            assert_ne!(a["short_description"], b["short_description"]);
        }
    }
    assert!(pairs > 0)
}
fn minimums(s: &Value) -> (usize, bool) {
    const AMOUNT: &str = r"(\$)?(\d[\d,]*(?:\.\d+)?) ?([A-Z]{2,6})?";
    let quote = Regex::new(&format!("{AMOUNT} minimum")).unwrap();
    let stated = Regex::new(&format!(r"^{AMOUNT}(?:\b|\s|$)")).unwrap();
    let parse = |caps: regex::Captures<'_>| {
        let unit = if caps.get(1).is_some() {
            "USD"
        } else {
            caps.get(3)?.as_str()
        };
        Some((
            caps[2].replace(',', "").parse::<f64>().unwrap(),
            unit.to_owned(),
        ))
    };
    let stated = stated
        .captures(text(&s["payment"]["minimum_payout"]).trim())
        .and_then(parse);
    let derived = s["cashout"]["min_amount"]
        .as_f64()
        .map(|n| (n, text(&s["cashout"]["currency"]).to_uppercase()));
    let mut count = 0;
    for con in list(&s["rating"]["cons"]) {
        for value in quote.captures_iter(text(&con["text"])).filter_map(parse) {
            count += 1;
            if Some(&value) != stated.as_ref() || Some(&value) != derived.as_ref() {
                return (count, false);
            }
        }
    }
    (count, true)
}
#[test]
fn minimum_in_evidence_matches_both_displays() {
    for s in CATALOG.services() {
        let (n, ok) = minimums(s.data());
        assert!(ok, "{}", s.slug());
        if s.slug() == "uprock" {
            assert!(n > 0)
        }
    }
    for (amount, unit) in [(5, "USD"), (250, "UPT")] {
        assert!(!minimums(&json!({"payment":{"minimum_payout":"$5"},"cashout":{"min_amount":amount,"currency":unit},"rating":{"cons":[{"text":"a 250 UPT minimum."}]}})).1)
    }
}
#[test]
fn every_live_image_is_pinned() {
    let digest = Regex::new("@sha256:[0-9a-f]{64}$").unwrap();
    let pinned = |docker: &Value, required: bool| {
        (!required && !present(&docker["image"]) || digest.is_match(text(&docker["image"])))
            && docker["image_by_arch"]
                .as_object()
                .is_none_or(|m| m.values().all(|image| digest.is_match(text(image))))
    };
    let speedshare = CATALOG.get("speedshare").expect("missing SpeedShare entry");
    for s in CATALOG.visible().chain([speedshare]) {
        assert!(
            pinned(&s.data()["docker"], s.slug() == "speedshare"),
            "{}",
            s.slug()
        );
    }
    let mut bad = service("traffmonetizer")["docker"].clone();
    bad["image_by_arch"]["arm"] = json!("traffmonetizer/cli_v2:arm32v7");
    assert!(!pinned(&bad, false));
    assert!(!pinned(&json!({"image":"example/client:1.0"}), false));
    assert!(!pinned(&json!({}), true));
}
#[test]
fn trees_is_an_app_with_a_vm_warning() {
    let s = service("trees-app");
    let url = "https://www.trees.app/terms-of-service";
    assert_eq!(s["referral"]["program"], true);
    assert_eq!(s["referral"]["code"], "Q73XKFB3");
    assert_eq!(
        s["referral"]["signup_url"],
        "https://api.trees.app/invite/?invite_code=Q73XKFB3"
    );
    assert_eq!(s["terms"]["url"], url);
    assert_eq!(s["terms"]["vm"], "ambiguous");
    assert!(text(&s["terms"]["vm_quote"]).contains("virtual machines, emulators, device farms"));
    assert_eq!(s["docker"]["image"], "");
    assert_eq!(s["docker"]["platforms"], json!([]));
    assert_eq!(
        s["platforms"],
        json!(["windows", "macos", "android", "ios"])
    );
    assert_eq!(s["requirements"]["devices_per_ip"], 1);
    assert_eq!(s["requirements"]["proxy_risk"], json!({"source":url}));
    assert!(s["requirements"].get("proxy_prohibited").is_none());
    assert!(s.get("payout_unverified").is_none());
    assert_eq!(s["status"], "beta");
    assert_eq!(s["payment"]["minimum_payout"], "$5");
    assert_eq!(s["cashout"]["min_amount"].as_f64(), Some(5.0));
}
fn field<'a>(s: &'a Value, key: &str) -> &'a Value {
    list(&s["docker"]["env"])
        .iter()
        .find(|f| f["key"] == key)
        .unwrap()
}
#[test]
fn kryptex_etc_pool_worker_and_disclosure() {
    let s = service("kryptex-etc");
    let d = &s["docker"];
    assert_eq!(s["status"], "active");
    assert!(s.get("payout_unverified").is_none());
    assert_eq!(s["referral"]["code"], "2444cca8");
    assert_eq!(
        s["referral"]["signup_url"],
        "https://pool.kryptex.com/?ref=2444cca8"
    );
    assert_eq!(
        s["terms"],
        json!({"url":"https://www.kryptex.com/terms-and-conditions","checked":"2026-12-09","vm":"allowed"})
    );
    for k in ["proxy_prohibited", "proxy_risk"] {
        assert!(s["requirements"].get(k).is_none())
    }
    assert_eq!(d["image"], service("srbminer-multi")["docker"]["image"]);
    assert_eq!(d["gpu"], json!({"vendor":"nvidia","count":1}));
    assert_eq!(d["runtime"], "runc");
    assert_eq!(s["requirements"]["gpu"], true);
    assert_eq!(d["volumes"], json!(["kryptex-etc-cache:/var/lib/srbminer"]));
    assert_eq!(
        text(&d["command"])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        "--disable-cpu --algorithm etchash --pool etc.kryptex.network:8033 --tls true --wallet ${KRYPTEX_EMAIL}/${WORKER_NAME} --log-file /dev/stdout"
    );
    assert_eq!(s["mining"]["dev_fee_percent"], 0.65);
    assert!(text(&s["mining"]["dev_fee_source"]).ends_with("/blob/3.9.0/README.md"));
    assert!(text(&s["mining"]["pool_fee_note"]).contains("1% Ethereum Classic PPS+"));
    let pattern = Regex::new(&format!(
        "^(?:{})$",
        text(&field(&s, "WORKER_NAME")["pattern"])
    ))
    .unwrap();
    assert!(pattern.is_match("MyRig1") && pattern.is_match(&"a".repeat(32)));
    for bad in [&"a".repeat(33), "rig-2", "rig_2", "rig 2", ""] {
        assert!(!pattern.is_match(bad))
    }
    assert!(s["earnings"]["monthly_high"].as_f64().unwrap() <= 1.);
    assert_eq!(s["rating"]["verdicts"]["earnings_realism"], "fair");
    assert!(
        list(&s["rating"]["cons"])
            .iter()
            .any(|i| i["criterion"] == "earnings_realism" && text(&i["text"]).contains("useless"))
    );
}
#[test]
fn antgain_version_identity_and_privilege_drop() {
    let s = service("antgain");
    let d = &s["docker"];
    assert!(
        Regex::new(r"^pinors/antgain-cli:\d+\.\d+\.\d+@sha256:[0-9a-f]{64}$")
            .unwrap()
            .is_match(text(&d["image"]))
    );
    assert_eq!(
        d["platforms"],
        json!(["linux/amd64", "linux/arm64", "linux/arm/v7"])
    );
    assert_eq!(d["volumes"], json!(["antgain-data:/data/.antgain"]));
    assert_eq!(d["ports"], json!([]));
    let key = field(&s, "ANTGAIN_API_KEY");
    assert_eq!(key["required"], true);
    assert_eq!(key["secret"], true);
    assert_eq!(field(&s, "ANTGAIN_DOCKER_AUTO_UPDATE")["default"], "0");
    let mut caps = list(&d["cap_add"]).iter().map(text).collect::<Vec<_>>();
    caps.sort();
    assert_eq!(caps, ["SETGID", "SETUID"]);
    assert_eq!(
        d["entrypoint"],
        json!([
            "/bin/sh",
            "-c",
            "umask 0000; exec /usr/local/bin/docker-cli-entrypoint.sh \"$@\"",
            "sh"
        ])
    );
    assert_eq!(s["referral"]["program"], true);
    assert_eq!(s["referral"]["code"], "L3R06636");
    assert_eq!(
        s["referral"]["signup_url"],
        "https://link.antgain.app/L3R06636"
    );
    assert_eq!(s["terms"]["vm"], "allowed");
    assert_eq!(s["terms"]["url"], "https://antgain.app/terms");
    assert_eq!(s["payout_unverified"], true);
    for k in ["proxy_prohibited", "proxy_risk"] {
        assert!(s["requirements"].get(k).is_none())
    }
}
#[cfg(unix)]
#[test]
fn antgain_wrapper_preserves_args_and_umask() -> Result<()> {
    let s = service("antgain");
    let cmd = text(&s["docker"]["entrypoint"][2]);
    assert_eq!(
        cmd,
        "umask 0000; exec /usr/local/bin/docker-cli-entrypoint.sh \"$@\""
    );
    let probe = cmd.replace(
        "/usr/local/bin/docker-cli-entrypoint.sh",
        "/bin/sh -c 'umask; printf \"arg=%s\\n\" \"$@\"' sh",
    );
    let result = std::process::Command::new("/bin/sh")
        .args(["-c", &probe, "sh", "run", "a b"])
        .output()?;
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8(result.stdout)?,
        "0000\narg=run\narg=a b\n"
    );
    Ok(())
}
