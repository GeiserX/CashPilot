//! The viewer from end to end: a page on the real server, a paired worker on its real port, and
//! a Docker that hands over the relay's two-way stream.

use std::sync::Mutex;

use axum::routing::post;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    WebSocketStream, client_async,
    tungstenite::{Message, client::IntoClientRequest},
};

use super::*;

type Io = hyper_util::rt::TokioIo<hyper::upgrade::Upgraded>;
type Page = WebSocketStream<TcpStream>;

const KEY: [u8; 8] = [4, 1, 0, 0, 0, 0, 0, 0x61];

/// A Docker with one running browser. It keeps the container's end of every relay.
async fn docker_with_browser() -> (SocketAddr, Arc<Mutex<Vec<Io>>>) {
    let relays: Arc<Mutex<Vec<Io>>> = Arc::default();
    let keep = relays.clone();
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/containers/json", get(|| async { Json(json!([])) }))
        .route(
            "/info",
            get(|| async { Json(json!({"DefaultRuntime": "runc", "Runtimes": {"runc": {}}})) }),
        )
        .route(
            "/containers/cashpilot-browser-default/json",
            get(|| async {
                Json(json!({
                    "Id": "b1",
                    "Name": "/cashpilot-browser-default",
                    "State": {"Status": "running", "Running": true},
                    "Config": {
                        "User": "1000:1000",
                        "Labels": {
                            "cashpilot.browser": "default",
                            "cashpilot.deployed-by": "worker",
                        },
                    },
                }))
            }),
        )
        .route(
            "/containers/b1/exec",
            post(|Json(body): Json<Value>| async move {
                let viewer = json!(["/usr/local/bin/cashpilot-vnc-stdio"]);
                assert_eq!((&body["Cmd"], &body["Tty"]), (&viewer, &json!(false)));
                assert_eq!(body["User"], "1000:1000");
                (axum::http::StatusCode::CREATED, Json(json!({"Id": "x1"})))
            }),
        )
        .route(
            "/exec/x1/start",
            post(move |mut request: Request<Body>| async move {
                let upgrade = hyper::upgrade::on(&mut request);
                tokio::spawn(async move {
                    let io = hyper_util::rt::TokioIo::new(upgrade.await.unwrap());
                    keep.lock().unwrap().push(io);
                });
                axum::http::Response::builder()
                    .status(101)
                    .header("connection", "Upgrade")
                    .header("upgrade", "tcp")
                    .body(Body::empty())
                    .unwrap()
            }),
        );
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(tcp, app).await });
    (addr, relays)
}

/// What the worker saved when somebody made the browser on it.
fn with_a_browser() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let saved =
        json!({"default": {"name": "Browser", "running": true, "route": {"via": "fenced"}}});
    fs::write(dir.path().join("desktops.json"), saved.to_string()).unwrap();
    dir
}

/// The session cookie of a writer that exists in the database.
fn writer(server: &Server, person: i64) -> String {
    let name = format!("writer-{person}");
    server.store.with_connection(|db| {
        db.execute(
            "INSERT INTO users (id, username, password, role) VALUES (?1, ?2, 'x', 'writer')",
            rusqlite::params![person, name],
        )
        .unwrap();
    });
    let secret = Secret::new("fleet-link-session-secret-0123456789");
    let token = cashpilot_server_auth::SessionManager::new(&secret, 0.0, SecureCookiePolicy::Never)
        .create_token(person, &name, Role::Writer);
    format!("cashpilot_session={token}")
}

struct Viewer {
    page: Page,
    container: Io,
}

