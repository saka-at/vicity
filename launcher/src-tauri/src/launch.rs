//! What a start uses: the engine's environment, its command line, the game's
//! own settings and a one-line summary, from the saved settings and the PC.
//! A port of `vicity.ps1` Get-Launch (and Get-Profile, Get-ThemeHex,
//! Get-UltrawideSize), kept line for line so both launchers start the game the
//! same way; `tests::parity` checks it against the script itself.
//!
//! Comparisons ignore letter case, as PowerShell's `-eq`, `-like` and `-match` do.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::hardware::Hardware;
use crate::settings::Entries;

/// `vicity.ps1` `$Defaults`: the settings a start reads, with their defaults.
pub const DEFAULTS: &[(&str, &str)] = &[
    ("GameDir", ""),
    ("Profile", "Auto"),
    ("Console", "Profile"),
    ("Resolution", "Profile"),
    ("Upscaler", "Profile"),
    ("UpscaleQuality", "Profile"),
    ("FrameRate", "Profile"),
    ("FrameGen", "Off"),
    ("AntiLag", "Off"),
    ("RecordingWorkers", "Auto"),
    ("CrashFix", "Auto"),
    ("Compile", "Smooth"),
    ("ModMenu", "On"),
    ("Window", "Borderless"),
    ("CrashReports", "Ask"),
    ("TesterKey", ""),
    ("AutoHideHelp", "Off"),
    ("ShowUltraPill", "Off"),
    ("Controls", "Auto"),
    ("Overlay", "Off"),
    ("Intro", "Skip"),
    ("Ultrawide", "Off"),
    ("Prompts", "Auto"),
    ("FirstPerson", "Off"),
    ("Hdr", "Off"),
    ("FsrVersion", "Auto"),
    ("RayTracing", "Profile"),
    ("CrashData", "Off"),
    ("Extra", ""),
    ("Shortcut", ""),
    ("CacheDir", ""),
    ("SmoothOnce", ""),
    ("Theme", "Ember"),
    ("Anisotropy", "Auto"),
    ("Language", "English"),
    ("UiScale", "Auto"),
    ("CrashSeen", ""),
    ("StreamBudget", "Auto"),
    ("Vignette", "Off"),
    ("CompileThreads", "Auto"),
    ("Multiplayer", "Off"),
    ("DepthOfField", "Off"),
    ("Ultimate", "On"),
    ("Mods", "On"),
    ("ShaderOptSeen", ""),
    ("D_texture_detail", "Profile"),
    ("D_texture_streaming_quality", "Profile"),
    ("D_lod_scale", "Profile"),
    ("D_grass_lod", "Profile"),
    ("D_small_cull_threshold", "Profile"),
    ("D_directional_shadow_quality", "Profile"),
    ("D_reflection_quality", "Profile"),
    ("D_global_illumination_quality", "Profile"),
    ("D_volumetrics_quality", "Profile"),
    ("D_particle_quality", "Profile"),
    ("D_hair_gpu_memory_budget", "Profile"),
    ("D_rt_directional_shadows", "Profile"),
    ("D_rt_dynamic_shadows", "Profile"),
    ("D_motion_blur", "Profile"),
    ("D_upscaler_sharpening", "Profile"),
    ("D_exposure", "Profile"),
    ("DetailPreset", "Profile"),
    ("RecommendSeen", ""),
    ("D_fov_third_on_foot", "Profile"),
    ("D_fov_third_vehicle", "Profile"),
    ("D_fov_first_on_foot", "Profile"),
    ("D_fov_first_vehicle", "Profile"),
    ("D_film_grain", "Profile"),
    ("D_lens_flares", "Profile"),
    ("D_hdr_paper_white", "Profile"),
    ("D_hdr_peak_nits", "Profile"),
    ("D_manual_mip_bias", "Profile"),
    ("D_max_tex_upgrades_per_frame", "Profile"),
    ("D_ped_max_texture_quality", "Profile"),
    ("D_ped_prop_max_texture_quality", "Profile"),
    ("D_vehicle_max_texture_quality", "Profile"),
    ("D_weapon_max_texture_quality", "Profile"),
    ("D_decoration_resolution_shift", "Profile"),
    ("D_pom_quality", "Profile"),
    ("D_tex_lod_scale_global", "Profile"),
    ("D_tex_lod_scale_buildings", "Profile"),
    ("D_tex_lod_scale_objects", "Profile"),
    ("D_tex_lod_scale_hd", "Profile"),
    ("D_tex_lod_scale_orphan_hd", "Profile"),
    ("D_tex_lod_scale_mat_high", "Profile"),
    ("D_tex_lod_scale_mat_med", "Profile"),
    ("D_tex_lod_scale_mat_low", "Profile"),
    ("D_tex_lod_scale_lod", "Profile"),
    ("D_tex_lod_scale_slod1", "Profile"),
    ("D_tex_lod_scale_slod2", "Profile"),
    ("D_tex_lod_scale_slod3", "Profile"),
    ("D_tex_lod_scale_slod4", "Profile"),
    ("D_tessellation", "Profile"),
    ("D_tree_quality", "Profile"),
    ("D_tree_tessellation_enabled", "Profile"),
    ("D_imposter_quality", "Profile"),
    ("D_vehicle_lod_bias", "Profile"),
    ("D_vehicle_hd_count", "Profile"),
    ("D_decal_quality", "Profile"),
    ("D_deepsurface_quality", "Profile"),
    ("D_fur_display_quality", "Profile"),
    ("D_hair_simulation_quality", "Profile"),
    ("D_lighting_quality", "Profile"),
    ("D_local_shadow_quality", "Profile"),
    ("D_directional_screen_space_shadow_quality", "Profile"),
    ("D_shadow_soft_shadows", "Profile"),
    ("D_shadow_grass_shadows", "Profile"),
    ("D_shadow_long_shadows", "Profile"),
    ("D_shadow_particle_shadows", "Profile"),
    ("D_shadow_alpha_shadow_quality", "Profile"),
    ("D_shadow_alpha_tinted_shadows", "Profile"),
    ("D_world_height_shadow_quality", "Profile"),
    ("D_rt_local_shadows", "Profile"),
    ("D_rt_lod_light_shadows", "Profile"),
    ("D_bvh_quality", "Profile"),
    ("D_timecycle_quality", "Profile"),
    ("D_volumetrics_lighting_quality", "Profile"),
    ("D_volumetrics_raymarch_resolution_unclamped", "Profile"),
    ("D_subsurface_scatter_quality", "Profile"),
    ("D_alpha_transmission", "Profile"),
    ("D_mirror_quality", "Profile"),
    ("D_ssro_sample_count", "Profile"),
    ("D_lens_flares_screen_res_div_exponent", "Profile"),
    ("D_map_msaa", "Profile"),
    ("D_water_quality", "Profile"),
    ("D_water_lighting_quality", "Profile"),
    ("D_water_reflection_res_x", "Profile"),
    ("D_water_reflection_res_y", "Profile"),
    ("D_water_reflection_ssr", "Profile"),
    ("D_water_simulation_quality", "Profile"),
    ("D_water_surface_wave_sim_quality", "Profile"),
    ("D_water_tessellation_quality", "Profile"),
];

/// Opt-in Detail controls. The benchmark can reset these independently of the preset.
pub const ADVANCED_DETAIL: &[&str] = &[
    "D_manual_mip_bias",
    "D_max_tex_upgrades_per_frame",
    "D_ped_max_texture_quality",
    "D_ped_prop_max_texture_quality",
    "D_vehicle_max_texture_quality",
    "D_weapon_max_texture_quality",
    "D_decoration_resolution_shift",
    "D_pom_quality",
    "D_tex_lod_scale_global",
    "D_tex_lod_scale_buildings",
    "D_tex_lod_scale_objects",
    "D_tex_lod_scale_hd",
    "D_tex_lod_scale_orphan_hd",
    "D_tex_lod_scale_mat_high",
    "D_tex_lod_scale_mat_med",
    "D_tex_lod_scale_mat_low",
    "D_tex_lod_scale_lod",
    "D_tex_lod_scale_slod1",
    "D_tex_lod_scale_slod2",
    "D_tex_lod_scale_slod3",
    "D_tex_lod_scale_slod4",
    "D_tessellation",
    "D_tree_quality",
    "D_tree_tessellation_enabled",
    "D_imposter_quality",
    "D_vehicle_lod_bias",
    "D_vehicle_hd_count",
    "D_decal_quality",
    "D_deepsurface_quality",
    "D_fur_display_quality",
    "D_hair_simulation_quality",
    "D_lighting_quality",
    "D_local_shadow_quality",
    "D_directional_screen_space_shadow_quality",
    "D_shadow_soft_shadows",
    "D_shadow_grass_shadows",
    "D_shadow_long_shadows",
    "D_shadow_particle_shadows",
    "D_shadow_alpha_shadow_quality",
    "D_shadow_alpha_tinted_shadows",
    "D_world_height_shadow_quality",
    "D_rt_local_shadows",
    "D_rt_lod_light_shadows",
    "D_bvh_quality",
    "D_timecycle_quality",
    "D_volumetrics_lighting_quality",
    "D_volumetrics_raymarch_resolution_unclamped",
    "D_subsurface_scatter_quality",
    "D_alpha_transmission",
    "D_mirror_quality",
    "D_ssro_sample_count",
    "D_lens_flares_screen_res_div_exponent",
    "D_map_msaa",
    "D_water_quality",
    "D_water_lighting_quality",
    "D_water_reflection_res_x",
    "D_water_reflection_res_y",
    "D_water_reflection_ssr",
    "D_water_simulation_quality",
    "D_water_surface_wave_sim_quality",
    "D_water_tessellation_quality",
];

/// The settings as `vicity.ps1` Load-Settings holds them: every default, with
/// the file's value over it for the keys it knows (others are not read).
#[derive(Clone, Debug)]
pub struct Settings(Vec<(String, String)>);

impl Settings {
    pub fn from_entries(entries: &Entries) -> Self {
        let mut s: Vec<(String, String)> = DEFAULTS
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        for (k, v) in entries {
            if let Some(slot) = s.iter_mut().find(|(sk, _)| sk.eq_ignore_ascii_case(k)) {
                slot.1 = v.clone();
            }
        }
        Settings(s)
    }

    pub fn get(&self, k: &str) -> &str {
        self.0
            .iter()
            .find(|(sk, _)| sk.eq_ignore_ascii_case(k))
            .map_or("", |(_, v)| v.as_str())
    }

