#requires -Version 7.0
<#
.SYNOPSIS
Opens the portable application and requires it to live for 20 seconds with its own window
and a WebView2 process. Without WebView2 the application shows only an error box.

It writes into this user's profile, so it is for a throwaway CI runner.
#>
param(
    [Parameter(Mandatory)] [string] $Application
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:CI -cne 'true') { throw 'run it on a throwaway CI runner only' }

$app = Start-Process -FilePath $Application -PassThru
try {
    if ($app.WaitForExit(20000)) { throw "the application ended with exit code $($app.ExitCode)" }
    $app.Refresh()
    $title = $app.MainWindowTitle
    if ($title -cnotlike 'CashPilot*') { throw "the application has no window of its own (title '$title')" }
    $views = @(Get-CimInstance Win32_Process -Filter "Name = 'msedgewebview2.exe' AND ParentProcessId = $($app.Id)")
    if (-not $views.Count) { throw 'the application did not start WebView2' }
    Write-Output "$(Split-Path -Leaf $Application): open for 20 s, window '$title', WebView2 running"
} finally {
    if (-not $app.HasExited) {
        $app.Kill($true)
        $app.WaitForExit()
    }
}
