//! Streamed mip levels held on the card only, under handles.
//!
//! The title's mip streaming kept the address of a range of its memory in a
//! texture's memory field (+0x18) and in a job entry, read the levels' bytes
//! into that range and made its views at the address. Its functions that did
//! so are replaced whole (`apps/vicity` `mips.rs`) and ask this module for a
//! handle where they asked the pager for a range: the levels' bytes pass
//! through a buffer of this module's for the time of their read, are detiled
//! into upload memory and copied into a host texture, and the title's views
//! of the texture are host views of the handle's texture.
//!
//! A mip handle is one range of the title's: a level set the title loads whole
//! into a range of its own ([`Kind::Whole`]: one handle per load), or a
//! texture's in-place memory from its first in-place residency to its
//! release ([`Kind::InPlace`]: the handle stays while the level set changes
//! under it, [`set_levels`]). A piece of a range is named by its offset from
//! the value the title's memory field held for the range; nothing is added
//! to a handle.
//!
//! Every function here may be called on any thread and takes no lock of the
//! title's; none calls into the title. The title's mip functions call them
//! on the stream tick's thread under `g_tex_mip_lock`, the view writers on
//! whatever thread makes or views a texture.
//!
//! **Handles.** Bit 62 ([`HANDLE`]), a generation of 16 bits and an index of
//! 24 bits (bits 24-39 and 0-23); the bits between are 0, as a view's
//! record carries the 40 below them where a placed view has its address
//! (`crate::descriptor` `MIP`). An index goes back to the end of a queue at
//! its handle's release and its generation moves on (never to 0), so a
//! handle used after its release names no record (counted), and generation
//! 0 names none ever: a value of another shape is recorded so.
//!
//! **Changes.** A handle's level set changes only through a change: the
//! hand-out's (the levels from `first`), or one [`set_levels`] opens. Each
//! has a host texture of its own (`crate::texevents::Hosted`, made by the
//! first that needs it) of the levels from its first on, and the new levels
//! (those the handle did not hold before it: all of a hand-out's). A read
//! of the change ([`read_into`]) gets a buffer of the read's size; when all
//! its bytes have landed, the levels of the change whose bytes lie whole in
//! it (by the class layout's offsets, slice after slice) are detiled into
//! upload memory and their uploads into the change's texture queued, on the
//! thread that landed the last bytes. A change is complete when it was
//! [`issued`] and all its buffers are detiled, and the changes of a handle
//! complete in the order they were opened (the first waits for none; a
//! later one for the one before). Only a change with complete coverage
//! replaces the shown texture. On success the levels it keeps are
//! copied on the card from the texture the handle shows (the one before
//! it), its texture becomes the handle's (the registry's entry at the
//! handle, `crate::texevents::handle_shows`), and the slots showing the
//! handle are made again at the next drain, after its copies.
//!
//! A texture per change, where the console mapped pages into one range: a
//! host texture whose levels come and go in place would be a reserved
//! (tiled) one, which Direct3D 12 guarantees at this layer's floor only for
//! a single 2D texture (an array or cube with a full chain needs tier 4, a
//! volume tier 3; vkd3d-proton refuses the same). One path serves every
//! kind. The bytes are detiled on the CPU: detiling on the card would save
//! the CPU's second pass over them, not the buffer.
//!
//! **Completion.** A buffer's bytes land in pieces (a read is cut into
//! requests that finish on several workers in any order): each request
//! that names memory in a buffer says so when it ends ([`landed`], with the
//! bytes of its destination), and the buffer is complete when every byte of
//! it has landed. A byte two requests bring (requests that overlap, or one
//! said twice) counts once, and is said: the sizes said adding up to the
//! buffer's is no completion, as bytes no request has written yet would be
//! detiled. The storage queue writes a request's status entry after that
//! call, so a change is complete, and its copies queued, before the title's
//! poll can see its reads done.
//!
//! **Retries.** A piece whose bytes all landed but which did not reach an
//! upload (no texture, no upload memory, a slice not detiled) is detiled
//! again from the same bytes on the retry thread, a bounded number of times
//! ([`RETRY_TRIES`]), while its change waits at the front of the handle's
//! changes and the texture shown before stays in use; then it is given up.
//! A change with nothing to upload has its texture made before it is shown,
//! on a thread of its own. A newer change needing nothing of the older ones
//! cancels those still waiting; the bytes kept are capped
//! ([`RETAINED_CAP`]), the oldest change given up beyond it (#83b; the
//! section "Retries" below).
//!
//! **Order.** The uploads, card copies and exchanges are one list in the
//! order they were queued (`Host::texture_send`, ahead of the submission's
//! lists): a change's uploads come before its completion, which comes after
//! the completion of the change before it, so a card copy follows its
//! source's uploads. Until the drain that sends a new texture's copies, a
//! making of a slot showing the handle finds the texture before it, or none
//! (null) for the handle's first, which that drain makes again
//! (`crate::texevents::handle_shows`); the one before has its copies ahead
//! of every list sent since; a slot made again is held on its old texture until the
//! new one's copies run before every list that can read it
//! (`crate::texevents::hold`).
//!
//! **Locks.** One lock over the handles and their buffers, taken before the
//! registry's and the upload queue's, never under either. The detiling runs
//! with no lock; what it made is queued under the handles' lock, with the
//! completion that may follow.
//!
//! **Release.** The record goes, and the entry with it
//! (`crate::texevents::handle_released`): the slots showing its texture keep
//! it until their lists have finished (`crate::texevents::linger`), and the
//! texture is retired when no list, slot or queued copy holds it
//! (`crate::host::retire`). Buffers of a released handle are kept until
//! their bytes have landed, and dropped then.
//!
//! A buffer's memory is not dropped with the buffer: what holds it is the
//! buffer (until every byte has landed) and each storage request that names
//! memory in it, from the request's enqueue, where its destination is asked
//! ([`destination`], a [`Hold`]), to its end ([`landed`], or the request
//! dropped unrun). It is freed with the last of them, so a request still to
//! start or still writing never writes memory that is gone, whatever the
//! bytes said landed; and while a request holds it no other buffer is made
//! at its address, so a request's end names its own buffer.
//!
//! **Kept textures.** A mip handle's texture is named by its content
//! ([`Name`]): the hash of its mip file's path (the file record's +36), the
//! texinfo's index in that file, and the first title level it holds; what
//! names the bytes of a level set for the whole run.
//! Not the file's index or the texinfo's address (reused
//! after an unregister), not the texture's key alone (two files may hold
//! it). The name has no kind: a level's texels on the card are the same
//! whichever read brought them, whole or in place, shifted or not (the
//! host texture of a description and first level is one shape,
//! `crate::texevents::handle_shape`; the kind and `shifted` change only
//! where the read's bytes lie, which the detiling undoes). That is a
//! premise, checked by `VICITY_KEPT_CHECK` ([`kept_check`]).
//!
//! The store ([`Store`], under the handles' lock) indexes every complete
//! such texture on the card by its name, with its users: the handles that
//! show it and the open changes that took it. A texture enters it when a
//! change that made it completes with every piece of its levels in it (its
//! own reads and the card copies of the levels it keeps, from a texture
//! that was whole too); one of a name whose texture a handle shows already
//! is shown, not indexed, and retired as before. A texture whose users are
//! gone is kept (the kept side): where it was retired before, at its
//! handle's release and when a completed change puts another texture in
//! its place. One the host never made is not kept; one the title's CPU
//! reads (`cpu_read`) is never named. Loaded handles have no name.
//!
//! Where a change is opened ([`hand_out`], [`set_levels`]) the store is
//! asked for the name at the change's first level. Found (shown, or kept:
//! the kept one goes back to the shown side), the change takes that
//! texture as a user: no buffer, no read, no detiling, no upload, no card
//! copy, and it is complete when it is [`issued`] (in its turn among the
//! handle's changes, as a drop in place is). The front end asks
//! ([`wants_reads`]) and makes no storage read for such a change; the
//! job's stamp, lists and the pool's count stay the title's. Not found, the
//! change is as before.
//!
//! The order that makes a found texture safe to show: a texture is in the
//! store only once the change that made it completed, and that change
//! queued every op that writes the texture (its uploads, the card copies
//! into it) before its own exchange, under the queue's lock; nothing writes
//! a texture after that. The found change's exchange is queued after them,
//! so the drain sends the texture's copies (if they are still queued: a
//! texture shown, or kept, before its first drain) ahead of the exchange
//! and of the slots it makes again; the texture's `sent` is its first
//! drain's, kept (`crate::texevents::Hosted::set_sent`), so a slot made
//! to show a texture drained long ago is not held, and one drained in the
//! same submission is held until that submission's lists are behind it, as
//! any new texture. A texture shown by two handles is two registry entries
//! of one `Hosted` (`crate::texevents::handle_shows`): the `Arc` is the
//! card resource and its drain state, shared; what is per entry (its
//! slots, their holds and lingers) is the registry's, by handle.
//!
//! **The limit.** The kept textures are a cache of the card's budget
//! (`crate::cardmem`): they may hold what the target leaves. While the
//! card's use is far under the target nothing is dropped, and the host
//! textures' heaps grow as they fill (`crate::texheap`). Near it they stop
//! growing, and the kept side is dropped least recently kept first until
//! the heaps' free space is the budget's reserve and what the use is past
//! the target less the reserve: `free >= use + reserve - target`, so that
//! what is in use and not free space fits under the target with the
//! reserve, which the next textures take. With the use past the target
//! from other pools that asks for more free space than the reserve, down
//! to nothing kept: a heap all of whose textures went is given back to the
//! system by the allocator. The measure is the heaps' free space and not
//! the system's figure alone, because a dropped texture's piece goes back
//! to its heap and the heap stays while a texture is in it: the memory in
//! use does not fall at once, and dropping while it is above a limit
//! emptied the store (in a driven run with a limit of 15 GB, 3.4 GB of kept
//! textures went in six seconds with the use unchanged, and nothing was
//! kept after). Looked
//! at once a frame, where a texture is kept or a submission is sent
//! ([`submission`]); the bytes dropped count as free until their textures
//! can have gone. Nothing a user holds is dropped. The title's pool count never holds a kept texture: the release
//! counts as before.
//!
//! **Loaded handles.** A third kind beside the two above: a loaded
//! texture's (one whose place constructor is `tex_init_loaded_q`, replaced
//! whole in the front end), from its place to its release. Its bytes come
//! with its resource's physical chunk, read into the arena before the place,
//! so the handle is handed out with them ([`hand_out_loaded`]): they are
//! detiled there, on the placing thread, by the full layout of the
//! description, its upload queued with the handle's exchange, and the handle
//! is complete at once and never changes its level set (the mip handles'
//! calls refuse it, counted). Its views are the handle's as for the other
//! kinds. Its texture rests in the shader-read and copy-source states
//! (`crate::texevents::Hosted::for_loaded`): a view and a copy out of it
//! both read it there with no move.
//!
//! The handle lives while the texture's memory field or a resource object
//! of the layer's names it: the field by the front end's word
//! ([`field_names`]: once `tex_create_d3d_resource` returned, and at the
//! replaced `tex_release`), an object from its making at the handle
//! ([`object_asked`], `crate::resource` `at_handle`: its texture is the
//! handle's, which a list moves for a use its resting state does not hold
//! and back before it closes, `HostList::own_use`) to its last Release
//! ([`object_gone`]). One that nothing names when the field is first said
//! is released there, counted.
//!
//! A CPU reader's image of a level ([`level_image`]) is made when it
//! asks, since which textures are read is known only then: from the
//! upload memory while the upload has not gone to the queue, else by a copy
//! on the card into a read-back buffer that the asking thread waits for. A
//! texture with an object is refused there (said): its state between lists
//! is the title's lists' to change.
//!
//! The arena pages that hold nothing but loaded textures' bytes are given
//! up at the end of the place ([`placed_pages`], `crate::streamed::placed`):
//! the ranges handed out on the placing thread are noted until then.
//!
//! **Premises.** What the design takes from the title and could be wrong is
//! counted and said once per kind in every build, with the counts in the
//! periodic line ([`line`]): a handle not known, or used after its release;
//! a view or object of another description than the handle's; bytes
//! landing past a buffer, at a handle, or twice in a buffer (requests that
//! overlap); a buffer never completed (a view naming levels whose
//! reads have not landed, a release with reads still to land, a read that
//! failed); a level's place in the layout disagreeing with a read's or a
//! loaded texture's bytes or size; a read with no change open; a handle of
//! one kind used as the other; an object at a loaded handle in a layout
//! that writes, or mapped; a texture view or object in a resource's chunk
//! of the streaming arena;
//! a CPU reader's texture with an object; a level not read back; pages the
//! system would not take back; of the kept textures: a mip texture with no
//! name; a name found with another description than the change's (the name
//! does not name one texture); a read made for a change answered from the
//! store; levels detiled again that differ from what filled the found
//! texture (`VICITY_KEPT_CHECK`); no budget reported for the card.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;
use crate::texevents::{Hosted, Shape};

/// The bit every handle has set and no address has.
pub const HANDLE: u64 = 1 << 62;

/// Whether `value`, read where the title keeps a texture's memory, is a
/// handle (of this module's making or not: [`view`] and the others count one
/// they do not know).
pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

/// Bits of a handle's index, and of its generation above it.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
/// The bits of a handle a view's record carries (`crate::descriptor`).
pub(crate) const RECORD_BITS: u32 = INDEX_BITS + GENERATION_BITS;
const RECORD_MASK: u64 = (1 << RECORD_BITS) - 1;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The index and generation of `value`, if it has a handle's shape.
fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some(((value & ((1 << INDEX_BITS) - 1)) as u32, (value >> INDEX_BITS) as u16))
}

/// The bits a view's record carries for `value` (a handle where a view's
/// address was): a value of another shape is recorded with generation 0,
/// which no handle has.
pub(crate) fn to_record(value: u64) -> u64 {
    match parts(value) {
        Some(_) => value & RECORD_MASK,
        None => value & ((1 << INDEX_BITS) - 1),
    }
}

/// The handle a view's record names by [`to_record`]'s bits.
pub(crate) fn from_record(bits: u64) -> u64 {
    HANDLE | bits & RECORD_MASK
}

/// What a handle stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A level set read whole into a range of its own (the title's fresh
    /// range): the levels from `first` on, laid out from offset 0.
    Whole,
    /// A texture's in-place memory: every level at its place in the full
    /// layout, per slice, of which the levels from `first` on are resident.
    InPlace,
}

/// A range the title asks for.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    /// The title's texinfo (its address: a name for the diagnostics).
    pub texinfo: usize,
    /// The class's key (the class table entry's first qword).
    pub class: u64,
    /// The console description of the class's full texture, as the title's
    /// `tex_desc_to_d3d_desc_thunk(class + 8, bind 8, allow_swizzle 1)`
    /// writes it and as the title's views of the texture carry it.
    pub desc: [u32; 14],
    /// The first title level (of `desc`'s levels) the range will hold when
    /// its reads have landed.
    pub first: u32,
    /// The bytes the title asked its allocator for.
    pub size: u64,
    /// The title's CPU reads this texture's finest level
    /// ([`cpu_image`]): a plain image of level 0 is kept when it is detiled.
    pub cpu_read: bool,
    /// A whole range whose bytes are the image of the description shifted
    /// to start at `first` (width and height halved `first` times, `first`
    /// levels fewer), not a prefix of the full description's image: the
    /// title's cube view of a whole range (`desc_rewrite_texture_srv_mip_range`
    /// 0x144ECC6C6), whose faces lie one such image apart.
    pub shifted: bool,
    /// What names its content but the first level ([`Name`]); none where
    /// the front end found no file record for the texinfo.
    pub content: Option<Content>,
}

/// A mip texture's content but its first level: the hash of its mip file's
/// path (the file record's +36) and the texinfo's index in that file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: u32,
    pub index: u32,
}

/// What names a mip handle's texture: its content and the first title level
/// it holds (module comment, "Kept textures").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

/// With [`kept_check`]: a hash of the detiled bytes of each (level, slice)
/// piece of a texture, with the kind and `shifted` of the handle whose read
/// brought it.
type Hashes = BTreeMap<(u32, u32), (u64, Kind, bool)>;

/// A change of a handle's level set ([`hand_out`], [`set_levels`]).
struct Change<H = Hosted> {
    /// Its number in the handle's changes.
    id: u64,
    /// The first title level the handle holds once it is complete.
    first: u32,
    /// The title levels it brings, `[from, to)`: those the handle did not
    /// hold before it (none for a drop).
    new: (u32, u32),
    /// The texture of its levels; none where the layout library does not
    /// know the description, or the host makes no such texture.
    shape: Option<Arc<Shape>>,
    hosted: Option<Arc<H>>,
    /// Its buffers not yet landed and detiled.
    open: u32,
    /// Its reads in all (diagnostics: [`FIRST_SPLIT`]).
    #[cfg(feature = "diagnostics")]
    reads: u32,
    issued: bool,
    /// The new levels' pieces detiled from its buffers, (level, slice).
    done: crate::host::FastSet<(u32, u32)>,
    /// Private until this change can be shown, just like its GPU texture.
    cpu_slices: BTreeMap<u32, Vec<u8>>,
    /// The name of its texture, if the handle's content has one.
    name: Option<Name>,
    /// Its texture was found in the store ([`Store::find`]): the change is
    /// one of its users and reads nothing (but with [`kept_check`]); with
    /// the texture's hashes.
    found: bool,
    found_hashes: Option<Arc<Hashes>>,
    /// With [`kept_check`]: the hashes of the pieces its reads brought.
    hashes: Hashes,
    /// The buffers (memory, offset in the range's image) of its reads
    /// whose bytes all landed but whose pieces did not all reach an upload:
    /// no texture, no upload memory, a slice not detiled. Kept for a retry
    /// (module comment, "Retries"), at most [`RETAINED_CAP`] bytes in all.
    retained: Vec<Retained>,
    /// Retries made of it so far ([`RETRY_TRIES`] at most).
    tries: u32,
    /// When its next retry (or its texture's making) is due
    /// (`crate::host::now_us`); none while none is asked.
    due_us: Option<u64>,
    /// A retry of it was taken ([`take_retry`]) and is not applied yet.
    out: bool,
}

/// A handle's record.
struct Record<H = Hosted> {
    range: Range,
    /// `range.desc` as the views' descriptions are compared
    /// (`crate::resource::placed_desc_key`).
    key: [u32; 14],
    /// The texture the handle shows (the registry's entry at the handle):
    /// its first title level, shape and texture. None before the first
    /// change is complete.
    shown: Option<(u32, Arc<Shape>, Arc<H>)>,
    /// The name under which the store has the texture shown, if it is the
    /// store's (the handle is one of its users); whether it holds every
    /// piece of its levels; with [`kept_check`], its pieces' hashes.
    shown_name: Option<Name>,
    shown_whole: bool,
    shown_hashes: Option<Arc<Hashes>>,
    /// A rejected change may have left the title ahead of the shown range.
    retry: bool,
    /// Changes not complete, oldest first.
    changes: VecDeque<Change<H>>,
    next_change: u64,
    /// With `range.cpu_read`: the first complete level 0 image.
    cpu_image: Option<CpuImage>,
    /// A loaded handle's own ([`hand_out_loaded`]); none for a mip handle.
    /// A loaded handle's `range` is its texture as one load: the texture
    /// object for the texinfo, no class, kind [`Kind::Whole`] from level 0,
    /// its bytes' size; it has no changes, and shows its one texture from
    /// its hand-out on.
    loaded: Option<Box<Loading>>,
}

/// A transient buffer: the destination of one read of a handle.
struct Buffer {
    handle: u64,
    /// The change it was asked for; none: its bytes are dropped (a handle
    /// not known, or with no change open).
    change: Option<u64>,
    /// Its place in the range's image (from the value of the memory field).
    offset: u64,
    /// Its bytes: the map's reference, given up when every byte has landed
    /// (module comment, "Release").
    memory: Arc<Memory>,
    /// The pieces said landed ([`landed`]): disjoint ranges from its start,
    /// start to end, those that meet or touch joined; the bytes they cover;
    /// whether a request into it failed.
    landed: BTreeMap<usize, usize>,
    covered: usize,
    failed: bool,
    /// With [`kept_check`], a read of a change answered from the store:
    /// what its bytes are compared with.
    check: Option<Box<Check>>,
}

/// A transient buffer's bytes, freed with the last reference to them: the
/// map's, and one per storage request that names memory in them, from the
/// request's enqueue to its end ([`Hold`]).
struct Memory {
    at: *mut u8,
    len: usize,
    /// A region of pages the system committed for these bytes alone
    /// ([`Memory::zeroed`]), given back whole at the drop; else a block of
    /// the heap's ([`Memory::heap`]).
    pages: bool,
}

// SAFETY: memory of its own (a block of the heap's, or a region of pages
// reserved for it alone), written by the storage workers through their
// requests' destinations (each request its own bytes) and read by the
// detiling once every byte has landed; freed once, at the drop of the last
// reference to it.
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

/// From this many bytes on a buffer's memory is pages of its own from the
/// system ([`Memory::zeroed`]). The system gives committed pages zeroed as
/// each is first touched, so having them costs one call into the kernel
/// whatever their size; the heap writes every byte of a zeroed block
/// before it hands it out, and a block it has no free room for comes on
/// fresh pages, each faulted in by that writing. At 64 KiB the region is
/// one granule of the system's reservations, none of it unused, and the
/// heap's zeroing of sixteen pages costs about what the call does; under
/// it the heap's blocks mostly come from pages it has touched before, and
/// a region would take 64 KiB of address space for less. The reads' sizes
/// are whole pages, and an in-place slice's whole 64 KiB granules
/// (`apps/vicity` `mips.rs`, `commit_levels`).
const PAGES_FROM: usize = 64 << 10;

/// A buffer's region of pages lies at or above this address (4 GiB). The
/// title's 32-bit memory comes from the low 4 GiB, which the host keeps
/// for it (`vicity-hle` `xmem.rs`, `low_bank`: all its free space but the
/// lowest 64 MiB and gaps under 16 MiB, left to the host's own stacks and
/// early heaps); a region where the system chooses may land in what is
/// left there, or in what the title has freed, and take it from the
/// title's next 32-bit pools.
const PAGES_ABOVE: usize = 1 << 32;

impl Memory {
    /// `len` zeroed bytes (not none): from [`PAGES_FROM`] on, a region of
    /// pages committed for them alone ([`Memory::region`]), whose pages the
    /// system zeroes as each is first touched (by the storage worker that
    /// writes into it, or by the detiling's read of bytes no request wrote:
    /// a zlib stream may end short of its destination), so having them
    /// writes nothing here; under that, or where the system refuses the
    /// region, the heap's ([`Memory::heap`]).
    fn zeroed(len: usize) -> Arc<Memory> {
        if len >= PAGES_FROM {
            match Memory::region(len) {
                Ok(at) => return Arc::new(Memory { at, len, pages: true }),
                Err(error) => {
                    if PAGES_REFUSED.fetch_add(1, Relaxed) == 0 {
                        tracing::warn!(
                            len = format_args!("{len:#x}"),
                            error = error.to_string(),
                            "mip handles: the system refused pages above 4 GiB for a transient buffer; it is the \
                             heap's (said once)"
                        );
                    }
                }
            }
        }
        Memory::heap(len)
    }

    /// A region of `len` bytes of pages reserved and committed for them
    /// alone, read-write, at or above [`PAGES_ABOVE`]; the system's error
    /// where it refuses one, read at once after its call (anything this
    /// thread does next may set it again).
    fn region(len: usize) -> Result<*mut u8, std::io::Error> {
        use windows_sys::Win32::System::Memory::{
            MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER, MEM_RESERVE,
            MemExtendedParameterAddressRequirements, PAGE_READWRITE, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // From 4 GiB, as `vicity-hle` `xmem.rs` places the title's memory
        // that is not 32-bit (`address_range`), with no end (null: the
        // highest address a region may have) and at the system's granule
        // (alignment 0).
        let mut requirements = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: PAGES_ABOVE as *mut std::ffi::c_void,
            HighestEndingAddress: std::ptr::null_mut(),
            Alignment: 0,
        };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
        parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
        // SAFETY: a new region of this process's, wherever the system puts
        // it above 4 GiB: it names no memory of anyone's. The one parameter
        // points at `requirements`; both are locals that outlive the call.
        let at = unsafe {
            VirtualAlloc2(GetCurrentProcess(), std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE, &mut parameter, 1)
        };
        if at.is_null() { Err(std::io::Error::last_os_error()) } else { Ok(at.cast()) }
    }

    /// `len` zeroed bytes of the heap's, which writes every one of them
    /// before it hands the block out: every buffer's memory before
    /// `VICITY_MIP_BUFFERS` ([`buffers_old`]).
    fn heap(len: usize) -> Arc<Memory> {
        let at = Box::into_raw(vec![0u8; len].into_boxed_slice()).cast::<u8>();
        Arc::new(Memory { at, len, pages: false })
    }

    /// The bytes, to read.
    ///
    /// # Safety
    /// Every byte has landed: no request writes them but one that brings
    /// bytes already landed again (said, [`OUTSIDE`]).
    unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: `region`'s or `heap`'s allocation of `len` bytes, every
        // one of them zeroed or written since, live while `self` is; the
        // caller's.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        if self.pages {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            let started = std::time::Instant::now();
            // SAFETY: the region `Memory::region` reserved for this memory
            // alone, given back only here: the last reference to it is gone,
            // and with it every request that could write it.
            let given_back = unsafe { VirtualFree(self.at.cast(), 0, MEM_RELEASE) } != 0;
            if given_back {
                // (Only what the system took back is counted.)
                pages_given_back(started.elapsed().as_nanos() as u64);
                return;
            }
            // The system's error, read at once (anything this thread does
            // next may set it again).
            let error = std::io::Error::last_os_error();
            if PAGES_KEPT.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(
                    at = format_args!("{:#x}", self.at as usize),
                    len = format_args!("{:#x}", self.len),
                    error = error.to_string(),
                    "mip handles: the system would not take a transient buffer's pages back; they stay (said once)"
                );
            }
        } else {
            // SAFETY: the box `heap` made, freed only here.
            drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.at, self.len)) });
        }
    }
}

/// Buffers whose region of pages the system refused ([`Memory::zeroed`]:
/// they are the heap's), and regions it would not take back at a drop;
/// since the start, each said at its first.
static PAGES_REFUSED: AtomicU64 = AtomicU64::new(0);
static PAGES_KEPT: AtomicU64 = AtomicU64::new(0);

/// `VICITY_MIP_BUFFERS=old`: a read's buffer memory is had as before 15
/// December 2026, for A/B runs: the heap's at every size, zeroed by it,
/// under the handles' lock ([`read_into`]). Unset, `new` or anything else
/// (said): [`Memory::zeroed`], before the lock. Read once, said at INFO
/// when set.
fn buffers_old() -> bool {
    static OLD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OLD.get_or_init(|| {
        let Some(set) = std::env::var("VICITY_MIP_BUFFERS").ok().filter(|s| !s.trim().is_empty()) else {
            return false;
        };
        match buffers_old_of(&set) {
            Some(old) => {
                tracing::info!(
                    set = %set,
                    "VICITY_MIP_BUFFERS: transient buffers' memory {}",
                    if old {
                        "is the heap's, under the handles' lock (as before)"
                    } else {
                        "is had before the handles' lock, pages of its own from 64 KiB on (the default)"
                    }
                );
                old
            }
            None => {
                tracing::warn!(set = %set, "VICITY_MIP_BUFFERS: not `old` or `new`; new");
                false
            }
        }
    })
}

/// What `VICITY_MIP_BUFFERS` set to `set` asks for: `Some(true)` for
/// `old`, `Some(false)` for `new`, `None` for anything else.
fn buffers_old_of(set: &str) -> Option<bool> {
    let set = set.trim();
    if set.eq_ignore_ascii_case("old") {
        Some(true)
    } else if set.eq_ignore_ascii_case("new") {
        Some(false)
    } else {
        None
    }
}

