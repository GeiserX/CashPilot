//! A raw value from the environment never reaches a message unredacted.
//!
//! Every format, write, print, panic and `json!` call in `src/`, and every
//! `got:` and `message:` field, is read here. Each argument (and each `{name}`
//! captured by a format string) must go through `shown`, `shown_path` or
//! `Redacted`, be a literal, or be an expression reviewed below. A new
//! argument fails this test until it is wrapped or reviewed, and a reviewed
//! entry that is no longer used fails too.
use regex::Regex;
use std::{collections::BTreeSet, fs, path::PathBuf};

/// Expressions that never hold a value from the environment, by file.
const REVIEWED: &[(&str, &[&str])] = &[
    (
        "check.rs",
        &[
            // Built from the entry fields below, never from the environment.
            "e.value.is_some() || (e.secret && !matches!(e.source, Source::Unset) && !e.rejected)",
            "e.read_only",
            "e.rejected",
            "e.secret",
            // Key names come from the schema.
            "e.key",
            "entry.key",
            "f.key",
            "key",
            "key.name",
            // Source::describe shows paths through shown_path.
            "e.source.describe()",
            "e.source.kind()",
            "entry.source.describe()",
            // Entry values are built by shown(), default() or fallback().
            "e.value",
            "value",
            // Findings were redacted when they were made.
            "f.message",
            "finding.message",
            "message.to_owned()",
            "&str",
            // The findings list that refuse() appends to.
            "&mut findings",
            // folder(): built by format! from shown_path above.
            "message",
            // Fixed wording and the folder path, shown through shown_path.
            "effect",
            "shown",
            "status",
            "title",
            "report.json()",
            "role.name()",
            "self.role.name()",
            "self.exit_code()",
        ],
    ),
    (
        "containers.rs",
        &[
            // The default tunnel image, from the build's own version.
            "version.strip_prefix('v').unwrap_or(version)",
            // A mount path built for the container, not a message.
            "parts.join(\"/\")",
        ],
    ),
    (
        "env.rs",
        &[
            // Only the length of a value that is not UTF-8.
            "raw.len()",
        ],
    ),
    (
        "grammar.rs",
        &[
            "Option<String>",
            "String",
            // reject()'s parameter: shown() or None at both callers, which
            // this scan reads; and InvalidSetting, built from it.
            "got",
            "error.to_string()",
            // The expected wording, a literal or schema text at each caller.
            "expected",
            // push()'s parameter, whose callers this scan reads; meaning()'s
            // own message is built from shown().
            "message",
            // Schema text: key names, defaults, fallbacks, meanings, reasons.
            "key.name",
            "key.default.describe()",
            "fallback",
            "effect",
            "new",
            "old",
            "why",
            "instead",
            "self.key",
            "self.expected",
            // A variable name, not its value.
            "name",
            // A schema type in an unreachable branch.
            "other",
            // InvalidSetting, whose `got` is checked where it is built.
            "error",
            // `value` is `shown(key, raw)` quoted; `got` is checked where built.
            "value",
            "quote(&v)",
            "quote(got)",
            // The body of quote() and of Redacted itself.
            "shown.escape_debug()",
            "redact(self.0)",
        ],
    ),
    (
        "miners.rs",
        &[
            // The address the worker connects to, built from parsed parts.
            "authority",
            "host",
            "port",
            "protocol",
        ],
    ),
    (
        "schema.rs",
        &[
            // Schema constants.
            "last",
            "name",
            "one_of(schemes)",
            "place",
            "rest.join(\", \")",
            "self.name",
            "value",
        ],
    ),
    (
        "secrets.rs",
        &[
            "Option<String>",
            "String",
            "error.to_string()",
            // refuse() and warn() parameters, whose callers this scan reads.
            "got",
            "message",
            "FILE",
            "&file_name",
            // Some(shown_path(&path)), made once for three messages.
            "shown",
            // One of two literals.
            "what",
            "NAME",
            "effect",
            "expected",
            "fallback",
            "file_name",
            "key.name",
            "resolved.source.describe()",
        ],
    ),
    (
        "worker.rs",
        &[
            // An entry number.
            "i",
            // A miner finding: literals with an entry number.
            "message",
            // The worker's own address and image, built for use.
            "local_ip",
            "port",
            "self.common.version",
        ],
    ),
];

/// Files that never read the environment, so they hold no raw value.
const NO_ENV: &[&str] = &["generate.rs", "lib.rs", "addresses.rs"];

