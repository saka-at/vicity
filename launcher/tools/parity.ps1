# Checks the launcher's launch plan (src-tauri/src/launch.rs) against vicity.ps1's own Get-Launch: random settings and
# PCs go through the script's functions (taken from vicity.ps1 as they are), then the Rust test compares its plans.
#   powershell -File launcher\tools\parity.ps1 [-Count 3000]
param([int]$Count = 3000, [int]$Seed = 7)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
$repo = Split-Path (Split-Path $PSScriptRoot)
$ps1 = Join-Path $repo 'release\vicity.ps1'
$out = Join-Path $env:TEMP 'vicity-parity'
New-Item -ItemType Directory -Force $out | Out-Null

# The functions and tables Get-Launch uses, from the script itself.
$ast = [Management.Automation.Language.Parser]::ParseFile($ps1, [ref]$null, [ref]$null)
$want = 'Remove-Star', 'Get-Profile', 'Get-ThemeHex', 'Get-UltrawideSize', 'Get-SwitchName', 'Get-Launch'
foreach ($f in $ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $want -contains $n.Name }, $false)) {
    . ([scriptblock]::Create($f.Extent.Text))
}
foreach ($a in $ast.EndBlock.Statements | Where-Object { $_ -is [Management.Automation.Language.AssignmentStatementAst] }) {
    if ($a.Left.Extent.Text -in '$GameKeys', '$HighGame', '$LowGame', '$UltraGame', '$PresetGame', '$Defaults') { . ([scriptblock]::Create($a.Extent.Text)) }
}
$Root = $out
$UwDll = 'C:\vicity\ultrawide\ultrawide-mod.dll'
Set-Content -LiteralPath (Join-Path $Root 'version.txt') -Value '2026.12.09.2'

