// Mirrors launch::switch. Keep the existing Extra key as the only source of
// truth, including unknown settings written by the classic launcher.
export function switchName(key: string) {
  if (!/^[a-zA-Z0-9_]+$/.test(key)) return null;
  const name = key.toUpperCase().replace(/^(VICITY_|JAXE_)/, "");
  return name ? "VICITY_" + name : null;
}

function readPair(text: string) {
  const part = text.trim();
  const i = part.indexOf("=");
  if (i <= 0 || part.includes("\n")) return;
  const key = switchName(part.slice(0, i));
  if (key) return { key, value: part.slice(i + 1).trim() };
}

export function overrides(raw = "") {
  const active = new Map<string, string>();
  for (const part of raw.split(";")) {
    const pair = readPair(part);
    if (pair) active.set(pair.key, pair.value);
  }
  return active;
}

// A removed override must not uncover an earlier occurrence of the same key.
export function editOverride(raw: string, key: string, value: string | null) {
  const canonical = switchName(key);
  if (!canonical || (value !== null && /[;\r\n\0]/.test(value))) return raw;
  const kept = raw.split(";").filter(p => p.trim() && readPair(p)?.key !== canonical).map(p => p.trim());
  if (value !== null) kept.push(canonical + "=" + value.trim());
  return kept.join("; ");
}

// The keys set by the regular controls in launch::plan.
export const linkedSettings: Record<string, string[]> = {
  Anisotropy: ["ANISOTROPY"], FrameRate: ["FRAME_RATE"], FrameGen: ["FRAME_GENERATION", "XESS_FG"],
  Resolution: ["RESOLUTION", "NATIVE_1080"], Ultrawide: ["ULTRAWIDE_DLL"], Hdr: ["HDR"],
  Upscaler: ["UPSCALER"], UpscaleQuality: ["UPSCALER_SCALE"], Overlay: ["PERF_OVERLAY"],
  RayTracing: ["RT"], DepthOfField: ["DOF"], Vignette: ["VIGNETTE"], Theme: ["THEME"],
  RecordingWorkers: ["SUBRENDER_WORKERS"], CompileThreads: ["PRELOAD_THREADS"],
  AntiLag: ["ANTILAG2"], Prompts: ["PROMPTS"], FsrVersion: ["FSR_VERSION", "FSR_FG_VERSION"],
  CrashData: ["D3D12_DRED"], Mods: ["NO_MODS"], Compile: ["PIPELINE_SMOOTH", "PIPELINE_WAIT_MS", "WAIT_PIPELINES"],
};
