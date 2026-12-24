//! The one place that takes a proxy's login out of text. Every message that is shown,
//! stored or logged goes through it, and always before it is shortened: a login cut in
//! half is no longer recognised.
use crate::ledger::Definition;
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};

const HIDDEN: &str = "***";

/// `text` without the login of `d`, in any mix of the forms a URL, a form, JSON or a
/// quoted string gives it, and without the login part of any URL.
pub(crate) fn scrub(d: &Definition, text: &str) -> String {
    scrub_all([d], text)
}

/// The same for several proxies in one go, because their logins can overlap.
pub(crate) fn scrub_all<'a>(all: impl IntoIterator<Item = &'a Definition>, text: &str) -> String {
    static USERINFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"://([^/\s'"]+)@"#).unwrap());
    let mut found: Vec<_> = USERINFO
        .captures_iter(text)
        .filter_map(|c| c.get(1))
        .map(|m| m.range())
        .collect();
    let secrets = all.into_iter().flat_map(Definition::secret_values);
    for secret in secrets.collect::<BTreeSet<_>>() {
        // A login too long to look for: say nothing rather than leak it.
        let Ok(re) = Regex::new(&secret.chars().map(any_form).collect::<String>()) else {
            return HIDDEN.into();
        };
        found.extend(re.find_iter(text).map(|m| m.range()));
    }
    // All are found in the same untouched text, so hiding one never breaks up another.
    found.sort_by_key(|r| r.start);
    let (mut out, mut end) = (String::new(), 0);
    for r in found {
        if r.start >= end {
            out.push_str(&text[end..r.start]);
            out.push_str(HIDDEN);
        }
        end = end.max(r.end);
    }
    out + &text[end..]
}

