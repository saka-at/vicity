//! PC setup: read-only checks of what the game needs from Windows and the
//! card, each with a plain result and what to do about it. A fix is offered
//! only where it is safe and can be undone; the one that needs administrator
//! rights (the pagefile) lists exactly what it changes, and the window asks
//! before Windows' administrator prompt comes. The rest is advice with a link
//! to the Windows setting (or Microsoft's page) that changes it.
//!
//! Ported from a GPL-3.0-or-later project (its launcher's PC Setup page) and
//! the pagefile helper of another GPL-3.0-or-later project, re-implemented.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::fetch::R;
use crate::hardware::Hardware;
use crate::i18n::{tr, trn};

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Ok,
    Warn,
    Bad,
    Info,
}

/// A link under a check: a Windows setting, Microsoft's page, a folder (`open:<folder>`, the window's own).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Link {
    pub id: &'static str,
    pub label: String,
}

/// A fix the window can apply, with exactly what it changes.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Fix {
    pub label: String,
    pub changes: Vec<String>,
    /// Windows asks for administrator rights.
    pub admin: bool,
    /// Takes effect after Windows restarts.
    pub restart: bool,
    pub undo: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub id: &'static str,
    pub title: String,
    pub status: Status,
    pub detail: String,
    pub advice: Option<String>,
    pub links: Vec<Link>,
    pub fix: Option<Fix>,
}

impl Check {
    fn new(id: &'static str, title: &str, status: Status, detail: impl Into<String>) -> Self {
        Check {
            id,
            title: title.to_owned(),
            status,
            detail: detail.into(),
            advice: None,
            links: Vec::new(),
            fix: None,
        }
    }
    fn advice(mut self, a: impl Into<String>) -> Self {
        self.advice = Some(a.into());
        self
    }
    fn link(mut self, id: &'static str, label: String) -> Self {
        self.links.push(Link { id, label });
        self
    }
}

const GB: u64 = 1 << 30;

fn gb(bytes: u64) -> String {
    let g = bytes as f64 / GB as f64;
    if g >= 10.0 {
        format!("{g:.0} GB")
    } else {
        format!("{g:.1} GB")
    }
}

// ---------- graphics driver ----------

/// NVIDIA's version from the driver's file version `a.b.c.d`: the last digit of `c` and the four of `d`
/// (32.0.15.7216 is 572.16).
pub fn nvidia_version(driver: &str) -> Option<(u32, u32)> {
    let p: Vec<u32> = driver
        .trim()
        .split('.')
        .map(|x| x.parse().ok())
        .collect::<Option<_>>()?;
    let [_, _, c, d] = p[..] else { return None };
    if d > 9999 {
        return None;
    }
    let n = (c % 10) * 10000 + d;
    Some((n / 100, n % 100))
}

/// AMD Software's version (`RadeonSoftwareVersion`, e.g. 25.10.1) as three numbers.
pub fn amd_version(v: &str) -> Option<[u32; 3]> {
    let mut out = [0u32; 3];
    let mut n = 0;
    for part in v.trim().split('.') {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() || n == 3 {
            break;
        }
        out[n] = digits.parse().ok()?;
        n += 1;
    }
    (n >= 2).then_some(out)
}

/// The oldest NVIDIA driver the checks are happy with: the one DLSS 4 came with (the launcher fetches DLSS 310).
const MIN_NVIDIA: (u32, u32) = (572, 16);
/// The oldest AMD Software: the first of 2024 (Anti-Lag 2 needs a driver of 2024 or newer).
const MIN_AMD: [u32; 3] = [24, 1, 1];
/// RX 9000 (RDNA 4) cards: the first driver for them, with FSR 4.
const MIN_AMD_RDNA4: [u32; 3] = [25, 3, 1];

/// The card's driver as its registry key gives it.
#[derive(Default, Clone, Debug)]
pub struct Driver {
    pub version: String,
    pub date: String,
    /// AMD Software's own version (AMD only).
    pub radeon: String,
}

pub fn check_driver(hw: &Hardware, d: Option<&Driver>) -> Check {
    let title = &tr!("pcsetup.driver.title");
    let Some(d) = d.filter(|d| !d.version.is_empty()) else {
        return Check::new(
            "driver",
            title,
            Status::Info,
            tr!("pcsetup.driver.unread", card = or_card(hw)),
        );
    };
    // "<card>: driver <version>." with the date where the driver has one.
    let driver_line = |card: &str, version: &str| {
        if d.date.is_empty() {
            tr!("pcsetup.driver.version", card = card, version = version)
        } else {
            tr!(
                "pcsetup.driver.version_dated",
                card = card,
                version = version,
                date = d.date
            )
        }
    };
    match hw.vendor.as_str() {
        "NVIDIA" => {
            let Some((ma, mi)) = nvidia_version(&d.version) else {
                return Check::new(
                    "driver",
                    title,
                    Status::Info,
                    driver_line(&hw.gpu, &d.version),
                );
            };
            let detail = driver_line(&hw.gpu, &format!("{ma}.{mi:02}"));
            if (ma, mi) >= MIN_NVIDIA {
                Check::new("driver", title, Status::Ok, detail)
            } else {
                Check::new("driver", title, Status::Warn, detail)
                    .advice(tr!(
                        "pcsetup.driver.nvidia_old",
                        version = format!("{}.{:02}", MIN_NVIDIA.0, MIN_NVIDIA.1)
                    ))
                    .link("nvidia-driver", tr!("pcsetup.link.nvidia_drivers"))
            }
        }
        "AMD" => {
            let min = if hw.family == "RDNA4" {
                MIN_AMD_RDNA4
            } else {
                MIN_AMD
            };
            let Some(v) = amd_version(&d.radeon) else {
                let detail = if d.date.is_empty() {
                    tr!(
                        "pcsetup.driver.amd_unread",
                        card = hw.gpu,
                        version = d.version
                    )
                } else {
                    tr!(
                        "pcsetup.driver.amd_unread_dated",
                        card = hw.gpu,
                        version = d.version,
                        date = d.date
                    )
                };
                return Check::new("driver", title, Status::Info, detail)
                    .link("amd-driver", tr!("pcsetup.link.amd_drivers"));
            };
            let detail = if d.date.is_empty() {
                tr!(
                    "pcsetup.driver.amd",
                    card = hw.gpu,
                    version = d.radeon.trim()
                )
            } else {
                tr!(
                    "pcsetup.driver.amd_dated",
                    card = hw.gpu,
                    version = d.radeon.trim(),
                    date = d.date
                )
            };
            if v >= min {
                Check::new("driver", title, Status::Ok, detail)
            } else {
                let version = format!("{}.{}.{}", min[0], min[1], min[2]);
                let advice = if hw.family == "RDNA4" {
                    tr!("pcsetup.driver.amd_old_rx9000", version = version)
                } else {
                    tr!("pcsetup.driver.amd_old", version = version)
                };
                Check::new("driver", title, Status::Warn, detail)
                    .advice(advice)
                    .link("amd-driver", tr!("pcsetup.link.amd_drivers"))
            }
        }
        _ => Check::new(
            "driver",
            title,
            Status::Info,
            driver_line(&or_card(hw), &d.version),
        ),
    }
}

