//! Finds what makes a browser load from another host. The server and the worker
//! tests share it. A plain `<a>` link loads nothing until a person opens it.
use std::sync::LazyLock;

use regex::Regex;

/// `https://host`, `wss://host` or `//host`, after an optional quote.
const OUTSIDE: &str = r#"\s*["'`]?\s*(?:[a-z][a-z0-9+.-]*:)?//"#;

static TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<([a-z][a-z0-9-]*)\s[^>]*").unwrap());
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\s(?:src|href|xlink:href|poster|data|action|formaction|background)\s*={OUTSIDE}|\s(?:srcset|imagesrcset)\s*=[^>]*//|\scontent\s*=[^>]*url\s*={OUTSIDE}"
    ))
    .unwrap()
});
static CODE: LazyLock<Regex> = LazyLock::new(|| {
    // A script names a host in a string. Without the quote, `//` starts a comment.
    let string = r#"\s*["'`]\s*(?:[a-z][a-z0-9+.-]*:)?//"#;
    Regex::new(&format!(
        r"(?i)\burl\({OUTSIDE}|@import{string}|\.src\s*={string}|\b(?:fetch|import|importScripts|sendBeacon|EventSource|WebSocket|Worker)\s*\({string}|\b(?:from|import){string}"
    ))
    .unwrap()
});

/// Every place in a page, a style or a script that loads from another host.
pub fn outside_loads(text: &str) -> Vec<String> {
    let tags = TAG
        .captures_iter(text)
        .filter(|tag| !tag[1].eq_ignore_ascii_case("a") && ATTRIBUTE.is_match(&tag[0]))
        .map(|tag| tag[0].to_owned());
    let code = CODE
        .find_iter(text)
        .map(|hit| text[hit.start()..].chars().take(100).collect());
    tags.chain(code).collect()
}

/// Every source in a Content-Security-Policy that is not a keyword or `data:`.
pub fn outside_sources(policy: &str) -> Vec<&str> {
    policy
        .split(';')
        .flat_map(|directive| directive.split_whitespace().skip(1))
        .filter(|source| !source.starts_with('\'') && *source != "data:")
        .collect()
}

/// The scan must find each old load, and must accept local files and links.
pub fn prove_the_scan() {
    for load in [
        r#"<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>"#,
        r#"<link href="https://fonts.googleapis.com/css2?family=X" rel="stylesheet">"#,
        r#"<script async src="https://cdn.jsdelivr.net/npm/chart.js"></script>"#,
        r#"<img alt="" src=//tracker.example/p.gif>"#,
        r#"<img srcset="/a.png 1x, https://tracker.example/b.png 2x">"#,
        "@font-face { src: url(https://fonts.gstatic.com/s/x.woff2) }",
        "@import 'https://fonts.googleapis.com/css2?family=X';",
        "@import url(\"//fonts.googleapis.com/css2?family=X\");",
        "fetch('https://api.example.com/rates')",
        "img.src = `https://pixel.example/${id}`",
        "new WebSocket('wss://example.com/live')",
        "import x from 'https://esm.example/x.js'",
    ] {
        assert!(!outside_loads(load).is_empty(), "the scan misses {load}");
    }
    for local in [
        r#"<link rel="stylesheet" href="/prefix/static/css/fonts.css?v=1">"#,
        r#"<a class="x" href="https://github.com/GeiserX/CashPilot" target="_blank">x</a>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1">"#,
        "url(\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'%3E\")",
        "url(../fonts/x.woff2)",
        "fetch('/api/services')",
        "// a value read from\n// the catalog",
    ] {
        assert_eq!(outside_loads(local), Vec::<String>::new(), "{local}");
    }
    assert_eq!(
        outside_sources("script-src 'self' https://cdn.example/x.js 'nonce-a'; img-src data: *"),
        ["https://cdn.example/x.js", "*"]
    );
}
