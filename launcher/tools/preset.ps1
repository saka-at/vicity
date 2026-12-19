<#
.SYNOPSIS
    Checks the classic launcher's (release\vicity.ps1) Load Save Preset: a preset holds the story's slots only, so the
    player's profile (Player~, SettingsProfileSettings~) stays, the save there before is backed up first, and a zip
    that would unpack to more than a save holds is refused.

.DESCRIPTION
    Import-SaveFrom and Test-SaveZipSize are taken out of vicity.ps1 by its parser (the script itself is not run) and
    used on an install made under %TEMP%, with Show-Msg answered here. Exit code 0: every case holds. Windows
    PowerShell 5.1 or PowerShell 7.
#>
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$script = Join-Path $here '..\..\release\vicity.ps1'
$tokens = $null; $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile((Resolve-Path $script), [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw "vicity.ps1 does not parse: $($errors[0].Message)" }
foreach ($name in 'Import-SaveFrom', 'Test-SaveZipSize', 'Enter-Saves', 'Exit-Saves', 'Enter-SavesLock', 'Exit-SavesLock', 'Test-SavesPending') {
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
function Show-Msg($text, $buttons = 'OK', $icon = 'Information') { $script:said += [string]$text; 'OK' }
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
$slot = Join-Path $Root "data\$TitleId\saves\0009000000000001\00000000-0000-0000-0000-00007952987a"
function Put($name, $text) {
    New-Item -ItemType Directory -Force (Join-Path $slot $name) | Out-Null
    [IO.File]::WriteAllText((Join-Path $slot "$name\0"), $text)
}
function Get-Text($dir, $name) {
    $p = Join-Path $dir "$name\0"
    if (Test-Path -LiteralPath $p) { [IO.File]::ReadAllText($p) }
}
function Get-Backup { @(Get-ChildItem -LiteralPath (Join-Path $Root 'data') -Directory -Filter 'save-backup-*' -ErrorAction SilentlyContinue) }
try {
    Put 'SARC0001~mine' 'my story'
    Put 'Player~p' 'my profile'
    Put 'SettingsProfileSettings~s' 'my settings'
    $presets = Join-Path $Root 'saves\presets'
    New-Item -ItemType Directory -Force $presets | Out-Null
    $zip = Join-Path $presets 'chapter-3-car-service.zip'
    New-Zip $zip @{ 'saves/SARC0015~late/0' = 'preset story' }

    # Load Save Preset: the preset's story, the player's profile.
    $script:said = @()
    Import-SaveFrom $zip $false $true
    Check 'preset: story is the preset''s' ((Get-Text $slot 'SARC0015~late') -eq 'preset story')
    Check 'preset: own story replaced' (-not (Test-Path -LiteralPath (Join-Path $slot 'SARC0001~mine')))
    Check 'preset: profile kept' ((Get-Text $slot 'Player~p') -eq 'my profile')
    Check 'preset: settings profile kept' ((Get-Text $slot 'SettingsProfileSettings~s') -eq 'my settings')
    $b = Get-Backup
    Check 'preset: backed up first' ($b.Count -eq 1)
    $old = if ($b.Count) { Join-Path $b[0].FullName '00000000-0000-0000-0000-00007952987a' }
    Check 'preset: backup holds the old story and profile' ($old -and (Get-Text $old 'SARC0001~mine') -eq 'my story' -and (Get-Text $old 'Player~p') -eq 'my profile')
    Check 'preset: told' ($script:said.Count -eq 1 -and $script:said[0] -match '^Imported')
    $b | Remove-Item -Recurse -Force

    # A preset with a profile of its own: that one is taken.
    $full = Join-Path $presets 'full.zip'
    New-Zip $full @{ 'saves/SARC0002~x/0' = 'full story'; 'saves/Player~q/0' = 'preset profile' }
    Import-SaveFrom $full $false $true
    Check 'full preset: its profile' ((Get-Text $slot 'Player~q') -eq 'preset profile')
    Check 'full preset: no other profile added' (-not (Test-Path -LiteralPath (Join-Path $slot 'Player~p')))
    Get-Backup | Remove-Item -Recurse -Force

    # Too big to be a save: refused before anything changes.
    $many = Join-Path $presets 'many.zip'
    $files = @{}
    0..512 | ForEach-Object { $files["saves/SARC0003~y/v$_/0"] = 'x' }
    New-Zip $many $files
    Check 'size: 513 entries refused' (-not (Test-SaveZipSize $many))
    Check 'size: a save passes' (Test-SaveZipSize $zip)
    $script:said = @()
    Import-SaveFrom $many $false $true
    Check 'size: says why' ($script:said.Count -eq 1 -and $script:said[0] -match 'more than a save holds')
    Check 'size: nothing changed' ((Get-Text $slot 'Player~q') -eq 'preset profile' -and -not (Get-Backup).Count)
} finally {
    Remove-Item -LiteralPath $Root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($failed) { Write-Host "$failed failed"; exit 1 }
Write-Host 'all ok'
