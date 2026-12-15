//! The PC: graphics card, its memory, system RAM, processor, monitor height.
//! The same facts `vicity.ps1` (Get-Hardware) reads, and the Auto profile it
//! picks from them (Get-AutoSettings), so the Play page can say what Auto
//! does before the game starts.

use serde::Serialize;

use crate::i18n::{tr, trn};

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Hardware {
    pub gpu: String,
    /// RDNA4, RDNA3.5, RDNA3, RDNA2 or Other (as `vicity.ps1` names them).
    pub family: String,
    pub vendor: String,
    /// A GeForce RTX card: DLSS runs on it.
    pub rtx: bool,
    pub vram_gb: u32,
    pub ram_gb: u32,
    pub threads: u32,
    pub cpu: String,
    pub monitor_width: u32,
    pub monitor_height: u32,
    /// The primary display's refresh in Hz, its current mode (0: not known).
    pub monitor_hz: u32,
    /// The primary display's height in pixels, its current mode (0: not known). `monitor_height` is what Windows
    /// tells a program that is not DPI aware: under display scaling a 1440p monitor at 125% reads 1152 there.
    pub mode_height: u32,
}

/// What Auto picks on this PC and why, one line per reason.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Auto {
    pub profile: String,
    pub upscaler: String,
    pub why: Vec<String>,
}

/// Four digits after "RX" (spaces allowed between): "RX 9070 XT" -> 9070.
fn rx_number(name: &str) -> Option<u32> {
    let up = name.to_ascii_uppercase();
    let mut from = 0;
    while let Some(i) = up[from..].find("RX") {
        let rest = up[from + i + 2..].trim_start();
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.len() == 4 {
            return digits.parse().ok();
        }
        from += i + 2;
    }
    None
}

/// "AI PRO R9" and three digits (spaces allowed between the words): "AMD Radeon AI PRO R9700"
/// and its kin, RDNA4 workstation cards (gfx1201) whose names have no "RX".
fn ai_pro_r9(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    up.match_indices("AI").any(|(i, _)| {
        let Some(rest) = up[i + 2..].trim_start().strip_prefix("PRO") else {
            return false;
        };
        let Some(rest) = rest.trim_start().strip_prefix("R9") else {
            return false;
        };
        rest.len() >= 3 && rest.as_bytes()[..3].iter().all(u8::is_ascii_digit)
    })
}

pub fn generation(name: &str) -> &'static str {
    match rx_number(name).map(|n| n / 1000) {
        Some(9) => "RDNA4",
        Some(7) => "RDNA3",
        Some(6) => "RDNA2",
        _ if ai_pro_r9(name) => "RDNA4",
        _ => {
            // Radeon 8x0M / 8x00S (Strix Point, Strix Halo).
            let up = name.to_ascii_uppercase();
            let apu = up.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| {
                let b = w.as_bytes();
                (b.len() == 4
                    && b[0] == b'8'
                    && b[1..3].iter().all(u8::is_ascii_digit)
                    && b[3] == b'M')
                    || (b.len() == 5
                        && b[0] == b'8'
                        && b[1..3].iter().all(u8::is_ascii_digit)
                        && b[3] == b'0'
                        && b[4] == b'S')
            });
            if up.contains("RADEON") && apu {
                "RDNA3.5"
            } else {
                "Other"
            }
        }
    }
}

pub fn is_rtx(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    (up.contains("NVIDIA") || up.contains("GEFORCE")) && up.contains("RTX")
}