/// A read's buffer memory of `len` bytes ([`Memory::zeroed`]; `old`:
/// [`Memory::heap`]), counted with the time it took to have
/// ([`BUFFER_WINDOW`], and the diagnostics line).
fn buffer_memory(len: usize, old: bool) -> Arc<Memory> {
    let started = std::time::Instant::now();
    let memory = if old { Memory::heap(len) } else { Memory::zeroed(len) };
    let ns = started.elapsed().as_nanos() as u64;
    let w = &BUFFER_WINDOW;
    w.reads.fetch_add(1, Relaxed);
    w.bytes.fetch_add(len as u64, Relaxed);
    (if memory.pages { &w.pages } else { &w.heap }).fetch_add(1, Relaxed);
    w.nanos.fetch_add(ns, Relaxed);
    w.longest_ns.fetch_max(ns, Relaxed);
    add(if memory.pages { BUFFERS_PAGES } else { BUFFERS_HEAP }, 1);
    add(BUFFER_NS, ns);
    memory
}

/// A buffer's region of pages was given back at its drop, which took `ns`
/// nanoseconds (counted: [`BUFFER_WINDOW`], and the diagnostics line).
fn pages_given_back(ns: u64) {
    let w = &BUFFER_WINDOW;
    w.given_back.fetch_add(1, Relaxed);
    w.back_nanos.fetch_add(ns, Relaxed);
    w.back_longest_ns.fetch_max(ns, Relaxed);
    add(PAGES_BACK_NS, ns);
}

/// The transient buffers had since the 5 s report's last look, for its
/// INFO line ([`buffers_line`]), which a release build says (the line of
/// the handles' counts per frame is a diagnostics build's): reads, their
/// bytes, buffers of pages of their own and of the heap's, and the time
/// spent having their memory, in all and the longest; and the regions of
/// pages given back at their drop (a block of the heap's is not timed),
/// with the time that took, in all and the longest. In relaxed steps: a
/// buffer had or given back as the line takes them may be split between
/// two lines.
struct BufferWindow {
    reads: AtomicU64,
    bytes: AtomicU64,
    pages: AtomicU64,
    heap: AtomicU64,
    nanos: AtomicU64,
    longest_ns: AtomicU64,
    given_back: AtomicU64,
    back_nanos: AtomicU64,
    back_longest_ns: AtomicU64,
}

static BUFFER_WINDOW: BufferWindow = BufferWindow {
    reads: AtomicU64::new(0),
    bytes: AtomicU64::new(0),
    pages: AtomicU64::new(0),
    heap: AtomicU64::new(0),
    nanos: AtomicU64::new(0),
    longest_ns: AtomicU64::new(0),
    given_back: AtomicU64::new(0),
    back_nanos: AtomicU64::new(0),
    back_longest_ns: AtomicU64::new(0),
};

/// A buffer whose memory took longer than this to have, or its region of
/// pages to give back (nanoseconds), has the 5 s INFO line said: the
/// stream tick holds the title's mip lock as it has a buffer, and the
/// title's render thread may wait behind it; a drop may come under the
/// handles' lock, which the stream tick waits for.
const SLOW_BUFFER_NS: u64 = 2_000_000;

/// Whether the 5 s INFO line of the transient buffers is said: one took
/// over [`SLOW_BUFFER_NS`] to have (`longest_ns`), or to give back
/// (`back_longest_ns`).
fn buffers_line_said(longest_ns: u64, back_longest_ns: u64) -> bool {
    longest_ns.max(back_longest_ns) > SLOW_BUFFER_NS
}

/// The report's INFO line of the transient buffers had and given back over
/// its last `window` seconds ([`BufferWindow`]), said only where
/// [`buffers_line_said`]; the counts begin again at every call.
pub(crate) fn buffers_line(window: f64) {
    let w = &BUFFER_WINDOW;
    let [reads, bytes, pages, heap, nanos, longest_ns, given_back, back_nanos, back_longest_ns] = [
        &w.reads,
        &w.bytes,
        &w.pages,
        &w.heap,
        &w.nanos,
        &w.longest_ns,
        &w.given_back,
        &w.back_nanos,
        &w.back_longest_ns,
    ]
    .map(|c| c.swap(0, Relaxed));
    if !buffers_line_said(longest_ns, back_longest_ns) {
        return;
    }
    tracing::info!(
        window_s = %format!("{window:.1}"),
        reads,
        mb = %format!("{:.1}", bytes as f64 / 1e6),
        pages,
        heap,
        total_us = nanos / 1000,
        longest_us = longest_ns / 1000,
        given_back,
        back_total_us = back_nanos / 1000,
        back_longest_us = back_longest_ns / 1000,
        way = if buffers_old() { "old (VICITY_MIP_BUFFERS)" } else { "new" },
        "mip handles: a transient buffer's memory took over 2 ms to have, or its pages to give back, since the last \
         line (the stream tick holds the title's mip lock as it has one)"
    );
}

/// What a storage request whose destination lies in a transient buffer
/// holds, from its enqueue ([`destination`]) to its end ([`landed`], or the
/// request dropped unrun): the buffer's memory, and the bytes of it the
/// request writes, `[from, from + len)` from its start.
pub struct Hold {
    memory: Arc<Memory>,
    from: usize,
    len: usize,
}

/// A read made only for [`kept_check`]: the found texture and what filled
/// it, and what the read brings had the change not been found.
struct Check {
    name: Name,
    key: [u32; 14],
    kind: Kind,
    shifted: bool,
    first: u32,
    new: (u32, u32),
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    expected: Option<Arc<Hashes>>,
}

/// An index of handles: its next handle's generation and its record.
struct Slot<H = Hosted> {
    generation: u16,
    record: Option<Record<H>>,
}

#[derive(Default)]
struct Mips {
    slots: Vec<Slot>,
    free: VecDeque<u32>,
    /// By the address of their bytes.
    buffers: BTreeMap<usize, Buffer>,
    store: Store,
}

static MIPS: Mutex<Option<Mips>> = Mutex::new(None);

fn with_mips<R>(f: impl FnOnce(&mut Mips) -> R) -> R {
    let mut g = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Mips::default))
}

/// Buffers registered and not landed: with none, a request's destination
/// is title memory, with no look at the map ([`destination`]).
static BUFFERS: AtomicU64 = AtomicU64::new(0);

/// What a drain puts on the queue for the handles (`Host::texture_send`),
/// in the order queued.
pub(crate) enum Op {
    /// Detiled levels into a change's texture: per subresource, the
    /// footprint of its bytes in `buffer`.
    Upload { into: Arc<Hosted>, buffer: ID3D12Resource, copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> },
    /// Levels a change keeps, from the texture the handle showed into the
    /// change's: (source subresource, destination subresource).
    Copy { from: Arc<Hosted>, into: Arc<Hosted>, subresources: Vec<(u32, u32)> },
    /// `hosted` is the handle's texture from now on: the copies before
    /// this go ahead of the submission whose drain has it, and the slots
    /// showing the handle are made again after them.
    Shows { handle: u64, hosted: Arc<Hosted> },
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Op {}

static OPS: Mutex<Vec<Op>> = Mutex::new(Vec::new());

fn queue(ops: impl IntoIterator<Item = Op>) {
    OPS.lock().unwrap_or_else(|e| e.into_inner()).extend(ops);
}

/// What waits for the submission about to start, in order.
pub(crate) fn take_into(out: &mut Vec<Op>) {
    out.clear();
    let mut ops = OPS.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::swap(&mut *ops, out);
}

/// The record of `handle`, or the premise its use breaks: not of a
/// handle's shape or never handed out ([`UNKNOWN`]), released ([`STALE`]).
fn record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record_in(&mut m.slots, handle)
}

/// [`record`], in the handles' slots alone (beside the store).
fn record_in<H>(slots: &mut [Slot<H>], handle: u64) -> Result<&mut Record<H>, usize> {
    let (index, generation) = parts(handle).ok_or(UNKNOWN)?;
    let slot = slots.get_mut(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_mut().ok_or(STALE)
}

/// Opens a change of `r` to the levels from `first` on, bringing `new`:
/// with the store's texture of its name if it has one (no read), else a
/// texture of its own.
fn open_change<H: MipTexture>(store: &mut Store<H>, r: &mut Record<H>, first: u32, new: (u32, u32)) {
    let shape = crate::texevents::handle_shape(&r.key, first);
    let name = r.range.content.filter(|_| !r.range.cpu_read).map(|c| Name { path: c.path, index: c.index, first });
    let found = match (&shape, name) {
        (Some(_), Some(name)) => store.find(name, &r.key, r.range.texinfo),
        _ => None,
    };
    let (hosted, found, found_hashes) = match found {
        Some((hosted, hashes)) => (Some(hosted), true, hashes),
        None => (shape.as_deref().and_then(H::for_handle), false, None),
    };
    if shape.is_none() {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of texinfo {:#x}'s description (class {:#x}): its levels \
                 are not uploaded",
                r.range.texinfo, r.range.class
            )
        });
    }
    let id = r.next_change;
    r.next_change += 1;
    r.changes.push_back(Change {
        id,
        first,
        new,
        shape,
        hosted,
        open: 0,
        #[cfg(feature = "diagnostics")]
        reads: 0,
        issued: false,
        done: Default::default(),
        cpu_slices: BTreeMap::new(),
        name,
        found,
        found_hashes,
        hashes: Hashes::new(),
        retained: Vec::new(),
        tries: 0,
        due_us: None,
        out: false,
    });
}

impl<H> Record<H> {
    fn new(range: Range) -> Self {
        Self {
            range,
            key: crate::resource::placed_desc_key(&range.desc),
            shown: None,
            shown_name: None,
            shown_whole: false,
            shown_hashes: None,
            retry: false,
            changes: VecDeque::new(),
            next_change: 0,
            cpu_image: None,
            loaded: None,
        }
    }
}

/// The levels of `r`'s description.
fn levels_of<H>(r: &Record<H>) -> u32 {
    crate::texevents::handle_shape(&r.key, 0).map_or(0, |s| s.layout().desc.mips)
}

/// A handle for `range`, with a host texture of its levels being filled: the
/// change is open until [`issued`]. Never 0.
pub fn hand_out(range: &Range) -> u64 {
    add(if range.kind == Kind::Whole { HANDED_WHOLE } else { HANDED_IN_PLACE }, 1);
    if range.content.is_none() && !range.cpu_read {
        let texinfo = range.texinfo;
        premise(KEPT_UNNAMED, || format!("texinfo {texinfo:#x} handed out with no name: its textures are not kept"));
    }
    let mut record = Record::new(*range);
    let mips = levels_of(&record);
    with_mips(|m| {
        open_change(&mut m.store, &mut record, range.first, (range.first, mips.max(range.first)));
        insert(m, record)
    })
}

/// `record` under a handle of its own: [`HANDLE`] (no record's) when every
/// index is in use.
fn insert(m: &mut Mips, record: Record) -> u64 {
    let index = match m.free.pop_front() {
        Some(i) => i,
        None if m.slots.len() < 1 << INDEX_BITS => {
            m.slots.push(Slot { generation: 1, record: None });
            m.slots.len() as u32 - 1
        }
        None => {
            premise(UNKNOWN, || "every handle index is in use: a handle of no record is handed out".into());
            let_go(&mut m.store, &record);
            return HANDLE;
        }
    };
    let slot = &mut m.slots[index as usize];
    slot.record = Some(record);
    handle_of(index, slot.generation)
}

/// The record of a mip handle, or the premise its use breaks ([`record`]'s,
/// or [`OTHER_KIND`] for a loaded handle).
fn mip_record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record(m, handle).and_then(|r| if r.loaded.is_some() { Err(OTHER_KIND) } else { Ok(r) })
}

/// `handle`'s record goes and its index is free: a handle used from now on
/// names no record. Its registry entry leaves with it
/// (`crate::texevents::handle_released`, under the handles' lock: a change
/// that completes on a worker finds the record gone, and shows nothing at
/// the handle again).
fn free(m: &mut Mips, handle: u64) {
    let Some((index, _)) = parts(handle) else { return };
    let Some(slot) = m.slots.get_mut(index as usize) else { return };
    slot.record = None;
    slot.generation = slot.generation.wrapping_add(1).max(1);
    m.free.push_back(index);
    crate::texevents::handle_released(handle);
}

/// Only shown is committed. While recovering, accept reads all the way
/// to the committed range even if a pending growth also expects them.
/// The title derives reads from its own cur/held. We cannot make it
/// reissue omitted reads here, only accept them and refuse gaps; pieces
/// whose bytes did land are retried from them ("Retries", #83b).
fn before_change<H>(r: &Record<H>) -> u32 {
    let pending = r.changes.back().map(|c| c.first);
    if !r.retry && let Some(first) = pending {
        return first;
    }
    let committed = r.shown.as_ref().map_or_else(|| levels_of(r), |s| s.0);
    committed.max(pending.unwrap_or(0))
}

fn request_levels<H: MipTexture>(store: &mut Store<H>, r: &mut Record<H>, first: u32) {
    let before = before_change(r);
    add(if first < before { GROWN } else { SHRUNK }, 1);
    open_change(store, r, first, (first, before.max(first)));
}

/// The in-place handle's level set becomes the levels from `first` on
/// (fewer than it holds: a growth, whose new levels' reads follow; more: a
/// drop, with no read). The change is open until [`issued`]; the handle
/// shows its levels as before until the change is complete. A change may be
/// opened while an earlier one of the handle still waits for its reads: they
/// complete in the order they were opened.
pub fn set_levels(handle: u64, first: u32) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("set_levels({handle:#x}, {first})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        request_levels(&mut m.store, r, first);
    });
}

/// Whether the front end makes the storage reads of the handle's open
/// change: not for one whose texture was found in the store (but with
/// [`kept_check`], which reads it to compare). A handle not known reads, as
/// before ([`read_into`] counts it).
pub fn wants_reads(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => kept_check() || !r.changes.back().is_some_and(|c| !c.issued && c.found),
        Err(_) => true,
    })
}

/// The front end made no read of `len` bytes for a change answered from
/// the store (counted).
pub fn not_read(len: u64) {
    add(READS_SAVED, 1);
    add(READ_BYTES_SAVED, len);
}

/// The destination of one read of the handle's open change: real memory of
/// `len` bytes, for the bytes the title's memory held from `offset` (from
/// the value of the memory field) on. The title's read is issued with this
/// address; the bytes that land in it are this module's. Never null: for a
/// handle not known, or with no open change, the bytes are dropped when they
/// have landed (counted, said once).
pub fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    read_into_as(handle, offset, len, buffers_old())
}

/// [`read_into`], its buffer's memory had the old way where `old`
/// (`VICITY_MIP_BUFFERS`, [`buffers_old`], read once per process: a test
/// says which it means whatever the variable is).
fn read_into_as(handle: u64, offset: u64, len: u64, old: bool) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::<u8>::dangling().as_ptr();
    }
    add(READS, 1);
    add(READ_BYTES, len);
    // The memory is had before the handles' lock: zeroed memory of some
    // size takes time to have, and the stream tick calls this under the
    // title's mip lock, which the title's render thread may wait for (40 to
    // 105 ms at a time in the heap's zeroing as the title's phone opens,
    // measured 15 December 2026). Every read gets a buffer, so none had
    // here goes unused. `VICITY_MIP_BUFFERS=old`: the heap's, under the
    // lock, as before.
    let ahead = (!old).then(|| buffer_memory(len as usize, false));
    with_mips(|m| {
        let mut check = None;
        let change = match mip_record(m, handle) {
            Err(kind) => {
                premise(kind, || format!("read_into({handle:#x}, {offset:#x}, {len:#x})"));
                None
            }
            Ok(r) => {
                if offset.saturating_add(len) > r.range.size {
                    let size = r.range.size;
                    premise(PLACE, || {
                        format!("a read {offset:#x}+{len:#x} of handle {handle:#x} runs past its range of {size:#x} bytes")
                    });
                }
                let (key, kind, shifted) = (r.key, r.range.kind, r.range.shifted);
                match r.changes.back_mut().filter(|c| !c.issued) {
                    // A change answered from the store: read only for the
                    // check, which the change does not wait for.
                    Some(c) if c.found => {
                        if let (true, Some(name), Some(shape), Some(hosted)) =
                            (kept_check(), c.name, c.shape.clone(), c.hosted.clone())
                        {
                            check = Some(Box::new(Check {
                                name,
                                key,
                                kind,
                                shifted,
                                first: c.first,
                                new: c.new,
                                shape,
                                hosted,
                                expected: c.found_hashes.clone(),
                            }));
                        } else {
                            premise(KEPT_READ, || {
                                format!("read_into({handle:#x}, {offset:#x}, {len:#x}) of a change answered from the store")
                            });
                        }
                        None
                    }
                    Some(c) => {
                        c.open += 1;
                        #[cfg(feature = "diagnostics")]
                        {
                            c.reads += 1;
                        }
                        Some(c.id)
                    }
                    None => {
                        premise(NO_CHANGE, || format!("read_into({handle:#x}, {offset:#x}, {len:#x}) with no change open"));
                        None
                    }
                }
            }
        };
        let memory = ahead.unwrap_or_else(|| buffer_memory(len as usize, true));
        let at = memory.at;
        m.buffers.insert(
            at as usize,
            Buffer { handle, change, offset, memory, landed: BTreeMap::new(), covered: 0, failed: false, check },
        );
        BUFFERS.fetch_add(1, Relaxed);
        at
    })
}

/// Every read of the handle's open change has been asked for
/// ([`read_into`]): the change is complete when they have all landed, at
/// once if there is none.
pub fn issued(handle: u64) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("issued({handle:#x})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        match r.changes.iter_mut().rev().find(|c| !c.issued) {
            Some(c) => c.issued = true,
            None => return premise(NO_CHANGE, || format!("issued({handle:#x}) with no change open")),
        }
        advance(&mut m.store, handle, r);
    });
}

/// Whether a read into the handle is still to land (the title's question
/// before it releases or drops: `tex_mip_release_ready_q`,
/// `tex_mip_drop_ready_q` are true when this is false).
pub fn reads_pending(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.changes.iter().any(|c| c.open > 0),
        Err(kind) => {
            premise(kind, || format!("reads_pending({handle:#x})"));
            false
        }
    })
}

/// The handle is the title's no longer. Its texture is freed when no
/// submission in flight can read it and no slot shows it.
pub fn release(handle: u64) {
    with_mips(|m| {
        let pending = match mip_record(m, handle) {
            Ok(r) => r.changes.iter().any(|c| c.open > 0),
            Err(kind) => return premise(kind, || format!("release({handle:#x})")),
        };
        if pending {
            premise(UNLANDED, || format!("handle {handle:#x} released with reads still to land (dropped as they land)"));
        }
        add(RELEASED, 1);
        if let Ok(r) = record_in(&mut m.slots, handle) {
            let_go(&mut m.store, r);
        }
        free(m, handle);
    });
}

/// The store's textures `r` uses (its found changes', the one it shows) are
/// let go: those no other user holds are kept ([`Store::release`]).
fn let_go(store: &mut Store, r: &Record) {
    for c in r.changes.iter().filter(|c| c.found) {
        if let (Some(name), Some(hosted)) = (c.name, &c.hosted) {
            store.release(name, hosted);
        }
    }
    if let (Some(name), Some((_, _, hosted))) = (r.shown_name, &r.shown) {
        store.release(name, hosted);
    }
}

/// The title's view write for a texture whose memory field is a handle: the
/// arguments of the console's device method 0x230 as the title's view writer
/// built them (`resource` the texture's description, `desc` the view's, with
/// the handle where the address was: words 10 and 11), and the slot. The
/// slot is made at the next submission after the texture's copies; a handle
/// with no texture yet, or not known, gets a null slot.
///
/// # Safety
/// `resource` and `desc` are readable for the call; `slot` is a descriptor
/// slot the title owns, or 0.
pub unsafe extern "system" fn view(resource: *const [u32; 14], desc: *const [u32; 16], slot: u64) {
    if resource.is_null() || desc.is_null() {
        premise(UNKNOWN, || "a view of a handle with no description".into());
        return;
    }
    // SAFETY: the caller's descriptions.
    let (resource, desc) = unsafe { (resource.read_unaligned(), desc.read_unaligned()) };
    view_of(&resource, &desc, slot, false);
}

/// [`view`], also for device method 0x230 called with a handle
/// (`via_device`: a view writer the front end does not replace; counted).
pub(crate) fn view_of(resource: &[u32; 14], desc: &[u32; 16], slot: u64, via_device: bool) {
    let _zone = vicity_tracy::zone_fine!("mips: a view of a handle");
    let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    add(if via_device { VIEWS_DEVICE } else { VIEWS }, 1);
    let first = crate::resource::first_mip(desc);
    with_mips(|m| match record(m, handle) {
        Err(kind) => premise(kind, || format!("a view of {handle:#x} at slot {slot:#x}")),
        Ok(r) => {
            if crate::resource::placed_desc_key(resource) != r.key {
                let (texinfo, class) = (r.range.texinfo, r.range.class);
                premise(OTHER_DESC, || {
                    format!(
                        "a view of handle {handle:#x} (texinfo {texinfo:#x}, class {class:#x}) with description \
                         {resource:x?}, not the handle's {:x?}",
                        r.key
                    )
                });
            }
            // Levels below those shown that a change still on its way
            // brings: the title swapped them in before their reads landed.
            if let Some((shown, ..)) = r.shown
                && first < shown
                && r.changes.iter().any(|c| c.first <= first)
            {
                premise(UNLANDED, || {
                    format!("a view of handle {handle:#x} from level {first}, whose reads have not all landed (shown from {shown})")
                });
            }
        }
    });
    if slot != 0 {
        crate::descriptor::write_mip_view(slot, View::Placed(false, *resource, *desc));
    }
}


/// Where a storage request's destination `[at, at + len)` lies.
pub enum Destination {
    /// In title memory (none of this module's).
    Title,
    /// Inside a transient buffer ([`read_into`]): written there, in the
    /// memory the hold keeps until the request has ended ([`landed`]).
    Buffer(Hold),
    /// At a handle, or partly inside a buffer: no memory to write (counted,
    /// said once).
    Refused,
}

/// Where the storage queue writes a request's bytes, asked when the request
/// is enqueued and kept with it to its end (`vicity_hle` dstorage
/// `enqueue_request`, `into_destination`, [`landed`]): from then on the
/// request names the memory, so a buffer's memory is held from then on.
pub fn destination(at: usize, len: usize) -> Destination {
    if is_handle(at as u64) {
        premise(OUTSIDE, || format!("a read names {at:#x}+{len:#x}: a handle, as its destination"));
        return Destination::Refused;
    }
    if BUFFERS.load(Relaxed) == 0 {
        return Destination::Title;
    }
    let end = at.saturating_add(len);
    let found = with_mips(|m| {
        let before = m.buffers.range(..=at).next_back().filter(|&(&a, b)| a + b.memory.len > at);
        let after = m.buffers.range(at..end).next().filter(|&(&a, _)| a > at);
        match (before, after) {
            (Some((&a, b)), None) if end <= a + b.memory.len => {
                Some(Destination::Buffer(Hold { memory: b.memory.clone(), from: at - a, len }))
            }
            (None, None) => Some(Destination::Title),
            _ => None,
        }
    });
    found.unwrap_or_else(|| {
        premise(OUTSIDE, || format!("a read into {at:#x}+{len:#x} runs past a mip handle's buffer"));
        Destination::Refused
    })
}

/// Adds `[from, to)` to `landed` (a buffer's pieces landed: disjoint ranges,
/// start to end), joined with those it meets or touches: the bytes it adds
/// to those covered, and whether it meets bytes already landed.
fn cover(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    let joined: Vec<(usize, usize)> =
        landed.range(..=to).rev().take_while(|&(_, &end)| end >= from).map(|(&s, &e)| (s, e)).collect();
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in joined {
        landed.remove(&s);
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}

/// A storage request into `into` ended, `ok` or failed (`vicity_hle`
/// dstorage, on the worker, before the status entry after it is written).
/// If that lies in a transient buffer, the bytes it names are landed; the
/// buffer whose every byte has then landed is detiled here and its uploads
/// queued, and the changes this completes are completed here. The request's
/// hold on the buffer's memory goes at the end.
pub fn landed(into: Destination, ok: bool) {
    let Destination::Buffer(hold) = into else { return };
    if hold.len == 0 {
        return;
    }
    // The buffer, once all its bytes have landed, with what its change
    // needs for the detiling (or, a read for the check, the found texture).
    enum Work {
        Change { id: u64, shape: Arc<Shape>, hosted: Arc<Hosted>, new: (u32, u32), cpu: bool, image: Image, origin: (Kind, bool) },
        Check(Box<Check>, Image),
    }
    type Image = Option<(Option<vicity_formats::texture::Layout>, u32)>;
    let complete = with_mips(|m| {
        // The hold keeps the memory, so no other buffer starts at its
        // address: the entry there, if any, is the hold's buffer. None: every
        // byte of it had landed before, all this request's among them.
        let start = hold.memory.at as usize;
        let (from, len) = (hold.from, hold.len);
        let Some(b) = m.buffers.get_mut(&start) else {
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of a buffer at {start:#x} landed after all its bytes had")
            });
            return None;
        };
        let size = b.memory.len;
        if from + len > size {
            // (Not by `destination`, which refuses it: its bytes are not
            // counted.)
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} runs past it")
            });
            return None;
        }
        let (added, twice) = cover(&mut b.landed, from, from + len);
        b.covered += added;
        b.failed |= !ok;
        if twice {
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} brings bytes \
                     that had landed (requests that overlap): counted once"
                )
            });
        }
        if b.covered < size {
            return None;
        }
        let mut b = m.buffers.remove(&start)?;
        BUFFERS.fetch_sub(1, Relaxed);
        let handle = b.handle;
        if b.failed {
            premise(UNLANDED, || format!("a read into handle {handle:#x}'s buffer failed: its levels are not uploaded"));
        }
        // A read for the check alone: compared whether the handle lives or
        // not, with no change to wait for it.
        if let Some(check) = b.check.take() {
            if b.failed {
                return None;
            }
            let image = (check.shifted && check.first > 0).then(|| (shifted_layout(&check.key, check.first), check.first));
            return Some((b, Work::Check(check, image)));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        let id = b.change?;
        let cpu = r.range.cpu_read;
        let origin = (r.range.kind, r.range.shifted);
        let c = r.changes.iter_mut().find(|c| c.id == id)?;
        if let (Some(shape), Some(hosted), false) = (c.shape.clone(), c.hosted.clone(), b.failed) {
            let image = (r.range.shifted && c.first > 0).then(|| (shifted_layout(&r.key, c.first), c.first));
            return Some((b, Work::Change { id, shape, hosted, new: c.new, cpu, image, origin }));
        }
        // (Nothing to detile: the change goes on without it.)
        c.open -= 1;
        advance(&mut m.store, handle, r);
        None
    });
    let Some((b, work)) = complete else { return };
    let handle = b.handle;
    let shifted_image = |image: Image| match image {
        Some((Some(layout), first)) => Some((layout, first)),
        Some((None, first)) => {
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of handle {handle:#x}'s description shifted to level \
                     {first}: its read is detiled by the full one"
                )
            });
            None
        }
        None => None,
    };
    // SAFETY: every byte of it has landed.
    let bytes = unsafe { b.memory.bytes() };
    let (id, d, shape, new, origin) = match work {
        Work::Check(check, image) => {
            let image = shifted_image(image);
            let d = detile(&check.shape, &check.hosted, check.new, b.offset, bytes, false, image.as_ref(), DETILED_BYTES, true);
            // (Its upload is not queued: the found texture stays as it is.)
            compare(&check, handle, &d.hashes);
            return;
        }
        Work::Change { id, shape, hosted, new, cpu, image, origin } => {
            let image = shifted_image(image);
            let d = detile(&shape, &hosted, new, b.offset, bytes, cpu, image.as_ref(), DETILED_BYTES, kept_check());
            (id, d, shape, new, origin)
        }
    };
    if d.misplaced {
        let (offset, size) = (b.offset, b.memory.len);
        premise(PLACE, || {
            format!(
                "a read {offset:#x}+{size:#x} of handle {handle:#x} does not hold whole the levels {}..{} it brings where \
                 the layout puts them (size {:#x}, slice size {:#x}, {} slices, {:?}, thick {}, {} samples): what it \
                 does not hold whole is not uploaded",
                new.0,
                new.1,
                shape.layout().size,
                shape.layout().slice_size,
                shape.layout().slices,
                shape.layout().desc.dimension,
                shape.layout().thick,
                shape.layout().desc.samples,
            )
        });
    }
    // A piece whose bytes are here but did not reach an upload (no texture,
    // no upload memory, a slice not detiled) is tried again from these
    // bytes ("Retries"): they are kept with the change.
    let keep = d.retry.then(|| Retained::new(b.memory.clone(), b.offset));
    // The buffer goes here, its bytes in upload memory: the map's reference
    // to its memory with it, which the memory outlives while a request still
    // holds it.
    drop(b);
    with_mips(|m| {
        landed_in(&mut m.store, &mut m.slots, handle, id, d, origin, keep, || RETAINED_BYTES.load(Relaxed), RETAINED_CAP, |u| {
            queue([u])
        })
    });
}

