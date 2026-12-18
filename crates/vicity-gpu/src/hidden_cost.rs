//! Recording-time exposure, not executed loads or transferred bytes. Fixed
//! atomic tables allocated once at device startup. Never resolve a view or
//! take a reference to a title resource for the sake of a statistic.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64 as A, Ordering::Relaxed};

static LAB: OnceLock<Lab> = OnceLock::new();

#[inline(always)]
pub(crate) fn lab() -> Option<&'static Lab> {
    LAB.get()
}

pub(crate) fn start() {
    if std::env::var_os("VICITY_HIDDEN_COST").is_some_and(|s| s == "1") {
        LAB.get_or_init(Lab::new);
    }
}

fn slots<T: Default>(count: usize) -> Box<[T]> {
    (0..count).map(|_| T::default()).collect()
}

const STAGES: [&str; 4] = ["compute", "vertex", "mesh", "pixel"];
const PROGRAMS: usize = 4096; // per stage
const PROBES: usize = 32;
const KINDS: usize = 10; // root CB/SRV, table CB/raw/structured, VB, IB, typed SRV, table UAV, root UAV
const BINS: usize = 5;
const WIDTH: usize = KINDS * 2 + BINS;

#[derive(Default)]
struct Counts([A; WIDTH]);

impl Counts {
    fn add(&self, kind: usize, bytes: u64, distinct: bool, len: u64) {
        self.0[kind * 2].fetch_add(1, Relaxed);
        self.0[kind * 2 + 1].fetch_add(bytes, Relaxed);
        if distinct {
            let bin = [4096, 16384, 65536, 262144].partition_point(|&limit| limit < len);
            self.0[2 * KINDS + bin].fetch_add(1, Relaxed);
        }
    }

    fn take(&self) -> [u64; WIDTH] {
        std::array::from_fn(|i| self.0[i].swap(0, Relaxed))
    }
}

#[derive(Default)]
struct Program {
    hash: A,
    counts: Counts,
    top: [A; 2],
}

// Keys are GPU pages, resource identities or CPU descriptor handles, tagged
// in the low two bits. Creation precedes binding, retirement follows the
// last use. Only numbers are kept. Recycled slots are cleared on rewrite.
#[derive(Default)]
struct Entry {
    key: A,
    buffer: A, // serial and logical byte length
    value: A,  // GPU base, or view kind and size
}

fn start_index(key: u64, len: usize) -> usize {
    (key.wrapping_mul(0x9e3779b97f4a7c15) >> (64 - len.trailing_zeros())) as usize
}

pub(crate) enum Read {
    Alias,
    Generation,
    #[cfg(feature = "diagnostics")]
    Recorder,
}

// HC1 lost columns, cumulative since startup (a missed registration can persist).
enum Loss {
    MirrorShape,
    ViewProbes,
    DistinctProbes,
    ProgramIdentity,
    ProgramProbes,
    FrameOrSerial,
}

pub(crate) struct Lab {
    views: Box<[Entry]>,
    serial: A,
    seen: Box<[A]>,
    programs: Box<[Program]>,
    totals: Counts,
    widened: [A; 3],
    reads: [A; 3],
    twins: [A; 2],
    quad: [A; 16],
    lost: [A; 6],
    frames: A,
    window_frames: A,
    top_frames: A,
    seconds: A,
}

impl Lab {
    fn new() -> Self {
        Self {
            views: slots(1 << 19), serial: A::new(0), seen: slots(1 << 17),
            programs: slots(PROGRAMS * STAGES.len()), totals: Counts::default(),
            widened: Default::default(), reads: Default::default(), twins: Default::default(),
            quad: Default::default(), lost: Default::default(), frames: A::new(0),
            window_frames: A::new(0), top_frames: A::new(0), seconds: A::new(0),
        }
    }

    fn lookup(&self, key: u64) -> Option<&Entry> {
        let start = start_index(key, self.views.len());
        for i in 0..PROBES {
            let e = &self.views[(start + i) % self.views.len()];
            match e.key.load(Relaxed) {
                0 => return None,
                k if k == key => return Some(e),
                _ => {}
            }
        }
        None
    }

    fn put(&self, key: u64, buffer: u64, value: u64) {
        let start = start_index(key, self.views.len());
        for i in 0..PROBES {
            let e = &self.views[(start + i) % self.views.len()];
            let old = e.key.load(Relaxed);
            if (old == 0 || old == u64::MAX) && e.key.compare_exchange(old, key, Relaxed, Relaxed).is_ok() {
                e.buffer.store(buffer, Relaxed);
                e.value.store(value, Relaxed);
                return;
            }
        }
        self.lost[Loss::ViewProbes as usize].fetch_add(1, Relaxed);
    }