/// What Auto plays with on this PC: the profile `vicity.ps1` picks at every start
/// (Get-Profile: Low end below 12 GB of video memory or 24 GB of RAM) and the
/// upscaler its Profile pick means (DLSS on GeForce RTX, else FSR).
pub fn auto(hw: &Hardware) -> Auto {
    let mut why = Vec::new();
    let low = hw.vram_gb < 12 || hw.ram_gb < 24;
    // The profile names are values vicity.ini keeps: the same in every language.
    let (low_end, high_end) = ("Low end", "High end"); // i18n-ignore
    let profile = if low { low_end } else { high_end };
    if hw.vram_gb < 12 {
        why.push(tr!(
            "hardware.auto.vram_low",
            vram = hw.vram_gb,
            low = low_end,
            high = high_end
        ));
    }
    if hw.ram_gb < 24 {
        why.push(tr!(
            "hardware.auto.ram_low",
            ram = hw.ram_gb,
            low = low_end,
            high = high_end
        ));
    }
    if !low {
        why.push(tr!(
            "hardware.auto.high",
            vram = hw.vram_gb,
            ram = hw.ram_gb,
            high = high_end
        ));
    }
    let quality = if low { "Performance" } else { "Quality" };
    let upscaler = if hw.rtx {
        why.push(tr!("hardware.auto.dlss"));
        "DLSS"
    } else {
        "FSR"
    };
    Auto {
        profile: profile.to_owned(),
        upscaler: format!("{upscaler} {quality}"),
        why,
    }
}

/// One recommended setting: the `vicity.ini` key, the value proposed and why, in one line.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Pick {
    pub key: &'static str,
    pub value: String,
    pub why: String,
}

/// Settings recommended for this PC: shown on the Play page for the player to
/// take or leave, never written by themselves. `signature` names the PC and the
/// rules (`RecommendSeen` keeps it once taken or hidden, so a new card asks again);
/// `notes` are cautions with nothing to set.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Recommendation {
    pub signature: String,
    pub picks: Vec<Pick>,
    pub notes: Vec<String>,
}

/// The Detail presets by step, as `DetailPreset` names them (`launch::DETAIL_PRESETS`).
const STEPS: [&str; 5] = ["Potato", "Low", "Medium", "High", "Ultra"];

/// The GeForce RTX series, 20 to 50: the first two of the four digits after "RTX".
fn rtx_series(name: &str) -> Option<u32> {
    let up = name.to_ascii_uppercase();
    let i = up.find("RTX")?;
    let digits: String = up[i + 3..]
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    (digits.len() == 4)
        .then(|| digits[..2].parse().ok())
        .flatten()
}

