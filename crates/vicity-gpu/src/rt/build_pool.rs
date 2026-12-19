//! Two disjoint free lists owned by Ready. Only GPU-finished objects can enter.
//! No clock, frame number or queue-local fence is a substitute for that rule.
use super::*;

const STEP: u64 = 64 << 10; // heaps::buffer placement granularity
const SCRATCH_LIMIT: u64 = 96 << 20;
const SLAB_LIMIT: u64 = 4 * SLAB;

pub(super) struct Pools {
    scratch: Pool<ID3D12Resource>,
    slabs: Pool<(u64, ID3D12Resource)>,
}

impl Pools {
    pub(super) fn configured(host: &crate::host::Host) -> Option<Self> {
        if std::env::var("VICITY_RT_SCRATCH_POOL").ok()?.trim() != "1" || !host.is_amd() {
            return None;
        }
        Some(Self { scratch: Pool::new(SCRATCH_LIMIT, 16), slabs: Pool::new(SLAB_LIMIT, 4) })
    }

    pub(super) fn summary(&self) {
        self.scratch.summary("scratch");
        self.slabs.summary("BLAS slabs");
    }
}

struct Pool<T> {
    idle: Mutex<Vec<(u64, T)>>,
    limit: u64,
    slots: usize,
    bytes: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl<T> Pool<T> {
    fn new(limit: u64, slots: usize) -> Self {
        Self {
            idle: Mutex::new(Vec::with_capacity(slots)),
            limit,
            slots,
            bytes: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    // Exact allocation class. Remove under the lock before giving out ownership.
    fn take(&self, size: u64, usable: impl Fn(&T) -> bool) -> Option<T> {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = idle.iter().rposition(|(n, item)| *n == size && usable(item)) {
            self.bytes.fetch_sub(size, Ordering::Relaxed);
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Some(idle.remove(i).1);
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn returning(&self, size: u64, item: T) -> Return<'_, T> {
        Return { pool: self, size, item: Some(item) }
    }

    fn put(&self, size: u64, item: T) {
        if size > self.limit {
            return;
        }
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        // Age out stale sizes. Release driver objects outside the pool lock.
        while idle.len() == self.slots || self.bytes.load(Ordering::Relaxed) > self.limit - size {
            let (n, old) = idle.remove(0);
            self.bytes.fetch_sub(n, Ordering::Relaxed);
            drop(idle);
            drop(old);
            idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        }
        idle.push((size, item));
        self.bytes.fetch_add(size, Ordering::Relaxed);
    }

    fn summary(&self, kind: &str) {
        let hits = self.hits.load(Ordering::Relaxed);
        tracing::info!(
            kind,
            hits,
            misses = self.misses.load(Ordering::Relaxed),
            bytes_pooled = self.bytes.load(Ordering::Relaxed),
            creations_avoided = hits,
            "host ray tracing: buffer pool since start"
        );
    }
}

// Owned by exactly one HostList recording (scratch), or by host::retire
// after the last reference to the last range is gone (whole slab).
struct Return<'a, T> {
    pool: &'a Pool<T>,
    size: u64,
    item: Option<T>,
}

impl<T> Drop for Return<'_, T> {
    fn drop(&mut self) {
        if let Some(item) = self.item.take() {
            self.pool.put(self.size, item);
        }
    }
}

fn active() -> Option<&'static Pools> {
    let ready = made()?;
    let pools = ready.buffers.as_ref()?;
    // Removal completes fences too. Never check out from a removed device.
    // SAFETY: plain status query on the owning Ready's device.
    unsafe { ready.device.GetDeviceRemovedReason() }.ok()?;
    Some(pools)
}

/// One whole UAV per record_jobs. Its builds keep their distinct aligned
/// offsets. HostList::hold lasts until reset after the final submission
/// (including repeats), or discard without execution. No cross-list alias.
pub(super) fn scratch(list: &HostList, size: u64) -> Option<u64> {
    let create = |n| buffer(n, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing scratch");
    if size <= SCRATCH_LIMIT && let Some(pools) = active() {
        let pool = &pools.scratch;
        // Round the logical width to the backing allocation already charged.
        let width = size.next_multiple_of(STEP);
        let resource = pool.take(width, |_| true).or_else(|| create(width))?;
        // SAFETY: a live UAV, held through all GPU uses below.
        let gpu = unsafe { resource.GetGPUVirtualAddress() };
        list.hold(Box::new(pool.returning(width, resource)));
        return Some(gpu);
    }
    let resource = create(size)?;
    list.keep(&resource);
    // SAFETY: the list holds this buffer.
    Some(unsafe { resource.GetGPUVirtualAddress() })
}

pub(super) fn slab(size: u64, top: bool) -> Option<ID3D12Resource> {
    if !top
        && size == SLAB
        && let Some(pools) = active()
        && let Some((_, resource)) = pools.slabs.take(size, |(gpu, _)| !crate::pager::meets_window(*gpu, size))
    {
        return Some(resource);
    }
    structure_buffer(size, "ray tracing prebuilt structures", false).map(|(r, _)| r)
}

pub(super) fn retire_slab(b: Slab) {
    if b.bottom_only && b.len == SLAB && let Some(pools) = active() {
        // Never reuse a live range, a title block, a reserved resource or
        // a TLAS slab. Reinsert only after all outstanding submissions land.
        crate::host::retire(pools.slabs.returning(b.len, (b.gpu, b.resource)));
    } else {
        crate::host::retire(b.resource);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_until_final_holder_and_discard() {
        let pool = Pool::new(2 * STEP, 2);
        let take = || pool.take(STEP, |_| true);
        let list = Arc::new(pool.returning(STEP, 1));
        let repeat = list.clone();
        drop(list);
        assert!(take().is_none());
        let unsubmitted = pool.returning(STEP, 2);
        drop(unsubmitted);
        assert_eq!(take(), Some(2));
        assert!(take().is_none());
        drop(repeat);
        assert_eq!(take(), Some(1));
        assert!(take().is_none());
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn simultaneous_recorders_cannot_both_claim_one_buffer() {
        let pool = Pool::new(STEP, 1);
        pool.put(STEP, 42);
        let start = std::sync::Barrier::new(2);
        let record = || {
            start.wait();
            pool.take(STEP, |_| true)
        };
        std::thread::scope(|s| {
            let other = s.spawn(record);
            let mut results = [record(), other.join().unwrap()];
            results.sort();
            assert_eq!(results, [None, Some(42)]);
        });
        assert_eq!(pool.hits.load(Ordering::Relaxed), 1);
        assert_eq!(pool.misses.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn retirement_exact_size_window_and_device_isolation() {
        let pool = Pool::new(2 * SLAB, 2);
        let retirement = pool.returning(SLAB, 7);
        assert!(pool.take(SLAB, |_| true).is_none());
        drop(retirement);
        assert!(pool.take(SLAB, |_| false).is_none());
        assert!(pool.take(2 * SLAB, |_| true).is_none());
        assert!(Pool::<u64>::new(SLAB, 1).take(SLAB, |_| true).is_none());
        assert_eq!(pool.take(SLAB, |id| *id == 7), Some(7));
    }

    #[test]
    fn caps_include_placement_and_age_out_old_classes() {
        let pool = Pool::new(4 * STEP, 2);
        pool.put(STEP, 1);
        pool.put(STEP, 2);
        pool.put(2 * STEP, 3);
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 3 * STEP);
        pool.put(5 * STEP, 4);
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 3 * STEP);
        pool.put(4 * STEP, 5);
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 4 * STEP);
        assert!(pool.take(STEP, |_| true).is_none());
        assert_eq!(pool.take(4 * STEP, |_| true), Some(5));
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 0);
    }
}
