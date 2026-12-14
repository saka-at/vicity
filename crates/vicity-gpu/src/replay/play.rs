//! The replayer: makes a captured frame's objects again on the adapter it
//! was recorded on, puts their contents back, and runs the frame as often
//! as asked, with its time on the card and its picture against the one
//! presented. A capture is read only through [`Frame::open`], which checks
//! what the frame points at; what the D3D12 runtime is handed of it (root
//! signatures, shaders, views) the runtime checks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, D3D_PRIMITIVE_TOPOLOGY};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

mod ab;
pub use ab::{Programs, SwapReport, used_programs};

use super::gpu::{self, Seen, Worker};
use super::snap::read_sub;
use super::states::{self, COMMON, COPY_DEST, COPY_SOURCE, States};
use super::wire::{
    self, ALL, Barrier, Cmd, Content, Delta, Frame, Group, Loc, MISSING, NONE, Place, Slot, Va,
    ZERO, slot,
};

/// An upload buffer contents come back through.
const STAGING: u64 = 256 << 20;

#[derive(Clone, Debug)]
pub struct Options {
    pub loops: u32,
    /// Put back, before each run, what the run before changed.
    pub restore: bool,
    /// Time every command, not only lists.
    pub detailed: bool,
    /// Pipelines listed.
    pub top: usize,
    /// Where the picture goes (default: `replay.jxcap.png` in the capture).
    pub image: Option<PathBuf>,
    /// A full wait after every command that works.
    pub wait_all: bool,
    /// The debug layer, if it is installed.
    pub debug: bool,
    /// The system's breadcrumbs, logged if the card is lost.
    pub breadcrumbs: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            loops: 5,
            restore: true,
            detailed: false,
            top: 20,
            image: None,
            wait_all: false,
            debug: false,
            breadcrumbs: false,
        }
    }
}

/// How a run went.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Per loop: from the first list's start to the last one's end, in ms.
    pub frame_ms: Vec<f64>,
    /// Per loop: how long the lists of submissions ran.
    pub busy_ms: Vec<f64>,
    /// Per loop: copies of ours that stand for what the CPU wrote.
    pub delta_ms: Vec<f64>,
    /// Of the last loop, by submission: lists, ms.
    pub submits: Vec<(usize, f64)>,
    /// With detailed timing: ms (median of the loops) and count by category.
    pub categories: Vec<(String, f64, u32)>,
    /// With detailed timing: ms, count and name of the costliest pipelines.
    pub shaders: Vec<(f64, u32, String)>,
    /// Against the presented picture: dB (infinite: the same), and whether
    /// its bytes are the same.
    pub picture: Option<(f64, bool)>,
    /// Of each loop's picture: dB against the presented one, and its hash.
    pub pictures: Vec<(f64, String)>,
    /// Things to know: from the capture and the replay.
    pub notes: Vec<String>,
}

impl Report {
    pub fn median_ms(&self) -> f64 {
        median(&self.frame_ms)
    }

    /// The report as text.
    pub fn text(&self, what: &str) -> String {
        let mut t = String::new();
        let ms = |v: &[f64]| {
            v.iter()
                .map(|x| format!("{x:.2}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let _ = writeln!(
            t,
            "{what}: {:.2} ms on the card (median of {})",
            self.median_ms(),
            self.frame_ms.len()
        );
        let _ = writeln!(t, "  loops, ms: {}", ms(&self.frame_ms));
        let (busy, delta) = (median(&self.busy_ms), median(&self.delta_ms));
        let idle = (self.median_ms() - busy - delta).max(0.0);
        let _ = writeln!(
            t,
            "  submissions busy {busy:.2} ms, copies standing for CPU writes {delta:.2} ms, between submissions {idle:.2} ms"
        );
        let _ = writeln!(t, "  by submission (lists: ms): {}", {
            self.submits
                .iter()
                .enumerate()
                .map(|(i, (n, ms))| format!("{i} ({n}): {ms:.2}"))
                .collect::<Vec<_>>()
                .join(", ")
        });
        if !self.categories.is_empty() {
            let _ = writeln!(t, "  by kind of command, ms (commands):");
            for (name, ms, n) in &self.categories {
                let _ = writeln!(t, "    {ms:8.2}  {n:6}  {name}");
            }
        }
        if !self.shaders.is_empty() {
            let _ = writeln!(t, "  costliest pipelines, ms (commands):");
            for (ms, n, name) in &self.shaders {
                let _ = writeln!(t, "    {ms:8.2}  {n:6}  {name}");
            }
        }
        match self.picture {
            Some((_, true)) => _ = writeln!(t, "  picture: the same bytes as presented"),
            Some((db, false)) => {
                _ = writeln!(
                    t,
                    "  picture: differs from the presented one, PSNR {db:.1} dB"
                )
            }
            None => {}
        }
        if self.pictures.len() > 1 {
            let all: Vec<String> = self
                .pictures
                .iter()
                .map(|(db, hash)| format!("{db:.1} dB {}", &hash[..8]))
                .collect();
            let kinds: HashSet<&String> = self.pictures.iter().map(|p| &p.1).collect();
            let _ = writeln!(
                t,
                "  pictures of the loops: {} different: {}",
                kinds.len(),
                all.join(", ")
            );
        }
        for n in &self.notes {
            let _ = writeln!(t, "  note: {n}");
        }
        t
    }
}

fn median(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// The folder of a capture: `folder`, or the last `capture-<n>` in it that
/// is complete.
pub fn find(folder: &Path) -> Result<PathBuf> {
    if folder.join(wire::FRAME).exists() {
        return Ok(folder.to_owned());
    }
    let mut best: Option<(u32, PathBuf)> = None;
    for entry in std::fs::read_dir(folder)
        .with_context(|| format!("{}", folder.display()))?
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(n) = name.strip_prefix("capture-").and_then(|n| n.parse().ok()) else {
            continue;
        };
        if entry.path().join(wire::FRAME).exists() && best.as_ref().is_none_or(|b| b.0 < n) {
            best = Some((n, entry.path()));
        }
    }
    best.map(|b| b.1)
        .ok_or_else(|| anyhow!("no capture ({}) in {}", wire::FRAME, folder.display()))
}

/// Writes, one line each, the commands of lists (by their place in the
/// frame), and before them the frame's buffers: `--listing`.
pub fn listing(folder: &Path, lists: (u32, u32), line: &mut dyn FnMut(&str)) -> Result<()> {
    let frame = Frame::open(&find(folder)?)?;
    let pipelines: HashMap<u32, &str> = frame
        .pipelines
        .iter()
        .map(|p| (p.id, p.name.as_str()))
        .collect();
    for r in &frame.resources {
        if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
            let place = match &r.place {
                Place::Committed { props, .. } => format!("{:?}", gpu::seen(props)),
                other => format!("{other:?}"),
            };
            line(&format!(
                "buffer {} {} bytes, {place}: {}",
                r.id, r.desc.width, r.name
            ));
        } else {
            let d = &r.desc;
            line(&format!(
                "texture {} {}x{}x{} mips {} f{}: {}",
                r.id, d.width, d.height, d.depth, d.mips, d.format, r.name
            ));
        }
    }
    let mut place = 0;
    for (i, s) in frame.submits.iter().enumerate() {
        for &l in s.lists.iter().filter(|&&l| l != MISSING) {
            let here = place;
            place += 1;
            if here < lists.0 || here > lists.1 {
                continue;
            }
            line(&format!("list {here} of submission {i}"));
            for (n, c) in Cmd::all(&frame.lists[l as usize].commands.0)?
                .iter()
                .enumerate()
            {
                match c {
                    Cmd::Pipeline { pso } => {
                        line(&format!(
                            "{n} Pipeline {pso} {}",
                            pipelines.get(pso).copied().unwrap_or_default()
                        ));
                    }
                    c => line(&format!("{n} {c:?}")),
                }
            }
        }
    }
    Ok(())
}

/// Loads a capture and runs it: the whole of `vicity-replay`.
pub fn replay(folder: &Path, options: &Options) -> Result<Report> {
    Player::load(folder, options)?.run(options)
}

struct Object {
    res: ID3D12Resource,
    va: u64,
    /// In the capture's `resources`.
    index: usize,
    subs: u32,
    /// Made in a layout.
    layouts: bool,
}

/// One version of a shader-visible descriptor heap.
struct Version {
    heap: ID3D12DescriptorHeap,
    gpu: u64,
}

pub struct Player {
    pub folder: PathBuf,
    frame: Frame,
    device: ID3D12Device,
    worker: Worker,
    info: Option<ID3D12InfoQueue>,
    frequency: f64,
    objects: HashMap<u32, Object>,
    _heaps: HashMap<u32, ID3D12Heap>,
    roots: HashMap<u32, ID3D12RootSignature>,
    /// The parameters of each root signature made.
    params: HashMap<u32, Vec<Param>>,
    pipelines: HashMap<u32, ID3D12PipelineState>,
    signatures: HashMap<u32, ID3D12CommandSignature>,
    skip_predicate: Option<ID3D12Resource>,
    queries: HashMap<u32, ID3D12QueryHeap>,
    /// Descriptor heaps by id, in their versions, with their step and
    /// size; each submission's version.
    descriptors: HashMap<u32, (Vec<Version>, u64, u32)>,
    version_of: Vec<usize>,
    /// Render target and depth views by what they are of.
    targets: HashMap<Slot, D3D12_CPU_DESCRIPTOR_HANDLE>,
    _target_heaps: Vec<ID3D12DescriptorHeap>,
    /// Copies of what the frame changes, as at its start.
    masters: Vec<(u32, ID3D12Resource)>,
    /// What the CPU wrote between submissions, and for each submission
    /// where in it.
    deltas: Option<ID3D12Resource>,
    delta_parts: Vec<Vec<(Delta, u64)>>,
    /// States at the start of the frame and after it.
    start: HashMap<u32, Vec<u32>>,
    end: HashMap<u32, Vec<u32>>,
    commands: Vec<Vec<Cmd>>,
    /// Resources in the states of the start (not those of the end).
    fresh: bool,
    notes: Vec<String>,
    /// Programs by the shader code (its number in the capture) that is
    /// theirs (`--base`, `--names`).
    names: HashMap<u32, String>,
    /// Pipelines made again with other code for some of their programs
    /// (`--swap`), by id: in place of `pipelines`' while the swapped
    /// frame's lists are recorded.
    swapped: HashMap<u32, ID3D12PipelineState>,
    /// What the frame writes (of the resources whose contents are in the
    /// capture), restored or not.
    written: Vec<u32>,
}

/// What a command of a list is timed as.
type Stamp = (usize, &'static str, u32);

/// With a stamp of a copy to a texture: this bit and the texture's number
/// stand for the pipeline's.
const COPY_TO: u32 = 1 << 31;

/// A list made from commands, with what its timestamps are of.
struct Built {
    _allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// The query of its start; its end is the one before the next list's.
    first: u32,
    last: u32,
    stamps: Vec<Stamp>,
}

impl Player {
    pub fn load(folder: &Path, options: &Options) -> Result<Player> {
        let folder = find(folder)?;
        let began = Instant::now();
        let frame = Frame::open(&folder)?;
        let (device, info) = make_device(&frame, options.debug, options.breadcrumbs)?;
        // SAFETY: plain creation and queries.
        let (queue, frequency) = unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?;
            let frequency = queue.GetTimestampFrequency()? as f64;
            (queue, frequency)
        };
        let commands: Vec<Vec<Cmd>> = frame
            .lists
            .iter()
            .map(|l| Cmd::all(&l.commands.0))
            .collect::<std::result::Result<_, _>>()?;
        let mut player = Player {
            folder,
            worker: Worker::replay(&device, &queue)?,
            device,
            info,
            frequency,
            objects: HashMap::new(),
            _heaps: HashMap::new(),
            roots: HashMap::new(),
            params: HashMap::new(),
            pipelines: HashMap::new(),
            signatures: HashMap::new(),
            skip_predicate: None,
            queries: HashMap::new(),
            descriptors: HashMap::new(),
            version_of: Vec::new(),
            targets: HashMap::new(),
            _target_heaps: Vec::new(),
            masters: Vec::new(),
            deltas: None,
            delta_parts: Vec::new(),
            start: HashMap::new(),
            end: HashMap::new(),
            commands,
            fresh: true,
            names: HashMap::new(),
            swapped: HashMap::new(),
            written: Vec::new(),
            notes: frame
                .notes
                .iter()
                .map(|n| format!("recorder: {n}"))
                .collect(),
            frame,
        };
        player.check()?;
        let mut steps: Vec<(&str, std::time::Duration)> = Vec::new();
        let mut step = |what: &'static str, at: &mut Instant| {
            steps.push((what, at.elapsed()));
            *at = Instant::now();
        };
        let mut at = Instant::now();
        player
            .make_resources()
            .context("creating replay resources")?;
        step("resources", &mut at);
        player
            .make_pipelines()
            .context("creating replay pipelines")?;
        player.check_commands()?;
        step("pipelines", &mut at);
        player
            .make_descriptors()
            .context("creating replay descriptor heaps")?;
        step("descriptors", &mut at);
        if let Err(error) = player.load_contents() {
            if let Some(queue) = &player.info {
                for message in debug_messages(queue) {
                    tracing::error!("{message}");
                }
            }
            if options.breadcrumbs {
                log_replay_breadcrumbs(&player.device);
            }
            return Err(error).context("loading the frame's initial contents");
        }
        step("contents", &mut at);
        player
            .make_masters(options.restore)
            .context("preparing replay restore copies")?;
        step("copies to restore from", &mut at);
        let steps: Vec<String> = steps
            .iter()
            .map(|(w, d)| format!("{w} {:.1} s", d.as_secs_f64()))
            .collect();
        if let Some([budget, used, pc]) = player.memory() {
            let over = if used + 256 > budget {
                ": over the budget, so the system moves memory to the PC's and the times are not the card's"
            } else {
                ""
            };
            player.notes.push(format!(
                "{used} MB of the card's memory used, budget {budget} MB; {pc} MB of the PC's{over}"
            ));
        }
        player.notes.push(format!(
            "loaded in {:.1} s: {}",
            began.elapsed().as_secs_f64(),
            steps.join(", ")
        ));
        Ok(player)
    }

    fn note(&mut self, n: String) {
        tracing::warn!("{n}");
        self.notes.push(n);
    }

    /// Says what of the frame is not there.
    fn check(&mut self) -> Result<()> {
        let missing = self
            .frame
            .submits
            .iter()
            .flat_map(|s| &s.lists)
            .filter(|&&l| l == MISSING)
            .count();
        if missing > 0 {
            self.note(format!(
                "{missing} lists of the frame were not recorded: the frame is incomplete"
            ));
        }
        if self.frame.submits.is_empty() {
            bail!("the capture has no submission");
        }
        let unknown = self
            .commands
            .iter()
            .flatten()
            .filter(|c| {
                matches!(
                    c,
                    Cmd::RootView {
                        va: Va::Unknown { .. },
                        ..
                    }
                )
            })
            .count();
        if unknown > 0 {
            self.note(format!(
                "{unknown} root views name memory in no known buffer: they are null in the replay"
            ));
        }
        Ok(())
    }

