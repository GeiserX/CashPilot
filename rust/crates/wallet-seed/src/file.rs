//! The phrase in a node's own YAML config file.

use serde_norway::{Mapping, Value};

/// `raw`, a node's YAML config, with `phrase` under `key` at its top level. Only that line is
/// added or filled in. All other text stays as it is, comments and order too: a setting such as
/// `mode: 0644` would come back as the text `'0644'` from a YAML writer.
///
/// `None`: the config is not a mapping, or the line would change another setting.
pub fn add_phrase(raw: &[u8], key: &str, phrase: &str) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut want = if text.trim().is_empty() {
        Mapping::new()
    } else {
        match serde_norway::from_str::<Value>(text).ok()? {
            Value::Null => Mapping::new(),
            Value::Mapping(settings) => settings,
            _ => return None,
        }
    };
    want.insert(
        Value::String(key.to_owned()),
        Value::String(phrase.to_owned()),
    );
    let out = with_line(text, key, phrase);
    let back: Mapping = serde_norway::from_str(&out).ok()?;
    (back == want).then(|| out.into_bytes())
}

/// The text with the line of `key`. It can be wrong for an unusual file: [`add_phrase`] reads
/// it back.
fn with_line(text: &str, key: &str, phrase: &str) -> String {
    let entry = format!("{key}: {phrase}");
    if matches!(text.trim(), "" | "{}") {
        return format!("{entry}\n");
    }
    // The column of the top-level keys.
    let mut top = None;
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        let start = end;
        end += line.len();
        let line = line.trim_end();
        let content = line.trim_start_matches(' ');
        if content.is_empty() || content.starts_with(['#', '%']) || content.starts_with("---") {
            continue;
        }
        let column = line.len() - content.len();
        if top.is_none() && content.starts_with('{') {
            let (before, after) = text.split_at(start + column + 1);
            let comma = if after.trim_start().starts_with('}') {
                ""
            } else {
                ", "
            };
            return format!("{before}{entry}{comma}{after}");
        }
        if *top.get_or_insert(column) != column {
            continue;
        }
        if let Some(value) = value_of(content, key) {
            let line_end = start + line.len();
            return format!(
                "{} {phrase}{}{}",
                &text[..line_end - value.len()],
                comment_of(value),
                &text[line_end..]
            );
        }
    }
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    format!(
        "{text}{newline}{}{entry}\n",
        " ".repeat(top.unwrap_or_default())
    )
}

/// What follows `key:` on its line. `None`: the line has another key.
fn value_of<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = [key.to_owned(), format!("'{key}'"), format!("\"{key}\"")]
        .iter()
        .find_map(|written| line.strip_prefix(written.as_str()))?;
    let value = rest.trim_start().strip_prefix(':')?;
    (value.is_empty() || value.starts_with([' ', '\t'])).then_some(value)
}

/// The comment behind a value, with the space before it.
fn comment_of(value: &str) -> &str {
    value
        .match_indices('#')
        .find(|(at, _)| value[..*at].ends_with([' ', '\t']))
        .map_or("", |(at, _)| &value[value[..at].trim_end().len()..])
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "recoveryPhrase";
    const WORDS: &str = "one two three";

    fn add(raw: &str) -> Option<String> {
        add_phrase(raw.as_bytes(), KEY, WORDS).map(|out| String::from_utf8(out).unwrap())
    }

    #[test]
    fn a_wallet_is_one_more_line_and_every_other_byte_stays() {
        for raw in [
            "# My node\nname: attic  # the old laptop\n\nhttp:\n  address: :9980\n",
            // A YAML writer changes how each of these is written, or sorts them.
            "zeta: 0644\nalpha: 0x1F\nyes: on\nid: 007\ndate: 2001-12-14\nquoted: \"a\"\n",
            "peers:\n- one\n- two\n# the end\n",
            "note: |\n  recoveryPhrase: not this one\n",
            "wallet:\n  recoveryPhrase: ''\n",
            "base: &b {a: 1}\ncopy: {<<: *b}\n",
            "---\n# only a comment\n",
            "# only a comment\n",
        ] {
            assert_eq!(
                add(raw).as_deref(),
                Some(&*format!("{raw}{KEY}: {WORDS}\n")),
                "{raw}"
            );
        }
        // The last line has no end, and the keys do not begin at the first column.
        assert_eq!(
            add("a: 1").as_deref(),
            Some("a: 1\nrecoveryPhrase: one two three\n")
        );
        assert_eq!(
            add("  a: 1\n  b: 2\n").as_deref(),
            Some("  a: 1\n  b: 2\n  recoveryPhrase: one two three\n")
        );
    }

    #[test]
    fn an_empty_wallet_line_is_filled_in_where_it_is() {
        for (before, after) in [
            ("recoveryPhrase:", "recoveryPhrase: one two three"),
            ("recoveryPhrase: ''", "recoveryPhrase: one two three"),
            ("recoveryPhrase: null", "recoveryPhrase: one two three"),
            (
                "\"recoveryPhrase\": \"\"",
                "\"recoveryPhrase\": one two three",
            ),
            (
                "recoveryPhrase: \"\"  # keep this safe",
                "recoveryPhrase: one two three  # keep this safe",
            ),
            (
                "recoveryPhrase: # keep this safe",
                "recoveryPhrase: one two three # keep this safe",
            ),
        ] {
            assert_eq!(
                add(&format!("a: 0644\n{before}\nb: 2\n")),
                Some(format!("a: 0644\n{after}\nb: 2\n")),
                "{before}"
            );
            // The line ends of Windows stay.
            assert_eq!(
                add(&format!("a: 0644\r\n{before}\r\nb: 2\r\n")),
                Some(format!("a: 0644\r\n{after}\r\nb: 2\r\n")),
                "{before}"
            );
        }
    }

    #[test]
    fn a_config_in_braces_gets_the_wallet_inside_them() {
        assert_eq!(
            add("{a: 0644, b: 2}\n").as_deref(),
            Some("{recoveryPhrase: one two three, a: 0644, b: 2}\n")
        );
        for nothing in ["", " \n", "{}\n"] {
            assert_eq!(
                add(nothing).as_deref(),
                Some("recoveryPhrase: one two three\n")
            );
        }
    }

    #[test]
    fn a_config_that_would_change_is_left_alone() {
        for raw in [
            "- a\n- b\n",
            "a: [unclosed\n",
            "just text\n",
            // The value goes on after the line of its key.
            "recoveryPhrase:\n  - a\nb: 2\n",
            // A second document begins after the end mark.
            "a: 1\n...\n",
            // The text gets one more line end.
            "a: |\n  text",
        ] {
            assert_eq!(add(raw), None, "{raw}");
        }
        assert_eq!(add_phrase(b"a: \xff\n", KEY, WORDS), None);
    }
}
