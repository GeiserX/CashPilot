//! Compile-time bundled CashPilot runtime assets: service catalog, rating
//! rules, catalog overlays, UI locales, themes, and static files.
//!
//! Nothing in this crate reads `CARGO_MANIFEST_DIR` or walks the source tree
//! at runtime. Every asset is packed at build time and decompressed lazily on
//! first access.
#![forbid(unsafe_code)]

use flate2::read::GzDecoder;
use std::{collections::BTreeMap, io::Read, sync::LazyLock};

const CATALOG_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/catalog.bin.gz"));
const LOCALES_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/locales.bin.gz"));
const THEMES_JSON: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/themes.json"));
const STATIC_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/static.bin.gz"));
const OPENAPI_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/openapi.json.gz"));

fn unpack(compressed: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut decoder = GzDecoder::new(compressed);
    let mut raw = Vec::new();
    decoder
        .read_to_end(&mut raw)
        .expect("decompress bundled asset archive");
    let mut map = BTreeMap::new();
    let mut cursor = 0usize;
    while cursor < raw.len() {
        let key_len = u32::from_le_bytes(raw[cursor..cursor + 4].try_into().unwrap()) as usize;
        cursor += 4;
        let key = std::str::from_utf8(&raw[cursor..cursor + key_len])
            .expect("bundled asset key is UTF-8")
            .to_owned();
        cursor += key_len;
        let data_len = u32::from_le_bytes(raw[cursor..cursor + 4].try_into().unwrap()) as usize;
        cursor += 4;
        let data = raw[cursor..cursor + data_len].to_vec();
        cursor += data_len;
        map.insert(key, data);
    }
    map
}

static CATALOG: LazyLock<BTreeMap<String, Vec<u8>>> = LazyLock::new(|| unpack(CATALOG_GZ));
static LOCALES: LazyLock<BTreeMap<String, Vec<u8>>> = LazyLock::new(|| unpack(LOCALES_GZ));
static STATIC: LazyLock<BTreeMap<String, Vec<u8>>> = LazyLock::new(|| unpack(STATIC_GZ));

/// All bundled catalog files keyed by POSIX path relative to `services/`
/// (service YAMLs, `_ratings.yml`, and `_i18n/<locale>.yml`).
pub fn catalog_files() -> &'static BTreeMap<String, Vec<u8>> {
    &CATALOG
}

/// Service definition YAML entries (excludes `_ratings.yml` and `_i18n/*`).
pub fn service_entries() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    CATALOG
        .iter()
        .filter(|(path, _)| !path.starts_with('_'))
        .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
}

/// Bundled `services/_ratings.yml`, if present.
pub fn ratings_yml() -> Option<&'static [u8]> {
    CATALOG.get("_ratings.yml").map(Vec::as_slice)
}

/// Bundled `services/_i18n/<locale>.yml`, if present.
pub fn catalog_overlay_yml(locale: &str) -> Option<&'static [u8]> {
    CATALOG
        .get(&format!("_i18n/{locale}.yml"))
        .map(Vec::as_slice)
}

/// All bundled UI locale JSON tables keyed by locale code (e.g. `"en"`, `"pt-BR"`).
pub fn locales() -> &'static BTreeMap<String, Vec<u8>> {
    &LOCALES
}

/// Raw JSON bytes for one UI locale code (e.g. `"en"`).
pub fn locale_json(code: &str) -> Option<&'static [u8]> {
    LOCALES.get(code).map(Vec::as_slice)
}

/// Jinja sources for the signed-in layout and its child templates.
pub fn page_templates() -> &'static BTreeMap<String, Vec<u8>> {
    static PAGES: LazyLock<BTreeMap<String, Vec<u8>>> = LazyLock::new(|| {
        unpack(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/templates.bin.gz"
        )))
    });
    &PAGES
}

/// Raw JSON bytes for `app/themes.json`.
pub fn themes_json() -> &'static [u8] {
    THEMES_JSON
}

/// All bundled static web assets keyed by POSIX path relative to `app/static/`.
pub fn static_files() -> &'static BTreeMap<String, Vec<u8>> {
    &STATIC
}

/// Raw bytes for one static asset relative to `app/static/` (e.g. `"favicon.svg"`).
pub fn static_file(rel_path: &str) -> Option<&'static [u8]> {
    STATIC.get(rel_path).map(Vec::as_slice)
}

/// Modification time of the source that supplied these bytes, at build time.
pub fn static_mtime(path: &str) -> Option<std::time::Duration> {
    static TIMES: LazyLock<BTreeMap<String, Vec<u8>>> = LazyLock::new(|| {
        unpack(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/static-times.bin.gz"
        )))
    });
    let nanos = u64::from_le_bytes(TIMES.get(path)?.as_slice().try_into().ok()?);
    Some(std::time::Duration::from_nanos(nanos))
}

static OPENAPI: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut decoder = GzDecoder::new(OPENAPI_GZ);
    let mut raw = Vec::new();
    decoder
        .read_to_end(&mut raw)
        .expect("decompress bundled openapi.json");
    raw
});

/// Raw JSON bytes for the 3.x-generated OpenAPI schema (`rust/compat/http/openapi.json`).
pub fn openapi_json() -> &'static [u8] {
    &OPENAPI
}
