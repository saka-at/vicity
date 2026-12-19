# The gate: one command runs the game through a scenario with nobody at the PC, stops it, and says whether the run
# was good (PASS, FAIL or ERROR) with its numbers, as text and as JSON. tools\gate\README.md.
#
#   tools\gate\gate.ps1 -Install $installPath -Scenario spin              # one run, judged
#   tools\gate\gate.ps1 -Install $installPath -Scenario spin -DryRun      # what it would do; starts nothing
#   tools\gate\gate.ps1 -Install ... -Scenario spin -Exe $candidateExe -Label b   # another build, for an A/B
#
# The game is started through the install's own vicity.ps1 -NoGui, so the settings are the launcher's. What the run
# changes in the install (the save, the build, the game's settings file) is put back when it ends.
[CmdletBinding()]
param(
    # The install: the folder with vicity.ps1, vicity.ini, bin\ and data\. Else $env:VICITY_GATE_INSTALL.
    [string]$Install = $env:VICITY_GATE_INSTALL,
    # A scenario: a name in tools\gate\scenarios (without .scenario) or a file.
    [string]$Scenario,
    [string]$Label = 'run',
    # A vicity-engine.exe to run in place of the install's (put there for the run, the install's own put back after it).
    [string]$Exe,
    # Launcher settings for this run alone (vicity.ini's names): -Set @{ FrameRate = 'Uncapped'; FrameGen = 'Off' }.
    [hashtable]$Set = @{},
    # Switches for this run alone: -More @{ VICITY_PERF_LOG = '1' }.
    [hashtable]$More = @{},
    # Seconds of gameplay measured when the scenario names no segment.
    [int]$Seconds = 120,
    # Seconds the game has to reach the world (a first start compiles shaders).
    [int]$BootTimeout = 600,
    # Seconds the launcher has to start the game (it may download parts).
    [int]$LauncherTimeout = 600,
    [int]$CloseTimeout = 30,
    # Seconds a world step (teleport, time, weather) has to be confirmed by the script that makes it.
    [int]$WorldTimeout = 45,
    # Draws a frame (less those dropped) from which a frame line counts as the world, and how many in a row.
    [int]$PlayDraws = 1000,
    [int]$PlayLines = 2,
    # Where the runs go: a folder per run. Never inside the source tree.
    [string]$Out = (Join-Path $env:LOCALAPPDATA 'vicity\vicity-gate'),
    # vicity-gate.exe (tools\vicity-gate). Else the one built here, built anew first if cargo is there.
    [string]$Reporter,
    # Given on to vicity-gate report.
    [double]$SkipSeconds = 0,
    [double]$MinP5Fps = 0,
    [switch]$AllowUnconfirmedWorld,
    # The memory stop: the run is closed when the system's commit left falls under this (0: 2 % of the memory).
    [int]$MemoryStopMB = 0,
    [switch]$NoStallStop,
    # The run leaves the PC to its user: the game takes neither mouse nor keyboard (the launcher's Controls set to
    # "Controller only", unless the run sets Controls itself), and the window that was in front when the run began
    # is put in front again once the game's has opened. -Foreground: the game stays in front, as when played.
    [switch]$Foreground,
    # No pictures: else the layer saves a frame as PNG right before each segment's clock starts (VICITY_CAPTURE,
    # frames\).
    [switch]$NoPictures,
    # Reject known benchmark integrity failures before scoring.
    [switch]$ActivityCheck,
    [switch]$DryRun,
    [switch]$ProvenOnly,
    # Verify measured scene dimensions and the launcher's uncapped, frame-generation-off settings.
    [ValidateSet('Native1080', 'Native1440', 'Fsr1440', 'Fsr4K')]
    [string]$VerifyRender,
    # A/B guard. 0 disables it. A positive value also refuses active compilers before launch.
    [ValidateRange(0, 100)]
    [int]$MaxBackgroundCpuPercent = 0
)
$ErrorActionPreference = 'Stop'
$Here = $PSScriptRoot
$Inv = [Globalization.CultureInfo]::InvariantCulture
if ($VerifyRender -or $MaxBackgroundCpuPercent) { . (Join-Path $Here 'checks.ps1') }

