//! What the importer reads from the files of money4band, CashFactory and InternetIncome.
//! The fixtures follow each tool's own format with made-up values; see their README.
use super::*;
use axum::http::HeaderMap;

const M4B_JSON: &str =
    include_str!("../../../../../tests/fixtures/importers/money4band/user-config.json");
const M4B_JSON_TEMPLATE: &str =
    include_str!("../../../../../tests/fixtures/importers/money4band/template-user-config.json");
const M4B_ENV: &str =
    include_str!("../../../../../tests/fixtures/importers/money4band/generated.env");
const M4B_ENV_TEMPLATE: &str =
    include_str!("../../../../../tests/fixtures/importers/money4band/template.env");
const M4B_V3: &str = include_str!("../../../../../tests/fixtures/importers/money4band/v3.env");
const FACTORY: &str =
    include_str!("../../../../../tests/fixtures/importers/cashfactory/.env.sample");
const FACTORY_TEMPLATE: &str =
    include_str!("../../../../../tests/fixtures/importers/cashfactory/template.env");
const INCOME: &str =
    include_str!("../../../../../tests/fixtures/importers/internetincome/properties.conf");
const INCOME_TEMPLATE: &str =
    include_str!("../../../../../tests/fixtures/importers/internetincome/template.conf");
const INCOME_EARNAPP: &str =
    include_str!("../../../../../tests/fixtures/importers/internetincome/earnapp.txt");
const INCOME_PROXYRACK: &str =
    include_str!("../../../../../tests/fixtures/importers/internetincome/proxyrack.txt");

const DEVICE: &str = "sdk-node-0123456789abcdef0123456789abcdef";
/// Made-up values of the fixtures.
const TYPED: &str = "fake-pass-honeygain";
const RACK: &str = "fake-key-proxyrack";
const UUID: &str = "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789";

struct Preview {
    upload: Upload,
    rows: Vec<Row>,
}

impl Preview {
    fn get(&self, slug: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.public["slug"] == slug)
    }
    fn row(&self, slug: &str) -> &Row {
        self.get(slug)
            .unwrap_or_else(|| panic!("no row for {slug}"))
    }
    fn slugs(&self) -> Vec<&str> {
        self.rows.iter().map(|r| s(&r.public["slug"])).collect()
    }
    fn skipped(&self, key: &str) -> Option<&str> {
        self.upload
            .skip
            .iter()
            .find(|v| v["key"] == key)
            .map(|v| s(&v["reason"]))
    }
}

impl Row {
    fn state(&self) -> &str {
        s(&self.public["state"])
    }
    fn field(&self, key: &str) -> &Value {
        items(&self.public["fields"])
            .find(|f| f["key"] == key)
            .unwrap_or_else(|| panic!("no field {key}"))
    }
}

fn body(source: &str, files: &[(&str, &str)]) -> Value {
    let files: Vec<_> = files
        .iter()
        .map(|(name, content)| json!({"name": name, "content": content}))
        .collect();
    json!({"source": source, "files": files})
}

fn preview_with(
    source: &str,
    files: &[(&str, &str)],
    extra: &Value,
) -> std::result::Result<Preview, (u16, String)> {
    let msgs = request_messages(&HeaderMap::new());
    let plain = |(code, Json(v)): Problem| (code.as_u16(), s(&v["detail"]).to_owned());
    let mut upload = read(&body(source, files), msgs).map_err(plain)?;
    let rows = rows(&mut upload, extra, msgs).map_err(plain)?;
    Ok(Preview { upload, rows })
}

fn preview(files: &[(&str, &str)]) -> Preview {
    preview_with("auto", files, &Value::Null).unwrap_or_else(|e| panic!("refused: {e:?}"))
}

fn refusal(source: &str, files: &[(&str, &str)]) -> (u16, String) {
    match preview_with(source, files, &Value::Null) {
        Ok(_) => panic!("the files were accepted"),
        Err(refused) => refused,
    }
}

