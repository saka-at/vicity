import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import ts from "typescript";
import test from "node:test";
import assert from "node:assert/strict";
import { persistence } from "../src/persistence.ts";

test("Play joins a late autosave and waits for newer selections", async () => {
  const pending = { Mods: "On" };
  const writes = [];
  const first = Promise.withResolvers();
  const flush = persistence(pending, async batch => {
    writes.push(batch);
    if (writes.length === 1) await first.promise;
  });
  const saving = flush();
  await Promise.resolve();
  pending.Mods = "Off";
  assert.equal(flush(), saving);
  let started = false;
  const play = flush().then(() => started = true);
  await Promise.resolve();
  assert.equal(started, false);
  first.resolve();
  await play;
  assert.deepEqual(writes, [{ Mods: "On" }, { Mods: "Off" }]);
  assert.deepEqual(pending, {});
});

test("a refusal blocks Play and retry keeps newest edits", async () => {
  const pending = { Mods: "On", ModMenu: "On" };
  const first = Promise.withResolvers();
  const writes = [];
  const flush = persistence(pending, async batch => {
    writes.push(batch);
    if (writes.length === 1) await first.promise;
  });
  const saving = flush();
  await Promise.resolve();
  pending.Mods = "Off";
  const play = flush().then(() => assert.fail("spawned"));
  first.reject(Error("denied"));
  await assert.rejects(saving, /denied/);
  await assert.rejects(play, /denied/);
  await flush();
  assert.deepEqual(writes[1], { Mods: "Off", ModMenu: "On" });
});

// Exercise the real handler without starting a webview, Tauri or the engine.
test("double Play waits for one save and submits once", async () => {
  const source = readFileSync(new URL("../src/main.ts", import.meta.url), "utf8");
  const file = ts.createSourceFile("main.ts", source, ts.ScriptTarget.ES2022);
  const handler = file.statements.find(s => ts.isFunctionDeclaration(s) && s.name?.text === "doPlay").getText(file);
  const first = Promise.withResolvers();
  const values = { Mods: "Off", ModMenu: "On", Multiplayer: "Off" };
  const pending = { ...values };
  const flush = persistence(pending, () => first.promise);
  const saving = flush();
  const starts = [];
  const context = {
    starting: () => context.launching, ready: () => true, compiling: false,
    fetchingWhat: "", tuneProg: null, benchProg: null, updStep: "", savesWork: false,
    running: false, launching: false, transfer: null, progress: "", asking: false, filesGate: async () => true, playGen: 0,
    document: {}, HTMLInputElement: class {}, render() {}, clearTimeout, saveTimer: 0,
    values, pending, detailChoices: () => ({}), boot: {}, page: "play",
    flush: async () => { await flush(); return true; },
    call: async (name, args) => {
      if (name === "play") { starts.push(args.selections); return false; }
      return "";
    },
    toast: message => assert.fail(message),
  };
  const play = runInNewContext(ts.transpile(handler, { target: ts.ScriptTarget.ES2022 }) + "\ndoPlay", context);
  const both = Promise.all([play(), play()]);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(starts.length, 0);
  first.resolve();
  await Promise.all([saving, both]);
  assert.equal(starts.length, 1);
  assert.deepEqual({ ...starts[0] }, values);
});

for (const name of ["benchStart", "tuneStart"]) {
  test(name + " stops after a refused settings save", async () => {
    const source = readFileSync(new URL("../src/main.ts", import.meta.url), "utf8");
    const file = ts.createSourceFile("main.ts", source, ts.ScriptTarget.ES2022);
    const handler = file.statements.find(s => ts.isFunctionDeclaration(s) && s.name?.text === name).getText(file);
    let saves = 0;
    const context = {
      ready: () => true, starting: () => false, compiling: false, running: false, modalOpen: false,
      tuneProg: null, benchProg: null, benchCheck: null, benchYours: true, tuneTarget: "60",
      tuneSaves: async () => [], boot: { hardware: {} }, t: k => k, esc: s => s,
      demo: false, ICON_GAUGE: "", modal: async () => "go",
      flush: async () => { saves++; return false; },
      call: async cmd => { assert.equal(cmd, "bench_state"); return null; },
    };
    await runInNewContext(ts.transpile(handler, { target: ts.ScriptTarget.ES2022 }) + "\n" + name, context)();
    assert.equal(saves, 1);
  });
}

function handler(name, context) {
  const file = ts.createSourceFile("main.ts", readFileSync(new URL("../src/main.ts", import.meta.url), "utf8"), ts.ScriptTarget.ES2022);
  const fn = file.statements.find(s => ts.isFunctionDeclaration(s) && s.name?.text === name);
  return runInNewContext(ts.transpile(fn.getText(file), { target: ts.ScriptTarget.ES2022 }) + "\n" + name, context);
}

test("r3 empty recovery review offers a way to keep files", async () => {
  let dialog;
  await handler("resolvePending", {
    call: async () => ({}), modal: async opts => { dialog = opts; return "cancel"; },
    t: x => x, esc: x => x, ICON_MOD: "",
  })();
  assert.ok(dialog.body.includes("txn.empty"));
  assert.ok(dialog.buttons.some(b => b.id === "keep"));
});

test("r3 no install never requests recovery", async () => {
  let reviews = 0;
  const noop = () => {};
  const start = handler("start", {
    call: async () => ({ rootOk: false, settings: {} }), values: {}, setLanguage: noop, demo: false,
    TUNE_TARGETS: [], location: { hash: "" }, NAV: [], shell: noop, poll: noop, tuneSync: noop, benchSync: noop,
    document: { documentElement: { classList: { add: noop } } }, render: noop,
    resolvePending: async () => { reviews++; }, requestAnimationFrame: () => { throw Error("rendered"); },
  });
  await assert.rejects(start(), /rendered/);
  assert.equal(reviews, 0);
});

test("Mods shows the configured budget and reserves recovery for pending changes", () => {
  const page = handler("modsPage", {}).toString();
  assert.match(page, /boot\.backupBudget/);
  assert.doesNotMatch(page, /modsErr\s*\?\s*.*data-mods="recover"/);
  assert.match(page, /vise\.restore/);
  const ci = readFileSync(new URL("../../.github/workflows/ci.yml", import.meta.url), "utf8");
  assert.match(ci, /run: .*vise-ownership\.ps1/);
});

test("Mods refreshes recovery after a failed listing", async () => {
  const boot = { rootOk: true, recoveryPending: false };
  await handler("loadMods", {boot, demo: false, modsGen: 0, page: "home", call: async cmd => {
    if (cmd === "mods_list") throw Error("interrupted");
    return true;
  }})();
  assert.equal(boot.recoveryPending, true);
});
