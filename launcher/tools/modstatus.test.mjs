import assert from "node:assert/strict";
import test from "node:test";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";
import ts from "typescript";
import {Inventory, installKey, installState, refreshState, sameVersion, testKey, testedWith, upstreamOf} from "../src/modstatus.ts";

// The environment a test record names besides the mod: ViCity build, game build, loader revision, platform.
const env = (vicity) => ({vicity, game: "1.0.4", loaderRev: "vise-0.8.2", platform: "windows"});
const full = {game: "1.0.4", loaderRev: "vise-0.8.2", platform: "windows"};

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

test("tested: only a record for exactly this mod version, ViCity build, game build, loader, loader revision and platform", () => {
  const rec = {id: "lightbar", version: "1.3.0", vicity: "2026.12.18.1", loader: "scripts", ...full, result: "works", date: "2026-12-20"};
  assert.equal(testedWith("lightbar", "v1.3.0", env("2026.12.18.1"), "scripts", [rec]), rec);
  assert.equal(testedWith("lightbar", "1.4.0", env("2026.12.18.1"), "scripts", [rec]), null, "another mod version");
  assert.equal(testedWith("lightbar", "1.3.0", env("2026.12.19.1"), "scripts", [rec]), null, "another ViCity build");
  assert.equal(testedWith("lightbar", "1.3.0", env("2026.12.18.1"), "plugins", [rec]), null, "another loader");
  assert.equal(testedWith("lightbar", "", env("2026.12.18.1"), "scripts", [rec]), null, "version unknown");
  assert.equal(testedWith("lightbar", "1.3.0", {...env("2026.12.18.1"), game: "1.0.5"}, "scripts", [rec]), null, "another game build");
  assert.equal(testedWith("lightbar", "1.3.0", {...env("2026.12.18.1"), loaderRev: "vise-0.9.0"}, "scripts", [rec]), null, "another loader revision");
  assert.equal(testedWith("lightbar", "1.3.0", {...env("2026.12.18.1"), platform: "linux"}, "scripts", [rec]), null, "another platform");
});

test("a record that does not name the game build, loader revision or platform matches nothing, nor does a page that cannot tell them", () => {
  const base = {id: "lightbar", version: "1.3.0", vicity: "2026.12.18.1", loader: "scripts", result: "works", date: "2026-12-20"};
  // The review's case: a record without those fields matched any game and platform.
  assert.equal(testedWith("lightbar", "1.3.0", env("2026.12.18.1"), "scripts", [base]), null, "none of them");
  for (const f of ["game", "loaderRev", "platform"]) {
    assert.equal(testedWith("lightbar", "1.3.0", env("2026.12.18.1"), "scripts", [{...base, ...full, [f]: ""}]), null, `${f} empty`);
    const rec = {...base, ...full};
    delete rec[f];
    assert.equal(testedWith("lightbar", "1.3.0", env("2026.12.18.1"), "scripts", [rec]), null, `${f} left out`);
    // Empty on both sides is no match either (the page knows no game build or loader revision today).
    assert.equal(testedWith("lightbar", "1.3.0", {...env("2026.12.18.1"), [f]: ""}, "scripts", [{...base, ...full, [f]: ""}]), null, `${f} unknown here`);
  }
  // What the page passes today: no game build, no loader revision. A complete record cannot match.
  assert.equal(testedWith("lightbar", "1.3.0", {vicity: "2026.12.18.1", game: "", loaderRev: "", platform: "windows"}, "scripts", [{...base, ...full}]), null);
});

