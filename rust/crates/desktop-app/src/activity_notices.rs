//! What the bell says about Activity (Go `App.activityNotifications`, `activity_app.go:308-321`).

use crate::i18n;
use crate::notifications::Notification;
use cashpilot_store_desktop::Store;
use std::time::{SystemTime, UNIX_EPOCH};

/// How long an alert stays in the bell.
const KEPT_SECS: i64 = 24 * 60 * 60;

pub(crate) fn now_unix() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs() as i64)
}

/// The alerts of the last day, the newest first, also while Activity is off. The bell shows them
/// before the stalls. As in Go, alerts that cannot be read keep nothing else out of the bell.
pub fn activity_notifications(store: &Store, locale: &str, now_unix: i64) -> Vec<Notification> {
    let messages = || {
        let mut all = store.connection().prepare(
            "SELECT message FROM activity_alerts WHERE created_at >= ?1
             ORDER BY created_at DESC LIMIT 200",
        )?;
        let all = all.query_map([now_unix - KEPT_SECS], |row| row.get(0))?;
        all.collect::<Result<Vec<String>, _>>()
    };
    let title = i18n::t(locale, "go.app.notify.activity.title", &[]);
    let one = |message| Notification {
        level: "warning".to_owned(),
        title: title.clone(),
        message,
        runtime: false,
        reminder: None,
        dynamic: None,
    };
    messages()
        .unwrap_or_default()
        .into_iter()
        .map(one)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DesktopApp, Engines, FakeKeychain, RecordingEventSink, StartupOptions};
    use std::sync::Arc;

    #[test]
    fn the_alerts_of_the_last_day_are_warnings_and_the_newest_is_first() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        for (message, at) in [("older", 100), ("too old", 99), ("newest", 5000)] {
            let new = "INSERT INTO activity_alerts (kind, subject, message, created_at)
                 VALUES ('activity_lan', 'c:lan', ?1, ?2)";
            store.connection().execute(new, (message, at)).unwrap();
        }
        let bell = activity_notifications(&store, "en", 100 + KEPT_SECS);
        let title = i18n::t("en", "go.app.notify.activity.title", &[]);
        assert!(!title.starts_with("go."), "{title}");
        assert!(
            bell.iter()
                .all(|n| n.level == "warning" && n.title == title)
        );
        let messages: Vec<_> = bell.iter().map(|n| n.message.as_str()).collect();
        assert_eq!(messages, ["newest", "older"]);
    }

    /// The bell and the state both have them, before a copy without traffic.
    #[tokio::test]
    async fn the_bell_shows_them_before_the_stalls() {
        let dir = tempfile::tempdir().unwrap();
        let engines = Engines {
            keychain: Arc::new(FakeKeychain::default()),
            ..Engines::product()
        };
        let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
        app.startup(StartupOptions::new(dir.path())).unwrap();
        let alert = |message: &str| Notification {
            level: "warning".to_owned(),
            title: "a stall".to_owned(),
            message: message.to_owned(),
            runtime: false,
            reminder: None,
            dynamic: None,
        };
        app.set_stall_notifications(vec![alert("no traffic")])
            .unwrap();
        app.with_store_mut(|store| {
            let new = "INSERT INTO activity_alerts (kind, subject, message, created_at)
                 VALUES ('activity_mail', 'c', 'it sends mail', ?1)";
            store.connection().execute(new, [now_unix()]).unwrap();
        })
        .unwrap();
        let bell = app.notifications().await.unwrap();
        assert_eq!(bell, app.get_app_state().await.unwrap().notifications);
        let ours = ["it sends mail", "no traffic"];
        let ours: Vec<_> = (bell.iter().map(|n| n.message.as_str()))
            .filter(|m| ours.contains(m))
            .collect();
        assert_eq!(ours, ["it sends mail", "no traffic"]);
    }

    #[test]
    fn alerts_that_cannot_be_read_say_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let gone = store
            .connection()
            .execute_batch("DROP TABLE activity_alerts");
        gone.unwrap();
        assert_eq!(activity_notifications(&store, "en", 1), []);
    }
}
