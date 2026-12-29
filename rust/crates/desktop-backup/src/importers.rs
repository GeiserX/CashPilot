//! Desktop config importers (B19h rows B08 `PreviewImport` and B09 `ApplyImport`).
//!
//! Ported line-for-line from CashPilot-Desktop 9aeb83bc:
//! - `internal/importers/{sources.go, read.go, preview.go}`
//! - `importers_binding.go`
//!
//! Reads config files from money4band, CashFactory, or InternetIncome into catalog
//! credential rows without executing, expanding, or fetching anything.

use crate::host::AppContext;
use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::i18n;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

/// Byte-for-byte copy of `app/importers/sources.yml` (`internal/importers/sources.go:26`).
pub const SOURCES_YAML: &str = include_str!("../../../../app/importers/sources.yml");

/// Supported import source identifiers in picker order (`internal/importers/sources.go:106`).
pub const SOURCES: &[&str] = &["money4band", "cashfactory", "internetincome"];

// Input size and structure caps (`internal/importers/read.go:18-27`).
pub const MAX_FILES: usize = 4;
pub const MAX_TOTAL_BYTES: usize = 64 * 1024;
pub const MAX_LINES: usize = 5000;
pub const MAX_LINE_BYTES: usize = 8 * 1024;
pub const MAX_VALUE_BYTES: usize = 4 * 1024;
pub const MAX_JSON_KEYS: usize = 1000;
pub const MAX_JSON_DEPTH: usize = 20;
pub const MAX_NAME_LEN: usize = 200;

/// money4band 5.0 Fernet-encrypted `user-config.json` prefix (`internal/importers/read.go:41`).
const M4B_ENCRYPTED_PREFIX: &str = "M4B_ENCRYPTED:";

/// Characters a shell interprets in an unquoted word (`internal/importers/read.go:46`).
const SHELL_SPECIAL: &str = "$`\\\"'*?[]{}()<>|&;~!# \t";

// Field states (`internal/importers/preview.go:14-20`).
pub const FIELD_IMPORTED: &str = "imported";
pub const FIELD_MISSING: &str = "missing";
pub const FIELD_RETYPE: &str = "retype";
pub const FIELD_PLACEHOLDER: &str = "placeholder";
pub const FIELD_INVALID: &str = "invalid";

// Row states (`internal/importers/preview.go:23-29`).
pub const ROW_READY: &str = "ready";
pub const ROW_MISSING_FIELDS: &str = "missing_fields";
pub const ROW_INVALID: &str = "invalid";
pub const ROW_UNUSABLE: &str = "unusable";
pub const ROW_NOT_DEPLOYABLE: &str = "not_deployable";

fn key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").expect("valid regex"))
}

fn placeholder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<[^<>]*>|your[A-Z]{3,}").expect("valid regex"))
}

fn earnapp_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"https://earnapp\.com/r/(\S+)").expect("valid regex"))
}

fn hex64_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9A-Fa-f]{64}$").expect("valid regex"))
}

fn proxy_scheme_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9]+$").expect("valid regex"))
}

fn is_source(name: &str) -> bool {
    SOURCES.contains(&name)
}

/// One uploaded or pasted file (`internal/importers/read.go:57-60`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportFile {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub content: String,
}

impl std::fmt::Debug for ImportFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportFile")
            .field("name", &self.name)
            .field("content_len", &self.content.len())
            .finish()
    }
}

/// Request payload for `PreviewImport` (`importers_binding.go:15-18`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRequest {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub files: Vec<ImportFile>,
}

impl std::fmt::Debug for ImportRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportRequest")
            .field("source", &self.source)
            .field("files", &self.files)
            .finish()
    }
}

/// Request payload for `ApplyImport` (`importers_binding.go:23-28`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportApplyRequest {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub files: Vec<ImportFile>,
    #[serde(default)]
    pub slugs: Vec<String>,
    #[serde(default)]
    pub extra: BTreeMap<String, BTreeMap<String, String>>,
}

impl std::fmt::Debug for ImportApplyRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let extra_keys: BTreeMap<&str, Vec<&str>> = self
            .extra
            .iter()
            .map(|(slug, m)| (slug.as_str(), m.keys().map(String::as_str).collect()))
            .collect();
        f.debug_struct("ImportApplyRequest")
            .field("source", &self.source)
            .field("files", &self.files)
            .field("slugs", &self.slugs)
            .field("extra_keys", &extra_keys)
            .finish()
    }
}

/// Result of `ApplyImport` (`importers_binding.go:32-35`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportResult {
    pub saved: Vec<String>,
    pub kept: BTreeMap<String, Vec<String>>,
}

/// One catalog field of a preview row (`internal/importers/preview.go:33-41`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportField {
    pub key: String,
    pub label: String,
    pub secret: bool,
    pub required: bool,
    pub state: String,
    pub pattern: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
}

impl std::fmt::Debug for ImportField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportField")
            .field("key", &self.key)
            .field("label", &self.label)
            .field("secret", &self.secret)
            .field("required", &self.required)
            .field("state", &self.state)
            .field("pattern", &self.pattern)
            .field(
                "value",
                &if self.value.is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .finish()
    }
}

/// Existing local state of a service (`internal/importers/preview.go:63-66`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExistingState {
    pub configured: bool,
    pub deployed: bool,
}

/// One CashPilot service row in a preview (`internal/importers/preview.go:44-59`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRow {
    pub slug: String,
    pub name: String,
    pub app: String,
    pub selected: bool,
    pub off_in_source: bool,
    pub state: String,
    pub reason: String,
    pub fields: Vec<ImportField>,
    pub existing: ExistingState,
    /// Credentials to save; never serialized to JSON (`json:"-"` in Go) and redacted in `Debug`.
    #[serde(skip)]
    pub env: BTreeMap<String, String>,
}

impl std::fmt::Debug for ImportRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env_keys: Vec<&str> = self.env.keys().map(String::as_str).collect();
        f.debug_struct("ImportRow")
            .field("slug", &self.slug)
            .field("name", &self.name)
            .field("app", &self.app)
            .field("selected", &self.selected)
            .field("off_in_source", &self.off_in_source)
            .field("state", &self.state)
            .field("reason", &self.reason)
            .field("fields", &self.fields)
            .field("existing", &self.existing)
            .field("env_keys", &env_keys)
            .finish()
    }
}

/// One setting from the files that was not imported (`internal/importers/preview.go:69-72`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedSetting {
    pub key: String,
    pub reason: String,
}

/// Dry-run preview (`internal/importers/preview.go:75-81`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    pub source: String,
    pub source_name: String,
    pub rows: Vec<ImportRow>,
    pub not_imported: Vec<SkippedSetting>,
    pub notices: Vec<String>,
}

/// Catalog service metadata needed by the importer (avoids coupling tests to full YAML files).
#[derive(Debug, Clone, Default)]
pub struct ImportCatalogService {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub custom: bool,
    pub manual_only: bool,
    pub env: Vec<ImportCatalogEnvVar>,
}

#[derive(Debug, Clone, Default)]
pub struct ImportCatalogEnvVar {
    pub key: String,
    pub label: String,
    pub secret: bool,
    pub required: bool,
    pub default: String,
    pub pattern: String,
}