/// The recommendation for this PC. Pure: the same PC gives the same picks.
///
/// The rules, by the card's memory first, then what holds it back:
/// - Detail preset: under 8 GB Potato, 8-9 GB Low, 10-15 GB Medium, 16-19 GB
///   High, 20 GB and more Ultra; at most Medium with 16 GB of RAM, Low under 16
///   GB, High under 32 GB; at most Medium under 12 processor threads, Low under 8.
///   RAM is read as the whole GB the system reports, a little under the modules'
///   (graphics on the processor reserve some): 15 counts as 16, 22 as 24, 30 as 32.
/// - Console profile: Series X from 16 GB of card memory and 24 GB of RAM, else
///   Series S (12 GB cards and less ran at 10-25 fps on High end).
/// - Upscaler: DLSS on GeForce RTX, XeSS on Intel, FSR on every other card;
///   Performance under 8 GB, Balanced at 8-9 GB, Quality from 10 GB (never Ultra
///   Performance).
/// - Frame generation: FSR 2x from 12 GB on Radeon RX 6000 and newer and on
///   GeForce RTX 40 and 50, with 8 threads or more; else off.
/// - Streaming memory: Auto, never a number below (or above) the automatic one.
///
/// Ported from larp-amd's `larp recommend` and docs/recommended-settings.md
/// and VIctory-xmem's launcher recommendations (both GPL-3.0-or-later):
/// their tiers by card memory, the console and upscaler mode per tier, frame
/// generation on RTX 40/50 and Radeon from 12 GB, and their cautions for
/// Radeon (no stream budget below the automatic one, global illumination ultra
/// on RX 9000, never OptiScaler).
pub fn recommend(hw: &Hardware) -> Recommendation {
    let mut picks = Vec::new();
    let mut notes = Vec::new();
    let mut pick = |key: &'static str, value: &str, why: String| {
        picks.push(Pick {
            key,
            value: value.to_owned(),
            why,
        })
    };
    let amd = hw.vendor == "AMD";
    let known = hw.vram_gb > 0;
    // The preset: the card's memory, then capped by RAM and the processor.
    let (mut step, base) = match hw.vram_gb {
        0 => (1, tr!("hardware.rec.vram_unread")),
        v @ 1..=7 => (0, tr!("hardware.rec.vram", vram = v)),
        v @ 8..=9 => (1, tr!("hardware.rec.vram", vram = v)),
        v @ 10..=15 => (2, tr!("hardware.rec.vram", vram = v)),
        v @ 16..=19 => (3, tr!("hardware.rec.vram", vram = v)),
        v => (4, tr!("hardware.rec.vram", vram = v)),
    };
    let mut why = base;
    let caps = [
        (
            hw.ram_gb > 0 && hw.ram_gb < 14,
            1,
            tr!("hardware.rec.ram", ram = hw.ram_gb),
        ),
        (
            hw.ram_gb > 0 && hw.ram_gb < 22,
            2,
            tr!("hardware.rec.ram", ram = hw.ram_gb),
        ),
        (
            hw.ram_gb > 0 && hw.ram_gb < 30,
            3,
            tr!("hardware.rec.ram", ram = hw.ram_gb),
        ),
        (
            hw.threads > 0 && hw.threads < 8,
            1,
            trn!("hardware.rec.threads", hw.threads),
        ),
        (
            hw.threads > 0 && hw.threads < 12,
            2,
            trn!("hardware.rec.threads", hw.threads),
        ),
    ];
    for (holds, cap, what) in caps {
        if holds && step > cap {
            step = cap;
            why = tr!(
                "hardware.rec.held",
                why = why,
                value = STEPS[cap],
                what = what
            );
        }
    }
    pick(
        "DetailPreset",
        STEPS[step],
        tr!("hardware.rec.value_why", value = STEPS[step], why = why),
    );
    // The console: Series X needs the memory on the card and in the PC.
    let series_x = hw.vram_gb >= 16 && hw.ram_gb >= 22;
    pick(
        "Console",
        if series_x { "Series X" } else { "Series S" },
        if series_x {
            tr!("hardware.rec.series_x", vram = hw.vram_gb, ram = hw.ram_gb)
        } else if !known {
            tr!("hardware.rec.series_s_unread")
        } else if hw.vram_gb < 16 {
            tr!("hardware.rec.series_s_vram", vram = hw.vram_gb)
        } else {
            tr!("hardware.rec.series_s_ram", ram = hw.ram_gb)
        },
    );
    // The upscaler and how much it renders.
    let (up, up_why) = if hw.rtx {
        ("DLSS", "GeForce RTX: DLSS".to_owned()) // i18n-ignore: names only
    } else if hw.vendor == "Intel" {
        ("XeSS", tr!("hardware.rec.up_intel"))
    } else if hw.family == "RDNA4" {
        ("FSR", "RX 9000: FSR 4".to_owned()) // i18n-ignore: names only
    } else {
        ("FSR", tr!("hardware.rec.up_fsr"))
    };
    pick("Upscaler", up, up_why);
    let (q, q_why) = match hw.vram_gb {
        1..=7 => (
            "Performance",
            tr!("hardware.rec.q_performance", value = "Performance"),
        ),
        // Unread: as the Low preset it gets.
        0 | 8..=9 => (
            "Balanced",
            tr!("hardware.rec.q_balanced", value = "Balanced"),
        ),
        _ => ("Quality", tr!("hardware.rec.q_quality", value = "Quality")),
    };
    pick("UpscaleQuality", q, q_why);
    // Frame generation, where the base rate carries it.
    let series = rtx_series(&hw.gpu);
    let radeon_fg = amd && matches!(hw.family.as_str(), "RDNA2" | "RDNA3" | "RDNA3.5" | "RDNA4");
    let nvidia_fg = hw.rtx && series.is_some_and(|n| n >= 40);
    let (fg, fg_why) = if hw.threads > 0 && hw.threads < 8 {
        (
            "Off",
            trn!("hardware.rec.fg_threads", hw.threads, value = "Off"),
        )
    } else if hw.vram_gb < 12 {
        ("Off", tr!("hardware.rec.fg_small_card", value = "Off"))
    } else if radeon_fg || nvidia_fg {
        ("FSR 2x", tr!("hardware.rec.fg_on", value = "FSR 2x"))
    } else if hw.rtx {
        ("Off", tr!("hardware.rec.fg_rtx_old", value = "Off"))
    } else {
        ("Off", tr!("hardware.rec.fg_no_reports", value = "Off"))
    };
    pick("FrameGen", fg, fg_why);
    pick(
        "StreamBudget",
        "Auto",
        tr!("hardware.rec.stream_auto", value = "Auto"),
    );
    if amd {
        notes.push(tr!("hardware.note.optiscaler"));
    }
    if hw.family == "RDNA4" {
        notes.push(tr!("hardware.note.gi_rx9000"));
    }
    Recommendation {
        signature: format!("1|{}|{}|{}|{}", hw.gpu, hw.vram_gb, hw.ram_gb, hw.threads),
        picks,
        notes,
    }
}

