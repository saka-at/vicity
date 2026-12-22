# Benchmark history fixtures

Sanitized `vicity-benchmark/1` reports for the tests of `src/history.rs` and `tools/history.test.mjs`. No file here is a
raw log or report: paths, user and PC names, save fingerprints and the lab's own switches are left out, and every hash is
a placeholder. The issue #150 lab files are not in this format, so the wrapper around their numbers is made up.

| File | What is real | What is made up |
|---|---|---|
| `valid.json` | nothing | a 60 s run with one loading second, judged by `vicity-gate`'s own code (PASS, no evidence problem) |
| `rejected-low-flyover.json` | the 801 frame intervals of the Low Flyover scene of the rejected Full7 run, its figures, game settings and both reasons it was excluded | `verdict: FAIL` and the `verdict` issue: the gate's report said PASS and the separate suite check rejected the scene |
| `valid-wa01-no-samples.json` | the figures and game settings of the WA01 run (gate PASS, all seven scenes) | nothing else; its frame intervals were not among the copied files, so it has none |
| `older-summary-only.json` | average, 1% low and p99 of Low Flyover in the first Stable18 run | the folder date and `verdict: PASS`; the source has no gate verdict |
| `read.json` | | what `history.rs` gives the window for the four. A test compares them and prints the new text when they differ |