impl ImportCatalogEnvVar {
    fn accepts_value(&self, text: &str) -> bool {
        if self.pattern.is_empty() {
            return true;
        }
        Regex::new(&format!(r"\A(?:{})\z", self.pattern)).is_ok_and(|re| re.is_match(text))
    }
}

/// Look up a service in `cashpilot_catalog::Catalog` and project it into [`ImportCatalogService`].
pub fn catalog_service_from_catalog(catalog: &Catalog, slug: &str) -> Option<ImportCatalogService> {
    let svc = catalog.get(slug)?;
    let data = svc.data();
    let name = data
        .get("name")
        .and_then(JsonValue::as_str)
        .unwrap_or(slug)
        .to_owned();
    let status = data
        .get("status")
        .and_then(JsonValue::as_str)
        .unwrap_or("active")
        .to_owned();
    let docker = data.get("docker");
    let has_image = docker
        .and_then(|d| d.get("image"))
        .and_then(JsonValue::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let manual_only = data
        .get("manual_only")
        .and_then(JsonValue::as_bool)
        .unwrap_or(!has_image);
    let mut env = Vec::new();
    if let Some(arr) = docker
        .and_then(|d| d.get("env"))
        .and_then(JsonValue::as_array)
    {
        for item in arr {
            let Some(key) = item.get("key").and_then(JsonValue::as_str) else {
                continue;
            };
            // A wallet seed is never imported: it lives in its own file.
            if item.get("seed_file").is_some_and(|v| !v.is_null()) {
                continue;
            }
            env.push(ImportCatalogEnvVar {
                key: key.to_owned(),
                label: item
                    .get("label")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
                secret: item
                    .get("secret")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false),
                required: item
                    .get("required")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false),
                default: item
                    .get("default")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
                pattern: item
                    .get("pattern")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
            });
        }
    }
    Some(ImportCatalogService {
        slug: slug.to_owned(),
        name,
        status,
        custom: false,
        manual_only,
        env,
    })
}

// --- Parsed sources.yml structures (preserving YAML key order) ---

#[derive(Debug, Clone)]
struct FieldSpec {
    json: String,
    env: Vec<String>,
}

#[derive(Debug, Clone)]
struct AppSpec {
    slug: String,
    fields: Vec<(String, FieldSpec)>,
    other_env: Vec<String>,
    on_env: Vec<(String, String)>,
    unusable: String,
    note: String,
    missing_note: String,
}

#[derive(Debug, Clone, Default)]
struct Markers {
    keys: Vec<String>,
    values: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct ToolSpec {
    name: String,
    stop: String,
    markers: Markers,
    apps: Vec<(String, AppSpec)>,
    apps_by_name: HashMap<String, usize>,
    ignore_env: Vec<String>,
    ignore_json: Vec<String>,
    not_carried: Vec<(String, String)>,
}

#[derive(Debug)]
struct SourcesFile {
    tools: Vec<(String, ToolSpec)>,
    tools_by_name: HashMap<String, usize>,
}

impl SourcesFile {
    fn tool(&self, name: &str) -> Option<&ToolSpec> {
        self.tools_by_name.get(name).map(|&idx| &self.tools[idx].1)
    }
}

fn yaml_str(val: &serde_norway::Value) -> String {
    match val {
        serde_norway::Value::String(s) => s.clone(),
        serde_norway::Value::Bool(b) => b.to_string(),
        serde_norway::Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn yaml_str_list(val: Option<&serde_norway::Value>) -> Vec<String> {
    let Some(serde_norway::Value::Sequence(seq)) = val else {
        return Vec::new();
    };
    seq.iter().map(yaml_str).collect()
}

fn yaml_str_pairs(val: Option<&serde_norway::Value>) -> Vec<(String, String)> {
    let Some(serde_norway::Value::Mapping(map)) = val else {
        return Vec::new();
    };
    map.iter()
        .map(|(k, v)| (yaml_str(k), yaml_str(v)))
        .collect()
}

fn load_sources() -> &'static SourcesFile {
    static SOURCES_CACHE: OnceLock<SourcesFile> = OnceLock::new();
    SOURCES_CACHE.get_or_init(|| {
        let root: serde_norway::Value =
            serde_norway::from_str(SOURCES_YAML).expect("valid embedded sources.yml");
        let tools_map = root
            .get("tools")
            .and_then(serde_norway::Value::as_mapping)
            .expect("sources.yml must have tools mapping");

        let mut tools = Vec::new();
        let mut tools_by_name = HashMap::new();
        for (tk, tv) in tools_map {
            let tool_key = yaml_str(tk);
            let tmap = tv.as_mapping().expect("tool entry must be mapping");
            let name = tmap.get("name").map(yaml_str).unwrap_or_default();
            let stop = tmap.get("stop").map(yaml_str).unwrap_or_default();
            let markers = if let Some(mmap) = tmap
                .get("markers")
                .and_then(serde_norway::Value::as_mapping)
            {
                Markers {
                    keys: yaml_str_list(mmap.get("keys")),
                    values: yaml_str_pairs(mmap.get("values")),
                }
            } else {
                Markers::default()
            };
            let mut apps = Vec::new();
            let mut apps_by_name = HashMap::new();
            if let Some(amap) = tmap.get("apps").and_then(serde_norway::Value::as_mapping) {
                for (ak, av) in amap {
                    let app_name = yaml_str(ak);
                    let app_map = av.as_mapping().expect("app entry must be mapping");
                    let slug = app_map.get("slug").map(yaml_str).unwrap_or_default();
                    let mut fields = Vec::new();
                    if let Some(fmap) = app_map
                        .get("fields")
                        .and_then(serde_norway::Value::as_mapping)
                    {
                        for (fk, fv) in fmap {
                            let fkey = yaml_str(fk);
                            let fm = fv.as_mapping().expect("field entry must be mapping");
                            fields.push((
                                fkey,
                                FieldSpec {
                                    json: fm.get("json").map(yaml_str).unwrap_or_default(),
                                    env: yaml_str_list(fm.get("env")),
                                },
                            ));
                        }
                    }
                    let aspec = AppSpec {
                        slug,
                        fields,
                        other_env: yaml_str_list(app_map.get("other_env")),
                        on_env: yaml_str_pairs(app_map.get("on_env")),
                        unusable: app_map.get("unusable").map(yaml_str).unwrap_or_default(),
                        note: app_map.get("note").map(yaml_str).unwrap_or_default(),
                        missing_note: app_map
                            .get("missing_note")
                            .map(yaml_str)
                            .unwrap_or_default(),
                    };
                    apps_by_name.insert(app_name.clone(), apps.len());
                    apps.push((app_name, aspec));
                }
            }
            let spec = ToolSpec {
                name,
                stop,
                markers,
                apps,
                apps_by_name,
                ignore_env: yaml_str_list(tmap.get("ignore_env")),
                ignore_json: yaml_str_list(tmap.get("ignore_json")),
                not_carried: yaml_str_pairs(tmap.get("not_carried")),
            };
            tools_by_name.insert(tool_key.clone(), tools.len());
            tools.push((tool_key, spec));
        }
        SourcesFile {
            tools,
            tools_by_name,
        }
    })
}

// --- Parsing & detection (`internal/importers/read.go`) ---

#[derive(Clone, Default)]
struct ReadValue {
    text: String,
    retype: bool,
}

impl ReadValue {
    /// Whether the file says something here: not a blank or an untouched placeholder.
    fn is_filled(&self) -> bool {
        self.retype || !is_placeholder(&self.text)
    }
}

impl std::fmt::Debug for ReadValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadValue")
            .field(
                "text",
                &if self.text.is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .field("retype", &self.retype)
            .finish()
    }
}

#[derive(Default)]
struct EnvMap {
    keys: Vec<String>,
    values: HashMap<String, ReadValue>,
}

impl EnvMap {
    fn set(&mut self, key: String, val: ReadValue) {
        if !self.values.contains_key(&key) {
            self.keys.push(key.clone());
        }
        self.values.insert(key, val);
    }

