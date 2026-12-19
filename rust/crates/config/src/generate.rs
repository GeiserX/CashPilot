//! Files generated from the schema. `tests/generated.rs` fails when a
//! committed copy under `rust/packaging/config/` drifts from this output.
use crate::schema::{self, Default, Invalid, Key, Kind, Role, Status, platform};

/// Each generated file, by its name under `rust/packaging/config/`.
pub fn files() -> Vec<(&'static str, String)> {
    vec![
        ("configuration.md", docs()),
        ("ui.env.example", env_example(Side::Ui)),
        ("worker.env.example", env_example(Side::Worker)),
        ("unraid-ui.xml", unraid(Side::Ui)),
        ("unraid-worker.xml", unraid(Side::Worker)),
        ("unraid-socket-proxy.xml", unraid(Side::Proxy)),
        ("compose-worker-environment.yml", compose_worker()),
    ]
}

/// The named exceptions to "an empty value means unset".
const EMPTY_EXCEPTIONS: &str = "Three exceptions keep their 3.x meaning: `CASHPILOT_UPGRADE_MODE` set to spaces keeps updates locked, an empty `CASHPILOT_ACTIVITY_ASN_URL` turns the network-name download off, and an empty `CASHPILOT_ONCHAIN_URL_<CHAIN>` turns that chain's lookups off.";

/// The value a form or example starts with. A secret starts empty, except a
/// key that an empty value turns off: Unraid passes an empty field as
/// `KEY=""`, so its public default is shown instead.
fn shown_default(key: &Key) -> &'static str {
    match key.default {
        Default::Value(value) if !key.secret || key.empty_off => value,
        _ => "",
    }
}

const HEADER: &str = "Generated from rust/crates/config/src/schema.rs. Do not edit: run `CPTEST_BLESS=1 cargo test -p cashpilot-config --test generated`.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Ui,
    Worker,
    Proxy,
}

impl Side {
    fn includes(self, key: &Key) -> bool {
        match self {
            Self::Ui => key.role.server() || key.role == Role::Compose,
            Self::Worker => key.role.worker(),
            Self::Proxy => key.name == "CASHPILOT_PROXY_BIND_MOUNTS",
        }
    }
}

/// Markdown without backticks, for plain-text fields.
fn plain(text: &str) -> String {
    text.replace('`', "")
}

fn values(key: &Key) -> String {
    match key.ty {
        schema::Type::Enum(values) => values
            .iter()
            .map(|v| format!("`{v}`"))
            .collect::<Vec<_>>()
            .join(", "),
        other => other.describe(),
    }
}

fn bad_value(key: &Key) -> String {
    if key.secret {
        let file = "an unreadable or empty `_FILE` refuses to start";
        return match key.invalid {
            Invalid::Fallback(fallback) => format!("warns and uses {fallback}; {file}"),
            Invalid::Deferred(effect) => format!("warns; {effect}; {file}"),
            _ => format!("a value that is not UTF-8 or {file}"),
        };
    }
    if matches!(
        key.name,
        "DOCKER_HOST" | "DOCKER_TLS_VERIFY" | "DOCKER_CERT_PATH"
    ) {
        return "refuses to start".into();
    }
    match key.invalid {
        Invalid::Refuse => "refuses to start".into(),
        Invalid::Fallback(fallback) => format!("warns and uses {fallback}"),
        Invalid::Deferred(effect) => format!("warns; {effect}"),
        Invalid::Skip => "warns and skips the bad entries".into(),
    }
}

fn row(key: &Key) -> String {
    let mut notes = plain_cell(key.doc);
    if key.secret {
        notes.push_str(&format!(
            " Also read from the file named by `{}_FILE`.",
            key.name
        ));
    }
    if key.kind == Kind::Dashboard {
        notes.push_str(" The dashboard also edits it.");
    }
    format!(
        "| `{}` | {} | {} | {} | {} |\n",
        key.name,
        key.default.describe(),
        values(key),
        bad_value(key),
        notes
    )
}

fn plain_cell(text: &str) -> String {
    text.replace('|', "\\|")
}

