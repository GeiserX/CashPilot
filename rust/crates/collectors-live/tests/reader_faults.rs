//! Every reader against every failed answer of its provider.
//!
//! A reader hands the answers it got to the offline parser, which replays a fixed order
//! of requests. A reader that stops earlier or asks for more than the parser expects
//! would show the user that internal mismatch instead of what the provider said.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cashpilot_collectors_live::{
    Context, EndpointOverrides, ErrorKind, HttpClient, Output, State, providers,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fault {
    Status(u16),
    /// Close the connection without an answer.
    Drop,
    /// HTTP 200 with a body that holds none of the expected fields.
    Empty,
    /// HTTP 200 with a body that is not JSON.
    Text,
}

const FAULTS: [Fault; 7] = [
    Fault::Status(401),
    Fault::Status(404),
    Fault::Status(429),
    Fault::Status(503),
    Fault::Drop,
    Fault::Empty,
    Fault::Text,
];

/// `fault` answers `path` from its `from`-th request on (0 is the first one).
#[derive(Debug, Clone)]
struct Rule {
    path: &'static str,
    from: usize,
    to: usize,
    fault: Fault,
}

fn always(path: &'static str, fault: Fault) -> Rule {
    Rule {
        path,
        from: 0,
        to: usize::MAX,
        fault,
    }
}

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let which = match (self.from, self.to) {
            (0, 0) => "first ",
            (0, _) => "",
            _ => "later ",
        };
        write!(f, "{which}{} {:?}", self.path, self.fault)
    }
}

struct Reader {
    slug: &'static str,
    config: &'static [(&'static str, &'static str)],
    replies: Vec<(&'static str, Value)>,
    /// Requests that only add a hint: the balance must survive their failure.
    hints: &'static [&'static str],
}

const EMAIL: &[(&str, &str)] = &[("email", "mock-user"), ("password", "mock-pass")];
const ANYONE: &str = "/pb-19qeB0qlobop3QHOCiR_rQLUR7phal0avuJQJLSs~process@1.0/as/rewards";

