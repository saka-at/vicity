# Exercise only the classic launcher's file policy in an isolated installation.
$ErrorActionPreference = 'Stop'
$file = (Resolve-Path (Join-Path $PSScriptRoot '..\..\release\vicity.ps1')).Path
$errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($file, [ref]$null, [ref]$errors)
if ($errors.Count) { throw $errors[0] }
foreach ($f in $ast.FindAll({
    param($n)
    $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -in 'Set-Vise','Get-Sha256','Test-ViseLink','Write-ViseFile','Install-ViseSource','Save-ViseRecord','Vise-Text','Get-ViseHashes'
}, $true)) { . ([scriptblock]::Create($f.Extent.Text)) }
# Keep the standalone script's offline hashes aligned with the Rust index.
$index = Get-Content (Join-Path $PSScriptRoot '..\src-tauri\src\vise-hashes.json') -Raw | ConvertFrom-Json
$table = (Get-Command Get-ViseHashes).ScriptBlock.Ast.Find({
    param($n)
    $n -is [Management.Automation.Language.HashtableAst]
}, $true).SafeGetValue()
foreach ($key in 'xinput1_4.dll','vise_core.dll','vise-bundle.json','plugins/vise-luau.asi','plugins/vise-menu.asi','plugins/vise-vfs.asi') {
    if (Compare-Object $index.$key $table[$key]) { throw "Classic hash list differs for $key" }
}
function Get-Vise { throw 'Unexpected download attempt' }
$script:answer = 'No'
function Show-Msg($text, $buttons) {
    $script:notice = $text
    if ($buttons -eq 'YesNoCancel') { return $script:answer }
}
$Root = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
$Bin = Join-Path $Root 'bin'
$proxy = Join-Path $Bin 'xinput1_4.dll'
$core = Join-Path $Bin 'vise_core.dll'
$record = Join-Path $Root '.vicity-vise.json'
[IO.Directory]::CreateDirectory($Bin) | Out-Null
try {
    [IO.File]::WriteAllText($proxy, 'known')
    [IO.File]::WriteAllText($core, 'custom')
    @{'xinput1_4.dll' = (Get-Sha256 $proxy); 'vise_core.dll' = 'old'} | ConvertTo-Json | Set-Content $record
    foreach ($on in $true, $false) {
        $script:notice = ''
        Set-Vise $on | Out-Null
        if ($script:notice -notlike '*vise_core.dll*') { throw 'Missing warning' }
        if ([IO.File]::ReadAllText($core) -ne 'custom') { throw 'Lost custom core' }
        if ([IO.File]::Exists($proxy) -ne $on) { throw 'Wrong proxy state' }
    }
    if ($script:notice -notlike '*multiplayer*' -or $script:notice -notlike '*Start anyway*') { throw 'No pre-launch choice' }
    $script:answer = 'Cancel'
    try { Set-Vise $false | Out-Null; throw 'Unexpected start' } catch { if ($_.Exception.Message -ne 'Cancelled') { throw } }
    $script:answer = 'Yes'
    Set-Vise $false | Out-Null
    $saved = @(Get-ChildItem (Join-Path $Root '.vicity-recovered') -File -Recurse)
    if ($saved.Count -ne 1 -or [IO.File]::ReadAllText($saved[0].FullName) -ne 'custom' -or [IO.File]::Exists($core)) { throw 'Move aside failed' }
    $ViseDir = Join-Path $Root 'vise'
    $source = Join-Path $Root 'verified'
    function Get-Vise { return $true }
    function robocopy { }
    foreach ($tag in 'future','newer') {
        foreach ($name in $table.Keys) {
            $p = Join-Path $source $name
            [IO.Directory]::CreateDirectory((Split-Path $p)) | Out-Null
            [IO.File]::WriteAllText($p, $tag)
        }
        Install-ViseSource $source $tag
        $script:notice = ''
        foreach ($pass in 1,2) {
            Set-Vise $true | Out-Null
            $live = [IO.File]::ReadAllText($record) | ConvertFrom-Json
            foreach ($name in $table.Keys) {
                if ($live.$name -ne (Get-Sha256 (Join-Path $source $name)) -or [IO.File]::ReadAllText((Join-Path $Bin $name)) -ne $tag) { throw "Missed $tag $name" }
            }
            if ($script:notice) { throw $script:notice }
        }
    }
    Set-Vise $false | Out-Null
    foreach ($name in $table.Keys) {
        if (Test-Path -LiteralPath (Join-Path $Bin $name)) { throw "Still active: $name" }
    }
    $cached = Join-Path $ViseDir 'vise_core.dll'
    [IO.File]::WriteAllText($cached, 'custom')
    try { Install-ViseSource $source 'later'; throw 'Unexpected cache replacement' }
    catch { if ($_.Exception.Message -notlike 'Unrecognized VISE cache*') { throw } }
    if ([IO.File]::ReadAllText($cached) -ne 'custom') { throw 'Lost custom cache file' }
    'Classic VISE ownership passed (On, Off, move, future, newer, deactivate)'
} finally {
    # Only the private GUID fixture created above.
    if ([IO.Path]::GetDirectoryName($Root) -ne [IO.Path]::GetTempPath().TrimEnd('\') -or (Split-Path $Root -Leaf) -notmatch '^[a-f0-9-]{36}$') { throw 'Unexpected fixture path' }
    [IO.Directory]::Delete($Root, $true)
}