    fn remove(&self, key: u64) {
        if let Some(e) = self.lookup(key) {
            e.key.store(u64::MAX, Relaxed); // preserve the probe chain
        }
    }

    // Uncarded mirrors, including large fallbacks. Committed buffers here
    // have 64 KiB allocation granularity. Length shares a word with the serial.
    pub(crate) fn mirror(&self, gpu: u64, resource: usize, len: u64, create: bool) {
        if gpu & 65535 != 0 || len == 0 || len > u32::MAX as u64 {
            if create { self.lost[Loss::MirrorShape as usize].fetch_add(1, Relaxed); }
            return;
        }
        let pages = (gpu >> 16)..(gpu >> 16) + len.div_ceil(65536);
        let keys = pages.map(|page| page << 2 | 1).chain([(resource as u64) << 2 | 2]);
        if create {
            let id = (self.serial.fetch_add(1, Relaxed) + 1) << 32 | len;
            for k in keys { self.put(k, id, gpu); }
        } else {
            for k in keys { self.remove(k); }
        }
    }

    pub(crate) fn clear(&self, at: usize) {
        self.remove((at as u64) << 2 | 3);
    }

    // A new heap's bulk null fill can reuse an old heap's handle range.
    pub(crate) fn clear_heap(&self, start: usize, end: usize) {
        if self.serial.load(Relaxed) == 0 { return; }
        for e in &self.views {
            let key = e.key.load(Relaxed);
            if key & 3 == 3 && (start..end).contains(&((key >> 2) as usize)) {
                let _ = e.key.compare_exchange(key, u64::MAX, Relaxed, Relaxed);
            }
        }
    }

    pub(crate) fn descriptor(&self, at: usize, resource: usize, kind: usize, bytes: u64) {
        if let Some(e) = self.lookup((resource as u64) << 2 | 2) {
            let id = e.buffer.load(Relaxed);
            self.put((at as u64) << 2 | 3, id, bytes.min(id & 0xffff_ffff) << 4 | kind as u64);
        }
    }

    // One claim per (presentation interval, program or total, allocation).
    // No clearing pass on the frame boundary, including with parallel recorders.
    fn first(&self, serial: u64, program: usize) -> bool {
        let frame = self.frames.load(Relaxed);
        if frame >= 1 << 20 || serial >= 1 << 29 {
            self.lost[Loss::FrameOrSerial as usize].fetch_add(1, Relaxed);
            return false;
        }
        let key = frame << 44 | serial << 15 | program as u64;
        let start = start_index(key, self.seen.len());
        for i in 0..PROBES {
            let slot = &self.seen[(start + i) % self.seen.len()];
            let mut found = slot.load(Relaxed);
            if found >> 44 < frame || found == 0 {
                match slot.compare_exchange(found, key, Relaxed, Relaxed) {
                    Ok(_) => return true,
                    Err(actual) => found = actual,
                }
            }
            if found == key { return false; }
        }
        self.lost[Loss::DistinctProbes as usize].fetch_add(1, Relaxed);
        false
    }

