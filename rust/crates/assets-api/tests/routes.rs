use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
};
use cashpilot_assets_api::{Caller, Fixture, routes, versioned};
use cashpilot_i18n::source_hash;
use flate2::read::GzDecoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::PathBuf};
use tower::ServiceExt;

const YEAR: &str = "public, max-age=31536000, immutable";
const MODIFIED: &str = "Wed, 21 Oct 2015 07:28:00 GMT";
const SCRIPT: &str = "/static/js/app.js?v=v9.8.7";
const ES: &str = "/i18n/es.js";
const TAG: &str = "\"1af392b6f3f44a94\"";

fn snapshot() -> Value {
    json!({
        "version":"9.8.7",
        "assets":{
            "js/app.js":{"body":"0123456789","etag":"\"app\"","last_modified":MODIFIED},
            "img/test image.png":[0,255,42],
            "../x":"outside"
        },
        "catalogs":{
            "en":{"z_html":"<b>Hello {name}!</b>","b":"B","a":"A"},
            "es":{
                "z_html":{"text":"<b>¡Hola {name}!</b>","source":source_hash("<b>Hello {name}!</b>")},
                "b":{"text":"stale","source":"old"},
                "a":{"text":"","source":source_hash("A")},
                "orphan":{"text":"unknown","source":source_hash("unknown")}
            },
            "ar":{},
            "xx":{}
        }
    })
}

async fn send(
    method: &str,
    path: &str,
    fixture: Value,
    headers: &[(&str, &str)],
) -> (u16, HeaderMap, Vec<u8>) {
    let mut request = Request::builder().method(method).uri(path);
    if !fixture.is_null() {
        request = request.extension(Fixture(fixture));
    }
    for &(key, value) in headers {
        request = request.header(key, value);
    }
    let response = routes()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    (
        parts.status.as_u16(),
        parts.headers,
        to_bytes(body, 2_000_000).await.unwrap().to_vec(),
    )
}

#[tokio::test]
async fn disabled_docs_are_fastapi_404s_for_everyone() {
    for path in ["/docs", "/openapi.json"] {
        for owner in [false, true] {
            let mut request = Request::get(path);
            if owner {
                request = request.extension(Caller {
                    uid: 4,
                    role: "owner".into(),
                });
            }
            let response = routes()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), 404);
            assert_eq!(response.headers()["content-type"], "application/json");
            assert_eq!(
                &to_bytes(response.into_body(), 100).await.unwrap()[..],
                br#"{"detail":"Not Found"}"#
            );
        }
    }
}

