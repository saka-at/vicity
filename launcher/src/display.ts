/** Mirror launch.rs for the Home preview. The input prediction for the
 * engine's upscalers must use the same grid as vicity-gpu/src/dlss.rs. */
type Hardware = { rtx: boolean; monitorWidth: number; monitorHeight: number; modeHeight?: number };
type Values = Record<string, string>;
type Size = [number, number];
const sizes: Record<string, Size> = {
  "4K": [3840, 2160], "1440p": [2560, 1440], "1080p": [1920, 1080],
  "936p": [1664, 936], "720p": [1280, 720],
};

// i18n-ignore-start: vicity.ini choices, retained across launcher languages
const scales: Record<string, number> = {
  Native: 1, "Ultra Quality": 0.77, "75%": 0.75, Quality: 0.6667, Balanced: 0.58,
  Performance: 0.5, "Ultra Performance": 0.3333,
};
const generatedCap = "30 game, 60 shown";
export const outputModes = [
  { Resolution: "1080p", Upscaler: "Off", UpscaleQuality: "Native" },
  { Resolution: "1440p", Upscaler: "FSR", UpscaleQuality: "75%" },
  { Resolution: "4K", Upscaler: "FSR", UpscaleQuality: "Quality" },
] as const;

export function outputPatch(values: Values, resolution: string): Values {
  const mode = outputModes.find(m => m.Resolution === resolution);
  if (!mode) return {};
  const patch: Values = { ...mode, Ultrawide: "Off" };
  if (mode.Upscaler === "Off") {
    patch.Console = "Series X";
    patch.FrameGen = "Off";
    if (values.FrameRate === generatedCap) patch.FrameRate = "30";
  }
  return patch;
}

function wideSize(pick: string, hw: Hardware): Size | undefined {
  if (pick?.startsWith("Auto")) {
    if (hw.monitorHeight && hw.monitorWidth / hw.monitorHeight > 1.85) return [hw.monitorWidth, hw.monitorHeight];
  }
  const m = /^(\d+)x(\d+)/.exec(pick);
  if (m) return [Number(m[1]), Number(m[2])];
}

function scaledSize(output: Size, scale: number): Size {
  const side = (n: number) => 16 * Math.max(1, Math.min(Math.floor(n / 16), Math.round(n * Math.fround(scale) / 16)));
  return [side(output[0]), side(output[1])];
}

export function displayPlan(values: Values, profile: string, hw: Hardware) {
  const ultra = profile === "Ultra";
  const height = hw.modeHeight || hw.monitorHeight;
  const wide = wideSize(values.Ultrawide, hw);
  let resolution = values.Resolution;
  if (resolution === "Profile") resolution = ultra && (!height || height >= 1440) ? "1440p" : "1080p";
  if (resolution === "Monitor") resolution = height >= 2160 ? "Game" : height >= 1440 ? "1440p" : "1080p";
  if (wide) resolution = "Ultrawide";
  const output = wide ?? sizes[resolution];
  const generator = values.FrameGen === "Off" && values.FrameRate === generatedCap ? "XeSS 2x" : values.FrameGen;
  let up = values.Upscaler;
  if (up === "Profile") up = hw.rtx ? "DLSS" : "FSR";
  if (up === "DLSS" && !hw.rtx) up = "FSR";
  let quality = values.UpscaleQuality;
  if (quality === "Profile") {
    if (ultra && resolution === "1080p") {
      if (values.Upscaler === "Profile" && generator === "Off") up = "Off";
      quality = "Native";
    } else if (ultra && resolution === "1440p") quality = "75%";
    else if (ultra && resolution !== "4K" && resolution !== "Game") quality = "Ultra Quality";
    else quality = profile === "Low end" ? "Performance" : "Quality";
  }
  if (generator !== "Off" && (up === "Off" || up === "Game" ||
      (up === "DLSS" && generator !== "FSR 2x" && generator !== "MV 2x (experimental)"))) {
    if (up === "Off") quality = "Native";
    up = "FSR";
  }
  const advanced = /(?:^|;)\s*(?:VICITY_|JAXE_)?(?:UPSCALER|UPSCALER_SCALE|RESOLUTION|NATIVE_1080|ULTRAWIDE_DLL|FRAME_GENERATION|XESS_FG)\s*=/i.test(values.Extra);
  const seriesS = values.Console?.endsWith("Series S") || ((!values.Console || values.Console === "Profile") && profile === "Low end");
  const native = up === "Off" && resolution === "1080p" && !seriesS;
  // The game's own scaler and advanced switches can pick dimensions at runtime.
  const input = advanced || !output || up === "Game" ? undefined
    : up === "Off" ? (native ? output : undefined) : scaledSize(output, scales[quality] ?? 0.5);
  const selected = advanced || !input ? undefined : outputModes.find(m =>
    m.Resolution === resolution && m.Upscaler === up && (up === "Off" || m.UpscaleQuality === quality))?.Resolution;
  return { input, output, up, quality, selected, generator, advanced };
}
// i18n-ignore-end
