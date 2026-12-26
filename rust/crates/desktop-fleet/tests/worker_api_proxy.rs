//! N-1: the worker API's "elsewhere" probe never goes through a proxy, and no key does over
//! plain http.
//!
//! This binary holds one test only, because it sets `HTTP_PROXY` and the other proxy
//! variables for the whole process before any thread reads them. The proxy it names
//! counts every connection and answers with a health reply that names a key identity,
//! so a probe routed through it would decide on the proxy's answer.

use cashpilot_desktop_app::{BoxFuture, FakeKeychain};
use cashpilot_desktop_fleet::{
    DeployTargetError, HeartbeatPayload, HttpUpstreamTransport, HttpWorkerCommandTransport,
    PairingStore, UpstreamTransport, WorkerActionError, WorkerApiBackend, WorkerApiBindFn,
    WorkerApiContainer, WorkerApiListener, WorkerApiState, WorkerApiSyncContext,
    WorkerCatalogEntry, WorkerCommandTransport, WorkerDeployError, WorkerRemovalPlan,
    miner_addr_allowed, worker_api_identity,
};
use cashpilot_desktop_runtime::config::PairingCredential;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

/// The worker API backend the listener needs; only the key matters to the probe.
struct KeyOnly(String);

impl WorkerApiBackend for KeyOnly {
    fn worker_name(&self) -> String {
        "mac-mini".to_owned()
    }
    fn client_id(&self) -> String {
        "uuid-1234".to_owned()
    }
    fn docker_available(&self) -> bool {
        true
    }
    fn ui_connected(&self) -> bool {
        true
    }
    fn proxied_only(&self) -> bool {
        false
    }
    fn worker_api_wanted(&self) -> bool {
        true
    }
    fn current_worker_key(&self) -> String {
        self.0.clone()
    }
    fn catalog_entry(&self, _slug: &str) -> Option<WorkerCatalogEntry> {
        None
    }
    fn is_deployed(&self, _slug: &str) -> bool {
        false
    }
    fn list_containers(&self) -> BoxFuture<'_, Result<Vec<WorkerApiContainer>, String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn deploy_target<'a>(
        &'a self,
        _slug: &'a str,
    ) -> BoxFuture<'a, Result<String, DeployTargetError>> {
        Box::pin(async { Ok(String::new()) })
    }
    fn deploy<'a>(
        &'a self,
        _slug: &'a str,
        _env: &'a BTreeMap<String, String>,
        _expected_container: Option<&'a str>,
    ) -> BoxFuture<'a, Result<String, WorkerDeployError>> {
        Box::pin(async { Ok(String::new()) })
    }
    fn action<'a>(
        &'a self,
        _slug: &'a str,
        _action: &'a str,
        _instance: i32,
    ) -> BoxFuture<'a, Result<(), WorkerActionError>> {
        Box::pin(async { Ok(()) })
    }
    fn plan_removal<'a>(
        &'a self,
        _slug: &'a str,
    ) -> BoxFuture<'a, Result<WorkerRemovalPlan, String>> {
        Box::pin(async { Err("not in this test".to_owned()) })
    }
    fn remove<'a>(
        &'a self,
        _slug: &'a str,
        _delete_volumes: bool,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn logs<'a>(
        &'a self,
        _slug: &'a str,
        _instance: i32,
        _lines: usize,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async { Ok(String::new()) })
    }
}

/// A private LAN address of this machine (the health route answers private sources
/// only, so loopback cannot stand in for it).
/// `None` on a host without one (an IPv6-only or loopback-only CI runner): the socket
/// tests then skip with that reason.
fn lan_ip() -> Option<IpAddr> {
    if_addrs::get_if_addrs()
        .unwrap()
        .into_iter()
        .map(|i| i.ip())
        .find(|ip| ip.is_ipv4() && !ip.is_loopback() && miner_addr_allowed(*ip))
}

