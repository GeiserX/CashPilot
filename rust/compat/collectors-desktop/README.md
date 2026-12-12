# Desktop collector replay

This Linux gate runs 28 shared synthetic cases through the Go collectors at
`26eaf87ae58ee6db7867257ef38bd1bbe07abf74` and the workspace's
`cashpilot_collectors::parse`. The expected outcome is 24 matching cases
and four specific differences. All eight vectors identified by the existing
Desktop source check must match at runtime.

## Hosted CI

Use a disposable Ubuntu runner with Git, Python 3.13, Go 1.26.12 and the
workspace Rust toolchain. Run the shell steps from the Rust workspace root.
Give this reference its own checkout alongside the upgrade job's v2.3.0
checkout. The two commits differ.

```yaml
- uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
  with:
    repository: GeiserX/CashPilot-Desktop
    persist-credentials: false
    ref: 26eaf87ae58ee6db7867257ef38bd1bbe07abf74
    path: collector-reference
```

Provision dependencies before the offline step. A cold cache can require
downloads during setup. Skip these commands if the caches are already populated.

```sh
set -eu
test "$(git -C ../collector-reference rev-parse HEAD)" = 26eaf87ae58ee6db7867257ef38bd1bbe07abf74
(cd ../collector-reference && GOWORK=off GOTOOLCHAIN=local go mod download)
cargo build --locked -p cashpilot-desktop-collector-replay
```

Run the gate with the same caches. No Python packages, application credentials,
provider connections or services are required.

```sh
set -eu
cargo build --frozen -p cashpilot-desktop-collector-replay
python3 -IB compat/collectors-desktop/run.py ../collector-reference \
    --candidate target/debug/cashpilot-desktop-collector-replay
```

The runner exports the pinned Git tree into a temporary directory, disables
lazy fetches and Go downloads, and builds with the reference module and
checksums in read-only mode. An additive Go overlay exposes the private
dispatch table through a function that injects a client, sets retry delay to
zero and calls the selected collector. No existing collector body changes.
The checkout stays untouched. A missing commit or dependency, a build error,
a replay mismatch or an unexpected case count fails the step.

## Coverage and differences

The runner reuses the [source check](../collectors/check.py) to compare the
22 dispatch keys and verify eight literals against the pinned Go tests. Those
eight cases are the six `desktop-success` cases for EarnFM, Honeygain,
IPRoyal, Repocket, Traffmonetizer and Vast.ai, plus Vast.ai `zero` and
`malformed`. The other 20 cases come from the same [fixture files](../collectors/fixtures)
and cover zero, missing or invalid fields, access denial and HTTP 503.

Both executables receive the same ordered balance responses on stdin without
expected values. A fresh Go registry uses a strict in-memory HTTP transport
and synthetic login replies. Rust starts after login. A persistent 503 is
served three times to Go and once to the Rust parser. Both sides check method,
path suffix and consumption. The gate checks case identity, reading or error,
exact balance and currency. Errors carry null balance and currency. Rust must
also agree with the fixture for every case.

| Case | Desktop Go | Rust | Reason |
| --- | --- | --- | --- |
| `earnfm/missing-or-invalid` | USD 0 | Error | Go defaults missing `totalBalance` to zero. |
| `honeygain/missing-or-invalid` | USD 0 | Error | Go defaults missing `usd_cents` to zero. |
| `repocket/missing-or-invalid` | USD 0 | Error | JSON null leaves the Go numeric field at zero. |
| `traffmonetizer/zero` | Error | USD 0 | Go rejects the string `"0.0"` in a numeric field. Rust accepts it. |

The gate prints these four pairs and fails if either side changes, including
if the two sides converge. Review the fixtures and the explicit pairs together
when reconciling a difference.

The other 16 collectors have only dispatch coverage here. The comparison
excludes real authentication, host and header matching, error wording and
classification, retry timing, persistence, scheduling and live provider behavior.