    fn bind(&self, stage_name: &str, hash: &str, id: u64, kind: usize, bytes: u64) {
        let len = id & 0xffff_ffff;
        self.totals.add(kind, bytes, self.first(id >> 32, 0), len);
        if let Some(stage) = STAGES.iter().position(|&s| s == stage_name)
            && let Ok(hash) = u64::from_str_radix(hash, 16)
            && hash != 0
        {
            let start = start_index(hash, PROGRAMS);
            for i in 0..PROBES {
                let n = stage * PROGRAMS + (start + i) % PROGRAMS;
                let p = &self.programs[n];
                if p.hash.load(Relaxed) == hash ||
                    p.hash.compare_exchange(0, hash, Relaxed, Relaxed).is_ok() || p.hash.load(Relaxed) == hash
                {
                    p.counts.add(kind, bytes, self.first(id >> 32, n + 1), len);
                    return;
                }
            }
            self.lost[Loss::ProgramProbes as usize].fetch_add(1, Relaxed);
        } else {
            self.lost[Loss::ProgramIdentity as usize].fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn root(&self, shader: &crate::pipeline::Shader, gpu: u64, kind: usize, size: u64) {
        if let Some(e) = self.lookup((gpu >> 16) << 2 | 1) {
            let id = e.buffer.load(Relaxed);
            let left = (id & 0xffff_ffff).saturating_sub(gpu.wrapping_sub(e.value.load(Relaxed)));
            let bytes = if size == 0 { left } else { left.min(size) };
            self.bind(shader.stage, &shader.hash, id, kind, if kind == 0 { bytes.min(65536) } else { bytes });
        }
    }

    pub(crate) fn table(&self, shader: &crate::pipeline::Shader, at: usize, constant: bool) {
        self.table_bind(shader.stage, &shader.hash, at, constant);
    }

    fn table_bind(&self, stage: &str, hash: &str, at: usize, constant: bool) {
        if let Some(e) = self.lookup((at as u64) << 2 | 3) {
            let v = e.value.load(Relaxed);
            self.bind(stage, hash, e.buffer.load(Relaxed), if constant { 2 } else { (v & 15) as usize }, v >> 4);
        }
    }

    pub(crate) fn widened(&self, flags: u32, count: u64) {
        let kind = if flags & 2 != 0 { 0 } else if flags & 1 != 0 { 1 } else { 2 };
        self.widened[kind].fetch_add(count, Relaxed);
    }

    pub(crate) fn reads(&self, source: Read, n: u64) {
        self.reads[source as usize].fetch_add(n, Relaxed);
    }

    pub(crate) fn twin(&self, out: bool) {
        self.twins[usize::from(out)].fetch_add(1, Relaxed);
    }

    pub(crate) fn draw(&self, quad: Option<u8>) {
        if let Some(q) = quad {
            self.quad[q as usize].fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn frame(&self) {
        self.frames.fetch_add(1, Relaxed);
    }

    pub(crate) fn second(&self, frames: u32) {
        let means = |a: &[A]| csv(a.iter().map(|x| x.swap(0, Relaxed)), frames as f64);
        let binds = csv(self.totals.take(), frames as f64);
        let widened = means(&self.widened);
        let reads = means(&self.reads);
        let twins = means(&self.twins);
        let quad = means(&self.quad);
        let lost = csv(self.lost.iter().map(|x| x.load(Relaxed)), 1.0);
        tracing::info!("HC1 frames={frames} binds={binds} widened={widened} reads={reads} twins={twins} quad={quad} lost={lost}");
        self.window_frames.fetch_add(frames as u64, Relaxed);
        self.top_frames.fetch_add(frames as u64, Relaxed);
        self.seconds.fetch_add(1, Relaxed);
    }

    // Same windows as cardzones (including runs with timestamps off).
    pub(crate) fn programs(&self) {
        let frames = self.window_frames.swap(0, Relaxed);
        let top = self.seconds.load(Relaxed) >= 30;
        let mut rows = Vec::new();
        let mut leaders = Vec::new();
        for (i, p) in self.programs.iter().enumerate() {
            let hash = p.hash.load(Relaxed);
            if hash == 0 { continue; }
            let v = p.counts.take();
            let [n, bytes] = sums(&v);
            let stage = STAGES[i / PROGRAMS];
            if v.iter().any(|&x| x != 0) {
                rows.push(format!("{stage}/{hash:016x}/{}", csv(v, 1.0)));
                p.top[0].fetch_add(n, Relaxed);
                p.top[1].fetch_add(bytes, Relaxed);
            }
            if top {
                let [n, bytes] = p.top.each_ref().map(|x| x.swap(0, Relaxed));
                if n != 0 { leaders.push((n, bytes, stage, hash)); }
            }
        }
        tracing::info!("HCP frames={frames} rows={}", rows.join(";"));
        if top {
            self.seconds.store(0, Relaxed);
            let frames = self.top_frames.swap(0, Relaxed);
            leaders.sort_unstable_by(|a, b| b.cmp(a));
            let names: Vec<_> = leaders.iter().take(60).map(|(n,b,s,h)| format!("{s}/{h:016x}/{n},{b}")).collect();
            tracing::info!("HCT frames={frames} rows={}", names.join(";"));
        }
    }
}

fn sums(v: &[u64; WIDTH]) -> [u64; 2] {
    std::array::from_fn(|k| v[k..KINDS*2].iter().step_by(2).sum())
}

fn csv(values: impl IntoIterator<Item = u64>, frames: f64) -> String {
    values.into_iter().map(|x| if x == 0 || frames == 1.0 { x.to_string() }
        else { format!("{:.5}", x as f64 / frames) }).collect::<Vec<_>>().join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_keep_bytes_and_distinct_sizes_separate() {
        let c = Counts::default();
        for size in [4096, 4097, 65536, 65537, 262145] {
            c.add(3, 10, true, size);
        }
        c.add(0, 256, false, 4096);
        let v = c.take();
        assert_eq!(sums(&v), [6, 306]);
        assert_eq!(&v[2 * KINDS..], &[1; 5]);
        assert_eq!(c.take(), [0; WIDTH]);
        assert_eq!(csv([0, 1, 3], 2.0), "0,0.50000,1.50000");
    }

    #[test]
    fn concurrent_binds_are_distinct_per_program_and_frame() {
        let l = Lab::new();
        let id = (1 << 32) | 1024;
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..20 {
                        l.bind("pixel", "abcdef0123456789", id, 4, 32);
                    }
                });
            }
        });
        l.bind("vertex", "abcdef0123456789", id, 5, 64);
        l.frame();
        l.bind("pixel", "abcdef0123456789", id, 1, 128);
        let all = l.totals.take();
        assert_eq!(sums(&all), [82, 2752]);
        assert_eq!(all[2 * KINDS], 2);
        let slot = start_index(0xabcdef0123456789, PROGRAMS);
        let pixel = l.programs[3 * PROGRAMS + slot].counts.take();
        assert_eq!(pixel[2 * KINDS], 2);
        assert_eq!(sums(&pixel), [81, 2688]);
        assert_eq!(l.programs[PROGRAMS + slot].counts.take()[2 * KINDS], 1);
        assert_eq!(l.lost.each_ref().map(|x| x.load(Relaxed)), [0; 6]);
    }

    #[test]
    fn slot_reuse_does_not_charge_a_previous_mirror() {
        let l = Lab::new();
        let read = |slot| l.table_bind("pixel", "abcdef0123456789", slot, false);
        l.mirror(65536, 8, 1024, true);
        l.descriptor(16, 8, 3, 512);
        read(16);
        l.clear(16); // placed texture, structure, deferred null or unmake
        read(16);
        l.descriptor(16, 42, 4, 512); // untracked resource
        read(16);
        assert_eq!(sums(&l.totals.take()), [1, 512]);

        l.mirror(131072, 9, 2 << 20, true);
        l.descriptor(16, 9, 7, 100);
        read(16);
        l.clear(16);
        l.descriptor(16, 9, 8, 1025);
        l.descriptor(32, 9, 8, 2061);
        read(16);
        l.clear_heap(16, 32);
        read(16);
        read(32);
        assert_eq!(&l.totals.take()[14..18], &[1, 100, 2, 3086]);
        l.mirror(131072, 9, 2 << 20, false);
        assert!(l.lookup(33 << 2 | 1).is_none());
    }

    #[test]
    fn oversized_mirrors_cannot_corrupt_serials() {
        let l = Lab::new();
        l.mirror(65536, 8, 1 << 32, true);
        l.mirror(65536, 8, 1 << 32, false);
        l.bind("unknown", "bad", 1 << 32, 9, 64);
        assert!(l.lookup(8 << 2 | 2).is_none());
        assert_eq!(l.lost.each_ref().map(|x| x.load(Relaxed)), [1, 0, 0, 1, 0, 0]);
    }

    #[test]
    fn repeated_views_and_recycled_addresses() {
        let l = Lab::new();
        l.mirror(65536, 8, 65537, true);
        let id = l.lookup(2 << 2 | 1).unwrap().buffer.load(Relaxed);
        l.descriptor(16, 8, 4, 512);
        assert_eq!(l.lookup(16 << 2 | 3).unwrap().buffer.load(Relaxed), id);
        assert!(l.first(id >> 32, 0));
        assert!(!l.first(id >> 32, 0));
        assert!(l.first(id >> 32, 1));
        l.frame();
        assert!(l.first(id >> 32, 1));
        l.clear(16);
        l.mirror(65536, 8, 65537, false);
        assert!(l.lookup(16 << 2 | 3).is_none());
        assert!(l.lookup(2 << 2 | 1).is_none());
        l.mirror(65536, 8, 65537, true);
        assert_ne!(l.lookup(2 << 2 | 1).unwrap().buffer.load(Relaxed), id);
        l.widened(2, 2);
        l.widened(1, 1);
        l.widened(4, 3);
        assert_eq!(l.widened.each_ref().map(|x| x.load(Relaxed)), [2,1,3]);
    }
}