/// A pattern for one character: percent-encoded (once or more often), as `\u` or `\x`
/// escape, or itself with or without backslashes. Hex digits count in both cases.
fn any_form(c: char) -> String {
    let bytes = |prefix: &str| {
        c.encode_utf8(&mut [0; 4])
            .bytes()
            .map(|b| format!("{prefix}(?i:{b:02x})"))
            .collect::<String>()
    };
    let units: String = c
        .encode_utf16(&mut [0; 2])
        .iter()
        .map(|u| format!(r"\\+u(?i:{u:04x})"))
        .collect();
    let mut forms = vec![
        bytes("%(?:25)*"),
        units,
        format!(r"\\+u\{{(?i:0*{:x})\}}", c as u32),
        bytes(r"\\+x"),
        format!(r"\\*{}", regex::escape(&c.to_string())),
    ];
    match c {
        // A form writes it as a plus, which can be encoded again.
        ' ' => forms.push(any_form('+')),
        '\n' => forms.push(r"\\+n".into()),
        '\r' => forms.push(r"\\+r".into()),
        '\t' => forms.push(r"\\+t".into()),
        '\u{8}' => forms.push(r"\\+b".into()),
        '\u{c}' => forms.push(r"\\+f".into()),
        _ => {}
    }
    format!("(?:{})", forms.join("|"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

    /// Letters that must never survive, in any form of the login below.
    const WORDS: [&str; 5] = ["north", "wind", "blue", "sky", "tea"];

    fn login() -> Definition {
        Definition {
            kind: "http".into(),
            host: "proxy.example".into(),
            port: 8080,
            username: format!("{} {}+@é", WORDS[0], WORDS[1]),
            password: format!("{} {}:50%+\"{}\"'/@ñ😀\\", WORDS[2], WORDS[3], WORDS[4]),
            ..Default::default()
        }
    }
    fn lower_hex(s: &str) -> String {
        let mut out = String::new();
        let mut hex = 0;
        for c in s.chars() {
            out.push(if hex > 0 { c.to_ascii_lowercase() } else { c });
            hex = if c == '%' { 2 } else { hex.max(1) - 1 };
        }
        out
    }

    #[test]
    fn no_form_of_a_login_survives() {
        let d = login();
        let percent = |s: &str| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string();
        type Form = Box<dyn Fn(&str) -> String>;
        let forms: Vec<Form> = vec![
            Box::new(|s| s.to_owned()),
            Box::new(percent),
            Box::new(move |s| lower_hex(&percent(s))),
            Box::new(move |s| percent(s).replace("%20", "+")),
            Box::new(move |s| lower_hex(&percent(s)).replace("%20", "+")),
            Box::new(|s| s.replace(' ', "+")),
            Box::new(|s| s.replace(' ', "%20")),
            Box::new(move |s| percent(&percent(s))),
            Box::new(move |s| percent(&s.replace(' ', "+"))),
            Box::new(move |s| lower_hex(&percent(&percent(&s.replace(' ', "+"))))),
            Box::new(|s| s.replace(' ', "+").replace('+', r"\u002B")),
            Box::new(|s| serde_json::to_string(s).unwrap()),
            Box::new(|s| format!("{s:?}")),
            Box::new(|s| s.escape_unicode().to_string()),
        ];
        for (i, form) in forms.iter().enumerate() {
            let (u, p) = (form(&d.username), form(&d.password));
            for text in [
                format!("dial http://{u}:{p}@proxy.example:8080 refused"),
                format!("login {u} / {p} refused"),
                format!("{p}{u}"),
            ] {
                let out = scrub(&d, &text);
                for word in WORDS {
                    assert!(!out.contains(word), "form {i}: {out}");
                }
                for rest in ["é", "ñ", "%C3", "%c3", "😀"] {
                    assert!(!out.contains(rest), "form {i}: {out}");
                }
                if text.contains("refused") {
                    assert!(out.ends_with(" refused"), "form {i}: {out}");
                }
            }
        }
    }

    #[test]
    fn control_characters_that_json_shortens_are_found() {
        let d = Definition {
            password: format!("{}\u{8}{}\u{c}{}\n\r\t", WORDS[2], WORDS[3], WORDS[4]),
            ..Default::default()
        };
        let json = serde_json::to_string(&d.password).unwrap();
        assert!(json.contains(r"\b") && json.contains(r"\f"), "{json}");
        for text in [json.clone(), serde_json::to_string(&json).unwrap()] {
            let out = scrub(&d, &text);
            assert!(!WORDS.iter().any(|w| out.contains(w)), "{out}");
        }
    }

    #[test]
    fn a_url_loses_a_login_that_is_not_this_proxys() {
        let login = WORDS[..2].join(":");
        let out = scrub(
            &Definition::default(),
            &format!("via socks5://{login}@proxy.example:1080 and http://plain.example/a@b"),
        );
        assert_eq!(
            out,
            "via socks5://***@proxy.example:1080 and http://plain.example/a@b"
        );
    }

    /// A login can hold them as they are. A text that has no login but looks like it loses
    /// a little more, which is the safe side.
    #[test]
    fn a_login_with_a_question_mark_or_a_hash_is_hidden_whole() {
        for mark in ['?', '#'] {
            let login = format!("{}:{}{mark}{}", WORDS[0], WORDS[1], WORDS[2]);
            let out = scrub(
                &Definition::default(),
                &format!("via http://{login}@proxy.example:80"),
            );
            assert_eq!(out, "via http://***@proxy.example:80");
        }
    }

    #[test]
    fn logins_that_overlap_are_hidden_whole() {
        let (first, second) = (WORDS[..2].join("-"), WORDS[1..3].join("-"));
        let text = format!("x {} y", WORDS[..3].join("-"));
        let d = Definition {
            username: first.clone(),
            password: second.clone(),
            ..Default::default()
        };
        assert_eq!(scrub(&d, &text), "x *** y");
        // Also when they are of two proxies.
        let [a, b] = [first, second].map(|username| Definition {
            username,
            ..Default::default()
        });
        assert_eq!(scrub_all([&a, &b], &text), "x *** y");
        assert_eq!(scrub_all([&b, &a], &text), "x *** y");
    }

    #[test]
    fn a_login_too_long_to_look_for_hides_the_whole_text() {
        let d = Definition {
            password: "é".repeat(100_000),
            ..Default::default()
        };
        assert_eq!(scrub(&d, "anything"), "***");
    }
}
