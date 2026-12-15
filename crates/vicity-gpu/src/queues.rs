//! The host's two queues. The title has one graphics queue and four
//! compute queues, ordered against each other only by its own fences (its
//! value waits and bottom-of-pipe writes, and its queue fences). Its
//! graphics queue's submissions run on host queue [`GRAPHICS`], those of
//! its compute queues on [`COMPUTE`], one host queue for the four, in the
//! order they are submitted.
//!
//! The copies into buffers in the card's memory that a title event says
//! are final and that no list still to run depends on as they were (the
//! fed graphics heap, buffer objects, taken buffers, the pieces' bytes)
//! go to the copy queue (`crate::host::Host::copy_send`, `pieces_send`);
//! every submission's
//! queue goes behind its fence, and neither host queue waits for the other
//! on their account. Everything else of the layer's own that goes to the
//! card ahead of a submission's lists (the readback objects' bytes,
//! textures, the sends to copies in the card's memory, the card copies
//! between host copies) goes to [`GRAPHICS`],
//! whichever queue the lists run on: those sends are numbered and ordered
//! on one queue (`crate::shadow`'s notes on the relay, `QUEUE_ORDER` in `crate::host`),
//! and the relay's fetch of card copies' pieces is ordered among them
//! there. A submission's lists run on its own host queue with their
//! preludes (the fills on the card), the copies behind them and the compare
//! of copies in the card's memory.
//!
//! The two queues are ordered against each other by host fence waits
//! (`ID3D12CommandQueue::Wait` on the other queue's fence, at a value
//! already signalled), each placed by `crate::host::Host::order`, only
//! where something asks ([`WHY_TITLE`] to [`WHY_FETCH`]), the same way
//! round for both queues where the reason is what both lists touch:
//! - a value wait of the title's that a flight's bottom-of-pipe write
//!   meets;
//! - a title list with a wait for earlier work: behind everything sent to
//!   the other queue before it;
//! - a texture or a range of a host copy both touch, one writing it, or
//!   what the layer's copies on the card, its compare or its fills read
//!   and the other writes, or two compares;
//! - a texture a submission does not write that the layer's copy of a
//!   texture read back takes to the copy layout and back: behind a flight
//!   of the other queue that names it, and, as a flight may read it
//!   through a view picked from a heap (not tracked), behind every flight
//!   of the other queue unless the newest names it (`crate::host`
//!   `untold`);
//! - the other way round, a flight of the other queue whose copy back
//!   takes a texture to the copy layout and back, which the submission
//!   does not name and may reach through a view picked from a heap: behind
//!   the whole flight, where the title's waits put the submission behind a
//!   mark inside it (the copy back follows the flight's marks) or the
//!   flight does not write the texture (`crate::host` `bracketed`). The
//!   layout changes the title's barriers state order nothing here: they
//!   stand where they stand on the console (`crate::barriers`), and the
//!   title orders them by its fences;
//! - the layer's sends to the graphics queue: one goes behind every
//!   compute flight the card may still run (what their shaders read
//!   through views picked from a heap is not tracked), but with
//!   `VICITY_SEND_WAITS=narrow` a texture send's list that records nothing
//!   ([`SendWaits`]); compute lists go
//!   behind every send before them (the graphics queue's fence is
//!   signalled behind a submission's sends), so a compute submission with
//!   sends of its own goes behind everything sent to the graphics queue
//!   before it;
//! - the relay's fetch of card copies' pieces (on the graphics queue,
//!   behind every compute flight sent before it): compute lists sent after
//!   it go behind it, so that it never reads a piece a later flight is
//!   writing.
//!
//! Settles and the title's fence waits order the queues on the CPU: what
//! they wait for has run.

use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT};

/// The host queue of the title's graphics queue, of the layer's own sends,
/// presents and synchronous submissions.
pub(crate) const GRAPHICS: usize = 0;
/// The host queue of the title's compute queues.
pub(crate) const COMPUTE: usize = 1;

/// The type of host queue [`COMPUTE`]. A second direct queue takes the
/// host lists as they are made (all direct) and every resource state the
/// layer moves textures to. A compute queue (`D3D12_COMMAND_LIST_TYPE_COMPUTE`)
/// would need the compute queues' host lists and their preludes made of
/// that type, and no move to or from a state of the graphics stages
/// (targets, depth, pixel-shader reads) on them. The waits between the
/// queues are fence waits, which a compute queue takes as they are.
pub(crate) fn compute_type() -> D3D12_COMMAND_LIST_TYPE {
    if hw_compute() { D3D12_COMMAND_LIST_TYPE_COMPUTE } else { D3D12_COMMAND_LIST_TYPE_DIRECT }
}