    fn resource(&self, id: u32) -> Option<&ID3D12Resource> {
        self.objects.get(&id).map(|o| &o.res)
    }

    fn check_commands(&mut self) -> Result<()> {
        let (mut indirect, mut predicates, mut without_pipeline) = (0, 0, 0);
        let lists = self.frame.submits.iter().flat_map(|s| &s.lists);
        for commands in lists.filter_map(|&l| self.commands.get(l as usize)) {
            let mut bound = NONE;
            for c in commands {
                match c {
                    Cmd::Pipeline { pso } => bound = *pso,
                    Cmd::Indirect {
                        signature,
                        args,
                        count,
                        ..
                    } if !self.signatures.contains_key(signature)
                        || self.resource(*args).is_none()
                        || *count != NONE && self.resource(*count).is_none() =>
                    {
                        indirect += 1
                    }
                    Cmd::Predication { res, at, op }
                        if *res != NONE && self.predicate(*res, *at, *op).is_none() =>
                    {
                        predicates += 1
                    }
                    c if c.runs_shaders() && !self.pipelines.contains_key(&bound) => {
                        without_pipeline += 1
                    }
                    _ => {}
                }
            }
        }
        if indirect > 0 {
            self.notes.push(format!(
                "replay left out {indirect} ExecuteIndirect calls with unsupported arguments or missing objects"
            ));
        }
        if predicates > 0 {
            let (buffer, data) = gpu::buffer(
                &self.device,
                D3D12_HEAP_TYPE_UPLOAD,
                8,
                D3D12_RESOURCE_FLAG_NONE,
            )?;
            // SAFETY: an eight-byte mapping of our own. EQUAL_ZERO skips
            // work while a recorded predicate cannot be evaluated.
            unsafe { data.cast::<u64>().write(0) };
            self.skip_predicate = Some(buffer);
            self.notes.push(format!(
                "replay skipped work guarded by {predicates} SetPredication calls with unavailable predicates"
            ));
        }
        if without_pipeline > 0 {
            self.notes.push(format!(
                "replay left out {without_pipeline} draws or dispatches with unavailable pipelines"
            ));
        }
        Ok(())
    }

    fn predicate(&self, res: u32, at: u64, op: i32) -> Option<&ID3D12Resource> {
        let object = self.objects.get(&res)?;
        let desc = &self.frame.resources[object.index].desc;
        (desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0
            && at.is_multiple_of(8)
            && at.checked_add(8).is_some_and(|end| end <= desc.width)
            && matches!(
                D3D12_PREDICATION_OP(op),
                D3D12_PREDICATION_OP_EQUAL_ZERO | D3D12_PREDICATION_OP_NOT_EQUAL_ZERO
            ))
        .then_some(&object.res)
    }

    fn va(&self, va: &Va) -> u64 {
        match va {
            Va::At { res, offset } => self
                .objects
                .get(res)
                .and_then(|o| o.va.checked_add(*offset))
                .unwrap_or(0),
            _ => 0,
        }
    }

