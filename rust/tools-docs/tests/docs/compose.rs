//! What the compose files and the app store packages give the server, and what the pages say of them.
use cashpilot_tools_docs::{flat, re, read};
use serde_norway::Value;
use std::collections::{BTreeMap, BTreeSet};

fn yaml(text: &str) -> Value {
    serde_norway::from_str(text).expect("YAML")
}

fn list(value: &Value) -> Vec<&str> {
    value
        .as_sequence()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// The volume that `service` has at `target`.
fn volume<'a>(doc: &'a Value, service: &str, target: &str) -> Option<&'a str> {
    list(&doc["services"][service]["volumes"])
        .into_iter()
        .find_map(|line| {
            let mut parts = line.split(':');
            let name = parts.next()?;
            (parts.next() == Some(target)).then_some(name)
        })
}

/// The worker can start any container on its machine, so it must not read the server's `/data`: the
/// database and the key of every stored password. Both need `/fleet`, which holds the enrollment key.
fn boundary_problems(text: &str) -> Vec<&'static str> {
    let doc = yaml(text);
    let (ui, worker) = ("cashpilot-ui", "cashpilot-worker");
    let mounts = |service: &str| list(&doc["services"][service]["volumes"]).join(" ");
    let data = [volume(&doc, ui, "/data"), volume(&doc, worker, "/data")];
    let fleet = [volume(&doc, ui, "/fleet"), volume(&doc, worker, "/fleet")];
    let declared = |name: &Option<&str>| name.is_some_and(|n| doc["volumes"].get(n).is_some());
    [
        (data[0] == data[1], "one /data for both"),
        (!data.iter().all(declared), "a /data volume is not declared"),
        (
            !mounts(worker).contains("/run/cashpilot-docker"),
            "the worker does not reach Docker",
        ),
        (
            [
                "docker.sock",
                "cashpilot_docker_api",
                "/run/cashpilot-docker",
            ]
            .iter()
            .any(|way| mounts(ui).contains(way)),
            "the server reaches Docker",
        ),
        (
            fleet[0].is_none() || fleet[0] != fleet[1],
            "/fleet is not shared",
        ),
    ]
    .into_iter()
    .filter_map(|(wrong, what)| wrong.then_some(what))
    .collect()
}

#[test]
fn the_worker_cannot_read_the_servers_data() {
    let text = read("docker-compose.yml");
    assert_eq!(boundary_problems(&text), [""; 0]);
    for (from, to, problem) in [
        (
            "cashpilot_worker_data_owned:/data",
            "cashpilot_data:/data",
            "one /data for both",
        ),
        (
            "cashpilot_worker_data_owned:/data",
            "typo:/data",
            "a /data volume is not declared",
        ),
        (
            "- cashpilot_data:/data",
            "- cashpilot_data:/data\n      - /var/run/docker.sock:/var/run/docker.sock",
            "the server reaches Docker",
        ),
        (
            "- cashpilot_docker_api:/run/cashpilot-docker\n      # SEPARATE",
            "# SEPARATE",
            "the worker does not reach Docker",
        ),
        (
            "- cashpilot_worker_data_owned:/data\n      - cashpilot_fleet_owned:/fleet",
            "- cashpilot_worker_data_owned:/data\n      - other:/fleet",
            "/fleet is not shared",
        ),
    ] {
        let broken = text.replacen(from, to, 1);
        assert_ne!(broken, text, "{from} is gone");
        assert_eq!(boundary_problems(&broken), [problem]);
    }
}

/// A boundary that nobody explains is one that the next person removes.
#[test]
fn the_reason_for_two_data_volumes_is_written_down() {
    let compose = read("docker-compose.yml");
    assert!(compose.contains("SEPARATE FROM THE UI'S /data"));
    assert!(compose.to_lowercase().contains("docker socket"));
    let fleet = read("docs/fleet.md");
    for text in [
        "## Why the UI and worker have separate data directories",
        "cashpilot_worker_data",
        "root on the host",
    ] {
        assert!(fleet.contains(text), "docs/fleet.md: {text}");
    }
}

