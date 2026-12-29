//! E13 vectors from Go `internal/noderead/noderead_test.go` and
//! `tequilapi_test.go` at `9aeb83bc`.

use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_earnings::catalog::NodeReadSpec;
use cashpilot_desktop_earnings::exchange::RateSource;
use cashpilot_desktop_earnings::noderead::{
    ExecRunner, LocalHttp, Output, compile, read_all, read_native, tequilapi_output,
};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

const NODE_ID: &str = "0x1111111111111111111111111111111111111111";

fn identity_and_history() -> String {
    format!(
        "{{\"id\":\"{NODE_ID}\",\"registration_status\":\"Registered\",\
\"earnings_tokens\":{{\"wei\":\"1250000000000000000\",\"ether\":\"1.25\",\"human\":\"1.250\"}},\
\"earnings_total_tokens\":{{\"wei\":\"9500000000000000000\",\"ether\":\"9.5\",\"human\":\"9.500\"}}}}\n\
{{\"items\":[{{\"amount\":4000,\"fees\":1000}},{{\"amount\":2000,\"fees\":500}}],\"page\":1}}"
    )
}

/// The node_read `services/bandwidth/mysterium.yml` declares.
fn mysterium_spec() -> NodeReadSpec {
    NodeReadSpec {
        command: vec!["sh".into(), "-c".into(), "id=$(wget ...)".into()],
        node: r#""id":"(0x[0-9a-fA-F]{40})""#.into(),
        balance: r#""earnings_tokens":\{[^}]*"ether":"([0-9]+(?:\.[0-9]+)?)""#.into(),
        lifetime: r#""earnings_total_tokens":\{[^}]*"ether":"([0-9]+(?:\.[0-9]+)?)""#.into(),
        settled_net: r#""amount":([0-9]+)"#.into(),
        settled_fees: r#""fees":([0-9]+)"#.into(),
    }
}

#[test]
fn extract_reads_the_catalogs_mysterium_answer() {
    let got = compile(Some(&mysterium_spec()))
        .unwrap()
        .extract(&identity_and_history())
        .unwrap();
    assert_eq!(got.node, NODE_ID);
    assert_eq!((got.balance, got.lifetime), (1.25, 9.5));
    assert_eq!(
        (got.settled_net, got.settled_fees),
        (Some(6000.0), Some(1500.0))
    );
    // Go JSON of a full reading.
    assert_eq!(
        serde_json::to_value(&got).unwrap(),
        serde_json::json!({"instance":0,"node":NODE_ID,"balance":1.25,"lifetime":9.5,
            "settledNet":6000.0,"settledFees":1500.0})
    );
}

#[test]
fn extract_refuses_what_is_not_a_reading() {
    let r = compile(Some(&mysterium_spec())).unwrap();
    for out in [
        String::new(),
        format!("{{\"id\":\"{NODE_ID}\",\"earnings_tokens\":{{\"ether\":\"1\"}}}}"),
        format!(
            "{{\"id\":\"{NODE_ID}\",\"earnings_tokens\":{{\"ether\":\"5\"}},\"earnings_total_tokens\":{{\"ether\":\"4\"}}}}"
        ),
    ] {
        assert!(r.extract(&out).is_none(), "{out}");
    }
    let got = r
        .extract(&format!(
            "{{\"id\":\"{NODE_ID}\",\"earnings_tokens\":{{\"ether\":\"1\"}},\"earnings_total_tokens\":{{\"ether\":\"2\"}}}}"
        ))
        .unwrap();
    assert_eq!((got.settled_net, got.settled_fees), (None, None));
}

