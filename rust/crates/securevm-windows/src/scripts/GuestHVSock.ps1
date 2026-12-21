param([string]$json)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$a = $json | ConvertFrom-Json
Add-Type -TypeDefinition @'
using System; using System.Net; using System.Net.Sockets; using System.Text;
public class CpdHvEP : EndPoint {
  public Guid VmId, ServiceId;
  public CpdHvEP(Guid vm, Guid svc) { VmId = vm; ServiceId = svc; }
  public override AddressFamily AddressFamily { get { return (AddressFamily)34; } }
  public override SocketAddress Serialize() {
    var sa = new SocketAddress((AddressFamily)34, 36);
    byte[] v = VmId.ToByteArray(), s = ServiceId.ToByteArray();
    for (int i = 0; i < 16; i++) { sa[4 + i] = v[i]; sa[20 + i] = s[i]; }
    return sa; }
  public override EndPoint Create(SocketAddress sa) { return this; }
}
public static class CpdHv {
  public static string Try(Guid svc, string token) {
    Socket s = null;
    try {
      s = new Socket((AddressFamily)34, SocketType.Stream, (ProtocolType)1);
      var ar = s.BeginConnect(new CpdHvEP(new Guid("a42e7cda-d03f-480c-9cc2-a4de20abb878"), svc), null, null);
      if (!ar.AsyncWaitHandle.WaitOne(3000)) { return "timeout"; }
      try { s.EndConnect(ar); }
      catch (SocketException e) {
        if (e.SocketErrorCode == SocketError.ConnectionRefused) { return "refused"; }
        throw;
      }
      s.Send(Encoding.ASCII.GetBytes(token));
      return "connected";
    } catch (SocketException e) { return "socket-error:" + e.ErrorCode; }
    finally { if (s != null) { try { s.Close(); } catch { } } }
  }
}
'@
$r = [CpdHv]::Try([Guid]$a.service, [string]$a.token)
ConvertTo-Json -Compress -InputObject ([ordered]@{ connected = ($r -eq 'connected'); result = $r })