fn or_card(hw: &Hardware) -> String {
    if hw.gpu.is_empty() {
        tr!("pcsetup.driver.the_card")
    } else {
        hw.gpu.clone()
    }
}

// ---------- Windows settings ----------

#[path = "hags.rs"]
mod hags;

fn check_hags(live: Option<(String, hags::State)>) -> Check {
    let title = &tr!("pcsetup.hags.title");
    let Some((gpu, state)) = live else {
        return Check::new("hags", title, Status::Info, tr!("pcsetup.hags.unset"))
            .link("graphics", tr!("pcsetup.link.graphics"));
    };
    let (status, detail) = match state {
        hags::State::On => (Status::Ok, tr!("pcsetup.on")),
        hags::State::Unsupported => (Status::Info, tr!("pcsetup.hags.unsupported")),
        hags::State::Off if crate::hardware::is_rtx(&gpu) => {
            (Status::Warn, tr!("pcsetup.hags.off_rtx"))
        }
        hags::State::Off => (Status::Info, tr!("pcsetup.hags.off")),
    };
    let check = Check::new("hags", title, status, format!("{gpu} \u{00b7} {detail}"));
    if state == hags::State::Off {
        check
            .advice(tr!("pcsetup.hags.advice"))
            .link("graphics", tr!("pcsetup.link.graphics"))
    } else {
        check
    }
}

/// Windows Game Mode (`AutoGameModeEnabled` under the user's GameBar key; none means on, Windows' default).
pub fn check_game_mode(auto: Option<u32>) -> Check {
    let title = &tr!("pcsetup.gamemode.title");
    match auto {
        Some(0) => Check::new("gamemode", title, Status::Warn, tr!("pcsetup.gamemode.off"))
            .advice(tr!("pcsetup.gamemode.advice"))
            .link("gamemode", tr!("pcsetup.link.gamemode")),
        _ => Check::new("gamemode", title, Status::Ok, tr!("pcsetup.on"))
            .link("gamemode", tr!("pcsetup.link.gamemode")),
    }
}

/// How the pagefile is set (`PagingFiles` under Memory Management).
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Paging {
    /// No pagefile.
    Off,
    /// Windows sizes it (on every drive, or on one: `?:\pagefile.sys`, `C:\pagefile.sys 0 0`, a name alone).
    Managed,
    /// Fixed sizes: the sum of their maxima in MB.
    Custom(u64),
}

pub fn parse_paging(entries: &[String]) -> Paging {
    let mut max_total = 0u64;
    let mut any = false;
    for e in entries {
        let e = e.trim();
        if e.is_empty() {
            continue;
        }
        any = true;
        if e.starts_with("?:") {
            return Paging::Managed;
        }
        let nums: Vec<u64> = e
            .split_whitespace()
            .skip(1)
            .filter_map(|p| p.parse().ok())
            .collect();
        match nums[..] {
            [init, max] if init == 0 && max == 0 => return Paging::Managed,
            [init, max] => max_total += max.max(init),
            _ => return Paging::Managed,
        }
    }
    if any {
        Paging::Custom(max_total)
    } else {
        Paging::Off
    }
}

/// A pagefile whose maximum is below this many MB is small for the game (32,000 typed by hand passes).
const MIN_PAGEFILE_MB: u64 = 32_000;