#[test]
fn each_tool_is_recognised_from_its_own_files() {
    for (content, tool) in [
        (M4B_JSON, "money4band"),
        (M4B_ENV, "money4band"),
        (M4B_V3, "money4band"),
        (FACTORY, "cashfactory"),
        (INCOME, "internetincome"),
        (INCOME_EARNAPP, "internetincome"),
        (INCOME_PROXYRACK, "internetincome"),
    ] {
        assert_eq!(preview(&[("file", content)]).upload.source, tool);
    }
}

#[test]
fn a_mix_of_tools_or_no_tool_is_refused() {
    let (code, text) = refusal("auto", &[("a", M4B_JSON), ("b", FACTORY)]);
    assert_eq!(code, 400);
    assert!(text.contains("different tools"), "{text}");

    let both = "COMPOSE_PROJECT_NAME=money4band\n_COMPOSE_PROJECT_NAME=cashfactory\n";
    let (_, text) = refusal("auto", &[(".env", both)]);
    assert!(text.contains("more than one tool"), "{text}");

    let unmarked = "HONEYGAIN_EMAIL=a@example.com\nHONEYGAIN_PASSWD=fake-pass-x\n";
    let (_, text) = refusal("auto", &[("x", unmarked)]);
    assert!(text.contains("Pick the tool"), "{text}");
    let picked = preview_with("cashfactory", &[("x", unmarked)], &Value::Null)
        .expect("the owner picked the tool");
    assert_eq!(picked.row("honeygain").state(), "ready");

    let (_, text) = refusal("money4band", &[("x", FACTORY)]);
    assert!(
        text.contains("look like CashFactory's, not money4band's"),
        "{text}"
    );
}

#[test]
fn money4band_json_lands_on_the_catalog_fields() {
    let got = preview(&[("user-config.json", M4B_JSON)]);
    assert_eq!(
        got.row("honeygain").env,
        json!({"HONEYGAIN_EMAIL": "hg@example.com", "HONEYGAIN_PASSWORD": TYPED})
    );
    assert_eq!(got.row("earnapp").env, json!({"EARNAPP_UUID": DEVICE}));
    assert_eq!(got.row("proxyrack").env["UUID"], UUID);
    assert_eq!(got.row("proxylite").env, json!({"USER_ID": "123456"}));
    for slug in ["honeygain", "earnapp", "bitping"] {
        assert_eq!(got.row(slug).state(), "ready", "{slug}");
        assert_eq!(got.row(slug).public["selected"], true, "{slug}");
    }
    let off = &got.row("earnfm").public;
    assert_eq!(
        (&off["state"], &off["selected"], &off["off_in_source"]),
        (&json!("ready"), &json!(false), &json!(true)),
        "an app switched off in the old tool is offered, not ticked"
    );
    let myst = got.row("mysterium");
    assert_eq!(myst.state(), "ready");
    assert!(s(&myst.public["reason"]).contains("new identity"));

    let number = M4B_JSON.replace("\"123456\"", "123456");
    assert_ne!(number, M4B_JSON);
    assert_eq!(
        preview(&[("user-config.json", number.as_str())])
            .row("proxylite")
            .env["USER_ID"],
        "123456",
        "an id written as a JSON number"
    );

    // JSON holds what the user typed. Only a shell or Compose would expand it.
    let dollar = M4B_JSON.replace("fake-pass-honeygain", "fake-pass-$dollar");
    assert_eq!(
        preview(&[("user-config.json", dollar.as_str())])
            .row("honeygain")
            .env["HONEYGAIN_PASSWORD"],
        "fake-pass-$dollar"
    );
}

#[test]
fn a_service_that_cannot_run_is_refused_with_its_reason() {
    let got = preview(&[("user-config.json", M4B_JSON)]);
    for (slug, state) in [
        ("proxybase", "unusable"),
        ("grass", "unusable"),
        ("peer2profit", "not_deployable"),
        ("iproyal", "not_deployable"),
        ("repocket", "not_deployable"),
    ] {
        let row = got.row(slug);
        assert_eq!(row.state(), state, "{slug}");
        assert_eq!(row.public["selected"], false, "{slug}");
        assert_ne!(row.public["reason"], "", "{slug}");
        assert_eq!(row.public["fields"], json!([]), "{slug}");
        assert_eq!(row.env, json!({}), "{slug} keeps no value of the old login");
    }
}