/// What [`landed`] does under the handles' lock with a read of change `id`
/// of `handle`, detiled (`d`, its kept bytes `keep`): its upload to `queue`
/// (before a completion it allows), its pieces and kept bytes to the
/// change, the handle's changes on; then, where the bytes kept for retries
/// (`kept_now`, read after) are over `cap`, the changes that kept bytes
/// first are given up until they are not ([`cap_retained`]).
#[allow(clippy::too_many_arguments)] // the read's parts, the lock's and the cap's
fn landed_in<H: MipTexture>(
    store: &mut Store<H>, slots: &mut [Slot<H>], handle: u64, id: u64, d: Detiled<H::Upload>, origin: (Kind, bool),
    keep: Option<Retained>, kept_now: impl Fn() -> u64, cap: u64, mut queue: impl FnMut(H::Upload),
) {
    let Ok(r) = record_in(slots, handle) else { return };
    if let Some(upload) = d.upload {
        queue(upload);
    }
    let Some(c) = r.changes.iter_mut().find(|c| c.id == id) else { return };
    c.cpu_slices.extend(d.cpu);
    c.done.extend(d.done);
    c.hashes.extend(d.hashes.into_iter().map(|(piece, hash)| (piece, (hash, origin.0, origin.1))));
    c.retained.extend(keep);
    c.open -= 1;
    advance(store, handle, r);
    if kept_now() > cap {
        let records = slots
            .iter_mut()
            .enumerate()
            .filter_map(|(i, s)| {
                let handle = handle_of(i as u32, s.generation);
                s.record.as_mut().map(|r| (handle, r))
            })
            .collect();
        cap_retained(store, records, cap);
    }
}

/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;

/// What a buffer's detiling made.
struct Detiled<U> {
    upload: Option<U>,
    /// The upload memory's mapping, from the start of its buffer (the
    /// footprints' offsets are from there): null with no upload.
    base: *const u8,
    /// The pieces detiled, (level, slice).
    done: Vec<(u32, u32)>,
    /// A level the change brings lies partly in the buffer, or none whole.
    misplaced: bool,
    /// Level 0's slices as plain images, for [`cpu_image`].
    cpu: Vec<(u32, Vec<u8>)>,
    /// Asked for ([`kept_check`]): a hash of each piece detiled, (level,
    /// slice).
    hashes: Vec<((u32, u32), u64)>,
    /// A piece it holds did not reach an upload for a cause that may pass
    /// (no texture, no upload memory, a slice not detiled): worth a retry
    /// from the same bytes. Not for a piece the layout misplaces.
    retry: bool,
}

/// A hash of a piece detiled into upload memory at `data` (its footprint's
/// offset from there): the bytes of its rows, not the rows' padding.
///
/// # Safety
/// `data` holds the footprint.
unsafe fn piece_hash(data: *const u8, f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, row_bytes: u64) -> u64 {
    let mut h = blake3::Hasher::new();
    let (rows, pitch) = (rows as usize, f.Footprint.RowPitch as usize);
    for row in 0..f.Footprint.Depth as usize * rows {
        // SAFETY: the caller's.
        h.update(unsafe { std::slice::from_raw_parts(data.add(f.Offset as usize + row * pitch), row_bytes as usize) });
    }
    let bytes = h.finalize();
    u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// The console layout of the description `key` shifted to start at level
/// `first`, as the title shifts it (`desc_rewrite_texture_srv_mip_range`
/// 0x144ECC6C6: the width and the height shifted right by `first`, `first`
/// levels fewer).
fn shifted_layout(key: &[u32; 14], first: u32) -> Option<vicity_formats::texture::Layout> {
    let mut k = *key;
    let width = ((u64::from(k[5]) << 32) | u64::from(k[4])) >> (first & 0x3F);
    k[4] = width as u32;
    k[5] = (width >> 32) as u32;
    k[6] >>= first & 0x1F;
    let levels = ((k[7] >> 16) as u16).wrapping_sub(first as u16);
    k[7] = (k[7] & 0xFFFF) | (u32::from(levels) << 16);
    crate::resource::placed_layout(&k)
}

/// Where the layout puts level `level` of slice `slice` in the range's
/// image: `[start, end)`.
fn place(layout: &vicity_formats::texture::Layout, level: u32, slice: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let start = u64::from(slice) * layout.slice_size + m.offset;
    let extent = match m.tail {
        Some(_) => layout.alignment,
        None => u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes),
    };
    (start, start + extent)
}

/// The host subresource for the shape's (base, held) and title level `level`
/// of slice `slice`, if it holds it.
fn subresource((base, held): (u32, u32), d: &D3D12_RESOURCE_DESC, level: u32, slice: u32) -> Option<u32> {
    if level < held.max(base) {
        return None;
    }
    let mips = u32::from(d.MipLevels).max(1);
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    (level - base < mips && slice < slices).then_some(slice * mips + level - base)
}

/// The footprint of subresource `sub` of a texture of description `d`, its
/// rows, the bytes of a row with no padding, and its bytes.
fn footprint(d: &D3D12_RESOURCE_DESC, sub: u32) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> {
    let host = crate::host::host()?;
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
    // SAFETY: outputs for one subresource.
    unsafe {
        host.device.GetCopyableFootprints(
            d,
            sub,
            1,
            0,
            Some(&mut footprint),
            Some(&mut rows),
            Some(&mut row_bytes),
            Some(&mut bytes),
        );
    }
    (bytes != u64::MAX && bytes > 0).then_some((footprint, rows, row_bytes, bytes))
}

/// `layout` with the levels `pieces` names of slice `slice` placed where they
/// lie in a buffer that holds the range's image from `offset`, `len` bytes:
/// one slice of the buffer's size, those levels at their offsets in it (the
/// others at 0, never detiled from it). Its detiling of a level reads the
/// level's bytes where the full layout's would read them in the image.
fn relocated(
    layout: &vicity_formats::texture::Layout,
    slice: u32,
    offset: u64,
    len: u64,
    pieces: &[(u32, u32)],
    shift: u32,
) -> vicity_formats::texture::Layout {
    let mut r = layout.clone();
    r.slices = 1;
    r.slice_size = len;
    r.size = len;
    for (level, m) in r.mips.iter_mut().enumerate() {
        m.offset = if pieces.contains(&(level as u32 + shift, slice)) { place(layout, level as u32, slice).0 - offset } else { 0 };
    }
    r
}

/// Detiles the levels of `new` whose bytes lie whole in a buffer holding the
/// range's image from `offset` (`bytes`) into upload memory, as uploads into
/// `hosted`, of `shape`. A buffer that holds the whole image is detiled by
/// the layout as it is, whatever its kind (a volume's one level set, read
/// whole). A buffer that holds a part of it is cut by the levels' places,
/// for which the layout's slices must be the title's: one after the other,
/// every level of a slice in it (not 3D, thick or several samples).
///
/// `image`: the layout the range's bytes are in and the title level its
/// level 0 is, where that is not the texture's own ([`Range::shifted`]).
/// The bytes detiled are counted in `count`. With `hashes`, each piece
/// detiled is hashed ([`Detiled::hashes`]).
#[allow(clippy::too_many_arguments)]
fn detile<H: MipTexture>(
    shape: &Shape,
    hosted: &Arc<H>,
    new: (u32, u32),
    offset: u64,
    bytes: &[u8],
    cpu: bool,
    image: Option<&(vicity_formats::texture::Layout, u32)>,
    count: usize,
    hashes: bool,
) -> Detiled<H::Upload> {
    detile_but(shape, hosted, new, offset, bytes, cpu, image, count, hashes, &[])
}

/// [`detile`], but for the pieces in `skip` (a retry's: those its change
/// has uploaded already).
#[allow(clippy::too_many_arguments)]
fn detile_but<H: MipTexture>(
    shape: &Shape,
    hosted: &Arc<H>,
    new: (u32, u32),
    offset: u64,
    bytes: &[u8],
    cpu: bool,
    image: Option<&(vicity_formats::texture::Layout, u32)>,
    count: usize,
    hashes: bool,
    skip: &[(u32, u32)],
) -> Detiled<H::Upload> {
    let _zone = vicity_tracy::zone!("mips: detile a read");
    let mut d = Detiled {
        upload: None,
        base: std::ptr::null(),
        done: Vec::new(),
        misplaced: false,
        cpu: Vec::new(),
        hashes: Vec::new(),
        retry: false,
    };
    let (layout, shift) = match image {
        Some((layout, shift)) => (layout, *shift),
        None => (shape.layout(), 0),
    };
    let three_d = layout.desc.dimension == vicity_formats::texture::Dimension::Tex3d;
    let len = bytes.len() as u64;
    let end = offset + len;
    let whole = offset == 0 && len >= layout.size;
    if !whole && (layout.thick || three_d || layout.desc.samples != 1) {
        d.misplaced = true;
        return d;
    }
    let slices = if three_d { 1 } else { layout.slices };
    let mut pieces = Vec::new();
    for level in new.0.max(shift)..new.1.min(layout.desc.mips + shift) {
        for slice in 0..slices {
            if whole {
                if !skip.contains(&(level, slice)) {
                    pieces.push((level, slice));
                }
                continue;
            }
            let (a, b) = place(layout, level - shift, slice);
            if a >= offset && b <= end {
                if skip.contains(&(level, slice)) {
                    continue;
                }
                pieces.push((level, slice));
            } else if a < end && b > offset {
                d.misplaced = true;
            }
        }
    }
    if pieces.is_empty() {
        // (A retry whose pieces were all uploaded since: nothing misplaced.)
        d.misplaced = skip.is_empty();
        return d;
    }
    // Each piece's footprint in the upload memory, from its start.
    let mut parts = Vec::with_capacity(pieces.len());
    let mut total = 0u64;
    for &(level, slice) in &pieces {
        let Some(sub) = subresource(shape.levels(), hosted.desc(), level, slice) else {
            d.misplaced = true;
            continue;
        };
        let Some((mut f, rows, row_bytes, n)) = hosted.footprint(sub) else {
            d.misplaced = true;
            continue;
        };
        total = total.next_multiple_of(PLACEMENT);
        f.Offset = total;
        total += n;
        parts.push((level, slice, sub, f, rows, row_bytes));
    }
    if parts.is_empty() {
        return d;
    }
    // Create the host D3D12 texture on the worker thread (free-threaded) so
    // `Host::texture_send` doesn't stall the submission thread on `CreatePlacedResource`.
    if !hosted.make_resource() {
        d.retry = true;
        return d;
    }
    let Some((buffer, at, data)) = hosted.upload_memory(total) else {
        add(NO_UPLOAD, 1);
        d.retry = true;
        return d;
    };
    let mut copies = Vec::with_capacity(parts.len());
    let slices: BTreeSet<u32> = parts.iter().map(|p| p.1).collect();
    for slice in slices {
        // (The title's slice in the layout as it is; the one slice of a
        // relocated one.)
        // Whole reads already use the full layout. Borrow it instead of
        // cloning its mip metadata once per array/cube slice.
        let relocated_layout;
        let (r, in_layout) = if whole {
            (layout, slice)
        } else {
            relocated_layout = relocated(layout, slice, offset, len, &pieces, shift);
            (&relocated_layout, 0)
        };
        let these: Vec<&(u32, u32, u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64)> =
            parts.iter().filter(|p| p.1 == slice).collect();
        let detile_parts: Vec<crate::texture::Part> = these
            .iter()
            .map(|&&(mip, _, _, footprint, rows, _)| crate::texture::Part { mip: mip - shift, slice: in_layout, footprint, rows })
            .collect();
        if !hosted.detile_into(r, bytes, data, &detile_parts) {
            add(NOT_DETILED, 1);
            d.retry = true;
            continue;
        }
        for &&(level, slice, sub, f, rows, row_bytes) in &these {
            d.done.push((level, slice));
            if hashes {
                // SAFETY: the upload memory holds the footprint, written by
                // the detiling just now.
                d.hashes.push(((level, slice), unsafe { piece_hash(data, &f, rows, row_bytes) }));
            }
            add(count, u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth));
            let mut f = f;
            f.Offset += at;
            copies.push((sub, f));
        }
        // The title's CPU reads level 0: a plain image of it, tight rows.
        if cpu && these.iter().any(|p| p.0 == 0) {
            let m = &layout.mips[0];
            let row_bytes = m.width as usize * layout.desc.element_bytes as usize;
            let mut image = vec![0u8; row_bytes * m.height as usize];
            let slice_bytes = image.len();
            if r.detile(bytes, 0, in_layout, &mut image, row_bytes, slice_bytes).is_ok() {
                d.cpu.push((slice, image));
            }
        }
    }
    if !copies.is_empty() {
        d.upload = Some(hosted.upload(buffer, copies));
        d.base = data.wrapping_sub(at as usize).cast_const();
    }
    d
}

/// The plain image of level 0 once all the change's slices were detiled.
fn cpu_image_of(slices: BTreeMap<u32, Vec<u8>>, shape: &Shape) -> Option<CpuImage> {
    let layout = shape.layout();
    if (slices.len() as u32) < layout.slices {
        return None;
    }
    let m = layout.mips.first()?;
    let bytes: Vec<u8> = slices.into_values().flatten().collect();
    Some(CpuImage {
        bytes: bytes.into(),
        width: layout.desc.width,
        height: layout.desc.height,
        depth: layout.slices,
        row_bytes: m.width * layout.desc.element_bytes,
        rows: m.height,
    })
}

/// The device side of a change. Tests use the same queue, coverage and
/// store logic with a description and a recording exchange in place of D3D.
trait MipTexture: Sized {
    type Buffer;
    type Upload;

    fn footprint(&self, sub: u32) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> {
        footprint(self.desc(), sub)
    }
    fn make_resource(&self) -> bool;
    /// The mapping must hold len writable bytes for the lifetime of the buffer.
    fn upload_memory(&self, len: u64) -> Option<(Self::Buffer, u64, *mut u8)>;
    fn detile_into(
        &self, layout: &vicity_formats::texture::Layout, bytes: &[u8], data: *mut u8, parts: &[crate::texture::Part],
    ) -> bool {
        crate::texture::detile_into(layout, bytes, data, parts)
    }
    fn upload(self: &Arc<Self>, buffer: Self::Buffer, copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>) -> Self::Upload;
    fn for_handle(shape: &Shape) -> Option<Arc<Self>>;
    fn desc(&self) -> &D3D12_RESOURCE_DESC;
    fn unmade(&self) -> bool;
    /// Its texture was made ([`MipTexture::make_resource`] answered yes).
    fn is_made(&self) -> bool;
    fn bytes(&self) -> Option<u64>;
    /// A change of `handle` asks for a retry, or its texture's making
    /// (`make`), from `due_us` on ([`advance`]): the retry thread's or the
    /// making thread's to do ([`Lane::wake`]); tests drive [`take_retry`]
    /// themselves. False: no one will.
    fn schedule(&self, handle: u64, due_us: u64, make: bool) -> bool;
    fn exchange(
        handle: u64, r: &Record<Self>, first: u32, shape: Arc<Shape>, hosted: Arc<Self>, copies: Vec<(u32, u32)>,
    );
}

impl MipTexture for Hosted {
    type Buffer = ID3D12Resource;
    type Upload = Op;

    fn make_resource(&self) -> bool {
        #[cfg(feature = "diagnostics")]
        if self.made().is_none() && !self.unmade() && fault(&FAULT_MAKES) {
            self.refuse();
        }
        self.texture(crate::texevents::Maker::Thread).is_some()
    }

    fn upload_memory(&self, len: u64) -> Option<(Self::Buffer, u64, *mut u8)> {
        #[cfg(feature = "diagnostics")]
        if fault(&FAULT_UPLOADS) {
            add(NO_UPLOAD_FAULT, 1);
            return None;
        }
        crate::texevents::upload_memory(len)
    }

    fn upload(self: &Arc<Self>, buffer: Self::Buffer, copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>) -> Op {
        Op::Upload { into: self.clone(), buffer, copies }
    }

    fn for_handle(shape: &Shape) -> Option<Arc<Self>> {
        Hosted::for_handle(shape)
    }

    fn desc(&self) -> &D3D12_RESOURCE_DESC {
        Hosted::desc(self)
    }

    fn unmade(&self) -> bool {
        Hosted::unmade(self)
    }

    fn is_made(&self) -> bool {
        Hosted::made(self).is_some()
    }

    fn bytes(&self) -> Option<u64> {
        Hosted::bytes(self)
    }

    fn schedule(&self, handle: u64, due_us: u64, make: bool) -> bool {
        lane(make).wake(handle, due_us)
    }

    fn exchange(
        handle: u64, r: &Record, first: u32, shape: Arc<Shape>, hosted: Arc<Self>, copies: Vec<(u32, u32)>,
    ) {
        let mut ops = Vec::new();
        if !copies.is_empty() {
            let from = r.shown.as_ref().expect("checked copy source").2.clone();
            ops.push(Op::Copy { from, into: hosted.clone(), subresources: copies });
        }
        exchange(handle, r, first, shape, hosted, ops);
    }
}

/// Diagnostics: `VICITY_MIP_FAULT=<n>` (n > 0) makes every n-th making of
/// a mip handle's texture fail as when the host has no memory for it, and
/// every n-th request for upload memory of its pieces come back empty, so
/// that the lab sees the retries (#83b) recover. Only in a diagnostics
/// build (`--features diagnostics`), never in a play build; off unless
/// set. Read once, and said once: on, or set to something that is not a
/// count above 0 and so off (review r3 of #83b, R3).
#[cfg(feature = "diagnostics")]
fn fault(count: &AtomicU64) -> bool {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        let set = std::env::var("VICITY_MIP_FAULT").ok();
        match fault_every(set.as_deref()) {
            Some(0) => 0,
            Some(every) => {
                tracing::warn!(
                    "mip handles: VICITY_MIP_FAULT={every}: every {every}th making of a handle's texture and every \
                     {every}th request for its upload memory fails (diagnostics build)"
                );
                every
            }
            None => {
                tracing::warn!(
                    value = set.as_deref().unwrap_or_default(),
                    "mip handles: VICITY_MIP_FAULT is set but not to a count above 0: the fault switch is off"
                );
                0
            }
        }
    });
    nth(count, every)
}

/// `VICITY_MIP_FAULT`'s value read ([`fault`]): 0 if unset; the count if a
/// count above 0; none if set to anything else.
#[cfg(any(test, feature = "diagnostics"))]
fn fault_every(set: Option<&str>) -> Option<u64> {
    match set {
        None => Some(0),
        Some(v) => v.trim().parse().ok().filter(|&every: &u64| every > 0),
    }
}

#[cfg(feature = "diagnostics")]
static FAULT_MAKES: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static FAULT_UPLOADS: AtomicU64 = AtomicU64::new(0);

/// Whether this call, counted in `count`, is an `every`-th (never for 0).
#[cfg(any(test, feature = "diagnostics"))]
fn nth(count: &AtomicU64, every: u64) -> bool {
    every > 0 && (count.fetch_add(1, Relaxed) + 1).is_multiple_of(every)
}

fn piece_slices(shape: &Shape) -> u32 {
    let layout = shape.layout();
    if layout.desc.dimension == vicity_formats::texture::Dimension::Tex3d { 1 } else { layout.slices }
}

// Only a change with actual subresources to fill can fail coverage.
fn has_upload_target<H>(c: &Change<H>) -> bool {
    c.hosted.is_some() && c.shape.as_ref().is_some_and(|s| c.first < s.layout().desc.mips)
}

/// Complete in order. A worker may already have taken the original
/// interval, or even queued its uploads. Widen the next change before
/// further reads and check what actually arrived when it completes.
/// Queued uploads retain their own buffer and destination until drained.
fn advance<H: MipTexture>(store: &mut Store<H>, handle: u64, r: &mut Record<H>) {
    supersede(store, r);
    while r.changes.front().is_some_and(|c| c.issued && c.open == 0 && !c.out) {
        if waits_for_retry(handle, r) {
            if supersede(store, r) {
                continue;
            }
            break;
        }
        let Some(c) = r.changes.pop_front() else { break };
        let first = c.first;
        let target = has_upload_target(&c);
        r.retry = !complete(store, handle, r, c);
        if r.retry && target {
            premise(INCOMPLETE, || {
                format!("handle {handle:#x} cannot show levels from {first}, keeping {:?}", r.shown.as_ref().map(|s| s.0))
            });
        }
        if let Some(next) = r.changes.front_mut()
            && !next.found
            && let Some(shape) = &next.shape
        {
            let before = r.shown.as_ref().map_or(shape.layout().desc.mips, |s| s.0);
            if before > next.new.1 {
                premise(REBASED, || format!("handle {handle:#x} also needs levels {}..{before}", next.new.1));
            }
            next.new.1 = before.max(next.first);
        }
    }
}

// ---------------------------------------------------------------------------
// Retries (#83b).
//
// A change is shown only once every piece of its new levels reached an
// upload into its texture and its texture is made ([`complete`]): a slot
// never samples a level not written. A piece can miss its upload for a
// cause that may pass, with its bytes all landed: no texture (the card's
// memory short), no upload memory, a slice not detiled. The change then
// keeps those bytes ([`Change::retained`]) and waits at the front of its
// handle's changes, the texture shown before it staying in use, while the
// retry thread detiles them again into its texture (a new one where the
// host could not make the first) after [`RETRY_AFTER_US`]: at most
// [`RETRY_TRIES`] times, then it is given up as before (the shown texture
// stays, `Record::retry`). Changes opened after it wait behind it, as they
// wait for its reads. A change with nothing to upload (a drop, a level set
// whose new levels all come from copies) has its texture made on the retry
// thread before it is shown, not by the drain, which, short of memory,
// would show a texture its copies never reached; on a thread of its own
// (a lane, [`Lane`]), so a drop that gives memory back never waits behind
// another handle's retry. A newer change that needs nothing of the older
// ones waiting for a retry or a making cancels them ([`supersede`]): it is
// not held behind work the title no longer wants. The bytes kept are at
// most [`RETAINED_CAP`] in all: over it, the change that kept bytes first
// is given up as before ([`cap_retained`]). With no thread for its lane
// (none could be started, or it stopped at the device's removal), a change
// is given up at once as before, one whose texture is still to make too:
// the shown texture stays; no texture is made under the handles' lock.
// The success path is the same as before: a change whose pieces all
// reached their uploads is shown where it completes, with no wait.

/// Retries of a change at most.
const RETRY_TRIES: u32 = 3;
/// How long after its failure (or after its last retry) each retry is due:
/// about a frame, then longer while the memory stays short.
const RETRY_AFTER_US: [u64; RETRY_TRIES as usize] = [16_000, 100_000, 500_000];

/// The bytes kept for retries at most, in all ([`cap_retained`]): about
/// 2 % of a 16 GB machine's memory, some 20 to 60 of the title's level
/// reads. They are kept only while a change waits for a retry (at most
/// about 0.6 s, [`RETRY_AFTER_US`]), so the cap is reached only where many
/// changes fail at once (the card's memory short for a while).
const RETAINED_CAP: u64 = 256 << 20;

/// The bytes kept for retries now (all the [`Retained`] alive), and the
/// order they were kept in.
static RETAINED_BYTES: AtomicU64 = AtomicU64::new(0);
static RETAINED_SEQ: AtomicU64 = AtomicU64::new(0);

/// A read's buffer kept for a retry ([`Change::retained`]): its memory and
/// offset in the range's image, counted in [`RETAINED_BYTES`] while kept.
struct Retained {
    memory: Arc<Memory>,
    offset: u64,
    /// When it was kept ([`RETAINED_SEQ`]).
    seq: u64,
    /// Where its bytes are counted: [`RETAINED_BYTES`] (a test's own).
    count: &'static AtomicU64,
}

impl Retained {
    fn new(memory: Arc<Memory>, offset: u64) -> Self {
        Self::counted(memory, offset, &RETAINED_BYTES)
    }

    fn counted(memory: Arc<Memory>, offset: u64, count: &'static AtomicU64) -> Self {
        count.fetch_add(memory.len as u64, Relaxed);
        Self { memory, offset, seq: RETAINED_SEQ.fetch_add(1, Relaxed), count }
    }

    fn len(&self) -> u64 {
        self.memory.len as u64
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        self.count.fetch_sub(self.memory.len as u64, Relaxed);
    }
}

/// Gives up changes of `records` (handle, record) waiting with kept bytes
/// while those bytes are more than `cap`, the one that kept bytes first
/// first: its bytes let go and no retry more, so it fails where it
/// completes, as a change with pieces missing failed before #83b (the
/// shown texture stays, `Record::retry`). The number given up.
fn cap_retained<H: MipTexture>(store: &mut Store<H>, mut records: Vec<(u64, &mut Record<H>)>, cap: u64) -> u32 {
    let kept = |c: &Change<H>| c.retained.iter().map(Retained::len).sum::<u64>();
    let mut given = 0;
    // (Counted again each round: the handle's changes going on after one
    // given up can fail, or be cancelled, and let their bytes go too.)
    while records.iter().flat_map(|(_, r)| r.changes.iter()).map(kept).sum::<u64>() > cap {
        let oldest = records
            .iter()
            .enumerate()
            .flat_map(|(i, (_, r))| r.changes.iter().enumerate().filter_map(move |(j, c)| Some((c.retained.first()?.seq, i, j))))
            .min();
        let Some((_, i, j)) = oldest else { break };
        let (handle, r) = &mut records[i];
        let c = &mut r.changes[j];
        c.retained = Vec::new();
        c.tries = RETRY_TRIES;
        c.due_us = None;
        add(KEPT_GIVEN_UP, 1);
        given += 1;
        if j == 0 {
            advance(store, *handle, r);
        }
    }
    given
}

/// Whether `c` needs nothing of the changes before it, the texture shown
/// from `shown`: found whole in the store, or bringing (by its own reads,
/// or by copies from the texture shown) every level it shows.
fn independent<H>(c: &Change<H>, shown: Option<u32>) -> bool {
    let Some(shape) = &c.shape else { return false };
    let before = shown.unwrap_or(shape.layout().desc.mips);
    c.found || c.first >= before || (c.new.0 <= c.first && c.new.1 >= before)
}

/// Where `r`'s front change waits for a retry or its texture's making and
/// a newer change, its reads all landed, needs nothing of it
/// ([`independent`]): the changes before that one are cancelled (never
/// shown, their kept bytes let go), and true. Changes still waiting for
/// reads are never cancelled, nor is a front change not waiting: the
/// success path is as before.
fn supersede<H: MipTexture>(store: &mut Store<H>, r: &mut Record<H>) -> bool {
    if !r.changes.front().is_some_and(|c| c.due_us.is_some() || c.out) {
        return false;
    }
    let shown = r.shown.as_ref().map(|s| s.0);
    let Some(newer) = r.changes.iter().rposition(|c| c.issued && c.open == 0 && !c.out && independent(c, shown)) else {
        return false;
    };
    if newer == 0 || r.changes.iter().take(newer).any(|c| !c.issued || c.open > 0) {
        return false;
    }
    for c in r.changes.drain(..newer) {
        if c.found
            && let (Some(name), Some(hosted)) = (c.name, &c.hosted)
        {
            store.release(name, hosted);
        }
        add(CANCELLED, 1);
    }
    // (As where a change is given up: the title may hold fewer levels than
    // it believes until the newer change completes.)
    r.retry = true;
    true
}

