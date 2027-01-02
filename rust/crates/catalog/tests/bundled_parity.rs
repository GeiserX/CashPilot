use cashpilot_catalog::{Catalog, Overlay};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .to_path_buf()
}

fn posix_rel(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn collect_disk_catalog(root: &Path, rel: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let dir = root.join(rel);
    for entry in fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let child_rel = rel.join(&name);
        let child_abs = root.join(&child_rel);
        let ft = entry.file_type().unwrap();

        if rel.as_os_str().is_empty() && name_str.starts_with('_') {
            if name_str == "_ratings.yml" && child_abs.is_file() {
                out.insert("_ratings.yml".to_owned(), fs::read(&child_abs).unwrap());
            } else if name_str == "_i18n" && ft.is_dir() {
                for ov in fs::read_dir(&child_abs).unwrap() {
                    let ov = ov.unwrap();
                    let ov_rel = child_rel.join(ov.file_name());
                    let ov_abs = root.join(&ov_rel);
                    if ov_abs.is_file()
                        && matches!(
                            ov_abs.extension().and_then(|e| e.to_str()),
                            Some("yml" | "yaml")
                        )
                    {
                        out.insert(posix_rel(&ov_rel), fs::read(&ov_abs).unwrap());
                    }
                }
            }
            continue;
        }

        if name_str.starts_with('_') {
            continue;
        }

        if ft.is_dir() {
            collect_disk_catalog(root, &child_rel, out);
        } else if child_abs.is_file()
            && matches!(
                child_abs.extension().and_then(|e| e.to_str()),
                Some("yml" | "yaml")
            )
        {
            out.insert(posix_rel(&child_rel), fs::read(&child_abs).unwrap());
        }
    }
}

fn collect_disk_static(root: &Path, rel: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let dir = root.join(rel);
    for entry in fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let child_rel = rel.join(entry.file_name());
        let child_abs = root.join(&child_rel);
        if entry.file_type().unwrap().is_dir() {
            collect_disk_static(root, &child_rel, out);
        } else if child_abs.is_file() {
            out.insert(posix_rel(&child_rel), fs::read(&child_abs).unwrap());
        }
    }
}

#[test]
fn every_bundled_entry_matches_disk_byte_for_byte() {
    let root = repo_root();

    // 1. Every catalog entry (service YAMLs, _ratings.yml, _i18n/*.yml)
    let mut disk_catalog = BTreeMap::new();
    collect_disk_catalog(&root.join("services"), Path::new(""), &mut disk_catalog);
    let bundled_catalog = cashpilot_bundled_assets::catalog_files();
    assert_eq!(
        bundled_catalog.len(),
        disk_catalog.len(),
        "bundled catalog entry count differs from disk"
    );
    for (key, disk_bytes) in &disk_catalog {
        let bundled_bytes = bundled_catalog
            .get(key)
            .unwrap_or_else(|| panic!("missing bundled catalog entry {key}"));
        assert_eq!(
            bundled_bytes, disk_bytes,
            "byte mismatch in bundled catalog entry {key}"
        );
    }

    // 2. Every UI locale JSON under app/i18n/
    let mut disk_locales = BTreeMap::new();
    for entry in fs::read_dir(root.join("app/i18n")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json") {
            let stem = path.file_stem().unwrap().to_str().unwrap().to_owned();
            disk_locales.insert(stem, fs::read(&path).unwrap());
        }
    }
    let bundled_locales = cashpilot_bundled_assets::locales();
    assert_eq!(
        bundled_locales.len(),
        disk_locales.len(),
        "bundled locale count differs from disk"
    );
    for (locale, disk_bytes) in &disk_locales {
        let bundled_bytes = bundled_locales
            .get(locale)
            .unwrap_or_else(|| panic!("missing bundled locale {locale}"));
        assert_eq!(
            bundled_bytes, disk_bytes,
            "byte mismatch in bundled locale {locale}"
        );
    }

    // 3. app/themes.json
    let disk_themes = fs::read(root.join("app/themes.json")).unwrap();
    assert_eq!(
        cashpilot_bundled_assets::themes_json(),
        disk_themes.as_slice(),
        "byte mismatch in bundled themes.json"
    );

    // 4. Every static file under app/static/, and the viewer of the browsers (noVNC)
    let mut disk_static = BTreeMap::new();
    collect_disk_static(&root.join("app/static"), Path::new(""), &mut disk_static);
    let novnc = root.join("rust/vendor/novnc");
    let mut viewer = BTreeMap::new();
    for part in ["core", "vendor"] {
        collect_disk_static(&novnc, Path::new(part), &mut viewer);
    }
    for part in ["LICENSE.txt", "AUTHORS"] {
        viewer.insert(part.to_owned(), fs::read(novnc.join(part)).unwrap());
    }
    for (path, bytes) in viewer {
        disk_static.insert(format!("vendor/novnc-1.7.0/{path}"), bytes);
    }
    let bundled_static = cashpilot_bundled_assets::static_files();
    assert_eq!(
        bundled_static.len(),
        disk_static.len(),
        "bundled static file count differs from disk"
    );
    for (key, disk_bytes) in &disk_static {
        let bundled_bytes = bundled_static
            .get(key)
            .unwrap_or_else(|| panic!("missing bundled static entry {key}"));
        assert_eq!(
            bundled_bytes, disk_bytes,
            "byte mismatch in bundled static entry {key}"
        );
    }
}