#[cfg(windows)]
pub fn detect() -> Hardware {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

    let mut hw = Hardware::default();
    // The card: the hardware adapter with the most dedicated memory (the
    // discrete card on a PC that also has a processor's graphics).
    // SAFETY: plain DXGI enumeration; every out value is checked.
    unsafe {
        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
            let mut best: Option<(String, u64, u32)> = None;
            let mut i = 0;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                i += 1;
                let Ok(desc) = adapter.GetDesc1() else {
                    continue;
                };
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                let len = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..len])
                    .trim()
                    .to_owned();
                let mem = desc.DedicatedVideoMemory as u64;
                if best.as_ref().is_none_or(|b| mem > b.1) {
                    best = Some((name, mem, desc.VendorId));
                }
            }
            if let Some((name, mem, vendor)) = best {
                hw.gpu = name;
                hw.vram_gb = ((mem as f64) / (1u64 << 30) as f64).round() as u32;
                hw.vendor = match vendor {
                    0x1002 => "AMD",
                    0x10DE => "NVIDIA",
                    0x8086 => "Intel",
                    _ => "Other",
                }
                .to_owned();
            }
        }
        let mut mem = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if GlobalMemoryStatusEx(&mut mem).is_ok() {
            hw.ram_gb = ((mem.ullTotalPhys as f64) / (1u64 << 30) as f64).round() as u32;
        }
        hw.monitor_width = GetSystemMetrics(SM_CXSCREEN).max(0) as u32;
        hw.monitor_height = GetSystemMetrics(SM_CYSCREEN).max(0) as u32;
        (hw.monitor_hz, hw.mode_height) = current_mode();
    }
    hw.family = generation(&hw.gpu).to_owned();
    hw.rtx = is_rtx(&hw.gpu);
    hw.threads = std::thread::available_parallelism().map_or(0, |n| n.get() as u32);
    hw.cpu = cpu_name().unwrap_or_default();
    hw
}

/// The primary display's current mode: its refresh in Hz as the engine reads it (`vicity-gpu`'s `fgrate`; 0 when not
/// known: Windows' 0 and 1 are the hardware's default; WMI's CurrentRefreshRate said 480 for a 60 Hz display) and its
/// height in pixels (0 when not known), whatever the display scaling.
#[cfg(windows)]
fn current_mode() -> (u32, u32) {
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: a structure of ours whose size is set; no name: the display of the calling thread (the primary one).
    let ok = unsafe {
        EnumDisplaySettingsW(
            windows::core::PCWSTR::null(),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
    };
    if !ok.as_bool() {
        return (0, 0);
    }
    let hz = if mode.dmDisplayFrequency > 1 {
        mode.dmDisplayFrequency
    } else {
        0
    };
    (hz, mode.dmPelsHeight)
}

#[cfg(windows)]
fn cpu_name() -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;
    let mut buf = [0u16; 256];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: the buffer and its size in bytes are passed together.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"),
            w!("ProcessorNameString"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if r.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]).trim().to_owned())
}