/// What the front change still needs before it can complete ([`needs`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Need {
    /// Nothing more: it completes now (shown, or given up).
    Nothing,
    /// Its texture made (no try is spent).
    Make,
    /// A retry of the pieces that missed their uploads (or of its texture,
    /// which the host could not make).
    Retry,
}

/// The pieces of the levels `[c.first, before)` (those the change brings
/// over the texture shown, which shows from `before`) that did not reach an
/// upload.
fn missing<H>(c: &Change<H>, shape: &Shape, before: u32) -> usize {
    let slices = piece_slices(shape);
    (c.first..before).flat_map(|level| (0..slices).map(move |slice| (level, slice))).filter(|p| !c.done.contains(p)).count()
}

/// What `c` needs before [`complete`] can show it, the texture shown from
/// `shown` (whole: `whole`).
fn needs<H: MipTexture>(c: &Change<H>, shown: Option<u32>, whole: bool) -> Need {
    if c.found || !has_upload_target(c) {
        return Need::Nothing;
    }
    let (Some(shape), Some(hosted)) = (&c.shape, &c.hosted) else { return Need::Nothing };
    let before = shown.unwrap_or(shape.layout().desc.mips);
    // (Nothing to show: it completes on the texture shown.)
    if before == c.first && whole {
        return Need::Nothing;
    }
    let missing = missing(c, shape, before);
    // Pieces missing whose bytes are not kept (a failed read, a misplaced
    // one) no retry brings.
    if missing > 0 && c.retained.is_empty() {
        return Need::Nothing;
    }
    if missing > 0 || hosted.unmade() {
        Need::Retry
    } else if hosted.is_made() {
        Need::Nothing
    } else {
        Need::Make
    }
}

/// Whether `r`'s front change (issued, its reads all landed) waits for a
/// retry or its texture's making: asked here if it was not
/// ([`MipTexture::schedule`]). One whose retries are spent completes (and
/// fails), its kept bytes let go.
fn waits_for_retry<H: MipTexture>(handle: u64, r: &mut Record<H>) -> bool {
    let (shown, whole) = (r.shown.as_ref().map(|s| s.0), r.shown_whole);
    let Some(c) = r.changes.front_mut() else { return false };
    if c.due_us.is_some() {
        return true;
    }
    let need = needs(c, shown, whole);
    let due = match need {
        Need::Nothing => None,
        Need::Make => Some(crate::host::now_us()),
        Need::Retry if c.tries < RETRY_TRIES => Some(crate::host::now_us() + RETRY_AFTER_US[c.tries as usize]),
        Need::Retry => {
            add(RETRIES_GIVEN_UP, 1);
            None
        }
    };
    match due {
        Some(due) if c.hosted.as_ref().is_some_and(|h| h.schedule(handle, due, need == Need::Make)) => {
            c.due_us = Some(due);
            true
        }
        // (No thread for its lane: as before, a change is given up at once,
        // a texture still to make too, [`complete`]: the shown texture
        // stays.)
        _ => {
            c.retained = Vec::new();
            false
        }
    }
}

/// A retry taken from a change ([`take_retry`]) to run with no lock
/// ([`run_retry`]).
struct Retry<H> {
    id: u64,
    shape: Arc<Shape>,
    hosted: Arc<H>,
    new: (u32, u32),
    retained: Vec<(Arc<Memory>, u64)>,
    /// The pieces its change has uploaded already.
    skip: Vec<(u32, u32)>,
    cpu: bool,
    /// The layout the range's bytes are in where it is not the texture's
    /// own ([`Range::shifted`]), with the title level its level 0 is.
    image: Option<(vicity_formats::texture::Layout, u32)>,
    origin: (Kind, bool),
}

/// What a retry made.
struct Retried<U> {
    uploads: Vec<U>,
    done: Vec<(u32, u32)>,
    cpu: Vec<(u32, Vec<u8>)>,
    hashes: Vec<((u32, u32), u64)>,
}

/// The retry (or making) of `r`'s front change if it is due at `now_us`
/// and of `lane` (a making: `Some(true)`; a retry: `Some(false)`; either:
/// `None`): `Err(Some((due, make)))` when it is due later or of the other
/// lane (`make`: the making lane's), `Err(None)` when none is asked. A
/// texture the host could not make is replaced by a new one of `fresh`'s
/// (none: the old one, whose making fails again). Counted a try where it
/// retries pieces or a texture.
fn take_retry<H: MipTexture>(
    r: &mut Record<H>, now_us: u64, fresh: impl FnOnce(&Shape) -> Option<Arc<H>>, lane: Option<bool>,
) -> Result<Retry<H>, Option<(u64, bool)>> {
    let (key, cpu, origin) = (r.key, r.range.cpu_read, (r.range.kind, r.range.shifted));
    let c = r.changes.front_mut().filter(|c| !c.out).ok_or(None)?;
    let due = c.due_us.ok_or(None)?;
    let make = c.retained.is_empty() && !c.hosted.as_ref().is_some_and(|h| h.unmade());
    if due > now_us || lane.is_some_and(|l| l != make) {
        return Err(Some((due, make)));
    }
    c.due_us = None;
    let (Some(shape), Some(hosted)) = (c.shape.clone(), c.hosted.clone()) else { return Err(None) };
    if !make {
        c.tries += 1;
        add(RETRIES, 1);
    } else {
        add(MADE_AHEAD, 1);
    }
    if hosted.unmade()
        && let Some(new) = fresh(&shape)
    {
        // (Nothing reached the old one: it was never made.)
        c.hosted = Some(new);
        c.done.clear();
        c.cpu_slices.clear();
        c.hashes.clear();
    }
    c.out = true;
    let image = (r.range.shifted && c.first > 0).then(|| shifted_layout(&key, c.first).map(|l| (l, c.first))).flatten();
    Ok(Retry {
        id: c.id,
        shape,
        hosted: c.hosted.clone().expect("a change's texture"),
        new: c.new,
        retained: c.retained.iter().map(|k| (k.memory.clone(), k.offset)).collect(),
        skip: c.done.iter().copied().collect(),
        cpu,
        image,
        origin,
    })
}

/// Runs a retry, with no lock: the texture made, and the kept bytes'
/// pieces not uploaded yet detiled into upload memory.
fn run_retry<H: MipTexture>(job: &Retry<H>) -> Retried<H::Upload> {
    let _zone = vicity_tracy::zone!("mips: a retry");
    let mut got = Retried { uploads: Vec::new(), done: Vec::new(), cpu: Vec::new(), hashes: Vec::new() };
    if !job.hosted.make_resource() {
        return got;
    }
    let mut skip = job.skip.clone();
    for (memory, offset) in &job.retained {
        // SAFETY: kept once every byte of it had landed.
        let bytes = unsafe { memory.bytes() };
        let d = detile_but(
            &job.shape,
            &job.hosted,
            job.new,
            *offset,
            bytes,
            job.cpu,
            job.image.as_ref(),
            DETILED_BYTES,
            kept_check(),
            &skip,
        );
        skip.extend(&d.done);
        got.done.extend(d.done);
        got.uploads.extend(d.upload);
        got.cpu.extend(d.cpu);
        got.hashes.extend(d.hashes);
    }
    got
}

/// A retry of change `job.id` of `r` ran: its uploads go to `queue` (under
/// the handles' lock, before the completion they allow) where the change
/// still has that texture, and the handle's changes go on. A retry of a
/// change no longer there (the handle released, its slot used again) is
/// dropped.
fn apply_retry<H: MipTexture>(
    store: &mut Store<H>, handle: u64, r: &mut Record<H>, job: &Retry<H>, got: Retried<H::Upload>,
    mut queue: impl FnMut(H::Upload),
) {
    let Some(c) = r.changes.front_mut().filter(|c| c.id == job.id && c.out) else { return };
    c.out = false;
    if c.hosted.as_ref().is_some_and(|h| Arc::ptr_eq(h, &job.hosted)) {
        for upload in got.uploads {
            queue(upload);
        }
        c.done.extend(got.done);
        c.cpu_slices.extend(got.cpu);
        let origin = job.origin;
        c.hashes.extend(got.hashes.into_iter().map(|(piece, hash)| (piece, (hash, origin.0, origin.1))));
    }
    advance(store, handle, r);
}

/// A thread for the retries ([`RETRY_LANE`]) or for the makings of
/// textures still to make before their change is shown ([`MAKE_LANE`]),
/// apart so that a drop, which gives memory back, never waits behind a
/// retry: the handles whose front change asked for it, with when it is due.
struct Lane {
    name: &'static str,
    make: bool,
    due: Mutex<BTreeMap<u64, u64>>,
    asked: std::sync::Condvar,
    /// Its thread was started (false: it could not be).
    started: std::sync::OnceLock<bool>,
    /// It stopped (the device removed): asked for nothing more (under
    /// `due`'s lock).
    stopped: AtomicBool,
    /// Its work for a handle: (handle, a making, give up) ([`retry_one`]).
    work: fn(u64, bool, bool),
    /// Whether the device is removed (`crate::host::device_removed`).
    removed: fn() -> bool,
}

static RETRY_LANE: Lane = Lane::new("vicity-mip-retry", false, retry_one, crate::host::device_removed);
static MAKE_LANE: Lane = Lane::new("vicity-mip-make", true, retry_one, crate::host::device_removed);

fn lane(make: bool) -> &'static Lane {
    if make { &MAKE_LANE } else { &RETRY_LANE }
}

impl Lane {
    const fn new(name: &'static str, make: bool, work: fn(u64, bool, bool), removed: fn() -> bool) -> Self {
        Self {
            name,
            make,
            due: Mutex::new(BTreeMap::new()),
            asked: std::sync::Condvar::new(),
            started: std::sync::OnceLock::new(),
            stopped: AtomicBool::new(false),
            work,
            removed,
        }
    }

    /// [`MipTexture::schedule`] for the host's textures: the lane's thread
    /// (started at the first) wakes for `handle` at `due_us`. False where
    /// it could not be started, or stopped.
    fn wake(&'static self, handle: u64, due_us: u64) -> bool {
        let started = *self.started.get_or_init(|| {
            let made = std::thread::Builder::new().name(self.name.into()).spawn(move || self.run());
            if let Err(e) = &made {
                tracing::warn!(
                    "mip handles: no thread {} ({e}): an incomplete change, or one whose texture is still to make, \
                     is given up at once (the shown texture stays)",
                    self.name
                );
            }
            made.is_ok()
        });
        if !started {
            return false;
        }
        let mut due = self.due.lock().unwrap_or_else(|e| e.into_inner());
        if self.stopped.load(Relaxed) {
            return false;
        }
        let at = due.entry(handle).or_insert(due_us);
        *at = (*at).min(due_us);
        drop(due);
        self.asked.notify_one();
        true
    }

    /// The lane's thread: the work due, each with the handles' lock only
    /// to take it and to apply it. At the device's removal it stops: what
    /// is asked of it then is given up, and it is asked nothing more
    /// ([`Lane::wake`]: given up at once, as with no thread).
    fn run(&'static self) {
        loop {
            let ready: Vec<u64> = {
                let mut due = self.due.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    let now = crate::host::now_us();
                    let ready: Vec<u64> = due.iter().filter(|&(_, &at)| at <= now).map(|(&h, _)| h).collect();
                    if !ready.is_empty() {
                        for h in &ready {
                            due.remove(h);
                        }
                        break ready;
                    }
                    let wait = due.values().min().map_or(std::time::Duration::from_secs(1), |&at| {
                        std::time::Duration::from_micros(at.saturating_sub(now).max(1000))
                    });
                    due = self.asked.wait_timeout(due, wait).unwrap_or_else(|e| e.into_inner()).0;
                }
            };
            if (self.removed)() {
                let rest: Vec<u64> = {
                    let mut due = self.due.lock().unwrap_or_else(|e| e.into_inner());
                    self.stopped.store(true, Relaxed);
                    std::mem::take(&mut *due).into_keys().collect()
                };
                tracing::warn!("mip handles: the device is removed; thread {} stops, its changes are given up", self.name);
                for handle in ready.into_iter().chain(rest) {
                    (self.work)(handle, self.make, true);
                }
                return;
            }
            for handle in ready {
                (self.work)(handle, self.make, false);
            }
        }
    }
}

/// The retry (`make`: the making) of `handle`'s front change, if one is
/// due; `give_up`: the change is given up instead (the device removed).
fn retry_one(handle: u64, make: bool, give_up: bool) {
    retry_one_in::<Hosted>(
        handle,
        make,
        give_up,
        crate::host::now_us(),
        &mut |f| {
            with_mips(|m| {
                // (A handle released since, or of another kind: nothing to
                // retry, and no premise said for it.)
                if mip_record(m, handle).is_ok() {
                    f(&mut m.store, &mut m.slots);
                }
            })
        },
        &|of, handle, due| lane(of).wake(handle, due),
        &Hosted::for_handle,
        &mut |upload| queue([upload]),
    );
}

/// [`retry_one`], the handles' lock (`locked` runs its argument under it),
/// the lanes (`wake(make, handle, due)`, [`Lane::wake`]), a new texture
/// (`fresh`) and the upload queue given: the job taken under the lock, run
/// with none, applied under it. A job of the other lane is asked of it
/// (no thread there: the change goes on with none asked, and is given up
/// as with no thread).
#[allow(clippy::too_many_arguments)] // the lock's, the lanes' and the queue's
fn retry_one_in<H: MipTexture>(
    handle: u64, make: bool, give_up: bool, now_us: u64,
    locked: &mut dyn FnMut(&mut dyn FnMut(&mut Store<H>, &mut [Slot<H>])), wake: &dyn Fn(bool, u64, u64) -> bool,
    fresh: &dyn Fn(&Shape) -> Option<Arc<H>>, queue: &mut dyn FnMut(H::Upload),
) {
    let mut job = None;
    locked(&mut |store, slots| {
        let Ok(r) = record_in(slots, handle) else { return };
        if give_up {
            if let Some(c) = r.changes.front_mut().filter(|c| !c.out) {
                (c.due_us, c.retained, c.tries) = (None, Vec::new(), RETRY_TRIES);
            }
            advance(store, handle, r);
            return;
        }
        match take_retry(r, now_us, fresh, Some(make)) {
            Ok(taken) => job = Some(taken),
            Err(Some((due, of))) => {
                if !wake(of, handle, due) {
                    if let Some(c) = r.changes.front_mut() {
                        c.due_us = None;
                    }
                    advance(store, handle, r);
                }
            }
            Err(None) => advance(store, handle, r),
        }
    });
    let Some(job) = job else { return };
    let mut got = Some(run_retry(&job));
    locked(&mut |store, slots| {
        let Ok(r) = record_in(slots, handle) else { return };
        if let Some(got) = got.take() {
            apply_retry(store, handle, r, &job, got, &mut *queue);
        }
    });
}

/// Only a whole store hit or a complete set of uploads and proven copies
/// may change the registry, store holds, CPU image or shown level. This
/// proves sources at enqueue time. A later drain failure needs host feedback.
fn complete<H: MipTexture>(store: &mut Store<H>, handle: u64, r: &mut Record<H>, c: Change<H>) -> bool {
    let (Some(shape), Some(hosted)) = (c.shape, c.hosted) else { return false };
    if c.first >= shape.layout().desc.mips || hosted.unmade() {
        if c.found && let Some(name) = c.name {
            store.release(name, &hosted);
        }
        return false;
    }
    if c.found {
        let Some(name) = c.name else { return false };
        // The texture it shows already: the change's hold is let go.
        if r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, &hosted)) {
            store.release(name, &hosted);
            return true;
        }
        H::exchange(handle, r, c.first, shape.clone(), hosted.clone(), Vec::new());
        if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
            store.release(old_name, old);
        }
        r.shown = Some((c.first, shape, hosted));
        (r.shown_name, r.shown_whole, r.shown_hashes) = (Some(name), true, c.found_hashes);
        return true;
    }
    let end = shape.layout().desc.mips;
    let slices = piece_slices(&shape);
    let before = r.shown.as_ref().map_or(end, |s| s.0);
    if before == c.first && r.shown_whole {
        return r.shown.as_ref().is_some_and(|s| !s.2.unmade());
    }
    // done contains only mapped pieces whose upload was queued. Never
    // use the queued predecessor's intent as proof of what can be copied.
    let missing = (c.first..before)
        .flat_map(|level| (0..slices).map(move |slice| (level, slice)))
        .filter(|p| !c.done.contains(p))
        .count();
    if missing > 0 {
        premise(PLACE, || format!("handle {handle:#x}: missing {missing} pieces of levels {}..{before}", c.first));
        return false;
    }
    let mut hashes = c.hashes;
    let mut subresources = Vec::new();
    let kept = c.first.max(before)..end;
    #[cfg(feature = "diagnostics")]
    let mut bytes = 0;
    if !kept.is_empty() {
        let Some((_, old_shape, old)) = &r.shown else { return false };
        if !r.shown_whole || old.unmade() {
            return false;
        }
        for level in kept {
            for slice in 0..slices {
                let (Some(from), Some(to)) = (
                    subresource(old_shape.levels(), old.desc(), level, slice),
                    subresource(shape.levels(), hosted.desc(), level, slice),
                ) else {
                    premise(PLACE, || format!("handle {handle:#x}: no copy mapping for level {level} slice {slice}"));
                    return false;
                };
                subresources.push((from, to));
                #[cfg(feature = "diagnostics")]
                {
                    // This calls the device; only the diagnostic byte counter needs it.
                    bytes += footprint(hosted.desc(), to).map_or(0, |f| f.3);
                }
                if let Some(&h) = r.shown_hashes.as_ref().and_then(|h| h.get(&(level, slice))) {
                    hashes.insert((level, slice), h);
                }
            }
        }
    }
    // Made before it is shown, on the making lane, never here under the
    // handles' lock, nor by the drain, which, short of memory, would show a
    // texture its copies never reached. Not made (that lane has no thread,
    // or the host refused it): given up, the shown texture stays
    // ([`advance`] says it).
    if !hosted.is_made() {
        return false;
    }
    // (Counted once it is exchanged: review r3 of #83b, R4.)
    add(CARD_COPIES, subresources.len() as u64);
    // A handle's first texture whose uploads more than one drain may have
    // sent some of: more than one read, or a piece retried (review r5 of
    // #83b, H1: it is not sent before the drain that takes its exchange).
    #[cfg(feature = "diagnostics")]
    if r.shown.is_none() && (c.reads > 1 || c.tries > 0) {
        add(FIRST_SPLIT, 1);
    }
    #[cfg(feature = "diagnostics")]
    add(CARD_BYTES, bytes);
    H::exchange(handle, r, c.first, shape.clone(), hosted.clone(), subresources);
    let hashes = kept_check().then(|| Arc::new(hashes));
    let indexed = c.name.filter(|&name| store.enter(name, r.key, &hosted, hashes.clone()));
    if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
        store.release(old_name, old);
    }
    if r.range.cpu_read && r.cpu_image.is_none() {
        r.cpu_image = cpu_image_of(c.cpu_slices, &shape);
    }
    r.shown = Some((c.first, shape, hosted));
    (r.shown_name, r.shown_whole, r.shown_hashes) = (indexed, true, hashes);
    true
}

/// `hosted` (of `shape`, from title level `first`) is `handle`'s texture
/// from now on, after `ops`: the registry's entry and the ops under the
/// queue's lock, so a drain takes both or neither (its making of the
/// handle's slots finds the new entry). A texture no drain has sent waits
/// behind the handle's entry until the drain that takes these ops has
/// sent them (`crate::texevents::handle_shows`, `handle_sent`): that drain
/// finds it waiting, as the registry has it before the ops are queued.
fn exchange(handle: u64, r: &Record, first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>, mut ops: Vec<Op>) {
    ops.push(Op::Shows { handle, hosted: hosted.clone() });
    add(EXCHANGED, 1);
    let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
    crate::texevents::handle_shows(handle, r.key, first, shape, hosted);
    queued.extend(ops);
}

/// A plain image of a texture's level ([`cpu_image`]: level 0;
/// [`level_image`]: the level asked for): tight rows (of blocks for a
/// block-compressed format), slices in order.
#[derive(Clone, Debug)]
pub struct CpuImage {
    pub bytes: std::sync::Arc<[u8]>,
    /// The level's width and height in texels, and its depth (a volume's)
    /// or slices.
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The bytes of one row (of blocks) in `bytes`, and the rows of a slice.
    pub row_bytes: u32,
    pub rows: u32,
}

/// The plain image of level 0 kept for a handle handed out with
/// [`Range::cpu_read`]; none while level 0 has not been detiled for it.
pub fn cpu_image(handle: u64) -> Option<CpuImage> {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.cpu_image.clone(),
        Err(kind) => {
            premise(kind, || format!("cpu_image({handle:#x})"));
            None
        }
    })
}

// ---------------------------------------------------------------------------
// Kept textures (module comment).

/// Frames after a drop when its bytes are taken to be free space of the
/// heaps by the allocator's own count: the slots that showed the texture keep it for up to
/// `crate::texevents`' two frames of linger, and its memory goes when the
/// submissions running at the drop have finished (`crate::host::retire`)
/// and the release thread has dropped it ([`Going::still`]).
const GOING_FRAMES: u64 = 3;

/// Bytes dropped from the store that the heaps' own count may not show
/// free yet ([`Store::trim`]).
struct Going {
    /// The submission started and the frame at the drop, and the bytes.
    started: u64,
    at: u64,
    bytes: u64,
    /// The objects given to the release thread when the submissions and
    /// frames above were past (`crate::release::progress`); none before.
    given: Option<u64>,
}

impl Going {
    /// Whether the bytes may not be free yet: the submissions running at
    /// the drop have not finished (`finished` is the last that has), or
    /// [`GOING_FRAMES`] have not passed (`frame` is now), or, those past,
    /// the release thread has not dropped what it had been given then
    /// (`progress`, its figures now). The texture's resource is among that
    /// as a rule; one let go later than the frames (a slot that held it
    /// longer), or given to the thread a second time from a drop there, is
    /// not waited for, as it was not before the thread.
    ///
    /// The texture's piece goes back to its heap only at the release of its
    /// resource, the release thread's (`crate::release`): `Hosted`'s drop
    /// retires the resource and the burial gives it to the thread, which
    /// may be behind slow destructions given before it (the phone opened:
    /// a second of them). Its bytes counted free while it is not would drop
    /// more kept textures a frame for the same free space, the store
    /// emptied as the module comment ("The limit") tells. What the thread
    /// had been given is taken as a mark, once, rather than "the thread has
    /// work" alone: the thread is given objects at almost every view slot
    /// rewritten, and entries kept while any wait would be kept through a
    /// busy stretch, their bytes counted free while they are in use again.
    fn still(&mut self, finished: u64, frame: u64, progress: [u64; 2]) -> bool {
        if finished < self.started || frame < self.at + GOING_FRAMES {
            return true;
        }
        let [given, dropped] = progress;
        dropped < *self.given.get_or_insert(given)
    }
}

/// A texture of the store.
struct Stored<H> {
    hosted: Arc<H>,
    /// The description it is of: a name found with another is not taken.
    key: [u32; 14],
    /// The handles that show it and the open changes that took it; none:
    /// kept, at `since` in [`Store::kept`], of `bytes`.
    users: u32,
    since: u64,
    bytes: u64,
    /// With [`kept_check`]: its pieces' hashes.
    hashes: Option<Arc<Hashes>>,
}

/// Every complete mip texture on the card by its name (module comment,
/// "Kept textures"). Under the handles' lock.
struct Store<H = Hosted> {
    by_name: crate::host::FastMap<Name, Stored<H>>,
    /// The kept side, least recently kept first: by when, the name.
    kept: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    /// Bytes dropped that the system may count still.
    going: VecDeque<Going>,
    /// The frame of the last look at the card's memory ([`Store::trim`]).
    looked: u64,
    /// The most the kept side holds ([`kept_limit`], at the last look; zero
    /// before one).
    limit: u64,
}

impl<H> Default for Store<H> {
    fn default() -> Self {
        Self {
            by_name: Default::default(),
            kept: BTreeMap::new(),
            tick: 0,
            kept_bytes: 0,
            going: VecDeque::new(),
            looked: 0,
            limit: 0,
        }
    }
}

impl<H: MipTexture> Store<H> {
    /// The texture of `name` for a change of a handle of description `key`
    /// (texinfo `texinfo`, for the premise), now one of its users, with its
    /// hashes; none: not on the card (counted).
    fn find(&mut self, name: Name, key: &[u32; 14], texinfo: usize) -> Option<(Arc<H>, Option<Arc<Hashes>>)> {
        let Some(s) = self.by_name.get_mut(&name) else {
            add(NOT_FOUND, 1);
            return None;
        };
        if s.key != *key {
            let other = s.key;
            premise(KEPT_OTHER_DESC, || {
                format!("{name:?} (texinfo {texinfo:#x}) asked for with description {key:x?}; the store's is of {other:x?}")
            });
            add(NOT_FOUND, 1);
            return None;
        }
        if s.hosted.unmade() {
            add(NOT_FOUND, 1);
            return None;
        }
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            add(FROM_KEPT, 1);
        } else {
            add(FROM_SHOWN, 1);
        }
        s.users += 1;
        Some((s.hosted.clone(), s.hashes.clone()))
    }

    /// `hosted`, a complete texture of `name` that a handle shows from now
    /// on, made by a change that was not found: the store's, with that
    /// handle its user, unless a texture of the name has users already (it
    /// was read again while another was on its way: shown, not indexed). A
    /// kept one of the name is dropped for it.
    fn enter(&mut self, name: Name, key: [u32; 14], hosted: &Arc<H>, hashes: Option<Arc<Hashes>>) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                add(NOT_INDEXED, 1);
                return false;
            }
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            add(SUPERSEDED, 1);
        }
        self.by_name.insert(name, Stored { hosted: hosted.clone(), key, users: 1, since: 0, bytes: 0, hashes });
        true
    }

    /// One user of `name`'s texture `hosted` lets it go (a handle released,
    /// another texture shown in its place, a found change discarded). With
    /// none left it is kept, if the host made it; else it leaves the store.
    fn release(&mut self, name: Name, hosted: &Arc<H>) {
        let Some(s) = self.by_name.get_mut(&name).filter(|s| Arc::ptr_eq(&s.hosted, hosted)) else { return };
        s.users = s.users.saturating_sub(1);
        if s.users > 0 {
            return;
        }
        let Some(bytes) = s.hosted.bytes() else {
            self.by_name.remove(&name);
            return;
        };
        self.tick += 1;
        (s.since, s.bytes) = (self.tick, bytes);
        self.kept.insert(self.tick, name);
        self.kept_bytes += bytes;
        add(KEPT_ENTERED, 1);
        self.trim();
    }

    /// Drops kept textures, least recently kept first, until the host
    /// textures' heaps have the free space the card's budget asks for
    /// (module comment, "The limit"; the bytes dropped whose textures may
    /// not have gone yet count as free). With no budget reported, nothing
    /// is kept. Looked at once a frame, at the first call of it: a frame
    /// keeps tens of textures and sends tens of submissions.
    fn trim(&mut self) {
        if self.kept.is_empty() {
            return;
        }
        let frame = crate::frame::current();
        if self.looked == frame {
            self.trim_to_limit(frame);
            return;
        }
        self.looked = frame;
        let Some(f) = crate::cardmem::figures() else {
            premise(KEPT_NO_BUDGET, || "the system reports no budget for the card's memory: nothing is kept".into());
            while self.drop_oldest(frame).is_some() {}
            return;
        };
        // A ceiling on the kept side by the target, as a fork of this layer (GPL-3.0-or-later): kept up to the
        // card's target, a session's kept textures filled a 16 GB card where the fork's held near 6 GB.
        self.limit = kept_limit(f.target(), kept_cap());
        self.trim_to_limit(frame);
        let finished = crate::host::finished();
        let progress = crate::release::progress();
        self.going.retain_mut(|g| g.still(finished, frame, progress));
        let going: u64 = self.going.iter().map(|g| g.bytes).sum();
        let asked = (f.used + f.reserve()).saturating_sub(f.target());
        if asked == 0 {
            return;
        }
        let Some([heaps, taken]) = crate::texheap::bytes() else { return };
        let mut free = heaps.saturating_sub(taken) + going;
        while free < asked {
            let Some(bytes) = self.drop_oldest(frame) else { break };
            free += bytes;
        }
    }

    fn trim_to_limit(&mut self, frame: u64) {
        while self.limit > 0 && self.kept_bytes > self.limit {
            if self.drop_oldest(frame).is_none() {
                break;
            }
        }
    }

    /// The least recently kept texture leaves the store (counted): its
    /// bytes, none with nothing kept.
    fn drop_oldest(&mut self, frame: u64) -> Option<u64> {
        let (_, name) = self.kept.pop_first()?;
        let s = self.by_name.remove(&name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
        self.going.push_back(Going { started: crate::host::started(), at: frame, bytes: s.bytes, given: None });
        add(DROPPED, 1);
        add(DROPPED_BYTES, s.bytes);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED, 1);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED_BYTES, s.bytes);
        Some(s.bytes)
    }
}