/// The pagefile against the PC's memory. `ram` and `limit` (the commit limit: memory plus pagefile now) in bytes.
pub fn check_pagefile(p: Option<&Paging>, entries: &[String], ram: u64, limit: u64) -> Check {
    let title = &tr!("pcsetup.pagefile.title");
    let now = if limit > ram {
        format!(
            " {}",
            tr!(
                "pcsetup.pagefile.now",
                pagefile = gb(limit - ram),
                ram = gb(ram),
                total = gb(limit)
            )
        )
    } else {
        String::new()
    };
    let why = tr!("pcsetup.pagefile.why");
    let c = match p {
        None => {
            return Check::new(
                "pagefile",
                title,
                Status::Info,
                tr!("pcsetup.pagefile.unread"),
            );
        }
        Some(Paging::Managed) => {
            return Check::new(
                "pagefile",
                title,
                Status::Ok,
                format!("{}{now}", tr!("pcsetup.pagefile.managed")),
            )
            .link("virtualmemory", tr!("pcsetup.link.virtualmemory"));
        }
        Some(Paging::Custom(mb)) if *mb >= MIN_PAGEFILE_MB => {
            return Check::new(
                "pagefile",
                title,
                Status::Ok,
                format!("{}{now}", tr!("pcsetup.pagefile.fixed", size = mb / 1024)),
            )
            .link("virtualmemory", tr!("pcsetup.link.virtualmemory"));
        }
        Some(Paging::Custom(mb)) => Check::new(
            "pagefile",
            title,
            Status::Warn,
            format!(
                "{}{now} {why}",
                tr!(
                    "pcsetup.pagefile.fixed",
                    size = format!("{:.1}", *mb as f64 / 1024.0)
                )
            ),
        ),
        Some(Paging::Off) => Check::new(
            "pagefile",
            title,
            Status::Bad,
            format!("{}{now} {why}", tr!("pcsetup.off")),
        ),
    };
    let set_now = if entries.is_empty() {
        tr!("pcsetup.pagefile.none")
    } else {
        entries
            .iter()
            .map(|e| e.trim())
            .collect::<Vec<_>>()
            .join("; ")
    };
    Check {
        fix: Some(Fix {
            label: tr!("pcsetup.pagefile.fix"),
            changes: vec![
                tr!("pcsetup.pagefile.change_auto"),
                tr!("pcsetup.pagefile.change_replace", setting = set_now),
            ],
            admin: true,
            restart: true,
            undo: tr!("pcsetup.pagefile.undo"),
        }),
        ..c
    }
    .advice(tr!("pcsetup.pagefile.advice"))
    .link("virtualmemory", tr!("pcsetup.link.virtualmemory"))
}

/// Free space on the shader cache's drive.
pub fn check_disk(free: Option<u64>, cache: &Path) -> Check {
    let title = &tr!("pcsetup.disk.title");
    let Some(free) = free else {
        return Check::new(
            "disk",
            title,
            Status::Info,
            tr!("pcsetup.disk.unread", path = cache.display()),
        );
    };
    let detail = tr!("pcsetup.disk.free", size = gb(free), path = cache.display());
    let c = if free < 5 * GB {
        Check::new("disk", title, Status::Bad, detail)
    } else if free < 20 * GB {
        Check::new("disk", title, Status::Warn, detail)
    } else {
        return Check::new("disk", title, Status::Ok, detail)
            .link("open:cache", tr!("pcsetup.link.cache"));
    };
    c.advice(tr!("pcsetup.disk.advice"))
        .link("storage", tr!("pcsetup.link.storage"))
        .link("open:cache", tr!("pcsetup.link.cache"))
}

/// Windows' timeout for a card that stops answering (TDR): `TdrLevel` (0 off, default 3), `TdrDelay` (seconds,
/// default 2), `TdrDdiDelay` (default 5).
pub fn check_tdr(level: Option<u32>, delay: Option<u32>, ddi: Option<u32>) -> Check {
    let title = &tr!("pcsetup.tdr.title");
    let shown = |v: Option<u32>, d: u32| {
        v.map_or(tr!("pcsetup.tdr.seconds_default", s = d), |v| {
            tr!("pcsetup.tdr.seconds", s = v)
        })
    };
    let values = tr!(
        "pcsetup.tdr.values",
        delay = shown(delay, 2),
        ddi = shown(ddi, 5)
    );
    let docs = tr!("pcsetup.tdr.docs");
    if level == Some(0) {
        return Check::new(
            "tdr",
            title,
            Status::Warn,
            tr!("pcsetup.tdr.off", values = values),
        )
        .advice(tr!("pcsetup.tdr.advice_level", docs = docs))
        .link("tdr", tr!("pcsetup.link.tdr"));
    }
    if delay.is_some_and(|d| d < 2) {
        return Check::new(
            "tdr",
            title,
            Status::Warn,
            tr!("pcsetup.tdr.short", values = values),
        )
        .advice(tr!("pcsetup.tdr.advice_delay", docs = docs))
        .link("tdr", tr!("pcsetup.link.tdr"));
    }
    let detail = if level.is_none() && delay.is_none() && ddi.is_none() {
        tr!("pcsetup.tdr.defaults")
    } else {
        values
    };
    Check::new("tdr", title, Status::Ok, detail).link("tdr", tr!("pcsetup.link.tdr"))
}

/// Paths over 260 characters, for programs that do not opt in, need `LongPathsEnabled`. `longest` is the longest
/// path found in the game and install folders.
pub fn check_long_paths(enabled: Option<u32>, longest: Option<(usize, String)>) -> Check {
    let title = &tr!("pcsetup.longpaths.title");
    if enabled == Some(1) {
        return Check::new("longpaths", title, Status::Ok, tr!("pcsetup.longpaths.on"));
    }
    match longest {
        Some((n, p)) if n >= 240 => Check::new(
            "longpaths",
            title,
            Status::Warn,
            trn!("pcsetup.longpaths.long", n, path = p),
        )
        .advice(tr!("pcsetup.longpaths.advice"))
        .link("longpaths", tr!("pcsetup.link.longpaths")),
        Some((n, _)) => Check::new(
            "longpaths",
            title,
            Status::Ok,
            trn!("pcsetup.longpaths.longest", n),
        ),
        None => Check::new(
            "longpaths",
            title,
            Status::Info,
            tr!("pcsetup.longpaths.no_game"),
        ),
    }
}

/// Microsoft Defender's Controlled folder access (1 on, 2 audit only) and the game's folders inside the folders it
/// protects.
pub fn check_cfa(state: Option<u32>, inside: &[(String, String)]) -> Check {
    let title = &tr!("pcsetup.cfa.title");
    match state {
        Some(1) if !inside.is_empty() => {
            let list = inside
                .iter()
                .map(|(what, f)| tr!("pcsetup.cfa.inside", what = what, folder = f))
                .collect::<Vec<_>>()
                .join("; ");
            Check::new(
                "cfa",
                title,
                Status::Warn,
                tr!("pcsetup.cfa.on_inside", list = list),
            )
            .advice(tr!("pcsetup.cfa.advice"))
            .link("defender", tr!("pcsetup.link.defender"))
        }
        Some(1) => Check::new("cfa", title, Status::Ok, tr!("pcsetup.cfa.on_outside")),
        Some(2) => Check::new("cfa", title, Status::Info, tr!("pcsetup.cfa.audit")),
        Some(_) | None => Check::new("cfa", title, Status::Ok, tr!("pcsetup.off")),
    }
}

