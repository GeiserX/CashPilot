//! Claims on single pages that went wrong once, held against what ships.
use cashpilot_tools_docs::{flat, re, read};
use std::collections::BTreeSet;

// --- docs/proxies.md: a SOCKS5 or HTTP proxy carries no UDP, because cp-tunnel lets only TCP out.

/// What is wrong with the way out that cp-tunnel gives a SOCKS5 or HTTP proxy.
fn lets_out_more_than_tcp(script: &str) -> Vec<String> {
    let branch = script
        .split_once("socks5 | http)")
        .and_then(|(_, rest)| rest.split_once("tailscale)"))
        .expect("the socks5 | http branch of cp-tunnel")
        .0;
    let lines = || branch.lines().map(str::trim);
    let rules: Vec<_> = lines().filter(|l| l.starts_with("PROXY_RULE=")).collect();
    assert_eq!(rules.len(), 1, "one PROXY_RULE in the socks5 | http branch");
    let mut wrong = Vec::new();
    if !rules[0].contains("tcp dport $PROXY_PORT") || rules[0].contains("udp") {
        wrong.push(rules[0].to_owned());
    }
    // Every other way out to the proxy is built on that rule.
    wrong.extend(
        lines()
            .filter(|l| {
                l.contains("accept") && !l.contains("oifname") && !l.contains("$PROXY_RULE")
            })
            .map(str::to_owned),
    );
    wrong
}

fn promises_udp(text: &str) -> bool {
    re(r"(?i)(carries|works?|through) [^.|]*udp associate|(socks5|http connect)[^.|]*\bcarr(y|ies) udp")
        .is_match(&flat(text))
}

#[test]
fn a_socks_tunnel_lets_out_only_tcp() {
    let script = read("tunnel/cp-tunnel");
    assert_eq!(lets_out_more_than_tcp(&script), [""; 0]);
    let udp = script.replace("tcp dport $PROXY_PORT", "udp dport $PROXY_PORT");
    assert_ne!(udp, script);
    assert_ne!(lets_out_more_than_tcp(&udp), [""; 0]);
}

#[test]
fn the_proxy_page_promises_no_udp_through_socks5_or_http() {
    assert!(!promises_udp(&read("docs/proxies.md")));
    for old in [
        "| SOCKS5 | host | Carries UDP only if the provider supports SOCKS5 UDP ASSOCIATE. |",
        "and through SOCKS5\nonly when the provider supports UDP ASSOCIATE.",
        "SOCKS5 carries UDP.",
        "An HTTP CONNECT proxy carries UDP too.",
    ] {
        assert!(promises_udp(old), "{old}");
    }
    assert!(!promises_udp(
        "SOCKS5 or HTTP CONNECT: the tunnel lets out only TCP. A Tailscale exit node carries UDP."
    ));
}

// --- docs/getting-started.md names no release series that the compose files left behind.

/// The series that the update section names and docker-compose.yml does not pin.
fn stale_series(compose: &str, page: &str) -> Vec<String> {
    let named = |pattern: &str, text: &str| -> BTreeSet<String> {
        re(pattern)
            .captures_iter(text)
            .map(|found| found[1].to_owned())
            .collect()
    };
    let shipped = named(
        r"image: drumsergio/cashpilot(?:-worker)?:(\d+\.\d+)",
        compose,
    );
    assert_eq!(shipped.len(), 1, "docker-compose.yml pins {shipped:?}");
    let (_, section) = page
        .split_once("## Updating CashPilot")
        .expect("the update section");
    named(
        r"`(?:drumsergio/cashpilot(?:-worker)?:)?(\d+\.\d+)(?:\.\d+)?`",
        section,
    )
    .difference(&shipped)
    .cloned()
    .collect()
}

#[test]
fn getting_started_names_only_the_shipped_series() {
    let (compose, page) = (read("docker-compose.yml"), read("docs/getting-started.md"));
    assert_eq!(stale_series(&compose, &page), [""; 0]);
    let old =
        format!("{page}\nReplace `1.57` with a patch tag, or `drumsergio/cashpilot:1.58.2`.\n");
    assert_eq!(stale_series(&compose, &old), ["1.57", "1.58"]);
}

// --- docs/guides/storj.md links a source for each claim about the company and the payouts.

const FILING: &str = "https://www.storj.io/blog/storj-announces-voluntary-financial-restructuring-to-resolve-legacy-liabilities-and-position-the-business-for-growth/";
const FREEZE: &str = "https://forum.storj.io/t/storagenode-payout-update-august-prepayments-and-july-2026-status/32266";
const HELD: &str = "https://storj.dev/node/faq/held-back-amount";

fn unsourced(guide: &str) -> Vec<&'static str> {
    [
        ("5:26-bk-00512", [FILING, FREEZE]),
        ("**Held-back earnings**", [HELD, FREEZE]),
    ]
    .into_iter()
    .flat_map(|(claim, sources)| {
        let lines: Vec<_> = guide.lines().filter(|line| line.contains(claim)).collect();
        assert_eq!(lines.len(), 1, "one line with {claim} in the Storj guide");
        let line = lines[0].to_owned();
        sources
            .into_iter()
            .filter(move |source| !line.contains(&format!("]({source})")))
    })
    .collect()
}

#[test]
fn each_storj_claim_links_its_source() {
    let guide = read("docs/guides/storj.md");
    assert_eq!(unsourced(&guide), [""; 0]);
    assert_eq!(unsourced(&guide.replace(FREEZE, "")), [FREEZE, FREEZE]);
}

// --- docs/migrate: each guide names every app that the importer maps for its tool.

/// The tools in app/importers/sources.yml, each with its apps.
fn imported_apps(sources: &str) -> Vec<(String, Vec<String>)> {
    let tools = sources
        .split_once("\ntools:\n")
        .expect("the tools in sources.yml")
        .1;
    let key = |line: &str, indent: &str| {
        let name = line.strip_prefix(indent)?.split_once(':')?.0;
        let plain = name.starts_with(|c: char| c.is_ascii_alphanumeric());
        plain.then(|| name.to_owned())
    };
    let (mut found, mut in_apps) = (Vec::<(String, Vec<String>)>::new(), false);
    for line in tools.lines() {
        if let Some(tool) = key(line, "  ") {
            found.push((tool, Vec::new()));
        } else if let Some(section) = key(line, "    ") {
            in_apps = section == "apps";
        } else if in_apps && let Some(app) = key(line, "      ") {
            found.last_mut().expect("an app below its tool").1.push(app);
        }
    }
    found
}

fn unnamed(guide: &str, apps: &[String]) -> Vec<String> {
    let missing = |app: &&String| !guide.contains(&format!("`{app}`"));
    apps.iter().filter(missing).cloned().collect()
}

#[test]
fn each_migration_guide_names_every_app_the_importer_maps() {
    let tools = imported_apps(&read("app/importers/sources.yml"));
    let names: Vec<_> = tools.iter().map(|(tool, _)| tool.as_str()).collect();
    assert_eq!(names, ["money4band", "cashfactory", "internetincome"]);
    for (tool, apps) in &tools {
        assert!(apps.len() > 5, "{tool}: {apps:?}");
        let guide = read(&format!("docs/migrate/{tool}.md"));
        assert_eq!(unnamed(&guide, apps), [""; 0], "docs/migrate/{tool}.md");
        let without = guide.replace(&format!("`{}`", apps[0]), "");
        assert_eq!(unnamed(&without, apps), [apps[0].as_str()], "{tool}");
    }
}
