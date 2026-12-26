//! What the bell says about Activity (Go `App.activityNotifications`, `activity_app.go:308-321`).

use crate::i18n;
use crate::notifications::Notification;
use cashpilot_store_desktop::Store;

/// How long an alert stays in the bell.
const KEPT_SECS: i64 = 24 * 60 * 60;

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
