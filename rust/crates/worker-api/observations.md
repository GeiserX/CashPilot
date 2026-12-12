# Worker observations

Supply synthetic data through `Fixture` under `observations`. A missing catalog returns an empty list for each GET. A present catalog and a `runtime_error` string simulate a top-level reader exception and return HTTP 503 with that detail.

```json
{
  "observations": {
    "catalog": [
      {
        "slug": "sample",
        "payout": {"address_read": {"command": ["recorded"], "pattern": "target=(sample)"}},
        "collector": {"node_read": {
          "command": ["recorded"],
          "node": "id=([a-z]+)",
          "balance": "balance=([0-9]+)",
          "lifetime": "lifetime=([0-9]+)"
        }},
        "docker": {"health_probe": {
          "command": ["timeout", "12", "recorded"],
          "checks": [{"pattern": "failed", "answered": "read", "means": "Offline"}]
        }}
      }
    ],
    "copies": [
      {
        "slug": "sample", "instance": 1, "status": "running",
        "address_read": {"output": "target=sample"},
        "node_read": {"output": "id=alpha balance=1 lifetime=3"},
        "health_probe": {"output": "read failed", "elapsed_ms": 250}
      }
    ]
  }
}
```

The catalog uses the reference service fields. Only running copies with matching slugs participate. Each copy defaults to managed, unproxied and instance 1. Set `managed` to false or `proxied` to true to exclude it. Optional `listings` maps each slug to a listing observation. A listing failure skips that service. A missing copy read simulates a failed read.

| Route | Input and projection |
| --- | --- |
| GET `/api/payout-addresses` | `payout.address_read` selects capture 1 from `address_read.output`. This reader takes precedence over a valid `payout.address_file`. File observations use `address_file` with `archive_bytes`, `members`, `kind` equal to `file`, optional `member_bytes` and a synthetic JSON string in `payload`. The catalog supplies the path, format, field, chain and critical volume targets. |
| GET `/api/node-earnings` | `collector.node_read` selects the first node, balance and lifetime captures from `node_read.output`. Optional `settled_net` and `settled_fees` patterns each need one capture. Both totals require valid matches. |
| GET `/api/health-probes` | `docker.health_probe` checks run over `health_probe.output`. Each check declares `means`, `pattern` and optional `items`, `answered` and positive integer `min_matches`. Responses contain a declaration fingerprint and check indexes or an error. |

Command observations default to empty text, zero `exit_code` and zero `elapsed_ms`. Reads and listings accept `failure` strings. Use `timeout` to consume the read deadline or `offline` for a generic failure. Health reads also accept `proxy` with optional boolean `policy_stale`. Health listings and reads use `busy: true` for unavailable slots. Health deadlines use injected milliseconds, with 15 seconds per operation and 40 seconds per batch. Reuse the same router to exercise the resume cursor. Address and earnings reads allow 10 seconds.

Replay begins at decoded command output and archive metadata. No command runs and no file, network, wallet or provider is accessed. Rust regex syntax applies, with the shipped Anyone trailing hex lookahead handled explicitly. Other Python-only regex features are unsupported. Use synthetic values only.
