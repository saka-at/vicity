import test from "node:test";
import assert from "node:assert/strict";
import { detailState } from "../src/detail.ts";
import { displayPlan, outputModes, outputPatch } from "../src/display.ts";

const presets = {
  High: {},
  Low: { D_lod_scale: "0.5" },
  Ultra: { D_lod_scale: "1.5", D_grass_lod: "1.5", D_small_cull_threshold: "0", D_texture_detail: "full" },
};

const amd = { rtx: false, monitorWidth: 1920, monitorHeight: 1080 };
const defaults = { Resolution: "Profile", Ultrawide: "Off", FrameGen: "Off", UpscaleQuality: "Profile",
  Upscaler: "Profile", FrameRate: "Uncapped", Extra: "" };

test("Ultra follows physical output size, leaving lower tiers and manual choices alone", () => {
  const native = displayPlan(defaults, "Ultra", amd);
  assert.equal(native.up, "Off");
  assert.deepEqual(native.input, [1920, 1080]);
  assert.equal(displayPlan(defaults, "Ultra", { ...amd, modeHeight: 1440 }).selected, "1440p");
  assert.equal(displayPlan(defaults, "High end", amd).quality, "Quality");
  assert.equal(displayPlan(defaults, "Low end", amd).quality, "Performance");
  assert.equal(displayPlan({ ...defaults, UpscaleQuality: "Quality" }, "Ultra", amd).up, "FSR");
  assert.equal(displayPlan({ ...defaults, Upscaler: "FSR" }, "Ultra", amd).up, "FSR");
  assert.equal(displayPlan({ ...defaults, FrameGen: "FSR 2x" }, "Ultra", amd).up, "FSR");
});

test("the three Home buttons select exact paths with scaled inputs aligned to engine tiles", () => {
  const previous = { ...defaults, Ultrawide: "3440x1440 (21:9)", FrameGen: "XeSS 2x", D_lod_scale: "2" };
  const sizes = [
    [[1920, 1080], [1920, 1080]],
    [[1920, 1088], [2560, 1440]],
    [[2560, 1440], [3840, 2160]],
  ];
  outputModes.forEach(({ Resolution }, index) => {
    const settings = { ...previous, ...outputPatch(previous, Resolution) };
    const plan = displayPlan(settings, "Ultra", amd);
    assert.deepEqual([plan.input, plan.output], sizes[index]);
    assert.equal(plan.selected, Resolution);
    assert.equal(plan.generator, index ? "XeSS 2x" : "Off");
    assert.equal(settings.D_lod_scale, "2");
    assert.equal(settings.FrameRate, "Uncapped");
  });
  assert.equal(outputPatch({ ...previous, FrameRate: "30 game, 60 shown" }, "1080p").FrameRate, "30");
});

test("avoid inaccurate dimensions when settings are overridden externally", () => {
  for (const Extra of ["UPSCALER_SCALE=0.5", "VICITY_RESOLUTION=1920x1080", "JAXE_FRAME_GENERATION=2x"]) {
    const plan = displayPlan({ ...defaults, Extra }, "Ultra", amd);
    assert.equal(plan.selected, undefined);
    assert.equal(plan.input, undefined);
  }
  assert.equal(displayPlan({ ...defaults, Upscaler: "Game" }, "Ultra", amd).input, undefined);
  assert.equal(displayPlan({ ...defaults, Upscaler: "Off", Console: "Series S" }, "Ultra", amd).input, undefined);
  assert.equal(displayPlan({ ...defaults, Upscaler: "Off", Resolution: "1440p" }, "Ultra", amd).input, undefined);
  assert.equal(outputPatch({ ...defaults, Console: "Series S" }, "1080p").Console, "Series X");
});

test("a saved High preset takes precedence over the Ultra card", () => {
  const values = { Profile: "Ultra", DetailPreset: "High", D_lod_scale: "Profile" };
  const state = detailState(values, values.Profile, presets);
  assert.equal(state.different, true);
  assert.equal(state.tier, "High");
  assert.equal(state.effective("D_lod_scale"), undefined); // game default
  assert.deepEqual(state.patch, { DetailPreset: "Ultra" });
  assert.equal(values.DetailPreset, "High"); // preview has no side effects
});

test("applying Ultra clears only the overrides controlled by its table", () => {
  const values = { Profile: "Auto", DetailPreset: "Profile", D_lod_scale: "0.75", D_grass_lod: "Profile",
    D_small_cull_threshold: "2", D_fov_third_vehicle: "95", D_exposure: "0.25", D_motion_blur: "off",
    FrameRate: "90", FrameGen: "XeSS 2x", Upscaler: "FSR", UpscaleQuality: "Quality", Resolution: "1080p" };
  const state = detailState(values, "Low end", presets);
  assert.equal(state.effective("D_lod_scale"), "0.75");
  assert.deepEqual(state.patch, { Profile: "Ultra", DetailPreset: "Ultra", D_lod_scale: "Profile", D_small_cull_threshold: "Profile" });
  const result = detailState({ ...values, ...state.patch }, "Ultra", presets);
  assert.equal(result.effective("D_lod_scale"), "1.5");
  assert.equal(result.effective("D_grass_lod"), "1.5");
  assert.equal(result.effective("D_small_cull_threshold"), "0");
  assert.deepEqual(result.patch, {});
});

test("accepts existing starred values, case differences and inherited profiles", () => {
  const legacy = detailState({ DetailPreset: "★ ultra", D_texture_detail: "★ full" }, "High end", presets);
  assert.equal(legacy.tier, "Ultra");
  assert.equal(legacy.effective("D_texture_detail"), "full");
  assert.equal(detailState({}, "Low end", presets).effective("D_lod_scale"), "0.5");
  assert.equal(detailState({}, "High end", presets).tier, "High");
});

test("Ultra preserves manual filtering and independent F10 overrides", () => {
  const manual = { Anisotropy: "4x", D_manual_mip_bias: "-0.5", D_tex_lod_scale_global: "2",
    D_shadow_grass_shadows: "low", D_water_quality: "medium", D_vehicle_hd_count: "6" };
  const values = { ...manual, Profile: "High end", DetailPreset: "High", D_lod_scale: "0.75" };
  const state = detailState(values, values.Profile, presets);
  const result = { ...values, ...state.patch };
  assert.equal(result.D_lod_scale, "Profile");
  for (const [k, v] of Object.entries(manual)) assert.equal(result[k], v);
  assert.equal(detailState(result, "Ultra", presets).effective("D_tex_lod_scale_global"), "2");
});
