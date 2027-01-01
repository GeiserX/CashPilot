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
    let dir = Path::new(ID);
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
        let name = name.file_name().unwrap().to_str().unwrap();
        let mut data = Vec::new();
        env.open_sequential_file(&dir.join(name))
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        // The archive comes from a Linux container, so its names have "/" on every system.
        files.push((format!("{ID}/{name}"), data));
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

#[test]
fn only_an_enabled_extension_can_be_signed_in() {
    let store = tar(&database(
        &[(b"token", Some(format!("\"{}\"", jwt(NOW + 60)).as_bytes()))],
        true,
    ));
    let state = |preferences: String| {
        let preferences = tar(&[("Preferences".into(), preferences.into_bytes())]);
        let state = probe(
            &extension(),
            Archive::Tar(&preferences),
            Archive::Tar(&store),
            NOW,
        );
        (state.installed, state.auth)
    };
    let entry = |rest: &str| {
        state(format!(
            r#"{{"extensions":{{"settings":{{"{ID}":{{{rest}}}}}}}}}"#
        ))
    };
    let path = format!(r#""path":"{ID}/1.0_0""#);
    for on in [
        "",
        r#","state":1"#,
        r#","disable_reasons":[]"#,
        r#","disable_reasons":0"#,
    ] {
        let found = entry(&format!("{path}{on}"));
        assert_eq!(found, (Some(true), AuthState::LoggedIn), "{on}");
    }
    for off in [
        r#","state":0"#,
        r#","state":"1""#,
        r#","disable_reasons":[1]"#,
        r#","disable_reasons":8192"#,
        r#","disable_reasons":{}"#,
    ] {
        let found = entry(&format!("{path}{off}"));
        assert_eq!(found, (Some(true), AuthState::Unknown), "{off}");
    }
    // Damage is not "not installed".
    let unknown = (None, AuthState::Unknown);
    for bad in [r#""path":"""#, r#""path":7"#] {
        assert_eq!(entry(bad), unknown, "{bad}");
    }
    for bad in [
        "[]".to_owned(),
        r#"{"extensions":[]}"#.to_owned(),
        r#"{"extensions":{"settings":[]}}"#.to_owned(),
        format!(r#"{{"extensions":{{"settings":{{"{ID}":1}}}}}}"#),
        format!(r#"{{"big":"{}"}}"#, "x".repeat(4 << 20)),
    ] {
        assert_eq!(state(bad.clone()), unknown, "{}", &bad[..bad.len().min(60)]);
    }
    let gone = (Some(false), AuthState::Unknown);
    assert_eq!(entry(r#""location":7"#), gone);
    assert_eq!(state("{}".into()), gone);
}

#[test]
fn a_date_out_of_range_is_no_date() {
    for exp in ["1e30", "253402300800", "-5", "1e999", "\"2027\""] {
        let claims = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{exp}}}"#));
        let store = database(
            &[(b"token", Some(format!("\"a.{claims}.b\"").as_bytes()))],
            false,
        );
        assert_eq!(read(&extension(), &store).0, AuthState::Unknown, "{exp}");
    }
    let claims = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{}.5}}"#, NOW + 60));
    for (token, want) in [
        (format!("a.{claims}.b"), AuthState::LoggedIn),
        (format!(".{claims}.b"), AuthState::Unknown),
    ] {
        let store = database(
            &[(b"token", Some(format!("\"{token}\"").as_bytes()))],
            false,
        );
        assert_eq!(read(&extension(), &store).0, want, "{token}");
    }
}

/// The browser can make folders beside its database, and give a file any name.
#[test]
fn only_files_at_their_own_place_in_the_archive_count() {
    let token = format!("\"{}\"", jwt(NOW + 60));
    let store = database(&[(b"token", Some(token.as_bytes()))], false);
    let out = [
        &9_999_u64.to_le_bytes()[..],
        &[1, 0, 0, 0, 0],
        &text(b"token"),
    ]
    .concat();
    let sign_out = record(1, &out);
    let with = |name: String| {
        let mut store = store.clone();
        store.push((name, sign_out.clone()));
        read(&extension(), &store).0
    };
    // In its place the file counts, so the other names prove something.
    assert_eq!(with(format!("{ID}/999999.log")), AuthState::Unknown);
    for elsewhere in [
        format!("{ID}/backup/999999.log"),
        "999999.log".to_owned(),
        format!("x{ID}/999999.log"),
    ] {
        assert_eq!(with(elsewhere.clone()), AuthState::LoggedIn, "{elsewhere}");
    }
    let mut twice = store.clone();
    twice.push(
        store
            .iter()
            .find(|(n, _)| n.ends_with("CURRENT"))
            .unwrap()
            .clone(),
    );
    assert_eq!(read(&extension(), &twice).0, AuthState::Unknown);

    // An extra header before the first file.
    let extra = |kind: u8, data: &[u8]| {
        let mut header = tar(&[("extra".into(), data.to_vec())]);
        header.truncate(header.len() - 1024);
        header[156] = kind;
        let archive = [header, tar(&store)].concat();
        probe(
            &extension(),
            Archive::Tar(&preferences(true)),
            Archive::Tar(&archive),
            NOW,
        )
        .auth
    };
    assert_eq!(
        extra(b'x', b"30 mtime=1800000000.123456789\n"),
        AuthState::LoggedIn
    );
    for (kind, data) in [
        (
            b'x',
            &b"30 mtime=1800000000.123456789\n16 path=CURRENT\n"[..],
        ),
        (b'g', b"9 size=3\n"),
        (b'L', b"CURRENT\0"),
    ] {
        assert_eq!(extra(kind, data), AuthState::Unknown, "{}", kind as char);
    }
    let mut long = tar(&store);
    long[257..263].copy_from_slice(b"ustar\0");
    long[345] = b'a';
    let state = probe(
        &extension(),
        Archive::Tar(&preferences(true)),
        Archive::Tar(&long),
        NOW,
    );
    assert_eq!(state.auth, AuthState::Unknown);
}

/// A wrong value in the catalog must lead to the warning and the limit, never away from them.
#[test]
fn a_wrong_catalog_value_is_the_strict_one() {
    let rule = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut service = serde_json::json!({
            "slug": "example",
            "name": "Example",
            "browser_extension": {
                "chrome_id": ID,
                "terms": {
                    "state": "allows_servers",
                    "source": "https://example.com/terms",
                    "checked_on": "2027-01-01",
                },
            },
        });
        change(&mut service["browser_extension"]);
        Rule::from_service(&service).unwrap().provider
    };
    let open = rule(&|_| ());
    assert!(open.terms_allow_servers() && !open.one_per_household && !open.home_connection_only);
    for name in ["one_per_household", "home_connection_only"] {
        for (value, limited) in [
            (serde_json::json!(false), false),
            (serde_json::json!(true), true),
            (serde_json::json!("true"), true),
            (serde_json::json!("false"), true),
            (serde_json::json!(0), true),
            (serde_json::Value::Null, true),
        ] {
            let provider = rule(&|block| block[name] = value.clone());
            let got = match name {
                "one_per_household" => provider.one_per_household,
                _ => provider.home_connection_only,
            };
            assert_eq!(got, limited, "{name}: {value}");
        }
    }
    let changes: [&dyn Fn(&mut serde_json::Value); 6] = [
        &|block| _ = block.as_object_mut().unwrap().remove("terms"),
        &|block| block["terms"] = "allows_servers".into(),
        &|block| block["terms"]["state"] = "not_addressed".into(),
        &|block| block["terms"]["state"] = "allow_servers".into(),
        &|block| block["terms"]["source"] = "".into(),
        &|block| _ = block["terms"].as_object_mut().unwrap().remove("checked_on"),
    ];
    for (n, change) in changes.iter().enumerate() {
        let provider = rule(change);
        assert!(!provider.terms_allow_servers(), "change {n}");
        assert!(provider.one_per_household, "change {n}");
    }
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

fn masked(parts: [&[u8]; 2]) -> [u8; 4] {
    let crc = crc32c::crc32c_append(crc32c::crc32c(parts[0]), parts[1]);
    crc.rotate_right(15).wrapping_add(0xa282_ead8).to_le_bytes()
}

fn record(kind: u8, data: &[u8]) -> Vec<u8> {
    let size = u16::try_from(data.len()).unwrap().to_le_bytes();
    [&masked([&[kind], data])[..], &size, &[kind], data].concat()
}

fn varint(mut value: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while value > 0x7f {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
    out
}

fn text(data: &[u8]) -> Vec<u8> {
    [varint(data.len()), data.to_vec()].concat()
}

/// The entries of a block, each with its whole key.
fn block(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (key, value) in entries {
        out.extend([vec![0], varint(key.len()), varint(value.len())].concat());
        out.extend_from_slice(key);
        out.extend_from_slice(value);
    }
    out.extend([0, 0, 0, 0, 1, 0, 0, 0]);
    out
}

/// A block as it is in the file, with its type and checksum.
fn sealed(data: &[u8], snappy: bool) -> Vec<u8> {
    let data = if snappy {
        snap::raw::Encoder::new().compress_vec(data).unwrap()
    } else {
        data.to_vec()
    };
    let kind = [u8::from(snappy)];
    [&data[..], &kind, &masked([&data, &kind])].concat()
}

/// A database with one table: `body` holds the sealed blocks, `handles` says where they are.
fn one_table(body: Vec<u8>, handles: &[(usize, usize)]) -> Files {
    let handle = |&(at, size): &(usize, usize)| [varint(at), varint(size)].concat();
    let handles: Vec<_> = handles.iter().map(handle).collect();
    let entries: Vec<_> = handles.iter().map(|h| (&b"z"[..], &h[..])).collect();
    let index = sealed(&block(&entries), true);
    let mut footer = [vec![0, 0], handle(&(body.len(), index.len() - 5))].concat();
    footer.resize(40, 0);
    footer.extend(0xdb47_7524_8b80_fb57_u64.to_le_bytes());
    let table = [body, index, footer].concat();
    let edit = [
        vec![2, 3, 7, 0, 1],
        varint(table.len()),
        text(b"a"),
        text(b"z"),
    ]
    .concat();
    let file = |name: &str, data: Vec<u8>| (format!("{ID}/{name}"), data);
    vec![
        file("CURRENT", b"MANIFEST-000002\n".to_vec()),
        file("MANIFEST-000002", record(1, &edit)),
        file("000001.ldb", table),
        file("000003.log", Vec::new()),
    ]
}

/// An extension in the browser can write any file here.
#[test]
fn a_made_up_table_cannot_keep_the_probe_busy() {
    let inner = |key: &[u8]| [key, &[1, 1, 0, 0, 0, 0, 0, 0]].concat();
    let token = format!("\"{}\"", jwt(NOW + 60));
    let ours = sealed(&block(&[(&inner(b"token"), token.as_bytes())]), true);
    let padding = |bytes: usize| block(&[(&inner(b"big"), &vec![0; bytes])]);
    let big = sealed(&padding(7 << 20), true);
    let state = |body: Vec<u8>, handles: &[(usize, usize)]| {
        let store = one_table(body, handles);
        let started = std::time::Instant::now();
        let (auth, _) = read(&extension(), &store);
        let took = started.elapsed();
        assert!(took.as_millis() < 1000, "{took:?}");
        auth
    };
    // Where `n` copies of the big block are, and the token behind them.
    let after = |n: usize, big: &[u8]| {
        let mut handles: Vec<_> = (0..n).map(|i| (i * big.len(), big.len() - 5)).collect();
        handles.push((n * big.len(), ours.len() - 5));
        ([big.repeat(n), ours.clone()].concat(), handles)
    };

    let (body, handles) = after(1, &big);
    assert_eq!(state(body.clone(), &handles), AuthState::LoggedIn);
    // The same block a million times, and only twice.
    for times in [1_000_000, 2] {
        let mut again = vec![handles[0]; times];
        again.push(handles[1]);
        assert_eq!(state(body.clone(), &again), AuthState::Unknown);
    }
    // Backwards.
    let turned = [handles[1], handles[0]];
    assert_eq!(state(body, &turned), AuthState::Unknown);

    // Many small blocks that unpack to more than the whole budget.
    let (body, handles) = after(3, &big);
    assert_eq!(state(body, &handles), AuthState::LoggedIn);
    let (body, handles) = after(40, &big);
    assert_eq!(state(body, &handles), AuthState::Unknown);

    // One block over the limit, packed and not.
    for snappy in [true, false] {
        let (body, handles) = after(1, &sealed(&padding(9 << 20), snappy));
        assert_eq!(state(body, &handles), AuthState::Unknown, "{snappy}");
    }
}

/// The library behind `database` leaves the number of the log out of a new manifest. Chrome 159
/// does not: these are the bytes it wrote for an extension that was just installed.
#[test]
fn reads_a_new_database_of_chrome_and_not_one_without_its_log() {
    let manifest = b"\x56\xf9\xb8\xf8\x1c\0\x01\x01\x1aleveldb.BytewiseComparator\
        \xa4\x9c\x8b\xbe\x08\0\x01\x02\x03\x09\0\x03\x04\x04\0";
    let token = format!("\"{}\"", jwt(NOW + 60));
    let batch = [
        &1_u64.to_le_bytes()[..],
        &[1, 0, 0, 0, 1],
        &text(b"token"),
        &text(token.as_bytes()),
    ]
    .concat();
    let with = |log: &str| {
        let file = |name: &str, data: &[u8]| (format!("{ID}/{name}"), data.to_vec());
        let store = vec![
            file("CURRENT", b"MANIFEST-000002\n"),
            file("MANIFEST-000002", manifest),
            file(log, &record(1, &batch)),
        ];
        read(&extension(), &store).0
    };
    assert_eq!(with("000003.log"), AuthState::LoggedIn);
    // A later log does not stand in for the one that the manifest names.
    assert_eq!(with("000004.log"), AuthState::Unknown);
}

/// The manifest can name a log from before the newest one. A zero there means that there is none,
/// so a file with the number zero is not part of the database.
#[test]
fn only_an_earlier_log_that_the_manifest_names_counts() {
    let token = format!("\"{}\"", jwt(NOW + 60));
    let sign_in = [
        &1_u64.to_le_bytes()[..],
        &[1, 0, 0, 0, 1],
        &text(b"token"),
        &text(token.as_bytes()),
    ]
    .concat();
    let sign_out = [
        &9_999_u64.to_le_bytes()[..],
        &[1, 0, 0, 0, 0],
        &text(b"token"),
    ]
    .concat();
    let with = |previous: u8, earlier: &str| {
        let file = |name: &str, data: Vec<u8>| (format!("{ID}/{name}"), data);
        let store = vec![
            file("CURRENT", b"MANIFEST-000004\n".to_vec()),
            file("MANIFEST-000004", record(1, &[2, 3, 9, previous])),
            file("000003.log", record(1, &sign_in)),
            file(earlier, record(1, &sign_out)),
        ];
        read(&extension(), &store).0
    };
    assert_eq!(with(2, "000002.log"), AuthState::Unknown);
    assert_eq!(with(0, "000002.log"), AuthState::LoggedIn);
    assert_eq!(with(0, "000000.log"), AuthState::LoggedIn);
}

/// What is left of a damaged database can be from before a sign-out.
#[test]
fn a_damaged_store_is_unknown_and_an_unfinished_last_record_is_normal() {
    let signed_in = AuthState::LoggedIn;
    let token = format!("\"{}\"", jwt(NOW + 60));
    let store = database(&[(b"token", Some(token.as_bytes()))], false);
    let with = |ending: &str, change: &dyn Fn(&mut Vec<u8>)| {
        let mut store = store.clone();
        let mut files = store.iter_mut().filter(|(name, _)| name.contains(ending));
        change(&mut files.next().unwrap().1);
        assert!(files.next().is_none());
        drop(files);
        read(&extension(), &store).0
    };
    let log = |change: &dyn Fn(&mut Vec<u8>)| with(".log", change);
    assert_eq!(log(&|_| ()), signed_in);

    // Chrome is writing the last record.
    let sign_out = [
        &9_999_u64.to_le_bytes()[..],
        &[1, 0, 0, 0, 0],
        &text(b"token"),
    ]
    .concat();
    let last = record(1, &sign_out);
    assert_eq!(log(&|data| data.extend(&last)), AuthState::Unknown);
    for cut in 1..last.len() {
        assert_eq!(log(&|data| data.extend(&last[..cut])), signed_in, "{cut}");
    }
    assert_eq!(log(&|data| data.extend(record(2, &sign_out))), signed_in);
    assert_eq!(log(&|data| data.extend([0; 900])), signed_in);

    // Damage.
    let unknown = AuthState::Unknown;
    for at in [0, 4, 6, 7, 20_000] {
        assert_eq!(log(&|data| data[at] ^= 1), unknown, "byte {at}");
    }
    let empty = [0; 12];
    for bad in [
        record(9, &empty),
        record(0, &empty),
        record(3, &empty),
        record(4, &empty),
        [record(2, &empty), record(1, &empty)].concat(),
        [vec![0; 20], record(1, &empty)].concat(),
        // A batch that says it holds more, and one that holds more than it says.
        record(1, &[0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]),
        record(1, &[0; 13]),
    ] {
        assert_eq!(log(&|data| data.extend(&bad)), unknown, "{bad:?}");
    }
    assert_eq!(log(&|data| data.extend(record(1, &empty))), signed_in);

    let manifest = |change: &dyn Fn(&mut Vec<u8>)| with("MANIFEST-", change);
    assert_eq!(manifest(&|_| ()), signed_in);
    let cut = |data: &mut Vec<u8>| data.truncate(data.len() - 1);
    assert_eq!(manifest(&cut), unknown);
    assert_eq!(manifest(&|data| data[7] ^= 1), unknown);
    assert_eq!(manifest(&|data| data.extend([0; 9])), unknown);

    // The newest writes are missing, or an older log that Chrome no longer writes is cut off.
    let mut gone = store.clone();
    gone.retain(|(name, _)| !name.ends_with(".log"));
    assert_eq!(read(&extension(), &gone).0, unknown);
    let mut two = store.clone();
    two.push((format!("{ID}/999999.log"), Vec::new()));
    assert_eq!(read(&extension(), &two).0, signed_in);
    let old = two.iter_mut().find(|(name, _)| name.ends_with(".log"));
    old.unwrap().1.extend(&last[..9]);
    assert_eq!(read(&extension(), &two).0, unknown);

    // One wrong byte in a table.
    let mut table = database(&[(b"token", Some(token.as_bytes()))], true);
    assert_eq!(read(&extension(), &table).0, signed_in);
    let (_, data) = table.iter_mut().find(|(n, _)| n.ends_with(".ldb")).unwrap();
    data[40] ^= 1;
    assert_eq!(read(&extension(), &table).0, unknown);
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
