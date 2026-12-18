import test from "node:test";
import assert from "node:assert/strict";
import { noPickHeading, noPickReason, tuneRow } from "../src/tune.ts";
import en from "../src/locales/en.json" with { type: "json" };

const run = { step: 0, fps: 72, world: true, end: "completed", close: "clean", secs: 214 };
const report = {
  target: 60, steps: 6, runs: [], stopped: false, failed: null, restoreProblems: [],
  outcome: { kept: null, fps: null, reached: false, restoreFailed: false }, picks: [], file: "", save: null,
};

test("completed readings keep their bar and target label through close warnings", () => {
  for (const [close, warning] of [["clean", null], ["timedOut", "ui.tune.close_slow"], ["failed", "ui.tune.close_error"]]) {
    for (const [fps, label] of [[59, "ui.tune.run_fps"], [60, "ui.tune.run_reached"]]) {
      assert.deepEqual(tuneRow({ ...run, fps, close }, 60), { fps, label, warning });
      assert.ok(en[label] && (!warning || en[warning]));
    }
  }
});

for (const [end, world, label] of [
  ["endedEarly", true, "ui.tune.run_ended"],
  ["endedEarly", false, "ui.tune.run_no_world"],
  ["stopped", false, "ui.tune.run_stopped"],
  ["stopped", true, "ui.tune.run_stopped"],
  ["worldTimedOut", false, "ui.tune.run_loading_timeout"],
  ["samplingTimedOut", true, "ui.tune.run_measure_timeout"],
]) {
  test(`${end} (world=${world}) never shows a partial reading as a result`, () => {
    for (const fps of [null, 90]) {
      const row = tuneRow({ ...run, end, world, fps, close: "notRunning" }, 60);
      assert.deepEqual(row, { fps: null, label, warning: null });
      assert.ok(en[label]);
    }
  });
}

test("close warnings can accompany an exclusion or a completed run with too few frames", () => {
  assert.deepEqual(tuneRow({ ...run, end: "samplingTimedOut", close: "timedOut" }, 60),
    { fps: null, label: "ui.tune.run_measure_timeout", warning: "ui.tune.close_slow" });
  assert.deepEqual(tuneRow({ ...run, fps: null, close: "failed" }, 60),
    { fps: null, label: "ui.tune.run_few", warning: "ui.tune.close_error" });
});

const restore = { ...report.outcome, restoreFailed: true };
test("a stop during a launch failure comes first in both the heading and reason", () => {
  const both = { ...report, stopped: true, failed: "error" };
  assert.equal(noPickHeading(both), "ui.tune.head_stopped");
  assert.equal(noPickReason(both), "ui.tune.why_stopped");
});

test("pending cleanup takes priority over stop and launch failure without a file warning", () => {
  const pending = { ...report, stopped: true, failed: "error", outcome: restore };
  assert.equal(noPickReason(pending), "ui.tune.why_recovery");
  assert.equal(noPickReason({ ...pending, restoreProblems: ["file"] }), "ui.tune.why_restore");
});

for (const [why, fields] of [
  ["why_none", { runs: [{ ...run, end: "samplingTimedOut" }] }],
  ["why_stopped", { runs: [run], stopped: true }],
  ["why_restore", { outcome: restore, restoreProblems: ["file"], stopped: true }],
  ["why_recovery", { outcome: restore, runs: [run] }],
  ["why_failed", { runs: [run], failed: "error" }],
  ["why_few", { runs: [{ ...run, fps: null }] }],
  ["why_target", { runs: [{ ...run, fps: 49 }] }],
]) {
  test(`no recommendation: ${why}`, () => {
    const key = noPickReason({ ...report, ...fields });
    assert.equal(key, `ui.tune.${why}`);
    assert.ok(en[key]);
  });
}

test("the backend can keep step zero even below the target", () => {
  for (const fps of [49, 60]) {
    const outcome = { ...report.outcome, kept: 0, fps, reached: fps >= report.target };
    assert.equal(noPickReason({ ...report, outcome, runs: [{ ...run, fps }] }), null);
  }
});
