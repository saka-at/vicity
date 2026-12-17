//! One immutable CPU SRV per registry texture. Texture workers can make it
//! ahead, but never see a title handle, a shader-visible heap or its lock.
//! A recording thread or drain still decides *which* texture and mip range
//! to show at the usual point. A miss never waits for a worker.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;

use crate::texevents::Hosted;

const KIND: D3D12_DESCRIPTOR_HEAP_TYPE = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
const SLOTS: u32 = 65_536;

struct Pool {
    _heap: ID3D12DescriptorHeap,
    base: usize,
    step: usize,
    free: Mutex<Vec<u32>>,
}

impl Pool {
    fn new(device: &ID3D12Device, count: u32) -> windows::core::Result<Self> {
        // SAFETY: CPU-only heap on the same device as the destinations.
        unsafe {
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: KIND,
                NumDescriptors: count,
                ..Default::default()
            })?;
            Ok(Self {
                base: heap.GetCPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(KIND) as usize,
                _heap: heap,
                free: Mutex::new((0..count).rev().collect()),
            })
        }
    }

    fn prepare(
        &self,
        device: &ID3D12Device,
        texture: &ID3D12Resource,
        words: [u32; 10],
        desc: &D3D12_SHADER_RESOURCE_VIEW_DESC,
        ahead: bool,
    ) -> Option<Prepared<'_>> {
        let index = self.free.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
        let slot = Prepared { pool: self, index, words, ahead };
        // SAFETY: private slot until this returns. Never hold the pool
        // lock across a driver call.
        unsafe { device.CreateShaderResourceView(texture, Some(desc), slot.cpu()) };
        Some(slot)
    }
}

/// Held by exactly one Hosted (one immutable D3D resource, even across
/// changes of title address or mip handle). Its OnceLock publishes the
/// slot only after CreateShaderResourceView returns.
pub(crate) struct Prepared<'a> {
    pool: &'a Pool,
    index: u32,
    words: [u32; 10],
    ahead: bool,
}

impl Prepared<'_> {
    fn cpu(&self) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.pool.base + self.index as usize * self.pool.step }
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        // CopyDescriptorsSimple consumes the source synchronously. Each
        // reader borrows the Hosted through the call, so only now can this
        // CPU slot be reused. GPU slots and their resource holds still
        // belong to the original heap, list or stage and retire as before.
        self.pool.free.lock().unwrap_or_else(|e| e.into_inner()).push(self.index);
    }
}

static POOL: OnceLock<Pool> = OnceLock::new();

/// Once at host creation, after the capture hooks. No allocation of a
/// heap or wait for its creation inside a recording thread's made lock.
pub(crate) fn init(device: &ID3D12Device) {
    static ON: OnceLock<bool> = OnceLock::new();
    if crate::perf_flags::env_bool(&ON, "VICITY_STAGED_SRV", "stage texture event SRVs") {
        match Pool::new(device, SLOTS) {
            Ok(pool) => {
                let _ = POOL.set(pool);
            }
            Err(e) => tracing::warn!(error = %e, "texture events: no CPU descriptor heap, making views directly"),
        }
    }
}

fn checked(texture: &ID3D12Resource, words: &[u32; 10]) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    let mut desc = super::host::srv_desc(words);
    (super::host::fits(texture, Some(&mut desc.Format), false, &[])
        && super::host::in_texture(texture, &super::host::view_words(&desc), 4, false))
        .then_some(desc)
}

/// Only speculate for ordinary 2D RGBA8 and BC1-7 colour views. Exclude
/// conversions and invalid ranges before checked so only a real demand
/// can warn or count a format substitution.
fn ordinary(d: &D3D12_RESOURCE_DESC, w: &[u32; 10]) -> bool {
    let own = d.Format.0 as u32;
    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.DepthOrArraySize == 1 && d.SampleDesc.Count == 1
        && d.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 == 0
        && matches!(w[0], 28 | 29 | 71 | 72 | 74 | 75 | 77 | 78 | 80 | 81 | 83 | 84 | 95 | 96 | 98 | 99)
        && (own == w[0] || own == crate::resource::family(w[0]))
        && w[1] == D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32
        && w[2] == D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING
        && w[4] < u32::from(d.MipLevels)
        && (w[5] == u32::MAX || (w[5] > 0 && w[5] <= u32::from(d.MipLevels) - w[4]))
        && w[6] == 0 && w[7] == 0
}

pub(crate) fn ahead(hosted: &Hosted, words: [u32; 10]) {
    let Some(pool) = POOL.get() else { return };
    if hosted.srv.get().is_some() {
        return;
    }
    let Some(texture) = hosted.made() else { return };
    let Some(host) = crate::host::host() else { return };
    let start = Instant::now();
    // SAFETY: the worker holds the actual resource through creation.
    if !ordinary(&unsafe { texture.GetDesc() }, &words) {
        return;
    }
    let Some(desc) = checked(texture, &words) else { return };
    let Some(slot) = pool.prepare(&host.device, texture, words, &desc, true) else { return };
    // A racing first use may have won. Only the losing CPU slot is returned.
    let _ = hosted.srv.set(slot);
    AHEAD.note(start);
}