    pub fn set(&mut self, k: &str, v: &str) {
        if let Some(slot) = self.0.iter_mut().find(|(sk, _)| sk.eq_ignore_ascii_case(k)) {
            slot.1 = v.to_owned();
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

/// An ordered map with keys compared without letter case (PowerShell's
/// `[ordered]@{}`): the engine's environment.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Env(pub Vec<(String, String)>);

impl Env {
    pub fn set(&mut self, k: &str, v: impl Into<String>) {
        let v = v.into();
        if let Some(slot) = self.0.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
            slot.1 = v;
        } else {
            self.0.push((k.to_owned(), v));
        }
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(ek, _)| ek.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    }
    /// The value, or "" (as PowerShell reads a missing key).
    pub fn val(&self, k: &str) -> &str {
        self.get(k).unwrap_or("")
    }
    pub fn remove(&mut self, k: &str) {
        self.0.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Opti {
    /// "xefg" (XeSS frame generation with OptiScaler's count) or "anr".
    pub mode: String,
    pub count: u32,
    pub upscaler: String,
    pub fsr31: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub profile: String,
    pub env: Env,
    pub cmd: Vec<String>,
    pub game: BTreeMap<String, String>,
    pub summary: String,
    pub opti: Option<Opti>,
}

/// What a plan reads beyond the settings and the card.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    pub monitor_width: u32,
    pub monitor_height: u32,
    /// The primary display's refresh in Hz (0: not known), for frame generation's note.
    pub monitor_hz: u32,
    /// The primary display's height in pixels, its current mode (0: not known): for the sizes picked by the
    /// monitor's height (Monitor, Ultra), which display scaling must not lower.
    pub mode_height: u32,
    /// `version.txt` as it is (VICITY_RELEASE).
    pub release: String,
    /// Where the ultrawide mod is (VICITY_ULTRAWIDE_DLL).
    pub ultrawide_dll: String,
}

fn is(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn starts(a: &str, prefix: &str) -> bool {
    a.len() >= prefix.len()
        && a.is_char_boundary(prefix.len())
        && a[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// The game's AMD workarounds the AMD crash fix sets (each `0` or `1`; unset, the game picks by card).
const AMD_FIXES: [&str; 3] = [
    "VICITY_HEAP_FIRST_LANE",
    "VICITY_NO_LIVE_QUADS",
    "VICITY_COHERENT_VIEWS",
];

/// Whether the graphics card is AMD's, by its name (`-match 'AMD|Radeon'` in vicity.ps1).
fn is_amd(gpu: &str) -> bool {
    let up = gpu.to_ascii_uppercase();
    up.contains("AMD") || up.contains("RADEON")
}

/// `Remove-Star`: the Detail page's star before the top quality choice.
pub fn unstar(v: &str) -> &str {
    v.strip_prefix('\u{2605}').map_or(v, str::trim_start)
}

/// The game's own graphics settings a profile writes (`$GameKeys`).
pub const GAME_KEYS: &[&str] = &[
    "texture_detail",
    "lod_scale",
    "grass_lod",
    "small_cull_threshold",
    "volumetrics_quality",
    "directional_shadow_quality",
    "reflection_quality",
    "particle_quality",
    "hair_gpu_memory_budget",
    "texture_streaming_quality",
    "rt_directional_shadows",
    "rt_local_shadows",
    "rt_lod_light_shadows",
    "rt_dynamic_shadows",
    "bvh_quality",
    "global_illumination_quality",
    "motion_blur",
    "upscaler_sharpening",
    "taa",
];

/// Low end (`$LowGame`): what lowered memory and GPU time on 8 GB cards.
const LOW_GAME: &[(&str, &str)] = &[
    ("texture_detail", "1 level down"),
    ("lod_scale", "0.5"),
    ("grass_lod", "0.25"),
    ("small_cull_threshold", "2"),
    ("volumetrics_quality", "low"),
    ("directional_shadow_quality", "low"),
    ("reflection_quality", "low"),
    ("particle_quality", "low"),
    ("hair_gpu_memory_budget", "low"),
    ("texture_streaming_quality", "low"),
    ("global_illumination_quality", "medium"),
];

/// Ultra (`$UltraGame`): every Detail setting at its top safe value.
const ULTRA_GAME: &[(&str, &str)] = &[
    ("texture_detail", "full"),
    ("lod_scale", "1.5"),
    ("grass_lod", "1.5"),
    ("small_cull_threshold", "0"),
    ("rt_dynamic_shadows", "on"),
    ("texture_streaming_quality", "ultra"),
    ("directional_shadow_quality", "ultra"),
    ("reflection_quality", "ultra"),
    ("volumetrics_quality", "ultra"),
    ("particle_quality", "ultra"),
    ("hair_gpu_memory_budget", "ultra"),
    ("rt_directional_shadows", "ultra"),
    ("global_illumination_quality", "high"),
];

/// The Detail page's presets, potato to ultra (`$PresetGame`): each the whole
/// set of the game's own settings in place of the profile's; `default` for a key
/// it leaves out. Every key is one of [`GAME_KEYS`], so leaving a preset writes
/// the title's own value back. Low is Low end's and Ultra is Ultra's, High the
/// title's own (High end); Potato and Medium are the steps between. Ray-tracing
/// structures at low from Potato to Medium and sun ray-traced shadows never below
/// medium are ported from larp DropItLikeItsHot (GPL-3.0-or-later; its 1.2.3:
/// 32.8 fps and 3.2 long frames a minute against 28.8 and 10.3, RTX 5080 at
/// 1440p); the five steps follow VIctory-xmem's presets (GPL-3.0-or-later).
pub const DETAIL_PRESETS: &[(&str, &[(&str, &str)])] = &[
    ("Potato", POTATO_GAME),
    ("Low", LOW_PRESET),
    ("Medium", MEDIUM_GAME),
    ("High", &[]),
    ("Ultra", ULTRA_GAME),
];

/// Potato: Low end's, textures two levels down, small objects culled sooner (the
/// Tune's last world step: world detail 0.5, grass 0.25, small objects 4).
const POTATO_GAME: &[(&str, &str)] = &[
    ("texture_detail", "2 levels down"),
    ("lod_scale", "0.5"),
    ("grass_lod", "0.25"),
    ("small_cull_threshold", "4"),
    ("volumetrics_quality", "low"),
    ("directional_shadow_quality", "low"),
    ("reflection_quality", "low"),
    ("particle_quality", "low"),
    ("hair_gpu_memory_budget", "low"),
    ("texture_streaming_quality", "low"),
    ("global_illumination_quality", "medium"),
    ("rt_directional_shadows", "medium"),
    ("bvh_quality", "low"),
];

/// Low: Low end's ([`LOW_GAME`]), ray-tracing structures at low.
const LOW_PRESET: &[(&str, &str)] = &[
    ("texture_detail", "1 level down"),
    ("lod_scale", "0.5"),
    ("grass_lod", "0.25"),
    ("small_cull_threshold", "2"),
    ("volumetrics_quality", "low"),
    ("directional_shadow_quality", "low"),
    ("reflection_quality", "low"),
    ("particle_quality", "low"),
    ("hair_gpu_memory_budget", "low"),
    ("texture_streaming_quality", "low"),
    ("global_illumination_quality", "medium"),
    ("bvh_quality", "low"),
];

/// Medium: full textures, the rest a step under the title's own.
const MEDIUM_GAME: &[(&str, &str)] = &[
    ("texture_detail", "full"),
    ("lod_scale", "0.75"),
    ("grass_lod", "0.5"),
    ("small_cull_threshold", "1"),
    ("volumetrics_quality", "medium"),
    ("directional_shadow_quality", "medium"),
    ("reflection_quality", "medium"),
    ("particle_quality", "medium"),
    ("hair_gpu_memory_budget", "medium"),
    ("texture_streaming_quality", "medium"),
    ("global_illumination_quality", "medium"),
    ("bvh_quality", "low"),
];

/// The preset a `DetailPreset` value names (any case, the star dropped); `None`
/// for Profile and anything else.
pub fn detail_preset(v: &str) -> Option<&'static [(&'static str, &'static str)]> {
    let v = unstar(v);
    DETAIL_PRESETS
        .iter()
        .find(|(n, _)| is(n, v))
        .map(|(_, t)| *t)
}

fn lookup(table: &[(&str, &'static str)], k: &str) -> Option<&'static str> {
    table.iter().find(|(tk, _)| *tk == k).map(|(_, v)| *v)
}

/// `Get-ThemeHex`: accent and background of a skin (Ember for an unknown one).
pub fn theme_hex(name: &str) -> (&'static str, &'static str) {
    const T: &[(&str, &str, &str)] = &[
        ("Ember", "#FF802B", "#101013"),
        ("Purple", "#FFA846", "#3A1A5C"),
        ("Red", "#ED1C24", "#161619"),
        ("Midnight", "#38BDF8", "#131A24"),
        ("Santos", "#34D399", "#161B19"),
        ("Gold", "#EAB308", "#121216"),
        ("Synth", "#EC4899", "#180E26"),
        ("Slate", "#CBD5E1", "#1C1D21"),
        ("Mint", "#62E7C5", "#0E1115"),
    ];
    let t = T.iter().find(|t| is(t.0, name)).unwrap_or(&T[0]);
    (t.1, t.2)
}

/// `Get-Profile`: Auto follows the PC (never Ultra); any other pick stays.
pub fn profile(hw: &Hardware, s: &Settings) -> String {
    let p = s.get("Profile");
    if !is(p, "Auto") {
        return p.to_owned();
    }
    if hw.vram_gb < 12 || hw.ram_gb < 24 {
        "Low end".into() // i18n-ignore: a setting's value (checked against vicity.ps1)
    } else {
        "High end".into() // i18n-ignore: a setting's value (checked against vicity.ps1)
    }
}

/// `Get-UltrawideSize`: "WxH" for the pick (Auto: the monitor's, if wider than 1.85:1).
pub fn ultrawide_size(pick: &str, ctx: &Ctx) -> Option<String> {
    if is(pick, "Off") {
        return None;
    }
    if starts(pick, "Auto") {
        if ctx.monitor_height == 0
            || f64::from(ctx.monitor_width) / f64::from(ctx.monitor_height) <= 1.85
        {
            return None;
        }
        return Some(format!("{}x{}", ctx.monitor_width, ctx.monitor_height));
    }
    let first = pick.split(' ').next().unwrap_or_default();
    (!first.is_empty()).then(|| first.to_owned())
}

/// The engine's own frame generation from the game's motion vectors (any card), marked experimental.
const MV_2X: &str = "MV 2x (experimental)"; // i18n-ignore: a setting's value (checked against vicity.ps1)

/// "XeSS 3x (OptiScaler)" -> 3: the digit in `<prefix> <d>x<suffix>`.
fn fg_count(pick: &str, prefix: &str, suffix: &str) -> Option<u32> {
    let head = format!("{prefix} ");
    if !starts(pick, &head) {
        return None;
    }
    let rest = &pick[head.len()..];
    let mut ch = rest.chars();
    let d = ch.next()?.to_digit(10)?;
    let tail = ch.as_str();
    let want = format!("x{suffix}");
    is(tail, &want).then_some(d)
}

/// A display shows at most its refresh: the engine holds the game to refresh / multiplier while frame generation
/// presents (`vicity-gpu`'s `fgrate`; `VICITY_FG_REFRESH_CAP=0` off), so 2x on 60 Hz runs the game at 30 and shows 60.
/// The summary's note when that applies: frame generation picked, the refresh known and the frame-rate cap (`rate`,
/// none: uncapped) above refresh / multiplier.
fn refresh_note(fg_pick: &str, rate: &str, switch: &str, hz: u32) -> Option<String> {
    let n = if is(fg_pick, "FSR 2x") {
        2
    } else {
        fg_count(fg_pick, "XeSS", "")
            .or_else(|| fg_count(fg_pick, "XeSS", " (OptiScaler)"))
            .or_else(|| fg_count(fg_pick, "ANR", " (OptiScaler)"))?
    };
    let n = u64::from(n);
    // The refresh in millihertz as the engine takes it: 59, 119 and the like are the 1000/1001 rates (59.94 Hz).
    let mhz = match u64::from(hz) {
        0 | 1 => return None,
        h @ (23 | 29 | 47 | 59 | 71 | 89 | 119 | 143 | 239) => ((h + 1) * 1_000_000).div_ceil(1001),
        h => h * 1000,
    };
    if n < 2 {
        return None;
    }
    // The cap as the engine reads it (a whole number, `+` allowed, 1 to 1000); anything else: none.
    let digits = rate.trim();
    let digits = digits.strip_prefix('+').unwrap_or(digits);
    let rate = if (1..=9).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        digits
            .parse::<u64>()
            .ok()
            .filter(|r| (1..=1000).contains(r))
    } else {
        None
    };
    // Held as the engine holds (`frame.rs`'s `under_cap`): n / refresh longer than 1 / rate by more than a 500th.
    if rate.is_some_and(|r| r * n * 500_000 <= mhz * 501) {
        return None;
    }
    let shown_hz = (mhz + 500) / 1000;
    Some(
        if ["0", "off", "false"].iter().any(|v| is(switch.trim(), v)) {
            format!(", no refresh cap ({shown_hz} Hz display)") // i18n-ignore: the summary (checked against vicity.ps1)
        } else {
            format!(
                ", game held to {} fps on this {shown_hz} Hz display", // i18n-ignore: the summary (checked against vicity.ps1)
                (mhz / n + 500) / 1000
            )
        },
    )
}

/// The engine's name of an Advanced switch typed as `NAME`, `VICITY_NAME` or `JAXE_NAME` (its name before the
/// rename to ViCity), in any letter case: `VICITY_NAME` (`Get-SwitchName`). The field passes no other variable
/// through, so every name gets the prefix. None for a prefix with nothing after it.
pub fn switch_name(k: &str) -> Option<String> {
    let k = k.to_ascii_uppercase();
    let rest = k
        .strip_prefix("VICITY_")
        .or_else(|| k.strip_prefix("JAXE_"))
        .unwrap_or(&k);
    (!rest.is_empty()).then(|| format!("VICITY_{rest}"))
}

/// One Advanced switch, `<name>=value` with a name of ASCII letters, digits and `_`: the engine's name and the value.
fn switch(kv: &str) -> Option<(String, &str)> {
    let kv = kv.trim();
    let (k, v) = kv.split_once('=')?;
    if k.is_empty()
        || !k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        || v.contains('\n')
    {
        return None;
    }
    Some((switch_name(k)?, v.trim()))
}

/// Whether an entry of the switches sets `VICITY_INPUT_SCRIPT` (the Tune benchmark's scripted pad presses).
pub fn is_input_script(kv: &str) -> bool {
    switch(kv).is_some_and(|(k, _)| k == "VICITY_INPUT_SCRIPT")
}

/// The variables that move the scene: the output size, the upscaler and its scale, the native 1080p scene and the
/// ultrawide mod.
const SCENE_KEYS: [&str; 5] = [
    "VICITY_RESOLUTION",
    "VICITY_UPSCALER",
    "VICITY_UPSCALER_SCALE",
    "VICITY_NATIVE_1080",
    "VICITY_ULTRAWIDE_DLL",
];

/// Whether the Advanced switches name a variable that moves the scene (`SCENE_KEYS`), in any spelling they take and
/// with any value: an empty one removes the variable.
fn switches_move_scene(extra: &str) -> bool {
    extra
        .split(';')
        .filter_map(switch)
        .any(|(k, _)| SCENE_KEYS.contains(&k.as_str()))
}

/// The scene's size in pixels as the plan so far asks for it: the output size it sets (`VICITY_RESOLUTION`; none for
/// the game's own size or an ultrawide one) times our upscaler's scale on each side, or the output size itself with
/// the upscaler Off in Series X mode (the engine renders the scene at the output size there: `use_native_scene` in
/// apps/vicity/src/hooks.rs). None where the launcher does not know it: the game's own upscaler, Off in Series S mode,
/// our upscaler at the game's quality (no scale set), and Advanced switches (`extra`, applied after this and read by
/// the engine) that name a variable moving the scene.
fn scene_pixels(e: &Env, up: &str, console: &str, extra: &str) -> Option<f64> {
    if switches_move_scene(extra) {
        return None;
    }
    let (w, h) = e.get("VICITY_RESOLUTION")?.split_once('x')?;
    let (w, h): (f64, f64) = (w.parse().ok()?, h.parse().ok()?);
    let scale: f64 = if ["dlss", "fsr", "xess"]
        .iter()
        .any(|u| is(e.val("VICITY_UPSCALER"), u))
    {
        e.get("VICITY_UPSCALER_SCALE")?.parse().ok()?
    } else if is(up, "Off") && !is(console, "Series S") {
        1.0
    } else {
        return None;
    };
    Some((w * scale) * (h * scale))
}

/// `Get-Launch`.
pub fn plan(hw: &Hardware, s: &Settings, ctx: &Ctx) -> Plan {
    let prof = profile(hw, s);
    let low = is(&prof, "Low end"); // i18n-ignore: a setting's value (checked against vicity.ps1)
    let ultra = is(&prof, "Ultra");
    let mut e = Env::default();
    let mut opti = None;
    let mut game: BTreeMap<String, String> = BTreeMap::new();
    // A Detail preset in place of the profile's detail.
    let preset = detail_preset(s.get("DetailPreset"));
    for &k in GAME_KEYS {
        let v = if let Some(t) = preset {
            lookup(t, k).unwrap_or("default")
        } else if ultra && let Some(v) = lookup(ULTRA_GAME, k) {
            v
        } else if low && let Some(v) = lookup(LOW_GAME, k) {
            v
        } else {
            "default"
        };
        game.insert(k.to_owned(), v.to_owned());
    }
    // The Detail page's picks over the profile's; motion blur off by default.
    game.insert("motion_blur".into(), "off".into());
    for (k, v) in s.iter() {
        if starts(k, "D_") && !v.is_empty() && !is(v, "Profile") {
            game.insert(k[2..].to_owned(), unstar(v).to_owned());
        }
    }
    // A manual limit is independent of texture resolution and presets. Advanced
    // switches still apply last. Unknown saved values behave like Auto.
    let af = unstar(s.get("Anisotropy"));
    if is(af, "Original") {
        e.set("VICITY_ANISOTROPY", "0");
    } else if let Some(level) = af
        .strip_suffix(['x', 'X'])
        .filter(|n| matches!(*n, "1" | "2" | "4" | "8" | "16"))
    {
        e.set("VICITY_ANISOTROPY", level);
    } else if (preset == Some(ULTRA_GAME) || (preset.is_none() && ultra))
        && game.get("texture_detail").is_some_and(|t| is(t, "full"))
    {
        e.set("VICITY_ANISOTROPY", "16");
    }
    let pick = |v: &str, hi: &str, lo: &str| -> String {
        if is(v, "Profile") {
            if low { lo.into() } else { hi.into() }
        } else {
            v.into()
        }
    };
    let mut console = unstar(&pick(s.get("Console"), "Series X", "Series S")).to_owned();
    // i18n-ignore-start: setting values (checked against vicity.ps1)
    if is(&console, "Ultra PC") {
        console = "Series X".into();
    }
    // i18n-ignore-end
    let rate = pick(s.get("FrameRate"), "60", "60");
    let mut res = pick(s.get("Resolution"), "1080p", "1080p");
    // The monitor's height in pixels: its mode's, else what Windows says (scaled under display scaling).
    let screen_h = if ctx.mode_height > 0 {
        ctx.mode_height
    } else {
        ctx.monitor_height
    };
    // Ultra: 1440p where the monitor shows it, else 1080p (1440p for a 1080p monitor drew 1.78x its pixels for
    // nothing). A monitor not read keeps 1440p.
    if ultra && is(s.get("Resolution"), "Profile") {
        res = if screen_h == 0 || screen_h >= 1440 {
            "1440p"
        } else {
            "1080p"
        }
        .into();
    }
    if is(&res, "Monitor") {
        let h = screen_h;
        res = if h >= 2160 {
            "Game"
        } else if h >= 1440 {
            "1440p"
        } else {
            "1080p"
        }
        .into();
    }
    let mut up = pick(s.get("Upscaler"), "FSR", "FSR");
    if is(s.get("Upscaler"), "Profile") && hw.rtx {
        up = "DLSS".into();
    }
    if is(&up, "DLSS") && !hw.rtx {
        up = "FSR".into();
    }
    let mut uq = pick(s.get("UpscaleQuality"), "Quality", "Performance");
    let fg30 = is(&rate, "30 game, 60 shown");
    e.set(
        "VICITY_FRAME_RATE",
        if is(&rate, "Uncapped") {
            "0".to_owned()
        } else if fg30 {
            "30".to_owned()
        } else {
            rate.clone()
        },
    );
    let fg_pick = if fg30 && is(s.get("FrameGen"), "Off") {
        "XeSS 2x".to_owned()
    } else {
        s.get("FrameGen").to_owned()
    };
    if let Some(uw) = ultrawide_size(s.get("Ultrawide"), ctx) {
        e.set("VICITY_ULTRAWIDE_DLL", ctx.ultrawide_dll.clone());
        res = format!("{uw} ultrawide");
    } else if !is(&res, "Game") {
        let r = match res.to_ascii_lowercase().as_str() {
            "4k" => "3840x2160",
            "1440p" => "2560x1440",
            "936p" => "1664x936",
            "720p" => "1280x720",
            _ => "1920x1080",
        };
        e.set("VICITY_RESOLUTION", r);
    }
    // Ultra's automatic 16:9 paths. Keep explicit choices, including native
    // AA with a selected upscaler. A frame generator needs its input pass.
    if ultra && is(s.get("UpscaleQuality"), "Profile") {
        uq = if is(&res, "1080p") {
            if is(s.get("Upscaler"), "Profile") && is(&fg_pick, "Off") {
                up = "Off".into();
            }
            "Native"
        } else if is(&res, "1440p") {
            "75%"
        } else if is(&res, "4K") || is(&res, "Game") {
            "Quality"
        } else {
            "Ultra Quality" // i18n-ignore: setting value
        }
        .into();
    }
    if ["DLSS", "FSR", "XeSS"].iter().any(|u| is(&up, u)) {
        e.set("VICITY_UPSCALER", up.to_lowercase());
        if !is(&uq, "Game") {
            let scale = match uq.to_ascii_lowercase().as_str() {
                "native" => "1.0",
                "ultra quality" => "0.77",
                "75%" => "0.75",
                "quality" => "0.6667",
                "balanced" => "0.58",
                "ultra performance" => "0.3333",
                _ => "0.5",
            };
            e.set("VICITY_UPSCALER_SCALE", scale);
        }
    } else {
        e.set("VICITY_UPSCALER", "off");
    }
    game.insert(
        "scaling_mode".into(),
        if is(&up, "Off") { "1/1" } else { "default" }.into(),
    );
    game.insert("taa".into(), "default".into());
    let fg_ups: &[&str] = if is(&fg_pick, "FSR 2x") || is(&fg_pick, MV_2X) {
        &["dlss", "fsr", "xess"]
    } else {
        &["fsr", "xess"]
    };
    if !is(&fg_pick, "Off") && !fg_ups.iter().any(|u| is(e.val("VICITY_UPSCALER"), u)) {
        let native = is(&up, "Off");
        e.set("VICITY_UPSCALER", "fsr");
        up = "FSR".into();
        if native {
            e.set("VICITY_UPSCALER_SCALE", "1.0");
            uq = "Native".into();
        }
    }
    // Off and Game both disable the host upscaler. Only native Full HD
    // overrides the title's own fixed two-thirds scene scale.
    if is(&up, "Off") && is(&res, "1080p") && is(&console, "Series X") {
        e.set("VICITY_NATIVE_1080", "1");
    }
    if is(&fg_pick, "Off") || starts(&fg_pick, "XeSS") {
        game.insert("frame_generation".into(), "off".into());
    }
    let fsr31 = starts(s.get("FsrVersion"), "3.1") && hw.family == "RDNA4";
    if is(&fg_pick, "FSR 2x") {
        e.set("VICITY_FRAME_GENERATION", "2x");
        e.set("VICITY_FRAME_GENERATOR", "fsr");
        game.insert("frame_generation".into(), "2x".into());
        game.insert("frame_generator".into(), "fsr".into());
        if hw.family != "RDNA4" {
            e.set("VICITY_FSR_FG_VERSION", "3.1");
        }
    } else if is(&fg_pick, MV_2X) {
        // The engine's own frame generation from the game's motion vectors and depth, on any card
        // (crates/vicity-gpu/src/mvfg.rs); experimental, 2x only.
        e.set("VICITY_FRAME_GENERATION", "2x");
        e.set("VICITY_FRAME_GENERATOR", "mv");
        game.insert("frame_generation".into(), "2x".into());
        game.insert("frame_generator".into(), "mv".into());
    } else if let Some(n) = fg_count(&fg_pick, "XeSS", " (OptiScaler)") {
        e.set("VICITY_XESS_FG", n.to_string());
        e.set("VICITY_XESS_FG_UNCAPPED", "1");
        opti = Some(Opti {
            mode: "xefg".into(),
            count: n,
            upscaler: e.val("VICITY_UPSCALER").to_owned(),
            fsr31,
        });
    } else if let Some(n) = fg_count(&fg_pick, "ANR", " (OptiScaler)") {
        e.set("VICITY_FRAME_GENERATION", format!("{n}x"));
        e.set("VICITY_FRAME_GENERATOR", "dlss");
        game.insert("frame_generation".into(), format!("{n}x"));
        game.insert("frame_generator".into(), "dlss".into());
        e.set("VICITY_REFLEX", "off");
        e.set("VICITY_FG_LABEL", "ANR");
        opti = Some(Opti {
            mode: "anr".into(),
            count: n,
            upscaler: e.val("VICITY_UPSCALER").to_owned(),
            fsr31,
        });
    } else if let Some(n) = fg_count(&fg_pick, "XeSS", "") {
        e.set("VICITY_XESS_FG", n.to_string());
    }
    let fv = s.get("FsrVersion");
    let fb = fv.as_bytes();
    if fb.len() >= 3 && fb[0].is_ascii_digit() && fb[1] == b'.' && fb[2].is_ascii_digit() {
        e.set("VICITY_FSR_VERSION", &fv[..3]);
        if is(e.val("VICITY_FRAME_GENERATOR"), "fsr") {
            e.set("VICITY_FSR_FG_VERSION", &fv[..3]);
        }
    }
    let window = s.get("Window");
    if starts(window, "Borderless (") {
        e.set("VICITY_DISPLAY_MODE", "borderless");
        e.set("VICITY_BORDERLESS_SHORT", "1");
        e.set("VICITY_NO_TEARING", "1");
    } else {
        e.set("VICITY_DISPLAY_MODE", window.to_lowercase());
    }
    e.set(
        "VICITY_BORDERLESS",
        if is(window, "Windowed") { "0" } else { "1" },
    );
    // i18n-ignore-start: setting values (checked against vicity.ps1)
    let controls = s.get("Controls");
    e.set(
        "VICITY_CONTROLS",
        if is(controls, "Mouse and keyboard") {
            "mnk"
        } else if is(controls, "Controller only") {
            "pad"
        } else {
            "auto"
        },
    );
    if is(controls, "Controller only") {
        e.set("VICITY_MNK", "0");
    }
    let prompts = s.get("Prompts");
    if is(prompts, "Keyboard") {
        e.set("VICITY_PROMPTS", "keys");
    } else if is(prompts, "PlayStation") {
        e.set("VICITY_PROMPTS", "playstation");
    } else if is(prompts, "Xbox") {
        e.set("VICITY_PROMPTS", "xbox");
    } else if is(controls, "Mouse and keyboard") {
        e.set("VICITY_PROMPTS", "keys");
    }
    if is(s.get("AntiLag"), "On") && (is(&fg_pick, "Off") || is(&fg_pick, "FSR 2x")) {
        e.set("VICITY_ANTILAG2", "1");
    }
    // Five threads keep the game's async compute path. Auto leaves the count to the engine (8 on CPUs with more than
    // 12 logical processors, else the title's 5; apps/vicity/src/subrender.rs), except on an AMD RDNA4 card (the
    // same test as the shader options below) whose scene is known and at least 1920x1080 pixels (scene_pixels, from
    // the size, upscaler and frame generation code above): 5 there. The game's own size, an ultrawide size, Advanced
    // switches that move the scene (applied below, where this rule cannot see their result) and the other cases
    // scene_pixels does not know keep the engine's choice. RX 9070 XT with a Ryzen 7 9800X3D (16 logical processors;
    // the only CPU measured), Ultra, gate runs with draw count as a covariate (engine c82eefd, VICITY_SHADER_OPT
    // 487679 or 1011967), 8 against 5 threads: +0.86 ms a frame with a 2560x1440 native scene (se 0.31) and +0.60 ms
    // with 1920x1080 native (se 0.04), both GPU-bound (as is 4K with FSR Quality, a 2560x1440 scene); no difference
    // in the 2560x1440 city scenario; but -1.28 ms (se 0.78) where the CPU limits, 1920x1080 with FSR Ultra
    // Performance (a 640x360 scene: about 53.4 fps with 8, 48.1 with 5, 1% lows about 42 and 38). Other cards
    // (NVIDIA, Intel, other AMD generations) are not measured. A count picked by hand and Extra still win.
    let rdna4 = is_amd(&hw.gpu) && hw.family == "RDNA4";
    let workers = s.get("RecordingWorkers");
    if matches!(workers, "5" | "6" | "7" | "8") {
        e.set("VICITY_SUBRENDER_WORKERS", workers);
    } else if rdna4
        && scene_pixels(&e, &up, &console, s.get("Extra")).is_some_and(|px| px >= 1920.0 * 1080.0)
    {
        e.set("VICITY_SUBRENDER_WORKERS", "5");
    }
    // AMD crash fix, on an AMD card only: the game's three AMD workarounds (AMD_FIXES), whose defaults it picks by
    // card (the first on every AMD card, the other two on every AMD card outside Wine), and exact mesh counts. Auto:
    // the game's defaults, and exact mesh counts on RX 6000. On: all of them. Off: the three off.
    let crash_fix = s.get("CrashFix");
    if is_amd(&hw.gpu) {
        if is(crash_fix, "Off") {
            for k in AMD_FIXES {
                e.set(k, "0");
            }
        } else if is(crash_fix, "On (all AMD cards)") {
            for k in AMD_FIXES {
                e.set(k, "1");
            }
            e.set("VICITY_MESH_COUNTS", "exact");
        } else if is(crash_fix, "Auto") && hw.family == "RDNA2" {
            e.set("VICITY_MESH_COUNTS", "exact");
        }
    }
    // i18n-ignore-end
    if is(s.get("CrashData"), "On") {
        e.set("VICITY_D3D12_DRED", "1");
    }
    if is(s.get("Overlay"), "On") {
        e.set("VICITY_PERF_OVERLAY", "1");
    }
    // Not with XeSS's frame generation: Intel's swap chain paces its own frames (XeLL), and our pacing on top of it
    // cut the frame rate (Jaxe v2026.12.11.1).
    let fg = s.get("FrameGen");
    if !fg.is_empty() && !is(fg, "Off") && !starts(fg, "XeSS") {
        e.set("VICITY_EVEN_PACING", "1");
    }
    // With 24 GB of RAM or more every compute pipeline is made while loading, none in play (Jaxe v2026.12.11.1:
    // players' 2-20 s freezes went with it); it costs RAM, so PCs with less keep the lazy preload.
    if hw.ram_gb >= 23 {
        e.set("VICITY_LAZY_COMPUTE", "0");
    }
    if is(s.get("Compile"), "Smooth") {
        e.set("VICITY_PIPELINE_SMOOTH", "1");
    }
    // Faster shader translation options (native 16-bit, exact min/max and half rounding; not the plain multiply,
    // bit 256) and the graphics heap fed straight from title memory; Extra can override either. On an AMD RDNA4
    // card (RX 9000, the family hardware::generation reads from the name) three more exact bits
    // (crates/vicity-shader/src/emit/mod.rs): 487679 = 200959 + OPT_WRAP_MAX (8192) + OPT_LEGACY_ZERO_MIN (16384) +
    // OPT_CLAMP_BOUNDS (262144). Interleaved native 2560x1440 Ultra runs on an RX 9070 XT, fitted with draw count as
    // a covariate: -1.62 ms a frame (se 0.30, 8 runs) and -1.43 ms (se 0.36, 13 runs in two batches), about
    // 35.4 -> 37.2 fps. WRAP_MAX and CLAMP_BOUNDS are integer rewrites proven equal (0 differences in 33.5M pairs on
    // the card); the legacy zero minimum gave 0 differences in 50.3M float pairs on the RX 9070 XT in default, ftz
    // and preserve modes, driver 32.0.32029.2010. Measured on the RX 9070 XT only: other AMD generations (RDNA1-3,
    // Vega, integrated) are not measured and the static ISA results differed by program, so they do not get these
    // three bits (nor NVIDIA and Intel cards, not verified, nor a generation not known). A new value builds the
    // shader cache once more (about 9 minutes here).
    // RDNA4 also gets OPT_PLACE (524288, crates/vicity-shader/src/emit/bitcode/opt/place.rs): 1011967 = 487679 +
    // 524288. Same card and runs (batch w17, engine c82eefd): -0.81 ms a frame against 487679 (se 0.22, 9 runs that
    // passed the gate; -0.85 ms, se 0.17, all 12 runs) and -1.81 ms against 200959 (se 0.27); mean fps 35.98 (200959),
    // 37.20 (487679), 38.27 (1011967). Card timing: program 39f0e9aeb156a61c 0.842 -> 0.127 ms a frame, nothing else
    // moved by more than 0.06 ms. Exact for every lane that executes; with the bit off the translator output is
    // byte-identical.
    // Every other AMD card (RDNA1-3, Vega, integrated, a generation not known): 196863, 200959 without
    // OPT_MINMAX_EQUAL (4096, the exact float max/min by a compare). Upstream Jaxe 13.1 (9c94a11) drops that bit on
    // every AMD card in its engine (the form the driver dies on); an RX 6750 XT was "device removed" (0x887A0006) a
    // minute into the world with it and played 45 min clean without it (Jaxe PR #56), and Jaxe 14.1's launcher
    // (a796120) gives RX 6000 196863. RDNA4 keeps the bit: 0 device removals in 382 lab runs on the RX 9070 XT.
    // NVIDIA and Intel cards keep 200959.
    let shader_opt = if rdna4 {
        "1011967"
    } else if is_amd(&hw.gpu) {
        "196863"
    } else {
        "200959"
    };
    e.set("VICITY_SHADER_OPT", shader_opt);
    e.set("VICITY_FEED_DIRECT", "1");
    // RX 6000 and RX 7000 (RDNA2, RDNA3): every global barrier sent as the title asks. The engine merges repeated ones
    // in a Barrier() call on every card (VICITY_BARRIER_DEDUP, crates/vicity-gpu/src/perf_flags.rs); the fork it was
    // ported from took that back to off for "device removed" (0x887A0005) crashes, and upstream Jaxe turns it off on
    // these cards (release/jaxe.ps1 since v2026.12.11.1, 1c82615; 15.1, 6734fc4; it also names RDNA3.5, integrated
    // graphics, kept on here). RX 9000 and every other card keep it. Extra wins.
    if is_amd(&hw.gpu) && matches!(hw.family.as_str(), "RDNA2" | "RDNA3") {
        e.set("VICITY_BARRIER_DEDUP", "0");
    }
    // Cards with 16 GB or more: the alias pool's host copies kept apart (the engine shares them on a budget under
    // 17 GiB, so on 16 GB cards: crates/vicity-gpu/src/cardmem.rs share_pool). Sharing them left a coloured tint on
    // water edges and grass at night on 16 GB cards of every series, RX 9000 too, players found (upstream Jaxe's rule,
    // release/jaxe.ps1 since v2026.12.11.1, 1c82615; 15.1, 6734fc4); it only saves memory. Under 16 GB the engine
    // decides. Extra wins.
    if hw.vram_gb >= 16 {
        e.set("VICITY_ALIAS_SHARE", "0");
    }
    if hw.vram_gb < 12 {
        e.set("VICITY_LOAD_RESET", "0");
    }
    // Cards under 12 GB: card memory aimed at 88% of the budget, not about 94% (crates/vicity-gpu/src/cardmem.rs
    // target_pct; upstream Jaxe v2026.12.15.3, 78f5631, from victory-bogdy V1.8: on 8 GB cards 94% ran close enough
    // to the edge to hang the device and drop textures in bulk). Memory not known: the engine's own. Extra wins.
    if hw.vram_gb > 0 && hw.vram_gb < 12 {
        e.set("VICITY_VRAM_TARGET_PCT", "88");
    }
    if is(s.get("FirstPerson"), "On") {
        e.set("VICITY_FIRST_PERSON", "on");
    }
    if is(s.get("Ultimate"), "Off") {
        e.set("VICITY_OWNED_ADDONS", "0");
    }
    if is(s.get("Mods"), "Off") {
        e.set("VICITY_NO_MODS", "1");
    }
    let theme = s.get("Theme");
    let (accent, bg) = theme_hex(theme);
    if ["Red", "Santos", "Gold"].iter().any(|t| is(theme, t)) {
        e.set("VICITY_THEME", "red");
    }
    e.set("VICITY_THEME_ACCENT", accent);
    e.set("VICITY_THEME_BG", bg);
    e.set("VICITY_RELEASE", ctx.release.trim());
    if is(s.get("Vignette"), "On") {
        e.set("VICITY_VIGNETTE", "on");
    }
    if is(s.get("DepthOfField"), "On") {
        e.set("VICITY_DOF", "on");
    }
    if is(s.get("Hdr"), "On") {
        e.set("VICITY_HDR", "1");
        // Menus and HUD at 200 nits, in the game's settings file (its F10 row stays free to change it live);
        // the Detail page's pick over it.
        game.entry("hdr_paper_white".into())
            .or_insert_with(|| "200".into());
    } else {
        // Off is said too: the game's F10 HDR row would otherwise keep an `on` from the settings file
        // while this switch shows Off (the row then says the launcher sets it).
        e.set("VICITY_HDR", "0");
    }
    // Ray tracing Off (experimental, not yet seen on screen): no host ray tracing, and the layer's ambient estimate
    // in place of the ray-traced indirect light. Only this exact pick: an older "Off" does nothing.
    let rt_off = is(s.get("RayTracing"), "Off (experimental)"); // i18n-ignore: a setting's value (checked against vicity.ps1)
    if rt_off {
        e.set("VICITY_RT", "off");
        e.set("VICITY_AMBIENT", "0.8");
    }
    if low && hw.threads < 12 {
        e.set("VICITY_PRELOAD_THREADS", "medium");
    }
    let ct = s.get("CompileThreads");
    if is(ct, "Max") {
        e.set("VICITY_PRELOAD_THREADS", "max");
    } else if is(ct, "Fewer") {
        e.set("VICITY_PRELOAD_THREADS", "medium");
    } else if is(ct, "Few") {
        e.set("VICITY_PRELOAD_THREADS", "low");
    }
    // The game window's caption names the profile (and a Detail preset) after the console: the engine cannot know
    // them (crates/vicity-gpu/src/caption.rs). Before the Advanced switches, which may give their own.
    let mut note = prof.clone();
    if preset.is_some() {
        note.push_str(&format!(", {} detail", unstar(s.get("DetailPreset"))));
    }
    e.set("VICITY_CAPTION_NOTE", note);
    // Keep the selected game FPS limit independent of the monitor.
    // Advanced switches below can opt back into refresh / multiplier.
    if !is(&fg_pick, "Off") {
        e.set("VICITY_FG_REFRESH_CAP", "0");
    }
    let mut cmd = vec![
        "--console".to_owned(),
        if is(&console, "Series S") {
            "series-s"
        } else {
            "series-x"
        }
        .to_owned(),
    ];
    let sb = s.get("StreamBudget");
    if is(sb, "Auto") && hw.vram_gb < 10 {
        e.set("VICITY_STREAM_AUTO", "1");
        e.set(
            "VICITY_STREAM_FLOOR_MB",
            if is(&console, "Series S") {
                "2000"
            } else {
                "3600"
            },
        );
    }
    // A manual switch wins over automatic memory policy too. Multiplayer
    // remains reserved for the launcher.
    let extra = s.get("Extra");
    for kv in extra.split(';') {
        if let Some((k, v)) = switch(kv) {
            e.set(&k, v);
        }
    }
    e.remove("VICITY_COOP");
    // A number ("4000") or a choice ("4000 MB"); anything else (Auto, Game's own) none.
    let digits = sb.bytes().take_while(u8::is_ascii_digit).count();
    let budget: u64 = if digits > 0 && (digits == sb.len() || starts(&sb[digits..], " MB")) {
        sb[..digits].parse().unwrap_or(0)
    } else {
        0
    };
    if budget > 0 {
        cmd.push("--stream-budget".into());
        cmd.push(budget.to_string());
    }
    // Testing: CARD_BUDGET_MB=<MB> in the switches runs the game as if the card's budget were that.
    let mb: String = e
        .get("VICITY_CARD_BUDGET_MB")
        .unwrap_or_default()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if !mb.is_empty() {
        cmd.push("--card-budget".into());
        cmd.push(mb);
    }
    let res_text = if is(&res, "Game") {
        "game's own size".to_owned()
    } else {
        res.clone()
    };
    let up_text = if is(&up, "Game") {
        "game's FSR".to_owned()
    } else {
        format!("{up} {uq}")
    };
    let mut sum = format!("{prof}  |  {console}, {res_text}, {up_text}, {rate} fps");
    if preset.is_some() {
        sum.push_str(&format!(", {} detail", unstar(s.get("DetailPreset"))));
    }
    if !is(&fg_pick, "Off") {
        sum.push_str(&format!(" + {fg_pick} frame gen"));
    }
    if let Some(note) = refresh_note(
        &fg_pick,
        e.val("VICITY_FRAME_RATE"),
        e.val("VICITY_FG_REFRESH_CAP"),
        ctx.monitor_hz,
    ) {
        sum.push_str(&note);
    }
    if is(s.get("Compile"), "Smooth") {
        sum.push_str(", smooth compiles");
    }
    if is(s.get("ModMenu"), "On") {
        sum.push_str(", mod menu");
    }
    if !e.val("VICITY_ANTILAG2").is_empty() {
        sum.push_str(", Anti-Lag 2");
    } else if is(s.get("AntiLag"), "On") {
        sum.push_str(", Anti-Lag 2 OFF (it works with frame gen Off or FSR 2x only)"); // i18n-ignore: the summary (checked against vicity.ps1)
    }
    if rt_off {
        sum.push_str(", ray tracing off (experimental)"); // i18n-ignore: the summary (checked against vicity.ps1)
    }
    Plan {
        profile: prof,
        env: e,
        cmd,
        game,
        summary: sum,
        opti,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hw(gpu: &str, family: &str, rtx: bool, vram: u32, ram: u32, threads: u32) -> Hardware {
        Hardware {
            gpu: gpu.into(),
            family: family.into(),
            rtx,
            vram_gb: vram,
            ram_gb: ram,
            threads,
            ..Default::default()
        }
    }

    fn settings(pairs: &[(&str, &str)]) -> Settings {
        let e: Entries = pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        Settings::from_entries(&e)
    }

    #[test]
    fn recording_workers_leave_auto_and_advanced_switches_in_control() {
        // A card that is not RDNA4: Auto is the engine's.
        let amd = hw("AMD Radeon RX 7800 XT", "RDNA3", false, 16, 32, 16);
        let workers = |pairs: &[(&str, &str)]| {
            plan(&amd, &settings(pairs), &Ctx::default())
                .env
                .get("VICITY_SUBRENDER_WORKERS")
                .map(str::to_owned)
        };
        assert_eq!(workers(&[]), None);
        for value in ["Auto", "4", "9", "05", "invalid"] {
            assert_eq!(workers(&[("RecordingWorkers", value)]), None);
        }
        for value in ["5", "6", "7", "8"] {
            assert_eq!(
                workers(&[("RecordingWorkers", value)]).as_deref(),
                Some(value)
            );
        }
        assert_eq!(
            workers(&[("RecordingWorkers", "5"), ("Extra", "subrender_workers=7")]).as_deref(),
            Some("7")
        );
    }

    #[test]
    fn recording_workers_five_on_rdna4_in_auto() {
        // A 2560x1440 native scene (FSR at 1.0), where 5 was measured to win.
        let workers = |gpu: &str, family: &str, pairs: &[(&str, &str)]| {
            let mut given = vec![
                ("Resolution", "1440p"),
                ("Upscaler", "FSR"),
                ("UpscaleQuality", "Native"),
            ];
            given.extend_from_slice(pairs);
            plan(
                &hw(gpu, family, false, 16, 32, 16),
                &settings(&given),
                &Ctx::default(),
            )
            .env
            .get("VICITY_SUBRENDER_WORKERS")
            .map(str::to_owned)
        };
        // The family as the launcher reads it from the card's name.
        let named = |gpu: &str, pairs: &[(&str, &str)]| {
            workers(gpu, crate::hardware::generation(gpu), pairs)
        };
        for gpu in [
            "AMD Radeon RX 9070 XT",
            "AMD Radeon RX 9070",
            "AMD Radeon RX 9060 XT",
            "AMD Radeon AI PRO R9700",
        ] {
            // Auto, or anything that is not 5 to 8: 5.
            assert_eq!(named(gpu, &[]).as_deref(), Some("5"), "{gpu}");
            for value in ["Auto", "4", "9", "05", "invalid"] {
                let got = named(gpu, &[("RecordingWorkers", value)]);
                assert_eq!(got.as_deref(), Some("5"), "{gpu} {value}");
            }
            // A count picked by hand is kept.
            for value in ["5", "6", "7", "8"] {
                let got = named(gpu, &[("RecordingWorkers", value)]);
                assert_eq!(got.as_deref(), Some(value), "{gpu} {value}");
            }
        }
        // Every other generation and vendor in Auto: not set, the engine's choice.
        for gpu in [
            "AMD Radeon RX 7900 XTX",
            "AMD Radeon RX 7800 XT",
            "AMD Radeon RX 6800 XT",
            "AMD Radeon 890M Graphics",
            "AMD Radeon RX 5700 XT",
            "AMD Radeon RX Vega 64",
            "NVIDIA GeForce RTX 5050",
            "NVIDIA GeForce GTX 1660",
            "Intel(R) Arc(TM) B580 Graphics",
        ] {
            assert_eq!(named(gpu, &[]), None, "{gpu}");
            assert_eq!(named(gpu, &[("RecordingWorkers", "Auto")]), None, "{gpu}");
        }
        // A generation not known, and an RDNA4 family on a card that is not AMD's: not set.
        assert_eq!(workers("AMD Radeon RX 9070 XT", "", &[]), None);
        assert_eq!(workers("NVIDIA GeForce RTX 5050", "RDNA4", &[]), None);
        // Extra wins over the RDNA4 default in each spelling, over a count picked by hand, and on other cards.
        for extra in [
            "subrender_workers=8",
            "VICITY_SUBRENDER_WORKERS=8",
            "jaxe_subrender_workers=8",
        ] {
            let got = workers("AMD Radeon RX 9070 XT", "RDNA4", &[("Extra", extra)]);
            assert_eq!(got.as_deref(), Some("8"), "{extra}");
        }
        let got = workers(
            "AMD Radeon RX 9070 XT",
            "RDNA4",
            &[("RecordingWorkers", "7"), ("Extra", "SUBRENDER_WORKERS=5")],
        );
        assert_eq!(got.as_deref(), Some("5"));
        let got = workers(
            "NVIDIA GeForce RTX 5050",
            "Other",
            &[("Extra", "subrender_workers=5")],
        );
        assert_eq!(got.as_deref(), Some("5"));
    }

    #[test]
    fn recording_workers_five_on_rdna4_only_with_a_scene_of_1080p_or_more() {
        // Ultra on a 2560x1440 monitor unless a case says otherwise.
        let at = |gpu: &str, pairs: &[(&str, &str)], ctx: &Ctx| {
            let mut given = vec![("Profile", "Ultra")];
            given.extend_from_slice(pairs);
            let family = crate::hardware::generation(gpu);
            plan(&hw(gpu, family, false, 16, 32, 16), &settings(&given), ctx)
                .env
                .get("VICITY_SUBRENDER_WORKERS")
                .map(str::to_owned)
        };
        let qhd = Ctx {
            monitor_width: 2560,
            monitor_height: 1440,
            ..Default::default()
        };
        let workers = |gpu: &str, pairs: &[(&str, &str)]| at(gpu, pairs, &qhd);
        let rdna4 = "AMD Radeon RX 9070 XT";
        let fsr = |res: &'static str, quality: &'static str| {
            vec![
                ("Resolution", res),
                ("Upscaler", "FSR"),
                ("UpscaleQuality", quality),
            ]
        };
        // Scenes of 1920x1080 pixels or more: 5.
        let big: Vec<Vec<(&str, &str)>> = vec![
            // 2560x1440 native: FSR at 1.0, and the upscaler Off (the engine's native scene in Series X mode).
            fsr("1440p", "Native"),
            vec![
                ("Resolution", "1440p"),
                ("Upscaler", "Off"),
                ("UpscaleQuality", "Native"),
            ],
            // 1920x1080 native: Ultra's own 1080p (upscaler Off), FSR at 1.0, Off with frame generation (FSR at 1.0).
            vec![("Resolution", "1080p")],
            fsr("1080p", "Native"),
            vec![
                ("Resolution", "1080p"),
                ("Upscaler", "Off"),
                ("FrameGen", "FSR 2x"),
            ],
            // 4K with FSR Quality (0.6667): 2560x1440.
            fsr("4K", "Quality"),
            // 1440p at 75% (Ultra's own at 1440p, and picked with XeSS): 1920x1080, the edge itself.
            vec![("Resolution", "1440p")],
            vec![
                ("Resolution", "1440p"),
                ("Upscaler", "XeSS"),
                ("UpscaleQuality", "75%"),
            ],
            // 4K at Performance (0.5): 1920x1080; 4K Balanced (0.58) and 1440p Ultra Quality (0.77): more.
            fsr("4K", "Performance"),
            fsr("4K", "Balanced"),
            fsr("1440p", "Ultra Quality"),
            // Monitor on this monitor: 1440p.
            fsr("Monitor", "Native"),
        ];
        // Smaller scenes, and those the launcher does not know: not set.
        let small: Vec<Vec<(&str, &str)>> = vec![
            // 1080p with FSR Quality (1280x720) and Ultra Performance (640x360, where 8 won).
            fsr("1080p", "Quality"),
            fsr("1080p", "Ultra Performance"),
            // 1440p Quality (1707x960), 4K Ultra Performance (1280x720), 936p and 720p native.
            fsr("1440p", "Quality"),
            fsr("4K", "Ultra Performance"),
            fsr("936p", "Native"),
            vec![("Resolution", "720p"), ("Upscaler", "Off")],
            // The game's own size: no size set.
            fsr("Game", "Native"),
            fsr("Game", "Quality"),
            vec![("Resolution", "Game"), ("Upscaler", "Off")],
            // An ultrawide size, through the mod: no size set.
            vec![
                ("Resolution", "1440p"),
                ("Ultrawide", "3440x1440 (21:9)"),
                ("Upscaler", "FSR"),
                ("UpscaleQuality", "Native"),
            ],
            // The game's own upscaler, Off in Series S mode, FSR at the game's quality: the title picks the scene.
            vec![
                ("Resolution", "4K"),
                ("Upscaler", "Game"),
                ("UpscaleQuality", "Native"),
            ],
            vec![
                ("Console", "Series S"),
                ("Resolution", "1440p"),
                ("Upscaler", "Off"),
                ("UpscaleQuality", "Native"),
            ],
            fsr("4K", "Game"),
            // High end's own: 1080p with FSR Quality.
            vec![("Profile", "High end")],
        ];
        for pairs in &big {
            assert_eq!(workers(rdna4, pairs).as_deref(), Some("5"), "{pairs:?}");
        }
        for pairs in &small {
            assert_eq!(workers(rdna4, pairs), None, "{pairs:?}");
        }
        // Monitor on a 4K monitor is the game's own size; Auto ultrawide on a 21:9 monitor: not set.
        let monitor = |w: u32, h: u32| Ctx {
            monitor_width: w,
            monitor_height: h,
            ..Default::default()
        };
        assert_eq!(
            at(rdna4, &fsr("Monitor", "Native"), &monitor(3840, 2160)),
            None
        );
        let uw = [
            ("Resolution", "1440p"),
            ("Ultrawide", "Auto (this monitor)"),
            ("Upscaler", "FSR"),
            ("UpscaleQuality", "Native"),
        ];
        assert_eq!(at(rdna4, &uw, &monitor(3440, 1440)), None);
        assert_eq!(at(rdna4, &uw, &qhd).as_deref(), Some("5"));
        for pairs in big.iter().chain(&small) {
            // Cards that are not RDNA4: not set at any size.
            for gpu in [
                "AMD Radeon RX 7900 XTX",
                "AMD Radeon RX 6800 XT",
                "NVIDIA GeForce RTX 5050",
                "Intel(R) Arc(TM) B580 Graphics",
            ] {
                assert_eq!(workers(gpu, pairs), None, "{gpu} {pairs:?}");
            }
            // A count picked by hand is kept at any size and on any card.
            for value in ["5", "6", "7", "8"] {
                let mut given = pairs.clone();
                given.push(("RecordingWorkers", value));
                for gpu in [rdna4, "NVIDIA GeForce RTX 5050"] {
                    let got = workers(gpu, &given);
                    assert_eq!(got.as_deref(), Some(value), "{gpu} {given:?}");
                }
            }
            // Extra wins at any size, in any spelling.
            for (extra, want) in [
                ("subrender_workers=8", "8"),
                ("VICITY_SUBRENDER_WORKERS=5", "5"),
                ("jaxe_subrender_workers=6", "6"),
            ] {
                let mut given = pairs.clone();
                given.push(("Extra", extra));
                let got = workers(rdna4, &given);
                assert_eq!(got.as_deref(), Some(want), "{given:?}");
            }
        }
        // Advanced switches run after the rule and the engine reads them: one that names a variable moving the scene
        // (the size, the upscaler or its scale, the native 1080p scene, the ultrawide mod) leaves the scene unknown, so
        // not set, in each spelling, in any letter case and with an empty value (which removes the variable).
        let off = vec![
            ("Resolution", "1440p"),
            ("Upscaler", "Off"),
            ("UpscaleQuality", "Native"),
        ];
        for key in [
            "RESOLUTION",
            "UPSCALER",
            "UPSCALER_SCALE",
            "NATIVE_1080",
            "ULTRAWIDE_DLL",
        ] {
            let lower = key.to_ascii_lowercase();
            for extra in [
                format!("{key}=1"),
                format!("VICITY_{key}=1"),
                format!("jaxe_{lower}=1"),
                format!("Vicity_{lower}="),
                format!("CAPTION=detail; {lower}= 1 ;ANISOTROPY=8"),
            ] {
                for base in [fsr("1440p", "Native"), off.clone()] {
                    let mut given: Vec<(&str, &str)> = base;
                    given.push(("Extra", &extra));
                    assert_eq!(workers(rdna4, &given), None, "{given:?}");
                }
            }
        }
        // The size and scale an Extra sets are not read: 1440p native with a 640x368 scene, 1080p native with
        // 640x352 (where 8 won), and 1080p Ultra Performance taken back to native all stay unset.
        for (base, extra) in [
            (
                fsr("1440p", "Native"),
                "RESOLUTION=1280x720;UPSCALER_SCALE=0.5",
            ),
            (fsr("1080p", "Native"), "upscaler_scale=0.3333"),
            (fsr("1080p", "Ultra Performance"), "upscaler_scale=1.0"),
        ] {
            let mut given = base;
            given.push(("Extra", extra));
            assert_eq!(workers(rdna4, &given), None, "{given:?}");
        }
        // Other switches, names that only look alike and entries Extra drops (a space before '=', a prefix with
        // nothing after it): still 5.
        for extra in [
            "VICITY_CAPTION=detail",
            "anisotropy=8;jaxe_card_budget_mb=7000",
            "RESOLUTION_X=1;UPSCALER_SCALES=0.5;NATIVE=1",
            "JAXE_VICITY_RESOLUTION=1280x720",
            "UPSCALER =off;VICITY_=0.5;A-B=1",
        ] {
            let mut given = fsr("1440p", "Native");
            given.push(("Extra", extra));
            assert_eq!(workers(rdna4, &given).as_deref(), Some("5"), "{given:?}");
        }
        // A count picked by hand is kept, and a count in Extra wins, next to a switch that moves the scene.
        for value in ["5", "6", "7", "8"] {
            let mut given = fsr("1440p", "Native");
            given.push(("RecordingWorkers", value));
            given.push(("Extra", "upscaler_scale=0.3333"));
            assert_eq!(workers(rdna4, &given).as_deref(), Some(value), "{given:?}");
        }
        for (extra, want) in [
            ("upscaler_scale=0.3333;subrender_workers=5", "5"),
            ("JAXE_SUBRENDER_WORKERS=7;RESOLUTION=1280x720", "7"),
        ] {
            let mut given = fsr("1440p", "Native");
            given.push(("Extra", extra));
            assert_eq!(workers(rdna4, &given).as_deref(), Some(want), "{given:?}");
        }
    }

    #[test]
    fn even_pacing_with_frame_generation_but_xess() {
        let pacing = |fg: &str| {
            plan(
                &hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16),
                &settings(&[("FrameGen", fg)]),
                &Ctx::default(),
            )
            .env
            .get("VICITY_EVEN_PACING")
            .map(str::to_owned)
        };
        for fg in [
            "Off",
            "XeSS 2x",
            "XeSS 4x",
            "XeSS 3x (OptiScaler)",
            "xess 2x",
        ] {
            assert_eq!(pacing(fg), None, "{fg}");
        }
        for fg in ["FSR 2x", "MV 2x (experimental)", "ANR 2x (OptiScaler)"] {
            assert_eq!(pacing(fg).as_deref(), Some("1"), "{fg}");
        }
    }

    #[test]
    fn every_compute_pipeline_while_loading_with_24_gb() {
        let lazy = |ram: u32| {
            plan(
                &hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, ram, 16),
                &settings(&[]),
                &Ctx::default(),
            )
            .env
            .get("VICITY_LAZY_COMPUTE")
            .map(str::to_owned)
        };
        assert_eq!(lazy(16), None);
        assert_eq!(lazy(22), None);
        assert_eq!(lazy(23).as_deref(), Some("0"));
        assert_eq!(lazy(32).as_deref(), Some("0"));
    }

    #[test]
    fn amd_crash_fix_choices() {
        let fixes = |gpu: &str, family: &str, pick: &str| {
            let p = plan(
                &hw(gpu, family, false, 16, 32, 16),
                &settings(&[("CrashFix", pick)]),
                &Ctx::default(),
            );
            [
                "VICITY_HEAP_FIRST_LANE",
                "VICITY_NO_LIVE_QUADS",
                "VICITY_COHERENT_VIEWS",
                "VICITY_MESH_COUNTS",
            ]
            .map(|k| p.env.get(k).map(str::to_owned))
        };
        let s = |v: &str| Some(v.to_owned());
        let cards = [
            ("AMD Radeon RX 6700 XT", "RDNA2"),
            ("AMD Radeon RX 7800 XT", "RDNA3"),
            ("AMD Radeon RX 9070 XT", "RDNA4"),
            ("AMD Radeon RX 5700 XT", "Other"),
            ("NVIDIA GeForce RTX 5050", "Other"),
        ];
        for (gpu, family) in cards {
            let amd = gpu.starts_with("AMD");
            // Auto: the game picks the three; exact mesh counts on RX 6000 as before.
            let mesh = (family == "RDNA2").then(|| "exact".to_owned());
            assert_eq!(
                fixes(gpu, family, "Auto"),
                [None, None, None, mesh],
                "{gpu}"
            );
            let on = if amd {
                [s("1"), s("1"), s("1"), s("exact")]
            } else {
                [None, None, None, None]
            };
            assert_eq!(fixes(gpu, family, "On (all AMD cards)"), on, "{gpu}");
            let off = if amd {
                [s("0"), s("0"), s("0"), None]
            } else {
                [None, None, None, None]
            };
            assert_eq!(fixes(gpu, family, "Off"), off, "{gpu}");
        }
    }

    /// The cards the per-card rules are checked on, each with the family the launcher reads from its name:
    /// RDNA4 (the AI PRO R9700 among them), RDNA3, RDNA2, other AMD cards, NVIDIA and Intel.
    const RDNA4_CARDS: [&str; 4] = [
        "AMD Radeon RX 9070 XT",
        "AMD Radeon RX 9070",
        "AMD Radeon RX 9060 XT",
        "AMD Radeon AI PRO R9700",
    ];
    const RDNA3_CARDS: [&str; 3] = [
        "AMD Radeon RX 7900 XTX",
        "AMD Radeon RX 7800 XT",
        "AMD Radeon RX 7600",
    ];
    const RDNA2_CARDS: [&str; 3] = [
        "AMD Radeon RX 6800 XT",
        "AMD Radeon RX 6750 XT",
        "AMD Radeon RX 6600",
    ];
    const OTHER_AMD_CARDS: [&str; 4] = [
        "AMD Radeon 890M Graphics",
        "AMD Radeon 8060S Graphics",
        "AMD Radeon RX 5700 XT",
        "AMD Radeon RX Vega 64",
    ];
    const NOT_AMD_CARDS: [&str; 5] = [
        "NVIDIA GeForce RTX 5090",
        "NVIDIA GeForce RTX 5050",
        "NVIDIA GeForce GTX 1660",
        "Intel(R) Arc(TM) B580 Graphics",
        "Intel(R) Arc(TM) A770 Graphics",
    ];

    /// A variable of the plan for a card named `gpu` (its family read from the name) with `vram` GB and `extra` in
    /// the Advanced switches.
    fn card_env(gpu: &str, vram: u32, extra: &str, k: &str) -> Option<String> {
        let family = crate::hardware::generation(gpu);
        plan(
            &hw(gpu, family, crate::hardware::is_rtx(gpu), vram, 32, 16),
            &settings(&[("Extra", extra)]),
            &Ctx::default(),
        )
        .env
        .get(k)
        .map(str::to_owned)
    }

    #[test]
    fn shader_opt_by_card() {
        let opt = |gpu: &str, family: &str, extra: &str| {
            plan(
                &hw(gpu, family, false, 16, 32, 16),
                &settings(&[("Extra", extra)]),
                &Ctx::default(),
            )
            .env
            .get("VICITY_SHADER_OPT")
            .map(str::to_owned)
        };
        // RDNA4: 200959 + OPT_WRAP_MAX + OPT_LEGACY_ZERO_MIN + OPT_CLAMP_BOUNDS + OPT_PLACE.
        assert_eq!(200959 | 8192 | 16384 | 262144 | 524288, 1011967);
        // Other AMD cards: 200959 without OPT_MINMAX_EQUAL (4096), which 200959 has.
        assert_eq!(200959 & 4096, 4096);
        assert_eq!(200959 & !4096, 196863);
        // By the card's name, whatever its memory.
        for vram in [8, 12, 16, 24] {
            let named = |gpu: &str| card_env(gpu, vram, "", "VICITY_SHADER_OPT");
            for gpu in RDNA4_CARDS {
                assert_eq!(named(gpu).as_deref(), Some("1011967"), "{gpu} {vram} GB");
            }
            for &gpu in RDNA3_CARDS
                .iter()
                .chain(&RDNA2_CARDS)
                .chain(&OTHER_AMD_CARDS)
            {
                assert_eq!(named(gpu).as_deref(), Some("196863"), "{gpu} {vram} GB");
            }
            for gpu in NOT_AMD_CARDS {
                assert_eq!(named(gpu).as_deref(), Some("200959"), "{gpu} {vram} GB");
            }
        }
        // An AMD card whose generation is not known is not RDNA4: the bit off. An RDNA4 family on a card that is
        // not AMD's: 200959.
        let unknown = opt("AMD Radeon RX 9070 XT", "", "");
        assert_eq!(unknown.as_deref(), Some("196863"));
        let not_amd = opt("NVIDIA GeForce RTX 5050", "RDNA4", "");
        assert_eq!(not_amd.as_deref(), Some("200959"));
        // Extra still wins over each, in any spelling.
        let amd = opt("AMD Radeon RX 9070 XT", "RDNA4", "SHADER_OPT=200959");
        assert_eq!(amd.as_deref(), Some("200959"));
        let other = opt("NVIDIA GeForce RTX 5050", "Other", "shader_opt=487679");
        assert_eq!(other.as_deref(), Some("487679"));
        let rx6000 = opt("AMD Radeon RX 6750 XT", "RDNA2", "VICITY_SHADER_OPT=200959");
        assert_eq!(rx6000.as_deref(), Some("200959"));
        let rx7000 = opt("AMD Radeon RX 7900 XTX", "RDNA3", "jaxe_shader_opt=1011967");
        assert_eq!(rx7000.as_deref(), Some("1011967"));
    }

    #[test]
    fn barrier_dedup_off_on_rx_6000_and_rx_7000() {
        const K: &str = "VICITY_BARRIER_DEDUP";
        for vram in [8, 12, 16, 24] {
            for &gpu in RDNA3_CARDS.iter().chain(&RDNA2_CARDS) {
                assert_eq!(card_env(gpu, vram, "", K).as_deref(), Some("0"), "{gpu}");
            }
            // RX 9000 (the AI PRO R9700 too), integrated RDNA3.5, older AMD cards, NVIDIA and Intel: the
            // engine's own (on).
            for &gpu in RDNA4_CARDS
                .iter()
                .chain(&OTHER_AMD_CARDS)
                .chain(&NOT_AMD_CARDS)
            {
                assert_eq!(card_env(gpu, vram, "", K), None, "{gpu}");
            }
        }
        // An RDNA2 or RDNA3 family on a card that is not AMD's: nothing.
        for family in ["RDNA2", "RDNA3"] {
            let p = plan(
                &hw("NVIDIA GeForce RTX 5050", family, true, 8, 32, 16),
                &settings(&[]),
                &Ctx::default(),
            );
            assert_eq!(p.env.get(K), None, "{family}");
        }
        // Extra wins, in any spelling: back on for an RX 6000 / 7000, off for any other card.
        let rx6000 = card_env("AMD Radeon RX 6750 XT", 12, "BARRIER_DEDUP=1", K);
        assert_eq!(rx6000.as_deref(), Some("1"));
        let rx7000 = card_env("AMD Radeon RX 7900 XTX", 24, "jaxe_barrier_dedup=on", K);
        assert_eq!(rx7000.as_deref(), Some("on"));
        let rx9000 = card_env("AMD Radeon RX 9070 XT", 16, "VICITY_BARRIER_DEDUP=0", K);
        assert_eq!(rx9000.as_deref(), Some("0"));
        let nvidia = card_env("NVIDIA GeForce RTX 5050", 8, "barrier_dedup=off", K);
        assert_eq!(nvidia.as_deref(), Some("off"));
        // An empty value: the engine's own default (it reads "" as not set).
        let empty = card_env("AMD Radeon RX 6800 XT", 16, "BARRIER_DEDUP=", K);
        assert_eq!(empty.as_deref(), Some(""));
    }

    #[test]
    fn alias_pool_apart_on_16_gb_and_more() {
        const K: &str = "VICITY_ALIAS_SHARE";
        let every_card = RDNA4_CARDS
            .iter()
            .chain(&RDNA3_CARDS)
            .chain(&RDNA2_CARDS)
            .chain(&OTHER_AMD_CARDS)
            .chain(&NOT_AMD_CARDS);
        for &gpu in every_card {
            // Under 16 GB (and memory not known): the engine's rule by its budget.
            for vram in [0, 4, 8, 10, 12, 15] {
                assert_eq!(card_env(gpu, vram, "", K), None, "{gpu} {vram} GB");
            }
            for vram in [16, 20, 24, 32] {
                assert_eq!(
                    card_env(gpu, vram, "", K).as_deref(),
                    Some("0"),
                    "{gpu} {vram} GB"
                );
            }
        }
        // Extra wins, in any spelling: sharing back on a 16 GB card, apart on an 8 GB one.
        let rx9000 = card_env("AMD Radeon RX 9070 XT", 16, "ALIAS_SHARE=1", K);
        assert_eq!(rx9000.as_deref(), Some("1"));
        let nvidia = card_env("NVIDIA GeForce RTX 5090", 32, "Jaxe_Alias_Share=1", K);
        assert_eq!(nvidia.as_deref(), Some("1"));
        let small = card_env("AMD Radeon RX 7600", 8, "VICITY_ALIAS_SHARE=0", K);
        assert_eq!(small.as_deref(), Some("0"));
        let empty = card_env("Intel(R) Arc(TM) A770 Graphics", 16, "alias_share=", K);
        assert_eq!(empty.as_deref(), Some(""));
    }

    #[test]
    fn card_memory_target_88_under_12_gb() {
        const K: &str = "VICITY_VRAM_TARGET_PCT";
        let every_card = RDNA4_CARDS
            .iter()
            .chain(&RDNA3_CARDS)
            .chain(&RDNA2_CARDS)
            .chain(&OTHER_AMD_CARDS)
            .chain(&NOT_AMD_CARDS);
        for &gpu in every_card {
            for vram in [4, 6, 8, 10, 11] {
                assert_eq!(
                    card_env(gpu, vram, "", K).as_deref(),
                    Some("88"),
                    "{gpu} {vram} GB"
                );
            }
            // 12 GB and more, and memory not known: the engine's own target.
            for vram in [0, 12, 16, 24, 32] {
                assert_eq!(card_env(gpu, vram, "", K), None, "{gpu} {vram} GB");
            }
        }
        // Extra wins, in any spelling: another share on an 8 GB card, one on a 16 GB card, empty.
        let rx7600 = card_env("AMD Radeon RX 7600", 8, "VRAM_TARGET_PCT=80", K);
        assert_eq!(rx7600.as_deref(), Some("80"));
        let rtx = card_env("NVIDIA GeForce RTX 5050", 8, "jaxe_vram_target_pct=94", K);
        assert_eq!(rtx.as_deref(), Some("94"));
        let rx9000 = card_env("AMD Radeon RX 9070 XT", 16, "VICITY_VRAM_TARGET_PCT=90", K);
        assert_eq!(rx9000.as_deref(), Some("90"));
        let empty = card_env("AMD Radeon RX 6600", 8, "vram_target_pct=", K);
        assert_eq!(empty.as_deref(), Some(""));
    }

    #[test]
    fn high_end_amd() {
        let p = plan(
            &hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16),
            &settings(&[]),
            &Ctx {
                monitor_width: 2560,
                monitor_height: 1440,
                ..Default::default()
            },
        );
        assert_eq!(p.profile, "High end");
        assert_eq!(p.env.get("VICITY_UPSCALER"), Some("fsr"));
        assert_eq!(p.env.get("VICITY_UPSCALER_SCALE"), Some("0.6667"));
        assert_eq!(p.env.get("VICITY_RESOLUTION"), Some("1920x1080"));
        assert_eq!(p.cmd, ["--console", "series-x"]);
        assert_eq!(p.game["motion_blur"], "off");
        assert_eq!(p.game["lod_scale"], "default");
    }

    #[test]
    fn ultra_renders_at_the_monitors_size_up_to_1440p() {
        let amd = hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16);
        let res = |given: &[(&str, &str)], height: u32| {
            let p = plan(
                &amd,
                &settings(given),
                &Ctx {
                    monitor_width: height * 16 / 9,
                    monitor_height: height,
                    ..Default::default()
                },
            );
            (
                p.env.get("VICITY_RESOLUTION").map(str::to_owned),
                p.env.get("VICITY_UPSCALER_SCALE").map(str::to_owned),
            )
        };
        let ultra = [("Profile", "Ultra")];
        let at = |r: &str| (Some(r.to_owned()), Some("0.75".to_owned()));
        assert_eq!(res(&ultra, 1080), (Some("1920x1080".into()), None));
        assert_eq!(res(&ultra, 1440), at("2560x1440"));
        assert_eq!(res(&ultra, 2160), at("2560x1440"));
        // A monitor not read keeps 1440p; a size picked by hand stays.
        assert_eq!(res(&ultra, 0), at("2560x1440"));
        assert_eq!(
            res(&[("Profile", "Ultra"), ("Resolution", "1440p")], 1080),
            at("2560x1440")
        );
        // Display scaling: a 1440p monitor at 125% says 1152 to a program that is not DPI aware; its mode's
        // height decides, for Ultra and for Monitor alike.
        let scaled = |given: &[(&str, &str)]| {
            plan(
                &amd,
                &settings(given),
                &Ctx {
                    monitor_width: 2048,
                    monitor_height: 1152,
                    mode_height: 1440,
                    ..Default::default()
                },
            )
            .env
            .get("VICITY_RESOLUTION")
            .map(str::to_owned)
        };
        assert_eq!(scaled(&ultra), Some("2560x1440".to_owned()));
        assert_eq!(
            scaled(&[("Profile", "High end"), ("Resolution", "Monitor")]),
            Some("2560x1440".to_owned())
        );
    }

    #[test]
    fn ultra_display_paths_keep_explicit_picks() {
        let amd = hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16);
        let make = |resolution: &str, up: &str, quality: &str, fg: &str| {
            let s = settings(&[
                ("Profile", "Ultra"),
                ("Resolution", resolution),
                ("Upscaler", up),
                ("UpscaleQuality", quality),
                ("FrameGen", fg),
            ]);
            plan(&amd, &s, &Ctx::default())
        };
        for (u, q) in [("Profile", "Profile"), ("Off", "Native")] {
            let p = make("1080p", u, q, "Off");
            assert_eq!(p.env.get("VICITY_UPSCALER"), Some("off"));
            assert_eq!(p.env.get("VICITY_UPSCALER_SCALE"), None);
            assert_eq!(p.env.get("VICITY_NATIVE_1080"), Some("1"));
            assert_eq!(p.game["scaling_mode"], "1/1");
            assert_eq!(p.game["frame_generation"], "off");
        }
        for (res, up, fg) in [
            ("1080p", "Game", "Off"),
            ("1080p", "Off", "FSR 2x"),
            ("1440p", "Off", "Off"),
        ] {
            assert_eq!(
                make(res, up, "Native", fg).env.get("VICITY_NATIVE_1080"),
                None
            );
        }
        for (r, u, q, fg, scale) in [
            ("1440p", "Profile", "Profile", "Off", "0.75"),
            ("1440p", "FSR", "75%", "Off", "0.75"),
            ("4K", "Profile", "Profile", "Off", "0.6667"),
            ("1080p", "Profile", "Quality", "Off", "0.6667"),
            ("1080p", "FSR", "Profile", "Off", "1.0"),
            ("1080p", "Profile", "Profile", "FSR 2x", "1.0"),
            ("1440p", "FSR", "Ultra Quality", "Off", "0.77"),
        ] {
            let p = make(r, u, q, fg);
            assert_eq!(p.env.get("VICITY_UPSCALER"), Some("fsr"));
            assert_eq!(p.env.get("VICITY_UPSCALER_SCALE"), Some(scale));
        }
    }

    #[test]
    fn hdr_puts_its_paper_white_in_the_game_settings_and_the_detail_picks_go_there_too() {
        let hw = hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16);
        let off = plan(&hw, &settings(&[]), &Ctx::default());
        assert_eq!(
            off.env.get("VICITY_HDR"),
            Some("0"),
            "Off is final over the game's F10 row"
        );
        assert!(!off.game.contains_key("hdr_paper_white"));
        for k in [
            "fov_third_on_foot",
            "film_grain",
            "lens_flares",
            "hdr_peak_nits",
        ] {
            assert!(!off.game.contains_key(k), "{k}: Profile writes nothing");
        }
        let on = plan(&hw, &settings(&[("Hdr", "On")]), &Ctx::default());
        assert_eq!(on.env.get("VICITY_HDR"), Some("1"));
        // Not a variable any more: it would fix the game's F10 row.
        assert_eq!(on.env.get("VICITY_HDR_PAPER_WHITE"), None);
        assert_eq!(on.game["hdr_paper_white"], "200");
        let picked = plan(
            &hw,
            &settings(&[
                ("Hdr", "On"),
                ("D_hdr_paper_white", "default"),
                ("D_hdr_peak_nits", "1000"),
                ("D_fov_third_on_foot", "100"),
                ("D_fov_first_vehicle", "default"),
                ("D_film_grain", "off"),
                ("D_lens_flares", "on"),
            ]),
            &Ctx::default(),
        );
        assert_eq!(
            picked.game["hdr_paper_white"], "default",
            "the title's own 150 over the launcher's 200"
        );
        assert_eq!(picked.game["hdr_peak_nits"], "1000");
        assert_eq!(picked.game["fov_third_on_foot"], "100");
        assert_eq!(picked.game["fov_first_vehicle"], "default");
        assert_eq!(picked.game["film_grain"], "off");
        assert_eq!(picked.game["lens_flares"], "on");
    }

    #[test]
    fn ray_tracing_off_only_when_picked() {
        let amd = hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16);
        for (pick, off) in [
            ("Profile", false),
            ("Off", false),
            ("Off (experimental)", true),
        ] {
            let p = plan(&amd, &settings(&[("RayTracing", pick)]), &Ctx::default());
            assert_eq!(p.env.get("VICITY_RT"), off.then_some("off"), "{pick}");
            assert_eq!(p.env.get("VICITY_AMBIENT"), off.then_some("0.8"), "{pick}");
            assert_eq!(p.summary.contains("ray tracing off"), off, "{pick}");
            assert_eq!(p.cmd, ["--console", "series-x"], "{pick}");
        }
        // Extra still has the last word.
        let p = plan(
            &amd,
            &settings(&[
                ("RayTracing", "Off (experimental)"),
                ("Extra", "VICITY_AMBIENT=0.5"),
            ]),
            &Ctx::default(),
        );
        assert_eq!(p.env.get("VICITY_AMBIENT"), Some("0.5"));
    }

    #[test]
    fn low_end_rtx_dlss() {
        let p = plan(
            &hw("NVIDIA GeForce RTX 5050", "Other", true, 8, 16, 12),
            &settings(&[
                ("StreamBudget", "4000 MB"),
                (
                    "Extra",
                    "VICITY_FOO=1 ; VICITY_COOP=1;VICITY_CARD_BUDGET_MB=7000",
                ),
            ]),
            &Ctx::default(),
        );
        assert_eq!(p.profile, "Low end");
        assert_eq!(p.env.get("VICITY_UPSCALER"), Some("dlss"));
        assert_eq!(p.env.get("VICITY_FOO"), Some("1"));
        assert_eq!(p.env.get("VICITY_COOP"), None);
        assert_eq!(p.env.get("VICITY_STREAM_AUTO"), None);
        assert_eq!(
            p.cmd,
            [
                "--console",
                "series-s",
                "--stream-budget",
                "4000",
                "--card-budget",
                "7000"
            ]
        );
        assert_eq!(p.game["lod_scale"], "0.5");
    }

    #[test]
    fn detail_presets() {
        let amd = hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16);
        let game = |pairs: &[(&str, &str)]| plan(&amd, &settings(pairs), &Ctx::default()).game;
        // Profile (or anything not a preset): the profile's detail, as before.
        assert_eq!(game(&[]), game(&[("DetailPreset", "Profile")]));
        assert_eq!(game(&[("DetailPreset", "Nope")]), game(&[]));
        // Every preset sets only keys every start writes, so leaving it writes the title's own back.
        for (name, table) in DETAIL_PRESETS {
            for (k, _) in *table {
                assert!(GAME_KEYS.contains(k), "{name}: {k}");
            }
            let g = game(&[("DetailPreset", name)]);
            for k in GAME_KEYS {
                assert!(g.contains_key(*k), "{name}: {k}");
            }
            // Global illumination never ultra; ray-traced sun shadows never low.
            assert_ne!(g["global_illumination_quality"], "ultra", "{name}");
            assert_ne!(g["rt_directional_shadows"], "low", "{name}");
        }
        let g = game(&[("DetailPreset", "potato")]);
        assert_eq!(g["texture_detail"], "2 levels down");
        assert_eq!(g["lod_scale"], "0.5");
        assert_eq!(g["bvh_quality"], "low");
        // Low is Low end's detail with the ray-tracing structures at low; Ultra is Ultra's; High the title's own.
        let low_end = plan(&amd, &settings(&[("Profile", "Low end")]), &Ctx::default()).game;
        let mut low = game(&[("DetailPreset", "Low")]);
        assert_eq!(
            low.insert("bvh_quality".into(), "default".into())
                .as_deref(),
            Some("low")
        );
        assert_eq!(low, low_end);
        let ultra = plan(&amd, &settings(&[("Profile", "Ultra")]), &Ctx::default()).game;
        assert_eq!(game(&[("DetailPreset", "\u{2605} Ultra")]), ultra);
        assert_eq!(game(&[("DetailPreset", "High")]), game(&[]));
        // The preset over a Low end profile; a Detail pick over the preset.
        let p = plan(
            &amd,
            &settings(&[
                ("Profile", "Low end"),
                ("DetailPreset", "Medium"),
                ("D_lod_scale", "1"),
            ]),
            &Ctx::default(),
        );
        assert_eq!(p.game["texture_detail"], "full");
        assert_eq!(p.game["lod_scale"], "1");
        assert_eq!(p.cmd, ["--console", "series-s"]);
        assert!(p.summary.contains(", Medium detail"), "{}", p.summary);
    }

