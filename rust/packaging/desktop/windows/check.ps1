#requires -Version 7.0
using namespace System.Reflection.PortableExecutable

[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $Candidate,
    [Parameter(Mandatory)] [ValidatePattern('\A[0-9]+\.[0-9]+\.[0-9]+\z')] [string] $ExpectedVersion,
    [Parameter(Mandatory)] [ValidateSet('amd64', 'arm64')] [string] $Arch
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$runnerArch, $machine = @{ amd64 = 'X64', 'Amd64'; arm64 = 'ARM64', 'Arm64' }[$Arch]

if (-not $IsWindows -or $env:CI -cne 'true' -or $env:GITHUB_ACTIONS -cne 'true' -or
    $env:DESKTOP_RUNNER -cne 'github-hosted' -or $env:RUNNER_OS -cne 'Windows' -or
    $env:RUNNER_ARCH -cne $runnerArch -or -not [Environment]::Is64BitProcess) {
    throw "Requires 64-bit PowerShell 7 on a disposable GitHub-hosted Windows $runnerArch runner."
}

$asset = "CashPilot-Desktop-windows-$Arch.exe"
$product = 'CashPilot Club Desktop'
$identifier = 'com.wails.cashpilot-desktop'
$config = Get-Content -Raw -LiteralPath "$PSScriptRoot/../../../apps/desktop/tauri.conf.json" | ConvertFrom-Json
if ($config.productName -cne $product -or $config.mainBinaryName -cne 'CashPilot Desktop' -or
    $config.identifier -cne $identifier -or $config.build.features -cnotcontains 'gui') {
    throw 'Desktop identity or GUI feature differs from the expected Tauri configuration.'
}

# Inspect one local file. Reject device, UNC and alternate stream paths and
# walk from the staging root outwards so no intermediate junction is traversed.
$path = [IO.Path]::GetFullPath($Candidate, $PWD.ProviderPath)
if ($path -notmatch '^[A-Za-z]:\\[^:]+$' -or [IO.Path]::GetFileName($path) -cne $asset) {
    throw "Expected a local path ending in $asset."
}
$staged = $false
foreach ($root in @($env:GITHUB_WORKSPACE, $env:RUNNER_TEMP)) {
    if (-not $root) { continue }
    $prefix = [IO.Path]::TrimEndingDirectorySeparator($root) + '\'
    if (-not $path.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { continue }
    $part = $root
    foreach ($component in $path.Substring($prefix.Length).Split('\')) {
        $part = [IO.Path]::Combine($part, $component)
        if ([IO.File]::GetAttributes($part) -band [IO.FileAttributes]::ReparsePoint) {
            throw 'The candidate path must not contain reparse points.'
        }
    }
    $staged = $true
    break
}
if (-not $staged -or -not [IO.File]::Exists($path)) {
    throw 'Supply a regular file in GITHUB_WORKSPACE or RUNNER_TEMP.'
}
# Windows can resolve a differently cased filename even when the argument is correct.
$files = [IO.Directory]::GetFiles([IO.Path]::GetDirectoryName($path), $asset)
if ($files.Count -ne 1 -or [IO.Path]::GetFileName($files[0]) -cne $asset) {
    throw "The staged filename must be exactly $asset."
}

# Each resource directory has a 16-byte header and 8-byte entries. Directory
# offsets are relative to the resource root. Only the leaf data uses an RVA.
function Get-ResourceEntry([byte[]] $Tree, [int] $Offset, [int] $Id) {
    $named = [BitConverter]::ToUInt16($Tree, $Offset + 12)
    $numeric = [BitConverter]::ToUInt16($Tree, $Offset + 14)
    $entries = $Offset + 16 + 8 * $named
    if ($entries + 8 * $numeric -gt $Tree.Length) { throw 'Truncated resource directory.' }
    for ($i = 0; $i -lt $numeric; $i++) {
        $pos = $entries + 8 * $i
        if ($Id -eq -1 -or [BitConverter]::ToUInt32($Tree, $pos) -eq $Id) {
            [BitConverter]::ToInt32($Tree, $pos + 4)
        }
    }
}

function Get-ResourceDirectory([byte[]] $Tree, [int] $Offset, [int] $Id) {
    $matchesForId = @(Get-ResourceEntry $Tree $Offset $Id)
    if ($matchesForId.Count -ne 1 -or $matchesForId[0] -ge 0) {
        throw "Missing or ambiguous manifest resource directory (ID $Id)."
    }
    return $matchesForId[0] -band 0x7fffffff
}

function Assert-Manifest([PEReader] $Image) {
    $directory = $Image.PEHeaders.PEHeader.ResourceTableDirectory
    if ($directory.Size -lt 16 -or $directory.Size -gt 64MB) { throw 'Invalid PE resource directory size.' }
    $block = $Image.GetSectionData($directory.RelativeVirtualAddress)
    [byte[]] $tree = $block.GetContent(0, $directory.Size)
    # RT_MANIFEST (24), CREATEPROCESS_MANIFEST_RESOURCE_ID (1), all languages.
    $type = Get-ResourceDirectory $tree 0 24
    $name = Get-ResourceDirectory $tree $type 1
    $leaves = @(Get-ResourceEntry $tree $name -1)
    if (-not $leaves.Count) { throw 'Missing application manifest.' }

    foreach ($leaf in $leaves) {
        if ($leaf -lt 0 -or $leaf + 16 -gt $tree.Length) { throw 'Invalid manifest entry.' }
        $rva = [BitConverter]::ToInt32($tree, $leaf)
        $size = [BitConverter]::ToInt32($tree, $leaf + 4)
        if ($size -le 0 -or $size -gt 1MB) { throw 'Invalid manifest size.' }
        [byte[]] $bytes = $Image.GetSectionData($rva).GetContent(0, $size)
        $settings = [Xml.XmlReaderSettings]::new()
        $settings.DtdProcessing = [Xml.DtdProcessing]::Prohibit
        $settings.XmlResolver = $null
        $settings.CloseInput = $true
        $reader = [Xml.XmlReader]::Create([IO.MemoryStream]::new($bytes), $settings)
        $xml = [Xml.XmlDocument]::new()
        try { $xml.Load($reader) } finally { $reader.Dispose() }

        $ns = [Xml.XmlNamespaceManager]::new($xml.NameTable)
        $ns.AddNamespace('a', 'urn:schemas-microsoft-com:asm.v1')
        $ns.AddNamespace('t', 'urn:schemas-microsoft-com:asm.v3')
        $query = '/a:assembly/t:trustInfo/t:security/t:requestedPrivileges/t:requestedExecutionLevel'
        $levels = $xml.SelectNodes($query, $ns)
        if ($levels.Count -ne 1 -or $xml.SelectNodes('//*[local-name()="requestedExecutionLevel"]').Count -ne 1 -or
            $levels[0].GetAttribute('level') -cne 'asInvoker' -or
            $levels[0].GetAttribute('uiAccess') -cne 'false') {
            throw 'Expected exactly one asInvoker execution level with uiAccess="false".'
        }
    }
}

$stream = [IO.File]::OpenRead($path)
try {
    $pe = [PEReader]::new($stream)
    try {
        $headers = $pe.PEHeaders
        $flags = $headers.CoffHeader.Characteristics
        if ($headers.CoffHeader.Machine -ne [Machine]::$machine -or
            -not ($flags -band [Characteristics]::ExecutableImage) -or
            ($flags -band [Characteristics]::Dll) -or $null -eq $headers.PEHeader -or
            $headers.PEHeader.Magic -ne [PEMagic]::PE32Plus -or
            $headers.PEHeader.Subsystem -ne [Subsystem]::WindowsGui -or
            $headers.PEHeader.AddressOfEntryPoint -eq 0) {
            throw "Expected a Windows GUI $machine PE32+ executable with an entry point."
        }
        Assert-Manifest $pe

        $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($path)
        if ($info.ProductName -cne $product -or $info.FileDescription -cne $product) {
            throw "Expected ProductName and FileDescription to identify $product."
        }
        $versions = @($ExpectedVersion, "$ExpectedVersion.0")
        $fileVersion = [version]::new($info.FileMajorPart, $info.FileMinorPart, $info.FileBuildPart, $info.FilePrivatePart)
        $productVersion = [version]::new($info.ProductMajorPart, $info.ProductMinorPart, $info.ProductBuildPart, $info.ProductPrivatePart)
        if ($info.FileVersion -cnotin $versions -or $info.ProductVersion -cnotin $versions -or
            $fileVersion.ToString() -cne "$ExpectedVersion.0" -or
            $productVersion.ToString() -cne "$ExpectedVersion.0") {
            throw "File and product versions must both match $ExpectedVersion."
        }
    } finally {
        $pe.Dispose()
    }
} finally {
    $stream.Dispose()
}
Write-Output "PASS $asset ($product $ExpectedVersion, $machine GUI, asInvoker). Portable metadata only."
