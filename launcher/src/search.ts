// An exact switch or setting name should beat a description containing it.
// Common abbreviations still find the main control before advanced overrides.
export interface SearchEntry { key: string; label: string; path: string; page: string }

// i18n-ignore-start: additional search keywords, never displayed
const aliases: Record<string, string> = {
  FrameRate: "fps cap limit framerate", FrameGen: "fg framegen interpolation",
  Upscaler: "fsr dlss xess scaling", UpscaleQuality: "fsr dlss quality render scale",
  D_lod_scale: "lod draw distance render distance", D_grass_lod: "lod foliage grass",
  D_texture_detail: "texture quality mip", Anisotropy: "af anisotropic filtering 16x",
  Resolution: "1080p 1440p 4k display screen", Window: "fullscreen borderless",
  Hdr: "hdr10", RayTracing: "rt raytracing dxr", AntiLag: "antilag latency",
  Overlay: "f3 hud counter", Intro: "skip intro", cache: "shader shaders cache compile precompile pipelines",
  bench: "benchmark test", hags: "hags gpu scheduling", Extra: "arguments overrides flags",
};
// i18n-ignore-end

function normalize(text: string) {
  return text.toLowerCase().normalize("NFD").replace(/\p{M}/gu, "")
    .replace(/[^\p{L}\p{N}]+/gu, " ").trim();
}

export function searchIndex(entries: SearchEntry[]) {
  const index = entries.map(({ key, label, path }, i) => {
    const name = normalize(label), id = normalize(key), alias = normalize(aliases[key] ?? "");
    const fields = [name, id, alias, normalize(path)];
    return { i, name, id, aliases: alias.split(" "), fields, compact: fields.map(f => f.replaceAll(" ", "")) };
  });
  return (input: string) => {
    const query = normalize(input);
    if (!query) return index.map(x => x.i);
    const words = query.split(" ");
    const matches: { i: number; score: number }[] = [];
    for (const { i, name, id, aliases, fields, compact } of index) {
      let score = name === query || id === query ? 1000 : aliases.includes(query) ? 300 : name.startsWith(query) ? 160 : 0;
      let hit = true;
      for (const word of words) {
        const f = fields.findIndex((s, j) => s.includes(word) || compact[j].includes(word));
        if (f < 0) { hit = false; break; }
        score += [60, 42, 36, 10][f] + (fields[f].split(" ").includes(word) ? 22 : 0);
      }
      if (hit) matches.push({ i, score });
    }
    return matches.sort((a, b) => b.score - a.score || a.i - b.i).map(m => m.i);
  };
}
