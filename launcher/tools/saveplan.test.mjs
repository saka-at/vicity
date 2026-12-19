import assert from "node:assert/strict";
import test from "node:test";
import {canApply, changing, modesFor, planRows} from "../src/saveplan.ts";

const slot = (s, title) => ({slot: s, index: Number(s.slice(4)), autosave: s === "SARC0015", title, percent: 10, saved: 1});
const part = (name, action, n = 1) => ({name, action, filesBefore: n, filesAfter: n, sizeBefore: 9, sizeAfter: 9});
const plan = (over = {}) => ({
  token: "t", mode: "story", origin: "manifest", checked: 5, differ: 0, from: "",
  slots: [
    {slot: "SARC0015", action: "replace", before: slot("SARC0015", "A"), after: slot("SARC0015", "B"), sizeBefore: 1, sizeAfter: 2},
    {slot: "SARC0007", action: "stays", before: slot("SARC0007", "C"), after: slot("SARC0007", "C"), sizeBefore: 1, sizeAfter: 1},
  ],
  profiles: [part("Player", "keep"), part("SettingsProfileSettings", "keep")],
  other: part("other", "none", 0), storage: part("storage", "keep"),
  choices: [], changes: 2, backup: true, warnings: [], ...over,
});

test("the preview lists every slot and both profile families, and hides parts neither side has", () => {
  const rows = planRows(plan());
  assert.deepEqual(rows.map((r) => [r.key, r.action]), [
    ["SARC0015", "replace"], ["SARC0007", "stays"],
    ["Player", "keep"], ["SettingsProfileSettings", "keep"], ["storage", "keep"],
  ]);
  // Profiles are listed even when neither side has one (the player sees that nothing of theirs is touched).
  const none = planRows(plan({profiles: [part("Player", "none", 0), part("SettingsProfileSettings", "none", 0)]}));
  assert.equal(none.filter((r) => r.part && r.key !== "storage").length, 2);
});

test("confirm applies only a plan that changes something", () => {
  assert.equal(canApply(null), false);
  assert.equal(canApply(plan({changes: 0})), false);
  assert.equal(canApply(plan()), true);
  // Nothing is ever taken away: a slot the source does not have stays.
  assert.deepEqual(["add", "replace", "stays", "same", "keep", "none"].map(changing), [true, true, false, false, false, false]);
});

test("a zip or folder defaults to story progress; own backups and installs to everything", () => {
  assert.deepEqual(modesFor("import"), ["story", "full", "slot"]);
  assert.deepEqual(modesFor("restore"), ["full", "story", "slot"]);
  assert.deepEqual(modesFor("other"), ["full", "story", "slot"]);
  assert.deepEqual(modesFor("preset"), ["full"]);
  assert.deepEqual(modesFor("undo"), ["full"]);
});

test("the second confirmation names every path, not the first twenty", async () => {
  const { ackParts } = await import("../src/saveplan.ts");
  const extra = Array.from({ length: 21 }, (_, i) => `extra/${i}`);
  const p = plan({ origin: "damaged", differ: 2, extra: 21, listBad: false, problems: ["a", "b", ...extra] });
  assert.deepEqual(ackParts(p), { listBad: false, differ: ["a", "b"], extra });
  // A list that cannot be trusted comes first, and is named apart.
  const q = plan({ origin: "damaged", differ: 0, extra: 1, listBad: true, problems: ["vicity-manifest.json", "x"] });
  assert.deepEqual(ackParts(q), { listBad: true, differ: [], extra: ["x"] });
});