#[test]
fn compile_refuses_a_malformed_spec() {
    let good = NodeReadSpec {
        command: vec!["true".into()],
        node: r"id=(\w+)".into(),
        balance: r"b=([0-9.]+)".into(),
        lifetime: r"l=([0-9.]+)".into(),
        ..Default::default()
    };
    assert!(compile(Some(&good)).is_some());
    let bad = [
        NodeReadSpec {
            command: vec![],
            ..good.clone()
        },
        NodeReadSpec {
            node: r"id=\w+".into(),
            ..good.clone()
        },
        NodeReadSpec {
            balance: "(".into(),
            ..good.clone()
        },
        NodeReadSpec {
            lifetime: String::new(),
            ..good.clone()
        },
    ];
    for (i, spec) in bad.iter().enumerate() {
        assert!(compile(Some(spec)).is_none(), "case {i}");
    }
    assert!(compile(None).is_none());
    let half = NodeReadSpec {
        settled_net: r"n=(\d+)".into(),
        ..good
    };
    let got = compile(Some(&half))
        .unwrap()
        .extract("id=a b=1 l=2 n=5")
        .unwrap();
    assert_eq!(got.settled_net, None);
}

struct FakeRunner {
    outputs: Result<Vec<Output>, String>,
    got_cmd: Mutex<Vec<String>>,
}

impl ExecRunner for FakeRunner {
    fn exec_running<'a>(
        &'a self,
        _slug: &'a str,
        cmd: &'a [String],
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<Vec<Output>, String>> {
        *self.got_cmd.lock().unwrap() = cmd.to_vec();
        Box::pin(async move { self.outputs.clone() })
    }
}

#[tokio::test]
async fn read_all_gives_one_reading_per_container() {
    let r = compile(Some(&mysterium_spec())).unwrap();
    let run = FakeRunner {
        outputs: Ok(vec![
            Output {
                instance: 1,
                text: identity_and_history(),
                ..Default::default()
            },
            Output {
                instance: 2,
                text: "wget: can't connect".into(),
                exit_code: 1,
                err: None,
            },
            Output {
                instance: 3,
                err: Some("container is gone".into()),
                ..Default::default()
            },
            Output {
                instance: 4,
                text: "{}".into(),
                ..Default::default()
            },
        ]),
        got_cmd: Mutex::default(),
    };
    let got = read_all(&run, "mysterium", &r).await.unwrap();
    assert_eq!(run.got_cmd.lock().unwrap()[0], "sh");
    assert_eq!(got.len(), 4);
    assert!(got[0].ok() && got[0].instance == 1 && got[0].balance == 1.25);
    assert_eq!(got[1].error, "the read command exited with 1");
    assert_eq!(got[2].error, "read failed: container is gone");
    assert_eq!(got[3].error, "no figures in the node's answer");
    for reading in &got[1..] {
        assert!(!reading.ok());
        // Go JSON: an error reading keeps zero figures and no node.
        let v = serde_json::to_value(reading).unwrap();
        assert!(v.get("node").is_none() && v.get("settledNet").is_none());
    }
    let none = FakeRunner {
        outputs: Err("no docker".into()),
        got_cmd: Mutex::default(),
    };
    assert!(read_all(&none, "mysterium", &r).await.is_err());
}

/// TequilAPI's three answers, by URL. A missing URL is a refused connection.
struct FakeTequilApi(BTreeMap<String, (u16, Vec<u8>)>);

impl RateSource for FakeTequilApi {
    fn get(&self, url: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        let answer = self
            .0
            .get(&url)
            .cloned()
            .ok_or_else(|| "connection refused".to_owned());
        Box::pin(async move { answer })
    }
}

fn tequilapi(identities: u16, history: u16) -> FakeTequilApi {
    let base = "http://node";
    let mut m = BTreeMap::new();
    m.insert(
        format!("{base}/identities"),
        (
            identities,
            format!("{{\"identities\":[{{\"id\":\"{NODE_ID}\"}}]}}").into_bytes(),
        ),
    );
    m.insert(
        format!("{base}/identities/{NODE_ID}"),
        (
            200,
            format!(
                "{{\"id\":\"{NODE_ID}\",\"earnings_tokens\":{{\"wei\":\"1250000000000000000\",\"ether\":\"1.25\"}},\
\"earnings_total_tokens\":{{\"wei\":\"9500000000000000000\",\"ether\":\"9.5\"}}}}"
            )
            .into_bytes(),
        ),
    );
    m.insert(
        format!("{base}/transactor/settle/history?page_size=1000"),
        (
            history,
            br#"{"items":[{"amount":4000,"fees":1000},{"amount":2000,"fees":500}]}"#.to_vec(),
        ),
    );
    FakeTequilApi(m)
}

