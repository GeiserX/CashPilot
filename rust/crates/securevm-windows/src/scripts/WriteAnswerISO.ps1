if (-not ('CpdIso' -as [type])) { Add-Type -TypeDefinition @'
using System; using System.IO; using System.Runtime.InteropServices; using System.Runtime.InteropServices.ComTypes;
public static class CpdIso { public static void Write(object stream, string path) {
  IStream s = (IStream)stream; using (var f = new FileStream(path, FileMode.CreateNew, FileAccess.Write)) { byte[] buf = new byte[65536]; IntPtr p = Marshal.AllocHGlobal(4);
  try { while (true) { s.Read(buf, buf.Length, p); int n = Marshal.ReadInt32(p); if (n <= 0) break; f.Write(buf, 0, n); } } finally { Marshal.FreeHGlobal(p); } } } }
'@ }
$root = [IO.Path]::GetDirectoryName($in.path)
$lease = Open-CPDDirectory $root $false 'cashpilot-data'
try {
  $j = Open-CPDFileJournal $root
  $stageRel = '.answer-stage.' + [guid]::NewGuid().ToString('N')
  $stage = Join-Path $root $stageRel
  Write-CPDFileRecord $j $stageRel ''
  $stageLease = Open-CPDDirectory $stage $true 'cashpilot-answer'
  $stageID = $stageLease.Id
  $markerID = [CpdDirectory]::FileID((Join-Path $stage '.cashpilot-directory'))
  $answerRel = Join-Path $stageRel 'autounattend.xml'
  $answerID = $null
  try {
    Write-CPDFileRecord $j $stageRel $stageID
    Write-CPDFileRecord $j (Join-Path $stageRel '.cashpilot-directory') $markerID
    $answerID = Write-CPDNewFile $j $answerRel ([Convert]::FromBase64String($in.xml))
    $fs = New-Object -ComObject IMAPI2FS.MsftFileSystemImage
    $fs.FileSystemsToCreate = 3
    $fs.VolumeName = 'CPDANSWER'
    # AddTree includes every file, so remove the private marker first.
    Remove-CPDFile $j (Join-Path $stageRel '.cashpilot-directory') $markerID
    $fs.Root.AddTree($stage, $false)
    $rel = [IO.Path]::GetFileName($in.path)
    Write-CPDFileRecord $j $rel ''
    [CpdIso]::Write($fs.CreateResultImage().ImageStream, $in.path)
    Write-CPDFileRecord $j $rel ([CpdDirectory]::FileID($in.path))
  } finally {
    Remove-CPDFile $j $answerRel $answerID
    $stageLease.Dispose()
    Remove-CPDFile $j $stageRel $stageID
  }
} finally { $lease.Dispose() }
Write-Doc ([ordered]@{ ok = $true })