/// Whether `path` is `dir` or inside it (Windows' paths: case ignored).
pub fn inside(path: &Path, dir: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let (p, d) = (norm(path), norm(dir));
    !d.is_empty() && (p == d || p.starts_with(&format!("{d}\\")))
}

/// The longest path under `dirs` (at most `budget` entries looked at in all).
pub fn longest_path(dirs: &[&Path], budget: usize) -> Option<(usize, String)> {
    let mut best: Option<(usize, String)> = None;
    let mut left = budget;
    let mut stack: Vec<PathBuf> = dirs
        .iter()
        .filter(|d| d.is_dir())
        .map(|d| d.to_path_buf())
        .collect();
    if stack.is_empty() {
        return None;
    }
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            if left == 0 {
                return best;
            }
            left -= 1;
            let p = e.path();
            let s = p.to_string_lossy().into_owned();
            let n = s.encode_utf16().count();
            if best.as_ref().is_none_or(|b| n > b.0) {
                best = Some((n, s));
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(p);
            }
        }
    }
    best
}

// ---------- reading Windows ----------

#[cfg(windows)]
mod win {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_MULTI_SZ,
        RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::HSTRING;

    pub const HKLM: HKEY = HKEY_LOCAL_MACHINE;
    pub const HKCU: HKEY = HKEY_CURRENT_USER;

    pub fn dword(root: HKEY, key: &str, name: &str) -> Option<u32> {
        let mut v = 0u32;
        let mut size = 4u32;
        // SAFETY: a DWORD out value and its size.
        let r = unsafe {
            RegGetValueW(
                root,
                &HSTRING::from(key),
                &HSTRING::from(name),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut v).cast()),
                Some(&mut size),
            )
        };
        r.is_ok().then_some(v)
    }

    fn raw(
        root: HKEY,
        key: &str,
        name: &str,
        flags: windows::Win32::System::Registry::REG_ROUTINE_FLAGS,
    ) -> Option<Vec<u16>> {
        let (k, n) = (HSTRING::from(key), HSTRING::from(name));
        let mut size = 0u32;
        // SAFETY: the size asked first, then a buffer of that size.
        unsafe {
            if RegGetValueW(root, &k, &n, flags, None, None, Some(&mut size)).is_err() || size < 2 {
                return None;
            }
            let mut buf = vec![0u16; size as usize / 2 + 1];
            let mut got = (buf.len() * 2) as u32;
            if RegGetValueW(
                root,
                &k,
                &n,
                flags,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut got),
            )
            .is_err()
            {
                return None;
            }
            buf.truncate(got as usize / 2);
            Some(buf)
        }
    }

    pub fn string(root: HKEY, key: &str, name: &str) -> Option<String> {
        let b = raw(root, key, name, RRF_RT_REG_SZ)?;
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        Some(String::from_utf16_lossy(&b[..end]).trim().to_owned())
    }

    pub fn multi(root: HKEY, key: &str, name: &str) -> Option<Vec<String>> {
        let b = raw(root, key, name, RRF_RT_REG_MULTI_SZ)?;
        Some(
            b.split(|&c| c == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf16_lossy)
                .collect(),
        )
    }

    /// A known folder's path (Documents, Desktop, ...).
    pub fn known(id: &windows::core::GUID) -> Option<std::path::PathBuf> {
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
        // SAFETY: the returned string is copied, then freed as the call requires.
        unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as _));
            s.map(Into::into)
        }
    }
}

// Registry keys: names. i18n-ignore-start
const MEMORY_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management";
const GRAPHICS_KEY: &str = r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers";
const DISPLAY_CLASS: &str =
    r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
const CFA_KEY: &str =
    r"SOFTWARE\Microsoft\Windows Defender\Windows Defender Exploit Guard\Controlled Folder Access";
const CFA_POLICY: &str = r"SOFTWARE\Policies\Microsoft\Windows Defender\Windows Defender Exploit Guard\Controlled Folder Access";
// i18n-ignore-end

/// The pagefile's entries as Windows keeps them.
#[cfg(windows)]
pub fn paging_entries() -> Option<Vec<String>> {
    win::multi(win::HKLM, MEMORY_KEY, "PagingFiles")
}

#[cfg(not(windows))]
pub fn paging_entries() -> Option<Vec<String>> {
    None
}

/// The driver key of the card named `gpu` (the display class's subkey whose DriverDesc is its name, as `vicity.ps1`
/// finds the card's memory).
#[cfg(windows)]
fn driver(gpu: &str) -> Option<Driver> {
    (0..64).find_map(|i| {
        let key = format!("{DISPLAY_CLASS}\\{i:04}");
        let desc = win::string(win::HKLM, &key, "DriverDesc")?;
        if !desc.eq_ignore_ascii_case(gpu.trim()) {
            return None;
        }
        Some(Driver {
            version: win::string(win::HKLM, &key, "DriverVersion").unwrap_or_default(),
            date: win::string(win::HKLM, &key, "DriverDate").unwrap_or_default(),
            radeon: win::string(win::HKLM, &key, "RadeonSoftwareVersion").unwrap_or_default(),
        })
    })
}

/// RAM and the commit limit (RAM plus pagefile now), in bytes.
#[cfg(windows)]
fn memory() -> (u64, u64) {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the struct with its size set.
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() {
        (m.ullTotalPhys, m.ullTotalPageFile)
    } else {
        (0, 0)
    }
}