function Get-Stamp { [DateTime]::UtcNow.ToString('yyyy-MM-dd\THH:mm:ss.ffffff\Z', $Inv) }
function Get-Sha256($path) { if ($path -and (Test-Path -LiteralPath $path -PathType Leaf)) { (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLower() } else { '' } }
function Get-TextSha256([string]$text) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($text)) | ForEach-Object { $_.ToString('x2') }) } finally { $sha.Dispose() }
}
# A folder's files by content: the hash of "relative path|sha256" lines, sorted.
function Get-TreeSha256($dir) {
    if (-not (Test-Path -LiteralPath $dir -PathType Container)) { return 'none' }
    $root = (Resolve-Path -LiteralPath $dir).Path.TrimEnd('\')
    $lines = @(Get-ChildItem -LiteralPath $root -Recurse -File -Force | Sort-Object FullName | ForEach-Object { "$($_.FullName.Substring($root.Length + 1).ToLower())|$(Get-Sha256 $_.FullName)" })
    if (-not $lines.Count) { return 'none' }
    Get-TextSha256 ($lines -join "`n")
}
# Whether a path lies in a source tree (its marker, .vicity-root, in a folder above): nothing of a run is written there.
function Test-InSourceTree($path) {
    $d = [IO.Path]::GetFullPath($path)
    # (.jaxe-root: its name before the rename to ViCity, in older trees.)
    while ($d) { if ((Test-Path -LiteralPath (Join-Path $d '.vicity-root') -PathType Leaf) -or (Test-Path -LiteralPath (Join-Path $d '.jaxe-root') -PathType Leaf)) { return $true }; $d = Split-Path $d }
    $false
}

# ---- the scenario ----------------------------------------------------------------------------------------------

$Buttons = 'A', 'B', 'X', 'Y', 'MENU', 'VIEW', 'UP', 'DOWN', 'LEFT', 'RIGHT', 'LEFT_SHOULDER', 'RIGHT_SHOULDER', 'LEFT_STICK', 'RIGHT_STICK'
$Weathers = 'EXTRASUNNY', 'CLEAR', 'CLOUDS', 'OVERCAST', 'RAIN', 'THUNDER', 'FOGGY', 'BLIZZARD'

function ConvertTo-Number([string]$word, [double]$low, [double]$high, [string]$what) {
    $v = 0.0
    if (-not [double]::TryParse($word, [Globalization.NumberStyles]::Float, $Inv, [ref]$v) -or [double]::IsNaN($v) -or $v -lt $low -or $v -gt $high) { throw "$what`: ``$word`` is not a number from $low to $high" }
    $v
}
# A pad step as the layer's VICITY_INPUT_LIVE takes it (crates\vicity-hle\src\modules\gameinput\script.rs): checked here,
# since the layer only skips a bad line while the run goes on.
function Test-PadStep([string[]]$w) {
    $button = { param($b) if ($Buttons -notcontains $b.ToUpper()) { throw "unknown button ``$b``" } }
    $side = { param($x) if ($x -cnotin 'l', 'r') { throw "``$x`` is neither l nor r" } }
    switch -CaseSensitive ($w[0]) {
        'press' {
            if ($w.Count -notin 2, 3) { throw 'press <button> [<ms>]' }
            & $button $w[1]
            if ($w.Count -eq 3 -and ($w[2] -notmatch '^\d{1,5}$' -or [int]$w[2] -lt 1 -or [int]$w[2] -gt 60000)) { throw "press: ``$($w[2])`` is not a whole number of ms from 1 to 60000" }
        }
        { $_ -cin 'down', 'up' } { if ($w.Count -ne 2) { throw "$($w[0]) <button>" }; & $button $w[1] }
        'stick' { if ($w.Count -ne 4) { throw 'stick <l|r> <x> <y>' }; & $side $w[1]; [void](ConvertTo-Number $w[2] -1 1 'stick'); [void](ConvertTo-Number $w[3] -1 1 'stick') }
        'trigger' { if ($w.Count -ne 3) { throw 'trigger <l|r> <v>' }; & $side $w[1]; [void](ConvertTo-Number $w[2] 0 1 'trigger') }
        default { throw "``$($w[0])`` is no pad step (press, down, up, stick, trigger; in small letters)" }
    }
}

function Read-Scenario($file) {
    $sc = [ordered]@{ Name = [IO.Path]::GetFileNameWithoutExtension($file); Save = ''; Set = [ordered]@{}; Env = [ordered]@{}
        MenuButton = 'A'; MenuPeriod = 3.0; Warmup = 10.0; Segments = @(); Sha = ''; Time = $null; Weather = '' }
    $seg = $null; $n = 0; $kept = @()
    foreach ($raw in [IO.File]::ReadAllLines($file)) {
        $n++
        $line = ($raw -split '#', 2)[0].Trim()
        if (-not $line) { continue }
        $kept += ($line -replace '\s+', ' ')
        $w = @($line -split '\s+')
        try {
            $rest = if ($w.Count -gt 1) { $line.Substring($w[0].Length).Trim() } else { '' }
            if ($w[0] -match '^\d') {
                # A pad step of the segment: seconds from its start, then the step.
                if (-not $seg) { throw 'a pad step outside a segment' }
                $t = ConvertTo-Number $w[0] 0 $seg.Seconds 'time'
                $step = @($w | Select-Object -Skip 1)
                Test-PadStep $step
                $seg.Steps += [pscustomobject]@{ T = $t; N = $seg.Steps.Count; Text = ($step -join ' ') }
                continue
            }
            switch ($w[0].ToLower()) {
                'name' { if ($rest -notmatch '^[\w.-]+$') { throw 'a name of letters, digits, _ . -' }; $sc.Name = $rest }
                'save' { $sc.Save = $rest }
                'set' { if ($rest -notmatch '^(\w+)\s*=\s*(.*)$') { throw 'set <Setting>=<value>' }; $sc.Set[$Matches[1]] = $Matches[2].Trim() }
                'env' { if ($rest -notmatch '^(VICITY_\w+)\s*=\s*([^;]*)$') { throw 'env VICITY_<NAME>=<value> (no ;)' }; $sc.Env[$Matches[1]] = $Matches[2].Trim() }
                'menu' {
                    # menu press <button> every <seconds>
                    if ($w.Count -ne 5 -or $w[1] -ne 'press' -or $w[3] -ne 'every') { throw 'menu press <button> every <seconds>' }
                    Test-PadStep @('press', $w[2]); $sc.MenuButton = $w[2].ToUpper(); $sc.MenuPeriod = ConvertTo-Number $w[4] 1 60 'menu'
                }
                'warmup' { $sc.Warmup = ConvertTo-Number $rest 0 600 'warmup' }
                'segment' {
                    if ($w.Count -ne 3 -or $w[1] -notmatch '^[\w.-]+$') { throw 'segment <name> <seconds> (a name of letters, digits, _ . -)' }
                    if (@($sc.Segments | Where-Object { $_.Name -eq $w[1] }).Count) { throw "two segments named $($w[1])" }
                    $seg = [pscustomobject]@{ Name = $w[1]; Seconds = (ConvertTo-Number $w[2] 5 3600 'segment'); Settle = -1.0; Teleport = $null; Time = $null; Weather = ''; Route = $null; Steps = @() }
                    $sc.Segments += $seg
                }
                'teleport' {
                    if (-not $seg) { throw 'teleport outside a segment' }
                    if ($w.Count -notin 4, 5) { throw 'teleport <x> <y> <z> [<heading in degrees>]' }
                    $seg.Teleport = @(1..3 | ForEach-Object { ConvertTo-Number $w[$_] -100000 100000 'teleport' })
                    $seg.Teleport += if ($w.Count -eq 5) { ConvertTo-Number $w[4] -360 360 'heading' } else { 0.0 }
                }
                # Before the first segment: every segment's that names none of its own.
                'time' {
                    if ($w.Count -ne 3) { throw 'time <hour> <minute>' }
                    $hm = @([int](ConvertTo-Number $w[1] 0 23 'hour'), [int](ConvertTo-Number $w[2] 0 59 'minute'))
                    if ($seg) { $seg.Time = $hm } else { $sc.Time = $hm }
                }
                'weather' {
                    if ($Weathers -notcontains $rest.ToUpper()) { throw "weather is one of $($Weathers -join ', ')" }
                    if ($seg) { $seg.Weather = $rest.ToUpper() } else { $sc.Weather = $rest.ToUpper() }
                }
                'route' {
                    if (-not $seg) { throw 'route outside a segment' }
                    if ($w.Count -ne 2) { throw 'route <metres a second>' }
                    if ($seg.Route) { throw 'a second route in one segment' }
                    $seg.Route = [pscustomobject]@{ Speed = (ConvertTo-Number $w[1] 1 200 'route'); Points = @() }
                }
                'point' {
                    if (-not $seg -or -not $seg.Route) { throw 'a point outside a route (route <metres a second> first)' }
                    if ($w.Count -ne 4) { throw 'point <x> <y> <z>' }
                    $p = @(1..3 | ForEach-Object { ConvertTo-Number $w[$_] -100000 100000 'point' })
                    $before = if ($seg.Route.Points.Count) { $seg.Route.Points[-1] } else { $null }
                    if ($before -and $before[0] -eq $p[0] -and $before[1] -eq $p[1] -and $before[2] -eq $p[2]) { throw 'the same point twice in a row' }
                    $seg.Route.Points += , $p
                }
                'settle' { if (-not $seg) { throw 'settle outside a segment' }; $seg.Settle = ConvertTo-Number $rest 0 120 'settle' }
                default { throw "``$($w[0])`` is no scenario word" }
            }
        } catch { throw "$file line $n ``$line``: $($_.Exception.Message)" }
    }
    $before = $null
    foreach ($g in $sc.Segments) {
        $g.Steps = @($g.Steps | Sort-Object T, N)
        if (-not $g.Time -and $sc.Time) { $g.Time = $sc.Time }
        if (-not $g.Weather -and $sc.Weather) { $g.Weather = $sc.Weather }
        if ($g.Route) {
            $pts = @($g.Route.Points)
            if ($pts.Count -lt 2) { throw "$file segment $($g.Name): a route needs two points or more" }
            if ($g.Teleport) { throw "$file segment $($g.Name): a route starts at its first point, so it has no teleport" }
            $a = $pts[-1]; $b = $pts[0]
            if ($a[0] -eq $b[0] -and $a[1] -eq $b[1] -and $a[2] -eq $b[2]) { throw "$file segment $($g.Name): the route's last point is its first (the route goes back to it by itself)" }
            # Its world step: the first point, facing the second.
            $g.Teleport = @($pts[0][0], $pts[0][1], $pts[0][2], (Get-Heading $pts[0] $pts[1]))
        }
        # A route leaves the player held in the air where it was: the next segment puts the player somewhere.
        if ($before -and $before.Route -and -not $g.Teleport) { throw "$file segment $($g.Name): after a route a segment needs a teleport or a route of its own" }
        if ($g.Settle -lt 0) { $g.Settle = if ($g.Teleport -or $g.Time -or $g.Weather) { 8.0 } else { 0.0 } }
        $before = $g
    }
    # The scenario by content: its lines without comments and spacing, so that a note changed is no other scenario.
    $sc.Sha = Get-TextSha256 ($kept -join "`n")
    $sc
}
function Test-World($g) { [bool]($g.Teleport -or $g.Time -or $g.Weather) }
function Get-WorldText($g) {
    $p = @()
    if ($g.Teleport) { $p += "teleport $(($g.Teleport | ForEach-Object { $_.ToString('0.###', $Inv) }) -join ' ')" }
    if ($g.Time) { $p += [string]::Format($Inv,'time {0}:{1:00}', $g.Time[0], $g.Time[1]) }
    if ($g.Weather) { $p += "weather $($g.Weather)" }
    if ($g.Route) { $p += "then a route of $(@($g.Route.Points).Count) points at $($g.Route.Speed.ToString('0.###', $Inv)) m/s, flown from the segment's start" }
    $p -join ', '
}

# The script a world step is made by: VISE's Luau host (the mod menu) loads it anew each time it is written
# (bin\scripts, enable_luau_watch). Natives and their signatures as VISE's own examples call them
# (scripts\examples\leonida_tour.luau, world_director.luau; the camera's as VISE's scripts\lib\vise_helpers.luau
# calls them). It says `vicity-gate <id> done` or `failed: ...` in VISE's log, which the gate waits for.
# MODE: `step` makes a segment's world step; `fly` flies a segment's route from its start (README: A route);
# `release` gives the view back to the game's camera after a route.
$WorldLua = @'
-- vicity_gate.luau: written by tools\gate\gate.ps1 for one step of a gate run, and removed after the run.
local ID = "@ID@"
local MODE = "@MODE@"
local TP = @TP@
local TIME = @TIME@
local WEATHER = @WEATHER@
-- A route: { speed = metres a second, points = { { x, y, z }, ... } }, flown round and round, the last point
-- back to the first. A world step of a route's segment leaves the player held at the first point.
local ROUTE = @ROUTE@
-- A route ran before this step: its camera may still be the one shown.
local AFTER_ROUTE = @AFTER_ROUTE@
local STREAM_TIMEOUT_S = 20.0
local STREAM_MIN_WAIT_S = 0.5
local READY_SAMPLES = 3
local SETTLE_S = 0.5
-- The route's camera: this far over the route, looking down this much (radians), along it.
local CAM_UP = 1.5
local CAM_PITCH = -0.15
local CAM_HASH = 0x397ED48C -- DEFAULT_ANIMATED_CAMERA (vise_helpers.luau)

local function say(what)
    vise.log("vicity-gate " .. ID .. " " .. what)
end
if ID == "idle" then
    return
end
if not vise.native.available() then
    say("failed: natives unavailable")
    return
end

local failed = nil
local function call(name, sig, ...)
    local ok, res = pcall(vise.native.call, name, sig, ...)
    if not ok and failed == nil then
        failed = name .. ": " .. tostring(res)
    end
    return ok, res
end
-- Natives that only help (streaming, the ground): a refusal of theirs is no failure of the step.
local function try(name, sig, ...)
    return pcall(vise.native.call, name, sig, ...)
end

-- The route's legs: from each point to the next, the last back to the first.
local LEGS = {}
local ROUTE_LENGTH = 0.0
if ROUTE ~= nil then
    local pts = ROUTE.points
    for i = 1, #pts do
        local a = pts[i]
        local b = pts[(i % #pts) + 1]
        local dx, dy, dz = b[1] - a[1], b[2] - a[2], b[3] - a[3]
        local len = math.sqrt(dx * dx + dy * dy + dz * dz)
        -- The game's heading: 0 north, counter-clockwise (radians, as the teleport's).
        table.insert(LEGS, { a = a, b = b, len = len, heading = math.atan2(-dx, dy) })
        ROUTE_LENGTH += len
    end
end

-- Where the route is `t` seconds after it started: x, y, z and the heading. Nothing of it is the game's: neither
-- traffic nor physics moves it.
local function route_at(t)
    local d = (t * ROUTE.speed) % ROUTE_LENGTH
    for i, leg in ipairs(LEGS) do
        if d <= leg.len or i == #LEGS then
            local f = if leg.len > 0.0 then math.min(d / leg.len, 1.0) else 0.0
            return leg.a[1] + (leg.b[1] - leg.a[1]) * f, leg.a[2] + (leg.b[2] - leg.a[2]) * f, leg.a[3] + (leg.b[3] - leg.a[3]) * f, leg.heading
        end
        d -= leg.len
    end
    return LEGS[1].a[1], LEGS[1].a[2], LEGS[1].a[3], LEGS[1].heading
end

-- Held for a route: no physics, no harm, no police (a chase would make every run another).
local function hold(e)
    try("ENTITY::FREEZE_ENTITY_POSITION", "h,b->", e, true)
    try("ENTITY::SET_ENTITY_INVINCIBLE", "h,b->", e, true)
    try("PLAYER::SET_MAX_WANTED_LEVEL", "i32->", 0)
end
local function show_game_camera()
    try("CAMERA::RENDER_SCRIPT_CAMS", "b,b,i32,b,b,i32->", false, false, 0, true, false, 0)
end

local phase = "start"
local elapsed = 0.0
local settled = 0.0
local ready = 0
local target = nil
local in_vehicle = false
local load_scene = false
local clock_note = ""
local cam = nil
local flown = 0.0

-- The route, from the moment this script runs (the segment's clock started as the gate wrote it).
local function fly(dt, step)
    if phase == "start" then
        local ok, ped = call("PLAYER::GET_PLAYER_PED", "i32->h", 0)
        if not ok or not vise.native.handle_valid(ped) or ROUTE == nil or ROUTE_LENGTH <= 0.0 then
            phase = "over"
            say("failed: " .. (failed or (if ROUTE == nil or ROUTE_LENGTH <= 0.0 then "no route" else "no player ped")))
            return
        end
        target = ped
        local ok_v, veh = try("PED::GET_VEHICLE_PED_IS_USING", "h,b->h", ped, false)
        if ok_v and vise.native.handle_valid(veh) then
            local ok_ex, exists = try("ENTITY::DOES_ENTITY_EXIST", "h->b", veh)
            if ok_ex and exists then
                target = veh
            end
        end
        hold(target)
        local x, y, z, h = route_at(0.0)
        call("ENTITY::SET_ENTITY_COORDS_NO_OFFSET", "h,v3,b,b,b,f32->", target, x, y, z, false, false, false, 0.0)
        if failed ~= nil then
            phase = "over"
            say("failed: " .. failed)
            return
        end
        local ok_c, c = try("CAMERA::CREATE_CAMERA", "u32,b->i32", CAM_HASH, true)
        if ok_c and type(c) == "number" and c ~= 0 then
            local ok_r = try("CAMERA::RENDER_SCRIPT_CAMS", "b,b,i32,b,b,i32->", true, false, 0, true, false, 0)
            if ok_r then
                cam = c
            end
        end
        phase = "flying"
        say("route started (" .. #LEGS .. " legs, " .. math.floor(ROUTE_LENGTH + 0.5) .. " m a lap; camera: " .. (if cam ~= nil then "the route's" else "the game's") .. ")")
    elseif type(dt) == "number" and dt > 0.0 then
        -- The route's clock takes every frame's time as it came (a slow frame does not hold the route back).
        flown += math.min(dt, 10.0)
    else
        flown += step
    end
    local x, y, z, h = route_at(flown)
    try("ENTITY::SET_ENTITY_COORDS_NO_OFFSET", "h,v3,b,b,b,f32->", target, x, y, z, false, false, false, 0.0)
    try("ENTITY::SET_ENTITY_HEADING", "h,f32->", target, h)
    if cam ~= nil then
        try("CAMERA::SET_CAM_COORD", "i32,v3,b->", cam, x, y, z + CAM_UP, true)
        try("CAMERA::SET_CAM_ROT", "i32,v3,i32,b->", cam, CAM_PITCH, 0.0, h, 2, true)
    end
end

vise.on_tick(function(dt)
    if phase == "over" then
        return
    end
    local step = 1.0 / 60.0
    if type(dt) == "number" and dt > 0.0 then
        step = math.clamp(dt, 0.001, 0.25)
    end
    if MODE == "release" then
        show_game_camera()
        -- What the route held goes back (6 stars as VISE's ped_companions.luau sets it back); the next segment's
        -- world step places the player and lets the position go.
        local ok, ped = try("PLAYER::GET_PLAYER_PED", "i32->h", 0)
        if ok and vise.native.handle_valid(ped) then
            try("ENTITY::SET_ENTITY_INVINCIBLE", "h,b->", ped, false)
            local ok_v, veh = try("PED::GET_VEHICLE_PED_IS_USING", "h,b->h", ped, false)
            if ok_v and vise.native.handle_valid(veh) then
                try("ENTITY::SET_ENTITY_INVINCIBLE", "h,b->", veh, false)
            end
        end
        try("PLAYER::SET_MAX_WANTED_LEVEL", "i32->", 6)
        phase = "over"
        say("done")
        return
    end
    if MODE == "fly" then
        fly(dt, step)
        return
    end
    if phase == "start" then
        if AFTER_ROUTE then
            show_game_camera()
        end
        if TIME ~= nil then
            call("CLOCK::SET_CLOCK_TIME", "i32,i32,i32,b->", TIME[1], TIME[2], 0, false)
            -- The time stands still for the run: the same light in every run.
            try("CLOCK::PAUSE_CLOCK", "b->", true)
        end
        if WEATHER ~= nil then
            call("MISC::SET_WEATHER_TYPE", "u32,b,b,b,f32,b,b->", vise.joaat(WEATHER), true, true, false, 0.0, false, false)
            try("MISC::_SET_WEATHER_TYPE_FROZEN", "b->", true)
            if TIME == nil then
                -- The layer's weather fix lets a held weather go after two minutes of the game's clock running in
                -- free roam (apps\vicity\src\weather.rs): the clock stands still where it is, as with a time.
                try("CLOCK::PAUSE_CLOCK", "b->", true)
            end
        end
        if TIME ~= nil or WEATHER ~= nil then
            local ok_p, paused = try("CLOCK::_IS_CLOCK_PAUSED", "->b")
            clock_note = if ok_p and paused == true then " (clock held)" else " (clock not seen held: a held weather may go after 120 s)"
        end
        if TP == nil then
            phase = "finish"
            return
        end
        local ok, ped = call("PLAYER::GET_PLAYER_PED", "i32->h", 0)
        if not ok or not vise.native.handle_valid(ped) then
            failed = failed or "no player ped"
            phase = "finish"
            return
        end
        target = ped
        local ok_v, veh = try("PED::GET_VEHICLE_PED_IS_USING", "h,b->h", ped, false)
        if ok_v and vise.native.handle_valid(veh) then
            local ok_ex, exists = try("ENTITY::DOES_ENTITY_EXIST", "h->b", veh)
            if ok_ex and exists then
                target = veh
                in_vehicle = true
            end
        end
        try("ENTITY::FREEZE_ENTITY_POSITION", "h,b->", target, true)
        try("STREAMING::SET_FOCUS_POS_AND_VEL", "v3,v3->", TP[1], TP[2], TP[3], 0.0, 0.0, 0.0)
        local ok_ls, started = try("STREAMING::LOAD_SCENE_START_SPHERE", "v3,f32,i32->b", TP[1], TP[2], TP[3], 60.0, 0)
        load_scene = ok_ls and started == true
        try("STREAMING::REQUEST_COLLISION_AT_COORD", "v3->", TP[1], TP[2], TP[3])
        phase = "streaming"
    elseif phase == "streaming" then
        elapsed += step
        try("STREAMING::REQUEST_COLLISION_AT_COORD", "v3->", TP[1], TP[2], TP[3])
        local scene_ready = not load_scene
        if load_scene then
            local ok_l, loaded = try("STREAMING::IS_LOAD_SCENE_LOADED", "->b")
            scene_ready = ok_l and loaded == true
        end
        local ok_c, collision = try("ENTITY::HAS_COLLISION_LOADED_AROUND_POSITION", "v3->b", TP[1], TP[2], TP[3])
        if scene_ready and ok_c and collision == true then
            ready += 1
        else
            ready = 0
        end
        if (ready >= READY_SAMPLES and elapsed >= STREAM_MIN_WAIT_S) or elapsed >= STREAM_TIMEOUT_S then
            -- (A route's first point is in the air: the player is held there, at its height.)
            local z = TP[3] + (if ROUTE ~= nil then 0.0 elseif in_vehicle then 0.8 else 0.4)
            call("ENTITY::SET_ENTITY_COORDS_NO_OFFSET", "h,v3,b,b,b,f32->", target, TP[1], TP[2], z, false, false, false, 0.0)
            try("ENTITY::SET_ENTITY_HEADING", "h,f32->", target, TP[4])
            if ROUTE ~= nil then
                hold(target)
            else
                if in_vehicle then
                    try("VEHICLE::SET_VEHICLE_ON_GROUND_PROPERLY", "h,b,i32,b->b", target, true, 0, true)
                else
                    try("ENTITY::PLACE_ENTITY_ON_GROUND_PROPERLY", "h,b->b", target, false)
                end
                try("ENTITY::FREEZE_ENTITY_POSITION", "h,b->", target, false)
            end
            phase = "settling"
        end
    elseif phase == "settling" then
        settled += step
        if settled >= SETTLE_S then
            if load_scene then
                try("STREAMING::LOAD_SCENE_STOP", "->")
            end
            try("STREAMING::CLEAR_FOCUS", "->")
            phase = "finish"
        end
    end
    if phase == "finish" then
        phase = "over"
        if failed ~= nil then
            say("failed: " .. failed)
        else
            say("done" .. clock_note)
        end
    end
end)
'@
function Get-WorldLua([string]$id, $g, [string]$mode = 'step', [bool]$afterRoute = $false) {
    $num = { param($v) ([double]$v).ToString('0.0###', $Inv) }
    $tp = if ($g -and $g.Teleport) { '{ ' + ((0..2 | ForEach-Object { & $num $g.Teleport[$_] }) -join ', ') + ', ' + (& $num ($g.Teleport[3] * [Math]::PI / 180)) + ' }' } else { 'nil' }
    $time = if ($g -and $g.Time) { "{ $($g.Time[0]), $($g.Time[1]) }" } else { 'nil' }
    $weather = if ($g -and $g.Weather) { "`"$($g.Weather)`"" } else { 'nil' }
    $route = if ($g -and $g.Route) {
        $points = @($g.Route.Points | ForEach-Object { $p = $_; '{ ' + ((0..2 | ForEach-Object { & $num $p[$_] }) -join ', ') + ' }' })
        "{ speed = $(& $num $g.Route.Speed), points = { $($points -join ', ') } }"
    } else { 'nil' }
    $WorldLua.Replace('@ID@', $id).Replace('@MODE@', $mode).Replace('@TP@', $tp).Replace('@TIME@', $time).Replace('@WEATHER@', $weather).Replace('@ROUTE@', $route).Replace('@AFTER_ROUTE@', $(if ($afterRoute) { 'true' } else { 'false' }))
}
# The heading (degrees; 0 north, counter-clockwise, as the game's) from one point to another.
function Get-Heading($a, $b) { [Math]::Atan2(-($b[0] - $a[0]), $b[1] - $a[1]) * 180 / [Math]::PI }

# Suite-only helpers. Plan imports the parser and these functions without running the gate.
function Read-SuiteLane($path) {
    if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing suite lane file $path" }
    try {
        # Parse and hash the same bytes, including any UTF-8 BOM in the hash.
        $bytes=[IO.File]::ReadAllBytes($path)
        $json=[Text.UTF8Encoding]::new($false,$true).GetString($bytes).TrimStart([char]0xfeff)
        $data=ConvertFrom-Json -InputObject $json
    } catch { throw "unreadable suite lane file $path ($_)" }
    if ($data.install -isnot [string] -or $data.install -notmatch '^[a-z]:\\[^;|\r\n]+$') { throw 'suite lane requires absolute install folder' }
    if ($data.preset -isnot [string] -or $data.preset -cnotmatch '^[a-zA-Z0-9_-]+$') { throw 'invalid suite lane preset name' }
    if ($data.replacement_rule -isnot [string] -or $data.replacement_rule -cne 'beside-exe') { throw 'suite replacement rule must be beside-exe' }
    if ($data.replacement_sha256 -isnot [string] -or $data.replacement_sha256 -notmatch '^[a-f0-9]{64}$') { throw 'invalid suite replacement SHA-256' }
    if ($data.more -isnot [pscustomobject]) { throw 'suite lane more must be an object' }
    $switches=[ordered]@{}
    foreach ($item in $data.more.psobject.Properties) {
        # Batch rows are ASCII tokens. The runner decodes semicolons as commas.
        if ($item.Name -cnotmatch '^VICITY_[A-Z0-9_]+$' -or $item.Name -eq 'VICITY_SHADER_REPLACE' -or
            $item.Value -isnot [string] -or $item.Value -cnotmatch '^[!-~]+$' -or $item.Value -match '[;"|]') {
            throw "invalid suite lane switch $($item.Name)"
        }
        $switches.Add($item.Name,$item.Value)
    }
    if ($switches.VICITY_RENDER_AUDIT -cne '1') { throw 'suite requires VICITY_RENDER_AUDIT=1' }
    $sha=[Security.Cryptography.SHA256]::Create()
    try { $hash=[BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-','').ToLowerInvariant() } finally { $sha.Dispose() }
    @{Install=$data.install.TrimEnd('\');Preset=$data.preset;More=$switches;Sha=$hash;Replacement=$data.replacement_sha256.ToLowerInvariant()}
}
function Get-SuiteReplacementHash($folder) {
    if (!(Test-Path -LiteralPath $folder -PathType Container)) { throw "missing replacement folder $folder" }
    $root=[IO.DirectoryInfo]::new($folder)
    $pending=[Collections.Generic.Stack[IO.FileSystemInfo]]::new()
    $pending.Push($root)
    $files=[Collections.Generic.SortedDictionary[string,string]]::new([StringComparer]::Ordinal)
    while ($pending.Count) {
        $item=$pending.Pop()
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "replacement link refused $item" }
        if ($item -is [IO.DirectoryInfo]) {
            foreach ($child in $item.EnumerateFileSystemInfos()) { $pending.Push($child) }
        } else {
            $name=$item.FullName.Substring($root.FullName.TrimEnd('\').Length+1).Replace('\','/')
            $hash=Get-Sha256 $item.FullName
            if (!$hash) { throw "unreadable replacement file $name" }
            $files.Add($name,$hash)
        }
    }
    if (!$files.Count) { throw "empty replacement folder $folder" }
    $lines=foreach ($name in $files.Keys) { "$name|$($files[$name])" }
    Get-TextSha256 ($lines -join "`n")
}
function Get-SuiteReplacement($policy,$engine,$requested) {
    $folder=Join-Path (Split-Path -Parent $engine) 'shader-replace'
    if ($null -ne $requested -and $requested -ne $folder) { throw "VICITY_SHADER_REPLACE must be beside the exe ($folder)" }
    $actual=Get-SuiteReplacementHash $folder
    if ($actual -cne $policy.Replacement) { throw "replacement digest differs for $folder (got $actual, expected $($policy.Replacement))" }
    $folder
}
function Get-SuiteManifest($root) {
    $m = Get-Content -Raw -LiteralPath "$root\routes.json" | ConvertFrom-Json
    if ($m.version -cne 's93-v1' -or $m.validated -isnot [bool] -or $m.validated -or $m.guard_ms -ne 3000 -or
        ($m.scenes.id -join ',') -cne 'house,city,streaming,sunset,wet-night,low-flyover,water' -or
        ($m.scenes.kind -join ',') -cne 'on-foot,drive,drive,on-foot,on-foot,flyover,boat') { throw 'invalid diagnostic manifest' }
    $m
}
function Get-SuiteDistance($a,$b) {
    [Math]::Sqrt([Math]::Pow($a[0]-$b[0],2)+[Math]::Pow($a[1]-$b[1],2)+[Math]::Pow($a[2]-$b[2],2))
}
function Assert-SuiteFlight($g) {
    if ($g.Route.Points.Count -ne 2 -or (Get-SuiteDistance $g.Route.Points[0] $g.Route.Points[1]) -lt 38*$g.Route.Speed) {
        throw 'need straight corridor through release'
    }
}
function Set-SuiteVehicle($r,$entry,$g) {
    if ($entry.vehicle_confirmed -isnot [bool] -or !$entry.vehicle_confirmed -or "$($entry.seat)" -ne '-1' -or
        $entry.model -isnot [string] -or $entry.model -cnotmatch '^0x[0-9A-F]{16}\z') { throw 'driver setup or model unconfirmed' }
    if ($entry.kind -eq 'drive') {
        if ($entry.door.Count -ne 4) { throw 'missing driver door' }
        foreach ($v in $entry.door) { [void](ConvertTo-Number $v -100000 100000 'door') }
    }
    if ($null -ne $entry.task) {
        if ($entry.task -isnot [array] -or $entry.task.Count -ne 4 -or $entry.setup.Count -or $g.Steps.Count) { throw 'task needs destination and speed without replay' }
        foreach ($v in $entry.task[0..2]) { [void](ConvertTo-Number $v -100000 100000 'destination') }
        [void](ConvertTo-Number $entry.task[3] 1 100 'target speed')
    } elseif (!$entry.setup.Count -or (!($r.Scout -and !$g.Steps.Count) -and !@($g.Steps | Where-Object { $_.T -eq 0 -and $_.Text -cmatch '^trigger r (.+)$' -and [double]$Matches[1] -gt 0 }).Count)) {
        throw 'driver setup or throttle'
    }
    $r.Kind=$entry.kind; $r.Entry=$entry
}
# Manual lab evidence in the hashed route manifest. Both controls must
# identify different visits. No truthiness or string-to-number conversion.
function Test-SuiteControls($m) {
    foreach ($field in 'interior','water','oncar') {
        $pair=$m.'getters-confirmed'.$field
        foreach ($control in $pair.negative,$pair.positive) {
            if ($control.run -isnot [string] -or $control.run -cnotmatch '^[a-f0-9]{32}\z' -or
                ($control.value -isnot [int] -and $control.value -isnot [long])) { return $false }
        }
        $max=if ($field -eq 'interior') { 2147483647 } else { 1 }
        if ($pair.negative.run -eq $pair.positive.run -or $pair.negative.value -ne 0 -or
            $pair.positive.value -lt 1 -or $pair.positive.value -gt $max) { return $false }
    }
    return $true
}
function Set-Full7Route($r,$m,$root,$path,$scenario) {
    $dry=$scenario.Name -ceq 's93-v2-full7-dry'
    $hash=if ($dry) { $m.dry_sha256 } else { $m.scenario_sha256 }
    if ($scenario.Name -cnotin 's93-v2-full7','s93-v2-full7-dry' -or
        (!$dry -and [IO.Path]::GetFullPath($path) -ne "$root\full7.scenario") -or $scenario.Sha -cne $hash -or
        $m.schema -cne 'vicity-diagnostic/2' -or $m.suite -cne 'full7-v2' -or $m.revision -ne 13 -or
        $m.rain_stable_ms -ne 10000 -or $m.rain_warmup_limit_ms -ne 120000 -or $m.rain_settle_limit_ms -ne 60000 -or
        $m.unscored_before -cne 'wet-street' -or
        $m.validated -isnot [bool] -or $m.validated -or $m.guard_ms -ne 3000 -or $m.duration_ms -ne 30000 -or
        ($m.checkpoints_ms -join ',') -cne '10000,20000' -or $m.render_policy -cne 'native' -or
        $m.render -cne '2560x1440' -or $m.output -cne $m.render -or $m.preset -cne 'Ultra' -or
        $m.rt -isnot [bool] -or !$m.rt -or $m.fg -isnot [bool] -or $m.fg -or
        ($m.scenes.id -join ',') -cne 'yard,wet-street,metro,mixer,underwater,interior,low-flyover' -or
        ($scenario.Segments.Name -join ',') -cne ($m.scenes.id -join ',')) { throw 'invalid Full7 definition or scenario digest' }
    for ($i=0;$i -lt 7;$i++) {
        $g=$scenario.Segments[$i]; $scene=$m.scenes[$i]
        if ($g.Steps.Count -or $g.Seconds -ne 30 -or !$g.Teleport -or !$g.Time -or
            $g.Weather -cne @('CLEAR','RAIN','RAIN','CLEAR','CLEAR','CLEAR','CLEAR')[$i] -or
            $g.Settle -ne @(30,20,30,10,10,10,10)[$i] -or
            [bool]$g.Route -ne ($i -eq 6) -or $scene.camera.Count -ne 6 -or
            $scene.camera[3] -ne $g.Teleport[3] -or $scene.camera[4] -ne -8 -or $scene.camera[5] -ne 60 -or
            $scene.interior -ne @(0,0,0,0,0,126465,0)[$i] -or $scene.water -ne [int]($i -eq 4) -or
            $scene.oncar -ne [int]($i -eq 3)) { throw "invalid Full7 scene $($g.Name)" }
        foreach ($v in $scene.camera) { [void](ConvertTo-Number $v -100000 100000 'camera') }
        if ($g.Route) {
            Assert-SuiteFlight $g
            if ($scene.flight_pins.Count -ne 2) { throw 'missing flight pins' }
        }
    }
    # Use the r9 survey placement, params hold, receipts and release. Evaluate
    # properties after shutdown so one failed view cannot abort the next one.
    $r.Full7=$m
    $r.Dry=$dry
    $r.Scout=$true
    $r.Points=$scenario.Segments
    $r.Visits=@()
    $r.Definition=Get-Sha256 "$root\routes.json"
    $r
}
function Get-SuiteRoute($m,$root,$path,$scenario,$policy,[switch]$Single,[switch]$ProvenOnly) {
    if (!$policy -or $scenario.Save -cne $policy.Preset) { throw "suite preset differs (expected $($policy.Preset), got $($scenario.Save))" }
    $g = $scenario.Segments[0]
    $id = $g.Name
    $probe = $scenario.Name -ceq 's93-scout-probe'
    $scout = $scenario.Name -cmatch '^s93-scout-[a-z0-9-]+$'
    $cameraProbe = $scenario.Name -ceq 's93-scout-camera-survey'
    $full7 = $scenario.Name -match '^s93-v2-'
    $survey = $full7 -or $cameraProbe -or $scenario.Name -cin 's93-scout-survey','s93-scout-proven-survey'
    $legacy = $ProvenOnly -or $scenario.Name -cin 's93-scout-proven','s93-scout-proven-survey','s93-scout-proven-probe'
    if ($scenario.Name -ceq 's93-scout-proven-probe') { $probe=$true }
    if ($legacy -and (!$scout -or $g.Route -or $scenario.Name.StartsWith('s93-scout-replay-'))) {
        throw 'ProvenOnly requires a placement scout'
    }
    $fixed = @{Intro='Skip';Controls='Controller only';Profile='Ultra';DetailPreset='Ultra';Console='Series X'
        RayTracing='Profile';Resolution='1440p';Upscaler='Off';UpscaleQuality='Native';FrameRate='Uncapped'
        FrameGen='Off';Compile='Complete';Overlay='Off';Mods='Off';Multiplayer='Off';FirstPerson='Off'
        DepthOfField='On';Vignette='On';Extra=''}
    foreach ($k in $fixed.Keys) {
        if ($scenario.Set[$k] -cne $fixed[$k]) { throw "suite requires $k=$($fixed[$k])" }
    }
    if ($scenario.Set.Count -ne $fixed.Count -or $scenario.Env.Count -or
        (!$survey -and $scenario.Segments.Count -ne 1) -or $scenario.MenuButton -ne 'A' -or $scenario.MenuPeriod -ne 3 -or
        $scenario.Warmup -ne 10 -or !$g.Teleport -or !$g.Time -or !$g.Weather) { throw 'suite header or world' }
    $r = @{ProvenOnly=$legacy;ControlsOK=Test-SuiteControls $m;Survey=$survey;Probe=$probe;Scout=$scout;Placed=0;Boot=40;Setup=@();Kind='on-foot';Nonce=[guid]::NewGuid().ToString('N')
        Seq=0;Tick=0;Stage=0;Pad=@();Pending=@{};Buffer='';Offset=0L;Trace=New-Object Collections.Generic.List[string]}
    if ($full7) { return Set-Full7Route $r $m $root $path $scenario }
    $entry = $m.scenes | Where-Object id -CEQ $id
    if ($scout) {
        if ($cameraProbe -and $legacy) { throw 'camera survey incompatible with ProvenOnly' }
        $r.CameraProbe=$cameraProbe
        $r.Points=@($scenario.Segments)
        $r.Visits=@()
        if ($scenario.Segments.Count -gt 20) { throw 'at most 20 survey points' }
        foreach ($point in $scenario.Segments) {
            if ($cameraProbe -and ($point.Teleport -join ',') -eq ($g.Teleport -join ',') -and $point.Settle -lt 30) {
                throw 'camera trials require 30 s settle'
            }
            if ($point.Seconds -ne 30 -or !$point.Teleport -or !$point.Time -or !$point.Weather -or $point.Settle -lt 10 -or
                ($survey -and ($point.Name -cnotmatch '^[a-z0-9-]{1,32}$' -or $point.Route -or $point.Steps.Count))) { throw 'invalid 30 s scout point' }
        }
        if ($probe -and ($g.Route -or $g.Time[0] -ne 12 -or $g.Time[1] -ne 0 -or $g.Weather -ne 'CLEAR')) { throw 'probe requires CLEAR noon' }
        if ($g.Route) {
            Assert-SuiteFlight $g
            if ($g.Steps.Count) { throw 'no flight pad steps' }
            $r.Kind='flyover'
        }
        # Only the explicit replay prefix can opt into a local boarding recipe.
        if (!$scenario.Name.StartsWith('s93-scout-replay-')) { return $r }
        if ($entry.kind -notin 'drive','boat' -or $g.Route) { throw 'replay needs city, streaming or water' }
    }
    if (!$scout -and (!$entry -or $scenario.Name -cne "s93-v1-$id" -or [IO.Path]::GetFullPath($path) -ne "$root\$id.scenario" -or
        $entry.scenario_sha256 -ne $scenario.Sha -or $g.Seconds -ne 30 -or $g.Settle -lt 10 -or
        (!$Single -and ($m.getters_confirmed -isnot [bool] -or !$m.getters_confirmed)) -or
        $entry.getters_confirmed -isnot [bool] -or !$entry.getters_confirmed -or "$($m.boot_presses)" -notmatch '^([1-9]|[1-3]\d|40)$' -or
        ($entry | ConvertTo-Json -Depth 8) -match '[<>]' -or !$entry.camera -or $entry.setup -isnot [array] -or
        $entry.camera -isnot [array] -or $entry.camera.Count -ne 3 -or $entry.headings_deg.Count -ne 4 -or
        $entry.pins.Count -ne 4 -or ($entry.kind -ne 'on-foot' -and $entry.radius_m -lt 5) -or $entry.radius_m -is [string] -or $entry.radius_m -le 0 -or
        $entry.radius_m -gt @{house=1;city=8;streaming=15;sunset=1;'wet-night'=1;'low-flyover'=5;water=8}[$id])) { throw "unresolved or invalid route $id (expected $($entry.scenario_sha256), read $($scenario.Sha), $($entry.pins.Count) pins, scene confirmed=$($entry.getters_confirmed), suite confirmed=$($m.getters_confirmed))" }
    if (!$scout -and !$r.ControlsOK) { throw 'getters-confirmed requires positive and negative controls for interior, water and oncar' }
    [void](ConvertTo-Number $entry.heading_deg 0 360 'heading')
    $r.Boot=[int]$m.boot_presses; $r.Kind=$entry.kind; $r.Entry=$entry
    if ($null -ne $entry.control_hash -and "$($entry.control_hash)" -cnotmatch '^[1-9][0-9]{0,9}$') { throw 'invalid control hash' }
    if ($entry.control_hash) { [void](ConvertTo-Number $entry.control_hash 1 4294967295 'control') }
    if ($entry.kind -in 'drive','boat') {
        Set-SuiteVehicle $r $entry $g
        if (!$scout -and !$entry.task -and !$entry.control_hash) { throw 'replay needs confirmed accelerator control hash' }
    }
    elseif ($null -ne $entry.task -or $entry.model) { throw 'unexpected vehicle fields' }
    if (!$scout) {
        [void](ConvertTo-Number $entry.camera[0] 0 360 'camera yaw')
        [void](ConvertTo-Number $entry.camera[1] -89 89 'pitch')
        [void](ConvertTo-Number $entry.camera[2] 1 130 'FOV')
        foreach ($v in $entry.headings_deg) { [void](ConvertTo-Number $v 0 360 'pin heading') }
        if ($entry.headings_deg[0] -ne $entry.heading_deg) { throw 'start heading mismatch' }
        $minute=$g.Time[0]*60+$g.Time[1]
        if ($entry.minute_of_day -ne $minute) { throw 'clock pin mismatch' }
        if ($id -eq 'wet-night') {
            if ($minute -ne 1380 -or $g.Weather -ne 'RAIN' -or $g.Settle -lt 20) { throw 'wet-night conditions' }
        } elseif ($g.Weather -ne 'CLEAR' -or ($id -ne 'sunset' -and $minute -ne 720)) { throw "$id conditions" }
        foreach ($pin in $entry.pins) {
            if ($pin -isnot [array] -or $pin.Count -ne 3) { throw 'need four xyz pins' }
            foreach ($v in $pin) { [void](ConvertTo-Number $v -100000 100000 'pin') }
        }
        for ($i=0;$i -lt 4;$i++) {
            for ($j=0;$j -lt $i;$j++) {
                $gap=Get-SuiteDistance $entry.pins[$i] $entry.pins[$j]
                if ($r.Kind -eq 'on-foot') {
                    if ($gap -gt 2 -or $entry.radius_m -gt 1) { throw 'stationary drift' }
                } elseif ($gap -le 2*$entry.radius_m) { throw 'zero or overlapping route' }
            }
        }
    }
    foreach ($step in $g.Steps) {
        if ($step.T -ge $g.Seconds) { throw 'pad step at or after end' }
    }
    foreach ($s in $entry.setup) {
        $w=$s -split ' '
        $at=ConvertTo-Number $w[0] 0 30 'setup'
        Test-PadStep $w[1..($w.Count-1)]
        if ($r.Setup.Count -and $at -lt $r.Setup[-1].T) { throw 'setup order' }
        $r.Setup += [pscustomobject]@{T=$at;Text=($s -split ' ',2)[1]}
    }
    if ($r.Kind -notin 'drive','boat' -and $g.Steps.Count) { throw 'no timed pad motion here' }
    if ([bool]$g.Route -ne ($r.Kind -eq 'flyover')) { throw 'wrong flight slot' }
    if ($g.Route) { Assert-SuiteFlight $g }
    $r
}
function Assert-SuiteOptions($policy) {
    if (!$Reporter -or !$Exe -or !$Foreground -or $MaxBackgroundCpuPercent -ne 12 -or $AllowUnconfirmedWorld -or
        $NoStallStop -or $SkipSeconds -or $ActivityCheck -or $PlayLines -ne 2 -or $PlayDraws -ne 1000 -or
        ($VerifyRender -and $VerifyRender -ne 'Native1440')) { throw 'suite requires batch runner options' }
    if ($Install -ne $policy.Install) { throw "suite install differs (expected $($policy.Install), got $Install)" }
    $preset="$Install\saves\presets\$($policy.Preset)"
    if ($savePreset -notin $preset,"$preset.zip") { throw "suite preset differs (expected $preset or zip, got $savePreset)" }
    if (!$Set.CacheDir) { throw 'missing suite CacheDir' }
    foreach ($k in $Set.Keys) {
        if ($k -eq 'CacheDir' -and $Set[$k] -match '^[a-z]:\\[\w.\\-]+$') { continue }
        if (!$sc.Set.Contains($k) -or $Set[$k] -cne $sc.Set[$k]) { throw "suite setting conflict $k" }
    }
    # Detail entries in the ini override DetailPreset. Resolve them to Profile
    # only in this launcher's per-run overrides, leaving the bench ini alone.
    foreach ($k in $iniSet.Keys) {
        if ($k -like 'D_*') { $over[$k]='Profile' }
    }
    foreach ($k in $policy.More.Keys) {
        if (!$More.ContainsKey($k)) { throw "missing suite switch $k" }
        if ([string]$More[$k] -cne $policy.More[$k]) { throw "suite switch value differs for $k" }
    }
    foreach ($k in $More.Keys) {
        if ($k -cne 'VICITY_SHADER_REPLACE' -and $k -cnotin $policy.More.Keys) { throw "extra suite switch $k" }
    }
    if (!$More.VICITY_SHADER_REPLACE) { throw 'missing suite switch VICITY_SHADER_REPLACE' }
    $null=Get-SuiteReplacement $policy $Exe $More.VICITY_SHADER_REPLACE
}
function Get-SuiteLua($r,$g) {
    $WorldLua=[IO.File]::ReadAllText("$Here\suite-world.luau")
    $anchor='nil'
    if ($r.Full7) {
        $r.Kind=if ($g.Route) { 'flyover' } else { 'on-foot' }
        $pin=($r.Full7.scenes | Where-Object id -CEQ $g.Name).camera
        $anchor='{'+(($pin[0..2] | ForEach-Object { ([double]$_).ToString($Inv) }) -join ',')+'}'
    }
    $wait='false, nil, nil'
    if ($r.Full7 -and $g.Weather -eq 'RAIN') {
        $limit=if ($r.Priming) { $r.Full7.rain_warmup_limit_ms } else { $r.Full7.rain_settle_limit_ms }
        $wait="$(([bool]$r.Priming).ToString().ToLowerInvariant()), $([int]$r.Full7.rain_stable_ms), $([int]$limit)"
    }
    $WorldLua=$WorldLua.Replace('@RAIN_WAIT@',$wait).Replace('@FULL7_CAMERA@',$anchor)
    $trials=$r.CameraProbe -and ($g.Teleport -join ',') -eq ($r.Points[0].Teleport -join ',')
    $WorldLua=$WorldLua.Replace('@CAMERA_PROBE@',$trials.ToString().ToLowerInvariant())
    # Keep the long rain lead at 30 s of camera time, shifting its start
    # against weather age. The 20 and 30 s visits start it immediately.
    $delay=if ($r.CameraProbe -and $g.Weather -eq 'RAIN' -and !$trials -and $g.Settle -gt 30) { $g.Settle-30 } else { 0 }
    $WorldLua=$WorldLua.Replace('@CAMERA_DELAY@',$delay.ToString($Inv))
    $door='nil'
    if ($r.Kind -eq 'drive') {
        $p=@($r.Entry.door); $p[3]=[double]$p[3]*[Math]::PI/180
        $door='{'+(($p | ForEach-Object { ([double]$_).ToString($Inv) }) -join ',')+'}'
    }
    $heading=if ($r.Entry) { [double]$r.Entry.heading_deg } else { [double]$g.Teleport[3] }
    $startYaw=$heading.ToString($Inv)
    $view=if ($r.ProvenOnly -or $r.Scout) { $heading,-8,60 } else { $r.Entry.camera }
    $camera='{'+(($view | ForEach-Object { ([double]$_).ToString($Inv) }) -join ',')+'}'
    $task=if ($r.Entry.task) { '{'+(($r.Entry.task | ForEach-Object { ([double]$_).ToString($Inv) }) -join ',')+'}' } else { 'nil' }
    $control=if ($r.Entry.control_hash) { [string]$r.Entry.control_hash } else { 'nil' }
    $WorldLua=$WorldLua.Replace('@VIEW@',$camera).Replace('@SURVEY@',([bool]$r.Survey).ToString().ToLowerInvariant())
    $WorldLua=$WorldLua.Replace('@TASK@',$task).Replace('@CONTROL@',$control)
    $WorldLua=$WorldLua.Replace('@PROVEN@',([bool]$r.ProvenOnly).ToString().ToLowerInvariant())
    $WorldLua=$WorldLua.Replace('@CONFIRMED@',([bool]$r.ControlsOK).ToString().ToLowerInvariant())
    $WorldLua=$WorldLua.Replace('@START_YAW@',$startYaw)
    $setup=if ($r.Setup.Count) { $r.Setup[-1].T.ToString($Inv) } else { '0' }
    $WorldLua=$WorldLua.Replace('@SCOUT@',$r.Scout.ToString().ToLowerInvariant())
    $WorldLua=$WorldLua.Replace('@DOOR@',$door).Replace('@MODEL@',[string]$r.Entry.model).Replace('@SETTLE@',$g.Settle.ToString($Inv)).Replace('@SETUP@',$setup).Replace('@PROBE@',$r.Probe.ToString().ToLowerInvariant())
    Get-WorldLua $r.Nonce $g $r.Kind
}
function Send-SuitePad($r,$text) {
    $id=$r.Pad.Count+1
    $line="$text`n"
    $expected=($r.Pad -join "`n")
    if ($expected) { $expected+="`n" }
    Add-Line "pad request $id $text"
    # Match Send-Pad's five attempts. A failed append can still have written
    # bytes. Re-read before retrying so a press is never sent twice.
    for ($attempt=1; $attempt -le 5; $attempt++) {
        try {
            if ($attempt -gt 1) {
                $actual=[IO.File]::ReadAllText($liveFile)
                if ($actual -ceq ($expected+$line)) { break }
                if ($actual -cne $expected) { throw "partial pad write $id" }
            }
            [IO.File]::AppendAllText($liveFile,$line,[Text.Encoding]::ASCII)
            if ([IO.File]::ReadAllText($liveFile) -cne ($expected+$line)) { throw "partial pad write $id" }
            break
        } catch [IO.IOException] {
            if ($attempt -eq 5) { throw "pad write $id failed: $_" }
            Start-Sleep -Milliseconds 10
        }
    }
    $r.Pad+=$text
    if ($text -match '^(down|press) (\w+)') { $r.Pending[$Matches[2]]=$true }
    if ($text -match '^up (\w+)') { $r.Pending.Remove($Matches[1]) }
    Add-Line "pad written $id $text"
}
function Reset-SuitePad($r) {
    foreach ($b in @($r.Pending.Keys | Sort-Object)) { Send-SuitePad $r "up $b" }
    foreach ($s in 'stick l 0 0','stick r 0 0','trigger l 0','trigger r 0') { Send-SuitePad $r $s }
}
function Assert-SuitePad($r,$lines) {
    $actual=@(foreach ($l in $lines) {
        if ($l -match 'input live: (?!lines added)(.+)$') { $Matches[1].Trim() }
    })
    if ($actual.Count -ne $r.Pad.Count) { throw 'missing or extra parsed pad step' }
    for ($i=0;$i -lt $actual.Count;$i++) {
        $want=$r.Pad[$i]
        if ($want -match '^press (\w+)(?: (\d+))?$') {
            $ms=if ($Matches[2]) { [int]$Matches[2] } else { 150 }
            $want="press $($Matches[1]) $ms ms"
        }
        $a=$actual[$i].Split(' '); $b=$want.Split(' ')
        if ($a.Count -ne $b.Count) { throw "skipped pad $i" }
        for ($j=0;$j -lt $a.Count;$j++) {
            if ($a[$j] -ne $b[$j] -and ($j -lt 2 -or [single]$a[$j] -ne [single]$b[$j])) { throw "pad mismatch $i" }
        }
    }
}
function Assert-SuiteLoad($detail) {
    if ($detail -notmatch ' max_load_ms=(\d+)(?: |$)' -or [long]$Matches[1] -ge 20000) {
        throw 'collision/load timeout or missing load evidence'
    }
}
# Shared with Collect. Require the complete final field even when XYZ survived.
function Read-SuiteSample($detail,[switch]$Scout,[switch]$ProvenOnly) {
    $xyz='(?:-?[0-9]{1,6}\.[0-9]{3}|\?)'
    $pattern="^ x=(?<x>$xyz) y=(?<y>$xyz) z=(?<z>$xyz)" +
        ' yaw=(?<yaw>-0\.00|[0-9]{1,3}\.[0-9]{2}|\?) speed=(?<speed>[0-9]{1,3}\.[0-9]{2}|1000\.00|\?)' +
        ' hour=(?<hour>[01]?[0-9]|2[0-3]|\?) minute=(?<minute>[0-5]?[0-9]|\?) actor=(?<actor>ped|vehicle)' +
        ' driver=(?<driver>0|1|unknown) model=(?<model>0x[0-9A-F]{16}|unknown)\z'
    if ($ProvenOnly) { $pattern=$pattern.Replace('0-9A-F','0-9A-Fa-f') }
    if ($detail -cnotmatch $pattern) { throw 'truncated trace' }
    $values=$Matches
    if (!$Scout -and '?' -in $values.x,$values.y,$values.z) { throw 'missing position' }
    if ($values.yaw -ne '?' -and [double]$values.yaw -ge 360) { throw 'invalid yaw' }
    $values
}
function Read-SuiteObservation($event,$detail,[switch]$ProvenOnly) {
    $pattern=switch ($event) {
        camera {
            ' attempt=(?<attempt>game|r8|activated|scripted|eased|params) x=(?<x>-?\d{1,6}\.\d{3}|\?) y=(?<y>-?\d{1,6}\.\d{3}|\?) z=(?<z>-?\d{1,6}\.\d{3}|\?)' +
            ' roll=(?<roll>-?\d{1,3}\.\d\d|\?) enabled=(?<enabled>[01?]) game=(?<game>[01?]) idle=(?<idle>[01?])' +
            ' gyaw=(?<gyaw>\d{1,3}\.\d\d|\?) gpitch=(?<gpitch>-?\d{1,3}\.\d\d|\?) gfov=(?<gfov>\d{1,3}\.\d\d|\?)'
        }
        view {
            ' yaw=(?<yaw>\d{1,3}\.\d\d|\?) pitch=(?<pitch>-?\d{1,3}\.\d\d|\?) fov=(?<fov>-?\d{1,3}\.\d\d|\?) active=(?<active>[01?])' +
            ' prev=(?<prev>-?\d{1,10}|\?) next=(?<next>-?\d{1,10}|\?) (?:weather=(?<weather>[A-Z]{1,10})|want=(?<want>-?\d{1,10}|\?)) frozen=(?<frozen>[01?])' +
            ' rain=(?<rain>-?\d{1,3}(?:\.\d{1,9})?(?:e[+-]\d{2,3})?|\?) wet=(?<wet>-?\d{1,3}\.\d{3}|\?) paused=(?<paused>[01?])(?: age_ms=(?<age>\d{1,9}) s=(?<tracking>[01]))?'
        }
        surface {
            ' id=(?<id>[a-f0-9]{32}|unknown) interior=(?<interior>\d{1,10}|\?) water=(?<water>[01?]) oncar=(?<oncar>[01?]) boat=(?<boat>[01?]) car=(?<car>[01?]) seat=(?<seat>-?\d{1,2}|\?)' +
            ' ground=(?<ground>-?\d{1,6}\.\d{3}|\?) snap=(?<snap>[01?]) loaded=(?<loaded>[01?]) rt=(?<rt>-?\d\.\d{3}|\?)(?: cam=(?<cam>\d{1,10}|\?)(?: scene=(?<scene>[01?]))?)? done'
        }
        probe {
            if ($detail -like '*=unavailable ok=*') {
                ' (?<missing>[A-Za-z0-9_:]+)=unavailable ok=0(?: return=(?:nil|false|throw|unresolved|void|number|string|true|table|userdata|function|thread|buffer|vector))?'
            } elseif ($detail -like ' attempt=*') {
                ' attempt=(?:r8|activated|scripted|eased|params) (?:begin|released=\d{1,10} exists=[01?])'
            } elseif ($detail -like ' cleanup *') {
                ' cleanup paused=[01?] frozen=[01?]'
            } elseif ($detail -like ' restored *') {
                ' restored game=[01?] idle=[01?] yaw=(?:\d{1,3}\.\d\d|\?) pitch=(?:-?\d{1,3}\.\d\d|\?) fov=(?:\d{1,3}\.\d\d|\?)'
            } elseif ($detail -like '* resolve=*') {
                ' [A-Z0-9_:]+ resolve=(?:0x[A-Fa-f0-9]{16}|[a-z]+)'
            } elseif ($detail -like '* action=*') {
                ' [A-Z0-9_:]+ attempt=(?:game|r8|activated|scripted|eased|params) action=(?:true|false|set) sig=[a-z0-9,]*-> return=[a-z]+'
            } elseif ($detail -eq ' release failed DESTROY_CAM done') {
                ' release failed (?<missing>DESTROY_CAM) done'
            } elseif ($detail -like ' ground=*') {
                ' ground=(?:-?\d{1,6}\.\d{3}|\?|unavailable) attempt=[123] done'
            } elseif ($ProvenOnly) {
                ' (?:[A-Z0-9_:]+ sig=\S+ candidate_units=\S+ raw=\S+|unsupported:VEHICLE::GET_PED_IN_VEHICLE_SEAT no occupied vehicle|unsupported:MISC::GET_CURR_WEATHER_STATE pointer-output camera=unknown indoors=unknown control=unknown|placed(?: (?:x|y|z|req_x|req_y|req_z|d)=(?:-?\d{1,6}\.\d{3}|\?)){7} hour=(?:\d{1,2}|\?) minute=(?:\d{1,2}|\?))'
            } elseif ($detail -like ' placed*') {
                ' placed(?: (?:x|y|z|req_x|req_y|req_z|xy|dz)=(?:-?\d{1,6}\.\d{3}|\?)){8} hour=(?:\d{1,2}|\?) minute=(?:\d{1,2}|\?) done'
            } else { ' [A-Z0-9_:]+ sig=\S+ candidate_units=\S+ raw=\S* ok=[01]' }
        }
        default { throw 'unknown observation' }
    }
    if ($detail -cnotmatch "^$pattern\z") { throw 'truncated trace' }
    $values=$Matches
    if ($event -eq 'view') {
        # Keep older want records readable for offline diagnostics only.
        if ($values.weather -and (!$values.tracking -or $values.weather -cnotin $Weathers)) { throw 'truncated trace' }
        foreach ($key in 'prev','next','want','fov') {
            if ($values[$key] -like '-*') { $values[$key]='?' }
        }
    }
    $values
}
function Test-SuiteRequiredProbe($name) {
    # Diagnostic-only readings are independent of timed camera and surface pins.
    $name -and $name -notin 'MISC::_GET_RAIN_PUDDLE_LEVEL','MISC::GET_RAIN_LEVEL','ENTITY::GET_ENTITY_HEIGHT_ABOVE_GROUND',
        'ENTITY::PLACE_ENTITY_ON_GROUND_PROPERLY','INTERIOR::IS_INTERIOR_SCENE'
}
function Read-SuiteRequest($detail) {
    $pattern='^ created_cam=(?<scripted>[01]) verified=(?<verified>[01]) applied=(?<applied>[01])' +
        ' yaw=(?<yaw>\d{1,3}\.\d\d) rel=(?<rel>-?\d{1,3}\.\d\d) pitch=(?<pitch>-?\d{1,2}\.\d\d) fov=(?<fov>\d{1,3}\.\d\d|\?) frozen=(?<frozen>[01?])(?: cx=(?<cx>-?\d{1,6}\.\d{3}|\?) cy=(?<cy>-?\d{1,6}\.\d{3}|\?) cz=(?<cz>-?\d{1,6}\.\d{3}|\?))?\z'
    if ($detail -cnotmatch $pattern) { throw 'missing camera request or verification' }
    $Matches.Remove(0)
    $Matches
}
function Test-SuiteCamera($v,$yaw,$pitch,$fov,$scripted) {
    if (!$v -or ($scripted -and $v.active -ne '1') -or '?' -in $yaw,$pitch,$fov,$v.yaw,$v.pitch,$v.fov) { return $false }
    [double]$fov -gt 0 -and [double]$v.fov -gt 0 -and [double]$v.fov -le 180 -and
        [math]::Abs(([double]$v.yaw-$yaw+900)%360-180) -le 2 -and
        [math]::Abs([double]$v.pitch-$pitch) -le 2 -and [math]::Abs([double]$v.fov-$fov) -le 1
}
# One map per process, shared across the survey's script reloads. Keep
# conflicts sticky so a later visit also invalidates earlier matching cards.
function Add-SuiteWeather($table,$name,$v) {
    if (!$table[$name]) { $table[$name]=@{values=@{};invalid=$false} }
    $row=$table[$name]
    # Observed weather endpoints in the AMD camera survey.
    # These are read-back IDs, not the JOAAT values used in the request.
    $expected=@{CLEAR='3476688673';RAIN='794157758'}
    if (!$expected.ContainsKey($name) -or $expected[$name] -cne $v.prev) { $row.invalid=$true }
    if ($v.weather -cne $name -or $v.tracking -ne '1' -or $v.frozen -ne '1' -or
        $v.prev -notmatch '^(0|[1-9]\d{0,9})$' -or [long]$v.prev -gt 4294967295 -or $v.next -cne $v.prev) {
        $row.invalid=$true
        return
    }
    if ($row.values.ContainsKey($v.prev)) { return }
    $row.values[$v.prev]=$true
    if ($row.values.Count -gt 1) { $row.invalid=$true }
    foreach ($other in $table.Keys) {
        if ($other -ne $name -and $table[$other].values.ContainsKey($v.prev)) {
            $row.invalid=$table[$other].invalid=$true
        }
    }
}
function Test-SuiteRain($v,$name) {
    if ($name -notin 'CLEAR','RAIN') { return $false }
    if (!$v -or $null -eq $v.rain -or $v.rain -eq '?') { return $false }
    if ($name -eq 'CLEAR') { return [double]$v.rain -eq 0 }
    [double]$v.rain -gt 0 -and [double]$v.rain -le 100
}
function Test-SuiteHeldCamera($frame,$handle,$flight,$request) {
    $cam=$frame.camera
    if ($handle -notmatch '^[1-9]\d{0,9}$' -or [long]$handle -gt 2147483647 -or
        $frame.surface.cam -cne $handle -or $frame.view.active -ne '1' -or $cam.enabled -ne '1' -or
        $cam.attempt -cne 'params' -or $cam.roll -in $null,'?' -or [Math]::Abs([double]$cam.roll) -gt 0.01) { return $false }
    foreach ($axis in 'x','y','z') {
        $target=$request["c$axis"]
        $limit=0.01
        if ($flight) {
            $target=$frame.fields[$axis]
            $limit=1
            if ($axis -eq 'z' -and $target -notin $null,'?') { $target=[double]$target+1.5 }
        }
        if ($target -in $null,'?' -or $cam[$axis] -in $null,'?' -or
            [Math]::Abs([double]$cam[$axis]-[double]$target) -gt $limit) { return $false }
    }
    $true
}
function Get-SuitePose($frame) {
    $v=$frame.view; $c=$frame.camera
    ($v.yaw,$v.pitch,$v.fov,($c.roll -replace '^-0\.00$','0.00'),$c.x,$c.y,$c.z) -join '/'
}
function Get-SuiteRainReading($frame) {
    $v=$frame.view; $f=$frame.fields; $c=$frame.camera
    [ordered]@{tick_ms=$frame.tick;age_ms=$v.age;rain=$v.rain;wet=$v.wet;interior=$frame.surface.interior
        actor=@($f.x,$f.y,$f.z,$f.yaw);camera=@($c.x,$c.y,$c.z,$v.yaw,$v.pitch,$c.roll,$v.fov)
        rendering=$v.active;game=$c.game;idle=$c.idle;attempt=$c.attempt}
}
# Script weather ages measure continuity within one VM. Receipt UTC minus the
# first age estimates each request time across VM reloads, for reporting only.
function Update-Full7Rain($r,$v,$stamp) {
    $age=[long]$v.age
    if (!$r.Rain) {
        $request=[DateTimeOffset]::Parse($stamp,$Inv).AddMilliseconds(-$age)
        if (!$r.FirstRain) { $r.FirstRain=$request }
        $r.Rain=@{offset=[long]($request-$r.FirstRain).TotalMilliseconds
            transitions=New-Object Collections.Generic.List[object]}
    }
    $state=$r.Rain
    $sign=if ($v.rain -ne '?' -and [double]$v.rain -eq 0) { 'zero' }
          elseif (Test-SuiteRain $v RAIN) { 'positive' } else { 'unknown' }
    if ($sign -ne 'unknown' -and $r.LastRainSign -and $r.LastRainSign -ne $sign) {
        $state.transitions.Add([ordered]@{to=$sign;age_ms=$age;since_first_ms=$state.offset+$age;utc=$stamp})
    }
    if ($sign -ne 'unknown') { $r.LastRainSign=$sign }
    if ($sign -ne 'positive' -or $age-$state.age -gt 500) { $state.since=$null }
    $state.age=$age
    $state.positive_ms=0
    if ($sign -eq 'positive') {
        if ($null -eq $state.since) { $state.since=$age }
        $state.positive_ms=$age-$state.since
        if ($state.positive_ms -ge $r.Full7.rain_stable_ms) {
            $r.EstablishedRain=$true
            if ($r.RainCutSeen) { $r.RainRecovered=$true }
        }
    } elseif ($sign -eq 'zero' -and $r.EstablishedRain) {
        $r.RainCutSeen=$true
    }
}
function Start-Full7RainWindow($r,$name) {
    # Preserve the seven marker pairs for the reporter. Veto a failed slot
    # before its marker, even if every later sample happens to be positive.
    $r.PositiveBefore=$r.Rain.positive_ms
    $r.RainFailed=(!$r.RainRecovered -or ($name -eq 'wet-street' -and !$r.WarmRain.ready) -or
        !$r.RainReady -or $r.Stale -or $r.PositiveBefore -lt $r.Full7.rain_stable_ms)
    if ($r.RainFailed) { Add-Line "unscored $name failed weather during rain settle" }
}
function Receive-SuiteEvent($r,$line,$now) {
    if ($line -match 'vicity_gate\.luau: vise\.log dropped (\d+) lines?\b') {
        throw "script log budget exceeded by host: $($Matches[1]) lines"
    }
    $pos=$line.IndexOf("S93 run=$($r.Nonce) ",[StringComparison]::Ordinal)
    if ($pos -lt 0) { return }
    $payload=$line.Substring($pos)
    $stamp=Get-Stamp
    $r.Trace.Add("$stamp $payload")
    if ($payload.Length -gt 256 -or $payload -cmatch '[^ -~]' -or $payload -cnotmatch "^S93 run=$($r.Nonce) seq=([0-9]{1,9}) tick_ms=([0-9]{1,9}) event=(sample|camera|view|surface|probe|skip|setup|world_done|view_ready|motion_ready|release|failure)( .*)?$") { throw 'truncated trace' }
    $n=[int]$Matches[1]; $tick=[long]$Matches[2]; $event=$Matches[3]; $detail=$Matches[4]
    if ($event -eq 'sample') { [void](Read-SuiteSample $detail -Scout:([bool]$r.Scout) -ProvenOnly:([bool]$r.ProvenOnly)) }
    if ($event -in 'camera','view','surface','probe') {
        $obs=Read-SuiteObservation $event $detail -ProvenOnly:([bool]$r.ProvenOnly)
    }
    if ($n -ne $r.Seq+1 -or $tick -lt $r.Tick) { throw 'trace loss or duplicate' }
    $r.Seq=$n; $r.Tick=$tick
    if ($event -eq 'sample') { $r.Last=$now; return }
    if ($event -eq 'view' -and $r.Full7 -and $obs.weather -eq 'RAIN') {
        Update-Full7Rain $r $obs $stamp
    }
    if ($event -in 'camera','view','surface') { return }
    if ($event -eq 'probe') {
        if (!$r.Scout -and (!$obs.missing -or (Test-SuiteRequiredProbe $obs.missing))) { throw "route probe$detail" }
        if ($obs.missing -eq 'stream') { $r.Unstreamed=$true }
        if ($detail -like ' placed *') { $r.Placed++ }
        return
    }
    if ($event -eq 'skip' -and $r.Survey -and !$r.Stage -and $detail -in ' unstreamed',' unsafe-surface') {
        $r.Skip=$detail.Trim(); $r.Stage=4
        return
    }
    if ($event -ne @('setup','world_done','view_ready','motion_ready','release')[$r.Stage] -or $detail -match 'fallback') { throw "route $event$detail" }
    $r.Stage++
    switch ($event) {
        setup { $r.SetupAt=$now; $r.Index=0 }
        world_done {
            if ($r.Priming) {
                Assert-SuiteLoad $detail
                break
            }
            if ($r.Rain) {
                $r.RainReady=($r.Rain.age -le $r.Full7.rain_settle_limit_ms -and
                    $r.Rain.positive_ms -ge $r.Full7.rain_stable_ms)
            }
            if ($r.Scout -and $r.Unstreamed -and $detail -match '^ max_load_ms=\d+\z') {
                Add-Line "world step not confirmed: $($seg.Name): unstreamed"
                break
            }
            Assert-SuiteLoad $detail
            if ($r.Index -ne $r.Setup.Count) { throw 'incomplete setup' }
            Add-Line "world step confirmed: $($seg.Name) $(Get-WorldText $seg)"
        }
        view_ready {
            if ($r.ProvenOnly -and $detail -ceq ' created_cam=unknown camera=unknown') { break }
            $request=Read-SuiteRequest $detail
            if (!$r.Scout -and ($request.verified -ne '1' -or $request.applied -ne '1' -or
                ($request.scripted -eq '1') -ne ($r.Kind -in 'on-foot','flyover'))) { throw 'camera fallback or environment unverified' }
        }
        motion_ready {
            $r.Ready=$now
            Add-Line "route ready: $($seg.Name) run=$($r.Nonce) receipt_s=$now tick_ms=$tick"
        }
        release {
            if (!$r.Ended -and !$r.Skip) {
                if (!$r.Full7 -or !$r.StartUtc) { throw 'early release' }
                # Already released safely. Finish the marker pair and
                # withhold this visit even if the remaining gap is tiny.
                $r.EarlyRelease=$true
            }
            if ($r.Probe -and $r.Placed -ne 2) { throw 'missing probe placement' }
        }
    }
}
function Get-SuitePhase($r,$phase,$now,$deadline) {
    $SuiteStaleSeconds=0.6 # Gate receipt time, pending evidence of VISE flush cadence.
    if ($phase -eq 'prepare' -and $now -ge $deadline) { throw 'suite readiness timeout' }
    if ($r.Stage -lt 4) { return 'prepare' }
    if (!$r.Last -or $now-$r.Last -gt $SuiteStaleSeconds) {
        if (!$r.Full7) { throw 'stale trace' }
        $r.Stale=$true
    }
    if ($phase -eq 'segment') { return $phase }
    if ($now -lt $r.Ready+3) { return 'guard' }
    if ($now -ge $r.Ready+3.5) {
        if (!$r.Full7) { throw 'late start' }
        $r.LateStart=$true
    }
    'settle'
}
function Assert-SuiteQuality($values,$replacement) {
    $paths=@($values -match '^VICITY_SHADER_REPLACE=')
    if ($paths.Count -ne 1 -or $paths[0] -ne "VICITY_SHADER_REPLACE=$replacement") { throw 'effective VICITY_SHADER_REPLACE differs' }
    # release/vicity.ps1 UltraGame. Detail entries can take precedence over a preset.
    $want=@{texture_detail='full';lod_scale='1.5';grass_lod='1.5';small_cull_threshold='0';rt_dynamic_shadows='on'
        texture_streaming_quality='ultra';directional_shadow_quality='ultra';reflection_quality='ultra'
        volumetrics_quality='ultra';particle_quality='ultra';hair_gpu_memory_budget='ultra';rt_directional_shadows='ultra'
        global_illumination_quality='high'}
    foreach ($k in $want.Keys) {
        if ("game: $k = $($want[$k])" -notin $values) { throw "missing Ultra setting $k" }
    }
    if ('VICITY_RENDER_AUDIT=1' -notin $values -or 'VICITY_MNK=0' -notin $values -or
        $values -match '^VICITY_RT=off|^VICITY_(XESS_FG|FRAME_GENERATION)=[234]') { throw 'suite controller, render or generation settings' }
}
function Complete-SuitePoint($r) {
    if ($r.Priming) {
        if ($r.Skip -or !$r.Ready -or $r.Stage -ne 5) { throw 'incomplete rain warm-up' }
        $trace=@($r.Trace -like "* S93 run=$($r.Nonce) *")
        if (!($trace -like '*event=view * weather=RAIN *') -or
            @($trace -match ' event=probe cleanup paused=0 frozen=0$').Count -ne 1 -or
            @($trace -match ' event=probe restored game=1 idle=0 ').Count -ne 1 -or
            @($trace -match ' event=probe attempt=params released=\d+ exists=0$').Count -ne 1) {
            throw 'unconfirmed rain warm-up or cleanup'
        }
        $r.WarmRain=[ordered]@{run=$r.Nonce;end_ms=$r.Rain.age;positive_ms=$r.Rain.positive_ms
            transitions=$r.Rain.transitions.ToArray()
            ready=($r.RainRecovered -and $r.Rain.age -le $r.Full7.rain_warmup_limit_ms -and
                $r.Rain.positive_ms -ge $r.Full7.rain_stable_ms)}
        Add-Line "unscored rain warm-up released run=$($r.Nonce)"
        Add-Line 'build rain_warmup=wet-street'
        $r.Primed=$true
        $r.Priming=$false
    } else { $r.Visits+=@($r.Clone()) }
    $r.Remove('PictureError')
    foreach ($key in 'Rain','RainReady','RainFailed','PositiveBefore','Start','Ended','StartUtc','EndUtc','PictureUtc','Pictures','Ready','Skip','Unstreamed','Source','Last','Stale','LateStart','EarlyRelease') { $r.Remove($key) }
    $r.Nonce=[guid]::NewGuid().ToString('N')
    $r.Seq=$r.Tick=$r.Stage=$r.Placed=0
}
function Read-SuiteFrames($trace,$nonce,[switch]$Scout,[switch]$ProvenOnly) {
    $seq=0; $previous=-1; $view=$surface=$camera=$null
    foreach ($line in $trace) {
        if ($line -cnotmatch "^(\S+Z) S93 run=$nonce seq=([0-9]{1,9}) tick_ms=([0-9]{1,9}) event=(sample|camera|surface|view|probe|skip|setup|world_done|view_ready|motion_ready|release|failure)( .*)?$") { throw 'truncated trace' }
        $stamp=$Matches[1]; $n=[int]$Matches[2]; $tick=[long]$Matches[3]; $event=$Matches[4]; $detail=$Matches[5]
        $seq++
        if ($n -ne $seq -or $tick -lt $previous) { throw 'trace discontinuity' }
        $previous=$tick
        if ($event -eq 'camera') {
            if ($camera -or $view -or $ProvenOnly) { throw 'unexpected camera' }
            $camera=Read-SuiteObservation camera $detail
            $sampleTick=$tick
            continue
        }
        if ($event -eq 'view') {
            if ($view) { throw 'duplicate view' }
            if ($camera -and $sampleTick -ne $tick) { throw 'unpaired camera' }
            $view=Read-SuiteObservation view $detail
            $sampleTick=$tick
            continue
        }
        if ($event -eq 'surface') {
            if (!$view -or $surface -or $sampleTick -ne $tick) { throw 'unpaired surface' }
            $surface=Read-SuiteObservation surface $detail
            continue
        }
        if ($event -eq 'probe') {
            $obs=Read-SuiteObservation probe $detail -ProvenOnly:$ProvenOnly
            if (!$Scout -and (Test-SuiteRequiredProbe $obs.missing)) { throw "route probe$detail" }
            continue
        }
        if ($event -eq 'skip' -and $detail -cnotin ' unstreamed',' unsafe-surface') { throw 'truncated trace' }
        $fields=$null
        if ($event -eq 'sample') {
            $fields=Read-SuiteSample $detail -Scout:$Scout -ProvenOnly:$ProvenOnly
            if (!$ProvenOnly -and (!$surface -or $sampleTick -ne $tick)) { throw 'missing camera or surface' }
        } elseif ($view -or $camera) { throw 'missing sample' }
        [pscustomobject]@{at=[DateTimeOffset]::Parse($stamp,$Inv);tick=$tick;event=$event;detail=$detail
            fields=$fields;view=$view;surface=$surface;camera=$camera}
        $view=$surface=$camera=$null
    }
    if ($view -or $camera) { throw 'missing sample' }
}
function Get-SuitePicture($dir,$visit,$card) {
    if ($visit.PictureError) { return $visit.PictureError }
    if (!$visit.PictureUtc -or !$visit.EndUtc) { return 'unknown' }
    $count=if ($visit.Full7) { 2 } else { 4 }
    if ($visit.Pictures.Count -ne $count) { return 'missing picture request' }
    $until=[DateTimeOffset]::Parse($visit.EndUtc,$Inv).UtcDateTime
    $files=Get-ChildItem -LiteralPath "$dir\frames" -Filter 'frame-*.png' -File
    $names=@()
    $previous=$null
    Add-Type -AssemblyName System.Drawing
    foreach ($stamp in $visit.Pictures) {
        $from=[DateTimeOffset]::Parse($stamp,$Inv).UtcDateTime
        if ($visit.Full7) {
            $late=($from-[DateTimeOffset]::Parse($visit.StartUtc,$Inv).UtcDateTime).TotalMilliseconds-10000*($names.Count+1)
            if ($late -lt 0 -or $late -gt 500) { return 'off-time picture request' }
        }
        if ($previous -and $from -lt $previous.AddSeconds(2)) { return 'duplicate or overlapping picture request' }
        $previous=$from
        $matchesInWindow=@($files | Where-Object {
            $_.Name -match '^frame-\d+\.png$' -and $_.CreationTimeUtc -ge $from -and
            $_.CreationTimeUtc -lt $from.AddSeconds(2) -and $_.CreationTimeUtc -lt $until
        } | Sort-Object CreationTimeUtc,Name)
        # capture::wanted saves every power of two even without a request.
        # Such a frame alone cannot prove the gate's "now" was served.
        $eligible=@(foreach ($file in $matchesInWindow) {
            $number=[long]($file.BaseName.Substring(6))
            $automatic=$number -gt 0 -and ($number -band ($number-1)) -eq 0
            if ($card) {
                $card.pictureCandidates+=@([ordered]@{request=$stamp;frame=$file.Name;automatic=$automatic
                    delay_ms=($file.CreationTimeUtc-$from).TotalMilliseconds})
            }
            if (!$automatic) { $file }
        })
        if (!$eligible.Count) { return 'missing requested frame' }
        if ($eligible.Count -ne 1 -or $eligible[0].Name -in $names) { return 'duplicate picture' }
        $names+=$eligible[0].Name
        $img=[Drawing.Bitmap]::FromFile($eligible[0].FullName)
        try {
            # Reject a smooth gradient even with a large top-to-bottom range.
            $edges=0
            foreach ($j in 1..24) {
                $last=$null
                foreach ($i in 1..40) {
                    $c=$img.GetPixel([int]($i*$img.Width/41),[int]($j*$img.Height/25))
                    if ($last -and ([Math]::Abs($last.R-$c.R)+[Math]::Abs($last.G-$c.G)+[Math]::Abs($last.B-$c.B)) -gt 30) { $edges++ }
                    $last=$c
                }
            }
            if ($edges -lt 12) { return "possible blank/gradient $($names[-1])" }
        } finally { $img.Dispose() }
        if ($visit.Full7) {
            $card.frames+=@([ordered]@{name=$eligible[0].Name;sha256=Get-Sha256 $eligible[0].FullName})
        }
    }
    "review $($names -join ',')"
}
function Test-Full7Sample($scene,$frame,$issues,$seconds) {
    $s=$frame.surface; $f=$frame.fields; $v=$frame.view; $c=$frame.camera
    foreach ($key in 'interior','oncar','water') {
        if ($s[$key] -cne [string]$scene.$key) { $issues[$key]=1 }
    }
    if ($s.loaded -ne '1') { $issues.unstreamed=1 }
    if ($f.actor -cne 'ped' -or $s.id -notmatch '^[a-f0-9]{32}$' -or $f.driver -ne '0' -or
        '?' -in $f.x,$f.y,$f.z,$f.yaw) { $issues.actor=1; return }
    $p=$scene.camera
    if ($c.game -ne '0' -or $c.idle -ne '0' -or $c.roll -in $null,'?' -or [double]$c.roll -ne 0 -or
        '?' -in $v.yaw,$v.pitch,$v.fov,$c.x,$c.y,$c.z -or [double]$v.yaw -ne $p[3] -or
        [double]$v.pitch -ne $p[4] -or [double]$v.fov -ne $p[5]) { $issues.camera=1 }
    if ([Math]::Abs(([double]$f.yaw-$p[3]+540)%360-180) -gt 5) { $issues.heading=1 }
    if ($scene.flight_pins) {
        if ([double]$c.x -ne $p[0] -or [double]$c.z -ne $p[2] -or
            [double]$c.x -ne [double]$f.x -or [double]$c.y -ne [double]$f.y -or
            [double]$c.z -ne ([double]$f.z+1.5)) { $issues.camera=1 }
        # Compare the whole corridor with the r9 +10 pin at 4 m/s.
        if ([math]::Abs([double]$c.y-$scene.flight_pins[0][1]-4*($seconds-10)) -gt 5) { $issues.flight=1 }
    } else {
        if ([double]$c.x -ne $p[0] -or [double]$c.y -ne $p[1] -or [double]$c.z -ne $p[2]) { $issues.camera=1 }
        # The swimmer bobs above the held underwater lens.
        if (!$scene.water -and (Get-SuiteDistance @([double]$f.x,[double]$f.y,([double]$f.z+1.5)) $p) -gt 1) { $issues.placement=1 }
    }
}
function Test-Full7Duration([double]$Milliseconds) {
    # The timer is monotonic. Each wall-clock marker can be off by
    # about 1 ms. Retain the five-sample exclusive upper bound.
    $Milliseconds -ge 29998 -and $Milliseconds -lt 30500
}
function Save-SuiteCards($suite,$dir) {
    $visits=@($suite.Visits)+@($suite)
    $weather=@{}
    $cards=@()
    $poses=@{}
    for ($i=0;$i -lt $suite.Points.Count;$i++) {
        $point=$suite.Points[$i]; $visit=$visits[$i]
        $kind=$suite.Kind
        if ($suite.Full7) {
            $scene=$suite.Full7.scenes[$i]
            $kind=$visit.Kind
            $weather=@{} # independent window, checked against the fixed r9 IDs
        }
        $card=[ordered]@{label=$point.Name;validated=$false;status='diagnostic only';requested=$point.Teleport
            time=$point.Time;weather=$point.Weather;run=$visit.Nonce;start=$visit.StartUtc;end=$visit.EndUtc
            pictures=$visit.Pictures;pictureCandidates=@();pins=@();issues=@();classification='unknown';controls_confirmed=[bool]$suite.ControlsOK}
        try {
            if (!$visit) { throw 'unvisited' }
            if ($suite.Full7) { $card.frames=@(); $card.definition_sha256=$suite.Definition }
            $lines=@($suite.Trace -like "* S93 run=$($visit.Nonce) *")
            $card.placement=@($lines -like '*event=probe placed *')
            $card.readiness=@($lines -match 'event=(world_done|view_ready|motion_ready) ')
            $card.lastSurface=$lines -like '*event=surface *' | Select-Object -Last 1
            $card.unavailable=@($lines -like '*=unavailable ok=0*')
            if ($card.unavailable -like '*CAMERA::DESTROY_CAM=*') { $card.issues+='release failed DESTROY_CAM' }
            $card.cameraConfirmed=$card.weatherConfirmed=$card.weatherIdentityConfirmed=$false
            $card.groundProbes=@($lines -like '*event=probe ground=*')
            if ($visit.Skip) { throw $visit.Skip }
            if (!$visit.EndUtc -or $visit.Stage -ne 5) { throw 'incomplete visit' }
            $start=[DateTimeOffset]::Parse($visit.StartUtc,$Inv)
            $end=[DateTimeOffset]::Parse($visit.EndUtc,$Inv)
            $targets=@($start,$start.AddSeconds(10),$start.AddSeconds(20),$end)
            $issues=@{}
            if ($suite.Full7) {
                if ($point.Weather -eq 'RAIN') {
                    if ($visit.RainFailed -ne $false) { $issues.weather=1 }
                    $card.rainTrace=[ordered]@{first_request_utc=$visit.FirstRain.UtcDateTime.ToString('o')
                        start_ms=[long]($start-$visit.FirstRain).TotalMilliseconds
                        end_ms=[long]($end-$visit.FirstRain).TotalMilliseconds
                        positive_before_ms=$visit.PositiveBefore;settled=(!$visit.RainFailed)
                        transitions=$visit.Rain.transitions.ToArray()}
                    if ($point.Name -eq 'wet-street') { $card.rainTrace.warmup=$visit.WarmRain }
                }
                if ($visit.Unstreamed) { $issues.unstreamed=1 }
                if ($visit.EarlyRelease) { $issues['early release']=1 }
                if ($visit.Stale) { $issues['stale trace']=1 }
                if ($visit.LateStart) { $issues['late start']=1 }
                if (!(Test-Full7Duration ($end-$start).TotalMilliseconds)) { $issues.duration=1 }
                if (@($lines -match ' event=probe cleanup paused=0 frozen=0$').Count -ne 1 -or
                    @($lines -match ' event=probe restored game=1 idle=0 ').Count -ne 1) { $issues.restore=1 }
                $identity=$lastY=$null
            }
            if (!$suite.ProvenOnly) {
                $ready=@($lines -like '*event=view_ready *')
                if ($ready.Count -ne 1) { throw 'missing camera request' }
                $card.request=Read-SuiteRequest ($ready[0] -replace '^.*event=view_ready','')
                if ($suite.Full7) {
                    $req=$card.request
                    if ($req.frozen -ne '1' -or '?' -in $req.cx,$req.cy,$req.cz -or
                        [double]$req.cx -ne $scene.camera[0] -or [double]$req.cy -ne $scene.camera[1] -or
                        [double]$req.cz -ne $scene.camera[2] -or [double]$req.yaw -ne $scene.camera[3] -or
                        [double]$req.pitch -ne $scene.camera[4]) { $issues.camera=1 }
                }
            }
            $water=$oncar=$blank=$tracking=$false
            $handle=$last=$firstPose=$lastPositive=$null
            $unknown=$suite.ProvenOnly -or !$suite.ControlsOK
            foreach ($frame in (Read-SuiteFrames $lines $visit.Nonce -Scout -ProvenOnly:([bool]$suite.ProvenOnly))) {
                if ($frame.event -ne 'sample') { continue }
                if (!$suite.ProvenOnly -and ($tracking -or $frame.view.tracking -eq '1' -or $frame.at -ge $start)) {
                    $tracking=$true
                    Add-SuiteWeather $weather $point.Weather $frame.view
                    if ($suite.Full7 -and $weather[$point.Weather].invalid) { $issues['weather identity']=1 }
                    # Preserve the first cut even during settle. Only rain
                    # in the actual window determines scene acceptance.
                    if ($point.Weather -eq 'RAIN' -and !$card.rainCut -and $frame.view.rain -ne '?') {
                        if ([double]$frame.view.rain -gt 0) { $lastPositive=$frame }
                        elseif ($lastPositive -and [double]$frame.view.rain -eq 0) {
                            $card.rainCut=[ordered]@{lastPositive=Get-SuiteRainReading $lastPositive
                                firstZero=Get-SuiteRainReading $frame;beforeWindow=($frame.at -lt $start)}
                        }
                    }
                }
                if ($frame.at -lt $start) { continue }
                if ($last -and ($frame.at-$last).TotalMilliseconds -gt 500) { $issues.late=1 }
                $last=$frame.at
                $s=$frame.surface; $v=$frame.view; $f=$frame.fields
                if ($suite.Kind -in 'drive','boat' -and ($f.driver -ne '1' -or $s.seat -ne '-1' -or $f.model -cne $suite.Entry.model)) { $issues.occupancy=1 }
                if ($s.loaded -eq '0') { $blank=$true; $issues.unstreamed=1 }
                if ($s.water -eq '1') { $water=$true }
                if ($s.oncar -eq '1') { $oncar=$true }
                if ($suite.Full7) {
                    Test-Full7Sample $scene $frame $issues ($frame.at-$start).TotalSeconds
                    if ($identity -and $s.id -cne $identity) { $issues.actor=1 }
                    $identity=$s.id
                    if ($point.Route) {
                        if ($null -ne $lastY -and [double]$frame.camera.y -le $lastY) { $issues.flight=1 }
                        $lastY=[double]$frame.camera.y
                    }
                } elseif ($s.interior -ne '0' -or $s.water -ne '0' -or $s.oncar -ne '0') { $issues.exposure=1 }
                if (!$suite.Full7 -and !$point.Route -and $kind -eq 'on-foot' -and
                    (!$s.ground -or $s.ground -eq '?' -or $f.z -eq '?' -or
                    [math]::Abs([double]$f.z-[double]$s.ground) -gt 2)) { $issues.ground=1 }
                if ($s.loaded -ne '1' -or '?' -in $f.x,$f.y,$f.z -or $issues.ground -or $issues.exposure) { $unknown=$true }
                $desired=if ($suite.Kind -in 'drive','boat') { $f.yaw } else { $point.Teleport[3] }
                $scripted=$kind -in 'on-foot','flyover'
                if ($scripted) {
                    if ($null -eq $handle) { $handle=$s.cam }
                    if (!(Test-SuiteHeldCamera $frame $handle ($kind -eq 'flyover') $card.request)) { $issues.camera=1 }
                    if ($kind -eq 'on-foot') {
                        $current=Get-SuitePose $frame
                        if (!$firstPose) { $firstPose=$current }
                        if ($firstPose -cne $current) { $issues.camera=1 }
                    }
                }
                if ($card.request.applied -ne '1' -or ($card.request.scripted -eq '1') -ne $scripted -or
                    $card.request.fov -ne '60.00' -or !(Test-SuiteCamera $v $desired -8 60 ($kind -eq 'flyover'))) { $issues.camera=1 }
                if ($suite.ProvenOnly -or !(Test-SuiteRain $v $point.Weather)) { $issues.weather=1 }
                if ($v.paused -ne '1' -or $f.hour -ne "$($point.Time[0])" -or
                    $f.minute -ne "$($point.Time[1])") { $issues.environment=1 }
                $offset=($frame.at-$targets[$card.pins.Count]).TotalMilliseconds
                if ($offset -lt 0) { continue }
                if ($offset -gt 500) { $issues.late=1 }
                if ($suite.Full7 -and $point.Route) {
                    $n=$card.pins.Count
                    if ($n -in 1,2 -and [Math]::Abs($lastY-$scene.flight_pins[$n-1][1]) -gt 5) { $issues.flight=1 }
                    if ($n -and [Math]::Abs($lastY-[double]$card.pins[-1].camera.y-40) -gt 2) { $issues.flight=1 }
                }
                foreach ($fields in $s,$v,$f,$frame.camera) { if ($fields) { $fields.Remove(0) } }
                $card.pins+=@([ordered]@{offset_ms=$offset;utc=$frame.at.UtcDateTime.ToString('yyyy-MM-ddTHH:mm:ss.ffffffZ',$Inv);tick_ms=$frame.tick;sample=$f;view=$v;surface=$s;camera=$frame.camera})
                if ($card.pins.Count -eq 4) { break }
            }
            if ($card.pins.Count -eq 4 -and !$issues.late) {
                # Exploratory failures before the final attempt stay visible
                # but only failures on the held path invalidate its evidence.
                $heldLines=$false
                foreach ($line in $lines) {
                    if ($line -like '*event=probe attempt=params begin') { $heldLines=$true }
                    if ($heldLines -and $line -match 'CAMERA::(CREATE_CAMERA\w*|SET_CAM_\w+|RENDER_SCRIPT_CAMS)=unavailable') { $issues.camera=1 }
                }
                $card.cameraConfirmed=!$issues.camera
                $card.weatherConfirmed=!$issues.weather
                $card.weatherIdentityConfirmed=$tracking
            }
            $card.issues+=@($issues.Keys)
            if ($suite.Full7) {
                if (!($lines -match " event=probe attempt=params released=$handle exists=0$")) { $card.issues+='camera release' }
                $card.weatherValues=@($weather[$point.Weather].values.Keys)
                $card.weatherIdentityConfirmed=$tracking -and !$weather[$point.Weather].invalid
            }
            if ($card.pins.Count -ne 4) { $card.issues+='missing pins' }
            $card.burst=Get-SuitePicture $dir $visit $card
            if (($suite.Full7 -or $visit.PictureUtc) -and $card.burst -notlike 'review *') { $card.issues+="picture $($card.burst)"; $unknown=$true }
            $card.classification=if ($blank -or $card.burst -like 'possible blank*') { 'blank or unstreamed' }
                elseif ($water) { 'in water' }
                elseif ($oncar) { 'on vehicle' }
                elseif (!$unknown -and $card.pins.Count -eq 4) { 'ok' }
                else { 'unknown' }
        } catch { $card.issues+="$_" }
        $cards+=$card
        if ($suite.Kind -eq 'on-foot' -and !$suite.ProvenOnly -and $card.pins.Count -eq 4) {
            # Labels can differ (yard / yard2). Match by requested position and heading.
            $key=$point.Teleport -join ','
            $signature=($card.pins | ForEach-Object { Get-SuitePose $_ }) -join ','
            $signature+="/$($card.request.cx)/$($card.request.cy)/$($card.request.cz)"
            if (!$poses[$key]) { $poses[$key]=@{signature=$signature;cards=@()} }
            $pose=$poses[$key]
            $pose.cards+=$card
            if ($pose.signature -cne $signature) { $pose.mismatch=$true }
        }
    }
    foreach ($pose in $poses.Values) {
        if ($pose.mismatch) {
            foreach ($card in $pose.cards) {
                $card.cameraConfirmed=$false
                $card.issues+='camera repeat mismatch'
            }
        }
    }
    foreach ($card in $cards) {
        $row=if (!$suite.Full7) { $weather[[string]$card.weather] }
        if ($row) {
            $card.weatherValues=@($row.values.Keys | Sort-Object)
            if ($row.invalid) {
                $card.weatherIdentityConfirmed=$card.weatherConfirmed=$false
                $card.issues+='weather identity'
            }
        }
        if ($suite.Full7) {
            $card.status=if ($card.issues.Count) { 'failed' } else { 'diagnostic only' }
        }
        $path="$dir\s93-$($card.label).json"
        $card | ConvertTo-Json -Depth 7 | Set-Content -LiteralPath $path -Encoding UTF8
        if ($suite.Full7) { Add-Line "build card_$($card.label)=$(Get-Sha256 $path)" }
    }
    if ($suite.Full7) {
        $failed=@($cards | Where-Object { $_.issues.Count } | ForEach-Object { $_.label })
        if ($failed.Count) { Add-Line "build full7_failed=$($failed -join ',')" }
    }
}
function Save-SuiteTrace($suite,$runDir,$why,$rejections) {
    [IO.File]::WriteAllLines("$runDir\s93.log",$suite.Trace.ToArray())
    if ($suite.Scout) {
        try { Save-SuiteCards $suite $runDir } catch { $rejections.Add("suite cards failed: $_") }
    }
    if ($suite.Source) {
        try { Copy-Item -LiteralPath $suite.Source.Log -Destination "$runDir\s93-source.log" }
        catch { $rejections.Add("VISE source archive failed: $_") }
    }
    if ($why -ne 'the scenario is done' -or $suite.Stage -ne 5) { $rejections.Add("suite incomplete $why") }
}
function Get-SuiteCursor($path,$offset) {
    @{Log=$path;Offset=$offset;Buffer='';Created=[IO.File]::GetCreationTimeUtc($path)}
}
function Read-SuiteTrace($r) {
    # Before the first answer only, follow the growing ends of bin\*.log.
    # After that pin the answering file, even if another log appears.
    if (!$r.Source) {
        foreach ($f in (Get-ChildItem -LiteralPath $Bin -Filter '*.log' -File)) {
            if (!$r.Cursors.ContainsKey($f.FullName)) { $r.Cursors[$f.FullName]=Get-SuiteCursor $f.FullName 0 }
        }
        $sources=$r.Cursors.Values
    } else { $sources=@($r.Source) }
    foreach ($cursor in $sources) {
        $fs=[IO.File]::Open($cursor.Log,'Open','Read','ReadWrite, Delete')
        try {
            if ($fs.Length -lt $cursor.Offset -or [IO.File]::GetCreationTimeUtc($cursor.Log) -ne $cursor.Created) { throw 'VISE log rotated' }
            if ($fs.Length -eq $cursor.Offset) { continue }
            $fs.Position=$cursor.Offset
            $text=$cursor.Buffer+(New-Object IO.StreamReader($fs)).ReadToEnd()
            $cursor.Offset=$fs.Position
        } finally { $fs.Dispose() }
        $parts=$text -split '\r?\n'
        $cursor.Buffer=$parts[-1]
        for ($i=0;$i -lt $parts.Count-1;$i++) {
            if ($parts[$i].Contains("S93 run=$($r.Nonce) ") -or $parts[$i].Contains("vicity_gate.luau: vise.log dropped ")) {
                $r.Source=$cursor
                Receive-SuiteEvent $r $parts[$i] $clock.Elapsed.TotalSeconds
            }
        }
        if ($r.Source) { break }
    }
}

# ---- before the run --------------------------------------------------------------------------------------------

function Stop-NotStarted([string]$why, $runDir) {
    Write-Host "ERROR  not started: $why"
    if ($runDir) {
        New-Item -ItemType Directory -Force $runDir | Out-Null
        [IO.File]::WriteAllText((Join-Path $runDir 'report.txt'), "ERROR  not started: $why`r`n")
        $j = [ordered]@{ schema = 'vicity-gate-summary/1'; verdict = 'ERROR'; reasons = @("not started: $why") }
        [IO.File]::WriteAllText((Join-Path $runDir 'summary.json'), ($j | ConvertTo-Json -Depth 4))
    }
    exit 3
}

if (-not $Install) { Stop-NotStarted 'no install: -Install <folder with vicity.ps1>, or $env:VICITY_GATE_INSTALL' $null }
if (-not (Test-Path -LiteralPath $Install -PathType Container)) { Stop-NotStarted "the install $Install is no folder" $null }
$Install = (Resolve-Path -LiteralPath $Install).Path.TrimEnd('\')
$Launcher = Join-Path $Install 'vicity.ps1'
$Bin = Join-Path $Install 'bin'
$GameExe = Join-Path $Bin 'vicity-engine.exe'
$Ini = Join-Path $Install 'vicity.ini'
# An install from before the rename to ViCity (jaxe.ps1, jaxe.ini, bin\jaxe.exe) is run by its old names.
if (-not (Test-Path -LiteralPath $Launcher) -and (Test-Path -LiteralPath (Join-Path $Install 'jaxe.ps1'))) {
    $Launcher = Join-Path $Install 'jaxe.ps1'
    $GameExe = Join-Path $Bin 'jaxe.exe'
    $Ini = Join-Path $Install 'jaxe.ini'
}
foreach ($f in $Launcher, $GameExe, $Ini) { if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { Stop-NotStarted "$f is not there (an install has vicity.ps1, vicity.ini and bin\vicity-engine.exe; start its launcher once to make vicity.ini)" $null } }
if (-not (Select-String -LiteralPath $Launcher -Pattern 'VICITY_GATE_SETTINGS' -SimpleMatch -Quiet)) {
    Stop-NotStarted "$Launcher does not know gate runs (VICITY_GATE_SETTINGS): put this tree's release\vicity.ps1 in the install" $null
}
$Out = $PSCmdlet.GetUnresolvedProviderPathFromPSPath($Out)
if (Test-InSourceTree $Out) { Stop-NotStarted "-Out $Out is inside a source tree: a run's logs hold game data and are not written there" $null }

$iniSet = [ordered]@{}
Get-Content -LiteralPath $Ini | Where-Object { $_ -match '^\W*(\w+)=(.*)$' } | ForEach-Object { $iniSet[$Matches[1]] = $Matches[2] }
$gameDir = [string]$iniSet['GameDir']
$cfg = if ($gameDir) { Join-Path $gameDir 'MicrosoftGame.Config' } else { '' }
if (-not $cfg -or -not (Test-Path -LiteralPath $cfg)) { Stop-NotStarted "no game folder in $Ini (GameDir, the folder with MicrosoftGame.Config): pick it in the launcher once" $null }
$cfgText = Get-Content -LiteralPath $cfg -Raw
$titleExe = [regex]::Match($cfgText, '<Executable\s+Name="([^"]+)"').Groups[1].Value
$TitleId = [regex]::Match($cfgText, '<TitleId>\s*([0-9A-Fa-f]+)\s*</TitleId>').Groups[1].Value.ToUpper()
if (-not $titleExe -or -not $TitleId) { Stop-NotStarted "$cfg names no executable or title id" $null }

$sc = $null
if ($Scenario) {
    $file = $Scenario
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { $file = Join-Path $Here "scenarios\$Scenario.scenario" }
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { Stop-NotStarted "no scenario $Scenario (a file, or a name in $Here\scenarios)" $null }
    try { $sc = Read-Scenario (Resolve-Path -LiteralPath $file).Path } catch { Stop-NotStarted $_.Exception.Message $null }
} else {
    $sc = [ordered]@{ Name = 'none'; Save = ''; Set = [ordered]@{}; Env = [ordered]@{}; MenuButton = 'A'; MenuPeriod = 3.0; Warmup = 10.0; Segments = @(); Sha = '' }
}
if (-not $sc.Segments.Count) {
    $sc.Segments = @([pscustomobject]@{ Name = 'play'; Seconds = [double]$Seconds; Settle = 0.0; Teleport = $null; Time = $null; Weather = ''; Route = $null; Steps = @() })
}
$suite=$null
if ($ProvenOnly -and $sc.Name -cnotmatch '^s93-scout-') { Stop-NotStarted 'ProvenOnly requires a placement scout' $null }
if ($sc.Name -match '^s93-(v1|v2|scout)-') {
    try {
        if ($sc.Name -match '^s93-v2-') {
            if ($NoPictures) { throw 'Full7 needs checkpoint pictures' }
            $root93="$Here\scenarios\suite-v2"
            $manifest=Get-Content -Raw -LiteralPath "$root93\routes.json" | ConvertFrom-Json
        } else {
            $root93="$Here\scenarios\suite-v1"
            $manifest=Get-SuiteManifest $root93
        }
        $policy=Read-SuiteLane "$Here\suite-lane.local.json"
        $suite=Get-SuiteRoute $manifest $root93 (Resolve-Path -LiteralPath $file).Path $sc $policy -ProvenOnly:$ProvenOnly
    } catch { Stop-NotStarted "$_" $null }
}
$nominal = [double](($sc.Segments | Measure-Object Seconds -Sum).Sum)
$anyWorld = [bool]@($sc.Segments | Where-Object { Test-World $_ }).Count

# The save the scenario names: a zip or folder, or a name in the install's saves\presets.
$savePreset = ''
if ($sc.Save) {
    $savePreset = @($sc.Save, (Join-Path $Install "saves\presets\$($sc.Save)"), (Join-Path $Install "saves\presets\$($sc.Save).zip")) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if (-not $savePreset) { Stop-NotStarted "the scenario's save $($sc.Save) is neither a file or folder nor a preset in $Install\saves\presets" $null }
}
if ($Exe) {
    if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { Stop-NotStarted "-Exe $Exe is not there" $null }
    $Exe = (Resolve-Path -LiteralPath $Exe).Path
    if (Test-Path -LiteralPath "$GameExe.new") { Stop-NotStarted "$GameExe.new is there (an update the launcher puts in place at its next start, over the build of -Exe): start the launcher once first" $null }
}

$Label = ($Label -replace '[^\w.-]', '_')
$runDir = Join-Path $Out ("{0}-{1}" -f ([DateTime]::Now.ToString('yyyyMMdd-HHmmss',$Inv)), $Label)
$dataDir = Join-Path $Install "data\$TitleId"
$saves = Join-Path $dataDir 'saves'
$savesKeep = Join-Path $dataDir 'saves.gate-keep'
$gameNames = 'vicity-engine', 'jaxe'
$processName = [IO.Path]::GetFileNameWithoutExtension($GameExe)
$journal = Join-Path $Install '.gate-recovery.json'
$fence = Join-Path $Install '.gate-active'
$exeKeep = "$GameExe.gate-keep"
$worldScript = Join-Path $Bin 'scripts\vicity_gate.luau'
$liveFile = Join-Path $runDir 'input-live.txt'
$overrides = Join-Path $runDir 'gate-settings.ini'
if ($liveFile -match ';') { Stop-NotStarted "the run's folder $runDir has a ; in its path (the launcher's switches are split at it): give another -Out" $null }

# What this run changes over the install's settings.
$over = [ordered]@{ Intro = 'Skip' } # Per run only. A scenario or -Set can request the complete startup.
foreach ($k in $sc.Set.Keys) { $over[$k] = [string]$sc.Set[$k] }
foreach ($k in $Set.Keys) { $over[[string]$k] = [string]$Set[$k] }
# The world steps are made by a script of the mod menu's (VISE), which the launcher leaves out with multiplayer on.
if ($anyWorld) { $over['ModMenu'] = 'On'; $over['Multiplayer'] = 'Off' }
if (-not $Foreground -and -not $over.Contains('Controls')) { $over['Controls'] = 'Controller only' }
$extra = [ordered]@{}
# The install's switches as the launcher takes them (vicity.ps1 Get-SwitchName): NAME, JAXE_NAME or VICITY_NAME in any
# letter case, each the engine's VICITY_NAME; the later of two spellings wins.
foreach ($kv in ([string]$(if ($over.Contains('Extra')) { $over['Extra'] } else { $iniSet['Extra'] }) -split ';')) {
    if ($kv.Trim() -cmatch '^([A-Za-z0-9_]+)=(.*)$') {
        $gv = $Matches[2].Trim(); $gk = $Matches[1].ToUpperInvariant() -creplace '^(VICITY_|JAXE_)', ''
        if ($gk) { $extra["VICITY_$gk"] = $gv }
    }
}
foreach ($k in $sc.Env.Keys) { $extra[$k] = [string]$sc.Env[$k] }
foreach ($k in $More.Keys) { if ([string]$k -notmatch '^VICITY_\w+$' -or [string]$More[$k] -match ';') { Stop-NotStarted "-More $k=$($More[$k]): a VICITY_ name and a value without ;" $null }; $extra[[string]$k] = [string]$More[$k] }
if ($suite) {
    try { Assert-SuiteOptions $policy } catch { Stop-NotStarted "$_" $null }
    $VerifyRender='Native1440'
}
# A script of an earlier run's (the launcher's Tune) would press beside the gate's.
$extra.Remove('VICITY_INPUT_SCRIPT')
$extra['VICITY_INPUT_LIVE'] = $liveFile
# What a person does on the pad during the run, written down by the layer: a run nobody should have touched
# shows whether somebody did, and a route driven once can be played again (README: Recording a route).
$recorded = Join-Path $runDir 'input-recorded.txt'
$extra['VICITY_INPUT_RECORD'] = $recorded
# The layer's performance log, a row a second (logs\perf-<time>.csv): the report's numbers by the second.
if (-not $extra.Contains('VICITY_PERF_LOG')) { $extra['VICITY_PERF_LOG'] = '1' }
if ($VerifyRender) { $extra['VICITY_RENDER_AUDIT'] = '1' }
if ($ActivityCheck) {
    # Extra wins over the launcher profile. Do not silently run with a
    # conflicting setting inherited from the player, scenario or -More.
    foreach ($k in 'PIPELINE_SMOOTH', 'PIPELINE_WAIT_MS', 'SHADER_LOOP_LIMIT', 'SKIP_PIPELINES', 'LEAVE_OUT',
                   'FRAME_GENERATION', 'XESS_FG', 'RT') {
        $key = "VICITY_$k"
        $val = [string]$extra[$key]
        if (!$val) { continue }
        if ($k -eq 'RT') {
            if ($val.Trim() -ne 'off') { continue }
        } elseif ($val.Trim() -in '0', 'off' -and $k -notin 'LEAVE_OUT', 'SKIP_PIPELINES') { continue }
        Stop-NotStarted "Activity check conflicts with $key. Remove the override for this run." $null
    }
    $over['RayTracing'] = 'Profile'
    $over['Compile'] = 'Complete'
    $over['FrameGen'] = 'Off'
    $over['FrameRate'] = 'Uncapped'
    $extra['VICITY_RENDER_AUDIT'] = '1'
}
$frames = Join-Path $runDir 'frames'
# (One of the install's own would write elsewhere, and with -NoPictures none is wanted.)
$extra.Remove('VICITY_CAPTURE')
if (-not $NoPictures) { $extra['VICITY_CAPTURE'] = $frames }
$over['Extra'] = (@($extra.Keys | ForEach-Object { "$_=$($extra[$_])" }) -join ';')
$unknown = @($over.Keys | Where-Object { -not $iniSet.Contains($_) })

if ($suite -and $unknown.Count) { Stop-NotStarted "unknown suite settings $unknown" $null }
Write-Host "gate: install $Install (title $TitleId), scenario $($sc.Name), $($sc.Segments.Count) segment(s), $nominal s measured; the run goes to $runDir"
if ($DryRun) {
    Write-Host "  build      $(if ($Exe) { $Exe } else { "$GameExe (the install's)" })"
    Write-Host "  save       $(if ($savePreset) { $savePreset } else { "the one in place ($saves; a copy is set aside and put back)" })"
    Write-Host "  menus      press $($sc.MenuButton) every $($sc.MenuPeriod) s until the world is drawn ($PlayLines frame lines in a row at $PlayDraws+ draws), then $($sc.Warmup) s of warm-up"
    foreach ($k in $over.Keys) { Write-Host "  setting    $k=$($over[$k])" }
    if ($unknown.Count) { Write-Host "  WARNING    not in $Ini, so the launcher will not take them: $($unknown -join ', ')" }
    foreach ($g in $sc.Segments) {
        Write-Host "  segment    $($g.Name): $($g.Seconds) s, $($g.Steps.Count) pad step(s)$(if (Test-World $g) { "; first $(Get-WorldText $g), then $($g.Settle) s to settle" })"
    }
    if ($anyWorld) { Write-Host '  world      the steps are made by a script of the mod menu (VISE), which this run turns on' }
    if (Get-Process -Name $gameNames -ErrorAction SilentlyContinue) { Write-Host '  WARNING    a vicity-engine.exe runs now: a run would not start' }
    foreach ($left in $fence, $journal, $savesKeep, $exeKeep) {
        if (Test-Path -LiteralPath $left) { Write-Host "  NOTE       recovery pending at $left. The next run checks for writers first. See README: If the gate refuses to start." }
    }
    if ($VerifyRender) { Write-Host "  check      uncapped $VerifyRender, no frame generation, six-target scene audit" }
    if ($MaxBackgroundCpuPercent) { Write-Host "  check      build processes before launch, CPU outside the game <= $MaxBackgroundCpuPercent% during segments (3 s sustained)" }
    Write-Host 'dry run: nothing was started'
    exit 0
}
if ($unknown.Count) { Stop-NotStarted "settings the install's vicity.ini does not have (the launcher would not take them): $($unknown -join ', ')" $runDir }
if (Get-Process -Name $gameNames -ErrorAction SilentlyContinue) { Stop-NotStarted 'a vicity-engine.exe runs: one run at a time (close the game first)' $runDir }

# The report's program, before anything is started: a run nobody can judge is a run lost.
if ($MaxBackgroundCpuPercent) {
    $builds = @(Get-Process cargo, rustc, cl, link, lld-link, dxc, robocopy -ErrorAction SilentlyContinue |
        Select-Object -ExpandProperty ProcessName -Unique)
    if ($builds.Count) { Stop-NotStarted "build or copy in progress ($($builds -join ', '))" $runDir }
}
if (-not $Reporter) {
    $crate = Join-Path (Split-Path $Here) 'vicity-gate'
    $Reporter = Join-Path $crate 'target\release\vicity-gate.exe'
    # (Each time, when cargo is there: it takes no time when nothing changed, and a report of older rules is worse.)
    if (Get-Command cargo -ErrorAction SilentlyContinue) {
        Push-Location $crate
        try { $ErrorActionPreference = 'Continue'; & cargo build --release --quiet 2>&1 | Out-Host } finally { $ErrorActionPreference = 'Stop'; Pop-Location }
    }
}
if (-not (Test-Path -LiteralPath $Reporter -PathType Leaf)) { Stop-NotStarted "no vicity-gate.exe at $Reporter (cargo build --release in tools\vicity-gate, or -Reporter)" $runDir }

New-Item -ItemType Directory -Force $runDir | Out-Null

# ---- the run's own notes ---------------------------------------------------------------------------------------

$script:Lines = New-Object Collections.Generic.List[string]
$linesFile = Join-Path $runDir 'gate-lines.txt'
function Add-Line([string]$msg,[string]$stamp=(Get-Stamp)) {
    $l = "$stamp  INFO gate.ps1: $msg"
    $script:Lines.Add($l)
    # At once into a file too: a run the gate never got to the end of keeps what it knew.
    try { [IO.File]::AppendAllText($linesFile, "$l`r`n") } catch { }
    Write-Host "gate: $msg"
}

Add-Type -Namespace VicityGate -Name Win -MemberDefinition @'
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr w);
[DllImport("user32.dll")] public static extern bool IsWindow(IntPtr w);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr w, out uint pid);
[DllImport("user32.dll")] public static extern bool AttachThreadInput(uint from, uint to, bool attach);
[DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
// The window `front` in front again, taken from `game` (which has the input now: only its thread may hand it on).
public static bool GiveBack(IntPtr game, IntPtr front) {
    uint pid; uint g = GetWindowThreadProcessId(game, out pid); uint me = GetCurrentThreadId();
    IsGUIThread(true);   // (a thread without a message queue cannot be attached)
    bool attached = g != 0 && AttachThreadInput(me, g, true);
    try { SetForegroundWindow(front); } finally { if (attached) AttachThreadInput(me, g, false); }
    if (GetForegroundWindow() != game) return true;
    // Windows did not allow it: the game's window made small for a moment, which puts the window under it in
    // front, then shown again without the input and behind that one.
    ShowWindowAsync(game, 6 /* SW_MINIMIZE: the next window in order becomes the active one */);
    for (int i = 0; i < 20 && GetForegroundWindow() == game; i++) System.Threading.Thread.Sleep(50);
    System.Threading.Thread.Sleep(150);
    ShowWindowAsync(game, 4 /* SW_SHOWNOACTIVATE */);
    System.Threading.Thread.Sleep(150);
    IntPtr now = GetForegroundWindow();
    if (now != IntPtr.Zero && now != game) SetWindowPos(game, now, 0, 0, 0, 0, 0x0013 /* NOSIZE | NOMOVE | NOACTIVATE */);
    return now != game;
}
[DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr w, int how);
[DllImport("user32.dll")] public static extern bool IsGUIThread(bool convert);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr w, System.Text.StringBuilder s, int n);
public static int Owner(IntPtr w) { uint pid; GetWindowThreadProcessId(w, out pid); return (int)pid; }
public static string Title(IntPtr w) { var s = new System.Text.StringBuilder(200); GetWindowText(w, s, 200); return w.ToString() + " '" + s + "'"; }
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr w, IntPtr after, int x, int y, int cx, int cy, uint flags);
'@
Add-Type -Namespace VicityGate -Name Mem -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)] public struct PerfInfo { public int cb; public UIntPtr CommitTotal, CommitLimit, CommitPeak, PhysicalTotal, PhysicalAvailable, SystemCache, KernelTotal, KernelPaged, KernelNonpaged, PageSize; public int HandleCount, ProcessCount, ThreadCount; }
[DllImport("psapi.dll", SetLastError = true)] public static extern bool GetPerformanceInfo(out PerfInfo info, int size);
[DllImport("kernel32.dll")] static extern bool GetSystemTimes(out long idle, out long kernel, out long user);
[DllImport("kernel32.dll")] static extern bool GetProcessTimes(IntPtr process, out long created, out long exit, out long kernel, out long user);
[DllImport("kernel32.dll")] static extern ushort GetActiveProcessorGroupCount();
public static long[] Cpu(IntPtr process) {
    // GetSystemTimes only covers the calling thread's processor group.
    long idle, kernel, user, created, exit, gameKernel, gameUser;
    if (GetActiveProcessorGroupCount() != 1 || !GetSystemTimes(out idle, out kernel, out user) ||
        !GetProcessTimes(process, out created, out exit, out gameKernel, out gameUser)) return null;
    return new long[] { idle, kernel, user, gameKernel + gameUser };
}
public static long[] Read() {
    PerfInfo i; if (!GetPerformanceInfo(out i, System.Runtime.InteropServices.Marshal.SizeOf(typeof(PerfInfo)))) return null;
    long page = (long)i.PageSize.ToUInt64();
    return new long[] { ((long)i.CommitLimit.ToUInt64() - (long)i.CommitTotal.ToUInt64()) * page >> 20, (long)i.PhysicalTotal.ToUInt64() * page >> 20 };
}
'@
$mem = [VicityGate.Mem]::Read()
if ($MemoryStopMB -le 0 -and $mem) { $MemoryStopMB = [int][Math]::Min(1024, [Math]::Max(256, $mem[1] * 0.02)) }

# The launcher must belong to our private job from its very first instruction.
# No breakaway and no kill-on-close: losing the gate leaves a recovery fence,
# never a blanket termination of helpers or unidentified descendants.
function Initialize-GateJob {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace VicityGate {
public sealed class Job : IDisposable {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct StartupEx {
        public int size;
        public IntPtr reserved, desktop, title;
        public int x, y, width, height, cols, rows, fill, flags;
        public short show, reservedSize;
        public IntPtr reserved2, stdin, stdout, stderr, attributes;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct ProcessInfo { public IntPtr process, thread; public int pid, tid; }
    [StructLayout(LayoutKind.Sequential)]
    struct Accounting {
        public long user, kernel, periodUser, periodKernel;
        public int faults, total, active, terminated;
    }
    [DllImport("kernel32", SetLastError=true)] static extern SafeFileHandle CreateJobObject(IntPtr sa, string name);
    [DllImport("kernel32", SetLastError=true)] static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, int flags, ref IntPtr bytes);
    [DllImport("kernel32", SetLastError=true)] static extern bool UpdateProcThreadAttribute(IntPtr list, int flags, IntPtr key, IntPtr value, IntPtr size, IntPtr prev, IntPtr ret);
    [DllImport("kernel32")] static extern void DeleteProcThreadAttributeList(IntPtr list);
    [DllImport("kernel32", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool CreateProcess(string app, StringBuilder cmd, IntPtr ps, IntPtr ts, bool inherit, int flags, IntPtr env, string cwd, ref StartupEx start, out ProcessInfo pi);
    [DllImport("kernel32")] static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32", SetLastError=true)] static extern bool QueryInformationJobObject(SafeFileHandle job, int kind, out Accounting info, int size, IntPtr bytes);
    [DllImport("kernel32", SetLastError=true)] static extern bool IsProcessInJob(IntPtr process, SafeFileHandle job, out bool member);
    [DllImport("kernel32", SetLastError=true)] static extern uint WaitForSingleObject(IntPtr process, int ms);
    [DllImport("kernel32", SetLastError=true)] static extern bool TerminateProcess(IntPtr process, int code);
    [DllImport("kernel32", SetLastError=true)] static extern bool GetExitCodeProcess(IntPtr process, out int code);
    [DllImport("kernel32", CharSet=CharSet.Unicode, SetLastError=true)] static extern bool QueryFullProcessImageName(IntPtr process, int flags, StringBuilder path, ref int length);
    [DllImport("kernel32", CharSet=CharSet.Unicode, SetLastError=true)] static extern int GetFinalPathNameByHandle(SafeFileHandle file, StringBuilder path, int length, int flags);
    [DllImport("ntdll")] static extern int NtQuerySystemInformation(int kind, [Out] byte[] info, int size, IntPtr length);

    readonly SafeFileHandle job = CreateJobObject(IntPtr.Zero, null);
    public IntPtr Launcher { get; private set; }
    public Job() { if (job.IsInvalid) throw new Win32Exception(); }
    public void Dispose() {
        if (Launcher != IntPtr.Zero) CloseHandle(Launcher);
        Launcher = IntPtr.Zero;
        job.Dispose();
    }
    public void Start(string app, string args, string cwd) {
        StartupEx s = new StartupEx();
        s.size = Marshal.SizeOf(s);
        s.flags = 1; // STARTF_USESHOWWINDOW, SW_HIDE
        IntPtr bytes = IntPtr.Zero;
        InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref bytes);
        s.attributes = Marshal.AllocHGlobal(bytes);
        IntPtr slot = IntPtr.Zero;
        bool ready = false;
        try {
            ready = InitializeProcThreadAttributeList(s.attributes, 1, 0, ref bytes);
            if (!ready) throw new Win32Exception();
            slot = Marshal.AllocHGlobal(IntPtr.Size);
            Marshal.WriteIntPtr(slot, job.DangerousGetHandle());
            // PROC_THREAD_ATTRIBUTE_JOB_LIST, EXTENDED_STARTUPINFO_PRESENT | CREATE_NEW_CONSOLE
            if (!UpdateProcThreadAttribute(s.attributes, 0, (IntPtr)0x2000D, slot, (IntPtr)IntPtr.Size, IntPtr.Zero, IntPtr.Zero))
                throw new Win32Exception();
            ProcessInfo pi;
            var cmd = new StringBuilder("\"" + app + "\" " + args);
            if (!CreateProcess(app, cmd, IntPtr.Zero, IntPtr.Zero, false, 0x80010, IntPtr.Zero, cwd, ref s, out pi))
                throw new Win32Exception();
            Launcher = pi.process;
            CloseHandle(pi.thread);
        } finally {
            if (ready) DeleteProcThreadAttributeList(s.attributes);
            Marshal.FreeHGlobal(slot);
            Marshal.FreeHGlobal(s.attributes);
            GC.KeepAlive(job);
        }
    }
    public int Active() {
        Accounting info;
        if (!QueryInformationJobObject(job, 1, out info, Marshal.SizeOf(typeof(Accounting)), IntPtr.Zero)) throw new Win32Exception();
        return info.active;
    }
    public bool Owns(IntPtr process) {
        bool member;
        if (!IsProcessInJob(process, job, out member)) throw new Win32Exception();
        return member;
    }
    public static bool Wait(IntPtr process, int ms) {
        uint result = WaitForSingleObject(process, ms);
        if (result == 258) return false;
        if (result != 0) throw new Win32Exception();
        return true;
    }
    public void Kill(IntPtr process) {
        if (!Owns(process)) throw new InvalidOperationException("not a gate child");
        if (!TerminateProcess(process, -1)) throw new Win32Exception();
    }
    public static int ExitCode(IntPtr process) {
        int code;
        if (!GetExitCodeProcess(process, out code)) throw new Win32Exception();
        return code;
    }
    public static string Canonical(string file) {
        using (var stream = File.Open(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete)) {
            return Canonical(stream.SafeFileHandle);
        }
    }
    public static string Canonical(SafeFileHandle file) {
        var path = new StringBuilder(32768);
        int n = GetFinalPathNameByHandle(file, path, path.Capacity, 0);
        if (n <= 0 || n >= path.Capacity) throw new Win32Exception();
        return path.ToString();
    }
    public static string Image(IntPtr process) {
        var path = new StringBuilder(32768);
        int n = path.Capacity;
        if (!QueryFullProcessImageName(process, 0, path, ref n)) throw new Win32Exception();
        return Canonical(path.ToString());
    }
    // SYSTEM_PROCESS_INFORMATION (class 5). Unlike opening PID 4 this needs
    // no special rights. Creation FILETIMEs don't move with the wall clock.
    // The System process survives hibernate (so can writers) and may survive
    // Fast Startup (conservative). A full restart creates a new System.
    public static long CreationTime(int pid, System.Collections.Generic.List<long> children) {
        for (int size = 1 << 20; size <= 64 << 20; size *= 2) {
            var info = new byte[size];
            int status = NtQuerySystemInformation(5, info, size, IntPtr.Zero);
            if (status == unchecked((int)0xc0000004)) continue; // STATUS_INFO_LENGTH_MISMATCH
            if (status != 0) break;
            int idOffset = IntPtr.Size == 8 ? 80 : 68;
            long created = 0;
            for (int pos = 0; ; ) {
                if (BitConverter.ToInt32(info, pos + idOffset) == pid) {
                    created = BitConverter.ToInt64(info, pos + 32);
                    if (created <= 0) throw new InvalidOperationException("cannot verify process creation time");
                }
                // Use one snapshot. The current PID holder can follow its children.
                if (children != null && BitConverter.ToInt32(info, pos + idOffset + IntPtr.Size) == pid)
                    children.Add(BitConverter.ToInt64(info, pos + 32));
                int next = BitConverter.ToInt32(info, pos);
                if (next == 0) break;
                pos += next;
            }
            if (created > 0 || children != null) return created; // zero only for an absent fence owner
            break;
        }
        throw new InvalidOperationException("cannot verify process creation time");
    }

    [DllImport("ntdll")] static extern int NtQueryInformationProcess(IntPtr process, int kind, IntPtr buffer, int size, out int used);
    [DllImport("shell32", CharSet=CharSet.Unicode)] static extern IntPtr CommandLineToArgvW(string cmd, out int count);
    [DllImport("kernel32")] static extern IntPtr LocalFree(IntPtr p);

    // The dump helper uses the same image and job. Inspect argv on the
    // pinned member, never by PID. Unknown roles must drain on their own.
    public static bool IsGame(IntPtr process) {
        const int size = 0x11000;
        IntPtr buffer = Marshal.AllocHGlobal(size);
        try {
            int used, count;
            // ProcessCommandLineInformation returns a UNICODE_STRING.
            if (NtQueryInformationProcess(process, 60, buffer, size, out used) != 0) return false;
            int length = (ushort)Marshal.ReadInt16(buffer);
            if (length == 0) return false;
            string cmd = Marshal.PtrToStringUni(Marshal.ReadIntPtr(buffer, IntPtr.Size), length / 2);
            IntPtr argv = CommandLineToArgvW(cmd, out count);
            if (argv == IntPtr.Zero) return false;
            try {
                return count == 1 || (count > 1 && Marshal.PtrToStringUni(Marshal.ReadIntPtr(argv, IntPtr.Size)) != "write-dump");
            } finally { LocalFree(argv); }
        } finally { Marshal.FreeHGlobal(buffer); }
    }
}
}
'@
}

function Get-GateCandidates($processName) { [Diagnostics.Process]::GetProcessesByName($processName) }

function Find-GateChild($job, $image, $processName) {
    # The name only narrows the lookup. Pin the handle BEFORE checking job
    # membership and the resolved image, and keep it open through shutdown.
    $found = $null
    $candidates = @(Get-GateCandidates $processName)
    try {
        foreach ($candidate in $candidates) {
            try { $handle = $candidate.Handle } catch { continue }
            if (-not $handle -or $handle -eq [IntPtr]::Zero -or [VicityGate.Job]::Wait($handle, 0)) { continue }
            try {
                if (-not $job.Owns($handle) -or -not [VicityGate.Job]::IsGame($handle)) { continue }
                if ([VicityGate.Job]::Image($handle) -cne $image) { throw 'ambiguous game in launcher job' }
            } catch {
                if ([VicityGate.Job]::Wait($handle, 0)) { continue }
                throw
            }
            if ($found -and -not $found.HasExited) { throw 'ambiguous game in launcher job' }
            $found = $candidate
        }
    } catch {
        $found = $null
        throw
    } finally {
        foreach ($candidate in $candidates) { if ($found -ne $candidate) { $candidate.Dispose() } }
    }
    $found
}

function Stop-GateChild($job, $handle, $description, $afterClose = $null, $timeoutMs = 10000) {
    if (-not [VicityGate.Job]::Wait($handle, 0)) {
        Add-Line "kill requested: $description"
        $failure = $null
        try { $job.Kill($handle) } catch { $failure = $_ }
        if (-not [VicityGate.Job]::Wait($handle, $timeoutMs)) {
            if ($failure) { throw $failure }
            throw "timeout waiting for $description after kill request"
        }
        # A natural exit can win even after a successful TerminateProcess.
        # Only the signaled handle decides whether it is safe to proceed.
        $code = $null
        try { $code = [VicityGate.Job]::ExitCode($handle) } catch { }
        if (-not $failure -and $code -eq -1) {
            if ($null -ne $afterClose) { Add-Line "killed: $description had not ended $afterClose s after the close" }
            else { Add-Line "killed: $description (kill confirmed)" }
        }
    }
    Add-Line "exit observed: $description"
}

function Remove-GateFence {
    for ($i = 0; ; $i++) {
        try { Remove-Verified $fence; return }
        catch {
            if ($i -ge 10) { throw "cannot remove $($fence): $_" }
            Start-Sleep -Milliseconds 200
        }
    }
}

function Complete-GateJob {
    $job = $state.Job
    if ($state.Unknown -and $job.Active()) { throw 'unknown child status' }
    if ($job.Launcher -ne [IntPtr]::Zero) {
        Stop-GateChild $job $job.Launcher 'launcher'
    }
    # Even on launcher timeout, look after its exit. A helper may still
    # be spawning the game. Only zero active members proves quiescence.
    $drain = [Diagnostics.Stopwatch]::StartNew()
    # The dump writer can take 60 s. Re-scan after exit for a relaunch.
    while ($job.Active()) {
        if ($state.Proc -and $state.Proc.HasExited) {
            $state.Proc.Dispose()
            $state.Proc = $null
        }
        if (-not $state.Proc) {
            $state.Proc = Find-GateChild $job $state.Image $processName
        }
        if ($state.Proc -and -not $state.Proc.HasExited) {
            $remaining = 75000 - $drain.ElapsedMilliseconds
            if ($remaining -le 0) { throw 'timeout waiting for launcher job to empty' }
            Stop-GateChild $job $state.Proc.Handle "ViCity $($state.Proc.Id)" -timeoutMs ([Math]::Min(10000L, $remaining))
        }
        if (-not $job.Active()) { break }
        if ($drain.ElapsedMilliseconds -ge 75000) { throw 'timeout waiting for launcher job to empty' }
        Start-Sleep -Milliseconds 100
    }
    Remove-GateFence
}

Initialize-GateJob

# ---- what is put back ------------------------------------------------------------------------------------------

# The player's save and the install's build are never moved: a copy of each is set aside (and checked) before the
# run changes anything, and put back over what the run left. A move of a folder with a file held open by another
# program (a backup, a scanner) would leave a part behind.
function Save-Keep {
    if (Test-Path -LiteralPath "$savesKeep.tmp") { Remove-Item -LiteralPath "$savesKeep.tmp" -Recurse -Force }
    if (Test-Path -LiteralPath $saves) {
        Copy-Item -LiteralPath $saves "$savesKeep.tmp" -Recurse
        if ((Get-TreeSha256 "$savesKeep.tmp") -ne (Get-TreeSha256 $saves)) { throw "the copy of the save ($savesKeep.tmp) is not the save: nothing was changed" }
    } else { New-Item -ItemType Directory -Force "$savesKeep.tmp" | Out-Null }
    Rename-Item -LiteralPath "$savesKeep.tmp" (Split-Path $savesKeep -Leaf)
}
# The copy set aside back over the save, and gone only once the save is the copy by content.
function Restore-Save {
    New-Item -ItemType Directory -Force $saves | Out-Null
    & robocopy $savesKeep $saves /MIR /IS /IT /R:3 /W:1 /NFL /NDL /NJH /NJS /NP | Out-Null
    if ((Get-TreeSha256 $saves) -ne (Get-TreeSha256 $savesKeep)) { throw "the save is not yet the one set aside (robocopy said $LASTEXITCODE)" }
}
function Remove-SaveKeep {
    # (Under another name first: a copy only partly removed is never taken for the player's save by a later run.)
    if (Test-Path -LiteralPath "$savesKeep.done") { Remove-Item -LiteralPath "$savesKeep.done" -Recurse -Force }
    Rename-Item -LiteralPath $savesKeep (Split-Path "$savesKeep.done" -Leaf)
    Remove-Item -LiteralPath "$savesKeep.done" -Recurse -Force
}
function Remove-Verified($file) {
    if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file -Force }
    if (Test-Path -LiteralPath $file) { throw "$file still exists" }
}

function Write-GateRecord($path, $value) {
    $stream = [IO.File]::Open($path, 'CreateNew', 'Write', 'None')
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($value)
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush($true)
    } finally { $stream.Dispose() }
}

function Save-GateSettings {
    $keep = Join-Path $Install '.gate-settings-keep'
    New-Item -ItemType Directory -Force $keep | Out-Null
    $record = @{
        Incident = Get-Date -Format 'yyyyMMdd-HHmmss-fffffff'
        Keep = $keep; Title = $TitleId; Image = $state.Image
    }
    foreach ($name in 'settings.ini', 'launcher-wrote.ini') {
        $file = Join-Path $dataDir $name
        $record[$name] = 'absent'
        if (Test-Path -LiteralPath $file) {
            $copy = Join-Path $keep $name
            Copy-Item -LiteralPath $file $copy -Force
            $hash = Get-Sha256 $file
            if (-not $hash -or (Get-Sha256 $copy) -ne $hash) { throw "bad settings backup: $file" }
            $record[$name] = $hash
        }
    }
    # Publish both presence decisions together, before the first change.
    Write-GateRecord "$journal.tmp" ($record | ConvertTo-Json)
    [IO.File]::Move("$journal.tmp", $journal)
    $state.Staged = $true
}

function Restore-GateSettings($record, $name, $retry) {
    $file = Join-Path $dataDir $name
    $hash = $record.$name
    if ($hash -ne 'absent') {
        $copy = Join-Path $record.Keep $name
        if ($hash -notmatch '^[a-f0-9]{64}$' -or (Get-Sha256 $copy) -ne $hash) { throw "missing or changed backup: $copy" }
    }
    if ($retry -and (Test-Path -LiteralPath $file) -and (Get-Sha256 $file) -ne $hash) {
        Copy-Item -LiteralPath $file "$file.gate-left-$([guid]::NewGuid())"
    }
    if ($hash -eq 'absent') { Remove-Verified $file; return }
    Copy-Item -LiteralPath $copy $file -Force
    if ((Get-Sha256 $file) -ne $hash) { throw "settings verification failed: $file" }
}

function Copy-GateBuild($stream, $file) {
    # Keep the image locked against new launches throughout the restore.
    $source = [IO.File]::OpenRead($file)
    try {
        $stream.Position = 0
        $stream.SetLength(0)
        $source.CopyTo($stream)
        $stream.Flush($true)
        $stream.Position = 0
        $source.Position = 0
        if ((Get-FileHash -InputStream $stream).Hash -ne (Get-FileHash -InputStream $source).Hash) {
            throw "build verification failed: $file"
        }
    } finally { $source.Dispose() }
}

function Get-GateCreationTime($ownerId, $children) { [VicityGate.Job]::CreationTime($ownerId, $children) }
function Get-GateBoot { Get-GateCreationTime 4 }

function Write-GateFence {
    $boot = Get-GateBoot
    $created = Get-GateCreationTime $PID
    Write-GateRecord $fence "v2 $boot $PID $created"
}

# Called only under the install lock and exclusive image guards. The gate
# identity is a veto for recovery, never a way to acquire a kill target.
function Resolve-GateFence {
    $value = [IO.File]::ReadAllText($fence)
    if ($value -cnotmatch '\Av2 ([1-9][0-9]{0,17}) ([1-9][0-9]{0,8}) ([1-9][0-9]{0,17})\z') {
        throw "invalid or legacy $fence. See README: If the gate refuses to start"
    }
    $boot, $ownerId, $created = [long]$Matches[1], [int]$Matches[2], [long]$Matches[3]
    if ($boot -eq (Get-GateBoot)) {
        $children = [Collections.Generic.List[long]]::new()
        $holder = Get-GateCreationTime $ownerId $children
        if ($holder -eq $created) { throw "recorded gate still running: $fence" }
        # A killed gate can leave a launcher about to start a game. Windows
        # retains parent PIDs across reuse, so exclude children outside this gate's lifetime.
        foreach ($child in $children) {
            if ($child -le 0) { throw 'cannot verify process creation time' }
            if ($child -ge $created -and ($holder -eq 0 -or $child -lt $holder)) {
                throw 'possible gate child still running'
            }
        }
    }
    Assert-GateIdle -Recover
    Remove-GateFence
}

function Assert-GateIdle([switch]$Recover) {
    if (-not $Recover -and (Test-Path -LiteralPath $fence)) { throw "unexpected fence: $fence" }
    # Other installs may share saves (junctions or data overrides). A game
    # outside this job can veto staging or recovery, never become a target.
    foreach ($name in $gameNames) {
        $running = [Diagnostics.Process]::GetProcessesByName($name)
        if ($running.Count) {
            foreach ($p in $running) { $p.Dispose() }
            throw 'another game is running'
        }
    }
}

function Open-GateImages([switch]$Recover) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        Assert-GateIdle -Recover:$Recover
        $guards = @{}
        try {
            foreach ($name in $gameNames) {
                $path = Join-Path $Bin "$name.exe"
                if ($name -eq $processName -or (Test-Path -LiteralPath $path)) {
                    $guards[$name] = [IO.File]::Open($path, 'Open', 'ReadWrite', 'None')
                }
            }
            break
        } catch {
            foreach ($stream in $guards.Values) { $stream.Dispose() }
            if ($timer.ElapsedMilliseconds -ge 10000) { throw "cannot lock image $path after 10 s: $_" }
            Start-Sleep -Milliseconds 250
        }
    }
    try {
        $image = [VicityGate.Job]::Canonical($guards[$processName].SafeFileHandle)
        if ($Recover) { $state.Image = $image }
        if ($image -cne $state.Image) { throw 'install image changed' }
        Assert-GateIdle -Recover:$Recover
        if ($Recover -and (Test-Path -LiteralPath $fence)) { Resolve-GateFence }
        return $guards
    } catch {
        foreach ($stream in $guards.Values) { $stream.Dispose() }
        throw
    }
}

function Read-GateJournal {
    $record = $null
    if (Test-Path -LiteralPath $journal) {
        try {
            $record = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($journal))
            if (-not $record.Title -or -not $record.Image -or -not [IO.Path]::IsPathRooted($record.Keep) -or
                $record.'settings.ini' -notmatch '^(absent|[a-f0-9]{64})$' -or
                $record.'launcher-wrote.ini' -notmatch '^(absent|[a-f0-9]{64})$') { throw 'invalid fields' }
            if ($record.Incident) {
                # Only older journals used <run>\keep and lacked an incident ID.
                if ($record.Incident -notmatch '\A[0-9]{8}-[0-9]{6}-[0-9]{7}\z') { throw 'invalid incident stamp' }
                if ($record.Keep -ne (Join-Path $Install '.gate-settings-keep')) { throw 'invalid settings location' }
            }
        } catch { throw "invalid journal $journal. See README: If the gate refuses to start" }
        if ($record.Title -ne $TitleId -or $record.Image -ne $state.Image) { throw "wrong install for $journal" }
    }
    if (Test-Path -LiteralPath "$journal.ready") {
        $expected = [IO.File]::ReadAllText("$journal.ready")
        if (-not (Test-Path -LiteralPath $savesKeep -PathType Container) -or
            $expected -cne "$(Get-Sha256 $journal) $(Test-Path -LiteralPath $exeKeep -PathType Leaf)") {
            throw 'missing or changed recovery material'
        }
    } elseif ($state.Ready) { throw 'missing recovery marker' }
    $record
}