fn src() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// Skips a string literal starting at `i` (`"`, `r"`, `r#"`, `b"`).
fn skip_str(s: &[u8], mut i: usize) -> usize {
    if s[i] == b'b' {
        i += 1;
    }
    if s[i] == b'r' {
        let mut j = i + 1;
        let mut hashes = 0;
        while s[j] == b'#' {
            hashes += 1;
            j += 1;
        }
        let mut end = vec![b'"'];
        end.extend(std::iter::repeat_n(b'#', hashes));
        let mut k = j + 1;
        while !s[k..].starts_with(&end) {
            k += 1;
        }
        return k + end.len();
    }
    let mut j = i + 1;
    while s[j] != b'"' {
        j += if s[j] == b'\\' { 2 } else { 1 };
    }
    j + 1
}

fn starts_str(s: &[u8], i: usize) -> bool {
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let after_ident = i > 0 && ident(s[i - 1]);
    match s[i] {
        b'"' => true,
        b'r' | b'b' if !after_ident => {
            let rest = &s[i + 1..];
            rest.first() == Some(&b'"')
                || (s[i] == b'r'
                    && rest
                        .iter()
                        .position(|&c| c != b'#')
                        .is_some_and(|p| p > 0 && rest[p] == b'"'))
                || (s[i] == b'b' && rest.starts_with(b"r") && starts_str(s, i + 1))
        }
        _ => false,
    }
}

/// A char literal such as `'v'` or `'\n'` at `i`, as its length.
fn char_lit(s: &[u8], i: usize) -> Option<usize> {
    if s[i] != b'\'' {
        return None;
    }
    if s.get(i + 1) == Some(&b'\\') {
        let end = s[i + 2..].iter().position(|&c| c == b'\'')?;
        return Some(end + 3);
    }
    let c = std::str::from_utf8(&s[i + 1..]).ok()?.chars().next()?;
    let n = c.len_utf8();
    (s.get(i + 1 + n) == Some(&b'\'')).then_some(n + 2)
}

