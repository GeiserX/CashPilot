$service = [guid]$in.service
$key = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices\' + $service.ToString().ToUpperInvariant()
function Remove-TestKey {
  $element = (Get-Item -LiteralPath $key).GetValue('ElementName')
  # A run that was stopped can leave its key before the key has a name.
  if ($element -cne $in.element -and -not ($in.remove -and $null -eq $element)) { throw 'The proof registration changed.' }
  Remove-Item -LiteralPath $key -ErrorAction Stop
}
if ($in.remove) {
  if (Test-Path -LiteralPath $key) { Remove-TestKey }
  Write-Doc @{ ok = $true }
  exit 0
}
# Keep the same host listener open across registration and withdrawal.
Add-Type -TypeDefinition @'
using System;
using System.Net;
using System.Net.Sockets;
public class ProofEndpoint : EndPoint {
  readonly Guid service;
  public ProofEndpoint(Guid id) { service=id; }
  public override AddressFamily AddressFamily { get { return (AddressFamily)34; } }
  public override SocketAddress Serialize() {
    var address = new SocketAddress(AddressFamily,36);
    var bytes = service.ToByteArray();
    for(int i=0;i<16;i++) address[20+i]=bytes[i];
    return address;
  }
  public override EndPoint Create(SocketAddress address) { return this; }
}
'@
$cred = New-Object Management.Automation.PSCredential ('cpadmin',(ConvertTo-SecureString $in.password -AsPlainText -Force))
function Send-TestToken($id,$token) {
  $null = Get-OwnedVM $in.vm $in.owner
  $arg = ConvertTo-Json -Compress -InputObject @{service=([guid]$id).ToString(); token=$token}
  $raw = Invoke-Command -VMId $in.vm -Credential $cred -ErrorAction Stop -FilePath $env:CPD_HV_GUEST_FILE -ArgumentList $arg
  $result = $raw | ConvertFrom-Json
  if ($result.connected -and $result.result -eq 'connected') { return $true }
  if (-not $result.connected -and $result.result -eq 'refused') { return $false }
  throw 'Guest did not return a connection or explicit refusal.'
}
$listener = New-Object Net.Sockets.Socket ([Net.Sockets.AddressFamily]34,[Net.Sockets.SocketType]::Stream,[Net.Sockets.ProtocolType]1)
$made = $false
try {
  New-Item -Path $key -ErrorAction Stop | Out-Null
  $made = $true
  Set-ItemProperty -LiteralPath $key -Name ElementName -Value $in.element
  $listener.Bind((New-Object ProofEndpoint($service)))
  $listener.Listen(4)
  $heard = $false
  for ($i=0;$i -lt 5;$i++) {
    if (Send-TestToken $service $in.token) { break }
    Start-Sleep -Seconds 2
  }
  if ($listener.Poll(5000000,[Net.Sockets.SelectMode]::SelectRead)) {
    $peer = $listener.Accept()
    try {
      $peer.ReceiveTimeout = 1000
      $buf = New-Object byte[] 64
      $n = $peer.Receive($buf)
      $heard = [Text.Encoding]::ASCII.GetString($buf,0,$n) -ceq $in.token
    } finally { $peer.Dispose() }
  }
  Remove-TestKey
  $made = $false
  Start-Sleep -Seconds 10
  $arrived = @()
  foreach ($id in (@($in.baseline) + @($service))) {
    if (Send-TestToken $id ([guid]::NewGuid().ToString('N'))) { $arrived += 'hvsock:' + $id }
  }
  if ($listener.Poll(200000,[Net.Sockets.SelectMode]::SelectRead)) { $arrived += 'hvsock listener:connected' }
  Write-Doc @{heard=$heard; arrived=$arrived}
} finally {
  $listener.Dispose()
  if ($made) { Remove-TestKey }
}
