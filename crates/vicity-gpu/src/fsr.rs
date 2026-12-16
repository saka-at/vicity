//! AMD FSR in place of the title's FidelityFX upscaler: the second answer
//! of [`crate::dlss`], whose four entry points pass a context made for FSR
//! here. The title's descriptions are FidelityFX's public API, the same
//! structures AMD's PC runtime takes ([`crate::ffx`]), so FSR is the title's
//! own calls passed on with what names the console replaced by the host's:
//! the backend description, the command list and the resources.
//!
//! The runtime picks the newest upscaler the card has (FSR 4 on the AMD
//! cards that have it, else FSR 3.1); [`version`] says which.
//!
//! AMD's documents ask that every input be readable by a compute shader
//! when the dispatch is recorded, and the output writable
//! (`super-resolution-upscaler.md`, "Input resources"). A title texture's
//! host texture is driven by enhanced barriers alone (`crate::barriers`),
//! and is in the layout the title's barriers leave it in: the state the
//! title states in the description. So each resource is stated as the
//! title states it where that holds the read or unordered access the
//! runtime needs; one stated without (the title's reactive and
//! transparency masks, left as its mask pass wrote them,
//! `gctx_ffx_dispatch_pass_q`) is moved for the
//! dispatch and back by a transition of the title's kind
//! ([`crate::barriers::title_transition`]). Not known, the SDK having no
//! backend source: whether the runtime records barriers of its own on what
//! it is handed.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::Interface;

use crate::ffx::{self, Header};
use crate::object::This;

/// `ffxCreateContextDescUpscale`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    message: Option<Message>,
}

/// `ffxCreateContextDescUpscaleVersion`: the version of the headers the
/// descriptions' layout is from.
#[repr(C)]
struct UpscaleVersion {
    header: Header,
    version: u32,
}

/// `ffxApiMessage`.
type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

/// `ffxDispatchDescUpscale` (its booleans as bytes, as the title writes
/// them).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    /// Colour, depth, motion vectors, exposure, reactive, transparency and
    /// composition, output.
    resources: [ffx::Resource; 7],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<ffx::Resource>() == 0x30);
    assert!(std::mem::size_of::<CreateUpscale>() == 0x30);
    assert!(std::mem::offset_of!(DispatchUpscale, jitter) == 0x168);
    assert!(std::mem::offset_of!(DispatchUpscale, sharpness) == 0x18C);
    assert!(std::mem::offset_of!(DispatchUpscale, reset) == 0x198);
    assert!(std::mem::size_of::<DispatchUpscale>() == 0x1B0);
};

const OUTPUT: usize = 6;
/// The inputs the dispatch cannot do without: colour, depth, motion
/// vectors.
const REQUIRED: [usize; 3] = [0, 1, 2];

/// `FFX_UPSCALE_ENABLE_*` create flags the frame generation is told.
const DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const MV_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;

/// The runtime's answer, at the first ask.
static PREPARED: OnceLock<Result<String, String>> = OnceLock::new();

/// Makes the runtime ready ([`crate::ffx::prepare`]) and checks that it
/// offers an upscaler on the host device. Ok: the line to print; Err: why
/// FSR is not used.
pub fn prepare() -> Result<String, String> {
    PREPARED
        .get_or_init(|| {
            let line = ffx::prepare()?;
            if ffx::versions(ffx::CREATE_UPSCALE).is_empty() {
                return Err(format!("the FidelityFX runtime offers no upscaler on this device ({line})"));
            }
            Ok(line)
        })
        .clone()
}

/// FSR can answer: [`prepare`] found the runtime and an upscaler.
pub fn ready() -> bool {
    PREPARED.get().is_some_and(Result::is_ok)
}

/// The version the last context made runs, as the runtime names it.
static RUNNING: Mutex<Option<String>> = Mutex::new(None);

/// The FSR version that answers: the one the last context made runs, else
/// the newest the runtime offers (the one it picks).
pub fn version() -> Option<String> {
    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // What the runtime offers is asked once: the F3 panel asks every 500 ms, upscaler off too, and a native query on
    // the display thread each time made frame spikes. (Ported from Jaxe v2026.12.11.1.)
    static OFFERED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    running.or_else(|| {
        if !ready() {
            return None;
        }
        OFFERED.get_or_init(|| ffx::versions(ffx::CREATE_UPSCALE).into_iter().next().map(|v| v.1)).clone()
    })
}