fn readers() -> Vec<Reader> {
    let reader = |slug, config, replies, hints| Reader {
        slug,
        config,
        replies,
        hints,
    };
    vec![
        reader(
            "2miners-etc",
            &[("address", "0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")],
            vec![(
                "/api/accounts/0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                json!({"stats":{"balance":1000000000,"lastShare":1}}),
            )],
            &[],
        ),
        reader(
            "anyone-protocol",
            &[("fingerprints", "mock-relay,mock-second")],
            vec![(ANYONE, json!({"reward":"1500000000000000000"}))],
            &[],
        ),
        reader(
            "bitping",
            EMAIL,
            vec![
                ("/auth/login", json!({"token":"mock"})),
                ("/api/v2/payouts/earnings", json!({"usdEarnings":4.25})),
            ],
            &[],
        ),
        reader(
            "bytelixir",
            &[("session_cookie", "mock")],
            vec![
                ("/", json!("<span>$</span>6.50<span></span>")),
                ("/api/v1/user", json!({"data":{"balance":1}})),
            ],
            &[],
        ),
        reader(
            "earnapp",
            &[("oauth_token", "mock")],
            vec![
                ("/dashboard/api/sec/rotate_xsrf", json!({})),
                ("/dashboard/api/money", json!({"balance":7.75})),
                ("/dashboard/api/devices", json!([])),
            ],
            &["/dashboard/api/devices"],
        ),
        reader(
            "earnfm",
            EMAIL,
            vec![
                ("/auth/v1/token", json!({"access_token":"mock"})),
                (
                    "/v2/harvester/view_balance",
                    json!({"data":{"totalBalance":3.5}}),
                ),
            ],
            &[],
        ),
        reader(
            "grass",
            &[("access_token", "mock")],
            vec![
                (
                    "/retrieveUser",
                    json!({"result":{"data":{"totalPoints":0}}}),
                ),
                (
                    "/activeDevices",
                    json!({"result":{"data":[{"aggUptime":3600,"ipScore":100}]}}),
                ),
            ],
            &[],
        ),
        reader(
            "herominers-kas",
            &[(
                "address",
                "kaspa:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
            )],
            vec![(
                "/api/stats_address",
                json!({"stats":{"balance":"250000000"}}),
            )],
            &[],
        ),
        reader(
            "herominers-prl",
            &[(
                "address",
                "prl1ppcpm8s8f78yt90tupdfhmtmefncaru4sl07qp8d5c5wwehe82yjqg9v5gu",
            )],
            vec![(
                "/api/stats_address",
                json!({"stats":{"balance":"250000000"}}),
            )],
            &[],
        ),
        reader(
            "herominers-quantus",
            &[(
                "address",
                "qzjmcQVrYPcP4dUSCJuB7ASpoMbTqnphm2a9VwTbi45v1A3i6",
            )],
            vec![(
                "/api/stats_address",
                json!({"stats":{"balance":"250000000"}}),
            )],
            &[],
        ),
        reader(
            "honeygain",
            EMAIL,
            vec![
                (
                    "/api/v1/users/tokens",
                    json!({"data":{"access_token":"mock"}}),
                ),
                (
                    "/api/v1/users/balances",
                    json!({"data":{"payout":{"usd_cents":850}}}),
                ),
            ],
            &[],
        ),
        reader(
            "idlepay",
            EMAIL,
            vec![
                ("/auth/login", json!({})),
                ("/api/auth/login", json!({})),
                (
                    "/api/overview",
                    json!({"balance":{"available":5000000,"estimated":0}}),
                ),
            ],
            &[],
        ),
        reader(
            "iproyal",
            EMAIL,
            vec![
                ("/api/v1/users/tokens", json!({"access_token":"mock"})),
                ("/api/v1/users/me/balance-dashboard", json!({"balance":9.1})),
            ],
            &[],
        ),
        reader(
            "mysterium",
            EMAIL,
            vec![
                (
                    "/api/v2/auth/login",
                    json!({"accessToken":"mock","refreshToken":"mock"}),
                ),
                ("/api/v2/auth/refresh", json!({"accessToken":"mock"})),
                ("/api/v2/node", json!({"nodes":[]})),
            ],
            &[],
        ),
        reader(
            "ocean",
            &[("address", "bc1qqqqqqqqqqqqqqqqq")],
            vec![(
                "/v1/statsnap/bc1qqqqqqqqqqqqqqqqq",
                json!({"result":{"unpaid":0.00125}}),
            )],
            &[],
        ),
        reader(
            "packetstream",
            &[("auth_token", "mock")],
            vec![(
                "/dashboard",
                json!("<script>window.userData={\"balance\":2.4}</script>"),
            )],
            &[],
        ),
        reader(
            "proxyrack",
            &[("api_key", "mock")],
            vec![
                ("/api/balance", json!({"data":{"balance":"$11.20"}})),
                ("/api/device/status", json!({"status":"success"})),
            ],
            &["/api/device/status"],
        ),
        reader(
            "repocket",
            EMAIL,
            vec![
                (
                    "/v1/accounts:signInWithPassword",
                    json!({"idToken":"mock","refreshToken":"mock"}),
                ),
                ("/v1/token", json!({"id_token":"mock"})),
                ("/api/reports/current", json!({"centsCredited":480})),
            ],
            &[],
        ),
        reader(
            "salad",
            &[("auth_cookie", "mock")],
            vec![("/api/v1/profile/balance", json!({"currentBalance":12.34}))],
            &[],
        ),
        reader(
            "storj",
            &[],
            vec![
                ("/api/sno/estimated-payout", json!({"estimatedPayout":250})),
                ("/api/sno", json!({"estimatedPayout":250})),
                ("/api/sno/", json!({"quicStatus":"OK"})),
            ],
            &["/api/sno/"],
        ),
        reader(
            "supportxmr",
            &[(
                "address",
                "4AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            )],
            vec![(
                "/api/miner/4AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA/stats",
                json!({"amtDue":500000000000_u64,"amtPaid":0,"lastHash":1,"totalHashes":1}),
            )],
            &[],
        ),
        reader(
            "traffmonetizer",
            &[("token", "mock")],
            vec![("/api/app_user/get_balance", json!({"data":{"balance":6}}))],
            &[],
        ),
        reader(
            "unmineable",
            &[("address", "mockWalletForTestsOnly"), ("coin", "XMR")],
            vec![(
                "/v4/address/mockWalletForTestsOnly",
                json!({"success":true,"data":{"fresh":false,"balance":"0.25","payment_threshold":"1"}}),
            )],
            &[],
        ),
        reader(
            "vast-ai",
            &[("api_key", "mock")],
            vec![(
                "/api/v0/users/me/machine-earnings",
                json!({"summary":{"total_gpu":8}}),
            )],
            &[],
        ),
    ]
}

/// Read one whole request and return its path with the query.
async fn request_target(stream: &mut TcpStream) -> Option<String> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).into_owned();
            let length = head
                .to_ascii_lowercase()
                .lines()
                .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                return head.split(' ').nth(1).map(str::to_owned);
            }
        }
        match stream.read(&mut chunk).await {
            Ok(n) if n > 0 => data.extend_from_slice(&chunk[..n]),
            _ => return None,
        }
    }
}

