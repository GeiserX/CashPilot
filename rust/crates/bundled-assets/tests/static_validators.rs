#[path = "../static_assets.rs"]
mod static_assets;

use std::{
    fs,
    time::{Duration, UNIX_EPOCH},
};

#[test]
fn different_checkout_mtimes_produce_identical_tags() {
    let checkouts = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let name = "favicon.svg";
    let bytes = cashpilot_bundled_assets::static_file(name).unwrap();
    let mut times = Vec::new();
    for (i, dir) in checkouts.iter().enumerate() {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i as u64 * 86400))
            .unwrap();
        times.push(file.metadata().unwrap().modified().unwrap());
        let (_, tags) = static_assets::bundle(dir.path());
        assert_eq!(
            tags[name],
            cashpilot_bundled_assets::static_etag(name)
                .unwrap()
                .as_bytes()
        );
    }
    assert_ne!(times[0], times[1]);
    let mut changed = bytes.to_vec();
    changed[0] ^= 1;
    fs::write(checkouts[1].path().join(name), changed).unwrap();
    assert_ne!(
        static_assets::bundle(checkouts[0].path()).1,
        static_assets::bundle(checkouts[1].path()).1
    );
}
