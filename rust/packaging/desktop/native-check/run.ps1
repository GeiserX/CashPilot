#requires -Version 7.0
<#
.SYNOPSIS
Run the real-binary Mysterium (no-Docker) verification harness on Windows.

.DESCRIPTION
Runs the unit tests, full real-binary lifecycle check (using TerminateProcess for
crash simulation), and exact negative-control proofs in an isolated temporary workspace
with a dead DOCKER_HOST and isolated HOME/USERPROFILE.
#>
[CmdletBinding()]
param(
    [string] $PythonBin = 'python',
    [string] $CacheDir = '',
    [string] $Archive = '',
    [string] $Binary = '',
    [switch] $SkipNegatives
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not $IsWindows) {
    throw 'run.ps1 is intended for Windows PowerShell 7+. Use run.sh on Linux or macOS.'
}

$scriptDir = $PSScriptRoot
$tmpBase = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
$rand = -join ((48..57) + (97..122) | Get-Random -Count 8 | ForEach-Object { [char]$_ })
$workDir = Join-Path $tmpBase "cp-native-check-$rand"
New-Item -ItemType Directory -Path $workDir -Force | Out-Null

$cachePath = if ($CacheDir) { $CacheDir } else { Join-Path $workDir 'cache' }
New-Item -ItemType Directory -Path $cachePath -Force | Out-Null

$isolatedHome = Join-Path $workDir 'isolated-home'
New-Item -ItemType Directory -Path $isolatedHome -Force | Out-Null

$prevEnv = @{
    HOME        = $env:HOME
    USERPROFILE = $env:USERPROFILE
    DOCKER_HOST = $env:DOCKER_HOST
}

$extraArgs = @()
if ($Archive) { $extraArgs += @('--archive', $Archive) }
if ($Binary) { $extraArgs += @('--binary', $Binary) }

try {
    $env:HOME = $isolatedHome
    $env:USERPROFILE = $isolatedHome
    $env:DOCKER_HOST = 'npipe:////./pipe/cashpilot-native-check-no-docker'

    Write-Host '==> 1/3: Harness unit tests'
    & $PythonBin (Join-Path $scriptDir 'test_harness.py')
    if ($LASTEXITCODE -ne 0) { throw "test_harness.py failed ($LASTEXITCODE)" }

    Write-Host '==> 2/3: Real Mysterium lifecycle check (install -> start -> stop -> reinstall+start -> crash+restart -> remove)'
    & $PythonBin (Join-Path $scriptDir 'check_mysterium.py') --cache-dir $cachePath @extraArgs
    if ($LASTEXITCODE -ne 0) { throw "check_mysterium.py failed ($LASTEXITCODE)" }

    if (-not $SkipNegatives) {
        Write-Host '==> 3/3: Real-binary negative-control proofs (each must exit 1 with exact FAIL message)'
        $PSNativeCommandUseErrorActionPreference = $false
        $controls = @(
            @{ Mode = 'bad-sha256';         Expected = 'FAIL: SHA-256 mismatch' }
            @{ Mode = 'leaked-child';       Expected = 'FAIL: leaked process(es)' }
            @{ Mode = 'identity-corrupted'; Expected = 'FAIL: identity keystore mismatch' }
            @{ Mode = 'identity-missing';   Expected = 'FAIL: identity keystore directory missing' }
        )
        foreach ($ctrl in $controls) {
            $mode = $ctrl.Mode
            $expected = $ctrl.Expected
            $out = & $PythonBin (Join-Path $scriptDir 'check_mysterium.py') --cache-dir $cachePath --negative-control $mode @extraArgs 2>&1
            $rc = $LASTEXITCODE
            $lines = @($out | ForEach-Object { "$_" })
            if ($rc -ne 1) {
                throw "negative control '$mode' exited $rc (expected 1):`n$($lines -join "`n")"
            }
            $matched = $lines | Where-Object { $_.Contains($expected) } | Select-Object -First 1
            if (-not $matched) {
                throw "negative control '$mode' did not emit expected '$expected':`n$($lines -join "`n")"
            }
            Write-Host "  negative-control[$mode]: RED as expected (rc=$rc) -> $matched"
        }
    }

    Write-Host 'PASS: all native Mysterium checks and negative controls succeeded'
} finally {
    foreach ($k in $prevEnv.Keys) {
        if ($null -eq $prevEnv[$k]) {
            Remove-Item -Path "Env:$k" -ErrorAction SilentlyContinue
        } else {
            Set-Item -Path "Env:$k" -Value $prevEnv[$k]
        }
    }
    Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction SilentlyContinue
}
