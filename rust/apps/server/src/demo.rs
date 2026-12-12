//! One immutable synthetic snapshot shared by both disposable endpoints.
use axum::{Json, Router, body::Bytes, http::StatusCode, response::Html, routing::get};
use cashpilot_dashboard::Dashboard;
use serde_json::json;

pub(super) const PAGE: &str = "/_demo";
pub(super) const DATA: &str = "/_demo/dashboard.json";

pub(super) async fn routes() -> Router {
    // Complete the native replay and SSR before serving any requests.
    tokio::task::spawn_blocking(|| from_dashboard(cashpilot_demo::server_dashboard()))
        .await
        .unwrap_or_else(|_| unavailable())
}

fn from_dashboard(result: Result<Dashboard, &'static str>) -> Router {
    let Ok(data) = result else {
        return unavailable();
    };
    let html = Bytes::from(cashpilot_web::render_dashboard(&data));
    Router::new()
        .route(PAGE, get(move || async move { Html(html) }))
        .route(DATA, get(move || async move { Json(data) }))
}

fn unavailable() -> Router {
    let handler = get(|| async {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"status": "unavailable"})),
        )
    });
    Router::new()
        .route(PAGE, handler.clone())
        .route(DATA, handler)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        extract::ConnectInfo,
        http::{Request, header},
        response::Response,
    };
    use cashpilot_health::Server;
    use std::{net::SocketAddr, time::Duration};
    use tower::ServiceExt;

    fn health() -> Router {
        cashpilot_health::routes(|| async {
            let server = Server {
                scheduler_running: true,
                collection_interval_minutes: 60_u32.try_into().unwrap(),
                collection_age_ms: 0,
                database_readable: true,
            };
            Some((server, Duration::ZERO))
        })
    }

    async fn get(app: &Router, path: &str) -> Response {
        let request = Request::get(path).body(Body::empty()).unwrap();
        app.clone().oneshot(request).await.unwrap()
    }

    async fn body(response: Response) -> Bytes {
        to_bytes(response.into_body(), 1024 * 1024).await.unwrap()
    }

    #[tokio::test]
    async fn serves_one_dashboard_as_json_and_html() {
        let wrap = crate::configure("", false).await;
        let app = wrap(health());
        assert_eq!(get(&app, "/api/health").await.status(), StatusCode::OK);
        assert_eq!(get(&app, "/").await.status(), StatusCode::NOT_FOUND);

        let json = get(&app, "/_demo/dashboard.json").await;
        assert_eq!(json.status(), StatusCode::OK);
        assert_eq!(json.headers()[header::CONTENT_TYPE], "application/json");
        let data: Dashboard = serde_json::from_slice(&body(json).await).unwrap();
        assert_eq!(
            data.summary.as_ref().unwrap().valuation(),
            cashpilot_dashboard::Valuation::Priced(6.25)
        );
        let rows: Vec<_> = data
            .services
            .iter()
            .map(|row| (row.name.as_str(), row.balance, row.currency.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("Repocket", Some(6.25), Some("USD")),
                ("Grass", Some(420.0), Some("GRASS")),
                ("PacketStream", None, None),
            ]
        );

        let page = get(&app, "/_demo").await;
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(
            page.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        let bytes = body(page).await;
        let html = std::str::from_utf8(&bytes).unwrap();
        assert!(html.starts_with("<!doctype html>"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("Incomplete"));
        for (name, reading) in [
            ("Repocket", "6.25 USD"),
            ("Grass", "420.00 GRASS"),
            ("PacketStream", "—"),
        ] {
            assert!(
                html.split("</tr>")
                    .any(|row| row.contains(name) && row.contains(reading)),
                "{name}"
            );
        }
        for path in [PAGE, DATA] {
            let post = Request::post(path).body(Body::empty()).unwrap();
            assert_eq!(
                app.clone().oneshot(post).await.unwrap().status(),
                StatusCode::METHOD_NOT_ALLOWED
            );
        }
    }

    #[tokio::test]
    async fn honors_trusted_prefix_without_stripping_demo_routes() {
        let wrap = crate::configure("127.0.0.1", false).await;
        let app = wrap(health());
        for path in [PAGE, DATA] {
            for (prefix, uri, frame) in [
                ("/local", format!("/local{path}"), "SAMEORIGIN"),
                ("/local", path.to_owned(), "SAMEORIGIN"),
                (PAGE, path.to_owned(), "DENY"),
            ] {
                let request = Request::get(uri)
                    .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1234))))
                    .header("x-forwarded-prefix", prefix)
                    .body(Body::empty())
                    .unwrap();
                let response = app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(response.headers()[header::X_FRAME_OPTIONS], frame);
            }
            assert_eq!(
                get(&app, &format!("/local{path}")).await.status(),
                StatusCode::NOT_FOUND
            );
        }
    }

    #[tokio::test]
    async fn failure_keeps_health_and_hides_internal_details() {
        let app = health().merge(from_dashboard(Err("internal fixture error")));
        assert_eq!(get(&app, "/api/health").await.status(), StatusCode::OK);
        for path in [PAGE, DATA] {
            let response = get(&app, path).await;
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let value: serde_json::Value = serde_json::from_slice(&body(response).await).unwrap();
            assert_eq!(value, json!({"status":"unavailable"}));
        }
    }
}
