<#
.SYNOPSIS
    Checks the classic launcher's (release\vicity.ps1) per-card defaults in Get-Launch: the shader options
    (VICITY_SHADER_OPT: 1011967 on RDNA4, 196863 on every other AMD card, 200959 on NVIDIA and Intel), the global
    barrier merging off on RX 6000 and RX 7000 (VICITY_BARRIER_DEDUP=0), the alias pool kept apart on cards with
    16 GB or more (VICITY_ALIAS_SHARE=0) and card memory aimed at 88% of the budget on cards under 12 GB
    (VICITY_VRAM_TARGET_PCT=88); and that a value in Extra wins over each.

.DESCRIPTION
    Get-Launch, the functions and tables it uses, and Get-Hardware's reading of the card's generation from its name
    are taken out of vicity.ps1 by its parser (the script itself is not run). The Tauri launcher's tests
    (src-tauri/src/launch.rs) check the same cases, and tools\parity.ps1 compares the two. Exit code 0: every case
    holds. Windows PowerShell 5.1 or PowerShell 7.
#>
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$script = Join-Path $here '..\..\release\vicity.ps1'
$tokens = $null; $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile((Resolve-Path $script), [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw "vicity.ps1 does not parse: $($errors[0].Message)" }
foreach ($name in 'Remove-Star', 'Get-Profile', 'Get-ThemeHex', 'Get-UltrawideSize', 'Get-SwitchName', 'Get-Launch') {
    $f = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }.GetNewClosure(), $true)
    if (-not $f) { throw "vicity.ps1 has no $name" }
    . ([scriptblock]::Create($f.Extent.Text))
}
foreach ($a in $ast.EndBlock.Statements | Where-Object { $_ -is [Management.Automation.Language.AssignmentStatementAst] }) {
    if ($a.Left.Extent.Text -in '$GameKeys', '$HighGame', '$LowGame', '$UltraGame', '$PresetGame', '$Defaults') { . ([scriptblock]::Create($a.Extent.Text)) }
}
# Get-Hardware's `$gen = switch -Regex ($name) { ... }`, as it is, for a card's name.
$hwFn = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Get-Hardware' }, $true)
$genAst = $hwFn.Find({ param($n) $n -is [Management.Automation.Language.AssignmentStatementAst] -and $n.Left.Extent.Text -eq '$gen' }, $true)
if (-not $genAst) { throw 'Get-Hardware reads no $gen' }
$genFrom = [scriptblock]::Create("param(`$name) $($genAst.Extent.Text); `$gen")

$Root = Join-Path $env:TEMP "vicity-card-defaults-ps-$PID"
New-Item -ItemType Directory -Force $Root | Out-Null
Set-Content -LiteralPath (Join-Path $Root 'version.txt') -Value '2026.12.15.1'
$UwDll = 'C:\vicity\ultrawide\ultrawide-mod.dll'

$failed = 0
function Check($what, $ok) {
    if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:failed++ }
}
# The environment's value of $key for a card named $gpu with $vram GB and $extra in Extra ($null: not set).
function Get-CardEnv($gpu, $vram, $extra, $key) {
    $hw = [pscustomobject]@{ Gpu = $gpu; Gen = (& $genFrom $gpu); Rtx = [bool]($gpu -match 'RTX'); VramGB = $vram; RamGB = 32; Threads = 16; Hz = 60; ModeHeight = 1440 }
    $s = [ordered]@{}; foreach ($k in $Defaults.Keys) { $s[$k] = $Defaults[$k] }
    $s.Extra = $extra
    $e = (Get-Launch $hw $s).Env
    if ($e.Contains($key)) { [string]$e[$key] } else { $null }
}

