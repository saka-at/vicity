import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { options } from "../src/options.ts";

const byKey = new Map(options.map(x => [x.key, x]));
const choices = key => byKey.get(key).values.map(([value]) => value);

test("each control has one canonical engine key and one input type", () => {
  assert.equal(byKey.size, options.length);
  for (const { key, group, label, hint, values, min, max, step } of options) {
    assert.match(key, /^VICITY_[A-Z0-9_]+$/);
    for (const text of [group, label, hint]) assert.ok(text.trim().length, key);
    if (values) {
      assert.ok(values.length > 0, key);
      assert.deepEqual([min, max, step], [undefined, undefined, undefined]);
      assert.equal(new Set(choices(key)).size, values.length, key);
      for (const [value, name] of values) {
        // Blank is reserved for inheritance and separators would add another override.
        assert.ok(value.trim() && name.trim(), key);
        assert.doesNotMatch(value, /[;\r\n]/);
      }
    } else {
      assert.ok([min, max, step].every(Number.isFinite), key);
      assert.ok(min < max && step > 0, key);
      const n = (max - min) / step;
      assert.ok(Math.abs(n - Math.round(n)) < 1e-8, key);
    }
  }
});

test("catalog keys exist in the engine, including game settings stored in its shared table", () => {
  // Check the real argument names without requiring a Windows adapter or a game install.
  const paths = [
    "apps/vicity/src/hooks", "apps/vicity/src/weather", "crates/vicity-game/src/settings",
    ...["caption", "planes", "host", "frame", "fgrate", "hudless", "fsrfg", "dlss", "xess", "rt",
      "ambient", "pipeline/make", "pipeline/resident", "memory_saver", "mips", "queues", "overlay/adlx",
      "perflog"].map(p => "crates/vicity-gpu/src/" + p),
    ...["runtime", "modules/theme", "modules/dstorage", "modules/dstorage/store", "modules/placement",
      "modules/gameinput/mnk", "modules/gameinput/native_mouse", "modules/gameinput/playstation",
      "modules/gameinput/haptics"].map(p => "crates/vicity-hle/src/" + p),
  ];
  const declared = new Set();
  for (const path of paths) {
    const source = readFileSync(new URL("../../" + path + ".rs", import.meta.url), "utf8");
    for (const match of source.matchAll(/(?:env::var(?:_os)?\(|env:\s*Some\(|env_bool\([^,]*,\s*)"(VICITY_[A-Z0-9_]+)"/g)) {
      declared.add(match[1]);
    }
  }
  for (const option of options) assert.ok(declared.has(option.key), option.key);
});

test("custom render scale, FPS, mouse and pipeline ranges accept important values", () => {
  for (const [key, values] of [
    ["VICITY_FRAME_RATE", [0, 40, 59, 144, 1000]],
    ["VICITY_UPSCALER_SCALE", [0.33, 0.6667, 0.75, 1]],
    ["VICITY_PRELOAD_GRAPHICS", [0, 2048, 4096, 8192]],
    ["VICITY_PRELOAD_LATE", [0, 16, 64]],
    ["VICITY_MOUSE_SENS", [0.0002, 0.0015, 0.015]],
    ["VICITY_HAPTICS_GAIN_DB", [-24, 0, 8, 24]],
  ]) {
    const { min, max, step } = byKey.get(key);
    for (const value of values) {
      assert.ok(min <= value && value <= max, key);
      const n = (value - min) / step;
      assert.ok(Math.abs(n - Math.round(n)) < 1e-8, key);
    }
  }
});

test("refresh capping is opt-in and protective controls stay out of the player catalog", () => {
  assert.deepEqual(Object.fromEntries(byKey.get("VICITY_FG_REFRESH_CAP").values), { 0: "Off", 1: "On" });
  assert.equal(byKey.get("VICITY_NO_TEARING").values.find(([, label]) => label === "Block")[0], "1");
  for (const key of ["AMD_LEAVE_OUT", "AMD_GLASS_PREPASS", "SKIP_PIPELINES", "SHADER_LOOP_LIMIT",
    "COMPILE_QUARANTINE", "COOP", "INPUT_SCRIPT", "PIPELINE_DROP_MS"]) {
    assert.equal(byKey.has("VICITY_" + key), false, key);
  }
  assert.deepEqual(choices("VICITY_DS_TRIGGERS"), ["auto", "1", "0"]);
});
