# The gate

Set `$installPath` to the install folder. One command runs the game through a scenario with nobody at the PC, stops it, and says whether the run was good:
PASS, FAIL or ERROR, with the numbers, as text and as JSON.

```powershell
tools\gate\gate.ps1 -Install $installPath -Scenario spin
tools\gate\gate.ps1 -Install $installPath -Scenario spin -DryRun   # what it would do; starts nothing
```

The gate skips intro videos for a run by default. To test startup videos, use
`-Set @{ Intro = 'Play' }`. This leaves the installed preference alone.

Use `-Scenario sunny` for one 60-second coastal daylight comparison. It requires the
`progress-70` save preset and the VISE mod menu, like the city scenario. The gate
sets the time to 16:00 with EXTRASUNNY weather. Confirm the world step in the log
and check the saved picture before comparing shadows. The first five seconds have
no stick input. The teleport fixes the player heading, but the camera can start
facing a different street. Compare the draw counts as well as FPS, repeat the
pair in reverse order and check the framing before comparing individual pixels.
Keep the save, settings, cache state and capture policy consistent between builds.
Finish builds and background work before scoring.

### Measuring native Ultra and shader preparation

For a native check, set `Profile=Ultra`, `DetailPreset=Ultra`, `Resolution=1080p`,
`Upscaler=Off`, `UpscaleQuality=Native`, `FrameGen=Off`, `FrameRate=Uncapped`
and `Compile=Complete`. In `-More`, pass `VICITY_RENDER_AUDIT='1'`. Check the
six-target scene line in `vicity.log` for a 1920×1080 viewport, depth and colour
targets, 1920×1080 output and `host_upscaler=false`. A 1080p output alone
cannot establish the internal resolution. The input-locked compilation menu
limits itself to 60 FPS after the first 240 frames. Exclude it and loading
from comparisons, and confirm the player's frame interval resumes.

Use a separate diagnostic run with `VICITY_CARD_TIMES='1'` and, for individual
passes, `VICITY_CARD_TIMES_ALL='1'`. The two queues can overlap. Compare their
busy times, waits and pass timings separately. The record-read sleep counts
cover actual sleeps, and `thread_us` sums wall time across threads. Late graphics
first uses identify the key, base, programs and wait, so they can be matched to
the route and to the next start. A preloaded disk blob may still need a driver
call. Graphics readiness counts first requests from startup, while the pipeline
wait summaries cover all threads over each reporting interval.

When comparing `VICITY_MESH_COUNTS=exact` with the default, log the first load
separately. Mesh shaders and dependent pipelines can still require compilation.
Check the translation hit and miss counts in `perf.csv`, then compare warm runs
with GPU timestamp collection off. Keep the same cache and application settings
for both sides of each pair.

### Optional checks for matched runs

```powershell
$test = @{
    Install = $installPath
    Scenario = 'sunny'
    VerifyRender = 'Native1080'
    MaxBackgroundCpuPercent = 10
    Set = @{
        Profile = 'Ultra'
        DetailPreset = 'Ultra'
        Resolution = '1080p'
        Upscaler = 'Off'
        UpscaleQuality = 'Native'
        FrameGen = 'Off'
        FrameRate = 'Uncapped'
        Compile = 'Complete'
    }
}
& .\tools\gate\gate.ps1 @test -DryRun
```

Remove `-DryRun` to run the test. Both checks default to off and can be used
independently. Keep them the same on both builds in a comparison.

- `-VerifyRender` enables the scene audit for this run. It checks the recorded
  launcher settings for uncapped rendering with frame generation off and
  verifies the viewport, colour target, depth target, output and upscaler on
  six-target draws. Missing or conflicting evidence invalidates the run.
  `Native1080` requires native 1920x1080. `Fsr1440` expects 75% scaling to
  2560x1440 and allows the title's aligned 1920x1088 input as well as
  1920x1080. `Fsr4K` expects 2560x1440 to 3840x2160. The comparison checks the
  actual input dimensions too. Choose the matching launcher settings yourself.
- `-MaxBackgroundCpuPercent 10` is an example threshold. The gate checks
  for common build and copy processes before launch, then samples CPU usage
  outside the engine about once a second during measured segments. Three
  consecutive seconds above the limit in a segment invalidate the run.
  The percentage is across the machine's logical processors. Missing counters
  or multiple Windows processor groups also invalidate the measurement.
  Inspect `background-cpu.json` in the run directory to tune the limit.
  This check leaves other processes alone. Pause GPU work and disk transfers
  separately, as they can distort timing even at low CPU usage.

The updated reporter keeps statistics for a rejected capture and excludes it
from comparisons by default. Rebuild any pinned `-Reporter` binary before
using these checks. For logs with every present interval, `board.figures.within_60hz_pct`
shows the percentage at or below 16.667 ms. Compare its change in percentage
points alongside the 1% lows, p99 and average FPS. Estimated logs omit this
figure from comparisons. Run the standalone checks with
`powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\gate\checks.test.ps1` and reporter tests
with `cargo test --locked --manifest-path tools/vicity-gate/Cargo.toml`.

There are two parts:

- `tools\gate\gate.ps1` drives a run: it puts the scenario's save in, starts the game through the install's own
  `vicity.ps1 -NoGui`, presses through the menus, runs the scenario's segments, stops the game and puts the install
  back as it was.
- `tools\vicity-gate` (Rust, no dependencies, its own workspace) reads the run's log and judges it
  (`vicity-gate report`), and compares runs of two builds (`vicity-gate compare`). `gate.ps1` builds it before each run.

The engine is not changed: the driver reads the layer's log as it grows and plays the pad through
`VICITY_INPUT_LIVE`, so a build of upstream's can be measured the same way.

## Full7 v2, issue 93 Step A, revision 13

**AMD RX 9070 XT, diagnostic only, validated=false.** One process on the
progress-70 bench. Six fixed cameras and one camera flight. There are
no real drives and no boat. Step B needs
recorded input or verified vehicle tasks. No second straight, rainy path
has been scouted end to end. No result here qualifies a merge.

Six timed launches started with the same r10 build on one RX 9070 XT
on one day. Two were set aside, one for frames up to 1.25 s and one
for a gate rejection due to outside CPU. In the remaining four launches,
median FPS was 46.7 for metro, 35.8 for mixer, 47.2 underwater,
45.6 indoors and 36.9 for low-flyover. Across these five scenes the FPS
range was 0.3-1.9% of each median and p99 range was about 0.95-3.7%.
Wet-street lost rain in all six. One yard window originally failed
duration. The extra wet visit makes metro the third rain request
instead of the second. Keep metro results from different orders separate.

The camera survey recorded the placement seeds, headings, lens poses,
clock, weather and pictures below. The flight uses the surveyed endpoints
and speed in [the scenario](scenarios/suite-v2/full7.scenario).
All use CREATE_CAMERA_WITH_PARAMS, pitch -8, roll 0 and FOV 60 degrees.

| Segment | r9 visit and teleport seed XYZ | Time, weather, settle | Rendered XYZ and yaw | Workload and r9 evidence |
|---|---|---|---|---|
| yard | yard / yard2, -1118 791 6 | 12:00 CLEAR 30 s | -1118 791 6.412, 90 | Exterior shadows and ground detail. Repeated framing. |
| wet-street | wet-short, -1108 820 6 | 23:00 RAIN 20 s | -1108 820 5.823, 180 | Wet pavement and lamps. Positive 0.451 to 0.608. |
| metro | metro-negative, -488 1252 6.5 | 23:00 RAIN 30 s | -487.923 1251.923 6.358, 90 | Worksite geometry and night lighting. Exterior, loaded, 0.368 to 0.407 rain. |
| mixer | mixer, -1102.213 789.837 5.5 | 12:00 CLEAR 10 s | -1102.213 789.837 8.824, 180 | Dense street and foreground truck. On-vehicle throughout. |
| underwater | water-surface, 0 790 7 | 12:00 CLEAR 10 s | 1.041 790 -1.841, 270 | Submerged view with fish. In water, swimmer bobs independently. |
| interior | interior-spawn, 2004.827 1593.852 25.718 | 12:00 CLEAR 10 s | 2004.827 1593.852 27.218, 25.49 | Room lighting, art and windows. Loaded interior 126465. |
| low-flyover | flight, -1100 700 48 toward -1100 900 48 | 12:00 CLEAR 10 s | -1100 Y 49.5, 0 | Moving geometry and streaming. Flight PASS at 4 m/s, Y 713.859 / 753.555 / 793.550 / 834.290 at start / +10 / +20 / end. |

