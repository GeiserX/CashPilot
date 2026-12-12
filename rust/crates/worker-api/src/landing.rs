//! Legacy worker status view. All observations come from `Fixture["landing"]`.
//!
//! Optional strings: hostname ("worker"), name (defaults to hostname), client_id
//! ("fixture-worker"), system, machine, ui_url, last_error, last_heartbeat
//! ("never" or a formatted UTC time). Flags: docker_available, ui_connected.
//! `containers` is the observed get_status_cached list, in order, with scalar
//! slug, status, image and numeric cpu_percent, memory_mb. A runtime_error
//! string or unexpected_error=true represents a failed lookup.
//!
//! Docker access observations: proxied, raw_socket_usable, raw_socket_mounted,
//! raw_socket (optional path), proxy_policy_current (false indicates mismatch),
//! compose_managed (unknown defaults to Compose), version (defaults to "dev").
//! No Docker queries or command execution. Instructions below are page text.

use std::fmt::Write;

use axum::{Extension, Router, response::Html, routing::get};
use serde_json::Value;

use crate::Fixture;

pub fn routes() -> Router {
    Router::new().route("/", get(status_page))
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

// The display version accepts a major.minor series, but only X.Y.Z selects
// a published image and a tagged documentation link.
fn policy_fix_text(input: &Value) -> String {
    let version = input["version"].as_str().unwrap_or_default().trim();
    let version = if version.is_empty() { "dev" } else { version };
    let bare = version.strip_prefix('v').unwrap_or(version);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut parts = bare.split('.');
    let release = if (0..2).all(|_| parts.next().is_some_and(|p| p.len() <= 9 && digits(p))) {
        format!("v{bare}")
    } else {
        version.to_owned()
    };
    let published = version.split('.').count() == 3 && version.split('.').all(digits);
    let tag = if published { version } else { "latest" };
    let git_ref = if published {
        format!("v{version}")
    } else {
        "main".to_owned()
    };
    let base = format!("https://github.com/GeiserX/CashPilot/blob/{git_ref}");
    let reason = format!(
        "its policy is not the one this worker image ({release}) expects, so some calls may be refused."
    );

    if input["compose_managed"] == false {
        let dir = "/mnt/user/appdata/cashpilot-socket-proxy";
        let live = format!("{dir}/sockguard.yaml");
        let command = format!(
            r#"(rm -f '{live}.new' && tmp=$(mktemp '{live}.tmp.XXXXXX') && trap 'rm -f "$tmp"' EXIT && docker run --rm --pull always --network none --entrypoint python drumsergio/cashpilot-worker:{tag} -c "import sys; from app.socket_policy import policy, digest; sys.stdout.write(policy()); print('Proxy policy fingerprint:', digest(), file=sys.stderr)" > "$tmp" && [ -s "$tmp" ] && mv -f "$tmp" '{live}.new')"#
        );
        let promote = format!(
            "[ -f '{live}.new' ] && [ -s '{live}.new' ] && mv -f '{live}.new' '{live}' && docker restart cashpilot-socket-proxy"
        );
        format!(
            "{reason} These steps use the proxy's default Policy folder, {dir}. \
             From the Unraid terminal, run `{command}`. If generation fails, stop. \
             Review the output of `diff '{live}' '{live}.new'` before running `{promote}` separately. \
             After promotion succeeds, put the fingerprint from the first command in the worker's Proxy policy \
             fingerprint field and apply to restart the worker. Steps: {base}/docs/app-stores.md#unraid-community-applications"
        )
    } else {
        format!(
            "{reason} An image update never changes the policy: it lives in your compose file. Update it with \
             `docker run --rm -i --network none drumsergio/cashpilot-worker:{tag} python -m app.socket_policy < docker-compose.yml > docker-compose.new.yml`, check the diff, use the new file in place of yours, then run \
             `docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker` (with your -f if you use one). \
             Or copy the lines from '# BEGIN socket proxy policy' to '# END socket proxy policy', and the \
             CASHPILOT_PROXY_POLICY line, from {base}/docker-compose.worker.yml (the same in every compose file of the release)."
        )
    }
}

fn docker_access_text(input: &Value) -> String {
    if input["proxied"] != true {
        return "direct socket (root on this host)".to_owned();
    }
    let path = input["raw_socket"]
        .as_str()
        .unwrap_or("/var/run/docker.sock");
    let mixed = input["raw_socket_usable"] == true;
    let text = if mixed {
        format!("socket proxy, but {path} is also mounted: remove that path from the worker")
    } else {
        "socket proxy".to_owned()
    };
    let fix = (input["proxy_policy_current"] == false).then(|| policy_fix_text(input));
    if !mixed && input["raw_socket_mounted"] == true {
        let note = format!(
            "{path} is in this container, but the worker's user cannot open it. \
             If your install lets you, remove that path from the worker's container."
        );
        return match fix {
            Some(fix) => format!("{text}: {}. Also, {note}", fix.trim_end_matches('.')),
            None => format!("{text} ({note})"),
        };
    }
    match fix {
        Some(fix) if mixed => format!("{text}. And {fix}"),
        Some(fix) => format!("{text}: {fix}"),
        None => text,
    }
}

// Python dict.get only uses the fallback for an absent key, never for None.
fn cell(value: Option<&Value>, default: &str) -> String {
    match value {
        None => default.to_owned(),
        Some(Value::Null) => "None".to_owned(),
        Some(Value::Bool(true)) => "True".to_owned(),
        Some(Value::Bool(false)) => "False".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) if n.is_f64() => {
            let repr = format!("{:?}", n.as_f64().unwrap());
            if let Some((mantissa, exponent)) = repr.split_once('e') {
                let exponent = exponent.parse::<i32>().unwrap();
                format!("{mantissa}e{exponent:+03}")
            } else {
                repr
            }
        }
        Some(value) => value.to_string(),
    }
}