#[test]
fn bundled_catalog_and_overlays_match_disk_load_exactly() {
    let disk_root = repo_root().join("services");
    let from_disk = Catalog::load(&disk_root).unwrap();
    let from_bundle = Catalog::load_entries(
        cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b)),
        cashpilot_bundled_assets::ratings_yml(),
    )
    .unwrap();

    assert_eq!(from_bundle.diagnostics(), from_disk.diagnostics());
    assert_eq!(from_bundle.services().len(), from_disk.services().len());
    assert!(from_bundle.services().len() >= 50);

    for (bundled, disk) in from_bundle.services().iter().zip(from_disk.services()) {
        assert_eq!(bundled.slug(), disk.slug());
        assert_eq!(
            bundled.data(),
            disk.data(),
            "data mismatch for {}",
            disk.slug()
        );
        assert_eq!(
            bundled.rating(),
            disk.rating(),
            "rating mismatch for {}",
            disk.slug()
        );
    }

    // Check ALL locales (every UI locale code + every catalog overlay) across ALL services.
    for locale in cashpilot_bundled_assets::locales().keys() {
        let disk_ov = Overlay::load(&disk_root, locale).unwrap();
        let bundle_ov = Overlay::from_bytes(
            locale,
            cashpilot_bundled_assets::catalog_overlay_yml(locale),
        );
        for svc in from_disk.services() {
            assert_eq!(
                bundle_ov.localized(svc),
                disk_ov.localized(svc),
                "overlay mismatch for {} in {}",
                svc.slug(),
                locale
            );
        }
    }
}

/// The worker sends the value of `advertised_address_env` to the server in the clear, and reads
/// nothing when the name is wrong. So it must name a setting of that service, and not a secret.
#[test]
fn an_advertised_address_is_a_plain_setting_of_its_service() {
    let catalog = Catalog::load(repo_root().join("services")).unwrap();
    let mut declared = Vec::new();
    for service in catalog.services() {
        let docker = &service.data()["docker"];
        let Some(name) = docker["advertised_address_env"].as_str() else {
            continue;
        };
        let slug = service.slug();
        let setting = docker["env"]
            .as_array()
            .and_then(|env| env.iter().find(|var| var["key"] == name))
            .unwrap_or_else(|| panic!("{slug} has no setting {name}"));
        assert_ne!(setting["secret"], true, "{slug}: {name} is a secret");
        declared.push((slug, name));
    }
    assert!(declared.contains(&("storj", "ADDRESS")), "{declared:?}");
}
