//! FastAPI's public documentation routes, separate from the dashboard app.
use std::fmt::Write;

use axum::{
    Extension, Json, Router,
    http::{StatusCode, Uri, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};

use crate::{Fixture, landing::escape};

pub fn routes() -> Router {
    // Axum's implicit HEAD keeps the corresponding GET representation length.
    Router::new()
        .route("/docs", get(document))
        .route("/docs/oauth2-redirect", get(document))
        .route("/redoc", get(document))
        .route("/openapi.json", get(document))
}

async fn document(uri: Uri, Extension(Fixture(fixture)): Extension<Fixture>) -> Response {
    let settings = &fixture["docs"];
    // Missing settings use FastAPI's defaults. Explicit null or "" removes
    // that route and its dependents at FastAPI.setup() time.
    let enabled = |key: &str| {
        settings
            .get(key)
            .is_none_or(|setting| setting.as_str().is_some_and(|url| !url.is_empty()))
    };
    let missing = || (StatusCode::NOT_FOUND, Json(json!({"detail":"Not Found"}))).into_response();
    if !enabled("openapi_url") {
        return missing();
    }
    let root = settings["root_path"]
        .as_str()
        .unwrap_or_default()
        .trim_end_matches('/');
    let redirect = enabled("swagger_ui_oauth2_redirect_url");
    match uri.path() {
        "/docs" if enabled("docs_url") => reference(root),
        "/docs/oauth2-redirect" if enabled("docs_url") && redirect => {
            Html(REDIRECT).into_response()
        }
        "/redoc" if enabled("redoc_url") => reference(root),
        "/openapi.json" => {
            let version = settings["version"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("dev");
            let mut schema = json!({
                "openapi": "3.1.0",
                "info": {"title":"CashPilotClub Worker","version":version},
                "paths": paths(),
                "components": {"schemas":schemas()}
            });
            if !root.is_empty() && settings["root_path_in_servers"] != false {
                schema["servers"] = json!([{"url":root}]);
            }
            Json(schema).into_response()
        }
        _ => missing(),
    }
}

// The pinned names contain only lowercase ASCII letters, digits and '_'. As
// in str.title().replace("_", " "), repeated underscores retain their spaces.
fn title(name: &str) -> String {
    let mut capitalize = true;
    name.chars()
        .map(|c| {
            let letter = if capitalize {
                c.to_ascii_uppercase()
            } else {
                c
            };
            capitalize = !c.is_ascii_alphabetic();
            if c == '_' { ' ' } else { letter }
        })
        .collect()
}

enum Output {
    Html,
    JsonResponse,
    Object,
    Objects,
    Strings,
}

impl Output {
    fn content(self, id: &str) -> Value {
        let mut schema = match self {
            Self::Html => return json!({"text/html":{"schema":{"type":"string"}}}),
            Self::JsonResponse => return json!({"application/json":{"schema":{}}}),
            Self::Object => json!({"type":"object","additionalProperties":true}),
            Self::Objects => {
                json!({"type":"array","items":{"type":"object","additionalProperties":true}})
            }
            Self::Strings => json!({"type":"object","additionalProperties":{"type":"string"}}),
        };
        schema["title"] = json!(format!("Response {}", title(id)));
        json!({"application/json":{"schema":schema}})
    }
}

enum RequestBody {
    Required(&'static str),
    Optional(&'static str),
}

impl RequestBody {
    fn schema(self) -> Value {
        match self {
            Self::Required(model) => json!({
                "content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{model}")}}},
                "required":true
            }),
            Self::Optional(model) => json!({
                "content":{"application/json":{"schema":{
                    "anyOf":[{"$ref":format!("#/components/schemas/{model}")},{"type":"null"}],
                    "title":"Spec"
                }}}
            }),
        }
    }
}

fn parameter(path: &str, name: &str) -> Value {
    let required = path.contains(&format!("{{{name}}}"));
    let mut schema = match name {
        "slug" => json!({"type":"string"}),
        "proxy_id" | "instance" if required => json!({"type":"integer"}),
        "instance" => json!({"type":"integer","default":1}),
        "lines" => json!({"type":"integer","default":50}),
        "match" => json!({"type":"string","default":""}),
        "since_hours" => json!({"type":"number","default":0}),
        "delete_volumes" | "allow_delete_critical" | "only_if_restore_unfinished" => {
            json!({"type":"boolean","default":false})
        }
        "critical_set" => json!({"anyOf":[{"type":"string"},{"type":"null"}]}),
        _ => unreachable!("unknown pinned worker parameter"),
    };
    schema["title"] = json!(title(name));
    json!({"name":name, "in":if required {"path"} else {"query"}, "required":required, "schema":schema})
}

