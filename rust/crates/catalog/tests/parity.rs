use cashpilot_catalog::{Catalog, LOCALES, Overlay};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../services");

#[test]
fn shipped_catalog_is_readable_and_lossless() {
    let catalog = Catalog::load(ROOT).unwrap();
    assert_eq!(catalog.diagnostics(), []);
    assert!(!catalog.services().is_empty());
    for service in catalog.services() {
        assert_eq!(
            service.source(),
            fs::read(Path::new(ROOT).join(service.path())).unwrap()
        );
        assert_eq!(catalog.get(service.slug()).unwrap().path(), service.path());
    }
    let english: Value =
        serde_norway::from_slice(&fs::read(Path::new(ROOT).join("_i18n/en.yml")).unwrap()).unwrap();
    compare(
        "English catalog",
        &Value::Object(catalog.strings()),
        &english,
    );
}

#[test]
fn storj_setup_translates_across_all_non_english_locales() {
    let catalog = Catalog::load(ROOT).unwrap();
    let storj = catalog.get("storj").expect("storj service");
    let english_setup = storj.data()["docker"]["setup"]
        .as_str()
        .expect("storj.docker.setup");
    let image = storj.data()["docker"]["image"]
        .as_str()
        .expect("storj.docker.image");

    assert_eq!(
        catalog.strings()["storj.docker.setup"]
            .as_str()
            .expect("storj template")
            .matches("${STORJ_SETUP_COMMAND}")
            .count(),
        1
    );

    for &locale in LOCALES.iter().filter(|&&l| l != "en") {
        let overlay = Overlay::load(ROOT, locale).unwrap();
        let localized = overlay.localized(storj);
        let setup = localized["docker"]["setup"]
            .as_str()
            .expect("localized storj.docker.setup");
        assert_ne!(setup, english_setup, "{locale} fell back to English");
        assert!(
            setup.contains(image),
            "{locale} missing pinned storj image {image}"
        );
        assert!(
            !setup.contains("${STORJ_SETUP_COMMAND}"),
            "{locale} left unexpanded placeholder"
        );
    }
}

// Report the exact field, without dumping service contents on a mismatch.
fn compare(path: &str, actual: &Value, expected: &Value) {
    match (actual, expected) {
        (Value::Object(a), Value::Object(b)) => {
            assert_eq!(
                a.keys().collect::<Vec<_>>(),
                b.keys().collect::<Vec<_>>(),
                "{path}"
            );
            for (k, v) in a {
                compare(&format!("{path}.{k}"), v, &b[k]);
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{path}");
            for (i, (v, w)) in a.iter().zip(b).enumerate() {
                compare(&format!("{path}[{i}]"), v, w);
            }
        }
        _ => assert!(actual == expected, "value differs at {path}"),
    }
}

#[test]
#[ignore = "requires Python 3.12+ with PyYAML and MarkupSafe, see README"]
fn python_parity() {
    let output = Command::new(std::env::var_os("PYTHON").unwrap_or_else(|| "python3".into()))
        .args(["-B", "tests/reference.py"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut reference = serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Value>();
    let mut check = |name: &str, actual: &Value| {
        compare(name, actual, &reference.next().unwrap().unwrap());
    };
    let catalog = Catalog::load(ROOT).unwrap();
    assert_eq!(catalog.diagnostics(), []);
    let services = catalog.services();
    check(
        "slugs",
        &json!(services.iter().map(|s| s.slug()).collect::<Vec<_>>()),
    );
    check(
        "visible",
        &json!(catalog.visible().map(|s| s.slug()).collect::<Vec<_>>()),
    );
    let groups = catalog
        .by_category()
        .into_iter()
        .map(|(category, group)| {
            (
                category.to_string(),
                json!(group.iter().map(|s| s.slug()).collect::<Vec<_>>()),
            )
        })
        .collect();
    check("categories", &Value::Object(groups));
    check("strings", &Value::Object(catalog.strings()));
    for s in services {
        check(s.slug(), s.data());
        check(&format!("{}.rating", s.slug()), s.rating());
    }
    check("locales", &json!(LOCALES));
    for locale in LOCALES {
        let overlay = Overlay::load(ROOT, locale).unwrap();
        for s in services {
            check(&format!("{locale}.{}", s.slug()), &overlay.localized(s));
        }
    }
    assert!(reference.next().is_none());
    println!(
        "{} services, {} visible, {} rated, {} English strings, {} locale views",
        services.len(),
        catalog.visible().count(),
        services
            .iter()
            .filter(|s| s.rating()["rated"] == true)
            .count(),
        catalog.strings().len(),
        services.len() * LOCALES.len()
    );
}
