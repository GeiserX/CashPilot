//! The balance of Mysterium comes from the nodes on this computer, through the app as it is put
//! together for the window and for the helper.

mod support;

use cashpilot_desktop_services::DesktopCatalogProvider;
use cashpilot_desktop_services::catalog_view::shipped;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use support::docker::{FakeDocker, framed};
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::runtime::Handle;

const SLUG: &str = "mysterium";
const FIRST: &str = "cashpilot-mysterium";
const SECOND: &str = "cashpilot-mysterium-2";

/// The answers of a web server by path, and what it was asked. One that is not there is a 404.
#[derive(Clone, Default)]
struct Web(Arc<Mutex<Said>>);
type Said = (BTreeMap<String, String>, Vec<String>);

impl Web {
    fn says(&self, path: &str, body: String) {
        self.0.lock().unwrap().0.insert(path.to_owned(), body);
    }

    fn asked(&self) -> Vec<String> {
        self.0.lock().unwrap().1.clone()
    }

    async fn open(&self) -> String {
        let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", port.local_addr().unwrap());
        let all = Arc::clone(&self.0);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = port.accept().await {
                let all = Arc::clone(&all);
                tokio::spawn(async move {
                    let (mut request, mut part) = (Vec::new(), [0; 1024]);
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut part).await {
                            Ok(n) if n > 0 => request.extend_from_slice(&part[..n]),
                            _ => return,
                        }
                    }
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let path = text.split(' ').nth(1).unwrap().to_owned();
                    let said = {
                        let mut all = all.lock().unwrap();
                        all.1.push(path.clone());
                        all.0.get(&path).cloned()
                    };
                    let status = if said.is_some() {
                        "200 OK"
                    } else {
                        "404 Not Found"
                    };
                    let body = said.unwrap_or_default();
                    let head = format!("HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length:");
                    let answer = format!("{head} {}\r\n\r\n{body}", body.len());
                    let _ = stream.write_all(answer.as_bytes()).await;
                });
            }
        });
        base
    }
}

fn node(n: u8) -> String {
    format!("0x{}", format!("{n:02x}").repeat(20))
}

/// What a node says about itself.
fn figures(n: u8, balance: f64, lifetime: f64) -> String {
    let amount = |v: f64| json!({"wei": "1", "ether": v.to_string()});
    let of = json!({
        "id": node(n), "earnings_tokens": amount(balance), "earnings_total_tokens": amount(lifetime),
    });
    of.to_string()
}

/// The account, whose sum of 30 days is no balance.
async fn account() -> (Web, String) {
    let web = Web::default();
    web.says(
        "/api/v2/auth/login",
        json!({"accessToken": "t"}).to_string(),
    );
    web.says(
        "/api/v2/node/total-earnings",
        json!({"earningsTotal": 40}).to_string(),
    );
    let one = json!({"identity": node(1), "name": "home", "earnings": [{"etherAmount": 40}]});
    let list = json!({"nodes": [one]}).to_string();
    web.says("/api/v2/node?page=1&itemsPerPage=100", list);
    let base = web.open().await;
    (web, base)
}