    fn make_resources(&mut self) -> Result<()> {
        // A heap of memory the CPU sees becomes one the card may write too:
        // what the CPU wrote is put back by the card.
        let props = |p: &wire::HeapProps| -> D3D12_HEAP_PROPERTIES {
            let card = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            // (Another vendor's card, `VICITY_REPLAY_VENDOR`: a card with no memory of its
            // own has no pool L1, so custom heaps there become plain ones.)
            let made = gpu::to_props(p);
            if std::env::var_os("VICITY_REPLAY_VENDOR").is_some()
                && made.Type == D3D12_HEAP_TYPE_CUSTOM
                && made.MemoryPoolPreference == D3D12_MEMORY_POOL_L1
            {
                return card;
            }
            match gpu::seen(p) {
                Seen::Combined if p.kind > D3D12_HEAP_TYPE_CUSTOM.0 => card,
                Seen::Combined => D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_CUSTOM,
                    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
                    MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                    ..Default::default()
                },
                _ => made,
            }
        };
        // The title makes its non-resident allocations resident separately.
        // Replay does not record residency calls and needs them from its first copy.
        const DROP: i32 = 0x1
            | 0x8
            | 0x20
            | D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT.0
            | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED.0;
        for h in &self.frame.heaps {
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: h.size,
                Properties: props(&h.props),
                Alignment: h.alignment,
                Flags: D3D12_HEAP_FLAGS(h.flags & !DROP),
            };
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: plain creation.
            unsafe { self.device.CreateHeap(&desc, &mut heap) }
                .with_context(|| format!("heap {}", h.id))?;
            self._heaps.extend(heap.map(|heap| (h.id, heap)));
        }
        // Textures made in a layout are made so again (in the common layout,
        // which `load_contents` moves on from), with their views' formats.
        let device10 = self.device.cast::<ID3D12Device10>().ok();
        let mut failed = 0;
        for (index, r) in self.frame.resources.iter().enumerate() {
            if !r.layouts && r.made_in == D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE.0 {
                continue;
            }
            let is_buffer = r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0;
            let mut desc = gpu::to_desc(&r.desc);
            // The heaps are made without their sharing flags (`DROP`), so a resource the title's
            // memory was opened as (cross-adapter, in a heap opened from existing memory) is
            // made without crossing adapters too; with the flag the placement is refused.
            desc.Flags &= !D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER;
            let mut made: Option<ID3D12Resource> = None;
            let clear: Option<D3D12_CLEAR_VALUE> = r.clear.map(|c| {
                // SAFETY: 20 bytes that were a clear value.
                unsafe { std::mem::transmute::<[u32; 5], D3D12_CLEAR_VALUE>(c) }
            });
            let clear = clear.as_ref().map(|c| c as *const _);
            let formats: Vec<DXGI_FORMAT> = r.castable.iter().map(|&f| DXGI_FORMAT(f)).collect();
            let formats = (!formats.is_empty()).then_some(formats.as_slice());
            let mut desc1 = gpu::to_desc1(&r.desc);
            desc1.Flags = desc.Flags;
            let none = || Err(windows::core::Error::empty());
            // SAFETY: plain creation from a description the host took.
            let result = unsafe {
                match (&r.place, r.layouts, &device10) {
                    (_, true, None) => none(),
                    (Place::Placed { heap, offset }, true, Some(d)) => {
                        match self._heaps.get(heap) {
                            Some(h) => d.CreatePlacedResource2(
                                h,
                                *offset,
                                &desc1,
                                D3D12_BARRIER_LAYOUT_COMMON,
                                clear,
                                formats,
                                &mut made,
                            ),
                            None => none(),
                        }
                    }
                    (Place::Committed { props: p, flags }, true, Some(d)) => d
                        .CreateCommittedResource3(
                            &props(p),
                            D3D12_HEAP_FLAGS(flags & !DROP),
                            &desc1,
                            D3D12_BARRIER_LAYOUT_COMMON,
                            clear,
                            None::<&ID3D12ProtectedResourceSession>,
                            formats,
                            &mut made,
                        ),
                    (Place::Placed { heap, offset }, _, _) => match self._heaps.get(heap) {
                        Some(h) => self.device.CreatePlacedResource(
                            h,
                            *offset,
                            &desc,
                            D3D12_RESOURCE_STATE_COMMON,
                            clear,
                            &mut made,
                        ),
                        None => none(),
                    },
                    (Place::Committed { props: p, flags }, _, _) => {
                        let p = props(p);
                        let state = if p.Type == D3D12_HEAP_TYPE_READBACK {
                            D3D12_RESOURCE_STATE_COPY_DEST
                        } else {
                            D3D12_RESOURCE_STATE_COMMON
                        };
                        self.device.CreateCommittedResource(
                            &p,
                            D3D12_HEAP_FLAGS(flags & !DROP),
                            &desc,
                            state,
                            clear,
                            &mut made,
                        )
                    }
                    (Place::BackBuffer {}, _, _) => {
                        let p = D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        };
                        self.device.CreateCommittedResource(
                            &p,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_COMMON,
                            None,
                            &mut made,
                        )
                    }
                }
            };
            match (result, made) {
                (Ok(()), Some(res)) => {
                    // SAFETY: a live resource.
                    let va = if is_buffer {
                        unsafe { res.GetGPUVirtualAddress() }
                    } else {
                        0
                    };
                    self.objects.insert(
                        r.id,
                        Object {
                            res,
                            va,
                            index,
                            subs: gpu::subresources(&r.desc),
                            layouts: r.layouts,
                        },
                    );
                }
                (e, _) => {
                    if failed == 0 {
                        tracing::warn!("resource {} not made: {e:?}: {r:?}", r.id);
                    }
                    failed += 1;
                }
            }
            if !is_buffer {
                self.start.insert(r.id, r.state.clone());
            }
        }
        if failed > 0 {
            self.note(format!("{failed} resources could not be made again"));
        }
        Ok(())
    }

    fn make_pipelines(&mut self) -> Result<()> {
        for (id, blob) in &self.frame.roots {
            if self.roots.contains_key(id) {
                // (Made for another set of shaders: the root signatures are the same.)
                continue;
            }
            // SAFETY: a blob the host took.
            let made: windows::core::Result<ID3D12RootSignature> =
                unsafe { self.device.CreateRootSignature(0, &blob.0) };
            match made {
                Ok(root) => {
                    self.roots.insert(*id, root);
                    let read = params(&blob.0);
                    if read.is_none() {
                        // (Its root arguments are then left out.)
                        tracing::warn!("root signature {id}: its parameters could not be read");
                    }
                    self.params.insert(*id, read.unwrap_or_default());
                }
                // (Another vendor's card than the one recorded on may refuse one: what
                // uses it is then not made.)
                Err(e) => {
                    tracing::warn!("root signature {id} not made ({} bytes): {e}", blob.0.len())
                }
            }
        }
        for s in &self.frame.signatures {
            if self.signatures.contains_key(&s.id) || indirect_addresses(s) {
                continue;
            }
            let desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: s.stride,
                NumArgumentDescs: s.args.len() as u32,
                pArgumentDescs: s.args.as_ptr().cast(),
                NodeMask: 0,
            };
            let mut made: Option<ID3D12CommandSignature> = None;
            // SAFETY: a description the host took.
            if unsafe {
                self.device
                    .CreateCommandSignature(&desc, self.roots.get(&s.root), &mut made)
            }
            .is_err()
            {
                continue;
            }
            self.signatures.extend(made.map(|m| (s.id, m)));
        }
        for q in &self.frame.query_heaps {
            if self.queries.contains_key(&q.id) {
                continue;
            }
            let desc = D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE(q.kind),
                Count: q.count,
                NodeMask: 0,
            };
            let mut made: Option<ID3D12QueryHeap> = None;
            // SAFETY: plain creation.
            unsafe { self.device.CreateQueryHeap(&desc, &mut made)? };
            self.queries.extend(made.map(|m| (q.id, m)));
        }
        let file = File::open(self.folder.join(wire::SHADERS))?;
        let device: ID3D12Device2 = self.device.cast()?;
        let next = AtomicUsize::new(0);
        type Made = std::result::Result<ID3D12PipelineState, String>;
        let made: std::sync::Mutex<Vec<(u32, Made)>> = std::sync::Mutex::default();
        let threads = std::thread::available_parallelism()
            .map_or(4, |n| n.get() / 2)
            .max(1);
        // Only those a list of the frame binds: the capture holds every
        // pipeline made since the device was, and the others are never run.
        let bound = self.bound();
        let wanted: Vec<&wire::Pipeline> = self
            .frame
            .pipelines
            .iter()
            .filter(|p| bound.contains(&p.id))
            .collect();
        let unused = self.frame.pipelines.len() - wanted.len();
        if unused > 0 {
            self.notes.push(format!(
                "{} pipelines of the capture made again, those the frame binds; {unused} it does not bind are not",
                wanted.len()
            ));
        }
        let (frame, roots) = (&self.frame, &self.roots);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    while let Some(p) = wanted.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let recorded = |i: u32| {
                            let c = frame.codes.get(i as usize)?;
                            let mut bytes = vec![0; c.len as usize];
                            read_at(&file, &mut bytes, c.at).ok()?;
                            Some(bytes)
                        };
                        let root = |id: u32| roots.get(&id).cloned();
                        let m = super::pso::make(&device, &p.parts, root, recorded);
                        made.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((p.id, m));
                    }
                });
            }
        });
        let mut refused = Vec::new();
        for (id, m) in made.into_inner().unwrap_or_else(|e| e.into_inner()) {
            match m {
                Ok(p) => drop(self.pipelines.insert(id, p)),
                Err(e) => refused.push((id, e)),
            }
        }
        if let Some((id, e)) = refused.first() {
            let n = format!(
                "{} pipelines could not be made again, first {}: {e}",
                refused.len(),
                self.pipeline_name(*id)
            );
            self.note(n);
        }
        Ok(())
    }

    /// The pipelines the frame's lists bind.
    fn bound(&self) -> HashSet<u32> {
        let lists = self.frame.submits.iter().flat_map(|s| &s.lists);
        lists
            .filter_map(|&l| self.commands.get(l as usize))
            .flatten()
            .filter_map(|c| match c {
                Cmd::Pipeline { pso } => Some(*pso),
                _ => None,
            })
            .collect()
    }

    /// A pipeline's name for reports: what the host layer called it and the
    /// hashes of its shaders.
    fn pipeline_name(&self, id: u32) -> String {
        let Some(p) = self.frame.pipelines.iter().find(|p| p.id == id) else {
            return format!("pipeline {id}");
        };
        let code: Vec<String> = self.hashes(p);
        format!(
            "{} (DXIL {})",
            if p.name.is_empty() {
                "unnamed"
            } else {
                &p.name
            },
            code.join(" ")
        )
    }

    /// Its shaders: the program's name where it has one (`--base`), else
    /// the first bytes of the code's BLAKE3.
    fn hashes(&self, p: &wire::Pipeline) -> Vec<String> {
        p.parts
            .iter()
            .filter_map(|part| match part {
                wire::Part::Code { blob, .. } => {
                    if let Some(name) = self.names.get(blob) {
                        return Some(name.clone());
                    }
                    let c = self.frame.codes.get(*blob as usize)?;
                    Some(c.hash[..8].iter().map(|b| format!("{b:02x}")).collect())
                }
                _ => None,
            })
            .collect()
    }

    /// Makes a view; one of a resource that is not there is null.
    ///
    /// # Safety
    /// `at` is a slot of a heap of the view's type.
    unsafe fn view(&self, s: &Slot, at: D3D12_CPU_DESCRIPTOR_HANDLE, sampler: bool) {
        // A view of the other kind of heap is larger than its slots.
        let s = if s.fits(sampler) { s } else { &Slot::EMPTY };
        let gone = s.res != NONE && !self.objects.contains_key(&s.res);
        let res = self.objects.get(&s.res).map(|o| &o.res);
        let counter = self.objects.get(&s.counter).map(|o| &o.res);
        // The descriptions lie in the slot unaligned.
        // SAFETY: the slot's description is of its kind; the resources live.
        unsafe {
            match (s.kind, s.described != 0 && !gone) {
                (slot::CBV, described) => {
                    let mut d: D3D12_CONSTANT_BUFFER_VIEW_DESC = Default::default();
                    if described
                        && let Some(o) = self.objects.get(&s.res)
                        && let Some(va) = o.va.checked_add(s.address())
                    {
                        d = s
                            .desc
                            .as_ptr()
                            .cast::<D3D12_CONSTANT_BUFFER_VIEW_DESC>()
                            .read_unaligned();
                        d.BufferLocation = va;
                    }
                    self.device.CreateConstantBufferView(Some(&d), at);
                }
                (slot::SRV, true) => {
                    let d = s
                        .desc
                        .as_ptr()
                        .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
                        .read_unaligned();
                    self.device.CreateShaderResourceView(res, Some(&d), at);
                }
                (slot::SRV, false) if res.is_some() => {
                    self.device.CreateShaderResourceView(res, None, at)
                }
                (slot::UAV, true) => {
                    let d = s
                        .desc
                        .as_ptr()
                        .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
                        .read_unaligned();
                    self.device
                        .CreateUnorderedAccessView(res, counter, Some(&d), at);
                }
                (slot::UAV, false) if res.is_some() => {
                    self.device
                        .CreateUnorderedAccessView(res, None::<&ID3D12Resource>, None, at)
                }
                (slot::SAMPLER, true) => {
                    let d = s
                        .desc
                        .as_ptr()
                        .cast::<D3D12_SAMPLER_DESC>()
                        .read_unaligned();
                    self.device.CreateSampler(&d, at);
                }
                _ if sampler => {
                    let d = D3D12_SAMPLER_DESC {
                        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
                        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        ..Default::default()
                    };
                    self.device.CreateSampler(&d, at);
                }
                (slot::UAV, _) => {
                    let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT(41),
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        ..Default::default()
                    };
                    self.device.CreateUnorderedAccessView(
                        None::<&ID3D12Resource>,
                        None::<&ID3D12Resource>,
                        Some(&d),
                        at,
                    );
                }
                _ => {
                    let d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: DXGI_FORMAT(41),
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        ..Default::default()
                    };
                    self.device
                        .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&d), at);
                }
            }
        }
    }

    fn make_descriptors(&mut self) -> Result<()> {
        // A submission whose views replace ones that were in use gets a
        // version of the heaps of its own: lists are sent without waiting,
        // so a heap cannot be written between them.
        let mut now: HashMap<(u32, u32), Slot> = HashMap::new();
        let replaced: HashSet<(u32, u32)> = self
            .frame
            .submits
            .iter()
            .flat_map(|s| s.views.iter().map(|v| (v.0, v.1)))
            .collect();
        for h in &self.frame.descriptor_heaps {
            for (id, i) in replaced.iter().filter(|k| k.0 == h.id) {
                let k = h.runs.partition_point(|run| run.0 <= *i);
                if let Some((first, n, s)) = k.checked_sub(1).and_then(|k| h.runs.get(k))
                    && i - first < *n
                {
                    now.insert((*id, *i), *s);
                }
            }
        }
        // What each version changes against the one before.
        let mut versions: Vec<Vec<(u32, u32, Slot)>> = vec![Vec::new()];
        let mut touched: HashSet<(u32, u32)> = HashSet::new();
        for s in &self.frame.submits {
            let live =
                |old: Option<&Slot>| old.is_some_and(|o| o.kind == slot::SAMPLER || o.res != NONE);
            let news: Vec<&(u32, u32, Slot)> = s
                .views
                .iter()
                .filter(|(h, i, v)| now.get(&(*h, *i)) != Some(v))
                .collect();
            if news
                .iter()
                .any(|(h, i, _)| live(now.get(&(*h, *i))) || touched.contains(&(*h, *i)))
            {
                versions.push(Vec::new());
                touched.clear();
            }
            for (h, i, v) in news {
                now.insert((*h, *i), *v);
                touched.insert((*h, *i));
                if let Some(last) = versions.last_mut() {
                    last.push((*h, *i, *v));
                }
            }
            self.version_of.push(versions.len() - 1);
        }
        let mut made = HashMap::new();
        let mut full = 0;
        for h in &self.frame.descriptor_heaps {
            let sampler = h.kind == D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER.0;
            let kind = D3D12_DESCRIPTOR_HEAP_TYPE(h.kind);
            let make = |flags| -> windows::core::Result<ID3D12DescriptorHeap> {
                let d = D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: h.count,
                    Flags: flags,
                    NodeMask: 0,
                };
                // SAFETY: plain creation.
                unsafe { self.device.CreateDescriptorHeap(&d) }
            };
            let cpu = make(D3D12_DESCRIPTOR_HEAP_FLAG_NONE)?;
            // SAFETY: slots of the heap just made; threads write other ones.
            unsafe {
                let step = self.device.GetDescriptorHandleIncrementSize(kind) as usize;
                let start = cpu.GetCPUDescriptorHandleForHeapStart();
                let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: start.ptr + i as usize * step,
                };
                self.view(&Slot::EMPTY, start, sampler);
                let mut filled = 1;
                while filled < h.count {
                    let n = filled.min(h.count - filled).min(1 << 16);
                    // Sources and destinations do not overlap.
                    self.device
                        .CopyDescriptorsSimple(n, at(filled), start, kind);
                    filled += n;
                }
                for (first, n, s) in &h.runs {
                    self.view(s, at(*first), sampler);
                    for i in 1..*n {
                        self.device
                            .CopyDescriptorsSimple(1, at(first + i), at(*first), kind);
                    }
                }
                let mut all = Vec::new();
                for changes in &versions {
                    let mine: Vec<&(u32, u32, Slot)> =
                        changes.iter().filter(|(id, _, _)| *id == h.id).collect();
                    for (_, i, s) in &mine {
                        if *i < h.count {
                            self.view(s, at(*i), sampler);
                        }
                    }
                    if mine.is_empty()
                        && let Some(Version { heap, gpu }) = all.last()
                    {
                        let same = Version {
                            heap: ID3D12DescriptorHeap::clone(heap),
                            gpu: *gpu,
                        };
                        all.push(same);
                        continue;
                    }
                    let heap = match make(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE) {
                        Ok(heap) => heap,
                        // Room for no more of them: the changes go into the
                        // last one, and lists before see them too.
                        Err(_) if !all.is_empty() => {
                            full += 1;
                            let Some(Version { heap, gpu }) = all.last() else {
                                break;
                            };
                            let same = Version {
                                heap: ID3D12DescriptorHeap::clone(heap),
                                gpu: *gpu,
                            };
                            self.device.CopyDescriptorsSimple(
                                h.count,
                                same.heap.GetCPUDescriptorHandleForHeapStart(),
                                start,
                                kind,
                            );
                            all.push(same);
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    };
                    self.device.CopyDescriptorsSimple(
                        h.count,
                        heap.GetCPUDescriptorHandleForHeapStart(),
                        start,
                        kind,
                    );
                    let gpu = heap.GetGPUDescriptorHandleForHeapStart().ptr;
                    all.push(Version { heap, gpu });
                }
                made.insert(h.id, (all, step as u64, h.count));
            }
        }
        self.descriptors = made;
        if versions.len() > 1 {
            self.notes.push(format!(
                "{} versions of the descriptor heaps (views replaced during the frame)",
                versions.len()
            ));
        }
        if full > 0 {
            self.note(format!(
                "{full} versions of descriptor heaps had no room: earlier lists see later views"
            ));
        }
        // CPU-only views for render targets, depth, and UAV clears.
        let mut views: [HashSet<Slot>; 3] = Default::default();
        for c in self.commands.iter().flatten() {
            match c {
                Cmd::Targets { colors, depth } => {
                    views[0].extend(colors);
                    views[1].extend(depth);
                }
                Cmd::ClearTarget { view, .. } => _ = views[0].insert(*view),
                Cmd::ClearDepth { view, .. } => _ = views[1].insert(*view),
                Cmd::ClearUavFloat { view, .. } => _ = views[2].insert(*view),
                _ => {}
            }
        }
        for (i, all) in views.iter().enumerate() {
            if all.is_empty() {
                continue;
            }
            let kind = [
                D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            ][i];
            let d = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: all.len() as u32,
                ..Default::default()
            };
            // SAFETY: plain creation; slots of the heap just made.
            unsafe {
                let heap: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&d)?;
                let step = self.device.GetDescriptorHandleIncrementSize(kind) as usize;
                let mut at = heap.GetCPUDescriptorHandleForHeapStart();
                for s in all {
                    let res = self.objects.get(&s.res).map(|o| &o.res);
                    if i == 0 {
                        let d = s
                            .desc
                            .as_ptr()
                            .cast::<D3D12_RENDER_TARGET_VIEW_DESC>()
                            .read_unaligned();
                        // Without either there is nothing to make a view of.
                        let null = D3D12_RENDER_TARGET_VIEW_DESC {
                            Format: DXGI_FORMAT(28),
                            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                            ..Default::default()
                        };
                        let d = if s.described != 0 {
                            Some(&d as *const _)
                        } else if res.is_none() {
                            Some(&null as *const _)
                        } else {
                            None
                        };
                        self.device.CreateRenderTargetView(res, d, at);
                    } else if i == 1 {
                        let d = s
                            .desc
                            .as_ptr()
                            .cast::<D3D12_DEPTH_STENCIL_VIEW_DESC>()
                            .read_unaligned();
                        let null = D3D12_DEPTH_STENCIL_VIEW_DESC {
                            Format: DXGI_FORMAT(40),
                            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
                            ..Default::default()
                        };
                        let d = if s.described != 0 {
                            Some(&d as *const _)
                        } else if res.is_none() {
                            Some(&null as *const _)
                        } else {
                            None
                        };
                        self.device.CreateDepthStencilView(res, d, at);
                    } else {
                        self.view(s, at, false);
                    }
                    self.targets.insert(*s, at);
                    at.ptr += step;
                }
                self._target_heaps.push(heap);
            }
        }
        Ok(())
    }

    /// Reads parts of files into upload memory and has `copy` record what
    /// is done with each.
    fn upload<T: Sync>(
        &mut self,
        parts: &[(T, u64, u64)],
        file: &File,
        mut copy: impl FnMut(&Player, &ID3D12GraphicsCommandList, &[(&T, u64, u64)], &ID3D12Resource),
    ) -> Result<()> {
        // Batches of parts with their place in the buffer.
        let mut batches: Vec<Vec<(usize, u64)>> = vec![Vec::new()];
        let (mut at, mut most) = (0u64, 0u64);
        for (i, (_, len, _)) in parts.iter().enumerate() {
            at = at.next_multiple_of(512);
            if at + len > STAGING && at > 0 {
                batches.push(Vec::new());
                at = 0;
            }
            if let Some(b) = batches.last_mut() {
                b.push((i, at));
            }
            at += len;
            most = most.max(at);
        }
        if parts.is_empty() {
            return Ok(());
        }
        let mut stagings: Vec<(ID3D12Resource, usize, u64)> = Vec::new();
        for _ in 0..batches.len().min(2) {
            let (b, data) = gpu::buffer(
                &self.device,
                D3D12_HEAP_TYPE_UPLOAD,
                most,
                D3D12_RESOURCE_FLAG_NONE,
            )?;
            stagings.push((b, data as usize, 0));
        }
        for (n, batch) in batches.iter().enumerate() {
            let k = n % stagings.len();
            self.worker
                .wait(stagings[k].2)
                .with_context(|| format!("waiting to reuse staging for upload batch {n}"))?;
            let map = stagings[k].1;
            let next = AtomicUsize::new(0);
            let failed: std::sync::Mutex<Option<std::io::Error>> = std::sync::Mutex::default();
            std::thread::scope(|scope| {
                for _ in 0..8.min(batch.len()) {
                    scope.spawn(|| {
                        while let Some(&(i, at)) = batch.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let (_, len, from) = &parts[i];
                            // SAFETY: this part's own bytes of the mapping.
                            let to = unsafe {
                                std::slice::from_raw_parts_mut(
                                    (map + at as usize) as *mut u8,
                                    *len as usize,
                                )
                            };
                            if *from == ZERO {
                                to.fill(0);
                            } else if let Err(e) = read_at(file, to, *from) {
                                failed
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .get_or_insert(e);
                            }
                        }
                    });
                }
            });
            if let Some(e) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
                return Err(e).context("the capture's contents");
            }
            let list: Vec<(&T, u64, u64)> = batch
                .iter()
                .map(|&(i, at)| (&parts[i].0, parts[i].1, at))
                .collect();
            let buffer = stagings[k].0.clone();
            // The worker is another part of the player than `copy` uses.
            let other = Worker::replay(&self.device, &self.worker.queue)?;
            let mut worker = std::mem::replace(&mut self.worker, other);
            let sent = worker.send(|l| copy(self, l, &list, &buffer));
            self.worker = worker;
            stagings[k].2 = sent?;
        }
        self.worker.idle()?;
        Ok(())
    }

    /// Whether contents fit the resource they are of.
    fn fits(&self, o: &Object, c: &Content) -> bool {
        let r = &self.frame.resources[o.index];
        if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
            return c
                .first
                .checked_add(c.len)
                .is_some_and(|end| end <= r.desc.width);
        }
        if c.count == 0
            || c.first
                .checked_add(u64::from(c.count))
                .is_none_or(|end| end > u64::from(o.subs))
        {
            return false;
        }
        let (_, total) = gpu::footprints(
            &self.device,
            &gpu::to_desc(&r.desc),
            c.first as u32,
            c.count,
        );
        total <= c.len
    }

    fn load_contents(&mut self) -> Result<()> {
        // Idle aliases first: a change of their state may write memory the
        // one in use holds.
        let known: HashSet<u32> = self.frame.contents.iter().map(|c| c.res).collect();
        let (mut early, mut into) = (gpu::Moves::default(), gpu::Moves::default());
        for r in &self.frame.resources {
            let (Some(o), Some(state)) = (self.objects.get(&r.id), self.start.get(&r.id)) else {
                continue;
            };
            if !r.idle && known.contains(&r.id) {
                into.add(
                    &o.res,
                    o.layouts,
                    &[COMMON],
                    &[states::copy_dest(o.layouts)],
                );
            } else {
                early.add(&o.res, o.layouts, &[COMMON], state);
            }
        }
        // Contents of what was made, of the subresources (or bytes) it has.
        let textures: Vec<(Content, u64, u64)> = self
            .frame
            .contents
            .iter()
            .filter(|c| self.objects.get(&c.res).is_some_and(|o| self.fits(o, c)))
            .map(|c| (c.clone(), c.len, c.file))
            .collect();
        let missing = self.frame.contents.len() - textures.len();
        self.worker.run(|list| {
            // SAFETY: an open list; live resources.
            unsafe {
                early.record(list);
                list.ResourceBarrier(&[alias()]);
                into.record(list);
            }
        })?;
        let file = File::open(self.folder.join(wire::CONTENTS))?;
        self.upload(&textures, &file, |player, list, parts, staging| {
            for (c, len, at) in parts {
                let Some(o) = player.objects.get(&c.res) else {
                    continue;
                };
                let r = &player.frame.resources[o.index];
                // SAFETY: an open list; live resources.
                unsafe {
                    if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
                        list.CopyBufferRegion(&o.res, c.first, staging, *at, *len);
                        continue;
                    }
                    let (all, _) = gpu::footprints(
                        &player.device,
                        &gpu::to_desc(&r.desc),
                        c.first as u32,
                        c.count,
                    );
                    for (i, mut f) in all.into_iter().enumerate() {
                        f.Offset += at;
                        let to = gpu::sub_location(&o.res, c.first as u32 + i as u32);
                        list.CopyTextureRegion(
                            &to,
                            0,
                            0,
                            0,
                            &gpu::placed_location(staging, f),
                            None,
                        );
                    }
                }
            }
        })
        .context("uploading the recorded resource contents")?;
        // To the states of the frame's start.
        let mut back = gpu::Moves::default();
        for r in &self.frame.resources {
            let (Some(o), Some(state)) = (self.objects.get(&r.id), self.start.get(&r.id)) else {
                continue;
            };
            if !r.idle && known.contains(&r.id) {
                back.add(&o.res, o.layouts, &[states::copy_dest(o.layouts)], state);
            }
        }
        self.worker
            .run(|list| {
                // SAFETY: an open list; live resources.
                unsafe { back.record(list) };
            })
            .context("restoring initial resource states after upload")?;
        if missing > 0 {
            self.note(format!(
                "contents of {missing} parts of resources that could not be made are left out"
            ));
        }
        // What the CPU had put into the memory both see by the first
        // submission: part of the start of the frame.
        let file = File::open(self.folder.join(wire::DELTAS))?;
        let named = self.named_buffers();
        // Of the buffers there are, inside them.
        let fits = |d: &Delta| {
            self.objects.get(&d.res).is_some_and(|o| {
                let width = self.frame.resources[o.index].desc.width;
                d.at.checked_add(d.len).is_some_and(|end| end <= width)
            })
        };
        let of = |s: &wire::Submit| {
            s.deltas
                .iter()
                .filter(|d| named.contains(&d.res) && fits(d))
                .cloned()
                .collect::<Vec<Delta>>()
        };
        // In memory the card cannot write, bytes looked at first when a
        // later submission read them can stand there from the start.
        let upload: HashSet<u32> = self
            .frame
            .resources
            .iter()
            .filter(|r| matches!(&r.place, Place::Committed { props, .. } if props.kind == D3D12_HEAP_TYPE_UPLOAD.0))
            .map(|r| r.id)
            .collect();
        let mut first = of(&self.frame.submits[0]);
        let mut seen: HashSet<(u32, u64)> = HashSet::new();
        let pages = |d: &Delta| {
            (d.at / 4096..(d.at + d.len).div_ceil(4096))
                .map(|p| (d.res, p))
                .collect::<Vec<_>>()
        };
        first.iter().for_each(|d| seen.extend(pages(d)));
        let mut rest: Vec<Vec<Delta>> = vec![Vec::new()];
        for s in self.frame.submits.iter().skip(1) {
            let (early, late): (Vec<Delta>, Vec<Delta>) = of(s).into_iter().partition(|d| {
                upload.contains(&d.res) && pages(d).iter().all(|p| !seen.contains(p))
            });
            early.iter().for_each(|d| seen.extend(pages(d)));
            first.extend(early);
            rest.push(late);
        }
        let first: Vec<(Delta, u64, u64)> = first
            .into_iter()
            .map(|d| (d.clone(), d.len, d.file))
            .collect();
        self.upload(&first, &file, |player, list, parts, staging| {
            for (d, len, at) in parts {
                if let Some(o) = player.objects.get(&d.res) {
                    // SAFETY: an open list; live buffers.
                    unsafe { list.CopyBufferRegion(&o.res, d.at, staging, *at, *len) };
                }
            }
        })
        .context("uploading initial CPU writes")?;
        // The later ones wait in a buffer of their own.
        let mut later: Vec<((u64, Delta), u64, u64)> = Vec::new();
        let mut total = 0u64;
        self.delta_parts = vec![Vec::new(); self.frame.submits.len()];
        for (i, all) in rest.into_iter().enumerate() {
            for d in all {
                later.push(((total, d.clone()), d.len, d.file));
                total += d.len;
                self.delta_parts[i].push((d, total - later.last().map_or(0, |l| l.1)));
            }
        }
        if total > 0 {
            let (buffer, _) = gpu::buffer(
                &self.device,
                D3D12_HEAP_TYPE_DEFAULT,
                total,
                D3D12_RESOURCE_FLAG_NONE,
            )?;
            self.deltas = Some(buffer.clone());
            self.upload(&later, &file, |_, list, parts, staging| {
                for ((to, _), len, at) in parts {
                    // SAFETY: an open list; live buffers.
                    unsafe { list.CopyBufferRegion(&buffer, *to, staging, *at, *len) };
                }
            })
            .context("uploading later CPU writes")?;
        }
        Ok(())
    }

    /// The buffers the frame names, in commands or descriptors: what the CPU
    /// writes to others (buffers it has results fetched to) is of no use.
    fn named_buffers(&self) -> HashSet<u32> {
        let mut named = HashSet::new();
        let mut va = |va: &Va| {
            if let Va::At { res, .. } = va {
                named.insert(*res);
            }
        };
        for c in self.commands.iter().flatten() {
            match c {
                Cmd::RootView { va: v, .. } => va(v),
                Cmd::IndexBuffer {
                    view: Some((v, _, _)),
                } => va(v),
                Cmd::VertexBuffers {
                    views: Some(all), ..
                } => all.iter().for_each(|(v, _, _)| va(v)),
                Cmd::WriteImmediate { all } => all.iter().for_each(|(v, _, _)| va(v)),
                _ => {}
            }
        }
        for c in self.commands.iter().flatten() {
            match c {
                Cmd::CopyBuffer { dst, src, .. } | Cmd::CopyResource { dst, src } => {
                    named.extend([*dst, *src])
                }
                Cmd::CopyTexture { dst, src, .. } => {
                    for Loc::Sub { res, .. } | Loc::Placed { res, .. } in [dst, src] {
                        named.insert(*res);
                    }
                }
                Cmd::Indirect { args, count, .. } => named.extend([*args, *count]),
                Cmd::Predication { res, .. } => _ = named.insert(*res),
                Cmd::ResolveQuery { dst, .. } => _ = named.insert(*dst),
                Cmd::ClearUavFloat { view, .. } => _ = named.insert(view.res),
                _ => {}
            }
        }
        for h in &self.frame.descriptor_heaps {
            named.extend(h.runs.iter().flat_map(|(_, _, s)| [s.res, s.counter]));
        }
        for s in &self.frame.submits {
            named.extend(s.views.iter().flat_map(|(_, _, s)| [s.res, s.counter]));
        }
        named
    }

    /// Copies of what the frame changes; and the states it leaves.
    fn make_masters(&mut self, wanted: bool) -> Result<()> {
        let mut states = States::default();
        for r in &self.frame.resources {
            if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
                continue;
            }
            if r.layouts {
                states.add_layouts(r.id, gpu::shape(&r.desc), r.state[0]);
            } else {
                let decays = r.desc.flags & D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS.0 != 0;
                states.add(r.id, gpu::subresources(&r.desc), r.state[0], decays);
            }
            if r.state.len() > 1 {
                for (i, s) in r.state.iter().enumerate() {
                    // A layout's range of a mip count of zero is one subresource.
                    let range = r.layouts.then_some([i as u32, 0, 0, 0, 0, 0]);
                    states.change(&states::Change {
                        range,
                        ..states::Change::set(r.id, i as u32, *s)
                    });
                }
            }
        }
        // Resources in a state they are written in at some time, or written
        // some other way.
        let mut written: HashSet<u32> = self
            .frame
            .resources
            .iter()
            .filter(|r| r.state.iter().any(|&s| states::writes(r.layouts, s)))
            .map(|r| r.id)
            .collect();
        let mut by_cpu: HashSet<u32> = HashSet::new();
        for (i, s) in self.frame.submits.iter().enumerate() {
            for &l in s.lists.iter().filter(|&&l| l != MISSING) {
                for c in &self.commands[l as usize] {
                    let mut changes = Vec::new();
                    states::changes(c, &mut changes);
                    for ch in &changes {
                        states.change(ch);
                    }
                    match c {
                        Cmd::Barriers { all } => {
                            for b in all {
                                if let Barrier::Transition {
                                    res, before, after, ..
                                } = b
                                    && states::writes(false, (*before | *after) as u32)
                                {
                                    written.insert(*res);
                                }
                            }
                        }
                        Cmd::Enhanced { all } => {
                            for g in all {
                                match *g {
                                    Group::Texture { layout, res, .. }
                                        if layout
                                            .iter()
                                            .any(|&l| states::writes(true, l as u32)) =>
                                    {
                                        _ = written.insert(res)
                                    }
                                    Group::Buffer { res, .. } => _ = written.insert(res),
                                    _ => {}
                                }
                            }
                        }
                        Cmd::CopyBuffer { dst, .. }
                        | Cmd::CopyResource { dst, .. }
                        | Cmd::ResolveQuery { dst, .. } => _ = written.insert(*dst),
                        Cmd::ClearUavFloat { view, .. } => _ = written.insert(view.res),
                        Cmd::CopyTexture {
                            dst: Loc::Sub { res, .. } | Loc::Placed { res, .. },
                            ..
                        } => _ = written.insert(*res),
                        Cmd::Resolve { dst, .. } | Cmd::ResolveRegion { dst, .. } => {
                            _ = written.insert(*dst)
                        }
                        Cmd::RootView {
                            kind: slot::UAV,
                            va: Va::At { res, .. },
                            ..
                        } => _ = written.insert(*res),
                        Cmd::WriteImmediate { all } => {
                            written.extend(all.iter().filter_map(|(va, _, _)| {
                                if let Va::At { res, .. } = va {
                                    Some(*res)
                                } else {
                                    None
                                }
                            }));
                        }
                        _ => {}
                    }
                }
            }
            states.decay();
            if i > 0 {
                by_cpu.extend(self.delta_parts[i].iter().map(|(d, _)| d.res));
            }
        }
        // Buffers any unordered-access view names.
        let is_buffer = |id: u32| {
            self.objects.get(&id).is_some_and(|o| {
                self.frame.resources[o.index].desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0
            })
        };
        let simultaneous = |id: u32| {
            self.objects.get(&id).is_some_and(|o| {
                self.frame.resources[o.index].desc.flags
                    & D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS.0
                    != 0
            })
        };
        let views = self
            .frame
            .descriptor_heaps
            .iter()
            .flat_map(|h| h.runs.iter().map(|(_, _, s)| s));
        let late = self
            .frame
            .submits
            .iter()
            .flat_map(|s| s.views.iter().map(|(_, _, s)| s));
        for s in views.chain(late).filter(|s| s.kind == slot::UAV) {
            for id in [s.res, s.counter] {
                if is_buffer(id) || simultaneous(id) {
                    written.insert(id);
                }
            }
        }
        written.extend(by_cpu);
        for id in self.start.keys() {
            self.end
                .insert(*id, states.get(*id).unwrap_or(vec![COMMON]));
        }
        let mut all: Vec<u32> = written
            .iter()
            .copied()
            .filter(|id| {
                self.objects
                    .get(id)
                    .is_some_and(|o| !self.frame.resources[o.index].idle)
            })
            .collect();
        all.sort_unstable();
        self.written = all;
        let mut ids: Vec<u32> = written
            .into_iter()
            .filter(|id| {
                self.objects.get(id).is_some_and(|o| {
                    let r = &self.frame.resources[o.index];
                    let back = matches!(&r.place, Place::Committed { props, .. } if gpu::seen(props) == Seen::ReadBack);
                    !r.idle && !back && !matches!(r.place, Place::BackBuffer {})
                })
            })
            .collect();
        ids.sort_unstable();
        // Without restoring they are of no use, and their room may be what
        // the frame itself lacks.
        if !wanted {
            ids.clear();
        }
        let mut total = 0u64;
        let mut in_pc = 0u64;
        for id in ids {
            let o = &self.objects[&id];
            let r = &self.frame.resources[o.index];
            let mut desc = gpu::to_desc(&r.desc);
            desc.Alignment = 0;
            // Copies are only copied to and from; a depth format needs its
            // flag.
            if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
            }
            // SAFETY: a plain query.
            let size = unsafe { self.device.GetResourceAllocationInfo(0, &[desc]) }.SizeInBytes;
            let room = self.room();
            let buffer = r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0;
            // With all buffers in the card's memory there is no room for
            // their copies as well.
            let pc = buffer && room.is_some_and(|room| room < size + (1 << 30));
            let props = if pc {
                D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_CUSTOM,
                    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
                    MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                    ..Default::default()
                }
            } else {
                D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                }
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation.
            let result = unsafe {
                self.device.CreateCommittedResource(
                    &props,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut made,
                )
            };
            match (result, made) {
                (Ok(()), Some(m)) => {
                    total += size;
                    in_pc += if pc { size } else { 0 };
                    self.masters.push((id, m));
                }
                (e, _) => self.note(format!(
                    "no copy of resource {id} to restore it from ({e:?})"
                )),
            }
        }
        tracing::info!(
            resources = self.masters.len(),
            mb = total >> 20,
            in_pc_memory_mb = in_pc >> 20,
            "copies of what the frame changes"
        );
        // Filled now: the resources are as at the frame's start. Masters
        // stay in the copy-source state (buffers decay).
        let (masters, objects, start) = (&self.masters, &self.objects, &self.start);
        let fill = |worker: &mut Worker, some: &[(u32, ID3D12Resource)]| -> Result<()> {
            let (mut before, mut after) = (gpu::Moves::default(), gpu::Moves::default());
            for (id, m) in some {
                let Some(state) = start.get(id) else { continue };
                let o = &objects[id];
                let to: Vec<u32> = state
                    .iter()
                    .map(|&s| {
                        if copyable(o.layouts, s) {
                            s
                        } else {
                            states::copy_source(o.layouts)
                        }
                    })
                    .collect();
                before.add(&o.res, o.layouts, state, &to);
                after.add(&o.res, o.layouts, &to, state);
                before
                    .legacy
                    .push(gpu::transition(m, ALL, COMMON, COPY_DEST));
                after
                    .legacy
                    .push(gpu::transition(m, ALL, COPY_DEST, COPY_SOURCE));
            }
            worker.run(|list| {
                // SAFETY: an open list; live resources of one size.
                unsafe {
                    before.record(list);
                    for (id, m) in some {
                        list.CopyResource(m, &objects[id].res);
                    }
                    after.record(list);
                }
            })?;
            Ok(())
        };
        // A list the runtime refuses (an argument it does not take) runs
        // nothing: the copies are then made one by one, and those it refuses
        // are left out.
        let mut refused: Vec<(u32, String)> = Vec::new();
        for some in masters.chunks(256) {
            let Err(error) = fill(&mut self.worker, some) else {
                continue;
            };
            // SAFETY: a plain query.
            if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                return Err(error);
            }
            for one in some.chunks(1) {
                if let Err(e) = fill(&mut self.worker, one) {
                    // SAFETY: a plain query.
                    if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                        return Err(e);
                    }
                    refused.push((one[0].0, format!("{e}")));
                }
            }
        }
        if !refused.is_empty() {
            for m in self.info.as_ref().map(debug_messages).unwrap_or_default() {
                tracing::error!("{m}");
            }
            let gone: HashSet<u32> = refused.iter().map(|(id, _)| *id).collect();
            self.masters.retain(|(id, _)| !gone.contains(id));
            let count = refused.len();
            for (id, e) in refused.into_iter().take(20) {
                let r = &self.frame.resources[self.objects[&id].index];
                let place = match &r.place {
                    Place::Placed { heap, .. } => {
                        let h = self.frame.heaps.iter().find(|h| h.id == *heap);
                        format!("placed in a heap of type {:?}", h.map(|h| h.props.kind))
                    }
                    Place::Committed { props, .. } => format!("committed of heap type {}", props.kind),
                    Place::BackBuffer {} => "a back buffer".to_owned(),
                };
                let said = format!(
                    "no copy of resource {id} to restore it from: copying it is refused ({e}); {} {place}, \
                     flags {:#x}, made in {:#x}, layouts {}, start {:?}",
                    self.describe(id),
                    r.desc.flags,
                    r.made_in,
                    r.layouts,
                    self.start.get(&id)
                );
                self.note(said);
            }
            self.note(format!("{count} resources have no copy to restore them from: copying them is refused"));
        }
        Ok(())
    }

    /// The card's memory budget and use, and the use of the PC's memory, in
    /// MB.
    fn memory(&self) -> Option<[u64; 3]> {
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut pc = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter3 = factory
                .EnumAdapterByLuid(self.device.GetAdapterLuid())
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut pc)
                .ok()?;
        }
        Some([
            own.Budget >> 20,
            own.CurrentUsage >> 20,
            pc.CurrentUsage >> 20,
        ])
    }

    /// What is free of the card's memory budget.
    fn room(&self) -> Option<u64> {
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter3 = factory
                .EnumAdapterByLuid(self.device.GetAdapterLuid())
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
        }
        Some(own.Budget.saturating_sub(own.CurrentUsage))
    }

    /// Puts back what a run changed.
    fn restore(&mut self, contents: bool) -> Result<()> {
        if self.fresh {
            return Ok(());
        }
        let restored: HashMap<u32, &ID3D12Resource> = if contents {
            self.masters.iter().map(|(id, m)| (*id, m)).collect()
        } else {
            HashMap::new()
        };
        let [mut idle, mut into, mut back, mut plain] = Default::default();
        for (id, start) in &self.start {
            let Some(o) = self.objects.get(id) else {
                continue;
            };
            let end = self.end.get(id).unwrap_or(start);
            let (layouts, dest) = (o.layouts, [states::copy_dest(o.layouts)]);
            if restored.contains_key(id) {
                gpu::Moves::add(&mut into, &o.res, layouts, end, &dest);
                gpu::Moves::add(&mut back, &o.res, layouts, &dest, start);
            } else if self.frame.resources[o.index].idle {
                gpu::Moves::add(&mut idle, &o.res, layouts, end, start);
            } else {
                gpu::Moves::add(&mut plain, &o.res, layouts, end, start);
            }
        }
        let objects = &self.objects;
        self.worker.run(|list| {
            // SAFETY: an open list; live resources, each copied from one of
            // its own description.
            unsafe {
                idle.record(list);
                list.ResourceBarrier(&[alias()]);
                plain.record(list);
                into.record(list);
                for (id, m) in &restored {
                    list.CopyResource(&objects[id].res, *m);
                }
                back.record(list);
            }
        })?;
        self.fresh = true;
        Ok(())
    }

    /// The frame's lists: for each submission, its lists' commands.
    fn submits(&self) -> Vec<Vec<Vec<Cmd>>> {
        self.frame
            .submits
            .iter()
            .map(|s| {
                s.lists
                    .iter()
                    .filter(|&&l| l != MISSING)
                    .filter_map(|&l| self.commands.get(l as usize).cloned())
                    .collect()
            })
            .collect()
    }

    /// Makes the lists of all submissions, and before each one's the copies
    /// of what the CPU wrote.
    fn build(&self, submits: &[Vec<Vec<Cmd>>], o: &Options) -> Result<Sends> {
        // Room for the timestamps of every command that has one.
        let count: usize = submits
            .iter()
            .flatten()
            .map(|c| {
                2 + if o.detailed {
                    c.iter().filter(|c| c.works() || c.is_barrier()).count()
                } else {
                    0
                }
            })
            .sum::<usize>()
            + 2 * submits.len();
        let mut heap: Option<ID3D12QueryHeap> = None;
        let desc = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: count.max(1) as u32,
            NodeMask: 0,
        };
        // SAFETY: plain creation.
        unsafe { self.device.CreateQueryHeap(&desc, &mut heap)? };
        let heap = heap.context("no timestamps")?;
        let (back, data) = gpu::buffer(
            &self.device,
            D3D12_HEAP_TYPE_READBACK,
            count.max(1) as u64 * 8,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        let mut next = 0u32;
        let mut steps = Vec::new();
        for (i, lists) in submits.iter().enumerate() {
            let parts = self.delta_parts.get(i).filter(|p| !p.is_empty());
            let delta = match (parts, &self.deltas) {
                (Some(parts), Some(from)) => {
                    let open = self.open(&heap, &mut next)?;
                    // SAFETY: an open list; live buffers.
                    unsafe {
                        let mut seen = HashSet::new();
                        let mut after = Vec::new();
                        for (d, at) in parts {
                            let Some(ob) = self.objects.get(&d.res) else {
                                continue;
                            };
                            open.1.CopyBufferRegion(&ob.res, d.at, from, *at, d.len);
                            if seen.insert(d.res) {
                                // Back to the common state by itself, for
                                // lists in the same submission.
                                after.push(gpu::transition(&ob.res, ALL, COPY_DEST, COMMON));
                            }
                        }
                        barriers(&open.1, &after);
                    }
                    Some(self.close(open, &heap, &mut next, Vec::new())?)
                }
                _ => None,
            };
            let mut built = Vec::new();
            for cmds in lists {
                let open = self.open(&heap, &mut next)?;
                let stamps = self.translate(
                    &open.1,
                    cmds,
                    i,
                    o.detailed.then_some((&heap, &mut next)),
                    o.wait_all,
                );
                built.push(self.close(open, &heap, &mut next, stamps)?);
            }
            steps.push((delta, built));
        }
        let resolve = {
            let open = self.plain_list()?;
            // SAFETY: an open list; `next` queries were written.
            unsafe {
                open.1.ResolveQueryData(
                    &heap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    0,
                    next.max(1),
                    &back,
                    0,
                );
                open.1.Close()?;
            }
            open
        };
        Ok(Sends {
            steps,
            resolve,
            _heap: heap,
            _back: back,
            data: data as usize,
            count: next,
        })
    }

    /// Records a wait for everything before, with all caches written out.
    ///
    /// # Safety
    /// An open list.
    unsafe fn wait_for_all(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: the caller's; a feature structure of its size.
        unsafe {
            let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
            let size = size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32;
            let known = self
                .device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut o).cast(), size)
                .is_ok();
            if known
                && o.EnhancedBarriersSupported.as_bool()
                && let Ok(list) = list.cast::<ID3D12GraphicsCommandList7>()
            {
                let all = [D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_ALL,
                    SyncAfter: D3D12_BARRIER_SYNC_ALL,
                    AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                    AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                }];
                list.Barrier(&[D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 {
                        pGlobalBarriers: all.as_ptr(),
                    },
                }]);
            } else {
                list.ResourceBarrier(&[alias(), uav_barrier(None)]);
            }
        }
    }

    fn plain_list(&self) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> {
        // SAFETY: plain creation.
        unsafe {
            let allocator: ID3D12CommandAllocator = self
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list = self.device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None,
            )?;
            Ok((allocator, list))
        }
    }

    fn open(
        &self,
        heap: &ID3D12QueryHeap,
        next: &mut u32,
    ) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u32)> {
        let (allocator, list) = self.plain_list()?;
        // SAFETY: an open list; a query of the heap.
        unsafe { list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, *next) };
        *next += 1;
        Ok((allocator, list, *next - 1))
    }

    fn close(
        &self,
        (allocator, list, first): (ID3D12CommandAllocator, ID3D12GraphicsCommandList, u32),
        heap: &ID3D12QueryHeap,
        next: &mut u32,
        stamps: Vec<Stamp>,
    ) -> Result<Built> {
        // SAFETY: as above.
        unsafe {
            list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, *next);
            if let Err(e) = list.Close() {
                // A list refuses to close for a command recorded into it earlier, and the
                // error code does not say which: with `--debug-layer` its messages do.
                let said = self.info.as_ref().map(debug_messages).unwrap_or_default();
                let what = match said.is_empty() {
                    true => "a list of the frame could not be recorded again".to_owned(),
                    false => format!(
                        "a list of the frame could not be recorded again: {}",
                        said.join("; ")
                    ),
                };
                return Err(anyhow::Error::from(e).context(what));
            }
        }
        *next += 1;
        Ok(Built {
            _allocator: allocator,
            list,
            first,
            last: *next - 1,
            stamps,
        })
    }

    /// Records commands into a list, in submission `submit`.
    fn translate(
        &self,
        list: &ID3D12GraphicsCommandList,
        cmds: &[Cmd],
        submit: usize,
        mut stamp: Option<(&ID3D12QueryHeap, &mut u32)>,
        wait: bool,
    ) -> Vec<Stamp> {
        let version = self.version_of.get(submit).copied().unwrap_or(0);
        let mesh: HashSet<u32> = self
            .frame
            .pipelines
            .iter()
            .filter(|p| p.parts.iter().any(|part| matches!(part, wire::Part::Code { kind, .. } if *kind == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS.0)))
            .map(|p| p.id)
            .collect();
        let dispatches: HashSet<u32> = self
            .frame
            .signatures
            .iter()
            .filter(|s| {
                s.args
                    .iter()
                    .any(|a| a[0] == D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32)
            })
            .map(|s| s.id)
            .collect();
        let mut stamps = Vec::new();
        let mut bound = NONE;
        // The root signatures bound, for drawing and for dispatches.
        let mut roots = [NONE; 2];
        for c in cmds {
            if let Cmd::Pipeline { pso } = c {
                bound = *pso;
            }
            if let Cmd::RootSignature { graphics, root } = c {
                roots[usize::from(*graphics)] = *root;
            }
            if c.runs_shaders() && !self.pipelines.contains_key(&bound) {
                continue;
            }
            if !self.takes(c, &roots) {
                continue;
            }

            // SAFETY: an open list; the objects are the frame's, alive with
            // the player; commands the host recorded the same way.
            unsafe { self.command(list, c, version) };
            if wait && c.works() {
                // SAFETY: an open list.
                unsafe { self.wait_for_all(list) };
            }
            let timed = c.works() || c.is_barrier();
            if timed && let Some((heap, next)) = &mut stamp {
                // SAFETY: as above.
                unsafe { list.EndQuery(*heap, D3D12_QUERY_TYPE_TIMESTAMP, **next) };
                let category = match c {
                    Cmd::Barriers { .. } | Cmd::Enhanced { .. } => "barriers",
                    Cmd::Dispatch { .. } => "dispatches",
                    Cmd::Indirect { signature, .. } if dispatches.contains(signature) => {
                        "indirect dispatches"
                    }
                    Cmd::Indirect { .. } if mesh.contains(&bound) => "indirect mesh draws",
                    Cmd::Indirect { .. } => "indirect draws",
                    Cmd::Draw { .. } | Cmd::DrawIndexed { .. } | Cmd::DispatchMesh { .. } => {
                        "draws"
                    }
                    Cmd::ClearDepth { .. }
                    | Cmd::ClearTarget { .. }
                    | Cmd::ClearUavFloat { .. }
                    | Cmd::Discard { .. } => "clears",
                    Cmd::Resolve { .. } | Cmd::ResolveRegion { .. } => "resolves",
                    _ => self.copy_kind(c),
                };
                let runs = match c {
                    c if c.runs_shaders() => bound,
                    // Copies to textures by what they go to.
                    Cmd::CopyResource { dst, .. }
                    | Cmd::CopyTexture {
                        dst: Loc::Sub { res: dst, .. },
                        ..
                    } => COPY_TO | dst,
                    _ => NONE,
                };
                stamps.push((**next as usize, category, runs));
                **next += 1;
            }
        }
        stamps
    }

    /// Which copies a copy is counted with: by the memory it crosses.
    fn copy_kind(&self, c: &Cmd) -> &'static str {
        let pc = |id: u32| {
            self.objects.get(&id).is_some_and(|o| {
                matches!(&self.frame.resources[o.index].place,
                    Place::Committed { props, .. } if gpu::seen(props) != Seen::No)
            })
        };
        let res = |l: &Loc| match l {
            Loc::Sub { res, .. } | Loc::Placed { res, .. } => *res,
        };
        match c {
            Cmd::CopyBuffer { dst, src, .. } => match (pc(*dst), pc(*src)) {
                (false, true) => "copies of buffers, PC to card",
                (true, false) => "copies of buffers, card to PC",
                (true, true) => "copies of buffers, PC to PC",
                (false, false) => "copies of buffers, card to card",
            },
            Cmd::CopyTexture { dst, src, .. } => match (pc(res(dst)), pc(res(src))) {
                (false, true) => "copies of textures, PC to card",
                (true, _) => "copies of textures, to the PC",
                (false, false) => "copies of textures, card to card",
            },
            Cmd::CopyResource { .. } => "copies of whole resources",
            _ => "copies",
        }
    }

    /// Records an enhanced `Barrier` call: its groups' barriers, of the
    /// resources that are there.
    ///
    /// # Safety
    /// An open list.
    unsafe fn enhanced(&self, l: &ID3D12GraphicsCommandList, all: &[Group]) {
        let Ok(l) = l.cast::<ID3D12GraphicsCommandList7>() else {
            return;
        };
        let borrowed = |r: &ID3D12Resource| -> std::mem::ManuallyDrop<Option<ID3D12Resource>> {
            // SAFETY: a borrowed pointer the barrier never releases.
            unsafe { std::mem::transmute_copy(r) }
        };
        let (mut globals, mut textures, mut buffers) = (Vec::new(), Vec::new(), Vec::new());
        for g in all {
            match *g {
                Group::Global { sync, access } => globals.push(D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC(sync[0]),
                    SyncAfter: D3D12_BARRIER_SYNC(sync[1]),
                    AccessBefore: D3D12_BARRIER_ACCESS(access[0]),
                    AccessAfter: D3D12_BARRIER_ACCESS(access[1]),
                }),
                Group::Texture {
                    sync,
                    access,
                    layout,
                    res,
                    range,
                    flags,
                } => {
                    let Some(r) = self.resource(res) else {
                        continue;
                    };
                    textures.push(D3D12_TEXTURE_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC(sync[0]),
                        SyncAfter: D3D12_BARRIER_SYNC(sync[1]),
                        AccessBefore: D3D12_BARRIER_ACCESS(access[0]),
                        AccessAfter: D3D12_BARRIER_ACCESS(access[1]),
                        LayoutBefore: D3D12_BARRIER_LAYOUT(layout[0]),
                        LayoutAfter: D3D12_BARRIER_LAYOUT(layout[1]),
                        pResource: borrowed(r),
                        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE {
                            IndexOrFirstMipLevel: range[0],
                            NumMipLevels: range[1],
                            FirstArraySlice: range[2],
                            NumArraySlices: range[3],
                            FirstPlane: range[4],
                            NumPlanes: range[5],
                        },
                        Flags: D3D12_TEXTURE_BARRIER_FLAGS(flags),
                    });
                }
                Group::Buffer {
                    sync,
                    access,
                    res,
                    offset,
                    size,
                } => {
                    let Some(r) = self.resource(res) else {
                        continue;
                    };
                    buffers.push(D3D12_BUFFER_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC(sync[0]),
                        SyncAfter: D3D12_BARRIER_SYNC(sync[1]),
                        AccessBefore: D3D12_BARRIER_ACCESS(access[0]),
                        AccessAfter: D3D12_BARRIER_ACCESS(access[1]),
                        pResource: borrowed(r),
                        Offset: offset,
                        Size: size,
                    });
                }
            }
        }
        // Barriers of one call are not ordered among themselves: by kind is
        // the same.
        let mut groups = Vec::new();
        if !globals.is_empty() {
            groups.push(D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: globals.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pGlobalBarriers: globals.as_ptr(),
                },
            });
        }
        if !textures.is_empty() {
            groups.push(D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: textures.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pTextureBarriers: textures.as_ptr(),
                },
            });
        }
        if !buffers.is_empty() {
            groups.push(D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: buffers.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pBufferBarriers: buffers.as_ptr(),
                },
            });
        }
        if !groups.is_empty() {
            // SAFETY: the caller's open list; the barriers outlive the call
            // and their resources the player.
            unsafe { l.Barrier(&groups) };
        }
    }

    /// Whether a command that sets a root argument fits the root signature
    /// bound (`roots`: for dispatches, then for drawing). D3D12 does not
    /// check the parameter without its debug layer.
    fn takes(&self, c: &Cmd, roots: &[u32; 2]) -> bool {
        let (graphics, param) = match c {
            Cmd::Table {
                graphics, param, ..
            }
            | Cmd::Constants {
                graphics, param, ..
            }
            | Cmd::RootView {
                graphics, param, ..
            } => (*graphics, *param),
            _ => return true,
        };
        let Some(p) = self
            .params
            .get(&roots[usize::from(graphics)])
            .and_then(|all| all.get(param as usize))
        else {
            return false;
        };
        match (c, *p) {
            (Cmd::Table { .. }, Param::Table) => true,
            (Cmd::Constants { offset, values, .. }, Param::Constants(n)) => {
                u64::from(*offset) + values.len() as u64 <= u64::from(n)
            }
            (Cmd::RootView { kind, .. }, Param::View(k)) => match *kind {
                slot::CBV | slot::SRV => *kind == k,
                _ => k == slot::UAV,
            },
            _ => false,
        }
    }

    unsafe fn command(&self, l: &ID3D12GraphicsCommandList, c: &Cmd, version: usize) {
        let res = |id: u32| self.resource(id);
        let view = |s: &Slot| self.targets.get(s).copied().unwrap_or_default();
        // SAFETY: the caller's.
        unsafe {
            match c {
                Cmd::Draw {
                    vertices,
                    instances,
                    first,
                    first_instance,
                } => l.DrawInstanced(*vertices, *instances, *first, *first_instance),
                Cmd::DrawIndexed {
                    indices,
                    instances,
                    first,
                    base,
                    first_instance,
                } => {
                    l.DrawIndexedInstanced(*indices, *instances, *first, *base, *first_instance);
                }
                Cmd::Dispatch { groups } => l.Dispatch(groups[0], groups[1], groups[2]),
                Cmd::DispatchMesh { groups } => {
                    if let Ok(l) = l.cast::<ID3D12GraphicsCommandList6>() {
                        l.DispatchMesh(groups[0], groups[1], groups[2]);
                    }
                }
                Cmd::CopyBuffer {
                    dst,
                    dst_at,
                    src,
                    src_at,
                    len,
                } => {
                    if let (Some(dst), Some(src)) = (res(*dst), res(*src)) {
                        l.CopyBufferRegion(dst, *dst_at, src, *src_at, *len);
                    }
                }
                Cmd::CopyTexture { dst, at, src, part } => {
                    let side = |loc: &Loc| match loc {
                        Loc::Sub { res: id, sub } => Some(gpu::sub_location(res(*id)?, *sub)),
                        Loc::Placed {
                            res: id,
                            offset,
                            format,
                            size,
                            pitch,
                        } => {
                            let f = D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT(*format),
                                Width: size[0],
                                Height: size[1],
                                Depth: size[2],
                                RowPitch: *pitch,
                            };
                            Some(gpu::placed_location(
                                res(*id)?,
                                D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                    Offset: *offset,
                                    Footprint: f,
                                },
                            ))
                        }
                    };
                    if let (Some(dst), Some(src)) = (side(dst), side(src)) {
                        let part = part.map(|p| D3D12_BOX {
                            left: p[0],
                            top: p[1],
                            front: p[2],
                            right: p[3],
                            bottom: p[4],
                            back: p[5],
                        });
                        l.CopyTextureRegion(
                            &dst,
                            at[0],
                            at[1],
                            at[2],
                            &src,
                            part.as_ref().map(|p| p as *const _),
                        );
                    }
                }
                Cmd::CopyResource { dst, src } => {
                    if let (Some(dst), Some(src)) = (res(*dst), res(*src)) {
                        l.CopyResource(dst, src);
                    }
                }
                Cmd::Resolve {
                    dst,
                    dst_sub,
                    src,
                    src_sub,
                    format,
                } => {
                    if let (Some(dst), Some(src)) = (res(*dst), res(*src)) {
                        l.ResolveSubresource(dst, *dst_sub, src, *src_sub, DXGI_FORMAT(*format));
                    }
                }
                Cmd::ResolveRegion {
                    dst,
                    dst_sub,
                    at,
                    src,
                    src_sub,
                    part,
                    format,
                    mode,
                } => {
                    if let (Some(dst), Some(src), Ok(l)) =
                        (res(*dst), res(*src), l.cast::<ID3D12GraphicsCommandList1>())
                    {
                        let part = part.map(to_rect);
                        let part = part.as_ref().map(|r| r as *const _);
                        l.ResolveSubresourceRegion(
                            dst,
                            *dst_sub,
                            at[0],
                            at[1],
                            src,
                            *src_sub,
                            part,
                            DXGI_FORMAT(*format),
                            D3D12_RESOLVE_MODE(*mode),
                        );
                    }
                }
                Cmd::Topology { kind } => l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(*kind)),
                Cmd::Viewports { all } => {
                    let all: Vec<D3D12_VIEWPORT> = all
                        .iter()
                        .take(D3D12_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE as usize)
                        .map(|v| D3D12_VIEWPORT {
                            TopLeftX: v[0],
                            TopLeftY: v[1],
                            Width: v[2],
                            Height: v[3],
                            MinDepth: v[4],
                            MaxDepth: v[5],
                        })
                        .collect();
                    l.RSSetViewports(&all);
                }
                Cmd::Scissors { all } => {
                    let most = D3D12_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE as usize;
                    l.RSSetScissorRects(
                        &all.iter()
                            .take(most)
                            .map(|r| to_rect(*r))
                            .collect::<Vec<_>>(),
                    )
                }
                Cmd::BlendFactor { factor } => l.OMSetBlendFactor(factor.as_ref()),
                Cmd::StencilRef { value } => l.OMSetStencilRef(*value),
                Cmd::DepthBounds { min, max } => {
                    if let Ok(l) = l.cast::<ID3D12GraphicsCommandList1>() {
                        l.OMSetDepthBounds(*min, *max);
                    }
                }
                Cmd::Pipeline { pso } => {
                    if let Some(p) = self.pipelines.get(pso) {
                        l.SetPipelineState(p);
                    }
                }
                Cmd::Barriers { all } => {
                    let all: Vec<D3D12_RESOURCE_BARRIER> =
                        all.iter().filter_map(|b| self.barrier(b)).collect();
                    barriers(l, &all);
                }
                Cmd::Enhanced { all } => self.enhanced(l, all),
                Cmd::DepthBias { bias, clamp, slope } => {
                    if let Ok(l) = l.cast::<ID3D12GraphicsCommandList9>() {
                        l.RSSetDepthBias(*bias, *clamp, *slope);
                    }
                }
                Cmd::Heaps { heaps } => {
                    // One of each kind, as D3D12 takes them.
                    let mut kinds = Vec::new();
                    let all: Vec<Option<ID3D12DescriptorHeap>> = heaps
                        .iter()
                        .filter_map(|id| {
                            let heap = self.descriptors.get(id)?.0.get(version)?.heap.clone();
                            let kind = heap.GetDesc().Type;
                            (!kinds.contains(&kind)).then(|| kinds.push(kind))?;
                            Some(Some(heap))
                        })
                        .collect();
                    l.SetDescriptorHeaps(&all);
                }

                Cmd::RootSignature { graphics, root } => {
                    let root = self.roots.get(root);
                    if *graphics {
                        l.SetGraphicsRootSignature(root)
                    } else {
                        l.SetComputeRootSignature(root)
                    }
                }
                Cmd::Table {
                    graphics,
                    param,
                    heap,
                    slot,
                } => {
                    if let Some((versions, step, count)) = self.descriptors.get(heap)
                        && slot < count
                        && let Some(v) = versions.get(version)
                    {
                        let at = D3D12_GPU_DESCRIPTOR_HANDLE {
                            ptr: v.gpu + u64::from(*slot) * step,
                        };
                        if *graphics {
                            l.SetGraphicsRootDescriptorTable(*param, at)
                        } else {
                            l.SetComputeRootDescriptorTable(*param, at)
                        }
                    }
                }
                Cmd::Constants {
                    graphics,
                    param,
                    offset,
                    values,
                } => {
                    let (n, data) = (values.len() as u32, values.as_ptr().cast());
                    if *graphics {
                        l.SetGraphicsRoot32BitConstants(*param, n, data, *offset);
                    } else {
                        l.SetComputeRoot32BitConstants(*param, n, data, *offset);
                    }
                }
                Cmd::RootView {
                    graphics,
                    kind,
                    param,
                    va,
                } => {
                    let va = self.va(va);
                    match (*kind, *graphics) {
                        (slot::CBV, true) => l.SetGraphicsRootConstantBufferView(*param, va),
                        (slot::CBV, false) => l.SetComputeRootConstantBufferView(*param, va),
                        (slot::SRV, true) => l.SetGraphicsRootShaderResourceView(*param, va),
                        (slot::SRV, false) => l.SetComputeRootShaderResourceView(*param, va),
                        (_, true) => l.SetGraphicsRootUnorderedAccessView(*param, va),
                        (_, false) => l.SetComputeRootUnorderedAccessView(*param, va),
                    }
                }
                Cmd::IndexBuffer { view } => {
                    let v = view
                        .as_ref()
                        .map(|(va, size, format)| D3D12_INDEX_BUFFER_VIEW {
                            BufferLocation: self.va(va),
                            SizeInBytes: *size,
                            Format: DXGI_FORMAT(*format),
                        });
                    l.IASetIndexBuffer(v.as_ref().map(|v| v as *const _));
                }
                Cmd::VertexBuffers {
                    start,
                    views,
                    count,
                } => {
                    // Slots past the last one are left out.
                    let room = D3D12_IA_VERTEX_INPUT_RESOURCE_SLOT_COUNT.saturating_sub(*start);
                    match views {
                        _ if room == 0 => {}
                        Some(views) => {
                            let all: Vec<D3D12_VERTEX_BUFFER_VIEW> = views
                                .iter()
                                .take(room as usize)
                                .map(|(va, size, stride)| D3D12_VERTEX_BUFFER_VIEW {
                                    BufferLocation: self.va(va),
                                    SizeInBytes: *size,
                                    StrideInBytes: *stride,
                                })
                                .collect();
                            l.IASetVertexBuffers(*start, Some(&all));
                        }
                        None => l.IASetVertexBuffers(
                            *start,
                            Some(&vec![
                                D3D12_VERTEX_BUFFER_VIEW::default();
                                (*count).min(room) as usize
                            ]),
                        ),
                    }
                }
                Cmd::Targets { colors, depth } => {
                    let colors: Vec<D3D12_CPU_DESCRIPTOR_HANDLE> = colors
                        .iter()
                        .take(D3D12_SIMULTANEOUS_RENDER_TARGET_COUNT as usize)
                        .map(view)
                        .collect();
                    let depth = depth.as_ref().map(view);
                    l.OMSetRenderTargets(
                        colors.len() as u32,
                        (!colors.is_empty()).then_some(colors.as_ptr()),
                        false,
                        depth.as_ref().map(|d| d as *const _),
                    );
                }
                Cmd::ClearDepth {
                    view: v,
                    flags,
                    depth,
                    stencil,
                    rects,
                } => {
                    let rects: Vec<RECT> = rects.iter().map(|r| to_rect(*r)).collect();
                    let rects = (!rects.is_empty()).then_some(&rects[..]);
                    if self.objects.contains_key(&v.res) {
                        l.ClearDepthStencilView(
                            view(v),
                            D3D12_CLEAR_FLAGS(*flags),
                            *depth,
                            *stencil,
                            rects,
                        );
                    }
                }
                Cmd::ClearTarget {
                    view: v,
                    color,
                    rects,
                } => {
                    let rects: Vec<RECT> = rects.iter().map(|r| to_rect(*r)).collect();
                    let rects = (!rects.is_empty()).then_some(&rects[..]);
                    if self.objects.contains_key(&v.res) {
                        l.ClearRenderTargetView(view(v), color, rects);
                    }
                }
                Cmd::ClearUavFloat {
                    heap,
                    index,
                    view: v,
                    color,
                    rects,
                } => {
                    if let Some((versions, step, count)) = self.descriptors.get(heap)
                        && index < count
                        && let Some(version) = versions.get(version)
                        && let (Some(resource), Some(cpu)) = (res(v.res), self.targets.get(v))
                    {
                        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                            ptr: version.gpu + u64::from(*index) * step,
                        };
                        let rects: Vec<RECT> = rects.iter().map(|r| to_rect(*r)).collect();
                        l.ClearUnorderedAccessViewFloat(gpu, *cpu, resource, color, &rects);
                    }
                }
                Cmd::Discard {
                    res: id,
                    rects,
                    subs,
                } => {
                    if let Some(r) = res(*id) {
                        let rects: Vec<RECT> = rects.iter().map(|r| to_rect(*r)).collect();
                        let region = subs.map(|s| D3D12_DISCARD_REGION {
                            NumRects: rects.len() as u32,
                            pRects: if rects.is_empty() {
                                std::ptr::null()
                            } else {
                                rects.as_ptr()
                            },
                            FirstSubresource: s[0],
                            NumSubresources: s[1],
                        });
                        l.DiscardResource(r, region.as_ref().map(|r| r as *const _));
                    }
                }
                Cmd::BeginQuery { heap, kind, index } => {
                    if let Some(h) = self.queries.get(heap) {
                        l.BeginQuery(h, D3D12_QUERY_TYPE(*kind), *index);
                    }
                }
                Cmd::EndQuery { heap, kind, index } => {
                    if let Some(h) = self.queries.get(heap) {
                        l.EndQuery(h, D3D12_QUERY_TYPE(*kind), *index);
                    }
                }
                Cmd::ResolveQuery {
                    heap,
                    kind,
                    first,
                    count,
                    dst,
                    at,
                } => {
                    if let (Some(h), Some(dst)) = (self.queries.get(heap), res(*dst)) {
                        l.ResolveQueryData(h, D3D12_QUERY_TYPE(*kind), *first, *count, dst, *at);
                    }
                }
                Cmd::Indirect {
                    signature,
                    most,
                    args,
                    at,
                    count,
                    count_at,
                } => {
                    let counter = res(*count);
                    if let (Some(s), Some(a)) = (self.signatures.get(signature), res(*args))
                        && (*count == NONE || counter.is_some())
                    {
                        l.ExecuteIndirect(s, *most, a, *at, counter, *count_at);
                    }
                }
                Cmd::Predication { res, at, op } => {
                    if *res == NONE {
                        l.SetPredication(None, 0, D3D12_PREDICATION_OP_EQUAL_ZERO);
                    } else if let Some(buffer) = self.predicate(*res, *at, *op) {
                        l.SetPredication(buffer, *at, D3D12_PREDICATION_OP(*op));
                    } else {
                        l.SetPredication(
                            self.skip_predicate.as_ref(),
                            0,
                            D3D12_PREDICATION_OP_EQUAL_ZERO,
                        );
                    }
                }
                Cmd::WriteImmediate { all } => {
                    if let Ok(l) = l.cast::<ID3D12GraphicsCommandList2>() {
                        let all: Vec<&(Va, u32, i32)> =
                            all.iter().filter(|(va, _, _)| self.va(va) != 0).collect();
                        let params: Vec<D3D12_WRITEBUFFERIMMEDIATE_PARAMETER> = all
                            .iter()
                            .map(|(va, v, _)| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
                                Dest: self.va(va),
                                Value: *v,
                            })
                            .collect();
                        let modes: Vec<D3D12_WRITEBUFFERIMMEDIATE_MODE> = all
                            .iter()
                            .map(|(_, _, m)| D3D12_WRITEBUFFERIMMEDIATE_MODE(*m))
                            .collect();
                        if !params.is_empty() {
                            l.WriteBufferImmediate(
                                params.len() as u32,
                                params.as_ptr(),
                                Some(modes.as_ptr()),
                            );
                        }
                    }
                }
            }
        }
    }

    fn barrier(&self, b: &Barrier) -> Option<D3D12_RESOURCE_BARRIER> {
        Some(match b {
            Barrier::Transition {
                flags,
                res,
                sub,
                before,
                after,
            } => {
                let mut t =
                    gpu::transition(self.resource(*res)?, *sub, *before as u32, *after as u32);
                t.Flags = D3D12_RESOURCE_BARRIER_FLAGS(*flags);
                t
            }
            Barrier::Uav { flags, res } => {
                let mut u = uav_barrier(if *res == NONE {
                    None
                } else {
                    Some(self.resource(*res)?)
                });
                u.Flags = D3D12_RESOURCE_BARRIER_FLAGS(*flags);
                u
            }
            Barrier::Alias {
                flags,
                before,
                after,
            } => {
                // 2026-11-29: a side the capture has as a committed resource shares no memory
                // here (the targets the layer overlays in a heap of its own are recorded so),
                // and a barrier that names one is refused when the list closes ("committed
                // resource memory cannot be aliased"), which failed every list of such a
                // frame. The barrier that names nothing waits for the same writes.
                let committed = |id: &u32| {
                    self.objects.get(id).is_some_and(|o| {
                        !matches!(self.frame.resources[o.index].place, Place::Placed { .. })
                    })
                };
                if committed(before) || committed(after) {
                    let mut a = alias();
                    a.Flags = D3D12_RESOURCE_BARRIER_FLAGS(*flags);
                    return Some(a);
                }
                let side = |id: &u32| -> std::mem::ManuallyDrop<Option<ID3D12Resource>> {
                    // SAFETY: a borrowed pointer (or none) never released.
                    self.resource(*id)
                        .map_or(std::mem::ManuallyDrop::new(None), |r| unsafe {
                            std::mem::transmute_copy(r)
                        })
                };
                D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                    Flags: D3D12_RESOURCE_BARRIER_FLAGS(*flags),
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                            pResourceBefore: side(before),
                            pResourceAfter: side(after),
                        }),
                    },
                }
            }
        })
    }

    /// Sends the frame, waits for it, and reads the timestamps.
    fn send(&mut self, s: &Sends) -> Result<Vec<u64>> {
        let cast = |l: &ID3D12GraphicsCommandList| l.cast::<ID3D12CommandList>().map(Some);
        // SAFETY: closed lists whose last run has finished.
        unsafe {
            for (delta, lists) in &s.steps {
                if let Some(d) = delta {
                    self.worker.queue.ExecuteCommandLists(&[cast(&d.list)?]);
                }
                let all = lists
                    .iter()
                    .map(|l| cast(&l.list))
                    .collect::<windows::core::Result<Vec<_>>>()?;
                if !all.is_empty() {
                    self.worker.queue.ExecuteCommandLists(&all);
                }
            }
            self.worker
                .queue
                .ExecuteCommandLists(&[cast(&s.resolve.1)?]);
        }
        self.worker
            .idle()
            .context("waiting for the replayed frame")?;
        // SAFETY: the mapping of `count` resolved timestamps.
        Ok(unsafe { std::slice::from_raw_parts(s.data as *const u64, s.count as usize) }.to_vec())
    }

    /// Runs the frame as the options say.
    pub fn run(&mut self, o: &Options) -> Result<Report> {
        let mut made = self.prepare(o)?;
        let mut stamps = Vec::new();
        for _ in 0..o.loops.max(1) {
            stamps.push(self.once(o, &mut made)?);
        }
        self.finish(o, made, &stamps)
    }

    /// The lists for a run.
    fn prepare(&mut self, o: &Options) -> Result<(Sends, Report)> {
        let report = Report {
            notes: self.notes.clone(),
            ..Default::default()
        };
        let submits = self.submits();
        Ok((self.build(&submits, o)?, report))
    }

    /// One run of the frame, noted in the report; its timestamps.
    fn once(&mut self, o: &Options, (built, report): &mut (Sends, Report)) -> Result<Vec<u64>> {
        self.restore(o.restore)
            .context("restoring the recorded frame")?;
        self.fresh = false;
        let stamps = self
            .send(built)
            .inspect_err(|_| {
                if o.breadcrumbs {
                    log_replay_breadcrumbs(&self.device);
                }
            })
            .context("executing recorded command lists")?;
        if let Some((db, _, hash, _)) =
            self.picture_now().context("reading the replayed picture")?
        {
            report.pictures.push((db, hash));
        }
        let ms = |a: u32, b: u32| {
            stamps[b as usize].saturating_sub(stamps[a as usize]) as f64 * 1e3 / self.frequency
        };
        let lists: Vec<&Built> = built.steps.iter().flat_map(|(_, l)| l).collect();
        let (Some(first), Some(last)) = (lists.first(), lists.last()) else {
            bail!("no lists to run");
        };
        let delta = built.steps.iter().filter_map(|(d, _)| d.as_ref());
        report.delta_ms.push(
            delta
                .filter(|d| d.first > first.first)
                .map(|d| ms(d.first, d.last))
                .sum(),
        );
        report.frame_ms.push(ms(first.first, last.last));
        let each = |l: &[Built]| match (l.first(), l.last()) {
            (Some(a), Some(b)) => ms(a.first, b.last),
            _ => 0.0,
        };
        report.submits = built
            .steps
            .iter()
            .map(|(_, l)| (l.len(), each(l)))
            .collect();
        report
            .busy_ms
            .push(report.submits.iter().map(|s| s.1).sum());
        Ok(stamps)
    }

    /// The report after the last run.
    fn finish(
        &mut self,
        o: &Options,
        (built, mut report): (Sends, Report),
        stamps: &[Vec<u64>],
    ) -> Result<Report> {
        if o.detailed {
            self.detail(&built, stamps, o, &mut report);
        }
        self.picture(o, &mut report)?;
        if let Some(q) = &self.info {
            report.notes.extend(debug_messages(q));
        }
        Ok(report)
    }

    /// The time by command: the median of the loops, without the first (which
    /// is slower) where there are others.
    fn detail(&self, built: &Sends, stamps: &[Vec<u64>], o: &Options, report: &mut Report) {
        let mut kinds: BTreeMap<&str, (Vec<f64>, u32)> = BTreeMap::new();
        let mut shaders: HashMap<u32, (Vec<f64>, u32)> = HashMap::new();
        let loops = if stamps.len() > 2 {
            &stamps[1..]
        } else {
            stamps
        };
        for stamps in loops {
            let mut of_kind: BTreeMap<&str, (f64, u32)> = BTreeMap::new();
            let mut of_shader: HashMap<u32, (f64, u32)> = HashMap::new();
            for l in built.steps.iter().flat_map(|(_, l)| l) {
                let mut before = stamps[l.first as usize];
                for &(at, kind, pso) in &l.stamps {
                    let ms = stamps[at].saturating_sub(before) as f64 * 1e3 / self.frequency;
                    before = before.max(stamps[at]);
                    let k = of_kind.entry(kind).or_default();
                    *k = (k.0 + ms, k.1 + 1);
                    if pso != NONE {
                        let s = of_shader.entry(pso).or_default();
                        *s = (s.0 + ms, s.1 + 1);
                    }
                }
            }
            for (k, (ms, n)) in of_kind {
                let all = kinds.entry(k).or_default();
                all.0.push(ms);
                all.1 = n;
            }
            for (k, (ms, n)) in of_shader {
                let all = shaders.entry(k).or_default();
                all.0.push(ms);
                all.1 = n;
            }
        }
        let kinds = kinds.into_iter().map(|(k, (ms, n))| (k, (median(&ms), n)));
        let shaders = shaders
            .into_iter()
            .map(|(k, (ms, n))| (k, (median(&ms), n)));
        report.categories = kinds
            .into_iter()
            .map(|(k, (ms, n))| (k.to_owned(), ms, n))
            .collect();
        report.categories.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut all: Vec<(f64, u32, u32)> = shaders
            .into_iter()
            .map(|(pso, (ms, n))| (ms, n, pso))
            .collect();
        all.sort_by(|a, b| b.0.total_cmp(&a.0));
        all.truncate(o.top);
        report.shaders = all
            .into_iter()
            .map(|(ms, n, pso)| {
                let name = match self
                    .objects
                    .get(&(pso & !COPY_TO))
                    .filter(|_| pso & COPY_TO != 0)
                {
                    Some(o) => {
                        let r = &self.frame.resources[o.index];
                        format!("copies to #{} {}", pso & !COPY_TO, r.name)
                    }
                    None => self.pipeline_name(pso),
                };
                (ms, n, name)
            })
            .collect();
    }

    /// The presented picture as it is now: dB against the recorded one,
    /// whether its bytes are the same, its hash, and its pixels.
    fn picture_now(&mut self) -> Result<Option<(f64, bool, String, Vec<u8>)>> {
        let Some(p) = self.frame.presents.last().cloned() else {
            return Ok(None);
        };
        let Some(bytes) = self.contents(p.res)? else {
            return Ok(None);
        };
        let Some(rgb) = gpu::rgb(p.width, p.height, p.pitch, p.format, &bytes) else {
            return Ok(None);
        };
        let mut recorded = vec![0; bytes.len()];
        read_at(
            &File::open(self.folder.join(wire::PRESENT))?,
            &mut recorded,
            p.file,
        )?;
        let was = gpu::rgb(p.width, p.height, p.pitch, p.format, &recorded).unwrap_or_default();
        let hash = blake3::hash(&rgb).to_hex().to_string();
        Ok(Some((
            gpu::psnr(&rgb, &was),
            rows_equal(&p, &bytes, &recorded),
            hash,
            rgb,
        )))
    }

    /// Saves the presented picture and compares it with the recorded one.
    fn picture(&mut self, o: &Options, report: &mut Report) -> Result<()> {
        let Some(p) = self.frame.presents.last().cloned() else {
            report.notes.push("no picture was presented".into());
            return Ok(());
        };
        let Some(bytes) = self.contents(p.res)? else {
            report
                .notes
                .push("the presented texture is not there".into());
            return Ok(());
        };
        let Some(rgb) = gpu::rgb(p.width, p.height, p.pitch, p.format, &bytes) else {
            report
                .notes
                .push("the presented format is not shown".into());
            return Ok(());
        };
        let path = o
            .image
            .clone()
            .unwrap_or_else(|| self.folder.join("replay.jxcap.png"));
        std::fs::write(&path, gpu::png(p.width, p.height, &rgb))?;
        let mut recorded = vec![0; bytes.len()];
        read_at(
            &File::open(self.folder.join(wire::PRESENT))?,
            &mut recorded,
            p.file,
        )?;
        let was = gpu::rgb(p.width, p.height, p.pitch, p.format, &recorded).unwrap_or_default();
        report.picture = Some((gpu::psnr(&rgb, &was), rows_equal(&p, &bytes, &recorded)));
        report.notes.push(format!(
            "picture {} (blake3 {}; recorded {})",
            path.display(),
            &blake3::hash(&rgb).to_hex()[..16],
            &blake3::hash(&was).to_hex()[..16]
        ));
        Ok(())
    }

    /// What a resource holds now (after a run): a buffer's bytes, or a
    /// texture's first subresource in its copyable layout.
    pub fn contents(&mut self, id: u32) -> Result<Option<Vec<u8>>> {
        self.contents_of(id, 0)
    }

    /// As [`Player::contents`], of a texture's subresource `sub`.
    pub fn contents_of(&mut self, id: u32, sub: u32) -> Result<Option<Vec<u8>>> {
        let Some(o) = self.objects.get(&id) else {
            return Ok(None);
        };
        let (res, r, subs, layouts) = (
            o.res.clone(),
            &self.frame.resources[o.index],
            o.subs,
            o.layouts,
        );
        let desc = gpu::to_desc(&r.desc);
        let is_buffer = r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0;
        let states = if self.fresh { &self.start } else { &self.end };
        let state = states.get(&id).cloned().unwrap_or(vec![COMMON]);
        let (f, total) = if is_buffer {
            (Vec::new(), r.desc.width)
        } else {
            gpu::footprints(&self.device, &desc, sub, 1)
        };
        let (back, data) = gpu::buffer(
            &self.device,
            D3D12_HEAP_TYPE_READBACK,
            total,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        self.worker.run(|list| {
            if is_buffer {
                // SAFETY: an open list; live buffers.
                unsafe { list.CopyBufferRegion(&back, 0, &res, 0, total) };
            } else if !layouts && (state.len() == 1 || subs == 1) {
                read_sub(list, &res, sub, state[0], &back, f[0]);
            } else {
                let (mut before, mut after) = (gpu::Moves::default(), gpu::Moves::default());
                let from = [states::copy_source(layouts)];
                before.add(&res, layouts, &state, &from);
                after.add(&res, layouts, &from, &state);
                // SAFETY: an open list; live resources.
                unsafe { before.record(list) };
                // (In the copy source state, which a legacy read takes as it is.)
                read_sub(list, &res, sub, COPY_SOURCE, &back, f[0]);
                // SAFETY: as above.
                unsafe { after.record(list) };
            }
        })?;
        // SAFETY: the buffer's mapping; the copy into it has run.
        Ok(Some(
            unsafe { std::slice::from_raw_parts(data, total as usize) }.to_vec(),
        ))
    }

    /// The id of the resource of a name (tests).
    pub fn named(&self, name: &str) -> Option<u32> {
        self.frame
            .resources
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.id)
    }
}

