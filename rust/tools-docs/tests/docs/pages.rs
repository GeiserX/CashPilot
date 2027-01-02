//! Claims on single pages that went wrong once, held against what ships.
use cashpilot_tools_docs::{files, flat, re, read};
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

// --- A list directly under a line of text is a list on GitHub and one paragraph on the docs site.

/// The line numbers of the list items that the docs site glues to the line above.
fn run_together(text: &str) -> Vec<usize> {
    let item = re(r"^ {0,3}([-*+]|\d+\.) ");
    let mark = re(r"^\s*(`{3,}|~{3,})");
    // A line that starts like this is no plain line of a paragraph.
    let no_text = [" ", "\t", "#", "|", "<", ">", "!!!", "???"];
    let front = match text.strip_prefix("---\n") {
        Some(rest) => rest.split("\n---\n").next().unwrap_or("").lines().count() + 2,
        None => 0,
    };
    let (mut found, mut fence, mut above) = (Vec::new(), None, "");
    for (number, line) in (1..).zip(text.lines()).skip(front) {
        if let Some(mark) = mark.captures(line) {
            let mark = mark.get(1).expect("the marks").as_str();
            match fence {
                None => fence = Some(mark),
                Some(open) if mark.starts_with(open) => fence = None,
                Some(_) => {}
            }
        } else if fence.is_none()
            && item.is_match(line)
            && !above.trim().is_empty()
            && !item.is_match(above)
            && !no_text.iter().any(|start| above.starts_with(start))
        {
            found.push(number);
        }
        above = line;
    }
    found
}

#[test]
fn no_page_runs_a_list_together() {
    for (text, lines) in [
        ("Do this:\n1. One\n2. Two\n", &[2][..]),
        ("**Ports.**\n- One\n", &[2]),
        ("---\nhide: x\n---\nText\n- One\n", &[5]),
        ("```\n- a\n```\nText\n- One\n", &[5]),
        ("Do this:\n\n1. One\n   more\n2. Two\n", &[]),
        ("```yaml\nports:\n- 80\n```\n", &[]),
        ("---\nhide:\n- navigation\n---\nText\n", &[]),
    ] {
        assert_eq!(run_together(text), lines, "{text}");
    }
    let mut pages = files("docs", &[".md"]);
    pages.push("UPGRADING.md".to_owned());
    assert!(pages.len() > 50);
    let mut wrong = Vec::new();
    for page in pages {
        for line in run_together(&read(&page)) {
            wrong.push(format!("{page}:{line}"));
        }
    }
    assert_eq!(wrong, [""; 0], "put an empty line before these lists");
}
