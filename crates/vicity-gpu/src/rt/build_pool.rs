//! Two disjoint free lists owned by Ready. Only GPU-finished objects can enter.
//! No clock, frame number or queue-local fence is a substitute for that rule.
use super::*;
use crate::heaps::RtPool;

const STEP: u64 = 64 << 10; // heaps::buffer placement granularity
const SCRATCH_LIMIT: u64 = 96 << 20;
const SLAB_LIMIT: u64 = 4 * SLAB;

pub(super) struct Pools {
    scratch: Option<Pool<ID3D12Resource>>,
    slabs: Option<Pool<(u64, ID3D12Resource)>>,
}

impl Pools {
    pub(super) fn configured(host: &crate::host::Host) -> Option<Self> {
        let on = |name| std::env::var(name).is_ok_and(|v| v.trim() == "1");
        let scratch = on("VICITY_RT_SCRATCH_POOL");
        let slabs = on("VICITY_RT_SLAB_REUSE");
        ((scratch || slabs) && host.is_amd()).then(|| Self::new(scratch, slabs))
    }

    fn new(scratch: bool, slabs: bool) -> Self {
        Self {
            scratch: scratch.then(|| Pool::new(SCRATCH_LIMIT, 16, RtPool::Scratch)),
            slabs: slabs.then(|| Pool::new(SLAB_LIMIT, 4, RtPool::Slab)),
        }
    }

    pub(super) fn slabs_enabled(&self) -> bool {
        self.slabs.is_some()
    }

    pub(super) fn summary(&self) {
        if let Some(pool) = &self.scratch {
            pool.summary("scratch");
        }
        if let Some(pool) = &self.slabs {
            pool.summary("BLAS slabs");
        }
    }
}

