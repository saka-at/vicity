# Exercise only the classic launcher's file policy in an isolated installation.
$ErrorActionPreference = 'Stop'
$file = (Resolve-Path (Join-Path $PSScriptRoot '..\..\release\vicity.ps1')).Path
$errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($file, [ref]$null, [ref]$errors)
if ($errors.Count) { throw $errors[0] }
foreach ($f in $ast.FindAll({
    param($n)
    $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -in 'Set-Vise','Get-Sha256','Test-ViseLink','Write-ViseFile','Install-ViseSource','Save-ViseRecord','Vise-Text','Get-ViseHashes','Initialize-Vise','Test-ViseCache','Move-ViseFile'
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
function Update-Vise($release) {
    if ($release -like "tags/*") { $script:namedCalls++ }
    $script:requested = $release
    if ($script:fixture) { Install-ViseSource $script:fixture $release.Substring(5) }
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
    if ((Initialize-Vise $false) -or $script:notice -ne 'Launch cancelled.') { throw 'Cancel failed' }
    $script:answer = 'Yes'
    $held = [IO.File]::Open($core, 'Open', 'Read', 'Read')
    try {
        if ((Initialize-Vise $false) -or $script:notice -notlike 'Launch stopped*') { throw 'Move did not stop safely' }
    } finally { $held.Dispose() }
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
    # Stop before every cache publication, including the index and marker.
    $writer = (Get-Command Write-ViseFile).ScriptBlock
    function Write-ViseFile($path, $source, $text) {
        if ($script:remaining -eq 0) { throw 'Interrupted' }
        $script:remaining--
        & $writer $path $source $text
        $script:lastWrite = $path
    }
    foreach ($cut in 0..7) {
        $marker = Join-Path $ViseDir 'version.txt'
        $before = [IO.File]::ReadAllText($marker)
        $next = "v8.0.$cut"
        foreach ($name in $table.Keys) { [IO.File]::WriteAllText((Join-Path $source $name), $next) }
        $script:remaining = $cut
        try { Install-ViseSource $source $next; throw 'Missing interruption' }
        catch { if ($_.Exception.Message -ne 'Interrupted') { throw } }
        if ([IO.File]::ReadAllText($marker) -ne $before) { throw "Early marker at $cut" }
        $script:remaining = 100
        Install-ViseSource $source $next
        if (!(Test-ViseCache) -or $script:lastWrite -ne $marker) { throw "Repair failed at $cut" }
    }
    foreach ($name in $table.Keys) { [IO.File]::WriteAllText((Join-Path $source $name), 'newer') }
    $cached = Join-Path $ViseDir 'vise_core.dll'
    [IO.File]::WriteAllText((Join-Path $source 'vise.ini'), 'new defaults')
    [IO.File]::WriteAllText((Join-Path $ViseDir 'vise.ini'), 'old defaults')
    [IO.File]::WriteAllText($cached, 'custom')
    if (Test-ViseCache) { throw 'Partial cache accepted' }
    Install-ViseSource $source 'later'
    if (!(Test-ViseCache)) { throw 'Incomplete repair' }
    if (!(Get-ChildItem (Join-Path $Root '.vicity-recovered') -Recurse -File | Where-Object { [IO.File]::ReadAllText($_.FullName) -eq 'custom' -and $_.FullName -like '*cache-*' })) { throw 'Lost cache edit' }
    $manifest = @(Get-ChildItem (Join-Path $Root '.vicity-recovered') -Filter '.vicity-cache.json' -Recurse -Force)
    if (!($manifest | Where-Object { (Get-Content -LiteralPath $_.FullName -Raw | ConvertFrom-Json).'vise.ini' })) { throw 'Cache defaults missing from recovery' }
    # Unrecorded install made by the old launcher. Use only a local fixture as the release.
    Set-Vise $true | Out-Null
    [IO.File]::Delete($record)
    [IO.File]::Delete((Join-Path $Root '.vicity-vise-source.json'))
    [IO.File]::WriteAllText((Join-Path $ViseDir 'version.txt'), 'v9.1.0')
    $script:fixture = $source
    $script:answer = 'No'
    $script:notice = ''
    Set-Vise $false | Out-Null
    if ($script:requested -ne 'tags/v9.1.0' -or $script:notice -or (Test-Path $core)) { throw 'Legacy release not adopted' }
    $script:fixture = $null
    $data = Join-Path $Bin 'vise-bundle.json'
    [IO.File]::WriteAllText($data, 'edit')
    Set-Vise $false | Out-Null
    if ($script:notice -or [IO.File]::ReadAllText($data) -ne 'edit') { throw 'JSON triggered a prompt' }
    Set-Vise $true | Out-Null
    if (!(Test-Path $core) -or [IO.File]::ReadAllText($data) -ne 'newer') { throw 'JSON blocked repair' }
    Set-Vise $false | Out-Null
    [IO.File]::WriteAllText($core, 'orphan')
    # Run the real gate message handler only in this scope and private fixture.
    & {
        $NoGui = $true
        $oldGate = $env:VICITY_GATE_SETTINGS
        $env:VICITY_GATE_SETTINGS = Join-Path $Root 'gate.ini'
        try {
            [IO.File]::WriteAllText($env:VICITY_GATE_SETTINGS, 'ModMenu=On')
            $msg = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Show-Msg' }, $true)
            . ([scriptblock]::Create($msg.Extent.Text))
            if (!(Initialize-Vise $true)) { throw 'Gate start blocked by unmanaged VISE' }
            $notice = [IO.File]::ReadAllText("$env:VICITY_GATE_SETTINGS.messages")
            if ($notice -notlike '*vise_core.dll*' -or [IO.File]::ReadAllText($core) -ne 'orphan') { throw 'Gate must warn and keep the original' }
        } finally { $env:VICITY_GATE_SETTINGS = $oldGate }
    }
    & {
        function Test-ViseLink($base, $name) { return $base -eq $Bin -and $name -like 'plugins/*' }
        $script:notice = ''
        Set-Vise $true | Out-Null
        if ($script:notice -notlike '*vise_core.dll*') { throw 'Linked plugins hid the unmanaged core warning' }
    }
    Set-Vise $true | Out-Null
    if ($script:notice -notlike '*Replace with the newest version this launcher has*' -or [IO.File]::ReadAllText($core) -ne 'orphan') { throw 'No replacement choice' }
    $script:answer = 'Yes'
    Set-Vise $true | Out-Null
    if ([IO.File]::ReadAllText($core) -ne 'newer') { throw 'Replacement failed' }
    if (!(Get-ChildItem (Join-Path $Root '.vicity-recovered') -Filter 'vise_core.dll' -Recurse | Where-Object { [IO.File]::ReadAllText($_.FullName) -eq 'orphan' })) { throw 'Original not kept' }
    Set-Vise $false | Out-Null
    [IO.File]::Delete($cached)
    [IO.File]::WriteAllText($core, 'orphan')
    Set-Vise $true | Out-Null
    if ($script:notice -notlike '*restart*' -or [IO.File]::ReadAllText($core) -ne 'orphan') { throw 'Missing cache must preserve the file and explain how to retry' }
    [IO.File]::Delete($core)
    $script:viseNamedChecked = $false
    $script:namedCalls = 0
    foreach ($attempt in 1..3) { Set-Vise $false | Out-Null }
    if ($script:namedCalls -ne 1) { throw 'Named release requested repeatedly' }
    if ((Set-Vise $true) -or (Test-Path $proxy)) { throw 'Partial installation' }
    [IO.File]::Delete((Join-Path $source 'plugins/vise-vfs.asi'))
    try { Install-ViseSource $source 'broken'; throw 'Invalid release accepted' }
    catch { if ($_.Exception.Message -notlike 'Incomplete release*') { throw } }
    if ([IO.File]::ReadAllText((Join-Path $ViseDir 'version.txt')) -ne 'v9.1.0') { throw 'Version advanced too early' }
    'Classic VISE ownership passed (On, Off, move, future, newer, deactivate)'
} finally {
    # Only the private GUID fixture created above.
    if ([IO.Path]::GetDirectoryName($Root) -ne [IO.Path]::GetTempPath().TrimEnd('\') -or (Split-Path $Root -Leaf) -notmatch '^[a-f0-9-]{36}$') { throw 'Unexpected fixture path' }
    [IO.Directory]::Delete($Root, $true)
}