    /// Add a value of a further file. A blank or a placeholder never hides a filled value.
    fn merge(&mut self, key: &str, val: &ReadValue) {
        if val.is_filled() || !self.get(key).is_some_and(ReadValue::is_filled) {
            self.set(key.to_owned(), val.clone());
        }
    }

    fn get(&self, key: &str) -> Option<&ReadValue> {
        self.values.get(key)
    }
}

impl std::fmt::Debug for EnvMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let keys: Vec<&str> = self.keys.iter().map(String::as_str).collect();
        f.debug_struct("EnvMap")
            .field("keys", &keys)
            .field("value_count", &self.values.len())
            .finish()
    }
}

struct FileSettings {
    name: String,
    kind: &'static str, // "json" | "env" | "devices" | "proxies"
    env: EnvMap,
    json: Option<serde_json::Map<String, JsonValue>>,
    extra_lines: usize,
}

impl std::fmt::Debug for FileSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let json_keys = self
            .json
            .as_ref()
            .map(|m| m.keys().map(String::as_str).collect::<Vec<_>>());
        f.debug_struct("FileSettings")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("env", &self.env)
            .field("json_keys", &json_keys)
            .field("extra_lines", &self.extra_lines)
            .finish()
    }
}

/// Split lines like Python's `str.splitlines` (`internal/importers/read.go:106-131`).
fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut iter = text.char_indices().peekable();
    while let Some((i, ch)) = iter.next() {
        match ch {
            '\n' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{0085}' | '\u{2028}'
            | '\u{2029}' => {
                lines.push(&text[start..i]);
                start = i + ch.len_utf8();
            }
            '\r' => {
                lines.push(&text[start..i]);
                let mut next_start = i + 1;
                if let Some(&(_, '\n')) = iter.peek() {
                    iter.next();
                    next_start += 1;
                }
                start = next_start;
            }
            _ => {}
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

fn check_text(name: &str, content: &str, locale: &str) -> Result<String, String> {
    if content.contains('\0') {
        return Err(i18n::t(
            locale,
            "go.importers.refuse.notText",
            &[("name", name)],
        ));
    }
    let trimmed = content.trim_start_matches('\u{feff}');
    if trimmed
        .trim_start_matches(char::is_whitespace)
        .starts_with(M4B_ENCRYPTED_PREFIX)
    {
        return Err(i18n::t(
            locale,
            "go.importers.refuse.m4bEncrypted",
            &[("name", name)],
        ));
    }
    let lines = split_lines(trimmed);
    if lines.len() > MAX_LINES {
        let max_s = MAX_LINES.to_string();
        return Err(i18n::t(
            locale,
            "go.importers.refuse.tooManyLines",
            &[("name", name), ("max", &max_s)],
        ));
    }
    for line in lines {
        if line.len() > MAX_LINE_BYTES {
            let max_kb = (MAX_LINE_BYTES / 1024).to_string();
            return Err(i18n::t(
                locale,
                "go.importers.refuse.longLine",
                &[("name", name), ("max", &max_kb)],
            ));
        }
    }
    Ok(trimmed.to_owned())
}

fn strip_inline_comment(raw: &str) -> &str {
    let mut prev_idx = 0usize;
    let mut prev_space = false;
    for (i, ch) in raw.char_indices() {
        if ch == '#' && prev_space {
            return &raw[..prev_idx];
        }
        prev_idx = i;
        prev_space = ch.is_whitespace();
    }
    raw
}

fn read_env_value(raw: &str, shell: bool) -> ReadValue {
    let raw = raw.trim();
    if raw.is_empty() {
        return ReadValue::default();
    }
    let retype = ReadValue {
        text: String::new(),
        retype: true,
    };
    let bytes = raw.as_bytes();
    if bytes[0] == b'\'' {
        let Some(rel) = raw[1..].find('\'') else {
            return retype;
        };
        let end = rel + 1;
        if !strip_inline_comment(&raw[end + 1..]).trim().is_empty() {
            return retype;
        }
        return ReadValue {
            text: raw[1..end].to_owned(),
            retype: false,
        };
    }
    if bytes[0] == b'"' {
        let mut end = 1usize;
        while end < bytes.len() {
            if bytes[end] == b'\\' {
                end += 2;
                continue;
            }
            if bytes[end] == b'"' {
                break;
            }
            end += 1;
        }
        if end >= bytes.len() || !strip_inline_comment(&raw[end + 1..]).trim().is_empty() {
            return retype;
        }
        let inner = &raw[1..end];
        if inner.chars().any(|c| matches!(c, '$' | '`' | '\\')) {
            return retype;
        }
        return ReadValue {
            text: inner.to_owned(),
            retype: false,
        };
    }
    let value = strip_inline_comment(raw).trim();
    let special = if shell { SHELL_SPECIAL } else { "$`" };
    if value.chars().any(|c| special.contains(c)) {
        return retype;
    }
    ReadValue {
        text: value.to_owned(),
        retype: false,
    }
}

fn parse_env(text: &str, shell: bool) -> EnvMap {
    let mut env = EnvMap::default();
    for line in split_lines(text) {
        let mut stripped = line.trim();
        if stripped.is_empty() || stripped.starts_with('#') {
            continue;
        }
        if let Some(rest) = stripped.strip_prefix("export ") {
            stripped = rest.trim_start();
        }
        let Some((key_raw, raw)) = stripped.split_once('=') else {
            continue;
        };
        let key = key_raw.trim();
        if !key_re().is_match(key) {
            continue;
        }
        let mut value = read_env_value(raw, shell);
        if !value.retype && value.text.len() > MAX_VALUE_BYTES {
            value = ReadValue {
                text: String::new(),
                retype: true,
            };
        }
        env.set(key.to_owned(), value);
    }
    env
}

/// Streaming JSON decoder enforcing [`MAX_JSON_DEPTH`] and [`MAX_JSON_KEYS`] DURING
/// decoding — counting duplicate object keys and overwritten subtrees before they collapse
/// (`internal/importers/read.go:251-342`).
struct CountingJsonSeed<'a> {
    depth: usize,
    keys: &'a mut usize,
    limit_err: &'a mut Option<String>,
    name: &'a str,
    locale: &'a str,
}

impl<'de> serde::de::DeserializeSeed<'de> for CountingJsonSeed<'_> {
    type Value = JsonValue;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if self.depth > MAX_JSON_DEPTH {
            if self.limit_err.is_none() {
                *self.limit_err = Some(i18n::t(
                    self.locale,
                    "go.importers.refuse.tooDeep",
                    &[("name", self.name)],
                ));
            }
            return Err(serde::de::Error::custom("json depth limit exceeded"));
        }
        deserializer.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for CountingJsonSeed<'_> {
    type Value = JsonValue;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(JsonValue::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(JsonValue::Number(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(JsonValue::Number(v.into()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
        Ok(serde_json::Number::from_f64(v)
            .map(JsonValue::Number)
            .unwrap_or(JsonValue::Null))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(JsonValue::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(JsonValue::String(v))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(JsonValue::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(JsonValue::Null)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        let mut arr = Vec::new();
        while let Some(elem) = seq.next_element_seed(CountingJsonSeed {
            depth: self.depth + 1,
            keys: self.keys,
            limit_err: self.limit_err,
            name: self.name,
            locale: self.locale,
        })? {
            arr.push(elem);
        }
        Ok(JsonValue::Array(arr))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        let mut obj = serde_json::Map::new();
        while let Some(k) = map.next_key::<String>()? {
            *self.keys += 1;
            if *self.keys > MAX_JSON_KEYS {
                let max_s = MAX_JSON_KEYS.to_string();
                if self.limit_err.is_none() {
                    *self.limit_err = Some(i18n::t(
                        self.locale,
                        "go.importers.refuse.tooManyKeys",
                        &[("name", self.name), ("max", &max_s)],
                    ));
                }
                return Err(serde::de::Error::custom("json key limit exceeded"));
            }
            let v = map.next_value_seed(CountingJsonSeed {
                depth: self.depth + 1,
                keys: self.keys,
                limit_err: self.limit_err,
                name: self.name,
                locale: self.locale,
            })?;
            obj.insert(k, v);
        }
        Ok(JsonValue::Object(obj))
    }
}

fn parse_json(
    name: &str,
    text: &str,
    locale: &str,
) -> Result<serde_json::Map<String, JsonValue>, String> {
    let mut keys = 0usize;
    let mut limit_err: Option<String> = None;
    let mut de = serde_json::Deserializer::from_str(text);
    let seed = CountingJsonSeed {
        depth: 0,
        keys: &mut keys,
        limit_err: &mut limit_err,
        name,
        locale,
    };
    let val = match serde::de::DeserializeSeed::deserialize(seed, &mut de) {
        Ok(v) => {
            if de.end().is_err() {
                return Err(i18n::t(
                    locale,
                    "go.importers.refuse.badJSON",
                    &[("name", name)],
                ));
            }
            v
        }
        Err(_) => {
            if let Some(err) = limit_err {
                return Err(err);
            }
            return Err(i18n::t(
                locale,
                "go.importers.refuse.badJSON",
                &[("name", name)],
            ));
        }
    };
    match val {
        JsonValue::Object(map) => Ok(map),
        _ => Err(i18n::t(
            locale,
            "go.importers.refuse.notObject",
            &[("name", name)],
        )),
    }
}

fn is_proxy_line(line: &str) -> bool {
    let Some((scheme, rest)) = line.split_once("://") else {
        return false;
    };
    !rest.is_empty() && proxy_scheme_re().is_match(scheme) && !rest.chars().any(char::is_whitespace)
}

fn state_file(name: &str, text: &str) -> Option<FileSettings> {
    let lines: Vec<&str> = split_lines(text)
        .into_iter()
        .map(str::trim)
        .filter(|ln| !ln.is_empty() && !ln.starts_with('#'))
        .collect();
    if lines.is_empty() {
        return None;
    }
    if lines.iter().all(|ln| earnapp_line_re().is_match(ln)) {
        let mut env = EnvMap::default();
        let cap = earnapp_line_re().captures(lines[0])?;
        env.set(
            "earnapp.txt".to_owned(),
            ReadValue {
                text: cap[1].to_owned(),
                retype: false,
            },
        );
        return Some(FileSettings {
            name: name.to_owned(),
            kind: "devices",
            env,
            json: None,
            extra_lines: lines.len() - 1,
        });
    }
    if lines.iter().all(|ln| hex64_re().is_match(ln)) {
        let mut env = EnvMap::default();
        env.set(
            "proxyrack.txt".to_owned(),
            ReadValue {
                text: lines[0].to_owned(),
                retype: false,
            },
        );
        return Some(FileSettings {
            name: name.to_owned(),
            kind: "devices",
            env,
            json: None,
            extra_lines: lines.len() - 1,
        });
    }
    if lines.iter().all(|ln| is_proxy_line(ln)) {
        return Some(FileSettings {
            name: name.to_owned(),
            kind: "proxies",
            env: EnvMap::default(),
            json: None,
            extra_lines: lines.len(),
        });
    }
    None
}

fn clean_name(name: &str, index: usize) -> String {
    let fallback = format!("file {index}");
    if name.trim().is_empty() {
        return fallback;
    }
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_LEN)
        .collect();
    if cleaned.is_empty() {
        fallback
    } else {
        cleaned
    }
}

fn guess_tool_env(env: &EnvMap) -> &'static str {
    let src = load_sources();
    let mut hits: BTreeSet<&str> = BTreeSet::new();
    for (tool_key, spec) in &src.tools {
        for k in &spec.markers.keys {
            if env.get(k).is_some() {
                hits.insert(tool_key.as_str());
            }
        }
        for (k, want) in &spec.markers.values {
            if let Some(got) = env.get(k)
                && got.text.trim().eq_ignore_ascii_case(want)
            {
                hits.insert(tool_key.as_str());
            }
        }
    }
    match hits.len() {
        0 => "",
        1 => match *hits.iter().next().unwrap() {
            "money4band" => "money4band",
            "cashfactory" => "cashfactory",
            "internetincome" => "internetincome",
            _ => "",
        },
        _ => "ambiguous",
    }
}

fn file_tool(fs: &FileSettings) -> &'static str {
    match fs.kind {
        "json" => {
            if fs
                .json
                .as_ref()
                .and_then(|j| j.get("apps"))
                .is_some_and(JsonValue::is_object)
            {
                "money4band"
            } else {
                ""
            }
        }
        "devices" => "internetincome",
        "proxies" => "",
        _ => guess_tool_env(&fs.env),
    }
}

fn read_files(
    files: &[ImportFile],
    source: &str,
    locale: &str,
) -> Result<Vec<FileSettings>, String> {
    if files.is_empty() {
        return Err(i18n::t(locale, "go.importers.refuse.noFiles", &[]));
    }
    if files.len() > MAX_FILES {
        let max_s = MAX_FILES.to_string();
        return Err(i18n::t(
            locale,
            "go.importers.refuse.tooManyFiles",
            &[("max", &max_s)],
        ));
    }
    let mut total = 0usize;
    let mut checked: Vec<(String, String)> = Vec::with_capacity(files.len());
    for (i, f) in files.iter().enumerate() {
        let name = clean_name(&f.name, i + 1);
        total += f.content.len();
        if total > MAX_TOTAL_BYTES {
            let max_kb = (MAX_TOTAL_BYTES / 1024).to_string();
            return Err(i18n::t(
                locale,
                "go.importers.refuse.tooLarge",
                &[("max", &max_kb)],
            ));
        }
        let text = check_text(&name, &f.content, locale)?;
        checked.push((name, text));
    }

    let shell = source == "internetincome";
    let mut result: Vec<FileSettings> = Vec::with_capacity(checked.len());
    let mut env_indices: Vec<(usize, String)> = Vec::new();

    for (name, text) in checked {
        if text.trim_start().starts_with('{') {
            let obj = parse_json(&name, &text, locale)?;
            result.push(FileSettings {
                name,
                kind: "json",
                env: EnvMap::default(),
                json: Some(obj),
                extra_lines: 0,
            });
            continue;
        }
        if let Some(st) = state_file(&name, &text) {
            result.push(st);
            continue;
        }
        let fs = FileSettings {
            name,
            kind: "env",
            env: parse_env(&text, shell),
            json: None,
            extra_lines: 0,
        };
        env_indices.push((result.len(), text));
        result.push(fs);
    }

    if !shell && source == "auto" && result.iter().any(|fs| file_tool(fs) == "internetincome") {
        for (idx, text) in env_indices {
            result[idx].env = parse_env(&text, true);
        }
    }

    Ok(result)
}

fn detect_source(files: &[FileSettings], source: &str, locale: &str) -> Result<String, String> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for fs in files {
        let t = file_tool(fs);
        if !t.is_empty() {
            seen.insert(t);
        }
    }
    if seen.contains("ambiguous") {
        return Err(i18n::t(locale, "go.importers.refuse.ambiguous", &[]));
    }
    let src = load_sources();
    if is_source(source) {
        let mut others: Vec<&str> = seen.iter().copied().filter(|&t| t != source).collect();
        others.sort_unstable();
        if let Some(&other) = others.first() {
            let found_name = src.tool(other).map(|t| t.name.as_str()).unwrap_or(other);
            let chosen_name = src.tool(source).map(|t| t.name.as_str()).unwrap_or(source);
            return Err(i18n::t(
                locale,
                "go.importers.refuse.otherTool",
                &[("found", found_name), ("chosen", chosen_name)],
            ));
        }
        return Ok(source.to_owned());
    }
    if seen.len() > 1 {
        return Err(i18n::t(locale, "go.importers.refuse.mixed", &[]));
    }
    if let Some(&t) = seen.iter().next() {
        return Ok(t.to_owned());
    }
    Err(i18n::t(locale, "go.importers.refuse.unknownTool", &[]))
}

// --- Preview building (`internal/importers/preview.go`) ---

/// Whether `text` is blank or an untouched template placeholder (`internal/importers/preview.go:84-86`).
pub fn is_placeholder(text: &str) -> bool {
    text.trim().is_empty() || placeholder_re().is_match(text)
}

/// Simple glob matching matching Go `path.Match` for `*` and `?` patterns in `sources.yml`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn matches_any(key: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| glob_match(p, key))
}

fn not_carried_reason<'a>(key: &str, spec: &'a ToolSpec) -> &'a str {
    for (pattern, reason) in &spec.not_carried {
        if glob_match(pattern, key) {
            return reason.as_str();
        }
    }
    ""
}