#[cfg(not(windows))]
pub fn detect() -> Hardware {
    Hardware::default()
}

/// The card's driver version as Windows gives it (`32.0.21025.10016`), of the card [`detect`] picks (the hardware
/// adapter with the most dedicated memory); empty when it cannot be read.
#[cfg(windows)]
pub fn gpu_driver() -> String {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIDevice, IDXGIFactory1,
    };
    use windows::core::Interface as _;
    // SAFETY: plain DXGI enumeration; every out value is checked.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return String::new();
        };
        let mut best: Option<(u64, i64)> = None;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let mem = desc.DedicatedVideoMemory as u64;
            if best.is_none_or(|b| mem > b.0) {
                // (The user-mode driver's version: what the driver's own panel shows.)
                let v = adapter
                    .CheckInterfaceSupport(&IDXGIDevice::IID)
                    .unwrap_or(0);
                best = Some((mem, v));
            }
        }
        match best {
            Some((_, v)) if v != 0 => {
                let v = v as u64;
                format!(
                    "{}.{}.{}.{}",
                    v >> 48,
                    (v >> 32) & 0xFFFF,
                    (v >> 16) & 0xFFFF,
                    v & 0xFFFF
                )
            }
            _ => String::new(),
        }
    }
}

#[cfg(not(windows))]
pub fn gpu_driver() -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generations() {
        assert_eq!(generation("AMD Radeon RX 9070 XT"), "RDNA4");
        assert_eq!(generation("AMD Radeon RX 7800 XT"), "RDNA3");
        assert_eq!(generation("AMD Radeon RX6700XT"), "RDNA2");
        assert_eq!(generation("AMD Radeon 890M Graphics"), "RDNA3.5");
        assert_eq!(generation("AMD Radeon 8060S Graphics"), "RDNA3.5");
        assert_eq!(generation("AMD Radeon AI PRO R9700"), "RDNA4");
        assert_eq!(generation("AMD Radeon R9 390 Series"), "Other");
        assert_eq!(generation("NVIDIA GeForce RTX 5050"), "Other");
    }

    #[test]
    fn rtx() {
        assert!(is_rtx("NVIDIA GeForce RTX 5050"));
        assert!(is_rtx("NVIDIA GeForce RTX 4060 Laptop GPU"));
        assert!(!is_rtx("NVIDIA GeForce GTX 1660 SUPER"));
        assert!(!is_rtx("AMD Radeon RX 9070 XT"));
    }

    #[test]
    fn auto_profiles() {
        let hw = Hardware {
            gpu: "NVIDIA GeForce RTX 5050".into(),
            family: "Other".into(),
            rtx: true,
            vram_gb: 8,
            ram_gb: 16,
            threads: 12,
            ..Default::default()
        };
        let a = auto(&hw);
        assert_eq!(a.profile, "Low end");
        assert_eq!(a.upscaler, "DLSS Performance");
        let hw = Hardware {
            gpu: "AMD Radeon RX 9070 XT".into(),
            family: "RDNA4".into(),
            vram_gb: 16,
            ram_gb: 32,
            threads: 16,
            ..Default::default()
        };
        let a = auto(&hw);
        assert_eq!(a.profile, "High end");
        assert_eq!(a.upscaler, "FSR Quality");
    }

    fn pc(gpu: &str, vendor: &str, family: &str, vram: u32, ram: u32, threads: u32) -> Hardware {
        Hardware {
            gpu: gpu.into(),
            vendor: vendor.into(),
            family: family.into(),
            rtx: is_rtx(gpu),
            vram_gb: vram,
            ram_gb: ram,
            threads,
            ..Default::default()
        }
    }

    /// The picks as `key=value`, in order.
    fn picks(hw: &Hardware) -> Vec<String> {
        recommend(hw)
            .picks
            .iter()
            .map(|p| format!("{}={}", p.key, p.value))
            .collect()
    }

    /// A PC (card, vendor, family, VRAM, RAM, threads) and the five picks it gets.
    type Case = (
        &'static str,
        &'static str,
        &'static str,
        u32,
        u32,
        u32,
        [&'static str; 5],
    );

    #[test]
    fn recommendation_table() {
        // (card, vendor, family, VRAM, RAM, threads) -> preset, console, upscaler, mode, frame generation.
        #[rustfmt::skip]
        let cases: &[Case] = &[
            ("AMD Radeon RX 7600", "AMD", "RDNA3", 8, 16, 12, ["Low", "Series S", "FSR", "Balanced", "Off"]),
            ("AMD Radeon RX 7600", "AMD", "RDNA3", 8, 32, 12, ["Low", "Series S", "FSR", "Balanced", "Off"]),
            ("NVIDIA GeForce RTX 4060", "NVIDIA", "Other", 8, 16, 12, ["Low", "Series S", "DLSS", "Balanced", "Off"]),
            ("NVIDIA GeForce RTX 4060", "NVIDIA", "Other", 8, 32, 16, ["Low", "Series S", "DLSS", "Balanced", "Off"]),
            ("AMD Radeon RX 6700 XT", "AMD", "RDNA2", 12, 16, 12, ["Medium", "Series S", "FSR", "Quality", "FSR 2x"]),
            ("AMD Radeon RX 6700 XT", "AMD", "RDNA2", 12, 32, 12, ["Medium", "Series S", "FSR", "Quality", "FSR 2x"]),
            ("NVIDIA GeForce RTX 3060", "NVIDIA", "Other", 12, 32, 12, ["Medium", "Series S", "DLSS", "Quality", "Off"]),
            ("NVIDIA GeForce RTX 4070 SUPER", "NVIDIA", "Other", 12, 16, 16, ["Medium", "Series S", "DLSS", "Quality", "FSR 2x"]),
            ("AMD Radeon RX 9070 XT", "AMD", "RDNA4", 16, 16, 16, ["Medium", "Series S", "FSR", "Quality", "FSR 2x"]),
            ("AMD Radeon RX 9070 XT", "AMD", "RDNA4", 16, 32, 16, ["High", "Series X", "FSR", "Quality", "FSR 2x"]),
            ("NVIDIA GeForce RTX 5080", "NVIDIA", "Other", 16, 32, 24, ["High", "Series X", "DLSS", "Quality", "FSR 2x"]),
            ("NVIDIA GeForce RTX 5080", "NVIDIA", "Other", 16, 16, 24, ["Medium", "Series S", "DLSS", "Quality", "FSR 2x"]),
            ("AMD Radeon RX 7900 XTX", "AMD", "RDNA3", 24, 32, 24, ["Ultra", "Series X", "FSR", "Quality", "FSR 2x"]),
            ("AMD Radeon RX 7900 XTX", "AMD", "RDNA3", 24, 16, 24, ["Medium", "Series S", "FSR", "Quality", "FSR 2x"]),
            ("NVIDIA GeForce RTX 4090", "NVIDIA", "Other", 24, 32, 32, ["Ultra", "Series X", "DLSS", "Quality", "FSR 2x"]),
            ("NVIDIA GeForce RTX 4090", "NVIDIA", "Other", 24, 24, 32, ["High", "Series X", "DLSS", "Quality", "FSR 2x"]),
            ("NVIDIA GeForce RTX 3090", "NVIDIA", "Other", 24, 32, 16, ["Ultra", "Series X", "DLSS", "Quality", "Off"]),
            // The processor holds the preset back, and frame generation with few threads.
            ("AMD Radeon RX 7900 XTX", "AMD", "RDNA3", 24, 32, 8, ["Medium", "Series X", "FSR", "Quality", "FSR 2x"]),
            ("AMD Radeon RX 9070 XT", "AMD", "RDNA4", 16, 32, 6, ["Low", "Series X", "FSR", "Quality", "Off"]),
            ("NVIDIA GeForce RTX 3050", "NVIDIA", "Other", 6, 16, 8, ["Potato", "Series S", "DLSS", "Performance", "Off"]),
            ("NVIDIA GeForce GTX 1660 SUPER", "NVIDIA", "Other", 6, 16, 12, ["Potato", "Series S", "FSR", "Performance", "Off"]),
            ("Intel(R) Arc(TM) B580 Graphics", "Intel", "Other", 12, 32, 16, ["Medium", "Series S", "XeSS", "Quality", "Off"]),
            // RAM as the system reports it, under the modules' size.
            ("AMD Radeon RX 9070 XT", "AMD", "RDNA4", 16, 15, 16, ["Medium", "Series S", "FSR", "Quality", "FSR 2x"]),
            ("AMD Radeon RX 7900 XTX", "AMD", "RDNA3", 24, 31, 24, ["Ultra", "Series X", "FSR", "Quality", "FSR 2x"]),
            ("AMD Radeon RX 7900 XTX", "AMD", "RDNA3", 24, 23, 24, ["High", "Series X", "FSR", "Quality", "FSR 2x"]),
            ("AMD Radeon RX 7600", "AMD", "RDNA3", 8, 12, 12, ["Low", "Series S", "FSR", "Balanced", "Off"]),
            ("AMD Radeon RX 9070 XT", "AMD", "RDNA4", 16, 12, 16, ["Low", "Series S", "FSR", "Quality", "FSR 2x"]),
        ];
        for (gpu, vendor, family, vram, ram, threads, want) in cases {
            let hw = pc(gpu, vendor, family, *vram, *ram, *threads);
            let got = picks(&hw);
            let want: Vec<String> = [
                "DetailPreset",
                "Console",
                "Upscaler",
                "UpscaleQuality",
                "FrameGen",
            ]
            .iter()
            .zip(want)
            .map(|(k, v)| format!("{k}={v}"))
            .chain(["StreamBudget=Auto".to_owned()])
            .collect();
            assert_eq!(
                got, want,
                "{gpu} {vram} GB, {ram} GB RAM, {threads} threads"
            );
            // Every pick says why, in one line.
            for p in recommend(&hw).picks {
                assert!(
                    !p.why.is_empty() && !p.why.contains('\n'),
                    "{}: {:?}",
                    p.key,
                    p.why
                );
            }
        }
    }

    #[test]
    fn radeon_cautions() {
        for (gpu, family, vram) in [
            ("AMD Radeon RX 9070 XT", "RDNA4", 16),
            ("AMD Radeon RX 7600", "RDNA3", 8),
        ] {
            let r = recommend(&pc(gpu, "AMD", family, vram, 32, 16));
            // Never OptiScaler, never a streaming budget other than the automatic one.
            assert!(r.picks.iter().all(|p| !p.value.contains("OptiScaler")));
            assert!(
                r.picks
                    .iter()
                    .any(|p| p.key == "StreamBudget" && p.value == "Auto")
            );
            assert!(r.notes.iter().any(|n| n.contains("OptiScaler")));
            assert_eq!(
                r.notes.iter().any(|n| n.contains("RX 9000")),
                family == "RDNA4"
            );
        }
        let n = recommend(&pc(
            "NVIDIA GeForce RTX 5080",
            "NVIDIA",
            "Other",
            16,
            32,
            24,
        ));
        assert!(n.notes.is_empty());
    }

    #[test]
    fn unread_card_and_signature() {
        let hw = pc("", "", "Other", 0, 0, 0);
        assert_eq!(
            picks(&hw)[..4],
            [
                "DetailPreset=Low",
                "Console=Series S",
                "Upscaler=FSR",
                "UpscaleQuality=Balanced"
            ]
        );
        let a = recommend(&pc("AMD Radeon RX 7600", "AMD", "RDNA3", 8, 16, 12));
        let b = recommend(&pc("AMD Radeon RX 7600", "AMD", "RDNA3", 8, 32, 12));
        assert_ne!(a.signature, b.signature);
        assert_eq!(rtx_series("NVIDIA GeForce RTX 4070 Ti SUPER"), Some(40));
        assert_eq!(rtx_series("NVIDIA GeForce RTX 5060 Laptop GPU"), Some(50));
        assert_eq!(rtx_series("NVIDIA RTX A4000"), None);
    }
}
