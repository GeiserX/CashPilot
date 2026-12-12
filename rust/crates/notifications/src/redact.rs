use regex::{Regex, RegexBuilder};
use serde_json::Value;
use std::sync::LazyLock;

static ILLEGAL_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)(Illegal header value\s*)b?(?:'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*")"#)
        .unwrap()
});
static PARAM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)((?:token|api[_-]?key|key|secret|password|passwd|pwd|auth|session|sess|cookie|sig|signature)=)[^&\s"']+"#).unwrap()
});
static AUTH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)((?:bearer|basic)\s+)[A-Za-z0-9._+/=-]+").unwrap());
static GLOBAL_FLAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\(\?[aiLmsux]+\)").unwrap());
static FALLBACK_SHAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[0-9A-Za-z_-]{16,}").unwrap());
static FALLBACK_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s"'<>)]+"#).unwrap());

pub fn mask_device_id(id: &str) -> String {
    let id = id.trim();
    let len = id.chars().count();
    if len <= 8 {
        return "...".into();
    }
    format!("...{}", id.chars().skip(len - 4).collect::<String>())
}

/// Compile once per catalog snapshot, optionally including shapes specific
/// to one service. Pass all service documents, including hidden services.
pub struct DeviceMasks {
    links: Vec<Regex>,
    shapes: Vec<Regex>,
}

impl DeviceMasks {
    pub fn from_catalog<'a>(
        services: impl IntoIterator<Item = &'a Value>,
        slug: Option<&str>,
    ) -> Self {
        let mut masks = Self {
            links: Vec::new(),
            shapes: Vec::new(),
        };
        for service in services {
            let link = &service["device_link"];
            if !link.is_object() {
                continue;
            }
            if let (Some(url), Some(name)) = (link["url"].as_str(), link["id_env"].as_str()) {
                let placeholder = format!("${{{name}}}");
                if let Some((prefix, _)) = url.split_once(placeholder.as_str()) {
                    let prefix = prefix
                        .strip_prefix("https://")
                        .or_else(|| prefix.strip_prefix("http://"))
                        .unwrap_or(prefix);
                    let base = prefix.strip_prefix("www.").unwrap_or(prefix);
                    let pattern = format!(
                        r#"(?i)https?://(?:www\.)?{}[^\s"'<>)]+"#,
                        regex::escape(base)
                    );
                    masks
                        .links
                        .push(Regex::new(&pattern).unwrap_or_else(|_| FALLBACK_LINK.clone()));
                }
            }
            if link["id_shape_unique"] == true
                || (slug.is_some() && service["slug"].as_str() == slug)
            {
                let shape = link["id_shape"].as_str().unwrap_or_default();
                // Global inline flags are invalid inside the server's wrapped
                // expression. Use its conservative fallback for unusable rules.
                let compiled = RegexBuilder::new(shape)
                    .case_insensitive(true)
                    .build()
                    .ok()
                    .filter(|re| !re.is_match("") && !GLOBAL_FLAGS.is_match(shape));
                masks
                    .shapes
                    .push(compiled.unwrap_or_else(|| FALLBACK_SHAPE.clone()));
            }
        }
        masks
    }

    /// Full-length log masking. Remove links first, then longer known IDs
    /// before their substrings, then apply the catalog's standalone shapes.
    pub fn mask_device_ids(&self, text: &str, known: &[&str]) -> String {
        let mut text = text.to_owned();
        for link in &self.links {
            text = link.replace_all(&text, "<link in CashPilot>").into_owned();
        }
        let mut known: Vec<_> = known
            .iter()
            .map(|id| id.trim())
            .filter(|id| id.chars().count() >= 16)
            .collect();
        known.sort_unstable_by_key(|id| std::cmp::Reverse(id.chars().count()));
        for id in known {
            text = text.replace(id, &mask_device_id(id));
        }
        for shape in &self.shapes {
            // Rust regex has no lookaround. Inspect adjacent bytes without
            // consuming separators shared by consecutive matches.
            let mut output = String::new();
            let mut last = 0;
            for m in shape.find_iter(&text) {
                let left = text.as_bytes()[..m.start()].last();
                let right = text.as_bytes().get(m.end());
                if left.is_some_and(u8::is_ascii_alphanumeric)
                    || right.is_some_and(u8::is_ascii_alphanumeric)
                {
                    continue;
                }
                output.push_str(&text[last..m.start()]);
                output.push_str(&mask_device_id(m.as_str()));
                last = m.end();
            }
            output.push_str(&text[last..]);
            text = output;
        }
        text
    }

    /// Redact before truncating, so a cut cannot leave a partial ID or link.
    pub fn redact(&self, text: &str) -> String {
        let text = ILLEGAL_HEADER.replace_all(text, "$1<redacted>");
        let text = PARAM.replace_all(&text, "$1<redacted>");
        let text = AUTH.replace_all(&text, "$1<redacted>");
        let mut text = self.mask_device_ids(&text, &[]);
        if let Some((end, _)) = text.char_indices().nth(400) {
            text.truncate(end);
            text.push_str("...");
        }
        text
    }
}
