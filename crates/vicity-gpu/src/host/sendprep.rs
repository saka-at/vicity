//! `VICITY_SEND_AS_PREPARED` (off by default): the lists of one title
//! submission that run at once go to the host queue in groups, each as soon
//! as it is prepared, instead of all of them once the last is prepared, so
//! the card starts on the first group while the CPU prepares the next.
//!
//! Ported from DropItLikeItsHot's and vodka's `sendprep`
//! (`LARP_SEND_AS_PREPARED`, GPL-3.0-or-later, the same code lineage as
//! ours), re-implemented here. Their notes: about 0.16 ms of card time per
//! list against about 0.06 ms of preparing it, and up to 1.29 ms a frame of
//! CPU and card overlap with 4-7 more fps in the 1% lows (vodka, on an
//! NVIDIA card). Not measured on ours.
//!
//! Why one call waits ([`super::Host::submit`]): a call is one submission.
//! Every list's steps run first (refreshes, title buffer copies, `Run`
//! steps, the shaders' writes declared), then for the call as a whole the
//! snapshots, the card copies, the pieces, textures, small sends, the fed
//! heap's copies and tile mappings go ahead of every list, then the lists,
//! then one fence signal behind them. So no list goes before the last list's
//! steps have run.
//!
//! What this does: `crate::queue`'s at-once lists of a call on the late path
//! ([`super::late`]) are cut at title-list boundaries into groups, and each
//! group goes through [`super::Host::execute_late`] whole, in the call's
//! order, on the same host queue: what the layer does when the title makes
//! one call per group, so its rules for flights, landing and the waits for
//! the other queue and the copy queue apply unchanged. The order on the
//! queue is the one-call order:
//! - the submission lock (`Host::submitted`) is taken before the cuts are
//!   planned and handed from one group's submission to the next ([`held`],
//!   [`keep`]), so no other submission (another queue's call, a held part
//!   released, the present's copy) gets between two groups. Work that goes
//!   to a host queue without that lock (the relay's fetch of card copies,
//!   frame generation's own list, `read_now`) can, as it can between two
//!   calls of the title's: it never depends on the title's lists;
//! - each group's lists are followed by their flight's own fence signal; the
//!   title's signals and waits on the queue come after every group: those
//!   of the calling thread after the call returns, another thread's behind
//!   the title queue's lock, which `crate::queue` holds while the groups are
//!   sent (`crate::host::late_signal`);
//! - lists behind a wait for a memory value (the parts `crate::queue` holds)
//!   and the synchronous path are never cut.
//!
//! A cut is made only where what comes before it is closed against what
//! follows (checked before anything is prepared, with the steps the lists
//! hold), as in the sources:
//! - no later list has a step that may write title memory anywhere (`Run`)
//!   or a wait for earlier work (a setup list's pipeline sync, which orders
//!   its whole submission behind both host queues);
//! - no later step writes title memory an earlier list reads (a title buffer
//!   copy, a refresh that meets the flights' writes);
//! - no later step reads on the CPU what an earlier list may write (its
//!   shaders, read-backs, bottom-of-pipe writes, title buffer copies);
//! - no title list is named twice in the call.
//!
//! Cuts aim at halves by weight (steps and bytes): with three groups the
//! first holds about a quarter, the second a quarter, the last a half.
//!
//! One submission, as before: fewer than two lists, a list named twice, a
//! call lighter than [`MIN_WEIGHT`], no closed cut. A group whose sending
//! fails ends the process ([`super::fail`]) as the one-call path does; the
//! groups before it are on the card by then, those after it are never sent.
//!
//! - off (unset, `0`): nothing; [`held`] and [`keep`] read the switch only.
//! - `report`: behaviour unchanged; the cuts are planned and counted.
//! - `1`: live. `VICITY_SEND_AS_PREPARED_PARTS` sets the most groups (2-8,
//!   default 3).
//!
//! A line every 5 s while it is on. `planned_split_calls` and `planned_groups`
//! include valid multi-group plans in both modes. `cut` and `groups` count
//! only calls and groups selected for live sending, not completed GPU flights.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::object::This;

const OFF: u8 = 0;
const REPORT: u8 = 1;
const LIVE: u8 = 2;

/// A call below this weight (steps and 64 KiB units of bytes) is not cut.
const MIN_WEIGHT: u64 = 256;

/// Boundaries looked at and found not closed, at most, in one call.
const MAX_TRIES: usize = 4;

/// The switch's value, read once.
fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let m = match std::env::var("VICITY_SEND_AS_PREPARED")
            .unwrap_or_default()
            .trim()
        {
            "" | "0" => OFF,
            "report" => REPORT,
            "1" => LIVE,
            other => {
                tracing::warn!(
                    value = other,
                    "VICITY_SEND_AS_PREPARED: report or 1; anything else is off"
                );
                OFF
            }
        };
        if m != OFF {
            tracing::info!(
                mode = name(m),
                parts = parts(),
                min_weight = MIN_WEIGHT,
                "send as prepared: {}",
                if m == REPORT {
                    "cuts planned and counted, behaviour unchanged"
                } else {
                    "each group of a call goes to the queue once prepared"
                }
            );
        }
        m
    })
}

fn name(m: u8) -> &'static str {
    match m {
        REPORT => "report",
        LIVE => "1",
        _ => "off",
    }
}

