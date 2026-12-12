use super::*;

pub(super) fn overview(summary: &Value, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let period = match summary["days"].as_u64() {
        Some(1) => "activity.period.1",
        Some(7) => "activity.period.7",
        Some(30) => "activity.period.30",
        _ => "app.status.unknown",
    };
    view! {
        <dl class="cpf-period">
            {field(text(messages, "activity.period"), text(messages, period))}
        </dl>
        <p class="cpf-muted">{text(messages, "activity.containers.meta")}</p>
    }
}

fn window(row: &Value, messages: &Catalog<'_>) -> String {
    match row.get("last_window") {
        Some(Value::Null) => text(messages, "activity.never"),
        _ => instant(messages, &row["last_window"]),
    }
}

fn sample(row: &Value, index: usize, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let t = |key| text(messages, key);
    let status = match row["status"].as_str() {
        Some("ok") => "activity.status.ok",
        Some("no_network") => "activity.status.no_network",
        Some("host_network") => "activity.status.host_network",
        Some("sandboxed") => "activity.status.sandboxed",
        Some("probe_failed") => "activity.status.probe_failed",
        Some("skipped_budget") => "activity.status.skipped",
        _ => "activity.unknown",
    };
    let class = if row["status"] == "ok" {
        "cpf-ok"
    } else {
        "cpf-warn"
    };
    let reading = |key: &str| match row.get(key) {
        Some(Value::Null) => t("app.row.no_reading"),
        _ => count(messages, &row[key]),
    };
    let mut destinations = reading("remotes_total");
    if row["truncated"] == true && row["remotes_total"].is_u64() {
        destinations.push('+');
    }
    // Alert counts always cover the previous day, even in the 7/30 day response.
    let alerts = format!("{} · {}", t("activity.col.alerts"), t("activity.period.1"));
    view! {
        <section class="cpf-sample">
            <header>
                <h4>{t("activity.col.container")}" "<bdi dir="ltr">{format!("#{index}")}</bdi></h4>
                <span class=class>{t(status)}</span>
            </header>
            <dl>
                {field(t("activity.col.last_window"), window(row, messages))}
                {field(t("activity.col.opens"), reading("opens_last"))}
                {field(t("activity.col.failed"), reading("attempt_fails_last"))}
                {field(t("activity.col.peak"), reading("est_max"))}
                {field(t("activity.col.destinations"), destinations)}
                {field(alerts, count(messages, &row["alerts"]))}
            </dl>
        </section>
    }
}

pub(super) fn worker(row: &Value, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let t = |key| text(messages, key);
    let state = match (row["supported"].as_bool(), row["enabled"].as_bool()) {
        (Some(false), Some(true)) => "activity.unsupported_on",
        (Some(false), _) => "activity.unsupported",
        (Some(true), Some(true)) => "activity.on",
        (Some(true), Some(false)) => "activity.off",
        _ => "activity.unknown",
    };
    let round = &row["round"];
    let helper = if round["worker_status"] == "no_image" {
        Some(t("activity.helper.no_image"))
    } else {
        round["leftover_probes"]
            .as_array()
            .filter(|list| !list.is_empty())
            .map(|list| {
                let key = "activity.helper.leftover";
                let params = serde_json::json!({"n": list.len()});
                if messages.lookup(key).is_some() {
                    messages.t(key, &params)
                } else {
                    cashpilot_i18n::format_message("en", &t(key), &params)
                }
            })
    };
    let samples = match row["containers"].as_array() {
        None => view! { <p class="cpf-muted">{t("app.status.unknown")}</p> }.into_any(),
        Some(rows) if rows.is_empty() => {
            view! { <p class="cpf-muted">{t("activity.no_windows")}</p> }.into_any()
        }
        Some(rows) => rows
            .iter()
            .enumerate()
            .map(|(i, item)| sample(item, i + 1, messages))
            .collect_view()
            .into_any(),
    };
    view! {
        <article>
            {worker_header(row, &row["worker_id"], messages)}
            <dl class="cpf-window">
                {field(t("activity.col.activity"), t(state))}
                {field(t("activity.col.last_window"), window(row, messages))}
                {helper.map(|note| field(t("activity.col.helpers"), note))}
            </dl>
            {samples}
        </article>
    }
}
