# cashpilot-deployment-api

In-process Axum replay for synthetic data only. Use `routes()` with Tower. Each
new router has independent in-memory records, pending copy flags and drift
fingerprints. Clones share them. Successful POSTs carry
`x-cashpilot-dry-run: true`. The wire values `deployed` and `renamed` describe
simulated outcomes. No host, provider, process, database or worker is contacted.

Inject `Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)` as
request extensions. Missing callers receive 401. Reader and fleet roles receive
403. POSTs require an owner. The catalog and message tables come from the
server checkout via `cashpilot-catalog` and `cashpilot-i18n`. An explicit
`routes_with_catalog(services_dir)` expects sibling `app/i18n` tables.
The host chooses the services tree with `use_catalog(dir)` before the first
`routes()` call; the library reads no environment. The offline comparison passes
the same verified services directory as the reference. A missing or relative
directory is refused with an error. Without a choice, tests and development
builds read the checkout's own tree. Each router keeps independent simulated
writes while reusing the immutable catalog.

| Method and path | Decision |
| --- | --- |
| GET /api/services/{slug}/preflight | Advisory findings in source order. Optional worker_id, planned comma-separated IDs and instances. |
| GET /api/services/{slug}/disclosure | Five questions, explicit unknowns, missing answers and traffic verdict. |
| GET /api/services/{slug}/deploy-risk | Attribution, LAN exceptions and mining fees. |
| GET /api/disclosure/coverage | All catalog statuses, sorted unique missing slugs. |
| POST /api/services/{slug}/drift/ignore | Required worker_id. Store a catalog fingerprint under slug and worker. |
| POST /api/deploy/{slug} | Validate and record a synthetic plan. |
| POST /api/deploy/{slug}/device-names | Preview old and new template names, missing labels and pending copies. |
| POST /api/deploy/{slug}/device-names/copies | Retry pending copies in fixture order, excluding the routed original. |

The last three paths accept optional `worker_id`. Omit it only with one online
non-Desktop worker reporting a nonempty URL marker. Send a JSON object with
optional `env` (public test strings), `hostname`, `image`, `instances`, `route`,
`route_acknowledged`, `allow_shared_identity`, `replace_existing`,
`expected_containers` and `rename_devices`. Only the copy retry permits no body.

## Fixture example

```json
{
  "locale": "en",
  "hostname_prefix": "cashpilot",
  "workers": [{
    "id": 7, "client_id": "node-a", "name": "Lab", "status": "online",
    "url": "invented", "containers": [{"slug": "honeygain", "status": "running"}],
    "apps": [], "system_info": {"arch": "amd64", "egress_ip": "exit-home",
      "features": ["proxy_tunnel", "proxied_if_running"], "docker_available": true,
      "proxied": [{"slug": "honeygain", "proxy_id": 3, "status": "running", "held": false}]},
    "observations": {"honeygain": {"container_id": "demo-copy", "targets": {"p3": "0123456789ab"}}}
  }],
  "deployments": [{"slug": "honeygain", "worker_id": 7, "spec": {
    "instances": 1, "present": ["HONEYGAIN_EMAIL", "HONEYGAIN_PASSWORD"],
    "env": {"HONEYGAIN_DEVICE_NAME": "cashpilot-cashpilot"}
  }}],
  "proxied_copies": [{"slug": "honeygain", "worker_id": 7, "proxy_id": 3,
    "rename_pending": true, "acknowledged": ["account_risk"]}]
}
```

Supply only invented observations. Use `present` for field names whose values
are unavailable, either on the spec or the worker's per-slug observations.
An `exit-*` label stands for a normalized public exit, as in fleet-summary-api.
Worker JSON columns also accept encoded JSON. Other optional observations
include `identity_workers` (field name to conflicting worker IDs), `kept_mounts`
and `failed_volumes`. Specs can include `route.proxy_id`, `route.acknowledged`,
`custom_image`, `ports_changed`, `has_mounts`, `mounts_changed` and
`command_changed`. Optional top-level `proxies` rows use id, kind and
state.capped_at. `custom_services` takes synthetic public service definitions
with custom- slugs. `deleting` lists custom slugs with deletion in progress.

## Evidence and limits

Targets CashPilot c3c833f, the eight entries in `compat/http/routes.jsonl`,
`app/main.py`, `deps.py`, `preflight.py`, `disclosure.py`, `lan_isolation.py`
and `drift.py`. The Tower cases in `tests/routes.rs` follow the corresponding
Python preflight, replacement, disclosure, LAN isolation, device-name, drift
and deploy route tests.

This is a partial deploy simulation. It does not build commands, process
credentials, approve step-up requests, manage wallets, register devices,
perform live replacement checks, resolve mounts or create tunnels. Success
assumes the supplied observations, with absent target IDs treated as no known
replacement. No concurrency races, rollback, provider errors or worker-side
refusals are replayed beyond explicit copy failure flags. Validation errors
approximate FastAPI for malformed bodies. Public exits use labels, and
collector URL exceptions follow the pinned Storj registry entry. New plans
retain presence and public template names only for environment fields.
