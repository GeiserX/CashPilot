# Proxied worker replay

The eight operations share the prefix `/api/proxied/{slug}/{proxy_id}`.
Use GET and POST on `/deploy`, POST on `/stop`, `/start`, `/start-checked`
and `/restart`, GET on `/logs`, and DELETE on the prefix itself.

## Fixture

Only the `proxied` section supplies observations. All observations must be
invented and any diagnostic text must already be safe for display.

```json
{
  "proxied": {
    "persist": true,
    "version": "v3.0.0",
    "copies": [
      {
        "slug": "demo",
        "proxy_id": 3,
        "container_id": "first",
        "status": "running",
        "logs": [{"age_hours": 1.5, "text": "sample line\n"}]
      }
    ],
    "catalog": {"demo": {"proxy_risk": true}},
    "observations": {"demo/3": {"exit_ip": "192.0.2.4", "country": "FI"}}
  }
}
```

An empty fixture starts with no copies. By default every request uses its
own inventory. Set `persist` to true on each request in a sequence to reuse
one inventory across clones of the same router. The first such request
seeds it. Later requests still read their own catalog and observations.
Creating a new router starts a separate sequence.

The [HTTP replay](../../compat/worker-http/README.md) uses a fresh inventory
per deploy. The first new copy ID is the lowercase SHA-256 hex digest of
`fixture:1:<copy name>` and the tunnel ID is the digest of its name. The
Python doubles use the names chosen by the worker so both IDs remain part
of the response comparison.

- Each copy needs a unique pair of `slug` and integer `proxy_id` plus
  a nonempty `container_id` other than `none`, which is reserved for an
  absent copy. Status defaults to `running`. Optional flags
  are `held`, `tripped`, `unfinished`, `recovery_conflict`, `routed`,
  `isolated`, `legacy`, `legacy_live`, `tunnel_missing` and `not_ready`.
- Set `replace_on_start` for a Start that needs to check records before
  replacing members. Each member's optional `recorded_id` represents
  the previously observed ID. A group offer requires a persistent sequence
  for confirmation. Use 64 lowercase hexadecimal digits for each member ID.
  The offer is an in-memory test identifier tied to that selection and map.
  A held peer other than the selected copy is neither checked nor offered.
  A Start that replaces members gives each moved member a new ID; an
  in-place Start keeps the IDs.
- Each entry of `logs` represents one line, oldest first. Include any
  trailing newline in `text`. Missing `age_hours` means zero. A plain
  tail concatenates raw entries. Windowed reads join matches with newlines.
- `catalog[slug]` accepts flags `gpu`, `udp`, `proxy_risk`, `tun_device`,
  an uppercase `cap_add` allowlist and an array of `direct` instance names.
- `observations["slug/decimal-id"]` accepts `lookup_failed`, `deploying`,
  `removing`, `deadline_elapsed`, `lost_deploy_reply`, `runtime_lookup_failed`,
  `tailscale_ready`, `wireguard_valid` and `critical_approved` flags.
  A `lost_deploy_reply` copy is left with the optional string
  `lost_deploy_status`, which defaults to `exited`.
  Arrays `runtimes`, `blocked_volumes` and `critical_deviations` represent
  external validation inputs. Optional strings are `exit_ip`, `country`
  and `flush_error`. The latter produces a durability warning.
- An optional observation `failure` takes a `kind` and safe synthetic
  `message`. Kinds include `missing`, `network`, `unavailable`, `refusal`,
  `api_error`, `tunnel`, and `runtime`. The last two accept `status_code`
  from 400 through 599 and default to 409. Unknown kinds give a generic 500.

## Limits

This replay uses English messages, deterministic IDs and precomputed
external observations. It performs no real operations or signing and
ignores credential fields. It models busy operations through observations
and does not simulate timing, partially moved containers, or recovery
journals. No state crosses into the direct deployment routes. Rust regex
syntax excludes Python lookaround and backreferences. Some Pydantic
coercions, validation of unrelated deploy fields, malformed JSON offsets
and multi-error responses differ. Validation errors omit request inputs.