#[test]
fn what_is_left_out_is_listed_by_name() {
    let got = preview(&[("user-config.json", M4B_JSON)]);
    assert!(got.skipped("antgain").unwrap().contains("no such service"));
    assert!(got.skipped("proxies").unwrap().contains("Fleet page"));
    assert!(got.skipped("device_info").is_some());
    assert!(
        got.skipped("notifications").is_none(),
        "a block that is switched off is not news"
    );
    assert!(got.upload.notices[0].starts_with("Stop money4band first"));
    assert!(got.upload.notices[1].contains("Proxies section of the Fleet page"));

    let env = preview(&[(".env", M4B_ENV)]);
    let keys: Vec<_> = env.upload.skip.iter().map(|v| s(&v["key"])).collect();
    assert_eq!(
        keys,
        ["DEVICE_NAME"],
        "the sample proxy URL is not a proxy the user set"
    );
    assert_eq!(env.upload.notices.len(), 1);
}

#[test]
fn money4band_env_files_of_both_versions_map_like_the_json() {
    let got = preview(&[(".env", M4B_ENV)]);
    assert_eq!(
        got.row("honeygain").env["HONEYGAIN_PASSWORD"],
        "fake-pass-honeygain"
    );
    assert_eq!(got.row("mysterium").state(), "ready");

    let v3 = preview(&[(".env", M4B_V3)]);
    assert_eq!(
        v3.row("honeygain").env["HONEYGAIN_PASSWORD"],
        "fake-pass-honeygain"
    );
    assert_eq!(v3.row("earnapp").env["EARNAPP_UUID"], DEVICE);
    assert_eq!(v3.row("proxyrack").env["UUID"], UUID);
    assert_eq!(
        v3.row("bitping").env["BITPING_PASSWORD"],
        "fake-pass-bitping"
    );
    assert!(
        v3.get("mysterium").is_none(),
        "the 3.x template always holds the dashboard port"
    );
}

#[test]
fn a_command_in_a_value_is_never_imported() {
    for injected in ["fake-$(whoami)", "`id`", "$HOME", "\"a$(id)\""] {
        let text = M4B_V3.replace(
            "BITPING_PASSWD=fake-pass-bitping",
            &format!("BITPING_PASSWD={injected}"),
        );
        let got = preview(&[(".env", text.as_str())]);
        let row = got.row("bitping");
        assert_eq!(
            row.field("BITPING_PASSWORD")["state"],
            "retype",
            "{injected}"
        );
        assert!(row.env.get("BITPING_PASSWORD").is_none(), "{injected}");
        assert_eq!(row.state(), "missing_fields", "{injected}");
        assert_eq!(row.public["selected"], false, "{injected}");
    }
}

#[test]
fn an_untouched_template_imports_nothing_and_a_filled_app_comes_in_alone() {
    for (name, content) in [
        ("user-config.json", M4B_JSON_TEMPLATE),
        (".env", M4B_ENV_TEMPLATE),
        (".env", FACTORY_TEMPLATE),
        ("properties.conf", INCOME_TEMPLATE),
    ] {
        assert!(preview(&[(name, content)]).slugs().is_empty(), "{name}");
    }
    let json = M4B_JSON_TEMPLATE.replace(
        r#""enabled": false, "email": "yourHONEYGAINMail""#,
        r#""enabled": true, "email": "hg@example.com""#,
    );
    assert_ne!(json, M4B_JSON_TEMPLATE);
    assert_eq!(
        preview(&[("user-config.json", json.as_str())]).slugs(),
        ["honeygain"]
    );

    let env = M4B_ENV_TEMPLATE
        .replace("yourHONEYGAINMail", "hg@example.com")
        .replace("yourHONEYGAINPw", "fake-pass-x");
    let got = preview(&[(".env", env.as_str())]);
    assert_eq!(got.slugs(), ["honeygain"]);
    assert_eq!(got.row("honeygain").public["selected"], true);

    // Grass has no field CashPilot reads, so only its raw values show it was set up.
    let grass = M4B_JSON_TEMPLATE.replace(
        r#""email": "yourGRASSMail""#,
        r#""email": "gr@example.com""#,
    );
    assert_ne!(grass, M4B_JSON_TEMPLATE);
    let got = preview(&[("user-config.json", grass.as_str())]);
    assert_eq!(got.slugs(), ["grass"]);
    assert_eq!(got.row("grass").state(), "unusable");
}

