# Direct deployment replay

The worker exposes `POST /api/containers/{slug}/deploy` plus `GET` and
`POST /api/containers/{slug}/deploy-checked`. Each request reads its own
`Fixture` under `deployment`. An empty fixture has no existing containers.
A valid POST with just an image then returns
`{"status":"deployed","container_id":"dry-run"}`. No operation changes
the observations for a later request.

## Example replacement

For a POST to `/api/containers/demo/deploy-checked` with the body
`{"image":"sample","expected_container":"first","settle_seconds":10}`,
the following fixture models a successful replacement.

```json
{
  "deployment": {
    "targets": {"demo": {"1": "first"}},
    "outcome": {
      "kind": "success",
      "container_id": "second",
      "image_update": {"old_image": "old", "new_image": "new", "old_kept": ""}
    }
  }
}
```

To replay a stale request, change the observed target to `"second"` and keep
the same body. The response becomes a structured 409 with the current ID.
Only the legacy URL returns a plain 409 for an omitted target. A request
with `replace_existing: true` and a default target gets the Desktop refusal.

## Observation fields

All fields are optional. Use invented data and safe diagnostic text only.

| Field | Meaning |
| --- | --- |
| `targets[slug][instance]` | Current ID by slug and decimal instance key. Missing means `"none"`. |
| `lookup_failed` | Set true to model an unavailable inventory. |
| `rechecked_target` | Optional second ID observation during a POST, including `"none"` for a disappearance. |
| `version` | Build string for the old UI refusal. Defaults to a development build. |
| `running`, `pulled_image` | Optional existing container state and observed image ID for updates with positive settle time. |
| `runtimes` | Registered runtime names, default `["runc"]`. Explicit null models an unavailable daemon. |
| `catalog[slug]` | Validated service entry with optional `name`, `device_link.id_env` and `docker` fields listed below. |
| `gpu` | Optional `grant_error` and `status_code`, or `granted: true` with optional `proxy_fix` and `missing` diagnostics. |
| `compose_dir`, `allowed_volume_roots` | Compose directory and list of already approved absolute roots. |
| `realpaths[source]`, `bind_refusals[source]` | Resolved path or proxy refusal reason for a requested source. Paths otherwise use lexical POSIX normalization. |
| `critical_deviations` | List of differences reported by the synthetic catalog comparison. |
| `checks.approval`, `checks.route_approval` | Independent synthetic verifier results with boolean `accepted` and optional failure `reason`. Acceptance defaults to false. Only field presence is considered on the request side. |
| `routed`, `route_lookup_error`, `routed_copy` | Route lock flag, failure text when leaving a route, or an existing copy with numeric `proxy_id` and `name`. |
| `outcome` | Synthetic operation result after validation and target checks. |

The catalog's `docker` object may declare `image`, `image_by_arch`, `fence_gated`,
`network_mode`, `cap_add`, `devices`, `serial_devices`, `volume_per_copy`,
`volumes` (source and target strings separated by a colon), and `env` (key
and label objects for the device ID).

## Dry-run outcomes

| `outcome.kind` | Inputs and result |
| --- | --- |
| `success` or omitted | `container_id`, optional `identity_digest`, `kept_mounts` entries with `target`, `kept`, `requested`, and `image_update` with `old_image`, `new_image`, `old_kept`. Only recognized fields appear in the response. |
| `network` | Plain 409 from `message`. |
| `critical_mount`, `route` | Structured 403 from `message`. Route uses `code`, defaulting to `route_locked`. |
| `image_update_failed` | Structured 409 computed from `restored` and `verified` (both default true) and `message`. |
| `runtime` | Plain `message` with `status_code` of 400, 403, 409 (default) or 503. |
| `api_error` | A nonempty `proxy_refusal` gives 403. Otherwise `explanation` or `message` gives a single-line 409 capped at 300 characters before prefixing. |
| `unexpected` or unknown | Generic 500. |

This replay uses English messages and synthetic JSON inputs. It omits wallet
handling, credentials, commands, live operations, and persistent state.
The checked URL also omits validation inputs containing environment or
approval data. Synthetic diagnostics must already be safe. The replay removes
HTTP query strings where the worker filters diagnostics. Malformed JSON
offsets, uncommon coercions and ordering within nested maps can differ from
FastAPI and Pydantic.
