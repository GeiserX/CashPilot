//! Go `internal/collectors/fields.go` and the pool address identity of
//! `internal/collectors/collectors.go:70-97`.

use cashpilot_desktop_app::i18n;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const TWO_MINERS_ETC_ADDRESS_KEY: &str = "TWOMINERS_ETC_ADDRESS";
pub const HERO_MINERS_KASPA_ADDRESS_KEY: &str = "HEROMINERS_KAS_ADDRESS";
pub const HERO_MINERS_PEARL_ADDRESS_KEY: &str = "HEROMINERS_PRL_ADDRESS";
pub const HERO_MINERS_QUANTUS_ADDRESS_KEY: &str = "HEROMINERS_QUANTUS_ADDRESS";
pub const OCEAN_ADDRESS_KEY: &str = "OCEAN_ADDRESS";
pub const SUPPORT_XMR_ADDRESS_KEY: &str = "SUPPORTXMR_ADDRESS";
pub const UNMINEABLE_ADDRESS_KEY: &str = "WALLET";
pub const UNMINEABLE_COIN_KEY: &str = "PAYOUT_COIN";

/// Go `collectors.Field`: one credential input the collector needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Field {
    pub key: String,
    pub label: String,
    pub description: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
}

type Args = &'static [(&'static str, &'static str)];

