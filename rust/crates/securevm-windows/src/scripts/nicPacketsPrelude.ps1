function Get-NICPackets {
  $o = @{}
  foreach ($a in @(Get-NetAdapter -IncludeHidden -ErrorAction SilentlyContinue)) {
    $s = Get-NetAdapterStatistics -Name $a.Name -IncludeHidden -ErrorAction SilentlyContinue
    if ($s) {
      $o[[string]$a.ifIndex] = [uint64]$s.ReceivedUnicastPackets + [uint64]$s.ReceivedMulticastPackets + [uint64]$s.ReceivedBroadcastPackets +
        [uint64]$s.SentUnicastPackets + [uint64]$s.SentMulticastPackets + [uint64]$s.SentBroadcastPackets
    }
  }
  $o
}