$rdna4 = 'AMD Radeon RX 9070 XT', 'AMD Radeon RX 9070', 'AMD Radeon RX 9060 XT', 'AMD Radeon AI PRO R9700'
$rdna3 = 'AMD Radeon RX 7900 XTX', 'AMD Radeon RX 7800 XT', 'AMD Radeon RX 7600'
$rdna2 = 'AMD Radeon RX 6800 XT', 'AMD Radeon RX 6750 XT', 'AMD Radeon RX 6600'
$otherAmd = 'AMD Radeon 890M Graphics', 'AMD Radeon 8060S Graphics', 'AMD Radeon RX 5700 XT', 'AMD Radeon RX Vega 64'
$notAmd = 'NVIDIA GeForce RTX 5090', 'NVIDIA GeForce RTX 5050', 'NVIDIA GeForce GTX 1660', 'Intel(R) Arc(TM) B580 Graphics', 'Intel(R) Arc(TM) A770 Graphics'
try {
    # The generation as Get-Hardware reads it.
    foreach ($g in $rdna4) { Check "generation: $g is RDNA4" ((& $genFrom $g) -eq 'RDNA4') }
    foreach ($g in $rdna3) { Check "generation: $g is RDNA3" ((& $genFrom $g) -eq 'RDNA3') }
    foreach ($g in $rdna2) { Check "generation: $g is RDNA2" ((& $genFrom $g) -eq 'RDNA2') }
    foreach ($g in $otherAmd + $notAmd) { Check "generation: $g is neither" ((& $genFrom $g) -notin 'RDNA2', 'RDNA3', 'RDNA4') }

    # Shader options by card, whatever its memory; Extra wins.
    Check 'shader options: 196863 is 200959 without 4096' ((200959 -band 4096) -eq 4096 -and (200959 -band -bnot 4096) -eq 196863)
    foreach ($vram in 8, 12, 16, 24) {
        foreach ($g in $rdna4) { Check "shader options: $g $vram GB 1011967" ((Get-CardEnv $g $vram '' 'VICITY_SHADER_OPT') -eq '1011967') }
        foreach ($g in $rdna3 + $rdna2 + $otherAmd) { Check "shader options: $g $vram GB 196863" ((Get-CardEnv $g $vram '' 'VICITY_SHADER_OPT') -eq '196863') }
        foreach ($g in $notAmd) { Check "shader options: $g $vram GB 200959" ((Get-CardEnv $g $vram '' 'VICITY_SHADER_OPT') -eq '200959') }
    }
    Check 'shader options: Extra over RDNA4' ((Get-CardEnv 'AMD Radeon RX 9070 XT' 16 'SHADER_OPT=200959' 'VICITY_SHADER_OPT') -eq '200959')
    Check 'shader options: Extra over RX 6000' ((Get-CardEnv 'AMD Radeon RX 6750 XT' 12 'VICITY_SHADER_OPT=200959' 'VICITY_SHADER_OPT') -eq '200959')
    Check 'shader options: Extra over RX 7000' ((Get-CardEnv 'AMD Radeon RX 7900 XTX' 24 'jaxe_shader_opt=1011967' 'VICITY_SHADER_OPT') -eq '1011967')
    Check 'shader options: Extra over NVIDIA' ((Get-CardEnv 'NVIDIA GeForce RTX 5050' 8 'shader_opt=487679' 'VICITY_SHADER_OPT') -eq '487679')

    # Barrier merging off on RX 6000 and RX 7000 only; Extra wins.
    foreach ($vram in 8, 12, 16, 24) {
        foreach ($g in $rdna3 + $rdna2) { Check "barrier merging: $g $vram GB off" ((Get-CardEnv $g $vram '' 'VICITY_BARRIER_DEDUP') -eq '0') }
        foreach ($g in $rdna4 + $otherAmd + $notAmd) { Check "barrier merging: $g $vram GB the engine's" ($null -eq (Get-CardEnv $g $vram '' 'VICITY_BARRIER_DEDUP')) }
    }
    Check 'barrier merging: Extra back on for RX 6000' ((Get-CardEnv 'AMD Radeon RX 6750 XT' 12 'BARRIER_DEDUP=1' 'VICITY_BARRIER_DEDUP') -eq '1')
    Check 'barrier merging: Extra back on for RX 7000' ((Get-CardEnv 'AMD Radeon RX 7900 XTX' 24 'jaxe_barrier_dedup=on' 'VICITY_BARRIER_DEDUP') -eq 'on')
    Check 'barrier merging: Extra off for RX 9000' ((Get-CardEnv 'AMD Radeon RX 9070 XT' 16 'VICITY_BARRIER_DEDUP=0' 'VICITY_BARRIER_DEDUP') -eq '0')
    Check 'barrier merging: Extra off for NVIDIA' ((Get-CardEnv 'NVIDIA GeForce RTX 5050' 8 'barrier_dedup=off' 'VICITY_BARRIER_DEDUP') -eq 'off')
    Check 'barrier merging: Extra empty' ((Get-CardEnv 'AMD Radeon RX 6800 XT' 16 'BARRIER_DEDUP=' 'VICITY_BARRIER_DEDUP') -eq '')

    # The alias pool apart from 16 GB, on every card; Extra wins.
    foreach ($g in $rdna4 + $rdna3 + $rdna2 + $otherAmd + $notAmd) {
        foreach ($vram in 0, 4, 8, 10, 12, 15) { Check "alias pool: $g $vram GB the engine's" ($null -eq (Get-CardEnv $g $vram '' 'VICITY_ALIAS_SHARE')) }
        foreach ($vram in 16, 20, 24, 32) { Check "alias pool: $g $vram GB apart" ((Get-CardEnv $g $vram '' 'VICITY_ALIAS_SHARE') -eq '0') }
    }
    Check 'alias pool: Extra shares on RX 9000 16 GB' ((Get-CardEnv 'AMD Radeon RX 9070 XT' 16 'ALIAS_SHARE=1' 'VICITY_ALIAS_SHARE') -eq '1')
    Check 'alias pool: Extra shares on NVIDIA 32 GB' ((Get-CardEnv 'NVIDIA GeForce RTX 5090' 32 'Jaxe_Alias_Share=1' 'VICITY_ALIAS_SHARE') -eq '1')
    Check 'alias pool: Extra apart on 8 GB' ((Get-CardEnv 'AMD Radeon RX 7600' 8 'VICITY_ALIAS_SHARE=0' 'VICITY_ALIAS_SHARE') -eq '0')
    Check 'alias pool: Extra empty' ((Get-CardEnv 'Intel(R) Arc(TM) A770 Graphics' 16 'alias_share=' 'VICITY_ALIAS_SHARE') -eq '')

    # Card memory aimed at 88% under 12 GB, on every card; memory not known and 12 GB and more: the engine's. Extra wins.
    foreach ($g in $rdna4 + $rdna3 + $rdna2 + $otherAmd + $notAmd) {
        foreach ($vram in 4, 6, 8, 10, 11) { Check "card memory target: $g $vram GB 88" ((Get-CardEnv $g $vram '' 'VICITY_VRAM_TARGET_PCT') -eq '88') }
        foreach ($vram in 0, 12, 16, 24, 32) { Check "card memory target: $g $vram GB the engine's" ($null -eq (Get-CardEnv $g $vram '' 'VICITY_VRAM_TARGET_PCT')) }
    }
    Check 'card memory target: Extra over 8 GB' ((Get-CardEnv 'AMD Radeon RX 7600' 8 'VRAM_TARGET_PCT=80' 'VICITY_VRAM_TARGET_PCT') -eq '80')
    Check 'card memory target: Extra over 8 GB NVIDIA' ((Get-CardEnv 'NVIDIA GeForce RTX 5050' 8 'jaxe_vram_target_pct=94' 'VICITY_VRAM_TARGET_PCT') -eq '94')
    Check 'card memory target: Extra on 16 GB' ((Get-CardEnv 'AMD Radeon RX 9070 XT' 16 'VICITY_VRAM_TARGET_PCT=90' 'VICITY_VRAM_TARGET_PCT') -eq '90')
    Check 'card memory target: Extra empty' ((Get-CardEnv 'AMD Radeon RX 6600' 8 'vram_target_pct=' 'VICITY_VRAM_TARGET_PCT') -eq '')
} finally {
    Remove-Item -LiteralPath $Root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($failed) { Write-Host "$failed failed"; exit 1 }
Write-Host 'all ok'
