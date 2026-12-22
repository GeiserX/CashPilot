//! The admin step of Install, Verify and Undo: the bootstrap scripts
//! (`internal/winvm/bootstrap.go`), the stub that checks and runs one behind the
//! Windows admin prompt, and that prompt (`internal/runtime/elevated.go`).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cashpilot_securevm_core::goflag::go_quote;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::fs::File;
#[cfg(any(windows, test))]
use std::path::PathBuf;
#[cfg(any(windows, test))]
use std::process::{Command, Stdio};
use std::sync::LazyLock;

/// elevated.go `ExitCancelled` (`ERROR_CANCELLED`): the user said no at the
/// admin prompt, so nothing ran.
pub const EXIT_CANCELLED: u32 = 1223;
/// elevated.go `ExitBadHash`: a copied file was not the expected one, so
/// nothing ran.
pub const EXIT_BAD_HASH: u32 = 13;
/// elevated.go `MaxCommandLine`, in UTF-16 units.
const MAX_COMMAND_LINE: usize = 32_767;

/// How a bootstrap hands the app's action ID to the role that it starts.
pub(crate) const ACTION_ENV: &str = "CPD_VM_ACTION";

/// The action that the bootstrap named for this process, or an empty text.
pub fn action_from_env() -> String {
    let id = std::env::var(ACTION_ENV).unwrap_or_default();
    let good = id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit());
    if good { id } else { String::new() }
}

/// How an admin step that did not succeed ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RoleError {
    /// The role, its bootstrap or the prompt ended with this exit code.
    Exit(u32),
    /// The step could not start.
    Other(String),
}

/// Runs an elevated role. The engine never raises the prompt another way, so
/// a test can stand in for it.
pub trait RoleLauncher: Send + Sync {
    /// The account running the app, for Hyper-V Administrators.
    fn user_sid(&self) -> Result<String, String>;
    /// Runs `stub` with admin rights. `Ok` is exit code 0. It returns only
    /// when the step has ended or could not start: the caller then deletes the
    /// files the step reads and lets the next action begin. `hold` says that the
    /// step runs for as long as any process has it open, so a process that can
    /// outlive this app takes it along.
    fn run(&self, stub: &SecureVmStub, hold: File) -> Result<(), RoleError>;
}

/// bootstrap.go `Bootstrap`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Bootstrap {
    pub name: &'static str,
    pub text: String,
    /// Uppercase hex, as `Get-FileHash` writes it.
    pub sha256: String,
}

pub(crate) fn sha256_hex(b: &[u8]) -> String {
    hex::encode_upper(Sha256::digest(b))
}

/// A bundled script with the line ends Go embeds, whatever the checkout has.
fn directory_ps() -> String {
    include_str!("scripts/directory.ps1").replace("\r\n", "\n")
}

fn bootstrap(name: &'static str, body: &str) -> Bootstrap {
    const MARKER: &str = "$ErrorActionPreference = 'Stop'\n";
    let files = include_str!("scripts/files.ps1").replace("\r\n", "\n");
    let text = body.replacen(MARKER, &format!("{MARKER}{}\n{files}", directory_ps()), 1);
    Bootstrap {
        name,
        sha256: sha256_hex(text.as_bytes()),
        text,
    }
}

/// bootstrap.go `SetupBootstrap`.
pub fn setup_bootstrap() -> Bootstrap {
    bootstrap("setup.ps1", SETUP_PS1)
}

/// bootstrap.go `RemoveBootstrap`.
pub fn remove_bootstrap() -> Bootstrap {
    bootstrap("remove.ps1", REMOVE_PS1)
}

// PowerShell reads U+2018 to U+201B as single quotes and U+201C to U+201E as
// double quotes, so a value that will sit between quotes may hold none of them.
static STUB_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^[A-Za-z]:\\[^"'\u{2018}-\u{201E}`$;&|<>*?\r\n]{0,240}$"#).unwrap()
});
static STUB_VALUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^[^"'\u{2018}-\u{201E}`$;&|<>*?\r\n]{0,260}$"#).unwrap());
static STUB_HASH: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[0-9A-F]{64}$").unwrap());
static STUB_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z]+\.ps1$").unwrap());
static STUB_PARAM: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Z][A-Za-z]{0,31}$").unwrap());
static STUB_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new("@([A-Z]+)@").unwrap());
static SID: LazyLock<Regex> = LazyLock::new(|| Regex::new("^S-1-[0-9]+(-[0-9]+){1,15}$").unwrap());

/// elevated.go `SecureVMStub`: runs a verified bootstrap file while holding
/// leases on the recorded data and guard directories.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SecureVmStub {
    pub data_dir: String,
    /// Where the app wrote the bootstrap.
    pub script: String,
    pub script_name: String,
    pub script_sha256: String,
    /// The bootstrap's named parameters, in order.
    pub args: Vec<(&'static str, String)>,
}

