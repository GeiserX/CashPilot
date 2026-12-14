//! One immutable synthetic snapshot for the dashboard, earnings and CSV.
use std::{borrow::Cow, collections::HashMap, sync::Arc};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use cashpilot_dashboard::Dashboard;
use cashpilot_dashboard_store::Snapshot;
use cashpilot_earnings_api as earnings;
use cashpilot_i18n::{COOKIE, LANGUAGES, resolve};
use cashpilot_income_api::{self as income, Caller, Fixture};
use cashpilot_income_export::Service;
use serde_json::json;
use tokio::sync::OnceCell;

const PAGE: &str = "/_demo";
const DATA: &str = "/_demo/dashboard.json";
const EARNINGS: [&str; 5] = [
    "/_demo/api/earnings/summary",
    "/_demo/api/earnings/daily",
    "/_demo/api/earnings/breakdown",
    "/_demo/api/earnings/history",
    "/_demo/api/earnings/income.csv",
];

pub(super) fn paths() -> impl Iterator<Item = &'static str> {
    [PAGE, DATA].into_iter().chain(EARNINGS)
}

pub(super) async fn routes() -> Router {
    // Replay SQLite once. Render each requested locale lazily on the blocking pool.
    tokio::task::spawn_blocking(|| from_snapshot(cashpilot_demo::server_snapshot()))
        .await
        .unwrap_or_else(|_| unavailable())
}

