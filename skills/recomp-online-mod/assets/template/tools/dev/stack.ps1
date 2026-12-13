<#
The local stack for the two-instance test, on this PC only: an Identity Provider, Beholder and the __NAME__ server.

    tools/dev/stack.ps1 -Beholder <beholder checkout> [-NoBuild]
    tools/dev/stack.ps1 -Stop

Needs the hosts entry "127.0.0.1 infinity.test": Beholder lists only DNS names or public addresses, and the mod core
counts *.test as local, so it accepts plain http:// there.

    Identity Provider  127.0.0.1:7999   players reach it as http://infinity.test:7999
    Beholder           127.0.0.1:7100   the mod's directory: __ENV___DIRECTORY=http://127.0.0.1:7100
    __NAME__ seat      127.0.0.1:7000   its endpoint: http://infinity.test:7000 (lobby 8905/8906, UDP 3478/8907/10025)

Everything lives in scratch/dev/. -Stop ends exactly the processes this script started (scratch/dev/pids.txt).
#>
param(
    [string]$Beholder = "",
    [switch]$NoBuild,
    [switch]$Stop
)
$ErrorActionPreference = "Stop"
$Root = (Resolve-Path "$PSScriptRoot/../..").Path
$Dev = Join-Path $Root "scratch/dev"
$Pids = Join-Path $Dev "pids.txt"
$GameId = "__GAME_ID__"

if ($Stop) {
    if (Test-Path $Pids) {
        foreach ($p in Get-Content $Pids) {
            try { Stop-Process -Id ([int]$p) -Force -ErrorAction Stop; "stopped $p" } catch { "gone $p" }
        }
        Remove-Item $Pids
    } else { "nothing started" }
    return
}
if (-not $Beholder) { throw "-Beholder <path to a beholder checkout> is required" }
if (Test-Path $Pids) { throw "a stack is already running (tools/dev/stack.ps1 -Stop first)" }
$resolved = try { [System.Net.Dns]::GetHostAddresses("infinity.test") | Where-Object { $_.ToString() -eq "127.0.0.1" } } catch { $null }
if (-not $resolved) {
    # The services don't need it (Beholder checks the name's form, not where it points); the games do.
    Write-Warning "infinity.test does not resolve to 127.0.0.1: add '127.0.0.1 infinity.test' to the hosts file before starting the games"
}

New-Item -ItemType Directory -Force (Join-Path $Dev "keys"), (Join-Path $Dev "logs") | Out-Null
Push-Location $Dev   # popped at the end, also on failure
trap { Pop-Location; break }
$exe = if ($IsWindows -or $env:OS -eq "Windows_NT") { ".exe" } else { "" }
$Server = Join-Path $Root "rust/target/release/server$exe"
$BeholderExe = Join-Path $Beholder "target/release/beholder$exe"
if (-not $NoBuild) {
    cargo build --release --manifest-path (Join-Path $Root "rust/Cargo.toml"); if ($LASTEXITCODE) { throw "server build" }
    cargo build --release --manifest-path (Join-Path $Beholder "Cargo.toml") -p beholder; if ($LASTEXITCODE) { throw "beholder build" }
}

function Start-Logged($name, $file, $argList, $envVars = @{}) {
    $old = @{}
    foreach ($k in $envVars.Keys) { $old[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $envVars[$k]) }
    try {
        # config files name their paths relative to the current folder
        $p = Start-Process -FilePath $file -ArgumentList $argList -WorkingDirectory (Get-Location).Path -PassThru -NoNewWindow `
            -RedirectStandardOutput (Join-Path $Dev "logs/$name.out.log") -RedirectStandardError (Join-Path $Dev "logs/$name.err.log")
    } finally {
        foreach ($k in $old.Keys) { [Environment]::SetEnvironmentVariable($k, $old[$k]) }
    }
    Add-Content $Pids $p.Id
    "$name started (pid $($p.Id))"
}

# The Identity Provider: its key, its config (with this game in [games]), then the process.
$key = Join-Path $Dev "keys/identity.key"
if (-not (Test-Path $key)) { (& $Server keygen id1)[1] | Set-Content -NoNewline $key }
@"
[identity]
name = "Infinity (dev)"
bind = "127.0.0.1:7999"
public_url = "http://infinity.test:7999"

[token]
kid = "id1"
private_key_file = "keys/identity.key"
ttl_secs = 600

[registry]
file = "identity.db"
reserved_names = []
expire_days = 0

[games]
$GameId = "__NAME__"

[privacy]
enforce = false
"@ | Set-Content (Join-Path $Dev "identity.toml")
Start-Logged "identity" $Server @("identity", "identity.toml")

# Beholder, with Beholder's own games plus this one.
$games = Join-Path $Dev "games.toml"
$base = Get-Content (Join-Path $Beholder "crates/server/games.toml") -Raw
if ($base -notmatch "(?m)^id = `"$GameId`"") {
    $base += @"

[[game]]
id = "$GameId"
title = "__NAME__"
kind = "server"
max_capacity = 100000
[game.meta]
queued = "int"
"@
}
Set-Content $games $base
Start-Logged "beholder" $BeholderExe @() @{ BEHOLDER_BIND = "127.0.0.1:7100"; BEHOLDER_GAMES = $games }

Start-Sleep -Seconds 2
# The game's server. `server host` refuses to list a non-public address, so: `host --init-only` makes the keys, the
# lobby's certificate and server.toml; dev.toml is that file with every listener on 127.0.0.1, the local Beholder,
# and the Identity Provider reached at 127.0.0.1 (internal_url) while players are told infinity.test (url). Then the
# seat server and the lobby run as two processes, which is what `host` runs in one.
$data = Join-Path $Dev "server"
& $Server host --public-ip 127.0.0.1 --name "__NAME__ dev" --seat-bind 127.0.0.1:7000 `
    --identity http://infinity.test:7999 --endpoint http://infinity.test:7000 --data $data --init-only | Out-Null
if ($LASTEXITCODE) { throw "server host --init-only failed" }
$toml = (Get-Content (Join-Path $data "server.toml") -Raw).Replace('"0.0.0.0:', '"127.0.0.1:')
$toml = [regex]::Replace($toml, '(?m)^\[identity\]\s*$', "[identity]`ninternal_url = `"http://127.0.0.1:7999`"")
$toml += "beholder_url = `"http://127.0.0.1:7100`"`n"   # [announce] is the file's last table
Set-Content (Join-Path $data "dev.toml") $toml
Push-Location $data
try {
    Start-Logged "seat" $Server @("seat", "dev.toml")
    Start-Logged "lobby" $Server @("lobby", "dev.toml")
} finally { Pop-Location }

Start-Sleep -Seconds 6
try {
    $list = Invoke-RestMethod "http://127.0.0.1:7100/v2/$GameId/listings"
    "Beholder lists $(@($list.items).Count) server(s) for ${GameId}:"
    $list.items | ForEach-Object { "  $($_.name)  $($_.endpoint)  identity=$($_.identity)" }
} catch { "Beholder listing failed: $_ (read scratch/dev/logs/seat.*.log and beholder.*.log)" }
"Stop with: tools/dev/stack.ps1 -Stop"
Pop-Location
