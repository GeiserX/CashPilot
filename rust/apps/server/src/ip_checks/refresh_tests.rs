//! What the online IP checks ask for, how often, and what stops them: a free service that
//! says "too many" or "not now" must not be asked again before its time.

use chrono::TimeZone;

use super::*;

const IP: &str = "8.8.8.8";
const OTHER: &str = "1.1.1.1";
/// 2026-06-01 01:00 UTC: 23 hours of the day are left.
const NOW: i64 = 1_780_275_600;

/// A provider that plays back one answer per lookup, and records who was asked with which key.
#[derive(Default)]
struct Scripted {
    answers: Mutex<Vec<Result<Value, Failure>>>,
    asked: Mutex<Vec<(String, String, String)>>,
}

#[async_trait::async_trait]
impl Client for Scripted {
    async fn download(&self, _: &str) -> Result<Vec<u8>, Failure> {
        Err(Failure::Unavailable)
    }
    async fn lookup(&self, id: &str, ip: &str, key: &str) -> Result<Value, Failure> {
        self.asked
            .lock()
            .unwrap()
            .push((id.into(), ip.into(), key.into()));
        let mut answers = self.answers.lock().unwrap();
        if answers.is_empty() {
            Err(Failure::Unavailable)
        } else {
            answers.remove(0)
        }
    }
    async fn nodes(&self, _: &str, _: &BTreeMap<String, String>) -> Result<Vec<Value>, Failure> {
        Ok(Vec::new())
    }
    async fn reward(
        &self,
        _: &str,
        _: &BTreeMap<String, String>,
        _: bool,
    ) -> Result<cashpilot_collectors_live::providers::mysterium::ClaimOutcome, Failure> {
        Err(Failure::Unavailable)
    }
}

struct World {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    client: Arc<Scripted>,
}

impl World {
    fn online() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        store.set_config("ip_checks", "online").unwrap();
        Self {
            _dir: dir,
            store: Arc::new(store),
            client: Arc::default(),
        }
    }

    /// The checks as they are at `now`. The cache file is shared, the clock is not.
    fn at(&self, now: i64) -> Arc<Checks> {
        Arc::new(Checks::new(
            self.store.clone(),
            Some(Utc.timestamp_opt(now, 0).unwrap()),
            self.client.clone(),
            Settings {
                mode: String::new(),
                asn_url: String::new(),
                reputation_url: String::new(),
            },
        ))
    }

    /// Ask at `now` with `answer` waiting; how many lookups that made.
    async fn ask(&self, ip: &str, now: i64, force: bool, answer: Result<Value, Failure>) -> usize {
        *self.client.answers.lock().unwrap() = vec![answer];
        let before = self.client.asked.lock().unwrap().len();
        self.at(now).refresh(ip, force).await.unwrap();
        self.client.asked.lock().unwrap().len() - before
    }

    fn score(&self, ip: &str, now: i64) -> Value {
        let config = self.store.get_all_config().unwrap();
        self.at(now)
            .score(ip, "unknown", &config, false, false, false)
            .unwrap()
    }

    fn source(&self, id: &str, now: i64) -> Value {
        let config = self.store.get_all_config().unwrap();
        let status = self.at(now).status(&config).unwrap();
        let sources = status["sources"].as_array().unwrap();
        sources.iter().find(|s| s["id"] == id).unwrap().clone()
    }
}

fn home_line(ip: &str) -> Result<Value, Failure> {
    Ok(
        json!({"status": "ok", ip: {"network": {"type": "Residential"}, "detections": {"vpn": false}}}),
    )
}

#[tokio::test]
async fn a_good_answer_is_kept_for_a_day_and_only_the_owner_can_renew_it_early() {
    let w = World::online();
    assert_eq!(w.ask(IP, NOW, false, home_line(IP)).await, 1);
    let score = w.score(IP, NOW + 60);
    assert_eq!(score["verdict"], "good", "{score}");
    assert_eq!(score["state"], "fresh");

    assert_eq!(w.ask(IP, NOW + 3_600, false, home_line(IP)).await, 0);
    assert_eq!(w.ask(IP, NOW + 3_600, true, home_line(IP)).await, 1);
    assert_eq!(
        w.ask(IP, NOW + 3_601 + 86_400, false, home_line(IP)).await,
        1
    );

    // Past its day the answer still counts, but it is not called fresh.
    let old = w.score(IP, NOW + 5 * 86_400);
    assert_eq!(old["verdict"], "good", "{old}");
    assert_eq!(old["state"], "local_only");
}

