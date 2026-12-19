import assert from "node:assert/strict";
import test from "node:test";
import {readFileSync} from "node:fs";
import {installState, refreshState, sameVersion, testedWith, upstreamOf} from "../src/modstatus.ts";

const compat = {noted: "2026-12-19", upstream: {lightbar: "1.3.0"}, tested: [], queue: []};
const answer = (versions) => ({answered: true, checked: 1000, versions});

test("upstream: PortWatch's tag when it named the card, else the noted one with its date, else unknown", () => {
  assert.deepEqual(upstreamOf("lightbar", answer({lightbar: "v1.4.0"}), compat), {version: "v1.4.0", source: "portwatch", checked: 1000});
  // A partial answer (the card left out: missing, stale or listed twice) falls back to the noted release.
  assert.deepEqual(upstreamOf("lightbar", answer({}), compat), {version: "1.3.0", source: "noted", noted: "2026-12-19"});
  // No answer (offline): never the PortWatch label.
  assert.equal(upstreamOf("lightbar", {answered: false, checked: 1, versions: {lightbar: "v9"}}, compat).source, "noted");
  assert.equal(upstreamOf("vimenu", null, compat), null);
});

test("refresh: not asked, offline or empty, partial, full", () => {
  assert.equal(refreshState(null, 10), "none");
  assert.equal(refreshState({answered: false, checked: 1, versions: {}}, 10), "offline");
  assert.equal(refreshState(answer({}), 10), "partial");
  assert.equal(refreshState(answer({a: "1"}), 10), "partial");
  assert.equal(refreshState(answer(Object.fromEntries([...Array(10).keys()].map((i) => [`m${i}`, "1"]))), 10), "full");
});

test("installed: never read, not found, version unknown, or compared with upstream", () => {
  const up = {version: "v1.3.0", source: "noted", noted: "x"};
  assert.equal(installState(undefined, up), "unread");
  assert.equal(installState({found: false, folder: "", enabled: false, version: ""}, up), "missing");
  assert.equal(installState({found: true, folder: "bin\\scripts", enabled: true, version: ""}, up), "unknown");
  assert.equal(installState({found: true, folder: "mods", enabled: true, version: "1.3.0.0"}, up), "matches");
  assert.equal(installState({found: true, folder: "mods", enabled: true, version: "1.1.0.0"}, up), "differs");
  assert.equal(installState({found: true, folder: "mods", enabled: true, version: "1.1"}, null), "known");
  assert.ok(sameVersion("v0.5.1", "0.5.1.0") && !sameVersion("0.5", "0.5.1") && !sameVersion("", ""));
});

test("tested: only a record for exactly this mod version, ViCity build and loader", () => {
  const rec = {id: "lightbar", version: "1.3.0", vicity: "2026.12.18.1", loader: "scripts", result: "works", date: "2026-12-20"};
  assert.equal(testedWith("lightbar", "v1.3.0", "2026.12.18.1", "scripts", [rec]), rec);
  assert.equal(testedWith("lightbar", "1.4.0", "2026.12.18.1", "scripts", [rec]), null, "another mod version");
  assert.equal(testedWith("lightbar", "1.3.0", "2026.12.19.1", "scripts", [rec]), null, "another ViCity build");
  assert.equal(testedWith("lightbar", "1.3.0", "2026.12.18.1", "plugins", [rec]), null, "another loader");
  assert.equal(testedWith("lightbar", "", "2026.12.18.1", "scripts", [rec]), null, "version unknown");
});

test("the bundled queue claims nothing nobody tested", () => {
  const data = JSON.parse(readFileSync(new URL("../src/compat.json", import.meta.url), "utf8"));
  assert.ok(data.queue.length > 0);
  for (const r of data.tested) assert.ok(r.id && r.version && r.vicity && r.loader && r.date && ["works", "fails"].includes(r.result));
  for (const q of data.queue) {
    assert.ok(["opt-in", "guide", "manual"].includes(q.policy), q.id);
    assert.equal(testedWith(q.id, q.version, "any build", q.loader, data.tested), null, q.id);
  }
});

