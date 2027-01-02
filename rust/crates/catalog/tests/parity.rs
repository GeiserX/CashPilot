use cashpilot_catalog::{Catalog, LOCALES, Overlay};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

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

// Keep object order and JSON types. Encode floats by their IEEE bits because
// serializers disagree on exponent padding and when to switch to scientific notation.
fn fingerprint(value: &Value) -> [u8; 32] {
    fn normalize(value: &mut Value) {
        match value {
            Value::Number(n) if n.is_f64() => {
                *value = json!({"$f64": format!("{:016x}",n.as_f64().unwrap().to_bits())});
            }
            Value::Object(map) => map.values_mut().for_each(normalize),
            Value::Array(array) => array.iter_mut().for_each(normalize),
            _ => {}
        }
    }
    let mut record = value.clone();
    normalize(&mut record);
    Sha256::digest(serde_json::to_vec(&record).unwrap()).into()
}

#[test]
fn catalog_fingerprint_detects_reordering_and_changed_numbers() {
    let original = fingerprint(&json!({"a": 1.0, "b": true}));
    assert_ne!(original, fingerprint(&json!({"b": true, "a": 1.0})));
    assert_ne!(original, fingerprint(&json!({"a": 1, "b": true})));
    assert_ne!(original, fingerprint(&json!({"a": 1.1, "b": true})));
}

#[test]
#[ignore = "CI checks out the 4.0.7 service inputs"]
fn python_parity() {
    let root = PathBuf::from(
        std::env::var_os("CASHPILOT_407_ASSETS")
            .expect("set CASHPILOT_407_ASSETS to the 4.0.7 checkout"),
    )
    .join("services");
    assert!(root.is_dir(), "missing 4.0.7 services");
    let hashes = include_bytes!("catalog-407.sha256.bin");
    let (digests, remainder) = hashes.as_chunks::<32>();
    assert!(remainder.is_empty());
    assert_eq!(digests.len(), 1787);
    let mut reference = digests.iter();
    let mut check = |name: &str, actual: &Value| {
        assert_eq!(fingerprint(actual), *reference.next().unwrap(), "{name}");
    };
    let catalog = Catalog::load(&root).unwrap();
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
        let overlay = Overlay::load(&root, locale).unwrap();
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