#[test]
fn a_row_that_needs_a_value_starts_unticked() {
    let half = "COMPOSE_PROJECT_NAME=money4band\nHONEYGAIN_EMAIL=hg@example.com\n\
                HONEYGAIN_PASSWD=yourHONEYGAINPw\n";
    let got = preview(&[(".env", half)]);
    let row = got.row("honeygain");
    assert_eq!(row.field("HONEYGAIN_PASSWORD")["state"], "placeholder");
    assert_eq!(row.state(), "missing_fields");
    assert_eq!(row.public["selected"], false);

    let wrong = M4B_JSON.replace(DEVICE, "not-a-key");
    let files = [("user-config.json", wrong.as_str())];
    let got = preview(&files);
    let row = got.row("earnapp");
    assert_eq!(row.state(), "invalid");
    assert_eq!(row.public["selected"], false);
    assert_eq!(row.field("EARNAPP_UUID")["value"], "not-a-key");
    assert_eq!(row.env, json!({}));
    assert_eq!(got.row("honeygain").public["selected"], true);

    let typed = preview_with(
        "auto",
        &files,
        &json!({"earnapp": {"EARNAPP_UUID": DEVICE}}),
    )
    .unwrap();
    assert_eq!(typed.row("earnapp").state(), "ready");
    assert_eq!(typed.row("earnapp").public["selected"], true);
}

#[test]
fn cashfactory_quotes_and_comments_are_read_like_compose_reads_them() {
    let got = preview(&[(".env", FACTORY)]);
    assert_eq!(got.row("earnapp").env["EARNAPP_UUID"], DEVICE);
    assert_eq!(
        got.row("honeygain").env["HONEYGAIN_PASSWORD"],
        "fake-pass-honeygain"
    );
    assert_eq!(
        got.row("traffmonetizer").env["TRAFFMONETIZER_TOKEN"],
        "fake-token-traffmonetizer"
    );
    assert_eq!(got.row("earnfm").env["EARNFM_TOKEN"], "fake-token-earnfm");
}

#[test]
fn internetincome_settings_and_state_files_map_together() {
    let got = preview(&[
        ("properties.conf", INCOME),
        ("earnapp.txt", INCOME_EARNAPP),
        ("proxyrack.txt", INCOME_PROXYRACK),
    ]);
    assert_eq!(got.row("earnapp").env, json!({"EARNAPP_UUID": DEVICE}));
    assert_eq!(
        got.row("proxyrack").env,
        json!({"API_KEY": RACK, "UUID": UUID})
    );
    assert_eq!(
        got.row("proxybase").env,
        json!({"ID": "fake-token-proxybase"})
    );
    assert_eq!(got.row("mysterium").state(), "ready");
    // Single quotes keep the dollar. Without them the shell would have expanded it.
    assert_eq!(
        got.row("traffmonetizer").env["TRAFFMONETIZER_TOKEN"],
        "fake-token-$dollar"
    );
    assert_eq!(
        got.row("honeygain").field("HONEYGAIN_PASSWORD")["state"],
        "retype"
    );
    assert!(
        got.upload
            .notices
            .iter()
            .any(|n| n.contains("earnapp.txt lists 1 more device"))
    );
    assert!(got.rows.iter().all(|r| {
        !r.public.to_string().contains("fedcba") && !r.env.to_string().contains("fedcba")
    }));

    let alone = preview(&[("properties.conf", INCOME)]);
    assert_eq!(alone.row("proxyrack").field("UUID")["state"], "missing");
    assert_eq!(alone.row("proxyrack").state(), "missing_fields");

    let off = preview(&[("properties.conf", INCOME_TEMPLATE)]);
    let keys: Vec<_> = off.upload.skip.iter().map(|v| s(&v["key"])).collect();
    assert_eq!(keys, ["DEVICE_NAME"]);

    let on = preview_with(
        "internetincome",
        &[("properties.conf", "EARNAPP=true\nREPOCKET_API=\n")],
        &Value::Null,
    )
    .unwrap();
    assert_eq!(on.row("earnapp").state(), "missing_fields");
    assert!(s(&on.row("earnapp").public["reason"]).contains("earnapp.txt"));
}