fn json_truthy(v: Option<&JsonValue>) -> bool {
    match v {
        None | Some(JsonValue::Null) => false,
        Some(JsonValue::Bool(b)) => *b,
        Some(JsonValue::String(s)) => !s.is_empty(),
        Some(JsonValue::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(JsonValue::Array(a)) => !a.is_empty(),
        Some(JsonValue::Object(m)) => !m.is_empty(),
    }
}

fn json_leaf(v: Option<&JsonValue>) -> Option<String> {
    match v {
        Some(JsonValue::String(s)) => Some(s.clone()),
        Some(JsonValue::Number(n)) => {
            let s = n.to_string();
            if s.contains(['.', 'e', 'E']) {
                None
            } else {
                Some(s)
            }
        }
        _ => None,
    }
}

#[derive(Clone)]
struct FoundApp<'a> {
    name: String,
    spec: &'a AppSpec,
    values: HashMap<String, ReadValue>,
    enabled: bool,
}

fn apps_from_json<'a>(
    files: &[FileSettings],
    spec: &'a ToolSpec,
    skipped: &mut Vec<SkippedSetting>,
    locale: &str,
) -> Vec<FoundApp<'a>> {
    let mut found = Vec::new();
    for fs in files {
        if fs.kind != "json" {
            continue;
        }
        let Some(ref data) = fs.json else {
            continue;
        };
        for (top, node) in data {
            if top == "apps" || spec.ignore_json.iter().any(|ig| ig == top) {
                continue;
            }
            if top == "proxies" || top == "notifications" {
                let Some(obj) = node.as_object() else {
                    continue;
                };
                if !json_truthy(obj.get("enabled")) {
                    continue;
                }
            }
            let reason = not_carried_reason(top, spec);
            let reason = if reason.is_empty() {
                i18n::t(locale, "go.importers.skip.unread", &[])
            } else {
                reason.to_owned()
            };
            skipped.push(SkippedSetting {
                key: top.clone(),
                reason,
            });
        }
        let Some(apps) = data.get("apps").and_then(JsonValue::as_object) else {
            continue;
        };
        for (app_name, conf_val) in apps {
            let Some(conf) = conf_val.as_object() else {
                continue;
            };
            let Some(&app_idx) = spec.apps_by_name.get(app_name) else {
                let key: String = app_name.chars().take(80).collect();
                skipped.push(SkippedSetting {
                    key,
                    reason: i18n::t(locale, "go.importers.skip.noService", &[]),
                });
                continue;
            };
            let aspec = &spec.apps[app_idx].1;
            let mut values = HashMap::new();
            for (env_key, src) in &aspec.fields {
                if src.json.is_empty() {
                    continue;
                }
                let Some(text) = json_leaf(conf.get(&src.json)) else {
                    continue;
                };
                if text.len() > MAX_VALUE_BYTES {
                    values.insert(
                        env_key.clone(),
                        ReadValue {
                            text: String::new(),
                            retype: true,
                        },
                    );
                } else {
                    values.insert(
                        env_key.clone(),
                        ReadValue {
                            text,
                            retype: false,
                        },
                    );
                }
            }
            let enabled = conf
                .get("enabled")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let mut has_value = false;
            for (k, v) in conf {
                if k != "enabled"
                    && let Some(text) = json_leaf(Some(v))
                    && !is_placeholder(&text)
                {
                    has_value = true;
                }
            }
            if !enabled && !has_value {
                continue;
            }
            found.push(FoundApp {
                name: app_name.clone(),
                spec: aspec,
                values,
                enabled,
            });
        }
    }
    found
}

