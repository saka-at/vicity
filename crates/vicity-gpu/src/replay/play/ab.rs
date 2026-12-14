//! Shader A/B on one captured frame (`vicity-replay --base`, `--swap`, `--compare`): the
//! capture's shader code named by the program translations it is ([`Programs`]), pipelines
//! made again with other code for some programs ([`Player::swap`]), every resource the frame
//! writes compared byte for byte between runs from the same restored start
//! ([`Player::compare`]), and the two sets of pipelines timed in turn, A B B A
//! ([`Player::abba`]).
//!
//! The capture keeps shader code by the BLAKE3 of its bytes, not by the layer's 16-hex
//! program hash, so a program is found by its translation: a folder of the translations the
//! captured run used (`VICITY_SHADER_SAVE` saves them as `<hash>.<stage>.dxil`, and
//! `vicity-shader`'s `translate_dir` example makes them offline, quad mask variants as
//! `<hash>.pixel.quad.dxil`) names each code whose bytes are one of its files. A swap folder
//! holds the same names, translated otherwise; a code is swapped only where the base names it,
//! the swap folder has its name and the bytes differ, and only if the new container's
//! interface parts (signatures, pipeline state validation) are the old one's and it brings no
//! root signature. The pipeline keeps everything else: its root signature and state are the
//! capture's.

use std::collections::BTreeSet;

use super::*;

/// What the copies of a run's results are read in, at the most.
const PIECE: u64 = 64 << 20;
/// Resources listed in a comparison, at the most.
const LISTED: usize = 60;

/// Names for the capture's shader code: the `<name>.dxil` files of folders, by the BLAKE3
/// of their bytes (as the capture keeps its code, `wire::Code::hash`).
#[derive(Default)]
pub struct Programs {
    /// Every name a code has, the first first.
    by_hash: HashMap<[u8; 32], Vec<String>>,
    /// Files read.
    pub files: usize,
}

impl Programs {
    /// The `.dxil` files of `folders`; a code named in an earlier folder keeps that name.
    pub fn read(folders: &[PathBuf]) -> Result<Programs> {
        let mut programs = Programs::default();
        for folder in folders {
            let entries =
                std::fs::read_dir(folder).with_context(|| format!("{}", folder.display()))?;
            let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            paths.sort();
            for path in paths {
                let Some(stem) = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".dxil"))
                else {
                    continue;
                };
                let bytes = std::fs::read(&path).with_context(|| format!("{}", path.display()))?;
                programs.add(stem, &bytes);
            }
        }
        Ok(programs)
    }

    fn add(&mut self, name: &str, code: &[u8]) {
        let names = self
            .by_hash
            .entry(*blake3::hash(code).as_bytes())
            .or_default();
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
        self.files += 1;
    }

    fn name(&self, hash: &[u8; 32]) -> Option<&str> {
        self.names(hash).first().map(String::as_str)
    }

    /// Every name of a code (two programs translated to the same bytes have two).
    fn names(&self, hash: &[u8; 32]) -> &[String] {
        self.by_hash.get(hash).map_or(&[], Vec::as_slice)
    }
}

/// The pipelines a frame's lists bind.
fn bound_in(frame: &Frame) -> Result<HashSet<u32>> {
    let mut bound = HashSet::new();
    for &l in frame.submits.iter().flat_map(|s| &s.lists) {
        let Some(list) = frame.lists.get(l as usize) else {
            continue;
        };
        for c in Cmd::all(&list.commands.0)? {
            if let Cmd::Pipeline { pso } = c {
                bound.insert(pso);
            }
        }
    }
    Ok(bound)
}

/// The programs whose code the frame's pipelines run, named by `programs` (sorted, each
/// once; every name of a code two programs share), and how many of the codes they run have
/// no name there.
pub fn used_programs(frame: &Frame, programs: &Programs) -> Result<(Vec<String>, usize)> {
    let bound = bound_in(frame)?;
    let mut codes = BTreeSet::new();
    for p in frame.pipelines.iter().filter(|p| bound.contains(&p.id)) {
        for part in &p.parts {
            if let wire::Part::Code { blob, .. } = part {
                codes.insert(*blob);
            }
        }
    }
    let mut named = BTreeSet::new();
    let mut unnamed = 0;
    for blob in codes {
        let names = frame
            .codes
            .get(blob as usize)
            .map_or(&[][..], |c| programs.names(&c.hash));
        if names.is_empty() {
            unnamed += 1;
        }
        named.extend(names.iter().cloned());
    }
    Ok((named.into_iter().collect(), unnamed))
}

/// The parts of a DXIL container, by kind; `None` if it is not one.
fn container_parts(c: &[u8]) -> Option<BTreeMap<[u8; 4], &[u8]>> {
    let word = |at: usize| -> Option<usize> {
        Some(u32::from_le_bytes(c.get(at..at.checked_add(4)?)?.try_into().ok()?) as usize)
    };
    if c.get(..4)? != b"DXBC" {
        return None;
    }
    let count = word(28)?;
    if count > 64 {
        return None;
    }
    let mut parts = BTreeMap::new();
    for i in 0..count {
        let at = word(32 + 4 * i)?;
        let kind: [u8; 4] = c.get(at..at.checked_add(4)?)?.try_into().ok()?;
        let len = word(at.checked_add(4)?)?;
        let from = at.checked_add(8)?;
        parts.insert(kind, c.get(from..from.checked_add(len)?)?);
    }
    Some(parts)
}

/// The parts of a container that are its interface to the pipeline: its input, output and
/// patch signatures and its pipeline state validation (the resources it binds by register,
/// its thread group, its wave sizes).
const INTERFACE: [&[u8; 4]; 4] = [b"ISG1", b"OSG1", b"PSG1", b"PSV0"];