test("the bundled queue claims nothing nobody tested", () => {
  const data = JSON.parse(readFileSync(new URL("../src/compat.json", import.meta.url), "utf8"));
  assert.ok(data.queue.length > 0);
  // No test claims ship until a test names the game build, the loader revision and the platform.
  assert.deepEqual(data.tested, []);
  for (const r of data.tested) assert.ok(r.id && r.version && r.vicity && r.game && r.loader && r.loaderRev && r.platform && r.date && ["works", "fails"].includes(r.result));
  for (const q of data.queue) {
    assert.ok(["opt-in", "guide", "manual"].includes(q.policy), q.id);
    assert.equal(testedWith(q.id, q.version, env("any build"), q.loader, data.tested), null, q.id);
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
  const records = [{ id: "fp-drivecam", version: "v1.3.0", vicity: "2026.12.19.1", loader: "native", ...full, date: "2026-12-19", result: "works" }];
  assert.equal(testVersion(undefined, up), "");
  assert.equal(testedWith("fp-drivecam", testVersion(undefined, up), env("2026.12.19.1"), "native", records), null);
  // Read, and surely not installed: what installing gives is what a test names.
  assert.equal(testedWith("fp-drivecam", testVersion({ found: false, folder: "", enabled: false, version: "" }, up), env("2026.12.19.1"), "native", records)?.result, "works");
});

test("a folder that could not be read: no test attributed, and the status says it cannot read it, never not found", async () => {
  const { installKey, installState, testKey, testVersion, testedWith } = await import("../src/modstatus.ts");
  const up = { version: "v1.3.0", source: "noted", noted: "2026-12-19", checked: 0 };
  const records = [{ id: "fp-drivecam", version: "v1.3.0", vicity: "2026.12.19.1", loader: "native", ...full, date: "2026-12-19", result: "works" }];
  const locked = { found: false, folder: "mods", enabled: false, version: "", error: "The process cannot access the file because it is being used by another process. (os error 32)" };
  const state = installState(locked, up);
  assert.equal(state, "unreadable");
  assert.equal(testVersion(locked, up), "");
  const rec = testedWith("fp-drivecam", testVersion(locked, up), env("2026.12.19.1"), "native", records);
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

// -- The install's inventory as Discover reads it (review of #143: Discover could show a stale "Not found"). --

/** A read the test ends by hand, in any order. */
function deferred() {
  let resolve, reject;
  const promise = new Promise((a, b) => { resolve = a; reject = b; });
  return {promise, resolve, reject};
}
const missing = {found: false, folder: "", enabled: false, version: ""};
const there = {found: true, folder: "mods", enabled: true, version: "0.5.1"};
const shown = (inv, id) => installKey(installState(inv.data?.[id], null), inv.failed);

test("inventory: a change to the mods makes the next draw read the install again", async () => {
  const inv = new Inventory();
  assert.ok(inv.needsRead());
  assert.equal(await inv.read(async () => ({cam: missing})), true);
  assert.equal(shown(inv, "cam"), "ui.discover.not_found");
  assert.ok(!inv.needsRead(), "read once per change");
  // The DLL is added (or a mod removed, turned on or off), Discover is opened again, or Check releases is pressed.
  inv.invalidate();
  assert.ok(inv.needsRead());
  assert.equal(shown(inv, "cam"), "ui.discover.reading", "never the old Not found meanwhile");
  assert.equal(await inv.read(async () => ({cam: there})), true);
  assert.equal(shown(inv, "cam"), "ui.discover.inst_known");
});

test("inventory: an older, slower read never overwrites a newer one", async () => {
  const inv = new Inventory();
  const old = deferred();
  const fresh = deferred();
  const first = inv.read(() => old.promise);
  assert.ok(!inv.needsRead(), "one read per change");
  assert.equal(await inv.read(async () => ({cam: there})), false, "a second read of the same change is not started");
  inv.invalidate();
  assert.ok(inv.needsRead(), "a change while reading asks for a new read");
  const second = inv.read(() => fresh.promise);
  fresh.resolve({cam: there});
  assert.equal(await second, true);
  old.resolve({cam: missing});
  assert.equal(await first, false, "the older read is dropped");
  assert.deepEqual(inv.data, {cam: there});
  assert.equal(shown(inv, "cam"), "ui.discover.inst_known");

  // The other order: the older read ends first and is dropped too; the page then shows Looking until the newer ends.
  const inv2 = new Inventory();
  const a = deferred();
  const b = deferred();
  const ra = inv2.read(() => a.promise);
  inv2.invalidate();
  const rb = inv2.read(() => b.promise);
  a.resolve({cam: missing});
  assert.equal(await ra, false);
  assert.equal(inv2.data, null);
  assert.ok(!inv2.needsRead(), "the newer read is still running");
  assert.equal(shown(inv2, "cam"), "ui.discover.reading");
  b.resolve({cam: there});
  assert.equal(await rb, true);
  assert.equal(shown(inv2, "cam"), "ui.discover.inst_known");

  // A change after the last read started, with no read since: the dropped read leaves a read to do.
  const inv3 = new Inventory();
  const c = deferred();
  const rc = inv3.read(() => c.promise);
  inv3.invalidate();
  c.resolve({cam: missing});
  assert.equal(await rc, false);
  assert.ok(inv3.needsRead());
});

test("inventory: a failed read again says unknown, never Not found, and the next change reads again", async () => {
  const inv = new Inventory();
  await inv.read(async () => ({cam: missing}));
  inv.invalidate();
  assert.equal(await inv.read(async () => { throw new Error("os error 32"); }), true);
  assert.ok(inv.failed);
  assert.equal(shown(inv, "cam"), "ui.discover.read_failed");
  assert.equal(testKey(installState(inv.data?.cam, null), inv.failed, null), "ui.discover.read_failed");
  assert.ok(!inv.needsRead(), "no read loop on failure");
  // A failed older read never replaces a newer good one either.
  const old = deferred();
  inv.invalidate();
  const first = inv.read(() => old.promise);
  inv.invalidate();
  await inv.read(async () => ({cam: there}));
  old.reject(new Error("late failure"));
  assert.equal(await first, false);
  assert.ok(!inv.failed);
  assert.equal(shown(inv, "cam"), "ui.discover.inst_known");
});

test("inventory: the page reads again after every change to the mods, each visit of Discover and Check releases", () => {
  const main = readFileSync(new URL("../src/main.ts", import.meta.url), "utf8");
  const body = (name) => {
    const at = main.search(new RegExp(`(async )?function ${name}\\b`));
    assert.ok(at >= 0, name);
    return main.slice(at, main.indexOf("\n}", at));
  };
  // Add, remove, turn on and off all run through modsDo; loadMods is every read of the mods folders again.
  for (const name of ["modsDo", "loadMods", "checkReleases"]) assert.match(body(name), /inventory\.invalidate\(\)/, name);
  for (const cmd of ["mods_set", "mods_remove", "mods_add"]) assert.match(main, new RegExp(`modsDo\\([^\\n]*call(<[^>]*>)?\\("${cmd}"`), cmd);
  assert.match(body("bindCatalog"), /if \(discover\) inventory\.invalidate\(\)/);
  // The page keeps no other copy of the inventory.
  assert.doesNotMatch(main, /installedMods|installedFailed/);
});

/** main.ts's own functions `names`, run in `context` (its globals). */
function fromMain(names, context) {
  const file = ts.createSourceFile("main.ts", readFileSync(new URL("../src/main.ts", import.meta.url), "utf8"), ts.ScriptTarget.ES2022);
  const text = names.map((n) => {
    const fn = file.statements.find((s) => ts.isFunctionDeclaration(s) && s.name?.text === n);
    assert.ok(fn, n);
    return fn.getText(file);
  }).join("\n");
  runInNewContext(ts.transpile(text, {target: ts.ScriptTarget.ES2022}), context);
  return context;
}

const tick = () => new Promise((r) => setImmediate(r));

/** Back on Mods (Discover shown) with the mods list still pending: the first draw never shows the last visit's "Not
 *  found", and the install is read again without waiting for the list. */
for (const outcome of ["read", "refused"]) {
  test(`page return with the list pending: never the old Not found, the install read at once (${outcome})`, async () => {
    const inventory = new Inventory();
    await inventory.read(async () => ({"fp-drivecam": missing}));
    assert.equal(shown(inventory, "fp-drivecam"), "ui.discover.not_found", "the last visit: absent");
    let release;
    const list = new Promise((r) => { release = r; });
    const calls = [];
    const shows = [];
    const ctx = fromMain(["go", "loadMods", "readInstalled"], {
      page: "play", discover: true, boot: {rootOk: true, recoveryPending: false}, demo: false,
      modsGen: 0, modList: null, modsErr: "", inventory, cat: true,
      loadSaves() {}, catRead() {}, loadChecks() {}, loadDownloads() {},
      call: (cmd) => {
        calls.push(cmd);
        if (cmd === "mods_list") return list;
        if (cmd === "mods_installed") return outcome === "read" ? Promise.resolve({"fp-drivecam": there}) : Promise.reject(new Error("os error 5"));
        return Promise.resolve(false);
      },
      // A draw of Discover: it starts a read when none is done or running (discoverPage), then shows the card.
      render() {
        if (ctx.page === "mods" && ctx.discover && inventory.needsRead()) void ctx.readInstalled();
        shows.push(shown(inventory, "fp-drivecam"));
      },
    });
    ctx.go("mods");
    assert.equal(shows[0], "ui.discover.reading", "the first draw: looking, not the old result");
    assert.ok(calls.includes("mods_installed"), "read at once, not after the list");
    await tick(); await tick();
    assert.equal(calls.filter((c) => c === "mods_installed").length, 1, "one read");
    assert.equal(shows.at(-1), outcome === "read" ? "ui.discover.inst_known" : "ui.discover.read_failed", "shown while the list is still pending");
    release({mods: [], folders: []});
    await tick(); await tick();
    assert.equal(shows.at(-1), outcome === "read" ? "ui.discover.inst_known" : "ui.discover.read_failed");
    assert.ok(!shows.includes("ui.discover.not_found"), shows.join(","));
  });
}