/// `VICITY_SEND_AS_PREPARED_PARTS`: the most groups a call is cut into.
fn parts() -> usize {
    static PARTS: OnceLock<usize> = OnceLock::new();
    *PARTS.get_or_init(|| {
        std::env::var("VICITY_SEND_AS_PREPARED_PARTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(3usize)
            .clamp(2, 8)
    })
}

// The counters, since the start.
const CALLS: usize = 0;
const SMALL: usize = 1;
const CUT: usize = 2;
const GROUPS: usize = 3;
const WHOLE: usize = 4;
const PLAN_US: usize = 5;
// A boundary where a cut was due and could not be made, by the first
// reason found (in this order).
const CUT_TWICE: usize = 6;
const CUT_RUN: usize = 7;
const CUT_TITLE_WRITE: usize = 8;
const CUT_READ_REFRESH: usize = 9;
const CUT_READ_FILL: usize = 10;
const CUT_READ_HOST: usize = 11;
const CUT_READ_COPY: usize = 12;
const MISSED: usize = 13;
const PLANNED_SPLIT_CALLS: usize = 14;
const PLANNED_GROUPS: usize = 15;
const N: usize = 16;

static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(i: usize, n: u64) {
    TOTAL[i].fetch_add(n, Relaxed);
}

// Read kinds of a list's steps.
const K_REFRESH: u8 = 0;
const K_FILL: u8 = 1;
const K_HOST: u8 = 2;
const K_COPY: u8 = 3;

/// What a title list's host lists do at submission, as the checks need it.
#[derive(Clone, Default)]
struct Summary {
    weight: u64,
    /// A step that may write title memory anywhere, or a wait for earlier
    /// work: never in a later group.
    run: bool,
    /// What its steps read: (copy for a refresh, else 0; from; to; kind).
    reads: Vec<(usize, usize, usize, u8)>,
    /// What it may write for later preparing to see: shaders' declared
    /// writes, read-backs, bottom-of-pipe writes, card copies (owner, from,
    /// to; owner 0 matches every copy).
    writes: Vec<(usize, usize, usize)>,
    /// Title memory its preparing writes (from, to).
    title_writes: Vec<(usize, usize)>,
}

/// The summary of `hosts` (one title list's host lists), against the
/// flights' writes in the air (`written`, joined, and `by_copy`).
fn summary(
    hosts: &[&super::HostList],
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
) -> Summary {
    use super::Step;
    let mut s = Summary::default();
    for h in hosts {
        let d = h.deferred();
        s.weight += 1;
        for step in &d.copies {
            s.weight += 1;
            match step {
                &Step::Copy(dst, src, len, _) => {
                    s.weight += (len >> 16) as u64;
                    s.reads.push((0, src, src + len, K_COPY));
                    s.reads.push((0, dst, dst + len, K_COPY));
                    s.title_writes.push((dst, dst + len));
                    // A copy may go to the card when it meets a flight.
                    s.writes.push((0, dst, dst + len));
                }
                &Step::Fill(_, src, len, _) => {
                    s.weight += (len >> 16) as u64;
                    s.reads.push((0, src, src + len, K_FILL));
                }
                &Step::HostRead(src, len, _) => s.reads.push((0, src, src + len, K_HOST)),
                Step::Refresh(copy, address, len, _) | Step::Exact(copy, address, len, _) => {
                    let (from, to) = (*address, *address + *len);
                    let mine = std::sync::Arc::as_ptr(copy) as usize;
                    s.reads.push((mine, from, to, K_REFRESH));
                    if matches!(step, Step::Refresh(..))
                        && super::touches_other(written, by_copy, mine, from, to)
                    {
                        // Preparing may then take other copies' flights'
                        // bytes into this one, ahead of every list.
                        s.title_writes.push((from, to));
                        for &(o, a, b) in by_copy
                            .iter()
                            .filter(|&&(o, a, b)| o != mine && a < to && from < b)
                        {
                            s.writes.push((o, a.max(from), b.min(to)));
                        }
                    }
                }
                Step::GpuWrite(copy, address, len) => {
                    s.writes.push((
                        std::sync::Arc::as_ptr(copy) as usize,
                        *address,
                        *address + *len,
                    ));
                }
                Step::Run(_) => s.run = true,
                Step::Host(_) => {}
            }
        }
        s.writes.extend(
            d.writes
                .iter()
                .map(|&(at, _, len)| (0, at, at.saturating_add(len))),
        );
        for &(_, at, [row, rows, pitch]) in d.backs.iter() {
            if row > 0 && rows > 0 {
                let span = rows
                    .saturating_sub(1)
                    .saturating_mul(pitch)
                    .saturating_add(row);
                s.writes.push((0, at, at.saturating_add(span)));
            }
        }
    }
    s
}

/// The writes and reads before a cut, joined, for the checks of what
/// follows.
#[derive(Default)]
struct Prefix {
    written: Vec<(usize, usize)>,
    by_copy: Vec<(usize, usize, usize)>,
    read: Vec<(usize, usize)>,
}

impl Prefix {
    fn take(&mut self, summaries: &[Summary]) {
        let writes = || summaries.iter().flat_map(|s| s.writes.iter().copied());
        super::join_ranges(&mut self.written, writes().map(|(_, a, b)| (a, b)));
        super::join_copy_ranges(&mut self.by_copy, writes());
        super::join_ranges(
            &mut self.read,
            summaries
                .iter()
                .flat_map(|s| s.reads.iter().map(|&(_, a, b, _)| (a, b))),
        );
    }
}

/// Why `rest` is not closed against the prefix `p`, if it is not.
fn rest_reason(p: &Prefix, rest: &[Summary]) -> Option<usize> {
    if rest.iter().any(|s| s.run) {
        return Some(CUT_RUN);
    }
    if rest
        .iter()
        .flat_map(|s| s.title_writes.iter())
        .any(|&(a, b)| super::touches(&p.read, a, b))
    {
        return Some(CUT_TITLE_WRITE);
    }
    if p.written.is_empty() {
        return None;
    }
    for s in rest {
        for &(copy, a, b, kind) in &s.reads {
            // A refresh of the copy that wrote the bytes is closed (owner 0,
            // a read-back or a card copy of unknown copy, is another to
            // every copy: a copy is never at address 0).
            let hit = match kind {
                K_REFRESH => super::touches_other(&p.written, &p.by_copy, copy, a, b),
                _ => super::touches(&p.written, a, b),
            };
            if hit {
                return Some(match kind {
                    K_REFRESH => CUT_READ_REFRESH,
                    K_FILL => CUT_READ_FILL,
                    K_HOST => CUT_READ_HOST,
                    _ => CUT_READ_COPY,
                });
            }
        }
    }
    None
}

/// The groups of a call of `sums.len()` title lists, in at most `groups`:
/// title-list boundaries `[0, .., n]`, each cut closed against what follows.
fn cut_bounds(sums: &[Summary], groups: usize) -> Vec<usize> {
    let n = sums.len();
    let total: u64 = sums.iter().map(|s| s.weight).sum();
    if n < 2 || total < MIN_WEIGHT {
        add(SMALL, 1);
        return vec![0, n];
    }
    let targets: Vec<u64> = (1..groups).map(|k| total >> (groups - k)).collect();
    let mut bounds = vec![0];
    let mut t = 0;
    let mut weight = 0u64;
    let mut prefix = Prefix::default();
    let mut covered = 0;
    let mut tries = 0;
    for j in 1..n {
        weight += sums[j - 1].weight;
        if t >= targets.len() {
            break;
        }
        if weight < targets[t] {
            continue;
        }
        prefix.take(&sums[covered..j]);
        covered = j;
        match rest_reason(&prefix, &sums[j..]) {
            None => {
                bounds.push(j);
                while t < targets.len() && weight >= targets[t] {
                    t += 1;
                }
            }
            Some(why) => {
                add(why, 1);
                // Each look scans what follows: a few, then the rest goes
                // as one group.
                tries += 1;
                if tries >= MAX_TRIES {
                    break;
                }
            }
        }
    }
    add(MISSED, (targets.len() - t) as u64);
    bounds.push(n);
    bounds
}

/// Plans the cuts of `lists` (a call's lists that run at once). Called with
/// the submission lock held: no flight joins the line meanwhile.
fn plan(lists: &[This]) -> Vec<usize> {
    let (written, by_copy) = {
        let line = super::line();
        (line.written.clone(), line.by_copy.clone())
    };
    let sums: Vec<Summary> = lists
        .iter()
        .map(|&list| {
            let mut s = summary(&crate::list::host_lists_of(list), &written, &by_copy);
            s.run |= crate::list::has_setup_sync(list);
            s
        })
        .collect();
    cut_bounds(&sums, parts())
}

/// Whether the switch is on (`report` or `1`).
pub(crate) fn on() -> bool {
    mode() != OFF
}

/// From `crate::queue`'s `submit_cut`, for the lists of a call that run at
/// once, sent ahead ([`super::late`]) to host queue `queue`: `false` when
/// the caller is to send them as one submission as before (the switch off,
/// `report`, no cut), else they have been sent here, in groups.
pub(crate) fn execute(host: &'static super::Host, lists: &[This], queue: usize) -> bool {
    let m = mode();
    if m == OFF {
        return false;
    }
    send_cut(m, &host.submitted, lists, plan, |group| {
        let (taken, order) = crate::list::detach(group);
        host.execute_late(taken, order, queue, [0; 2]);
    })
}

/// [`execute`]'s decisions and sending, over the submission lock `lock`, a
/// planner and a sender of one group (the tests' fake queue).
fn send_cut(
    m: u8,
    lock: &'static Mutex<[u64; 2]>,
    lists: &[This],
    plan: impl FnOnce(&[This]) -> Vec<usize>,
    mut send: impl FnMut(&[This]),
) -> bool {
    line_due();
    add(CALLS, 1);
    if lists.len() < 2 {
        add(SMALL, 1);
        return false;
    }
    if lists
        .iter()
        .enumerate()
        .any(|(i, l)| !l.is_null() && lists[..i].contains(l))
    {
        add(CUT_TWICE, 1);
        return false;
    }
    // Taken before planning, and held up to the last group's sending.
    crate::phonetail::lock_ask(crate::phonetail::LOCK_SUBMISSION, crate::phonetail::LOCK_CUT);
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    crate::phonetail::lock_taken(crate::phonetail::LOCK_SUBMISSION, crate::phonetail::LOCK_CUT);
    let planning = std::time::Instant::now();
    let bounds = plan(lists);
    add(PLAN_US, planning.elapsed().as_micros() as u64);
    if !count_plan(m, lists.len(), &bounds, add) {
        // The caller sends the call as one submission, which takes the lock.
        crate::phonetail::lock_free(crate::phonetail::LOCK_SUBMISSION, crate::phonetail::LOCK_CUT);
        drop(guard);
        return false;
    }
    let groups = bounds.len() - 1;
    let _handing = Handing::start(lock, guard);
    for g in 0..groups {
        HAND.with_borrow_mut(|h| {
            if let Some(h) = h.as_mut() {
                h.carry = g + 1 < groups;
            }
        });
        send(&lists[bounds[g]..bounds[g + 1]]);
    }
    true
}

/// Account for a split even in report mode. Only a live split may send groups.
fn count_plan(m: u8, n: usize, bounds: &[usize], mut count: impl FnMut(usize, u64)) -> bool {
    if bounds.len() >= 3
        && bounds[0] == 0
        && bounds[bounds.len() - 1] == n
        && bounds.windows(2).all(|w| w[0] < w[1])
    {
        let groups = (bounds.len() - 1) as u64;
        count(PLANNED_SPLIT_CALLS, 1);
        count(PLANNED_GROUPS, groups);
        if m == LIVE {
            count(CUT, 1);
            count(GROUPS, groups);
            return true;
        }
    }
    count(WHOLE, 1);
    false
}

/// The submission lock of a call being sent in groups, on its thread.
struct Hand {
    lock: &'static Mutex<[u64; 2]>,
    /// The lock's data, which a guard of it shows: how [`keep`] knows it.
    data: *const [u64; 2],
    /// The guard between two groups (`None` while a group's submission has it).
    guard: Option<MutexGuard<'static, [u64; 2]>>,
    /// Whether another group follows the one being sent.
    carry: bool,
}

thread_local! {
    static HAND: RefCell<Option<Hand>> = const { RefCell::new(None) };
}

/// Puts the lock in this thread's hand for the call's groups; lets it go
/// when the sending is over, however it ends.
struct Handing;

impl Handing {
    fn start(lock: &'static Mutex<[u64; 2]>, guard: MutexGuard<'static, [u64; 2]>) -> Self {
        let data: *const [u64; 2] = &*guard;
        HAND.with_borrow_mut(|h| {
            *h = Some(Hand {
                lock,
                data,
                guard: Some(guard),
                carry: false,
            })
        });
        Handing
    }
}

impl Drop for Handing {
    fn drop(&mut self) {
        let hand = HAND.with_borrow_mut(Option::take);
        if crate::phonetail::on() && hand.as_ref().is_some_and(|h| h.guard.is_some()) {
            crate::phonetail::lock_free(crate::phonetail::LOCK_SUBMISSION, crate::phonetail::LOCK_HAND);
        }
        drop(hand);
    }
}

/// `Host::submit`: the submission lock `lock` if this thread holds it
/// between two groups of a call, for the next group's submission.
pub(super) fn held<'a>(lock: &'a Mutex<[u64; 2]>) -> Option<MutexGuard<'a, [u64; 2]>> {
    if mode() == OFF {
        return None;
    }
    take_held(lock)
}

