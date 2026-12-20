//! Textures driven by the title's events: placed views, and texture
//! objects the title fills. Textures the host writes hold what the host
//! wrote (`crate::texture`), but for a lock of the title's that writes one
//! ([`lock_written`]).
//!
//! A texture the title places in memory and views with device method 0x230
//! changes only at an event of the title's: the view's creation
//! (`tex_init_loaded_q`, `tex_create`), its rewrite with another first
//! level, and the release of its memory (a placed chunk's release, the
//! pager's unmap). Here:
//!
//! - At a 0x230 call with a texture view ([`placed`]) the host texture
//!   holding exactly the levels the view shows is described (a registry
//!   entry by start address), or the entry's own is to be filled again for
//!   the same description and first level, and its upload is queued in
//!   event order. After the call the texture is made by the first that
//!   needs it ([`Hosted`]), and the levels' bytes are read from the address
//!   the view names and detiled into upload memory, by the layer's texture
//!   thread or by the drain that reaches the upload first ([`Late`]): the
//!   title keeps the memory a view names as it is until it releases it.
//! - A submission puts the queued copies on the host queue ahead of its
//!   lists (`Host::texture_send`, [`take`]), then makes the slots the events
//!   wrote. A slot that shows the same texture at other levels keeps
//!   showing it until every list that can read the slot is ordered after
//!   the new texture's copy ([`hold`], on every path that makes a slot).
//! - Every host view of such a record ([`lookup`]) is the entry's texture,
//!   found by address and description; no title memory is read for it.
//! - A release takes the entries starting in the range out, and the slots
//!   showing their textures are made null at the next drain. Releases: a
//!   placed chunk's, the pager's unmap, and a mip handle's release.
//!
//! A view of memory where a texture object lies (one the title created at
//! that address, or one the host writes) is not the registry's ([`takes`]):
//! its texture is the one `crate::resource::texture_at` makes for it, filled
//! at that object's events (below), or brought from the texture the host
//! writes there (`crate::texture::alias`).
//!
//! Streamed mip levels are held under handles (`crate::mips`), not in title
//! memory. A handle's shown texture is an entry of the registry keyed by
//! the handle (no address is a handle): [`lookup`], [`hold`] and [`linger`]
//! serve its views as any entry's; a texture given to a handle
//! before any drain sent its copies waits behind the entry until one does
//! ([`handle_shows`]). Its uploads and card copies
//! are `crate::mips`' own; no title memory is read for it. One host texture
//! may be the entry of several handles at once, or leave the registry and
//! come back under another handle (`crate::mips`, the kept textures): its
//! drain state (`ready`, `sent`) is the texture's and stays true, as nothing
//! writes it once a handle has shown it; `left` is the registry's, true
//! when the last entry holding it has left.
//!
//! Texture objects the title fills (resource objects: created at an
//! address, committed or in a heap, with no target, depth or unordered
//! flag) take their contents from the title's events too
//! (`crate::resource` `evented`), and so do the textures made for views
//! the title places at the memory of its own object there. A host copy of
//! such a texture is filled whole from its memory when it is made
//! ([`object_made`]: at its first use; when it has both a statement and a
//! slot of the view heap waiting for it, whichever comes second, [`feed`]
//! and `crate::descriptor` `WAITING`; the memory holds what the texture's
//! last event left, the initial data its creation tiled in for the first),
//! and again at each event:
//! the last Unmap of the Maps open on it after a lock that may have
//! written ([`object_unmapped`], the lock's mode left by the detour on
//! `tex_unlock`), and the video write-back. Video planes are texture
//! objects the decoder writes through pointers it keeps, with no lock: at
//! the player's write-back of a decoded set ([`video_written`], a detour on
//! `tex_bink_writeback_frame_planes`) each present plane is read whole at
//! its window-B address. Every such upload goes into the host copies of
//! the textures the title fills at the address (the title's own object and
//! the textures placed views of its memory show), ahead of the next
//! submission's lists (`Host::object_send`,
//! [`take_objects`]); from it a host copy is fed ([`serves`]). Until its
//! first event a host copy holds zeros.
//!
//! A texture whose contents are the host's (a target or unordered access
//! flag, or written by a host copy or resolve) is not filled from title
//! memory, with one exception: the title's lock that writes it. The last
//! Unmap of a lock whose mode may write (as `tex_unlock` states it) says the
//! texture's memory holds its contents then, whoever wrote it before; the
//! memory goes up whole into the texture's own host copy as for a texture
//! the title fills, and a host copy made after it is filled from it
//! ([`lock_written`]). The texture stays the host's otherwise.
//!
//! The registry's host textures are made in the copy state and leave each
//! drain in their resting state ([`Hosted::rest`]: shader read; for a
//! loaded handle's, shader read and copy source). No barrier of the title's
//! is passed to them and no list moves them, but for a loaded handle's
//! texture under a resource object of the title's (`crate::resource`
//! `at_handle`): a list moves that one for a use its resting state does
//! not hold, and back before it closes (`HostList::own_use`).
//!
//! The queue's lock protects the queue: upload memory is made with no lock
//! held and installed under the lock afterwards, what was decided before
//! decided again there ([`upload_then`]). By default one thread makes the
//! arena the others short of room wait for, and the next is made ahead on
//! a thread of its own ([`make_ahead`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;

const BUFFER: u32 = 1;
/// The most upload bytes that wait for a submission; past it an event's
/// bytes are read and detiled at the drain instead.
const BOUND: u64 = 256 << 20;
/// Upload memory is cut from buffers of this size; a request over
/// [`OWN_UPLOAD`] gets a buffer of its own.
const ARENA: u64 = 32 << 20;
const OWN_UPLOAD: u64 = 8 << 20;
/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;
/// The host's shader-read state for textures.
const SHADER_READ: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0);

/// The address a placed view's description names (words 10 and 11).
fn address(desc: &[u32; 16]) -> u64 {
    u64::from(desc[10]) | u64::from(desc[11]) << 32
}

/// Whether `view` is the registry's: a shader view of a texture placed in
/// memory where no texture object lies, or of a mip handle
/// (`crate::mips`).
pub(crate) fn takes(view: &View) -> bool {
    matches!(view, View::Placed(false, r, d) if r[0] != BUFFER
        && (crate::mips::is_handle(address(d)) || crate::resource::object_at(address(d)).is_none()))
}

/// How the levels of a texture of one description, from one first level,
/// go from title memory to the host.
pub(crate) struct Shape {
    /// The console layout of the full description, plane 0.
    layout: vicity_formats::texture::Layout,
    /// The title level that is the host texture's level 0.
    base: u32,
    /// The first title level uploaded: the view's first level, or 0 where
    /// the layout does not put the levels from it at the start.
    held: u32,
    /// The host texture's levels.
    levels: u32,
    /// The bytes from the address that hold the uploaded levels: what the
    /// detiling is handed (the whole layout where the levels are one run
    /// per slice).
    size: usize,
    /// The pieces of those bytes read from title memory, (offset, length):
    /// one run from 0. The rest of the `size` bytes is not read.
    runs: Vec<(u64, u64)>,
    /// The bytes of the levels shown: the entry's range.
    len: u64,
    /// The host texture's description (the title's from `base` on).
    desc: [u32; 14],
    footprints: OnceLock<Option<Footprints>>,
}

/// The uploaded subresources as the host lays them out for a copy (offsets
/// from the upload memory's start), and their bytes.
struct Footprints {
    parts: Vec<crate::texture::Part>,
    subresources: Vec<u32>,
    total: u64,
}

impl Shape {
    /// The console layout of the full description.
    pub(crate) fn layout(&self) -> &vicity_formats::texture::Layout {
        &self.layout
    }

    /// The title level that is the host texture's level 0, and the first
    /// title level it holds.
    pub(crate) fn levels(&self) -> (u32, u32) {
        (self.base, self.held)
    }

    /// The footprints, worked out from the description of its host
    /// textures (`host`, [`Hosted`]'s).
    fn footprints(&self, host: &D3D12_RESOURCE_DESC) -> Option<&Footprints> {
        self.footprints.get_or_init(|| footprints(host, self.held - self.base, self.base)).as_ref()
    }

    /// Whether the levels it shows, at `start`, meet `[from, to)`.
    fn meets(&self, start: u64, from: u64, to: u64) -> bool {
        if self.runs.len() > 1 {
            self.runs.iter().any(|&(at, len)| start + at < to && start + at + len > from)
        } else {
            start < to && start + self.len.max(1) > from
        }
    }
}

/// The footprints of the subresources from `first` on of a texture with
/// the host description `d`, for title levels from `base` on: of one slice
/// (or a 3D texture) every subresource from `first`; of several slices the
/// levels from `first` of each slice.
fn footprints(d: &D3D12_RESOURCE_DESC, first: u32, base: u32) -> Option<Footprints> {
    let host = crate::host::host()?;
    let mips = u32::from(d.MipLevels).max(1);
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let subresources = mips * slices;
    // The ranges of subresources copied, each (first, count).
    let ranges: Vec<(u32, u32)> = if first == 0 || slices == 1 {
        let first = first.min(subresources - 1);
        vec![(first, subresources - first)]
    } else {
        let first = first.min(mips - 1);
        (0..slices).map(|s| (s * mips + first, mips - first)).collect()
    };
    let mut parts = Vec::with_capacity(subresources as usize);
    let mut subs = Vec::with_capacity(subresources as usize);
    let mut total = 0u64;
    for (start, count) in ranges {
        // (A next range starts on the placement alignment; the first at 0.)
        total = total.next_multiple_of(PLACEMENT);
        let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
        let mut rows = vec![0u32; count as usize];
        let mut bytes = 0;
        // SAFETY: outputs for `count` subresources.
        unsafe {
            host.device.GetCopyableFootprints(
                d,
                start,
                count,
                0,
                Some(footprints.as_mut_ptr()),
                Some(rows.as_mut_ptr()),
                None,
                Some(&mut bytes),
            );
        }
        for (i, (mut footprint, rows)) in footprints.into_iter().zip(rows).enumerate() {
            footprint.Offset += total;
            let sub = start + i as u32;
            let (mip, slice) = if three_d { (sub, 0) } else { (sub % mips, sub / mips) };
            parts.push(crate::texture::Part { mip: base + mip, slice, footprint, rows });
            subs.push(sub);
        }
        total += bytes;
    }
    Some(Footprints { parts, subresources: subs, total })
}

/// The pieces of a texture's memory laid out as `layout` that hold its
/// levels from `first` on, (offset, length), smallest level first in each
/// slice: one run from 0 for one slice (`Layout::bytes_from`), one run per
/// slice for several (slice s at s times the slice's size, its levels from
/// `first` a prefix of it: `tex_mip_commit_levels_q` 0x1443C4850 reads and
/// maps them so per slice). `None` where the layout's slices are not the
/// title's (3D, thick blocks, several samples) and `first` is not 0.
fn runs(layout: &vicity_formats::texture::Layout, first: u32) -> Option<Vec<(u64, u64)>> {
    let d = &layout.desc;
    if first == 0 || first >= d.mips {
        return Some(vec![(0, layout.size)]);
    }
    if layout.slices == 1 {
        return Some(vec![(0, layout.bytes_from(first))]);
    }
    if layout.thick || d.dimension == vicity_formats::texture::Dimension::Tex3d || d.samples != 1 {
        return None;
    }
    let end = layout.mips[first as usize..]
        .iter()
        .map(|m| match m.tail {
            Some(_) => layout.alignment,
            None => m.offset + u64::from(m.pitch) * u64::from(m.rows) * u64::from(d.element_bytes),
        })
        .max()
        .unwrap_or(layout.slice_size)
        .min(layout.slice_size);
    Some((0..u64::from(layout.slices)).map(|s| (s * layout.slice_size, end)).collect())
}

/// The textures the title placed in `[base, base + len)`, for the line of
/// the allocator whose arena that is (the textures of resources' chunks:
/// a mip texture is at a handle, not an address): how many, the bytes their
/// levels take there, and the bytes of the 4 KiB pages that lie wholly
/// inside them, textures that touch taken as one run.
pub(crate) fn placed_in(base: u64, len: u64) -> (u64, u64, u64) {
    fn pages((start, end): (u64, u64)) -> u64 {
        (end & !0xFFF).saturating_sub((start + 0xFFF) & !0xFFF)
    }
    with_registry(|r| {
        let (mut textures, mut bytes, mut whole) = (0u64, 0u64, 0u64);
        let mut run: Option<(u64, u64)> = None;
        for (&at, e) in r.entries.range(base..base.saturating_add(len)) {
            let end = at + e.shape.size as u64;
            textures += 1;
            bytes += e.shape.size as u64;
            run = match run {
                Some((start, reached)) if at <= reached => Some((start, reached.max(end))),
                Some(closed) => {
                    whole += pages(closed);
                    Some((at, end))
                }
                None => Some((at, end)),
            };
        }
        whole += run.map_or(0, pages);
        (textures, bytes, whole)
    })
}

/// The shape of a mip handle's texture of description `key` that holds the
/// levels from `first` on (`crate::mips`).
pub(crate) fn handle_shape(key: &[u32; 14], first: u32) -> Option<Arc<Shape>> {
    shape(key, first, true)
}

/// Several textures' runs at one address as one list: sorted, joined where
/// they meet.
fn union(mut all: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    all.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(all.len());
    for (at, len) in all {
        match out.last_mut() {
            Some((a, l)) if *a + *l >= at => *l = (*l).max(at + len - *a),
            _ => out.push((at, len)),
        }
    }
    out
}

/// The hash of the runs of `bytes`: of all of them as one when they are a
/// single run from 0.
fn hash_runs(bytes: &[u8], runs: &[(u64, u64)]) -> blake3::Hash {
    if let [(0, len)] = runs {
        return blake3::hash(&bytes[..*len as usize]);
    }
    let mut h = blake3::Hasher::new();
    for &(at, len) in runs {
        h.update(&bytes[at as usize..(at + len) as usize]);
    }
    h.finalize()
}

/// Whether the host takes block-compressed textures whose top level is no
/// multiple of the block.
fn unaligned_blocks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let Some(host) = crate::host::host() else { return false };
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS8::default();
        // SAFETY: a plain query into a struct of its size.
        let asked = unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS8, (&raw mut o).cast(), size_of_val(&o) as u32)
        };
        let on = asked.is_ok() && o.UnalignedBlockTexturesSupported.as_bool();
        tracing::debug!(
            unaligned_blocks = on,
            "texture events: block-compressed host textures that start at a level smaller than the block{}",
            if on { " are made with that level on top" } else { " keep the title's top level" }
        );
        on
    })
}

/// Shapes by description key, first level shown and whether the texture is
/// a mip handle's (`crate::mips`); `None`: the layout library does not know
/// the description.
static SHAPES: Mutex<BTreeMap<([u32; 14], u32, bool), Option<Arc<Shape>>>> = Mutex::new(BTreeMap::new());

fn shape(key: &[u32; 14], first: u32, handle: bool) -> Option<Arc<Shape>> {
    if let Some(s) = SHAPES.lock().unwrap_or_else(|e| e.into_inner()).get(&(*key, first, handle)) {
        return s.clone();
    }
    let made = make_shape(key, first, handle).map(Arc::new);
    SHAPES.lock().unwrap_or_else(|e| e.into_inner()).insert((*key, first, handle), made.clone());
    made
}

/// The shape of a texture of description `key` whose view shows the levels
/// from `first` on. A placed texture holds them where the layout puts them
/// at the start of its memory (else all levels); a mip handle's texture
/// (`handle`) holds them always, of every slice: its levels come from the
/// handle's reads and card copies, not from title memory.
fn make_shape(key: &[u32; 14], first: u32, handle: bool) -> Option<Shape> {
    let layout = crate::resource::placed_layout(key)?;
    let mips = layout.desc.mips;
    if layout.desc.swizzle.xor() || mips == 0 {
        return None;
    }
    let shown = first > 0 && first < mips;
    let held = if shown && (layout.bytes_from(first) < layout.size || handle) { first } else { 0 };
    let block = layout.desc.block.max(1);
    let top = |n: u32| (n >> held).max(1);
    let unaligned = block > 1 && (top(layout.desc.width) % block != 0 || top(layout.desc.height) % block != 0);
    let base = if held > 0 && unaligned && !unaligned_blocks() { 0 } else { held };
    let size = layout.bytes_from(held);
    let (size, runs) = (size as usize, vec![(0, size)]);
    let len = crate::resource::placed_bytes_from(key, first).unwrap_or(size as u64);
    Some(Shape {
        base,
        held,
        levels: mips - base,
        size,
        runs,
        len,
        desc: crate::resource::placed_desc_from(key, base, mips),
        footprints: OnceLock::new(),
        layout,
    })
}

/// How an event found the registry: no entry at its address, the same
/// description with another first level, another description, the same
/// description and first level.
const NEW: usize = 0;
const LEVELS: usize = 1;
const OTHER: usize = 2;
const AGAIN: usize = 3;
/// The kind of a host texture made for a mip handle (`crate::mips`), in
/// [`Hosted`]'s counts (no event's kind is [`AGAIN`]).
const MIP_HANDLE: usize = 3;

/// A host texture of the registry.
///
/// The event that makes it only describes it. The texture itself is made
/// by the first that needs it ([`Hosted::texture`]): the texture thread,
/// handed the event's upload at once, before it reads the bytes; or, if
/// they come first, the drain that sends the upload or a bind or copy that
/// makes a slot showing it. Nothing of the title's call needs it: the call
/// writes a record, and the levels' footprints follow from the
/// description. Placing a texture in a heap in the title's call took 3.5
/// ms of a 20 ms stretch of the title's serial thread where many views
/// were written (a kernel trace).
pub(crate) struct Hosted {
    /// The host's description of it.
    desc: D3D12_RESOURCE_DESC,
    /// The title's description it is made from ([`Shape`]'s).
    title: [u32; 14],
    /// The texture and its bytes on the card, once made; `None` inside:
    /// the host had no memory for it.
    made: OnceLock<Option<(ID3D12Resource, u64)>>,
    /// The kind of event that made it (not [`AGAIN`]), or [`MIP_HANDLE`].
    kind: usize,
    /// It has had a drain: it is in the shader-read state.
    ready: AtomicBool,
    /// The submission whose lists its first drain's copy went ahead of (0:
    /// not drained yet): a list of a submission before it may run before
    /// the copy ([`hold`]).
    sent: AtomicU64,
    /// Copies into it queued and not drained yet.
    queued: std::sync::atomic::AtomicU32,
    /// Its entry left the registry (released, or replaced by a later event
    /// at its address): a slot held for it is decided again ([`due`]). A
    /// mip handle's texture may be the entry of several handles at once, and
    /// leave and enter again (`crate::mips`, the kept textures): it has left
    /// when the last entry that held it has ([`Hosted::enter`],
    /// [`Hosted::leave`], under the registry's lock).
    left: AtomicBool,
    /// The registry's entries that hold it.
    entries: std::sync::atomic::AtomicU32,
    /// The state each drain leaves it in, where every slot showing it reads
    /// it: the shader-read state ([`SHADER_READ`]); with a copy source too
    /// for a loaded handle's texture ([`Hosted::for_loaded`]).
    rest: D3D12_RESOURCE_STATES,
    /// The first title level from which every level's bytes were there at
    /// its last read that went into a copy (`NEVER_READ`,
    /// `NONE_THERE`): its views start there (`VICITY_FILLED_LEVELS`,
    /// [`find`]); for `crate::texlevels` too.
    present: std::sync::atomic::AtomicU32,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Hosted {}
// SAFETY: as above.
unsafe impl Sync for Hosted {}

/// Host textures of the registry alive, and their bytes; made and retired
/// by event kind (and those of mip handles), since the start.
static ALIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The same by what a texture takes of its heap: up to each of
/// [`SIZES`], then more; the count and the bytes.
static ALIVE_BY: [[AtomicU64; 2]; SIZES.len() + 1] = [const { [AtomicU64::new(0), AtomicU64::new(0)] }; SIZES.len() + 1];
/// The bounds of [`ALIVE_BY`]'s classes, in bytes. A texture placed at the
/// default alignment takes 64 KiB at least (`crate::texheap`).
const SIZES: [u64; 7] = [16 << 10, 32 << 10, 64 << 10, 128 << 10, 256 << 10, 1 << 20, 4 << 20];

/// The class of [`ALIVE_BY`] a texture of `bytes` is in.
fn size_class(bytes: u64) -> usize {
    SIZES.iter().position(|&most| bytes <= most).unwrap_or(SIZES.len())
}
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static RETIRED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Host textures of the registry made, by who needed them first
/// ([`Maker`]), and those the host had no memory for; those made with
/// another description than the one their footprints were worked out from
/// (must be 0).
static MADE_BY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static NOT_MADE: AtomicU64 = AtomicU64::new(0);
static MADE_UNLIKE: AtomicU64 = AtomicU64::new(0);

/// Who needed a registry texture first and so made it.
#[derive(Clone, Copy)]
pub(crate) enum Maker {
    /// The texture thread, before it reads the levels' bytes.
    Thread = 0,
    /// A drain: its upload, or the read the texture thread had not
    /// reached.
    Drain = 1,
    /// A bind or a copy that makes a slot showing it.
    Slot = 2,
}

impl Hosted {
    /// For the levels of `shape`: described, not made yet. `None`: the
    /// description is no texture's.
    fn make(shape: &Shape, kind: usize) -> Option<Hosted> {
        crate::host::host()?;
        let desc = crate::resource::placed_host_desc(&shape.desc)?;
        Some(Hosted {
            desc,
            title: shape.desc,
            made: OnceLock::new(),
            kind,
            ready: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            queued: Default::default(),
            left: AtomicBool::new(false),
            entries: Default::default(),
            rest: SHADER_READ,
            present: std::sync::atomic::AtomicU32::new(NEVER_READ),
        })
    }

    /// For tests with no host: as [`Hosted::for_handle`], never made.
    #[cfg(test)]
    pub(crate) fn for_test(shape: &Shape) -> Arc<Hosted> {
        Arc::new(Hosted {
            desc: crate::resource::placed_host_desc(&shape.desc).expect("a texture's description"),
            title: shape.desc,
            made: OnceLock::new(),
            kind: MIP_HANDLE,
            ready: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            queued: Default::default(),
            left: AtomicBool::new(false),
            entries: Default::default(),
            rest: SHADER_READ,
            present: std::sync::atomic::AtomicU32::new(NEVER_READ),
        })
    }

    /// For the levels of a mip handle's `shape` (`crate::mips`): described,
    /// not made yet. `None`: the description is no texture's.
    pub(crate) fn for_handle(shape: &Shape) -> Option<Arc<Hosted>> {
        Hosted::make(shape, MIP_HANDLE).map(Arc::new)
    }

    /// For a loaded handle's texture of `shape` (`crate::mips`): as
    /// [`Hosted::for_handle`], resting in the shader-read and copy-source
    /// states together, which a view and a copy out of it both read with
    /// no move (`crate::mips::level_image`).
    pub(crate) fn for_loaded(shape: &Shape) -> Option<Arc<Hosted>> {
        let mut hosted = Hosted::make(shape, MIP_HANDLE)?;
        hosted.rest = D3D12_RESOURCE_STATES(SHADER_READ.0 | D3D12_RESOURCE_STATE_COPY_SOURCE.0);
        Some(Arc::new(hosted))
    }

    /// The state each drain leaves it in ([`Hosted::rest`]).
    pub(crate) fn rest(&self) -> D3D12_RESOURCE_STATES {
        self.rest
    }

    /// The host's description of it.
    pub(crate) fn desc(&self) -> &D3D12_RESOURCE_DESC {
        &self.desc
    }

    /// A drain moved it to the shader-read state, ahead of a submission
    /// that is not yet the one readers may rely on ([`Hosted::set_sent`]
    /// is told that one): a mip handle's texture between its first upload
    /// and the completion of its level set.
    pub(crate) fn drained(&self) {
        self.ready.store(true, Relaxed);
    }

    /// A read of `shape`'s levels at `address` for a copy into it found
    /// `missing` bytes of them not there: the first level from which all
    /// were there is noted ([`complete_from`]). Returns the level noted
    /// before.
    fn read_for_copy(&self, address: u64, shape: &Shape, missing: u64) -> u32 {
        let present = if missing == 0 { shape.held } else { complete_from(address, shape) };
        self.present.swap(present, Relaxed)
    }

    /// The texture, made now if none needed it before (`by`: who asks; one
    /// that asks while another makes it waits for that one's). `None`:
    /// the host had no memory for it, and has none at any later ask.
    pub(crate) fn texture(&self, by: Maker) -> Option<&ID3D12Resource> {
        self.made
            .get_or_init(|| {
                let _zone = vicity_tracy::zone!("texture events: a host texture for the placement");
                let host = crate::host::host()?;
                let Some(texture) = crate::resource::placed_host_texture(&self.title) else {
                    NOT_MADE.fetch_add(1, Relaxed);
                    return None;
                };
                // SAFETY: plain queries on a live resource and device.
                let (made, bytes) = unsafe {
                    let made = texture.GetDesc();
                    (made, host.device.GetResourceAllocationInfo(0, &[made]).SizeInBytes)
                };
                // What the footprints go by ([`footprints`]).
                let d = &self.desc;
                let unlike = (made.Dimension, made.Width, made.Height, made.DepthOrArraySize, made.MipLevels)
                    != (d.Dimension, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels)
                    || (made.Format, made.SampleDesc.Count) != (d.Format, d.SampleDesc.Count);
                if unlike && MADE_UNLIKE.fetch_add(1, Relaxed) == 0 {
                    tracing::error!(
                        ?made,
                        described = ?d,
                        "texture events: a host texture was made with another description than the one its levels' \
                         footprints were worked out from (said once; counted)"
                    );
                }
                ALIVE[0].fetch_add(1, Relaxed);
                ALIVE[1].fetch_add(bytes, Relaxed);
                let sized = &ALIVE_BY[size_class(bytes)];
                sized[0].fetch_add(1, Relaxed);
                sized[1].fetch_add(bytes, Relaxed);
                MADE[self.kind].fetch_add(1, Relaxed);
                MADE_BY[by as usize].fetch_add(1, Relaxed);
                Some((texture, bytes))
            })
            .as_ref()
            .map(|(texture, _)| texture)
    }

    /// The texture if it was made.
    pub(crate) fn made(&self) -> Option<&ID3D12Resource> {
        self.made.get()?.as_ref().map(|(texture, _)| texture)
    }

    /// Its bytes on the card, if it was made.
    pub(crate) fn bytes(&self) -> Option<u64> {
        self.made.get()?.as_ref().map(|(_, bytes)| *bytes)
    }

    /// Diagnostics, `VICITY_MIP_FAULT` (`crate::mips`): the host refuses it,
    /// as when it has no memory for it, if it is not made yet.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn refuse(&self) {
        if self.made.set(None).is_ok() {
            NOT_MADE.fetch_add(1, Relaxed);
        }
    }

    /// The host had no memory for it (it never will).
    pub(crate) fn unmade(&self) -> bool {
        matches!(self.made.get(), Some(None))
    }

    /// An entry of the registry holds it from now on.
    fn enter(&self) {
        self.entries.fetch_add(1, Relaxed);
        self.left.store(false, Relaxed);
    }

    /// An entry that held it left the registry: it has left with the last.
    fn leave(&self) {
        if self.entries.fetch_sub(1, Relaxed) <= 1 {
            self.entries.store(0, Relaxed);
            self.left.store(true, Relaxed);
        }
    }

    /// Whether it has had a drain (it is in the shader-read state).
    pub(crate) fn ready(&self) -> bool {
        self.ready.load(Relaxed)
    }

    /// Whether a drain sent it: took the ops of its exchange, after every
    /// upload of its change ([`Hosted::set_sent`]). Not [`Hosted::ready`],
    /// which a drain that sent some of its pieces sets too
    /// ([`Hosted::drained`]; review r5 of #83b, H1).
    fn is_sent(&self) -> bool {
        self.sent.load(Relaxed) != 0
    }

    /// Its drain is recorded: its copy went ahead of submission `number`'s
    /// lists (the first such number is kept).
    pub(crate) fn set_sent(&self, number: u64) {
        let _ = self.sent.compare_exchange(0, number, Relaxed, Relaxed);
        self.ready.store(true, Relaxed);
    }

    /// Whether every list that runs after a write of a slot now is ordered
    /// after its first copy: the copy is on the queue, and every submission
    /// sent before it has finished (the host's one queue runs them in
    /// order).
    fn copied_before_any_reader(&self) -> bool {
        let sent = self.sent.load(Relaxed);
        sent != 0 && crate::host::finished() + 1 >= sent
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        // (One that left before any needed it was never made.)
        let Some(Some((texture, bytes))) = self.made.take() else { return };
        ALIVE[0].fetch_sub(1, Relaxed);
        ALIVE[1].fetch_sub(bytes, Relaxed);
        let by = &ALIVE_BY[size_class(bytes)];
        by[0].fetch_sub(1, Relaxed);
        by[1].fetch_sub(bytes, Relaxed);
        RETIRED[self.kind].fetch_add(1, Relaxed);
        // A running submission may still read it.
        crate::host::retire(texture);
    }
}

/// Events numbered in their order: an entry carries its last event's
/// number, so a doubt about an entry is settled by a later event at its
/// address (a new number there), whatever texture that event made.
static SERIAL: AtomicU64 = AtomicU64::new(1);

/// A texture the title placed, by its start address.
struct Entry {
    key: [u32; 14],
    /// The first level its last event showed.
    first: u32,
    /// Its last event's number ([`SERIAL`]) and kind ([`NEW`] and the others).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    serial: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    kind: usize,
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    /// For the check: the hash of the bytes read for its last upload, and
    /// the frame of its last event.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    hash: Option<blake3::Hash>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    /// With the check: the title's return chain of its last event.
    #[cfg(feature = "diagnostics")]
    chain: [u64; crate::writers::DEPTH],
}

#[derive(Default)]
struct Registry {
    entries: BTreeMap<u64, Entry>,
    /// Title slots whose host slot shows a texture of the registry: by
    /// handle the view it was made from, and by address the handles and
    /// textures.
    by_handle: BTreeMap<u64, Shown>,
    /// Title slots whose record a texture event wrote (device 0x230 through
    /// [`placed`]: the title's own view slot of the texture), with that
    /// record's key (`descriptor::record_key`). A record copied into a slot
    /// is not the slot's own ([`hold`]).
    written: BTreeMap<u64, u64>,
    by_address: BTreeMap<u64, Vec<(u64, Arc<Hosted>)>>,
    /// Title slots whose host slot still shows a texture whose memory the
    /// title released ([`release`]): the view it was made from and the
    /// texture, until the slot is made again or made null ([`linger`]). The
    /// console's slot names the released memory until the title writes it.
    lingering: BTreeMap<u64, (Shown, Arc<Hosted>)>,
    /// By mip handle, in the order exchanged: the entries that wait behind
    /// the handle's entry until a drain has sent their texture's copies
    /// ([`handle_shows`], [`handle_sent`]).
    waiting: BTreeMap<u64, Vec<Entry>>,
    /// Title slots made null from a view of a mip handle that had no
    /// texture yet ([`Miss::Creation`]; none exchanged: one waiting for its
    /// drain holds the slot, [`hold`]), by the handle, and the handle by
    /// slot: the drain that sends the handle's texture makes them again
    /// ([`slots_showing`]), so a slot no list binds again does not stay
    /// null (#83b). A slot leaves at every write of its record the
    /// registry hears of: a making from another record ([`Registry::show`],
    /// [`not_shown`]), a buffer view or no view written over it
    /// ([`not_held`]), its free ([`slot_freed`]); and at its handle's
    /// release. A slot noted is the handle's until then: the drain never
    /// makes a slot whose record names something else (a live buffer view
    /// made null at a drain, review r2 N1). Counted by slot in [`NOTED`].
    unborn: BTreeMap<u64, BTreeSet<u64>>,
    unborn_of: BTreeMap<u64, u64>,
    /// Where the check goes on.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    cursor: u64,
}

impl Registry {
    /// The title slot at `handle` is made from `view` of the texture
    /// `found` has, or (none) shows no texture of the registry.
    fn show(&mut self, handle: u64, view: &View, found: &Found) {
        self.forget_slot(handle);
        self.unborn_forget(handle);
        let (Ok((hosted, _)), View::Placed(_, resource, desc)) = (&found.texture, view) else { return };
        let at = address(desc);
        let mut words = [0; 10];
        words.copy_from_slice(&desc[..10]);
        self.by_handle.insert(handle, Shown { address: at, key: crate::resource::placed_desc_key(resource), view: words });
        self.by_address.entry(at).or_default().push((handle, hosted.clone()));
    }

    /// The title slot at `handle` was made null from a view of mip handle
    /// `address` with no texture yet ([`Registry::unborn`]).
    fn unborn_note(&mut self, address: u64, handle: u64) {
        self.unborn_forget(handle);
        self.unborn.entry(address).or_default().insert(handle);
        self.unborn_of.insert(handle, address);
        noted(handle).fetch_add(1, Relaxed);
    }

    fn unborn_forget(&mut self, handle: u64) {
        if self.unborn_of.is_empty() {
            return;
        }
        if let Some(at) = self.unborn_of_remove(handle)
            && let Some(slots) = self.unborn.get_mut(&at)
        {
            slots.remove(&handle);
            if slots.is_empty() {
                self.unborn.remove(&at);
            }
        }
    }

    /// The slot `handle` out of `unborn_of`, and of [`NOTED`] (under the
    /// registry's lock, as every change of the notes).
    fn unborn_of_remove(&mut self, handle: u64) -> Option<u64> {
        let at = self.unborn_of.remove(&handle)?;
        noted(handle).fetch_sub(1, Relaxed);
        Some(at)
    }

    fn forget_slot(&mut self, handle: u64) {
        self.lingering.remove(&handle);
        let Some(Shown { address: at, .. }) = self.by_handle.remove(&handle) else { return };
        if let Some(slots) = self.by_address.get_mut(&at) {
            slots.retain(|(h, _)| *h != handle);
            if slots.is_empty() {
                self.by_address.remove(&at);
            }
        }
    }

    /// No entry at `address` after an event that makes none; the event is
    /// the address's last view write. The staged views' entries of the
    /// views written there before it end (`crate::descriptor::stage::left`).
    fn unplace(&mut self, address: u64) {
        self.remove_entry(address);
        crate::descriptor::stage::left(address, address + 1);
    }

    /// The entry at `address` leaves the registry, and those waiting
    /// behind it (a mip handle's, [`handle_shows`]).
    fn remove_entry(&mut self, address: u64) {
        if let Some(e) = self.entries.remove(&address) {
            e.hosted.leave();
        }
        if !self.waiting.is_empty()
            && let Some(waiting) = self.waiting.remove(&address)
        {
            for e in waiting {
                e.hosted.leave();
            }
        }
    }

    /// The starts of the entries whose range meets `[start, end)`.
    fn meeting(&self, start: u64, end: u64) -> Vec<u64> {
        let before = self.entries.range(..start).next_back().filter(|(a, e)| e.shape.meets(**a, start, end)).map(|(a, _)| *a);
        before.into_iter().chain(self.entries.range(start..end).map(|(a, _)| *a)).collect()
    }
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

/// The slots noted in [`Registry::unborn`], by a hash of the slot: where
/// a slot's count is 0 no slot of its hash is noted, and [`not_held`] takes
/// no lock for it (review r3 of #83b, R1: a buffer view written over a
/// slot, on the draw path, as on main). Changed under the registry's lock
/// only; a note and a [`not_held`] of the same slot are both made under the
/// lock over its heap's made keys (`crate::descriptor::host` `make_from`).
static NOTED: [AtomicU32; 1024] = [const { AtomicU32::new(0) }; 1024];

fn noted(handle: u64) -> &'static AtomicU32 {
    &NOTED[(handle.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 54) as usize]
}

fn with_registry<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    let mut g = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Registry::default))
}

/// An upload waiting for a drain.
struct Pending {
    late: Arc<Late>,
    /// The frame its event came in.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
}

