import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";

const locales = new URL("../src/locales/", import.meta.url);
const catalogs = readdirSync(locales).filter(name => name.endsWith(".json"))
  .map(name => [name, JSON.parse(readFileSync(new URL(name, locales), "utf8"))]);

test("handoff errors no longer claim automatic restoration", () => {
  for (const [name, catalog] of catalogs) {
    assert.equal(catalog["main.update.back"], undefined, name);
    assert.equal(catalog["main.update.back_failed"], undefined, name);
  }
});

test("launcher help gives the same recovery window as the install dialog", () => {
  for (const [name, catalog] of catalogs) {
    const recovery = catalog["ui.upd.install_fine"].split(/(?<=\.) |(?<=\u3002)/u).at(-1);
    assert.ok(recovery && catalog["notes.launcher"].includes(recovery), name);
  }
});
