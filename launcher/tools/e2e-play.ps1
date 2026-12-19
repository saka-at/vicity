# End-to-end check of Play: the classic launcher (vicity.ps1 -NoGui) and this launcher (vicity.exe --play) start the
# same test install, whose bin\vicity-engine.exe is a stub that writes the arguments and VICITY_ environment it was started with.
# Per settings case, both runs' stub output, the game settings file, OptiScaler's ini and the files put in bin\, data\
# and mods\ are compared.
#   powershell -File launcher\tools\e2e-play.ps1 -Stub <stub.exe> -Vicity <vicity.exe> -GameDir <game folder>
#     [-Install <a real install, read only: its optiscaler\, saves\*.zip, vise-scripts\>] [-WithDownloads]
param([Parameter(Mandatory)] $Stub, [Parameter(Mandatory)] $Vicity, [Parameter(Mandatory)] $GameDir, [switch]$WithDownloads, $Install)
$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path $PSScriptRoot)
$root = Join-Path $env:TEMP 'vicity-e2e'
$cache = Join-Path $env:TEMP 'vicity-e2e-cache'
if (Test-Path $root) { Remove-Item $root -Recurse -Force }
New-Item -ItemType Directory -Force (Join-Path $root 'bin'), $cache | Out-Null
Copy-Item (Join-Path $repo 'release\vicity.ps1') $root
Copy-Item (Join-Path $repo 'release\version.txt') $root -ErrorAction SilentlyContinue
if (-not (Test-Path (Join-Path $root 'version.txt'))) { Set-Content (Join-Path $root 'version.txt') '2026.12.09.2' }
Copy-Item $Stub (Join-Path $root 'bin\vicity-engine.exe')
# The classic launcher leaves the saves to vicity.exe beside it (--saves-play: the rolling backup, the bundled save).
Copy-Item $Vicity (Join-Path $root 'vicity.exe')
if ($Install) {
    Copy-Item (Join-Path $Install 'optiscaler') $root -Recurse
    New-Item -ItemType Directory -Force (Join-Path $root 'saves') | Out-Null
    Copy-Item (Join-Path $Install 'saves\*.zip') (Join-Path $root 'saves')
    Copy-Item (Join-Path $Install 'vise-scripts') $root -Recurse
}

$cases = @(
    @{},
    @{ Profile = 'Low end'; FrameGen = 'FSR 2x'; AntiLag = 'On'; Window = 'Windowed' },
    @{ Profile = 'Ultra'; Upscaler = 'Off'; FrameGen = 'XeSS 3x'; Controls = 'Mouse and keyboard'; Intro = 'Play' },
    @{ Profile = 'High end'; Resolution = 'Monitor'; Theme = 'Gold'; Extra = 'VICITY_FOO=1;VICITY_CARD_BUDGET_MB=7000'; StreamBudget = '4000 MB'; D_lod_scale = '0.75' },
    @{ Console = 'Series S'; CrashFix = 'On (all AMD cards)'; Hdr = 'On'; FsrVersion = '3.1 (FSR 3)'; D_texture_detail = ([char]0x2605 + ' full') },
    @{ Ultrawide = '3440x1440 (21:9)'; Mods = 'Off'; Ultimate = 'Off' }
)
if ($WithDownloads) { $cases += @(@{ ModMenu = 'On' }, @{ Upscaler = 'XeSS' }, @{ Multiplayer = 'On' }) }
if ($Install) { $cases += @(@{ FrameGen = 'XeSS 3x (OptiScaler)' }, @{ FrameGen = 'ANR 2x (OptiScaler)'; FsrVersion = '3.1 (FSR 3)' }) }

# Between runs: logs, data and mods go; bin\ back to the stub and the downloads (xess, dlss, OptiScaler\custom).
function Reset-Run {
    foreach ($d in 'logs', 'data', 'mods') { $p = Join-Path $root $d; if (Test-Path $p) { Remove-Item $p -Recurse -Force } }
    Get-ChildItem (Join-Path $root 'bin') | Where-Object { $_.Name -notin 'vicity-engine.exe', 'xess', 'dlss', 'OptiScaler' } | Remove-Item -Recurse -Force
    foreach ($f in 'plugins', 'libxess_fg.dll', 'libxell.dll') {
        $p = Join-Path (Join-Path $root 'bin\OptiScaler') $f
        if (Test-Path $p) { Remove-Item $p -Recurse -Force }
    }
}
# The files under a folder with their sizes (backups and logs left out: their names carry the time).
function Get-Tree($dir) {
    if (-not (Test-Path $dir)) { return @() }
    $full = (Resolve-Path $dir).Path
    @(Get-ChildItem $dir -Recurse -File | Where-Object { $_.FullName -notmatch 'auto-backups|save-backup-|\\backups\\' -and $_.Name -notin 'settings.ini', 'launcher-wrote.ini' } |
        ForEach-Object { "file $($_.FullName.Substring($full.Length)) $($_.Length)" })
}
function Read-Run {
    $log = Get-ChildItem (Join-Path $root 'logs') -Filter 'run-*.log' -ErrorAction SilentlyContinue | Sort-Object LastWriteTime | Select-Object -Last 1
    $out = if ($log) { @(Get-Content $log.FullName) } else { @('<no run>') }
    $ini = Get-ChildItem (Join-Path $root 'data') -Recurse -Filter 'settings.ini' -ErrorAction SilentlyContinue | Select-Object -First 1
    $game = if ($ini) { @(Get-Content $ini.FullName) } else { @() }
    $opti = Join-Path $root 'bin\OptiScaler.ini'
    $optiText = if (Test-Path $opti) { @(Get-Content $opti) } else { @() }
    @($out) + @('--- settings.ini') + $game + @('--- OptiScaler.ini') + $optiText +
        (Get-Tree (Join-Path $root 'bin')) + (Get-Tree (Join-Path $root 'data')) + (Get-Tree (Join-Path $root 'mods'))
}

$bad = 0; $i = 0
foreach ($c in $cases) {
    $i++
    $ini = [ordered]@{ GameDir = $GameDir; CacheDir = $cache; SmoothOnce = '4'; ModMenu = 'Off' }
    foreach ($k in $c.Keys) { $ini[$k] = $c[$k] }
    $text = ($ini.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" })
    Reset-Run
    $text | Set-Content (Join-Path $root 'vicity.ini') -Encoding UTF8
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'vicity.ps1') -NoGui | Out-Null
    Start-Sleep -Milliseconds 800
    $ps = Read-Run
    Reset-Run
    $text | Set-Content (Join-Path $root 'vicity.ini') -Encoding UTF8
    $env:VICITY_ROOT = $root
    $vlog = Join-Path $env:TEMP "vicity-e2e-play-$i.txt"
    Start-Process $Vicity -ArgumentList '--play' -Wait -NoNewWindow -RedirectStandardError $vlog -RedirectStandardOutput "$vlog.out"
    Remove-Item env:VICITY_ROOT
    Start-Sleep -Milliseconds 800
    $rs = Read-Run
    $diff = Compare-Object $ps $rs
    if ($diff) {
        $bad++
        "case $i ($(($c.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join '; ')): DIFFERS"
        $diff | ForEach-Object { "  $($_.SideIndicator) $($_.InputObject)" }
    } else { "case ${i}: same ($($ps.Count) lines)" }
}
if ($bad) { "$bad of $($cases.Count) cases differ" } else { "all $($cases.Count) cases match" }