fn apps_from_env<'a>(
    files: &[FileSettings],
    spec: &'a ToolSpec,
    skipped: &mut Vec<SkippedSetting>,
    locale: &str,
) -> Vec<FoundApp<'a>> {
    let mut env = EnvMap::default();
    for fs in files {
        if fs.kind == "env" || fs.kind == "devices" {
            for k in &fs.env.keys {
                if let Some(v) = fs.env.values.get(k) {
                    env.merge(k, v);
                }
            }
        }
        if fs.kind == "proxies" {
            let reason = not_carried_reason("proxies.txt", spec);
            let reason = if reason.is_empty() {
                i18n::t(locale, "go.importers.skip.proxies", &[])
            } else {
                reason.to_owned()
            };
            skipped.push(SkippedSetting {
                key: fs.name.clone(),
                reason,
            });
        }
    }
    let mut claimed: HashSet<String> = HashSet::new();
    let mut found = Vec::new();
    for (app_name, aspec) in &spec.apps {
        let mut values = HashMap::new();
        let mut own: Vec<&str> = Vec::new();
        for (env_key, fspec) in &aspec.fields {
            for alias in &fspec.env {
                own.push(alias.as_str());
            }
            let mut given = fspec.env.iter().filter_map(|alias| env.get(alias));
            let first = given.clone().next();
            if let Some(v) = given.find(|v| v.is_filled()).or(first) {
                values.insert(env_key.clone(), v.clone());
            }
        }
        for other in &aspec.other_env {
            own.push(other.as_str());
        }
        let mut on = false;
        for (key, want) in &aspec.on_env {
            if let Some(got) = env.get(key)
                && (want == "*" || got.text.trim().eq_ignore_ascii_case(want))
            {
                on = true;
            }
            claimed.insert(key.clone());
        }
        for k in &own {
            claimed.insert((*k).to_owned());
        }
        let has_value = own
            .iter()
            .any(|k| env.get(k).is_some_and(ReadValue::is_filled));
        if on || has_value {
            found.push(FoundApp {
                name: app_name.clone(),
                spec: aspec,
                values,
                enabled: true,
            });
        }
    }
    for key in &env.keys {
        if claimed.contains(key) || matches_any(key, &spec.ignore_env) {
            continue;
        }
        let Some(value) = env.values.get(key) else {
            continue;
        };
        if !value.retype {
            let t = value.text.trim().to_ascii_lowercase();
            if t.is_empty() || t == "false" {
                continue;
            }
        }
        let reason = not_carried_reason(key, spec);
        let reason = if reason.is_empty() {
            i18n::t(locale, "go.importers.skip.unread", &[])
        } else {
            reason.to_owned()
        };
        skipped.push(SkippedSetting {
            key: key.clone(),
            reason,
        });
    }
    found
}

