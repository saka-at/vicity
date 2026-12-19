<#
.SYNOPSIS
    Runs the classic launcher's (release\vicity.ps1) Tools > Compare Saves without its dialogs, for the end-to-end test:
    the same functions the Tools action runs once the player picked the source and ticked the slots (Get-SavesTarget,
    then Invoke-SavesAddFlow: compare, the confirmation, a new safe backup, the add) and, with -Undo, Invoke-SavesUndo
    (the Undo Added Save tool's core) for every entry the add made that can be undone.

.DESCRIPTION
    The functions are taken out of vicity.ps1 by its parser (the script itself is not run). Show-Msg records every text
    and answers Yes. vicity.exe in -Root does all reading and changing of the saves (it is asked exactly as the classic
    launcher asks it); this script writes nothing but -Out, a JSON object:
        { title, dest, prompts: [every Show-Msg text], preview, backup, add, undo: [{ id, exit, answer }],
          calls: [{ args, exit, missing, timedOut }], error }
    -Slots: container names, comma-separated; empty: every slot the compare offers. Exit code 0: every vicity.exe call
    exited 0. Windows PowerShell 5.1 or PowerShell 7.
#>
param(
    [Parameter(Mandatory = $true)][string]$Root,
    [Parameter(Mandatory = $true)][string]$GameDir,
    [Parameter(Mandatory = $true)][string]$Kind,
    [Parameter(Mandatory = $true)][string]$From,
    [string]$Slots = '',
    [Parameter(Mandatory = $true)][string]$Out,
    [switch]$Undo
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
    'Format-SavesPreview', 'Format-SavesConfirm', 'Format-SavesAddResult', 'Invoke-SavesAddFlow', 'Invoke-SavesUndo'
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

$title = $null; $dest = $null; $preview = $null; $backup = $null; $add = $null; $fail = $null
$undone = New-Object Collections.Generic.List[object]
try {
    $t = Get-SavesTarget
    if (-not $t) { throw "No MicrosoftGame.Config with a title id in $GameDir" }
    $title = $t.Id; $dest = $t.Dir
    $chosen = @($Slots -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    $flow = Invoke-SavesAddFlow $t $Kind $From $chosen
    if ($flow.Preview) { $title = [string]$flow.Preview.title; $dest = [string]$flow.Preview.dest }
    $preview = $flow.Preview; $backup = $flow.Backup; $add = $flow.Add
    if ($Undo -and $add) {
        # Each entry as --saves-list has it now (whether it can still be undone), else as the add gave it.
        $l = Invoke-SavesCli @('--saves-list', '--title', [string]$t.Id)
        $listed = if (Test-SavesOk $l) { @($l.Json.added | Where-Object { $null -ne $_ }) } else { @() }
        foreach ($x in @($add.added | Where-Object { $null -ne $_ })) {
            $now = @($listed | Where-Object { [string]$_.id -eq [string]$x.id })
            $entry = if ($now.Count) { $now[0] } else { $x }
            if (-not $entry.canUndo) { continue }
            $r = Invoke-SavesUndo $t $entry
            $undone.Add([pscustomobject]@{ id = [string]$entry.id; exit = $(if ($r) { $r.Exit } else { $null }); answer = $(if ($r) { $r.Json } else { $null }) })
        }
    }
} catch { $fail = $_.Exception.Message }

# (Lists as arrays: Windows PowerShell 5.1 refuses @(<generic list>) in a [pscustomobject] literal.)
# Windows PowerShell 5.1 writes an array wrapped in a PSObject as {"value": [...], "Count": n} while System.Array has
# its extended type data.
Remove-TypeData System.Array -ErrorAction SilentlyContinue
$result = [pscustomobject][ordered]@{
    title = $title; dest = $dest; prompts = [object[]]$script:said.ToArray(); preview = $preview; backup = $backup; add = $add
    undo = [object[]]$undone.ToArray(); calls = [object[]]$script:calls.ToArray(); error = $fail
}
[IO.File]::WriteAllText($outPath, (ConvertTo-Json -InputObject $result -Depth 32), (New-Object Text.UTF8Encoding $false))
$bad = @($script:calls | Where-Object { $_.exit -ne 0 })
if ($fail -or -not $script:calls.Count -or $bad.Count) { exit 1 }
exit 0
