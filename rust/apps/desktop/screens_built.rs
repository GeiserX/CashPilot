//! Used by build.rs and by tests/screens_built.rs: a window without its screens is blank,
//! and Tauri packs an empty folder without a word.

use std::path::Path;

/// An error when `dist` has no index.html, or lacks a script or a style sheet of it.
pub fn built(dist: &Path) -> Result<(), String> {
    let page = std::fs::read_to_string(dist.join("index.html")).unwrap_or_default();
    let named: Vec<&str> = page
        .split(['"', '\''])
        .filter(|text| text.ends_with(".js") || text.ends_with(".css"))
        .collect();
    let there = |file: &str| {
        let file = dist.join(file.trim_start_matches(['.', '/']));
        std::fs::metadata(file).is_ok_and(|f| f.is_file() && f.len() > 0)
    };
    let wrong = if page.is_empty() {
        "index.html is missing".to_owned()
    } else if let Some(file) = named.iter().find(|file| !there(file)) {
        format!("{file} is missing")
    } else if let Some(kind) = [".js", ".css"]
        .into_iter()
        .find(|kind| !named.iter().any(|file| file.ends_with(kind)))
    {
        format!("index.html names no {kind} file")
    } else {
        return Ok(());
    };
    Err(format!(
        "the screens of the window are not built ({}: {wrong}). Build them first, from the \
         folder rust: (cd apps/desktop/frontend && npm ci --ignore-scripts && npm run build)",
        dist.display()
    ))
}
