//! Provisional only. Mirror vicity-gpu's create_host_device and enhanced_barriers.
//! The engine can still encounter a different device when it starts.

use std::sync::Mutex;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_FLAG_NONE, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FEATURE_D3D12_OPTIONS12,
    D3D12_FEATURE_DATA_D3D12_OPTIONS12, D3D12CreateDevice, ID3D12Device, ID3D12Device4,
    ID3D12Device10, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIDevice, IDXGIFactory4, IDXGIFactory6,
};
use windows::core::Interface;

#[derive(Clone)]
pub(crate) struct Card {
    pub name: String,
    pub memory: usize,
    pub vendor: u32,
    pub luid: LUID,
    pub driver: Option<String>,
}

#[derive(Clone, Copy)]
struct Device {
    luid: LUID,
    barriers: bool,
    device10: bool,
    list7: bool,
}

trait Probe {
    type Adapter;
    fn preferred(&self, index: u32) -> Option<Self::Adapter>;
    fn software(&self, adapter: &Self::Adapter) -> bool;
    fn create(&self, adapter: Option<&Self::Adapter>) -> Option<Device>;
    fn describe(&self, luid: LUID) -> Option<Card>;
}

fn select<P: Probe>(probe: &P) -> Option<Card> {
    let eligible = |d: &Device| d.barriers && d.device10 && d.list7;
    for index in 0.. {
        let Some(adapter) = probe.preferred(index) else {
            break;
        };
        if !probe.software(&adapter)
            && let Some(d) = probe.create(Some(&adapter)).filter(eligible)
        {
            // Metadata failure on the winner must never promote a different card.
            return probe.describe(d.luid);
        }
    }
    probe.describe(probe.create(None).filter(eligible)?.luid)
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

impl Probe for IDXGIFactory4 {
    type Adapter = IDXGIAdapter1;

    fn preferred(&self, index: u32) -> Option<Self::Adapter> {
        // SAFETY: DXGI returns an owned adapter or an error at the end.
        unsafe {
            self.cast::<IDXGIFactory6>()
                .ok()?
                .EnumAdapterByGpuPreference(index, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
                .ok()
        }
    }

    fn software(&self, adapter: &Self::Adapter) -> bool {
        // Like the engine, still try device creation if the description failed.
        unsafe { adapter.GetDesc1() }
            .is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0)
    }

    fn create(&self, adapter: Option<&Self::Adapter>) -> Option<Device> {
        let mut device: Option<ID3D12Device> = None;
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: the feature buffer matches OPTIONS12. The closed direct list
        // and device are only queried for interfaces, then released without work.
        unsafe {
            match adapter {
                Some(a) => D3D12CreateDevice(a, D3D_FEATURE_LEVEL_12_0, &mut device),
                None => D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device),
            }
            .ok()?;
            let device = device?;
            let barriers = device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS12,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
                .is_ok()
                && options.EnhancedBarriersSupported.as_bool();
            let device10 = barriers && device.cast::<ID3D12Device10>().is_ok();
            let list7 = device10
                && device
                    .cast::<ID3D12Device4>()
                    .and_then(|d| {
                        d.CreateCommandList1::<ID3D12GraphicsCommandList>(
                            0,
                            D3D12_COMMAND_LIST_TYPE_DIRECT,
                            D3D12_COMMAND_LIST_FLAG_NONE,
                        )
                    })
                    .and_then(|l| l.cast::<ID3D12GraphicsCommandList7>())
                    .is_ok();
            Some(Device {
                luid: device.GetAdapterLuid(),
                barriers,
                device10,
                list7,
            })
        }
    }

    fn describe(&self, luid: LUID) -> Option<Card> {
        // SAFETY: use the created device's LUID even for the default path.
        unsafe {
            let adapter = self.EnumAdapterByLuid::<IDXGIAdapter1>(luid).ok()?;
            let desc = adapter.GetDesc1().ok()?;
            let len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            Some(Card {
                name: String::from_utf16_lossy(&desc.Description[..len])
                    .trim()
                    .to_owned(),
                memory: desc.DedicatedVideoMemory,
                vendor: desc.VendorId,
                luid,
                driver: driver_version(adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok()),
            })
        }
    }
}

// Keep only the factory and facts, never a D3D12 device. IsCurrent invalidates
// the enumeration when adapters change.
struct Snapshot {
    factory: IDXGIFactory4,
    card: Option<Card>,
}

impl Snapshot {
    fn probe() -> Option<Self> {
        // SAFETY: a new DXGI factory, with no debugging flags.
        let factory =
            unsafe { CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) }.ok()?;
        let card = select(&factory);
        let snapshot = Self { factory, card };
        snapshot.is_current().then_some(snapshot)
    }

    fn is_current(&self) -> bool {
        unsafe { self.factory.IsCurrent().as_bool() }
    }
}

// The backend retains Hardware until the next detect(). Keep its LUID even
// across a temporary change in the preferred card (e.g. docking).
struct Detection {
    original: LUID,
    latest: Snapshot,
}

static DETECTION: Mutex<Option<Detection>> = Mutex::new(None);

pub(super) fn detect() -> Option<Card> {
    let mut detection = DETECTION.lock().ok()?;
    *detection = Snapshot::probe().and_then(|latest| {
        Some(Detection {
            original: latest.card.as_ref()?.luid,
            latest,
        })
    });
    detection.as_ref()?.latest.card.clone()
}

