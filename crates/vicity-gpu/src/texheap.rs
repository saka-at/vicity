//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps of up to
//! [`block_for`] bytes in pools of the layer's, by what they may hold and,
//! of five pools (the default; `VICITY_TEX_POOLS=3`: the three before), by
//! size (`d3d12ma/shim.cpp` has why the pools are the layer's, their heaps
//! of a fixed size, and which pool takes what), and a piece taken back when
//! the host destroys the texture placed in it (the piece is the texture's
//! private data). The heaps of the five pools are of 32 MiB under a budget
//! of [`SMALL_BLOCKS_UNDER`] and of 64 MiB from it, those of three of
//! 64 MiB as before (`VICITY_TEX_BLOCK_MB` names another size): a pool's last
//! heap is part full and a pool keeps an empty heap, so on a small card
//! smaller heaps hold less that no texture uses.
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than its
//! pool's heaps has a heap of its own, counted, as has, of five pools, a
//! texture of several samples and one not a target larger than 16 MiB
//! where the heaps are larger than 32 MiB.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn vicity_d3d12ma_info_cache(on: i32);
    fn vicity_d3d12ma_create(
        device: *mut c_void,
        adapter: *mut c_void,
        block: u64,
        count: i32,
        heaps: *mut *mut c_void,
    ) -> HRESULT;
    fn vicity_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn vicity_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn vicity_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
    fn vicity_d3d12ma_pool_detail(heaps: *mut c_void, pool: i32, out: *mut u64);
}

/// The size of the pools' largest heaps from a budget of
/// [`SMALL_BLOCKS_UNDER`] (the allocator's own default size for its heaps),
/// and under it.
const BLOCK: u64 = 64 << 20;
const BLOCK_SMALL: u64 = 32 << 20;

/// The budget under which the pools' heaps are of [`BLOCK_SMALL`]: an 8 GB
/// card's (its system's budget is about 7.5 GB) and a 10 GB card's (about
/// 9), not a 12 GB card's. Not `crate::cardmem`'s line for sharing the
/// alias pool and packing copies, which holds up to 16 GB cards: those keep
/// heaps of 64 MiB. Ported from a fork of this layer (GPL-3.0-or-later; its
/// compact heaps).
const SMALL_BLOCKS_UNDER: u64 = 10 << 30;

/// The size of the largest heaps of `pools` pools: `asked`'s
/// (`VICITY_TEX_BLOCK_MB`, [`asked_block`]) where it names one, else of five
/// by the card's `budget` ([`SMALL_BLOCKS_UNDER`]; 64 MiB where the system
/// reports none), of three 64 MiB, so that `VICITY_TEX_POOLS=3` alone is the
/// layout before.
fn block_for(asked: Option<&str>, budget: Option<u64>, pools: i32) -> u64 {
    let small = pools == 5 && budget.is_some_and(|b| b < SMALL_BLOCKS_UNDER);
    let by_budget = if small { BLOCK_SMALL } else { BLOCK };
    asked.and_then(asked_block).unwrap_or(by_budget)
}

/// The heaps' size `asked` names in MiB, in bytes: a power of two from 8
/// to 256.
fn asked_block(asked: &str) -> Option<u64> {
    let mb = asked.trim().parse::<u64>().ok()?;
    ((8..=256).contains(&mb) && mb.is_power_of_two()).then_some(mb << 20)
}

/// The pools there are: 5, or 3 with `VICITY_TEX_POOLS=3`.
fn pools_for(asked: Option<&str>) -> i32 {
    if asked.map(str::trim) == Some("3") { 3 } else { 5 }
}

/// The allocator and its pools (the shim's `Heaps`), kept for the run,
/// with the size of its largest heaps and the count of its pools.
struct Allocator {
    heaps: *mut c_void,
    block: u64,
    pools: i32,
}
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

