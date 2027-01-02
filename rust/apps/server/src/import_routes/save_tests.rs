//! What `/api/import/preview` and `/api/import/apply` answer, store and leave alone.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request as HttpRequest,
};
use cashpilot_store_server::OpenOptions;
use tower::ServiceExt;

const M4B_JSON: &str =
    include_str!("../../../../../tests/fixtures/importers/money4band/user-config.json");
const INCOME: &str =
    include_str!("../../../../../tests/fixtures/importers/internetincome/properties.conf");
const UUID: &str = "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789";
const DEVICE: &str = "sdk-node-0123456789abcdef0123456789abcdef";
/// Made-up values.
const TYPED: &str = "fake-pass-honeygain";
const RACK: &str = "fake-key-proxyrack";
const KEPT: &str = "keep-me";
const OLD: &str = "old-fixture";

/// Every secret value of [`M4B_JSON`].
const SECRETS: [&str; 10] = [
    "fake-pass-honeygain",
    "fake-pass-$iproyal",
    "fake-token-traffmonetizer",
    "fake-token-earnfm",
    "fake-key-proxyrack",
    "fake-pass-bitping",
    "11111111-2222-4333-8444-555555555555",
    "fake-proxy-pass",
    "fake-proxybase-user",
    "fake-pass-grass",
];

struct Env {
    dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: Router,
}

fn setup() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    assert!(!store.is_ephemeral_key());
    let app = routes(store.clone());
    Env { dir, store, app }
}

impl Env {
    async fn send(&self, path: &str, body: impl Into<Body>) -> (u16, String) {
        let request = HttpRequest::post(format!("/api/import/{path}"))
            .body(body.into())
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let code = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (code, String::from_utf8(bytes.to_vec()).unwrap())
    }
    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let (code, text) = self.send(path, body.to_string()).await;
        (code, serde_json::from_str(&text).unwrap())
    }
    async fn apply(&self, slugs: &[&str]) -> (u16, Value) {
        self.post("apply", money4band(json!({"slugs": slugs})))
            .await
    }
    async fn row(&self, slug: &str) -> Value {
        let (code, body) = self.post("preview", money4band(json!({}))).await;
        assert_eq!(code, 200, "{body}");
        items(&body["rows"])
            .find(|r| r["slug"] == slug)
            .unwrap()
            .clone()
    }
    fn drafts(&self) -> Vec<(String, String)> {
        self.store.with_connection(|db| {
            db.prepare("SELECT slug,env_encrypted FROM import_drafts ORDER BY slug")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        })
    }
    fn draft(&self, slug: &str) -> Value {
        let (_, text) = self.drafts().into_iter().find(|(s, _)| s == slug).unwrap();
        crate::stored_json::encrypted_object(&self.store, &text).unwrap()
    }
    fn config(&self, key: &str) -> Option<String> {
        self.store.get_config(key).unwrap()
    }
    fn deploy(&self, slug: &str, status: &str) {
        self.sql(&format!(
            "INSERT INTO deployments(slug,container_id,status) VALUES('{slug}','abc','{status}')"
        ));
    }
    fn sql(&self, text: &str) {
        self.store
            .with_connection(|db| db.execute_batch(text))
            .unwrap();
    }
    /// Every file of the data folder, so the database with its write-ahead log too. Only the two
    /// files that Windows keeps locked while the store is open are left out.
    fn on_disk(&self) -> Vec<u8> {
        let (mut all, mut database) = (vec![], false);
        for entry in std::fs::read_dir(self.dir.path()).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name == ".migrate.lock" || name == "cashpilot.db-shm" || entry.path().is_dir() {
                continue;
            }
            database |= name == "cashpilot.db";
            all.extend(std::fs::read(entry.path()).unwrap());
        }
        assert!(database, "the database was not read");
        all
    }
}

fn money4band(more: Value) -> Value {
    let mut body = json!({"files": [{"name": "user-config.json", "content": M4B_JSON}]});
    for (k, v) in fields(&more) {
        body[k] = v.clone();
    }
    body
}

fn without_secrets(text: &[u8]) {
    for (n, secret) in SECRETS.iter().enumerate() {
        assert!(
            !text.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "secret {n} of the list is readable"
        );
    }
}

#[tokio::test]
async fn a_preview_sends_no_secret_back_and_stores_nothing() {
    let env = setup();
    let (code, text) = env.send("preview", money4band(json!({})).to_string()).await;
    assert_eq!(code, 200, "{text}");
    without_secrets(text.as_bytes());
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["source"], "money4band");
    let row = |slug: &str| items(&body["rows"]).find(|r| r["slug"] == slug).unwrap();
    assert!(row("honeygain").get("env").is_none());
    let email = items(&row("honeygain")["fields"])
        .find(|f| f["key"] == "HONEYGAIN_EMAIL")
        .unwrap();
    assert_eq!(
        email["value"], "hg@example.com",
        "only secrets are held back"
    );
    assert_eq!(row("honeygain")["collector"], "will_set");
    assert_eq!(row("repocket")["collector"], "none");

    assert!(env.drafts().is_empty());
    assert_eq!(env.config("honeygain_email"), None);
    without_secrets(&env.on_disk());
}

