# Offline benchmark suites

## Diagnostic Full7 v2 (Step A)

**Diagnostic only, validated=false, tested 0 of 7.** Six fixed camera
scenes and one camera flight. No real drives and no boat.

Six timed launches started with the same r10 build on one RX 9070 XT
on one day. Two were set aside, one for frames up to 1.25 s and one
for a gate rejection due to outside CPU. In the remaining four launches,
median FPS was 46.7 for metro, 35.8 for mixer, 47.2 underwater,
45.6 indoors and 36.9 for low-flyover. Across these five scenes the FPS
range was 0.3-1.9% of each median and p99 range was about 0.95-3.7%.
Wet-street lost rain in all six. One yard window originally failed
duration. The extra wet visit makes metro the third rain request
instead of the second. Keep metro results from different orders separate.

Use the [revision 13 definition](../gate/scenarios/suite-v2/routes.json) with
the matching [gate scenario](../gate/scenarios/suite-v2/full7.scenario).
Each argument is one intact seven-segment run directory. Keep the original
summary, log, perf.csv, background-cpu.json, cards and frames.
Run the gate definition check with the private lane, then rehearse once
with the scenario name changed to s93-v2-full7-dry. Inspect all pictures
and releases before the timed runs with the original name. Use the same
native 1440p Ultra RT lane, generation off, captures on, overlay off.
In a small set of launches the first rain request lost rain after
43-50 s. The dry spell varied in length and included brief flickers.
The cause is unknown. An unscored wet-street visit waits up to 120 s
for ten seconds of positive readings, a zero and ten seconds of rain
again. Wet-street and metro each need a fresh ten seconds of rain
within 60 s of their own request and positive rain throughout the
scored window. A timeout withholds the scene for weather. Check
`rainTrace` for transitions, the positive lead and both marker times
relative to the first request. Rain is never forced.

From the staged tools run

```text
vicity-gate suite check routes.json RUN_A --json check.json
vicity-gate suite compare routes.json RUN_A RUN_B --json pair.json
vicity-gate compare RUN_A/summary.json RUN_B/summary.json --json pooled.json
```

The first two commands always exit 2 for this unvalidated schema.
`vicity-diagnostic-result/2` reports tested 0, usable diagnostics out
of seven, paired B minus A and individual reasons. No winner.
Read the diagnostic table only after checking lab exit and restoration.
The optional third command also exits 2 for Full7. A matching pair keeps
`comparable=true` and its diagnostic figures, with `refused=true` and no
winner. Failed scenes prevent even that pooled comparison. Standalone
compare cannot verify external images or the checkpoint cards.
For ordinary admitted runs, exit 0 still allows a statistical no-verdict
result, for example when there are too few pairs.

The diagnostic reader requires the exact definition digest, normalized
scenario input, native 1440p audit, consistent lane, observer and builds,
ordinary comparison admission and reconstruction from the log and CSV.
It checks each gate-pinned card and both PNG digests. The gate checks
the sampled properties and picture association. Checkpoint receipt times
must land inside kept intervals with the same half-open boundary rule as
v1. Require 29,998 <= marker duration < 30,500 ms. The gate times 30 s
on a monotonic clock. Each wall-clock marker can be off by about 1 ms,
which accounts for the 2 ms allowance. Require at least
27 s of exact presents and no excluded rows. Never count an early row.

Keep both picture requests at +10 and +20 s. Their frames can add
about 3-5 ms apiece and set a calm scene's `max_ms`. The companion
`max_ms_excluding_picture_frames` omits both requested frames and every
automatic picture at a power-of-two frame number. Frame N maps to
zero-based interval N-2 in the complete
process-order presents_us stream (the first present starts the clock).
All other figures include capture. Neither maximum establishes a winner.