Use the private lane described below with the staged reporter. Check
`suite.ps1 Check -Scene full7`. Pass `scenarios/suite-v2/full7.scenario`
directly through the batch runner, native1440, generation off, **shot**
(clean capture, overlay off). A copy with just the name changed to
`s93-v2-full7-dry` is the unscored rehearsal, intentionally FAIL/2.
Both use native 2560x1440 input and output, Ultra, RT on, uncapped,
complete compilation and the same CPU, pad and render checks. Both
include capture overhead. Use the same cache path and starting bytes.

After yard, visit wet-street once **unscored** through normal release.
The gate then repeats it with a fresh nonce and scores the second visit.
Expect eight releases, seven marker pairs and fourteen requested pictures.
In ten launches on one AMD card, rain fell to zero 43-50 s after the
first rain request. Some readings briefly rose above zero again for
up to 3.8 seconds. Sustained rain returned around 62-63 s in seven
launches at the next location and around 86 s in one repeat at the same
location. The other two surveys left the location before recovery.
The cause is unknown. A fixed 60 s warm-up left six dry samples at the
start of the next wet-street window in one rehearsal.

Wait up to 120 s from the first request for ten seconds of positive
readings, then a zero, then ten more seconds of positive readings.
This skips startup zeros and short flickers. Never force rain. After
normal release, wet-street and then metro each require a fresh ten
seconds of rain while meeting the minimum settle in the table.
Allow up to 60 s from each new request to meet both conditions. A zero,
unknown reading or sample gap over 500 ms resets the positive run.
Check again after the three-second guard. A timeout or failed guard
marks that scene unscored for weather before its marker. Keep its
marker pair and captures for diagnosis so later scenes can still run.
Metro needs evidence of recovery in the process even if wet-street
failed. Every sample in a scored rain window must still be positive.

Inspect `s93.log` and `rainTrace` on both rain cards. The wet-street
card also records the warm-up. Each transition has its receipt UTC,
local weather age and estimated milliseconds since the first request.
The gate estimates request UTC from the first view receipt minus its
weather age. Marker times use that first request as zero. These estimates
include log delivery error. The wait uses sampled script time.

The guard follows motion readiness by 3 s. Each 30 s window retains
the r9 observer at 10 Hz of script time. Four records per sample,
up to eight lines per tick. The two unused gameplay angle/FOV calls
are omitted (fields read ?). The normal ped path reads 27 natives
per sample plus the three camera setters each tick and a position
write each flight tick. Total observer cost and script/UTC skew are
unmeasured. Use like-for-like
repeats only. No claims of continuous observation between samples.

Keep both picture requests at +10 and +20 s. Their frames can add
about 3-5 ms apiece and set a calm scene's `max_ms`. The companion
`max_ms_excluding_picture_frames` omits both requested frames and every
automatic picture at a power-of-two frame number. Frame N maps to
zero-based interval N-2 in the complete
process-order presents_us stream (the first present starts the clock).
All other figures include capture. Neither maximum establishes a winner.

At every sampled instant require the declared camera at trace precision,
enabled and rendering with the same handle, no idle or gameplay view,
exact paused clock, frozen weather endpoints CLEAR 3476688673 or RAIN
794157758, loaded ped, expected interior/water/on-vehicle flags (zero
except as tabulated). Use the actual lens position even where the ped
is above water. Track the flight within 5 m and 40 +/-2 m per 10 s.
Require dry CLEAR and positive RAIN throughout the window. No forcing.
Wet-short was the shortest passing r9 settle. Wet at 30 s lost rain
near weather age 44.48 s for unknown reasons. Keep rainCut, weather
age, wetness, placement and camera ticks and all samples for diagnosis.

Require four timely sample pins, gaps and lateness at most 500 ms,
and two distinct unambiguous nonblank pictures under the r9 rule below.
The gate saves one hashed card per scene after shutdown. Scene issues
stay local. Trace loss, failed teardown and other run-wide failures
still stop admission. Check the batch runner and restoration separately.
The normal whole-run board includes **all** markers, even on a failed
card. Use [suite check and suite compare](../vicity-gate/SUITES.md)
for the eligible per-scene numbers. Run `full7.ps1 -Run <run> -Out <new-folder>`
offline to export the +10 s contact sheet with FPS bars and scenes.csv.
A FAILED row has blank figures. Read its reason and check.json before
using the other scenes. Dry rows are always unscored. The gate times
30 s on a monotonic clock. Each wall-clock marker can be off by about
1 ms, so the accepted window allows 2 ms shortfall and less than 500 ms
overrun. No early perf row is allowed. A stale receipt, late guard or
bad checkpoint excludes that scene. A stall or row evidence fault leaves
the other scenes as single-launch diagnostics only. Never include these
in a pair or spread. A missing release, unsafe shared evidence or any
gate rejection, including outside CPU, excludes the entire launch.
Outside CPU still means over 12% for three continuous seconds. During
a burst the first hot sample starts process tracking. Subsequent hot
samples include the top five accessible process deltas in background-cpu.json.
The gate host counts as outside. The engine includes the in-process script.

Captures have the performance overlay off. Game prompts can still appear,
including the dive prompt in r9. The exporter keeps the entire frame.

## Legacy v1 single-scene drafts and scouting for issue 93

**Diagnostic only / validated=false / tested 0 of N.** This is the RX 9070 XT
lab workflow. No scoring, proof generation or route approval. The shipped
drafts deliberately fail Plan. Use a private staged copy, one designated
operator, the initialized independent progress-70 bench, and only the designated
batch runner after the lab's normal preflight, ownership smoke and STOP checks.
Keep the gate folder beside its matching prebuilt vicity-gate.exe. Use unique
job and row names with simple absolute paths without spaces. Keep every failure.

### Local suite lane

Copy `suite-lane.example.json` to `suite-lane.local.json` beside the staged
`gate.ps1`. Edit this private UTF-8 JSON file before any scout or Plan.
Windows PowerShell 5.1 `Out-File` defaults to UTF-16, which the gate refuses.
Use `Set-Content -Encoding ascii` for ASCII-only paths or save as UTF-8.
The gate, Plan and Collect all read that file automatically. Keep it and
both builds unchanged until collection. No runner or shell changes are needed.
`-Lane` still labels the warm or cold cache.

* Set `install` to the absolute bench folder. The scenario's `save` must
  name `preset` under its `saves\presets` directory (folder or zip).
* `more` lists every effective runner switch as an uppercase key and exact
  string value except `VICITY_SHADER_REPLACE`. Include all five defaults
  shown first in the example and any row overrides. Keep render audit on.
  Use nonempty printable ASCII without spaces, quotes, semicolons or pipes.
  Plan writes the switches into each row, encoding commas as semicolons.
* `replacement_rule` is `beside-exe`. Field six must point to `shader-replace`
  beside that row's `-Exe`. Both builds need the same `replacement_sha256`.
  Include every regular file, even hidden and nested files. Empty trees and
  links are refused. Sort relative paths by case-sensitive ordinal UTF-16
  order using `/` separators. For each, concatenate the path, `|` and
  lowercase hex SHA-256 of the file bytes. Join with LF, no trailing LF.
  Hash the UTF-8 bytes without BOM using SHA-256. The example digest covers
  `Z` containing ASCII `abc` and empty `vignette/a`.

