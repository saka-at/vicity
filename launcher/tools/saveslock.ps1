<#
.SYNOPSIS
    Checks that the classic launcher (release\vicity.ps1) shares vicity.exe's saves lock: Play starts the game only
    while it holds data\<title id>\vicity-saves.lock, and refuses while another program holds it or while a change
    of the saves cut short waits to be finished. The save imports leave the lock to vicity.exe, which takes it itself
    (r4 of #142), and letting the lock go leaves its file in place.

.DESCRIPTION
    Start-Game, Import-SaveFrom and the lock's functions are taken out of vicity.ps1 by its parser (the script itself
    is not run) and used on an install made under %TEMP%, with Show-Msg and vicity.exe's command line (Invoke-SavesCli)
    answered here. The other launcher is a second PowerShell process holding the lock open as vicity.exe does (no
    sharing). Exit code 0: every case holds. Windows PowerShell 5.1 or PowerShell 7.
#>
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$script = Join-Path $here '..\..\release\vicity.ps1'
$tokens = $null; $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile((Resolve-Path $script), [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw "vicity.ps1 does not parse: $($errors[0].Message)" }
foreach ($name in 'Start-Game', 'Import-SaveFrom', 'Enter-Saves', 'Exit-Saves', 'Enter-SavesLock', 'Exit-SavesLock', 'Test-SavesPending', 'Get-SavesCliError', 'Show-PlayNote', 'TL') {
    $f = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }.GetNewClosure(), $true)
    if (-not $f) { throw "vicity.ps1 has no $name" }
    . ([scriptblock]::Create($f.Extent.Text))
}

