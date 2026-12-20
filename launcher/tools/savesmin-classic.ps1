<#
.SYNOPSIS
    Runs the classic launcher's (release\vicity.ps1) Tools > Compare Saves without its dialogs, for the end-to-end test:
    the same functions the Tools action runs once the player picked the source and ticked the slots (Get-SavesTarget,
    then Invoke-SavesAddFlow: compare, the confirmation, a new safe backup, the add). An added version is final: there is
    nothing to undo.

.DESCRIPTION
    The functions are taken out of vicity.ps1 by its parser (the script itself is not run). Show-Msg records every text
    and answers Yes. vicity.exe in -Root does all reading and changing of the saves (it is asked exactly as the classic
    launcher asks it); this script writes nothing but -Out, a JSON object:
        { title, dest, prompts: [every Show-Msg text], preview, backup, add, calls: [{ args, exit, missing, timedOut }],
          error }
    -Slots: container names, comma-separated; empty: every slot the compare offers. Exit code 0: every vicity.exe call
    exited 0. Windows PowerShell 5.1 or PowerShell 7.

    -Mode (default add, the above) runs another of vicity.ps1's own functions the same way, for the tests of the
    save-change lock and of Open Safe Backups Folder; -Out gets { mode, prompts, started, opened, held, error }:
        play  Start-Game with the game's start itself (Start-GameNow) and Test-Ready replaced: started says whether the
              start went ahead.
        open  Open-SavesBackupFolder with Start-Process replaced: opened is what Explorer would have been given.
        hold  Enter-SaveLock, -Out written (held), then the lock kept until the file <-Out>.release appears (60 s at
              most) and let go.
        older Open-SavesOlderFolder (Tools > Open Older Backup Folder), the older backup named -From picked (the first
              one without -From) and Start-Process replaced: opened is what Explorer would have been given.
        startnow  The real Start-GameNow (what Play runs once the checks passed) with everything around the saves
              replaced: no download, no mods, no settings written to the game, and Start-Process recording the engine
              start instead of starting it (started). For the test that Play brings no save in.
#>
param(
    [Parameter(Mandatory = $true)][string]$Root,
    [string]$GameDir = '',
    [string]$Kind = '',
    [string]$From = '',
    [string]$Slots = '',
    [ValidateSet('add', 'play', 'open', 'hold', 'older', 'startnow')][string]$Mode = 'add',
    [Parameter(Mandatory = $true)][string]$Out
)
$ErrorActionPreference = 'Stop'
# Anything not caught below: where it happened, for the test that runs this.
trap { [Console]::Error.WriteLine("$($_.Exception.Message)`n$($_.InvocationInfo.PositionMessage)`n$($_.ScriptStackTrace)"); exit 3 }
$ps1 = Join-Path $PSScriptRoot '..\..\release\vicity.ps1'
$tokens = $null; $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile((Resolve-Path -LiteralPath $ps1).Path, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw "vicity.ps1 does not parse: $($errors[0].Message)" }
$want = 'Read-TitleInfo', 'Set-Title', 'TL', 'Invoke-SavesCli', 'ConvertTo-CliArg', 'Test-SavesOk', 'Expand-SavesText',
    'Get-SavesCliError', 'Get-SavesTarget', 'Compare-SavesFrom', 'Get-SavesStateText', 'Format-SavesSlot', 'Format-SavesSide',
    'Format-SavesPreview', 'Format-SavesConfirm', 'Format-SavesAddResult', 'Invoke-SavesAddFlow', 'Enter-SaveLock',
    'Exit-SaveLock', 'Start-Game', 'Open-SavesBackupFolder', 'Show-SavesNoGame', 'Select-SavesOlder', 'Open-SavesOlderFolder',
    'Start-GameNow'
foreach ($name in $want) {
    $fn = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }.GetNewClosure(), $true)
    if (-not $fn) { throw "vicity.ps1 has no $name" }
    $text = $fn.Extent.Text
    # The real Invoke-SavesCli under another name: the one below counts every call and passes it on.
    if ($name -eq 'Invoke-SavesCli') { $text = $text -replace '^function\s+Invoke-SavesCli\b', 'function Invoke-SavesCliReal' }
    . ([scriptblock]::Create($text))
}
if (-not (Get-Command Invoke-SavesCliReal -CommandType Function -ErrorAction SilentlyContinue)) { throw 'Invoke-SavesCli was not taken from vicity.ps1' }

# What vicity.ps1 has set by the time a Tools action runs: the install, the form's settings (the game folder the player
# selected), the language tables (none: TL gives the English texts) and the title.
$Root = (Resolve-Path -LiteralPath $Root).Path
$s = @{ GameDir = $GameDir; Language = 'English' }
$script:i18n = @{}
$GameExeName = ''; $TitleId = ''
$outPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)

# The player: reads every message and answers Yes.
$script:said = New-Object Collections.Generic.List[string]
function Show-Msg($text, $buttons = 'OK', $icon = 'Information') { $script:said.Add([string]$text); 'Yes' }
# Every vicity.exe call, through the real Invoke-SavesCli.
$script:calls = New-Object Collections.Generic.List[object]
function Invoke-SavesCli([string[]]$CliArgs) {
    $r = Invoke-SavesCliReal $CliArgs
    $script:calls.Add([pscustomobject]@{ args = @($CliArgs); exit = $r.Exit; missing = $r.Missing; timedOut = $r.TimedOut })
    $r
}