impl SecureVmStub {
    /// elevated.go `Build`. Every value is checked against a strict grammar
    /// before it is put between single quotes, so none can end the quote.
    pub fn build(&self) -> Result<String, String> {
        for (what, p) in [("data folder", &self.data_dir), ("script", &self.script)] {
            if !STUB_PATH.is_match(p) || p.contains("..") {
                return Err(format!(
                    "the {what} {} is not an absolute Windows path",
                    go_quote(p)
                ));
            }
        }
        if !STUB_NAME.is_match(&self.script_name) {
            return Err(format!(
                "script name {} is not allowed",
                go_quote(&self.script_name)
            ));
        }
        if !STUB_HASH.is_match(&self.script_sha256) {
            return Err("the script hash is not 64 uppercase hex digits".into());
        }
        let mut args = Vec::new();
        for (name, value) in &self.args {
            if !STUB_PARAM.is_match(name) || !STUB_VALUE.is_match(value) {
                return Err(format!(
                    "bootstrap argument {} is not allowed",
                    go_quote(name)
                ));
            }
            args.push(format!("-{name} '{value}'"));
        }
        let create = if self.script_name == "remove.ps1" {
            "$false"
        } else {
            "$true"
        };
        // One pass over the template: a value is never searched for marks.
        Ok(STUB_MARK
            .replace_all(STUB_PS1, |c: &regex::Captures<'_>| match &c[1] {
                "SCRIPT" => self.script.clone(),
                "NAME" => self.script_name.clone(),
                "HASH" => self.script_sha256.clone(),
                "DATA" => self.data_dir.clone(),
                "BADHASH" => EXIT_BAD_HASH.to_string(),
                "CREATE" => create.to_owned(),
                "PRELUDE" => directory_ps(),
                _ => args.join(" "),
            })
            .into_owned())
    }
}

/// elevated.go `ElevatedArgs`: what System32's `powershell.exe` gets after
/// `-NoProfile -NonInteractive`.
pub fn elevated_args(
    script: &str,
    user_sid: &str,
    already_elevated: bool,
) -> Result<Vec<String>, String> {
    if !SID.is_match(user_sid) {
        return Err(format!(
            "{} is not a Windows account SID",
            go_quote(user_sid)
        ));
    }
    let utf16: Vec<u8> = format!("$CashPilotUserSid = '{user_sid}'\n{script}")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let enc = STANDARD.encode(utf16);
    let args = if already_elevated {
        vec!["-EncodedCommand".to_owned(), enc]
    } else {
        vec!["-Command".to_owned(), LAUNCHER_PS1.replace("@ENC@", &enc)]
    };
    let n = 260
        + " -NoProfile -NonInteractive".len()
        + 2
        + args
            .iter()
            .map(|a| a.encode_utf16().count() + 3)
            .sum::<usize>();
    if n > MAX_COMMAND_LINE {
        return Err(format!(
            "the admin script is too long for one Windows command line ({n} of {MAX_COMMAND_LINE} characters)"
        ));
    }
    Ok(args)
}

/// The folder of Windows PowerShell in the system folder that Windows reports,
/// on whatever drive it is. It is never looked up on PATH.
#[cfg(windows)]
pub(crate) fn powershell_dir() -> Result<PathBuf, String> {
    powershell_dir_in(token::system_directory)
}

/// The same for the system folder that `system` reads.
#[cfg(any(windows, test))]
fn powershell_dir_in(system: impl FnOnce() -> std::io::Result<String>) -> Result<PathBuf, String> {
    let system = system().map_err(|e| format!("could not find the Windows system folder: {e}"))?;
    let dir = system.trim().trim_end_matches('\\');
    let b = dir.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || &b[1..3] != br":\" {
        return Err(format!(
            "{} is not an absolute Windows folder",
            go_quote(&system)
        ));
    }
    Ok(PathBuf::from(format!(r"{dir}\WindowsPowerShell\v1.0")))
}

/// The Windows admin prompt (firewall_windows.go `RunElevatedContext`). Off
/// Windows it refuses.
#[derive(Clone, Copy, Debug, Default)]
pub struct AdminPrompt;

#[cfg(not(windows))]
impl RoleLauncher for AdminPrompt {
    fn user_sid(&self) -> Result<String, String> {
        Err(crate::cli::ERR_UNSUPPORTED.into())
    }
    fn run(&self, _: &SecureVmStub, _: File) -> Result<(), RoleError> {
        Err(RoleError::Other(crate::cli::ERR_UNSUPPORTED.into()))
    }
}