Compute the digest offline for each build using absolute paths. If Plan
refuses a digest mismatch, its message includes `got <digest>`.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -Command ". '<STAGE>\gate\suite.ps1'; Get-SuiteReplacementHash '<absolute build folder>\shader-replace'"
```

Plan checks both trees. The gate checks the current row's tree before
launch. Plan records the SHA-256 of the exact lane file bytes (including
any BOM) and the tree digest. Collect requires both in every run's build
identity and checks the actual replacement path in `settings.txt` against the
row. Suite summary settings use `gate.replacement_sha256` for comparison
across distinct build folders. Keep both trees unchanged throughout the run.
A temporary edit after the prelaunch check can escape detection if reverted
before Collect.

### Timing and observation limits

* Do not compare suite numbers with ordinary gate runs. The observer runs
  during timing. A callback runs every tick, flight updates every tick, and
  the full getters and trace logging run about every 0.1 s. Shorter changes
  can go unseen. The observer's cost is unknown.
* The gate uses receipt times. It guards for 3 s after motion readiness and
  rejects a start 0.5 s or more late. During guard and timing, a sample older
  than 0.6 s aborts the run. Buffered VISE logs can cause false rejections.
  A `bin\*.log` vanishing or rotating before the gate pins the answering
  log rejects the run. Check receipt gaps against `tick_ms` in s93.log.
* The segment must span 30,000 through 30,499 ms. The script releases at
  36 s on its own clock after motion readiness. Early release fails. After
  the end marker the gate drains for at least 0.5 s and waits at most 10 s
  for release. This allows roughly 7 s of extra lag beyond the expected
  3 s to release. It does not establish that the clocks agree.
* Checkpoints use the first sample received 0 to 500 ms after each target.
  Several samples can share a receipt timestamp. The actual sample may
  precede the target by a polling or flush interval.
  At 30 m/s that can mean 15 m of travel against a 5 m flight radius.
  Choose a flyover speed so 0.5 s times speed stays well under the checkpoint
  radius. Sampling can cause a miss. Keep the rejection and inspect the trace.
* The engine logs each non-plain Present result code only once per process.
  Even a boot warning can hide a repeat. Any `Present did not plainly succeed`
  through the exact end marker disqualifies the route. Later warnings do
  not affect this scene.
* Plan refuses either engine executable without the literal ASCII text `Present did not plainly succeed`.

### Revision 9 lab probe (AMD, unscored)

Launch 1 uses the nine visits below in one process. Verify the staged
manifest and the coordinator's private lane before creating the job.
The stage ships without that file. Check the SHA-256 of
`gate\suite-lane.local.json` against the digest supplied separately
by the operator. Use the matching staged
reporter. Generate the survey offline with the Scout command below.
Replace the paths and lane switches in this capture row with the
approved reference, exact lane, disposable seed and new job path.

~~~text
survey01-example|<LAB>\A\vicity-engine.exe|native1440|off|VICITY_SHADER_OPT=1011967,VICITY_ALIAS_SHARE=0|<LAB>\A\shader-replace|<LAB>\survey01\survey.scenario|<LAB>\seeded|shot
~~~

Use fresh batch names and row labels every time. A batch runner may skip
an existing row log and can still exit zero. Require a matching
`done <label> exit=...` in the new batch log and inspect the row verdict.

Pass the following to the batch runner for this and all subsequent jobs.

```powershell
-RunnerArgs "-Gate <STAGE>\gate\gate.ps1 -Reporter <STAGE>\vicity-gate.exe"
```

Start the lab report with at most 40 lines. Give build, adapter, labels,
verdict and restoration, each A/B result, counts and worst delays, camera
attempts and holds, repeated pose differences, IDs, rain changes, candidate
controls, flight decision and evidence location. Put per-sample data after it.

**Gate A** must pass before flight. Keep both rows unscored.

* Require only scout/visual rejection (exit 2), engine exit 0, clean Present,
  CPU, quality, pad and ownership checks, bench restored and lock released.
  No failure, skip, stale trace, sequence gap or drop. Require nine complete
  nonces and releases, 30,000 through 30,499 ms per segment, gaps and pin
  lags at most 500 ms, and 36 distinct nonblank pictures under the rule below.
* Inspect every camera trial and teardown. Diagnostic attempts may fail to
  render. Every acquired camera must be released. Require successful render
  off, deactivation, destruction, exists=0, cleanup paused=frozen=0 and
  restored gameplay or idle view. Check pictures and the next visit too.
  All nine final params holds must pass the camera checks below.
* Require first placement at yard, wet and yard2. Check actor heading
  90/180/90, loaded exterior, dry footing off vehicles, ground within 2 m,
  XY error <= 1 m and absolute Z error <= 2 m from the seed. Compare both
  yards and all three wet visits, including identical framing in the pictures.
* Require exact clock, pause and freeze, expected weather identity and
  CLEAR rain zero throughout. Run Getters and inspect both weather rows.

**Gate B** blocks only the affected scene. Record each result.

* Require positive rain throughout each wet window and separately at metro.
  Tabulate the last positive and first zero, elapsed weather and camera
  times, actor and camera XYZ, orientation, FOV, gameplay and idle flags,
  wetness and interior. Compare matched ages across visits and pictures.
  The rainCut card field pairs the last positive and first zero since
  settle when that transition occurs. Its actor array is XYZ and yaw.
  Its camera array is XYZ, yaw, pitch, roll and FOV. No forced precipitation.
  A rain failure alone clears weatherConfirmed while the separate Gate A
  weatherIdentityConfirmed can still pass.
* Confirm loaded interior-spawn with one positive ID throughout and an
  indoor picture. Confirm mixer oncar=1 and water-surface water=1 at all
  pins against pictures and exterior yard controls. Leave approvals unset.

**Launch 2** only after Gate A. Copy low-flyover.scenario changing only
name to s93-scout-flight. One capture row with the same checks for one
visit and four pictures. Require noon CLEAR, yaw 0, pitch -8, FOV 60,
x=-1100 and z=48 within 1 m, northward y increments of 40 +/-2 m per
10 s and visible clearance. Record loaded state. Stop after this row.
No replay, task, third launch, approval or timed run.

One synthetic sample follows.

```text
S93 run=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa seq=165 tick_ms=15089 event=sample x=-1102.213 y=789.837 z=5.900 yaw=0.00 speed=0.00 hour=12 minute=0 actor=ped driver=0 model=0x6B13B6B43F959856
```

Outside ProvenOnly, each sample has camera, view and surface records
with the same tick. The camera record gives the attempt, final rendered
XYZ and roll, handle enabled state, gameplay and cinematic idle rendering
flags and separate gameplay yaw, pitch and FOV. `view` reports final
rendered yaw, pitch and FOV in degrees, rendering state, requested weather
name, previous and next IDs, freeze, rain, puddles, clock pause and script
milliseconds since the weather request (age_ms). s=1 begins at settle.
Require readable equal unsigned endpoints, constant from settle through
the end pin, frozen=1, identical across visits for a name and distinct
between names within that launch. Even for a single name require the
recorded read-back ID (CLEAR 3476688673, RAIN 794157758, AMD r8b
survey on 2026-12-18). Unknown names fail identity. Recheck on host or
title changes. The request uses vise.joaat. Its input
hash need not be the observed ID. Every window sample including all four
pins needs rain > 0 for RAIN and rain = 0 for CLEAR. No puddle threshold.

The surface record includes actor identity, ped interior ID (zero is
the exterior candidate), water and standing-on-vehicle flags, boat/car
classification, estimated ground Z (actor Z minus height above ground),
snap, collision, optional accelerator, and camera handle.
IS_INTERIOR_SCENE was unavailable on every r8 visit and has been dropped. Check the returned seat and driver -1 identity.
Speed is vector magnitude in presumed m/s. Exact units, flags, VISE revision
and observer cost need a rig check. Optional calls are protected individually.
A failed call emits `event=probe NAME=unavailable ok=0` once per name
(per attempt for camera commands), including a
failure after a successful read. Repeated fields use `?` or `unknown` for
unavailable or inapplicable values. A signed hash or negative FOV is unusable.
Scouts retain missing XYZ. Timed runs reject it as `missing position`.
An incomplete record fails as `truncated trace`.
Only the tick callback writes logs. The FIFO emits at most eight lines
per tick (including streaming and cleanup), each at most 256 ASCII bytes.
Loading and UI callbacks emit none. `tick_ms` is capture time even when
delivery waits. A host drop reports `script log budget exceeded by host`
separately from a sequence gap.

The first settle actor XYZ plus (0,0,1.5) m fixes the standing origin.
Compare view_ready cx/cy/cz with actual final camera coordinates on every
window sample (0.01 m per axis). Flight moves the offset with the ped
(1 m allowance). Use the point heading, pitch -8 and FOV 60 degrees in
scouts. Timed definitions supply their own view. Vehicle replay only
observes the gameplay view. Require applied=1, one positive handle,
enabled=1 and active=1 (IS_CAM_RENDERING), roll within 0.01 degree,
circular yaw and pitch errors <= 2 degrees and FOV error <= 1 degree.
Standing XYZ, roll, yaw, pitch and FOV must hold at printed precision
on every sample and match at corresponding repeat pins. Review both
cameraConfirmed and weatherConfirmed and all card issues.

**Camera experiment**. The first point and each exact repeat in
`-CameraProbe` run these leads within settle. Observe gameplay for 3 s.
For r8, create DEFAULT_ANIMATED_CAMERA (0x397ED48C), wait 2 s, aim,
wait 2 s, then switch rendering on. Each render trial lasts 3 s followed
by off, deactivate, destroy and a 1 s gap. Activated adds SET_CAM_ACTIVE
before render. Scripted changes the type to DEFAULT_SCRIPTED_CAMERA
(0x019286A9). Eased uses CREATE_CAMERA_WITH_PARAMS and 250 ms easing.
The final params attempt uses that constructor and immediate rendering
on every visit, including flight. No automatic fallback. Inspect the
object's own transform, final view and gameplay independently.
The immediate switch arguments are on, no ease, zero ms, force relative
if paused, no blend-out structure, options zero. Reapply coordinates,
rotation (radians, order 2) and FOV (degrees) each tick until teardown.
Names are checked with vise.native.resolve. A resolution or a successful
void call cannot establish an effect.

Sources for the layouts and attempts are the
[VISE SDK](https://github.com/letilav0/VISE/blob/v0.3.1/sdk/include/vise_game.hpp),
[Luau freecam](https://github.com/letilav0/VISE/blob/v0.3.1/scripts/examples/freecam.luau),
[trainer](https://github.com/letilav0/VISE/blob/v0.3.1/plugins/vise-menu/src/trainer.cpp)
and [profile](https://github.com/letilav0/VISE/blob/v0.3.1/profiles/natives.1.0.2.1.json).
Installed behavior needs AMD verification. In r8 the handle existed as
a numeric return, IS_CAM_RENDERING was false throughout, SET_CAM_FOV and
DESTROY_CAM reported no failure and their effects were unproven.

### Survey and moving scouts

Make an ASCII CSV from known candidates. Use 1 to 20 unique lowercase labels
(letters, digits and hyphens, at most 32 characters). Use these documented candidates for launch 1.

```csv
x,y,z,heading,time,weather,label,settle
-1118,791,6,90,12:00,CLEAR,yard,30
-1108,820,6,180,23:00,RAIN,wet,30
-1118,791,6,90,12:00,CLEAR,yard2,30
-1108,820,6,180,23:00,RAIN,wet-short,20
-488,1252,6.5,90,23:00,RAIN,metro-negative,30
-1108,820,6,180,23:00,RAIN,wet-long,40
-1102.213,789.837,5.5,180,12:00,CLEAR,mixer,10
0,790,7,270,12:00,CLEAR,water-surface,10
2004.827,1593.852,25.718,25.49,12:00,CLEAR,interior-spawn,10
```

```powershell
& "$gate\suite.ps1" Scout -CameraProbe -Lab $lab -Points "$lab\points.csv" -Job "$lab\survey01"
& "$gate\suite.ps1" Check -Scene house
```

Use simple absolute paths inside the existing workspace selected by `-Lab`
(default current directory). Supply a regular CSV and a new job folder with
an existing parent. Traversal, links, wildcards and device names are refused.
Scout writes only `survey01\survey.scenario`. Use that path in field seven
of the capture row above. One process visits the points in order, one script
reload per point after release, 3 s guard and a 30 s segment each.
CameraProbe requires the extra settle column (10 to 120 seconds, at least
30 on the first point and its repeats). For rain beyond 30 seconds it
delays camera start by the excess. This shifts wet-long creation 10 s
relative to the weather request compared with wet and wet-short. Without
CameraProbe omit the settle column. Ordinary surveys settle for 10 s
(30 for rain/thunder).

Leave unknown Z empty or use `?` to seed the search at zero. A placement
scout or survey can try three heights, with a new streaming request each
time (up to 20 s each) and a second after each placement. It estimates
ground from the observed actor Z and height, then retries one metre above
that estimate when needed. Without a usable height it keeps the original
seed and reports `ground=unavailable`. An unknown snap return alone never
causes a retry. A load timeout never changes the seed. Inspect `groundProbes` and `placement`. The final `dz` stays
relative to the original seed. Missing readings, large offsets, water and
vehicles still get pictures. A load timeout can leave the actor over empty
space. Never treat a placement attempt as evidence of collision. After an
observed hazard or unresolved load the survey attempts to return the ped
to the previous position on release. Roofs and changing traffic remain risks.

Cards keep named failures in `unavailable`. Surface classification uses
observed water, on-vehicle, collision and image evidence. `in water`
means the in-water flag was true. `blank or unstreamed` includes a possible
gradient. Missing evidence and unconfirmed default readings stay `unknown`.
Even `ok` is a surface screen only. Inspect the camera, issues and every
burst. Keep unvisited cards. Never use a survey for timing.

For the r4 placement path use `Scout -ProvenOnly` with explicit heights.
The generated name `s93-scout-proven-survey` selects it under the batch
runner. For a single placement use `s93-scout-proven` or for the two-place
probe use `s93-scout-proven-probe`. The gate also accepts `-ProvenOnly`
on placement scouts. This uses the r4 sample, `d` and `camera=unknown`
records, without camera changes, extra getters, ground retries or tasks.
It cannot select a flight, vehicle replay or timed route.

For a single location or a flight, copy its scenario, change only `name` to
`s93-scout-<local-id>` and use the same batch runner. Use the checked-in
low-flyover corridor to record the first moving pins. Each scout produces
`s93-<segment>.json` in the run folder with the nonce, requests, receipt
times, issues and four sampled pins when available. Inspect the complete
trace too. Pictures are requested at marker +5/+10/+15/+20 s in **visual jobs only**.
Use the UTC `segment <id> starts`, `suite picture <id> offset_s=... utc=...`
and `segment <id> ends` lines. The offline shots reader needs a separate diagnostic
mode accepting only the intentional scout/visual rejection and clean restore.
Require exactly one non-power-of-two frame by creation UTC in
[request, request + 2 s) and strictly before segment end. The engine's
capture::wanted automatically saves powers of two. Keep all candidates,
delays and automatic flags on the card. An automatic frame alone cannot
prove request delivery. Reject missing, competing or reused frames,
overlapping requests and blank or smooth images. Check all four pictures.

Scout and picture jobs deliberately receive a measurement rejection even when
successful (expected gate FAIL, exit 2). Investigate every other error. Check
is offline, tests only the named definition and lane, and ignores the suite
master switch. Plan and actual non-scout runs require both confirmations.
Use `powershell -NoProfile -ExecutionPolicy Bypass -File` with suite.ps1 for
a single-line refusal and exit 1. Refusals throw inside a caller script so a
wrapper cannot silently return success unless it explicitly handles the error.

### Freeze the data

Use the same files for Smoke3 (house, city, streaming) and Full7 (those
three followed by sunset, wet-night, low-flyover, water). Keep the common header
and one 30 s world segment. Replace every angle-bracket line with scouted
coordinates or ordinary timed pad lines. Remove unused trial lines. Verify even
the sunset seed. Feet stay still. Teleport the occupied cars to the road,
and only the pedestrian to the dock. Start each pad replay with nonzero
right trigger at zero. Use exactly two flight points, at least 38 seconds
apart at the chosen speed, with room for observed motion, a 3 s guard, the
segment and release. No lap. Keep pictures separate with Plan -Shot.

Edit `scenarios\suite-v1\routes.json` locally. Keep version, order, kind,
guard_ms=3000 and validated=false. Set boot_presses to the scouted maximum
(1..40 A presses at 3 s intervals, stopping at play detection). Set
getters_confirmed=true on each verified scene and finally the suite only after
checking camera, weather, exterior, clock, geometry, class and seat on the rig.
To extract getter evidence from a kept run without changing the manifest:

```powershell
& "$gate\suite.ps1" Getters -FromTrace $runFolder
```

The command prints the launch weather name to observed ID table from
settle through release, including conflicts. It also lists distinct sampled values (including preparation) from
`s93.log`. For an incomplete visit it also reads matching lines from
`s93-source.log` if present. Only complete continuous visits with a stable
reading from motion readiness to release supply control candidates.
For rain the sign must hold throughout, even if the positive amount varies.
`both=True` means zero and positive readings on separate visits. Angles,
hashes and other fields without binary controls show `n/a`. Inspect the
reported nonces, cards and pictures before copying the final JSON member
into the private manifest. A spawn reading cannot fill a control.
The r8b Getters candidate for surface.interior is two-sided (yard 0,
interior-spawn 126465). Verify complete post-placement visits and
independent pictures before recording in the private manifest.
For each of `interior`, `water` and `oncar`, replace both nulls with objects
containing `run` (the 32-character lowercase hex visit nonce) and `value`
(the observed integer). Require a zero from the dry outdoor yard and a
positive from a different visit to an independently verified interior,
water-surface swim or vehicle roof, respectively. Interior needs a positive
ID, both flags need 1. Retain the traces and pictures and clear evidence
when the host changes. The gate checks the recorded values and distinct
visits. Only the lab can verify their provenance. Until then `verified=0`
is expected, and Check, Plan, timed routes and Collect remain blocked.
The record never certifies a route.

* `pins` is four numerical [x,y,z] arrays for the observed actor at the marker,
  10 s, 20 s and end. Use actual vehicle centres for car and boat. Tighten
  `radius_m` within the limits of 1 m on foot and 5 m to the declared cap
  for motion. Moving pins must all be more than two radii apart.
* `heading_deg` is initial actor yaw. `headings_deg` gives all four actor
  headings, starting with that value. `camera` is [initial yaw,pitch,FOV]
  in degrees. Vehicle yaw follows the actor with the same initial offset.
  Allow 5 degrees actor heading, 2 circular camera yaw, 2 pitch and 1 FOV
  at marker, 10 s, 20 s and end. `minute_of_day`
  must match the scenario. Keep any blend, interior, missing or wrong read
  out of comparisons.
* `setup` is an ordered array of strings `seconds pad-step` relative to settled
  door/dock or pedestrian placement, e.g. `"0 press Y 150"` only if confirmed.
  Finish alignment and release setup inputs before timing. Use [] if unneeded
  on foot. Both drives need `door` = [x,y,z,yaw_degrees]. Drives and boat
  need a boarding task or recorded sequence, `seat` = -1 and `model` as the exact
  trace string (`0x` followed by 16 uppercase hex digits, e.g.
  `"0x6B13B6B43F959856"` is the observed pedestrian model).
  Leave irrelevant fields null.
* `scenario_sha256` is SHA-256 over UTF-8 normalized scenario lines joined by
  LF without final LF. From the staged gate directory, obtain it after edits
  with `. .\suite.ps1` then `(Read-Scenario "$PWD\scenarios\suite-v1\city.scenario").Sha`
  for each ID. Preserve the frozen directory through collection.

### Vehicle discovery and replay

Use the isolated progress-70 bench only. Require a reproducible empty parked
car or moored boat within 8 m. With a confirmed model, seat and door/dock,
set the local scene's `vehicle_confirmed=true`. Set `task` to [destination X,
Y,Z,speed in m/s], remove **all** timed pad lines and set setup to [] to
try a nearby model lookup, driver warp and one straight drive task at the
end of the script guard. Verify the class, operator and movement separately.
There is no verified spawn lifecycle. Boat task handling is unproven.
A car is placed at the road start after boarding. The boat stays afloat
at the dock. Never substitute a ped or flight for either.

If the task fails, set task to null and record each real route separately.
Use two 30 s foreground manual scouts per vehicle on the bench. In the first,
start on foot at the door/dock, board at the segment marker and let the
vehicle rest. Take the boarding lines from `input-recorded-segments.txt`
into setup, trimming idle time and releasing controls. In the second, replay
setup with `name s93-scout-replay-<id>`, the actual segment ID and no timed
pad steps, then drive by hand for the full marked 30 s. Save the original
two recordings privately. Copy the second segment's timed steps into
`<id>.scenario`, starting with positive right trigger at zero. Verify with a
fresh unattended replay scout. A reproducible start remains essential.
Set `control_hash` to the lab-confirmed decimal u32 accelerator control for
group 0. Until mapped, rt stays ? and Plan blocks pad drives. Collect requires
a positive title control read in the first second and a zero after the end.
Parsing, sampled response and actual motion are distinct. Per-command HLE
delivery, boot presses, automatic releases and full neutral remain unproved.

### Plan and Collect

Run these offline in Windows PowerShell 5.1. Supply actual SHA-256 strings
for the staged save tree (gate build save), declared seed and reporter
(stage.txt). Plan records the seed declaration only. The operator owns
cache preparation and provenance. A cold label alone proves nothing.

```powershell
$gate = '<STAGE>\gate'
$lab = '<LAB>'
$job = "$lab\full01"
& "$gate\suite.ps1" Plan -Job $job -Size Full7 -Lane warm -Pairs 1 `
  -A "$lab\A\vicity-engine.exe" -B "$lab\B\vicity-engine.exe" -Cache "$lab\seeded" `
  -SeedSha $seedSha -SaveSha $saveSha -ReporterSha $reporterSha
