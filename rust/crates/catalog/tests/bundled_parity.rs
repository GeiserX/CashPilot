use cashpilot_catalog::{Catalog, Overlay};
use std::path::{Path, PathBuf};

#[test]
fn bundled_catalog_and_overlays_match_disk_load_exactly() {
    let disk_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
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

    for locale in ["en", "es", "ar", "zh-Hans"] {
        let disk_ov = Overlay::load(&disk_root, locale).unwrap();
        let bundle_ov = Overlay::from_bytes(
            locale,
            cashpilot_bundled_assets::catalog_overlay_yml(locale),
        );
        for svc in from_disk.services().iter().take(15) {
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
