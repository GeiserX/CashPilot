use axum::{
    Extension,
    body::Body,
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn request(method: Method, fixture: Value, authorized: bool) -> Response {
    let mut app = routes().layer(Extension(Fixture(fixture)));
    if authorized {
        app = app.layer(Extension(Authorized));
    }
    app.oneshot(
        Request::builder()
            .method(method)
            .uri("/")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap()
}

async fn page(landing: Value) -> String {
    let response = request(Method::GET, json!({"landing": landing}), true).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn only_authorized_get_serves_the_page() {
    assert_eq!(
        request(Method::GET, json!({}), false).await.status(),
        StatusCode::UNAUTHORIZED
    );
    for method in [Method::HEAD, Method::POST] {
        assert_eq!(
            request(method, json!({}), true).await.status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn unavailable_worker_still_has_a_self_refreshing_page() {
    let html = page(json!({})).await;
    assert!(html.starts_with("<!DOCTYPE html>\n<html lang=\"en\">"));
    assert!(html.contains("<title>CashPilot Worker — worker</title>"));
    assert!(html.contains(r#"<meta http-equiv="refresh" content="30">"#));
    assert!(html.contains("<label>Docker</label><span>Not available</span>"));
    assert!(
        html.contains("<label>Docker access</label><span>direct socket (root on this host)</span>")
    );
    assert!(html.contains(r#"<label>UI Connection</label><span><span style="color:#ef4444">Disconnected</span></span>"#));
    assert!(html.contains("<label>Last Heartbeat</label><span>never</span>"));
    assert!(html.contains("<h2>Managed Containers (0)</h2>"));
    assert!(html.contains(r#"<tbody><tr><td colspan="5" style="text-align:center;color:#6b7280">No managed containers</td></tr></tbody>"#));
    assert!(html.ends_with("Auto-refreshes every 30s</p>\n</body>\n</html>"));
}

#[tokio::test(flavor = "current_thread")]
async fn connected_worker_escapes_identity_and_url_and_hides_previous_error() {
    let html = page(json!({
        "name": "A<&>\"' ñ", "client_id": "id&", "hostname": "host<",
        "system": "Sys>", "machine": "cpu'", "docker_available": true,
        "ui_connected": true, "ui_url": "https://dashboard.invalid/?a=1&b=<two>",
        "last_error": "previous failure", "last_heartbeat": "04:00:01 UTC"
    }))
    .await;
    assert!(html.contains("<title>CashPilot Worker — A&lt;&amp;&gt;&quot;&#x27; ñ</title>"));
    assert!(html.contains("<label>Name</label><span>A&lt;&amp;&gt;&quot;&#x27; ñ</span>"));
    assert!(html.contains("<label>ID</label><span>id&amp;</span>"));
    assert!(html.contains("<label>Host</label><span>host&lt;</span>"));
    assert!(html.contains("<label>Platform</label><span>Sys&gt; cpu&#x27;</span>"));
    assert!(html.contains("<label>Docker</label><span>Available</span>"));
    assert!(html.contains(r#"<span style="color:#22c55e">Connected</span> to <code>https://dashboard.invalid/?a=1&amp;b=&lt;two&gt;</code>"#));
    assert!(html.contains("<label>Last Heartbeat</label><span>04:00:01 UTC</span>"));
    assert!(!html.contains("previous failure"));
}

#[tokio::test(flavor = "current_thread")]
async fn disconnected_worker_uses_hostname_and_only_displays_the_escaped_error() {
    let html = page(json!({
        "hostname": "lab&1", "ui_url": "https://hidden.invalid",
        "last_error": "plain http:// to 203.0.113.7 <offline> & 'paused'"
    }))
    .await;
    assert!(html.contains("<title>CashPilot Worker — lab&amp;1</title>"));
    assert!(html.contains("Disconnected</span> — plain http:// to 203.0.113.7 &lt;offline&gt; &amp; &#x27;paused&#x27;</span>"));
    assert!(!html.contains("hidden.invalid"));
}

#[tokio::test(flavor = "current_thread")]
async fn cached_rows_keep_order_exact_running_color_and_python_number_format() {
    let html = page(json!({"containers": [
        {"slug": "<one>", "status": "running", "image": "a&b", "cpu_percent": 0.0, "memory_mb": 1.25},
        {"slug": "two'", "status": "Running", "image": "\"img\"", "cpu_percent": 1e-5, "memory_mb": 7},
        {"status": "exit<1>"}
    ]})).await;
    assert!(html.contains("<h2>Managed Containers (3)</h2>"));
    assert!(html.contains(
        r#"<tbody>
        <tr>
            <td>&lt;one&gt;</td>
            <td><span style="color:#22c55e">running</span></td>
            <td>a&amp;b</td>
            <td>0.0%</td>
            <td>1.25 MB</td>
        </tr>
        <tr>
            <td>two&#x27;</td>
            <td><span style="color:#ef4444">Running</span></td>
            <td>&quot;img&quot;</td>
            <td>1e-05%</td>
            <td>7 MB</td>
        </tr>"#
    ));
    assert!(html.contains(r#"<span style="color:#ef4444">exit&lt;1&gt;</span>"#));
}

#[tokio::test(flavor = "current_thread")]
async fn absent_cells_and_explicit_nulls_are_different() {
    let html = page(json!({"containers": [{}, {
        "slug": null, "status": null, "image": null, "cpu_percent": null, "memory_mb": null
    }]}))
    .await;
    assert!(html.contains(
        r#"<td>unknown</td>
            <td><span style="color:#ef4444">unknown</span></td>
            <td></td>
            <td>0%</td>
            <td>0 MB</td>"#
    ));
    assert!(html.contains(
        r#"<td>None</td>
            <td><span style="color:#ef4444">None</span></td>
            <td>None</td>
            <td>None%</td>
            <td>None MB</td>"#
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn failed_lookup_discards_rows_without_changing_docker_availability() {
    for mut landing in [
        json!({"runtime_error": "read failure"}),
        json!({"unexpected_error": true}),
    ] {
        landing["docker_available"] = json!(true);
        landing["containers"] = json!([{"slug": "partial listing"}]);
        let html = page(landing).await;
        assert!(html.contains("<label>Docker</label><span>Available</span>"));
        assert!(html.contains("Managed Containers (0)"));
        assert!(html.contains("No managed containers"));
        assert!(!html.contains("read failure"));
        assert!(!html.contains("partial listing"));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn proxy_distinguishes_absent_inaccessible_and_usable_mounts() {
    let mut input = json!({"proxied": true, "raw_socket": "/synthetic/<path>"});
    assert!(
        page(input.clone())
            .await
            .contains("<label>Docker access</label><span>socket proxy</span>")
    );
    input["raw_socket_mounted"] = json!(true);
    assert!(page(input.clone()).await.contains("socket proxy (/synthetic/&lt;path&gt; is in this container, but the worker&#x27;s user cannot open it. If your install lets you, remove that path from the worker&#x27;s container.)"));
    input["raw_socket_usable"] = json!(true);
    assert!(page(input).await.contains("socket proxy, but /synthetic/&lt;path&gt; is also mounted: remove that path from the worker</span>"));
}

#[tokio::test(flavor = "current_thread")]
async fn compose_policy_instructions_use_the_release_and_follow_the_mixed_access_warning() {
    let html = page(json!({
        "proxied": true, "raw_socket_usable": true, "proxy_policy_current": false, "version": " 1.2.3 "
    })).await;
    assert!(html.contains("remove that path from the worker. And its policy is not the one this worker image (v1.2.3) expects"));
    assert!(html.contains("cashpilot-worker:1.2.3 python -m app.socket_policy &lt; docker-compose.yml &gt; docker-compose.new.yml"));
    assert!(html.contains("/blob/v1.2.3/docker-compose.worker.yml"));
}

#[tokio::test(flavor = "current_thread")]
async fn unraid_custom_build_uses_main_and_puts_the_mount_note_last() {
    let html = page(json!({
        "proxied": true, "raw_socket_mounted": true, "proxy_policy_current": false,
        "version": "1.2.3-rc1", "compose_managed": false
    }))
    .await;
    assert!(html.contains(
        "socket proxy: its policy is not the one this worker image (v1.2.3-rc1) expects"
    ));
    assert!(html.contains("/mnt/user/appdata/cashpilot-socket-proxy"));
    assert!(html.contains("cashpilot-worker:latest"));
    assert!(html.contains("&amp;&amp; mv -f &quot;$tmp&quot;"));
    assert!(html.contains("/blob/main/docs/app-stores.md#unraid-community-applications. Also, /var/run/docker.sock is in this container"));
}
