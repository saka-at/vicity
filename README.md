<p align="center">
  <img src="docs/assets/banner.png" alt="ViCity: an Xbox Series compatibility layer for Windows, tuned for AMD Radeon" width="100%">
</p>

<p align="center">
  <a href="https://github.com/saka-at/vicity/releases"><img alt="Download" src="https://img.shields.io/badge/download-releases-ff4d7e?style=for-the-badge"></a>
  <a href="https://fluxer.gg/C2pOGQfG"><img alt="Community on Fluxer" src="https://img.shields.io/badge/community-Fluxer-ff7a55?style=for-the-badge"></a>
  <a href="https://paypal.me/sakacom"><img alt="Support ViCity" src="https://img.shields.io/badge/support-PayPal-ff9a3c?style=for-the-badge"></a>
  <a href="LICENSE"><img alt="Licence: GPL-3.0-or-later" src="https://img.shields.io/badge/licence-GPL--3.0--or--later-2b2233?style=for-the-badge"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#what-you-need">What you need</a> ·
  <a href="#profiles">Profiles</a> ·
  <a href="#the-launcher">The launcher</a> ·
  <a href="#when-something-goes-wrong">Help</a> ·
  <a href="#build-from-source">Build</a> ·
  <a href="#credits-and-licence">Credits</a>
</p>

---

