<#
.SYNOPSIS
    Checks that the classic launcher (release\vicity.ps1) leaves every change of the saves to vicity.exe (r4 of
    #142): Play asks vicity.exe --saves-play first and refuses while a change is unfinished, the imports go through
    vicity.exe --saves-plan / --saves-apply with the player's answers, junctions under data\ never lead it to touch an
    outside file, and no command of the script that moves, copies over or deletes files names a data or save folder.

.DESCRIPTION
    The functions are taken out of vicity.ps1 by its parser (the script itself is not run) and used on an install
    made under %TEMP%; Show-Msg, Test-Ready, Get-Process and vicity.exe are answered here (Invoke-SavesCli stubbed;
    the real Invoke-SavesCli is run against a small stand-in vicity.exe compiled here, under Windows PowerShell 5.1).
    No game is started and no real install or save is read. Exit code 0: every case holds. Windows PowerShell 5.1 or
    PowerShell 7.
#>
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$script = Join-Path $here '..\..\release\vicity.ps1'
$tokens = $null; $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile((Resolve-Path $script), [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw "vicity.ps1 does not parse: $($errors[0].Message)" }
$take = 'Start-Game', 'Start-GameHeld', 'Import-SaveFrom', 'Enter-Saves', 'Exit-Saves', 'Enter-SavesLock', 'Exit-SavesLock',
    'Test-SavesPending', 'Invoke-SavesCli', 'ConvertTo-CliArg', 'Get-SavesCliError', 'Show-PlayNote', 'TL', 'Test-SaveZipSize'
foreach ($name in $take) {
    $f = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }.GetNewClosure(), $true)
    if (-not $f) { throw "vicity.ps1 has no $name" }
    $text = $f.Extent.Text
    # The real ones of these two are run only where a case asks for them; a stand-in records the calls otherwise.
    if ($name -in 'Start-GameHeld', 'Invoke-SavesCli') { $text = $text -replace "^function $name\b", "function $($name)Real" }
    . ([scriptblock]::Create($text))
}
# The launcher's texts: the language names and every language's key|text block, as the script fills them.
$i18nParts = @($ast.FindAll({ param($n)
            ($n -is [Management.Automation.Language.AssignmentStatementAst] -and $n.Left.Extent.Text -match '^\$(Lang(Es|Pt|Fr|Ru|De|ZhS|ZhT|Ko|Ja|Tr)|i18n|(es|fr|pt|tr|(ZhS|ZhT|Ko|Ja|Ru|De)(P2)?)Data)$|^\$i18n\[') -or
            ($n -is [Management.Automation.Language.ForEachStatementAst] -and $n.Condition.Extent.Text -match 'Data -split')
        }, $true))
# Top-level ones only (not in a function or a loop: the foreach loops are taken whole).
$i18nParts = @($i18nParts | Where-Object {
        $up = $_.Parent; $keep = $true
        while ($up) { if ($up -is [Management.Automation.Language.FunctionDefinitionAst] -or $up -is [Management.Automation.Language.LoopStatementAst]) { $keep = $false }; $up = $up.Parent }
        $keep
    } | Sort-Object { $_.Extent.StartOffset })
foreach ($p in $i18nParts) { . ([scriptblock]::Create($p.Extent.Text)) }
if (-not $i18n -or $i18n.Count -lt 11) { throw 'the launcher''s texts were not read from vicity.ps1' }
$Langs = @($LangEs, $LangPt, $LangFr, $LangRu, $LangDe, $LangZhS, $LangZhT, $LangKo, $LangJa, $LangTr)