/// The app the files describe for `slug`, and whether its values come from more than one of
/// `apps` (one per JSON file, one for all env files). The first with a filled value counts;
/// what it leaves blank is taken from the others.
fn merged_app<'a>(apps: &[FoundApp<'a>], slug: &str) -> Option<(FoundApp<'a>, bool)> {
    let same = || apps.iter().filter(|a| a.spec.slug == slug);
    let filled = |a: &&FoundApp<'_>| a.values.values().any(ReadValue::is_filled);
    let mut app = same().find(filled).or_else(|| same().next())?.clone();
    let mut mixed = false;
    for other in same().filter(|a| a.name == app.name) {
        for (key, value) in &other.values {
            if value.is_filled() && !app.values.get(key).is_some_and(ReadValue::is_filled) {
                app.values.insert(key.clone(), value.clone());
                mixed = true;
            }
        }
    }
    Some((app, mixed))
}

/// The fields of `app` that the files give different values, under one name or several.
/// Taking either value could pair one account's email with another's password.
/// `mixed` says that `app` holds values of a JSON file beside values of another file.
fn conflicting_fields<'a>(files: &[FileSettings], app: &FoundApp<'a>, mixed: bool) -> Vec<&'a str> {
    let mut out = Vec::new();
    for (key, field) in &app.spec.fields {
        let mut texts: BTreeSet<String> = BTreeSet::new();
        let (mut env_text, mut env_unread, mut json_unread) = (false, false, false);
        for fs in files {
            let conf = fs
                .json
                .as_ref()
                .and_then(|data| data.get("apps")?.get(&app.name)?.as_object());
            let value = conf.and_then(|c| c.get(&field.json));
            match json_leaf(value) {
                Some(text) if !is_placeholder(&text) => {
                    texts.insert(text);
                }
                Some(_) => {}
                None if matches!(value, None | Some(JsonValue::Null)) => {}
                // The file does say something here.
                None => json_unread = true,
            }
            for value in field.env.iter().filter_map(|alias| fs.env.get(alias)) {
                if value.retype {
                    env_unread = true;
                } else if !is_placeholder(&value.text) {
                    env_text = true;
                    texts.insert(value.text.clone());
                }
            }
        }
        // A value that cannot be read beside one that can is not known to be the same.
        // A JSON value counts here only where the row takes values of other files too.
        if texts.len() > 1
            || (json_unread && !texts.is_empty())
            || (env_unread && (env_text || (mixed && !texts.is_empty())))
        {
            out.push(key.as_str());
        }
    }
    out
}

fn is_retired(status: &str) -> bool {
    matches!(status, "broken" | "dead" | "dropped" | "retired")
}