/// Everything to send for a frame.
struct Sends {
    /// For each submission: the copies of what the CPU wrote, its lists.
    steps: Vec<(Option<Built>, Vec<Built>)>,
    resolve: (ID3D12CommandAllocator, ID3D12GraphicsCommandList),
    _heap: ID3D12QueryHeap,
    _back: ID3D12Resource,
    data: usize,
    count: u32,
}

fn rows_equal(p: &wire::Present, a: &[u8], b: &[u8]) -> bool {
    let texel = match p.format {
        9..=14 => 8,
        _ => 4,
    };
    (0..p.height as usize).all(|y| {
        let from = y * p.pitch as usize;
        let to = from + p.width as usize * texel;
        a.get(from..to) == b.get(from..to)
    })
}

/// Whether a texture in `s` is copied from as it is, for a copy of it.
fn copyable(layouts: bool, s: u32) -> bool {
    if layouts {
        states::readable(true, s)
    } else {
        s & COPY_SOURCE != 0
    }
}

/// What a root signature's parameter takes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Param {
    Table,
    /// So many 32-bit values.
    Constants(u32),
    /// A buffer's address, for a view of this kind.
    View(u8),
}

/// The parameters of a root signature, read from its blob.
fn params(blob: &[u8]) -> Option<Vec<Param>> {
    let param = |kind: D3D12_ROOT_PARAMETER_TYPE, values: u32| match kind {
        D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => Param::Table,
        D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => Param::Constants(values),
        D3D12_ROOT_PARAMETER_TYPE_CBV => Param::View(slot::CBV),
        D3D12_ROOT_PARAMETER_TYPE_SRV => Param::View(slot::SRV),
        _ => Param::View(slot::UAV),
    };
    /// # Safety
    /// `p` points at `n` of them, or `n` is 0.
    unsafe fn all<'a, T>(p: *const T, n: u32) -> Option<&'a [T]> {
        match n {
            0 => Some(&[]),
            // SAFETY: the caller's.
            _ => (!p.is_null()).then(|| unsafe { std::slice::from_raw_parts(p, n as usize) }),
        }
    }
    let mut made: Option<ID3D12VersionedRootSignatureDeserializer> = None;
    // SAFETY: the blob is read while the call runs. The description is the
    // deserializer's, and is read while it lives; a parameter's values are
    // read only from a parameter of constants.
    unsafe {
        D3D12CreateVersionedRootSignatureDeserializer(
            blob.as_ptr().cast(),
            blob.len(),
            &ID3D12VersionedRootSignatureDeserializer::IID,
            &mut made as *mut _ as *mut _,
        )
        .ok()?;
        let made = made?;
        let d = made.GetUnconvertedRootSignatureDesc().as_ref()?;
        let values = |kind, c: &D3D12_ROOT_CONSTANTS| {
            if kind == D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS {
                c.Num32BitValues
            } else {
                0
            }
        };
        Some(match d.Version {
            D3D_ROOT_SIGNATURE_VERSION_1_0 => {
                let d = &d.Anonymous.Desc_1_0;
                all(d.pParameters, d.NumParameters)?
                    .iter()
                    .map(|p| {
                        param(
                            p.ParameterType,
                            values(p.ParameterType, &p.Anonymous.Constants),
                        )
                    })
                    .collect()
            }
            D3D_ROOT_SIGNATURE_VERSION_1_1 => {
                let d = &d.Anonymous.Desc_1_1;
                all(d.pParameters, d.NumParameters)?
                    .iter()
                    .map(|p| {
                        param(
                            p.ParameterType,
                            values(p.ParameterType, &p.Anonymous.Constants),
                        )
                    })
                    .collect()
            }
            D3D_ROOT_SIGNATURE_VERSION_1_2 => {
                let d = &d.Anonymous.Desc_1_2;
                all(d.pParameters, d.NumParameters)?
                    .iter()
                    .map(|p| {
                        param(
                            p.ParameterType,
                            values(p.ParameterType, &p.Anonymous.Constants),
                        )
                    })
                    .collect()
            }
            _ => return None,
        })
    }
}

