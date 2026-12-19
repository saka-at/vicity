<#
.SYNOPSIS
    Assembles ViCity's install package from the build outputs: the folder, its zip and SHA256SUMS.txt.

.DESCRIPTION
    Run from anywhere, after the two builds (from the repository's folder):

        cargo build --release -p vicity                         # target\release\vicity-engine.exe, target\shader-replace
        cd launcher; pnpm install; pnpm tauri build --no-bundle   # launcher\src-tauri\target\release\vicity.exe

        powershell -File tools\package\package.ps1 -Version 2026.12.10.1

    It writes into target\package (or -Out):
      vicity-v<version>\      the package's files, as an install has them
      vicity-v<version>.zip   the same files at the zip's top (what the launcher's updater installs)
      SHA256SUMS.txt        the zip's SHA-256 (the updater installs nothing without it)

    What goes in: the engine and its replacement shaders, the launcher, the classic launcher script, OptiScaler
    (release\optiscaler), the licence, version.txt, and the third-party runtime files listed in $Parts below. Those
    are not in the repository: each comes from its maker's own download at a pinned version and is checked against
    the SHA-256 written here before it is used; its licence goes into licenses\. Downloads are kept in
    target\package-downloads (or -Downloads) and checked again on every run.

    The package holds no game data and nothing a player makes: Test-Package fails the run when a file or folder
    that is not on the package's list is in it (saves, data, caches, logs, settings, dumps, captures).

    -FetchDxc only fetches the pinned shader compiler (dxc) and writes the path of dxc.exe, for the DXC variable
    of a build (apps\vicity\build.rs): the same compiler on every machine that builds a package.

    Windows PowerShell 5.1 or PowerShell 7.