# Only the designated lab thread runs the batch runner with the printed
# -JobFile and -RunnerArgs. Wait for shutdown and restoration.
& "$gate\suite.ps1" Collect -Job $job -Lab $lab
```

With the example lane and job name `full01`, Plan's first row is

```text
full01-warm-first-1-A-house|<LAB>\A\vicity-engine.exe|native1440|off|VICITY_RENDER_AUDIT=1,VICITY_SUBRENDER_WORKERS=5,VICITY_ANISOTROPY=16,VICITY_THEME_ACCENT=#FF802B,VICITY_THEME_BG=#101013,VICITY_SHADER_OPT=1011967,VICITY_ALIAS_SHARE=0|<LAB>\A\shader-replace|<ROUTES>\house.scenario|<LAB>\seeded
```

Use -Repeat with identical hashes for A/A. Plan writes plan.json and
full01.txt in the new job directory. Each row is a fresh first visit.
Use independent job directories for different lanes. Collect expects one
completed batch per plan. Supply -Lab for the folder containing logs.
If the runner prepends a label prefix, pass it to Collect with -LabelPrefix
(including the separator). The default is empty. Use -GateRoot for an
offline copy with matching runner paths. Collect preserves
run files and batch logs under `<job>\<lane>\first\<pair>\<side>\<id>` and
raw compare text/JSON beside the side directories as
`<id>.diagnostic-only.txt` and `<id>.diagnostic-only.json`. Keep originals.
Collect once to a fresh archive. Results in results.jsonl give each pair's
A, B and B-A in average FPS, p99 ms, >50/min, >100/min, max ms order.
Each row carries the diagnostic status and tested count. Empty arrays mean
unavailable. B-A requires all five numeric values on both sides in addition
to route observation and admission. Exit 2 means incomplete, 1 invalid plan or
tool failure. No winner or cross-scene score.

`gate_admitted` requires the ordinary comparison and clean terminal and
provenance checks. `route_observed` covers the available actor trace,
checkpoints, timing, input writes and activity screen. Log timestamps are
receipt times. `view_ready` acknowledges preparation only.
Player control, per-step consumption, complete stream coverage
and continuous quality remain unknown. The stream estimate sums only logged
events inside kept intervals. Review pictures, traffic, speed, streaming,
environment, camera, boat wake and setup manually before using diagnostics.
A clean row cannot approve a route or support a performance merge decision.

## What a run needs

- An install whose `vicity.ps1` is this tree's `release\vicity.ps1` (it has the hook gate runs use,
  `VICITY_GATE_SETTINGS`), started once so that `vicity.ini` names the game folder.
- No game running. Nobody touching a controller. Mouse and keyboard are free: see "Working while it runs".
- `cargo`, the first time (to build `tools\vicity-gate`), or `-Reporter <vicity-gate.exe>`.

## What a run leaves alone

The run's settings are the install's `vicity.ini` with the run's own on top, given to the launcher in a file for
this start only: `vicity.ini` is not written. A copy of the player's save is set aside and checked before the run
changes anything (`data\<title>\saves.gate-keep`), and put back over the run's save after it. With `-Exe`, the
install's `bin\vicity-engine.exe` is kept the same way (`vicity-engine.exe.gate-keep`). The game's settings file is copied and
restored. The launcher's rolling save backup is skipped for gate runs.

An interruption can leave the benchmark save, settings and build in place. Avoid playing until recovery
finishes. The next run checks for writers before trying recovery. It preserves a changed save as
`saves.gate-left-<time>`, changed settings beside their originals and one build per incident as
`<exe>.gate-left-<time>`. The settings backups live in `.gate-settings-keep` under the install, independent
of the run folder.

A scenario with a `save` keeps the player's profile (the part of the save that remembers the accepted first-start
screens) and replaces the story's slots with the preset's. An install that never ran the game has no profile: the
game then opens with its warnings and boxes to tick, which the gate cannot answer. Start it by hand once.

A run with world steps turns the mod menu on, and the launcher then puts VISE's files into `bin\`; they stay
until the next start with the mod menu off.

Everything of a run goes to its own folder under `%LOCALAPPDATA%\vicity\vicity-gate` (`-Out`), never into a source tree:

| File | |
| --- | --- |
| `report.txt` | the verdict and numbers |
| `summary.json` | the same for programs (`vicity-gate-summary/1`) |
| `vicity.log` | the layer's log, then the gate's own lines |
| `settings.txt` | every setting the launcher gave the run |
| `gate-lines.txt` | the gate's lines, written as the run goes |
| `frames\` | pictures the layer saved: one right before each segment's clock starts, and the frames whose number is a power of two |
| `vise.log` | the mod menu's log, when the run had world steps |
| `perf.csv` | the layer's performance log of the run, a row a second |
| `input-recorded.txt` | what a person did on the pad during the run, as an input script |
| `input-recorded-segments.txt` | of that, the steps inside segments, as a scenario's pad steps |

The exit code is the verdict: 0 PASS, 2 FAIL, 3 ERROR (3 also when something of the install could not be put
back: the lines above it say what and where its copy is). 1: the gate itself failed.

## If the gate refuses to start

`not started: install locked or recovery incomplete` means the gate stopped before staging.
`QUARANTINE` means cleanup could not finish. Both return 3. Read the detail on the same line and
the preceding messages in `gate-lines.txt`. Paths below are relative to the affected install.
Older installs use `jaxe` in place of `vicity-engine` and `jaxe.ps1` in place of `vicity.ps1`.

If the gate was killed and the game is still running, close the game by hand or have the runner
close it before the next start. The gate will never stop a game it cannot prove it started.

| Message or detail | What to do |
| --- | --- |
| `a vicity-engine.exe runs` or `another game is running` | Close the game normally in every session, including other installs. Give a dump writer time to finish. Retry. |
| `.gate-lock` open error | Another gate may hold the install. Wait for it. Check folder permissions. The lock closes automatically. Never delete it to bypass a live gate. |
| `cannot lock image` | The gate tried for 10 seconds. Close readers of either exe and check write access. Retry. |
| `unknown child status`, `ambiguous game`, `timeout waiting for` or a job/handle error | A process could still be writing. The gate waits up to 75 seconds for remaining members including dump writers. Do the idle checks below. |
| `recorded gate still running`, `possible gate child still running`, `cannot verify process creation time` or `unexpected fence` | The previous gate or launcher may still be alive. Wait and retry. If uncertain, use Restart in Windows. |
| `invalid or legacy` fence, `cannot remove` or read error on `.gate-active` | A damaged, older or locked fence needs the idle checks below. Release file locks before retrying. |
| `install image changed` or `wrong install` | Check the title, path, junctions and build against `.gate-recovery.json`. Return to the original install before recovery. |
| `invalid journal`, `missing recovery marker`, `missing or changed recovery material` or `missing or changed backup` | Restore intact copies from the same run if available. Otherwise follow manual recovery below. |
| `THE SAVE WAS NOT PUT BACK`, `THE BUILD WAS NOT PUT BACK`, `SETTINGS NOT RESTORED`, `WORLD SCRIPT NOT REMOVED` or `install recovery incomplete` | Check the named file, locks, permissions and free space. Retry with the recovery files intact. |
| `Left non-empty settings directory in place` | Other files remain in `.gate-settings-keep`. The gate leaves them alone. This message does not fail the run and requires no action. |

**Check for writers first.** Pause scheduled runs. In PowerShell run
`Get-Process vicity-engine,jaxe -ErrorAction SilentlyContinue`. Expect no output. In Task Manager,
Details, show the Command line column and check all sessions for both names, including `write-dump`,
and for PowerShell running `gate.ps1`, `vicity.ps1` or `jaxe.ps1`. Wait for those to exit.
If you cannot verify this, restart Windows and check again before starting anything.
Hibernate preserves processes. Fast Startup may preserve the kernel even though it signs users out.
A full restart changes the System process creation time used by the fence.

**Fence only.** Retry first. With both images idle and locked, a valid `.gate-active` clears after a
new boot or once the recorded gate and possible launcher have gone. After the idle checks, if an old
or broken fence still prevents recovery, delete only `.gate-active` and retry. Leave the journal,
its `.ready` marker and the backups for the gate.

**Manual recovery for damaged records.** Keep launchers and other users out throughout. First copy
the current files and all recovery material to a separate safe folder. Use the original title ID.

1. Replace `data\<title>\saves` with a complete copy of `data\<title>\saves.gate-keep`. Move the
   current tree aside first so benchmark-only files cannot survive a merge.
2. For a build swap, copy `bin\vicity-engine.exe.gate-keep` over `bin\vicity-engine.exe`.
3. For each of `settings.ini` and `launcher-wrote.ini`, copy the original from `.gate-settings-keep`
   to `data\<title>`. Older journals point to `<run>\keep` in `Keep`. Verify hashes with `Get-FileHash`
   against the journal when intact. Remove a generated file only if you know it was originally absent.
4. Remove `bin\scripts\vicity_gate.luau`. Verify the restored save tree, executable and settings
   against the originals. If a needed copy or presence decision is missing, recover it from a known
   good backup before proceeding. Never use a `.tmp` file as an original.
5. Only after verification, remove `.gate-active`, `.gate-recovery.json`, `.gate-recovery.json.ready`,
   `.gate-recovery.json.tmp`, `.gate-settings-keep`, `data\<title>\saves.gate-keep` (also its `.tmp`
   and `.done` siblings), `bin\vicity-engine.exe.gate-keep` and its `.tmp` sibling if present.
   Keep the separate backup and any `.gate-left-*` files until satisfied.

## Working while it runs

By default a run leaves the PC to its user:

- The game takes neither mouse nor keyboard: the run sets the launcher's Controls to "Controller only" (unless
  the scenario or `-Set` sets Controls itself). The scripted pad is not affected.
- When the game's window opens it comes to the front; the gate puts the window that last had the front back in
  front, and does so again whenever the game takes the front while it starts and in the 20 seconds after its
  window opened. The game's window stays open behind it. (Clicking the game in that time gives the front back
  to the other window too.)
- A controller that is switched on still reaches the game: leave it alone.

`-Foreground` leaves the game in front and its controls as the install has them, as when played. Which of the two
a run was is recorded (`gate.window`), and `compare` refuses to compare one with the other. Work on the PC takes
CPU and GPU time from the game: for numbers to compare, leave the PC alone or expect more noise.

## Pictures

Outside suite mode the layer saves a frame as a PNG right before each segment's clock starts (`frames\`, through `VICITY_CAPTURE`),
so that a run shows where it was and in what light; the gate's line `picture asked at ... for segment ...` says
which is which (the frame saved next after that moment). A saved frame is shown without frame generation and read
back from the card, which costs that frame some time: the segment's picture is taken outside the measurement for
that reason, but the frames whose number is a power of two are saved wherever they fall. `-NoPictures` turns all
of it off; whether a run had pictures is recorded (`gate.pictures`), and `compare` refuses to compare one with the
other. Look at the pictures when a scenario is new: a teleport that the script confirms can still land inside a
building.

## By the second

The log's frame lines come every five seconds. The gate also turns on the layer's performance log
(`VICITY_PERF_LOG=1`, `logs\perf-<time>.csv`), which has a row a second with the second's rate, the times between
its presents (median, 95th and 99th percentile, the longest), the CPU the process took with its busiest threads,
and memory. The report tells them for gameplay and for each segment (`per second ...` lines, `per_second` in
`summary.json`): the 5th and 1st percentile and the lowest of the seconds' rates, the seconds with a frame over
50 and 100 ms, the busiest thread. The verdict and `compare` still stand on the frame lines.

A row is written at the first present a second or more after the last, so a freeze of ten seconds is one row and
not ten: it shows in `longest`, and counts once in the percentiles and in the seconds over 50 and 100 ms. A
segment's first second is left out, so a minute has 59 or 60 rows, and a segment of a few seconds has too few
for its percentiles to mean much.

The layer writes that log in every build from this tree on; an older build (`-Exe`) writes none and the report
leaves those lines out. `-More @{ VICITY_PERF_LOG = '0' }` turns it off. With it on, the layer samples its threads
and the memory once a second, which a game started by hand does not do; what that costs has not been measured.

`VICITY_PERF_LOG` is among the settings `compare` checks. A run from before the gate turned it on compared with one
from after differs in it as well as in what is being compared: give `--intended` both (`build,VICITY_PERF_LOG`).

## The leaderboards' figures

Benchmark leaderboards report frames, not seconds. From the performance log the report gives them too (`board`
lines, `board` in `summary.json`), defined as the benchmark the leaderboards take its numbers from (VIctory-xmem's
`bench_stats.txt`; `tools\vicity-gate\src\board.rs`):

| Figure | |
| --- | --- |
| average fps | the frames over the seconds they took |
| median fps | 1000 over the median frame time |
| 1% low, 0.1% low | 1000 over the 99th and the 99.9th percentile frame time |
| p95, p99 | the 95th and 99th percentile frame time, ms |
| longest | the longest frame, ms |
| frames over 50 / 100 ms | longer than that; also how many a minute |
| VRAM, RAM growth | the card's memory in use and the process's private memory: the mean of the last minute less the mean of the first (half the measurement each, when it is under two minutes); a reading of 0 (a query that failed) is none |
| ms per 1,000 draws | the frame time a frame per 1,000 of its draws: the time over the draws, so that a scene with more to draw is not taken for a slower build |

A frame's time is the time between two presents; a percentile is a frame's own time (nearest rank, the one at
`floor(n * q)` of the `n` times sorted). What is measured: the segments that ended (each from its second second,
as above), so the menus, the warm-up, the world steps and their settling are left out; a log without segments
measures gameplay after the skip. Inside that, a second that drew under 1000 draws a frame (`--min-draws`; menus
and loading screens draw tens) is left out, and so is the second after it, which the loading's last frame reaches
into. The report says how many seconds that left out.

The layer writes every frame's time in the performance log (`presents_us`) from this tree on. A log of an older
build has only each second's median, 95th and 99th percentile and longest: the frames are then made up from those
(each frame from the median on at the time of the known one at or below it; the frames below the median, of which
the row says nothing, at no time, and at the median for the median), the report says `estimated from the seconds'
percentiles`, and the lows are a ceiling and the counts over 50 and 100 ms a floor of the true ones. The average,
the longest frame, the memory and the frame time per draw are the same either way. `compare` compares the
figures only when every run had its frames the same way.

A performance log of a run by hand gives them alone: `vicity-gate perf <logs\perf-....csv>` takes the whole log,
`--mark 1` the rows between the first Ctrl+F3 and the second (`--json <out>` writes them as JSON).

## Recording a route

The layer writes down what a person does on the pad during a run (`VICITY_INPUT_RECORD`, set by the gate):
buttons as they go down and up, sticks and triggers as they move, each with its moment. Two uses:

- A run nobody should have touched says so when somebody did: the report has the note `a person used the pad
  during the run: N steps ..., M of them inside segments`.
- A route driven once becomes a scenario: start a run with a long segment (`-Foreground`, so that the game is in
  front as when played), drive, and take the segment's lines from `input-recorded-segments.txt` into the scenario
  as its pad steps. They are in the scenario's own form, seconds from the segment's start.

Only the pad is recorded, not mouse and keyboard, and only a person's: the gate's own presses and the scenario's
steps are not in it. Every pad of the PC counts, as the game takes them all. What is held when a segment starts
(a trigger pressed since the warm-up) is written at its second 0, and a segment the run ends in counts up to
where it ended, so a route can be driven until the game is closed.

A route played again meets other traffic and other people on the street, and the gate sends a step within about
0.15 s of its moment; it is the same input, not the same drive. A stick that does not come back to its middle
(further out than 0.15 of its way) is written as held, and the note then tells of a person where there was none.

## Scenarios

A scenario is a text file in `tools\gate\scenarios` (`-Scenario <name>`) or anywhere (`-Scenario <file>`).
`#` starts a comment.

