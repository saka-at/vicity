//! Lab-only phone timeline. All timestamps, including the ones read under
//! LINE and the guest fence lock, use raw QPC. The writer never calls into
//! the engine. Normal exit attempts a final drain. A busy writer, open wait,
//! unpublished reservation or forced exit may still lose the tail. See #114.

use std::cell::UnsafeCell;
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufWriter, Write};
use std::mem::MaybeUninit;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::*;

const CAPACITY: usize = 65536;
const MAX_ROWS: u64 = 1 << 22;
const WHY: u8 = crate::host::WHY_FENCE as u8;
const UNKNOWN: i8 = -1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    #[default]
    Entry,
    PresentWait,
    BeforePresent,
    BeforeReady,
    BeforeTimeout,
    EventRegister,
    EventArmed,
    EventReady,
    ValueWait,
    ValueWoke,
    ValueFailed,
    SubmissionWait,
    Settle,
    Settled,
    SubmittedLock,
    LineLock,
    RelayWait,
    LineAgain,
    RelayReturn,
    RegistryLock,
    WaitersLock,
    Checked,
    UnregisterLock,
    Wake,
    Failed,
    Submit,
    Flight,
    Issue,
    Defer,
    Observed,
    CardBegin,
    CardEnd,
    CardFailed,
    LandBegin,
    LandEnd,
    LandWrite,
    RelayThread,
    LanderThread,
    HelperThread,
    ValueThread,
    Anchor,
    RelaySignal,
    Publish,
    Present,
    Loss,
    Limit,
}

// Target on Submit / Flight is the queue's host fence value. A null-event
// Entry has no queue argument. The writer joins it to Issue via Publish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
struct Event {
    qpc: u64,
    fence: u64,
    target: u64,
    completed: u64,
    graphics: u64,
    compute: u64,
    lists: u32,
    present: u32,
    tid: u32,
    kind: Kind,
    queue: i8,
    why: u8,
}

const _: () = assert!(size_of::<Event>() == 64);

struct Slot {
    ready: AtomicBool,
    event: UnsafeCell<MaybeUninit<Event>>,
}

// SAFETY: only the successful head claimant writes this slot. A consumer
// takes it after ready (release/acquire), and only one consumer can claim
// the read. No reuse until tail advances (release/acquire).
unsafe impl Sync for Slot {}

struct Ring<const N: usize> {
    reading: AtomicBool,
    head: AtomicU64,
    tail: AtomicU64,
    dropped: AtomicU64,
    slots: [Slot; N],
}

impl<const N: usize> Ring<N> {
    const fn new() -> Self {
        Self {
            reading: AtomicBool::new(false),
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            slots: [const { Slot {
                ready: AtomicBool::new(false),
                event: UnsafeCell::new(MaybeUninit::uninit()),
            } }; N],
        }
    }

    fn push(&self, event: Event) {
        let mut pos = self.head.load(Relaxed);
        loop {
            let tail = self.tail.load(Acquire);
            // A stale local head can lag a concurrent drain. In that case
            // the CAS below must fail and refresh it.
            if pos.saturating_sub(tail) >= N as u64 {
                self.dropped.fetch_add(1, Relaxed);
                return;
            }
            match self.head.compare_exchange_weak(pos, pos + 1, Relaxed, Relaxed) {
                Ok(_) => break,
                Err(now) => pos = now,
            }
        }
        let slot = &self.slots[pos as usize % N];
        // SAFETY: unique reservation, not yet published (see Slot).
        unsafe { (*slot.event.get()).write(event) };
        slot.ready.store(true, Release);
    }

    // Never pass a reserved slot whose writer has not published it yet.
    fn pop(&self) -> Option<(u64, Event)> {
        if self.reading.swap(true, Acquire) {
            return None;
        }
        let pos = self.tail.load(Relaxed);
        let slot = &self.slots[pos as usize % N];
        if !slot.ready.load(Acquire) {
            self.reading.store(false, Release);
            return None;
        }
        // SAFETY: the single reader holds this slot until the tail store.
        let event = unsafe { (*slot.event.get()).assume_init_read() };
        slot.ready.store(false, Relaxed);
        self.tail.store(pos + 1, Release);
        self.reading.store(false, Release);
        Some((pos, event))
    }
}