// --- A setting that the docs put in .env must reach the server.

const SETTINGS: [&str; 3] = [
    "CASHPILOT_READONLY_API_KEY",
    "CASHPILOT_METRICS_ENABLED",
    "CASHPILOT_METRICS_TOKEN",
];

fn environment(service: &Value) -> BTreeMap<String, String> {
    let env = &service["environment"];
    let pair = |(key, value): (&str, String)| (key.to_owned(), value);
    match env.as_mapping() {
        Some(map) => map
            .iter()
            .map(|(key, value)| {
                let value = value
                    .as_str()
                    .map_or_else(|| format!("{value:?}"), str::to_owned);
                pair((key.as_str().expect("a name"), value))
            })
            .collect(),
        None => list(env)
            .into_iter()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| pair((key, value.to_owned())))
            .collect(),
    }
}

/// The server reads the whole .env. Its own settings are not for the worker.
fn env_file_problems(text: &str) -> Vec<String> {
    let doc = yaml(text);
    let mut wrong = Vec::new();
    if doc["services"]["cashpilot-ui"]["env_file"] != yaml("[{path: .env, required: false}]") {
        wrong.push("cashpilot-ui does not read .env".to_owned());
    }
    let worker = environment(&doc["services"]["cashpilot-worker"]);
    assert!(worker.contains_key("DOCKER_HOST"), "the worker's settings");
    wrong.extend(
        SETTINGS
            .into_iter()
            .chain(["CASHPILOT_ADMIN_API_KEY", "CASHPILOT_NTFY_URL"])
            .filter(|name| worker.contains_key(*name))
            .map(str::to_owned),
    );
    wrong
}

#[test]
fn the_server_gets_every_setting_of_the_env_file() {
    for file in ["docker-compose.yml", "docker-compose.build.yml"] {
        let text = read(file);
        assert_eq!(env_file_problems(&text), [""; 0], "{file}");
        let broken = text.replacen("env_file:", "x-env-file:", 1).replacen(
            "- DOCKER_HOST=",
            "- CASHPILOT_METRICS_TOKEN=x\n      - DOCKER_HOST=",
            1,
        );
        assert_eq!(
            env_file_problems(&broken),
            ["cashpilot-ui does not read .env", "CASHPILOT_METRICS_TOKEN"]
        );
    }
}

#[test]
fn casaos_passes_and_shows_every_setting() {
    let doc = yaml(&read(
        "contrib/app-stores/casaos/CashPilot/docker-compose.yml",
    ));
    let ui = &doc["services"]["cashpilot-ui"];
    let shown: Vec<_> = ui["x-casaos"]["envs"]
        .as_sequence()
        .expect("the form of CasaOS")
        .iter()
        .filter_map(|field| field["container"].as_str())
        .collect();
    for name in SETTINGS {
        assert!(
            environment(ui).contains_key(name),
            "CasaOS does not pass {name}"
        );
        assert!(shown.contains(&name), "CasaOS shows no field for {name}");
    }
}

#[test]
fn runtipi_passes_and_shows_every_setting_and_offers_the_update() {
    let folder = "contrib/app-stores/runtipi/cashpilot";
    let doc = yaml(&read(&format!("{folder}/docker-compose.yml")));
    let env = environment(&doc["services"]["cashpilot-ui"]);
    let config: serde_json::Value =
        serde_json::from_str(&read(&format!("{folder}/config.json"))).expect("config.json");
    let fields = config["form_fields"].as_array().expect("form_fields");
    for name in SETTINGS {
        let passed = re(&format!(r"^\$\{{{name}(:-[^}}]*)?\}}$"));
        let value = env.get(name).map_or("", String::as_str);
        assert!(passed.is_match(value), "Runtipi passes {name} as {value}");
        assert!(
            fields
                .iter()
                .any(|field| field["env_variable"] == name && field["required"] == false),
            "Runtipi has no optional field for {name}"
        );
    }
    // Runtipi offers an update only when the version rises, and version 5 had no such fields.
    assert!(config["tipi_version"].as_u64() > Some(5));
    assert!(config["updated_at"].as_u64() > Some(1_795_707_945_625));
}

