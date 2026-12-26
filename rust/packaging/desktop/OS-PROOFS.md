# Desktop 3.0 Takeover — OS-Behaviour Proofs (`C1B-SPEC.md`)

All three OS-behaviour proofs were authored before takeover code per `C1B-SPEC.md`:

## 1. macOS LaunchAgent plist rewrite (`b7025c1c`)
- **Script**: `rust/packaging/desktop/macos/proof_plist_rewrite.sh`
- **Executed live on**: MacMini-1 (`aarch64-apple-darwin`) with throwaway label `cloud.cashpilot.test.wggv2bwp67957` (`KeepAlive`, cleaned up in `trap`).
- **Observed output**:
  ```text
  step1: v1 started pid=67967 label=cloud.cashpilot.test.wggv2bwp67957
  step2: v1 still alive pid=67967 after plist rewrite
  step3: launchctl print still holds old v1 args
  step4: next load started v2 pid=68057 with new args
  PASS: macOS LaunchAgent rewrite proof succeeded
  ```
- **Proves**: Rewriting the plist on disk does not affect the running LaunchAgent job and is picked up on the next load (login).

## 2. Linux `systemd --user daemon-reload` (`ea6e2d7b`)
- **Script**: `rust/packaging/desktop/linux/proof_systemd_reload.sh`
- **Executed live in**: Throwaway Colima container `cp-c1b-systemd-proof-1bos1mtc70466` (`ubuntu:24.04`, removed afterward with `taskpolicy -b docker rm -f` + `rmi -f`; no volumes pruned).
- **Observed output**:
  ```text
  step1: v1 started MainPID=162 container=cp-c1b-systemd-proof-1bos1mtc70466
  step2: daemon-reload kept MainPID=162 alive and loaded v2 ExecStart
  step3: next start launched v2 MainPID=233 with new ExecStart
  PASS: Linux systemd --user daemon-reload proof succeeded
  ```
- **Proves**: Writing the unit and running `systemctl --user daemon-reload` updates `ExecStart` without restarting the running unit, and the next start uses the new `ExecStart`.

## 3. Windows Scheduled Task rewrite without `/end` (`ec8f1c09`)
- **Script**: `rust/packaging/desktop/windows/proof_task_rewrite.ps1`
- **CI job**: `windows-task-proof` in `.github/workflows/rust-desktop.yml` (`runs-on: windows-latest`). It runs on a pull request that changes `rust/**` or `.github/workflows/rust-desktop.yml`, and on a push to `rust/ci-train-*`. A push to any other `rust/ci-*` branch does not run it. A pull request skips it when the same commit already passed on `rust/ci-train-*`.
- **Status**: Script and CI job are committed; live execution occurs on GitHub Actions `windows-latest` in each pull request that matches those paths.
- **Proves**: `schtasks /create /tn <task> /xml <tmp> /f` without `/end` updates the task definition while the running instance keeps its PID and numeric `State == 4`.
