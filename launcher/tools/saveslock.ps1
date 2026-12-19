<#
.SYNOPSIS
    Checks that the classic launcher (release\vicity.ps1) shares vicity.exe's saves lock: Play and the save imports
    run only while it holds data\<title id>\vicity-saves.lock, and refuse while another program holds it or while a
    change of the saves vicity.exe was cut short in waits to be finished.

.DESCRIPTION
    Start-Game, Import-SaveFrom and the lock's functions are taken out of vicity.ps1 by its parser (the script itself
    is not run) and used on an install made under %TEMP%, with Show-Msg answered here. The other launcher is a second
    PowerShell process holding the lock open as vicity.exe does (no sharing). Exit code 0: every case holds. Windows
    PowerShell 5.1 or PowerShell 7.
#>
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$script = Join-Path $here '..\..\release\vicity.ps1'
$tokens = $null; $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile((Resolve-Path $script), [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw "vicity.ps1 does not parse: $($errors[0].Message)" }
foreach ($name in 'Start-Game', 'Import-SaveFrom', 'Enter-Saves', 'Exit-Saves', 'Enter-SavesLock', 'Exit-SavesLock', 'Test-SavesPending') {
    $f = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }.GetNewClosure(), $true)
    if (-not $f) { throw "vicity.ps1 has no $name" }
    . ([scriptblock]::Create($f.Extent.Text))
}