/// Serve `replies`, except where one of `rules` says otherwise. The server stops when the
/// returned set is dropped.
async fn serve(replies: Vec<(&'static str, Value)>, rules: Vec<Rule>) -> (String, JoinSet<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let counts: Arc<Vec<AtomicUsize>> =
        Arc::new(replies.iter().map(|_| AtomicUsize::new(0)).collect());
    let shared = Arc::new((replies, rules));
    let mut server = JoinSet::new();
    server.spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (shared, counts) = (Arc::clone(&shared), Arc::clone(&counts));
            tokio::spawn(async move {
                let Some(target) = request_target(&mut stream).await else {
                    return;
                };
                let (path, query) = target.split_once('?').unwrap_or((&target, ""));
                let (replies, rules) = &*shared;
                let (mut status, mut body) = (404, "{}".to_owned());
                if let Some(at) = replies.iter().position(|(p, _)| *p == path) {
                    let nth = counts[at].fetch_add(1, Ordering::SeqCst);
                    let mut reply = replies[at].1.clone();
                    if let Some(id) = query.strip_prefix("fingerprint=") {
                        reply["fingerprint"] = json!(id);
                    }
                    status = 200;
                    body = reply
                        .as_str()
                        .map_or_else(|| reply.to_string(), str::to_owned);
                    let rule = rules
                        .iter()
                        .find(|r| r.path == path && (r.from..=r.to).contains(&nth));
                    match rule.map(|r| r.fault) {
                        Some(Fault::Drop) => return,
                        Some(Fault::Status(code)) => (status, body) = (code, "{}".into()),
                        Some(Fault::Empty) => body = "{}".into(),
                        Some(Fault::Text) => body = "not json".into(),
                        None => {}
                    }
                }
                let head = format!(
                    "HTTP/1.1 {status} Mock\r\nset-cookie: ipaycsrf=mock\r\nretry-after: 0\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all((head + &body).as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (base, server)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Server,
    Desktop,
    /// The desktop login check.
    Check,
}

async fn read(
    slug: &str,
    config: &[(&str, &str)],
    replies: Vec<(&'static str, Value)>,
    rules: Vec<Rule>,
    mode: Mode,
) -> Output {
    let (base, _server) = serve(replies, rules).await;
    let mut config: BTreeMap<String, String> = config
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    if slug == "storj" {
        // Two nodes: the same server under two spellings of its address.
        let second = base.replace("127.0.0.1", "127.1");
        config.insert("api_url".into(), format!("{base},{second}"));
    }
    let myst = format!("{base}/api/v2");
    let mut overrides = EndpointOverrides::new();
    for name in ["earnfm_auth", "repocket_firebase", "repocket_refresh", slug] {
        overrides = overrides.with_base(name, if slug == "mysterium" { &myst } else { &base });
    }
    let mut client = HttpClient::default()
        .with_proxy_env(cashpilot_collectors_live::ProxyEnv::default())
        .with_retry_backoff(Duration::ZERO);
    if mode != Mode::Server {
        client = client.desktop_reads();
    }
    if mode == Mode::Check {
        client = client.single_attempt(|_| {});
    }
    let context = Context {
        device_ids: ["mock-a".to_owned(), "mock-b".to_owned()].into(),
        node_readings: Some(vec![json!({"node":"0xa","balance":3.25,"lifetime":4})]),
        previous_balance: None,
        ..Context::default()
    };
    if slug == "vast-ai" {
        providers::vast::collect(&config, context, None, &client, &overrides).await
    } else {
        providers::collect(slug, &config, context, None, &client, &overrides).await
    }
}

fn mismatch(out: &Output) -> bool {
    out.error.starts_with("extra request ")
        || out.error.ends_with(" unused responses")
        || (out.error.starts_with("request ") && out.error.contains(" expected "))
}

/// The cases that still go wrong in the readers of EarnApp, Mysterium and ProxyRack, one per
/// line: `slug: rules: modes`. A failed side request costs the balance there,
/// or the user reads an internal mismatch.
const KNOWN: &str = include_str!("fixtures/reader_faults_known.txt");

/// All failures of one request, and all pairs where a first 401 is followed by a second
/// failure, in every mode. The cases run side by side.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_provider_failure_reads_as_a_replay_mismatch() {
    let gate = Arc::new(tokio::sync::Semaphore::new(64));
    let mut jobs = JoinSet::new();
    for reader in readers() {
        let paths: Vec<_> = reader.replies.iter().map(|r| r.0).collect();
        let mut plans = vec![vec![]];
        for &path in &paths {
            for fault in FAULTS {
                plans.push(vec![always(path, fault)]);
                for &next in &paths {
                    let first = Rule {
                        to: 0,
                        ..always(path, Fault::Status(401))
                    };
                    let second = Rule {
                        from: 1,
                        ..always(next, fault)
                    };
                    plans.push(vec![first, second]);
                }
                // The second node, relay or device fails after the first one answered.
                plans.push(vec![Rule {
                    from: 1,
                    ..always(path, fault)
                }]);
            }
        }
        for plan in plans {
            for mode in [Mode::Server, Mode::Desktop, Mode::Check] {
                let (slug, config, replies, hints) = (
                    reader.slug,
                    reader.config,
                    reader.replies.clone(),
                    reader.hints,
                );
                let (plan, gate) = (plan.clone(), Arc::clone(&gate));
                jobs.spawn(async move {
                    let _turn = gate.acquire_owned().await.unwrap();
                    let out = read(slug, config, replies, plan.clone(), mode).await;
                    let hint_only = plan.iter().all(|r| hints.contains(&r.path));
                    if mismatch(&out) || (hint_only && out.state != State::Reading) {
                        let rules: Vec<_> = plan.iter().map(Rule::to_string).collect();
                        return Some((slug, mode, rules.join(", then ")));
                    }
                    None
                });
            }
        }
    }
    let total = jobs.len();
    let mut failures: BTreeMap<String, Vec<String>> = BTreeMap::new();
    while let Some(done) = jobs.join_next().await {
        if let Some((slug, mode, rules)) = done.unwrap() {
            let case = format!("{slug}: {rules}");
            failures.entry(case).or_default().push(format!("{mode:?}"));
        }
    }
    assert!(total > 1000, "{total} cases");
    let found: BTreeSet<String> = failures
        .into_iter()
        .map(|(case, mut modes)| {
            modes.sort();
            modes.dedup();
            format!("{case}: {}", modes.join(" "))
        })
        .collect();
    let known: BTreeSet<String> = KNOWN.lines().map(str::to_owned).collect();
    let new: Vec<_> = found.difference(&known).cloned().collect();
    let gone: Vec<_> = known.difference(&found).cloned().collect();
    assert!(
        new.is_empty() && gone.is_empty(),
        "new:\n{}\nfixed, take them out of the list:\n{}",
        new.join("\n"),
        gone.join("\n")
    );
}

/// A provider that is busy or down is a temporary error, whoever does the retries.
#[tokio::test]
async fn grass_devices_and_vast_failures_are_temporary() {
    let mut failures = Vec::new();
    for (slug, path) in [
        ("grass", "/activeDevices"),
        ("vast-ai", "/api/v0/users/me/machine-earnings"),
    ] {
        let reader = readers().into_iter().find(|r| r.slug == slug).unwrap();
        for mode in [Mode::Server, Mode::Desktop, Mode::Check] {
            for code in [429, 503] {
                let rules = vec![always(path, Fault::Status(code))];
                let out = read(slug, reader.config, reader.replies.clone(), rules, mode).await;
                let text_ok = (slug, code) != ("grass", 429)
                    || out.error == "Cloudflare rate limit — will retry next collection cycle";
                if out.error_kind != Some(ErrorKind::Transient) || out.balance.is_some() || !text_ok
                {
                    failures.push(format!("{slug} {mode:?} {code}: {out:?}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// After an expired session, the failed login or second read is what the user is told.
#[tokio::test]
async fn a_failure_after_an_expired_session_keeps_its_kind() {
    let mut failures = Vec::new();
    for (slug, login, balance) in [
        ("bitping", "/auth/login", "/api/v2/payouts/earnings"),
        (
            "honeygain",
            "/api/v1/users/tokens",
            "/api/v1/users/balances",
        ),
        (
            "iproyal",
            "/api/v1/users/tokens",
            "/api/v1/users/me/balance-dashboard",
        ),
    ] {
        let reader = readers().into_iter().find(|r| r.slug == slug).unwrap();
        for (path, fault, kind) in [
            (login, Fault::Status(503), ErrorKind::Transient),
            (login, Fault::Status(403), ErrorKind::Auth),
            (balance, Fault::Status(401), ErrorKind::Auth),
            (balance, Fault::Drop, ErrorKind::Transient),
            (login, Fault::Drop, ErrorKind::Transient),
        ] {
            let rules = vec![
                Rule {
                    to: 0,
                    ..always(balance, Fault::Status(401))
                },
                Rule {
                    from: 1,
                    ..always(path, fault)
                },
            ];
            let out = read(
                slug,
                reader.config,
                reader.replies.clone(),
                rules,
                Mode::Server,
            )
            .await;
            if out.error_kind != Some(kind) {
                failures.push(format!("{slug} {path} {fault:?}: {out:?}"));
            }
            // The very first request that is cut off says the same as a later one.
            if fault == Fault::Drop {
                let rules = vec![always(path, fault)];
                let replies = reader.replies.clone();
                let out = read(slug, reader.config, replies, rules, Mode::Server).await;
                if out.error_kind != Some(kind) {
                    failures.push(format!("{slug} first {path} {fault:?}: {out:?}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Of three Storj nodes the first one fails. The user is told which node it is and what went
/// wrong, without the login in its address.
#[tokio::test]
async fn a_failed_storj_node_is_named_when_other_nodes_follow() {
    let storj = readers().into_iter().find(|r| r.slug == "storj").unwrap();
    // Built from parts, so that secret scanners skip the made-up login.
    let login = ["alice", "s3cr3t-pw"].join(":");
    for (fault, kind) in [
        (Fault::Status(503), ErrorKind::Transient),
        (Fault::Empty, ErrorKind::Shape),
    ] {
        let rules = vec![Rule {
            to: 0,
            ..always("/api/sno/estimated-payout", fault)
        }];
        let (base, _server) = serve(storj.replies.clone(), rules).await;
        // The same server under three spellings of its address.
        let urls = [
            base.replace("http://", &format!("http://{login}@")),
            base.replace("127.0.0.1", "127.1"),
            base.replace("127.0.0.1", "127.0.1"),
        ];
        let out = providers::collect(
            "storj",
            &BTreeMap::from([("api_url".to_owned(), urls.join(","))]),
            Context::default(),
            None,
            &HttpClient::default().with_proxy_env(cashpilot_collectors_live::ProxyEnv::default()),
            &EndpointOverrides::new(),
        )
        .await;
        let node = format!("Storagenode at {base}: ");
        assert!(out.error.starts_with(&node), "{fault:?}: {out:?}");
        assert!(!out.error.contains("alice"), "{fault:?}: {out:?}");
        assert!(!out.error.contains("s3cr3t-pw"), "{fault:?}: {out:?}");
        assert_eq!(out.error_kind, Some(kind), "{fault:?}: {out:?}");
        assert_eq!(out.balance, None, "{fault:?}: {out:?}");
    }
}

/// The state of a Storj node is a hint. Without it, both balances still count and the log says
/// which node gave no state. A child process makes the reads, so that this test can read its log.
#[tokio::test]
async fn a_storj_balance_survives_a_node_that_gives_no_state() {
    const CHILD: &str = "CASHPILOT_TEST_STORJ_STATE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_storj_balance_survives_a_node_that_gives_no_state",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr).into_owned();
        assert!(child.status.success(), "{log}");
        let lines: Vec<_> = log
            .lines()
            .filter(|l| l.contains("did not give its state"))
            .collect();
        assert_eq!(lines.len(), 2, "{log}");
        assert!(
            lines.iter().all(|l| l.contains("http://127.0.0.1:")),
            "{log}"
        );
        assert!(lines[1].contains("(HTTP 500)"), "{log}");
        return;
    }
    let storj = readers().into_iter().find(|r| r.slug == "storj").unwrap();
    for fault in [Fault::Drop, Fault::Status(500)] {
        // The first of the two nodes.
        let rules = vec![Rule {
            to: 0,
            ..always("/api/sno/", fault)
        }];
        let replies = storj.replies.clone();
        let out = read("storj", storj.config, replies, rules, Mode::Server).await;
        assert_eq!(out.state, State::Reading, "{fault:?}: {out:?}");
        assert_eq!(out.balance, Some(5.0), "{fault:?}");
        assert!(!out.warning, "{fault:?}: {out:?}");
    }
}
