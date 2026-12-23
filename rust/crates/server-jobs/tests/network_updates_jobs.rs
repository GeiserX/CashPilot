//! Comprehensive parity & resilience tests for:
//! - Startup steps: `ReadIpConfig`, `RefreshActivityBell`
//! - Jobs: `UpdateCheck`, `UpdateCheckAndroid`, `UpdateCheckSecurity`,
//!   `IpChecksHourly`, `ActivityHourly`
//! - Production paths: real TLS HTTP client, hanging server timeout, shutdown
//!   between writes without half-written rows or temp files, and user's language.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::{BEFORE_START, Config as SchedulerConfig, Job, Outcome, StartupStep};
use cashpilot_scheduler_runtime::{Jobs, Step};
use cashpilot_server_jobs::{
    IMPLEMENTED_JOBS, IMPLEMENTED_STARTUP_STEPS, NotifyConfig, ServerJobs,
    jobs::{
        activity_hourly::{refresh_activity_bell, run_activity_hourly_at},
        ip_checks::{
            LISTS, OVERRIDE_IPGEO_KEY, OVERRIDE_IPLIST_PREFIX, ip_key, run_ip_checks_hourly_at,
        },
        update_check::{
            OVERRIDE_ANDROID_KEY, OVERRIDE_LATEST_KEY, OVERRIDE_SECURITY_KEY, run_update_check,
            run_update_check_android, run_update_check_security,
        },
    },
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, TimeZone, Utc};
use flate2::{Compression, write::GzEncoder};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rusqlite::{Connection, params};
use rustls::ServerConfig;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

struct TlsRouteReply {
    status: StatusCode,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

struct TlsMock {
    base_url: String,
    ca_pem: Vec<u8>,
    requests: Arc<Mutex<Vec<(String, String, usize)>>>,
    user_agents: Arc<Mutex<Vec<String>>>,
    hits: Arc<AtomicUsize>,
}

#[allow(deprecated)]
async fn spawn_tls_mock(
    handler: impl Fn(&str, &str) -> TlsRouteReply + Send + Sync + 'static,
    hang: bool,
) -> TlsMock {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let ca_pem = cert.cert.pem().into_bytes();
    let cert_der = CertificateDer::from(cert.cert.der().to_vec());
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));

    let tls_cfg =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let user_agents = Arc::new(Mutex::new(Vec::new()));
    let hits = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(handler);

    let req_clone = requests.clone();
    let ua_clone = user_agents.clone();
    let hits_clone = hits.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let requests = req_clone.clone();
            let user_agents = ua_clone.clone();
            let hits = hits_clone.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let io = TokioIo::new(tls);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let requests = requests.clone();
                    let user_agents = user_agents.clone();
                    let hits = hits.clone();
                    let handler = handler.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        if hang {
                            tokio::time::sleep(Duration::from_secs(60)).await;
                        }
                        if let Some(ua) = req
                            .headers()
                            .get("user-agent")
                            .and_then(|v| v.to_str().ok())
                        {
                            user_agents.lock().unwrap().push(ua.to_owned());
                        }
                        let method = req.method().as_str().to_owned();
                        let path_q = req
                            .uri()
                            .path_and_query()
                            .map(|pq| pq.as_str().to_owned())
                            .unwrap_or_default();
                        use http_body_util::BodyExt;
                        let body_bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        requests.lock().unwrap().push((
                            method.clone(),
                            path_q.clone(),
                            body_bytes.len(),
                        ));
                        let reply = handler(&method, &path_q);
                        let mut builder = Response::builder().status(reply.status);
                        for (k, v) in reply.headers {
                            builder = builder.header(k, v);
                        }
                        Ok::<_, hyper::Error>(
                            builder
                                .body(http_body_util::Full::new(bytes::Bytes::from(reply.body)))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });

    TlsMock {
        base_url: format!("https://localhost:{port}"),
        ca_pem,
        requests,
        user_agents,
        hits,
    }
}

fn open_jobs(
    dir: &std::path::Path,
    extra_env: &[(&str, &str)],
    client: HttpClient,
    overrides: EndpointOverrides,
) -> (ServerStore, ServerJobs) {
    let mut pairs = vec![("CASHPILOT_DATA_DIR", dir.to_str().unwrap())];
    pairs.extend_from_slice(extra_env);
    let env = Env::from_pairs(pairs);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let jobs = ServerJobs::new(store.clone(), settings, client, overrides);
    (store, jobs)
}

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 23, 12, 0, 0).unwrap()
}

#[tokio::test]
async fn update_checks_tls_pagination_security_and_failure_preserves_cache() {
    let dir = tempfile::tempdir().unwrap();
    let mode = Arc::new(Mutex::new("ok"));
    let mode_c = mode.clone();
    let base_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let base_c = base_holder.clone();

    let tls = spawn_tls_mock(
        move |_method, path_q| {
            let m = *mode_c.lock().unwrap();
            let base = base_c.lock().unwrap().clone();
            if m == "bad_tag" {
                return TlsRouteReply {
                    status: StatusCode::OK,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: serde_json::to_vec(&json!({"tag_name": "v01.2.3"})).unwrap(),
                };
            }
            if path_q == "/repos/GeiserX/CashPilot/releases/latest" {
                return TlsRouteReply {
                    status: StatusCode::OK,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: serde_json::to_vec(&json!({"tag_name": "v4.1.0"})).unwrap(),
                };
            }
            if path_q == "/repos/GeiserX/CashPilot-android/releases/latest" {
                return TlsRouteReply {
                    status: StatusCode::OK,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: serde_json::to_vec(&json!({"tag_name": "v0.5.0"})).unwrap(),
                };
            }
            if path_q.starts_with("/repos/GeiserX/CashPilot/releases?per_page=100") {
                let next_url = format!("{base}/repos/GeiserX/CashPilot/releases?page=2");
                return TlsRouteReply {
                    status: StatusCode::OK,
                    headers: vec![
                        ("content-type".into(), "application/json".into()),
                        ("link".into(), format!("<{next_url}>; rel=\"next\"")),
                    ],
                    body: serde_json::to_vec(&json!([
                        {"tag_name": "v4.1.0", "body": "### Features\nRegular release"},
                        {"tag_name": "v4.0.9-rc1", "prerelease": true, "body": "### Security\nPrerelease ignored"},
                        {"tag_name": "v4.0.5", "draft": true, "body": "### Security\nDraft ignored"}
                    ]))
                    .unwrap(),
                };
            }
            if path_q == "/repos/GeiserX/CashPilot/releases?page=2" {
                // Page 2 reaches running version v4.0.0 and contains a security fix v4.0.2!
                // Also includes an off-origin Link header that must never be followed.
                return TlsRouteReply {
                    status: StatusCode::OK,
                    headers: vec![
                        ("content-type".into(), "application/json".into()),
                        (
                            "link".into(),
                            "<https://evil.example/page3>; rel=\"next\"".into(),
                        ),
                    ],
                    body: serde_json::to_vec(&json!([
                        {"tag_name": "v4.0.2", "body": "### Security\nFix token leak"},
                        {"tag_name": "v4.0.0", "body": "Initial 4.0"},
                        {"tag_name": "v3.9.0", "body": "## Security\nOlder than running"}
                    ]))
                    .unwrap(),
                };
            }
            TlsRouteReply {
                status: StatusCode::NOT_FOUND,
                headers: vec![],
                body: b"{}".to_vec(),
            }
        },
        false,
    )
    .await;
    *base_holder.lock().unwrap() = tls.base_url.clone();

    let client = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &tls.ca_pem).unwrap();
    let overrides = EndpointOverrides::new()
        .with_base(OVERRIDE_LATEST_KEY, &tls.base_url)
        .with_base(OVERRIDE_ANDROID_KEY, &tls.base_url)
        .with_base(OVERRIDE_SECURITY_KEY, &tls.base_url);
    let (_store, jobs) = open_jobs(
        dir.path(),
        &[("CASHPILOT_VERSION", "v4.0.0")],
        client.clone(),
        overrides.clone(),
    );

    assert_eq!(run_update_check(&jobs).await, Outcome::Success);
    assert_eq!(run_update_check_android(&jobs).await, Outcome::Success);
    assert_eq!(run_update_check_security(&jobs).await, Outcome::Success);

    assert_eq!(jobs.updates.latest_tag().as_deref(), Some("v4.1.0"));
    assert_eq!(jobs.updates.android_tag().as_deref(), Some("v0.5.0"));
    assert_eq!(
        jobs.updates.security_tags(),
        Some(vec!["v4.0.2".to_owned(), "v3.9.0".to_owned()])
    );

    let status = jobs.updates.status_json("v4.0.0");
    assert_eq!(status["known"], json!(true));
    assert_eq!(status["behind"], json!(true));
    assert_eq!(status["security"], json!(true));
    assert_eq!(status["security_latest"], json!("v4.0.2"));

    // All outbound requests were empty-body GETs only (zero telemetry).
    let reqs = tls.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 4);
    assert!(reqs.iter().all(|(m, _, len)| m == "GET" && *len == 0));

    // Malformed tag fails and preserves previously cached latest_tag ("v4.1.0")!
    *mode.lock().unwrap() = "bad_tag";
    assert_eq!(run_update_check(&jobs).await, Outcome::Failed);
    assert_eq!(jobs.updates.latest_tag().as_deref(), Some("v4.1.0"));

    // Opt-out (`CASHPILOT_UPDATE_CHECK=off`) makes ZERO requests.
    let dir_off = tempfile::tempdir().unwrap();
    let hits_before = tls.hits.load(Ordering::SeqCst);
    let (_s_off, jobs_off) = open_jobs(
        dir_off.path(),
        &[("CASHPILOT_UPDATE_CHECK", "off")],
        client,
        overrides,
    );
    assert_eq!(run_update_check(&jobs_off).await, Outcome::Success);
    assert_eq!(run_update_check_android(&jobs_off).await, Outcome::Success);
    assert_eq!(run_update_check_security(&jobs_off).await, Outcome::Success);
    assert_eq!(
        tls.hits.load(Ordering::SeqCst),
        hits_before,
        "CASHPILOT_UPDATE_CHECK=off must make zero outbound requests"
    );
}

