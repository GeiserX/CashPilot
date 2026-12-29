//! A CashPilot server of its own, with the real routes, for tests of what both sides show.
#![allow(dead_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use cashpilot_config::secrets::Secret;
use cashpilot_pricing::Rates;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy};
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

/// A secret of this run, with a name that says what it is for.
pub fn secret(name: &str) -> String {
    format!("{name}-{}", "x".repeat(32))
}

pub struct Server {
    pub store: Arc<ServerStore>,
    app: Router,
    session: String,
    _dir: TempDir,
}

impl Server {
    pub fn started(now: Option<DateTime<Utc>>, fiat: &[(&str, f64)]) -> Self {
        let dir = TempDir::new().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let store = Arc::new(store);
        store.with_connection(|c| {
            let owner =
                "INSERT INTO users (username, password, role) VALUES ('owner', '-', 'owner')";
            c.execute(owner, []).unwrap();
        });
        let fiat = fiat.iter().map(|(unit, rate)| ((*unit).to_owned(), *rate));
        let routers = build_routers(ServerRouterConfig {
            store: Arc::clone(&store),
            secret_key: Secret::new(secret("sign")),
            bearer: BearerKeys {
                readonly: None,
                admin: None,
                fleet: Some(Secret::new(secret("fleet"))),
                metrics: None,
            },
            session_epoch: 0.0,
            secure_cookie: SecureCookiePolicy::Never,
            base_path_proxies: Vec::new(),
            metrics_enabled: false,
            fleet_tls_enabled: false,
            collect_interval_minutes: 60,
            trusted_proxy: false,
            scheduler: None,
            fixed_now: now,
            rates: Some(LiveRates::from_rates(Rates {
                fiat: fiat.collect(),
                ..Rates::default()
            })),
        })
        .unwrap();
        let session = routers.auth.sessions.create_token(1, "owner", Role::Owner);
        Self {
            store,
            app: routers.ui,
            session: format!("cashpilot_session={session}"),
            _dir: dir,
        }
    }

    async fn answer(&self, request: Request<Body>) -> (StatusCode, Value) {
        let answer = self.app.clone().oneshot(request).await.unwrap();
        let status = answer.status();
        let body = to_bytes(answer.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    /// What the owner sees.
    pub async fn get(&self, uri: &str) -> Value {
        let request = Request::get(uri).header(header::COOKIE, &self.session);
        let answer = self.answer(request.body(Body::empty()).unwrap()).await;
        assert_eq!(answer.0, StatusCode::OK, "{uri}");
        answer.1
    }

    /// What a joined computer sends.
    pub async fn post(&self, uri: &str, key: &str, sent: Value) -> Value {
        let answer = self.try_post(uri, key, sent).await;
        assert_eq!(answer.0, StatusCode::OK, "{uri}");
        answer.1
    }

    /// The same, for what the server may refuse.
    pub async fn try_post(&self, uri: &str, key: &str, sent: Value) -> (StatusCode, Value) {
        let request = Request::post(uri)
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(sent.to_string()))
            .unwrap();
        self.answer(request).await
    }
}
