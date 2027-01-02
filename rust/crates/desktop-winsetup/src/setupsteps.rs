//! Consented Windows Docker checklist changes: fixed PowerShell scripts
//! (byte-for-byte identical to Go `internal/winvm/setupsteps.go:121-288`, m1),
//! timeouts, elevation flags, exit codes, and outcome classification
//! (Go `internal/winvm/setupsteps.go:25-377`).

use crate::dockerguide::{
    DOCKER_DOWNLOAD_URL, OP_DOCKER_INSTALL, OP_DOCKER_USERS, OP_HYPERVISOR_LAUNCH,
    OP_LANMAN_SERVER, OP_LINUX_ENGINE, OP_WSL_INSTALL, OP_WSL_UPDATE,
};
use crate::elevated::{CommandError, EXIT_CANCELLED, EXIT_TIMEOUT, ElevatedResult};
use cashpilot_desktop_app::i18n;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

/// Map each checklist operation to its step ID (Go `winvm.SetupStepFor`,
/// `internal/winvm/setupsteps.go:26-34`).
pub fn setup_step_for(op: &str) -> Option<&'static str> {
    match op {
        OP_WSL_INSTALL => Some("a3"),
        OP_WSL_UPDATE => Some("a4"),
        OP_DOCKER_INSTALL => Some("a5"),
        OP_DOCKER_USERS => Some("a8"),
        OP_LINUX_ENGINE => Some("a9"),
        OP_HYPERVISOR_LAUNCH => Some("a10"),
        OP_LANMAN_SERVER => Some("a12"),
        _ => None,
    }
}

/// Time limit for each change (Go `winvm.SetupTimeout`,
/// `internal/winvm/setupsteps.go:38-48`).
pub fn setup_timeout(op: &str) -> Duration {
    match op {
        OP_WSL_INSTALL | OP_WSL_UPDATE => Duration::from_secs(15 * 60),
        OP_DOCKER_INSTALL => Duration::from_secs(60 * 60),
        OP_LINUX_ENGINE => Duration::from_secs(3 * 60),
        _ => Duration::from_secs(2 * 60),
    }
}

/// Whether `op` needs admin rights via `RunElevated` (Go `winvm.SetupElevated`,
/// `internal/winvm/setupsteps.go:53-59`).
pub fn setup_elevated(op: &str) -> bool {
    matches!(
        op,
        OP_WSL_INSTALL | OP_WSL_UPDATE | OP_DOCKER_USERS | OP_HYPERVISOR_LAUNCH | OP_LANMAN_SERVER
    )
}

/// Application-defined exit codes (bit 29 set) (Go `internal/winvm/setupsteps.go:63-72`).
pub const CODE_POLICY: u32 = 0x2000_0001;
pub const CODE_TOOL_MISSING: u32 = 0x2000_0002;
pub const CODE_BAD_SID: u32 = 0x2000_0003;
pub const CODE_GROUP_MISSING: u32 = 0x2000_0004;
pub const CODE_NOT_ADDED: u32 = 0x2000_0005;
pub const CODE_SERVICE: u32 = 0x2000_0006;
pub const CODE_WINGET_GONE: u32 = 0x2000_0007;
pub const CODE_LAUNCH_AUTO: u32 = 0x2000_0008;

/// Windows error/HRESULT codes interpreted by [`setup_outcome`]
/// (Go `internal/winvm/setupsteps.go:75-79`).
pub const CODE_ACCESS_DISABLED_BY_POLICY: u32 = 1260;
pub const HR_ACCESS_DISABLED_BY_POLICY: u32 = 0x8007_04EC;
pub const HR_MEMBER_IN_ALIAS: u32 = 0x8007_0562;

/// winget return codes for reboot states (Go `internal/winvm/setupsteps.go:86-96`).
pub const WINGET_REBOOT_TO_FINISH: u32 = 0x8A15_0109;
pub const WINGET_REBOOT_FOR_INSTALL: u32 = 0x8A15_010A;
pub const WINGET_REBOOT_INITIATED: u32 = 0x8A15_010B;

