//! Fences: a 64-bit value and the events waiting for it. Nothing runs on a
//! GPU yet, so only signals (the title's, later our queues') move one.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::object::{self, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

pub(crate) const FENCE_IIDS: [Iid; 4] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Fence {
    object: Object,
    /// Titles also read it straight from memory, at the fence's GPU
    /// address.
    value: AtomicU64,
    flags: u32,
    /// Pending events and one-shot thresholds, serialized with set.
    waiters: Mutex<Vec<(u64, Completion)>>,
    /// Signalled whenever [`set`] publishes a new fence value so null-event
    /// blocking callers of `SetEventOnCompletion` wake without lost signals.
    changed: Condvar,
}

fn fence<'a>(this: This) -> &'a Fence {
    // SAFETY: called from fence methods only.
    unsafe { &*this.cast::<Fence>() }
}

pub(crate) extern "system" fn create(
    _: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::debug!(initial, flags, "fence: made");
    // Read now, so that a wait at the process's end needs no lock for it.
    wait_end_on();
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
        changed: Condvar::new(),
    });
    object::hand_out(FENCE, fence, iid, &FENCE_IIDS, out)
}

fn set_event(event: usize) {
    // SAFETY: the title passed an event handle.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void) };
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}
pub(crate) extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Fence>(this)
}

/// A reference of ours to a fence: what a queue holds back (a wait for the
/// fence, a signal of it) and a signal behind the flights sent to the card
/// (`crate::host::late_signal`) keep it, so the title may release the fence
/// before they are done without our reading freed memory. Ported from vodka
/// (LarpCity #3033, `FenceRef`, GPL-3.0-or-later), re-implemented here.
pub(crate) struct FenceRef(usize);

impl FenceRef {
    /// Takes a reference to `this`, one of our fences.
    pub(crate) fn retain(this: This) -> Self {
        object::add_ref(this);
        Self(this as usize)
    }

    pub(crate) fn this(&self) -> This {
        self.0 as This
    }

    /// The fence's address (what the reports and wait counts name).
    pub(crate) fn addr(&self) -> usize {
        self.0
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        // The last reference frees the fence.
        release(self.this());
    }
}

enum Completion {
    Event(usize),
    Threshold(Arc<AtomicBool>, Option<Arc<AtomicBool>>),
}

/// A signal in the relay line. Its publication also opens the gate for
/// waits ordered behind it, under the same lock as the threshold check.
pub(crate) struct DeferredSignal {
    fence: FenceRef,
    value: u64,
    pub(crate) published: Arc<AtomicBool>,
}

impl DeferredSignal {
    pub(crate) fn new(this: This, value: u64) -> Self {
        Self { fence: FenceRef::retain(this), value, published: Arc::new(AtomicBool::new(false)) }
    }

    pub(crate) fn publish(self) {
        publish(self.fence.this(), self.value, Some(&self.published));
    }
}

fn ready(after: &Option<Arc<AtomicBool>>) -> bool {
    after.as_ref().is_none_or(|done| done.load(Ordering::Acquire))
}

/// A pending wait owns its fence. The fence shares only the latch so
/// abandoning a wait can release the last reference without a cycle.
pub(crate) struct FenceWait {
    pub(crate) fence: FenceRef,
    pub(crate) target: u64,
    reached: Option<Arc<AtomicBool>>,
    after: Option<Arc<AtomicBool>>,
}

impl FenceWait {
    /// Check and arm under the signal lock. A queue behind earlier work
    /// must still check at the head, since that work can rewind the fence.
    pub(crate) fn request(this: This, target: u64, behind: bool, after: Option<Arc<AtomicBool>>) -> (u64, Option<Self>) {
        let mut wait = Self { fence: FenceRef::retain(this), target, reached: None, after };
        if behind {
            // Earlier work may consume this frame's signal and reset it.
            return (value(this), Some(wait));
        }
        let now = wait.arm();
        (now, wait.reached.is_some().then_some(wait))
    }

