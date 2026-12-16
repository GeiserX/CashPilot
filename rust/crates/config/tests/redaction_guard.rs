//! A raw value from the environment never reaches a message unredacted.
//!
//! The types hold the main line: a finding's message and an error's `got`
//! and `expected` are `Shown`, which has no conversion from a `String` (the
//! `compile_fail` examples on `Shown` prove it). This test holds the rest:
//!
//! - A `Shown` is built only at the constructors listed in `CONSTRUCTORS`.
//! - Every format, write, print, log, panic and `json!` call in `src/`, and
//!   every `write_str` and `push_str`, is read. Each argument (and each
//!   `{name}` captured by a format string) must be, as a whole expression, a
//!   literal, a call to `shown`, `shown_path`, `Redacted`, `format!` or
//!   `shown!`, or an expression reviewed below. A new argument fails this
//!   test until it is wrapped or reviewed, and a reviewed entry that is no
//!   longer used fails too.
use regex::Regex;
use std::{collections::BTreeSet, fs, path::PathBuf};

/// Expressions that never hold a value from the environment, by file. A
/// `Shown` here is already through the gate; its type says so.
const REVIEWED: &[(&str, &[&str])] = &[
    (
        "check.rs",
        &[
            // JSON output. Key names come from the schema; values and
            // messages are `Shown`; the rest are flags, kinds and codes.
            "e.key",
            "f.key.as_str()",
            "e.value.as_deref()",
            "f.message.as_str()",
            "e.set()",
            "e.read_only",
            "e.rejected",
            "e.secret",
            "e.source.describe()",
            "e.source.kind()",
            "role.name()",
            "self.role.name()",
            "self.exit_code()",
            "report.json()",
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
            // Source's Debug: a fixed kind name.
            "other.kind()",
        ],
    ),
    (
        "grammar.rs",
        &[
            // InvalidSetting's Display: a key name and `Shown` fields.
            "self.key",
            "self.expected",
            "got.quoted()",
            // Finding's and Shown's Display: `Shown` text.
            "&self.message",
            "&self.0",
            // SafeText for Type, Default and Source: schema text, and paths
            // through shown_path.
            "&self.describe()",
            // shown!: each argument is wrapped in Safe, which needs SafeText.
            "$fmt $(, $crate::Safe(&$arg))*",
            // A key name and a schema type, in panics for a wrong caller.
            "name",
            "other",
            // The body of quote() and of Redacted itself.
            "shown.escape_debug()",
            "&redact(self.0)",
            // redact_message_naming_dir: a fixed placeholder, and each data
            // directory spelling through redact itself.
            "PLACEHOLDER",
            "&redact(form)",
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
            // Schema constants, and a key name in a panic for a wrong caller.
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
        "worker.rs",
        &[
            // The worker's own address and image, built for use.
            "local_ip",
            "port",
            "self.common.version",
        ],
    ),
];

/// Files that never read the environment, so they hold no raw value.
const NO_ENV: &[&str] = &["generate.rs", "lib.rs", "addresses.rs"];

/// Every place a `Shown` is made, by what it is made from. All are in
/// grammar.rs; a `Shown(` or `Self(` anywhere else fails, as does a new one here.
const CONSTRUCTORS: &[&str] = &[
    // The type itself.
    "String",
    // shown(): the whole value or HIDDEN_URL, decided on the whole value.
    "if hidden { HIDDEN_URL.into() } else { raw.to_owned() }",
    // shown_path(): a path through Redacted.
    "Redacted(&path.display().to_string()).to_string()",
    // shown_name(): a variable name of letters, digits and `_` only.
    "name.to_owned()",
    // Shown::quoted(), shown!'s checked arguments, and From<&'static str>.
    "quote(&self.0)",
    "args.to_string()",
    "text.to_owned()",
];

/// What each `Shown` is built from in one file, and the problems found.
fn constructors(file: &str, text: &str) -> (Vec<String>, Vec<String>) {
    let s = strip_comments(text);
    let code = code_only(&s);
    let (mut made, mut problems) = (Vec::new(), Vec::new());
    let ctor = Regex::new(r"\b(Shown|Self)\s*\(").unwrap();
    for m in ctor.captures_iter(&code) {
        let whole = m.get(0).unwrap();
        if file != "grammar.rs" {
            if &m[1] == "Shown" {
                problems.push(format!(
                    "{file} builds a Shown; use shown, shown_path or shown!"
                ));
            }
            continue;
        }
        made.push(normal(group(&s, whole.end() - 1).0));
    }
    // A `&'static str` is trusted, so none may be made at run time; and only
    // shown! may call the unchecked constructor.
    for (needle, why) in [
        ("leak(", "makes a 'static str at run time"),
        ("unsafe", "could forge a Shown"),
        ("transmute", "could forge a Shown"),
    ] {
        if code.contains(needle) {
            problems.push(format!("{file}: `{needle}` {why}"));
        }
    }
    let unchecked = code.matches("__formatted").count();
    if unchecked > 0 && (file != "grammar.rs" || unchecked != 2) {
        problems.push(format!("{file} calls Shown::__formatted outside shown!"));
    }
    (made, problems)
}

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
        r"\b(format|write|writeln|print|println|eprint|eprintln|panic|unreachable|todo|unimplemented|format_args|json|dbg|assert|assert_eq|assert_ne|debug_assert|debug_assert_eq|debug_assert_ne|trace|debug|info|warn|error)!\s*[\(\[\{]",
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
    // Text written straight into output.
    let method = Regex::new(r"\.(write_str|push_str)\s*\(").unwrap();
    for m in method.captures_iter(&code) {
        let whole = m.get(0).unwrap();
        let (inner, _) = group(&s, whole.end() - 1);
        out.extend(split(inner));
    }
    out
}

