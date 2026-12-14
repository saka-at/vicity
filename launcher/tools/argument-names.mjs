// Regenerate with "node tools/argument-names.mjs" after adding engine
// switches. These are autocomplete hints, never a list of launch defaults.
// A switch can require a particular driver, feature or diagnostics build.
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { join } from "node:path";
const names = new Set();
const root = fileURLToPath(new URL("../../", import.meta.url));
for (const dir of ["apps/vicity/src", ...readdirSync(join(root, "crates")).filter(n=>n.startsWith("vicity-")).map(n=>"crates/"+n+"/src")]) {
  const full = join(root, dir);
  for (const filename of readdirSync(full, {recursive:true}).filter(n=>n.endsWith(".rs"))) {
    const text = readFileSync(join(full, filename), "utf8").replace(/^\s*\/\/.*$/gm,"");
    for (const m of text.matchAll(/(?:env::var(?:_os)?\(\s*|env:\s*Some\(\s*|env_bool\([^,]*,\s*)"(VICITY_[A-Z0-9_]+)"/g)) {
      if (!m[1].startsWith("VICITY_SWITCHES_TEST_") && !["VICITY_COOP", "VICITY_INPUT_SCRIPT"].includes(m[1])) names.add(m[1]);
    }
  }
}
writeFileSync(new URL("../src/argumentNames.json", import.meta.url), JSON.stringify([...names].sort(),null,2)+"\n");
console.log(names.size + " engine switch names");
