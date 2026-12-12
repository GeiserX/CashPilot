//! One immutable synthetic snapshot shared by both disposable endpoints.
use std::{borrow::Cow, collections::HashMap, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use cashpilot_dashboard::Dashboard;
use cashpilot_i18n::{COOKIE, LANGUAGES, resolve};
use serde_json::json;
use tokio::sync::OnceCell;

pub(super) const PAGE: &str = "/_demo";
pub(super) const DATA: &str = "/_demo/dashboard.json";

pub(super) async fn routes() -> Router {
    // Replay SQLite once. Render each requested locale lazily on the blocking pool.
    tokio::task::spawn_blocking(|| from_dashboard(cashpilot_demo::server_dashboard()))
        .await
        .unwrap_or_else(|_| unavailable())
}

fn from_dashboard(result: Result<Dashboard, &'static str>) -> Router {
    let Ok(data) = result else {
        return unavailable();
    };
    Arc::new(Demo::new(data)).router()
}

struct Demo {
    data: Dashboard,
    pages: HashMap<&'static str, OnceCell<Bytes>>,
}

impl Demo {
    fn new(data: Dashboard) -> Self {
        // Only canonical picker codes get slots, regardless of the raw request headers.
        let pages = HashMap::from(LANGUAGES.map(|(code, _)| (code, OnceCell::new())));
        Self { data, pages }
    }

    fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route(PAGE, get(page))
            .route(DATA, get(dashboard_json))
            .with_state(self)
    }
}

async fn dashboard_json(State(demo): State<Arc<Demo>>) -> Response {
    Json(&demo.data).into_response()
}

fn locale(headers: &HeaderMap) -> &'static str {
    // Match Python's LocaleMiddleware: the last field and last cp-lang win.
    // ASGI decodes the field as Latin-1. A non-ASCII byte in an unrelated
    // cookie must not discard a later valid language preference.
    let last = |name| {
        let value = headers.get_all(name).into_iter().next_back()?;
        Some(match value.to_str() {
            Ok(text) => Cow::Borrowed(text),
            Err(_) => Cow::Owned(value.as_bytes().iter().copied().map(char::from).collect()),
        })
    };
    let cookies = last(header::COOKIE);
    let cookie = cookies.as_deref().and_then(|cookies| {
        cookies.split(';').rev().find_map(|part| {
            let part = part.trim();
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            (name == COOKIE).then(|| value.trim())
        })
    });
    resolve(None, cookie, last(header::ACCEPT_LANGUAGE).as_deref())
}

async fn page(State(demo): State<Arc<Demo>>, headers: HeaderMap) -> Response {
    let language = locale(&headers);
    let html = demo.pages[language]
        .get_or_try_init(|| {
            let demo = Arc::clone(&demo);
            tokio::task::spawn_blocking(move || {
                Bytes::from(cashpilot_web::render_dashboard_localized(
                    &demo.data, language,
                ))
            })
        })
        .await;
    match html {
        Ok(bytes) => (
            [
                (header::CONTENT_LANGUAGE, language),
                (header::VARY, "Cookie, Accept-Language"),
            ],
            Html(bytes.clone()),
        )
            .into_response(),
        Err(_) => unavailable_response().await,
    }
}

async fn unavailable_response() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"status": "unavailable"})),
    )
        .into_response()
}