pub fn docs() -> String {
    let mut out = String::new();
    out.push_str("# Configuration\n\n");
    out.push_str(&format!("<!-- {HEADER} -->\n\n"));
    out.push_str("Every setting is an environment variable, declared once in the configuration schema. The server and the worker read it with one grammar, and `cashpilot-server check` or `cashpilot-worker check` shows each effective value and where it came from.\n\n");
    out.push_str("## Which value wins\n\n");
    out.push_str("| Kind | Order, first wins |\n| --- | --- |\n");
    out.push_str("| Deploy setting: addresses, ports, paths, proxy trust, endpoints | environment, then the built-in default |\n");
    out.push_str("| A setting the dashboard also edits: `CASHPILOT_IP_CHECKS`; on the worker `CASHPILOT_UPGRADE_MODE`, `CASHPILOT_CONTAINER_RUNTIME`, `CASHPILOT_CONTAINER_RUNTIME_OVERRIDES` and `CASHPILOT_ISOLATION` | environment, then the dashboard, then the built-in default. A value set in the environment shows in the dashboard as read-only |\n");
    out.push_str("| Box-owner locks: `CASHPILOT_PROXIED_ONLY`, `CASHPILOT_PROXY_BIND_MOUNTS`, `CASHPILOT_EARNER_SECRETS` and the worker's `CASHPILOT_DRIFT_WARNINGS` | environment, then the built-in default. The dashboard cannot change them |\n");
    out.push_str("| `TZ` | the owner's time zone, then `TZ`, then UTC |\n");
    out.push_str("| `CASHPILOT_ENCRYPTION_KEY` | `CASHPILOT_ENCRYPTION_KEY_FILE`, then `<data>/.fernet_key`, then the variable, then a new key. The stored key wins over the variable, with a warning |\n");
    out.push_str("| `CASHPILOT_SECRET_KEY` | `CASHPILOT_SECRET_KEY_FILE`, then the variable, then `<data>/.secret_key`, then a new key |\n");
    out.push_str("| `CASHPILOT_API_KEY` | `CASHPILOT_API_KEY_FILE`, then the variable, then `<fleet>/.fleet_key`, then a new key. When the variable and the file disagree, the variable wins with a warning. A worker that enrols with `CASHPILOT_ENROLL_TOKEN` never reads the file, so it uses the variable or, with no key set, no shared key |\n");
    out.push_str("| Every other secret | `<NAME>_FILE`, then the variable, then the built-in default where there is one (the `CASHPILOT_ONCHAIN_URL_<CHAIN>` endpoints), else unset. An empty `CASHPILOT_ONCHAIN_URL_<CHAIN>` turns that chain off |\n\n");
    out.push_str("## Values\n\n");
    out.push_str("- Booleans: `1`, `0`, `true`, `false`, `yes`, `no`, `on` and `off`, in any case, with spaces trimmed.\n");
    out.push_str(
        "- Lists: comma-separated. Only the legacy `CASHPILOT_ALLOWED_VOLUME_ROOTS` uses colons.\n",
    );
    out.push_str("- URLs: parsed as URLs. A user name, a password, a query and a fragment are allowed; logs and `check` hide all four, and show `<address hidden>` for a value they cannot take apart. `DOCKER_HOST` accepts `unix`, `tcp` and `http` addresses (`https`/TLS, `ssh` and `npipe` are not supported in 4.0 yet).\n");
    out.push_str(&format!(
        "- An empty value means unset, so the default applies. {EMPTY_EXCEPTIONS}\n"
    ));
    out.push_str(
        "- The version is built into each binary. `CASHPILOT_VERSION` is no longer read.\n",
    );
    out.push_str("- A bad value refuses the start only where 3.x crashed on it, for a key new in 4.x, or when a secret that guards access or signs is not valid UTF-8, because ignoring it could put a stored, generated or default value in its place. An optional outbound secret that is not valid UTF-8, such as `CASHPILOT_TELEGRAM_BOT_TOKEN`, logs a warning and turns its feature off. Otherwise the start keeps the 3.x fallback and logs a warning. The error names the key and the value, never a secret: `CASHPILOT_COLLECT_INTERVAL: expected a whole number of minutes, got \"6o\" (from the environment)`.\n\n");
    let sections = [
        ("Server", Role::Server),
        ("Worker", Role::Worker),
        ("Server and worker", Role::Both),
        ("Compose only", Role::Compose),
        ("Home Assistant launcher", Role::Launcher),
        ("Desktop", Role::Desktop),
    ];
    for (title, role) in sections {
        let keys: Vec<_> = schema::keys()
            .iter()
            .filter(|k| k.role == role && k.current() && k.kind != Kind::Hidden)
            .collect();
        if keys.is_empty() {
            continue;
        }
        out.push_str(&format!("## {title}\n\n"));
        out.push_str("| Variable | Default | Values | Bad value | Notes |\n| --- | --- | --- | --- | --- |\n");
        for key in keys {
            out.push_str(&row(key));
        }
        out.push('\n');
    }
    out.push_str("## Names that changed\n\n");
    out.push_str("`check` lists each of these when it is set. A legacy name still works and the start says nothing, so a rollback finds the environment it had. A name that is no longer used is logged once at start and is harmless to keep.\n\n");
    out.push_str("| Variable | What 4.x does |\n| --- | --- |\n");
    for key in schema::keys() {
        let action = match key.status {
            Status::Keep => continue,
            Status::Legacy(instead) => {
                format!("legacy: still works; the current name is `{instead}`")
            }
            Status::Constant(why) => format!("no longer a setting: {why}"),
            Status::Ignored(why) => format!("ignored: {why}"),
            Status::Removed(why) => format!("ignored: {why}"),
        };
        out.push_str(&format!("| `{}` | {} |\n", key.name, action));
    }
    out
}