/// A queued upload's bytes. The title leaves the memory a view names as it
/// is from the view's write to the memory's release (on the console the GPU
/// reads it there at every draw), so the bytes need not be read inside the
/// title's call: the texture thread reads and detiles them ([`read_late`]),
/// or the drain that reaches the upload first. A release of the memory
/// marks the upload ([`release`], before the memory goes): a read that ends
/// after the mark is thrown away, and none starts.
struct Late {
    hosted: Arc<Hosted>,
    shape: Arc<Shape>,
    address: u64,
    state: Mutex<Bytes>,
    /// Told when a read ends or the upload is dropped (a drain waits for a
    /// read the texture thread is in).
    settled: std::sync::Condvar,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Late {}
// SAFETY: as above.
unsafe impl Sync for Late {}

enum Bytes {
    /// Not read yet.
    Waiting,
    /// One thread is reading them.
    Reading,
    /// In upload memory (the buffer and the offset in it; none: they could
    /// not be detiled, no copy), with the bytes counted against [`BOUND`].
    Read(Option<(ID3D12Resource, u64)>, u64),
    /// Their memory was released first: no copy, only the move to the
    /// shader-read state.
    Dropped,
}

impl Late {
    fn new(hosted: Arc<Hosted>, shape: Arc<Shape>, address: u64) -> Arc<Late> {
        Arc::new(Late { hosted, shape, address, state: Mutex::new(Bytes::Waiting), settled: std::sync::Condvar::new() })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Bytes> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Reads and detiles `late`'s bytes unless that is done, being done by the
/// other reader (a drain then waits for it) or of no use any more.
/// `by_drain`: a drain reads what the texture thread has not reached; the
/// texture thread leaves an upload over the upload bound to the drain.
fn read_late(late: &Late, by_drain: bool) {
    {
        let mut state = late.state();
        while by_drain && matches!(*state, Bytes::Reading) {
            state = late.settled.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if !matches!(*state, Bytes::Waiting) {
            return;
        }
        *state = Bytes::Reading;
    }
    let _zone = vicity_tracy::zone!("texture events: detile");
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    // No lock is held over the read: a release marks the upload and goes on.
    let settle = |to: Bytes| {
        let mut state = late.state();
        let kept = matches!(*state, Bytes::Reading);
        if kept {
            *state = to;
        }
        drop(state);
        late.settled.notify_all();
        kept
    };
    // The host texture, if no slot needed it yet: here, on the texture
    // thread, for nearly every one. One the host has no memory for has no
    // copy, and its entry leaves: its views read null.
    if late.hosted.texture(if by_drain { Maker::Drain } else { Maker::Thread }).is_none() {
        if settle(Bytes::Read(None, 0)) {
            add(REFUSED, 1);
            let gone = with_registry(|r| {
                let its = r.entries.get(&late.address).is_some_and(|e| Arc::ptr_eq(&e.hosted, &late.hosted));
                if its {
                    r.unplace(late.address);
                }
                its
            });
            if gone {
                told(late.address);
            }
        }
        return;
    }
    let footprints = late.shape.footprints(&late.hosted.desc);
    let memory = footprints.and_then(|f| {
        upload_then(
            f.total,
            |q| by_drain || q.bytes == 0 || q.bytes + f.total <= BOUND,
            |q, cut| {
                if !by_drain {
                    q.bytes += f.total;
                }
                cut
            },
        )
    });
    let (Some(f), Some((buffer, offset, at))) = (footprints, memory) else {
        // No upload memory: the drain's turn, which goes without the copy.
        settle(if by_drain { Bytes::Read(None, 0) } else { Bytes::Waiting });
        return;
    };
    let mut hash = None;
    let reader = if by_drain { Reader::Drain } else { Reader::Thread };
    let (detiled, _missing) = with_runs(late.address, late.shape.size, &late.shape.runs, reader, |tiled| {
        if check_on() {
            hash = Some(hash_runs(tiled, &late.shape.runs));
        }
        crate::texture::detile_into(&late.shape.layout, tiled, at, &f.parts)
    });
    let counted = if by_drain { 0 } else { f.total };
    if !settle(Bytes::Read(detiled.then_some((buffer, offset)), counted)) {
        // Released while it was read: the bytes may be anything.
        add(READ_RELEASED, 1);
        return;
    }
    #[cfg(feature = "diagnostics")]
    add(if by_drain { DRAIN_READ_US } else { LATE_US }, began.elapsed().as_micros() as u64);
    if !detiled {
        add(NOT_DETILED, 1);
        return;
    }
    add(if by_drain { BYTES_AT_DRAIN } else { BYTES_AT_EVENT }, f.total);
    if by_drain {
        add(DEFERRED, 1);
    }
    let before = late
        .hosted
        .read_for_copy(late.address, &late.shape, _missing);
    if filled_on() {
        filled_read(late, before);
    }
    // (Bytes not there are counted in diagnostics builds, and with
    // `VICITY_FILLED_LEVELS`, only.)
    if hash.is_some() || _missing > 0 {
        with_registry(|r| {
            if let Some(e) = r.entries.get_mut(&late.address)
                && Arc::ptr_eq(&e.hosted, &late.hosted)
            {
                if hash.is_some() {
                    e.hash = hash;
                }
                #[cfg(feature = "diagnostics")]
                {
                    let serial = e.serial;
                    not_there(r, (late.address, serial), &late.shape, _missing, by_drain, crate::frame::current());
                }
            }
        });
    }
}

/// Hands `late` to a small pool of texture worker threads (started on first
/// use) so streamed textures detile across cores ahead of submissions.
fn send_late(late: &Arc<Late>) {
    struct Pool {
        queue: Mutex<std::collections::VecDeque<Arc<Late>>>,
        more: std::sync::Condvar,
    }
    static POOL: OnceLock<Option<Arc<Pool>>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let pool = Arc::new(Pool {
            queue: Mutex::new(std::collections::VecDeque::new()),
            more: std::sync::Condvar::new(),
        });
        let mut started = 0usize;
        for i in 0..4 {
            let p = pool.clone();
            let work = move || {
                crate::host::frame_thread();
                loop {
                    let next = {
                        let mut q = p.queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(item) = q.pop_front() {
                                break item;
                            }
                            q = p.more.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    read_late(&next, false);
                }
            };
            match std::thread::Builder::new().name(format!("vicity-textures-{i}")).spawn(work) {
                Ok(_) => started += 1,
                Err(e) if started == 0 => {
                    tracing::warn!("texture events: no texture thread, the drains read the textures' bytes: {e}");
                    return None;
                }
                Err(_) => break,
            }
        }
        Some(pool)
    });
    if let Some(pool) = pool {
        pool.queue.lock().unwrap_or_else(|e| e.into_inner()).push_back(late.clone());
        pool.more.notify_one();
    }
}

struct Arena {
    buffer: ID3D12Resource,
    data: *mut u8,
    used: u64,
}

#[derive(Default)]
struct Queue {
    uploads: Vec<Pending>,
    /// Title slots the events wrote, to make at the drain.
    mirrors: Vec<u64>,
    /// Title slots showing a texture whose first level with bytes changed,
    /// made again at the drain after its copy (`VICITY_FILLED_LEVELS`).
    remakes: Vec<u64>,
    /// Title slots to make null at the drain if their host slot still shows
    /// that texture (its memory was released).
    unbind: Vec<(u64, Arc<Hosted>)>,
    /// Upload bytes waiting.
    bytes: u64,
    arena: Option<Arena>,
    /// Arenas made and not cut from yet, for the next cut short of room
    /// (`VICITY_UPLOAD_ARENA_SHARED`, [`upload_then`]).
    spares: Vec<Arena>,
    /// A thread (or the arena thread, [`make_ahead`]) is making an arena.
    making: bool,
    /// Uploads into title texture objects' host copies (the video planes),
    /// in event order, their bytes taken at the event ([`take_objects`]).
    objects: Vec<ObjectUpload>,
}
// SAFETY: D3D12 objects are free-threaded; the arena's mapping is written
// only by the thread that cut the piece.
unsafe impl Send for Queue {}

/// Upload memory a cut lacks ([`Queue::cut`]): a buffer of its own of
/// that many bytes, or a new arena.
enum Want {
    Own(u64),
    Arena,
}

/// Upload memory made for a [`Want`], with no lock held ([`make_upload`]).
enum Made {
    Own(ID3D12Resource, *mut u8),
    Arena(Arena),
}
// SAFETY: D3D12 objects are free-threaded, and the mapping's pointer is
// written through only by the thread that cut a piece of it (as
// `Queue`'s arena): a `Made` neither reads nor writes through it, and has
// no drop of its own but its buffer's release, which is what the release
// thread does with one let go (`crate::release`).
unsafe impl Send for Made {}

/// A cut of upload memory: the buffer, the offset in it, where the CPU
/// writes the bytes.
type Cut = (ID3D12Resource, u64, *mut u8);

/// The upload memory `want` asks for. Called with no lock held: a creation
/// is a driver call.
fn make_upload(want: Want) -> Option<Made> {
    let host = crate::host::host()?;
    Some(match want {
        Want::Own(len) => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, len)?;
            Made::Own(buffer, data)
        }
        Want::Arena => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, ARENA)?;
            crate::host::name(&buffer, || "texture events' upload memory".into());
            Made::Arena(Arena { buffer, data, used: 0 })
        }
    })
}

impl Queue {
    /// `len` bytes of upload memory on [`PLACEMENT`], cut from the arena, or
    /// what must be made first. `made`, memory made for an earlier `Want` of
    /// the same `len`: a buffer of its own is taken; an arena replaces the
    /// current one only if that still lacks room. What is not used any more
    /// (the made arena, or the one it replaced) is handed back, to be let go
    /// after the lock.
    fn cut(&mut self, len: u64, made: Option<Made>) -> Result<(Cut, Option<Made>), Want> {
        if len > OWN_UPLOAD {
            return match made {
                Some(Made::Own(buffer, data)) => Ok(((buffer, 0, data), None)),
                _ => Err(Want::Own(len)),
            };
        }
        let len = len.next_multiple_of(PLACEMENT);
        let spare = if self.arena.as_ref().is_none_or(|a| a.used + len > ARENA) {
            match made {
                Some(Made::Arena(a)) => self.arena.replace(a).map(Made::Arena),
                _ => return Err(Want::Arena),
            }
        } else {
            made
        };
        let a = self.arena.as_mut().ok_or(Want::Arena)?;
        let at = a.used;
        a.used += len;
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        Ok(((a.buffer.clone(), at, unsafe { a.data.add(at as usize) }), spare))
    }
}

// Shared and ahead-made arenas (`VICITY_UPLOAD_ARENA_SHARED`,
// `VICITY_UPLOAD_ARENA_AHEAD`): Jaxe v2026.12.15.3 (78f5631), iPixzl's
// VODKA 0.6.1 streaming work adapted from larp 1.3.2-rc.4. Before them a
// cut short of room made an arena itself with no lock held, and several
// short at once made one each, all but one let go. Now the first short of
// room installs a spare, or makes the arena while the others wait for it,
// and the arena thread makes the next one ahead; in steady streaming one
// arena and two spares are held, 64 MiB of upload memory more than before.

/// Spare arenas kept at most ([`Queue::spares`]): each holds 32 MiB of a
/// heap of upload memory.
const SPARES: usize = 2;
/// How long a cut short of room waits for another thread's arena before it
/// makes one itself (a creation that never ends must not stop the uploads).
const ARENA_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// A wait's step on [`ARENA_MADE`]: the queue is looked at again after it,
/// woken or not.
const ARENA_WAIT_STEP: std::time::Duration = std::time::Duration::from_millis(100);

/// What a cut short of arena room does ([`upload_then`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Short {
    /// Installs a spare arena.
    Spare,
    /// Waits for the arena another thread is making.
    Wait,
    /// Makes the arena itself (and says so in [`Queue::making`]).
    Make,
}

/// [`Short`] for a queue with `spares` spare arenas, an arena being made
/// or not, after a wait that `waited_out` ([`waited_out`]) or not.
fn short(spares: usize, making: bool, waited_out: bool) -> Short {
    if spares > 0 {
        Short::Spare
    } else if making && !waited_out {
        Short::Wait
    } else {
        Short::Make
    }
}

/// Whether a cut short of room since `since` has waited out, at `now`,
/// another's making ([`ARENA_WAIT`]).
fn waited_out(since: std::time::Instant, now: std::time::Instant) -> bool {
    now.saturating_duration_since(since) >= ARENA_WAIT
}

/// Whether the next arena is made ahead after a cut that leaves `used`
/// bytes of the current arena cut (`None`: there is none), with `spares`
/// spare arenas and an arena being made or not: from past a quarter of an
/// arena cut, and once there is a spare, up to [`SPARES`] wherever the cut
/// is.
fn ahead(used: Option<u64>, spares: usize, making: bool) -> bool {
    if making || spares >= SPARES {
        return false;
    }
    used.is_some_and(|used| spares > 0 || used > ARENA / 4)
}

impl Queue {
    /// Whether the arena thread is to make the next arena now ([`ahead`];
    /// `VICITY_UPLOAD_ARENA_AHEAD`, the thread not stopped,
    /// [`AHEAD_STOPPED`], nor resting after an arena it could not make,
    /// [`ahead_rests`]). If so, [`Queue::making`] says so from here, and the
    /// caller asks the thread after the lock ([`make_ahead`]).
    fn make_ahead(&mut self) -> bool {
        let go = crate::perf_flags::upload_arena_ahead()
            && !AHEAD_STOPPED.load(Relaxed)
            && ahead(self.arena.as_ref().map(|a| a.used), self.spares.len(), self.making)
            && {
                // (The clock is read only after an arena not made.)
                let failed_us = AHEAD_FAILED_US.load(Relaxed);
                failed_us == 0 || !ahead_rests(failed_us, crate::host::now_us())
            };
        if go {
            self.making = true;
        }
        go
    }

    /// An arena made ([`make_upload`]) kept as a spare; one past
    /// [`SPARES`] is handed back, to be let go after the lock
    /// ([`let_go`]).
    fn keep_spare(&mut self, arena: Arena) -> Option<Arena> {
        if self.spares.len() < SPARES {
            self.spares.push(arena);
            None
        } else {
            Some(arena)
        }
    }
}

/// Woken when an arena being made ([`Queue::making`]) is there or failed.
/// Waited on with [`QUEUE`]'s guard, and no other lock of the queue's.
static ARENA_MADE: std::sync::Condvar = std::sync::Condvar::new();

/// Arenas let go ([`upload_then`], [`make_ahead`]): the release thread's to
/// drop (`crate::release`), as the rest the cuts let go. Called with no
/// lock of the queue's held.
fn let_go(gone: impl IntoIterator<Item = Arena>) {
    for arena in gone {
        crate::release::release(Made::Arena(arena));
    }
}

/// A making of a cut's own ([`upload_then`], `Short::Make`) that says so in
/// [`Queue::making`] (`true`): where the creation panics, the drop clears it
/// under the queue's lock and wakes the waiters, else every cut short of
/// room after it would wait [`ARENA_WAIT`]. Ended ([`OwnMaking::ended`])
/// once the creation returned, before the queue's lock is taken again.
struct OwnMaking(bool);

impl OwnMaking {
    fn ended(mut self) {
        self.0 = false;
    }
}

impl Drop for OwnMaking {
    fn drop(&mut self) {
        if self.0 {
            with_queue(|q| q.making = false);
            ARENA_MADE.notify_all();
        }
    }
}

/// Since the arenas' last line ([`arenas_line`]): cuts that waited on
/// [`ARENA_MADE`] for another's arena, their waits in all and the longest
/// (microseconds), and the makings of a cut's own after it waited the
/// wait out ([`ARENA_WAIT`]).
static ARENA_WAITS: AtomicU64 = AtomicU64::new(0);
static ARENA_WAIT_US: AtomicU64 = AtomicU64::new(0);
static ARENA_WAIT_LONGEST_US: AtomicU64 = AtomicU64::new(0);
static ARENA_WAITED_OUT: AtomicU64 = AtomicU64::new(0);

/// A cut's wait for another's arena longer than this (microseconds) is said
/// at INFO ([`long_wait_said`]), at most once in [`LONG_WAIT_EVERY_US`].
const LONG_WAIT_US: u64 = 100_000;
const LONG_WAIT_EVERY_US: u64 = 10_000_000;
/// When a long wait was last said (`crate::host::now_us`; [`NEVER_SAID`]:
/// not yet).
static LONG_WAIT_SAID_US: AtomicU64 = AtomicU64::new(NEVER_SAID);
const NEVER_SAID: u64 = u64::MAX;

/// Whether a cut's wait of `wait_us` is said at `now_us`, the last said at
/// `said_us` ([`NEVER_SAID`]: none yet): one over [`LONG_WAIT_US`], the
/// first at once, then [`LONG_WAIT_EVERY_US`] after the last said.
fn long_wait_said(wait_us: u64, now_us: u64, said_us: u64) -> bool {
    wait_us > LONG_WAIT_US && (said_us == NEVER_SAID || now_us >= said_us.saturating_add(LONG_WAIT_EVERY_US))
}

/// A cut's waits on [`ARENA_MADE`], `wait` in all (`None`: it did not
/// wait), and whether it then made its own arena, the wait waited out
/// (`out`): counted for [`arenas_line`], and said at INFO where it is long
/// ([`long_wait_said`]). Called with no lock of the queue's held.
fn arena_waited(wait: Option<std::time::Duration>, out: bool) {
    let Some(wait) = wait else { return };
    let us = wait.as_micros() as u64;
    ARENA_WAITS.fetch_add(1, Relaxed);
    ARENA_WAIT_US.fetch_add(us, Relaxed);
    ARENA_WAIT_LONGEST_US.fetch_max(us, Relaxed);
    if out {
        ARENA_WAITED_OUT.fetch_add(1, Relaxed);
    }
    if us <= LONG_WAIT_US {
        return;
    }
    let now_us = crate::host::now_us();
    let said_us = LONG_WAIT_SAID_US.load(Relaxed);
    // (Of two said at once, one is.)
    if long_wait_said(us, now_us, said_us)
        && LONG_WAIT_SAID_US.compare_exchange(said_us, now_us, Relaxed, Relaxed).is_ok()
    {
        tracing::info!(
            wait_ms = %format!("{:.1}", us as f64 / 1e3),
            made_its_own = out,
            "texture events: a cut short of upload arena room waited over 100 ms for another thread's arena (said once \
             in 10 s at most; all of them on the arenas' DEBUG line)"
        );
    }
}

/// The report's DEBUG line of the shared upload arenas over its last
/// `window` seconds (`VICITY_UPLOAD_ARENA_SHARED`): the cuts that waited
/// for another's arena, their waits in all and the longest, the makings of
/// a cut's own after a wait waited out, the spares now, and whether arenas
/// are made ahead. The counts begin again at every call (`crate::host`'s
/// 5 s report). They are taken one by one, so a wait counted while the line
/// is said may be in one count of this line and another of the next (a
/// wait of 0.0 ms, say): figures for a look, not to be summed exactly.
///
/// On the present thread (the report follows Present): the queue's lock is
/// only tried, and the spares are "?" where it is held.
pub(crate) fn arenas_line(window: f64) {
    let take = |c: &AtomicU64| c.swap(0, Relaxed);
    let [waits, wait_us, longest_us, waited_out] =
        [&ARENA_WAITS, &ARENA_WAIT_US, &ARENA_WAIT_LONGEST_US, &ARENA_WAITED_OUT].map(take);
    if !tracing::enabled!(tracing::Level::DEBUG) || !crate::perf_flags::upload_arena_shared() {
        return;
    }
    let queue = match QUEUE.try_lock() {
        Ok(g) => Some(g),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    };
    // With the lock held elsewhere neither is known: said so, not "none".
    let (spares, making) = match queue.as_deref() {
        Some(q) => (
            q.as_ref().map_or(0, |q| q.spares.len()).to_string(),
            if q.as_ref().is_some_and(|q| q.making) { ", one being made" } else { ", none being made" },
        ),
        None => ("?".to_owned(), " (the queue was busy: whether one is being made is not known)"),
    };
    drop(queue);
    let ahead = if !crate::perf_flags::upload_arena_ahead() {
        "off (VICITY_UPLOAD_ARENA_AHEAD=0)"
    } else if AHEAD_STOPPED.load(Relaxed) {
        "stopped (the line \"an upload arena could not be made ahead\")"
    } else {
        "on"
    };
    let ms = |us: u64| us as f64 / 1e3;
    tracing::debug!(
        "texture upload arenas over the last {window:.1} s: {waits} cuts waited for another thread's arena ({:.1} ms \
         in all, the longest {:.1} ms), {waited_out} of them made their own after waiting 2 s; {spares} spares now{}; \
         made ahead: {ahead}",
        ms(wait_us),
        ms(longest_us),
        making,
    );
}

/// `len` bytes of upload memory cut under `QUEUE`, and `then` run on the
/// queue with the cut in the same lock section. `may` decides under the
/// lock whether to cut at all (`None` if not).
///
/// `QUEUE` protects the queue only: memory to be made (a new arena, or a
/// buffer of its own over [`OWN_UPLOAD`]) is made with the lock let go
/// ([`make_upload`]), so that the drains are not held up by a creation;
/// then the lock is taken again and `may` decided again, and so is the room
/// left. With shared arenas (`VICITY_UPLOAD_ARENA_SHARED`) a cut short of
/// arena room installs a spare ([`Queue::spares`]), waits for the arena
/// another thread is making ([`ARENA_MADE`], [`ARENA_WAIT`] at most), or
/// makes one itself, kept as a spare, then looks again ([`short`]); a cut
/// that leaves the arena past a quarter cut asks the arena thread for the
/// next ([`make_ahead`]). Without, the memory made is cut from at once,
/// and an arena replaces the current one only if that still lacks room
/// (another cut may have made one meanwhile; the spare is let go after the
/// lock).
///
/// Locks: `QUEUE` alone, never held over a creation or a release (what is
/// let go goes after the lock, [`let_go`] and the tail's); a wait on
/// [`ARENA_MADE`] lets it go while it sleeps; a making of the cut's own
/// that panics takes it on the way out, not held then ([`OwnMaking`]).
/// `may` and `then` take none.
/// A caller that holds a lock of its own over the call (a host copy's
/// making, `crate::resource`, at [`object_made`]; the submission's, at the
/// drain's reads, `Host::texture_send`) held it over the creation before,
/// which a wait for another thread's creation now stands in for, bounded
/// by [`ARENA_WAIT`]; no maker takes either.
fn upload_then<R>(len: u64, may: impl Fn(&Queue) -> bool, then: impl FnOnce(&mut Queue, Cut) -> R) -> Option<R> {
    let shared = crate::perf_flags::upload_arena_shared();
    // When this cut first found itself short of arena room.
    let mut waiting = None;
    // Its waits on `ARENA_MADE` in all, and whether it waited the wait out
    // and made its own: counted after the lock ([`arena_waited`]).
    let mut wait: Option<std::time::Duration> = None;
    let mut out = false;
    // Arenas let go under the lock: released after it.
    let mut gone: Vec<Arena> = Vec::new();
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let want = loop {
        let q = g.get_or_insert_with(Queue::default);
        if !may(q) {
            drop(g);
            let_go(gone);
            arena_waited(wait, out);
            return None;
        }
        match q.cut(len, None) {
            Ok((cut, _)) => {
                let r = then(q, cut);
                // After `then`, in the same lock section: where it panics,
                // `making` is not left set with no ask on its way (every
                // cut short of room after would wait `ARENA_WAIT`). `then`
                // touches neither the arenas nor `making`.
                let ahead = shared && q.make_ahead();
                drop(g);
                // The ask first: with the release thread off
                // (`VICITY_RELEASE_THREAD=0`) an arena let go is destroyed
                // here, which may take long.
                if ahead {
                    make_ahead();
                }
                let_go(gone);
                arena_waited(wait, out);
                return Some(r);
            }
            Err(want @ Want::Own(_)) => break want,
            Err(want) if !shared => break want,
            Err(Want::Arena) => {
                let since = *waiting.get_or_insert_with(std::time::Instant::now);
                match short(q.spares.len(), q.making, waited_out(since, std::time::Instant::now())) {
                    Short::Spare => {
                        let spare = q.spares.pop().expect("a spare arena");
                        gone.extend(q.arena.replace(spare));
                    }
                    Short::Wait => {
                        let began = std::time::Instant::now();
                        g = ARENA_MADE.wait_timeout(g, ARENA_WAIT_STEP).unwrap_or_else(|e| e.into_inner()).0;
                        *wait.get_or_insert(std::time::Duration::ZERO) += began.elapsed();
                    }
                    Short::Make => {
                        // Waited out another's making: this one is made
                        // beside it, and `making` stays the other's.
                        let mine = !q.making;
                        out |= !mine;
                        q.making = true;
                        drop(g);
                        let unwound = OwnMaking(mine);
                        let made = make_upload(Want::Arena);
                        unwound.ended();
                        g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                        let q = g.get_or_insert_with(Queue::default);
                        if mine {
                            q.making = false;
                        }
                        let Some(Made::Arena(arena)) = made else {
                            ARENA_MADE.notify_all();
                            drop(g);
                            let_go(gone);
                            arena_waited(wait, out);
                            return None;
                        };
                        gone.extend(q.keep_spare(arena));
                        ARENA_MADE.notify_all();
                    }
                }
            }
        }
    };
    drop(g);
    let_go(gone);
    arena_waited(wait, out);
    let made = make_upload(want)?;
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let q = g.get_or_insert_with(Queue::default);
    // What is let go here (the memory made and not used, or the arena it
    // replaced, destroyed here once no upload holds it) is the release
    // thread's to drop (`crate::release`): a destruction waits behind the
    // card's paging, and the storage thread was found waiting here in most
    // of the samples over the phone's long frames (runs of 15 December
    // 2026).
    if !may(q) {
        drop(g);
        crate::release::release(made);
        return None;
    }
    let (cut, spare) = q.cut(len, Some(made)).ok()?;
    let r = then(q, cut);
    drop(g);
    if let Some(spare) = spare {
        crate::release::release(spare);
    }
    Some(r)
}

/// The arena thread makes no arena ahead from now on ([`make_ahead`]): it
/// could not be made or asked, the run is ending, the device is removed,
/// the arenas it could not make came to [`stop_ahead`]'s bounds, or its
/// answer to an ask panicked ([`answer_ask`]). The cuts short of room make
/// them, as without it.
static AHEAD_STOPPED: AtomicBool = AtomicBool::new(false);

/// When the arena thread last could not make an arena
/// (`crate::host::now_us`, 1 at least); 0 once it made one since.
static AHEAD_FAILED_US: AtomicU64 = AtomicU64::new(0);

/// How long after an arena the thread could not make it is asked for none
/// ([`ahead_rests`]; microseconds): memory short for a moment is not tried
/// again at every cut, and the arena thread's failed tries are that far
/// apart at least.
const AHEAD_REST_US: u64 = 1_000_000;
/// The arena thread stops for good ([`stop_ahead`]) after a series of this
/// many arenas or more it could not make, the first [`AHEAD_SPAN_US`] or
/// more before the last ([`Failures`]): at a try a second at most
/// ([`AHEAD_REST_US`]), six tries over five seconds where the cuts ask at
/// once, fewer and longer where they ask later.
const AHEAD_TRIES: u32 = 4;
const AHEAD_SPAN_US: u64 = 5_000_000;
/// It also stops after this many arenas not made with none made between
/// them, however far apart ([`Failures::since_made`]): tries more than
/// [`AHEAD_SPAN_US`] apart never make a series, and a thread that cannot
/// make an arena at all is not asked for the run.
const AHEAD_GIVE_UP: u32 = 16;

/// Whether the arena thread is resting at `now_us` after an arena it could
/// not make at `failed_us` (0: it made one since): [`AHEAD_REST_US`].
fn ahead_rests(failed_us: u64, now_us: u64) -> bool {
    failed_us != 0 && now_us.saturating_sub(failed_us) < AHEAD_REST_US
}

/// The arena thread's arenas it could not make ([`stop_ahead`]): the
/// series, how many and when the first and the last were not made
/// (`crate::host::now_us`), and all of them since the last made. An arena
/// made ends both (the default, none, [`ahead_tried`]); a gap of more than
/// [`AHEAD_SPAN_US`] from the last ends the series only (the thread is
/// asked only while the title streams: a failure long ago and a quiet
/// minute are not part of a shortage now), not `since_made`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Failures {
    count: u32,
    first_us: u64,
    last_us: u64,
    since_made: u32,
}

impl Failures {
    /// The failures after one more arena not made at `now_us`: the next of
    /// this series, or the first of a new one where there is none or the
    /// last was more than [`AHEAD_SPAN_US`] before; one more since the last
    /// made either way.
    fn one_more(self, now_us: u64) -> Failures {
        let since_made = self.since_made.saturating_add(1);
        if self.count == 0 || now_us.saturating_sub(self.last_us) > AHEAD_SPAN_US {
            Failures { count: 1, first_us: now_us, last_us: now_us, since_made }
        } else {
            Failures { count: self.count + 1, last_us: now_us, since_made, ..self }
        }
    }
}

/// Whether the arena thread stops making arenas ahead after the failures
/// `failed`: a series of [`AHEAD_TRIES`] or more over [`AHEAD_SPAN_US`] or
/// more, [`AHEAD_GIVE_UP`] since the last made, or at once where the run is
/// ending or the device is removed (`removed`), which no try gets back.
fn stop_ahead(failed: Failures, removed: bool) -> bool {
    removed
        || failed.since_made >= AHEAD_GIVE_UP
        || (failed.count >= AHEAD_TRIES && failed.last_us.saturating_sub(failed.first_us) >= AHEAD_SPAN_US)
}

/// The arena thread's failures after a try at `now_us` that `made` an arena
/// or not, the run ending or the device removed or not (`removed`), and
/// whether it stops ([`stop_ahead`]). An arena made ends every failure
/// before it.
fn ahead_tried(failed: Failures, made: bool, removed: bool, now_us: u64) -> (Failures, bool) {
    if made {
        return (Failures::default(), false);
    }
    let failed = failed.one_more(now_us);
    (failed, stop_ahead(failed, removed))
}

/// One ask answered on the arena thread ([`answer_ask`]): an arena made, unless
/// the thread is stopped or the run ending, its failures counted
/// ([`ahead_tried`]), then [`Queue::making`] cleared, the arena kept as a
/// spare,
/// and the waiters woken. `cleared` is set once `making` is cleared.
fn answer(failed: &mut Failures, cleared: &mut bool) {
    let mut made = None;
    if !AHEAD_STOPPED.load(Relaxed) {
        let removed = crate::host::failing() || crate::host::device_gone();
        if !removed {
            // A panic of the making counted as an arena not made.
            made = std::panic::catch_unwind(|| make_upload(Want::Arena)).ok().flatten();
        }
        let now_us = if made.is_some() { 0 } else { crate::host::now_us().max(1) };
        let removed = removed || (made.is_none() && crate::host::device_gone());
        let (next, stop) = ahead_tried(*failed, made.is_some(), removed, now_us);
        *failed = next;
        // Before `making` is cleared below: the next cut that would ask sees
        // the rest, or the stop, under the lock.
        AHEAD_FAILED_US.store(now_us, Relaxed);
        if stop {
            AHEAD_STOPPED.store(true, Relaxed);
            tracing::warn!(
                tries = failed.count,
                since_made = failed.since_made,
                over_s = %format!("{:.1}", failed.last_us.saturating_sub(failed.first_us) as f64 / 1e6),
                device_removed = removed,
                "texture events: an upload arena could not be made ahead: none are from now on, each is made when \
                 one runs out"
            );
        }
    }
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let q = g.get_or_insert_with(Queue::default);
    q.making = false;
    *cleared = true;
    let extra = match made {
        Some(Made::Arena(arena)) => q.keep_spare(arena),
        _ => None,
    };
    drop(g);
    ARENA_MADE.notify_all();
    let_go(extra);
}

/// `body` (the arena thread's [`answer`] to an ask) run so that a panic
/// anywhere in it strands neither the waiters nor the asks: the thread is
/// stopped (`stopped`) before `making` is cleared in `queue` (where `body`
/// had not yet cleared it, `cleared`), so a cut that sees it cleared asks
/// no more, and the waiters on `made` are woken. Said after, once the state
/// is right. Neither a panic of the line nor of the caught panic's drop
/// leaves here, so the thread goes on and answers an ask already on its way
/// (with no arena). The queue, its condition and the stop are arguments for
/// the tests.
fn answer_ask(
    stopped: &AtomicBool,
    queue: &Mutex<Option<Queue>>,
    made: &std::sync::Condvar,
    body: impl FnOnce(&mut bool),
) {
    let mut cleared = false;
    let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut cleared))) else {
        return;
    };
    stopped.store(true, Relaxed);
    if !cleared {
        let mut g = queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(q) = g.as_mut() {
            q.making = false;
        }
    }
    made.notify_all();
    quietly(|| {
        tracing::error!(
            "texture events: an upload arena could not be made ahead: the arena thread panicked, none are from now \
             on, each is made when one runs out"
        )
    });
    quietly(move || drop(payload));
}

/// `f` run with its panic caught, and that panic's payload let go of unheard.
fn quietly(f: impl FnOnce()) {
    if let Err(again) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        std::mem::forget(again);
    }
}

/// Asks the arena thread (started at the first ask) to make the next arena,
/// kept as a spare ([`Queue::spares`]); [`Queue::making`] is set by the
/// caller ([`Queue::make_ahead`]) and cleared by the thread once the arena
/// is there or not made, or here where the thread cannot be asked. Without
/// the thread, nothing is made ahead.
///
/// One thread for the run, made once. It sleeps on its channel between
/// asks, holds no lock while it makes an arena, and gives the arena past
/// [`SPARES`] to the release thread ([`let_go`]; upstream drops it there).
/// It is background work: unlike upstream's it does not call
/// `crate::host::frame_thread`, so it is not placed among the title's
/// threads to take their cores from the frame's work (a cut short of room
/// that waits for it waits [`ARENA_WAIT`] at most). After an arena it could
/// not make (a panic of the making counted as one) it is asked for none for
/// a second ([`ahead_rests`]). It stops making arenas ([`AHEAD_STOPPED`],
/// said once) where the run is ending on a host GPU failure or the device
/// is removed, after a series of arenas not made over several seconds or
/// too many not made since the last made ([`stop_ahead`]), or where its
/// answer panics elsewhere ([`answer_ask`]); from then on it answers the
/// ask that may be on its way with no arena, and is asked no more.
fn make_ahead() {
    static THREAD: OnceLock<Option<std::sync::mpsc::SyncSender<()>>> = OnceLock::new();
    let thread = THREAD.get_or_init(|| {
        // One ask at a time: `making` is set by the asker and cleared only
        // by the thread's answer, so no second ask is made while one waits.
        let (send, receive) = std::sync::mpsc::sync_channel::<()>(1);
        let work = move || {
            // The arenas not made ([`Failures`]).
            let mut failed = Failures::default();
            for () in receive {
                answer_ask(&AHEAD_STOPPED, &QUEUE, &ARENA_MADE, |cleared| answer(&mut failed, cleared));
            }
        };
        match std::thread::Builder::new().name("vicity-upload-arenas".into()).spawn(work) {
            Ok(_) => Some(send),
            Err(e) => {
                tracing::warn!("texture events: no arena thread, arenas are made when one runs out: {e}");
                None
            }
        }
    });
    let sent = thread.as_ref().is_some_and(|send| send.try_send(()).is_ok());
    if !sent {
        // No thread, or it ended: asked no more.
        AHEAD_STOPPED.store(true, Relaxed);
        with_queue(|q| q.making = false);
        ARENA_MADE.notify_all();
    }
}

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);

fn with_queue<R>(f: impl FnOnce(&mut Queue) -> R) -> R {
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Queue::default))
}

/// One event at a time: its registry decision, host texture and upload.
static EVENT: Mutex<()> = Mutex::new(());

thread_local! {
    static READ: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Who reads title memory through [`with_runs`] (counted apart where pages
/// are not there): an entry's read by the texture thread, by a drain (one
/// it reached first, over the upload bound, or again after a write of
/// ours), a texture object's host copy at its event or making, the check's
/// hash.
#[derive(Clone, Copy)]
enum Reader {
    Thread,
    Drain,
    Object,
    #[cfg(feature = "diagnostics")]
    Check,
}

/// `f` with `size` bytes from `address` of which only the pieces `runs`
/// (offset, length) are read from title memory (pages not there read as
/// zeros; counted by `reader`); the bytes between them are whatever this
/// thread's buffer held, and nothing may look at them. Also returns, in
/// diagnostics builds and with [`filled_on`], the bytes of the runs that
/// were not there (by 64 KiB block, `crate::texture::mapped_bytes`; 0
/// otherwise).
fn with_runs<R>(address: u64, size: usize, runs: &[(u64, u64)], reader: Reader, f: impl FnOnce(&[u8]) -> R) -> (R, u64) {
    READ.with(|read| {
        let mut read = read.borrow_mut();
        if read.len() < size {
            read.resize(size, 0);
        }
        let bytes = &mut read[..size];
        let mut missing = 0;
        for &(at, len) in runs {
            let (at, len) = (at as usize, len as usize);
            let Some(piece) = bytes.get_mut(at..at + len) else { continue };
            let from = address + at as u64;
            if !crate::host::read_title(from as *const u8, piece) {
                add(UNREADABLE + reader as usize, 1);
                if cfg!(feature = "diagnostics") || filled_on() {
                    missing += (len as u64).saturating_sub(crate::texture::mapped_bytes(from as *const u8, len));
                }
                // The piecewise copy skips what is not there: zeros first,
                // not the bytes of an earlier read of this thread's.
                piece.fill(0);
                crate::host::copy_mapped(piece.as_mut_ptr(), from as *const u8, len, false);
            }
        }
        (f(bytes), missing)
    })
}

/// Diagnostics: the levels an entry shows were not all there at its read
/// (`missing` bytes of them, read as zeros): counted, and followed until a
/// later event at the address or the entry's release ([`NOT_THERE`]), so
/// the report says how long such zeros were shown. Called with the
/// registry's lock held.
#[cfg(feature = "diagnostics")]
fn not_there(r: &Registry, entry: (u64, u64), shape: &Shape, missing: u64, at_drain: bool, frame: u64) {
    if missing == 0 {
        return;
    }
    add(MISSING_READS, 1);
    add(MISSING_BYTES, missing);
    let shown: u64 = shape.runs.iter().map(|r| r.1).sum();
    let seen = format!(
        "{missing:#x} of the {shown:#x} bytes of its shown levels not there at its {} read",
        if at_drain { "drain's" } else { "event's" },
    );
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 16 {
        tracing::warn!(
            entry = %described(r, entry.0, frame),
            seen = %seen,
            "texture events: the levels an entry shows were not all there at its read (zeros shown until a later \
             event at its address or its release; followed)"
        );
    }
    follow(NOT_THERE, entry, None, frame, seen);
}

/// The first title level of `shape` from which every level's
/// bytes at `address` are there now (by 64 KiB block,
/// `crate::texture::mapped_bytes`), the levels from `l` on being the pieces
/// [`runs`] gives for `l` (the smaller levels first in each slice). Where
/// the layout's slices are not the title's (3D, thick), all or nothing.
/// `NONE_THERE`: not even the smallest level.
fn complete_from(address: u64, shape: &Shape) -> u32 {
    let there = |pieces: &[(u64, u64)]| {
        pieces.iter().all(|&(at, len)| crate::texture::mapped_bytes((address + at) as *const u8, len as usize) >= len)
    };
    (shape.held..shape.layout.desc.mips.max(shape.held + 1))
        .find(|&level| match runs(&shape.layout, level) {
            Some(pieces) => there(&pieces),
            None => level == shape.held && there(&shape.runs),
        })
        .unwrap_or(NONE_THERE)
}

/// `VICITY_FILLED_LEVELS` (on; `0` or `off` turns it off): a placed texture
/// whose read found pages of its finer levels not there (they read as
/// zeros: black, close up, where the coarse levels looked right from afar)
/// is shown from the first level whose bytes were all there ([`find`],
/// [`shown_from`]); its slots are made again when that level changes
/// ([`filled_read`]), and its memory is looked at again every
/// [`WATCH_FRAMES`] frames until all its levels are there, and read again
/// once more of them are ([`filled_watch`]). Ported from vodka
/// (`LARP_FILLED_LEVELS`, itself from DropItLikeItsHot's
/// `DILIH_FILLED_LEVELS`; GPL-3.0-or-later), re-implemented here.
fn filled_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("VICITY_FILLED_LEVELS")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"));
        tracing::info!(
            on,
            "textures: views start at the first level whose bytes are there (VICITY_FILLED_LEVELS)"
        );
        on
    })
}

