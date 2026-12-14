use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
};
use cashpilot_assets_api::{Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(path: &str, fixture: Value, headers: &[(&str, &str)]) -> (u16, HeaderMap, Vec<u8>) {
    let mut request = Request::builder()
        .method("GET")
        .uri(path)
        .extension(Fixture(fixture));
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
async fn unsatisfiable_range_includes_bytes_unit_in_content_range() {
    let fixture = json!({
        "version": "9.8.7",
        "assets": {
            "js/app.js": "0123456789"
        }
    });
    let (status, headers, _) = send("/static/js/app.js", fixture, &[("range", "bytes=10-")]).await;
    assert_eq!(status, 416);
    assert_eq!(headers["content-range"], "bytes */10");
}

#[tokio::test]
async fn partial_byte_range_skips_gzip_compression() {
    let payload = "a".repeat(2048);
    let fixture = json!({
        "version": "9.8.7",
        "assets": {
            "js/app.js": payload
        }
    });
    let (status, headers, body) = send(
        "/static/js/app.js",
        fixture.clone(),
        &[("range", "bytes=0-1023"), ("accept-encoding", "gzip")],
    )
    .await;
    assert_eq!(status, 206);
    assert_eq!(headers["content-range"], "bytes 0-1023/2048");
    assert_eq!(headers["content-length"], "1024");
    assert!(!headers.contains_key("content-encoding"));
    assert!(!headers.contains_key("vary"));
    assert_eq!(body, vec![b'a'; 1024]);

    let (full_status, full_headers, _) =
        send("/static/js/app.js", fixture, &[("accept-encoding", "gzip")]).await;
    assert_eq!(full_status, 200);
    assert_eq!(full_headers["content-encoding"], "gzip");
    assert_eq!(full_headers["vary"], "Accept-Encoding");
}

#[tokio::test]
async fn compression_excludes_precompressed_media_types() {
    let blob = vec![7u8; 2048];
    let text = "x".repeat(2048);
    let fixture = json!({
        "version": "9.8.7",
        "assets": {
            "img/pic.png": blob,
            "img/pic.webp": blob,
            "fonts/ui.woff2": blob,
            "media/clip.mp4": {"body": blob, "content_type": "video/mp4"},
            "media/tone.mp3": {"body": blob, "content_type": "audio/mpeg"},
            "archive/data.zip": {"body": blob, "content_type": "application/zip"},
            "css/app.css": text,
            "js/app.js": text,
            "img/icon.svg": text
        }
    });

    for path in [
        "/static/img/pic.png",
        "/static/img/pic.webp",
        "/static/fonts/ui.woff2",
        "/static/media/clip.mp4",
        "/static/media/tone.mp3",
        "/static/archive/data.zip",
    ] {
        let (status, headers, body) =
            send(path, fixture.clone(), &[("accept-encoding", "gzip")]).await;
        assert_eq!(status, 200, "path={path}");
        assert!(!headers.contains_key("content-encoding"), "path={path}");
        assert!(!headers.contains_key("vary"), "path={path}");
        assert_eq!(body.len(), 2048, "path={path}");
    }

    for path in [
        "/static/css/app.css",
        "/static/js/app.js",
        "/static/img/icon.svg",
    ] {
        let (status, headers, _) =
            send(path, fixture.clone(), &[("accept-encoding", "gzip")]).await;
        assert_eq!(status, 200, "path={path}");
        assert_eq!(headers["content-encoding"], "gzip", "path={path}");
        assert_eq!(headers["vary"], "Accept-Encoding", "path={path}");
    }
}