fn take_held<'a>(lock: &'a Mutex<[u64; 2]>) -> Option<MutexGuard<'a, [u64; 2]>> {
    HAND.with_borrow_mut(|h| match h.as_mut() {
        Some(h) if std::ptr::eq(h.lock, lock) => h.guard.take(),
        _ => None,
    })
}

/// `Host::execute_late`, at its end: the submission lock is kept for the
/// call's next group if one follows, else let go.
pub(super) fn keep(guard: MutexGuard<'_, [u64; 2]>) {
    if mode() == OFF {
        crate::phonetail::lock_free(crate::phonetail::LOCK_SUBMISSION, crate::phonetail::LOCK_KEEP);
        drop(guard);
        return;
    }
    keep_held(guard);
}

fn keep_held(guard: MutexGuard<'_, [u64; 2]>) {
    let mut guard = Some(guard);
    HAND.with_borrow_mut(|h| {
        if let Some(h) = h.as_mut()
            && h.carry
            && h.guard.is_none()
            && let Some(g) = guard.take_if(|g| std::ptr::eq(&**g, h.data))
        {
            // SAFETY: a guard whose data is `h.data` is a guard of `h.lock`,
            // which lives as long as the program: only the lifetime changes.
            h.guard = Some(unsafe {
                std::mem::transmute::<MutexGuard<'_, [u64; 2]>, MutexGuard<'static, [u64; 2]>>(g)
            });
        }
    });
    if crate::phonetail::on() && guard.is_some() {
        crate::phonetail::lock_free(crate::phonetail::LOCK_SUBMISSION, crate::phonetail::LOCK_KEEP);
    }
    drop(guard);
}

