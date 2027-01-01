//! Live collectors for the HeroMiners pools (`app/collectors/herominers.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, hero_address, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

/// One HeroMiners pool. Every pool answers the same API on its own host.
pub struct Pool {
    slug: &'static str,
    base: &'static str,
    currency: &'static str,
}

pub const KASPA: Pool = Pool {
    slug: "herominers-kas",
    base: "https://kaspa.herominers.com",
    currency: "KAS",
};

pub const PEARL: Pool = Pool {
    slug: "herominers-prl",
    base: "https://pearl.herominers.com",
    currency: "PRL",
};

pub const QUANTUS: Pool = Pool {
    slug: "herominers-quantus",
    base: "https://quantus.herominers.com",
    currency: "QTC",
};

pub async fn collect(
    pool: &Pool,
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let address = kwargs.get("address").map(|s| s.trim()).unwrap_or_default();
    // The pool is asked only about an address it can know.
    if !hero_address(pool.slug, address) {
        return Output::with_error(
            ErrorKind::Auth,
            format!(
                "Enter the full {} payout address your miner uses on HeroMiners.",
                pool.currency
            ),
        );
    }
    let base = overrides.resolve(pool.slug, pool.base);
    let encoded: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("address", address)
        .append_pair("recentBlocksAmount", "0")
        .append_pair("longpoll", "false")
        .finish();
    let url = format!("{base}/api/stats_address?{encoded}");
    let resp = match client.get_with_retry(&url, &[], None, false).await {
        Ok(r) => r,
        Err(e) => return e.into_output("HeroMiners request failed"),
    };
    let input = Input::new(
        json!({"address": address}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse(pool.slug, input).unwrap_or_else(Output::unclassified)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{collect_one, fully_configured_slugs};
    use axum::{Json, Router, http::Uri, routing::get};
    use serde_json::Value;
    use std::sync::{Arc, Mutex};
    use tokio::{net::TcpListener, sync::mpsc};

    // Only the loopback listener sees these fixture addresses. Capture requests
    // so a refused wallet cannot silently reach the pool or turn into zero.
    #[tokio::test]
    async fn herominers_unpaid_balances_and_missing_addresses() {
        for (pool, host, address) in [
            (
                PEARL,
                "https://pearl.herominers.com",
                "prl1ppcpm8s8f78yt90tupdfhmtmefncaru4sl07qp8d5c5wwehe82yjqg9v5gu",
            ),
            (
                QUANTUS,
                "https://quantus.herominers.com",
                "qzjmcQVrYPcP4dUSCJuB7ASpoMbTqnphm2a9VwTbi45v1A3i6",
            ),
        ] {
            let slug = pool.slug;
            assert_eq!(pool.base, host, "{slug}");
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("../../../tests/fixtures/collectors/{slug}.json"));
            let fixture: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let now = fixture["sample"]["stats"]["lastShare"]
                .as_str()
                .unwrap()
                .parse::<i64>()
                .unwrap()
                + 60;
            let sample = Arc::new(Mutex::new(Some(fixture["sample"].clone())));
            let (tx, mut rx) = mpsc::unbounded_channel();
            let route = get(move |uri: Uri| {
                let tx = tx.clone();
                let sample = sample.clone();
                async move {
                    let query =
                        url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                            .into_owned()
                            .collect::<BTreeMap<_, _>>();
                    tx.send(query).unwrap();
                    Json(
                        sample
                            .lock()
                            .unwrap()
                            .take()
                            .unwrap_or_else(|| json!({"error":"Not found"})),
                    )
                }
            });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let app = Router::new().route("/api/stats_address", route);
                axum::serve(listener, app).await.unwrap()
            });
            let overrides = EndpointOverrides::new().with_base(slug, base);
            let client = HttpClient::default();
            let config = |addr: String| BTreeMap::from([(format!("{slug}_address"), addr)]);
            let settings = config(format!(" {address} "));
            assert!(fully_configured_slugs(&settings).contains(slug));
            let read = async |cfg| {
                collect_one(
                    slug,
                    &cfg,
                    Context::default(),
                    Some(now),
                    &client,
                    &overrides,
                )
                .await
            };
            let out = read(settings).await;
            assert_eq!(out.balance, fixture["parsed"].as_f64(), "{slug}");
            assert_eq!(
                out.currency.as_deref(),
                fixture["currency"].as_str(),
                "{slug}"
            );
            assert!(!out.warning && out.error.is_empty(), "{slug}");
            assert_eq!(
                rx.try_recv().unwrap(),
                BTreeMap::from([
                    ("address".into(), address.to_owned()),
                    ("recentBlocksAmount".into(), "0".into()),
                    ("longpoll".into(), "false".into()),
                ]),
                "{slug}"
            );
            for bad in [
                format!("{address}.rig"),
                format!("{address}&longpoll=true"),
                address[..address.len() - 1].to_owned(),
            ] {
                assert_eq!(
                    read(config(bad)).await.error_kind,
                    Some(ErrorKind::Auth),
                    "{slug}"
                );
                assert!(rx.try_recv().is_err(), "{slug}");
            }
            let unknown = read(config(address.into())).await;
            server.abort();
            assert!(
                unknown.balance.is_none()
                    && unknown.error_kind.is_none()
                    && unknown.error.contains("no record of this address"),
                "{slug}"
            );
        }
    }
}