static RING: Ring<CAPACITY> = Ring::new();
static ON: AtomicBool = AtomicBool::new(false);
static ONE_QUEUE: AtomicBool = AtomicBool::new(false);
static PRESENT: AtomicU32 = AtomicU32::new(0);

fn now() -> u64 {
    let mut ticks = 0;
    // SAFETY: a writable counter.
    unsafe { QueryPerformanceCounter(&mut ticks) };
    ticks as u64
}

#[inline(always)]
fn record<const N: usize>(enabled: &AtomicBool, ring: &Ring<N>, make: impl FnOnce() -> Event) {
    if enabled.load(Relaxed) {
        let qpc = now();
        let mut event = make();
        event.qpc = qpc;
        // SAFETY: plain query, does not initialize Rust thread state.
        event.tid = unsafe { GetCurrentThreadId() };
        if event.kind == Kind::Present {
            PRESENT.store(event.present, Relaxed);
        } else {
            event.present = PRESENT.load(Relaxed);
        }
        ring.push(event);
    }
}

#[inline(always)]
fn emit(make: impl FnOnce() -> Event) {
    record(&ON, &RING, make);
}

fn wait(kind: Kind) -> Event {
    Event { kind, queue: UNKNOWN, why: WHY, ..Event::default() }
}

#[inline]
pub(crate) fn entry(fence: usize, target: u64, completed: u64, address: impl FnOnce() -> u64) {
    emit(|| Event { fence: fence as u64, target, completed, graphics: address(), ..wait(Kind::Entry) });
}

#[inline]
pub(crate) fn present_wait() {
    emit(|| wait(Kind::PresentWait));
}

#[inline]
pub(crate) fn stage(why: usize, kind: Kind) {
    emit(|| Event { why: why as u8, ..wait(kind) });
}

#[inline]
pub(crate) fn mark(kind: Kind) {
    emit(|| Event { kind, queue: UNKNOWN, ..Event::default() });
}

#[inline]
pub(crate) fn before_end(ready: bool) {
    emit(|| Event {
        kind: if ready { Kind::BeforeReady } else { Kind::BeforeTimeout },
        queue: UNKNOWN, ..Event::default()
    });
}

#[inline]
pub(crate) fn register(fence: usize, target: u64, handle: usize) {
    emit(|| Event { fence: fence as u64, target, graphics: handle as u64, ..wait(Kind::EventRegister) });
}

#[inline]
pub(crate) fn registered(completed: u64, ready: bool) {
    emit(|| Event { completed, ..wait(if ready { Kind::EventReady } else { Kind::EventArmed }) });
}

#[inline]
pub(crate) fn value_wait(address: usize, seen: u64, ms: u32) {
    emit(|| Event { fence: address as u64, completed: seen, lists: ms, ..wait(Kind::ValueWait) });
}

#[inline]
pub(crate) fn value_end(woke: bool) {
    emit(|| wait(if woke { Kind::ValueWoke } else { Kind::ValueFailed }));
}

#[inline]
pub(crate) fn card_begin(queue: usize, target: u64) {
    emit(|| Event { kind: Kind::CardBegin, queue: queue as i8, target, ..Event::default() });
}

#[inline]
pub(crate) fn card_end(queue: usize, target: u64, armed: impl FnOnce() -> bool) {
    emit(|| Event {
        kind: if armed() { Kind::CardEnd } else { Kind::CardFailed },
        queue: queue as i8, target, ..Event::default()
    });
}

#[inline]
pub(crate) fn landed_write(at: usize, bytes: usize) {
    emit(|| Event { kind: Kind::LandWrite, queue: UNKNOWN, fence: at as u64, lists: bytes as u32, ..Event::default() });
}

#[inline]
pub(crate) fn checked(completed: u64) {
    emit(|| Event { completed, ..wait(Kind::Checked) });
}

