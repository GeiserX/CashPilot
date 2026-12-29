//! Parity and error-handling tests for B19h rows B08 (`PreviewImport`) and B09 (`ApplyImport`).

use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::{
    DesktopApp, EmptyCatalogProvider, Engines, NoopEventSink, NoopSchedulerProvider,
    NoopUpstreamProvider, OsKeychainEngine, UnavailableContainerRuntime, UnavailableFirewall,
    UnavailableLanFence, UnavailablePairingEnroller, UnavailableServiceRegistrar,
};
use cashpilot_desktop_backup::host::AppContext;
use cashpilot_desktop_backup::importers::{
    FIELD_IMPORTED, FIELD_INVALID, FIELD_PLACEHOLDER, FIELD_RETYPE, ImportApplyRequest,
    ImportCatalogEnvVar, ImportCatalogService, ImportFile, ImportHost, ImportRequest, MAX_FILES,
    MAX_JSON_DEPTH, MAX_LINE_BYTES, MAX_TOTAL_BYTES, ROW_INVALID, ROW_MISSING_FIELDS, ROW_READY,
    ROW_UNUSABLE, apply_import, catalog_service_from_catalog, preview_import, run_import,
};
use rusqlite::{Connection, Transaction};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

struct FakeApp {
    ready_err: Option<String>,
    /// The service whose credentials cannot be read from its second read on.
    fail_second_read: Option<String>,
    reads: RefCell<BTreeMap<String, u32>>,
    creds: RefCell<BTreeMap<String, BTreeMap<String, String>>>,
}

impl FakeApp {
    fn new() -> Self {
        Self {
            ready_err: None,
            fail_second_read: None,
            reads: RefCell::new(BTreeMap::new()),
            creds: RefCell::new(BTreeMap::new()),
        }
    }

    fn set_creds(&self, slug: &str, vals: BTreeMap<String, String>) {
        self.creds.borrow_mut().insert(slug.to_owned(), vals);
    }
}