/// Whether `new` may stand in for `old` in the capture's pipelines: the same interface parts,
/// no root signature of its own. What differs otherwise and is worth saying, if so.
fn same_interface(old: &[u8], new: &[u8]) -> std::result::Result<Vec<String>, String> {
    let Some(a) = container_parts(old) else {
        return Err("the capture's code is not a DXIL container".into());
    };
    let Some(b) = container_parts(new) else {
        return Err("not a DXIL container".into());
    };
    if b.contains_key(b"RTS0") && a.get(b"RTS0") != b.get(b"RTS0") {
        return Err("it carries a root signature (RTS0) the capture's code does not".into());
    }
    for kind in INTERFACE {
        if a.get(kind) != b.get(kind) {
            return Err(format!(
                "its {} part is not the capture's code's: another interface",
                String::from_utf8_lossy(kind)
            ));
        }
    }
    let mut notes = Vec::new();
    if a.get(b"SFI0") != b.get(b"SFI0") {
        notes.push("its feature flags (SFI0) differ".to_owned());
    }
    Ok(notes)
}

/// How many bytes of `a` and `b` (of one length) differ, and the first that does.
fn differ(a: &[u8], b: &[u8]) -> (u64, Option<u64>) {
    const STEP: usize = 4096;
    let (mut n, mut first) = ((a.len() as u64).abs_diff(b.len() as u64), None);
    for (i, (x, y)) in a.chunks(STEP).zip(b.chunks(STEP)).enumerate() {
        if x == y {
            continue;
        }
        for (j, (p, q)) in x.iter().zip(y).enumerate() {
            if p != q {
                n += 1;
                first.get_or_insert((i * STEP + j) as u64);
            }
        }
    }
    if first.is_none() && n > 0 {
        first = Some(a.len().min(b.len()) as u64);
    }
    (n, first)
}

/// Median, least and most.
fn spread(v: &[f64]) -> (f64, f64, f64) {
    let least = v.iter().copied().fold(f64::INFINITY, f64::min);
    let most = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if v.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    (middle(v), least, most)
}

/// The median; of an even count, the mean of the two in the middle.
fn middle(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    match v.len() {
        0 => 0.0,
        n if n % 2 == 1 => v[n / 2],
        n => (v[n / 2 - 1] + v[n / 2]) / 2.0,
    }
}

/// Thousands apart, for counts of bytes.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// What [`Player::swap`] did.
#[derive(Default)]
pub struct SwapReport {
    /// Programs swapped, with the pipelines made with their new code.
    pub swapped: Vec<(String, usize)>,
    /// Programs whose code in the folder is the capture's: nothing to swap.
    pub same: Vec<String>,
    /// Programs not swapped, and why.
    pub refused: Vec<(String, String)>,
    /// Pipelines that could not be made with the new code (they run the old one), and why.
    pub failed: Vec<(String, String)>,
    /// Programs whose new code differs otherwise than in its interface, and how.
    pub notes: Vec<(String, String)>,
    /// Programs the base names whose name the folder has no file of.
    pub without_file: Vec<String>,
    /// Codes the frame's pipelines run that the base does not name.
    pub unnamed: usize,
    /// Pipelines made with new code.
    pub pipelines: usize,
    /// Of the pipelines the frame binds.
    pub bound: usize,
}

impl SwapReport {
    pub fn text(&self, folder: &Path) -> String {
        let mut t = String::new();
        let _ = writeln!(
            t,
            "swap {}: {} programs swapped in {} of the {} pipelines the frame binds; {} the same \
             code; {} refused; {} pipelines not made with the new code",
            folder.display(),
            self.swapped.len(),
            self.pipelines,
            self.bound,
            self.same.len(),
            self.refused.len(),
            self.failed.len()
        );
        let _ = writeln!(
            t,
            "  codes the frame runs that the base does not name (not swapped): {}; named with no \
             file in the swap folder: {}",
            self.unnamed,
            self.without_file.len()
        );
        for (name, why) in &self.refused {
            let _ = writeln!(t, "  refused {name}: {why}");
        }
        for (name, why) in &self.failed {
            let _ = writeln!(t, "  pipeline not made with the new code, {name}: {why}");
        }
        for (name, what) in &self.notes {
            let _ = writeln!(t, "  note {name}: {what}");
        }
        let _ = writeln!(t, "  swapped (pipelines):");
        for chunk in self.swapped.chunks(4) {
            let line: Vec<String> = chunk.iter().map(|(n, p)| format!("{n} ({p})")).collect();
            let _ = writeln!(t, "    {}", line.join(", "));
        }
        t
    }
}

/// A piece of what a run leaves in a resource it writes: of a buffer, `len` bytes from
/// `first`; of a texture, subresource `sub` with its rows packed (`len` bytes, without the
/// copy's row padding).
#[derive(Clone)]
struct Piece {
    id: u32,
    sub: u32,
    first: u64,
    len: u64,
    /// The bytes it takes in the read-back buffer.
    size: u64,
    /// A texture's: its copy's footprint, rows, and bytes a row.
    rows: Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64)>,
}

/// What one run left in the pieces: their hashes, and (in the run others are compared with)
/// their bytes, as many as fit the budget.
struct Kept {
    hashes: Vec<[u8; 32]>,
    bytes: Vec<Option<Vec<u8>>>,
    /// Read (not refused).
    read: Vec<bool>,
}

/// Differences of one run from the reference, by resource.
#[derive(Default)]
struct Diff {
    /// Bytes compared, bytes that differ, the first that does (subresource, offset), pieces
    /// that differ whose bytes were not kept.
    by: BTreeMap<u32, (u64, u64, Option<(u32, u64)>, u32)>,
    /// Resources whose copies out the runtime refused: not read.
    refused: BTreeSet<u32>,
}

impl Diff {
    fn differing(&self) -> impl Iterator<Item = (&u32, &(u64, u64, Option<(u32, u64)>, u32))> {
        self.by.iter().filter(|(_, d)| d.1 > 0 || d.3 > 0)
    }
    fn bytes(&self) -> u64 {
        self.by.values().map(|d| d.1).sum()
    }
}

/// One run's times: by program set, ms and commands; the frame's ms.
struct Timed {
    by: HashMap<String, (f64, u32)>,
    frame_ms: f64,
}

impl Player {
    /// Names the capture's code by `programs`; how many codes got a name.
    pub fn name_programs(&mut self, programs: &Programs) -> usize {
        let mut n = 0;
        for (i, c) in self.frame.codes.iter().enumerate() {
            if let Some(name) = programs.name(&c.hash) {
                self.names
                    .entry(i as u32)
                    .or_insert_with(|| name.to_owned());
                n += 1;
            }
        }
        n
    }

