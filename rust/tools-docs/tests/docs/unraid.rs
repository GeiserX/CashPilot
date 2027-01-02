//! The Unraid templates install the same protection as docker-compose.yml: only the socket proxy
//! holds the Docker socket of the host. And their guide waits for a clean migration.
use cashpilot_tools_docs::{files, flat, re, read};
use std::collections::BTreeMap;

const PROXY: &str = "unraid/cashpilot-socket-proxy.xml";
const WORKER: &str = "unraid/cashpilot-worker.xml";
const SOCKET: &str = "/var/run/docker.sock";
const SHARED: &str = "/run/cashpilot-docker";

/// The fields of one type, as container side to (host side or value, mode).
fn fields(template: &str, kind: &str) -> BTreeMap<String, (String, String)> {
    let value = |field: &str, name: &str| {
        let found = re(&format!(r#"\b{name}="([^"]*)""#)).captures(field);
        found.map_or_else(String::new, |found| found[1].to_owned())
    };
    re(r"<Config\b[^>]*>")
        .find_iter(template)
        .map(|field| field.as_str())
        .filter(|field| value(field, "Type") == kind)
        .map(|field| {
            let host = (value(field, "Default"), value(field, "Mode"));
            (value(field, "Target"), host)
        })
        .collect()
}

fn text(template: &str, tag: &str) -> String {
    let found = re(&format!(r"(?s)<{tag}>(.*?)</{tag}>")).captures(template);
    found.map_or_else(String::new, |found| found[1].trim().to_owned())
}

/// Every way in which the two templates protect less than the compose file.
fn problems(proxy: &str, worker: &str) -> Vec<&'static str> {
    let (proxy_paths, worker_paths) = (fields(proxy, "Path"), fields(worker, "Path"));
    let settings = fields(worker, "Variable");
    let set_to = |name: &str, value: &str| settings.get(name).is_some_and(|set| set.0 == value);
    let host = |paths: &BTreeMap<String, (String, String)>| {
        let folder = paths.get(SHARED).map(|path| path.0.clone());
        folder.filter(|folder| !folder.is_empty())
    };
    let compose = read("docker-compose.yml");
    let series = re(r"image: (drumsergio/cashpilot-socket-proxy:\d+\.\d+)\b").captures(&compose);
    let series = format!("{}.", &series.expect("the proxy of the compose file")[1]);
    let (proxy_extra, worker_extra) = (text(proxy, "ExtraParams"), text(worker, "ExtraParams"));
    [
        (
            "the worker mounts the raw socket",
            !worker_paths.contains_key(SOCKET)
                && worker_paths.values().all(|path| path.0 != SOCKET),
        ),
        (
            "the worker does not use the filtered socket",
            set_to("DOCKER_HOST", &format!("unix://{SHARED}/docker.sock")),
        ),
        (
            "the proxy does not mount the socket read-only",
            proxy_paths.get(SOCKET) == Some(&(SOCKET.to_owned(), "ro".to_owned())),
        ),
        (
            "the two share no folder",
            host(&proxy_paths).is_some() && host(&proxy_paths) == host(&worker_paths),
        ),
        (
            "the proxy is of another series",
            text(proxy, "Repository").starts_with(&series),
        ),
        ("the proxy has a network", text(proxy, "Network") == "none"),
        (
            "the proxy keeps rights",
            proxy_extra.contains("--cap-drop ALL")
                && proxy_extra.contains("--security-opt no-new-privileges:true"),
        ),
        (
            "the worker has no owner label",
            re(r"--label cashpilot\.deployed-by=worker(\s|$)").is_match(&worker_extra),
        ),
        (
            "isolation is not the default",
            set_to("CASHPILOT_ISOLATION", "auto"),
        ),
        (
            "the worker has the setting of the old policy",
            !settings.contains_key("CASHPILOT_PROXY_POLICY"),
        ),
        // The image holds the policy, so the template sets none.
        (
            "the proxy gets a policy from the host",
            !proxy.contains("<PostArgs>")
                && !proxy_paths.contains_key("/config")
                && !proxy.contains("sockguard.yaml.new"),
        ),
    ]
    .into_iter()
    .filter_map(|(problem, fine)| (!fine).then_some(problem))
    .collect()
}

#[test]
fn the_templates_protect_as_much_as_the_compose_file() {
    let (proxy, worker) = (read(PROXY), read(WORKER));
    assert_eq!(problems(&proxy, &worker), [""; 0]);

    let raw = format!(r#"<Config Target="{SOCKET}" Default="{SOCKET}" Mode="rw" Type="Path"/>"#);
    let config =
        r#"<Config Target="/config" Default="/mnt/user/appdata/proxy" Mode="ro" Type="Path"/>"#;
    let old = r#"<Config Target="CASHPILOT_PROXY_POLICY" Default="" Type="Variable"/>"#;
    let end = "</Container>";
    for (in_proxy, from, to, problem) in [
        (false, end, raw.as_str(), "the worker mounts the raw socket"),
        (
            false,
            r#"Target="DOCKER_HOST""#,
            r#"Target="HOST""#,
            "the worker does not use the filtered socket",
        ),
        (
            true,
            r#"Mode="ro""#,
            r#"Mode="rw""#,
            "the proxy does not mount the socket read-only",
        ),
        (
            false,
            r#"Default="/var/run/cashpilot-docker""#,
            r#"Default="/tmp/other""#,
            "the two share no folder",
        ),
        (
            true,
            "cashpilot-socket-proxy:",
            "cashpilot-socket-proxy:0.",
            "the proxy is of another series",
        ),
        (
            true,
            "<Network>none<",
            "<Network>bridge<",
            "the proxy has a network",
        ),
        (true, "--cap-drop ALL", "", "the proxy keeps rights"),
        (
            true,
            "no-new-privileges:true",
            "label=x",
            "the proxy keeps rights",
        ),
        (
            false,
            "--label cashpilot.deployed-by=worker",
            "",
            "the worker has no owner label",
        ),
        (
            false,
            r#"Default="auto""#,
            r#"Default="off""#,
            "isolation is not the default",
        ),
        (
            false,
            end,
            old,
            "the worker has the setting of the old policy",
        ),
        (true, end, config, "the proxy gets a policy from the host"),
        (
            true,
            end,
            "<PostArgs>-c</PostArgs>",
            "the proxy gets a policy from the host",
        ),
        (
            true,
            end,
            "sockguard.yaml.new",
            "the proxy gets a policy from the host",
        ),
    ] {
        let template = if in_proxy { &proxy } else { &worker };
        assert!(template.contains(from), "{from}");
        let broken = template.replace(from, to);
        let found = match in_proxy {
            true => problems(&broken, &worker),
            false => problems(&proxy, &broken),
        };
        assert_eq!(found, [problem], "{from} -> {to}");
    }
}

/// Community Applications reads the copies in that repository, which are these files unchanged.
#[test]
fn each_template_names_its_copy_in_docker_templates() {
    let templates = files("unraid", &[".xml"]);
    assert!(templates.len() >= 3);
    for path in templates {
        let name = path.trim_start_matches("unraid/");
        let copy = "https://raw.githubusercontent.com/GeiserX/docker-templates/main/drumsergio";
        assert_eq!(text(&read(&path), "TemplateURL"), format!("{copy}/{name}"));
    }
}

/// What the guide must say before it lets the reader install the proxy. A migration that left
/// something without its label ends with 0 too, and the proxy then refuses that thing.
fn missing_from_the_migration(page: &str) -> Vec<&'static str> {
    let step = page.split_once("Label what the old worker made");
    let (_, step) = step.expect("the migration step");
    let step = step.split_once("Install `cashpilot-socket-proxy` as above");
    let step = flat(step.expect("the step after it").0);
    [
        "app.owner_migrate",
        // A stale local copy of the tag would run an older migration.
        "--pull always",
        "echo $?",
        "run the same command again",
        "Do not install the proxy until the command exits with `0`",
        "*Migration complete*",
        "*Migration done, with N thing(s) left as they were*",
        "until the last line says *Migration complete*",
    ]
    .into_iter()
    .filter(|said| !step.contains(said))
    .collect()
}

#[test]
fn the_guide_waits_for_a_clean_migration_before_the_proxy() {
    let page = read("docs/app-stores.md");
    assert_eq!(missing_from_the_migration(&page), [""; 0]);
    let old = page.replace("--pull always ", "").replace("echo $?", "it");
    assert_eq!(
        missing_from_the_migration(&old),
        ["--pull always", "echo $?"]
    );

    let code = read("rust/crates/worker-runtime/src/owner_migrate/mod.rs");
    assert!(code.contains(r#""Migration done, with {n} thing(s) left as they were (above).""#));
    assert!(code.contains(r#""Migration complete: everything the worker uses carries "#));
}