async fn open(server: &Server, relays: &Mutex<Vec<Io>>, cookie: &str) -> Result<Viewer, u16> {
    let id = server.worker().await["id"].as_i64().unwrap();
    let base = server.plain_url();
    let path = format!("/api/workers/{id}/desktops/default/stream");
    let answer = plain_client()
        .post(format!("{base}{path}-ticket"))
        .header("cookie", cookie)
        .header("origin", &base)
        .send()
        .await
        .unwrap();
    // The server may say no already here, or only when the picture is asked for.
    if answer.status() != 200 {
        return Err(answer.status().as_u16());
    }
    let ticket: Value = answer.json().await.unwrap();
    let ticket = ticket["ticket"].as_str().unwrap();

    let url = format!("ws://{}{path}?ticket={ticket}", server.plain);
    let mut request = url.into_client_request().unwrap();
    for (name, value) in [("cookie", cookie), ("origin", &base)] {
        request.headers_mut().insert(name, value.parse().unwrap());
    }
    let tcp = TcpStream::connect(server.plain).await.unwrap();
    let page = match client_async(request, tcp).await {
        Ok((page, _)) => page,
        Err(tokio_tungstenite::tungstenite::Error::Http(answer)) => {
            return Err(answer.status().as_u16());
        }
        Err(err) => panic!("{err}"),
    };
    let container = tokio::time::timeout(SOON, async {
        loop {
            if let Some(io) = relays.lock().unwrap().pop() {
                return io;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let mut viewer = Viewer { page, container };
    viewer.works().await;
    Ok(viewer)
}

impl Viewer {
    /// A picture reaches the page, and a key the container.
    async fn works(&mut self) {
        // Docker puts a header in front: stdout, and the length.
        self.container
            .write_all(b"\x01\0\0\0\0\0\0\x07picture")
            .await
            .unwrap();
        let picture = tokio::time::timeout(SOON, async {
            loop {
                if let Message::Binary(bytes) = self.page.next().await.unwrap().unwrap() {
                    return bytes;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(picture.as_ref(), b"picture");

        self.page
            .send(Message::Binary(KEY.to_vec().into()))
            .await
            .unwrap();
        let mut got = Vec::new();
        tokio::time::timeout(SOON, async {
            while !got.ends_with(&KEY) {
                got.push(self.container.read_u8().await.unwrap());
            }
        })
        .await
        .unwrap();
    }

    /// The page is closed within `limit`, and the relay in the container ends too.
    async fn closes_within(mut self, limit: Duration, why: &str) {
        tokio::time::timeout(limit, async {
            while let Some(Ok(message)) = self.page.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("still open after {why}"));
        let mut rest = Vec::new();
        tokio::time::timeout(SOON, self.container.read_to_end(&mut rest))
            .await
            .unwrap_or_else(|_| panic!("the relay still runs after {why}"))
            .ok();
    }
}

/// Sooner than the next look at the login, which comes after five seconds.
const AT_ONCE: Duration = Duration::from_secs(1);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_over_the_pinned_link_ends_with_the_login_the_account_and_the_worker() {
    let server = Server::new().await;
    let (docker, relays) = docker_with_browser().await;
    let dir = with_a_browser();
    let _worker = paired(&server, dir.path(), docker).await;
    server.store.with_connection(|db| {
        db.execute(
            "INSERT INTO users (id, username, password, role) VALUES (1, 'alice', 'x', 'owner')",
            [],
        )
        .unwrap();
    });
    let other = writer(&server, 9);
    let mut other = open(&server, &relays, &other).await.unwrap();

    let cookie = writer(&server, 2);
    let viewer = open(&server, &relays, &cookie).await.unwrap();
    let base = server.plain_url();
    let logout = plain_client()
        .post(format!("{base}/logout"))
        .header("cookie", &cookie)
        .header("origin", &base)
        .send()
        .await
        .unwrap();
    assert!(logout.status().as_u16() < 400, "{}", logout.status());
    viewer.closes_within(AT_ONCE, "the logout").await;

    for (person, method, path, body) in [
        (3, Method::PATCH, "/api/users/3", json!({"role": "viewer"})),
        (4, Method::DELETE, "/api/users/4", Value::Null),
        (
            5,
            Method::POST,
            "/api/users/5/password",
            json!({"new_password": "another long password"}),
        ),
    ] {
        let cookie = writer(&server, person);
        let viewer = open(&server, &relays, &cookie).await.unwrap();
        let (status, reply) = server.owner(method, path, body).await;
        assert_eq!(status, 200, "{path} {reply}");
        viewer.closes_within(AT_ONCE, path).await;
    }

    // Changed from outside this process, as `cashpilot users` does it.
    let cookie = writer(&server, 6);
    let viewer = open(&server, &relays, &cookie).await.unwrap();
    server.store.with_connection(|db| {
        db.execute("UPDATE users SET role = 'viewer' WHERE id = 6", [])
            .unwrap();
    });
    viewer
        .closes_within(Duration::from_secs(8), "a change in the database")
        .await;

    // All that time nobody touched this one.
    other.works().await;
    let id = server.worker().await["id"].as_i64().unwrap();
    let path = format!("/api/workers/{id}");
    let (status, reply) = server.owner(Method::DELETE, &path, Value::Null).await;
    assert_eq!(status, 200, "{reply}");
    other.closes_within(AT_ONCE, "the worker was removed").await;
}

/// The worker is on another address than a container beside the server, so the picture waits for
/// the pairing, and the relay is never started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unpaired_worker_on_plain_http_shows_no_picture() {
    let server = Server::new().await;
    let (docker, relays) = docker_with_browser().await;
    let dir = with_a_browser();
    joined(&server, dir.path(), docker).await;
    let plain_url = server.plain_url();
    let links = Links {
        key: None,
        fleet_url: None,
        plain_url: &plain_url,
    };
    let worker = Worker::start(dir.path(), docker, links).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    let cookie = writer(&server, 2);
    assert_eq!(open(&server, &relays, &cookie).await.err(), Some(502));

    // The worker refuses by itself too, also with its own valid key.
    let path = "/api/desktops/default/stream";
    assert_eq!(worker.ask(&plain_client(), "http", path).await, Some(403));
    assert!(relays.lock().unwrap().is_empty());
}

/// Why the viewer does not open, as the page gets it: with the ticket, or after it.
async fn refused(server: &Server, cookie: &str, id: i64, language: &str) -> String {
    let base = server.plain_url();
    let path = format!("{base}/api/workers/{id}/desktops/default/stream");
    let client = plain_client();
    let ask = |request: reqwest::RequestBuilder| {
        request
            .header("cookie", cookie)
            .header("origin", &base)
            .header("accept-language", language)
            .send()
    };
    let answer = ask(client.post(format!("{path}-ticket"))).await.unwrap();
    let first = answer.status();
    let body: Value = answer.json().await.unwrap();
    if first != 200 {
        return body["detail"].as_str().unwrap().to_owned();
    }
    let ticket = body["ticket"].as_str().unwrap();
    let upgrade = client
        .get(format!("{path}?ticket={ticket}"))
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "AAAAAAAAAAAAAAAAAAAAAA==");
    let answer = ask(upgrade).await.unwrap();
    assert!(answer.status().as_u16() >= 400, "{}", answer.status());
    let body: Value = answer.json().await.unwrap();
    body["detail"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_is_refused_in_the_language_of_the_page() {
    let server = Server::new().await;
    let (docker, relays) = docker_with_browser().await;
    let dir = with_a_browser();
    let worker = paired(&server, dir.path(), docker).await;
    let id = server.worker().await["id"].as_i64().unwrap();
    let visitor = writer(&server, 2);
    worker.stop().await;

    let texts = |language: &str| -> Value {
        let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../app/i18n");
        let file = fs::read(app.join(format!("{language}.json"))).unwrap();
        serde_json::from_slice(&file).unwrap()
    };
    let (english, german) = (texts("en"), texts("de"));
    let in_english = refused(&server, &visitor, id, "en").await;
    let in_german = refused(&server, &visitor, id, "de").await;
    let (key, _) = english
        .as_object()
        .unwrap()
        .iter()
        .find(|(key, text)| key.starts_with("api.") && **text == in_english)
        .unwrap_or_else(|| panic!("not one of our texts: {in_english}"));
    assert_eq!(german[key]["text"], in_german.as_str(), "{key}");
    assert_ne!(in_english, in_german);
    assert!(relays.lock().unwrap().is_empty());
}