#[cfg(windows)]
impl RoleLauncher for AdminPrompt {
    fn user_sid(&self) -> Result<String, String> {
        token::user_sid().map_err(|e| e.to_string())
    }

    /// A step already running as admin cannot be stopped from here, so nothing
    /// ends this wait early.
    fn run(&self, stub: &SecureVmStub, hold: File) -> Result<(), RoleError> {
        use std::os::windows::process::CommandExt;
        let other = |e: &dyn std::fmt::Display| RoleError::Other(e.to_string());
        let sid = token::user_sid().map_err(|e| {
            RoleError::Other(format!(
                "could not read which Windows account is signed in: {e}"
            ))
        })?;
        let elevated = token::elevated().map_err(|e| other(&e))?;
        let script = stub.build().map_err(RoleError::Other)?;
        let args = elevated_args(&script, &sid, elevated).map_err(RoleError::Other)?;
        let powershell = powershell_dir().map_err(RoleError::Other)?;
        // The launcher waits for the elevated step.
        run_held(
            Command::new(powershell.join("powershell.exe"))
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .args(["-NoProfile", "-NonInteractive"])
                .args(args),
            hold,
        )
    }
}

/// Runs `command` to its end. The empty file `hold` is its standard input, so it
/// stays open until the command has ended, also when this app ends first.
#[cfg(any(windows, test))]
pub(crate) fn run_held(command: &mut Command, hold: File) -> Result<(), RoleError> {
    let mut child = command
        .stdin(hold)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| RoleError::Other(e.to_string()))?;
    loop {
        match child.wait() {
            Ok(s) if s.success() => return Ok(()),
            Ok(s) => return Err(RoleError::Exit(s.code().unwrap_or(1) as u32)),
            // A wait that failed says nothing about the step.
            Err(_) => std::thread::sleep(std::time::Duration::from_secs(1)),
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) mod token {
    use std::io;
    use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_USER, TokenElevation, TokenUser,
    };

    /// `GetCurrentProcessToken()`, a pseudo handle nobody closes.
    const PROCESS_TOKEN: HANDLE = (-4isize) as HANDLE;

    pub fn user_sid() -> io::Result<String> {
        // Aligned for TOKEN_USER; the SID it points at sits in the same buffer.
        let mut buf = [0usize; 128];
        let (mut len, mut text) = (0, std::ptr::null_mut());
        unsafe {
            if GetTokenInformation(
                PROCESS_TOKEN,
                TokenUser,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                &mut len,
            ) == 0
                || ConvertSidToStringSidW((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text)
                    == 0
            {
                return Err(io::Error::last_os_error());
            }
            let n = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text.cast());
            Ok(sid)
        }
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }

    /// The system folder Windows runs from, such as `C:\Windows\System32`.
    pub fn system_directory() -> io::Result<String> {
        let mut buf = [0u16; 1024];
        // The result is the length, or the size it needs when that is larger.
        let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        match buf.get(..n) {
            Some([]) => Err(io::Error::last_os_error()),
            Some(dir) => String::from_utf16(dir).map_err(io::Error::other),
            None => Err(io::Error::other("its path is too long")),
        }
    }

    pub fn elevated() -> io::Result<bool> {
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0;
        unsafe {
            if GetTokenInformation(
                PROCESS_TOKEN,
                TokenElevation,
                (&raw mut e).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(e.TokenIsElevated != 0)
    }
}

/// elevated.go `elevatedLauncher`. A "no" at the prompt ends with
/// [`EXIT_CANCELLED`], so no translated text is read.
const LAUNCHER_PS1: &str = concat!(
    "$ErrorActionPreference = 'Stop'; ",
    "$ProgressPreference = 'SilentlyContinue'; ",
    "$si = New-Object System.Diagnostics.ProcessStartInfo; ",
    r"$si.FileName = Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\v1.0\powershell.exe'; ",
    "$si.Arguments = '-NoProfile -NonInteractive -EncodedCommand @ENC@'; ",
    "$si.Verb = 'runas'; ",
    "$si.UseShellExecute = $true; ",
    "$si.WindowStyle = 'Hidden'; ",
    "try { $p = [System.Diagnostics.Process]::Start($si) } catch { $e = $_.Exception; while ($e -and -not ($e -is [System.ComponentModel.Win32Exception])) { $e = $e.InnerException }; if ($e) { exit $e.NativeErrorCode }; exit 1 }; ",
    "if ($null -eq $p) { exit 1 }; ",
    "$p.WaitForExit(); ",
    "exit $p.ExitCode",
);

/// elevated.go `Build`'s text. Windows PowerShell must not load the modules a
/// parent PowerShell 7 leaves in `PSModulePath`.
const STUB_PS1: &str = r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
trap { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }
$env:PSModulePath = $env:ProgramFiles + '\WindowsPowerShell\Modules;' + [Environment]::SystemDirectory + '\WindowsPowerShell\v1.0\Modules'
@PRELUDE@
# Every file made from here on belongs to Administrators, whatever the account's default is.
Add-Type -Namespace Cpd -Name Token -MemberDefinition @'
[DllImport("advapi32.dll", SetLastError=true)]
static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
[DllImport("advapi32.dll", SetLastError=true)]
static extern bool SetTokenInformation(IntPtr token, int kind, ref IntPtr owner, int size);
public static void OwnNewFilesBy(byte[] owner) {
  IntPtr token;
  var sid = Marshal.AllocHGlobal(owner.Length);
  Marshal.Copy(owner, 0, sid, owner.Length);
  if (!OpenProcessToken(new IntPtr(-1), 0x80, out token) || !SetTokenInformation(token, 4, ref sid, IntPtr.Size)) {
    throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
  }
}
'@
[Cpd.Token]::OwnNewFilesBy([byte[]](1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 32, 2, 0, 0)) # S-1-5-32-544
$bytes = [IO.File]::ReadAllBytes('@SCRIPT@')
$sha = [Security.Cryptography.SHA256]::Create()
try { $hash = [BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-', '') } finally { $sha.Dispose() }
if ($hash -cne '@HASH@') { exit @BADHASH@ }
$data = '@DATA@'
$create = @CREATE@
$root = Open-CPDDirectory $data $create 'cashpilot-data'
try {
  $guard = Open-CPDDirectory (Join-Path $data 'guard') $create 'cashpilot-guard'
  try {
    $path = Join-Path (Join-Path $data 'guard') ('.' + [guid]::NewGuid().ToString('N') + '.@NAME@')
    $file = [IO.File]::Open($path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
    try {
      try { $file.Write($bytes, 0, $bytes.Length) } finally { $file.Dispose() }
      $locked = [IO.File]::Open($path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
      try {
        if ((Get-FileHash -InputStream $locked -Algorithm SHA256).Hash -cne '@HASH@') { exit @BADHASH@ }
        $ps = Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\v1.0\powershell.exe'
        & $ps -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $path @ARGS@
      } finally { $locked.Dispose() }
    } finally { [IO.File]::Delete($path) }
  } finally { $guard.Dispose() }
} finally { $root.Dispose() }
exit $LASTEXITCODE"#;

/// scripts/setup.ps1: copies the exe and the params into the admin-only guard
/// folder, checks both, and runs the exe copy as `--vm-setup`.
const SETUP_PS1: &str = r#"# CashPilot Secure VM setup bootstrap. The admin stub copied this file into
# the admin-only guard folder and checked its SHA-256 before it ran it.
# It copies the CashPilot exe and the params file next to itself, checks
# each copy's SHA-256, and runs the exe copy as --vm-setup on the params
# copy. The exe copy is also what the guard task runs.
param(
  [Parameter(Mandatory = $true)][string]$Exe,
  [Parameter(Mandatory = $true)][string]$ExeHash,
  [Parameter(Mandatory = $true)][string]$DataDir,
  [Parameter(Mandatory = $true)][string]$TaskPath,
  [Parameter(Mandatory = $true)][string]$TaskName,
  [Parameter(Mandatory = $true)][string]$Action,
  [Parameter(Mandatory = $true)][string]$Params,
  [Parameter(Mandatory = $true)][string]$ParamsHash
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
trap { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }
Import-Module Microsoft.PowerShell.Utility
# The role answers this action of the app.
$env:CPD_VM_ACTION = $Action
$journal = Open-CPDFileJournal $DataDir
$nonce = [guid]::NewGuid().ToString('N')
$exeRel = 'guard\CashPilot-guard.exe'
$stagedExeRel = 'guard\.setup-exe.' + $nonce + '.tmp'
$paramsRel = 'guard\.setup-params.' + $nonce + '.json'
$backupRel = 'guard\.guard-backup.' + $nonce + '.tmp'
$copy = Join-Path $DataDir $exeRel
$pcopy = Join-Path $DataDir $paramsRel
$stagedExe = Join-Path $DataDir $stagedExeRel
$exeBackup = Join-Path $DataDir $backupRel
$description = ''
$stopped = $false
$published = $false
$launched = $false
$exeId = $null
$paramsId = $null
$oldId = $null

function Get-OwnedTask {
  $t = @(Get-ScheduledTask -TaskPath $TaskPath -TaskName $TaskName -ErrorAction SilentlyContinue)
  if ($t.Count -eq 0) { return }
  if ($t.Count -ne 1 -or -not $description -or $t[0].Description -cne $description) {
    throw 'The scheduled task was not made by this install.'
  }
  $t[0]
}
try {
  $exeId = Copy-CPDFile $journal $stagedExeRel $Exe
  $paramsId = Copy-CPDFile $journal $paramsRel $Params
  if ((Get-FileHash -LiteralPath $stagedExe -Algorithm SHA256).Hash -ne $ExeHash.ToUpper() -or
      (Get-FileHash -LiteralPath $pcopy -Algorithm SHA256).Hash -ne $ParamsHash.ToUpper()) { exit 13 }

  $planPath = Join-Path $DataDir 'desired.json'
  if (Test-Path -LiteralPath $planPath -PathType Leaf) {
    $plan = Get-Content -LiteralPath $planPath -Raw | ConvertFrom-Json
    if ($plan.guardTaskId -ceq ($TaskPath + $TaskName) -and $plan.owner -cmatch '^[0-9a-f]{32}$' -and $plan.names.dataDir -eq $DataDir -and
        $plan.names.guardTask -eq ($TaskPath + $TaskName)) {
      $description = 'CashPilot Secure VM guard. cashpilot-owner=' + $plan.owner
    }
  }
  $oldId = Get-CPDFileID $journal $exeRel
  $task = Get-OwnedTask
  if ($task -and $task.State.ToString() -eq 'Running') {
    Stop-ScheduledTask -InputObject $task | Out-Null
    $stopped = $true
    for ($i = 0; $i -lt 30; $i++) {
      $task = Get-OwnedTask
      if (-not $task -or $task.State.ToString() -ne 'Running') { break }
      Start-Sleep -Seconds 1
    }
    if ($task -and $task.State.ToString() -eq 'Running') { throw 'The guard task did not stop.' }
  }

  Write-CPDFileRecord $journal $exeRel $exeId
  if ($oldId) {
    Write-CPDFileRecord $journal $backupRel $oldId
    if ((Get-CPDFileID $journal $exeRel) -cne $oldId) { throw 'The guard executable changed.' }
    [IO.File]::Replace($stagedExe, $copy, $exeBackup)
  } else { [IO.File]::Move($stagedExe, $copy) }
  $published = $true
  # -Wait matters for a GUI-subsystem exe.
  $p = Start-Process -FilePath $copy -ArgumentList @('--vm-setup', ('"' + $pcopy + '"')) -Wait -PassThru -WindowStyle Hidden
  $code = $p.ExitCode
  # Exit 2 rejects the input before the setup role changes the journal.
  $launched = $code -ne 2
} finally {
  if (-not $launched -and $published) {
    Remove-CPDFile $journal $exeRel $exeId
    if ($oldId -and (Get-CPDFileID $journal $backupRel) -ceq $oldId) {
      [IO.File]::Move($exeBackup, $copy)
    }
  }
  Remove-CPDFile $journal $paramsRel $paramsId
  if ($stopped -and (-not $launched -or $code -ne 0)) {
    $task = Get-OwnedTask
    if ($task -and $task.State.ToString() -ne 'Running') { Start-ScheduledTask -InputObject $task | Out-Null }
  }
  Remove-CPDFile $journal $stagedExeRel $exeId
  if (-not $launched -or $code -eq 0 -or $code -eq 3) {
    Remove-CPDFile $journal $backupRel $oldId
  } elseif ($oldId) {
    Write-Output ('kept: ' + $exeBackup + ' (previous guard copy)')
  }
}
exit $code
"#;

/// scripts/remove.ps1: the same for `--vm-remove`.
const REMOVE_PS1: &str = r#"# The elevated caller has verified this script and holds the directory leases.
param(
  [Parameter(Mandatory = $true)][string]$Exe,
  [Parameter(Mandatory = $true)][string]$ExeHash,
  [Parameter(Mandatory = $true)][string]$DataDir,
  [Parameter(Mandatory = $true)][string]$TaskPath,
  [Parameter(Mandatory = $true)][string]$TaskName,
  [Parameter(Mandatory = $true)][string]$Action
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
trap { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }
Import-Module Microsoft.PowerShell.Utility
# The role answers this action of the app.
$env:CPD_VM_ACTION = $Action
$journal = Open-CPDFileJournal $DataDir
$rel = 'guard\.remove-exe.' + [guid]::NewGuid().ToString('N') + '.exe'
$copy = Join-Path $DataDir $rel
$id = $null
try {
  $id = Copy-CPDFile $journal $rel $Exe
  if ((Get-FileHash -LiteralPath $copy -Algorithm SHA256).Hash -ne $ExeHash.ToUpper()) { exit 13 }
  $p = Start-Process -FilePath $copy -ArgumentList @('--vm-remove', ('"' + $DataDir + '"')) -Wait -PassThru -WindowStyle Hidden
  $code = $p.ExitCode
} finally {
  Remove-CPDFile $journal $rel $id
}
exit $code
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `script` in Windows PowerShell with `args`, from a file.
    #[cfg(windows)]
    fn powershell(script: &str, args: &[&std::path::Path]) -> std::process::Output {
        let dir = crate::artifacts::test_dir();
        let file = dir.path().join("test.ps1");
        std::fs::write(&file, script).unwrap();
        std::process::Command::new(powershell_dir().unwrap().join("powershell.exe"))
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
            ])
            .arg("-File")
            .arg(file)
            .args(args)
            .env_remove("PSModulePath")
            .output()
            .unwrap()
    }

    /// The scripts as they are sent, with every part filled in.
    #[cfg(windows)]
    #[test]
    fn windows_powershell_can_read_every_elevated_script() {
        let dir = crate::artifacts::test_dir();
        let file = dir.path().join("sent.ps1");
        let mut remove = stub();
        remove.script_name = "remove.ps1".into();
        let sent = [
            setup_bootstrap().text,
            remove_bootstrap().text,
            stub().build().unwrap(),
            remove.build().unwrap(),
            LAUNCHER_PS1.replace("@ENC@", "AAAA"),
        ];
        let reads = |text: &str| {
            std::fs::write(&file, text).unwrap();
            let out = powershell(
                "$e = $null\n\
                 $null = [Management.Automation.Language.Parser]::ParseFile($args[0], [ref]$null, [ref]$e)\n\
                 $e | Out-String | Write-Output\n\
                 exit @($e).Count",
                &[&file],
            );
            (out.status.success(), format!("{out:?}"))
        };
        for text in &sent {
            let (ok, out) = reads(text);
            assert!(ok, "{out}");
        }
        assert!(!reads(&sent[0].replacen('{', "", 1)).0);
    }

    /// The roles accept the folders and the records that the bootstrap makes.
    #[cfg(windows)]
    #[test]
    fn the_roles_accept_what_the_bootstrap_makes() {
        use crate::artifacts::*;
        let dir = crate::artifacts::test_dir();
        let data = dir.path().join("data");
        // As the app hands its files over, in a folder that it holds open.
        let id = cashpilot_securevm_core::InstanceId::DEFAULT;
        let mut staged = crate::engine::PrivateFolder::new(dir.path(), &id).unwrap();
        let source = PathBuf::from(staged.write("source.exe", b"exe").unwrap());
        // The stub sets the scene, up to where it reads its own script.
        let stub = stub().build().unwrap();
        let own = stub.lines().find(|l| l.contains("::OwnNewFilesBy("));
        let script = format!(
            "{}\n{}\n{}\n{}\n{}",
            stub.split("$bytes = [IO.File]::").next().unwrap(),
            include_str!("scripts/files.ps1"),
            // An account whose new files are its own.
            r"$user = [Security.Principal.WindowsIdentity]::GetCurrent().User
$sid = New-Object byte[] $user.BinaryLength
$user.GetBinaryForm($sid, 0)
[Cpd.Token]::OwnNewFilesBy($sid)
[IO.File]::WriteAllText($args[1] + '.user', '')",
            own.unwrap(),
            r#"$data = $args[0]
$guard = Join-Path $data 'guard'
$root = Open-CPDDirectory $data $true 'cashpilot-data'
$lease = Open-CPDDirectory $guard $true 'cashpilot-guard'
$journal = Open-CPDFileJournal $data
$null = Copy-CPDFile $journal 'guard\CashPilot-guard.exe' $args[1]
$moved = $true
try { [IO.Directory]::Move($guard, $guard + '2') } catch { $moved = $false }
if ($moved) { throw 'a held folder was renamed' }
$lease.Dispose()
$root.Dispose()
$ps = (Get-Process -Id $PID).Path
& $ps -NoProfile -Command "New-Item -ItemType File '$data\child'"
$env:CPD_VM_ACTION = 'the action'
$started = "-NoProfile -Command New-Item -ItemType File '$data\started' -Value `$env:CPD_VM_ACTION"
Start-Process -FilePath $ps -ArgumentList $started -Wait -WindowStyle Hidden"#
        );
        let out = powershell(&script, &[&data, &source]);
        assert!(out.status.success(), "{out:?}");
        assert!(open_file(&source.with_extension("exe.user"), false).is_err());
        staged.remove().unwrap();
        let guard = data.join("guard");
        check_created_directory(&data).unwrap();
        setup_access(&guard).unwrap();
        for path in [
            &guard,
            &guard.join(DIR_MARKER_FILE),
            &data.join(DIR_MARKER_FILE),
        ] {
            assert!(is_own_folder(&data, path, ""), "{}", path.display());
        }
        let exe = guard.join("CashPilot-guard.exe");
        setup_access(&exe).unwrap();
        check_journaled_file(&data, &exe).unwrap();
        // So are the files of what the bootstrap starts, in both of its ways.
        for made in ["child", "started"] {
            open_file(&data.join(made), false).unwrap();
        }
        // What it starts also gets the action.
        let action = std::fs::read_to_string(data.join("started")).unwrap();
        assert_eq!(action, "the action");
        // The roles go on with the same journal, and remove what it holds.
        write_journaled_atomic(&data, "status.json", b"{}", 0o644).unwrap();
        let (removed, errors) = cleanup_artifacts(&data, false);
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(removed, ["status.json", "guard/CashPilot-guard.exe"]);
    }

    fn stub() -> SecureVmStub {
        SecureVmStub {
            data_dir: r"C:\ProgramData\CashPilot".into(),
            script: r"C:\Users\me\AppData\Local\Temp\cashpilot-vm-1\setup.ps1".into(),
            script_name: "setup.ps1".into(),
            script_sha256: setup_bootstrap().sha256,
            args: vec![
                ("Exe", r"C:\Program Files\CashPilot\CashPilot.exe".into()),
                ("TaskPath", r"\CashPilot\".into()),
            ],
        }
    }

    /// The real script makes the ISO, and only the ISO stays. One that cannot be
    /// completed leaves nothing.
    #[cfg(windows)]
    #[test]
    fn the_answer_iso_is_complete_and_on_record() {
        use crate::artifacts::*;
        use crate::host::Builder;
        let dir = crate::artifacts::test_dir();
        let data = dir.path().join("data");
        let script = format!(
            "$ErrorActionPreference = 'Stop'\n{}\n\
             (Open-CPDDirectory $args[0] $true 'cashpilot-data').Dispose()",
            directory_ps()
        );
        let out = powershell(&script, &[&data]);
        assert!(out.status.success(), "{out:?}");
        let iso = data.join("answer.iso");
        // The disk is full after the first byte.
        let script = format!(
            "$ErrorActionPreference = 'Stop'\n{}\n{}\n{}\n{}",
            r#"$in = @{ path = $args[0]; xml = 'PHg+' }
function Write-Doc { }
Add-Type -TypeDefinition @'
using System.IO;
public static class CpdIso {
  public static void Write(object image, Stream to) { to.WriteByte(1); throw new IOException("full"); }
  public static void Write(object image, string to) {
    using (var f = new FileStream(to, FileMode.CreateNew)) { Write(image, f); }
  }
}
'@"#,
            directory_ps(),
            include_str!("scripts/files.ps1"),
            include_str!("scripts/WriteAnswerISO.ps1"),
        );
        let out = powershell(&script, &[&iso]);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && error.contains("full"), "{out:?}");
        let left = || {
            let names = std::fs::read_dir(&data).unwrap();
            let names = names.map(|e| e.unwrap().file_name().into_string().unwrap());
            names.filter(|n| n.contains("answer")).collect::<Vec<_>>()
        };
        assert_eq!(left(), Vec::<String>::new());
        let h = crate::host::WinHost::new(data.to_string_lossy());
        let ctx = cashpilot_securevm_core::Ctx::background();
        h.write_answer_iso(&ctx, &iso.to_string_lossy(), b"<unattend/>")
            .unwrap();
        check_journaled_file(&data, &iso).unwrap();
        let bytes = std::fs::read(&iso).unwrap();
        assert!(bytes.windows(5).any(|w| w == b"CD001"));
        assert!(bytes.windows(11).any(|w| w == b"<unattend/>"));
        assert_eq!(left(), ["answer.iso"]);
    }

    /// A script that runs elevated changes only on purpose, with its digest here.
    #[test]
    fn elevated_scripts_are_pinned_byte_for_byte() {
        assert_eq!(
            setup_bootstrap().sha256,
            "A77953CD5968E3735D6F95E85966F37E97CEA9D51B397787AC8A351A5CFE65E8"
        );
        assert_eq!(
            remove_bootstrap().sha256,
            "85AE6C2892BA877ADF356F48851A789C91A5A5744A8A414B16172C76EE3C1084"
        );
        let mut s = stub();
        assert_eq!(
            sha256_hex(s.build().unwrap().as_bytes()),
            "5641A8C22FAADABA8CD3F185A674FDA36A0ECC7D5BAAAD3C7F4182CD7AC60BDD"
        );
        s.script_name = "remove.ps1".into();
        assert_eq!(
            sha256_hex(s.build().unwrap().as_bytes()),
            "307007CAF71710BB82E72F24D09EA6653F896184C76305DA0EF80376440E5EA8"
        );
        for (elevated, want) in [
            (
                false,
                "6BC110A30D37E5409B23220CAD069CD9CC24B957F6D8D4CEF0C6B25035CE54BD",
            ),
            (
                true,
                "34D119D577C4F74AA121BD20E8D106D266B4248F8474F63523E902F90E41CFFC",
            ),
        ] {
            let args = elevated_args("exit 0", "S-1-5-21-1-2-3-1001", elevated).unwrap();
            assert_eq!(sha256_hex(args.join("\n").as_bytes()), want);
        }
    }

    #[test]
    fn stub_refuses_a_value_that_could_end_its_quote() {
        for bad in [
            "'", "\u{2018}", "\u{2019}", "\u{201A}", "\u{201B}", "\u{201D}", "$", "`", "\n",
        ] {
            let mut s = stub();
            s.script = format!(r"C:\Users\a{bad}b\setup.ps1");
            assert!(s.build().is_err(), "script {bad:?}");
            let mut s = stub();
            s.args[0].1 = format!(r"C:\Users\a{bad}b\CashPilot.exe");
            assert!(s.build().is_err(), "argument {bad:?}");
        }
        for (data_dir, name, hash) in [
            (r"C:\ProgramData\..\x", "setup.ps1", "A".repeat(64)),
            (r"\\server\share", "setup.ps1", "A".repeat(64)),
            (r"C:\ProgramData\CashPilot", "Setup.ps1", "A".repeat(64)),
            (r"C:\ProgramData\CashPilot", "setup.ps1", "a".repeat(64)),
        ] {
            let s = SecureVmStub {
                data_dir: data_dir.into(),
                script_name: name.into(),
                script_sha256: hash,
                ..stub()
            };
            assert!(s.build().is_err(), "{s:?}");
        }
    }

    #[test]
    fn a_mark_inside_a_value_stays_text() {
        let mut s = stub();
        s.script = r"C:\Users\@ARGS@\setup.ps1".into();
        let text = s.build().unwrap();
        assert!(text.contains(r"ReadAllBytes('C:\Users\@ARGS@\setup.ps1')"));
    }

    #[test]
    fn setup_fits_one_command_line_with_long_paths() {
        let long = |name: &str| format!(r"C:\{}\{name}", "x".repeat(200));
        let mut s = stub();
        s.script = long("setup.ps1");
        s.args = vec![
            ("Exe", long("CashPilot.exe")),
            ("ExeHash", "A".repeat(64)),
            ("DataDir", s.data_dir.clone()),
            ("TaskPath", r"\CashPilot\".into()),
            ("TaskName", "VMGuard".into()),
            ("Action", "a".repeat(32)),
            ("Params", long("params.json")),
            ("ParamsHash", "A".repeat(64)),
        ];
        elevated_args(&s.build().unwrap(), "S-1-5-21-1-2-3-1001", false).unwrap();
        assert!(elevated_args(&"x".repeat(MAX_COMMAND_LINE), "S-1-5-18", false).is_err());
        assert!(elevated_args("exit 0", "S-1-5-21'; calc; '", false).is_err());
    }

    #[test]
    fn powershell_is_found_in_the_folder_windows_reports() {
        for system in [r"D:\WIN\System32", r"D:\WIN\System32\"] {
            assert_eq!(
                powershell_dir_in(|| Ok(system.into())).unwrap(),
                PathBuf::from(r"D:\WIN\System32\WindowsPowerShell\v1.0")
            );
        }
        for bad in ["", "System32", r"\\server\System32", "D:"] {
            assert!(powershell_dir_in(|| Ok(bad.into())).is_err(), "{bad}");
        }
        assert!(powershell_dir_in(|| Err(std::io::Error::other("x"))).is_err());
        #[cfg(windows)]
        assert!(powershell_dir().unwrap().join("powershell.exe").is_file());
    }

    /// The launcher takes a file as its input, and its own command still runs.
    #[cfg(windows)]
    #[test]
    fn powershell_runs_its_command_with_the_held_file() {
        let exe = powershell_dir().unwrap().join("powershell.exe");
        let args = ["-NoProfile", "-NonInteractive", "-Command", "exit 7"];
        let hold = tempfile::tempfile().unwrap();
        let end = run_held(Command::new(exe).args(args), hold);
        assert_eq!(end, Err(RoleError::Exit(7)));
    }

    #[cfg(not(windows))]
    #[test]
    fn the_prompt_refuses_off_windows() {
        assert!(AdminPrompt.user_sid().is_err());
        let end = AdminPrompt.run(&stub(), tempfile::tempfile().unwrap());
        assert!(matches!(end, Err(RoleError::Other(_))));
    }
}
