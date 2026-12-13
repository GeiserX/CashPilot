# Synthetic lifecycle observations

The fixture describes one request for the slug in the path. All fields below
live in `fixture.lifecycle`. An empty fixture models one managed primary
copy with empty logs, no volumes and no known image reference. Set
`copies: []` to model a missing service. No request changes later fixtures.

For example, `GET /api/containers/demo/logs?instance=2&match=ready&since_hours=6`
returns `{"logs":"ready","filtered":true}` with this fixture.

```json
{
  "lifecycle": {
    "copies": [
      {"instance": 1},
      {"instance": 2, "logs": [
        {"age_hours": 7, "text": "ready earlier\n"},
        {"age_hours": 1, "text": "starting\nrea"},
        {"age_hours": 1, "text": "dy\n"}
      ]}
    ]
  }
}
```

## Operations and copies

- `copies` lists managed direct copies in observation order. Each has an
  integer `instance` (default 1), optional `name` (default `cashpilot-{slug}`
  with `-{instance}` for extras), optional synthetic `identity_digest`,
  `volumes`, `logs`, and the image observations below.
- `copies[].route_refused` is an optional external route decision containing
  `error` and `message` strings. Start and restart honor it. Stop ignores it.
- `failure` injects the requested operation's exception. Use
  `{"kind":"value","message":"gone"}`, `{"kind":"runtime","message":"offline"}`,
  `{"kind":"container_runtime","status":409,"message":"busy"}` or
  `{"kind":"daemon"}` for the image transport failure. Use absent copies
  for a specific container lookup miss or a retry after primary removal.
- Boolean observations `route_busy` (a timed-out deploy lock), `restoring`,
  `removing`, `deploying`, `operating`, `restore_unfinished` and
  `record_unreadable` model the relevant guards. They default to false.
- `copies[].logs` contains ordered synthetic UTF-8 chunks. Each has
  `text` and optional numeric `age_hours` (default 0). Include any timestamps
  in the text. Split records should use the same age across chunks.

## Removal

- `approved` is the harness's decision for this exact critical deletion,
  default false. `approval_error` overrides it with a rejection reason.
  No approval header is read. The handler still compares the request's
  `critical_set` to the observed volume names and creation times.
- `critical_targets` maps catalog mount paths to descriptions. An omitted
  map means unknown catalog status and blocks all named primary volumes for
  review. An empty object means a known catalog with no critical targets.
- `copies[].volumes` lists named volume mounts with `name` and `target`.
  For critical volumes, `created` is a creation stamp, an empty string for
  an absent volume, or null for an unknown stamp. Optional `age_seconds`
  below two makes the stamp unknown. Supply a different `final_created`
  for replacement during removal, an empty `final_created` for a volume
  already gone (reported as deleted), or `failed: true` for a deletion failure.
  A mounted volume marked `replaced` blocks a partial-restore-only delete.
- `restore_volumes` lists volume observations from an unfinished restore.
  Unmounted entries marked `replaced`, `unverified` or `unread` are retained
  and reported. A mounted entry marked `replaced` is an ordinary mount. Other held volumes require review even without a primary.
- `copy_volume_sources` lists catalog volume base names for per-copy data.
  Only mounts matching a base plus the copy suffix qualify.
  `digests_unavailable` simulates a failed identity lookup during cleanup.
- `proxied` lists removed proxy container names. `proxy_error` supplies a
  cleanup failure instead. `deploying_before` and `deploying_after` are
  arrays of numeric proxy IDs. `starts_before` and `starts_after` map proxy
  ID strings to deployment counts for this slug.

## Images and limits

Each copy can supply `image_ref`, `image_id`, `container_id`, `status`,
`set_aside` (boolean) and `repo_digests` (array of `repository@digest`
strings). The latest image observation supplies `latest_id` and
`latest_digests` at the lifecycle level. Optional `pull_error` supplies
the reason for a failed floating tag check.

Responses use English. Log matching uses Rust regex syntax, which excludes
Python lookaround and backreferences. Age comparisons use the supplied
chunk age directly. Use invented inputs only. URL cleanup covers synthetic
URL user information and image error queries. The replay has no live
redaction registry, persistent state, real operations or approval checks.