# Recover interrupted runs as well as this one. The existing save/build
# keep files are themselves commit markers, removed only after verification.
function Restore-Install([switch]$Retry) {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss-fffffff'
    $ok = $true
    $guards = Open-GateImages -Recover:$Retry
    try {
        $record = Read-GateJournal
        if ($Retry) {
            foreach ($part in "$savesKeep.tmp", "$savesKeep.done") {
                if (Test-Path -LiteralPath $part) { Remove-Item -LiteralPath $part -Recurse -Force }
            }
            Remove-Verified "$exeKeep.tmp"
            Remove-Verified "$journal.tmp"
        }
        if (Test-Path -LiteralPath $savesKeep) {
            try {
                if ($Retry -and (Test-Path -LiteralPath $saves) -and (Get-TreeSha256 $saves) -ne (Get-TreeSha256 $savesKeep)) {
                    Copy-Item -LiteralPath $saves (Join-Path $dataDir "saves.gate-left-$stamp") -Recurse
                }
                Restore-Save
                if ($Retry) { Add-Line 'PUT BACK: recovered the save from an interrupted run' }
            } catch { $ok = $false; Add-Line "THE SAVE WAS NOT PUT BACK ($savesKeep): $_" }
        }
        if (Test-Path -LiteralPath $exeKeep) {
            try {
                $stream = $guards[$processName]
                if ($Retry) {
                    $incident = if ($record.Incident) { $record.Incident } else {
                        (Get-Item -LiteralPath $exeKeep).CreationTimeUtc.ToString('yyyyMMdd-HHmmss-fffffff')
                    }
                    $aside = "$GameExe.gate-left-$incident"
                    if (-not (Test-Path -LiteralPath $aside -PathType Leaf)) {
                        $left = [IO.File]::Open("$aside.tmp", 'Create', 'Write')
                        try { $stream.CopyTo($left); $left.Flush($true) } finally { $left.Dispose() }
                        [IO.File]::Move("$aside.tmp", $aside)
                        $stream.Position = 0
                    }
                }
                Copy-GateBuild $stream $exeKeep
                if ($Retry) { Add-Line 'PUT BACK: recovered the build from an interrupted run' }
            } catch { $ok = $false; Add-Line "THE BUILD WAS NOT PUT BACK ($exeKeep): $_" }
        }
        if ($record) {
            foreach ($name in 'settings.ini', 'launcher-wrote.ini') {
                try { Restore-GateSettings $record $name $Retry }
                catch { $ok = $false; Add-Line "SETTINGS NOT RESTORED ($name): $_" }
            }
        }
        try { Remove-Verified $worldScript }
        catch { $ok = $false; Add-Line "WORLD SCRIPT NOT REMOVED: $_" }
        if ($ok) {
            Remove-Verified "$journal.ready"
            if (Test-Path -LiteralPath $savesKeep) { Remove-SaveKeep }
            Remove-Verified $exeKeep
            Remove-Verified $journal
            $keep = Join-Path $Install '.gate-settings-keep'
            if (Test-Path -LiteralPath $keep) {
                foreach ($name in 'settings.ini', 'launcher-wrote.ini') { Remove-Verified (Join-Path $keep $name) }
                try { [IO.Directory]::Delete($keep) }
                catch [IO.IOException] {
                    if (($_.Exception.HResult -band 0xffff) -ne 145) { throw } # ERROR_DIR_NOT_EMPTY
                    if (-not $state.KeepReported) {
                        Add-Line "Left non-empty settings directory in place: $keep"
                        $state.KeepReported = $true
                    }
                }
            }
        }
    } finally {
        foreach ($stream in $guards.Values) { $stream.Dispose() }
    }
    if (-not $ok) { throw 'install recovery incomplete' }
}

