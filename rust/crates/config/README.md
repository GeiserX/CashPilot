# cashpilot-config

The one settings reader for the CashPilot server and worker. Every variable is
declared once in `src/schema.rs`: its name, type, default, who reads it, what a
bad value does, and its 3.x name if it changed. The parsers, `check`, the
generated docs and forms, and the drift lint all read that table.

```rust
use cashpilot_config::{Env, ServerSettings, WorkerSettings};

let env = Env::from_pairs([("CASHPILOT_FLEET_PORT", "off")]);
let server = ServerSettings::read(&env).settings.unwrap();
let worker = WorkerSettings::read(&env, "node").settings.unwrap();
assert_eq!(server.fleet_port, Ok(None));
assert_eq!(worker.advertised_url("10.0.0.2"), "http://10.0.0.2:8081");
```

## Reading

- `Env::from_process()` takes one snapshot at start: the `CASHPILOT_` names
  and the other names the schema knows, such as `TZ` and `DOCKER_HOST`.
  `Env::from_pairs` and `Env::from_lookup` build one for tests and tools.
- `ServerSettings::read` and `WorkerSettings::read` return the settings, every
  finding, the refusals and the keys they consulted. `parse` is the short form
  that returns the first refusal as an error.
- `check::server` and `check::worker` add the folder checks and the secrets,
  and return a `Report` with each key's effective value and source. The
  binaries run the same evaluation at start, so `check` refuses exactly when
  the start would. `check::run` is the `check [--upgrade] [--json]` command:
  exit 0 ready, 1 the start would refuse, 2 warnings or meaning changes.

## Grammar

One grammar for every value: booleans are `1/0/true/false/yes/no/on/off` in
any case, lists are comma-separated, URLs are parsed and may carry userinfo, a
query and a fragment, and an empty value means unset. Three exceptions keep
their 3.x meaning: spaces alone in `CASHPILOT_UPGRADE_MODE` keep updates
locked, and an empty `CASHPILOT_ACTIVITY_ASN_URL` or
`CASHPILOT_ONCHAIN_URL_<CHAIN>` turns that download or chain off.

A bad value refuses to start only where 3.x crashed on it, for a key new in
4.x, or when a secret that guards access or signs is not valid UTF-8, because
ignoring it could put a stored, generated or default value in its place. An
optional outbound secret that is not valid UTF-8, such as
`CASHPILOT_TELEGRAM_BOT_TOKEN`, logs a warning and turns its feature off.
Otherwise the 3.x fallback stays and the start logs a warning. Errors name the key and the value
and never a secret:
`CASHPILOT_COLLECT_INTERVAL: expected a whole number of minutes, got "6o" (from the environment)`.
Where 4.x reads a value differently from 3.x, `check` lists it as a meaning
change.

## Secrets

`secrets` resolves each secret from `<NAME>_FILE`, then the variable, and for
the three stored keys their 3.x order with the stored file. A `Secret` never
prints its value. URLs in messages lose their user name, password, query and
fragment, and a value that cannot be taken apart shows as `<address hidden>`.
Nothing in this crate writes a file: a missing key is reported as generated at
start.

## Generated files and the lint

`generate::files()` renders the configuration reference, the env examples, the
Unraid fields and the worker's compose environment list. `tests/generated.rs`
fails while `rust/packaging/config/` differs from them; run
`CPTEST_BLESS=1 cargo test -p cashpilot-config --test generated` to rewrite
them. `tests/lint.rs` fails when a shipped file names a `CASHPILOT_` variable
that is neither in the schema nor in `lint-exclusions.txt`, or when an
exclusion is no longer used.

Container DNS, runtime overrides and the tunnel image keep their errors with
the operation that uses them, as in 3.x. Supply the Linux worker's realpath
mapping to `allowed_volume_roots`; the callback and result use POSIX strings
on every client.
