//! Exact hook spans. Command-list state alone can exceed the CSV row
//! budget. Transport their ordered edges in blocks, never merge calls.
//! No allocator, blocking, logging or thread-local state on producers.

use super::*;

const EDGES: usize = 128;
const BLOCKS: usize = 16384;

// One owner from the successful claim through publication on the main
// ring until the consumer has copied the data. A failed claim is fatal.
struct Block {
    used: AtomicBool,
    words: UnsafeCell<[u64; EDGES]>,
}

// SAFETY: see Blocks::put and take. Slots live for the recorder's lifetime.
unsafe impl Sync for Block {}

pub(super) struct Blocks {
    next: AtomicU64,
    slots: Box<[Block]>,
}

impl Blocks {
    pub(super) fn new() -> Self {
        Self {
            next: AtomicU64::new(0),
            slots: (0..BLOCKS).map(|_| Block {
                used: AtomicBool::new(false), words: UnsafeCell::new([0; EDGES]),
            }).collect(),
        }
    }

    pub(super) fn put(&self, words: &[u64]) -> Option<u64> {
        let index = self.next.fetch_add(1, Relaxed) as usize % BLOCKS;
        let slot = &self.slots[index];
        if slot.used.swap(true, Acquire) {
            return None;
        }
        // SAFETY: sole owner. The release on Ring::push publishes the
        // payload too. Failed publication strands this slot and fails End.
        unsafe { (&mut *slot.words.get())[..words.len()].copy_from_slice(words) };
        Some(index as u64 + 1)
    }

    // SAFETY: caller must own the unique token from a successful put,
    // after acquiring the corresponding ring slot or directly in tests.
    pub(super) unsafe fn take(&self, token: u64) -> [u64; EDGES] {
        let slot = &self.slots[token as usize - 1];
        // SAFETY: the corresponding ready flag was acquired by Ring::pop.
        let words = unsafe { *slot.words.get() };
        slot.used.store(false, Release);
        words
    }
}

#[derive(Default)]
pub(super) struct Commands {
    busy: AtomicBool,
    data: UnsafeCell<Batch>,
}

// SAFETY: the non-waiting busy claim covers all accesses to data.
unsafe impl Sync for Commands {}

struct Batch {
    words: [u64; EDGES],
    len: usize,
    sent: u64,
    cost: u64,
}

impl Default for Batch {
    fn default() -> Self {
        Self { words: [0; EDGES], len: 0, sent: 0, cost: 0 }
    }
}

impl Batch {
    fn send<const N: usize>(&mut self, ring: &Ring<N>, tid: u32, qpc: u64) {
        if self.len == 0 { return; }
        if let Some(token) = ring.blocks.get().unwrap().put(&self.words[..self.len]) {
            ring.push(Event {
                kind: Kind::Commands, queue: UNKNOWN, tid, qpc,
                fence: self.words[0] >> 8, completed: self.words[self.len - 1] >> 8,
                target: self.sent, graphics: token, lists: self.len as u32, ..Event::default()
            });
        } else {
            ring.dropped.fetch_add(1, Relaxed);
        }
        self.sent += self.len as u64;
        self.len = 0;
    }
}

impl Commands {
    pub(super) fn idle(&self) -> bool {
        !self.busy.load(SeqCst)
    }

    // The existing exclusive claim covers the cost sum too. Read both
    // cumulative totals at final flush, avoiding two locked adds per edge.
    pub(super) fn flush<const N: usize>(&self, ring: &Ring<N>, tid: u32, qpc: u64) -> (u64, u64) {
        if self.busy.swap(true, SeqCst) {
            ring.dropped.fetch_add(1, Relaxed);
            return (0, 0);
        }
        // SAFETY: exclusively claimed.
        let batch = unsafe { &mut *self.data.get() };
        batch.send(ring, tid, qpc);
        let totals = (batch.sent, batch.cost);
        self.busy.store(false, Release);
        totals
    }
}