function Enter-GateInstall {
    $state.Lock = [IO.FileStream]::new(
        [string](Join-Path $Install '.gate-lock'), [IO.FileMode]::OpenOrCreate,
        [IO.FileAccess]::ReadWrite, [IO.FileShare]::None, 1, [IO.FileOptions]::DeleteOnClose)
    Restore-Install -Retry
}

function Exit-GateInstall {
    try {
        if ($state.Job) { Complete-GateJob }
        if ($state.Staged) { Restore-Install }
        return $true
    } catch {
        Add-Line "QUARANTINE: unknown or failed cleanup, recovery retained: $_"
        return $false
    } finally {
        if ($state.Proc) { $state.Proc.Dispose() }
        if ($state.Job) { $state.Job.Dispose() }
        if ($state.Lock) { $state.Lock.Dispose() }
    }
}

function Start-GateLauncher($app, $arguments) {
    Assert-GateIdle
    $job = [VicityGate.Job]::new()
    try { Write-GateFence } catch { $job.Dispose(); throw }
    $state.Job = $job
    $state.Job.Start($app, $arguments, $Install)
}

function Install-GateFiles {
    $guards = Open-GateImages
    try {
        Save-GateSettings
        Save-Keep
        if ($Exe) {
            $stream = $guards[$processName]
            $backup = [IO.File]::Open("$exeKeep.tmp", 'CreateNew', 'Write')
            try { $stream.CopyTo($backup) } finally { $backup.Dispose() }
            $stream.Position = 0
            if ((Get-Sha256 "$exeKeep.tmp") -ne (Get-FileHash -InputStream $stream).Hash) { throw 'bad install build backup' }
            [IO.File]::Move("$exeKeep.tmp", $exeKeep)
        }
        # Until all parts verify, a missing backup is never evidence that
        # a previous restore succeeded. Commit before modifying the install.
        Write-GateRecord "$journal.ready" "$(Get-Sha256 $journal) $([bool]$Exe)"
        $state.Ready = $true
        if ($Exe) { Copy-GateBuild $stream $Exe }
        Install-Save
        if ($anyWorld) {
            New-Item -ItemType Directory -Force (Split-Path $worldScript) | Out-Null
            [IO.File]::WriteAllText($worldScript, (Get-WorldLua 'idle' $null))
        }
    } finally { foreach ($stream in $guards.Values) { $stream.Dispose() } }
}

