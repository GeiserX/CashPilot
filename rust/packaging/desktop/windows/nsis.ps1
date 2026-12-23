#requires -Version 7.0
<#
.SYNOPSIS
Installs one fixed NSIS version into RUNNER_TEMP and writes the path of makensis.exe.
The setup is built by this program, so its download is checked before it runs.
#>
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$version = '3.13'
$sha256 = 'db9a1038bbc0e53fef24f423fd609979bd578e942f1be1198db186d1c42652a3'
$url = "https://downloads.sourceforge.net/project/nsis/NSIS%203/$version/nsis-$version-setup.exe"

$setup = Join-Path $env:RUNNER_TEMP "nsis-$version-setup.exe"
$folder = Join-Path $env:RUNNER_TEMP "nsis-$version"
curl.exe -fsSL --retry 5 --retry-all-errors -o $setup $url
if ($LASTEXITCODE -ne 0) { throw "the NSIS download failed with exit code $LASTEXITCODE" }
$found = (Get-FileHash -LiteralPath $setup -Algorithm SHA256).Hash
if ($found -ne $sha256) { throw "NSIS $version has SHA-256 $found, expected $sha256" }

# NSIS reads /D to the end of the line: it comes last and takes no quotes.
$install = Start-Process -FilePath $setup -ArgumentList "/S /D=$folder" -Wait -PassThru
if ($install.ExitCode -ne 0) { throw "the NSIS setup exited $($install.ExitCode)" }
$makensis = Join-Path $folder 'makensis.exe'
$got = (& $makensis -VERSION).Trim()
if ($got -cne "v$version") { throw "makensis reports $got, expected v$version" }
$makensis