/// The first title level a view of an entry shows: `held`, or with
/// [`filled_on`] the first level whose bytes were there at its last read
/// (`present`) where that is a later level below `end` (the host
/// texture's last level + 1, in title levels).
fn shown_from(held: u32, present: u32, end: u32) -> u32 {
    if filled_on() {
        shown_from_levels(held, present, end)
    } else {
        held
    }
}

/// [`shown_from`] with the switch on. (`NEVER_READ` and `NONE_THERE` are
/// above every `end`: `held`.)
fn shown_from_levels(held: u32, present: u32, end: u32) -> u32 {
    if present > held && present < end {
        present
    } else {
        held
    }
}

/// A texture's first level with all bytes there at its last read
/// ([`Hosted`]'s `present`): no read of it went into a copy yet.
pub(crate) const NEVER_READ: u32 = u32::MAX;
/// Its last read found not even the smallest level's bytes all there.
pub(crate) const NONE_THERE: u32 = u32::MAX - 1;

/// Frames between looks at the memory of textures that lack levels.
const WATCH_FRAMES: u64 = 8;
/// Textures looked at in one pass, at most.
const WATCH_MOST: usize = 256;

/// The addresses of the entries whose last read lacked levels
/// ([`filled_watch`]).
static LACKING: Mutex<std::collections::BTreeSet<u64>> =
    Mutex::new(std::collections::BTreeSet::new());
/// Since the start: reads that lacked levels, slots made again for a change
/// of the first level with bytes, reads again for levels come since.
static FILLED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn lacking() -> std::sync::MutexGuard<'static, std::collections::BTreeSet<u64>> {
    LACKING.lock().unwrap_or_else(|e| e.into_inner())
}

/// After `late`'s read ([`read_late`]), whose texture noted `before` as its
/// first level with bytes at the read before: one that lacks levels is
/// watched, and if the level its views start at changed, the slots showing
/// it are made again at the drain that sends this copy, and its staged
/// views (table entries and views kept by address) at their next use
/// ([`told`]).
fn filled_read(late: &Late, before: u32) {
    let (held, end) = (late.shape.held, late.shape.base + late.shape.levels);
    let now = late.hosted.present.load(Relaxed);
    if now != held {
        lacking().insert(late.address);
        let n = FILLED[0].fetch_add(1, Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                reads = n,
                remade = FILLED[1].load(Relaxed),
                read_again = FILLED[2].load(Relaxed),
                address = format_args!("{:#x}", late.address),
                held,
                first_with_bytes = now,
                "textures: a read found levels without bytes; its views start at the first level with bytes \
                 (VICITY_FILLED_LEVELS; said at powers of two)"
            );
        }
    }
    if shown_from_levels(held, before, end) == shown_from_levels(held, now, end) {
        return;
    }
    let slots = slots_showing(late.address);
    told(late.address);
    FILLED[1].fetch_add(slots.len() as u64, Relaxed);
    with_queue(|q| q.remakes.extend(slots));
}

/// Up to [`WATCH_MOST`] of `lacking`'s addresses, from `from` on and then
/// from the lowest, each once.
fn next_lacking(lacking: &std::collections::BTreeSet<u64>, from: u64) -> Vec<u64> {
    lacking
        .range(from..)
        .chain(lacking.range(..from))
        .copied()
        .take(WATCH_MOST)
        .collect()
}

/// Every [`WATCH_FRAMES`] frames (at a drain): the entries whose last read
/// lacked levels are looked at again, and one with more levels there now
/// is read again, as an event of the same view would ([`placed`]).
fn filled_watch() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let last = LAST.load(Relaxed);
    if frame < last + WATCH_FRAMES
        || LAST
            .compare_exchange(last, frame, Relaxed, Relaxed)
            .is_err()
    {
        return;
    }
    // From where the last pass stopped, round to the start: entries that
    // never fill do not keep those above them from being looked at.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let addresses = next_lacking(&lacking(), NEXT.load(Relaxed));
    if let Some(&last) = addresses.last() {
        NEXT.store(last + 1, Relaxed);
    }
    let mut done = Vec::new();
    for address in addresses {
        let Some((shape, hosted)) = with_registry(|r| {
            r.entries
                .get(&address)
                .map(|e| (e.shape.clone(), e.hosted.clone()))
        }) else {
            done.push(address);
            continue;
        };
        let present = hosted.present.load(Relaxed);
        if present == shape.held {
            done.push(address);
            continue;
        }
        // (Not read yet, or a read queued: that read notes the levels.)
        if present == NEVER_READ || hosted.queued.load(Relaxed) > 0 {
            continue;
        }
        if complete_from(address, &shape) >= present {
            continue;
        }
        let _one = EVENT.lock().unwrap_or_else(|e| e.into_inner());
        with_registry(|r| {
            if !r
                .entries
                .get(&address)
                .is_some_and(|e| Arc::ptr_eq(&e.hosted, &hosted))
            {
                return;
            }
            FILLED[2].fetch_add(1, Relaxed);
            // Under the registry's lock, as an event's ([`placed`]).
            hosted.queued.fetch_add(1, Relaxed);
            let late = Late::new(hosted.clone(), shape.clone(), address);
            with_queue(|q| {
                q.uploads.push(Pending {
                    late: late.clone(),
                    frame,
                })
            });
            send_late(&late);
        });
    }
    if !done.is_empty() {
        let mut lacking = lacking();
        for address in done {
            lacking.remove(&address);
        }
    }
}

/// Diagnostics, `crate::draw` `readable`: a stage binds `view` (a placed
/// view of the registry's): its levels against those its host texture has
/// bytes of (`crate::texlevels`).
#[cfg(feature = "diagnostics")]
fn drawn(view: &View, e: &Entry) {
    let View::Placed(_, _, desc) = view else { return };
    let mips = e.shape.layout.desc.mips;
    let first = crate::resource::first_mip(desc);
    let end = if desc[5] == u32::MAX { mips } else { first.saturating_add(desc[5]).min(mips) };
    let held = e.shape.held;
    let shown = first.max(held);
    let present = e.hosted.present.load(Relaxed);
    let kind = if present == NEVER_READ {
        if e.hosted.ready() { crate::texlevels::NEVER } else { crate::texlevels::NOT_DRAINED }
    } else if present > shown {
        crate::texlevels::MISSING
    } else if e.hosted.ready() {
        crate::texlevels::FULL
    } else {
        crate::texlevels::NOT_DRAINED
    };
    let tex = || {
        let (width, height, slices, levels, format) = crate::resource::ResourceDesc::brief_of(&e.key);
        crate::texlevels::Tex {
            address: address(desc),
            bytes: e.shape.len,
            width,
            height,
            slices,
            mips: levels,
            format,
            registry: true,
        }
    };
    crate::texlevels::bound(kind, first < held, tex, (first, end), held, present);
}

/// Diagnostics, `crate::draw` `readable`: a stage binds a view of the
/// texture object `resource`: of a host copy the title's events feed,
/// whether pages were not there at its last fill (`crate::texlevels`). A
/// use of one no statement fed is counted by `crate::texture::used`.
#[cfg(feature = "diagnostics")]
pub(crate) fn drawn_object(resource: crate::object::This) {
    if resource.is_null() || !crate::resource::evented(resource) {
        return;
    }
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    let missing = with_objects(|o| o.seen.get(&(resource as usize)).map_or(0, |s| s.missing));
    let kind = match crate::resource::host_copy_fed(resource) {
        Some(true) if missing > 0 => crate::texlevels::OBJ_MISSING,
        Some(true) => crate::texlevels::OBJ_FED,
        _ => return,
    };
    let (width, height, slices, mips, format) = desc.brief();
    let tex = || crate::texlevels::Tex {
        address: memory as u64,
        bytes: crate::resource::texture_layout(&desc).and_then(|t| t.planes.first().map(|p| p.layout.size)).unwrap_or(0),
        width,
        height,
        slices,
        mips,
        format,
        registry: false,
    };
    crate::texlevels::bound(kind, false, tex, (0, mips), 0, 0);
}

/// Device method 0x230 wrote `view` (a texture view the registry takes,
/// [`takes`]): the levels it shows go up, into the host texture made for
/// them or into the entry's own. Called before the record is written, so a
/// copy of the record finds the entry.
pub(crate) fn placed(view: &View) {
    let View::Placed(false, resource, desc) = view else { return };
    // (Thousands a second while the title streams: the profile's long
    // frames are runs of these.)
    let _zone = vicity_tracy::zone!("texture events: a view placed");
    let _one = EVENT.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let address = address(desc);
    // A mip slot's texture object before its first levels: no memory
    // (`tex_mip_slot_texture_create_unplaced` 0x14501F1A0 views GPU
    // address 0, with 15 levels and 4095 slices, unclamped). The title
    // reads it only after the swap-in gave it a handle and wrote the view
    // again; until then its slot is null.
    if address == 0 {
        add(NO_MEMORY, 1);
        return;
    }
    // (A handle's views are `crate::mips::view`'s.)
    if crate::mips::is_handle(address) {
        return;
    }
    // A loaded texture of a resource's chunks is at a handle: a view in a
    // resource's chunk is counted (`crate::mips::arena_texture`, must be 0),
    // and served as before.
    if crate::pager::in_arena(address as usize, 1) {
        crate::mips::arena_texture(address, true, resource);
    }
    let key = crate::resource::placed_desc_key(resource);
    let first = crate::resource::first_mip(desc);
    let serial = SERIAL.fetch_add(1, Relaxed);
    let Some(shape) = shape(&key, first, false) else {
        add(NO_LAYOUT, 1);
        with_registry(|r| r.unplace(address));
        told(address);
        return;
    };
    let (kind, refill, others) = with_registry(|r| {
        let found = match r.entries.get(&address) {
            Some(e) if e.key == key && e.first == first => (AGAIN, Some(e.hosted.clone())),
            Some(e) if e.key == key => (LEVELS, None),
            Some(_) => (OTHER, None),
            None => (NEW, None),
        };
        // Other entries this event's range meets, with their events.
        let others: Vec<(u64, u64)> = r
            .meeting(address, address + shape.len.max(1))
            .into_iter()
            .filter(|&a| a != address)
            .filter_map(|a| r.entries.get(&a).map(|e| (a, e.serial)))
            .collect();
        if !others.is_empty() {
            add(OVERLAPS, 1);
        }
        (found.0, found.1, others)
    });
    add(EVENTS + kind, 1);
    let refilled = refill.is_some();
    let hosted = match refill {
        Some(h) => h,
        // (Described here; made by the first that needs it, [`Hosted`].)
        None => match Hosted::make(&shape, kind) {
            Some(h) => Arc::new(h),
            None => {
                add(REFUSED, 1);
                with_registry(|r| r.unplace(address));
                told(address);
                return;
            }
        },
    };
    if shape.footprints(&hosted.desc).is_none() {
        add(REFUSED, 1);
        with_registry(|r| r.unplace(address));
        told(address);
        return;
    }
    // (Its bytes are read after this call: `Late`.)
    let hash = None;
    let frame = crate::frame::current();
    #[cfg(feature = "diagnostics")]
    let chain = if check_on() { crate::writers::title_chain() } else { Default::default() };
    with_registry(|r| {
        if !refilled {
            hosted.enter();
            let replaced = r.entries.insert(
                address,
                Entry {
                    key,
                    first,
                    serial,
                    kind,
                    shape: shape.clone(),
                    hosted: hosted.clone(),
                    hash,
                    frame,
                    #[cfg(feature = "diagnostics")]
                    chain,
                },
            );
            if let Some(old) = replaced {
                old.hosted.leave();
            }
            told(address);
        } else if let Some(e) = r.entries.get_mut(&address)
            && Arc::ptr_eq(&e.hosted, &hosted)
        {
            (e.hash, e.frame, e.serial, e.kind) = (hash, frame, serial, kind);
            #[cfg(feature = "diagnostics")]
            {
                e.chain = chain;
            }
        }
        // Each overlap is followed until one of the two entries has a later
        // event or leaves; so are shown levels not there at the read.
        #[cfg(feature = "diagnostics")]
        {
            for &other in &others {
                follow(OVERLAP, other, Some((address, serial)), frame, String::new());
            }
        }
        // Under the registry's lock: the queue's order is the registry's.
        hosted.queued.fetch_add(1, Relaxed);
        let late = Late::new(hosted, shape, address);
        with_queue(|q| q.uploads.push(Pending { late: late.clone(), frame }));
        let _zone = vicity_tracy::zone!("texture events: the placement handed to the reader");
        send_late(&late);
    });
    #[cfg(not(feature = "diagnostics"))]
    let _ = others;
    #[cfg(feature = "diagnostics")]
    add(EVENT_US, began.elapsed().as_micros() as u64);
}

/// The record of an event, of key `key` (as `crate::descriptor::host`
/// `HostHeap::mirror` reads it), is about to be written at `handle`: the
/// title's own slot of the texture ([`hold`]). Noted with the record
/// written under the lock every making holds over its read of the record
/// and its judgement (`crate::descriptor` `event_record`), so a making
/// that reads the record finds it noted, and one that reads the record
/// before finds the note before.
pub(crate) fn slot_writing(handle: u64, key: u64) {
    with_registry(|r| r.written.insert(handle, key));
}

/// The record of an event was written at `handle` ([`slot_writing`]): its
/// slot is made at the next drain, after the event's copy.
pub(crate) fn slot_written(handle: u64) {
    with_queue(|q| q.mirrors.push(handle));
}

/// A placed texture view the registry leaves at its 0x230 call, because a
/// texture object lies at its address (counted).
pub(crate) fn left(view: &View) {
    if let View::Placed(false, resource, desc) = view
        && resource[0] != BUFFER
    {
        match crate::resource::object_at(address(desc)) {
            Some(crate::resource::ObjectAt::HostWritten) => add(LEFT_HOST_WRITTEN, 1),
            Some(crate::resource::ObjectAt::Created) => add(LEFT_CREATED, 1),
            None => {}
        }
    }
}

/// The entry at `address` is another's, or none, from now on: a staged view
/// of it (`crate::descriptor::stage`) is made again at its next use.
fn told(address: u64) {
    crate::descriptor::stage::changed(address, address + 1);
}

/// Why [`lookup`] found no host texture for a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    /// No entry at the view's address.
    NoEntry,
    /// An entry of another description (or a view that is not of a
    /// texture's levels).
    Other,
    /// The view names address 0: a mip slot's texture before it has memory
    /// ([`placed`]).
    NoMemory,
    /// The view is of a mip handle with no texture yet: its creation view,
    /// written before its reads (`crate::mips`).
    Creation,
}

/// Diagnostics, since the last line: copies drained by the frames from
/// their event (0, 1, 2, 3-4, 5-8, more), of an entry's first copy and of
/// a later one; the most frames; stage binds' picks of a registry texture
/// with a copy queued and not drained (its first, a later one), and picks
/// in all.
#[cfg(feature = "diagnostics")]
static WAITS: [[AtomicU64; 6]; 2] = [const { [const { AtomicU64::new(0) }; 6] }; 2];
#[cfg(feature = "diagnostics")]
static WAIT_MOST: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static PICKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Diagnostics: a copy drained `frames` after its event; `later`: the
/// entry had had a drain before (a refill).
#[cfg(feature = "diagnostics")]
fn waited(frames: u64, later: bool) {
    let bucket = match frames {
        0..=2 => frames as usize,
        3..=4 => 3,
        5..=8 => 4,
        _ => 5,
    };
    WAITS[usize::from(later)][bucket].fetch_add(1, Relaxed);
    WAIT_MOST.fetch_max(frames, Relaxed);
}

/// Diagnostics: a stage bind reads `view` (`crate::draw` `readable`): if
/// it is a registry texture with a copy queued and not drained, counted
/// (the copy goes ahead of the submission the bind's list is in, so the
/// draw reads it; what the count shows is how often a draw is recorded
/// between an event and its drain).
#[cfg(feature = "diagnostics")]
pub(crate) fn picked(view: &View) {
    let View::Placed(false, resource, desc) = view else { return };
    if resource[0] == BUFFER {
        return;
    }
    let key = crate::resource::placed_desc_key(resource);
    let Some((ready, queued)) = with_registry(|r| {
        r.entries.get(&address(desc)).filter(|e| e.key == key).map(|e| {
            drawn(view, e);
            (e.hosted.ready(), e.hosted.queued.load(Relaxed))
        })
    }) else {
        return;
    };
    PICKS[2].fetch_add(1, Relaxed);
    if queued > 0 {
        PICKS[usize::from(ready)].fetch_add(1, Relaxed);
    }
}

#[cfg(feature = "diagnostics")]
fn waits_report(frames: f64) {
    let w = WAITS.each_ref().map(|k| k.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames));
    let most = WAIT_MOST.swap(0, Relaxed);
    let picks = PICKS.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames);
    let row = |k: &[f64; 6]| format!("{:.1}/{:.1}/{:.1}/{:.1}/{:.1}/{:.1}", k[0], k[1], k[2], k[3], k[4], k[5]);
    tracing::debug!(
        "  texture events' copies per frame by frames from the event to the drain (0/1/2/3-4/5-8/more): an entry's \
         first {}, a later one {}; the most {most} frames; stage binds' picks of a registry texture {:.1}, of them \
         with a copy queued and not drained: its first {:.1}, a later one {:.1}",
        row(&w[0]),
        row(&w[1]),
        picks[2],
        picks[0],
        picks[1],
    );
}

/// Diagnostics: whether the registry's entry for `view` (at its address,
/// of its description) has had its first copy drained; `None`: no such
/// entry. Counts nothing, unlike [`lookup`].
#[cfg(feature = "diagnostics")]
pub(crate) fn peek_ready(view: &View) -> Option<bool> {
    let View::Placed(false, resource, desc) = view else { return None };
    let key = crate::resource::placed_desc_key(resource);
    with_registry(|r| {
        let at = address(desc);
        r.entries.get(&at).or_else(|| first_waiting(r, at, true)).filter(|e| e.key == key).map(|e| e.hosted.ready())
    })
}

/// The host texture and view description for a record of the registry's
/// (`View::Placed`): the entry's at the view's address if it has the
/// view's description, with the view's levels moved to the host texture's
/// and clamped to the levels it holds. Else why not (counted): no entry, one
/// of another description, no memory (address 0, not counted here), a mip
/// handle with no texture yet.
///
/// Views a list owns (`crate::descriptor::host` `make`: staged views, a
/// list's single slots) are made as the list is recorded, before the
/// submission that runs it takes the queued ops (its lists are recorded
/// before `Host::submit` is called with them, and their steps run there
/// before the drain): a mip handle's first texture that no drain has sent
/// is found too, as main finds it as the entry from its exchange on, since
/// its copies go ahead of every list recorded after the exchange (review
/// r4 of #83b, S1). Title slots, which lists already sent read, are made
/// by [`hold`].
pub(crate) fn lookup(view: &View) -> Result<(Arc<Hosted>, [u32; 10]), Miss> {
    let found = with_registry(|r| find(r, view, true));
    if found.waiting {
        add(FIRST_LIST_VIEWS, 1);
    }
    found.take()
}

/// What the registry has for a record ([`find`]): the texture and the view
/// words, or why none; counted when a slot or a view is made from it
/// ([`Found::take`]), not when it is only judged ([`hold`]).
pub(crate) struct Found {
    texture: Result<(Arc<Hosted>, [u32; 10]), Miss>,
    /// The count a miss adds to.
    miss: Option<usize>,
    /// The view's first level is not the entry's.
    clamped: bool,
    /// Found a mip handle's first texture waiting for its drain, with no
    /// entry ([`first_waiting`]).
    waiting: bool,
}

impl Found {
    fn none(miss: Miss, count: Option<usize>) -> Found {
        Found { texture: Err(miss), miss: count, clamped: false, waiting: false }
    }

    /// The texture and the view words, counted.
    pub(crate) fn take(self) -> Result<(Arc<Hosted>, [u32; 10]), Miss> {
        if self.clamped {
            add(CLAMPED, 1);
        }
        if let Some(count) = self.miss {
            add(count, 1);
        }
        self.texture
    }
}

/// [`lookup`], in the registry as it stands under its lock: the entry, or
/// with none a mip handle's first texture waiting for its drain
/// ([`first_waiting`]; one no drain has sent only if `unsent`).
fn find(r: &Registry, view: &View, unsent: bool) -> Found {
    let View::Placed(false, resource, desc) = view else { return Found::none(Miss::Other, None) };
    let address = address(desc);
    if address == 0 {
        return Found::none(Miss::NoMemory, None);
    }
    let key = crate::resource::placed_desc_key(resource);
    let entry = r.entries.get(&address);
    let waiting = entry.is_none();
    let e = match entry.or_else(|| first_waiting(r, address, unsent)) {
        Some(e) if e.key == key => e,
        Some(_) => return Found::none(Miss::Other, Some(NO_TEXTURE_OTHER)),
        None if crate::mips::is_handle(address) => return Found::none(Miss::Creation, Some(CREATION_NULL)),
        None => return Found::none(Miss::NoEntry, Some(NO_TEXTURE_NONE)),
    };
    let clamped = e.first != crate::resource::first_mip(desc);
    let Ok(mut words) = <[u32; 10]>::try_from(&desc[..10]) else {
        return Found { texture: Err(Miss::Other), miss: None, clamped, waiting: false };
    };
    let held = shown_from(
        e.shape.held,
        e.hosted.present.load(Relaxed),
        e.shape.base + e.shape.levels,
    );
    // (A view of no texture is left as it was where the texture holds all
    // its levels.)
    if held > 0 && !from_level(&mut words, e.shape.base, held, e.shape.levels) && e.shape.held > 0 {
        return Found { texture: Err(Miss::Other), miss: Some(NO_TEXTURE_OTHER), clamped, waiting: false };
    }
    Found { texture: Ok((e.hosted.clone(), words)), miss: None, clamped, waiting }
}

/// A mip handle's first texture exchanged while it has no entry, waiting
/// for the drain that sends it ([`handle_shows`]): the first of those
/// waiting, which main has as the entry from its exchange on (the later
/// ones wait behind it there too, review r4 of #83b, S2); one no drain has
/// sent only if `unsent`. A texture shared with another handle and sent for
/// it is sent before this handle's own drain; one a drain sent some pieces
/// of ([`Hosted::drained`]) is not sent until the drain that takes its
/// exchange, after its last upload ([`Hosted::is_sent`], review r5, H1).
fn first_waiting(r: &Registry, address: u64, unsent: bool) -> Option<&Entry> {
    if r.waiting.is_empty() {
        return None;
    }
    r.waiting.get(&address)?.first().filter(|e| unsent || e.hosted.is_sent())
}

/// Moves a texture view's levels (description words) to a host texture
/// whose level 0 is the title's level `base`, which has `levels` levels and
/// was filled from title level `held` on: the most detailed level and the
/// level count, clamped to the levels filled, and the minimum level clamp.
/// False for a view that is not of a texture.
fn from_level(w: &mut [u32; 10], base: u32, held: u32, levels: u32) -> bool {
    // Where the minimum level clamp is, by view dimension (1D, 1D array,
    // 2D, 2D array, 3D, cube, cube array); the most detailed level and the
    // level count are words 4 and 5 in all of them.
    let clamp_at = match w[1] {
        2 | 8 | 9 => 6,
        3 | 10 => 8,
        4 => 7,
        5 => 9,
        _ => return false,
    };
    let levels = levels.max(1);
    let (first, count) = (w[4], w[5]);
    let host_first = first.max(held).saturating_sub(base).min(levels - 1);
    w[5] = if count == u32::MAX {
        u32::MAX
    } else {
        first.saturating_add(count).saturating_sub(base).saturating_sub(host_first).clamp(1, levels - host_first)
    };
    w[4] = host_first;
    let clamp = f32::from_bits(w[clamp_at]);
    w[clamp_at] = (clamp - base as f32).max(0.0).to_bits();
    true
}

/// The title slot at `handle`, noted by [`hold`] as showing the texture it
/// judged, was not made of it (the host had no memory for it, or the view
/// does not fit it): it reads null and shows no texture of the registry.
pub(crate) fn unshown(handle: u64) {
    with_registry(|r| r.forget_slot(handle));
}

/// The title slot at `handle` shows no texture of the registry any more.
pub(crate) fn not_shown(handle: u64) {
    with_registry(|r| {
        r.forget_slot(handle);
        r.unborn_forget(handle);
    });
    hold_over(handle);
}

/// The record at `handle` names a view that is not the registry's, or none:
/// a hold of the slot for a registry texture is over, and a slot noted
/// null for a mip handle ([`Registry::unborn`]) is not the handle's any
/// more (`crate::descriptor::host` `make_from`: a buffer view written over
/// a slot made from nothing, a record that names no view).
pub(crate) fn not_held(handle: u64) {
    if noted(handle).load(Relaxed) > 0 {
        with_registry(|r| r.unborn_forget(handle));
    }
    hold_over(handle);
}

/// A hold of the slot at `handle` for a registry texture is over: the
/// record names another view, or none.
fn hold_over(handle: u64) {
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_OTHER_VIEW);
    }
}

/// The view a title slot's host slot was made from, when it shows a
/// texture of the registry: the view's address, its resource description
/// key and its view description words.
struct Shown {
    address: u64,
    key: [u32; 14],
    view: [u32; 10],
}

/// What a slot showed when its host slot is to be made from a record of the
/// registry ([`hold`]): the texture it is to show (a refill, or a copy of a
/// record of the same entry); nothing of the registry (never made, made
/// null, a creation view's null, a view that is not the registry's); a
/// texture of the registry, but the record is not the slot's own (copied
/// into it) and does not name the mip handle the slot shows; another texture (another dimension, format, slices or
/// description); the same texture at the same address (at other levels: an
/// in-place swap or drop; at the same levels: dropped and loaded again, or
/// released and placed again, since the slot was made), at another address
/// (a fresh range).
const SHOWED_SAME: usize = 0;
const SHOWED_NOTHING: usize = 1;
const SHOWED_COPIED: usize = 2;
const SHOWED_OTHER: usize = 3;
const SHOWED_IN_PLACE: usize = 4;
const SHOWED_MOVED: usize = 5;
#[cfg(feature = "diagnostics")]
const SHOWED: usize = 6;

/// Why a hold ended without its flip: the slot shows nothing of the
/// registry now (made null since; made from its record at once); its record is copied or of
/// another texture now; its record names a view that is not the registry's,
/// or none; the texture it waited for left the registry; its record names
/// again the view the slot shows (written back); the drain's making of a due
/// slot found it still held (no shader-visible heap at the handle: none of
/// the others, so 0).
const GAVE_UP_NOTHING: usize = 0;
const GAVE_UP_OTHER: usize = 1;
const GAVE_UP_OTHER_VIEW: usize = 2;
const GAVE_UP_NO_TEXTURE: usize = 3;
const GAVE_UP_REVERTED: usize = 4;
const GAVE_UP_NOT_MADE: usize = 5;

/// A title slot whose host slot keeps showing the texture it showed
/// ([`hold`]).
struct Held {
    /// The record it is held from (the key `crate::descriptor::host`'s
    /// `made` has for it) and the texture that record shows.
    key: u64,
    hosted: Arc<Hosted>,
    /// Submissions started and the frame when the hold began.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    started: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    /// The drain is making it now ([`due`]).
    due: bool,
    /// It showed nothing when the hold began: its making once the copy
    /// runs first is its flip, as the others' is.
    nothing: bool,
    /// Held for a mip handle's first texture that no drain had sent, on a
    /// slot that is made of it at once once sent (it showed another
    /// texture, or a record copied in): due at the drain that sends it,
    /// not once its copy runs before every reader ([`hold`]).
    at_drain: bool,
}

impl Held {
    /// Whether the drain makes it now ([`due`]): its texture left the
    /// registry; or it was sent, for a hold until its drain; else its copy
    /// runs before every list that can read the slot.
    fn is_due(&self) -> bool {
        self.hosted.left.load(Relaxed)
            || if self.at_drain { self.hosted.is_sent() } else { self.hosted.copied_before_any_reader() }
    }

    /// Counted as a flip.
    fn flipped(&self) {
        add(FLIPS, 1);
        #[cfg(feature = "diagnostics")]
        {
            let subs = crate::host::started().saturating_sub(self.started);
            let frames = crate::frame::current().saturating_sub(self.frame);
            add(HELD_SUBMISSIONS, subs);
            add(HELD_FRAMES, frames);
            HELD_MOST[0].fetch_max(subs, Relaxed);
            HELD_MOST[1].fetch_max(frames, Relaxed);
        }
    }

    fn given_up(&self, why: usize) {
        add(GIVEN_UP + why, 1);
    }
}

static HELD: Mutex<BTreeMap<u64, Held>> = Mutex::new(BTreeMap::new());
/// How many [`HELD`] has: with none, a making does not take its lock.
static HOLDING: AtomicU64 = AtomicU64::new(0);
/// Diagnostics, since the last line: the most submissions and frames a
/// slot was held for.
#[cfg(feature = "diagnostics")]
static HELD_MOST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn held() -> std::sync::MutexGuard<'static, BTreeMap<u64, Held>> {
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

/// What [`hold`] decided for a making of a registry record.
pub(crate) enum Hold {
    /// The slot keeps showing what it shows.
    Keep,
    /// The slot is made from the record now, of what the registry had for
    /// it when that was decided ([`Found`]); with a texture of the registry
    /// to show, counted once it is made ([`slot_made`]).
    Make(Option<Making>, Found),
}

/// A making [`hold`] let through: what the slot showed (`SHOWED_SAME` and
/// the others), and whether a list that may run before the new texture's
/// copy was unfinished then (`early`; `Some(true)`: the copy was not sent
/// and nothing was running on the card, so no list could read the slot
/// before it).
#[derive(Clone, Copy)]
pub(crate) struct Making {
    class: usize,
    early: Option<bool>,
    /// Diagnostics (`crate::texlevels::exposed`): the slot's handle; the
    /// first submission whose lists the new texture's copy goes ahead of;
    /// for "another texture", whether the slot's old view is the new one
    /// but for its address, and its old texture still in the registry; for
    /// "nothing", what the slot was made from before; the new view's
    /// address, first level and description, and the address the slot
    /// showed.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    diag: MakingSeen,
}

#[cfg(not(feature = "diagnostics"))]
type MakingSeen = ();
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct MakingSeen {
    handle: u64,
    before_sub: u64,
    moved: Option<bool>,
    before: u8,
    address: u64,
    first: u32,
    key: [u32; 14],
    old_address: Option<u64>,
}

/// Whether a write that shows `new` in a slot now comes before every list
/// that can read the slot is ordered after its copy: `None` if not; else
/// whether nothing runs on the card (the copy not sent yet, every
/// submission started has finished).
fn exposure(new: &Hosted) -> Option<bool> {
    (!new.copied_before_any_reader()).then(|| crate::host::finished() >= crate::host::started())
}

/// Counts a write that came while a list could run before the copy (a
/// making or a hold begun), apart when nothing ran.
fn exposed(class: usize, early: Option<bool>) {
    match early {
        Some(false) => add(EXPOSED + class, 1),
        Some(true) => add(IDLE + class, 1),
        None => {}
    }
}

/// A making [`hold`] let through made the slot from a texture of the
/// registry (`crate::descriptor::host` `HostHeap::mirror`): counted, once.
pub(crate) fn slot_made(m: Making) {
    add(SLOT_MADE + m.class, 1);
    exposed(m.class, m.early);
    #[cfg(feature = "diagnostics")]
    if m.early == Some(false) && m.class != SHOWED_SAME {
        let d = m.diag;
        let in_flight = crate::texlevels::in_flight(d.handle, d.before_sub);
        let name = || {
            let (width, height, slices, mips, format) = crate::resource::ResourceDesc::brief_of(&d.key);
            format!(
                "{:#x} first level {} of {width}x{height}x{slices} format {format} levels {mips}; the slot showed {}",
                d.address,
                d.first,
                d.old_address.map_or("nothing of the registry".to_owned(), |a| format!("a texture at {a:#x}")),
            )
        };
        crate::texlevels::exposed(m.class, false, d.moved, d.before, in_flight, name);
    }
}

/// Diagnostics: the first submission whose lists `new`'s copy goes ahead
/// of: its drain's, or the next one if it has not been drained.
#[cfg(feature = "diagnostics")]
fn copy_before(new: &Hosted) -> u64 {
    match new.sent.load(Relaxed) {
        0 => crate::host::started() + 1,
        sent => sent,
    }
}

/// Whether a slot's view `old` (its resource description key and view
/// words) is `new` but for its address: the same description and view
/// (dimension, format, slices, first level). A fresh range's swap-in names
/// the texture so: a fresh -> fresh load's swap-in view the previous level
/// count over the new range, a fresh -> in-place load's at the new base, a
/// drop to fresh's the submit view's levels over the new range; the old
/// memory stays mapped until the release view two frames on.
/// At the same address it is the view the slot shows, written again
/// for a host texture made since: a drop and a load back to the levels
/// shown, both before the slot was made from the drop's record (the title
/// swaps one texture twice in a frame), or before the drop's
/// hold ended.
fn same_but_place(old_key: &[u32; 14], old: &[u32; 10], new_key: &[u32; 14], new: &[u32; 16]) -> bool {
    // The dimensions [`same_texture`] takes: 2D, 2D array, 3D, cube, cube
    // array.
    old_key == new_key
        && old[0] == new[0]
        && old[1] == new[1]
        && matches!(new[1], 4 | 5 | 8 | 9 | 10)
        && (!matches!(new[1], 5 | 10) || (old[6], old[7]) == (new[6], new[7]))
        && crate::resource::first_mip(old) == crate::resource::first_mip(new)
}