fn build_row(
    app: &FoundApp<'_>,
    svc: &ImportCatalogService,
    extra: Option<&BTreeMap<String, String>>,
    locale: &str,
) -> ImportRow {
    let name = if svc.name.is_empty() {
        svc.slug.clone()
    } else {
        svc.name.clone()
    };
    let mut row = ImportRow {
        slug: svc.slug.clone(),
        name,
        app: app.name.clone(),
        selected: app.enabled,
        off_in_source: !app.enabled,
        state: String::new(),
        reason: String::new(),
        fields: Vec::new(),
        existing: ExistingState::default(),
        env: BTreeMap::new(),
    };
    if !app.spec.unusable.is_empty() {
        row.state = ROW_UNUSABLE.to_owned();
        row.reason = app.spec.unusable.clone();
        row.selected = false;
        return row;
    }
    if is_retired(&svc.status) {
        row.state = ROW_NOT_DEPLOYABLE.to_owned();
        row.reason = i18n::t(locale, "go.importers.row.retired", &[]);
        row.selected = false;
        return row;
    }
    if svc.manual_only {
        row.state = ROW_NOT_DEPLOYABLE.to_owned();
        row.reason = i18n::t(locale, "go.importers.row.manual", &[]);
        row.selected = false;
        return row;
    }

    let docker_env: HashMap<&str, &ImportCatalogEnvVar> =
        svc.env.iter().map(|v| (v.key.as_str(), v)).collect();
    let mut keys: Vec<String> = app.spec.fields.iter().map(|(k, _)| k.clone()).collect();
    for v in &svc.env {
        if v.required && v.default.is_empty() && !keys.iter().any(|k| k == &v.key) {
            keys.push(v.key.clone());
        }
    }

    let mut any_invalid = false;
    let mut any_missing_required = false;
    for key in keys {
        let fallback_var = ImportCatalogEnvVar {
            key: key.clone(),
            ..ImportCatalogEnvVar::default()
        };
        let v = docker_env
            .get(key.as_str())
            .copied()
            .unwrap_or(&fallback_var);
        let typed = extra
            .and_then(|m| m.get(&key))
            .map(|s| s.trim())
            .unwrap_or("");
        let (mut text, mut state) = if !typed.is_empty() {
            if typed.len() > MAX_VALUE_BYTES {
                (String::new(), FIELD_INVALID)
            } else {
                (typed.to_owned(), FIELD_IMPORTED)
            }
        } else {
            match app.values.get(&key) {
                None => (String::new(), FIELD_MISSING),
                Some(val) if val.retype => (String::new(), FIELD_RETYPE),
                Some(val) if is_placeholder(&val.text) => (String::new(), FIELD_PLACEHOLDER),
                Some(val) if val.text.trim() != val.text => (String::new(), FIELD_RETYPE),
                Some(val) => (val.text.clone(), FIELD_IMPORTED),
            }
        };
        if !text.is_empty() && (!v.accepts_value(&text) || text.contains('\0')) {
            state = FIELD_INVALID;
        }
        let label = if v.label.is_empty() {
            key.clone()
        } else {
            v.label.clone()
        };
        let value_shown = if v.secret {
            String::new()
        } else {
            std::mem::take(&mut text)
        };
        // Keep text for env if secret (was not taken) or clone from value_shown.
        let env_val = if v.secret { text } else { value_shown.clone() };
        let f = ImportField {
            key: key.clone(),
            label,
            secret: v.secret,
            required: v.required,
            state: state.to_owned(),
            pattern: v.pattern.clone(),
            value: value_shown,
        };
        if state == FIELD_IMPORTED {
            row.env.insert(key, env_val);
        }
        if state == FIELD_INVALID {
            any_invalid = true;
        } else if state != FIELD_IMPORTED && f.required {
            any_missing_required = true;
        }
        row.fields.push(f);
    }

    if any_invalid {
        row.state = ROW_INVALID.to_owned();
        row.reason = i18n::t(locale, "go.importers.row.invalid", &[]);
    } else if any_missing_required {
        row.state = ROW_MISSING_FIELDS.to_owned();
        row.reason = i18n::t(locale, "go.importers.row.missing", &[]);
    } else {
        row.state = ROW_READY.to_owned();
    }
    if !app.spec.note.is_empty() {
        row.reason = app.spec.note.clone();
    } else if row.state == ROW_MISSING_FIELDS && !app.spec.missing_note.is_empty() {
        row.reason = app.spec.missing_note.clone();
    }
    if row.off_in_source && row.state == ROW_READY {
        row.reason = i18n::t(locale, "go.importers.row.disabled", &[]);
    }
    row
}

/// Run the pure importer pipeline: read files, detect tool, and build preview
/// (`internal/importers/preview.go:458-474`).
pub fn run_import<F>(
    files: &[ImportFile],
    source: &str,
    get_service: F,
    extra: Option<&BTreeMap<String, BTreeMap<String, String>>>,
    locale: &str,
) -> Result<ImportPreview, String>
where
    F: Fn(&str) -> Option<ImportCatalogService>,
{
    let source = if source.is_empty() { "auto" } else { source };
    if source != "auto" && !is_source(source) {
        return Err(i18n::t(locale, "go.importers.refuse.unknownSource", &[]));
    }
    let read = read_files(files, source, locale)?;
    let detected = detect_source(&read, source, locale)?;
    let src = load_sources();
    let spec = src
        .tool(&detected)
        .ok_or_else(|| i18n::t(locale, "go.importers.refuse.unknownTool", &[]))?;

    let mut skipped = Vec::new();
    let mut apps = apps_from_json(&read, spec, &mut skipped, locale);
    apps.extend(apps_from_env(&read, spec, &mut skipped, locale));

    let mut rows_by_slug: HashMap<String, ImportRow> = HashMap::new();
    for found in &apps {
        let slug = &found.spec.slug;
        if rows_by_slug.contains_key(slug) {
            continue;
        }
        let Some((app, mixed)) = merged_app(&apps, slug) else {
            continue;
        };
        let Some(svc) = get_service(slug) else {
            continue;
        };
        if svc.custom {
            continue;
        }
        let mut row = build_row(&app, &svc, extra.and_then(|e| e.get(slug)), locale);
        let differ = conflicting_fields(&read, &app, mixed);
        if !differ.is_empty() && !matches!(row.state.as_str(), ROW_UNUSABLE | ROW_NOT_DEPLOYABLE) {
            let labels: Vec<&str> = row
                .fields
                .iter()
                .filter(|f| differ.contains(&f.key.as_str()))
                .map(|f| f.label.as_str())
                .collect();
            row.reason = format!(
                "The files give more than one value for: {}. They could belong to different accounts. Keep the values of one account in the files and add them again.",
                labels.join(", ")
            );
            row.state = ROW_UNUSABLE.to_owned();
            row.selected = false;
            row.fields.clear();
            row.env.clear();
        }
        rows_by_slug.insert(slug.clone(), row);
    }
    let mut rows: Vec<ImportRow> = rows_by_slug.into_values().collect();
    rows.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.slug.cmp(&b.slug))
    });

    let mut notices = vec![spec.stop.clone()];
    let proxies_skip_msg = i18n::t(locale, "go.importers.skip.proxies", &[]);
    if skipped
        .iter()
        .any(|s| s.reason.contains("Proxies") || s.reason == proxies_skip_msg)
    {
        notices.push(i18n::t(locale, "go.importers.notice.proxies", &[]));
    }
    for fs in &read {
        if fs.kind == "devices" && fs.extra_lines > 0 {
            let count_s = fs.extra_lines.to_string();
            notices.push(i18n::t(
                locale,
                "go.importers.notice.extraDevices",
                &[("name", &fs.name), ("count", &count_s)],
            ));
        }
    }

    Ok(ImportPreview {
        source: detected,
        source_name: spec.name.clone(),
        rows,
        not_imported: skipped,
        notices,
    })
}

// --- Desktop bindings (`importers_binding.go:40-153`) ---

/// Host trait supplying catalog lookup, deployment status, credential validation/storage,
/// and removed-mark clearing for B08/B09 bindings.
pub trait ImportHost {
    fn get_service(&self, slug: &str) -> Option<ImportCatalogService>;
    fn is_deployed(&self, slug: &str) -> bool;
    fn validate_credentials(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), String>;
    /// Save while `AppContext::with_explicit_credential_saves_lock` is held.
    /// Implementations must use an unlocked store write helper and must not
    /// reacquire the explicit-save mutex.
    fn save_credentials(&self, slug: &str, values: &BTreeMap<String, String>)
    -> Result<(), String>;
    fn clear_removed_mark(&self, slug: &str);
}