    fn arm(&mut self) -> u64 {
        let this = self.fence.this();
        let mut waiters = fence(this).waiters.lock().unwrap_or_else(|e| e.into_inner());
        let now = value(this);
        if !ready(&self.after) || now < self.target {
            let reached = Arc::new(AtomicBool::new(false));
            waiters.push((self.target, Completion::Threshold(reached.clone(), self.after.clone())));
            self.reached = Some(reached);
        }
        now
    }

    pub(crate) fn at_head(&mut self, after: impl FnOnce() -> Option<Arc<AtomicBool>>) -> bool {
        if self.reached.is_none() {
            self.after = after();
            self.arm();
            return self.reached.is_none();
        }
        self.met()
    }

    fn met(&self) -> bool {
        // Direct list writes bypass set. A direct crossing rewound before
        // release_held observes it is still missed.
        ready(&self.after) && value(self.fence.this()) >= self.target
            || self.reached.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

impl Drop for FenceWait {
    fn drop(&mut self) {
        // set removes reached waits. Unlink cancelled waits and those
        // satisfied by a direct write before releasing the fence.
        if let Some(flag) = &self.reached && !flag.load(Ordering::Acquire) {
            let mut waiters = fence(self.fence.this()).waiters.lock().unwrap_or_else(|e| e.into_inner());
            waiters.retain(|(_, w)| {
                !matches!(w, Completion::Threshold(other, _) if Arc::ptr_eq(other, flag))
            });
        }
    }
}

/// The title's call: the value.
extern "system" fn completed(this: This) -> u64 {
    let _zone = vicity_tracy::zone_fine!("fence: completed value");
    // Once the run's blocking waits have ended: `UINT64_MAX`, as D3D12 has
    // it for a removed device.
    if ENDING.ended() {
        return u64::MAX;
    }
    fence(this).value.load(Ordering::Acquire)
}
/// The value, for the layer's own looks.
pub(crate) fn value(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}
/// What a blocking wait answers when the run ends before its value comes:
/// D3D12's answer once the device is removed (`DXGI_ERROR_DEVICE_REMOVED`).
const DEVICE_REMOVED: HRESULT = 0x887A_0005_u32 as i32;

/// How often a blocking wait looks whether the run has ended ([`run_ended`]).
const LOOK_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

/// How long the run must look ended before the waits end: the host's own
/// failure ([`crate::host::fail`]), which keeps them, usually starts first.
const GONE_FOR: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 300 } else { 2000 });

/// [`wait_end_on`], read at the first fence's creation.
static WAIT_END: OnceLock<bool> = OnceLock::new();

/// Whether blocking fence waits end with the run ([`run_ended`]):
/// `VICITY_FENCE_WAIT_END=0` turns it off, and they then stay blocked until
/// the process ends them.
fn wait_end_on() -> bool {
    crate::perf_flags::env_bool(&WAIT_END, "VICITY_FENCE_WAIT_END", "blocking fence waits end with the run")
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// Whether the process is ending (`ExitProcess` has stopped its other
    /// threads): a BOOLEAN.
    fn RtlDllShutdownInProgress() -> u8;
}

/// The process is ending: every other thread, those that signal fences
/// among them, has been stopped, perhaps holding a lock. Takes no lock.
fn process_ending() -> bool {
    // SAFETY: a plain query.
    unsafe { RtlDllShutdownInProgress() != 0 }
}

/// Why no signal may come any more, if none can: the host device is
/// removed and nothing ends the run for it ([`crate::host::failing`]: a
/// failure that ends the process with its reports keeps the waits blocked
/// until it is done).
fn run_ended() -> Option<&'static str> {
    if !wait_end_on() || crate::host::failing() || !crate::host::device_gone() {
        return None;
    }
    Some("the host device is removed")
}

/// The end of blocking waits: once `ended`, a blocking wait whose value has
/// not come returns [`DEVICE_REMOVED`] instead of blocking, and the ones
/// blocked then (`blocked`: their fences, once per waiter) are woken.
struct Ending {
    ended: AtomicBool,
    blocked: Mutex<Vec<usize>>,
}

