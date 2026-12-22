import test from "node:test";
import assert from "node:assert/strict";
import { delta, differences, frameAt, path, plot, rivals, step, ticks } from "../src/history.ts";
import en from "../src/locales/en.json" with { type: "json" };
// What the backend reads from the four fixture reports (src-tauri/src/history.rs checks that it still does).
import read from "../src-tauri/fixtures/bench-history/read.json" with { type: "json" };

const { runs } = read.history;
const [wa01, flyover, valid, older] = runs;
const frames = (r) => read.frames[runs.indexOf(r)];

test("the four reports: valid, rejected, and two with a summary only", () => {
  assert.deepEqual(runs.map((r) => r.state), ["summary", "rejected", "comparable", "summary"]);
  assert.deepEqual(runs.map((r) => frames(r).length), [0, 1, 1, 0]);
  assert.equal(flyover.reasons[0], "RT stream budget exceeded");
});

test("only comparable runs of the same pass and scenario are set side by side", () => {
  const twin = { ...valid, report: "20261220-010000" };
  const same = { ...twin, scenario: flyover.scenario, pass: flyover.pass };
  for (const run of runs) assert.deepEqual(rivals(run, runs), []);
  assert.deepEqual(rivals(valid, [...runs, twin]), [twin]);
  // The rejected run is offered to nobody and is offered nobody, whatever else matches.
  assert.deepEqual(rivals(flyover, [...runs, same]), []);
  assert.deepEqual(rivals(same, [...runs, same]), []);
  for (const state of ["rejected", "unverified", "summary"]) assert.deepEqual(rivals(valid, [{ ...twin, state }]), []);
  assert.deepEqual(rivals(valid, [{ ...twin, pass: "yours" }, { ...twin, scenario: "other" }]), []);
  const none = { ...valid, scenario: null };
  assert.deepEqual(rivals(none, [{ ...twin, scenario: null }]), []);
});

test("differences and deltas are of what is shown, and blank without a figure", () => {
  assert.equal(delta(32.14, 30.06), 2);
  assert.equal(delta(null, 30), null);
  assert.equal(delta(30, null), null);
  const b = { ...valid, engine: "x", driver: "y", settings: { ...valid.settings, Upscaler: "Off", Extra: "1" } };
  assert.deepEqual(differences(valid, b), ["build", "driver", "Extra", "Upscaler"]);
  assert.deepEqual(differences(valid, valid), []);
  assert.equal(older.made, null);
});

test("the Low Flyover chart has every kept frame of the report, and no other", () => {
  const p = plot(frames(flyover)[0]);
  const kept = frames(flyover)[0].rows.flatMap((r) => r.us ?? []);
  assert.equal(p.lines.length, 1);
  assert.deepEqual(p.lines[0].map((f) => Math.round(f.ms * 1000)), kept);
  assert.equal(p.max, Math.max(...kept) / 1000);
  // The first and the last row are not in the report: blank at both ends.
  assert.equal(frameAt(p, 500), null);
  assert.equal(frameAt(p, p.duration - 1), null);
});

test("a gap breaks the line and has no reading", () => {
  const s = frames(valid)[0];
  const p = plot(s);
  assert.equal(p.lines.length, 2);
  const gap = s.rows.filter((r, i) => !r.us && i && i < s.rows.length - 1);
  assert.equal(gap.length, 2);
  assert.equal(frameAt(p, gap[0].to), null);
  assert.equal(path(p, 100, 700, 200).match(/M/g).length, 2);
  // Time no row covers is a gap as well.
  const torn = plot({ name: "x", durationMs: 3000, rows: [{ from: 0, to: 1000, us: [500000, 500000] }, { from: 2000, to: 3000, us: [1000000] }] });
  assert.equal(torn.lines.length, 2);
  assert.equal(frameAt(torn, 1500), null);
  assert.match(path(torn, 1000, 300, 100), /M300\.0 0\.0h0$/);
});

test("a reading is the nearest frame's, and the keys step frame by frame", () => {
  const p = plot({ name: "x", durationMs: 100, rows: [{ from: 0, to: 60, us: [10000, 20000, 30000] }] });
  assert.deepEqual(frameAt(p, 12), { t: 10, ms: 10 });
  assert.deepEqual(frameAt(p, 21), { t: 30, ms: 20 });
  assert.equal(frameAt(p, 61), null);
  assert.deepEqual(step(p, null, 1), { t: 10, ms: 10 });
  assert.deepEqual(step(p, 10, 1), { t: 30, ms: 20 });
  assert.deepEqual(step(p, 60, 1), { t: 60, ms: 30 });
  assert.equal(step(plot({ name: "", durationMs: 1, rows: [] }), null, 1), null);
});

test("the axis starts at 0 and ends at or over the longest frame", () => {
  for (const max of [0.4, 7, 16.7, 40.97, 58.2, 99, 100, 1234]) {
    const v = ticks(max);
    assert.equal(v[0], 0);
    assert.ok(v.at(-1) >= max && v.at(-2) < max && v.length <= 6, `${max}: ${v}`);
  }
});

test("the chart says what it is and what it is not", () => {
  assert.equal(en["ui.hist.chart"], "Title frame intervals");
  assert.match(en["ui.hist.chart_note"], /not display FPS or latency/i);
});