struct Spec {
    key: &'static str,
    label: (&'static str, Args),
    description: Option<(&'static str, Args)>,
    secret: bool,
    required: bool,
}

const fn spec(
    key: &'static str,
    label: (&'static str, Args),
    description: Option<(&'static str, Args)>,
    secret: bool,
    required: bool,
) -> Spec {
    Spec {
        key,
        label,
        description,
        secret,
        required,
    }
}

const NONE: Args = &[];

/// The table of `fields.go:36-113`, in Go's per-slug order.
fn table() -> Vec<(&'static str, Vec<Spec>)> {
    vec![
        (
            "2miners-etc",
            vec![spec(
                TWO_MINERS_ETC_ADDRESS_KEY,
                ("go.collectors.field.payoutAddress", &[("coin", "ETC")]),
                None,
                false,
                true,
            )],
        ),
        (
            "anyone-protocol",
            vec![spec(
                "ANYONE_FINGERPRINTS",
                ("go.collectors.field.fingerprints.label", NONE),
                Some(("go.collectors.field.fingerprints.description", NONE)),
                false,
                true,
            )],
        ),
        (
            "bitping",
            vec![
                spec(
                    "BITPING_EMAIL",
                    ("go.collectors.field.email", &[("name", "Bitping")]),
                    Some((
                        "go.collectors.field.emailFor",
                        &[("site", "app.bitping.com")],
                    )),
                    false,
                    true,
                ),
                spec(
                    "BITPING_PASSWORD",
                    ("go.collectors.field.password", &[("name", "Bitping")]),
                    Some((
                        "go.collectors.field.passwordFor",
                        &[("site", "app.bitping.com")],
                    )),
                    true,
                    true,
                ),
            ],
        ),
        (
            "bytelixir",
            vec![
                spec(
                    "BYTELIXIR_SESSION",
                    ("go.collectors.field.session", &[("name", "Bytelixir")]),
                    Some((
                        "go.collectors.field.browserCookie",
                        &[("cookie", "bytelixir_session")],
                    )),
                    true,
                    true,
                ),
                spec(
                    "BYTELIXIR_REMEMBER_WEB",
                    ("go.collectors.field.rememberCookie", NONE),
                    Some((
                        "go.collectors.field.optionalCookie",
                        &[("cookie", "remember_web")],
                    )),
                    true,
                    false,
                ),
                spec(
                    "BYTELIXIR_XSRF_TOKEN",
                    ("go.collectors.field.xsrfToken", &[("name", "XSRF")]),
                    Some((
                        "go.collectors.field.optionalCookie",
                        &[("cookie", "XSRF-TOKEN")],
                    )),
                    true,
                    false,
                ),
            ],
        ),
        (
            "earnapp",
            vec![
                spec(
                    "EARNAPP_OAUTH_TOKEN",
                    ("go.collectors.field.oauthToken", NONE),
                    Some((
                        "go.collectors.field.browserCookie",
                        &[("cookie", "oauth-refresh-token")],
                    )),
                    true,
                    true,
                ),
                spec(
                    "EARNAPP_BRD_SESS_ID",
                    ("go.collectors.field.session", &[("name", "Bright Data")]),
                    Some((
                        "go.collectors.field.optionalCookie",
                        &[("cookie", "brd_sess_id")],
                    )),
                    true,
                    false,
                ),
            ],
        ),
        (
            "idlepay",
            vec![
                spec(
                    "IDLEPAY_EMAIL",
                    ("go.collectors.field.email", &[("name", "IdlePay")]),
                    Some((
                        "go.collectors.field.emailFor",
                        &[("site", "app.idlepay.io")],
                    )),
                    false,
                    true,
                ),
                spec(
                    "IDLEPAY_PASSWORD",
                    ("go.collectors.field.password", &[("name", "IdlePay")]),
                    Some((
                        "go.collectors.field.passwordFor",
                        &[("site", "app.idlepay.io")],
                    )),
                    true,
                    true,
                ),
            ],
        ),
        (
            "earnfm",
            vec![
                spec(
                    "EARNFM_EMAIL",
                    ("go.collectors.field.email", &[("name", "Earn.fm")]),
                    Some(("go.collectors.field.emailFor", &[("site", "app.earn.fm")])),
                    false,
                    true,
                ),
                spec(
                    "EARNFM_PASSWORD",
                    ("go.collectors.field.password", &[("name", "Earn.fm")]),
                    Some((
                        "go.collectors.field.passwordFor",
                        &[("site", "app.earn.fm")],
                    )),
                    true,
                    true,
                ),
            ],
        ),
        (
            "grass",
            vec![spec(
                "GRASS_ACCESS_TOKEN",
                ("go.collectors.field.accessToken", &[("name", "Grass")]),
                Some((
                    "go.collectors.field.localStorage",
                    &[("key", "accessToken"), ("site", "app.grass.io")],
                )),
                true,
                true,
            )],
        ),
        (
            "herominers-kas",
            vec![spec(
                HERO_MINERS_KASPA_ADDRESS_KEY,
                ("go.collectors.field.payoutAddress", &[("coin", "Kaspa")]),
                None,
                false,
                true,
            )],
        ),
        (
            "herominers-prl",
            vec![spec(
                HERO_MINERS_PEARL_ADDRESS_KEY,
                ("go.collectors.field.payoutAddress", &[("coin", "Pearl")]),
                None,
                false,
                true,
            )],
        ),
        (
            "herominers-quantus",
            vec![spec(
                HERO_MINERS_QUANTUS_ADDRESS_KEY,
                ("go.collectors.field.payoutAddress", &[("coin", "Quantus")]),
                None,
                false,
                true,
            )],
        ),
        (
            "mysterium",
            vec![
                spec(
                    "MYSTNODES_EMAIL",
                    ("go.collectors.field.email", &[("name", "MystNodes")]),
                    Some((
                        "go.collectors.field.emailFor",
                        &[("site", "my.mystnodes.com")],
                    )),
                    false,
                    true,
                ),
                spec(
                    "MYSTNODES_PASSWORD",
                    ("go.collectors.field.password", &[("name", "MystNodes")]),
                    Some((
                        "go.collectors.field.passwordFor",
                        &[("site", "my.mystnodes.com")],
                    )),
                    true,
                    true,
                ),
            ],
        ),
        (
            "ocean",
            vec![spec(
                OCEAN_ADDRESS_KEY,
                ("go.collectors.field.payoutAddress", &[("coin", "BTC")]),
                None,
                false,
                true,
            )],
        ),
        (
            "packetstream",
            vec![spec(
                "PACKETSTREAM_AUTH_TOKEN",
                (
                    "go.collectors.field.authCookie",
                    &[("name", "PacketStream")],
                ),
                Some((
                    "go.collectors.field.authCookieFrom",
                    &[("site", "app.packetstream.io")],
                )),
                true,
                true,
            )],
        ),
        (
            "repocket",
            vec![
                spec(
                    "REPOCKET_EMAIL",
                    ("go.collectors.field.accountEmail", &[("name", "Repocket")]),
                    Some((
                        "go.collectors.field.repocketEmail.description",
                        &[("site", "app.repocket.com")],
                    )),
                    false,
                    true,
                ),
                spec(
                    "REPOCKET_PASSWORD",
                    (
                        "go.collectors.field.accountPassword",
                        &[("name", "Repocket")],
                    ),
                    Some((
                        "go.collectors.field.repocketPassword.description",
                        &[("site", "app.repocket.com")],
                    )),
                    true,
                    true,
                ),
            ],
        ),
        (
            "salad",
            vec![spec(
                "SALAD_AUTH_COOKIE",
                ("go.collectors.field.authCookie", &[("name", "Salad")]),
                Some((
                    "go.collectors.field.authCookieFrom",
                    &[("site", "salad.com")],
                )),
                true,
                true,
            )],
        ),
        (
            "storj",
            vec![spec(
                "STORJ_API_URL",
                ("go.collectors.field.apiURL", &[("name", "Storj")]),
                Some((
                    "go.collectors.field.storjURL.description",
                    &[("url", "http://localhost:14002")],
                )),
                false,
                false,
            )],
        ),
        (
            "supportxmr",
            vec![spec(
                SUPPORT_XMR_ADDRESS_KEY,
                ("go.collectors.field.payoutAddress", &[("coin", "Monero")]),
                None,
                false,
                true,
            )],
        ),
    ]
}

fn render(locale: &str, spec: &Spec) -> Field {
    Field {
        key: spec.key.to_owned(),
        label: i18n::t(locale, spec.label.0, spec.label.1),
        description: spec
            .description
            .map(|(key, args)| i18n::t(locale, key, args))
            .unwrap_or_default(),
        secret: spec.secret,
        required: spec.required,
    }
}

/// Go `collectors.Fields`: the collector-only inputs for `slug`, empty when the
/// collector needs nothing beyond the container's environment.
pub fn fields(locale: &str, slug: &str) -> Vec<Field> {
    table()
        .into_iter()
        .find(|(s, _)| *s == slug)
        .map(|(_, specs)| specs.iter().map(|s| render(locale, s)).collect())
        .unwrap_or_default()
}

/// Go `collectors.AllFields`, keyed by slug, for `AppState.collectorFields`.
pub fn all_fields(locale: &str) -> BTreeMap<String, Vec<Field>> {
    table()
        .into_iter()
        .map(|(slug, specs)| {
            (
                slug.to_owned(),
                specs.iter().map(|s| render(locale, s)).collect(),
            )
        })
        .collect()
}

/// Go `collectors.FieldSlugs`, sorted.
pub fn field_slugs() -> Vec<String> {
    let mut out: Vec<String> = table().into_iter().map(|(s, _)| s.to_owned()).collect();
    out.sort();
    out
}

/// `(key, secret)` for each collector field of `slug`, without rendering labels.
pub fn field_secrets(slug: &str) -> Vec<(&'static str, bool)> {
    field_flags(slug)
        .into_iter()
        .map(|(key, secret, _)| (key, secret))
        .collect()
}

/// `(key, secret, required)` for each collector field of `slug`.
pub fn field_flags(slug: &str) -> Vec<(&'static str, bool, bool)> {
    table()
        .into_iter()
        .find(|(s, _)| *s == slug)
        .map(|(_, specs)| {
            specs
                .iter()
                .map(|s| (s.key, s.secret, s.required))
                .collect()
        })
        .unwrap_or_default()
}

/// Go `firstCredential` (`collectors.go:1254`).
pub fn first_credential(credentials: &BTreeMap<String, String>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(value) = credentials.get(*key) {
            let value = value.trim();
            if !value.is_empty() {
                return value.to_owned();
            }
        }
    }
    String::new()
}

/// Go `poolAddressHash`: lowercase hex SHA-256 of the normalized address.
pub fn pool_address_digest(address: &str) -> String {
    let digest = Sha256::digest(address.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Go `collectors.PoolAddressHash` (`collectors.go:77-97`). The boolean says
/// whether `slug` is a pool tracked by payout address; the hash is empty when
/// no address is saved.
pub fn pool_address_hash(
    slug: &str,
    credentials: Option<&BTreeMap<String, String>>,
) -> (String, bool) {
    let empty = BTreeMap::new();
    let creds = credentials.unwrap_or(&empty);
    let address = match slug {
        // ocean.go:26-32
        "ocean" => {
            let address = first_credential(creds, &[OCEAN_ADDRESS_KEY]);
            if address.to_lowercase().starts_with("bc1") {
                address.to_lowercase()
            } else {
                address
            }
        }
        "supportxmr" => first_credential(creds, &[SUPPORT_XMR_ADDRESS_KEY]),
        "herominers-kas" => first_credential(creds, &[HERO_MINERS_KASPA_ADDRESS_KEY]),
        "herominers-prl" => first_credential(creds, &[HERO_MINERS_PEARL_ADDRESS_KEY]),
        "herominers-quantus" => first_credential(creds, &[HERO_MINERS_QUANTUS_ADDRESS_KEY]),
        // twominers.go:24-26
        "2miners-etc" => first_credential(creds, &[TWO_MINERS_ETC_ADDRESS_KEY]).to_lowercase(),
        // unmineable.go:39-46
        "unmineable" => {
            let coin = first_credential(creds, &[UNMINEABLE_COIN_KEY]).to_uppercase();
            let address = first_credential(creds, &[UNMINEABLE_ADDRESS_KEY]);
            if coin.is_empty() || address.is_empty() {
                String::new()
            } else {
                format!("{coin}:{address}")
            }
        }
        _ => return (String::new(), false),
    };
    if address.is_empty() {
        return (String::new(), true);
    }
    (pool_address_digest(&address), true)
}