$failed = 0
function Check($what, $ok) {
    if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:failed++ }
}
# Message boxes: what was said (text, buttons), answered from $script:answers in turn (Yes when none is left).
$script:said = @(); $script:boxes = @(); $script:answers = @()
function Show-Msg($text, $buttons = 'OK', $icon = 'Information') {
    $script:said += [string]$text; $script:boxes += [pscustomobject]@{ Text = [string]$text; Buttons = $buttons; Icon = $icon }
    if ($buttons -eq 'OK') { return 'OK' }
    if ($script:answers.Count) { $a = $script:answers[0]; $script:answers = @($script:answers | Select-Object -Skip 1); return $a }
    'Yes'
}
$script:ready = $true
function Test-Ready($s) { $script:ready }
# The game running, as Import-SaveFrom asks for it (no game is ever started here).
$script:gameUp = $false
function Get-Process {
    param([Parameter(Position = 0)]$Name, $Id)
    if ($script:gameUp -and $Name) { return [pscustomobject]@{ Name = 'vicity-engine' } }
    if ($Name) { return }
    Microsoft.PowerShell.Management\Get-Process @PSBoundParameters
}
function Test-LockFree {
    try { [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None').Dispose(); $true } catch { $false }
}
# vicity.exe: each call noted with whether the lock was free meanwhile; answered by $script:reply[<first argument>]
# (an object: Exit, Json text, Missing), else as a vicity.exe that is not there.
$script:cli = @(); $script:reply = @{}
function Invoke-SavesCli([string[]]$CliArgs) {
    $script:cli += , [pscustomobject]@{ Args = @($CliArgs); LockFree = (Test-LockFree) }
    $a = $script:reply[$CliArgs[0]]
    if ($a -is [scriptblock]) { $a = & $a }
    if (-not $a -or $a.Missing) { return [pscustomobject]@{ Exit = -1; Json = $null; Missing = $true; TimedOut = $false } }
    $json = $null
    try { $json = $a.Json | ConvertFrom-Json } catch { }
    [pscustomobject]@{ Exit = $a.Exit; Json = $json; Missing = $false; TimedOut = $false }
}
function Reply($exit, $json) { [pscustomobject]@{ Exit = $exit; Json = $json; Missing = $false } }
# Play under the lock: noted, with whether the lock was held meanwhile; the real one where $script:realHeld.
$script:started = @(); $script:realHeld = $false
function Start-GameHeld($s, $hw) {
    $script:started += -not (Test-LockFree)
    if ($script:realHeld) { Start-GameHeldReal $s $hw }
}
function Reset-Case {
    $script:said = @(); $script:boxes = @(); $script:answers = @(); $script:cli = @(); $script:started = @(); $script:PlayNotes = @()
}

$Base = Join-Path $env:TEMP "vicity-classicsaves-ps-$PID"
if (Test-Path -LiteralPath $Base) { Remove-Item -LiteralPath $Base -Recurse -Force }
$Root = Join-Path $Base 'install'
$TitleId = '7952987A'
$GateRun = $false
$data = Join-Path $Root "data\$TitleId"
$lockPath = Join-Path $data 'vicity-saves.lock'
$slot = Join-Path $data 'saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SARC0001~mine'
New-Item -ItemType Directory -Force $slot | Out-Null
[IO.File]::WriteAllText((Join-Path $slot '0'), 'my story')
$s = @{ Language = 'English'; GameDir = (Join-Path $Base 'game') }
$hw = @{}
$saveZip = Join-Path $Base 'in\my save.zip'
New-Item -ItemType Directory -Force (Split-Path $saveZip) | Out-Null
# A small real zip (Load Save Preset reads its directory for the size before asking vicity.exe).
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$z = [IO.Compression.ZipFile]::Open($saveZip, 'Create')
try { $w = New-Object IO.StreamWriter ($z.CreateEntry('saves/SARC0002~x/0').Open()); try { $w.Write('theirs') } finally { $w.Dispose() } } finally { $z.Dispose() }
$okPlay = Reply 0 '{"ok":true,"warnings":[]}'
$okPlan = Reply 0 '{"ok":true,"token":"t-1","ack":false,"summary":["Line one","Line two"]}'
$okApply = Reply 0 '{"ok":true,"message":"Imported, backup 20261219-101010.","backup":"20261219-101010"}'
$junctions = @()

try {
    # ---- Play: vicity.exe --saves-play first, before the lock ----
    Reset-Case; $script:reply = @{ '--saves-play' = $okPlay }
    Start-Game $s $hw
    Check 'play: vicity.exe asked once, with --saves-play alone' ($script:cli.Count -eq 1 -and ($script:cli[0].Args -join ' ') -eq '--saves-play')
    Check 'play: asked before the lock was taken' ($script:cli[0].LockFree)
    Check 'play: started under the lock' ($script:started.Count -eq 1 -and $script:started[0])
    Check 'play: nothing said' (-not $script:said.Count)
    Check 'play: the lock is let go (free; the file may stay)' (Test-LockFree)

    Reset-Case; $script:reply = @{ '--saves-play' = (Reply 1 '{"ok":false,"error":"Refused: saves.vicity-old is left over."}') }
    Start-Game $s $hw
    Check 'play, exit 1: not started' (-not $script:started.Count)
    Check 'play, exit 1: its error shown' ($script:said.Count -eq 1 -and $script:said[0] -eq 'Refused: saves.vicity-old is left over.')
    Check 'play, exit 1: the lock is free' (Test-LockFree)

    foreach ($c in @(@{ N = 'exit 2'; R = (Reply 2 '{"ok":false,"error":"no install"}') }, @{ N = 'exit 0 without ok'; R = (Reply 0 '{"warnings":[]}') },
            @{ N = 'exit 1 unreadable'; R = (Reply 1 'oops') })) {
        Reset-Case; $script:reply = @{ '--saves-play' = $c.R }
        Start-Game $s $hw
        Check "play, $($c.N): not started, and why is said" (-not $script:started.Count -and $script:said.Count -eq 1)
    }
    Reset-Case; $script:reply = @{ '--saves-play' = (Reply 1 'not json') }
    Start-Game $s $hw
    Check 'play, unreadable answer: says so with the exit code and the way out' ($script:said.Count -eq 1 -and $script:said[0] -match 'exit code 1' -and $script:said[0] -match 'open Saves: it finishes or explains the change')

    Reset-Case; $script:reply = @{ '--saves-play' = (Reply 0 '{"ok":true,"warnings":["An old backup was kept: it holds a junction."]}') }
    Start-Game $s $hw
    Check 'play, exit 0 with a warning: started' ($script:started.Count -eq 1)
    Check 'play, exit 0 with a warning: noted, not a box' (-not $script:said.Count -and ($script:PlayNotes -contains 'An old backup was kept: it holds a junction.'))

    Reset-Case; $script:reply = @{}
    Start-Game $s $hw
    Check 'play, no vicity.exe: started' ($script:started.Count -eq 1)
    Check 'play, no vicity.exe: a note, not a box' (-not $script:said.Count -and @($script:PlayNotes | Where-Object { $_ -match 'no rolling save backup' }).Count -eq 1)

    Reset-Case; $script:reply = @{ '--saves-play' = $okPlay }; $GateRun = $true
    try { Start-Game $s $hw } finally { $GateRun = $false }
    Check 'gate run: vicity.exe not asked (no rolling backup, no bundled save)' (-not $script:cli.Count -and $script:started.Count -eq 1)

    Reset-Case; $script:ready = $false
    try { Start-Game $s $hw } finally { $script:ready = $true }
    Check 'not ready: vicity.exe not asked' (-not $script:cli.Count -and -not $script:started.Count)

    # ---- An import or restore cut short, then Play ----
    $change = Join-Path $data 'backups\20261219-101010'
    New-Item -ItemType Directory -Force $change | Out-Null
    $journal = Join-Path $change 'vicity-change.json'
    $cases = [ordered]@{
        'staging' = '{"version":2,"phase":"staging"}'; 'switching' = '{"version":2,"phase":"switching"}'; 'unreadable' = '{'
        'empty' = ''; 'no phase' = '{"version":2}'
    }
    foreach ($k in $cases.Keys) {
        [IO.File]::WriteAllText($journal, $cases[$k])
        foreach ($exe in 'present', 'missing') {
            Reset-Case; $script:reply = if ($exe -eq 'present') { @{ '--saves-play' = $okPlay } } else { @{} }
            Start-Game $s $hw
            Check "journal $($k), vicity.exe $($exe): Play refused" (-not $script:started.Count)
            Check "journal $($k), vicity.exe $($exe): says to start vicity.exe and open Saves" ($script:said.Count -eq 1 -and $script:said[0] -match 'Start vicity\.exe and open Saves: it finishes or explains the change')
            Check "journal $($k), vicity.exe $($exe): the lock is free" (Test-LockFree)
        }
    }
    # In the player's language.
    [IO.File]::WriteAllText($journal, '{"version":2,"phase":"switching"}')
    foreach ($lang in $LangDe, $LangJa) {
        Reset-Case; $script:reply = @{ '--saves-play' = $okPlay }; $s.Language = $lang
        try { Start-Game $s $hw } finally { $s.Language = 'English' }
        Check "journal switching, $($lang): the translated text" ($script:said.Count -eq 1 -and $script:said[0] -eq $i18n[$lang]['msg.savesPending'] -and $script:said[0] -notmatch 'Start vicity\.exe and open Saves')
    }
    # A second journal, finished, does not hide the unfinished one.
    $done = Join-Path $data 'backups\20261219-090000'
    New-Item -ItemType Directory -Force $done | Out-Null
    [IO.File]::WriteAllText((Join-Path $done 'vicity-change.json'), '{"version":2,"phase":"done"}')
    Reset-Case; $script:reply = @{ '--saves-play' = $okPlay }
    Start-Game $s $hw
    Check 'one done, one switching: refused' (-not $script:started.Count)
    foreach ($ph in 'done', 'aborted') {
        [IO.File]::WriteAllText($journal, "{`"version`":2,`"phase`":`"$ph`"}")
        Reset-Case; $script:reply = @{ '--saves-play' = $okPlay }
        Start-Game $s $hw
        Check "journal $($ph): Play goes on" ($script:started.Count -eq 1 -and -not $script:said.Count)
    }
    # A backup without a journal (a manual one) is not a change.
    Remove-Item -LiteralPath $journal -Force
    Reset-Case; $script:reply = @{ '--saves-play' = $okPlay }
    Start-Game $s $hw
    Check 'backup without a journal: Play goes on' ($script:started.Count -eq 1)
    Remove-Item -LiteralPath (Join-Path $data 'backups') -Recurse -Force

    # Leftovers of earlier launchers' changes.
    foreach ($sign in 'saves.vicity-old', 'storage.vicity-old', 'vicity-swap.json', 'saves.vicity-new', 'saves.vicity-undone', 'storage.vicity-new', 'storage.vicity-undone') {
        $p = Join-Path $data $sign
        if ($sign -like '*.json') { [IO.File]::WriteAllText($p, '{}') } else { New-Item -ItemType Directory -Force $p | Out-Null }
        foreach ($exe in 'present', 'missing') {
            Reset-Case; $script:reply = if ($exe -eq 'present') { @{ '--saves-play' = $okPlay } } else { @{} }
            Start-Game $s $hw
            Check "$sign, vicity.exe $($exe): Play refused with the way out" (-not $script:started.Count -and $script:said.Count -eq 1 -and $script:said[0] -match 'open Saves: it finishes or explains')
        }
        Check "$($sign): left as it is" (Test-Path -LiteralPath $p)
        Remove-Item -LiteralPath $p -Recurse -Force
    }

    # ---- Imports ----
    $story = { [IO.File]::ReadAllText((Join-Path $slot '0')) }
    Reset-Case; $script:reply = @{ '--saves-plan' = $okPlan; '--saves-apply' = $okApply }
    Import-SaveFrom $saveZip
    Check 'import: plan then apply' ($script:cli.Count -eq 2)
    Check 'import: plan arguments' (($script:cli[0].Args -join '|') -eq "--saves-plan|--from|$saveZip")
    Check 'import: apply arguments' (($script:cli[1].Args -join '|') -eq "--saves-apply|--from|$saveZip|--token|t-1")
    Check 'import: the lock is not held around vicity.exe' ($script:cli[0].LockFree -and $script:cli[1].LockFree)
    Check 'import: the summary asked about, Yes/No' ($script:boxes[0].Buttons -eq 'YesNo' -and $script:boxes[0].Text -match '^Line one\nLine two\n\nMake this change\?')
    Check 'import: vicity.exe''s message shown' ($script:said.Count -eq 2 -and $script:said[1] -eq 'Imported, backup 20261219-101010.')
    Check 'import: the saves untouched here' ((& $story) -eq 'my story')

    Reset-Case; $script:reply = @{ '--saves-plan' = $okPlan; '--saves-apply' = $okApply }; $script:answers = @('No')
    Import-SaveFrom $saveZip
    Check 'import, No: apply never called' ($script:cli.Count -eq 1 -and $script:cli[0].Args[0] -eq '--saves-plan' -and $script:said.Count -eq 1)

    $damaged = Reply 0 '{"ok":true,"token":"t-2","ack":true,"summary":["The backup is damaged: 1 file does not match."]}'
    Reset-Case; $script:reply = @{ '--saves-plan' = $damaged; '--saves-apply' = $okApply }; $script:answers = @('Yes', 'Yes')
    Import-SaveFrom $saveZip $true
    Check 'damaged, Yes and Yes: two separate questions' (@($script:boxes | Where-Object Buttons -eq 'YesNo').Count -eq 2 -and $script:boxes[1].Text -match 'damaged' -and $script:boxes[1].Text -match 'anyway')
    Check 'damaged, Yes and Yes: --ack passed' ($script:cli.Count -eq 2 -and ($script:cli[1].Args -join '|') -eq "--saves-apply|--from|$saveZip|--token|t-2|--preset|--ack")
    Reset-Case; $script:reply = @{ '--saves-plan' = $damaged; '--saves-apply' = $okApply }; $script:answers = @('Yes', 'No')
    Import-SaveFrom $saveZip
    Check 'damaged, Yes then No: apply never called' ($script:cli.Count -eq 1 -and @($script:boxes | Where-Object Buttons -eq 'YesNo').Count -eq 2)
    Reset-Case; $script:reply = @{ '--saves-plan' = $damaged; '--saves-apply' = $okApply }; $script:answers = @('No')
    Import-SaveFrom $saveZip
    Check 'damaged, No: no second question, apply never called' ($script:cli.Count -eq 1 -and $script:boxes.Count -eq 1)
    Reset-Case; $script:reply = @{ '--saves-plan' = (Reply 0 '{"ok":true,"token":"t-3","ack":"yes","summary":[]}'); '--saves-apply' = $okApply }; $script:answers = @('Yes', 'Yes')
    Import-SaveFrom $saveZip
    Check 'ack not a plain false: asked as damaged, --ack passed' ($script:boxes.Count -eq 3 -and $script:cli.Count -eq 2 -and $script:cli[1].Args[-1] -eq '--ack')
    Reset-Case; $script:reply = @{ '--saves-plan' = $okPlan; '--saves-apply' = $okApply }
    Import-SaveFrom $saveZip
    Check 'ack false: one question, no --ack' ($script:boxes.Count -eq 2 -and $script:cli[1].Args -notcontains '--ack')

    Reset-Case; $script:reply = @{ '--saves-plan' = (Reply 1 '{"ok":false,"error":"That zip holds no save."}'); '--saves-apply' = $okApply }
    Import-SaveFrom $saveZip
    Check 'plan error: shown, apply never called' ($script:cli.Count -eq 1 -and $script:said.Count -eq 1 -and $script:said[0] -eq 'That zip holds no save.')
    Reset-Case; $script:reply = @{ '--saves-plan' = (Reply 0 '{"ok":true,"ack":false,"summary":["x"]}'); '--saves-apply' = $okApply }
    Import-SaveFrom $saveZip
    Check 'plan without a token: refused, apply never called' ($script:cli.Count -eq 1 -and $script:said.Count -eq 1 -and $script:said[0] -match 'exit code 0')
    Reset-Case; $script:reply = @{ '--saves-plan' = $okPlan; '--saves-apply' = (Reply 1 '{"ok":false,"error":"The saves changed since the preview."}') }
    Import-SaveFrom $saveZip
    Check 'apply error: shown' ($script:said.Count -eq 2 -and $script:said[1] -eq 'The saves changed since the preview.')
    Reset-Case; $script:reply = @{ '--saves-plan' = $okPlan; '--saves-apply' = (Reply 0 '{"ok":true}') }
    Import-SaveFrom $saveZip
    Check 'apply without a message: a text of its own' ($script:said.Count -eq 2 -and $script:said[1] -eq 'The save was imported.')

    Reset-Case; $script:reply = @{}
    Import-SaveFrom $saveZip
    Check 'no vicity.exe: refused, nothing changed' ($script:cli.Count -eq 1 -and $script:said.Count -eq 1 -and $script:said[0] -match 'vicity\.exe is missing' -and $script:said[0] -match 'Nothing was changed')

    $tune = Join-Path $Root 'data\vicity-tune\journal.json'
    New-Item -ItemType Directory -Force (Split-Path $tune) | Out-Null
    [IO.File]::WriteAllText($tune, '{}')
    Reset-Case; $script:reply = @{ '--saves-plan' = $okPlan; '--saves-apply' = $okApply }
    Import-SaveFrom $saveZip
    Check 'Tune pending: refused before vicity.exe' (-not $script:cli.Count -and $script:said.Count -eq 1 -and $script:said[0] -match 'Tune or the Benchmark was cut short')
    $s.Language = $LangFr
    Reset-Case
    try { Import-SaveFrom $saveZip } finally { $s.Language = 'English' }
    Check 'Tune pending: in the player''s language' ($script:said.Count -eq 1 -and $script:said[0] -eq $i18n[$LangFr]['msg.saveTunePending'])
    Remove-Item -LiteralPath (Split-Path $tune) -Recurse -Force

    Reset-Case; $script:reply = @{ '--saves-plan' = $okPlan; '--saves-apply' = $okApply }; $script:gameUp = $true
    try { Import-SaveFrom $saveZip } finally { $script:gameUp = $false }
    Check 'game running: refused before vicity.exe' (-not $script:cli.Count -and $script:said.Count -eq 1 -and $script:said[0] -match 'Close the game first')

    # ---- Every new text in all ten languages besides English ----
    $keys = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.CommandAst] -and $n.GetCommandName() -eq 'TL' }, $true) |
            Where-Object { $p = $_.Parent; while ($p -and -not ($p -is [Management.Automation.Language.FunctionDefinitionAst])) { $p = $p.Parent }; $p -and $p.Name -in $take } |
            ForEach-Object { $_.CommandElements[1].Value } | Sort-Object -Unique)
    Check "texts: $($keys.Count) keys used by Play and the imports" ($keys.Count -ge 12)
    foreach ($k in $keys) {
        $missing = @($Langs | Where-Object { -not $i18n[$_] -or -not [string]$i18n[$_][$k] })
        Check "texts: $k in every language" (-not $missing.Count)
        $en = ($ast.FindAll({ param($n) $n -is [Management.Automation.Language.CommandAst] -and $n.GetCommandName() -eq 'TL' -and $n.CommandElements[1].Value -eq $k }.GetNewClosure(), $true) | Select-Object -First 1)
        if ($en.CommandElements[2].Extent.Text -match '\{0\}') { Check "texts: $k keeps {0} everywhere" (-not @($Langs | Where-Object { $i18n[$_][$k] -notmatch '\{0\}' }).Count) }
    }

    # ---- Junctions under data\: nothing outside is touched ----
    function New-Sentinel($dir) {
        New-Item -ItemType Directory -Force (Join-Path $dir 'save-20010101-010101') | Out-Null
        [IO.File]::WriteAllText((Join-Path $dir 'save-20010101-010101\unique'), 'the only copy')
        foreach ($n in 'save-20300101-010101', 'save-20300102-010101', 'save-20300103-010101') {
            New-Item -ItemType Directory -Force (Join-Path $dir "$n\x") | Out-Null
            [IO.File]::WriteAllText((Join-Path $dir "$n\x\0"), $n)
        }
    }
    function Get-Snapshot($dir) {
        @(Get-ChildItem -LiteralPath $dir -Recurse -Force | Sort-Object FullName | ForEach-Object {
                if ($_.PSIsContainer) { "d $($_.FullName)" } else { "f $($_.FullName) $((Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash)" } })
    }
    function New-Junction($link, $target) {
        New-Item -ItemType Directory -Force (Split-Path $link) | Out-Null
        cmd /c mklink /J "$link" "$target" | Out-Null
        if (-not ((Get-Item -LiteralPath $link -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "no junction made at $link" }
        $script:junctions += $link
    }
    function Remove-Junctions { foreach ($j in $script:junctions) { if (Test-Path -LiteralPath $j) { cmd /c rmdir "$j" | Out-Null } }; $script:junctions = @() }
    # The rest of Play's start (downloads, settings, the engine) answered here; Start-GameHeld itself is the real one.
    function Remove-OldMods { }; function Set-Vise($on) { $true }; function Set-Sixm($on) { $true }; function Initialize-Cache { }
    function Get-UltrawideMod($x) { $true }; function Get-UltrawideSize($x) { '' }; function Get-Dlss { $true }; function Get-Xess { $true }; function Get-Anr { $true }
    function Set-OptiScaler($o) { $true }; function Set-GameSettings($g) { }
    function Get-Launch($hw, $s) { [pscustomobject]@{ Env = [ordered]@{}; Game = [ordered]@{}; Cmd = @('--x'); Summary = 'test'; Opti = $null } }
    $script:spawned = 0
    function Start-Process { $script:spawned++ }
    $Exe = Join-Path $Root 'bin\vicity-engine.exe'; $Bin = Join-Path $Root 'bin'; $Cache = Join-Path $Base 'cache'; $GameExeName = 'title.exe'

    $outside = Join-Path $Base 'outside'
    $saveRel = 'saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SARC0001~mine'
    foreach ($j in 'auto-backups', 'title', 'data', 'saves') {
        Remove-Junctions
        if (Test-Path -LiteralPath (Join-Path $Root 'data')) { Remove-Item -LiteralPath (Join-Path $Root 'data') -Recurse -Force }
        if (Test-Path -LiteralPath $outside) { Remove-Item -LiteralPath $outside -Recurse -Force }
        $o = Join-Path $outside $j
        New-Sentinel $o
        switch ($j) {
            'auto-backups' { New-Item -ItemType Directory -Force $slot | Out-Null; New-Junction (Join-Path $data 'auto-backups') $o }
            'title' { New-Item -ItemType Directory -Force (Join-Path $o $saveRel) | Out-Null; New-Sentinel (Join-Path $o 'auto-backups'); New-Sentinel (Join-Path $o 'backups'); New-Junction $data $o }
            'data' { New-Item -ItemType Directory -Force (Join-Path $o "$TitleId\$saveRel") | Out-Null; New-Sentinel (Join-Path $o "$TitleId\auto-backups"); New-Junction (Join-Path $Root 'data') $o }
            'saves' { New-Item -ItemType Directory -Force (Join-Path $o '0009000000000001\00000000-0000-0000-0000-00007952987a\SARC0001~mine') | Out-Null; New-Sentinel (Join-Path $data 'auto-backups'); New-Junction (Join-Path $data 'saves') $o }
        }
        [IO.File]::WriteAllText((Join-Path $slot '0'), 'my story')
        $before = Get-Snapshot $outside
        foreach ($exe in 'present', 'missing') {
            Reset-Case; $script:spawned = 0; $script:realHeld = $true
            $script:reply = if ($exe -eq 'present') { @{ '--saves-play' = $okPlay } } else { @{} }
            try { Start-Game $s $hw } finally { $script:realHeld = $false }
            Check "junction $j, vicity.exe $($exe): Play ran to the engine's start" ($script:spawned -eq 1)
        }
        foreach ($plan in $okPlan, $damaged) {
            Reset-Case; $script:reply = @{ '--saves-plan' = $plan; '--saves-apply' = $okApply }; $script:answers = @('Yes', 'Yes')
            Import-SaveFrom $saveZip
            Import-SaveFrom (Split-Path $saveZip)
        }
        $after = Get-Snapshot $outside
        $gone = @($before | Where-Object { $after -notcontains $_ })
        Check "junction $($j): every outside file and folder as it was" (-not $gone.Count)
        if ($gone.Count) { $gone | ForEach-Object { Write-Host "     changed: $_" } }
        Check "junction $($j): the only copy is there" ((Get-ChildItem -LiteralPath $outside -Recurse -Filter 'unique' -Force).Count -ge 1)
    }
    Remove-Junctions

    # ---- The real Invoke-SavesCli against a stand-in vicity.exe ----
    if ($PSVersionTable.PSEdition -ne 'Core') {
        $stubDir = Join-Path $Base 'stub'
        New-Item -ItemType Directory -Force $stubDir | Out-Null
        $cs = @'
using System; using System.IO; using System.Text;
public static class StubMain {
    public static int Main(string[] a) {
        string d = Environment.GetEnvironmentVariable("VICITY_STUB_DIR");
        File.WriteAllLines(Path.Combine(d, "args.txt"), a, new UTF8Encoding(false));
        File.WriteAllText(Path.Combine(d, "root.txt"), Environment.GetEnvironmentVariable("VICITY_ROOT") ?? "", new UTF8Encoding(false));
        byte[] b = File.ReadAllBytes(Path.Combine(d, "answer.txt"));
        Stream o = Console.OpenStandardOutput(); o.Write(b, 0, b.Length); o.Flush();
        return int.Parse(File.ReadAllText(Path.Combine(d, "exit.txt")).Trim());
    }
}
'@
        $exePath = Join-Path $Root 'vicity.exe'
        Remove-Junctions
        Add-Type -TypeDefinition $cs -OutputAssembly $exePath -OutputType ConsoleApplication
        function Set-Answer($text, $exit) {
            [IO.File]::WriteAllBytes((Join-Path $stubDir 'answer.txt'), (New-Object Text.UTF8Encoding $false).GetBytes($text))
            [IO.File]::WriteAllText((Join-Path $stubDir 'exit.txt'), [string]$exit)
            $env:VICITY_STUB_DIR = $stubDir
        }
        $u = [string][char]0xFC
        $odd = Join-Path $Base "in\a b $u & c\"
        Set-Answer "{`"ok`":true,`"message`":`"Import$($u)ert`"}" 0
        $r = Invoke-SavesCliReal @('--saves-apply', '--from', $odd, '--token', 'a"b', '--ack')
        $got = [IO.File]::ReadAllLines((Join-Path $stubDir 'args.txt'), [Text.Encoding]::UTF8)
        Check 'real exe: arguments arrive as sent (spaces, a trailing backslash, a quote, non-ASCII)' (($got -join '|') -eq "--saves-apply|--from|$odd|--token|a`"b|--ack")
        Check 'real exe: VICITY_ROOT is the install' ([IO.File]::ReadAllText((Join-Path $stubDir 'root.txt')) -eq $Root)
        Check 'real exe: exit 0 and the UTF-8 answer read' ($r.Exit -eq 0 -and -not $r.Missing -and $r.Json.ok -eq $true -and $r.Json.message -eq "Import$($u)ert")
        Set-Answer '{"ok":false,"error":"no"}' 1
        $r = Invoke-SavesCliReal @('--saves-play')
        Check 'real exe: exit 1 read' ($r.Exit -eq 1 -and $r.Json.error -eq 'no' -and (Get-SavesCliError $r) -eq 'no')
        Set-Answer "starting`r`n{`"ok`":true,`"warnings`":[]}`r`n" 0
        $r = Invoke-SavesCliReal @('--saves-play')
        Check 'real exe: a line before the answer' ($r.Json.ok -eq $true)
        Set-Answer 'panicked' 101
        $r = Invoke-SavesCliReal @('--saves-play')
        Check 'real exe: unreadable answer gives the exit code' (-not $r.Json -and $r.Exit -eq 101 -and (Get-SavesCliError $r) -match 'exit code 101')
        Remove-Item -LiteralPath $exePath -Force
        $r = Invoke-SavesCliReal @('--saves-play')
        Check 'real exe: missing' ($r.Missing)
        Remove-Item env:VICITY_STUB_DIR -ErrorAction SilentlyContinue
    } else { Write-Host 'skip real exe cases (they compile a stand-in, which needs Windows PowerShell 5.1)' }

    # ---- No command of vicity.ps1 that moves, copies over or deletes files names a data or save folder ----
    # Scope: Remove-Item, Move-Item, Rename-Item, Copy-Item, Expand-Archive (and their aliases, robocopy, xcopy), and
    # [IO.File]::Move/Delete/Copy/Replace, [IO.Directory]::Move/Delete, .Delete()/.MoveTo()/.CopyTo(). For each, the
    # path strings it is given are gathered: the literal and expandable strings of its arguments and of its whole
    # pipeline (Get-ChildItem <dir> | Remove-Item), and for every variable in them the strings of the variable's
    # assignments in the same function (followed four deep: $to = Join-Path $here ...; $here = Join-Path $data ...).
    # A finding is a string naming data, saves, storage, backups, auto-backups (as a path part) or save-backup. The
    # shader cache, mods, downloads and the updater do not name those, so they are left out by that alone. One file
    # directly in data\<title id> is allowed by name: the game's settings file (settings.ini, launcher-wrote.ini;
    # Reset Game Settings renames it to settings.ini.old), which is no save and cannot lead into a save folder.
    $moving = 'Remove-Item', 'Move-Item', 'Rename-Item', 'Copy-Item', 'Expand-Archive', 'ri', 'rm', 'rmdir', 'del', 'erase', 'rd', 'mi', 'mv', 'move', 'rni', 'ren', 'cpi', 'cp', 'copy', 'robocopy', 'xcopy'
    $dataPart = '(^|[\\/$])(data|saves|storage|backups|auto-backups)([\\/]|$)|save-backup'
    $settingsFile = '^(.*[\\/])?data[\\/]\$TitleId[\\/](settings|launcher-wrote)\.ini$'
    function Get-PathStrings($nodes, $scope, $depth) {
        $out = @()
        foreach ($n in $nodes) {
            if (-not $n) { continue }
            foreach ($str in $n.FindAll({ param($x) $x -is [Management.Automation.Language.StringConstantExpressionAst] -or $x -is [Management.Automation.Language.ExpandableStringExpressionAst] }, $true)) { $out += [string]$str.Value }
            if ($depth -le 0) { continue }
            foreach ($v in $n.FindAll({ param($x) $x -is [Management.Automation.Language.VariableExpressionAst] }, $true)) {
                $vn = $v.VariablePath.UserPath
                $sets = @($scope.FindAll({ param($x) $x -is [Management.Automation.Language.AssignmentStatementAst] -and $x.Left -is [Management.Automation.Language.VariableExpressionAst] -and $x.Left.VariablePath.UserPath -eq $vn }.GetNewClosure(), $true))
                if ($sets.Count) { $out += Get-PathStrings @($sets | ForEach-Object { $_.Right }) $scope ($depth - 1) }
            }
        }
        $out
    }
    function Find-DataWrites($root) {
        $found = @()
        $hits = $root.FindAll({ param($x)
                ($x -is [Management.Automation.Language.CommandAst] -and $x.GetCommandName() -in $moving) -or
                ($x -is [Management.Automation.Language.InvokeMemberExpressionAst] -and (
                    ($x.Expression -is [Management.Automation.Language.TypeExpressionAst] -and $x.Expression.TypeName.FullName -match '^(System\.)?IO\.(File|Directory)$' -and $x.Member.Value -in 'Move', 'Delete', 'Copy', 'Replace') -or
                    (-not ($x.Expression -is [Management.Automation.Language.TypeExpressionAst]) -and $x.Member.Value -in 'Delete', 'MoveTo', 'CopyTo')))
            }, $true)
        foreach ($h in $hits) {
            $scope = $h.Parent
            while ($scope -and -not ($scope -is [Management.Automation.Language.FunctionDefinitionAst])) { $scope = $scope.Parent }
            if (-not $scope) { $scope = $root }
            $nodes = @($h)
            if ($h -is [Management.Automation.Language.CommandAst] -and $h.Parent -is [Management.Automation.Language.PipelineAst]) { $nodes = @($h.Parent) }
            $strs = @(Get-PathStrings $nodes $scope 4 | Where-Object { $_ -match $dataPart -and $_ -notmatch $settingsFile })
            if ($strs.Count) { $found += "line $($h.Extent.StartLineNumber): $($h.Extent.Text.Split("`n")[0].Trim())  [$($strs[0])]" }
        }
        $found
    }
    $writes = @(Find-DataWrites $ast)
    Check 'static: no move, copy or delete in vicity.ps1 names a data or save folder' (-not $writes.Count)
    $writes | ForEach-Object { Write-Host "     $_" }
    # The check itself: the old code it stands against is found, and the shader cache's is not.
    $old = @'
function Old-Rolling {
    $saveDir = Join-Path $Root "data\$TitleId\saves"
    $bkRoot = Join-Path $Root "data\$TitleId\auto-backups"
    Copy-Item -LiteralPath $saveDir -Destination (Join-Path $bkRoot "save-x") -Recurse -Force
    Get-ChildItem -LiteralPath $bkRoot -Directory -Filter 'save-*' | Sort-Object Name -Descending | Select-Object -Skip 3 | Remove-Item -Recurse -Force
}
function Old-Import {
    $data = Join-Path $Root 'data'; $id = $TitleId
    $here = Join-Path $data $id
    $replace = { param($src, $part)
        $to = Join-Path $here $part
        Move-Item -LiteralPath $to (Join-Path $backup (Split-Path $part -Leaf)) }
}
function Old-Delete { [IO.File]::Delete((Join-Path $Root "data\$TitleId\storage\x")) }
function Reset-Shaders {
    $parent = Split-Path $Cache
    $old = Join-Path $parent "cache-old-x"
    Move-Item -LiteralPath $Cache $old
    Get-ChildItem -LiteralPath $parent -Directory -Filter 'cache-old-*' | Select-Object -Skip 1 | Remove-Item -Recurse -Force
}
'@
    $t2 = $null; $e2 = $null
    $control = @(Find-DataWrites ([Management.Automation.Language.Parser]::ParseInput($old, [ref]$t2, [ref]$e2)))
    Check 'static, control: the old rolling backup, the old import and a data delete are found, the shader cache is not' ($control.Count -eq 4 -and -not @($control | Where-Object { $_ -match 'cache' }).Count)
} finally {
    Remove-Junctions
    Remove-Item env:VICITY_STUB_DIR -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $Base -Recurse -Force -ErrorAction SilentlyContinue
}
if ($failed) { Write-Host "$failed failed"; exit 1 }
Write-Host 'all ok'
