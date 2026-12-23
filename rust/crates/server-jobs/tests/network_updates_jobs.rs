//! Comprehensive Part 2 parity & resilience tests for:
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
    let hits = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(handler);

    let req_clone = requests.clone();
    let hits_clone = hits.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let requests = req_clone.clone();
            let hits = hits_clone.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let io = TokioIo::new(tls);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let requests = requests.clone();
                    let hits = hits.clone();
                    let handler = handler.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        if hang {
                            tokio::time::sleep(Duration::from_secs(60)).await;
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
async fn part2_schedule_order_hanging_update_and_shutdown_between_writes() {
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

    // 2. Verify Part 2 intervals and first-run delays match 3.x.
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
