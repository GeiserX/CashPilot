# Desktop daemon lifecycle replay

Run on a disposable hosted Linux runner with Python 3.11+, Go 1.26.12,
stable Rust and a populated Cargo cache. Disable networking and supply no
user data or secrets. From the Rust workspace, with the pinned Desktop
checkout beside it, run

```sh
cargo build --locked --offline -p cashpilot-desktop --features headless
python3 -IB compat/desktop-lifecycle/check.py \
  --source ../desktop-accounts-reference \
  --candidate target/debug/cashpilot-desktop
```

The driver verifies the SHA-256 of `daemon.go` from CashPilot-Desktop
`968759f19db9b2c45f8f99561a05dea6d0df57ad` and compiles that file unchanged
in a temporary standard-library-only module. The fixture replaces the app,
service startup, config directory and helper record writer. It redirects Go
logs to stdout without timestamps and mirrors the fatal exit from Go main.
Rust runs the actual `--daemon --disposable` path with synthetic SQLite data.

- For SIGINT and SIGTERM separately, the driver waits for the complete Go
  startup log or Rust readiness line before signaling the process. It checks
  Go context cancellation and one shutdown, a nonempty Rust database at
  readiness, and exit 0 for both. Rust must write exactly `desktop ready\n`
  followed by `desktop stopped\n` with empty stderr.
- For startup failure, a regular file blocks `TMPDIR`. Go must tear down a
  partial fixture before reporting failure. Rust fails before opening its
  store, writes only the fixed core startup error to stderr and leaves stdout
  empty. Both must exit 1.

Each run has a private working directory and home. The driver checks that
the directory is empty after exit, excluding the failure input. It allows
300 seconds for the offline Go build and 20 seconds per process, kills an
unfinished process group on failure and reaps each child.

Go reports readiness after core startup. Rust reports it after its first
dashboard refresh. This replay does not verify later refreshes, signals
during startup, failure after Rust opens SQLite, real service teardown,
helper record contents, GUI behavior or non-Linux signal handling.
