#requires -Version 7.0
<#
.SYNOPSIS
Opens the portable application and requires it to live for 20 seconds with its own window
a WebView2 process and its page (page.ps1). Without WebView2 the application shows only an
error box.

It writes into this user's profile, so it is for a throwaway CI runner.
#>
param(
    [Parameter(Mandatory)] [string] $Application
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:CI -cne 'true') { throw 'run it on a throwaway CI runner only' }

# A free port of this computer, for WebView2 of this one start.
$free = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
$free.Start()
$port = $free.LocalEndpoint.Port
$free.Stop()
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=$port"
try {
    $app = Start-Process -FilePath $Application -PassThru
} finally {
    Remove-Item Env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS
}
try {
    if ($app.WaitForExit(20000)) { throw "the application ended with exit code $($app.ExitCode)" }
    $app.Refresh()
    $title = $app.MainWindowTitle
    if ($title -cnotlike 'CashPilot*') { throw "the application has no window of its own (title '$title')" }
    $views = @(Get-CimInstance Win32_Process -Filter "Name = 'msedgewebview2.exe' AND ParentProcessId = $($app.Id)")
    if (-not $views.Count) { throw 'the application did not start WebView2' }
    $page = & (Join-Path $PSScriptRoot 'page.ps1') -Port $port
    Write-Output "$(Split-Path -Leaf $Application): open for 20 s, window '$title', WebView2 running, $page"
} finally {
    if (-not $app.HasExited) {
        $app.Kill($true)
        $app.WaitForExit()
    }
}
