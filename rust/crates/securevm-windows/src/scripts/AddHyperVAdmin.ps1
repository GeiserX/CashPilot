$added = $false
if ((Get-GroupSids 'S-1-5-32-578') -notcontains $in.sid) { Add-LocalGroupMember -SID 'S-1-5-32-578' -Member $in.sid; $added = $true }
Write-Doc ([ordered]@{ added = $added })