impl AppContext for FakeApp {
    fn ready(&self) -> Result<(), String> {
        match &self.ready_err {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
    fn locale(&self) -> String {
        "en".to_owned()
    }
    fn now(&self) -> i64 {
        1_760_000_000
    }
    fn hostname(&self) -> String {
        "test-host".to_owned()
    }
    fn write<T>(
        &self,
        _op: impl FnMut(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, String> {
        Err("this test has no database".to_owned())
    }
    fn with_conn<T>(&self, _f: impl FnOnce(&Connection) -> T) -> Result<T, String> {
        Err("unused in importer tests".to_owned())
    }
    fn credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String> {
        let mut reads = self.reads.borrow_mut();
        let n = reads.entry(slug.to_owned()).or_insert(0);
        *n += 1;
        if *n > 1 && self.fail_second_read.as_deref() == Some(slug) {
            return Err("database is locked".to_owned());
        }
        Ok(self.creds.borrow().get(slug).cloned().unwrap_or_default())
    }
    fn change<T>(&self, step: impl FnOnce() -> T) -> Result<T, String> {
        Ok(step())
    }
    fn emit_error(&self, _scope: &str, _err: &str) {}
    fn with_explicit_credential_saves_lock<R>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, u64>) -> Result<R, String>,
    ) -> Result<R, String> {
        f(&mut BTreeMap::new())
    }
}

struct FakeImportHost {
    services: BTreeMap<String, ImportCatalogService>,
    deployed: BTreeSet<String>,
    fail_save_slug: Option<String>,
    saved: RefCell<BTreeMap<String, BTreeMap<String, String>>>,
    cleared_removed: RefCell<Vec<String>>,
}

impl FakeImportHost {
    fn sample() -> Self {
        let mut services = BTreeMap::new();
        services.insert(
            "honeygain".to_owned(),
            ImportCatalogService {
                slug: "honeygain".to_owned(),
                name: "Honeygain".to_owned(),
                status: "active".to_owned(),
                custom: false,
                manual_only: false,
                env: vec![
                    ImportCatalogEnvVar {
                        key: "HONEYGAIN_EMAIL".to_owned(),
                        label: "Email".to_owned(),
                        secret: false,
                        required: true,
                        default: String::new(),
                        pattern: r"^[^@\s]+@[^@\s]+\.[^@\s]+$".to_owned(),
                    },
                    ImportCatalogEnvVar {
                        key: "HONEYGAIN_PASSWORD".to_owned(),
                        label: "Account phrase".to_owned(),
                        secret: true,
                        required: true,
                        default: String::new(),
                        pattern: String::new(),
                    },
                ],
            },
        );
        services.insert(
            "iproyal".to_owned(),
            ImportCatalogService {
                slug: "iproyal".to_owned(),
                name: "Pawns.app".to_owned(),
                status: "active".to_owned(),
                custom: false,
                manual_only: false,
                env: vec![
                    ImportCatalogEnvVar {
                        key: "IPROYALPAWNS_EMAIL".to_owned(),
                        label: "Email".to_owned(),
                        secret: false,
                        required: true,
                        default: String::new(),
                        pattern: r"^[^@\s]+@[^@\s]+\.[^@\s]+$".to_owned(),
                    },
                    ImportCatalogEnvVar {
                        key: "IPROYALPAWNS_PASSWORD".to_owned(),
                        label: "Account phrase".to_owned(),
                        secret: true,
                        required: true,
                        default: String::new(),
                        pattern: String::new(),
                    },
                ],
            },
        );
        services.insert(
            "earnapp".to_owned(),
            ImportCatalogService {
                slug: "earnapp".to_owned(),
                name: "EarnApp".to_owned(),
                status: "active".to_owned(),
                custom: false,
                manual_only: false,
                env: vec![ImportCatalogEnvVar {
                    key: "EARNAPP_UUID".to_owned(),
                    label: "Device UUID".to_owned(),
                    secret: false,
                    required: true,
                    default: String::new(),
                    pattern: r"^sdk-node-[A-Za-z0-9]+$".to_owned(),
                }],
            },
        );
        services.insert(
            "packetstream".to_owned(),
            ImportCatalogService {
                slug: "packetstream".to_owned(),
                name: "PacketStream".to_owned(),
                status: "active".to_owned(),
                custom: false,
                manual_only: false,
                env: vec![ImportCatalogEnvVar {
                    key: "PACKETSTREAM_CID".to_owned(),
                    label: "CID".to_owned(),
                    secret: false,
                    required: true,
                    default: String::new(),
                    pattern: String::new(),
                }],
            },
        );
        Self {
            services,
            deployed: ["honeygain".to_owned()].into_iter().collect(),
            fail_save_slug: None,
            saved: RefCell::new(BTreeMap::new()),
            cleared_removed: RefCell::new(Vec::new()),
        }
    }
}

impl ImportHost for FakeImportHost {
    fn get_service(&self, slug: &str) -> Option<ImportCatalogService> {
        self.services.get(slug).cloned()
    }
    fn is_deployed(&self, slug: &str) -> bool {
        self.deployed.contains(slug)
    }
    fn validate_credentials(
        &self,
        _slug: &str,
        _values: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        Ok(())
    }
    fn save_credentials(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        if self.fail_save_slug.as_deref() == Some(slug) {
            return Err("disk full".to_owned());
        }
        self.saved
            .borrow_mut()
            .insert(slug.to_owned(), values.clone());
        Ok(())
    }
    fn clear_removed_mark(&self, slug: &str) {
        self.cleared_removed.borrow_mut().push(slug.to_owned());
    }
}

#[test]
fn b08_preview_money4band_masks_secrets_and_marks_existing() {
    let app = FakeApp::new();
    let mut existing = BTreeMap::new();
    existing.insert(
        "HONEYGAIN_EMAIL".to_owned(),
        "old@example.invalid".to_owned(),
    );
    app.set_creds("honeygain", existing);

    let host = FakeImportHost::sample();
    let json_cfg = serde_json::json!({
        "apps": {
            "honeygain": {
                "enabled": true,
                "email": "alice@example.invalid",
                "password": "alpha-phrase-value"
            },
            "iproyalpawns": {
                "enabled": false,
                "email": "<your-email>",
                "password": ""
            },
            "UNKNOWN_APP": {
                "enabled": true,
                "foo": "bar"
            }
        },
        "proxies": { "enabled": true }
    })
    .to_string();

    let preview = preview_import(
        &app,
        &host,
        &ImportRequest {
            source: "auto".to_owned(),
            files: vec![ImportFile {
                name: "user-config.json".to_owned(),
                content: json_cfg,
            }],
        },
    )
    .unwrap();

    assert_eq!(preview.source, "money4band");
    assert_eq!(preview.rows.len(), 1);
    let hg = &preview.rows[0];
    assert_eq!(hg.slug, "honeygain");
    assert_eq!(hg.state, ROW_READY);
    assert!(hg.existing.configured);
    assert!(hg.existing.deployed);
    // Preview strips env and hides secret values.
    assert!(hg.env.is_empty());
    let pw_field = hg
        .fields
        .iter()
        .find(|f| f.key == "HONEYGAIN_PASSWORD")
        .unwrap();
    assert!(pw_field.secret);
    assert_eq!(pw_field.state, FIELD_IMPORTED);
    assert!(pw_field.value.is_empty());
    let email_field = hg
        .fields
        .iter()
        .find(|f| f.key == "HONEYGAIN_EMAIL")
        .unwrap();
    assert_eq!(email_field.value, "alice@example.invalid");

    // Skipped unknown app and enabled proxies, plus proxy notice.
    assert!(preview.not_imported.iter().any(|s| s.key == "UNKNOWN_APP"));
    assert!(preview.not_imported.iter().any(|s| s.key == "proxies"));
    assert!(preview.notices.len() >= 2);
}

#[test]
fn b08_internetincome_shell_retype_and_device_files() {
    let host = FakeImportHost::sample();
    let props = r#"
INTERNET_INCOME=true
HONEYGAIN_EMAIL=bob@example.invalid
HONEYGAIN_PASSWORD=$EXPANDED_VAR
PACKETSTREAM_CID=cid12345
"#;
    let earnapp_txt = "\
2026-12-01 10:00:00 https://earnapp.com/r/sdk-node-abc12345
2026-12-01 10:01:00 https://earnapp.com/r/sdk-node-def67890
";
    let proxies_txt = "socks5://10.0.0.1:1080\n";

    let preview = run_import(
        &[
            ImportFile {
                name: "properties.conf".to_owned(),
                content: props.to_owned(),
            },
            ImportFile {
                name: "earnapp.txt".to_owned(),
                content: earnapp_txt.to_owned(),
            },
            ImportFile {
                name: "proxies.txt".to_owned(),
                content: proxies_txt.to_owned(),
            },
        ],
        "auto",
        |s| host.get_service(s),
        None,
        "en",
    )
    .unwrap();

    assert_eq!(preview.source, "internetincome");
    let ea = preview.rows.iter().find(|r| r.slug == "earnapp").unwrap();
    assert_eq!(ea.state, ROW_READY);
    assert_eq!(
        ea.env.get("EARNAPP_UUID").map(String::as_str),
        Some("sdk-node-abc12345")
    );

    let hg = preview.rows.iter().find(|r| r.slug == "honeygain").unwrap();
    assert_eq!(hg.state, ROW_MISSING_FIELDS);
    let pw = hg
        .fields
        .iter()
        .find(|f| f.key == "HONEYGAIN_PASSWORD")
        .unwrap();
    assert_eq!(pw.state, FIELD_RETYPE);

    // Extra devices notice for the 2nd earnapp.txt line + proxies notice.
    assert!(preview.notices.iter().any(|n| n.contains("earnapp.txt")));
    assert!(preview.not_imported.iter().any(|s| s.key == "proxies.txt"));
}

#[test]
fn b08_refuses_hostile_or_encrypted_inputs() {
    let host = FakeImportHost::sample();
    // Empty files
    assert!(run_import(&[], "auto", |s| host.get_service(s), None, "en").is_err());
    // Each input breaks one limit only, so no other check can refuse it.
    let file = |name: &str, content: String| ImportFile {
        name: name.to_owned(),
        content,
    };
    let line = format!("A={}\n", "x".repeat(MAX_LINE_BYTES - 2));
    for (files, why) in [
        (
            (0..=MAX_FILES)
                .map(|i| file(&format!("f{i}.env"), "A=1".to_owned()))
                .collect(),
            "At most 4 files at a time.",
        ),
        (
            vec![file(
                "big.env",
                line.repeat(MAX_TOTAL_BYTES / line.len() + 1),
            )],
            "The files add up to more than 64 KiB.",
        ),
        (
            vec![file("long.env", format!("{}x", line.trim_end()))],
            "long.env has a line longer than 8 KiB.",
        ),
        (
            vec![file("user.env", "M4B_ENCRYPTED:gAAAAAB...".to_owned())],
            "user.env is an encrypted money4band 5.0 file. In your money4band folder, run `config edit` with the release file for your system (for example `./Money4Band-linux-amd64 config edit`), or `python run.py config edit` from source. Copy the decrypted JSON it opens, and paste it here.",
        ),
        (
            vec![file("bin.env", "A=1\0B=2".to_owned())],
            "bin.env is not a text file.",
        ),
    ] {
        let got = run_import(&files, "money4band", |s| host.get_service(s), None, "en");
        assert_eq!(got.err().as_deref(), Some(why));
    }
    // The longest line that is allowed.
    let longest = [file("long.env", line)];
    assert!(run_import(&longest, "money4band", |s| host.get_service(s), None, "en").is_ok());
    // JSON depth > MAX_JSON_DEPTH
    let deep = format!(
        "{}{}",
        "{\"a\":".repeat(MAX_JSON_DEPTH + 2),
        "1".to_owned() + &"}".repeat(MAX_JSON_DEPTH + 2)
    );
    assert!(
        run_import(
            &[ImportFile {
                name: "deep.json".to_owned(),
                content: deep,
            }],
            "money4band",
            |s| host.get_service(s),
            None,
            "en"
        )
        .is_err()
    );
    // Unknown source
    assert!(
        run_import(
            &[ImportFile {
                name: ".env".to_owned(),
                content: "A=1".to_owned(),
            }],
            "bogus",
            |s| host.get_service(s),
            None,
            "en"
        )
        .is_err()
    );
    // Invalid field pattern marks row invalid
    let bad_email = serde_json::json!({
        "apps": {
            "honeygain": {
                "enabled": true,
                "email": "not-an-email",
                "password": "alpha-phrase-value"
            }
        }
    })
    .to_string();
    let prev = run_import(
        &[ImportFile {
            name: "user-config.json".to_owned(),
            content: bad_email,
        }],
        "auto",
        |s| host.get_service(s),
        None,
        "en",
    )
    .unwrap();
    assert_eq!(prev.rows[0].state, ROW_INVALID);
    assert_eq!(prev.rows[0].fields[0].state, FIELD_INVALID);
    // Placeholder detection
    let placeholder_json = serde_json::json!({
        "apps": {
            "honeygain": {
                "enabled": true,
                "email": "yourEMAIL",
                "password": "alpha-phrase-value"
            }
        }
    })
    .to_string();
    let prev2 = run_import(
        &[ImportFile {
            name: "user-config.json".to_owned(),
            content: placeholder_json,
        }],
        "auto",
        |s| host.get_service(s),
        None,
        "en",
    )
    .unwrap();
    assert_eq!(prev2.rows[0].fields[0].state, FIELD_PLACEHOLDER);
}

#[test]
fn b09_apply_import_validates_all_refuses_mixed_accounts_and_saves_cleanly() {
    let app = FakeApp::new();
    let host = FakeImportHost::sample();

    let json_cfg = serde_json::json!({
        "apps": {
            "honeygain": {
                "enabled": true,
                "email": "alice@example.invalid",
                "password": "alpha-phrase-value"
            },
            "iproyalpawns": {
                "enabled": true,
                "email": "pawns@example.invalid",
                "password": ""
            }
        }
    })
    .to_string();

    // 1. Empty slugs refused
    let err = apply_import(
        &app,
        &host,
        &ImportApplyRequest {
            source: "auto".to_owned(),
            files: vec![ImportFile {
                name: "user-config.json".to_owned(),
                content: json_cfg.clone(),
            }],
            slugs: vec![],
            extra: BTreeMap::new(),
        },
    )
    .unwrap_err();
    assert!(err.0.saved.is_empty());

    // 2. If second slug is not ready, NOTHING is saved (all-or-nothing pre-check)
    let err = apply_import(
        &app,
        &host,
        &ImportApplyRequest {
            source: "auto".to_owned(),
            files: vec![ImportFile {
                name: "user-config.json".to_owned(),
                content: json_cfg.clone(),
            }],
            slugs: vec!["honeygain".to_owned(), "iproyal".to_owned()],
            extra: BTreeMap::new(),
        },
    )
    .unwrap_err();
    assert!(err.0.saved.is_empty());
    assert!(host.saved.borrow().is_empty());

    // 3. Mixed-account refusal: existing email differs while password would be filled from file.
    let mut partial = BTreeMap::new();
    partial.insert(
        "HONEYGAIN_EMAIL".to_owned(),
        "other@example.invalid".to_owned(),
    );
    app.set_creds("honeygain", partial);
    let err = apply_import(
        &app,
        &host,
        &ImportApplyRequest {
            source: "auto".to_owned(),
            files: vec![ImportFile {
                name: "user-config.json".to_owned(),
                content: json_cfg.clone(),
            }],
            slugs: vec!["honeygain".to_owned()],
            extra: BTreeMap::new(),
        },
    )
    .unwrap_err();
    assert!(err.0.saved.is_empty());
    assert!(host.saved.borrow().is_empty());

    // 4. All fields already set with different values -> kept (nothing overwritten, nothing mixed)
    let mut full_existing = BTreeMap::new();
    full_existing.insert(
        "HONEYGAIN_EMAIL".to_owned(),
        "other@example.invalid".to_owned(),
    );
    full_existing.insert(
        "HONEYGAIN_PASSWORD".to_owned(),
        "existing-phrase".to_owned(),
    );
    app.set_creds("honeygain", full_existing);

    let mut extra = BTreeMap::new();
    let mut pawns_extra = BTreeMap::new();
    pawns_extra.insert(
        "IPROYALPAWNS_PASSWORD".to_owned(),
        "typed-phrase".to_owned(),
    );
    extra.insert("iproyal".to_owned(), pawns_extra);

    let res = apply_import(
        &app,
        &host,
        &ImportApplyRequest {
            source: "auto".to_owned(),
            files: vec![ImportFile {
                name: "user-config.json".to_owned(),
                content: json_cfg.clone(),
            }],
            slugs: vec![
                "honeygain".to_owned(),
                "iproyal".to_owned(),
                "iproyal".to_owned(),
            ],
            extra: extra.clone(),
        },
    )
    .unwrap();

    assert_eq!(res.saved, vec!["honeygain", "iproyal"]);
    assert_eq!(
        res.kept.get("honeygain"),
        Some(&vec![
            "HONEYGAIN_EMAIL".to_owned(),
            "HONEYGAIN_PASSWORD".to_owned()
        ])
    );
    assert_eq!(
        host.saved.borrow()["honeygain"]["HONEYGAIN_EMAIL"],
        "other@example.invalid"
    );
    assert_eq!(
        host.saved.borrow()["iproyal"]["IPROYALPAWNS_PASSWORD"],
        "typed-phrase"
    );
    assert_eq!(*host.cleared_removed.borrow(), vec!["honeygain", "iproyal"]);

    // 5. Partial save failure reports which slugs were already saved.
    let mut failing_host = FakeImportHost::sample();
    failing_host.fail_save_slug = Some("iproyal".to_owned());
    let (partial_res, msg) = apply_import(
        &app,
        &failing_host,
        &ImportApplyRequest {
            source: "auto".to_owned(),
            files: vec![ImportFile {
                name: "user-config.json".to_owned(),
                content: json_cfg.clone(),
            }],
            slugs: vec!["honeygain".to_owned(), "iproyal".to_owned()],
            extra: extra.clone(),
        },
    )
    .unwrap_err();
    assert_eq!(partial_res.saved, vec!["honeygain"]);
    assert!(msg.contains("honeygain"));

    // 6. So does a second service whose stored values cannot be read again.
    let mut unreadable = FakeApp::new();
    unreadable.fail_second_read = Some("iproyal".to_owned());
    let host = FakeImportHost::sample();
    let (partial_res, msg) = apply_import(
        &unreadable,
        &host,
        &ImportApplyRequest {
            source: "auto".to_owned(),
            files: vec![ImportFile {
                name: "user-config.json".to_owned(),
                content: json_cfg,
            }],
            slugs: vec!["honeygain".to_owned(), "iproyal".to_owned()],
            extra,
        },
    )
    .unwrap_err();
    assert_eq!(partial_res.saved, vec!["honeygain"]);
    assert!(
        msg.contains("honeygain") && msg.contains("database is locked"),
        "{msg}"
    );
    assert_eq!(*host.cleared_removed.borrow(), vec!["honeygain"]);
}

#[test]
fn catalog_service_projection_reads_real_catalog_entry() {
    let services_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let cat = Catalog::load(&services_dir).unwrap();
    let svc = catalog_service_from_catalog(&cat, "honeygain").unwrap();
    assert_eq!(svc.slug, "honeygain");
    assert!(!svc.name.is_empty());
    assert!(!svc.manual_only);
    assert!(svc.env.iter().any(|e| e.key == "HONEYGAIN_EMAIL"));
}

#[test]
fn b09_finding5_refuses_concurrent_credential_update_during_apply() {
    struct InterleavingHost {
        inner: FakeImportHost,
        app_creds: std::rc::Rc<RefCell<BTreeMap<String, BTreeMap<String, String>>>>,
    }
    struct SharedApp {
        creds: std::rc::Rc<RefCell<BTreeMap<String, BTreeMap<String, String>>>>,
    }
    impl AppContext for SharedApp {
        fn ready(&self) -> Result<(), String> {
            Ok(())
        }
        fn locale(&self) -> String {
            "en".to_owned()
        }
        fn now(&self) -> i64 {
            1_760_000_000
        }
        fn hostname(&self) -> String {
            "test-host".to_owned()
        }
        fn write<T>(
            &self,
            _op: impl FnMut(&Transaction<'_>) -> rusqlite::Result<T>,
        ) -> Result<T, String> {
            Err("this test has no database".to_owned())
        }
        fn with_conn<T>(&self, _f: impl FnOnce(&Connection) -> T) -> Result<T, String> {
            Err("unused".to_owned())
        }
        fn credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String> {
            Ok(self.creds.borrow().get(slug).cloned().unwrap_or_default())
        }
        fn change<T>(&self, step: impl FnOnce() -> T) -> Result<T, String> {
            Ok(step())
        }
        fn emit_error(&self, _scope: &str, _err: &str) {}
        fn with_explicit_credential_saves_lock<R>(
            &self,
            f: impl FnOnce(&mut BTreeMap<String, u64>) -> Result<R, String>,
        ) -> Result<R, String> {
            f(&mut BTreeMap::new())
        }
    }
    impl ImportHost for InterleavingHost {
        fn get_service(&self, slug: &str) -> Option<ImportCatalogService> {
            self.inner.get_service(slug)
        }
        fn is_deployed(&self, slug: &str) -> bool {
            self.inner.is_deployed(slug)
        }
        fn validate_credentials(
            &self,
            slug: &str,
            values: &BTreeMap<String, String>,
        ) -> Result<(), String> {
            // Simulate a concurrent credential save updating honeygain's phrase during validation!
            let mut updated = BTreeMap::new();
            updated.insert(
                "HONEYGAIN_EMAIL".to_owned(),
                "alice@example.invalid".to_owned(),
            );
            updated.insert(
                "HONEYGAIN_PASSWORD".to_owned(),
                "concurrently-updated-phrase".to_owned(),
            );
            self.app_creds
                .borrow_mut()
                .insert("honeygain".to_owned(), updated);
            self.inner.validate_credentials(slug, values)
        }
        fn save_credentials(
            &self,
            slug: &str,
            values: &BTreeMap<String, String>,
        ) -> Result<(), String> {
            self.inner.save_credentials(slug, values)
        }
        fn clear_removed_mark(&self, slug: &str) {
            self.inner.clear_removed_mark(slug);
        }
    }

    let creds = std::rc::Rc::new(RefCell::new(BTreeMap::new()));
    let app = SharedApp {
        creds: std::rc::Rc::clone(&creds),
    };
    let host = InterleavingHost {
        inner: FakeImportHost::sample(),
        app_creds: creds,
    };
    let json_cfg = serde_json::json!({
        "apps": {
            "honeygain": {
                "enabled": true,
                "email": "alice@example.invalid",
                "password": "older-file-phrase"
            }
        }
    })
    .to_string();

    let (res, err) = apply_import(
        &app,
        &host,
        &ImportApplyRequest {
            source: "auto".to_owned(),
            files: vec![ImportFile {
                name: "user-config.json".to_owned(),
                content: json_cfg,
            }],
            slugs: vec!["honeygain".to_owned()],
            extra: BTreeMap::new(),
        },
    )
    .unwrap_err();
    assert!(res.saved.is_empty());
    assert!(
        err.contains("concurrently"),
        "expected conflict error: {err}"
    );
    assert!(
        host.inner.saved.borrow().is_empty(),
        "concurrently updated credentials must never be overwritten"
    );
}

fn real_desktop_app() -> Arc<DesktopApp> {
    Arc::new(DesktopApp::new(
        Engines {
            runtime: Arc::new(UnavailableContainerRuntime),
            lan_fence: Arc::new(UnavailableLanFence),
            keychain: Arc::new(OsKeychainEngine),
            registrar: Arc::new(UnavailableServiceRegistrar),
            firewall: Arc::new(UnavailableFirewall),
            pairing: Arc::new(UnavailablePairingEnroller),
            catalog: Arc::new(EmptyCatalogProvider),
            scheduler: Arc::new(NoopSchedulerProvider),
            upstream: Arc::new(NoopUpstreamProvider),
        },
        Arc::new(NoopEventSink),
    ))
}

struct DesktopLockApp {
    app: Arc<DesktopApp>,
    creds: std::sync::Mutex<BTreeMap<String, BTreeMap<String, String>>>,
}

impl AppContext for DesktopLockApp {
    fn ready(&self) -> Result<(), String> {
        Ok(())
    }
    fn locale(&self) -> String {
        "en".to_owned()
    }
    fn now(&self) -> i64 {
        1_760_000_000
    }
    fn hostname(&self) -> String {
        "test-host".to_owned()
    }
    fn write<T>(
        &self,
        _op: impl FnMut(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, String> {
        Err("this test has no database".to_owned())
    }
    fn with_conn<T>(&self, _f: impl FnOnce(&Connection) -> T) -> Result<T, String> {
        Err("unused".to_owned())
    }
    fn credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String> {
        Ok(self
            .creds
            .lock()
            .map_err(|_| "test credentials lock poisoned".to_owned())?
            .get(slug)
            .cloned()
            .unwrap_or_default())
    }
    fn change<T>(&self, step: impl FnOnce() -> T) -> Result<T, String> {
        Ok(step())
    }
    fn emit_error(&self, _scope: &str, _err: &str) {}
    fn with_explicit_credential_saves_lock<R>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, u64>) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut guard = self.app.lock_explicit_credential_saves()?;
        f(&mut guard)
    }
}

struct BoundaryHost {
    services: BTreeMap<String, ImportCatalogService>,
    app: Arc<DesktopApp>,
    saved: std::sync::Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    acquired_after_save: std::sync::Mutex<Option<mpsc::Receiver<()>>>,
    fail_save: bool,
}

impl BoundaryHost {
    fn new(app: Arc<DesktopApp>, fail_save: bool) -> Self {
        Self {
            services: FakeImportHost::sample().services,
            app,
            saved: std::sync::Mutex::new(BTreeMap::new()),
            acquired_after_save: std::sync::Mutex::new(None),
            fail_save,
        }
    }

    fn wait_for_post_save_lock(&self) {
        let receiver = self.acquired_after_save.lock().unwrap().take().unwrap();
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("lock waiter must acquire after apply_import releases the write lock");
    }
}

impl ImportHost for BoundaryHost {
    fn get_service(&self, slug: &str) -> Option<ImportCatalogService> {
        self.services.get(slug).cloned()
    }
    fn is_deployed(&self, slug: &str) -> bool {
        slug == "honeygain"
    }
    fn validate_credentials(
        &self,
        _slug: &str,
        _values: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        Ok(())
    }
    fn save_credentials(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        let app = Arc::clone(&self.app);
        std::thread::spawn(move || {
            let _guard = app.lock_explicit_credential_saves().unwrap();
            tx.send(()).unwrap();
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "credential lock must remain held across host.save_credentials"
        );
        *self.acquired_after_save.lock().unwrap() = Some(rx);
        if self.fail_save {
            return Err("disk full".to_owned());
        }
        self.saved
            .lock()
            .unwrap()
            .insert(slug.to_owned(), values.clone());
        Ok(())
    }
    fn clear_removed_mark(&self, _slug: &str) {}
}

#[test]
fn b09_finding5_apply_import_holds_real_lock_at_write_boundary() {
    let desktop = real_desktop_app();
    let app = Arc::new(DesktopLockApp {
        app: Arc::clone(&desktop),
        creds: std::sync::Mutex::new(BTreeMap::new()),
    });
    let host = Arc::new(BoundaryHost::new(Arc::clone(&desktop), false));
    let request = || ImportApplyRequest {
        source: "auto".to_owned(),
        files: vec![ImportFile {
            name: "user-config.json".to_owned(),
            content: serde_json::json!({
                "apps": { "honeygain": {
                    "enabled": true,
                    "email": "alice@example.invalid",
                    "password": "alpha-phrase-value"
                }}
            })
            .to_string(),
        }],
        slugs: vec!["honeygain".to_owned()],
        extra: BTreeMap::new(),
    };

    let held = desktop.lock_explicit_credential_saves().unwrap();
    let (tx, rx) = mpsc::channel();
    let app_for_thread = Arc::clone(&app);
    let host_for_thread = Arc::clone(&host);
    std::thread::spawn(move || {
        tx.send(apply_import(
            &*app_for_thread,
            &*host_for_thread,
            &request(),
        ))
        .unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    drop(held);
    let result = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
    assert_eq!(result.saved, vec!["honeygain"]);
    host.wait_for_post_save_lock();
    assert_eq!(
        desktop
            .lock_explicit_credential_saves()
            .unwrap()
            .get("honeygain"),
        Some(&1)
    );

    let failing_desktop = real_desktop_app();
    let failing_app = DesktopLockApp {
        app: Arc::clone(&failing_desktop),
        creds: std::sync::Mutex::new(BTreeMap::new()),
    };
    let failing_host = BoundaryHost::new(Arc::clone(&failing_desktop), true);
    let (_result, error) = apply_import(&failing_app, &failing_host, &request()).unwrap_err();
    assert!(error.contains("disk full"));
    failing_host.wait_for_post_save_lock();
    assert_eq!(
        failing_desktop
            .lock_explicit_credential_saves()
            .unwrap()
            .get("honeygain"),
        None
    );
}

#[test]
fn b08_finding10_rejects_duplicate_json_keys_overwritten_deep_subtree_and_redacts_debug() {
    let host = FakeImportHost::sample();

    // 1. 1,001 duplicate keys (all collapse to "a" in a Map, but must be counted while decoding).
    let mut dup_json = String::from("{");
    for i in 0..1001 {
        if i > 0 {
            dup_json.push(',');
        }
        dup_json.push_str("\"a\":1");
    }
    dup_json.push('}');
    assert!(
        run_import(
            &[ImportFile {
                name: "dup.json".to_owned(),
                content: dup_json,
            }],
            "money4band",
            |s| host.get_service(s),
            None,
            "en"
        )
        .is_err(),
        "1001 duplicate JSON keys must be refused during decoding"
    );

    // 2. Deep subtree (depth 22) overwritten by a later shallow key "a": 1.
    let deep_sub = format!(
        "{}1{}",
        "{\"x\":".repeat(MAX_JSON_DEPTH + 2),
        "}".repeat(MAX_JSON_DEPTH + 2)
    );
    let overwritten_deep = format!("{{\"a\":{deep_sub},\"a\":1}}");
    assert!(
        run_import(
            &[ImportFile {
                name: "deep_dup.json".to_owned(),
                content: overwritten_deep,
            }],
            "money4band",
            |s| host.get_service(s),
            None,
            "en"
        )
        .is_err(),
        "overwritten deep JSON subtree must be refused during decoding"
    );

    // 3. Debug formatting redacts raw file contents, extra values, and row.env values.
    let sentinel = "sentinel-never-in-debug-output";
    let file = ImportFile {
        name: "user-config.json".to_owned(),
        content: sentinel.to_owned(),
    };
    let req = ImportRequest {
        source: "auto".to_owned(),
        files: vec![file.clone()],
    };
    let mut extra_map = BTreeMap::new();
    let mut inner_extra = BTreeMap::new();
    inner_extra.insert("HONEYGAIN_PASSWORD".to_owned(), sentinel.to_owned());
    extra_map.insert("honeygain".to_owned(), inner_extra);
    let apply_req = ImportApplyRequest {
        source: "auto".to_owned(),
        files: vec![file.clone()],
        slugs: vec!["honeygain".to_owned()],
        extra: extra_map,
    };
    let mut row = cashpilot_desktop_backup::importers::ImportRow::default();
    row.env
        .insert("HONEYGAIN_PASSWORD".to_owned(), sentinel.to_owned());
    row.fields
        .push(cashpilot_desktop_backup::importers::ImportField {
            key: "password".to_owned(),
            label: "Password".to_owned(),
            secret: true,
            value: sentinel.to_owned(),
            ..Default::default()
        });

    assert!(!format!("{file:?}").contains(sentinel));
    assert!(!format!("{req:?}").contains(sentinel));
    assert!(!format!("{apply_req:?}").contains(sentinel));
    assert!(!format!("{row:?}").contains(sentinel));
}

fn files(contents: &[&str]) -> Vec<ImportFile> {
    contents
        .iter()
        .enumerate()
        .map(|(i, content)| ImportFile {
            name: format!("f{i}.env"),
            content: (*content).to_owned(),
        })
        .collect()
}

const ALICE: &str = "HONEYGAIN_EMAIL=alice@example.invalid\nHONEYGAIN_PASSWORD=alphaphrase\n";
const ALICE_JSON: &str = r#"{"apps":{"honeygain":{"enabled":true,"email":"alice@example.invalid","password":"alphaphrase"}}}"#;

/// Values of two accounts for one service refuse that service, in every order and from
/// every kind of file, and typing one of them in does not get around it.
#[test]
fn b09_values_of_two_accounts_are_never_combined() {
    let bob = "HONEYGAIN_EMAIL=bob@example.invalid\n";
    let bob_json = r#"{"apps":{"honeygain":{"enabled":true,"email":"bob@example.invalid"}}}"#;
    let half_json =
        r#"{"apps":{"honeygain":{"enabled":true,"email":"alice@example.invalid","password":""}}}"#;
    let unread_json =
        r#"{"apps":{"honeygain":{"enabled":true,"email":{"invalid":1},"password":"alphaphrase"}}}"#;
    let false_json =
        r#"{"apps":{"honeygain":{"enabled":true,"email":false,"password":"alphaphrase"}}}"#;
    let empty_json =
        r#"{"apps":{"honeygain":{"enabled":true,"email":{},"password":"alphaphrase"}}}"#;
    let cases: [(&str, Vec<&str>, &str); 15] = [
        ("a json email that is false", vec![false_json, bob], "Email"),
        (
            "a json email that is an empty object",
            vec![empty_json, bob],
            "Email",
        ),
        (
            "a json email that cannot be read",
            vec![unread_json, bob],
            "Email",
        ),
        ("the env file first", vec![bob, unread_json], "Email"),
        (
            "an email only the other json file has",
            vec![unread_json, bob_json],
            "Email",
        ),
        ("a second env file", vec![ALICE, bob], "Email"),
        ("the other order", vec![bob, ALICE], "Email"),
        ("json then env", vec![ALICE_JSON, bob], "Email"),
        ("env then json", vec![ALICE, bob_json], "Email"),
        ("two json files", vec![ALICE_JSON, bob_json], "Email"),
        (
            "two names in one file",
            vec![
                "HONEYGAIN_EMAIL=alice@example.invalid\nHONEYGAIN_PASSWORD=alphaphrase\nHONEYGAIN_PASSWD=betaphrase\n",
            ],
            "Account phrase",
        ),
        (
            "two names in two files",
            vec![ALICE, "HONEYGAIN_PASSWD=betaphrase\n"],
            "Account phrase",
        ),
        (
            "a value that cannot be read",
            vec!["HONEYGAIN_PASSWORD=$OTHER\n", ALICE],
            "Account phrase",
        ),
        (
            "two accounts around a template",
            vec![ALICE, "HONEYGAIN_EMAIL=<your-email>\n", bob],
            "Email",
        ),
        (
            "half a json account beside an email that cannot be read",
            vec![
                half_json,
                "HONEYGAIN_EMAIL=$OTHER\nHONEYGAIN_PASSWORD=betaphrase\n",
            ],
            "Email",
        ),
    ];
    for (case, contents, label) in cases {
        let app = FakeApp::new();
        let host = FakeImportHost::sample();
        let preview = preview_import(
            &app,
            &host,
            &ImportRequest {
                source: "money4band".to_owned(),
                files: files(&contents),
            },
        )
        .unwrap();
        let row = &preview.rows[0];
        assert_eq!(row.state, ROW_UNUSABLE, "{case}");
        assert!(!row.selected && row.fields.is_empty(), "{case}");
        assert!(row.reason.contains(label), "{case}: {}", row.reason);

        let typed = BTreeMap::from([(
            "HONEYGAIN_EMAIL".to_owned(),
            "bob@example.invalid".to_owned(),
        )]);
        let (result, err) = apply_import(
            &app,
            &host,
            &ImportApplyRequest {
                source: "money4band".to_owned(),
                files: files(&contents),
                slugs: vec!["honeygain".to_owned()],
                extra: BTreeMap::from([("honeygain".to_owned(), typed)]),
            },
        )
        .unwrap_err();
        assert!(
            result.saved.is_empty() && host.saved.borrow().is_empty(),
            "{case}"
        );
        let shown = format!("{preview:?} {err}");
        for value in ["alice", "bob", "alphaphrase", "betaphrase"] {
            assert!(!shown.contains(value), "{case}: {shown}");
        }
    }
}

/// The same account twice, a template beside a filled file and an untouched service in
/// the same files are all still imported.
#[test]
fn b09_the_same_account_in_two_files_is_still_imported() {
    let template = "HONEYGAIN_EMAIL=<your-email>\nHONEYGAIN_PASSWD=\n";
    let blank = "HONEYGAIN_EMAIL=\nHONEYGAIN_PASSWORD=\n";
    let blank_alias = "HONEYGAIN_EMAIL=alice@example.invalid\nHONEYGAIN_PASSWORD=\nHONEYGAIN_PASSWD=alphaphrase\n";
    let template_json =
        r#"{"apps":{"honeygain":{"enabled":true,"email":"<your-email>","password":""}}}"#;
    let email_json =
        r#"{"apps":{"honeygain":{"enabled":true,"email":"alice@example.invalid","password":""}}}"#;
    // Null is as good as absent.
    let no_email_json =
        r#"{"apps":{"honeygain":{"enabled":true,"email":null,"password":"alphaphrase"}}}"#;
    let other = "EARNAPP_UUID=sdk-node-abc123\nHONEYGAIN_EMAIL=bob@example.invalid\n";
    let host = FakeImportHost::sample();
    let run = |contents: &[&str]| {
        run_import(
            &files(contents),
            "money4band",
            |s| host.get_service(s),
            None,
            "en",
        )
        .unwrap()
        .rows
    };
    for contents in [
        vec![ALICE, ALICE],
        vec![ALICE, ALICE_JSON],
        vec![ALICE, "HONEYGAIN_PASSWD=alphaphrase\n"],
        vec![template, ALICE],
        vec![ALICE, template],
        vec![blank, ALICE],
        vec![ALICE, blank],
        vec![template, ALICE, blank],
        vec![blank_alias],
        vec![template_json, ALICE],
        vec![ALICE, template_json],
        vec![template_json, ALICE_JSON],
        vec![ALICE_JSON, template_json],
        vec![no_email_json, "HONEYGAIN_EMAIL=alice@example.invalid\n"],
        vec![email_json, "HONEYGAIN_PASSWD=alphaphrase\n"],
        vec![email_json, ALICE_JSON],
    ] {
        let rows = run(&contents);
        assert_eq!(rows[0].state, ROW_READY, "{contents:?}");
        assert_eq!(rows[0].env["HONEYGAIN_EMAIL"], "alice@example.invalid");
        assert_eq!(rows[0].env["HONEYGAIN_PASSWORD"], "alphaphrase");
    }
    // Inside one file the last line still counts, also when it is blank.
    let rows = run(&[&format!("{ALICE}HONEYGAIN_EMAIL=\n")]);
    assert_ne!(rows[0].state, ROW_READY);
    let rows = run(&[ALICE, other]);
    let state = |slug: &str| &rows.iter().find(|r| r.slug == slug).unwrap().state;
    assert_eq!(state("honeygain"), ROW_UNUSABLE);
    assert_eq!(state("earnapp"), ROW_READY);
}