Read the reasons on each failed scene. No figures for either side of
that pair. The strict row proof is rebuilt per segment with all original
perf rows and shared clocks. Bad properties, guard timing, checkpoint
or picture faults, interval mismatch, incomplete presents, early rows
and stalls over 1,500 ms withhold the affected scene. A stall or row
evidence fault marks the other windows as single-launch diagnostics
(`single_launch_only=true`). Keep them out of spreads and pairs.
A gate rejection excludes all seven, including for outside CPU over 12%
for three continuous seconds. Bad provenance, missing segments, broken
clocks, incomplete logs and failed Present results also block all seven.
Standalone compare retains whole-run admission. Use the original r10
definition for replay. Only a duration-only card within the new tolerance
can be reconsidered. Never mix revisions or substitute a new definition.
See the [gate notes](../gate/README.md#full7-v2-issue-93-step-a-revision-13).

This AMD-only diagnostic trusts the producer and has no independent
clock correlation, input acknowledgements, mode-change coverage,
triangle proof or vehicle routes. It cannot be promoted by flipping
validated. The strict v1 contract below remains separate.

## Strict v1

No routes have been validated. [Smoke3](tests/fixtures/smoke3-v1.json) and
[Full7](tests/fixtures/full7-v1.json) contain invented coordinates, hashes,
workload minima and tolerances for tests only. A definition with
`"validated": false` always produces diagnostic numbers only. The flag is
an assertion by the owner after scouting **every** route on the Windows rig.
It cannot be inferred from a successful capture. Anyone can edit this flag
today. Before any route ships, the crate must pin owner-approved definitions
by content and check those pins before accepting a validation claim.

```text
vicity-gate suite check smoke3-v1.json A --json check.json
vicity-gate suite compare smoke3-v1.json A B --json comparison.json
```

Run offline with output outside the checkout. Each set is a directory with
one folder per required scene ID, e.g. `A/city/`. Each folder contains one
single-segment gate run with `summary.json`, `vicity.log`, `perf.csv` and
the proposed `proof.json`. Use a separate set and definition per lane and
traversal. The same definition applies to both sides. Extra folders never
fill missing slots. These commands do not start a process to collect evidence.

## Definition

The existing gate JSON reader handles both files without dependencies. Use
UTF-8, unique keys, finite numbers and integral millisecond timestamps.
The fixtures show all required fields. The top-level `schema` is
`vicity-suite/1`. The `suite` selects fixed ordered IDs and kinds.

| Suite | Scenes in definition order |
| --- | --- |
| `smoke3-v1` | `house` residential on-foot reference, `city` dense midday drive, `streaming` high-speed outdoor drive |
| `full7-v1` | Smoke3 then `sunset` exterior RT on foot, `wet-night` outdoor reflections on foot, `low-flyover` scripted flyover, `water` boat |

All scenes inherit `lane` (cold or warm), `traversal` (first or revisit),
`render_policy`, `render`, `output`, `preset`, `rt` (true for Full7)
and `fg` (false). Both fixtures declare native 1440p. Older definitions
must explicitly declare the policy and both sizes before use.
Pin the title, save tree and settings by SHA-256,
and each scene's scenario separately. Use the gate's normalized scenario
text (`Scenario::hashed_text`). Write UTF-8 with LF or CRLF line endings.
Remove comments from `#` onward, trim and skip empty lines, collapse
whitespace to single spaces and join with LF without a final newline.
Hash those UTF-8 bytes. Avoid bare CR line breaks because PowerShell and
Rust split them differently. The proposed driver records
`build settings_sha256=<hex>` over the effective settings, omitting
`report::PER_RUN_SETTINGS`. Use UTF-8 `key=value` lines sorted by key,
joined with LF and no final newline. The validator compares the reported
digests to the definition and checks the actual pair's settings for differences.
It trusts the producer to compute hashes and observe the run honestly.

The engine is the only configuration difference allowed between A and B.
Each side pins one `vicity_sha256` from its summaries across all scenes.
Omit this field from the shared definition. Use one adapter name and one
launcher hash throughout both sets. A conflict makes the whole suite
diagnostic. Equal build hashes indicate an A/A repeat. Each pair needs
distinct segment start times, including repeats.

Each scene pins weather, minute of day (0–1439), indoors, camera, start
and end XYZ in metres, initial heading in degrees and ordered checkpoint
IDs. The same Euclidean position tolerance applies to start, checkpoints
and end. For moving routes keep it below the smallest gap between any two
pinned points and keep distance tolerance below the total distance.
Stationary on-foot references may reuse a point. Use nonnegative tolerances
and a heading tolerance below 180 degrees. Heading wraps at 360°. Distance is cumulative along the path.
Require a nondecreasing distance within tolerance at each checkpoint and
the end. Checkpoint times increase strictly within disjoint inclusive windows from
the segment start. The observed duration must reach the requested duration
(5–3600 s), with less than 500 ms overrun. Require at least `min_scored_ms`
of kept presents, `min_draws` per frame in each kept CSV row and
a proof-reported `streamed_triangles` of at least `min_streamed_triangles`.
The producer must sum triangles over kept rows. The validator checks only
the reported total and does not reconstruct it from the optional RT audit.

### Scored checkpoint coverage

Keep each entire inclusive window within
`1000 <= from_ms <= to_ms <= duration_ms - 1500`. For a 10 s route the
first permitted time is 1000 ms and the last is 8500 ms. The parser
rejects windows beyond those limits because the CSV clock can be out
of phase with the markers. Ordinary admission allows the first row to
start up to 1000 ms late and the last row to end strictly less than
1500 ms (`perf::STALL_MS`) early. These bounds ensure that every allowed
sample has a row in an admitted run. That row can still be excluded.

Each observed `checkpoints[].at_ms` must also fall in a kept row of that
run's only `board.eligibility.segments[].intervals` array. The checker
uses the same segment-relative clock for both. A row `[start, end, true]`
covers `start <= at_ms < end`. The row starting at a shared boundary owns
the sample. A false keep flag or missing row invalidates that
checkpoint, even if both arms omit the same work and meet the time minimum.
An exclusion elsewhere still has to pass ordinary admission and matching.
CSV drops invalidate the run independently of the keep flag.

Step B must map observed sample times to the marker clock. The diagnostic
trace's script ticks and log receipt times alone cannot establish that
mapping. Withhold proof if timing uncertainty could change row membership.
This check covers only the observed instant at row precision. A sample
in the last millisecond before an exclusion can pass. The route owner
still needs to specify required bands or minimum retained times around
critical checkpoints and a terminal band ending at the marker (#130).
The timing windows above describe when a checkpoint may be reached. They
impose no minimum workload. A crossing row ending after the marker is
outside the board. Its extent cannot locate a hitch relative to the marker.

### Render policy and observed sizes

The definition requires `render_policy` and two exact `widthxheight` strings
(positive decimal u32 dimensions without signs or leading zeros).

| `render_policy` | Example `render` | Example `output` | Required settings |
| --- | --- | --- | --- |
| `native` | `2560x1440` | `2560x1440` | Identical sizes, `VICITY_UPSCALER=off`, `game.scaling_mode=1/1` |
| `upscaled` | `2560x1440` | `3840x2160` | Active `VICITY_UPSCALER` of `fsr`, `dlss` or `xess` |

Each scene's proof must match the declared `render` and `output` separately.
An aligned FSR input such as `1920x1088` must be pinned exactly. Equal-size
FSR still requires `upscaled`. Missing or malformed observations fail.
Step B must observe the actual scene input and the Present back buffer
respectively, covering all kept work including any pre-marker portion
of the first row. Check the initial and final modes
and track changes between them, including changes with the same viewport.
Emit each value only for a single verified size throughout. Omit it on a
mode change, missing coverage or unknown size. Either omission fails.

Both policies require the exact `settings.gate.audited_scene` string
`<render> to <output>`, `VICITY_RESOLUTION` equal to `output` and
`game.frame_generation=off`. The audit uses the configured display mode
and cannot supply the proof's `output`. The checker trusts the producer's
observations and cannot detect an unreported mode switch.

## Evidence contract and gaps

For a flyover require exactly one gate message for that segment with
`route started` and `camera: the route's`. The gate rounds the delay after
segment start to tenths of a second. A positive delay contradicts the
required pre-start readiness under this conservative rule. A zero delay
still needs independent readiness evidence. Other kinds reject route starts.

An invented example of `A/city/proof.json` for the Smoke3 fixture follows.
No current gate emits this sidecar. A producer must observe these values
independently of the definition. Omit unknown observations to force a
diagnostic result. Readiness is relative to the gate play clock and must
precede both the start marker and any earlier kept presents. An input
sequence consists of unique IDs tied to the scenario steps in order.
The final `neutral` acknowledges **all** button releases and stick and
trigger resets. A partial write or acknowledgement cannot claim that ID.

```json
{
  "_comment": "Invented contract example only",
  "schema": "vicity-scene-proof/1", "suite": "smoke3-v1",
  "lane": "warm", "traversal": "first", "id": "city", "kind": "drive",
  "start_unix_ms": 1900000020000, "duration_ms": 10000,
  "world_ready_ms": 2000, "camera_ready_ms": 7000, "route_ready_ms": 9900,
  "camera": "third-person", "fallback": false,
  "weather": "CLEAR", "minute_of_day": 720, "indoors": false,
  "start": [0, 1, 0], "heading_deg": 0,
  "checkpoints": [
    {"id": "early", "at_ms": 2000, "position": [30, 1, 0], "distance_m": 30},
    {"id": "late", "at_ms": 8000, "position": [120, 1, 0], "distance_m": 120}
  ],
  "end": [150, 1, 0], "end_distance_m": 150,
  "render": "2560x1440", "output": "2560x1440",
  "fg": false, "rt": true, "preset": "Ultra",
  "streamed_triangles": 120,
  "requested": ["accelerate-1", "neutral"],
  "written": ["accelerate-1", "neutral"],
  "consumed": ["accelerate-1", "neutral"],
  "manual_held": false, "manual_input": false, "menu_after_control": false,
  "terminal_ok": true
}
```

| Evidence | Available today | Missing or required for strict use |
| --- | --- | --- |
| Suite, scene ID and kind, lane, traversal | Summary scenario and segment names, gate markers | Versioned suite ID, observed kind, cache state and visit tag. Match the ID to the only segment. A scripted flight cannot stand in for driving. |
| Build, title, launcher, scenario, save, settings | Gate build lines in `identity.build` with `vicity_sha256`, `title_sha256`, `launcher_sha256`, `input=scenario:<hash>`, `save`. Summary `settings` and `adapter.name` | Effective `settings_sha256` in the build lines. Require real hashes, adapter name and matched settings. |
| Start, duration and readiness | `segments[].start/end/world_step`, `board.eligibility.segments[].origin_ms/duration_ms`, play clock, gate-lines world confirmation and delayed route acknowledgement | Independent world, camera and route readiness times. Bind proof to segment start in Unix ms and observed route duration. |
| Camera and environment | Scenario directives, world-step status, optional clock-held and route camera messages in gate-lines and VISE log | Observed camera throughout, explicit no-fallback result, weather, local time and interior state. A successful native call alone cannot verify them. |
| Geometry and progress | Requested teleport and flight points in scenario text | Observed XYZ and heading at start, ordered IDs with elapsed ms, XYZ and cumulative metres, actual end XYZ and distance. |
| Render and quality | Requested settings and six-target audit via `-VerifyRender` in log and `settings.gate.audited_scene` | Require the audit plus observed `render` and `output` as above, active RT and preset, runtime FG-off confirmation. |
| Workload | CSV `draws`, `dropped`, board exclusions and kept time. Optional activity check exports `rt-stream.csv` with frame, segment and triangle counts | Streamed triangles aligned to kept rows. The optional RT audit alone does not prove complete coverage. |
| Replay and resets | Scenario requests, `pad step not written` failures in gate-lines, some input log lines (summary retains at most 16) | Complete ordered requested, written and consumed IDs including neutral reset acknowledgements. |
| Interference | Pad changes in `input-recorded.txt`, reconstructed entry holds in `input-recorded-segments.txt`, `person_input` and report note when detected | Positive observation of no held/manual input across devices and no menu input after world control. Silence is insufficient. V1 conservatively rejects any recorded human pad use. |
| Exact pacing | CSV `unix_ms`, `presents_us`, frame lines, `board.figures`, `board.interior` and `board.eligibility` v2 | Rebuild legacy summaries from complete logs. Require `present_results` equal to `strict log with Present prefixes and interior rows`, `play_start` matching the gameplay clock and exact `scored_us` for every segment. See below. |
| Completion | Reporter verdict, stop and exit lines, launcher rejection and restore fields when wrapped | `terminal_ok` after verified exit and restoration (#97). A reporter PASS can precede cleanup. This proposed field must come from the finalizer. |

## Results

The validator reads the saved summary through the regular comparison selector
(including the Standard pass for Benchmark wrappers). It also rebuilds the
board from the log and exact CSV presents, checking the recorded identity,
settings, timing and board against that reconstruction. The ordinary admission
checks and [matching rules](../gate/README.md#matching-the-scored-seconds)
apply, with no overrides or allowed setting changes. Stalls remain notes.
No scoring is possible with today's logs alone.

Exit 0 means complete, 2 incomplete and 1 invalid command, definition or
output error. Human output and optional `vicity-suite-result/1` JSON include
every required scene, reasons, notes, tested and required counts. The
header and JSON always carry the definition's `render_policy`, `render`
and `output`. A complete result applies only to that policy. For the
1440p milestone (#92/#135), consumers must require a complete `native`
result with both sizes `2560x1440`. Reject absent policy and all
`upscaled` results even when the sizes match. The suite command does
not certify the milestone. That also requires approved routes, verified
quality settings, independent driver FG checks and real Windows coverage.

The header and JSON also report `validated`, `definition_sha256` over the exact
definition file bytes (including whitespace and any BOM), the shared hashes,
each scene's scenario hash, adapter name, launcher hash and each side's
engine hash. Unavailable or conflicting pins appear as unavailable (JSON
`null`). A compared scene counts only when both sides and their pairing
pass. Diagnostic numbers, when reconstructible, never count.

For admitted pairs, list worse observations before better ones. Lower
average FPS or higher p99 ms, >50 or >100 ms frames per minute, or maximum
ms is worse. For p99, `board.rs` sorts frame times from fastest to slowest
and takes zero-based index `floor(n * 0.99)`, capped at the last index.
With 100 frames this is the longest frame.

### Log coverage and segment boundaries

A complete log needs an INFO host device selection with adapter, vendor
and VRAM strictly before play, a complete INFO host frame or recognized
title ending strictly after the last measured stretch, and a gate INFO exit
with eight hex digits at or after that engine evidence. An optional exit
description must match the code. A diagnostic PASS alone does not qualify.

Scan raw and colour-stripped lines for `Present did not plainly succeed`
anywhere, even without a timestamp. Reject truncated host WARN messages
that are prefixes of the swap-chain Present warning, even at end of file.
Other complete swap-chain messages need no final newline.
The engine logs each code only once,
after the call. A warning at any time disqualifies the run. Only numeric
ANSI SGR colours are stripped. Require a valid UTC timestamp, level, target
and message on nonempty lines. Malformed lines, suspect warning fragments,
non-finite numbers and replacement characters invalidate coverage. The one
exception after a verified exit is an isolated ASCII word of one to ten
letters, one space and one replacement character. That line is too short
to contain a marker or warning and never supplies evidence. The other is
the shader translator's note on a program whose structure walks became host
ray queries, which a cold shader cache prints with no time: `RT-HOST`, 16
lowercase hex digits, `: `, a decimal count without leading zeros,
` sites as host ray queries, ` and `in place of the walks`, optionally
followed by ` (with candidate bodies; counted)`, the whole line and ending
in LF. Its other notes (a program translated with its walks) carry free text
and stay malformed, as does any cut, damaged or joined copy.

A known limit: a host warning cut inside the log with the next timestamped
line joined to it, and no damaged byte, is read as one line whose message
is no prefix of the warning and holds none of the fragments checked, so it
is not refused. Bytes would have to be lost inside the file with writing
going on after them; a cut at the end of the file is refused.

For each segment (or gameplay after the skip), take rows ending from one
second after the start through the end, inclusive. Reject a candidate
starting before the exact start or extending past the end. Reject total
present time over the segment duration. Require the existing continuity,
draw, drop and stall checks even on the first and last candidates.
`board.figures`, the interval map and `scored_us` preserve this full
measurement and its usual draw exclusions for diagnostics and suite checks.

Standalone `compare` screens only interior rows. The CSV
clock is truncated to milliseconds after the presenting thread cuts a row.
Discard the first and last candidate of **each** stretch in every run,
before applying the draw filter. The first guard begins at a recorded
stamp at or after the marker. Its cut follows that stamp, so the next
row starts inside. The last guard puts the preceding cut at least one
row before the end stamp. Require at least one kept interior row per
stretch. Neither guard's presents, whole-gameplay medians nor segment
frame-line medians can vote.

Check the full interval maps before trimming. Apply the following rule
separately to each stretch across **all** runs, regardless of pairing.
Number interior candidates from 1, including excluded rows. Let m be the
smallest interior count in that stretch.

- Equal counts use positions 1 through m.
- Counts m and m + 1 use positions 2 through m in every run. This drops
  both possible extra edges of the longer interior and the first position
  of the shorter one. For example, 59 and 60 candidates leave 57 and 58
  interiors, then 56 common positions before draw exclusions.
- A larger difference fails interval alignment.

Apply the original keep flags at the selected positions. Alignment
requires the flags to match. Never replace an exclusion with another
row. An empty retained stretch prevents a verdict.

The choice depends only on counts and ordinal positions. Swapping A and B
or changing the frame times of either extra edge cannot select different
rows. This matches row counts, without claiming identical wall-clock coverage.

When all counts match, use the original `board.interior` headlines. For a
mixed batch, `board.eligibility.segments[].interior_us` records each kept
interior row as space-separated integer microseconds and each exclusion as
`null`. Check row durations and reproduce the full interior frame count,
duration and headlines before scoring. Pool all retained frames per run.
Round FPS (frame count times one million divided by total microseconds)
and p99 ms (zero-based sorted index `floor(99 * frames / 100)`) to the
nearest hundredth, ties up, with integer arithmetic. Only for such a
mixed batch does the comparison JSON have `common_rows`, the kept count per
stretch, and `verdict.source` `common interior rows` (otherwise
`board.interior`). Regenerate older summaries
from complete logs and CSVs to establish the stricter warning check.

### Standalone comparison

Require one valid 64-digit engine SHA-256 per run, compared without regard
to hex case. Check every within-side pair and a consistent set of A/B
differences even under `--other-pc`. A path cannot mask conflicting
non-path values. A/A measures noise. Require unique, non-overlapping play
clocks and 3 to 32 pairs. Use `--min-pairs` for a higher minimum, including
6 for the phone route. The summaries carry no scenario minimum.

Pairing. The files are given as `a1 b1 a2 b2 ...`: A is every file at an
odd place, B every file at an even place. The runs, ordered by their play
clock starts (`gameplay.start`), must form consecutive blocks of two runs,
each block holding one A and one B. Pair k is block k, and its `d` is B
minus A of that block, whatever order the files were given in. So
`A B A B ...`, the lab's balanced `A B B A A B B A ...` and `B A A B ...`
qualify; `A A B B ...`, `A A A B B B` or any block holding two runs of one
side do not (`no verdict: the runs are not interleaved in time`). The output
lists the pairs as blocks (`pairs (blocks of two in play clock order): 1 a1
b1, 2 b2 a2, ...`, each block's runs in play order). Runs that form no blocks
are paired as given, for the numbers only.

Read each play start at UTC microsecond precision, converted to this PC's
local day or the specified `--utc-offset`. A run crossing midnight counts
on its start day. Unknown local offsets prevent a verdict. Different
start days require `--allow-multi-day`.

For interior average FPS and p99 frame ms, quantise each input to
hundredths before subtracting. Withhold a verdict outside the arithmetic
range of 10,000,000 fps or 10,000,000 ms per input. For each figure
report paired `n`, mean difference, sample standard deviation (divisor `n - 1`),
`SE = sd / sqrt(n)` and `t = mean / SE` when defined. A figure qualifies
only if the sample deviation exceeds one hundredth and absolute t exceeds
the two-sided 95% Student cutoff at `n - 1` degrees of freedom. Round the
cutoff up to six decimal places and retain any stricter historical cutoff.
The comparison uses squared integer sums, independently of display rounding.

Both figures must favor the same side (higher FPS, lower p99). Only the
joint screen can name a side. Otherwise read `no verdict` and the reason.
JSON `verdict.rule` records the files, pairing, days and zone. The lab
applies its own predeclared rule for merge decisions.

`suite compare` takes a single pair per scene: an observation. It names no
winner and uses no significance threshold. Repeats are needed to
distinguish a difference from run-to-run spread. There is no cross-scene
aggregate or ranking.