/// Whether the host slot of the title slot at `handle`, about to be made
/// from the record `key` naming `view` (a record of the registry's,
/// [`takes`]), keeps showing what it shows instead (`crate::descriptor::
/// host` `HostHeap::mirror`, every path that makes a slot: the drain's,
/// a bind's (`for_draw`), a copy's).
///
/// The host writes a slot from the CPU, and the root signatures declare
/// their tables' descriptors volatile: a list reads the slot when it runs.
/// A list of a submission sent before the copy into the new texture can run
/// after the write and before the copy: it would read the new texture
/// unfilled and in the copy state. Such a write waits while the slot shows
/// the same texture at other levels, or at the same levels at another
/// address or in a host texture made since (the title's own slot rewritten
/// by a mip swap-in or drop, a fresh range's swap-in, a drop and a load
/// back, [`same_but_place`]), which every list can read:
/// the slot is held on it
/// until the new texture's copy is on the queue and every submission sent
/// before it has finished ([`Hosted`]'s `sent`); then the drain makes it
/// ([`due`]). A slot that showed nothing is held as it is in the same way:
/// the title's lists sent before the write do not bind it, but a program
/// that picks its textures by index reads whatever slot its data names, and
/// no list's binds show which. The new texture is a piece of a heap that
/// stays (`crate::texheap`) and holds what the texture before it held, so
/// read before its copy it shows that texture's texels: seen by the user as
/// textures flashing garbage where they load in, in a driven run with
/// nothing kept and the heaps not growing (`crate::cardmem`), 1.8 such
/// makings a frame, and not with them held. A slot that showed another
/// texture, or a record copied into it, is made at once, as the console's
/// write is: a slot of another texture is the title's to reuse once no list
/// reads it, and every list sent after the write is ordered after the copy.
///
/// A record at the mip handle the slot shows (`crate::mips`) is not such a
/// write, whoever wrote it: a handle names one texture, so the slot shows
/// that texture at another residency, and it is held as the title's own
/// slot is. The layer makes every slot showing a handle again when the
/// handle's texture is exchanged (`Host::mips_send`), the copied entries of
/// the title's tables among them (`crate::descriptor` `copy_simple`), from
/// records the title did not write then: lists sent before read those slots,
/// and made at once they read the new texture before the copy of the levels
/// it keeps.
///
/// What a slot shows includes a texture whose memory the title released
/// since ([`linger`]): the console's slot names that memory until this
/// write. A record with no texture yet (a creation view's) leaves such a
/// slot as it is. A slot the title freed since shows nothing
/// ([`slot_freed`]): the record written there next is another view's, and
/// is made as from nothing. (Until the title's pool has the slot back its
/// host slot keeps what it showed at the free: [`freed_held`], asked before
/// this.)
///
/// A mip handle's first texture that no drain has sent ([`handle_shows`]:
/// no entry, it waits; the first of those waiting) is judged here as the
/// entry it is from its exchange on main, and a title slot is never made of
/// it before that drain: what main holds is held the same way; what main
/// makes at once (the slot showed another texture, or a record copied in)
/// is held on what it shows until the drain that sends the texture
/// ([`Held`]'s `at_drain`, [`due`]), which makes it ahead of its
/// submission's lists, after the copies: the texture is shown from that
/// submission, as on main (where lists of earlier ones read it unfilled),
/// and the slot never reads null for it (review r3 of #83b, N2). One sent
/// already (shared with another handle and sent for it) is made as an
/// entry's (review r4, S2). Views made for lists are not title slots: they
/// find the waiting texture as main does ([`lookup`], review r4, S1).
///
/// The slot is made of the texture judged here ([`Hold::Make`]'s
/// [`Found`]), read under the same lock: a mip handle's texture is
/// exchanged by a storage worker (`crate::mips` `complete`) or made the
/// entry by a drain ([`handle_sent`]), and a second reading after the
/// decision could find the next one with no hold. A mip handle's texture
/// that no drain has sent waits behind its entry and is not found here
/// ([`handle_shows`]).
///
/// A slot made is noted under that texture in the same step (by handle and
/// by address, [`Registry`]'s `by_handle`), or as showing nothing of the
/// registry when there is none. So a change of the registry comes either
/// before the judgement, which sees it, or after the note, and finds the
/// slot: an exchange of a mip handle's texture ([`handle_shows`],
/// [`handle_sent`]) makes it again ([`slots_showing`]), and a release lets
/// it linger on the texture ([`release`]), both under the lock over the
/// made keys (`crate::descriptor::host` `HostHeap::remake`,
/// `HostHeap::unmake_shown`), which the making holds until the slot is
/// written. A making that finds the texture cannot be shown takes the note
/// back ([`unshown`]).
pub(crate) fn hold(handle: u64, key: u64, view: &View, for_draw: bool) -> Hold {
    let View::Placed(false, resource, desc) = view else { return Hold::Make(None, Found::none(Miss::Other, None)) };
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().get(&handle)
        && h.key == key
        && !h.due
    {
        if for_draw {
            add(HELD_BINDS, 1);
        }
        return Hold::Keep;
    }
    let address = address(desc);
    let new_key = crate::resource::placed_desc_key(resource);
    let (texture, found) = with_registry(|r| {
        // What the slot is made of if it is made: read under the lock the
        // decision is taken under.
        let texture = find(r, view, false);
        #[cfg(test)]
        handle_publish_tests::between_reads(handle);
        // What the slot shows: a texture of the registry, or one whose
        // memory the title released since (`released`), which the slot
        // shows until it is made again or its lists have finished.
        let (showing, released) = match r.by_handle.get(&handle) {
            Some(s) => (r.by_address.get(&s.address).and_then(|v| v.iter().find(|(h, _)| *h == handle)).map(|(_, old)| (s, old)), false),
            None => (r.lingering.get(&handle).map(|(s, old)| (s, old)), true),
        };
        // The entry, or a first texture waiting that a drain sent already
        // (shared with another handle, sent for it: [`first_waiting`]),
        // as `find` read it: one judgement reads whether it was sent once,
        // which a drain sets with no lock (review r5 of #83b, M1).
        let entry = match r.entries.get(&address) {
            Some(e) => (e.key == new_key).then(|| e.hosted.clone()),
            None => match &texture.texture {
                Ok((hosted, _)) if texture.waiting => Some(hosted.clone()),
                _ => None,
            },
        };
        // A mip handle's first texture, which no drain has sent: no entry
        // yet, it waits ([`handle_shows`]). Judged as the entry it is from
        // its exchange on main (review r3 of #83b, N2; the first of those
        // waiting, as there, review r4 S2), and never made now.
        let first = match (&entry, &texture.texture) {
            (None, Err(Miss::Creation)) => {
                first_waiting(r, address, true).filter(|e| e.key == new_key).map(|e| e.hosted.clone())
            }
            _ => None,
        };
        let waits = first.is_some();
        let Some(new) = entry.or(first) else {
            let released = released && showing.is_some();
            // (Kept on the released texture; else made null.)
            if !released {
                r.show(handle, view, &texture);
            }
            // A mip handle's view before its texture (none exchanged yet,
            // or one of another description waits: [`handle_shows`]):
            // made again by the drain that sends one.
            if matches!(texture.texture, Err(Miss::Creation)) {
                r.unborn_note(address, handle);
            }
            return (texture, Err(released));
        };
        let own = r.written.get(&handle) == Some(&key);
        // The record names the mip handle the slot shows: the same texture
        // by its name, the slot's own record or not.
        let same_mip_handle = |s: &Shown| s.address == address && crate::mips::is_handle(address);
        let class = match showing {
            None => SHOWED_NOTHING,
            Some((_, old)) if Arc::ptr_eq(old, &new) => SHOWED_SAME,
            Some((s, _)) if !own && !same_mip_handle(s) => SHOWED_COPIED,
            Some((s, _)) if same_texture(&s.key, &s.view, &new_key, desc) => {
                if s.address == address { SHOWED_IN_PLACE } else { SHOWED_MOVED }
            }
            // (At the same address too: the texture's levels dropped and
            // loaded again, or its memory released and given out again for
            // the same view, since the slot was made. The record names the
            // view the slot shows, of a host texture made since and not
            // filled yet.)
            Some((s, _)) if same_but_place(&s.key, &s.view, &new_key, desc) => {
                if s.address == address { SHOWED_IN_PLACE } else { SHOWED_MOVED }
            }
            Some(_) => SHOWED_OTHER,
        };
        if released && showing.is_some() {
            add(LINGER_MADE + usize::from(matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED)), 1);
        }
        // Judged on the entry's texture while a newer one of the handle
        // waits for the drain that sends it ([`handle_shows`]).
        #[cfg(feature = "diagnostics")]
        if !waits && !r.waiting.is_empty() && r.waiting.contains_key(&address) {
            add(HANDLE_MADE_WAITING, 1);
        }
        // The same texture at two residencies, a volume's ([`same_texture`]).
        if desc[1] == 8 && matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED) {
            add(VOLUME_SAME, 1);
        }
        #[cfg(feature = "diagnostics")]
        let diag = {
            let shown = showing.map(|(s, _)| s);
            let moved = matches!(class, SHOWED_OTHER | SHOWED_MOVED).then_some(shown).flatten().and_then(|s| {
                (s.address != address && same_but_place(&s.key, &s.view, &new_key, desc)).then(|| {
                    r.entries.get(&s.address).is_some_and(|e| showing.is_some_and(|(_, o)| Arc::ptr_eq(o, &e.hosted)))
                })
            });
            MakingSeen {
                handle,
                before_sub: copy_before(&new),
                moved,
                before: if own { crate::texlevels::BEFORE_OWN } else { crate::texlevels::BEFORE_COPIED },
                address,
                first: crate::resource::first_mip(desc),
                key: new_key,
                old_address: shown.map(|s| s.address),
            }
        };
        #[cfg(not(feature = "diagnostics"))]
        let diag = ();
        // Held on what it shows (below), or made of `texture` and noted so.
        let early = if class == SHOWED_SAME { None } else { exposure(&new) };
        let keep = early.is_some() && matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED | SHOWED_NOTHING);
        // A first texture not sent: a slot main made of it at once (it
        // showed another texture, or a record copied in) is held on what
        // it shows until the drain that sends it, which makes it, so it
        // shows the texture from that drain's submission, as on main; the
        // others are held as main holds them (rows 2 and 3 of the r3
        // review's table).
        let at_drain = waits && !keep;
        if waits {
            add(FIRST_HELD + class, 1);
            // (Noted null for another handle before: held for this one now,
            // review r4's first nit.)
            r.unborn_forget(handle);
        } else if !keep {
            r.show(handle, view, &texture);
        }
        (texture, Ok((new, class, early, keep || waits, at_drain, diag)))
    });
    let mut held = if HOLDING.load(Relaxed) > 0 { Some(held()) } else { None };
    let (new, class, early, keep, at_drain, diag) = match found {
        Ok(found) => found,
        Err(released) => {
            // No texture to show: the making reads null (and counts why),
            // unless the slot shows a released texture: then it keeps it,
            // as the console's slot names memory with nothing loaded yet,
            // until its lists have finished ([`linger`]) or a record with
            // a texture comes.
            if let Some(h) = held.as_mut().and_then(|h| h.remove(&handle)) {
                HOLDING.fetch_sub(1, Relaxed);
                h.given_up(GAVE_UP_NO_TEXTURE);
            }
            if released {
                add(LINGER_KEPT, 1);
                return Hold::Keep;
            }
            return Hold::Make(None, texture);
        }
    };
    if keep {
        let guard = held.get_or_insert_with(self::held);
        let begun = hold_noted(guard, handle, key, new.clone(), class, at_drain);
        // Held until the drain that sends the texture, noted after the
        // registry's lock (not under it, review r4's third nit): the drain
        // sets it sent, makes it the entry, then asks the held slots due
        // under this lock ([`due`]). Sent by now, that drain may have asked
        // before this hold was there: judged again here, as it would be.
        if at_drain && new.is_sent() {
            if let Some(h) = guard.get_mut(&handle) {
                h.due = true;
            }
            drop(held);
            return hold(handle, key, view, for_draw);
        }
        // (Held until its drain: counted as the slot is made then.)
        if begun && !at_drain {
            exposed(class, early);
            #[cfg(feature = "diagnostics")]
            if early == Some(false) {
                let in_flight = crate::texlevels::in_flight(handle, diag.before_sub);
                crate::texlevels::exposed(class, true, diag.moved, 0, in_flight, String::new);
            }
        }
        if for_draw {
            add(HELD_BINDS, 1);
        }
        return Hold::Keep;
    }
    if let Some(h) = held.as_mut().and_then(|h| h.remove(&handle)) {
        HOLDING.fetch_sub(1, Relaxed);
        match class {
            // Held until the drain that sent its first texture, and made by
            // it: counted, and whether a submission before it still ran.
            _ if h.at_drain && h.due => {
                h.flipped();
                add(FIRST_AT_DRAIN, 1);
                if early.is_some() {
                    add(FIRST_AT_DRAIN_RUNNING, 1);
                }
            }
            SHOWED_IN_PLACE | SHOWED_MOVED => h.flipped(),
            SHOWED_NOTHING if h.nothing => h.flipped(),
            SHOWED_NOTHING => h.given_up(GAVE_UP_NOTHING),
            // (The same texture: a later record names what it waited for.)
            SHOWED_SAME => h.flipped(),
            _ => h.given_up(GAVE_UP_OTHER),
        }
    }
    // (Expected 0: a title slot made of a first texture no drain has sent,
    // review r5 of #83b.)
    #[cfg(feature = "diagnostics")]
    if texture.waiting && matches!(&texture.texture, Ok((h, _)) if !h.is_sent()) {
        add(FIRST_MADE_UNSENT, 1);
    }
    Hold::Make(Some(Making { class, early, diag }), texture)
}

/// [`hold`]: the slot at `handle` is held on what it shows for the record
/// `key` of `new` (judged `class`; until its drain, `at_drain`), a hold
/// begun (true) or renewed.
fn hold_noted(
    held: &mut BTreeMap<u64, Held>, handle: u64, key: u64, new: Arc<Hosted>, class: usize, at_drain: bool,
) -> bool {
    match held.get_mut(&handle) {
        Some(h) => {
            if !Arc::ptr_eq(&h.hosted, &new) {
                add(HELD_NEWER, 1);
            }
            (h.key, h.hosted, h.due, h.at_drain) = (key, new, false, at_drain);
            h.nothing &= class == SHOWED_NOTHING;
            false
        }
        None => {
            held.insert(
                handle,
                Held {
                    key,
                    hosted: new,
                    started: crate::host::started(),
                    frame: crate::frame::current(),
                    due: false,
                    nothing: class == SHOWED_NOTHING,
                    at_drain,
                },
            );
            HOLDING.fetch_add(1, Relaxed);
            true
        }
    }
}

/// Whether a slot's view `old` (its resource description key and view
/// words) and the view `new` written there are one texture at two
/// residencies: the same view dimension (2D, 2D array, 3D, cube, cube
/// array), format and slices; the same resource description, or one with
/// its levels shifted (a cube's rewrite passes the description shifted right
/// by the first level); other levels shown. Of
/// the title's own slot, such a pair is a mip swap-in or drop: a slot the
/// title frees and gives to another texture of the same description shows
/// nothing from the free on ([`slot_freed`]), and is not compared.
///
/// The dimensions are those the title's level rewrite writes
/// (`desc_rewrite_texture_srv_mip_range`, and the layer's `rewrite_view`
/// in its place: 2D, 2D array, 3D, cube), with the cube array. A volume's
/// depth is in the slices' half-word of the description, which a shifted
/// description halves: a volume is the same texture only with its
/// description unshifted. No rewrite writes a 1D view, and the level a 1D
/// view shows is not read (`crate::resource::first_mip`): 1D views are not
/// compared.
fn same_texture(old_key: &[u32; 14], old: &[u32; 10], new_key: &[u32; 14], new: &[u32; 16]) -> bool {
    let dimension = new[1];
    if old[0] != new[0] || old[1] != dimension || !matches!(dimension, 4 | 5 | 8 | 9 | 10) {
        return false;
    }
    // Arrays: the first slice (face) and the count.
    if matches!(dimension, 5 | 10) && (old[6], old[7]) != (new[6], new[7]) {
        return false;
    }
    // The description's words but size and levels: dimension, alignment,
    // format, samples, layout, flags; slices (the low half of word 7).
    if [0, 2, 3, 8, 9, 10, 11, 12].iter().any(|&i| old_key[i] != new_key[i]) || old_key[7] & 0xFFFF != new_key[7] & 0xFFFF {
        return false;
    }
    if old_key == new_key {
        return crate::resource::first_mip(old) != crate::resource::first_mip(new);
    }
    let (old_levels, new_levels) = (old_key[7] >> 16, new_key[7] >> 16);
    let (big, small, shift) = if old_levels > new_levels {
        (old_key, new_key, old_levels - new_levels)
    } else {
        (new_key, old_key, new_levels.saturating_sub(old_levels))
    };
    // Width (word 4; word 5 its high half) and height (word 6).
    (1..16).contains(&shift)
        && big[5] == 0
        && small[5] == 0
        && (big[4] >> shift).max(1) == small[4]
        && (big[6] >> shift).max(1) == small[6]
}

/// The held slots whose texture's copy now runs before every list that can
/// read them (or was sent, for those held until their drain), or whose
/// texture left the registry, marked due: the drain
/// makes each again (`Host::texture_send`, at every submission), and
/// [`hold`] decides it from its record.
pub(crate) fn due() -> Vec<u64> {
    let mut due = Vec::new();
    if HOLDING.load(Relaxed) > 0 {
        let mut held = held();
        due.extend(held.iter_mut().filter(|(_, h)| h.is_due()).map(|(&handle, h)| {
            h.due = true;
            handle
        }));
    }
    due
}

/// Slots that show a texture whose memory the title released: the
/// submission whose lists were the last sent when the drain heard of it,
/// the frame then, the slot and the texture.
static LINGER: Mutex<Vec<(u64, u64, u64, Arc<Hosted>)>> = Mutex::new(Vec::new());
static LINGERING: AtomicU64 = AtomicU64::new(0);
static LINGER_NEXT_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

/// Frames a slot keeps a released texture: the title's own wait between a
/// range's last view and its free (`g_frame_render_counter + 2`).
const LINGER_FRAMES: u64 = 2;

/// The slot at `handle` shows `hosted`, whose memory the title released
/// (the drain ahead of submission `number`, `Host::texture_drain`). The
/// console's slot goes on naming that memory until the title writes the
/// slot again, and a list that picks the slot by index reads the old
/// texture till then. So the host slot keeps the texture (the layer's own
/// copy): until it is made from a record ([`hold`] takes the released
/// texture for what the slot shows, and a record of the same texture is
/// held on it until its copy runs before every reader), or else until
/// submission `number` and every one before it have finished and
/// [`LINGER_FRAMES`] frames have gone by ([`lingered`]).
#[allow(dead_code)]
pub(crate) fn linger(handle: u64, hosted: Arc<Hosted>, number: u64) {
    add(LINGER_BEGUN, 1);
    let frame = crate::frame::current();
    let mut all = LINGER.lock().unwrap_or_else(|e| e.into_inner());
    all.push((number, frame, handle, hosted));
    LINGER_NEXT_FRAME.fetch_min(frame + LINGER_FRAMES, std::sync::atomic::Ordering::AcqRel);
    LINGERING.fetch_add(1, Relaxed);
}

/// Batched [`linger`] for all unbinds in one drain, taking `LINGER` once.
pub(crate) fn linger_batch(unbind: Vec<(u64, Arc<Hosted>)>, number: u64) {
    if unbind.is_empty() {
        return;
    }
    let count = unbind.len() as u64;
    add(LINGER_BEGUN, count);
    let frame = crate::frame::current();
    let mut all = LINGER.lock().unwrap_or_else(|e| e.into_inner());
    all.reserve(unbind.len());
    for (handle, hosted) in unbind {
        all.push((number, frame, handle, hosted));
    }
    LINGER_NEXT_FRAME.fetch_min(frame + LINGER_FRAMES, std::sync::atomic::Ordering::AcqRel);
    LINGERING.fetch_add(count, Relaxed);
}

/// The slots of [`linger`] whose time is over (`finished`: the last
/// submission finished), with the texture each showed: the drain makes
/// each null if it still shows it and its linger is still over then
/// ([`linger_over`]). One held on its released texture stays
/// until its hold ends (the flip makes it), and so does one the title freed
/// until `crate::slotfree` gives it back ([`slot_returning`] makes it); one
/// made from a record since is not among them.
pub(crate) fn lingered(finished: u64) -> Vec<(u64, Arc<Hosted>)> {
    if LINGERING.load(Relaxed) == 0 {
        return Vec::new();
    }
    let frame = crate::frame::current();
    if frame < LINGER_NEXT_FRAME.load(std::sync::atomic::Ordering::Acquire) {
        return Vec::new();
    }
    let holding = (HOLDING.load(Relaxed) > 0).then(held);
    let mut over = Vec::new();
    {
        let mut all = LINGER.lock().unwrap_or_else(|e| e.into_inner());
        // A freed slot held on it stays until its hold ends ([`freed_held`]).
        let freed_holding = (FREED_COUNT.load(Relaxed) > 0).then(freed);
        let freed_held = |handle: &u64| freed_holding.as_ref().is_some_and(|f| f.contains_key(handle));
        let mut next_frame = u64::MAX;
        let mut i = 0;
        while i < all.len() {
            let (number, since, handle, _) = &all[i];
            if *number <= finished
                && since + LINGER_FRAMES <= frame
                && !holding.as_ref().is_some_and(|h| h.contains_key(handle))
                && !freed_held(handle)
            {
                let (_, _, handle, hosted) = all.swap_remove(i);
                over.push((handle, hosted));
            } else {
                next_frame = next_frame.min(*since + LINGER_FRAMES);
                i += 1;
            }
        }
        LINGER_NEXT_FRAME.store(next_frame, std::sync::atomic::Ordering::Release);
    }
    drop(holding);
    if over.is_empty() {
        return over;
    }
    LINGERING.fetch_sub(over.len() as u64, Relaxed);
    with_registry(|r| {
        over.retain(|(handle, hosted)| {
            if r.lingering.get(handle).is_some_and(|(_, h)| Arc::ptr_eq(h, hosted)) {
                r.lingering.remove(handle);
            }
            // One made again since shows what the registry records for it:
            // another texture, or this one again (a slot freed and given to
            // another view of a texture still loaded, [`slot_freed`]).
            !r.by_handle.contains_key(handle)
        });
    });
    over
}

/// Whether the linger of the slot at `handle`, over by [`lingered`], is
/// still over: the slot is not held ([`hold`]), not held as freed
/// ([`freed_held`]), and shows no texture of the registry. [`lingered`]
/// decides with no making kept out, and the drain makes the slot null
/// later; asked again by that null under the lock every making holds over
/// its judgement (`crate::descriptor::host` `HostHeap::unmake_shown`), so a
/// hold begun or a making of a registry texture between the two keeps the
/// slot. Lock order: the registry's, then [`HELD`]'s, then [`FREED`]'s.
pub(crate) fn linger_over(handle: u64) -> bool {
    with_registry(|r| {
        !r.by_handle.contains_key(&handle)
            && !(HOLDING.load(Relaxed) > 0 && held().contains_key(&handle))
            && !(FREED_COUNT.load(Relaxed) > 0 && freed().contains_key(&handle))
    })
}

/// A making of the slot at `handle` off a bind found its record as the slot
/// was made (`crate::descriptor::host` `HostHeap::mirror`): the title wrote
/// back the view the slot shows, and a hold of the slot for another record
/// is over.
pub(crate) fn record_as_made(handle: u64) {
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_REVERTED);
    }
}

/// After the drain made the due slot at `handle` again: one still due was
/// not made (no shader-visible heap has the handle: every other making
/// ends the hold), and the hold is given up.
pub(crate) fn tried(handle: u64) {
    let mut held = held();
    if held.get(&handle).is_some_and(|h| h.due)
        && let Some(h) = held.remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_NOT_MADE);
    }
}

/// Diagnostics: the drain's makings of due slots took `us`.
pub(crate) fn flips_took(_us: u64) {
    add(FLIP_US, _us);
}

/// The title gave the placed chunk `[start, start + len)` (window-B
/// address) back to the pager (`crate::streamed::released`).
pub(crate) fn released(start: usize, len: usize) {
    let _ = release(start as u64, len as u64, RELEASES);
}

/// GPU memory `[at, at + len)` of the streaming allocator's arena went
/// back (`crate::pager`: a release of GPU chunks, or the mip code's unmap).
/// Called with the allocator's lock held: this takes the lock of the
/// staged views' entries, then two locks of its own, and calls nothing
/// else.
pub fn unmapped(at: usize, len: usize) {
    let _ = release(at as u64, len as u64, UNMAPS);
}

/// The title is giving the view slot at `handle` back to its pool of
/// single views (`crate::descriptor` `view_slot_freeing`, before the free):
/// it is no texture's slot from here on. The pool gives out the slot freed
/// last, with no frame count, so
/// the record written there next is as a rule another texture's, and while
/// the title streams often one of the same description: compared with what
/// the slot showed ([`same_texture`], [`same_but_place`]) it would pass for
/// that texture at another residency. So the slot shows nothing of the
/// registry from here on, its record is no longer its own, and a hold of it
/// ([`hold`]) is over.
///
/// The title waits for no GPU work at the free itself: a streamed
/// resource's slots go once the streamer's keep-alive has run out, the
/// frames that drew it finished; a material's parameter change and the mip
/// record3 release free one with frames in flight, whose lists pick the
/// slot by an index in their data, some of them recorded after the free.
/// The console's slot names the old memory
/// for them until it is written again. So a slot that showed a texture of
/// the registry, or a released one, keeps showing it ([`freed_held`]) while
/// `crate::slotfree` keeps the slot from the title's pool, which it does
/// until those lists have run; it ends the hold just before it gives the
/// slot back ([`slot_returning`]). Where `desc_view_pool_free` is not
/// detoured this is never called.
pub(crate) fn slot_freed(handle: u64) {
    let began = crate::host::started();
    let frame = crate::frame::current();
    let showed = with_registry(|r| {
        r.written.remove(&handle);
        // (Noted null for a mip handle: not the handle's any more.)
        r.unborn_forget(handle);
        let lingering = r.lingering.get(&handle).map(|(_, hosted)| hosted.clone());
        let shows = r.by_handle.get(&handle).and_then(|s| {
            let slots = r.by_address.get(&s.address)?;
            slots.iter().find(|(h, _)| *h == handle).map(|(_, hosted)| hosted.clone())
        });
        r.forget_slot(handle);
        // (One released before is with the drain or lingers already.)
        if let Some(hosted) = &shows {
            with_queue(|q| q.unbind.push((handle, hosted.clone())));
        }
        let showed = shows.or(lingering);
        // Under the registry's lock: a making judges the slot under it too.
        let mut freed = freed();
        if freed.contains_key(&handle) {
            // Freed again while held back from the pool: the title freed
            // it twice (must be 0).
            add(FREED_RENEWED, 1);
        } else if let Some(hosted) = &showed {
            freed.insert(handle, Freed { began, frame, showed: hosted.clone() });
            FREED_COUNT.fetch_add(1, Relaxed);
            add(FREED_BEGUN, 1);
        }
        showed.is_some()
    });
    if showed {
        add(FREED_SHOWING, 1);
    }
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_OTHER_VIEW);
        add(FREED_HELD, 1);
    }
}

/// `crate::slotfree` is about to give the slot at `handle` back to the
/// title's pool: the lists that may pick it by an index from before the
/// free have run. A hold of it ([`slot_freed`]) ends, and its host slot is
/// made from its record, which names no view (null), before the texture it
/// showed is let go. After the push the pool may give the slot to a view on
/// any thread, whose making finds no hold and is made as from nothing.
pub(crate) fn slot_returning(handle: u64) {
    if FREED_COUNT.load(Relaxed) == 0 {
        return;
    }
    let Some(f) = freed().remove(&handle) else { return };
    FREED_COUNT.fetch_sub(1, Relaxed);
    add(FREED_ENDED, 1);
    #[cfg(feature = "diagnostics")]
    {
        let subs = crate::host::started().saturating_sub(f.began);
        let frames = crate::frame::current().saturating_sub(f.frame);
        add(FREED_SUBMISSIONS, subs);
        add(FREED_FRAMES, frames);
        FREED_MOST[0].fetch_max(subs, Relaxed);
        FREED_MOST[1].fetch_max(frames, Relaxed);
    }
    crate::descriptor::mirror_now(handle);
    drop(f);
}

/// A title slot the title freed ([`slot_freed`]) while it showed a texture
/// of the registry or a released one: its host slot keeps showing that
/// texture ([`freed_held`]) until `crate::slotfree` gives the slot back to
/// the title's pool ([`slot_returning`]).
struct Freed {
    /// Submissions started and the frame at the free.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    began: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    /// The texture the slot shows, kept alive while it does.
    #[allow(dead_code)]
    showed: Arc<Hosted>,
}

/// By title slot. Lock order: the registry's lock, and [`HELD`]'s and
/// [`LINGER`]'s, before this one; none of the layer's is taken under it.
static FREED: Mutex<BTreeMap<u64, Freed>> = Mutex::new(BTreeMap::new());
/// How many [`FREED`] has: with none, a making does not take its lock.
static FREED_COUNT: AtomicU64 = AtomicU64::new(0);
/// Diagnostics, since the last line: the most submissions and frames a
/// freed slot was held for.
#[cfg(feature = "diagnostics")]
static FREED_MOST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn freed() -> std::sync::MutexGuard<'static, BTreeMap<u64, Freed>> {
    FREED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the host slot of the title slot at `handle` keeps showing what
/// it showed when the title freed the slot ([`slot_freed`]), instead of
/// being made from the record there now, naming `view` (none: no view, as
/// after the free). Asked by every making that would change the slot,
/// before anything else is judged.
///
/// While the hold stands `crate::slotfree` keeps the slot from the title's
/// pool, so the record names no view and the slot is kept: lists that pick
/// it by an index from before the free may still run, and the console's
/// slot names the old memory for them. A view there would be the title's
/// write into a slot it freed (counted, must be 0): the hold ends and the
/// slot is made from it, as the console's slot shows it from the write on.
pub(crate) fn freed_held(handle: u64, view: Option<&View>, for_draw: bool) -> bool {
    if FREED_COUNT.load(Relaxed) == 0 {
        return false;
    }
    let mut all = freed();
    if !all.contains_key(&handle) {
        return false;
    }
    if view.is_some() {
        all.remove(&handle);
        FREED_COUNT.fetch_sub(1, Relaxed);
        add(FREED_WRITTEN, 1);
        return false;
    }
    if for_draw {
        add(FREED_BINDS, 1);
    }
    true
}

/// The mip handle `handle` was released (`crate::mips::release`): its
/// entry leaves, and the slots showing its texture show a released texture
/// from here on ([`linger`]).
pub(crate) fn handle_released(handle: u64) {
    let _ = release(handle, 1, HANDLE_RELEASES);
}

/// The mip handle `handle` (`crate::mips`) shows `hosted`, of `shape`, of
/// description `key` from title level `first` on, from now on (its
/// exchange, queued behind the texture's copies under the ops queue's
/// lock). `hosted` may be the entry of other handles already, or one that
/// left the registry and is kept (`crate::mips`, the kept textures): it is
/// in the registry again.
///
/// What a making finds at the handle ([`find`], [`hold`]) is the entry's
/// texture. A storage worker exchanges at any time, a drain's among them:
/// after the drain took the queued ops (`Host::mips_send`) the new
/// texture's copies go ahead of the next submission's lists, not this one's,
/// and a slot this drain made of it (a record the events wrote, a slot made
/// again, a due flip) would be read by this submission's lists unfilled and
/// in the copy state, with no hold if it showed nothing or another texture.
/// So a texture no drain has sent ([`Hosted::set_sent`]) does not replace
/// the entry: it waits behind it ([`Registry`]'s `waiting`), and makings go
/// on showing the entry's texture, whose copies are ahead of every list
/// sent from here on, until the drain that sends the new texture's copies
/// makes it the entry ([`handle_sent`]) and then the slots that show the
/// handle again ([`slots_showing`]) under [`hold`], which keeps each on the
/// old texture until the new one's copy runs before every list that can
/// read it. A making on a bind or a copy shows the older texture too: the
/// slot it writes is read by every list that names it, those of a
/// submission in its drain among them.
///
/// A handle's first texture waits too while no drain has sent it (#83b):
/// a title slot made of it before (a live slot the title gave a view of the
/// handle over another texture's, made at once by [`hold`]) would be read
/// by lists already sent, ahead of its copies. Until its drain a title
/// slot's making finds no texture at the handle ([`Miss::Creation`]);
/// [`hold`] judges it on the first waiting texture and holds the slot on
/// what it shows: until that drain, which makes it, where main made it at
/// once; as main holds it otherwise (review r3 of #83b, N2). Views made for
/// lists (staged views, a list's single slots, [`lookup`]) find the first
/// waiting texture, as main finds its entry: those lists are recorded after
/// the exchange and run after the drain that sends it (review r4, S1). A
/// slot made of a view of the handle before any texture was exchanged reads
/// null, noted ([`Registry::unborn`]) so that the drain that sends the
/// first makes the slot again.
///
/// A texture already sent (a kept one drained before) replaces the entry
/// at once, and those waiting before it are passed over. A staged view of
/// the handle is made again at its next use.
pub(crate) fn handle_shows(handle: u64, key: [u32; 14], first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>) {
    let serial = SERIAL.fetch_add(1, Relaxed);
    let frame = crate::frame::current();
    let replaced = with_registry(|r| {
        let waits = hosted.sent.load(Relaxed) == 0;
        hosted.enter();
        let entry = Entry {
            key,
            first,
            serial,
            kind: LEVELS,
            shape,
            hosted,
            hash: None,
            frame,
            #[cfg(feature = "diagnostics")]
            chain: Default::default(),
        };
        if waits {
            let waiting = r.waiting.entry(handle).or_default();
            waiting.push(entry);
            add(HANDLE_WAITED, 1);
            // The handle's first texture (no entry, none waiting before
            // it): the one views made for lists find from here on
            // ([`lookup`]), as main's entry from its exchange; a staged
            // view made before is made again.
            return waiting.len() == 1 && !r.entries.contains_key(&handle);
        }
        if let Some(old) = r.entries.insert(handle, entry) {
            old.hosted.leave();
        }
        if let Some(passed) = r.waiting.remove(&handle) {
            add(HANDLE_PASSED, passed.len() as u64);
            for e in passed {
                e.hosted.leave();
            }
        }
        true
    });
    if replaced {
        told(handle);
    }
}

/// A drain sent `hosted`'s copies ahead of its submission's lists
/// (`Host::mips_send`, after [`Hosted::set_sent`] and before it makes the
/// slots showing `handle` again): if it waits behind the handle's entry
/// ([`handle_shows`]), it is the entry from now on, and those that waited
/// before it, exchanged earlier and never shown, are passed over. One
/// that waits behind it stays, for the drain that sends it.
pub(crate) fn handle_sent(handle: u64, hosted: &Arc<Hosted>) {
    let made = with_registry(|r| {
        let Some(waiting) = r.waiting.get_mut(&handle) else { return false };
        let Some(at) = waiting.iter().position(|e| Arc::ptr_eq(&e.hosted, hosted)) else { return false };
        let mut ahead: Vec<Entry> = waiting.drain(..=at).collect();
        if waiting.is_empty() {
            r.waiting.remove(&handle);
        }
        let Some(entry) = ahead.pop() else { return false };
        add(HANDLE_PASSED, ahead.len() as u64);
        // The first waiting with no entry: the texture views made for lists
        // found from its exchange on ([`lookup`]), told then
        // ([`handle_shows`]); not told again (review r5 of #83b, N2).
        let found_already = ahead.is_empty() && !r.entries.contains_key(&handle);
        for e in ahead {
            e.hosted.leave();
        }
        // (The handle's entry leaves only at its release, which takes
        // those waiting with it. None yet: this is its first.)
        if let Some(old) = r.entries.insert(handle, entry) {
            old.hosted.leave();
        }
        add(HANDLE_SENT, 1);
        !found_already
    });
    if made {
        told(handle);
    }
}

/// The title slots whose host slot shows a texture of the entry at
/// `address` (a mip handle's, `crate::mips`), and those made null from a
/// view of it before it had a texture ([`Registry::unborn`], taken: a
/// making that finds no texture still notes the slot again).
pub(crate) fn slots_showing(address: u64) -> Vec<u64> {
    with_registry(|r| {
        let mut slots: Vec<u64> = r.by_address.get(&address).map(|v| v.iter().map(|(h, _)| *h).collect()).unwrap_or_default();
        if let Some(unborn) = r.unborn.remove(&address) {
            for slot in unborn {
                r.unborn_of_remove(slot);
                if !slots.contains(&slot) {
                    slots.push(slot);
                }
            }
        }
        slots
    })
}

/// `len` bytes of the upload memory the registry's copies are cut from: the
/// buffer, the offset in it, where the CPU writes them (`crate::mips`).
pub(crate) fn upload_memory(len: u64) -> Option<(ID3D12Resource, u64, *mut u8)> {
    upload_then(len, |_| true, |_, cut| cut)
}

/// The memory `[start, start + len)` holds no texture any more: the entries
/// starting there leave the registry, their queued uploads are dropped,
/// and the slots showing textures of the range show released textures from
/// here on ([`linger`], from the next drain). The entries removed.
fn release(start: u64, len: u64, why: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    add(why, 1);
    let end = start.saturating_add(len);
    // The staged views' entries of every view written of the range end,
    // whether or not the registry has an entry there.
    crate::descriptor::stage::left(start, end);
    with_registry(|r| {
        let gone: Vec<u64> = r.entries.range(start..end).map(|(a, _)| *a).collect();
        for a in &gone {
            r.remove_entry(*a);
            told(*a);
        }
        // A mip handle's first texture waiting for its drain, with no entry
        // yet ([`handle_shows`]), and the slots noted for it.
        let waiting: Vec<u64> = r.waiting.range(start..end).map(|(a, _)| *a).collect();
        for a in waiting {
            r.remove_entry(a);
        }
        let unborn: Vec<u64> = r.unborn.range(start..end).map(|(a, _)| *a).collect();
        for a in unborn {
            for slot in r.unborn.remove(&a).unwrap_or_default() {
                r.unborn_of_remove(slot);
            }
        }
        add(REMOVED, gone.len() as u64);
        if r.entries.range(..start).next_back().is_some_and(|(a, e)| e.shape.meets(*a, start, end)) {
            add(OVERLAP_LEFT, 1);
        }
        let addresses: Vec<u64> = r.by_address.range(start..end).map(|(a, _)| *a).collect();
        let mut unbind = Vec::new();
        for a in addresses {
            for (handle, hosted) in r.by_address.remove(&a).unwrap_or_default() {
                if let Some(shown) = r.by_handle.remove(&handle) {
                    r.lingering.insert(handle, (shown, hosted.clone()));
                }
                unbind.push((handle, hosted));
            }
        }
        with_queue(|q| {
            // Before the memory goes: a read of it that has not ended is
            // thrown away (`read_late`), and none starts.
            let mut freed = 0;
            for p in q.uploads.iter().filter(|p| (start..end).contains(&p.late.address)) {
                let mut state = p.late.state();
                match std::mem::replace(&mut *state, Bytes::Dropped) {
                    Bytes::Dropped => continue,
                    Bytes::Read(_, bytes) => freed += bytes,
                    Bytes::Waiting | Bytes::Reading => {}
                }
                drop(state);
                p.late.settled.notify_all();
                add(DROPPED, 1);
            }
            q.bytes = q.bytes.saturating_sub(freed);
            q.unbind.extend(unbind);
        });
        gone.len() as u64
    })
}

/// A write of the layer's own into title memory `[at, at + len)`
/// (`crate::watch::writing`): an entry whose range it meets is counted and
/// uploaded again at the next drain. `at` may be the pager's CPU window.
pub(crate) fn ours(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    for from in [Some(at), crate::streamed::alias(at)].into_iter().flatten() {
        let (start, end) = (from as u64, (from as u64).saturating_add(len as u64));
        with_registry(|r| {
            let hit = r.meeting(start, end);
            if hit.is_empty() {
                return;
            }
            with_queue(|q| {
                for a in hit {
                    let Some(e) = r.entries.get(&a) else { continue };
                    add(OWN_WRITES, 1);
                    // Followed until the entry has a later event or leaves.
                    #[cfg(feature = "diagnostics")]
                    follow(
                        OWN_WRITE,
                        (a, e.serial),
                        None,
                        crate::frame::current(),
                        format!("write {start:#x}+{:#x}", end - start),
                    );
                    e.hosted.queued.fetch_add(1, Relaxed);
                    // (Read at the drain, after the write.)
                    q.uploads.push(Pending {
                        late: Late::new(e.hosted.clone(), e.shape.clone(), a),
                        frame: crate::frame::current(),
                    });
                }
            });
        });
    }
}

