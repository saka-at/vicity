import text from "./options.en.json" with { type: "json" };
// Advanced controls are explicit launch overrides. No value means that the
// profile, in-game settings and engine can pick their usual defaults.
export interface Option {
  key: string;
  group: string;
  label: string;
  hint: string;
  values?: [string, string][];
  min?: number;
  max?: number;
  step?: number;
}

const toggle: [string, string][] = [["1", text.common_choice_1], ["0", text.common_choice_0]];

export const options: Option[] = [
  // vicity-gpu/{caption,planes,host}, vicity-hle/modules/theme
  {
    key: "VICITY_CAPTION", group: text.caption_group, label: text.caption_label,
    hint: text.caption_hint,
    values: [["short", text.caption_choice_short], ["detail", text.caption_choice_detail], ["off", text.caption_choice_off]],
  },
  {
    key: "VICITY_DARK_TITLE", group: text.dark_title_group, label: text.dark_title_label,
    hint: text.dark_title_hint,
    values: [["auto", text.dark_title_choice_auto], ["1", text.dark_title_choice_1], ["0", text.dark_title_choice_0]],
  },
  {
    key: "VICITY_STRETCH", group: text.stretch_group, label: text.stretch_label,
    hint: text.stretch_hint,
    values: [["0", text.stretch_choice_0], ["1", text.stretch_choice_1]],
  },
  {
    key: "VICITY_NO_TEARING", group: text.no_tearing_group, label: text.no_tearing_label,
    hint: text.no_tearing_hint,
    values: [["0", text.no_tearing_choice_0], ["1", text.no_tearing_choice_1]],
  },

  // vicity-gpu/{frame,fgrate,hudless,fsrfg}, vicity-hle/settings
  {
    key: "VICITY_FRAME_RATE", group: text.frame_rate_group, label: text.frame_rate_label,
    hint: text.frame_rate_hint,
    min: 0, max: 1000, step: 1,
  },
  {
    key: "VICITY_FG_REFRESH_CAP", group: text.fg_refresh_cap_group, label: text.fg_refresh_cap_label,
    hint: text.fg_refresh_cap_hint,
    values: toggle,
  },
  {
    key: "VICITY_EVEN_PACING", group: text.even_pacing_group, label: text.even_pacing_label,
    hint: text.even_pacing_hint,
    values: toggle,
  },
  {
    key: "VICITY_FG_HUDLESS", group: text.fg_hudless_group, label: text.fg_hudless_label,
    hint: text.fg_hudless_hint,
    values: toggle,
  },
  {
    key: "VICITY_FSR_FG_VERSION", group: text.fsr_fg_version_group, label: text.fsr_fg_version_label,
    hint: text.fsr_fg_version_hint,
    values: [["3.1", text.fsr_fg_version_choice_3_1], ["4.0", text.fsr_fg_version_choice_4_0], ["4.1", text.fsr_fg_version_choice_4_1]],
  },
  {
    key: "VICITY_REFLEX", group: text.reflex_group, label: text.reflex_label,
    hint: text.reflex_hint,
    values: [["off", text.reflex_choice_off], ["on", text.reflex_choice_on], ["boost", text.reflex_choice_boost]],
  },

  // vicity-hle/settings, vicity-gpu/{dlss,xess,rt,ambient}, apps/vicity/weather
  {
    key: "VICITY_UPSCALER_SCALE", group: text.upscaler_scale_group, label: text.upscaler_scale_label,
    hint: text.upscaler_scale_hint,
    min: 0.33, max: 1, step: 0.0001,
  },
  {
    key: "VICITY_DLSS_PRESET", group: text.dlss_preset_group, label: text.dlss_preset_label,
    hint: text.dlss_preset_hint,
    values: Array.from("ABCDEFGHIJKLMNO", (letter): [string, string] => [letter, letter]),
  },
  {
    key: "VICITY_DLSS_JITTER", group: text.dlss_jitter_group, label: text.dlss_jitter_label,
    hint: text.dlss_jitter_hint,
    values: [["negate", text.dlss_jitter_choice_negate]],
  },
  {
    key: "VICITY_XESS_JITTER", group: text.xess_jitter_group, label: text.xess_jitter_label,
    hint: text.xess_jitter_hint,
    values: [["negate", text.xess_jitter_choice_negate]],
  },
  {
    key: "VICITY_RT_FAST_TRACE", group: text.rt_fast_trace_group, label: text.rt_fast_trace_label,
    hint: text.rt_fast_trace_hint,
    values: [["1", text.rt_fast_trace_choice_1], ["0", text.rt_fast_trace_choice_0]],
  },
  {
    key: "VICITY_AMBIENT", group: text.ambient_group, label: text.ambient_label,
    hint: text.ambient_hint,
    min: 0, max: 4, step: 0.05,
  },
  {
    key: "VICITY_WEATHER_FIX", group: text.weather_fix_group, label: text.weather_fix_label,
    hint: text.weather_fix_hint,
    values: toggle,
  },

  // vicity-gpu/pipeline/{make,resident}, memory_saver, mips, host
  {
    key: "VICITY_PRELOAD", group: text.preload_group, label: text.preload_label,
    hint: text.preload_hint,
    values: toggle,
  },
  {
    key: "VICITY_PRELOAD_GRAPHICS", group: text.preload_graphics_group, label: text.preload_graphics_label,
    hint: text.preload_graphics_hint,
    min: 0, max: 8192, step: 1,
  },
  {
    key: "VICITY_PRELOAD_LATE", group: text.preload_late_group, label: text.preload_late_label,
    hint: text.preload_late_hint,
    min: 0, max: 64, step: 1,
  },
  {
    key: "VICITY_MEMORY_SAVER", group: text.memory_saver_group, label: text.memory_saver_label,
    hint: text.memory_saver_hint,
    values: [["auto", text.memory_saver_choice_auto], ...toggle],
  },
  {
    key: "VICITY_HOST_RAM_FLOOR_MB", group: text.host_ram_floor_mb_group, label: text.host_ram_floor_mb_label,
    hint: text.host_ram_floor_mb_hint,
    values: [["768", text.host_ram_floor_mb_choice_768], ["1024", text.host_ram_floor_mb_choice_1024], ["2048", text.host_ram_floor_mb_choice_2048], ["4096", text.host_ram_floor_mb_choice_4096]],
  },
  {
    key: "VICITY_KEPT_MIPS_MB", group: text.kept_mips_mb_group, label: text.kept_mips_mb_label,
    hint: text.kept_mips_mb_hint,
    values: [["128", text.kept_mips_mb_choice_128], ["256", text.kept_mips_mb_choice_256], ["384", text.kept_mips_mb_choice_384], ["512", text.kept_mips_mb_choice_512]],
  },
  // vicity-hle/modules/dstorage and dstorage/store
  {
    key: "VICITY_DSTORAGE_CACHE_GB", group: text.dstorage_cache_gb_group, label: text.dstorage_cache_gb_label,
    hint: text.dstorage_cache_gb_hint,
    min: 0, max: 256, step: 1,
  },
  {
    key: "VICITY_DSTORAGE_STAGING_MB", group: text.dstorage_staging_mb_group, label: text.dstorage_staging_mb_label,
    hint: text.dstorage_staging_mb_hint,
    min: 32, max: 512, step: 1,
  },

  // vicity-gpu/{queues,perflog,overlay/adlx}, vicity-hle/{runtime,modules/placement}
  {
    key: "VICITY_CORES", group: text.cores_group, label: text.cores_label,
    hint: text.cores_hint,
    values: [["fast", text.cores_choice_fast], ["free", text.cores_choice_free], ["title", text.cores_choice_title]],
  },
  {
    key: "VICITY_PROCESS_PRIORITY", group: text.process_priority_group, label: text.process_priority_label,
    hint: text.process_priority_hint,
    values: [["1", text.process_priority_choice_1], ["normal", text.process_priority_choice_normal]],
  },
  {
    key: "VICITY_ASYNC_COMPUTE", group: text.async_compute_group, label: text.async_compute_label,
    hint: text.async_compute_hint,
    values: toggle,
  },
  {
    key: "VICITY_ADLX", group: text.adlx_group, label: text.adlx_label,
    hint: text.adlx_hint,
    values: toggle,
  },
  {
    key: "VICITY_PERF_LOG", group: text.perf_log_group, label: text.perf_log_label,
    hint: text.perf_log_hint,
    values: toggle,
  },

  // vicity-hle/modules/gameinput/{mnk,native_mouse}, apps/vicity/hooks
  {
    key: "VICITY_NATIVE_MOUSE", group: text.native_mouse_group, label: text.native_mouse_label,
    hint: text.native_mouse_hint,
    values: [["1", text.native_mouse_choice_1], ["0", text.native_mouse_choice_0]],
  },
  {
    key: "VICITY_MOUSE_SENS", group: text.mouse_sens_group, label: text.mouse_sens_label,
    hint: text.mouse_sens_hint,
    min: 0.0002, max: 0.015, step: 0.0001,
  },
  {
    key: "VICITY_MOUSE_INVERT_Y", group: text.mouse_invert_y_group, label: text.mouse_invert_y_label,
    hint: text.mouse_invert_y_hint,
    values: toggle,
  },
  {
    key: "VICITY_TURN_LIMIT", group: text.turn_limit_group, label: text.turn_limit_label,
    hint: text.turn_limit_hint,
    values: [["1", text.turn_limit_choice_1], ["0", text.turn_limit_choice_0]],
  },
  {
    key: "VICITY_VEHICLE_AUTO_CENTER", group: text.vehicle_auto_center_group, label: text.vehicle_auto_center_label,
    hint: text.vehicle_auto_center_hint,
    values: [["auto", text.vehicle_auto_center_choice_auto], ["on", text.vehicle_auto_center_choice_on], ["off", text.vehicle_auto_center_choice_off]],
  },
  {
    key: "VICITY_MENU_MOUSE", group: text.menu_mouse_group, label: text.menu_mouse_label,
    hint: text.menu_mouse_hint,
    values: toggle,
  },
  {
    key: "VICITY_KEY_STICK_MENU", group: text.key_stick_menu_group, label: text.key_stick_menu_label,
    hint: text.key_stick_menu_hint,
    min: 0.1, max: 1, step: 0.1,
  },
  {
    key: "VICITY_MAP_DRAG_SENS", group: text.map_drag_sens_group, label: text.map_drag_sens_label,
    hint: text.map_drag_sens_hint,
    min: 0.05, max: 50, step: 0.05,
  },
  {
    key: "VICITY_MAP_DRAG_INVERT", group: text.map_drag_invert_group, label: text.map_drag_invert_label,
    hint: text.map_drag_invert_hint,
    values: toggle,
  },
  {
    key: "VICITY_WHEEL_SENS", group: text.wheel_sens_group, label: text.wheel_sens_label,
    hint: text.wheel_sens_hint,
    min: 0.0005, max: 0.1, step: 0.0005,
  },
  {
    key: "VICITY_WHEEL_SCROLL_INVERT", group: text.wheel_scroll_invert_group, label: text.wheel_scroll_invert_label,
    hint: text.wheel_scroll_invert_hint,
    values: toggle,
  },

  // vicity-hle/modules/gameinput/{playstation,ps5_trigger,haptics}
  {
    key: "VICITY_DUALSENSE", group: text.dualsense_group, label: text.dualsense_label,
    hint: text.dualsense_hint,
    values: [["auto", text.dualsense_choice_auto], ["1", text.dualsense_choice_1], ["0", text.dualsense_choice_0]],
  },
  {
    key: "VICITY_DS_TRIGGERS", group: text.ds_triggers_group, label: text.ds_triggers_label,
    hint: text.ds_triggers_hint,
    values: [["auto", text.ds_triggers_choice_auto], ...toggle],
  },
  {
    key: "VICITY_DS_TRIGGER_STRENGTH", group: text.ds_trigger_strength_group, label: text.ds_trigger_strength_label,
    hint: text.ds_trigger_strength_hint,
    values: [["weak", text.ds_trigger_strength_choice_weak], ["medium", text.ds_trigger_strength_choice_medium], ["strong", text.ds_trigger_strength_choice_strong]],
  },
  {
    key: "VICITY_DS_LIGHTBAR", group: text.ds_lightbar_group, label: text.ds_lightbar_label,
    hint: text.ds_lightbar_hint,
    values: [["amber", text.ds_lightbar_choice_amber], ["red", text.ds_lightbar_choice_red], ["magenta", text.ds_lightbar_choice_magenta], ["white", text.ds_lightbar_choice_white], ["008CFF", text.ds_lightbar_choice_008CFF], ["000000", text.ds_lightbar_choice_000000]],
  },
  {
    key: "VICITY_DS_HAPTICS", group: text.ds_haptics_group, label: text.ds_haptics_label,
    hint: text.ds_haptics_hint,
    values: [["auto", text.ds_haptics_choice_auto], ...toggle],
  },
  {
    key: "VICITY_HAPTICS_GAIN_DB", group: text.haptics_gain_db_group, label: text.haptics_gain_db_label,
    hint: text.haptics_gain_db_hint,
    min: -24, max: 24, step: 1,
  },
];
