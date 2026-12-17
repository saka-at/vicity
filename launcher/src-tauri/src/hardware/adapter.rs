//! Share one DXGI choice for detection, driver and scheduling. The launcher
//! cannot reproduce the engine's Agility SDK runtime check. Only the engine
//! reporting its actual device LUID (#84b) can settle which GPU renders.

use std::sync::Mutex;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_FLAG_NONE, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FEATURE_D3D12_OPTIONS12,
    D3D12_FEATURE_DATA_D3D12_OPTIONS12, D3D12CreateDevice, ID3D12Device, ID3D12Device4,
    ID3D12Device10, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIFactory6,
};
use windows::core::Interface;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Model {
    vendor: u32,
    device: u32,
    subsystem: u32,
}

#[derive(Clone, Copy)]
struct Choice {
    model: Model,
    luid: LUID,
    provisional: bool,
}

struct Candidate<A> {
    adapter: A,
    desc: DXGI_ADAPTER_DESC1,
}

impl<A> Candidate<A> {
    fn model(&self) -> Model {
        Model {
            vendor: self.desc.VendorId,
            device: self.desc.DeviceId,
            subsystem: self.desc.SubSysId,
        }
    }

    fn name(&self) -> String {
        let text = &self.desc.Description;
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        String::from_utf16_lossy(&text[..end]).trim().to_owned()
    }
}

trait Probe {
    type Adapter;
    fn enumerate(&self, index: u32) -> Option<Self::Adapter>;
    fn describe(&self, adapter: &Self::Adapter) -> Option<DXGI_ADAPTER_DESC1>;
    fn preferred(&self) -> Option<Candidate<Self::Adapter>>;
    fn supported_device(&self, adapter: &Self::Adapter) -> Option<LUID>;
    fn driver(&self, adapter: &Self::Adapter) -> Option<i64>;
}

fn software(desc: &DXGI_ADAPTER_DESC1) -> bool {
    desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0
}

fn choose<P: Probe>(probe: &P, cards: &[Candidate<P::Adapter>]) -> Option<(usize, bool)> {
    // Main's EnumAdapters1 order, including the first card on equal memory.
    let legacy = (0..cards.len()).reduce(|best, i| {
        if cards[i].desc.DedicatedVideoMemory > cards[best].desc.DedicatedVideoMemory {
            i
        } else {
            best
        }
    })?;
    if cards.len() == 1 {
        return Some((legacy, false));
    }
    let fallback = Some((legacy, true));
    let Some(preferred) = probe.preferred() else {
        return fallback;
    };
    let luid = preferred.desc.AdapterLuid;
    let Some(first) = cards
        .iter()
        .position(|c| c.desc.AdapterLuid == luid && c.model() == preferred.model())
    else {
        return fallback;
    };
    if first == legacy {
        return Some((legacy, false));
    }

    // Only positive evidence on the first preferred card can break a
    // disagreement. A negative result could just be the system runtime.
    // Never skip past it or try the launcher's per-exe default device.
    let candidate = &cards[first];
    if candidate.name().is_empty()
        || candidate.desc.VendorId == 0
        || candidate.desc.DedicatedVideoMemory == 0
        || probe.supported_device(&candidate.adapter) != Some(luid)
    {
        return fallback;
    }
    Some((first, false))
}

// The backend retains Hardware until detect runs again. Keep its choice
// between full detections, but bind it to a fresh DXGI adapter on every read.
// A driver restart can assign a new LUID. Don't guess between identical cards.
fn rebind<A>(choice: Choice, cards: &[Candidate<A>]) -> Option<usize> {
    if let Some(i) = cards
        .iter()
        .position(|c| c.model() == choice.model && c.desc.AdapterLuid == choice.luid)
    {
        return Some(i);
    }
    let mut matching = cards
        .iter()
        .enumerate()
        .filter(|(_, c)| c.model() == choice.model);
    let (i, _) = matching.next()?;
    matching.next().is_none().then_some(i)
}

