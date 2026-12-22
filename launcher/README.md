# ViCity launcher

A desktop launcher for the install (Tauri 2: Rust backend, HTML/TypeScript UI in Microsoft Edge WebView2, which
Windows 10 and 11 already have). It replaces the PowerShell window step by step; until it does everything,
`vicity.ps1` stays in the install and both work on the same `vicity.ini`.

## Home and navigation

Home lets you change the profile, resolution, upscaler, upscale quality, frame rate cap, frame
generation, <kbd>F3</kbd> overlay and intro videos. These controls share their values with the full settings pages.
The render and output sizes appear above the controls. Open profile slots, compile shaders or start a
benchmark here. The GPU and CPU at the bottom left open **PC setup**.

**Graphics**, **Performance** and **Settings** each scroll through all their sections. The left
sidebar follows your position. Select a section to jump to it. The reset button in each section
applies only to that section.

**Graphics → Profiles** puts the profile and effective detail together. A saved **High** detail preset takes precedence even when
the **Ultra** profile is selected. Individual detail selections take precedence over either choice. Selecting
a profile card preserves both kinds of overrides.

**Apply Ultra** previews the full preset and asks before changing anything. It selects Ultra for the profile
and detail preset, then returns only the listed manual controls to **Profile**. This gives world and grass
detail 1.5 and a small-object threshold of 0. Field of view, exposure, HDR, the frame cap, frame generation,
resolution and upscaler selections are kept. Any selection still set to **Profile** follows the new profile.
The preview uses the same tables as Play. Store a setup under **Profile slots** to switch back later.

- Use the theme switch beside Search to change the launcher palette. **Sunset** is the default for new
  installations. **Mono** renders the entire window in grayscale, including the artwork.
- In an open settings dropdown, type the first letters of a choice to highlight it. <kbd>Enter</kbd> confirms it
  and <kbd>Escape</kbd> cancels.
- Press <kbd>Ctrl</kbd>+<kbd>K</kbd> or <kbd>⌘</kbd>+<kbd>K</kbd> on macOS to search. Filter by page or search by label, choice, section, INI key, engine switch or
  abbreviation such as **FG**, **AF** or **LOD**. Use the dropdown beside a result to change it in place.
  Select its name to open the full section. <kbd>↑</kbd> and <kbd>↓</kbd> move between results, <kbd>Enter</kbd> opens the selection
  and <kbd>Escape</kbd> closes search.
- **Performance** contains shader preparation, benchmarks, automatic tuning, memory and stability.
- **Settings → Game and controls** contains the game folder, verification, input and skip intro.
- **Settings → Engine overrides** lets you search by a switch name or change a setting using a dropdown
  or number field. Use the Switches category to edit less common values individually. The text field and
  individual editors share the same list in `Extra`. Entries override the corresponding regular controls.
  Repeated names use the last value. Resetting one switch removes all aliases of that key.
  Multiplayer and scripted benchmark input are reserved. Switches can require specific features, hardware
  or diagnostics builds. Regenerate the search list with `node tools/argument-names.mjs` from `launcher`.
- **PC setup** checks live hardware scheduling on the preferred hardware GPU. It reports an unknown
  state if Windows cannot answer and does not change Windows settings.
- **Tools → Look** also lets you change launcher colours. The launcher remembers your choice.
  Every theme uses the same GT4 RS bridge scene (`src/ice.webp`). Ice keeps the original colours,
  Mono uses grayscale and the other themes tint the scene. The image and fonts are bundled for offline use.
- **Graphics → Textures and distance** includes per-preset or manual anisotropic filtering. The section list also opens
  independent controls for texture distances, geometry, foliage, shadows, lighting and water.
  See [Ultra detail and pipeline readiness](../docs/ultra-performance.md).

## What it does now