fn to_rect(r: [i32; 4]) -> RECT {
    RECT {
        left: r[0],
        top: r[1],
        right: r[2],
        bottom: r[3],
    }
}

/// # Safety
/// An open list; barriers of live resources.
unsafe fn barriers(list: &ID3D12GraphicsCommandList, all: &[D3D12_RESOURCE_BARRIER]) {
    for some in all.chunks(1000) {
        // SAFETY: the caller's.
        unsafe { list.ResourceBarrier(some) };
    }
}

fn uav_barrier(res: Option<&ID3D12Resource>) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: a borrowed pointer (or none) never released.
                pResource: res.map_or(std::mem::ManuallyDrop::new(None), |r| unsafe {
                    std::mem::transmute_copy(r)
                }),
            }),
        },
    }
}

/// ExecuteIndirect packets with host virtual addresses need relocation.
fn indirect_addresses(signature: &wire::Signature) -> bool {
    signature.args.iter().any(|a| {
        matches!(
            D3D12_INDIRECT_ARGUMENT_TYPE(a[0] as i32),
            D3D12_INDIRECT_ARGUMENT_TYPE_VERTEX_BUFFER_VIEW
                | D3D12_INDIRECT_ARGUMENT_TYPE_INDEX_BUFFER_VIEW
                | D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT_BUFFER_VIEW
                | D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW
                | D3D12_INDIRECT_ARGUMENT_TYPE_UNORDERED_ACCESS_VIEW
                | D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_RAYS
        )
    })
}

