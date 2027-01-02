use super::*;

pub(super) fn overview(summary: &Value, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let t = |key| text(messages, key);
    let online = |key| format!("{} {}", t(key), t("fleet.stat.online"));
    let group = |kind, state| format!("{} · {}", t(kind), t(state));
    let metric = |label, key: &str| field(label, count(messages, &summary[key]));
    view! {
        <dl class="cpf-stats">
            {metric(t("fleet.stat.boxes"), "total_workers")}
            {metric(t("fleet.stat.reporting"), "online_workers")}
            {metric(online("fleet.stat.containers"), "total_containers")}
            {metric(online("fleet.stat.running"), "running_containers")}
        </dl>
        <p class="cpf-muted">{t("fleet.stat.online_tip")}</p>
        <dl class="cpf-exclusions">
            {metric(group("fleet.stat.boxes", "fleet.row.not_reporting"), "unreachable_workers")}
            {metric(group("fleet.stat.boxes", "fleet.row.locked_out"), "locked_out_workers")}
            {metric(group("fleet.col.containers", "fleet.row.not_reporting"), "unreachable_containers")}
            {metric(group("fleet.col.containers", "fleet.row.locked_out"), "locked_out_containers")}
        </dl>
        {identity_block(&summary["fleet_identity"], messages)}
    }
}

fn identity_block(fid: &Value, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let state = fid["state"].as_str();
    let eid = fid["endpoint_id"].as_str().filter(|s| !s.is_empty());
    let ui_url = fid["ui_url"].as_str().unwrap_or("http://<ui-host>:8080");
    // The fleet port is on the same host, without the port and path of the dashboard address.
    let host = ui_url.split_once("://").map_or(ui_url, |(_, rest)| rest);
    let host = host.split('/').next().unwrap_or_default();
    let host = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    let fleet_url = format!("https://{host}:{}", fleet_port(fid));
    match (state, eid) {
        (Some("off"), _) => {
            view! { <p class="cpf-muted">{text(messages, "fleet.identity.off")}</p> }.into_any()
        }
        (state, Some(eid)) => {
            // 3.x fleet.html:251-258,293 shows the key label whenever endpoint_id is known,
            // and shows the CASHPILOT_UI_KEY env block ONLY when the fleet port is running.
            let env_block = (state == Some("running")).then(|| {
                let text = format!(
                    "CASHPILOT_UI_URL={ui_url}\nCASHPILOT_UI_KEY={eid}\nCASHPILOT_UI_FLEET_URL={fleet_url}\nCASHPILOT_WORKER_NAME=server-name\nCASHPILOT_WORKER_URL=http://<box-ip>:8081\nCASHPILOT_WORKER_BIND_ADDR=<box-ip>"
                );
                view! { <pre class="cpf-worker-env"><code>{text}</code></pre> }
            });
            view! {
                <section class="cpf-identity">
                    <dl>
                        {field(text(messages, "fleet.identity.label"), eid.to_owned())}
                    </dl>
                    {env_block}
                </section>
            }
            .into_any()
        }
        _ => ().into_any(),
    }
}

/// The fleet port this server uses.
pub(super) fn fleet_port(fid: &Value) -> u64 {
    fid["port"].as_u64().unwrap_or(8443)
}

pub(super) fn worker(
    row: &Value,
    fleet_port: u64,
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let t = |key| text(messages, key);
    let info = &row["system_info"];
    let phone = info["device_type"] == "android"
        || info["os"]
            .as_str()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("android"));
    let docker_lost =
        !phone && info["device_type"] != "desktop" && info["docker_available"] == false;
    let unread = docker_lost || (!phone && info["containers_listed"] == false);
    let inventory = |key: &str| {
        if unread {
            t("app.row.no_reading")
        } else {
            count(messages, &row[key])
        }
    };
    let stale = locked(row) || row["status"] == "offline";
    let note = if docker_lost {
        Some("fleet.flag.docker_lost")
    } else if stale {
        Some("fleet.ctr.stale")
    } else if row["enrollment"] == "pending" {
        Some("fleet.flag.enrolling")
    } else {
        None
    };
    let link = row["link"]["state"].as_str().map(|state| {
        let key = match state {
            "pinned" | "plain_again" | "new_key" | "closed" | "no_key_pair" | "unknown"
            | "waiting" => format!("fleet.link.{state}"),
            _ => "fleet.link.legacy".to_owned(),
        };
        text(messages, &key).replace("{port}", &fleet_port.to_string())
    });
    view! {
        <article>
            {worker_header(row, &row["id"], messages)}
            {link.map(|link| view! { <p class="cpf-muted">{link}</p> })}
            {note.map(|key| view! { <p class="cpf-warn">{t(key)}</p> })}
            <dl class="cpf-inventory">
                {field(t(if phone { "fleet.col.apps" } else { "fleet.col.containers" }), inventory("container_count"))}
                {field(t("fleet.stat.running"), inventory("running_count"))}
                {field(t("fleet.col.last_seen"), instant(messages, &row["last_heartbeat"]))}
            </dl>
        </article>
    }
}
