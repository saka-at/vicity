import { binding, keycap, mouse, mouseLegend, mouseNames, settingHelp, shortcuts } from "./inputs";
import { persistence } from "./persistence";
import { bindDepth, landscapes, ribbon } from "./depth";
import { searchIndex, type SearchEntry } from "./search";
import { options } from "./options";
import optionEN from "./options.en.json" with { type: "json" };
import optionDE from "./options.de.json";
import argumentNames from "./argumentNames.json";
import { editOverride, linkedSettings, overrides, switchName } from "./arguments";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ask, open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { detailState, type Presets } from "./detail";
import { noPickHeading, noPickReason, tuneRow, type TuneReport, type TuneRun } from "./tune";
import { displayPlan, outputModes, outputPatch } from "./display";
import { delta, differences, frameAt, path, plot, rivals, runId, step, ticks, type Frame, type HistRow, type HistRun, type HistSegment, type History } from "./history";
import { logo } from "./logo";
import guides from "./guides.json";
import catalog from "./discover.json";
import compatData from "./compat.json";
import { Inventory, installKey, installState, refreshState, testKey, testedWith, testVersion, upstreamOf, type Compat, type Installed, type Releases, type TestEnv } from "./modstatus";
import { DEFAULTS, PAGES, PROFILES, STAR, choiceLists, findSetting, helpOf, labelOf, unstar, type Ctx, type Setting } from "./schema";
import { escape as esc, languageCode, setLanguage, t, th, tn } from "./i18n";

// ---- backend ----------------------------------------------------------------

interface Hardware { gpu: string; family: string; vendor: string; rtx: boolean; vramGb: number; ramGb: number; threads: number; cpu: string; monitorWidth: number; monitorHeight: number; modeHeight?: number }
interface Auto { profile: string; upscaler: string; why: string[] }
/** Settings recommended for this PC (`hardware::recommend`): taken only when the player says so. */
interface Pick { key: string; value: string; why: string }
interface Recommendation { signature: string; picks: Pick[]; notes: string[] }
interface Title { exe: string; titleId: string }
interface Boot { backupBudget?: number; recoveryPending?: boolean; restored?: boolean; lastAddons?: string; detailPresets: Presets; root: string; rootOk: boolean; rootProblem: string | null; version: string; launcherVersion: string; settings: Record<string, string>; title: Title | null; hardware: Hardware; auto: Auto; recommend: Recommendation; support: boolean }
interface CacheInfo { path: string; bytes: number; files: number; hasPipelines: boolean }
/** The shader compile's progress (`compile-progress`): a step before it runs, then the count. */
interface Step { say: string; done: number; total: number; secs: number }
interface Compiled { total: number; left: number; secs: number; stopped: boolean; log: string }
/** A crash of the game the launcher has not asked about yet. */
interface Crash { deviceRemoved: boolean }
/** The newest release against this install (`update_check`). */
interface UpdateInfo { current: string; latest: string; newer: boolean; name: string; notes: string; page: string; published: string; size: number; checksum: boolean }
/** How far an update's install is (`update-progress`). */
interface UpdateStep { say: string; done: number; total: number }
/** The previous version an update keeps until the new engine shows frames. */
interface Kept { from: string; to: string; state: string }
interface SetupLink { id: string; label: string }
interface SetupFix { label: string; changes: string[]; admin: boolean; restart: boolean; undo: string }
/** One check of the PC setup page. */
interface SetupCheck { id: string; title: string; status: "ok" | "warn" | "bad" | "info"; detail: string; advice: string | null; links: SetupLink[]; fix: SetupFix | null }
/** One file of the game folder against the known list (`verify`): unchecked is a big file of the right size not hashed yet. */
interface GameFile { path: string; state: "verified" | "missing" | "different" | "unchecked" | "unlisted"; size: number; expected: number }
/** The game folder's check. `build` is "" with no known list for this game; `signature` names the missing and differing files. */
interface GameCheck { build: string; version: string; files: GameFile[]; verified: number; missing: number; different: number; unchecked: number; unlisted: number; signature: string; acknowledged: boolean; cancelled: boolean }
/** How far the full check is (`verify-progress`), in bytes and files. */
interface VerifyProgress { done: number; total: number; filesDone: number; files: number; current: string }

// The browser and macOS preview share mock data. Both Tauri shells have native window controls.
// ?demo=running, ?demo=preparing, ?demo=compiling, ?demo=crash and ?demo=nofolder show those states; ?demo=update a
// newer release, ?demo=update-error a failed check, ?demo=kept an update's previous version kept and ?demo=nomods
// an empty mods folder; ?demo=files game files that differ, ?demo=fullcheck the full check running; ?demo=add-error
// the Saves page's Compare and add refused after its safe backup.
// ?support=0: no PayPal link set (no Support button).
const nativeWindow = isTauri();
const demo = !nativeWindow || "__VICITY_PREVIEW__" in window;
const demoState = demo ? (new URLSearchParams(location.search).get("demo") ?? "") : "";
// i18n-ignore-start
// The preview speaks the language of ?lang= (a saved name, e.g. ?lang=Deutsch); its made-up backend texts use the
// backend's own keys, so they follow it too.
const demoLang = demo ? (new URLSearchParams(location.search).get("lang") ?? "") : "";
if (demoLang) await setLanguage(demoLang);
const demoBoot = (): Boot => ({
  detailPresets: {
    Potato: { D_lod_scale: "0.5", D_grass_lod: "0.25", D_small_cull_threshold: "4" },
    Low: { D_lod_scale: "0.5", D_grass_lod: "0.25", D_small_cull_threshold: "2" },
    Medium: { D_lod_scale: "0.75", D_grass_lod: "0.5", D_small_cull_threshold: "1" },
    High: {},
    Ultra: {
      D_texture_detail: "full", D_texture_streaming_quality: "ultra", D_lod_scale: "1.5", D_grass_lod: "1.5",
      D_small_cull_threshold: "0", D_directional_shadow_quality: "ultra", D_reflection_quality: "ultra",
      D_global_illumination_quality: "high", D_volumetrics_quality: "ultra", D_particle_quality: "ultra",
      D_hair_gpu_memory_budget: "ultra", D_rt_directional_shadows: "ultra", D_rt_dynamic_shadows: "on",
    },
  },
  root: "D:\\Games\\ViCity", rootOk: true, rootProblem: null, version: "2026.12.09.3", launcherVersion: "0.1.0",
  settings: { GameDir: demoState === "nofolder" ? "" : "D:\\Games\\Title", ...(demoLang ? { Language: demoLang } : {}) }, title: demoState === "nofolder" ? null : { exe: "game.exe", titleId: "1A2B3C4D" },
  hardware: { gpu: "NVIDIA GeForce RTX 5050", family: "Other", vendor: "NVIDIA", rtx: true, vramGb: 8, ramGb: 16, threads: 12, cpu: "AMD Ryzen 5 7600 6-Core Processor", monitorWidth: 2560, monitorHeight: 1440 },
  auto: { profile: "Low end", upscaler: "DLSS Performance", why: [t("hardware.auto.vram_low", { vram: 8, low: "Low end", high: "High end" }), t("hardware.auto.ram_low", { ram: 16, low: "Low end", high: "High end" }), t("hardware.auto.dlss")] },
  recommend: {
    signature: "1|NVIDIA GeForce RTX 5050|8|16|12",
    picks: [
      { key: "DetailPreset", value: "Low", why: t("hardware.rec.value_why", { value: "Low", why: t("hardware.rec.vram", { vram: 8 }) }) },
      { key: "Console", value: "Series S", why: t("hardware.rec.series_s_vram", { vram: 8 }) },
      { key: "Upscaler", value: "DLSS", why: "GeForce RTX: DLSS" },
      { key: "UpscaleQuality", value: "Balanced", why: t("hardware.rec.q_balanced", { value: "Balanced" }) },
      { key: "FrameGen", value: "Off", why: t("hardware.rec.fg_small_card", { value: "Off" }) },
      { key: "StreamBudget", value: "Auto", why: t("hardware.rec.stream_auto", { value: "Auto" }) },
    ],
    notes: [],
  },
  support: new URLSearchParams(location.search).get("support") !== "0",
});
/** Made-up saves, dated from now. */
function demoSaves() {
  const now = Math.floor(Date.now() / 1000);
  const slot = (slot: string, index: number, title: string, percent: number, ago: number) =>
    ({ slot, index, autosave: index === 15, title, percent, saved: now - ago });
  const stamp = (ago: number) => {
    const d = new Date((now - ago) * 1000);
    const p = (n: number) => String(n).padStart(2, "0");
    return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`;
  };
  const slots = [
    slot("SARC0015", 15, "(Autosave) Laying Pipe", 7.92, 1260),
    slot("SARC0000", 0, "Gone Fishing", 2.97, 86400 + 7200),
    slot("SARC0001", 1, "Imported save", 70.29, 4 * 86400),
    slot("SARC0002", 2, "Night Shift", 41.5, 9 * 86400),
  ];
  return {
    slots,
    backups: [
      { id: `save-${stamp(1300)}`, kind: "play", note: "", stamp: stamp(1300), slots: slots.slice(1) },
      { id: stamp(3 * 3600), kind: "own", note: t("saves.note.restoring"), stamp: stamp(3 * 3600), slots: slots.slice(0, 2) },
      { id: `save-${stamp(86400)}`, kind: "play", note: "", stamp: stamp(86400), slots: slots.slice(1) },
      { id: stamp(5 * 86400), kind: "own", note: "", stamp: stamp(5 * 86400), slots: slots.slice(2) },
    ],
  };
}
/** Made-up answers of the Saves page's Compare and add: two safe backups, an unknown folder, an unfinished one. */
function demoSafe() {
  const s = demoSaves().slots;
  const dest = "D:\\Games\\ViCity\\data\\1A2B3C4D";
  const area = `${dest}\\save-backups`;
  return {
    title: "1A2B3C4D", dest, area,
    backups: [
      { id: "1A2B3C4D-20261218-201500", path: `${area}\\1A2B3C4D-20261218-201500`, files: 14, bytes: 9_400_000, slots: s },
      { id: "1A2B3C4D-20261210-101500", path: `${area}\\1A2B3C4D-20261210-101500`, files: 9, bytes: 6_100_000, slots: s.slice(1, 3) },
    ],
    unknown: ["old copy"],
    unfinished: ["1A2B3C4D-20261217-093000.part"],
  };
}
/** A made-up compare: one slot the same, one different, one only in yours, one only in the source. */
function demoPreview() {
  const s = demoSaves().slots;
  const f = (path: string, state: string, here: number | null, there: number | null) => ({ path, state, here, there });
  return {
    title: "1A2B3C4D", dest: "D:\\Games\\ViCity\\data\\1A2B3C4D", source: "C:\\Users\\you\\Downloads\\saves.zip", kind: "zip", token: "demo-1",
    slots: [
      { container: "SARC0000~0123456789abcdef", state: "same", here: { slot: s[1], version: "v5" }, there: { slot: s[1], version: "v5" },
        files: [f("v5/data.sav", "same", 2_097_152, 2_097_152)], add: false, reason: "The same as yours: nothing to add.", newVersion: null, dropsHere: [] },
      { container: "SARC0001~0123456789abcdef", state: "different", here: { slot: s[2], version: "v3" }, there: { slot: { ...s[2], title: "Back in Town", percent: 74.1 }, version: "v2" },
        files: [f("v3/data.sav", "onlyHere", 2_310_144, null), f("v2/data.sav", "onlyThere", null, 2_402_304)], add: true, reason: "The source's save is added as v4 next to your v3.", newVersion: "v4", dropsHere: ["v3"] },
      { container: "SARC0002~0123456789abcdef", state: "onlyHere", here: { slot: s[3], version: "v4" }, there: null,
        files: [f("v4/data.sav", "onlyHere", 1_980_416, null)], add: false, reason: "Only in your saves: it stays as it is.", newVersion: null, dropsHere: [] },
      { container: "SARC0004~0123456789abcdef", state: "onlyThere", here: null, there: { slot: { ...s[2], slot: "SARC0004", index: 4, title: "Night Market", percent: 55.0 }, version: "v1" },
        files: [f("v1/data.sav", "onlyThere", null, 2_150_400)], add: true, reason: "Not in your saves: it is added as v1.", newVersion: "v1", dropsHere: [] },
    ],
    profiles: [{ name: "Player~0123456789abcdef", state: "different", files: [f("v9/data.sav", "different", 65_536, 61_440)], reason: "Profiles hold your controls and stats: they are never imported." }],
    storage: [f("settings.bin", "different", 4_096, 3_980)],
    storageNote: "Storage holds this PC's game settings, so it is never imported.",
    ignored: ["readme.txt", "screenshots\\1.png"],
    problems: ["Two folders for slot SARC0005 in the source: it is left out."],
  };
}
const demoUpdate: UpdateInfo = {
  current: "2026.12.09.3", latest: demoState === "update" ? "2026.12.11.1" : "2026.12.09.3", newer: demoState === "update",
  name: "ViCity 2026.12.11.1", published: "2026-12-11", size: 182_400_000, checksum: true, page: "https://github.com/saka-at/vicity/releases",
  notes: "Crash fixes\n- A crash after about 30 minutes while building descriptor tables\n- Blue sparks near water\nPicture\n- Smeared textures at native 4K",
};
const demoChecks = (): SetupCheck[] => [
  { id: "driver", title: t("pcsetup.driver.title"), status: "ok", detail: t("pcsetup.driver.version_dated", { card: "NVIDIA GeForce RTX 5050", version: "581.57", date: "10-21-2025" }), advice: null, links: [], fix: null },
  { id: "hags", title: t("pcsetup.hags.title"), status: "warn", detail: t("pcsetup.hags.off_rtx"), advice: t("pcsetup.hags.advice"), links: [{ id: "graphics", label: t("pcsetup.link.graphics") }], fix: null },
  { id: "gamemode", title: t("pcsetup.gamemode.title"), status: "ok", detail: t("pcsetup.on"), advice: null, links: [{ id: "gamemode", label: t("pcsetup.link.gamemode") }], fix: null },
  { id: "pagefile", title: t("pcsetup.pagefile.title"), status: "warn", detail: `${t("pcsetup.pagefile.fixed", { size: "4.0" })} ${t("pcsetup.pagefile.now", { pagefile: "4.0 GB", ram: "16 GB", total: "20 GB" })} ${t("pcsetup.pagefile.why")}`, advice: t("pcsetup.pagefile.advice"), links: [{ id: "virtualmemory", label: t("pcsetup.link.virtualmemory") }],
    fix: { label: t("pcsetup.pagefile.fix"), admin: true, restart: true, undo: t("pcsetup.pagefile.undo"), changes: [t("pcsetup.pagefile.change_auto"), t("pcsetup.pagefile.change_replace", { setting: "C:\\pagefile.sys 1024 4096" })] } },
  { id: "disk", title: t("pcsetup.disk.title"), status: "ok", detail: t("pcsetup.disk.free", { size: "212 GB", path: "C:\\Users\\you\\AppData\\Local\\vicity\\cache" }), advice: null, links: [{ id: "open:cache", label: t("pcsetup.link.cache") }], fix: null },
  { id: "tdr", title: t("pcsetup.tdr.title"), status: "ok", detail: t("pcsetup.tdr.defaults"), advice: null, links: [{ id: "tdr", label: t("pcsetup.link.tdr") }], fix: null },
  { id: "longpaths", title: t("pcsetup.longpaths.title"), status: "ok", detail: tn("pcsetup.longpaths.longest", 168), advice: null, links: [], fix: null },
  { id: "cfa", title: t("pcsetup.cfa.title"), status: "ok", detail: t("pcsetup.off"), advice: null, links: [], fix: null },
];

/** Made-up mods: one on with its files, one off, one of multiplayer's (managed), one loaded in its place elsewhere. */
const demoMods = () => ({
  folders: [{ place: "install", label: "mods", path: "D:\\Games\\ViCity\\mods" }, { place: "bin", label: "bin\\mods", path: "D:\\Games\\ViCity\\bin\\mods" }, { place: "user", label: "%LOCALAPPDATA%\\vicity\\mods", path: "C:\\Users\\you\\AppData\\Local\\vicity\\mods" }],
  mods: [
    { place: "install", folder: "mods", name: "FasterCars.asi", enabled: true, size: 412_672, modified: 1765300000, version: "1.2.0.0", product: "Faster Cars", description: "Faster Cars mod", sha256: "9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08", companions: ["FasterCars.ini"], managed: null, shadowed: null },
    { place: "install", folder: "mods", name: "sixm_host.dll", enabled: true, size: 88_064, modified: 1765100000, version: "", product: "", description: "", sha256: "60303AE22B998861BCE3B28F33EEC1BE758A213C86C93C076DBE9F558C11C752", companions: [], managed: t("mods.sixm_managed"), shadowed: null },
    { place: "install", folder: "mods\\disabled", name: "NoHud.dll", enabled: false, size: 51_200, modified: 1764900000, version: "0.9.3.0", product: "NoHud", description: "", sha256: "FD61A03AF4F77D870FC21E05E7E80678095C92D808CFB3B5C279EE04C74ACA13", companions: ["NoHud", "NoHud.log"], managed: null, shadowed: null },
    { place: "user", folder: "%LOCALAPPDATA%\\vicity\\mods", name: "fastercars.asi", enabled: true, size: 409_600, modified: 1763000000, version: "1.1.0.0", product: "Faster Cars", description: "", sha256: "A665A45920422F9D417E4867EFDC4FB8A04A1F3FFF1FA07E998E86F7F7A27AE3", companions: [], managed: null, shadowed: t("mods.shadowed", { name: "fastercars.asi", folder: "mods" }) },
  ],
});
const demoAdd = {
  token: "1", source: "FasterCars-1.3.zip", conflictsOn: ["FasterCars.ini"], conflictsOff: [],
  items: [
    { name: "FasterCars", folder: true, size: 2_400_000, files: 12, isMod: false, sha256: "", version: "", product: "" },
    { name: "FasterCars.asi", folder: false, size: 418_816, files: 1, isMod: true, sha256: "2C26B46B68FFC68FF99B453C1D30413413422D706483BFA0F98A5E886266E7AE", version: "1.3.0.0", product: "Faster Cars" },
    { name: "FasterCars.ini", folder: false, size: 1_204, files: 1, isMod: false, sha256: "", version: "", product: "" },
  ],
};

/** A made-up check of the game folder: all verified, or (?demo=files) two files that differ. */
function demoCheck(): GameCheck {
  const bad = demoState === "files";
  const files: GameFile[] = [
    { path: "game.exe", state: "verified", size: 120_000_000, expected: 120_000_000 },
    { path: "data/world.pak", state: bad ? "different" : "verified", size: 812_000_000, expected: 812_000_000 },
    { path: "data/audio.pak", state: bad ? "missing" : "verified", size: 0, expected: 2_100_000_000 },
    { path: "readme-mine.txt", state: "unlisted", size: 1_204, expected: 0 },
  ];
  return {
    build: "1A2B3C4D 1.0.0.0", version: "1.0.0.0", files, verified: bad ? 104 : 106, missing: bad ? 1 : 0, different: bad ? 1 : 0, unchecked: 0, unlisted: 1,
    signature: bad ? "1A2B3C4D 1.0.0.0 0f" : "", acknowledged: false, cancelled: false,
  };
}

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!demo) return invoke<T>(cmd, args);
  if (cmd === "update_check") {
    await new Promise(resolve => setTimeout(resolve, 900));
    if (demoState === "update-error") throw t("update.server_answered", { url: "api.github.com", status: 503 });
    return demoUpdate as T;
  }
  if (demoState === "downloads" && (cmd === "get_download" || cmd === "play")) {
    const id = (args?.what ?? "xess") as Addon;
    if (!args?.remove && (cmd !== "play" || !demoDownloads.xess)) {
      const file = id + ".zip", total = id === "xess" ? 76839749 : null;
      for (const phase of ["connecting", "downloading", "verifying", "installing"] as const) {
        onTransfer({ addon: id, file, phase, done: 38419875, total });
        await new Promise(resolve => setTimeout(resolve, phase === "downloading" ? 1250 : 240));
      }
    }
    if (id === "sixm") demoDownloads.sixmInstalled = !args?.remove;
    else demoDownloads[id] = !args?.remove;
    if (cmd === "play") return { warnings: [] } as T;
  }
  if (demoState === "add-error" && cmd === "saves_add") throw "Your saves changed since the compare. Compare again.";
  const fake: Record<string, unknown> = {
    boot: demoBoot(), status: ["running", "preparing", "compiling"].includes(demoState) ? demoState : "idle", save_settings: null, play: null, open_folder: null,
    compile_shaders: null, stop_compile: null,
    crash_check: demoState === "crash" ? { deviceRemoved: false } : null, send_report: t("reports.sent"),
    save_logs: "C:\\Users\\you\\Desktop\\vicity-logs-20261210-101500.zip",
    cache_info: { path: "C:\\Users\\you\\AppData\\Local\\vicity\\cache", bytes: demoState === "newcache" ? 0 : 2.3e9, files: demoState === "newcache" ? 0 : 41000, hasPipelines: demoState !== "newcache" },
    check_game_dir: { exe: "game.exe", titleId: "1A2B3C4D" },
    list_saves: demoSaves(),
    saves_safe_list: demoSafe(), saves_compare: demoPreview(), saves_safe_backup: { ...demoSafe().backups[0], id: "1A2B3C4D-20261219-101500" },
    saves_add: {
      title: "1A2B3C4D", dest: demoSafe().dest, backup: "1A2B3C4D-20261219-101500",
      added: [{ container: "SARC0001~0123456789abcdef", version: "v4", slot: demoSaves().slots[2], backup: "1A2B3C4D-20261219-101500", status: "added", message: "Added as version v4. Your earlier versions are in backup 1A2B3C4D-20261219-101500. To go back, the launcher does not delete anything: use Open folder." }],
      refused: [{ container: "SARC0004~0123456789abcdef", reason: "The source changed since the compare: compare again." }],
    },
    update_kept: demoState === "kept" ? { from: "2026.12.09.2", to: "2026.12.09.3", state: "started" } : null,
    update_page: null, update_install: null, update_go_back: null,
    setup_checks: demoChecks(), setup_open: null, setup_fix: t("pcsetup.fix.done", { file: "pagefile-before-20261210-101500.txt" }),
    mods_versions: { answered: true, checked: Math.floor(Date.now() / 1000), versions: Object.fromEntries(catalog.slice(0, 7).map((mod) => [mod.id, mod.version])) },
    mods_installed: Object.fromEntries(catalog.map((mod, i) => [mod.id, i % 3 ? { found: false, folder: "", enabled: false, version: "" }
      : { found: true, folder: mod.loader === "native" ? "mods" : `bin\\${mod.loader}`, enabled: true, version: mod.loader === "scripts" ? "" : mod.version.replace(/^v/, "") }])),
    mods_list: demoState === "nomods" ? { mods: [], folders: demoMods().folders } : demoMods(), mods_set: null, mods_remove: [], mods_inspect: demoAdd, mods_add: [], mods_forget: null,
    verify_quick: demoCheck(), verify_full: demoCheck(), verify_stop: null, verify_ack: null,
    slots_list: [{ num: 1, saved: "2026-12-09T21:40:12", profile: "High" }, null, { num: 3, saved: "2026-11-30T18:02:55", profile: "Auto" }, null],
    slot_save: null, slot_load: { values: { Upscaler: "FSR", UpscaleQuality: "Quality" }, profile: "High", extra: "" },
    export_settings: 40, read_settings_file: { Upscaler: "XeSS", UpscaleQuality: "Balanced", FrameRate: "120", Console: "PS5 Pro" },
    reset_all_settings: null, reset_game_settings: true,
    list_presets: [
      { file: "Prologue.zip", name: "Prologue", size: 1_850_000 }, { file: "Chapter 2.zip", name: "Chapter 2", size: 2_410_000 },
      { file: "70 Percent.zip", name: "70 Percent", size: 6_200_000 }, { file: "100 Percent.zip", name: "100 Percent", size: 7_900_000 },
    ],
    cache_move_plan: { from: "C:\\Users\\you\\AppData\\Local\\vicity\\cache", to: "D:\\Games\\vicity-cache", bytes: 2.3e9, files: 41000, same: false, existing: 0 },
    cache_move: "D:\\Games\\vicity-cache",
    downloads_state: demoDownloads, get_download: "",
    launch_info: "", open_amd_software: null, open_bindings: null,
    tune_state: demoState.startsWith("tune-") ? {
      running: demoState === "tune-running",
      progress: demoState === "tune-running" ? { target: 60, step: 2, steps: 6, phase: "measuring", secs: 64, runs: [
        { step: 0, fps: 44.8, world: true, end: "completed", close: "clean", secs: 214 }, { step: 1, fps: 53.1, world: true, end: "completed", close: "failed", secs: 198 }] } : null,
      last: demoState === "tune-running" ? null : demoTune(demoState.slice(5)),
      recovered: null,
    } : { running: false, progress: null, last: null, recovered: null },
    tune_stop: null, tune_forget: null,
    bench_state: { running: demoState === "bench-running", progress: demoState === "bench-running" ? { pass: "standard", index: 0, passes: 2, attempt: 1, phase: "measuring", secs: 34, measureS: 60 } : null, last: demoState === "bench-done" ? demoBench() : null, check: { problem: null, cold: false, save: "chapter-3-car-service", saveMissing: demoState === "bench-nosave" } },
    bench_stop: null, bench_forget: null, bench_history: demoHistory(), bench_history_frames: demoFrames(String(args?.report ?? "")),
    saves_catalogue: demoCat(), saves_download: demoCat(true), saves_remove: demoCat(),
    switch_values: { stock: { VICITY_FRAME_RATE: "60", VICITY_UPSCALER: "fsr", VICITY_UPSCALER_SCALE: "0.5" }, active: { VICITY_FRAME_RATE: "120", VICITY_UPSCALER: "fsr", VICITY_UPSCALER_SCALE: "0.6667", VICITY_FRAME_GENERATION: "2" } },
  };
  return fake[cmd] as T;
}
// i18n-ignore-end

// ---- state ------------------------------------------------------------------

let boot: Boot;
const values: Record<string, string> = { ...DEFAULTS };
let page = "play";
let running = false;
/** Play prepares the game (downloads, settings) and has not started vicity-engine.exe yet. */
let preparing = false;
/** The step Play is at, while it prepares. */
let progress = demoState === "preparing" ? "Downloading the mod menu (VISE)" : ""; // i18n-ignore
/** Changes when Play starts and ends: a status poll begun before is stale and dropped. */
let playGen = 0;
/** Between the click and the backend's answer (a poll then must not re-enable Play). */
let launching = false;
/** The "end it and start again?" question is open: the page still shows the running game. */
let asking = false;
const starting = () => preparing || launching;
const ready = () => boot.rootOk && !!boot.title;
let cache: CacheInfo | null = null;
/** Shaders are being compiled (ahead of play): its progress so far. */
let compiling: (Step & { fresh: boolean; stopping?: boolean }) | null = demoState === "compiling" ? { say: "", done: 1830, total: 4120, secs: 96, fresh: false } : null; // i18n-ignore
/** This window asked for the compile and waits for its answer (else the status poll ends it). */
let compileCall = false;
/** Changes when a compile starts and ends: a status poll begun before is stale and dropped. */
let compileGen = 0;
let toastTimer = 0;
const pending: Record<string, string> = {};
let saveTimer = 0;
/** The newest release, once checked. */
let upd: UpdateInfo | null = null;
let updErr = "";
/** Where to show the result of the single check in flight. */
type UpdateSource = "quiet" | "tools" | "footer";
let updChecking: UpdateSource | null = null;
/** An update being installed: how far. */
let updStep: UpdateStep | null = null;
/** The previous version an update keeps. */
let kept: Kept | null = null;
/** The PC setup page's checks, once run. */
let checks: SetupCheck[] | null = null;
/** The game folder's check: undefined before the first answer, null with no folder (or no answer). */
let gcheck: GameCheck | null | undefined;
let gcheckGen = 0;
/** The full check's progress while it runs. */
let fullCheck: VerifyProgress | null = demoState === "fullcheck" ? { done: 61e9, total: 225e9, filesDone: 23, files: 108, current: "data/world.pak" } : null; // i18n-ignore
let fullStopping = false;
let checksBusy = false;
const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;

const ctx = (): Ctx => ({ vendor: boot.hardware.vendor, rtx: boot.hardware.rtx });
const $ = <T extends HTMLElement>(sel: string, root: ParentNode = document) => root.querySelector<T>(sel)!;

function set(key: string, value: string) {
  const lang = key === "Language" && value !== values.Language;
  const changed = values[key] !== value;
  values[key] = value;
  pending[key] = value;
  if (changed && (key === "Upscaler" || key === "FrameGen")) void downloadHint(key, value);
  if (lang) void changeLanguage(value);
  // The classic launcher drops an Ultra PC pick unless its "Show Ultra PC pill" is on.
  if (key === "Console" && unstar(value) === "Ultra PC") { values.ShowUltraPill = "On"; pending.ShowUltraPill = "On"; } // i18n-ignore
  clearTimeout(saveTimer);
  saveTimer = window.setTimeout(flush, 250);
}
const persist = persistence(pending, values => call<void>("save_settings", { values }));
let unsaved = "";
async function flush() {
  try {
    await persist();
    if (unsaved) { unsaved = ""; render(); }
    return true;
  } catch (e) {
    unsaved = t("ui.play.unsaved") + " " + String(e);
    toast(unsaved, true);
    render();
    return false;
  }
}

const ICON_OK = '<svg viewBox="0 0 24 24"><path d="M5 12l5 5 9-10"/></svg>';
const ICON_BAD = '<svg viewBox="0 0 24 24"><path d="M12 7v6M12 17h.01"/></svg>';

function toast(text: string, bad = false, icon?: string) {
  const t = $("#toast");
  // Long texts (Play's warnings) stay long enough to read.
  const ms = Math.max(bad ? 6000 : 2600, text.length * 45);
  t.innerHTML = `<span class="ti">${icon ?? (bad ? ICON_BAD : ICON_OK)}</span><span>${esc(text)}</span><i class="tb"></i>`;
  t.style.setProperty("--d", `${ms}ms`);
  t.className = bad ? "toast bad" : icon ? "toast transfer-notice" : "toast";
  void t.offsetWidth;
  t.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => t.classList.remove("show"), ms);
}

// ---- looks (this launcher's colours; the game's menus have their own Theme setting) ----

const LOOKS = [
  { id: "cobalt", name: () => t("ui.look.cobalt"), a1: "#3565ff", a2: "#163ec9" },
  { id: "ice", name: () => t("ui.look.ice"), a1: "#b7f4ff", a2: "#71d9ff" },
  { id: "ember", name: () => t("ui.look.ember"), a1: "#ff802b", a2: "#ff9f4b" },
  { id: "mint", name: () => t("ui.look.mint"), a1: "#62e7c5", a2: "#5bd9e8" },
  { id: "sunset", name: () => t("ui.look.sunset"), a1: "#ff4d7e", a2: "#ff9a3c" },
  { id: "midnight", name: () => t("ui.look.midnight"), a1: "#38bdf8", a2: "#818cf8" },
  { id: "neon", name: () => t("ui.look.neon"), a1: "#f0479b", a2: "#8b5cf6" },
  { id: "gold", name: () => t("ui.look.gold"), a1: "#f59e0b", a2: "#fde047" },
  { id: "mono", name: () => t("ui.look.mono"), a1: "#ffffff", a2: "#999999" },
];
// Kept by the launcher's web view: vicity.ini is shared with the classic launcher, which drops keys it does not know.
const DEFAULT_LOOK = "sunset";
let look = DEFAULT_LOOK;
try { look = localStorage.getItem("vicity.look") ?? DEFAULT_LOOK; } catch { /* Storage unavailable. */ }
if (demo) look = new URLSearchParams(location.search).get("look") ?? look;
if (!LOOKS.some((l) => l.id === look)) look = DEFAULT_LOOK;

function lookPicker() {
  return `<div class="looks">${LOOKS.map((l) => `<button class="look ${l.id === look ? "on" : ""}" data-look="${l.id}" aria-pressed="${l.id === look}" style="--s1:${l.a1};--s2:${l.a2}"><i></i>${esc(l.name())}</button>`).join("")}</div>`;
}

function bindLooks(host: HTMLElement) {
  host.querySelectorAll<HTMLButtonElement>("[data-look]").forEach(b => {
    b.onclick = e => setLook(b.dataset.look!, e.clientX, e.clientY);
  });
}

function paintLook() {
  document.documentElement.dataset.theme = look;
  document.querySelectorAll<HTMLElement>(".look").forEach(s => {
    s.classList.toggle("on", s.dataset.look === look);
    s.setAttribute("aria-pressed", String(s.dataset.look === look));
  });
  $("#theme-name").textContent = LOOKS.find(l => l.id === look)!.name();
}

function setLook(id: string, x: number, y: number) {
  if (id === look) return;
  const swap = () => {
    look = id;
    try { localStorage.setItem("vicity.look", id); } catch { /* Keep this choice for the current session. */ }
    paintLook();
  };
  if (reduced || !("startViewTransition" in document)) return swap();
  // The new look spreads in a circle from the swatch.
  const t = document.startViewTransition(swap);
  t.ready.then(() => {
    const r = Math.hypot(Math.max(x, innerWidth - x), Math.max(y, innerHeight - y));
    document.documentElement.animate(
      { clipPath: [`circle(0px at ${x}px ${y}px)`, `circle(${r}px at ${x}px ${y}px)`] },
      { duration: 360, easing: "cubic-bezier(0.22, 1, 0.36, 1)", pseudoElement: "::view-transition-new(root)" },
    );
  }).catch(() => {});
}

// ---- what a pick means on this PC ---------------------------------------------

function profileNow(): string {
  return values.Profile === "Auto" ? boot.auto.profile : values.Profile;
}
const picture = (settings = values) => displayPlan(settings, profileNow(), boot.hardware);
function shown(key: string, v: string): string {
  if (key === "Anisotropy" && v === "Auto" && currentDetail().tier === "Ultra"
      && currentDetail().effective("D_texture_detail") === "full") return "Auto · 16x"; // i18n-ignore: setting value
  if (v !== "Profile") return v;
  if (key === "Resolution") {
    const { output, advanced } = picture({ ...values, Resolution: v });
    if (output && !advanced) return `Profile · ${output.join("×")}`;
  }
  if (key === "Upscaler") return `Profile \u00b7 ${picture({ ...values, Upscaler: v }).up}`;
  if (key === "UpscaleQuality") return `Profile \u00b7 ${picture({ ...values, UpscaleQuality: v }).quality}`;
  if (key === "FrameRate") return "Profile \u00b7 60";
  if (key === "DetailPreset") return `Profile · ${currentDetail().base}`;
  if (key.startsWith("D_")) {
    const inherited = boot.detailPresets[currentDetail().tier]?.[key];
    if (inherited) return `Profile · ${inherited}`;
  }
  return v;
}


// ---- recommended for this PC ----------------------------------------------------

/** The recommendation card was asked for again after it was hidden (this session). */
let recOpen = false;
let slotsOpen = false;
const same = (a: string, b: string) => unstar(a).toLowerCase() === b.toLowerCase();
/** The recommended picks that differ from what is set now. */
function recDiff(): Pick[] {
  return boot.recommend.picks.filter((p) => !same(values[p.key] ?? DEFAULTS[p.key] ?? "", p.value));
}
/** Hidden once taken or hidden for this PC (`RecommendSeen`), until asked for again. */
const recHidden = () => values.RecommendSeen === boot.recommend.signature && !recOpen;

function recCard(i: number): string {
  if (!recDiff().length || !recOpen) return "";
  const r = boot.recommend;
  const rows = r.picks.map((p) => {
    const cur = values[p.key] ?? DEFAULTS[p.key] ?? "";
    const label = labelOf(p.key);
    const now = same(cur, p.value) ? `<em>${esc(t("ui.rec.as_set", { value: p.value }))}</em>` : `${esc(shown(p.key, unstar(cur)))} → <b>${esc(p.value)}</b>`;
    return `<div class="rec-row ${same(cur, p.value) ? "kept" : ""}"><span class="rk">${esc(label)}</span><span class="rv">${now}</span><small>${esc(p.why)}</small></div>`;
  }).join("");
  const notes = r.notes.map((n) => `<p class="rec-note">${esc(n)}</p>`).join("");
  return `<section class="card reveal" style="--i:${i}">
    <div class="ch"><div><h2>${esc(t("ui.rec.title"))}</h2><p class="desc">${esc(t("ui.rec.desc"))}</p></div></div>
    <div class="rec">${rows}</div>${notes}
    <div class="btns"><button class="btn acc" data-rec="apply">${esc(t("ui.rec.use"))}</button><button class="btn" data-rec="hide">${esc(t("ui.rec.hide"))}</button></div>
  </section>`;
}

function recAct(what: string) {
  const r = boot.recommend;
  if (what === "apply") {
    const diff = recDiff();
    for (const p of diff) set(p.key, p.value);
    toast(tn("ui.rec.taken", diff.length));
  }
  if (what === "show") {
    recOpen = true;
  } else {
    recOpen = false;
    set("RecommendSeen", r.signature);
  }
  render();
}

// ---- controls -----------------------------------------------------------------

const CHEVRON = '<svg viewBox="0 0 24 24"><path d="M6 9l6 6 6-6" stroke-linecap="round" stroke-linejoin="round"/></svg>';
const INFO = '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 7.6v.1"/></svg>';

function optLabel(s: Setting, c: string): string {
  const v = c === "Profile" || s.key === "Anisotropy" ? shown(s.key, c) : s.show ? s.show(c) : c;
  return s.best === c ? STAR + v : v;
}

const controlLabel = (key: string) => key === "Profile" ? t("ui.play.profile.title") : labelOf(key);

function control(s: Setting): string {
  const v = values[s.key] ?? "";
  const cur = unstar(v);
  if (s.text) return `<input class="text" aria-label="${esc(controlLabel(s.key))}" data-key="${s.key}" value="${esc(v)}" placeholder="KEY=value; KEY=value" spellcheck="false">`; // i18n-ignore
  const choices = s.choices ?? [];
  if (s.slider) {
    const i = Math.max(0, choices.indexOf(cur));
    const p = (i / (choices.length - 1)) * 100;
    return `<div class="slider"><input type="range" aria-label="${esc(controlLabel(s.key))}" data-key="${s.key}" min="0" max="${choices.length - 1}" value="${i}" style="--p:${p}%"><span class="sv">${esc(optLabel(s, choices[i]))}</span></div>`;
  }
  // A compact switch must still tell the player which value a preset supplied.
  const short = s.key !== "Profile" && choices.length <= 4 && choices.every((c) => c.length <= 12)
    && !(s.key.startsWith("D_") && choices.includes("Profile"));
  if (short) {
    return `<div class="seg" role="group" aria-label="${esc(controlLabel(s.key))}" data-key="${s.key}" style="--n:${choices.length};--i:${choices.indexOf(cur)}"><span class="thumb"></span>${choices
      .map((c) => `<button class="${c === cur ? "on" : ""}" aria-pressed="${c === cur}" data-v="${esc(c)}">${esc(s.best === c ? STAR + c : c)}</button>`)
      .join("")}</div>`;
  }
  const text = optLabel(s, cur);
  const dot = text.indexOf(" · ");
  const label = dot > 0 ? `${esc(text.slice(0, dot))} <em>${esc(text.slice(dot + 1))}</em>` : esc(text);
  const open = menu?.key === s.key;
  return `<button class="dd ${open ? "open" : ""}" data-dd="${s.key}" aria-label="${esc(controlLabel(s.key))} · ${esc(text)}" aria-haspopup="listbox" ${open ? 'aria-expanded="true"' : ""}><span class="v">${label}</span>${CHEVRON}</button>`;
}

/** A setting: its name (pointing at it explains it), whether it differs from the default, and its control. */
function row(s: Setting): string {
  const changed = (values[s.key] ?? "") !== (DEFAULTS[s.key] ?? "");
  const active = overrides(values.Extra);
  const keys = (linkedSettings[s.key] ?? []).filter(k => active.has("VICITY_" + k));
  const override = keys.map(k => k + "=" + active.get("VICITY_" + k)).join("; ");
  return `<div class="row" data-setting="${s.key}">
    <div class="rl" data-tip="${s.key === "Profile" ? "@profile" : s.key}"><span class="lbl">${shortcuts(controlLabel(s.key))}</span><button class="info" aria-label="${esc(t("row.what", { name: controlLabel(s.key) }))}">${INFO}</button><span class="ch-dot ${changed ? "on" : ""}"></span></div>
    ${override ? `<button type="button" class="override-flag" data-jump="Extra" title="${esc(override)}">${esc(labelOf("Extra"))} · ${esc(override)}</button>` : ""}
    <div class="rc">${control(s)}</div>
  </div>`;
}

// ---- dropdown menu ----------------------------------------------------------------

let menu: { key: string; btn: HTMLElement; el: HTMLElement; act: number; typed: string; lastKey: number } | null = null;

function openMenu(btn: HTMLElement) {
  const key = btn.dataset.dd!;
  if (menu?.key === key) return closeMenu();
  closeMenu();
  hideTip(true);
  const s = key === "Profile" ? profileSetting : findSetting(key)!;
  const cur = unstar(values[key] ?? "");
  const choices = s.choices ?? [];
  const el = document.createElement("div");
  el.className = "menu";
  el.setAttribute("role", "listbox");
  el.setAttribute("aria-label", controlLabel(key));
  el.innerHTML = choices
    .map((c, i) => `<button class="opt ${c === cur ? "on" : ""}" aria-selected="${c === cur}" data-v="${esc(c)}" role="option" style="--i:${i}" tabindex="-1"><span>${esc(optLabel(s, c))}</span>${ICON_OK}</button>`)
    .join("");
  $("#layer").appendChild(el);
  // Below the button, or above it when there is more room there.
  const r = btn.getBoundingClientRect();
  el.style.minWidth = `${r.width}px`;
  const below = innerHeight - r.bottom - 14;
  const above = r.top - 14;
  const up = el.offsetHeight > below && above > below;
  el.style.maxHeight = `${Math.min(320, Math.max(140, up ? above : below))}px`;
  const left = Math.max(12, Math.min(r.right - el.offsetWidth, innerWidth - el.offsetWidth - 12));
  el.style.left = `${left}px`;
  el.style.setProperty("--ox", `${r.left + r.width / 2 - left}px`);
  if (up) { el.style.top = `${r.top - 6 - el.offsetHeight}px`; el.style.setProperty("--oy", "100%"); }
  else el.style.top = `${r.bottom + 6}px`;
  btn.classList.add("open");
  btn.setAttribute("aria-expanded", "true");
  menu = { key, btn, el, act: -1, typed: "", lastKey: 0 };
  mark(Math.max(0, choices.indexOf(cur)), true);
  el.onclick = (e) => {
    const o = (e.target as Element).closest<HTMLElement>(".opt");
    if (o) pick(o.dataset.v!);
  };
  el.onpointermove = (e) => {
    const o = (e.target as Element).closest<HTMLElement>(".opt");
    if (o) mark([...el.children].indexOf(o));
  };
}

function mark(i: number, center = false) {
  if (!menu) return;
  const opts = menu.el.children;
  if (!opts.length) return;
  i = Math.max(0, Math.min(opts.length - 1, i));
  opts[menu.act]?.classList.remove("act");
  opts[i].classList.add("act");
  menu.act = i;
  const o = opts[i] as HTMLElement;
  if (center) menu.el.scrollTop = o.offsetTop - menu.el.clientHeight / 2 + o.offsetHeight / 2;
  else o.scrollIntoView({ block: "nearest" });
}

function pick(v: string) {
  if (!menu) return;
  const key = menu.key;
  closeMenu();
  set(key, v);
  render();
}

function closeMenu() {
  if (!menu) return;
  const { el, btn } = menu;
  menu = null;
  btn.classList.remove("open");
  btn.removeAttribute("aria-expanded");
  el.classList.add("closing");
  el.style.pointerEvents = "none";
  setTimeout(() => el.remove(), 170);
}

/** Keys while a menu is open; true when the menu took the key (others, like F5, go on as usual). */
function menuKey(e: KeyboardEvent): boolean {
  if (!menu) return false;
  const n = menu.el.children.length;
  const k = e.key;
  if (k === "Tab") { closeMenu(); return false; }
  if (k === "Escape") { const b = menu.btn; closeMenu(); b.focus(); }
  else if (k === "ArrowDown") mark(menu.act + 1);
  else if (k === "ArrowUp") mark(menu.act - 1);
  else if (k === "Home") mark(0);
  else if (k === "End") mark(n - 1);
  else if (k === "PageDown") mark(menu.act + 8);
  else if (k === "PageUp") mark(menu.act - 8);
  else if (k === "Enter" || k === " ") pick((menu.el.children[menu.act] as HTMLElement).dataset.v!);
  else if (k.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey && !e.isComposing) {
    const now = performance.now();
    const prefix = now - menu.lastKey < 750 ? menu.typed : "";
    menu.lastKey = now;
    const labels = [...menu.el.children].map(o => o.textContent!.replace(STAR, "").trim().toLowerCase());
    const letter = k.toLowerCase();
    menu.typed = prefix + letter;
    let index = labels.findIndex(label => label.startsWith(menu!.typed));
    if (index < 0) {
      menu.typed = letter;
      index = labels.findIndex((label, i) => i > menu!.act && label.startsWith(letter));
      if (index < 0) index = labels.findIndex(label => label.startsWith(letter));
    }
    if (index >= 0) mark(index);
  }
  else return false;
  e.preventDefault();
  return true;
}


// ---- explanations: a tooltip next to the setting, so nothing on the page moves ------

let tip: { el: HTMLElement; for: Element } | null = null;
let tipTimer = 0;

const para = (text: string, format = shortcuts) => text.split("\n").filter((l) => l.trim()).map((l) => `<p>${format(l)}</p>`).join("");

/** Title and HTML body of an explanation: a setting key, or one of the launcher's own (@...). */
function tipContent(id: string): [string, string] | null {
  if (id === "@profile") {
    const gpu = boot.hardware.gpu, profile = profileName(boot.auto.profile);
    return [controlLabel("Profile"), para(gpu ? t("ui.play.profile.desc_gpu", { gpu, profile }) : t("ui.play.profile.desc", { profile }))];
  }
  if (id.startsWith("@page-")) {
    const index = Number(id.slice(6));
    return [NAV[index].name(), keycap(String(index + 1))];
  }
  if (id === "@reset-game") return [t("ui.settings.reset_game_btn"), para(t("ui.settings.reset_game_tip"))];
  if (id === "@auto") return [t("profile.auto.name"), `<p>${esc(t("ui.tip.auto.text"))}</p><ul>${boot.auto.why.map((w) => `<li>${esc(w)}</li>`).join("")}</ul>`];
  if (id === "@play") return [t("ui.tip.play.title"), para(t("ui.tip.play.text"))];
  if (id === "@cache") return [t("ui.cache.title"), para(t("ui.tip.cache.text"))];

  if (id === "@fullcheck") return [t("ui.tip.fullcheck.title"), para(t("ui.tip.fullcheck.text", { build: gcheck?.build ?? "" }))];
  const s = findSetting(id);
  return s ? [labelOf(s.key), para(helpOf(s.key), line => settingHelp(s.key, line))] : null;
}

function showTip(t: HTMLElement) {
  hideTip(true);
  const c = tipContent(t.dataset.tip!);
  if (!c) return;
  const el = document.createElement("div");
  el.className = t.dataset.tip?.startsWith("@page-") ? "tip page-tip" : "tip";
  el.setAttribute("role", "tooltip");
  el.innerHTML = `<div class="tt">${shortcuts(c[0])}</div>${c[1]}`;
  // Long explanations get a wider box rather than a tall one.
  el.style.setProperty("--tw", (el.textContent ?? "").length > 380 ? "440px" : "340px");
  $("#layer").appendChild(el);
  const r = (t.querySelector(".info") ?? t).getBoundingClientRect();
  const w = el.offsetWidth;
  const h = el.offsetHeight;
  const rail = t.closest(".rail");
  const anchor = rail ? rail.getBoundingClientRect().right + 8 : r.left - 12;
  const left = Math.max(12, Math.min(anchor, innerWidth - w - 12));
  const below = innerHeight - r.bottom - 16;
  const above = r.top - 16;
  let top: number;
  if (rail) top = Math.min(r.top + (r.height - h) / 2, innerHeight - h - 12);
  else if (h <= below || below >= above) top = Math.min(r.bottom + 8, innerHeight - h - 12);
  else { top = Math.max(12, r.top - 8 - h); el.style.setProperty("--oy", "100%"); }
  el.style.left = `${left}px`;
  el.style.top = `${Math.max(12, top)}px`;
  if (!rail) el.style.setProperty("--ox", `${r.left + r.width / 2 - left}px`);
  tip = { el, for: t };
}

function hideTip(now = false) {
  clearTimeout(tipTimer);
  if (!tip) return;
  const { el } = tip;
  tip = null;
  if (now) return el.remove();
  el.classList.add("closing");
  setTimeout(() => el.remove(), 130);
}

function tipOver(e: PointerEvent) {
  const t = (e.target as Element).closest?.<HTMLElement>("[data-tip]") ?? null;
  if (tip && t === tip.for) return clearTimeout(tipTimer);
  clearTimeout(tipTimer);
  if (!t) {
    if (tip) tipTimer = window.setTimeout(() => hideTip(), 80);
    return;
  }
  if (menu) return;
  // A short rest first (passing over a row says nothing); moving on from one tip to the next is quick.
  tipTimer = window.setTimeout(() => showTip(t), tip ? 80 : 420);
}

// ---- pages ----------------------------------------------------------------------

function gb(bytes: number) {
  return bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : `${Math.round(bytes / 1e6)} MB`;
}

const ICON_SEARCH = '<svg viewBox="0 0 24 24"><circle cx="10.5" cy="10.5" r="6.8"/><path d="M16 16l5 5"/></svg>';
const ICON_LAYERS = '<svg viewBox="0 0 24 24"><path d="M3 7l9-5 9 5-9 5zM3 12l9 5 9-5M3 17l9 5 9-5"/></svg>';
const ICON_SPARK = '<svg viewBox="0 0 24 24"><path d="M10 4l2.4 7 6.6 2-6.6 2.4L10 22l-2.4-6.6L1 13l6.6-2zM19 2v6m-3-3h6"/></svg>';

const ICON_PLAY = '<svg viewBox="0 0 24 24"><path d="M7 4.5v15a1 1 0 0 0 1.5.86l12.4-7.5a1 1 0 0 0 0-1.72L8.5 3.64A1 1 0 0 0 7 4.5z"/></svg>';
const ICON_FOLDER = '<svg viewBox="0 0 24 24"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>';
const ICON_RESTART = '<svg viewBox="0 0 24 24"><path d="M3 12a9 9 0 1 0 3-6.7"/><path d="M3 3v5h5"/></svg>';
const ICON_CHAT = '<svg viewBox="0 0 24 24"><path d="M21 12a8 8 0 0 1-11.6 7.1L4 20.5l1.4-4.9A8 8 0 1 1 21 12z"/><path d="M8.5 11h.01M12 11h.01M15.5 11h.01"/></svg>';
const ICON_SAVE = '<svg viewBox="0 0 24 24"><path d="M12 4v11M7.5 10.5L12 15l4.5-4.5"/><path d="M4 16v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2"/></svg>';
const ICON_KEY = '<svg viewBox="0 0 24 24"><circle cx="8" cy="15" r="4"/><path d="M11 12l8.5-8.5M16 7l2.5 2.5M18.5 4.5L21 7"/></svg>';
const ICON_CRASH = '<svg viewBox="0 0 24 24"><path d="M10.3 4.2L2.6 17.5A2 2 0 0 0 4.3 20.5h15.4a2 2 0 0 0 1.7-3L13.7 4.2a2 2 0 0 0-3.4 0z"/><path d="M12 9.5v4M12 17h.01"/></svg>';
const ICON_BOLT = '<svg viewBox="0 0 24 24"><path d="M13 3L5 13.5h6L10 21l8-10.5h-6z"/></svg>';
const ICON_STOP = '<svg viewBox="0 0 24 24"><rect x="6.5" y="6.5" width="11" height="11" rx="2"/></svg>';
const ICON_OPEN = '<svg viewBox="0 0 24 24"><path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/></svg>';

/** The upscaler as it will run, in a few words. */
function upscaleLine(): string {
  const { up, quality, advanced } = picture();
  if (advanced) return labelOf("Extra");
  if (up === "Game") return up;
  return up === "Off" ? t("ui.play.no_upscaling") : `${up} ${quality}`;
}

const numLocale = () => (languageCode() === "en" ? "en-US" : languageCode());
const num = (n: number) => n.toLocaleString(numLocale());
/** The compile's share done, 0 to 100. */
const compPct = () => (compiling && compiling.total ? Math.min(100, Math.floor((compiling.done / compiling.total) * 100)) : 0);
/** How long the compile still takes, from its pace so far. */
function compLeft(): string {
  const c = compiling;
  if (!c || !c.total || c.done <= 0 || c.secs < 6) return t("ui.play.left.estimating");
  const left = ((c.total - c.done) * c.secs) / c.done;
  if (left < 60) return t("ui.play.left.under_min");
  const m = Math.round(left / 60);
  return m < 60 ? tn("ui.play.left.min", m) : t("ui.play.left.hours", { h: Math.floor(m / 60), m: m % 60 });
}
/** Status text while preparing or stopping the compile. */
function compStep(): string {
  const c = compiling;
  if (!c || !(c.stopping || c.say)) return "";
  return t("ui.common.step", { step: c.stopping ? t("ui.compile.stopping") : c.say });
}
/** A share as the language writes it ("44%", "44 %", "%44"), its sign small beside the figure. */
function shareFigure(pct: number): string {
  return new Intl.NumberFormat(numLocale(), { style: "percent", maximumFractionDigits: 0 }).formatToParts(pct / 100)
    .map((p) => (p.type === "percentSign" ? `<small>${esc(p.value)}</small>` : p.type === "literal" ? "" : esc(p.value))).join("");
}
/** The compile at a glance, on Home's picture and in the cache's panel: its share as a figure, then the time left
 * over the count. While the count does not run (a preparation step or Stop pressed) that step's line
 * stands there instead and the figure is quiet: those are not shaders made. `live`: changes are announced. */
function compRead(live = false): string {
  const c = compiling!;
  const step = compStep();
  const head = step || (c.total ? compLeft() : t("ui.cache.starting"));
  const count = c.total && !step ? `${num(c.done)} / ${num(c.total)}` : "";
  const whole = count ? t("ui.cache.progress", { done: num(c.done), total: num(c.total), left: compLeft() }) : head;
  return `<div class="comp${step ? " quiet" : ""}" title="${esc(whole)}"${live ? ' role="status"' : ""}>
    ${c.total ? `<b class="comp-n">${shareFigure(compPct())}</b>` : ""}
    <span class="comp-t"><b>${esc(head)}</b>${count ? `<small>${esc(count)}</small>` : ""}</span>
  </div>`;
}
/** The compile's bar: a hairline with a playhead at the share made, an empty track while no count is known. The fill
 * is another element (`data-k`) once the compile's own count follows a step's, so it starts anew instead of running
 * backwards. `edge`: Home's picture has it as its lower edge, beside the read-out that already says it. */
function compBar(edge = false): string {
  const c = compiling!;
  const quiet = !!compStep();
  const share = c.total ? Math.min(1, c.done / c.total) : 0;
  const says = edge ? 'aria-hidden="true"'
    : `role="progressbar" aria-label="${esc(t("ui.cache.title"))}" aria-valuemin="0" aria-valuemax="100"${c.total ? ` aria-valuenow="${compPct()}"` : ""}`;
  return `<div class="comp-bar${edge ? " hero-line" : ""}${quiet ? " quiet" : ""}" ${says}>${c.total ? `<i data-k="${quiet ? "step" : "count"}" style="--p:${share.toFixed(4)}"></i>` : ""}</div>`;
}
function minutes(secs: number): string {
  return secs < 60 ? tn("ui.common.secs", secs) : tn("ui.common.mins", Math.round(secs / 60));
}

/** Community, version and update actions share a single footer with the hardware summary. */
function side(): string {
  const link = (id: string, head: string, line: string, where: string) =>
    `<button class="clink ${id}" data-link="${id}" title="${esc(where)}" aria-label="${esc(t("ui.rail.link_aria", { head, line }))}"><span class="t">${esc(head)}</span></button>`;
  const v = boot.version || t("ui.common.unknown");
  const checking = updChecking && updChecking !== "quiet";
  const title = checking ? t("ui.upd.looking") : t("ui.rail.check.title");
  const releaseLabel = esc(t("ui.upd.page"));
  const release = upd?.newer && !checking && !updErr
    ? `<button data-upd="page" title="${releaseLabel}" aria-label="${releaseLabel}">${ICON_OPEN}<span>${releaseLabel}</span></button>`
    : "";
  return `<div class="side">
    <div class="clinks">${link("fluxer", t("ui.rail.fluxer.head"), t("ui.rail.fluxer.line"), t("ui.common.opens_fluxer"))}${boot.support ? link("support", t("ui.rail.support.head"), t("ui.rail.support.line"), t("ui.rail.support.where")) : ""}</div>
    <div class="ver">
      <span title="${esc(t("ui.rail.build", { version: v }))}">${esc(v)}</span>
      ${release}
      <button data-rail-upd title="${esc(title)}" aria-label="${esc(title)}" ${checking || updStep ? "disabled" : ""}>${checking ? '<i class="spinner"></i>' : ICON_RESTART}<span>${esc(checking ? title : t("ui.rail.check"))}</span></button>
    </div>
  </div>`;
}

function updateResult(info: UpdateInfo): string {
  const current = boot.version || t("ui.common.unknown");
  return info.newer ? t("ui.upd.newer", { latest: info.latest, current }) : t("ui.upd.newest", { current });
}

/** The main and compact launch controls always use the same action and state. */
function launch(inScene = false): string {
  const busy = preparing || (launching && !asking) || !!fetchingWhat;
  const needDir = boot.rootOk && !boot.title;
  let tone: string;
  let line: string;
  let btn: string;
  if (!boot.rootOk) {
    [tone, line] = ["bad", t("ui.play.no_install")];
    btn = `<button class="play quiet" id="play" disabled><span class="fill"></span><span class="in">${ICON_PLAY}<span>${esc(t("ui.play.btn.play"))}</span></span></button>`;
  } else if (needDir) {
    [tone, line] = ["warn", t("ui.play.pick_first")];
    btn = `<button class="play icon-line" id="play" data-pick><span class="fill"></span><span class="in">${ICON_FOLDER}<span>${esc(t("ui.play.btn.pick"))}</span></span></button>`;
  } else if (compiling) {
    const pct = compPct();
    [tone, line] = ["busy", compStep() || (compiling.total ? t("ui.play.shaders_pct", { pct, left: compLeft() }) : t("ui.play.compiling"))];
    btn = `<button class="play quiet busy" id="play" disabled><span class="fill"></span><span class="in"><span class="spinner"></span><span>${esc(t("ui.play.btn.compiling"))}</span></span><span class="bar-prog${compiling.total ? " det" : ""}" style="--p:${(pct / 100).toFixed(3)}"></span></button>`;
  } else if (busy) {
    [tone, line] = ["busy", fetchingWhat ? addonName(fetchingWhat) : progress ? t("ui.common.step", { step: progress }) : t("ui.play.preparing")];
    btn = `<button class="play quiet busy" id="play" disabled><span class="fill"></span><span class="in"><span class="spinner"></span><span>${esc(t("ui.play.btn.preparing"))}</span></span><span class="bar-prog"></span></button>`;
  } else if (running) {
    [tone, line] = ["", t("ui.play.running")];
    btn = `<button class="play quiet restart icon-line" id="play" title="${esc(t("ui.play.restart.title"))}"><span class="fill"></span><span class="in">${ICON_RESTART}<span>${esc(t("ui.play.btn.restart"))}</span></span></button>`;
  } else {
    [tone, line] = ["calm", `${profileName(profileNow())} · ${upscaleLine()}`];
    btn = `<button class="play" id="play" aria-keyshortcuts="F5 Control+Enter" data-tip="@play"><span class="fill"></span><span class="in">${ICON_PLAY}<span>${esc(t("ui.play.btn.play"))}</span><span aria-hidden="true">${keycap("F5")}</span></span></button>`;
  }
  if (inScene) return btn;
  const compact = page === "play" ? btn.replace('id="play"', 'id="play-compact"') : btn;
  return `<div class="launch">${side()}<div class="dock-action">
    <div class="cap" title="${esc(line)}"><span class="dot ${tone}"></span><span>${esc(line)}</span></div>${compact}
  </div></div>`;
}

function hero(): string {
  const busy = preparing || (launching && !asking) || !!fetchingWhat;
  const [headline, lede] = !boot.rootOk
    ? [t("ui.play.no_install"), boot.rootProblem ?? ""]
    : !boot.title
      ? [t("ui.home.find.head"), t("ui.home.find.lede")]
      : compiling
        ? [compiling.fresh ? t("ui.home.rebuilding.head") : t("ui.home.compiling.head"), t("ui.home.compiling.lede")]
        : fetchingWhat
        ? [t("ui.downloads.title"), addonName(fetchingWhat)]
        : busy
        ? [t("ui.home.preparing.head"), t("ui.home.preparing.lede")]
        : running
          ? [t("ui.home.running.head"), t("ui.home.running.lede")]
          : [t("ui.home.ready.head"), ""];
  const tone = !boot.rootOk ? "bad" : !boot.title ? "warn" : compiling || busy ? "busy" : running ? "live" : "ready";
  // Only what is known now and needs the player: a newer release, PC setup checks that failed (once they have run).
  const failed = checks?.filter((c) => c.status === "bad" || c.status === "warn").length ?? 0;
  const notices = [
    upd?.newer ? `<button class="notice" data-act="go:tools">${ICON_DOWN}<span>${esc(updateResult(upd))}</span>${ARROW}</button>` : "",
    failed ? `<button class="notice warn" data-act="go:setup">${svg(NAV[6].icon)}<span>${esc(t("ui.nav.setup"))}</span><small>${num(failed)}</small>${ARROW}</button>` : "",
  ].join("");
  return `
  <section class="hero reveal" data-tone="${tone}" style="--i:0">
    <div class="scene">
      <div class="statusline" role="status">${esc(headline)}</div>
      <h1 class="display" aria-label="ViCity">Vi<span>City</span></h1>
      ${lede ? `<p class="lede">${esc(lede)}</p>` : ""}
      ${unsaved ? `<p role="alert">${esc(unsaved)}</p>` : ""}
      ${boot.lastAddons ? `<details><summary>${esc(t("ui.play.addons"))}</summary><p>${esc(boot.lastAddons)}</p></details>` : ""}
      <div class="shortcuts">
        ${compiling ? `<div class="compile-action">${compRead()}
            <button type="button" class="compile-stop" data-stop-compile ${compiling.stopping ? "disabled" : ""} title="${esc(t("ui.common.stop"))}">${ICON_STOP}<span>${esc(t("ui.common.stop"))}</span></button>
          </div>` :
          `${launch(true)}${tone === "ready" ? `<button type="button" class="hero-action" data-bench="start" ${benchCheck?.saveMissing ? "disabled" : ""}>${ICON_GAUGE}${esc(t("ui.bench.title"))}</button>` : ""}`}
      </div>
      ${notices ? `<div class="notices">${notices}</div>` : ""}
    </div>
    ${compiling ? compBar() : ""}
  </section>`;
}

const LEVEL: Record<string, number> = { "Low end": 2, "High end": 3, Ultra: 4 }; // i18n-ignore
/** A profile's name in the picked language (the value saved stays "Low end", "High end", "Ultra"). */
const profileName = (key: string) => {
  const p = PROFILES.find((x) => x.key === key);
  return p ? t(`profile.${p.id}.name`) : key;
};

const currentDetail = () => detailState(values, profileNow(), boot.detailPresets);

/** A different detail preset is easy to miss when changing the profile on Home. */
function detailBar(): string {
  const d = currentDetail();
  const stat = (label: string, value: string, warn = false) =>
    `<span class="stat${warn ? " override" : ""}">${esc(label)} <b>${esc(value)}</b></span>`;
  const manual = d.overrides.length ? stat(t("ui.ultra.manual"), num(d.overrides.length), true) : "";
  const lod = d.effective("D_lod_scale");
  const grass = d.effective("D_grass_lod");
  const metrics = stat(labelOf("DetailPreset"), d.tier, d.different)
    + (lod ? stat(labelOf("D_lod_scale"), lod) : "")
    + (grass ? stat(labelOf("D_grass_lod"), grass) : "") + manual;
  return `<div class="detail-bar">
    <div class="metrics">${metrics}</div>
    ${Object.keys(d.patch).length ? `<button class="link ultra" data-ultra ${!boot.rootOk || starting() || settingsWork || running || compiling ? "disabled" : ""}>${ICON_SPARK}${esc(t("ui.ultra.apply"))}</button>` : ""}
  </div>`;
}

/** One deliberate operation. Normal profile picks always retain the user's per-setting overrides. */
async function applyUltra() {
  const { patch, effective } = currentDetail();
  const line = (name: string, from: string, to: string) =>
    `<li><span>${esc(name)}</span><span>${from === to ? "" : esc(from) + " → "}<b>${esc(to)}</b></span></li>`;
  const rows = line(t("ui.play.profile.title"), profileName(values.Profile), profileName("Ultra"))
    + line(labelOf("DetailPreset"), values.DetailPreset, "Ultra")
    + Object.entries(boot.detailPresets.Ultra).map(([key, target]) =>
      line(labelOf(key), effective(key) ?? "Profile", target)).join("");
  const ok = await modal({
    title: t("ui.ultra.apply"), icon: ICON_SPARK,
    body: `<p>${esc(t("ui.ultra.explain"))}</p><ul class="ultra-list">${rows}</ul>`,
    buttons: [{ id: "cancel", label: t("ui.settings.cancel") }, { id: "apply", label: t("ui.ultra.apply"), kind: "acc" }],
  });
  if (ok !== "apply" || settingsWork || starting() || running || compiling) return;
  for (const [k, v] of Object.entries(patch)) set(k, v);
  render();
}

/** Show the physical pixel grid, including the 16-pixel alignment of FSR inputs. */
function outputStrip(): string {
  const { input, output, advanced, selected, up } = picture();
  const locked = advanced || !boot.rootOk || starting() || settingsWork || running || compiling;
  const flow = (source?: number[], dest?: number[]) => source && dest
    ? `${source.join("×")} → ${dest.join("×")}`
    : advanced ? labelOf("Extra") : [up, dest?.join("×")].filter(Boolean).join(" · ");
  const controls = outputModes.map((mode) => {
    const target = picture({ ...values, ...outputPatch(values, mode.Resolution), Extra: "" });
    const title = [flow(target.input, target.output), target.up === "Off" ? t("ui.output.native_tip") : target.up].join(" · ");
    const kind = mode.Upscaler === "Off" ? t("ui.output.native") : mode.Upscaler;
    return `<button data-output="${mode.Resolution}" aria-pressed="${selected === mode.Resolution}" title="${esc(title)}"
      aria-label="${esc(mode.Resolution + " · " + title)}" ${locked ? "disabled" : ""}>
      <b>${mode.Resolution}</b><span>${esc(kind)}</span></button>`;
  }).join("");
  return `<div class="output-strip reveal" style="--i:1">
    <div class="output-summary" aria-live="polite">
      ${svg(NAV[1].icon)}<div><small>${esc(t("ui.output.path"))}</small><b>${advanced ? `<button class="link accent" data-jump="Extra">${esc(labelOf("Extra"))}${ARROW}</button>` : esc(flow(input, output))}</b></div>
    </div>
    <div class="output-modes" role="group" aria-label="${esc(labelOf("Resolution"))}">${controls}</div>
  </div>`;
}

const profileSetting: Setting = {
  key: "Profile", choices: PROFILES.map(p => p.key),
  show: v => v === "Auto" ? `${profileName(v)} · ${profileName(boot.auto.profile)}` : profileName(v),
};
const quickKeys = ["Profile", "Resolution", "Upscaler", "UpscaleQuality", "FrameRate", "FrameGen", "Overlay", "Intro"];

function playPage(): string {
  const { input, output, advanced } = picture();
  const display = advanced ? labelOf("Extra") : input && output
    ? (input.join("×") === output.join("×") ? `${output.join("×")} · ${t("ui.output.native")}` : `${input.join("×")} → ${output.join("×")}`)
    : [output?.join("×"), upscaleLine()].filter(Boolean).join(" · ");
  const canCompile = ready() && !running && !starting() && !fetchingWhat && !!cache?.hasPipelines;
  const quick = quickKeys.map(k => row(k === "Profile" ? profileSetting : findSetting(k)!)).join("");
  return `${hero()}<section class="quick-panel">
    <div class="quick-head">
      <h2>${svg(ICON_SLIDERS)}${esc(t("ui.play.quick.title"))}</h2>
      <span class="quick-grid-size" title="${esc(t("ui.output.path"))}" aria-live="polite">${svg(NAV[1].icon)}${esc(display)}</span>
      <div class="quick-actions">
        ${boot.rootOk ? `<button class="link" data-slots aria-expanded="${slotsOpen}">${ICON_LAYERS}${esc(t("ui.slots.title"))}${CHEVRON}</button>` : ""}
        <button class="link" data-compile="0" data-tip="@cache" ${canCompile ? "" : "disabled"}>
          ${ICON_BOLT}${esc(t("ui.quick.compile"))}${cache ? ` <small>${esc(gb(cache.bytes))}</small>` : ""}
        </button>
      </div>
    </div>
    ${slotsOpen ? `<div class="quick-slots">${slotsRow()}</div>` : ""}
    <div class="quick-grid" data-k="quick">${quick}</div>
  </section>`;
}

function profilePanel(): string {
  const profiles = PROFILES.map((p, index) => {
    const lv = LEVEL[p.key === "Auto" ? boot.auto.profile : p.key] ?? 2;
    const line = p.key === "Auto" ? t("profile.auto.line", { profile: profileName(boot.auto.profile) }) : t(`profile.${p.id}.line`);
    return `<button class="pcard ${values.Profile === p.key ? "on" : ""}" aria-pressed="${values.Profile === p.key}" data-profile="${p.key}" ${p.key === "Auto" ? 'data-tip="@auto"' : ""}>
      ${landscapes[index]}<span class="bars">${[1, 2, 3, 4].map((n) => `<i class="${n <= lv ? "f" : ""}"></i>`).join("")}</span>
      <span class="pname"><b>${esc(profileName(p.key))}</b><small title="${esc(line)}">${esc(line)}</small></span>
      <span class="tick">${ICON_OK}</span></button>`;
  }).join("");
  const n = recDiff().length;
  return `<section class="profiles" data-section="profiles">
    <div class="ch"><h2>${esc(t("ui.play.profile.title"))}</h2><div class="profile-actions">
      ${n ? `<button class="link ${recHidden() ? "" : "accent"}" data-rec="${recOpen ? "hide" : "show"}" aria-expanded="${recOpen}">${ICON_BOLT}${esc(t("ui.rec.show"))}<small>${num(n)}</small></button>` : ""}
      ${boot.rootOk ? `<button class="link" data-slots aria-expanded="${slotsOpen}">${ICON_LAYERS}${esc(t("ui.slots.title"))}${CHEVRON}</button>` : ""}
    </div></div><div class="pcards">${profiles}</div>
    ${slotsOpen ? `<div class="slot-strip">${slotsRow()}</div>` : ""}
  </section>${recCard(1)}${outputStrip()}`;
}

function cachePanel(): string {
  // The cache at rest (a compile has its own read-out): its size, and whether a run has listed the game's shaders.
  const cacheLine = cache ? (cache.hasPipelines ? t("ui.cache.ready", { size: gb(cache.bytes) }) : t("ui.cache.first_start", { size: gb(cache.bytes) })) : t("ui.cache.looking");
  const canCompile = ready() && !running && !starting() && !fetchingWhat && !!cache?.hasPipelines;
  const cacheBtns = compiling
    ? `<button class="btn" data-stop-compile ${compiling.stopping ? "disabled" : ""}>${ICON_STOP}${esc(t("ui.common.stop"))}</button>`
    : `<button class="btn" data-compile="0" ${canCompile ? "" : "disabled"}>${ICON_BOLT}${esc(t("ui.cache.compile"))}</button>
       <button class="link" data-compile="1" ${canCompile ? "" : "disabled"}>${ICON_RESTART}${esc(t("ui.cache.rebuild"))}</button>`;
  return `
      <div class="card shaders reveal" data-section="cache" style="--i:1">
        <div class="ch"><h2 data-tip="@cache">${ICON_LAYERS}${esc(t("ui.cache.title"))}</h2>
          <button class="link" data-open="cache">${esc(t("ui.common.open"))}${ARROW}</button></div>
        ${compiling ? `${compRead(true)}${compBar()}` :
          `<p class="cache-line" role="status">${cache ? `<span class="dot calm${cache.hasPipelines ? "" : " info"}"></span>` : ""}<span>${esc(cacheLine)}</span></p>`}
        <div class="btns">${cacheBtns}</div>
      </div>`;
}

function gameFolder(): string {
  const dir = values.GameDir;
  const folder = dir ? (dir.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? dir) : "";
  return `
      <div class="card game reveal" data-section="game" style="--i:4">
        <div class="ch"><h2>${ICON_FOLDER}${esc(t("ui.play.game.title"))}</h2>
          ${dir ? `<button class="link" data-open="game">${esc(t("ui.common.open"))}${ARROW}</button>` : ""}</div>
        ${dir
          ? `<div class="name" title="${esc(dir)}">${esc(folder)}</div><div class="path" title="${esc(dir)}">‎${esc(dir)}‎</div>`
          : `<div class="name">${esc(t("ui.play.game.none"))}</div><div class="path">${esc(t("ui.play.game.none_line"))}</div>`}
        <div class="btns">
          <button class="btn ${boot.title ? "" : "acc"}" data-pick>${ICON_FOLDER}${esc(boot.title ? t("ui.play.game.change") : t("ui.play.game.pick"))}</button>
          ${fullCheck
            ? `<button class="btn" data-files="stop" ${fullStopping ? "disabled" : ""}>${ICON_STOP}${esc(t("ui.common.stop"))}</button>`
            : dir && gcheck?.build ? `<button class="btn" data-files="full" ${running || starting() ? "disabled" : ""} data-tip="@fullcheck">${ICON_SHIELD}${esc(t("ui.tip.fullcheck.title"))}</button>` : ""}
        </div>
        ${dir ? filesLine() : ""}
      </div>
  `;
}

// Every category stays in document order. The rail is an index, not a page switcher.
function settingsPage(id: string): string {
  const pageInfo = PAGES.find(p => p.id === id)!;
  const groups = pageInfo.groups.map(g => {
    const rows = g.rows.filter(s => !s.when || s.when(ctx()));
    const keys = rows.map(r => r.key);
    if (g.id === "preset") keys.push("Profile");
    const changed = keys.filter(k => (values[k] ?? "") !== (DEFAULTS[k] ?? "")).length;
    return { id: g.id, rows, changed };
  }).filter(g => g.rows.length || g.id === "bench" || g.id === "tune");
  const name = (key: string) => esc(t(`group.${key}`));
  const links = groups.map(g => `${g.id === "detail-advanced-textures" ? `<div class="rail-section">${esc(t("ui.advanced"))}</div>` : ""}
    <button data-group="${g.id}" aria-controls="section-${g.id}"><span>${name(g.id)}</span>${g.changed ? `<small aria-hidden="true">${num(g.changed)}</small>` : ""}${CHEVRON}</button>`).join("");
  const sections = groups.map(g => {
    const lead = g.id === "preset" ? profilePanel() : g.id === "cache" ? cachePanel()
      : g.id === "bench" ? benchCard(1) : g.id === "tune" ? tuneCard(1) : "";
    const advanced = g.id.startsWith("detail-advanced-") || g.id === "texture-distance";
    const reset = `<button class="link section-reset" data-reset-group="${g.id}" title="${esc(t("ui.reset_group"))}" aria-label="${esc(t("ui.reset_group"))} · ${name(g.id)}">${ICON_RESTART}</button>`;
    const tools = g.id === "arguments" ? `<button class="link" data-act="switches">${svg(ICON_SLIDERS)}${esc(t("ui.tools.switches.title"))}</button>`
      : g.id === "window-and-controls" ? `<button class="link" data-act="controls">${svg(ICON_PAD)}${esc(t("ui.tools.controls.title"))}</button>` : "";
    return `<section class="section-block" id="section-${g.id}" data-k="${g.id}" data-anchor="${g.id}" aria-label="${name(g.id)}">
      ${lead}
      ${g.rows.length ? `<div class="card group">
        ${g.id !== "preset" ? `<div class="ch"><h2>${name(g.id)}</h2>${tools}${reset}</div>` : ""}
        ${advanced ? `<p class="advisory">${shortcuts(t("ui.detail.experimental"))}</p>` : ""}
        ${g.id === "arguments" ? argumentsPanel() : `<div class="rows">${g.rows.map(row).join("")}</div>`}
        ${g.id === "preset" ? `<div class="preset-foot">${detailBar()}${reset}</div>` : ""}
      </div>` : ""}
      ${g.id === "window-and-controls" ? gameFolder() : ""}
    </section>`;
  }).join("");
  return `<div class="settings-grid">
    <aside class="categories">
      <section class="head"><h1>${esc(t(`page.${id}.title`))}</h1><p>${esc(t(`page.${id}.sub`))}</p></section>
      <nav class="group-tabs" aria-label="${esc(t(`page.${id}.title`))}">${links}</nav>
    </aside>
    <div class="settings-list">${sections}</div>
  </div>`;
}

// Several short sections can share the same final scroll position. Remember
// which one was requested there, then resume tracking on the next scroll.
let sectionGoal: { block: HTMLElement; top: number } | null = null;
function revealSection(target: HTMLElement, center = false) {
  const block = target.closest<HTMLElement>("[data-anchor]");
  const behavior = reduced ? "instant" : "smooth";
  if (!block) {
    target.scrollIntoView({ block: center ? "center" : "start", behavior });
    return;
  }
  const m = $("#main");
  const rect = target.getBoundingClientRect();
  const inset = center ? (m.clientHeight - rect.height) / 2 : 24;
  const offset = m.scrollTop + rect.top - m.getBoundingClientRect().top - inset;
  const top = Math.max(0, Math.min(offset, m.scrollHeight - m.clientHeight));
  sectionGoal = { block, top };
  m.scrollTo({ top, behavior });
  followSection();
}

let sectionFrame = 0;
function followSection() {
  if (sectionFrame) return;
  sectionFrame = requestAnimationFrame(() => {
    sectionFrame = 0;
    markSection();
  });
}

function markSection() {
  const m = $("#main");
  const rail = m.querySelector<HTMLElement>(".group-tabs");
  if (!rail) return;
  const blocks = m.querySelectorAll<HTMLElement>("[data-anchor]");
  const line = m.getBoundingClientRect().top + Math.min(m.clientHeight * 0.26, 160);
  let at = 0;
  if (sectionGoal && Math.abs(m.scrollTop - sectionGoal.top) < 1 && sectionGoal.block.isConnected) {
    at = Array.from(blocks).indexOf(sectionGoal.block);
  } else if (m.scrollHeight > m.clientHeight && m.scrollTop + m.clientHeight >= m.scrollHeight - 2) at = blocks.length - 1;
  else for (let i = 1; i < blocks.length && blocks[i].getBoundingClientRect().top <= line; ++i) at = i;
  const tab = rail.querySelectorAll<HTMLButtonElement>("[data-group]")[at];
  if (!tab || tab.classList.contains("active")) return;
  const prior = rail.querySelector(".active");
  prior?.classList.remove("active");
  prior?.removeAttribute("aria-current");
  tab.classList.add("active");
  tab.setAttribute("aria-current", "location");
  const bounds = rail.getBoundingClientRect(), pos = tab.getBoundingClientRect();
  if (pos.top < bounds.top) rail.scrollTop += pos.top - bounds.top - 4;
  else if (pos.bottom > bounds.bottom) rail.scrollTop += pos.bottom - bounds.bottom + 4;
}

function scrollSection(key: string) {
  const block = document.getElementById("section-" + key);
  if (!block) return;
  closeMenu();
  hideTip(true);
  revealSection(block);
}

const TOOLS: { title: () => string; text: () => string; act: string; icon: string }[] = [
  { title: () => t("ui.tools.feedback.title"), text: () => t("ui.tools.feedback.text"), act: "feedback", icon: ICON_CHAT.replace(/^<svg[^>]*>|<\/svg>$/g, "") },
  { title: () => t("ui.tools.savelogs.title"), text: () => t("ui.tools.savelogs.text"), act: "savelogs", icon: ICON_SAVE.replace(/^<svg[^>]*>|<\/svg>$/g, "") },
  { title: () => t("ui.tools.tester.title"), text: () => t("ui.tools.tester.text"), act: "tester", icon: ICON_KEY.replace(/^<svg[^>]*>|<\/svg>$/g, "") },
  { title: () => t("ui.tools.logs.title"), text: () => t("ui.tools.logs.text"), act: "open:logs", icon: '<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5M9 13h6M9 17h4"/>' },
  { title: () => t("ui.tools.mods.title"), text: () => t("ui.tools.mods.text"), act: "go:mods", icon: '<path d="M10 3h4v3a2 2 0 1 0 4 0V3h3v7h-3a2 2 0 1 0 0 4h3v7h-7v-3a2 2 0 1 0-4 0v3H3v-7h3a2 2 0 1 0 0-4H3V3z"/>' },
  { title: () => t("ui.tools.saves.title"), text: () => t("ui.tools.saves.text"), act: "go:saves", icon: '<path d="M5 3h11l3 3v13a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z"/><path d="M7 3v5h8V3M7 21v-7h10v7"/>' },
  { title: () => t("ui.tools.cache.title"), text: () => t("ui.tools.cache.text"), act: "open:cache", icon: '<path d="M12 3l9 5-9 5-9-5z"/><path d="M3 13l9 5 9-5"/>' },
  { title: () => t("ui.tools.install.title"), text: () => t("ui.tools.install.text"), act: "open:install", icon: ICON_FOLDER.replace(/^<svg[^>]*>|<\/svg>$/g, "") },
  { title: () => t("ui.tools.launchinfo.title"), text: () => t("ui.tools.launchinfo.text"), act: "launchinfo", icon: '<path d="M9 9h10a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H9a1 1 0 0 1-1-1V10a1 1 0 0 1 1-1z"/><path d="M5 15H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1"/>' },
  { title: () => t("ui.tools.switches.title"), text: () => t("ui.tools.switches.text"), act: "switches", icon: '<path d="M4 6h10M18 6h2M4 12h4M12 12h8M4 18h12"/><circle cx="16" cy="6" r="2"/><circle cx="10" cy="12" r="2"/><circle cx="18" cy="18" r="2"/>' },
  { title: () => t("ui.tools.controls.title"), text: () => t("ui.tools.controls.text"), act: "controls", icon: '<rect x="2.5" y="7" width="19" height="11" rx="5.5"/><path d="M7 10.5v4M5 12.5h4M15.5 11.5h.01M17.5 13.5h.01"/>' },
  { title: () => t("ui.tools.changelog.title"), text: () => t("ui.tools.changelog.text"), act: "changelog", icon: '<path d="M5 4h11a2 2 0 0 1 2 2v13a1 1 0 0 0 2 0V9"/><path d="M5 4a1 1 0 0 0-1 1v13a2 2 0 0 0 2 2h14"/><path d="M8 8h6M8 12h6M8 16h4"/>' },
  { title: () => t("ui.tools.scripts.title"), text: () => t("ui.tools.scripts.text"), act: "open:scripts", icon: '<path d="M8 7l-5 5 5 5M16 7l5 5-5 5M13.5 5l-3 14"/>' },
];
/** AMD Fluid Motion Frames: only with an AMD card (the classic launcher's "Fluid Motion" note). */
const AMD_TOOL = { title: () => t("ui.tools.amd.title"), text: () => t("ui.tools.amd.text"), act: "amd", icon: '<rect x="3" y="6" width="12" height="12" rx="2"/><path d="M18 8v8M21 9.5v5"/>' };
const ARROW = '<svg viewBox="0 0 24 24"><path d="M7 17L17 7M8 7h9v9"/></svg>';

const ICON_DOWN = '<svg viewBox="0 0 24 24"><path d="M12 4v11M7.5 10.5L12 15l4.5-4.5"/><path d="M5 20h14"/></svg>';

const mb = (bytes: number) => `${Math.max(1, Math.round(bytes / 1e6))} MB`;

function updatesCard(i: number): string {
  const have = boot.version || t("ui.common.unknown");
  const busy = !!updStep;
  const line = updStep
    ? `<span class="dot busy"></span>${esc(updStep.total && updStep.done && updStep.done < updStep.total ? t("ui.upd.step_of", { step: updStep.say, done: mb(updStep.done), total: mb(updStep.total) }) : t("ui.common.step", { step: updStep.say }))}`
    : updChecking
      ? `<span class="spinner"></span>${esc(t("ui.upd.looking"))}`
      : updErr
        ? `<span class="dot warn calm"></span>${esc(updErr)}`
        : upd
          ? `<span class="dot${upd.newer ? "" : " calm"}"></span>${esc(updateResult(upd))}`
          : esc(t("ui.upd.installed", { current: have }));
  const pct = updStep && updStep.total ? Math.min(100, (updStep.done / updStep.total) * 100) : 0;
  const news = upd?.newer
    ? `<div class="bg-h"><b>${esc(upd.name || upd.latest)}</b><span>${esc([upd.published, mb(upd.size)].filter(Boolean).join(" · "))}</span></div>
      <div class="notes">${upd.notes.trim() ? para(upd.notes) : `<p>${esc(t("ui.upd.no_notes"))}</p>`}</div>
      ${upd.checksum ? "" : `<p class="desc warnline">${esc(t("ui.upd.no_checksum"))}</p>`}
      <div class="btns">
        <button class="btn acc" data-upd="install" ${busy || !upd.checksum || running || starting() || !!compiling ? "disabled" : ""}>${ICON_DOWN}${esc(t("ui.upd.install", { version: upd.latest }))}</button>
        <button class="btn" data-upd="page">${ICON_OPEN}${esc(t("ui.upd.page"))}</button>
      </div>
      ${busy ? `<div class="track upd-track"><i style="--p:${pct.toFixed(1)}%"></i></div>` : ""}`
    : "";
  const retry = kept?.state === "rolling-back";
  const back = kept && (kept.state === "started" || kept.state === "waiting" || retry)
    ? `<div class="kept"><p class="desc">${retry
        ? esc(kept.from ? t("ui.upd.back_failed", { from: kept.from }) : t("ui.upd.back_failed.none"))
        : esc(kept.from
          ? kept.to ? t("ui.upd.kept.from_to", { from: kept.from, to: kept.to }) : t("ui.upd.kept.from", { from: kept.from })
          : kept.to ? t("ui.upd.kept.to", { to: kept.to }) : t("ui.upd.kept.none"))}</p>
      <button class="btn sm" data-upd="back" ${busy || running || starting() || !!compiling ? "disabled" : ""}>${ICON_BACK}${esc(retry ? t("ui.upd.try_again") : t("ui.upd.go_back"))}</button></div>`
    : "";
  return `<section class="card upd reveal" data-section="upd" style="--i:${i}">
    <div class="ch"><div><h2>${esc(t("ui.upd.title"))}</h2><p class="desc">${esc(t("ui.upd.desc"))}</p></div>
      <button class="btn sm" data-upd="check" ${updChecking || busy ? "disabled" : ""}>${ICON_RESTART}${esc(t("ui.upd.check"))}</button></div>
    <div class="snote first">${line}</div>
    ${news}${back}
  </section>`;
}

const toolSections = () => ["upd", "settings", "cachemove", ...(boot.rootOk ? ["downloads"] : []), "look", "tools"];

function toolsPage(): string {
  const tiles = boot.hardware.vendor === "AMD" ? [...TOOLS, AMD_TOOL] : TOOLS;
  return `<section class="head reveal" style="--i:0"><h1>${esc(t("ui.tools.title"))}</h1><p>${esc(t("ui.tools.sub"))}</p></section>
  <div class="jumpbar">${toolSections().map((id) => `<button data-jump="${id}">${esc(t(`ui.${id}.title`))}</button>`).join("")}</div>
  ${updatesCard(1)}
  ${settingsCard(2)}
  ${cacheCard(2)}
  ${boot.rootOk ? downloadsCard(2) : ""}
  <section class="card reveal" data-section="look" style="--i:2">
    <div class="ch"><div><h2>${esc(t("ui.look.title"))}</h2><p class="desc">${esc(t("ui.look.desc"))}</p></div></div>
    ${lookPicker()}
  </section>
  <section class="tools" data-section="tools">${tiles.map(
    (x, i) => `<button class="tool reveal" style="--i:${i + 3}" data-act="${x.act}"><span class="ico"><svg viewBox="0 0 24 24">${x.icon}</svg></span><b>${esc(x.title())}${ARROW}</b><small>${esc(x.text())}</small></button>`,
  ).join("")}</section>
  <section class="card about reveal" style="--i:${tiles.length + 3}">${logo("about")}<div style="min-width:0">
    <div class="name">ViCity</div>
    <div class="kv">
      <b>${esc(t("ui.tools.about.launcher"))}</b><span>${esc(boot.launcherVersion)}</span>
      <b>${esc(t("ui.tools.about.build"))}</b><span>${esc(boot.version || t("ui.common.unknown"))}</span>
      <b>${esc(t("ui.tools.about.install"))}</b><span title="${esc(boot.root)}">${esc(boot.root)}</span>
      <b>${esc(t("ui.tools.about.community"))}</b><span><button class="kvlink" data-setup-link="fluxer" title="${esc(t("ui.common.opens_fluxer"))}">${esc(t("ui.tools.about.fluxer"))}</button></span>
    </div>
  </div></section>`;
}

// ---- the classic launcher's tools (see src-tauri/src/tools.rs) --------------------------------------------------

/** One filled profile slot (`profiles.json`, shared with the classic launcher). */
interface SlotInfo { num: number; saved: string; profile: string }
interface SlotLoad { values: Record<string, string>; profile: string | null; extra: string }
interface Preset { file: string; name: string; size: number }
interface CachePlan { from: string; to: string; bytes: number; files: number; same: boolean; existing: number }
type Addon = "xess" | "dlss" | "anr" | "sixm";
interface Downloads { xess: boolean; dlss: boolean; anr: boolean; sixm: string; sixmInstalled: boolean }
interface AddonProgress {
  addon: string;
  file: string;
  phase: "connecting" | "downloading" | "verifying" | "installing";
  done: number;
  total: number | null;
}
interface SwitchValues { stock: Record<string, string>; active: Record<string, string> }

/** The four slots once read (null: not yet), and why they could not be. */
let pslots: (SlotInfo | null)[] | null = null;
let pslotsErr = "";
let downloads: Downloads | null = null;
let fetchingWhat: Addon | "" = "";
let removing = false;
let transfer: AddonProgress | null = null;
let downloadSeq = 0;
const demoDownloads: Downloads = { xess: demoState !== "downloads", anr: false, dlss: false, sixm: "p11.34", sixmInstalled: true };
/** The shader cache being moved: how far, in bytes. */
let cacheMove: { done: number; total: number } | null = null;
/** A settings action running (export, import, a reset): its buttons wait. */
let settingsWork = false;

const ICON_SLIDERS = '<path d="M4 6h10M18 6h2M4 12h4M12 12h8M4 18h12"/><circle cx="16" cy="6" r="2"/><circle cx="10" cy="12" r="2"/><circle cx="18" cy="18" r="2"/>';
const ICON_PAD = '<rect x="2.5" y="7" width="19" height="11" rx="5.5"/><path d="M7 10.5v4M5 12.5h4M15.5 11.5h.01M17.5 13.5h.01"/>';
const ICON_NEWS = '<path d="M5 4h11a2 2 0 0 1 2 2v13a1 1 0 0 0 2 0V9"/><path d="M5 4a1 1 0 0 0-1 1v13a2 2 0 0 0 2 2h14"/><path d="M8 8h6M8 12h6M8 16h4"/>';
const ICON_FILE_OUT = '<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5M12 18v-6M9.5 14.5L12 12l2.5 2.5"/>';
const ICON_FILE_IN = '<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5M12 12v6M9.5 15.5L12 18l2.5-2.5"/>';
const svg = (paths: string) => `<svg viewBox="0 0 24 24">${paths}</svg>`;

/** The settings a settings file and a slot carry (every one with a list of choices). */
const choiceKeys = () => Object.keys(choiceLists());

async function loadSlots() {
  if (!boot.rootOk) return;
  try { pslots = await call<(SlotInfo | null)[]>("slots_list"); pslotsErr = ""; } catch (e) { pslots = [null, null, null, null]; pslotsErr = String(e); }
  if (page === "graphics" || page === "play") render();
}

/** `yyyy-MM-ddTHH:mm:ss` (local time) as "12 min ago" and the like. */
const slotAgo = (saved: string) => { const d = new Date(saved); return isNaN(+d) ? saved : ago(d); };

/** The profile slots under the profile cards on Home (the classic launcher's Load / Save Slot 1-4). */
function slotsRow(): string {
  if (!boot.rootOk) return "";
  const list = pslots ?? [null, null, null, null];
  const cell = (n: number) => {
    const s = list[n - 1];
    const line = s ? `${profileName(s.profile || "Auto")} · ${slotAgo(s.saved)}` : t("ui.slots.empty");
    return `<div class="pslot ${s ? "on" : ""}"><span class="pl"><b>${esc(t("ui.slots.slot", { n }))}</b><small title="${esc(s?.saved ?? "")}">${esc(line)}</small></span>
      <span class="pb"><button class="btn sm" data-pslot="load:${n}" ${s && !settingsWork ? "" : "disabled"}>${esc(t("ui.slots.load"))}</button><button class="btn sm" data-pslot="save:${n}" ${settingsWork || pslotsErr ? "disabled" : ""}>${esc(t("ui.slots.save"))}</button></span></div>`;
  };
  return `<div class="pslots-h"><b>${esc(t("ui.slots.title"))}</b><span title="${esc(pslotsErr || t("ui.slots.hint"))}">${esc(pslotsErr || t("ui.slots.hint"))}</span></div>
    <div class="pslots">${[1, 2, 3, 4].map(cell).join("")}</div>`;
}

async function slotAct(what: string) {
  if (modalOpen || settingsWork) return;
  const [verb, n] = what.split(":");
  const num = +n;
  await flush();
  // Read again: the classic launcher may have saved a slot since the page showed them.
  await loadSlots();
  if (pslotsErr) { toast(pslotsErr, true); return; }
  const s = pslots?.[num - 1] ?? null;
  if (verb === "save") {
    if (s) {
      const r = await modal({
        icon: svg(ICON_SLIDERS),
        title: t("ui.slots.save_over_title", { n: num }),
        body: `<p>${esc(t("ui.slots.save_over_body", { n: num, profile: profileName(s.profile || "Auto"), when: slotAgo(s.saved) }))}</p>`,
        buttons: [{ id: "cancel", label: t("ui.slots.cancel") }, { id: "save", label: t("ui.slots.save_over"), kind: "acc" }],
      });
      if (r !== "save") return;
    }
    try {
      await call("slot_save", { num, keys: choiceKeys() });
      toast(t("ui.slots.saved", { n: num }));
    } catch (e) { toast(String(e), true); }
    await loadSlots();
    return;
  }
  if (!s) return;
  const r = await modal({
    icon: svg(ICON_SLIDERS),
    title: t("ui.slots.load_title", { n: num }),
    body: `<p>${esc(t("ui.slots.load_body", { profile: profileName(s.profile || "Auto"), when: slotAgo(s.saved) }))}</p>
      <p class="fine">${esc(t("ui.slots.load_fine"))}</p><div class="err" role="alert"></div>`,
    buttons: [{ id: "cancel", label: t("ui.slots.cancel") }, { id: "load", label: t("ui.slots.load"), kind: "acc" }],
    onAction: async (id, box) => {
      if (id !== "load") return;
      try {
        const l = await call<SlotLoad>("slot_load", { num, choices: choiceLists() });
        for (const [k, v] of Object.entries(l.values)) set(k, v);
        if (l.profile) set("Profile", l.profile);
        set("Extra", l.extra);
        await flush();
      } catch (e) { modalError(box, String(e)); return false; }
    },
  });
  if (r === "load") { render(); toast(t("ui.slots.loaded", { n: num })); }
}

// -- settings: export, import, resets --

/** A setting's name as the pages show it. */

async function exportSettings() {
  if (settingsWork || modalOpen) return;
  const path = demo ? "C:\\Users\\you\\Documents\\my-settings.vicity.ini" : await saveDialog({ title: t("ui.settings.export_title"), defaultPath: "my-settings.vicity.ini", filters: [{ name: t("ui.settings.export_filter"), extensions: ["ini"] }] });
  if (typeof path !== "string") return;
  settingsWork = true;
  render();
  try {
    await flush();
    await call<number>("export_settings", { path, keys: choiceKeys() });
    toast(t("ui.settings.saved", { path }));
  } catch (e) { toast(String(e), true); } finally { settingsWork = false; render(); }
}

async function importSettings() {
  if (settingsWork || modalOpen) return;
  const path = demo ? "C:\\Users\\you\\Documents\\my-settings.vicity.ini" : await openDialog({ title: t("ui.settings.import_title"), filters: [{ name: t("ui.settings.import_filter"), extensions: ["ini"] }] });
  if (typeof path !== "string") return;
  let got: Record<string, string>;
  try { got = await call<Record<string, string>>("read_settings_file", { path, choices: choiceLists() }); } catch (e) { toast(String(e), true); return; }
  await flush();
  const all = Object.entries(got);
  const diff = all.filter(([k, v]) => unstar(values[k] ?? DEFAULTS[k] ?? "").toLowerCase() !== unstar(v).toLowerCase());
  if (!diff.length) { toast(tn("ui.settings.loaded_same", all.length)); return; }
  const shown = diff.slice(0, 12).map(([k, v]) => `<li><b>${shortcuts(labelOf(k))}</b>: ${esc(unstar(values[k] ?? DEFAULTS[k] ?? "") || "–")} → ${esc(v)}</li>`).join("");
  const more = diff.length > 12 ? `<li>${esc(tn("ui.settings.and_more", diff.length - 12))}</li>` : "";
  const r = await modal({
    icon: svg(ICON_FILE_IN),
    title: t("ui.settings.load_title"),
    body: `<p>${esc(tn("ui.settings.differ", diff.length, { total: all.length, file: path.split(/[\\/]/).pop() ?? path }))}</p>
      <ul class="changes">${shown}${more}</ul>
      <p class="fine">${esc(t("ui.settings.load_fine"))}</p>`,
    buttons: [{ id: "cancel", label: t("ui.settings.cancel") }, { id: "load", label: t("ui.settings.load_them"), kind: "acc" }],
  });
  if (r !== "load") return;
  for (const [k, v] of all) set(k, v);
  await flush();
  render();
  toast(tn("ui.settings.loaded", all.length));
}

/** The settings file again, after the backend changed it. */
async function reloadSettings() {
  const fresh = await call<Boot>("boot");
  for (const k of Object.keys(values)) if (!(k in fresh.settings) && k in DEFAULTS) values[k] = DEFAULTS[k];
  for (const [k, v] of Object.entries(fresh.settings)) values[k] = v;
}

async function resetAllSettings() {
  if (settingsWork || modalOpen) return;
  const r = await modal({
    icon: svg(ICON_RESTART.replace(/^<svg[^>]*>|<\/svg>$/g, "")),
    title: t("ui.settings.reset_all_title"),
    body: `<p>${esc(t("ui.settings.reset_all_body"))}</p>
      <p class="fine">${shortcuts(t("ui.settings.reset_all_fine"))}</p><div class="err" role="alert"></div>`,
    buttons: [{ id: "cancel", label: t("ui.settings.cancel") }, { id: "reset", label: t("ui.settings.reset_all"), kind: "acc" }],
    onAction: async (id, box) => {
      if (id !== "reset") return;
      clearTimeout(saveTimer);
      await flush();
      try { await call("reset_all_settings"); await reloadSettings(); } catch (e) { modalError(box, String(e)); return false; }
    },
  });
  if (r !== "reset") return;
  render();
  toast(t("ui.settings.reset_all_done"));
}

async function resetGameSettings() {
  if (settingsWork || modalOpen) return;
  if (!ready()) { toast(t("ui.settings.pick_folder"), true); return; }
  if (running || starting()) { toast(t("ui.settings.close_game"), true); return; }
  const id = boot.title?.titleId ?? "";
  const r = await modal({
    icon: svg(ICON_RESTART.replace(/^<svg[^>]*>|<\/svg>$/g, "")),
    title: t("ui.settings.reset_game_title"),
    body: `<p>${shortcuts(t("ui.settings.reset_game_body", { id }))}</p>
      <p class="fine">${esc(t("ui.settings.reset_game_fine"))}</p><div class="err" role="alert"></div>`,
    buttons: [{ id: "cancel", label: t("ui.settings.cancel") }, { id: "reset", label: t("ui.settings.reset_game"), kind: "acc" }],
    onAction: async (a, box) => {
      if (a !== "reset") return;
      try {
        const had = await call<boolean>("reset_game_settings");
        toast(had ? t("ui.settings.reset_game_done") : t("ui.settings.reset_game_none"));
      } catch (e) { modalError(box, String(e)); return false; }
    },
  });
  void r;
}

function settingsCard(i: number): string {
  const lock = settingsWork;
  const resetDisabled = lock || !ready() || running || starting();
  const resetTip = esc(t("ui.settings.reset_game_tip"));
  return `<section class="card reveal" data-section="settings" style="--i:${i}">
    <div class="ch"><div><h2>${esc(t("ui.settings.title"))}</h2><p class="desc">${esc(t("ui.settings.desc"))}</p></div></div>
    <div class="btns wrap">
      <button class="btn" data-set="export" ${lock ? "disabled" : ""}>${svg(ICON_FILE_OUT)}${esc(t("ui.settings.export_btn"))}</button>
      <button class="btn" data-set="import" ${lock ? "disabled" : ""}>${svg(ICON_FILE_IN)}${esc(t("ui.settings.import_btn"))}</button>
      <button class="btn" data-set="resetall" ${lock ? "disabled" : ""}>${ICON_RESTART}${esc(t("ui.settings.reset_all_btn"))}</button>
      <button class="btn" data-set="resetgame" ${resetDisabled ? `disabled title="${resetTip}"` : 'data-tip="@reset-game"'} aria-description="${resetTip}">${ICON_RESTART}${esc(t("ui.settings.reset_game_btn"))}</button>
    </div>
  </section>`;
}

// -- the shader cache's folder --

function cacheCard(i: number): string {
  const busy = !!cacheMove;
  const pct = cacheMove && cacheMove.total ? Math.min(100, (cacheMove.done / cacheMove.total) * 100) : 0;
  const lock = busy || running || starting() || !!compiling;
  const line = busy
    ? `<span class="dot busy"></span>${esc(cacheMove!.total ? t("ui.cachemove.moving_of", { done: gb(cacheMove!.done), total: gb(cacheMove!.total) }) : t("ui.cachemove.moving"))}…`
    : running || starting() || compiling
      ? `<span class="dot warn calm"></span>${esc(t("ui.cachemove.waiting"))}`
      : "";
  return `<section class="card reveal" data-section="cachemove" style="--i:${i}">
    <div class="ch"><div><h2>${esc(t("ui.cachemove.title"))}</h2><p class="desc">${esc(t("ui.cachemove.desc"))}</p></div></div>
    <div class="cpath" title="${esc(cache?.path ?? "")}"><b>${cache ? esc(gb(cache.bytes)) : "…"}</b><span>‎${esc(cache?.path ?? "")}‎</span></div>
    <div class="btns wrap">
      <button class="btn" data-cachedir="move" ${lock ? "disabled" : ""}>${ICON_FOLDER}${esc(t("ui.cachemove.move_btn"))}</button>
      <button class="btn" data-open="cache">${ICON_OPEN}${esc(t("ui.cachemove.open"))}</button>
      <span class="snote">${line}</span>
    </div>
    ${busy ? `<div class="track upd-track"><i style="--p:${pct.toFixed(1)}%"></i></div>` : ""}
  </section>`;
}

async function moveCache() {
  if (cacheMove || modalOpen || running || starting() || compiling) return;
  const picked = demo ? "D:\\Games" : await openDialog({ directory: true, title: t("ui.cachemove.pick_title") });
  if (typeof picked !== "string") return;
  let plan: CachePlan;
  try { plan = await call<CachePlan>("cache_move_plan", { picked }); } catch (e) { toast(String(e), true); return; }
  if (plan.same) { toast(t("ui.cachemove.same", { path: plan.to })); return; }
  const r = await modal({
    icon: ICON_FOLDER,
    title: t("ui.cachemove.ask_title"),
    body: `<p>${esc(tn("ui.cachemove.ask_body", plan.files, { n: num(plan.files), size: gb(plan.bytes), from: plan.from, to: plan.to }))}</p>
      ${plan.existing ? `<p class="warnbox">${esc(tn("ui.cachemove.existing", plan.existing, { n: num(plan.existing) }))}</p>` : ""}
      <p class="fine">${esc(t("ui.cachemove.ask_fine"))}</p>`,
    buttons: [{ id: "cancel", label: t("ui.cachemove.cancel") }, { id: "move", label: t("ui.cachemove.move"), kind: "acc" }],
  });
  if (r !== "move") return;
  cacheMove = { done: 0, total: plan.bytes };
  render();
  try {
    await flush();
    const to = await call<string>("cache_move", { picked });
    values.CacheDir = demo ? plan.to : to;
    toast(t("ui.cachemove.moved", { path: values.CacheDir }));
  } catch (e) {
    toast(String(e), true);
  } finally {
    cacheMove = null;
    render();
    refreshCache();
  }
}

// -- Optional components: Tools and automatic downloads on Play --------------------

const DOWNLOADS: { id: Addon; title: () => string; text: () => string; get: () => string }[] = [
  { id: "xess", title: () => "Intel XeSS", text: () => t("ui.downloads.xess_text"), get: () => t("ui.downloads.xess_get") }, // i18n-ignore: product name
  { id: "dlss", title: () => "NVIDIA DLSS", text: () => t("ui.downloads.dlss_text"), get: () => t("ui.downloads.dlss_get") }, // i18n-ignore: product name
  { id: "anr", title: () => "Apex ANR FG", text: () => t("ui.downloads.anr_text"), get: () => t("ui.downloads.anr_get") }, // i18n-ignore: product name
  { id: "sixm", title: () => t("ui.downloads.sixm_title"), text: () => t("ui.downloads.sixm_text"), get: () => t("ui.downloads.sixm_get") },
];

const installed = (id: Addon, state = downloads) => !!state && (id === "sixm" ? state.sixmInstalled : state[id]);
const addonName = (id: string) => DOWNLOADS.find(d => d.id === id)?.title() ??
  (id === "vise" ? "VISE" : id === "ultrawide" ? labelOf("Ultrawide") : id);

async function loadDownloads() {
  if (!boot.rootOk) return;
  const seq = ++downloadSeq;
  const state = await call<Downloads>("downloads_state").catch(() => null);
  if (seq !== downloadSeq) return;
  downloads = state;
  if (page === "tools") render();
}

// Selecting an option doesn't start network traffic. Check again in case a
// manual install took place since Tools was last open.
async function downloadHint(key: string, value: string) {
  if (!boot.rootOk || starting() || fetchingWhat) return;
  const pick = unstar(value);
  const id = pick.startsWith("XeSS") ? "xess" : pick.startsWith("ANR") ? "anr" : pick === "DLSS" ? "dlss" : null;
  if (!id || linkedSettings[key]?.some(k => overrides(values.Extra).has("VICITY_" + k))) return;
  const state = await call<Downloads>("downloads_state").catch(() => null);
  if (state && !installed(id, state) && values[key] === value && !starting() && !fetchingWhat) {
    toast(t("ui.downloads.next", { name: addonName(id) }), false, ICON_DOWN);
  }
}

function downloadMeter(p: AddonProgress): string {
  const receiving = p.phase === "downloading";
  const name = addonName(p.addon);
  const title = receiving || p.phase === "connecting" ? t("ui.downloads.started", { name }) : name;
  const pct = receiving && p.total && p.total > 0 ? Math.min(100, Math.floor(100 * p.done / p.total)) : null;
  const message = receiving ? bytes(p.done) + (p.total ? ` / ${bytes(p.total)}` : "") :
    p.phase === "verifying" ? t("ui.downloads.verifying") :
    p.phase === "installing" ? t("ui.downloads.installing") : t("ui.downloads.connecting");
  return `<div class="transfer-content"><div class="transfer-head"><b>${ICON_DOWN}${esc(title)}</b><strong>${pct === null ? "" : pct + "%"}</strong></div>
    <div class="transfer-track" role="progressbar" aria-label="${esc(title)}" aria-valuetext="${esc(message)}" ${pct === null ? "" : `aria-valuenow="${pct}"`}>
      <i ${pct === null ? 'class="pulse"' : `style="width:${pct}%"`}></i>
    </div>
    <div class="transfer-meta"><span>${esc(p.file)}</span><span>${esc(message)}</span></div></div>`;
}

// Update only the meter for each packet. Keep the notification visible when
// the user leaves Tools or scrolls away from the active component.
function positionTransfer() {
  const box = $("#transfer");
  if (!transfer) { box.hidden = true; return; }
  const inline = document.querySelector<HTMLElement>(".dl-meter:not(:empty)");
  const rect = inline?.getBoundingClientRect(), main = $("#main").getBoundingClientRect();
  const top = document.querySelector(".jumpbar")?.getBoundingClientRect().bottom ?? main.top;
  box.hidden = !!rect && rect.top >= top && rect.bottom <= main.bottom;
}

function paintTransfer() {
  const html = transfer ? downloadMeter(transfer) : "";
  for (const el of document.querySelectorAll<HTMLElement>("#transfer, .dl-meter")) {
    const next = el.id === "transfer" || el.dataset.meter === transfer?.addon ? html : "";
    if (next) patch(el, next);
    else if (el.firstChild) el.replaceChildren();
  }
  positionTransfer();
}

function onTransfer(p: AddonProgress) {
  if (!launching && fetchingWhat !== p.addon) return;
  const first = transfer?.addon !== p.addon;
  transfer = p;
  if (first && launching) toast(t("ui.downloads.started", { name: addonName(p.addon) }), false, ICON_DOWN);
  paintTransfer();
}

function downloadsCard(i: number): string {
  const lock = !!fetchingWhat || running || starting() || !!compiling || !!updStep || !!benchProg || !!tuneProg;
  const rows = DOWNLOADS.map(d => {
    const has = installed(d.id);
    const status = !downloads ? "…" : !has ? t("ui.downloads.not_yet") : d.id === "sixm" && downloads.sixm
      ? t("ui.downloads.version", { version: downloads.sixm }) : t("ui.downloads.in_place");
    const busy = fetchingWhat === d.id;
    const disabled = lock || !downloads ? "disabled" : "";
    return `<div class="dl" data-k="addon-${d.id}" data-section="addon-${d.id}">
      <div class="si"><b>${esc(d.title())}<em class="${has ? "ok" : ""}">${esc(status)}</em></b>
        <small>${esc(d.text())}</small>
        <button class="link manual-download" data-manual="${d.id}" aria-label="${esc(d.title())} · ${esc(t("ui.downloads.manual"))}">${esc(t("ui.downloads.manual"))}${ARROW}</button>
      </div>
      <div class="dl-actions">
        ${!has || d.id === "sixm" ? `<button class="btn sm" data-dl="${d.id}" ${disabled}>${busy && !removing ? '<span class="spinner"></span>' : ICON_DOWN}${esc(d.get())}</button>` : ""}
        ${has ? `<button class="btn sm dl-remove" data-uninstall="${d.id}" aria-label="${esc(t("ui.downloads.uninstall"))} · ${esc(d.title())}" ${disabled}>${busy && removing ? '<span class="spinner"></span>' : ICON_TRASH}${esc(t("ui.downloads.uninstall"))}</button>` : ""}
      </div>
      <div class="dl-meter" data-meter="${d.id}">${transfer?.addon === d.id ? downloadMeter(transfer) : ""}</div>
    </div>`;
  }).join("");
  return `<section class="card reveal" data-section="downloads" style="--i:${i}">
    <div class="ch"><div><h2>${esc(t("ui.downloads.title"))}</h2><p class="desc">${esc(t("ui.downloads.desc"))} ${running || starting() ? esc(t("ui.downloads.close_first")) : ""}</p></div></div>
    <div class="dls">${rows}</div>
  </section>`;
}

async function getDownload(id: Addon, remove = false) {
  if (fetchingWhat || running || starting() || compiling || modalOpen || !downloads) return;
  const name = addonName(id), folder = ".vicity-removed";
  if (remove) {
    if (!installed(id)) return;
    const r = await modal({
      icon: ICON_TRASH, title: t("ui.downloads.confirm", { name }),
      body: `<p>${esc(t("ui.downloads.confirm_body", { folder }))}</p>`,
      buttons: [{ id: "cancel", label: t("ui.downloads.cancel") }, { id: "go", label: t("ui.downloads.uninstall"), kind: "acc" }],
    });
    if (r !== "go") return;
  } else if (id === "sixm") {
    const r = await modal({
      icon: ICON_DOWN,
      title: t("ui.downloads.sixm_ask_title"),
      body: `<p>${esc(t("ui.downloads.sixm_ask_body"))}</p>
        <p class="fine">${esc(t("ui.downloads.sixm_ask_fine"))}</p>`,
      buttons: [{ id: "cancel", label: t("ui.downloads.cancel") }, { id: "go", label: t("ui.downloads.update"), kind: "acc" }],
    });
    if (r !== "go") return;
  }
  if (fetchingWhat || running || starting() || compiling || tuneProg || benchProg || updStep) return;
  fetchingWhat = id;
  removing = remove;
  render();
  try {
    const msg = await call<string>("get_download", { what: id, remove });
    toast(remove ? t("ui.downloads.removed", { name, folder }) : msg || t("ui.downloads.installed", { name }));
  } catch (e) {
    toast(String(e), true);
  } finally {
    transfer = null;
    paintTransfer();
    await loadDownloads();
    fetchingWhat = "";
    removing = false;
    render();
  }
}

// -- Copy Launch Info, AMD Fluid Motion Frames --

async function copyLaunchInfo() {
  try {
    await flush();
    const text = demo ? "ViCity launch info (2026-12-10T10:15:00)\r\nGPU: AMD Radeon RX 9070 XT (RDNA4)" : await call<string>("launch_info"); // i18n-ignore (the dev preview's made-up info)
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      // The web view without clipboard rights: the old way, through a selection.
      const ta = document.createElement("textarea");
      ta.value = text;
      document.body.append(ta);
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      if (!ok) throw new Error(t("ui.launchinfo.no_clipboard"));
    }
    toast(t("ui.launchinfo.copied"));
  } catch (e) {
    toast(t("ui.launchinfo.failed", { error: String(e) }), true);
  }
}

async function openAmdSoftware() {
  try { await call("open_amd_software"); } catch (e) { toast(String(e), true); }
}

// -- the Switches guide --

interface SwitchRow { name: string; example: string }
const SWITCHES: SwitchRow[] = guides.switches;
/** A switch's text in the picked language (switch.<NAME>). */
const switchText = (r: SwitchRow) => t(`switch.${r.name}`);
/** A switch the launcher never sets shows its stock default instead of "(not set)". */
const SW_FALLBACK: Record<string, string> = { VICITY_OWNED_SLAB: "0" };
/** Read when shown and when compared (the language can change while the window is open). */
const NOT_SET = () => t("ui.switches.not_set");

const germanOptions = new Map<string, string>((Object.keys(optionEN) as (keyof typeof optionEN)[]).map(k => [optionEN[k], optionDE[k]]));
const optionText = (s: string) => languageCode() === "de" ? germanOptions.get(s) ?? s : s;
const optGroups = [...new Set(options.map(o => o.group))];
let argFilter = "", argGroup = "all";
const typedNames = new Set(options.map(o => o.key));
const engineKeys = () => [...new Set([...argumentNames, ...overrides(values.Extra).keys()])]
  .filter(key => !typedNames.has(key) && key !== "VICITY_COOP" && key !== "VICITY_INPUT_SCRIPT").sort();
function argumentsPanel() {
  const active = overrides(values.Extra);
  const control = (o: typeof options[number]) => {
    const current = active.get(o.key);
    const attrs = `data-override="${o.key}" aria-label="${esc(optionText(o.label))}"`;
    const auto = esc(t("ui.inherit"));
    const custom = current !== undefined && !o.values?.some(([v]) => v === current);
    const input = o.values ? `<select ${attrs}>
      <option value="">${auto}</option>
      ${custom ? `<option selected disabled value="${esc(current!)}">${esc(current! || "=")}</option>` : ""}
      ${o.values.map(([v, text]) => `<option value="${esc(v)}" ${current === v ? "selected" : ""}>${esc(optionText(text))}</option>`).join("")}</select>`
      : `<input type="number" ${attrs} min="${o.min}" max="${o.max}" step="${o.step}" placeholder="${auto}" value="${esc(current ?? "")}">`;
    return `<div class="opt-row" data-k="${o.key}" data-setting="${o.key}" data-family="${esc(o.group)}">
      <div><b>${o.key === "VICITY_WHEEL_SCROLL_INVERT" ? mouse("wheel") : ""}${esc(optionText(o.label))}</b><small>${shortcuts(optionText(o.hint))}</small><code>${o.key}</code></div>
      ${input}<button type="button" class="link" data-clear-arg="${o.key}" ${current === undefined ? "disabled" : ""} title="${auto}" aria-label="${esc(optionText(o.label))} · ${auto}">${ICON_RESTART}</button>
    </div>`;
  };
  return `<div class="arg-panel">
    <details class="custom-args">
      <summary>${esc(labelOf("Extra"))} <b>${num(active.size)}</b>${CHEVRON}</summary>
      <p class="desc">${esc(t("ui.args.priority"))}</p>
      ${row(findSetting("Extra")!)}
      <form class="custom-pair">
        <input name="switch" aria-label="${esc(t("ui.switches.name"))}" placeholder="${esc(t("ui.switches.name"))}" list="switch-names" required pattern="[a-zA-Z0-9_]+" autocomplete="off" spellcheck="false">
        <datalist id="switch-names">${argumentNames.map(key => `<option value="${key}"></option>`).join("")}</datalist>
        <input name="value" aria-label="${esc(t("ui.switches.value"))}" placeholder="${esc(t("ui.switches.value"))}" pattern="[^;]*" autocomplete="off" spellcheck="false">
        <button class="btn" type="submit">${esc(t("ui.switches.insert"))}</button>
      </form>
      <div class="custom-list">${[...active].map(([key,v]) =>
        `<button data-clear-arg="${esc(key)}" title="${esc(t("ui.inherit"))}">${esc(key.slice(7))}=${esc(v)} ×</button>`).join("")}</div>
    </details>
    <div class="opt-filters"><input type="search" id="opt-filter" aria-label="${esc(t("ui.search.title"))}" placeholder="${esc(t("ui.search.title"))}" value="${esc(argFilter)}">
      <select id="opt-category" aria-label="${esc(t("group.arguments"))}"><option value="all">${esc(t("ui.discover.all"))}</option>${optGroups.map(g =>
        `<option value="${esc(g)}" ${argGroup === g ? "selected" : ""}>${esc(optionText(g))}</option>`).join("")}
      <option value="other">${esc(t("ui.switches.title"))}</option></select></div>
    <div class="opt-list">${optGroups.map(g => `<div class="opt-family"><h3>${esc(optionText(g))}</h3>
      ${options.filter(o => o.group === g).map(control).join("")}</div>`).join("")}</div>
    <div id="engine-keys"></div>
    <p class="desc" id="opt-none" hidden>${esc(t("ui.search.none"))}</p>
</div>`;
}

function bindArguments(m: HTMLElement) {
  const search = m.querySelector<HTMLInputElement>("#opt-filter");
  if (!search) return;
  const category = $<HTMLSelectElement>("#opt-category", m);
  if (search !== document.activeElement) search.value = argFilter;
  const filter = () => {
    const words = argFilter.trim().toLowerCase().split(/\s+/);
    let shown = 0;
    for (const r of m.querySelectorAll<HTMLElement>(".opt-row")) {
      const match = words[0] ? words.every(w => r.firstElementChild!.textContent!.toLowerCase().includes(w)) : argGroup === "all" || r.dataset.family === argGroup;
      r.hidden = !match;
      if (match) shown++;
    }
    for (const family of m.querySelectorAll<HTMLElement>(".opt-family")) {
      family.hidden = !family.querySelector(".opt-row:not([hidden])");
    }
    followSection();
    // Lesser-known engine flags can be build-specific. Never guess a
    // value or turn a flag on simply because its name matched a search.
    const extra = engineKeys().filter(k => words[0] ? words.every(w => k.toLowerCase().includes(w)) : argGroup === "other");
    const list = $("#engine-keys", m);
    const active = overrides(values.Extra);
    const rows = extra.length ? `<p class="desc">${esc(t("ui.args.priority"))}</p>` + extra.map(key =>
      `<div class="opt-row opt-key" data-k="${key}" data-setting="${key}">
        <code>${key}</code><input data-override="${key}" type="text" spellcheck="false" aria-label="${key}" pattern="[^;]*"
          value="${esc(active.get(key) ?? "")}" placeholder="${esc(t("ui.inherit"))}">
        <button type="button" class="link" data-clear-arg="${key}" ${active.has(key) ? "" : "disabled"} aria-label="${key} · ${esc(t("ui.inherit"))}">${ICON_RESTART}</button>
      </div>`).join("") : "";
    patch(list, `<div>${rows}</div>`);
    $("#opt-none", m).hidden = !!shown || extra.length > 0;
    bindOverrides(list);
  };
  search.oninput = () => { argFilter = search.value; filter(); };
  category.onchange = () => { argGroup = category.value; search.value = argFilter = ""; filter(); };
  category.value = argGroup;
  const edit = (name: string, value: string | null) => {
    set("Extra", editOverride(values.Extra ?? "", name, value));
    render();
  };
  function bindOverrides(host: HTMLElement) {
    for (const el of host.querySelectorAll<HTMLInputElement | HTMLSelectElement>("[data-override]")) {
      if (el instanceof HTMLSelectElement) {
        const value = overrides(values.Extra).get(el.dataset.override!);
        el.value = value ?? "";
      }
      el.onchange = () => {
        if (!el.reportValidity()) return;
        edit(el.dataset.override!, el.value === "" ? null : el.value);
      };
    }
    for (const b of host.querySelectorAll<HTMLButtonElement>("[data-clear-arg]")) {
      b.onclick = () => edit(b.dataset.clearArg!, null);
    }
  }
  bindOverrides($(".opt-list", m));
  bindOverrides($(".custom-args", m));
  filter();
  const form = $<HTMLFormElement>(".custom-pair", m);
  form.onsubmit = e => {
    e.preventDefault();
    const data = new FormData(form);
    const key = switchName(String(data.get("switch")));
    if (!key || key === "VICITY_COOP" || key === "VICITY_INPUT_SCRIPT") { toast(t("ui.args.reserved"), true); return; }
    edit(key, String(data.get("value")));
    form.reset();
  };
}

/** The switches that matter on this card (in the accent colour). */
function hwSwitches(): Set<string> {
  const hw = boot.hardware;
  const s = new Set<string>();
  if (["RDNA2", "RDNA3", "RDNA4"].includes(hw.family)) ["VICITY_OWNED_SLAB", "VICITY_HEAP_FIRST_LANE", "VICITY_MESH_COUNTS"].forEach((n) => s.add(n));
  if (hw.vramGb < 12) s.add("VICITY_LOAD_RESET");
  return s;
}

async function switchesGuide() {
  if (modalOpen) return;
  await flush();
  let vals: SwitchValues = { stock: {}, active: {} };
  const read = async () => { try { vals = await call<SwitchValues>("switch_values"); } catch { /* shown as not set */ } };
  await read();
  const hw = hwSwitches();
  const shortOf = (n: string) => n.slice("VICITY_".length);
  const textOf = (r: SwitchRow) => switchText(r).replace(/\bVICITY_(?=[A-Z0-9])/g, "");
  const valOf = (env: Record<string, string>, n: string) => env[n] ?? SW_FALLBACK[n] ?? NOT_SET();
  let sel = -1;
  const rowHtml = (r: SwitchRow, i: number) => {
    const st = valOf(vals.stock, r.name);
    const ac = valOf(vals.active, r.name);
    return `<button class="swr ${hw.has(r.name) ? "hw" : ""} ${i === sel ? "on" : ""}" data-sw="${i}" role="option" aria-selected="${i === sel}">
      <b>${esc(shortOf(r.name))}</b><span class="v" title="${esc(t("ui.switches.stock"))}">${esc(st)}</span><span class="v ${ac !== st ? "diff" : ""}" title="${esc(t("ui.switches.active"))}">${esc(ac)}</span><small>${shortcuts(textOf(r))}</small></button>`;
  };
  const g = boot.hardware;
  const vram = g.vramGb ? t("ui.switches.vram", { gb: g.vramGb }) : t("ui.switches.vram_unknown");
  const gen = g.family || t("ui.switches.gen_unknown");
  const hwNote = hw.size
    ? t("ui.switches.hw_some", { gpu: g.gpu, gen, vram })
    : t("ui.switches.hw_none", { gpu: g.gpu, gen, vram });
  await modal({
    wide: true,
    icon: svg(ICON_SLIDERS),
    title: t("ui.switches.title"),
    body: `<p class="fine">${esc(t("switches.note"))}</p>
      <div class="sw-head" aria-hidden="true"><span>${esc(t("ui.switches.name"))}</span><span>${esc(t("ui.switches.stock"))}</span><span>${esc(t("ui.switches.active"))}</span></div>
      <div class="sw-list" role="listbox" aria-label="${esc(t("ui.switches.title"))}">${SWITCHES.map(rowHtml).join("")}</div>
      <div class="sw-ins"><label for="sw-val">${esc(t("ui.switches.value"))}</label><input class="text" id="sw-val" spellcheck="false" autocomplete="off"><button class="btn" data-sw-ins>${esc(t("ui.switches.insert"))}</button></div>
      <p class="fine sw-status" role="status">${esc(t("ui.switches.how"))}</p>
      <p class="fine">${esc(hwNote)}</p>`,
    buttons: [{ id: "close", label: t("ui.switches.close"), kind: "acc" }],
    onOpen: (box) => {
      const list = box.querySelector<HTMLElement>(".sw-list")!;
      const val = box.querySelector<HTMLInputElement>("#sw-val")!;
      const status = box.querySelector<HTMLElement>(".sw-status")!;
      const paint = () => { list.innerHTML = SWITCHES.map(rowHtml).join(""); };
      const choose = (i: number) => {
        sel = i;
        const r = SWITCHES[i];
        const now = valOf(vals.active, r.name);
        val.value = now !== NOT_SET() ? now : r.example;
        list.querySelectorAll<HTMLElement>(".swr").forEach((b) => { const on = +b.dataset.sw! === i; b.classList.toggle("on", on); b.setAttribute("aria-selected", String(on)); });
      };
      const insert = async () => {
        if (sel < 0) { status.textContent = t("ui.switches.pick_first"); return; }
        const r = SWITCHES[sel];
        const v = val.value.trim();
        if (v.includes(";")) { status.textContent = t("ui.switches.no_semicolon"); return; }
        set("Extra", editOverride(values.Extra ?? "", r.name, v));
        await flush();
        await read();
        paint();
        choose(sel);
        status.textContent = t("ui.switches.added", { name: shortOf(r.name), value: v });
        render();
      };
      list.addEventListener("click", (e) => { const b = (e.target as Element).closest<HTMLElement>("[data-sw]"); if (b) choose(+b.dataset.sw!); });
      list.addEventListener("dblclick", (e) => { const b = (e.target as Element).closest<HTMLElement>("[data-sw]"); if (b) { choose(+b.dataset.sw!); insert(); } });
      box.querySelector<HTMLButtonElement>("[data-sw-ins]")!.onclick = insert;
      val.onkeydown = (e) => { if (e.key === "Enter") { e.preventDefault(); insert(); } };
    },
  });
}

// -- the Controls guide --

function guideRows(c: { id: string; rows: number }) {
  return Array.from({ length: c.rows }, (_, i) => {
    const row = `controls.${c.id}.${i + 1}`;
    return [t(`${row}.key`), t(`${row}.does`)];
  });
}

async function controlsGuide() {
  if (modalOpen) return;
  // A card's texts are controls.<card>.title and controls.<card>.<row>.key / .does (guides.json has how many rows).
  const card = (c: { id: string; rows: number }) => {
    const rows = guideRows(c).map(([keys, action]) => `<dt>${binding(keys)}</dt><dd>${binding(action)}</dd>`);
    return `<div class="gcard"><h3>${esc(t(`controls.${c.id}.title`))}</h3><dl>${rows.join("")}</dl></div>`;
  };
  const [foot, veh, every, keys, hot] = guides.controls;
  await modal({
    wide: true,
    icon: svg(ICON_PAD),
    title: t("ui.controls.title"),
    body: `<p class="fine">${shortcuts(t("controls.note"))}</p>
      <div class="gcols"><div class="gcol">${card(foot)}${card(veh)}</div><div class="gcol">${card(every)}${card(keys)}${card(hot)}</div></div>${mouseLegend()}<div class="err" role="alert"></div>`,
    buttons: [{ id: "bindings", label: t("ui.controls.open_bindings"), kind: "lead" }, { id: "close", label: t("ui.controls.close"), kind: "acc" }],
    // The focus goes to Close, at the foot: the guide still opens at its top.
    onOpen: (box) => requestAnimationFrame(() => (box.scrollTop = 0)),
    onAction: async (id, box) => {
      if (id !== "bindings") return;
      try { await call("open_bindings"); modalError(box, ""); } catch (e) { modalError(box, String(e)); }
      return false;
    },
  });
}

// -- the Changelog --

/** The release notes shipped with this build (the classic launcher's stacked notes, in the picked language). */
const stacked = () => t("notes.release");
/** Versions the stacked notes cover: a newer release goes on top of them. */
const STACKED_VERSIONS = ["2026.12.09.1", "2026.12.09.2"];

/** Official Release (`Get-ReleaseDisplay`): the newest release of this build on top of the stacked notes when it is
 * newer than they are, else the stacked notes. */
function releaseText(): string {
  if (!upd || STACKED_VERSIONS.includes(upd.latest)) return stacked();
  const head = t("ui.changelog.release_head", { name: upd.name || upd.latest, version: upd.latest }) + (upd.published ? `\n${t("ui.changelog.published", { date: upd.published })}` : "");
  const body = upd.notes.trim() || t("ui.changelog.no_notes");
  return `${head}\n\n${body}\n\n------------------------------------------------------------\n\n${stacked()}`;
}

async function changelog() {
  if (modalOpen) return;
  let view: "release" | "launcher" = "release";
  const paint = (box: HTMLElement) => {
    box.querySelectorAll<HTMLButtonElement>("[data-log]").forEach((b) => b.classList.toggle("on", b.dataset.log === view));
    const thumb = box.querySelector<HTMLElement>(".seg");
    if (thumb) thumb.style.setProperty("--i", view === "release" ? "0" : "1");
    const text = box.querySelector<HTMLElement>(".logtext")!;
    text.innerHTML = shortcuts(view === "launcher" ? t("notes.launcher") : updChecking && !upd ? t("ui.changelog.loading") : releaseText());
    text.scrollTop = 0;
  };
  await modal({
    wide: true,
    icon: svg(ICON_NEWS),
    title: t("ui.changelog.title"),
    body: `<div class="logbar"><div class="seg" style="--i:0;--n:2"><span class="thumb"></span><button data-log="release" class="on">${esc(t("ui.changelog.release"))}</button><button data-log="launcher">${esc(t("ui.changelog.launcher"))}</button></div></div>
      <div class="logtext" tabindex="0"></div>`,
    buttons: [{ id: "close", label: t("ui.changelog.close"), kind: "acc" }],
    onOpen: (box) => {
      box.querySelectorAll<HTMLButtonElement>("[data-log]").forEach((b) => (b.onclick = () => { view = b.dataset.log as typeof view; paint(box); }));
      paint(box);
      // The newest release, once (offline: the notes shipped with this build).
      if (!upd && !updChecking && boot.rootOk) checkUpdates("quiet").finally(() => { if (box.isConnected) paint(box); });
    },
  });
}

// ---- PC setup ---------------------------------------------------------------------

/** A check's status in a word (read when drawn: the language can change while the window is open). */
const SETUP_WORD: Record<SetupCheck["status"], () => string> = {
  ok: () => t("ui.setup.word_ok"),
  warn: () => t("ui.setup.word_warn"),
  bad: () => t("ui.setup.word_bad"),
  info: () => t("ui.setup.word_info"),
};

function checkRow(c: SetupCheck): string {
  const dot = c.status === "ok" ? "calm" : c.status === "info" ? "info calm" : c.status === "warn" ? "warn calm" : "bad";
  const links = c.links.map((l) => `<button class="btn sm" data-setup-link="${esc(l.id)}">${ICON_OPEN}${esc(l.label)}</button>`).join("");
  const fix = c.fix ? `<button class="btn sm acc" data-setup-fix="${esc(c.id)}" ${checksBusy ? "disabled" : ""}>${c.fix.admin ? ICON_SHIELD : ICON_BOLT}${esc(c.fix.label)}</button>` : "";
  return `<div class="chk" data-k="${esc(c.id)}">
    <span class="dot ${dot}" title="${esc(SETUP_WORD[c.status]())}"></span>
    <div class="ct"><b>${esc(c.title)}</b><p>${esc(c.detail)}</p>${c.advice ? `<p class="adv">${esc(c.advice)}</p>` : ""}
      ${links || fix ? `<div class="cbtns">${fix}${links}</div>` : ""}</div>
  </div>`;
}

function setupPage(): string {
  const head = `<section class="head reveal" style="--i:0"><h1>${esc(t("ui.setup.title"))}</h1><p>${esc(t("ui.setup.sub"))}</p></section>`;
  if (!checks)
    return `${head}<section class="card reveal" style="--i:1"><div class="snote first"><span class="spinner"></span>${esc(t("ui.setup.checking"))}</div></section>`;
  const n = (st: string) => checks!.filter((c) => c.status === st).length;
  const todo = n("warn") + n("bad");
  const info = n("info");
  const counts = { ok: n("ok"), todo, info };
  // Whole sentences for each mix: what is to look at and what is for information only show when there are any.
  const summary = todo
    ? info ? tn("ui.setup.summary_todo_info", checks.length, counts) : tn("ui.setup.summary_todo", checks.length, counts)
    : info ? tn("ui.setup.summary_info", checks.length, counts) : tn("ui.setup.summary", checks.length, counts);
  return `${head}<section class="card reveal" style="--i:1">
    <div class="ch"><div><h2>${esc(todo ? tn("ui.setup.todo", todo) : t("ui.setup.all_set"))}</h2>
      <p class="desc">${esc(summary)} ${esc(t("ui.setup.summary_admin"))}</p></div>
      <button class="btn sm" data-setup-run ${checksBusy ? "disabled" : ""}>${ICON_RESTART}${esc(t("ui.setup.check_again"))}</button></div>
    <div class="chks">${checks.map(checkRow).join("")}</div>
  </section>`;
}

async function loadChecks() {
  if (checksBusy) return;
  checksBusy = true;
  if (page === "setup") render();
  try { checks = await call<SetupCheck[]>("setup_checks"); }
  catch (e) { toast(String(e), true); }
  finally {
    checksBusy = false;
    if (page === "setup" || page === "play") render();
    if (pendingCheck && page === "setup") jumpTo("hags");
    pendingCheck = false;
  }
}

async function setupLink(id: string) {
  if (id.startsWith("open:")) return openFolder(id.slice(5));
  try { await call("setup_open", { id }); } catch (e) { toast(String(e), true); }
}

/** A check's fix: what it changes, shown and confirmed first (Windows' administrator prompt comes after). */
async function setupFix(id: string) {
  const c = checks?.find((x) => x.id === id);
  if (!c?.fix || modalOpen) return;
  const f = c.fix;
  const a = await modal({
    icon: f.admin ? ICON_SHIELD : ICON_BOLT,
    title: t("ui.setup.fix_title", { label: f.label }),
    body: `<p>${esc(t("ui.setup.fix_changes", { title: c.title }))}</p><ul class="changes">${f.changes.map((l) => `<li>${esc(l)}</li>`).join("")}</ul>
      ${f.admin ? `<p class="fine">${esc(t("ui.setup.fix_admin"))}</p>` : ""}
      ${f.restart ? `<p class="fine">${esc(t("ui.setup.fix_restart"))}</p>` : ""}
      <p class="fine">${esc(t("ui.setup.fix_undo", { undo: f.undo }))}</p><div class="err" role="alert"></div>`,
    buttons: [{ id: "cancel", label: t("ui.setup.cancel") }, { id: "go", label: f.admin ? t("ui.setup.fix_go_admin") : t("ui.setup.fix_go"), kind: "acc" }],
    onAction: async (b, box) => {
      if (b !== "go") return;
      try { toast(await call<string>("setup_fix", { id })); } catch (e) { modalError(box, String(e)); return false; }
    },
  });
  if (a === "go") loadChecks();
}

// ---- updates ------------------------------------------------------------------------

async function checkUpdates(source: UpdateSource) {
  if (updStep) return;
  if (updChecking) {
    // Let a manual check take over the startup request without making another one.
    if (updChecking === "quiet" && source !== "quiet") {
      updChecking = source;
      render();
    }
    return;
  }
  updChecking = source;
  updErr = "";
  render();
  try {
    upd = await call<UpdateInfo>("update_check");
    if (updChecking === "footer") toast(updateResult(upd), false, upd.newer ? ICON_DOWN : undefined);
    if (updChecking === "quiet" && upd.newer) toast(t("ui.upd.out", { version: upd.latest }));
  } catch (e) {
    if (updChecking !== "quiet") updErr = t("ui.upd.check_failed", { error: String(e) });
    if (updChecking === "footer") toast(updErr, true);
  } finally {
    updChecking = null;
    render();
  }
}

function openRelease() {
  call("update_page").catch((e) => toast(String(e), true));
}

async function installUpdate() {
  if (!upd?.newer || updStep || modalOpen) return;
  if (!upd.checksum) { toast(t("ui.upd.no_checksum_toast"), true); return; }
  if (running || starting() || compiling) { toast(t("ui.upd.close_game"), true); return; }
  const a = await modal({
    icon: ICON_DOWN,
    title: t("ui.upd.install_title", { version: upd.latest }),
    body: `<p>${esc(t("ui.upd.install_body", { size: mb(upd.size) }))}</p>
      <p class="fine">${esc(t("ui.upd.install_fine"))}</p>`,
    buttons: [{ id: "cancel", label: t("ui.upd.not_now") }, { id: "go", label: t("ui.upd.install_go"), kind: "acc" }],
  });
  if (a !== "go" || updStep || running || starting() || compiling) return;
  await flush();
  updStep = { say: t("ui.upd.preparing"), done: 0, total: upd.size };
  render();
  try {
    // On success this launcher closes once the new one is up.
    await call<string>("update_install");
  } catch (e) {
    toast(String(e), true);
  } finally {
    updStep = null;
    kept = await call<Kept | null>("update_kept").catch(() => null);
    render();
  }
}

async function goBack() {
  if (!kept || updStep || modalOpen) return;
  const a = await modal({
    icon: ICON_BACK,
    title: kept.from ? t("ui.upd.back_title", { version: kept.from }) : t("ui.upd.back_title_previous"),
    body: `<p>${esc(t("ui.upd.back_body"))}</p>`,
    buttons: [{ id: "cancel", label: t("ui.upd.cancel") }, { id: "go", label: t("ui.upd.back"), kind: "acc" }],
  });
  if (a !== "go") return;
  await flush();
  updStep = { say: t("ui.upd.putting_back"), done: 0, total: 0 };
  render();
  try { await call("update_go_back"); } catch (e) { toast(String(e), true); } finally { updStep = null; render(); }
}

// ---- saves ------------------------------------------------------------------------

/** One story slot as the game's load menu shows it (the files' unencrypted header). */
interface Slot { slot: string; index: number; autosave: boolean; title: string; percent: number; saved: number }
interface Backup { id: string; kind: "play" | "own"; note: string; stamp: string; slots: Slot[] }
interface Saves { slots: Slot[]; backups: Backup[] }

let saves: Saves | null = null;
let savesErr = "";
/** The safe backups and what else is in their folder (`saves_safe_list`), read with the saves. */
let safe: SafeList | null = null;
let safeErr = "";
/** What a save action is doing ("" for none): the page's buttons wait meanwhile. */
let savesWork = "";
let savesGen = 0;

const ICON_SHIELD = '<svg viewBox="0 0 24 24"><path d="M12 3l8 3v6c0 4.5-3.4 8.2-8 9-4.6-.8-8-4.5-8-9V6z"/><path d="M8.5 12l2.5 2.5 4.5-5"/></svg>';
const ICON_IN = '<svg viewBox="0 0 24 24"><path d="M12 15V3M7.5 10.5L12 15l4.5-4.5"/><path d="M4 15v4a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-4"/></svg>';
const ICON_TRASH = '<svg viewBox="0 0 24 24"><path d="M4 7h16M10 11v6M14 11v6M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12M9 7V4h6v3"/></svg>';
const ICON_BACK = '<svg viewBox="0 0 24 24"><path d="M9 14L4 9l5-5"/><path d="M4 9h10.5a5.5 5.5 0 0 1 0 11H11"/></svg>';

/** The mission, without the "(Autosave) " the game puts before an autosave's (in the game's language). */
const mission = (s: Slot) => (s.autosave ? s.title.replace(/^\s*\([^)]*\)\s*/, "") : s.title).trim() || t("ui.saves.untitled");
const pctText = (p: number) => `${(Math.round(p * 100) / 100).toLocaleString(numLocale(), { maximumFractionDigits: 2 })} %`;
const slotName = (s: Slot) => (s.autosave ? t("ui.saves.autosave") : t("ui.saves.slot", { n: s.index + 1 }));
const newest = (list: Slot[]) => list.reduce<Slot | null>((a, s) => (!a || s.saved > a.saved ? s : a), null);

/** The locale for month and day names: the picked language's (English keeps its "8 Dec 2026"). */
const dateLocale = () => (languageCode() === "en" ? "en-GB" : languageCode());

/** `when` (a Date) as "just now", "12 min ago", "today, 11:43", "yesterday, 11:43" or "8 Dec 2026, 11:43". */
function ago(when: Date): string {
  const secs = (Date.now() - when.getTime()) / 1000;
  if (secs < 60 && secs > -60) return t("ui.time.just_now");
  if (secs > 0 && secs < 3600) return tn("ui.time.min_ago", Math.floor(secs / 60));
  const time = when.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
  const day = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const days = Math.round((day(new Date()) - day(when)) / 86400000);
  if (days === 0) return t("ui.time.today", { time });
  if (days === 1) return t("ui.time.yesterday", { time });
  return t("ui.time.date", { date: when.toLocaleDateString(dateLocale(), { day: "numeric", month: "short", year: "numeric" }), time });
}
const savedAt = (s: Slot) => new Date(s.saved * 1000);
/** A backup's `yyyyMMdd-HHmmss` (local time) as a date. */
const stampAt = (st: string) => new Date(+st.slice(0, 4), +st.slice(4, 6) - 1, +st.slice(6, 8), +st.slice(9, 11), +st.slice(11, 13), +st.slice(13, 15));
const fullDate = (d: Date) => d.toLocaleString(dateLocale(), { dateStyle: "full", timeStyle: "short" });

/** Saves change only with the game closed: it writes them while it runs, and Play backs them up as it starts. */
const savesLocked = () => running || starting();

/** Reads the slots and backups again (they change while the game runs, and by the buttons here). */
async function loadSaves() {
  if (!ready()) { saves = null; savesErr = ""; safe = null; safeErr = ""; return; }
  const gen = ++savesGen;
  let next: Saves | null = null;
  let err = "";
  try { next = await call<Saves>("list_saves"); } catch (e) { err = String(e); }
  let nextSafe: SafeList | null = null;
  let safeE = "";
  try { nextSafe = await call<SafeList>("saves_safe_list"); } catch (e) { safeE = String(e); }
  if (gen !== savesGen) return;
  if (JSON.stringify(next) === JSON.stringify(saves) && err === savesErr && JSON.stringify(nextSafe) === JSON.stringify(safe) && safeE === safeErr) return;
  saves = next;
  savesErr = err;
  safe = nextSafe;
  safeErr = safeE;
  if (page === "saves") render();
}

function slotRow(s: Slot, i: number): string {
  const at = savedAt(s);
  return `<div class="slot reveal" style="--i:${i}">
    <span class="tag ${s.autosave ? "auto" : ""}">${esc(slotName(s))}</span>
    <div class="si"><b title="${esc(s.title)}">${esc(mission(s))}</b><small title="${esc(fullDate(at))}">${esc(ago(at))} · ${esc(s.slot)}</small></div>
    <div class="meter"><span class="track"><i style="--p:${Math.min(100, Math.max(0, s.percent)).toFixed(2)}%"></i></span><span class="pv">${pctText(s.percent)}</span></div>
  </div>`;
}

/** An older backup (the earlier Back up now's, Restore's and Import's, or Play's): read only. It can be compared with
 *  the saves (and its slots added as new versions) or shown in its folder; the launcher never changes or deletes it. */
function backupRow(b: Backup): string {
  const at = stampAt(b.stamp);
  const top = newest(b.slots);
  const furthest = b.slots.reduce((m, s) => Math.max(m, s.percent), 0);
  const what = b.kind === "play" ? t("ui.saves.before_play") : b.note || t("ui.saves.your_backup");
  const line = b.slots.length
    ? tn("ui.saves.backup_line", b.slots.length, { mission: mission(top!), furthest: pctText(furthest) })
    : t("ui.saves.backup_empty");
  const ref = `${b.kind}:${esc(b.id)}`;
  return `<div class="bk">
    <span class="bi ${b.kind}">${b.kind === "play" ? ICON_PLAY : ICON_SHIELD}</span>
    <div class="si"><b title="${esc(`${what} ${fullDate(at)}`)}">${esc(what)} <em title="${esc(fullDate(at))}">${esc(ago(at))}</em></b><small title="${esc(line)}">${esc(line)}</small></div>
    <div class="bb">
      <button class="btn sm" data-older-cmp="${ref}" ${savesWork ? "disabled" : ""}>${esc(t("ui.savesafe.compare"))}</button>
      <button class="btn sm" data-older-open="${ref}">${ICON_OPEN}${esc(t("ui.saves.open_folder"))}</button>
    </div>
  </div>`;
}

function savesPage(): string {
  const head = `<section class="head reveal" style="--i:0"><h1>${esc(t("ui.saves.title"))}</h1><p>${esc(t("ui.saves.sub"))}</p></section>`;
  if (!ready())
    return `${head}<section class="card reveal" style="--i:1"><div class="ch"><div><h2>${esc(t("ui.saves.no_folder"))}</h2><p class="desc">${esc(t("ui.saves.no_folder_desc"))}</p></div></div>
      <div class="btns"><button class="btn acc" data-pick>${ICON_FOLDER}${esc(t("ui.saves.pick_folder"))}</button></div></section>`;
  if (!saves)
    return `${head}<section class="card reveal" style="--i:1"><div class="ch"><div><h2>${esc(savesErr ? t("ui.saves.read_failed") : t("ui.saves.reading"))}</h2>
      <p class="desc">${esc(savesErr)}</p></div></div></section>`;
  const lock = savesLocked();
  const top = newest(saves.slots);
  const furthest = saves.slots.reduce((m, s) => Math.max(m, s.percent), 0);
  const pct = top ? Math.min(100, Math.max(0, top.percent)) : 0;
  const note = savesWork
    ? `<span class="dot busy"></span>${esc(savesWork)}…`
    : lock
      ? `<span class="dot warn calm"></span>${esc(t("ui.saves.running_note"))}`
      : "";
  const overview = `<section class="card over reveal" style="--i:1">
    <div class="ov">
      <svg class="ring big" viewBox="0 0 52 52"><defs><linearGradient id="ringgrad" x1="0" y1="0" x2="1" y2="1"><stop offset="0" style="stop-color:var(--a1)"/><stop offset="1" style="stop-color:var(--a2)"/></linearGradient></defs>
        <circle class="bg" cx="26" cy="26" r="22"/><circle class="fg" cx="26" cy="26" r="22" style="stroke-dashoffset:${(138.2 * (1 - pct / 100)).toFixed(1)}"/></svg>
      <span class="rp">${top ? `${Math.floor(pct)}<small>%</small>` : "–"}</span>
      <div class="om">
        <span class="eyebrow">${esc(top ? t("ui.saves.latest") : t("ui.saves.none_yet"))}</span>
        <div class="mname">${top ? esc(mission(top)) : esc(t("ui.saves.start_story"))}</div>
        <p class="desc">${top
          ? esc(t("ui.saves.latest_line", { slot: slotName(top), when: ago(savedAt(top)), pct: pctText(top.percent) }))
          : esc(t("ui.saves.none_desc"))}</p>
      </div>
      <div class="stats">
        <div><b>${saves.slots.length}</b><span>${esc(t("ui.saves.stat_saves"))}</span></div>
        <div><b>${top ? pctText(furthest) : "–"}</b><span>${esc(t("ui.saves.stat_furthest"))}</span></div>
        <div><b>${saves.backups.length}</b><span>${esc(t("ui.saves.stat_backups"))}</span></div>
      </div>
    </div>
    <div class="btns">
      <button class="btn" data-open="saves">${ICON_OPEN}${esc(t("ui.saves.open_folder"))}</button>
      <span class="snote">${note}</span>
    </div>
    <p class="fine">${esc(t("ui.saves.retired"))}</p>
  </section>`;
  const slots = saves.slots.length
    ? `<section class="card reveal" style="--i:2"><div class="ch"><div><h2>${esc(t("ui.saves.slots"))}</h2><p class="desc">${esc(t("ui.saves.slots_desc"))}</p></div></div>
      <div class="slots">${saves.slots.map((s, i) => slotRow(s, i)).join("")}</div></section>`
    : "";
  const own = saves.backups.filter((b) => b.kind === "own");
  const play = saves.backups.filter((b) => b.kind === "play");
  const group = (title: string, text: string, list: Backup[]) =>
    list.length ? `<div class="bg-h"><b>${esc(title)}</b><span>${esc(text)}</span></div><div class="bks">${list.map(backupRow).join("")}</div>` : "";
  const backups = `<section class="card reveal" style="--i:3"><div class="ch"><div><h2>${esc(t("ui.saves.backups"))}</h2><p class="desc">${esc(t("ui.saves.backups_desc"))}</p></div></div>
    ${saves.backups.length
      ? group(t("ui.saves.your_backups"), t("ui.saves.your_backups_desc"), own) + group(t("ui.saves.before_play"), t("ui.saves.before_play_desc"), play)
      : `<p class="desc">${esc(t("ui.saves.backups_none"))}</p>`}
  </section>`;
  return `${head}${overview}${catCard(2)}${slots}${backups}${safeCard(4)}`;
}

/** Runs a save action: its buttons wait meanwhile, the page is read again after. */
async function savesDo<T>(say: string, f: () => Promise<T>): Promise<T> {
  if (savesWork) throw new Error(t("ui.saves.busy"));
  savesWork = say;
  render();
  try {
    return await f();
  } finally {
    savesWork = "";
    await loadSaves();
    render();
  }
}

/** Shows an older backup in its folder: only one that is there, reached through no link (nothing is made). */
async function openOlder(ref: string) {
  try { await call("open_folder", { which: "older", extra: ref }); } catch (e) { toast(String(e), true); }
}

// -- saves: compare and add (#142) --
// A source (a folder, a zip, another install, a safe backup, an older backup) is compared with the saves, read only.
// A slot picked from the compare is added as a new version beside the player's own, after a fresh safe backup; nothing is
// replaced or deleted, and an add can be undone while its version is still the newest. Profiles and storage are shown,
// never imported. The launcher never deletes a safe backup: the player does that in the folder.

/** How an item or a file of the source stands against the player's saves. */
type SaveState = "same" | "different" | "onlyHere" | "onlyThere";
type CompareKind = "folder" | "zip" | "install" | "backup" | "own" | "play";
/** A file of an item, sizes in bytes (null: not on that side). */
interface FileDiff { path: string; state: SaveState; here: number | null; there: number | null }
/** One side of a story slot: its newest version folder ("v7") and the slot it holds. */
interface SlotSide { slot: Slot | null; version: string }
interface SlotDiff {
  container: string; state: SaveState; here: SlotSide | null; there: SlotSide | null; files: FileDiff[];
  /** It can be added as a new version (the player may pick it). */
  add: boolean;
  /** What adding does, or why it cannot be added (in the picked language). */
  reason: string;
  newVersion: string | null;
  /** The player's versions the game removes once it reads the added one (the safe backup keeps them). */
  dropsHere: string[];
}
/** A profile container: shown, never imported. */
interface ItemDiff { name: string; state: SaveState; files: FileDiff[]; reason: string }
interface Preview {
  title: string; dest: string; source: string; kind: CompareKind; token: string;
  slots: SlotDiff[]; profiles: ItemDiff[]; storage: FileDiff[]; storageNote: string; ignored: string[]; problems: string[];
}
interface SafeBackup { id: string; path: string; files: number; bytes: number; slots: Slot[] }
/** A version Add put in: final ("check": in all the same, `message` says what to look at). */
interface Added { container: string; version: string; slot: Slot | null; backup: string; status: "added" | "check"; message: string }
/** `unknown`: folders that could not be read as a backup (never to be deleted on a guess); `unfinished`: cut short. */
interface SafeList { title: string; dest: string; area: string; backups: SafeBackup[]; unknown: string[]; unfinished: string[] }
interface AddResult { title: string; dest: string; added: Added[]; refused: { container: string; reason: string }[]; backup: string }

function stateBadge(s: SaveState): string {
  const [cls, text] = s === "same" ? ["dim", t("ui.savesafe.state_same")]
    : s === "different" ? ["bad", t("ui.savesafe.state_different")]
      : s === "onlyHere" ? ["dim", t("ui.savesafe.state_only_here")]
        : ["ok", t("ui.savesafe.state_only_there")];
  return `<span class="bbadge ${cls}">${esc(text)}</span>`;
}

/** The slot a compared container holds (the source's, else the player's). */
const slotOf = (d: SlotDiff) => d.there?.slot ?? d.here?.slot ?? null;
/** "Slot 3 · Night Shift", or the container's name without a readable slot. */
const slotLabel = (slot: Slot | null, container: string) => (slot ? `${slotName(slot)} · ${mission(slot)}` : container);
const sideSize = (b: number | null) => (b === null ? "–" : size(b));

function fileList(files: FileDiff[]): string {
  if (!files.length) return "";
  return `<details class="sfiles"><summary>${esc(tn("ui.savesafe.files", files.length))}</summary><ul>${files.map((f) =>
    `<li><code>${esc(f.path)}</code>${stateBadge(f.state)}<span>${esc(t("ui.savesafe.sizes", { here: sideSize(f.here), there: sideSize(f.there) }))}</span></li>`).join("")}</ul></details>`;
}

function slotDiffRow(d: SlotDiff): string {
  const s = slotOf(d);
  const vers = [
    d.here ? t("ui.savesafe.ver_here", { version: d.here.version }) : "",
    d.there ? t("ui.savesafe.ver_there", { version: d.there.version }) : "",
    s ? pctText(s.percent) : "",
    d.container,
  ].filter(Boolean).join(" · ");
  const pick = d.add
    ? `<label class="check"><input type="checkbox" data-add="${esc(d.container)}"><i></i><span>${esc(d.newVersion ? t("ui.savesafe.add_as", { version: d.newVersion }) : t("ui.savesafe.add_slot"))}</span></label>`
    : "";
  const drop = d.add && d.dropsHere.length
    ? `<p class="sd-drop" hidden>${esc(t("ui.savesafe.drops", { versions: d.dropsHere.join(", ") }))}</p>`
    : "";
  return `<div class="sd">
    <div class="sd-h"><span class="tag ${s?.autosave ? "auto" : ""}">${esc(s ? slotName(s) : "–")}</span>
      <div class="si"><b title="${esc(s?.title ?? d.container)}">${esc(s ? mission(s) : d.container)}</b><small title="${esc(vers)}">${esc(vers)}</small></div>
      ${stateBadge(d.state)}</div>
    <p class="sd-why">${esc(d.reason)}</p>${pick}${drop}${fileList(d.files)}
  </div>`;
}

function itemRow(i: ItemDiff): string {
  return `<div class="sd"><div class="sd-h"><div class="si"><b title="${esc(i.name)}">${esc(i.name)}</b></div>${stateBadge(i.state)}</div>
    <p class="sd-why">${esc(i.reason)}</p>${fileList(i.files)}</div>`;
}

/** The Saves page's Compare and add card. */
function safeCard(i: number): string {
  const lock = savesLocked();
  const busy = !!savesWork;
  const s = safe;
  const backupRow = (b: SafeBackup) => {
    const top = newest(b.slots);
    const furthest = b.slots.reduce((m, x) => Math.max(m, x.percent), 0);
    const line = [
      top ? tn("ui.saves.backup_line", b.slots.length, { mission: mission(top), furthest: pctText(furthest) }) : "",
      tn("ui.savesafe.backup_files", b.files, { size: size(b.bytes) }),
    ].filter(Boolean).join(" · ");
    // A backup named by its time (<title>-yyyyMMdd-HHmmss) says when, as the other backups do.
    const st = /-(\d{8}-\d{6})/.exec(b.id)?.[1];
    const when = st ? ago(stampAt(st)) : "";
    return `<div class="bk">
      <span class="bi own">${ICON_SHIELD}</span>
      <div class="si"><b title="${esc(b.path)}">${esc(t("ui.savesafe.backup_name", { id: b.id }))}${when ? ` <em>${esc(when)}</em>` : ""}</b><small title="${esc(line)}">${esc(line)}</small></div>
      <div class="bb"><button class="btn sm" data-safe-cmp="${esc(b.id)}" ${busy ? "disabled" : ""}>${esc(t("ui.savesafe.compare"))}</button></div>
    </div>`;
  };
  const backups = s?.backups.length
    ? `<div class="bks">${s.backups.map(backupRow).join("")}</div>`
    : `<p class="desc">${esc(t("ui.savesafe.backups_none"))}</p>`;
  const named = (key: "ui.savesafe.unknown" | "ui.savesafe.unfinished", names: string[] | undefined) => names?.length
    ? `<div class="safe-left"><p class="bproblem">${esc(tn(key, names.length))}</p>
        <ul>${names.map((l) => `<li><code>${esc(l)}</code></li>`).join("")}</ul></div>`
    : "";
  const where = s ? `<p class="fine">${th("ui.savesafe.dest", { title: `<b>${esc(s.title)}</b>`, dest: `<code class="path">${esc(s.dest)}</code>` })}</p>` : "";
  return `<section class="card safe reveal" style="--i:${i}"><div class="ch"><div><h2>${esc(t("ui.savesafe.title"))}</h2><p class="desc">${esc(t("ui.savesafe.desc"))}</p></div></div>
    <div class="btns">
      <button class="btn" data-safe="folder" ${busy ? "disabled" : ""}>${ICON_FOLDER}${esc(t("ui.savesafe.compare_folder"))}</button>
      <button class="btn" data-safe="zip" ${busy ? "disabled" : ""}>${ICON_IN}${esc(t("ui.savesafe.compare_zip"))}</button>
      <button class="btn" data-safe="install" ${busy ? "disabled" : ""}>${ICON_IN}${esc(t("ui.savesafe.compare_install"))}</button>
      <button class="btn" data-safe="backup" ${lock || busy ? "disabled" : ""}>${ICON_SHIELD}${esc(t("ui.savesafe.back_up"))}</button>
      <button class="btn" data-open="save-backups">${ICON_OPEN}${esc(t("ui.savesafe.open_backups"))}</button>
    </div>
    ${safeErr ? `<p class="bproblem">${esc(t("ui.savesafe.read_failed", { error: safeErr }))}</p>` : ""}
    <div class="bg-h safe-h"><b>${esc(t("ui.savesafe.backups"))}</b><span>${esc(t("ui.savesafe.backups_desc"))}</span></div>
    ${where}${backups}${named("ui.savesafe.unknown", s?.unknown)}${named("ui.savesafe.unfinished", s?.unfinished)}
  </section>`;
}

async function safeAct(a: string) {
  if (savesWork || modalOpen) return;
  if (a === "folder" || a === "zip" || a === "install") await safeCompare(a);
  else if (a === "backup") await safeBackupNow();
}

/** "Back up now (safe)": a new verified copy of the saves and storage, kept until the player deletes it. Of the
 *  title and folder the card shows (the backend refuses another). */
async function safeBackupNow() {
  if (savesWork || modalOpen || savesLocked()) return;
  const s = safe;
  if (!s) { toast(t("ui.savesafe.read_failed", { error: safeErr }), true); return; }
  await savesDo(t("ui.savesafe.backing_up"), () => call<SafeBackup>("saves_safe_backup", { title: s.title, dest: s.dest }))
    .then((b) => toast(t("ui.savesafe.backed_up", { id: b.id })), (e) => toast(String(e), true));
}

/** Compares `path` (asked for when not given) with the player's saves, then offers to add the slots picked. */
async function safeCompare(kind: CompareKind, given?: string) {
  if (savesWork || modalOpen) return;
  let path = given;
  if (!path) {
    const picked = demo
      ? (kind === "zip" ? "C:\\Users\\you\\Downloads\\saves.zip" : "D:\\Games\\vicity-old") // i18n-ignore: the preview's made-up pick
      : await openDialog(kind === "zip"
        ? { title: t("ui.saves.pick_zip"), filters: [{ name: t("ui.saves.zip_filter"), extensions: ["zip"] }] }
        : { directory: true, title: kind === "install" ? t("ui.other.pick_title") : t("ui.saves.pick_dir") });
    if (typeof picked !== "string") return;
    path = picked;
  }
  const from = path;
  let p: Preview;
  try {
    p = await savesDo(t("ui.savesafe.comparing"), () => call<Preview>("saves_compare", { kind, path: from }));
  } catch (e) { toast(String(e), true); return; }
  // The slots picked, kept when the player goes back from the question to the compare.
  const chosen = new Set<string>();
  for (;;) {
    if (await previewModal(p, chosen) !== "add" || !chosen.size) return;
    if (await confirmAdd(p, kind, from, p.slots.filter((d) => d.add && chosen.has(d.container))) !== "back") return;
  }
}

/** The compare: where it would go, what is different, the slots that can be added (none picked at first). */
function previewModal(p: Preview, chosen: Set<string>): Promise<string | null> {
  const problems = p.problems.length
    ? `<div class="warnbox safe-problems" role="alert"><b>${esc(t("ui.savesafe.problems"))}</b><ul>${p.problems.map((x) => `<li>${esc(x)}</li>`).join("")}</ul></div>`
    : "";
  const slots = p.slots.length ? `<div class="sds">${p.slots.map(slotDiffRow).join("")}</div>` : `<p class="fine">${esc(t("ui.savesafe.slots_none"))}</p>`;
  const profiles = p.profiles.length
    ? `<h3 class="sp-h">${esc(t("ui.savesafe.profiles"))}</h3><p class="fine">${esc(t("ui.savesafe.profiles_desc"))}</p><div class="sds">${p.profiles.map(itemRow).join("")}</div>`
    : "";
  const storage = p.storage.length || p.storageNote
    ? `<h3 class="sp-h">${esc(t("ui.savesafe.storage"))}</h3><p class="fine">${esc(p.storageNote || t("ui.savesafe.storage_desc"))}</p>${fileList(p.storage)}`
    : "";
  const ignored = p.ignored.length
    ? `<details class="sfiles"><summary>${esc(tn("ui.savesafe.ignored", p.ignored.length))}</summary><ul>${p.ignored.map((x) => `<li><code>${esc(x)}</code></li>`).join("")}</ul></details>`
    : "";
  return modal({
    icon: ICON_IN,
    wide: true,
    title: t("ui.savesafe.preview_title"),
    body: `<p>${th("ui.savesafe.dest", { title: `<b>${esc(p.title)}</b>`, dest: `<code class="path">${esc(p.dest)}</code>` })}</p>
      <p>${th("ui.savesafe.source", { source: `<code class="path">${esc(p.source)}</code>` })}</p>
      ${problems}<h3 class="sp-h">${esc(t("ui.savesafe.slots"))}</h3>${slots}${profiles}${storage}${ignored}
      <p class="fine">${esc(t("ui.savesafe.preview_fine"))}</p><div class="err" role="alert"></div>`,
    buttons: [{ id: "close", label: t("ui.savesafe.close") }, { id: "add", label: t("ui.savesafe.add_selected"), kind: "acc" }],
    onOpen: (box) => {
      const go = box.querySelector<HTMLButtonElement>('[data-m="add"]')!;
      const boxes = [...box.querySelectorAll<HTMLInputElement>("input[data-add]")];
      const sync = () => {
        chosen.clear();
        for (const c of boxes) {
          if (c.checked) chosen.add(c.dataset.add!);
          c.closest(".sd")?.querySelector<HTMLElement>(".sd-drop")?.toggleAttribute("hidden", !c.checked);
        }
        go.disabled = !chosen.size;
      };
      for (const c of boxes) { c.checked = chosen.has(c.dataset.add!); c.onchange = sync; }
      sync();
    },
    onAction: (id, box) => {
      if (id !== "add") return;
      if (!chosen.size) return false;
      if (savesLocked()) { modalError(box, t("ui.savesafe.running")); return false; }
    },
  });
}

/** The question before an add (it names where, what, and what the game drops), then the safe backup and the add.
 *  "back" returns to the compare. */
async function confirmAdd(p: Preview, kind: CompareKind, path: string, picked: SlotDiff[]): Promise<"back" | "done"> {
  const drops = picked.filter((d) => d.dropsHere.length).map((d) =>
    `<li>${esc(t("ui.savesafe.drops_slot", { slot: slotLabel(slotOf(d), d.container), versions: d.dropsHere.join(", ") }))}</li>`).join("");
  const out: { result?: AddResult; failed?: string; backup?: string } = {};
  const r = await modal({
    icon: ICON_SHIELD,
    title: t("ui.savesafe.confirm_title"),
    body: `<p>${th("ui.savesafe.confirm_body", { title: `<b>${esc(p.title)}</b>`, dest: `<code class="path">${esc(p.dest)}</code>` })}</p>
      <ul class="changes">${picked.map((d) => `<li>${esc(d.newVersion
        ? t("ui.savesafe.confirm_slot", { slot: slotLabel(slotOf(d), d.container), version: d.newVersion })
        : slotLabel(slotOf(d), d.container))}</li>`).join("")}</ul>
      ${drops ? `<div class="warnbox"><b>${esc(t("ui.savesafe.drops_title"))}</b><ul>${drops}</ul></div>` : ""}
      <p class="fine">${esc(t("ui.savesafe.confirm_fine"))}</p><div class="err" role="alert"></div>`,
    buttons: [{ id: "back", label: t("ui.savesafe.back") }, { id: "add", label: t("ui.savesafe.confirm_add"), kind: "acc" }],
    onAction: async (id, box) => {
      if (id !== "add") return;
      if (savesLocked()) { modalError(box, t("ui.savesafe.running")); return false; }
      modalError(box, "");
      try {
        out.result = await savesDo(t("ui.savesafe.adding"), async () => {
          // The title and folder this question named, both times: the backend refuses any other.
          const b = await call<SafeBackup>("saves_safe_backup", { title: p.title, dest: p.dest });
          out.backup = b.id;
          return call<AddResult>("saves_add", {
            title: p.title, dest: p.dest, kind, path, slots: picked.map((d) => d.container), token: p.token, backup: b.id,
          });
        });
      } catch (e) {
        // Without its safe backup nothing was added: the question stays, with why.
        if (!out.backup) { modalError(box, t("ui.savesafe.backup_failed", { error: String(e) })); return false; }
        out.failed = String(e);
      }
    },
  });
  if (r === "back") return "back";
  if (r !== "add") return "done";
  if (out.failed !== undefined) {
    const again = await modal({
      icon: ICON_IN,
      title: t("ui.savesafe.add_failed_title"),
      body: `<p>${esc(out.failed)}</p><p class="fine">${esc(t("ui.savesafe.add_failed_fine", { id: out.backup ?? "" }))}</p>`,
      buttons: [{ id: "close", label: t("ui.savesafe.close") }, { id: "again", label: t("ui.savesafe.compare_again"), kind: "acc" }],
    });
    if (again === "again") await safeCompare(kind, path);
    return "done";
  }
  if (out.result) await addResultModal(out.result);
  return "done";
}

/** What an add did: the versions added (final; one that looked different after it says what to check) and the slots
 *  it refused, with why. */
async function addResultModal(res: AddResult) {
  const row = (a: Added) => `<li><b>${esc(slotLabel(a.slot, a.container))}</b>: ${esc(a.message)}</li>`;
  const fine = res.added.filter((a) => a.status === "added");
  const check = res.added.filter((a) => a.status !== "added");
  const added = (fine.length
    ? `<p>${esc(tn("ui.savesafe.result_added", fine.length))}</p><ul class="changes">${fine.map(row).join("")}</ul>`
    : "")
    + (check.length ? `<div class="warnbox" role="alert"><b>${esc(tn("ui.savesafe.result_check", check.length))}</b><ul>${check.map(row).join("")}</ul></div>` : "");
  const refused = res.refused.length
    ? `<div class="warnbox"><b>${esc(tn("ui.savesafe.result_refused", res.refused.length))}</b><ul>${res.refused.map((x) =>
      `<li><b>${esc(x.container)}</b>: ${esc(x.reason)}</li>`).join("")}</ul></div>`
    : "";
  await modal({
    icon: ICON_SHIELD,
    title: res.added.length ? t("ui.savesafe.result_title") : t("ui.savesafe.result_none_title"),
    body: `${added}${refused}<p class="fine">${esc(t("ui.savesafe.result_backup", { id: res.backup }))}</p>`,
    buttons: [{ id: "close", label: t("ui.savesafe.close"), kind: "acc" }],
  });
}

// ---- mods -------------------------------------------------------------------------

/** A .dll or .asi the engine loads as it starts (see src-tauri/src/mods.rs). */
interface Mod {
  place: string; folder: string; name: string; enabled: boolean; size: number; modified: number;
  version: string; product: string; description: string; sha256: string; companions: string[];
  managed: string | null; shadowed: string | null;
}
interface ModFolder { place: string; label: string; path: string }
interface ModList { recovered?: string[]; bytes?: number; mods: Mod[]; folders: ModFolder[] }
interface AddItem { name: string; folder: boolean; size: number; files: number; isMod: boolean; sha256: string; version: string; product: string }
interface AddPlan { paths: string[]; token: string; source: string; items: AddItem[]; conflictsOn: string[]; conflictsOff: string[] }

let modList: ModList | null = null;
let modsErr = "";
/** What a mod action is doing ("" for none): the page's buttons wait meanwhile. */
let modsWork = "";
let modsGen = 0;
/** Files are being dragged over the window (the Mods page shows where to drop them). */
let dragging = false;

const ICON_MOD = '<svg viewBox="0 0 24 24"><path d="M10 3h4v3a2 2 0 1 0 4 0V3h3v7h-3a2 2 0 1 0 0 4h3v7h-7v-3a2 2 0 1 0-4 0v3H3v-7h3a2 2 0 1 0 0-4H3V3z"/></svg>';
const ICON_PLUS = '<svg viewBox="0 0 24 24"><path d="M12 5v14M5 12h14"/></svg>';
const ICON_LOCK = '<svg viewBox="0 0 24 24"><rect x="5" y="11" width="14" height="10" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/></svg>';

/** Mods change only with the game closed (it loads them as it starts), and not while Play, a compile or an update runs. */
const modsLocked = () => running || starting() || !!compiling || !!updStep;
const size = (b: number) => (b >= 1e6 ? `${(b / 1e6).toFixed(1)} MB` : b >= 1e3 ? `${Math.round(b / 1e3)} KB` : tn("ui.mods.size_bytes", b));
const modKey = (m: Mod) => `${m.place}:${m.enabled ? 1 : 0}:${m.name}`;

/** Reads the mods folders again. */
async function loadMods() {
  if (!boot.rootOk) return;
  // Discover reads the install again too, at once and not after the list: what it showed may have changed.
  inventory.invalidate();
  if (page === "mods" && discover) void readInstalled();
  const gen = ++modsGen;
  let next: ModList | null = null;
  let err = "";
  try { next = await call<ModList>("mods_list"); } catch (e) { err = String(e); }
  const pending = !!err && !demo && await call<boolean>("recovery_pending").catch(() => false);
  if (gen !== modsGen) return;
  boot.recoveryPending = pending;
  modList = next;
  modsErr = err;
  if (page === "mods") render();
}

function modRow(m: Mod): string {
  const lock = modsLocked() || !!modsWork;
  const when = new Date(m.modified * 1000);
  const meta = [m.product, size(m.size), m.modified ? when.toLocaleDateString(dateLocale(), { day: "numeric", month: "short", year: "numeric" }) : "", m.place !== "install" || !m.enabled ? m.folder : ""].filter(Boolean).join(" · ");
  const notes = [
    m.managed ? `<p class="mnote">${ICON_LOCK}${esc(m.managed)}</p>` : "",
    m.shadowed ? `<p class="mnote warn">${esc(m.shadowed)}</p>` : "",
    m.companions.length ? `<p class="mnote">${esc(t("ui.mods.companions", { files: m.companions.join(", ") }))}</p>` : "",
  ].join("");
  const state = m.managed
    ? `<span class="mtag">${esc(t("ui.mods.managed"))}</span>`
    : `<button class="sw ${m.enabled ? "on" : ""}" role="switch" aria-checked="${m.enabled}" aria-label="${esc(m.enabled ? t("ui.mods.turn_off_name", { name: m.name }) : t("ui.mods.turn_on_name", { name: m.name }))}" title="${esc(m.enabled ? t("ui.mods.sw_on_title") : t("ui.mods.sw_off_title"))}" data-mod-sw="${esc(modKey(m))}" ${lock ? "disabled" : ""}><i></i></button>
       <button class="btn sm icon" data-mod-rm="${esc(modKey(m))}" title="${esc(t("ui.mods.remove_title"))}" aria-label="${esc(t("ui.mods.remove_name", { name: m.name }))}" ${lock ? "disabled" : ""}>${ICON_TRASH}</button>`;
  return `<div class="mod ${m.enabled ? "" : "off"}" data-k="${esc(modKey(m))}">
    <span class="bi ${m.enabled && !m.shadowed ? "own" : ""}">${ICON_MOD}</span>
    <div class="si">
      <b title="${esc(m.description || m.name)}">${esc(m.name)}${m.version ? ` <em>${esc(m.version)}</em>` : ""}</b>
      <small title="${esc(meta)}">${esc(meta)}</small>
      <code class="hash" title="SHA-256">${m.sha256 ? `SHA-256 ${esc(m.sha256)}` : esc(t("ui.mods.sha_unread"))}</code>
      ${notes}
    </div>
    <div class="bb">${state}</div>
  </div>`;
}

// The bundled list is usable offline. Only release tags can change over the network.
// File presence is deliberately separate from support for this build or loader.
let discover = false;
let modQuery = "";
let modKind = "all";
/** The last refresh of the release tags (null: not asked yet). */
let releaseData: Releases | null = null;
let releasesBusy = false;
/** Each card's copy in the install, read again after every change to the mods (see `Inventory`). */
const inventory = new Inventory();
const compat = compatData as Compat;
/** What a test record must match. The page knows no game build or loader revision yet: no record matches. */
const testEnv = (): TestEnv => ({ vicity: boot.version ?? "", game: "", loaderRev: "", platform: "windows" });
const categories = ["all", "native", "plugins", "scripts"] as const;
function categoryName(kind: string) {
  switch (kind) {
    case "native": return t("ui.discover.native");
    case "plugins": return t("ui.discover.plugins");
    case "scripts": return t("ui.discover.scripts");
    default: return t("ui.discover.all");
  }
}

async function checkReleases() {
  if (releasesBusy) return;
  releasesBusy = true;
  // A refresh reads the install again as well.
  inventory.invalidate();
  render();
  try {
    releaseData = await call<Releases>("mods_versions");
  } catch {
    releaseData = { answered: false, checked: Math.floor(Date.now() / 1000), versions: {} };
  }
  releasesBusy = false;
  if (page === "mods" && discover) render();
}

/** Reads where each card's file is in the install, unless a read since the last change is done or running. */
async function readInstalled() {
  if (!boot.rootOk || !inventory.needsRead()) return;
  const kept = await inventory.read(() => call<Record<string, Installed>>("mods_installed"));
  if (kept && page === "mods" && discover) render();
  // A read dropped as stale: the next draw starts the newer one if none runs.
  if (!kept && page === "mods" && discover && inventory.needsRead()) render();
}

const timeText = (secs: number) => new Date(secs * 1000).toLocaleTimeString(dateLocale(), { hour: "2-digit", minute: "2-digit" });

/** A card's four facts: bundled, upstream (with where and when), installed, tested here. */
function cardStatus(item: (typeof catalog)[number]): string {
  const up = upstreamOf(item.id, releaseData, compat);
  const inst = inventory.data?.[item.id];
  const failed = inventory.failed;
  const state = installState(inst, up);
  const upText = !up ? t("ui.discover.unknown")
    : up.source === "portwatch" ? t("ui.discover.up_portwatch", { version: up.version, time: timeText(up.checked) })
      : t("ui.discover.up_noted", { version: up.version, date: up.noted });
  const where = inst?.folder ?? "";
  // Not read yet, the read failed, or a folder could not be read: nothing is said of the installed copy, nor of a
  // test of it (never "Not found").
  const args = { version: inst?.version ?? "", folder: where, error: inst?.error ?? "" };
  const instText = t(installKey(state, failed), args);
  const rec = testedWith(item.id, testVersion(inst, up), testEnv(), item.loader, compat.tested);
  const testText = t(testKey(state, failed, rec), rec ? { vicity: rec.vicity, date: rec.date, version: rec.version } : args);
  const fact = (k: string, v: string) => `<div><dt>${esc(k)}</dt><dd title="${esc(v)}">${esc(v)}</dd></div>`;
  return `<dl class="mod-facts">${fact(t("ui.discover.bundled"), item.version)}${fact(t("ui.discover.upstream"), upText)}${fact(t("ui.discover.installed"), instText)}${fact(t("ui.discover.tested"), testText)}</dl>`;
}

/** Candidates waiting for a test: links and what to check. Nothing here is installed or turned on. */
function queueSection(): string {
  const policy = (p: string) => p === "opt-in" ? t("ui.compat.policy.opt_in") : p === "manual" ? t("ui.compat.policy.manual") : t("ui.compat.policy.guide");
  const check = (c: string) => {
    switch (c) {
      case "build": return t("ui.compat.check.build");
      case "settings": return t("ui.compat.check.settings");
      case "visual": return t("ui.compat.check.visual");
      case "vise09": return t("ui.compat.check.vise09");
      case "input": return t("ui.compat.check.input");
      case "loader_asi": return t("ui.compat.check.loader_asi");
      case "conflict_fp": return t("ui.compat.check.conflict_fp");
      case "config": return t("ui.compat.check.config");
      case "audio": return t("ui.compat.check.audio");
      case "no_installer": return t("ui.compat.check.no_installer");
      default: return t("ui.compat.check.backup_saves");
    }
  };
  const rows = compat.queue.map((q) => {
    const rec = testedWith(q.id, q.version, testEnv(), q.loader, compat.tested);
    return `<article><div class="mod-kind">${esc(policy(q.policy))}<span>${esc(rec ? (rec.result === "works" ? t("ui.discover.tested_works", { vicity: rec.vicity, date: rec.date, version: rec.version }) : t("ui.discover.tested_fails", { vicity: rec.vicity, date: rec.date, version: rec.version })) : t("ui.discover.not_tested"))}</span></div>
      <h3>${esc(q.name)}</h3><div class="mod-by">${esc(q.repo.split("/")[0])} <span>${esc(q.version)}</span></div>
      <ul class="mod-checks">${q.checks.map((c) => `<li>${esc(check(c))}</li>`).join("")}</ul>
      <button class="btn sm" data-setup-link="queue:${esc(q.id)}">${esc(t("ui.discover.source"))}${ICON_OPEN}</button></article>`;
  }).join("");
  return `<div class="mod-queue"><h2>${esc(t("ui.compat.title"))}</h2><p class="desc">${esc(t("ui.compat.desc", { date: compat.noted }))}</p>
    <div class="mod-grid">${rows}</div></div>`;
}

function discoverPage(): string {
  const vise = findSetting("ModMenu");
  if (inventory.needsRead()) void readInstalled();
  const items = catalog.map((item, index) => {
    const native = item.loader === "native";
    const loader = native ? categoryName(item.loader) : `VISE · ${categoryName(item.loader)}`;
    const extra = item.requires ? t("ui.discover.needs", { loader: item.requires }) : "";
    const match = !!inventory.data?.[item.id]?.found;
    return `<article data-catalog="${index}">
      <div class="mod-kind">${esc(loader)}${match ? `<span>${esc(t("ui.discover.match"))}</span>` : ""}</div>
      <h3>${esc(item.name)}</h3>
      <div class="mod-by">${esc(item.repo.split("/")[0])}</div>
      <div class="mod-file">${esc(item.file)}${extra ? ` · ${esc(extra)}` : ""}</div>
      ${cardStatus(item)}
      <button class="btn sm" data-setup-link="mod:${esc(item.id)}">${esc(t("ui.discover.source"))}${ICON_OPEN}</button>
    </article>`;
  }).join("");
  const controls = categories.map((kind) =>
    `<button data-kind="${kind}" aria-pressed="${kind === modKind}">${esc(categoryName(kind))}</button>`).join("");
  const answered = releaseData ? Object.keys(releaseData.versions).length : 0;
  const status = releasesBusy ? t("ui.discover.updating") : {
    none: t("ui.discover.not_checked"),
    offline: t("ui.discover.unavailable"),
    partial: t("ui.discover.partial", { n: answered, total: catalog.length, time: timeText(releaseData?.checked ?? 0) }),
    full: t("ui.discover.current_at", { time: timeText(releaseData?.checked ?? 0) }),
  }[refreshState(releaseData, catalog.length)];
  return `<section class="card catalog reveal" data-k="catalog" style="--i:1">
    <div class="ch"><p class="desc">${esc(t("ui.discover.description"))}</p>
      <button class="btn sm" data-setup-link="portwatch">${esc(t("ui.discover.portwatch"))}${ICON_OPEN}</button></div>
    <div class="mod-toolbar">
      <div class="mod-search">${ICON_SEARCH}
        <input type="search" maxlength="96" spellcheck="false" aria-label="${esc(t("ui.discover.search"))}" placeholder="${esc(t("ui.discover.search"))}" value="${esc(modQuery)}">
        <button data-clear aria-label="${esc(t("ui.discover.clear"))}">×</button></div>
      <div class="mod-filters">${controls}</div><span class="mod-count" role="status"></span>
    </div>
    <div class="mod-hints">
      <div data-native-hint><p>${esc(t("ui.discover.native_hint"))}</p></div>
      <div data-vise-hint><p>${esc(t("ui.discover.vise_hint"))}</p>
        <div>${["scripts", "plugins"].map(folder => `<button class="btn sm" data-open="${folder}">${ICON_OPEN}${esc(t("ui.discover.open", { folder: "bin\\" + folder }))}</button>`).join("")}</div></div>
    </div>
    ${vise ? `<div class="rows" data-vise-toggle>${row(vise)}</div>` : ""}
    <div class="mod-releases"><button class="btn sm" data-refresh-tags ${releasesBusy ? "disabled" : ""}>${ICON_RESTART}${esc(t("ui.discover.refresh"))}</button>
      <span role="status">${esc(status)}</span></div>
    <div class="mod-grid">${items}</div><p class="mod-empty" hidden>${esc(t("ui.discover.empty"))}</p>
    ${queueSection()}
  </section>`;
}

function bindCatalog(host: HTMLElement) {
  host.querySelectorAll<HTMLButtonElement>("[data-library]").forEach(b => b.onclick = () => {
    discover = b.dataset.library === "discover";
    // Each visit of Discover reads the install again.
    if (discover) inventory.invalidate();
    render();
  });
  const root = host.querySelector<HTMLElement>(".catalog");
  if (!root) return;
  const input = root.querySelector<HTMLInputElement>("input[type=search]")!;
  const clear = root.querySelector<HTMLButtonElement>("[data-clear]")!;
  const filters = root.querySelectorAll<HTMLButtonElement>("[data-kind]");
  function filter() {
    const words = modQuery.toLowerCase().trim().split(/\s+/);
    let shown = 0;
    root!.querySelectorAll<HTMLElement>("[data-catalog]").forEach(card => {
      const item = catalog[Number(card.dataset.catalog)];
      const search = [item.id, item.name, item.repo, item.loader, item.file, item.requires,
        item.loader === "native" ? "" : "VISE", categoryName(item.loader)].join(" ").toLowerCase();
      card.hidden = (modKind !== "all" && item.loader !== modKind) || words.some(word => !search.includes(word));
      if (!card.hidden) shown++;
    });
    filters.forEach(b => b.setAttribute("aria-pressed", String(b.dataset.kind === modKind)));
    clear.hidden = !modQuery;
    root!.querySelector<HTMLElement>(".mod-count")!.textContent = t("ui.discover.count", { n: shown, total: catalog.length });
    root!.querySelector<HTMLElement>(".mod-empty")!.hidden = shown > 0;
    root!.querySelector<HTMLElement>("[data-native-hint]")!.hidden = modKind !== "all" && modKind !== "native";
    root!.querySelectorAll<HTMLElement>("[data-vise-hint], [data-vise-toggle]").forEach(hint => hint.hidden = modKind === "native");
  }
  input.oninput = () => { modQuery = input.value; filter(); };
  clear.onclick = () => { input.value = modQuery = ""; filter(); input.focus(); };
  filters.forEach(b => b.onclick = () => { modKind = b.dataset.kind!; filter(); });
  root.querySelector<HTMLButtonElement>("[data-refresh-tags]")!.onclick = checkReleases;
  filter();
}

function modsPage(): string {
  const head = `<section class="head reveal mod-tabs" style="--i:0"><div><h1>${esc(t("ui.mods.title"))}</h1>
    ${!discover ? `<p>${esc(t("ui.mods.lead"))}</p>` : ""}</div>
    ${boot.rootOk ? `<div class="mod-filters">
      <button data-library="installed" aria-pressed="${!discover}">${esc(t("ui.mods.installed"))}</button>
      <button data-library="discover" aria-pressed="${discover}">${esc(t("ui.discover.title"))}</button>
    </div>` : ""}</section>`;
  if (!boot.rootOk) return `${head}<section class="card reveal" style="--i:1"><div class="ch"><div>${boot.recoveryPending ? `<button class="btn" data-mods="recover">${esc(t("txn.conflict"))}</button>` : ""}<h2>${esc(t("ui.mods.no_install"))}</h2><p class="desc">${esc(boot.rootProblem ?? "")}</p></div></div></section>`;
  if (discover) return head + discoverPage();
  const s = findSetting("Mods");
  const lock = modsLocked();
  const all = modList?.mods ?? [];
  const on = all.filter((m) => m.enabled && !m.shadowed).length;
  const master = values.Mods === "Off"
    ? `<span class="dot warn calm"></span>${esc(t("ui.mods.master_off"))}`
    : `<span class="dot calm"></span>${esc(on ? tn("ui.mods.loading", on) : t("ui.mods.none_on"))}`;
  const note = modsWork
    ? `<span class="dot busy"></span>${esc(modsWork)}…`
    : lock
      ? `<span class="dot warn calm"></span>${esc(running ? t("ui.mods.wait_running") : t("ui.mods.wait_busy"))}`
      : "";
  const top = `<section class="card reveal ${dragging && !lock ? "drop" : ""}" style="--i:1">
    <div class="ch"><div><h2>${esc(t("ui.mods.folder"))}</h2><p class="desc">${th("ui.mods.folder_desc", { folder: "<b>mods\\disabled</b>" })}</p></div></div>
    <div class="rows">${s ? row(s) : ""}</div>
    <div class="snote first mline">${master}</div>
    <div class="btns">
      <button class="btn acc" data-mods="add" ${lock || modsWork ? "disabled" : ""}>${ICON_PLUS}${esc(t("ui.mods.add"))}</button>
      <button class="btn" data-mods="clean" ${lock || modsWork || !modList?.bytes ? "disabled" : ""}>${esc(t("txn.clean"))} · ${size(modList?.bytes ?? 0)}</button>
      <button class="btn" data-open="mods">${ICON_OPEN}${esc(t("ui.mods.open_folder"))}</button>
      <span class="snote">${note || esc(t("ui.mods.drop_hint"))}</span>
    </div>
    <p class="snote">${esc(t("txn.budget", { limit: ((boot.backupBudget ?? 10 * 2**30) / 2**30).toLocaleString(undefined, { maximumFractionDigits: 6 }) }))}</p>
    ${modList?.recovered?.length ? `<p class="snote">${esc(t("vise.restore"))}</p><ul>${modList.recovered.map(p => `<li>${esc(p)}</li>`).join("")}</ul>` : ""}
  </section>`;
  const list = !modList
    ? `<p class="desc">${esc(modsErr || t("ui.mods.reading"))}</p>${boot.recoveryPending ? `<button class="btn" data-mods="recover">${esc(t("txn.conflict"))}</button>` : ""}`
    : all.length
      ? `<div class="mods">${all.map(modRow).join("")}</div>`
      : `<p class="desc">${th("ui.mods.empty", { add: `<b>${esc(t("ui.mods.add"))}</b>` })}</p>`;
  const where = modList?.folders.length
    ? `<p class="fine-list">${th("ui.mods.read_from", { folders: modList.folders.map((f) => `<b title="${esc(f.path)}">${esc(f.label)}</b>`).join(", ") })}</p>`
    : "";
  const mods = `<section class="card reveal" style="--i:2"><div class="ch"><div><h2>${esc(t("ui.mods.installed"))}</h2><p class="desc">${esc(t("ui.mods.installed_desc"))}</p></div>
      <button class="btn sm" data-mods="reload" ${modsWork ? "disabled" : ""}>${ICON_RESTART}${esc(t("ui.mods.read_again"))}</button></div>
    ${list}${where}</section>`;
  return `${head}${top}${mods}`;
}

/** Runs a mod action: its buttons wait meanwhile, the list is read again after. */
async function modsDo<T>(say: string, f: () => Promise<T>): Promise<T> {
  if (modsWork) throw new Error(t("ui.mods.busy"));
  modsWork = say;
  render();
  try {
    return await f();
  } finally {
    modsWork = "";
    // Added, removed, turned on or off: Discover's read of the install is stale (loadMods also says so, unless the
    // install is not usable).
    inventory.invalidate();
    await loadMods();
    render();
  }
}

const findMod = (key: string) => modList?.mods.find((m) => modKey(m) === key);

async function modToggle(key: string) {
  const m = findMod(key);
  if (!m || m.managed || modsWork || modsLocked()) return;
  const enable = !m.enabled;
  await modsDo(enable ? t("ui.mods.turning_on") : t("ui.mods.turning_off"), () => call("mods_set", { place: m.place, name: m.name, enable, companions: m.companions }))
    .then(() => toast(enable ? t("ui.mods.on_toast", { name: m.name }) : t("ui.mods.off_toast", { name: m.name, folder: m.place === "install" ? "mods" : m.folder })),
      (e) => toast(String(e), true));
}

async function modRemove(key: string) {
  const m = findMod(key);
  if (!m || m.managed || modsWork || modsLocked()) return;
  const files = [m.name, ...m.companions];
  await modal({
    icon: ICON_TRASH,
    title: t("ui.mods.remove_ask", { name: m.name }),
    body: `<p>${esc(t("ui.mods.remove_body"))}</p>
      <ul class="changes">${files.map((f) => `<li>${esc(f)}</li>`).join("")}</ul>
      <p class="fine">${esc(t("ui.mods.remove_from", { folder: m.folder }))}</p><div class="err" role="alert"></div>`,
    buttons: [{ id: "cancel", label: t("ui.dlg.cancel") }, { id: "remove", label: t("ui.mods.remove"), kind: "acc" }],
    onAction: async (a, box) => {
      if (a !== "remove") return;
      if (modsLocked()) { modalError(box, t("ui.mods.close_first_remove")); return false; }
      try {
        await modsDo(t("ui.mods.removing"), () => call("mods_remove", { place: m.place, name: m.name, enabled: m.enabled, companions: m.companions }));
        toast(t("ui.mods.removed", { name: m.name }));
      } catch (e) {
        modalError(box, String(e));
        return false;
      }
    },
  });
}

/** Adds the .dll, .asi or .zip at `path`: what it holds, its SHA-256 and a warning first, then only on an explicit yes. */
async function modAdd(path: string) {
  if (modsWork || modalOpen) return;
  if (modsLocked()) { toast(t("ui.mods.close_first_add"), true); return; }
  let plan: AddPlan;
  try {
    plan = await modsDo(t("ui.mods.reading_mod"), () => call<AddPlan>("mods_inspect", { path }));
  } catch (e) {
    toast(String(e), true);
    return;
  }
  const item = (i: AddItem) => i.isMod
    ? `<li><b>${esc(i.name)}</b>${i.version ? ` ${esc(i.version)}` : ""}${i.product ? ` · ${esc(i.product)}` : ""} · ${size(i.size)}<code class="hash">SHA-256 ${esc(i.sha256)}</code></li>`
    : `<li>${i.folder ? esc(tn("ui.mods.add_folder", i.files, { name: i.name })) : `${esc(i.name)} · ${size(i.size)}`}</li>`;
  // Added turned on, a mod replaces its namesake in mods; added turned off, in mods\disabled.
  const clash = (list: string[], on: boolean) => {
    if (!list.length) return "";
    const p = { folder: `<b>${on ? "mods" : "mods\\disabled"}</b>`, files: esc(list.join(", ")) };
    return `<p class="fine">${on ? th("ui.mods.clash_on", p) : th("ui.mods.clash_off", p)}</p>`;
  };
  const clashes = plan.conflictsOn.length || plan.conflictsOff.length;
  const added = await modal({
    icon: ICON_MOD,
    title: t("ui.mods.add_ask", { name: plan.source }),
    body: `<p>${esc(t("ui.mods.add_puts"))}</p>
      <ul class="changes">${plan.items.map(item).join("")}</ul><p class="fine">${esc(plan.paths.join(", "))}</p>
      <p class="warnbox">${esc(t("ui.mods.add_warn"))}</p>
      ${clashes ? `${clash(plan.conflictsOn, true)}${clash(plan.conflictsOff, false)}
        <label class="check"><input type="checkbox" id="m-replace"><i></i><span>${esc(t("ui.mods.replace"))}</span></label>` : ""}
      <label class="check"><input type="checkbox" id="m-trust"><i></i><span>${esc(t("ui.mods.trust"))}</span></label>
      <div class="err" role="alert"></div>`,
    buttons: [{ id: "cancel", label: t("ui.dlg.cancel") }, { id: "off", label: t("ui.mods.add_off") }, { id: "on", label: t("ui.mods.add_on"), kind: "acc" }],
    onAction: async (a, box) => {
      if (a === "cancel") return;
      if (!box.querySelector<HTMLInputElement>("#m-trust")!.checked) { modalError(box, t("ui.dlg.tick_risk")); return false; }
      if (modsLocked()) { modalError(box, t("ui.mods.close_first_add")); return false; }
      const enable = a === "on";
      const replace = !!box.querySelector<HTMLInputElement>("#m-replace")?.checked;
      try {
        await modsDo(t("ui.mods.adding"), () => call<string[]>("mods_add", { token: plan.token, enable, replace }));
        toast(enable ? t("ui.mods.added_on", { name: plan.source }) : t("ui.mods.added_off", { name: plan.source }));
      } catch (e) {
        modalError(box, String(e));
        return false;
      }
    },
  });
  if (added !== "on" && added !== "off") call("mods_forget").catch(() => {});
}

async function modsAct(a: string) {
  if (a === "recover") return resolvePending().catch(e => toast(String(e), true));
  if (a === "reload") return loadMods();
  if (a === "clean" && !modsLocked() && !modsWork) {
    if (await ask(t("txn.clean") + "?", { title: "ViCity", kind: "warning" })) {
      await modsDo(t("txn.clean"), () => call("clean_backups")).catch(e => toast(String(e), true));
    }
    return;
  }
  if (a !== "add" || modsWork || modsLocked()) return;
  const path = demo
    ? "C:\\Users\\you\\Downloads\\FasterCars-1.2.zip" // i18n-ignore
    : await openDialog({ title: t("ui.mods.pick"), filters: [{ name: t("ui.mods.pick_filter"), extensions: ["dll", "asi", "zip"] }] });
  if (typeof path === "string") await modAdd(path);
}

/** Files dropped on the window: added on the Mods page, one at a time. */
function modsDrop(paths: string[]) {
  if (page !== "mods" || !paths.length) return;
  if (paths.length > 1) toast(t("ui.mods.one_at_a_time"), true);
  modAdd(paths[0]);
}

// ---- Tune (see src-tauri/src/tune.rs) --------------------------------------------------------------------------

interface TuneProgress { target: number; step: number; steps: number; phase: string; secs: number; runs: TuneRun[] }
interface TuneState { running: boolean; progress: TuneProgress | null; last: TuneReport | null; recovered: string[] | null }

/** The steps' names: tune.rs STEPS, in the same order. */
const TUNE_STEPS = [
  () => t("ui.tune.step.profile"),
  () => t("ui.tune.step.draw075_grass05"),
  () => t("ui.tune.step.draw075_grass025_small2"),
  () => t("ui.tune.step.draw05_grass025_small4"),
  () => t("ui.tune.step.shadows_medium"),
  () => t("ui.tune.step.upscaler_quality"),
];
const TUNE_TARGETS = ["30", "40", "45", "50", "60", "75", "90", "120"];
const ICON_HISTORY = '<svg viewBox="0 0 24 24"><path d="M3 12a9 9 0 1 0 3-6.7"/><path d="M3 3v5h5M12 7.5V12l3.2 2"/></svg>';
const ICON_GAUGE = '<svg viewBox="0 0 24 24"><path d="M4.5 18a9 9 0 1 1 15 0"/><path d="M12 13.5l4-5"/><circle cx="12" cy="14" r="1.6"/></svg>';

let tuneTarget = "60";
/** Tune runs: how far it is. */
let tuneProg: TuneProgress | null = null;
/** The last answer, and whether it is open. */
let tuneRep: TuneReport | null = null;
let tuneView = false;
/** This window started the Tune that runs (its answer comes to `tuneStart`). */
let tuneCall = false;
let tuneStopping = false;

const stepName = (i: number) => TUNE_STEPS[i]?.() ?? `#${i + 1}`;
const fps1 = (f: number) => f.toFixed(1);
const mmss = (secs: number) => `${Math.floor(secs / 60)}:${String(Math.floor(secs % 60)).padStart(2, "0")}`;

/** The runs as bars against the target (the target's line drawn across). */
function runBars(runs: TuneRun[], target: number, kept: number | null, live: number | null): string {
  const results = runs.map((run) => ({ run, ...tuneRow(run, target) }));
  const top = Math.max(target * 1.25, ...results.map(({ fps }) => fps ?? 0)) || 1;
  const rows = results.map(({ run, fps, label, warning }) => {
    const line = t(label, { time: mmss(run.secs), fps: fps === null ? "" : fps1(fps), target });
    const bar = fps === null ? "" : `<div class="tbar ${fps >= target ? "ok" : "low"}" aria-hidden="true"><i style="--w:${((fps / top) * 100).toFixed(1)}%"></i><s style="--t:${((target / top) * 100).toFixed(1)}%"></s></div>`;
    return `<div class="trun ${run.step === kept ? "tkept" : ""}"><span class="tn">${run.step + 1}</span><div class="tb"><b>${esc(stepName(run.step))}</b>
      ${bar}<small>${esc(line)}${warning ? ` · <span class="twarn">${esc(t(warning))}</span>` : ""}</small></div></div>`;
  });
  if (live !== null) rows.push(`<div class="trun live"><span class="tn">${live + 1}</span><div class="tb"><b>${esc(stepName(live))}</b><div class="tbar"><i class="run"></i><s style="--t:${((target / top) * 100).toFixed(1)}%"></s></div></div></div>`);
  return `<div class="truns">${rows.join("")}</div>`;
}

function phaseLine(p: TuneProgress): string {
  switch (p.phase) {
    case "copying": return t("ui.tune.copying");
    case "preparing": return t("ui.tune.preparing");
    case "loading": return t("ui.tune.loading", { time: mmss(p.secs) });
    case "measuring": return t("ui.tune.measuring", { secs: Math.min(p.secs, 100), total: 100 });
    case "closing": return t("ui.tune.closing");
    case "stopping": return t("ui.tune.stopping");
    case "restoring": return t("ui.tune.restoring");
    default: return p.phase;
  }
}

/** The settings Tune's answer changes from what is set now. */
function tuneDiff(r: TuneReport): [string, string][] {
  return r.picks.filter(([k, v]) => !same(values[k] ?? DEFAULTS[k] ?? "", v));
}

function tuneHead(r: TuneReport): [string, string] {
  const o = r.outcome;
  if (o.kept === null) {
    return [t(noPickHeading(r)), t(noPickReason(r)!, { target: r.target })];
  }
  if (o.reached) return [t("ui.tune.head_reached", { step: stepName(o.kept) }), t("ui.tune.why_reached", { target: r.target, fps: fps1(o.fps ?? 0) })];
  return [t("ui.tune.head_closest", { target: r.target }), t("ui.tune.why_closest", { step: stepName(o.kept), fps: fps1(o.fps ?? 0) })];
}

/** The window over the page while Tune runs (it cannot be closed: Stop ends Tune), then its answer. */
function tuneLayer(): string {
  if (tuneProg) {
    const p = tuneProg;
    const live = ["preparing", "loading", "measuring", "closing", "stopping"].includes(p.phase) && !p.runs.some((r) => r.step === p.step) ? p.step : null;
    const frac = p.phase === "measuring" ? Math.min(1, p.secs / 100) : 0;
    const pct = ((Math.min(p.runs.length, p.steps) + (live !== null ? frac : 0)) / p.steps) * 100;
    return `<div class="modal-wrap tune-wrap"><div class="modal wide tune" role="dialog" aria-modal="true" aria-labelledby="t-title">
      <div class="mi">${ICON_GAUGE}</div><h2 id="t-title">${esc(t("ui.tune.running", { fps: p.target }))}</h2>
      <p class="tstep">${esc(t("ui.tune.step_line", { step: Math.min(p.step + 1, p.steps), steps: p.steps, name: stepName(p.step) }))}</p>
      <div class="snote first"><span class="dot busy"></span>${esc(tuneStopping && p.phase !== "restoring" ? t("ui.tune.stopping") : phaseLine(p))}</div>
      <div class="track tune-track"><i style="--p:${pct.toFixed(1)}%"></i></div>
      ${p.runs.length || live !== null ? runBars(p.runs, p.target, null, live) : ""}
      <p class="warnbox">${esc(t("ui.tune.hands"))}</p>
      <div class="actions"><button class="btn" data-tune="stop" ${tuneStopping || p.phase === "restoring" ? "disabled" : ""}>${ICON_STOP}${esc(t("ui.tune.stop"))}</button></div>
    </div></div>`;
  }
  if (!tuneRep || !tuneView) return "";
  const r = tuneRep;
  const [head, why] = tuneHead(r);
  const diff = tuneDiff(r);
  const rows = diff.map(([k, v]) => `<li><b>${shortcuts(labelOf(k))}</b>: ${esc(shown(k, unstar(values[k] ?? DEFAULTS[k] ?? "")))} → ${esc(v)}</li>`).join("");
  const notes = [
    r.stopped ? `<p>${esc(t("ui.tune.stopped_note", { done: r.runs.length, steps: r.steps }))}</p>` : "",
    r.failed ? `<p class="warnbox">${esc(t("ui.tune.failed_note", { error: r.failed }))}</p>` : "",
  ].join("");
  // Both put_back and on_preset promise that the player's own save was restored.
  const put = r.restoreProblems.length
    ? `<div class="warnbox"><p>${esc(t("ui.tune.not_put_back"))}</p><ul class="changes">${r.restoreProblems.map((x) => `<li>${esc(x)}</li>`).join("")}</ul></div>`
    : r.outcome.restoreFailed ? "" : `<p class="fine">${esc(t("ui.tune.put_back"))}</p>`;
  const take = r.picks.length
    ? `${diff.length ? `<p>${esc(t("ui.tune.changes"))}</p><ul class="changes">${rows}</ul>` : `<p>${esc(t("ui.tune.same"))}</p>`}<p class="fine">${esc(t("ui.tune.not_applied"))}</p>`
    : "";
  return `<div class="modal-wrap tune-wrap" data-tune-bg><div class="modal wide tune" role="dialog" aria-modal="true" aria-labelledby="t-title" aria-describedby="t-why">
    <div class="mi">${ICON_GAUGE}</div><h2 id="t-title" tabindex="-1">${esc(head)}</h2>
    <p id="t-why">${esc(why)}</p>${notes}
    ${r.save && r.outcome.restoreFailed ? "" : `<p class="fine">${esc(r.save ? t("ui.tune.on_preset", { name: r.save }) : t("ui.tune.on_own"))}</p>`}
    ${r.runs.length ? runBars(r.runs, r.target, r.outcome.kept, null) : ""}
    ${take}${put}
    ${r.file ? `<p class="fine">${esc(t("ui.tune.report", { file: r.file }))}</p>` : ""}
    <div class="actions">${r.file ? `<button class="btn lead" data-tune="logs">${ICON_FOLDER}${esc(t("ui.tune.logs"))}</button>` : ""}<button class="btn" data-tune="close">${esc(t("ui.dlg.close"))}</button>${diff.length ? `<button class="btn acc" data-tune="take">${esc(t("ui.tune.take"))}</button>` : ""}</div>
  </div></div>`;
}

/** Home's card: the frame rate to tune for, and the last answer. */
function tuneCard(i: number): string {
  const can = ready() && !running && !starting() && !compiling && !tuneProg && !benchProg;
  const seg = `<div class="seg tseg" style="--n:${TUNE_TARGETS.length};--i:${TUNE_TARGETS.indexOf(tuneTarget)}"><span class="thumb"></span>${TUNE_TARGETS.map((t) => `<button class="${t === tuneTarget ? "on" : ""}" data-tune-fps="${t}">${t}</button>`).join("")}</div>`;
  let last = "";
  if (tuneRep && !tuneView) {
    const o = tuneRep.outcome;
    const text = o.kept === null ? tuneHead(tuneRep)[1] : o.reached ? t("ui.tune.last_reached", { step: stepName(o.kept), fps: tuneRep.target }) : t("ui.tune.last_closest", { fps: tuneRep.target, step: stepName(o.kept) });
    last = `<div class="tlast"><span class="dot ${o.reached ? "calm" : "warn calm"}"></span><span>${esc(text)}</span><button class="btn sm" data-tune="show">${esc(t("ui.tune.show"))}</button></div>`;
  }
  return `<section class="card reveal" data-section="tune" style="--i:${i}">
    <div class="ch"><div><h2>${esc(t("ui.tune.title"))}</h2><p class="desc">${esc(t("ui.tune.desc"))}</p></div></div>
    <div class="tune-row">${seg}<button class="btn acc" data-tune="start" ${can ? "" : "disabled"}>${ICON_GAUGE}${esc(t("ui.tune.button", { fps: tuneTarget }))}</button></div>
    ${last}
  </section>`;
}

/** The saves Tune can play on: the player's own (""), the presets in saves\presets, and the catalogue's not downloaded yet. */
interface TuneSave { id: string; name: string; note: string; size: number; ready: boolean }

async function tuneSaves(): Promise<TuneSave[]> {
  const presets = await call<Preset[]>("list_presets").catch(() => [] as Preset[]);
  if (!cat) await catRead(false);
  const offered = cat?.status === "ready" ? cat.saves : [];
  const out: TuneSave[] = [{ id: "", name: t("ui.tune.save_own"), note: t("ui.tune.save_own_note"), size: 0, ready: true }];
  for (const p of presets) {
    const e = offered.find((x) => x.id === p.name);
    out.push({ id: p.name, name: e?.name ?? p.name, note: size(p.size), size: p.size, ready: true });
  }
  for (const e of offered) if (!presets.some((p) => p.name === e.id)) out.push({ id: e.id, name: e.name, note: t("ui.tune.save_offered", { size: size(e.size) }), size: e.size, ready: false });
  return out;
}

async function tuneStart() {
  if (tuneProg || !ready() || running || starting() || compiling || modalOpen) return;
  const target = +tuneTarget;
  const choices = await tuneSaves();
  let save = "";
  const go = await modal({
    icon: ICON_GAUGE,
    title: t("ui.tune.ask_title", { fps: target }),
    body: `<p>${esc(t("ui.tune.ask_body", { fps: target }))}</p><p>${esc(t("ui.tune.ask_picture", { upscaler: boot.hardware.rtx ? "DLSS" : "FSR" }))}</p>
      <p>${esc(t("ui.tune.save_pick"))}</p>
      <div class="presets" role="radiogroup">${choices.map((c) => `<button class="preset ${c.id === "" ? "on" : ""}" role="radio" aria-checked="${c.id === ""}" data-tsave="${esc(c.id)}"><b>${esc(c.name)}</b><small>${esc(c.note)}</small></button>`).join("")}</div>
      <div class="tsave-dl"></div>
      <p class="fine">${esc(t("ui.tune.ask_keep"))}</p><p class="warnbox">${esc(t("ui.tune.ask_hands"))}</p><div class="err" role="alert"></div>`,
    buttons: [{ id: "cancel", label: t("ui.dlg.cancel") }, { id: "go", label: t("ui.tune.ask_start"), kind: "acc" }],
    onOpen: (box) => {
      const start = box.querySelector<HTMLButtonElement>('[data-m="go"]')!;
      const dlBox = box.querySelector<HTMLElement>(".tsave-dl")!;
      const show = () => {
        const c = choices.find((x) => x.id === save);
        start.disabled = !c?.ready || !!dl;
        if (!c || c.ready) { dlBox.innerHTML = ""; return; }
        const failed = dlFailed?.id === c.id ? `<p class="bproblem">${esc(t("ui.savecat.failed", { error: dlFailed.error }))}</p>` : "";
        dlBox.innerHTML = `<p class="fine">${esc(t("ui.tune.save_download"))}</p><button class="btn sm acc" data-tsave-dl ${dl ? "disabled" : ""}>${esc(dlFailed?.id === c.id ? t("ui.savecat.retry") : t("ui.savecat.download", { size: size(c.size) }))}</button>${failed}`;
        dlBox.querySelector<HTMLButtonElement>("[data-tsave-dl]")!.onclick = async () => {
          dlBox.innerHTML = `<p class="fine" data-dl-pct>${esc(t("ui.savecat.downloading", { pct: 0 }))}</p>`;
          start.disabled = true;
          if (await catDownload(c.id)) {
            c.ready = true;
            c.note = size(c.size);
            const b = box.querySelector<HTMLElement>(`[data-tsave="${CSS.escape(c.id)}"] small`);
            if (b) b.textContent = c.note;
          }
          show();
        };
      };
      box.querySelectorAll<HTMLButtonElement>("[data-tsave]").forEach((b) => (b.onclick = () => {
        save = b.dataset.tsave!;
        box.querySelectorAll<HTMLButtonElement>("[data-tsave]").forEach((x) => { x.classList.toggle("on", x === b); x.setAttribute("aria-checked", String(x === b)); });
        show();
      }));
    },
    onAction: (id, box) => {
      if (id === "go" && !choices.find((x) => x.id === save)?.ready) { modalError(box, t("ui.tune.save_download")); return false; }
    },
  });
  if (go !== "go" || tuneProg || running || starting()) return;
  if (!await flush()) return;
  const { Mods, ModMenu, Multiplayer } = values;
  const selections = { Mods, ModMenu, Multiplayer };
  tuneCall = true;
  tuneStopping = false;
  tuneRep = null;
  tuneView = false;
  tuneProg = { target, step: 0, steps: TUNE_STEPS.length, phase: "copying", secs: 0, runs: [] };
  render();
  try {
    const r = demo ? demoTune("done") : await call<TuneReport>("tune_start", { selections, target, save: save || null });
    tuneRep = r;
    tuneView = true;
  } catch (e) {
    toast(String(e), true);
  } finally {
    tuneCall = false;
    tuneProg = null;
    tuneStopping = false;
    // Tune put the settings back as they were: the window shows the saved ones.
    const fresh = await call<Boot>("boot").catch(() => null);
    if (fresh) for (const [k, v] of Object.entries(fresh.settings)) if (!(k in pending)) values[k] = v;
    render();
  }
}

async function tuneStop() {
  if (!tuneProg || tuneStopping) return;
  if (!(await ask(t("ui.tune.stop_ask"), { title: "ViCity", kind: "warning" }).catch(() => false))) return;
  tuneStopping = true;
  render();
  await call("tune_stop").catch(() => {});
}

function tuneTake() {
  if (!tuneRep) return;
  const diff = tuneDiff(tuneRep);
  for (const [k, v] of diff) set(k, v);
  toast(tn("ui.tune.taken", diff.length));
  tuneView = false;
  render();
}

function tuneAct(a: string) {
  if (a === "start") tuneStart();
  else if (a === "stop") tuneStop();
  else if (a === "take") tuneTake();
  else if (a === "show") { tuneView = true; render(); }
  else if (a === "close") { tuneView = false; render(); }
  else if (a === "logs") openFolder("logs");
}

/** The Tune layer brought in line with the state, and its buttons wired. */
function renderTune() {
  const host = $("#tune");
  const html = tuneLayer();
  if (!html) {
    if (host.firstChild) host.innerHTML = "";
    return;
  }
  const fresh = !host.firstElementChild;
  const openingResult = !tuneProg && !host.querySelector("[data-tune-bg]");
  patch(host, html);
  host.querySelectorAll<HTMLButtonElement>("[data-tune]").forEach((b) => (b.onclick = () => tuneAct(b.dataset.tune!)));
  const bg = host.querySelector<HTMLElement>("[data-tune-bg]");
  if (bg) bg.onpointerdown = (e) => { if (e.target === bg) tuneAct("close"); };
  if (openingResult) host.querySelector<HTMLElement>("#t-title")?.focus();
  else if (fresh) host.querySelector<HTMLElement>("[data-tune=stop]")?.focus();
}

/** Where Tune is (a window opened again while it runs), and a Tune cut short that was undone at this start. */
async function tuneSync(first: boolean) {
  const st = await call<TuneState>("tune_state").catch(() => null);
  if (!st) return;
  if (st.running && !tuneProg) tuneProg = st.progress ?? { target: +tuneTarget, step: 0, steps: TUNE_STEPS.length, phase: "copying", secs: 0, runs: [] };
  if (!st.running && tuneProg && !tuneCall) {
    tuneProg = null;
    tuneStopping = false;
    if (st.last) { tuneRep = st.last; tuneView = true; }
  }
  if (first && st.last && !tuneRep) {
    tuneRep = st.last;
    // The dev preview's ?demo=tune-done (and the other answers) shows the answer itself.
    tuneView = demo;
  }
  render();
  if (first && st.recovered) {
    if (!st.recovered.length) toast(t("ui.tune.recovered"));
    else await modal({
      icon: ICON_CRASH, title: t("ui.tune.head_failed"),
      body: `<p>${esc(t("ui.tune.recovered_bad"))}</p><ul class="changes">${st.recovered.map((x) => `<li>${esc(x)}</li>`).join("")}</ul>`,
      buttons: [{ id: "ok", label: t("ui.dlg.close"), kind: "acc" }],
    });
  }
}

/** Made-up answers for the dev preview (`?demo=tune-running`, tune-stopped, tune-done, tune-none, tune-failed). */
function demoTune(kind: string): TuneReport {
  const run = (step: number, fps: number | null, more: Partial<TuneRun> = {}): TuneRun => ({ step, fps, world: true, end: "completed", close: "clean", secs: 214, ...more });
  const picks = (step: number): [string, string][] => {
    const p: [string, string][] = [["DetailPreset", "Profile"], ["D_texture_detail", "Profile"], ["Resolution", "1080p"], ["Upscaler", "DLSS"], ["UpscaleQuality", "Native"]];
    if (step >= 1) p.push(["D_lod_scale", step >= 3 ? "0.5" : "0.75"], ["D_grass_lod", step >= 2 ? "0.25" : "0.5"]);
    if (step >= 2) p.push(["D_small_cull_threshold", step >= 3 ? "4" : "2"]);
    p.push(["FrameRate", "60"]);
    return p;
  };
  const file = "D:\\Games\\ViCity\\logs\\tune-20261210-221500.txt";
  const base = { target: 60, steps: 6, restoreProblems: [] as string[], file, failed: null as string | null, stopped: false, save: null as string | null };
  const empty = { kept: null, fps: null, reached: false, restoreFailed: false };
  if (kind === "stopped") return { ...base, runs: [run(0, 41.2), run(1, 47.9, { end: "stopped" })], outcome: empty, picks: [], stopped: true };
  if (kind === "none") return { ...base, runs: [
    run(0, 62, { end: "endedEarly", close: "notRunning", secs: 131 }),
    run(1, null, { end: "endedEarly", world: false, close: "notRunning" }),
    run(2, null, { end: "worldTimedOut", world: false, secs: 420 }),
    run(3, 73, { end: "samplingTimedOut", secs: 420 }),
  ], outcome: empty, picks: [] };
  if (kind === "failed") return { ...base, runs: [run(0, 52.4)], outcome: { ...empty, restoreFailed: true }, picks: [], failed: "Windows did not let vicity-engine.exe start (Access is denied.). If a security prompt or your antivirus asked about vicity-engine.exe, allow it, then press Play again.", restoreProblems: ["D:\\Games\\ViCity\\bin\\winmm.dll: The process cannot access the file because it is being used by another process."] }; // i18n-ignore: made-up data of the dev preview
  return { ...base, runs: [run(0, 44.8), run(1, 53.1, { close: "failed" }), run(2, 61.7, { close: "timedOut" })], outcome: { kept: 2, fps: 61.7, reached: true, restoreFailed: false }, picks: picks(2) };
}

// ---- the Benchmark (see src-tauri/src/bench.rs) ----------------------------------------------------------------

interface BenchFigures {
  verdict: string; reasons: string[]; seconds: number; frames: number;
  fps_average: number; fps_median: number; low_1pct: number; low_01pct: number; ms_p99: number; longest_ms: number;
  ms_p50: number; ms_p95: number; within_60hz_pct: number | null; gpu_3d_pct: number | null;
  adapter_load_pct?: number | null;
  over_50: number; over_100: number; bound: string | null; card_busy_pct: number | null; gpu_ms: number | null; frame_ms: number | null;
  busiest_thread: string | null; busiest_thread_pct: number | null; vram_mb: number | null; ram_mb: number | null;
  device_lost: boolean; crashed: boolean; shader_seconds: number; touched: boolean; exit: string | null;
}
interface BenchPass {
  pass: "standard" | "yours"; comparable: boolean; issues: string[]; attempts: number; playedWith: string;
  settings: [string, string][]; figures: BenchFigures | null; failed: string | null;
}
interface BenchPc { cpu: string; logical_processors: number; gpu: string; gpu_memory_gb: number; driver: string; ram_gb: number; windows: string; display: string }
interface BenchReport { passes: BenchPass[]; pc: BenchPc; version: string; stopped: boolean; restoreProblems: string[]; notWritten: string | null; text: string; dir: string }
interface BenchProgress { pass: "standard" | "yours"; index: number; passes: number; attempt: number; phase: string; secs: number; measureS: number }
interface BenchCheck { problem: string | null; cold: boolean; save: string; saveMissing: boolean }
interface BenchState { running: boolean; progress: BenchProgress | null; last: BenchReport | null; check: BenchCheck | null }

/** Standard alone, or Standard and then the player's own settings. */
let benchYours = false;
let benchProg: BenchProgress | null = null;
let benchRep: BenchReport | null = null;
let benchView = false;
let benchCheck: BenchCheck | null = null;
/** This window started the Benchmark that runs (its answer comes to `benchStart`). */
let benchCall = false;
let benchStopping = false;

const benchPassName = (p: string) => (p === "yours" ? t("ui.bench.pass.yours") : t("ui.bench.pass.standard"));
const gb1 = (mb: number) => (mb / 1024).toFixed(1);

function benchPhase(p: BenchProgress): string {
  switch (p.phase) {
    case "copying": return t("ui.bench.copying");
    case "preparing": return t("ui.bench.preparing");
    case "loading": return t("ui.bench.loading", { time: mmss(p.secs) });
    case "warmup": return t("ui.bench.warmup", { secs: p.secs });
    case "measuring": return t("ui.bench.measuring", { secs: Math.min(p.secs, p.measureS), total: p.measureS });
    case "closing": return t("ui.bench.closing");
    case "judging": return t("ui.bench.judging");
    case "stopping": return t("ui.bench.stopping");
    case "restoring": return t("ui.bench.restoring");
    default: return p.phase;
  }
}

function benchIssue(code: string): string {
  switch (code) {
    case "stopped": return t("ui.bench.issue.stopped");
    case "device_lost": return t("ui.bench.issue.device_lost");
    case "crashed": return t("ui.bench.issue.crashed");
    case "shaders": return t("ui.bench.issue.shaders");
    case "short": return t("ui.bench.issue.short");
    case "touched": return t("ui.bench.issue.touched");
    case "verdict": return t("ui.bench.issue.verdict");
    case "no_world": return t("ui.bench.issue.no_world");
    default: return t("ui.bench.issue.no_frames");
  }
}

/** One pass's answer: the figures, what held the frame rate, memory and how the run ended. */
function benchPassHtml(p: BenchPass): string {
  const f = p.figures;
  const badge = `<span class="bbadge ${p.comparable ? "ok" : "bad"}">${esc(p.comparable ? t("ui.bench.comparable") : t("ui.bench.not_comparable"))}</span>`;
  const head = `<div class="bhead"><b>${esc(benchPassName(p.pass))}</b>${badge}</div>`;
  const issues = p.issues.length && !p.comparable ? `<ul class="changes">${p.issues.map((c) => `<li>${esc(benchIssue(c))}</li>`).join("")}</ul>` : "";
  if (!f) {
    return `<div class="bpass">${head}${p.failed ? `<p class="warnbox">${esc(t("ui.bench.failed", { error: p.failed }))}</p>` : ""}${issues}</div>`;
  }
  const cell = (label: string, value: string) => `<div class="bcell"><small>${esc(label)}</small><b>${esc(value)}</b></div>`;
  const grid = `<div class="bfig">
    ${cell(t("ui.bench.average"), t("ui.bench.fps", { fps: fps1(f.fps_average) }))}
    ${cell(t("ui.bench.median"), t("ui.bench.fps", { fps: fps1(f.fps_median) }))}
    ${cell(t("ui.bench.low1"), t("ui.bench.fps", { fps: fps1(f.low_1pct) }))}
    ${cell(t("ui.bench.low01"), t("ui.bench.fps", { fps: fps1(f.low_01pct) }))}
    ${cell(t("ui.bench.longest"), t("ui.bench.ms", { ms: fps1(f.longest_ms) }))}
    ${cell(t("ui.bench.over50"), String(f.over_50))}
  </div>`;
  const pace = [f.ms_p50, f.ms_p95, f.ms_p99].every(Number.isFinite) ? `<div class="bpace">
    ${f.within_60hz_pct != null && Number.isFinite(f.within_60hz_pct) ? `<div class="btarget"><span>${esc(t("ui.bench.within_60hz"))}</span>
      <strong>${f.within_60hz_pct >= 99.95 && f.within_60hz_pct < 100 ? "&lt;100" : esc(fps1(f.within_60hz_pct))}%</strong></div>
      <div class="btrack"><i style="width:${Math.max(0, Math.min(100, f.within_60hz_pct))}%"></i></div>` : ""}
    <div class="bcentiles">${[["P50", f.ms_p50], ["P95", f.ms_p95], ["P99", f.ms_p99]].map(([tag, value]) =>
      `<span>${tag} <b>${esc(t("ui.bench.ms", { ms: fps1(Number(value)) }))}</b></span>`).join("")}</div></div>` : "";
  const bound = [f.bound === "gpu" ? t("ui.bench.gpu_bound") : f.bound === "cpu" ? t("ui.bench.cpu_bound") : t("ui.bench.bound_unknown")];
  if (f.gpu_3d_pct != null) bound.push(t("ui.bench.gpu_3d", { pct: Math.round(f.gpu_3d_pct) }));
  else if (f.adapter_load_pct != null) bound.push(t("ui.bench.whole_gpu", { pct: Math.round(f.adapter_load_pct) }));
  if (f.busiest_thread_pct !== null) bound.push(t("ui.bench.thread", { pct: Math.round(f.busiest_thread_pct) }));
  const lines = [
    bound.join(" · "),
    t("ui.bench.memory", { vram: f.vram_mb !== null ? gb1(f.vram_mb) : "-", ram: f.ram_mb !== null ? gb1(f.ram_mb) : "-" }),
    `${f.device_lost ? t("ui.bench.device_lost") : t("ui.bench.device_ok")} · ${f.crashed ? t("ui.bench.crashed") : t("ui.bench.crash_ok")}`,
    t("ui.bench.played_with", { summary: p.playedWith }),
  ];
  if (p.attempts > 1) lines.push(t("ui.bench.rerun"));
  return `<div class="bpass">${head}${grid}${pace}<ul class="blines">${lines.map((l) => `<li>${esc(l)}</li>`).join("")}</ul>${issues}</div>`;
}

/** The window over the page while the Benchmark runs (it cannot be closed: Stop ends it), then its answer. */
function benchLayer(): string {
  if (benchProg) {
    const p = benchProg;
    const pct = p.phase === "measuring" ? Math.min(100, (p.secs / Math.max(1, p.measureS)) * 100) : p.phase === "closing" || p.phase === "judging" || p.phase === "restoring" ? 100 : 0;
    return `<div class="modal-wrap tune-wrap"><div class="modal wide tune" role="dialog" aria-modal="true" aria-labelledby="b-title">
      <div class="mi">${ICON_GAUGE}</div><h2 id="b-title">${esc(t("ui.bench.running"))}</h2>
      <p class="tstep">${esc(t("ui.bench.pass_line", { pass: benchPassName(p.pass), n: p.index + 1, passes: p.passes, run: p.attempt }))}</p>
      <div class="snote first"><span class="dot busy"></span>${esc(benchStopping && p.phase !== "restoring" ? t("ui.bench.stopping") : benchPhase(p))}</div>
      <div class="track tune-track"><i style="--p:${pct.toFixed(1)}%"></i></div>
      <p class="warnbox">${esc(t("ui.bench.hands"))}</p>
      <div class="actions"><button class="btn" data-bench="stop" ${benchStopping || p.phase === "restoring" ? "disabled" : ""}>${ICON_STOP}${esc(t("ui.bench.stop"))}</button></div>
    </div></div>`;
  }
  if (!benchRep || !benchView) return "";
  const r = benchRep;
  const pc = r.pc;
  const pcLines = [
    t("ui.bench.pc_cpu", { cpu: pc.cpu, threads: pc.logical_processors }),
    t("ui.bench.pc_gpu", { gpu: pc.gpu, vram: pc.gpu_memory_gb, driver: pc.driver || "-" }),
    t("ui.bench.pc_rest", { ram: pc.ram_gb, windows: pc.windows || "-", version: r.version || "-" }),
  ];
  const back = r.restoreProblems.length
    ? `<div class="warnbox"><p>${esc(t("ui.bench.not_put_back"))}</p><ul class="changes">${r.restoreProblems.map((x) => `<li>${esc(x)}</li>`).join("")}</ul></div>`
    : `<p class="fine">${esc(t("ui.bench.put_back"))}</p>`;
  return `<div class="modal-wrap tune-wrap" data-bench-bg><div class="modal wide tune bench" role="dialog" aria-modal="true" aria-labelledby="b-title" tabindex="-1">
    <div class="btitle"><div class="mi">${ICON_GAUGE}</div><h2 id="b-title">${esc(r.stopped ? t("ui.bench.head_stopped") : t("ui.bench.head"))}</h2></div>
    <div class="bscores">${r.passes.map(benchPassHtml).join("")}</div>
    <div class="bpc"><b>${esc(t("ui.bench.pc"))}</b><ul class="blines">${pcLines.map((l) => `<li>${esc(l)}</li>`).join("")}</ul></div>
    ${back}
    ${r.notWritten ? `<div class="warnbox"><p>${esc(r.notWritten)}</p></div>` : `<p class="fine">${esc(t("ui.bench.saved"))}</p>`}
    <div class="actions"><button class="btn" data-bench="folder">${ICON_FOLDER}${esc(t("ui.bench.folder"))}</button><button class="btn" data-bench="copy">${esc(t("ui.bench.copy"))}</button><button class="btn acc" data-bench="close">${esc(t("ui.dlg.close"))}</button></div>
  </div></div>`;
}

/** Home's card: Standard alone or with the player's settings, and the last answer. */
function benchCard(i: number): string {
  const problem = benchCheck?.problem ?? null;
  const missing = benchCheck?.saveMissing ?? false;
  const can = ready() && !running && !starting() && !compiling && !tuneProg && !benchProg && !missing;
  // The Benchmark's save, when it is not downloaded yet: its Download button, or why there is none.
  let save = "";
  if (missing) {
    const e = cat?.status === "ready" ? cat.saves.find((s) => s.id === benchCheck!.save) : undefined;
    save = !cat || catReading || cat.status === "failed" ? catStatus()
      : !e ? `<p class="bproblem">${esc(t("ui.bench.save_not_yet"))}</p><button class="btn sm" data-cat-retry>${esc(t("ui.savecat.retry"))}</button>`
      : `<div class="bsave"><p class="fine">${esc(t("ui.bench.save_needed", { size: size(e.size) }))}</p><div class="catact">${catButton(e)}</div></div>`;
  }
  const modes: [boolean, string][] = [[false, t("ui.bench.mode_standard")], [true, t("ui.bench.mode_both")]];
  const seg = `<div class="seg bseg" style="--n:2;--i:${benchYours ? 1 : 0}"><span class="thumb"></span>${modes.map(([y, label]) => `<button class="${y === benchYours ? "on" : ""}" data-bench-yours="${y ? "1" : "0"}">${esc(label)}</button>`).join("")}</div>`;
  let last = "";
  if (benchRep && !benchView) {
    const std = benchRep.passes.find((p) => p.pass === "standard");
    const text = std?.figures ? t("ui.bench.last", { fps: fps1(std.figures.fps_median) }) : t("ui.bench.last_none");
    last = `<div class="tlast"><span class="dot ${std?.comparable ? "calm" : "warn calm"}"></span><span>${esc(text)}</span><button class="btn sm" data-bench="show">${esc(t("ui.bench.show"))}</button></div>`;
  }
  return `<section class="card reveal" data-section="bench" style="--i:${i}">
    <div class="ch"><div><h2>${esc(t("ui.bench.title"))}</h2><p class="desc">${esc(t("ui.bench.desc"))}</p></div></div>
    <div class="tune-row">${seg}<button class="btn acc" data-bench="start" ${can ? "" : "disabled"}>${ICON_GAUGE}${esc(t("ui.bench.button"))}</button><button class="btn" data-bench="history">${ICON_HISTORY}${esc(t("ui.hist.open"))}</button></div>
    ${problem ? `<p class="bproblem">${esc(problem)}</p>` : ""}${missing ? save : ""}
    ${last}
  </section>`;
}

async function benchStart() {
  if (benchProg || tuneProg || !ready() || running || starting() || compiling || modalOpen) return;
  // What it would meet now (a game folder picked, a first start made since the window opened).
  const st = demo ? null : await call<BenchState>("bench_state").catch(() => null);
  if (st?.check) benchCheck = st.check;
  if (benchCheck?.problem) { render(); toast(benchCheck.problem, true); return; }
  if (benchCheck?.saveMissing) { render(); return; }
  const yours = benchYours;
  const minutes = (yours ? 6 : 3) + (benchCheck?.cold ? 3 : 0);
  const go = await modal({
    icon: ICON_GAUGE,
    title: t("ui.bench.ask_title"),
    body: `<p>${esc(t("ui.bench.ask_body", { minutes }))}</p><p>${esc(t("ui.bench.ask_standard"))}</p>
      ${yours ? `<p>${esc(t("ui.bench.ask_yours"))}</p>` : ""}
      ${benchCheck?.cold ? `<p class="warnbox">${esc(t("ui.bench.ask_cold"))}</p>` : ""}
      <p class="fine">${esc(t("ui.bench.ask_keep"))}</p><p class="fine">${esc(t("ui.bench.ask_private"))}</p><p class="warnbox">${esc(t("ui.bench.ask_hands"))}</p>`,
    buttons: [{ id: "cancel", label: t("ui.dlg.cancel") }, { id: "go", label: t("ui.bench.ask_start"), kind: "acc" }],
  });
  if (go !== "go" || benchProg || tuneProg || running || starting()) return;
  if (!await flush()) return;
  const { Mods, ModMenu, Multiplayer } = values;
  const selections = { Mods, ModMenu, Multiplayer };
  benchCall = true;
  benchStopping = false;
  benchRep = null;
  benchView = false;
  benchProg = { pass: "standard", index: 0, passes: yours ? 2 : 1, attempt: 1, phase: "copying", secs: 0, measureS: 60 };
  render();
  try {
    const r = demo ? demoBench() : await call<BenchReport>("bench_start", { selections, yours });
    benchRep = r;
    benchView = true;
  } catch (e) {
    toast(String(e), true);
  } finally {
    benchCall = false;
    benchProg = null;
    benchStopping = false;
    // The Benchmark put the settings back as they were: the window shows the saved ones.
    const fresh = await call<Boot>("boot").catch(() => null);
    if (fresh) for (const [k, v] of Object.entries(fresh.settings)) if (!(k in pending)) values[k] = v;
    render();
  }
}

async function benchStop() {
  if (!benchProg || benchStopping) return;
  if (!(await ask(t("ui.bench.stop_ask"), { title: "ViCity", kind: "warning" }).catch(() => false))) return;
  benchStopping = true;
  render();
  await call("bench_stop").catch(() => {});
}

async function benchCopy() {
  if (!benchRep) return;
  const text = benchRep.text;
  try {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      // The web view without clipboard rights: the old way, through a selection.
      const ta = document.createElement("textarea");
      ta.value = text;
      document.body.append(ta);
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      if (!ok) throw new Error(t("ui.launchinfo.no_clipboard"));
    }
    toast(t("ui.bench.copied"));
  } catch (e) {
    toast(String(e), true);
  }
}

// ---- the Benchmark's history (see src-tauri/src/history.rs): the reports on this PC, only read ------------------

const HIST_ISSUES = ["stopped", "no_frames", "no_world", "device_lost", "crashed", "shaders", "short", "touched", "verdict"];
const histIssue = (i: { code: string; text: string }) =>
  HIST_ISSUES.includes(i.code) ? benchIssue(i.code) : i.code === "restore" ? t("ui.hist.restore") : i.text || i.code;

/** When the run was made; a report that does not say is named by its folder. */
function histWhen(r: HistRun): string {
  const d = new Date(r.made ?? "");
  return Number.isNaN(d.getTime()) ? r.report : d.toLocaleString(dateLocale(), { dateStyle: "medium", timeStyle: "short" });
}

const histBadge = (r: HistRun) => {
  const text = r.state === "comparable" ? t("ui.bench.comparable") : r.state === "rejected" ? t("ui.hist.rejected") : r.state === "summary" ? t("ui.hist.summary") : t("ui.hist.unverified");
  return `<span class="bbadge ${r.state === "comparable" ? "ok" : r.state === "summary" ? "plain" : "bad"}">${esc(text)}</span>`;
};

const histBuild = (r: HistRun) => [r.version, r.engine?.slice(0, 12)].filter(Boolean).join(" · ");

/** The figures; one the report does not have is a blank cell. With `base`, each one's difference from it. */
function histFigures(r: HistRun, base: HistRun | null): string {
  const cell = (label: string, v: number | null, b: number | null | undefined, show: (v: string) => string) => {
    const d = base ? delta(v, b ?? null) : null;
    const sign = d === null ? "" : d > 0 ? "+" : d < 0 ? "\u2212" : "\u00b1";
    return `<div class="bcell"><small>${esc(label)}</small><b>${v === null ? "&nbsp;" : esc(show(fps1(v)))}</b>${
      d === null ? "" : `<small class="hdelta">${esc(t("ui.hist.delta", { delta: sign + fps1(Math.abs(d)), value: show(fps1(b!)) }))}</small>`}</div>`;
  };
  const fps = (v: string) => t("ui.bench.fps", { fps: v });
  const ms = (v: string) => t("ui.bench.ms", { ms: v });
  return `<div class="bfig">${cell(t("ui.bench.average"), r.fpsAverage, base?.fpsAverage, fps)}${cell(t("ui.bench.low1"), r.low1pct, base?.low1pct, fps)}${cell(t("ui.hist.p99"), r.msP99, base?.msP99, ms)}</div>`;
}

/** What the run may be compared with, or why it may not. */
function histCompare(r: HistRun, all: HistRun[], base: HistRun | null): string {
  if (r.state !== "comparable") {
    return `<p class="fine">${esc(r.state === "rejected" ? t("ui.hist.out_rejected") : r.state === "summary" ? t("ui.hist.out_summary") : t("ui.hist.out_unverified"))}</p>`;
  }
  const others = rivals(r, all);
  if (!others.length) return `<p class="fine">${esc(t("ui.hist.alone"))}</p>`;
  const names: Record<string, string> = { build: t("ui.hist.build"), cpu: "CPU", gpu: "GPU", driver: "driver" };
  const what = base ? differences(r, base).map((k) => names[k] ?? k) : [];
  return `<label class="hcompare find-value"><span>${esc(t("ui.hist.compare"))}</span><select data-hist-base><option value="">${esc(t("ui.hist.compare_none"))}</option>${
    others.map((o) => `<option value="${esc(runId(o))}" ${base === o ? "selected" : ""}>${esc([histWhen(o), histBuild(o)].filter(Boolean).join(" · "))}</option>`).join("")}</select></label>
    ${base ? `<p class="fine">${esc(what.length ? t("ui.hist.differs", { what: what.join(", ") }) : t("ui.hist.same"))}</p><p class="fine">${esc(t("ui.hist.single"))}</p>` : ""}`;
}

const HIST_W = 700;
const HIST_H = 170;

function histChart(s: HistSegment, i: number, many: boolean): string {
  const p = plot(s);
  const marks = ticks(p.max);
  const top = marks[marks.length - 1];
  const secs = p.duration / 1000;
  const every = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600].find((n) => secs / n <= 7) ?? secs;
  const along = Array.from({ length: Math.floor(secs / every) + 1 }, (_, n) => n * every);
  return `<div class="hchart">${many ? `<b class="hseg">${esc(s.name)}</b>` : ""}
    <div class="hplot" data-hist-plot="${i}" tabindex="0" role="img" aria-label="${esc(t("ui.hist.keys"))}">
      ${marks.map((v) => `<i class="hgrid" style="bottom:${(v / top) * 100}%"><span>${v}</span></i>`).join("")}
      <svg viewBox="0 0 ${HIST_W} ${HIST_H}" preserveAspectRatio="none" aria-hidden="true"><path d="${path(p, top, HIST_W, HIST_H)}"/></svg>
      <i class="hcross" hidden></i><i class="hdot" hidden></i>
    </div>
    <div class="haxis">${along.map((v) => `<span style="left:${(v / secs) * 100}%">${v}</span>`).join("")}</div>
    <div class="hfoot"><span>${esc(t("ui.hist.axis"))}</span><output data-hist-read="${i}"></output></div></div>`;
}

/** The crosshair: the frame under the pointer, or nothing where the report has none; the arrow keys step. */
function bindHistChart(box: HTMLElement, segs: HistSegment[]) {
  box.querySelectorAll<HTMLElement>("[data-hist-plot]").forEach((el) => {
    const i = Number(el.dataset.histPlot);
    const p = plot(segs[i]);
    const top = ticks(p.max).at(-1)!;
    const out = box.querySelector<HTMLElement>(`[data-hist-read="${i}"]`)!;
    const cross = el.querySelector<HTMLElement>(".hcross")!;
    const dot = el.querySelector<HTMLElement>(".hdot")!;
    let at: number | null = null;
    const show = (t0: number, f: Frame | null) => {
      const x = `${((f?.t ?? t0) / p.duration) * 100}%`;
      cross.hidden = false;
      cross.style.left = x;
      dot.hidden = !f;
      if (f) { dot.style.left = x; dot.style.bottom = `${(f.ms / top) * 100}%`; }
      out.textContent = f ? t("ui.hist.read", { secs: (f.t / 1000).toFixed(2), ms: f.ms.toFixed(1) }) : t("ui.hist.read_gap", { secs: (t0 / 1000).toFixed(2) });
    };
    const hide = () => { cross.hidden = dot.hidden = true; out.textContent = ""; at = null; };
    el.onpointermove = (e) => {
      const r = el.getBoundingClientRect();
      const t0 = Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)) * p.duration;
      const f = frameAt(p, t0);
      at = f?.t ?? t0;
      show(t0, f);
    };
    el.onpointerleave = hide;
    el.onblur = hide;
    el.onkeydown = (e) => {
      if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
      e.preventDefault();
      const f = step(p, at, e.key === "ArrowRight" ? 1 : -1);
      if (f) { at = f.t; show(f.t, f); }
    };
  });
}

let histOpening = false;
async function benchHistory() {
  if (modalOpen || histOpening) return;
  histOpening = true;
  let h: History;
  try {
    h = await call<History>("bench_history");
  } catch (e) {
    toast(String(e), true);
    return;
  } finally {
    histOpening = false;
  }
  if (!h.runs.length && !h.unreadable) { toast(t("ui.hist.empty")); return; }
  const kept = new Map<string, HistSegment[]>();
  let picked: HistRun | null = h.runs[0] ?? null;
  let base: HistRun | null = null;
  const chart = (r: HistRun, segs: HistSegment[] | undefined) => !r.hasFrames ? `<p class="fine">${esc(t("ui.hist.no_frames"))}</p>`
    : !segs ? `<div class="hwait"></div>`
    : `<div class="hhead"><b>${esc(t("ui.hist.chart"))}</b><p class="fine">${esc(t("ui.hist.chart_note"))}</p></div>${segs.map((s, i) => histChart(s, i, segs.length > 1)).join("")}<p class="fine">${esc(t("ui.hist.gaps"))}</p>`;
  const detail = (r: HistRun) => {
    const why = [...r.issues.map(histIssue), ...r.reasons];
    const set = Object.entries(r.settings);
    const pc = [r.cpu, r.gpu, r.driver].filter(Boolean).join(" · ");
    return `<div class="bhead"><b>${esc(histWhen(r))}</b>${histBadge(r)}</div>
      <dl class="hmeta"><dt>${esc(t("ui.hist.build"))}</dt><dd>${esc(histBuild(r))}</dd><dt>${esc(t("ui.bench.pc"))}</dt><dd>${esc(pc)}</dd></dl>
      ${why.length ? `<div class="warnbox"><p>${esc(t("ui.hist.why"))}</p><ul class="changes">${why.map((x) => `<li>${esc(x)}</li>`).join("")}</ul></div>` : ""}
      ${histFigures(r, base)}
      ${r.estimated ? `<p class="fine">${esc(t("ui.hist.estimated"))}</p>` : ""}
      ${histCompare(r, h.runs, base)}
      <div class="hbox">${chart(r, kept.get(runId(r)))}</div>
      <div class="hbox"><b>${esc(t("ui.hist.settings"))}</b>${r.playedWith ? `<p class="fine">${esc(r.playedWith)}</p>` : ""}
        ${set.length ? `<dl class="hset" tabindex="0">${set.map(([k, v]) => `<div><dt>${esc(k)}</dt><dd>${esc(v)}</dd></div>`).join("")}</dl>` : r.playedWith ? "" : `<p class="fine">${esc(t("ui.hist.no_settings"))}</p>`}</div>`;
  };
  const notes = [h.reports > h.shown ? t("ui.hist.newest", { shown: h.shown, total: h.reports }) : "", h.unreadable ? tn("ui.hist.unreadable", h.unreadable) : ""].filter(Boolean);
  await modal({
    icon: ICON_HISTORY,
    title: t("ui.hist.title"),
    wide: true,
    body: `${notes.map((n) => `<p class="fine">${esc(n)}</p>`).join("")}<div class="hist"><div class="hlist" role="group" aria-label="${esc(t("ui.hist.list"))}">${h.runs.map((r, i) =>
      `<button type="button" data-hist-run="${i}"><span><b>${esc(histWhen(r))}</b>${histBadge(r)}</span><small>${esc([benchPassName(r.pass), r.fpsAverage === null ? "" : t("ui.bench.fps", { fps: fps1(r.fpsAverage) })].filter(Boolean).join(" · "))}</small></button>`).join("")}</div><div class="hdetail"></div></div>`,
    buttons: [{ id: "close", label: t("ui.dlg.close") }],
    onOpen: (box) => {
      box.classList.add("bench", "history");
      const host = box.querySelector<HTMLElement>(".hdetail")!;
      const show = () => {
        box.querySelectorAll<HTMLElement>("[data-hist-run]").forEach((b, i) => b.setAttribute("aria-pressed", String(h.runs[i] === picked)));
        if (!picked) return;
        const run = picked;
        host.innerHTML = detail(run);
        const segs = kept.get(runId(run));
        if (segs) bindHistChart(host, segs);
        const sel = host.querySelector<HTMLSelectElement>("[data-hist-base]");
        if (sel) sel.onchange = () => {
          base = h.runs.find((r) => runId(r) === sel.value) ?? null;
          show();
          host.querySelector<HTMLElement>("[data-hist-base]")?.focus();
        };
        if (run.hasFrames && !segs) {
          call<HistSegment[]>("bench_history_frames", { report: run.report, pass: run.pass })
            .catch((e) => { toast(String(e), true); return [] as HistSegment[]; })
            .then((got) => { kept.set(runId(run), got); if (picked === run && box.isConnected) show(); });
        }
      };
      box.querySelectorAll<HTMLButtonElement>("[data-hist-run]").forEach((b, i) => (b.onclick = () => { picked = h.runs[i]; base = null; host.scrollTop = 0; show(); }));
      show();
    },
  });
}

function benchAct(a: string) {
  if (a === "start") benchStart();
  else if (a === "stop") benchStop();
  else if (a === "copy") benchCopy();
  else if (a === "folder") openFolder("benchmark");
  else if (a === "history") void benchHistory();
  else if (a === "show") { benchView = true; render(); }
  else if (a === "close") { benchView = false; render(); }
}

/** The Benchmark layer brought in line with the state, and its buttons wired. */
function renderBench() {
  const host = $("#bench");
  const html = benchLayer();
  if (!html) {
    if (host.firstChild) host.innerHTML = "";
    return;
  }
  const fresh = !host.firstElementChild;
  patch(host, html);
  host.querySelectorAll<HTMLButtonElement>("[data-bench]").forEach((b) => (b.onclick = () => benchAct(b.dataset.bench!)));
  const bg = host.querySelector<HTMLElement>("[data-bench-bg]");
  if (bg) bg.onpointerdown = (e) => { if (e.target === bg) benchAct("close"); };
  if (fresh) (host.querySelector<HTMLElement>(".modal.bench") ?? host.querySelector<HTMLElement>(".actions .btn:last-child"))?.focus({ preventScroll: true });
}

/** Where the Benchmark is (a window opened again while it runs), and what it would meet now. */
async function benchSync(first: boolean) {
  const st = await call<BenchState>("bench_state").catch(() => null);
  if (!st) return;
  if (st.check) benchCheck = st.check;
  // Its save is to be downloaded: the catalogue says from where and how large.
  if (st.check?.saveMissing && !cat) void catRead(false);
  if (st.running && !benchProg) benchProg = st.progress ?? { pass: "standard", index: 0, passes: 1, attempt: 1, phase: "copying", secs: 0, measureS: 60 };
  if (!st.running && benchProg && !benchCall) {
    benchProg = null;
    benchStopping = false;
    if (st.last) { benchRep = st.last; benchView = true; }
  }
  if (first && st.last && !benchRep) {
    benchRep = st.last;
    benchView = demo;
  }
  render();
}

// ---- the saves catalogue (see src-tauri/src/savecat.rs) --------------------------------------------------------

interface CatSave { id: string; name: string; description: string; size: number; downloaded: boolean; benchmark: boolean }
interface CatState { status: "ready" | "missing" | "failed"; error: string | null; saves: CatSave[] }
interface SaveProgress { id: string; done: number; size: number }

/** The saves offered for download (null: not read yet). */
let cat: CatState | null = null;
let catReading = false;
/** The read under way, for a caller that needs its answer (Tune's window). */
let catRead_: Promise<void> | null = null;
/** The save being downloaded and how far; the last download that failed, and why. */
let dl: SaveProgress | null = null;
let dlFailed: { id: string; error: string } | null = null;

function catRead(refresh: boolean): Promise<void> {
  if (catRead_) return catRead_;
  catReading = true;
  render();
  catRead_ = (async () => {
    try {
      cat = await call<CatState>("saves_catalogue", { refresh });
    } catch (e) {
      cat = { status: "failed", error: String(e), saves: [] };
    } finally {
      catReading = false;
      catRead_ = null;
      render();
    }
  })();
  return catRead_;
}

/** Downloads the catalogue's save `id` into saves\presets; true once it is there. */
async function catDownload(id: string): Promise<boolean> {
  const e = cat?.saves.find((s) => s.id === id);
  if (dl || !e) return false;
  dl = { id, done: 0, size: e.size };
  dlFailed = null;
  render();
  try {
    cat = await call<CatState>("saves_download", { id });
    toast(t("ui.savecat.done", { name: e.name }));
    return true;
  } catch (err) {
    dlFailed = { id, error: String(err) };
    return false;
  } finally {
    dl = null;
    render();
    // The Benchmark's card: its save may be there now.
    void benchSync(false);
  }
}

async function catRemove(id: string) {
  const e = cat?.saves.find((s) => s.id === id);
  if (!e || dl || modalOpen) return;
  if (!(await ask(t("ui.savecat.remove_ask", { name: e.name }), { title: "ViCity", kind: "warning" }).catch(() => false))) return;
  try {
    cat = await call<CatState>("saves_remove", { id });
    toast(t("ui.savecat.removed", { name: e.name }));
  } catch (err) {
    toast(String(err), true);
  }
  render();
  void benchSync(false);
}

/** A save's Download button with its size; its progress while it downloads; why the last try failed, with Try again. */
function catButton(e: CatSave): string {
  if (dl?.id === e.id) {
    const pct = dl.size ? Math.min(100, (dl.done / dl.size) * 100) : 0;
    return `<div class="dlbar"><span data-dl-pct>${esc(t("ui.savecat.downloading", { pct: Math.floor(pct) }))}</span><div class="track"><i style="--p:${pct.toFixed(1)}%"></i></div></div>`;
  }
  const failed = dlFailed?.id === e.id;
  const label = failed ? t("ui.savecat.retry") : t("ui.savecat.download", { size: size(e.size) });
  return `<button class="btn sm acc" data-cat-dl="${esc(e.id)}" ${dl ? "disabled" : ""}>${esc(label)}</button>${failed ? `<p class="bproblem">${esc(t("ui.savecat.failed", { error: dlFailed!.error }))}</p>` : ""}`;
}

/** Why no save is listed: still reading, offline (with Try again) or nothing published yet. Empty with a list. */
function catStatus(): string {
  if (!cat || catReading) return `<p class="fine">${esc(t("ui.savecat.reading"))}</p>`;
  if (cat.status === "failed") return `<p class="bproblem" title="${esc(cat.error ?? "")}">${esc(t("ui.savecat.offline"))}</p><button class="btn sm" data-cat-retry>${esc(t("ui.savecat.retry"))}</button>`;
  if (cat.status === "missing") return `<p class="fine">${esc(t("ui.savecat.none"))}</p><button class="btn sm" data-cat-retry>${esc(t("ui.savecat.retry"))}</button>`;
  return "";
}

/** The Saves page's list of the saves to download: each with Download, or Downloaded and Remove. */
function catCard(i: number): string {
  const rows = cat?.status === "ready" && !catReading
    ? cat.saves.map((e) => `<div class="catrow"><div class="catname"><b>${esc(e.name)}${e.benchmark ? ` <span class="bbadge ok">${esc(t("ui.savecat.benchmark"))}</span>` : ""}</b><small>${esc(e.description || size(e.size))}</small></div>
        <div class="catact">${e.downloaded ? `<span class="fine">${esc(t("ui.savecat.downloaded"))}</span><button class="btn sm" data-cat-rm="${esc(e.id)}" ${dl ? "disabled" : ""}>${esc(t("ui.savecat.remove"))}</button>` : catButton(e)}</div></div>`).join("")
    : "";
  return `<section class="card reveal" style="--i:${i}"><div class="ch"><div><h2>${esc(t("ui.savecat.title"))}</h2><p class="desc">${esc(t("ui.savecat.desc"))}</p></div></div>
    ${catStatus()}${rows ? `<div class="catlist">${rows}</div>` : ""}</section>`;
}

/** The dev preview's catalogue (`?demo=bench-nosave` shows the Benchmark's card without its save). */
// i18n-ignore-start: made-up data of the dev preview
function demoCat(done = false): CatState {
  return {
    status: "ready", error: null, saves: [
      { id: "chapter-3-car-service", name: "Chapter 3: Car Service", description: "The Benchmark's save: chapter 3, at the mission Car Service.", size: 6_200_000, downloaded: done || demoState !== "bench-nosave", benchmark: true },
      { id: "prologue", name: "Prologue", description: "The start of the story.", size: 1_850_000, downloaded: false, benchmark: false },
    ],
  };
}
// i18n-ignore-end

/** A made-up answer for the dev preview (`?demo=bench-done`). */
// i18n-ignore-start: made-up data of the dev preview
function demoBench(): BenchReport {
  const f: BenchFigures = {
    verdict: "PASS", reasons: [], seconds: 60, frames: 3336, fps_average: 55.9, fps_median: 55.6, low_1pct: 43.0, low_01pct: 38.2,
    ms_p99: 23.3, longest_ms: 61.4, over_50: 1, over_100: 0, bound: "gpu", card_busy_pct: 97, gpu_ms: 16.4, frame_ms: 18.0,
    ms_p50: 18.0, ms_p95: 21.1, within_60hz_pct: 31.5, gpu_3d_pct: 96,
    busiest_thread: "thread 4242", busiest_thread_pct: 62, vram_mb: 9800, ram_mb: 7100, device_lost: false, crashed: false,
    shader_seconds: 0, touched: false, exit: "0x00000000 (exited normally)",
  };
  return {
    passes: [
      { pass: "standard", comparable: true, issues: [], attempts: 1, playedWith: "High end | Series X, 1080p, FSR Quality, Uncapped fps, smooth compiles", settings: [], figures: f, failed: null },
      { pass: "yours", comparable: false, issues: ["shaders"], attempts: 2, playedWith: "Ultra | Series X, 1080p, Native, Uncapped fps", settings: [], figures: { ...f, frames: 3048, fps_average: 50.8, fps_median: 51.3, low_1pct: 39.1, low_01pct: 32.6, ms_p50: 19.5, ms_p95: 22.8, ms_p99: 25.6, within_60hz_pct: 12.7, shader_seconds: 4 }, failed: null },
    ],
    pc: { cpu: "AMD Ryzen 7 9800X3D 8-Core Processor", logical_processors: 16, gpu: "AMD Radeon RX 9070 XT", gpu_memory_gb: 16, driver: "32.0.21025.10016", ram_gb: 32, windows: "10.0.26300.0", display: "2560x1440 165 Hz" },
    version: "2026.12.11.2", stopped: false, restoreProblems: [], notWritten: null, text: "ViCity Benchmark 2026.12.11.2", dir: "",
  };
}
/** Made-up reports for the preview: a pair to compare, a rejected run and one with a summary only. */
function demoHistory(): History {
  const run: HistRun = {
    report: "20261220-101500", pass: "standard", made: "2026-12-20T10:15:00Z", version: "2026.12.12.1", engine: "a1".repeat(32),
    cpu: "AMD Ryzen 7 9800X3D 8-Core Processor", gpu: "AMD Radeon RX 9070 XT", driver: "32.0.21025.10016", scenario: "c3",
    playedWith: "High end | Series X, 1080p, FSR Quality, Uncapped fps", settings: { Profile: "High end", Resolution: "1080p", Upscaler: "FSR", FrameRate: "Uncapped" },
    fpsAverage: 55.9, low1pct: 43, msP99: 23.3, estimated: false, state: "comparable", issues: [], reasons: [], hasFrames: true,
  };
  return { reports: 4, shown: 4, unreadable: 0, runs: [
    { ...run, report: "20261221-184000", made: "2026-12-21T18:40:00Z", version: "2026.12.20.2", engine: "b2".repeat(32), fpsAverage: 57.4, low1pct: 44.1, msP99: 22.7 },
    { ...run, report: "20261221-120500", made: "2026-12-21T12:05:00Z", fpsAverage: 41.2, low1pct: 24, msP99: 41.7, state: "rejected", issues: [{ code: "shaders", text: "" }] },
    run,
    { ...run, report: "20261211-090000", made: "2026-12-11T09:00:00Z", msP99: null, settings: {}, state: "summary", hasFrames: false },
  ] };
}
function demoFrames(report: string): HistSegment[] {
  const mean = report === "20261221-120500" ? 24 : 17.6;
  const rows: HistRow[] = Array.from({ length: 60 }, (_, s) => {
    const n = Math.round(1000 / mean);
    const raw = Array.from({ length: n }, (_, i) => mean + 2 * Math.sin(s / 5) + 1.5 * Math.sin(i * 7.3 + s) + (s === 22 && i === 9 ? 18 : 0));
    const sum = raw.reduce((a, b) => a + b, 0);
    return { from: s * 1000, to: (s + 1) * 1000, us: s === 0 || s === 59 || s === 37 || s === 38 ? null : raw.map((v) => Math.round((v / sum) * 1e6)) };
  });
  return [{ name: "spin", durationMs: 60000, rows }];
}
// i18n-ignore-end

// ---- shell ------------------------------------------------------------------------

const NAV = [
  { id: "play", name: () => t("ui.nav.play"), icon: '<path d="M3 10.5L12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6h-6v6H4a1 1 0 0 1-1-1z"/>' },
  { id: "graphics", name: () => t("ui.nav.graphics"), icon: '<rect x="3" y="4" width="18" height="13" rx="2"/><path d="M8 21h8M12 17v4"/>' },
  { id: "performance", name: () => t("ui.nav.performance"), icon: '<path d="M4 6h10M18 6h2M4 12h4M12 12h8M4 18h12"/><circle cx="16" cy="6" r="2"/><circle cx="10" cy="12" r="2"/><circle cx="18" cy="18" r="2"/>' },
  { id: "saves", name: () => t("ui.nav.saves"), icon: '<path d="M5 3h11l3 3v13a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z"/><path d="M7 3v5h8V3M7 21v-7h10v7"/>' },
  { id: "mods", name: () => t("ui.nav.mods"), icon: '<path d="M10 3h4v3a2 2 0 1 0 4 0V3h3v7h-3a2 2 0 1 0 0 4h3v7h-7v-3a2 2 0 1 0-4 0v3H3v-7h3a2 2 0 1 0 0-4H3V3z"/>' },
  { id: "system", name: () => t("ui.nav.system"), icon: '<rect x="4" y="4" width="16" height="16" rx="2"/><rect x="9" y="9" width="6" height="6"/><path d="M9 1v3M15 1v3M9 20v3M15 20v3M20 9h3M20 14h3M1 9h3M1 14h3"/>' },
  { id: "setup", name: () => t("ui.nav.setup"), icon: '<path d="M3 12h4l3-8 4 16 3-8h4"/>' },
  { id: "tools", name: () => t("ui.nav.tools"), icon: '<path d="M14.7 6.3a4 4 0 0 0-5.4 5.4L3 18l3 3 6.3-6.3a4 4 0 0 0 5.4-5.4l-2.6 2.6-2.4-.6-.6-2.4z"/>' },
];

/** Only an explicit choice in a selector edits a value. Enter navigates. */
async function searchSettings() {
  if (modalOpen || tuneView || benchView) return;
  const items: SearchEntry[] = PAGES.flatMap((p) => p.groups.flatMap((g) =>
    g.rows.filter((s) => !s.when || s.when(ctx())).map((s) => ({
      page: p.id, key: s.key, label: labelOf(s.key), keywords: s.choices?.join(" "),
      path: `${t(`page.${p.id}.title`)} › ${t(`group.${g.id}`)}`,
    }))));
  for (const [key, label] of [["profiles", t("ui.play.profile.title")], ["cache", t("ui.cache.title")],
    ["game", t("ui.play.game.title")], ["tune", t("ui.tune.title")], ["bench", t("ui.bench.title")]]) {
    const dest = key === "profiles" ? "graphics" : key === "game" ? "system" : "performance";
    items.push({ page: dest, key, label, path: t(`ui.nav.${dest}`) });
  }
  items.push({ page: "system", key: "controls-guide", label: t("ui.tools.controls.title"),
    path: t("group.window-and-controls"),
    keywords: guides.controls.flatMap(guideRows).flat().map(text => binding(text, true)).concat(mouseNames()).join(" "),
  });
  items.push({ page: "setup", key: "hags", label: t("pcsetup.hags.title"), path: t("ui.nav.setup") });
  if (boot.rootOk) for (const d of DOWNLOADS) {
    items.push({ page: "tools", key: "addon-" + d.id, label: d.title(), path: `${t("ui.nav.tools")} › ${t("ui.downloads.title")}` });
  }
  for (const key of toolSections()) items.push({
    page: "tools", key, label: t(`ui.${key}.title`), path: t("ui.nav.tools"),
    keywords: key === "look" ? LOOKS.map(l => l.name() + " " + l.id).join(" ") : undefined,
  });
  for (const tab of NAV) items.push({ page: tab.id, key: "nav-" + tab.id, label: tab.name(), path: "ViCity" });
  for (const o of options) items.push({ page: "system", key: o.key, label: optionText(o.label),
    path: `${t("group.arguments")} › ${optionText(o.group)}` });
  for (const key of engineKeys()) items.push({ page: "system", key, label: key, path: t("group.arguments") });
  const quickRank = (item: SearchEntry) => {
    const i = quickKeys.indexOf(item.key === "profiles" ? "Profile" : item.key);
    return i < 0 ? quickKeys.length : i;
  };
  items.sort((a,b) => quickRank(a) - quickRank(b));
  const find = searchIndex(items);
  const suggestions = items.flatMap((item, i) => quickRank(item) < quickKeys.length ||
    ["bench", "cache", "hags", "game", "Extra"].includes(item.key) ? [i] : []);
  const inline = (item: SearchEntry, i: number) => {
    const setting = item.key === "profiles" ? profileSetting : findSetting(item.key);
    if (!setting?.choices || setting.key === "Language") return ARROW;
    const k = setting.key;
    const raw = overrides(values.Extra);
    const conflict = linkedSettings[k]?.find(name => raw.has("VICITY_" + name));
    if (conflict) return `<button type="button" class="link search-override" data-raw title="${esc(conflict)}">${esc(labelOf("Extra"))}${ARROW}</button>`;
    const cur = unstar(values[k] ?? "");
    const choices = setting.choices.includes(cur) ? setting.choices : [cur, ...setting.choices];
    return `<select data-result="${i}" data-edit="${k}" aria-label="${esc(item.label)}">${choices.map(c =>
      `<option value="${esc(c)}" ${c === cur ? "selected" : ""}>${esc(optLabel(setting,c))}</option>`).join("")}</select>`;
  };
  const scopes = [{ id: "", name: () => t("ui.discover.all") },
    ...NAV.filter(tab => ["graphics", "performance", "system", "tools"].includes(tab.id))];
  const result = await modal({
    title: t("ui.search.title"), buttons: [{ id: "cancel", label: t("ui.dlg.close") }],
    body: `<div class="finder-field">${ICON_SEARCH}<input class="text wide" type="search" aria-labelledby="m-title"
      placeholder="${esc(t("ui.search.title"))}" spellcheck="false" autocomplete="off" aria-controls="finder-list">
      <span class="find-count" role="status"></span></div>
      <div class="find-scopes">${scopes.map(scope =>
        `<button type="button" aria-pressed="${!scope.id}" data-scope="${scope.id}">${esc(scope.name())}</button>`
      ).join("")}</div>
      <div class="results" id="finder-list"></div>
      <div class="find-help">${keycap("Up")}${keycap("Down")}${keycap("Enter")} ${esc(t("ui.common.open"))}${keycap("Esc")} ${esc(t("ui.dlg.close"))}</div>`,
    onOpen: (box, close) => {
      const field = $<HTMLInputElement>("input", box);
      const list = $(".results", box);
      const count = $(".find-count", box);
      let active = 0, matches: number[] = [];
      let scope = "";
      const move = (n: number) => {
        if (!matches.length) return;
        active = (n + matches.length) % matches.length;
        list.querySelector(".current")?.classList.remove("current");
        const hit = list.children[active] as HTMLElement;
        hit.classList.add("current");
        field.setAttribute("aria-activedescendant", hit.id);
        hit.scrollIntoView({ block: "nearest" });
      };
      const paint = () => {
        matches = field.value.trim() || scope ? find(field.value) : suggestions;
        if (scope) matches = matches.filter(i => items[i].page === scope && !items[i].key.startsWith("nav-"));
        count.textContent = num(matches.length);
        field.removeAttribute("aria-activedescendant");
        list.innerHTML = matches.map((i, order) => {
          const item = items[i];
          const icon = NAV.find(n => n.id === item.page)!.icon;
          return `<div class="find-hit" id="find-${i}" style="--order:${Math.min(order, 5)}">
            <button type="button" data-found="${i}">${svg(icon)}<span><b>${shortcuts(item.label)}</b><small>${esc(item.path)}</small></span></button>
            <div class="find-value">${inline(item, i)}</div></div>`;
        }).join("") || `<p role="status">${esc(t("ui.search.none"))}</p>`;
        list.scrollTop = 0;
        move(0);
      };
      list.onclick = e => {
        const target = e.target as HTMLElement;
        if (target.closest("select")) return;
        if (target.closest("[data-raw]")) return close(String(items.findIndex(x => x.key === "Extra")));
        const link = target.closest(".find-hit")?.querySelector<HTMLButtonElement>("[data-found]");
        if (link) close(link.dataset.found!);
      };
      list.onchange = e => {
        const sel = e.target;
        if (!(sel instanceof HTMLSelectElement) || !sel.dataset.edit) return;
        set(sel.dataset.edit, sel.value);
        render();
        // Re-evaluate inherited display values after a profile or output edit.
        for (const other of list.querySelectorAll<HTMLSelectElement>("select[data-result]")) {
          if (other === sel) continue;
          const i = Number(other.dataset.result);
          other.parentElement!.innerHTML = inline(items[i], i);
        }
        if (!reduced) sel.animate([{ borderColor: "var(--acc)" }, { borderColor: "var(--edge-hi)" }], { duration: 540 });
      };
      const filters = box.querySelectorAll<HTMLButtonElement>("[data-scope]");
      for (const button of filters) button.onclick = () => {
        scope = button.dataset.scope!;
        for (const filter of filters) filter.setAttribute("aria-pressed", String(filter === button));
        paint();
        field.focus();
      };
      field.oninput = paint;
      field.onkeydown = e => {
        if (e.isComposing || !matches.length) return;
        if (e.key === "PageDown" || e.key === "PageUp") {
          e.preventDefault();
          move(Math.max(0, Math.min(matches.length - 1, active + (e.key === "PageDown" ? 6 : -6))));
          return;
        }
        if (e.key === "Enter") { e.preventDefault(); close(String(matches[active])); }
        else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          e.preventDefault();
          move(active + (e.key === "ArrowDown" ? 1 : -1));
        }
      };
      paint();
    },
  });
  if (result === null || result === "cancel") return;
  const target = items[Number(result)];
  if (target.key === "controls-guide") return controlsGuide();
  go(target.page);
  if (target.key.startsWith("nav-")) return;
  if (target.key === "hags" && !checks) { pendingCheck = true; return; }
  jumpTo(target.key);
}

let pendingCheck = false;
function jumpTo(key: string) {
  const option = options.find(o => o.key === key);
  if (option) { argFilter = ""; argGroup = "all"; }
  const other = key.startsWith("VICITY_") && !option && engineKeys().includes(key);
  if (other) { argFilter = key; argGroup = "other"; }
  const groupKey = option || other ? "arguments" : key === "profiles" ? "preset" : key === "game" ? "window-and-controls" : key;
  for (const p of PAGES) {
    const group = p.groups.find((g) => g.id === groupKey || g.rows.some((r) => r.key === groupKey));
    if (!group) continue;
    if (page === "tools" && toolSections().includes(key)) break;
    if (p.id !== page) go(p.id);
    else if (option || other) render();
    break;
  }
  const section = document.querySelector<HTMLElement>(`.chk[data-k="${key}"], [data-section="${key}"], [data-setting="${key}"], [data-anchor="${key}"]`);
  if (!section) return;
  if (key === "Extra") section.closest("details")?.setAttribute("open", "");
  const row = section.hasAttribute("data-setting");
  const focus = section.querySelector<HTMLElement>(row ? "[data-override], .rc :is(input, button.on, button.dd)" : "h2"); // i18n-ignore: CSS selector
  if (focus?.tagName === "H2") focus.tabIndex = -1;
  focus?.focus({ preventScroll: true });
  revealSection(section, row);
  if (!reduced) section.animate([{ backgroundColor: "color-mix(in srgb, var(--acc) 18%, var(--field))" }, {}], { duration: 1100 });
}

function shell() {
  const hw = boot.hardware;
  // Keep the full manufacturer strings in the tooltip.
  const cpu = hw.cpu.replace(/\((?:R|TM)\)|[®™]/gi, "").replace(/(?:\s+\d+-Core)?\s+Processor\s*$/i, "")
    .replace(/\s+CPU\s+@.*$/i, "").replace(/\s+/g, " ").trim();
  const vram = hw.vramGb ? t("ui.switches.vram", { gb: hw.vramGb }) : t("ui.switches.vram_unknown");
  const ram = hw.ramGb ? `${hw.ramGb} GB RAM` : ""; // i18n-ignore: units
  $("#app").innerHTML = `
  <header class="bar" data-tauri-drag-region>
    <div class="brand" data-tauri-drag-region>${logo("bar")}ViCity</div>
    <span class="spacer" data-tauri-drag-region></span>
    <button class="theme-switch" id="theme-switch" title="${esc(t("ui.look.title"))}" aria-haspopup="dialog"><i aria-hidden="true"></i><span id="theme-name"></span>${CHEVRON}</button>
    <button class="search" id="search" aria-keyshortcuts="Control+k Meta+k" aria-label="${esc(t("ui.search.title"))}" title="${esc(t("ui.search.title"))}">${ICON_SEARCH}<span>${esc(t("ui.search.title"))}</span><span class="search-keys">${keycap(navigator.platform.startsWith("Mac") ? "Command" : "Ctrl")} ${keycap("K")}</span></button>
    <div class="win">
      <button id="w-min" title="${esc(t("ui.win.minimize"))}"><svg viewBox="0 0 12 12"><path d="M2 6h8"/></svg></button>
      <button id="w-max" title="${esc(t("ui.win.maximize"))}"><svg viewBox="0 0 12 12"><rect x="2.5" y="2.5" width="7" height="7" rx="1"/></svg></button>
      <button id="w-close" class="x" title="${esc(t("ui.win.close"))}"><svg viewBox="0 0 12 12"><path d="M3 3l6 6M9 3l-6 6"/></svg></button>
    </div>
  </header>
    <nav class="rail">
      ${NAV.map((n, i) => `${i === 3 || i === 5 ? "<hr>" : ""}<button class="nav" data-page="${n.id}" data-tip="@page-${i}" aria-label="${esc(n.name())}" aria-keyshortcuts="${i+1}"><svg viewBox="0 0 24 24">${n.icon}</svg><span>${esc(n.name())}</span></button>`).join("")}
    </nav>
  ${ribbon()}
  <main id="main"></main>
  <footer>
    ${hw.gpu || cpu ? `<button class="hardware" id="hardware" title="${esc([hw.gpu, vram, hw.cpu, ram].filter(Boolean).join(" · "))}">
      ${hw.gpu ? `<span class="chip"><svg viewBox="0 0 24 24">${NAV[1].icon}</svg><b>${esc(hw.gpu)}</b><small>${esc(vram)}</small></span>` : ""}
      ${cpu ? `<span class="chip"><svg viewBox="0 0 24 24">${NAV[5].icon}</svg><b>${esc(cpu)}</b>${ram ? `<small>${esc(ram)}</small>` : ""}</span>` : ""}
    </button>` : ""}
    <div id="launch"></div>
  </footer>
  <div id="transfer" hidden></div>
  <div class="toast" id="toast" role="status"></div>
  <div id="tune"></div>
  <div id="bench"></div>
  <div id="layer"></div>`;
  $("#theme-switch").onclick = () => void modal({
    title: t("ui.look.title"), body: lookPicker(), onOpen: bindLooks,
    buttons: [{ id: "close", label: t("ui.dlg.close") }],
  });
  $("#search").onclick = searchSettings;
  if (hw.gpu || cpu) $("#hardware").onclick = () => go("setup");
  $("#w-min").onclick = () => nativeWindow && getCurrentWindow().minimize();
  $("#w-max").onclick = () => nativeWindow && getCurrentWindow().toggleMaximize();
  $("#w-close").onclick = async () => {
    if ((transfer || (fetchingWhat && !removing)) && !(await ask(t("ui.downloads.close_ask"), { title: "ViCity", kind: "warning" }).catch(() => false))) return;
    // Closing ends a compile that runs (else vicity-engine.exe would go on with no window): asked first.
    if (compiling && !(await ask(t("ui.win.compile_ask"), { title: "ViCity", kind: "warning" }).catch(() => false))) return;
    if (updStep && !(await ask(t("ui.win.update_ask"), { title: "ViCity", kind: "warning" }).catch(() => false))) return;
    // Closing stops Tune first: its game closes and everything is put back, then the launcher closes.
    if (tuneProg) {
      if (!(await ask(t("ui.tune.close_ask"), { title: "ViCity", kind: "warning" }).catch(() => false))) return;
      tuneStopping = true;
      render();
    }
    if (benchProg) {
      if (!(await ask(t("ui.bench.close_ask"), { title: "ViCity", kind: "warning" }).catch(() => false))) return;
      benchStopping = true;
      render();
    }
    await flush();
    if (nativeWindow) getCurrentWindow().close();
  };
  document.querySelectorAll<HTMLButtonElement>(".nav").forEach((b) => (b.onclick = () => go(b.dataset.page!)));

  // The footer's community buttons and Check updates (Play has its own handler).
  $("#launch").addEventListener("click", (e) => {
    const b = (e.target as Element).closest<HTMLButtonElement>("[data-link], [data-rail-upd], [data-upd]");
    if (!b || b.disabled) return;
    if (b.dataset.link) setupLink(b.dataset.link);
    else if (b.dataset.upd === "page") openRelease();
    else checkUpdates("footer");
  });
  bindDepth($("#main"));
  $("#main").addEventListener("scrollend", () => {
    if (sectionGoal && Math.abs($("#main").scrollTop - sectionGoal.top) >= 1) sectionGoal = null;
  });
  $("#main").addEventListener("scroll", () => { closeMenu(); hideTip(true); updateDock(); followSection(); if (transfer) positionTransfer(); }, { passive: true });
  paintLook();
}

// ---- rendering: the page is rebuilt as text and the live DOM brought in line with it,
// so what stays stays (its CSS transitions run) and only what is new animates in.

function morph(from: Node, to: Node) {
  const fe = from as Element;
  const te = to as Element;
  if (from.nodeType !== to.nodeType || from.nodeName !== to.nodeName || (from.nodeType === 1 && fe.getAttribute("data-k") !== te.getAttribute("data-k"))) {
    from.parentNode!.replaceChild(to, from);
    return;
  }
  if (from.nodeType !== 1) {
    if (from.nodeValue !== to.nodeValue) from.nodeValue = to.nodeValue;
    return;
  }
  // A slider being dragged keeps its place and its label until it is let go.
  if (fe.id === "engine-keys") return; // Filtered rows are patched in bindArguments.
  if (fe instanceof HTMLDetailsElement && fe.open) te.setAttribute("open", "");
  if (fe.classList.contains("slider") && fe.contains(document.activeElement)) return;
  for (const a of [...fe.attributes]) if (!te.hasAttribute(a.name)) fe.removeAttribute(a.name);
  for (const a of [...te.attributes]) if (fe.getAttribute(a.name) !== a.value) fe.setAttribute(a.name, a.value);
  // A text box being typed in keeps what is typed.
  if (fe instanceof HTMLInputElement && !fe.closest(".custom-pair") && fe !== document.activeElement && fe.value !== (te as HTMLInputElement).value) fe.value = (te as HTMLInputElement).value;
  const a = [...from.childNodes];
  const b = [...to.childNodes];
  b.forEach((n, i) => (i < a.length ? morph(a[i], n) : from.appendChild(n)));
  for (let i = b.length; i < a.length; i++) from.removeChild(a[i]);
}

function patch(host: HTMLElement, html: string) {
  if (!host.firstElementChild) {
    host.innerHTML = html;
    return;
  }
  const t = document.createElement("div");
  t.innerHTML = html;
  morph(host.firstElementChild, t.firstElementChild!);
}

let shownPage = "";
let entering = false;
let entryTimer = 0;

function render() {
  document.querySelectorAll<HTMLButtonElement>(".nav").forEach((b) => {
    b.classList.toggle("on", b.dataset.page === page);
    if (b.dataset.page === page) b.setAttribute("aria-current", "page");
    else b.removeAttribute("aria-current");
    // A newer release: a dot on Tools until it is installed.
    b.classList.toggle("news", b.dataset.page === "tools" && !!upd?.newer);
  });
  patch($("#launch"), launch());
  const m = $("#main");
  const fresh = shownPage !== page || !m.firstElementChild;
  if (fresh) {
    const index = NAV.findIndex(n => n.id === page);
    m.dataset.tab = page;
    $(".ribbon").style.setProperty("--shift", `${index * 4 - 20}%`);
    m.style.setProperty("--from", index < NAV.findIndex(n => n.id === shownPage) ? "-1" : "1");
    shownPage = page;
    closeMenu();
    hideTip(true);
    entering = !reduced;
    // A background webview can suspend the animation clock mid-transition.
    // Always settle the current page, even if animationend never fires.
    window.clearTimeout(entryTimer);
    entryTimer = window.setTimeout(() => {
      entering = false;
      m.firstElementChild?.classList.remove("enter");
    }, 1100);
  }
  const body = page === "play" ? playPage() : page === "tools" ? toolsPage() : page === "saves" ? savesPage() : page === "setup" ? setupPage() : page === "mods" ? modsPage() : settingsPage(page);
  // The page-enter animation runs once; a render while it runs keeps the class so it is not cut short.
  const html = `<div class="page ${entering ? "enter" : ""}">${body}</div>`;
  if (fresh) {
    sectionGoal = null;
    m.innerHTML = html;
    m.scrollTop = 0;
  } else patch(m, html);
  // The tip's row may have been rebuilt, or its button be something else now (Play turned Preparing).
  if (tip && (!tip.for.isConnected || !tip.for.hasAttribute("data-tip"))) hideTip(true);
  wire(m);
  document.querySelectorAll<HTMLButtonElement>(".launch .play, .hero .play").forEach((b) => { // i18n-ignore: selector
    b.onclick = b.hasAttribute("data-pick") ? pickFolder : doPlay;
  });
  updateDock();
  paintTransfer();
  markSection();
  renderTune();
  renderBench();
}

// Once Play has scrolled out of view, its compact version is available in the footer.
function updateDock() {
  const scene = document.querySelector<HTMLElement>(".hero :is(.play,.compile-action)"); // i18n-ignore: CSS selector
  const inScene = !!scene && scene.getBoundingClientRect().bottom > $("#main").getBoundingClientRect().top;
  $("#launch").classList.toggle("in-scene", inScene);
}

/** The ambient motion rests while the game runs or the window is not in front (it costs GPU time). */
function rest() {
  // The compile takes every CPU core: the window keeps still meanwhile, too.
  document.documentElement.classList.toggle("idle", running || !!compiling || document.hidden || !document.hasFocus());
}

function go(id: string) {
  if (id === page) return;
  page = id;
  // Before the first draw: the page never shows the last visit's read of the install (Discover's read starts here,
  // not after the list).
  if (id === "mods") loadMods();
  render();
  if (id === "saves") {
    loadSaves();
    if (!cat) void catRead(false);
  }
  if (id === "setup") loadChecks();
  if (id === "tools") loadDownloads();
}

function wire(m: HTMLElement) {
  bindArguments(m);
  m.querySelectorAll<HTMLButtonElement>("[data-group]").forEach((b) => (b.onclick = () => {
    scrollSection(b.dataset.group!);
  }));
  m.querySelectorAll<HTMLButtonElement>("[data-jump]").forEach((b) => (b.onclick = () => jumpTo(b.dataset.jump!)));
  m.querySelectorAll<HTMLButtonElement>("[data-slots]").forEach((b) => (b.onclick = () => { slotsOpen = !slotsOpen; render(); }));
  m.querySelectorAll<HTMLButtonElement>("[data-ultra]").forEach((b) => (b.onclick = applyUltra));
  m.querySelectorAll<HTMLElement>(".seg").forEach((seg) =>
    seg.querySelectorAll<HTMLButtonElement>("button").forEach((b) => (b.onclick = () => { set(seg.dataset.key!, b.dataset.v!); render(); })),
  );
  m.querySelectorAll<HTMLButtonElement>("[data-dd]").forEach((b) => {
    b.onclick = () => openMenu(b);
    b.onkeydown = (e) => { if (!menu && (e.key === "ArrowDown" || e.key === "ArrowUp")) { e.preventDefault(); e.stopPropagation(); openMenu(b); } };
  });
  m.querySelectorAll<HTMLInputElement>("input[type=range]").forEach((r) => {
    const s = findSetting(r.dataset.key!)!;
    r.oninput = () => {
      r.style.setProperty("--p", `${(+r.value / (s.choices!.length - 1)) * 100}%`);
      r.nextElementSibling!.textContent = optLabel(s, s.choices![+r.value]);
    };
    r.onchange = () => { set(s.key, s.choices![+r.value]); render(); };
  });
  m.querySelectorAll<HTMLInputElement>("input.text").forEach((t) => (t.onchange = () => { set(t.dataset.key!, t.value.trim()); render(); }));
  m.querySelectorAll<HTMLButtonElement>("[data-profile]").forEach((b) => (b.onclick = () => { set("Profile", b.dataset.profile!); render(); }));
  m.querySelectorAll<HTMLButtonElement>("[data-output]").forEach((b) => (b.onclick = () => {
    for (const [k, v] of Object.entries(outputPatch(values, b.dataset.output!))) set(k, v);
    render();
  }));
  m.querySelectorAll<HTMLButtonElement>("[data-open]").forEach((b) => (b.onclick = () => openFolder(b.dataset.open!)));
  m.querySelectorAll<HTMLButtonElement>("[data-rec]").forEach((b) => (b.onclick = () => recAct(b.dataset.rec!)));
  m.querySelectorAll<HTMLButtonElement>("[data-compile]").forEach((b) => (b.onclick = () => compileShaders(b.dataset.compile === "1")));
  m.querySelectorAll<HTMLButtonElement>("[data-stop-compile]").forEach((b) => (b.onclick = stopCompile));
  m.querySelectorAll<HTMLButtonElement>("[data-act]").forEach((b) => (b.onclick = () => act(b.dataset.act!)));
  m.querySelectorAll<HTMLButtonElement>("[data-pick]").forEach((b) => (b.onclick = pickFolder));
  m.querySelectorAll<HTMLButtonElement>("[data-files]").forEach((b) => (b.onclick = () => (b.dataset.files === "stop" ? stopFullCheck() : fullFilesCheck())));
  m.querySelectorAll<HTMLButtonElement>("[data-cat-dl]").forEach((b) => (b.onclick = () => void catDownload(b.dataset.catDl!)));
  m.querySelectorAll<HTMLButtonElement>("[data-cat-rm]").forEach((b) => (b.onclick = () => void catRemove(b.dataset.catRm!)));
  m.querySelectorAll<HTMLButtonElement>("[data-cat-retry]").forEach((b) => (b.onclick = () => void catRead(true)));
  m.querySelectorAll<HTMLButtonElement>("[data-older-cmp]").forEach((b) => (b.onclick = () => {
    const [kind, ...id] = b.dataset.olderCmp!.split(":");
    if (kind === "own" || kind === "play") void safeCompare(kind, id.join(":"));
  }));
  m.querySelectorAll<HTMLButtonElement>("[data-older-open]").forEach((b) => (b.onclick = () => void openOlder(b.dataset.olderOpen!)));
  m.querySelectorAll<HTMLButtonElement>("[data-safe]").forEach((b) => (b.onclick = () => void safeAct(b.dataset.safe!)));
  m.querySelectorAll<HTMLButtonElement>("[data-safe-cmp]").forEach((b) => (b.onclick = () => void safeCompare("backup", b.dataset.safeCmp!)));
  if (page === "mods") bindCatalog(m);
  m.querySelectorAll<HTMLButtonElement>("[data-mods]").forEach((b) => (b.onclick = () => modsAct(b.dataset.mods!)));
  m.querySelectorAll<HTMLButtonElement>("[data-mod-sw]").forEach((b) => (b.onclick = () => modToggle(b.dataset.modSw!)));
  m.querySelectorAll<HTMLButtonElement>("[data-mod-rm]").forEach((b) => (b.onclick = () => modRemove(b.dataset.modRm!)));
  // The info mark opens and closes its explanation on a click or a tap, too.
  m.querySelectorAll<HTMLButtonElement>(".info").forEach((b) => (b.onclick = () => {
    const t = b.closest<HTMLElement>("[data-tip]");
    if (!t) return;
    if (tip?.for === t) hideTip();
    else showTip(t);
  }));
  m.querySelectorAll<HTMLButtonElement>("[data-upd]").forEach((b) => (b.onclick = () => {
    const a = b.dataset.upd;
    if (a === "check") checkUpdates("tools");
    else if (a === "install") installUpdate();
    else if (a === "back") goBack();
    else if (a === "page") openRelease();
  }));
  m.querySelectorAll<HTMLButtonElement>("[data-setup-link]").forEach((b) => (b.onclick = () => setupLink(b.dataset.setupLink!)));
  m.querySelectorAll<HTMLButtonElement>("[data-setup-fix]").forEach((b) => (b.onclick = () => setupFix(b.dataset.setupFix!)));
  m.querySelectorAll<HTMLButtonElement>("[data-setup-run]").forEach((b) => (b.onclick = () => loadChecks()));
  m.querySelectorAll<HTMLButtonElement>("[data-pslot]").forEach((b) => (b.onclick = () => slotAct(b.dataset.pslot!)));
  m.querySelectorAll<HTMLButtonElement>("[data-set]").forEach((b) => (b.onclick = () => {
    const a = b.dataset.set;
    if (a === "export") exportSettings();
    else if (a === "import") importSettings();
    else if (a === "resetall") resetAllSettings();
    else if (a === "resetgame") resetGameSettings();
  }));
  m.querySelectorAll<HTMLButtonElement>("[data-cachedir]").forEach((b) => (b.onclick = moveCache));
  m.querySelectorAll<HTMLButtonElement>("[data-dl]").forEach(b => b.onclick = () => getDownload(b.dataset.dl as Addon));
  m.querySelectorAll<HTMLButtonElement>("[data-uninstall]").forEach(b => b.onclick = () => getDownload(b.dataset.uninstall as Addon, true));
  m.querySelectorAll<HTMLButtonElement>("[data-manual]").forEach(b => b.onclick = () => setupLink("download:" + b.dataset.manual));
  bindLooks(m);
  m.querySelectorAll<HTMLButtonElement>("[data-tune]").forEach((b) => (b.onclick = () => tuneAct(b.dataset.tune!)));
  m.querySelectorAll<HTMLButtonElement>("[data-tune-fps]").forEach((b) => (b.onclick = () => { tuneTarget = b.dataset.tuneFps!; render(); }));
  m.querySelectorAll<HTMLButtonElement>("[data-bench]").forEach((b) => (b.onclick = () => benchAct(b.dataset.bench!)));
  m.querySelectorAll<HTMLButtonElement>("[data-bench-yours]").forEach((b) => (b.onclick = () => { benchYours = b.dataset.benchYours === "1"; render(); }));
  for (const reset of m.querySelectorAll<HTMLButtonElement>("[data-reset-group]")) reset.onclick = async () => {
    const p = PAGES.find((x) => x.id === page)!;
    const g = p.groups.find(x => x.id === reset.dataset.resetGroup)!;
    if (g.id === "arguments" && values.Extra) {
      const confirmed = await modal({
        title: t("ui.reset_group"), body: `<p>${esc(labelOf("Extra"))}</p><p class="fine">${esc(values.Extra)}</p>`,
        buttons: [{ id: "cancel", label: t("ui.settings.cancel") }, { id: "reset", label: t("ui.reset_group"), kind: "acc" }],
      });
      if (confirmed !== "reset") return;
    }
    for (const r of g.rows) if (r.key !== "Language") set(r.key, DEFAULTS[r.key] ?? "");
    if (g.id === "preset") set("Profile", DEFAULTS.Profile);
    render();
    toast(t("page.reset.done", { page: t(`group.${g.id}`) }));
  };
}

async function openFolder(which: string) {
  const extra = which === "game" ? values.GameDir : which === "cache" ? values.CacheDir : undefined;
  try { await call("open_folder", { which, extra }); } catch (e) { toast(String(e), true); }
}

async function act(a: string) {
  if (a.startsWith("open:")) return openFolder(a.slice(5));
  if (a.startsWith("go:")) return go(a.slice(3));
  if (a.startsWith("mods:")) return modsAct(a.slice(5));
  if (a === "feedback") return feedback();
  if (a === "savelogs") return saveLogs();
  if (a === "tester") return testerKey();
  if (a === "launchinfo") return copyLaunchInfo();
  if (a === "switches") return switchesGuide();
  if (a === "controls") return controlsGuide();
  if (a === "changelog") return changelog();
  if (a === "amd") return openAmdSoftware();
}

// ---- dialogs ------------------------------------------------------------------

interface ModalButton { id: string; label: string; kind?: "acc" | "lead" }
interface ModalOpts {
  icon?: string;
  /** A guide or a list: a wider dialog. */
  wide?: boolean;
  title: string;
  /** HTML (texts in it escaped by the caller). */
  body: string;
  buttons: ModalButton[];
  /** Wires the body's fields once it is shown. */
  onOpen?: (box: HTMLElement, close: (value: string) => void) => void;
  /** Typed text a click beside the dialog must not throw away. */
  dirty?: (box: HTMLElement) => boolean;
  /** A button pressed: false keeps the dialog open (a check failed, a send went wrong). */
  onAction?: (id: string, box: HTMLElement) => Promise<boolean | void> | boolean | void;
}
let modalOpen = false;

/** A dialog in the launcher's own look. The pressed button's id, or null (Esc, a click beside it, or another
 *  dialog already open: one at a time). */
function modal(o: ModalOpts): Promise<string | null> {
  if (modalOpen) return Promise.resolve(null);
  return new Promise((resolve) => {
    const before = document.activeElement as HTMLElement | null;
    hideTip(true);
    closeMenu();
    const wrap = document.createElement("div");
    wrap.className = "modal-wrap";
    wrap.innerHTML = `<div class="modal ${o.wide ? "wide" : ""}" role="dialog" aria-modal="true" aria-labelledby="m-title">
      ${o.icon ? `<div class="mi">${o.icon}</div>` : ""}<h2 id="m-title">${esc(o.title)}</h2>${o.body}
      <div class="actions">${o.buttons.map((b) => `<button class="btn ${b.kind ?? ""}" data-m="${b.id}">${esc(b.label)}</button>`).join("")}</div></div>`;
    document.body.append(wrap);
    modalOpen = true;
    const box = wrap.querySelector<HTMLElement>(".modal")!;
    // A click on its text keeps the focus in the dialog (else it goes to the page behind, and its keys with it).
    box.tabIndex = -1;
    let busy = false;
    const done = (v: string | null) => {
      document.removeEventListener("keydown", key, true);
      wrap.classList.add("out");
      setTimeout(() => wrap.remove(), reduced ? 0 : 160);
      modalOpen = false;
      before?.focus?.();
      resolve(v);
    };
    // Keys stay in the dialog (F5, the page's digits): Esc closes it, Tab goes round its own fields. Keys on its
    // fields reach them first (Enter in the key field) and stop at the dialog; keys from outside it stop at once.
    const handle = (e: KeyboardEvent) => {
      // The browser's own reload (F5, Ctrl+R) would end the launcher's page, the dialog and a send with it.
      if (e.key === "F5" || (e.ctrlKey && (e.key === "r" || e.key === "R"))) { e.preventDefault(); return; }
      if (e.key === "Escape") { e.preventDefault(); if (!busy) done(null); return; }
      if (e.key !== "Tab") return;
      const f = [...box.querySelectorAll<HTMLElement>("button, textarea, input, select, [tabindex='0']")].filter(el => !el.matches(":disabled") && el.getClientRects().length); // i18n-ignore: CSS selector
      if (!f.length) return;
      const i = f.indexOf(document.activeElement as HTMLElement);
      const next = e.shiftKey ? (i <= 0 ? f.length - 1 : i - 1) : (i === f.length - 1 ? 0 : i + 1);
      e.preventDefault();
      f[next].focus();
    };
    const key = (e: KeyboardEvent) => {
      if (wrap.contains(e.target as Node)) return;
      e.stopPropagation();
      handle(e);
    };
    document.addEventListener("keydown", key, true);
    wrap.addEventListener("keydown", (e) => { e.stopPropagation(); handle(e); });
    wrap.addEventListener("pointerdown", (e) => { if (e.target === wrap && !busy && !o.dirty?.(box)) done(null); });
    box.querySelectorAll<HTMLButtonElement>("[data-m]").forEach((b) => (b.onclick = async () => {
      if (busy) return;
      if (o.onAction) {
        busy = true;
        box.classList.add("busy");
        let keep: boolean | void;
        try { keep = await o.onAction(b.dataset.m!, box); } finally { busy = false; box.classList.remove("busy"); }
        if (keep === false) return;
      }
      done(b.dataset.m!);
    }));
    o.onOpen?.(box, done);
    (box.querySelector<HTMLElement>("textarea, input.text") ?? box.querySelector<HTMLElement>(".btn.acc") ?? box.querySelector<HTMLElement>(".btn"))?.focus();
  });
}

/** Shows `text` as the dialog's error line (or clears it). */
function modalError(box: HTMLElement, text: string) {
  const e = box.querySelector<HTMLElement>(".err");
  if (!e) return;
  if (text === t("tools.bindings_missing")) e.innerHTML = shortcuts(text);
  else e.textContent = text;
  e.classList.toggle("on", !!text);
}

async function feedback() {
  if (modalOpen) return;
  await flush();
  await modal({
    icon: ICON_CHAT,
    title: t("ui.feedback.title"),
    body: `<p>${esc(t("ui.feedback.lead"))}</p>
      <p class="fine">${esc(t("ui.feedback.private"))}</p>
      <textarea id="fb-text" maxlength="1500" placeholder="${esc(t("ui.feedback.placeholder"))}"></textarea>
      <div class="under"><label class="check"><input type="checkbox" id="fb-logs" checked><i></i><span>${esc(t("ui.feedback.attach"))}</span></label><span class="count" id="fb-count">0 / 1500</span></div>
      <p class="fine">${esc(t("ui.feedback.privacy"))}</p><div class="err" role="alert"></div>`,
    buttons: [{ id: "cancel", label: t("ui.dlg.cancel") }, { id: "send", label: t("ui.feedback.send"), kind: "acc" }],
    dirty: (box) => !!box.querySelector<HTMLTextAreaElement>("#fb-text")?.value.trim(),
    onOpen: (box) => {
      const t = box.querySelector<HTMLTextAreaElement>("#fb-text")!;
      const c = box.querySelector<HTMLElement>("#fb-count")!;
      t.oninput = () => { c.textContent = `${t.value.length} / 1500`; modalError(box, ""); };
    },
    onAction: async (id, box) => {
      if (id !== "send") return;
      const words = box.querySelector<HTMLTextAreaElement>("#fb-text")!.value.trim();
      if (words.length < 10) { modalError(box, t("ui.feedback.too_short")); box.querySelector<HTMLElement>("#fb-text")!.focus(); return false; }
      const btn = box.querySelector<HTMLButtonElement>('[data-m="send"]')!;
      btn.textContent = t("ui.dlg.sending");
      try {
        toast(await call<string>("send_report", { kind: "feedback", message: words, withLogs: box.querySelector<HTMLInputElement>("#fb-logs")!.checked }));
      } catch (e) {
        btn.textContent = t("ui.dlg.try_again");
        modalError(box, String(e));
        return false;
      }
    },
  });
}

async function saveLogs() {
  try {
    const path = await call<string>("save_logs");
    toast(t("ui.logs.saved", { file: path.split(/[\\/]/).pop() ?? "" }));
  } catch (e) {
    toast(String(e), true);
  }
}

async function testerKey() {
  if (modalOpen) return;
  await flush();
  const has = !!(values.TesterKey ?? "").trim();
  await modal({
    icon: ICON_KEY,
    title: t("ui.tester.title"),
    body: `<p>${esc(t("ui.tester.lead"))}</p>
      <p class="fine">${esc(has ? t("ui.tester.set") : t("ui.tester.not_set"))}</p>
      <input class="text wide" id="tk" spellcheck="false" autocomplete="off" placeholder="jxt_\u2026" value="${esc(values.TesterKey ?? "")}"><div class="err" role="alert"></div>`,
    buttons: [...(has ? [{ id: "remove", label: t("ui.tester.remove"), kind: "lead" as const }] : []), { id: "cancel", label: t("ui.dlg.cancel") }, { id: "save", label: t("ui.tester.save"), kind: "acc" }],
    onOpen: (box) => {
      const i = box.querySelector<HTMLInputElement>("#tk")!;
      i.oninput = () => modalError(box, "");
      i.onkeydown = (e) => { if (e.key === "Enter") box.querySelector<HTMLButtonElement>('[data-m="save"]')!.click(); };
    },
    onAction: (id, box) => {
      if (id === "save") {
        const v = box.querySelector<HTMLInputElement>("#tk")!.value.trim();
        if (!/^jxt_[A-Za-z0-9_-]{16,100}$/.test(v)) { modalError(box, t("ui.tester.invalid")); return false; }
        set("TesterKey", v);
        toast(t("ui.tester.saved"));
      } else if (id === "remove") {
        set("TesterKey", "");
        toast(t("ui.tester.removed"));
      }
    },
  });
}

let crashAsking = false;

/** After a crash (asked about once): a report, the logs on the desktop, or nothing, as System > Crash reports says;
 *  then, for a driver stop on an AMD card, the AMD crash fix. */
async function crashCheck() {
  if (!ready() || running || starting() || compiling || modalOpen || crashAsking) return;
  crashAsking = true;
  try {
    const c = await call<Crash | null>("crash_check").catch(() => null);
    if (!c) return;
    // The crash is remembered as asked about now: a dialog the user opened meanwhile (feedback) goes first, and the
    // question waits for it rather than stacking on it.
    while (modalOpen) await new Promise((r) => setTimeout(r, 300));
    const mode = values.CrashReports ?? "Ask";
    if (mode === "Always") {
      // Chosen by the user: sent without a question; only a report that arrived is mentioned.
      call<string>("send_report", { kind: "crash", message: "", withLogs: true })
        .then(() => toast(t("ui.crash.sent_always")))
        .catch(() => {});
    } else if (mode !== "Never") {
      const a = await modal({
        icon: ICON_CRASH,
        title: t("ui.crash.title"),
        body: `<p>${esc(t("ui.crash.ask_send"))}</p>
          <p class="fine">${esc(t("ui.crash.holds"))} ${esc(t("ui.feedback.privacy"))}</p>
          <p class="fine">${esc(t("ui.crash.setting"))}</p><div class="err" role="alert"></div>`,
        buttons: [{ id: "save", label: t("ui.crash.save_instead"), kind: "lead" }, { id: "skip", label: t("ui.crash.not_now") }, { id: "send", label: t("ui.crash.send"), kind: "acc" }],
        onAction: async (id, box) => {
          if (id !== "send") return;
          const btn = box.querySelector<HTMLButtonElement>('[data-m="send"]')!;
          btn.textContent = t("ui.dlg.sending");
          try {
            toast(await call<string>("send_report", { kind: "crash", message: "", withLogs: true }));
          } catch (e) {
            btn.textContent = t("ui.dlg.try_again");
            modalError(box, String(e));
            return false;
          }
        },
      });
      if (a === "save") await saveLogs();
    } else {
      const a = await modal({
        icon: ICON_CRASH,
        title: t("ui.crash.title"),
        body: `<p>${esc(t("ui.crash.ask_save"))}</p>`,
        buttons: [{ id: "skip", label: t("ui.crash.not_now") }, { id: "save", label: t("ui.crash.save_logs"), kind: "acc" }],
      });
      if (a === "save") await saveLogs();
    }
    // A driver stop ('device removed') on an AMD card with the crash fix on Auto, not an RX 6000 (On adds exact mesh counts there).
    if (c.deviceRemoved && (values.CrashFix ?? "Auto") === "Auto" && boot.hardware.vendor === "AMD" && boot.hardware.family !== "RDNA2") {
      const a = await modal({
        icon: ICON_CRASH,
        title: t("ui.crash.amd_title"),
        body: `<p>${esc(t("ui.crash.amd_body"))}</p>
          <p class="fine">${esc(t("ui.crash.amd_fine"))}</p>`,
        buttons: [{ id: "no", label: t("ui.crash.not_now") }, { id: "yes", label: t("ui.crash.amd_on"), kind: "acc" }],
      });
      if (a === "yes") {
        set("CrashFix", "On (all AMD cards)"); // i18n-ignore: a value vicity.ini keeps
        render();
        toast(t("ui.crash.amd_done"));
      }
    }
  } finally {
    crashAsking = false;
  }
}

// ---- the game files (see `verify` in the backend) -----------------------------------------------------------

const problems = (r: GameCheck) => r.files.filter((f) => f.state === "missing" || f.state === "different");
const bytes = (b: number) => (b >= 1e9 ? gb(b) : size(b));

/** The game card's line about the game files: quiet when they are verified. */
function filesLine(): string {
  if (fullCheck) {
    const p = fullCheck.total ? Math.min(100, (fullCheck.done / fullCheck.total) * 100) : 0;
    return `<div class="files"><div class="ft"><span>${esc(fullStopping ? t("ui.files.stopping") : tn("ui.files.checking_full", fullCheck.files, { n: num(fullCheck.files), done: num(fullCheck.filesDone), pct: Math.floor(p) }))}</span><small title="${esc(fullCheck.current)}">${esc(fullCheck.current)}</small></div>
      <div class="track"><i style="--p:${p.toFixed(1)}%"></i></div></div>`;
  }
  if (gcheck === undefined) return `<div class="files"><div class="fl">${esc(t("ui.files.checking"))}</div></div>`;
  if (gcheck === null) return "";
  const r = gcheck;
  const other = r.unlisted ? ` · ${esc(tn("ui.files.other", r.unlisted, { n: num(r.unlisted) }))}` : "";
  if (!r.build) return `<div class="files"><div class="fl">${esc(r.version ? t("ui.files.no_list_version", { version: r.version }) : t("ui.files.no_list"))}</div></div>`;
  const bad = problems(r);
  if (bad.length) {
    const names = bad.slice(0, 3).map((f) => f.path.split("/").pop()!).join(", ") + (bad.length > 3 ? ` ${t("ui.files.and_more", { n: bad.length - 3 })}` : "");
    const p = { n: num(bad.length), names };
    const line = r.missing && !r.different ? tn("ui.files.bad_missing", bad.length, p) : r.different && !r.missing ? tn("ui.files.bad_different", bad.length, p) : tn("ui.files.bad_both", bad.length, p);
    return `<div class="files"><div class="fl warn">${ICON_CRASH}<span>${esc(line)}${r.acknowledged ? ` ${esc(t("ui.files.played_anyway"))}` : ""}</span></div></div>`;
  }
  if (r.unchecked) return `<div class="files"><div class="fl">${esc(tn("ui.files.unchecked", r.unchecked, { n: num(r.unchecked), verified: num(r.verified) }))}${other}</div></div>`;
  return `<div class="files"><div class="fl ok">${ICON_OK}<span>${esc(t("ui.files.verified", { n: num(r.verified), version: r.build.split(" ").pop() ?? "" }))}${other}</span></div></div>`;
}

/** The quick check (sizes, the executable and the small files), on start and when the game folder changes. */
async function loadFilesCheck() {
  if (!boot.rootOk) return;
  const gen = ++gcheckGen;
  if (!values.GameDir) { gcheck = null; return; }
  const r = await call<GameCheck | null>("verify_quick").catch(() => null);
  if (gen !== gcheckGen) return;
  gcheck = r;
  render();
}

/** Every file hashed (those not hashed since they last changed), with a progress bar and Stop. */
async function fullFilesCheck() {
  if (fullCheck || running || starting()) return;
  fullCheck = { done: 0, total: 0, filesDone: 0, files: 0, current: "" };
  fullStopping = false;
  render();
  try {
    const r = await call<GameCheck | null>("verify_full");
    gcheckGen++;
    gcheck = r;
    if (!r) return;
    const bad = problems(r).length;
    if (r.cancelled) toast(t("ui.files.full_stopped"));
    else if (bad) toast(tn("ui.files.full_bad", bad, { n: num(bad) }), true);
    else toast(tn("ui.files.full_ok", r.verified, { n: num(r.verified) }));
  } catch (e) {
    toast(String(e), true);
  } finally {
    fullCheck = null;
    fullStopping = false;
    render();
  }
}

async function stopFullCheck() {
  if (!fullCheck) return;
  fullStopping = true;
  render();
  await call("verify_stop").catch(() => {});
}

/** Before Play: the quick check, and with files missing or different the warning. True: start. */
async function filesGate(): Promise<boolean> {
  const gen = ++gcheckGen;
  const r = await call<GameCheck | null>("verify_quick").catch(() => null);
  if (gen === gcheckGen) gcheck = r;
  // No answer: Play itself checks again and refuses with "game-files".
  if (!r || !r.signature || r.acknowledged) return true;
  return filesWarn(r);
}

/** The warning about missing or differing files; true once the player ticked the risk and confirmed. */
async function filesWarn(r: GameCheck): Promise<boolean> {
  const bad = problems(r);
  const why = (f: GameFile) => f.state === "missing" ? t("ui.files.why_missing") : f.size !== f.expected ? t("ui.files.why_size", { size: bytes(f.size), expected: bytes(f.expected) }) : t("ui.files.why_content");
  const list = bad.slice(0, 10).map((f) => `<li><b>${esc(f.path)}</b> · ${esc(why(f))}</li>`).join("") + (bad.length > 10 ? `<li>${esc(t("ui.files.and_more", { n: bad.length - 10 }))}</li>` : "");
  const a = await modal({
    icon: ICON_BAD,
    title: bad.length === 1 ? t("ui.files.warn_title_single") : tn("ui.files.warn_title", bad.length),
    body: `<p>${esc(t("ui.files.warn_intro", { build: r.build }))}</p>
      <ul class="changes">${list}</ul>
      <p class="warnbox">${esc(t("ui.files.warn_risk"))}</p>
      <p class="fine">${esc(t("ui.files.warn_remembered"))}</p>
      <label class="check"><input type="checkbox" id="f-risk"><i></i><span>${esc(t("ui.files.understand"))}</span></label>
      <div class="err" role="alert"></div>`,
    buttons: [{ id: "cancel", label: t("ui.dlg.cancel") }, { id: "start", label: t("ui.files.start_anyway"), kind: "acc" }],
    onAction: async (id, box) => {
      if (id !== "start") return;
      if (!box.querySelector<HTMLInputElement>("#f-risk")!.checked) { modalError(box, t("ui.dlg.tick_risk")); return false; }
      try {
        await call("verify_ack", { signature: r.signature });
      } catch (e) {
        modalError(box, String(e));
        return false;
      }
    },
  });
  if (a !== "start") return false;
  gcheck = { ...r, acknowledged: true };
  return true;
}

async function pickFolder() {
  const dir = demo ? "D:\\Games\\Title" : await openDialog({ directory: true, title: t("ui.files.pick_folder") });
  if (typeof dir !== "string") return;
  try {
    const title = await call<Title>("check_game_dir", { dir });
    boot.title = title;
    set("GameDir", dir);
    // The saves are kept per title: the new one's, once the settings name it.
    saves = null;
    savesErr = "";
    render();
    toast(t("ui.files.folder_set", { exe: title.exe }));
    await flush();
    loadSaves();
    gcheck = undefined;
    render();
    loadFilesCheck();
  } catch (e) { toast(String(e), true); }
}

interface Started { summary: string; warnings: string[]; log: string; pid: number }

/** The Detail page's choices per D_ key: a value changed in the game's F10 menu is taken into the pick when it is one. */
function detailChoices(): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const p of PAGES) for (const g of p.groups) for (const r of g.rows) if (r.key.startsWith("D_") && r.choices) out[r.key] = r.choices;
  return out;
}

async function doPlay() {
  if (starting() || !ready() || compiling) return;
  if (fetchingWhat) { toast(t("main.download.running"), true); return; }
  if (tuneProg) { toast(t("ui.tune.busy_play"), true); return; }
  if (benchProg) { toast(t("ui.bench.busy_play"), true); return; }
  if (updStep) { toast(t("ui.playrun.updating"), true); return; }
  // The game would write the saves while they are copied.
  if (savesWork) { toast(t("ui.playrun.saves_busy"), true); return; }
  // Taken at once: a second press (a double-click, F5) while the question below is open does nothing.
  launching = true;
  // The game runs (or is stuck with no window): Play ends it and starts again, once confirmed.
  let force = false;
  if (running) {
    asking = true;
    // A dialog that fails counts as "no" (Play must not stay dead).
    const end = await ask(t("ui.playrun.end_ask"), { title: "ViCity", kind: "warning" }).catch(() => false).finally(() => (asking = false));
    if (!end) {
      launching = false;
      render();
      return;
    }
    force = true;
  }
  // Game files missing or different: started only once the player accepted exactly those.
  asking = true;
  const go = await filesGate().catch(() => true).finally(() => (asking = false));
  if (!go) {
    launching = false;
    render();
    return;
  }
  playGen++;
  // A text box still being edited (Advanced switches) saves first.
  const active = document.activeElement;
  if (active instanceof HTMLInputElement && active.classList.contains("text")) set(active.dataset.key!, active.value.trim());
  launching = true;
  progress = "";
  render();
  clearTimeout(saveTimer);
  try {
    const submit = async (force: boolean): Promise<Started | false> => {
      if (!await flush()) return false;
      const { Mods, ModMenu, Multiplayer } = values;
      return call<Started>("play", { force, detailChoices: detailChoices(), selections: { Mods, ModMenu, Multiplayer } });
    };
    // The backend checks the game files again: changed since the question above, it refuses ("game-files") and
    // the new set is asked about. False: not accepted.
    const play = async (f: boolean): Promise<Started | false> => {
      try {
        return await submit(f);
      } catch (e) {
        if (String(e) !== "game-files") throw e;
        asking = true;
        const go = await filesGate().finally(() => (asking = false));
        if (!go) return false;
        try {
          return await submit(f);
        } catch (e2) {
          throw String(e2) === "game-files" ? t("ui.playrun.files_changed") : e2;
        }
      }
    };
    let started: Started | false;
    try {
      started = await play(force);
    } catch (e) {
      if (String(e) !== "running") throw e;
      // The backend just found the game running: the page says so behind the question.
      running = true;
      asking = true;
      render();
      const end = await ask(t("ui.playrun.end_ask"), { title: "ViCity", kind: "warning" }).finally(() => (asking = false));
      if (!end) return;
      started = await play(true);
    }
    if (started === false) return;
    // The game is up: running until the status poll sees it end.
    running = true;
    rest();
    // Play can change saved settings (a Detail value changed in the game's F10 menu, the cache folder): shown now.
    const fresh = await call<Boot>("boot").catch(() => null);
    if (fresh) for (const [k, v] of Object.entries(fresh.settings)) if (!(k in pending)) values[k] = v;
    if (started?.warnings.length) toast(started.warnings.join("\n\n"), true);
    else toast(t("ui.playrun.starting"));
  } catch (e) {
    toast(String(e), true);
  } finally {
    boot.lastAddons = await call<string>("last_addons").catch(() => boot.lastAddons);
    launching = false;
    progress = "";
    transfer = null;
    if (page === "tools") void loadDownloads();
    playGen++;
    render();
  }
}

function refreshCache() {
  call<CacheInfo>("cache_info", { dir: values.CacheDir ?? "" }).then((c) => { cache = c; render(); }).catch(() => {});
}

/** Compiles every shader the game has met (`fresh`: all of them again), with the game closed. */
async function compileShaders(fresh: boolean) {
  if (compiling || starting() || running || !ready() || !cache?.hasPipelines) return;
  if (fresh) {
    const yes = await ask(t("ui.compile.rebuild_ask"), { title: "ViCity", kind: "warning" }).catch(() => false);
    if (!yes || compiling || starting() || running) return;
  }
  compileCall = true;
  compileGen++;
  compiling = { say: fresh ? t("ui.compile.set_aside") : t("ui.compile.preparing"), done: 0, total: 0, secs: 0, fresh };
  rest();
  render();
  await flush();
  try {
    const r = await call<Compiled | null>("compile_shaders", { fresh });
    if (r?.stopped) toast(t("ui.compile.stopped"));
    else if (r && r.total === 0) toast(t("ui.compile.nothing"));
    else if (r) {
      const done = r.total - r.left;
      const p = { n: num(done), time: minutes(r.secs), slow: num(r.left) };
      toast(r.left ? tn("ui.compile.done_slow", done, p) : tn("ui.compile.done", done, p));
    }
  } catch (e) {
    toast(String(e), true);
  } finally {
    compileCall = false;
    compileGen++;
    compiling = null;
    rest();
    render();
    refreshCache();
  }
}

async function stopCompile() {
  if (!compiling || compiling.stopping) return;
  compiling = { ...compiling, say: t("ui.compile.stopping"), stopping: true };
  render();
  await call("stop_compile").catch(() => {});
}

let polls = 0;

async function poll() {
  // The saves page follows the game's saves while it runs (it autosaves), every ten seconds.
  if (page === "saves" && ++polls % 5 === 0 && !document.hidden) loadSaves();
  const gen = playGen;
  const cgen = compileGen;
  const s = await call<string>("status").catch(() => "idle");
  if (gen !== playGen || cgen !== compileGen || launching) return;
  // Tune runs (or ended) without this window having started it: its state is fetched.
  if ((s === "tuning") !== !!tuneProg && !tuneCall) tuneSync(false);
  if ((s === "benching") !== !!benchProg && !benchCall) benchSync(false);
  const now = s === "running";
  const prep = s === "preparing";
  // A compile this window did not start (the window was reloaded), or one that ended without its answer here.
  const comp = s === "compiling";
  let changed = false;
  if (comp && !compiling) {
    compiling = { say: "", done: 0, total: 0, secs: 0, fresh: false };
    changed = true;
  } else if (!comp && compiling && !compileCall && !demo) {
    compiling = null;
    refreshCache();
    changed = true;
  }
  if (now !== running || prep !== preparing || changed) {
    // The game ended: its run may have recorded pipelines (Compile and Rebuild turn on), or it crashed (asked about once).
    const ended = running && !now;
    if (ended) refreshCache();
    running = now;
    preparing = prep;
    rest();
    if (shownPage) render();
    // Play backs the saves up as it starts, and the game saves as it ends.
    if (page === "saves") loadSaves();
    if (page === "mods") loadMods();
    if (ended) setTimeout(crashCheck, 1500);
  }
}


/** A new language: the window's texts at once, and the backend's (Auto's reasons, the PC setup checks, the mods' notes)
 * asked for again. No restart. */
async function changeLanguage(name: string) {
  // A later pick, made while this one's table loaded, wins: this one changes nothing.
  if (!(await setLanguage(name))) return;
  try {
    await call("set_language", { name });
    const fresh = await call<Boot>("boot");
    boot = { ...boot, auto: fresh.auto, recommend: fresh.recommend, rootProblem: fresh.rootProblem };
  } catch { /* the backend's texts change at the next start */ }
  const m = $("#main");
  const top = m.scrollTop;
  shell();
  shownPage = "";
  render();
  $("#main").scrollTop = top;
  if (checks) loadChecks();
  if (page === "mods") loadMods();
}

async function resolvePending() {
  const shown = await call<Record<string,string>>("pending_files");
  const paths = Object.keys(shown);

  const action = await modal({
    icon: ICON_MOD, title: t("txn.conflict"),
    body: paths.length ? `<p>${esc(t("txn.overwrite"))}</p><ul class="changes">${paths.map(p => `<li>${esc(p)}</li>`).join("")}</ul>` : esc(t("txn.empty")),
    buttons: [{ id: "cancel", label: t("ui.dlg.cancel") }, { id: "keep", label: t("txn.keep") }, ...(paths.length ? [{ id: "restore", label: t("txn.restore") }] : [])],
  });
  if (action !== "keep" && action !== "restore") return;
  await call("resolve_files", { shown, restore: action === "restore" });
  boot = await call<Boot>("boot");
  for (const [k,v] of Object.entries(boot.settings)) if (!(k in pending)) values[k] = v;
  render();
}

async function start() {
  boot = await call<Boot>("boot");
  for (const [k, v] of Object.entries(boot.settings)) values[k] = v;
  await setLanguage(values.Language ?? "English");
  if (!demo) await call("set_language", { name: values.Language ?? "English" }).catch(() => {});
  // Tune aims at the frame rate cap set, when it is one of Tune's.
  if (TUNE_TARGETS.includes(values.FrameRate)) tuneTarget = values.FrameRate;
  const want = location.hash.slice(1);
  if (want === "detail") page = "graphics";
  else if (NAV.some((n) => n.id === want)) page = want;
  shell();
  // The first picture already says whether the game runs, and whether Tune does.
  await poll();
  await tuneSync(true);
  await benchSync(true);
  document.documentElement.classList.add("still");
  render();
  if (!demo && boot.recoveryPending) void resolvePending().catch(e => toast(String(e), true));
  if (boot.restored) toast(t("transaction.e_restored_previous_version", { e: "" }).trim());
  if (want === "detail") scrollSection("world");
  requestAnimationFrame(() => requestAnimationFrame(() => document.documentElement.classList.remove("still")));
  rest();
  window.addEventListener("focus", rest);
  window.addEventListener("blur", () => { rest(); hideTip(true); });
  document.addEventListener("visibilitychange", rest);
  refreshCache();
  loadFilesCheck();
  loadSlots();
  if (page === "tools") loadDownloads();
  // Whether the game runs (also one started elsewhere, or ended): every two seconds.
  setInterval(poll, 2000);
  if (page === "saves") loadSaves();
  if (page === "setup") loadChecks();
  if (page === "mods") loadMods();
  if (!demo) {
    // Files dragged onto the window: the Mods page takes a .dll, .asi or .zip.
    await getCurrentWebview().onDragDropEvent((e) => {
      const t = e.payload.type;
      const was = dragging;
      dragging = t === "enter" || t === "over";
      if (t === "drop") modsDrop(e.payload.paths);
      if (was !== dragging && page === "mods") render();
    });
    await listen<[number, number]>("cache-move-progress", (e) => {
      if (!cacheMove) return;
      cacheMove = { done: e.payload[0], total: e.payload[1] };
      if (page === "tools") render();
    });
    await listen<UpdateStep>("update-progress", (e) => {
      if (!updStep) return;
      updStep = e.payload;
      render();
    });
    await listen<AddonProgress>("addon-progress", e => onTransfer(e.payload));
    await listen<string>("play-progress", (e) => {
      if (launching) transfer = null;
      progress = e.payload;
      render();
    });
    await listen<VerifyProgress>("verify-progress", (e) => {
      if (!fullCheck) return;
      fullCheck = e.payload;
      render();
    });
    await listen<SaveProgress>("saves-progress", (e) => {
      if (!dl || dl.id !== e.payload.id) return;
      const pct = (p: SaveProgress) => Math.floor((p.done / Math.max(1, p.size)) * 100);
      const before = pct(dl);
      dl = e.payload;
      if (pct(dl) === before) return;
      render();
      // The Tune window's download (a modal render does not reach).
      document.querySelectorAll<HTMLElement>("[data-dl-pct]").forEach((x) => (x.textContent = t("ui.savecat.downloading", { pct: pct(dl!) })));
    });
    await listen<BenchProgress>("bench-progress", (e) => {
      if (!benchProg) return;
      benchProg = e.payload;
      renderBench();
    });
    await listen<TuneProgress>("tune-progress", (e) => {
      if (!tuneProg) return;
      tuneProg = e.payload;
      renderTune();
    });
    await listen<Step>("compile-progress", (e) => {
      // None known (one that already ended, or a reloaded window the status poll catches up on), or Stop
      // pressed: the line says so until the compile's answer comes.
      if (!compiling || compiling.stopping) return;
      compiling = { ...compiling, ...e.payload };
      render();
    });
  }
  document.addEventListener("pointerover", tipOver, { passive: true });
  document.addEventListener("focusin", (e) => {
    const t = (e.target as Element).closest?.<HTMLElement>("[data-tip]");
    if (t && e.target instanceof HTMLElement && e.target.matches(":focus-visible")) showTip(t);
  });
  document.addEventListener("focusout", () => hideTip());
  document.addEventListener("pointerdown", (e) => {
    if (!(e.target as Element).closest?.(".info")) hideTip(true);
    else clearTimeout(tipTimer);
    if (menu && !menu.el.contains(e.target as Node) && !menu.btn.contains(e.target as Node)) closeMenu();
  });
  window.addEventListener("resize", () => { closeMenu(); hideTip(true); updateDock(); followSection(); if (transfer) positionTransfer(); });
  window.addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") { e.preventDefault(); void searchSettings(); return; }
    if (menuKey(e)) return;
    if (e.key === "Escape") hideTip(true);
    if (!modalOpen && (e.key === "F5" || (e.ctrlKey && e.key === "Enter"))) {
      e.preventDefault();
      if (e.target instanceof HTMLInputElement) e.target.blur();
      doPlay();
    }
    const n = Number(e.key);
    if (!modalOpen && !e.ctrlKey && !(e.target instanceof HTMLInputElement || e.target instanceof HTMLSelectElement) && n >= 1 && n <= NAV.length) go(NAV[n - 1].id);
  });
  window.addEventListener("beforeunload", () => void flush());
  // A crash since the last start: asked about once the page has come in.
  setTimeout(crashCheck, 900);
  // An update's previous version kept, and whether a newer release is out (once per start; nothing is downloaded).
  call<Kept | null>("update_kept").then((k) => { kept = k; render(); }).catch(() => {});
  if (boot.rootOk) setTimeout(() => { if (!upd && !updErr) checkUpdates("quiet"); }, 2500);
  // Headless Edge (screenshots of the dev preview) focuses a button at load and scrolls to it.
  if (demo && !want) $("#main").scrollTop = 0;
  // ?open=feedback (or tester, or mods:add; play with ?demo=files: the game files' warning): a dialog opened, to work
  // on its look.
  const open = demo ? new URLSearchParams(location.search).get("open") : null;
  // The ported tools' dialogs too: ?open=switches, controls, changelog, importset, resetall, resetgame,
  // cachemove, sixm, slotload, slotsave.
  const at: Record<string, () => unknown> = {
    benchhistory: benchHistory, play: doPlay, importset: importSettings, resetall: resetAllSettings,
    resetgame: resetGameSettings, cachemove: moveCache, sixm: () => getDownload("sixm"), slotload: () => slotAct("load:1"), slotsave: () => slotAct("save:1"),
  };
  if (open) setTimeout(() => (at[open] ?? (() => act(open)))(), 700);
}

start().catch((e) => {
  document.body.innerHTML = `<pre class="fatal">${esc(String(e))}</pre>`;
});