/// A port reserved on `ip` until the listener binds it: the socket stays open, and
/// the returned bind function hands that same socket to the first bind of `ip:port`.
/// No other test or process can take the port in between.
fn reserved_port(ip: IpAddr) -> (u16, Arc<WorkerApiBindFn>) {
    let sock = std::net::TcpListener::bind((ip, 0)).unwrap();
    sock.set_nonblocking(true).unwrap();
    let port = sock.local_addr().unwrap().port();
    let slot = Mutex::new(Some(sock));
    let bind: Arc<WorkerApiBindFn> = Arc::new(move |addr: SocketAddr| {
        let reserved = slot
            .lock()
            .unwrap()
            .take_if(|s| s.local_addr().ok() == Some(addr));
        if let Some(s) = reserved {
            return Ok(s);
        }
        let l = std::net::TcpListener::bind(addr)?;
        l.set_nonblocking(true)?;
        Ok(l)
    });
    (port, bind)
}

/// A proxy that counts connections and answers every request with a health reply for
/// `answer_key`'s identity.
fn start_proxy(answer_key: &str) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    let body = format!(r#"{{"id":"{}"}}"#, worker_api_identity(answer_key));
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(sock) = sock else { continue };
            counted.fetch_add(1, Ordering::SeqCst);
            let body = body.clone();
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut sock = sock;
                let mut buf = [0u8; 4096];
                let mut seen = Vec::new();
                while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => seen.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = write!(
                    sock,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (addr, hits)
}

#[test]
fn n1_elsewhere_holds_with_http_proxy_set() {
    // The proxy answers for another key, so a probe that went through it would not
    // see this computer's other process.
    let (proxy, hits) = start_proxy("the-proxy's-key");
    let proxy_url = format!("http://{proxy}");
    // SAFETY: this is the binary's only test, and it sets the variables before it
    // starts the runtime or any thread that reads the environment.
    unsafe {
        for var in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            std::env::set_var(var, &proxy_url);
        }
        for var in ["NO_PROXY", "no_proxy"] {
            std::env::remove_var(var);
        }
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let Some(ip) = lan_ip() else {
            eprintln!("this host has no private IPv4 address on any interface (IPv6-only or loopback-only); skipped");
            return;
        };
        let (port, bind) = reserved_port(ip);

        // Control: a client that reads the environment does go through the proxy, so
        // the variables are in effect and this test can fail.
        let via_env = cashpilot_desktop_fleet::protocol::http_client_builder()
            .build()
            .unwrap()
            .get(format!("http://{ip}:{port}/api/health"))
            .send()
            .await
            .expect("the proxy answers");
        assert_eq!(via_env.status(), 200);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "the control did not use the proxy"
        );

        // The two clients that send a key: nothing listens there, and the proxy sees nothing.
        let url = format!("http://{ip}:{port}");
        let stop = CancellationToken::new;
        let server = HttpUpstreamTransport::new();
        let beat = HeartbeatPayload::default();
        server.send_heartbeat(&url, "k", &beat, stop()).await.unwrap_err();
        let worker = HttpWorkerCommandTransport::new().unwrap();
        worker.deploy_state(&url, "k", "earner", stop()).await.unwrap_err();
        assert_eq!(hits.load(Ordering::SeqCst), 1, "a key went to the proxy");

        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        store
            .publish_pairing(
                "",
                "https://hub.example",
                false,
                PairingCredential {
                    revision: String::new(),
                    worker: "wk-1".to_owned(),
                    enrolment: "enr".to_owned(),
                },
            )
            .unwrap();
        let on = || true;
        let ctx = || WorkerApiSyncContext {
            store: &store,
            wanted: &on,
            firewall_status: None,
            window: false,
            locale: "en",
        };
        let state = || -> Arc<WorkerApiState> {
            Arc::new(WorkerApiState::new(
                Arc::new(KeyOnly("wk-1".to_owned())),
                dir.path(),
            ))
        };

        let mut helper = WorkerApiListener::new(port).with_bind_fn(bind);
        helper.sync_with_addrs(&ctx(), &[ip], state()).await;
        assert_eq!(helper.bound_addrs(), vec![ip], "{}", helper.problem());

        let mut window = WorkerApiListener::new(port);
        window.sync_with_addrs(&ctx(), &[ip], state()).await;
        assert!(window.bound_addrs().is_empty());
        assert_eq!(window.elsewhere_addrs(), vec![ip], "{}", window.problem());
        assert!(window.listening());
        assert_eq!(window.problem(), "");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "the probe went through the proxy"
        );
        window.stop();
        helper.stop();
    });
}
