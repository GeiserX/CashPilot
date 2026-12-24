//! An accepted risk notice, from the click to the state answer after a restart.

use std::sync::Arc;

use cashpilot_desktop_app::{
    DesktopApp, Engines, FakeKeychain, RecordingEventSink, StartupOptions,
};
use cashpilot_desktop_fence::consent::{
    ConsentService, FileConfig, accept_session_risk, revoke_session_risk,
};
use serde_json::{Value, json};

fn started(dir: &std::path::Path, keychain: &Arc<FakeKeychain>) -> DesktopApp {
    let engines = Engines {
        keychain: Arc::clone(keychain) as Arc<_>,
        ..Engines::product()
    };
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    app.startup(StartupOptions::new(dir)).unwrap();
    app
}

async fn consents(app: &DesktopApp) -> Value {
    json!(app.get_app_state().await.unwrap())["config"]["sessionConsent"].clone()
}

#[tokio::test]
async fn an_accepted_notice_stays_accepted_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let keychain = Arc::new(FakeKeychain::default());
    let store = FileConfig::new(dir.path().to_path_buf());
    let service = |_: &str| {
        Some(ConsentService {
            name: "Grass".into(),
            manual_only: true,
            ..Default::default()
        })
    };
    let accepted = json!({"grass": {"textVersion": "v2", "acceptedAt": "2025-12-20T00:00:00Z"}});

    let app = started(dir.path(), &keychain);
    assert_eq!(consents(&app).await, Value::Null, "nothing accepted yet");
    accept_session_risk(true, &store, service, "grass", "v2", 1_766_188_800).unwrap();
    assert_eq!(consents(&app).await, accepted);
    // Saved settings write the same file and keep it.
    let change = [("hostnamePrefix".to_owned(), "attic".to_owned())];
    app.save_settings(&change.into_iter().collect())
        .await
        .unwrap();
    app.shutdown().unwrap();

    let app = started(dir.path(), &keychain);
    assert_eq!(consents(&app).await, accepted);
    revoke_session_risk(true, &store, "grass").unwrap();
    app.shutdown().unwrap();
    let app = started(dir.path(), &keychain);
    assert_eq!(consents(&app).await, Value::Null);
}