/// The runtime's context. Destroyed when the last share goes: the title's
/// context's, and each host list's that recorded a dispatch of it
/// ([`crate::host::HostList::hold`]), let go once it has run: the runtime
/// releases its resources at once.
struct Runtime {
    /// One caller at a time (`crate::ffx::Api`).
    context: Mutex<ffx::Context>,
}

// SAFETY: the runtime's handle, used under its lock.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        let Some(api) = ffx::api() else { return };
        let context = self.context.get_mut().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a context the runtime made, used by nothing still to run.
        let result = unsafe { (api.destroy)(context, std::ptr::null()) };
        if result != ffx::OK {
            tracing::warn!(result, "FSR: a context could not be destroyed");
        }
        DESTROYED.fetch_add(1, Relaxed);
    }
}

/// The FSR side of a context the title made: the runtime's, if it made one.
pub(crate) struct Context {
    runtime: Option<Arc<Runtime>>,
    /// The version its runtime context runs, as the runtime names it (`None`: none made, or not said).
    running: Option<String>,
}

impl Context {
    /// The version this context runs (unlike [`version`], never the one the runtime would pick).
    pub(crate) fn running(&self) -> Option<&str> {
        self.running.as_deref()
    }
}

/// Since the start: contexts made and destroyed, and refused.
static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: dispatches recorded, failed, and with nothing
/// recorded (no host list, resource or context).
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// The runtime's messages, the first 50.
unsafe extern "C" fn message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    let mut len = 0;
    // SAFETY: the runtime passes a terminated string, valid for the call.
    while unsafe { text.add(len).read() } != 0 {
        len += 1;
    }
    // SAFETY: `len` characters, read above.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    let kind = if kind == 0 { "error" } else { "warning" };
    tracing::warn!(kind, "FSR: the runtime says: {}", text.trim_end());
}

/// The version description in the chain of the title's creation, if it has
/// one.
fn title_version(desc: *const u8) -> Option<u32> {
    // SAFETY: the title's description, its header first.
    let mut next = unsafe { desc.cast::<Header>().read_unaligned() }.next;
    // (The title chains two: its console backend's and the version.)
    for _ in 0..8 {
        if next.is_null() {
            return None;
        }
        // SAFETY: a description of the title's chain.
        let header = unsafe { next.read_unaligned() };
        if header.kind == ffx::CREATE_UPSCALE_VERSION {
            // SAFETY: `ffxCreateContextDescUpscaleVersion`.
            return Some(unsafe { next.cast::<UpscaleVersion>().read_unaligned() }.version);
        }
        next = header.next;
    }
    None
}

/// The title's `ffxCreateContextDescUpscale` made on the PC runtime: its
/// flags and sizes, its version description, the host device's backend in
/// place of its console's, and a message callback of ours (the title gives
/// none). Returns the context and the runtime's result; a refused context
/// has no runtime, and its dispatches record nothing.
pub(crate) fn create(desc: *const u8) -> (Context, u32) {
    let _zone = vicity_tracy::zone!("upscaler: FSR context");
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<CreateUpscale>().read_unaligned() };
    let refused = |why: &str, result: u32| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!(
            result,
            "FSR: the title's upscaler context was not made: {why}; its dispatches record nothing and the output keeps \
             what it had"
        );
        (Context { runtime: None, running: None }, if result == ffx::OK { ffx::ERROR } else { result })
    };
    let Some(api) = ffx::api() else { return refused("no FidelityFX runtime", ffx::ERROR) };
    let Some(mut backend) = ffx::backend() else { return refused("no host device", ffx::ERROR) };
    let version = title_version(desc);
    let mut version_desc = UpscaleVersion { header: Header::new(ffx::CREATE_UPSCALE_VERSION), version: version.unwrap_or(0) };
    let mut override_desc = std::env::var("VICITY_FSR_VERSION")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .and_then(|want| {
            ffx::versions(ffx::CREATE_UPSCALE)
                .into_iter()
                .find(|(_, name)| name == &want || name.starts_with(&format!("{want}.")))
                .map(|(id, name)| {
                    tracing::info!(requested = %want, selected = %name, id = format_args!("{id:#x}"), "FSR: overriding upscaler version (VICITY_FSR_VERSION)");
                    ffx::OverrideVersion {
                        header: Header::new(ffx::OVERRIDE_VERSION),
                        version_id: id,
                    }
                })
        });
    if version.is_some() {
        // Linked from its end: the override after the version, then the version after the backend.
        if let Some(ref mut ov) = override_desc {
            version_desc.header.next = &mut ov.header;
        }
        backend.header.next = &mut version_desc.header;
    } else if let Some(ref mut ov) = override_desc {
        backend.header.next = &mut ov.header;
    }
    let mut create = CreateUpscale {
        header: Header { kind: ffx::CREATE_UPSCALE, next: &mut backend.header },
        flags: title.flags,
        max_render: title.max_render,
        max_upscale: title.max_upscale,
        message: Some(message as Message),
    };
    let mut context: ffx::Context = std::ptr::null_mut();
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the FSR context is made");
    // SAFETY: the runtime's call with a chain of our descriptions, alive
    // for the call.
    let result = unsafe { (api.create)(&mut context, &mut create.header, std::ptr::null()) };
    memory("right after the FSR context is made");
    if result != ffx::OK || context.is_null() {
        return refused("the runtime refused it", result);
    }
    CREATED.fetch_add(1, Relaxed);
    let running = ffx::provider(&mut context);
    tracing::info!(
        flags = format_args!("{:#x}", title.flags),
        max_render = format_args!("{}x{}", title.max_render[0], title.max_render[1]),
        max_upscale = format_args!("{}x{}", title.max_upscale[0], title.max_upscale[1]),
        headers = version.map_or("none".to_owned(), |v| format!("{}.{}.{}", v >> 22, (v >> 12) & 0x3FF, v & 0xFFF)),
        runs = running.as_deref().unwrap_or("?"),
        "FSR: the title's upscaler context made"
    );
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = running.clone();
    (Context { runtime: Some(Arc::new(Runtime { context: Mutex::new(context) })), running }, ffx::OK)
}