fn env_example(side: Side) -> String {
    let title = match side {
        Side::Ui => "the dashboard host (the UI reads this file through env_file)",
        _ => "a worker box",
    };
    let mut out = format!(
        "# CashPilot settings for {title}.\n# {HEADER}\n# Every line is commented out. Uncomment a line to set it. An empty value means unset.\n# {}\n",
        plain(EMPTY_EXCEPTIONS)
    );
    for key in schema::keys() {
        if !side.includes(key) || !key.exposed(platform::COMPOSE) {
            continue;
        }
        let example = shown_default(key);
        let (doc, default) = side_text(key, side);
        out.push_str(&format!(
            "\n# {}: {}\n# Default: {}.\n",
            key.label,
            plain(doc),
            plain(&default)
        ));
        out.push_str(&format!("# {}={example}\n", key.name));
    }
    out
}

/// A key's description and default as one side reads it. A worker never
/// writes a fleet key, and one that enrols with a token uses no stored key.
fn side_text(key: &Key, side: Side) -> (&'static str, String) {
    if side == Side::Worker && key.name == "CASHPILOT_API_KEY" {
        return (
            "The shared key that enrols this box. Order: `CASHPILOT_API_KEY_FILE`, this variable, then `<fleet>/.fleet_key`. When this variable and the file disagree, the variable wins with a warning. A worker never makes a key of its own. A worker that enrols with `CASHPILOT_ENROLL_TOKEN` never reads `<fleet>/.fleet_key`, so it uses this variable or, with no key set, none.",
            "the key stored in `<fleet>/.fleet_key`, else unset".into(),
        );
    }
    (key.doc, key.default.describe())
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn unraid(side: Side) -> String {
    let mut out = format!("<!-- {} -->\n", xml(HEADER));
    for key in schema::keys() {
        if !side.includes(key) || !key.exposed(platform::UNRAID) || key.role == Role::Compose {
            continue;
        }
        let default = shown_default(key);
        out.push_str(&format!(
            "<Config Name=\"{}\" Target=\"{}\" Default=\"{}\" Mode=\"\" Description=\"{}\" Type=\"Variable\" Display=\"advanced\" Required=\"false\" Mask=\"{}\"/>\n",
            xml(key.label),
            key.name,
            xml(default),
            xml(&plain(side_text(key, side).0)),
            key.secret
        ));
    }
    out
}

fn compose_worker() -> String {
    let mut out = format!(
        "# The worker's explicit environment list, so UI secrets never reach it.\n# {HEADER}\nenvironment:\n  - DOCKER_HOST=unix:///run/cashpilot-docker/docker.sock\n"
    );
    for key in schema::keys() {
        if !Side::Worker.includes(key) || !key.exposed(platform::COMPOSE) {
            continue;
        }
        out.push_str(&format!("  - {0}=${{{0}:-}}\n", key.name));
    }
    out
}
