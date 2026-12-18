# Offline benchmark suites (v1)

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
`render` (actual input width x height), `preset`, `rt` (true for Full7)
and `fg` (false). Pin the title, save tree and settings by SHA-256,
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
  "render": "2560x1440", "fg": false, "rt": true, "preset": "Ultra",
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
| Render and quality | Requested settings including `game.frame_generation`. Optional `-VerifyRender` six-target audit in log and `settings.gate.audited_scene` | Scene-wide actual input dimensions, active RT and preset, runtime FG-off confirmation. A conflicting audit or FG setting fails. |
| Workload | CSV `draws`, `dropped`, board exclusions and kept time. Optional activity check exports `rt-stream.csv` with frame, segment and triangle counts | Streamed triangles aligned to kept rows. The optional RT audit alone does not prove complete coverage. |
| Replay and resets | Scenario requests, `pad step not written` failures in gate-lines, some input log lines (summary retains at most 16) | Complete ordered requested, written and consumed IDs including neutral reset acknowledgements. |
| Interference | Pad changes in `input-recorded.txt`, reconstructed entry holds in `input-recorded-segments.txt`, `person_input` and report note when detected | Positive observation of no held/manual input across devices and no menu input after world control. Silence is insufficient. V1 conservatively rejects any recorded human pad use. |
| Exact pacing | CSV `unix_ms`, `presents_us`, frame lines, summary `board.figures`, `board.eligibility` v2 including stalls and `scored_us` | Available with complete current logs. Legacy or estimated data cannot score. A log is complete when every byte reads as UTF-8, the engine's `host device: selected` line comes before the play clock (no Present precedes it), and an engine line after the end of scored time and the driver's `vicity-engine.exe exited with` line are present. No run scores whose log says `Present did not plainly succeed` anywhere, with a time or without (the engine says it once per result code and after the call, and the CSV rows carry no count, so no time proves the Present outside scored rows). No scored row may begin before its segment's start marker by any amount (row start to the CSV's millisecond, marker to the log's microsecond). Records without `board.eligibility.present_results` = `every line of a complete log` are legacy. |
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
header and JSON report `validated`, `definition_sha256` over the exact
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

Only the scored board can decide. The whole-gameplay medians and the
segments' frame-line medians (one frame line every 5 s, not the CSV's
seconds) include time outside the scored rows. Standalone `compare` prints
them labelled unscored and never names a winner from them.

Standalone `compare` (A/B pairs of summaries, not `suite compare`) names a
side only under this rule. The runs must be independent: each run (its
play clock start) given once, never twice on one side or on both. B must
differ from A (an A/A comparison measures the noise). There must be at least
3 + 3 runs, or `--min-pairs <n>` more (never fewer; the phone route needs
6 + 6); summaries carry no suite or scenario minimum.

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

Days. Every run must start on one calendar day in local time (this PC's
time zone, or `--utc-offset +HH:MM` / `-HH:MM`); the lab never pools runs of
different days. `--allow-multi-day` lifts this. The output prints the day or
days of the runs (`day of the runs (local time): 2026-12-18`), and runs of
several days without the flag get `no verdict: the runs are from more than
one day`.

Then, per board figure, with `d` the B - A difference of each pair and
`SE = sd(d) / sqrt(n)` (`sd` with `n - 1`), a side is named only when
`sd(d) > 0` and `|mean(d)| > t95(n - 1) * SE`. The verdict needs average
fps and p99 frame ms to name the same side. Otherwise the numbers are
printed with `no verdict: <reason>`, such as `n too small`. A refused or
undecided comparison names no side for any figure; JSON `verdict.rule`
records the pairing, the pairs' files, the days and their zone.

The verdict is a screening aid, not a merge decision: a merge decision still
needs the lab's predeclared reading rule.

`suite compare` takes a single pair per scene: an observation. It names no
winner and uses no significance threshold. Repeats are needed to
distinguish a difference from run-to-run spread. There is no cross-scene
aggregate or ranking.