/// `ffxQuery` on an FSR context: the jitter phase count, jitter offset and
/// memory queries passed to the runtime on its context, with no chain (each
/// is a header, plain values and out pointers into the title's memory).
/// None: not passed (no runtime context, or another query), for
/// [`crate::dlss::query`] to answer.
pub(crate) fn query(ctx: &Context, desc: *mut u8) -> Option<u32> {
    let runtime = ctx.runtime.as_ref()?;
    let api = ffx::api()?;
    // SAFETY: the title's description, its header first.
    let kind = unsafe { desc.cast::<Header>().read_unaligned() }.kind;
    let size = match kind {
        ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT => 0x20,
        ffx::QUERY_UPSCALE_JITTER_OFFSET => 0x28,
        ffx::QUERY_UPSCALE_GPU_MEMORY => 0x18,
        _ => return None,
    };
    let mut copy = [0u64; 5];
    // SAFETY: the title's description of `size` bytes, into ours of 40.
    unsafe { std::ptr::copy_nonoverlapping(desc.cast_const(), copy.as_mut_ptr().cast::<u8>(), size) };
    copy[1] = 0;
    let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the runtime's context and a description of the type it names.
    Some(unsafe { (api.query)(&mut *context, copy.as_mut_ptr().cast()) })
}

/// `FfxApiResourceState` bits as the legacy D3D12 states the runtime's
/// barriers give them (`ffxGetDX12StateFromResourceState`).
fn legacy_state(state: u32) -> u32 {
    const MAP: [(u32, u32); 9] = [
        (ffx::STATE_UNORDERED_ACCESS, 0x8),
        (ffx::STATE_COMPUTE_READ, 0x40),
        (1 << 3, 0x80),   // pixel read
        (1 << 4, 0x800),  // copy source
        (1 << 5, 0x400),  // copy destination
        (1 << 6, 0x200),  // indirect argument
        (1 << 8, 0x4),    // render target
        (1 << 9, 0x10),   // depth attachment
        (1 << 0, 0),      // common
    ];
    MAP.iter().filter(|(bit, _)| state & bit != 0).fold(0, |s, (_, legacy)| s | legacy)
}

fn needs(i: usize) -> u32 {
    if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ }
}

type Move = (usize, u32, u32);

/// One current state per host texture. If slots disagree, the first
/// description supplies the original layout for the reverse walk.
struct Plan {
    hosts: [Option<usize>; 7],
    states: [u32; 7],
    moved: Vec<Move>,
}

impl Plan {
    fn require(&mut self, i: usize, wanted: u32) -> Option<Move> {
        let host = self.hosts[i]?;
        let first = self.hosts.iter().position(|&h| h == Some(host))?;
        let state = self.states[first];
        let next = if state & wanted != 0 { state } else { wanted };
        for (j, h) in self.hosts.iter().enumerate() {
            if *h == Some(host) {
                self.states[j] = next;
            }
        }
        if next == state {
            return None;
        }
        let change = (first, legacy_state(state), legacy_state(next));
        self.moved.push(change);
        Some(change)
    }