/// Why the video write-back did nothing (`tex_bink_writeback_frame_planes`,
/// read by the front end's detour after the function ran).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoSkip {
    /// The player has no plane textures of its own (byte player+408 is not
    /// 0): it decodes nothing and no texture is drawn.
    NoTextures,
    /// The player is not playing (byte player+452 is not 9): no frame is
    /// decoded.
    NotPlaying,
    /// The set index (player+108) is past the sets a player has.
    SetIndex,
}

/// The write-back did nothing, and why (counted).
pub fn video_skipped(why: VideoSkip) {
    add(
        match why {
            VideoSkip::NoTextures => VIDEO_SKIP_NO_TEXTURES,
            VideoSkip::NotPlaying => VIDEO_SKIP_NOT_PLAYING,
            VideoSkip::SetIndex => VIDEO_SKIP_SET,
        },
        1,
    );
}

/// An upload into a title texture object's host copy, which the lists'
/// state tracking moves ([`take_objects`]).
pub(crate) struct ObjectUpload {
    pub(crate) host: Arc<crate::resource::HostTexture>,
    /// The upload memory, and per subresource the footprint of its bytes
    /// in it.
    pub(crate) buffer: ID3D12Resource,
    pub(crate) copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for ObjectUpload {}

/// What last filled the host copies of the textures at an address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
enum Fill {
    /// A host copy was made, filled from what the memory holds (what the
    /// texture's last event left there).
    #[default]
    Made,
    /// The last Unmap closing locks of which one may have written.
    Unmap,
    /// The video write-back of plane `plane` (Y, cR, cB, A, H) of set `set`.
    Video { plane: u32, set: u32 },
}

/// The texture memory at an address, by its window-B address: what its last
/// event read.
#[derive(Default)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
struct Filled {
    fill: Fill,
    /// Whether an event of the title's (an Unmap after a write, a video
    /// write-back) has filled the memory: only then does a host copy made
    /// later take its contents from it and count as fed.
    told: bool,
    /// The first title level the last event showed (0: all), and the pieces
    /// of the memory that hold its levels ([`runs`]; none: all `size`).
    from: u32,
    runs: Vec<(u64, u64)>,
    /// Events at the address so far.
    events: u64,
    /// The bytes the last event's textures take (the runs lie in them),
    /// the hash of the runs read (with the check), its frame, and the frame
    /// of the last check at a use.
    size: usize,
    hash: Option<blake3::Hash>,
    frame: u64,
    checked: u64,
}

/// How a title texture is detiled into its host copy: for the host copy it
/// was worked out for.
struct Fed {
    host: std::sync::Weak<crate::resource::HostTexture>,
    layout: vicity_formats::texture::Layout,
    /// By the first level uploaded (0: all).
    footprints: Vec<(u32, Arc<Footprints>)>,
}

/// A title texture's lock pairing: the frames of the Maps open (oldest
/// first; an Unmap closes the newest), and whether a lock among them may
/// have written.
#[derive(Default)]
struct Open {
    maps: Vec<u64>,
    written: bool,
    /// A lock among them stated a mode that may write (an Unmap with no
    /// mode is taken as a write for a texture the title fills only).
    stated: bool,
}

impl Open {
    /// Whether a Map open now is recent: not one kept by its title.
    fn recent(&self, frame: u64) -> bool {
        self.maps.last().is_some_and(|&f| f + KEPT_OPEN >= frame)
    }
}

/// Frames after which a Map still open is taken for one its title keeps
/// (a pointer kept for reading; not read in the title): an Unmap after a
/// write whose remaining open Maps are all older is then the event
/// although they stay open (counted).
const KEPT_OPEN: u64 = 2;

#[derive(Default)]
struct Objects {
    filled: BTreeMap<u64, Filled>,
    /// By resource.
    fed: std::collections::HashMap<usize, Fed>,
    /// By resource: Maps not yet closed by an Unmap.
    open: std::collections::HashMap<usize, Open>,
    /// Each video player's set at its last write-back.
    last_set: std::collections::HashMap<usize, u32>,
    /// With diagnostics: what is known of each title texture, by resource.
    #[cfg(feature = "diagnostics")]
    seen: std::collections::HashMap<usize, Seen>,
}

static OBJECTS: Mutex<Option<Objects>> = Mutex::new(None);

fn with_objects<R>(f: impl FnOnce(&mut Objects) -> R) -> R {
    let mut g = OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Objects::default))
}

/// Whether a host copy has ever been fed by an event: until then
/// [`serves`] answers without a lock.
static ANY_FED: AtomicBool = AtomicBool::new(false);

/// The lock mode `rage_tex_lock` +60 calls read (`tex_lock` never passes it
/// to Map).
const READ_LOCK: u8 = 1;

