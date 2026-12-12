# cashpilot-config

This crate parses a snapshot of public, credential-free settings from CashPilot
`c3c833f4`. Provide a lookup over an in-memory map. Missing keys return `None`
and explicit empty values return `Some("")`. The worker also takes its hostname.

```rust
use cashpilot_config::{ServerSettings, WorkerSettings};
use std::collections::HashMap;

let values = HashMap::from([("CASHPILOT_FLEET_PORT", "off")]);
let server = ServerSettings::parse(|key| values.get(key).copied()).unwrap();
let worker = WorkerSettings::parse("node", |key| values.get(key).copied()).unwrap();
assert_eq!(server.fleet_port, Ok(None));
assert_eq!(worker.advertised_url("10.0.0.2"), "http://10.0.0.2:8081");
```

The role-specific lookups cover 53 `CASHPILOT_*` names including the separate
`migration_volumes` function, plus `TZ`, `SSL_CERT_FILE`, `SSL_CERT_DIR` and
`DOCKER_HOST`. See `tests/settings.rs` for the exact lists, pinned Python
test names and synthetic inputs. Defaults follow the application before Compose
interpolation. Each parse takes a new snapshot, including settings Python reads
on demand.

- Invalid collection numbers, session epochs, CAPTCHA providers or advertised
  worker ports fail parsing. The fleet port has a separate result so the
  dashboard can run with a failed listener.
- Container DNS, runtime override and tunnel image errors stay with the
  relevant operation. Miner errors identify entries by position. Supply the
  Linux worker's realpath mapping to `allowed_volume_roots`. The callback
  and result use POSIX strings on every client. Unresolved paths, non-absolute
  results, backslashes and unresolved parent components grant nothing.
- The caller handles time zone validation, IP detection, DNS resolution,
  connection policy, filesystem checks, Docker capabilities and credential
  requirements such as CAPTCHA key presence. Parsing alone authorizes no action.

## Boundaries

The lookup must exclude credentials, including secrets embedded in paths.
The parser never requests API, signing, encryption or CAPTCHA key values,
enrollment or metrics tokens, Telegram settings, webhook or ntfy URLs,
`CASHPILOT_IP_REPUTATION_URL` or any `CASHPILOT_ONCHAIN_URL_*` override.
The encryption file option is a path only. Stored operational endpoints reject
`@`, `?` and `#` to avoid retaining userinfo, queries or fragments. This also
excludes benign URLs containing those characters. Debug output and errors omit
input values.

Compose-only publication settings, subprocess probes and Uvicorn arguments
are outside the parser. Numeric input uses ASCII digits and 64-bit integers.
IP parsing uses unscoped literals and a fixed set of special-use ranges, which
can differ from other Python `ipaddress` versions. No process environment,
files, credentials, services or local interfaces are read.