```
name city
save progress-70            # a preset in the install's saves\presets, or a zip or folder
set FrameGen=Off            # a launcher setting (vicity.ini's name) for this run
env VICITY_PERF_LOG=1         # a switch for this run
menu press A every 3        # what gets through the menus (this is the default)
warmup 10                   # seconds in the world before the first segment

segment coast-noon 60       # a name and the seconds measured
teleport -1102.213 789.837 5.5 0    # x y z and a heading in degrees
time 12 0
weather CLEAR               # EXTRASUNNY CLEAR CLOUDS OVERCAST RAIN THUNDER FOGGY BLIZZARD
settle 10                   # seconds after the world step, before the segment's clock starts
0 stick r 0.6 0             # pad steps: seconds from the segment's start, then the step
30 stick r -0.6 0
```

A `time` or `weather` before the first segment holds for every segment that names none of its own, so that
every segment of a scenario is measured in the same light.

Pad steps are the layer's (`crates\vicity-hle\src\modules\gameinput\script.rs`): `press <button> [<ms>]`,
`down <button>`, `up <button>`, `stick <l|r> <x> <y>`, `trigger <l|r> <v>`, in small letters. The pad is put back at rest when a
segment ends. Without a `save`, the run plays the save in place (a copy is set aside first and put back after). Without a scenario, the run is one
segment of `-Seconds`.