#[tokio::test]
async fn a_failing_source_is_asked_less_and_less_even_when_the_owner_insists() {
    let w = World::online();
    let mut now = NOW;
    for wait in [300, 600, 1_200, 2_400, 4_800, 9_600, 19_200, 21_600, 21_600] {
        assert_eq!(
            w.ask(IP, now, false, Err(Failure::Unavailable)).await,
            1,
            "{wait}"
        );
        for force in [false, true] {
            let early = w.ask(IP, now + wait - 1, force, home_line(IP)).await;
            assert_eq!(early, 0, "asked before {wait} s, force={force}");
        }
        now += wait;
    }
    // An answer ends the row of failures, and the next failure starts from 5 minutes again.
    assert_eq!(w.ask(IP, now, false, home_line(IP)).await, 1);
    now += 86_400;
    assert_eq!(w.ask(IP, now, false, Err(Failure::Unavailable)).await, 1);
    assert_eq!(w.ask(IP, now + 299, false, home_line(IP)).await, 0);
    assert_eq!(w.ask(IP, now + 300, false, home_line(IP)).await, 1);
}

/// The limit belongs to this installation, not to one address.
#[tokio::test]
async fn a_rate_limited_source_is_left_alone_for_every_address() {
    let w = World::online();
    assert_eq!(
        w.ask(IP, NOW, false, Err(Failure::RateLimited(7_200)))
            .await,
        1
    );
    assert_eq!(w.source("proxycheck", NOW + 200)["paused_for"], 7_000);
    for force in [false, true] {
        assert_eq!(w.ask(OTHER, NOW + 7_199, force, home_line(OTHER)).await, 0);
    }
    assert_eq!(w.ask(OTHER, NOW + 7_200, false, home_line(OTHER)).await, 1);

    // A 200 that says the quota is used up counts the same, until the next UTC day.
    let w = World::online();
    let spent = json!({"status": "denied", "message": "Daily query limit reached."});
    assert_eq!(w.ask(IP, NOW, false, Ok(spent)).await, 1);
    let midnight = NOW - NOW % 86_400 + 86_400;
    assert_eq!(w.ask(IP, midnight - 1, true, home_line(IP)).await, 0);
    assert_eq!(w.ask(IP, midnight, false, home_line(IP)).await, 1);
}

#[tokio::test]
async fn the_daily_cap_holds_until_midnight_utc() {
    let w = World::online();
    w.ask(IP, NOW, false, home_line(IP)).await;
    let first = w.source("proxycheck", NOW);
    assert_eq!(
        (&first["used_today"], &first["daily_cap"]),
        (&json!(1), &json!(80))
    );

    let db = w.at(NOW).cache().unwrap();
    db.execute("UPDATE budget SET used=? WHERE source='proxycheck'", [79])
        .unwrap();
    assert_eq!(w.ask(OTHER, NOW, false, home_line(OTHER)).await, 1);
    assert_eq!(w.ask("9.9.9.9", NOW, true, home_line("9.9.9.9")).await, 0);
    // Nothing can be asked, so the card must not promise an answer.
    assert_eq!(w.score("9.9.9.9", NOW)["state"], "local_only");

    let midnight = NOW - NOW % 86_400 + 86_400;
    assert_eq!(w.source("proxycheck", midnight)["used_today"], 0);
    assert_eq!(
        w.ask("9.9.9.9", midnight, false, home_line("9.9.9.9"))
            .await,
        1
    );
}