/// Any placed resource to any other: waits for all writes.
fn alias() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                pResourceBefore: std::mem::ManuallyDrop::new(None),
                pResourceAfter: std::mem::ManuallyDrop::new(None),
            }),
        },
    }
}

fn read_at(file: &File, mut to: &mut [u8], mut at: u64) -> std::io::Result<()> {
    while !to.is_empty() {
        let n = file.seek_read(to, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        to = &mut to[n..];
        at += n as u64;
    }
    Ok(())
}

fn make_device(
    frame: &Frame,
    debug: bool,
    breadcrumbs: bool,
) -> Result<(ID3D12Device, Option<ID3D12InfoQueue>)> {
    // SAFETY: plain creation and queries.
    unsafe {
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| {
                    l.EnableDebugLayer();
                    // Every shader access checked on the card: very slow.
                    if std::env::var_os("VICITY_REPLAY_GBV").is_some()
                        && let Ok(l) = l.cast::<ID3D12Debug1>()
                    {
                        l.SetEnableGPUBasedValidation(true);
                    }
                }),
                Err(e) => tracing::warn!("no debug layer: {e}"),
            }
        }
        if breadcrumbs {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            D3D12GetDebugInterface(&mut dred)?;
            if let Some(dred) = dred {
                dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
            }
        }
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let mut adapter = None;
        for i in 0.. {
            let Ok(a) = factory.EnumAdapters1(i) else {
                break;
            };
            let d = a.GetDesc1()?;
            // `VICITY_REPLAY_VENDOR=<hex>`: the first adapter of that vendor instead of
            // the one recorded on (1002: AMD, whose waves can be the console's 64 lanes).
            let wanted = match std::env::var("VICITY_REPLAY_VENDOR")
                .ok()
                .and_then(|v| u32::from_str_radix(v.trim(), 16).ok())
            {
                Some(vendor) => d.VendorId == vendor,
                None => (d.VendorId, d.DeviceId) == (frame.vendor, frame.device),
            };
            if wanted {
                adapter = Some(a);
                break;
            }
        }
        if adapter.is_none() {
            tracing::warn!(
                "the adapter recorded on ({}) is not here: the default one is used",
                frame.adapter
            );
        }
        let mut device: Option<ID3D12Device> = None;
        match &adapter {
            Some(a) => D3D12CreateDevice(a, D3D_FEATURE_LEVEL_12_0, &mut device)?,
            None => D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?,
        }
        let device = device.context("no device")?;
        let info = device.cast::<ID3D12InfoQueue>().ok();
        Ok((device, info))
    }
}