#[test]
fn the_unraid_template_shows_every_setting() {
    let text = read("unraid/cashpilot.xml");
    let shown: BTreeSet<_> = re(r"<Config\b[^>]*>")
        .find_iter(&text)
        .filter(|field| field.as_str().contains(r#"Type="Variable""#))
        .filter_map(|field| {
            Some(re(r#"\bTarget="([^"]*)""#).captures(field.as_str())?[1].to_owned())
        })
        .collect();
    for name in SETTINGS {
        assert!(shown.contains(name), "no field for {name}");
    }
}

#[test]
fn the_metrics_guide_turns_metrics_on_in_the_env_file() {
    let guide = read("docs/guides/prometheus-metrics.md");
    assert!(guide.contains("CASHPILOT_METRICS_ENABLED=true"));
    assert!(guide.contains("CASHPILOT_METRICS_TOKEN"));
    // The environment in the compose files is a list, so a line in this form breaks the file.
    assert!(!guide.contains(r#"CASHPILOT_METRICS_ENABLED: "true""#));
}

// --- docs/getting-started.md describes what the compose file starts.

const PAGE: &str = "docs/getting-started.md";

/// What the container table leaves out: a container, or a port that the server publishes.
fn missing_from_the_table(compose: &str, page: &str) -> Vec<String> {
    let doc = yaml(compose);
    let services = doc["services"].as_mapping().expect("services");
    let (_, table) = page
        .split_once("| Container | Port | Purpose |")
        .expect("the container table");
    let table = table.split("\n\n").next().unwrap_or_default();
    let mut missing = Vec::new();
    for (key, service) in services {
        let name = service["container_name"]
            .as_str()
            .or(key.as_str())
            .expect("a name");
        let Some(row) = table
            .lines()
            .find(|row| row.contains(&format!("**{name}**")))
        else {
            missing.push(name.to_owned());
            continue;
        };
        if name == "cashpilot-ui" {
            let cell = row.split('|').nth(2).unwrap_or_default();
            // In "${ADDRESS:-127.0.0.1}:${PORT:-8080}:8080" the first number is the port.
            let port = re(r"\$\{[A-Z_]+:-(\d+)\}");
            let ports: Vec<_> = list(&service["ports"])
                .into_iter()
                .map(|line| port.captures(line).expect("a port")[1].to_owned())
                .collect();
            assert!(!ports.is_empty(), "the server publishes no port");
            missing.extend(ports.into_iter().filter(|port| !cell.contains(port)));
        }
    }
    missing
}

#[test]
fn the_table_lists_every_container_and_every_port_of_the_server() {
    let (compose, page) = (read("docker-compose.yml"), read(PAGE));
    assert_eq!(missing_from_the_table(&compose, &page), [""; 0]);
    let more = compose.replacen(
        r#"    ports:
"#,
        "    ports:\n      - \"${CASHPILOT_BIND_ADDR:-127.0.0.1}:${CASHPILOT_FLEET_PORT:-9443}:8443\"\n",
        1,
    );
    assert_eq!(missing_from_the_table(&more, &page), ["9443"]);
    let more = compose.replacen(
        "services:\n",
        "services:\n  cashpilot-new:\n    image: x\n",
        1,
    );
    assert_eq!(missing_from_the_table(&more, &page), ["cashpilot-new"]);
}

/// A copy of the compose file on the page went stale: it published the worker's port.
#[test]
fn the_quick_start_includes_the_compose_file_itself() {
    assert!(read(PAGE).contains(r#"--8<-- "docker-compose.yml""#));
    let site = cashpilot_tools_docs::site();
    let include = &site["markdown_extensions"]["pymdownx.snippets"];
    assert_eq!(include["check_paths"].as_bool(), Some(true));
}

/// Where the shipped compose files are less safe than the pages promise.
fn exposed(text: &str) -> Vec<&'static str> {
    let doc = yaml(text);
    let (ui, worker) = (
        &doc["services"]["cashpilot-ui"],
        &doc["services"]["cashpilot-worker"],
    );
    let ports = ["${CASHPILOT_BIND_ADDR:-127.0.0.1}:${CASHPILOT_UI_PORT:-8080}:8080"];
    let latest = re(r"image:\s*drumsergio/\S+:latest");
    [
        (list(&ui["ports"]) != ports, "the ports of the server"),
        (
            !worker["ports"].is_null() || list(&worker["expose"]) != ["8081"],
            "the worker's port is published",
        ),
        (latest.is_match(text), "an image has the tag latest"),
    ]
    .into_iter()
    .filter_map(|(wrong, what)| wrong.then_some(what))
    .collect()
}

#[test]
fn the_shipped_compose_files_publish_only_the_server_and_only_on_this_machine() {
    for file in ["docker-compose.yml", "docker-compose.build.yml"] {
        let text = read(file);
        assert_eq!(exposed(&text), [""; 0], "{file}");
        let broken = text
            .replace("${CASHPILOT_BIND_ADDR:-127.0.0.1}:", "")
            .replacen(
                "    expose:\n      - \"8081\"",
                "    ports:\n      - \"8081:8081\"",
                1,
            )
            .replacen(
                "image: drumsergio/cashpilot:",
                "image: drumsergio/cashpilot:latest #",
                1,
            );
        assert_eq!(exposed(&broken).len(), 3, "{file}");
    }
}

#[test]
fn the_prerequisites_say_what_the_reader_needs() {
    let compose = read("docker-compose.yml");
    let needed = re(r"Needs Docker\s+(?:#\s+)?Compose (\d+\.\d+\.\d+) or newer");
    let needed = &needed
        .captures(&compose)
        .expect("the Compose version it needs")[1];
    let page = read(PAGE);
    let (before, _) = page.split_once("## Quick Start").expect("Quick Start");
    for text in [
        needed,
        "docker compose version",
        "One CashPilot Club per Docker host",
        "https://docs.docker.com/compose/install/linux/",
        "brew install docker-compose",
        "~/.docker/cli-plugins/docker-compose",
    ] {
        assert!(before.contains(text), "{PAGE}: {text}");
    }
    for file in ["docker-compose.yml", "docker-compose.worker.yml"] {
        assert!(
            read(file).contains("ONE CashPilotClub per Docker host"),
            "{file}"
        );
    }
}

/// Every place that tells the reader to change the image tags also says what to read and the order.
#[test]
fn a_move_to_a_newer_series_reads_upgrading_and_starts_with_the_server() {
    let says_it = |text: &str| {
        let text = flat(text);
        text.contains("UPGRADING.md") && text.contains("UI host first")
    };
    let page = read(PAGE);
    let (_, section) = page
        .split_once("### Pinning a specific version")
        .expect("the section");
    let (section, _) = section
        .split_once("### Automating updates")
        .expect("its end");
    assert!(says_it(section), "{PAGE}");

    let compose = read("docker-compose.yml");
    let (before, after) = compose
        .split_once("edit the tags")
        .expect("the note on the tags");
    let near: String = before
        .chars()
        .rev()
        .take(300)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let near = near + &after.chars().take(300).collect::<String>();
    assert!(says_it(&near), "docker-compose.yml");

    let english: BTreeMap<String, String> =
        serde_json::from_str(&read("app/i18n/en.json")).expect("en.json");
    for (key, page) in [
        ("app.update.behind_note", "app/static/js/app.js"),
        (
            "settings.about.learn_body_html",
            "app/templates/settings.html",
        ),
    ] {
        assert!(read(page).contains(key), "{page} does not show {key}");
        assert!(english[key].contains("editing the image tags"), "{key}");
    }
    let wrong: Vec<_> = english
        .iter()
        .filter(|(_, text)| text.contains("editing the image tags") && !says_it(text))
        .map(|(key, _)| key)
        .collect();
    assert_eq!(wrong, [""; 0]);
    assert!(!says_it(
        "Moving to it means editing the image tags in your compose file."
    ));
}

/// CASHPILOT_PORT changes only the address that a worker reports. The image fixes the port itself.
#[test]
fn no_page_calls_the_reported_port_the_listen_port() {
    let image = read("rust/packaging/docker/Dockerfile.worker");
    assert!(image.contains(r#""--port", "8081""#));
    for page in ["README.md", PAGE, "docs/fleet.md"] {
        let text = read(page);
        assert!(
            !text.contains("Mini-UI/API port the worker listens on"),
            "{page}"
        );
        assert!(
            !text.contains("CASHPILOT_PORT") || text.contains("advertises"),
            "{page}"
        );
    }
}

#[test]
fn the_security_page_forbids_the_port_and_names_no_gap_that_is_closed() {
    let page = read("docs/security-defaults.md");
    assert!(page.contains("Never publish port 8081"));
    assert!(!page.contains("Known gap"));
}

/// The steps that delete old images must leave the reader a way back.
#[test]
fn the_image_cleanup_keeps_the_way_back_and_explains_the_refusal() {
    let text = read(PAGE);
    let (_, section) = text
        .split_once("### Cleaning up old images")
        .expect("the section");
    let section = section.split("\n## ").next().unwrap_or_default();
    let first = flat(section.split("**Step 2").next().unwrap_or_default());
    let section = flat(section);
    for text in [
        "security-defaults.md#docker-socket-proxy",
        "the tag you ran before it",
        "/var/lib/containerd",
        "containerd image store",
    ] {
        assert!(section.contains(text), "{PAGE}: {text}");
    }
    assert!(!section.contains("Remove only tags older than the one you run"));
    assert!(first.contains("write down the exact version before you update"));
    assert!(first.contains("X.Y.Z"));

    let page = read("docs/security-defaults.md");
    let (_, proxy) = page
        .split_once("## Docker socket proxy")
        .expect("the section");
    let proxy = proxy.split("\n## ").next().unwrap_or_default();
    for text in [
        "image delete",
        "no list of the host's images",
        "getting-started.md#cleaning-up-old-images",
    ] {
        assert!(proxy.contains(text), "docs/security-defaults.md: {text}");
    }
}

// --- A lost password. The sign-in page sends people to this part of the FAQ.

#[test]
fn the_faq_gives_the_recovery_commands_with_the_container_of_each_install() {
    let faq = read("docs/faq.md");
    let (_, steps) = faq
        .split_once(r#"<a id="forgot-password"></a>"#)
        .expect("the sign-in page links to it");
    let (_, steps) = steps.split_once("\n### ").expect("its heading");
    let (steps, _) = steps.split_once("\n### ").expect("the next question");
    for command in ["list", "reset-password", "rename"] {
        let command = format!("python -m app.users {command}");
        assert!(steps.contains(&command), "{command}");
    }
    for (file, name, container) in [
        (
            "docker-compose.yml",
            "container_name: cashpilot-ui\n",
            "cashpilot-ui",
        ),
        (
            "contrib/app-stores/casaos/CashPilot/docker-compose.yml",
            "container_name: cashpilot-ui\n",
            "cashpilot-ui",
        ),
        (
            "unraid/cashpilot.xml",
            "<Name>cashpilot</Name>",
            "cashpilot",
        ),
    ] {
        assert!(
            read(file).contains(name),
            "{file} names its container {name}"
        );
        let command = format!("docker exec -it {container} python -m app.users");
        assert!(steps.contains(&command), "{file}: {command}");
    }
    let security = flat(&read("SECURITY.md"));
    for promise in [
        "The login page has no password recovery, by design.",
        "an owner can reset another account's password under **Settings**, **Users**",
        "When no owner can sign in, a reset requires access to the server",
    ] {
        assert!(security.contains(promise), "{promise}");
    }
}
