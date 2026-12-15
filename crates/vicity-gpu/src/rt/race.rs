//! Diagnostics (S3): the order in which the card runs the title's structure builds and the
//! dispatches that trace them, and the instance descriptions a large top level's build reads,
//! as the card has them when the build runs.
//!
//! **Order.** Each build and each binding of a host top level to a dispatch ([`super::structure`])
//! is an event with the order it was recorded in ([`REC`]) and the order its list was submitted in
//! ([`SEQ`]: taken at the list's submission-time steps, which run list by list in the order the
//! lists run on their queue). Sorted by (submission, record), the events are in the order the card
//! runs them on that queue. The last [`RING`] events are kept; at a page fault they are read for
//! traces that run while a build of their top level is not behind them, top levels built over
//! bottom levels not yet built, and bottom levels built again between a top level's build and a
//! trace of it, and written to a file beside the temp folder's other files for a second reading.
//!
//! **Read-back.** A top level of [`LARGE`] instances or more has its instance descriptions (the
//! buffer its build reads, as the layer's instance pass wrote it) copied out on the list, right
//! before the build; once the list is reset ([`Check`]'s drop: after it ran) they are checked
//! against the bottom levels that were alive when the top level was recorded, and against the
//! title's descriptions as the call read them.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use crate::host::{HostList, host, transition};

/// Top levels of this many instances or more are read back.
const LARGE: u32 = 1000;

/// Events kept.
const RING: usize = 60_000;

/// The submission order: each list with an event takes the next number at its submission.
static SEQ: AtomicU64 = AtomicU64::new(1);
/// The record order of events.
static REC: AtomicU64 = AtomicU64::new(1);

enum Kind {
    Bottom,
    Top { count: u32, flags: u32, scratch: u64, instances: u64, named: Option<Arc<Vec<u64>>> },
    Trace { hash: u64, view: u32 },
    Mark(&'static str),
}

struct Event {
    rec: u64,
    frame: u64,
    /// The structure's host address (a trace: the top level bound).
    gpu: u64,
    kind: Kind,
    /// The list's address, its id and its submission number (0 until submitted; a mark's is the
    /// next number at the mark).
    list: (usize, u64),
    seq: Arc<AtomicU64>,
}

static EVENTS: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());

/// Each list's submission slot since its last reset (by address: its id and the slot).
static SLOTS: Mutex<Option<HashMap<usize, (u64, Arc<AtomicU64>)>>> = Mutex::new(None);

