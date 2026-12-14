use crate::{IMMUTABLE, fixture, immutable, representation, tag};
use axum::{
    extract::{Path, Request, rejection::PathRejection},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use cashpilot_i18n::{Catalog, LANGUAGES, SOURCE, direction, supported};
use serde_json::{Map, Value, json};
use std::{fs, path::Path as FsPath, sync::LazyLock};

// The same two checkout layouts as catalog-api. All filenames come from the
// shared language registry, never a request, a fixture, or an environment path.
static SHIPPED: LazyLock<Value> = LazyLock::new(|| {
    let root = FsPath::new(env!("CARGO_MANIFEST_DIR"));
    let mut catalogs = Map::new();
    for dir in ["../../../app/i18n", "../../../../server/app/i18n"] {
        let dir = root.join(dir);
        if !dir.join("en.json").is_file() {
            continue;
        }
        for (code, _) in LANGUAGES {
            let file = dir.join(format!("{code}.json"));
            if file.is_file() {
                let raw = fs::read(file).expect("read shipped locale");
                catalogs.insert(
                    code.into(),
                    serde_json::from_slice(&raw).expect("parse shipped locale"),
                );
            }
        }
        break;
    }
    Value::Object(catalogs)
});

/// Produce a script from raw, ordered web catalogs. Never interpolate the
/// message templates or HTML. Only the fallback list is sorted.
pub fn bundle_js(locale: &str, catalogs: &Value) -> Option<String> {
    let locale = supported(locale)?;
    if locale != SOURCE && !catalogs[locale].is_object() {
        return None;
    }
    let english = &catalogs[SOURCE];
    let catalog = Catalog::web(locale, english, &catalogs[locale]);
    let mut messages = Map::new();
    let mut fallback = Vec::new();
    for (key, _) in english.as_object().into_iter().flatten() {
        messages.insert(key.clone(), Value::from(catalog.lookup(key)?));
        if catalog.is_fallback(key) {
            fallback.push(key);
        }
    }
    fallback.sort_unstable();
    let payload = json!({
        "lang": locale,
        "dir": direction(locale),
        "messages": messages,
        "fallback": fallback
    });
    Some(format!(
        "window.CP_I18N={};\n",
        payload.to_string().replace("</", "<\\/")
    ))
}

pub(super) async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not Found").into_response()
}

pub(super) async fn serve(path: Result<Path<String>, PathRejection>, request: Request) -> Response {
    let Ok(Path(path)) = path else {
        return not_found().await;
    };
    let Some(locale) = path
        .strip_suffix(".js")
        .filter(|v| !v.is_empty() && !v.contains('/'))
    else {
        return not_found().await;
    };
    let catalogs = fixture(&request)
        .get("catalogs")
        .unwrap_or_else(|| LazyLock::force(&SHIPPED));
    let Some(body) = bundle_js(locale, catalogs) else {
        return (StatusCode::NOT_FOUND, "Unknown locale").into_response();
    };
    let etag = tag(body.as_bytes());
    let mut response = if request
        .headers()
        .get(header::IF_NONE_MATCH)
        .is_some_and(|v| v.as_bytes() == etag.as_bytes())
    {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        representation(
            &request,
            body.into_bytes(),
            HeaderValue::from_static("text/javascript; charset=utf-8"),
            false,
        )
    };
    let cache = if immutable(&request) {
        IMMUTABLE
    } else {
        "no-cache"
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    response
        .headers_mut()
        .insert(header::ETAG, etag.parse().unwrap());
    response
}