impl Ending {
    const fn new() -> Self {
        Self { ended: AtomicBool::new(false), blocked: Mutex::new(Vec::new()) }
    }

    fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    /// Ends the waits: `ended` is set before `blocked` is taken, so a
    /// waiter that registers after this sees it, and each fence's lock is
    /// taken before its waiters are woken, so one that read `ended` false
    /// is already waiting when the wake comes. Call it holding no fence's
    /// lock.
    fn end(&self, why: &str) {
        if self.ended.swap(true, Ordering::SeqCst) {
            return;
        }
        let blocked = self.blocked.lock().unwrap_or_else(|e| e.into_inner());
        for &fence in blocked.iter() {
            // SAFETY: a fence a waiter is blocked in: the waiter is inside
            // the title's call on it, and takes itself off `blocked` (this
            // lock) before it returns.
            let fence = unsafe { &*(fence as *const Fence) };
            drop(fence.waiters.lock().unwrap_or_else(|e| e.into_inner()));
            fence.changed.notify_all();
        }
        let count = blocked.len();
        drop(blocked);
        tracing::warn!(why, blocked = count, "fence: blocking waits end, no signal can come");
    }
}

/// The run's.
static ENDING: Ending = Ending::new();

/// A waiter on `blocked` for as long as it lives.
struct Blocked<'a>(&'a Ending, usize);

impl<'a> Blocked<'a> {
    fn enter(ending: &'a Ending, fence: &Fence) -> Self {
        let at = fence as *const Fence as usize;
        ending.blocked.lock().unwrap_or_else(|e| e.into_inner()).push(at);
        Self(ending, at)
    }
}

impl Drop for Blocked<'_> {
    fn drop(&mut self) {
        let mut blocked = self.0.blocked.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = blocked.iter().position(|&f| f == self.1) {
            blocked.swap_remove(i);
        }
    }
}

/// Whether the run's blocking fence waits have ended (the host device is
/// removed, `VICITY_FENCE_WAIT_END`).
pub fn waits_ended() -> bool {
    ENDING.ended()
}

impl Fence {
    /// Blocks until `self.value` reaches at least `value` (`SetEventOnCompletion`
    /// with a null event handle), or `ending` ends the waits
    /// ([`DEVICE_REMOVED`]): a blocked waiter asks `gone` every [`LOOK_EVERY`]
    /// whether the run has ended, and ends `ending` once it has said so for
    /// [`GONE_FOR`]. Invokes `settle` once
    /// without holding `self.waiters` when `value` has not been reached yet, then
    /// waits on `self.changed` under `self.waiters` so signals from [`set`] cannot
    /// be lost. Nothing is held while blocked (`Condvar::wait` lets the lock
    /// go) and `gone` is asked with no lock held.
    fn wait_null_event_with(
        &self,
        value: u64,
        ending: &Ending,
        gone: impl Fn() -> Option<&'static str>,
        settle: impl FnOnce(),
    ) -> HRESULT {
        if ending.ended() {
            return if self.value.load(Ordering::Acquire) >= value { S_OK } else { DEVICE_REMOVED };
        }
        let (_, Some(wait)) = FenceWait::request(std::ptr::from_ref(self).cast(), value, false, None) else {
            return S_OK;
        };
        if ending.ended() {
            return DEVICE_REMOVED;
        }
        settle();
        let _blocked = Blocked::enter(ending, self);
        let mut gone_since = None;
        let reached = loop {
            let waiters = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
            let (waiters, _) = self
                .changed
                .wait_timeout_while(waiters, LOOK_EVERY, |_| {
                    !wait.met() && !ending.ended()
                })
                .unwrap_or_else(|e| e.into_inner());
            let reached = wait.met();
            drop(waiters);
            if reached || ending.ended() {
                break reached;
            }
            match gone() {
                Some(why) => {
                    if gone_since.get_or_insert_with(std::time::Instant::now).elapsed() >= GONE_FOR {
                        ending.end(why);
                    }
                }
                None => gone_since = None,
            }
        };
        if reached { S_OK } else { DEVICE_REMOVED }
    }
}