fn unavailable() -> Router {
    let handler = get(unavailable_response);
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
        http::Request,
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
        let bytes = body(json).await;
        let localized = with_language(&app, DATA, "cp-lang=ar", "es").await;
        assert_eq!(localized.status(), StatusCode::OK);
        assert!(!localized.headers().contains_key(header::CONTENT_LANGUAGE));
        assert!(!localized.headers().contains_key(header::VARY));
        assert_eq!(body(localized).await, bytes);
        let data: Dashboard = serde_json::from_slice(&bytes).unwrap();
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
        assert_eq!(page.headers()[header::CONTENT_LANGUAGE], "en");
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

    async fn with_language(app: &Router, path: &str, cookie: &str, accept: &str) -> Response {
        let request = Request::get(path)
            .header(header::COOKIE, cookie)
            .header(header::ACCEPT_LANGUAGE, accept)
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap()
    }

    #[test]
    fn last_field_wins_even_with_unrelated_latin1_bytes() {
        let mut headers = HeaderMap::new();
        headers.append(header::COOKIE, "cp-lang=es".parse().unwrap());
        headers.append(
            header::COOKIE,
            axum::http::HeaderValue::from_bytes(b"theme=caf\xe9; cp-lang=ar").unwrap(),
        );
        headers.append(header::ACCEPT_LANGUAGE, "en".parse().unwrap());
        headers.append(header::ACCEPT_LANGUAGE, "fr".parse().unwrap());
        assert_eq!(locale(&headers), "ar");
        headers.remove(header::COOKIE);
        assert_eq!(locale(&headers), "fr");
    }

    #[tokio::test]
    async fn negotiates_the_document_language_and_direction() {
        let app = from_dashboard(Ok(Dashboard::default()));
        for (cookie, accept, language, direction) in [
            ("theme=dark; cp-lang=es; cp-lang=ar; x=1", "fr", "ar", "rtl"),
            ("cp-lang=pt-BR", "ar", "pt-BR", "ltr"),
            (
                "cp-lang=es-MX",
                "ar;q=0, de;q=0.3, fr-CA;q=0.9",
                "fr",
                "ltr",
            ),
            ("other-cp-lang=fr", "pt-PT;q=0.8, en;q=0.2", "pt-BR", "ltr"),
            ("cp-lang=unknown", "xx, ar;q=0, *", "en", "ltr"),
        ] {
            let response = with_language(&app, PAGE, cookie, accept).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_LANGUAGE], language);
            assert_eq!(response.headers()[header::VARY], "Cookie, Accept-Language");
            let bytes = body(response).await;
            let html = std::str::from_utf8(&bytes).unwrap();
            let root = html
                .split_once("<html ")
                .unwrap()
                .1
                .split_once('>')
                .unwrap()
                .0;
            assert!(root.contains(&format!(r#"lang="{language}""#)));
            assert!(root.contains(&format!(r#"dir="{direction}""#)));
        }
    }

    #[tokio::test]
    async fn concurrent_languages_keep_their_own_formatted_balances() {
        let app = routes().await;
        let (english, spanish) = tokio::join!(
            with_language(&app, PAGE, "cp-lang=en", "es"),
            with_language(&app, PAGE, "cp-lang=es", "en"),
        );
        let english = body(english).await;
        let spanish = body(spanish).await;
        for (bytes, expected, other) in [
            (&english, "6.25 USD", "6,25 USD"),
            (&spanish, "6,25 USD", "6.25 USD"),
        ] {
            let page = std::str::from_utf8(bytes).unwrap();
            assert!(page.contains(expected));
            assert!(!page.contains(other));
        }
        let revisit = with_language(&app, PAGE, "", "es-MX").await;
        assert_eq!(body(revisit).await, spanish);
        assert_eq!(body(get(&app, PAGE).await).await, english);
    }

    #[tokio::test]
    async fn caches_only_requested_canonical_languages_per_snapshot() {
        let demo = Arc::new(Demo::new(Dashboard::default()));
        let app = demo.clone().router();
        let rendered = || {
            demo.pages
                .values()
                .filter(|page| page.initialized())
                .count()
        };
        assert_eq!(rendered(), 0);

        let (first, second) = tokio::join!(
            with_language(&app, PAGE, "cp-lang=es", "fr"),
            with_language(&app, PAGE, "theme=light", "es-MX"),
        );
        let cached = demo.pages["es"].get().unwrap();
        assert_eq!(&body(first).await, cached);
        assert_eq!(&body(second).await, cached);
        assert_eq!(rendered(), 1);

        // A warm slot must be served as-is, even with a different regional tag.
        let warm = Bytes::from_static(b"already rendered");
        demo.pages["fr"].set(warm.clone()).unwrap();
        let response = with_language(&app, PAGE, "", "fr-BE").await;
        assert_eq!(body(response).await, warm);
        assert_eq!(rendered(), 2);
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
                    .header(header::COOKIE, "cp-lang=ar")
                    .body(Body::empty())
                    .unwrap();
                let response = app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(response.headers()[header::X_FRAME_OPTIONS], frame);
                if path == PAGE {
                    assert_eq!(response.headers()[header::CONTENT_LANGUAGE], "ar");
                }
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