/// What the checks look at besides the PC: the folders.
pub struct Input<'a> {
    pub hw: &'a Hardware,
    pub root: &'a Path,
    pub game_dir: Option<PathBuf>,
    pub cache_dir: PathBuf,
}

/// Every check, in the page's order.
#[cfg(windows)]
pub fn run(inp: &Input) -> Vec<Check> {
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Favorites, FOLDERID_Music,
        FOLDERID_Pictures, FOLDERID_Videos,
    };
    let hw = inp.hw;
    let mut out = vec![check_driver(hw, driver(&hw.gpu).as_ref())];
    out.push(check_hags(hags::read()));
    out.push(check_game_mode(win::dword(
        win::HKCU,
        r"Software\Microsoft\GameBar",
        "AutoGameModeEnabled",
    )));
    let entries = paging_entries();
    let (ram, limit) = memory();
    out.push(check_pagefile(
        entries.as_ref().map(|e| parse_paging(e)).as_ref(),
        entries.as_deref().unwrap_or_default(),
        ram,
        limit,
    ));
    out.push(check_disk(
        crate::update::free_bytes(&inp.cache_dir),
        &inp.cache_dir,
    ));
    out.push(check_tdr(
        win::dword(win::HKLM, GRAPHICS_KEY, "TdrLevel"),
        win::dword(win::HKLM, GRAPHICS_KEY, "TdrDelay"),
        win::dword(win::HKLM, GRAPHICS_KEY, "TdrDdiDelay"),
    ));
    let longest = inp
        .game_dir
        .as_ref()
        .and_then(|g| longest_path(&[g.as_path(), inp.root], 200_000));
    out.push(check_long_paths(
        win::dword(
            win::HKLM,
            r"SYSTEM\CurrentControlSet\Control\FileSystem",
            "LongPathsEnabled",
        ),
        longest,
    ));
    let cfa = win::dword(win::HKLM, CFA_POLICY, "EnableControlledFolderAccess")
        .or_else(|| win::dword(win::HKLM, CFA_KEY, "EnableControlledFolderAccess"));
    let protected: Vec<(PathBuf, String)> = [
        (&FOLDERID_Documents, tr!("pcsetup.folder.documents")),
        (&FOLDERID_Desktop, tr!("pcsetup.folder.desktop")),
        (&FOLDERID_Pictures, tr!("pcsetup.folder.pictures")),
        (&FOLDERID_Videos, tr!("pcsetup.folder.videos")),
        (&FOLDERID_Music, tr!("pcsetup.folder.music")),
        (&FOLDERID_Favorites, tr!("pcsetup.folder.favorites")),
    ]
    .into_iter()
    .filter_map(|(id, name)| win::known(id).map(|p| (p, name)))
    .collect();
    let mut hits = Vec::new();
    for (what, p) in [
        (tr!("pcsetup.cfa.the_install"), Some(inp.root)),
        (tr!("pcsetup.cfa.the_game_folder"), inp.game_dir.as_deref()),
    ] {
        let Some(p) = p else { continue };
        if let Some((_, name)) = protected.iter().find(|(d, _)| inside(p, d)) {
            hits.push((what, name.clone()));
        }
    }
    out.push(check_cfa(cfa, &hits));
    out
}

#[cfg(not(windows))]
pub fn run(_inp: &Input) -> Vec<Check> {
    Vec::new()
}

/// The ViCity community on Fluxer (the rail's Join Fluxer button, link `fluxer`).
pub const FLUXER_INVITE: &str = "https://fluxer.gg/C2pOGQfG";
/// The PayPal page that supports ViCity (the rail's Support button, link `support`). Empty: no Support button.
pub const SUPPORT_PAYPAL: &str = "https://paypal.me/sakacom";

/// A community address that may be opened: https, with nothing that a command line (explorer.exe's) could split,
/// quote or expand (`%` only as an escape such as `%40`). Anything else opens nothing.
fn community(url: &'static str) -> Option<&'static str> {
    let rest = url.strip_prefix("https://")?;
    let b = url.as_bytes();
    let escape = |i: usize| {
        b.get(i + 1..i + 3)
            .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit))
    };
    let plain = b.iter().enumerate().all(|(i, &c)| {
        c.is_ascii_graphic()
            && !matches!(c, b'"' | b'\\' | b'^' | b'`' | b',' | b'<' | b'>' | b'|')
            && (c != b'%' || escape(i))
    });
    (!rest.is_empty() && plain).then_some(url)
}

/// Whether the Support button has somewhere to go (the window shows it only then).
pub fn has_support() -> bool {
    link_target("support").is_some()
}

/// What a link of a check or a community button opens: a Windows setting, Microsoft's (or the card maker's) page,
/// or the community's. Fixed here, so the window cannot have anything else opened.
pub fn link_target(id: &str) -> Option<&'static str> {
    if let Some(key) = id.strip_prefix("mod:") {
        return crate::mods::guide(key);
    }
    if let Some(key) = id.strip_prefix("queue:") {
        return crate::discover::queue_link(key);
    }
    Some(match id {
        "download:xess" => "https://github.com/intel/xess/releases/tag/v3.0.2",
        "download:dlss" => {
            "https://github.com/NVIDIA/DLSS/tree/9981c6350dc58c0ce21f024fd65e31e851c31689/lib/Windows_x86_64/rel"
        }
        "download:anr" => "https://github.com/apex-compute/ANR/releases/tag/FG-V.B20",
        "download:sixm" => "https://github.com/traidy2222/sixm/releases",
        "portwatch" => "https://portwatch-vi.xyz/mods/",
        "fluxer" => return community(FLUXER_INVITE),
        "support" => return community(SUPPORT_PAYPAL),
        "graphics" => "ms-settings:display-advancedgraphics",
        "gamemode" => "ms-settings:gaming-gamemode",
        "storage" => "ms-settings:storagesense",
        "defender" => "windowsdefender://ransomwareprotection",
        "tdr" => "https://learn.microsoft.com/windows-hardware/drivers/display/tdr-registry-keys",
        "longpaths" => {
            "https://learn.microsoft.com/windows/win32/fileio/maximum-file-path-limitation"
        }
        "amd-driver" => "https://www.amd.com/en/support/download/drivers.html",
        "nvidia-driver" => "https://www.nvidia.com/en-us/drivers/",
        // Windows' own dialog with the Virtual memory button (System Properties › Advanced › Performance).
        "virtualmemory" => "SystemPropertiesPerformance.exe",
        _ => return None,
    })
}