static ALLOCATOR: OnceLock<Option<Allocator>> = OnceLock::new();

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    if let Some(made) = ALLOCATOR.get() {
        return made.as_ref();
    }
    // The budget is looked at before the allocator is made, not while: a
    // look asks for the allocator's bytes (`crate::cardmem` `look`). By the
    // first figures, for the run: a pool's heaps keep their size.
    let pools = pools_for(std::env::var("VICITY_TEX_POOLS").ok().as_deref());
    let asked = std::env::var("VICITY_TEX_BLOCK_MB").ok();
    let block = block_for(asked.as_deref(), crate::cardmem::figures().map(|f| f.budget), pools);
    if let Some(a) = asked.as_deref()
        && asked_block(a).is_none()
    {
        tracing::warn!("placed textures: VICITY_TEX_BLOCK_MB={a} is no power of two from 8 to 256: not used");
    }
    ALLOCATOR
        .get_or_init(|| {
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                        .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                    let mut allocator = std::ptr::null_mut();
                    vicity_d3d12ma_info_cache(i32::from(info_cache()));
                    vicity_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block, pools, &mut allocator).ok()?;
                    Ok(Allocator { heaps: allocator, block, pools })
                })()
            };
            match made {
                Ok(allocator) => {
                    tracing::info!(
                        "placed textures: host textures cut from D3D12 Memory Allocator's heaps of up to {} MB in \
                         the layer's {pools} pools{}, a heap made while the card's budget allows",
                        block >> 20,
                        if pools == 5 { " by size" } else { "" }
                    );
                    Some(allocator)
                }
                Err(e) => {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                    None
                }
            }
        })
        .as_ref()
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let _phone = crate::phonetail::hook(crate::phonetail::Site::TexheapTexture);
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    // The largest heap a pool makes: which pool takes the texture is the
    // shim's word.
    let grow = crate::cardmem::may_grow(allocator.block);
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        vicity_d3d12ma_texture(
            allocator.heaps,
            host.device.as_raw(),
            desc,
            state.0,
            grow.into(),
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    if made.is_err() || texture.is_null() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    match how & 3 {
        1 => crate::cardmem::add(crate::cardmem::PAST_TARGET, 1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    crate::made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    Some(unsafe { ID3D12Resource::from_raw(texture) })
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { vicity_d3d12ma_bytes(allocator.heaps, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        vicity_d3d12ma_blocks(allocator.heaps, &mut count, &mut pooled);
        vicity_d3d12ma_bytes(allocator.heaps, &mut all, &mut taken);
    }
    Some([count, pooled, all])
}

/// Of each pool: its heaps' count and bytes, the bytes in pieces taken, the
/// count of free ranges and the largest (a heap wholly free shows as a free
/// range of the pool's heap size). A pass over the heaps: for a
/// diagnostics line, not a frame. Empty before the first texture.
pub(crate) fn pool_details() -> Vec<[u64; 5]> {
    let Some(allocator) = ALLOCATOR.get().and_then(Option::as_ref) else { return Vec::new() };
    (0..allocator.pools)
        .map(|pool| {
            let mut out = [0u64; 5];
            // SAFETY: the allocator is live for the run; `out` holds the five
            // figures the shim writes.
            unsafe { vicity_d3d12ma_pool_detail(allocator.heaps, pool, out.as_mut_ptr()) };
            out
        })
        .collect()
}

/// The size of the pools' largest heaps and the count of the pools;
/// `None` before the first texture.
pub(crate) fn layout() -> Option<(u64, i32)> {
    ALLOCATOR.get()?.as_ref().map(|a| (a.block, a.pools))
}

/// Whether the device's answers for a placed texture's description are
/// kept (`d3d12ma/shim.cpp` `allocation_info`, from larp 1.3.2-rc.4 via
/// VODKA: streamed textures share a few descriptions, and each placing
/// asked the device once or twice); `VICITY_TEXTURE_ALLOC_INFO_CACHE=0`
/// asks each time. Read once, before the allocator is made.
fn info_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "VICITY_TEXTURE_ALLOC_INFO_CACHE", "placed textures' allocation info asked once")
}

#[cfg(test)]
mod tests {
    use super::*;

    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_ALLOCATION_INFO, D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_NONE,
        D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12CreateDevice, ID3D12Device,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
    };

    unsafe extern "C" {
        fn vicity_d3d12ma_pool_block(count: i32, block: u64, pool: i32) -> u64;
        fn vicity_d3d12ma_pool_of(count: i32, block: u64, bytes: u64, target: i32, on_small: i32, samples: i32) -> i32;
        fn vicity_d3d12ma_allocation_info(
            device: *mut c_void,
            desc: *const D3D12_RESOURCE_DESC,
            info: *mut D3D12_RESOURCE_ALLOCATION_INFO,
            hit: *mut i32,
        ) -> u64;
    }

    const KIB: u64 = 1 << 10;
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    fn pool_of(count: i32, block: u64, bytes: u64, target: bool, on_small: bool, samples: i32) -> i32 {
        // SAFETY: a pure function of its arguments.
        unsafe { vicity_d3d12ma_pool_of(count, block, bytes, target.into(), on_small.into(), samples) }
    }

    fn pool_block(count: i32, block: u64, pool: i32) -> u64 {
        // SAFETY: a pure function of its arguments.
        unsafe { vicity_d3d12ma_pool_block(count, block, pool) }
    }

    #[test]
    fn heaps_are_smaller_under_10_gib_and_asked_sizes_are_bounded() {
        assert_eq!(block_for(None, None, 5), 64 * MIB);
        assert_eq!(block_for(None, Some(7_600 * MIB), 5), 32 * MIB);
        assert_eq!(block_for(None, Some(SMALL_BLOCKS_UNDER - 1), 5), 32 * MIB);
        assert_eq!(block_for(None, Some(SMALL_BLOCKS_UNDER), 5), 64 * MIB);
        assert_eq!(block_for(None, Some(15 * GIB), 5), 64 * MIB);
        assert_eq!(block_for(Some(" 8 "), Some(15 * GIB), 5), 8 * MIB);
        assert_eq!(block_for(Some("256"), Some(7 * GIB), 5), 256 * MIB);
        assert_eq!(block_for(Some("64"), Some(7 * GIB), 5), 64 * MIB);
        for bad in ["4", "512", "48", "x", "", "-32"] {
            assert_eq!(block_for(Some(bad), Some(7 * GIB), 5), 32 * MIB, "{bad}");
            assert_eq!(block_for(Some(bad), Some(15 * GIB), 5), 64 * MIB, "{bad}");
        }
        // Three pools are the layout before: heaps of 64 MiB on any card,
        // unless a size is asked.
        assert_eq!(block_for(None, Some(7 * GIB), 3), 64 * MIB);
        assert_eq!(block_for(None, None, 3), 64 * MIB);
        assert_eq!(block_for(Some("32"), Some(7 * GIB), 3), 32 * MIB);
        // The alias pool's line is another: a 12 to 16 GB card shares its
        // alias pool and keeps heaps of 64 MiB.
        const { assert!(SMALL_BLOCKS_UNDER < 12 * GIB) };
    }

    #[test]
    fn five_pools_unless_three_are_asked() {
        assert_eq!(pools_for(None), 5);
        assert_eq!(pools_for(Some("5")), 5);
        assert_eq!(pools_for(Some(" 3")), 3);
        assert_eq!(pools_for(Some("4")), 5);
    }

    #[test]
    fn three_pools_are_the_layout_before() {
        for block in [32 * MIB, 64 * MIB] {
            for pool in 0..3 {
                assert_eq!(pool_block(3, block, pool), block);
            }
            assert_eq!(pool_of(3, block, 64 * KIB, false, false, 1), 0);
            assert_eq!(pool_of(3, block, 8 * KIB, false, true, 1), 2);
            assert_eq!(pool_of(3, block, 20 * MIB, false, false, 1), 0);
            assert_eq!(pool_of(3, block, block, true, false, 1), 1);
            assert_eq!(pool_of(3, block, block, true, false, 4), 1);
            assert_eq!(pool_of(3, block, block + 64 * KIB, true, false, 1), -1);
            assert_eq!(pool_of(3, block, block + 64 * KIB, false, false, 1), -1);
        }
    }

    #[test]
    fn five_pools_by_size() {
        for block in [32 * MIB, 64 * MIB] {
            assert_eq!(pool_of(5, block, 8 * KIB, false, true, 1), 2);
            assert_eq!(pool_of(5, block, 64 * KIB, false, false, 1), 0);
            assert_eq!(pool_of(5, block, MIB, false, false, 1), 0);
            assert_eq!(pool_of(5, block, MIB + 64 * KIB, false, false, 1), 3);
            assert_eq!(pool_of(5, block, 4 * MIB, false, false, 1), 3);
            assert_eq!(pool_of(5, block, 4 * MIB + 64 * KIB, false, false, 1), 4);
            assert_eq!(pool_of(5, block, 16 * MIB, false, false, 1), 4);
            // Targets by their heap only, whatever their size.
            assert_eq!(pool_of(5, block, 64 * KIB, true, false, 1), 1);
            assert_eq!(pool_of(5, block, block, true, false, 1), 1);
            assert_eq!(pool_of(5, block, block + 64 * KIB, true, false, 1), -1);
            // Several samples: a heap of its own.
            assert_eq!(pool_of(5, block, MIB, true, false, 4), -1);
        }
        // A whole BC7 chain of 4096 by 4096 is placed in heaps of 32 MiB,
        // has its own heap with heaps of 64 MiB.
        assert_eq!(pool_of(5, 32 * MIB, 21 * MIB + 352 * KIB, false, false, 1), 4);
        assert_eq!(pool_of(5, 32 * MIB, 32 * MIB, false, false, 1), 4);
        assert_eq!(pool_of(5, 32 * MIB, 32 * MIB + 64 * KIB, false, false, 1), -1);
        assert_eq!(pool_of(5, 64 * MIB, 16 * MIB + 64 * KIB, false, false, 1), -1);
    }

    #[test]
    fn five_pools_heaps_and_every_placed_piece_fits_its_heap() {
        assert_eq!(
            (0..5).map(|p| pool_block(5, 32 * MIB, p)).collect::<Vec<_>>(),
            [16, 32, 8, 16, 32].map(|m| m * MIB)
        );
        assert_eq!(
            (0..5).map(|p| pool_block(5, 64 * MIB, p)).collect::<Vec<_>>(),
            [32, 64, 16, 32, 64].map(|m| m * MIB)
        );
        assert_eq!((0..5).map(|p| pool_block(5, 8 * MIB, p)).collect::<Vec<_>>(), [8 * MIB; 5]);
        for block in [8, 16, 32, 64, 128, 256].map(|m| m * MIB) {
            for count in [3, 5] {
                for bytes in (1..=block / (64 * KIB) + 2).map(|n| n * 64 * KIB) {
                    for (target, on_small) in [(false, false), (true, false), (false, true)] {
                        if on_small && bytes > 128 * KIB {
                            continue;
                        }
                        let pool = pool_of(count, block, bytes, target, on_small, 1);
                        if bytes > block {
                            assert_eq!(pool, -1, "{count} pools, {block} {bytes}");
                        }
                        if pool >= 0 {
                            assert!(pool < count, "{count} pools, {block} {bytes}");
                            assert!(bytes <= pool_block(count, block, pool), "{count} pools, {block} {bytes}");
                        }
                    }
                }
            }
        }
    }

    /// The device's answers kept by description (`VICITY_TEXTURE_ALLOC_INFO_CACHE`, the shim's
    /// `allocation_info`) are the device's, on the software adapter: descriptions that differ in a
    /// field each, small ones at the default alignment and at 4 KiB as `on_4k` asks, each kept once
    /// (no two share a key) and answered as the device does, the first time and again. One the
    /// device refuses is not kept. Eight threads asking the same new descriptions at once keep each
    /// once. Past 16,384 descriptions the cache stays full, a description asked between every insert
    /// stays kept, and one not asked since is given up (and kept again when next asked).
    #[test]
    fn kept_allocation_info_is_the_devices() {
        // SAFETY: plain factory and device creation.
        let device = unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("DXGI factory");
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().expect("software adapter");
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).expect("D3D12 device on WARP");
            device.expect("device")
        };
        let ask = |desc: &D3D12_RESOURCE_DESC| {
            let (mut kept, mut hit) = (D3D12_RESOURCE_ALLOCATION_INFO::default(), 0);
            // SAFETY: the device is live; the description and the answers are ours.
            let count = unsafe { vicity_d3d12ma_allocation_info(device.as_raw(), desc, &mut kept, &mut hit) };
            // SAFETY: a plain query on a live device.
            let devices = unsafe { device.GetResourceAllocationInfo(0, &[*desc]) };
            assert_eq!((kept.SizeInBytes, kept.Alignment), (devices.SizeInBytes, devices.Alignment), "{desc:?}");
            (kept, count, hit != 0)
        };
        // SAFETY: a store to the shim's switch.
        unsafe { vicity_d3d12ma_info_cache(1) };

        let base = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let refused = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_UNKNOWN, ..base };
        let (info, before, hit) = ask(&refused);
        assert_eq!((info.SizeInBytes, hit), (u64::MAX, false));
        let target = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..base };
        let mut descs = vec![
            base,
            D3D12_RESOURCE_DESC { Width: 512, ..base },
            D3D12_RESOURCE_DESC { Height: 512, ..base },
            D3D12_RESOURCE_DESC { DepthOrArraySize: 6, ..base },
            D3D12_RESOURCE_DESC { MipLevels: 9, ..base },
            D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R32G32B32A32_FLOAT, ..base },
            target,
            D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 }, ..target },
            D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, DepthOrArraySize: 4, ..base },
            D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE1D, Height: 1, ..base },
        ];
        for side in [16u32, 32, 64, 128] {
            let small = D3D12_RESOURCE_DESC { Width: u64::from(side), Height: side, ..base };
            descs.push(small);
            descs.push(D3D12_RESOURCE_DESC { Alignment: 4096, ..small });
        }
        let mut kept = before;
        for desc in &descs {
            let (info, count, hit) = ask(desc);
            assert!(!hit, "{desc:?}");
            // A host may refuse 4 KiB; the default alignment it answers.
            assert!(desc.Alignment != 0 || info.SizeInBytes != u64::MAX, "{desc:?}");
            if info.SizeInBytes != u64::MAX {
                kept += 1;
            }
            assert_eq!(count, kept, "{desc:?}");
        }
        for desc in &descs {
            let (info, count, hit) = ask(desc);
            assert_eq!((count, hit), (kept, info.SizeInBytes != u64::MAX), "{desc:?}");
        }
        let (_, count, hit) = ask(&refused);
        assert_eq!((count, hit), (kept, false), "a refusal kept");

        // Eight threads asking the same 64 new descriptions at once (inserts racing): each kept once.
        let fresh: Vec<_> = (0..64u64).map(|i| D3D12_RESOURCE_DESC { Width: 1000 + i, Height: 77, ..base }).collect();
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    start.wait();
                    fresh.iter().for_each(|desc| _ = ask(desc));
                });
            }
        });
        kept += 64;
        for desc in &fresh {
            let (_, count, hit) = ask(desc);
            assert_eq!((count, hit), (kept, true), "{desc:?}");
        }

        // Four times the capacity of new descriptions, a hot one asked after each: the count grows
        // by one or holds (a full set gives up a slot), never past the capacity, and is full at the
        // end; the hot one is kept throughout; the first of them, not asked since, is given up.
        const KEPT: u64 = 16_384;
        let hot = D3D12_RESOURCE_DESC { Width: 2048, Height: 2048, ..base };
        let (_, count, hit) = ask(&hot);
        assert_eq!((count, hit), (kept + 1, false));
        let new = |i: u64| D3D12_RESOURCE_DESC { Width: 1 + i % KEPT, Height: 3 + 2 * (i / KEPT) as u32, ..base };
        let mut last = count;
        for i in 0..4 * KEPT {
            let desc = new(i);
            let (_, count, hit) = ask(&desc);
            assert!(!hit, "{desc:?}");
            assert!(count == last || count == last + 1, "{last} then {count}: {desc:?}");
            assert!(count <= KEPT, "{desc:?}");
            assert!(ask(&hot).2, "the hot description given up after {desc:?}");
            last = count;
        }
        assert_eq!(last, KEPT);
        assert!(!ask(&new(0)).2, "the first, not asked since, still kept");
        let (_, count, hit) = ask(&new(0));
        assert_eq!((count, hit), (KEPT, true));
    }
}
