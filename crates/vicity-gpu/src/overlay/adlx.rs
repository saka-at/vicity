//! Read-only, whole-adapter measurements on AMD Windows drivers. Some
//! drivers return successful 0% samples from both PDH and DXCore while the
//! graphics queue is continuously occupied. This fallback is independent
//! of the process meter, so its values must never be labelled game 3D.
//!
//! The C ABI subset below follows AMD ADLX v1.5, SDK/Include/{ADLX.h,
//! ISystem.h, ISystem2.h, IPerformanceMonitoring.h}. IADLXSystem comes
//! from ADLXInitialize. All other pointers own one counted reference.
//! The system library, all interfaces and the matching termination stay
//! on one sampling thread. No tracking service or driver options changed.
//! https://github.com/GPUOpen-LibrariesAndSDKs/ADLX/tree/v1.5/SDK/Include

use std::ffi::c_void;
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::FreeLibrary,
    System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
};

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Board {
    pub(crate) load: Option<f32>,
    pub(crate) mhz: Option<u32>,
    pub(crate) watts: Option<f32>,
    pub(crate) hotspot: Option<f32>,
}

// Function numbers, counting inherited methods starting at zero. These
// are ADLX interfaces, not COM IUnknown. See the C *Vtbl definitions.
type Ptr = *mut c_void;
type Code = i32;
type Init = unsafe extern "C" fn(u64, *mut Ptr) -> Code;
type End = unsafe extern "C" fn() -> Code;
const SDK: u64 = (1 << 48) | (5 << 32) | 124;
const SUCCESS: Code = 0;

// The SDK spells this as a pair of Windows unsigned long and long.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Luid {
    low: u32,
    high: i32,
}

// Supply the signature at each call site. A null method leaves the
// optional measurement unavailable rather than calling through null.
macro_rules! method {
    ($obj:expr, $slot:literal, ($($arg:ty),*) -> $out:ty) => {{
        let object: Ptr = $obj;
        let table = *object.cast::<*const *const c_void>();
        let ptr = *table.add($slot);
        std::mem::transmute::<*const c_void,
            Option<unsafe extern "system" fn(Ptr, $($arg),*) -> $out>>(ptr)?
    }};
}

struct Reference(Ptr);
impl Reference {
    fn get(create: impl FnOnce(*mut Ptr) -> Code) -> Option<Self> {
        let mut item = null_mut();
        if create(&mut item) == SUCCESS && !item.is_null() {
            Some(Self(item))
        } else {
            None
        }
    }

    fn release(&self) -> Option<()> {
        // SAFETY: all references acquired here start with IADLXInterface.
        unsafe {
            method!(self.0, 1, () -> i32)(self.0);
        }
        Some(())
    }
}
impl Drop for Reference {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

struct Module(Ptr);
impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: one successful LoadLibraryExW, after ADLXTerminate.
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

struct Session {
    end: End,
    sys: Ptr,
    _dll: Module,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: exactly one matching successful initialization owned by us.
        unsafe {
            (self.end)();
        }
    }
}

struct Connected {
    gpu: Reference,
    service: Reference,
    // Last so the interfaces above are released before termination.
    _session: Session,
    stamp: Option<i64>,
}