fn log_replay_breadcrumbs(device: &ID3D12Device) {
    let Ok(dred) = device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
        return;
    };
    // SAFETY: DRED's arrays and linked nodes live as long as the device.
    unsafe {
        if let Ok(fault) = dred.GetPageFaultAllocationOutput1()
            && fault.PageFaultVA != 0
        {
            tracing::error!(
                va = format_args!("{:#x}", fault.PageFaultVA),
                "replay GPU page fault"
            );
        }
        if let Ok(crumbs) = dred.GetAutoBreadcrumbsOutput() {
            let mut node = crumbs.pHeadAutoBreadcrumbNode;
            for _ in 0..32 {
                let Some(crumb) = node.as_ref() else { break };
                let done = crumb.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                if done < crumb.BreadcrumbCount && !crumb.pCommandHistory.is_null() {
                    let op = *crumb.pCommandHistory.add(done as usize);
                    tracing::error!(
                        done,
                        total = crumb.BreadcrumbCount,
                        op = op.0,
                        "incomplete replay command list"
                    );
                }
                node = crumb.pNext;
            }
        }
    }
}

/// The debug layer's errors: how many of each kind, and its first text.
fn debug_messages(q: &ID3D12InfoQueue) -> Vec<String> {
    let mut seen: BTreeMap<i32, (u32, String)> = BTreeMap::new();
    // SAFETY: messages read into buffers of the size asked for.
    unsafe {
        for i in 0..q.GetNumStoredMessages() {
            let mut size = 0;
            if q.GetMessage(i, None, &mut size).is_err() {
                continue;
            }
            let mut buffer = vec![0u64; size.div_ceil(8)];
            let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
            if q.GetMessage(i, Some(message), &mut size).is_err() {
                continue;
            }
            let m = &*message;
            if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                let text = || {
                    String::from_utf8_lossy(text)
                        .trim_end_matches('\0')
                        .to_owned()
                };
                seen.entry(m.ID.0).or_insert_with(|| (0, text())).0 += 1;
            }
        }
        q.ClearStoredMessages();
    }
    seen.into_iter()
        .map(|(id, (n, text))| format!("debug layer: {n} errors {id}, first: {text}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::wire::tests::Temp;

    #[test]
    fn root_parameters_are_read_from_a_blob() {
        let range = D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 2,
            ..Default::default()
        };
        let mut all = [D3D12_ROOT_PARAMETER1::default(); 4];
        all[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        all[0].Anonymous.DescriptorTable = D3D12_ROOT_DESCRIPTOR_TABLE1 {
            NumDescriptorRanges: 1,
            pDescriptorRanges: &range,
        };
        all[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        all[1].Anonymous.Constants = D3D12_ROOT_CONSTANTS {
            ShaderRegister: 1,
            RegisterSpace: 0,
            Num32BitValues: 4,
        };
        all[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
        all[3].ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV;
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: 4,
                    pParameters: all.as_ptr(),
                    ..Default::default()
                },
            },
        };
        let mut blob = None;
        // SAFETY: a description of parameters that live through the call.
        unsafe { D3D12SerializeVersionedRootSignature(&desc, &mut blob, None) }.unwrap();
        let blob = blob.unwrap();
        // SAFETY: the blob's bytes, while it lives.
        let bytes = unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
        };
        assert_eq!(
            params(bytes),
            Some(vec![
                Param::Table,
                Param::Constants(4),
                Param::View(slot::CBV),
                Param::View(slot::UAV)
            ])
        );
        assert_eq!(params(&bytes[..bytes.len() / 2]), None);
        assert_eq!(params(&[1, 2, 3]), None);
    }

    #[test]
    fn captures_are_found() {
        let dir = Temp::new("find");
        assert!(find(&dir.0).is_err());
        for n in [1, 2, 10, 11] {
            std::fs::create_dir(dir.0.join(format!("capture-{n}"))).unwrap();
        }
        for n in [1, 2, 10] {
            std::fs::write(dir.0.join(format!("capture-{n}")).join(wire::FRAME), "").unwrap();
        }
        // The last complete one; itself when named.
        assert_eq!(find(&dir.0).unwrap(), dir.0.join("capture-10"));
        assert_eq!(
            find(&dir.0.join("capture-2")).unwrap(),
            dir.0.join("capture-2")
        );
    }

    #[test]
    fn reports() {
        assert_eq!(median(&[]), 0.0);
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        let r = Report {
            frame_ms: vec![10.0, 12.0, 11.0],
            busy_ms: vec![9.0; 3],
            delta_ms: vec![0.5; 3],
            submits: vec![(2, 9.0)],
            picture: Some((40.0, false)),
            ..Default::default()
        };
        let t = r.text("a frame");
        assert!(t.contains("a frame: 11.00 ms"), "{t}");
        assert!(t.contains("between submissions 1.50 ms"), "{t}");
        assert!(t.contains("PSNR 40.0 dB"), "{t}");
    }

    #[test]
    fn a_listing_of_a_synthetic_capture() {
        let dir = Temp::new("listing");
        let frame = wire::tests::a_frame();
        frame.write(&dir.0.join(wire::FRAME)).unwrap();
        let sizes = wire::tests::SIZES;
        for (name, size) in [
            (wire::CONTENTS, sizes.contents),
            (wire::DELTAS, sizes.deltas),
            (wire::SHADERS, sizes.shaders),
            (wire::PRESENT, sizes.present),
        ] {
            std::fs::write(dir.0.join(name), vec![0; size as usize]).unwrap();
        }
        let mut lines = Vec::new();
        listing(&dir.0, (0, u32::MAX), &mut |l| lines.push(l.to_owned())).unwrap();
        assert!(
            lines.iter().any(|l| l == "list 0 of submission 0"),
            "{lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.starts_with(char::is_numeric))
                .count(),
            wire::tests::every_command().len()
        );
        // A truncated side file: refused before anything is made.
        std::fs::write(dir.0.join(wire::PRESENT), vec![0; 10]).unwrap();
        assert!(listing(&dir.0, (0, 0), &mut |_| {}).is_err());
    }
}