#>
[CmdletBinding()]
param(
    # The release's version: two to four numbers (the launcher's updater reads them), e.g. 2026.12.10.1.
    [string]$Version,
    # Where the package, its zip and SHA256SUMS.txt are written. Default: target\package.
    [string]$Out,
    # The engine's build. Default: target\release\vicity-engine.exe.
    [string]$Engine,
    # The compiled replacement shaders. Default: target\shader-replace.
    [string]$ShaderReplace,
    # The launcher's build. Default: launcher\src-tauri\target\release\vicity.exe.
    [string]$Launcher,
    # The download cache. Default: target\package-downloads.
    [string]$Downloads,
    # Only fetch the pinned dxc and write the path of dxc.exe.
    [switch]$FetchDxc
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version 2.0
try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch { }
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem

# ---------- names (all in one place; the old names an install may still have are in update.rs and game.rs) ----------

# The engine's program, in bin\.
$EngineExe = 'vicity-engine.exe'
# The launcher's program, at the package's top (update.rs LAUNCHER).
$LauncherExe = 'vicity.exe'
# The launcher's build output (its [[bin]] name in launcher\src-tauri\Cargo.toml).
$LauncherBuild = 'vicity.exe'
# The classic launcher's script: the updater takes the folder that holds it as the package's root (update.rs
# package_root), and the launcher finds its install by it (game.rs find_root).
$ClassicScript = 'vicity.ps1'
$ClassicIcon = 'vicity.ico'
# The classic launcher's script before the rename to ViCity, shipped as a script that starts vicity.ps1: unpacked over
# an install from before the rename, every shortcut, pin and 'jaxe Launcher.cmd' of it starts the new launcher at once
# (which then takes the rest over). Its text is OLD_SCRIPT_TEXT in launcher\src-tauri\src\names.rs, byte for byte.
$OldScript = 'jaxe.ps1'
# The zip's name: <prefix><version>.zip (update.rs PACKAGE_PREFIX).
$PackagePrefix = 'vicity-v'
# The checksum file published beside the zip (update.rs SUMS).
$SumsFile = 'SHA256SUMS.txt'
$NoticesFile = 'THIRD-PARTY-NOTICES.txt'

# ---------- third-party files (each pinned: its download's SHA-256 and every file's own) ----------

# Url: the maker's own download at a fixed version. Sha256: of that download. Files: [entry in the download (zip,
# nupkg, vsix), place in the package, SHA-256 of the file]; a download that is the file itself has entry ''.
# Licence: [entry, place, SHA-256] of the licence text the maker ships, put into licenses\.
$Parts = @(
    [ordered]@{
        Name = 'Direct3D 12 Agility SDK runtime'; By = 'Microsoft'; Version = '1.620.2'
        Why = 'bin\D3D12: the D3D12 runtime vicity-engine.exe asks for (apps\vicity\src\agility.rs); without it no device is made'
        Licence = 'Microsoft DirectX licence (licenses\DirectX-AgilitySDK-LICENSE.txt); the files are on the package''s own list of distributable files'
        Downloads = @(
            [ordered]@{
                Url = 'https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.d3d12/1.620.2/microsoft.direct3d.d3d12.1.620.2.nupkg'
                Sha256 = '70489669c2bbeaf318b62d72b0ac3e753d521387bfc848c9763791c4e920bfcc'
                Files = @(
                    @('build/native/bin/x64/D3D12Core.dll', 'bin/D3D12/D3D12Core.dll', '70a6d47d335b4a15180544c01a35b84474522a369dc582d85fe057313a3aeaa0'),
                    @('build/native/bin/x64/d3d12SDKLayers.dll', 'bin/D3D12/d3d12SDKLayers.dll', '3140822f550003d322b0a0681e0c40af7364c561296a1d7eeb96b3258c9cd32d'),
                    @('LICENSE.txt', 'licenses/DirectX-AgilitySDK-LICENSE.txt', 'c30b054818f141f016901bbb6260069bed3bdb0ee30bbad52f389258ec1a50af'),
                    @('distributable files.txt', 'licenses/DirectX-AgilitySDK-distributable-files.txt', '18be111795af241547e17596a010cb7606aa8670d9a26096425ba46a0f76ef9e')
                )
            }
        )
    },
    [ordered]@{
        Name = 'AMD FidelityFX SDK runtime (FSR upscaling and frame generation)'; By = 'AMD'; Version = 'FidelityFX SDK v2.4.0 (loader 2.3.0, upscaler 4.1.2, frame generation 4.0.2)'
        Why = 'bin\fsr: loaded through VICITY_FSR_PATH (crates\vicity-gpu\src\ffx.rs); OptiScaler uses them too'
        Licence = 'AMD FidelityFX SDK licence: binary redistribution allowed, with its notice (licenses\FidelityFX-SDK-license.md)'
        # The SDK's signed binaries, in its repository at the commit of tag v2.4.0 (Kits/FidelityFX/signedbin).
        Downloads = @(
            [ordered]@{
                Url = 'https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/signedbin/amd_fidelityfx_loader_dx12.dll'
                Sha256 = 'e2191d3c0828be45eb8affd4e3ec0378f2293adc345b772a7170edcf3b021ecb'
                Files = @(, @('', 'bin/fsr/amd_fidelityfx_loader_dx12.dll', 'e2191d3c0828be45eb8affd4e3ec0378f2293adc345b772a7170edcf3b021ecb'))
            },
            [ordered]@{
                Url = 'https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/signedbin/amd_fidelityfx_upscaler_dx12.dll'
                Sha256 = 'aad4fccccb29084a655f9a4f9f613bd22c8c03fb4a0f8840148cc6543b4ccace'
                Files = @(, @('', 'bin/fsr/amd_fidelityfx_upscaler_dx12.dll', 'aad4fccccb29084a655f9a4f9f613bd22c8c03fb4a0f8840148cc6543b4ccace'))
            },
            [ordered]@{
                Url = 'https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/signedbin/amd_fidelityfx_framegeneration_dx12.dll'
                Sha256 = 'e6843252f58b0341a0d80f6a20bc0d840643ee95bc48c22cac08745344577bb6'
                Files = @(, @('', 'bin/fsr/amd_fidelityfx_framegeneration_dx12.dll', 'e6843252f58b0341a0d80f6a20bc0d840643ee95bc48c22cac08745344577bb6'))
            },
            [ordered]@{
                Url = 'https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/license.md'
                Sha256 = '32357259b965d6a8001e9e508ba60eda6034027c5923a7d226ffbaff813c2bfb'
                Files = @(, @('', 'licenses/FidelityFX-SDK-license.md', '32357259b965d6a8001e9e508ba60eda6034027c5923a7d226ffbaff813c2bfb'))
            }
        )
    },
    [ordered]@{
        Name = 'SDL3'; By = 'the SDL project'; Version = '3.4.20'
        Why = 'bin\SDL3.dll: host game pads (crates\vicity-hle\src\modules\gameinput\sdl.rs)'
        Licence = 'zlib licence (licenses\SDL3-LICENSE.txt)'
        Downloads = @(
            [ordered]@{
                Url = 'https://github.com/libsdl-org/SDL/releases/download/release-3.4.20/SDL3-3.4.20-win32-x64.zip'
                Sha256 = '368bed8b24e44ad9ea372990814f2343fcfb9e468abb7f8f4a3bc146c7304752'
                Files = @(
                    @('SDL3.dll', 'bin/SDL3.dll', '66844f10251cc1c10619ed5d8e4e3224f564900ee6d69ba87d63de782addae40'),
                    @('LICENSE.txt', 'licenses/SDL3-LICENSE.txt', '1c040b8271b37e5076359f8fd54240e371114112924d2df81ef87c7d6a1dfdfd')
                )
            }
        )
    },
    [ordered]@{
        Name = 'Microsoft Visual C++ runtime'; By = 'Microsoft'; Version = '14.50.35719 (Visual Studio 2026, Microsoft.VC145.CRT)'
        Why = 'bin\: vicity-engine.exe and the FidelityFX files import msvcp140.dll, vcruntime140.dll and vcruntime140_1.dll; beside vicity-engine.exe a PC without the Visual C++ Redistributable runs it too'
        Licence = 'Visual Studio "Distributable Code" (app-local copies of the VC\Redist files are allowed); see licenses\VC-Runtime-NOTICE.txt'
        # Visual Studio's own package of the redistributable files (Microsoft.VC.14.50.18.0.CRT.Redist.X64.base),
        # as Visual Studio 2026's channel manifest lists it with this SHA-256.
        Downloads = @(
            [ordered]@{
                Url = 'https://download.visualstudio.microsoft.com/download/pr/a424e95b-20f6-4af6-844f-9d9a806080a7/a4ab48822362df6e478eb4ed33bf825a07a6faacd6879c1e3d59929cd38b984b/Microsoft.VC.14.50.18.0.CRT.Redist.X64.base.vsix'
                Sha256 = 'a4ab48822362df6e478eb4ed33bf825a07a6faacd6879c1e3d59929cd38b984b'
                Files = @(
                    @('Contents/VC/Redist/MSVC/14.50.35710/x64/Microsoft.VC145.CRT/msvcp140.dll', 'bin/msvcp140.dll', 'def46aa6a8f72f27bafac0c43334419486a4d1dcdb6c479a8ef7034b3e1fa4cb'),
                    @('Contents/VC/Redist/MSVC/14.50.35710/x64/Microsoft.VC145.CRT/vcruntime140.dll', 'bin/vcruntime140.dll', '184146852727a9db4eea06178716bec3cdbb1015c911f6b0f915b184ad7775b2'),
                    @('Contents/VC/Redist/MSVC/14.50.35710/x64/Microsoft.VC145.CRT/vcruntime140_1.dll', 'bin/vcruntime140_1.dll', 'e6bfb3662ab4b1969a73441dbe35c96d51441b6bff8cf1fe7430bd5b246ca605')
                )
            }
        )
        # The download has no licence text of its own: this notice names the terms.
        Notice = @{
            To = 'licenses/VC-Runtime-NOTICE.txt'
            Text = @'
Microsoft Visual C++ runtime (msvcp140.dll, vcruntime140.dll, vcruntime140_1.dll), version 14.50.35719.

These files are Microsoft's "Distributable Code" of Visual Studio: the files of VC\Redist\MSVC\<version>\x64\
Microsoft.VC145.CRT may be distributed with an application, in its own folder. The terms are those of the Visual
Studio licence and the list "Distributable Code for Visual Studio 2026":
https://learn.microsoft.com/visualstudio/releases/2026/redistribution

Taken unchanged from Visual Studio's package Microsoft.VC.14.50.18.0.CRT.Redist.X64.base (see THIRD-PARTY-NOTICES.txt
for its address and the SHA-256 of each file). Copyright (c) Microsoft Corporation.
'@
        }
    }
)