/// Store / Windows Update download failure codes that offer `--web-download`
/// (Go `wslDownloadCodes`, `internal/winvm/setupsteps.go:101-110`).
pub const WSL_DOWNLOAD_CODES: [u32; 8] = [
    0x8007_2EE2, // WININET_E_TIMEOUT
    0x8007_2EE7, // WININET_E_NAME_NOT_RESOLVED
    0x8007_2EFD, // WININET_E_CANNOT_CONNECT
    0x8007_2F8F, // WININET_E_DECODING_FAILED
    0x8007_0422, // ERROR_SERVICE_DISABLED
    0x8024_0438, // WU_E_PT_ENDPOINT_UNREACHABLE
    0x8024_500C, // WU_E_REDIRECTOR_CONNECT_POLICY
    0x803F_8001, // Store cannot offer the app
];

/// Outcome states (Go `internal/winvm/setupsteps.go:291-301`).
pub const OUTCOME_DONE: &str = "done";
pub const OUTCOME_RESTART: &str = "restart";
pub const OUTCOME_SIGN_OUT: &str = "signout";
pub const OUTCOME_FAILED: &str = "failed";
pub const OUTCOME_TIMEOUT: &str = "timeout";
pub const OUTCOME_CANCELLED: &str = "cancelled";
pub const OUTCOME_POLICY: &str = "policy";
pub const OUTCOME_FALLBACK: &str = "fallback";
pub const OUTCOME_NOTE: &str = "note";

/// Retry mode offered for WSL Store download failures.
pub const RETRY_WEB_DOWNLOAD: &str = "web-download";

/// How a checklist change ended (Go `winvm.Outcome`, `internal/winvm/setupsteps.go:307-316`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub state: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub retry: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

fn ps_code(code: u32) -> String {
    (code as i32).to_string()
}

/// Byte-for-byte identical to Go `prelude()` (`internal/winvm/setupsteps.go:121-142`),
/// preserving every leading space (m1).
fn prelude() -> String {
    format!(
        concat!(
            "$ErrorActionPreference = 'Stop'\n",
            "$ProgressPreference = 'SilentlyContinue'\n",
            "function ExitWith($err, [int]$fallback) {{\n",
            "  $e = $err.Exception\n",
            "  while ($e) {{\n",
            "    if ($e -is [System.ComponentModel.Win32Exception]) {{ exit $e.NativeErrorCode }}\n",
            "    if ($e -is [System.Runtime.InteropServices.COMException]) {{ exit $e.HResult }}\n",
            "    $e = $e.InnerException\n",
            "  }}\n",
            "  exit $fallback\n",
            "}}\n",
            "function Bounded([string]$exe, [string[]]$argv, [int]$seconds) {{\n",
            "  $p = Start-Process -FilePath $exe -ArgumentList $argv -WindowStyle Hidden -PassThru\n",
            "  $null = $p.Handle\n",
            "  if (-not $p.WaitForExit($seconds * 1000)) {{ try {{ $p.Kill() }} catch {{ }}; exit {timeout} }}\n",
            "  $p.WaitForExit()\n",
            "  return $p.ExitCode\n",
            "}}\n",
            "function RebootPending {{ Test-Path 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Component Based Servicing\\RebootPending' }}\n",
        ),
        timeout = EXIT_TIMEOUT
    )
}

/// Tool timeout inside a script: `SetupTimeout(op) - 1m` in seconds
/// (Go `toolLimit`, `internal/winvm/setupsteps.go:146-148`).
pub fn tool_limit(op: &str) -> u64 {
    setup_timeout(op).as_secs().saturating_sub(60)
}

/// Build the admin PowerShell script for `op` (Go `winvm.SetupScript`,
/// `internal/winvm/setupsteps.go:152-166`).
pub fn setup_script(op: &str, web_download: bool) -> Result<String, String> {
    match op {
        OP_WSL_INSTALL => Ok(wsl_script(
            &["--install", "--no-distribution"],
            web_download,
            tool_limit(op),
            true,
        )),
        OP_WSL_UPDATE => Ok(wsl_script(
            &["--update"],
            web_download,
            tool_limit(op),
            false,
        )),
        OP_DOCKER_USERS => Ok(format!("{}{}", prelude(), docker_users_script())),
        OP_LANMAN_SERVER => Ok(format!(
            concat!(
                "{prelude}",
                "try {{ Set-Service -Name LanmanServer -StartupType Automatic }} catch {{ ExitWith $_ {code} }}\n",
                "try {{ Start-Service -Name LanmanServer }} catch {{ ExitWith $_ {code} }}\n",
                "if ((Get-Service -Name LanmanServer).Status -ne 'Running') {{ exit {code} }}\n",
                "exit 0\n",
            ),
            prelude = prelude(),
            code = CODE_SERVICE,
        )),
        OP_HYPERVISOR_LAUNCH => Ok(format!(
            "{}{}",
            prelude(),
            hypervisor_script(tool_limit(op))
        )),
        _ => Err(format!(
            "{op:?} is not a change CashPilot Club makes with admin rights"
        )),
    }
}

