# Worker update replay

Both `GET /api/update/info` and `POST /api/update/self` ignore the request body and query. The router supplies authorization. The handlers read only the `updates` object inside `Fixture`. With no observations, GET reports an unidentified worker and POST returns a structured 409 refusal.

A synthetic worker-only success uses the following fixture.

```json
{
  "updates": {
    "version": "3.5.0",
    "worker": {
      "project": "demo",
      "working_dir": "/sample",
      "service": "w",
      "image": "worker:3.5.0"
    },
    "resolved": {"w": {"image": "worker:3.5.1"}},
    "helper": {"id": "1234567890abcdef"}
  }
}
```

## Observations

- `upgrade_mode` and `version` hold the raw operator setting and running build string. `busy: true` means the worker's update lock is held. `runtime_error` is a synthetic availability error message for either route.
- `worker` and `ui` contain normalized `project`, `service`, `image` and `ports` observations. The worker also has `working_dir` and an optional comma-separated `env_files` string of invented paths. `ui_error` can be `missing`, `proxy` or `other`. `updater_status` can be `running`, `exited` or `error`.
- `resolved` maps each service name to its simulated configuration. Supply an object for every selected service. Both observed and resolved `ports` arrays use rows with `host_ip`, `published`, `target` and `protocol`. The resolved worker's `image` determines downgrade risk. `pending` lists unfinished change names. `records_unreadable: true` simulates a failed read.
- An optional `proxy` object selects proxy mode. It takes `raw_socket_usable`, `digest_path`, `compose_dir` and comma-separated `bind_mounts`. `proxy_policy_current` is true only when the file at `digest_path` holds the digest of the policy this build renders. An empty or missing `digest_path` falls back to `CP_PROXY_DIGEST_PATH`, then to `/run/cashpilot-docker/policy.digest`. A missing or unreadable file reports `proxy_policy_current: false`. Resolved services can include `volumes`, `devices`, `gpus`, `deploy.resources.reservations.devices`, `privileged`, `cap_add`, `pid`, `ipc`, `userns_mode`, `cgroup`, `security_opt` and `runtime` for policy comparisons.
- `preflight.error` accepts `pull`, `start`, `timeout` or `unreadable`. A nonzero `preflight.exit_code` uses the final 600 characters of trimmed synthetic `preflight.stderr`.
- `helper.status_code` simulates a start failure at 400 or above, including 409 contention. Either `preflight.proxy_refusal` or `helper.proxy_refusal` supplies a synthetic refusal reason. Success uses the first 12 characters of `helper.id`, defaulting to twelve zeros.

The replay produces English responses and keeps no state between requests. A unit test observes the proposed scope and downgrade flag. No executable helper, persistent lock or external client exists here. The only filesystem access is the read of the proxy digest file. Operator guidance is inert response text.