struct Pool<T> {
    idle: Mutex<Vec<(u64, T, Option<usize>)>>,
    kind: RtPool,
    rejected: AtomicU64,
    limit: u64,
    slots: usize,
    bytes: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl<T> Pool<T> {
    fn new(limit: u64, slots: usize, kind: RtPool) -> Self {
        Self {
            idle: Mutex::new(Vec::with_capacity(slots)),
            kind,
            rejected: AtomicU64::new(0),
            limit,
            slots,
            bytes: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    // Exact allocation class. Remove under the lock before giving out ownership.
    fn take(&self, size: u64, usable: impl Fn(&T) -> bool) -> Option<(T, Option<usize>)> {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = idle.iter().rposition(|(n, item, _)| *n == size && usable(item)) {
            self.bytes.fetch_sub(size, Ordering::Relaxed);
            self.hits.fetch_add(1, Ordering::Relaxed);
            let (_, item, heap) = idle.remove(i);
            if let Some(id) = heap {
                self.kind.idle(id, size, false);
            }
            return Some((item, heap));
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn returning(&self, size: u64, item: T, heap: Option<usize>) -> Return<'_, T> {
        Return { pool: self, size, heap, item: Some(item) }
    }

    fn put(&self, size: u64, item: T, heap: Option<usize>) {
        if size > self.limit {
            return;
        }
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        // Age out stale sizes. Release driver objects outside the pool lock.
        while idle.len() == self.slots || self.bytes.load(Ordering::Relaxed) > self.limit - size {
            let (n, old, backing) = idle.remove(0);
            if let Some(id) = backing {
                self.kind.idle(id, n, false);
            }
            self.bytes.fetch_sub(n, Ordering::Relaxed);
            drop(idle);
            drop(old);
            idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        }
        // Reject a second backing heap even if still shared with active
        // users. Their eventual release can never put us over budget.
        if let Some(id) = heap && !self.kind.idle(id, size, true) {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            drop(idle);
            return;
        }
        idle.push((size, item, heap));
        self.bytes.fetch_add(size, Ordering::Relaxed);
    }

    fn summary(&self, kind: &str) {
        let hits = self.hits.load(Ordering::Relaxed);
        let (pinned, peak) = self.kind.pins();
        tracing::info!(
            heaps_pinned = pinned,
            peak_heaps_pinned = peak,
            pinned_bytes = pinned * crate::heaps::HEAP,
            peak_pinned_bytes = peak * crate::heaps::HEAP,
            heap_rejections = self.rejected.load(Ordering::Relaxed),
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
    heap: Option<usize>,
}

impl<T> Drop for Return<'_, T> {
    fn drop(&mut self) {
        if let Some(item) = self.item.take() {
            self.pool.put(self.size, item, self.heap);
        }
    }
}

#[derive(Default)]
pub(crate) struct ListBuffers {
    scratch: Vec<Return<'static, ID3D12Resource>>,
    leases: Vec<Arc<Lease>>,
}

impl ListBuffers {
    pub(super) fn keep(&mut self, lease: Arc<Lease>) {
        self.leases.push(lease);
    }

    pub(crate) fn clear(&mut self) {
        self.scratch.clear();
        self.leases.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.scratch.is_empty() && self.leases.is_empty()
    }
}

fn active<T>(select: impl FnOnce(&Pools) -> Option<&Pool<T>>) -> Option<&'static Pool<T>> {
    let ready = made()?;
    let pool = select(ready.buffers.as_ref()?)?;
    // Removal completes fences too. Never check out from a removed device.
    // SAFETY: plain status query on the owning Ready's device.
    unsafe { ready.device.GetDeviceRemovedReason() }.ok()?;
    Some(pool)
}

/// One whole UAV per record_jobs. Its builds keep their distinct aligned
/// offsets. The typed hold lasts until reset after the final submission
/// (including repeats), or discard without execution. No cross-list alias.
#[track_caller]
pub(super) fn scratch(list: &HostList, size: u64) -> Option<u64> {
    if size <= SCRATCH_LIMIT && let Some(pool) = active(|p| p.scratch.as_ref()) {
        // Round the logical width to the backing allocation already charged.
        let width = size.next_multiple_of(STEP);
        let (resource, heap) = pool.take(width, |_| true).or_else(|| {
            numbered_buffer(width, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing scratch")
        })?;
        // SAFETY: a live UAV, held through all GPU uses below.
        let gpu = unsafe { resource.GetGPUVirtualAddress() };
        list.rt_buffers(|b| b.scratch.push(pool.returning(width, resource, heap)));
        return Some(gpu);
    }
    let resource = buffer(size, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing scratch")?;
    list.keep(&resource);
    // SAFETY: the list holds this buffer.
    Some(unsafe { resource.GetGPUVirtualAddress() })
}

pub(super) fn slab(size: u64, top: bool) -> Option<(ID3D12Resource, Option<usize>)> {
    if !top
        && size == SLAB
        && let Some(pool) = active(|p| p.slabs.as_ref())
        && let Some(((_, resource), heap)) = pool.take(size, |(gpu, _)| !crate::pager::meets_window(*gpu, size))
    {
        return Some((resource, heap));
    }
    numbered_structure(size, "ray tracing prebuilt structures", false).map(|(r, _, heap)| (r, heap))
}

pub(super) fn retire_slab(b: Slab) {
    if b.bottom_only && b.len == SLAB && let Some(pool) = active(|p| p.slabs.as_ref()) {
        // Never reuse a live range, a title block, a reserved resource or
        // a TLAS slab. Reinsert only after all outstanding submissions land.
        crate::host::retire(pool.returning(b.len, (b.gpu, b.resource), b.heap));
    } else {
        crate::host::retire(b.resource);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_are_independent() {
        for scratch in [false, true] {
            for slabs in [false, true] {
                let pools = Pools::new(scratch, slabs);
                assert_eq!(pools.scratch.is_some(), scratch);
                assert_eq!(pools.slabs_enabled(), slabs);
            }
        }
    }

    #[test]
    fn exclusive_until_final_holder_and_discard() {
        let pool = Pool::new(2 * STEP, 2, RtPool::Scratch);
        let take = || pool.take(STEP, |_| true);
        let list = Arc::new(pool.returning(STEP, 1, None));
        let repeat = list.clone();
        drop(list);
        assert!(take().is_none());
        let unsubmitted = pool.returning(STEP, 2, None);
        drop(unsubmitted);
        assert_eq!(take(), Some((2, None)));
        assert!(take().is_none());
        drop(repeat);
        assert_eq!(take(), Some((1, None)));
        assert!(take().is_none());
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn simultaneous_recorders_cannot_both_claim_one_buffer() {
        let pool = Pool::new(STEP, 1, RtPool::Scratch);
        pool.put(STEP, 42, None);
        let start = std::sync::Barrier::new(2);
        let record = || {
            start.wait();
            pool.take(STEP, |_| true)
        };
        std::thread::scope(|s| {
            let other = s.spawn(record);
            let mut results = [record(), other.join().unwrap()];
            results.sort();
            assert_eq!(results, [None, Some((42, None))]);
        });
        assert_eq!(pool.hits.load(Ordering::Relaxed), 1);
        assert_eq!(pool.misses.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn retirement_exact_size_window_and_device_isolation() {
        let pool = Pool::new(2 * SLAB, 2, RtPool::Scratch);
        let retirement = pool.returning(SLAB, 7, None);
        assert!(pool.take(SLAB, |_| true).is_none());
        drop(retirement);
        assert!(pool.take(SLAB, |_| false).is_none());
        assert!(pool.take(2 * SLAB, |_| true).is_none());
        assert!(Pool::<u64>::new(SLAB, 1, RtPool::Scratch).take(SLAB, |_| true).is_none());
        assert_eq!(pool.take(SLAB, |id| *id == 7), Some((7, None)));
    }

    #[test]
    fn caps_include_placement_and_age_out_old_classes() {
        let pool = Pool::new(4 * STEP, 2, RtPool::Scratch);
        pool.put(STEP, 1, None);
        pool.put(STEP, 2, None);
        pool.put(2 * STEP, 3, None);
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 3 * STEP);
        pool.put(5 * STEP, 4, None);
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 3 * STEP);
        pool.put(4 * STEP, 5, None);
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 4 * STEP);
        assert!(pool.take(STEP, |_| true).is_none());
        assert_eq!(pool.take(4 * STEP, |_| true), Some((5, None)));
        assert_eq!(pool.bytes.load(Ordering::Relaxed), 0);
    }
}