/// B08: `PreviewImport` binding (`importers_binding.go:40-57`).
///
/// Dry run: parses files, checks against the catalog, populates `existing` flags, and
/// strips `row.env` before returning. Nothing is saved, run, or fetched.
pub fn preview_import(
    app: &impl AppContext,
    host: &impl ImportHost,
    req: &ImportRequest,
) -> Result<ImportPreview, String> {
    app.ready()?;
    let locale = app.locale();
    let mut preview = run_import(
        &req.files,
        &req.source,
        |slug| host.get_service(slug),
        None,
        &locale,
    )?;
    for row in &mut preview.rows {
        let configured = app
            .credentials(&row.slug)
            .is_ok_and(|stored| !stored.is_empty());
        row.existing = ExistingState {
            configured,
            deployed: host.is_deployed(&row.slug),
        };
        row.env.clear();
    }
    Ok(preview)
}

/// B09: `ApplyImport` binding (`importers_binding.go:66-153`).
///
/// Validates EVERY ticked service before writing ANY credential. Never overwrites a
/// non-empty stored field; refuses if an existing differing field sits beside a newly
/// filled field (would mix credentials from two different accounts).
pub fn apply_import(
    app: &impl AppContext,
    host: &impl ImportHost,
    req: &ImportApplyRequest,
) -> Result<ImportResult, (ImportResult, String)> {
    let empty = ImportResult::default();
    if let Err(err) = app.ready() {
        return Err((empty, err));
    }
    let locale = app.locale();
    if req.slugs.is_empty() {
        return Err((empty, i18n::t(&locale, "go.app.import.chooseOne", &[])));
    }
    let preview = run_import(
        &req.files,
        &req.source,
        |slug| host.get_service(slug),
        Some(&req.extra),
        &locale,
    )
    .map_err(|e| (ImportResult::default(), e))?;

    let by_slug: HashMap<&str, &ImportRow> =
        preview.rows.iter().map(|r| (r.slug.as_str(), r)).collect();

    struct Pending {
        slug: String,
        expected_stored: BTreeMap<String, String>,
        values: BTreeMap<String, String>,
        kept: Vec<String>,
    }
    struct LockedOutcome {
        result: ImportResult,
        clear_removed: Vec<String>,
        error: Option<String>,
    }

    // Keep one explicit-save lock across validation and every credential write. This
    // closes the read/write race and lets the save counter advance only after success.
    let outcome = app
        .with_explicit_credential_saves_lock(|saves| {
            let mut todo: Vec<Pending> = Vec::new();
            let mut seen: HashSet<&str> = HashSet::new();

            for slug in &req.slugs {
                if !seen.insert(slug.as_str()) {
                    continue;
                }
                let Some(&row) = by_slug.get(slug.as_str()) else {
                    let short: String = slug.chars().take(60).collect();
                    return Err(i18n::t(
                        &locale,
                        "go.app.import.notInFiles",
                        &[("slug", &short)],
                    ));
                };
                if row.state != ROW_READY {
                    return Err(i18n::t(
                        &locale,
                        "go.app.import.notReady",
                        &[("name", &row.name), ("reason", &row.reason)],
                    ));
                }
                let stored = app.credentials(slug).map_err(|e| {
                    let prefix =
                        i18n::t(&locale, "go.app.import.readFailed", &[("name", &row.name)]);
                    format!("{prefix}: {e}")
                })?;
                let expected_stored = stored.clone();
                let mut merged = stored;
                let mut kept: Vec<String> = Vec::new();
                let mut filled = false;
                for (k, v) in &row.env {
                    if let Some(existing) = merged.get(k)
                        && !existing.is_empty()
                    {
                        if existing != v {
                            kept.push(k.clone());
                        }
                        continue;
                    }
                    merged.insert(k.clone(), v.clone());
                    filled = true;
                }
                kept.sort();
                if filled && !kept.is_empty() {
                    let fields_str = kept.join(", ");
                    return Err(i18n::t(
                        &locale,
                        "go.app.import.differs",
                        &[("name", &row.name), ("fields", &fields_str)],
                    ));
                }
                host.validate_credentials(slug, &merged)
                    .map_err(|err| format!("{}: {err}", row.name))?;
                todo.push(Pending {
                    slug: slug.clone(),
                    expected_stored,
                    values: merged,
                    kept,
                });
            }

            let mut result = ImportResult::default();
            let mut clear_removed = Vec::new();
            for p in todo {
                // Each service is its own write, so whatever stops this one still has to
                // say which ones are already saved.
                let saved = app.credentials(&p.slug).and_then(|current| {
                    if current != p.expected_stored {
                        return Err(format!(
                            "credentials for {} changed concurrently during import; refusing to overwrite",
                            p.slug
                        ));
                    }
                    host.save_credentials(&p.slug, &p.values)
                });
                if let Err(err) = saved {
                    let done = if result.saved.is_empty() {
                        i18n::t(&locale, "go.app.import.nothingSaved", &[])
                    } else {
                        let slugs_str = result.saved.join(", ");
                        i18n::t(
                            &locale,
                            "go.app.import.alreadySaved",
                            &[("slugs", &slugs_str)],
                        )
                    };
                    let msg = i18n::t(
                        &locale,
                        "go.app.import.saveFailed",
                        &[("slug", &p.slug), ("done", &done)],
                    );
                    return Ok(LockedOutcome {
                        result,
                        clear_removed,
                        error: Some(format!("{msg}: {err}")),
                    });
                }
                *saves.entry(p.slug.clone()).or_insert(0) += 1;
                clear_removed.push(p.slug.clone());
                result.saved.push(p.slug.clone());
                if !p.kept.is_empty() {
                    result.kept.insert(p.slug, p.kept);
                }
            }
            Ok(LockedOutcome {
                result,
                clear_removed,
                error: None,
            })
        })
        .map_err(|e| (ImportResult::default(), e))?;

    for slug in &outcome.clear_removed {
        host.clear_removed_mark(slug);
    }
    if let Some(error) = outcome.error {
        return Err((outcome.result, error));
    }
    Ok(outcome.result)
}

#[cfg(test)]
mod sensitive_debug_tests {
    use super::*;

    #[test]
    fn nested_import_values_are_redacted_from_debug() {
        let sentinel = "nested-import-secret-7f2c";
        let field = ImportField {
            key: "password".to_owned(),
            value: sentinel.to_owned(),
            ..ImportField::default()
        };
        let field_debug = format!("{field:?}");
        assert!(!field_debug.contains(sentinel));
        assert!(field_debug.contains("<redacted>"));

        let read = ReadValue {
            text: sentinel.to_owned(),
            retype: true,
        };
        let read_debug = format!("{read:?}");
        assert!(!read_debug.contains(sentinel));

        let mut env = EnvMap::default();
        env.set("PASSWORD".to_owned(), read);
        let env_debug = format!("{env:?}");
        assert!(!env_debug.contains(sentinel));

        let settings = FileSettings {
            name: "config".to_owned(),
            kind: "json",
            env,
            json: Some(serde_json::Map::from_iter([(
                "password".to_owned(),
                JsonValue::String(sentinel.to_owned()),
            )])),
            extra_lines: 0,
        };
        let settings_debug = format!("{settings:?}");
        assert!(!settings_debug.contains(sentinel));
        assert!(settings_debug.contains("json_keys"));
    }
}
