$pw = ConvertTo-SecureString ([string]$in.password) -AsPlainText -Force
$cred = New-Object Management.Automation.PSCredential ([string]$in.user, $pw)
$null = Get-OwnedVM $in.vm $in.owner
$out = Invoke-Command -VMId $in.vm -Credential $cred -ErrorAction Stop -FilePath $env:CPD_HV_GUEST_FILE -ArgumentList ([string]$in.arg)
Write-Doc ([ordered]@{ out = (@($out) -join "`n") })