#[tokio::test]
async fn bundle_preserves_order_fallback_and_unrendered_html() {
    let (status, h, body) = send("GET", ES, snapshot(), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(h["content-type"], "text/javascript; charset=utf-8");
    assert_eq!(h["cache-control"], "no-cache");
    assert_eq!(h["etag"], TAG);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        concat!(
            r#"window.CP_I18N={"lang":"es","dir":"ltr","messages":{"z_html":"<b>¡Hola {name}!<\/b>","b":"B","a":"A"},"fallback":["a","b"]};"#,
            "\n"
        )
    );
    let (status, head, body) = send("HEAD", ES, snapshot(), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(head["content-length"], h["content-length"]);
    assert_eq!(head["etag"], TAG);
    assert!(body.is_empty());
    let (_, _, body) = send("GET", "/i18n/ar.js", snapshot(), &[]).await;
    assert!(String::from_utf8(body).unwrap().contains(r#""dir":"rtl""#));
}

#[tokio::test]
async fn shipped_catalogs_match_the_current_english_message_order() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let english = [
        "../../../app/i18n/en.json",
        "../../../../server/app/i18n/en.json",
    ]
    .into_iter()
    .map(|name| root.join(name))
    .find(|path| path.is_file())
    .expect("shipped English catalog");
    let source: Value = serde_json::from_slice(&fs::read(english).unwrap()).unwrap();
    let keys = source.as_object().unwrap();
    assert!(!keys.is_empty());
    for locale in ["en", "es", "ar"] {
        let path = format!("/i18n/{locale}.js");
        let (status, headers, body) = send("GET", &path, Value::Null, &[]).await;
        assert_eq!(status, 200, "{path}");
        let digest = format!("{:x}", Sha256::digest(&body));
        let expected_tag = format!(r#""{}""#, &digest[..16]);
        assert_eq!(headers["etag"].to_str().unwrap(), expected_tag, "{path}");
        let script = std::str::from_utf8(&body).unwrap();
        let payload: Value = serde_json::from_str(
            script
                .strip_prefix("window.CP_I18N=")
                .unwrap()
                .strip_suffix(";\n")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(payload["lang"], locale);
        let messages = payload["messages"].as_object().unwrap();
        assert!(messages.keys().eq(keys.keys()), "{path}");
        if locale == "en" {
            assert_eq!(messages, keys);
        }
    }
}

#[tokio::test]
#[ignore = "CI checks out the 4.0.7 translation inputs"]
async fn pinned_catalogs_match_python_utf8_script_bytes() {
    let root = PathBuf::from(
        std::env::var_os("CASHPILOT_407_ASSETS")
            .expect("set CASHPILOT_407_ASSETS to the 4.0.7 checkout"),
    )
    .join("app/i18n");
    assert!(root.is_dir(), "missing 4.0.7 app/i18n");
    let mut catalogs = json!({});
    for locale in ["en", "es", "ar"] {
        let raw = fs::read(root.join(format!("{locale}.json"))).unwrap();
        catalogs[locale] = serde_json::from_slice(&raw).unwrap();
    }
    let fixture = json!({"catalogs": catalogs});
    // Python bundle_js at 93dda27bb, all keys in source order.
    for (path, length, tag) in [
        ("/i18n/en.js", 329371, "\"7ca3bc759b80670c\""),
        ("/i18n/es.js", 372255, "\"ed29a1b4c8f6fd20\""),
        ("/i18n/ar.js", 478968, "\"6a7a5a4d873fe71f\""),
    ] {
        let (status, h, body) = send("GET", path, fixture.clone(), &[]).await;
        assert_eq!(status, 200, "{path}");
        assert_eq!(body.len(), length, "{path}");
        assert_eq!(h["etag"], tag, "{path}");
    }
}

#[tokio::test]
async fn bundle_revalidation_requires_exact_tag_and_retains_cache_policy() {
    for (method, path, cache) in [
        ("GET", ES, "no-cache"),
        ("HEAD", "/i18n/es.js?v=a&v=%769.8.7", YEAR),
    ] {
        let (status, h, body) = send(method, path, snapshot(), &[("if-none-match", TAG)]).await;
        assert_eq!(status, 304);
        assert_eq!(h["etag"], TAG);
        assert_eq!(h["cache-control"], cache);
        assert!(!h.contains_key("content-type"));
        assert!(body.is_empty());
    }
    for tag in [format!("W/{TAG}"), format!("{TAG}, \"other\"")] {
        assert_eq!(
            send("GET", ES, snapshot(), &[("if-none-match", &tag)])
                .await
                .0,
            200
        );
    }
}

#[tokio::test]
async fn locale_requires_an_exact_available_code_and_a_single_component() {
    for path in [
        "/i18n/de.js",
        "/i18n/xx.js",
        "/i18n/ES.js",
        "/i18n/es-MX.js",
    ] {
        let (status, h, body) = send("GET", path, snapshot(), &[]).await;
        assert_eq!(status, 404);
        assert_eq!(h["content-type"], "text/plain; charset=utf-8");
        assert_eq!(body, b"Unknown locale");
        assert!(!h.contains_key("etag"));
    }
    for path in ["/i18n/..%2fen.js", "/i18n/en.json", "/i18n/.js"] {
        let (status, _, body) = send("GET", path, snapshot(), &[]).await;
        assert_eq!(status, 404);
        assert_eq!(body, b"Not Found");
    }
}

#[test]
fn version_is_a_displayed_release_and_any_matching_query_value_counts() {
    assert!(versioned(" v9.8.7 ", "v=old&v=v9.8.7"));
    assert!(versioned("2.3.rc1", "%76=v2.3.rc1"));
    for version in ["dev", "latest", "vv1.2.3", "1", "1.٢", "1234567890.1"] {
        assert!(!versioned(version, &format!("v=v{version}")));
    }
    assert!(!versioned("1.2.3", "v=1.2.3"));
    assert!(!versioned("1.2.3", "v=v1.2.4"));
}

#[tokio::test]
async fn static_metadata_is_public_and_only_the_current_release_is_immutable() {
    for method in ["GET", "HEAD"] {
        let (status, h, body) = send(method, SCRIPT, snapshot(), &[]).await;
        assert_eq!(status, 200);
        assert_eq!(h["content-length"], "10");
        assert_eq!(h["etag"], "\"app\"");
        assert_eq!(h["last-modified"], MODIFIED);
        assert_eq!(h["accept-ranges"], "bytes");
        assert_eq!(h["cache-control"], YEAR);
        assert_eq!(
            body,
            if method == "GET" {
                &b"0123456789"[..]
            } else {
                &[]
            }
        );
    }
    for path in [
        "/static/js/app.js",
        "/static/js/app.js?v=v9.8.6",
        "/static/js/app.js?v=dev",
    ] {
        let (status, h, _) = send("GET", path, snapshot(), &[]).await;
        assert_eq!(status, 200);
        assert!(!h.contains_key("cache-control"));
    }
}

#[tokio::test]
async fn static_revalidation_filters_headers_and_accepts_dates_and_weak_lists() {
    for condition in [
        ("if-none-match", "\"other\", W/\"app\""),
        ("if-modified-since", MODIFIED),
    ] {
        let (status, h, body) = send("GET", SCRIPT, snapshot(), &[condition]).await;
        assert_eq!(status, 304);
        assert_eq!(h["etag"], "\"app\"");
        assert!(!h.contains_key("cache-control"));
        assert!(!h.contains_key("last-modified"));
        assert!(body.is_empty());
    }
    let conditions = [
        ("if-none-match", "\"old\""),
        ("if-modified-since", MODIFIED),
    ];
    assert_eq!(send("GET", SCRIPT, snapshot(), &conditions).await.0, 200);
}

#[tokio::test]
async fn static_bytes_are_confined_to_relative_fixture_keys() {
    for path in [
        "/static/%2e%2e/x",
        "/static/..%2fx",
        "/static/js/missing.js",
        "/static/%2Fetc/passwd",
    ] {
        let (status, _, body) = send("GET", path, snapshot(), &[]).await;
        assert_eq!(status, 404);
        assert_eq!(body, br#"{"detail":"Not Found"}"#);
    }
    let (status, h, body) = send("GET", "/static/img/test%20image.png", snapshot(), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(h["content-type"], "image/png");
    assert_eq!(body, [0, 255, 42]);
    assert_eq!(send("GET", SCRIPT, Value::Null, &[]).await.0, 404);
}

#[tokio::test]
async fn a_stale_if_range_reverts_to_the_entire_file() {
    let (status, h, body) = send(
        "GET",
        SCRIPT,
        snapshot(),
        &[("range", "bytes=-3"), ("if-range", "\"app\"")],
    )
    .await;
    assert_eq!(status, 206);
    assert_eq!(h["content-range"], "bytes 7-9/10");
    assert_eq!(body, b"789");
    let (status, _, body) = send(
        "GET",
        SCRIPT,
        snapshot(),
        &[("range", "bytes=1-2"), ("if-range", "\"old\"")],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, b"0123456789");
    let (status, headers, body) = send("GET", SCRIPT, snapshot(), &[("range", "bytes=10-")]).await;
    assert_eq!(status, 416);
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(headers["content-range"], "bytes */10");
    assert!(body.is_empty());
}

#[tokio::test]
async fn compression_starts_at_1024_and_keeps_the_uncompressed_tag() {
    let mut f = snapshot();
    f["assets"]["js/app.js"] = json!("x".repeat(1024));
    f["catalogs"]["en"]["long"] = json!("a".repeat(1024));
    for path in [SCRIPT, ES] {
        let (_, raw, body) = send("GET", path, f.clone(), &[]).await;
        assert!(!raw.contains_key("content-encoding"));
        let (status, gz, encoded) =
            send("GET", path, f.clone(), &[("accept-encoding", "gzip")]).await;
        assert_eq!(status, 200);
        assert_eq!(gz["content-encoding"], "gzip");
        assert_eq!(gz["vary"], "Accept-Encoding");
        assert_eq!(gz["etag"], raw["etag"]);
        let mut out = Vec::new();
        GzDecoder::new(encoded.as_slice())
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, body);
    }
    f["assets"]["js/app.js"] = json!("x".repeat(1023));
    let (_, h, _) = send("GET", SCRIPT, f, &[("accept-encoding", "gzip")]).await;
    assert!(!h.contains_key("content-encoding"));
}

#[tokio::test]
async fn bundled_static_assets_serve_without_a_fixture_or_source_tree() {
    let app = cashpilot_assets_api::routes_bundled();
    let response = app
        .clone()
        .oneshot(
            Request::get("/static/favicon.svg")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "image/svg+xml");
    let body = to_bytes(response.into_body(), 2_000_000).await.unwrap();
    assert!(!body.is_empty());

    let missing = app
        .clone()
        .oneshot(
            Request::get("/static/does-not-exist.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
}

#[tokio::test]
async fn bundled_static_assets_do_not_send_epoch_last_modified_or_304_forever() {
    let app = cashpilot_assets_api::routes_bundled();
    let response = app
        .clone()
        .oneshot(
            Request::get("/static/favicon.svg")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let modified = response.headers()["last-modified"].clone();
    let ims = app
        .clone()
        .oneshot(
            Request::get("/static/favicon.svg")
                .header("if-modified-since", modified)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ims.status(), 304);
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();

    // An old If-Modified-Since cannot validate a more recent bundled file.
    let ims = app
        .clone()
        .oneshot(
            Request::get("/static/favicon.svg")
                .header("if-modified-since", "Wed, 21 Oct 2015 07:28:00 GMT")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        ims.status(),
        200,
        "stale If-Modified-Since must not return 304"
    );
    let body = to_bytes(ims.into_body(), 2_000_000).await.unwrap();
    assert!(!body.is_empty());

    // ETag revalidation via If-None-Match still returns 304.
    let inm = app
        .clone()
        .oneshot(
            Request::get("/static/favicon.svg")
                .header("if-none-match", &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(inm.status(), 304);
    assert_eq!(inm.headers()["etag"], etag.as_str());

    // Starlette only matches listed entity tags, including weak tags.
    let wildcard = app
        .clone()
        .oneshot(
            Request::get("/static/favicon.svg")
                .header("if-none-match", "*")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wildcard.status(), 200);
    assert_eq!(wildcard.headers()["etag"], etag.as_str());

    // If-Match is evaluated before revalidation and range processing.
    let stale_if_match = app
        .clone()
        .oneshot(
            Request::get("/static/favicon.svg")
                .header("if-match", "\"stale\"")
                .header("range", "bytes=0-0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale_if_match.status(), 412);

    // Weak tags fail strong If-Match comparison (RFC 9110 §13.1.1).
    let weak_if_match = app
        .clone()
        .oneshot(
            Request::get("/static/favicon.svg")
                .header("if-match", format!("W/{etag}"))
                .header("range", "bytes=0-0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(weak_if_match.status(), 412);

    // Matching If-Match (exact or *) proceeds to range handling.
    for cond in [etag.as_str(), "*"] {
        let matched = app
            .clone()
            .oneshot(
                Request::get("/static/favicon.svg")
                    .header("if-match", cond)
                    .header("range", "bytes=0-0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(matched.status(), 206, "if-match={cond}");
        let slice = to_bytes(matched.into_body(), 100).await.unwrap();
        assert_eq!(slice.len(), 1);
    }
}

#[tokio::test]
async fn review_redirect_keeps_browser_scheme() {
    let (status, headers, _) = send(
        "GET",
        "/static?v=abc",
        json!({"base_path":"/dash"}),
        &[("host", "example.org")],
    )
    .await;
    assert_eq!(status, 307);
    assert_eq!(headers["location"], "/dash/static/?v=abc");
}

#[tokio::test]
async fn review_if_range_requires_bundle_tag() {
    let fetch = |validator: &str| {
        cashpilot_assets_api::routes_bundled().oneshot(
            Request::get("/static/favicon.svg")
                .header("range", "bytes=0-2")
                .header("if-range", validator)
                .body(Body::empty())
                .unwrap(),
        )
    };
    let full = fetch("Wed, 01 Jan 2020 00:00:00 GMT").await.unwrap();
    assert_eq!(full.status(), 200);
    let tag = full.headers()["etag"].to_str().unwrap();
    assert_eq!(fetch(tag).await.unwrap().status(), 206);
}