    fn source(&mut self, i: usize) -> Option<Move> {
        let host = self.hosts[i]?;
        let first = self.hosts.iter().position(|&h| h == Some(host))?;
        let state = legacy_state(self.states[first]);
        // barriers::side maps shader reads to GENERIC_READ, which
        // also holds a copy read. Reuse that layout for dispatch.
        if state & (0x40 | 0x80) != 0
            || crate::barriers::holds(crate::barriers::state_layout(state), crate::barriers::ACCESS_COPY_SOURCE)
        {
            return None;
        }
        self.require(first, ffx::STATE_COMPUTE_READ)
    }
}

/// XeSS uses fewer inputs, but any named slot can be an alias source.
/// Finish alias copies before moving their destinations. Only an explicitly
/// named source needing a read layout moves ahead of its copy.
pub(crate) fn prepare_dispatch<'a>(
    list: &crate::host::HostList,
    named: [This; 7],
    states: &mut [u32; 7],
    inputs: usize,
) -> ([Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource>; 7], Vec<Move>) {
    let host: [_; 7] = std::array::from_fn(|i| {
        if i < inputs || i == OUTPUT { crate::resource::host_resource(named[i]) } else { None }
    });
    let mut plan = Plan {
        hosts: host.map(|h| h.map(|r| r.as_raw() as usize)),
        states: *states,
        moved: Vec::new(),
    };
    let record = |(i, from, to): Move| {
        crate::barriers::title_transition(list, named[i] as usize, u32::MAX, from, to);
    };
    for i in 0..inputs {
        if host[i].is_none() {
            continue;
        }
        let source = crate::resource::alias_of(named[i]);
        if let Some(s) = source
            && let Some(j) = named.iter().position(|&r| r == s)
        {
            // Resolve an otherwise unused XeSS mask only if it supplies this copy.
            if plan.hosts[j].is_none() {
                plan.hosts[j] = crate::resource::host_resource(s).map(|r| r.as_raw() as usize);
            }
            if let Some(change) = plan.source(j) {
                record(change);
            }
        }
        crate::dlss::prepare_input(list, named[i], source);
    }
    for i in (0..inputs).chain([OUTPUT]) {
        if let Some(change) = plan.require(i, needs(i)) {
            record(change);
        }
    }
    *states = plan.states;
    (host, plan.moved)
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result,
            "FSR: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// `ffxDispatch` on an FSR context: the title's description recorded by the
/// runtime into the title's host list where the dispatch stands, with the
/// host list and host resources in place of the title's (each described as
/// the host texture is, the runtime's views being made of it), and the
/// layer's sharpening ([`crate::sharpen`]; the title asks none).
pub(crate) fn dispatch(ctx: &Context, ctx_flags: u32, desc: *const u8, title_list: This) -> u32 {
    let _zone = vicity_tracy::zone!("upscaler: FSR dispatch");
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<DispatchUpscale>().read_unaligned() };
    let Some(api) = ffx::api() else { return ffx::ERROR };
    let Some(runtime) = ctx.runtime.clone() else {
        SKIPPED.fetch_add(1, Relaxed);
        return ffx::ERROR;
    };
    let mut code = ffx::ERROR;
    let mut ran = false;
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        let named = title.resources.map(|r| r.resource as This);
        let mut states = title.resources.map(|r| r.state);
        let (host, moved) = prepare_dispatch(list, named, &mut states, OUTPUT);
        let missing: Vec<usize> = REQUIRED.into_iter().chain([OUTPUT]).filter(|&i| host[i].is_none()).collect();
        let mut result = None;
        if missing.is_empty() {
            let mut d = title;
            d.header.next = std::ptr::null_mut();
            d.command_list = list.list.as_raw();
            for (i, resource) in d.resources.iter_mut().enumerate() {
                *resource = match host[i] {
                    Some(h) => {
                        crate::list::uses(list, named[i], legacy_state(needs(i)));
                        ffx::resource(h, states[i])
                    }
                    None => ffx::Resource::NONE,
                };
            }
            let sharpness = crate::sharpen::strength();
            d.sharpen = u8::from(sharpness > 0.0);
            d.sharpness = sharpness;
            let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: the runtime's context, an open host list and live
            // host resources.
            result = Some(unsafe { (api.dispatch)(&mut *context, &d.header) });
        } else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    missing = ?missing,
                    "FSR: a dispatch recorded nothing; a resource the title named (by its place: colour 0, depth 1, \
                     motion vectors 2, output 6) has no host copy, and the output keeps what it had (said once; counted)"
                );
            }
        }
        for &(i, from, to) in moved.iter().rev() {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, to, from);
        }
        let Some(result) = result else { return };
        // The runtime left the list in a state of its own.
        state.after_foreign(list);
        // The list's run needs the context: destroyed only after it.
        list.hold(Box::new(runtime.clone()));
        if result != ffx::OK {
            once_failed("dispatching", result);
            return;
        }
        EVALUATED.fetch_add(1, Relaxed);
        code = ffx::OK;
        // The frame's depth, motion vectors and camera, for the frame
        // generated at its present.
        crate::dlssfg::dispatched(
            list,
            title_list,
            &crate::dlssfg::Dispatched {
                depth: named[1],
                vectors: named[2],
                render: title.render,
                upscale: title.upscale,
                vectors_scale: title.vectors_scale,
                jitter: title.jitter,
                reset: title.reset != 0,
                planes: title.planes,
                fov: title.fov,
                depth_inverted: ctx_flags & DEPTH_INVERTED != 0,
                vectors_jittered: ctx_flags & MV_JITTERED != 0,
                vectors_at_output: ctx_flags & DISPLAY_RESOLUTION_MV != 0,
            },
        );
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