impl Connected {
    fn open(wanted: Luid) -> Option<Self> {
        // Driver 32.0.32029.2010 faulted inside a second ADLXInitialize
        // after successful termination in the same D3D12 process. One
        // attempt per process, including unsupported adapters and errors.
        // Retain the successful session across panel visibility changes.
        static ATTEMPTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        ATTEMPTED.set(()).ok()?;
        // SAFETY: the DLL comes only from the OS driver location. The
        // requested ADLX version pins these signatures. An existing ADLX
        // owner, older SDK, missing entry or mismatched adapter is declined.
        unsafe {
            let path = windows::core::w!("amdadlx64.dll");
            let handle = LoadLibraryExW(path.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if handle.is_null() {
                return None;
            }
            let dll = Module(handle);
            let init = GetProcAddress(handle, c"ADLXInitialize".as_ptr().cast())?;
            let end = GetProcAddress(handle, c"ADLXTerminate".as_ptr().cast())?;
            let init: Init = std::mem::transmute(init);
            let end: End = std::mem::transmute(end);
            let mut sys = null_mut();
            if init(SDK, &mut sys) != SUCCESS {
                return None;
            }
            let session = Session {
                end,
                sys,
                _dll: dll,
            };
            if sys.is_null() {
                return None;
            }
            let (gpu, service) = session.lookup(wanted)?;
            Some(Self {
                gpu,
                service,
                _session: session,
                stamp: None,
            })
        }
    }
}

impl Session {
    // Keep references to this session on the same thread. A negative
    // lookup never releases the owning session or starts a second one.
    fn lookup(&self, wanted: Luid) -> Option<(Reference, Reference)> {
        // SAFETY: our successful initialization owns sys throughout.
        unsafe {
            let sys = self.sys;
            let gpus = method!(sys, 1, (*mut Ptr) -> Code);
            let perf = method!(sys, 9, (*mut Ptr) -> Code);
            let list = Reference::get(|p| gpus(sys, p))?;
            let service = Reference::get(|p| perf(sys, p))?;
            let first = method!(list.0, 5, () -> u32)(list.0);
            let last = method!(list.0, 6, () -> u32)(list.0);
            if last.checked_sub(first)? > 64 {
                return None;
            }
            let item = method!(list.0, 11, (u32, *mut Ptr) -> Code);
            let interface = windows::core::w!("IADLXGPU2");
            for i in first..last {
                let Some(gpu) = Reference::get(|p| item(list.0, i, p)) else {
                    continue;
                };
                let query = method!(gpu.0, 2, (*const u16, *mut Ptr) -> Code);
                let Some(gpu2) = Reference::get(|p| query(gpu.0, interface.as_ptr(), p)) else {
                    continue;
                };
                let mut id = Luid::default();
                if method!(gpu2.0, 34, (*mut Luid) -> Code)(gpu2.0, &mut id) != SUCCESS
                    || id != wanted
                {
                    continue;
                }
                let caps = method!(service.0, 21, (Ptr, *mut Ptr) -> Code);
                let caps = Reference::get(|p| caps(service.0, gpu.0, p))?;
                let mut supported = 0u8;
                if method!(caps.0, 3, (*mut u8) -> Code)(caps.0, &mut supported) != SUCCESS
                    || supported == 0
                {
                    return None;
                }
                return Some((gpu, service));
            }
            None
        }
    }
}

impl Connected {
    fn poll(&mut self) -> Option<Board> {
        // SAFETY: IADLXPerformanceMonitoringServices and the adapter
        // are held through this call. One immutable snapshot, one clock.
        unsafe {
            let current = method!(self.service.0, 18, (Ptr, *mut Ptr) -> Code);
            let m = Reference::get(|p| current(self.service.0, self.gpu.0, p))?;
            let mut stamp = -1;
            if method!(m.0, 3, (*mut i64) -> Code)(m.0, &mut stamp) != SUCCESS
                || stamp < 0
                || !fresh(&mut self.stamp, stamp)
            {
                return None;
            }
            let mut load = -1.;
            let mut mhz = -1;
            let mut hotspot = -1.;
            let mut watts = -1.;
            let load = value(
                method!(m.0, 4, (*mut f64) -> Code)(m.0, &mut load),
                load,
                100.,
            );
            let clock = method!(m.0, 5, (*mut i32) -> Code)(m.0, &mut mhz);
            let mhz = (clock == SUCCESS && (1..=20000).contains(&mhz)).then_some(mhz as u32);
            let hotspot = value(
                method!(m.0, 8, (*mut f64) -> Code)(m.0, &mut hotspot),
                hotspot,
                200.,
            );
            let watts = value(
                method!(m.0, 10, (*mut f64) -> Code)(m.0, &mut watts),
                watts,
                2000.,
            );
            Some(Board {
                load,
                mhz,
                hotspot,
                watts,
            })
        }
    }
}

fn fresh(stamp: &mut Option<i64>, at: i64) -> bool {
    if stamp.is_some_and(|t| at <= t) {
        return false;
    }
    *stamp = Some(at);
    true
}

fn value(code: Code, v: f64, high: f64) -> Option<f32> {
    (code == SUCCESS && v.is_finite() && (0.0..=high).contains(&v)).then_some(v as f32)
}

#[derive(Default)]
pub(super) struct Sensor {
    // Defer loading until the active renderer has its adapter. Try once
    // per sampling session, including failures. Do not retry per frame.
    tried: bool,
    card: Option<Connected>,
}

impl Sensor {
    pub(super) fn connected(&self) -> bool {
        self.card.is_some()
    }

    pub(super) fn read(&mut self, process: Option<f32>) -> Option<Board> {
        if !self.tried {
            let host = crate::host::existing()?;
            self.tried = true;
            let (vendor, device) = host.adapter_ids()?;
            let preference = std::env::var("VICITY_ADLX").unwrap_or_default();
            if vendor != 0x1002
                || !cfg!(target_arch = "x86_64")
                || preference == "0"
                || (preference != "1" && (device != 0x7550 || process.is_some()))
            {
                return None;
            }
            // SAFETY: this is the live device selected by the engine.
            let id = unsafe { host.device.GetAdapterLuid() };
            self.card = Connected::open(Luid {
                low: id.LowPart,
                high: id.HighPart,
            });
            if self.card.is_some() {
                tracing::info!("AMD hardware counters available (whole card, once per second)");
            }
        }
        self.card.as_mut()?.poll()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_or_stale_metrics_are_not_idle_readings() {
        let mut stamp = None;
        for (next, good) in [
            (0, true),
            (50, true),
            (50, false),
            (2, false),
            (7, false),
            (51, true),
        ] {
            assert_eq!(fresh(&mut stamp, next), good);
        }
        for v in [f64::NAN, f64::INFINITY, -1.0, 100.1] {
            assert!(value(SUCCESS, v, 100.).is_none());
        }
        assert!(value(4, 88., 100.).is_none());
        assert_eq!(value(SUCCESS, 0., 100.), Some(0.));
        assert_eq!(value(SUCCESS, 100., 100.), Some(100.));
    }

    #[test]
    #[ignore = "requires an AMD card with ADLX 1.5"]
    fn current_adapter_returns_fresh_board_samples() {
        let host = crate::host::host().unwrap();
        let id = unsafe { host.device.GetAdapterLuid() };
        let direct = Luid {
            low: id.LowPart,
            high: id.HighPart,
        };
        let mut sensor = Connected::open(direct).expect("ADLX");
        let first = sensor.poll().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1050));
        let next = sensor.poll().unwrap();
        assert!(first.load.is_some() && next.load.is_some());
        eprintln!("ADLX {first:?} -> {next:?}");
        for _ in 0..16 {
            assert!(
                sensor
                    ._session
                    .lookup(Luid {
                        low: !direct.low,
                        high: !direct.high
                    })
                    .is_none()
            );
            assert!(sensor._session.lookup(direct).is_some());
        }
        drop(sensor);
        assert!(Connected::open(direct).is_none());
    }
}

//
// MIT License
//
// Copyright Advanced Micro Devices, Inc. All rights reserved.
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.