#[tokio::test]
async fn a_bad_upload_is_refused_without_an_echo_of_it() {
    let env = setup();
    let big = format!("{{\"files\": \"{}\"}}", "x".repeat(300 * 1024));
    let (code, text) = env.send("preview", big).await;
    assert_eq!(code, 413);
    assert!(text.contains("larger than 256 KiB"), "{text}");

    let secret = &format!("HONEYGAIN_PASSWD={TYPED}\n\0");
    for body in [
        b"not json fake-pass-honeygain".to_vec(),
        b"[1, 2]".to_vec(),
        b"\xff\xfe".to_vec(),
        br#"{"files":[{"name":"f","content":"A=\ud800 fake-pass-honeygain"}]}"#.to_vec(),
        json!({"files": [{"name": "f", "content": secret}]})
            .to_string()
            .into(),
        json!({"files": [{"name": "f", "content": "{\"fake-pass-honeygain\":"}]})
            .to_string()
            .into(),
        money4band(json!({"source": "other"})).to_string().into(),
    ] {
        for path in ["preview", "apply"] {
            let (code, text) = env.send(path, body.clone()).await;
            assert_eq!(code, 400, "{path}: {text}");
            without_secrets(text.as_bytes());
        }
    }
    for apps in [json!([1]), json!("x"), json!(5)] {
        let file =
            json!({"name": "user-config.json", "content": json!({"apps": apps}).to_string()});
        let (code, body) = env
            .post("preview", json!({"source": "money4band", "files": [file]}))
            .await;
        assert_eq!(code, 400);
        assert!(s(&body["detail"]).contains("apps"), "{body}");
    }
}

#[tokio::test]
async fn an_apply_without_a_proper_choice_is_refused() {
    let env = setup();
    for more in [
        json!({}),
        json!({"slugs": []}),
        json!({"slugs": [1]}),
        json!({"slugs": ["honeygain"], "extra": []}),
        json!({"slugs": ["honeygain"], "extra": {"honeygain": "x"}}),
        json!({"slugs": ["honeygain", "not-in-files"]}),
        // Posted by hand: the page never offers these.
        json!({"slugs": ["honeygain", "proxybase"]}),
        json!({"slugs": ["peer2profit"]}),
        json!({"slugs": ["grass"]}),
    ] {
        let (code, body) = env.post("apply", money4band(more.clone())).await;
        assert_eq!(code, 400, "{more}: {body}");
    }
    assert!(env.drafts().is_empty(), "one bad row saves none of them");
    assert_eq!(env.config("honeygain_email"), None);
}

#[tokio::test]
async fn saved_rows_are_encrypted_and_set_only_the_linked_logins() {
    let env = setup();
    let (code, text) = env
        .send(
            "apply",
            money4band(json!({"slugs": ["honeygain", "bitping", "earnapp"]})).to_string(),
        )
        .await;
    assert_eq!(code, 200, "{text}");
    without_secrets(text.as_bytes());
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["saved"], json!(["honeygain", "bitping", "earnapp"]));
    assert_eq!(body["collectors_set"], json!(["honeygain", "bitping"]));

    let drafts = env.drafts();
    assert_eq!(drafts.len(), 3);
    assert!(drafts.iter().all(|(_, text)| text.starts_with("enc:")));
    assert_eq!(
        env.draft("honeygain"),
        json!({"HONEYGAIN_EMAIL": "hg@example.com", "HONEYGAIN_PASSWORD": TYPED})
    );
    assert_eq!(env.draft("earnapp"), json!({"EARNAPP_UUID": DEVICE}));
    let on_disk = env.on_disk();
    let saved = b"honeygain_password";
    assert!(
        on_disk.windows(saved.len()).any(|w| w == saved),
        "the saved rows are not in what was read"
    );
    without_secrets(&on_disk);

    assert_eq!(env.config("honeygain_password").as_deref(), Some(TYPED));
    assert_eq!(
        env.config("bitping_email").as_deref(),
        Some("bp@example.com")
    );
    // Both wait for a deploy or a Save in Settings before anything is collected.
    let waiting = env.store.import_waiting_slugs().unwrap();
    assert_eq!(
        waiting.iter().map(String::as_str).collect::<Vec<_>>(),
        ["bitping", "honeygain"]
    );
}