$b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$rnd = New-Object Random $Seed
function Pick($list) { $list[$rnd.Next($list.Count)] }
$q5 = 'Profile', 'low', 'medium', 'high', 'ultra'
$opts = [ordered]@{
    Profile = 'Auto', 'Low end', 'High end', 'Ultra'
    Console = 'Profile', 'Ultra PC', 'Series X', 'Series S', ([char]0x2605 + ' Ultra PC')
    Resolution = 'Profile', 'Monitor', 'Game', '4K', '1440p', '1080p', '936p', '720p'
    Ultrawide = 'Off', 'Off', 'Off', 'Auto (this monitor)', '3440x1440 (21:9)', '5120x1440 (32:9)'
    Hdr = 'Off', 'On'
    Upscaler = 'Profile', 'Game', 'DLSS', 'FSR', 'XeSS', 'Off', 'fsr'
    UpscaleQuality = 'Profile', 'Native', 'Ultra Quality', '75%', 'Quality', 'Balanced', 'Performance', 'Ultra Performance'
    FsrVersion = 'Auto', '4.1 (FSR 4)', '4.0 (FSR 4)', '3.1 (FSR 3)'
    FrameRate = 'Profile', '30', '40', '60', '120', 'Uncapped', '30 game, 60 shown'
    FrameGen = 'Off', 'Off', 'FSR 2x', 'MV 2x (experimental)', 'XeSS 2x', 'XeSS 3x', 'XeSS 4x', 'XeSS 3x (OptiScaler)', 'XeSS 4x (OptiScaler)', 'ANR 2x (OptiScaler)', 'ANR 3x (OptiScaler)', 'ANR 4x (OptiScaler)'
    AntiLag = 'Off', 'On'
    RecordingWorkers = 'Auto', '5', '6', '7', '8', '4', '9', '05', 'invalid'
    StreamBudget = 'Auto', 'Auto', '4000 MB', '1600 MB', "Game's own (6236 MB)", '5000', 'junk'
    CrashFix = 'Auto', 'On (all AMD cards)', 'Off', 'off', 'Nope'
    CrashData = 'Off', 'On'
    Overlay = 'Off', 'On'
    Compile = 'Complete', 'Smooth'
    CompileThreads = 'Auto', 'Max', 'Fewer', 'Few'
    Window = 'Borderless', 'Fullscreen', 'Windowed', 'Borderless (No Signal fix)'
    Controls = 'Auto', 'Mouse and keyboard', 'Controller only'
    Prompts = 'Auto', 'Keyboard', 'PlayStation', 'Xbox'
    FirstPerson = 'Off', 'On'
    ModMenu = 'Off', 'On'
    Mods = 'Off', 'On'
    Ultimate = 'Off', 'On'
    Vignette = 'Off', 'On'
    DepthOfField = 'Off', 'On'
    RayTracing = 'Profile', 'Off (experimental)', 'Off', 'off (EXPERIMENTAL)'
    Anisotropy = 'Auto', 'Original', '1x', '2x', '4x', '8x', '16x', '2X', '3x', ([char]0x2605 + ' 16x')
    Theme = 'Ember', 'Mint', 'Purple', 'Red', 'Midnight', 'Santos', 'Gold', 'Synth', 'Slate', 'Nope'
    Extra = '', '', '', 'VICITY_FOO=1', 'VICITY_COOP=1; VICITY_FRAME_RATE=90', ' VICITY_CARD_BUDGET_MB=7000 ;VICITY_UPSCALER=xess', 'vicity_lower=a b ;NOTVICITY=1;VICITY_=2', 'VICITY_FG_REFRESH_CAP=0', 'VICITY_FG_REFRESH_CAP=off; VICITY_FRAME_RATE=30', 'VICITY_FRAME_RATE=+45', 'VICITY_FRAME_RATE=00060 ;VICITY_FG_REFRESH_CAP=FALSE', 'VICITY_CAPTION_NOTE=My own; VICITY_CAPTION=detail', ' VICITY_CAPTION_NOTE= ',
        # The three spellings of a switch (any letter case; the later wins), the card budget in each, and names dropped.
        'subrender_workers=5', 'VICITY_SUBRENDER_WORKERS=8', 'anisotropy=0', 'VICITY_ANISOTROPY=8', 'CAPTION=detail', 'JAXE_CAPTION=detail', 'caption_note=Mine ; Jaxe_Caption=a;VICITY_CAPTION=b ;caption=c', 'AMBIENT=0.5; jaxe_rt=off',
        'upscaler=xess;JAXE_UPSCALER_SCALE=0.5', 'frame_rate=45 ;FG_REFRESH_CAP=0', 'card_budget_mb=6000; JAXE_CARD_BUDGET_MB=7000', 'VICITY_CARD_BUDGET_MB=x;CARD_BUDGET_MB=5000',
        'JAXE_VICITY_X=1;VICITY_JAXE_Y=2;jaxe_=3;A-B=4; X Y=5;COOP=1;caption =z', 'JAXE_CAPTION_NOTE=Mine;VICITY_CAPTION_NOTE=Yours',
        # Switches that move the scene (RDNA4's recording threads then stay the engine's), an empty one among them, names
        # that only look alike and scene names in entries Extra drops (neither counts).
        'resolution=1280x720', 'VICITY_UPSCALER_SCALE=0.3333', 'Jaxe_Native_1080=0', 'ultrawide_dll= ;caption=detail', 'RESOLUTION_X=1;UPSCALER_SCALES=0.5;JAXE_VICITY_UPSCALER=off',
        'UPSCALER =off; upscaler_scale x=0.5;VICITY_=1280x720',
        # The per-card switches (shader options, barrier merging, the alias pool, the card memory target) set by hand in
        # each spelling, an empty value among them: Extra wins over the card's rule.
        'ALIAS_SHARE=1', 'VICITY_ALIAS_SHARE=0', 'jaxe_alias_share=', 'BARRIER_DEDUP=1', 'Vicity_Barrier_Dedup=off',
        'SHADER_OPT=200959', 'shader_opt=1011967;ALIAS_SHARE=1;JAXE_BARRIER_DEDUP=1', 'VICITY_SHADER_OPT=196863; barrier_dedup= ',
        'VRAM_TARGET_PCT=90', 'Jaxe_Vram_Target_Pct=', 'VICITY_VRAM_TARGET_PCT=75;alias_share=1'
    D_texture_detail = 'Profile', 'full', '1 level down', ([char]0x2605 + ' full')
    D_lod_scale = 'Profile', '0.25', '0.5', '1.5', '2', '4'
    D_grass_lod = 'Profile', '0.75', '2'
    D_manual_mip_bias = 'Profile', '-0.5', '0.5'
    D_tex_lod_scale_global = 'Profile', '0.75', '2'
    D_vehicle_hd_count = 'Profile', '0', '8'
    D_shadow_soft_shadows = $q5
    D_rt_lod_light_shadows = 'Profile', 'on', 'off'
    D_global_illumination_quality = 'Profile', 'low', 'high'
    D_motion_blur = 'Profile', 'off', 'on'
    D_exposure = 'Profile', '-0.25', '+0.5'
    DetailPreset = 'Profile', 'Profile', 'Potato', 'Low', 'Medium', 'High', 'Ultra', ([char]0x2605 + ' Ultra'), 'medium', 'Nope'
    D_fov_third_on_foot = 'Profile', 'default', '100'
    D_film_grain = 'Profile', 'off', 'on'
    D_hdr_paper_white = 'Profile', 'default', '150', '250'
    D_hdr_peak_nits = 'Profile', 'default', '1000'
}
$gpus = @(
    # Three RDNA4 cards: the rules for RDNA4 alone (recording threads by scene size, shader options) get more cases.
    @{ Gpu = 'AMD Radeon RX 9070 XT'; Gen = 'RDNA4'; Rtx = $false }
    @{ Gpu = 'AMD Radeon RX 9060 XT'; Gen = 'RDNA4'; Rtx = $false }
    @{ Gpu = 'AMD Radeon AI PRO R9700'; Gen = 'RDNA4'; Rtx = $false }
    @{ Gpu = 'AMD Radeon RX 7800 XT'; Gen = 'RDNA3'; Rtx = $false }
    @{ Gpu = 'AMD Radeon RX 7900 XTX'; Gen = 'RDNA3'; Rtx = $false }
    @{ Gpu = 'AMD Radeon RX 6700 XT'; Gen = 'RDNA2'; Rtx = $false }
    @{ Gpu = 'AMD Radeon RX 6750 XT'; Gen = 'RDNA2'; Rtx = $false }
    @{ Gpu = 'AMD Radeon RX 5700 XT'; Gen = 'Other'; Rtx = $false }
    @{ Gpu = 'AMD Radeon RX Vega 64'; Gen = 'Other'; Rtx = $false }
    @{ Gpu = 'AMD Radeon 890M Graphics'; Gen = 'RDNA3.5'; Rtx = $false }
    @{ Gpu = 'NVIDIA GeForce RTX 5050'; Gen = 'Other'; Rtx = $true }
    @{ Gpu = 'NVIDIA GeForce GTX 1660'; Gen = 'Other'; Rtx = $false }
    @{ Gpu = 'Intel(R) Arc(TM) B580 Graphics'; Gen = 'Other'; Rtx = $false }
)
$cases = New-Object System.Collections.ArrayList
$expected = New-Object System.Collections.ArrayList
# After the random cases, every card above at 8, 10, 12, 16 and 24 GB and with its memory not known (0) with the
# settings' defaults, alone and with the per-card switches set by hand in Extra (the rules by card and memory, and
# Extra over them).
$matrix = @(foreach ($g in $gpus) { foreach ($vram in 0, 8, 10, 12, 16, 24) { foreach ($x in '', 'ALIAS_SHARE=1', 'BARRIER_DEDUP=1', 'SHADER_OPT=200959', 'jaxe_shader_opt=1011967;VICITY_ALIAS_SHARE=0;barrier_dedup=0', 'alias_share=;BARRIER_DEDUP=', 'VRAM_TARGET_PCT=80', 'jaxe_vram_target_pct=;Vicity_Alias_Share=1') {
            [pscustomobject]@{ G = $g; VramGB = $vram; Extra = $x } } } })
