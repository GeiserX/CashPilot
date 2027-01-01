//! CashPilot Club sends nothing about its use to anyone (docs/security-defaults.md).
use cashpilot_tools_docs::{files, read};

const WORDS: [&str; 5] = [
    "telemetry",
    "phone_home",
    "posthog",
    "mixpanel",
    "amplitude",
];

/// The code with no comments: a comment may say that there is no telemetry. Texts stay,
/// because the address of such a service is a text.
fn code(source: &str) -> String {
    let lines = source.lines().map(|line| match line.trim_start() {
        comment if comment.starts_with("//") => "",
        _ => line.split_once(" // ").map_or(line, |(code, _)| code),
    });
    lines.collect::<Vec<_>>().join("\n").to_lowercase()
}

fn words_in(source: &str) -> Vec<&'static str> {
    let code = code(source);
    WORDS
        .into_iter()
        .filter(|word| code.contains(word))
        .collect()
}

#[test]
fn no_code_reports_the_use_of_the_app() {
    let mut read_files = 0;
    for folder in ["rust/apps", "rust/crates"] {
        for path in files(folder, &[".rs", "Cargo.toml"]) {
            // A test may send such a field to see that it is refused.
            if path.contains("/tests/") {
                continue;
            }
            read_files += 1;
            assert_eq!(words_in(&read(&path)), [""; 0], "{path}");
        }
    }
    assert!(read_files > 300, "{read_files}");
    assert_eq!(words_in(&read("rust/Cargo.lock")), [""; 0]);

    for broken in [
        "use posthog::Client;",
        "const TELEMETRY_URL: &str = \"https://example.invalid/collect\";",
        "fn phone_home() {}",
        "client.post(\"https://mixpanel.example/track\") // sends it",
    ] {
        assert_eq!(words_in(broken).len(), 1, "{broken}");
    }
    assert_eq!(
        words_in("//! This crate sends no telemetry.\nlet x = 1;"),
        [""; 0]
    );
}

/// The page promises the limits of the worker for a service the owner adds.
#[test]
fn the_page_of_the_defaults_names_the_limits_of_an_own_service() {
    let page = read("docs/security-defaults.md");
    let (_, rest) = page.split_once("## Tier 1").expect("Tier 1");
    let (always_on, _) = rest.split_once("## Tier 2").expect("Tier 2");
    assert!(always_on.contains("Custom services get the catalog hardening"));
}
