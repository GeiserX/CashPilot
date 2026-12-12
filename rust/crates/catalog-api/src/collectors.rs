use crate::{list, present};
use cashpilot_catalog::Catalog;
use serde_json::{Value, json};

// The server registry in app/collectors/__init__.py differs from the union of
// providers supported by the shared parser. Keep argument order and optionality.
const LOGIN: &[&str] = &["email", "password"];
const REGISTRY: &[(&str, &[&str])] = &[
    ("2miners-etc", &["address"]),
    ("anyone-protocol", &["fingerprints"]),
    ("bitping", LOGIN),
    (
        "bytelixir",
        &["session_cookie", "?remember_web", "?xsrf_token"],
    ),
    ("earnapp", &["oauth_token"]),
    ("earnfm", LOGIN),
    ("grass", &["access_token"]),
    ("herominers-kas", &["address"]),
    ("honeygain", LOGIN),
    ("idlepay", LOGIN),
    ("iproyal", LOGIN),
    ("mysterium", LOGIN),
    ("ocean", &["address"]),
    ("packetstream", &["auth_token"]),
    ("proxyrack", &["api_key"]),
    ("repocket", LOGIN),
    ("salad", &["auth_cookie"]),
    ("storj", &["?api_url"]),
    ("supportxmr", &["address"]),
    ("traffmonetizer", &["token"]),
    ("unmineable", &["address", "coin"]),
];

pub(crate) fn args(slug: &str) -> Option<&'static [&'static str]> {
    REGISTRY
        .iter()
        .find(|(name, _)| *name == slug)
        .map(|(_, args)| *args)
}

pub(crate) fn needs_setup(slug: &str, fixture: &Value) -> bool {
    args(slug).is_some_and(|args| {
        args.iter().any(|arg| {
            if arg.starts_with('?') {
                return false;
            }
            let key = format!("{slug}_{arg}");
            !list(&fixture["configured_keys"])
                .iter()
                .any(|k| k.as_str() == Some(key.as_str()))
        })
    })
}

fn field(slug: &str, arg: &str) -> Value {
    let name = arg.trim_start_matches('?');
    let label = name
        .split('_')
        .map(|word| {
            let (first, rest) = word.split_at(1);
            format!("{}{rest}", first.to_ascii_uppercase())
        })
        .collect::<Vec<_>>()
        .join(" ");
    // The intersection of database.SECRET_CONFIG_KEYS with this registry.
    let secret = matches!(
        name,
        "password"
            | "token"
            | "auth_token"
            | "access_token"
            | "api_key"
            | "session_cookie"
            | "auth_cookie"
            | "oauth_token"
            | "remember_web"
            | "xsrf_token"
    );
    json!({"key":format!("{slug}_{name}"), "label":label, "secret":secret, "required":!arg.starts_with('?')})
}

/// Owner-only form metadata. Hints use the English service document in this view.
pub fn metadata(catalog: &Catalog) -> Vec<Value> {
    REGISTRY
        .iter()
        .map(|&(slug, args)| {
            let svc = catalog.get(slug).map(|s| s.data()).unwrap_or(&Value::Null);
            let fields: Vec<_> = args.iter().map(|arg| field(slug, arg)).collect();
            let mut entry = json!({
                "slug":slug, "name":svc["name"].as_str().unwrap_or(slug), "fields":fields,
                "currency":svc["payment"]["currency"].as_str().unwrap_or("USD")
            });
            let hint = &svc["collector"]["credential_hint"];
            if present(hint) {
                entry["hint"] = hint.clone();
            }
            entry
        })
        .collect()
}