#[test]
fn an_unmarked_file_is_read_by_the_shell_rules_of_the_tool_beside_it() {
    let text = "HONEYGAIN_EMAIL=a@example.com\nHONEYGAIN_PASSWORD=p\\@ss~x\n";
    for source in ["auto", "internetincome"] {
        let got = preview_with(
            source,
            &[("properties.conf", text), ("earnapp.txt", INCOME_EARNAPP)],
            &Value::Null,
        )
        .unwrap();
        let row = got.row("honeygain");
        assert_eq!(
            row.field("HONEYGAIN_PASSWORD")["state"],
            "retype",
            "{source}"
        );
        assert!(row.env.get("HONEYGAIN_PASSWORD").is_none(), "{source}");
    }
}

#[test]
fn a_proxies_file_is_named_and_none_of_it_is_kept() {
    let list = "socks5://user:fake-pass@192.0.2.1:1080\nhttp://192.0.2.2:8080\n";
    let got = preview(&[("earnapp.txt", INCOME_EARNAPP), ("proxies.txt", list)]);
    assert!(got.skipped("proxies.txt").unwrap().contains("Proxies"));
    assert!(!json!(got.upload.skip).to_string().contains("fake-pass"));
    assert!(!json!(got.upload.env).to_string().contains("fake-pass"));

    for line in [
        "socks5://",
        "://192.0.2.1:1080",
        "HTTP://192.0.2.1",
        "http://a b",
    ] {
        let got = preview_with("internetincome", &[("proxies.txt", line)], &Value::Null).unwrap();
        assert!(got.skipped("proxies.txt").is_none(), "{line}");
    }
}

#[test]
fn a_value_is_read_or_marked_for_retyping() {
    for (raw, shell, expected) in [
        ("plain", false, "plain"),
        ("'sin$gle'", false, "sin$gle"),
        ("'sin$gle'", true, "sin$gle"),
        ("\"dou ble\"", false, "dou ble"),
        ("value # comment", false, "value"),
        ("'quoted' # comment", true, "quoted"),
        ("pa#ss", false, "pa#ss"),
        ("", false, ""),
    ] {
        assert_eq!(env_value(raw, shell), json!(expected), "{raw}");
    }
    for (raw, shell) in [
        ("$(id)", false),
        ("pre$VAR", false),
        ("`id`", false),
        ("\"has $VAR\"", false),
        ("\"back\\slash\"", false),
        ("'unterminated", false),
        ("'it'\\''s'", true),
        ("a*b", true),
        ("semi;colon", true),
        ("back\\slash", true),
    ] {
        assert_eq!(env_value(raw, shell), Value::Null, "{raw}");
    }
}

#[test]
fn a_placeholder_is_told_from_a_real_value() {
    for text in [
        "",
        "  ",
        "<email>",
        "sdk-node-<md5sum>",
        "yourHONEYGAINMail",
        "sdk-node-yourEARNAPPDeviceUUID",
    ] {
        assert!(placeholder(text), "{text:?}");
    }
    for text in ["hg@example.com", "your-own-pass", "123456"] {
        assert!(!placeholder(text), "{text:?}");
    }
}

