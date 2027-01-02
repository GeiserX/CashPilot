//! docs/fleet-transport.md sections 7.3, 8 and 12: what the server does with a worker's key,
//! its key pair and the port it used. Every request goes through the real 8080 and 8443
//! listeners.
#![cfg(unix)]

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{Router, body::Body, extract::Path, http::Request, routing::get};
use cashpilot_config::secrets::Secret;
use cashpilot_fleet_tls::{
    identity::{Identity, load_identity},
    listener::FleetListener,
    parse_endpoint_id,
    pinned::{Clients, client_config, server_config},
};
use cashpilot_server::{
    router::{ServerRouterConfig, build_routers},
    worker_proxy::{open_worker_stream, proxy_to_worker},
};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use reqwest::Method;
use rusqlite::params;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SHARED: &str = "shared-enrolment-key-0123456789";
const SOON: Duration = Duration::from_secs(10);

struct Server {
    dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    plain: SocketAddr,
    fleet: SocketAddr,
    listener: FleetListener,
    pin: [u8; 32],
    session: String,
    ui: tokio::task::AbortHandle,
}

/// A worker as the server sees it: a key pair, a `client_id`, and the process it runs in.
struct Worker {
    _dir: tempfile::TempDir,
    id: Identity,
    cid: String,
    key: Option<String>,
    run: String,
    url: String,
}

#[derive(Clone, Copy)]
enum Port<'a> {
    Plain,
    /// The fleet port, with this key pair or without a certificate.
    Fleet(Option<&'a Identity>),
}

/// What an answer holds, for a message: it can hold a key, so only the names of its fields.
fn names(reply: &Value) -> String {
    let fields = reply.as_object().into_iter().flat_map(|all| all.keys());
    format!("fields: {:?}", fields.collect::<Vec<_>>())
}

impl Server {
    async fn new() -> Self {
        Self::on(tempfile::tempdir().unwrap()).await
    }

    /// A server on this data folder, as after a restart.
    async fn on(dir: tempfile::TempDir) -> Self {
        Self::with_shared_key(dir, Some(SHARED)).await
    }