function Install-Save {
    # The player's own stays in place for the run: beside the story's slots (SARC...~) it holds the profile
    # (Player~, SettingsProfileSettings~), and a game without one opens with its first-start screens (warnings to
    # read, boxes to tick), which pressing one button never gets through.
    $slot = Join-Path $saves "0009000000000001\00000000-0000-0000-0000-0000$($TitleId.ToLower())"
    if (-not @(Get-ChildItem -LiteralPath $slot -Directory -ErrorAction SilentlyContinue | Where-Object Name -match '^(Player|SettingsProfileSettings)~').Count) {
        Add-Line "note: no profile in the install's save ($slot): the game opens with its first-start screens, which the gate cannot answer; start the game by hand once and accept them"
    }
    if (-not $savePreset) { return }
    # The story's slots are the preset's alone, so that the one the game continues is the preset's.
    Get-ChildItem -LiteralPath $slot -Directory -ErrorAction SilentlyContinue | Where-Object Name -match '^SARC\d+~' | Remove-Item -Recurse -Force
    # The zip's (or folder's) SARC...~ folders into the title's slot (not a Player~ of the preset's: the profile is
    # the player's).
    $tmp = Join-Path $runDir 'save-tmp'
    New-Item -ItemType Directory -Force $tmp | Out-Null
    try {
        if (Test-Path -LiteralPath $savePreset -PathType Container) { Copy-Item -LiteralPath $savePreset (Join-Path $tmp 'in') -Recurse } else { Expand-Archive -LiteralPath $savePreset -DestinationPath $tmp }
        $dirs = @(Get-ChildItem -LiteralPath $tmp -Directory -Recurse | Where-Object Name -match '^SARC\d+~')
        if (-not $dirs.Count) { throw "no save slots in $savePreset (SARC...~ folders)" }
        New-Item -ItemType Directory -Force $slot | Out-Null
        foreach ($d in $dirs) {
            $to = Join-Path $slot $d.Name
            if (Test-Path -LiteralPath $to) { Remove-Item -LiteralPath $to -Recurse -Force }
            Copy-Item -LiteralPath $d.FullName $to -Recurse
        }
    } finally { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue }
}