The run goes: menus (the menu button every few seconds) until the world is drawn, which is two frame lines in a
row at 1000 draws or more; the play clock starts there. Then the warm-up, then each segment: its world step, the
settle time, the measured seconds.

### World steps

`teleport`, `time` and `weather` are made inside the game by a Luau script the gate writes for the mod menu
(VISE) to load (`bin\scripts\vicity_gate.luau`, removed after the run); a run with world steps turns the mod menu
on and multiplayer off for itself. The script answers in VISE's log and the gate waits for the answer. A step
that is not confirmed fails the run (`-AllowUnconfirmedWorld` to judge it anyway), because its numbers would be
of another place.

Seen in the game (10 December 2026, title 1.0.2.1, `city.scenario`): the script answers `done` for both steps,
and the run's pictures show the first place at noon in clear weather and the second at night. `done` itself only
means that every native the step needs was called without an error, so look at the pictures of a new scenario.
The second place of `city.scenario` turned out to be inside a building under construction: the night shows, the
rain does not. The natives' signatures are the ones VISE's own examples use for this title version.

A `time` stops the game's clock where it is set; a `weather` without a `time` stops it where it is. The layer's
weather fix lets a held weather go after two minutes of the clock running in free roam
(`apps\vicity\src\weather.rs`), so a weather held with the clock running would be gone in the third minute of a
long segment. The script says whether it saw the clock stopped (`world step confirmed: ... (clock held)`). Not seen
in the game yet: the stopping for a weather alone, and that answer.

