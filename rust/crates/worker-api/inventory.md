# Worker inventory

Reference revision `c3c833f` defines the two GET handlers in `server/app/worker_api.py` lines 3106–3135. Neither handler takes query parameters. The shared router handles access and method checks.

- `GET /api/status` counts every copy and counts only the exact status string `running` as running. An inventory exception leaves both counts at zero. The Docker probe, UI connection and current routing setting remain independent.
- `GET /api/containers` returns the ordered array. A raised `RuntimeError` gives HTTP 503 with its message in `detail`. Other uncaught exceptions give the default plain-text HTTP 500. A listing failure absorbed inside the orchestrator yields HTTP 200 with an empty array.

The cache and light scan follow `server/app/orchestrator.py` lines 7038–7054 and 7155–7301. Routing follows `server/app/route_gate.py` lines 69–71. Reference tests include `TestStatusAndListEndpoints` in `test_worker_api_coverage.py`, `test_status_says_whether_it_is_proxied_only_now` in `test_route_at_deploy.py`, `TestGetStatusLight` in `test_orchestrator_coverage.py` and the light inventory exclusion test in `test_proxy_tunnel.py`.

## Synthetic fixture

Pass a request-local `Fixture` with an optional `inventory` object. The following input yields two copies of one service, one running.

```json
{
  "inventory": {
    "name": "lab",
    "client_id": "sample",
    "docker_available": true,
    "ui_connected": true,
    "proxied_only_env": "on",
    "cache": {"entries": [], "age_seconds": 0},
    "light": {
      "managed": [
        {"id": "a", "slug": "demo", "name": "local", "status": "running", "image": "repo:1"}
      ],
      "image_map": {"repo": "demo"},
      "candidates": [
        {"id": "b", "name": "manual", "status": "exited", "image": "repo:2"}
      ]
    }
  }
}
```

All fields are optional unless a row is supplied. The empty fixture uses name `worker`, client ID `fixture-worker`, false flags and an empty inventory. The string `proxied_only_env` accepts `1`, `true`, `yes` or `on` after trimming and case folding. Set `runtime_error` to a string or `unexpected_error` to true to simulate a raised cache read exception before either data source is used.

- `cache.entries` holds ordered per-container dictionaries from the full statistics collector. A nonempty cache younger than 600 seconds wins. Age defaults to zero. Cached dictionaries retain optional fields, explicit nulls and missing keys.
- `light.managed` and `light.candidates` hold ordered observations with string `id`, `name`, `status` and resolved `image`. Optional fields include `short_id`, fallback `image_id`, `created`, `runtime`, `network`, `advertised_address`, paired `fatal` and `fatal_at`, and boolean `unreadable` to skip a damaged record. The full ID distinguishes copies. The reported short ID defaults to that ID.
- Managed observations also accept `slug`, `category`, `deployed_by`, `instance` as an integer or label string, boolean `proxied`, object `shape`, `held` with optional object `held_reason`, and stop facts `finished_at`, `exit_code` and `restart_policy`. The boolean `light.drift_warnings` defaults to true. Proxied IDs stay excluded from both scans.
- `light.image_map` maps image references and repositories to service slugs. An empty map skips the candidate scan. Boolean `light.listing_failed` or, during that scan, `light.external_failed` discards the inventory.

The fixture supplies the full cache snapshot, resolved image references, catalog mapping and results of per-container inspections. It performs no cache refresh, Docker calls, host reads or log inspection. Each request is independent.