# The other modes: one function each, as the classic launcher runs it.
if ($Mode -ne 'add') {
    Remove-TypeData System.Array -ErrorAction SilentlyContinue
    $r = [ordered]@{ mode = $Mode; prompts = $null; started = $false; opened = $null; held = $false; error = $null }
    $script:started = $false; $script:opened = $null
    if ($Mode -eq 'play') {
        function Test-Ready($s) { $true }
        function Start-GameNow($s, $hw) { $script:started = $true }
    }
    if ($Mode -eq 'open' -or $Mode -eq 'older') {
        function Start-Process { param($FilePath, $ArgumentList) $script:opened = [string]$ArgumentList }
    }
    if ($Mode -eq 'older') {
        # The player picks the older backup named -From (the first one listed without it).
        function Show-SavesPick($caption, $note, [string[]]$items, [bool]$multi, $okText) {
            $script:said.Add([string]$note)
            for ($i = 0; $i -lt $items.Count; $i++) { if (-not $From -or $items[$i].StartsWith("$From ")) { return , $i } }
            @()
        }
    }
    if ($Mode -eq 'startnow') {
        # What Start-GameNow finds set in vicity.ps1, and everything it calls but the saves: nothing downloaded, nothing
        # installed, nothing written to the game; the engine start recorded, not made.
        if (-not (Set-Title $s.GameDir)) { throw "No MicrosoftGame.Config with a title id in $GameDir" }
        $Bin = Join-Path $Root 'bin'; $Exe = Join-Path $Bin 'vicity-engine.exe'; $Cache = Join-Path $Root 'cache'; $GateRun = $null
        function Remove-OldMods { }
        function Initialize-Vise($on) { $true }
        function Set-Sixm($on) { $true }
        function Initialize-Cache { }
        function Get-Launch($hw, $s) { [pscustomobject]@{ Env = [ordered]@{}; Game = @{}; Cmd = @(); Summary = 'test'; Opti = $null } }
        function Set-OptiScaler($o) { $true }
        function Set-GameSettings($g) { }
        function Start-Process { param($FilePath, $WorkingDirectory, $ArgumentList, $WindowStyle, $RedirectStandardOutput, $RedirectStandardError, [switch]$PassThru) $script:started = $true }
    }
    try {
        if ($Mode -eq 'play') { Start-Game $s $null | Out-Null }
        elseif ($Mode -eq 'open') { Open-SavesBackupFolder }
        elseif ($Mode -eq 'older') { Open-SavesOlderFolder }
        elseif ($Mode -eq 'startnow') { Start-GameNow $s ([pscustomobject]@{ Cpu = 'cpu'; Threads = 1; RamGB = 1; Gpu = 'gpu'; Gen = 'RDNA4'; VramGB = 1 }) | Out-Null }
        else {
            $m = Enter-SaveLock
            $r.held = [bool]$m
            [IO.File]::WriteAllText($outPath, (ConvertTo-Json -InputObject ([pscustomobject]$r) -Depth 4), (New-Object Text.UTF8Encoding $false))
            $deadline = (Get-Date).AddSeconds(60)
            while (-not (Test-Path -LiteralPath "$outPath.release") -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 50 }
            Exit-SaveLock $m
            exit 0
        }
    } catch { $r.error = $_.Exception.Message }
    $r.started = $script:started; $r.opened = $script:opened; $r.prompts = [object[]]$script:said.ToArray()
    [IO.File]::WriteAllText($outPath, (ConvertTo-Json -InputObject ([pscustomobject]$r) -Depth 4), (New-Object Text.UTF8Encoding $false))
    exit 0
}

$title = $null; $dest = $null; $preview = $null; $backup = $null; $add = $null; $fail = $null
try {
    $t = Get-SavesTarget
    if (-not $t) { throw "No MicrosoftGame.Config with a title id in $GameDir" }
    $title = $t.Id; $dest = $t.Dir
    $chosen = @($Slots -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    $flow = Invoke-SavesAddFlow $t $Kind $From $chosen
    if ($flow.Preview) { $title = [string]$flow.Preview.title; $dest = [string]$flow.Preview.dest }
    $preview = $flow.Preview; $backup = $flow.Backup; $add = $flow.Add
} catch { $fail = $_.Exception.Message }

# (Lists as arrays: Windows PowerShell 5.1 refuses @(<generic list>) in a [pscustomobject] literal.)
# Windows PowerShell 5.1 writes an array wrapped in a PSObject as {"value": [...], "Count": n} while System.Array has
# its extended type data.
Remove-TypeData System.Array -ErrorAction SilentlyContinue
$result = [pscustomobject][ordered]@{
    title = $title; dest = $dest; prompts = [object[]]$script:said.ToArray(); preview = $preview; backup = $backup; add = $add
    calls = [object[]]$script:calls.ToArray(); error = $fail
}
[IO.File]::WriteAllText($outPath, (ConvertTo-Json -InputObject $result -Depth 32), (New-Object Text.UTF8Encoding $false))
$bad = @($script:calls | Where-Object { $_.exit -ne 0 })
if ($fail -or -not $script:calls.Count -or $bad.Count) { exit 1 }
exit 0