fn from_snapshot(result: Result<Snapshot, &'static str>) -> Router {
    let Ok(Snapshot {
        dashboard,
        mut reports,
        through,
    }) = result
    else {
        return unavailable();
    };
    // Project before handing ownership of the same reports to the exporter.
    let Ok(views) =
        earnings::Snapshot::from_reports(&reports, through, earnings::Context::default())
    else {
        return unavailable();
    };
    let views = Arc::new(views);
    let api = earnings::demo_router(move || Some(views.clone()), move || through * 86_400);
    let mut fixture = Fixture::new(through);
    for slug in ["grass", "repocket"] {
        let Some(report) = reports.remove(slug) else {
            return unavailable();
        };
        fixture.reports.push((
            Service {
                slug,
                category: "bandwidth",
                pool: false,
            },
            report,
        ));
    }
    // The synthetic caller belongs only to the CSV handler. Discard fixture audit events.
    let csv = income::routes(fixture, |_| Ok(())).route_layer(Extension(Caller::Owner {
        uid: 7,
        name: "fixture",
    }));
    // Both standalone routers redirect to /api/... on a trailing slash.
    // Restore the demo scope before the outer proxy policy adds its prefix.
    let api = api.merge(csv).layer(middleware::map_response(
        |mut response: Response| async move {
            crate::base_path::prefix_location(&mut response, PAGE);
            response
        },
    ));
    Arc::new(Demo::new(dashboard)).router().nest(PAGE, api)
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
    paths().fold(Router::new(), |app, path| app.route(path, handler.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        extract::ConnectInfo,
        http::{Method, Request},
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
        let wrap = crate::configure(Vec::new(), false).await;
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
        assert_eq!(data.daily.len(), 30);
        let points = get(&app, "/_demo/api/earnings/daily?days=30").await;
        assert_eq!(points.status(), StatusCode::OK);
        assert_eq!(
            serde_json::to_value(&data.daily).unwrap(),
            serde_json::from_slice::<serde_json::Value>(&body(points).await).unwrap()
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
        assert!(html.contains("Earned per day"));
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

    async fn read_json(app: &Router, path: &str) -> serde_json::Value {
        let response = get(app, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        serde_json::from_slice(&body(response).await).unwrap()
    }

    #[tokio::test]
    async fn dashboard_earnings_and_export_share_the_reopened_closes() {
        let wrap = crate::configure(Vec::new(), false).await;
        let app = wrap(health());
        let dashboard = read_json(&app, DATA).await;
        let summary = read_json(&app, "/_demo/api/earnings/summary").await;
        assert_eq!(summary["total"], dashboard["summary"]["total"]);
        assert_eq!(summary["today"], 6.25);
        assert_eq!(summary["latest_reading"], "1970-01-02");
        assert_eq!(summary["unpriced_platforms"], json!([]));
        for field in ["active_services", "paid_out", "earned_all_time"] {
            assert_eq!(summary.get(field), Some(&serde_json::Value::Null));
        }
        assert_eq!(
            read_json(&app, "/_demo/api/earnings/daily?days=2").await,
            json!([{"date":"Jan 01","amount":0.0},{"date":"Jan 02","amount":6.25}])
        );
        let rows = read_json(&app, "/_demo/api/earnings/breakdown").await;
        assert_eq!(rows.as_array().unwrap().len(), 2);
        assert_eq!(rows[0]["name"], "grass");
        assert_eq!(rows[0]["balance"], 420.0);
        assert_eq!(rows[0]["currency"], "GRASS");
        assert_eq!(rows[1]["name"], "repocket");
        assert_eq!(rows[1]["balance"], summary["total"]);
        assert_eq!(
            read_json(&app, "/_demo/api/earnings/history?period=all").await,
            json!([
                {"date":"1970-01-02","platform":"grass","balance":420.0,"currency":"GRASS"},
                {"date":"1970-01-02","platform":"repocket","balance":6.25,"currency":"USD"},
                {"date":"1970-01-01","platform":"repocket","balance":0.0,"currency":"USD"}
            ])
        );

        let csv = get(&app, "/_demo/api/earnings/income.csv").await;
        assert_eq!(csv.status(), StatusCode::OK);
        assert_eq!(
            csv.headers()[header::CONTENT_TYPE],
            "text/csv; charset=utf-8"
        );
        assert_eq!(csv.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            csv.headers()[header::CONTENT_DISPOSITION],
            r#"attachment; filename="cashpilot-income-1970-01-02_1970-01-02-USD.csv""#
        );
        let expected = format!(
            "{}\r\n1970-01-02,1970-01-01,earned,repocket,USD,6.25,1,6.25,USD,1,6.25,\r\n",
            cashpilot_income_export::HEADER
        );
        assert_eq!(body(csv).await.as_ref(), expected.as_bytes());
    }

    #[tokio::test]
    async fn earnings_are_demo_only_get_only_and_independent_of_locale() {
        let wrap = crate::configure(Vec::new(), false).await;
        let app = wrap(health());
        for path in EARNINGS {
            let bare = path.strip_prefix(PAGE).unwrap();
            assert_eq!(get(&app, bare).await.status(), StatusCode::NOT_FOUND);
            let localized = with_language(&app, path, "cp-lang=ar", "es").await;
            assert_eq!(localized.status(), StatusCode::OK, "{path}");
            assert!(!localized.headers().contains_key(header::CONTENT_LANGUAGE));
            assert!(!localized.headers().contains_key(header::VARY));
            assert_eq!(body(localized).await, body(get(&app, path).await).await);
            for method in [Method::HEAD, Method::POST] {
                let request = Request::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap();
                let response = app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED, "{path}");
                assert_eq!(response.headers()[header::ALLOW], "GET");
            }
        }
        for (query, expected) in [
            ("daily?days=bad", StatusCode::UNPROCESSABLE_ENTITY),
            ("daily?days=0", StatusCode::BAD_REQUEST),
            ("history?period=bad", StatusCode::BAD_REQUEST),
            ("income.csv?end=1970-01-03", StatusCode::BAD_REQUEST),
        ] {
            let response = get(&app, &format!("/_demo/api/earnings/{query}")).await;
            assert_eq!(response.status(), expected);
        }
        assert_eq!(
            get(&app, "/api/health/").await.headers()[header::LOCATION],
            "/api/health"
        );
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
        let app = Arc::new(Demo::new(Dashboard::default())).router();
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
        let wrap = crate::configure(vec!["127.0.0.1/32".parse().unwrap()], false).await;
        let app = wrap(health());
        for path in paths() {
            for (prefix, uri, frame) in [
                ("/local", format!("/local{path}"), "SAMEORIGIN"),
                ("/local", path.to_owned(), "SAMEORIGIN"),
                (PAGE, path.to_owned(), "DENY"),
                (path, path.to_owned(), "DENY"),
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
    async fn slash_redirects_keep_demo_proxy_and_query() {
        let wrap = crate::configure(vec!["127.0.0.1/32".parse().unwrap()], false).await;
        let app = wrap(health());
        for path in EARNINGS {
            for prefix in ["", "/local"] {
                let request = Request::get(format!("{prefix}{path}/?a=b%20c&days=2"))
                    .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1234))))
                    .header("x-forwarded-prefix", prefix)
                    .body(Body::empty())
                    .unwrap();
                let response = app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT, "{path}");
                assert_eq!(
                    response.headers()[header::LOCATION].to_str().unwrap(),
                    format!("{prefix}{path}?a=b%20c&days=2")
                );
            }
        }
    }

    #[tokio::test]
    async fn failure_keeps_health_and_hides_internal_details() {
        let mut invalid = cashpilot_demo::server_snapshot().unwrap();
        invalid.through = 0;
        let mut missing = cashpilot_demo::server_snapshot().unwrap();
        missing.reports.remove("grass");
        for result in [Err("internal fixture error"), Ok(invalid), Ok(missing)] {
            let app = health().merge(from_snapshot(result));
            assert_eq!(get(&app, "/api/health").await.status(), StatusCode::OK);
            assert_eq!(
                get(&app, "/api/earnings/summary").await.status(),
                StatusCode::NOT_FOUND
            );
            for path in paths() {
                let response = get(&app, path).await;
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
                let value: serde_json::Value =
                    serde_json::from_slice(&body(response).await).unwrap();
                assert_eq!(value, json!({"status":"unavailable"}));
            }
        }
    }
}