/// The bytes of the kept textures (`crate::hostmem`'s line), under the
/// handles' lock.
pub(crate) fn kept_bytes() -> u64 {
    with_mips(|m| m.store.kept_bytes)
}

/// The store's look at the card's memory once a submission
/// (`Host::mips_send`).
static TRIMMED_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

pub(crate) fn submission() {
    let frame = crate::frame::current();
    if TRIMMED_FRAME.load(Relaxed) == frame {
        return;
    }
    if with_mips(|m| {
        m.store.trim();
        m.store.looked == frame
    }) {
        TRIMMED_FRAME.store(frame, Relaxed);
    }
}

/// Diagnostics builds with `VICITY_KEPT_CHECK=1` (read once): a change
/// answered from the store is still read and detiled as before, and the
/// hash of each piece it detiles is compared with the hash of what filled
/// the found texture there ([`Stored::hashes`], made at its fill and
/// carried through the card copies of the levels a change keeps). The
/// found texture is the one shown all the same.
fn kept_check() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICITY_KEPT_CHECK").is_some_and(|v| v == "1"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// How many differences [`compare`] says, each with its piece.
const DIFFERENCES_SAID: u64 = 8;
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

/// The pieces a read for the check detiled (`hashes`) against what filled
/// the found texture: counted compared and different, the first few said.
fn compare(check: &Check, handle: u64, hashes: &[((u32, u32), u64)]) {
    for &((level, slice), hash) in hashes {
        let Some(&(expected, kind, shifted)) = check.expected.as_ref().and_then(|e| e.get(&(level, slice))) else {
            add(CHECK_UNCOMPARED, 1);
            continue;
        };
        add(CHECK_COMPARED, 1);
        if expected == hash {
            continue;
        }
        add(CHECK_DIFFERENT, 1);
        let what = || {
            format!(
                "{:?}: level {level} slice {slice} read by handle {handle:#x} ({:?}, shifted {}) differs from what filled \
                 the found texture there (read by a handle {kind:?}, shifted {shifted})",
                check.name, check.kind, check.shifted
            )
        };
        if DIFFERENCES.fetch_add(1, Relaxed) < DIFFERENCES_SAID {
            tracing::debug!("kept mip textures: the check: {}", what());
        }
        premise(KEPT_DIFFERENT, what);
    }
}

// ---------------------------------------------------------------------------
// Loaded handles.

/// A loaded texture at its place (`tex_init_loaded_q`, replaced whole in
/// the front end): what [`hand_out_loaded`] takes.
#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    /// The title's texture object (its address: a name for the
    /// diagnostics).
    pub texture: usize,
    /// The console description as it stands when the title creates the
    /// texture's resource (the level count cut to what its bytes hold).
    pub desc: [u32; 14],
    /// The texture's bytes in title memory, whole there (a resource's
    /// chunks are read before its place), and their size.
    pub memory: usize,
    pub size: u64,
}

/// A loaded handle's own part of its record.
struct Loading {
    /// The texture's memory field names the handle ([`field_names`]), and
    /// whether the front end has said so once (before that the handle lives
    /// whatever names it: the title is creating its resource).
    field: bool,
    told: bool,
    /// The layer's resource objects at the handle that live
    /// (`crate::resource` `at_handle`).
    objects: u32,
    /// Its upload while the drain has not sent it ([`sent`]): where
    /// [`level_image`] reads its levels; and whether the drain has sent its
    /// upload and exchange (its texture is in its resting state from then).
    unsent: Option<Unsent>,
    sent: bool,
}

/// A loaded handle's upload memory, kept until its upload is on the queue.
struct Unsent {
    /// Keeps the memory mapped.
    _buffer: ID3D12Resource,
    /// The mapping's start: the footprints' offsets are from there.
    base: *const u8,
    copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}
// SAFETY: the mapping of a live upload buffer the card only reads; it is
// read under the handles' lock.
unsafe impl Send for Unsent {}

thread_local! {
    /// The loaded textures handed out on this thread since its last place
    /// ended ([`placed_pages`]): handle, memory, bytes.
    static NOTES: std::cell::RefCell<Vec<(u64, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// One detile visits each (level, slice) at most once and only records
/// mapped, successful pieces. A short upload must not even become unsent
/// CPU data. It has never been queued, so it can be dropped here.
fn loaded_upload<H: MipTexture>(shape: &Shape, hosted: &Arc<H>, bytes: &[u8]) -> Option<(H::Upload, *const u8)> {
    let mips = shape.layout().desc.mips;
    let d = detile(shape, hosted, (0, mips), 0, bytes, false, None, LOADED_BYTES, false);
    let required = mips as usize * piece_slices(shape) as usize;
    if d.misplaced || d.done.len() != required {
        premise(PLACE, || format!("loaded texture: {} of {required} pieces from {} bytes", d.done.len(), bytes.len()));
        return None;
    }
    Some((d.upload?, d.base))
}

/// A handle for loaded texture `l`. On success the bytes
/// at `l.memory` are detiled here, on the calling thread, into upload
/// memory by the full layout of `l.desc` (the levels and places the texture
/// events take for the description, `crate::texevents::handle_shape`), and
/// their upload is queued for the next submission's drain; the handle shows
/// that texture from now on, and its level set never changes. The texture
/// rests in the shader-read and copy-source states
/// (`crate::texevents::Hosted::for_loaded`). Its range is noted for this
/// thread's place ([`placed_pages`]). Never 0.
pub fn hand_out_loaded(l: &Loaded) -> u64 {
    let _zone = vicity_tracy::zone!("mips: a loaded texture handed out");
    add(LOADED_HANDED, 1);
    let key = crate::resource::placed_desc_key(&l.desc);
    let shape = crate::texevents::handle_shape(&key, 0);
    let hosted = shape.as_deref().and_then(Hosted::for_loaded);
    let texture = l.texture;
    let range = Range {
        kind: Kind::Whole,
        texinfo: l.texture,
        class: 0,
        desc: l.desc,
        first: 0,
        size: l.size,
        cpu_read: false,
        shifted: false,
        content: None,
    };
    let mut record = Record::new(range);
    record.loaded = Some(Box::new(Loading { field: false, told: false, objects: 0, unsent: None, sent: false }));
    let mut ops = Vec::new();
    match (&shape, &hosted) {
        (Some(shape), Some(hosted)) if l.memory != 0 && l.size != 0 => {
            // SAFETY: the texture's bytes, which the title's own constructor
            // gave the card as its memory: committed and readable, written
            // by the storage read before the place.
            let bytes = unsafe { std::slice::from_raw_parts(l.memory as *const u8, l.size as usize) };
            if let Some((upload, base)) = loaded_upload(shape, hosted, bytes) {
                if let Op::Upload { buffer, copies, .. } = &upload
                    && let Some(loading) = record.loaded.as_mut()
                {
                    loading.unsent = Some(Unsent { _buffer: buffer.clone(), base, copies: copies.clone() });
                }
                ops.push(upload);
                ops.push(Op::Shows { handle: 0, hosted: hosted.clone() });
                record.shown = Some((0, shape.clone(), hosted.clone()));
            }
        }
        _ => premise(PLACE, || format!("loaded texture {texture:#x} has no layout, host texture or bytes")),
    }
    let complete = record.shown.is_some();
    if !complete {
        premise(LOADED_INCOMPLETE, || format!("loaded texture {texture:#x} unavailable ({} bytes)", l.size));
    }
    let handle = with_mips(|m| {
        let handle = insert(m, record);
        if handle == HANDLE {
            return handle;
        }
        // The entry and the ops under the queue's lock, as at a change's
        // completion: a drain takes both or neither.
        if let (Some(shape), Some(hosted)) = (&shape, &hosted)
            && let Some(Op::Shows { handle: h, .. }) = ops.last_mut()
        {
            *h = handle;
            let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
            crate::texevents::handle_shows(handle, key, 0, shape.clone(), hosted.clone());
            queued.extend(ops);
        }
        handle
    });
    // Only give up the title's source pages after a complete upload.
    if complete && handle != HANDLE {
        NOTES.with(|n| n.borrow_mut().push((handle, l.memory, l.size as usize)));
    }
    handle
}

/// Whether `handle` is a loaded handle that lives.
pub fn is_loaded(handle: u64) -> bool {
    with_mips(|m| record(m, handle).is_ok_and(|r| r.loaded.is_some()))
}

/// Whether the texture's memory field names loaded handle `handle`: true
/// when `tex_create_d3d_resource` has returned and kept it there, false
/// when it has not (it kept 0, or took a committed way) and from the
/// replaced `tex_release`. The handle is released when neither the field
/// nor an object of the layer's names it any more; one that nothing names
/// when the front end first says is counted. Idempotent; a handle of the
/// other kind, or one not known, is left alone.
pub fn field_names(handle: u64, names: bool) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        let first = !l.told;
        l.told = true;
        l.field = names;
        if l.field || l.objects > 0 {
            return;
        }
        if first {
            add(UNNAMED, 1);
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The answer to an object asked for at a handle (`crate::resource`
/// `create_at_address`, device method 0x428).
pub(crate) enum AtHandle {
    /// A mip handle, or one not known: success with no object, as before.
    Mip,
    /// A loaded handle: an object whose texture is this one, in this
    /// resting state (a host resource state).
    Loaded(ID3D12Resource, u32),
    /// Refused (said).
    Refused,
}

/// An object of description `words` in initial layout `layout` (the title's
/// barrier layout) asked for at `handle`. At a loaded handle the object
/// names the handle from here until [`object_gone`] (also when its texture
/// cannot be made: then it is gone here).
pub(crate) fn object_asked(handle: u64, words: &[u32; 14], layout: u32) -> AtHandle {
    let hosted = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                add(OBJECTS_ASKED, 1);
                premise(kind, || format!("a resource object asked for at {handle:#x}"));
                return Err(AtHandle::Mip);
            }
        };
        if r.loaded.is_none() {
            add(OBJECTS_ASKED, 1);
            return Err(AtHandle::Mip);
        }
        let texinfo = r.range.texinfo;
        // The description's layout word (11) names how the memory at the
        // address is tiled. The title leaves it 0 where the place named
        // one, in the place's own tracked path (`tex_create_d3d_resource`,
        // its description made with no swizzle allowed, 0x14193E066) and in
        // the promotion of a placed texture
        // (`tex_ensure_d3d_resource_at_address` 0x1456F7FC0): the object is
        // of the same texels, which the handle's texture holds detiled, so
        // a 0 there is the handle's own.
        let mut asked = crate::resource::placed_desc_key(words);
        if asked[11] == 0 {
            asked[11] = r.key[11];
        }
        if asked != r.key {
            premise(OTHER_DESC, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) with description \
                     {words:x?}, not the handle's {:x?}: refused",
                    r.key
                )
            });
            return Err(AtHandle::Refused);
        }
        // The layouts that write: render target, unordered access, depth
        // write, copy and resolve destination, and the queue-specific
        // unordered access and copy destination ones.
        const WRITES: [u32; 9] = [2, 3, 4, 8, 10, 20, 23, 26, 29];
        if WRITES.contains(&layout) {
            premise(LAYOUT, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) in layout {layout}, \
                     which writes"
                )
            });
        }
        let Some((_, _, hosted)) = r.shown.clone() else {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, which has no texture: refused"));
            return Err(AtHandle::Refused);
        };
        if let Some(l) = r.loaded.as_mut() {
            l.objects += 1;
        }
        Ok(hosted)
    });
    let hosted = match hosted {
        Ok(hosted) => hosted,
        Err(answer) => return answer,
    };
    // Made outside the handles' lock (the object names the handle already,
    // so it lives meanwhile).
    match hosted.texture(crate::texevents::Maker::Slot) {
        Some(texture) => {
            add(OBJECTS_MADE, 1);
            AtHandle::Loaded(texture.clone(), hosted.rest().0 as u32)
        }
        None => {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, whose texture the host did not make: refused"));
            object_gone(handle);
            AtHandle::Refused
        }
    }
}

/// The layer's object at loaded handle `handle` is gone (the title's last
/// Release landed, or the object was refused): it names the handle no
/// more.
pub(crate) fn object_gone(handle: u64) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        l.objects = l.objects.saturating_sub(1);
        if !l.told || l.field || l.objects > 0 {
            return;
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The title mapped the layer's object at loaded handle `handle`: it is
/// given the handle, which faults where it is used as an address.
pub(crate) fn object_mapped(handle: u64) {
    premise(MAPPED, || format!("the resource object at loaded handle {handle:#x} was mapped: given the handle"));
}

/// A texture view (`view`) or object of the title's, of description `desc`,
/// at `address` in the streaming arena. A resource's texture there is a
/// loaded texture, at its handle; the title's kind-3 external allocations
/// are in the arena too and hold textures of their own at their address
/// (the video planes, the composed sets, the render targets made in them),
/// which no place
/// covers. So the premise is broken by a texture in a resource's physical
/// chunk: one already placed (a streamed final range,
/// `crate::streamed::placed`), or one this thread's place is making, which
/// is known only at its end ([`placed_arena_textures`]): the texture is
/// noted for this thread until then.
pub(crate) fn arena_texture(address: u64, view: bool, desc: &[u32; 14]) {
    if crate::finals::in_class(crate::finals::Class::Streamed, address as usize) {
        in_chunk(address, view, desc);
        return;
    }
    ARENA_NOTES.with(|n| {
        let mut n = n.borrow_mut();
        if n.len() == ARENA_NOTED {
            n.pop_front();
        }
        n.push_back((address, view, *desc));
    });
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's physical chunks): the arena textures noted on this thread
/// since its last place that lie in one of them break the premise; the
/// notes go, whatever they were.
pub(crate) fn placed_arena_textures(chunks: &[(usize, usize)]) {
    let notes = ARENA_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    for (address, view, desc) in notes {
        let at = address as usize;
        if chunks.iter().any(|&(c, n)| at >= c && at - c < n) {
            in_chunk(address, view, &desc);
        }
    }
}

/// A texture of the title's in a resource's chunk ([`arena_texture`]).
/// Beside the premise's count, each kind and description is said the first
/// time it is seen, so a run names what the title makes there (the first
/// [`ARENA_SAID`] of them).
fn in_chunk(address: u64, view: bool, desc: &[u32; 14]) {
    let kind = if view { "view" } else { "object" };
    premise(ARENA, || format!("a texture {kind} at {address:#x}, in a resource's chunk, of description {desc:x?}"));
    let mut seen = ARENA_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < ARENA_SAID && seen.insert((view, *desc)) {
        tracing::debug!(
            "mip handles: a texture {kind} in a resource's chunk of a description not seen there before \
             (number {} of at most {ARENA_SAID} said): at {address:#x}, description {desc:x?}",
            seen.len()
        );
    }
}

/// How many distinct textures in a resource's chunk [`in_chunk`] says.
const ARENA_SAID: usize = 64;
static ARENA_SEEN: Mutex<BTreeSet<(bool, [u32; 14])>> = Mutex::new(BTreeSet::new());

/// The arena textures a thread notes at most until its next place ends:
/// the oldest go first (a thread that never places, a view writer, holds
/// no more).
const ARENA_NOTED: usize = 256;

thread_local! {
    /// The arena textures not in a placed chunk made on this thread since
    /// its last place ended ([`arena_texture`]): address, view, description.
    static ARENA_NOTES: std::cell::RefCell<VecDeque<(u64, bool, [u32; 14])>> =
        const { std::cell::RefCell::new(VecDeque::new()) };
}

/// The drain sent the uploads queued ahead of `handle`'s exchange
/// (`Host::mips_send`, after its list is on the graphics queue): a loaded
/// handle's levels are read on the card from here on ([`level_image`]),
/// and its upload memory goes.
pub(crate) fn sent(handle: u64) {
    with_mips(|m| {
        if let Ok(r) = record(m, handle)
            && let Some(l) = r.loaded.as_mut()
        {
            l.unsent = None;
            l.sent = true;
        }
    });
}

/// A reader's plain image of title level `level` of loaded handle
/// `handle`'s texture: tight rows (of blocks), slices in order. From its
/// upload memory while the drain has not sent its upload; else copied on
/// the card into a read-back buffer by a list of the layer's own on the
/// graphics queue, behind the upload, with a fence of its own, which this
/// thread waits for (`Host::read_now`). The texture is in its resting
/// state, which a copy reads, as no list moves a texture with no object.
/// None, with the premise said: not a live loaded handle, a texture with a
/// resource object (its state is the title's lists'), a level not held.
pub fn level_image(handle: u64, level: u32) -> Option<CpuImage> {
    let _zone = vicity_tracy::zone!("mips: a loaded level's image");
    enum Got {
        Image(CpuImage),
        Card(Arc<Hosted>, Plan),
    }
    let got = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                premise(kind, || format!("level_image({handle:#x}, {level})"));
                return None;
            }
        };
        let texinfo = r.range.texinfo;
        let Some(l) = r.loaded.as_ref() else {
            premise(OTHER_KIND, || format!("level_image({handle:#x}, {level}) of a mip handle"));
            return None;
        };
        if l.objects > 0 {
            premise(READ_OBJECT, || {
                format!("level {level} of loaded texture {texinfo:#x} (handle {handle:#x}) asked for: it has a resource object")
            });
            return None;
        }
        let Some((_, shape, hosted)) = r.shown.clone() else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it has no texture"));
            return None;
        };
        let Some(plan) = plan(&shape, &hosted, level) else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it does not hold it"));
            return None;
        };
        match &l.unsent {
            Some(u) => {
                // Each piece where the detiling put it.
                let mut at = Vec::with_capacity(plan.parts.len());
                for &(sub, _) in &plan.parts {
                    let Some(&(_, f)) = u.copies.iter().find(|c| c.0 == sub) else {
                        premise(NOT_READ, || {
                            format!("level {level} of loaded handle {handle:#x} asked for: subresource {sub} was not detiled")
                        });
                        return None;
                    };
                    at.push((sub, f));
                }
                // SAFETY: the upload memory's mapping holds each footprint
                // (the buffer is kept under the lock held here).
                let bytes = unsafe { tight(u.base, &at, plan.rows, plan.row_bytes) };
                add(IMAGES_UPLOAD, 1);
                Some(Got::Image(plan.image(bytes)))
            }
            None if l.sent => Some(Got::Card(hosted, plan)),
            None => {
                premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it had no upload memory"));
                None
            }
        }
    })?;
    let (hosted, plan) = match got {
        Got::Image(image) => return Some(image),
        Got::Card(hosted, plan) => (hosted, plan),
    };
    let began = std::time::Instant::now();
    let read = crate::host::host()
        .zip(hosted.made())
        .and_then(|(host, texture)| host.read_now(texture, &plan.parts, plan.total));
    add(WAIT_US, began.elapsed().as_micros() as u64);
    let Some(bytes) = read else {
        premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} could not be read back from the card"));
        return None;
    };
    add(IMAGES_CARD, 1);
    // SAFETY: the read-back buffer's bytes hold each footprint.
    let bytes = unsafe { tight(bytes.as_ptr(), &plan.parts, plan.rows, plan.row_bytes) };
    Some(plan.image(bytes))
}

/// The first `len` bytes of loaded handle `handle`'s memory as the title
/// placed them (fewer where the texture is smaller), for title code that
/// reads a texture's memory itself, with no layout object (`apps/vicity`
/// `mips.rs` `rows_from_memory`): the plain images ([`level_image`]) of the
/// levels that begin there, each put back by the layout the bytes came in
/// (`vicity_formats::texture::Layout::tile`). What the layout leaves
/// between levels is zero. None, with the premise said: not a live loaded
/// handle, a level's image not to be had, a layout with no address for an
/// element.
pub fn memory_start(handle: u64, len: usize) -> Option<Vec<u8>> {
    let _zone = vicity_tracy::zone!("mips: a loaded texture's memory rebuilt");
    let layout = with_mips(|m| match record(m, handle) {
        Ok(r) if r.loaded.is_some() => r.shown.as_ref().map(|(_, shape, _)| shape.layout().clone()),
        _ => None,
    });
    let Some(layout) = layout else {
        premise(NOT_READ, || format!("the memory of loaded handle {handle:#x} asked for: it has no texture"));
        return None;
    };
    let len = len.min(layout.size as usize);
    let three_d = layout.desc.dimension == vicity_formats::texture::Dimension::Tex3d;
    let slices = if three_d { 1 } else { layout.slices };
    let mut tiled = vec![0u8; layout.size as usize];
    for level in 0..layout.desc.mips.min(layout.mips.len() as u32) {
        let mut image = None;
        for slice in 0..slices {
            if place(&layout, level, slice).0 >= len as u64 {
                continue;
            }
            if image.is_none() {
                image = Some(level_image(handle, level)?);
            }
            let i = image.as_ref()?;
            let slice_bytes = i.row_bytes as usize * i.rows as usize;
            let rows = if three_d { i.bytes.get(..) } else { i.bytes.get(slice as usize * slice_bytes..) };
            let put = rows.map(|rows| layout.tile(&mut tiled, level, slice, rows, i.row_bytes as usize, slice_bytes));
            if !matches!(put, Some(Ok(()))) {
                premise(NOT_READ, || {
                    format!("the memory of loaded handle {handle:#x} asked for: level {level} of slice {slice} is not put back by its layout ({put:?})")
                });
                return None;
            }
        }
    }
    tiled.truncate(len);
    Some(tiled)
}

/// A level's subresources, one per slice, and their footprints packed in a
/// read-back buffer of `total` bytes; the rows of each depth slice of a
/// subresource and the bytes of a row with no padding; the level's size.
struct Plan {
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    total: u64,
    rows: u32,
    row_bytes: u32,
    width: u32,
    height: u32,
    depth: u32,
}

impl Plan {
    fn image(&self, bytes: Vec<u8>) -> CpuImage {
        CpuImage {
            bytes: bytes.into(),
            width: self.width,
            height: self.height,
            depth: self.depth,
            row_bytes: self.row_bytes,
            rows: self.rows,
        }
    }
}

/// The [`Plan`] of title level `level` of `hosted` (of `shape`).
fn plan(shape: &Shape, hosted: &Hosted, level: u32) -> Option<Plan> {
    let host = crate::host::host()?;
    let d = hosted.desc();
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let (base, _) = shape.levels();
    let mut parts = Vec::with_capacity(slices as usize);
    let (mut total, mut rows, mut row_bytes) = (0u64, 0u32, 0u64);
    for slice in 0..slices {
        let sub = subresource(shape.levels(), d, level, slice)?;
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0u64;
        total = total.next_multiple_of(PLACEMENT);
        // SAFETY: outputs for one subresource.
        unsafe {
            host.device.GetCopyableFootprints(d, sub, 1, total, Some(&mut f), Some(&mut rows), Some(&mut row_bytes), Some(&mut bytes));
        }
        if bytes == u64::MAX || bytes == 0 {
            return None;
        }
        total += bytes;
        parts.push((sub, f));
    }
    let host_level = level.checked_sub(base)?;
    let depth = if three_d { (u32::from(d.DepthOrArraySize) >> host_level).max(1) } else { slices };
    Some(Plan {
        parts,
        total,
        rows,
        row_bytes: u32::try_from(row_bytes).ok()?,
        width: u32::try_from((d.Width >> host_level).max(1)).ok()?,
        height: (d.Height >> host_level).max(1),
        depth,
    })
}