/// Host queue [`COMPUTE`] is a compute queue (`D3D12_COMMAND_LIST_TYPE_COMPUTE`),
/// which the card runs beside the graphics queue, and the title's compute
/// lists and their preludes are compute lists. The title submits to its
/// compute queues only with async compute on (its own 5 recording threads:
/// CPUs with <= 12 logical processors, or `VICITY_SUBRENDER_WORKERS=5`);
/// there it measured +3.0% fps, 1% lows +1.4% (RX 7900 XTX, 2026-12-08).
/// `VICITY_ASYNC_COMPUTE=0`: a second direct queue, as before.
pub(crate) fn hw_compute() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = !one() && std::env::var_os("VICITY_ASYNC_COMPUTE").is_none_or(|v| v != "0");
        tracing::info!(
            on,
            "host queues: the compute queue is a hardware compute queue (off with VICITY_ASYNC_COMPUTE=0)"
        );
        on
    })
}

/// The allocator kind of host lists for host queue `queue`.
pub(crate) fn allocator_kind(queue: usize) -> usize {
    if queue == COMPUTE && hw_compute() { crate::allocators::COMPUTE } else { crate::allocators::DIRECT }
}

/// The title's queue kind (`D3D12_COMMAND_LIST_TYPE`: 2 compute) as the
/// host queue its submissions run on.
pub(crate) fn for_kind(kind: u32) -> usize {
    if kind == 2 && !one() { COMPUTE } else { GRAPHICS }
}

/// `VICITY_ONE_QUEUE=1`: the title's compute queues' submissions run on
/// the graphics host queue too, in the order they are submitted, to tell
/// whether a fault needs the two queues.
fn one() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICITY_ONE_QUEUE").is_some_and(|v| v == "1");
        if on {
            tracing::info!("host queues: one (VICITY_ONE_QUEUE=1); the title's compute queues' submissions run on the graphics host queue");
        }
        on
    })
}

/// The other host queue.
pub(crate) const fn other(queue: usize) -> usize {
    1 - queue
}

/// A host queue's name for the log.
pub(crate) fn name(queue: usize) -> &'static str {
    if queue == COMPUTE { "compute" } else { "graphics" }
}

/// Why a host queue was told to wait for the other ([`waited`]): a value
/// wait of the title's met by a flight's bottom-of-pipe write.
pub(crate) const WHY_TITLE: usize = 0;
/// Its lists, or the layer's work in them (copies on the card, the
/// compare of copies in the card's memory, fills on the card), touch a
/// texture or a range of a host copy that a flight of the other queue
/// touches, one of the two writing it (a texture: or taking it to a copy
/// layout and back for a copy back).
pub(crate) const WHY_SHARED: usize = 1;
/// The layer's sends to the graphics queue: there, a send ahead of its
/// lists (readback objects' bytes and textures up, card copies, the
/// relay's fetch, tile mappings) touching what a compute
/// flight names; on
/// the compute queue, the lists behind the sends before them. (The copy
/// queue's are not waits for the other queue.)
pub(crate) const WHY_SEND: usize = 2;
/// A send on the graphics queue, or a texture a submission does not write
/// that the layer takes to a copy layout and back, where the layer cannot
/// tell whether a flight of the other queue
/// reads it (views picked from a heap by a computed index are not
/// tracked): behind every flight of the other queue. Or a texture a flight
/// of the other queue takes to a copy layout and back that the
/// submission may reach so: behind that flight.
pub(crate) const WHY_UNTOLD: usize = 3;
/// A title list with a wait for earlier work (its setup lists, run before
/// a list that reuses a transient page another queue released): behind
/// everything submitted before it on the other host queue.
pub(crate) const WHY_SETUP: usize = 4;
/// On the compute queue: behind the relay's fetch of card copies' pieces
/// on the graphics queue (a wait on the relay's own fence).
pub(crate) const WHY_FETCH: usize = 5;
/// The reasons counted.
#[cfg(feature = "diagnostics")]
const WHYS: usize = 6;