/// The FSR part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "FSR {:.2} dispatched, {:.2} failed, {:.2} with nothing recorded (no host list, resource or context); since \
         the start {} contexts made, {} destroyed, {} refused",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        REFUSED.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transitions(states: &mut [u32; 7], hosts: [Option<usize>; 7]) -> Vec<Move> {
        let mut plan = Plan { hosts, states: *states, moved: Vec::new() };
        for i in 0..7 {
            plan.require(i, needs(i));
        }
        *states = plan.states;
        plan.moved
    }

    #[test]
    fn only_resolved_slots_needing_a_change_get_a_transition_pair() {
        // Compare with the old plan for all combinations of host copies
        // and readable inputs / writable output, including missing masks.
        for ready in 0u32..128 {
            let states = std::array::from_fn(|i| {
                if ready & (1 << i) == 0 { 1 << 8 } else { needs(i) }
            });
            for hosts in 0u32..128 {
                let mut stated = states;
                let slots = std::array::from_fn(|i| (hosts & (1 << i) != 0).then_some(i));
                let moved = transitions(&mut stated, slots);
                let before = 2 * (hosts & !ready).count_ones() as usize;
                assert_eq!(2 * moved.len(), before);
                for (i, from, to) in moved {
                    assert_ne!(hosts & (1 << i), 0);
                    assert_eq!((from, to), (4, if i == OUTPUT { 8 } else { 0x40 }));
                }
            }
        }
    }

    #[test]
    fn repeated_masks_share_one_transition_but_distinct_textures_do_not() {
        for (second, count) in [(1, 1), (2, 2)] {
            let mut states = [1 << 8; 7];
            let hosts = [None, None, None, None, Some(1), Some(second), None];
            let moved = transitions(&mut states, hosts);
            assert_eq!(moved.len(), count);
            assert_eq!(states[4..6], [ffx::STATE_COMPUTE_READ; 2]);
        }
    }

    #[test]
    fn conflicting_masks_use_the_first_layout_and_one_read_transition() {
        let mut states = [1 << 8; 7];
        states[5] = ffx::STATE_UNORDERED_ACCESS;
        let hosts = [None, None, None, None, Some(1), Some(1), None];
        assert_eq!(transitions(&mut states, hosts), [(4, 4, 0x40)]);
        assert_eq!(states[4..6], [ffx::STATE_COMPUTE_READ; 2]);
    }

    #[test]
    fn named_source_moves_once_before_copy_and_restores_in_reverse() {
        let mut plan = Plan { hosts: [None; 7], states: [1 << 8; 7], moved: Vec::new() };
        plan.hosts[0] = Some(1);
        plan.hosts[OUTPUT] = Some(2);
        assert_eq!(plan.source(0), Some((0, 4, 0x40)));
        assert_eq!(plan.source(0), None);
        assert_eq!(plan.require(0, needs(0)), None);
        assert_eq!(plan.source(OUTPUT), Some((OUTPUT, 4, 0x40)));
        assert_eq!(plan.require(OUTPUT, needs(OUTPUT)), Some((OUTPUT, 0x40, 8)));
        let back: Vec<_> = plan.moved.iter().rev().map(|&(i, a, b)| (i, b, a)).collect();
        assert_eq!(back, [(OUTPUT, 8, 0x40), (OUTPUT, 0x40, 4), (0, 0x40, 4)]);
    }
}