    async fn with_shared_key(dir: tempfile::TempDir, shared: Option<&str>) -> Self {
        // After a restart, the last connections of the old server hold the folder a moment longer.
        let started = std::time::Instant::now();
        let store = loop {
            match ServerStore::open(dir.path(), OpenOptions::default()) {
                Ok((store, _)) => break Arc::new(store),
                Err(err) => assert!(started.elapsed() < SOON, "{err}"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let routers = build_routers(ServerRouterConfig {
            store: store.clone(),
            secret_key: Secret::new("fleet-pins-session-secret-0123456789"),
            bearer: BearerKeys {
                readonly: None,
                admin: Some(Secret::new("fleet-pins-admin-key-0123456789")),
                fleet: shared.map(Secret::new),
                metrics: None,
            },
            session_epoch: 0.0,
            secure_cookie: SecureCookiePolicy::Never,
            base_path_proxies: Vec::new(),
            metrics_enabled: false,
            fleet_tls_enabled: true,
            collect_interval_minutes: 60,
            trusted_proxy: false,
            scheduler: None,
            rates: None,
            fixed_now: None,
        })
        .unwrap();
        let session = routers.auth.sessions.create_token(1, "alice", Role::Owner);
        let localhost = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let listener =
            FleetListener::start(dir.path(), localhost, Some(0), Some(8080), routers.fleet).await;
        let tcp = tokio::net::TcpListener::bind((localhost, 0)).await.unwrap();
        let plain = tcp.local_addr().unwrap();
        let ui = routers.ui;
        let ui = tokio::spawn(async move { axum::serve(tcp, ui).await }).abort_handle();
        Self {
            ui,
            dir,
            store,
            plain,
            fleet: listener.bound_addr().unwrap(),
            pin: parse_endpoint_id(&listener.status().endpoint_id.unwrap()).unwrap(),
            listener,
            session,
        }
    }

    fn client(&self, port: Port<'_>) -> (reqwest::Client, String) {
        let builder = reqwest::Client::builder().no_proxy().timeout(SOON);
        let (builder, base) = match port {
            Port::Plain => (
                builder.tls_backend_preconfigured(no_certificate()),
                format!("http://{}", self.plain),
            ),
            Port::Fleet(id) => {
                let tls = id.map_or_else(no_certificate, |id| client_config(id, self.pin).unwrap());
                (
                    builder.tls_backend_preconfigured(tls),
                    format!("https://{}", self.fleet),
                )
            }
        };
        (builder.build().unwrap(), base)
    }

    async fn post(&self, port: Port<'_>, path: &str, key: &str, body: &Value) -> (u16, Value) {
        let (client, base) = self.client(port);
        let answer = client
            .post(format!("{base}{path}"))
            .bearer_auth(key)
            .json(body)
            .send()
            .await
            .unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or(Value::Null))
    }

    async fn beat(&self, port: Port<'_>, key: &str, worker: &Worker) -> (u16, Value) {
        self.post(port, "/api/workers/heartbeat", key, &worker.payload())
            .await
    }

    /// A 4.0 worker that finished its enrolment over plain HTTP.
    async fn legacy(&self, name: &str) -> (Worker, i64) {
        let mut worker = Worker::new(name);
        let (status, reply) = self.beat(Port::Plain, SHARED, &worker).await;
        assert_eq!(status, 200, "{}", names(&reply));
        worker.key = Some(reply["worker_key"].as_str().unwrap().to_owned());
        let (status, reply) = self.beat(Port::Plain, worker.key(), &worker).await;
        assert_eq!(status, 200, "{}", names(&reply));
        assert!(
            reply.get("fleet_link").is_none(),
            "{status} {}",
            names(&reply)
        );
        (worker, reply["worker_id"].as_i64().unwrap())
    }

    async fn pinned(&self, name: &str) -> (Worker, i64) {
        let (worker, id) = self.legacy(name).await;
        assert_eq!(self.pair(id, &worker.id.endpoint_id()).await.0, 200);
        self.expect(&worker, "pinned").await;
        assert_eq!(self.state(id).await, "pinned");
        (worker, id)
    }

    /// A heartbeat with everything right gets this `fleet_link` word.
    async fn expect(&self, worker: &Worker, word: &str) {
        let (status, reply) = self
            .beat(Port::Fleet(Some(&worker.id)), worker.key(), worker)
            .await;
        assert_eq!(
            (status, &reply["fleet_link"]),
            (200, &json!(word)),
            "{}",
            names(&reply)
        );
    }

    async fn refused(&self, port: Port<'_>, key: &str, worker: &Worker, status: u16, word: &str) {
        let (got, reply) = self.beat(port, key, worker).await;
        assert_eq!(
            (got, &reply["fleet_link"]),
            (status, &json!(word)),
            "{}",
            names(&reply)
        );
        assert!(
            reply.get("worker_key").is_none(),
            "{status} {}",
            names(&reply)
        );
    }

    async fn owner(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let (client, base) = self.client(Port::Plain);
        let answer = client
            .request(method, format!("{base}{path}"))
            .header("cookie", format!("cashpilot_session={}", self.session))
            .header("origin", &base)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or(Value::Null))
    }

    async fn pair(&self, worker: i64, id: &str) -> (u16, Value) {
        let path = format!("/api/workers/{worker}/pair");
        self.owner(Method::POST, &path, json!({"endpoint_id": id}))
            .await
    }

    async fn link(&self, worker: i64) -> Value {
        let (status, reply) = self
            .owner(Method::GET, &format!("/api/workers/{worker}"), Value::Null)
            .await;
        assert_eq!(status, 200);
        let (_, all) = self.owner(Method::GET, "/api/workers", Value::Null).await;
        let row = all.as_array().unwrap().iter().find(|w| w["id"] == worker);
        assert_eq!(row.unwrap()["link"], reply["link"]);
        reply["link"].clone()
    }

    async fn state(&self, worker: i64) -> String {
        self.link(worker).await["state"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn sql(&self, sql: &str, params: impl rusqlite::Params) {
        self.store
            .with_connection(|conn| conn.execute(sql, params))
            .unwrap();
    }

    fn column(&self, worker: i64, column: &str) -> Option<String> {
        self.store
            .with_connection(|conn| {
                conn.query_row(
                    &format!("SELECT {column} FROM worker_identities WHERE worker_id = ?1"),
                    [worker],
                    |r| r.get(0),
                )
            })
            .unwrap()
    }
}

impl Worker {
    fn new(name: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let id = load_identity(dir.path()).unwrap();
        Self {
            _dir: dir,
            id,
            cid: name.repeat(32)[..32].to_owned(),
            key: None,
            run: "1".repeat(32),
            url: "http://192.168.1.20:8081".to_owned(),
        }
    }

    fn key(&self) -> &str {
        self.key.as_deref().unwrap()
    }

    fn payload(&self) -> Value {
        json!({
            "name": self.cid[..1],
            "client_id": self.cid,
            "url": self.url,
            "containers": [],
            "run_id": self.run,
            "system_info": {"os": "Linux", "docker_available": true},
        })
    }
}

#[derive(Debug)]
struct AnyServer;

impl rustls::client::danger::ServerCertVerifier for AnyServer {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![rustls::SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

#[allow(deprecated)]
fn no_certificate() -> rustls::ClientConfig {
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyServer))
        .with_no_client_auth()
}

#[tokio::test]
async fn a_pinned_worker_s_key_opens_nothing_without_its_key_pair() {
    let server = Server::new().await;
    let (worker, id) = server.pinned("a").await;
    let (other, _) = server.legacy("b").await;
    let fleet = |id| Port::Fleet(Some(id));

    server
        .refused(Port::Plain, worker.key(), &worker, 426, "pinned_only")
        .await;
    assert_eq!(server.state(id).await, "plain_again");
    server
        .refused(Port::Fleet(None), worker.key(), &worker, 426, "pinned_only")
        .await;
    // Box A's key on box B's certificate.
    server
        .refused(fleet(&other.id), worker.key(), &worker, 409, "unapproved")
        .await;
    // Box A's certificate with box B's key: B is a Legacy box and stays one, and nobody can
    // approve A's key pair for it.
    let (status, reply) = server.beat(fleet(&worker.id), other.key(), &other).await;
    assert_eq!((status, &reply["fleet_link"]), (200, &json!("waiting")));

    // The shared key opens nothing either, and never answers with the worker's key.
    let (status, reply) = server.beat(Port::Plain, SHARED, &worker).await;
    assert_eq!(
        (status, reply.get("worker_key").is_some()),
        (426, false),
        "{}",
        names(&reply)
    );
    let (status, _) = server.beat(Port::Fleet(None), SHARED, &worker).await;
    assert_eq!(status, 426);
    server
        .refused(fleet(&worker.id), SHARED, &worker, 409, "unapproved")
        .await;

    // The other two box routes.
    let import = json!({"client_id": worker.cid, "readings": []});
    for path in ["/api/workers/earnings-import", "/api/workers/retire"] {
        for (port, want) in [
            (Port::Plain, 426),
            (Port::Fleet(None), 426),
            (fleet(&other.id), 409),
        ] {
            let (status, reply) = server.post(port, path, worker.key(), &import).await;
            assert_eq!(status, want, "{path}: {}", names(&reply));
        }
    }
    let path = "/api/workers/earnings-import";
    let (status, reply) = server
        .post(fleet(&worker.id), path, worker.key(), &import)
        .await;
    assert_eq!(status, 200, "{}", names(&reply));

    // It still works for the worker itself, and the page forgets the tries.
    server.expect(&worker, "pinned").await;
    assert_ne!(server.state(id).await, "plain_again");
}

#[tokio::test]
async fn an_existing_worker_waits_as_legacy_and_only_the_approved_id_gets_the_pin() {
    let server = Server::new().await;
    let (worker, id) = server.legacy("a").await;
    assert_eq!(server.state(id).await, "legacy");
    let (thief, stranger) = (Worker::new("t"), Worker::new("s"));

    // A phone and a step 2a client send no certificate.
    let (status, reply) = server.beat(Port::Fleet(None), worker.key(), &worker).await;
    assert_eq!((status, reply.get("fleet_link")), (200, None));

    // Nothing is trusted because it came first.
    for _ in 0..3 {
        server.expect(&worker, "waiting").await;
    }
    let link = server.link(id).await;
    assert_eq!(link["state"], "waiting");
    assert_eq!(link["presented_id"], worker.id.endpoint_id());
    assert_eq!(server.column(id, "endpoint_id"), None);

    // A stranger without the key cannot put an id on the page.
    let port = Port::Fleet(Some(&stranger.id));
    assert_eq!(server.beat(port, "no-such-key", &worker).await.0, 401);
    assert_eq!(
        server.link(id).await["presented_id"],
        worker.id.endpoint_id()
    );

    // Somebody who read the key on the LAN shows an id of their own just before the owner
    // presses the button. The button names the id the owner compared, not the last one.
    let (status, _) = server
        .beat(Port::Fleet(Some(&thief.id)), worker.key(), &worker)
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        server.link(id).await["presented_id"],
        thief.id.endpoint_id()
    );
    assert_eq!(server.pair(id, &worker.id.endpoint_id()).await.0, 200);
    let (_, reply) = server
        .beat(Port::Fleet(Some(&thief.id)), worker.key(), &worker)
        .await;
    assert_eq!(
        reply["fleet_link"], "waiting",
        "only the approved id is admitted"
    );
    assert_eq!(server.column(id, "endpoint_id"), None);

    server.expect(&worker, "pinned").await;
    assert_eq!(
        server.column(id, "endpoint_id"),
        Some(worker.id.endpoint_id())
    );
    // The window closed with the pin: the approval cannot be used again.
    assert_eq!(server.column(id, "approved_id"), None);
    server
        .refused(
            Port::Fleet(Some(&thief.id)),
            worker.key(),
            &worker,
            409,
            "unapproved",
        )
        .await;
}

#[tokio::test]
async fn an_approval_counts_only_while_its_window_is_open_when_the_pin_is_confirmed() {
    let server = Server::new().await;
    let (worker, id) = server.legacy("a").await;
    server.expect(&worker, "waiting").await;
    assert_eq!(server.pair(id, &worker.id.endpoint_id()).await.0, 200);
    let until = server.column(id, "approved_until").unwrap();
    server.sql(
        "UPDATE worker_identities SET approved_until = datetime('now', '-1 seconds') \
         WHERE worker_id = ?1",
        [id],
    );
    server.expect(&worker, "waiting").await;
    assert_eq!(server.column(id, "endpoint_id"), None);
    // The same approval, still open, does count.
    server.sql(
        "UPDATE worker_identities SET approved_until = ?2 WHERE worker_id = ?1",
        params![id, until],
    );
    server.expect(&worker, "pinned").await;
}

#[tokio::test]
async fn a_new_worker_enrols_and_pairs_with_one_key_pair_only() {
    let server = Server::new().await;
    let mut worker = Worker::new("n");
    let other = Worker::new("o");
    let port = Port::Fleet(Some(&worker.id));
    let (status, reply) = server.beat(port, SHARED, &worker).await;
    assert_eq!(status, 200, "{}", names(&reply));
    let key = reply["worker_key"].as_str().unwrap().to_owned();
    let id = reply["worker_id"].as_i64().unwrap();

    // Its enrolment is not finished. Whoever else holds the shared key cannot finish it.
    server
        .refused(Port::Plain, SHARED, &worker, 426, "pinned_only")
        .await;
    server
        .refused(Port::Fleet(None), SHARED, &worker, 426, "pinned_only")
        .await;
    server
        .refused(
            Port::Fleet(Some(&other.id)),
            SHARED,
            &worker,
            409,
            "unapproved",
        )
        .await;
    server
        .refused(Port::Plain, &key, &worker, 426, "pinned_only")
        .await;
    server
        .refused(
            Port::Fleet(Some(&other.id)),
            &key,
            &worker,
            409,
            "unapproved",
        )
        .await;

    // The answer that carried the key was lost: it gets the same key again.
    let (status, reply) = server.beat(port, SHARED, &worker).await;
    assert_eq!(
        (status, reply["worker_key"] == key),
        (200, true),
        "{}",
        names(&reply)
    );
    worker.key = Some(key);
    server.expect(&worker, "pinned").await;
    // So was the answer that confirmed the pin.
    server.expect(&worker, "pinned").await;
    assert_eq!(server.state(id).await, "pinned");
}

/// The approval of this worker ran out a second ago.
fn approval_ran_out(server: &Server, id: i64) {
    server.sql(
        "UPDATE worker_identities SET approved_until = datetime('now', '-1 seconds') \
         WHERE worker_id = ?1",
        [id],
    );
}

/// The enrolment of this worker is older than the 24 hours it may take.
fn enrolment_ran_out(server: &Server, id: i64) {
    approval_ran_out(server, id);
    server.sql(
        "UPDATE workers SET key_issued_at = datetime('now', '-25 hours') WHERE id = ?1",
        [id],
    );
}

/// An enrolment over the fleet port whose answer was lost. After that, the owner approved
/// another key pair, and that approval ran out unused.
async fn stuck_enrolment(server: &Server, worker: &Worker, bearer: &str) -> (Value, i64) {
    let port = Port::Fleet(Some(&worker.id));
    let (status, reply) = server.beat(port, bearer, worker).await;
    assert_eq!(status, 200, "{}", names(&reply));
    let id = reply["worker_id"].as_i64().unwrap();
    let wrong = Worker::new("w");
    assert_eq!(server.pair(id, &wrong.id.endpoint_id()).await.0, 200);
    approval_ran_out(server, id);
    server
        .refused(
            Port::Fleet(Some(&wrong.id)),
            bearer,
            worker,
            409,
            "unapproved",
        )
        .await;
    (reply["worker_key"].clone(), id)
}

#[tokio::test]
async fn an_unfinished_enrolment_stays_bound_after_its_approval_ran_out() {
    let server = Server::new().await;
    let mut worker = Worker::new("n");
    let (key, id) = stuck_enrolment(&server, &worker, SHARED).await;
    enrolment_ran_out(&server, id);
    let own = key.as_str().unwrap();
    for (port, bearer) in [
        (Port::Plain, SHARED),
        (Port::Fleet(None), SHARED),
        (Port::Plain, own),
    ] {
        server
            .refused(port, bearer, &worker, 426, "pinned_only")
            .await;
    }
    let body = json!({"client_id": worker.cid});
    let (status, _) = server
        .post(Port::Plain, "/api/workers/retire", own, &body)
        .await;
    assert_eq!(status, 426);

    // The honest worker is refused as well, but the page shows its id and both ways out.
    let port = Port::Fleet(Some(&worker.id));
    server
        .refused(port, SHARED, &worker, 409, "unapproved")
        .await;
    let link = server.link(id).await;
    assert_eq!(link["presented_id"], worker.id.endpoint_id(), "{link}");
    assert_eq!(link["approved"], false, "{link}");
    assert_eq!(link["can_unpair"], true, "{link}");

    // Pair: it gets the key whose answer was lost, and the pin.
    assert_eq!(server.pair(id, &worker.id.endpoint_id()).await.0, 200);
    let port = Port::Fleet(Some(&worker.id));
    let (status, reply) = server.beat(port, SHARED, &worker).await;
    assert_eq!(
        (status, reply["worker_key"] == key),
        (200, true),
        "{}",
        names(&reply)
    );
    worker.key = Some(own.to_owned());
    server.expect(&worker, "pinned").await;
}

#[tokio::test]
async fn back_to_legacy_ends_the_binding_of_an_old_enrolment_and_removal_frees_it() {
    let server = Server::new().await;
    let worker = Worker::new("n");
    let port = Port::Fleet(Some(&worker.id));
    let (status, reply) = server.beat(port, SHARED, &worker).await;
    assert_eq!(status, 200, "{}", names(&reply));
    let id = reply["worker_id"].as_i64().unwrap();
    enrolment_ran_out(&server, id);
    // Its fleet port is closed now, so it never shows its id again.
    server
        .refused(Port::Plain, SHARED, &worker, 426, "pinned_only")
        .await;
    assert_eq!(server.link(id).await["can_unpair"], true);
    let path = format!("/api/workers/{id}/unpair");
    let (status, _) = server.owner(Method::POST, &path, Value::Null).await;
    assert_eq!(status, 200);
    // Now the rule of 4.0 holds: after 24 hours nobody gets this key, also not over plain HTTP.
    let (status, late) = server.beat(Port::Plain, SHARED, &worker).await;
    assert_eq!((status, late.get("worker_key")), (401, None));
    // The owner removes the row, and the worker joins as a new one.
    let path = format!("/api/workers/{id}");
    let (status, _) = server.owner(Method::DELETE, &path, Value::Null).await;
    assert_eq!(status, 200);
    let (status, again) = server.beat(Port::Plain, SHARED, &worker).await;
    assert_eq!(status, 200, "{}", names(&again));
    assert!(again["worker_key"].is_string() && again["worker_key"] != reply["worker_key"]);
}

/// A one-time token, ready to use.
/// A report may ask for a new id, and the shared key may enrol. Together they still open nothing
/// of a paired worker, neither under its id nor under the one it asks to move to.
#[tokio::test]
async fn the_shared_key_never_reports_for_a_paired_worker_also_with_a_new_id() {
    let server = Server::new().await;
    let (worker, _) = server.pinned("a").await;
    let (other, _) = server.legacy("b").await;
    let rows = || {
        server.store.with_connection(|conn| {
            conn.prepare(
                "SELECT w.id, w.client_id, w.name, w.url, w.last_heartbeat, w.system_info, \
                 w.api_key_enc, i.endpoint_id, i.approved_id FROM workers w \
                 LEFT JOIN worker_identities i ON i.worker_id = w.id ORDER BY w.id",
            )
            .unwrap()
            .query_map([], |r| {
                (0..9)
                    .map(|n| r.get::<_, rusqlite::types::Value>(n))
                    .collect()
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<Vec<_>>>>()
            .unwrap()
        })
    };
    let before = rows();
    let (free, gone) = ("c".repeat(32), "d".repeat(32));
    // The id of the report, and the one it asks for.
    let reports = [
        (&worker.cid, None),
        (&worker.cid, Some(&free)),
        (&gone, Some(&worker.cid)),
    ];
    for (cid, new_cid) in reports {
        let mut report = worker.payload();
        report["client_id"] = json!(cid);
        report["name"] = json!("taken over");
        report["system_info"] = json!({"os": "macOS", "device_type": "desktop"});
        if let Some(new_cid) = new_cid {
            report["new_client_id"] = json!(new_cid);
        }
        for (port, want) in [
            (Port::Plain, 426),
            (Port::Fleet(None), 426),
            (Port::Fleet(Some(&other.id)), 409),
            (Port::Fleet(Some(&worker.id)), 409),
        ] {
            let (status, reply) = server
                .post(port, "/api/workers/heartbeat", SHARED, &report)
                .await;
            assert_eq!(status, want, "{cid} {new_cid:?}: {}", names(&reply));
            assert!(
                reply.get("worker_key").is_none(),
                "{status} {}",
                names(&reply)
            );
        }
    }
    assert_eq!(rows(), before);
    server.expect(&worker, "pinned").await;
}

/// Without a shared key the server enrols nobody, so a token is not spent there either.
#[tokio::test]
async fn a_token_enrols_nobody_and_stays_unused_on_a_server_without_a_shared_key() {
    let server = Server::with_shared_key(tempfile::tempdir().unwrap(), None).await;
    let token = "one-time-token-0123456789";
    add_token(&server, token);
    let worker = Worker::new("a");
    for port in [
        Port::Plain,
        Port::Fleet(None),
        Port::Fleet(Some(&worker.id)),
    ] {
        let (status, reply) = server.beat(port, token, &worker).await;
        assert_eq!(status, 503, "{}", names(&reply));
        assert!(
            reply.get("worker_key").is_none(),
            "{status} {}",
            names(&reply)
        );
    }
    let (workers, unused): (i64, i64) = server
        .store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT (SELECT COUNT(*) FROM workers), (SELECT COUNT(*) FROM enrollment_tokens \
                 WHERE used_at IS NULL AND client_id IS NULL)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!((workers, unused), (0, 1));
}

fn add_token(server: &Server, token: &str) {
    server.sql(
        "INSERT INTO enrollment_tokens (token_hash, name, upgrade_mode, created_at, expires_at) \
         VALUES (?1, 'a', '', datetime('now'), datetime('now', '+1 hour'))",
        [hex::encode(ring::digest::digest(
            &ring::digest::SHA256,
            token.as_bytes(),
        ))],
    );
}

#[tokio::test]
async fn a_token_enrolment_stays_bound_too_and_the_owner_can_pair_it() {
    let server = Server::new().await;
    let token = "one-time-token-0123456789";
    add_token(&server, token);
    let mut worker = Worker::new("a");
    worker.cid = "a".repeat(32);
    let (key, id) = stuck_enrolment(&server, &worker, token).await;
    server
        .refused(Port::Plain, token, &worker, 426, "pinned_only")
        .await;
    let port = Port::Fleet(Some(&worker.id));
    server
        .refused(port, token, &worker, 409, "unapproved")
        .await;
    let link = server.link(id).await;
    assert_eq!(link["presented_id"], worker.id.endpoint_id(), "{link}");
    assert_eq!(server.pair(id, &worker.id.endpoint_id()).await.0, 200);
    let (status, reply) = server.beat(port, token, &worker).await;
    assert_eq!(
        (status, reply["worker_key"] == key),
        (200, true),
        "{}",
        names(&reply)
    );
}

#[tokio::test]
async fn an_enrolment_token_is_bound_to_the_key_pair_that_used_it() {
    let server = Server::new().await;
    let token = "one-time-token-0123456789";
    let mut worker = Worker::new("a");
    worker.cid = "a".repeat(32);
    let other = Worker::new("o");
    add_token(&server, token);
    let port = Port::Fleet(Some(&worker.id));
    let (status, reply) = server.beat(port, token, &worker).await;
    assert_eq!(status, 200, "{}", names(&reply));
    let key = reply["worker_key"].clone();
    server
        .refused(Port::Plain, token, &worker, 426, "pinned_only")
        .await;
    server
        .refused(
            Port::Fleet(Some(&other.id)),
            token,
            &worker,
            409,
            "unapproved",
        )
        .await;
    let (status, reply) = server.beat(port, token, &worker).await;
    assert_eq!(
        (status, reply["worker_key"] == key),
        (200, true),
        "{}",
        names(&reply)
    );
}

#[tokio::test]
async fn a_box_that_lost_its_key_pair_waits_while_the_old_pin_stays_in_force() {
    let server = Server::new().await;
    let (worker, id) = server.pinned("a").await;
    let mut new = Worker::new("a");
    new.key = worker.key.clone();
    server
        .refused(
            Port::Fleet(Some(&new.id)),
            new.key(),
            &new,
            409,
            "unapproved",
        )
        .await;
    server.expect(&worker, "pinned").await;
    let link = server.link(id).await;
    assert_eq!(link["state"], "new_key");
    assert_eq!(link["presented_id"], new.id.endpoint_id());

    assert_eq!(server.pair(id, &new.id.endpoint_id()).await.0, 200);
    server.expect(&worker, "pinned").await;
    server.expect(&new, "pinned").await;
    server
        .refused(
            Port::Fleet(Some(&worker.id)),
            worker.key(),
            &worker,
            409,
            "unapproved",
        )
        .await;
}

#[tokio::test]
async fn a_box_that_lost_its_own_key_gets_the_same_one_again_after_the_approval() {
    let server = Server::new().await;
    let (worker, id) = server.pinned("a").await;
    let port = Port::Fleet(Some(&worker.id));
    server
        .refused(port, SHARED, &worker, 409, "unapproved")
        .await;
    assert_eq!(server.pair(id, &worker.id.endpoint_id()).await.0, 200);
    let (status, reply) = server.beat(port, SHARED, &worker).await;
    assert_eq!(
        (
            status,
            reply["worker_key"].as_str() == worker.key.as_deref()
        ),
        (200, true),
        "{}",
        names(&reply)
    );
    server.expect(&worker, "pinned").await;
}

#[tokio::test]
async fn a_key_pair_belongs_to_one_worker() {
    let server = Server::new().await;
    let (worker, _) = server.pinned("a").await;
    // Only the key files were copied: the new client_id gets no row.
    let copy = Worker::new("c");
    server
        .refused(Port::Fleet(Some(&worker.id)), SHARED, &copy, 409, "copy")
        .await;
    let (_, all) = server.owner(Method::GET, "/api/workers", Value::Null).await;
    assert_eq!(all.as_array().unwrap().len(), 1);

    // A Legacy worker of its own that shows the key pair stays Legacy, and cannot be approved.
    let (legacy, id) = server.legacy("l").await;
    let (status, reply) = server
        .beat(Port::Fleet(Some(&worker.id)), legacy.key(), &legacy)
        .await;
    assert_eq!((status, &reply["fleet_link"]), (200, &json!("waiting")));
    assert_eq!(server.link(id).await["taken_by"], "a");
    let (status, reply) = server.pair(id, &worker.id.endpoint_id()).await;
    assert_eq!(status, 409, "{}", names(&reply));
    assert_eq!(server.column(id, "approved_id"), None);
}

/// A report of a pinned worker that asks for the id `bbb…`, from an address of somebody else.
fn asks_to_move(worker: &Worker) -> Value {
    let mut report = worker.payload();
    report["system_info"] = json!({"device_type": "desktop", "os": "macos"});
    report["new_client_id"] = json!("b".repeat(32));
    report["url"] = json!("http://192.168.1.66:8081");
    report
}

/// The `client_id` and the address of each worker.
fn rows(server: &Server) -> Vec<(String, String)> {
    server.store.with_connection(|conn| {
        conn.prepare("SELECT client_id, url FROM workers ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    })
}

/// A pinned worker that reports as a desktop: only such a worker and a phone can move.
async fn pinned_desktop(server: &Server) -> Worker {
    let (worker, _) = server.pinned("a").await;
    let mut report = asks_to_move(&worker);
    report.as_object_mut().unwrap().remove("new_client_id");
    report["url"] = json!(worker.url);
    let port = Port::Fleet(Some(&worker.id));
    let path = "/api/workers/heartbeat";
    let (status, reply) = server.post(port, path, worker.key(), &report).await;
    assert_eq!(status, 200, "{}", names(&reply));
    worker
}

#[tokio::test]
async fn a_pinned_worker_is_not_moved_over_plain_http() {
    let server = Server::new().await;
    let worker = pinned_desktop(&server).await;
    let path = "/api/workers/heartbeat";
    let report = asks_to_move(&worker);
    let (status, reply) = server.post(Port::Plain, path, worker.key(), &report).await;
    // First the row: a refusal that comes after the move is too late.
    assert_eq!(rows(&server), [(worker.cid.clone(), worker.url.clone())]);
    assert_eq!(
        (status, &reply["fleet_link"]),
        (426, &json!("pinned_only")),
        "{}",
        names(&reply)
    );
}

#[tokio::test]
async fn a_pinned_worker_that_moved_still_needs_its_key_pair_under_the_old_id() {
    let server = Server::new().await;
    let worker = pinned_desktop(&server).await;
    let path = "/api/workers/heartbeat";
    let mut report = asks_to_move(&worker);
    report["url"] = json!(worker.url);
    let port = Port::Fleet(Some(&worker.id));
    let (status, reply) = server.post(port, path, worker.key(), &report).await;
    let moved = "b".repeat(32);
    assert_eq!(
        (status, &reply["client_id"]),
        (200, &json!(moved)),
        "{}",
        names(&reply)
    );

    // No worker has the old id now.
    let report = asks_to_move(&worker);
    let (status, reply) = server.post(Port::Plain, path, worker.key(), &report).await;
    assert_eq!(
        (status, &reply["fleet_link"]),
        (426, &json!("pinned_only")),
        "{}",
        names(&reply)
    );
    assert_eq!(rows(&server), [(moved, worker.url.clone())]);
}

#[tokio::test]
async fn a_key_pair_of_another_worker_uses_up_no_token() {
    let server = Server::new().await;
    let (worker, _) = server.pinned("a").await;
    let token = "one-time-token-0123456789";
    add_token(&server, token);
    let copy = Worker::new("c");
    // Also when it asks for another id and no worker has the old one.
    for report in [copy.payload(), asks_to_move(&copy)] {
        let port = Port::Fleet(Some(&worker.id));
        let path = "/api/workers/heartbeat";
        let (status, reply) = server.post(port, path, token, &report).await;
        assert_eq!(
            (status, &reply["fleet_link"]),
            (409, &json!("copy")),
            "{}",
            names(&reply)
        );
        assert_eq!(rows(&server).len(), 1);
    }
    // The token still enrols a box with a key pair of its own.
    let port = Port::Fleet(Some(&copy.id));
    let (status, reply) = server.beat(port, token, &copy).await;
    assert_eq!(status, 200, "{}", names(&reply));
}

#[tokio::test]
async fn a_restarted_worker_recovers_alone_and_nobody_calls_it_a_copy() {
    let server = Server::new().await;
    let (mut worker, id) = server.pinned("a").await;
    // The same address and the same worker URL: at once.
    worker.run = "2".repeat(32);
    server.expect(&worker, "pinned").await;
    // Without a run id nothing can be told apart, so nothing is refused.
    let mut old = worker.payload();
    old.as_object_mut().unwrap().remove("run_id");
    let (status, _) = server
        .post(
            Port::Fleet(Some(&worker.id)),
            "/api/workers/heartbeat",
            worker.key(),
            &old,
        )
        .await;
    assert_eq!(status, 200);

    // A new address: it waits while the old process still counts. The unit tests of
    // `fleet_links` follow the clock from here.
    worker.run = "3".repeat(32);
    worker.url = "http://192.168.1.77:8081".to_owned();
    let port = Port::Fleet(Some(&worker.id));
    server
        .refused(port, worker.key(), &worker, 409, "held")
        .await;
    assert_eq!(server.link(id).await.get("copy_from"), None);
}

#[tokio::test]
async fn a_copy_of_the_whole_data_folder_never_takes_the_row() {
    let server = Server::new().await;
    let (original, id) = server.pinned("a").await;
    let mut copy = Worker::new("a");
    copy.id = load_identity(original._dir.path()).unwrap();
    copy.key = original.key.clone();
    copy.run = "c".repeat(32);
    copy.url = "http://192.168.1.99:8081".to_owned();
    let port = Port::Fleet(Some(&copy.id));

    server.refused(port, copy.key(), &copy, 409, "held").await;
    // Until the first one reports again this may still be a restart.
    assert_eq!(server.link(id).await.get("copy_from"), None);
    server.expect(&original, "pinned").await;
    server.refused(port, copy.key(), &copy, 409, "copy").await;
    assert_eq!(server.link(id).await["copy_from"], "127.0.0.1");
    server.expect(&original, "pinned").await;
    assert_eq!(server.column(id, "run_id"), Some(original.run.clone()));

    // Behind the same address and with the same worker URL it looks like a restart, until the
    // first one reports again.
    copy.url = original.url.clone();
    copy.run = "d".repeat(32);
    server.expect(&copy, "pinned").await;
    server.expect(&original, "pinned").await;
    for _ in 0..2 {
        server.refused(port, copy.key(), &copy, 409, "copy").await;
        server.expect(&original, "pinned").await;
    }
    assert_eq!(server.link(id).await["copy_from"], "127.0.0.1");
}

#[tokio::test]
async fn only_a_signed_in_owner_can_pair_or_unpair() {
    let server = Server::new().await;
    let (worker, id) = server.legacy("a").await;
    let body = json!({"endpoint_id": worker.id.endpoint_id()});
    for path in [
        format!("/api/workers/{id}/pair"),
        format!("/api/workers/{id}/unpair"),
    ] {
        for (key, want) in [
            ("fleet-pins-admin-key-0123456789", 403),
            (worker.key(), 401),
            (SHARED, 403),
        ] {
            let (status, reply) = server.post(Port::Plain, &path, key, &body).await;
            assert_eq!(status, want, "{path}: {}", names(&reply));
        }
        let (client, base) = server.client(Port::Fleet(Some(&worker.id)));
        let answer = client
            .post(format!("{base}{path}"))
            .json(&body)
            .send()
            .await;
        assert_eq!(answer.unwrap().status(), 404);
    }
    let good = worker.id.endpoint_id();
    for bad in [
        &good[..63],
        &format!("{good}0"),
        &good.replace(&good[..1], "g"),
        "",
    ] {
        assert_eq!(server.pair(id, bad).await.0, 422, "{bad:?}");
    }
    assert_eq!(server.pair(id + 100, &good).await.0, 404);
    server.expect(&worker, "waiting").await;
}

/// The worker's side of port 8081, pinned to `server`. It answers `/api/status`, never answers
/// `/api/slow`, and echoes on an upgraded `/api/stream`.
async fn worker_port(worker: &Worker, server_pin: Option<[u8; 32]>) -> SocketAddr {
    let app = Router::new()
        .route("/api/status", get(|| async { r#"{"client_id":"me"}"# }))
        .route("/api/slow", get(std::future::pending::<&'static str>))
        .route(
            "/api/refuse/{status}",
            get(|Path(status): Path<u16>| async move {
                let status = axum::http::StatusCode::from_u16(status).unwrap();
                (status, r#"{"detail":"text of the worker"}"#)
            }),
        )
        .route(
            "/api/stream",
            get(|mut request: Request<Body>| async move {
                let upgrade = hyper::upgrade::on(&mut request);
                tokio::spawn(async move {
                    let mut io = hyper_util::rt::TokioIo::new(upgrade.await.unwrap());
                    let mut frame = [0; 4];
                    while io.read_exact(&mut frame).await.is_ok() {
                        frame.reverse();
                        io.write_all(&frame).await.unwrap();
                    }
                });
                axum::http::Response::builder()
                    .status(101)
                    .header("connection", "upgrade")
                    .header("upgrade", "echo")
                    .body(Body::empty())
                    .unwrap()
            }),
        );
    let tls = server_pin.map(|pin| {
        let config = server_config(&worker.id, Clients::Only(pin)).unwrap();
        tokio_rustls::TlsAcceptor::from(Arc::new(config))
    });
    let tcp = tokio::net::TcpListener::bind((lan_ip(), 0)).await.unwrap();
    let addr = tcp.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = tcp.accept().await.unwrap();
            let (app, tls) = (app.clone(), tls.clone());
            tokio::spawn(async move {
                let service = hyper_util::service::TowerToHyperService::new(app);
                let http = hyper::server::conn::http1::Builder::new();
                match tls {
                    Some(tls) => {
                        let Ok(stream) = tls.accept(stream).await else {
                            return;
                        };
                        let io = hyper_util::rt::TokioIo::new(stream);
                        let _ = http.serve_connection(io, service).with_upgrades().await;
                    }
                    None => {
                        let io = hyper_util::rt::TokioIo::new(stream);
                        let _ = http.serve_connection(io, service).with_upgrades().await;
                    }
                }
            });
        }
    });
    addr
}

/// An address of this machine that the worker address rules allow: they refuse loopback.
fn lan_ip() -> IpAddr {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.0.2.1:9").unwrap();
    let ip = socket.local_addr().unwrap().ip();
    assert!(!ip.is_loopback() && !ip.is_unspecified(), "{ip}");
    ip
}

/// A worker that really answers on `url`, over pinned TLS or over plain HTTP.
async fn reachable(server: &Server, name: &str, pinned: bool) -> (Worker, i64) {
    let mut worker = Worker::new(name);
    let addr = worker_port(&worker, pinned.then_some(server.pin)).await;
    worker.url = format!("http://{addr}");
    let port = if pinned {
        Port::Fleet(Some(&worker.id))
    } else {
        Port::Plain
    };
    let (status, reply) = server.beat(port, SHARED, &worker).await;
    assert_eq!(status, 200, "{}", names(&reply));
    worker.key = Some(reply["worker_key"].as_str().unwrap().to_owned());
    let port = if pinned {
        Port::Fleet(Some(&worker.id))
    } else {
        Port::Plain
    };
    assert_eq!(server.beat(port, worker.key(), &worker).await.0, 200);
    (worker, reply["worker_id"].as_i64().unwrap())
}

async fn ask(server: &Server, id: i64, path: &str) -> Result<Value, u16> {
    proxy_to_worker(
        &server.store,
        None,
        id,
        Method::GET,
        path,
        None,
        None,
        None,
        "en",
        Duration::from_secs(60),
    )
    .await
    .map_err(|err| err.status.as_u16())
}

async fn stream(
    server: &Server,
    id: i64,
    plain_ok: bool,
) -> Result<cashpilot_server::worker_proxy::WorkerStream, u16> {
    open_worker_stream(&server.store, id, "/api/stream", "echo", &[], "en", |_| {
        plain_ok
    })
    .await
    .map_err(|err| err.status.as_u16())
}

async fn echo(io: &mut (impl AsyncReadExt + AsyncWriteExt + Unpin)) {
    let mut frame = [0; 4];
    for _ in 0..3 {
        io.write_all(b"abcd").await.unwrap();
        tokio::time::timeout(SOON, io.read_exact(&mut frame))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&frame, b"dcba");
    }
}

/// The stream ends soon, whether with an end of file or an error.
async fn ends(io: &mut (impl AsyncReadExt + Unpin)) {
    let mut rest = Vec::new();
    tokio::time::timeout(SOON, io.read_to_end(&mut rest))
        .await
        .expect("the connection must end")
        .ok();
}

#[tokio::test]
async fn the_server_calls_a_pinned_worker_over_pinned_tls_only() {
    let server = Server::new().await;
    let (mut worker, id) = reachable(&server, "a", true).await;
    let answer = ask(&server, id, "/api/status").await.unwrap();
    assert_eq!(answer["client_id"], "me");
    let mut io = stream(&server, id, false).await.unwrap();
    echo(&mut io).await;

    // Another box answers on the worker's address, then one without TLS.
    let other = Worker::new("b");
    for impostor in [
        worker_port(&other, Some(server.pin)).await,
        worker_port(&other, None).await,
    ] {
        worker.url = format!("http://{impostor}");
        server.expect(&worker, "pinned").await;
        assert!(ask(&server, id, "/api/status").await.is_err());
        assert!(stream(&server, id, true).await.is_err());
    }
}

#[tokio::test]
async fn a_refused_stream_passes_on_403_404_and_409_but_never_the_worker_s_text() {
    let server = Server::new().await;
    let (_, id) = reachable(&server, "a", true).await;
    for (answered, passed_on) in [
        (403, 403),
        (404, 404),
        (409, 409),
        (400, 502),
        (500, 502),
        (503, 502),
    ] {
        let path = format!("/api/refuse/{answered}");
        let Err(err) =
            open_worker_stream(&server.store, id, &path, "echo", &[], "en", |_| false).await
        else {
            panic!("{answered} opened a stream");
        };
        assert_eq!(err.status.as_u16(), passed_on, "{answered}");
        let code = (passed_on != 502).then_some("worker_stream_refused");
        assert_eq!(err.error_code(), code, "{answered}");
        assert!(!err.detail.to_string().contains("text of the worker"));
    }
}

#[tokio::test]
async fn a_plain_stream_needs_the_caller_s_consent_and_ends_when_the_worker_is_pinned() {
    let server = Server::new().await;
    let (worker, id) = reachable(&server, "a", false).await;
    assert!(ask(&server, id, "/api/status").await.is_ok());
    assert_eq!(stream(&server, id, false).await.err(), Some(403));
    let mut io = stream(&server, id, true).await.unwrap();
    echo(&mut io).await;
    server.expect(&worker, "waiting").await;
    echo(&mut io).await;
    assert_eq!(server.pair(id, &worker.id.endpoint_id()).await.0, 200);
    server.expect(&worker, "pinned").await;
    ends(&mut io).await;
}

/// A connection the worker keeps open to the fleet port, after one heartbeat on it.
async fn open_connection(
    server: &Server,
    worker: &Worker,
) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let path = "/api/workers/heartbeat";
    open_connection_with(server, worker, path, &worker.payload()).await
}

/// A connection the worker keeps open to the fleet port, after this one request on it.
async fn open_connection_with(
    server: &Server,
    worker: &Worker,
    path: &str,
    body: &Value,
) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let tls = client_config(&worker.id, server.pin).unwrap();
    let tcp = tokio::net::TcpStream::connect(server.fleet).await.unwrap();
    let mut io = tokio_rustls::TlsConnector::from(Arc::new(tls))
        .connect(server.fleet.ip().into(), tcp)
        .await
        .unwrap();
    let body = body.to_string();
    let head = format!(
        "POST {path} HTTP/1.1\r\nhost: {}\r\nauthorization: Bearer {}\r\n\
         content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        server.fleet,
        worker.key(),
        body.len()
    );
    io.write_all(head.as_bytes()).await.unwrap();
    let mut answer = [0; 15];
    io.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"HTTP/1.1 200 OK");
    io
}

#[tokio::test]
async fn removing_or_unpairing_a_worker_ends_its_connections_at_once() {
    let server = Server::new().await;
    for remove in [true, false] {
        let name = if remove { "a" } else { "b" };
        let (worker, id) = reachable(&server, name, true).await;
        let (_, bystander) = reachable(&server, if remove { "c" } else { "d" }, true).await;
        let mut kept = stream(&server, bystander, false).await.unwrap();
        let mut io = stream(&server, id, false).await.unwrap();
        echo(&mut io).await;
        let mut inbound = open_connection(&server, &worker).await;
        let path = format!("/api/workers/{id}");
        let command = ask(&server, id, "/api/slow");
        let end = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let (status, reply) = if remove {
                server.owner(Method::DELETE, &path, Value::Null).await
            } else {
                server
                    .owner(Method::POST, &format!("{path}/unpair"), Value::Null)
                    .await
            };
            assert_eq!(status, 200, "{}", names(&reply));
        };
        let (command, ()) = tokio::time::timeout(SOON, async { tokio::join!(command, end) })
            .await
            .expect("the command in flight must end");
        assert!(command.is_err());
        ends(&mut io).await;
        // Sooner than the fleet port drops an idle connection by itself.
        tokio::time::timeout(Duration::from_secs(2), ends(&mut inbound))
            .await
            .expect("the fleet connection must end at once");
        echo(&mut kept).await;

        let port = Port::Fleet(Some(&worker.id));
        let (status, reply) = server.beat(port, worker.key(), &worker).await;
        if remove {
            assert_eq!(status, 401, "{}", names(&reply));
            assert!(ask(&server, id, "/api/status").await.is_err());
        } else {
            // Back to Legacy: the approval is gone as well, so it waits again.
            assert_eq!((status, &reply["fleet_link"]), (200, &json!("waiting")));
            assert_eq!(server.beat(Port::Plain, worker.key(), &worker).await.0, 200);
            assert_eq!(server.state(id).await, "waiting");
        }
    }
}

#[tokio::test]
async fn a_connection_that_only_imported_earnings_ends_with_its_worker() {
    let server = Server::new().await;
    let import = |worker: &Worker| json!({"client_id": worker.cid, "readings": []});
    let path = "/api/workers/earnings-import";
    let (worker, id) = server.pinned("a").await;
    let (other, _) = server.pinned("b").await;
    let mut io = open_connection_with(&server, &worker, path, &import(&worker)).await;
    let mut kept = open_connection_with(&server, &other, path, &import(&other)).await;
    let (status, _) = server
        .owner(Method::DELETE, &format!("/api/workers/{id}"), Value::Null)
        .await;
    assert_eq!(status, 200);
    tokio::time::timeout(Duration::from_secs(2), ends(&mut io))
        .await
        .expect("the fleet connection must end at once");
    let mut rest = Vec::new();
    let open = tokio::time::timeout(Duration::from_secs(1), kept.read_to_end(&mut rest)).await;
    assert!(open.is_err(), "the connection of another worker ended");
}

/// Only the other connections: with the whole list closed the answer is lost in some runs only.
/// That the asking connection stays open is a test in `fleet_bridge.rs`.
#[tokio::test]
async fn the_other_connections_of_a_worker_that_retires_end() {
    let server = Server::new().await;
    let (worker, id) = server.pinned("a").await;
    let body = json!({"client_id": worker.cid, "readings": []});
    let path = "/api/workers/earnings-import";
    let mut idle = open_connection_with(&server, &worker, path, &body).await;
    server.sql(
        "UPDATE workers SET system_info = '{\"os\":\"linux\",\"secure_vm\":{\"active\":true}}' \
         WHERE id = ?1",
        [id],
    );
    let body = json!({"client_id": worker.cid});
    let port = Port::Fleet(Some(&worker.id));
    let (status, reply) = server
        .post(port, "/api/workers/retire", worker.key(), &body)
        .await;
    assert_eq!((status, &reply["status"]), (200, &json!("deleted")));
    tokio::time::timeout(Duration::from_secs(2), ends(&mut idle))
        .await
        .expect("the other connection must end at once");
}

#[tokio::test]
async fn removing_a_legacy_worker_ends_its_plain_stream() {
    let server = Server::new().await;
    let (_, id) = reachable(&server, "a", false).await;
    let mut io = stream(&server, id, true).await.unwrap();
    echo(&mut io).await;
    let path = format!("/api/workers/{id}");
    let (status, _) = server.owner(Method::DELETE, &path, Value::Null).await;
    assert_eq!(status, 200);
    ends(&mut io).await;
}

#[tokio::test]
async fn back_to_legacy_clears_an_approval_that_was_not_used() {
    let server = Server::new().await;
    let (worker, id) = server.legacy("a").await;
    assert_eq!(server.pair(id, &worker.id.endpoint_id()).await.0, 200);
    let path = format!("/api/workers/{id}/unpair");
    let (status, _) = server.owner(Method::POST, &path, Value::Null).await;
    assert_eq!(status, 200);
    server.expect(&worker, "waiting").await;
}

#[tokio::test]
async fn back_to_legacy_is_offered_as_long_as_an_approval_is_open() {
    let server = Server::new().await;
    let (worker, id) = server.legacy("a").await;
    assert_eq!(server.link(id).await["can_unpair"], false);
    server.expect(&worker, "waiting").await;
    assert_eq!(server.link(id).await["can_unpair"], false);
    assert_eq!(server.pair(id, &worker.id.endpoint_id()).await.0, 200);
    // The worker stops. After 10 minutes the page no longer shows its id.
    server.sql(
        "UPDATE worker_identities SET presented_at = datetime('now', '-11 minutes') \
         WHERE worker_id = ?1",
        [id],
    );
    let link = server.link(id).await;
    assert!(link.get("presented_id").is_none(), "{link}");
    assert_eq!(link["approved"], true, "{link}");
    assert_eq!(link["can_unpair"], true, "{link}");

    server.sql(
        "UPDATE worker_identities SET approved_until = datetime('now', '-1 seconds') \
         WHERE worker_id = ?1",
        [id],
    );
    let link = server.link(id).await;
    assert!(link.get("approved").is_none(), "{link}");
    assert_eq!(link["can_unpair"], false, "{link}");
}

#[tokio::test]
async fn a_new_row_never_inherits_a_removed_worker_s_pin() {
    let server = Server::new().await;
    let (worker, id) = server.pinned("a").await;
    let (status, _) = server
        .owner(Method::DELETE, &format!("/api/workers/{id}"), Value::Null)
        .await;
    assert_eq!(status, 200);
    // The same box joins again, with the key pair it kept.
    let port = Port::Fleet(Some(&worker.id));
    let (status, reply) = server.beat(port, SHARED, &worker).await;
    assert_eq!(status, 200, "{}", names(&reply));
    let (_, next) = server.legacy("b").await;
    assert_eq!(server.state(next).await, "legacy");
}

#[tokio::test]
async fn a_restarted_server_keeps_every_pin() {
    let server = Server::new().await;
    let (worker, id) = server.pinned("a").await;
    let Server {
        dir,
        pin,
        mut listener,
        store,
        ui,
        ..
    } = server;
    listener.stop().await;
    ui.abort();
    drop(store);
    let server = Server::on(dir).await;
    assert_eq!(server.pin, pin);
    assert_eq!(server.state(id).await, "pinned");
    server
        .refused(Port::Plain, worker.key(), &worker, 426, "pinned_only")
        .await;
    server.expect(&worker, "pinned").await;
}