/// Opens link `id` (see [`link_target`]).
pub fn open_link(id: &str) -> R<()> {
    let t = link_target(id).ok_or_else(|| tr!("pcsetup.unknown_link", id = id))?;
    // A program of Windows' own is a bare file name; an address (`https:`, `ms-settings:`) never runs as one.
    let r = if !t.contains(':') && t.ends_with(".exe") {
        std::process::Command::new(system_dir().join(t)).spawn()
    } else {
        std::process::Command::new("explorer.exe").arg(t).spawn()
    };
    r.map(drop).map_err(|e| e.to_string())
}

fn system_dir() -> PathBuf {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
        let mut buf = [0u16; 260];
        // SAFETY: a buffer and its length.
        let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
        if n > 0 && n < buf.len() {
            return PathBuf::from(String::from_utf16_lossy(&buf[..n]));
        }
    }
    PathBuf::from(r"C:\Windows\System32")
}

// ---------- the fix ----------

/// The pagefile fix's script, run elevated: Windows manages the pagefile (Win32_ComputerSystem's own switch). No
/// value from outside goes in. Its modules come from Windows' own PowerShell folder only (not from the user's
/// Documents, which PowerShell would search first).
// A script, not text. i18n-ignore-start
const PAGEFILE_SCRIPT: &str = r"$ErrorActionPreference = 'Stop'
$env:PSModulePath = $PSHOME + '\Modules'
Import-Module ($PSHOME + '\Modules\CimCmdlets')
$cs = Get-CimInstance -ClassName Win32_ComputerSystem
Set-CimInstance -InputObject $cs -Property @{ AutomaticManagedPagefile = $true }
exit 0
";
// i18n-ignore-end

/// Base64 of `text` in UTF-16LE, as PowerShell's `-EncodedCommand` takes it.
pub fn encoded_command(text: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Runs PowerShell with `script` as administrator: Windows' prompt comes, and the answer is waited for.
#[cfg(windows)]
fn run_elevated(script: &str) -> R<()> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, w};
    let file = HSTRING::from(
        system_dir()
            .join(r"WindowsPowerShell\v1.0\powershell.exe")
            .as_os_str(),
    );
    let params = HSTRING::from(format!(
        "-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {}", // i18n-ignore
        encoded_command(script)
    ));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpParameters: windows::core::PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call; the process handle it returns is waited on and closed.
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            return Err(if e.code() == ERROR_CANCELLED.to_hresult() {
                tr!("pcsetup.fix.declined")
            } else {
                tr!("pcsetup.fix.not_changed", error = e)
            });
        }
        if info.hProcess.is_invalid() {
            return Err(tr!("pcsetup.fix.no_powershell"));
        }
        let waited = WaitForSingleObject(info.hProcess, 120_000);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if waited != WAIT_OBJECT_0 {
            return Err(tr!("pcsetup.fix.too_long"));
        }
        if code != 0 {
            return Err(tr!("pcsetup.fix.exit_code", code = code));
        }
    }
    Ok(())
}

/// Applies the fix of check `id` (asked for in the window first); the text to show.
#[cfg(windows)]
pub fn fix(id: &str, root: &Path) -> R<String> {
    if id != "pagefile" {
        return Err(tr!("pcsetup.fix.none", id = id));
    }
    let before = paging_entries().ok_or_else(|| tr!("pcsetup.fix.unread"))?;
    // Only where the page offers it: a pagefile that is off or smaller than the game needs.
    match parse_paging(&before) {
        Paging::Managed => return Ok(tr!("pcsetup.fix.already")),
        Paging::Custom(mb) if mb >= MIN_PAGEFILE_MB => {
            return Err(tr!("pcsetup.fix.large_enough"));
        }
        _ => {}
    }
    let logs = root.join("logs");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let saved = logs.join(format!("pagefile-before-{stamp}.txt"));
    fs::create_dir_all(&logs)
        .and_then(|()| {
            fs::write(
                &saved,
                // A log file: English.
                format!(
                    "The pagefile before ViCity's PC setup let Windows manage it.\r\nPagingFiles:\r\n{}\r\n", // i18n-ignore
                    if before.is_empty() {
                        "(none)".to_owned()
                    } else {
                        before.join("\r\n")
                    }
                ),
            )
        })
        .map_err(|e| tr!("pcsetup.fix.not_saved", error = e))?;
    run_elevated(PAGEFILE_SCRIPT)?;
    match paging_entries().map(|e| parse_paging(&e)) {
        Some(Paging::Managed) => Ok(tr!(
            "pcsetup.fix.done",
            file = saved.file_name().unwrap_or_default().to_string_lossy()
        )),
        _ => Err(tr!("pcsetup.fix.not_taken")),
    }
}

