// The settings this launcher shows: the keys, choices and defaults of vicity.ps1
// ($Defaults and its Add-Choice rows), so both launchers read and write the
// same vicity.ini. Labels and help texts are in the language tables (lbl.<key>, help.<key> in locales/*.json; the help
// texts are vicity.ps1's English help table). The choices are the values vicity.ini stores and stay as they are, as in
// vicity.ps1.

import { LANGUAGES, languageLabel, t } from "./i18n";

/** A text of a setting; a setting only the classic launcher shows (UiScale, ...) may have none: then `or`. */
const own = (k: string, or: string) => {
  const v = t(k);
  return v === k ? or : v;
};
/** A setting's name in the picked language. */
export const labelOf = (key: string) => own(`lbl.${key}`, key);
/** A setting's help text in the picked language. */
export const helpOf = (key: string) => own(`help.${key}`, "");

/** The top quality choice is marked with a star in the list; never saved with it. */
export const STAR = "★ ";
export const unstar = (v: string) => v.replace(/^★\s*/, "");

export interface Setting {
  key: string;
  choices?: string[];
  /** Choices drawn as a slider (ordered values). */
  slider?: boolean;
  /** Free text (Advanced switches). */
  text?: boolean;
  /** The choice marked best quality. */
  best?: string;
  /** Shown only when this returns true (hardware-dependent rows). */
  when?: (ctx: Ctx) => boolean;
  /** How a choice is shown, when not as saved (Language: "Español (Spanish)"). */
  show?: (v: string) => string;
}

export interface Ctx {
  vendor: string;
  rtx: boolean;
}

/** A page of settings: its title and line are page.<id>.title / .sub, a group's title group.<id>. */
export interface Page {
  id: string;
  groups: { id: string; rows: Setting[] }[];
}

export const DEFAULTS: Record<string, string> = {
  GameDir: "", Profile: "Auto", Console: "Profile", Resolution: "Profile", Upscaler: "Profile", UpscaleQuality: "Profile",
  FrameRate: "Profile", FrameGen: "Off", AntiLag: "Off", RecordingWorkers: "Auto", CrashFix: "Auto", Compile: "Smooth", ModMenu: "On", Window: "Borderless",
  Controls: "Auto", Overlay: "Off", Intro: "Skip", Ultrawide: "Off", Prompts: "Auto", FirstPerson: "Off", Hdr: "Off",
  FsrVersion: "Auto", RayTracing: "Profile", CrashData: "Off", CrashReports: "Ask", Extra: "", CacheDir: "", Theme: "Ember", Anisotropy: "Auto", Language: "English", StreamBudget: "Auto", Vignette: "Off",
  CompileThreads: "Auto", Multiplayer: "Off", DepthOfField: "Off", Ultimate: "On", Mods: "On",
  D_manual_mip_bias: "Profile",
  D_max_tex_upgrades_per_frame: "Profile",
  D_ped_max_texture_quality: "Profile",
  D_ped_prop_max_texture_quality: "Profile",
  D_vehicle_max_texture_quality: "Profile",
  D_weapon_max_texture_quality: "Profile",
  D_decoration_resolution_shift: "Profile",
  D_pom_quality: "Profile",
  D_tex_lod_scale_global: "Profile",
  D_tex_lod_scale_buildings: "Profile",
  D_tex_lod_scale_objects: "Profile",
  D_tex_lod_scale_hd: "Profile",
  D_tex_lod_scale_orphan_hd: "Profile",
  D_tex_lod_scale_mat_high: "Profile",
  D_tex_lod_scale_mat_med: "Profile",
  D_tex_lod_scale_mat_low: "Profile",
  D_tex_lod_scale_lod: "Profile",
  D_tex_lod_scale_slod1: "Profile",
  D_tex_lod_scale_slod2: "Profile",
  D_tex_lod_scale_slod3: "Profile",
  D_tex_lod_scale_slod4: "Profile",
  D_tessellation: "Profile",
  D_tree_quality: "Profile",
  D_tree_tessellation_enabled: "Profile",
  D_imposter_quality: "Profile",
  D_vehicle_lod_bias: "Profile",
  D_vehicle_hd_count: "Profile",
  D_decal_quality: "Profile",
  D_deepsurface_quality: "Profile",
  D_fur_display_quality: "Profile",
  D_hair_simulation_quality: "Profile",
  D_lighting_quality: "Profile",
  D_local_shadow_quality: "Profile",
  D_directional_screen_space_shadow_quality: "Profile",
  D_shadow_soft_shadows: "Profile",
  D_shadow_grass_shadows: "Profile",
  D_shadow_long_shadows: "Profile",
  D_shadow_particle_shadows: "Profile",
  D_shadow_alpha_shadow_quality: "Profile",
  D_shadow_alpha_tinted_shadows: "Profile",
  D_world_height_shadow_quality: "Profile",
  D_rt_local_shadows: "Profile",
  D_rt_lod_light_shadows: "Profile",
  D_bvh_quality: "Profile",
  D_timecycle_quality: "Profile",
  D_volumetrics_lighting_quality: "Profile",
  D_volumetrics_raymarch_resolution_unclamped: "Profile",
  D_subsurface_scatter_quality: "Profile",
  D_alpha_transmission: "Profile",
  D_mirror_quality: "Profile",
  D_ssro_sample_count: "Profile",
  D_lens_flares_screen_res_div_exponent: "Profile",
  D_map_msaa: "Profile",
  D_water_quality: "Profile",
  D_water_lighting_quality: "Profile",
  D_water_reflection_res_x: "Profile",
  D_water_reflection_res_y: "Profile",
  D_water_reflection_ssr: "Profile",
  D_water_simulation_quality: "Profile",
  D_water_surface_wave_sim_quality: "Profile",
  D_water_tessellation_quality: "Profile",
  D_texture_detail: "Profile", D_texture_streaming_quality: "Profile", D_lod_scale: "Profile", D_grass_lod: "Profile",
  D_small_cull_threshold: "Profile", D_directional_shadow_quality: "Profile", D_reflection_quality: "Profile",
  D_global_illumination_quality: "Profile", D_volumetrics_quality: "Profile", D_particle_quality: "Profile",
  D_hair_gpu_memory_budget: "Profile", D_rt_directional_shadows: "Profile", D_rt_dynamic_shadows: "Profile",
  D_motion_blur: "Profile", D_upscaler_sharpening: "Profile", D_exposure: "Profile",
  DetailPreset: "Profile", RecommendSeen: "",
  D_film_grain: "Profile", D_lens_flares: "Profile", D_fov_third_on_foot: "Profile", D_fov_third_vehicle: "Profile",
  D_fov_first_on_foot: "Profile", D_fov_first_vehicle: "Profile", D_hdr_paper_white: "Profile", D_hdr_peak_nits: "Profile",
};