#[test]
fn no_secret_is_in_a_field_the_browser_sees() {
    for content in [M4B_JSON, M4B_ENV, FACTORY, INCOME] {
        let got = preview(&[("file", content)]);
        let mut secrets = 0;
        for row in &got.rows {
            for field in items(&row.public["fields"]).filter(|f| f["secret"] == true) {
                secrets += 1;
                assert!(field.get("value").is_none(), "{field}");
            }
            assert!(!row.public.to_string().contains("fake-pass"));
        }
        assert!(secrets > 0);
    }
}

#[test]
fn a_value_the_service_cannot_take_is_not_imported() {
    let conf = |password: Value| {
        json!({"apps": {"honeygain": {"enabled": true, "email": "a@example.com", "password": password}}})
            .to_string()
    };
    let nul = conf(json!("a\0b"));
    assert!(nul.contains("\\u0000") && !nul.contains('\0'));
    for (password, state) in [
        (nul, "invalid"),
        (conf(json!("x".repeat(5000))), "retype"),
        (conf(json!({"x": 1})), "missing"),
    ] {
        let got = preview(&[("user-config.json", password.as_str())]);
        let row = got.row("honeygain");
        assert_eq!(row.field("HONEYGAIN_PASSWORD")["state"], state);
        assert!(row.env.get("HONEYGAIN_PASSWORD").is_none());
        assert_ne!(row.state(), "ready");
    }
    let odd = json!({"apps": {"earnapp": "nope", "honeygain": {"enabled": true, "email": ["a"]}}});
    let got = preview(&[("user-config.json", odd.to_string().as_str())]);
    assert_eq!(got.slugs(), ["honeygain"]);
    assert_eq!(got.row("honeygain").env, json!({}));
}

#[test]
fn a_windows_file_and_odd_lines_are_read() {
    for text in [
        "\u{feff}_COMPOSE_PROJECT_NAME=cashfactory\r\nPACKETSTREAM_CID=FakeCid1\r\n",
        "_COMPOSE_PROJECT_NAME=cashfactory\nnot a setting\n1BAD=x\n=x\nexport PACKETSTREAM_CID=FakeCid1\n",
    ] {
        assert_eq!(
            preview(&[(".env", text)]).row("packetstream").env,
            json!({"CID": "FakeCid1"})
        );
    }
}

#[test]
fn a_file_that_is_no_config_file_is_refused() {
    let deep = |n: usize| format!("{}1{}", "{\"a\":".repeat(n), "}".repeat(n));
    let keys: Map<String, Value> = (0..1200).map(|i| (format!("k{i}"), json!(1))).collect();
    for (content, code, says) in [
        ("x".repeat(65537), 413, "more than 64 KiB"),
        ("\n".repeat(6000), 400, "more than 5000 lines"),
        (
            format!("A={}", "x".repeat(9000)),
            400,
            "a line longer than 8 KiB",
        ),
        ("A=1\0".into(), 400, "not a text file"),
        (deep(25), 400, "nested too deeply"),
        (deep(1000), 400, "not valid JSON"),
        (
            serde_json::to_string_pretty(&keys).unwrap(),
            400,
            "more than 1000 keys",
        ),
        ("{".into(), 400, "not valid JSON"),
    ] {
        let (got, text) = refusal("money4band", &[("f", content.as_str())]);
        assert_eq!(got, code, "{text}");
        assert!(text.contains(says), "expected {says:?}: {text}");
    }
    let half = "A=1\n".repeat(4500).replace("A=1", "A=12345678");
    let (code, _) = refusal("money4band", &[("a", half.as_str()), ("b", half.as_str())]);
    assert_eq!(code, 413, "the limit counts all files together");
    let (code, text) = refusal("money4band", &[("f", "A=1"); 5]);
    assert_eq!(code, 400);
    assert!(text.contains("At most 4 files"), "{text}");
}

