param([string]$json)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$a = $json | ConvertFrom-Json
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public static class CpdLsa {
  [StructLayout(LayoutKind.Sequential)] struct US { public ushort L; public ushort M; public IntPtr B; }
  [StructLayout(LayoutKind.Sequential)] struct OA { public int Length; public IntPtr a; public IntPtr b; public uint c; public IntPtr d; public IntPtr e; }
  [DllImport("advapi32.dll")] static extern uint LsaOpenPolicy(IntPtr s, ref OA o, uint acc, out IntPtr h);
  [DllImport("advapi32.dll")] static extern uint LsaStorePrivateData(IntPtr h, ref US k, ref US v);
  [DllImport("advapi32.dll")] static extern uint LsaClose(IntPtr h);
  static US S(string s) { var u = new US(); u.B = Marshal.StringToHGlobalUni(s); u.L = (ushort)(s.Length * 2); u.M = (ushort)(s.Length * 2 + 2); return u; }
  public static uint Store(string pw) { var o = new OA(); IntPtr h; uint r = LsaOpenPolicy(IntPtr.Zero, ref o, 0x20, out h); if (r != 0) return r; var k = S("DefaultPassword"); var v = S(pw); r = LsaStorePrivateData(h, ref k, ref v); LsaClose(h); return r; }
}
'@
Set-LocalUser -Name 'cpadmin' -Password (ConvertTo-SecureString $a.admin -AsPlainText -Force)
Set-LocalUser -Name 'earner' -Password (ConvertTo-SecureString $a.earner -AsPlainText -Force)
$wl = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
Set-ItemProperty -LiteralPath $wl -Name AutoAdminLogon -Value '1'
Set-ItemProperty -LiteralPath $wl -Name DefaultUserName -Value 'earner'
Remove-ItemProperty -LiteralPath $wl -Name DefaultPassword -ErrorAction SilentlyContinue
$r = [CpdLsa]::Store([string]$a.earner)
if ($r -ne 0) { throw ('LsaStorePrivateData failed: ' + $r) }
$na = @(Get-NetAdapter | Where-Object { $_.MacAddress -eq $a.guestMac })
if ($na.Count -eq 1) {
  Get-NetNeighbor -InterfaceIndex $na[0].ifIndex -IPAddress $a.gateway -ErrorAction SilentlyContinue | Remove-NetNeighbor -Confirm:$false
  New-NetNeighbor -InterfaceIndex $na[0].ifIndex -IPAddress $a.gateway -LinkLayerAddress $a.hostMac -State Permanent | Out-Null
}
$left = @()
foreach ($p in @('C:\Windows\Panther\unattend.xml', 'C:\Windows\Panther\unattend-original.xml', 'C:\Windows\Panther\Unattend\unattend.xml', 'C:\Windows\System32\Sysprep\unattend.xml')) {
  if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue; if (Test-Path -LiteralPath $p) { $left += $p } }
}
ConvertTo-Json -Compress -InputObject ([ordered]@{ ok = $true; pantherLeft = @($left) })