/// Diagnostics, since the last report, per host queue: the title's
/// submissions prepared for it, the `ExecuteCommandLists` of their lists,
/// of them those sent with work of the other queue the card may still run
/// that the queue was not told to wait for, the waits for the other queue
/// it was told by reason.
#[cfg(feature = "diagnostics")]
static COUNTS: [[std::sync::atomic::AtomicU64; 3 + WHYS]; 2] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3 + WHYS] }; 2];
/// Diagnostics, since the last report, per host queue: of the submissions
/// that were told to wait for [`WHY_UNTOLD`] by them, the textures
/// `crate::host`'s `untold` found in the submissions, and those its
/// `bracketed` found in the other queue's flights.
#[cfg(feature = "diagnostics")]
static UNTOLD: [[std::sync::atomic::AtomicU64; 2]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 2];
/// Diagnostics, since the last report: the graphics queue's waits for
/// [`WHY_UNTOLD`] asked by a send of the layer's, by the send's kind (the
/// `SEND_` places).
#[cfg(feature = "diagnostics")]
static UNTOLD_SENDS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The kinds of the layer's sends to the graphics queue that go behind the
/// compute flights (`crate::host::Host::graphics_send`): the readback
/// objects' bytes, the texture events' uploads, the mip handles' copies,
/// the uploads into title texture objects, the sends to copies in the
/// card's memory with the card copies between host copies, and the tile
/// mappings of reserved buffers taken out (`crate::sparse`).
pub(crate) const SEND_READBACK: usize = 0;
pub(crate) const SEND_EVENT_TEXTURES: usize = 1;
pub(crate) const SEND_MIP_HANDLES: usize = 2;
pub(crate) const SEND_OBJECT_TEXTURES: usize = 3;
pub(crate) const SEND_COPIES: usize = 4;
pub(crate) const SEND_TILES: usize = 5;

/// `VICITY_SEND_WAITS` (read once): what the layer's sends to the graphics
/// queue do about the compute flights in the air.
/// - unset (or any other value): [`SendWaits::Off`], every send goes behind
///   every compute flight the card may still run, as always, and nothing
///   is counted;
/// - `count`: as unset, with the waits counted ([`send_waits_line`]);
/// - `narrow`: as `count`, and a list of the texture sends that records no
///   barrier and no copy (every operation shows a texture in its resting
///   state already: a kept texture's exchange, `crate::mips`) goes to the
///   queue with no wait for the compute flights (`crate::host`
///   `Host::texture_send`). It is still marked as a send, so the compute
///   queue's lists from then on go behind it as before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SendWaits {
    Off,
    Count,
    Narrow,
}

impl SendWaits {
    /// The mode `VICITY_SEND_WAITS` set to `value` names.
    fn parse(value: Option<&str>) -> SendWaits {
        match value.map(str::trim) {
            Some("narrow") => SendWaits::Narrow,
            Some("count") => SendWaits::Count,
            _ => SendWaits::Off,
        }
    }
}

/// The mode of this run ([`SendWaits`]).
pub(crate) fn send_waits() -> SendWaits {
    static MODE: std::sync::OnceLock<SendWaits> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = SendWaits::parse(std::env::var("VICITY_SEND_WAITS").ok().as_deref());
        if mode != SendWaits::Off {
            tracing::info!(?mode, "host queues: the layer's sends' waits for compute flights (VICITY_SEND_WAITS)");
        }
        mode
    })
}

/// Whether a send to the graphics queue goes behind the compute flights in
/// the air: always, but with [`SendWaits::Narrow`] for a list that records
/// nothing (`records` false: no barrier, no copy, so it touches no
/// resource and no memory any flight may reach, through views picked from
/// a heap or any other way) where no flight in the air is of unknown touch
/// (`untold`). Every compute flight counts as one whose shaders read any
/// texture through views picked from a heap: none is passed over for
/// what it holds, only for what the send does not touch.
pub(crate) fn send_wait_needed(mode: SendWaits, records: bool, untold: bool) -> bool {
    mode != SendWaits::Narrow || records || untold
}