#[test]
fn a_cut_off_json_file_names_the_place_and_the_way_out() {
    let cut = "{\n  \"apps\": {\n    \"honeygain\": {\"enabled\": true},\n";
    let (code, text) = refusal("auto", &[("user-config.json", cut)]);
    assert_eq!(code, 400);
    assert!(
        text.starts_with("user-config.json is not valid JSON"),
        "{text}"
    );
    assert!(text.contains("line 4, column 1"), "{text}");
    assert!(text.contains("copy the whole file again"), "{text}");
}

#[test]
fn an_encrypted_money4band_file_is_refused_with_how_to_decrypt_it() {
    // Small, past the line limit, and with a line end: all get the same answer.
    for (size, end) in [(200, ""), (9000, ""), (200, "\n")] {
        let token = format!("M4B_ENCRYPTED:gAAAAAB{}=={end}", "A".repeat(size));
        for source in ["auto", "money4band", "cashfactory"] {
            let (code, text) = refusal(
                source,
                &[("user-config.json", token.as_str()), (".env", M4B_ENV)],
            );
            assert_eq!(code, 400);
            assert!(
                text.starts_with("user-config.json is an encrypted money4band 5.0 file."),
                "{text}"
            );
            assert!(text.contains("`./Money4Band-linux-amd64 config edit`"));
            assert!(text.contains("`python run.py config edit`"));
            assert!(!text.contains("gAAAAAB"));
        }
    }
}

#[test]
fn a_broken_file_list_is_refused() {
    let msgs = request_messages(&HeaderMap::new());
    for files in [
        Value::Null,
        json!([]),
        json!("x"),
        json!([1]),
        json!([{"name": "a"}]),
        json!([{"name": "a", "content": 3}]),
    ] {
        let Err((code, _)) = read(&json!({"files": files}), msgs) else {
            panic!("accepted {files}");
        };
        assert_eq!(code, StatusCode::BAD_REQUEST);
    }
    let (code, text) = refusal("other", &[("f", M4B_JSON)]);
    assert_eq!((code, text.as_str()), (400, "Unknown tool."));
}

#[test]
fn the_mapping_names_only_services_fields_and_logins_that_exist() {
    let mut markers = BTreeMap::new();
    let mut apps = 0;
    for (tool, spec) in fields(&SOURCES["tools"]) {
        let guide = match tool.as_str() {
            "money4band" => include_str!("../../../../../docs/migrate/money4band.md"),
            "cashfactory" => include_str!("../../../../../docs/migrate/cashfactory.md"),
            "internetincome" => include_str!("../../../../../docs/migrate/internetincome.md"),
            _ => panic!("no guide for {tool}"),
        };
        for key in items(&spec["markers"]["keys"]) {
            let other = markers.insert(s(key), tool);
            assert_eq!(other, None, "{} marks {tool} too", s(key));
        }
        for (app, conf) in fields(&spec["apps"]) {
            apps += 1;
            assert!(
                guide.contains(&format!("`{app}`")),
                "{tool}.md misses {app}"
            );
            let slug = s(&conf["slug"]);
            let svc = load_catalog()
                .get(slug)
                .unwrap_or_else(|| panic!("{tool}.{app}: no service {slug}"));
            for (key, _) in fields(&conf["fields"]) {
                let var = items(&svc.data()["docker"]["env"])
                    .find(|v| v["key"] == key.as_str())
                    .unwrap_or_else(|| panic!("{tool}.{app}: {slug} has no {key}"));
                assert!(
                    var["port_range"].is_null(),
                    "{key}: the preview does not check a port range"
                );
            }
        }
    }
    assert!(apps > 30);
    for (slug, mapping) in fields(&SOURCES["collector_links"]) {
        let args = cashpilot_collectors_live::collector_args(slug).unwrap();
        let env = &load_catalog().get(slug).unwrap().data()["docker"]["env"];
        for (key, arg) in fields(mapping) {
            assert!(items(env).any(|v| v["key"] == key.as_str()), "{slug} {key}");
            assert!(
                args.iter().any(|a| a.trim_start_matches('?') == s(arg)),
                "{slug} {arg}"
            );
        }
    }
}