# ---- the log, read as it grows ---------------------------------------------------------------------------------

$script:LogPos = 0L; $script:LogRest = ''
function Read-NewLines($file) {
    $out = @()
    if (-not $file -or -not (Test-Path -LiteralPath $file)) { return $out }
    try {
        $fs = [IO.File]::Open($file, 'Open', 'Read', 'ReadWrite, Delete')
        try {
            if ($fs.Length -le $script:LogPos) { return $out }
            [void]$fs.Seek($script:LogPos, 'Begin')
            $buf = New-Object byte[] ([int][Math]::Min(4MB, $fs.Length - $script:LogPos))
            $n = $fs.Read($buf, 0, $buf.Length)
            $script:LogPos += $n
            $text = $script:LogRest + [Text.Encoding]::UTF8.GetString($buf, 0, $n)
        } finally { $fs.Dispose() }
        $end = $text.LastIndexOf("`n")
        if ($end -lt 0) { $script:LogRest = $text; return $out }
        $script:LogRest = $text.Substring($end + 1)
        $out = @($text.Substring(0, $end) -split "`r?`n" | ForEach-Object { $_ -replace "$([char]27)\[[0-9;]*[A-Za-z]", '' })
    } catch { }
    $out
}
# Whether VISE's log (a .log in bin\) holds the text. (Not by the file's time: Windows does not move that of a
# file held open. The text has the step's own id, so an older log cannot answer.)
function Find-InViseLog([string]$text) {
    foreach ($f in @(Get-ChildItem -LiteralPath $Bin -Filter '*.log' -File -ErrorAction SilentlyContinue)) {
        try {
            $fs = [IO.File]::Open($f.FullName, 'Open', 'Read', 'ReadWrite, Delete')
            try { if ($fs.Length -gt 4MB) { [void]$fs.Seek(-4MB, 'End') }; $r = New-Object IO.StreamReader($fs); $all = $r.ReadToEnd() } finally { $fs.Dispose() }
            $i = $all.LastIndexOf($text)
            if ($i -ge 0) { return ($all.Substring($i) -split "`r?`n")[0] }
        } catch { }
    }
    $null
}
function Send-Pad([string]$step) {
    for ($try = 0; $try -lt 5; $try++) {
        try { [IO.File]::AppendAllText($liveFile, "$step`n", [Text.Encoding]::ASCII); return } catch { Start-Sleep -Milliseconds 10 }
    }
    Add-Line "pad step not written: $step"
}