#[tokio::test]
async fn the_login_of_a_service_that_already_runs_does_not_wait() {
    // "external" is a service that is only tracked.
    for status in ["running", "external"] {
        let env = setup();
        env.deploy("honeygain", status);
        let (code, body) = env.apply(&["honeygain"]).await;
        assert_eq!(code, 200, "{body}");
        assert_eq!(body["collectors_set"], json!(["honeygain"]));
        assert!(env.store.import_waiting_slugs().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_login_already_in_settings_is_never_changed() {
    let env = setup();
    env.store
        .set_config("honeygain_email", "keep@example.com")
        .unwrap();
    assert_eq!(env.row("honeygain").await["collector"], "partly_set");
    let (code, body) = env.apply(&["honeygain"]).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["collectors_set"], json!([]));
    assert_eq!(
        env.config("honeygain_email").as_deref(),
        Some("keep@example.com")
    );
    assert_eq!(env.config("honeygain_password"), None, "no mixed login");

    env.store.set_config("honeygain_password", KEPT).unwrap();
    assert_eq!(env.row("honeygain").await["collector"], "already_set");
    let (_, body) = env.apply(&["honeygain"]).await;
    assert_eq!(body["collectors_set"], json!([]));
    assert_eq!(env.config("honeygain_password").as_deref(), Some(KEPT));
    assert!(env.store.import_waiting_slugs().unwrap().is_empty());
}

#[tokio::test]
async fn a_retired_service_keeps_what_was_saved_for_it() {
    let env = setup();
    let old = json!({"IPROYALPAWNS_EMAIL": "old@example.test", "IPROYALPAWNS_PASSWORD": OLD});
    let blob = env.store.fernet().encrypt_value(&old.to_string()).unwrap();
    env.sql(&format!(
        "INSERT INTO import_drafts(slug,source,env_encrypted) VALUES('iproyal','money4band','{blob}');
         INSERT INTO deployments(slug,container_id,status,env_vars_encrypted)
         VALUES('iproyal','old-container','running','{blob}');"
    ));
    env.store
        .set_config("iproyal_email", "old@example.test")
        .unwrap();
    env.store.set_config("iproyal_password", OLD).unwrap();

    let row = env.row("iproyal").await;
    assert_eq!(row["state"], "not_deployable");
    assert_eq!(row["existing"], json!({"draft": true, "deployed": true}));
    assert_eq!(row["fields"], json!([]));
    assert!(!row.to_string().contains(OLD));

    let (code, body) = env.apply(&["iproyal"]).await;
    assert_eq!(code, 400);
    assert!(s(&body["detail"]).contains("no longer available"), "{body}");
    assert_eq!(env.draft("iproyal"), old);
    assert_eq!(env.config("iproyal_password").as_deref(), Some(OLD));
    let kept: String = env.store.with_connection(|db| {
        db.query_row(
            "SELECT env_vars_encrypted FROM deployments WHERE slug='iproyal'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(kept, blob);
}

#[tokio::test]
async fn a_service_only_tracked_for_its_earnings_is_not_called_deployed() {
    let env = setup();
    env.deploy("honeygain", "external");
    env.deploy("repocket", "running");
    assert_eq!(env.row("honeygain").await["existing"]["deployed"], false);
    assert_eq!(env.row("repocket").await["existing"]["deployed"], true);
    assert_eq!(env.row("earnapp").await["existing"]["deployed"], false);
}

#[tokio::test]
async fn a_typed_value_completes_a_row_only_in_the_right_format() {
    let env = setup();
    let files = json!([{"name": "properties.conf", "content": INCOME}]);
    let body = |extra: Value| json!({"files": files, "slugs": ["proxyrack"], "extra": extra});
    let (code, _) = env.post("apply", body(json!({}))).await;
    assert_eq!(code, 400, "the device id is still missing");
    let (code, text) = env
        .post("apply", body(json!({"proxyrack": {"UUID": UUID}})))
        .await;
    assert_eq!(code, 200, "{text}");
    assert_eq!(
        env.draft("proxyrack"),
        json!({"API_KEY": RACK, "UUID": UUID})
    );

    let body = |id: &str| {
        json!({"source": "internetincome", "slugs": ["earnapp"],
            "files": [{"name": "properties.conf", "content": "EARNAPP=true\n"}],
            "extra": {"earnapp": {"EARNAPP_UUID": id}}})
    };
    let (code, text) = env.post("apply", body("not-an-id")).await;
    assert_eq!(code, 400);
    assert!(s(&text["detail"]).contains("format"), "{text}");
    let (code, text) = env.post("apply", body(DEVICE)).await;
    assert_eq!(code, 200, "{text}");
}

#[tokio::test]
async fn a_failed_save_names_what_was_saved_before_it() {
    let env = setup();
    env.sql(
        "CREATE TRIGGER full BEFORE INSERT ON import_drafts WHEN NEW.slug='earnapp'
         BEGIN SELECT RAISE(ABORT,'disk I/O error'); END;",
    );
    let (code, body) = env.apply(&["honeygain", "earnapp"]).await;
    assert_eq!(code, 500);
    assert_eq!(
        body["detail"],
        "Saving EarnApp failed. 1 service is already saved: honeygain."
    );
    let saved: Vec<_> = env.drafts().into_iter().map(|(slug, _)| slug).collect();
    assert_eq!(saved, ["honeygain"]);
}