#[derive(Default)]
struct Selection(Option<Choice>);

impl Selection {
    fn refresh<P: Probe>(&mut self, probe: &P, detect: bool) -> Option<Candidate<P::Adapter>> {
        let mut cards: Vec<_> = (0..)
            .map_while(|i| probe.enumerate(i))
            .filter_map(|adapter| {
                let desc = probe.describe(&adapter)?;
                (!software(&desc)).then_some(Candidate { adapter, desc })
            })
            .collect();
        // Full detection retries a provisional choice. With no previous
        // choice even a standalone driver/HAGS read retries enumeration.
        // During a driver restart never replace the detected GPU with a
        // different card just because that one remained visible.
        let (index, provisional) = match self.0 {
            Some(choice) if !detect => (rebind(choice, &cards)?, choice.provisional),
            _ => choose(probe, &cards)?,
        };
        let card = cards.swap_remove(index);
        self.0 = Some(Choice {
            model: card.model(),
            luid: card.desc.AdapterLuid,
            provisional,
        });
        Some(card)
    }

    fn detect<P: Probe>(&mut self, probe: &P) -> Option<super::Hardware> {
        let card = self.refresh(probe, true)?;
        Some(super::gpu_facts(
            card.name(),
            card.desc.DedicatedVideoMemory,
            card.desc.VendorId,
        ))
    }

    fn driver<P: Probe>(&mut self, probe: &P) -> Option<String> {
        let card = self.refresh(probe, false)?;
        driver_version(probe.driver(&card.adapter))
    }

    fn scheduling<P: Probe, T>(
        &mut self,
        probe: &P,
        query: impl FnOnce(LUID) -> Option<T>,
    ) -> Option<(String, T)> {
        // Use main's Factory6 lookup directly when it sees the selected
        // card. Re-enumerate only to resolve a different preference or LUID.
        let preferred = probe.preferred()?;
        let card = if self.0.is_some_and(|choice| {
            choice.luid == preferred.desc.AdapterLuid && choice.model == preferred.model()
        }) {
            preferred
        } else {
            self.refresh(probe, false)?
        };
        Some((card.name(), query(card.desc.AdapterLuid)?))
    }
}

fn driver_version(version: Option<i64>) -> Option<String> {
    let v = version.filter(|v| *v != 0)? as u64;
    Some(format!(
        "{}.{}.{}.{}",
        v >> 48,
        (v >> 32) & 0xFFFF,
        (v >> 16) & 0xFFFF,
        v & 0xFFFF
    ))
}

impl Probe for IDXGIFactory1 {
    type Adapter = IDXGIAdapter1;

    fn enumerate(&self, index: u32) -> Option<Self::Adapter> {
        // SAFETY: DXGI returns an owned adapter or an error at the end.
        unsafe { self.EnumAdapters1(index).ok() }
    }

    fn describe(&self, adapter: &Self::Adapter) -> Option<DXGI_ADAPTER_DESC1> {
        unsafe { adapter.GetDesc1().ok() }
    }

    fn preferred(&self) -> Option<Candidate<Self::Adapter>> {
        let factory = self.cast::<IDXGIFactory6>().ok()?;
        for i in 0.. {
            // SAFETY: only use readable descriptions from this factory.
            let adapter: IDXGIAdapter1 = unsafe {
                factory.EnumAdapterByGpuPreference(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            }
            .ok()?;
            let desc = self.describe(&adapter)?;
            if !software(&desc) {
                return Some(Candidate { adapter, desc });
            }
        }
        None
    }

    fn supported_device(&self, adapter: &Self::Adapter) -> Option<LUID> {
        let mut device: Option<ID3D12Device> = None;
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: the feature buffer matches OPTIONS12. The closed direct list
        // and device are only queried for interfaces, then released without work.
        unsafe {
            D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
            let device = device?;
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS12,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
                .ok()?;
            if !options.EnhancedBarriersSupported.as_bool() {
                return None;
            }
            device.cast::<ID3D12Device10>().ok()?;
            device
                .cast::<ID3D12Device4>()
                .ok()?
                .CreateCommandList1::<ID3D12GraphicsCommandList>(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    D3D12_COMMAND_LIST_FLAG_NONE,
                )
                .ok()?
                .cast::<ID3D12GraphicsCommandList7>()
                .ok()?;
            self.IsCurrent().as_bool().then(|| device.GetAdapterLuid())
        }
    }

    fn driver(&self, adapter: &Self::Adapter) -> Option<i64> {
        // SAFETY: query the user-mode driver on this freshly enumerated adapter.
        unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok() }
    }
}

