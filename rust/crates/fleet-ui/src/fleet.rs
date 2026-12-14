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
    }
}

pub(super) fn worker(row: &Value, messages: &Catalog<'_>) -> impl IntoView + use<> {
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
    view! {
        <article>
            {worker_header(row, &row["id"], messages)}
            {note.map(|key| view! { <p class="cpf-warn">{t(key)}</p> })}
            <dl class="cpf-inventory">
                {field(t(if phone { "fleet.col.apps" } else { "fleet.col.containers" }), inventory("container_count"))}
                {field(t("fleet.stat.running"), inventory("running_count"))}
                {field(t("fleet.col.last_seen"), instant(messages, &row["last_heartbeat"]))}
            </dl>
        </article>
    }
}