#[inline(never)]
pub(super) fn edge<const N: usize, W: Write>(rec: &Recorder<N, W>, code: u8) {
    let at = now();
    // SAFETY: query only.
    let tid = unsafe { GetCurrentThreadId() };
    let Some(slot) = rec.context(tid) else { return };
    let commands = &slot.commands;
    if commands.busy.swap(true, SeqCst) {
        rec.ring.dropped.fetch_add(1, Relaxed);
        return;
    }
    // Same stop handshake as active/on. A preempted producer either
    // observes close or is visible to the final flush.
    if rec.on.load(SeqCst) {
        // SAFETY: exclusively claimed until release below.
        let batch = unsafe { &mut *commands.data.get() };
        if at >> 56 != 0 {
            rec.ring.dropped.fetch_add(1, Relaxed);
        }
        batch.words[batch.len] = (at << 8) | u64::from(code);
        batch.len += 1;
        if batch.len == EDGES {
            batch.send(&rec.ring, tid, at);
        }
        let presenter = tid == rec.presenter.load(Relaxed);
        if presenter { rec.calls.fetch_add(1, Relaxed); }
        let elapsed = now().saturating_sub(at);
        batch.cost += elapsed;
        if presenter { rec.cost.fetch_add(elapsed, Relaxed); }
    }
    commands.busy.store(false, Release);
}

// Command blocks carry absolute first/last QPC and an edge ordinal.
// Each two-byte hex pair is (site | end bit, elapsed ticks). 255 escapes
// to the full change in ticks. Equal stamps and arbitrarily long gaps survive.
pub(super) fn encode(words: &[u64], out: &mut Vec<u8>) {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut byte = |v: u8| {
        out.push(HEX[(v >> 4) as usize]);
        out.push(HEX[(v & 15) as usize]);
    };
    let mut previous = words[0] >> 8;
    for &word in words {
        let at = word >> 8;
        let delta = at.wrapping_sub(previous);
        byte(word as u8);
        byte(delta.min(255) as u8);
        if delta >= 255 {
            for b in delta.to_le_bytes() { byte(b); }
        }
        previous = at;
    }
}

#[must_use]
pub struct Hook {
    start: u64,
    site: Site,
    handle: u64,
}

#[inline(always)]
pub fn hook(site: Site) -> Hook {
    phone_wait(site, 0)
}

#[inline(always)]
pub fn phone_wait(site: Site, handle: usize) -> Hook {
    let mut start = 0;
    if on() {
        let id = site as usize;
        let command = id <= sites::LAST_COMMAND as usize;
        if command && DISABLED.get().is_some_and(|m| m[id / 64] & (1 << (id % 64)) != 0) {
            return Hook { start: 0, site, handle: 0 };
        }
        if command && REC.trigger.load(SeqCst) != 0 {
            edge(&REC, site as u8);
            start = u64::MAX;
        } else {
            // Before arm use the ordinary span stack, including calls
            // that will return after the cut. Their ends use the same path.
            start = enabled_record(&REC, || Event {
                kind: Kind::SpanBegin, why: Kind::Hook as u8, queue: UNKNOWN,
                target: site as u64, graphics: handle as u64, ..Event::default()
            });
        }
    }
    Hook { start, site, handle: handle as u64 }
}

impl Drop for Hook {
    #[inline]
    fn drop(&mut self) {
        if self.start == 0 { return; }
        if self.start == u64::MAX {
            edge(&REC, self.site as u8 | 128);
        } else {
            emit(|| Event {
                kind: Kind::Hook, fence: self.start, queue: UNKNOWN, target: self.site as u64,
                graphics: self.handle, ..Event::default()
            });
        }
    }
}

pub(crate) fn upload_bytes(format: u32, pitch: u32, height: u32, depth: u32) -> u64 {
    let block = crate::resource::element(format).map_or(1, |(_, b)| b);
    u64::from(pitch) * u64::from(height).div_ceil(block) * u64::from(depth)
}

#[test]
fn pitched_uploads_count_block_rows_and_depth() {
    assert_eq!(upload_bytes(71, 256, 1, 1), 256);
    assert_eq!(upload_bytes(98, 512, 5, 3), 3072);
    assert_eq!(upload_bytes(28, 65536, 16384, 5), 5 << 30);
}

// Extra columns on the end only. Keep the high-frequency packed guard
// small. The begin and end still match on site and identity (graphics).
pub(crate) struct Measured {
    hook: Hook,
    pub(crate) bytes: u64,
    pub(crate) detail: u32,
}

#[inline]
pub(crate) fn measured(site: Site, identity: usize, bytes: u64, detail: u32) -> Measured {
    debug_assert!(site as u16 > sites::LAST_COMMAND);
    Measured { hook: phone_wait(site, identity), bytes, detail }
}

impl Drop for Measured {
    fn drop(&mut self) {
        let start = std::mem::take(&mut self.hook.start);
        if start != 0 {
            emit(|| Event {
                kind: Kind::Hook, fence: start, queue: UNKNOWN, target: self.hook.site as u64,
                graphics: self.hook.handle, completed: self.bytes, lists: self.detail, ..Event::default()
            });
        }
    }
}