thread_local! {
    /// The mode of the lock `tex_unlock` is closing on this thread (0:
    /// none): the detour in `apps/vicity` `hooks.rs` leaves it for the
    /// Unmap the function makes.
    static UNLOCKING: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// The calling thread enters `tex_unlock` 0x144E8ABE0 with a lock of
/// `mode` (`rage_tex_lock` +60: 1 read, 2 write, 3 read-write, 4 discard,
/// 5 no-overwrite), or (`None`) has left it. The Unmap it makes takes the
/// mode ([`object_unmapped`]).
pub fn unlocking(mode: Option<u8>) {
    UNLOCKING.set(mode.unwrap_or(0));
}

/// What is known of a title texture (diagnostics: `crate::resource::describe_at`,
/// the check's names).
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Seen {
    creation: Option<crate::resource::Creation>,
    /// The title's return chain at its creation.
    chain: [u64; crate::writers::DEPTH],
    maps: u64,
    /// Unmaps of a read lock, of a lock that may write, with no mode.
    unmaps: [u64; 3],
    /// Uploads at its events (its making included), and the frame of the
    /// last.
    fills: u64,
    filled: u64,
    /// The bytes of its last fill's read that were not there.
    missing: u64,
}

/// Diagnostics: a title texture as [`Seen`] has it.
#[cfg(feature = "diagnostics")]
pub(crate) fn seen(resource: crate::object::This) -> String {
    let frame = crate::frame::current();
    with_objects(|o| match o.seen.get(&(resource as usize)) {
        None => "nothing seen of it".into(),
        Some(s) => format!(
            "created {} (the title's return chain {}), maps {} ({} open), unmaps of a read lock {}, of a lock that \
             may write {}, with no lock mode {}, uploads at its events {} (the last {} frames ago)",
            s.creation.map_or("before the texture events", |c| c.name()),
            crate::writers::chain_text(&s.chain),
            s.maps,
            o.open.get(&(resource as usize)).map_or(0, |e| e.maps.len()),
            s.unmaps[0],
            s.unmaps[1],
            s.unmaps[2],
            s.fills,
            if s.fills > 0 { frame.saturating_sub(s.filled) } else { 0 },
        ),
    })
}

/// A title texture was created (`kind`); counted if the title fills it.
pub(crate) fn object_created(resource: crate::object::This, kind: crate::resource::Creation) {
    if crate::resource::title_fills(resource) {
        add(OBJECT_CREATED + kind.index(), 1);
    }
    // A new object of the title's at this memory: what an earlier object's
    // events said of the bytes there says nothing of this one's (seen in a run:
    // streamed textures created where another object had been filled by an
    // event were taken as filled at their making).
    if kind != crate::resource::Creation::PlacedView {
        if let Some((memory, _)) = crate::resource::texture_memory(resource) {
            with_objects(|o| {
                o.filled.remove(&(memory as u64));
            });
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let chain = crate::writers::title_chain();
        with_objects(|o| {
            o.seen.insert(resource as usize, Seen { creation: Some(kind), chain, ..Seen::default() });
        });
    }
}

/// The title released texture `resource`: what was kept for it goes.
pub(crate) fn object_released(resource: crate::object::This) {
    with_objects(|o| {
        let key = resource as usize;
        o.fed.remove(&key);
        o.open.remove(&key);
        #[cfg(feature = "diagnostics")]
        o.seen.remove(&key);
    });
}

/// A Map of texture `resource` gave the title its memory.
pub(crate) fn object_mapped(resource: crate::object::This) {
    let frame = crate::frame::current();
    with_objects(|o| {
        o.open.entry(resource as usize).or_default().maps.push(frame);
        #[cfg(feature = "diagnostics")]
        if let Some(s) = o.seen.get_mut(&(resource as usize)) {
            s.maps += 1;
        }
    });
}

/// The title unmapped texture `resource`. The last Unmap of the Maps open
/// on it, if one of their locks may have written (any mode but read; an
/// Unmap with no mode, one not made by `tex_unlock`, counts as a write for a
/// texture the title fills), is the event: the texture's memory goes up
/// whole into every host copy of a texture the title fills there (its own,
/// and for the title's object at an address those of the textures views
/// placed at its memory show), ahead of the next submission's lists. Neither
/// Map nor Unmap names what was written (the Scaleform path maps every level
/// as subresource 0), so the whole texture goes, never less than was
/// written. One the host writes or wrote goes into its own host copy if a
/// lock among them stated a mode that may write ([`lock_written`]); with no
/// mode stated it is not uploaded (counted).
pub(crate) fn object_unmapped(resource: crate::object::This) {
    let mode = UNLOCKING.get();
    let flagged = !crate::resource::title_fills(resource);
    let wrote = crate::texture::host_wrote(resource as usize);
    let host_side = flagged || wrote;
    add(UNMAPS_SEEN, 1);
    match mode {
        0 => add(UNMAP_NO_MODE + usize::from(host_side), 1),
        READ_LOCK => add(UNMAP_READ, 1),
        _ => {}
    }
    let written = mode != READ_LOCK;
    let stated = mode != 0 && mode != READ_LOCK;
    let frame = crate::frame::current();
    let last = with_objects(|o| {
        #[cfg(feature = "diagnostics")]
        if let Some(s) = o.seen.get_mut(&(resource as usize)) {
            s.unmaps[match mode {
                READ_LOCK => 0,
                0 => 2,
                _ => 1,
            }] += 1;
        }
        let key = resource as usize;
        match o.open.get_mut(&key) {
            // An Unmap with no Map seen: the last.
            None => Some((written, stated)),
            Some(e) => {
                e.maps.pop();
                e.written |= written;
                e.stated |= stated;
                let w = (e.written, e.stated);
                if e.maps.is_empty() {
                    o.open.remove(&key);
                    Some(w)
                } else if w.0 && !e.recent(frame) {
                    // The Maps left open are older than this one's: kept
                    // by their title (counted), not part of this write.
                    add(UNMAP_KEPT_OPEN, 1);
                    e.written = false;
                    e.stated = false;
                    Some(w)
                } else {
                    None
                }
            }
        }
    });
    let Some((written, stated)) = last else {
        add(UNMAP_NOT_LAST, 1);
        return;
    };
    if !written {
        return;
    }
    if host_side {
        add(UNMAP_HOST, 1);
        if stated {
            lock_written(resource, mode, flagged, wrote);
        }
        return;
    }
    if !crate::resource::evented(resource) {
        add(UNMAP_NOT_EVENTED, 1);
        return;
    }
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    add(UNMAPS_WRITTEN, 1);
    let address = memory as u64;
    let found = if crate::resource::addressed(resource) {
        crate::resource::textures_at(address)
    } else {
        vec![crate::resource::AtAddress {
            resource,
            placed: false,
            desc,
            host: crate::resource::host_copy_made(resource),
        }]
    };
    if feed(address, found, Fill::Unmap, &UNMAP_COUNTS, 0) == 0 {
        add(UNMAP_NO_HOST, 1);
    }
}

/// The last Unmap of texture `resource` after a lock whose mode may write
/// (`mode`, the closing one's), of a texture whose contents are the host's
/// by its flags (`flagged`: target or unordered access) or because a host
/// copy or resolve wrote it (`wrote`). The lock is the title's statement
/// that the texture's memory holds its contents now, whoever wrote it
/// before: the memory goes up whole into the texture's own host copy, ahead
/// of the next submission's lists (`Host::object_send` moves the copy from
/// the state the queue leaves it in to the copy state and back), and from
/// now on a host copy made after such an event is filled from the memory
/// at its making (`crate::resource::follow_locks`). The texture stays the
/// host's otherwise: the host wrote it stays said (a copy into it recorded
/// before this Unmap and submitted after it lands after this upload, as on
/// the console).
///
/// What the layer cannot know: which bytes the lock wrote. Where a GPU
/// writer (a draw, dispatch or host copy) wrote bytes the CPU did not write
/// again, title memory does not hold them and the upload replaces them with
/// what the memory held. Counted with diagnostics as a list that recorded
/// the texture in a write state since its last such upload (a barrier into
/// a write state with no writer behind it counts too), the first named.
/// Depth and multisampled textures are left out
/// ([`crate::resource::lock_excluded`]).
fn lock_written(resource: crate::object::This, mode: u8, flagged: bool, wrote: bool) {
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    if let Some(why) = crate::resource::lock_excluded(resource) {
        add(LOCK_EXCLUDED, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::debug!(
                resource = ?resource,
                shape = %crate::resource::shape(resource),
                mode,
                "texture events: a lock wrote a {why} texture the host writes; not uploaded (left out by design)"
            );
        }
        return;
    }
    let first = crate::resource::follow_locks(resource);
    let address = memory as u64;
    // Recorded before the host copy is looked for: one made from here on is
    // filled from this memory at its making (`object_made`).
    with_objects(|o| {
        let p = o.filled.entry(address).or_default();
        p.fill = Fill::Unmap;
        p.told = true;
    });
    let host = crate::resource::host_copy_made(resource);
    if wrote {
        add(LOCK_OF_HOST_WROTE, 1);
    }
    #[cfg(feature = "diagnostics")]
    let list_wrote = host.as_ref().is_some_and(|h| h.take_list_write());
    #[cfg(not(feature = "diagnostics"))]
    let list_wrote = false;
    if first {
        static NAMED: AtomicU64 = AtomicU64::new(0);
        if NAMED.fetch_add(1, Relaxed) < 64 {
            #[cfg(feature = "diagnostics")]
            let seen = seen(resource);
            #[cfg(not(feature = "diagnostics"))]
            let seen = "(its creation chain: diagnostics builds)";
            tracing::debug!(
                resource = ?resource,
                at = format_args!("{address:#x}"),
                shape = %crate::resource::shape(resource),
                condition = match (flagged, wrote) {
                    (true, true) => "its flags (target or unordered access) and a host copy or resolve into it",
                    (true, false) => "its flags (target or unordered access)",
                    _ => "a host copy or resolve into it (host_wrote)",
                },
                mode,
                host_copy = %host.as_ref().map_or_else(
                    || "none yet (its making fills it)".to_string(),
                    |h| format!("made, in host layouts {:?}", h.layouts())
                ),
                seen = %seen,
                "texture events: the first lock that writes a texture the host writes or wrote: its lock writes go into \
                 its host copy from now on"
            );
        }
    }
    if list_wrote {
        add(LOCK_GPU_WROTE, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                resource = ?resource,
                shape = %crate::resource::shape(resource),
                host_wrote = wrote,
                mode,
                "texture events: a lock wrote a texture a list recorded in a write state since its last upload at a \
                 lock (or since its host copy was made): what a GPU writer left where the lock did not write is \
                 replaced by title memory's bytes"
            );
        }
    }
    let Some(host) = host else {
        add(LOCK_NO_HOST, 1);
        return;
    };
    let t = crate::resource::AtAddress { resource, placed: false, desc, host: Some(host) };
    feed(address, vec![t], Fill::Unmap, &LOCK_COUNTS, 0);
}

/// The host copy `host` of texture `resource`, whose contents come from the
/// title's events, was just made (`crate::resource` `hosted`, under its
/// lock): it is filled whole from the texture's memory, which holds what
/// its last event left there, ahead of the next submission's lists, and is
/// fed from then on. One the host wrote is left to the host.
pub(crate) fn object_made(resource: crate::object::This, host: &Arc<crate::resource::HostTexture>) {
    if crate::texture::host_wrote(resource as usize) {
        add(MADE_HOST_WROTE, 1);
        return;
    }
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    // Until an event of the title's has filled this memory, its making says
    // nothing of when the bytes are complete (seen in a run: streamed textures
    // made for placed views were filled at making and changed some 70 frames
    // later with no event): the copy holds zeros until the first event.
    let Some(from) = with_objects(|o| o.filled.get(&(memory as u64)).filter(|p| p.told).map(|p| p.from)) else {
        return;
    };
    let kind = crate::resource::creation(resource);
    add(OBJECT_MADE + kind.index(), 1);
    let t = crate::resource::AtAddress {
        resource,
        placed: kind == crate::resource::Creation::PlacedView,
        desc,
        host: Some(host.clone()),
    };
    feed(memory as u64, vec![t], Fill::Made, &MADE_COUNTS, from);
}

/// Where one class of event counts its uploads: textures uploaded, their
/// bytes, and textures not uploaded, each two (by kind: a texture placed
/// views show, the title's own object).
/// `host_wrote`: whether a texture the host wrote is uploaded too (a
/// lock's write, [`lock_written`]) rather than left to the host.
struct Counts {
    textures: usize,
    bytes: usize,
    left: usize,
    host_wrote: bool,
}

const VIDEO_COUNTS: Counts =
    Counts { textures: VIDEO_TEXTURES, bytes: VIDEO_BYTES, left: VIDEO_LEFT, host_wrote: false };
const UNMAP_COUNTS: Counts =
    Counts { textures: UNMAP_TEXTURES, bytes: UNMAP_BYTES, left: UNMAP_LEFT, host_wrote: false };
const MADE_COUNTS: Counts = Counts { textures: MADE_TEXTURES, bytes: MADE_BYTES, left: MADE_LEFT, host_wrote: false };
const LOCK_COUNTS: Counts = Counts { textures: LOCK_TEXTURES, bytes: LOCK_BYTES, left: LOCK_LEFT, host_wrote: true };

/// The texture memory at `address` (window B) goes up whole, read once,
/// into the host copy of every texture of `found` (textures the title fills
/// whose memory starts there, each detiled in its own layout), ahead of the
/// next submission's lists ([`take_objects`]):
/// at the event, never deferred. Each host copy uploaded is fed from then
/// on ([`serves`]). Not uploaded (counted by kind): a texture with
/// no host copy (its making fills it), one the host wrote (unless `counts`
/// takes those: a lock's write), one with no
/// console layout, a texture made for placed views that does not take its
/// contents from this memory's events. No event is skipped as a repeat.
/// With `from` above 0 only the levels from `from` of each slice go, and
/// only their runs of the memory are read ([`runs`]; a texture whose slices
/// are not the title's goes whole). The textures uploaded.
///
/// A texture of `found` with no host copy and slots waiting for one
/// (`crate::descriptor` `WAITING`) gets its copy here, once the statement is
/// recorded and with no lock of the objects' held: its making fills it from
/// the statement ([`object_made`]) and notes it made, so the next submission
/// makes those slots and then sends the fill, both ahead of its lists.
fn feed(address: u64, found: Vec<crate::resource::AtAddress>, fill: Fill, counts: &Counts, from: u32) -> usize {
    let mut unmade = Vec::new();
    let uploaded = feed_made(address, found, fill, counts, from, &mut unmade);
    for resource in unmade {
        if crate::resource::host_copy_stated(resource) {
            #[cfg(feature = "diagnostics")]
            crate::descriptor::MAKINGS[crate::descriptor::COPY_AT_STATEMENT].fetch_add(1, Relaxed);
        }
    }
    uploaded
}

/// [`feed`] of the textures that have a host copy; `unmade` takes those that
/// have none.
fn feed_made(
    address: u64,
    found: Vec<crate::resource::AtAddress>,
    fill: Fill,
    counts: &Counts,
    from: u32,
    unmade: &mut Vec<crate::object::This>,
) -> usize {
    let mut jobs = Vec::with_capacity(found.len());
    for t in found {
        let kind = usize::from(!t.placed);
        let Some(host) = t.host else {
            add(counts.left + kind, 1);
            unmade.push(t.resource);
            continue;
        };
        if !counts.host_wrote && crate::texture::host_wrote(t.resource as usize)
            || t.placed && !crate::resource::evented(t.resource)
        {
            add(counts.left + kind, 1);
            continue;
        }
        let key = t.resource as usize;
        let known = with_objects(|o| {
            o.fed.get(&key).filter(|f| std::ptr::eq(f.host.as_ptr(), Arc::as_ptr(&host))).map(|f| f.layout.clone())
        });
        let layout = known.or_else(|| {
            let layout = crate::resource::texture_layout(&t.desc)?.planes.first()?.layout.clone();
            if layout.desc.swizzle.xor() {
                return None;
            }
            with_objects(|o| {
                o.fed.insert(key, Fed { host: Arc::downgrade(&host), layout: layout.clone(), footprints: Vec::new() })
            });
            Some(layout)
        });
        let Some(layout) = layout else {
            add(counts.left + kind, 1);
            continue;
        };
        if from >= layout.desc.mips {
            add(counts.left + kind, 1);
            continue;
        }
        // The levels from `from` of each slice, where its slices are the
        // title's; else all of it.
        let (first, runs) = match runs(&layout, from) {
            Some(r) => (from, r),
            None => (0, vec![(0, layout.size)]),
        };
        let cached = with_objects(|o| {
            o.fed.get(&key).and_then(|f| f.footprints.iter().find(|(at, _)| *at == first).map(|(_, f)| f.clone()))
        });
        let footprints = cached.or_else(|| {
            // SAFETY: a live resource.
            let f = Arc::new(footprints(&unsafe { host.texture.GetDesc() }, first, 0)?);
            with_objects(|o| {
                if let Some(fed) = o.fed.get_mut(&key) {
                    fed.footprints.push((first, f.clone()));
                }
            });
            Some(f)
        });
        let Some(footprints) = footprints else {
            add(counts.left + kind, 1);
            continue;
        };
        jobs.push((t.resource, kind, host, layout, footprints, runs));
    }
    if jobs.is_empty() {
        stated(address, fill, from);
        return 0;
    }
    let size = jobs.iter().map(|(_, _, _, layout, _, _)| layout.size as usize).max().unwrap_or(0);
    let runs = union(jobs.iter().flat_map(|(.., runs)| runs.iter().copied()).collect());
    let mut hash = None;
    let mut fed = Vec::with_capacity(jobs.len());
    let ((), _missing) = with_runs(address, size, &runs, Reader::Object, |tiled| {
        if check_on() {
            hash = Some(hash_runs(tiled, &runs));
        }
        for (resource, kind, host, layout, f, _) in jobs {
            // A host copy fed already that misses an event keeps the last
            // one's contents: counted apart.
            let Some((buffer, offset, data)) = upload_then(f.total, |_| true, |_, cut| cut) else {
                add(if host.fed() { EVENT_LOST } else { counts.left + kind }, 1);
                continue;
            };
            if !crate::texture::detile_into(&layout, &tiled[..layout.size as usize], data, &f.parts) {
                add(NOT_DETILED, 1);
                if host.fed() {
                    add(EVENT_LOST, 1);
                }
                continue;
            }
            let copies = f
                .parts
                .iter()
                .zip(&f.subresources)
                .map(|(p, &sub)| {
                    let mut footprint = p.footprint;
                    footprint.Offset += offset;
                    (sub, footprint)
                })
                .collect();
            add(counts.textures + kind, 1);
            add(counts.bytes + kind, f.total);
            // Queued before the host copy is said fed: a list that finds it
            // fed is submitted after this upload's drain.
            with_queue(|q| q.objects.push(ObjectUpload { host: host.clone(), buffer, copies }));
            fed.push((resource, host));
        }
    });
    let uploaded = fed.len();
    if uploaded == 0 {
        stated(address, fill, from);
        return 0;
    }
    for (_resource, host) in fed {
        if !host.feed() {
            ANY_FED.store(true, Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        {
            let frame = crate::frame::current();
            with_objects(|o| {
                if let Some(s) = o.seen.get_mut(&(_resource as usize)) {
                    s.fills += 1;
                    s.filled = frame;
                    s.missing = _missing;
                }
            });
        }
    }
    let frame = crate::frame::current();
    with_objects(|o| {
        let p = o.filled.entry(address).or_default();
        p.fill = fill;
        p.told |= !matches!(fill, Fill::Made);
        p.from = from;
        p.runs = runs;
        p.events += 1;
        p.size = size;
        p.hash = hash;
        p.frame = frame;
        p.checked = 0;
    });
    uploaded
}

/// Whether an event of the title's has said the memory of texture object
/// `resource` written ([`Filled`] `told`): a host copy made from here on is
/// filled from it ([`object_made`]).
pub(crate) fn object_told(resource: crate::object::This) -> bool {
    crate::resource::texture_memory(resource)
        .is_some_and(|(memory, _)| with_objects(|o| o.filled.get(&(memory as u64)).is_some_and(|p| p.told)))
}

/// An event of the title's (`fill`, from level `from`) said the memory at
/// `address` written and no texture there was uploaded (none has a host
/// copy yet, or none could take it). The statement stands whoever heard it:
/// a host copy made from here on is filled from this memory at its making
/// ([`object_made`]), as after an event that uploaded. A texture the title
/// makes, locks, fills and unlocks before its first use is such a one.
/// Nothing is read, so the check has no hash of this event.
fn stated(address: u64, fill: Fill, from: u32) {
    if matches!(fill, Fill::Made) {
        return;
    }
    let frame = crate::frame::current();
    with_objects(|o| {
        let p = o.filled.entry(address).or_default();
        p.fill = fill;
        p.told = true;
        p.from = from;
        p.runs.clear();
        p.events += 1;
        p.size = 0;
        p.hash = None;
        p.frame = frame;
        p.checked = 0;
    });
}

/// The video player wrote back the set `set` of `player`
/// (`tex_bink_writeback_frame_planes` 0x14532F140, at the end of
/// `tex_bink_decode_frame` after the decode was waited for): `planes` are
/// its present planes, (index in the set, pointer in window A). Each plane
/// is read whole at its window-B address, where the title created its
/// texture, and detiled into upload memory for every title texture there
/// that has a host copy (the title's own object, and the textures placed
/// views of its memory show); the copies go ahead of the next submission's
/// lists ([`take_objects`]). No event is skipped as a repeat.
pub fn video_written(windows: crate::streamed::Windows, player: usize, set: u32, planes: &[(u32, usize)]) {
    let _zone = vicity_tracy::zone!("texture events: video planes written back");
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    add(VIDEO_WRITEBACKS, 1);
    if with_objects(|o| o.last_set.insert(player, set)) == Some(set) {
        add(VIDEO_SAME_SET, 1);
    }
    for &(plane, at) in planes {
        let address = windows.bound(at) as u64;
        video_plane(address, at, plane, set);
    }
    #[cfg(feature = "diagnostics")]
    add(VIDEO_US, began.elapsed().as_micros() as u64);
}

/// One plane of [`video_written`], at window-B `address` (window-A `at`).
fn video_plane(address: u64, at: usize, plane: u32, set: u32) {
    let found = crate::resource::textures_at(address);
    if found.is_empty() {
        add(VIDEO_NO_TEXTURE, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                window_b = format_args!("{address:#x}"),
                window_a = format_args!("{at:#x}"),
                plane,
                set,
                object_at_window_a = !crate::resource::textures_at(at as u64).is_empty(),
                "texture events: a video plane written back with no texture the title fills at its address"
            );
        }
        return;
    }
    if feed(address, found, Fill::Video { plane, set }, &VIDEO_COUNTS, 0) > 0 {
        add(VIDEO_PLANES, 1);
    }
}

/// Whether `resource`'s host copy gets its contents at the title's events
/// (it is fed: [`feed`]), asked at a use (`crate::texture::used`).
/// Counted, and with the check its memory is compared, once a frame, with
/// its hash at the address's last event.
#[cfg(feature = "diagnostics")]
pub(crate) fn serves(resource: crate::object::This) -> bool {
    if !ANY_FED.load(Relaxed) || !crate::resource::host_copy_made(resource).is_some_and(|h| h.fed()) {
        return false;
    }
    add(SERVED, 1);
    if check_on() {
        fed_check(resource);
    }
    true
}

/// Fed textures found changed after their event at a use, since the start:
/// video planes, other texture objects.
#[cfg(feature = "diagnostics")]
static CHANGED_ALL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The check at a use of a fed texture: its memory now against its hash at
/// the address's last event, at most once a frame per address. A
/// difference is a write after the event with no event after it, as seen
/// by a list recorded now: counted once per change, the first 16 of each
/// kind named. A texture with a Map open is not looked at (counted): its
/// event, the Unmap, is still to come. Of textures other than video planes
/// at most `OBJECT_BYTES` are hashed a frame (the rest counted).
#[cfg(feature = "diagnostics")]
fn fed_check(resource: crate::object::This) {
    const OBJECT_BYTES: u64 = 64 << 20;
    static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
    static SPENT: AtomicU64 = AtomicU64::new(0);
    let Some((memory, _)) = crate::resource::texture_memory(resource) else { return };
    let address = memory as u64;
    let frame = crate::frame::current();
    if FRAME.swap(frame, Relaxed) != frame {
        SPENT.store(0, Relaxed);
    }
    let Some((size, runs, hash, events, fill)) = with_objects(|o| {
        if o.open.get(&(resource as usize)).is_some_and(|e| e.recent(frame)) {
            add(CHECK_MAPPED, 1);
            return None;
        }
        let p = o.filled.get_mut(&address)?;
        if p.checked == frame {
            return None;
        }
        let video = matches!(p.fill, Fill::Video { .. });
        if !video && SPENT.load(Relaxed) + p.size as u64 > OBJECT_BYTES {
            add(CHECK_OVER, 1);
            return None;
        }
        p.checked = frame;
        let runs = if p.runs.is_empty() { vec![(0, p.size as u64)] } else { p.runs.clone() };
        Some((p.size, runs, p.hash?, p.events, p.fill))
    }) else {
        return;
    };
    let video = matches!(fill, Fill::Video { .. });
    if !video {
        SPENT.fetch_add(size as u64, Relaxed);
    }
    let began = std::time::Instant::now();
    let (now, _) = with_runs(address, size, &runs, Reader::Check, |b| hash_runs(b, &runs));
    add(CHECK_BYTES, runs.iter().map(|r| r.1).sum());
    add(if video { VIDEO_CHECKED } else { OBJECT_CHECKED }, 1);
    if now != hash {
        // Counted once per change: the hash now stands for the event's.
        let since = with_objects(|o| {
            let p = o.filled.get_mut(&address)?;
            (p.events == events).then(|| {
                p.hash = Some(now);
                frame.saturating_sub(p.frame)
            })
        });
        if let Some(since) = since {
            add(if video { VIDEO_CHANGED } else { OBJECT_CHANGED }, 1);
            CHANGED_ALL[usize::from(!video)].fetch_add(1, Relaxed);
            static SAID: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
            if SAID[usize::from(!video)].fetch_add(1, Relaxed) < 16 {
                match fill {
                    Fill::Video { plane, set } => tracing::warn!(
                        address = format_args!("{address:#x}"),
                        size,
                        plane,
                        set,
                        frames_since_event = since,
                        "texture events: a video plane changed after its event (its bytes at a use differ from those \
                         its last write-back uploaded, and no write-back came since)"
                    ),
                    _ => tracing::warn!(
                        address = format_args!("{address:#x}"),
                        size,
                        event = ?fill,
                        frames_since_event = since,
                        texture = %crate::resource::describe_at(address, Some(resource)),
                        "texture events: a texture object changed after its event (its bytes at a use differ from \
                         those its last event uploaded, and no event came since: a writer with no event)"
                    ),
                }
            }
        }
    }
    add(CHECK_US, began.elapsed().as_micros() as u64);
}

/// The uploads into title texture objects' host copies that wait (`Host::
/// object_send`, ahead of the submission's lists: their copy takes each
/// texture from the layouts the lists submitted so far left it in and
/// back).
pub(crate) fn take_objects() -> Vec<ObjectUpload> {
    with_queue(|q| std::mem::take(&mut q.objects))
}

/// An upload a drain records.
pub(crate) struct Upload {
    pub(crate) hosted: Arc<Hosted>,
    /// The upload memory and the offset of its bytes, with the shape that
    /// lays them out; none: no copy.
    from: Option<(ID3D12Resource, u64, Arc<Shape>)>,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Upload {}

impl Upload {
    /// The upload memory it copies from, to hold until its submission
    /// finished.
    pub(crate) fn buffer(&self) -> Option<ID3D12Resource> {
        self.from.as_ref().map(|(buffer, _, _)| buffer.clone())
    }

    /// The upload buffer, and per subresource of the host texture the
    /// footprint of its bytes in it.
    pub(crate) fn copies(&self) -> Option<(&ID3D12Resource, Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>)> {
        let (buffer, offset, shape) = self.from.as_ref()?;
        let f = shape.footprints.get()?.as_ref()?;
        let copies = f
            .parts
            .iter()
            .zip(&f.subresources)
            .map(|(p, &sub)| {
                let mut footprint = p.footprint;
                footprint.Offset += offset;
                (sub, footprint)
            })
            .collect();
        Some((buffer, copies))
    }
}

/// What a submission puts ahead of its lists ([`take`]).
pub(crate) struct Drained {
    /// Slots showing that texture, whose memory the title released: made
    /// null, if they still show it, once the lists sent by then have
    /// finished ([`linger`]).
    pub(crate) unbind: Vec<(u64, Arc<Hosted>)>,
    pub(crate) uploads: Vec<Upload>,
    pub(crate) mirrors: Vec<u64>,
    /// Slots made again whatever their record (`VICITY_FILLED_LEVELS`).
    pub(crate) remakes: Vec<u64>,
}

/// What waits for the submission about to start (`Host::texture_send`):
/// the uploads in event order, those that waited without bytes read and
/// detiled now. None if nothing waits.
pub(crate) fn take() -> Option<Drained> {
    let _zone = vicity_tracy::zone!("texture events: take for a submission");
    #[cfg(feature = "diagnostics")]
    {
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Relaxed) != frame {
            settle(frame);
            check(frame);
            mips::frame();
        }
    }
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    if filled_on() {
        filled_watch();
    }
    // Every upload that waits has its bytes before it leaves the queue,
    // where a release of its memory still finds it: the drain reads those
    // the texture thread has not reached, and waits for the one it is in.
    let (pending, mirrors, unbind, remakes) = loop {
        let unread: Vec<Arc<Late>> = with_queue(|q| {
            let unread = |p: &&Pending| matches!(*p.late.state(), Bytes::Waiting | Bytes::Reading);
            q.uploads.iter().filter(unread).map(|p| p.late.clone()).collect()
        });
        if unread.len() >= 2 {
            let jobs: Vec<Box<dyn FnOnce() + Send>> = unread
                .into_iter()
                .map(|late| Box::new(move || read_late(&late, true)) as Box<dyn FnOnce() + Send>)
                .collect();
            crate::shadow::wide_run(jobs);
        } else {
            for late in &unread {
                read_late(late, true);
            }
        }
        let taken = with_queue(|q| {
            if q.uploads.iter().any(|p| matches!(*p.late.state(), Bytes::Waiting | Bytes::Reading)) {
                return None;
            }
            if q.uploads.is_empty()
                && q.mirrors.is_empty()
                && q.unbind.is_empty()
                && q.remakes.is_empty()
            {
                return Some(None);
            }
            q.bytes = 0;
            Some(Some((
                std::mem::take(&mut q.uploads),
                std::mem::take(&mut q.mirrors),
                std::mem::take(&mut q.unbind),
                std::mem::take(&mut q.remakes),
            )))
        });
        match taken {
            Some(taken) => break taken?,
            None => continue,
        }
    };
    add(DRAINS, 1);
    let mut uploads = Vec::with_capacity(pending.len());
    #[cfg(feature = "diagnostics")]
    let now = crate::frame::current();
    for p in pending {
        let late = p.late;
        late.hosted.queued.fetch_sub(1, Relaxed);
        #[cfg(feature = "diagnostics")]
        waited(now.saturating_sub(p.frame), late.hosted.ready());
        let from = match std::mem::replace(&mut *late.state(), Bytes::Dropped) {
            Bytes::Read(Some((buffer, offset)), _) => Some((buffer, offset, late.shape.clone())),
            _ => None,
        };
        if let Some((_, _, shape)) = &from
            && let Some(Some(f)) = shape.footprints.get()
        {
            add(COPIES, f.parts.len() as u64);
        }
        uploads.push(Upload { hosted: late.hosted.clone(), from });
    }
    #[cfg(feature = "diagnostics")]
    add(DRAIN_US, began.elapsed().as_micros() as u64);
    Some(Drained {
        unbind,
        uploads,
        mirrors,
        remakes,
    })
}

/// The host state of the registry's textures after a drain.
pub(crate) fn shader_read() -> D3D12_RESOURCE_STATES {
    SHADER_READ
}

/// Diagnostics builds check: the bytes of every entry are hashed at its
/// upload and again, round robin, at the first drain of each frame.
const fn check_on() -> bool {
    cfg!(feature = "diagnostics")
}

/// The check's part of a frame: up to `CHECK_BYTES_A_FRAME` of entries'
/// bytes hashed again, each compared with its hash at its upload. A change
/// is followed ([`follow`]): a later event at the entry's address settles
/// it (a creation view written before its bytes, which the swap-in's view
/// supersedes); one with none is a class with no event.
#[cfg(feature = "diagnostics")]
fn check(frame: u64) {
    let _zone = vicity_tracy::zone!("texture events: check");
    const CHECK_BYTES_A_FRAME: usize = 64 << 20;
    if !check_on() {
        return;
    }
    let batch: Vec<(u64, Arc<Shape>, blake3::Hash, u64)> = with_registry(|r| {
        let mut batch = Vec::new();
        let mut sum = 0;
        let cursor = r.cursor;
        let mut last = None;
        for (&a, e) in r.entries.range(cursor..).chain(r.entries.range(..cursor)) {
            if sum >= CHECK_BYTES_A_FRAME {
                break;
            }
            last = Some(a);
            if let Some(hash) = e.hash {
                sum += e.shape.size;
                batch.push((a, e.shape.clone(), hash, e.serial));
            }
        }
        r.cursor = last.map_or(0, |a| a + 1);
        batch
    });
    let began = std::time::Instant::now();
    for (address, shape, hash, serial) in batch {
        let (now, _) = with_runs(address, shape.size, &shape.runs, Reader::Check, |b| hash_runs(b, &shape.runs));
        add(CHECK_BYTES, shape.runs.iter().map(|r| r.1).sum());
        if now == hash {
            continue;
        }
        with_registry(|r| {
            if let Some(e) = r.entries.get_mut(&address)
                && e.serial == serial
            {
                e.hash = Some(now);
                let seen = format!("changed {} frames after its event", frame.saturating_sub(e.frame));
                follow(CHANGED, (address, serial), None, frame, seen);
            }
        });
    }
    add(CHECK_US, began.elapsed().as_micros() as u64);
}

/// What an entry is doubted for: its bytes changed after its event (the
/// check), an event named memory it holds, a write of ours landed in it,
/// the levels it shows were not all there at its read.
#[cfg(feature = "diagnostics")]
const CHANGED: usize = 0;
#[cfg(feature = "diagnostics")]
const OVERLAP: usize = 1;
#[cfg(feature = "diagnostics")]
const OWN_WRITE: usize = 2;
#[cfg(feature = "diagnostics")]
const NOT_THERE: usize = 3;
#[cfg(feature = "diagnostics")]
const DOUBTS: usize = 4;

/// Frames a doubt is followed before it is said to stand: no later event
/// came at the entry's address (or, for an overlap, at either entry's).
#[cfg(feature = "diagnostics")]
const WAIT: u64 = 120;

/// A doubt about an entry (address, the number of its event), and for an
/// overlap the other entry; the frame it was found in and what was seen.
#[cfg(feature = "diagnostics")]
struct Doubt {
    kind: usize,
    entry: (u64, u64),
    other: Option<(u64, u64)>,
    found: u64,
    seen: String,
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Doubts {
    open: Vec<Doubt>,
    /// The open ones and those found standing: a doubt is followed once.
    known: std::collections::HashSet<(usize, (u64, u64), Option<(u64, u64)>)>,
}

#[cfg(feature = "diagnostics")]
static DOUBTED: Mutex<Option<Doubts>> = Mutex::new(None);

/// Since the start, per kind of doubt: found, settled by a later event at
/// the address, settled by the entry leaving (a release), standing after
/// [`WAIT`] frames, not followed (over the bound); the most frames a
/// settled one took.
#[cfg(feature = "diagnostics")]
static FOLLOWED: [[AtomicU64; 7]; DOUBTS] = [const { [const { AtomicU64::new(0) }; 7] }; DOUBTS];
#[cfg(feature = "diagnostics")]
const FOUND: usize = 0;
#[cfg(feature = "diagnostics")]
const SUPERSEDED: usize = 1;
#[cfg(feature = "diagnostics")]
const LEFT: usize = 2;
#[cfg(feature = "diagnostics")]
const STANDING: usize = 3;
#[cfg(feature = "diagnostics")]
const UNFOLLOWED: usize = 4;
#[cfg(feature = "diagnostics")]
const LONGEST: usize = 5;
/// The frames the settled ones took, summed.
#[cfg(feature = "diagnostics")]
const TOOK: usize = 6;

/// Doubts followed at once, at most.
#[cfg(feature = "diagnostics")]
const OPEN_BOUND: usize = 1 << 16;

/// Follows a doubt about `entry` (and `other`) found in `frame`. Called
/// with the registry's lock held.
#[cfg(feature = "diagnostics")]
fn follow(kind: usize, entry: (u64, u64), other: Option<(u64, u64)>, found: u64, seen: String) {
    let mut d = DOUBTED.lock().unwrap_or_else(|e| e.into_inner());
    let d = d.get_or_insert_with(Doubts::default);
    if !d.known.insert((kind, entry, other)) {
        return;
    }
    FOLLOWED[kind][FOUND].fetch_add(1, Relaxed);
    if d.open.len() >= OPEN_BOUND {
        d.known.remove(&(kind, entry, other));
        FOLLOWED[kind][UNFOLLOWED].fetch_add(1, Relaxed);
        return;
    }
    d.open.push(Doubt { kind, entry, other, found, seen });
}

/// How an entry stands against a doubt about its event `serial`: still
/// that event's (`None`), or settled: by a later event at its address
/// (true), by leaving the registry (false).
#[cfg(feature = "diagnostics")]
fn settled(r: &Registry, (address, serial): (u64, u64)) -> Option<bool> {
    match r.entries.get(&address) {
        Some(e) if e.serial == serial => None,
        Some(_) => Some(true),
        None => Some(false),
    }
}

/// An entry as a log line says it.
#[cfg(feature = "diagnostics")]
fn described(r: &Registry, address: u64, frame: u64) -> String {
    const KINDS: [&str; 4] = ["new address", "same address other levels", "same address another texture", "same texture again"];
    match r.entries.get(&address) {
        Some(e) => format!(
            "{address:#x}+{:#x} (read {:#x}) first level {} of {}, by a {} event {} frames ago (the title's return \
             chain {}), description {:x?}",
            e.shape.len,
            e.shape.size,
            e.first,
            e.shape.layout.desc.mips,
            KINDS[e.kind],
            frame.saturating_sub(e.frame),
            crate::writers::chain_text(&e.chain),
            e.key,
        ),
        None => format!("{address:#x} (no entry)"),
    }
}

/// Settles the doubts a later event or a release answered, and says the
/// first that stood for [`WAIT`] frames.
#[cfg(feature = "diagnostics")]
fn settle(frame: u64) {
    let _zone = vicity_tracy::zone!("texture events: settle");
    const SAID_BOUND: u64 = 32;
    static SAID: [AtomicU64; DOUBTS] = [const { AtomicU64::new(0) }; DOUBTS];
    let open = {
        let mut d = DOUBTED.lock().unwrap_or_else(|e| e.into_inner());
        match d.as_mut() {
            Some(d) if !d.open.is_empty() => std::mem::take(&mut d.open),
            _ => return,
        }
    };
    with_registry(|r| {
        let mut kept = Vec::with_capacity(open.len());
        let mut done = Vec::new();
        for doubt in open {
            let answer = match doubt.other {
                // An overlap stands while both entries are there and their
                // ranges meet, whatever events came at their addresses (the
                // same view written again leaves it as it was).
                Some(other) if doubt.kind == OVERLAP => {
                    let range = |a: u64| r.entries.get(&a).map(|e| (a, a + e.shape.len.max(1)));
                    match (range(doubt.entry.0), range(other.0)) {
                        (Some(a), Some(b)) => (a.1 <= b.0 || b.1 <= a.0).then_some(true),
                        _ => Some(false),
                    }
                }
                _ => settled(r, doubt.entry),
            };
            let took = frame.saturating_sub(doubt.found);
            let count = &FOLLOWED[doubt.kind];
            match answer {
                Some(superseded) => {
                    count[if superseded { SUPERSEDED } else { LEFT }].fetch_add(1, Relaxed);
                    count[LONGEST].fetch_max(took, Relaxed);
                    count[TOOK].fetch_add(took, Relaxed);
                    done.push((doubt.kind, doubt.entry, doubt.other));
                }
                None if took >= WAIT => {
                    count[STANDING].fetch_add(1, Relaxed);
                    if SAID[doubt.kind].fetch_add(1, Relaxed) < SAID_BOUND {
                        let what = [
                            "an entry's bytes changed after its event and no later event came at its address (a class \
                             with no event)",
                            "an event named memory an entry of another start holds and neither has had a later event \
                             or left (a release with no event, or shown ranges that overlap)",
                            "a write of ours landed in an entry's range and it has had no later event (a level shown \
                             before its bytes, or a release with no event)",
                            "the levels an entry shows were not all there at its read and it has had no later event \
                             or release (zeros shown where the bytes were missing)",
                        ][doubt.kind];
                        tracing::warn!(
                            entry = %described(r, doubt.entry.0, frame),
                            other = %doubt.other.map_or(String::new(), |(a, _)| described(r, a, frame)),
                            seen = %doubt.seen,
                            frames_since_found = took,
                            "texture events: {what}, {WAIT} frames on"
                        );
                    }
                }
                None => kept.push(doubt),
            }
        }
        let mut d = DOUBTED.lock().unwrap_or_else(|e| e.into_inner());
        let d = d.get_or_insert_with(Doubts::default);
        for key in done {
            d.known.remove(&key);
        }
        // (Found during the settling: after the ones kept.)
        kept.append(&mut d.open);
        d.open = kept;
    });
}

// Per-frame counts (diagnostics builds).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
mod at {
    /// Four, by [`super::NEW`] and the others.
    pub(super) const EVENTS: usize = 0;
    pub(super) const LEFT_HOST_WRITTEN: usize = 4;
    pub(super) const LEFT_CREATED: usize = 5;
    pub(super) const NO_LAYOUT: usize = 6;
    pub(super) const REFUSED: usize = 7;
    pub(super) const BYTES_AT_EVENT: usize = 8;
    pub(super) const BYTES_AT_DRAIN: usize = 9;
    pub(super) const DEFERRED: usize = 10;
    /// Reads of an entry (at its event or the drain) with bytes of its
    /// shown levels not there, and those bytes.
    pub(super) const MISSING_READS: usize = 11;
    pub(super) const NOT_DETILED: usize = 12;
    pub(super) const DRAINS: usize = 13;
    pub(super) const COPIES: usize = 14;
    pub(super) const NO_TEXTURE_OTHER: usize = 15;
    pub(super) const NO_TEXTURE_NONE: usize = 16;
    pub(super) const CLAMPED: usize = 17;
    pub(super) const OVERLAPS: usize = 18;
    pub(super) const OWN_WRITES: usize = 19;
    pub(super) const RELEASES: usize = 20;
    pub(super) const UNMAPS: usize = 21;
    pub(super) const REMOVED: usize = 22;
    pub(super) const OVERLAP_LEFT: usize = 23;
    pub(super) const DROPPED: usize = 24;
    pub(super) const NULLED: usize = 25;
    pub(super) const CHECK_BYTES: usize = 26;
    pub(super) const EVENT_US: usize = 27;
    pub(super) const DRAIN_US: usize = 28;
    pub(super) const CHECK_US: usize = 29;
    pub(super) const NO_MEMORY: usize = 30;
    /// Records of a mip handle with no texture yet (made null); releases of
    /// mip handles.
    pub(super) const CREATION_NULL: usize = 34;
    pub(super) const HANDLE_RELEASES: usize = 35;
    pub(super) const VIDEO_WRITEBACKS: usize = 39;
    pub(super) const VIDEO_SAME_SET: usize = 40;
    pub(super) const VIDEO_PLANES: usize = 41;
    /// Two each: textures placed views show, the title's own objects.
    pub(super) const VIDEO_TEXTURES: usize = 42;
    pub(super) const VIDEO_BYTES: usize = 44;
    pub(super) const VIDEO_LEFT: usize = 46;
    pub(super) const VIDEO_NO_TEXTURE: usize = 48;
    pub(super) const VIDEO_SKIP_NO_TEXTURES: usize = 49;
    pub(super) const VIDEO_SKIP_NOT_PLAYING: usize = 50;
    pub(super) const VIDEO_SKIP_SET: usize = 51;
    /// Uses of any fed host copy.
    pub(super) const SERVED: usize = 52;
    pub(super) const VIDEO_US: usize = 53;
    pub(super) const VIDEO_CHECKED: usize = 54;
    pub(super) const VIDEO_CHANGED: usize = 55;
    /// Four each, by `crate::resource::Creation`: texture objects the title
    /// fills created, host copies made with an upload.
    pub(super) const OBJECT_CREATED: usize = 56;
    pub(super) const OBJECT_MADE: usize = 60;
    /// Two each, as the video ones.
    pub(super) const MADE_TEXTURES: usize = 64;
    pub(super) const MADE_BYTES: usize = 66;
    pub(super) const MADE_LEFT: usize = 68;
    pub(super) const MADE_HOST_WROTE: usize = 70;
    pub(super) const UNMAPS_SEEN: usize = 71;
    pub(super) const UNMAP_READ: usize = 72;
    /// Two: of title-filled textures, of textures the host writes or wrote.
    pub(super) const UNMAP_NO_MODE: usize = 73;
    pub(super) const UNMAP_NOT_LAST: usize = 75;
    pub(super) const UNMAP_HOST: usize = 76;
    pub(super) const UNMAP_NOT_EVENTED: usize = 77;
    pub(super) const UNMAPS_WRITTEN: usize = 78;
    pub(super) const UNMAP_NO_HOST: usize = 79;
    /// Two each, as the video ones.
    pub(super) const UNMAP_TEXTURES: usize = 80;
    pub(super) const UNMAP_BYTES: usize = 82;
    pub(super) const UNMAP_LEFT: usize = 84;
    pub(super) const OBJECT_CHECKED: usize = 86;
    pub(super) const OBJECT_CHANGED: usize = 87;
    pub(super) const CHECK_MAPPED: usize = 88;
    pub(super) const CHECK_OVER: usize = 89;
    pub(super) const UNMAP_KEPT_OPEN: usize = 90;
    /// Events a fed host copy missed (no upload memory, not detiled).
    pub(super) const EVENT_LOST: usize = 91;
    /// Mip handles' textures (`super::handle_shows`): exchanged while no
    /// drain had sent them, so waiting behind the handle's entry; made the
    /// entry by the drain that sent them (`super::handle_sent`); passed
    /// over, never the entry (a later one made it first); makings judged on
    /// the entry's texture while one waited.
    pub(super) const HANDLE_WAITED: usize = 92;
    pub(super) const HANDLE_SENT: usize = 93;
    pub(super) const HANDLE_PASSED: usize = 94;
    pub(super) const HANDLE_MADE_WAITING: usize = 95;
    /// Makings of a volume's view judged the same texture at another
    /// residency (`super::same_texture`, `super::same_but_place`).
    pub(super) const VOLUME_SAME: usize = 96;
    /// Six, by what the slot showed (`super::SHOWED_SAME` and the others):
    /// makings of a mip handle's view while its first texture waited for
    /// the drain that sends it (review r3 of #83b, N2), each held on what
    /// the slot showed (`super::hold`). Of those that showed another
    /// texture or a record copied in, made by that drain (the texture shown
    /// from its submission, as on main); of them, with a submission before
    /// it still running then.
    pub(super) const FIRST_HELD: usize = 97;
    pub(super) const FIRST_AT_DRAIN: usize = 103;
    pub(super) const FIRST_AT_DRAIN_RUNNING: usize = 104;
    /// Views made for lists (`super::lookup`) that found a handle's first
    /// texture waiting for its drain, as main finds its entry (review r4
    /// of #83b, S1).
    pub(super) const FIRST_LIST_VIEWS: usize = 105;
    /// Title slots made of a handle's first texture waiting with no drain
    /// having sent it (`super::hold`; expected 0, review r5 of #83b).
    pub(super) const FIRST_MADE_UNSENT: usize = 106;
    /// Two each, as the video ones (of them only the title's objects): a
    /// lock's write of a texture the host writes or wrote, uploaded into its
    /// own host copy ([`super::lock_written`]).
    pub(super) const LOCK_TEXTURES: usize = 107;
    pub(super) const LOCK_BYTES: usize = 109;
    pub(super) const LOCK_LEFT: usize = 111;
    /// Of those Unmaps: with no host copy yet (its making fills it); of a
    /// depth or multisampled texture (left out); of a texture the host
    /// wrote by a copy or resolve; of a texture a GPU writer also wrote.
    pub(super) const LOCK_NO_HOST: usize = 113;
    pub(super) const LOCK_EXCLUDED: usize = 114;
    pub(super) const LOCK_OF_HOST_WROTE: usize = 115;
    pub(super) const LOCK_GPU_WROTE: usize = 116;
    /// Six each, by what the slot showed (`super::SHOWED_SAME` and the
    /// others): host slots made from a record of the registry (once each);
    /// writes (makings, and holds begun) that came while a list that may run
    /// before the new texture's copy was unfinished; of the same, those that
    /// came with the copy not sent and nothing running on the card.
    pub(super) const SLOT_MADE: usize = 117;
    pub(super) const EXPOSED: usize = 123;
    pub(super) const IDLE: usize = 129;
    /// Holds: renewed for a later texture; flips; their submissions and
    /// frames held, summed; six ways given up (`super::GAVE_UP_NOTHING`
    /// and the others); binds that found their slot held (the old texture
    /// shown, the record naming the new); microseconds of the drain's
    /// makings of due slots.
    pub(super) const HELD_NEWER: usize = 135;
    pub(super) const FLIPS: usize = 136;
    pub(super) const HELD_SUBMISSIONS: usize = 137;
    pub(super) const HELD_FRAMES: usize = 138;
    pub(super) const GIVEN_UP: usize = 139;
    pub(super) const HELD_BINDS: usize = 145;
    pub(super) const FLIP_US: usize = 146;
    /// Slots showing a texture whose memory the title released
    /// (`super::linger`): kept on it at the drain; made from a record with
    /// a texture while they showed it, at once and (the next) held on it;
    /// left on it by a record with no texture yet.
    pub(super) const LINGER_BEGUN: usize = 155;
    pub(super) const LINGER_MADE: usize = 156;
    pub(super) const LINGER_KEPT: usize = 158;
    /// Four, by `super::Reader`: pieces of title memory [`super::with_runs`]
    /// found not all there.
    pub(super) const UNREADABLE: usize = 147;
    pub(super) const MISSING_BYTES: usize = 151;
    /// Reads of an upload's bytes thrown away: their memory was released
    /// while they were read.
    pub(super) const READ_RELEASED: usize = 152;
    /// Microseconds the texture thread, and the drains, read and detiled.
    pub(super) const LATE_US: usize = 153;
    pub(super) const DRAIN_READ_US: usize = 154;
    /// Slots the title freed (`super::slot_freed`) while they showed a
    /// texture of the registry or a released one; of slots freed, those
    /// held then.
    pub(super) const FREED_SHOWING: usize = 159;
    pub(super) const FREED_HELD: usize = 160;
    /// Freed slots held on what they showed (`super::freed_held`): holds
    /// begun; freed again while held (must be 0); ended with the slot made
    /// from its record (null) as `crate::slotfree` gave it back, and their
    /// submissions and frames from the free, summed; ended by a view
    /// written there while the pool did not have the slot (must be 0);
    /// binds that found their slot so held.
    pub(super) const FREED_BEGUN: usize = 161;
    pub(super) const FREED_RENEWED: usize = 162;
    pub(super) const FREED_ENDED: usize = 163;
    pub(super) const FREED_SUBMISSIONS: usize = 164;
    pub(super) const FREED_FRAMES: usize = 165;
    pub(super) const FREED_WRITTEN: usize = 166;
    pub(super) const FREED_BINDS: usize = 168;
    /// Of the slots made null at the end of a linger, those whose record
    /// names a mip handle the registry has a texture for (`super::nulled_naming`).
    pub(super) const NULLED_NAMING: usize = 169;
    pub(super) const COUNTS: usize = 170;
}
use at::*;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// A slot showing a released texture was made null (`Host::texture_send`).
pub(crate) fn nulled() {
    add(NULLED, 1);
}

/// Diagnostics: a slot showing a released texture is made null at the end
/// of its linger, its record naming `view` (`crate::descriptor::host`
/// `HostHeap::unmake_shown`); counted if that is a view of a mip handle the
/// registry has a texture of its description for. Must be none: a making
/// notes the slot under the handle's texture as it judges it ([`hold`]), so
/// the slot lingers only after the handle's release, and a released
/// handle's index comes back under another generation (`crate::mips`).
#[cfg(feature = "diagnostics")]
pub(crate) fn nulled_naming(view: Option<&View>) {
    if let Some(view) = view
        && let View::Placed(false, _, desc) = view
        && crate::mips::is_handle(address(desc))
        && peek_ready(view).is_some()
    {
        add(NULLED_NAMING, 1);
    }
}

/// The frame lines.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    mips::report(frames);
    waits_report(frames);
    crate::texlevels::report(frames);
    let c: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let per = |i: usize| c[i] as f64 / frames;
    let mb = |i: usize| c[i] as f64 / 1e6 / frames;
    let (entries, slots) = with_registry(|r| (r.entries.len(), r.by_handle.len()));
    let (waiting, mb_waiting) = with_queue(|q| (q.uploads.len(), q.bytes as f64 / 1e6));
    tracing::debug!(
        "  texture events per frame, placed views: new address {:.1}, same address other \
         levels {:.1}, same address another texture {:.1}, same texture again {:.1}; read and detiled {:.2} MB by the \
         texture thread in {:.2} ms, {:.2} MB by a drain in {:.2} ms ({:.1} uploads a drain reached first or over \
         the upload bound), {:.2} reads thrown away (their memory released meanwhile); {:.2} ms in events; left to \
         the texture object at their address: {:.1} of a texture the host writes, {:.1} of a resource object's memory; no \
         console layout {:.2}, host texture refused {:.2}, not detiled {:.2}; reads of pieces not all there: an entry's \
         by the texture thread {:.2}, by a drain {:.2}, a texture object's host copy's {:.2}, the check's {:.2}; entries read \
         with bytes of their shown levels not there {:.2}, {:.3} MB of them (zeros shown until a later event: \
         followed, the line \"texture events followed\"); views of no \
         memory (address 0: a mip slot's texture before its first levels), no entry, their slots null {:.2}",
        per(EVENTS + NEW),
        per(EVENTS + LEVELS),
        per(EVENTS + OTHER),
        per(EVENTS + AGAIN),
        mb(BYTES_AT_EVENT),
        c[LATE_US] as f64 / 1e3 / frames,
        mb(BYTES_AT_DRAIN),
        c[DRAIN_READ_US] as f64 / 1e3 / frames,
        per(DEFERRED),
        per(READ_RELEASED),
        c[EVENT_US] as f64 / 1e3 / frames,
        per(LEFT_HOST_WRITTEN),
        per(LEFT_CREATED),
        per(NO_LAYOUT),
        per(REFUSED),
        per(NOT_DETILED),
        per(UNREADABLE),
        per(UNREADABLE + 1),
        per(UNREADABLE + 2),
        per(UNREADABLE + 3),
        per(MISSING_READS),
        mb(MISSING_BYTES),
        per(NO_MEMORY),
    );
    tracing::debug!(
        "  texture events per frame: drains {:.2} ({:.1} subresource copies, {:.2} ms); records made with no host \
         texture: another description {:.1}, no entry {:.1} (expected 0 in a settled frame), a mip handle with no \
         texture yet (its creation view) {:.1} (null by design, not counted with them); views of another first level, clamped to the levels held \
         {:.1}; events naming memory an entry of another start holds {:.2}, writes of ours into an entry's range \
         {:.2} (each followed: the line \"texture events followed\")",
        per(DRAINS),
        per(COPIES),
        c[DRAIN_US] as f64 / 1e3 / frames,
        per(NO_TEXTURE_OTHER),
        per(NO_TEXTURE_NONE),
        per(CREATION_NULL),
        per(CLAMPED),
        per(OVERLAPS),
        per(OWN_WRITES),
    );
    let by = |at: usize, n: usize| (0..n).map(|i| format!("{:.1}", per(at + i))).collect::<Vec<_>>().join("/");
    let flips = c[FLIPS].max(1) as f64;
    let most = HELD_MOST.each_ref().map(|n| n.swap(0, Relaxed));
    tracing::debug!(
        "  texture events per frame, host slots made from a record of the registry (by what the slot showed: the \
         same texture/nothing/a texture, the record copied into the slot/another texture/the same texture in place, \
         at other levels or the same (dropped and loaded again)/at another address, at other levels or the same (a \
         fresh range's swap-in)): {}; of them and of the holds begun, written while a list that may run \
         before the new texture's copy was unfinished (the copy not sent, or sent behind a submission not finished: \
         a list could read the texture unfilled; the exposure without holds; the last two are held): {}; written \
         with the copy not sent and nothing running on the card (no list could read it early; the last two held all \
         the same): {}; holds begun again for a later texture {:.2}; \
         flips {:.1}, held for {:.1} submissions (the most {}) and {:.2} frames (the most {}) on average; binds that \
         found their slot held (the old texture shown, the record naming the new) {:.1}; given up: the slot made \
         null (its old texture released; made from its record then) {:.2}, its record copied or of another texture \
         now {:.2}, of a view not the registry's {:.2}, the texture left the registry {:.2}, its record written back \
         to the view shown {:.2}, nothing made at the drain {:.2} (expected 0); held now {}; {:.3} ms of the drain's \
         makings of due slots",
        by(SLOT_MADE, SHOWED),
        by(EXPOSED, SHOWED),
        by(IDLE, SHOWED),
        per(HELD_NEWER),
        per(FLIPS),
        c[HELD_SUBMISSIONS] as f64 / flips,
        most[0],
        c[HELD_FRAMES] as f64 / flips,
        most[1],
        per(HELD_BINDS),
        per(GIVEN_UP + GAVE_UP_NOTHING),
        per(GIVEN_UP + GAVE_UP_OTHER),
        per(GIVEN_UP + GAVE_UP_OTHER_VIEW),
        per(GIVEN_UP + GAVE_UP_NO_TEXTURE),
        per(GIVEN_UP + GAVE_UP_REVERTED),
        per(GIVEN_UP + GAVE_UP_NOT_MADE),
        HOLDING.load(Relaxed),
        c[FLIP_US] as f64 / 1e3 / frames,
    );
    let handles_waiting = with_registry(|r| r.waiting.values().map(Vec::len).sum::<usize>());
    tracing::debug!(
        "  texture events per frame, mip handles' textures exchanged before any drain sent them (waiting behind the \
         handle's entry, which makings show until the drain that sends them) {:.2}: made the entry by that drain \
         {:.2}, passed over for a later one {:.2}; makings judged on the entry while one waited {:.2}; waiting now \
         {handles_waiting}; makings of a volume's view judged the same texture at another residency {:.2}; makings \
         of a handle's view while its first texture waited, held on what the slot showed, by what it showed \
         (same/nothing/copied/another/in place/moved): {}; of those held until that drain, made by it {:.2}, of them \
         with a submission before it still running {:.2}; views made for lists that found a handle's first texture \
         waiting {:.2}; title slots made of a first texture no drain had sent {:.2} (expected 0)",
        per(HANDLE_WAITED),
        per(HANDLE_SENT),
        per(HANDLE_PASSED),
        per(HANDLE_MADE_WAITING),
        per(VOLUME_SAME),
        by(FIRST_HELD, SHOWED),
        per(FIRST_AT_DRAIN),
        per(FIRST_AT_DRAIN_RUNNING),
        per(FIRST_LIST_VIEWS),
        per(FIRST_MADE_UNSENT),
    );
    tracing::debug!(
        "  texture events per frame, slots showing a texture whose memory the title released (the console's slot \
         names it until the title writes the slot): kept on it at the drain {:.2}; made from a record with a texture \
         while they showed it: at once (another texture) {:.2}, held on it until the new copy runs first (the same \
         texture) {:.2}; left on it by a record with no texture yet {:.2}; made null once the lists sent by then \
         had finished and two frames gone by {:.2}, of them with a record naming a mip handle the registry has a \
         texture for {:.2} (expected 0); showing one now {}",
        per(LINGER_BEGUN),
        per(LINGER_MADE),
        per(LINGER_MADE + 1),
        per(LINGER_KEPT),
        per(NULLED),
        per(NULLED_NAMING),
        LINGERING.load(Relaxed),
    );
    let ended = c[FREED_ENDED].max(1) as f64;
    let freed_most = FREED_MOST.each_ref().map(|n| n.swap(0, Relaxed));
    let freed_held_now = freed().len();
    tracing::debug!(
        "  texture events per frame, view slots the title freed while they showed a texture of the registry or a \
         released one (shown nothing of it from there on: the next record there is another view's) {:.2}; slots \
         freed while held on their old texture for a record (among the holds given up for a view not the \
         registry's) {:.2}; freed slots kept on what they showed until the title's pool has them back: begun \
         {:.2}, freed again while held {:.2} (expected 0), ended made null as the slot went back to the pool {:.2}, \
         held for {:.1} submissions (the most {}) and {:.2} frames (the most {}) on average; ended by a view \
         written there while held {:.2} (expected 0); binds that found their slot so held (the old texture shown) \
         {:.2}; held now {freed_held_now}",
        per(FREED_SHOWING),
        per(FREED_HELD),
        per(FREED_BEGUN),
        per(FREED_RENEWED),
        per(FREED_ENDED),
        c[FREED_SUBMISSIONS] as f64 / ended,
        freed_most[0],
        c[FREED_FRAMES] as f64 / ended,
        freed_most[1],
        per(FREED_WRITTEN),
        per(FREED_BINDS),
    );
    let three = |a: &[AtomicU64; 3]| format!("{}/{}/{}", a[0].load(Relaxed), a[1].load(Relaxed), a[2].load(Relaxed));
    let kinds = |a: &[AtomicU64; 4]| a.iter().map(|n| n.load(Relaxed).to_string()).collect::<Vec<_>>().join("/");
    let by_size = ALIVE_BY
        .iter()
        .map(|by| format!("{} ({:.0} MB)", by[0].load(Relaxed), by[1].load(Relaxed) as f64 / 1e6))
        .collect::<Vec<_>>()
        .join(", ");
    tracing::debug!(
        "  texture events per frame, releases: chunk releases {:.1}, pager unmaps {:.1}, mip handles released {:.1}; \
         entries removed by all {:.2}, entries meeting a released range from before it left {:.2}, queued uploads \
         dropped {:.2}, slots made null {:.2}; now {entries} entries (mip handles' among them), {slots} slots \
         showing entries, {} host textures alive ({:.1} MB; by what each takes of its heap, up to 16/32/64/128/256 \
         KiB/1/4 MiB/more: {by_size}), {waiting} uploads waiting ({mb_waiting:.1} MB); since \
         the start host textures made by new address/other levels/another texture/a mip handle {}, retired {}; made \
         by who needed them \
         first, the texture thread/a drain/a bind or copy making a slot {}, the host had no memory for {}, made with \
         another description than their footprints' {} (expected 0)",
        per(RELEASES),
        per(UNMAPS),
        per(HANDLE_RELEASES),
        per(REMOVED),
        per(OVERLAP_LEFT),
        per(DROPPED),
        per(NULLED),
        ALIVE[0].load(Relaxed),
        ALIVE[1].load(Relaxed) as f64 / 1e6,
        kinds(&MADE),
        kinds(&RETIRED),
        three(&MADE_BY),
        NOT_MADE.load(Relaxed),
        MADE_UNLIKE.load(Relaxed),
    );
    tracing::debug!(
        "  texture events per frame, video planes (tex_bink_writeback_frame_planes): write-backs {:.2}, of them of the \
         same set as the player's last {:.2}; planes uploaded {:.2}, into the textures placed views show {:.2} \
         ({:.2} MB) and into the title's own objects {:.2} ({:.2} MB), {:.2} ms in the write-backs; planes with no \
         texture at their address {:.2} (expected 0); textures at a plane not uploaded (no host copy yet, \
         no console layout, or written by the host): placed views' {:.2}, the title's objects' {:.2}; write-backs \
         that did nothing: no plane textures of its own (player+408) {:.2}, not playing (player+452) {:.2}, set \
         index past the sets {:.2}",
        per(VIDEO_WRITEBACKS),
        per(VIDEO_SAME_SET),
        per(VIDEO_PLANES),
        per(VIDEO_TEXTURES),
        mb(VIDEO_BYTES),
        per(VIDEO_TEXTURES + 1),
        mb(VIDEO_BYTES + 1),
        c[VIDEO_US] as f64 / 1e3 / frames,
        per(VIDEO_NO_TEXTURE),
        per(VIDEO_LEFT),
        per(VIDEO_LEFT + 1),
        per(VIDEO_SKIP_NO_TEXTURES),
        per(VIDEO_SKIP_NOT_PLAYING),
        per(VIDEO_SKIP_SET),
    );
    let four = |i: usize| format!("{:.2}/{:.2}/{:.2}/{:.2}", per(i), per(i + 1), per(i + 2), per(i + 3));
    tracing::debug!(
        "  texture events per frame, texture objects the title fills (created at an address/committed/in a \
         heap/for placed views at an object's memory): created {}; host copies made, filled from memory {} \
         ({:.2} into the title's objects, {:.2} MB; {:.2} for placed views, {:.2} MB; not filled: \
         the title's {:.2}, placed views' {:.2}; written by the host {:.2}); unmaps of textures {:.2}: of read \
         locks {:.2}, with no lock mode (not through tex_unlock) of title-filled textures {:.2} (taken as writes) \
         and of textures the host writes or wrote {:.2} (expected 0), not the last open map {:.2}; the last after \
         a lock that may write {:.2} (of them with older maps kept open {:.2}): of a texture the host writes or \
         wrote {:.2} (uploaded into its own host copy at the lock {:.2}, {:.2} MB; no host copy yet, its making \
         fills it {:.2}; not uploaded: no console layout or upload memory {:.2}, depth or multisampled {:.2}, no \
         lock mode stated: the count above; of them of a texture the host wrote by a copy {:.2}, of a texture a \
         list recorded in a write state since its last such upload {:.2}: a GPU writer's bytes the lock did not \
         write again are replaced), of one not \
         following events {:.2}, uploaded {:.2} into the title's objects ({:.2} MB) and {:.2} into the \
         textures placed views show ({:.2} MB), with no host copy (its making fills it) {:.2}; textures at its \
         memory not uploaded (no host copy yet: its making fills it; no console layout, written by the host, or \
         a texture for placed views that does not follow the object's events): the title's {:.2}, placed views' \
         {:.2}; uses of a texture served by its \
         events, video planes included {:.1}; events a fed texture missed \
         (no upload memory, not detiled) {:.2} (expected 0)",
        four(OBJECT_CREATED),
        four(OBJECT_MADE),
        per(MADE_TEXTURES + 1),
        mb(MADE_BYTES + 1),
        per(MADE_TEXTURES),
        mb(MADE_BYTES),
        per(MADE_LEFT + 1),
        per(MADE_LEFT),
        per(MADE_HOST_WROTE),
        per(UNMAPS_SEEN),
        per(UNMAP_READ),
        per(UNMAP_NO_MODE),
        per(UNMAP_NO_MODE + 1),
        per(UNMAP_NOT_LAST),
        per(UNMAPS_WRITTEN) + per(UNMAP_HOST) + per(UNMAP_NOT_EVENTED),
        per(UNMAP_KEPT_OPEN),
        per(UNMAP_HOST),
        per(LOCK_TEXTURES + 1),
        mb(LOCK_BYTES + 1),
        per(LOCK_NO_HOST),
        per(LOCK_LEFT + 1),
        per(LOCK_EXCLUDED),
        per(LOCK_OF_HOST_WROTE),
        per(LOCK_GPU_WROTE),
        per(UNMAP_NOT_EVENTED),
        per(UNMAP_TEXTURES + 1),
        mb(UNMAP_BYTES + 1),
        per(UNMAP_TEXTURES),
        mb(UNMAP_BYTES),
        per(UNMAP_NO_HOST),
        per(UNMAP_LEFT + 1),
        per(UNMAP_LEFT),
        per(SERVED),
        per(EVENT_LOST),
    );
    if check_on() {
        tracing::debug!(
            "  texture events checked per frame: {:.1} MB hashed again in {:.2} ms on the \
             submitting thread and at uses of fed textures (the check's own cost); video planes checked at a use \
             {:.2}, changed after their event {:.2} (expected 0; {} since the start, the first 16 named); other \
             texture objects checked at a use {:.2}, changed after their event {:.2} (expected 0: a writer with no \
             event; {} since the start, the first 16 named), not looked at with a map open {:.2}, over the bytes a \
             frame {:.2}",
            mb(CHECK_BYTES),
            c[CHECK_US] as f64 / 1e3 / frames,
            per(VIDEO_CHECKED),
            per(VIDEO_CHANGED),
            CHANGED_ALL[0].load(Relaxed),
            per(OBJECT_CHECKED),
            per(OBJECT_CHANGED),
            CHANGED_ALL[1].load(Relaxed),
            per(CHECK_MAPPED),
            per(CHECK_OVER),
        );
    }
    let f = |k: usize| {
        let n = |i: usize| FOLLOWED[k][i].load(Relaxed);
        let settled = n(SUPERSEDED) + n(LEFT);
        format!(
            "found {}, settled by a later event at the address {} or by a release {} (the longest after {} frames, \
             {:.1} on average), standing {} (expected 0), not followed {}",
            n(FOUND),
            n(SUPERSEDED),
            n(LEFT),
            n(LONGEST),
            if settled > 0 { n(TOOK) as f64 / settled as f64 } else { 0.0 },
            n(STANDING),
            n(UNFOLLOWED)
        )
    };
    let open = DOUBTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |d| d.open.len());
    tracing::debug!(
        "  texture events followed since the start (an entry doubted is settled by a later event at its address or \
         by its release, or stands after {WAIT} frames; the first 32 standing of each kind are logged): bytes changed \
         after the event (the check) {}; events naming memory another entry holds (settled when the two ranges no \
         longer meet, or one entry left) {}; writes of ours into an entry \
         {}; shown levels not there at the entry's read (zeros shown until it is settled) {}; {open} followed now",
        f(CHANGED),
        f(OVERLAP),
        f(OWN_WRITE),
        f(NOT_THERE),
    );
}

/// Diagnostics: mip streaming followed per mip slot, and the title's
/// stream-memory state, from the detours in `apps/vicity` `hooks.rs`
/// (`mip_counts`). A mip slot is named by the title's index (the u16 at
/// texinfo+6, an index into `g_tex_mip_slots`). Read in the title's code.
/// A level here is a
/// level count, as the title keeps them (more is finer; 0 none).
#[cfg(feature = "diagnostics")]
pub mod mips {
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// A load then a drop of a slot, or the reverse, this many frames apart
    /// or fewer, is a reversal.
    const REVERSAL: u64 = 120;
    /// Events of a slot kept for its history.
    const HISTORY: usize = 12;

    /// The title's addresses (absolute) the counts read.
    #[derive(Clone, Copy, Debug)]
    pub struct Globals {
        /// `g_tex_mip_slots`: a pointer to the 16-byte slots.
        pub slots: usize,
        /// `g_tex_mip_class_table`: 56-byte classes.
        pub classes: usize,
        /// The three job limits (u32, 4 apart).
        pub limits: usize,
        /// `g_mem_stream_starved` (u8), `g_mem_stream_pressure` (u8),
        /// `g_mem_stream_pressure_reserve` (u64 bytes),
        /// `g_mem_stream_pool_used` (u64 bytes), `g_mem_stream_pool_budget`
        /// (u64 bytes), `g_frame_step_ms_q` (u32).
        pub starved: usize,
        pub pressure: usize,
        pub reserve: usize,
        pub used: usize,
        pub budget: usize,
        pub step: usize,
        /// The streaming tick's viewport (f32 field of view, f32 aspect,
        /// u32 width); four f32 (the projected scale at 3840x2160, the
        /// current viewport's, exp2(-mip bias) and its square); the
        /// samplers' global mip bias (f32).
        pub view: usize,
        pub scales: usize,
        pub mip_bias: usize,
        /// The streaming motion state (`tex_stream_motion_state_update_q`):
        /// +0x10 the speed (f32), +0x1D the byte that lets a rising band
        /// be lowered at speed, +0x30 the speed it is lowered from (f32).
        pub motion: usize,
    }

    static AT: std::sync::OnceLock<Globals> = std::sync::OnceLock::new();

    /// The detours are placed; `at` the title's addresses.
    pub fn hooked(at: Globals) {
        let _ = AT.set(at);
    }

    /// # Safety
    /// `at` is a title address of a live `T`.
    unsafe fn read<T: Copy>(at: usize) -> T {
        // SAFETY: as the caller says.
        unsafe { std::ptr::read_volatile(at as *const T) }
    }

    /// A slot's (texture, requested +12, last queued +13, resident +14).
    fn slot(at: &Globals, index: u16) -> Option<(usize, u8, u8, u8)> {
        // SAFETY: the title's slot array pointer and, when set, its slots
        // (the index is the title's own).
        unsafe {
            let base = read::<usize>(at.slots);
            if base == 0 {
                return None;
            }
            let s = base + 16 * usize::from(index);
            Some((read::<usize>(s), read::<u8>(s + 12), read::<u8>(s + 13), read::<u8>(s + 14)))
        }
    }

    #[derive(Default)]
    struct Slot {
        /// (frame, event): `+n` / `-n` a swap-in to n levels (a load, a
        /// drop), `=n` one with no change, `?n` asked for n.
        history: VecDeque<(u64, char, u8)>,
        /// The last swap-in's level, its direction (1 load, -1 drop) and
        /// frame.
        level: Option<u8>,
        direction: i8,
        changed: u64,
        /// Since the last line: swap-ins, reversals; since the start:
        /// reversals.
        swaps: u32,
        reversals: u32,
        reversals_all: u64,
        /// The texture's width, height, format (the title's code) and
        /// levels, from its `rage_tex_desc` at the last swap-in.
        shape: (u16, u16, u8, u8),
    }

    impl Slot {
        fn note(&mut self, frame: u64, what: char, level: u8) {
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back((frame, what, level));
        }
    }

    static SLOTS: Mutex<Option<HashMap<u16, Slot>>> = Mutex::new(None);

    fn with_slot<R>(index: u16, f: impl FnOnce(&mut Slot) -> R) -> R {
        let mut g = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        f(g.get_or_insert_with(HashMap::new).entry(index).or_default())
    }

    /// Counts since the last line.
    #[derive(Clone, Copy)]
    #[repr(usize)]
    enum N {
        /// `tex_mip_job_add_entry_q`: asked; added, refused for the job's
        /// pages, refused for its ring; asks for more levels than the
        /// slot's last queued, for fewer.
        Asked,
        Added,
        AskPages,
        AskRing,
        AskMore,
        AskFewer,
        /// `tex_mip_request_eligible_q`: calls; refusals unforced by the
        /// fresh-load limit, the entry limit, the page limit, one job per
        /// texture; refusals with force (one job per texture).
        Eligible,
        RefusedFresh,
        RefusedEntries,
        RefusedPages,
        RefusedOneJob,
        RefusedForced,
        /// Swap-ins: loads, drops, no change.
        Loads,
        Drops,
        Same,
        /// Reversals of a slot.
        Reversals,
        /// `tex_stream_budget_lower_caps`: calls with a shortfall, the
        /// shortfall's bytes, the bytes the lowered caps save.
        LowerCalls,
        LowerShortfall,
        LowerSaved,
        /// `tex_stream_handle_release` of a live handle inside
        /// `tex_stream_records_expire_q` (a record timed out); elsewhere;
        /// `tex_stream_record_init_q` calls (records made).
        Expired,
        ReleasedElsewhere,
        RecordsMade,
        /// `tex_stream_owner_set_band` changes: to a finer band, to a
        /// coarser one (band 4, none, the coarsest).
        BandFiner,
        BandCoarser,
        /// Frames sampled; of them with the starved byte set, with
        /// pressure.
        Frames,
        StarvedFrames,
        PressureFrames,
        Count,
    }

    static C: [AtomicU64; N::Count as usize] = [const { AtomicU64::new(0) }; N::Count as usize];
    /// The frame step's least and most over the frames sampled.
    static STEP: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(0)];
    /// Frames sampled in which the title's speed was at or over the one
    /// it lowers rising bands from, with the byte that lets it set; and
    /// the greatest speed sampled, in thousandths.
    static AT_SPEED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    fn add(n: N, v: u64) {
        C[n as usize].fetch_add(v, Relaxed);
    }

    /// `tex_mip_job_add_entry_q(job, texinfo, target, prio)` returned
    /// `outcome`; `queued` is the slot's +13 byte before the call.
    pub fn asked(texinfo: usize, target: u8, queued: u8, outcome: u32) {
        add(N::Asked, 1);
        add(
            match outcome {
                0 => N::Added,
                1 => N::AskPages,
                _ => N::AskRing,
            },
            1,
        );
        if target > queued {
            add(N::AskMore, 1);
        } else if target < queued {
            add(N::AskFewer, 1);
        }
        // SAFETY: the title's texinfo, alive through its own call.
        let index = unsafe { read::<u16>(texinfo + 6) };
        let frame = crate::frame::current();
        with_slot(index, |s| s.note(frame, '?', target));
    }

    /// The slot's +13 byte (last queued), before `tex_mip_job_add_entry_q`.
    pub fn queued(texinfo: usize) -> u8 {
        let Some(at) = AT.get() else { return 0 };
        // SAFETY: the title's texinfo, alive through its own call.
        let index = unsafe { read::<u16>(texinfo + 6) };
        slot(at, index).map_or(0, |s| s.2)
    }

    /// `tex_mip_request_eligible_q(class, slot, job, target, force)`
    /// returned `passed`.
    pub fn eligible(class: u32, index: u16, job: usize, target: u8, force: bool, passed: bool) {
        add(N::Eligible, 1);
        if passed {
            return;
        }
        if force {
            add(N::RefusedForced, 1);
            return;
        }
        let Some(at) = AT.get() else { return };
        // SAFETY: the title's job, classes and limits, as the function
        // read them (`MipCounts::eligible`).
        let (fresh_n, entries, pages, limits, n) = unsafe {
            let job = |o: usize| read::<u32>(job + o);
            let limits = [read::<u32>(at.limits), read::<u32>(at.limits + 4), read::<u32>(at.limits + 8)];
            let n = (read::<u32>(at.classes + 56 * (class as usize & 0xFFF) + 4) >> 24) & 7;
            (job(0x90), job(0x70), job(0x74), limits, n)
        };
        let requested = slot(at, index).map_or(0, |s| s.1);
        let why = if (requested == 0 || n >= u32::from(target)) && fresh_n >= limits[0] {
            N::RefusedFresh
        } else if entries >= limits[1] {
            N::RefusedEntries
        } else if pages > limits[2] {
            N::RefusedPages
        } else {
            N::RefusedOneJob
        };
        add(why, 1);
    }

    /// `tex_mip_swap_in_levels(texinfo, entry)` returned: the slot's
    /// texture took `wanted` levels.
    pub fn swapped(texinfo: usize, wanted: u8) {
        let Some(at) = AT.get() else { return };
        // SAFETY: the title's texinfo, alive through its own call.
        let index = unsafe { read::<u16>(texinfo + 6) };
        let Some((texture, _, _, _)) = slot(at, index) else { return };
        // SAFETY: the slot's texture object (checked non-null), whose
        // `rage_tex_desc` is at +0x38.
        let shape = (texture != 0).then(|| unsafe {
            let d = texture + 0x38;
            (read::<u16>(d), read::<u16>(d + 2), read::<u8>(d + 7), read::<u8>(d + 10))
        });
        let frame = crate::frame::current();
        let reversed = with_slot(index, |s| {
            if let Some(shape) = shape {
                s.shape = shape;
            }
            s.swaps += 1;
            let direction: i8 = match s.level {
                Some(was) if wanted > was => 1,
                Some(was) if wanted < was => -1,
                _ => 0,
            };
            s.note(frame, ['-', '=', '+'][(direction + 1) as usize], wanted);
            s.level = Some(wanted);
            if direction == 0 {
                add(N::Same, 1);
                return false;
            }
            add(if direction > 0 { N::Loads } else { N::Drops }, 1);
            let reversed = s.direction == -direction && frame.saturating_sub(s.changed) <= REVERSAL;
            if reversed {
                s.reversals += 1;
                s.reversals_all += 1;
            }
            (s.direction, s.changed) = (direction, frame);
            reversed
        });
        if reversed {
            add(N::Reversals, 1);
        }
    }

    /// `tex_stream_budget_lower_caps(&saved, shortfall, lo, hi)`: `saved`
    /// moved by `delta` bytes.
    pub fn lowered(shortfall: i64, delta: i64) {
        if shortfall == 0 {
            return;
        }
        add(N::LowerCalls, 1);
        add(N::LowerShortfall, shortfall.unsigned_abs());
        add(N::LowerSaved, delta.unsigned_abs());
    }

    thread_local! {
        static EXPIRING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// The calling thread enters (true) or leaves `tex_stream_records_expire_q`.
    pub fn expiring(entering: bool) {
        EXPIRING.set(if entering { EXPIRING.get() + 1 } else { EXPIRING.get().saturating_sub(1) });
    }

    /// `tex_stream_handle_release(handle)` of a live handle.
    pub fn released() {
        add(if EXPIRING.get() > 0 { N::Expired } else { N::ReleasedElsewhere }, 1);
    }

    /// `tex_stream_record_init_q` was called.
    pub fn record_made() {
        add(N::RecordsMade, 1);
    }

    /// `tex_stream_owner_set_band(owner, band)` from band `old` (bands
    /// 0..3, 3 the finest; 4 none).
    pub fn band_set(old: u8, new: u8) {
        let rank = |b: u8| if b >= 4 { -1 } else { i32::from(b) };
        match rank(new).cmp(&rank(old)) {
            std::cmp::Ordering::Greater => add(N::BandFiner, 1),
            std::cmp::Ordering::Less => add(N::BandCoarser, 1),
            std::cmp::Ordering::Equal => {}
        }
    }

    /// Once a frame (the frame's first drain of the texture events): the
    /// starved and pressure bytes and the frame step, sampled.
    pub(crate) fn frame() {
        let Some(at) = AT.get() else { return };
        // SAFETY: the title's globals.
        let (starved, pressure, step) = unsafe { (read::<u8>(at.starved), read::<u8>(at.pressure), read::<u32>(at.step)) };
        add(N::Frames, 1);
        add(N::StarvedFrames, u64::from(starved != 0));
        add(N::PressureFrames, u64::from(pressure != 0));
        STEP[0].fetch_min(u64::from(step), Relaxed);
        STEP[1].fetch_max(u64::from(step), Relaxed);
        // SAFETY: the title's globals.
        let (speed, lets, from) =
            unsafe { (read::<f32>(at.motion + 0x10), read::<u8>(at.motion + 0x1D), read::<f32>(at.motion + 0x30)) };
        AT_SPEED[0].fetch_add(u64::from(lets == 1 && speed >= from), Relaxed);
        AT_SPEED[1].fetch_max((speed.max(0.0) * 1000.0) as u64, Relaxed);
    }

    /// The lines, at each report.
    pub(crate) fn report(frames: f64) {
        let Some(at) = AT.get() else { return };
        let c: [u64; N::Count as usize] = std::array::from_fn(|i| C[i].swap(0, Relaxed));
        let per = |n: N| c[n as usize] as f64 / frames;
        let step = [STEP[0].swap(u64::MAX, Relaxed), STEP[1].swap(0, Relaxed)];
        // SAFETY: the title's globals.
        let (starved, pressure, reserve, used, budget, step_now) = unsafe {
            (
                read::<u8>(at.starved),
                read::<u8>(at.pressure),
                read::<u64>(at.reserve),
                read::<u64>(at.used),
                read::<u64>(at.budget),
                read::<u32>(at.step),
            )
        };
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        let (changed, reversing, reversals, mut top) = {
            let mut g = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
            let slots = g.get_or_insert_with(HashMap::new);
            let changed = slots.values().filter(|s| s.swaps > 0).count();
            let reversing = slots.values().filter(|s| s.reversals > 0).count();
            let reversals: u64 = slots.values().map(|s| u64::from(s.reversals)).sum();
            let mut top: Vec<(u16, u32, u64, (u16, u16, u8, u8), String)> = slots
                .iter()
                .filter(|(_, s)| s.reversals > 0)
                .map(|(&i, s)| {
                    let history: Vec<String> = s.history.iter().map(|&(f, w, l)| format!("{w}{l}@{f}")).collect();
                    (i, s.reversals, s.reversals_all, s.shape, history.join(" "))
                })
                .collect();
            for s in slots.values_mut() {
                s.swaps = 0;
                s.reversals = 0;
            }
            (changed, reversing, reversals, std::mem::take(&mut top))
        };
        top.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));
        tracing::debug!(
            "  mip slots: changed {changed} (swap-ins per frame: loads {:.1}, drops {:.1}, no change {:.1}); reversed \
             within {REVERSAL} frames {reversing} slots, {reversals} times; asks per frame {:.1} (added {:.1}, refused \
             for the job's pages {:.2}, its ring {:.2}; for more levels than last queued {:.1}, fewer {:.1}); \
             eligibility per frame {:.1}, refused unforced by the fresh-load limit {:.2}, the entry limit {:.2}, the \
             page limit {:.2}, one job per texture {:.2}, forced {:.2}",
            per(N::Loads),
            per(N::Drops),
            per(N::Same),
            per(N::Asked),
            per(N::Added),
            per(N::AskPages),
            per(N::AskRing),
            per(N::AskMore),
            per(N::AskFewer),
            per(N::Eligible),
            per(N::RefusedFresh),
            per(N::RefusedEntries),
            per(N::RefusedPages),
            per(N::RefusedOneJob),
            per(N::RefusedForced),
        );
        // SAFETY: the title's globals.
        let (view, scales, bias) = unsafe {
            (read::<[f32; 2]>(at.view), read::<[f32; 4]>(at.scales), read::<f32>(at.mip_bias))
        };
        // SAFETY: the same.
        let width = unsafe { read::<u32>(at.view + 8) };
        tracing::debug!(
            "  mip stream scales, as the title holds them now: viewport {width} wide, aspect {:.3}, field of view \
             {:.2}; projected scale {:.4} against {:.4} at 3840x2160 (the scan's distance scale {:.3}); the \
             samplers' global mip bias {bias:.3}, so the bands' scale {:.3}; the title's speed at or over the \
             one it lowers rising bands from ({:.2}) in {} of {} frames, the greatest {:.2}",
            view[1],
            view[0],
            scales[1],
            scales[0],
            if scales[0] != 0.0 { scales[1] / scales[0] } else { 0.0 },
            scales[3],
            // SAFETY: the title's global.
            unsafe { read::<f32>(at.motion + 0x30) },
            AT_SPEED[0].swap(0, Relaxed),
            c[N::Frames as usize],
            AT_SPEED[1].swap(0, Relaxed) as f64 / 1000.0,
        );
        tracing::debug!(
            "  mip stream memory: starved now {starved}, in {} of {} frames; pressure now {pressure}, in {} frames; \
             reserve {:.1} MB; pool used {:.1} MB of a budget of {:.1} MB; frame step {step_now} ms (least {}, most \
             {}); budget lowering per frame {:.2} calls, shortfall {:.2} MB, saved {:.2} MB; records timed out per \
             frame {:.1}, other handle releases {:.1}, records made {:.1}; owner band changes per frame finer {:.1}, \
             coarser {:.1}",
            c[N::StarvedFrames as usize],
            c[N::Frames as usize],
            c[N::PressureFrames as usize],
            mb(reserve),
            mb(used),
            mb(budget),
            if step[0] == u64::MAX { 0 } else { step[0] },
            step[1],
            per(N::LowerCalls),
            mb(c[N::LowerShortfall as usize]) / frames,
            mb(c[N::LowerSaved as usize]) / frames,
            per(N::Expired),
            per(N::ReleasedElsewhere),
            per(N::RecordsMade),
            per(N::BandFiner),
            per(N::BandCoarser),
        );
        for (index, reversals, all, (w, h, format, levels), history) in top.iter().take(16) {
            tracing::debug!(
                "  mip slot {index} reversed {reversals} times ({all} since the start): {w}x{h} format {format} {levels} \
                 levels; last events (+n load to n levels, -n drop, =n no change, ?n asked, @frame) {history}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{NEVER_READ, NONE_THERE, WATCH_MOST, next_lacking, shown_from_levels};

    #[test]
    fn the_watch_goes_round_the_lacking_textures() {
        let lacking: std::collections::BTreeSet<u64> = (0..WATCH_MOST as u64 + 10).collect();
        let first = next_lacking(&lacking, 0);
        assert_eq!(first.len(), WATCH_MOST);
        // The next pass starts after the last one looked at, and wraps.
        let next = next_lacking(&lacking, first[WATCH_MOST - 1] + 1);
        assert_eq!(
            next[..10],
            (WATCH_MOST as u64..WATCH_MOST as u64 + 10).collect::<Vec<_>>()[..]
        );
        assert_eq!(next[10], 0);
        // Fewer than a pass's worth: each once.
        let few: std::collections::BTreeSet<u64> = [5, 9].into_iter().collect();
        assert_eq!(next_lacking(&few, 7), vec![9, 5]);
    }

    #[test]
    fn views_start_at_the_first_level_with_bytes() {
        // All there, or never read: the levels held.
        assert_eq!(shown_from_levels(0, 0, 12), 0);
        assert_eq!(shown_from_levels(2, 2, 12), 2);
        assert_eq!(shown_from_levels(2, NEVER_READ, 12), 2);
        // Not even the smallest level there: nothing coarser to show.
        assert_eq!(shown_from_levels(2, NONE_THERE, 12), 2);
        // Finer levels lacking: from the first one with bytes, up to the
        // host texture's last level.
        assert_eq!(shown_from_levels(0, 3, 12), 3);
        assert_eq!(shown_from_levels(2, 11, 12), 11);
        // Past the host texture's levels: the levels held.
        assert_eq!(shown_from_levels(2, 12, 12), 2);
    }

    #[test]
    fn a_cut_short_of_room_takes_a_spare_waits_for_a_making_or_makes() {
        use super::{Short, short};
        // A spare: taken, whatever is being made and however long it waited.
        for spares in [1, 2] {
            for making in [false, true] {
                for waited_out in [false, true] {
                    assert_eq!(short(spares, making, waited_out), Short::Spare, "{spares} {making} {waited_out}");
                }
            }
        }
        // None, another's making: waited for, until the wait is out.
        assert_eq!(short(0, true, false), Short::Wait);
        assert_eq!(short(0, true, true), Short::Make);
        // None and none being made: made here.
        assert_eq!(short(0, false, false), Short::Make);
        assert_eq!(short(0, false, true), Short::Make);
    }

    #[test]
    fn a_wait_for_another_making_is_out_at_two_seconds() {
        use super::{ARENA_WAIT, waited_out};
        use std::time::{Duration, Instant};
        assert_eq!(ARENA_WAIT, Duration::from_secs(2));
        let since = Instant::now();
        assert!(!waited_out(since, since));
        assert!(!waited_out(since, since + ARENA_WAIT - Duration::from_nanos(1)));
        assert!(waited_out(since, since + ARENA_WAIT));
        assert!(waited_out(since, since + ARENA_WAIT * 3));
        // A clock read before the wait began: not out.
        assert!(!waited_out(since + Duration::from_millis(1), since));
    }

    #[test]
    fn the_next_arena_is_made_ahead_past_a_quarter_cut_or_while_a_spare_lacks() {
        use super::{ARENA, SPARES, ahead};
        assert_eq!(SPARES, 2);
        let quarter = ARENA / 4;
        // No spare: from past a quarter of the arena cut.
        assert!(!ahead(Some(0), 0, false));
        assert!(!ahead(Some(quarter), 0, false));
        assert!(ahead(Some(quarter + 1), 0, false));
        assert!(ahead(Some(ARENA), 0, false));
        // One spare: topped up to two wherever the cut is.
        assert!(ahead(Some(0), 1, false));
        assert!(ahead(Some(quarter), 1, false));
        assert!(ahead(Some(ARENA), 1, false));
        // Two spares (or more): none.
        for spares in [SPARES, SPARES + 1] {
            for used in [0, quarter, quarter + 1, ARENA] {
                assert!(!ahead(Some(used), spares, false), "{used} {spares}");
            }
        }
        // One being made: none more, however much is cut.
        for spares in [0, 1] {
            for used in [0, quarter + 1, ARENA] {
                assert!(!ahead(Some(used), spares, true), "{used} {spares}");
            }
        }
        // No arena yet: none (the first cut short of room makes it).
        for spares in [0, 1, SPARES] {
            assert!(!ahead(None, spares, false), "{spares}");
        }
    }

    #[test]
    fn the_arena_thread_rests_a_second_after_an_arena_not_made() {
        use super::{AHEAD_REST_US, ahead_rests};
        assert_eq!(AHEAD_REST_US, 1_000_000);
        let failed = 7_000_000;
        // None not made since the last made: no rest.
        assert!(!ahead_rests(0, 0));
        assert!(!ahead_rests(0, failed));
        // Up to a second after: resting; from a second on: asked again.
        assert!(ahead_rests(failed, failed));
        assert!(ahead_rests(failed, failed + AHEAD_REST_US - 1));
        assert!(!ahead_rests(failed, failed + AHEAD_REST_US));
        assert!(!ahead_rests(failed, failed + 10 * AHEAD_REST_US));
        // A clock read before the failure was noted: resting.
        assert!(ahead_rests(failed, failed - 1));
    }

    #[test]
    fn the_arena_thread_stops_after_tries_over_seconds_or_at_once_on_a_removed_device() {
        use super::{AHEAD_GIVE_UP, AHEAD_SPAN_US, AHEAD_TRIES, Failures, stop_ahead};
        assert_eq!((AHEAD_TRIES, AHEAD_SPAN_US, AHEAD_GIVE_UP), (4, 5_000_000, 16));
        let first_us = 3_000_000;
        let series = |count, last_us| Failures { count, first_us, last_us, since_made: count };
        // Enough tries, too close together (a moment's shortage): on.
        assert!(!stop_ahead(series(AHEAD_TRIES, first_us), false));
        assert!(!stop_ahead(series(AHEAD_TRIES, first_us + AHEAD_SPAN_US - 1), false));
        assert!(!stop_ahead(series(AHEAD_GIVE_UP - 1, first_us + AHEAD_SPAN_US - 1), false));
        // As many as give up, however close together: stopped.
        assert!(stop_ahead(series(AHEAD_GIVE_UP, first_us), false));
        // Enough tries over the span: stopped.
        assert!(stop_ahead(series(AHEAD_TRIES, first_us + AHEAD_SPAN_US), false));
        assert!(stop_ahead(series(AHEAD_TRIES + 2, first_us + 60 * AHEAD_SPAN_US), false));
        // Over the span, too few tries: on.
        assert!(!stop_ahead(series(1, first_us + 60 * AHEAD_SPAN_US), false));
        assert!(!stop_ahead(series(AHEAD_TRIES - 1, first_us + AHEAD_SPAN_US), false));
        // None, or one: on; the device removed or the run ending: at once.
        assert!(!stop_ahead(Failures::default(), false));
        assert!(stop_ahead(series(1, first_us), true));
        assert!(stop_ahead(Failures::default(), true));
    }

    #[test]
    fn a_series_of_arenas_not_made_begins_again_after_a_gap_over_the_span() {
        use super::{AHEAD_SPAN_US, Failures, stop_ahead};
        const S: u64 = 1_000_000;
        let after = |times: &[u64]| times.iter().fold(Failures::default(), |f, &at| f.one_more(at));
        // The first.
        assert_eq!(after(&[7 * S]), Failures { count: 1, first_us: 7 * S, last_us: 7 * S, since_made: 1 });
        // A gap of the span exactly: the same series; a microsecond more: a new one.
        let two = Failures { count: 2, first_us: S, last_us: S + AHEAD_SPAN_US, since_made: 2 };
        assert_eq!(after(&[S, S + AHEAD_SPAN_US]), two);
        let late = S + AHEAD_SPAN_US + 1;
        assert_eq!(after(&[S, late]), Failures { count: 1, first_us: late, last_us: late, since_made: 2 });
        // One at 0, a quiet minute, then a shortage from 60 s: the series is
        // the shortage's, and it stops only once it lasts 5 s.
        let shortage = Failures { count: 3, first_us: 60 * S, last_us: 62 * S, since_made: 4 };
        assert_eq!(after(&[0, 60 * S, 61 * S, 62 * S]), shortage);
        assert!(!stop_ahead(after(&[0, 60 * S, 61 * S, 62 * S]), false));
        assert!(!stop_ahead(after(&[0, 60 * S, 61 * S, 62 * S, 63 * S]), false));
        assert!(!stop_ahead(after(&[0, 60 * S, 61 * S, 62 * S, 63 * S, 64 * S]), false));
        assert!(stop_ahead(after(&[0, 60 * S, 61 * S, 62 * S, 63 * S, 64 * S, 65 * S]), false));
        // Every 4 s (each gap within the span): one series, stopped at 12 s.
        assert!(!stop_ahead(after(&[0, 4 * S, 8 * S]), false));
        assert!(stop_ahead(after(&[0, 4 * S, 8 * S, 12 * S]), false));
    }

    /// The arena thread's failures through [`super::ahead_tried`], as it counts them:
    /// an arena made between failures ends both the series and the count since
    /// the last made, so a shortage that would have stopped it does not.
    #[test]
    fn an_arena_made_ends_the_failures_before_it() {
        use super::{AHEAD_GIVE_UP, Failures, ahead_tried};
        const S: u64 = 1_000_000;
        let run = |tries: &[(u64, bool)]| {
            tries.iter().fold((Failures::default(), false), |(f, stopped), &(at, made)| {
                let (f, stop) = ahead_tried(f, made, false, at);
                (f, stopped || stop)
            })
        };
        // Failures at 0, 2, 4 and 6 s: a series of four over 6 s, stopped.
        assert!(run(&[(0, false), (2 * S, false), (4 * S, false), (6 * S, false)]).1);
        // An arena made at 5 s: the failure at 6 s is the first of a new
        // series and the first since the last made; not stopped.
        let (f, stopped) = run(&[(0, false), (2 * S, false), (4 * S, false), (5 * S, true), (6 * S, false)]);
        assert!(!stopped);
        assert_eq!(f, Failures { count: 1, first_us: 6 * S, last_us: 6 * S, since_made: 1 });
        // A made try leaves none, however many before.
        let many = Failures { count: 9, first_us: 1, last_us: 2, since_made: 15 };
        assert_eq!(ahead_tried(many, true, false, 3), (Failures::default(), false));
        // A removed device stops at the first failure, not at a made try.
        assert!(ahead_tried(Failures::default(), false, true, S).1);
        assert!(!ahead_tried(Failures::default(), true, true, S).1);

        // Failures 6 s apart never make a series, but stop at the give-up
        // count since the last made: on at 15, stopped at 16.
        let spaced = |n: u64| (0..n).map(|i| (i * 6 * S, false)).collect::<Vec<_>>();
        let (f, stopped) = run(&spaced(u64::from(AHEAD_GIVE_UP) - 1));
        assert!(!stopped);
        assert_eq!((f.count, f.since_made), (1, AHEAD_GIVE_UP - 1));
        assert!(run(&spaced(u64::from(AHEAD_GIVE_UP))).1);
        // One made among them starts the count again: 15 failures, one made,
        // 15 more: on.
        let mut tries = spaced(15);
        tries.push((90 * S, true));
        tries.extend((0..15).map(|i| ((100 + i * 6) * S, false)));
        assert!(!run(&tries).1);
    }

    /// A panic anywhere in the arena thread's answer to an ask
    /// ([`super::answer_ask`]) stops the thread before `making` is cleared,
    /// and wakes a waiter; where the answer had cleared `making` already
    /// (another's making may have begun since), it is left as it is; an
    /// answer that returns leaves all to it. On a queue of the test's own.
    #[test]
    fn an_arena_answer_that_panics_stops_clears_and_wakes() {
        use super::{Queue, answer_ask};
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        use std::sync::{Condvar, Mutex};
        use std::time::{Duration, Instant};
        static Q: Mutex<Option<Queue>> = Mutex::new(None);
        static MADE: Condvar = Condvar::new();
        static STOPPED: AtomicBool = AtomicBool::new(false);
        let making = || Q.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|q| q.making);

        // Returned: nothing touched.
        *Q.lock().unwrap() = Some(Queue { making: true, ..Queue::default() });
        answer_ask(&STOPPED, &Q, &MADE, |_| {});
        assert!(making() && !STOPPED.load(Relaxed));

        // Panicked before clearing: stopped, cleared, the waiter woken long
        // before its own 30 s.
        let (ready, waiting) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let began = Instant::now();
            let mut g = Q.lock().unwrap_or_else(|e| e.into_inner());
            while g.as_ref().is_some_and(|q| q.making) {
                // Said under the lock: the answer takes it once this waits.
                _ = ready.send(());
                g = MADE.wait_timeout(g, Duration::from_secs(30)).unwrap_or_else(|e| e.into_inner()).0;
                assert!(began.elapsed() < Duration::from_secs(20), "the waiter was not woken");
            }
            began.elapsed()
        });
        waiting.recv().expect("the waiter waits");
        answer_ask(&STOPPED, &Q, &MADE, |_| panic!("an arena answer that panics"));
        assert!(STOPPED.load(Relaxed));
        assert!(!making());
        assert!(waiter.join().expect("the waiter") < Duration::from_secs(10));

        // Panicked after clearing, another's making begun since: left set.
        STOPPED.store(false, Relaxed);
        answer_ask(&STOPPED, &Q, &MADE, |cleared| {
            *cleared = true;
            Q.lock().unwrap_or_else(|e| e.into_inner()).as_mut().expect("the queue").making = true;
            panic!("an arena answer that panics after clearing");
        });
        assert!(STOPPED.load(Relaxed) && making());

        // A payload whose drop panics: let go of, and answer_ask returns.
        struct Loud;
        impl Drop for Loud {
            fn drop(&mut self) {
                panic!("a panic payload whose drop panics");
            }
        }
        STOPPED.store(false, Relaxed);
        answer_ask(&STOPPED, &Q, &MADE, |_| std::panic::panic_any(Loud));
        assert!(STOPPED.load(Relaxed) && !making());
    }

    #[test]
    fn a_long_wait_for_an_arena_is_said_once_in_ten_seconds_at_most() {
        use super::{LONG_WAIT_EVERY_US, LONG_WAIT_US, NEVER_SAID, long_wait_said};
        assert_eq!((LONG_WAIT_US, LONG_WAIT_EVERY_US), (100_000, 10_000_000));
        let now = 50_000_000;
        // Up to 100 ms: never said.
        assert!(!long_wait_said(LONG_WAIT_US, now, NEVER_SAID));
        assert!(!long_wait_said(0, now, NEVER_SAID));
        // Over it: the first at once.
        assert!(long_wait_said(LONG_WAIT_US + 1, now, NEVER_SAID));
        assert!(long_wait_said(LONG_WAIT_US + 1, 0, NEVER_SAID));
        // Then 10 s after the last said.
        assert!(!long_wait_said(2_000_000, now, now));
        assert!(!long_wait_said(2_000_000, now + LONG_WAIT_EVERY_US - 1, now));
        assert!(long_wait_said(2_000_000, now + LONG_WAIT_EVERY_US, now));
        // A clock read before the last said (another thread's): not said.
        assert!(!long_wait_said(2_000_000, now - 1, now));
    }

    /// A cut whose `then` panics leaves no arena said to be made with no
    /// ask on its way to the arena thread: else every cut short of room
    /// after it would wait [`super::ARENA_WAIT`] for it, for the run. Its
    /// arena's buffer is made on the software adapter.
    #[test]
    fn a_cut_whose_then_panics_leaves_no_making_without_an_ask() {
        use super::{ARENA, Arena, PLACEMENT, QUEUE, Queue, upload_then};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
        // Turned off where the test runs: no cut asks.
        if !crate::perf_flags::upload_arena_shared() || !crate::perf_flags::upload_arena_ahead() {
            return;
        }
        // SAFETY: plain factory, device and buffer creation; the buffer is
        // mapped whole, as `Host::upload_buffer`'s.
        let (buffer, data) = unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("DXGI factory");
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().expect("software adapter");
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).expect("D3D12 device on WARP");
            let device = device.expect("device");
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: ARENA,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut buffer: Option<ID3D12Resource> = None;
            let state = D3D12_RESOURCE_STATE_GENERIC_READ;
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut buffer)
                .expect("upload buffer");
            let buffer = buffer.expect("buffer");
            let mut data = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut data)).expect("Map");
            (buffer, data.cast::<u8>())
        };
        // Half the arena cut, no spare, none being made: a cut asks for the
        // next arena.
        let queue = Queue { arena: Some(Arena { buffer, data, used: ARENA / 2 }), ..Queue::default() };
        *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = Some(queue);
        // (The panic's message on the test's output is this one's.)
        let cut = std::panic::catch_unwind(|| -> Option<()> {
            upload_then(PLACEMENT, |_| true, |_, _| panic!("a cut's then that panics"))
        });
        assert!(cut.is_err());
        let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let q = g.as_mut().expect("the queue");
        assert!(!q.making, "an arena said to be made, and no ask on its way");
        // The next cut asks itself, and waits for none.
        assert!(q.make_ahead());
        *g = None;
        drop(g);
        QUEUE.clear_poison();
    }
}

