//! Did anything ever arrive at a payout address? "No" needs a complete and well-formed
//! answer, because it can start an overdue warning. Every other answer is "could not tell".
//!
//! The explorers are one HTTP server on loopback. The clock of tokio is paused, so the
//! wait between two Etherscan requests takes no time.
use super::*;
use tokio::{net::TcpListener, sync::Notify};

const EVM: &str = "0xabababababababababababababababababababab";
const OTHER: &str = "0xcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
const BTC: &str = "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq";
const KAS: &str = "kaspa:qqkqkzjvr7zwxxmjxjkmxxdwju9kjs6e9u82uh59z07vgaks6gg62v8707g73";
const KEY: &str = "dummy-key-123";
const ALL_LISTS: [&str; 8] = [
    "tokentx",
    "tokennfttx",
    "token1155tx",
    "txlist",
    "txlistinternal",
    "getminedblocks/blocks",
    "getminedblocks/uncles",
    "txsBeaconWithdrawal",
];

type Reply = (u16, String);
type Script = Arc<dyn Fn(&HashMap<String, String>) -> Reply + Send + Sync>;

struct Explorer {
    chains: Chains,
    client: reqwest::Client,
    script: Arc<Mutex<Script>>,
    /// The query of each request. `list` is the action with its block type.
    seen: Arc<Mutex<Vec<HashMap<String, String>>>>,
}

fn ok(body: Value) -> Reply {
    (200, body.to_string())
}

fn empty() -> Reply {
    ok(json!({"status":"0","message":"No transactions found","result":[]}))
}

fn rows(rows: Value) -> Value {
    json!({"status":"1","message":"OK","result":rows})
}