# The shader compiler for the build (not packaged): DirectX Shader Compiler v1.9.2602, the same dxc 1.9.2602.17 the
# Windows SDK 10.0.26100 brings, from Microsoft's release on GitHub.
$Dxc = [ordered]@{
    Url = 'https://github.com/microsoft/DirectXShaderCompiler/releases/download/v1.9.2602/dxc_2026_02_20.zip'
    Sha256 = 'a1e89031421cf3c1fca6627766ab3020ca4f962ac7e2caa7fab2b33a8436151e'
    Files = @('bin/x64/dxc.exe', 'bin/x64/dxcompiler.dll', 'bin/x64/dxil.dll')
    Folder = 'dxc-1.9.2602'
}

# ---------- what the package may hold ----------

# Its top: nothing else. bin\: nothing else. Everything a player makes (vicity.ini, data, saves, mods, cache, logs,
# bindings.ini, the shader pack) and everything the launcher downloads at Play (VISE, sixm, DLSS, XeSS, ANR,
# ultrawide) stays out.
$AllowedTop = @($LauncherExe, $ClassicScript, $OldScript, $ClassicIcon, 'LICENSE', 'version.txt', $NoticesFile, 'bin', 'optiscaler', 'licenses')
$AllowedBin = @($EngineExe, 'SDL3.dll', 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll', 'D3D12', 'fsr', 'shader-replace')
# Never anywhere in it, whatever the lists above say: game data, player data, logs, dumps, captures, source markers.
$ForbiddenNames = @('saves', 'data', 'cache', 'cache-pack', 'logs', 'mods', 'hashes.txt', 'vicity.ini', 'jaxe.ini', 'bindings.ini',
    'winpos.json', 'profiles.json', '.vicity-root', '.jaxe-root', '.vicity-update', 'MicrosoftGame.Config', 'e', 'vise', 'vise-scripts',
    'sixm', 'dlss', 'xess', 'ultrawide', 'plugins', 'profiles', 'scripts')
$ForbiddenExtensions = @('.log', '.dmp', '.mdmp', '.jxcap', '.pdb', '.part', '.tmp', '.rpf', '.xvd', '.xvc', '.msixvc', '.bk2', '.ini.bak')
# OptiScaler's own folder keeps its layout (release\optiscaler, as OptiScaler ships it), so the name rules for
# folders apply outside it.
$NameRulesSkip = @('optiscaler')
# No single file is larger than this (the biggest, the FSR upscaler, is 58 MB): a game archive would be.
$MaxFile = 200MB

# ---------- helpers ----------

$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path

function Get-Sha([string]$path) { (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant() }

# A download, kept in $Downloads under its SHA-256: fetched when missing or different, then checked.
function Get-Pinned([string]$url, [string]$sha) {
    $name = [IO.Path]::GetFileName(([Uri]$url).AbsolutePath)
    $dest = Join-Path $Downloads ("{0}-{1}" -f $sha.Substring(0, 16), $name)
    if ((Test-Path -LiteralPath $dest) -and (Get-Sha $dest) -eq $sha) { return $dest }
    $part = "$dest.part"
    for ($try = 1; ; $try++) {
        try {
            # To the error stream: -FetchDxc's output is the path alone.
            [Console]::Error.WriteLine("  downloading $url")
            Invoke-WebRequest -Uri $url -OutFile $part -UseBasicParsing -MaximumRedirection 5 -TimeoutSec 600 -Headers @{ 'User-Agent' = 'vicity-package' }
            break
        } catch {
            if ($try -ge 3) { throw "Download failed: $url ($($_.Exception.Message))" }
            Start-Sleep -Seconds (5 * $try)
        }
    }
    $got = Get-Sha $part
    if ($got -ne $sha) {
        Remove-Item -LiteralPath $part -Force
        throw "The download is not the pinned file: $url has SHA-256 $got, expected $sha. Nothing was packaged from it."
    }
    Move-Item -LiteralPath $part -Destination $dest -Force
    $dest
}

# One entry of a zip (nupkg, vsix) written to $to and checked against $sha ($sha '' skips the check).
function Expand-Entry([string]$zip, [string]$entry, [string]$to, [string]$sha) {
    New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
    $z = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $e = @($z.Entries | Where-Object { $_.FullName -eq $entry -or [Uri]::UnescapeDataString($_.FullName) -eq $entry })
        if ($e.Count -ne 1) { throw "$([IO.Path]::GetFileName($zip)) has no single entry $entry" }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($e[0], $to, $true)
    } finally { $z.Dispose() }
    if ($sha -and (Get-Sha $to) -ne $sha) { throw "$entry of $([IO.Path]::GetFileName($zip)) is not the pinned file (SHA-256 $(Get-Sha $to), expected $sha)" }
}

function Resolve-Default([string]$value, [string]$default) {
    if ($value) { (Resolve-Path -LiteralPath $value).Path } else { Join-Path $Repo $default }
}

# ---------- -FetchDxc ----------

if (-not $Downloads) { $Downloads = Join-Path $Repo 'target\package-downloads' }
New-Item -ItemType Directory -Force $Downloads | Out-Null
$Downloads = (Resolve-Path -LiteralPath $Downloads).Path

if ($FetchDxc) {
    $zip = Get-Pinned $Dxc.Url $Dxc.Sha256
    $dir = Join-Path $Downloads $Dxc.Folder
    foreach ($f in $Dxc.Files) { Expand-Entry $zip $f (Join-Path $dir ([IO.Path]::GetFileName($f))) '' }
    Write-Output (Join-Path $dir 'dxc.exe')
    return
}

# ---------- the package ----------

if ($Version -notmatch '^[0-9]{1,9}(\.[0-9]{1,9}){1,3}$') { throw "-Version must be two to four numbers, e.g. 2026.12.10.1 (got '$Version')." }
$Engine = Resolve-Default $Engine "target\release\$EngineExe"
$ShaderReplace = Resolve-Default $ShaderReplace 'target\shader-replace'
$Launcher = Resolve-Default $Launcher "launcher\src-tauri\target\release\$LauncherBuild"
if (-not $Out) { $Out = Join-Path $Repo 'target\package' }
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path -LiteralPath $Out).Path
foreach ($p in $Engine, $Launcher) { if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { throw "Not built: $p" } }
if (-not (Test-Path -LiteralPath $ShaderReplace -PathType Container)) { throw "Not built: $ShaderReplace (cargo build --release -p vicity writes it)" }