/// Review r1 of #83b, findings 1 and 2: what a slot showing a mip handle is
/// made of, through the registry's own calls in the order the layer makes
/// them (`crate::mips` `exchange`, `Host::texture_send`, the descriptor
/// makings). No host: a drain is its calls on the registry.
#[cfg(test)]
mod handle_publish_tests {
    use super::*;

    const KEY_H: [u32; 14] = [3, 0, 0, 0, 256, 0, 256, 4 << 16 | 1, 28, 1, 0, 0, 0, 0];
    const KEY_X: [u32; 14] = [3, 0, 0, 0, 256, 0, 256, 4 << 16 | 1, 71, 1, 0, 0, 0, 0];

    // Handles and title slots of these tests alone: the registry is the
    // process's.
    static NEXT: AtomicU64 = AtomicU64::new(0x00C0_0000);
    fn fresh_handle() -> u64 {
        crate::mips::HANDLE | NEXT.fetch_add(1, Relaxed)
    }
    fn fresh_slot() -> u64 {
        0x7E00_0000_0000 + NEXT.fetch_add(1, Relaxed) * 8
    }

    /// The title's 2D view of every level of `key`'s texture at `handle`.
    fn view(key: &[u32; 14], handle: u64) -> View {
        let mut d = [0u32; 16];
        d[0] = key[8];
        d[1] = 4;
        d[5] = u32::MAX;
        d[10] = handle as u32;
        d[11] = (handle >> 32) as u32;
        View::Placed(false, *key, d)
    }

    fn texture(key: &[u32; 14]) -> (Arc<Shape>, Arc<Hosted>) {
        let shape = handle_shape(key, 0).expect("a layout");
        let hosted = Hosted::for_test(&shape);
        (shape, hosted)
    }

    /// What a making of the slot from its record reads, as
    /// `crate::descriptor::host` `make_from` makes it.
    enum Made {
        Kept,
        Null,
        Shows(Arc<Hosted>),
    }

