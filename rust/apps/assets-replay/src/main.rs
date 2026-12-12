//! In-process asset requests. Keep arbitrary file and compressed bytes intact.
#![forbid(unsafe_code)]

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_server_application::{Caller, Observations, routes};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, error::Error, io};
use tower::ServiceExt;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    method: String,
    path: String,
    role: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    fixture: Value,
}

impl Case {
    fn request(self) -> Result<Request<Body>> {
        let asset = self.path.starts_with("/static/") || self.path.starts_with("/i18n/");
        let docs = matches!(self.path.as_str(), "/docs" | "/openapi.json");
        if !(asset && matches!(self.method.as_str(), "GET" | "HEAD")
            || docs && self.method == "GET")
        {
            return Err("outside the asset replay matrix".into());
        }
        // Never let an omitted fixture select the checkout's shipped catalogs.
        if self.path.starts_with("/i18n/") && !self.fixture["catalogs"].is_object() {
            return Err("expected synthetic catalogs".into());
        }
        let mut request = Request::builder()
            .method(self.method.as_str())
            .uri(self.path)
            .extension(Observations::for_group("assets", self.fixture))
            .header(header::ACCEPT_LANGUAGE, "en");
        if let Some(role) = self.role {
            request = request.extension(Caller { uid: 1, role });
        }
        if !self.headers.contains_key("accept-encoding") {
            request = request.header(header::ACCEPT_ENCODING, "identity");
        }
        for (name, value) in self.headers {
            if !matches!(
                name.as_str(),
                "accept-encoding" | "range" | "if-range" | "if-modified-since" | "if-none-match"
            ) {
                return Err("unexpected asset request header".into());
            }
            request = request.header(name, value);
        }
        Ok(request.body(Body::empty())?)
    }
}

async fn replay(cases: Vec<Case>) -> Result<Vec<Value>> {
    let app = routes();
    let mut replies = Vec::with_capacity(cases.len());
    for case in cases {
        let (parts, body) = app.clone().oneshot(case.request()?).await?.into_parts();
        let media = parts
            .headers
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str())
            .transpose()?;
        let mut headers = BTreeMap::new();
        for name in [
            "accept-ranges",
            "cache-control",
            "content-encoding",
            "content-length",
            "content-range",
            "etag",
            "last-modified",
            "vary",
        ] {
            if let Some(value) = parts.headers.get(name) {
                headers.insert(name, value.to_str()?);
            }
        }
        let bytes = to_bytes(body, 1024 * 1024).await?;
        replies.push(json!([
            parts.status.as_u16(),
            media,
            bytes.as_ref(),
            headers
        ]));
    }
    Ok(replies)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cases = serde_json::from_reader(io::stdin().lock())?;
    let replies = replay(cases).await?;
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn binary_ranges_and_head_preserve_representation_metadata() {
        let path = "/static/sample.png";
        let fixture = json!({"assets":{"sample.png":[0,255,192,10]}});
        let replies = replay(
            serde_json::from_value(json!([
                {"method":"GET","path":path,"headers":{"range":"bytes=1-2"},"fixture":fixture},
                {"method":"HEAD","path":path,"role":"viewer","fixture":fixture},
                {"method":"GET","path":path,"fixture":{}}
            ]))
            .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(replies[0][0], 206);
        assert_eq!(replies[0][1], "image/png");
        assert_eq!(replies[0][2], json!([255, 192]));
        assert_eq!(replies[0][3]["content-range"], "bytes 1-2/4");
        assert_eq!(replies[1][0], 200);
        assert_eq!(replies[1][2], json!([]));
        assert_eq!(replies[1][3]["content-length"], "4");
        assert_eq!(replies[2][0], 404);
        assert_eq!(replies[2][1], "application/json");
    }

    #[tokio::test]
    async fn conditional_bundle_has_no_media_or_body() {
        let mut case = json!({"method":"GET","path":"/i18n/en.js","fixture":{"catalogs":{"en":{"b":"B","a":"A"}}}});
        let first = replay(serde_json::from_value(json!([case])).unwrap())
            .await
            .unwrap();
        assert_eq!(first[0][0], 200);
        case["headers"] = json!({"if-none-match":first[0][3]["etag"]});
        let replies = replay(serde_json::from_value(json!([case])).unwrap())
            .await
            .unwrap();
        assert_eq!(replies[0][0], 304);
        assert!(replies[0][1].is_null());
        assert_eq!(replies[0][2], json!([]));
        assert_eq!(replies[0][3]["cache-control"], "no-cache");
    }

    #[test]
    fn limits_requests_to_fixture_backed_asset_probes() {
        for (method, path) in [
            ("POST", "/static/a.css"),
            ("GET", "//example.invalid/static/a.css"),
            ("GET", "/api/docs"),
            ("GET", "/i18n/en.js"),
        ] {
            let case: Case =
                serde_json::from_value(json!({"method":method,"path":path,"fixture":{}})).unwrap();
            assert!(case.request().is_err());
        }
    }
}
