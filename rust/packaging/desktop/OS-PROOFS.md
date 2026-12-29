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

## 4. Windows Scheduled Task starts an ended helper again
- **Script**: `rust/packaging/desktop/windows/proof_task_restart.ps1`, with the task of the app from `helper_task.xml`
- **CI job**: `windows-task-proof`, as in 3.
- **Status**: Passed on GitHub Actions `windows-latest` on 2026-12-26, [run 51872999056](https://github.com/GeiserX/CashPilot/actions/runs/51872999056), in 6 min 47 s. The first step saw a new start after each of the five ends, and the second step saw no second helper.
- **Proves**: A helper that ends with code 1 five times in one session is started again each time, and a helper that runs gets no second one.

## 5. Windows Scheduled Task and the old helper after a takeover
- **Script**: `rust/packaging/desktop/windows/proof_task_takeover.ps1`, with the task of an earlier Desktop version and the one from `helper_task.xml`. It is a tool to run by hand and has no step in the workflow, because it ends as `INCONCLUSIVE` there. Run it only on a computer or in an account made for the test: it registers tasks, and its clean-up ends processes by their number.
- **What it does**: The task gets the new definition while the old helper runs, and the old helper is then ended with code 1, as the app does it. A second task keeps the old definition, which asks for three new starts, one minute apart, after a failure. The script passes only when that second helper comes back and the first one does not.
- **The sign-in**: One account can be signed in to Windows more than once, and a drive letter can be another share in each sign-in. So the app takes over only from a helper of its own sign-in, and refuses any other. The script shows the ID of the sign-in of each helper that its task started, of the script itself and of the desktop, and fails when a helper does not have the ID of the script. Start it as a user starts the app: from the desktop and not as an administrator. On GitHub Actions `windows-latest` and `windows-11-arm` all of them had the same ID, on 2026-12-29, [run 52470148287](https://github.com/GeiserX/CashPilot/actions/runs/52470148287). A program that Explorer opened had it too. An account there has no second token for its administrator rights, so a computer of a user still has to show it.
- **Result**: `INCONCLUSIVE` on GitHub Actions `windows-latest`, under PowerShell 7.6 and Windows PowerShell 5.1, [run 52060557785](https://github.com/GeiserX/CashPilot/actions/runs/52060557785). For four minutes no old helper came back, neither with the new definition nor with the old one. It was the same on 2026-12-29 on `windows-latest` and `windows-11-arm`, [run 52470148287](https://github.com/GeiserX/CashPilot/actions/runs/52470148287).
- **Limits**: These were computers of GitHub Actions, and no computer of a user: Windows Server 2025, build 26100, on x64, and Windows 11, build 26200, on ARM64. The tasks were started with `schtasks /run` and not at a logon. No case was found in which the old definition does start the helper again.
- **The app does not depend on it**: after the stop it looks again several times whether an old helper is back, and refuses when it sees one. The look right before the data change protects that change. A helper that only a later look sees can have come back after the data was already changed.
- **Known limit, a helper that ends by itself**: one that ended a moment before a look counts as gone, and its files can still be open for that moment.
- **Known limit, uninstall**: the cleanup ends the registered helper with `schtasks /end` and goes by the status of the task, not by the process, so a file that the helper still has open can make the removal of the data fail.