fn wsl_script(base_args: &[&str], web_download: bool, seconds: u64, install: bool) -> String {
    let mut args: Vec<&str> = base_args.to_vec();
    if web_download {
        args.push("--web-download");
    }
    let quoted: Vec<String> = args.iter().map(|a| format!("'{a}'")).collect();
    let mut out = prelude();
    if install {
        out.push_str(&format!(
            concat!(
                "$policy = Get-ItemProperty -Path 'HKLM:\\SOFTWARE\\Policies\\WSL' -Name AllowWSL -ErrorAction SilentlyContinue\n",
                "if ($policy -and $policy.AllowWSL -eq 0) {{ exit {policy} }}\n",
            ),
            policy = ps_code(CODE_POLICY)
        ));
    }
    out.push_str(&format!(
        concat!(
            "$wsl = Join-Path ([Environment]::SystemDirectory) 'wsl.exe'\n",
            "if (-not (Test-Path -LiteralPath $wsl)) {{ exit {missing} }}\n",
            "$code = Bounded $wsl @({args}) {seconds}\n",
            "if ($code -ne 0) {{ exit $code }}\n",
        ),
        missing = ps_code(CODE_TOOL_MISSING),
        args = quoted.join(","),
        seconds = seconds,
    ));
    if install {
        out.push_str("if (RebootPending) { exit 3010 }\n");
    }
    out.push_str("exit 0\n");
    out
}

fn docker_users_script() -> String {
    format!(
        concat!(
            "if ($CashPilotUserSid -notmatch '^S-1-[0-9]+(-[0-9]+){{1,15}}$') {{ exit {bad_sid} }}\n",
            "try {{ $sid = New-Object System.Security.Principal.SecurityIdentifier($CashPilotUserSid) }} catch {{ exit {bad_sid} }}\n",
            "$member = 'WinNT://' + $sid.Value\n",
            "try {{ $group = [ADSI]('WinNT://' + [Environment]::MachineName + '/docker-users,group'); $null = $group.Path; $null = $group.Name }} catch {{ exit {group_missing} }}\n",
            "if (-not $group.Name) {{ exit {group_missing} }}\n",
            "try {{ $group.Add($member) }} catch {{\n",
            "  $e = $_.Exception\n",
            "  while ($e -and -not ($e -is [System.Runtime.InteropServices.COMException])) {{ $e = $e.InnerException }}\n",
            "  if (-not ($e -and $e.HResult -eq {member_in_alias})) {{ ExitWith $_ 1 }}\n",
            "}}\n",
            "if (-not $group.IsMember($member)) {{ exit {not_added} }}\n",
            "exit 0\n",
        ),
        bad_sid = ps_code(CODE_BAD_SID),
        group_missing = ps_code(CODE_GROUP_MISSING),
        member_in_alias = ps_code(HR_MEMBER_IN_ALIAS),
        not_added = ps_code(CODE_NOT_ADDED),
    )
}

