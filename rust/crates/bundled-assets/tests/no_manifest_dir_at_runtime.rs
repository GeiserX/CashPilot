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

/// Strip `#[cfg(test)]` trailing module/test items so the static guard checks
/// only production runtime code while still allowing unit tests to load
/// fixtures from the checkout.
fn strip_cfg_test_sections(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut lines = source.lines().peekable();
    let mut skipping_brace_depth: Option<i32> = None;
    let mut pending_cfg_test = false;

    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if let Some(depth) = skipping_brace_depth.as_mut() {
            for ch in line.chars() {
                match ch {
                    '{' => *depth += 1,
                    '}' => *depth -= 1,
                    _ => {}
                }
            }
            if *depth <= 0 {
                skipping_brace_depth = None;
            }
            continue;
        }

        if trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[cfg(all(test,") {
            pending_cfg_test = true;
            continue;
        }

        if pending_cfg_test {
            if trimmed.starts_with("#[") || trimmed.is_empty() || trimmed.starts_with("//") {
                continue;
            }
            let opens = line.chars().filter(|&c| c == '{').count() as i32;
            let closes = line.chars().filter(|&c| c == '}').count() as i32;
            let net = opens - closes;
            if net > 0 {
                skipping_brace_depth = Some(net);
            } else if opens == 0 && !trimmed.ends_with(';') {
                // Multi-line function signature before opening brace.
                let mut depth = 0i32;
                for next_line in lines.by_ref() {
                    for ch in next_line.chars() {
                        match ch {
                            '{' => depth += 1,
                            '}' => depth -= 1,
                            _ => {}
                        }
                    }
                    if depth > 0 {
                        skipping_brace_depth = Some(depth);
                        break;
                    }
                    if next_line.trim().ends_with(';') {
                        break;
                    }
                }
            }
            pending_cfg_test = false;
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }
    out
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

    const FORBIDDEN: &[&str] = &[
        "CARGO_MANIFEST_DIR",
        "shipped_services",
        "../../../services",
        "../../../app/i18n",
        "../../../../server/",
    ];

    let mut violations = Vec::new();
    for file in files {
        let raw = fs::read_to_string(&file).unwrap();
        let runtime_code = strip_cfg_test_sections(&raw);
        for (idx, line) in runtime_code.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            for &needle in FORBIDDEN {
                if line.contains(needle) {
                    let rel = file.strip_prefix(&root).unwrap_or(&file);
                    violations.push(format!(
                        "{}:{} contains {:?}",
                        rel.display(),
                        idx + 1,
                        needle
                    ));
                }
            }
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