$failed = 0
function Check($what, $ok) {
    if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:failed++ }
}
$script:said = @()
function Show-Msg($text, $buttons = 'OK', $icon = 'Information') { $script:said += [string]$text; 'OK' }
# Play's own checks (the game folder, a game running) are not what is tested here.
function Test-Ready($s) { $true }
# What Play does under the lock: noted, with whether the lock was held meanwhile (no one else could open it).
$script:started = @()
function Start-GameHeld($s, $hw) {
    $held = $false
    try { [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None').Dispose() } catch { $held = $true }
    $script:started += $held
}

$Root = Join-Path $env:TEMP "vicity-saveslock-ps-$PID"
if (Test-Path -LiteralPath $Root) { Remove-Item -LiteralPath $Root -Recurse -Force }
$TitleId = '7952987A'
$data = Join-Path $Root "data\$TitleId"
$lockPath = Join-Path $data 'vicity-saves.lock'
$slot = Join-Path $data 'saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SARC0001~mine'
New-Item -ItemType Directory -Force $slot | Out-Null
[IO.File]::WriteAllText((Join-Path $slot '0'), 'my story')
$saveDir = Join-Path $Root 'mine'
New-Item -ItemType Directory -Force (Join-Path $saveDir 'SARC0002~x') | Out-Null
[IO.File]::WriteAllText((Join-Path $saveDir 'SARC0002~x\0'), 'theirs')

# Another program (vicity.exe) holding the lock: a second process, until $release appears.
$release = Join-Path $Root 'release'
$ready = Join-Path $Root 'ready'
function Start-Holder {
    Remove-Item -LiteralPath $ready, $release -Force -ErrorAction SilentlyContinue
    $cmd = "`$f = [IO.File]::Open('$lockPath', 'OpenOrCreate', 'ReadWrite', 'None'); [IO.File]::WriteAllText('$ready', 'x'); " +
        "`$t = 0; while (-not (Test-Path -LiteralPath '$release') -and `$t -lt 600) { Start-Sleep -Milliseconds 100; `$t++ }; `$f.Dispose()"
    $p = Start-Process -FilePath (Get-Process -Id $PID).Path -ArgumentList '-NoProfile', '-Command', $cmd -PassThru -WindowStyle Hidden
    $t = 0
    while (-not (Test-Path -LiteralPath $ready) -and $t -lt 300) { Start-Sleep -Milliseconds 100; $t++ }
    if (-not (Test-Path -LiteralPath $ready)) { throw 'the holder did not start' }
    $p
}
function Stop-Holder($p) {
    [IO.File]::WriteAllText($release, 'x')
    $p.WaitForExit(30000) | Out-Null
}
function Get-Story { [IO.File]::ReadAllText((Join-Path $slot '0')) }
# A game running, as Import-SaveFrom asks for it (no game is ever started here).
$script:gameUp = $false
function Get-Process {
    param([Parameter(Position = 0)]$Name, $Id)
    if ($script:gameUp -and $Name) { return [pscustomobject]@{ Name = 'vicity-engine' } }
    Microsoft.PowerShell.Management\Get-Process @PSBoundParameters
}

try {
    # Free: Play runs with the lock held, and lets it go after.
    $script:said = @(); $script:started = @()
    Start-Game @{} @{}
    Check 'free: Play started' ($script:started.Count -eq 1)
    Check 'free: the lock was held while it started' ($script:started[0] -eq $true)
    Check 'free: nothing said' ($script:said.Count -eq 0)
    Check 'free: the lock is let go' (-not $script:SavesLock -and -not (Test-Path -LiteralPath $lockPath))

    # vicity.exe holds it (another process): no Play, no import, and why is said.
    $h = Start-Holder
    try {
        $script:said = @(); $script:started = @()
        Start-Game @{} @{}
        Check 'held elsewhere: Play refused' ($script:started.Count -eq 0)
        Check 'held elsewhere: says vicity.exe uses the saves' ($script:said.Count -eq 1 -and $script:said[0] -match 'vicity\.exe is using the saves')
        $script:said = @()
        Import-SaveFrom $saveDir $false
        Check 'held elsewhere: import refused' ($script:said.Count -eq 1 -and $script:said[0] -match 'vicity\.exe is using the saves')
        Check 'held elsewhere: the saves are as they were' ((Get-Story) -eq 'my story' -and -not (Test-Path -LiteralPath (Join-Path $data 'saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SARC0002~x')))
        Check 'held elsewhere: nothing moved to a backup' (-not @(Get-ChildItem -LiteralPath (Join-Path $Root 'data') -Directory -Filter 'save-backup-*').Count)
    } finally { Stop-Holder $h }

    # A change vicity.exe was cut short in waits (each of its signs): no Play, and the lock is let go again.
    foreach ($sign in 'vicity-swap.json', 'saves.vicity-old', 'storage.vicity-new', 'saves.vicity-undone') {
        $p = Join-Path $data $sign
        if ($sign -like '*.json') { [IO.File]::WriteAllText($p, '{}') } else { New-Item -ItemType Directory -Force $p | Out-Null }
        $script:said = @(); $script:started = @()
        Start-Game @{} @{}
        Check "$($sign): Play refused" ($script:started.Count -eq 0)
        Check "$($sign): says to let vicity.exe finish it" ($script:said.Count -eq 1 -and $script:said[0] -match 'Start vicity\.exe and open Saves once')
        Check "$($sign): the lock is let go" (-not $script:SavesLock -and -not (Test-Path -LiteralPath $lockPath))
        Remove-Item -LiteralPath $p -Recurse -Force
    }

    # The game running (started by vicity.exe, which let the lock go): no import, and why is said.
    $script:said = @(); $script:gameUp = $true
    try { Import-SaveFrom $saveDir $false } finally { $script:gameUp = $false }
    Check 'game running: import refused' ($script:said.Count -eq 1 -and $script:said[0] -match 'Close the game first')
    Check 'game running: the saves are as they were' ((Get-Story) -eq 'my story' -and -not @(Get-ChildItem -LiteralPath (Join-Path $Root 'data') -Directory -Filter 'save-backup-*').Count)
    Check 'game running: the lock is let go' (-not $script:SavesLock -and -not (Test-Path -LiteralPath $lockPath))

    # An import under Play's lock (its bundled save) leaves the lock to Play.
    $script:said = @()
    Check 'under Play: taken' (Enter-Saves)
    Import-SaveFrom $saveDir $true
    Check 'under Play: still held after the import' ($script:SavesLock -and $(try { [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None').Dispose(); $false } catch { $true }))
    Exit-Saves

    # Play holding it: another program cannot take it meanwhile (vicity.exe's apply, Tune, the Benchmark).
    $script:said = @()
    Check 'held here: taken' (Enter-Saves)
    $other = $null
    try { $other = [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None') } catch { }
    Check 'held here: no one else opens it' (-not $other)
    if ($other) { $other.Dispose() }
    Exit-Saves
    Check 'held here: let go' (-not (Test-Path -LiteralPath $lockPath))
} finally {
    if ($script:SavesLock) { Exit-Saves }
    Remove-Item -LiteralPath $Root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($failed) { Write-Host "$failed failed"; exit 1 }
Write-Host 'all ok'
