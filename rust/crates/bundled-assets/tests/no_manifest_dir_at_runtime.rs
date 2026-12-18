use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn rust_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    StringLit(String),
    CharLit,
    Punct(char),
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    line: usize,
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_'
}

fn is_ident_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn tokenize_rust(source: &str) -> Vec<Token> {
    let chars: Vec<char> = source.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut tokens = Vec::new();

    while i < len {
        let ch = chars[i];
        if ch == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }

        // Line comment
        if ch == '/' && i + 1 < len && chars[i + 1] == '/' {
            i += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        // Nested block comment
        if ch == '/' && i + 1 < len && chars[i + 1] == '*' {
            i += 2;
            let mut nest = 1usize;
            while i < len && nest > 0 {
                if chars[i] == '\n' {
                    line += 1;
                    i += 1;
                } else if chars[i] == '/' && i + 1 < len && chars[i + 1] == '*' {
                    nest += 1;
                    i += 2;
                } else if chars[i] == '*' && i + 1 < len && chars[i + 1] == '/' {
                    nest -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }

        // Raw string literals: r"...", r#"..."#, br#"..."#, cr#"..."#
        let raw_prefix_len = if ch == 'r' {
            Some(1)
        } else if (ch == 'b' || ch == 'c') && i + 1 < len && chars[i + 1] == 'r' {
            Some(2)
        } else {
            None
        };
        if let Some(plen) = raw_prefix_len {
            let mut j = i + plen;
            let mut hashes = 0usize;
            while j < len && chars[j] == '#' {
                hashes += 1;
                j += 1;
            }
            if j < len && chars[j] == '"' {
                let start_line = line;
                j += 1;
                let mut content = String::new();
                while j < len {
                    if chars[j] == '"' {
                        let mut k = j + 1;
                        let mut matched = 0usize;
                        while matched < hashes && k < len && chars[k] == '#' {
                            matched += 1;
                            k += 1;
                        }
                        if matched == hashes {
                            j = k;
                            break;
                        }
                    }
                    if chars[j] == '\n' {
                        line += 1;
                    }
                    content.push(chars[j]);
                    j += 1;
                }
                tokens.push(Token {
                    kind: TokenKind::StringLit(content),
                    line: start_line,
                });
                i = j;
                continue;
            }
        }

        // Byte / C string literal: b"..." or c"..."
        if (ch == 'b' || ch == 'c') && i + 1 < len && chars[i + 1] == '"' {
            let start_line = line;
            i += 2;
            let mut content = String::new();
            while i < len {
                if chars[i] == '\\' && i + 1 < len {
                    content.push(chars[i]);
                    content.push(chars[i + 1]);
                    if chars[i + 1] == '\n' {
                        line += 1;
                    }
                    i += 2;
                    continue;
                }
                if chars[i] == '"' {
                    i += 1;
                    break;
                }
                if chars[i] == '\n' {
                    line += 1;
                }
                content.push(chars[i]);
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::StringLit(content),
                line: start_line,
            });
            continue;
        }

        // Normal string literal: "..."
        if ch == '"' {
            let start_line = line;
            i += 1;
            let mut content = String::new();
            while i < len {
                if chars[i] == '\\' && i + 1 < len {
                    content.push(chars[i]);
                    content.push(chars[i + 1]);
                    if chars[i + 1] == '\n' {
                        line += 1;
                    }
                    i += 2;
                    continue;
                }
                if chars[i] == '"' {
                    i += 1;
                    break;
                }
                if chars[i] == '\n' {
                    line += 1;
                }
                content.push(chars[i]);
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::StringLit(content),
                line: start_line,
            });
            continue;
        }

        // Byte char literal: b'...'
        if ch == 'b' && i + 1 < len && chars[i + 1] == '\'' {
            let start_line = line;
            i += 2;
            while i < len {
                if chars[i] == '\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if chars[i] == '\'' {
                    i += 1;
                    break;
                }
                if chars[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::CharLit,
                line: start_line,
            });
            continue;
        }

        // Char literal vs lifetime: '\...' or '<char>'
        if ch == '\'' {
            if i + 1 < len && chars[i + 1] == '\\' {
                let start_line = line;
                i += 2;
                while i < len {
                    if chars[i] == '\'' {
                        i += 1;
                        break;
                    }
                    if chars[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
                tokens.push(Token {
                    kind: TokenKind::CharLit,
                    line: start_line,
                });
                continue;
            }
            if i + 2 < len && chars[i + 1] != '\'' && chars[i + 2] == '\'' {
                let start_line = line;
                if chars[i + 1] == '\n' {
                    line += 1;
                }
                i += 3;
                tokens.push(Token {
                    kind: TokenKind::CharLit,
                    line: start_line,
                });
                continue;
            }
            tokens.push(Token {
                kind: TokenKind::Punct('\''),
                line,
            });
            i += 1;
            continue;
        }

        // Identifier
        if is_ident_start(ch) {
            let start_line = line;
            let start = i;
            i += 1;
            while i < len && is_ident_continue(chars[i]) {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            tokens.push(Token {
                kind: TokenKind::Ident(ident),
                line: start_line,
            });
            continue;
        }

        tokens.push(Token {
            kind: TokenKind::Punct(ch),
            line,
        });
        i += 1;
    }

    tokens
}

fn find_matching_delim(tokens: &[Token], open_idx: usize, open: char, close: char) -> usize {
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < tokens.len() {
        match tokens[i].kind {
            TokenKind::Punct(c) if c == open => depth += 1,
            TokenKind::Punct(c) if c == close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    tokens.len().saturating_sub(1)
}

fn is_cfg_test_attr(tokens: &[Token], idx: usize) -> Option<usize> {
    // Match `#[cfg(test)]` or `#[cfg(all(test, ...))]`
    if idx + 4 >= tokens.len() {
        return None;
    }
    if tokens[idx].kind != TokenKind::Punct('#') || tokens[idx + 1].kind != TokenKind::Punct('[') {
        return None;
    }
    let close_bracket = find_matching_delim(tokens, idx + 1, '[', ']');
    let inner = &tokens[idx + 2..close_bracket];
    if inner.len() < 4 {
        return None;
    }
    if inner[0].kind != TokenKind::Ident("cfg".to_owned()) || inner[1].kind != TokenKind::Punct('(')
    {
        return None;
    }
    let cfg_body = &inner[2..inner.len().saturating_sub(1)];
    let is_test = (cfg_body.len() == 1 && cfg_body[0].kind == TokenKind::Ident("test".to_owned()))
        || (cfg_body.len() >= 4
            && cfg_body[0].kind == TokenKind::Ident("all".to_owned())
            && cfg_body[1].kind == TokenKind::Punct('(')
            && cfg_body[2].kind == TokenKind::Ident("test".to_owned())
            && cfg_body[3].kind == TokenKind::Punct(','));
    if is_test {
        Some(close_bracket + 1)
    } else {
        None
    }
}

/// Remove `#[cfg(test)]` and `#[cfg(all(test, ...))]` items using the tokenized
/// stream so `{`/`}` inside strings, raw strings, char literals, or comments
/// never corrupt brace depth.
fn strip_cfg_test_tokens(tokens: &[Token]) -> Vec<Token> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if let Some(after_attr) = is_cfg_test_attr(tokens, i) {
            i = after_attr;
            // Skip any chained outer attributes on the same test item.
            while i + 1 < tokens.len()
                && tokens[i].kind == TokenKind::Punct('#')
                && tokens[i + 1].kind == TokenKind::Punct('[')
            {
                i = find_matching_delim(tokens, i + 1, '[', ']') + 1;
            }
            // Skip the item body until `;` at brace depth 0 or matching `{ ... }`.
            while i < tokens.len() {
                match tokens[i].kind {
                    TokenKind::Punct(';') => {
                        i += 1;
                        break;
                    }
                    TokenKind::Punct('{') => {
                        i = find_matching_delim(tokens, i, '{', '}') + 1;
                        break;
                    }
                    _ => i += 1,
                }
            }
            continue;
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

const FORBIDDEN: &[&str] = &[
    "CARGO_MANIFEST_DIR",
    "shipped_services",
    "../../../services",
    "../../../app/i18n",
    "../../../../server/",
];

fn scan_runtime_source(source: &str) -> Vec<String> {
    let tokens = strip_cfg_test_tokens(&tokenize_rust(source));
    let mut violations = Vec::new();

    for (idx, tok) in tokens.iter().enumerate() {
        match &tok.kind {
            TokenKind::StringLit(content) => {
                for &needle in FORBIDDEN {
                    if content.contains(needle) {
                        violations.push(format!("line {} contains {:?}", tok.line, needle));
                    }
                }
            }
            TokenKind::Ident(ident) => {
                if ident == "shipped_services" {
                    violations.push(format!(
                        "line {} references forbidden identifier \"shipped_services\"",
                        tok.line
                    ));
                }
                if (ident == "env" || ident == "option_env")
                    && idx + 2 < tokens.len()
                    && tokens[idx + 1].kind == TokenKind::Punct('!')
                {
                    let delim = match tokens[idx + 2].kind {
                        TokenKind::Punct('(') => Some(('(', ')')),
                        TokenKind::Punct('[') => Some(('[', ']')),
                        TokenKind::Punct('{') => Some(('{', '}')),
                        _ => None,
                    };
                    if let Some((open, close)) = delim {
                        let end = find_matching_delim(&tokens, idx + 2, open, close);
                        let args = &tokens[idx + 3..end];
                        let valid_single_lit =
                            matches!(args.first().map(|t| &t.kind), Some(TokenKind::StringLit(_)))
                                && (args.len() == 1
                                    || matches!(
                                        args.get(1).map(|t| &t.kind),
                                        Some(TokenKind::Punct(','))
                                    ));
                        if !valid_single_lit {
                            violations.push(format!(
                                "line {} invokes {ident}! without a plain string literal argument",
                                tok.line
                            ));
                        }
                    }
                }
            }
            TokenKind::CharLit | TokenKind::Punct(_) => {}
        }
    }

    violations
}

#[test]
fn static_scan_catches_env_concat_and_brace_string_in_cfg_test_dodges() {
    // Dodge 1: obfuscating CARGO_MANIFEST_DIR via env!(concat!(...)) / option_env!(concat!(...))
    let env_concat = r#"
        fn sneak() -> &'static str {
            env!(concat!("CARGO_MANIFEST", "_DIR"))
        }
    "#;
    let v1 = scan_runtime_source(env_concat);
    assert!(
        !v1.is_empty(),
        "expected env!(concat!(...)) dodge to be flagged"
    );

    let option_env_concat = r#"
        fn sneak_opt() -> Option<&'static str> {
            option_env!(concat!("CARGO_MANIFEST", "_DIR"))
        }
    "#;
    let v1b = scan_runtime_source(option_env_concat);
    assert!(
        !v1b.is_empty(),
        "expected option_env!(concat!(...)) dodge to be flagged"
    );

    // Dodge 2: unmatched "{" / '{' / r#"{"# inside #[cfg(test)] followed by a real runtime read
    let brace_dodge = r##"
        #[cfg(test)]
        mod tests {
            fn trick() {
                let _a = "{";
                let _b = '{';
                let _c = r#"{"#;
                let _d = env!("CARGO_MANIFEST_DIR");
            }
        }

        pub fn production_fn() -> &'static str {
            env!("CARGO_MANIFEST_DIR")
        }
    "##;
    let v2 = scan_runtime_source(brace_dodge);
    assert!(
        !v2.is_empty(),
        "expected runtime read after #[cfg(test)] containing \"{{\" / '{{' to be flagged"
    );

    // Control: legitimate runtime env!("OUT_DIR") + #[cfg(test)] with CARGO_MANIFEST_DIR passes.
    let clean = r##"
        pub const OUT: &str = env!("OUT_DIR");
        pub const TAG: Option<&str> = option_env!("CASHPILOT_BUILD_TAG");
        #[cfg(test)]
        mod tests {
            fn fixture() {
                let _brace = "{";
                let _ch = '{';
                let _ = env!("CARGO_MANIFEST_DIR");
            }
        }
    "##;
    let v_clean = scan_runtime_source(clean);
    assert!(
        v_clean.is_empty(),
        "expected clean source to pass, got: {v_clean:?}"
    );
}

#[test]
fn no_runtime_source_file_resolves_through_cargo_manifest_dir_or_source_tree() {
    let root = rust_root();
    let mut files = Vec::new();
    for group in ["crates", "apps"] {
        let group_dir = root.join(group);
        for entry in fs::read_dir(&group_dir).unwrap() {
            let entry = entry.unwrap();
            let src_dir = entry.path().join("src");
            collect_rs_files(&src_dir, &mut files);
        }
    }
    assert!(
        files.len() > 50,
        "expected to scan workspace runtime sources, found only {}",
        files.len()
    );

    let mut violations = Vec::new();
    for file in files {
        let raw = fs::read_to_string(&file).unwrap();
        let rel = file.strip_prefix(&root).unwrap_or(&file);
        for issue in scan_runtime_source(&raw) {
            violations.push(format!("{}: {issue}", rel.display()));
        }
    }

    assert!(
        violations.is_empty(),
        "runtime code must not resolve assets via CARGO_MANIFEST_DIR or the source tree:\n{}",
        violations.join("\n")
    );
}

#[test]
fn bundled_assets_load_cleanly_from_isolated_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    let prev = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();

    let result = std::panic::catch_unwind(|| {
        let services: Vec<_> = cashpilot_bundled_assets::service_entries().collect();
        assert!(
            services.len() >= 50,
            "expected >= 50 bundled services, got {}",
            services.len()
        );
        assert!(
            cashpilot_bundled_assets::ratings_yml().is_some(),
            "bundled _ratings.yml must be present"
        );
        assert!(
            cashpilot_bundled_assets::catalog_overlay_yml("es").is_some(),
            "bundled catalog _i18n/es.yml must be present"
        );

        let themes: Value =
            serde_json::from_slice(cashpilot_bundled_assets::themes_json()).unwrap();
        assert_eq!(themes["default"], "classic");
        assert!(
            themes["themes"].as_array().unwrap().len() >= 5,
            "expected >= 5 bundled themes"
        );

        const REQUIRED_LOCALES: &[&str] = &[
            "en", "es", "pt-BR", "fr", "de", "it", "nl", "pl", "ru", "uk", "tr", "ar", "hi", "id",
            "vi", "th", "fil", "zh-Hans", "ja", "ko",
        ];
        for &code in REQUIRED_LOCALES {
            let raw = cashpilot_bundled_assets::locale_json(code)
                .unwrap_or_else(|| panic!("missing bundled locale {code}"));
            let parsed: Value = serde_json::from_slice(raw).unwrap();
            assert!(
                parsed.as_object().is_some_and(|m| !m.is_empty()),
                "locale {code} must be a non-empty JSON object"
            );
        }

        assert!(
            cashpilot_bundled_assets::static_file("favicon.svg").is_some(),
            "bundled static favicon.svg must be present"
        );
        assert!(
            cashpilot_bundled_assets::static_file("css/style.css").is_some(),
            "bundled static css/style.css must be present"
        );
    });

    std::env::set_current_dir(prev).unwrap();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}
