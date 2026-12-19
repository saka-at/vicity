import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import ts from "typescript";
import test from "node:test";
import assert from "node:assert/strict";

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
