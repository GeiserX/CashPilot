use std::collections::VecDeque;

pub const SOURCE: &str = "en";
pub const COOKIE: &str = "cp-lang";

/// Canonical codes and native names, in picker order.
pub const LANGUAGES: [(&str, &str); 20] = [
    ("en", "English"),
    ("es", "Español"),
    ("pt-BR", "Português (Brasil)"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("it", "Italiano"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("tr", "Türkçe"),
    ("ar", "العربية"),
    ("hi", "हिन्दी"),
    ("id", "Bahasa Indonesia"),
    ("vi", "Tiếng Việt"),
    ("th", "ไทย"),
    ("fil", "Filipino"),
    ("zh-Hans", "中文（简体）"),
    ("ja", "日本語"),
    ("ko", "한국어"),
];

pub fn direction(locale: &str) -> &'static str {
    if locale == "ar" { "rtl" } else { "ltr" }
}

/// Saved preferences and cookies must be exact picker codes.
pub fn supported(code: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|(id, _)| *id == code)
        .map(|&(id, _)| id)
}

fn match_tag(tag: &str) -> Option<&'static str> {
    // Each shipped language has one region/script variant.
    let base = tag.trim().split(['-', '_']).next()?.to_ascii_lowercase();
    let base = match base.as_str() {
        "in" => "id",
        "tl" => "fil",
        other => other,
    };
    LANGUAGES
        .iter()
        .find(|(id, _)| id.split('-').next() == Some(base))
        .map(|&(id, _)| id)
}

/// First matching desktop preference, including POSIX codes with encodings.
pub fn match_locale(tags: &[&str]) -> Option<&'static str> {
    tags.iter()
        .find_map(|tag| match_tag(tag.split(['.', '@']).next()?))
}

pub fn resolve_desktop(saved: &str, system: &[&str], webview: &[&str]) -> &'static str {
    if !saved.is_empty() {
        return supported(saved).unwrap_or(SOURCE);
    }
    match_locale(system)
        .or_else(|| match_locale(webview))
        .unwrap_or(SOURCE)
}

fn best_match(header: &str, available: impl Fn(&str) -> bool) -> Option<&'static str> {
    let mut best = None;
    let mut highest = 0.0;
    for item in header.split(',') {
        let mut pieces = item.split(';').map(str::trim);
        let Some(code) = pieces
            .next()
            .and_then(match_tag)
            .filter(|code| available(code))
        else {
            continue;
        };
        let mut quality = 1.0;
        for parameter in pieces {
            if let Some(q) = parameter.strip_prefix("q=").filter(|value| {
                !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            }) {
                quality = q.parse::<f64>().unwrap_or(0.0);
            }
        }
        // Strictly greater preserves header order on a tie and skips q=0.
        if quality > highest {
            best = Some(code);
            highest = quality;
        }
    }
    best
}

pub fn negotiate(header: &str) -> Option<&'static str> {
    best_match(header, |_| true)
}

pub fn resolve(saved: Option<&str>, cookie: Option<&str>, header: Option<&str>) -> &'static str {
    resolve_available(saved, cookie, header, |_| true)
}

/// Restrict negotiation to installed catalogs. English is always available.
pub fn resolve_available(
    saved: Option<&str>,
    cookie: Option<&str>,
    header: Option<&str>,
    installed: impl Fn(&str) -> bool,
) -> &'static str {
    let available = |code: &str| code == SOURCE || installed(code);
    [saved, cookie]
        .into_iter()
        .flatten()
        .filter_map(supported)
        .find(|code| available(code))
        .or_else(|| best_match(header.unwrap_or_default(), available))
        .unwrap_or(SOURCE)
}

/// The host performs each preference write, then calls `finished` once.
/// A pending choice suppresses the earlier write's reload, even on failure.
#[derive(Default)]
pub struct LanguageChanges(VecDeque<String>);

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Save(String),
    Wait,
    Reload,
}

/// The result of one write, kept apart from what the host does next.
/// The browser alerts on every failed write and still saves a queued choice.
#[derive(Debug, PartialEq, Eq)]
pub struct Finished {
    /// The write that just completed failed. Tell the user.
    pub failed: bool,
    /// `Save` for a queued choice, `Reload` only after the final write
    /// succeeds, otherwise `Wait`.
    pub next: Action,
}

impl LanguageChanges {
    pub fn choose(&mut self, code: &str) -> Action {
        self.0.push_back(code.to_owned());
        if self.0.len() == 1 {
            Action::Save(code.to_owned())
        } else {
            Action::Wait
        }
    }

    pub fn finished(&mut self, success: bool) -> Finished {
        if self.0.pop_front().is_none() {
            // No write was in flight, so there is nothing to report.
            return Finished {
                failed: false,
                next: Action::Wait,
            };
        }
        let next = match self.0.front() {
            Some(next) => Action::Save(next.clone()),
            None if success => Action::Reload,
            None => Action::Wait,
        };
        Finished {
            failed: !success,
            next,
        }
    }
}