#[cfg(not(windows))]
pub fn fix(id: &str, _root: &Path) -> R<String> {
    Err(tr!("pcsetup.fix.none", id = id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hw(vendor: &str, gpu: &str, family: &str, rtx: bool) -> Hardware {
        Hardware {
            gpu: gpu.into(),
            vendor: vendor.into(),
            family: family.into(),
            rtx,
            ..Default::default()
        }
    }

    #[test]
    fn driver_versions() {
        assert_eq!(nvidia_version("32.0.15.7216"), Some((572, 16)));
        assert_eq!(nvidia_version("32.0.16.2147"), Some((621, 47)));
        assert_eq!(nvidia_version("31.0.15.5222"), Some((552, 22)));
        assert_eq!(nvidia_version("32.0.15"), None);
        assert_eq!(nvidia_version("x.0.15.7216"), None);
        assert_eq!(amd_version("25.10.1"), Some([25, 10, 1]));
        assert_eq!(amd_version("24.12.1 (WHQL)"), Some([24, 12, 1]));
        assert_eq!(amd_version("25.3"), Some([25, 3, 0]));
        assert_eq!(amd_version(""), None);
        let nv = hw("NVIDIA", "NVIDIA GeForce RTX 5050", "Other", true);
        let d = |v: &str, r: &str| Driver {
            version: v.into(),
            date: "1-30-2025".into(),
            radeon: r.into(),
        };
        assert_eq!(
            check_driver(&nv, Some(&d("32.0.15.7216", ""))).status,
            Status::Ok
        );
        let old = check_driver(&nv, Some(&d("31.0.15.5222", "")));
        assert_eq!(old.status, Status::Warn);
        assert!(old.detail.contains("552.22"), "{}", old.detail);
        assert_eq!(check_driver(&nv, None).status, Status::Info);
        let rx = hw("AMD", "AMD Radeon RX 9070 XT", "RDNA4", false);
        assert_eq!(
            check_driver(&rx, Some(&d("32.0.21025.1024", "25.10.1"))).status,
            Status::Ok
        );
        assert_eq!(
            check_driver(&rx, Some(&d("32.0.12011.1036", "24.12.1"))).status,
            Status::Warn
        );
        let rx7 = hw("AMD", "AMD Radeon RX 7800 XT", "RDNA3", false);
        assert_eq!(
            check_driver(&rx7, Some(&d("32.0.12011.1036", "24.12.1"))).status,
            Status::Ok
        );
        assert_eq!(
            check_driver(&rx7, Some(&d("31.0.22023.1014", "23.12.1"))).status,
            Status::Warn
        );
        assert_eq!(
            check_driver(&rx7, Some(&d("31.0.22023.1014", ""))).status,
            Status::Info
        );
    }

    #[test]
    fn windows_switches() {
        let nv = "NVIDIA GeForce RTX 5050";
        let rx = "AMD Radeon RX 9070 XT";
        let on = check_hags(Some((rx.into(), hags::State::On)));
        assert_eq!(on.status, Status::Ok);
        assert!(on.detail.contains(rx));
        assert!(on.advice.is_none() && on.links.is_empty());
        let off = check_hags(Some((nv.into(), hags::State::Off)));
        assert_eq!(off.status, Status::Warn);
        assert!(off.fix.is_none() && off.advice.is_some());
        assert_eq!(
            check_hags(Some((rx.into(), hags::State::Off))).status,
            Status::Info
        );
        let unsupported = check_hags(Some((nv.into(), hags::State::Unsupported)));
        assert_eq!(unsupported.status, Status::Info);
        assert!(unsupported.advice.is_none() && unsupported.links.is_empty());
        let unknown = check_hags(None);
        assert_eq!(unknown.status, Status::Info);
        assert!(unknown.advice.is_none() && !unknown.links.is_empty());
        assert_eq!(check_game_mode(Some(0)).status, Status::Warn);
        assert_eq!(check_game_mode(Some(1)).status, Status::Ok);
        assert_eq!(check_game_mode(None).status, Status::Ok);
    }

    #[test]
    fn pagefiles() {
        let v = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert_eq!(parse_paging(&v(&[r"?:\pagefile.sys"])), Paging::Managed);
        assert_eq!(parse_paging(&v(&[r"C:\pagefile.sys 0 0"])), Paging::Managed);
        assert_eq!(parse_paging(&v(&[r"C:\pagefile.sys"])), Paging::Managed);
        assert_eq!(
            parse_paging(&v(&[r"C:\pagefile.sys 16 4096"])),
            Paging::Custom(4096)
        );
        assert_eq!(
            parse_paging(&v(&[
                r"C:\pagefile.sys 1024 2048",
                r"D:\pagefile.sys 8192 32768"
            ])),
            Paging::Custom(34816)
        );
        assert_eq!(
            parse_paging(&v(&[r"C:\pagefile.sys 4096 2048"])),
            Paging::Custom(4096)
        );
        assert_eq!(
            parse_paging(&v(&[r"D:\pagefile.sys 1024 2048", r"C:\pagefile.sys 0 0"])),
            Paging::Managed
        );
        assert_eq!(parse_paging(&v(&[])), Paging::Off);
        assert_eq!(parse_paging(&v(&["", " "])), Paging::Off);
        let ram = 16 * GB;
        let small = v(&[r"C:\pagefile.sys 1024 4096"]);
        let c = check_pagefile(Some(&parse_paging(&small)), &small, ram, ram + 4 * GB);
        assert_eq!(c.status, Status::Warn);
        let fix = c.fix.unwrap();
        assert!(fix.admin && fix.restart);
        assert!(
            fix.changes
                .iter()
                .any(|l| l.contains(r"C:\pagefile.sys 1024 4096")),
            "{:?}",
            fix.changes
        );
        assert_eq!(
            check_pagefile(Some(&Paging::Off), &[], ram, ram).status,
            Status::Bad
        );
        assert!(
            check_pagefile(Some(&Paging::Off), &[], ram, ram)
                .fix
                .is_some()
        );
        let managed = check_pagefile(Some(&Paging::Managed), &[], ram, ram + 8 * GB);
        assert_eq!(managed.status, Status::Ok);
        assert!(managed.fix.is_none());
        assert_eq!(
            check_pagefile(Some(&Paging::Custom(32_000)), &[], ram, ram).status,
            Status::Ok
        );
        assert_eq!(check_pagefile(None, &[], ram, ram).status, Status::Info);
    }

    #[test]
    fn disk_and_tdr() {
        let p = Path::new(r"C:\cache");
        assert_eq!(check_disk(Some(2 * GB), p).status, Status::Bad);
        assert_eq!(check_disk(Some(12 * GB), p).status, Status::Warn);
        assert_eq!(check_disk(Some(200 * GB), p).status, Status::Ok);
        assert_eq!(check_disk(None, p).status, Status::Info);
        assert_eq!(check_tdr(None, None, None).status, Status::Ok);
        assert_eq!(check_tdr(Some(3), Some(10), Some(10)).status, Status::Ok);
        assert_eq!(check_tdr(Some(0), None, None).status, Status::Warn);
        assert_eq!(check_tdr(None, Some(1), None).status, Status::Warn);
        assert!(check_tdr(None, Some(1), None).fix.is_none());
    }

    #[test]
    fn folders() {
        assert!(inside(
            Path::new(r"C:\Users\x\Documents\ViCity"),
            Path::new(r"C:\Users\X\documents")
        ));
        assert!(inside(
            Path::new(r"C:\Users\x\Documents"),
            Path::new(r"C:\Users\x\Documents\")
        ));
        assert!(!inside(
            Path::new(r"C:\Users\x\Documents2\ViCity"),
            Path::new(r"C:\Users\x\Documents")
        ));
        assert!(!inside(Path::new(r"D:\Games"), Path::new("")));
        assert_eq!(check_cfa(Some(1), &[]).status, Status::Ok);
        let hit = check_cfa(Some(1), &[("The install".into(), "Documents".into())]);
        assert_eq!(hit.status, Status::Warn);
        assert!(
            hit.detail.contains("The install is in Documents"),
            "{}",
            hit.detail
        );
        assert_eq!(check_cfa(Some(2), &[]).status, Status::Info);
        assert_eq!(check_cfa(None, &[]).status, Status::Ok);
        assert_eq!(check_long_paths(Some(1), None).status, Status::Ok);
        assert_eq!(
            check_long_paths(None, Some((250, "x".into()))).status,
            Status::Warn
        );
        assert_eq!(
            check_long_paths(Some(0), Some((120, "x".into()))).status,
            Status::Ok
        );
        assert_eq!(check_long_paths(None, None).status, Status::Info);
        let t = crate::fetch::TempDir::new("setuptest").unwrap();
        let deep = t.join("a").join("bb").join("ccc");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("f.txt"), "x").unwrap();
        let (n, p) = longest_path(&[&t.0], 100).unwrap();
        assert!(p.ends_with("f.txt"), "{p}");
        assert_eq!(
            n,
            deep.join("f.txt").to_string_lossy().encode_utf16().count()
        );
        assert!(longest_path(&[&t.join("missing")], 100).is_none());
    }

    /// This PC's checks, printed; reads only: `cargo test this_pc -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn this_pc() {
        let hw = crate::hardware::detect();
        let root = std::env::temp_dir();
        let checks = run(&Input {
            hw: &hw,
            root: &root,
            game_dir: None,
            cache_dir: crate::game::cache_dir(""),
        });
        println!("{}", serde_json::to_string_pretty(&checks).unwrap());
        assert_eq!(checks.len(), 8);
    }

    #[test]
    fn links_and_script() {
        for id in [
            "graphics",
            "gamemode",
            "storage",
            "defender",
            "tdr",
            "longpaths",
            "amd-driver",
            "nvidia-driver",
            "virtualmemory",
        ] {
            assert!(link_target(id).is_some(), "{id}");
        }
        assert!(link_target("https://evil.example").is_none());
        for id in ["xess", "dlss", "anr", "sixm"] {
            assert!(
                link_target(&format!("download:{id}"))
                    .unwrap()
                    .starts_with("https://github.com/")
            );
        }
        assert!(link_target("download:other").is_none());
        assert_eq!(encoded_command("ab"), "YQBiAA==");
        assert_eq!(encoded_command("abc"), "YQBiAGMA");
        assert_eq!(encoded_command(""), "");
        assert!(!PAGEFILE_SCRIPT.contains('"'));
        // Its modules come from Windows' own PowerShell folder, not from a folder the user can write.
        assert!(PAGEFILE_SCRIPT.contains(r"$env:PSModulePath = $PSHOME + '\Modules'"));
    }

    #[test]
    fn community_links() {
        assert_eq!(link_target("fluxer"), Some(FLUXER_INVITE));
        // Support opens the PayPal page once it is filled in, and there is no button while it is empty.
        assert_eq!(
            has_support(),
            !SUPPORT_PAYPAL.is_empty(),
            "SUPPORT_PAYPAL must be a plain https address"
        );
        // Only plain https addresses open.
        for bad in [
            "",
            "https://",
            "http://paypal.me/x",
            "javascript:alert(1)",
            "file:///C:/Windows/System32/calc.exe",
            "ms-settings:display",
            "https://paypal.me/x y",
            "https://paypal.me/x\" /select,C:\\",
            "https://paypal.me/%USERNAME%",
            "https://paypal.me/x%4",
            "https://paypal.me/x%zz",
            "https://paypal.me/x,/root",
            " https://paypal.me/x",
        ] {
            assert_eq!(community(bad), None, "{bad}");
        }
        for good in [
            "https://paypal.me/someone",
            "https://www.paypal.com/donate/?hosted_button_id=ABC123&locale.x=en_US",
            "https://www.paypal.com/donate?business=a%40b.example&item_name=ViCity%20support",
        ] {
            assert_eq!(community(good), Some(good));
        }
    }
}
