<#
.SYNOPSIS
    Checks the classic launcher's (release\vicity.ps1) Load Save Preset: the preset is put in place by vicity.exe
    (r4 of #142) as a preset (--preset: the story's slots only, the player's profile kept), the other imports are
    not, and a zip that would unpack to more than a save holds is refused before vicity.exe is asked.

.DESCRIPTION
    Import-SaveFrom, Test-SaveZipSize and the texts' function are taken out of vicity.ps1 by its parser (the script
    itself is not run) and used on an install made under %TEMP%, with Show-Msg and vicity.exe's command line
    (Invoke-SavesCli) answered here. Which of the three tools ask for a preset is read from the script's calls. Exit
    code 0: every case holds. Windows PowerShell 5.1 or PowerShell 7.
#>
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$script = Join-Path $here '..\..\release\vicity.ps1'
$tokens = $null; $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile((Resolve-Path $script), [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw "vicity.ps1 does not parse: $($errors[0].Message)" }
foreach ($name in 'Import-SaveFrom', 'Test-SaveZipSize', 'Get-SavesCliError', 'TL') {
    $f = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }.GetNewClosure(), $true)
    if (-not $f) { throw "vicity.ps1 has no $name" }
    . ([scriptblock]::Create($f.Extent.Text))
}
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem

$failed = 0
function Check($what, $ok) {
    if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:failed++ }
}
$script:said = @()
function Show-Msg($text, $buttons = 'OK', $icon = 'Information') { $script:said += [string]$text; if ($buttons -eq 'YesNo') { 'Yes' } else { 'OK' } }
$script:cli = @()
function Invoke-SavesCli([string[]]$CliArgs) {
    $script:cli += , @($CliArgs)
    $j = if ($CliArgs[0] -eq '--saves-plan') { [pscustomobject]@{ ok = $true; token = 'tok'; ack = $false; summary = @('Story slots: 1 replaced. Your profile stays.') } }
    else { [pscustomobject]@{ ok = $true; message = 'Preset loaded.' } }
    [pscustomobject]@{ Exit = 0; Json = $j; Missing = $false; TimedOut = $false }
}
function Get-Process { param([Parameter(Position = 0)]$Name) if (-not $Name) { Microsoft.PowerShell.Management\Get-Process } }
# A zip of $files (name in the zip => text).
function New-Zip($path, $files) {
    $z = [IO.Compression.ZipFile]::Open($path, 'Create')
    try {
        foreach ($k in $files.Keys) {
            $w = New-Object IO.StreamWriter ($z.CreateEntry($k).Open())
            try { $w.Write([string]$files[$k]) } finally { $w.Dispose() }
        }
    } finally { $z.Dispose() }
}

$Root = Join-Path $env:TEMP "vicity-preset-ps-$PID"
if (Test-Path -LiteralPath $Root) { Remove-Item -LiteralPath $Root -Recurse -Force }
$TitleId = '7952987A'
$s = @{ Language = 'English' }
$i18n = @{}
try {
    $presets = Join-Path $Root 'saves\presets'
    New-Item -ItemType Directory -Force $presets | Out-Null
    $zip = Join-Path $presets 'chapter-3-car-service.zip'
    New-Zip $zip @{ 'saves/SARC0015~late/0' = 'preset story' }

    # Load Save Preset: a preset, in the preview and in the change.
    $script:said = @(); $script:cli = @()
    Import-SaveFrom $zip $true
    Check 'preset: planned as a preset' ($script:cli.Count -ge 1 -and ($script:cli[0] -join '|') -eq "--saves-plan|--from|$zip|--preset")
    Check 'preset: applied as a preset' ($script:cli.Count -eq 2 -and ($script:cli[1] -join '|') -eq "--saves-apply|--from|$zip|--token|tok|--preset")
    Check 'preset: the preview asked about, then told' ($script:said.Count -eq 2 -and $script:said[0] -match 'Your profile stays' -and $script:said[1] -eq 'Preset loaded.')
    Check 'preset: nothing put in data\ by this launcher' (-not (Test-Path -LiteralPath (Join-Path $Root 'data')))

    # Import Save (a zip): not a preset.
    $script:said = @(); $script:cli = @()
    Import-SaveFrom $zip
    Check 'import: no --preset' ($script:cli.Count -eq 2 -and $script:cli[0] -notcontains '--preset' -and $script:cli[1] -notcontains '--preset')

    # Too big to be a save: refused before vicity.exe is asked.
    $many = Join-Path $presets 'many.zip'
    $files = @{}
    0..512 | ForEach-Object { $files["saves/SARC0003~y/v$_/0"] = 'x' }
    New-Zip $many $files
    Check 'size: 513 entries refused' (-not (Test-SaveZipSize $many))
    Check 'size: a save passes' (Test-SaveZipSize $zip)
    $script:said = @(); $script:cli = @()
    Import-SaveFrom $many $true
    Check 'size: says why' ($script:said.Count -eq 1 -and $script:said[0] -match 'more than a save holds')
    Check 'size: vicity.exe not asked' (-not $script:cli.Count)
    $notZip = Join-Path $presets 'broken.zip'
    [IO.File]::WriteAllText($notZip, 'not a zip')
    $script:said = @(); $script:cli = @()
    Import-SaveFrom $notZip $true
    Check 'not a zip: refused the same way' ($script:said.Count -eq 1 -and -not $script:cli.Count)

    # Which tools ask for a preset: Load Save Preset alone.
    $calls = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.CommandAst] -and $n.GetCommandName() -eq 'Import-SaveFrom' }, $true))
    $byTool = @{}
    foreach ($c in $calls) {
        $p = $c.Parent
        while ($p -and -not ($p -is [Management.Automation.Language.FunctionDefinitionAst])) { $p = $p.Parent }
        $who = if ($p) { $p.Name } else { 'Import Save Folder' }
        $byTool[$who] = @($c.CommandElements | Select-Object -Skip 2 | ForEach-Object { $_.Extent.Text }) -join ' '
    }
    Check 'calls: Load-SavePreset passes $true' ($byTool['Load-SavePreset'] -eq '$true')
    Check 'calls: Import-Save passes no preset' ($byTool.ContainsKey('Import-Save') -and $byTool['Import-Save'] -eq '')
    Check 'calls: Import Save Folder passes no preset' ($byTool.ContainsKey('Import Save Folder') -and $byTool['Import Save Folder'] -eq '')
    Check 'calls: three in all' ($calls.Count -eq 3)
} finally {
    Remove-Item -LiteralPath $Root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($failed) { Write-Host "$failed failed"; exit 1 }
Write-Host 'all ok'