- **Play** (or <kbd>F5</kbd>) prepares and starts the game itself, with no
  PowerShell: the same steps, files and downloads as the classic launcher's Play (`src-tauri/src/start.rs`, a port of
  `vicity.ps1` Start-Game): the engine's environment and command line from the settings (`launch.rs`, Get-Launch), the
  game's own settings file (a value changed in the game's <kbd>F10</kbd> menu is kept and shown under Graphics), the mod
  menu (VISE) and multiplayer (sixm), DLSS / XeSS / Apex ANR / the ultrawide mod fetched when a pick needs them
  (pinned and hash-checked; a failed download falls back as the classic launcher does and says so), OptiScaler, the
  shader cache, a save backup and the logs (`logs\run-*.log`, `logs\settings-*.txt`). The window
  shows each step; a game already running asks to end it first. **Profile slots** 1-4 under the profile cards keep a
  whole setup in `profiles.json` (the classic launcher's Load / Save Slot, same file); loading or saving over a slot
  asks first.
- **Graphics, Performance and Settings** include the classic controls with their help text
  (point at a row). Rows that do nothing on this card are hidden (Anti-Lag 2, FSR version and the AMD crash fix on
  NVIDIA). A dot marks a setting changed from its default. Changes save by themselves. **Advanced switches**
  (Settings) takes the engine's switches as `NAME=value ; NAME=value`, a name alone (`CAPTION=detail`) or with
  `JAXE_` or `VICITY_` before it, in any letter case; each reaches the engine as `VICITY_<NAME>`, the later of two
  spellings wins (`launch.rs` `switch`, `vicity.ps1` Get-SwitchName). Outside the launcher a variable needs a prefix:
  the engine copies `JAXE_<NAME>` to `VICITY_<NAME>` when that is not set, and reads no names without one.
  Settings opens the **Switches guide** (selected switches by short name, with its stock value and the value the
  next Play passes, from `launch.rs`; Insert replaces an earlier entry of the same switch in any spelling) and the
  **Controls guide** (the classic launcher's controls and hotkeys, `src/guides.json` and the language tables).
- **Saves:** the story slots and the older backups (made by the retired Back up now, Restore and Import, and before
  each Play), listed and only read. **Compare**, **Back up** and **Add** are the only save actions in both launchers:
  a folder, a zip, another install, a safe backup or an older backup is compared read-only, and chosen story slots are
  added as new versions beside the player's own after a fresh safe backup; nothing there is replaced or deleted.
  Saves are never in the release zip: **Saves to download** lists the saves catalogue (a manifest and zips on this
  repository's `saves-1` release, `src-tauri/src/savecat.rs`, `tools/saves/README.md`) with Download, Downloaded
  and Remove; a download goes to `saves\presets` and is kept only with the manifest's SHA-256. The Benchmark's card
  offers its save (`chapter-3-car-service`) the same way, and Tune asks which save to play on: the player's own or a preset,
  swapped in under Tune's copy of the files and put back with them.
- **Benchmark history** (**History** on the Benchmark's card) lists the reports the Benchmark left in
  `%LOCALAPPDATA%\vicity\benchmark` (`src-tauri/src/history.rs`, `src/history.ts`). It only reads them. Each run has its
  build, recorded settings, average FPS, 1% low and p99, and a chart of the **title frame intervals**: the time between
  the game's own frames, not display FPS or latency. Rejected runs stay in the list with the gate's reasons. **Compare
  with** offers only runs of the same pass and scenario that the launcher found comparable and whose intervals the gate
  verified. A report without intervals shows its summary only and is not compared. Time without recorded frames, and
  figures a report does not have, stay blank. Preview it with `pnpm dev` and `?open=benchhistory`.
- **Mods:** every `.dll` and `.asi` mod the engine loads at its start (the top of `mods\`, `bin\mods\` and
  `%LOCALAPPDATA%\vicity\mods\`, as `apps/vicity/src/mods.rs` reads them), with its size, date, version and product name
  (from its version resource) and SHA-256, and the `Mods` setting as the master switch. A mod is turned off by moving
  it, with its companion files (`Foo.ini`, a `Foo\` folder), into `disabled\` beside it, which the engine does not
  load from, and on by moving it back; `vicity.ps1` sees the same. Remove moves it to the recycle bin after asking.
  Add takes a `.dll`, `.asi` or `.zip` (picked or dropped on the page; a zip is unpacked with the updater's checks)
  and shows its SHA-256 and a warning first: nothing is added or turned on without a tick and a click, and nothing
  changes while the game runs. Multiplayer's files (sixm) are the launcher's own and shown as managed.
- **Game files:** the game folder against the known files of the game build the engine supports
  (`src-tauri/known/<title>-<version>.txt`: SHA-256, size and path of each file, from the `hashes.txt` the install
  ships). A quick check at the start and before every Play (each file there with its size, the executable and the
  files up to 64 MB hashed) shows a quiet "verified" line in Settings; Full check hashes every file, off the window's
  thread, with progress and Stop. Hashes are kept in `data\vicity-game-check.json` per file by size and dates, so
  a file is read again only once it changed. With files missing or different, Play (and `--play`) names them and
  starts only after "I understand the risk" is ticked, remembered for exactly that set. Nothing is uploaded and
  nothing in the game folder changes. `vicity.ps1` has no such check.
- **PC setup:** read-only checks of the graphics driver (against a known minimum), hardware-accelerated GPU
  scheduling, Game Mode, the pagefile against the RAM, free space for the shader cache, the GPU timeout (TDR), long
  paths and Controlled folder access, each with what to do and a link to the Windows setting. One fix button: the
  pagefile to "system managed" (it lists what it changes, and Windows asks for administrator rights).
- **Tools:** updates (the newest release of `saka-at/vicity` and its notes; on Install the package is downloaded,
  checked against the SHA-256 in the release's `SHA256SUMS.txt`, and put in place with the replaced files kept in
  `.vicity-update\previous` until the game has started once; `vicity.ini`, saves, mods, caches and logs stay);
  **Settings**: Export / Import a `*.vicity.ini` file (the classic launcher's format), Reset all settings (game folder,
  cache folder and theme stay) and Reset game settings (`data\<title>\settings.ini` renamed to `settings.ini.old`),
  each asking first; **Shader cache folder**: moves the cache (`CacheDir`) to `vicity-cache` in a picked folder,
  with the game and compiles closed, renaming on one drive and copying then deleting across drives, put back as it
  was if a file fails. **Downloads** manages Intel XeSS, NVIDIA DLSS, Apex ANR FG and sixm multiplayer.
  Choose **Manual download** to open the publisher's page. Play fetches missing files on demand. A notification
  shows when the transfer starts. Each file shows bytes received, a percentage when the size is known, and
  verification and installation status. The progress panel follows you to other pages.
  **Uninstall** asks for confirmation, then moves the component files into `.vicity-removed` in the install
  folder. Settings stay in place. Disable the feature before pressing Play to keep it uninstalled.
  Sixm files are checked against GitHub's published SHA-256 and the release's `SHA256SUMS.txt` when available.
  Other tools include Copy launch
  info, the Switches and Controls guides, the Changelog (the release notes, newest release on top), the VISE scripts
  folder, AMD Fluid Motion Frames (AMD cards: opens AMD Software), logs, mods, saves, shader cache and install
  folders. The code is in `src-tauri/src/tools.rs`.
- **Footer** on every page. **Join Fluxer** opens the [ViCity community](https://fluxer.gg/C2pOGQfG) and
  **Support ViCity** opens PayPal in the browser. The window passes only a link's ID to
  `link_target` in `src-tauri/src/pcsetup.rs`. Support appears when `SUPPORT_PAYPAL` is set.
  **Check updates** runs the same check as Tools › Updates and shows the result without leaving the page.
  When a newer version is available, **Release page** opens it in your browser. Use Tools › Updates to install it.
- The window opens at 1360×884 and supports sizes down to 860×580 (`tauri.conf.json`). On a screen whose work area is
  smaller (1366x768 at 150% leaves about 910x480 above the taskbar) the start makes the window, and its minimum, fit
  the work area and moves it inside (`src-tauri/src/winfit.rs`); the launcher keeps no size or position between
  starts (`winpos.json` is the classic launcher's).
- **Tune** (Performance): the classic launcher's benchmark (`vicity.ps1` `$TuneSteps`, `Measure-RunFps`, `Invoke-Tune`),
  ported in `src-tauri/src/tune.rs`. The player picks a frame rate (30-120); the game runs once per step, up to six
  steps from the profile's detail down to draw distance 0.5, grass 0.25, small objects 4, shadows and reflections
  medium and the upscaler on Quality, each time at 1080p with DLSS (GeForce RTX) or FSR at native size, uncapped, no
  frame generation, with scripted pad presses (`VICITY_INPUT_SCRIPT`: A at 45, 60, 75 and 90 s through the start
  screens and Continue, the right stick turning the camera from 20 s). A run gets up to 7 minutes to reach the world
  (a log line with 1000+ draws a frame), then 100 s in it, then the game is closed (ended after 25 s). Its frame
  rate is the median of the engine's `fps, ... draws/frame` lines at 1500+ draws, from 40 s after the first, with 8
  lines at least. Tune keeps the first (most detailed) step that reaches the target, else the fastest; with no
  reading at all it suggests nothing. The window shows each step's frame rate against the target and the settings
  taking it would change; nothing is saved until **Use these settings** (the classic launcher saved its pick by
  itself). Before the first run it copies everything a start can change into `data\vicity-tune` (`vicity.ini`,
  `profiles.json`, `bin\`, `mods\`, the add-ons' folders, the game's `settings.ini` and `launcher-wrote.ini`, the
  saves, the game's storage and its temporary drive) and puts it back after the last run, after Stop, a crash of the
  game, or (at the launcher's next start) a crash or close of the launcher; a run's logs (`*.log`, `logs\`) and the
  shader cache are kept, and a link (junction) inside those folders is left as it is (what it points to is not
  copied; a link to a folder that is not there stops Tune before it changes anything). The copy is held by a lock
  file there, so a second launcher window neither runs a Tune nor puts the copy back at the same time. Until it is
  all put back (a file still in use, or a game running), Play, saving settings, the saves', mods' and Tools' actions
  and updates refuse (Play and the slower ones try the put-back again first), since the put-back would undo them; a
  part of the copy that has gone is reported and not waited for. Tune does not start during an update, and stops if
  a game is started outside it. The runs' games are in a Windows job object, so they end with the launcher, as does
  a game a run's game started in its place; a game the job cannot take is ended at once. The runs skip the rolling save backup (Tune's copy covers the saves). Differences from the classic one:
  Stop; nothing applied by itself; field of view, HDR, exposure, film grain, lens flares, sharpening and motion blur
  stay the player's (the classic one reset every Detail row); no suggestion without a reading; a run past midnight
  still counts; everything put back; the window offers the classic list of frame rates, the command line takes any
  from 1 to 1000 (the classic `-Tune` took any number) and needs the number.
- **Benchmark** (Home and Performance): the gate's `bench` scenario (`tools/gate/scenarios/bench.scenario`, read with
  `vicity-gate`'s own reader) on the preset save `chapter-3-car-service`: menus pressed through, 10 s of warm-up, 60 s of the
  camera turning, measured. Standard pins the scenario's settings (the same on every PC: 1080p, FSR Quality, no
  frame generation, uncapped, High end detail); "+ your settings" runs a second pass with the player's own. Played
  and judged as `gate.ps1 -Scenario bench -Foreground -NoPictures` plays and judges it (the same pad steps, the
  same lines after the log, `vicity-gate`'s judge), so the figures are the gate's: average, median, 1% and 0.1% low,
  frame times at P50, P95 and P99, frames within 16.67 ms, the longest frame and frames over 50 ms,
  the game's Windows 3D load and the likely limiting component when a majority of measured seconds agree,
  the busiest thread, the card's and the process's memory, device loss and crash. A pass that still compiled shaders
  is run again once. It takes Tune's copy of everything a start changes, its lock and its put-back (after Stop, a
  crash of the game or of the launcher), and its game is in Tune's job. The report (`report.json`,
  `vicity-benchmark/1`, with the gate's summary of each pass, and `report.txt`) goes to
  `%LOCALAPPDATA%\vicity\benchmark\<time>`, with the install's, the game's, the user's folders and the user's and
  PC's names taken out; the window copies the text and opens the folder. Nothing is uploaded. `tools/gate/README.md`
  (The launcher's Benchmark) has the details and what was left out.
- **Languages:** the classic launcher's eleven (English, Español, Português, Français, Русский, Deutsch, Türkçe,
  简体中文, 繁體中文, 한국어, 日本語), picked under System › Look › **Language**, the `Language` setting both launchers
  share in `vicity.ini` (an unknown or missing one is English, as in `vicity.ps1`, which does not look at the system's
  language either). A pick changes the window at once, without a restart (English is in the bundle; another table loads when picked). Every text is in `src/locales/<code>.json`
  (one flat table per language, `{name}` placeholders, `.one` / `.few` / `.many` / `.other` for texts with a
  number), read by the window (`src/i18n.ts`: `t`, `tn`, `th`) and by the backend (`src-tauri/src/i18n.rs`:
  `tr!`, `trn!`) alike. English is the source and the fallback: a text a language lacks shows in English. The
  setting values the engine reads (Profile, Off, On, DLSS, ...) stay as they are, as in `vicity.ps1`. Logs, crash
  reports and `--info` / `--plan` stay English. Cyrillic and Turkish letters come with the bundled fonts; Chinese,
  Japanese and Korean use the Windows font of the language (`style.css`, `:lang`). The engine's own texts
  (`locales/`, `VICITY_LANGUAGE`) are separate and not set by the launcher.
- `vicity.exe --info > info.json`: what the launcher detects (install, settings, PC, Auto), for bug reports.
- `vicity.exe --plan`: what Play would hand the engine with the saved settings (environment, command line, the game's
  settings), as JSON; nothing is written or started.
- `vicity.exe --play`: starts the game with the saved settings and no window (for a shortcut), as `vicity.ps1 -NoGui`.
- `vicity.exe --benchmark [--yours] [--download-save]`: the Benchmark with no window (what the window's button
  runs); how far it is on the error output, the report's text on the output. Without its save it says how to get
  it and ends with 3; `--download-save` downloads it from the saves catalogue first.
- `vicity.exe --tune <fps> [--apply] [--save <id>]`: Tune with no window (`vicity.ps1 -Tune <fps>`); how far it is
  on the error output, the report on the output. `--apply` saves the suggestion to `vicity.ini` (without it nothing
  is saved); `--save <id>` plays on `saves\presets\<id>.zip` instead of the player's own save.
- Stopping either: the release's `vicity.exe` is a window program, so <kbd>Ctrl</kbd>+<kbd>C</kbd> in the console does not reach it (it
  does in a debug build). End it instead: Task Manager, or `taskkill /im vicity.exe /f` (this ends a launcher
  window too). The game ends with it, and what was changed is put back when `vicity.exe` next starts (until then
  the classic launcher refuses to play). Closing the game's window ends only the run under way: the Benchmark
  goes on to its next pass (`--yours`) and Tune to its next step, then each puts everything back and reports.

Press <kbd>F5</kbd> or <kbd>Ctrl</kbd>+<kbd>Enter</kbd> to play, <kbd>1</kbd> through <kbd>8</kbd>
to switch pages and <kbd>Esc</kbd> to close a dialog or list.

Search for a key, an action or a mouse abbreviation such as `LMB`, `RMB` or `MMB` to open the Controls guide.
The mouse diagram highlights the active button. Arrows mark scrolling, and numbers distinguish the two side
buttons. Rounded controller glyphs use Xbox labels. The launcher draws its own SVG and CSS glyphs in
`src/inputs.ts` and `src/style.css` under the repository's GPL-3.0 license. No external artwork is bundled
for these inputs. The guide uses named input placeholders in `src/locales/` so each translation can put
the buttons in the correct order.

## Footer logos

The launcher bundles both SVGs unchanged and sizes them in CSS. The marks belong to their respective owners.

- [PayPal monotone mark](https://www.paypalobjects.com/paypal-ui/logos/svg/paypal-mark-monotone.svg)
  from PayPal's UI logo library. The [PayPal user agreement](https://www.paypal.com/us/legalhub/paypal/useragreement-full)
  allows PayPal-provided HTML logos to direct visitors to PayPal services. Keep the logo intact, represent the
  service accurately and avoid implying sponsorship or endorsement. Other trademark uses require permission.
- [Fluxer white symbol](https://fluxer.com/press/download/fluxer-symbol-white.svg) from
  [Fluxer Press](https://fluxer.com/press), © Fluxer Platform AB. Fluxer lists its artwork under
  [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/). Its separate
  [trademark policy](https://fluxer.com/trademark) permits linking and resizing the logo. Do not imply
  official status, sponsorship or endorsement.

## macOS design preview

Install Xcode Command Line Tools, Rust via rustup, Node.js (22.12+ or 24 LTS) and pnpm.
From the repository root on your Mac, run

```sh
cd launcher
pnpm install
pnpm tauri dev
```

Tauri starts Vite and opens a native window with the browser preview's mock data.
Edit `src/style.css` and `src/main.ts` to see changes. The window controls work normally.
All macOS builds are previews. They leave out the game backend and cannot launch the game
or write game settings. Check the finished UI in Windows WebView2 as well as macOS WebKit.

To open a specific state, use the Web Inspector console in the preview window, for example
`location.search = "?demo=tune-done"`. Set `location.search = ""` to reset it.

## Windows build

Needs Rust (the repository's toolchain), Node.js and pnpm.

```powershell
cd launcher
pnpm install
pnpm tauri build --no-bundle        # -> src-tauri\target\release\vicity.exe
```

Put `vicity.exe` in the install folder, beside `vicity.ps1` and `bin\`. It finds the install by looking for
`vicity.ps1` in its own folder and the folders above it; `VICITY_ROOT` names another one.

`pnpm dev` serves the UI alone at http://127.0.0.1:1420 with made-up data (no backend), for work on the look
(`?support=0`: no PayPal link set; `?demo=files` game files that differ, `?demo=files&open=play` Play's warning;
`?demo=update` shows a newer release and `?demo=update-error` simulates a failed check.
`?demo=tune-running`, `tune-done`, `tune-stopped`, `tune-none`, `tune-failed`: Tune's states; `bench-running`,
`bench-done`: the Benchmark's);
`pnpm tauri dev` runs the real window with hot reload.

## Checks

- `node --test tools/detail.test.mjs` (Node 26) checks preset precedence and the scope of Apply Ultra.

- `cargo test` (in `src-tauri`): unit tests of the settings file, the launch plan, the game settings file, saves,
  OptiScaler's and VISE's ini files, the mods page (listing, turning off and on, adding, removing), the game files' check, the updater (versions, checksums, downloads cut short or changed, the package's
  entries, putting it in place and going back), the PC setup checks, and the Tools ports on temporary folders (both
  resets, settings export and import, profile slots, moving the shader cache and putting it back when a file fails,
  save presets, sixm's checksums), and Tune (`cargo test tune`: reading made-up log lines
  in the engine's format, the classic median's rounding, the choice and the suggestion, and on temporary folders
  putting everything back, after a run, after the launcher stopped mid-run, with a file still in use, a game running,
  another window's Tune running, an unreadable journal, a missing copy, new folders with logs, and a junction), and
  the Benchmark (`cargo test bench`: the scenario's settings are the launcher's, each pass's settings, the preset
  save in place of the story's slots, made-up runs judged as the gate judges them, what makes a pass not
  comparable, the report files, and that nothing names a folder, the user or the PC).
- `cargo test i18n`: every language has every English key and no other (but its own plural forms), placeholders
  match English's, a missing text falls back to English, every key the code names (`t("…")`, `tr!("…")`, ...) and
  every setting's label and help are in English, and no text a player reads is written into the code without a key (a
  line that is not for the player says `i18n-ignore`).
- `cargo test this_pc -- --ignored --nocapture`: this PC's setup checks as JSON (reads only).
- `cargo test mods::tests::recycle_bin -- --ignored`: one small temporary file to the real recycle bin.
- `cargo test --release verify::tests::game_folder -- --ignored --nocapture` (with `VICITY_ROOT` naming the
  install): the quick and the full check of this PC's game folder, timed (reads only; the hashes go to a temporary
  folder).
- `powershell -File tools\parity.ps1`, then `$env:VICITY_PARITY="$env:TEMP\vicity-parity"; cargo test parity`: the
  launch plan against `vicity.ps1`'s own Get-Launch for 3000 random settings and PCs, then every card in its list at
  8, 10, 12, 16 and 24 GB and with its memory not known, with the default settings, alone and with the per-card
  switches set by hand (environment, command line, game settings, summary, OptiScaler pick).
- `powershell -File tools\card-defaults.ps1`: `vicity.ps1`'s per-card defaults by card name and memory (shader
  options, barrier merging on RX 6000 / 7000, the alias pool from 16 GB, the card memory target of 88% under 12 GB)
  and Extra winning over each; `cargo test launch` checks the same cases in this launcher.
- `powershell -File tools\e2e-play.ps1 -Stub <exe> -Vicity <vicity.exe> -GameDir <game> [-Install <install>]
  [-WithDownloads]`: Play end to end from both launchers into one test install whose `bin\vicity-engine.exe` is a stub that
  records its arguments and environment; the stub's record, the game settings file, OptiScaler's ini and the files
  put in place are compared.
- `cargo test downloads -- --ignored`: every download for real (about 200 MB) into a temporary folder.
- `$env:VICITY_PACKAGE="<folder>\vicity-v<version>.zip"; cargo test update::tests::release_package`: a package made
  by `tools\package\package.ps1` through the updater (its name, `SHA256SUMS.txt` beside it, unpacking, putting it over
  an install that has a player's files, going back). The release workflow runs it on every package.

GitHub runs `cargo fmt --check`, clippy, `cargo test` and the parity check on every pull request
(`.github/workflows/ci.yml`).

## Making a release

Tag a commit of `main` with `v<version>` and push the tag:

```powershell
git fetch origin
git tag v2026.12.10.1 origin/main
git push origin v2026.12.10.1
```

The Release workflow (`.github/workflows/release.yml`) builds the engine and the launcher, makes the package with
`tools\package\package.ps1`, checks it with the updater's test above, and publishes the release with
`vicity-v<version>.zip`, `SHA256SUMS.txt`, GitHub's generated notes and how to install. Every launcher's Check updates
offers it from then on. Releases, drafts included, come only from commits on `main` (a tag elsewhere publishes
nothing), and never twice for one version. To look at a release before it is public, run the workflow by hand
(Actions, Release, Run workflow) with the version: it makes a draft, published on its page. For a test package without
a release, run it with `dry_run`, from any branch, or label a pull request `build`: the package is a workflow
artifact.

## Next steps

1. Signing: the release's files are not signed, so Windows SmartScreen warns at the first start.
2. Retire `vicity.ps1` once nothing needs it.