/// Each source sees the address and its own key. One that needs a key is not asked without it.
#[tokio::test]
async fn a_key_goes_to_its_own_source_and_never_back_to_the_page() {
    let w = World::online();
    w.ask(IP, NOW, false, home_line(IP)).await;
    let call = |id: &str, ip: &str, key: &str| (id.to_owned(), ip.to_owned(), key.to_owned());
    let asked = std::mem::take(&mut *w.client.asked.lock().unwrap());
    assert_eq!(asked, [call("proxycheck", IP, "")]);

    let (ipapi, abuse) = ("made up for ipapi", "made up for abuse");

    w.store
        .set_config("ip_checks_ipapi_api_key", ipapi)
        .unwrap();
    w.store
        .set_config("ip_checks_abuseipdb_api_key", abuse)
        .unwrap();
    w.ask(OTHER, NOW, false, home_line(OTHER)).await;
    let asked = w.client.asked.lock().unwrap().clone();
    assert_eq!(
        asked,
        [
            call("proxycheck", OTHER, ""),
            call("ipapi_is", OTHER, ipapi),
            call("abuseipdb", OTHER, abuse),
        ]
    );

    let config = w.store.get_all_config().unwrap();
    let shown = w.at(NOW).status(&config).unwrap();
    for key in [ipapi, abuse] {
        assert!(!shown.to_string().contains(key), "{shown}");
    }
    for (id, key_set, key_required) in [
        ("proxycheck", false, false),
        ("ipapi_is", true, true),
        ("abuseipdb", true, true),
    ] {
        let source = w.source(id, NOW);
        assert_eq!(source["key_set"], key_set, "{id}");
        assert_eq!(source["key_required"], key_required, "{id}");
    }
}

/// Back in local mode nothing is asked, and what a service once said is no longer used.
#[tokio::test]
async fn local_mode_asks_nobody_and_ignores_older_answers() {
    let w = World::online();
    w.ask(IP, NOW, false, home_line(IP)).await;
    w.store.set_config("ip_checks", "local").unwrap();
    assert_eq!(w.ask(IP, NOW + 86_400, true, home_line(IP)).await, 0);
    let score = w.score(IP, NOW + 60);
    assert_eq!(score["verdict"], "unknown", "{score}");
    assert_eq!(score["sources"], json!([]));
}

/// A list that was never downloaded says nothing about an address: "not checked", not "clean".
#[test]
fn a_missing_list_is_not_checked_and_a_present_one_is() {
    let w = World::online();
    let checks = w.at(NOW);
    let make = |file: &str, table: &str| {
        let db = Connection::open(checks.dir.join(file)).unwrap();
        db.execute_batch(table).unwrap();
        db
    };
    make(
        "ipgeo.sqlite",
        "CREATE TABLE ranges(start TEXT,end TEXT,asn INTEGER,name TEXT,cc TEXT)",
    )
    .execute(
        "INSERT INTO ranges VALUES(?,?,64499,'EXAMPLE-ISP','ES')",
        params![key("8.8.0.0").unwrap(), key("8.8.255.255").unwrap()],
    )
    .unwrap();
    make("ipq-dc.sqlite", "CREATE TABLE nets(start TEXT,end TEXT)")
        .execute(
            "INSERT INTO nets VALUES(?,?)",
            params![key("8.8.8.0").unwrap(), key("8.8.8.255").unwrap()],
        )
        .unwrap();
    make(
        "ipq-vpn_asn.sqlite",
        "CREATE TABLE asns(asn INTEGER);INSERT INTO asns VALUES(64500)",
    );

    let inside = checks.signals(IP);
    assert_eq!(inside["asn"]["number"], 64_499);
    assert_eq!(inside["in"], json!({"dc": true, "vpn_asn": false}));
    let outside = checks.signals("8.8.9.1");
    assert_eq!(outside["in"], json!({"dc": false, "vpn_asn": false}));
    // No network for the address, so a list of networks cannot answer either.
    assert_eq!(checks.signals(OTHER)["in"], json!({"dc": false}));

    let score = w.score(IP, NOW);
    assert_eq!(score["verdict"], "poor");
    assert_eq!(score["flags"]["hosting"], true);
    assert_eq!(score["flags"]["tor"], Value::Null);
}