impl Explorer {
    async fn new(
        script: impl Fn(&HashMap<String, String>) -> Reply + Send + Sync + 'static,
    ) -> Self {
        crate::worker_proxy::ensure_tls_provider();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let script: Arc<Mutex<Script>> = Arc::new(Mutex::new(Arc::new(script)));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (answers, log) = (script.clone(), seen.clone());
        let app = Router::new().fallback(move |uri: Uri| {
            let (answers, log) = (answers.clone(), log.clone());
            async move {
                let mut query: HashMap<String, String> =
                    url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                        .into_owned()
                        .collect();
                query.insert("path".into(), uri.path().into());
                if let Some(action) = query.get("action") {
                    let list = match query.get("blocktype") {
                        Some(kind) => format!("{action}/{kind}"),
                        None => action.clone(),
                    };
                    query.insert("list".into(), list);
                }
                let script = answers.lock().unwrap().clone();
                let (status, body) = script(&query);
                log.lock().unwrap().push(query);
                (StatusCode::from_u16(status).unwrap(), body).into_response()
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut chains = Chains::default();
        for (key, value) in [
            ("CASHPILOT_ONCHAIN_URL_BITCOIN", format!("{base}/btc")),
            ("CASHPILOT_ONCHAIN_URL_KASPA", format!("{base}/kas")),
            ("CASHPILOT_ONCHAIN_URL_ETHEREUM", base.clone()),
            ("CASHPILOT_ONCHAIN_URL_POLYGON", base.clone()),
            ("etherscan", format!("{base}/etherscan")),
            ("CASHPILOT_ETHERSCAN_API_KEY", KEY.to_owned()),
        ] {
            chains.endpoints.insert(key.into(), value);
        }
        Self {
            chains,
            client: client(),
            script,
            seen,
        }
    }

    /// Etherscan with these answers, and no transactions in every other list.
    async fn etherscan(answers: Vec<(&'static str, Value)>) -> Self {
        let explorer = Self::new(|_| empty()).await;
        explorer.answer_lists(answers);
        explorer
    }

    async fn bitcoin(chain: Value, mempool: Value) -> Self {
        Self::new(move |_| ok(json!({"address":BTC,"chain_stats":chain,"mempool_stats":mempool})))
            .await
    }

    fn answer(&self, script: impl Fn(&HashMap<String, String>) -> Reply + Send + Sync + 'static) {
        *self.script.lock().unwrap() = Arc::new(script);
    }

    fn answer_lists(&self, answers: Vec<(&'static str, Value)>) {
        self.answer(move |query| {
            answers
                .iter()
                .find(|(list, _)| query["list"] == *list)
                .map_or_else(empty, |(_, body)| ok(body.clone()))
        });
    }

    async fn read(&self, chain: &str, address: &str) -> Value {
        self.chains
            .receipt(&self.client, chain, address, false)
            .await
    }

    async fn fresh(&self, chain: &str, address: &str) -> Value {
        self.chains
            .receipt(&self.client, chain, address, true)
            .await
    }

    fn lists(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter().map(|query| query["list"].clone()).collect()
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    /// Let this many seconds pass for every stored answer and every pause.
    fn age(&self, seconds: u64) {
        let older = |at: &mut Instant| {
            *at = at
                .checked_sub(Duration::from_secs(seconds))
                .unwrap_or_else(Instant::now)
        };
        let mut state = self.chains.receipts.state.lock().unwrap();
        for (expires, _, retry) in state.hits.values_mut() {
            older(expires);
            older(retry);
        }
        for (until, _) in state.paused.values_mut() {
            older(until);
        }
        for (expires, _) in self.chains.balances.lock().unwrap().values_mut() {
            older(expires);
        }
        for until in self.chains.paused.lock().unwrap().values_mut() {
            older(until);
        }
    }
}

/// A new connection for each request: a paused clock can jump past an idle limit.
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap()
}

#[track_caller]
fn arrived(answer: &Value, want: bool) {
    assert_eq!(answer["state"], "known", "{answer}");
    assert_eq!(answer["arrived"], want, "{answer}");
    assert_eq!(answer["reason"], Value::Null, "{answer}");
}

#[track_caller]
fn untold(answer: &Value, reason: &str) {
    assert_eq!(answer["state"], "unreachable", "{answer}");
    assert_eq!(answer["arrived"], Value::Null, "{answer}");
    assert_eq!(answer["reason"], reason, "{answer}");
}

fn utxo(funded: Value, funded_sum: Value, spent: Value, spent_sum: Value) -> Value {
    json!({"tx_count":1,"funded_txo_count":funded,"funded_txo_sum":funded_sum,
        "spent_txo_count":spent,"spent_txo_sum":spent_sum})
}

fn none() -> Value {
    utxo(json!(0), json!(0), json!(0), json!(0))
}

fn n(funded: i64, funded_sum: i64, spent: i64, spent_sum: i64) -> Value {
    utxo(
        json!(funded),
        json!(funded_sum),
        json!(spent),
        json!(spent_sum),
    )
}

/// One incoming row of each list, and a value that is not there.
fn row(list: &str) -> Value {
    match list {
        "tokentx" => json!({"from":OTHER,"to":EVM,"value":"5"}),
        "tokennfttx" => json!({"from":OTHER,"to":EVM,"tokenID":"7"}),
        "token1155tx" => json!({"from":OTHER,"to":EVM,"tokenID":"7","tokenValue":"3"}),
        "txlist" => {
            json!({"from":OTHER,"to":EVM,"value":"1","isError":"0","txreceipt_status":"1"})
        }
        "txlistinternal" => {
            json!({"from":OTHER,"to":EVM,"value":"1","isError":"0","type":"call"})
        }
        "getminedblocks/blocks" | "getminedblocks/uncles" => {
            json!({"blockNumber":"1","timeStamp":"1","blockReward":"7"})
        }
        "txsBeaconWithdrawal" => json!({"address":EVM,"amount":"32"}),
        other => panic!("no row for {other}"),
    }
}

fn with(list: &str, changes: Value) -> Value {
    let mut row = row(list);
    for (key, value) in changes.as_object().unwrap() {
        row[key] = value.clone();
    }
    row
}

fn without(list: &str, key: &str) -> Value {
    let mut row = row(list);
    row.as_object_mut().unwrap().remove(key).unwrap();
    row
}

#[tokio::test(start_paused = true)]
async fn bitcoin_counts_only_confirmed_funding() {
    for (chain, mempool, want) in [
        (n(1, 5000, 0, 0), none(), Some(true)),
        // All of it was moved on: it still arrived.
        (n(1, 5000, 1, 5000), none(), Some(true)),
        (none(), none(), Some(false)),
        // An output may be worth nothing.
        (n(1, 0, 0, 0), none(), Some(false)),
        (n(2, 5000, 1, 0), none(), Some(true)),
        // A payment in the mempool can still be dropped: not yes and not no.
        (none(), n(1, 5000, 0, 0), None),
        // Pending spending of confirmed money.
        (n(1, 5000, 0, 0), n(0, 0, 1, 5000), Some(true)),
    ] {
        let explorer = Explorer::bitcoin(chain.clone(), mempool.clone()).await;
        let answer = explorer.read("bitcoin", BTC).await;
        match want {
            Some(want) => arrived(&answer, want),
            None => untold(&answer, "incomplete"),
        }
        assert_eq!(answer["address"], BTC);
    }
}

#[tokio::test(start_paused = true)]
async fn bitcoin_figures_that_disagree_are_not_believed() {
    let odd = |key: &str, value: Value| {
        let mut block = n(1, 5000, 0, 0);
        block[key] = value;
        block
    };
    for (chain, mempool) in [
        (n(0, 150000, 1, 150000), none()),
        (n(1, 5000, 0, 5000), none()),
        (n(0, 0, 1, 5), none()),
        (n(1, 5000, 2, 5000), none()),
        (n(1, 5000, 1, 6000), none()),
        // Pending money does not pay for confirmed spending.
        (n(1, 5000, 2, 5000), n(1, 10, 0, 0)),
        // Pending spending of outputs or money that never came.
        (n(1, 5000, 0, 0), n(0, 0, 2, 5000)),
        (n(1, 5000, 0, 0), n(0, 0, 1, 9000)),
        (odd("funded_txo_count", json!(true)), none()),
        (odd("funded_txo_count", json!("1")), none()),
        (odd("funded_txo_count", json!(1.0)), none()),
        (odd("funded_txo_sum", json!(-1)), none()),
        (odd("tx_count", json!([])), none()),
        (odd("tx_count", Value::Null), none()),
        (none(), odd("tx_count", Value::Null)),
        (none(), Value::Null),
        (Value::Null, none()),
    ] {
        let explorer = Explorer::bitcoin(chain.clone(), mempool.clone()).await;
        let answer = explorer.read("bitcoin", BTC).await;
        assert_eq!(answer["arrived"], Value::Null, "{chain} {mempool}");
        untold(&answer, FAILED);
    }
    let explorer = Explorer::new(|_| {
        ok(json!({"address":"bc1qother","chain_stats":none(),"mempool_stats":none()}))
    })
    .await;
    untold(&explorer.read("bitcoin", BTC).await, FAILED);
    let explorer =
        Explorer::new(|_| ok(json!({"chain_stats":none(),"mempool_stats":none()}))).await;
    untold(&explorer.read("bitcoin", BTC).await, FAILED);
}

/// The public indexer can drop old history, so a zero balance proves nothing.
#[tokio::test(start_paused = true)]
async fn kaspa_shows_a_receipt_only_by_its_balance() {
    let balance =
        |amount: u64| move |_: &HashMap<_, _>| ok(json!({"address":KAS,"balance":amount}));
    let explorer = Explorer::new(balance(5)).await;
    arrived(&explorer.read("kaspa", KAS).await, true);
    let explorer = Explorer::new(balance(0)).await;
    untold(&explorer.read("kaspa", KAS).await, "kaspa_history");
    let explorer = Explorer::new(|_| (503, String::new())).await;
    untold(&explorer.read("kaspa", KAS).await, FAILED);
}

/// The lists are written out here: a list that is no longer asked must fail this test.
#[tokio::test(start_paused = true)]
async fn nothing_arrived_needs_every_list_of_the_chain() {
    for (chain, id, lists) in [
        ("ethereum", "1", &ALL_LISTS[..]),
        ("polygon", "137", &ALL_LISTS[..6]),
    ] {
        let explorer = Explorer::etherscan(vec![]).await;
        arrived(&explorer.read(chain, EVM).await, false);
        assert_eq!(explorer.lists(), lists, "{chain}");
        for query in explorer.seen.lock().unwrap().iter() {
            assert_eq!(query["chainid"], id);
            assert_eq!(query["address"], EVM);
            assert_eq!(query["offset"], "100");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_incoming_row_of_any_list_is_a_receipt() {
    let capitals = EVM.to_uppercase().replace("0X", "0x");
    let mut cases: Vec<(&str, Value)> = ALL_LISTS.map(|list| (list, row(list))).into();
    cases.extend([
        ("tokentx", with("tokentx", json!({"to":capitals}))),
        // The money of a creation goes to the contract made at the address.
        (
            "txlist",
            with(
                "txlist",
                json!({"to":"","contractAddress":EVM,"value":"42"}),
            ),
        ),
        (
            "txlistinternal",
            with(
                "txlistinternal",
                json!({"to":"","contractAddress":EVM,"type":"create"}),
            ),
        ),
        // From before receipts had a status.
        ("txlist", with("txlist", json!({"txreceipt_status":""}))),
        (
            "txlistinternal",
            with("txlistinternal", json!({"type":"selfdestruct"})),
        ),
    ]);
    for (list, row) in cases {
        for chain in ["ethereum", "polygon"] {
            if chain == "polygon" && ALL_LISTS[6..].contains(&list) {
                continue;
            }
            let explorer = Explorer::etherscan(vec![(list, rows(json!([row])))]).await;
            let answer = explorer.read(chain, EVM).await;
            assert_eq!(answer["arrived"], true, "{chain} {list} {row}: {answer}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_row_that_brought_nothing_in_is_no_receipt() {
    for (list, changes) in [
        // Address poisoning sends transfers of nothing.
        ("tokentx", json!({"value":"0"})),
        ("token1155tx", json!({"tokenValue":"0"})),
        ("txlist", json!({"value":"0"})),
        ("txlistinternal", json!({"value":"0"})),
        ("getminedblocks/blocks", json!({"blockReward":"0"})),
        ("txsBeaconWithdrawal", json!({"amount":"0"})),
        // From the address to itself.
        ("tokentx", json!({"from":EVM})),
        ("tokennfttx", json!({"from":EVM})),
        ("token1155tx", json!({"from":EVM})),
        ("txlist", json!({"from":EVM})),
        ("txlistinternal", json!({"from":EVM})),
        // Out of the address, or about another one.
        ("tokentx", json!({"from":EVM,"to":OTHER})),
        ("txlist", json!({"from":EVM,"to":OTHER})),
        ("txlist", json!({"to":"","contractAddress":OTHER})),
        ("txsBeaconWithdrawal", json!({"address":OTHER})),
        // Failed.
        ("txlist", json!({"isError":"1"})),
        ("txlist", json!({"txreceipt_status":"0"})),
        ("txlistinternal", json!({"isError":"1"})),
        // Runs code and moves no money.
        ("txlistinternal", json!({"type":"delegatecall"})),
        ("txlistinternal", json!({"type":"staticcall"})),
        ("txlistinternal", json!({"type":"callcode"})),
    ] {
        let row = with(list, changes);
        let explorer = Explorer::etherscan(vec![(list, rows(json!([row])))]).await;
        let answer = explorer.read("ethereum", EVM).await;
        assert_eq!(answer["arrived"], false, "{list} {row}: {answer}");
        assert!(explorer.lists().iter().any(|asked| asked == list), "{list}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_malformed_list_never_means_nothing_arrived() {
    let uint256_and_one = (BigUint::from(1u8) << 256u32).to_string();
    let bodies = [
        json!({"status":"0","message":"NOTOK","result":[]}),
        json!({"status":"0","message":"Sorry","result":[]}),
        json!({"status":"0","message":[],"result":[]}),
        json!({"status":"0","message":{"a":1},"result":[]}),
        json!({"status":"0","message":"No transactions found","result":null}),
        json!({"status":"0","message":"No transactions found","result":[row("txlist")]}),
        json!({"status":"1","message":"OK","result":"not a list"}),
        json!({"status":"1","message":"NOTOK","result":[]}),
        json!({"result":[]}),
        json!(["not", "an", "object"]),
        rows(json!([{}])),
        rows(json!(["text"])),
    ]
    .map(|body| ("txlist", body));
    let malformed = [
        ("tokentx", without("tokentx", "from")),
        ("tokentx", without("tokentx", "to")),
        ("tokentx", with("tokentx", json!({"to":""}))),
        ("tokentx", with("tokentx", json!({"to":"0xabc"}))),
        ("tokentx", with("tokentx", json!({"to":format!(" {EVM}")}))),
        ("tokentx", with("tokentx", json!({"value":uint256_and_one}))),
        ("tokentx", with("tokentx", json!({"value":"9".repeat(79)}))),
        (
            "tokentx",
            with("tokentx", json!({"value":"1".repeat(5000)})),
        ),
        ("tokentx", with("tokentx", json!({"value":"\u{0665}"}))),
        ("tokentx", with("tokentx", json!({"value":""}))),
        ("tokentx", with("tokentx", json!({"value":"-1"}))),
        ("tokentx", with("tokentx", json!({"value":5}))),
        ("tokennfttx", without("tokennfttx", "tokenID")),
        ("tokennfttx", with("tokennfttx", json!({"to":null}))),
        ("token1155tx", without("token1155tx", "tokenID")),
        ("token1155tx", without("token1155tx", "tokenValue")),
        // Out of the address, but still not readable.
        (
            "token1155tx",
            with(
                "token1155tx",
                json!({"from":EVM,"to":OTHER,"tokenValue":null}),
            ),
        ),
        ("txlist", without("txlist", "isError")),
        ("txlist", with("txlist", json!({"isError":"2"}))),
        ("txlist", without("txlist", "txreceipt_status")),
        ("txlist", with("txlist", json!({"isError":"1","to":null}))),
        (
            "txlist",
            with("txlist", json!({"to":"","contractAddress":null})),
        ),
        ("txlistinternal", without("txlistinternal", "type")),
        (
            "txlistinternal",
            with("txlistinternal", json!({"type":"weird"})),
        ),
        (
            "getminedblocks/blocks",
            without("getminedblocks/blocks", "blockReward"),
        ),
        (
            "txsBeaconWithdrawal",
            without("txsBeaconWithdrawal", "address"),
        ),
    ]
    .map(|(list, row)| (list, rows(json!([row]))));
    for (list, body) in bodies.into_iter().chain(malformed) {
        let explorer = Explorer::etherscan(vec![(list, body.clone())]).await;
        let answer = explorer.read("ethereum", EVM).await;
        assert_eq!(answer["arrived"], Value::Null, "{list} {body}: {answer}");
        untold(&answer, FAILED);
    }
}

/// The next page could hold a receipt. One row less is the whole history.
#[tokio::test(start_paused = true)]
async fn a_full_page_without_a_receipt_is_not_decided() {
    let out = with("txlist", json!({"from":EVM,"to":OTHER}));
    let page = |length: usize| rows(Value::Array(vec![out.clone(); length]));
    let explorer = Explorer::etherscan(vec![("txlist", page(100))]).await;
    untold(&explorer.read("ethereum", EVM).await, "incomplete");
    // The lists after the full one are still read.
    assert_eq!(explorer.lists(), ALL_LISTS);

    let explorer = Explorer::etherscan(vec![("txlist", page(99))]).await;
    arrived(&explorer.read("ethereum", EVM).await, false);

    let explorer = Explorer::etherscan(vec![
        ("tokentx", page(100)),
        ("txlist", rows(json!([row("txlist")]))),
    ])
    .await;
    arrived(&explorer.read("ethereum", EVM).await, true);
}

#[tokio::test(start_paused = true)]
async fn a_list_that_failed_does_not_hide_a_receipt_in_a_later_one() {
    let failures: [Reply; 5] = [
        (503, String::new()),
        (302, String::new()),
        (200, "not json".into()),
        (200, "[".repeat(100_000) + &"]".repeat(100_000)),
        ok(json!({"status":"0","message":[],"result":[]})),
    ];
    for failure in failures {
        let explorer = Explorer::new(|_| empty()).await;
        let answer = failure.clone();
        explorer.answer(move |query| match &*query["list"] {
            "tokentx" => answer.clone(),
            "txlist" => ok(rows(json!([row("txlist")]))),
            _ => empty(),
        });
        arrived(&explorer.read("ethereum", EVM).await, true);

        // Without the receipt the same failure leaves the question open.
        let explorer = Explorer::new(move |query| match &*query["list"] {
            "tokentx" => failure.clone(),
            _ => empty(),
        })
        .await;
        untold(&explorer.read("ethereum", EVM).await, FAILED);
        assert_eq!(explorer.lists(), ALL_LISTS);
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_of_the_key_stops_both_chains() {
    for (text, reason) in [
        ("Invalid API Key (#err2)", "key_refused"),
        ("Max calls per sec rate limit reached (3/sec)", LIMITED),
        // It names a key, but it is a limit.
        (
            "Max rate limit reached, please use API Key for higher rate limit",
            LIMITED,
        ),
    ] {
        let refusal = json!({"status":"0","message":"NOTOK","result":text});
        let explorer = Explorer::etherscan(vec![
            ("tokentx", refusal),
            ("txlist", rows(json!([row("txlist")]))),
        ])
        .await;
        untold(&explorer.read("ethereum", EVM).await, reason);
        assert_eq!(explorer.lists(), ["tokentx"], "{text}");
        for (chain, address) in [("ethereum", OTHER), ("polygon", EVM)] {
            untold(&explorer.read(chain, address).await, reason);
        }
        assert_eq!(explorer.requests(), 1, "{text}");

        // A skipped request does not make the pause longer.
        explorer.age(299);
        untold(&explorer.read("polygon", EVM).await, reason);
        explorer.answer_lists(vec![("txlist", rows(json!([row("txlist")])))]);
        explorer.age(2);
        arrived(&explorer.read("polygon", EVM).await, true);
    }
    let explorer = Explorer::new(|_| (429, String::new())).await;
    untold(&explorer.read("ethereum", EVM).await, LIMITED);
    untold(&explorer.read("polygon", EVM).await, LIMITED);
    assert_eq!(explorer.requests(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_plain_failure_stops_only_its_own_chain() {
    let failed = json!({"status":"0","message":"NOTOK","result":[]});
    let explorer = Explorer::etherscan(vec![("tokentx", failed)]).await;
    untold(&explorer.read("ethereum", EVM).await, FAILED);
    let sent = explorer.requests();
    explorer.answer_lists(vec![("txlist", rows(json!([row("txlist")])))]);
    untold(&explorer.read("ethereum", EVM).await, FAILED);
    assert_eq!(explorer.requests(), sent, "no request during the pause");
    arrived(&explorer.read("polygon", EVM).await, true);
    explorer.age(301);
    arrived(&explorer.read("ethereum", EVM).await, true);
}

/// Two addresses wait in one line. When the first fails, the second stops too.
#[tokio::test(start_paused = true)]
async fn a_waiting_address_stops_when_the_explorer_fails() {
    let explorer = Explorer::new(|query| {
        if query["address"] == EVM {
            (503, String::new())
        } else {
            empty()
        }
    })
    .await;
    let (first, second) = tokio::join!(
        explorer.read("polygon", EVM),
        explorer.read("polygon", OTHER)
    );
    untold(&first, FAILED);
    untold(&second, FAILED);
    let seen = explorer.seen.lock().unwrap();
    let sent = seen.iter().filter(|q| q["address"] == OTHER).count();
    assert!(sent < 6, "{sent} requests");
}

/// An error of the explorer can repeat the key and the address.
#[tokio::test(start_paused = true)]
async fn the_text_of_the_explorer_is_not_passed_on() {
    for text in [format!("Bad {KEY} for {EVM}"), format!("Odd {EVM}")] {
        let body = json!({"status":"0","message":text,"result":text});
        let explorer = Explorer::etherscan(vec![("tokentx", body)]).await;
        let mut answer = explorer.read("polygon", EVM).await;
        assert_eq!(answer["arrived"], Value::Null);
        // The address asked for, not text of the explorer.
        assert_eq!(answer["address"].take(), EVM);
        let answer = answer.to_string();
        assert!(!answer.contains(KEY) && !answer.contains(EVM));
    }
}

#[tokio::test(start_paused = true)]
async fn a_no_is_kept_ten_minutes_and_a_yes_one_hour() {
    let explorer = Explorer::etherscan(vec![]).await;
    arrived(&explorer.read("polygon", EVM).await, false);
    let sent = explorer.requests();
    explorer.answer_lists(vec![("txlist", rows(json!([row("txlist")])))]);
    // The same address in capitals is the same question, and keeps its spelling.
    let capitals = EVM.to_uppercase().replace("0X", "0x");
    explorer.age(598);
    let again = explorer.read("polygon", &capitals).await;
    arrived(&again, false);
    assert_eq!(again["address"], capitals);
    assert_eq!(explorer.requests(), sent);
    explorer.age(3);
    arrived(&explorer.read("polygon", EVM).await, true);

    explorer.answer_lists(vec![]);
    explorer.age(3590);
    arrived(&explorer.read("polygon", EVM).await, true);
    explorer.age(20);
    arrived(&explorer.read("polygon", EVM).await, false);
}

/// The overdue warning asks again past the stored "no", so a payout of this minute counts.
#[tokio::test(start_paused = true)]
async fn a_fresh_read_skips_the_stored_answer() {
    let explorer = Explorer::etherscan(vec![]).await;
    arrived(&explorer.read("ethereum", EVM).await, false);
    explorer.answer_lists(vec![("txlist", rows(json!([row("txlist")])))]);
    arrived(&explorer.read("ethereum", EVM).await, false);
    arrived(&explorer.fresh("ethereum", EVM).await, true);
    arrived(&explorer.read("ethereum", EVM).await, true);
}

#[tokio::test(start_paused = true)]
async fn an_undecided_fresh_read_keeps_the_stored_answer() {
    let bitcoin = |chain: Value, mempool: Value| {
        move |_: &HashMap<_, _>| {
            ok(json!({"address":BTC,"chain_stats":chain,"mempool_stats":mempool}))
        }
    };
    let explorer = Explorer::new(bitcoin(none(), none())).await;
    arrived(&explorer.read("bitcoin", BTC).await, false);
    explorer.age(590);
    explorer.answer(bitcoin(none(), n(1, 1000, 0, 0)));
    untold(&explorer.fresh("bitcoin", BTC).await, "incomplete");
    arrived(&explorer.read("bitcoin", BTC).await, false);
    // No second request for 30 seconds, also after the stored answer ended.
    explorer.answer(bitcoin(n(1, 1000, 0, 0), none()));
    untold(&explorer.fresh("bitcoin", BTC).await, "incomplete");
    explorer.age(15);
    untold(&explorer.read("bitcoin", BTC).await, "incomplete");
    assert_eq!(explorer.requests(), 2);
    explorer.age(20);
    arrived(&explorer.fresh("bitcoin", BTC).await, true);
}

#[tokio::test(start_paused = true)]
async fn two_fresh_reads_at_once_send_one_request() {
    crate::worker_proxy::ensure_tls_provider();
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (began, go) = (started.clone(), release.clone());
    let calls = Arc::new(Mutex::new(0));
    let count = calls.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(move || {
        let (began, go, count) = (began.clone(), go.clone(), count.clone());
        async move {
            *count.lock().unwrap() += 1;
            began.notify_one();
            go.notified().await;
            axum::Json(json!({"address":BTC,"chain_stats":n(1, 1000, 0, 0),"mempool_stats":none()}))
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut chains = Chains::default();
    chains
        .endpoints
        .insert("CASHPILOT_ONCHAIN_URL_BITCOIN".into(), base);
    let client = client();
    let (first, second) = tokio::join!(chains.receipt(&client, "bitcoin", BTC, true), async {
        started.notified().await;
        let answer = chains.receipt(&client, "bitcoin", BTC, true).await;
        release.notify_one();
        answer
    });
    arrived(&first, true);
    untold(&second, "incomplete");
    assert_eq!(*calls.lock().unwrap(), 1);
}

#[tokio::test(start_paused = true)]
async fn some_questions_are_never_sent() {
    let zero = format!("0x{}", "0".repeat(40));
    let mut explorer = Explorer::new(|_| (500, String::new())).await;
    for (chain, address, state, reason) in [
        (
            "solana",
            "So11111111111111111111111111111111111111112",
            "unsupported",
            "solana",
        ),
        ("monero", "4AAAA", "unsupported", "monero"),
        ("ethereum-classic", EVM, "unsupported", "ethereum_classic"),
        ("sia", "x", "unsupported", "no_explorer"),
        ("notachain", "x", "unsupported", "no_explorer"),
        ("bitcoin", "not-an-address", "invalid", "invalid_address"),
        ("polygon", BTC, "invalid", "invalid_address"),
        // Where tokens are burned: nobody's payout address.
        ("ethereum", zero.as_str(), "invalid", "invalid_address"),
    ] {
        let answer = explorer.read(chain, address).await;
        assert_eq!(answer["state"], state, "{answer}");
        assert_eq!(answer["reason"], reason, "{answer}");
        assert_eq!(answer["arrived"], Value::Null, "{answer}");
    }
    explorer
        .chains
        .endpoints
        .insert("CASHPILOT_ETHERSCAN_API_KEY".into(), " ".into());
    let answer = explorer.read("polygon", EVM).await;
    assert_eq!(answer["state"], "no_key", "{answer}");
    assert_eq!(answer["arrived"], Value::Null, "{answer}");
    // A chain that is turned off is off for receipts too, with a key and without.
    for key in [" ", KEY] {
        let endpoints = &mut explorer.chains.endpoints;
        endpoints.insert("CASHPILOT_ETHERSCAN_API_KEY".into(), key.into());
        endpoints.insert("CASHPILOT_ONCHAIN_URL_POLYGON".into(), String::new());
        let answer = explorer.read("polygon", EVM).await;
        assert_eq!(answer["state"], "unsupported", "{answer}");
        assert_eq!(answer["reason"], "chain_off", "{answer}");
    }
    assert_eq!(explorer.requests(), 0);
}

/// The page looks `payouts.rcpt.why.<reason>` up. Without a text it cannot say why.
#[test]
fn every_reason_has_a_text() {
    let source = include_str!("../explorer.rs");
    let named = regex::Regex::new(
        r#"fail\(\s*"[a-z_]+",\s*"([a-z_]+)"|\(\s*"(key_refused)"|Some\("(incomplete)"\)|const (?:LIMITED|FAILED): &str = "([a-z_]+)""#,
    )
    .unwrap();
    let mut reasons: Vec<&str> = named
        .captures_iter(source)
        .map(|found| found.iter().flatten().nth(1).unwrap().as_str())
        .collect();
    reasons.sort_unstable();
    reasons.dedup();
    assert_eq!(
        reasons,
        [
            "chain_off",
            "ethereum_classic",
            "explorer_failed",
            "incomplete",
            "invalid_address",
            "kaspa_history",
            "key_refused",
            "monero",
            "no_explorer",
            "no_key",
            "rate_limited",
            "solana",
        ]
    );
    let raw = cashpilot_bundled_assets::locale_json("en").unwrap();
    let texts: Value = serde_json::from_slice(raw).unwrap();
    for reason in reasons {
        let key = match reason {
            "no_key" => "payouts.rcpt.no_key_tip".to_owned(),
            other => format!("payouts.rcpt.why.{other}"),
        };
        assert!(texts[&key].is_string(), "{key}");
    }
    assert!(texts["payouts.rcpt.why.unknown"].is_string());
}