function Wait-GateGame {
    if (-not [VicityGate.Job]::Wait($state.Job.Launcher, ($LauncherTimeout * 1000))) {
        Add-Line "timeout: launcher after $LauncherTimeout s"
        throw "the launcher had not ended after $LauncherTimeout s (vicity.ps1 -NoGui)"
    }
    $proc = $null
    for ($i = 0; $i -lt 100 -and -not $proc; $i++) {
        try { $proc = Find-GateChild $state.Job $state.Image $processName }
        catch { $state.Unknown = $true; throw }
        if (-not $proc) { Start-Sleep -Milliseconds 200 }
    }
    $state.Proc = $proc
    $proc
}

function Close-GateGame($proc, $ended, $quick, $why) {
    if (-not $ended) {
        $proc.Refresh()
        $asked = $false
        try { $asked = $proc.CloseMainWindow() } catch { }
        Add-Line "stop requested (the window's close$(if (-not $asked) { ': it has no window to close' })) at $(Get-Now) s: $why"
        $wait = if ($quick -or -not $asked) { 10 } else { $CloseTimeout }
        if (-not $proc.WaitForExit($wait * 1000)) {
            Add-Line "timeout: ViCity $($proc.Id) after $wait s"
            try { Stop-GateChild $state.Job $proc.Handle "ViCity $($proc.Id)" $wait }
            catch { $state.Unknown = $true; throw }
        } else { Add-Line "exit observed: ViCity $($proc.Id)" }
    }
    if ($ended) { Add-Line "exit observed: ViCity $($proc.Id)" }
    if ($proc.HasExited) { Add-Line ("vicity-engine.exe exited with 0x{0:X8}" -f ([int64]$proc.ExitCode -band 0xFFFFFFFFL)) }
}

function Complete-GateRun($code) {
    if (-not (Exit-GateInstall)) { return 3 }
    return $code
}

# ---- the run ---------------------------------------------------------------------------------------------------