/// What became of a list of the texture sends that was to record nothing
/// ([`count_bare`]; `crate::host` `Host::send_bare`): with `narrow`, not
/// put behind the compute flights while one was in the air it would have
/// waited for, or while none was; put behind them as a flight in the air
/// has no known touch, or as it recorded a barrier or a copy after all (0
/// expected); with `count`, one that recorded nothing, and of those, one
/// before which a wait was put.
pub(crate) const BARE_SKIPPED_DUE: usize = 0;
pub(crate) const BARE_SKIPPED_NONE: usize = 1;
pub(crate) const BARE_UNTOLD: usize = 2;
pub(crate) const BARE_RECORDED: usize = 3;
pub(crate) const BARE_COULD: usize = 4;
pub(crate) const BARE_COULD_WAITED: usize = 5;

/// With [`SendWaits`] on, since the last report: per host queue the waits
/// for the other it was told by reason (the `WHY_` places), the graphics
/// queue's waits put by the layer's sends through `Host::graphics_send` by
/// kind (the `SEND_` places), and the `BARE_` counts.
static SEND_WAIT_WHYS: [[std::sync::atomic::AtomicU64; 6]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 6] }; 2];
static SEND_WAIT_KINDS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
static SEND_WAIT_BARE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// A send of `kind` (a `SEND_` place) put the graphics queue behind the
/// compute flights (counted with [`SendWaits`] on).
pub(crate) fn send_waited(kind: usize) {
    if send_waits() != SendWaits::Off {
        SEND_WAIT_KINDS[kind].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A list of the texture sends that was to record nothing: what became of
/// it (a `BARE_` place; counted with [`SendWaits`] on).
pub(crate) fn count_bare(what: usize) {
    if send_waits() != SendWaits::Off {
        SEND_WAIT_BARE[what].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// With [`SendWaits`] on, the report's line of the waits between the host
/// queues and of the sends' waits, per frame over `frames`.
pub(crate) fn send_waits_line(frames: f64) {
    let mode = send_waits();
    if mode == SendWaits::Off {
        return;
    }
    use std::sync::atomic::Ordering::Relaxed;
    let frames = frames.max(1.0);
    let w = SEND_WAIT_WHYS.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let k = SEND_WAIT_KINDS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let b = SEND_WAIT_BARE.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let (g, c) = (&w[GRAPHICS], &w[COMPUTE]);
    tracing::info!(
        "send waits (VICITY_SEND_WAITS={mode:?}) per frame: the graphics queue told to wait for compute flights: the \
         title's value waits {:.2}, a texture or range both touch {:.2}, a send touching what a flight names {:.2}, \
         could not tell {:.2}, a title list's wait for earlier work {:.2}; of them put by the layer's sends ahead of \
         their lists: readback objects' bytes {:.2}, the texture events' uploads {:.2}, mip handles' copies {:.2}, \
         uploads into texture objects {:.2}, tile mappings taken out {:.2} (card copies not counted here); the compute \
         queue told to wait for the graphics queue: the title's {:.2}, shared {:.2}, the sends {:.2}, could not tell \
         {:.2}, earlier work {:.2}, the relay's fetch {:.2}; texture sends' lists with nothing to record: not put behind \
         the compute flights {:.2} with a flight to wait for and {:.2} with none, put behind them for a flight of \
         unknown touch {:.2} or as they recorded after all {:.2} (0 expected); with count: such lists {:.2}, a wait put \
         before {:.2} of them",
        g[WHY_TITLE],
        g[WHY_SHARED],
        g[WHY_SEND],
        g[WHY_UNTOLD],
        g[WHY_SETUP],
        k[SEND_READBACK],
        k[SEND_EVENT_TEXTURES],
        k[SEND_MIP_HANDLES],
        k[SEND_OBJECT_TEXTURES],
        k[SEND_TILES],
        c[WHY_TITLE],
        c[WHY_SHARED],
        c[WHY_SEND],
        c[WHY_UNTOLD],
        c[WHY_SETUP],
        c[WHY_FETCH],
        b[BARE_SKIPPED_DUE],
        b[BARE_SKIPPED_NONE],
        b[BARE_UNTOLD],
        b[BARE_RECORDED],
        b[BARE_COULD],
        b[BARE_COULD_WAITED],
    );
}

/// Diagnostics, since the last report, per host queue: of its
/// submissions against the flights of the other queue the card may still
/// run that the title's waits leave unordered, the pairs where one writes
/// a texture the other touches, a range of a host copy the other touches,
/// and the pairs that both name a copy of memory the GPU owns or a buffer
/// object.
#[cfg(feature = "diagnostics")]
static UNORDERED: [[std::sync::atomic::AtomicU64; 3]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 2];
/// Diagnostics, since the last report: settles that waited for compute
/// flights.
#[cfg(feature = "diagnostics")]
static SETTLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Diagnostics, since the last report, per host queue: title lists
/// submitted again with no reset since their last submission; of them,
/// those with a wait for earlier work; and those whose first submission
/// did work besides (not run again).
#[cfg(feature = "diagnostics")]
static REPEATS: [[std::sync::atomic::AtomicU64; 3]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 2];

/// A title list is submitted to host queue `queue` again with no reset
/// since; whether it holds a wait for earlier work, and whether its first
/// submission did other work (diagnostics).
pub(crate) fn repeated(queue: usize, syncs: bool, worked: bool) {
    #[cfg(feature = "diagnostics")]
    for (i, on) in [true, syncs, worked].into_iter().enumerate() {
        if on {
            REPEATS[queue][i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, syncs, worked);
}

#[cfg(feature = "diagnostics")]
fn count(queue: usize, at: usize) {
    COUNTS[queue][at].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// A submission is prepared for host queue `queue` (diagnostics).
pub(crate) fn submitted(queue: usize) {
    #[cfg(feature = "diagnostics")]
    count(queue, 0);
    #[cfg(not(feature = "diagnostics"))]
    let _ = queue;
}

/// A submission's lists went to host queue `queue`; `beside`: the other
/// queue had work the card may still run that this one was not told to
/// wait for (diagnostics).
pub(crate) fn sent(queue: usize, beside: bool) {
    #[cfg(feature = "diagnostics")]
    {
        count(queue, 1);
        if beside {
            count(queue, 2);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, beside);
}

/// Host queue `queue` was told to wait for the other, for `why`
/// (diagnostics; and with [`SendWaits`] on, [`send_waits_line`]).
pub(crate) fn waited(queue: usize, why: usize) {
    if send_waits() != SendWaits::Off {
        SEND_WAIT_WHYS[queue][why].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(feature = "diagnostics")]
    count(queue, 3 + why);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, why);
}

/// The textures `crate::host`'s `untold` and `bracketed` found for a
/// submission to host queue `queue`; `waited`: the queue was told to wait
/// for [`WHY_UNTOLD`] by them (diagnostics).
pub(crate) fn untold_textures(queue: usize, found: [u32; 2], waited: bool) {
    #[cfg(feature = "diagnostics")]
    if waited {
        for (c, n) in UNTOLD[queue].iter().zip(found) {
            c.fetch_add(u64::from(n), std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, found, waited);
}

/// The graphics queue was told to wait for [`WHY_UNTOLD`] by a send of the
/// layer's of `kind` (a `SEND_` place; diagnostics).
pub(crate) fn untold_send(kind: usize) {
    #[cfg(feature = "diagnostics")]
    UNTOLD_SENDS[kind].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = kind;
}

/// A settle waited while compute flights were in the air (diagnostics).
pub(crate) fn settled() {
    #[cfg(feature = "diagnostics")]
    SETTLED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Pairs of a submission to host queue `queue` and flights of the other
/// queue that the title's waits leave unordered: one writing a texture the
/// other touches, one writing a range of a host copy the other touches,
/// both naming a copy of memory the GPU owns or a buffer object
/// (diagnostics).
pub(crate) fn unordered(queue: usize, pairs: [u64; 3]) {
    #[cfg(feature = "diagnostics")]
    for (c, n) in UNORDERED[queue].iter().zip(pairs) {
        c.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, pairs);
}

/// Kinds of the title's bottom-of-pipe writes ([`write`]): a value of 32
/// or 64 bits, the GPU clock, the system clock.
pub(crate) const WRITE_VALUE32: usize = 0;
pub(crate) const WRITE_VALUE64: usize = 1;
pub(crate) const WRITE_GPU_CLOCK: usize = 2;
pub(crate) const WRITE_SYSTEM_CLOCK: usize = 3;
/// What became of a value write ([`write`]): at memory a value wait has
/// named; of those, the host list ended at it, the write joined to the
/// host list before (nothing recorded between), left to its flight's end
/// for want of a host list.
pub(crate) const WRITE_WAITED: usize = 4;
pub(crate) const WRITE_ENDED: usize = 5;
pub(crate) const WRITE_JOINED: usize = 6;
pub(crate) const WRITE_NO_LIST: usize = 7;

/// Diagnostics, since the last report: the title's bottom-of-pipe writes by
/// kind and what became of them (the `WRITE_` places); per host queue, the
/// groups its submissions were sent in beyond one each (each an
/// `ExecuteCommandLists` and a fence signal: a list ending at a value
/// write); waits for memory values met by a flight's write at a mark
/// before the flight's end, and at its end.
#[cfg(feature = "diagnostics")]
static WRITES: [std::sync::atomic::AtomicU64; 12] = [const { std::sync::atomic::AtomicU64::new(0) }; 12];

/// A bottom-of-pipe write of the title's, or what became of one (a
/// `WRITE_` place; diagnostics).
pub(crate) fn write(what: usize) {
    #[cfg(feature = "diagnostics")]
    WRITES[what].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = what;
}

/// A submission to host queue `queue` was sent in one more group
/// (diagnostics).
pub(crate) fn marked(queue: usize) {
    #[cfg(feature = "diagnostics")]
    WRITES[8 + queue].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = queue;
}

/// A wait for a memory value was met by the write of a flight in the air;
/// `early`: from a mark before the flight's end (diagnostics).
pub(crate) fn met_at(early: bool) {
    #[cfg(feature = "diagnostics")]
    WRITES[if early { 10 } else { 11 }].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = early;
}

/// The diagnostics report's line of the bottom-of-pipe writes, per frame.
#[cfg(feature = "diagnostics")]
fn writes_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let w = WRITES.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  bottom-of-pipe writes of the title per frame: values of 32 bits {:.1}, of 64 bits {:.1}, the GPU clock \
         {:.1}, the system clock {:.1}; of the values, {:.1} at memory a value wait has named: their host list \
         ended there {:.1}, joined to the host list before with nothing between {:.1}, left to their flight's end \
         for want of a host list {:.1}; groups the submissions were sent in beyond one each (an \
         ExecuteCommandLists and a fence signal each): graphics {:.1}, compute {:.1}; waits for memory values met \
         by a flight's write: from a mark before the flight's end {:.1}, from its end {:.1}",
        w[WRITE_VALUE32],
        w[WRITE_VALUE64],
        w[WRITE_GPU_CLOCK],
        w[WRITE_SYSTEM_CLOCK],
        w[WRITE_WAITED],
        w[WRITE_ENDED],
        w[WRITE_JOINED],
        w[WRITE_NO_LIST],
        w[8 + GRAPHICS],
        w[8 + COMPUTE],
        w[10],
        w[11],
    );
}

/// The diagnostics report's line, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    writes_line(frames);
    use std::sync::atomic::Ordering::Relaxed;
    let c = COUNTS.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let u = UNORDERED.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let settled = SETTLED.swap(0, Relaxed) as f64 / frames;
    let r = REPEATS.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let (g, k) = (&c[GRAPHICS], &c[COMPUTE]);
    let why = |q: &[f64; 3 + WHYS], why: usize| q[3 + why];
    let t = UNTOLD.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let sends = UNTOLD_SENDS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let untold = |q: usize| {
        format!(
            "{:.1} textures of the submissions told to wait by theirs, taken to a copy layout for a copy back and not \
             written, {:.1} of the flights they were told to wait for, taken to a copy layout for a copy back behind \
             the flight and not named by the submission",
            t[q][0], t[q][1]
        )
    };
    let (untold_g, untold_k) = (untold(GRAPHICS), untold(COMPUTE));
    tracing::debug!(
        "  host queues per frame: graphics {:.1} submissions prepared, {:.1} sent with their lists, {:.1} of them \
         with compute work on the card they were not told to wait for; {:.1} waits for compute flights (the title's \
         value waits {:.1}, a texture or range both touch {:.1}, a send touching what a flight names {:.1}, could \
         not tell {:.1} ({untold_g}; of the waits, asked by the layer's sends: {:.1} readback objects' bytes, {:.1} \
         the texture events' uploads, {:.1} the mip handles' copies, {:.1} uploads into texture objects, {:.1} sends \
         to copies in the card's memory and card copies, {:.1} tile mappings taken out), a title list's wait for \
         earlier work {:.1}); {settled:.1} settles with compute flights in the air; compute {:.1} prepared, {:.1} \
         sent, {:.1} of them with graphics work on the card they were not told to wait for; {:.1} waits for the \
         graphics queue, each by what asked the furthest (the title's value waits {:.1}, the sends ahead of them \
         {:.1}, a texture or range both touch {:.1}, could not tell {:.1} ({untold_k}), a title list's wait for earlier work {:.1}, the relay's fetch of card \
         copies' pieces {:.1}); title lists submitted again with no reset since: graphics {:.1} ({:.1} with a wait \
         for earlier work, {:.1} whose first submission did other work, not run again), compute {:.1} ({:.1}, \
         {:.1}); pairs the title's waits leave unordered, one writing what the other touches (0 if the title's \
         fences order all it shares between its queues; the layer orders those it sees): a graphics submission \
         against compute flights {:.1} by textures, {:.1} by ranges of host copies, a compute submission against \
         graphics flights {:.1}, {:.1}; such pairs that both name a copy of memory the GPU owns or a buffer object \
         (reads and writes not told apart; the layer does nothing to those in a list and leaves them to the \
         title's fences): {:.1}, {:.1}",
        g[0],
        g[1],
        g[2],
        g[3..].iter().sum::<f64>(),
        why(g, WHY_TITLE),
        why(g, WHY_SHARED),
        why(g, WHY_SEND),
        why(g, WHY_UNTOLD),
        sends[SEND_READBACK],
        sends[SEND_EVENT_TEXTURES],
        sends[SEND_MIP_HANDLES],
        sends[SEND_OBJECT_TEXTURES],
        sends[SEND_COPIES],
        sends[SEND_TILES],
        why(g, WHY_SETUP),
        k[0],
        k[1],
        k[2],
        k[3..].iter().sum::<f64>(),
        why(k, WHY_TITLE),
        why(k, WHY_SEND),
        why(k, WHY_SHARED),
        why(k, WHY_UNTOLD),
        why(k, WHY_SETUP),
        why(k, WHY_FETCH),
        r[GRAPHICS][0],
        r[GRAPHICS][1],
        r[GRAPHICS][2],
        r[COMPUTE][0],
        r[COMPUTE][1],
        r[COMPUTE][2],
        u[GRAPHICS][0],
        u[GRAPHICS][1],
        u[COMPUTE][0],
        u[COMPUTE][1],
        u[GRAPHICS][2],
        u[COMPUTE][2],
    );
}

#[cfg(test)]
mod send_waits_tests {
    use super::*;

    #[test]
    fn the_switch_is_off_unless_it_names_a_mode() {
        assert_eq!(SendWaits::parse(None), SendWaits::Off);
        assert_eq!(SendWaits::parse(Some("")), SendWaits::Off);
        assert_eq!(SendWaits::parse(Some("0")), SendWaits::Off);
        assert_eq!(SendWaits::parse(Some("1")), SendWaits::Off);
        assert_eq!(SendWaits::parse(Some("wide")), SendWaits::Off);
        assert_eq!(SendWaits::parse(Some("Narrow")), SendWaits::Off);
        assert_eq!(SendWaits::parse(Some("count")), SendWaits::Count);
        assert_eq!(SendWaits::parse(Some("narrow")), SendWaits::Narrow);
        assert_eq!(SendWaits::parse(Some(" narrow ")), SendWaits::Narrow);
    }

    #[test]
    fn off_and_count_always_wait() {
        for mode in [SendWaits::Off, SendWaits::Count] {
            for records in [false, true] {
                for untold in [false, true] {
                    assert!(send_wait_needed(mode, records, untold), "{mode:?} records={records} untold={untold}");
                }
            }
        }
    }

    #[test]
    fn narrow_waits_for_every_flight_where_the_list_records_anything() {
        // Every compute flight counts as one that reads any texture
        // through a heap: a list that records a barrier or a copy waits
        // whatever the flights hold.
        assert!(send_wait_needed(SendWaits::Narrow, true, false));
        assert!(send_wait_needed(SendWaits::Narrow, true, true));
    }

    #[test]
    fn narrow_waits_for_a_flight_of_unknown_touch() {
        assert!(send_wait_needed(SendWaits::Narrow, false, true));
    }

    #[test]
    fn narrow_passes_over_the_flights_only_for_a_list_that_records_nothing() {
        assert!(!send_wait_needed(SendWaits::Narrow, false, false));
    }
}