#[inline]
pub(crate) fn wake(reached: bool) {
    emit(|| wait(if reached { Kind::Wake } else { Kind::Failed }));
}

#[inline]
pub(crate) fn submit(queue: usize, info: impl FnOnce() -> (u64, usize)) {
    emit(|| {
        let (target, lists) = info();
        Event { kind: Kind::Submit, queue: queue as i8, target, lists: lists as u32, ..Event::default() }
    });
}

#[inline]
pub(crate) fn flight(queue: usize, target: u64) {
    emit(|| Event { kind: Kind::Flight, queue: queue as i8, target, ..Event::default() });
}

#[inline]
pub(crate) fn issue(info: impl FnOnce() -> (u32, usize, u64)) {
    emit(|| {
        let (kind, fence, target) = info();
        // Mirror queues::for_kind without running a lazy initializer.
        let queue = i8::from(kind == 2 && !ONE_QUEUE.load(Relaxed));
        Event { kind: Kind::Issue, queue, fence: fence as u64, target, ..Event::default() }
    });
}

#[inline]
pub(crate) fn defer(fence: usize, target: u64) {
    emit(|| Event { kind: Kind::Defer, queue: UNKNOWN, fence: fence as u64, target, ..Event::default() });
}

#[inline]
pub(crate) fn observed([graphics, compute]: [u64; 2]) {
    emit(|| Event { kind: Kind::Observed, queue: UNKNOWN, graphics, compute, ..Event::default() });
}

#[inline]
pub(crate) fn relay_signal(fence: usize, target: u64) {
    emit(|| Event { kind: Kind::RelaySignal, queue: UNKNOWN, fence: fence as u64, target, ..Event::default() });
}

#[inline]
pub(crate) fn publish(fence: usize, target: u64) {
    emit(|| Event { kind: Kind::Publish, queue: UNKNOWN, fence: fence as u64, target, ..Event::default() });
}

#[inline]
pub(crate) fn present(frame: u64) {
    emit(|| Event { kind: Kind::Present, queue: UNKNOWN, present: frame as u32, ..Event::default() });
}

const HEADER: &str = "seq,qpc,hz,event,tid,present,why,queue,fence,target,completed,graphics,compute,lists,threshold_ms,dropped\n";

type Bracket = Vec<(u64, Event)>;

struct Writer<W> {
    out: W,
    hz: u64,
    ms: u64,
    rows: u64,
    dropped: u64,
    pending: BTreeMap<u32, Vec<Bracket>>,
    buffered: usize,
    flights: [u64; 2],
    issuing: BTreeMap<u32, Event>,
    deferred: VecDeque<Event>,
}

impl<W: Write> Writer<W> {
    fn new(mut out: W, hz: u64, ms: u64) -> io::Result<Self> {
        out.write_all(HEADER.as_bytes())?;
        let mut writer = Self {
            out, hz, ms, rows: 0, dropped: 0, pending: BTreeMap::new(), buffered: 0,
            flights: [0; 2], issuing: BTreeMap::new(), deferred: VecDeque::new(),
        };
        // One clock pair before enabling producers. Anchor is outside ring sequence space.
        let qpc = now();
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        writer.row(u64::MAX, Event {
            kind: Kind::Anchor, queue: UNKNOWN, qpc, target: unix.as_millis() as u64, ..Event::default()
        })?;
        writer.out.flush()?;
        Ok(writer)
    }

    fn row(&mut self, seq: u64, mut e: Event) -> io::Result<()> {
        if self.rows == MAX_ROWS {
            return Ok(());
        }
        self.rows += 1;
        if self.rows == MAX_ROWS {
            e.kind = Kind::Limit;
        }
        writeln!(self.out, "{seq},{},{},{:?},{},{},{},{},{},{},{},{},{},{},{},{}",
            e.qpc, self.hz, e.kind, e.tid, e.present, e.why, e.queue, e.fence, e.target,
            e.completed, e.graphics, e.compute, e.lists, self.ms, self.dropped)
    }

