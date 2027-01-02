#requires -Version 7.0
<#
.SYNOPSIS
Asks WebView2 on a port of this computer what its page shows, and requires the first
page of a new folder, drawn after an answer of Rust, and the colour of the style sheet.

open.ps1 gives that port to the one application it starts. The application itself has no
switch for it. A window without its page is empty. Without its style sheet the page has
another background, and its text can still be read.
#>
param(
    [Parameter(Mandatory)] [int] $Port
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$styles = Join-Path $PSScriptRoot '../../../apps/desktop/frontend/src/style.css'
if ((Get-Content -Raw $styles) -cnotmatch '--bg-primary: *#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2});') { throw 'the style sheet names no background' }
$colour = 'rgb({0}, {1}, {2})' -f (1..3 | ForEach-Object { [Convert]::ToInt32($Matches[$_], 16) })

# What the page shows now: its address, heading, text and background.
function Read-Page {
    $limit = [Threading.CancellationTokenSource]::new(10000)
    $web = [Net.Http.HttpClient]::new()
    $socket = [Net.WebSockets.ClientWebSocket]::new()
    try {
        $pages = @($web.GetStringAsync("http://127.0.0.1:$Port/json/list", $limit.Token).GetAwaiter().GetResult() | ConvertFrom-Json)
        $page = $pages | Where-Object { $_.type -eq 'page' -and $_.url -cmatch '^https?://tauri\.localhost[:/]' } | Select-Object -First 1
        if (-not $page) { throw "WebView2 has no page of the application: $($pages.url -join ', ')" }
        $null = $socket.ConnectAsync($page.webSocketDebuggerUrl, $limit.Token).GetAwaiter().GetResult()
        $read = 'JSON.stringify({ heading: document.querySelector("main h1")?.textContent ?? "", text: document.body.innerText, colour: getComputedStyle(document.body).backgroundColor })'
        $ask = @{ id = 1; method = 'Runtime.evaluate'; params = @{ expression = $read; returnByValue = $true } } | ConvertTo-Json -Depth 5 -Compress
        $null = $socket.SendAsync([ArraySegment[byte]]::new([Text.Encoding]::UTF8.GetBytes($ask)), [Net.WebSockets.WebSocketMessageType]::Text, $true, $limit.Token).GetAwaiter().GetResult()
        $answer = [IO.MemoryStream]::new()
        $buffer = [byte[]]::new(65536)
        do {
            $part = $socket.ReceiveAsync([ArraySegment[byte]]::new($buffer), $limit.Token).GetAwaiter().GetResult()
            $answer.Write($buffer, 0, $part.Count)
        } until ($part.EndOfMessage)
        ([Text.Encoding]::UTF8.GetString($answer.ToArray()) | ConvertFrom-Json).result.result.value | ConvertFrom-Json
    } finally {
        $socket.Dispose()
        $web.Dispose()
        $limit.Dispose()
    }
}

$words = 'Get started'
for ($try = 1; ; $try++) {
    try {
        $shown = Read-Page
        $text = $shown.text -replace '\s+', ' '
        if ($shown.heading -cne 'Welcome to CashPilot Club') { throw "the page has the heading '$($shown.heading)', not 'Welcome to CashPilot Club'. It shows: $($text.Substring(0, [Math]::Min(600, $text.Length)))" }
        if (-not $text.Contains($words)) { throw "the page does not show '$words'. It shows: $($text.Substring(0, [Math]::Min(600, $text.Length)))" }
        if ($shown.colour -cne $colour) { throw "the page has the colour $($shown.colour), not $colour" }
        break
    } catch {
        if ($try -ge 10) { throw }
        Start-Sleep -Seconds 1
    }
}
Write-Output "the first page with an answer of Rust, colour $colour"