fn revalidate(original: LUID, next: Option<&Card>) -> Option<Card> {
    next.filter(|c| c.luid == original).cloned()
}

pub(crate) fn current() -> Option<Card> {
    let mut detection = DETECTION.lock().ok()?;
    let cached = detection.as_mut()?;
    if !cached.latest.is_current() {
        cached.latest = Snapshot::probe()?;
    }
    revalidate(cached.original, cached.latest.card.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    struct Adapter {
        device: Device,
        memory: usize,
        software: bool,
        creation_fails: bool,
        description_fails: bool,
        driver: Option<i64>,
    }

    fn card(id: u32, memory: usize) -> Adapter {
        Adapter {
            device: Device {
                luid: LUID {
                    LowPart: id,
                    HighPart: 0,
                },
                barriers: true,
                device10: true,
                list7: true,
            },
            memory,
            software: false,
            creation_fails: false,
            description_fails: false,
            driver: Some(0x0020_0000_5221_2720),
        }
    }

    struct Fake<'a>(&'a [Adapter], Option<Adapter>);

    impl Probe for Fake<'_> {
        type Adapter = Adapter;

        fn preferred(&self, index: u32) -> Option<Adapter> {
            self.0.get(index as usize).copied()
        }

        fn software(&self, adapter: &Adapter) -> bool {
            adapter.software
        }

        fn create(&self, adapter: Option<&Adapter>) -> Option<Device> {
            let a = adapter.or(self.1.as_ref())?;
            (!a.creation_fails).then_some(a.device)
        }

        fn describe(&self, luid: LUID) -> Option<Card> {
            let a = self
                .0
                .iter()
                .chain(&self.1)
                .find(|a| a.device.luid == luid)?;
            (!a.description_fails).then(|| Card {
                name: luid.LowPart.to_string(),
                memory: a.memory,
                vendor: 0x1002,
                luid,
                driver: driver_version(a.driver),
            })
        }
    }

    #[test]
    fn preference_order_wins_even_with_more_memory_or_a_tie() {
        for memory in [8, 16] {
            let a = card(1, 8);
            let b = card(2, memory);
            for pair in [[a, b], [b, a]] {
                let selected = select(&Fake(&pair, None)).unwrap();
                assert_eq!(selected.luid, pair[0].device.luid);
                assert_eq!(selected.memory, pair[0].memory);
            }
        }
    }

    #[test]
    fn ineligible_largest_card_is_skipped_and_cannot_win_by_default() {
        let large = card(1, 24);
        let small = card(2, 8);
        let mut bad = [large; 4];
        bad[0].creation_fails = true;
        bad[1].device.barriers = false;
        bad[2].device.device10 = false;
        bad[3].device.list7 = false;
        for candidate in bad {
            let chosen = select(&Fake(&[candidate, small], None)).unwrap();
            assert_eq!(chosen.luid, small.device.luid);
            assert!(select(&Fake(&[candidate], Some(candidate))).is_none());
        }
    }

    #[test]
    fn software_is_skipped_and_default_resolves_its_own_device() {
        let mut software = card(1, 32);
        software.software = true;
        let fallback = card(2, 8);
        for preferred in [&[][..], &[software][..]] {
            assert!(select(&Fake(preferred, None)).is_none());
            let chosen = select(&Fake(preferred, Some(fallback))).unwrap();
            assert_eq!(chosen.luid, fallback.device.luid);
            assert_eq!(chosen.driver.as_deref(), Some("32.0.21025.10016"));
        }
    }

    #[test]
    fn missing_metadata_never_uses_another_cards_driver() {
        let other = card(2, 16);
        let mut first = card(1, 8);
        for driver in [None, Some(0)] {
            first.driver = driver;
            let chosen = select(&Fake(&[first, other], Some(other))).unwrap();
            assert_eq!(chosen.luid, first.device.luid);
            assert!(chosen.driver.is_none());
        }
        first.description_fails = true;
        assert!(select(&Fake(&[first, other], Some(other))).is_none());
    }

    #[test]
    fn revalidation_refreshes_only_the_original_device() {
        let original = select(&Fake(&[card(1, 16)], None)).unwrap();
        let changed = select(&Fake(&[card(2, 16)], None));
        assert!(revalidate(original.luid, changed.as_ref()).is_none());
        assert!(revalidate(original.luid, None).is_none());
        let mut updated = original.clone();
        updated.driver = Some("1.2.3.4".into());
        let fresh = revalidate(original.luid, Some(&updated)).unwrap();
        assert_eq!(fresh.driver.as_deref(), Some("1.2.3.4"));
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
        let selected = current().unwrap();
        assert_eq!(selected.luid, desc.AdapterLuid);
        assert_eq!(selected.vendor, desc.VendorId);
        assert_eq!(selected.memory, desc.DedicatedVideoMemory);
        let name = String::from_utf16_lossy(&desc.Description);
        assert_eq!(hw.gpu, name.trim_end_matches('\0').trim());
        let driver = crate::hardware::gpu_driver();
        assert_eq!(driver, driver_version(version).unwrap_or_default());
        eprintln!("{} | {} GB | {driver}", hw.gpu, hw.vram_gb);
    }
}