    // Only the writer filters waits. The relay can publish on a different
    // thread between any two stages. Preserve original sequence numbers.
    fn event(&mut self, seq: u64, mut e: Event) -> io::Result<()> {
        // Once the FIFO history has a hole, even identical future targets
        // can refer to different signals. Preserve raw rows only.
        if self.dropped != 0 {
            return self.row(seq, e);
        }
        // Flight, Defer and LineLock are recorded under LINE. The latest
        // flight on *each* FIFO is a prerequisite, even when the relay
        // has already taken that flight out of the line for landing.
        let matches = |s: &Event| s.fence == e.fence && s.target == e.target;
        match e.kind {
            Kind::Flight => self.flights[e.queue as usize] = e.target,
            Kind::Issue => {
                [e.graphics, e.compute] = self.flights;
                self.issuing.insert(e.tid, e);
            }
            Kind::Defer => {
                [e.graphics, e.compute] = self.flights;
                if let Some(issue) = self.issuing.remove(&e.tid).filter(matches) {
                    e.queue = issue.queue;
                }
                self.deferred.push_back(e);
            }
            Kind::RelaySignal => {
                if self.deferred.front().is_some_and(matches) {
                    self.issuing.insert(e.tid, self.deferred.pop_front().unwrap());
                } else {
                    self.deferred.clear();
                    self.issuing.remove(&e.tid);
                }
            }
            Kind::Publish => {
                if let Some(signal) = self.issuing.remove(&e.tid).filter(matches) {
                    (e.queue, e.graphics, e.compute) = (signal.queue, signal.graphics, signal.compute);
                }
                for stages in self.pending.values_mut().flatten() {
                    let entry = &mut stages[0].1;
                    if entry.kind == Kind::Entry && entry.fence == e.fence && entry.queue == UNKNOWN && e.target >= entry.target {
                        entry.queue = e.queue;
                    }
                }
            }
            Kind::LineLock => [e.graphics, e.compute] = self.flights,
            _ => {}
        }
        // A before_present poll can itself settle. For WHY_FENCE the
        // submission and LINE stages already belong to Entry/PresentWait.
        use Kind::*;
        let separate = e.why != WHY;
        let opens = matches!(e.kind, Entry | PresentWait | BeforePresent | EventRegister | ValueWait)
            || separate && matches!(e.kind, SubmissionWait | Settle);
        let closes = matches!(e.kind, Wake | Failed | BeforeReady | BeforeTimeout | EventReady | EventArmed | ValueWoke | ValueFailed)
            || separate && matches!(e.kind, SubmittedLock | Settled);
        if opens {
            self.pending.entry(e.tid).or_default().push(vec![(seq, e)]);
            self.buffered += 1;
            return Ok(());
        }
        if !closes && !matches!(e.kind, SubmittedLock | SubmissionWait | Settle | Settled | LineLock |
            RelayWait | LineAgain | RelayReturn | RegistryLock | WaitersLock | Checked | UnregisterLock)
        {
            return self.row(seq, e);
        }
        let Some(stack) = self.pending.get_mut(&e.tid) else { return self.row(seq, e) };
        let events = stack.last_mut().unwrap();
        events.push((seq, e));
        self.buffered += 1;
        if closes {
            let events = stack.pop().unwrap();
            if stack.is_empty() {
                self.pending.remove(&e.tid);
            }
            self.buffered -= events.len();
            let ticks = e.qpc.saturating_sub(events[0].1.qpc);
            if u128::from(ticks) * 1000 >= u128::from(self.ms) * u128::from(self.hz) {
                for (id, stage) in events {
                    self.row(id, stage)?;
                }
            }
        }
        Ok(())
    }

    fn check_loss<const N: usize>(&mut self, ring: &Ring<N>, seq: u64) -> io::Result<()> {
        let lost = ring.dropped.load(Relaxed);
        if lost != self.dropped {
            self.dropped = lost;
            self.pending.clear();
            self.issuing.clear();
            self.deferred.clear();
            self.buffered = 0;
            // Detection time, not the instant of overflow. seq..target
            // bounds the queued reservations at detection.
            self.row(seq, Event {
                kind: Kind::Loss, qpc: now(), queue: UNKNOWN, target: ring.head.load(Relaxed), ..Event::default()
            })?;
        }
        Ok(())
    }