ViCity runs an Xbox Series game from your own copy on a Windows PC. It loads the console program as it is, answers
the console's system calls on Windows, and turns its graphics commands into Direct3D 12 for your card. It is a fork
of [Jaxe](https://github.com/JaxeMaster/Jaxe) with its own launcher, tuned and tested first on AMD Radeon cards
(RX 6000 and newer). GeForce RTX and Intel Arc cards have the features it needs too.

> [!IMPORTANT]
> **No game files are included.** You need your own copy of the game, in a folder on your PC. ViCity is written
> for one build of the game, the Xbox Series one; another version may not run.

## Highlights

| | |
|---|---|
| **Made for Radeon** | A fix for Radeon "device removed" crashes (automatic on RX 6000, one switch on newer cards), Anti-Lag 2, and FSR 4 where the card has it. |
| **Upscaling** | FSR 4.1, 4.0 and 3.1, Intel XeSS and NVIDIA DLSS, from Native down to Ultra Performance. |
| **Frame generation** | FSR 2x and XeSS 2x on any card (XeSS 3x and 4x on Intel Arc), more through OptiScaler, and an experimental 2x generator of ViCity's own. |
| **One launcher** | Reads your PC, picks a profile, and explains each setting in plain words. |
| **PC setup check** | Driver, pagefile, GPU scheduling, free disk space and more, each with what to do about it. |
| **Safe updates** | A new build is checked against its SHA-256 before it is installed, and the files it replaces are kept until the game has started once. |
| **Mods, with care** | A Mods page lists every mod with its SHA-256 and turns it off, on or out. Adding one shows a warning first. |
| **Game files checked** | Your game folder is compared with the known files of the supported build. If something differs, Play names it and waits for your "I understand the risk". |
| **Extras** | HDR10, ultrawide, DualSense haptics (over USB) and adaptive triggers, a mod menu, save backups. |
| **Honest window title** | The game window names the console profile, ray tracing and upscaler, and shows the real frame rate with the generated one beside it. |

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/assets/launcher-home.png" alt="The launcher's Home page: profile cards and what is recommended for this PC"></td>
    <td width="50%"><img src="docs/assets/launcher-graphics.png" alt="The launcher's Graphics page: console profile, ray tracing, resolution, upscaler"></td>
  </tr>
  <tr>
    <td align="center"><sub><b>Home:</b> the profile for your PC, and Play</sub></td>
    <td align="center"><sub><b>Graphics:</b> every setting on top of the profile</sub></td>
  </tr>
  <tr>
    <td colspan="2"><img src="docs/assets/launcher-pc-setup.png" alt="The launcher's PC setup page: checks of the driver, GPU scheduling, Game Mode and the pagefile"></td>
  </tr>
  <tr>
    <td colspan="2" align="center"><sub><b>PC setup:</b> what Windows and your driver need, checked on your PC</sub></td>
  </tr>
</table>

<sub>The pictures show the launcher's preview with sample data, not a real PC.</sub>

## Quick start

> [!NOTE]
> **No ViCity package is published yet.** Until the first one is on the
> [Releases](https://github.com/saka-at/vicity/releases) page, ViCity has to be
> [built from source](#build-from-source) and packaged with `tools\package\package.ps1`. Ask in the
> [community](https://fluxer.gg/C2pOGQfG) if you are stuck.

With a package:

1. **Unpack** it into a new, empty folder.
2. **Start `vicity.exe`**, the launcher.
3. **Pick your game folder**: the one that holds `MicrosoftGame.Config` and the game's `.exe`.
4. **Leave the profile on Auto**, or choose one yourself (see [Profiles](#profiles)).
5. **Press Play.** The first Play needs the internet: it fetches the mod menu, and DLSS (about 60 MB) on a GeForce
   RTX card. Then the game's shaders are compiled once, with a progress bar. That can take 10 to 30 minutes; later
   starts are quick.

Open **PC setup** in the launcher before your first long session. It says if the driver is too old or the pagefile
too small.

## What you need

| | |
|---|---|
| **Windows** | Windows 10 or 11, 64-bit |
| **Graphics card** | One with ray tracing and mesh shaders (DirectX 12 Ultimate): Radeon RX 6000 or newer, GeForce RTX 20 or newer, or Intel Arc. The game needs ray tracing for its lighting. |
| **Video memory** | 8 GB for Low end, 12 GB for High end, 16 GB for Ultra |
| **Graphics driver** | AMD 24.1.1 or newer (RX 9000: 25.3.1 or newer), NVIDIA 572.16 or newer |
| **Memory** | 16 GB of RAM for Low end, 24 GB for High end, 32 GB for Ultra |
| **Pagefile** | Managed by Windows, or at least 32 GB |
| **Disk** | The game, plus 20 GB or more free for the shader cache (under 5 GB is too little) |

The launcher never refuses a PC. It warns on **PC setup**, and on a weaker PC it proposes lower settings and says
why.

## Profiles

A profile is the base for every setting. Anything you change on the other pages sits on top of it.

| Profile | Runs the game as | Meant for |
|---|---|---|
| **Auto** | Picked for your PC: Low end under 12 GB of video memory or 24 GB of RAM, otherwise High end | Everyone, to start with |
| **Low end** | Series S, 1080p, upscaler on Performance, lower detail | 8 GB cards with 16 GB of RAM |
| **High end** | Series X, 1080p, upscaler on Quality, the game's own detail | 12 GB cards and up; under 16 GB the launcher recommends Series S detail instead |
| **★ Ultra** | Series X, 1440p, upscaler on Ultra Quality, top detail | 16 GB cards with 32 GB of RAM |

On top of the profile, the **Detail preset** (Potato, Low, Medium, High, Ultra) moves textures, shadows, grass and
the rest in one step. Ray tracing stays on in every profile. The Home page also lists what it would **recommend
for this PC**; nothing changes until you take it.

Home shows the active detail preset and both distance settings. A saved High preset still takes precedence
when you select the Ultra profile. **Apply Ultra** previews the settings it will reset to restore full detail.
See [Ultra detail and pipeline readiness](docs/ultra-performance.md) for texture filtering, the memory limits
for graphics pipelines and how to read first-use counts in F3.

## The launcher

| Page | What it is for |
|---|---|
| **Home** | Your PC, the profile cards with four profile slots, quick settings, the game folder with its file check, **Tune** and Play. |
| **Graphics** | Console profile, ray tracing, resolution, ultrawide, HDR, upscaler and its quality, FSR version, frame rate cap, frame generation, Anti-Lag 2, streaming memory, the AMD crash fix. |
| **Detail** | The Detail preset and every single detail setting: textures, shadows, reflections, particles, motion blur, field of view, HDR brightness. |
| **Saves** | Your saves, the backups made before each Play, bringing a save in from or out to another PC or another install, and save presets to download (the Benchmark's among them). |
| **Mods** | Every mod in the game's mods folders, on or off, with size, date, version and SHA-256. Turn one off or on, add a `.dll`, `.asi` or `.zip`, or remove one to the recycle bin. |
| **System** | Window mode, controls and button icons, intro videos, the mod menu, mods, multiplayer, shader compiling, crash reports, a field for advanced switches, and the Switches and Controls guides. |
| **PC setup** | Checks of the driver, GPU scheduling, Game Mode, pagefile, free space, GPU timeout, long paths and Controlled folder access. One button sets the pagefile to Windows-managed, after asking. |
| **Tools** | Updates (and going back to the version before, until the game has started once), settings export, import and reset, moving the shader cache to another drive, XeSS, ANR and multiplayer downloads, feedback, saving the logs as one zip, copying the launch info, the guides and the changelog, and the install's folders. |

Point at a row to read what it does. A dot marks a setting you changed from its default, and changes save by
themselves. Press **Ctrl+K** to find a setting, **F5** or **Ctrl+Enter** to play, and **1** to **8** to switch pages.

Above Play, on every page, are **Join Fluxer**, **Support ViCity**, and the build's version with **Check updates**.

**Tune** (Home) finds the most world detail that holds a frame rate you pick (30 to 120 fps) on your PC. It runs the
game as a test, not to play: the game starts and closes by itself up to six times (up to 25 minutes), each time
loading your save and turning the camera, with less detail each time. Don't touch the mouse, keyboard or controller
meanwhile; **Stop** ends it. Your settings, saves and the files a start changes are copied first and put back
afterwards, also after a Stop or a crash. The result shows each step's frame rate and what it suggests; nothing
changes until you press **Use these settings**.

More about the launcher, its command line and its tests: [launcher/README.md](launcher/README.md).

## In the game

| Key | What it does |
|---|---|
| **F3** | Performance overlay: frame rate, upscaler, frame generation, ray tracing, memory |
| **F4** | Mod menu (VISE). It is on by default; **System › Mod menu** turns it off |
| **F7** | Multiplayer (sixm), when turned on under System. While it is on, story missions and the mod menu are off |
| **F10** | The game's settings menu, with the key bindings; what you change there is kept |
| **Alt+Enter** | Switches between borderless and a window |

**Controller only** disables keyboard and mouse gameplay bindings, even with no controller connected.
Use **Auto** to play with either device. Physical controllers are ignored while the game is in the background.
Scripted input continues to run.

The window title says what is really running:

```
ViCity | Series X | High end | RT on | FSR 4.1 Quality | 30 fps (60 with frame generation, held to the 60 Hz display)
```

The first frame rate is what the game draws. The one in brackets is what you see with generated frames, and it
says so when your display holds it back.

### Mods

The launcher's **Mods** page shows every `.dll` and `.asi` mod in the game's mods folders, on or off, and adds new
ones: pick or drop a `.dll`, `.asi` or `.zip`. It shows what it would add, each mod's SHA-256 and a warning first,
and adds nothing without a tick and a click. Turning a mod off moves it into a `disabled` folder beside it; turning it on moves it back. Remove puts it in
the recycle bin, after asking. **System › Mods** is the switch for all of them at once.

Only use mods from people you trust: a mod is a program and can do anything on your PC.

### Game files

At its start and before every Play, the launcher compares your game folder with the known files of the build ViCity
supports: every file there with the right size, and the game's program and the smaller files by SHA-256. **Full
check** on Home hashes every file: a few minutes on a fast SSD, longer on a hard disk. Files that have not changed
since are not read again. If files are missing or different, Play names them and starts only after you tick
**I understand the risk**. Your answer is kept for exactly those files; if one changes again, Play asks again.
Nothing is uploaded, and none of the game's files is changed.

## When something goes wrong

1. **Open PC setup** and fix what it marks. A fixed pagefile below 32 GB and an old driver are behind many crashes.
2. **A Radeon card "lost the device"** (the game closes and the log says `device removed`): set
   **Graphics › AMD crash fix** to **On (all AMD cards)**. On RX 6000 it is already on with Auto; on other Radeons
   the launcher offers it after such a crash. It can make shadows flicker on RX 9000.
3. **Things pop in late:** that is **System › Shader compiles in play** on **Smooth**, the default: the game does
   not wait for a shader it meets for the first time. **Complete** waits instead, so nothing is missing, but the
   game stutters until every shader is compiled.
4. **`bin\vicity-engine.exe` is gone:** your antivirus may have put it in quarantine. Restore it and allow the folder.
5. **Send it to us.** After a crash the launcher asks whether to send a report, and **Tools › Send feedback** works
   at any time. A report holds your card, processor, memory and Windows version, the build's version, your profile,
   the crash line, and the newest logs and settings (always with a crash report; with feedback only if you leave
   the box ticked). Your Windows user name, PC name and IPv4 addresses are taken out of the text first. Reports go
   to the team's channel; there is no reply. **Tools › Save logs** makes a zip instead, to attach yourself.
6. **Ask** in the [community on Fluxer](https://fluxer.gg/C2pOGQfG), or open an
   [issue](https://github.com/saka-at/vicity/issues).

<details>
<summary><b>Where things are stored</b></summary>

| What | Where |
|---|---|
| Settings | `vicity.ini` in the install folder |
| Logs | `logs\` in the install folder (`run-*.log`, `settings-*.txt`) |
| Saves and the game's own settings | `data\<title id>\` in the install folder |
| Mods | `mods\` in the install folder (also read: `bin\mods` and `%LOCALAPPDATA%\vicity\mods`) |
| Shader cache | `%LOCALAPPDATA%\vicity\cache`, or the folder named by `CacheDir` in `vicity.ini` |
| Files an update replaced | `.vicity-update\previous` in the install folder |

An update keeps your settings, saves, mods, caches and logs.

An install from before the rename to ViCity (with `jaxe.ps1`, `jaxe.ini` and `bin\jaxe.exe`) finds no update by
itself: unpack the package over it once and start the launcher. It takes over `jaxe.ini` as `vicity.ini`, keeps
`jaxe.ps1` as a script that starts `vicity.ps1` (so old shortcuts still work) and removes the old engine. The shader
cache and the other files under `%LOCALAPPDATA%\jaxe` are moved to `%LOCALAPPDATA%\vicity` the first time they are
needed (never copied; a junction stays at the old place). If `%LOCALAPPDATA%\vicity` already has a folder of the
same name that ViCity did not put there, the one under `jaxe` is used where it is and nothing is moved.

NVIDIA cards: if you set the shader heap with `nv-profile` before the rename, run it once more from an administrator
prompt in the install's `bin` folder, with the size you chose: `.\vicity-engine.exe nv-profile --mb 1024` (or
`--mb 2048`). The driver's profile "Jaxe (shader heap)" names the old engine (`jaxe.exe`); this adds
`vicity-engine.exe` to it.

</details>

<details>
<summary><b>Advanced switches</b></summary>

Almost everything is a setting in the launcher. For the rest, **System › Advanced switches** takes `NAME=value`
pairs separated by `;`, for example `CAPTION=detail ; FRAME_RATE=60`. They are applied last, over every other
setting. A name also works with `JAXE_` or `VICITY_` before it, in any letter case (`CAPTION`, `JAXE_CAPTION` and
`VICITY_CAPTION` are one switch; the later one given wins). A variable set outside the launcher (a shortcut, a
console) needs the prefix, `JAXE_CAPTION` or `VICITY_CAPTION`: the engine reads no names without one from the
environment, where names like `RT`, `HDR` or `DUMPS` belong to other programs too, and when both are set the `VICITY_`
one wins. The ones asked for most:

| Switch | Values | What it does |
|---|---|---|
| `FRAME_RATE` | `60`, `0` | Frame rate cap; `0` is uncapped |
| `RESOLUTION` | `3840x2160`, `2560x1440`, `1920x1080`, `1664x936`, `1280x720` | Output size |
| `UPSCALER` | `fsr`, `xess`, `dlss`, `off` | Upscaler |
| `FSR_VERSION` | `4.1`, `4.0`, `3.1` | Forces an FSR version |
| `FRAME_GENERATION` | `2x` | Frame generation, with `FRAME_GENERATOR` = `fsr` or `mv` |
| `XESS_FG` | `2`, `3`, `4` | XeSS frame generation |
| `ANTILAG2` | `1` | Anti-Lag 2 on Radeon |
| `HDR` | `1` | HDR10 output |
| `ANISOTROPY` | `0`, `1`, `2`, `4`, `8`, `16` | Set the maximum for ordinary mipmapped anisotropic samplers. Auto uses 16 for Ultra detail with full textures. Use 0 to keep original values. |
| `PRELOAD_GRAPHICS` | `0`, `1024` | Limit how many extra graphics pipelines stay ready between startup and first use. Automatic limits depend on RAM. Use 0 to disable this retention. |
| `PERF_OVERLAY` | `1`, `detail`, `fps` | Shows the F3 overlay from the start: compact, detailed, or the frame rate alone (F3 then goes on: compact, detailed, FPS only, off) |
| `CAPTION` | `detail`, `short`, `off` | Window title: with frame time and draws, the old short form, or left alone |
| `DS_HAPTICS` | `0`, `1` | DualSense haptics off, or forced on |
| `NO_MODS` | `1` | Loads no mods |
| `SESSION_WATCH` | `0` | Turns the once-a-minute log lines off |

</details>

<details>
<summary><b>Reading the log</b></summary>

- `memory:` (once a minute) ends with `process commit N MB; system commit N of N MB` (`system commit unknown`
  when Windows does not say it). Commit is memory the system has promised to back with RAM or the page file.
  Windows charges the graphics card's memory the game uses to it as well, so its commit is about its RAM in use plus
  its VRAM in use: a high figure alone is no leak. When the system commit reaches its limit (RAM plus page file),
  allocations fail: keep the page file system managed.
- `session watch: minute N` (once a minute): the frame rate and the wait for the GPU over the minute's seconds in
  the world, beside the best minute so far, and the memory by pool in MB with the change since the last line. A
  `session watch: frames wait for the GPU` warning says when that wait steps to 4 times the best minute's (and at
  least 20 ms), with what changed since the last good minute. `SESSION_WATCH=0` in Advanced switches turns both
  off (on by default).

</details>

## Build from source

You need Windows, the Visual Studio C++ build tools, and a current Windows SDK (for `dxc`, the shader compiler; the
`DXC` variable can name another one). The Rust toolchain is named in `rust-toolchain.toml`; rustup installs it by
itself. All commands start in the repository's folder.

```powershell
# the engine  ->  target\release\vicity-engine.exe  and  target\shader-replace
cargo build --release -p vicity

# the same on mimalloc instead of the system's heap (measured: more memory, no frame rate gained)
cargo build --release -p vicity --features mimalloc

# the launcher  ->  launcher\src-tauri\target\release\vicity.exe   (needs Node.js and pnpm)
cd launcher
pnpm install
pnpm tauri build --no-bundle
```

A full install also holds files that are not built here: the Direct3D 12 runtime in `bin\D3D12`, the FSR runtime in
`bin\fsr`, SDL3 and the Visual C++ runtime. `tools\package\package.ps1 -Version <version>` downloads them at fixed
versions, checks each against its SHA-256, and makes a complete package of your build in `target\package` (the same
script makes the releases). To try a build in an existing install instead, put:

- `target\release\vicity-engine.exe` into `bin\`
- the folder `target\shader-replace` into `bin\` too (the engine does not start without its replacement shaders)
- `vicity.exe` beside `vicity.ps1`

```powershell
cargo test --workspace --no-fail-fast                          # the engine's tests
cd launcher; pnpm install; pnpm build; cd src-tauri; cargo test    # the launcher's tests
```

<details>
<summary><b>What is where in this repository</b></summary>

| Path | What it holds |
|---|---|
| `apps/vicity` | The program itself: start-up, the Direct3D 12 runtime it brings, mods loading |
| `crates/vicity-core` | What every part shares: where your files live (never inside the repository), translations |
| `crates/vicity-pe`, `vicity-loader` | Reading the console program and running its code inside our process |
| `crates/vicity-hle` | The console's system calls, answered on Windows (input, audio, storage) |
| `crates/vicity-gpu` | The console's graphics on Direct3D 12: upscalers, frame generation, HDR, the window |
| `crates/vicity-shader` | The console's shaders turned into shaders for your card |
| `crates/vicity-formats`, `vicity-pipeline` | The console's data formats, and converting game data on your PC |
| `crates/vicity-game` | Everything that belongs to one game: its formats and the hooks in its code |
| `crates/vicity-coop`, `vicity-coop-shell`, `vicity-abi` | Two-player co-op (see `crates/vicity-coop/FRAMEWORK.md`) |
| `launcher` | The ViCity launcher (Tauri 2: Rust and TypeScript) |
| `release` | The classic PowerShell launcher and the bundled OptiScaler |
| `tools/gate`, `tools/vicity-gate` | Unattended test runs that judge a build: PASS, FAIL or ERROR, with frame rates |
| `tools/vicity-replay` | Plays one captured frame back outside the game, to study a graphics fault |
| `tools/vicity-bench-plugin`, `crates/vicity-tracy` | Measuring: a benchmark plugin and the Tracy profiler's hook |
| `tools/report-relay` | The small web service that carries crash reports and feedback to the team |
| `shaders/replace` | Hand-written replacement shaders |
| `locales` | The engine's translations |

</details>

Changes are welcome as pull requests against `main`. Say what you tested and on which card, and say so plainly when
a change was not run in the game.

## Community and support

- **[Fluxer](https://fluxer.gg/C2pOGQfG):** questions, help, and news of new builds.
- **[Issues](https://github.com/saka-at/vicity/issues):** bugs and ideas, best together with a report sent from the
  launcher.
- **[PayPal](https://paypal.me/sakacom):** if you want to support the work. ViCity itself is free.

## Credits and licence

ViCity is a fork of [Jaxe](https://github.com/JaxeMaster/Jaxe) and stands on its authors' work. Several
improvements were ported from other projects of the same family, named in the code where they are used: larp and
larp-amd, Darner, DropItLikeItsHot, vodka and VIctory-xmem.

Ported from Jaxe after the fork, with the people Jaxe's release notes and pull requests name for them:

- The shader rules by hash against GPU timeouts (`crates/vicity-shader/src/emit/by_hash/code.rs`, Jaxe v2026.12.10.1),
  which Jaxe took from **DexterZoo**'s hotfixes; the settings file's save retry (Jaxe v2026.12.10.1's F10 work, also
  thanks to DexterZoo).
- The rounded `v_rcp_f32` and the wave32 lane mask of `v_mbcnt` against 4x4 squares and dithering in glass (Jaxe pull
  request #30 by **DAIIZIK**, itself a port from larp), in the shader translator's `emit/lower.rs`.
- The camera turn clamp kept by default (Jaxe v2026.12.10.1).
- From Jaxe v2026.12.11.1: compute pipelines made by the workers, not in play; the F3 panel asking FSR for its version
  once; the controller after F10 closes (a community fix, Jaxe's notes say); a queued DirectStorage read holding its
  file and the depth twin's copy range clamped (both from a community fork Jaxe's notes do not name); laptop core placement; XeSS frame
  generation counted only once its swap chain is Intel's; no even pacing with XeSS frame generation.

Licensed under the **GNU General Public License v3.0 or later** (see [LICENSE](LICENSE)); this is a modified version
of GPL-3.0 code. Parts from others keep their own licences:

| Part | From | How it gets to you |
|---|---|---|
| OptiScaler | OptiScaler (GPL-3.0) | In this repository, under `release/optiscaler` |
| D3D12 Memory Allocator | AMD GPUOpen (MIT) | Source in `crates/vicity-gpu/d3d12ma` |
| NVIDIA Image Scaling | NVIDIA (MIT) | Source in `crates/vicity-gpu/src/nis` |
| AMD FidelityFX (FSR) | AMD | In the package (`bin\fsr`), loaded when the game runs |
| Direct3D 12 Agility SDK | Microsoft | In the package (`bin\D3D12`) |
| SDL3 | The SDL project (zlib) | In the package (`bin\SDL3.dll`), for game pads |
| Visual C++ runtime | Microsoft | In the package (`bin\`), so no separate install is needed |
| Intel XeSS, NVIDIA DLSS, Apex ANR | Intel, NVIDIA, apex-compute | Downloaded by the launcher when a setting needs them, at a fixed version and checked against a known hash |
| VISE mod menu | letilav0 (MIT) | Downloaded at the first Play, since the mod menu is on by default: its author's newest release, checked against that release's own checksums |
| sixm multiplayer | traidy2222 (GPL-3.0) | Downloaded when you turn multiplayer on: its author's newest release, with no hash check |
| VI-Ultrawide | outcome | Downloaded when you turn ultrawide on, at a fixed version and checked against a known hash |

ViCity is not affiliated with Microsoft, Xbox, or any game publisher. All trademarks belong to their owners.
