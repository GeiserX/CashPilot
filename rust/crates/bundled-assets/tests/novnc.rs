//! The viewer of the browsers comes whole from our own files: a module that is missing shows as
//! an empty screen and not as an error at build time.
use cashpilot_bundled_assets::{static_file, static_files};
use std::collections::BTreeSet;

const ROOT: &str = "vendor/novnc-1.7.0/";

/// The modules one file imports, as paths in the bundle.
fn imports(path: &str) -> Vec<String> {
    let bytes = static_file(path).unwrap_or_else(|| panic!("{path} is not bundled"));
    let folder: Vec<&str> = path.split('/').collect();
    std::str::from_utf8(bytes)
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("import ") || line.starts_with("} from "))
        .filter_map(|line| line.split(['"', '\'']).nth(1))
        .map(|name| {
            let mut at = folder[..folder.len() - 1].to_vec();
            for part in name.split('/') {
                match part {
                    "." => {}
                    ".." => drop(at.pop()),
                    part => at.push(part),
                }
            }
            at.join("/")
        })
        .collect()
}

#[test]
fn every_module_of_the_viewer_is_here() {
    let mut seen = BTreeSet::new();
    let mut open = vec!["js/browser_view.js".to_owned()];
    while let Some(path) = open.pop() {
        if seen.insert(path.clone()) {
            open.extend(imports(&path));
        }
    }
    assert!(seen.contains("vendor/novnc-1.7.0/core/rfb.js"));
    assert!(seen.len() > 40, "{seen:?}");
    assert!(static_file(&format!("{ROOT}LICENSE.txt")).is_some());
}

#[test]
fn the_folder_has_the_release_of_the_vendored_copy() {
    let readme = include_str!("../../../vendor/novnc/README.md");
    let release = readme
        .lines()
        .next()
        .unwrap()
        .trim_start_matches("# noVNC ");
    assert_eq!(ROOT, format!("vendor/novnc-{release}/"));
    let others = static_files().keys().filter(|path| path.contains("novnc"));
    assert!(others.clone().all(|path| path.starts_with(ROOT)));
    assert!(others.count() > 40);
}