/// The interval's line every 5 s; called at each call with the switch on.
fn line_due() {
    static LINE_MS: AtomicU64 = AtomicU64::new(0);
    static SHOWN: Mutex<[u64; N]> = Mutex::new([0; N]);
    let now = super::now_ms();
    let last = LINE_MS.load(Relaxed);
    if now < last + 5_000
        || LINE_MS
            .compare_exchange(last, now, Relaxed, Relaxed)
            .is_err()
    {
        return;
    }
    let total: [u64; N] = std::array::from_fn(|i| TOTAL[i].load(Relaxed));
    let d: [u64; N] = {
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::array::from_fn(|i| total[i].saturating_sub(shown[i]));
        *shown = total;
        d
    };
    if d[CALLS] == 0 {
        return;
    }
    tracing::info!(
        "send as prepared (VICITY_SEND_AS_PREPARED={}) last 5 s: calls={} cut={} groups={} sent_whole={} small={} \
         plan_ms={:.3}; cut-offs: named_twice={} run_or_setup={} title_write={} read_refresh={} read_fill={} \
         read_host={} read_copy={} targets_missed={} planned_split_calls={} planned_groups={}",
        name(mode()),
        d[CALLS],
        d[CUT],
        d[GROUPS],
        d[WHOLE],
        d[SMALL],
        d[PLAN_US] as f64 / 1e3,
        d[CUT_TWICE],
        d[CUT_RUN],
        d[CUT_TITLE_WRITE],
        d[CUT_READ_REFRESH],
        d[CUT_READ_FILL],
        d[CUT_READ_HOST],
        d[CUT_READ_COPY],
        d[MISSED],
        d[PLANNED_SPLIT_CALLS],
        d[PLANNED_GROUPS],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefix(writes: &[(usize, usize, usize)], reads: &[(usize, usize)]) -> Prefix {
        let mut p = Prefix::default();
        let s = Summary {
            writes: writes.to_vec(),
            reads: reads.iter().map(|&(a, b)| (0, a, b, K_HOST)).collect(),
            ..Summary::default()
        };
        p.take(&[s]);
        p
    }

    #[test]
    fn a_later_run_step_is_never_cut_after() {
        let p = prefix(&[], &[]);
        let rest = [Summary {
            run: true,
            ..Summary::default()
        }];
        assert_eq!(rest_reason(&p, &rest), Some(CUT_RUN));
    }

    #[test]
    fn a_later_title_write_over_an_earlier_read_is_not_closed() {
        let p = prefix(&[], &[(0x1000, 0x2000)]);
        let hit = [Summary {
            title_writes: vec![(0x1800, 0x1900)],
            ..Summary::default()
        }];
        let clear = [Summary {
            title_writes: vec![(0x2000, 0x3000)],
            ..Summary::default()
        }];
        assert_eq!(rest_reason(&p, &hit), Some(CUT_TITLE_WRITE));
        assert_eq!(rest_reason(&p, &clear), None);
    }

    #[test]
    fn later_reads_of_earlier_writes_are_not_closed_by_kind() {
        let p = prefix(&[(7, 0x1000, 0x2000)], &[]);
        let read = |kind| {
            [Summary {
                reads: vec![(0, 0x1100, 0x1200, kind)],
                ..Summary::default()
            }]
        };
        assert_eq!(rest_reason(&p, &read(K_HOST)), Some(CUT_READ_HOST));
        assert_eq!(rest_reason(&p, &read(K_FILL)), Some(CUT_READ_FILL));
        assert_eq!(rest_reason(&p, &read(K_COPY)), Some(CUT_READ_COPY));
        // A refresh of the copy that wrote the bytes is closed; another copy's is not.
        let refresh = |copy| {
            [Summary {
                reads: vec![(copy, 0x1100, 0x1200, K_REFRESH)],
                ..Summary::default()
            }]
        };
        assert_eq!(rest_reason(&p, &refresh(7)), None);
        assert_eq!(rest_reason(&p, &refresh(8)), Some(CUT_READ_REFRESH));
        // Bytes past the writes.
        let after = [Summary {
            reads: vec![(0, 0x2000, 0x2100, K_HOST)],
            ..Summary::default()
        }];
        assert_eq!(rest_reason(&p, &after), None);
    }

    /// A small generator, the same every run.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }

    /// A title list's summary: mostly independent lists, some with a `Run`
    /// step, a title write or a read of what others write.
    fn made_summary(rng: &mut Rng) -> Summary {
        let mut s = Summary {
            weight: 20 + rng.below(180),
            ..Summary::default()
        };
        let at = 0x10_0000 * (1 + rng.below(64) as usize);
        match rng.below(12) {
            0 => s.run = true,
            1 => s.title_writes.push((at, at + 0x100)),
            2 => s.reads.push((0, at, at + 0x100, K_HOST)),
            3 => s.reads.push((0, at, at + 0x100, K_FILL)),
            4 => s.reads.push((1, at, at + 0x100, K_REFRESH)),
            _ => {}
        }
        if rng.below(3) == 0 {
            s.writes.push((2, at, at + 0x100));
        }
        if rng.below(3) == 0 {
            s.reads.push((2, at, at + 0x80, K_REFRESH));
        }
        s
    }

    #[test]
    fn cuts_are_ordered_closed_and_cover_the_call() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut cut = 0;
        for _ in 0..2000 {
            let n = rng.below(24) as usize;
            let sums: Vec<Summary> = (0..n).map(|_| made_summary(&mut rng)).collect();
            let groups = 2 + rng.below(7) as usize;
            let bounds = cut_bounds(&sums, groups);
            assert_eq!(bounds.first(), Some(&0));
            assert_eq!(bounds.last(), Some(&n));
            assert!(
                bounds.windows(2).all(|w| w[0] < w[1]) || n == 0,
                "{bounds:?}"
            );
            assert!(bounds.len() - 1 <= groups.max(1));
            for &b in &bounds[1..bounds.len() - 1] {
                let mut p = Prefix::default();
                p.take(&sums[..b]);
                assert_eq!(
                    rest_reason(&p, &sums[b..]),
                    None,
                    "cut at {b} of {bounds:?} is not closed"
                );
            }
            cut += usize::from(bounds.len() > 2);
        }
        assert!(cut > 100, "only {cut} calls were cut: the test says little");
    }

    // The fake queue: what reaches the host queue, in order.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Op {
        /// A title list's host list ran (its number).
        Exec(usize),
        /// A flight's fence signal behind its lists (the value).
        Flight(u64),
        /// The title's signal of a fence (`crate::host::late_signal`: behind
        /// everything sent before it).
        Signal(u64),
        /// A queue's wait for a fence or memory value.
        Wait(u64),
        /// Another thread's submission.
        Other,
    }

    /// What the title does, in order.
    #[derive(Clone, Debug)]
    enum Call {
        /// Lists (by number), the lists from `wait_at` on behind a wait for
        /// a memory value.
        Execute(Vec<usize>, Option<usize>),
        Signal(u64),
        Wait(u64),
    }

    struct Fake {
        lock: &'static Mutex<[u64; 2]>,
        ops: std::sync::Arc<Mutex<Vec<Op>>>,
        fence: u64,
        sums: Vec<Summary>,
        /// Lists whose host side cannot be taken (no spare host list): left
        /// out, as `crate::list::detach` does.
        untaken: Vec<usize>,
        /// The list whose preparing fails (`super::fail`).
        fails: Option<usize>,
        /// Time spent between groups and in each, for the lock test.
        pause: std::time::Duration,
        /// For the lock test: another thread's submission, started from the
        /// first submission here (which has the lock by then).
        other: Option<std::thread::JoinHandle<()>>,
        start_other: bool,
    }

    fn this(n: usize) -> This {
        (0x1000 + 0x40 * n) as This
    }

    fn number(l: This) -> usize {
        (l as usize - 0x1000) / 0x40
    }

    impl Fake {
        fn new(sums: Vec<Summary>) -> Self {
            Fake {
                lock: Box::leak(Box::new(Mutex::new([0; 2]))),
                ops: Default::default(),
                fence: 0,
                sums,
                untaken: Vec::new(),
                fails: None,
                pause: std::time::Duration::ZERO,
                other: None,
                start_other: false,
            }
        }

        fn push(&self, op: Op) {
            self.ops.lock().unwrap().push(op);
        }

        /// `crate::list::detach`: the lists' host sides, in order.
        fn detach(&self, lists: &[This]) -> Vec<usize> {
            lists
                .iter()
                .map(|&l| number(l))
                .filter(|n| !self.untaken.contains(n))
                .collect()
        }

        /// `Host::execute_late` with `Host::submit` in it, as they use the
        /// submission lock: every list prepared, then the lists, then the
        /// flight's signal.
        fn execute_late(&mut self, order: Vec<usize>) {
            if order.is_empty() {
                return;
            }
            let mut submitted = take_held(self.lock)
                .unwrap_or_else(|| self.lock.lock().unwrap_or_else(|e| e.into_inner()));
            if std::mem::take(&mut self.start_other) {
                let (lock, ops) = (self.lock, self.ops.clone());
                self.other = Some(std::thread::spawn(move || {
                    let _submitted = lock.lock().unwrap_or_else(|e| e.into_inner());
                    ops.lock().unwrap().push(Op::Other);
                }));
            }
            std::thread::sleep(self.pause);
            for &n in &order {
                if self.fails == Some(n) {
                    panic!("preparing list {n} failed");
                }
            }
            for &n in &order {
                self.push(Op::Exec(n));
            }
            self.fence += 1;
            submitted[0] = self.fence;
            self.push(Op::Flight(self.fence));
            keep_held(submitted);
        }

        /// `crate::queue`'s `execute`, `signal` and `wait` with sending in
        /// groups on or off.
        fn run(&mut self, calls: &[Call], on: bool) {
            for call in calls {
                match call {
                    Call::Execute(lists, wait_at) => {
                        let lists: Vec<This> = lists.iter().map(|&n| this(n)).collect();
                        let first = wait_at.unwrap_or(lists.len()).min(lists.len());
                        let sums = self.sums.clone();
                        let lock = self.lock;
                        let sent = on && {
                            let pause = self.pause;
                            send_cut(
                                LIVE,
                                lock,
                                &lists[..first],
                                |ls| {
                                    let s: Vec<Summary> =
                                        ls.iter().map(|&l| sums[number(l)].clone()).collect();
                                    cut_bounds(&s, 3)
                                },
                                |group| {
                                    std::thread::sleep(pause);
                                    let order = self.detach(group);
                                    self.execute_late(order);
                                },
                            )
                        };
                        if !sent {
                            let order = self.detach(&lists[..first]);
                            self.execute_late(order);
                        }
                        // What waits for a memory value: held, run whole once
                        // the value is there (here at once).
                        if first < lists.len() {
                            self.push(Op::Wait(u64::MAX));
                            let order = self.detach(&lists[first..]);
                            self.execute_late(order);
                        }
                    }
                    &Call::Signal(v) => self.push(Op::Signal(v)),
                    &Call::Wait(v) => self.push(Op::Wait(v)),
                }
            }
        }

        fn ops(&self) -> Vec<Op> {
            self.ops.lock().unwrap().clone()
        }
    }

    /// What the title can tell apart: the lists run, signals and waits, in order.
    fn seen(ops: &[Op]) -> Vec<Op> {
        ops.iter()
            .copied()
            .filter(|op| !matches!(op, Op::Flight(_)))
            .collect()
    }

    /// Every list is covered by a flight signal before any later title
    /// signal or wait, and the flights' values go up.
    fn signals_follow_their_work(ops: &[Op]) {
        let mut uncovered = 0;
        let mut last = 0;
        for (i, op) in ops.iter().enumerate() {
            match *op {
                Op::Exec(_) => uncovered += 1,
                Op::Flight(v) => {
                    assert!(v > last, "flight {v} after {last} at {i}: {ops:?}");
                    assert!(
                        uncovered > 0,
                        "a flight signal with no list before it at {i}: {ops:?}"
                    );
                    last = v;
                    uncovered = 0;
                }
                Op::Signal(_) | Op::Wait(_) | Op::Other => {
                    assert_eq!(
                        uncovered, 0,
                        "{op:?} at {i} before the signal of the lists ahead of it: {ops:?}"
                    )
                }
            }
        }
        assert_eq!(uncovered, 0, "lists with no signal behind them: {ops:?}");
    }

    fn made_calls(rng: &mut Rng, lists: usize) -> Vec<Call> {
        let mut calls = Vec::new();
        for _ in 0..1 + rng.below(6) {
            match rng.below(6) {
                0 => calls.push(Call::Signal(rng.below(1000))),
                1 => calls.push(Call::Wait(rng.below(1000))),
                _ => {
                    let n = rng.below(20) as usize;
                    let mut ls: Vec<usize> =
                        (0..n).map(|_| rng.below(lists as u64) as usize).collect();
                    ls.sort_unstable();
                    ls.dedup();
                    // Now and then a list named twice.
                    if rng.below(10) == 0 && !ls.is_empty() {
                        let again = ls[0];
                        ls.push(again);
                    }
                    let wait_at =
                        (rng.below(4) == 0).then(|| rng.below(ls.len() as u64 + 1) as usize);
                    calls.push(Call::Execute(ls, wait_at));
                }
            }
        }
        calls
    }

    #[test]
    fn the_queue_sees_the_same_with_the_switch_on_and_off() {
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let lists = 48;
        let sums: Vec<Summary> = (0..lists).map(|_| made_summary(&mut rng)).collect();
        let mut cases: Vec<Vec<Call>> = vec![
            // Empty.
            vec![Call::Execute(Vec::new(), None)],
            // One list.
            vec![Call::Execute(vec![3], None), Call::Signal(1)],
            // Many lists, with a signal after them and a wait before.
            vec![
                Call::Wait(4),
                Call::Execute((0..lists).collect(), None),
                Call::Signal(5),
            ],
            // A wait for a memory value in the middle.
            vec![
                Call::Execute((0..lists).collect(), Some(lists / 2)),
                Call::Signal(6),
            ],
        ];
        for _ in 0..500 {
            cases.push(made_calls(&mut rng, lists));
        }
        let mut cut = 0;
        for (i, calls) in cases.iter().enumerate() {
            let mut off = Fake::new(sums.clone());
            let mut on = Fake::new(sums.clone());
            // Some lists without a spare host side, left out both ways.
            if i % 7 == 3 {
                off.untaken = vec![5, 17];
                on.untaken = vec![5, 17];
            }
            off.run(calls, false);
            on.run(calls, true);
            let (a, b) = (off.ops(), on.ops());
            assert_eq!(seen(&a), seen(&b), "calls {calls:?}");
            signals_follow_their_work(&b);
            cut += usize::from(
                b.iter().filter(|o| matches!(o, Op::Flight(_))).count()
                    > a.iter().filter(|o| matches!(o, Op::Flight(_))).count(),
            );
            // The lock is let go at the end.
            assert!(on.lock.try_lock().is_ok());
            assert!(take_held(on.lock).is_none());
        }
        assert!(
            cut > 20,
            "only {cut} cases were sent in groups: the test says little"
        );
    }

    /// Weights that cut a call of `n` lists in three.
    fn even(n: usize) -> Vec<Summary> {
        (0..n)
            .map(|_| Summary {
                weight: 100,
                ..Summary::default()
            })
            .collect()
    }

    #[test]
    fn nothing_gets_between_the_groups_of_a_call() {
        let mut fake = Fake::new(even(8));
        // Time between the groups and in each, for the other thread to take
        // the lock if it were let go between them.
        fake.pause = std::time::Duration::from_millis(15);
        fake.start_other = true;
        fake.run(&[Call::Execute((0..8).collect(), None)], true);
        fake.other.take().expect("started").join().unwrap();
        let ops = fake.ops();
        let flights = ops.iter().filter(|o| matches!(o, Op::Flight(_))).count();
        assert!(flights >= 2, "the call was not cut: {ops:?}");
        assert_eq!(
            ops.last(),
            Some(&Op::Other),
            "another submission got between the groups: {ops:?}"
        );
    }

    #[test]
    fn a_group_left_empty_keeps_the_lock_for_the_next() {
        let calls = [Call::Execute((0..8).collect(), None), Call::Signal(1)];
        let mut whole = Fake::new(even(8));
        whole.run(&calls, true);
        // The lists of the middle group (whichever they are) have no host
        // side to take: that group sends nothing.
        let flights: Vec<usize> = whole
            .ops()
            .iter()
            .enumerate()
            .filter_map(|(i, o)| matches!(o, Op::Flight(_)).then_some(i))
            .collect();
        assert_eq!(flights.len(), 3, "{:?}", whole.ops());
        let middle: Vec<usize> = whole.ops()[flights[0] + 1..flights[1]]
            .iter()
            .map(|o| {
                if let Op::Exec(n) = o {
                    *n
                } else {
                    unreachable!()
                }
            })
            .collect();
        let mut off = Fake::new(even(8));
        off.untaken = middle.clone();
        off.run(&calls, false);
        let mut on = Fake::new(even(8));
        on.untaken = middle;
        on.pause = std::time::Duration::from_millis(15);
        on.start_other = true;
        on.run(&calls, true);
        on.other.take().expect("started").join().unwrap();
        let ops = on.ops();
        // The other submission may come before or after the title's signal
        // (a call of its own, made once the lock is free again): what it
        // must not do is come before the last group's flight.
        let other = ops.iter().position(|o| *o == Op::Other).expect("the other submission ran");
        let last_flight = ops.iter().rposition(|o| matches!(o, Op::Flight(_))).expect("a group was sent");
        assert!(other > last_flight, "another submission got between the groups: {ops:?}");
        let mut ours = ops.clone();
        ours.remove(other);
        assert_eq!(seen(&off.ops()), seen(&ours));
        signals_follow_their_work(&ops);
        assert!(take_held(on.lock).is_none());
    }

    #[test]
    fn a_group_that_fails_ends_the_call_there() {
        let n = 8;
        let mut whole = Fake::new(even(n));
        whole.run(&[Call::Execute((0..n).collect(), None)], true);
        let full = whole.ops();
        let groups: Vec<Vec<usize>> = full
            .split(|o| matches!(o, Op::Flight(_)))
            .filter(|g| !g.is_empty())
            .map(|g| {
                g.iter()
                    .map(|o| {
                        if let Op::Exec(n) = o {
                            *n
                        } else {
                            unreachable!()
                        }
                    })
                    .collect()
            })
            .collect();
        assert!(groups.len() >= 2, "{full:?}");
        for fails in 0..n {
            let mut fake = Fake::new(even(n));
            fake.fails = Some(fails);
            let lock = fake.lock;
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                fake.run(
                    &[Call::Execute((0..n).collect(), None), Call::Signal(9)],
                    true,
                )
            }));
            assert!(caught.is_err());
            let ops = fake.ops();
            // The groups before the failing one, whole, and nothing after.
            let before: Vec<usize> = groups
                .iter()
                .take_while(|g| !g.contains(&fails))
                .flatten()
                .copied()
                .collect();
            let ran: Vec<usize> = ops
                .iter()
                .filter_map(|o| if let Op::Exec(n) = o { Some(*n) } else { None })
                .collect();
            assert_eq!(ran, before, "failing at list {fails}: {ops:?}");
            assert!(!ops.contains(&Op::Signal(9)));
            signals_follow_their_work(&ops);
            assert!(full.starts_with(&ops));
            // The lock is let go (poisoned by the failure) and not left in hand.
            assert!(!matches!(
                lock.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            assert!(take_held(lock).is_none());
        }
    }

    #[test]
    fn report_counts_valid_splits_without_sending_them() {
        // Local counters: other tests also plan calls in parallel.
        let check = |mode, bounds: &[usize]| {
            let mut d = [0u64; N];
            let send = count_plan(mode, 2, bounds, |i, n| d[i] += n);
            let planned = (d[PLANNED_SPLIT_CALLS], d[PLANNED_GROUPS]);
            (send, planned, (d[CUT], d[GROUPS]), d[WHOLE])
        };
        assert_eq!(check(REPORT, &[0, 1, 2]), (false, (1, 2), (0, 0), 1));
        assert_eq!(check(LIVE, &[0, 1, 2]), (true, (1, 2), (1, 2), 0));
        for mode in [REPORT, LIVE] {
            for bounds in [&[][..], &[0, 2], &[0, 1, 1, 2], &[0, 1, 3], &[1, 1, 2]] {
                assert_eq!(check(mode, bounds), (false, (0, 0), (0, 0), 1));
            }
        }
    }

    #[test]
    fn a_call_that_cannot_be_cut_is_sent_whole_by_the_caller() {
        let fake = Fake::new(Vec::new());
        let mut sent = 0;
        // One list; a list named twice; no closed cut.
        assert!(!send_cut(
            LIVE,
            fake.lock,
            &[this(1)],
            |_| unreachable!(),
            |_| sent += 1
        ));
        assert!(!send_cut(
            LIVE,
            fake.lock,
            &[this(1), this(2), this(1)],
            |_| unreachable!(),
            |_| sent += 1
        ));
        assert!(!send_cut(
            LIVE,
            fake.lock,
            &[this(1), this(2)],
            |_| vec![0, 2],
            |_| sent += 1
        ));
        // Cuts planned but `report`.
        assert!(!send_cut(
            REPORT,
            fake.lock,
            &[this(1), this(2)],
            |_| vec![0, 1, 2],
            |_| sent += 1
        ));
        // Bounds that do not cover the call.
        assert!(!send_cut(
            LIVE,
            fake.lock,
            &[this(1), this(2)],
            |_| vec![0, 1],
            |_| sent += 1
        ));
        assert_eq!(sent, 0);
        assert!(fake.lock.try_lock().is_ok());
    }
}