# A build with the diagnostics feature compiles the shaders with its defines (apps\vicity\build.rs): not for players.
$stamp = "$ShaderReplace.defines"
if ((Test-Path -LiteralPath $stamp) -and (Get-Content -LiteralPath $stamp | Where-Object { $_.Trim() })) {
    throw "The replacement shaders in $ShaderReplace were compiled for a diagnostics build (${stamp}: $((Get-Content -LiteralPath $stamp) -join ', ')). Build without features."
}

$name = "$PackagePrefix$Version"
$pkg = Join-Path $Out $name
$zipPath = Join-Path $Out "$name.zip"
$sumsPath = Join-Path $Out $SumsFile
foreach ($p in $pkg, $zipPath, $sumsPath) { if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Recurse -Force } }
New-Item -ItemType Directory -Force $pkg | Out-Null
Write-Host "Package $name in $Out"

function Copy-To([string]$from, [string]$rel) {
    $to = Join-Path $pkg $rel
    New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
    Copy-Item -LiteralPath $from -Destination $to -Force
}

# From the repository.
Copy-To (Join-Path $Repo "release\$ClassicScript") $ClassicScript
Copy-To (Join-Path $Repo "release\$ClassicIcon") $ClassicIcon
$namesRs = [IO.File]::ReadAllText((Join-Path $Repo 'launcher\src-tauri\src\names.rs'))
$m = [regex]::Match($namesRs, 'pub const OLD_SCRIPT_TEXT: &str = "((?:[^"\\]|\\.)*)"')
if (-not $m.Success) { throw "launcher\src-tauri\src\names.rs has no OLD_SCRIPT_TEXT" }
$OldScriptText = $m.Groups[1].Value.Replace('\r', "`r").Replace('\n', "`n")
[IO.File]::WriteAllText((Join-Path $pkg $OldScript), $OldScriptText, (New-Object Text.ASCIIEncoding))
Copy-To (Join-Path $Repo 'LICENSE') 'LICENSE'
$opti = Join-Path $Repo 'release\optiscaler'
foreach ($f in Get-ChildItem -LiteralPath $opti -Recurse -File) {
    Copy-To $f.FullName ('optiscaler\' + $f.FullName.Substring($opti.Length + 1))
}

# The builds.
Copy-To $Engine "bin\$EngineExe"
Copy-To $Launcher $LauncherExe
# Exactly the compiled replacements of today's sources (shaders\replace, its vignette\): a file the folder still
# has from a source since removed stays out, a missing one fails.
$sources = Join-Path $Repo 'shaders\replace'
$shaderCount = 0
foreach ($sub in '', 'vignette') {
    $src = if ($sub) { Join-Path $sources $sub } else { $sources }
    if (-not (Test-Path -LiteralPath $src)) { continue }
    foreach ($f in Get-ChildItem -LiteralPath $src -File) {
        $built = switch ($f.Extension) { '.hlsl' { $f.BaseName + '.dxil' } { $_ -in '.views', '.interface' } { $f.Name } default { $null } }
        if (-not $built) { continue }
        $rel = if ($sub) { Join-Path $sub $built } else { $built }
        $from = Join-Path $ShaderReplace $rel
        if (-not (Test-Path -LiteralPath $from -PathType Leaf)) { throw "Missing compiled shader: $from (its source: $($f.FullName))" }
        Copy-To $from "bin\shader-replace\$rel"
        $shaderCount++
    }
}
Write-Host "  $shaderCount files of bin\shader-replace"

# The third-party files.
$notice = New-Object System.Text.StringBuilder
[void]$notice.AppendLine('Third-party files in this package')
[void]$notice.AppendLine('==================================')
[void]$notice.AppendLine('')
[void]$notice.AppendLine('ViCity itself is licensed under the GNU General Public License v3.0 or later (LICENSE). The files below are')
[void]$notice.AppendLine('not built from its source: each comes unchanged from its maker''s own download at a fixed version, checked')
[void]$notice.AppendLine('against the SHA-256 given here when the package was made, and keeps its own licence (in licenses\).')
[void]$notice.AppendLine('OptiScaler (optiscaler\) comes from ViCity''s repository: optiscaler\version.txt and')
[void]$notice.AppendLine('optiscaler\Licenses name it. Parts the launcher downloads when a setting needs them (the mod menu,')
[void]$notice.AppendLine('multiplayer, DLSS, XeSS, ANR, ultrawide) are not in this package.')
foreach ($part in $Parts) {
    Write-Host "  $($part.Name) $($part.Version)"
    [void]$notice.AppendLine('')
    [void]$notice.AppendLine("$($part.Name), $($part.Version), by $($part.By)")
    [void]$notice.AppendLine("  Used for: $($part.Why)")
    [void]$notice.AppendLine("  Licence:  $($part.Licence)")
    foreach ($d in $part.Downloads) {
        $file = Get-Pinned $d.Url $d.Sha256
        [void]$notice.AppendLine("  From:     $($d.Url)")
        [void]$notice.AppendLine("            SHA-256 $($d.Sha256)")
        foreach ($f in $d.Files) {
            $to = Join-Path $pkg ($f[1] -replace '/', '\')
            if ($f[0]) { Expand-Entry $file $f[0] $to $f[2] }
            else {
                New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
                Copy-Item -LiteralPath $file -Destination $to -Force
                if ((Get-Sha $to) -ne $f[2]) { throw "$to is not the pinned file" }
            }
            [void]$notice.AppendLine(("    {0,-50} SHA-256 {1}" -f ($f[1] -replace '/', '\'), $f[2]))
        }
    }
    if ($part.Contains('Notice')) {
        $to = Join-Path $pkg ($part.Notice.To -replace '/', '\')
        New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
        [IO.File]::WriteAllText($to, ($part.Notice.Text -replace "`r?`n", "`r`n") + "`r`n", (New-Object Text.UTF8Encoding $false))
    }
}
[IO.File]::WriteAllText((Join-Path $pkg $NoticesFile), ($notice.ToString() -replace "`r?`n", "`r`n"), (New-Object Text.UTF8Encoding $false))
# The version as the launchers read it (game.rs version, vicity.ps1): the numbers alone, no line end.
[IO.File]::WriteAllText((Join-Path $pkg 'version.txt'), $Version, (New-Object Text.ASCIIEncoding))

# ---------- the check: only what belongs in a package ----------

function Test-Package([string]$dir) {
    $bad = New-Object System.Collections.Generic.List[string]
    foreach ($i in Get-ChildItem -LiteralPath $dir -Force) {
        if ($AllowedTop -notcontains $i.Name) { $bad.Add("$($i.Name) (not on the package's list)") }
    }
    $binDir = Join-Path $dir 'bin'
    if (Test-Path -LiteralPath $binDir) {
        foreach ($i in Get-ChildItem -LiteralPath $binDir -Force) {
            if ($AllowedBin -notcontains $i.Name) { $bad.Add("bin\$($i.Name) (not on the package's list)") }
        }
    }
    foreach ($i in Get-ChildItem -LiteralPath $dir -Recurse -Force) {
        $rel = $i.FullName.Substring($dir.Length + 1)
        $inside = $NameRulesSkip | Where-Object { $rel.StartsWith("$_\", [StringComparison]::OrdinalIgnoreCase) }
        if (($i.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { $bad.Add("$rel (a link)"); continue }
        if (-not $inside -and $ForbiddenNames -contains $i.Name) { $bad.Add("$rel (game or player data, or a download of the launcher)") }
        foreach ($x in $ForbiddenExtensions) { if ($i.Name.EndsWith($x, [StringComparison]::OrdinalIgnoreCase)) { $bad.Add("$rel (a $x file)") } }
        if ($i.Name -match '[\x00-\x1f<>:"|?*~]' -or $i.Name -match '[. ]$') { $bad.Add("$rel (a name the updater refuses)") }
        if (-not $i.PSIsContainer -and $i.Length -gt $MaxFile) { $bad.Add("$rel ($([math]::Round($i.Length / 1MB)) MB: larger than any file of a package)") }
    }
    if ([IO.File]::ReadAllText((Join-Path $dir $OldScript)) -cne $OldScriptText) { $bad.Add("$OldScript (not OLD_SCRIPT_TEXT of names.rs)") }
    foreach ($need in @($LauncherExe, $ClassicScript, $OldScript, 'version.txt', 'LICENSE', "bin\$EngineExe", 'bin\D3D12\D3D12Core.dll', 'bin\fsr\amd_fidelityfx_loader_dx12.dll', 'bin\shader-replace')) {
        if (-not (Test-Path -LiteralPath (Join-Path $dir $need))) { $bad.Add("$need is missing") }
    }
    if ($bad.Count) { throw "The package has what it must not have, or misses what it needs:`n  $($bad -join "`n  ")" }
}
Test-Package $pkg
Write-Host '  checked: only the package''s own files'

# ---------- the zip and its checksum ----------

# The files at the zip's top (no folder around them), '/' between names, in a fixed order, no folder entries.
$files = @(Get-ChildItem -LiteralPath $pkg -Recurse -File | Sort-Object { $_.FullName.Substring($pkg.Length + 1).ToLowerInvariant() })
$zip = [IO.Compression.ZipFile]::Open($zipPath, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($f in $files) {
        $entry = $f.FullName.Substring($pkg.Length + 1).Replace('\', '/')
        [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $f.FullName, $entry, [IO.Compression.CompressionLevel]::Optimal)
    }
} finally { $zip.Dispose() }
$check = [IO.Compression.ZipFile]::OpenRead($zipPath)
try { if ($check.Entries.Count -ne $files.Count) { throw "The zip has $($check.Entries.Count) entries, the package $($files.Count) files." } } finally { $check.Dispose() }
$zipSha = Get-Sha $zipPath
[IO.File]::WriteAllText($sumsPath, "$zipSha  $name.zip`n", (New-Object Text.ASCIIEncoding))
Write-Host ("  {0}.zip: {1} files, {2} MB, SHA-256 {3}" -f $name, $files.Count, ((Get-Item -LiteralPath $zipPath).Length / 1MB).ToString('F1', [cultureinfo]::InvariantCulture), $zipSha)
