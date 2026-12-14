# Synthetic Compose previews

`routes()` accepts trusted per-request extensions `Caller { uid, role }` and
`Fixture(Value)`. A missing caller gets 401. Reader and fleet callers get 403.
Offline clients can deserialize the fixture into `Inventory` and call
`Inventory::preview(selection, arch, worker_id)` directly.

| Route | Selection |
| --- | --- |
| GET `/api/compose/{slug}` | One known service. Missing slug returns 404. Unavailable, fence-gated or imageless services return 400. |
| POST `/api/compose` | JSON `slugs` array of strings in first-occurrence order. Skips unknown, unavailable, fence-gated and imageless entries. |
| GET `/api/compose` | Eligible services in fixture order, requiring a base image. |

All three return YAML as UTF-8 plain text. An empty selection returns 400.
Optional `arch` and `worker_id` come from the GET query or POST object.
Missing or blank architecture selects the base image. Machine aliases select
amd64, arm or arm64 overrides. Unknown architectures return 400 and unknown
workers return 404. GET checks worker existence before architecture. POST
checks architecture first. Errors have a JSON `detail` string or a 422 array.

## Public replay

The Tower replay in [tests/routes.rs](tests/routes.rs) injects the shared
fixture and each case's caller separately. Only the POST body goes on the wire.

```json
{
  "fixture": {
    "workers": [{"id": 7}],
    "services": [
      {"slug": "tiles", "docker": {
        "image": "preview-tiles:base",
        "image_by_arch": {"arm64": "preview-tiles:wide"},
        "env": [{"key": "BANNER", "default": "Price $5"}]
      }}
    ]
  },
  "cases": [
    {"caller": {"uid": 1, "role": "owner"}, "method": "GET", "uri": "/api/compose/tiles", "status": 200, "image": "preview-tiles:base"},
    {"caller": {"uid": 1, "role": "writer"}, "method": "GET", "uri": "/api/compose?arch=aarch64&worker_id=7", "status": 200, "image": "preview-tiles:wide"},
    {"caller": {"uid": 1, "role": "writer"}, "method": "POST", "uri": "/api/compose", "body": {"slugs": ["tiles"]}, "status": 200, "image": "preview-tiles:base"},
    {"caller": {"uid": 1, "role": "reader"}, "method": "POST", "uri": "/api/compose", "body": {}, "status": 403, "detail": "Read-only token"},
    {"caller": {"uid": 1, "role": "fleet"}, "method": "GET", "uri": "/api/compose/tiles", "status": 403, "detail": "The fleet key only enrolls workers"},
    {"caller": null, "method": "GET", "uri": "/api/compose", "status": 401, "detail": "Not authenticated"}
  ]
}
```

Supply only invented public data. The two arrays default to empty. Each worker
has an integer ID only. Give each service a unique slug and optional `name`,
`category`, `status` and `docker`. Use simple ASCII identifiers and synthetic
`preview-*` images with optional simple tags. Additional Docker fields are
`fence_gated`, `init`, `stop_timeout` and `resources` with `mem_limit`,
`mem_reservation`, `cpu_shares` and `oom_score_adj`. Public env entries use
`key` (THEME, COLOR, BANNER, DISPLAY_NAME or MESSAGE), optional `default`,
`required` and `label`. Dollars double once. Missing required values get
angle-bracket placeholders. The literal `preview` substitutes for `{hostname}`.

## Evidence and limits

Based on CashPilot c3c833f, app/main.py lines 11114–11188, deps.py, arch.py,
compose_generator.py, constants.py, catalog.py, the [route inventory](../../compat/http/routes.jsonl)
and test_compose.py, test_main_routes.py, test_arm_first_class.py,
test_coverage_gaps.py and test_auth_precedes_body_validation.py.

The Tower tests use the [public metadata catalog](../../compat/metadata-http/inputs.json)
to check the complete single, arm64, multi and all responses, including the
pinned generator's comments, field order, scalar quoting and final newline.
The instructions in the header are inert text. Only the empty JSON object
for missing `slugs` and the literal query marker `worker_id=bad` include
`input` in validation errors. Other rejected inputs and context are omitted.

Excluded Docker fields include commands, entrypoints, mounts, ports, networking,
capabilities, GPUs and other devices. Named requests refuse excluded definitions
with 400. The all-services preview skips them. No private settings, real catalog
loading, device observations, host access, execution or deployment. YAML quoting
outside the public examples can differ from PyYAML. English only. Validation
uses signed 64-bit worker IDs and caps JSON bodies at 2 MiB. JSON error offsets
and coercions can differ from FastAPI. The host supplies trusted public fixtures
and identity.