/// Whether `expr`, as a whole, is `prefix(...)`.
fn whole_call(expr: &str, prefix: &str) -> bool {
    expr.starts_with(prefix)
        && prefix.ends_with('(')
        && group(expr, prefix.len() - 1).1 == expr.len()
}

/// Safe as a whole expression: a prefix is never enough, so
/// `"lit".to_owned() + raw` and `format!("x") + raw` are not safe.
fn safe(expr: &str) -> bool {
    let mut e = expr.trim().trim_start_matches('&');
    while let Some(inner) = [".into()", ".to_owned()", ".to_string()", ".as_str()"]
        .iter()
        .find_map(|suffix| e.strip_suffix(suffix))
    {
        e = inner;
    }
    if whole_call(e, "Some(") {
        e = &e["Some(".len()..e.len() - 1];
    }
    let literal = (starts_str(e.as_bytes(), 0) && skip_str(e.as_bytes(), 0) == e.len())
        || e == "None"
        || e == "[]"
        || (!e.is_empty() && e.bytes().all(|c| c.is_ascii_digit()));
    let wrapped = [
        "shown(",
        "grammar::shown(",
        "shown_path(",
        "Redacted(",
        "format!(",
        "shown!(",
        "crate::shown!(",
    ]
    .iter()
    .any(|w| whole_call(e, w));
    let harmless = Regex::new(r"^((grammar::)?Level::\w+|[\w.]+\.kind\(\))$")
        .unwrap()
        .is_match(e);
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

/// Direct reads of the environment in one file. `check` takes every
/// decision from how the start read the environment (`Loaded`, its `reads`,
/// and the shared readers it passes the snapshot to), so it never looks at
/// the snapshot or the process environment itself.
fn direct_env_reads(text: &str) -> Vec<String> {
    let code = code_only(&strip_comments(text));
    let read = Regex::new(
        r"\benv\s*(\.|\[)|\bstd\s*::\s*env\b|\benv\s*::|\bEnv\s*::|\.\s*(raw|utf8|names)\s*\(|\bnonblank\b",
    )
    .unwrap();
    read.find_iter(&code)
        .map(|m| {
            let line = code[..m.start()].matches('\n').count() + 1;
            format!("line {line}: `{}`", m.as_str())
        })
        .collect()
}

// Gemini round 4, item 3: check reads the environment only through the
// start's own read, so the two cannot decide differently.
#[test]
fn check_never_reads_the_environment_itself() {
    let text = fs::read_to_string(src().join("check.rs")).unwrap();
    let reads = direct_env_reads(&text);
    assert!(
        reads.is_empty(),
        "check.rs reads the environment:\n{}",
        reads.join("\n")
    );
}

// The lint goes red on each way check could read the environment.
#[test]
fn the_env_lint_sees_a_direct_read() {
    for planted in [
        r#"fn f(env: &Env) -> bool { env.raw("X").is_some() }"#,
        r#"fn f(e: &Env) -> bool { e.utf8("X") }"#,
        r#"fn f(e: &Env) -> usize { e.names().count() }"#,
        r#"fn f() -> bool { std::env::var("X").is_ok() }"#,
        r#"fn f() -> bool { env::var_os("X").is_some() }"#,
        r#"fn f() -> Env { Env::from_process() }"#,
        r#"fn f(env: &Env) -> Option<&str> { nonblank(env, "X") }"#,
    ] {
        assert!(
            !direct_env_reads(planted).is_empty(),
            "not caught: {planted}"
        );
    }
    for clean in [
        r#"fn f(env: &Env) -> Report { finish(Role::Server, env, ServerSettings::read(env)) }"#,
        r#"fn f(r: &Reads) -> bool { r.set("X") } // env.raw("X") in a comment"#,
        r#"fn f() -> &'static str { "env.raw(X)" }"#,
    ] {
        assert!(direct_env_reads(clean).is_empty(), "{clean}");
    }
}

#[test]
fn a_shown_is_made_only_at_its_constructors() {
    let (mut made, mut problems) = (Vec::new(), Vec::new());
    for entry in fs::read_dir(src()).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        let (m, p) = constructors(&file, &fs::read_to_string(&path).unwrap());
        made.extend(m);
        problems.extend(p);
    }
    made.sort();
    let mut expected: Vec<String> = CONSTRUCTORS.iter().map(|c| c.to_string()).collect();
    expected.sort();
    assert_eq!(made, expected, "a Shown is made somewhere new");
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

// The constructor check goes red on a new constructor or a forged string.
#[test]
fn the_constructor_check_sees_a_new_constructor() {
    let (made, _) = constructors(
        "grammar.rs",
        "fn f(raw: &str) -> Shown { Shown(raw.to_owned()) }",
    );
    assert_eq!(made, ["raw.to_owned()"]);
    for (file, planted) in [
        (
            "check.rs",
            "fn f(raw: &str) -> Shown { Shown(raw.to_owned()) }",
        ),
        (
            "check.rs",
            "fn f(raw: String) -> Shown { Shown::from(&*raw.leak()) }",
        ),
        (
            "check.rs",
            "fn f(a: std::fmt::Arguments) -> Shown { Shown::__formatted(a) }",
        ),
        (
            "check.rs",
            "fn f(raw: &str) -> &'static str { unsafe { std::mem::transmute(raw) } }",
        ),
    ] {
        let (_, problems) = constructors(file, planted);
        assert!(!problems.is_empty(), "not caught: {planted}");
    }
}

// The guard catches the shapes a leak takes, so it can go red.
#[test]
fn the_guard_sees_a_raw_value() {
    let mut missed = Vec::new();
    for planted in [
        r#"fn f(raw: &str) -> String { format!("{raw}") }"#,
        r#"fn f(raw: &str) -> String { format!("got {}", raw) }"#,
        r#"fn f(p: &Path) { eprintln!("{}", p.display()) }"#,
        r#"fn f(v: &str) -> Value { json!({"value": v}) }"#,
        r#"fn f(f: &mut Formatter, raw: &str) { write!(f, "{}", raw) }"#,
        // Gaps found in review: a capture after `u` or `\`, and macros
        // that print but were not scanned. Fields and the message helpers
        // take `Shown` now, so a String there no longer compiles (the
        // compile_fail examples on `Shown`).
        r#"fn f(raw: &str) -> String { format!("menu{raw}") }"#,
        r#"fn f(raw: &str) -> String { format!("C:\\{raw}") }"#,
        r#"fn f(raw: &str) { dbg!(raw); }"#,
        r#"fn f(raw: &str) { todo!("{raw}") }"#,
        r#"fn f(raw: &str) { unimplemented!("{}", raw) }"#,
        r#"fn f(ok: bool, raw: &str) { assert!(ok, "{raw}") }"#,
        r#"fn f(raw: &str) { assert_eq!(raw, "x") }"#,
        r#"fn f(ok: bool, raw: &str) { debug_assert!(ok, "{}", raw) }"#,
        r#"fn f(a: u8, raw: &str) { debug_assert_ne!(a, 1, "{raw}") }"#,
        // Gemini round 3: a safe prefix with a raw tail, and sinks that
        // were not scanned.
        r#"fn f(raw: &str) -> String { format!("{}", "lit".to_owned() + raw) }"#,
        r#"fn f(raw: &str) -> String { format!("{}", format!("x") + raw) }"#,
        r#"fn f(a: &str, raw: &str) { eprintln!("{}", Redacted(a).to_string() + raw) }"#,
        r#"fn f(k: &Key, a: &str, raw: &str) -> String { format!("{}", shown(k, a).unwrap() + raw) }"#,
        r#"fn f(e: &Error, raw: &str) -> String { format!("{}", e.kind().to_string() + raw) }"#,
        r#"fn f(f: &mut Formatter, raw: &str) -> fmt::Result { f.write_str(raw) }"#,
        r#"fn f(out: &mut String, raw: &str) { out.push_str(raw) }"#,
        r#"fn f(raw: &str) { warn!("{raw}") }"#,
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
        r#"fn f(a: &str) -> String { format!("{}", Redacted(a).to_string()) }"#,
        r#"fn f(out: &mut String) { out.push_str(&format!("{}", "x".to_owned())) }"#,
        r#"fn f(e: &Error) -> String { format!("{}", e.kind()) }"#,
    ] {
        let (bad, _) = violations("planted.rs", clean);
        assert!(bad.is_empty(), "{clean}: {bad:?}");
    }
}