// Probe the unchanged lock call. Never try/poll it to detect contention.
// The drain records every acquisition. Other paths retain slow acquisitions
// (>= 1 us), including any scheduling delay. Meter even the fast probes.
pub(crate) struct Ask {
    slot: &'static Context,
    at: u64,
    cost: u64,
    presenter: bool,
}

#[inline]
pub(crate) fn heap_ask() -> Option<Ask> {
    if !on() || REC.trigger.load(Relaxed) == 0 { return None; }
    let began = now();
    // SAFETY: query only. Context slots live for the process lifetime.
    let tid = unsafe { GetCurrentThreadId() };
    let slot = REC.context(tid)?;
    let presenter = REC.presenter.load(Relaxed) == tid;
    let at = now();
    Some(Ask { slot, at, cost: at.saturating_sub(began), presenter })
}

pub(crate) struct Hold {
    ask: u64,
    taken: u64,
    heap: usize,
    path: u32,
}

#[inline]
pub(crate) fn heap_taken(ask: Option<Ask>, heap: usize, path: u32) -> Option<Hold> {
    let ask = ask?;
    let taken = now();
    if !on() { return None; }
    let keep = path == 0 || taken.saturating_sub(ask.at) >= WAIT_TICKS.load(Relaxed);
    let cost = ask.cost + now().saturating_sub(taken);
    ask.slot.cost.fetch_add(cost, Relaxed);
    if ask.presenter { REC.cost.fetch_add(cost, Relaxed); }
    keep.then_some(Hold { ask: ask.at, taken, heap, path })
}

// Declared after the mutex guard so the timestamp directly precedes
// unlock on every return. Only complete triples enter the ring.
impl Drop for Hold {
    fn drop(&mut self) {
        emit(|| Event {
            kind: Kind::HeapLock, queue: UNKNOWN, fence: self.ask, completed: self.taken,
            graphics: self.heap as u64, lists: self.path, ..Event::default()
        });
    }
}

// One Present payload. Triangles and engine frame are the audit's actual
// values. Other fields count work on all threads between meter snapshots.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Count {
    Build, Refit, Rehydrate, Clone, Compact, Instances, RtBytes,
    Heaps, HeapBytes, Resources, ResourceBytes, DescriptorHeaps, DescriptorHeapBytes,
    HostHeaps, HostHeapBytes, HostCommitted, HostCommittedBytes,
}

pub(super) const COUNTS: usize = Count::HostCommittedBytes as usize + 1;
static TOTALS: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static ENGINE: AtomicU64 = AtomicU64::new(0);
static TRIANGLES: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
pub(crate) fn count(kind: Count, n: u64) {
    counts(|| [(kind, n)]);
}

#[inline(always)]
pub(crate) fn counts<const N: usize>(make: impl FnOnce() -> [(Count, u64); N]) {
    if on() {
        for (kind, n) in make() {
            TOTALS[kind as usize].fetch_add(n, Relaxed);
        }
    }
}

// One disabled branch, including the classification and size lookup.
#[inline(always)]
pub(crate) fn structure(make: impl FnOnce() -> (Site, Count, u64, u64)) -> Option<Hook> {
    if !on() { return None; }
    let (site, kind, bytes, instances) = make();
    let span = hook(site);
    TOTALS[kind as usize].fetch_add(1, Relaxed);
    TOTALS[Count::RtBytes as usize].fetch_add(bytes, Relaxed);
    if instances != 0 {
        TOTALS[Count::Instances as usize].fetch_add(instances, Relaxed);
    }
    Some(span)
}

#[inline]
pub(crate) fn audit(frame: impl FnOnce() -> u64, triangles: u64) {
    if on() {
        ENGINE.store(frame(), Relaxed);
        TRIANGLES.store(triangles, Relaxed);
    }
}

pub(super) fn meter(frame: u64) -> Event {
    let counts: [u64; COUNTS] = std::array::from_fn(|i| TOTALS[i].swap(0, Relaxed));
    let mut e = Event {
        kind: Kind::Present, queue: UNKNOWN, present: frame as u32,
        completed: ENGINE.load(Relaxed), fence: TRIANGLES.load(Relaxed), ..Event::default()
    };
    if REC.trigger.load(SeqCst) != 0 {
        if let Some(token) = REC.ring.blocks.get().unwrap().put(&counts) {
            e.graphics = token;
        } else {
            REC.ring.dropped.fetch_add(1, Relaxed);
        }
    }
    e
}