/// The pieces `parts` (footprints from `base`) as one plain image: per
/// piece, per depth slice, `rows` rows of `row_bytes`.
///
/// # Safety
/// `base` holds every footprint.
unsafe fn tight(base: *const u8, parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)], rows: u32, row_bytes: u32) -> Vec<u8> {
    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let mut out = Vec::with_capacity(parts.iter().map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes).sum());
    for (_, f) in parts {
        let pitch = f.Footprint.RowPitch as usize;
        for row in 0..f.Footprint.Depth as usize * rows {
            // SAFETY: the caller's.
            let from = unsafe { std::slice::from_raw_parts(base.add(f.Offset as usize + row * pitch), row_bytes) };
            out.extend_from_slice(from);
        }
    }
    out
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's chunks, title addresses and bytes): the 4 KiB pages of the
/// streaming arena that lie wholly inside the ranges of the loaded
/// textures handed out on this thread since its last place, ranges that
/// touch taken as one, sorted and apart. A range is taken only while its
/// handle lives and when it lies inside one of the chunks and the arena;
/// the thread's notes go here whatever they were.
pub(crate) fn placed_pages(chunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    const SMALL: usize = 4096;
    let notes = NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    if notes.is_empty() {
        return Vec::new();
    }
    let live: Vec<bool> = with_mips(|m| notes.iter().map(|&(h, ..)| record(m, h).is_ok_and(|r| r.loaded.is_some())).collect());
    let mut ranges = Vec::with_capacity(notes.len());
    for (&(_, at, len), live) in notes.iter().zip(live) {
        if !crate::pager::in_arena(at, len.max(1)) {
            add(OUTSIDE_ARENA, 1);
            add(OUTSIDE_BYTES, len as u64);
            continue;
        }
        if !live || !chunks.iter().any(|&(c, n)| at >= c && at + len <= c + n) {
            add(NOTES_UNUSED, 1);
            continue;
        }
        ranges.push((at, at + len));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let noted: usize = merged.iter().map(|&(a, b)| b - a).sum();
    let pages: Vec<(usize, usize)> = merged
        .into_iter()
        .filter_map(|(a, b)| {
            let (a, b) = (a.next_multiple_of(SMALL), b / SMALL * SMALL);
            (a < b).then_some((a, b))
        })
        .collect();
    let given: usize = pages.iter().map(|&(a, b)| b - a).sum();
    add(SHARED_BYTES, (noted - given) as u64);
    pages
}

/// Bytes of loaded textures' pages given up since the start ([`given_up`]),
/// in every build.
static GIVEN_UP: AtomicU64 = AtomicU64::new(0);

/// The pages [`placed_pages`] gave were given up to the system: `discarded`
/// bytes by `DiscardVirtualMemory`, `reset` by `MEM_RESET`, `refused` by
/// neither (said once).
pub(crate) fn given_up(discarded: u64, reset: u64, refused: u64) {
    GIVEN_UP.fetch_add(discarded + reset, Relaxed);
    add(DISCARDED_BYTES, discarded);
    add(RESET_BYTES, reset);
    if refused > 0 {
        premise(NOT_GIVEN, || format!("{refused:#x} bytes of loaded textures' pages the system would not take back"));
    }
}

/// [`GIVEN_UP`].
pub(crate) fn given_up_bytes() -> u64 {
    GIVEN_UP.load(Relaxed)
}

/// The premises ([`premise`]): a handle not known (not of a handle's
/// shape, or never handed out); used after its release; a view or object
/// of another description than the handle's; bytes landing past a
/// buffer, at a handle, or twice in a buffer (requests that overlap); a
/// buffer never completed; a level's place in the layout disagreeing with a read
/// or a loaded texture's bytes; a read or issue with no change open; a
/// handle of one kind used as the other; an object at a loaded handle in a
/// layout that writes; a loaded handle's object mapped; a texture view or
/// object in the streaming arena; a CPU reader's texture with an object; a
/// level not read back; pages the system would not take back; of the kept
/// textures (module comment): a mip texture with no name; a name found
/// with another description; a read of a change answered from the store; a
/// piece detiled again that differs from what filled the found texture; no
/// budget reported for the card.
const UNKNOWN: usize = 0;
const STALE: usize = 1;
const OTHER_DESC: usize = 2;
const OUTSIDE: usize = 3;
const UNLANDED: usize = 4;
const PLACE: usize = 5;
const NO_CHANGE: usize = 6;
const OTHER_KIND: usize = 7;
const LAYOUT: usize = 8;
const MAPPED: usize = 9;
const ARENA: usize = 10;
const READ_OBJECT: usize = 11;
const NOT_READ: usize = 12;
const NOT_GIVEN: usize = 13;
const KEPT_UNNAMED: usize = 14;
const KEPT_OTHER_DESC: usize = 15;
const KEPT_READ: usize = 16;
const KEPT_DIFFERENT: usize = 17;
const KEPT_NO_BUDGET: usize = 18;
const INCOMPLETE: usize = 19;
const LOADED_INCOMPLETE: usize = 20;
const REBASED: usize = 21;
const PREMISES: usize = 22;
const PREMISE_NAMES: [&str; PREMISES] = [
    "a handle not known",
    "a handle used after its release",
    "a view or an object of another description than the handle's",
    "bytes landing past a transient buffer, at a handle, or twice in a buffer",
    "a buffer never completed (a view of levels whose reads have not landed, a release with reads to land, a failed read)",
    "a level's place in the layout disagreeing with a read's or a loaded texture's bytes or size",
    "a read or an issue with no change open",
    "a handle of one kind used as the other (a mip handle's call with a loaded handle, or the reverse)",
    "a resource object at a loaded handle asked for in a layout that writes",
    "a loaded handle's resource object mapped",
    "a texture view or object in a resource's chunk of the streaming arena (must be none: loaded textures are at their handles)",
    "a CPU reader's loaded texture with a resource object (its state is the title's lists')",
    "a loaded texture's level not read back",
    "loaded textures' pages the system would not take back",
    "a mip texture with no name (no file record for its texinfo, or the texinfo before its file's table): never kept",
    "a name found in the store with another description than the change's (the name does not name one texture)",
    "a read made for a change answered from the store",
    "a piece of a found texture detiled again differs from what filled it (VICITY_KEPT_CHECK; expected 0)",
    "no budget reported for the card's memory (nothing is kept)",
    "incomplete mip changes withheld (title may need to retry reads)",
    "incomplete loaded textures withheld",
    "queued changes needing additional reads after a failed predecessor",
];
/// Since the start, in every build.
static WRONG: [AtomicU64; PREMISES] = [const { AtomicU64::new(0) }; PREMISES];

/// A premise of the design found wrong: counted, said once per kind (with
/// `what`), in every build.
fn premise(kind: usize, what: impl FnOnce() -> String) {
    if WRONG[kind].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            "mip handles: a premise is wrong: {}: {} (said once; counted in the line \"mip handles: premises\")",
            PREMISE_NAMES[kind],
            what()
        );
    }
}

// Per-frame counts (diagnostics builds).
const HANDED_WHOLE: usize = 0;
const HANDED_IN_PLACE: usize = 1;
const GROWN: usize = 2;
const SHRUNK: usize = 3;
const RELEASED: usize = 4;
const READS: usize = 5;
const READ_BYTES: usize = 6;
const DETILED_BYTES: usize = 7;
const CARD_COPIES: usize = 8;
#[cfg(feature = "diagnostics")]
const CARD_BYTES: usize = 9;
const VIEWS: usize = 10;
const VIEWS_DEVICE: usize = 11;
const EXCHANGED: usize = 12;
const SLOTS_REMADE: usize = 13;
const OBJECTS_ASKED: usize = 14;
const NO_UPLOAD: usize = 15;
const NOT_DETILED: usize = 16;
const LOADED_HANDED: usize = 17;
const LOADED_RELEASED: usize = 18;
const LOADED_BYTES: usize = 19;
const UNNAMED: usize = 20;
const OBJECTS_MADE: usize = 21;
const IMAGES_UPLOAD: usize = 22;
const IMAGES_CARD: usize = 23;
const WAIT_US: usize = 24;
const DISCARDED_BYTES: usize = 25;
const RESET_BYTES: usize = 26;
const SHARED_BYTES: usize = 27;
const OUTSIDE_ARENA: usize = 28;
const OUTSIDE_BYTES: usize = 29;
const NOTES_UNUSED: usize = 30;
const FROM_SHOWN: usize = 31;
const FROM_KEPT: usize = 32;
const NOT_FOUND: usize = 33;
const READS_SAVED: usize = 34;
const READ_BYTES_SAVED: usize = 35;
const KEPT_ENTERED: usize = 36;
const DROPPED: usize = 37;
const DROPPED_BYTES: usize = 38;
const SUPERSEDED: usize = 39;
const NOT_INDEXED: usize = 40;
const CHECK_COMPARED: usize = 41;
const CHECK_DIFFERENT: usize = 42;
const CHECK_UNCOMPARED: usize = 43;
const BUFFERS_PAGES: usize = 44;
const BUFFERS_HEAP: usize = 45;
const BUFFER_NS: usize = 46;
const PAGES_BACK_NS: usize = 47;
const RETRIES: usize = 48;
const RETRIES_GIVEN_UP: usize = 49;
const MADE_AHEAD: usize = 50;
const CANCELLED: usize = 51;
const KEPT_GIVEN_UP: usize = 52;
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))] // (`VICITY_MIP_FAULT`, diagnostics builds)
const NO_UPLOAD_FAULT: usize = 53;
/// Handles' first textures exchanged after more than one read, or with a
/// piece retried (diagnostics builds; review r5 of #83b).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
const FIRST_SPLIT: usize = 54;
const COUNTS: usize = 55;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// The drain listed `n` slots showing a handle to be made again
/// (`Host::texture_send`): counted as listed; a slot whose record names
/// another view is left to that record's making
/// (`crate::descriptor::RECORDS`' `REMADE_LEFT`).
pub(crate) fn remade(n: u64) {
    add(SLOTS_REMADE, n);
}

/// The periodic line, beside the allocator's (`crate::host`): in a
/// diagnostics build the handles' counts per frame; in every build the
/// premises found wrong since the start, when one of the counts moved since
/// the line last said them.
pub(crate) fn line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
        let mb = |i: usize| c[i] / 1e6;
        if c.iter().any(|&n| n > 0.0) {
            let (live, buffers) = with_mips(|m| (m.slots.iter().filter(|s| s.record.is_some()).count(), m.buffers.len()));
            tracing::debug!(
                "mip handles per frame: handed out {:.2} whole, {:.2} in place; level sets grown {:.2}, shrunk {:.2}; \
                 released {:.2}; reads into transient buffers {:.2}, {:.2} MB (their memory: {:.2} regions of pages of \
                 their own, {:.2} blocks of the heap's, {:.3} ms having it, {:.3} ms giving regions back); detiled \
                 {:.2} MB (reads with no upload memory {:.2}, slices not detiled {:.2}); card copies {:.1} \
                 subresources, {:.2} MB; views of handles {:.1}, through device 0x230 {:.2}; textures exchanged \
                 {:.2}, slots listed to be made again by drains {:.1}; resource objects asked for at a handle {:.2}; retries of changes \
                 {:.2}, given up {:.2}, textures made before their change was shown {:.2}, changes cancelled by a \
                 newer one {:.2}, given up over the kept bytes' cap {:.2}, upload memory refused by \
                 VICITY_MIP_FAULT {:.2}; handles' first textures after more than one read or with a piece retried \
                 {:.2}; now {live} handles, {buffers} buffers waiting for bytes",
                c[HANDED_WHOLE],
                c[HANDED_IN_PLACE],
                c[GROWN],
                c[SHRUNK],
                c[RELEASED],
                c[READS],
                mb(READ_BYTES),
                c[BUFFERS_PAGES],
                c[BUFFERS_HEAP],
                c[BUFFER_NS] / 1e6,
                c[PAGES_BACK_NS] / 1e6,
                mb(DETILED_BYTES),
                c[NO_UPLOAD],
                c[NOT_DETILED],
                c[CARD_COPIES],
                mb(CARD_BYTES),
                c[VIEWS],
                c[VIEWS_DEVICE],
                c[EXCHANGED],
                c[SLOTS_REMADE],
                c[OBJECTS_ASKED],
                c[RETRIES],
                c[RETRIES_GIVEN_UP],
                c[MADE_AHEAD],
                c[CANCELLED],
                c[KEPT_GIVEN_UP],
                c[NO_UPLOAD_FAULT],
                c[FIRST_SPLIT],
            );
            let images = c[IMAGES_CARD].max(f64::MIN_POSITIVE);
            tracing::debug!(
                "loaded handles per frame: handed out {:.2}, released {:.2} ({:.2} named by nothing when made); detiled at the place {:.2} MB; resource objects made at a handle {:.2}; level images from upload memory {:.2}, read back from the card {:.2} (waited {:.3} ms each); pages given up {:.3} MB (discarded {:.3}, reset {:.3}); texture bytes on shared pages {:.3} MB; textures outside the arena {:.2} ({:.3} MB); noted textures not taken (released, or outside the place's chunks) {:.2}",
                c[LOADED_HANDED],
                c[LOADED_RELEASED],
                c[UNNAMED],
                mb(LOADED_BYTES),
                c[OBJECTS_MADE],
                c[IMAGES_UPLOAD],
                c[IMAGES_CARD],
                c[WAIT_US] / 1e3 / images,
                mb(DISCARDED_BYTES) + mb(RESET_BYTES),
                mb(DISCARDED_BYTES),
                mb(RESET_BYTES),
                mb(SHARED_BYTES),
                c[OUTSIDE_ARENA],
                mb(OUTSIDE_BYTES),
                c[NOTES_UNUSED],
            );
        }
        let (kept, kept_bytes, stored) = with_mips(|m| (m.store.kept.len(), m.store.kept_bytes, m.store.by_name.len()));
        let found = [FROM_SHOWN, FROM_KEPT, NOT_FOUND, KEPT_ENTERED, DROPPED, CHECK_COMPARED, CHECK_UNCOMPARED];
        if kept > 0 || found.iter().any(|&i| c[i] > 0.0) {
            let card = crate::cardmem::figures().map_or("not reported".to_owned(), |f| {
                let heaps = crate::texheap::bytes().map_or(String::new(), |[heaps, taken]| {
                    format!(
                        "; the host textures' heaps: {} MB, {} MB of them free ({} MB asked free by the budget now)",
                        heaps >> 20,
                        heaps.saturating_sub(taken) >> 20,
                        (f.used + f.reserve()).saturating_sub(f.target()) >> 20
                    )
                });
                format!(
                    "{} MB in use against a target of {} MB (a budget of {} MB, the reserve {} MB){heaps}",
                    f.used >> 20,
                    f.target() >> 20,
                    f.budget >> 20,
                    f.reserve() >> 20
                )
            });
            tracing::debug!(
                "kept mip textures per frame: changes answered from a shown texture {:.2}, from a kept one {:.2}, not \
                 found {:.2}; reads not made {:.2}, {:.2} MB; textures kept {:.2}, dropped for the limit {:.2} ({:.2} \
                 MB), kept ones replaced by a new texture of their name {:.2}, new textures of a name shown elsewhere \
                 (not indexed) {:.2}; the check: pieces compared {:.1}, different {:.2} (expected 0), with nothing to \
                 compare {:.1}; now {kept} kept textures, {:.1} MB, {} shown; the card: {card}",
                c[FROM_SHOWN],
                c[FROM_KEPT],
                c[NOT_FOUND],
                c[READS_SAVED],
                mb(READ_BYTES_SAVED),
                c[KEPT_ENTERED],
                c[DROPPED],
                mb(DROPPED_BYTES),
                c[SUPERSEDED],
                c[NOT_INDEXED],
                c[CHECK_COMPARED],
                c[CHECK_DIFFERENT],
                c[CHECK_UNCOMPARED],
                kept_bytes as f64 / 1e6,
                stored - kept,
            );
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
    // Said when a count moved since the line last said them: the counts
    // only rise, so their sum tells.
    static SAID: AtomicU64 = AtomicU64::new(0);
    let wrong: [u64; PREMISES] = std::array::from_fn(|i| WRONG[i].load(Relaxed));
    let sum: u64 = wrong.iter().sum();
    if sum != SAID.swap(sum, Relaxed) {
        let other: Vec<String> = (0..PREMISES)
            .filter(|&i| wrong[i] > 0 && !matches!(i, INCOMPLETE | LOADED_INCOMPLETE | REBASED | PLACE))
            .map(|i| format!("{} {}", PREMISE_NAMES[i], wrong[i]))
            .collect();
        tracing::warn!(
            "mip handles: premises found wrong since the start (each said once): incomplete {}; loaded-incomplete {}; \
             rebased {}; misplaced reads {}{}{}",
            wrong[INCOMPLETE], wrong[LOADED_INCOMPLETE], wrong[REBASED], wrong[PLACE],
            if other.is_empty() { "" } else { "; " }, other.join("; ")
        );
    }
}

/// The most the kept side holds: `VICITY_KEPT_MIPS_MB` where set, else a twenty-fourth of the card's target,
/// between 128 and 512 MB.
fn kept_limit(target: u64, cap: Option<u64>) -> u64 {
    cap.unwrap_or((target / 24).clamp(128 << 20, 512 << 20))
}