    fn drain<const N: usize>(&mut self, ring: &Ring<N>) -> io::Result<()> {
        for _ in 0..N {
            let Some((seq, e)) = ring.pop() else { break };
            // Check after acquiring each slot, before a possible stale join.
            self.check_loss(ring, seq)?;
            self.event(seq, e)?;
            let held = self.buffered + self.issuing.len() + self.deferred.len();
            if held >= CAPACITY {
                ring.dropped.fetch_add(held as u64, Relaxed);
            }
            if self.rows == MAX_ROWS {
                break;
            }
        }
        self.check_loss(ring, ring.tail.load(Relaxed))?;
        self.out.flush()
    }
}

type Output = Writer<BufWriter<std::fs::File>>;
static OUTPUT: Mutex<Option<Output>> = Mutex::new(None);

// A low-priority callback on the existing Windows process pool. Never
// change any engine thread's priority, wake it, or wait for another drain.
unsafe extern "system" fn flush(_: PTP_CALLBACK_INSTANCE, _: *mut std::ffi::c_void, timer: PTP_TIMER) {
    let Ok(mut output) = OUTPUT.try_lock() else { return };
    let Some(writer) = output.as_mut() else { return };
    let result = writer.drain(&RING);
    if result.is_err() || writer.rows == MAX_ROWS {
        ON.store(false, Relaxed);
        // SAFETY: disarm this timer. Already queued callbacks find None.
        unsafe { SetThreadpoolTimer(timer, std::ptr::null(), 0, 0) };
        *output = None;
        if let Err(error) = result {
            tracing::warn!(%error, "phone tail CSV stopped early");
        }
    }
}

/// Only on ordinary return or orderly title shutdown before process exit.
/// Never wait for a busy callback or an unpublished reservation. No crash,
/// loader, thread-freeze or process-detach hooks.
pub fn finish_phone_tail() {
    if !ON.load(Relaxed) {
        return;
    }
    ON.store(false, Relaxed);
    let Ok(mut output) = OUTPUT.try_lock() else { return };
    if let Some(mut writer) = output.take() {
        if let Err(error) = writer.drain(&RING) {
            tracing::warn!(%error, "phone tail final drain failed");
        }
    }
}

fn path() -> PathBuf {
    // gate.ps1 passes <run>/input-live.txt even with pictures disabled.
    if let Some(file) = std::env::var_os("VICITY_INPUT_LIVE").filter(|v| !v.is_empty()) {
        return PathBuf::from(file).with_file_name("phone-tail.csv");
    }
    let logs = PathBuf::from("logs");
    if logs.is_dir() { logs.join("phone-tail.csv") } else { "phone-tail.csv".into() }
}