#[tokio::test]
async fn native_read_goes_through_the_catalogs_parser() {
    let r = compile(Some(&mysterium_spec())).unwrap();
    let got = read_native(&tequilapi(200, 200), "http://node", &r).await;
    assert_eq!(got.len(), 1);
    let g = &got[0];
    assert!(g.ok() && g.instance == 1 && g.node == NODE_ID);
    assert_eq!((g.balance, g.lifetime), (1.25, 9.5));
    assert_eq!(
        (g.settled_net, g.settled_fees),
        (Some(6000.0), Some(1500.0))
    );
}

#[tokio::test]
async fn native_read_without_history_keeps_the_figures() {
    let r = compile(Some(&mysterium_spec())).unwrap();
    let got = read_native(&tequilapi(200, 500), "http://node", &r).await;
    assert!(got[0].ok() && got[0].balance == 1.25 && got[0].settled_net.is_none());
}

#[tokio::test]
async fn native_read_that_fails_is_an_error_reading() {
    let r = compile(Some(&mysterium_spec())).unwrap();
    let got = read_native(&tequilapi(503, 200), "http://node", &r).await;
    assert!(got.len() == 1 && !got[0].ok() && !got[0].error.is_empty());
    let closed = FakeTequilApi(BTreeMap::new());
    assert!(!read_native(&closed, "http://node", &r).await[0].ok());
    assert!(tequilapi_output(&closed, "http://node").await.is_err());
}

/// Go `tequilapi.go:67-72`: the live client stops reading one byte past
/// `maxTequilAPIBody` and refuses the answer. The server sends 4 MiB and then holds
/// the body open, so a client that buffers the whole body before checking it waits
/// for the 5 s timeout instead of refusing the oversized answer.
#[tokio::test]
async fn live_tequilapi_refuses_an_oversized_answer_while_it_streams() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let Ok((mut conn, _)) = listener.accept() else {
            return;
        };
        // Read the whole request before answering (a GET has no body).
        let mut req = Vec::new();
        let mut buf = [0u8; 1024];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
            match conn.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => req.extend_from_slice(&buf[..n]),
            }
        }
        if conn
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
            .is_err()
        {
            return;
        }
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..64 {
            if conn
                .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                .is_err()
                || conn.write_all(&chunk).is_err()
                || conn.write_all(b"\r\n").is_err()
            {
                return;
            }
        }
        // Never finish the body; hold the connection until the client drops it.
        let _ = conn.read(&mut buf);
    });

    let err = tequilapi_output(&LocalHttp::default(), &base)
        .await
        .unwrap_err();
    assert_eq!(err, "TequilAPI answer over 1048576 bytes");
}

/// The figures are those of the node on this computer. A redirect is an answer without figures.
#[tokio::test]
async fn the_figures_come_from_the_node_on_this_computer() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let _ = conn.read(&mut [0; 1024]).unwrap();
        let to = format!("http://127.0.0.1:{port}/other");
        let head = "HTTP/1.1 302 Found\r\ncontent-length: 0\r\nlocation:";
        conn.write_all(format!("{head} {to}\r\n\r\n").as_bytes())
            .unwrap();
        listener.set_nonblocking(true).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        listener.accept().is_ok()
    });
    let base = format!("http://node.invalid:{port}");
    let got = LocalHttp::default().get(format!("{base}/identities")).await;
    assert_eq!(got.unwrap().0, 302);
    assert!(!asked.join().unwrap(), "it went on to the other address");
}