fn slot(l: &HostList) -> ((usize, u64), Arc<AtomicU64>) {
    let key = std::ptr::from_ref(l) as usize;
    let id = l.id();
    let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let slots = slots.get_or_insert_with(HashMap::new);
    if let Some((was, s)) = slots.get(&key)
        && *was == id
    {
        return ((key, id), s.clone());
    }
    let s = Arc::new(AtomicU64::new(0));
    slots.insert(key, (id, s.clone()));
    let taken = s.clone();
    // (run at the list's submission, in the order the lists run)
    l.defer_host(move || {
        if taken.load(Ordering::Relaxed) == 0 {
            taken.store(SEQ.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
        }
    });
    ((key, id), s)
}

fn push(e: Event) {
    let mut events = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    if events.len() >= RING {
        events.pop_front();
    }
    events.push_back(e);
}

/// A build recorded on `l` into `gpu`.
#[allow(clippy::too_many_arguments)]
pub(super) fn build(
    l: &HostList,
    gpu: u64,
    top: bool,
    count: u32,
    flags: u32,
    scratch: u64,
    instances: u64,
    named: Option<Arc<Vec<u64>>>,
) {
    let (list, seq) = slot(l);
    let kind = if top { Kind::Top { count, flags, scratch, instances, named } } else { Kind::Bottom };
    push(Event { rec: REC.fetch_add(1, Ordering::Relaxed), frame: crate::frame::current(), gpu, kind, list, seq });
}

/// Top level `gpu` bound to a dispatch of program `hash` recorded on `l`.
pub(super) fn trace(l: &HostList, hash: &str, view: u32, gpu: u64) {
    let hash = u64::from_str_radix(hash, 16).unwrap_or(0);
    let (list, seq) = slot(l);
    push(Event {
        rec: REC.fetch_add(1, Ordering::Relaxed),
        frame: crate::frame::current(),
        gpu,
        kind: Kind::Trace { hash, view },
        list,
        seq,
    });
}

/// A title event (`crate::host::title_event`): placed before every list submitted after it.
pub(crate) fn mark(what: &'static str) {
    let seq = Arc::new(AtomicU64::new(SEQ.load(Ordering::Relaxed)));
    push(Event { rec: REC.fetch_add(1, Ordering::Relaxed), frame: crate::frame::current(), gpu: 0, kind: Kind::Mark(what), list: (0, 0), seq });
}

/// The bottom levels named by `described` (the title's descriptions) through `table` (title,
/// host pairs, sorted by title), sorted, once each.
pub(super) fn named(described: &[[u32; 16]], table: &[u64]) -> Vec<u64> {
    let mut v: Vec<u64> = described.iter().filter_map(|d| lookup(table, u64::from(d[14]) | u64::from(d[15]) << 32)).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The host address `table` (title, host pairs sorted by title) gives title address `title`.
fn lookup(table: &[u64], title: u64) -> Option<u64> {
    if title == 0 {
        return None;
    }
    let entries = table.len() / 2;
    let (mut lo, mut hi) = (0, entries);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if table[2 * mid] < title {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    (lo < entries && table[2 * lo] == title).then(|| table[2 * lo + 1])
}

// ---- the read-back ----

const SENTINEL: u32 = 0xA5A5_A5A5;

/// Read-back counts since the start.
static R: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
const R_CHECKS: usize = 0;
const R_NOT_RUN: usize = 1;
const R_INSTANCES: usize = 2;
const R_NON_FINITE: usize = 3;
const R_HUGE: usize = 4;
const R_NULL_MASKED: usize = 5;
const R_NOT_IN_TABLE: usize = 6;
const R_UNALIGNED: usize = 7;
const R_CHANGED_TRANSFORM: usize = 8;
const R_CHANGED_BOTTOM: usize = 9;
const R_NULL: usize = 10;
const R_BAD_CHECKS: usize = 11;

/// One large top level's instance descriptions read back, checked when the list is reset.
struct Check {
    buffer: ID3D12Resource,
    count: u32,
    dest: u64,
    frame: u64,
    described: Vec<[u32; 16]>,
    table: Arc<super::Live>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Check {}

/// Records on `l` the copy of `out` (the instance descriptions of the top level at `dest`,
/// `count` of them, in the non-pixel shader resource state, written) into a read-back buffer,
/// checked once `l` is reset.
pub(super) fn read_back(l: &HostList, out: &ID3D12Resource, count: u32, dest: u64, described: &[[u32; 16]], table: Arc<super::Live>) {
    if count < LARGE {
        return;
    }
    let Some(host) = host() else { return };
    let bytes = u64::from(count) * 64;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a buffer.
    if unsafe { crate::longframe::create(desc.Width, || host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut made)) }
        .is_err()
    {
        return;
    }
    let Some(buffer) = made else { return };
    // The sentinel: still there when the list is reset without having run.
    // SAFETY: a mapped read-back buffer of at least 64 bytes.
    unsafe {
        let mut p: *mut std::ffi::c_void = std::ptr::null_mut();
        if buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut p)).is_err() || p.is_null() {
            return;
        }
        std::slice::from_raw_parts_mut(p.cast::<u32>(), 16).fill(SENTINEL);
        buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 64 }));
    }
    // SAFETY: an open list; `out` is written and in the non-pixel shader resource state.
    unsafe {
        l.list.ResourceBarrier(&[transition(out, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        l.list.CopyBufferRegion(&buffer, 0, out, 0, bytes);
        l.list.ResourceBarrier(&[transition(out, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
    }
    l.keep(&buffer);
    l.hold(Box::new(Check { buffer, count, dest, frame: crate::frame::current(), described: described.to_vec(), table }));
}

impl Drop for Check {
    fn drop(&mut self) {
        let bytes = u64::from(self.count) * 64;
        let mut p: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: the list is reset: the copy has run, or never will.
        if unsafe { self.buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: bytes as usize }), Some(&mut p)) }.is_err() || p.is_null() {
            return;
        }
        // SAFETY: `count` descriptions of 16 dwords, mapped.
        let got = unsafe { std::slice::from_raw_parts(p.cast::<[u32; 16]>(), self.count as usize) }.to_vec();
        // SAFETY: mapped above.
        unsafe { self.buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
        if got.first().is_some_and(|d| d.iter().all(|&w| w == SENTINEL)) {
            R[R_NOT_RUN].fetch_add(1, Ordering::Relaxed);
            return;
        }
        let table = &self.table.table;
        let mut hosts: Vec<u64> = table.iter().skip(1).step_by(2).copied().collect();
        hosts.sort_unstable();
        let mut c = [0u64; 12];
        let mut bad: Vec<String> = Vec::new();
        for (i, d) in got.iter().enumerate() {
            c[R_INSTANCES] += 1;
            let mut why: Vec<&str> = Vec::new();
            let t: Vec<f32> = d[..12].iter().map(|&w| f32::from_bits(w)).collect();
            if t.iter().any(|x| !x.is_finite()) {
                c[R_NON_FINITE] += 1;
                why.push("non-finite transform");
            } else if t.iter().any(|x| x.abs() > 1.0e7) {
                c[R_HUGE] += 1;
                why.push("transform over 1e7");
            }
            let blas = u64::from(d[14]) | u64::from(d[15]) << 32;
            if blas == 0 {
                c[R_NULL] += 1;
                if d[12] >> 24 != 0 {
                    c[R_NULL_MASKED] += 1;
                }
            } else {
                if hosts.binary_search(&blas).is_err() {
                    c[R_NOT_IN_TABLE] += 1;
                    why.push("bottom level not one alive at the record");
                }
                if blas % 256 != 0 {
                    c[R_UNALIGNED] += 1;
                    why.push("bottom level not on 256 bytes");
                }
            }
            if let Some(was) = self.described.get(i) {
                if was[..12] != d[..12] {
                    c[R_CHANGED_TRANSFORM] += 1;
                    why.push("transform not the call's");
                }
                let title = u64::from(was[14]) | u64::from(was[15]) << 32;
                let expected = lookup(table, title).unwrap_or(0);
                if expected != blas {
                    c[R_CHANGED_BOTTOM] += 1;
                    why.push("bottom level not the call's");
                }
            }
            if !why.is_empty() && bad.len() < 6 {
                bad.push(format!("instance {i}: {} (dwords {:08x?})", why.join(", "), d));
            }
        }
        R[R_CHECKS].fetch_add(1, Ordering::Relaxed);
        for (k, v) in c.iter().enumerate() {
            if *v != 0 {
                R[k].fetch_add(*v, Ordering::Relaxed);
            }
        }
        let anomalous = c[R_NON_FINITE] + c[R_HUGE] + c[R_NOT_IN_TABLE] + c[R_UNALIGNED] + c[R_CHANGED_TRANSFORM] + c[R_CHANGED_BOTTOM] > 0;
        if anomalous {
            let n = R[R_BAD_CHECKS].fetch_add(1, Ordering::Relaxed);
            if n < 30 {
                tracing::warn!(
                    "host ray tracing (S3 read-back): top level {:#x} of frame {} ({} instances): {}; first: {}",
                    self.dest,
                    self.frame,
                    self.count,
                    counts_text(&c),
                    bad.join(" | ")
                );
            }
        }
        if R[R_CHECKS].load(Ordering::Relaxed) % 600 == 1 {
            tracing::info!("host ray tracing (S3 read-back) since the start: {}", read_back_text());
        }
    }
}

fn counts_text(c: &[u64; 12]) -> String {
    format!(
        "instances {}, null bottom level {} (with a mask {}), non-finite transforms {}, transforms over 1e7 {}, \
         bottom levels not alive at the record {}, not on 256 bytes {}, transforms not the call's {}, bottom levels not the call's {}",
        c[R_INSTANCES],
        c[R_NULL],
        c[R_NULL_MASKED],
        c[R_NON_FINITE],
        c[R_HUGE],
        c[R_NOT_IN_TABLE],
        c[R_UNALIGNED],
        c[R_CHANGED_TRANSFORM],
        c[R_CHANGED_BOTTOM]
    )
}

fn read_back_text() -> String {
    let c: [u64; 12] = std::array::from_fn(|i| R[i].load(Ordering::Relaxed));
    format!(
        "{} builds checked ({} with something wrong, {} lists reset without running): {}",
        c[R_CHECKS],
        c[R_BAD_CHECKS],
        c[R_NOT_RUN],
        counts_text(&c)
    )
}

// ---- at a fault ----

/// Said by [`at_fault`] or [`at_hang`] already: a hang's report is said once a run, and not
/// after a fault's.
static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// At a page fault at `va`: the read-back's counts and the order of the events kept, read for
/// races (said), and the events written to a file.
pub(crate) fn at_fault(va: u64) {
    SAID.store(true, Ordering::Relaxed);
    order(Some(va));
}

/// At a hang (a wait for the card of 10 s) or a removal without a page fault's report: as
/// [`at_fault`], with no fault address, once a run.
pub(crate) fn at_hang() {
    if !SAID.swap(true, Ordering::Relaxed) {
        order(None);
    }
}

/// [`at_fault`] at `fault`, or at a hang (`None`).
fn order(fault: Option<u64>) {
    let at = fault.map_or_else(|| "at the hang".to_owned(), |va| format!("at the fault {va:#x}"));
    tracing::error!("host ray tracing (S3 read-back) {at}: {}", read_back_text());
    let mut events: Vec<(u64, u64, usize)> = Vec::new();
    let guard = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    for (i, e) in guard.iter().enumerate() {
        let s = e.seq.load(Ordering::Relaxed);
        events.push((if s == 0 { u64::MAX } else { s }, e.rec, i));
    }
    events.sort_unstable();
    let ev = |i: usize| &guard[i];
    // The card's order: walk it, with the newest build of each structure so far.
    let mut newest: HashMap<u64, usize> = HashMap::new();
    // Where in the card's order each bottom level's and each top level's newest build stand.
    let mut bottom_at: HashMap<u64, usize> = HashMap::new();
    let mut top_at: HashMap<u64, usize> = HashMap::new();
    let (mut traces, mut traced_unbuilt, mut traced_unsubmitted, mut stale_bottoms, mut rebuilt_between) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut said: Vec<String> = Vec::new();
    let mut unsubmitted_builds = 0u64;
    // In record order: each top level against the newest build recorded before it of each bottom level
    // it names (what its table had): that build must run before it on the card.
    {
        let mut by_rec: Vec<usize> = (0..guard.len()).collect();
        by_rec.sort_unstable_by_key(|&i| guard[i].rec);
        let mut recorded: HashMap<u64, usize> = HashMap::new();
        for &i in &by_rec {
            let e = ev(i);
            match &e.kind {
                Kind::Bottom => {
                    recorded.insert(e.gpu, i);
                }
                Kind::Top { named: Some(named), .. } => {
                    let top = e.seq.load(Ordering::Relaxed);
                    for g in named.iter() {
                        let Some(&b) = recorded.get(g) else { continue };
                        let bs = ev(b).seq.load(Ordering::Relaxed);
                        // (both in the list open at the fault: recorded in order, not a race)
                        let after = top != 0 && (bs == 0 || bs > top);
                        if after {
                            stale_bottoms += 1;
                            if said.len() < 40 {
                                said.push(format!(
                                    "top {:#x} (rec {}, seq {top}) names bottom {g:#x} whose newest build recorded before it (rec {}) runs after it (seq {bs})",
                                    e.gpu,
                                    e.rec,
                                    ev(b).rec
                                ));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for (at, &(seq, _, i)) in events.iter().enumerate() {
        let e = ev(i);
        match &e.kind {
            Kind::Bottom => {
                if seq == u64::MAX {
                    unsubmitted_builds += 1;
                }
                newest.insert(e.gpu, i);
                bottom_at.insert(e.gpu, at);
            }
            Kind::Top { .. } => {
                if seq == u64::MAX {
                    unsubmitted_builds += 1;
                }
                newest.insert(e.gpu, i);
                top_at.insert(e.gpu, at);
            }
            Kind::Trace { hash, view } => {
                traces += 1;
                if seq == u64::MAX {
                    traced_unsubmitted += 1;
                    continue;
                }
                match newest.get(&e.gpu) {
                    None => traced_unbuilt += 1,
                    Some(&b) => {
                        if let Kind::Top { named: Some(named), .. } = &ev(b).kind
                            && let Some(&built) = top_at.get(&e.gpu)
                        {
                            let again: Vec<&u64> = named.iter().filter(|g| bottom_at.get(g).is_some_and(|&b| b > built)).collect();
                            if !again.is_empty() {
                                rebuilt_between += 1;
                                if said.len() < 40 {
                                    said.push(format!(
                                        "trace {hash:016x} view {view} (seq {seq}, rec {}) of top {:#x} built at seq {} rec {}: {} of its bottom levels built again between, first {:#x}",
                                        e.rec,
                                        e.gpu,
                                        ev(b).seq.load(Ordering::Relaxed),
                                        ev(b).rec,
                                        again.len(),
                                        again[0]
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            Kind::Mark(_) => {}
        }
    }
    tracing::error!(
        "host ray tracing (S3 order) {at}: {} events kept, in the card's order: {traces} traces of a host top level \
         ({traced_unsubmitted} in lists not submitted, {traced_unbuilt} of a top level with no build in the ring); top levels naming a bottom level \
         whose newest build recorded before them runs after them {stale_bottoms}; traces with a bottom level of their top level built again between that \
         top level's build and the trace {rebuilt_between}; builds not submitted {unsubmitted_builds}",
        guard.len()
    );
    for s in &said {
        tracing::error!("host ray tracing (S3 order): {s}");
    }
    // The large top levels near the fault and the traces of them, the last 2 frames' worth, in the card's order.
    let last: Vec<&(u64, u64, usize)> = events.iter().rev().take(4000).collect();
    let mut lines: Vec<String> = Vec::new();
    for &&(seq, _, i) in last.iter().rev() {
        let e = ev(i);
        let text = line(e, seq, fault);
        if let Some(t) = text {
            lines.push(t);
        }
    }
    for l in lines.iter().rev().take(160).collect::<Vec<_>>().into_iter().rev() {
        tracing::error!("host ray tracing (S3 order), card order: {l}");
    }
    // Every event to a file, for a second reading.
    let path = std::env::temp_dir().join(format!("vicity-s3-order-{}.txt", std::process::id()));
    let mut text = String::with_capacity(guard.len() * 80);
    text.push_str(&match fault {
        Some(va) => format!("fault {va:#x}\n"),
        None => "hang\n".to_owned(),
    });
    for &(seq, _, i) in &events {
        let e = ev(i);
        let named = match &e.kind {
            Kind::Top { named: Some(n), .. } => n.iter().map(|g| format!("{g:x}")).collect::<Vec<_>>().join(","),
            _ => String::new(),
        };
        text.push_str(&format!("{}\t{named}\n", line_all(e, seq)));
    }
    match std::fs::write(&path, text) {
        Ok(()) => tracing::error!("host ray tracing (S3 order): every event written to {}", path.display()),
        Err(err) => tracing::error!("host ray tracing (S3 order): events not written to {}: {err}", path.display()),
    }
}

fn line_all(e: &Event, seq: u64) -> String {
    let seq = if seq == u64::MAX { "-".to_owned() } else { seq.to_string() };
    let what = match &e.kind {
        Kind::Bottom => "bottom".to_owned(),
        Kind::Top { count, flags, scratch, instances, .. } => {
            format!("top count={count} flags={flags:#x} scratch={scratch:#x} instances={instances:#x}")
        }
        Kind::Trace { hash, view } => format!("trace {hash:016x} view={view}"),
        Kind::Mark(m) => format!("mark {m}"),
    };
    format!("seq={seq}\trec={}\tframe={}\tlist={:#x}/{}\tgpu={:#x}\t{what}", e.rec, e.frame, e.list.0, e.list.1, e.gpu)
}

/// An event for the log near the fault (`None`: at a hang): top-level builds, traces, marks
/// (not bottom levels).
fn line(e: &Event, seq: u64, fault: Option<u64>) -> Option<String> {
    match &e.kind {
        Kind::Bottom => None,
        Kind::Top { .. } | Kind::Trace { .. } => Some(match fault {
            Some(va) => {
                let rel = va as i64 - e.gpu as i64;
                format!("{} (fault at {rel:+#x})", line_all(e, seq))
            }
            None => line_all(e, seq),
        }),
        Kind::Mark(_) => Some(line_all(e, seq)),
    }
}