extern "system" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    let _zone = vicity_tracy::zone!("fence: SetEventOnCompletion");
    let fence = fence(this);
    if event.is_null() {
        // The process is ending and no signal can come: answered with no
        // lock taken and nothing logged (a stopped thread may hold either).
        if process_ending() {
            if fence.value.load(Ordering::Acquire) >= value {
                return S_OK;
            }
            if WAIT_END.get() == Some(&true) {
                return DEVICE_REMOVED;
            }
        }
        return fence.wait_null_event_with(value, &ENDING, run_ended, || {
            // With submissions sent to the card and not waited for
            // (`crate::host::late`) the signal may be behind them: settle
            // them without holding `fence.waiters` before blocking.
            if crate::host::late() {
                crate::host::settle_for_fence();
            }
        });
    }
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    if fence.value.load(Ordering::Acquire) >= value {
        set_event(event as usize);
        return S_OK;
    }
    waiters.push((value, Completion::Event(event as usize)));
    #[cfg(feature = "diagnostics")]
    crate::copystat::fence_asked(event as usize);
    S_OK
}
/// Moves the fence to `value` and sets the events that waited for it.
pub(crate) fn set(this: This, value: u64) {
    publish(this, value, None);
}

fn publish(this: This, value: u64, published: Option<&AtomicBool>) {
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    fence.value.store(value, Ordering::Release);
    if let Some(done) = published {
        // A queue observing true must also see this value or a later one.
        done.store(true, Ordering::Release);
    }
    crate::framewaits::reached(this as usize, value);
    waiters.retain(|(wanted, completion)| {
        if *wanted > value {
            return true;
        }
        match completion {
            Completion::Event(event) => {
                set_event(*event);
                #[cfg(feature = "diagnostics")]
                crate::copystat::fence_set(*event);
            }
            Completion::Threshold(flag, after) => {
                if !ready(after) {
                    return true;
                }
                flag.store(true, Ordering::Release);
            }
        }
        false
    });
    drop(waiters);
    fence.changed.notify_all();
    if TITLE_WAITS.load(Ordering::Relaxed) {
        // SAFETY: wakes threads blocked in [`wait_on_value`] on the
        // fence's value; any address may be passed.
        unsafe { windows_sys::Win32::System::Threading::WakeByAddressAll((&raw const fence.value).cast()) };
    }
}
pub(crate) extern "system" fn signal(this: This, value: u64) -> HRESULT {
    set(this, value);
    // A queue may have waited for it: what it held runs now.
    crate::queue::release_held(crate::queue::Releaser::Fence);
    S_OK
}

/// Whether the title's own fence wait is ours (`apps/vicity` `hooks.rs`
/// `fence_wait`, `VICITY_TITLE_FENCE_WAIT=1`): [`set`] then wakes the threads
/// it blocks on a fence's value.
static TITLE_WAITS: AtomicBool = AtomicBool::new(false);

/// The title's fence wait blocks in [`wait_on_value`] from now on.
pub fn wake_title_waits() {
    TITLE_WAITS.store(true, Ordering::Relaxed);
}

/// Blocks until the value at `at` (a fence's value, from its GPU address)
/// is no longer `seen`, or `ms` pass: woken by [`set`] once
/// [`wake_title_waits`]. False on the time passing.
///
/// # Safety
///
/// `at` is a live, aligned 64-bit value for the length of the call.
pub unsafe fn wait_on_value(at: *const AtomicU64, seen: u64, ms: u32) -> bool {
    // SAFETY: by contract; `seen` is ours.
    unsafe {
        windows_sys::Win32::System::Threading::WaitOnAddress(at.cast(), (&raw const seen).cast(), size_of::<u64>(), ms) != 0
    }
}

