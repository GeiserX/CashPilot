//! The bell about new images.

use cashpilot_desktop_app::{
    DesktopApp, Engines, FakeKeychain, RecordingEventSink, StartupOptions, i18n,
};
use std::sync::Arc;

async fn bell(app: &DesktopApp) -> Vec<(String, String, String)> {
    let all = app.notifications().await.unwrap();
    assert_eq!(all, app.get_app_state().await.unwrap().notifications);
    let of_images = all.into_iter().filter(|n| n.title.starts_with("image-"));
    of_images.map(|n| (n.level, n.title, n.message)).collect()
}

/// The newest row of each deployed service, until a later look clears it.
#[tokio::test]
async fn the_bell_has_the_newest_word_about_each_service() {
    let dir = tempfile::tempdir().unwrap();
    let engines = Engines {
        keychain: Arc::new(FakeKeychain::default()),
        ..Engines::product()
    };
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    app.startup(StartupOptions::new(dir.path())).unwrap();
    let write = |sql: &str| {
        app.with_store_mut(|s| s.write(|tx| Ok(tx.execute_batch(sql)?)).unwrap())
            .unwrap();
    };
    for slug in ["a", "b", "c", "d", "e", "f"] {
        write(&format!(
            "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
             VALUES ('image-{slug}', 'c', 'n', 'i:1', 'running', 'docker', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z')"
        ));
    }
    for (slug, result, detail, cleared) in [
        ("a", "available", "", 0),
        ("a", "rolled_back", "it stopped", 0),
        ("b", "failed", "no space", 0),
        ("c", "available", "", 0),
        ("d", "skipped", "it is stopped", 0),
        ("e", "available", "", 1),
        // What was done last is in order, whatever came before.
        ("f", "failed", "no space", 0),
        ("f", "updated", "", 0),
        ("gone", "available", "", 0),
    ] {
        write(&format!(
            "INSERT INTO image_updates(at, slug, result, detail, cleared)
             VALUES (1, 'image-{slug}', '{result}', '{detail}', {cleared})"
        ));
    }
    let say = |slug: &str, level: &str, key: &str, message: &str| {
        let key = format!("go.imageupdates.notify.{key}");
        let title = i18n::t("en", &key, &[("name", &format!("image-{slug}"))]);
        (level.to_owned(), title, message.to_owned())
    };
    let install = i18n::t("en", "go.imageupdates.notify.availableMessage", &[]);
    let want = [
        say("d", "info", "skipped", "it is stopped"),
        say("c", "info", "available", &install),
        say("b", "warning", "failed", "no space"),
        say("a", "error", "undone", "it stopped"),
    ];
    assert_eq!(bell(&app).await, want);
    write("UPDATE image_updates SET cleared = 1 WHERE slug != 'image-b'");
    assert_eq!(bell(&app).await, want[2..3]);
}