    fn make(slot: u64, record: u64, v: &View) -> Made {
        match hold(slot, record, v, false) {
            Hold::Keep => Made::Kept,
            Hold::Make(_, found) => match found.texture {
                Ok((hosted, _)) => Made::Shows(hosted),
                Err(_) => {
                    unshown(slot);
                    Made::Null
                }
            },
        }
    }

    /// Whether the drain that sent `handle`'s texture makes `slot` again
    /// (`Host::texture_send`: the slots showing the handle, then the held
    /// slots due). [`due`] is the process's: the others it marks due are
    /// other tests' slots, made at their next making (as they are due).
    fn drain_makes(handle: u64, slot: u64) -> bool {
        let showing = slots_showing(handle).contains(&slot);
        due().contains(&slot) || showing
    }

    /// The tests that hold the registry's lock or the held slots' while
    /// other threads make slots, one at a time: each would hold the lock the
    /// other's threads wait for (review r5 of #83b, N1).
    static LOCK_TESTS: Mutex<()> = Mutex::new(());

    /// Textures a test sets sent, as a drain on another thread would, when
    /// [`hold`] has read the registry for the slot (between `find` and the
    /// rest of the judgement): (slot, texture, submission).
    static BETWEEN: Mutex<Vec<(u64, Arc<Hosted>, u64)>> = Mutex::new(Vec::new());

    /// [`hold`]'s hook (tests only), after `find` under the registry's lock.
    pub(super) fn between_reads(slot: u64) {
        let mut between = BETWEEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = between.iter().position(|(s, _, _)| *s == slot) {
            let (_, hosted, number) = between.swap_remove(i);
            hosted.set_sent(number);
        }
    }

    /// The rule of #83: a slot is never made of a texture no drain has
    /// sent (its copies not ahead of every list that can read it).
    fn never_unsent(made: &Made) {
        if let Made::Shows(t) = made {
            assert_ne!(t.sent.load(Relaxed), 0, "a slot made of a texture whose copies were not sent");
        }
    }

    /// Finding 1. A live slot showing another texture (another format) is
    /// written with the view of a handle whose first texture a retry
    /// exchanges after the drain took the queued ops: that drain's making
    /// must not show it; the drain that sends it makes the slot.
    #[test]
    fn a_reused_slot_never_shows_an_unsent_first_texture() {
        let (hx, hh, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
        let (sx, x) = texture(&KEY_X);
        x.set_sent(1);
        handle_shows(hx, KEY_X, 0, sx, x.clone());
        assert!(matches!(make(slot, 1, &view(&KEY_X, hx)), Made::Shows(t) if Arc::ptr_eq(&t, &x)));
        // Drain N has taken the ops; the retry thread exchanges H now.
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        // Drain N makes the title's write of H's view over the slot.
        let made = make(slot, 2, &view(&KEY_H, hh));
        never_unsent(&made);
        // Drain N + 1 sends H's copies, then makes the slots of H again.
        h.set_sent(1);
        handle_sent(hh, &h);
        assert!(drain_makes(hh, slot), "the slot is made again once H is sent");
        assert!(matches!(make(slot, 2, &view(&KEY_H, hh)), Made::Shows(t) if Arc::ptr_eq(&t, &h)));
        not_shown(slot);
        handle_released(hh);
        handle_released(hx);
    }

    /// Finding 2. A slot made null while its handle had no texture yet
    /// (the title saw its reads done, the change waited for a retry) is
    /// made again by the drain that sends the handle's first texture: no
    /// list keeps reading it null by index.
    #[test]
    fn a_slot_nulled_before_the_first_texture_is_made_at_its_drain() {
        let (hh, slot) = (fresh_handle(), fresh_slot());
        let (sh, h) = texture(&KEY_H);
        assert!(matches!(make(slot, 1, &view(&KEY_H, hh)), Made::Null));
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        h.set_sent(1);
        handle_sent(hh, &h);
        assert!(slots_showing(hh).contains(&slot), "the nulled slot is made again");
        assert!(matches!(make(slot, 1, &view(&KEY_H, hh)), Made::Shows(t) if Arc::ptr_eq(&t, &h)));
        not_shown(slot);
        handle_released(hh);
    }

    /// A slot nulled for a handle and then given to another texture is
    /// that texture's: the handle's drain does not take it.
    #[test]
    fn a_reused_null_slot_is_not_made_again_for_the_handle() {
        let (hh, hx, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
        assert!(matches!(make(slot, 1, &view(&KEY_H, hh)), Made::Null));
        let (sx, x) = texture(&KEY_X);
        x.set_sent(1);
        handle_shows(hx, KEY_X, 0, sx, x.clone());
        assert!(matches!(make(slot, 2, &view(&KEY_X, hx)), Made::Shows(_)));
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        h.set_sent(1);
        handle_sent(hh, &h);
        assert!(!slots_showing(hh).contains(&slot));
        not_shown(slot);
        handle_released(hh);
        handle_released(hx);
    }

    /// Review r2, N1. A slot noted null for a handle and then given a
    /// buffer view (`crate::descriptor::host` `make_from`: a buffer view
    /// over a slot made from nothing, or a record that names no view, both
    /// end in [`not_held`]) is not the handle's: its drain must not make
    /// it, which would make the live buffer view null for that submission.
    #[test]
    fn a_noted_slot_given_a_buffer_view_is_not_made_by_the_drain() {
        let (hh, slot) = (fresh_handle(), fresh_slot());
        assert!(matches!(make(slot, 1, &view(&KEY_H, hh)), Made::Null));
        not_held(slot);
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        h.set_sent(1);
        handle_sent(hh, &h);
        assert!(!slots_showing(hh).contains(&slot), "the drain makes a slot that holds a buffer view");
        not_shown(slot);
        handle_released(hh);
    }

    /// Review r2, N1. A slot noted null for a handle and then freed by the
    /// title ([`slot_freed`]) is not the handle's: the pool gives it to any
    /// view, which the handle's drain must not make.
    #[test]
    fn a_freed_noted_slot_is_not_made_by_the_drain() {
        let (hh, slot) = (fresh_handle(), fresh_slot());
        assert!(matches!(make(slot, 1, &view(&KEY_H, hh)), Made::Null));
        slot_freed(slot);
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        h.set_sent(1);
        handle_sent(hh, &h);
        assert!(!slots_showing(hh).contains(&slot), "the drain makes a slot the title freed");
        not_shown(slot);
        handle_released(hh);
    }

    /// Review r3, N2, row 1. A slot that showed nothing of the registry,
    /// written with the view of a handle whose first texture waits for its
    /// drain, is held as it is, as main holds it (r3 made it null: a view
    /// the slot showed that is not the registry's went with it); the drain
    /// that sends the texture makes it once its copy runs first.
    #[test]
    fn n2_row1_a_slot_that_showed_nothing_is_held_as_on_main() {
        let (hh, slot) = (fresh_handle(), fresh_slot());
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        let made = make(slot, 1, &view(&KEY_H, hh));
        never_unsent(&made);
        assert!(matches!(made, Made::Kept), "the slot is made null where main holds it as it is");
        // Its drain, every submission before it finished: made of it.
        h.set_sent(1);
        handle_sent(hh, &h);
        assert!(drain_makes(hh, slot), "the drain that sends the texture does not make the slot");
        assert!(matches!(make(slot, 1, &view(&KEY_H, hh)), Made::Shows(t) if Arc::ptr_eq(&t, &h)));
        not_shown(slot);
        handle_released(hh);
    }

    /// Review r3, N2, row 2. A live slot showing another texture, written
    /// with the view of a handle whose first texture waits for its drain,
    /// keeps showing the other texture until that drain (main made it of
    /// the new texture at once, read unfilled by lists before the drain),
    /// and the drain makes it of the new one ahead of its submission's
    /// lists, also with a submission before it still running: shown from
    /// that submission, as on main. (r3: null from the write, then held
    /// until every submission before the drain had finished.)
    #[test]
    fn n2_row2_a_slot_of_another_texture_shows_the_first_texture_from_its_drain() {
        let (hx, hh, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
        let (sx, x) = texture(&KEY_X);
        x.set_sent(1);
        handle_shows(hx, KEY_X, 0, sx, x.clone());
        assert!(matches!(make(slot, 1, &view(&KEY_X, hx)), Made::Shows(t) if Arc::ptr_eq(&t, &x)));
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        let made = make(slot, 2, &view(&KEY_H, hh));
        never_unsent(&made);
        assert!(matches!(made, Made::Kept), "a slot that showed another texture is made null");
        // A bind before the drain: the other texture still.
        assert!(matches!(make(slot, 2, &view(&KEY_H, hh)), Made::Kept));
        // The drain ahead of submission 2 sends it; submission 1 has not
        // finished (none has, in a test).
        h.set_sent(2);
        handle_sent(hh, &h);
        assert!(drain_makes(hh, slot), "the drain that sends the texture does not make the slot");
        assert!(
            matches!(make(slot, 2, &view(&KEY_H, hh)), Made::Shows(t) if Arc::ptr_eq(&t, &h)),
            "the first texture shown later than on main"
        );
        not_shown(slot);
        handle_released(hh);
        handle_released(hx);
    }

    /// Review r3, N2, row 3. The title's own slot showing a texture at its
    /// old place, written with its swap-in view at a handle whose first
    /// texture waits (the same texture: [`same_but_place`]), keeps showing
    /// it, held until the new texture's copy runs before every list that
    /// can read the slot, as on main. (r3: null from the write, a texture
    /// on screen gone black.)
    #[test]
    fn n2_row3_a_texture_shown_at_its_old_place_is_kept_not_made_null() {
        let (hx, hh, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
        let (sx, x) = texture(&KEY_H);
        x.set_sent(1);
        handle_shows(hx, KEY_H, 0, sx, x.clone());
        assert!(matches!(make(slot, 1, &view(&KEY_H, hx)), Made::Shows(t) if Arc::ptr_eq(&t, &x)));
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        // The title's own record: its swap-in view.
        slot_writing(slot, 2);
        let made = make(slot, 2, &view(&KEY_H, hh));
        never_unsent(&made);
        assert!(matches!(made, Made::Kept), "the texture the slot shows is made null");
        // Its drain, with a submission before it still running: still
        // held on the old place, as main holds it.
        h.set_sent(2);
        handle_sent(hh, &h);
        let _ = drain_makes(hh, slot);
        assert!(matches!(make(slot, 2, &view(&KEY_H, hh)), Made::Kept), "made before its copy runs first");
        slot_freed(slot);
        handle_released(hh);
        handle_released(hx);
    }

    /// Review r3, R1. With a slot noted null for a handle, a buffer view
    /// written over another slot ([`not_held`], on the draw path) takes no
    /// lock of the registry, as on main. (r3 took it whenever any slot was
    /// noted.) Tried on a few slots: one may share a noted slot's count.
    #[test]
    fn not_held_takes_no_registry_lock_for_a_slot_not_noted() {
        use std::sync::mpsc;
        use std::time::Duration;
        let _serial = LOCK_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (hh, noted) = (fresh_handle(), fresh_slot());
        assert!(matches!(make(noted, 1, &view(&KEY_H, hh)), Made::Null));
        let guard = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let mut threads = Vec::new();
        let mut free = false;
        for _ in 0..8 {
            let slot = fresh_slot();
            let (tx, rx) = mpsc::channel();
            threads.push(std::thread::spawn(move || {
                not_held(slot);
                let _ = tx.send(());
            }));
            if rx.recv_timeout(Duration::from_secs(1)).is_ok() {
                free = true;
                break;
            }
        }
        drop(guard);
        for t in threads {
            t.join().unwrap();
        }
        assert!(free, "not_held waits for the registry's lock");
        not_shown(noted);
        handle_released(hh);
    }

    /// A handle released while its first texture waits for its drain:
    /// that drain does not bring it back.
    #[test]
    fn a_released_handle_keeps_no_waiting_texture() {
        let (hh, slot) = (fresh_handle(), fresh_slot());
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        handle_released(hh);
        h.set_sent(1);
        handle_sent(hh, &h);
        assert!(matches!(make(slot, 1, &view(&KEY_H, hh)), Made::Null));
        assert_eq!(h.entries.load(Relaxed), 0);
        assert!(h.left.load(Relaxed));
        not_shown(slot);
    }

    /// What the title's record at a slot of the threaded test names.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Rec {
        /// The view of a texture of another format, at a handle of its own.
        Other,
        /// The view of the slot's mip handle.
        Handle,
        /// A buffer view (no texture of the registry).
        Buffer,
        /// Nothing: the title freed the slot.
        Freed,
    }

    /// A slot of the threaded test's heap: what the title's record names,
    /// what the host slot shows of the registry, and the count of its
    /// handle's releases when the title last wrote its view.
    type Heaped = (Rec, Option<Arc<Hosted>>, u64);

    /// A host slot after a making: what it shows of the registry.
    fn apply(content: &mut Option<Arc<Hosted>>, made: Made) {
        match made {
            Made::Shows(t) => *content = Some(t),
            Made::Null => *content = None,
            Made::Kept => {}
        }
    }

    /// One drain: the queued shows sent, then the slots showing their
    /// handles made again, under the heap's lock (`crate::descriptor::host`
    /// makes a slot under it; held here for the whole drain, so that a
    /// title write between the drain's list and its making, which the host
    /// makes from the new record, is not taken for a stale note). Every
    /// slot the drain makes is one whose record names its handle (N1).
    fn drain(
        ops: &Mutex<Vec<(u64, Arc<Hosted>)>>, heap: &Mutex<Vec<Heaped>>, handles: &[u64], slots: &[u64],
    ) -> u64 {
        let taken = std::mem::take(&mut *ops.lock().unwrap());
        let mut heap = heap.lock().unwrap();
        for (h, hosted) in &taken {
            // (Sent ahead of every list: `copied_before_any_reader`.)
            hosted.set_sent(1);
            handle_sent(*h, hosted);
        }
        let mut remade = 0;
        for (h, _) in &taken {
            for slot in slots_showing(*h) {
                let i = slots.iter().position(|&s| s == slot).expect("a slot of the test");
                assert_eq!(handles[i], *h, "a slot made for another handle");
                assert_eq!(heap[i].0, Rec::Handle, "the drain makes a slot whose record is not the handle's view");
                let m = make(slot, 1, &view(&KEY_H, handles[i]));
                never_unsent(&m);
                apply(&mut heap[i].1, m);
                remade += 1;
            }
        }
        // Then the held slots due (others' are other tests').
        for slot in due() {
            let Some(i) = slots.iter().position(|&s| s == slot) else { continue };
            assert_eq!(heap[i].0, Rec::Handle, "a held slot whose record is not the handle's view");
            let m = make(slot, 1, &view(&KEY_H, handles[i]));
            never_unsent(&m);
            apply(&mut heap[i].1, m);
            remade += 1;
        }
        remade
    }

    /// Exchanges (a storage worker's or the retry thread's), drains and the
    /// title's slot writes on three threads at once, handles released and
    /// given a first texture again all along, slots given to another
    /// texture, to a buffer view, freed: no making, the title's or a
    /// drain's, ever shows an unsent texture; a drain makes only slots
    /// whose record names its handle (review r2, N1); and once the last
    /// textures are sent, every slot whose record names its handle shows
    /// the handle's texture (made, not left null). Bounded (about a
    /// second).
    #[test]
    fn drains_exchanges_and_makings_on_threads() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        use std::time::{Duration, Instant};
        const HANDLES: usize = 16;
        let handles: Vec<u64> = (0..HANDLES).map(|_| fresh_handle()).collect();
        let slots: Vec<u64> = (0..HANDLES).map(|_| fresh_slot()).collect();
        let shape = handle_shape(&KEY_H, 0).unwrap();
        // Each slot is given in turn to a texture of another format at a
        // handle of its own (sent long ago) and to its handle's view: a
        // slot that showed another texture is made at once ([`hold`]).
        let others: Vec<u64> = (0..HANDLES).map(|_| fresh_handle()).collect();
        let (sx, x) = texture(&KEY_X);
        x.set_sent(1);
        for &o in &others {
            handle_shows(o, KEY_X, 0, sx.clone(), x.clone());
        }
        // The ops queue (`crate::mips` `OPS`): an exchange queues its show
        // under it, as it calls `handle_shows`.
        let ops: Mutex<Vec<(u64, Arc<Hosted>)>> = Mutex::default();
        // The heap: each slot's record and what its host slot shows.
        let heap: Mutex<Vec<Heaped>> = Mutex::new(vec![(Rec::Freed, None, 0); HANDLES]);
        // Each handle's releases.
        let releases: Vec<AtomicU64> = (0..HANDLES).map(|_| AtomicU64::new(0)).collect();
        let stop = AtomicBool::new(false);
        let end = Instant::now() + Duration::from_millis(1000);
        let (made, remade, buffers, freed) =
            (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
        let exchange = |h: u64| {
            let hosted = Hosted::for_test(&shape);
            let mut q = ops.lock().unwrap();
            handle_shows(h, KEY_H, 0, shape.clone(), hosted.clone());
            q.push((h, hosted));
        };
        std::thread::scope(|scope| {
            // The exchanges, and the releases that make the next one a
            // handle's first again.
            scope.spawn(|| {
                let mut round = 0u64;
                while Instant::now() < end {
                    for &h in &handles {
                        exchange(h);
                    }
                    round += 1;
                    if round.is_multiple_of(3) {
                        // (Its ops stay queued: the drain sends a texture
                        // of a released handle, as the host's does.)
                        for (&h, n) in handles.iter().zip(&releases) {
                            handle_released(h);
                            n.fetch_add(1, SeqCst);
                        }
                    }
                    std::thread::yield_now();
                }
                stop.store(true, Relaxed);
            });
            // The drains, a frame's gap between them: exchanges come in it.
            scope.spawn(|| {
                while !stop.load(Relaxed) {
                    remade.fetch_add(drain(&ops, &heap, &handles, &slots), Relaxed);
                    std::thread::sleep(Duration::from_micros(500));
                }
            });
            // The title's writes, each slot of its own handle, each write
            // made under the heap's lock.
            scope.spawn(|| {
                let mut round = 0usize;
                while !stop.load(Relaxed) {
                    for (i, &slot) in slots.iter().enumerate() {
                        let mut heap = heap.lock().unwrap();
                        heap[i].0 = Rec::Other;
                        let m = make(slot, 2, &view(&KEY_X, others[i]));
                        apply(&mut heap[i].1, m);
                        (heap[i].0, heap[i].2) = (Rec::Handle, releases[i].load(SeqCst));
                        let m = make(slot, 1, &view(&KEY_H, handles[i]));
                        never_unsent(&m);
                        apply(&mut heap[i].1, m);
                        made.fetch_add(1, Relaxed);
                        match (round + i) % 3 {
                            // A buffer view over it: made from nothing
                            // where the slot reads null, else no texture
                            // of the registry from here on.
                            1 => {
                                heap[i].0 = Rec::Buffer;
                                if heap[i].1.is_none() {
                                    not_held(slot);
                                } else {
                                    not_shown(slot);
                                }
                                heap[i].1 = None;
                                buffers.fetch_add(1, Relaxed);
                            }
                            // Freed where it reads null (one that shows a
                            // texture is held back from the pool).
                            2 if heap[i].1.is_none() => {
                                heap[i].0 = Rec::Freed;
                                slot_freed(slot);
                                freed.fetch_add(1, Relaxed);
                            }
                            _ => {}
                        }
                    }
                    round += 1;
                    std::thread::yield_now();
                }
            });
        });
        // The last textures, sent by a last drain: every slot whose record
        // names its handle shows the handle's texture. (Of a slot written
        // before its handle's last release: the release let it go; the host
        // never gives a released handle out again, this test does.) Then
        // once more after a last write of every slot's view.
        let check = |heap: &Mutex<Vec<Heaped>>| {
            let mut checked = 0;
            for (i, (rec, content, at)) in heap.lock().unwrap().iter().enumerate() {
                if *rec == Rec::Handle && *at == releases[i].load(SeqCst) {
                    let entry = with_registry(|r| r.entries.get(&handles[i]).map(|e| e.hosted.clone())).expect("sent");
                    assert!(content.as_ref().is_some_and(|t| Arc::ptr_eq(t, &entry)), "slot {i} of a sent handle left unmade");
                    checked += 1;
                }
            }
            checked
        };
        for &h in &handles {
            exchange(h);
        }
        remade.fetch_add(drain(&ops, &heap, &handles, &slots), Relaxed);
        let _ = check(&heap);
        for (i, &slot) in slots.iter().enumerate() {
            let mut heap = heap.lock().unwrap();
            (heap[i].0, heap[i].2) = (Rec::Handle, releases[i].load(SeqCst));
            let m = make(slot, 1, &view(&KEY_H, handles[i]));
            apply(&mut heap[i].1, m);
        }
        for &h in &handles {
            exchange(h);
        }
        remade.fetch_add(drain(&ops, &heap, &handles, &slots), Relaxed);
        assert_eq!(check(&heap), HANDLES);
        assert!(made.load(Relaxed) > 0 && remade.load(Relaxed) > 0);
        assert!(buffers.load(Relaxed) > 0 && freed.load(Relaxed) > 0);
        for ((&slot, &h), &o) in slots.iter().zip(&handles).zip(&others) {
            not_shown(slot);
            handle_released(h);
            handle_released(o);
        }
    }

    /// Review r4, S1. A view made for a list (a staged view, a list's
    /// single slot: `crate::descriptor::host` `make` -> [`lookup`]) between
    /// a handle's first exchange and its drain finds the texture, as main
    /// finds it as the entry from its exchange: the list is recorded after
    /// the exchange and runs after the drain that sends it. (r4: no
    /// texture, the first appearance one submission late.)
    #[test]
    fn r4_s1_a_list_view_finds_the_waiting_first_texture() {
        let hh = fresh_handle();
        assert!(matches!(lookup(&view(&KEY_H, hh)), Err(Miss::Creation)));
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        let between = lookup(&view(&KEY_H, hh));
        assert!(
            matches!(&between, Ok((t, _)) if Arc::ptr_eq(t, &h)),
            "a list recorded between the exchange and the drain binds no texture where main binds it"
        );
        h.set_sent(1);
        handle_sent(hh, &h);
        assert!(matches!(lookup(&view(&KEY_H, hh)), Ok((t, _)) if Arc::ptr_eq(&t, &h)));
        handle_released(hh);
    }

    /// Review r4, S1. With two waiting, a list view finds the first, as
    /// main's entry; the second once a drain sends it, as on main.
    #[test]
    fn r4_s1_a_list_view_finds_the_first_of_two_waiting() {
        let hh = fresh_handle();
        let (s1, t1) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, s1, t1.clone());
        let (s2, t2) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, s2, t2.clone());
        assert!(matches!(lookup(&view(&KEY_H, hh)), Ok((t, _)) if Arc::ptr_eq(&t, &t1)));
        t1.set_sent(1);
        handle_sent(hh, &t1);
        assert!(matches!(lookup(&view(&KEY_H, hh)), Ok((t, _)) if Arc::ptr_eq(&t, &t1)));
        t2.set_sent(2);
        handle_sent(hh, &t2);
        assert!(matches!(lookup(&view(&KEY_H, hh)), Ok((t, _)) if Arc::ptr_eq(&t, &t2)));
        handle_released(hh);
    }

    /// Review r4, S2 (its probe P1). Two exchanges of a handle wait; the
    /// drain sends the first only. Main: the first is the entry from its
    /// exchange, a slot of another texture is made of it at once and read
    /// filled from that drain's submission. The slot is made of it by that
    /// drain. (r4: held for the second, made one drain later.)
    #[test]
    fn r4_s2_two_waiting_the_drain_of_the_first_makes_the_slot() {
        let (hx, hh, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
        let (sx, x) = texture(&KEY_X);
        x.set_sent(1);
        handle_shows(hx, KEY_X, 0, sx, x.clone());
        assert!(matches!(make(slot, 1, &view(&KEY_X, hx)), Made::Shows(_)));
        let (s1, t1) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, s1, t1.clone());
        let (s2, t2) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, s2, t2.clone());
        let made = make(slot, 2, &view(&KEY_H, hh));
        never_unsent(&made);
        assert!(matches!(made, Made::Kept));
        t1.set_sent(2);
        handle_sent(hh, &t1);
        assert!(drain_makes(hh, slot), "the drain that sends the first does not make the slot");
        assert!(
            matches!(make(slot, 2, &view(&KEY_H, hh)), Made::Shows(t) if Arc::ptr_eq(&t, &t1)),
            "the handle's texture shown one drain later than on main"
        );
        // The next drain sends the second: the slot, showing the first in
        // place, is held on it until the second's copy runs first, as main
        // holds it (none has finished, in a test); never null.
        t2.set_sent(3);
        handle_sent(hh, &t2);
        assert!(drain_makes(hh, slot));
        let made = make(slot, 2, &view(&KEY_H, hh));
        assert!(matches!(&made, Made::Kept) || matches!(&made, Made::Shows(t) if Arc::ptr_eq(t, &t2)));
        slot_freed(slot);
        handle_released(hh);
        handle_released(hx);
    }

    /// Review r4, S2 (P1b). The same with a slot that showed nothing, held
    /// as main holds it: judged on the first, flipped at its drain once its
    /// copy runs first. (r4: judged on the second, held past that drain.)
    #[test]
    fn r4_s2_two_waiting_a_slot_that_showed_nothing_flips_at_the_first() {
        let (hh, slot) = (fresh_handle(), fresh_slot());
        let (s1, t1) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, s1, t1.clone());
        let (s2, t2) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, s2, t2.clone());
        let made = make(slot, 1, &view(&KEY_H, hh));
        never_unsent(&made);
        assert!(matches!(made, Made::Kept));
        t1.set_sent(1);
        handle_sent(hh, &t1);
        assert!(drain_makes(hh, slot), "the drain that sends the first does not make the slot");
        assert!(
            matches!(make(slot, 1, &view(&KEY_H, hh)), Made::Shows(t) if Arc::ptr_eq(&t, &t1)),
            "held past the drain main flips it at"
        );
        not_shown(slot);
        handle_released(hh);
    }

    /// Review r4, S2 (P3). One texture exchanged for two handles; the drain
    /// sends it for the first. Main: the texture is the second's entry from
    /// its exchange, a slot of another texture written with the second's
    /// view is made of it at once and read filled from that drain. The
    /// slot is made of it by that drain. (r4: held until the second's own
    /// drain, one later.)
    #[test]
    fn r4_s2_a_texture_shared_by_two_handles_shows_from_its_first_drain() {
        let (hx, ha, hb, slot) = (fresh_handle(), fresh_handle(), fresh_handle(), fresh_slot());
        let (sx, x) = texture(&KEY_X);
        x.set_sent(1);
        handle_shows(hx, KEY_X, 0, sx, x.clone());
        assert!(matches!(make(slot, 1, &view(&KEY_X, hx)), Made::Shows(_)));
        let (s, t) = texture(&KEY_H);
        handle_shows(ha, KEY_H, 0, s.clone(), t.clone());
        handle_shows(hb, KEY_H, 0, s, t.clone());
        let made = make(slot, 2, &view(&KEY_H, hb));
        never_unsent(&made);
        assert!(matches!(made, Made::Kept));
        t.set_sent(2);
        handle_sent(ha, &t);
        assert!(drain_makes(hb, slot), "the drain that sends the texture does not make the slot");
        assert!(
            matches!(make(slot, 2, &view(&KEY_H, hb)), Made::Shows(u) if Arc::ptr_eq(&u, &t)),
            "shown one drain later than on main"
        );
        // The second handle's own op, the next drain: the same texture.
        handle_sent(hb, &t);
        let _ = drain_makes(hb, slot);
        assert!(matches!(make(slot, 2, &view(&KEY_H, hb)), Made::Shows(u) if Arc::ptr_eq(&u, &t)));
        assert!(!held().contains_key(&slot), "a hold left behind");
        not_shown(slot);
        handle_released(ha);
        handle_released(hb);
        handle_released(hx);
    }

    /// Review r4, first nit. A slot noted null for a handle and then held
    /// for another handle's waiting first texture is the other's: the first
    /// handle's drain does not make it (which would make it from the other
    /// record ahead of that texture's drain).
    #[test]
    fn r4_nit1_a_noted_slot_held_for_another_handle_loses_its_note() {
        let (h1, h2, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
        assert!(matches!(make(slot, 1, &view(&KEY_H, h1)), Made::Null));
        let (s2, t2) = texture(&KEY_H);
        handle_shows(h2, KEY_H, 0, s2, t2.clone());
        let made = make(slot, 2, &view(&KEY_H, h2));
        never_unsent(&made);
        assert!(matches!(made, Made::Kept));
        let (s1, t1) = texture(&KEY_H);
        handle_shows(h1, KEY_H, 0, s1, t1.clone());
        t1.set_sent(1);
        handle_sent(h1, &t1);
        assert!(!slots_showing(h1).contains(&slot), "the first handle's drain makes a slot held for another");
        // The other's drain makes it, of its texture.
        t2.set_sent(1);
        handle_sent(h2, &t2);
        assert!(drain_makes(h2, slot));
        assert!(matches!(make(slot, 2, &view(&KEY_H, h2)), Made::Shows(t) if Arc::ptr_eq(&t, &t2)));
        not_shown(slot);
        handle_released(h1);
        handle_released(h2);
    }

    /// Review r4, third nit. A making held until a first texture's drain
    /// never waits for the held slots' lock under the registry's: with that
    /// lock taken elsewhere, the registry stays free. (Run alone, so that no
    /// other test's hold is there and the making goes past the quick look at
    /// the held slots before the registry: there r4 waited under the lock.)
    #[test]
    fn r4_nit3_a_hold_is_noted_outside_the_registry_lock() {
        use std::sync::TryLockError;
        use std::time::{Duration, Instant};
        let _serial = LOCK_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (hx, hh, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
        let (sx, x) = texture(&KEY_X);
        x.set_sent(1);
        handle_shows(hx, KEY_X, 0, sx, x.clone());
        assert!(matches!(make(slot, 1, &view(&KEY_X, hx)), Made::Shows(_)));
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        let guard = HELD.lock().unwrap_or_else(|e| e.into_inner());
        let making = std::thread::spawn(move || matches!(make(slot, 2, &view(&KEY_H, hh)), Made::Kept));
        std::thread::sleep(Duration::from_millis(300));
        let mut free = false;
        let until = Instant::now() + Duration::from_secs(3);
        while !free && Instant::now() < until {
            free = match REGISTRY.try_lock() {
                Ok(_) | Err(TryLockError::Poisoned(_)) => true,
                Err(TryLockError::WouldBlock) => false,
            };
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(guard);
        assert!(making.join().unwrap(), "not held on the other texture");
        h.set_sent(2);
        handle_sent(hh, &h);
        let _ = drain_makes(hh, slot);
        not_shown(slot);
        handle_released(hh);
        handle_released(hx);
        assert!(free, "the registry stayed locked while the making waited for the held slots' lock");
    }

    /// Review r5, H1. A first texture a drain sent some pieces of before
    /// its change was complete ([`Hosted::drained`]: ready, not sent), then
    /// exchanged: it waits. A live slot showing another texture, written
    /// with the handle's view, is not made of it before the drain that
    /// takes its exchange (its last copies): held on the other texture, not
    /// due before, made by that drain. (r5: made of it at once, the lists
    /// already sent reading levels whose copies were still queued.)
    #[test]
    fn r5_h1_a_first_texture_drained_in_part_is_not_shown_over_another() {
        let (hx, hh, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
        let (sx, x) = texture(&KEY_X);
        x.set_sent(1);
        handle_shows(hx, KEY_X, 0, sx, x.clone());
        assert!(matches!(make(slot, 1, &view(&KEY_X, hx)), Made::Shows(t) if Arc::ptr_eq(&t, &x)));
        let (sh, h) = texture(&KEY_H);
        h.drained();
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        assert!(with_registry(|r| r.waiting.contains_key(&hh) && !r.entries.contains_key(&hh)), "it does not wait");
        let made = make(slot, 2, &view(&KEY_H, hh));
        never_unsent(&made);
        assert!(matches!(made, Made::Kept), "not held on the other texture");
        // A drain that sends more pieces, not the exchange: still held.
        h.drained();
        assert!(!due().contains(&slot), "due before the drain that sends its last copies");
        let again = make(slot, 2, &view(&KEY_H, hh));
        never_unsent(&again);
        assert!(matches!(again, Made::Kept));
        // The drain that takes the exchange makes it, of the texture.
        h.set_sent(3);
        handle_sent(hh, &h);
        assert!(drain_makes(hh, slot), "the drain that sends it does not make the slot");
        assert!(matches!(make(slot, 2, &view(&KEY_H, hh)), Made::Shows(t) if Arc::ptr_eq(&t, &h)));
        assert!(!held().contains_key(&slot), "a hold left behind");
        not_shown(slot);
        handle_released(hh);
        handle_released(hx);
    }

    /// Review r5, H1. The same with the slot's record copied in (not its
    /// own), a slot of the same description at another handle.
    #[test]
    fn r5_h1_a_first_texture_drained_in_part_is_not_shown_over_a_copied_record() {
        let (hx, hh, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
        let (sx, x) = texture(&KEY_H);
        x.set_sent(1);
        handle_shows(hx, KEY_H, 0, sx, x.clone());
        assert!(matches!(make(slot, 1, &view(&KEY_H, hx)), Made::Shows(t) if Arc::ptr_eq(&t, &x)));
        let (sh, h) = texture(&KEY_H);
        h.drained();
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        let made = make(slot, 2, &view(&KEY_H, hh));
        never_unsent(&made);
        assert!(matches!(made, Made::Kept), "not held on what it showed");
        h.set_sent(2);
        handle_sent(hh, &h);
        assert!(drain_makes(hh, slot), "the drain that sends it does not make the slot");
        assert!(matches!(make(slot, 2, &view(&KEY_H, hh)), Made::Shows(t) if Arc::ptr_eq(&t, &h)));
        not_shown(slot);
        handle_released(hh);
        handle_released(hx);
    }

    /// Review r5, M1. A drain on another thread sets the waiting first
    /// texture sent while [`hold`] judges a live slot of another texture,
    /// after `find` read the registry ([`between_reads`]): the slot is not
    /// made null. It is made of the texture (sent by then) or held until a
    /// drain makes it. (r5 read the state twice: no texture for what the
    /// slot is made of, the texture for the entry, and the slot null with
    /// nothing to make it again.)
    #[test]
    fn r5_m1_a_texture_sent_during_the_judgement_never_makes_the_slot_null() {
        let (hx, hh, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
        let (sx, x) = texture(&KEY_X);
        x.set_sent(1);
        handle_shows(hx, KEY_X, 0, sx, x.clone());
        assert!(matches!(make(slot, 1, &view(&KEY_X, hx)), Made::Shows(t) if Arc::ptr_eq(&t, &x)));
        let (sh, h) = texture(&KEY_H);
        handle_shows(hh, KEY_H, 0, sh, h.clone());
        BETWEEN.lock().unwrap_or_else(|e| e.into_inner()).push((slot, h.clone(), 2));
        let made = make(slot, 2, &view(&KEY_H, hh));
        BETWEEN.lock().unwrap_or_else(|e| e.into_inner()).retain(|(s, _, _)| *s != slot);
        assert!(!matches!(made, Made::Null), "a slot that showed a texture made null");
        never_unsent(&made);
        // The drain goes on: the entry, then the slots it makes.
        handle_sent(hh, &h);
        let makes = drain_makes(hh, slot);
        if matches!(made, Made::Kept) {
            assert!(makes, "held, and the drain does not make it");
        }
        assert!(matches!(make(slot, 2, &view(&KEY_H, hh)), Made::Shows(t) if Arc::ptr_eq(&t, &h)));
        assert!(!held().contains_key(&slot), "a hold left behind");
        not_shown(slot);
        handle_released(hh);
        handle_released(hx);
    }

    /// Review r5, M1 and the hold noted outside the registry's lock (the
    /// reviewer's probe Q4): a making on the title's thread against the
    /// drain that sends the first texture on another. Once both are
    /// through, the slot shows the texture, with no hold left, never made
    /// of it unsent, never null.
    #[test]
    fn stress_a_making_against_the_drain_on_another_thread() {
        let (mut late, mut unsent, mut null) = (0, 0, 0);
        for _ in 0..2000 {
            let (hx, hh, slot) = (fresh_handle(), fresh_handle(), fresh_slot());
            let (sx, x) = texture(&KEY_X);
            x.set_sent(1);
            handle_shows(hx, KEY_X, 0, sx, x.clone());
            assert!(matches!(make(slot, 1, &view(&KEY_X, hx)), Made::Shows(_)));
            let (sh, h) = texture(&KEY_H);
            handle_shows(hh, KEY_H, 0, sh, h.clone());
            // (Makings of one slot are serialised by its heap's lock.)
            let heap = Arc::new(Mutex::new(()));
            let (heap2, h2) = (heap.clone(), h.clone());
            let drain = std::thread::spawn(move || {
                h2.set_sent(2);
                handle_sent(hh, &h2);
                if drain_makes(hh, slot) {
                    let _g = heap2.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = make(slot, 2, &view(&KEY_H, hh));
                }
            });
            {
                let _g = heap.lock().unwrap_or_else(|e| e.into_inner());
                match make(slot, 2, &view(&KEY_H, hh)) {
                    Made::Shows(t) if !t.is_sent() => unsent += 1,
                    Made::Null => null += 1,
                    _ => {}
                }
            }
            drain.join().unwrap();
            let shows = with_registry(|r| r.by_handle.get(&slot).is_some_and(|s| s.address == hh));
            if !shows || held().contains_key(&slot) {
                late += 1;
            }
            not_shown(slot);
            handle_released(hh);
            handle_released(hx);
        }
        assert_eq!((late, unsent, null), (0, 0, 0), "(left held or not shown, made unsent, made null) of 2000");
    }
}
