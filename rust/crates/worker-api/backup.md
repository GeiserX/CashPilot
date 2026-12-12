# Worker backup replay

Use synthetic observations under `Fixture["backup"]` for these three POST routes.

| Path | Request | Response |
| --- | --- | --- |
| `/api/containers/{slug}/backup` | Supply one placeholder in `passphrase` or `recipient_public_key`. | A base64 replay bundle, byte count, slug, sorted targets and state ID. |
| `/api/containers/{slug}/backup/verify` | Supply the export's `bundle_b64` and the matching field shape in `passphrase` or `recipient_private_key`. | Invalid files return 400. Opening failures return 200 with `ok: false`. An opened bundle reports whether the manifest digests match. |
| `/api/containers/{slug}/restore` | Supply a catalog deploy spec plus `bundle_b64`, a passphrase placeholder and a nonempty approval placeholder. | An approved simulation compares the supplied manifests and returns a file count, target list and bundle digest. Worker refusals carry `restored: false` or a nonempty `left` list. |

## Example fixture

For slug `demo`, use this same fixture on export and restore. The restore spec uses image `demo:1` with `volumes` set to `{"demo-data":{"bind":"/var/lib/demo"}}`.

```json
{
  "backup": {
    "catalog": {
      "image": "demo:1",
      "targets": {"/var/lib/demo": "demo-data"}
    },
    "live": {
      "demo": {
        ".": ["dir", 493, 0, 0, ""],
        "sample": ["file", 384, 1000, 1000, "fake-digest"]
      }
    },
    "state_id": "before",
    "approval": "accepted",
    "restored_state_id": "after"
  }
}
```

The manifest maps each target's last path component to relative paths. Each entry gives kind, mode in decimal, user ID, group ID and a synthetic digest or link target. Use `.` for the directory itself. Supported kinds are `dir`, `file`, `symlink` and `hardlink`. A missing live manifest gives one sample file per target.

## Optional observations

| Fields | Meaning |
| --- | --- |
| `catalog` | Replaces the default service for the requested slug. Set `targets` to a map from critical mount paths to named volumes. An empty source models a host folder. Additional fields are `image`, `command`, lists `env` (names), `mounts` (other targets), `cap_add`, `devices`, and booleans `host_network`, `fence_gated`. Defaults cover ProxyBase, Mysterium, Anyone, Storj and Sia. Unknown slugs have no critical state. |
| `worker`, `state_id`, `read` | Worker name, nullable source fingerprint and optional read failure. Use `missing`, `restoring`, `unfinished`, `deploying`, `unavailable` or `failed`. |
| `sizes`, `entry_count`, `unpacked_bytes` | Per-target archive byte counts, total entry count and unpacked bytes. The limits are 64 MiB total for a read, 20,000 entries and 256 MiB unpacked. |
| `recipient_usable`, `opens`, `checksum_ok` | Set any to false to inject the corresponding failure. Only placeholder lengths, types and hex shapes are checked locally. |
| `runtimes` | List of available runtime names. Defaults to a list containing `runc`. Null simulates an unreachable daemon. |
| `approval`, `approved_sha256`, `approved_slug` | Approval defaults to rejected. Use `accepted`, `used`, `expired`, `unsigned` or `mismatch`. An accepted decision can additionally require a particular bundle digest and service. |
| `archived`, `readback` | Synthetic manifests for the opened bundle and the simulated read after writing. They default to `live` and `archived` respectively. Supply the original `archived` when `live` changes. |
| `existing_container`, `existing_volumes` | A container name or list of volume names already present. |
| `restore`, `left` | Inject `unavailable`, `busy`, `deploying`, `removing` or `failed`. A failed cleanup can name residual objects in `left`. A read-back mismatch derives the held volumes from the catalog. |
| `container_id`, `started`, `restored_state_id` | Simulated container ID, start result and nullable destination fingerprint. |

## Scope

Use invented data only. The deterministic synthetic envelope carries a length-prefixed JSON header and its SHA-256 checksum. It holds no archive or credentials. Its digest covers sorted manifest JSON. It provides no encryption or authentication and cannot restore real CashPilot data. Approval replay, opening failures and runtime outcomes come from the harness. No worker state persists between requests.

Replay compares normalized manifests. Tar parsing, member ordering, extraction, filesystem resolution, command quoting, host-specific deploy policy, full Pydantic coercion and real container lifecycle behavior are outside this simulation. Validation errors omit submitted inputs.
