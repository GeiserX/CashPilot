if (-not ('CpdJournal' -as [type])) {
  Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using Microsoft.Win32.SafeHandles;

public static class CpdJournal {
  [StructLayout(LayoutKind.Sequential)]
  private struct FileId { public ulong Volume, Low, High; }

  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  private static extern SafeFileHandle CreateFile(string path, uint access, uint share,
    IntPtr security, uint creation, uint flags, IntPtr template);
  [DllImport("kernel32.dll", SetLastError=true)]
  private static extern bool GetFileInformationByHandleEx(SafeFileHandle file, int kind, out FileId id, uint size);
  [DllImport("kernel32.dll", SetLastError=true)]
  private static extern bool ReadFile(SafeFileHandle file, byte[] bytes, int size, out int done, IntPtr overlapped);
  [DllImport("kernel32.dll", SetLastError=true)]
  private static extern bool WriteFile(SafeFileHandle file, byte[] bytes, int size, out int done, IntPtr overlapped);
  [DllImport("kernel32.dll", SetLastError=true)]
  private static extern bool FlushFileBuffers(SafeFileHandle file);

  private static void Check(bool ok) {
    if (!ok) { throw new Win32Exception(Marshal.GetLastWin32Error()); }
  }

  // The identity of the open file itself, as CpdDirectory.FileID gives it for a path.
  public static string Identify(SafeFileHandle handle) {
    FileId id;
    Check(GetFileInformationByHandleEx(handle, 18, out id, 24));
    return id.Volume.ToString("x16") + id.High.ToString("x16") + id.Low.ToString("x16");
  }

  // Adds one line to the journal of the folder with the identity root. The first line
  // names the journal's own identity, which is checked on the file held open here. The
  // handle may only append, so Windows puts the line at the end of the file even when
  // another process has just written there. An empty line only checks the journal.
  public static void Append(string path, string root, byte[] line) {
    SafeFileHandle handle;
    for (int i = 0; ; i++) {
      // GENERIC_READ and FILE_APPEND_DATA; OPEN_REPARSE_POINT; deny delete sharing.
      handle = CreateFile(path, 0x80000004, 3, IntPtr.Zero, 3, 0x200000, IntPtr.Zero);
      if (!handle.IsInvalid) { break; }
      int error = Marshal.GetLastWin32Error();
      handle.Dispose();
      // A sharing violation: another process is putting a shorter journal in its place.
      if (error != 32 || i == 100) { throw new Win32Exception(error); }
      Thread.Sleep(50);
    }
    using (handle) {
      var head = new byte[512];
      int done;
      Check(ReadFile(handle, head, head.Length, out done, IntPtr.Zero));
      string first = done == 0 ? Encoding.UTF8.GetString(line) : Encoding.UTF8.GetString(head, 0, done);
      string want = "{\"root\":\"" + root + "\",\"path\":\".cashpilot-files.jsonl\",\"id\":\"" + Identify(handle) + "\"}";
      if (first.Split('\n')[0].TrimEnd('\r') != want) { throw new IOException("The file journal was not created by this install."); }
      if (line.Length == 0) { return; }
      Check(WriteFile(handle, line, line.Length, out done, IntPtr.Zero));
      if (done != line.Length) { throw new IOException("The file journal line is not complete."); }
      Check(FlushFileBuffers(handle));
    }
  }
}
'@
}
function Write-CPDFileRecord($journal, [string]$path, [string]$id) {
  if ([CpdDirectory]::FileID($journal.Root) -cne $journal.RootId) { throw 'The file journal changed.' }
  $line = [ordered]@{root = $journal.RootId; path = $path; id = $id} | ConvertTo-Json -Compress
  [CpdJournal]::Append($journal.Path, $journal.RootId, [Text.Encoding]::UTF8.GetBytes($line + "`n"))
}

function Open-CPDFileJournal([string]$root) {
  $name = '.cashpilot-files.jsonl'
  $path = Join-Path $root $name
  $journal = @{ Root = $root; RootId = [CpdDirectory]::FileID($root); Path = $path }
  if (-not (Test-Path -LiteralPath $path)) {
    [IO.File]::Open($path, [IO.FileMode]::CreateNew).Dispose()
    Write-CPDFileRecord $journal $name ([CpdDirectory]::FileID($path))
  }
  [CpdJournal]::Append($path, $journal.RootId, [byte[]]@())
  return $journal
}

# Records an object this install made outside its folder, by its exact identity. The
# script that made it calls this first of all, and takes the object back if it fails.
# So Setup and Remove can tell the object apart, whatever fails later.
function Write-CPDMade($journal, [string]$owner, [string]$kind, [string]$id) {
  if (-not $owner -or -not $id) { throw ('The new object did not return its identity: ' + $kind) }
  Write-CPDFileRecord $journal ('made\' + $owner + '\' + $kind) $id
}

function Get-CPDFileID($journal, [string]$rel) {
  $path = Join-Path $journal.Root $rel
  if (-not (Test-Path -LiteralPath $path)) { return $null }
  $id = [CpdDirectory]::FileID($path)
  $found = Get-Content -LiteralPath $journal.Path -Encoding UTF8 | ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.path -ieq $rel -and $_.root -ceq $journal.RootId -and $_.id -ceq $id } | Select-Object -First 1
  if (-not $found) { throw ('The file identity was not recorded: ' + $path) }
  return $id
}

# Makes a file and runs $fill on it. The file has its record before it has content, and
# a file that cannot be completed is deleted.
function New-CPDFile($journal, [string]$rel, [scriptblock]$fill) {
  $newPath = Join-Path $journal.Root $rel
  Write-CPDFileRecord $journal $rel ''
  $newFile = [IO.File]::Open($newPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
  $newId = $null
  try {
    $newId = [CpdJournal]::Identify($newFile.SafeFileHandle)
    Write-CPDFileRecord $journal $rel $newId
    $null = & $fill $newFile
    $newFile.Flush($true)
    $newFile.Dispose()
  } catch {
    $failure = $_
    try { $newFile.Dispose() } catch { }
    try { if ($newId) { $null = [CpdDirectory]::DeleteOwned($newPath, $newId) } } catch { }
    throw $failure
  }
  return $newId
}

function Copy-CPDFile($journal, [string]$rel, [string]$source) {
  $inputFile = [IO.File]::OpenRead($source)
  try { return New-CPDFile $journal $rel { param($out) $inputFile.CopyTo($out) } }
  finally { $inputFile.Dispose() }
}

function Remove-CPDFile($journal, [string]$rel, [string]$id) {
  $path = Join-Path $journal.Root $rel
  if ($id -and (Test-Path -LiteralPath $path)) {
    if ([CpdDirectory]::FileID($journal.Root) -cne $journal.RootId -or -not [CpdDirectory]::DeleteOwned($path, $id)) {
      Write-Output ('left: ' + $path + ' (the file identity changed)')
    }
  }
}

function Write-CPDNewFile($journal, [string]$rel, [byte[]]$bytes) {
  return New-CPDFile $journal $rel { param($out) $out.Write($bytes, 0, $bytes.Length) }
}
