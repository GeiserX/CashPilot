//! No tracked file states a password. Secret scanners look for random tokens, so they passed a
//! short phrase after the word "password:" that stood in a public file for months. This looks for
//! the way a person writes one down, and not for how random the value is.
use cashpilot_tools_docs::{git, re, read, root, skip};
use regex::Regex;
use std::{fs, sync::LazyLock};

/// `<name> is|:|= <value>`, with the value in one kind of quotes or in none.
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    let value = r"[A-Za-z0-9_@.+-]{6,}";
    re(&format!(
        r#"(?i)(password|passwd|passphrase|secret|api[_-]?key|auth[_-]?token)\s*(?:is|:|=)\s*(?:"({value})"|'({value})'|`({value})`|({value}))"#
    ))
});
/// The line talks about a credential and states none.
static ABOUT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)example|placeholder|your-|<[a-z]|\$\{|\$\(|getenv|os\.environ|environment|NOT recorded|the (password|secret|token|key)|a (password|secret|token|key)|app signing key|upload key|document\.|getElementById",
    )
});
/// The name of an environment variable. In capitals only: without that, every line with
/// "api_key" would be let through.
static VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| re(r"[A-Z][A-Z0-9]*_(KEY|PASSWORD|TOKEN|SECRET|PASSPHRASE)"));

/// A digit, or two separators: a word of a language has neither.
fn looks_like_a_secret(value: &str) -> bool {
    value.contains(|c: char| c.is_ascii_digit()) || value.matches(['-', '@', '_']).count() >= 2
}

fn stated(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| !ABOUT.is_match(line) && !VARIABLE.is_match(line))
        .filter(|line| {
            ASSIGNMENT.captures_iter(line).any(|found| {
                // Without quotes, `name(` and `path::` are code that gets a value.
                let called = found.get(5).is_some_and(|value| {
                    let after = &line[value.end()..];
                    after.starts_with('(') || after.starts_with("::")
                });
                let value = (2..=5)
                    .find_map(|i| found.get(i))
                    .expect("a value")
                    .as_str();
                let name = found[1].to_lowercase().replace(['_', '-'], "");
                !called && value.to_lowercase() != name && looks_like_a_secret(value)
            })
        })
        .collect()
}

/// The files in tests/ hold invented credentials on purpose. GitGuardian reads those.
#[test]
fn no_tracked_file_states_a_credential() {
    let Some(tracked) = git(&["ls-files", "-z"]) else {
        return skip("not a git checkout");
    };
    let (mut read, mut found) = (0, Vec::new());
    for file in tracked
        .split('\0')
        .filter(|f| !f.is_empty() && !f.starts_with("tests/"))
    {
        // What is not text holds no sentence about a password.
        if let Ok(text) = fs::read_to_string(root().join(file)) {
            read += 1;
            found.extend(stated(&text).iter().map(|line| {
                let line: String = line.trim().chars().take(120).collect();
                format!("{file}: {line}")
            }));
        }
    }
    assert!(read > 1000, "only {read} files were read");
    assert_eq!(
        found, [""; 0],
        "this repository is public: remove the value and change it where it is used"
    );
}

/// The values are put in at run time, so that no scanner finds a credential in this file.
#[test]
fn the_check_finds_a_credential_that_a_person_wrote_down() {
    for (before, value, after) in [
        // The line that stood in a public file.
        (
            "- **Signing keystore:** password: `",
            "cashpilot-release-2026",
            "`",
        ),
        ("password = \"", "hunter2-abcdef", "\""),
        ("password = '", "hunter2-abcdef", "'"),
        ("api_key: `", "made-up-0123456789", "`"),
        ("auth_token is ", "aaaa-bbbb-cccc-dddd", ""),
        // A value where code often has a call.
        ("let secret = ", "made-up-0123456789", ";"),
        ("let secret = \"", "made-up-0123456789", "\"::to_owned(x);"),
        ("password: ", "made-up-0123456789", " (the old one)"),
    ] {
        let line = format!("{before}{value}{after}");
        let page = format!("{}\n{line}\n", read("SECURITY.md"));
        assert_eq!(stated(&page), [line]);
    }
}

#[test]
fn the_check_lets_a_line_about_a_credential_through() {
    for line in [
        "self.password = password",
        "apiKey = localKey",
        "password = os.getenv(\"CASHPILOT_PASSWORD\")",
        "password: your-password-here",
        "| `CASHPILOT_ADMIN_API_KEY` | unset | Bearer auth. |",
        "the password is not recorded here",
        "MODE_PASSPHRASE = \"passphrase\"",
        "let secret = cashpilot_store_server::is_secret_config_key(&key);",
        "let secret = read_the_stored_one(&key);",
    ] {
        assert_eq!(stated(line), [""; 0]);
    }
}