extern "system" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}
/// Where the value lives (GPU addresses are CPU addresses).
extern "system" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

/// IUnknown 3, object 4, device child 1, fence 3, fence 1 (2, a console
/// one among them).
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = completed as *const (); // 0x40
    f[9] = set_event_on_completion as *const (); // 0x48
    f[10] = signal as *const (); // 0x50
    f[11] = creation_flags as *const (); // 0x58
    f[12] = gpu_address as *const (); // 0x60
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::{Duration, Instant};

    struct TestFence(This);
    // SAFETY: `Fence` synchronizes all mutable fields via atomics, `Mutex`, and `Condvar`.
    unsafe impl Send for TestFence {}
    unsafe impl Sync for TestFence {}

    impl TestFence {
        fn new(initial: u64) -> Self {
            let mut out: This = std::ptr::null();
            let hr = create(std::ptr::null(), initial, 0, &FENCE_IIDS[0], &mut out);
            assert_eq!(hr, S_OK);
            assert!(!out.is_null());
            Self(out)
        }

        fn ptr(&self) -> This {
            self.0
        }
    }

    impl Drop for TestFence {
        fn drop(&mut self) {
            release(self.0);
        }
    }

    fn wait_until_true(flag: &AtomicBool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !flag.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    #[test]
    fn null_event_returns_immediately_when_value_already_reached() {
        let f = TestFence::new(5);
        assert_eq!(set_event_on_completion(f.ptr(), 5, std::ptr::null_mut()), S_OK);
        assert_eq!(set_event_on_completion(f.ptr(), 3, std::ptr::null_mut()), S_OK);
    }

    #[test]
    fn null_event_blocks_until_set_reaches_target_value() {
        let f = Arc::new(TestFence::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let f_w = Arc::clone(&f);
        let done_w = Arc::clone(&done);

        let waiter = std::thread::spawn(move || {
            let hr = set_event_on_completion(f_w.ptr(), 5, std::ptr::null_mut());
            done_w.store(true, Ordering::Release);
            hr
        });

        // Intermediate value below target must not unblock the waiter.
        set(f.ptr(), 3);
        std::thread::sleep(Duration::from_millis(20));
        assert!(!done.load(Ordering::Acquire));

        set(f.ptr(), 5);
        assert!(wait_until_true(&done, Duration::from_secs(2)));
        assert_eq!(waiter.join().unwrap(), S_OK);
    }

    #[test]
    fn null_event_wakes_multiple_waiters_at_their_respective_thresholds() {
        let f = Arc::new(TestFence::new(0));
        let done_3 = Arc::new(AtomicBool::new(false));
        let done_5_a = Arc::new(AtomicBool::new(false));
        let done_5_b = Arc::new(AtomicBool::new(false));

        let spawn_waiter = |target: u64, flag: &Arc<AtomicBool>| {
            let f = Arc::clone(&f);
            let flag = Arc::clone(flag);
            std::thread::spawn(move || {
                let hr = set_event_on_completion(f.ptr(), target, std::ptr::null_mut());
                flag.store(true, Ordering::Release);
                hr
            })
        };

        let w3 = spawn_waiter(3, &done_3);
        let w5a = spawn_waiter(5, &done_5_a);
        let w5b = spawn_waiter(5, &done_5_b);

        set(f.ptr(), 3);
        assert!(wait_until_true(&done_3, Duration::from_secs(2)));
        std::thread::sleep(Duration::from_millis(20));
        assert!(!done_5_a.load(Ordering::Acquire));
        assert!(!done_5_b.load(Ordering::Acquire));

        set(f.ptr(), 5);
        assert!(wait_until_true(&done_5_a, Duration::from_secs(2)));
        assert!(wait_until_true(&done_5_b, Duration::from_secs(2)));
        assert_eq!(w3.join().unwrap(), S_OK);
        assert_eq!(w5a.join().unwrap(), S_OK);
        assert_eq!(w5b.join().unwrap(), S_OK);
    }

    #[test]
    fn null_event_remembers_a_signal_before_a_rewind() {
        let f = TestFence::new(0);
        let state = fence(f.ptr());
        let ending = Ending::new();
        let hr = state.wait_null_event_with(7, &ending, || Some("bounded regression test"), || {
            set(f.ptr(), 7);
            set(f.ptr(), 2);
        });
        assert_eq!(hr, S_OK);
        assert_eq!(completed(f.ptr()), 2);
        let (_, later) = FenceWait::request(f.ptr(), 7, false, None);
        assert!(!later.unwrap().met());
        assert_eq!(state.wait_null_event_with(7, &ending, || Some("timeout"), || {
            state.value.store(7, Ordering::Release);
        }), S_OK);
        assert!(state.waiters.lock().unwrap().is_empty());
    }

    #[test]
    fn null_event_does_not_lose_signal_between_initial_check_and_wait() {
        // Exercises the window between the initial registration and entering
        // `Condvar::wait` (including confirming `settle` runs without holding
        // `waiters`, so calling `set` inside or concurrently with `settle`
        // cannot deadlock or lose the wakeup).
        let f = Arc::new(TestFence::new(0));
        let settle_calls = AtomicUsize::new(0);
        let ptr = f.ptr();
        let hr = fence(ptr).wait_null_event_with(7, &Ending::new(), || None, || {
            settle_calls.fetch_add(1, Ordering::Relaxed);
            set(ptr, 7);
        });
        assert_eq!(hr, S_OK);
        assert_eq!(settle_calls.load(Ordering::Relaxed), 1);

        // Repeated concurrent check-to-wait stress rounds: signaller races
        // directly against the waiter entering `wait_null_event_with`.
        for round in 1..=64u64 {
            let target = 10 + round;
            let f_s = Arc::clone(&f);
            let signaller = std::thread::spawn(move || {
                set(f_s.ptr(), target);
            });
            let hr = fence(f.ptr()).wait_null_event_with(target, &Ending::new(), || None, || {
                std::thread::yield_now();
            });
            assert_eq!(hr, S_OK);
            signaller.join().unwrap();
        }
    }

    /// Waits until `count` waiters are blocked under `ending`.
    fn wait_until_blocked(ending: &Ending, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while ending.blocked.lock().unwrap().len() != count {
            assert!(Instant::now() < deadline, "no waiter blocked");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn null_event_waiter_is_released_when_the_run_ends() {
        let f = TestFence::new(0);
        let ending = Ending::new();
        std::thread::scope(|s| {
            let waiter = s.spawn(|| fence(f.ptr()).wait_null_event_with(5, &ending, || None, || {}));
            wait_until_blocked(&ending, 1);
            assert!(!waiter.is_finished());
            let started = Instant::now();
            ending.end("test");
            assert_eq!(waiter.join().unwrap(), DEVICE_REMOVED);
            assert!(started.elapsed() < Duration::from_secs(1));
        });
        assert!(ending.blocked.lock().unwrap().is_empty());
        // The value did not move: the end released the waiter, not a signal.
        assert_eq!(value(f.ptr()), 0);
    }

    #[test]
    fn a_blocked_waiter_sees_the_device_gone_and_releases_the_others() {
        let f = TestFence::new(0);
        let other = TestFence::new(0);
        let ending = Ending::new();
        let removed = AtomicBool::new(false);
        let gone = || removed.load(Ordering::Acquire).then_some("test: device removed");
        std::thread::scope(|s| {
            let first = s.spawn(|| fence(f.ptr()).wait_null_event_with(5, &ending, gone, || {}));
            let second = s.spawn(|| fence(other.ptr()).wait_null_event_with(5, &ending, || None, || {}));
            wait_until_blocked(&ending, 2);
            // Still blocked over several looks while the device is there.
            std::thread::sleep(LOOK_EVERY * 3);
            assert!(!first.is_finished() && !second.is_finished());
            let started = Instant::now();
            removed.store(true, Ordering::Release);
            assert_eq!(first.join().unwrap(), DEVICE_REMOVED);
            assert_eq!(second.join().unwrap(), DEVICE_REMOVED);
            let took = started.elapsed();
            assert!(took >= GONE_FOR && took < GONE_FOR + LOOK_EVERY * 20, "{took:?}");
        });
        assert!(ending.ended());
    }

    #[test]
    fn after_the_end_waits_return_at_once() {
        let f = TestFence::new(3);
        let ending = Ending::new();
        ending.end("test");
        let settled = AtomicBool::new(false);
        let settle = || settled.store(true, Ordering::Relaxed);
        // Reached: as before.
        assert_eq!(fence(f.ptr()).wait_null_event_with(3, &ending, || None, settle), S_OK);
        // Not reached: no block and no settling.
        assert_eq!(fence(f.ptr()).wait_null_event_with(4, &ending, || None, settle), DEVICE_REMOVED);
        assert!(!settled.load(Ordering::Relaxed));
        assert!(ending.blocked.lock().unwrap().is_empty());
    }

    #[test]
    fn the_end_racing_a_waiter_never_leaves_it_blocked() {
        let f = TestFence::new(0);
        for round in 0..64 {
            let ending = Ending::new();
            std::thread::scope(|s| {
                let waiter = s.spawn(|| fence(f.ptr()).wait_null_event_with(1, &ending, || None, std::thread::yield_now));
                if round % 2 == 0 {
                    std::thread::yield_now();
                }
                ending.end("test");
                assert_eq!(waiter.join().unwrap(), DEVICE_REMOVED);
            });
        }
    }

    #[test]
    fn a_signal_reaches_a_waiter_while_another_fence_is_waited_for() {
        // `set` of one fence takes only that fence's lock: a waiter blocked
        // on another holds nothing it needs.
        let f = TestFence::new(0);
        let other = TestFence::new(0);
        let ending = Ending::new();
        std::thread::scope(|s| {
            let blocked = s.spawn(|| fence(other.ptr()).wait_null_event_with(9, &ending, || None, || {}));
            let waiter = s.spawn(|| fence(f.ptr()).wait_null_event_with(2, &ending, || None, || {}));
            wait_until_blocked(&ending, 2);
            set(f.ptr(), 2);
            assert_eq!(waiter.join().unwrap(), S_OK);
            assert!(!blocked.is_finished());
            set(other.ptr(), 9);
            assert_eq!(blocked.join().unwrap(), S_OK);
        });
        assert!(ending.blocked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_wait_on_the_value_is_woken_by_a_signal() {
        wake_title_waits();
        let f = TestFence::new(0);
        let at = &fence(f.ptr()).value;
        std::thread::scope(|s| {
            let waiter = s.spawn(|| {
                let started = Instant::now();
                // Long enough that only the wake ends it in time; a
                // spurious return looks again.
                while at.load(Ordering::Acquire) == 0 {
                    // SAFETY: the test fence's value lives through the scope.
                    unsafe { wait_on_value(at, 0, 10_000) };
                }
                started.elapsed()
            });
            std::thread::sleep(Duration::from_millis(20));
            set(f.ptr(), 1);
            assert!(waiter.join().unwrap() < Duration::from_secs(5));
        });
    }

    #[test]
    fn non_null_event_registration_and_signal_behavior_unchanged() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let f = TestFence::new(1);
        // SAFETY: creating an unnamed manual-reset Win32 event.
        let ev_already = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let ev_later = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!ev_already.is_null() && !ev_later.is_null());

        assert_eq!(set_event_on_completion(f.ptr(), 1, ev_already), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_already, 0) }, WAIT_OBJECT_0);

        assert_eq!(set_event_on_completion(f.ptr(), 4, ev_later), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 0) }, WAIT_TIMEOUT);

        set(f.ptr(), 4);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 1000) }, WAIT_OBJECT_0);

        unsafe {
            CloseHandle(ev_already);
            CloseHandle(ev_later);
        }
    }
}
