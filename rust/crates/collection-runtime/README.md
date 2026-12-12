# CashPilot collection runtime

Run ordered, in-memory batches with the response parsers in
`cashpilot-collectors`. The caller supplies a Unix timestamp in seconds
and one fresh response sequence per job. No clock lookup, network,
credentials, scheduling, or database access is needed.

## Integration

From a sibling crate, add
`cashpilot-collection-runtime = { path = "../collection-runtime" }` and
`serde_json = "1"` to dependencies. The workspace glob discovers the crate.
Keep one `Runtime` per owner across runs.

```rust
use cashpilot_collection_runtime::{Context, Job, Response, Runtime, Stream};
use serde_json::json;

let mut runtime = Runtime::default();
let stream = Stream::new("repocket", "server", None).unwrap();
let job = Job {
    stream: stream.clone(),
    arguments: json!({}),
    context: Context::default(),
    responses: vec![Response {
        method: "GET".into(),
        path_suffix: "/reports/current".into(),
        status: 200,
        json: json!({"centsCredited": 0}),
        text: None,
        final_path: None,
    }],
};
let batch = runtime.run_batch(1_800_000_000, [job]);
assert_eq!(batch.configured, 1);
let (key, output) = batch.readings().next().unwrap();
assert_eq!(key, &stream);
assert_eq!(output.balance, Some(0.0));
assert_eq!(runtime.last_good(key).unwrap().observed_at, batch.observed_at);
```

- `Stream` comes from `cashpilot-earnings`. The host supplies the provider
  slug, trusted source and optional installation-local UUIDv4. Use `None`
  for a legacy stream. Matching balances, device IDs, addresses and account
  IDs on different sources never link streams.
- Pass provider arguments and `Context` explicitly, including any
  `previous_balance` the parser should consider. For a historical baseline
  from this runtime, use `runtime.last_good(&stream).and_then(|v| v.output.balance)`
  before submission. The cache never changes the injected context.
- `batch.attempts` follows input order. The first job for each exact stream
  runs once, even if it fails. Subsequent duplicates yield
  `Rejection::DuplicateStream`. The collector checks methods, path suffixes,
  order and full consumption, including retries. Dispatch and sequence
  failures yield `Rejection::Collector`. A completed parse returns the full
  `Output`, which may have state `Reading`, `Unknown` or `Error`.
- Use `batch.readings()` for new samples and `batch.observed_at` for their
  time. A warning still counts as a reading. Keep node details, device
  results and pool metadata attached to that output. Adding node amounts
  again would double count them. Account grouping and earnings projections
  belong to the ledger. Legacy database adapters have separate restrictions
  on tagged accounts, pools and node settlement.
- For a completed scheduler gather, use `batch.configured` and
  `batch.readings().count()` as the configured and successful stream counts.
  An empty batch has both counts zero. A total outage has configured streams
  and zero successes.
- `last_good` keeps the newest successful sample per stream, including
  measured zero. Equal timestamps favor the later run. An older replay
  still produces its own dated batch. After an error or unseen address,
  the cache retains the original timestamp and historical metadata.
  Never publish a cached sample as a new observation.

## Hosted verification

After integrating the crate and refreshing the shared lockfile, run from
the Rust workspace on the build host.

```sh
cargo clippy --locked -p cashpilot-collection-runtime --all-targets -- -D warnings
cargo test --locked -p cashpilot-collection-runtime --all-targets
```

[Recorded rounds](tests/recorded.rs) group all 132 synthetic
[fixture cases](../../compat/collectors/README.md) across 22 providers by
case position and injected clock. Each round starts with an empty cache.
[Mixed batches](tests/batches.rs) cover history, duplicate jobs, account
isolation, sequence failures, recovery, and out-of-order observations.