    #[test]
    fn anisotropy_follows_effective_detail_and_allows_overrides() {
        let amd = hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16);
        let af = |pairs: &[(&str, &str)]| {
            plan(&amd, &settings(pairs), &Ctx::default())
                .env
                .val("VICITY_ANISOTROPY")
                .to_owned()
        };
        assert_eq!(af(&[("Profile", "Ultra")]), "16");
        assert_eq!(af(&[("DetailPreset", "Ultra")]), "16");
        assert_eq!(af(&[("Profile", "Ultra"), ("DetailPreset", "High")]), "");
        assert_eq!(af(&[("Profile", "Ultra"), ("Extra", "anisotropy=0")]), "0");
        assert_eq!(af(&[("Profile", "Ultra"), ("Anisotropy", "Original")]), "0");
        assert_eq!(af(&[("Profile", "Ultra"), ("Anisotropy", "3x")]), "16");
        assert_eq!(af(&[("Anisotropy", "8X"), ("Extra", "anisotropy=1")]), "1");
        assert_eq!(af(&[("Anisotropy", "\u{2605} 16x")]), "16");
        for level in ["1", "2", "4", "8", "16"] {
            let value = format!("{level}x");
            assert_eq!(af(&[("Profile", "Ultra"), ("Anisotropy", &value)]), level);
            assert_eq!(
                af(&[("DetailPreset", "Low"), ("Anisotropy", &value)]),
                level
            );
        }
    }

    #[test]
    fn advanced_detail_is_opt_in_and_presets_leave_manual_values_alone() {
        let amd = hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16);
        let mut s = settings(&[("Profile", "Ultra")]);
        let base = plan(&amd, &s, &Ctx::default());
        assert_eq!(base.env.val("VICITY_THEME_ACCENT"), "#FF802B");
        assert_eq!(base.env.val("VICITY_THEME_BG"), "#101013");
        for &d in ADVANCED_DETAIL {
            assert_eq!(s.get(d), "Profile", "{d}");
            let key = d.strip_prefix("D_").unwrap();
            if !GAME_KEYS.contains(&key) {
                assert!(!base.game.contains_key(key), "{key}");
            }
        }
        s.set("D_manual_mip_bias", "-0.5");
        s.set("D_tex_lod_scale_global", "2");
        s.set("D_shadow_grass_shadows", "medium");
        s.set("D_grass_lod", "0.75");
        s.set("DetailPreset", "Low");
        let p = plan(&amd, &s, &Ctx::default());
        assert_eq!(p.game["manual_mip_bias"], "-0.5");
        assert_eq!(p.game["tex_lod_scale_global"], "2");
        assert_eq!(p.game["shadow_grass_shadows"], "medium");
        assert_eq!(p.game["grass_lod"], "0.75");
        assert_eq!(p.game["lod_scale"], "0.5");
    }

    #[test]
    fn caption_note_names_profile_and_preset() {
        let amd = hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16);
        let note = |pairs: &[(&str, &str)]| {
            plan(&amd, &settings(pairs), &Ctx::default())
                .env
                .val("VICITY_CAPTION_NOTE")
                .to_owned()
        };
        assert_eq!(note(&[("Profile", "High end")]), "High end");
        assert_eq!(note(&[("Profile", "Low end")]), "Low end");
        assert_eq!(
            note(&[("Profile", "Ultra"), ("DetailPreset", "\u{2605} Ultra")]),
            "Ultra, Ultra detail"
        );
        assert_eq!(
            note(&[("Profile", "Low end"), ("DetailPreset", "Medium")]),
            "Low end, Medium detail"
        );
        // Not a preset: the profile alone.
        assert_eq!(
            note(&[("Profile", "High end"), ("DetailPreset", "Nope")]),
            "High end"
        );
        // An Advanced switch gives its own.
        assert_eq!(
            note(&[
                ("Profile", "High end"),
                ("Extra", "VICITY_CAPTION_NOTE=Mine")
            ]),
            "Mine"
        );
        assert_eq!(
            note(&[("Profile", "High end"), ("Extra", "caption_note=Mine")]),
            "Mine"
        );
    }

    #[test]
    fn overrides_follow_low_vram_defaults_too() {
        let low = hw("AMD Radeon RX 7600", "RDNA3", false, 8, 32, 12);
        let s = settings(&[(
            "Extra",
            "stream_auto=0;stream_floor_mb=2200;JAXE_STREAM_FLOOR_MB=2400;COOP=1",
        )]);
        let p = plan(&low, &s, &Ctx::default());
        assert_eq!(p.env.get("VICITY_STREAM_AUTO"), Some("0"));
        assert_eq!(p.env.get("VICITY_STREAM_FLOOR_MB"), Some("2400"));
        assert_eq!(p.env.get("VICITY_COOP"), None);
    }

    #[test]
    fn switch_spellings() {
        let amd = hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16);
        let env = |extra: &str| plan(&amd, &settings(&[("Extra", extra)]), &Ctx::default()).env;
        // Three spellings of one switch, in any letter case: the engine's VICITY_ name.
        for extra in [
            "CAPTION=detail",
            "VICITY_CAPTION=detail",
            "JAXE_CAPTION=detail",
            "Jaxe_Caption=detail",
            " caption= detail ",
            "Vicity_Caption=detail",
        ] {
            let e = env(extra);
            assert_eq!(e.get("VICITY_CAPTION"), Some("detail"), "{extra:?}");
            assert!(
                e.0.iter().all(|(k, _)| *k == k.to_ascii_uppercase()),
                "{extra:?}"
            );
        }
        // The later of two spellings wins.
        let e = env("CAPTION=one; VICITY_CAPTION=two ;jaxe_caption=three");
        assert_eq!(e.get("VICITY_CAPTION"), Some("three"));
        assert_eq!(
            e.0.iter().filter(|(k, _)| is(k, "VICITY_CAPTION")).count(),
            1
        );
        // Over the launcher's own value, in any spelling.
        assert_eq!(env("AMBIENT=0.5").get("VICITY_AMBIENT"), Some("0.5"));
        assert_eq!(env("upscaler=xess").get("VICITY_UPSCALER"), Some("xess"));
        // One prefix is taken off, not two; a prefix alone or a name that is not one is dropped.
        assert_eq!(env("JAXE_VICITY_X=1").get("VICITY_VICITY_X"), Some("1"));
        assert_eq!(env("VICITY_JAXE_X=1").get("VICITY_JAXE_X"), Some("1"));
        for bad in [
            "VICITY_=1",
            "JAXE_=1",
            "=1",
            "A B=1",
            "A-B=1",
            "\u{e9}=1",
            "X=a\nb",
            "CAPTION =1",
        ] {
            assert_eq!(env(bad).0, env("").0, "{bad:?}");
        }
        // CARD_BUDGET_MB in any spelling, the last one given.
        let p = plan(
            &amd,
            &settings(&[("Extra", "card_budget_mb=6000;VICITY_CARD_BUDGET_MB=7000")]),
            &Ctx::default(),
        );
        assert_eq!(p.cmd[p.cmd.len() - 2..], ["--card-budget", "7000"]);
        // The Tune benchmark's switch, in every spelling.
        for kv in [
            "VICITY_INPUT_SCRIPT=x",
            " input_script=x",
            "Vicity_Input_Script=x",
        ] {
            assert!(is_input_script(kv), "{kv:?}");
        }
        for kv in [
            "VICITY_INPUT_SCRIPTS=x",
            "INPUT_SCRIPT",
            "VICITY_VICITY_INPUT_SCRIPT=x",
        ] {
            assert!(!is_input_script(kv), "{kv:?}");
        }
    }

    #[test]
    fn frame_generation_picks() {
        let amd = hw("AMD Radeon RX 7800 XT", "RDNA3", false, 16, 32, 16);
        let p = plan(
            &amd,
            &settings(&[("FrameGen", "ANR 3x (OptiScaler)"), ("Upscaler", "Off")]),
            &Ctx::default(),
        );
        assert_eq!(p.env.get("VICITY_FRAME_GENERATION"), Some("3x"));
        assert_eq!(p.env.get("VICITY_UPSCALER"), Some("fsr"));
        assert_eq!(p.env.get("VICITY_UPSCALER_SCALE"), Some("1.0"));
        assert_eq!(p.opti.as_ref().map(|o| o.mode.as_str()), Some("anr"));
        let p = plan(
            &amd,
            &settings(&[("FrameRate", "30 game, 60 shown")]),
            &Ctx::default(),
        );
        assert_eq!(p.env.get("VICITY_XESS_FG"), Some("2"));
        assert_eq!(p.env.get("VICITY_FRAME_RATE"), Some("30"));
        assert!(p.summary.contains("+ XeSS 2x frame gen"));
        // The engine's own (experimental): 2x, from whichever upscaler of the engine's is on.
        let p = plan(
            &amd,
            &settings(&[("FrameGen", "MV 2x (experimental)"), ("Upscaler", "XeSS")]),
            &Ctx::default(),
        );
        assert_eq!(p.env.get("VICITY_FRAME_GENERATION"), Some("2x"));
        assert_eq!(p.env.get("VICITY_FRAME_GENERATOR"), Some("mv"));
        assert_eq!(p.env.get("VICITY_UPSCALER"), Some("xess"));
        assert_eq!(
            p.game.get("frame_generator").map(String::as_str),
            Some("mv")
        );
        assert!(p.opti.is_none());
        assert!(p.env.get("VICITY_FSR_FG_VERSION").is_none());
        let p = plan(
            &amd,
            &settings(&[("FrameGen", "MV 2x (experimental)"), ("Upscaler", "Off")]),
            &Ctx::default(),
        );
        assert_eq!(p.env.get("VICITY_UPSCALER"), Some("fsr"));
        assert_eq!(p.env.get("VICITY_UPSCALER_SCALE"), Some("1.0"));
        // DLSS is kept as the upscaler that gives it its inputs, as for FSR 2x.
        let p = plan(
            &hw("NVIDIA GeForce RTX 4070", "Other", true, 12, 32, 16),
            &settings(&[("FrameGen", "MV 2x (experimental)"), ("Upscaler", "DLSS")]),
            &Ctx::default(),
        );
        assert_eq!(p.env.get("VICITY_UPSCALER"), Some("dlss"));
        assert_eq!(p.env.get("VICITY_FRAME_GENERATOR"), Some("mv"));
    }

    #[test]
    fn ultrawide() {
        let ctx = Ctx {
            monitor_width: 3440,
            monitor_height: 1440,
            ultrawide_dll: "x.dll".into(),
            ..Default::default()
        };
        assert_eq!(
            ultrawide_size("Auto (this monitor)", &ctx).as_deref(),
            Some("3440x1440")
        );
        assert_eq!(
            ultrawide_size("2560x1080 (21:9)", &ctx).as_deref(),
            Some("2560x1080")
        );
        assert_eq!(ultrawide_size("Off", &ctx), None);
        let wide = Ctx {
            monitor_width: 2560,
            monitor_height: 1440,
            ..ctx
        };
        assert_eq!(ultrawide_size("Auto (this monitor)", &wide), None);
    }

    #[test]
    fn generation_keeps_the_selected_game_rate_unless_explicitly_limited() {
        let gpu = hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16);
        let ctx = Ctx {
            monitor_hz: 60,
            ..Default::default()
        };
        for fg in ["FSR 2x", "XeSS 2x", "ANR 4x (OptiScaler)"] {
            let p = plan(
                &gpu,
                &settings(&[("FrameGen", fg), ("FrameRate", "Uncapped")]),
                &ctx,
            );
            assert_eq!(p.env.get("VICITY_FG_REFRESH_CAP"), Some("0"));
            assert_eq!(p.env.get("VICITY_FRAME_RATE"), Some("0"));
        }
        let off = plan(&gpu, &settings(&[("FrameGen", "Off")]), &ctx);
        assert_eq!(off.env.get("VICITY_FG_REFRESH_CAP"), None);
        let held = plan(
            &gpu,
            &settings(&[
                ("FrameGen", "FSR 2x"),
                ("FrameRate", "60"),
                ("Extra", "VICITY_FG_REFRESH_CAP=1"),
            ]),
            &ctx,
        );
        assert_eq!(held.env.get("VICITY_FG_REFRESH_CAP"), Some("1"));
        assert_eq!(held.env.get("VICITY_FRAME_RATE"), Some("60"));
        assert!(held.summary.contains("game held to 30 fps"));
    }

    #[test]
    fn refresh_note_for_frame_generation() {
        // The user's pick: 60 fps cap + FSR 2x on a 60 Hz display.
        assert_eq!(
            refresh_note("FSR 2x", "60", "", 60).as_deref(),
            Some(", game held to 30 fps on this 60 Hz display")
        );
        assert_eq!(
            refresh_note("FSR 2x", "60", " OFF ", 60).as_deref(),
            Some(", no refresh cap (60 Hz display)")
        );
        // Fits the display, refresh not known, frame generation off: nothing said.
        assert_eq!(refresh_note("FSR 2x", "30", "", 60), None);
        assert_eq!(refresh_note("XeSS 2x", "60", "", 144), None);
        assert_eq!(refresh_note("FSR 2x", "60", "", 0), None);
        assert_eq!(refresh_note("Off", "60", "", 60), None);
        // Uncapped (0, junk) is above any refresh; the multiplier of each pick.
        assert_eq!(
            refresh_note("XeSS 3x (OptiScaler)", "0", "", 144).as_deref(),
            Some(", game held to 48 fps on this 144 Hz display")
        );
        assert_eq!(
            refresh_note("ANR 4x (OptiScaler)", "99999", "", 165).as_deref(),
            Some(", game held to 41 fps on this 165 Hz display")
        );
        // As the engine reads the cap: +30 and 00060 are numbers; full-width digits are not (uncapped).
        assert_eq!(refresh_note("FSR 2x", "+30", "", 60), None);
        assert_eq!(
            refresh_note("FSR 2x", "00060", "", 60).as_deref(),
            Some(", game held to 30 fps on this 60 Hz display")
        );
        assert_eq!(
            refresh_note("FSR 2x", "\u{ff16}\u{ff10}", "", 60).as_deref(),
            Some(", game held to 30 fps on this 60 Hz display")
        );
        // 59.94 Hz (Windows says 59): 30 x 2 fits, as the engine does not hold it; 60 x 2 is held to 30.
        assert_eq!(refresh_note("XeSS 2x", "30", "", 59), None);
        assert_eq!(
            refresh_note("FSR 2x", "60", "", 59).as_deref(),
            Some(", game held to 30 fps on this 60 Hz display")
        );
        assert_eq!(
            refresh_note("XeSS 4x", "60", "", 120).as_deref(),
            Some(", game held to 30 fps on this 120 Hz display")
        );
        let p = plan(
            &hw("AMD Radeon RX 9070 XT", "RDNA4", false, 16, 32, 16),
            &settings(&[("FrameRate", "60"), ("FrameGen", "FSR 2x")]),
            &Ctx {
                monitor_width: 1920,
                monitor_height: 1080,
                monitor_hz: 60,
                ..Default::default()
            },
        );
        assert!(
            p.summary
                .contains("60 fps + FSR 2x frame gen, no refresh cap (60 Hz display)"),
            "{}",
            p.summary
        );
    }

    /// Get-Launch itself against this port: `VICITY_PARITY=<dir>` with
    /// `cases.json` and `expected.json` from `launcher/tools/parity.ps1`.
    #[test]
    fn parity() {
        let Some(dir) = std::env::var_os("VICITY_PARITY") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let cases: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(dir.join("cases.json")).unwrap()).unwrap();
        let expected: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(dir.join("expected.json")).unwrap()).unwrap();
        assert_eq!(cases.len(), expected.len());
        let mut bad = 0;
        for (i, (c, want)) in cases.iter().zip(&expected).enumerate() {
            let h = &c["hw"];
            let hw = Hardware {
                gpu: h["Gpu"].as_str().unwrap().into(),
                family: h["Gen"].as_str().unwrap().into(),
                rtx: h["Rtx"].as_bool().unwrap(),
                vram_gb: h["VramGB"].as_u64().unwrap() as u32,
                ram_gb: h["RamGB"].as_u64().unwrap() as u32,
                threads: h["Threads"].as_u64().unwrap() as u32,
                ..Default::default()
            };
            let entries: Entries = c["s"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect();
            let ctx = Ctx {
                monitor_width: c["mw"].as_u64().unwrap() as u32,
                monitor_height: c["mh"].as_u64().unwrap() as u32,
                monitor_hz: h["Hz"].as_u64().unwrap_or(0) as u32,
                mode_height: h["ModeHeight"].as_u64().unwrap_or(0) as u32,
                release: c["release"].as_str().unwrap().into(),
                ultrawide_dll: c["uw"].as_str().unwrap().into(),
            };
            let p = plan(&hw, &Settings::from_entries(&entries), &ctx);
            let env: BTreeMap<String, String> = p
                .env
                .0
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, v)| (k.to_ascii_uppercase(), v.clone()))
                .collect();
            let want_env: BTreeMap<String, String> = want["Env"]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(_, v)| !v.as_str().unwrap().is_empty())
                .map(|(k, v)| (k.to_ascii_uppercase(), v.as_str().unwrap().to_owned()))
                .collect();
            let want_game: BTreeMap<String, String> = want["Game"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect();
            let want_cmd: Vec<String> = want["Cmd"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect();
            let want_opti = &want["Opti"];
            let opti_ok = match (&p.opti, want_opti.is_null()) {
                (None, true) => true,
                (Some(o), false) => {
                    o.mode == want_opti["Mode"].as_str().unwrap()
                        && u64::from(o.count) == want_opti["Count"].as_u64().unwrap()
                        && o.upscaler == want_opti["Upscaler"].as_str().unwrap()
                        && o.fsr31 == want_opti["Fsr31"].as_bool().unwrap()
                }
                _ => false,
            };
            let ok = env == want_env
                && p.game == want_game
                && p.cmd == want_cmd
                && p.summary == want["Summary"].as_str().unwrap()
                && opti_ok;
            if !ok {
                bad += 1;
                if bad <= 5 {
                    eprintln!("case {i}: {}", c);
                    if env != want_env {
                        for (k, v) in &want_env {
                            if env.get(k) != Some(v) {
                                eprintln!("  env {k}: ps {v:?} rust {:?}", env.get(k));
                            }
                        }
                        for (k, v) in &env {
                            if !want_env.contains_key(k) {
                                eprintln!("  env {k}: ps none rust {v:?}");
                            }
                        }
                    }
                    if p.game != want_game {
                        eprintln!("  game ps {want_game:?}\n  game rust {:?}", p.game);
                    }
                    if p.cmd != want_cmd {
                        eprintln!("  cmd ps {want_cmd:?} rust {:?}", p.cmd);
                    }
                    if p.summary != want["Summary"].as_str().unwrap() {
                        eprintln!("  sum ps {}\n  sum rust {}", want["Summary"], p.summary);
                    }
                    if !opti_ok {
                        eprintln!("  opti ps {want_opti} rust {:?}", p.opti);
                    }
                }
            }
        }
        assert_eq!(bad, 0, "{bad} of {} cases differ", cases.len());
        eprintln!("parity: {} cases match", cases.len());
    }
}
