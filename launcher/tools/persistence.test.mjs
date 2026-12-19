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
  const handler = source.slice(source.indexOf("async function doPlay()"), source.indexOf("function refreshCache()"));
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
