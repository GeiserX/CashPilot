#requires -Version 7.0
<#
.SYNOPSIS
Opens the application, portable or installed, and requires it to live for 20 seconds with its
own window, a WebView2 process and its page (page.ps1). Without WebView2 the application shows only an
error box.

It writes into this user's profile and, while it runs, a WebView2 policy for this one file
name into the registry, so it is for a throwaway CI runner.
#>
param(
    [Parameter(Mandatory)] [string] $Application
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:CI -cne 'true') { throw 'run it on a throwaway CI runner only' }

# What WebView2 runs with, for the log: the names of its switches, and the value only of the
# two that hold nothing private. The others hold paths of this user.
function Show-WebView([int] $Parent) {
    $elevated = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    Write-Host "this shell is elevated: $elevated"
    $all = @(Get-CimInstance Win32_Process)
    $below = @($Parent)
    for ($i = 0; $i -lt $below.Count; $i++) {
        $below += @($all | Where-Object { $_.ParentProcessId -eq $below[$i] -and $_.ProcessId -notin $below } | ForEach-Object ProcessId)
    }
    foreach ($view in $all | Where-Object { $_.Name -eq 'msedgewebview2.exe' -and $_.ProcessId -in $below }) {
        Write-Host "msedgewebview2.exe $($view.ProcessId): $(Get-SwitchNames "$($view.CommandLine)")"
    }
}

function Get-SwitchNames([string] $Line) {
    $names = foreach ($switch in [regex]::Matches(($Line -replace '"[^"]*"'), '(?<= )--([a-z0-9-]+)(=\S*)?')) {
        $name = $switch.Groups[1].Value
        if ($name -cin 'type', 'remote-debugging-port') { $switch.Value } else { "--$name" }
    }
    $names -join ' '
}

# A free port of this computer, for WebView2 of this one start.
$free = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
$free.Start()
$port = $free.LocalEndpoint.Port
$free.Stop()
# A runner is elevated, and for an elevated application WebView2 ignores the variable
# WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS. It takes the policy of the computer:
# https://learn.microsoft.com/microsoft-edge/webview2/concepts/security
$policy = 'HKLM:\Software\Policies\Microsoft\Edge\WebView2\AdditionalBrowserArguments'
$name = Split-Path -Leaf $Application
if (-not (Test-Path -LiteralPath $policy)) { $null = New-Item -Path $policy -Force }
$app = $null
$ours = $false
try {
    # Without -Force: a value that is there already is not ours to replace.
    $null = New-ItemProperty -LiteralPath $policy -Name $name -Value "--remote-debugging-port=$port"
    $ours = $true
    $app = Start-Process -FilePath $Application -PassThru
    if ($app.WaitForExit(20000)) { throw "the application ended with exit code $($app.ExitCode)" }
    $app.Refresh()
    $title = $app.MainWindowTitle
    if ($title -cnotlike 'CashPilot*') { throw "the application has no window of its own (title '$title')" }
    $views = @(Get-CimInstance Win32_Process -Filter "Name = 'msedgewebview2.exe' AND ParentProcessId = $($app.Id)")
    if (-not $views.Count) { throw 'the application did not start WebView2' }
    try {
        $page = & (Join-Path $PSScriptRoot 'page.ps1') -Port $port
    } catch {
        $closed = $_
        try { Show-WebView $app.Id } catch { Write-Host "no list of WebView2: $_" }
        throw $closed
    }
    Write-Output "$(Split-Path -Leaf $Application): open for 20 s, window '$title', WebView2 running, $page"
} finally {
    if ($ours) { Remove-ItemProperty -LiteralPath $policy -Name $name -ErrorAction Continue }
    if ($app -and -not $app.HasExited) {
        $app.Kill($true)
        $app.WaitForExit()
    }
}
