//! PC setup's read-only scheduling probe. HwSchMode is an optional policy
//! override. It can be absent while scheduling is on, or stale until restart.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum State {
    On,
    Off,
    Unsupported,
}

// d3dkmdt.h. A newer feature mask has two support bits. The enabled-by-default
// bit of the older mask is NOT the running scheduler's state.
fn wddm29(bits: u32) -> State {
    if bits & 4 != 0 {
        State::On
    } else if bits & 3 != 0 {
        State::Off
    } else {
        State::Unsupported
    }
}

fn wddm27(bits: u32) -> State {
    if bits & 2 != 0 {
        State::On
    } else if bits & 1 != 0 {
        State::Off
    } else {
        State::Unsupported
    }
}

#[cfg(windows)]
fn scheduling(luid: windows::Win32::Foundation::LUID) -> Option<State> {
    use windows::Wdk::Graphics::Direct3D::{
        D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERYADAPTERINFO,
        D3DKMT_WDDM_2_7_CAPS, D3DKMT_WDDM_2_9_CAPS, D3DKMTCloseAdapter, D3DKMTOpenAdapterFromLuid,
        D3DKMTQueryAdapterInfo, KMTQAITYPE_WDDM_2_7_CAPS, KMTQAITYPE_WDDM_2_9_CAPS,
    };

    let mut open = D3DKMT_OPENADAPTERFROMLUID {
        AdapterLuid: luid,
        hAdapter: 0,
    };
    // SAFETY: the LUID came from DXGI. Both caps structures are single
    // DWORDs in the Windows SDK. The query borrows the initialized output
    // for the call only, and the handle is closed on every successful open.
    const _: () = assert!(size_of::<D3DKMT_WDDM_2_7_CAPS>() == size_of::<u32>());
    const _: () = assert!(size_of::<D3DKMT_WDDM_2_9_CAPS>() == size_of::<u32>());
    unsafe {
        if !D3DKMTOpenAdapterFromLuid(&mut open).is_ok() {
            return None;
        }
        let query = |kind| {
            let mut caps = 0u32;
            let mut info = D3DKMT_QUERYADAPTERINFO {
                hAdapter: open.hAdapter,
                Type: kind,
                pPrivateDriverData: (&raw mut caps).cast(),
                PrivateDriverDataSize: size_of::<u32>() as u32,
            };
            D3DKMTQueryAdapterInfo(&mut info).is_ok().then_some(caps)
        };
        let state = query(KMTQAITYPE_WDDM_2_9_CAPS)
            .map(wddm29)
            .or_else(|| query(KMTQAITYPE_WDDM_2_7_CAPS).map(wddm27));
        let _ = D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
            hAdapter: open.hAdapter,
        });
        state
    }
}

#[cfg(windows)]
pub(super) fn read() -> Option<(String, State)> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
        IDXGIAdapter1, IDXGIFactory6,
    };

    // Match the engine's high-performance ordering without starting a D3D12
    // device in PC setup. Report the actual queried card. Never substitute
    // the iGPU's state if a discrete card's query fails.
    unsafe {
        let factory = CreateDXGIFactory1::<IDXGIFactory6>().ok()?;
        for i in 0.. {
            let adapter = factory
                .EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                    i,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                )
                .ok()?;
            let desc = adapter.GetDesc1().ok()?;
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end])
                .trim()
                .to_owned();
            return Some((name, scheduling(desc.AdapterLuid)?));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_state_is_distinct_from_support_and_default() {
        assert_eq!(wddm27(0b000), State::Unsupported);
        assert_eq!(wddm27(0b001), State::Off);
        assert_eq!(wddm27(0b101), State::Off);
        assert_eq!(wddm27(0b011), State::On);
        assert_eq!(wddm27(0b111), State::On);
        assert_eq!(wddm29(0b000), State::Unsupported);
        assert_eq!(wddm29(0b010), State::Off);
        assert_eq!(wddm29(0b110), State::On);
        assert_eq!(wddm29(0b111), State::On);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "read-only check on a machine with a WDDM 2.7+ GPU"]
    fn read_running_scheduler() {
        let (gpu, state) = read().expect("could not query the preferred GPU");
        eprintln!("{gpu} | hardware scheduling {state:?}");
        assert!(!gpu.is_empty());
    }
}
