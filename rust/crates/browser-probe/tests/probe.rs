use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use cashpilot_browser_probe::*;
use cashpilot_desktop_instances::{AuthState, ExtensionId};
use rusty_leveldb::{CompressorId, DB, MemEnv, Options, compressor::SnappyCompressor, env::Env};
use std::{io::Read, path::Path, rc::Rc};

const NOW: i64 = 1_800_000_000;
const ID: &str = "flemjfpeajijmofcpgfgckfbmomdflck";

fn extension() -> Rule {
    rule(Some(SignIn {
        key: "token".into(),
        field: None,
    }))
}

fn rule(sign_in: Option<SignIn>) -> Rule {
    Rule {
        slug: "example".into(),
        extension_id: ExtensionId::new(ID).unwrap(),
        provider: Default::default(),
        sign_in,
    }
}

fn jwt(exp: i64) -> String {
    let part = |json: String| URL_SAFE_NO_PAD.encode(json);
    let claims = part(format!(r#"{{"sub":"SECRET-USER","exp":{exp}}}"#));
    format!(
        "{}.{claims}.SECRETSIGNATURE",
        part(r#"{"alg":"HS256"}"#.into())
    )
}

fn tar(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in files {
        let mut header = [0; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        header[156] = b'0';
        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(512), 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

/// A Chrome 159 profile on Linux: the entry has a `path` and no `state`.
fn preferences(installed: bool) -> Vec<u8> {
    let json = if installed {
        format!(
            r#"{{"extensions":{{"settings":{{"{ID}":{{"location":7,"path":"{ID}/2026.1228.1533_0"}}}}}}}}"#
        )
    } else {
        r#"{"extensions":{"settings":{}}}"#.to_owned()
    };
    tar(&[("Preferences".into(), json.into_bytes())])
}

type Files = Vec<(String, Vec<u8>)>;

/// A database that LevelDB itself wrote. `compact` moves everything into Snappy tables.
fn database(steps: &[(&[u8], Option<&[u8]>)], compact: bool) -> Files {
    let env: Rc<Box<dyn Env>> = Rc::new(Box::new(MemEnv::new()));
    let options = Options {
        env: env.clone(),
        compressor: SnappyCompressor::ID,
        ..Options::default()
    };
    let dir = Path::new("leveldb");
    let mut db = DB::open(dir, options).unwrap();
    // Other people's keys, enough for more than one block.
    for n in 0..400 {
        let key = format!("key{n:04}");
        db.put(key.as_bytes(), "filler ".repeat(20).as_bytes())
            .unwrap();
    }
    for (key, value) in steps {
        match value {
            Some(value) => db.put(key, value).unwrap(),
            None => db.delete(key).unwrap(),
        }
    }
    db.flush().unwrap();
    if compact {
        db.compact_range(&[0], &[255]).unwrap();
    }
    drop(db);
    let mut files = Vec::new();
    for name in env.children(dir).unwrap() {
        let path = if name.starts_with(dir) {
            name
        } else {
            dir.join(name)
        };
        let mut data = Vec::new();
        env.open_sequential_file(&path)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        files.push((path.to_str().unwrap().to_owned(), data));
    }
    files
}

fn read(rule: &Rule, store: &Files) -> (AuthState, Option<i64>) {
    let state = probe(
        rule,
        Archive::Tar(&preferences(true)),
        Archive::Tar(&tar(store)),
        NOW,
    );
    let text = format!("{state:?}");
    assert!(!text.contains("SECRET"), "{text}");
    (state.auth, state.expires_at)
}

#[test]
fn says_signed_in_expired_and_signed_out() {
    let (good, old) = (jwt(NOW + 60), jwt(NOW));
    let in_field = rule(Some(SignIn {
        key: "token".into(),
        field: Some("refresh".into()),
    }));
    let signed_in = (AuthState::LoggedIn, Some(NOW + 60));
    let expired = (AuthState::Expired, Some(NOW));
    let signed_out = (AuthState::LoggedOut, None);
    for compact in [false, true] {
        let case = |rule: &Rule, value: Option<&str>| {
            let steps: [(&[u8], Option<&[u8]>); 3] = [
                (b"token", Some(b"\"older\"")),
                (b"token2", Some(b"\"not ours\"")),
                (b"token", value.map(str::as_bytes)),
            ];
            read(rule, &database(&steps, compact))
        };
        assert_eq!(case(&extension(), Some(&format!("\"{good}\""))), signed_in);
        assert_eq!(case(&extension(), Some(&format!("\"{old}\""))), expired);
        // JSON inside JSON, as Grass writes it.
        let twice = serde_json::to_string(&format!("\"{good}\"")).unwrap();
        assert_eq!(case(&extension(), Some(&twice)), signed_in);
        assert_eq!(case(&extension(), None).0, AuthState::Unknown);
        for nothing in [Some("null"), Some("\"\""), Some(r#""\"\"""#)] {
            assert_eq!(case(&extension(), nothing), signed_out, "{nothing:?}");
        }
        let object = |token: &str| format!(r#"{{"bootstrap":[1],"refresh":"{token}"}}"#);
        assert_eq!(case(&in_field, Some(&object(&good))), signed_in);
        assert_eq!(case(&in_field, Some(&object(""))), signed_out);
        assert_eq!(
            case(&in_field, Some(r#"{"bootstrap":[1]}"#)).0,
            AuthState::Unknown
        );
        assert_eq!(case(&in_field, Some("\"text\"")).0, AuthState::Unknown);
    }
}

#[test]
fn says_unknown_when_it_cannot_tell() {
    let unknown = (AuthState::Unknown, None);
    let good = jwt(NOW + 60);
    let store = database(&[(b"token", Some(format!("\"{good}\"").as_bytes()))], true);
    assert_eq!(read(&extension(), &store).0, AuthState::LoggedIn);

    // A token that does not say when it ends, and other shapes.
    for value in [
        "\"opaque-SECRET\"",
        "{\"a\":1}",
        "\"a.b.c\"",
        "7",
        "\u{1}\u{2}",
    ] {
        let store = database(&[(b"token", Some(value.as_bytes()))], false);
        assert_eq!(read(&extension(), &store), unknown, "{value}");
    }
    assert_eq!(read(&rule(None), &store), unknown);

    // Each file that the database needs.
    for ending in ["CURRENT", ".ldb"] {
        let mut torn = store.clone();
        let before = torn.len();
        torn.retain(|(name, _)| !name.ends_with(ending));
        assert!(torn.len() < before, "no {ending}");
        assert_eq!(read(&extension(), &torn), unknown, "without {ending}");
    }
    let prefs = preferences(true);
    let state = |prefs, store| probe(&extension(), prefs, store, NOW);
    assert_eq!(
        state(Archive::Tar(&prefs), Archive::Unreadable).auth,
        AuthState::Unknown
    );
    assert_eq!(
        state(Archive::Tar(&prefs), Archive::Missing).auth,
        AuthState::Unknown
    );
    let tar = tar(&store);
    let blind = state(Archive::Unreadable, Archive::Tar(&tar));
    assert_eq!((blind.installed, blind.auth), (None, AuthState::Unknown));
}

#[test]
fn says_whether_the_extension_is_installed() {
    let there = probe(
        &extension(),
        Archive::Tar(&preferences(true)),
        Archive::Missing,
        NOW,
    );
    assert_eq!(there.installed, Some(true));
    assert_eq!(there.version.as_deref(), Some("2026.1228.1533"));

    // Files of an extension that is gone do not say "signed in".
    let store = tar(&database(
        &[(b"token", Some(format!("\"{}\"", jwt(NOW + 60)).as_bytes()))],
        true,
    ));
    let gone = probe(
        &extension(),
        Archive::Tar(&preferences(false)),
        Archive::Tar(&store),
        NOW,
    );
    assert_eq!(
        (gone.installed, gone.auth),
        (Some(false), AuthState::Unknown)
    );
    let new = probe(&extension(), Archive::Missing, Archive::Missing, NOW);
    assert_eq!(new.installed, Some(false));
    let bad = tar(&[("Preferences".into(), b"{\"extensions\":".to_vec())]);
    assert_eq!(
        probe(&extension(), Archive::Tar(&bad), Archive::Missing, NOW).installed,
        None
    );
}

/// Damaged files must neither crash nor take memory. A flipped byte may still give an answer,
/// but never a panic.
#[test]
fn damaged_files_never_crash_it() {
    let token = format!("\"{}\"", jwt(NOW + 60));
    for compact in [false, true] {
        let store = database(&[(b"token", Some(token.as_bytes()))], compact);
        for (which, (name, data)) in store.iter().enumerate() {
            // Lengths sit at the ends of the files, so those get every byte.
            let ends = (0..data.len().min(300)).chain(data.len().saturating_sub(700)..data.len());
            for at in ends.chain((0..data.len()).step_by(211)) {
                for byte in [0x00, 0x7f, 0xff] {
                    let mut damaged = store.clone();
                    damaged[which].1[at] = byte;
                    read(&extension(), &damaged);
                }
                let mut cut = store.clone();
                cut[which].1.truncate(at);
                read(&extension(), &cut);
            }
            assert!(!name.is_empty());
        }
    }
    let archive = tar(&database(&[], true));
    for at in 0..1024 {
        probe(
            &extension(),
            Archive::Tar(&preferences(true)),
            Archive::Tar(&archive[..at]),
            NOW,
        );
    }
}

/// Every block in the catalog, so a wrong id or a block without its terms fails here.
#[test]
fn every_catalog_block_gives_a_rule() {
    let services = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let mut slugs = Vec::new();
    for category in std::fs::read_dir(services).unwrap().flatten() {
        // `_i18n` holds texts.
        if !category.path().is_dir() || category.file_name() == "_i18n" {
            continue;
        }
        for file in std::fs::read_dir(category.path()).unwrap().flatten() {
            let text = std::fs::read_to_string(file.path()).unwrap();
            let service: serde_json::Value = serde_norway::from_str(&text).unwrap();
            let Some(block) = service.get("browser_extension") else {
                continue;
            };
            let slug = service["slug"].as_str().unwrap();
            let rule = Rule::from_service(&service).unwrap_or_else(|| panic!("{slug}"));
            assert!(
                matches!(service["status"].as_str(), Some("active" | "beta")),
                "{slug}"
            );
            let provider = &rule.provider;
            let terms = provider.terms.as_ref().unwrap_or_else(|| panic!("{slug}"));
            assert_eq!(provider.name, service["name"].as_str().unwrap());
            assert!(terms.source.starts_with("https://"), "{slug}");
            assert_eq!(terms.checked_on.len(), 10, "{slug}");
            // A wrong word in the file would read as `not_addressed`.
            let written = block["terms"]["state"].as_str().unwrap();
            assert!(
                ["allows_servers", "not_addressed"].contains(&written),
                "{slug}: {written}"
            );
            assert_eq!(
                provider.one_per_household,
                !provider.terms_allow_servers(),
                "{slug}: terms that say nothing need the limit"
            );
            let key = rule.sign_in.unwrap().key.to_lowercase();
            for secret in ["private", "seed", "mnemonic", "keystore"] {
                assert!(!key.contains(secret), "{slug}: {key}");
            }
            slugs.push((
                slug.to_owned(),
                provider.terms_allow_servers(),
                provider.home_connection_only,
            ));
        }
    }
    slugs.sort();
    let found: Vec<_> = slugs.iter().map(|(s, a, h)| (s.as_str(), *a, *h)).collect();
    assert_eq!(
        found,
        [
            ("dawn", false, false),
            ("grass", false, false),
            ("teneo", false, true),
            ("titan", true, false),
        ]
    );
}
