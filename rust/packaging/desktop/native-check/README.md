# Native Mysterium Real-Run Verification Harness

This harness verifies the official Mysterium (`myst`) binary running natively without Docker on Linux (`amd64`), macOS (`arm64` and `amd64`), and Windows (`amd64`).

It uses Python 3 standard library modules only, reads the pinned release URL and SHA-256 directly from `rust/crates/desktop-earnings/catalog-overlay/append/bandwidth/mysterium.yml`, and never touches a real home directory, Docker daemon, Mysterium account, or live earnings network.

## What it verifies

1. **Install**: downloads (or loads from cache) the pinned release archive over HTTPS only, verifies its exact SHA-256 (fail-closed), extracts safely without path traversal or symlinks into `<workdir>/native/mysterium/`, writes `.verified-sha256`, and checks `myst --version`.
2. **Start (offline localnet)**: starts `myst` with `--network=localnet`, `--userspace`, `--consumer`, `--ui.enable=false`, `--quality.type=none`, `--location.type=manual`, `--local-service-discovery=false`, and all remote service endpoints pointed at an in-process loopback stub (`127.0.0.1:<ephemeral>`). Waits for both `GET /healthcheck` (HTTP 200, matching version and PID) and the `Mysterium node started!` log line (confirming signal handlers are registered), creates a local keystore identity via `POST /identities`, and snapshots every file and SHA-256 under `<data-dir>/keystore/`.
3. **Graceful stop**: sends `SIGTERM` (Linux/macOS) or `CTRL_BREAK_EVENT` (Windows), requires a clean exit code (`0` on POSIX; clean break exit on Windows) without timing out or exiting prematurely, confirms the PID and any discovered descendants or process-group members are dead, confirms the TequilAPI port is closed, and verifies the keystore files are byte-for-byte unchanged.
4. **Re-install and start (upgrade path)**: atomically re-installs the binary (`os.replace`) into the install directory while keeping `<data-dir>` intact, starts `myst` again, confirms a new PID, and verifies `GET /identities` returns the same identity ID with identical keystore bytes.
5. **Simulated crash and restart**: terminates `myst` abruptly with `SIGKILL` (Linux/macOS) or `TerminateProcess` (Windows), confirms clean process and port teardown, verifies the keystore survived intact, restarts `myst`, and confirms the same identity ID and keystore bytes come back.
6. **Remove**: removes the binary directory and confirms the identity keystore is still intact; then runs an explicit identity purge and confirms both directories are gone.

## Negative controls (checks that go red)

Pass `--negative-control <mode>` to `check_mysterium.py` (run automatically by `run.sh` and `run.ps1`, which require exit code `1` and the exact `FAIL:` substring) to prove the harness catches broken behaviour:

| Mode | Injected fault | Expected failure |
| --- | --- | --- |
| `bad-sha256` | Wrong expected SHA-256 before extraction | Fails closed with `SHA-256 mismatch` |
| `leaked-child` | Real descendant survives stop and must be caught via automatic process-group/descendant discovery | Fails with `leaked process(es) still alive after stop` |
| `identity-corrupted` | Bit flip in a keystore file after stop | Fails with `identity keystore mismatch` |
| `identity-missing` | Keystore directory deleted after stop | Fails with `identity keystore directory missing` |

## How to run

### Linux (`amd64`)

```sh
bash rust/packaging/desktop/native-check/run.sh
```

With a persistent archive cache (recommended for repeated CI or local runs):

```sh
CASHPILOT_NATIVE_CACHE=/tmp/myst-cache bash rust/packaging/desktop/native-check/run.sh
```

Note: upstream Mysterium 1.38.5 does not publish a `linux/arm64` tarball (only `linux/amd64`), matching `mysterium.yml`.

### macOS (`arm64` and `amd64`)

```sh
bash rust/packaging/desktop/native-check/run.sh
```

With a private `TMPDIR` and archive cache:

```sh
TMPDIR="$HOME/scratch/cp-n4-tmp" CASHPILOT_NATIVE_CACHE="$HOME/scratch/cp-n4-cache" \
  bash rust/packaging/desktop/native-check/run.sh
```

### Windows (`amd64`, PowerShell 7+)

```powershell
pwsh -NoProfile -File rust/packaging/desktop/native-check/run.ps1
```

With an explicit cache directory:

```powershell
pwsh -NoProfile -File rust/packaging/desktop/native-check/run.ps1 -CacheDir "$env:TEMP\myst-cache"
```

### Unit tests only (no network or `myst` binary required)

```sh
python3 rust/packaging/desktop/native-check/test_harness.py
```

### Single negative-control check

```sh
python3 rust/packaging/desktop/native-check/check_mysterium.py --negative-control leaked-child
```
