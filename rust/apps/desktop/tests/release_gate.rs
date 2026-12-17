//! The `--daemon` of this build holds the helper slot but runs no background workload
//! (`run_background_workload` in `src/main.rs`). A release that shipped it would replace
//! a working 2.x helper with an idle one, so no release workflow may build or publish
//! this crate until the workload lands. Delete this test in the change that adds it.

use std::path::Path;

#[test]
fn no_release_workflow_ships_the_desktop_daemon_before_its_workload() {
    let workflows = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.github/workflows");
    let mut checked = 0;
    for entry in std::fs::read_dir(&workflows).expect("workflows folder") {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !(name.ends_with(".yml") || name.ends_with(".yaml")) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        checked += 1;
        let publishes = text.contains("release:")
            || text.contains("tags:")
            || text.contains("softprops/action-gh-release")
            || text.contains("gh release");
        let builds_desktop = text.contains("apps/desktop/")
            || text.contains("-p cashpilot-desktop ")
            || text.contains("--package cashpilot-desktop ")
            || text.contains("--bin cashpilot-desktop");
        assert!(
            !(publishes && builds_desktop),
            "{name} publishes the desktop app, whose daemon has no background workload yet"
        );
    }
    assert!(checked > 0, "no workflow was read");
}
