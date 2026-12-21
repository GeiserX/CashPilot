$ips = @()
foreach ($url in @('https://api.ipify.org','https://ipv4.icanhazip.com')) {
  try {
    $req = [Net.HttpWebRequest]::Create($url)
    $req.Proxy = $null
    $req.AllowAutoRedirect = $false
    $req.Timeout = 5000
    $req.ReadWriteTimeout = 5000
    $response = $req.GetResponse()
    try {
      if ([int]$response.StatusCode -eq 200) {
        $reader = New-Object IO.StreamReader($response.GetResponseStream())
        $buffer = New-Object char[] 65
        $count = $reader.ReadBlock($buffer,0,65)
        if ($count -gt 0 -and $count -le 64) { $ips += [string]::new($buffer,0,$count).Trim() }
      }
    } finally { $response.Dispose() }
  } catch {}
}
Write-Doc @($ips)