$state = @{}
try { Enter-GateInstall } catch {
    if ($state.Lock) { $state.Lock.Dispose() }
    Stop-NotStarted "install locked or recovery incomplete: $_" $runDir
}
$code = 1
$t0 = Get-Date
$clock = [Diagnostics.Stopwatch]::StartNew()
$clockUtc = [DateTime]::UtcNow
$ran = New-Object Collections.Generic.List[object]   # the segments that ran: name, start and end on the run's clock
function Get-Now { [Math]::Round($clock.Elapsed.TotalSeconds, 1) }
try {
    Add-Line "run label=$Label seconds=$nominal scenario=$($sc.Name)"
    $rejections = New-Object Collections.Generic.List[string]
    if ($VerifyRender) { Add-Line "setting gate.verify_render=$($VerifyRender.ToLowerInvariant())" }
    if ($MaxBackgroundCpuPercent) {
        Add-Line "setting gate.max_background_cpu_percent=$MaxBackgroundCpuPercent"
        $cpuSamples = New-Object Collections.Generic.List[object]
    }
    if ($suite) {
        Add-Line "diagnostic only / validated=false / control=unknown consumption=unknown"
        Add-Line "build lane_sha256=$($policy.Sha)"
        Add-Line "build replacement_sha256=$($policy.Replacement)"
        Add-Line "suite hashes gate=$(Get-Sha256 "$Here\gate.ps1") script=$(Get-Sha256 "$Here\suite-world.luau") routes=$(Get-Sha256 "$root93\routes.json") reporter=$(Get-Sha256 $Reporter)"
        if ($suite.Full7) {
            Add-Line "build suite_sha256=$($suite.Definition)"
            Add-Line "setting gate.full7=$($suite.Definition)"
            Add-Line "setting gate.observer=$(Get-Sha256 "$Here\gate.ps1")/$(Get-Sha256 "$Here\suite-world.luau")/$(Get-Sha256 $Reporter)"
            if ($suite.Dry) { $rejections.Add('Full7 dry run only') }
        } elseif ($suite.Scout -or !$NoPictures) { $rejections.Add('scout or visual job only') }
    }
    Install-GateFiles
    Add-Line "build vicity_sha256=$(Get-Sha256 $GameExe)"
    Add-Line "build title_sha256=$(Get-Sha256 (Join-Path $gameDir $titleExe))"
    Add-Line "build launcher_sha256=$(Get-Sha256 $Launcher)"
    Add-Line "build input=$(if ($sc.Sha) { "scenario:$($sc.Sha)" } else { 'none' })"
    Add-Line "build save=$(Get-TreeSha256 $saves)"
    [IO.File]::WriteAllText($liveFile, '')
    [IO.File]::WriteAllLines($overrides, [string[]]@($over.Keys | ForEach-Object { "$_=$($over[$_])" }), (New-Object Text.UTF8Encoding $true))
    $crashLog = Join-Path $dataDir 'crashes.log'
    $crashFrom = if (Test-Path -LiteralPath $crashLog) { (Get-Item -LiteralPath $crashLog).Length } else { 0 }

    # The launcher, as the launcher's own Play: it prepares, starts vicity-engine.exe and ends.
    if (-not $NoPictures) { New-Item -ItemType Directory -Force $frames | Out-Null }
    $front = [VicityGate.Win]::GetForegroundWindow()
    Add-Line "setting gate.window=$(if ($Foreground) { 'foreground' } else { 'background' })"
    Add-Line "setting gate.pictures=$(if ($NoPictures) { 'off' } else { 'on' })"
    $env:VICITY_GATE_SETTINGS = $overrides
    try {
        Start-GateLauncher "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" ('-NoProfile -ExecutionPolicy Bypass -File "{0}" -NoGui' -f $Launcher)
    } finally { Remove-Item env:VICITY_GATE_SETTINGS -ErrorAction SilentlyContinue }
    $proc = Wait-GateGame
    $said = if (Test-Path -LiteralPath "$overrides.messages") { (Get-Content -LiteralPath "$overrides.messages") -join ' | ' } else { '' }
    if ($said) { Add-Line "launcher said: $said" }
    if (-not $proc) { throw "the launcher started no vicity-engine.exe$(if ($said) { ": $said" })" }
    $errLog = @(Get-ChildItem -LiteralPath (Join-Path $Install 'logs') -Filter 'run-*.log.err' | Where-Object { $_.LastWriteTime -ge $t0.AddSeconds(-2) } | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
    if (-not $errLog) { throw 'the launcher wrote no logs\run-*.log.err' }
    Add-Line "started: ViCity $($proc.Id) at $(Get-Now) s; its log is $errLog"
    $backUntil = $null; $gaveBack = 0; $pictureAt = $null
    $bootFrom = $clock.Elapsed.TotalSeconds

    $phase = 'boot'; $why = ''; $ended = $false; $quick = $false
    $firstFrame = $false; $run = 0; $nextPress = 0.0; $lastFrameAt = 0.0; $stallAt = $null
    $phaseEnd = 0.0; $segIndex = -1; $seg = $null; $segStart = 0.0; $stepIndex = 0; $worldId = ''; $held = @{}
    # A route's script: its id while its answer is awaited, when to give up on it, and whether a route ran yet.
    $routeId = ''; $routeUntil = 0.0; $nextRouteLook = 0.0; $routeRan = $false
    $memLow = $null; $memLowAt = 0.0; $nextMem = 0.0; $nextWorldLook = 0.0
    while ($true) {
        Start-Sleep -Milliseconds 100
        $now = $clock.Elapsed.TotalSeconds
        foreach ($l in (Read-NewLines $errLog)) {
            if ($l -match ' (?:vicity|jaxe)_gpu::host: [\d.]+ fps, .*?(\d+) draws/frame(?:; dropped per frame: (\d+) without)?') {
                $firstFrame = $true; $lastFrameAt = $now; $stallAt = $null
                $net = [double]$Matches[1] - [double]$(if ($Matches[2]) { $Matches[2] } else { 0 })
                if ($net -ge $PlayDraws) { $run++ } else { $run = 0 }
            } elseif ($l -match '(?:vicity|jaxe)_gpu::stall: (no frame begun for .*?\))') {
                if (-not $stallAt) { $stallAt = @($now, $Matches[1]) }
            } elseif ($l -match 'host GPU device removed|(?:vicity|jaxe): host GPU failure|host device: removed') {
                if (-not $why) { $why = 'device-loss stop'; $quick = $true; Add-Line "device-loss stop: the host GPU device was removed at $(Get-Now) s" }
            } elseif ($l -match 'host device: no D3D12 device') {
                if (-not $why) { $why = 'no-device stop'; $quick = $true; Add-Line "no-device stop: the layer made no host D3D12 device at $(Get-Now) s" }
            }
        }
        if ($why) { break }
        # The window that was in front, in front again whenever one of the game's has the front: while the game
        # starts (it comes forward more than once) and for 20 s after its first window. The one given the front
        # is the last that had it and was not the game's.
        if (-not $Foreground -and ($phase -eq 'boot' -or $null -eq $backUntil -or $now -lt $backUntil)) {
            $fg = [VicityGate.Win]::GetForegroundWindow()
            if ($fg -ne [IntPtr]::Zero) {
                if ([VicityGate.Win]::Owner($fg) -ne $proc.Id) { $front = $fg }
                else {
                    if ($null -eq $backUntil) { $backUntil = $now + 20 }
                    if ($front -ne [IntPtr]::Zero -and [VicityGate.Win]::IsWindow($front)) {
                        $done = [VicityGate.Win]::GiveBack($fg, $front); $gaveBack++
                        if ($gaveBack -le 5) { Add-Line "window: the game's came to the front at $(Get-Now) s; the one before it $(if ($done) { 'is in front again' } else { 'could not be put in front again' }) (try $gaveBack; in front now: $([VicityGate.Win]::Title([VicityGate.Win]::GetForegroundWindow())))" }
                    }
                }
            }
        }
        # Full7 includes both capture requests in the diagnostic workload.
        if ($pictureAt -and $now -ge $pictureAt) {
            $pictureAt = $null
            try {
                if ($suite) {
                    $index=$suite.Pictures.Count
                    $offsets=if ($suite.Full7) { 10,20 } else { 5,10,15,20 }
                    $offset=$offsets[$index]
                    if ($phase -ne 'segment' -or $now-$segStart -ge $offset+1 -or (Test-Path -LiteralPath "$frames\now")) {
                        throw 'missed suite picture window or previous request pending'
                    }
                    $stamp=Get-Stamp
                    if (!$index) { $suite.PictureUtc=$stamp }
                    $suite.Pictures+=@($stamp)
                    if ($index+1 -lt $offsets.Count) { $pictureAt=$segStart+$offsets[$index+1] }
                }
                [IO.File]::WriteAllText((Join-Path $frames 'now'), '')
                if ($suite) { Add-Line "suite picture $($seg.Name) offset_s=$offset utc=$stamp" }
                Add-Line "picture asked at $(Get-Now) s for segment $($seg.Name) (frames\: the frame saved next)"
            } catch {
                if ($suite.Full7) { $suite.PictureError="suite picture failed: $_" }
                elseif ($suite) { $rejections.Add("suite picture failed: $_") }
            }
        }
        if ($proc.HasExited) { $ended = $true; Add-Line "ended by itself at $(Get-Now) s, before the gate's stop"; break }
        # A stall line and no frame line for 30 s after it: the title does not come back. (In the world only: a
        # start may go long without a frame, and has the boot timeout.)
        if ($stallAt -and -not $NoStallStop -and $phase -ne 'boot' -and $now - $stallAt[0] -ge 30) {
            $why = 'stall stop'; $quick = $true; Add-Line "stall stop: the title stalled at $([Math]::Round($stallAt[0], 1)) s: $($stallAt[1]); no frame line in the 30 s after"; break
        }
        if ($now -ge $nextMem) {
            $nextMem = $now + 0.5
            $m = [VicityGate.Mem]::Read()
            if ($m) {
                if ($null -eq $memLow -or $m[0] -lt $memLow) { $memLow = $m[0]; $memLowAt = $now }
                if ($m[0] -lt $MemoryStopMB) { $why = 'memory stop'; $quick = $true; Add-Line "memory stop: commit left under $MemoryStopMB MB at $(Get-Now) s (lowest $($m[0]) MB)"; break }
            }
        }
        if ($phase -eq 'boot') {
            if ($run -ge $PlayLines) {
                Add-Line "play clock starts at $(Get-Now) s ($PlayLines frame lines in a row at $PlayDraws draws or more, less those dropped)"
                $phase = 'warmup'; $phaseEnd = $now + $sc.Warmup
            } elseif ($now - $bootFrom -ge $BootTimeout) {
                $why = "boot timeout: no world $BootTimeout s after the game's start"; break
            } elseif ($firstFrame -and $now -ge $nextPress) {
                if ($suite) {
                    if ($suite.Pad.Count -lt $suite.Boot) {
                        try { Send-SuitePad $suite 'press A' } catch { $why="$_"; $rejections.Add($why); break }
                    }
                } else { Send-Pad "press $($sc.MenuButton)" }
                $nextPress = $now + $sc.MenuPeriod
            }
            continue
        }
        if ($phase -eq 'warmup' -and $now -ge $phaseEnd) { $phase = 'next' }
        if ($phase -eq 'next') {
            $segIndex++
            if ($segIndex -ge $sc.Segments.Count) { $why = 'the scenario is done'; break }
            $seg = $sc.Segments[$segIndex]; $stepIndex = 0
            if ($suite) {
                try {
                    if (!(Test-Path -LiteralPath "$Bin\vise_core.dll")) { throw 'missing VISE' }
                    $suite.Cursors=@{}
                    foreach ($f in (Get-ChildItem -LiteralPath $Bin -Filter '*.log' -File)) {
                        $suite.Cursors[$f.FullName]=Get-SuiteCursor $f.FullName $f.Length
                    }
                    # Duplicate the pinned visit with a fresh VM and nonce.
                    # Let it release normally before starting the scored copy.
                    if ($suite.Full7 -and !$suite.Primed -and $seg.Name -ceq $suite.Full7.unscored_before) {
                        $suite.Priming=$true
                        Add-Line "unscored rain warm-up starts run=$($suite.Nonce)"
                    }
                    $lua=Get-SuiteLua $suite $seg
                    if ($suite.Priming) { [IO.File]::WriteAllText("$runDir\suite-rain-warmup.luau",$lua) }
                    elseif ($suite.Survey) { [IO.File]::WriteAllText("$runDir\suite-$segIndex.luau",$lua) }
                    [IO.File]::WriteAllText("$runDir\suite.luau",$lua)
                    [IO.File]::WriteAllText($worldScript,$lua)
                    $phase='prepare'; $phaseEnd=$now+2*$WorldTimeout+$seg.Settle
                    if ($suite.Full7 -and $seg.Weather -eq 'RAIN' -and !$suite.Priming) {
                        $phaseEnd=$now+2*$WorldTimeout+$suite.Full7.rain_settle_limit_ms/1000
                    }
                } catch { $why="$_"; $rejections.Add($why); break }
            } elseif (Test-World $seg) {
                if (Test-Path -LiteralPath (Join-Path $Bin 'vise_core.dll')) {
                    $worldId = "$Label-$segIndex-$([Guid]::NewGuid().ToString('N').Substring(0, 8))"
                    [IO.File]::WriteAllText($worldScript, (Get-WorldLua $worldId $seg 'step' $routeRan))
                    $phase = 'world'; $phaseEnd = $now + $WorldTimeout; $nextWorldLook = $now + 0.5
                } else {
                    Add-Line "world step not confirmed: $($seg.Name): the mod menu (VISE, bin\vise_core.dll) is not there, so nothing makes it"
                    $phase = 'settle'; $phaseEnd = $now + $seg.Settle; if (-not $NoPictures) { $pictureAt = [Math]::Max($now, $phaseEnd - 1.5) }
                }
            } else { $phase = 'settle'; $phaseEnd = $now + $seg.Settle; if (-not $NoPictures) { $pictureAt = [Math]::Max($now, $phaseEnd - 1.5) } }
        }
        if ($suite -and $phase -in 'prepare','guard','segment','drain') {
            try {
                Read-SuiteTrace $suite
                $now=$clock.Elapsed.TotalSeconds
                if ($suite.Priming -and $phase -eq 'prepare' -and $suite.Stage -eq 4) {
                    if ($suite.Skip) { throw 'skipped rain warm-up' }
                    # No scored markers, CPU samples or picture requests.
                    $suite.Ended=$now
                    $phase='drain'; $phaseEnd=$now+$suite.Full7.rain_warmup_limit_ms/1000+10
                }
                if ($suite.Skip -and $phase -eq 'prepare') {
                    Add-Line "survey $($seg.Name) $($suite.Skip)"
                    $phase='drain'; $phaseEnd=$now+10
                }
                if ($phase -eq 'drain') {
                    if ($now -gt $phaseEnd) { throw 'release timeout' }
                    if ($suite.Stage -eq 5 -and $now -ge $suite.Ended+0.5) {
                        if ($suite.Survey -and $segIndex+1 -lt $sc.Segments.Count) {
                            if ($suite.Priming) { $segIndex-- }
                            Complete-SuitePoint $suite
                            $phase='next'
                            continue
                        }
                        $why='the scenario is done'; break
                    }
                    continue
                }
                if ($phase -eq 'prepare') {
                    while ($suite.Stage -eq 1 -and $suite.Index -lt $suite.Setup.Count -and $now-$suite.SetupAt -ge $suite.Setup[$suite.Index].T) {
                        Send-SuitePad $suite $suite.Setup[$suite.Index].Text
                        $suite.Index++
                    }
                }
                $phase=Get-SuitePhase $suite $phase $now $phaseEnd
                if ($phase -in 'prepare','guard') { continue }
                if ($phase -eq 'settle') { $phaseEnd=$suite.Ready+3 }
            } catch { $why="$_"; $rejections.Add($why); break }
        }
        if ($phase -eq 'world' -and $now -ge $nextWorldLook) {
            $nextWorldLook = $now + 0.5
            $answer = Find-InViseLog "vicity-gate $worldId "
            if ($answer -and $answer -match "vicity-gate $([regex]::Escape($worldId)) done") {
                Add-Line "world step confirmed: $($seg.Name) $(Get-WorldText $seg)$(($answer -replace '^.*?vicity-gate \S+ done', '').TrimEnd())"
                $phase = 'settle'; $phaseEnd = $now + $seg.Settle; if (-not $NoPictures) { $pictureAt = [Math]::Max($now, $phaseEnd - 1.5) }
            } elseif ($answer) {
                Add-Line "world step not confirmed: $($seg.Name): the script said: $(($answer -replace '^.*?vicity-gate \S+ ', ''))"
                $phase = 'settle'; $phaseEnd = $now + $seg.Settle; if (-not $NoPictures) { $pictureAt = [Math]::Max($now, $phaseEnd - 1.5) }
            } elseif ($now -ge $phaseEnd) {
                Add-Line "world step not confirmed: $($seg.Name): no answer from the script in $WorldTimeout s ($(Get-WorldText $seg))"
                $phase = 'settle'; $phaseEnd = $now + $seg.Settle; if (-not $NoPictures) { $pictureAt = [Math]::Max($now, $phaseEnd - 1.5) }
            }
        }
        if ($phase -eq 'settle' -and $now -ge $phaseEnd) {
            if ($suite.Full7 -and $seg.Weather -eq 'RAIN') { Start-Full7RainWindow $suite $seg.Name }
            if ($suite) { $now=$clock.Elapsed.TotalSeconds; $suite.Start=$now }
            $marker=Get-Stamp
            Add-Line "segment $($seg.Name) starts" $marker
            if ($suite) {
                $suite.StartUtc=$marker
                if (!$NoPictures) {
                    $suite.Pictures=@()
                    $pictureAt=if ($suite.Full7) { $now+10 } else { $now+5 }
                }
            }
            $phase = 'segment'; $segStart = $now
            if ($MaxBackgroundCpuPercent) {
                $cpuPrevious = $null
                $cpuStart = $now
                $cpuLast = [VicityGate.Mem]::Cpu($proc.Handle)
            }
            # A route is flown from the segment's start, by a script of its own: on the script's clock, from when
            # the mod menu has loaded it (a moment after this).
            if (!$suite -and $seg.Route -and (Test-Path -LiteralPath (Join-Path $Bin 'vise_core.dll'))) {
                $routeId = "$Label-$segIndex-route-$([Guid]::NewGuid().ToString('N').Substring(0, 8))"
                [IO.File]::WriteAllText($worldScript, (Get-WorldLua $routeId $seg 'fly' $true))
                $routeRan = $true; $routeUntil = $now + $WorldTimeout; $nextRouteLook = $now + 0.5
            }
        }
        if ($phase -eq 'segment') {
            # Sample only inside segments. Keep the samples in memory until shutdown.
            if ($MaxBackgroundCpuPercent -and ($now - $cpuStart -ge 1.0 -or $now - $segStart -ge $seg.Seconds)) {
                $cpu = [VicityGate.Mem]::Cpu($proc.Handle)
                $percent = Measure-GateOutsideCpu $cpuLast $cpu
                $top = @()
                # No process enumeration in a quiet window. The first hot
                # sample sets the baseline for subsequent hot intervals.
                if ($percent -gt $MaxBackgroundCpuPercent) {
                    $snapshot = Get-GateProcessCpu $proc.Id
                    $total = ($cpu[1]-$cpuLast[1])+($cpu[2]-$cpuLast[2])
                    $top = @(Get-GateTopCpu $cpuPrevious $snapshot $total)
                    $cpuPrevious = $snapshot
                } else { $cpuPrevious = $null }
                $cpuSamples.Add([pscustomobject]@{
                    Segment = $seg.Name
                    From = $cpuStart - $segStart
                    Seconds = $now - $cpuStart
                    Percent = $percent
                    TopProcesses = $top
                })
                $cpuStart = $now
                $cpuLast = $cpu
            }
            # The route's script answers once, when it has put the player at the route's start.
            if ($routeId -and $now -ge $nextRouteLook) {
                $nextRouteLook = $now + 0.5
                $answer = Find-InViseLog "vicity-gate $routeId "
                if ($answer -and $answer -match "vicity-gate $([regex]::Escape($routeId)) route started") {
                    Add-Line "route started: $($seg.Name), seen $([Math]::Round($now - $segStart, 1)) s after its start$(($answer -replace '^.*?route started', '').TrimEnd())"
                    $routeId = ''
                } elseif ($answer) {
                    Add-Line "world step not confirmed: $($seg.Name): its route's script said: $(($answer -replace '^.*?vicity-gate \S+ ', ''))"
                    $routeId = ''
                } elseif ($now -ge $routeUntil) {
                    Add-Line "world step not confirmed: $($seg.Name): no answer from its route's script in $WorldTimeout s"
                    $routeId = ''
                }
            }
            while ($stepIndex -lt $seg.Steps.Count -and $now - $segStart -ge $seg.Steps[$stepIndex].T) {
                if ($suite -and $now-$segStart -ge $seg.Seconds) { $rejections.Add('missed timed pad step'); break }
                $text = $seg.Steps[$stepIndex].Text
                if ($suite) {
                    try { Send-SuitePad $suite $text } catch { $why="$_"; $rejections.Add($why); break }
                } else { Send-Pad $text }
                $stepIndex++
                $w = @($text -split ' ')
                if ($w[0] -eq 'down') { $held[$w[1].ToUpper()] = $true } elseif ($w[0] -eq 'up') { $held.Remove($w[1].ToUpper()) }
            }
            if ($why) { break }
            if ($now - $segStart -ge $seg.Seconds) {
                $marker=Get-Stamp
                Add-Line "segment $($seg.Name) ends" $marker
                # The view back to the game's camera (the next segment's world step does it too, in case this
                # script is written over before the mod menu loads it).
                if ($seg.Route -and $routeRan) {
                    if ($routeId) { Add-Line "world step not confirmed: $($seg.Name): no answer from its route's script before the segment ended" }
                    $routeId = ''
                    [IO.File]::WriteAllText($worldScript, (Get-WorldLua "$Label-$segIndex-release-$([Guid]::NewGuid().ToString('N').Substring(0, 8))" $seg 'release' $true))
                }
                $ran.Add([pscustomobject]@{ Name = $seg.Name; From = $segStart; To = $now; Seconds = $seg.Seconds })
                if ($suite) {
                    $suite.EndUtc=$marker
                    $suite.Ended=$now
                    Add-Line "suite stopwatch start=$segStart end=$now"
                    $phase='drain'; $phaseEnd=$now+10
                    try { Reset-SuitePad $suite } catch { $why="$_"; $rejections.Add($why); break }
                    continue
                }
                # The pad back at rest: what a segment holds does not reach into the next.
                foreach ($b in @($held.Keys)) { Send-Pad "up $b" }; $held = @{}
                foreach ($rest in 'stick l 0 0', 'stick r 0 0', 'trigger l 0', 'trigger r 0') { Send-Pad $rest }
                $phase = 'next'
            }
        }
    }

    # A segment the run ended in: what a person did in it is still that segment's (a route driven until the game is closed).
    if ($phase -eq 'segment' -and $seg) { $ran.Add([pscustomobject]@{ Name = $seg.Name; From = $segStart; To = (Get-Now); Seconds = $seg.Seconds }) }

    # The end: the measurement first, so that the shutdown never counts.
    Add-Line "measurement ends at $(Get-Now) s: $why$(if ($ended) { 'vicity-engine.exe ended by itself' })"
    Close-GateGame $proc $ended $quick $why
    if ($null -ne $memLow) { Add-Line "commit left lowest $memLow MB at $([Math]::Round($memLowAt, 1)) s into the run (the system's, sampled every 0.5 s)" }

    if ($suite) {
        Save-SuiteTrace $suite $runDir $why $rejections
        try {
            $parsed=@(Select-String -LiteralPath $errLog -SimpleMatch 'input live:' | ForEach-Object { $_.Line -replace "$([char]27)\[[0-9;]*[A-Za-z]", '' })
            Assert-SuitePad $suite $parsed
            Add-Line "pad parsed=$($suite.Pad.Count) consumption=unknown"
        } catch { $rejections.Add("$_") }
    }
    # What the run was given: every setting the launcher wrote for it.
    $settings = @(Get-ChildItem -LiteralPath (Join-Path $Install 'logs') -Filter 'settings-*.txt' | Where-Object { $_.LastWriteTime -ge $t0.AddSeconds(-2) } | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
    if ($settings) {
        Copy-Item -LiteralPath $settings (Join-Path $runDir 'settings.txt') -Force
        foreach ($l in (Get-Content -LiteralPath $settings)) {
            # The reporter compares settings literally. Keep the actual path in
            # settings.txt and compare verified content across staged builds.
            if ($suite -and $l -eq "VICITY_SHADER_REPLACE=$($More.VICITY_SHADER_REPLACE)") {
                Add-Line "setting gate.replacement_sha256=$($policy.Replacement)"
            } elseif ($l -match '^(VICITY_\w+)=(.*)$') { Add-Line "setting $($Matches[1])=$($Matches[2])" }
            elseif ($l -match '^game: (\w+) = (.*)$') { Add-Line "setting game.$($Matches[1])=$($Matches[2])" }
            elseif ($l -match '^command: (.*)$') { Add-Line "setting command=$($Matches[1])" }
        }
    }
    if ($VerifyRender) {
        $values = if ($settings) { [IO.File]::ReadAllLines($settings) }
        $audit = @(Select-String -LiteralPath $errLog -SimpleMatch 'scene audit:' | ForEach-Object { $_.Line })
        if ($suite) {
            try { Assert-SuiteQuality $values $More.VICITY_SHADER_REPLACE } catch { $rejections.Add("$_") }
        }
        $check = Test-GateRender $VerifyRender $values $audit
        if ($check.Error) { $rejections.Add($check.Error) }
        else { Add-Line "setting gate.audited_scene=$($check.Scene)" }
    }
    if ($MaxBackgroundCpuPercent) {
        [IO.File]::WriteAllText((Join-Path $runDir 'background-cpu.json'), (ConvertTo-Json -InputObject $cpuSamples.ToArray() -Depth 5))
        if ($suite.Full7) { Add-Line "build cpu_sha256=$(Get-Sha256 "$runDir\background-cpu.json")" }
        $problem = Get-GateCpuProblem $cpuSamples $MaxBackgroundCpuPercent
        if ($problem) {
            $rejections.Add($problem)
            foreach ($sample in $cpuSamples) {
                if ($sample.TopProcesses.Count) {
                    Add-Line "outside CPU $($sample.Segment) from_s=$($sample.From) top=$(ConvertTo-Json -InputObject $sample.TopProcesses -Compress)"
                }
            }
        }
        Add-Line "background CPU: $($cpuSamples.Count) samples in measured segments (background-cpu.json)"
    }
    if ($rejections.Count) { Add-Line "setting gate.measurement_error=$($rejections -join ' | ')" }
    if ((Test-Path -LiteralPath $crashLog) -and (Get-Item -LiteralPath $crashLog).Length -gt $crashFrom) {
        $fs = [IO.File]::Open($crashLog, 'Open', 'Read', 'ReadWrite'); try { [void]$fs.Seek($crashFrom, 'Begin'); $gained = (New-Object IO.StreamReader($fs)).ReadToEnd() } finally { $fs.Dispose() }
        [IO.File]::WriteAllText((Join-Path $runDir 'crashes.txt'), $gained)
        foreach ($l in @($gained -split "`r?`n" | Where-Object { $_.Trim() } | Select-Object -First 200)) { Add-Line "crash log: $l" }
    }
    # The performance log the layer wrote for this run, if it is a layer that writes one.
    $perf = @(Get-ChildItem -LiteralPath (Join-Path $Install 'logs') -Filter 'perf-*.csv' -ErrorAction SilentlyContinue | Where-Object { $_.LastWriteTime -ge $t0.AddSeconds(-2) } | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
    if ($perf) { Copy-Item -LiteralPath $perf (Join-Path $runDir 'perf.csv') -Force }
    # What a person did on the pad: counted, and the steps inside segments written as a scenario's pad steps
    # (seconds from the segment's start), to play the same again.
    if ((Test-Path -LiteralPath $recorded) -and $proc) {
        try {
            $born = $proc.StartTime.ToUniversalTime(); $all = 0; $inside = 0; $by = [ordered]@{}
            # The pad as it stands while the steps are read: only changes are recorded, so what is held when a
            # segment starts is written at its second 0 (a trigger pressed since the warm-up still drives).
            $pad = [ordered]@{}; $opened = 0
            $open = {
                param($upTo)
                while ($opened -lt $ran.Count -and $ran[$opened].From -le $upTo) {
                    $name = $ran[$opened].Name
                    foreach ($v in $pad.Values) { if (-not $by.Contains($name)) { $by[$name] = @() }; $by[$name] += "0.00 $v" }
                    Set-Variable -Name opened -Value ($opened + 1) -Scope 1
                }
            }
            foreach ($l in [IO.File]::ReadAllLines($recorded)) {
                if ($l -notmatch '^([0-9.]+)s (.+)$') { continue }
                $all++
                $at = ($born.AddSeconds([double]::Parse($Matches[1], $Inv)) - $clockUtc).TotalSeconds
                $step = $Matches[2]
                & $open $at
                $w = @($step -split ' ')
                $key = if ($w[0] -in 'down', 'up') { "button $($w[1])" } else { "$($w[0]) $($w[1])" }
                $atRest = $w[0] -eq 'up' -or ($w[0] -in 'stick', 'trigger' -and -not ($w | Select-Object -Skip 2 | Where-Object { [double]::Parse($_, $Inv) -ne 0 }))
                if ($atRest) { $pad.Remove($key) } else { $pad[$key] = $step }
                $in = $ran | Where-Object { $at -ge $_.From -and $at -le $_.To } | Select-Object -First 1
                # (The segment's end is the gate's first look after its seconds: a step in between is at its last moment.)
                if ($in) { $inside++; if (-not $by.Contains($in.Name)) { $by[$in.Name] = @() }; $by[$in.Name] += ('{0} {1}' -f ([Math]::Min($at - $in.From, $in.Seconds)).ToString('0.00', $Inv), $step) }
            }
            & $open ([double]::MaxValue)
            if ($all) {
                $text = @('# What a person did on the pad inside each segment of this run, as a scenario''s pad steps (at 0.00: what was held as it started).')
                foreach ($name in $by.Keys) { $text += "# segment $name"; $text += $by[$name] }
                [IO.File]::WriteAllLines((Join-Path $runDir 'input-recorded-segments.txt'), [string[]]$text)
                Add-Line "person input: $all steps by a person on the pad, $inside of them inside segments (input-recorded.txt; those inside segments as scenario steps in input-recorded-segments.txt)"
            }
        } catch { Add-Line "note: the recording of the pad could not be read: $($_.Exception.Message)" }
    }
    # The run's log: the layer's own, then the gate's lines.
    $log = Join-Path $runDir 'vicity.log'
    Copy-Item -LiteralPath $errLog $log -Force
    [IO.File]::AppendAllText($log, "`n" + ($script:Lines -join "`n") + "`n")
    # The mod menu's log (the world steps' answers).
    $vise = Join-Path $Bin 'vise.log'
    if ($anyWorld -and (Test-Path -LiteralPath $vise)) { Copy-Item -LiteralPath $vise (Join-Path $runDir 'vise.log') -Force }
    $stdout = $errLog -replace '\.err$', ''
    if (Test-Path -LiteralPath $stdout) { Copy-Item -LiteralPath $stdout (Join-Path $runDir 'stdout.txt') -Force }

    if ($ActivityCheck) {
        . (Join-Path $Here 'activity-check.ps1')
        $activityLog = [IO.File]::ReadAllLines($log)
        $streamFrames = @(Get-ActivityStreamFrames $activityLog)
        if ($streamFrames.Count) {
            $streamFrames | Export-Csv -LiteralPath (Join-Path $runDir 'rt-stream.csv') -NoTypeInformation -Encoding UTF8
        }
        $evidence = Get-ActivityEvidence $activityLog $streamFrames
        $evidence | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $runDir 'activity-evidence.json') -Encoding UTF8
        $issues = @(Get-ActivityIssues $activityLog)
        if ($evidence.SegmentOverBudget -or $evidence.OutsideSegmentOverBudget) {
            $issues += "Stream budget exceeded in $($evidence.SegmentOverBudget) measured and $($evidence.OutsideSegmentOverBudget) other intervals"
        }
        if ($issues.Count) { throw ('Activity preflight failed. ' + ($issues -join ' | ')) }
    }
    $a = @('report', $log, '--json', (Join-Path $runDir 'summary.json'), '--min-play-s', ([Math]::Max(1, $nominal - 2)).ToString($Inv), '--skip-s', $SkipSeconds.ToString($Inv))
    if (Test-Path -LiteralPath (Join-Path $runDir 'perf.csv')) { $a += @('--perf', (Join-Path $runDir 'perf.csv')) }
    if ($MinP5Fps -gt 0) { $a += @('--min-p5-fps', $MinP5Fps.ToString($Inv)) }
    if ($AllowUnconfirmedWorld) { $a += '--allow-unconfirmed-world' }
    $text = & $Reporter @a
    $code = $LASTEXITCODE
    # An older prebuilt reporter may ignore gate.measurement_error. Keep
    # the evidence, but never offer its PASS summary for an A/B comparison.
    if ($rejections.Count -and $code -eq 0) {
        throw "measurement rejected ($($rejections -join ' | ')). Rebuild vicity-gate and report vicity.log again."
    }
    [IO.File]::WriteAllLines((Join-Path $runDir 'report.txt'), [string[]]@($text))
    $text | Out-Host
} catch {
    $msg = $_.Exception.Message
    Write-Host "gate: $msg"
    [IO.File]::WriteAllText((Join-Path $runDir 'report.txt'), "ERROR  $msg`r`n")
    [IO.File]::WriteAllText((Join-Path $runDir 'summary.json'), ([ordered]@{ schema = 'vicity-gate-summary/1'; verdict = 'ERROR'; reasons = @($msg) } | ConvertTo-Json -Depth 4))
    $code = 3
} finally {
    $code = Complete-GateRun $code
}
Write-Host "gate: $runDir"
exit $code