test("an installed copy of unknown version is never tested, whatever upstream says", async () => {
  const { testVersion } = await import("../src/modstatus.ts");
  assert.equal(testVersion({ found: true, folder: "bin\\scripts", enabled: true, version: "" }, { version: "v1.3.0", source: "noted", noted: "2026-12-19", checked: 0 }), "");
  assert.equal(testVersion({ found: true, folder: "mods", enabled: true, version: "1.2.0" }, { version: "v1.3.0", source: "noted", noted: "2026-12-19", checked: 0 }), "1.2.0");
  assert.equal(testVersion({ found: false, folder: "", enabled: false, version: "" }, { version: "v1.3.0", source: "noted", noted: "2026-12-19", checked: 0 }), "v1.3.0");
  assert.equal(testVersion({ found: false, folder: "", enabled: false, version: "" }, null), "");
});

test("nothing is attributed to a test while the install is not read, or could not be", async () => {
  const { testVersion, testedWith } = await import("../src/modstatus.ts");
  const up = { version: "v1.3.0", source: "noted", noted: "2026-12-19", checked: 0 };
  const records = [{ id: "fp-drivecam", version: "v1.3.0", vicity: "2026.12.19.1", loader: "native", date: "2026-12-19", result: "works" }];
  assert.equal(testVersion(undefined, up), "");
  assert.equal(testedWith("fp-drivecam", testVersion(undefined, up), "2026.12.19.1", "native", records), null);
  // Read, and surely not installed: what installing gives is what a test names.
  assert.equal(testedWith("fp-drivecam", testVersion({ found: false, folder: "", enabled: false, version: "" }, up), "2026.12.19.1", "native", records)?.result, "works");
});

test("a folder that could not be read: no test attributed, and the status says it cannot read it, never not found", async () => {
  const { installKey, installState, testKey, testVersion, testedWith } = await import("../src/modstatus.ts");
  const up = { version: "v1.3.0", source: "noted", noted: "2026-12-19", checked: 0 };
  const records = [{ id: "fp-drivecam", version: "v1.3.0", vicity: "2026.12.19.1", loader: "native", date: "2026-12-19", result: "works" }];
  const locked = { found: false, folder: "mods", enabled: false, version: "", error: "The process cannot access the file because it is being used by another process. (os error 32)" };
  const state = installState(locked, up);
  assert.equal(state, "unreadable");
  assert.equal(testVersion(locked, up), "");
  const rec = testedWith("fp-drivecam", testVersion(locked, up), "2026.12.19.1", "native", records);
  assert.equal(rec, null, "the synthetic upstream test is not attributed");
  for (const failed of [false, true]) {
    assert.equal(installKey(state, failed), "ui.discover.cannot_read");
    assert.equal(testKey(state, failed, rec), "ui.discover.cannot_read");
    assert.notEqual(installKey(state, failed), "ui.discover.not_found");
  }
  // The text names the folder and the error, in every language.
  for (const code of ["en", "de", "es", "fr", "ja", "ko", "pt", "ru", "tr", "zh-Hans", "zh-Hant"]) {
    const text = JSON.parse(readFileSync(new URL(`../src/locales/${code}.json`, import.meta.url), "utf8"))["ui.discover.cannot_read"];
    assert.ok(text?.includes("{folder}") && text.includes("{error}"), code);
  }
  // A card found or surely missing is unchanged (the field is left out then).
  assert.equal(installState({ found: false, folder: "", enabled: false, version: "" }, up), "missing");
  assert.equal(installKey("missing", false), "ui.discover.not_found");
  assert.equal(testKey("unread", true, null), "ui.discover.read_failed");
  assert.equal(testKey("missing", false, records[0]), "ui.discover.tested_works");
});