    /// What the load noted.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// The bytes of a code of the capture.
    fn recorded(file: &File, frame: &Frame, blob: u32) -> Option<Vec<u8>> {
        let c = frame.codes.get(blob as usize)?;
        let mut bytes = vec![0; c.len as usize];
        read_at(file, &mut bytes, c.at).ok()?;
        Some(bytes)
    }

    /// Makes again, with the code of `folder` for the programs `base` names, the pipelines
    /// the frame binds that run one of them (see the module's comment). They run in place of
    /// the capture's in the swapped frame ([`Player::compare`], [`Player::abba`]).
    pub fn swap(&mut self, base: &Programs, folder: &Path) -> Result<SwapReport> {
        let bound = self.bound();
        let mut report = SwapReport {
            bound: bound.len(),
            ..Default::default()
        };
        let file = File::open(self.folder.join(wire::SHADERS))?;
        let used: BTreeSet<u32> = self
            .frame
            .pipelines
            .iter()
            .filter(|p| bound.contains(&p.id) && self.pipelines.contains_key(&p.id))
            .flat_map(|p| p.parts.iter())
            .filter_map(|part| match part {
                wire::Part::Code { blob, .. } => Some(*blob),
                _ => None,
            })
            .collect();
        let mut code: HashMap<u32, Vec<u8>> = HashMap::new();
        let mut names: HashMap<u32, String> = HashMap::new();
        let mut without = BTreeSet::new();
        for blob in used {
            let Some(c) = self.frame.codes.get(blob as usize) else {
                continue;
            };
            let Some(name) = base.name(&c.hash) else {
                report.unnamed += 1;
                continue;
            };
            let Ok(new) = std::fs::read(folder.join(format!("{name}.dxil"))) else {
                without.insert(name.to_owned());
                continue;
            };
            // A code that is two programs' (the same bytes in the base) is swapped only if
            // the folder's code of each is the same too: which of them a pipeline ran is not
            // known.
            let others = &base.names(&c.hash)[1..];
            if others.iter().any(|n| {
                std::fs::read(folder.join(format!("{n}.dxil")))
                    .ok()
                    .as_ref()
                    != Some(&new)
            }) {
                report.refused.push((
                    name.to_owned(),
                    format!(
                        "its code is also {}'s in the base, and the swap folder's code of that differs or \
                         is missing",
                        others.join(", ")
                    ),
                ));
                continue;
            }
            let Some(old) = Self::recorded(&file, &self.frame, blob) else {
                report
                    .refused
                    .push((name.to_owned(), "its code is not in the capture".into()));
                continue;
            };
            if new == old {
                report.same.push(name.to_owned());
                continue;
            }
            match same_interface(&old, &new) {
                Ok(notes) => {
                    for n in notes {
                        report.notes.push((name.to_owned(), n));
                    }
                    code.insert(blob, new);
                    names.insert(blob, name.to_owned());
                }
                Err(why) => report.refused.push((name.to_owned(), why)),
            }
        }
        report.without_file = without.into_iter().collect();
        let todo: Vec<&wire::Pipeline> = self
            .frame
            .pipelines
            .iter()
            .filter(|p| bound.contains(&p.id) && self.pipelines.contains_key(&p.id))
            .filter(|p| {
                p.parts.iter().any(
                    |part| matches!(part, wire::Part::Code { blob, .. } if code.contains_key(blob)),
                )
            })
            .collect();
        let device: ID3D12Device2 = self.device.cast()?;
        let next = AtomicUsize::new(0);
        type Made = std::result::Result<ID3D12PipelineState, String>;
        let made: std::sync::Mutex<Vec<(u32, Made)>> = std::sync::Mutex::default();
        let threads = std::thread::available_parallelism()
            .map_or(4, |n| n.get() / 2)
            .max(1);
        let (frame, roots, code) = (&self.frame, &self.roots, &code);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    while let Some(p) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let bytes = |i: u32| {
                            code.get(&i)
                                .cloned()
                                .or_else(|| Self::recorded(&file, frame, i))
                        };
                        let root = |id: u32| roots.get(&id).cloned();
                        let m = super::super::pso::make(&device, &p.parts, root, bytes);
                        made.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((p.id, m));
                    }
                });
            }
        });
        let mut per: BTreeMap<String, usize> = BTreeMap::new();
        for (id, m) in made.into_inner().unwrap_or_else(|e| e.into_inner()) {
            match m {
                Ok(pso) => {
                    self.swapped.insert(id, pso);
                    if let Some(p) = self.frame.pipelines.iter().find(|p| p.id == id) {
                        for part in &p.parts {
                            if let wire::Part::Code { blob, .. } = part
                                && let Some(name) = names.get(blob)
                            {
                                *per.entry(name.clone()).or_default() += 1;
                            }
                        }
                    }
                }
                Err(e) => report.failed.push((self.pipeline_name(id), e)),
            }
        }
        report.failed.sort();
        report.swapped = per.into_iter().collect();
        report.pipelines = self.swapped.len();
        Ok(report)
    }

    /// Puts the swapped pipelines in place of the capture's, or back.
    fn flip(&mut self) {
        for (id, p) in self.swapped.iter_mut() {
            if let Some(q) = self.pipelines.get_mut(id) {
                std::mem::swap(p, q);
            }
        }
    }

    /// `f` with the swapped pipelines in place of the capture's.
    fn with_swapped<T>(&mut self, f: impl FnOnce(&Self) -> T) -> T {
        self.flip();
        let out = f(self);
        self.flip();
        out
    }

    /// One run of the frame from the restored start; its timestamps.
    fn run_from_start(&mut self, s: &Sends) -> Result<Vec<u64>> {
        self.restore(true).context("restoring the recorded frame")?;
        self.fresh = false;
        self.send(s).context("executing recorded command lists")
    }

    /// The resources the frame writes (those restored before each run, those it writes
    /// whole each frame, and the picture), in pieces to read; and, by reason, those or parts
    /// of them that cannot be compared.
    fn result_pieces(&self) -> (Vec<Piece>, BTreeMap<&'static str, BTreeSet<u32>>) {
        let mut ids: BTreeSet<u32> = self.written.iter().copied().collect();
        ids.extend(self.masters.iter().map(|(id, _)| *id));
        if let Some(p) = self.frame.presents.last() {
            ids.insert(p.res);
        }
        let mut pieces = Vec::new();
        let mut skipped: BTreeMap<&'static str, BTreeSet<u32>> = BTreeMap::new();
        for id in ids {
            let Some(o) = self.objects.get(&id) else {
                continue;
            };
            let r = &self.frame.resources[o.index];
            let back = |props: &wire::HeapProps| gpu::seen(props) == Seen::ReadBack;
            let read_back = match &r.place {
                Place::Committed { props, .. } => back(props),
                Place::Placed { heap, .. } => self
                    .frame
                    .heaps
                    .iter()
                    .any(|h| h.id == *heap && back(&h.props)),
                Place::BackBuffer {} => false,
            };
            if read_back {
                skipped
                    .entry("in memory the CPU reads back (the card copies nothing from it)")
                    .or_default()
                    .insert(id);
                continue;
            }
            if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
                let mut first = 0;
                while first < r.desc.width {
                    let len = PIECE.min(r.desc.width - first);
                    pieces.push(Piece {
                        id,
                        sub: 0,
                        first,
                        len,
                        size: len,
                        rows: None,
                    });
                    first += len;
                }
                continue;
            }
            if r.desc.samples[0] > 1 {
                skipped
                    .entry("multisampled (D3D12 copies none to a buffer)")
                    .or_default()
                    .insert(id);
                continue;
            }
            // As a run leaves it: the pieces are read after runs.
            let state = self
                .end
                .get(&id)
                .or(self.start.get(&id))
                .cloned()
                .unwrap_or(vec![COMMON]);
            let desc = gpu::to_desc(&r.desc);
            for sub in 0..o.subs {
                let s = state[(sub as usize).min(state.len() - 1)];
                if o.layouts && s == states::layout::UNDEFINED {
                    skipped
                        .entry("subresources a run leaves in the undefined layout")
                        .or_default()
                        .insert(id);
                    continue;
                }
                let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                let (mut rows, mut row, mut total) = (0u32, 0u64, 0u64);
                // SAFETY: outputs for one subresource.
                unsafe {
                    self.device.GetCopyableFootprints(
                        &desc,
                        sub,
                        1,
                        0,
                        Some(&mut f),
                        Some(&mut rows),
                        Some(&mut row),
                        Some(&mut total),
                    )
                };
                if total == u64::MAX || total > STAGING {
                    skipped
                        .entry("subresources of over 256 MB or without a copyable layout")
                        .or_default()
                        .insert(id);
                    continue;
                }
                let len = row * u64::from(rows) * u64::from(f.Footprint.Depth.max(1));
                pieces.push(Piece {
                    id,
                    sub,
                    first: 0,
                    len,
                    size: total,
                    rows: Some((f, rows, row)),
                });
            }
        }
        (pieces, skipped)
    }

    /// Copies `batch` (pieces and their places) of what a run left into `back`.
    fn copy_out(
        &mut self,
        back: &ID3D12Resource,
        pieces: &[Piece],
        batch: &[(usize, u64)],
    ) -> Result<()> {
        let now = if self.fresh { &self.start } else { &self.end };
        let (mut before, mut after) = (gpu::Moves::default(), gpu::Moves::default());
        let mut seen = HashSet::new();
        for &(i, _) in batch {
            let p = &pieces[i];
            if p.rows.is_none() || !seen.insert(p.id) {
                continue;
            }
            let o = &self.objects[&p.id];
            let from = now.get(&p.id).cloned().unwrap_or(vec![COMMON]);
            let to: Vec<u32> = from
                .iter()
                .map(|&s| {
                    // A texture in the common state is moved too: a depth texture is not
                    // promoted from it.
                    let stays =
                        copyable(o.layouts, s) || (o.layouts && s == states::layout::UNDEFINED);
                    if stays {
                        s
                    } else {
                        states::copy_source(o.layouts)
                    }
                })
                .collect();
            before.add(&o.res, o.layouts, &from, &to);
            after.add(&o.res, o.layouts, &to, &from);
        }
        let objects = &self.objects;
        self.worker.run(|list| {
            // SAFETY: an open list; live resources; pieces inside the read-back buffer.
            unsafe {
                before.record(list);
                for &(i, at) in batch {
                    let p = &pieces[i];
                    let res = &objects[&p.id].res;
                    match p.rows {
                        None => list.CopyBufferRegion(back, at, res, p.first, p.len),
                        Some((mut f, _, _)) => {
                            f.Offset = at;
                            list.CopyTextureRegion(
                                &gpu::placed_location(back, f),
                                0,
                                0,
                                0,
                                &gpu::sub_location(res, p.sub),
                                None,
                            );
                        }
                    }
                }
                after.record(list);
            }
        })?;
        Ok(())
    }

    /// Reads what a run left in `pieces`, giving each piece's bytes to `each` in order; the
    /// resources whose copies the runtime refuses (an argument it does not take) are not
    /// read, and are returned.
    fn read_pieces(
        &mut self,
        pieces: &[Piece],
        each: &mut dyn FnMut(usize, &[u8]),
    ) -> Result<BTreeSet<u32>> {
        let (back, data) = gpu::buffer(
            &self.device,
            D3D12_HEAP_TYPE_READBACK,
            STAGING,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        // Into batches, one read-back buffer's worth each.
        let mut batches: Vec<Vec<(usize, u64)>> = vec![Vec::new()];
        let mut at = 0u64;
        for (i, p) in pieces.iter().enumerate() {
            at = at.next_multiple_of(512);
            if at + p.size > STAGING {
                batches.push(Vec::new());
                at = 0;
            }
            if let Some(b) = batches.last_mut() {
                b.push((i, at));
            }
            at += p.size;
        }
        let mut refused = BTreeSet::new();
        for batch in batches.iter().filter(|b| !b.is_empty()) {
            let mut no = BTreeSet::new();
            if let Err(error) = self.copy_out(&back, pieces, batch) {
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    return Err(error);
                }
                // Each resource alone.
                let mut ids: Vec<u32> = batch.iter().map(|&(i, _)| pieces[i].id).collect();
                ids.dedup();
                for id in ids {
                    let part: Vec<(usize, u64)> = batch
                        .iter()
                        .copied()
                        .filter(|&(i, _)| pieces[i].id == id)
                        .collect();
                    if let Err(e) = self.copy_out(&back, pieces, &part) {
                        // SAFETY: a plain query.
                        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                            return Err(e);
                        }
                        tracing::warn!("copying resource {id} out is refused: {e}");
                        no.insert(id);
                    }
                }
            }
            let mut packed = Vec::new();
            for &(i, at) in batch {
                let p = &pieces[i];
                if no.contains(&p.id) {
                    continue;
                }
                // SAFETY: inside the buffer's mapping; the copy into it has run.
                let bytes =
                    unsafe { std::slice::from_raw_parts(data.add(at as usize), p.size as usize) };
                match p.rows {
                    None => each(i, &bytes[..p.len as usize]),
                    Some((f, rows, row)) => {
                        packed.clear();
                        let pitch = u64::from(f.Footprint.RowPitch);
                        for z in 0..u64::from(f.Footprint.Depth.max(1)) {
                            for y in 0..u64::from(rows) {
                                let from = ((z * u64::from(rows) + y) * pitch) as usize;
                                packed.extend_from_slice(&bytes[from..from + row as usize]);
                            }
                        }
                        each(i, &packed);
                    }
                }
            }
            refused.extend(no);
        }
        Ok(refused)
    }

    /// Reads what a run left; with `reference`, the differences from it. Keeps the bytes of
    /// up to `budget` bytes of pieces when `keep`.
    fn results(
        &mut self,
        pieces: &[Piece],
        reference: Option<&Kept>,
        keep: bool,
        budget: u64,
    ) -> Result<(Kept, Diff)> {
        let mut kept = Kept {
            hashes: vec![[0; 32]; pieces.len()],
            bytes: vec![None; pieces.len()],
            read: vec![false; pieces.len()],
        };
        let mut diff = Diff::default();
        let mut held = 0u64;
        let refused = self.read_pieces(pieces, &mut |i, bytes| {
            let p = &pieces[i];
            let hash = *blake3::hash(bytes).as_bytes();
            kept.hashes[i] = hash;
            kept.read[i] = true;
            if keep && held + bytes.len() as u64 <= budget {
                held += bytes.len() as u64;
                kept.bytes[i] = Some(bytes.to_vec());
            }
            let d = diff.by.entry(p.id).or_default();
            d.0 += bytes.len() as u64;
            let Some(r) = reference else { return };
            if !r.read[i] || r.hashes[i] == hash {
                return;
            }
            match &r.bytes[i] {
                Some(was) => {
                    let (n, first) = differ(was, bytes);
                    d.1 += n;
                    if let Some(at) = first
                        && d.2.is_none()
                    {
                        d.2 = Some((p.sub, p.first + at));
                    }
                }
                None => d.3 += 1,
            }
        })?;
        diff.refused = refused;
        Ok((kept, diff))
    }

    /// A resource for a listing: its id, what it is, and its name.
    pub(super) fn describe(&self, id: u32) -> String {
        let Some(o) = self.objects.get(&id) else {
            return format!("#{id}");
        };
        let r = &self.frame.resources[o.index];
        let d = &r.desc;
        let what = if d.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
            format!("buffer of {} bytes", grouped(d.width))
        } else {
            format!(
                "texture {}x{}x{} mips {} format {}",
                d.width, d.height, d.depth, d.mips, d.format
            )
        };
        let name = if r.name.is_empty() { "" } else { &r.name };
        format!("#{id} {what} {name}").trim_end().to_owned()
    }

    /// The lines of a comparison.
    fn diff_text(
        &self,
        t: &mut String,
        title: &str,
        diff: &Diff,
        unstable: &BTreeSet<u32>,
        compared: u64,
    ) {
        let differing: Vec<_> = diff.differing().collect();
        let stable_bytes: u64 = differing
            .iter()
            .filter(|(id, _)| !unstable.contains(*id))
            .map(|(_, d)| d.1)
            .sum();
        let stable_count = differing
            .iter()
            .filter(|(id, _)| !unstable.contains(*id))
            .count();
        let _ = writeln!(
            t,
            "{title}: {} bytes differ in {} of {} resources ({} bytes compared); without the \
             resources that differ between unswapped runs: {} bytes in {} resources",
            grouped(diff.bytes()),
            differing.len(),
            diff.by.len(),
            grouped(compared),
            grouped(stable_bytes),
            stable_count
        );
        let mut sorted = differing;
        sorted.sort_by(|a, b| b.1.1.cmp(&a.1.1).then(a.0.cmp(b.0)));
        for (id, (of, n, first, unknown)) in sorted.iter().take(LISTED) {
            let at = match first {
                Some((sub, at)) => format!(", first at subresource {sub} byte {at}"),
                None => String::new(),
            };
            let unknown = if *unknown > 0 {
                format!(", {unknown} pieces differ whose bytes were not kept")
            } else {
                String::new()
            };
            let mark = if unstable.contains(*id) {
                " [differs between unswapped runs too]"
            } else {
                ""
            };
            let _ = writeln!(
                t,
                "    {} of {} bytes{at}{unknown}: {}{mark}",
                grouped(*n),
                grouped(*of),
                self.describe(**id)
            );
        }
        if sorted.len() > LISTED {
            let _ = writeln!(t, "    ... and {} resources more", sorted.len() - LISTED);
        }
        if !diff.refused.is_empty() {
            let list: Vec<String> = diff
                .refused
                .iter()
                .take(12)
                .map(|id| format!("#{id}"))
                .collect();
            let _ = writeln!(
                t,
                "    not read in this run, their copy out refused: {} resources ({})",
                diff.refused.len(),
                list.join(" ")
            );
        }
    }

    /// Runs the frame from the same restored start, unswapped twice, swapped twice (with
    /// [`Player::swap`]) and unswapped once more, and compares every resource the frame
    /// writes after each run with the first run, byte for byte. The bytes of the first run
    /// are kept up to `budget` bytes (beyond it, a piece that differs is counted by hash).
    pub fn compare(&mut self, o: &Options, budget: u64) -> Result<String> {
        if self.masters.is_empty() {
            bail!("--compare needs the copies the frame is restored from (not --no-restore)");
        }
        let plain = Options {
            detailed: false,
            ..o.clone()
        };
        let submits = self.submits();
        let a = self.build(&submits, &plain)?;
        let b = if self.swapped.is_empty() {
            None
        } else {
            Some(self.with_swapped(|p| p.build(&submits, &plain))?)
        };
        let (mut pieces, mut skipped) = self.result_pieces();
        let began = Instant::now();
        // The reference starts from a restore like every run after it (the first run after
        // loading starts from the loaded contents, which also hold what is not restored).
        self.run_from_start(&a)?;
        self.run_from_start(&a)?;
        let (mut first, probe) = self.results(&pieces, None, true, budget)?;
        if !probe.refused.is_empty() {
            // Without them, from the start again.
            pieces.retain(|p| !probe.refused.contains(&p.id));
            skipped
                .entry("whose copy out the runtime refuses")
                .or_default()
                .extend(&probe.refused);
            first.bytes = Vec::new();
            self.run_from_start(&a)?;
            (first, _) = self.results(&pieces, None, true, budget)?;
        }
        let compared: u64 = pieces.iter().map(|p| p.len).sum();
        let kept: u64 = first.bytes.iter().flatten().map(|b| b.len() as u64).sum();
        let mut t = String::new();
        let _ = writeln!(
            t,
            "exact compare: {} resources the frame writes, {} pieces, {} bytes compared per \
             run; the first unswapped run's bytes kept: {} bytes",
            pieces.iter().map(|p| p.id).collect::<BTreeSet<_>>().len(),
            pieces.len(),
            grouped(compared),
            grouped(kept)
        );
        for (why, ids) in &skipped {
            let list: Vec<String> = ids.iter().take(12).map(|id| format!("#{id}")).collect();
            let _ = writeln!(
                t,
                "  not compared, {why}: {} resources ({}{})",
                ids.len(),
                list.join(" "),
                if ids.len() > 12 { " ..." } else { "" }
            );
        }
        self.run_from_start(&a)?;
        let (_, aa) = self.results(&pieces, Some(&first), false, 0)?;
        let mut swapped = None;
        if let Some(b) = &b {
            self.run_from_start(b)?;
            let (b1, ab) = self.results(&pieces, Some(&first), false, 0)?;
            self.run_from_start(b)?;
            let (b2, ab2) = self.results(&pieces, Some(&first), false, 0)?;
            swapped = Some((ab, ab2, b1, b2));
        }
        self.run_from_start(&a)?;
        let (_, aa3) = self.results(&pieces, Some(&first), false, 0)?;
        let unstable: BTreeSet<u32> = aa
            .differing()
            .chain(aa3.differing())
            .map(|(id, _)| *id)
            .collect();
        let none = BTreeSet::new();
        self.diff_text(
            &mut t,
            "A/A, the second unswapped run against the first",
            &aa,
            &none,
            compared,
        );
        if let Some((ab, ab2, b1, b2)) = &swapped {
            self.diff_text(
                &mut t,
                "A/B, the first swapped run against the first unswapped",
                ab,
                &unstable,
                compared,
            );
            self.diff_text(
                &mut t,
                "A/B, the second swapped run against the first unswapped",
                ab2,
                &unstable,
                compared,
            );
            // The two swapped runs, piece by piece (by hash).
            let mut moved: BTreeSet<u32> = BTreeSet::new();
            for (i, p) in pieces.iter().enumerate() {
                if b1.read[i] && b2.read[i] && b1.hashes[i] != b2.hashes[i] {
                    moved.insert(p.id);
                }
            }
            let list: Vec<String> = moved.iter().take(20).map(|id| self.describe(*id)).collect();
            let _ = writeln!(
                t,
                "B/B, the two swapped runs against each other (by hash): {} resources differ{}{}",
                moved.len(),
                if moved.is_empty() { "" } else { ": " },
                list.join("; ")
            );
        }
        self.diff_text(
            &mut t,
            "A/A, the last unswapped run (after the swapped ones) against the first",
            &aa3,
            &none,
            compared,
        );
        let _ = writeln!(
            t,
            "  ({} runs and reads in {:.1} s)",
            if b.is_some() { 5 } else { 3 },
            began.elapsed().as_secs_f64()
        );
        Ok(t)
    }

    /// The pipelines' programs as one name: each code's program (or the first bytes of its
    /// BLAKE3), in the order of the pipeline's parts.
    fn program_key(&self, pso: u32) -> String {
        match self.frame.pipelines.iter().find(|p| p.id == pso) {
            Some(p) => self.hashes(p).join(" + "),
            None => format!("pipeline {pso}"),
        }
    }

    /// One run's times by program set ([`Player::program_key`]), from its timestamps; copies
    /// and barriers are left out.
    fn timed(&self, built: &Sends, stamps: &[u64], keys: &HashMap<u32, String>) -> Timed {
        let ms = |a: u64, b: u64| b.saturating_sub(a) as f64 * 1e3 / self.frequency;
        let mut by: HashMap<String, (f64, u32)> = HashMap::new();
        let lists: Vec<&Built> = built.steps.iter().flat_map(|(_, l)| l).collect();
        for l in &lists {
            let mut before = stamps[l.first as usize];
            for &(at, _, pso) in &l.stamps {
                let took = ms(before, stamps[at]);
                before = before.max(stamps[at]);
                if pso == NONE || pso & COPY_TO != 0 {
                    continue;
                }
                let key = keys
                    .get(&pso)
                    .cloned()
                    .unwrap_or_else(|| format!("pipeline {pso}"));
                let e = by.entry(key).or_default();
                *e = (e.0 + took, e.1 + 1);
            }
        }
        let frame_ms = match (lists.first(), lists.last()) {
            (Some(a), Some(b)) => ms(stamps[a.first as usize], stamps[b.last as usize]),
            _ => 0.0,
        };
        Timed { by, frame_ms }
    }

    /// Times the unswapped (A) and swapped (B) frame in turn, A B B A, `o.loops` runs of each
    /// (rounded up to an even number), after a run of each that is not counted: once with a
    /// timestamp after every command (time by program set) and once with timestamps only
    /// around lists (the frame's time without the stamps' cost). Each run starts from the
    /// restored start. With `tsv`, every run's time of every program set goes there.
    pub fn abba(&mut self, o: &Options, tsv: Option<&Path>) -> Result<String> {
        let submits = self.submits();
        let detailed = Options {
            detailed: true,
            ..o.clone()
        };
        let plain = Options {
            detailed: false,
            ..o.clone()
        };
        let ad = self.build(&submits, &detailed)?;
        let bd = self.with_swapped(|p| p.build(&submits, &detailed))?;
        let ap = self.build(&submits, &plain)?;
        let bp = self.with_swapped(|p| p.build(&submits, &plain))?;
        let keys: HashMap<u32, String> = self
            .pipelines
            .keys()
            .map(|&id| (id, self.program_key(id)))
            .collect();
        let swapped_keys: HashSet<&String> =
            self.swapped.keys().filter_map(|id| keys.get(id)).collect();
        // Sets some of whose pipelines run the old code still (made again with the new one
        // in vain).
        let partly: HashSet<&String> = keys
            .iter()
            .filter(|(id, k)| swapped_keys.contains(k) && !self.swapped.contains_key(id))
            .map(|(_, k)| k)
            .collect();
        let cycles = o.loops.div_ceil(2).max(1);
        let began = Instant::now();
        for s in [&ad, &bd, &ap, &bp] {
            self.run_from_start(s)?;
        }
        // Per run: B or not, its times.
        let mut detailed_runs: Vec<(bool, Timed)> = Vec::new();
        let mut plain_runs: Vec<(bool, f64)> = Vec::new();
        for _ in 0..cycles {
            for b in [false, true, true, false] {
                let s = if b { &bd } else { &ad };
                let stamps = self.run_from_start(s)?;
                detailed_runs.push((b, self.timed(s, &stamps, &keys)));
            }
        }
        for _ in 0..cycles {
            for b in [false, true, true, false] {
                let s = if b { &bp } else { &ap };
                let stamps = self.run_from_start(s)?;
                plain_runs.push((b, self.timed(s, &stamps, &keys).frame_ms));
            }
        }
        let mut t = String::new();
        let _ = writeln!(
            t,
            "timing: A = the capture's pipelines, B = with {} swapped pipelines; {} cycles of A B B \
             A ({} runs of each) after one uncounted run of each; every run from the restored \
             start ({:.1} s)",
            self.swapped.len(),
            cycles,
            2 * cycles,
            began.elapsed().as_secs_f64()
        );
        // Paired: per cycle, the mean of its B runs less the mean of its A runs.
        let paired = |values: &[(bool, f64)]| -> (Vec<f64>, Vec<f64>, Vec<f64>) {
            let a: Vec<f64> = values.iter().filter(|v| !v.0).map(|v| v.1).collect();
            let b: Vec<f64> = values.iter().filter(|v| v.0).map(|v| v.1).collect();
            let d: Vec<f64> = values
                .chunks(4)
                .map(|c| {
                    let (mut sa, mut na, mut sb, mut nb) = (0.0, 0, 0.0, 0);
                    for v in c {
                        if v.0 {
                            sb += v.1;
                            nb += 1;
                        } else {
                            sa += v.1;
                            na += 1;
                        }
                    }
                    sb / f64::from(nb.max(1)) - sa / f64::from(na.max(1))
                })
                .collect();
            (a, b, d)
        };
        let line = |t: &mut String, what: &str, values: &[(bool, f64)]| {
            let (a, b, d) = paired(values);
            let ((am, al, ah), (bm, bl, bh), (dm, dl, dh)) = (spread(&a), spread(&b), spread(&d));
            let pct = if am > 0.0 { 100.0 * dm / am } else { 0.0 };
            let _ = writeln!(
                t,
                "  {what}: A {am:.3} ms [{al:.3}..{ah:.3}], B {bm:.3} ms [{bl:.3}..{bh:.3}], B-A \
                 paired by cycle {dm:+.3} ms [{dl:+.3}..{dh:+.3}] ({pct:+.2}%)"
            );
        };
        let frames: Vec<(bool, f64)> = detailed_runs
            .iter()
            .map(|(b, r)| (*b, r.frame_ms))
            .collect();
        line(&mut t, "frame, timestamp after every command", &frames);
        line(&mut t, "frame, timestamps around lists only", &plain_runs);
        let mut all: BTreeSet<&String> = BTreeSet::new();
        for (_, r) in &detailed_runs {
            all.extend(r.by.keys());
        }
        let value = |r: &Timed, k: &String| r.by.get(k).map_or(0.0, |v| v.0);
        let sum_of = |filter: &dyn Fn(&String) -> bool| -> Vec<(bool, f64)> {
            detailed_runs
                .iter()
                .map(|(b, r)| {
                    (
                        *b,
                        r.by.iter()
                            .filter(|(k, _)| filter(k))
                            .map(|(_, v)| v.0)
                            .sum(),
                    )
                })
                .collect()
        };
        line(&mut t, "all pipelines' commands", &sum_of(&|_| true));
        line(
            &mut t,
            "the swapped programs' pipelines",
            &sum_of(&|k| swapped_keys.contains(k)),
        );
        line(
            &mut t,
            "the other pipelines",
            &sum_of(&|k| !swapped_keys.contains(k)),
        );
        let mut rows: Vec<(f64, &String)> = all
            .iter()
            .map(|k| {
                let a: Vec<f64> = detailed_runs
                    .iter()
                    .filter(|(b, _)| !b)
                    .map(|(_, r)| value(r, k))
                    .collect();
                (middle(&a), *k)
            })
            .collect();
        rows.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(y.1)));
        let _ = writeln!(
            t,
            "  by program set, the {} costliest in A (median ms [least..most]; commands; S = swapped in B, s = \
             some of its pipelines):",
            o.top.min(rows.len())
        );
        for (rank, (_, k)) in rows.iter().take(o.top).enumerate() {
            let values: Vec<(bool, f64)> = detailed_runs
                .iter()
                .map(|(b, r)| (*b, value(r, k)))
                .collect();
            let (a, b, d) = paired(&values);
            let ((am, al, ah), (bm, bl, bh), (dm, dl, dh)) = (spread(&a), spread(&b), spread(&d));
            let pct = if am > 0.0 { 100.0 * dm / am } else { 0.0 };
            let n = detailed_runs
                .iter()
                .find_map(|(_, r)| r.by.get(*k).map(|v| v.1))
                .unwrap_or(0);
            let mark = match (swapped_keys.contains(k), partly.contains(k)) {
                (true, false) => "S",
                (true, true) => "s",
                _ => " ",
            };
            let _ = writeln!(
                t,
                "    {:>3} {mark} A {am:7.3} [{al:.3}..{ah:.3}]  B {bm:7.3} [{bl:.3}..{bh:.3}]  B-A {dm:+.4} [{dl:+.4}..{dh:+.4}] ({pct:+.2}%)  {n:5}  {k}",
                rank + 1
            );
        }
        if let Some(path) = tsv {
            let mut out = String::from("run\tside\tprogram_set\tswapped\tms\tcommands\n");
            for (i, (b, r)) in detailed_runs.iter().enumerate() {
                let side = if *b { "B" } else { "A" };
                let _ = writeln!(out, "{i}\t{side}\tframe\t-\t{:.6}\t0", r.frame_ms);
                let mut keys: Vec<&String> = r.by.keys().collect();
                keys.sort();
                for k in keys {
                    let (ms, n) = r.by[k];
                    let s = if swapped_keys.contains(k) { "1" } else { "0" };
                    let _ = writeln!(out, "{i}\t{side}\t{k}\t{s}\t{ms:.6}\t{n}");
                }
            }
            for (i, (b, ms)) in plain_runs.iter().enumerate() {
                let side = if *b { "B" } else { "A" };
                let _ = writeln!(out, "plain{i}\t{side}\tframe\t-\t{ms:.6}\t0");
            }
            std::fs::write(path, out).with_context(|| format!("{}", path.display()))?;
            let _ = writeln!(t, "  every run's times: {}", path.display());
        }
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A container of `parts`, laid out as DXC lays one out (its digest left zero).
    fn container(parts: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let table = 32 + 4 * parts.len();
        let mut out = b"DXBC".to_vec();
        out.extend([0; 16]);
        out.extend(1u16.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        let total = table + parts.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
        out.extend((total as u32).to_le_bytes());
        out.extend((parts.len() as u32).to_le_bytes());
        let mut at = table;
        for (_, d) in parts {
            out.extend((at as u32).to_le_bytes());
            at += 8 + d.len();
        }
        for (kind, d) in parts {
            out.extend(*kind);
            out.extend((d.len() as u32).to_le_bytes());
            out.extend(*d);
        }
        out
    }

    #[test]
    fn a_container_is_read_by_parts() {
        let c = container(&[(b"ISG1", &[1, 2]), (b"DXIL", &[3, 4, 5])]);
        let parts = container_parts(&c).unwrap();
        assert_eq!(parts[b"ISG1"], &[1, 2]);
        assert_eq!(parts[b"DXIL"], &[3, 4, 5]);
        assert!(
            container_parts(&c[..c.len() - 1]).is_none(),
            "a part past the end"
        );
        assert!(container_parts(b"DXBC").is_none());
        assert!(container_parts(&[0; 40]).is_none());
    }

    #[test]
    fn only_code_with_the_same_interface_is_swapped() {
        let old = container(&[(b"ISG1", &[1]), (b"PSV0", &[2]), (b"DXIL", &[3])]);
        let new = container(&[(b"ISG1", &[1]), (b"PSV0", &[2]), (b"DXIL", &[9, 9])]);
        assert_eq!(same_interface(&old, &new), Ok(vec![]));
        let other = container(&[(b"ISG1", &[1]), (b"PSV0", &[7]), (b"DXIL", &[3])]);
        assert!(same_interface(&old, &other).unwrap_err().contains("PSV0"));
        let fewer = container(&[(b"PSV0", &[2]), (b"DXIL", &[3])]);
        assert!(same_interface(&old, &fewer).unwrap_err().contains("ISG1"));
        let rooted = container(&[
            (b"ISG1", &[1]),
            (b"PSV0", &[2]),
            (b"RTS0", &[0]),
            (b"DXIL", &[3]),
        ]);
        assert!(same_interface(&old, &rooted).unwrap_err().contains("RTS0"));
        let flags = container(&[
            (b"SFI0", &[1]),
            (b"ISG1", &[1]),
            (b"PSV0", &[2]),
            (b"DXIL", &[3]),
        ]);
        assert_eq!(same_interface(&old, &flags).unwrap().len(), 1);
        assert!(same_interface(&old, b"not a container").is_err());
    }

    #[test]
    fn differing_bytes_are_counted_with_the_first() {
        let a = vec![7u8; 10_000];
        assert_eq!(differ(&a, &a), (0, None));
        let mut b = a.clone();
        b[5000] = 0;
        b[9999] = 1;
        b[4095] = 2;
        assert_eq!(differ(&a, &b), (3, Some(4095)));
        assert_eq!(differ(&a, &a[..9000]), (1000, Some(9000)));
    }

    #[test]
    fn programs_are_named_by_their_code() {
        let mut p = Programs::default();
        p.add("0123456789abcdef.compute", b"one");
        p.add("fedcba9876543210.pixel.quad", b"two");
        p.add("later.compute", b"one");
        assert_eq!(
            p.name(blake3::hash(b"one").as_bytes()),
            Some("0123456789abcdef.compute"),
            "the first name stays"
        );
        assert_eq!(
            p.name(blake3::hash(b"two").as_bytes()),
            Some("fedcba9876543210.pixel.quad")
        );
        assert_eq!(p.name(blake3::hash(b"three").as_bytes()), None);
        assert_eq!(
            p.names(blake3::hash(b"one").as_bytes()),
            ["0123456789abcdef.compute", "later.compute"],
            "every name is kept"
        );
        assert_eq!(p.files, 3);
    }

    #[test]
    fn spreads_and_numbers() {
        assert_eq!(spread(&[3.0, 1.0, 2.0]), (2.0, 1.0, 3.0));
        assert_eq!(spread(&[]), (0.0, 0.0, 0.0));
        assert_eq!(
            spread(&[4.0, 1.0, 2.0, 3.0]),
            (2.5, 1.0, 4.0),
            "the middle two's mean"
        );
        assert_eq!(grouped(1234567), "1,234,567");
        assert_eq!(grouped(12), "12");
        assert_eq!(grouped(123456), "123,456");
    }
}