### A route

A route is a path flown at a steady speed from the segment's start, the same in every run: where the player is
at each moment of the segment is the route's alone, not traffic's or physics'.

```
segment lap 330
route 30                    # metres a second
point -2600 -1000 45        # x y z: the first is where the world step puts the player, facing the second
point -200 -1000 45
point -200 1400 45
point -2600 1400 45         # and back to the first, round and round
```

The world step puts the player (or the vehicle the player is in) at the first point and holds it there: no
physics, no harm, no police. When the segment's clock starts, the gate writes a second script that moves the
player along the points every frame, on the script's own clock (every frame's time as it came, so a slow frame
does not hold the route back), and shows the route through a camera of its own a little above it, looking along
it. It answers `route started` once it has put the player at the start (`route started: <segment>, seen N s after
its start` in the log); no answer, or a refusal, fails the run as an unconfirmed world step. When the segment ends
the view goes back to the game's camera. The height of each point is the scenario's: put the points above the
roofs. A segment after a route needs a `teleport` or a route of its own (the route leaves the player in the air),
and a route has no `teleport` of its own. At the route's end the player can be harmed again and the police come
back (up to six stars, as VISE's own scripts set it back); the route's camera is not destroyed, only no longer shown
(a camera a route segment). Pad steps still play during a route; what they do to a held player
under the route's camera is not known.

The ordinary low flight ran in the AMD discovery survey. The natives are those the world step already uses and
those of VISE's own scripts for this title (`ENTITY::SET_ENTITY_INVINCIBLE`, `PLAYER::SET_MAX_WANTED_LEVEL`, the
`CAMERA::` ones of its `vise_helpers.luau`); if the camera cannot be made, the answer says `camera: the game's`
and the game's camera follows the player. The route starts when the mod menu has loaded its script, a moment after
the segment's clock: that moment differs from run to run (by about the gate's half-second look at the log), and
by that much where the route is at a given second of the segment. No route is in `scenarios\` yet: the points of
one have to be chosen in the game.

### One option against another in one run

Not possible with this layer: its `VICITY_*` switches are read once, when the game starts or when what they shape is
made (most are kept in a `OnceLock` or `LazyLock` at their first use; others decide how a device, a heap or a
pipeline is made), and nothing changes them while the game runs. A switch that took effect between two phases of
one run would need its every use made to read it anew, and what it made already (pipelines, heaps) made again.
Compare builds or settings in A/B pairs of runs instead (`compare`, below).

## The verdict

FAIL when the run did not reach the world (the boot timeout, counted from the game's start), did not get its seconds of play, stalled, lost the GPU device,
panicked or crashed, ran out of memory, ended by itself, exited with an error, drew nothing for longer than
`--max-gap-s`, fell under `-MinP5Fps`, or a world step was not confirmed. ERROR when the run could not be started
or judged. Otherwise PASS, with fps (median, the 5th percentile, the lowest line), frame time, draws, pacing
(the times between presents) and memory, for the whole measurement and for each segment.

The report also lists what the layer's WARN and ERROR lines say, alike ones once with their count and the time
of the first (in `summary.json`, `messages`: up to 64 kinds of each level). They do not change the verdict.

A log of a run made by hand can be judged too: `vicity-gate report <logs\run-....log.err> --allow-unrequested-exit --min-play-s 60` (without `--min-play-s` it asks for 300 seconds of play).

## Comparing two builds

Run each build several times, taking turns, so that what drifts (heat, the shader cache, background work) falls
on both. (Not seen in the game yet: `-Exe` and `compare` are tested on a made-up install and on unit tests.)

```powershell
foreach ($i in 1..3) {
    tools\gate\gate.ps1 -Install $installPath -Scenario spin -Label "a$i"
    tools\gate\gate.ps1 -Install $installPath -Scenario spin -Label "b$i" -Exe $candidateExe
}
$g = "$env:LOCALAPPDATA\vicity\vicity-gate"
tools\vicity-gate\target\release\vicity-gate.exe compare `
    (Get-Item $g\*-a1\summary.json) (Get-Item $g\*-b1\summary.json) `
    (Get-Item $g\*-a2\summary.json) (Get-Item $g\*-b2\summary.json) `
    (Get-Item $g\*-a3\summary.json) (Get-Item $g\*-b3\summary.json) --intended build
```