/// `VICITY_KEPT_MIPS_MB=<n>`: [`kept_limit`] in MiB (0: no ceiling). Read once.
fn kept_cap() -> Option<u64> {
    static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        let cap = std::env::var("VICITY_KEPT_MIPS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).map(|mb| mb.min(1 << 20) << 20);
        if let Some(bytes) = cap {
            tracing::info!(mb = bytes >> 20, "kept mip levels: no more kept (VICITY_KEPT_MIPS_MB)");
        }
        cap
    })
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    enum Failure {
        #[default]
        None,
        Staging,
        Detile(u32),
        /// The host makes no texture (its memory short, or the device
        /// lost): it never will for this one.
        Make,
    }

    // No host in unit tests. Use the real console layout and detiler,
    // with an owned staging buffer and observable copies and shows.
    #[derive(Default)]
    struct Fake {
        desc: D3D12_RESOURCE_DESC,
        footprints: Vec<(u32, u32, u32)>,
        fail: Cell<Failure>,
        made: Cell<bool>,
        unmade: Cell<bool>,
        /// The retry thread could not be started: nothing is scheduled.
        no_thread: Cell<bool>,
        shows: Cell<u32>,
        publication: Cell<Option<(Option<u32>, u32)>>,
        replaced: Cell<bool>,
        copies: RefCell<Vec<(u32, u32)>>,
    }

    impl MipTexture for Fake {
        type Buffer = Vec<u8>;
        type Upload = (Arc<Self>, Vec<u8>, Vec<u32>);

        fn for_handle(shape: &Shape) -> Option<Arc<Self>> {
            let layout = shape.layout();
            let base = shape.levels().0 as usize;
            let volume = layout.desc.dimension == vicity_formats::texture::Dimension::Tex3d;
            let mut f = Fake::default();
            f.desc.Dimension = if volume { D3D12_RESOURCE_DIMENSION_TEXTURE3D } else { D3D12_RESOURCE_DIMENSION_TEXTURE2D };
            f.desc.DepthOrArraySize = if volume { layout.desc.depth } else { layout.slices } as u16;
            f.desc.MipLevels = (layout.mips.len() - base) as u16;
            f.footprints = layout.mips[base..].iter().map(|m| (m.width * layout.desc.element_bytes, m.height, m.depth)).collect();
            Some(Arc::new(f))
        }

        fn desc(&self) -> &D3D12_RESOURCE_DESC {
            &self.desc
        }

        fn unmade(&self) -> bool {
            self.unmade.get()
        }

        fn is_made(&self) -> bool {
            self.made.get()
        }

        fn bytes(&self) -> Option<u64> {
            None
        }

        fn schedule(&self, _: u64, _: u64, _: bool) -> bool {
            !self.no_thread.get()
        }

        fn footprint(&self, sub: u32) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> {
            let (row, rows, depth) = self.footprints[sub as usize % self.footprints.len()];
            let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            f.Footprint.Depth = depth;
            f.Footprint.RowPitch = row.next_multiple_of(256);
            Some((f, rows, row.into(), u64::from(f.Footprint.RowPitch * rows * depth)))
        }

        fn make_resource(&self) -> bool {
            // (Made once or never, as `Hosted::texture`.)
            if !self.made.get() && !self.unmade.get() {
                self.made.set(self.fail.get() != Failure::Make);
                self.unmade.set(!self.made.get());
            }
            self.made.get()
        }

        fn upload_memory(&self, len: u64) -> Option<(Vec<u8>, u64, *mut u8)> {
            assert!(self.made.get());
            if matches!(self.fail.get(), Failure::Staging) {
                return None;
            }
            let mut buffer = vec![0; len as usize];
            let data = buffer.as_mut_ptr();
            Some((buffer, 0, data))
        }

        fn detile_into(
            &self, layout: &vicity_formats::texture::Layout, bytes: &[u8], data: *mut u8, parts: &[crate::texture::Part],
        ) -> bool {
            !matches!(self.fail.get(), Failure::Detile(slice) if parts[0].slice == slice)
                && crate::texture::detile_into(layout, bytes, data, parts)
        }

        fn upload(self: &Arc<Self>, buffer: Vec<u8>, copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>) -> Self::Upload {
            (self.clone(), buffer, copies.into_iter().map(|c| c.0).collect())
        }

        fn exchange(
            _: u64, r: &Record<Self>, first: u32, _: Arc<Shape>, hosted: Arc<Self>, copies: Vec<(u32, u32)>,
        ) {
            // The drain must never be the one to make a shown texture.
            assert!(hosted.made.get(), "a texture shown before it was made");
            hosted.publication.set(Some((r.shown.as_ref().map(|s| s.0), first)));
            if let Some((_, _, old)) = &r.shown {
                old.replaced.set(true);
            }
            hosted.shows.set(hosted.shows.get() + 1);
            hosted.copies.replace(copies);
        }
    }

    fn range(slices: u32) -> Range {
        Range {
            kind: Kind::InPlace,
            texinfo: 1,
            class: 1,
            desc: [3, 0, 0, 0, 256, 0, 256, 4 << 16 | slices, 28, 1, 0, 0, 0, 0],
            first: 2,
            size: 1 << 24,
            cpu_read: false,
            shifted: false,
            content: Some(Content { path: 1, index: 1 }),
        }
    }

    fn read(c: &mut Change<Fake>, fail: Failure, cpu: bool) -> Option<<Fake as MipTexture>::Upload> {
        let shape = c.shape.as_ref().unwrap();
        let hosted = c.hosted.as_mut().unwrap();
        hosted.fail.set(fail);
        let bytes = vec![0x5a; shape.layout().size as usize];
        let d = detile(shape, hosted, c.new, 0, &bytes, cpu, None, DETILED_BYTES, false);
        assert!(hosted.made.get());
        c.done.extend(d.done);
        c.cpu_slices.extend(d.cpu);
        c.issued = true;
        d.upload
    }

    /// [`advance`], and the retry thread's work due (a drop's texture
    /// made before it is shown, [`waits_for_retry`]).
    fn settle(store: &mut Store<Fake>, r: &mut Record<Fake>) {
        advance(store, 1, r);
        while let Some(due) = r.changes.front().and_then(|c| c.due_us) {
            let _ = retries(store, r, due, &fresh_ok);
        }
    }

    fn initial(store: &mut Store<Fake>, slices: u32) -> Record<Fake> {
        let mut r = Record::new(range(slices));
        request_levels(store, &mut r, 2);
        let upload = read(&mut r.changes[0], Failure::None, false).unwrap();
        advance(store, 1, &mut r);
        assert_eq!(upload.0.shows.get(), 1);
        assert_eq!(r.shown.as_ref().unwrap().0, 2);
        r
    }

    #[test]
    fn coverage_requires_a_host_layout_and_in_range_level() {
        let mut store = Store::<Fake>::default();
        let mut r = Record::new(range(1));
        request_levels(&mut store, &mut r, 3);
        let c = &mut r.changes[0];
        assert!(has_upload_target(c));
        for first in [4, 5] {
            c.first = first;
            assert!(!has_upload_target(c));
        }
        c.first = 3;
        let host = c.hosted.take();
        assert!(!has_upload_target(c));
        c.hosted = host;
        c.shape = None;
        assert!(!has_upload_target(c));
    }

    #[test]
    fn successful_growth_publishes_in_request_order() {
        let mut store = Store::<Fake>::default();
        let mut r = Record::new(range(1));
        for first in [2, 1, 0] {
            request_levels(&mut store, &mut r, first);
        }
        // The last read lands first. Main copies the kept levels in
        // ascending order from the immediately preceding publication.
        let zero = read(&mut r.changes[2], Failure::None, false).unwrap();
        let one = read(&mut r.changes[1], Failure::None, false).unwrap();
        advance(&mut store, 1, &mut r);
        assert!(r.shown.is_none() && store.by_name.is_empty());
        let two = read(&mut r.changes[0], Failure::None, false).unwrap();
        advance(&mut store, 1, &mut r);
        assert_eq!(two.2, [0, 1]);
        assert_eq!(one.2, [0]);
        assert_eq!(zero.2, [0]);
        assert_eq!(two.0.publication.get(), Some((None, 2)));
        assert_eq!(one.0.publication.get(), Some((Some(2), 1)));
        assert_eq!(zero.0.publication.get(), Some((Some(1), 0)));
        assert!(two.0.copies.borrow().is_empty());
        assert_eq!(*one.0.copies.borrow(), [(0, 1), (1, 2)]);
        assert_eq!(*zero.0.copies.borrow(), [(0, 1), (1, 2), (2, 3)]);
        assert_eq!([two.0.shows.get(), one.0.shows.get(), zero.0.shows.get()], [1; 3]);
        assert!(r.changes.is_empty() && !r.retry && r.shown_whole);
        let (first, _, shown) = r.shown.unwrap();
        assert_eq!(first, 0);
        assert!(Arc::ptr_eq(&shown, &zero.0));
        let name = r.shown_name.unwrap();
        assert_eq!(name.first, 0);
        assert_eq!(store.by_name.len(), 1);
        assert_eq!(store.by_name[&name].users, 1);
        assert!(Arc::ptr_eq(&store.by_name[&name].hosted, &shown));
    }

    fn failed_growth(fail: Failure, slices: u32) {
        let mut store = Store::default();
        let mut r = initial(&mut store, slices);
        let old = r.shown.as_ref().unwrap().2.clone();
        let name = r.shown_name.unwrap();
        request_levels(&mut store, &mut r, 1);
        request_levels(&mut store, &mut r, 0);
        // Level 0 landed first, before the failure of its predecessor.
        let queued = read(&mut r.changes[1], Failure::None, false).unwrap();
        assert_eq!(r.changes[1].new, (0, 1));
        let partial = read(&mut r.changes[0], fail, false);
        let failed = r.changes[0].hosted.as_ref().unwrap();
        assert_eq!(r.changes[0].done.len(), slices as usize - 1);
        let weak = Arc::downgrade(failed);
        advance(&mut store, 1, &mut r);
        assert!(r.retry && r.changes.is_empty());
        assert_eq!(queued.0.shows.get(), 0);
        assert!(!old.replaced.get());
        assert_eq!(r.shown.as_ref().unwrap().0, 2);
        assert!(Arc::ptr_eq(&old, &r.shown.as_ref().unwrap().2));
        assert_eq!(store.by_name.len(), 1);
        assert_eq!(store.by_name[&name].users, 1);
        if let Some((h, _, _)) = &partial {
            assert_eq!(h.shows.get(), 0);
            assert!(weak.upgrade().is_some(), "queued upload owns the incomplete texture");
        }
        drop(partial);
        assert!(weak.upgrade().is_none());

        request_levels(&mut store, &mut r, 0);
        assert_eq!(r.changes[0].new, (0, 2));
        let retry = read(&mut r.changes[0], Failure::None, false).unwrap();
        assert_eq!(retry.2.len(), 2 * slices as usize);
        advance(&mut store, 1, &mut r);
        assert!(!r.retry && old.replaced.get());
        assert_eq!(retry.0.shows.get(), 1);
        assert_eq!(r.shown.as_ref().unwrap().0, 0);
        assert_eq!(r.shown_name.unwrap().first, 0);
        let expected: Vec<_> = (0..2).flat_map(|l| (0..slices).map(move |s| (2 * s + l, 4 * s + l + 2))).collect();
        assert_eq!(*retry.0.copies.borrow(), expected);
    }

    #[test]
    fn staging_failure_with_queued_growth() {
        failed_growth(Failure::Staging, 1);
    }

    #[test]
    fn detile_failure_with_queued_growth() {
        failed_growth(Failure::Detile(0), 1);
    }

    #[test]
    fn missing_cube_face_with_queued_growth() {
        failed_growth(Failure::Detile(4), 6);
    }

    #[test]
    fn rebase_before_queued_read_lands() {
        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        request_levels(&mut store, &mut r, 1);
        request_levels(&mut store, &mut r, 0);
        assert!(read(&mut r.changes[0], Failure::Staging, false).is_none());
        advance(&mut store, 1, &mut r);
        assert_eq!(r.changes[0].new, (0, 2));
        let retry = read(&mut r.changes[0], Failure::None, false).unwrap();
        advance(&mut store, 1, &mut r);
        assert_eq!(retry.2, [0, 1]);
        assert_eq!(retry.0.shows.get(), 1);
    }

    #[test]
    fn shrink_requires_every_kept_mapping() {
        let mut store = Store::default();
        let mut r = initial(&mut store, 6);
        let old = r.shown.as_ref().unwrap().2.clone();
        request_levels(&mut store, &mut r, 3);
        let c = &mut r.changes[0];
        Arc::get_mut(c.hosted.as_mut().unwrap()).unwrap().desc.DepthOrArraySize = 5;
        c.issued = true;
        settle(&mut store, &mut r);
        assert!(r.retry && !old.replaced.get());
        assert_eq!(store.by_name.len(), 1);
        request_levels(&mut store, &mut r, 3);
        r.changes[0].issued = true;
        settle(&mut store, &mut r);
        let (first, _, new) = r.shown.unwrap();
        assert_eq!(first, 3);
        assert_eq!(*new.copies.borrow(), [(1, 0), (3, 1), (5, 2), (7, 3), (9, 4), (11, 5)]);
    }

    #[test]
    fn failed_first_load_keeps_cpu_slices_private() {
        let mut store = Store::<Fake>::default();
        let mut r = Record::new(Range { first: 0, cpu_read: true, ..range(6) });
        request_levels(&mut store, &mut r, 0);
        let partial = read(&mut r.changes[0], Failure::Detile(5), true).unwrap();
        assert_eq!(r.changes[0].cpu_slices.len(), 5);
        advance(&mut store, 1, &mut r);
        assert_eq!(partial.0.shows.get(), 0);
        assert!(r.shown.is_none() && r.cpu_image.is_none());
        request_levels(&mut store, &mut r, 0);
        assert_eq!(r.changes[0].new, (0, 4));
        let full = read(&mut r.changes[0], Failure::None, true).unwrap();
        advance(&mut store, 1, &mut r);
        assert_eq!(full.0.shows.get(), 1);
        let image = r.cpu_image.as_ref().unwrap().bytes.clone();
        assert_eq!(image.len(), 256 * 256 * 4 * 6);
        request_levels(&mut store, &mut r, 2);
        r.changes[0].issued = true;
        settle(&mut store, &mut r);
        request_levels(&mut store, &mut r, 0);
        let _partial = read(&mut r.changes[0], Failure::Detile(4), true).unwrap();
        advance(&mut store, 1, &mut r);
        assert!(Arc::ptr_eq(&image, &r.cpu_image.unwrap().bytes));
        assert_eq!(r.shown.unwrap().0, 2);
    }

    // Keep the slot reuse test's release and next hand-out together.
    static LIVE_HANDLES: Mutex<()> = Mutex::new(());

    #[test]
    fn failed_part_of_a_read_stays_failed_through_landed() {
        let _guard = LIVE_HANDLES.lock().unwrap();
        let range = range(1);
        let shape = crate::texevents::handle_shape(&range.desc, range.first).unwrap();
        let len = shape.layout().bytes_from(range.first) as usize;
        let half = len / 2;
        let handle = hand_out(&range);
        let at = read_into_as(handle, 0, len as u64, true) as usize;
        let (first, last) = (destination(at, half), destination(at + half, len - half));
        issued(handle);
        landed(first, false);
        with_mips(|m| {
            assert!(m.buffers[&at].failed);
            assert_eq!(record(m, handle).unwrap().changes[0].open, 1);
        });
        let failed = WRONG[UNLANDED].load(Relaxed);
        landed(last, true);
        assert!(WRONG[UNLANDED].load(Relaxed) > failed);
        assert!(!reads_pending(handle));
        with_mips(|m| {
            assert!(!m.buffers.contains_key(&at));
            let r = record(m, handle).unwrap();
            // Hosted::for_handle also returns None without a device.
            assert!(r.changes.is_empty() && r.retry && r.shown.is_none());
            assert!(r.shown_name.is_none() && r.cpu_image.is_none());
        });
        release(handle);
    }

    #[test]
    fn released_generation_cannot_complete_a_reused_slot() {
        let _guard = LIVE_HANDLES.lock().unwrap();
        let pending = || {
            let handle = hand_out(&range(1));
            let ptr = read_into_as(handle, 0, 4096, true);
            let dest = destination(ptr as usize, 4096);
            issued(handle);
            (handle, dest)
        };
        let (old, late) = pending();
        release(old);
        let (fresh, current) = pending();
        assert_eq!(parts(old).unwrap().0, parts(fresh).unwrap().0);
        landed(late, true);
        with_mips(|m| {
            assert!(matches!(record_in(&mut m.slots, old), Err(STALE)));
            let r = record(m, fresh).unwrap();
            assert!(r.shown.is_none());
            assert_eq!(r.changes[0].open, 1);
        });
        landed(current, false);
        release(fresh);
    }

    #[test]
    fn whole_store_hit_recovers_without_reads_or_copies() {
        let mut store = Store::default();
        let source = initial(&mut store, 1);
        let name = source.shown_name.unwrap();
        let mut r = Record::new(range(1));
        request_levels(&mut store, &mut r, 1);
        assert!(read(&mut r.changes[0], Failure::Staging, false).is_none());
        request_levels(&mut store, &mut r, 2);
        assert!(r.changes[1].found);
        r.changes[1].issued = true;
        advance(&mut store, 2, &mut r);
        let h = &source.shown.unwrap().2;
        assert!(Arc::ptr_eq(h, &r.shown.as_ref().unwrap().2));
        assert!(!r.retry && h.copies.borrow().is_empty());
        assert_eq!(store.by_name[&name].users, 2);
        request_levels(&mut store, &mut r, 2);
        r.changes[0].issued = true;
        advance(&mut store, 2, &mut r);
        assert_eq!(store.by_name[&name].users, 2);
        assert_eq!(h.shows.get(), 2);
    }

    #[test]
    fn packed_tail_requires_the_whole_block_for_all_its_levels() {
        let mut range = range(1);
        range.desc[7] = 9 << 16 | 1;
        let mut r = Record::new(range);
        let mut store = Store::<Fake>::default();
        for short in [true, false] {
            request_levels(&mut store, &mut r, 4);
            let c = &mut r.changes[0];
            let shape = c.shape.as_ref().unwrap();
            let layout = shape.layout();
            assert_eq!(layout.first_tail_mip, 4);
            let bytes = vec![0x5a; layout.alignment as usize - usize::from(short)];
            let h = c.hosted.as_ref().unwrap();
            let d = detile(shape, h, c.new, 0, &bytes, false, None, DETILED_BYTES, false);
            if short {
                assert!(d.misplaced && d.done.is_empty() && d.upload.is_none());
            } else {
                assert!(!d.misplaced);
                assert_eq!(d.done, [(4, 0), (5, 0), (6, 0), (7, 0), (8, 0)]);
                assert_eq!(d.upload.as_ref().unwrap().2, [0, 1, 2, 3, 4]);
            }
            c.done.extend(d.done);
            c.issued = true;
            advance(&mut store, 1, &mut r);
            assert_eq!(r.shown.as_ref().map(|s| s.0), (!short).then_some(4));
            assert_eq!(store.by_name.is_empty(), short);
        }
    }

    fn shifted_bc_range() -> Range {
        let mut range = range(6);
        range.desc[4] = 264;
        range.desc[6] = 264;
        range.desc[8] = 71; // BC1, 66 texels at the held level.
        range.shifted = true;
        range.kind = Kind::Whole;
        range
    }

    #[test]
    fn shifted_bc_missing_face_is_not_published() {
        let mut r = Record::new(shifted_bc_range());
        let mut store = Store::<Fake>::default();
        request_levels(&mut store, &mut r, 2);
        let c = &mut r.changes[0];
        let shape = c.shape.as_ref().unwrap();
        let image = (shifted_layout(&r.key, 2).unwrap(), 2);
        let bytes = vec![0; image.0.size as usize];
        let h = c.hosted.as_mut().unwrap();
        h.fail.set(Failure::Detile(4));
        let d = detile(shape, h, c.new, 0, &bytes, false, Some(&image), DETILED_BYTES, false);
        let upload = d.upload.unwrap();
        assert_eq!(upload.2.len(), 10);
        assert_eq!(d.done, [0, 1, 2, 3, 5].map(|s| [(2, s), (3, s)]).concat());
        c.done.extend(d.done);
        c.issued = true;
        advance(&mut store, 1, &mut r);
        assert_eq!(upload.0.shows.get(), 0);
        assert!(r.retry && r.shown.is_none() && store.by_name.is_empty());
    }

    #[test]
    fn shifted_bc_excludes_unaligned_padding() {
        let mut r = Record::new(shifted_bc_range());
        let mut store = Store::<Fake>::default();
        request_levels(&mut store, &mut r, 2);
        let c = &mut r.changes[0];
        let shape = c.shape.as_ref().unwrap();
        // The adapter may support unaligned BC tops. Check both mappings
        // independently of its answer, including the hidden physical mips.
        for base in [0, 2] {
            let desc = crate::resource::placed_desc_from(&r.key, base, 4);
            let host = crate::resource::placed_host_desc(&desc).unwrap();
            assert_eq!(subresource((base, 2), &host, 1, 0), None);
            assert_eq!(subresource((base, 2), &host, 2, 0), Some(2 - base));
            assert_eq!(subresource((base, 2), &host, 3, 5), Some(6 * (4 - base) - 1));
        }
        let image = (shifted_layout(&r.key, 2).unwrap(), 2);
        let bytes = vec![0; image.0.size as usize];
        let h = c.hosted.as_ref().unwrap();
        let d = detile(shape, h, c.new, 0, &bytes, false, Some(&image), DETILED_BYTES, false);
        let subs = d.upload.unwrap().2;
        match shape.levels() {
            (0, 2) => assert_eq!(subs, [2, 3, 6, 7, 10, 11, 14, 15, 18, 19, 22, 23]),
            (2, 2) => assert_eq!(subs, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
            levels => panic!("unexpected BC levels {levels:?}"),
        }
        c.done.extend(d.done);
        c.issued = true;
        advance(&mut store, 1, &mut r);
        assert_eq!(r.shown.unwrap().0, 2);
    }

    #[test]
    fn loaded_upload_requires_all_faces() {
        let shape = crate::texevents::handle_shape(&range(6).desc, 0).unwrap();
        let bytes = vec![0; shape.layout().size as usize];
        for failure in [Failure::Staging, Failure::Detile(3)] {
            let h = Fake::for_handle(&shape).unwrap();
            h.fail.set(failure);
            assert!(loaded_upload(&shape, &h, &bytes).is_none());
            assert!(h.made.get());
        }
        let h = Fake::for_handle(&shape).unwrap();
        let (upload, _) = loaded_upload(&shape, &h, &bytes).unwrap();
        assert_eq!(upload.2.len(), 24);
    }

    #[test]
    fn volume_has_one_piece_per_level() {
        let mut range = range(8);
        range.desc[0] = 4;
        range.desc[4] = 32;
        range.desc[6] = 32;
        range.desc[11] = 1; // Linear, eight depth slices but only four subresources.
        let shape = crate::texevents::handle_shape(&range.desc, 0).unwrap();
        assert_eq!(shape.layout().slices, 8);
        let h = Fake::for_handle(&shape).unwrap();
        let bytes = vec![0; shape.layout().size as usize];
        let (upload, _) = loaded_upload(&shape, &h, &bytes).unwrap();
        assert_eq!(upload.2, [0, 1, 2, 3]);
    }

    // --- Retries (#83b) ---------------------------------------------------

    type Upload = <Fake as MipTexture>::Upload;

    /// The reads of levels `[from, to)` of a one-slice texture as the
    /// title's in-place growth makes them: one buffer per place (a packed
    /// tail's levels share one), `(offset, len)` in the range's image.
    fn level_reads(shape: &Shape, from: u32, to: u32) -> Vec<(u64, u64)> {
        let layout = shape.layout();
        let mut reads: Vec<(u64, u64)> = Vec::new();
        for level in from..to {
            let (a, b) = place(layout, level, 0);
            if !reads.iter().any(|&(o, l)| o == a && l == b - a) {
                reads.push((a, b - a));
            }
        }
        reads
    }

    /// `landed` for one read of `c` into a buffer of its own at `offset`,
    /// its texture failing as `fail`: its pieces uploaded, and its bytes
    /// kept where a piece missed its upload for a cause that may pass.
    fn land(c: &mut Change<Fake>, offset: u64, len: u64, fail: Failure) -> (Option<Upload>, std::sync::Weak<Memory>) {
        let shape = c.shape.clone().unwrap();
        let hosted = c.hosted.clone().unwrap();
        hosted.fail.set(fail);
        let memory = Memory::heap(len as usize);
        // SAFETY: a heap block of `len` zeroed bytes, all "landed".
        let bytes = unsafe { memory.bytes() };
        let d = detile(&shape, &hosted, c.new, offset, bytes, false, None, DETILED_BYTES, false);
        assert!(!d.misplaced);
        c.done.extend(d.done);
        if d.retry {
            c.retained.push(Retained::new(memory.clone(), offset));
        }
        (d.upload, Arc::downgrade(&memory))
    }

    /// Lands every read of `c` (levels `c.new`), the `failing`-th with
    /// `fail`, and issues it: the uploads queued.
    fn land_all(c: &mut Change<Fake>, failing: usize, fail: Failure) -> (Vec<Upload>, Vec<std::sync::Weak<Memory>>) {
        let shape = c.shape.clone().unwrap();
        let (mut uploads, mut kept) = (Vec::new(), Vec::new());
        for (i, (offset, len)) in level_reads(&shape, c.new.0, c.new.1).into_iter().enumerate() {
            let (upload, memory) = land(c, offset, len, if i == failing { fail } else { Failure::None });
            uploads.extend(upload);
            kept.push(memory);
        }
        c.issued = true;
        (uploads, kept)
    }

    /// The retry thread's work, done here: every retry or making due by
    /// `now_us` (the retries one after another, each at its time), with
    /// `fresh` for a texture the host could not make. The uploads queued.
    fn retries(store: &mut Store<Fake>, r: &mut Record<Fake>, now_us: u64, fresh: &dyn Fn(&Shape) -> Option<Arc<Fake>>) -> Vec<Upload> {
        let mut uploads = Vec::new();
        while let Ok(job) = take_retry(r, now_us, fresh, None) {
            let got = run_retry(&job);
            apply_retry(store, 1, r, &job, got, |u| uploads.push(u));
        }
        uploads
    }

    fn fresh_ok(shape: &Shape) -> Option<Arc<Fake>> {
        Fake::for_handle(shape)
    }

    fn fresh_lost(shape: &Shape) -> Option<Arc<Fake>> {
        let f = Fake::for_handle(shape)?;
        f.fail.set(Failure::Make);
        Some(f)
    }

    /// The subresources of uploads, each once (a piece uploaded twice is
    /// a failure of the test).
    fn uploaded<'a>(uploads: impl IntoIterator<Item = &'a Upload>, into: &Arc<Fake>) -> BTreeSet<u32> {
        let mut all = BTreeSet::new();
        for (_, _, subs) in uploads.into_iter().filter(|u| Arc::ptr_eq(&u.0, into)) {
            for &s in subs {
                assert!(all.insert(s), "subresource {s} uploaded twice");
            }
        }
        all
    }

    const FAILURES: [Failure; 3] = [Failure::Staging, Failure::Detile(0), Failure::Make];

    /// Shown [2, 4); a growth to level 0 whose read of one level fails
    /// (each read, each cause): nothing is shown and the old texture stays
    /// while the change waits for its retry; the retry uploads only what
    /// was missing and the change is shown then, once, with all levels.
    #[test]
    fn a_failed_level_is_retried_then_shown_whole() {
        let shape = crate::texevents::handle_shape(&range(1).desc, 0).unwrap();
        let reads = level_reads(&shape, 0, 2).len();
        assert_eq!(reads, 2, "levels 0 and 1 are read apart");
        for fail in FAILURES {
            // (A texture the host refuses is refused to every read after.)
            let failings = if fail == Failure::Make { 1 } else { reads };
            for failing in 0..failings {
                let mut store = Store::default();
                let mut r = initial(&mut store, 1);
                let old = r.shown.as_ref().unwrap().2.clone();
                request_levels(&mut store, &mut r, 0);
                let first_texture = r.changes[0].hosted.clone().unwrap();
                let (landed_uploads, kept) = land_all(&mut r.changes[0], failing, fail);
                advance(&mut store, 1, &mut r);
                // Waiting: the old texture in use, nothing shown or indexed.
                assert_eq!(r.changes.len(), 1, "{fail:?} {failing}");
                assert!(r.changes[0].due_us.is_some() && !r.changes[0].retained.is_empty());
                assert_eq!(first_texture.shows.get(), 0);
                assert!(!old.replaced.get() && !r.retry);
                assert_eq!(r.shown.as_ref().unwrap().0, 2);
                assert!(Arc::ptr_eq(&old, &r.shown.as_ref().unwrap().2));
                // Not due yet: nothing runs.
                assert!(matches!(take_retry(&mut r, 0, fresh_ok, None), Err(Some(_))));
                // The cause passes.
                first_texture.fail.set(Failure::None);
                let retried = retries(&mut store, &mut r, u64::MAX, &fresh_ok);
                assert!(r.changes.is_empty() && !r.retry, "{fail:?} {failing}");
                let (first, _, shown) = r.shown.clone().unwrap();
                assert_eq!(first, 0);
                assert!(old.replaced.get());
                assert_eq!(shown.shows.get(), 1);
                assert_eq!(shown.publication.get(), Some((Some(2), 0)));
                assert_eq!(*shown.copies.borrow(), [(0, 2), (1, 3)]);
                let all = uploaded(landed_uploads.iter().chain(&retried), &shown);
                assert_eq!(all, BTreeSet::from([0, 1]), "{fail:?} {failing}");
                if fail == Failure::Make {
                    // A new texture: the one the host refused never shows.
                    assert!(!Arc::ptr_eq(&shown, &first_texture) && first_texture.unmade.get());
                } else {
                    assert!(Arc::ptr_eq(&shown, &first_texture));
                    assert_eq!(uploaded(&retried, &shown).len(), 1, "only the missing level is uploaded again");
                }
                // The kept bytes go once the change is done.
                assert!(kept.iter().all(|m| m.upgrade().is_none()));
            }
        }
    }

    /// The same failures, never passing: [`RETRY_TRIES`] retries, each
    /// due later than the last, then the change is given up as before
    /// (83a): the old texture stays shown, nothing half written is shown,
    /// and the kept bytes go.
    #[test]
    fn retries_are_bounded_and_keep_the_shown_texture() {
        for fail in FAILURES {
            let mut store = Store::default();
            let mut r = initial(&mut store, 1);
            let old = r.shown.as_ref().unwrap().2.clone();
            let name = r.shown_name.unwrap();
            request_levels(&mut store, &mut r, 0);
            let first_texture = r.changes[0].hosted.clone().unwrap();
            let (_, kept) = land_all(&mut r.changes[0], if fail == Failure::Make { 0 } else { 1 }, fail);
            advance(&mut store, 1, &mut r);
            let fresh = if fail == Failure::Make { fresh_lost } else { fresh_ok };
            let mut last_due = 0;
            let mut waits = Vec::new();
            for tries in 1..=RETRY_TRIES {
                let due = r.changes[0].due_us.unwrap();
                assert!(due > last_due);
                waits.push(due);
                last_due = due;
                let _ = retries(&mut store, &mut r, due, &fresh);
                assert_eq!(r.shown.as_ref().unwrap().0, 2, "{fail:?} try {tries}");
                if tries < RETRY_TRIES {
                    assert_eq!(r.changes[0].tries, tries);
                }
            }
            assert!(r.changes.is_empty() && r.retry, "{fail:?}: given up after {RETRY_TRIES} tries");
            assert!(!old.replaced.get() && first_texture.shows.get() == 0);
            assert!(Arc::ptr_eq(&old, &r.shown.as_ref().unwrap().2));
            assert_eq!(store.by_name.len(), 1);
            assert_eq!(store.by_name[&name].users, 1);
            assert!(kept.iter().all(|m| m.upgrade().is_none()));
            // The title's next growth can still bring it (83a's retry).
            request_levels(&mut store, &mut r, 0);
            assert_eq!(r.changes[0].new, (0, 2));
        }
    }

    /// The issue's case: level 1 fails, level 0 is queued behind it with its
    /// read landed. Level 0 is not shown on its own while level 1 retries;
    /// a retry that succeeds shows 1 then 0, in order. Given up, level 0
    /// cannot assume level 1 and is not shown either.
    #[test]
    fn a_queued_growth_waits_for_its_predecessors_retry() {
        for passes in [true, false] {
            let mut store = Store::default();
            let mut r = initial(&mut store, 1);
            let old = r.shown.as_ref().unwrap().2.clone();
            request_levels(&mut store, &mut r, 1);
            request_levels(&mut store, &mut r, 0);
            assert_eq!(r.changes[1].new, (0, 1));
            let one = r.changes[0].hosted.clone().unwrap();
            let zero = r.changes[1].hosted.clone().unwrap();
            // Level 0 lands first and whole.
            let (zero_uploads, _) = land_all(&mut r.changes[1], usize::MAX, Failure::None);
            advance(&mut store, 1, &mut r);
            let (_, _) = land_all(&mut r.changes[0], 0, Failure::Staging);
            advance(&mut store, 1, &mut r);
            assert_eq!(r.changes.len(), 2);
            assert_eq!([one.shows.get(), zero.shows.get()], [0, 0]);
            assert!(!old.replaced.get());
            if passes {
                one.fail.set(Failure::None);
            }
            let fresh = fresh_ok;
            while let Some(due) = r.changes.front().and_then(|c| c.due_us) {
                let _ = retries(&mut store, &mut r, due, &fresh);
            }
            if passes {
                assert_eq!(one.publication.get(), Some((Some(2), 1)));
                assert_eq!(zero.publication.get(), Some((Some(1), 0)));
                assert_eq!(r.shown.as_ref().unwrap().0, 0);
                assert_eq!(uploaded(&zero_uploads, &zero), BTreeSet::from([0]));
                assert_eq!(*zero.copies.borrow(), [(0, 1), (1, 2), (2, 3)]);
            } else {
                assert_eq!([one.shows.get(), zero.shows.get()], [0, 0]);
                assert!(r.retry && r.changes.is_empty() && !old.replaced.get());
                assert_eq!(r.shown.as_ref().unwrap().0, 2);
            }
        }
    }

    /// A first load whose read of one level fails stays unavailable (no
    /// texture shown) until its retry brings every level.
    #[test]
    fn a_first_load_is_shown_only_whole() {
        let shape = crate::texevents::handle_shape(&range(1).desc, 0).unwrap();
        let reads = level_reads(&shape, 0, 4).len();
        for passes in [true, false] {
            for failing in 0..reads {
                let mut store = Store::<Fake>::default();
                let mut r = Record::new(Range { first: 0, ..range(1) });
                request_levels(&mut store, &mut r, 0);
                let texture = r.changes[0].hosted.clone().unwrap();
                let (landed_uploads, _) = land_all(&mut r.changes[0], failing, Failure::Staging);
                advance(&mut store, 1, &mut r);
                assert!(r.shown.is_none() && texture.shows.get() == 0, "{failing}");
                texture.fail.set(if passes { Failure::None } else { Failure::Staging });
                let mut retried = Vec::new();
                while let Some(due) = r.changes.front().and_then(|c| c.due_us) {
                    retried.extend(retries(&mut store, &mut r, due, &fresh_ok));
                }
                if passes {
                    assert_eq!(texture.publication.get(), Some((None, 0)));
                    let all = uploaded(landed_uploads.iter().chain(&retried), &texture);
                    assert_eq!(all, BTreeSet::from([0, 1, 2, 3]), "{failing}");
                    assert_eq!(r.shown.as_ref().unwrap().0, 0);
                } else {
                    assert!(r.shown.is_none() && texture.shows.get() == 0 && r.retry);
                    assert!(store.by_name.is_empty());
                }
            }
        }
    }

    /// The device lost during a growth's uploads: one level's upload went
    /// out, then the upload memory and every new texture are refused.
    /// The retries end, and the half-written texture is never shown.
    #[test]
    fn device_loss_during_upload_never_shows_the_half_written_texture() {
        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        let old = r.shown.as_ref().unwrap().2.clone();
        request_levels(&mut store, &mut r, 0);
        let texture = r.changes[0].hosted.clone().unwrap();
        // Level 0's read uploads; level 1's finds the device gone.
        let (uploads, _) = land_all(&mut r.changes[0], 1, Failure::Staging);
        assert_eq!(uploaded(&uploads, &texture), BTreeSet::from([0]));
        advance(&mut store, 1, &mut r);
        let asked = Cell::new(0);
        let lost = |shape: &Shape| {
            asked.set(asked.get() + 1);
            fresh_lost(shape)
        };
        let mut tries = 0;
        while let Some(due) = r.changes.front().and_then(|c| c.due_us) {
            tries += 1;
            assert!(retries(&mut store, &mut r, due, &lost).is_empty());
            assert!(tries <= RETRY_TRIES);
        }
        assert_eq!(tries, RETRY_TRIES);
        // (Its texture was made: no new one is asked for.)
        assert_eq!(asked.get(), 0);
        assert_eq!(texture.shows.get(), 0);
        assert!(r.retry && r.changes.is_empty() && !old.replaced.get());
        assert!(Arc::ptr_eq(&old, &r.shown.as_ref().unwrap().2));

        // Lost before the texture is made: every new one is refused too.
        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        request_levels(&mut store, &mut r, 1);
        let _ = land_all(&mut r.changes[0], 0, Failure::Make);
        advance(&mut store, 1, &mut r);
        while let Some(due) = r.changes.front().and_then(|c| c.due_us) {
            let _ = retries(&mut store, &mut r, due, &lost);
        }
        assert_eq!(asked.get(), RETRY_TRIES);
        assert!(r.retry && r.changes.is_empty());
        assert_eq!(r.shown.as_ref().unwrap().0, 2);
    }

    /// A drop brings no level and uploads nothing: its texture is made
    /// before it is shown (the drain never makes a shown texture: the
    /// fake's exchange checks it), at once, with no try spent; a host
    /// that cannot make it keeps the old texture, then a new one is made.
    #[test]
    fn a_drop_is_made_before_it_is_shown() {
        for refused in [false, true] {
            let mut store = Store::default();
            let mut r = initial(&mut store, 1);
            let old = r.shown.as_ref().unwrap().2.clone();
            request_levels(&mut store, &mut r, 3);
            let texture = r.changes[0].hosted.clone().unwrap();
            if refused {
                texture.fail.set(Failure::Make);
            }
            r.changes[0].issued = true;
            advance(&mut store, 1, &mut r);
            assert!(!texture.made.get() && texture.shows.get() == 0 && !old.replaced.get());
            let due = r.changes[0].due_us.unwrap();
            let _ = retries(&mut store, &mut r, due, &fresh_ok);
            if refused {
                assert!(texture.unmade.get() && !old.replaced.get());
                assert_eq!(r.changes[0].tries, 0, "the making is no retry");
                let due = r.changes[0].due_us.unwrap();
                let _ = retries(&mut store, &mut r, due, &fresh_ok);
                assert_eq!(texture.shows.get(), 0);
            }
            assert!(r.changes.is_empty() && !r.retry);
            let (first, _, shown) = r.shown.clone().unwrap();
            assert_eq!(first, 3);
            assert_eq!(Arc::ptr_eq(&shown, &texture), !refused);
            assert!(shown.made.get() && old.replaced.get());
            assert_eq!(*shown.copies.borrow(), [(1, 0)]);
        }
    }

    /// Review r1, finding 4: a newer request cancels older work still
    /// waiting. Shown 2; a growth to 1 waits for its retry; the title then
    /// drops to 3. The drop does not wait behind the growth's retries, and
    /// the obsolete growth is never shown, even where its retry would pass.
    #[test]
    fn a_newer_drop_cancels_a_growth_waiting_for_its_retry() {
        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        request_levels(&mut store, &mut r, 1);
        let growth = r.changes[0].hosted.clone().unwrap();
        let _ = land_all(&mut r.changes[0], 0, Failure::Staging);
        advance(&mut store, 1, &mut r);
        assert!(r.changes[0].due_us.is_some());
        request_levels(&mut store, &mut r, 3);
        let drop = r.changes[1].hosted.clone().unwrap();
        r.changes[1].issued = true;
        advance(&mut store, 1, &mut r);
        growth.fail.set(Failure::None);
        settle(&mut store, &mut r);
        assert_eq!(growth.shows.get(), 0, "an obsolete growth was shown");
        assert!(r.changes.is_empty() && !r.retry);
        let (first, _, shown) = r.shown.clone().unwrap();
        assert_eq!(first, 3);
        assert!(Arc::ptr_eq(&shown, &drop));
    }

    /// Finding 4: a growth whose pieces all reached their uploads is shown
    /// where it completes, also behind an older drop whose texture is
    /// still to be made (no wait for the retry thread).
    #[test]
    fn a_ready_growth_does_not_wait_behind_a_drop_being_made() {
        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        request_levels(&mut store, &mut r, 3);
        r.changes[0].issued = true;
        advance(&mut store, 1, &mut r);
        assert!(r.changes[0].due_us.is_some(), "the drop waits for its texture");
        request_levels(&mut store, &mut r, 1);
        let growth = r.changes[1].hosted.clone().unwrap();
        let _ = land_all(&mut r.changes[1], usize::MAX, Failure::None);
        advance(&mut store, 1, &mut r);
        assert_eq!(r.shown.as_ref().unwrap().0, 1, "the uploaded growth is shown at once");
        assert_eq!(growth.shows.get(), 1);
        assert!(r.changes.is_empty());
    }

    /// Finding 5, and review r2 N4: with no thread for its lane, a drop is
    /// given up as 83a gives up a change it cannot show (the shown texture
    /// stays), and its texture is never made where it completes, under the
    /// handles' lock; one the host refuses too. Never a texture the drain
    /// would make and its copies miss.
    #[test]
    fn with_no_making_thread_a_drop_is_given_up_not_made_under_the_lock() {
        for refused in [false, true] {
            let mut store = Store::default();
            let mut r = initial(&mut store, 1);
            let old = r.shown.as_ref().unwrap().2.clone();
            request_levels(&mut store, &mut r, 3);
            let texture = r.changes[0].hosted.clone().unwrap();
            texture.no_thread.set(true);
            if refused {
                texture.fail.set(Failure::Make);
            }
            r.changes[0].issued = true;
            advance(&mut store, 1, &mut r);
            assert!(r.changes.is_empty());
            assert!(r.retry && !old.replaced.get() && texture.shows.get() == 0, "refused {refused}");
            assert_eq!(r.shown.as_ref().unwrap().0, 2);
            assert!(!texture.made.get() && !texture.unmade.get(), "a texture made under the handles' lock");
        }
    }

    /// Finding 3: the bytes kept for retries are capped. Over the cap the
    /// change that kept bytes first is given up as a change with pieces
    /// missing was before #83b (its bytes let go, the shown texture
    /// stays); the other keeps waiting and is shown whole by its retry.
    #[test]
    fn kept_bytes_over_the_cap_give_up_the_oldest_change() {
        let (mut store_a, mut store_b) = (Store::default(), Store::default());
        let mut a = initial(&mut store_a, 1);
        let mut b = initial(&mut store_b, 1);
        let old_a = a.shown.as_ref().unwrap().2.clone();
        let mut kept = Vec::new();
        for (store, r) in [(&mut store_a, &mut a), (&mut store_b, &mut b)] {
            request_levels(store, r, 0);
            let (_, memory) = land_all(&mut r.changes[0], 0, Failure::Staging);
            advance(store, 1, r);
            assert!(r.changes[0].due_us.is_some() && !r.changes[0].retained.is_empty());
            kept.push((r.changes[0].retained.iter().map(Retained::len).sum::<u64>(), memory));
        }
        let (kept_a, kept_b) = (kept[0].0, kept[1].0);
        assert_eq!(cap_retained(&mut store_a, vec![(1, &mut a), (2, &mut b)], kept_a + kept_b), 0, "at the cap: kept");
        assert_eq!(cap_retained(&mut store_a, vec![(1, &mut a), (2, &mut b)], kept_a + kept_b - 1), 1);
        // The older: given up, its bytes let go, the shown texture in use.
        assert!(a.changes.is_empty() && a.retry);
        assert_eq!(a.shown.as_ref().unwrap().0, 2);
        assert!(Arc::ptr_eq(&old_a, &a.shown.as_ref().unwrap().2) && !old_a.replaced.get());
        assert!(kept[0].1.iter().all(|m| m.upgrade().is_none()), "the given-up change's bytes are let go");
        // The newer: still waiting, shown whole once its retry passes.
        assert!(b.changes[0].due_us.is_some() && !b.changes[0].retained.is_empty());
        b.changes[0].hosted.as_ref().unwrap().fail.set(Failure::None);
        settle(&mut store_b, &mut b);
        assert!(b.changes.is_empty() && !b.retry);
        assert_eq!(b.shown.as_ref().unwrap().0, 0);
    }

    /// Review r2 N3: the cap counts the bytes kept again after each change
    /// given up. Giving up the oldest change lets the handle's next change
    /// fail too (no thread for its retry), and its bytes go with it: the
    /// bytes are then under the cap, and the other handle's change, newer,
    /// keeps waiting for its retry.
    #[test]
    fn the_cap_counts_again_after_each_change_given_up() {
        let (mut store_a, mut store_b) = (Store::default(), Store::default());
        let mut a = initial(&mut store_a, 1);
        request_levels(&mut store_a, &mut a, 1);
        let _ = land_all(&mut a.changes[0], 0, Failure::Staging);
        advance(&mut store_a, 1, &mut a);
        request_levels(&mut store_a, &mut a, 0);
        let _ = land_all(&mut a.changes[1], 0, Failure::Staging);
        a.changes[1].hosted.as_ref().unwrap().no_thread.set(true);
        advance(&mut store_a, 1, &mut a);
        assert!(a.changes.len() == 2 && a.changes[0].due_us.is_some() && !a.changes[1].retained.is_empty());
        let mut b = initial(&mut store_b, 1);
        request_levels(&mut store_b, &mut b, 0);
        let _ = land_all(&mut b.changes[0], 0, Failure::Staging);
        advance(&mut store_b, 1, &mut b);
        let kept_b: u64 = b.changes[0].retained.iter().map(Retained::len).sum();
        assert_eq!(cap_retained(&mut store_a, vec![(1, &mut a), (2, &mut b)], kept_b), 1, "one change given up");
        assert!(a.changes.is_empty() && a.retry);
        assert!(b.changes[0].due_us.is_some() && !b.changes[0].retained.is_empty(), "the newer change waits");
    }

    /// Review r2 N5: the cap through [`landed_in`], as [`landed`] calls it
    /// under the handles' lock, with the bytes kept counted by each kept
    /// buffer ([`Retained::counted`], a count of this test's own): a read
    /// that takes the bytes over the cap gives up the change that kept
    /// bytes first; the count follows every kept buffer let go.
    #[test]
    fn a_landing_over_the_cap_gives_up_the_oldest_change() {
        static KEPT: AtomicU64 = AtomicU64::new(0);
        let (mut store, mut store_b) = (Store::default(), Store::default());
        let mut a = initial(&mut store, 1);
        let mut b = initial(&mut store_b, 1);
        let shape = crate::texevents::handle_shape(&range(1).desc, 0).unwrap();
        let reads = level_reads(&shape, 0, 2);
        assert_eq!(reads.len(), 2);
        for (store, r) in [(&mut store, &mut a), (&mut store_b, &mut b)] {
            request_levels(store, r, 0);
            (r.changes[0].issued, r.changes[0].open) = (true, reads.len() as u32);
        }
        let old_a = a.shown.as_ref().unwrap().2.clone();
        let mut slots = vec![Slot { generation: 1, record: Some(a) }, Slot { generation: 1, record: Some(b) }];
        let (ha, hb) = (handle_of(0, 1), handle_of(1, 1));
        let cap = 2 * reads[0].1 - 1;
        let mut uploads = Vec::new();
        let mut land_one = |store: &mut Store<Fake>, slots: &mut Vec<Slot<Fake>>, handle: u64, read: usize, fail: Failure| {
            let r = record_in(slots, handle).unwrap();
            let c = &r.changes[0];
            let (id, shape, hosted, new, origin) =
                (c.id, c.shape.clone().unwrap(), c.hosted.clone().unwrap(), c.new, (r.range.kind, r.range.shifted));
            hosted.fail.set(fail);
            let (offset, len) = reads[read];
            let memory = Memory::heap(len as usize);
            // SAFETY: a heap block of `len` zeroed bytes, all "landed".
            let d = detile(&shape, &hosted, new, offset, unsafe { memory.bytes() }, false, None, DETILED_BYTES, false);
            let keep = d.retry.then(|| Retained::counted(memory.clone(), offset, &KEPT));
            landed_in(store, &mut slots[..], handle, id, d, origin, keep, || KEPT.load(Relaxed), cap, |u| uploads.push(u));
        };
        land_one(&mut store, &mut slots, ha, 0, Failure::Staging);
        land_one(&mut store, &mut slots, ha, 1, Failure::None);
        assert_eq!(KEPT.load(Relaxed), reads[0].1, "under the cap: kept");
        land_one(&mut store, &mut slots, hb, 0, Failure::Staging);
        // Over the cap: the older change given up, its bytes let go.
        assert_eq!(KEPT.load(Relaxed), reads[0].1);
        let a = slots[0].record.as_mut().unwrap();
        assert!(a.changes.is_empty() && a.retry);
        assert!(Arc::ptr_eq(&old_a, &a.shown.as_ref().unwrap().2) && !old_a.replaced.get());
        land_one(&mut store, &mut slots, hb, 1, Failure::None);
        let b = slots[1].record.as_mut().unwrap();
        assert!(b.changes[0].due_us.is_some() && !b.changes[0].retained.is_empty());
        b.changes[0].hosted.as_ref().unwrap().fail.set(Failure::None);
        settle(&mut store_b, b);
        assert!(b.changes.is_empty() && !b.retry);
        assert_eq!(b.shown.as_ref().unwrap().0, 0);
        assert_eq!(KEPT.load(Relaxed), 0, "every kept buffer let go is counted out");
    }

    /// [`retry_one_in`] under a lock of this test's (one thread): what the
    /// lane thread runs for a handle.
    fn retry_one_here(
        store: &mut Store<Fake>, slots: &mut [Slot<Fake>], handle: u64, make: bool, give_up: bool,
        wake: &dyn Fn(bool, u64, u64) -> bool,
    ) -> Vec<Upload> {
        let mut uploads = Vec::new();
        retry_one_in(handle, make, give_up, u64::MAX, &mut |f| f(&mut *store, &mut *slots), wake, &fresh_ok, &mut |u| {
            uploads.push(u)
        });
        uploads
    }

    /// Review r2 N5: a lane's work for a handle ([`retry_one_in`], as
    /// [`retry_one`] runs it). A job of the other lane is asked of that
    /// lane and not run; the right lane takes it, runs it with no lock and
    /// applies it (the growth shown whole); with no thread on the other
    /// lane the change is given up as with no thread; at the device's
    /// removal a waiting change is given up at once, the shown texture
    /// staying.
    #[test]
    fn retry_one_runs_its_lanes_job_and_passes_the_others_on() {
        let asked = RefCell::new(Vec::new());
        let yes = |of: bool, handle: u64, _: u64| {
            asked.borrow_mut().push((of, handle));
            true
        };
        let no = |_: bool, _: u64, _: u64| false;
        let h = handle_of(0, 1);

        // A growth waiting for its retry, asked of the making lane.
        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        request_levels(&mut store, &mut r, 0);
        let _ = land_all(&mut r.changes[0], 0, Failure::Staging);
        advance(&mut store, 1, &mut r);
        let mut slots = vec![Slot { generation: 1, record: Some(r) }];
        assert!(retry_one_here(&mut store, &mut slots, h, true, false, &yes).is_empty());
        assert_eq!(*asked.borrow(), [(false, h)], "passed to the retry lane");
        let r = slots[0].record.as_mut().unwrap();
        assert!(r.changes[0].due_us.is_some() && !r.changes[0].out);
        // The retry lane: run and applied, shown whole.
        r.changes[0].hosted.as_ref().unwrap().fail.set(Failure::None);
        assert!(!retry_one_here(&mut store, &mut slots, h, false, false, &yes).is_empty());
        let r = slots[0].record.as_ref().unwrap();
        assert!(r.changes.is_empty() && !r.retry);
        assert_eq!(r.shown.as_ref().unwrap().0, 0);

        // A drop waiting for its texture, asked of the retry lane, with no
        // thread on the making lane.
        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        request_levels(&mut store, &mut r, 3);
        r.changes[0].issued = true;
        advance(&mut store, 1, &mut r);
        r.changes[0].hosted.as_ref().unwrap().no_thread.set(true);
        let mut slots = vec![Slot { generation: 1, record: Some(r) }];
        assert!(retry_one_here(&mut store, &mut slots, h, false, false, &no).is_empty());
        let r = slots[0].record.as_ref().unwrap();
        assert!(r.changes.is_empty() && r.retry);
        assert_eq!(r.shown.as_ref().unwrap().0, 2);

        // The device removed: a growth waiting for its retry is given up.
        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        let old = r.shown.as_ref().unwrap().2.clone();
        request_levels(&mut store, &mut r, 0);
        let (_, kept) = land_all(&mut r.changes[0], 0, Failure::Staging);
        advance(&mut store, 1, &mut r);
        let mut slots = vec![Slot { generation: 1, record: Some(r) }];
        assert!(retry_one_here(&mut store, &mut slots, h, false, true, &yes).is_empty());
        let r = slots[0].record.as_ref().unwrap();
        assert!(r.changes.is_empty() && r.retry && !old.replaced.get());
        assert!(kept.iter().all(|m| m.upgrade().is_none()), "its kept bytes let go");
    }

    /// The fault switch's count (`VICITY_MIP_FAULT`, diagnostics builds):
    /// every n-th call, never with 0.
    #[test]
    fn the_fault_switch_fails_every_nth_call() {
        let count = AtomicU64::new(0);
        let hits: Vec<bool> = (0..6).map(|_| nth(&count, 3)).collect();
        assert_eq!(hits, [false, false, true, false, false, true]);
        assert!((0..5).all(|_| !nth(&count, 0)));
    }

    /// Review r3, R3: a fault switch set to anything but a count above 0
    /// is told apart from one unset (and said once, by `fault`).
    #[test]
    fn a_mistyped_fault_switch_is_not_taken_for_unset() {
        assert_eq!(fault_every(None), Some(0));
        assert_eq!(fault_every(Some(" 7 ")), Some(7));
        for mistyped in ["seven", "7x", "-7", "0", "", "7.5"] {
            assert_eq!(fault_every(Some(mistyped)), None, "{mistyped:?}");
        }
    }

    static LANE_RELEASE: AtomicBool = AtomicBool::new(false);
    static LANE_REMOVED: AtomicBool = AtomicBool::new(false);
    static LANE_DONE: Mutex<Vec<(u64, bool, bool, u64)>> = Mutex::new(Vec::new());
    static TEST_RETRY_LANE: Lane = Lane::new("test-mip-retry", false, lane_work, lane_removed);
    static TEST_MAKE_LANE: Lane = Lane::new("test-mip-make", true, lane_work, lane_removed);

    /// The lanes' work in [`lanes_run_on_threads_of_their_own`]: handle 1's
    /// retry runs until the test lets it go (at most 10 s).
    fn lane_work(handle: u64, make: bool, give_up: bool) {
        if handle == 1 && !give_up {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !LANE_RELEASE.load(Relaxed) && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        LANE_DONE.lock().unwrap().push((handle, make, give_up, crate::host::now_us()));
    }

    fn lane_removed() -> bool {
        LANE_REMOVED.load(Relaxed)
    }

    fn lane_done(handle: u64) -> (bool, bool, u64) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(&(_, make, give_up, at)) = LANE_DONE.lock().unwrap().iter().find(|d| d.0 == handle) {
                return (make, give_up, at);
            }
            assert!(std::time::Instant::now() < until, "handle {handle} not run by its lane");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Review r2 N3/N5: the lanes on threads of their own ([`Lane::wake`],
    /// [`Lane::run`]): a making runs while a retry on the other lane is
    /// still running (a drop never waits behind a retry); work due later
    /// runs no sooner; at the device's removal the lane gives up what it
    /// is asked and stops, and is asked nothing more (given up at once).
    #[test]
    fn lanes_run_on_threads_of_their_own() {
        assert!(TEST_RETRY_LANE.wake(1, 0));
        assert!(TEST_MAKE_LANE.wake(2, 0));
        let (make, give_up, _) = lane_done(2);
        assert!(make && !give_up);
        assert!(!LANE_DONE.lock().unwrap().iter().any(|d| d.0 == 1), "the retry still runs");
        let at = crate::host::now_us() + 30_000;
        assert!(TEST_MAKE_LANE.wake(3, at));
        assert!(lane_done(3).2 >= at, "run before it was due");
        LANE_REMOVED.store(true, Relaxed);
        assert!(TEST_MAKE_LANE.wake(4, 0));
        let (make, give_up, _) = lane_done(4);
        assert!(make && give_up, "given up at the removal");
        assert!(!TEST_MAKE_LANE.wake(5, 0), "a stopped lane is asked nothing");
        LANE_RELEASE.store(true, Relaxed);
        let (make, _, _) = lane_done(1);
        assert!(!make);
    }

    /// Finding 3: a texture's making and a retry are taken on lanes (threads)
    /// of their own, so a drop is never queued behind another handle's
    /// retry: a lane asked for the other's work takes nothing and names
    /// the other lane.
    #[test]
    fn makings_and_retries_are_taken_on_their_own_lanes() {
        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        request_levels(&mut store, &mut r, 3);
        r.changes[0].issued = true;
        advance(&mut store, 1, &mut r);
        assert!(matches!(take_retry(&mut r, u64::MAX, fresh_ok, Some(false)), Err(Some((_, true)))));
        assert!(r.changes[0].due_us.is_some() && !r.changes[0].out);
        assert!(take_retry(&mut r, u64::MAX, fresh_ok, Some(true)).is_ok());

        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        request_levels(&mut store, &mut r, 0);
        let _ = land_all(&mut r.changes[0], 0, Failure::Staging);
        advance(&mut store, 1, &mut r);
        assert!(matches!(take_retry(&mut r, u64::MAX, fresh_ok, Some(true)), Err(Some((_, false)))));
        assert!(r.changes[0].due_us.is_some() && !r.changes[0].out);
        assert!(take_retry(&mut r, u64::MAX, fresh_ok, Some(false)).is_ok());
        assert!(!std::ptr::eq(lane(true), lane(false)) && lane(true).name != lane(false).name);
    }

    /// A retry taken from a change that is gone when it comes back (the
    /// handle released and its slot used again, or the change superseded)
    /// queues nothing and touches nothing.
    #[test]
    fn a_retry_of_a_change_no_longer_there_is_dropped() {
        let mut store = Store::default();
        let mut r = initial(&mut store, 1);
        request_levels(&mut store, &mut r, 0);
        let _ = land_all(&mut r.changes[0], 0, Failure::Staging);
        advance(&mut store, 1, &mut r);
        r.changes[0].hosted.as_ref().unwrap().fail.set(Failure::None);
        let job = take_retry(&mut r, u64::MAX, fresh_ok, None).ok().unwrap();
        assert!(r.changes[0].out);
        // Taken out: no second retry of it, and nothing completes it.
        assert!(matches!(take_retry(&mut r, u64::MAX, fresh_ok, None), Err(None)));
        advance(&mut store, 1, &mut r);
        assert_eq!(r.changes.len(), 1);
        let got = run_retry(&job);
        assert!(!got.uploads.is_empty());
        let mut store = Store::default();
        let mut other = initial(&mut store, 1);
        request_levels(&mut store, &mut other, 0);
        let mut queued = 0;
        apply_retry(&mut store, 1, &mut other, &job, got, |_| queued += 1);
        assert_eq!(queued, 0);
        assert!(!other.changes[0].out && other.changes[0].done.is_empty());
    }
}

#[cfg(test)]
mod kept_limit_tests {
    #[test]
    fn the_kept_ceiling_scales_with_the_target() {
        use super::kept_limit;
        assert_eq!(kept_limit(0, None), 128 << 20);
        assert_eq!(kept_limit(7680 << 20, None), 320 << 20);
        assert_eq!(kept_limit(u64::MAX, None), 512 << 20);
        assert_eq!(kept_limit(7680 << 20, Some(1024 << 20)), 1024 << 20);
    }
}

#[cfg(test)]
mod buffer_tests {
    use super::{
        BUFFER_WINDOW, Destination, HANDLE, Memory, PAGES_ABOVE, PAGES_FROM, buffer_memory, buffers_line_said,
        buffers_old_of, destination, landed, read_into_as, with_mips,
    };
    use std::sync::atomic::Ordering::Relaxed;

    /// The system's granule of reservations: where a region of pages starts.
    const GRANULE: usize = 64 << 10;

    /// From [`PAGES_FROM`] bytes on a buffer's memory is a region of pages
    /// of its own (it starts at a granule, above 4 GiB), under it a block
    /// of the heap's; the old way has the heap's at every size.
    #[test]
    fn buffers_are_pages_from_64_kib_and_the_heaps_under_it() {
        for (len, pages) in
            [(1, false), (4096, false), (PAGES_FROM - 1, false), (PAGES_FROM, true), (PAGES_FROM + 1, true), (16 << 20, true)]
        {
            let new = Memory::zeroed(len);
            assert_eq!((new.len, new.pages), (len, pages), "{len:#x} bytes");
            if pages {
                assert_eq!(new.at as usize % GRANULE, 0, "{len:#x} bytes: a region of its own");
                assert!(new.at as usize >= PAGES_ABOVE, "{len:#x} bytes: above 4 GiB, at {:#x}", new.at as usize);
            }
            let counted = buffer_memory(len, false);
            assert_eq!((counted.len, counted.pages), (len, pages), "{len:#x} bytes, counted");
            if pages {
                assert!(counted.at as usize >= PAGES_ABOVE, "{len:#x} bytes, counted: above 4 GiB");
            }
            let old = buffer_memory(len, true);
            assert_eq!((old.len, old.pages), (len, false), "{len:#x} bytes the old way");
        }
    }

    /// Bytes no request wrote read as zero, in a region of pages and in a
    /// block of the heap's alike: a zlib stream that ends short of its
    /// destination leaves the buffer's tail as it was had.
    #[test]
    fn bytes_not_written_read_as_zero() {
        for len in [PAGES_FROM - 4096 + 123, PAGES_FROM, 3 * PAGES_FROM + 4096 + 7, 5 << 20] {
            for old in [false, true] {
                let memory = buffer_memory(len, old);
                let written = len / 3;
                // SAFETY: the memory's own bytes, `written` of its `len`;
                // nothing else names them.
                unsafe { std::ptr::write_bytes(memory.at, 0xA5, written) };
                // SAFETY: no request writes them.
                let bytes = unsafe { memory.bytes() };
                assert_eq!(bytes.len(), len);
                assert!(bytes[..written].iter().all(|&b| b == 0xA5), "{len:#x} bytes (old {old}): those written");
                assert!(bytes[written..].iter().all(|&b| b == 0), "{len:#x} bytes (old {old}): the rest is zero");
            }
        }
    }

    /// The drop gives the memory back: a thousand buffers of a MiB each,
    /// had, written at both ends and dropped in turn, leave the process's
    /// commit where it was, give or take what other tests do meanwhile;
    /// kept, they would add a GiB. The heap's blocks the same.
    #[test]
    fn dropped_buffers_give_their_memory_back() {
        const LEN: usize = 1 << 20;
        const TIMES: usize = 1024;
        for old in [false, true] {
            let before = crate::host::private_bytes();
            for _ in 0..TIMES {
                let memory = buffer_memory(LEN, old);
                assert_eq!(memory.pages, !old);
                // SAFETY: the memory's own first and last bytes.
                unsafe {
                    memory.at.write(1);
                    memory.at.add(LEN - 1).write(1);
                }
            }
            let after = crate::host::private_bytes();
            assert!(
                after.saturating_sub(before) < (TIMES * LEN / 2) as u64,
                "old {old}: commit grew by {} MB over {TIMES} buffers of a MiB",
                after.saturating_sub(before) >> 20
            );
        }
    }

    /// `VICITY_MIP_BUFFERS`: `old` is the old way, `new` the new, in any
    /// case and with spaces around; anything else is neither (the new way,
    /// said).
    #[test]
    fn the_switch_reads_old_and_new() {
        assert_eq!(buffers_old_of("old"), Some(true));
        assert_eq!(buffers_old_of(" OLD "), Some(true));
        assert_eq!(buffers_old_of("new"), Some(false));
        assert_eq!(buffers_old_of("New"), Some(false));
        assert_eq!(buffers_old_of("1"), None);
        assert_eq!(buffers_old_of("older"), None);
    }

    /// The INFO line is said only for a buffer that took over 2 ms to have,
    /// or whose pages took over 2 ms to give back.
    #[test]
    fn the_line_is_said_only_over_2_ms() {
        assert!(!buffers_line_said(0, 0));
        assert!(!buffers_line_said(2_000_000, 2_000_000));
        assert!(buffers_line_said(2_000_001, 0));
        assert!(buffers_line_said(0, 2_000_001));
    }

    /// A region of pages given back at its drop is counted. (Other tests
    /// only add to the counts meanwhile: none takes the report's line.)
    #[test]
    fn regions_given_back_are_counted() {
        let given_back = || BUFFER_WINDOW.given_back.load(Relaxed);
        let before = given_back();
        let memory = buffer_memory(PAGES_FROM, false);
        assert!(memory.pages, "a region of pages");
        drop(memory);
        assert!(given_back() > before, "a region given back");
    }

    /// A read into a handle no record has: its buffer of pages is had,
    /// registered at its address, named by the requests into it, and goes
    /// when all its bytes have landed, one request having written only
    /// part of its own (a short stream: the rest reads as zero). The new
    /// way, whatever `VICITY_MIP_BUFFERS` says to this process.
    #[test]
    fn a_read_into_pages_is_registered_and_goes_when_landed() {
        let len = 3 * PAGES_FROM + 4096;
        let half = len / 2;
        let at = read_into_as(HANDLE, 0, len as u64, false);
        assert!(!at.is_null());
        assert_eq!(at as usize % GRANULE, 0, "a region of pages");
        assert!(at as usize >= PAGES_ABOVE, "above 4 GiB");
        let registered = |at: *mut u8| with_mips(|m| m.buffers.get(&(at as usize)).map(|b| (b.memory.len, b.memory.pages)));
        assert_eq!(registered(at), Some((len, true)));

        let (Destination::Buffer(first), Destination::Buffer(second)) =
            (destination(at as usize, half), destination(at as usize + half, len - half))
        else {
            panic!("the requests name the buffer");
        };
        assert_eq!((first.from, first.len, second.from, second.len), (0, half, half, len - half));
        // The first request writes its bytes, the second a tenth of its.
        // SAFETY: each request's own bytes of the live buffer.
        unsafe {
            std::ptr::write_bytes(at, 0x5A, half);
            std::ptr::write_bytes(at.add(half), 0x3C, (len - half) / 10);
        }
        {
            // SAFETY: the buffer is live (the map and the holds keep it),
            // and nothing writes it now.
            let bytes = unsafe { std::slice::from_raw_parts(at, len) };
            assert!(bytes[half + (len - half) / 10..].iter().all(|&b| b == 0), "what no request wrote is zero");
        }

        landed(Destination::Buffer(first), true);
        assert_eq!(registered(at), Some((len, true)), "half its bytes have landed");
        landed(Destination::Buffer(second), true);
        assert_eq!(registered(at), None, "every byte has landed: the buffer went");
    }
}

#[cfg(test)]
mod going_tests {
    use super::{GOING_FRAMES, Going};

    /// A dropped kept texture's bytes count as on their way back while the
    /// submissions running at the drop run, for [`GOING_FRAMES`], and then
    /// until the release thread has dropped what it had been given by then:
    /// behind on its work, it keeps them; later gives do not move the mark.
    #[test]
    fn going_bytes_stay_while_the_release_thread_is_behind() {
        let mut g = Going { started: 10, at: 100, bytes: 1 << 20, given: None };
        // The submission or the frames not past: kept, the thread not asked.
        assert!(g.still(9, 100 + GOING_FRAMES + 50, [0, 0]));
        assert!(g.still(10, 100 + GOING_FRAMES - 1, [0, 0]));
        assert_eq!(g.given, None);
        // Past both, the thread given 50 objects and 40 dropped: kept.
        assert!(g.still(10, 100 + GOING_FRAMES, [50, 40]));
        assert_eq!(g.given, Some(50));
        assert!(g.still(11, 100 + GOING_FRAMES + 5, [80, 49]));
        assert_eq!(g.given, Some(50));
        assert!(!g.still(11, 100 + GOING_FRAMES + 6, [90, 50]));
        // The thread with nothing to drop (or off: nothing given): gone
        // when the submissions and frames are past, as before the thread.
        let mut idle = Going { started: 10, at: 100, bytes: 1, given: None };
        assert!(!idle.still(10, 100 + GOING_FRAMES, [7, 7]));
        let mut off = Going { started: 10, at: 100, bytes: 1, given: None };
        assert!(!off.still(10, 100 + GOING_FRAMES, [0, 0]));
    }
}