#[tokio::test]
async fn ip_checks_read_config_https_lists_ipgeo_and_30d_purge() {
    let dir = tempfile::tempdir().unwrap();

    // Prepare compact gzipped ipgeo TSV (3 rows; we pass min_rows_override=Some(2) in test).
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(
        b"1.1.1.0\t1.1.1.255\t13335\tUS\tCLOUDFLARENET\n\
          8.8.8.0\t8.8.8.255\t15169\tUS\tGOOGLE\n\
          9.9.9.0\t9.9.9.255\t0\tNone\tNot routed\n",
    )
    .unwrap();
    let ipgeo_gz = enc.finish().unwrap();
    let ipgeo_gz_c = ipgeo_gz.clone();

    let tls = spawn_tls_mock(
        move |_method, path_q| match path_q {
            "/ipgeo.tsv.gz" => TlsRouteReply {
                status: StatusCode::OK,
                headers: vec![("content-type".into(), "application/gzip".into())],
                body: ipgeo_gz_c.clone(),
            },
            "/plain_nets" => TlsRouteReply {
                status: StatusCode::OK,
                headers: vec![],
                body: b"# comment\n198.51.100.0/24\n198.51.101.0/24\n203.0.113.10\n".to_vec(),
            },
            "/plain_asns" => TlsRouteReply {
                status: StatusCode::OK,
                headers: vec![],
                body: b"AS64500 # dc\nAS64501\n".to_vec(),
            },
            "/drop_nets" => TlsRouteReply {
                status: StatusCode::OK,
                headers: vec![],
                body: b"{\"cidr\":\"192.0.2.0/24\",\"sblid\":\"SBL1\"}\n{\"cidr\":\"198.18.0.0/24\"}\n{\"type\":\"metadata\"}\n".to_vec(),
            },
            "/drop_asns" => TlsRouteReply {
                status: StatusCode::OK,
                headers: vec![],
                body: b"{\"asn\":64510}\n{\"asn\":64511}\n".to_vec(),
            },
            _ => TlsRouteReply {
                status: StatusCode::NOT_FOUND,
                headers: vec![],
                body: Vec::new(),
            },
        },
        false,
    )
    .await;

    let mut overrides = EndpointOverrides::new()
        .with_base(OVERRIDE_IPGEO_KEY, format!("{}/ipgeo.tsv.gz", tls.base_url));
    for spec in LISTS {
        let route = match spec.parser {
            cashpilot_server_jobs::jobs::ip_checks::ListParser::PlainNets => "/plain_nets",
            cashpilot_server_jobs::jobs::ip_checks::ListParser::PlainAsns => "/plain_asns",
            cashpilot_server_jobs::jobs::ip_checks::ListParser::DropNets => "/drop_nets",
            cashpilot_server_jobs::jobs::ip_checks::ListParser::DropAsns => "/drop_asns",
        };
        if spec.urls.len() == 1 {
            overrides = overrides.with_base(
                format!("{OVERRIDE_IPLIST_PREFIX}{}", spec.id),
                format!("{}{route}", tls.base_url),
            );
        } else {
            for idx in 0..spec.urls.len() {
                overrides = overrides.with_base(
                    format!("{OVERRIDE_IPLIST_PREFIX}{}:{idx}", spec.id),
                    format!("{}{route}", tls.base_url),
                );
            }
        }
    }

    let client = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &tls.ca_pem).unwrap();
    let (store, jobs) = open_jobs(dir.path(), &[], client.clone(), overrides);

    // Startup step ReadIpConfig reads DB config['ip_checks'] = 'online'.
    store.set_config("ip_checks", "online").unwrap();
    assert!(
        jobs.step(Step::Startup(StartupStep::ReadIpConfig))
            .await
            .is_ok()
    );
    assert_eq!(jobs.ip_checks.mode().as_deref(), Some("online"));
    assert_eq!(jobs.ip_checks.remote_possible(), Some(true));

    // Seed ipq-cache.sqlite with 1 expired IP (not active) and 1 expired active worker egress IP.
    let now_u64 = fixed_now().timestamp() as u64;
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, system_info)
                 VALUES ('c-ip', 'ip-box', 'http://192.168.1.9:8081', 'online', '{\"egress_ip\":\"81.61.1.9\"}')",
                [],
            )
        })
        .unwrap();
    let cache_path = dir.path().join("ipq-cache.sqlite");
    {
        let c = Connection::open(&cache_path).unwrap();
        c.execute_batch(
            "CREATE TABLE answers (ip TEXT NOT NULL, source TEXT NOT NULL, data TEXT, at REAL NOT NULL, ok INTEGER NOT NULL, fails INTEGER NOT NULL DEFAULT 0, next_at REAL NOT NULL, PRIMARY KEY (ip, source));
             CREATE TABLE seen (ip TEXT PRIMARY KEY, at REAL NOT NULL);",
        )
        .unwrap();
        let old_ts = (now_u64 - 40 * 86_400) as f64;
        c.execute(
            "INSERT INTO answers VALUES ('81.61.1.9', 'ipapi', '{}', ?1, 1, 0, 0), ('99.88.77.66', 'ipapi', '{}', ?1, 1, 0, 0)",
            [old_ts],
        )
        .unwrap();
        c.execute(
            "INSERT INTO seen VALUES ('81.61.1.9', ?1), ('99.88.77.66', ?1)",
            [old_ts],
        )
        .unwrap();
    }

    assert_eq!(
        run_ip_checks_hourly_at(&jobs, now_u64, Some(2)).await,
        Outcome::Success
    );

    // All 8 blocklists + ipgeo.sqlite were atomically built with no .tmp leftovers!
    assert!(dir.path().join("ipgeo.sqlite").is_file());
    assert!(!dir.path().join("ipgeo.sqlite.tmp").exists());
    let ipgeo_db = Connection::open(dir.path().join("ipgeo.sqlite")).unwrap();
    let cf_asn: i64 = ipgeo_db
        .query_row(
            "SELECT asn FROM ranges WHERE start <= ?1 AND end >= ?1 LIMIT 1",
            [ip_key("1.1.1.1").unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cf_asn, 13335);

    for spec in LISTS {
        let p = dir.path().join(format!("ipq-{}.sqlite", spec.id));
        assert!(p.is_file(), "expected {} to be created", p.display());
        assert!(
            !dir.path()
                .join(format!("ipq-{}.sqlite.tmp", spec.id))
                .exists()
        );
    }

    // 30-day cache purge deleted inactive expired IP (99.88.77.66) and kept active egress (81.61.1.9).
    let cache_db = Connection::open(&cache_path).unwrap();
    let kept: Vec<String> = {
        let mut st = cache_db
            .prepare("SELECT ip FROM answers ORDER BY ip")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(kept, vec!["81.61.1.9"]);

    // Plain http:// list URL is refused (HTTPS-only rule) and keeps previous file untouched!
    drop(jobs);
    drop(store);
    let bad_overrides = EndpointOverrides::new().with_base(
        format!("{OVERRIDE_IPLIST_PREFIX}tor"),
        "http://127.0.0.1:9/tor",
    );
    let (_, jobs_http) = open_jobs(
        dir.path(),
        &[("CASHPILOT_IP_CHECKS", "local")],
        client,
        bad_overrides,
    );
    // Remove tor file first to verify plain http:// never builds it.
    std::fs::remove_file(dir.path().join("ipq-tor.sqlite")).unwrap();
    assert_eq!(
        run_ip_checks_hourly_at(&jobs_http, now_u64, Some(2)).await,
        Outcome::Success
    );
    assert!(
        !dir.path().join("ipq-tor.sqlite").exists(),
        "plain http:// list URL must be refused"
    );
}

#[tokio::test]
async fn activity_hourly_purges_raw_records_localized_spikes_and_refreshes_bell() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(
        dir.path(),
        &[("CASHPILOT_ACTIVITY_ASN_URL", "")],
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    let now = fixed_now();
    let now_ts = now.timestamp();
    let last_hour = now_ts.div_euclid(3600) * 3600 - 3600;

    // Set owner locale to Spanish so spike alerts are stored in Spanish.
    store.set_config("_background_locale", "es").unwrap();
    assert!(
        jobs.step(Step::Startup(StartupStep::RestoreLocale))
            .await
            .is_ok()
    );

    // Worker 1: opted into Activity. Worker 2: NOT opted in.
    let w1: i64 = store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, system_info)
                 VALUES ('cid-act', 'act-box', 'http://192.168.1.20:8081', 'online', '{\"docker_available\":true}')",
                [],
            )?;
            Ok::<_, rusqlite::Error>(c.last_insert_rowid())
        })
        .unwrap();
    let w2: i64 = store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, system_info)
                 VALUES ('cid-off', 'off-box', 'http://192.168.1.21:8081', 'online', '{\"docker_available\":true}')",
                [],
            )?;
            Ok::<_, rusqlite::Error>(c.last_insert_rowid())
        })
        .unwrap();
    store.set_config("worker_cid-act_activity", "1").unwrap();

    // Seed 75 hours of normal history + 1 spike in last_hour for BOTH bytes and opens on w1 (and w2).
    store
        .with_connection(|c| {
            for i in 1..=75 {
                let h = last_hour - 3600 * i;
                for wid in [w1, w2] {
                    c.execute(
                        "INSERT INTO usage_hourly (worker_id, container, hour, slug, rx_bytes, tx_bytes, net_seconds)
                         VALUES (?1, 'cashpilot-hg', ?2, 'honeygain', 10000000, 10000000, 3600.0)",
                        params![wid, h],
                    )?;
                    c.execute(
                        "INSERT INTO activity_samples (worker_id, container, window_end, status, opens)
                         VALUES (?1, 'cashpilot-hg', ?2, 'ok', 50)",
                        params![wid, h + 300],
                    )?;
                }
            }
            for wid in [w1, w2] {
                // Spike in last_hour: 2 GiB tx_bytes (> 1 GiB floor & > 10x median) and 5000 opens (> 2000 & > 10x)
                c.execute(
                    "INSERT INTO usage_hourly (worker_id, container, hour, slug, rx_bytes, tx_bytes, net_seconds)
                     VALUES (?1, 'cashpilot-hg', ?2, 'honeygain', 10000000, 2147483648, 3600.0)",
                    params![wid, last_hour],
                )?;
                c.execute(
                    "INSERT INTO activity_samples (worker_id, container, window_end, status, opens)
                     VALUES (?1, 'cashpilot-hg', ?2, 'ok', 5000)",
                    params![wid, last_hour + 300],
                )?;
            }
            // Old raw address (> 24h) and fresh raw address (< 24h)
            c.execute(
                "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class)
                 VALUES (?1, 'cashpilot-hg', ?2, 'out', 'tcp', '1.1.1.1', 443, 'public'),
                        (?1, 'cashpilot-hg', ?3, 'out', 'tcp', '8.8.8.8', 443, 'public')",
                params![w1, now_ts - 90_000, now_ts - 60],
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    assert_eq!(
        run_activity_hourly_at(&jobs, now, None).await,
        Outcome::Success
    );

    // Raw addresses > 24h purged, fresh kept.
    let raw_left: Vec<String> = store
        .with_connection(|c| {
            let mut st = c.prepare("SELECT ip FROM activity_dest_raw")?;
            st.query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap();
    assert_eq!(raw_left, vec!["8.8.8.8"]);

    // Only opted-in w1 generated activity_spike alerts (bytes + opens), in Spanish!
    let spikes = store.list_alerts_by_kind("activity_spike", 10).unwrap();
    assert_eq!(spikes.len(), 2);
    assert!(spikes.iter().all(|a| a.subject.starts_with("cid-act:")));
    assert!(
        spikes
            .iter()
            .all(|a| !a.message.contains("more than 10× its usual")),
        "expected Spanish localized spike alert, got: {:?}",
        spikes
    );

    // Activity bell snapshot contains both entries.
    let bell = jobs.activity_bell.snapshot();
    assert_eq!(bell.len(), 2);

    // Startup step RefreshActivityBell restores bell after restart and ignores >24h alerts.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('activity_mail', 'cid-act:old-box', 'old mail', '2026-12-20 00:00:00')",
                [],
            )
        })
        .unwrap();
    let env2 = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings2 = ServerSettings::read(&env2).into_result().unwrap();
    let jobs2 = ServerJobs::new(
        store.clone(),
        settings2,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    refresh_activity_bell(&jobs2, now);
    assert_eq!(jobs2.activity_bell.snapshot().len(), 2);
}

#[tokio::test]
async fn network_schedule_order_hanging_update_and_shutdown_between_writes() {
    // 1. Verify IMPLEMENTED_STARTUP_STEPS is a strict subsequence of BEFORE_START.
    let mut prev_idx = 0usize;
    for step in IMPLEMENTED_STARTUP_STEPS {
        let idx = BEFORE_START
            .iter()
            .position(|s| s == step)
            .expect("step must exist in BEFORE_START");
        assert!(idx >= prev_idx, "startup step {step:?} out of order");
        prev_idx = idx + 1;
    }
    assert!(IMPLEMENTED_STARTUP_STEPS.contains(&StartupStep::ReadIpConfig));
    assert!(IMPLEMENTED_STARTUP_STEPS.contains(&StartupStep::RefreshActivityBell));

    // 2. Verify intervals and first-run delays match 3.x.
    let specs: BTreeMap<Job, (Duration, Duration)> = SchedulerConfig::default()
        .jobs()
        .into_iter()
        .map(|s| (s.job, (s.interval, s.first)))
        .collect();
    assert_eq!(
        specs[&Job::IpChecksHourly],
        (Duration::from_secs(3600), Duration::from_secs(135))
    );
    assert_eq!(
        specs[&Job::ActivityHourly],
        (Duration::from_secs(3600), Duration::from_secs(3600))
    );
    assert_eq!(
        specs[&Job::UpdateCheck],
        (Duration::from_secs(900), Duration::from_secs(900))
    );
    assert_eq!(
        specs[&Job::UpdateCheckAndroid],
        (Duration::from_secs(900), Duration::from_secs(900))
    );
    assert_eq!(
        specs[&Job::UpdateCheckSecurity],
        (Duration::from_secs(900), Duration::from_secs(900))
    );
    for j in [
        Job::IpChecksHourly,
        Job::ActivityHourly,
        Job::UpdateCheck,
        Job::UpdateCheckAndroid,
        Job::UpdateCheckSecurity,
    ] {
        assert!(IMPLEMENTED_JOBS.contains(&j));
    }

    // 3. Shutdown / abort mid-flight against a hanging TLS server leaves zero corrupt files or DB state.
    let dir = tempfile::tempdir().unwrap();
    let hanging = spawn_tls_mock(
        |_, _| TlsRouteReply {
            status: StatusCode::OK,
            headers: vec![],
            body: Vec::new(),
        },
        true,
    )
    .await;
    let client = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &hanging.ca_pem).unwrap();
    let overrides = EndpointOverrides::new()
        .with_base(OVERRIDE_LATEST_KEY, &hanging.base_url)
        .with_base(
            OVERRIDE_IPGEO_KEY,
            format!("{}/ipgeo.tsv.gz", hanging.base_url),
        );
    let (store, jobs) = open_jobs(dir.path(), &[], client, overrides);
    let jobs = jobs.with_notify(NotifyConfig::default());
    jobs.updates.set_latest_tag("v4.0.1".into());

    let jobs_clone = jobs.clone();
    let handle = tokio::spawn(async move {
        let _ = run_update_check(&jobs_clone).await;
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let abort_start = Instant::now();
    handle.abort();
    let _ = handle.await;
    assert!(abort_start.elapsed() < Duration::from_secs(1));
    // Cached tag preserved, no half-written temp files, store cleanly readable.
    assert_eq!(jobs.updates.latest_tag().as_deref(), Some("v4.0.1"));
    assert!(!dir.path().join("ipgeo.sqlite.tmp").exists());
    assert!(store.get_all_config().is_ok());
}

/// Spawn a live plain-HTTP mock server that always replies 200 OK with valid CIDR lines
/// (used to prove HTTPS-only checks reject plain HTTP even when the endpoint would answer).
async fn spawn_plain_http_mock(body: Vec<u8>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let body = body.clone();
            let hits = hits_clone.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(tcp);
                let svc = service_fn(move |_req: Request<Incoming>| {
                    let body = body.clone();
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, hyper::Error>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .body(http_body_util::Full::new(bytes::Bytes::from(body)))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), hits)
}

#[tokio::test]
async fn read_ip_config_env_override_wins_over_db_config() {
    let dir = tempfile::tempdir().unwrap();
    let client = HttpClient::new(Duration::from_secs(5)).unwrap();
    let (store, jobs) = open_jobs(
        dir.path(),
        &[("CASHPILOT_IP_CHECKS", "off")],
        client,
        EndpointOverrides::new(),
    );
    store.set_config("ip_checks", "online").unwrap();

    jobs.run_step(StartupStep::ReadIpConfig).await.unwrap();
    assert_eq!(
        jobs.ip_checks.mode().as_deref(),
        Some("off"),
        "CASHPILOT_IP_CHECKS env override must win over DB config"
    );
}

#[tokio::test]
async fn ip_checks_mode_off_skips_downloads_but_purges_cache_and_respects_max_age() {
    let dir = tempfile::tempdir().unwrap();
    let mock = spawn_tls_mock(
        |_method, path| {
            if path == "/ipgeo.tsv.gz" {
                let mut enc = GzEncoder::new(Vec::new(), Compression::default());
                writeln!(enc, "1.1.1.0\t1.1.1.255\t13335\tUS\tCloudflare").unwrap();
                writeln!(enc, "8.8.8.0\t8.8.8.255\t15169\tUS\tGoogle").unwrap();
                return TlsRouteReply {
                    status: StatusCode::OK,
                    headers: vec![],
                    body: enc.finish().unwrap(),
                };
            }
            let body = if path.contains("asn") {
                "AS13335\nAS15169\n".as_bytes().to_vec()
            } else if path.contains("drop") {
                "{\"cidr\":\"203.0.113.0/24\"}\n{\"cidr\":\"198.51.100.0/24\"}\n"
                    .as_bytes()
                    .to_vec()
            } else {
                "203.0.113.0/24\n198.51.100.0/24\n".as_bytes().to_vec()
            };
            TlsRouteReply {
                status: StatusCode::OK,
                headers: vec![],
                body,
            }
        },
        false,
    )
    .await;

    let mut overrides = EndpointOverrides::new().with_base(
        OVERRIDE_IPGEO_KEY,
        format!("{}/ipgeo.tsv.gz", mock.base_url),
    );
    for spec in LISTS {
        if spec.urls.len() == 1 {
            overrides = overrides.with_base(
                format!("{OVERRIDE_IPLIST_PREFIX}{}", spec.id),
                format!("{}/list/{}", mock.base_url, spec.id),
            );
        } else {
            for idx in 0..spec.urls.len() {
                overrides = overrides.with_base(
                    format!("{OVERRIDE_IPLIST_PREFIX}{}:{idx}", spec.id),
                    format!("{}/list/{}:{idx}", mock.base_url, spec.id),
                );
            }
        }
    }

    // 1. Mode `off` must skip ALL list/ipgeo downloads while STILL purging 30-day cache.
    let client = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &mock.ca_pem).unwrap();
    let (store, jobs) = open_jobs(
        dir.path(),
        &[("CASHPILOT_IP_CHECKS", "off")],
        client,
        overrides.clone(),
    );
    let now_unix = 2_000_000_000u64;
    let cache_path = dir.path().join("ipq-cache.sqlite");
    {
        let conn = Connection::open(&cache_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE answers (ip TEXT, source TEXT, data TEXT, at REAL, ok INTEGER, fails INTEGER, next_at REAL);
             CREATE TABLE seen (ip TEXT PRIMARY KEY, at REAL);",
        )
        .unwrap();
        let old_ts = (now_unix - 31 * 86_400) as f64;
        conn.execute(
            "INSERT INTO answers VALUES ('198.51.100.1', 'proxycheck', '{}', ?1, 1, 0, ?1)",
            params![old_ts],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO seen VALUES ('198.51.100.1', ?1)",
            params![old_ts],
        )
        .unwrap();
    }

    let out = run_ip_checks_hourly_at(&jobs, now_unix, Some(1)).await;
    assert_eq!(out, Outcome::Success);
    assert_eq!(
        mock.hits.load(Ordering::SeqCst),
        0,
        "mode=off must never download lists or ipgeo"
    );
    {
        let conn = Connection::open(&cache_path).unwrap();
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM answers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            remaining, 0,
            "30-day cache purge must still run in mode=off"
        );
    }

    // 2. Lists must refresh after their own max_age (6h for tor, 24h for others), NOT 30 days.
    let client2 = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &mock.ca_pem).unwrap();
    let (_store2, jobs2) = open_jobs(
        dir.path(),
        &[("CASHPILOT_IP_CHECKS", "local")],
        client2,
        overrides,
    );
    // Run at current wall-clock time so newly created files have mtime ≈ real_now.
    let real_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(
        run_ip_checks_hourly_at(&jobs2, real_now, Some(1)).await,
        Outcome::Success
    );
    let hits_initial = mock.hits.load(Ordering::SeqCst);
    assert!(hits_initial > 0);
    // Check neutral User-Agent (M6) on IP list & ipgeo requests.
    for ua in mock.user_agents.lock().unwrap().iter() {
        assert!(
            !ua.contains("CashPilot"),
            "IP checks must not send CashPilot version in User-Agent, got {ua}"
        );
    }

    // 7 hours later: tor (6h max_age) is due, while 24h lists are NOT due yet.
    let due_at_7h =
        cashpilot_server_jobs::jobs::ip_checks::lists_due(dir.path(), real_now + 7 * 3600);
    assert!(
        due_at_7h.iter().any(|s| s.id == "tor"),
        "tor (6h max_age) must be due after 7h"
    );
    assert!(
        !due_at_7h.iter().any(|s| s.id == "dc"),
        "dc (24h max_age) must not be due after 7h"
    );
    // 25 hours later: all lists (including 24h lists) are due (well before 30 days).
    let due_at_25h =
        cashpilot_server_jobs::jobs::ip_checks::lists_due(dir.path(), real_now + 25 * 3600);
    assert_eq!(
        due_at_25h.len(),
        LISTS.len(),
        "all lists must be due after 25h, not 30 days"
    );
    drop(store);
}