fn hypervisor_script(seconds: u64) -> String {
    format!(
        concat!(
            "$bcd = Join-Path ([Environment]::SystemDirectory) 'bcdedit.exe'\n",
            "if (-not (Test-Path -LiteralPath $bcd)) {{ exit {tool_missing} }}\n",
            "$launch = $null\n",
            "try {{\n",
            "  $opened = Invoke-CimMethod -Namespace root/wmi -ClassName BcdStore -MethodName OpenStore -Arguments @{{ File = '' }}\n",
            "  if ($opened.ReturnValue) {{\n",
            "    $entry = Invoke-CimMethod -InputObject $opened.Store -MethodName OpenObject -Arguments @{{ Id = '{{fa926493-6f1c-4193-a414-58f0b2456d1e}}' }}\n",
            "    if ($entry.ReturnValue) {{\n",
            "      $element = Invoke-CimMethod -InputObject $entry.Object -MethodName GetElement -Arguments @{{ Type = [uint32]0x250000F0 }}\n",
            "      if ($element.ReturnValue) {{ $launch = [int64]$element.Element.Integer }} else {{ $launch = 0 }}\n",
            "    }}\n",
            "  }}\n",
            "}} catch {{ $launch = $null }}\n",
            "if ($launch -eq 1) {{ exit {launch_auto} }}\n",
            "$code = Bounded $bcd @('/set','{{current}}','hypervisorlaunchtype','auto') {seconds}\n",
            "if ($code -ne 0) {{ exit $code }}\n",
            "exit 3010\n",
        ),
        tool_missing = CODE_TOOL_MISSING,
        launch_auto = ps_code(CODE_LAUNCH_AUTO),
        seconds = seconds,
    )
}

/// Interactive winget script run as the user to install Docker Desktop
/// (Go `winvm.DockerInstallScript`, `internal/winvm/setupsteps.go:276-288`).
pub fn docker_install_script() -> String {
    format!(
        concat!(
            "$Host.UI.RawUI.WindowTitle = 'CashPilot Club: install Docker Desktop'\n",
            "$winget = Get-Command winget.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1\n",
            "if (-not $winget) {{ exit {winget_gone} }}\n",
            "Write-Host 'CashPilot Club asked winget to install Docker Desktop.'\n",
            "Write-Host 'Answer winget in this window. The Docker Desktop installer then asks Windows for permission and opens its own window.'\n",
            "Write-Host 'You accept Docker''s terms yourself, in Docker Desktop. CashPilot Club never accepts them for you.'\n",
            "Write-Host ''\n",
            "& $winget.Source install --id Docker.DockerDesktop --exact --source winget --override install\n",
            "$code = $LASTEXITCODE\n",
            "Write-Host ''\n",
            "Read-Host 'Press Enter to close this window and go back to CashPilot Club'\n",
            "exit $code\n",
        ),
        winget_gone = ps_code(CODE_WINGET_GONE)
    )
}

/// Convert winget's exit code into an [`ElevatedResult`] when it succeeded with
/// a reboot requirement (Go `restartCodes`, `docker_setup.go:152-157`).
pub fn restart_codes(res: Result<(), CommandError>) -> Result<ElevatedResult, CommandError> {
    match res {
        Ok(()) => Ok(ElevatedResult::default()),
        Err(CommandError::ExitCode(code))
            if code == WINGET_REBOOT_TO_FINISH || code == WINGET_REBOOT_INITIATED =>
        {
            Ok(ElevatedResult {
                restart_needed: true,
                exit_code: i64::from(code),
            })
        }
        Err(err) => Err(err),
    }
}