/// The app with the command of the shipped catalog. A login is saved and nothing is read yet:
/// the first round is over, and the next one is far away.
async fn open(docker: &FakeDocker, dir: &Path, account: &str, node: &str) -> Started {
    let all = shipped().catalog();
    let read = &all.get(SLUG).unwrap().data()["collector"]["node_read"];
    assert!(read["command"].is_array());
    let one = json!({
        "name": "MystNodes", "slug": SLUG, "category": "bandwidth", "status": "active",
        "description": "Shares bandwidth", "short_description": "Shares bandwidth",
        "docker": {"image": "example/myst:1"}, "collector": {"type": "api", "node_read": read},
    });
    let (file, text) = (PathBuf::from("mysterium.yml"), one.to_string());
    let catalog = cashpilot_catalog::Catalog::load_entries([(file, text.as_bytes())], None);
    let catalog = catalog.unwrap();
    assert!(
        catalog.diagnostics().is_empty(),
        "{:?}",
        catalog.diagnostics()
    );

    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.catalog = Arc::new(DesktopCatalogProvider::new(Arc::new(catalog)));
    parts.providers = asked_at(account);
    parts.providers.node = node.to_owned();
    let app = with_parts(parts);
    let opts = options(dir, false);
    let started = app.desktop.start(opts, &Handle::current(), &a_turn());
    started.unwrap();
    app.in_order().await;
    let login = [
        ("MYSTNODES_EMAIL", "a@example.com"),
        ("MYSTNODES_PASSWORD", "x"),
    ];
    let login = login.map(|(k, v)| (k.to_owned(), v.to_owned()));
    app.save_credentials(SLUG, &login.into()).unwrap();
    let prices = [("MYST".to_owned(), 1.0)].into();
    let now = chrono::Utc::now().timestamp();
    (app.desktop.earnings.exchange()).set_rates(BTreeMap::new(), prices, Some(now));
    app
}

/// The service runs here as a program, without Docker.
fn as_a_program(dir: &Path) {
    let row = "INSERT INTO deployments
        (slug, container_id, name, image, status, runtime, created_at, updated_at)
        VALUES ('mysterium', 'c', 'cashpilot-mysterium', 'i', 'running', 'native', '', '')";
    db(dir).execute(row, []).unwrap();
}

/// The nodes in the window: which one, and what it earned until now, if that is known.
fn shown(dir: &Path) -> Vec<(String, Option<f64>)> {
    let row = "SELECT detail FROM service_details WHERE slug = 'mysterium'";
    let detail: String = db(dir).query_row(row, [], |r| r.get(0)).unwrap();
    let all: Vec<Value> = serde_json::from_str(&detail).unwrap();
    let one = |n: &Value| {
        (
            n["identity"].as_str().unwrap().to_owned(),
            n["lifetimeMyst"].as_f64(),
        )
    };
    all.iter().map(one).collect()
}

#[tokio::test]
async fn with_docker_each_copy_is_asked_in_its_container() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let labels = |more: Value| json!({ "Labels": more });
    docker.add(FIRST, SLUG, "running", json!({}));
    docker.add(
        SECOND,
        SLUG,
        "running",
        labels(json!({"cashpilot.instance": "2"})),
    );
    // None of these is a copy that runs here for the user.
    let third = labels(json!({"cashpilot.instance": "3"}));
    docker.add("cashpilot-mysterium-3", SLUG, "exited", third);
    docker.add("cashpilot-other", "other", "running", json!({}));
    docker.add(
        "cashpilot-mysterium-p",
        SLUG,
        "running",
        labels(json!({"cashpilot.proxy": "p"})),
    );
    let worker = labels(json!({"cashpilot.runtime": "worker"}));
    docker.add("worker-mysterium", SLUG, "running", worker);
    docker.answers_in(FIRST, &figures(1, 1.0, 9.5), 0);
    docker.answers_in(SECOND, &figures(2, 2.0, 3.0), 0);

    let (web, account) = account().await;
    let app = open(&docker, dir.path(), &account, "http://127.0.0.1:9").await;
    let earnings = &app.desktop.earnings;
    let read = earnings.collect_service(SLUG).await.unwrap();
    assert_eq!(
        (read.balance, read.currency.as_str()),
        (3.0, "MYST"),
        "{read:?}"
    );
    assert_eq!(read.error, "");
    assert_eq!(
        shown(dir.path()),
        [(node(1), Some(9.5)), (node(2), Some(3.0))]
    );
    let all = shipped().catalog();
    let command = &all.get(SLUG).unwrap().data()["collector"]["node_read"];
    let made = json!({"AttachStdout": true, "AttachStderr": true, "Cmd": command["command"]});
    let started = json!({"Detach": false, "Tty": false});
    let of = |name: &str| {
        let make = (format!("containers/id-{name}/exec"), made.clone());
        [make, (format!("exec/exec-{name}/start"), started.clone())]
    };
    assert_eq!(docker.asked_execs(), [of(FIRST), of(SECOND)].concat());
    assert!(!web.asked().iter().any(|p| p.contains("total-earnings")));

    // The next day the nodes have earned a little, and only that counts.
    let sql = "UPDATE earnings SET created_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-1 day')";
    db(dir.path()).execute(sql, []).unwrap();
    docker.answers_in(FIRST, &figures(1, 1.25, 9.75), 0);
    earnings.collect_service(SLUG).await.unwrap();
    let now = earnings.get_earnings_summary().unwrap();
    assert_eq!((now.total, now.today), (3.25, 0.25));

    // One that cannot be read is no 0, and says nothing about the other.
    docker.answers_in(SECOND, "wget: can't connect", 1);
    let read = earnings.collect_service(SLUG).await.unwrap();
    assert_eq!((read.balance, read.error.as_str()), (1.25, ""));
    // With none, the last balance stays, and the user reads why.
    docker.answers_in(FIRST, "{}", 0);
    let read = earnings.collect_service(SLUG).await.unwrap();
    assert!(read.error.contains("no figures"), "{read:?}");
    assert_eq!(read.error_kind, "unread");
    assert_eq!(earnings.get_earnings_summary().unwrap().total, 1.25);
    assert_eq!(shown(dir.path())[0], (node(1), Some(9.75)));
    // An answer that breaks off is none, though a figure is in it and the command ended well.
    let mut part = framed(&format!("{:160}", figures(1, 9.0, 9.0)));
    part.truncate(part.len() - 16);
    docker.sends_in(FIRST, part, 0);
    let read = earnings.collect_service(SLUG).await.unwrap();
    assert_eq!(read.error_kind, "unread", "{read:?}");
    assert_eq!(earnings.get_earnings_summary().unwrap().total, 1.25);
    app.close().await;
}