fn container_rows(containers: &[Value]) -> String {
    if containers.is_empty() {
        return r#"<tr><td colspan="5" style="text-align:center;color:#6b7280">No managed containers</td></tr>"#.to_owned();
    }
    let mut rows = String::new();
    for c in containers {
        let color = if c["status"] == "running" {
            "#22c55e"
        } else {
            "#ef4444"
        };
        let slug = escape(&cell(c.get("slug"), "unknown"));
        let status = escape(&cell(c.get("status"), "unknown"));
        let image = escape(&cell(c.get("image"), ""));
        let cpu = cell(c.get("cpu_percent"), "0");
        let memory = cell(c.get("memory_mb"), "0");
        write!(
            rows,
            r#"
        <tr>
            <td>{slug}</td>
            <td><span style="color:{color}">{status}</span></td>
            <td>{image}</td>
            <td>{cpu}%</td>
            <td>{memory} MB</td>
        </tr>"#
        )
        .unwrap();
    }
    rows
}

async fn status_page(Extension(Fixture(fixture)): Extension<Fixture>) -> Html<String> {
    let input = &fixture["landing"];
    let containers: &[Value] =
        if input["runtime_error"].is_string() || input["unexpected_error"] == true {
            &[]
        } else {
            input["containers"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
    let count = containers.len();
    let rows = container_rows(containers);
    let host = input["hostname"].as_str().unwrap_or("worker");
    let name = escape(input["name"].as_str().unwrap_or(host));
    let host = escape(host);
    let id = escape(input["client_id"].as_str().unwrap_or("fixture-worker"));
    let system = escape(input["system"].as_str().unwrap_or_default());
    let machine = escape(input["machine"].as_str().unwrap_or_default());
    let docker = if input["docker_available"] == true {
        "Available"
    } else {
        "Not available"
    };
    let access = escape(&docker_access_text(input));
    let heartbeat = input["last_heartbeat"].as_str().unwrap_or("never");
    let ui_status = if input["ui_connected"] == true {
        let url = escape(input["ui_url"].as_str().unwrap_or_default());
        format!(r##"<span style="color:#22c55e">Connected</span> to <code>{url}</code>"##)
    } else {
        let mut status = r##"<span style="color:#ef4444">Disconnected</span>"##.to_owned();
        if let Some(error) = input["last_error"].as_str().filter(|s| !s.is_empty()) {
            write!(status, " — {}", escape(error)).unwrap();
        }
        status
    };

    Html(format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>CashPilot Worker — {name}</title>
    <meta http-equiv="refresh" content="30">
    <style>
        * {{ margin:0; padding:0; box-sizing:border-box; }}
        body {{ font-family:-apple-system,BlinkMacSystemFont,sans-serif; background:#0f1117; color:#e5e7eb; padding:2rem; }}
        h1 {{ font-size:1.5rem; margin-bottom:1.5rem; color:#3b82f6; }}
        .card {{ background:#1a1d26; border-radius:8px; padding:1.25rem; margin-bottom:1rem; }}
        .card h2 {{ font-size:1rem; color:#9ca3af; margin-bottom:.75rem; }}
        .info {{ display:grid; grid-template-columns:repeat(auto-fit,minmax(200px,1fr)); gap:.5rem; }}
        .info div {{ padding:.5rem; background:#0f1117; border-radius:4px; }}
        .info label {{ font-size:.75rem; color:#6b7280; display:block; }}
        .info span {{ font-size:.875rem; }}
        table {{ width:100%; border-collapse:collapse; }}
        th {{ text-align:left; padding:.5rem; color:#9ca3af; font-size:.75rem; text-transform:uppercase; border-bottom:1px solid #2d3748; }}
        td {{ padding:.5rem; font-size:.875rem; border-bottom:1px solid #1e2433; }}
        code {{ background:#2d3748; padding:.125rem .375rem; border-radius:3px; font-size:.8rem; }}
    </style>
</head>
<body>
    <h1>CashPilot Worker</h1>
    <div class="card">
        <h2>Worker Info</h2>
        <div class="info">
            <div><label>Name</label><span>{name}</span></div>
            <div><label>ID</label><span>{id}</span></div>
            <div><label>Host</label><span>{host}</span></div>
            <div><label>Platform</label><span>{system} {machine}</span></div>
            <div><label>Docker</label><span>{docker}</span></div>
            <div><label>Docker access</label><span>{access}</span></div>
            <div><label>UI Connection</label><span>{ui_status}</span></div>
            <div><label>Last Heartbeat</label><span>{heartbeat}</span></div>
        </div>
    </div>
    <div class="card">
        <h2>Managed Containers ({count})</h2>
        <table>
            <thead><tr><th>Service</th><th>Status</th><th>Image</th><th>CPU</th><th>Memory</th></tr></thead>
            <tbody>{rows}</tbody>
        </table>
    </div>
    <p style="margin-top:2rem;color:#4b5563;font-size:.75rem">Auto-refreshes every 30s</p>
</body>
</html>"#
    ))
}