/// The source without comments; strings and chars kept as they are.
fn strip_comments(text: &str) -> String {
    let s = text.as_bytes();
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with(b"//") {
            i = s[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(s.len(), |p| i + p);
        } else if s[i..].starts_with(b"/*") {
            i += s[i..].windows(2).position(|w| w == b"*/").unwrap() + 2;
        } else if starts_str(s, i) {
            let end = skip_str(s, i);
            out.extend_from_slice(&s[i..end]);
            i = end;
        } else if let Some(n) = char_lit(s, i) {
            out.extend_from_slice(&s[i..i + n]);
            i += n;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// The same text with every string literal's contents blanked, so a call
/// written inside a string is not taken for a real one. Offsets are kept.
fn code_only(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    while i < b.len() {
        if starts_str(b, i) {
            let end = skip_str(b, i);
            for c in &mut out[i + 1..end - 1] {
                if *c != b'"' {
                    *c = b' ';
                }
            }
            i = end;
        } else if let Some(n) = char_lit(b, i) {
            i += n;
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// The text inside the delimiter at `open`, and the index after its close.
fn group(s: &str, open: usize) -> (&str, usize) {
    let b = s.as_bytes();
    let mut stack = vec![close_of(b[open])];
    let mut j = open + 1;
    while let Some(&want) = stack.last() {
        if starts_str(b, j) {
            j = skip_str(b, j);
            continue;
        }
        if let Some(n) = char_lit(b, j) {
            j += n;
            continue;
        }
        match b[j] {
            c @ (b'(' | b'[' | b'{') => stack.push(close_of(c)),
            c if c == want => {
                stack.pop();
            }
            _ => {}
        }
        j += 1;
    }
    (&s[open + 1..j - 1], j)
}

fn close_of(c: u8) -> u8 {
    match c {
        b'(' => b')',
        b'[' => b']',
        _ => b'}',
    }
}

/// Splits at top-level commas, or at top-level `stop` bytes.
fn split(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let (mut out, mut start, mut depth, mut i) = (Vec::new(), 0, 0i32, 0);
    while i < b.len() {
        if starts_str(b, i) {
            i = skip_str(b, i);
            continue;
        }
        if let Some(n) = char_lit(b, i) {
            i += n;
            continue;
        }
        match b[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                out.push(normal(&s[start..i]));
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if !s[start..].trim().is_empty() {
        out.push(normal(&s[start..]));
    }
    out
}

fn normal(expr: &str) -> String {
    expr.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The names a format string captures, as in `{raw}` or `{raw:?}`. Escaped
/// braces (`{{`), escaped backslashes and `\u{...}` escapes are not captures.
fn captures(literal: &str) -> Vec<String> {
    let text = literal.replace("\\\\", "  ");
    let text = Regex::new(r"\\u\{[0-9A-Fa-f_]*\}")
        .unwrap()
        .replace_all(&text, " ")
        .replace("{{", "  ")
        .replace("}}", "  ");
    Regex::new(r"\{([A-Za-z_][A-Za-z0-9_]*)(?::[^}]*)?\}")
        .unwrap()
        .captures_iter(&text)
        .map(|cap| cap[1].to_owned())
        .collect()
}

/// Every expression that reaches a message in one file.
fn sinks(text: &str) -> Vec<String> {
    let s = strip_comments(text);
    let code = code_only(&s);
    let mut out = Vec::new();
    let call = Regex::new(
        r"\b(format|write|writeln|print|println|eprint|eprintln|panic|unreachable|todo|unimplemented|format_args|json|dbg|assert|assert_eq|assert_ne|debug_assert|debug_assert_eq|debug_assert_ne)!\s*[\(\[\{]",
    )
    .unwrap();
    for m in call.captures_iter(&code) {
        let whole = m.get(0).unwrap();
        let (inner, _) = group(&s, whole.end() - 1);
        let mut args = split(inner);
        let name = &m[1];
        if name == "json" {
            let inner = inner.trim();
            if inner.starts_with('{') {
                let (fields, _) = group(inner, 0);
                for field in split(fields) {
                    let value = match field.split_once(':') {
                        Some((k, v)) if k.trim_start().starts_with('"') => v.trim().to_owned(),
                        _ => field,
                    };
                    out.push(value);
                }
            } else {
                out.extend(args);
            }
            continue;
        }
        if name == "dbg" {
            out.extend(args);
            continue;
        }
        // The condition of `assert!` is not printed; the two sides of
        // `assert_eq!` and `assert_ne!` are, with Debug.
        let (skip, printed) = match name {
            "write" | "writeln" | "assert" | "debug_assert" => (1, 0),
            n if n.contains("assert") => (0, 2),
            _ => (0, 0),
        };
        args.drain(..skip.min(args.len()));
        out.extend(args.drain(..printed.min(args.len())));
        if args.first().is_some_and(|a| starts_str(a.as_bytes(), 0)) {
            let literal = args.remove(0);
            out.extend(captures(&literal));
        }
        out.extend(args);
    }
    // The crate's own message helpers: every argument ends up in a finding.
    let helper =
        Regex::new(r"(\bself\.|\bctx\.|\bfn\s+|[^.\w])(push|refuse|warn|reject)\s*\(").unwrap();
    for m in helper.captures_iter(&code) {
        if m[1].starts_with("fn") {
            continue;
        }
        let whole = m.get(0).unwrap();
        let (inner, _) = group(&s, whole.end() - 1);
        out.extend(split(inner));
    }
    // Shorthand fields: `Finding { key, level, message }`.
    let shorthand = Regex::new(r"[{,]\s*(got|message)\s*[,}]").unwrap();
    for m in shorthand.captures_iter(&code) {
        out.push(m[1].to_owned());
    }
    let field = Regex::new(r"\b(?:got|message):\s").unwrap();
    for m in field.find_iter(&code) {
        let b = s.as_bytes();
        let (mut k, mut depth) = (m.end(), 0i32);
        loop {
            if starts_str(b, k) {
                k = skip_str(b, k);
                continue;
            }
            match b[k] {
                b'(' | b'[' | b'{' | b'<' => depth += 1,
                b')' | b']' | b'}' | b'>' if depth == 0 => break,
                b')' | b']' | b'}' | b'>' => depth -= 1,
                b',' if depth == 0 => break,
                _ => {}
            }
            k += 1;
        }
        out.push(normal(&s[m.end()..k]));
    }
    out
}

fn safe(expr: &str) -> bool {
    let literal = starts_str(expr.as_bytes(), 0)
        || expr == "None"
        || expr == "[]"
        || expr.bytes().all(|c| c.is_ascii_digit());
    let inner = expr.trim_start_matches('&');
    let inner = inner.strip_prefix("Some(").unwrap_or(inner);
    let wrapped = ["shown(", "grammar::shown(", "shown_path(", "Redacted("]
        .iter()
        .any(|w| inner.starts_with(w));
    let harmless = expr.ends_with(".kind()")
        || expr.starts_with("format!(")
        || expr.starts_with("Level::")
        || expr.starts_with("grammar::Level::");
    literal || wrapped || harmless
}

/// The unreviewed expressions, and the reviewed ones no longer used.
fn violations(file: &str, text: &str) -> (Vec<String>, Vec<&'static str>) {
    let reviewed: BTreeSet<&str> = REVIEWED
        .iter()
        .find(|(name, _)| *name == file)
        .map(|(_, list)| list.iter().copied().collect())
        .unwrap_or_default();
    let found = sinks(text);
    let bad = found
        .iter()
        .filter(|e| !safe(e) && !reviewed.contains(e.as_str()))
        .cloned()
        .collect();
    let used: BTreeSet<&str> = found.iter().map(String::as_str).collect();
    let stale = reviewed.into_iter().filter(|r| !used.contains(r)).collect();
    (bad, stale)
}

#[test]
fn no_raw_value_reaches_a_message() {
    let mut report = Vec::new();
    let mut scanned = 0;
    for entry in fs::read_dir(src()).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = fs::read_to_string(&path).unwrap();
        if NO_ENV.contains(&file.as_str()) {
            for reader in ["Env", "Ctx", ".raw(", "std::env", "Reader"] {
                if file != "lib.rs" || !["Env", "Ctx", "Reader"].contains(&reader) {
                    assert!(!text.contains(reader), "{file} now reads {reader}; scan it");
                }
            }
            continue;
        }
        scanned += 1;
        let (bad, stale) = violations(&file, &text);
        for expr in bad {
            report.push(format!(
                "{file}: `{expr}` reaches a message; wrap it in shown, shown_path or Redacted, or review it here"
            ));
        }
        for expr in stale {
            report.push(format!(
                "{file}: reviewed `{expr}` is no longer used; remove it"
            ));
        }
    }
    assert!(scanned >= 9, "{scanned}");
    assert!(report.is_empty(), "\n{}", report.join("\n"));
}

// The guard catches the shapes a leak takes, so it can go red.
#[test]
fn the_guard_sees_a_raw_value() {
    let mut missed = Vec::new();
    for planted in [
        r#"fn f(raw: &str) -> String { format!("{raw}") }"#,
        r#"fn f(raw: &str) -> String { format!("got {}", raw) }"#,
        r#"fn f(p: &Path) { eprintln!("{}", p.display()) }"#,
        r#"fn f(raw: &str) -> InvalidSetting { InvalidSetting { key: k, expected: e, got: Some(raw.to_owned()) } }"#,
        r#"fn f(raw: &str) -> Finding { Finding { key: k, level: l, message: raw.to_owned() } }"#,
        r#"fn f(v: &str) -> Value { json!({"value": v}) }"#,
        r#"fn f(f: &mut Formatter, raw: &str) { write!(f, "{}", raw) }"#,
        // Gaps found in review: a capture after `u` or `\`, shorthand
        // fields, and macros that print but were not scanned.
        r#"fn f(raw: &str) -> String { format!("menu{raw}") }"#,
        r#"fn f(raw: &str) -> String { format!("C:\\{raw}") }"#,
        r#"fn f(got: Option<String>) -> InvalidSetting { InvalidSetting { key, expected, got } }"#,
        r#"fn f(message: String) -> Finding { Finding { key, level, message } }"#,
        r#"fn f(raw: &str) { dbg!(raw); }"#,
        r#"fn f(&mut self, raw: &str) { self.refuse(NAME, "x".into(), Some(raw.to_owned())) }"#,
        r#"fn f(ctx: &mut Ctx, raw: &str) { ctx.push(NAME, Level::Warn, raw.to_owned()) }"#,
        r#"fn f(raw: &str) { todo!("{raw}") }"#,
        r#"fn f(raw: &str) { unimplemented!("{}", raw) }"#,
        r#"fn f(ok: bool, raw: &str) { assert!(ok, "{raw}") }"#,
        r#"fn f(raw: &str) { assert_eq!(raw, "x") }"#,
        r#"fn f(ok: bool, raw: &str) { debug_assert!(ok, "{}", raw) }"#,
        r#"fn f(a: u8, raw: &str) { debug_assert_ne!(a, 1, "{raw}") }"#,
    ] {
        let (bad, _) = violations("planted.rs", planted);
        if bad.is_empty() {
            missed.push(planted);
        }
    }
    assert!(missed.is_empty(), "not caught:\n{}", missed.join("\n"));
    for clean in [
        r#"fn f(raw: &str) -> String { format!("{}", Redacted(raw)) }"#,
        r#"fn f(k: &Key, raw: &str) -> Option<String> { InvalidSetting { got: shown(k, raw) } }"#,
        r#"// format!("{raw}") in a comment
        fn f() -> &str { "format!(\"{raw}\")" }"#,
        r#"fn f() -> String { format!("\u{FFFD}{}", 3) }"#,
        r#"fn f() -> String { format!("{{raw}}") }"#,
        r#"fn f(ok: bool) { assert!(ok, "a literal") }"#,
        r#"fn f(k: &Key, raw: &str) { assert_eq!(shown(k, raw), None) }"#,
    ] {
        let (bad, _) = violations("planted.rs", clean);
        assert!(bad.is_empty(), "{clean}: {bad:?}");
    }
}