#[tokio::test]
async fn without_docker_the_program_is_asked_at_its_own_address() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let program = Web::default();
    let of = format!("/identities/{}", node(2));
    program.says(
        "/identities",
        json!({"identities": [{"id": node(2)}]}).to_string(),
    );
    program.says(&of, figures(2, 1.5, 4.0));
    let (web, account) = account().await;
    let app = open(&docker, dir.path(), &account, &program.open().await).await;
    as_a_program(dir.path());
    let earnings = &app.desktop.earnings;
    let read = earnings.collect_service(SLUG).await.unwrap();
    assert_eq!((read.balance, read.error.as_str()), (1.5, ""));
    // The account names the first node without a lifetime, which is no 0.
    assert_eq!(shown(dir.path()), [(node(1), None), (node(2), Some(4.0))]);

    program.says(&of, "{}".to_owned());
    let read = earnings.collect_service(SLUG).await.unwrap();
    assert_eq!(read.error_kind, "unread");
    assert_eq!(earnings.get_earnings_summary().unwrap().total, 1.5);
    assert!(!docker.asked("/exec"));
    assert!(!web.asked().iter().any(|p| p.contains("total-earnings")));
    app.close().await;
}

#[tokio::test]
async fn a_node_that_does_not_answer_does_not_hold_the_end_of_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    docker.add(FIRST, SLUG, "running", json!({}));
    let (_, account) = account().await;
    let app = open(&docker, dir.path(), &account, "http://127.0.0.1:9").await;
    docker.hold("/exec/");
    let earnings = Arc::clone(&app.desktop.earnings);
    let read = tokio::spawn(async move { earnings.collect_service(SLUG).await });
    docker.arrived("/exec/").await;
    let began = Instant::now();
    app.close().await;
    assert!(read.await.unwrap().is_err());
    // Less than the 10 seconds that a node has for its answer.
    let took = began.elapsed();
    assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    let rows = "SELECT COUNT(*) FROM earnings";
    let rows: i64 = db(dir.path()).query_row(rows, [], |r| r.get(0)).unwrap();
    assert_eq!(rows, 0);
}