/// Write only at the caller's normal publication point, after registry
/// lookup/hold. Never cache misses, nulls or destinations.
pub(crate) fn write(
    device: &ID3D12Device,
    hosted: &Hosted,
    texture: &ID3D12Resource,
    words: [u32; 10],
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> bool {
    let start = Instant::now();
    let Some(path) = publish(device, POOL.get(), &hosted.srv, texture, words, at) else { return false };
    path.note(start);
    true
}

fn publish<'a>(
    device: &ID3D12Device,
    pool: Option<&'a Pool>,
    srv: &OnceLock<Prepared<'a>>,
    texture: &ID3D12Resource,
    words: [u32; 10],
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> Option<&'static Timing> {
    let cached = srv.get();
    if let Some(slot) = cached.filter(|s| s.words == words) {
        // Count format substitutions at every use in diagnostics.
        #[cfg(feature = "diagnostics")]
        checked(texture, &words)?;
        // SAFETY: immutable source on this texture, caller owns destination.
        unsafe { device.CopyDescriptorsSimple(1, at, slot.cpu(), KIND) };
        return Some(if slot.ahead { &WORKER_HIT } else { &HIT });
    }
    let desc = checked(texture, &words)?;
    if cached.is_none() && let Some(slot) = pool.and_then(|p| p.prepare(device, texture, words, &desc, false)) {
        // SAFETY: private source until after the copy. Another reader
        // may install a different view, never overwrite this one.
        unsafe { device.CopyDescriptorsSimple(1, at, slot.cpu(), KIND) };
        let _ = srv.set(slot);
        Some(&COLD)
    } else {
        // Different levels or view, no CPU slot, or staging disabled.
        // SAFETY: checked texture and the caller's own destination.
        unsafe { device.CreateShaderResourceView(texture, Some(&desc), at) };
        Some(&DIRECT)
    }
}

struct Timing {
    count: AtomicU64,
    ns: AtomicU64,
}

impl Timing {
    const fn new() -> Self {
        Self { count: AtomicU64::new(0), ns: AtomicU64::new(0) }
    }

    fn note(&self, start: Instant) {
        self.ns.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
        self.count.fetch_add(1, Relaxed);
    }

    fn take(&self) -> (u64, u64) {
        (self.count.swap(0, Relaxed), self.ns.swap(0, Relaxed) / 1000)
    }
}

static AHEAD: Timing = Timing::new();
static WORKER_HIT: Timing = Timing::new();
static HIT: Timing = Timing::new();
static COLD: Timing = Timing::new();
static DIRECT: Timing = Timing::new();

pub(crate) fn line(window: f64) {
    let [(ahead, ahead_us), (worker_hits, worker_us), (hits, hit_us), (cold, cold_us), (direct, direct_us)] =
        [&AHEAD, &WORKER_HIT, &HIT, &COLD, &DIRECT].map(Timing::take);
    if ahead + worker_hits + hits + cold + direct != 0 {
        tracing::info!(
            window, ahead, ahead_us, worker_hits, worker_us, hits, hit_us, cold, cold_us, direct, direct_us,
            "texture event SRVs: worker creations, cached copies, first-use fills and direct writes"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};

    const VIEW: [u32; 10] = [28, 4, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, 0, 0, 2, 0, 0, 0, 0];

    fn description() -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 16,
            Height: 16,
            MipLevels: 2,
            DepthOrArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    #[test]
    fn only_plain_colour_views_are_made_ahead() {
        let d = description();
        assert!(ordinary(&d, &VIEW));
        for (i, value) in [(0, 29), (1, 5), (2, 0), (4, 1), (5, 0), (5, 3), (6, 1), (7, 1)] {
            let mut other = VIEW;
            other[i] = value;
            assert!(!ordinary(&d, &other));
        }
        let mut d = d;
        d.Flags = D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
        assert!(!ordinary(&d, &VIEW));
    }

    #[test]
    fn worker_and_first_use_publish_only_complete_views_and_recycle_only_private_slots() {
        // SAFETY: WARP, one texture with two levels and one destination per thread.
        let (device, texture, heap) = unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().unwrap();
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap();
            let device = device.unwrap();
            let properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let mut texture: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(&properties, D3D12_HEAP_FLAG_NONE, &description(),
                D3D12_RESOURCE_STATE_COMMON, None, &mut texture).unwrap();
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: KIND,
                NumDescriptors: 4,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            }).unwrap();
            (device, texture.unwrap(), heap)
        };
        let pool = Pool::new(&device, 2).unwrap();
        // SAFETY: four slots in heap, kept for the test.
        let base = unsafe { heap.GetCPUDescriptorHandleForHeapStart() }.ptr;
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + i * pool.step };
        let desc = checked(&texture, &VIEW).unwrap();
        let cache = OnceLock::new();
        let first = pool.prepare(&device, &texture, VIEW, &desc, true).unwrap();
        let losing = pool.prepare(&device, &texture, VIEW, &desc, false).unwrap();
        assert_ne!(first.index, losing.index);
        let other = OnceLock::new();
        let write = |cache, words, i| publish(&device, Some(&pool), cache, &texture, words, at(i)).unwrap();
        assert!(std::ptr::eq(write(&other, VIEW, 0), &DIRECT));
        assert!(other.get().is_none());
        assert!(cache.set(first).is_ok());
        let spare = losing.index;
        assert!(cache.set(losing).is_err());
        assert!(std::ptr::eq(write(&other, VIEW, 1), &COLD));
        assert_eq!(other.get().unwrap().index, spare);
        let mut mip = VIEW;
        mip[4] = 1;
        mip[5] = 1;
        std::thread::scope(|scope| {
            for i in 0..4 {
                let write = &write;
                let cache = &cache;
                scope.spawn(move || {
                    for _ in 0..64 {
                        assert!(std::ptr::eq(write(cache, VIEW, i), &WORKER_HIT));
                        assert!(std::ptr::eq(write(cache, mip, i), &DIRECT));
                    }
                });
            }
        });
        assert!(std::ptr::eq(write(&other, VIEW, 0), &HIT));
        drop((cache, other));
        assert_eq!(pool.free.lock().unwrap().len(), 2);
        // SAFETY: status query on the live device.
        unsafe { device.GetDeviceRemovedReason() }.unwrap();
    }
}