/** The profile cards: the value saved, and the card's name and line (profile.<id>.name / .line). */
/** The profile cards: the value saved, and the card's name and line (profile.<id>.name / .line). */
export const PROFILES = [
  { key: "Auto", id: "auto" },
  { key: "Low end", id: "low" }, // i18n-ignore: values vicity.ini stores
  { key: "High end", id: "high" }, // i18n-ignore: values vicity.ini stores
  { key: "Ultra", id: "ultra" },
];

const amd = (c: Ctx) => c.vendor === "AMD" || c.vendor === "";
const q5 = ["Profile", "low", "medium", "high", "ultra"];

export const THEMES: Record<string, [string, string]> = {
  Ember: ["#FF802B", "#101013"], Mint: ["#62E7C5", "#0E1115"], Purple: ["#FFA846", "#3A1A5C"], Red: ["#ED1C24", "#161619"], Midnight: ["#38BDF8", "#131A24"],
  Santos: ["#34D399", "#161B19"], Gold: ["#EAB308", "#121216"], Synth: ["#EC4899", "#180E26"], Slate: ["#CBD5E1", "#1C1D21"],
};

export const PAGES: Page[] = [
  {
    id: "graphics",
    groups: [
      { id: "preset", rows: [
        { key: "DetailPreset", choices: ["Profile", "Potato", "Low", "Medium", "High", "Ultra"], best: "Ultra" },
      ] },
      { id: "picture", rows: [
        { key: "Console", choices: ["Profile", "Ultra PC", "Series X", "Series S"], best: "Ultra PC" }, // i18n-ignore: values vicity.ini stores
        // Experimental, not yet seen on screen: offered in its own list, not as a profile's pick.
        { key: "RayTracing", choices: ["Profile", "Off (experimental)"] }, // i18n-ignore: values vicity.ini stores
        { key: "Resolution", choices: ["Profile", "Monitor", "Game", "4K", "1440p", "1080p", "936p", "720p"] },
        { key: "Ultrawide", choices: ["Off", "Auto (this monitor)", "2560x1080 (21:9)", "3440x1440 (21:9)", "3840x1600 (21:9)", "5120x2160 (21:9)", "3840x1080 (32:9)", "5120x1440 (32:9)"] }, // i18n-ignore: values vicity.ini stores
        { key: "Hdr", choices: ["Off", "On"] },
        { key: "Window", choices: ["Borderless", "Fullscreen", "Windowed", "Borderless (No Signal fix)"] }, // i18n-ignore: values vicity.ini stores
        { key: "D_hdr_paper_white", slider: true, choices: ["Profile", "default", "80", "100", "120", "150", "200", "250", "300", "350", "400", "500"] },
        { key: "D_hdr_peak_nits", choices: ["Profile", "default", "400", "600", "800", "1000", "1500", "2000", "4000"] },
      ] },
      { id: "upscaling", rows: [
        { key: "Upscaler", choices: ["Profile", "Game", "DLSS", "FSR", "XeSS", "Off"] },
        { key: "UpscaleQuality", choices: ["Profile", "Native", "Ultra Quality", "75%", "Quality", "Balanced", "Performance", "Ultra Performance"] }, // i18n-ignore: values vicity.ini stores
        { key: "FsrVersion", choices: ["Auto", "4.1 (FSR 4)", "4.0 (FSR 4)", "3.1 (FSR 3)"], when: amd },
      ] },
      { id: "frame-rate", rows: [
        { key: "FrameRate", choices: ["Profile", "30", "40", "45", "50", "60", "75", "90", "120", "Uncapped", "30 game, 60 shown"] },
        { key: "FrameGen", choices: ["Off", "FSR 2x", "MV 2x (experimental)", "XeSS 2x", "XeSS 3x", "XeSS 4x", "XeSS 3x (OptiScaler)", "XeSS 4x (OptiScaler)", "ANR 2x (OptiScaler)", "ANR 3x (OptiScaler)", "ANR 4x (OptiScaler)"] }, // i18n-ignore: values vicity.ini stores
        { key: "AntiLag", choices: ["Off", "On"], when: amd },
      ] },
      { id: "world", rows: [
        { key: "D_texture_detail", choices: ["Profile", "full", "1 level down", "2 levels down"], best: "full" },
        { key: "Anisotropy", choices: ["Auto", "Original", "1x", "2x", "4x", "8x", "16x"], best: "16x" },
        { key: "D_texture_streaming_quality", choices: q5, best: "ultra" },
        { key: "D_lod_scale", choices: ["Profile", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"], best: "1.5" },
        { key: "D_grass_lod", choices: ["Profile", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"], best: "1.5" },
        { key: "D_small_cull_threshold", choices: ["Profile", "0", "0.5", "1", "2", "4"], best: "0" },
      ] },
      { id: "lighting", rows: [
        { key: "D_directional_shadow_quality", choices: q5, best: "ultra" },
        { key: "D_reflection_quality", choices: q5, best: "ultra" },
        { key: "D_global_illumination_quality", choices: ["Profile", "low", "medium", "high"], best: "high" },
        { key: "D_volumetrics_quality", choices: q5, best: "ultra" },
        { key: "D_rt_directional_shadows", choices: q5, best: "ultra" },
        { key: "D_rt_dynamic_shadows", choices: ["Profile", "off", "on"], best: "on" },
      ] },
      { id: "effects", rows: [
        { key: "D_particle_quality", choices: q5, best: "ultra" },
        { key: "D_hair_gpu_memory_budget", choices: q5, best: "ultra" },
        { key: "D_motion_blur", choices: ["Profile", "off", "on"] },
        { key: "Vignette", choices: ["Off", "On"] },
        // Film grain and lens flares: ported from larp (GPL-3.0-or-later), commit be515ff.
        { key: "D_film_grain", choices: ["Profile", "off", "on"] },
        { key: "D_lens_flares", choices: ["Profile", "off", "on"] },
        { key: "DepthOfField", choices: ["Off", "On"] },
        { key: "D_upscaler_sharpening", slider: true, choices: ["Profile", "off", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "1.0"] },
        { key: "D_exposure", slider: true, choices: ["Profile", "-1.0", "-0.75", "-0.5", "-0.25", "0.0", "+0.25", "+0.5", "+0.75", "+1.0"] },
      ] },
      { id: "field-of-view", rows: [
        { key: "D_fov_third_on_foot", slider: true, choices: ["Profile", "default", "80", "85", "90", "95", "100", "105", "110", "115", "120"] },
        { key: "D_fov_third_vehicle", slider: true, choices: ["Profile", "default", "80", "85", "90", "95", "100", "105", "110", "115", "120"] },
        { key: "D_fov_first_on_foot", slider: true, choices: ["Profile", "default", "80", "85", "90", "95", "100", "105", "110", "115", "120"] },
        { key: "D_fov_first_vehicle", slider: true, choices: ["Profile", "default", "80", "85", "90", "95", "100", "105", "110", "115", "120"] },
      ] },
      { id: "detail-advanced-textures", rows: [
        { key: "D_manual_mip_bias", choices: ["Profile", "-2", "-1", "-0.5", "0", "0.5", "1"] },
        { key: "D_max_tex_upgrades_per_frame", choices: ["Profile", "1", "2", "5", "10", "20", "40"] },
        { key: "D_ped_max_texture_quality", choices: q5 },
        { key: "D_ped_prop_max_texture_quality", choices: q5 },
        { key: "D_vehicle_max_texture_quality", choices: q5 },
        { key: "D_weapon_max_texture_quality", choices: q5 },
        { key: "D_decoration_resolution_shift", choices: ["Profile", "0", "1", "2", "3"] },
        { key: "D_pom_quality", choices: q5 },
      ] },
      { id: "texture-distance", rows: [
        { key: "D_tex_lod_scale_global", choices: ["Profile", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"] },
        { key: "D_tex_lod_scale_buildings", choices: ["Profile", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"] },
        { key: "D_tex_lod_scale_objects", choices: ["Profile", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"] },
        { key: "D_tex_lod_scale_hd", choices: ["Profile", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"] },
        { key: "D_tex_lod_scale_orphan_hd", choices: ["Profile", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"] },
        { key: "D_tex_lod_scale_mat_high", choices: ["Profile", "0.0625", "0.125", "0.1875", "0.25", "0.375", "0.5", "1"] },
        { key: "D_tex_lod_scale_mat_med", choices: ["Profile", "0.125", "0.25", "0.375", "0.5", "0.75", "1", "2"] },
        { key: "D_tex_lod_scale_mat_low", choices: ["Profile", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"] },
        { key: "D_tex_lod_scale_lod", choices: ["Profile", "0.5", "1", "1.5", "2", "3", "4", "8"] },
        { key: "D_tex_lod_scale_slod1", choices: ["Profile", "1", "2", "3", "4", "6", "8", "16"] },
        { key: "D_tex_lod_scale_slod2", choices: ["Profile", "2", "4", "6", "8", "12", "16", "32"] },
        { key: "D_tex_lod_scale_slod3", choices: ["Profile", "4", "8", "12", "16", "24", "32", "64"] },
        { key: "D_tex_lod_scale_slod4", choices: ["Profile", "8", "16", "24", "32", "48", "64", "128"] },
      ] },
      { id: "detail-advanced-geometry", rows: [
        { key: "D_tessellation", choices: q5 },
        { key: "D_tree_quality", choices: q5 },
        { key: "D_tree_tessellation_enabled", choices: ["Profile", "off", "on"] },
        { key: "D_imposter_quality", choices: q5 },
        { key: "D_vehicle_lod_bias", choices: ["Profile", "-1", "-0.5", "0", "0.5", "1"] },
        { key: "D_vehicle_hd_count", choices: ["Profile", "0", "1", "2", "3", "4", "6", "8"] },
        { key: "D_decal_quality", choices: q5 },
        { key: "D_deepsurface_quality", choices: q5 },
        { key: "D_fur_display_quality", choices: q5 },
        { key: "D_hair_simulation_quality", choices: q5 },
      ] },
      { id: "detail-advanced-light", rows: [
        { key: "D_lighting_quality", choices: q5 },
        { key: "D_local_shadow_quality", choices: q5 },
        { key: "D_directional_screen_space_shadow_quality", choices: ["Profile", "0", "1", "2", "3"] },
        { key: "D_shadow_soft_shadows", choices: q5 },
        { key: "D_shadow_grass_shadows", choices: q5 },
        { key: "D_shadow_long_shadows", choices: ["Profile", "off", "on"] },
        { key: "D_shadow_particle_shadows", choices: ["Profile", "off", "on"] },
        { key: "D_shadow_alpha_shadow_quality", choices: q5 },
        { key: "D_shadow_alpha_tinted_shadows", choices: ["Profile", "off", "on"] },
        { key: "D_world_height_shadow_quality", choices: ["Profile", "0", "1", "2", "3"] },
        { key: "D_rt_local_shadows", choices: q5 },
        { key: "D_rt_lod_light_shadows", choices: ["Profile", "off", "on"] },
        { key: "D_bvh_quality", choices: q5 },
      ] },
      { id: "detail-advanced-shading", rows: [
        { key: "D_timecycle_quality", choices: q5 },
        { key: "D_volumetrics_lighting_quality", choices: q5 },
        { key: "D_volumetrics_raymarch_resolution_unclamped", choices: ["Profile", "off", "on"] },
        { key: "D_subsurface_scatter_quality", choices: q5 },
        { key: "D_alpha_transmission", choices: q5 },
        { key: "D_mirror_quality", choices: q5 },
        { key: "D_ssro_sample_count", choices: ["Profile", "1", "2", "4", "8"] },
        { key: "D_lens_flares_screen_res_div_exponent", choices: ["Profile", "0", "1", "2", "3", "4"] },
        { key: "D_map_msaa", choices: ["Profile", "off", "on"] },
      ] },
      { id: "detail-advanced-water", rows: [
        { key: "D_water_quality", choices: q5 },
        { key: "D_water_lighting_quality", choices: q5 },
        { key: "D_water_reflection_res_x", choices: ["Profile", "256", "512", "1024", "2048"] },
        { key: "D_water_reflection_res_y", choices: ["Profile", "128", "256", "512", "1024"] },
        { key: "D_water_reflection_ssr", choices: ["Profile", "off", "on"] },
        { key: "D_water_simulation_quality", choices: q5 },
        { key: "D_water_surface_wave_sim_quality", choices: q5 },
        { key: "D_water_tessellation_quality", choices: q5 },
      ] },
    ],
  },
  {
    id: "performance",
    groups: [
      { id: "cache", rows: [
        { key: "Compile", choices: ["Complete", "Smooth"] },
        { key: "CompileThreads", choices: ["Auto", "Max", "Fewer", "Few"] },
      ] },
      { id: "bench", rows: [] },
      { id: "tune", rows: [] },
      { id: "memory-and-stability", rows: [
        { key: "StreamBudget", choices: ["Auto", ...Array.from({ length: 45 }, (_, i) => `${(i + 16) * 100} MB`), "Game's own (6236 MB)"] },
        { key: "CrashFix", choices: ["Auto", "On (all AMD cards)", "Off"], when: amd }, // i18n-ignore: values vicity.ini stores
        { key: "RecordingWorkers", choices: ["Auto", "5", "6", "7", "8"], show: (v) => v === "5" ? t("ui.render.async") : v },
      ] },
    ],
  },
  {
    id: "system",
    groups: [
      { id: "window-and-controls", rows: [
        { key: "Controls", choices: ["Auto", "Mouse and keyboard", "Controller only"] }, // i18n-ignore: values vicity.ini stores
        { key: "Prompts", choices: ["Auto", "Keyboard", "PlayStation", "Xbox"] },
        { key: "FirstPerson", choices: ["Off", "On"] },
        { key: "Intro", choices: ["Skip", "Play"] },
      ] },
      { id: "mods-and-online", rows: [
        { key: "ModMenu", choices: ["Off", "On"] },
        { key: "Mods", choices: ["Off", "On"] },
        { key: "Multiplayer", choices: ["Off", "On"] },
        { key: "Ultimate", choices: ["Off", "On"] },
      ] },
      { id: "shaders-and-diagnostics", rows: [
        { key: "Overlay", choices: ["Off", "On"] },
        { key: "CrashData", choices: ["Off", "On"] },
        { key: "CrashReports", choices: ["Ask", "Always", "Never"] },
      ] },
      { id: "look", rows: [
        { key: "Theme", choices: Object.keys(THEMES) },
        { key: "Language", choices: LANGUAGES.map((l) => l.name), show: languageLabel },
      ] },
      { id: "arguments", rows: [
        { key: "Extra", text: true },
      ] },
    ],
  },
];

/** Settings only the classic launcher shows, with its lists: the settings file (Export / Import Settings) and the
 * profile slots carry them too. */
const CLASSIC_ONLY: Record<string, string[]> = {
  UiScale: ["Auto", "75%", "85%", "100%", "115%", "125%", "150%"],
  AutoHideHelp: ["Off", "On"],
  ShowUltraPill: ["Off", "On"],
};

/** Every setting with a fixed list of choices (`vicity.ps1` `$choices`), the star left off: what a settings file and
 * a profile slot may set. */
export function choiceLists(): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const p of PAGES) for (const g of p.groups) for (const r of g.rows) if (r.choices) out[r.key] = [...r.choices];
  return { ...out, ...CLASSIC_ONLY };
}

export function findSetting(key: string): Setting | undefined {
  for (const p of PAGES) for (const g of p.groups) for (const r of g.rows) if (r.key === key) return r;
  return undefined;
}