fn operation(
    method: &str,
    path: &str,
    name: &str,
    parameters: &[&str],
    body: Option<RequestBody>,
    output: Output,
    description: &str,
) -> Value {
    let normalized = path.replace(['/', '{', '}', '-'], "_");
    let id = format!("{name}{normalized}_{method}");
    let mut result = json!({
        "summary":title(name),
        "operationId":id,
        "responses":{"200":{"description":"Successful Response","content":output.content(&id)}}
    });
    if !description.is_empty() {
        result["description"] = json!(description);
    }
    if !parameters.is_empty() || body.is_some() {
        result["responses"]["422"] = json!({
            "description":"Validation Error",
            "content":{"application/json":{"schema":{"$ref":"#/components/schemas/HTTPValidationError"}}}
        });
    }
    if !parameters.is_empty() {
        result["parameters"] =
            Value::Array(parameters.iter().map(|key| parameter(path, key)).collect());
    }
    if let Some(body) = body {
        result["requestBody"] = body.schema();
    }
    result
}

// Ordered parameters and docstrings come from app/worker_api.py at c3c833f.
// Methods, paths, bodies and return types follow compat/http/routes.jsonl.
fn paths() -> Value {
    use Output::{Html, JsonResponse, Object, Objects, Strings};
    use RequestBody::{Optional, Required};
    let mut paths = json!({});
    let mut add = |method: &str,
                   path: &str,
                   name: &str,
                   parameters: &[&str],
                   body: Option<RequestBody>,
                   output: Output,
                   description: &str| {
        paths[path][method] = operation(method, path, name, parameters, body, output, description);
    };
    add(
        "get",
        "/",
        "worker_status_page",
        &[],
        None,
        Html,
        "Self-contained HTML status page for the worker.",
    );
    add(
        "post",
        "/api/proxied/{slug}/{proxy_id}/deploy",
        "api_proxied_deploy",
        &["slug", "proxy_id"],
        Some(Required("ProxiedDeploySpec")),
        Object,
        "Run a copy of ``slug`` whose only way out is the given proxy (docs/proxies.md).",
    );
    add(
        "post",
        "/api/proxied/{slug}/{proxy_id}/stop",
        "api_proxied_stop",
        &["slug", "proxy_id"],
        None,
        Object,
        "",
    );
    add(
        "post",
        "/api/proxied/{slug}/{proxy_id}/start",
        "api_proxied_start",
        &["slug", "proxy_id"],
        Some(Optional("ProxiedStartSpec")),
        Object,
        r#"Start a proxied copy. With a body, the tunnel's settings are rewritten
from it first; a UI older than this worker sends none."#,
    );
    add(
        "post",
        "/api/proxied/{slug}/{proxy_id}/start-checked",
        "api_proxied_start",
        &["slug", "proxy_id"],
        Some(Optional("ProxiedStartSpec")),
        Object,
        r#"Start a proxied copy. With a body, the tunnel's settings are rewritten
from it first; a UI older than this worker sends none."#,
    );
    add(
        "post",
        "/api/proxied/{slug}/{proxy_id}/restart",
        "api_proxied_restart",
        &["slug", "proxy_id"],
        Some(Optional("ProxiedRestartSpec")),
        Object,
        r#"Restart a running proxied copy where it is, for a health signal a restart clears.

Never a stop and a start, and never a copy its owner or the cap stopped
(proxy_tunnel.restart)."#,
    );
    add(
        "get",
        "/api/proxied/{slug}/{proxy_id}/logs",
        "api_proxied_logs",
        &["slug", "proxy_id", "lines", "match", "since_hours"],
        None,
        Object,
        r#"The log tail of a proxied copy's earner, as /api/containers/{slug}/logs gives a service's.

With ``match`` and ``since_hours``, the matching lines of that window, and
``filtered`` to say so, as there."#,
    );
    add(
        "delete",
        "/api/proxied/{slug}/{proxy_id}",
        "api_proxied_remove",
        &["slug", "proxy_id"],
        None,
        Object,
        "",
    );
    add(
        "post",
        "/api/secure-vm/selftest",
        "api_secure_vm_selftest",
        &[],
        None,
        Strings,
        r#"Ask the host's guard to run the Secure VM self-test.

The worker cannot reach the host, by design. It leaves a request in the
one folder it may write; the guard picks it up on its next pass (within a
minute), runs the probes and writes the result back, which the next
heartbeat reports. The guard runs at most one self-test every 5 minutes."#,
    );
    add(
        "post",
        "/api/proxy-test",
        "api_proxy_test",
        &[],
        Some(Required("ProxyTestSpec")),
        Object,
        r#"Start a throwaway tunnel through the proxy and report the exit IP it gets.

Passes only when the exit IP is public and is not this worker's own."#,
    );
    add(
        "get",
        "/api/status",
        "api_worker_status",
        &[],
        None,
        Object,
        "Return worker status summary.",
    );
    add(
        "get",
        "/api/containers",
        "api_list_containers",
        &[],
        None,
        Objects,
        "List all CashPilot-managed containers.",
    );
    add(
        "get",
        "/api/containers/{slug}/deploy-checked",
        "api_checked_deploy_state",
        &["slug", "instance"],
        None,
        Object,
        "Read the deploy target from Docker without reading its logs.",
    );
    add(
        "get",
        "/api/proxied/{slug}/{proxy_id}/deploy",
        "api_proxied_deploy_state",
        &["slug", "proxy_id"],
        None,
        Strings,
        "",
    );
    add(
        "post",
        "/api/containers/{slug}/deploy",
        "api_deploy_container",
        &["slug"],
        Some(Required("CheckedDeploySpec")),
        Object,
        "Deploy through the legacy URL using the same check as the checked URL.",
    );
    add(
        "post",
        "/api/containers/{slug}/deploy-checked",
        "api_deploy_container_checked",
        &["slug"],
        Some(Required("CheckedDeploySpec")),
        Object,
        "Create a container, or replace one only with the controller's approval.",
    );
    add(
        "post",
        "/api/containers/{slug}/wallet-seed",
        "api_wallet_seed",
        &["slug"],
        None,
        JsonResponse,
        r#"The seed phrase in the node's own file, for the owner's Reveal (app/wallet_seed.py).

Only with the UI's signed note that the owner re-entered their password for
this service on this worker (step_up.ACTION_REVEAL_WALLET_SEED), checked with
this worker's own key: neither the shared fleet key nor the admin API key
reads it alone. Read from the deployed container, running or not; nothing
is logged but that it was read."#,
    );
    add(
        "post",
        "/api/containers/{slug}/image-check",
        "api_image_check",
        &["slug"],
        None,
        Object,
        r#"Pull the tag this service's copies run and say whether it moved (orchestrator.check_image).

POST because it pulls. It changes no container: the UI decides whether to
update (app/image_updates.py) and does it with a deploy."#,
    );
    add(
        "post",
        "/api/containers/{slug}/restart",
        "api_restart_container",
        &["slug", "instance"],
        None,
        Strings,
        "",
    );
    add(
        "post",
        "/api/containers/{slug}/stop",
        "api_stop_container",
        &["slug", "instance"],
        None,
        Strings,
        "",
    );
    add(
        "post",
        "/api/containers/{slug}/start",
        "api_start_container",
        &["slug", "instance"],
        None,
        Strings,
        "",
    );
    add(
        "delete",
        "/api/containers/{slug}",
        "api_remove_container",
        &[
            "slug",
            "delete_volumes",
            "allow_delete_critical",
            "only_if_restore_unfinished",
            "critical_set",
        ],
        None,
        Object,
        "",
    );
    add(
        "delete",
        "/api/containers/{slug}/instances/{instance}",
        "api_remove_instance",
        &["slug", "instance"],
        None,
        Object,
        "Remove one extra copy of a service, when the UI scales it down.",
    );
    add(
        "get",
        "/api/containers/{slug}/logs",
        "api_container_logs",
        &["slug", "lines", "instance", "match", "since_hours"],
        None,
        Object,
        r#"The log tail, or with ``match`` and ``since_hours`` the matching lines of that window.

``filtered`` tells the caller its filter was applied: a worker from before
these parameters ignores them and returns the plain tail, which must not be
read as the window."#,
    );
    add(
        "post",
        "/api/containers/{slug}/backup",
        "api_backup",
        &["slug"],
        Some(Required("BackupRequest")),
        Object,
        r#"Export this service's irreplaceable state, encrypted HERE.

Encryption happens on the worker so the UI only ever handles ciphertext:
plaintext key material must not cross the wire even inside the fleet, and it
must not sit in the UI's memory where a different compromise would reach it.

The bundle is returned in THIS response and nowhere else. There is
deliberately no upload, sync or webhook path in the code — the absence is
what makes the guarantee checkable, rather than a policy nobody audits."#,
    );
    add(
        "post",
        "/api/containers/{slug}/backup/verify",
        "api_backup_verify",
        &["slug"],
        Some(Required("VerifyRequest")),
        Object,
        r#"Does this bundle still match what is on disk?

"I have a backup file" and "I have a backup that works" are different
claims. Believing the first is how people find a dead node and an unusable
file on the same afternoon.

Decryption happens in memory on the worker and nothing is written anywhere;
only digests are compared, so no plaintext is produced for the caller."#,
    );
    add(
        "post",
        "/api/containers/{slug}/restore",
        "api_restore",
        &["slug"],
        None,
        Object,
        r#"Restore a passphrase backup into a new container of ``slug`` on this box (issue #741).

The body is the deploy spec the UI built for a plain deploy, plus
``bundle_b64``, ``passphrase`` and ``approval``. It is read by hand, never
through a model, so no error can echo the passphrase, and it is capped.

In order: the spec passes every deploy check, and must be exactly the
catalog's (no custom image, command, env key or mount, even with a
password); the approval must be the UI's, for this action, this service,
this worker and the SHA-256 of these bytes. Then the bundle is opened here and checked by the same rules as
the command line restore, outside any lock, and orchestrator.restore_state
writes it into a new container, compares and starts it. Recipient-key
bundles are refused: their private key never comes through the dashboard."#,
    );
    add(
        "get",
        "/api/runtimes",
        "api_runtimes",
        &[],
        None,
        Object,
        r#"Container runtimes this host actually provides.

Advanced and unsupported. CashPilot never selects one: the default runtime
is what every service is tested against, and the alternatives cost real
throughput on a workload that is pure network I/O."#,
    );
    add(
        "post",
        "/api/isolation-check",
        "api_isolation_check",
        &[],
        None,
        Object,
        r#"What an earner on this host can reach (issue #451).

Starts two short-lived probe containers from the worker's own image and
removes them on every path. Creates nothing else and changes no firewall
rule; see app/isolation_check.py. The errors are structured so the UI
forwards them (main._safe_worker_detail)."#,
    );
    add(
        "post",
        "/api/layers/gvisor-check",
        "api_gvisor_check",
        &[],
        None,
        Object,
        r#"Does gVisor really protect the earners on this host? (app/gvisor_check.py)

Starts one short probe container per gVisor runtime an earner would get,
on the earners' network, and removes it on every path. The answer is
"green", "red" or "not_installed", with the reason per runtime. The
heartbeat carries the last answer (system_info.layers.gvisor_check)."#,
    );
    add(
        "post",
        "/api/isolation",
        "api_isolation",
        &[],
        None,
        Object,
        r#"Turn LAN isolation on for an upgraded worker.

Creates CashPilot's network and writes its firewall table, then answers with
the earners still on Docker's default bridge: the UI redeploys each one onto
the new network. Turning it off is the CASHPILOT_ISOLATION=off setting, never
a request, so one click cannot undo the fence."#,
    );
    add(
        "get",
        "/api/payout-addresses",
        "api_payout_addresses",
        &[],
        None,
        Object,
        r#"Payout addresses set inside this worker's running containers.

Only for services whose catalog entry declares ``payout.address_read``
(Mysterium's beneficiary, Anyone's anonrc wallet). Read-only: see
app/payout_read.py."#,
    );
    add(
        "get",
        "/api/node-earnings",
        "api_node_earnings",
        &[],
        None,
        Object,
        r#"Earnings figures a node on this worker reports about itself (issue #488).

Only for services whose catalog entry declares ``collector.node_read``
(Mysterium's TequilAPI identity). Read-only: see app/node_read.py."#,
    );
    add(
        "get",
        "/api/health-probes",
        "api_health_probes",
        &[],
        None,
        Object,
        r#"Which declared health checks hold for each node on this worker.

Only for services whose catalog entry declares ``docker.health_probe``
(Mysterium's monitoring status and recent sessions). Read-only, and only
the indexes of the checks that hold leave the worker: see
app/health_probe.py."#,
    );
    add(
        "get",
        "/api/update/info",
        "api_update_info",
        &[],
        None,
        Object,
        "Whether this install can update itself, and what it runs (issue #342).",
    );
    add(
        "post",
        "/api/update/self",
        "api_update_self",
        &[],
        None,
        Object,
        r#"Run the documented update (`docker compose pull && up -d`) via a one-shot
helper container.

Deliberately parameterless: the compose project location comes from the
labels on this worker's own container, the helper image is pinned, and the
command is fixed — the caller controls nothing that reaches Docker. The
caller still has to hold the per-worker key, and whoever holds that already
commands this worker's Docker socket through the deploy API."#,
    );
    add(
        "get",
        "/api/health",
        "api_health",
        &[],
        None,
        Object,
        r#"Health check endpoint (no auth required).

Reports whether this worker can still REPORT IN, not merely whether its own
process is listening. The container healthcheck used to be a TCP connect to
this port, which is true of a worker that has been unable to reach the UI
for days — so `docker ps` showed "healthy" throughout a 42-hour outage on
two hosts while the fleet page showed both as offline and nobody reconciled
the two. A check that cannot fail for the failure you actually have is not a
check.

Two triggers, two windows: a sustained run of counted misses (12 cycles),
OR a last-success stamp older than the separate, longer _HEARTBEAT_STALE_AFTER
wall-clock window — they are deliberately NOT the same number, because the
auth-discard ladder is cycle-counted and a wall clock equal to 12 nominal
cycles would pre-empt it on a slow host (see the constants).
The stamp is what catches a cycle that never RETURNS —
a payload helper blocking on a wedged /data mount or Docker socket freezes
the loop with the counter at zero, and only staleness can see that. It also
covers a dead heartbeat task outright. Degraded only after a full window,
so a UI restart or a brief blip does not flap the container. Deliberately
NOT degraded when no UI_URL is configured: a worker with nowhere to report
is doing exactly what it was told to.

Docker that has failed every call for _DOCKER_UNHEALTHY_AFTER degrades it
too, with or without a UI: a worker that cannot reach Docker manages
nothing, while its heartbeat goes on landing. The outage clock is read from
memory (orchestrator.docker_unreachable_for), never by calling Docker here,
so a hung socket cannot hang this endpoint; the heartbeat and the fence
check do the calls. The fix text is fixed: nothing of Docker's own answer.

The annotation is dict[str, Any] on purpose: FastAPI validates the response
against it AFTER the work is done, and a stricter type turns a future
non-str field into a 500 exactly when the endpoint has news (the api_deploy
lesson). Every value is still deliberately built as a str."#,
    );
    paths
}

// Pydantic input models from compat/http/models.jsonl. Inherited fields are
// flattened, and FastAPI drops null defaults from the published document.
fn nullable_text(name: &str, kind: &Value) -> Value {
    json!({"title": title(name), "anyOf": [kind, {"type":"null"}]})
}

fn schemas() -> Value {
    let mut schemas = json!({});
    let binding = json!({"type":"array","prefixItems":[{"type":"string"},{"type":"integer"}],"minItems":2,"maxItems":2});
    schemas["ResourceSpec"] = json!({
        "title": "ResourceSpec", "type": "object",
        "properties": {
            "cpu_shares": {"title":"Cpu Shares","anyOf":[{"type":"integer"},{"type":"null"}]},
            "mem_limit": {"title":"Mem Limit","anyOf":[{"type":"string"},{"type":"null"}]},
            "mem_reservation": {"title":"Mem Reservation","anyOf":[{"type":"string"},{"type":"null"}]},
            "oom_score_adj": {"title":"Oom Score Adj","anyOf":[{"type":"integer"},{"type":"null"}]},
        }
    });
    schemas["ResourceSpec"]["description"] = json!(
        r#"Optional Docker resource limits applied when the container is created.

mem_limit / mem_reservation follow Docker's size syntax ("768m", "2g");
oom_score_adj biases the kernel OOM killer (-1000 = sacrificed last).
cpu_shares is a *relative* weight (Docker's default is 1024) that only
takes effect while the host is contended, so it protects a latency-
sensitive earner from noisy neighbours without capping it on an idle box."#
    );
    schemas["WalletSeedSpec"] = json!({
        "title": "WalletSeedSpec", "type": "object",
        "required": ["mode"],
        "properties": {
            "mode": {"title":"Mode","type":"string","enum":["generate","import","migrate","keep"]},
            "phrase": {"title":"Phrase","anyOf":[{"type":"string"},{"type":"null"}]},
        }
    });
    schemas["WalletSeedSpec"]["description"] = json!(
        r#"What a deploy asks of a seed-file wallet (app/wallet_seed.py).

generate: make one when the node has none; import: write ``phrase`` when the
node has none; migrate: as import, for a phrase CashPilot recorded before
the file existed, and a file that holds another one wins; keep: the node
must have one already."#
    );
    schemas["DeploySpec"] = json!({
        "title": "DeploySpec", "type": "object",
        "required": ["image"],
        "properties": {
            "approval": {"title":"Approval","anyOf":[{"type":"string"},{"type":"null"}]},
            "cap_add": {"title":"Cap Add","anyOf":[{"type":"array","items":{"type":"string"}},{"type":"null"}]},
            "command": {"title":"Command","anyOf":[{"type":"string"},{"type":"null"}]},
            "devices": {"title":"Devices","anyOf":[{"type":"array","items":{"type":"string"}},{"type":"null"}]},
            "env": {"title":"Env","type":"object","additionalProperties":{"type":"string"},"default":{}},
            "expect_image": {"title":"Expect Image","type":"string","pattern":"^(sha256:[0-9a-f]{64})?$","default":""},
            "hostname": {"title":"Hostname","anyOf":[{"type":"string"},{"type":"null"}]},
            "image": {"title":"Image","type":"string"},
            "instance": {"title":"Instance","type":"integer","default":1},
            "labels": {"title":"Labels","type":"object","additionalProperties":{"type":"string"},"default":{}},
            "moved_mounts": {"title":"Moved Mounts","type":"array","items":{"type":"string"},"default":[]},
            "network_mode": {"title":"Network Mode","anyOf":[{"type":"string"},{"type":"null"}]},
            "ports": {"title":"Ports","type":"object","additionalProperties":{"anyOf":[{"type":"integer"},binding,{"type":"array","items":binding}]},"default":{}},
            "privileged": {"title":"Privileged","type":"boolean","default":false},
            "resources": {"anyOf":[{"$ref":"#/components/schemas/ResourceSpec"},{"type":"null"}]},
            "route_approval": {"title":"Route Approval","anyOf":[{"type":"string"},{"type":"null"}]},
            "runtime": {"title":"Runtime","anyOf":[{"type":"string"},{"type":"null"}]},
            "runtime_choice": {"title":"Runtime Choice","anyOf":[{"type":"string"},{"type":"null"}]},
            "settle_seconds": {"title":"Settle Seconds","type":"integer","minimum":0.0,"maximum":600.0,"default":0},
            "volumes": {"title":"Volumes","type":"object","additionalProperties":{"type":"object","additionalProperties":{"type":"string"}},"default":{}},
            "wallet_seed": {"anyOf":[{"$ref":"#/components/schemas/WalletSeedSpec"},{"type":"null"}]},
        }
    });
    let mut derived = schemas["DeploySpec"].clone();
    derived["title"] = json!("CheckedDeploySpec");
    derived["properties"]["expected_container"] =
        json!({"title":"Expected Container","type":"string","default":"none"});
    derived["properties"]["replace_existing"] =
        json!({"title":"Replace Existing","type":"boolean","default":false});
    schemas["CheckedDeploySpec"] = derived;
    schemas["ProxySpec"] = json!({
        "title": "ProxySpec", "type": "object",
        "required": ["kind"],
        "properties": {
            "exit_node": {"title":"Exit Node","type":"string","default":""},
            "host": {"title":"Host","type":"string","default":""},
            "kind": {"title":"Kind","type":"string"},
            "login_server": {"title":"Login Server","type":"string","default":""},
            "port": {"title":"Port","type":"integer","default":0},
        }
    });
    let write_only = json!({"type": "string", "format": "password", "writeOnly": true});
    for name in ["auth_key", "password", "username", "wg_config"] {
        schemas["ProxySpec"]["properties"][name] = nullable_text(name, &write_only);
    }
    schemas["ProxySpec"]["description"] = json!(
        r#"The proxy a copy leaves through. Secrets are SecretStr so a repr or a
log line can never print them."#
    );
    schemas["ProxiedDeploySpec"] = json!({
        "title": "ProxiedDeploySpec", "type": "object",
        "required": ["earner","proxy"],
        "properties": {
            "acknowledged": {"title":"Acknowledged","type":"array","items":{"type":"string"},"default":[]},
            "earner": {"$ref":"#/components/schemas/DeploySpec"},
            "expected_container": {"title":"Expected Container","type":"string","default":"none"},
            "only_if_running": {"title":"Only If Running","type":"boolean","default":false},
            "proxy": {"$ref":"#/components/schemas/ProxySpec"},
            "routed": {"title":"Routed","type":"boolean","default":false},
        }
    });
    schemas["ProxyTestSpec"] = json!({
        "title": "ProxyTestSpec", "type": "object",
        "required": ["proxy"],
        "properties": {
            "proxy": {"$ref":"#/components/schemas/ProxySpec"},
        }
    });
    schemas["ProxiedStartSpec"] = json!({
        "title": "ProxiedStartSpec", "type": "object",
        "required": ["proxy"],
        "properties": {
            "expected_container": {"title":"Expected Container","anyOf":[{"type":"string"},{"type":"null"}]},
            "expected_containers": {"title":"Expected Containers","anyOf":[{"type":"object","additionalProperties":{"type":"string"}},{"type":"null"}]},
            "group_approval": {"title":"Group Approval","anyOf":[{"type":"string"},{"type":"null"}]},
            "proxy": {"$ref":"#/components/schemas/ProxySpec"},
            "unless_tripped": {"title":"Unless Tripped","type":"boolean","default":false},
        }
    });
    schemas["ProxiedStartSpec"]["description"] =
        json!(r#"The proxy as the UI stores it now, so a start applies an edit."#);
    schemas["ProxiedRestartSpec"] = json!({
        "title": "ProxiedRestartSpec", "type": "object",
        "properties": {
            "report_stopped": {"title":"Report Stopped","type":"boolean","default":false},
        }
    });
    schemas["BackupRequest"] = json!({
        "title": "BackupRequest", "type": "object",
        "properties": {}
    });
    let text = json!({"type": "string"});
    for name in ["passphrase", "recipient_public_key"] {
        schemas["BackupRequest"]["properties"][name] = nullable_text(name, &text);
    }
    schemas["BackupRequest"]["description"] = json!(
        r#"Target for an export. Exactly one of the two must be supplied.

A passphrase arrives, is used to derive a key, and is discarded with the
request. It is never written to disk, never logged, and never returned."#
    );
    let mut derived = schemas["BackupRequest"].clone();
    derived["title"] = json!("VerifyRequest");
    derived["properties"]["bundle_b64"] =
        json!({"title":"Bundle B64","type":"string","default":""});
    derived["properties"]["recipient_private_key"] =
        json!({"title":"Recipient Private Key","anyOf":[{"type":"string"},{"type":"null"}]});
    schemas["VerifyRequest"] = derived;
    schemas["VerifyRequest"]["description"] = json!(
        r#"A bundle to check against the state currently on disk.

Recipient-mode verification needs the PRIVATE half — decryption happens in
memory on the worker and the key is discarded with the request. This is the
one moment recipient mode is not key-free, so the field says so rather than
letting someone paste a private key into something named `_public_key`
without noticing what they just did. Verify from a host you trust, or use
passphrase mode if that is not acceptable."#
    );
    schemas["ValidationError"] = json!({
        "title":"ValidationError", "type":"object", "required":["loc","msg","type"],
        "properties":{
            "loc":{"title":"Location","type":"array","items":{"anyOf":[{"type":"string"},{"type":"integer"}]}},
            "msg":{"title":"Message","type":"string"},
            "type":{"title":"Error Type","type":"string"},
            "input":{"title":"Input"},
            "ctx":{"title":"Context","type":"object"}
        }
    });
    schemas["HTTPValidationError"] = json!({
        "title":"HTTPValidationError", "type":"object",
        "properties":{"detail":{"title":"Detail","type":"array","items":{"$ref":"#/components/schemas/ValidationError"}}}
    });
    schemas
}

// The type of one schema: "string or null", "array of string", or a model name.
fn kind(schema: &Value) -> String {
    if let Some(model) = schema["$ref"].as_str() {
        return model.rsplit('/').next().unwrap_or_default().to_owned();
    }
    if let Some(any) = schema["anyOf"].as_array() {
        return any.iter().map(kind).collect::<Vec<_>>().join(" or ");
    }
    match schema["type"].as_str() {
        Some("array") => format!("array of {}", kind(&schema["items"])),
        Some(name) => name.to_owned(),
        None => "any".to_owned(),
    }
}

fn field(html: &mut String, name: &str, note: &str, schema: &Value, required: bool) {
    let need = if required { ", required" } else { "" };
    let default = schema
        .get("default")
        .map(|value| format!(", default {value}"))
        .unwrap_or_default();
    let detail = escape(&format!("{note}{}{need}{default}", kind(schema)));
    write!(html, "<li><code>{}</code> {detail}</li>", escape(name)).unwrap();
}

/// `/docs` and `/redoc`: the same plain page, written from the schema that
/// `/openapi.json` serves. It has no script and loads nothing.
fn reference(root: &str) -> Response {
    let mut body = String::new();
    for (path, item) in paths().as_object().into_iter().flatten() {
        for (method, op) in item.as_object().into_iter().flatten() {
            write!(
                body,
                "<details><summary><b>{}</b> <code>{}</code> {}</summary>",
                method.to_uppercase(),
                escape(path),
                escape(op["summary"].as_str().unwrap_or_default())
            )
            .unwrap();
            if let Some(text) = op["description"].as_str() {
                write!(body, "<p>{}</p>", escape(text)).unwrap();
            }
            body.push_str("<ul>");
            for param in op["parameters"].as_array().into_iter().flatten() {
                field(
                    &mut body,
                    param["name"].as_str().unwrap_or_default(),
                    &format!("{}, ", param["in"].as_str().unwrap_or_default()),
                    &param["schema"],
                    param["required"] == true,
                );
            }
            if let Some(request) = op.get("requestBody") {
                let schema = &request["content"]["application/json"]["schema"];
                field(
                    &mut body,
                    "body",
                    "JSON, ",
                    schema,
                    request["required"] == true,
                );
            }
            body.push_str("</ul></details>\n");
        }
    }
    body.push_str("<h2>Models</h2>\n");
    for (name, model) in schemas().as_object().into_iter().flatten() {
        write!(
            body,
            "<details><summary><code>{}</code></summary><ul>",
            escape(name)
        )
        .unwrap();
        let required = model["required"].as_array();
        for (key, schema) in model["properties"].as_object().into_iter().flatten() {
            let need = required.is_some_and(|keys| keys.iter().any(|k| k == key));
            field(&mut body, key, "", schema, need);
        }
        body.push_str("</ul></details>\n");
    }
    let root = escape(root);
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>CashPilotClub Worker - API</title>
<style>
body {{ font-family:-apple-system,BlinkMacSystemFont,sans-serif; background:#0f1117; color:#e5e7eb; padding:2rem; }}
a, b {{ color:#3b82f6; }}
details {{ background:#1a1d26; border-radius:8px; padding:.75rem 1rem; margin-bottom:.5rem; }}
summary {{ cursor:pointer; overflow-wrap:anywhere; }}
p {{ white-space:pre-line; }}
code {{ background:#2d3748; padding:.125rem .375rem; border-radius:3px; }}
</style>
</head>
<body>
<h1>CashPilotClub Worker API</h1>
<p>The full schema is <a href="{root}/openapi.json">openapi.json</a>.</p>
{body}</body>
</html>
"#
    );
    // The browser itself refuses any load, should one ever be added.
    let policy = "default-src 'none'; style-src 'unsafe-inline'";
    ([(header::CONTENT_SECURITY_POLICY, policy)], Html(html)).into_response()
}

// The static redirect document is returned as inert bytes in the replay.
const REDIRECT: &str = r##"
    <!doctype html>
    <html lang="en-US">
    <head>
        <title>Swagger UI: OAuth2 Redirect</title>
    </head>
    <body>
    <script>
        'use strict';
        function run () {
            var oauth2 = window.opener.swaggerUIRedirectOauth2;
            var sentState = oauth2.state;
            var redirectUrl = oauth2.redirectUrl;
            var isValid, qp, arr;

            if (/code|token|error/.test(window.location.hash)) {
                qp = window.location.hash.substring(1).replace('?', '&');
            } else {
                qp = location.search.substring(1);
            }

            arr = qp.split("&");
            arr.forEach(function (v,i,_arr) { _arr[i] = '"' + v.replace('=', '":"') + '"';});
            qp = qp ? JSON.parse('{' + arr.join() + '}',
                    function (key, value) {
                        return key === "" ? value : decodeURIComponent(value);
                    }
            ) : {};

            isValid = qp.state === sentState;

            if ((
              oauth2.auth.schema.get("flow") === "accessCode" ||
              oauth2.auth.schema.get("flow") === "authorizationCode" ||
              oauth2.auth.schema.get("flow") === "authorization_code"
            ) && !oauth2.auth.code) {
                if (!isValid) {
                    oauth2.errCb({
                        authId: oauth2.auth.name,
                        source: "auth",
                        level: "warning",
                        message: "Authorization may be unsafe, passed state was changed in server. The passed state wasn't returned from auth server."
                    });
                }

                if (qp.code) {
                    delete oauth2.state;
                    oauth2.auth.code = qp.code;
                    oauth2.callback({auth: oauth2.auth, redirectUrl: redirectUrl});
                } else {
                    let oauthErrorMsg;
                    if (qp.error) {
                        oauthErrorMsg = "["+qp.error+"]: " +
                            (qp.error_description ? qp.error_description+ ". " : "no accessCode received from the server. ") +
                            (qp.error_uri ? "More info: "+qp.error_uri : "");
                    }

                    oauth2.errCb({
                        authId: oauth2.auth.name,
                        source: "auth",
                        level: "error",
                        message: oauthErrorMsg || "[Authorization failed]: no accessCode received from the server."
                    });
                }
            } else {
                oauth2.callback({auth: oauth2.auth, token: qp, isValid: isValid, redirectUrl: redirectUrl});
            }
            window.close();
        }

        if (document.readyState !== 'loading') {
            run();
        } else {
            document.addEventListener('DOMContentLoaded', function () {
                run();
            });
        }
    </script>
    </body>
    </html>
        "##;
