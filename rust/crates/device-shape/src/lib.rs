//! Device ID patterns accepted by the catalog and used to mask notification text.
use regex::Regex;
use std::sync::LazyLock;

static GLOBAL_FLAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\(\?[aiLmsux]+\)").unwrap());

#[derive(Clone)]
pub struct DeviceShape(Regex);

impl DeviceShape {
    pub fn compile(shape: &str) -> Option<Self> {
        // Python rejects global inline flags inside the boundary wrapper.
        if shape.trim().is_empty()
            || GLOBAL_FLAGS.is_match(shape)
            || Regex::new(shape).ok()?.is_match("")
        {
            return None;
        }
        // Include boundaries during alternative selection, so a prefix that
        // ends inside an ID can give way to a longer, complete match.
        Regex::new(&format!(
            r"(?:\A|[^0-9A-Za-z])((?i:{shape}))(?:\z|[^0-9A-Za-z])"
        ))
        .ok()
        .map(Self)
    }

    pub fn replace_all(&self, text: &str, mask: impl Fn(&str) -> String) -> String {
        let mut result = String::new();
        let mut last = 0;
        let mut cursor = 0;
        while let Some(captures) = self.0.captures_at(text, cursor) {
            let id = captures.get(1).expect("outer device ID group");
            if id.is_empty() {
                // A contextual assertion can still match zero bytes.
                let Some(next) = text[id.end()..].chars().next() else {
                    break;
                };
                cursor = id.end() + next.len_utf8();
                continue;
            }
            result.push_str(&text[last..id.start()]);
            result.push_str(&mask(id.as_str()));
            last = id.end();
            // Reuse the right delimiter as the next ID's left delimiter.
            cursor = last;
        }
        result.push_str(&text[last..]);
        result
    }
}
