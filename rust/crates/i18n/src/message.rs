use super::{Style, numbers::desktop_number, plural_category};
use serde_json::Value;
use std::collections::BTreeMap;
use std::str::Chars;

enum Part<'a> {
    Text(String),
    Pound,
    Arg(&'a str),
    Choice {
        name: &'a str,
        plural: bool,
        cases: BTreeMap<&'a str, Vec<Part<'a>>>,
    },
}

struct Parser<'a> {
    chars: Chars<'a>,
    style: Style,
}

impl<'a> Parser<'a> {
    fn eat(&mut self, ch: char) -> bool {
        if self.chars.as_str().starts_with(ch) {
            self.chars.next();
            true
        } else {
            false
        }
    }

    fn word(&mut self) -> Option<&'a str> {
        let text = self.chars.as_str().trim_start();
        let len = text
            .find(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | '}'))
            .unwrap_or(text.len());
        self.chars = text[len..].trim_start().chars();
        (len != 0).then_some(&text[..len])
    }

    fn argument(&mut self, depth: usize) -> Option<Part<'a>> {
        let name = self.word()?;
        if self.eat('}') {
            return Some(Part::Arg(name));
        }
        self.eat(',').then_some(())?;
        let plural = match self.word()? {
            "plural" => true,
            "select" => false,
            _ => return None,
        };
        self.eat(',').then_some(())?;
        let mut cases = BTreeMap::new();
        loop {
            self.chars = self.chars.as_str().trim_start().chars();
            if self.eat('}') {
                break;
            }
            let selector = self.word()?;
            self.eat('{').then_some(())?;
            cases.insert(selector, self.message(depth + 1)?);
        }
        cases.contains_key("other").then_some(Part::Choice {
            name,
            plural,
            cases,
        })
    }

    fn apostrophe(&mut self, text: &mut String) {
        if self.eat('\'') || !self.chars.as_str().starts_with(['{', '}', '#']) {
            text.push('\'');
            return;
        }
        while let Some(ch) = self.chars.next() {
            if ch == '\'' && !(self.style == Style::Desktop && self.eat('\'')) {
                break;
            }
            text.push(ch);
        }
    }

    fn message(&mut self, depth: usize) -> Option<Vec<Part<'a>>> {
        // Bound stack use even for malformed or deeply nested input on WASM.
        if depth > 64 {
            return None;
        }
        let mut parts = Vec::new();
        let mut text = String::new();
        loop {
            match self.chars.next() {
                None if depth == 0 => break,
                Some('}') if depth != 0 => break,
                None | Some('}') => return None,
                Some('\'') => self.apostrophe(&mut text),
                Some(ch) if ch == '{' || (ch == '#' && depth > 0) => {
                    if !text.is_empty() {
                        parts.push(Part::Text(std::mem::take(&mut text)));
                    }
                    parts.push(if ch == '#' {
                        Part::Pound
                    } else {
                        self.argument(depth)?
                    });
                }
                Some(ch) => text.push(ch),
            }
        }
        if !text.is_empty() {
            parts.push(Part::Text(text));
        }
        Some(parts)
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_f64() => n.as_f64().unwrap().to_string(),
        _ => value.to_string(),
    }
}

fn count(value: &Value) -> Option<f64> {
    let n = match value {
        Value::String(s) => s.trim().parse().ok()?,
        _ => value.as_f64()?,
    };
    n.is_finite().then_some(if n == 0.0 { 0.0 } else { n })
}

fn escape_html(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&#34;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
}

pub(crate) struct Formatter<'a> {
    pub locale: &'a str,
    pub params: &'a Value,
    pub style: Style,
    pub html: bool,
}

impl Formatter<'_> {
    pub fn format(&self, message: &str) -> String {
        if !message.contains(['{', '}', '\'']) {
            return message.to_owned();
        }
        let mut parser = Parser {
            chars: message.chars(),
            style: self.style,
        };
        let Some(parts) = parser.message(0) else {
            return message.to_owned();
        };
        let mut out = String::with_capacity(message.len());
        self.render(&parts, None, &mut out);
        out
    }

    fn render(&self, parts: &[Part<'_>], number: Option<&str>, out: &mut String) {
        for part in parts {
            match part {
                Part::Text(text) => out.push_str(text),
                Part::Pound => out.push_str(number.unwrap_or(if self.style == Style::Desktop {
                    "#"
                } else {
                    ""
                })),
                Part::Arg(name) => match self.params.get(*name).filter(|v| !v.is_null()) {
                    Some(value) if self.html => escape_html(out, &value_text(value)),
                    Some(value) => out.push_str(&value_text(value)),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                },
                Part::Choice {
                    name,
                    plural: false,
                    cases,
                } => {
                    let selected = self
                        .params
                        .get(*name)
                        .map(value_text)
                        .and_then(|key| cases.get(key.as_str()));
                    self.render(selected.unwrap_or(&cases["other"]), number, out);
                }
                Part::Choice {
                    name,
                    plural: true,
                    cases,
                } => {
                    let n = self.params.get(*name).and_then(count);
                    if n.is_none() && self.style == Style::Desktop {
                        self.render(&cases["other"], None, out);
                        continue;
                    }
                    let n = n.unwrap_or_default();
                    let shown = match self.style {
                        Style::Web => n.to_string(),
                        Style::Desktop => desktop_number(self.locale, n),
                    };
                    let selected = if n.fract() == 0.0 {
                        cases
                            .get(format!("={n}").as_str())
                            .or_else(|| cases.get(plural_category(self.locale, n)))
                    } else if self.style == Style::Web {
                        cases.get(plural_category(self.locale, n))
                    } else {
                        None
                    };
                    self.render(selected.unwrap_or(&cases["other"]), Some(&shown), out);
                }
            }
        }
    }
}

/// Format the server/browser ICU subset. A malformed message remains readable.
pub fn format_message(locale: &str, message: &str, params: &Value) -> String {
    Formatter {
        locale,
        params,
        style: Style::Web,
        html: false,
    }
    .format(message)
}

/// Desktop uses localized #, literal # for absent counts and "other" for fractions.
pub fn format_desktop(locale: &str, message: &str, params: &Value) -> String {
    Formatter {
        locale,
        params,
        style: Style::Desktop,
        html: false,
    }
    .format(message)
}