$failed = 0
function Check($what, $ok) {
    if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:failed++ }
}
$script:said = @()
function Show-Msg($text, $buttons = 'OK', $icon = 'Information') { $script:said += [string]$text; if ($buttons -eq 'YesNo') { 'Yes' } else { 'OK' } }
# Play's own checks (the game folder, a game running) are not what is tested here.
function Test-Ready($s) { $true }
# What Play does under the lock: noted, with whether the lock was held meanwhile (no one else could open it).
$script:started = @()
function Start-GameHeld($s, $hw) { $script:started += -not (Test-LockFree) }
# Whether the lock is free: no program holds it (its file may be there).
function Test-LockFree { try { [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None').Dispose(); $true } catch { $false } }
# vicity.exe's command line, as vicity.exe answers while another program holds the lock: refused. Each call noted
# with whether the lock was free then (the classic launcher must not hold it around the call).
$script:cli = @(); $script:exeMissing = $false
function Invoke-SavesCli([string[]]$CliArgs) {
    $free = Test-LockFree
    $script:cli += , [pscustomobject]@{ Args = @($CliArgs); LockFree = $free }
    if ($script:exeMissing) { return [pscustomobject]@{ Exit = -1; Json = $null; Missing = $true; TimedOut = $false } }
    if (-not $free) { return [pscustomobject]@{ Exit = 1; Json = [pscustomobject]@{ ok = $false; error = 'vicity.exe: the saves are in use by another program.' }; Missing = $false; TimedOut = $false } }
    switch ($CliArgs[0]) {
        '--saves-play' { [pscustomobject]@{ Exit = 0; Json = [pscustomobject]@{ ok = $true; warnings = @() }; Missing = $false; TimedOut = $false } }
        '--saves-plan' { [pscustomobject]@{ Exit = 0; Json = [pscustomobject]@{ ok = $true; token = 't'; ack = $false; summary = @('x') }; Missing = $false; TimedOut = $false } }
        default { [pscustomobject]@{ Exit = 0; Json = [pscustomobject]@{ ok = $true; message = 'done' }; Missing = $false; TimedOut = $false } }
    }
}
$s = @{ Language = 'English' }
$i18n = @{}
$GateRun = $false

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
    Start-Game $s @{}
    Check 'free: Play started' ($script:started.Count -eq 1)
    Check 'free: the lock was held while it started' ($script:started[0] -eq $true)
    Check 'free: nothing said' ($script:said.Count -eq 0)
    Check 'free: the lock is let go' (-not $script:SavesLock -and (Test-LockFree))
    Check 'free: its file stays (nothing under data\<id> deleted)' (Test-Path -LiteralPath $lockPath)

    # vicity.exe holds it (another process): no Play, no import, and why is said.
    $h = Start-Holder
    try {
        $script:said = @(); $script:started = @()
        Start-Game $s @{}
        Check 'held elsewhere: Play refused (by vicity.exe --saves-play)' ($script:started.Count -eq 0 -and $script:said.Count -eq 1 -and $script:said[0] -match 'in use by another program')
        # Without vicity.exe Play goes as far as the lock, which refuses it.
        $script:said = @(); $script:started = @(); $script:exeMissing = $true
        try { Start-Game $s @{} } finally { $script:exeMissing = $false }
        Check 'held elsewhere, no vicity.exe: Play refused at the lock' ($script:started.Count -eq 0)
        Check 'held elsewhere, no vicity.exe: says vicity.exe uses the saves, and the way out' ($script:said.Count -eq 1 -and $script:said[0] -match 'vicity\.exe is using the saves' -and $script:said[0] -match 'open Saves: it finishes or explains the change')
        $script:said = @(); $script:cli = @()
        Import-SaveFrom $saveDir
        Check 'held elsewhere: the import asks vicity.exe, which refuses' ($script:cli.Count -eq 1 -and $script:said.Count -eq 1 -and $script:said[0] -match 'in use by another program')
        Check 'held elsewhere: the saves are as they were' ((Get-Story) -eq 'my story' -and -not (Test-Path -LiteralPath (Join-Path $data 'saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SARC0002~x')))
        Check 'held elsewhere: nothing moved to a backup' (-not @(Get-ChildItem -LiteralPath (Join-Path $Root 'data') -Directory -Filter 'save-backup-*').Count)
    } finally { Stop-Holder $h }

    # A change cut short waits (each of its signs: a journal not done, an earlier launcher's leftovers): no Play,
    # and the lock is let go again.
    $journal = Join-Path $data 'backups\20261219-101010\vicity-change.json'
    foreach ($sign in 'vicity-swap.json', 'saves.vicity-old', 'storage.vicity-old', 'storage.vicity-new', 'saves.vicity-undone', 'journal staging', 'journal switching', 'journal unreadable') {
        $p = Join-Path $data $sign
        if ($sign -like 'journal *') {
            $p = Split-Path $journal
            New-Item -ItemType Directory -Force $p | Out-Null
            [IO.File]::WriteAllText($journal, $(if ($sign -eq 'journal unreadable') { '{' } else { "{`"version`":2,`"phase`":`"$($sign.Split(' ')[1])`"}" }))
        } elseif ($sign -like '*.json') { [IO.File]::WriteAllText($p, '{}') } else { New-Item -ItemType Directory -Force $p | Out-Null }
        $script:said = @(); $script:started = @()
        Start-Game $s @{}
        Check "$($sign): Play refused" ($script:started.Count -eq 0)
        Check "$($sign): says to let vicity.exe finish or explain it" ($script:said.Count -eq 1 -and $script:said[0] -match 'Start vicity\.exe and open Saves: it finishes or explains the change')
        Check "$($sign): the lock is let go" (-not $script:SavesLock -and (Test-LockFree))
        Remove-Item -LiteralPath $p -Recurse -Force
    }
    # A journal that says done: Play goes on.
    New-Item -ItemType Directory -Force (Split-Path $journal) | Out-Null
    [IO.File]::WriteAllText($journal, '{"version":2,"phase":"done"}')
    $script:said = @(); $script:started = @()
    Start-Game $s @{}
    Check 'journal done: Play started under the lock' ($script:started.Count -eq 1 -and $script:started[0] -and -not $script:said.Count)
    Remove-Item -LiteralPath (Join-Path $data 'backups') -Recurse -Force

    # The game running (started by vicity.exe, which let the lock go): no import, and why is said.
    $script:said = @(); $script:cli = @(); $script:gameUp = $true
    try { Import-SaveFrom $saveDir } finally { $script:gameUp = $false }
    Check 'game running: import refused before vicity.exe' ($script:said.Count -eq 1 -and $script:said[0] -match 'Close the game first' -and -not $script:cli.Count)
    Check 'game running: the saves are as they were' ((Get-Story) -eq 'my story')
    Check 'game running: the lock is free' (-not $script:SavesLock -and (Test-LockFree))

    # Free: the import asks vicity.exe with the lock free (vicity.exe takes it itself), and leaves it free.
    $script:said = @(); $script:cli = @()
    Import-SaveFrom $saveDir
    Check 'import: plan and apply asked of vicity.exe' ($script:cli.Count -eq 2 -and $script:cli[0].Args[0] -eq '--saves-plan' -and $script:cli[1].Args[0] -eq '--saves-apply')
    Check 'import: the lock was free at each call' ($script:cli[0].LockFree -and $script:cli[1].LockFree)
    Check 'import: the lock is free after' (-not $script:SavesLock -and (Test-LockFree))
    Check 'import: the saves untouched by this launcher' ((Get-Story) -eq 'my story')

    # Play asks vicity.exe --saves-play before taking the lock.
    $script:said = @(); $script:cli = @(); $script:started = @()
    Start-Game $s @{}
    Check 'play: --saves-play asked with the lock free, then started under it' ($script:cli.Count -eq 1 -and $script:cli[0].Args[0] -eq '--saves-play' -and $script:cli[0].LockFree -and $script:started[0])

    # Play holding it: another program cannot take it meanwhile (vicity.exe's apply, Tune, the Benchmark).
    $script:said = @()
    Check 'held here: taken' (Enter-Saves)
    $other = $null
    try { $other = [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None') } catch { }
    Check 'held here: no one else opens it' (-not $other)
    if ($other) { $other.Dispose() }
    Exit-Saves
    Check 'held here: let go' (Test-LockFree)
} finally {
    if ($script:SavesLock) { Exit-Saves }
    Remove-Item -LiteralPath $Root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($failed) { Write-Host "$failed failed"; exit 1 }
Write-Host 'all ok'