/// Interpret how a checklist change ended from exit codes only
/// (Go `winvm.SetupOutcome`, `internal/winvm/setupsteps.go:321-377`).
pub fn setup_outcome(
    op: &str,
    res: ElevatedResult,
    err: Option<&CommandError>,
    timed_out: bool,
    web_download: bool,
    locale: &str,
) -> Outcome {
    let wsl = op == OP_WSL_INSTALL || op == OP_WSL_UPDATE;
    let with_retry = |mut o: Outcome| -> Outcome {
        if wsl && !web_download {
            o.retry = RETRY_WEB_DOWNLOAD.to_owned();
        }
        o
    };
    let code = err.and_then(CommandError::exit_code);
    let check = i18n::t(locale, "dockerguide.checkAgain", &[]);

    if timed_out || code == Some(EXIT_TIMEOUT) {
        let mins = (setup_timeout(op).as_secs() / 60) as i64;
        let params = json!({ "minutes": mins, "check": check });
        let text = if op == OP_DOCKER_INSTALL {
            i18n::t_params(locale, "go.winvm.outcome.timeoutWinget", &params)
        } else if wsl {
            i18n::t_params(locale, "go.winvm.outcome.timeoutWSL", &params)
        } else {
            i18n::t_params(locale, "go.winvm.outcome.timeout", &params)
        };
        return with_retry(Outcome {
            state: OUTCOME_TIMEOUT.to_owned(),
            text,
            ..Outcome::default()
        });
    }

    let Some(err) = err else {
        if res.restart_needed {
            return Outcome {
                state: OUTCOME_RESTART.to_owned(),
                text: i18n::t(locale, "go.winvm.outcome.restart", &[]),
                ..Outcome::default()
            };
        }
        if op == OP_DOCKER_USERS {
            return Outcome {
                state: OUTCOME_SIGN_OUT.to_owned(),
                text: i18n::t(locale, "go.winvm.outcome.signOut", &[]),
                ..Outcome::default()
            };
        }
        return Outcome {
            state: OUTCOME_DONE.to_owned(),
            text: i18n::t(locale, "go.winvm.outcome.done", &[]),
            ..Outcome::default()
        };
    };

    let Some(code) = code else {
        let err_str = err.to_string();
        return Outcome {
            state: OUTCOME_FAILED.to_owned(),
            text: i18n::t(locale, "go.winvm.outcome.runFailed", &[("error", &err_str)]),
            ..Outcome::default()
        };
    };

    let hex = format!("0x{code:08X}");
    match code {
        EXIT_CANCELLED => Outcome {
            state: OUTCOME_CANCELLED.to_owned(),
            text: i18n::t(locale, "go.winvm.outcome.cancelled", &[]),
            ..Outcome::default()
        },
        CODE_POLICY | CODE_ACCESS_DISABLED_BY_POLICY | HR_ACCESS_DISABLED_BY_POLICY => Outcome {
            state: OUTCOME_POLICY.to_owned(),
            code: hex,
            text: i18n::t(locale, "go.winvm.outcome.policy", &[]),
            ..Outcome::default()
        },
        CODE_TOOL_MISSING => Outcome {
            state: OUTCOME_FAILED.to_owned(),
            code: hex,
            text: i18n::t(locale, "go.winvm.outcome.toolMissing", &[]),
            ..Outcome::default()
        },
        CODE_GROUP_MISSING => Outcome {
            state: OUTCOME_FAILED.to_owned(),
            code: hex,
            text: i18n::t(locale, "go.winvm.outcome.groupMissing", &[]),
            ..Outcome::default()
        },
        CODE_BAD_SID | CODE_NOT_ADDED => Outcome {
            state: OUTCOME_FAILED.to_owned(),
            code: hex,
            text: i18n::t(locale, "go.winvm.outcome.notAdded", &[]),
            ..Outcome::default()
        },
        CODE_SERVICE => Outcome {
            state: OUTCOME_FAILED.to_owned(),
            code: hex,
            text: i18n::t(locale, "go.winvm.outcome.service", &[]),
            ..Outcome::default()
        },
        CODE_LAUNCH_AUTO => Outcome {
            state: OUTCOME_NOTE.to_owned(),
            text: i18n::t(locale, "go.winvm.outcome.launchAuto", &[]),
            ..Outcome::default()
        },
        WINGET_REBOOT_FOR_INSTALL => {
            let button = i18n::t(locale, "go.winvm.guide.a5.action", &[]);
            Outcome {
                state: OUTCOME_FAILED.to_owned(),
                code: hex,
                text: i18n::t(
                    locale,
                    "go.winvm.outcome.wingetReboot",
                    &[("button", &button)],
                ),
                ..Outcome::default()
            }
        }
        CODE_WINGET_GONE => Outcome {
            state: OUTCOME_FALLBACK.to_owned(),
            url: DOCKER_DOWNLOAD_URL.to_owned(),
            text: i18n::t(locale, "go.winvm.outcome.wingetGone", &[("check", &check)]),
            ..Outcome::default()
        },
        _ if wsl && WSL_DOWNLOAD_CODES.contains(&code) => with_retry(Outcome {
            state: OUTCOME_FAILED.to_owned(),
            text: i18n::t(locale, "go.winvm.outcome.wslDownload", &[("code", &hex)]),
            code: hex,
            ..Outcome::default()
        }),
        _ => Outcome {
            state: OUTCOME_FAILED.to_owned(),
            text: i18n::t(locale, "go.winvm.outcome.code", &[("code", &hex)]),
            code: hex,
            ..Outcome::default()
        },
    }
}
