# Exercise only the classic launcher's file policy in an isolated installation.
$ErrorActionPreference = 'Stop'
$file = (Resolve-Path (Join-Path $PSScriptRoot '..\..\release\vicity.ps1')).Path
$errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($file, [ref]$null, [ref]$errors)
if ($errors.Count) { throw $errors[0] }
foreach ($f in $ast.FindAll({
    param($n)
    $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -in 'Set-Vise','Get-Sha256'
}, $true)) { . ([scriptblock]::Create($f.Extent.Text)) }
# Keep the standalone script's offline hashes aligned with the Rust index.
$index = Get-Content (Join-Path $PSScriptRoot '..\src-tauri\src\vise-hashes.json') -Raw | ConvertFrom-Json
$table = (Get-Command Set-Vise).ScriptBlock.Ast.Find({
    param($n)
    $n -is [Management.Automation.Language.HashtableAst]
}, $true).SafeGetValue()
foreach ($key in 'xinput1_4.dll','vise_core.dll','vise-bundle.json','plugins/vise-luau.asi','plugins/vise-menu.asi','plugins/vise-vfs.asi') {
    if (Compare-Object $index.$key $table[$key]) { throw "Classic hash list differs for $key" }
}
function Get-Vise { throw 'Unexpected download attempt' }
function Show-Msg($text) { $script:notice = $text }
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
    'Classic VISE ownership passed (On, Off)'
} finally {
    foreach ($path in $proxy, $core, $record) { [IO.File]::Delete($path) }
    [IO.Directory]::Delete($Bin)
    [IO.Directory]::Delete($Root)
}