$total = $Count + $matrix.Count
for ($i = 0; $i -lt $total; $i++) {
    if ($i -lt $Count) {
        $g = Pick $gpus
        $hw = [pscustomobject]@{ Gpu = $g.Gpu; Gen = $g.Gen; Rtx = $g.Rtx; VramGB = (Pick @(6, 8, 10, 12, 16, 20, 24)); RamGB = (Pick @(8, 16, 24, 32)); Threads = (Pick @(6, 8, 12, 16, 32)); Hz = (Pick @(0, 1, 59, 60, 60, 119, 120, 144, 165)); ModeHeight = (Pick @(0, 0, 1080, 1152, 1440, 1600, 2160)) }
        $s = [ordered]@{}; foreach ($k in $Defaults.Keys) { $s[$k] = $Defaults[$k] }
        $given = [ordered]@{}
        foreach ($k in $opts.Keys) { if ($rnd.Next(3) -ne 0) { $v = Pick $opts[$k]; $s[$k] = $v; $given[$k] = $v } }
    } else {
        $m = $matrix[$i - $Count]; $g = $m.G
        $hw = [pscustomobject]@{ Gpu = $g.Gpu; Gen = $g.Gen; Rtx = $g.Rtx; VramGB = $m.VramGB; RamGB = 32; Threads = 16; Hz = 60; ModeHeight = 1440 }
        $s = [ordered]@{}; foreach ($k in $Defaults.Keys) { $s[$k] = $Defaults[$k] }
        $given = [ordered]@{}
        if ($m.Extra) { $s.Extra = $m.Extra; $given.Extra = $m.Extra }
    }
    $l = Get-Launch $hw $s
    $env = [ordered]@{}; foreach ($k in $l.Env.Keys) { $env[$k] = [string]$l.Env[$k] }
    $game = [ordered]@{}; foreach ($k in $l.Game.Keys) { $game[$k] = [string]$l.Game[$k] }
    $opti = if ($l.Opti) { [ordered]@{ Mode = $l.Opti.Mode; Count = [int]$l.Opti.Count; Upscaler = [string]$l.Opti.Upscaler; Fsr31 = [bool]$l.Opti.Fsr31 } } else { $null }
    [void]$cases.Add([ordered]@{ hw = $hw; s = $given; mw = $b.Width; mh = $b.Height; release = '2026.12.09.2'; uw = $UwDll })
    [void]$expected.Add([ordered]@{ Env = $env; Cmd = @($l.Cmd | ForEach-Object { [string]$_ }); Game = $game; Summary = $l.Summary; Opti = $opti })
}
$utf8 = New-Object Text.UTF8Encoding $false
[IO.File]::WriteAllText((Join-Path $out 'cases.json'), (ConvertTo-Json -InputObject $cases.ToArray() -Depth 5 -Compress), $utf8)
[IO.File]::WriteAllText((Join-Path $out 'expected.json'), (ConvertTo-Json -InputObject $expected.ToArray() -Depth 5 -Compress), $utf8)
"$total cases ($Count random, $($matrix.Count) by card and memory) in $out; now: `$env:VICITY_PARITY='$out'; cargo test parity -- --nocapture (in launcher\src-tauri)"
