import assert from "node:assert/strict";
import { test } from "node:test";
import { overrides, editOverride, switchName } from "../src/arguments.ts";

test("raw spelling, duplicate priority, and case match launch::switch", () => {
  const values = overrides("BAD KEY=x; a=1; b=x=y ;VicIty_A=0; JAXE_b= abc ==;empty=;broken;foo =bad");
  assert.deepEqual([...values], [["VICITY_A", "0"], ["VICITY_B", "abc =="], ["VICITY_EMPTY", ""]]);
  assert.equal(switchName("JAXE_VICITY_FOO"), "VICITY_VICITY_FOO");
  assert.equal(switchName("JAXE_"), null);
});

test("edit and remove all aliases without altering unrelated data", () => {
  const raw = "a=1;bad;JAXE_a=0;x=y=z;VICITY_A=4";
  const updated = editOverride(raw, "A", "0");
  assert.equal(updated, "bad; x=y=z; VICITY_A=0");
  assert.equal(overrides(editOverride(updated, "JAXE_a", null)).has("VICITY_A"), false);
  assert.equal(editOverride(raw, "A", "2;b=4"), raw);
  assert.equal(editOverride(raw, "A", "1\nX=1"), raw);
  assert.equal(editOverride(raw, "A-B", "1"), raw);
});
