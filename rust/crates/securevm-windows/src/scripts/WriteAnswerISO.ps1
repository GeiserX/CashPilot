if (-not ('CpdIso' -as [type])) { Add-Type -TypeDefinition @'
using System; using System.IO; using System.Runtime.InteropServices; using System.Runtime.InteropServices.ComTypes;
public static class CpdIso { public static void Write(object stream, Stream f) {
  IStream s = (IStream)stream; byte[] buf = new byte[65536]; IntPtr p = Marshal.AllocHGlobal(4);
  try { while (true) { s.Read(buf, buf.Length, p); int n = Marshal.ReadInt32(p); if (n <= 0) break; f.Write(buf, 0, n); } } finally { Marshal.FreeHGlobal(p); } } }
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
  $rel = [IO.Path]::GetFileName($in.path)
  $isoRel = '.answer-iso.' + [guid]::NewGuid().ToString('N') + '.tmp'
  $isoID = $null
  $markerID = $null
  $answerRel = Join-Path $stageRel 'autounattend.xml'
  $answerID = $null
  try {
    Write-CPDFileRecord $j $stageRel $stageID
    $markerID = [CpdDirectory]::FileID((Join-Path $stage '.cashpilot-directory'))
    Write-CPDFileRecord $j (Join-Path $stageRel '.cashpilot-directory') $markerID
    $answerID = Write-CPDNewFile $j $answerRel ([Convert]::FromBase64String($in.xml))
    $fs = New-Object -ComObject IMAPI2FS.MsftFileSystemImage
    $fs.FileSystemsToCreate = 3
    $fs.VolumeName = 'CPDANSWER'
    # AddTree includes every file, so remove the private marker first.
    Remove-CPDFile $j (Join-Path $stageRel '.cashpilot-directory') $markerID
    $fs.Root.AddTree($stage, $false)
    $image = $fs.CreateResultImage().ImageStream
    # Setup reads a file with the final name as a complete one.
    $isoID = New-CPDFile $j $isoRel { param($out) [CpdIso]::Write($image, $out) }
    Write-CPDFileRecord $j $rel $isoID
    [IO.File]::Move((Join-Path $root $isoRel), $in.path)
  } finally {
    Remove-CPDFile $j $isoRel $isoID
    Remove-CPDFile $j $answerRel $answerID
    Remove-CPDFile $j (Join-Path $stageRel '.cashpilot-directory') $markerID
    $stageLease.Dispose()
    Remove-CPDFile $j $stageRel $stageID
  }
} finally { $lease.Dispose() }
Write-Doc ([ordered]@{ ok = $true })