Give A/B pairs in alternating order. The title, launcher, scenario, save, settings and adapter
must match apart from `--intended` and the explicit machine exceptions below.

Use standalone `gate.ps1` summaries directly. For launcher runs supply the full Benchmark report.
Its preset archive hash (`identity.build.save` starting with `preset:`) identifies a detached
launcher summary, which is refused. The selected pass must be comparable with no issues, the
report must be complete and unstopped, and restoration must have succeeded. These checks also
apply with `--other-pc` and `--allow-fail`. `--force` only prints diagnostics (exit 2, no winner).
Compare JSON distinguishes `comparable` from `refused` and includes warnings and forced diagnostics.

### Matching the scored seconds

New summaries add `board.eligibility` (`vicity-eligibility/2`). The gate records ordered
segments by ID and name, their play-clock origins and durations, boundary crossings and
each row's segment-relative `[start_ms, end_ms, eligible]`. The board still selects rows
ending from start + 1 second through the end. Low draws exclude that row and the next,
including when the low row precedes the segment. The board itself is never trimmed. When
the runs of a batch differ by one candidate row in a stretch, compare scores its verdict on
the interior rows common to every run instead (see `tools/vicity-gate/SUITES.md`).

The layer samples about once a second on a timer independent of the markers. Across every
pair of runs, compare checks each segment separately.

- Durations must differ by less than 500 ms. This allows marker scheduling jitter
  with room above the largest spread observed in archived coast, phone and churn
  segments (176 ms across churn c01 at 6.072, 5.968 and 5.896 s).
- Measure the first row's start from the start marker and the last row's end from
  the end marker. Each offset must differ by less than 1000 ms. This allows a
  slightly longer segment to fit one extra trailing **kept** row. All common rows
  must match by ordinal on keep/exclude. Both edges of every exclusion must agree
  to less than 1000 ms from the start marker. Moving one exclusion one row fails.
- The sum of kept present times (`scored_us`) may differ by at most 1.998 s per
  segment, the previous two 999 ms edge allowances combined. This cap includes
  any duration difference and present timing slack. The 1.998 s cap bounds scored
  time only, with position differences limited to less than 1 s at each edge
  relative to its own marker and less than 1.5 s at the last row's end relative
  to the start marker. For earlier eligibility maps with only short rows, compare
  reserves 5 ms for rounding each board total.

Rows must span at least 998 ms and have both draw counts. Per-frame presents must
sum to the row span within 2 ms, one millisecond per timestamp edge. Frame lines
have a separate 7500 ms gap limit (1.5 five-second periods) to detect lost windows.
The reporter allows the first window to start half a second early and accounts for
millisecond rounding. Discarded CSV rows, clock discontinuities, missing or nonzero
drop counts in measured rows or frame lines, estimated timings and empty boards
block comparison. Legacy summaries without interval evidence need regeneration
from complete logs. Regeneration alone cannot certify launcher admission or cleanup.

#### Known limits

- Headline median FPS and frame ms use all gameplay frame-line windows after
  the skip, including time before and between segments. Their positions are not
  matched across runs. Only the play-length rule (within 20% of the median) guards
  against different coverage of those windows.
- Compare notes each row longer than 1500 ms that overlaps a segment, even on refusal,
  for example `note: run B (b), pair 1: stall in segment 0 (spin), row ending at unix_ms 1900000120600, 1600 ms`.
  JSON `notes` carries the same text without `note: `. The length covers the whole
  row, which can contain several frames. Kept interior rows with complete present
  evidence score in full. Low-draw exclusions still apply.
- Against a steady run, interior stalls of roughly 1.5 to 2.5 s can pass. Longer
  stalls usually cost two or more rows. Losing two rows or shifting an exclusion gives
  `different scored intervals by segment row`. A frame-line gap over 7500 ms gives
  `interval evidence failed (gap in frame lines)`. A stall across a marker gives
  `interval evidence failed (stall across segment boundary)`, including a long
  hitch at a churn teleport. The notes name both segments at a shared marker.
  Compare prints `REFUSED: these runs are not comparable` before the reasons and notes.
  Show and report the run with its notes and any refusal. Never rerun it to get
  an admitted comparison.
- Standalone admissions are unlabelled. The launcher wrapper and preset checks
  guard against accidental use of a detached pass. They cannot detect tampering.

## The launcher's Benchmark

The launcher's **Benchmark** (Home; `vicity.exe --benchmark [--yours]` without a window;
`launcher/src-tauri/src/bench.rs`) runs `scenarios/bench.scenario`, the same file, the way
`gate.ps1 -Scenario bench -Foreground -NoPictures` runs it: the same live pad file and pad steps, the same
`gate.ps1:` lines after the layer's log, judged by the same code (`vicity-gate` is a library too, `src/lib.rs`), so
that the same log gives the same numbers in both. The scenario's Standard pass pins every setting it names (1080p,
FSR Quality, FSR version Auto, uncapped, frame generation off, Anti-Lag off, borderless, ultrawide, HDR, vignette,
depth of field and first person off, the High end profile with every Detail row at the profile's, no mods, mod menu,
multiplayer or overlay, the intro skipped, controller only, smooth compiles) on the preset save `chapter-3-car-service`; a
second pass, Your settings, keeps the player's own and pins only the intro, the controller and multiplayer off. A
pass whose measurement still saw shaders being made (more than 2 s of it), or whose board measured under 90% of the
segment (the city still streaming in: a first run after the PC started or after other games often shows a thinner
city, about 1250 draws a frame against 2000 to 4500, and some 30% more fps; Standard only, as a player's own settings
may draw little in a city that has loaded), is run once more; a second such run is
marked not comparable, as is one that lost the device, crashed, or saw a person on the pad. (The gate does not run
again: a gate run whose board left a third of `spin` out is the same thinner city, not a faster build.)

The report goes to `%LOCALAPPDATA%\vicity\benchmark\<time>\report.json` (`vicity-benchmark/1`) with a short
`report.txt` beside it; the run's whole log stays in the install's `logs\benchmark-<time>-<pass>-<run>.log`, beside
the layer's `perf-*.csv`. Each pass in `report.json` holds the gate's `summary.json` of its run (`passes[].summary`),
with every folder and IP address taken out, and the user's and the PC's names taken out of its free text (log
lines, the gate's reasons and notes, what was typed: `FREE_TEXT` in `bench.rs`). The launcher's and the gate's own
words, the settings and the PC's parts are left whole, so that a user or PC called `pass`, `PC` or `AMD` changes
none of them; a name with a space in it and a folder with spaces in its names are taken out too. The save is the
saves catalogue's `chapter-3-car-service` (`tools/saves/README.md`; `scenario.save_id`, `scenario.save_sha256`): without it
the card offers its download, and `--benchmark` needs `--download-save`. A pass whose game never drew the city
(no 1000 draws a frame in 600 s) says so (`no_world`), not only that no frame was measured. `compare` takes the report as it is
and reads the summary of the Standard pass (`--pass yours` for the other):

```powershell
tools\vicity-gate\target\release\vicity-gate.exe compare <our-report.json> <report.json> --other-pc
```

`--other-pc` is for a run made elsewhere (for example a player's report): settings
that name a folder are not compared, and a different launcher or save by content (the launcher's `vicity.exe`
against `vicity.ps1`, the player's profile beside the preset's story) is a note instead of a refusal. The adapter is
not compared either. The scenario, the build, the title and every other setting still have to match (`--intended`
as usual). To judge a launcher's run again from its log: `vicity-gate report logs\benchmark-<time>-standard-1.log
--perf logs\perf-<time>.csv --min-play-s 58`.

Left out of the Benchmark: the `city` scenario. Its world steps (time, weather, teleport) are made by a script of
the mod menu, which a run turns on (VISE's files in `bin\`, `bin\scripts\vicity_gate.luau`, multiplayer off), and
city runs lose the device often on some cards. Guarded and put back, it could be done the same way; what it takes:
the mod menu's files and the world script under the Benchmark's copy (they are, as `bin\` is), a check that the
mod menu loads (`vise_core.dll`), the gate's world-step answers read from `bin\*.log`, and a device-loss pass that
is reported, not retried.

## Limits

- What the game does in a segment is what the pad does there. The save decides where the player stands and
  whether on foot or in a car; a scenario that drives needs a save that loads in a car.
- The menus are passed by pressing one button. A save prompt or a first-start screen that wants another button
  needs `menu press ...` changed, or the boot timeout ends the run and it fails as one that did not reach the world.
- The fps numbers are the layer's own frame lines, one every 5 seconds or so: a 60 second segment has about
  twelve. Use the pacing lines (99th percentile, longest) for stutter, and longer segments for small differences.
- Frame generation and a frame cap shape the numbers: for a comparison of builds, `set FrameRate=Uncapped` and
  `set FrameGen=Off` in the scenario.