/// Once, at host creation, before submissions. No loader or freeze hooks.
pub(crate) fn start() {
    if !std::env::var_os("VICITY_PHONE_TAIL").is_some_and(|s| s == "1") {
        return;
    }
    let ms = std::env::var("VICITY_PHONE_TAIL_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut hz = 0;
    // SAFETY: writable frequency and a zeroed callback environment with
    // the default pool and no cleanup group. The timer lives for the run.
    unsafe {
        QueryPerformanceFrequency(&mut hz);
        let mut env = TP_CALLBACK_ENVIRON_V3::default();
        env.Version = 3;
        env.Size = size_of_val(&env) as u32;
        env.CallbackPriority = TP_CALLBACK_PRIORITY_LOW;
        let timer = CreateThreadpoolTimer(Some(flush), std::ptr::null_mut(), &env);
        if timer == 0 || hz <= 0 {
            tracing::warn!("phone tail disabled, no pool timer or QPC");
            return;
        }
        let file = path();
        let writer = std::fs::File::create(&file).and_then(|f| Writer::new(BufWriter::new(f), hz as u64, ms));
        let Ok(writer) = writer else {
            CloseThreadpoolTimer(timer);
            tracing::warn!(path = %file.display(), "phone tail disabled, cannot open CSV");
            return;
        };
        *OUTPUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(writer);
        ONE_QUEUE.store(std::env::var_os("VICITY_ONE_QUEUE").is_some_and(|v| v == "1"), Relaxed);
        ON.store(true, Relaxed);
        let due = windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: (-1_000_000_i32) as u32, dwHighDateTime: u32::MAX };
        SetThreadpoolTimer(timer, &due, 100, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(target: u64) -> Event {
        Event { kind: Kind::Submit, qpc: target + 1, target, ..Event::default() }
    }

    #[test]
    fn wraps_without_overwriting_unread_slots() {
        let ring = Ring::<3>::new();
        for n in 0..15 {
            ring.push(sample(n));
            if n % 3 == 2 {
                ring.push(sample(99));
                for k in n - 2..=n {
                    assert_eq!(ring.pop(), Some((k, sample(k))));
                }
                assert_eq!(ring.pop(), None);
            }
        }
        assert_eq!(ring.dropped.load(Relaxed), 5);
    }

    #[test]
    fn disabled_sites_do_not_even_read_arguments() {
        let ring = Ring::<2>::new();
        let off = AtomicBool::new(false);
        record(&off, &ring, || panic!("disabled"));
        assert_eq!(ring.head.load(Relaxed), 0);
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn csv_round_trip_and_threshold_across_drains() {
        let ring = Ring::<5>::new();
        let mut writer = Writer::new(Vec::new(), 10_000_000, 20).unwrap();
        for (i, elapsed) in [199_999, 200_000].into_iter().enumerate() {
            let start = 1_000_000 * (i as u64 + 1);
            ring.push(Event { qpc: start, target: u64::MAX, fence: 42, tid: 9, ..wait(Kind::Entry) });
            writer.drain(&ring).unwrap();
            ring.push(Event { qpc: start + elapsed, tid: 9, ..wait(Kind::Wake) });
            writer.drain(&ring).unwrap();
        }
        let csv = String::from_utf8(writer.out).unwrap();
        let mut lines = csv.lines();
        let fields = lines.next().unwrap().split(',');
        assert!(lines.next().unwrap().contains(",Anchor,"));
        let row: BTreeMap<_, _> = fields.zip(lines.next().unwrap().split(',')).collect();
        assert_eq!(row.len(), 16);
        assert_eq!(row["seq"], "2");
        assert_eq!(row["event"], "Entry");
        assert_eq!(row["qpc"].parse::<u64>(), Ok(2_000_000));
        assert_eq!(row["target"].parse::<u64>(), Ok(u64::MAX));
        assert_eq!((row["tid"], row["fence"], row["why"]), ("9", "42", "10"));
        assert!(lines.next().unwrap().contains(",Wake,"));
        assert_eq!(lines.next(), None);
    }

    #[test]
    fn deferred_publication_uses_both_earlier_flights_and_the_issuing_queue() {
        let mut writer = Writer::new(Vec::new(), 1000, 0).unwrap();
        let signal = Event { fence: 15, target: 12, tid: 4, queue: UNKNOWN, ..Event::default() };
        let events = [
            Event { kind: Kind::Flight, queue: 0, target: 93, ..Event::default() },
            Event { kind: Kind::Flight, queue: 1, target: 64, ..Event::default() },
            Event { kind: Kind::Issue, queue: 1, ..signal },
            Event { kind: Kind::Defer, ..signal },
            Event { tid: 9, fence: 15, target: 11, ..wait(Kind::Entry) },
            Event { kind: Kind::Flight, queue: 0, target: 94, ..Event::default() },
            Event { kind: Kind::RelaySignal, tid: 7, ..signal },
            Event { kind: Kind::Publish, tid: 7, ..signal },
            Event { tid: 9, ..wait(Kind::Wake) },
        ];
        for (i, event) in events.into_iter().enumerate() {
            writer.event(i as u64, event).unwrap();
        }
        let csv = String::from_utf8(writer.out).unwrap();
        assert!(csv.contains(",Publish,7,0,0,1,15,12,0,93,64,"));
        assert!(csv.contains(",Entry,9,0,10,1,15,11,"));
    }

    #[test]
    fn reports_loss_and_stops_at_the_row_budget() {
        let ring = Ring::<1>::new();
        let mut writer = Writer::new(Vec::new(), 1000, 20).unwrap();
        ring.push(sample(1));
        ring.push(sample(2));
        writer.drain(&ring).unwrap();
        writer.rows = MAX_ROWS - 1;
        writer.row(2, sample(3)).unwrap();
        writer.row(3, sample(4)).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        assert_eq!(csv.lines().count(), 5);
        assert!(csv.lines().nth(2).unwrap().contains(",Loss,"));
        assert!(csv.lines().last().unwrap().contains(",Limit,"));
    }

    #[test]
    fn anchor_includes_both_clocks_and_threshold() {
        let before = now();
        let writer = Writer::new(Vec::new(), 1000, 7).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        let row: Vec<_> = csv.lines().nth(1).unwrap().split(',').collect();
        assert_eq!(csv.lines().count(), 2);
        assert!((before..=now()).contains(&row[1].parse().unwrap()));
        assert_eq!((row[2], row[3], row[14]), ("1000", "Anchor", "7"));
        assert!(row[9].parse::<u64>().unwrap() > 1_600_000_000_000);
    }

    #[test]
    fn nested_poll_settles_and_relay_events_survive_filtering() {
        use Kind::*;
        let mut writer = Writer::new(Vec::new(), 1000, 1).unwrap();
        let kinds = [BeforePresent, SubmissionWait, SubmittedLock, Settle, LineLock, RelayWait,
            CardBegin, CardEnd, Observed, LandBegin, LandWrite, LandEnd, LineAgain, Settled,
            BeforeReady, EventRegister, EventArmed, ValueWait, ValueFailed];
        for (i, kind) in kinds.into_iter().enumerate() {
            writer.event(i as u64, Event { kind, why: 4, qpc: i as u64, ..Event::default() }).unwrap();
        }
        assert_eq!(writer.buffered, 0);
        let csv = String::from_utf8(writer.out).unwrap();
        for kind in kinds {
            assert!(csv.contains(&format!(",{kind:?},")));
        }
    }

    #[test]
    fn overflow_poisons_pending_brackets_and_even_matching_signals() {
        use Kind::*;
        let ring = Ring::<3>::new();
        let mut writer = Writer::new(Vec::new(), 1000, 0).unwrap();
        let signal = Event { fence: 7, target: 12, queue: UNKNOWN, ..Event::default() };
        ring.push(Event { kind: Issue, queue: 1, ..signal });
        ring.push(Event { kind: Defer, ..signal });
        ring.push(Event { tid: 2, ..wait(Entry) });
        writer.drain(&ring).unwrap();
        ring.push(Event { kind: RelaySignal, ..signal });
        ring.push(Event { kind: Publish, ..signal });
        ring.push(Event { tid: 2, ..wait(Wake) });
        ring.push(sample(99));
        writer.drain(&ring).unwrap();
        assert!(writer.pending.is_empty() && writer.deferred.is_empty());
        let csv = String::from_utf8(writer.out).unwrap();
        assert!(!csv.contains(",Entry,"));
        assert!(csv.contains(",Publish,0,0,0,-1,"));
        assert!(csv.find(",Loss,").unwrap() < csv.find(",Wake,").unwrap());
    }

    #[test]
    fn concurrent_producers_keep_every_event_below_capacity() {
        let ring = Ring::<4096>::new();
        std::thread::scope(|scope| {
            let ring = &ring;
            for i in 0..8 {
                scope.spawn(move || {
                    for j in 0..500 {
                        ring.push(sample(i * 500 + j));
                    }
                });
            }
        });
        let mut seen = Vec::new();
        while let Some((_, e)) = ring.pop() {
            assert_eq!(e, sample(e.target));
            seen.push(e.target);
        }
        seen.sort_unstable();
        assert_eq!(seen, (0..4000).collect::<Vec<_>>());
        assert_eq!(ring.dropped.load(Relaxed), 0);
    }
}
