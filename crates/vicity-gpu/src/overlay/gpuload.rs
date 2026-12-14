//! The performance panel's GPU figure: how much of the last second the graphics card's 3D engine ran this process's
//! work, from Windows' "GPU Engine" counters (`\GPU Engine(pid_<pid>_..._engtype_3D)\Utilization Percentage`, the
//! 3D engine's figure Task Manager shows), the busiest of the process's 3D engines if it has several (one an adapter).
//! The compute engines are left out: a frame the card holds up shows on the 3D engine.
//!
//! The layer's own count of the card's clock (`crate::host`'s `card_clock_line`, the log's `card_busy_pct`) is not
//! this: it counts the time something of ours stood queued, waits at fences included, and reads 100 % in play even
//! where the card's 3D engine runs four fifths of the time. The panel takes the system's figure instead.
//!
//! Read once a second by the panel's thread sampler ([`super::threads`]) for the panel or performance log, never on the
//! frame's path. Where the system has no such counters (Wine, an old Windows) or none of this process yet, there is no
//! figure, and the panel says nothing of the card.

use std::time::{Duration, Instant};

use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
    PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW,
};

/// How long after a failed opening the counters are tried again.
const RETRY: Duration = Duration::from_secs(10);

/// The counters' query, open while the panel's sampler runs.
pub(super) struct Engine3d {
    pid: u32,
    open: Option<(PDH_HQUERY, PDH_HCOUNTER)>,
    /// Some drivers return successful 0% samples even during heavy 3D work.
    /// Wait for evidence that this process's counter is ticking.
    active: bool,
    /// When the counters may be tried again after they could not be opened.
    retry: Option<Instant>,
}

impl Engine3d {
    pub(super) fn new(pid: u32) -> Self {
        Engine3d { pid, open: None, retry: None, active: false }
    }

    /// The share of the time since the last call that the process's busiest 3D engine ran, in percent; `None` at the
    /// first call, and while there are no counters of the process.
    pub(super) fn sample(&mut self) -> Option<f32> {
        let (query, counter) = self.open()?;
        // SAFETY: the query this sampler opened.
        if unsafe { PdhCollectQueryData(query) } != 0 {
            return None;
        }
        self.observed(busiest(counter, &format!("pid_{}_", self.pid))?)
    }

    fn observed(&mut self, value: f32) -> Option<f32> {
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        self.active |= value > 0.0;
        self.active.then_some(value.min(100.0))
    }

    fn open(&mut self) -> Option<(PDH_HQUERY, PDH_HCOUNTER)> {
        if let Some(open) = self.open {
            return Some(open);
        }
        if self.retry.is_some_and(|at| Instant::now() < at) {
            return None;
        }
        // Every process's engines: the process's are picked by name (a wildcard inside an instance's name is left to
        // each system's matching).
        let path: Vec<u16> = "\\GPU Engine(*)\\Utilization Percentage\0".encode_utf16().collect();
        let mut query: PDH_HQUERY = std::ptr::null_mut();
        let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
        // SAFETY: a query and a counter made here, the path a terminated string; the query is closed on failure.
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                self.retry = Some(Instant::now() + RETRY);
                return None;
            }
            if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0 {
                PdhCloseQuery(query);
                self.retry = Some(Instant::now() + RETRY);
                return None;
            }
            // The first sample: the utilisation is a rate, known from the second on.
            PdhCollectQueryData(query);
        }
        self.open = Some((query, counter));
        None
    }
}

impl Drop for Engine3d {
    fn drop(&mut self) {
        if let Some((query, _)) = self.open.take() {
            // SAFETY: the query this sampler opened, closed once.
            unsafe { PdhCloseQuery(query) };
        }
    }
}

/// The largest value among the counter's instances named `<prefix>...engtype_3D`, in percent.
fn busiest(counter: PDH_HCOUNTER, prefix: &str) -> Option<f32> {
    let mut size = 0u32;
    let mut count = 0u32;
    // SAFETY: the first call asks for the size only; the second fills a buffer of that size (8-byte aligned, as the
    // items' doubles want), whose names point into the buffer itself.
    unsafe {
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut()) != PDH_MORE_DATA {
            return None;
        }
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, items) != 0 {
            return None;
        }
        let mut best: Option<f32> = None;
        for item in std::slice::from_raw_parts(items, count as usize) {
            let status = item.FmtValue.CStatus;
            if (status != PDH_CSTATUS_VALID_DATA && status != PDH_CSTATUS_NEW_DATA) || item.szName.is_null() {
                continue;
            }
            let name = String::from_utf16_lossy(std::slice::from_raw_parts(item.szName, wide_len(item.szName)));
            if is_3d_of(&name, prefix) {
                let value = item.FmtValue.Anonymous.doubleValue as f32;
                if value.is_finite() && value >= 0.0 {
                    best = Some(best.map_or(value, |b| b.max(value)));
                }
            }
        }
        best
    }
}

/// Whether an instance's name (`pid_1234_luid_0x..._phys_0_eng_0_engtype_3D`) is a 3D engine of the process whose
/// names start with `prefix` (`pid_1234_`, the underscore keeping pid 12345 out).
fn is_3d_of(name: &str, prefix: &str) -> bool {
    name.starts_with(prefix) && name.ends_with("engtype_3D")
}

/// The length of a terminated wide string.
///
/// # Safety
/// `s` points at a terminated string.
unsafe fn wide_len(s: *const u16) -> usize {
    let mut n = 0;
    // SAFETY: up to the terminator, as the caller says.
    while unsafe { *s.add(n) } != 0 {
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_counters_stay_missing_and_real_idle_samples_survive() {
        let mut engine = Engine3d::new(1);
        for value in [0.0, 0.0, f32::NAN, f32::INFINITY, -1.0, 0.0] {
            assert_eq!(engine.observed(value), None);
        }
        assert_eq!(engine.observed(83.5), Some(83.5));
        assert_eq!(engine.observed(f32::NAN), None);
        assert_eq!(engine.observed(100.01), Some(100.0));
        assert_eq!(engine.observed(0.0), Some(0.0));
    }

    #[test]
    fn only_the_process_s_3d_engines_count() {
        assert!(is_3d_of("pid_1234_luid_0x00000000_0x0000D1C2_phys_0_eng_0_engtype_3D", "pid_1234_"));
        assert!(!is_3d_of("pid_12345_luid_0x00000000_0x0000D1C2_phys_0_eng_0_engtype_3D", "pid_1234_"));
        assert!(!is_3d_of("pid_1234_luid_0x00000000_0x0000D1C2_phys_0_eng_1_engtype_Copy", "pid_1234_"));
        assert!(!is_3d_of("pid_1234_luid_0x00000000_0x0000D1C2_phys_0_eng_2_engtype_VideoDecode", "pid_1234_"));
    }

    /// A process's 3D engine for ten seconds against `typeperf`: `VICITY_GPULOAD_PID` names it (dwm.exe will do).
    #[test]
    #[ignore]
    fn reads_a_process() {
        let pid: u32 = std::env::var("VICITY_GPULOAD_PID").expect("VICITY_GPULOAD_PID").parse().expect("a pid");
        let mut engine = Engine3d::new(pid);
        for _ in 0..10 {
            println!("{:?}", engine.sample());
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}
