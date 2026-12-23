$vm = @(Find-OurVM $in.vm)
if ($vm.Count -ne 1) { throw 'VM not found.' }
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class CpdPdh {
  [DllImport("pdh.dll")] static extern uint PdhOpenQueryW(IntPtr source, IntPtr data, out IntPtr q);
  [DllImport("pdh.dll", CharSet=CharSet.Unicode)] static extern uint PdhAddEnglishCounterW(IntPtr q, string path, IntPtr data, out IntPtr c);
  [DllImport("pdh.dll")] static extern uint PdhCollectQueryData(IntPtr q);
  [DllImport("pdh.dll")] static extern uint PdhGetRawCounterArrayW(IntPtr c, ref uint size, ref uint count, IntPtr items);
  [DllImport("pdh.dll")] static extern uint PdhCloseQuery(IntPtr q);
  public static Dictionary<string,long> Read(string direction) {
    var values = new Dictionary<string,long>(StringComparer.OrdinalIgnoreCase);
    IntPtr q,c;
    if (IntPtr.Size != 8 || PdhOpenQueryW(IntPtr.Zero,IntPtr.Zero,out q)!=0) throw new Exception("PDH query");
    try {
      string path = @"\Hyper-V Virtual Network Adapter Drop Reasons(*)\" + direction + " FailedSecurityPolicy";
      if (PdhAddEnglishCounterW(q,path,IntPtr.Zero,out c)!=0 || PdhCollectQueryData(q)!=0) throw new Exception("PDH counter");
      uint bytes=0, count=0;
      if (PdhGetRawCounterArrayW(c,ref bytes,ref count,IntPtr.Zero)!=0x800007D2 || bytes>16777216) throw new Exception("PDH size");
      var mem=Marshal.AllocHGlobal((int)bytes);
      try {
        if (PdhGetRawCounterArrayW(c,ref bytes,ref count,mem)!=0 || count>bytes/48) throw new Exception("PDH read");
        for (int i=0;i<count;i++) {
          int status=Marshal.ReadInt32(mem,i*48+8);
          if (status==0 || status==1) values.Add(Marshal.PtrToStringUni(Marshal.ReadIntPtr(mem,i*48)),Marshal.ReadInt64(mem,i*48+24));
        }
      } finally { Marshal.FreeHGlobal(mem); }
    } finally { PdhCloseQuery(q); }
    return values;
  }
}
'@
$outgoing = [CpdPdh]::Read('Outgoing')
$incoming = [CpdPdh]::Read('Incoming')
$instances = @(foreach ($key in $outgoing.Keys) {
  if ($incoming.ContainsKey($key)) { @{name=$key; out=$outgoing[$key]; in=$incoming[$key]} }
})
Write-Doc @{ vmName=$vm[0].Name; source='pdh'; instances=$instances }