#[tokio::test]
async fn ip_checks_list_validation_min_rows_wide_cidr_https_live_http_raw_count_and_keep_old_ipgeo()
{
    use cashpilot_server_jobs::jobs::ip_checks::{build_ipgeo_from_gzip, build_list_db};

    let dir = tempfile::tempdir().unwrap();
    let dc_spec = LISTS.iter().find(|s| s.id == "dc").unwrap();
    let dc_target = dir.path().join("ipq-dc.sqlite");

    // 1. Too-small list rejected.
    let err =
        build_list_db(dc_spec, &["203.0.113.0/24\n".to_owned()], &dc_target, None).unwrap_err();
    assert!(
        err.contains("fewer than any real list"),
        "too-small list must be rejected, got {err}"
    );
    assert!(!dc_target.exists());

    // 2. Ranges wider than /8 (e.g., 1.0.0.0/7 or 0.0.0.0/1) must be rejected.
    let wide_err = build_list_db(
        dc_spec,
        &["1.0.0.0/7\n0.0.0.0/1\n".to_owned()],
        &dc_target,
        Some(1),
    )
    .unwrap_err();
    assert!(
        wide_err.contains("fewer than any real list") || wide_err.contains("not addresses"),
        "CIDR wider than /8 must be rejected, got {wide_err}"
    );

    // 3. Minor 5: raw row count is used for min_rows and meta.rows even when adjacent ranges collapse.
    let adjacent_list = "203.0.113.0/25\n203.0.113.128/25\n".to_owned();
    let count = build_list_db(dc_spec, &[adjacent_list], &dc_target, Some(2)).unwrap();
    assert_eq!(count, 2, "raw row count must be 2 before range collapsing");
    let conn = Connection::open(&dc_target).unwrap();
    let meta_rows: String = conn
        .query_row("SELECT v FROM meta WHERE k = 'rows'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(meta_rows, "2");
    let stored_nets: i64 = conn
        .query_row("SELECT COUNT(*) FROM nets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored_nets, 1, "adjacent /25 ranges collapse in nets table");

    // 4. Failed ipgeo table build must keep the existing good ipgeo.sqlite untouched.
    let ipgeo_target = dir.path().join("ipgeo.sqlite");
    let mut good_enc = GzEncoder::new(Vec::new(), Compression::default());
    writeln!(good_enc, "1.1.1.0\t1.1.1.255\t13335\tUS\tCloudflare").unwrap();
    let good_gz = good_enc.finish().unwrap();
    assert_eq!(
        build_ipgeo_from_gzip(&good_gz, &ipgeo_target, Some(1)).unwrap(),
        1
    );
    let mut bad_enc = GzEncoder::new(Vec::new(), Compression::default());
    writeln!(bad_enc, "not\ta\tvalid\trow").unwrap();
    let bad_gz = bad_enc.finish().unwrap();
    assert!(build_ipgeo_from_gzip(&bad_gz, &ipgeo_target, Some(1)).is_err());
    assert!(
        ipgeo_target.exists(),
        "failed ipgeo build must keep existing good ipgeo.sqlite"
    );
    let ipgeo_conn = Connection::open(&ipgeo_target).unwrap();
    let org: String = ipgeo_conn
        .query_row(
            "SELECT name FROM ranges WHERE start = ?1",
            [ip_key("1.1.1.0").unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(org, "Cloudflare");

    // 5. HTTPS-only check against a LIVE plain-HTTP server that WOULD answer 200 OK.
    let (http_url, http_hits) =
        spawn_plain_http_mock(b"203.0.113.0/24\n198.51.100.0/24\n".to_vec()).await;
    let http_dir = tempfile::tempdir().unwrap();
    let mut overrides = EndpointOverrides::new();
    for spec in LISTS {
        if spec.urls.len() == 1 {
            overrides = overrides.with_base(
                format!("{OVERRIDE_IPLIST_PREFIX}{}", spec.id),
                format!("{http_url}/{}", spec.id),
            );
        } else {
            for idx in 0..spec.urls.len() {
                overrides = overrides.with_base(
                    format!("{OVERRIDE_IPLIST_PREFIX}{}:{idx}", spec.id),
                    format!("{http_url}/{}:{idx}", spec.id),
                );
            }
        }
    }
    let client = HttpClient::new(Duration::from_secs(5)).unwrap();
    let (_s, jobs) = open_jobs(
        http_dir.path(),
        &[
            ("CASHPILOT_IP_CHECKS", "local"),
            ("CASHPILOT_ACTIVITY_ASN_URL", ""),
        ],
        client,
        overrides,
    );
    let refreshed =
        cashpilot_server_jobs::jobs::ip_checks::refresh_lists_if_due(&jobs, 2_000_000_000, Some(1))
            .await;
    assert_eq!(refreshed, 0, "plain-HTTP list URLs must be refused");
    assert_eq!(
        http_hits.load(Ordering::SeqCst),
        0,
        "client must never even connect to a plain-HTTP list URL"
    );
}

#[tokio::test]
async fn ipgeo_unpacked_size_limit_bounded_line_read_multi_member_gzip_and_shared_lock() {
    use cashpilot_server_jobs::jobs::ip_checks::{
        build_ipgeo_from_gzip, refresh_ipgeo_if_due, shared_ipgeo_lock,
    };

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("ipgeo.sqlite");

    // 1. M2: Single line > 4096 bytes with no newline is rejected cleanly via bounded take(4097).
    let mut overlong_enc = GzEncoder::new(Vec::new(), Compression::default());
    overlong_enc.write_all(&vec![b'A'; 16_384]).unwrap();
    let overlong_gz = overlong_enc.finish().unwrap();
    let err = build_ipgeo_from_gzip(&overlong_gz, &target, Some(1)).unwrap_err();
    assert!(
        err.contains("line longer"),
        "unbounded single line > 4096 bytes must fail cleanly, got {err}"
    );
    assert!(!target.exists());

    // 2. Minor 6: Multi-member gzip reads ALL members, not only the first.
    let mut member1 = GzEncoder::new(Vec::new(), Compression::default());
    writeln!(member1, "1.1.1.0\t1.1.1.255\t13335\tUS\tCloudflare").unwrap();
    let mut combined = member1.finish().unwrap();
    let mut member2 = GzEncoder::new(Vec::new(), Compression::default());
    writeln!(member2, "8.8.8.0\t8.8.8.255\t15169\tUS\tGoogle").unwrap();
    combined.extend_from_slice(&member2.finish().unwrap());
    let rows = build_ipgeo_from_gzip(&combined, &target, Some(2)).unwrap();
    assert_eq!(rows, 2, "MultiGzDecoder must read every gzip member");

    // 3. M7: Unpacked size limit (512 MiB) enforced even on highly compressible gzip bomb.
    let bomb_target = dir.path().join("ipgeo-bomb.sqlite");
    let mut bomb_enc = GzEncoder::new(Vec::new(), Compression::fast());
    // 3200-byte valid-ish comment/bad lines? No, valid rows so we hit 512 MiB unpacked before bad-line cap!
    // Each valid-length row is ~4000 bytes (padded org name, truncated to 64 chars on insert).
    // 512 MiB / 4000 ≈ 134,218 lines (< 3,000,000 row limit, compresses to ~1 MB with gzip!).
    let pad = "X".repeat(3950);
    let mut chunk = Vec::with_capacity(4096 * 64);
    for i in 0u32..64 {
        writeln!(chunk, "10.0.{}.0\t10.0.{}.255\t64512\tUS\t{pad}", i, i).unwrap();
    }
    let chunk_len = chunk.len();
    let mut written = 0usize;
    while written <= 513 * 1024 * 1024 {
        bomb_enc.write_all(&chunk).unwrap();
        written += chunk_len;
    }
    let bomb_gz = bomb_enc.finish().unwrap();
    let bomb_err = build_ipgeo_from_gzip(&bomb_gz, &bomb_target, Some(1)).unwrap_err();
    assert!(
        bomb_err.contains("unpacked size cap"),
        "512 MiB unpacked size cap must be enforced, got {bomb_err}"
    );
    assert!(!bomb_target.exists());

    // 4. M3: Holding shared_ipgeo_lock causes hourly refresh to skip without touching the file.
    let mock = spawn_tls_mock(
        |_m, _p| TlsRouteReply {
            status: StatusCode::OK,
            headers: vec![],
            body: combined.clone(),
        },
        false,
    )
    .await;
    let lock_dir = tempfile::tempdir().unwrap();
    let client = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &mock.ca_pem).unwrap();
    let overrides = EndpointOverrides::new().with_base(
        OVERRIDE_IPGEO_KEY,
        format!("{}/ipgeo.tsv.gz", mock.base_url),
    );
    let (_s, jobs) = open_jobs(lock_dir.path(), &[], client, overrides);
    let held = shared_ipgeo_lock().try_lock_owned().unwrap();
    let res = refresh_ipgeo_if_due(&jobs, 2_000_000_000, Some(1))
        .await
        .unwrap();
    assert_eq!(
        res, None,
        "held shared_ipgeo_lock must skip hourly ipgeo build"
    );
    assert_eq!(mock.hits.load(Ordering::SeqCst), 0);
    drop(held);
}

#[tokio::test]
async fn update_checks_refuse_redirects_send_neutral_ua_handle_android_failure_foreign_next_page_page2_failure_and_prereleases()
 {
    // 1. M1: Redirect to a second host (plain HTTP or HTTPS) must be refused on ALL THREE update jobs.
    let (evil_http_url, evil_hits) =
        spawn_plain_http_mock(br#"{"tag_name":"v9.9.9"}"#.to_vec()).await;
    let evil_for_handler = evil_http_url.clone();
    let redir_mock = spawn_tls_mock(
        move |_m, _p| TlsRouteReply {
            status: StatusCode::FOUND,
            headers: vec![("Location".into(), format!("{evil_for_handler}/evil"))],
            body: Vec::new(),
        },
        false,
    )
    .await;
    let dir1 = tempfile::tempdir().unwrap();
    let client1 =
        HttpClient::with_extra_pem_ca(Duration::from_secs(5), &redir_mock.ca_pem).unwrap();
    let overrides1 = EndpointOverrides::new()
        .with_base(
            OVERRIDE_LATEST_KEY,
            format!("{}/latest", redir_mock.base_url),
        )
        .with_base(
            OVERRIDE_ANDROID_KEY,
            format!("{}/android", redir_mock.base_url),
        )
        .with_base(
            OVERRIDE_SECURITY_KEY,
            format!("{}/releases", redir_mock.base_url),
        );
    let (_s1, jobs1) = open_jobs(dir1.path(), &[], client1, overrides1);

    assert_eq!(run_update_check(&jobs1).await, Outcome::Failed);
    assert_eq!(run_update_check_android(&jobs1).await, Outcome::Failed);
    assert_eq!(run_update_check_security(&jobs1).await, Outcome::Failed);
    assert_eq!(
        evil_hits.load(Ordering::SeqCst),
        0,
        "redirect target must NEVER be contacted by any update check"
    );
    assert_eq!(jobs1.updates.latest_tag(), None);
    assert_eq!(jobs1.updates.android_tag(), None);
    assert_eq!(jobs1.updates.security_tags(), None);
    // M6: Verify neutral User-Agent on all three update checks.
    for ua in redir_mock.user_agents.lock().unwrap().iter() {
        assert!(
            !ua.contains("CashPilot"),
            "update checks must not send CashPilot version in User-Agent, got {ua}"
        );
    }

    // 2. UpdateCheckAndroid failure (500) must return Outcome::Failed.
    let fail_mock = spawn_tls_mock(
        |_m, _p| TlsRouteReply {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            headers: vec![],
            body: Vec::new(),
        },
        false,
    )
    .await;
    let dir2 = tempfile::tempdir().unwrap();
    let client2 = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &fail_mock.ca_pem).unwrap();
    let overrides2 = EndpointOverrides::new().with_base(
        OVERRIDE_ANDROID_KEY,
        format!("{}/android", fail_mock.base_url),
    );
    let (_s2, jobs2) = open_jobs(dir2.path(), &[], client2, overrides2);
    assert_eq!(
        run_update_check_android(&jobs2).await,
        Outcome::Failed,
        "UpdateCheckAndroid HTTP 500 must return Outcome::Failed"
    );

    // 3. UpdateCheckSecurity: foreign next-page link IS reached (page 1 does NOT reach running version)
    // and must NOT be followed; pre-releases are skipped; page-2 failure returns Outcome::Failed and keeps cache.
    let (foreign_url, foreign_hits) = spawn_plain_http_mock(
        json!([{"tag_name": "v4.9.9", "draft": false, "prerelease": false, "body": "### Security\nEvil"}])
            .to_string()
            .into_bytes(),
    )
    .await;
    let foreign_for_mock = foreign_url.clone();
    let sec_mock = spawn_tls_mock(
        move |_m, path| {
            if path == "/sec-foreign" {
                // Running version is 4.0.0; page 1 only has v4.5.0 (prerelease) and v4.4.0 (plain),
                // so pagination DOES want to follow rel="next", which points to a foreign host!
                TlsRouteReply {
                    status: StatusCode::OK,
                    headers: vec![(
                        "Link".into(),
                        format!("<{foreign_for_mock}/page2>; rel=\"next\""),
                    )],
                    body: json!([
                        {"tag_name": "v4.5.0", "draft": false, "prerelease": true, "body": "### Security\nPre-release must be ignored"},
                        {"tag_name": "v4.4.0", "draft": false, "prerelease": false, "body": "### Security\nReal fix"}
                    ])
                    .to_string()
                    .into_bytes(),
                }
            } else if path == "/sec-page2-fail" {
                TlsRouteReply {
                    status: StatusCode::OK,
                    headers: vec![("Link".into(), "<https://localhost/sec-page2-500>; rel=\"next\"".into())],
                    body: json!([
                        {"tag_name": "v4.6.0", "draft": false, "prerelease": false, "body": "### Security\nPage 1"}
                    ])
                    .to_string()
                    .into_bytes(),
                }
            } else {
                TlsRouteReply {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    headers: vec![],
                    body: Vec::new(),
                }
            }
        },
        false,
    )
    .await;

    let dir3 = tempfile::tempdir().unwrap();
    let client3 = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &sec_mock.ca_pem).unwrap();
    let overrides3 = EndpointOverrides::new().with_base(
        OVERRIDE_SECURITY_KEY,
        format!("{}/sec-foreign", sec_mock.base_url),
    );
    let (_s3, jobs3) = open_jobs(
        dir3.path(),
        &[("CASHPILOT_VERSION", "4.0.0")],
        client3,
        overrides3,
    );
    assert_eq!(run_update_check_security(&jobs3).await, Outcome::Success);
    assert_eq!(
        foreign_hits.load(Ordering::SeqCst),
        0,
        "foreign Link rel=next host must NEVER be followed even when reached"
    );
    assert_eq!(
        jobs3.updates.security_tags(),
        Some(vec!["v4.4.0".to_owned()]),
        "prerelease v4.5.0 must be skipped, real v4.4.0 kept"
    );

    // Page-2 failure must return Outcome::Failed and preserve existing cached security tags.
    let sec_page2_port = sec_mock.base_url.rsplit(':').next().unwrap().to_owned();
    let sec_mock_p2 = spawn_tls_mock(
        move |_m, path| {
            if path == "/p1" {
                TlsRouteReply {
                    status: StatusCode::OK,
                    headers: vec![(
                        "Link".into(),
                        format!("<https://localhost:{sec_page2_port}/p2-fail>; rel=\"next\""),
                    )],
                    body: json!([
                        {"tag_name": "v4.6.0", "draft": false, "prerelease": false, "body": "### Security\nPage 1"}
                    ])
                    .to_string()
                    .into_bytes(),
                }
            } else {
                TlsRouteReply {
                    status: StatusCode::BAD_GATEWAY,
                    headers: vec![],
                    body: Vec::new(),
                }
            }
        },
        false,
    )
    .await;
    let dir4 = tempfile::tempdir().unwrap();
    let mut combined_ca = sec_mock_p2.ca_pem.clone();
    combined_ca.push(b'\n');
    combined_ca.extend_from_slice(&sec_mock.ca_pem);
    let client4 = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &combined_ca).unwrap();
    let overrides4 = EndpointOverrides::new().with_base(
        OVERRIDE_SECURITY_KEY,
        format!("{}/p1", sec_mock_p2.base_url),
    );
    let (_s4, jobs4) = open_jobs(
        dir4.path(),
        &[("CASHPILOT_VERSION", "4.0.0")],
        client4,
        overrides4,
    );
    jobs4.updates.set_security_tags(vec!["v4.1.0".into()]);
    assert_eq!(
        run_update_check_security(&jobs4).await,
        Outcome::Failed,
        "failure on page 2 must return Outcome::Failed"
    );
    assert_eq!(
        jobs4.updates.security_tags(),
        Some(vec!["v4.1.0".into()]),
        "failure on page 2 must preserve prior cached security tags"
    );

    // 4. Minor 3: Pre-release running version (4.0.0-rc1) with v4.1.0 published -> known: true, behind: true.
    let status = {
        let u = cashpilot_server_jobs::UpdateCheckState::new(true);
        u.set_latest_tag("v4.1.0".into());
        u.status_json("4.0.0-rc1")
    };
    assert_eq!(status["known"], json!(true));
    assert_eq!(status["behind"], json!(true));
}

#[tokio::test]
async fn activity_hourly_thresholds_phone_exclusion_opt_in_spanish_text_and_bell_rules() {
    let dir = tempfile::tempdir().unwrap();
    let client = HttpClient::new(Duration::from_secs(5)).unwrap();
    let (store, jobs) = open_jobs(
        dir.path(),
        &[("CASHPILOT_ACTIVITY_ASN_URL", "")],
        client,
        EndpointOverrides::new(),
    );
    let jobs = jobs.with_notify(NotifyConfig::default());
    let now: DateTime<Utc> = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    let now_ts = now.timestamp();

    // Insert 4 workers:
    // w1 (opted-in Linux): only 1 hour of history (< 72h) -> NO spike
    // w2 (opted-in Android phone): 80h of history + huge spike -> excluded (phones never get spike alerts)
    // w3 (opted-in Linux): 80h of history, 12x median bytes (120 MB) < 1 GiB floor -> NO spike
    // w4 (opted-in Linux): 80h of history, 2x median (4 GiB vs 2 GiB) < 10x ratio -> NO spike
    // w5 (NOT opted-in Linux): 80h of history + huge spike -> NO spike
    // w6 (opted-in Linux): 80h of history + 15x median + > 1 GiB -> SPIKE in Spanish!
    let seed_worker = |name: &str, cid: &str, info: serde_json::Value| -> i64 {
        store
            .with_connection(|conn| -> rusqlite::Result<i64> {
                conn.execute(
                    "INSERT INTO workers (name, url, client_id, status, system_info) VALUES (?1, '', ?2, 'online', ?3)",
                    params![name, cid, info.to_string()],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .unwrap()
    };

    let w_short = seed_worker("short-hist", "cid-short", json!({"os": "Linux"}));
    let w_phone = seed_worker(
        "pixel-phone",
        "cid-phone",
        json!({"os": "Android", "device_type": "android"}),
    );
    let w_floor = seed_worker("below-floor", "cid-floor", json!({"os": "Linux"}));
    let w_ratio = seed_worker("below-ratio", "cid-ratio", json!({"os": "Linux"}));
    let w_optout = seed_worker("opt-out-box", "cid-optout", json!({"os": "Linux"}));
    let w_spike = seed_worker("spike-es-box", "cid-spike", json!({"os": "Linux"}));

    store
        .set_config(
            "activity_workers",
            &json!([
                "cid-short",
                "cid-phone",
                "cid-floor",
                "cid-ratio",
                "cid-spike"
            ])
            .to_string(),
        )
        .unwrap();
    store.set_config("locale", "es").unwrap();

    let seed_hourly = |wid: i64, hours: i64, base_bytes: i64, last_bytes: i64| {
        store
            .with_connection(|conn| -> rusqlite::Result<()> {
                for h in 2..=hours {
                    conn.execute(
                        "INSERT INTO activity_hourly (worker_id, service, hour, bytes_in, bytes_out, opens, exits) VALUES (?1, 'honeygain', ?2, ?3, 0, 10, 1)",
                        params![wid, now_ts - h * 3600, base_bytes],
                    )?;
                }
                conn.execute(
                    "INSERT INTO activity_hourly (worker_id, service, hour, bytes_in, bytes_out, opens, exits) VALUES (?1, 'honeygain', ?2, ?3, 0, 10, 1)",
                    params![wid, now_ts - 3600, last_bytes],
                )?;
                Ok(())
            })
            .unwrap();
    };

    // w_short: only 1 baseline hour (< 72)
    seed_hourly(w_short, 2, 100_000_000, 5_000_000_000);
    // w_phone: 80 hours + huge 15x > 1 GiB spike (must be excluded because phone)
    seed_hourly(w_phone, 80, 100_000_000, 5_000_000_000);
    // w_floor: 80 hours + 12x median (120 MB) < 1 GiB floor
    seed_hourly(w_floor, 80, 10_000_000, 120_000_000);
    // w_ratio: 80 hours + 2x median (4 GiB vs 2 GiB) < 10x ratio
    seed_hourly(w_ratio, 80, 2_000_000_000, 4_000_000_000);
    // w_optout: 80 hours + huge spike, not opted in
    seed_hourly(w_optout, 80, 100_000_000, 5_000_000_000);
    // w_spike: 80 hours + 50x median (5 GiB vs 100 MB) >= 1 GiB floor
    seed_hourly(w_spike, 80, 100_000_000, 5_000_000_000);

    let out = run_activity_hourly_at(&jobs, now).await;
    assert_eq!(out, Outcome::Success);

    let alerts: Vec<(String, String)> = store
        .with_connection(|conn| -> rusqlite::Result<Vec<(String, String)>> {
            let mut stmt = conn.prepare(
                "SELECT subject, message FROM alerts WHERE kind = 'activity_spike' ORDER BY id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect()
        })
        .unwrap();
    assert_eq!(
        alerts.len(),
        1,
        "only the opted-in non-phone worker meeting >=72h, >=10x, >=1GiB must alert; got {alerts:?}"
    );
    assert_eq!(alerts[0].0, format!("{w_spike}:honeygain"));
    // Assert actual Spanish phrase from locale/es.json (not merely absence of English).
    assert!(
        alerts[0].1.contains("en la última hora") || alerts[0].1.contains("habitual"),
        "expected Spanish spike text, got: {}",
        alerts[0].1
    );

    // 2. When NO worker is opted in, ActivityHourly must skip spike detection and ipgeo refresh.
    let dir_no_opt = tempfile::tempdir().unwrap();
    let ipgeo_mock = spawn_tls_mock(
        |_m, _p| TlsRouteReply {
            status: StatusCode::OK,
            headers: vec![],
            body: Vec::new(),
        },
        false,
    )
    .await;
    let client_no_opt =
        HttpClient::with_extra_pem_ca(Duration::from_secs(5), &ipgeo_mock.ca_pem).unwrap();
    let overrides_no_opt = EndpointOverrides::new().with_base(
        OVERRIDE_IPGEO_KEY,
        format!("{}/ipgeo.tsv.gz", ipgeo_mock.base_url),
    );
    let (_s_no, jobs_no) = open_jobs(dir_no_opt.path(), &[], client_no_opt, overrides_no_opt);
    assert_eq!(
        run_activity_hourly_at(&jobs_no, now).await,
        Outcome::Success
    );
    assert_eq!(
        ipgeo_mock.hits.load(Ordering::SeqCst),
        0,
        "ActivityHourly must skip ipgeo refresh when no worker is opted in"
    );

    // 3. RefreshActivityBell rules: keeps 24h (drops 30h old, NOT 48h), dedupes per subject (newest only),
    // and StartupStep::RefreshActivityBell populates the bell.
    let bell_dir = tempfile::tempdir().unwrap();
    let bell_client = HttpClient::new(Duration::from_secs(5)).unwrap();
    let (bell_store, bell_jobs) =
        open_jobs(bell_dir.path(), &[], bell_client, EndpointOverrides::new());
    let old_30h = (now - chrono::Duration::hours(30)).to_rfc3339();
    let recent_2h = (now - chrono::Duration::hours(2)).to_rfc3339();
    let recent_1h = (now - chrono::Duration::hours(1)).to_rfc3339();
    bell_store
        .with_connection(|conn| -> rusqlite::Result<()> {
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, status, created_at) VALUES ('activity_spike', '1:old', 'too old 30h', 'open', ?1)",
                params![old_30h],
            )?;
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, status, created_at) VALUES ('activity_spike', '1:dup', 'older message', 'open', ?1)",
                params![recent_2h],
            )?;
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, status, created_at) VALUES ('activity_spike', '1:dup', 'newest message', 'open', ?1)",
                params![recent_1h],
            )?;
            Ok(())
        })
        .unwrap();

    refresh_activity_bell(&bell_jobs, now);
    let entries = bell_jobs.activity_bell.snapshot();
    assert_eq!(
        entries.len(),
        1,
        "bell must drop 30h-old alerts and dedupe per subject; got {entries:?}"
    );
    assert_eq!(entries[0].subject, "1:dup");
    assert_eq!(entries[0].error, "newest message");

    // Also verify StartupStep::RefreshActivityBell runs and populates the bell with a live recent alert.
    bell_jobs.activity_bell.set(Vec::new());
    let live_now = Utc::now().to_rfc3339();
    bell_store
        .with_connection(|conn| -> rusqlite::Result<()> {
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, status, created_at) VALUES ('activity_spike', '2:live', 'live startup alert', 'open', ?1)",
                params![live_now],
            )?;
            Ok(())
        })
        .unwrap();
    bell_jobs
        .run_step(StartupStep::RefreshActivityBell)
        .await
        .unwrap();
    let startup_entries = bell_jobs.activity_bell.snapshot();
    assert!(
        startup_entries
            .iter()
            .any(|e| e.subject == "2:live" && e.error == "live startup alert"),
        "StartupStep::RefreshActivityBell must populate activity_bell"
    );
}
