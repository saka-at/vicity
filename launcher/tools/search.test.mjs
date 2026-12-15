import assert from "node:assert/strict";
import test from "node:test";
import {searchIndex} from "../src/search.ts";

const find = searchIndex([
  {key:"FrameRate", label:"Frame rate cap", path:"Graphics", page:"graphics"},
  {key:"FrameGen", label:"Frame generation", path:"Graphics", page:"graphics"},
  {key:"VICITY_FRAME_RATE", label:"Custom FPS limit", path:"Overrides", page:"system"},
  {key:"D_lod_scale", label:"Sichtweite", path:"Grafik", page:"graphics"},
  {key:"hags", label:"Planification matérielle", path:"PC", page:"setup"},
  {key:"Overlay", label:"叠加层", path:"性能", page:"system"},
]);

test("empty search keeps quick order, unknown text has no matches",()=>{
  assert.deepEqual(find("  "),[0,1,2,3,4,5]);
  assert.deepEqual(find("no such setting"),[]);
});
test("technical names, abbreviations, and grouped phrases",()=>{
  assert.equal(find("VICITY_FRAME_RATE")[0],2);
  assert.equal(find("framerate")[0],0);
  assert.equal(find("graphics FG")[0],1);
  assert.equal(find("draw-distance")[0],3);
  assert.equal(find("HAGS")[0],4);
});
test("search keeps non-Latin characters and folds accents",()=>{
  assert.deepEqual(find("materielle"),[4]);
  assert.deepEqual(find("叠加"),[5]);
});

test("common short names outrank switches and secondary settings", () => {
  const keys = ["VICITY_AL2_FG", "FrameGen", "FrameRate", "Upscaler", "RayTracing", "Anisotropy"];
  const labels = ["FSR version", "Frame generation", "Frame rate cap", "Upscaler", "Ray tracing", "Anisotropic filtering"];
  const search = searchIndex(keys.map((key, i) => ({key, label: labels[i], path: "Graphics", page: "graphics"}))
    .concat(["FPS limit", "RT sun", "AF override"].map(label => ({key: label + " switch", label, path: "", page: "system"}))));
  for (const [q, i] of Object.entries({FG: 1, FPS: 2, FSR: 3, RT: 4, AF: 5, VICITY_AL2_FG: 0})) {
    assert.equal(search(q)[0], i, q);
  }
});

test("long search terms tolerate a typo, missing letter or transposition", () => {
  for (const text of ["genertion", "generattion", "generatoin", "generatxon", "graphics genertion"])
    assert.equal(find(text)[0], 1, text);
  assert.deepEqual(find("fgg"), []);
});

test("option names and theme keywords are searchable without fuzzy numeric matches", () => {
  const match = searchIndex([
    {key:"look", label:"Look", path:"Tools", page:"tools", keywords:"Cobalt Mono"},
    {key:"Mode", label:"Output", path:"Graphics", page:"graphics", keywords:"3840x2160 1440p"},
    {key:"Scale", label:"Output scale", path:"Graphics", page:"graphics"},
  ]);
  assert.deepEqual(match("cobalt"), [0]);
  assert.deepEqual(match("black white"), [0]);
  assert.deepEqual(match("1440p"), [1]);
  assert.deepEqual(match("1441p"), []);
  assert.equal(match("output")[0], 1);
});
