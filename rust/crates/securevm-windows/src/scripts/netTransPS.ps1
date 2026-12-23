function Get-NetTransComponents {
  @(Get-ChildItem -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\Network\{4D36E975-E325-11CE-BFC1-08002BE10318}' -ErrorAction Stop |
    ForEach-Object { [string]$_.GetValue('ComponentId') } | Where-Object { $_ })
}