static SELECTION: Mutex<Selection> = Mutex::new(Selection(None));

fn factory() -> Option<IDXGIFactory1> {
    // SAFETY: same DXGI enumeration as the original hardware lookup.
    unsafe { CreateDXGIFactory1().ok() }
}

fn selection() -> std::sync::MutexGuard<'static, Selection> {
    SELECTION.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn detect() -> Option<super::Hardware> {
    selection().detect(&factory()?)
}

pub(super) fn driver() -> Option<String> {
    selection().driver(&factory()?)
}

pub(crate) fn scheduling<T>(query: impl FnOnce(LUID) -> Option<T>) -> Option<(String, T)> {
    selection().scheduling(&factory()?, query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn luid(id: u32) -> LUID {
        LUID {
            LowPart: id,
            HighPart: 0,
        }
    }

    fn card(id: u32, mib: usize) -> DXGI_ADAPTER_DESC1 {
        let mut desc = DXGI_ADAPTER_DESC1 {
            AdapterLuid: luid(id),
            DedicatedVideoMemory: mib << 20,
            VendorId: 0x1002,
            DeviceId: id,
            SubSysId: 123,
            ..Default::default()
        };
        let name = if id == 1 {
            " AMD Radeon RX 9070 XT "
        } else {
            "Second GPU"
        };
        for (out, c) in desc.Description.iter_mut().zip(name.encode_utf16()) {
            *out = c;
        }
        desc
    }

    #[derive(Default)]
    struct Fake {
        cards: Vec<DXGI_ADAPTER_DESC1>,
        preferred: Option<LUID>,
        supported: Option<LUID>,
        unreadable: Option<LUID>,
        calls: Cell<usize>,
        driver: Option<i64>,
        driver_target: Cell<Option<LUID>>,
    }

    impl Probe for Fake {
        type Adapter = usize;

        fn enumerate(&self, index: u32) -> Option<usize> {
            ((index as usize) < self.cards.len()).then_some(index as usize)
        }

        fn describe(&self, i: &usize) -> Option<DXGI_ADAPTER_DESC1> {
            let desc = self.cards[*i];
            (self.unreadable != Some(desc.AdapterLuid)).then_some(desc)
        }

        fn preferred(&self) -> Option<Candidate<usize>> {
            let luid = self.preferred?;
            let adapter = self.cards.iter().position(|d| d.AdapterLuid == luid)?;
            Some(Candidate {
                adapter,
                desc: self.cards[adapter],
            })
        }

        fn supported_device(&self, i: &usize) -> Option<LUID> {
            self.calls.set(self.calls.get() + 1);
            assert_eq!(self.preferred, Some(self.cards[*i].AdapterLuid));
            self.supported
        }

        fn driver(&self, i: &usize) -> Option<i64> {
            self.driver_target.set(Some(self.cards[*i].AdapterLuid));
            self.driver
        }
    }

    #[test]
    fn one_hardware_card_preserves_main_facts_driver_and_scheduler_without_devices() {
        let mut software = card(3, 32768);
        software.Flags = DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32;
        let mut fake = Fake {
            cards: vec![software, card(1, 16368)],
            preferred: Some(luid(1)),
            driver: Some(0x0020_0000_5221_2720),
            ..Fake::default()
        };
        let mut selection = Selection::default();
        let hw = selection.detect(&fake).unwrap();
        assert_eq!(hw.gpu, "AMD Radeon RX 9070 XT");
        assert_eq!(hw.vendor, "AMD");
        assert_eq!(hw.family, "RDNA4");
        assert!(!hw.rtx);
        assert_eq!(hw.vram_gb, 16);
        assert_eq!(selection.driver(&fake).as_deref(), Some("32.0.21025.10016"));
        assert_eq!(fake.driver_target.get(), Some(luid(1)));
        for state in [Some(true), Some(false), None] {
            let result = selection.scheduling(&fake, |id| {
                assert_eq!(id, luid(1));
                state
            });
            assert_eq!(result, state.map(|s| (hw.gpu.clone(), s)));
        }
        for driver in [None, Some(0)] {
            fake.driver = driver;
            assert_eq!(selection.driver(&fake), None);
        }
        // A separate EnumAdapters1 description failure cannot blank the
        // Factory6 description that main uses directly for scheduling.
        fake.unreadable = Some(luid(1));
        assert_eq!(selection.scheduling(&fake, Some), Some((hw.gpu, luid(1))));
        fake.preferred = None;
        assert_eq!(selection.scheduling(&fake, |_| Some(true)), None);
        assert_eq!(fake.calls.get(), 0);
    }

    #[test]
    fn small_integrated_and_discrete_agree_without_a_device() {
        let fake = Fake {
            cards: vec![card(2, 485), card(1, 16368)],
            preferred: Some(luid(1)),
            ..Fake::default()
        };
        let mut selection = Selection::default();
        assert_eq!(
            selection.detect(&fake).unwrap().gpu,
            "AMD Radeon RX 9070 XT"
        );
        assert_eq!(selection.scheduling(&fake, Some).unwrap().1, luid(1));
        assert_eq!(fake.calls.get(), 0);
    }

    #[test]
    fn inconclusive_probe_preserves_largest_or_first_tie_then_detection_retries() {
        for memory in [8192, 16384] {
            let mut fake = Fake {
                cards: vec![card(1, 16384), card(2, memory)],
                preferred: Some(luid(2)),
                ..Fake::default()
            };
            let mut selection = Selection::default();
            // The system runtime cannot confirm any card. Never skip
            // ahead on a negative, nor try a process-default device.
            let hw = selection.detect(&fake).unwrap();
            assert_eq!(hw.gpu, "AMD Radeon RX 9070 XT");
            assert!(selection.0.unwrap().provisional);
            assert_eq!(selection.scheduling(&fake, Some), Some((hw.gpu, luid(1))));
            assert_eq!(fake.calls.get(), 1);
            fake.supported = Some(luid(2));
            let hw = selection.detect(&fake).unwrap();
            assert_eq!(hw.gpu, "Second GPU");
            assert!(!selection.0.unwrap().provisional);
            assert_eq!(selection.scheduling(&fake, Some), Some((hw.gpu, luid(2))));
            selection.driver(&fake);
            assert_eq!(fake.driver_target.get(), Some(luid(2)));
            assert_eq!(fake.calls.get(), 2);
        }
    }

    #[test]
    fn missing_preference_bad_description_or_wrong_device_keeps_dxgi_choice() {
        let mut fake = Fake {
            cards: vec![card(1, 16384), card(2, 8192)],
            ..Fake::default()
        };
        let mut selection = Selection::default();
        assert_eq!(selection.detect(&fake).unwrap().vram_gb, 16);
        assert!(selection.0.unwrap().provisional);
        fake.preferred = Some(luid(2));
        fake.supported = Some(luid(3));
        assert_eq!(selection.detect(&fake).unwrap().vram_gb, 16);
        assert!(selection.0.unwrap().provisional);
        fake.supported = Some(luid(2));
        fake.unreadable = Some(luid(2));
        assert_eq!(selection.detect(&fake).unwrap().vram_gb, 16);
        fake.unreadable = Some(luid(1));
        assert_eq!(selection.detect(&fake).unwrap().vram_gb, 8);
        assert_eq!(fake.calls.get(), 1);
    }

    #[test]
    fn driver_restart_does_not_switch_to_the_remaining_integrated_card() {
        let mut fake = Fake {
            cards: vec![card(1, 16384), card(2, 485)],
            preferred: Some(luid(1)),
            driver: Some(123),
            ..Fake::default()
        };
        let mut selection = Selection::default();
        let hw = selection.detect(&fake).unwrap();
        let mut discrete = fake.cards.remove(0);
        fake.preferred = Some(luid(2));
        assert_eq!(selection.driver(&fake), None);
        assert_eq!(selection.scheduling(&fake, Some), None);
        assert_eq!(fake.driver_target.get(), None);
        discrete.AdapterLuid = luid(9);
        fake.cards.push(discrete);
        fake.preferred = Some(luid(9));
        assert_eq!(selection.driver(&fake).as_deref(), Some("0.0.0.123"));
        assert_eq!(fake.driver_target.get(), Some(luid(9)));
        assert_eq!(selection.scheduling(&fake, Some), Some((hw.gpu, luid(9))));
        assert_eq!(fake.calls.get(), 0);
    }

    #[test]
    fn failed_first_lookup_retries_and_driver_restart_rebinds_the_same_card() {
        let mut fake = Fake::default();
        let mut selection = Selection::default();
        assert!(selection.detect(&fake).is_none());
        fake.cards = vec![card(1, 16384)];
        fake.preferred = Some(luid(1));
        fake.driver = Some(1);
        assert_eq!(selection.driver(&fake).as_deref(), Some("0.0.0.1"));
        fake.cards[0].AdapterLuid = luid(9);
        let mut other = card(1, 32768);
        other.SubSysId += 1;
        fake.cards.push(other);
        fake.preferred = Some(luid(9));
        fake.driver = Some(2);
        assert_eq!(selection.driver(&fake).as_deref(), Some("0.0.0.2"));
        assert_eq!(fake.driver_target.get(), Some(luid(9)));
        assert_eq!(selection.scheduling(&fake, Some).unwrap().1, luid(9));
        assert_eq!(fake.calls.get(), 0);
    }

    #[test]
    #[ignore = "read-only comparison where the renderer and legacy launcher should agree"]
    fn matches_legacy_dxgi_on_reference_pc() {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
        // SAFETY: compare with the original DXGI enumeration and driver query.
        let (desc, version) = unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory1>().unwrap();
            let cards = (0..)
                .map_while(|i| factory.EnumAdapters1(i).ok())
                .map(|a| (a.GetDesc1().unwrap(), a))
                .filter(|(d, _)| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0);
            // Virtual display adapters can also be listed without the software flag.
            let (desc, adapter) = cards
                .inspect(|(d, _)| {
                    let name = String::from_utf16_lossy(&d.Description);
                    eprintln!(
                        "DXGI: {} | {} MiB",
                        name.trim_end_matches('\0'),
                        d.DedicatedVideoMemory >> 20
                    );
                })
                .reduce(|first, next| {
                    if next.0.DedicatedVideoMemory > first.0.DedicatedVideoMemory {
                        next
                    } else {
                        first
                    }
                })
                .unwrap();
            (desc, adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok())
        };
        let hw = crate::hardware::detect();
        let selected = selection().0.unwrap();
        assert_eq!(selected.luid, desc.AdapterLuid);
        assert_eq!(selected.model.vendor, desc.VendorId);
        assert_eq!(
            hw.vram_gb,
            ((desc.DedicatedVideoMemory as f64) / (1u64 << 30) as f64).round() as u32
        );
        let name = String::from_utf16_lossy(&desc.Description);
        assert_eq!(hw.gpu, name.trim_end_matches('\0').trim());
        let driver = crate::hardware::gpu_driver();
        assert_eq!(driver, driver_version(version).unwrap_or_default());
        eprintln!("{} | {} GB | {driver}", hw.gpu, hw.vram_gb);
    }
}
