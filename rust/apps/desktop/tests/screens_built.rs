//! A build with the window stops when its screens are not built.

#[path = "../screens_built.rs"]
mod screens;

use screens::built;
use std::fs;

const PAGE: &str = r#"<!doctype html>
<script type="module" crossorigin src="/assets/index-a.js"></script>
<link rel="stylesheet" crossorigin href="/assets/index-b.css">
<div id="app"></div>"#;

#[test]
fn a_window_without_its_screens_is_not_built() {
    let dir = tempfile::TempDir::new().unwrap();
    let dist = dir.path().join("dist");
    let refused = |wanted: &str| {
        let error = built(&dist).unwrap_err();
        assert!(error.contains(wanted), "{error}");
        assert!(error.contains("npm run build"), "{error}");
    };
    refused("index.html is missing");
    fs::create_dir_all(dist.join("assets")).unwrap();
    refused("index.html is missing");
    fs::write(dist.join("index.html"), PAGE).unwrap();
    refused("/assets/index-a.js is missing");
    fs::write(dist.join("assets/index-a.js"), "run()").unwrap();
    refused("/assets/index-b.css is missing");
    fs::write(dist.join("assets/index-b.css"), "").unwrap();
    refused("/assets/index-b.css is missing");
    fs::write(dist.join("assets/index-b.css"), "a{}").unwrap();
    assert_eq!(built(&dist), Ok(()));
    fs::remove_file(dist.join("assets/index-a.js")).unwrap();
    refused("/assets/index-a.js is missing");
    fs::write(dist.join("index.html"), "<div id=\"app\"></div>").unwrap();
    refused("index.html names no .js file");
}
