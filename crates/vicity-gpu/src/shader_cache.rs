//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`vicity_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. Entries go through
//! `vicity-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use vicity_pipeline::{Cache, CacheKey, Converter};
use vicity_shader::emit::{HostShader, StaticSampler, UserData};
use vicity_shader::resource::RootIndexedView;
use vicity_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
mod stage_keys {
    use super::*;

    fn keys(setting: &str) -> Keys {
        finish_keys(blake3::Hasher::new(), |n| (setting == n).then(|| "exact".into()), 200959)
    }

    #[test]
    fn existing_full_key_migrates_on_miss_and_respects_the_other_inputs() {
        let dir = std::env::temp_dir().join(format!(
            "vicity-shader-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let cache = Cache::open(&dir).unwrap();
        let keys = keys("VICITY_MESH_COUNTS");
        fn shader(_: &[u8]) -> Result<HostShader, String> {
            Ok(HostShader {
                stage: HwStage::Ps,
                dxil: vec![1, 2, 3],
                user_data: vec![],
                samplers: vec![],
                static_samplers: vec![],
                root_cbvs: vec![],
                root_srvs: vec![],
                root_uavs: vec![],
                root_indexed_views: vec![],
                half_views: vec![],
                half_accesses: 0,
                lds_meetings: [0; 2],
                constant_reads: vec![],
                slot_views: vec![],
            })
        }
        let fail = |_: &[u8]| Err("unexpected translation".to_owned());
        let load = |build, legacy, wave, f: fn(&[u8]) -> Result<HostShader, String>| {
            cached(&cache, "test.dxil", build, legacy, wave, false, &[4; 32], b"program", f)
        };
        load(&keys.all, &keys.all, true, shader).unwrap();
        let migrated = load(&keys.non_mesh, &keys.all, true, fail).unwrap();
        assert_eq!(migrated.dxil, [1, 2, 3]);
        assert!(load(&keys.non_mesh, &keys.non_mesh, true, fail).is_ok());
        assert!(load(&keys.non_mesh, &keys.all, false, fail).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mesh_options_invalidate_only_mesh_or_unknown_translations() {
        let stock = keys("");
        assert_eq!(stock.non_mesh, stock.all);
        for name in ["VICITY_MESH_COUNTS", "VICITY_MESH_EDGE_FLAGS"] {
            let changed = keys(name);
            assert_ne!(changed.all, stock.all);
            for stage in [HwStage::Ps, HwStage::Vs, HwStage::Cs] {
                assert_eq!(changed.for_stages([stage].into_iter()), &stock.all);
                assert_eq!(changed.for_stages([stage, HwStage::Ms].into_iter()), &changed.all);
            }
            assert_eq!(changed.for_stages([].into_iter()), &changed.all);
            assert_eq!(changed.for_stages([HwStage::Gs].into_iter()), &changed.all);
        }
    }

    #[test]
    fn full_keys_match_previous_encoding_and_retain_shared_switches() {
        for &setting in vicity_shader::SWITCHES {
            let pair = keys(setting);
            let mut original = blake3::Hasher::new();
            for &n in vicity_shader::SWITCHES {
                original.update(crate::shader_cache_key::switch_name(n).as_bytes());
                original.update(b"=");
                if setting == n { original.update(b"exact"); }
                original.update(&[0]);
            }
            original.update(&200959_u32.to_le_bytes());
            assert_eq!(pair.all, *original.finalize().as_bytes());
            if !matches!(setting, "VICITY_MESH_COUNTS" | "VICITY_MESH_EDGE_FLAGS") {
                assert_eq!(pair.all, pair.non_mesh);
            }
        }
    }
}

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// The driver quarantine keeps the complete build identity, including all
/// mesh options. Only translations whose stages are known can share keys.
pub(crate) fn build() -> &'static [u8; 32] {
    &build_keys().all
}

struct Keys {
    all: [u8; 32],
    non_mesh: [u8; 32],
}

impl Keys {
    fn for_stages(&self, stages: impl Iterator<Item = HwStage>) -> &[u8; 32] {
        let mut known = false;
        for stage in stages {
            match stage {
                HwStage::Ms => return &self.all,
                HwStage::Ps | HwStage::Cs | HwStage::Vs => known = true,
                _ => {}
            }
        }
        if known { &self.non_mesh } else { &self.all }
    }
}

/// Keep all switch names and separators even when omitting an irrelevant
/// value. This reproduces the existing key with the mesh switches unset.
fn finish_keys(
    mut hash: blake3::Hasher,
    mut get: impl FnMut(&str) -> Option<std::ffi::OsString>,
    passes: u32,
) -> Keys {
    let mut non_mesh = hash.clone();
    for &name in vicity_shader::SWITCHES {
        let value = get(name);
        let before = crate::shader_cache_key::switch_name(name);
        let add = |h: &mut blake3::Hasher, include: bool| {
            h.update(before.as_bytes());
            h.update(b"=");
            if let Some(value) = value.as_ref().filter(|_| include) {
                h.update(value.as_encoded_bytes());
            }
            h.update(&[0]);
        };
        add(&mut hash, true);
        add(&mut non_mesh, !matches!(name, "VICITY_MESH_COUNTS" | "VICITY_MESH_EDGE_FLAGS"));
    }
    let finish = |mut h: blake3::Hasher| *h.update(&passes.to_le_bytes()).finalize().as_bytes();
    Keys { all: finish(hash), non_mesh: finish(non_mesh) }
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`vicity_shader::sources`: the rules by hash are not among them, each
/// program's key takes its own, [`cached`]), of this file (the entries' encoding), of
/// the package version, and of the translation settings it runs with (the loop limit, the view heap's null slot and the
/// end of the title's slots there, the clean-up passes and the AMD lowering switches, and every
/// `VICITY_` switch a translation reads, `vicity_shader::SWITCHES`).
fn build_keys() -> &'static Keys {
    static BUILD: OnceLock<Keys> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = vicity_shader::emit::loop_limit();
        if limit != vicity_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "VICITY_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut hash = blake3::Hasher::new();
        // This file as the key has taken it since before the rename to ViCity (`shader_cache_key`).
        for source in vicity_shader::sources().iter().copied().chain([crate::shader_cache_key::own_text(include_str!("shader_cache.rs"))]) {
            hash.update(&(source.len() as u64).to_le_bytes());
            hash.update(source.as_bytes());
        }
        hash.update(env!("CARGO_PKG_VERSION").as_bytes());
        hash.update(&limit.to_le_bytes());
        // So are the view heap's null slot (it differs by host GPU) and the
        // null slot that ends the title's slots there (it follows from the
        // host's own regions, `descriptor/host.rs`): a translation cached
        // with another clamp must not be served.
        crate::descriptor::host::probe_view_limit();
        hash.update(&vicity_shader::emit::view_heap_limit().to_le_bytes());
        hash.update(&vicity_shader::emit::view_title_limit().to_le_bytes());
        // And whether the host runs waves of 32 (wave64 programs are made
        // for them then) and whether the AMD workarounds are active (their
        // defaults follow the host, which their variables do not show).
        hash.update(&[
            u8::from(vicity_shader::emit::host_uses_wave32()),
            u8::from(vicity_shader::emit::bvh_fences_enabled()),
            u8::from(vicity_shader::emit::heap_first_lane()),
            u8::from(vicity_shader::emit::no_live_quads()),
            u8::from(vicity_shader::emit::coherent_views()),
        ]);
        // And the 64-bit compares on dwords: their default follows the host
        // (AMD), which their variables do not show.
        hash.update(&[
            u8::from(vicity_shader::emit::mad64_carry_dwords()),
            u8::from(vicity_shader::emit::i64_compare_dwords()),
        ]);
        // And the programs whose heap indices are marked non-uniform: their default list
        // depends on the host (RDNA 2), not only on VICITY_HEAP_NONUNIFORM.
        for program in vicity_shader::emit::heap_nonuniform_programs() {
            hash.update(&program.to_le_bytes());
        }
        // So are the switches a translation reads: without them here a
        // run with a translator switch set is served the translations an
        // earlier run of the same executable cached with the switch unset.
        // (By the names they had before the rename to ViCity, `shader_cache_key`.)
        // And which clean-up passes ran over the translated code, with the
        // AMD lowering switches as this host takes them (VICITY_LOOP_EXIT,
        // VICITY_JOIN_EDGES: bits of their own, `vicity_shader::emit::lowering_key`;
        // their default follows the host, which their variables do not show).
        let lowering = vicity_shader::emit::lowering_key();
        if lowering != 0 {
            tracing::info!(
                loop_exit = vicity_shader::emit::loop_exit(),
                join_edges = vicity_shader::emit::join_edges(),
                "AMD lowering switches on (VICITY_LOOP_EXIT; VICITY_JOIN_EDGES, for the classified light gathers only)"
            );
        }
        // The same switch requests different code in diagnostics and release builds.
        // Separate both cases from old ambiguous keys, leaving stock keys untouched.
        if std::env::var_os("VICITY_LOOP_REPORT").is_some_and(|v| v != "0") {
            hash.update(b"loop-report-v1");
            hash.update(&[u8::from(vicity_shader::emit::loop_report())]);
        }
        finish_keys(hash, |name| std::env::var_os(name), vicity_shader::emit::shader_opt() | lowering)
    })
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8], programs: &[vicity_shader::NativeProgram]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| vicity_shader::emit::translate(c).map_err(|e| e.to_string());
    translation(container, programs, "shader.dxil", translate)
}

/// The quad mask variant of a pixel program's translation
/// (`vicity_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8], programs: &[vicity_shader::NativeProgram]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| vicity_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    translation(container, programs, "shader-quad-mask.dxil", translate)
}

fn translation(
    container: &[u8],
    programs: &[vicity_shader::NativeProgram],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    match CACHE.get() {
        Some(cache) => cached(
            cache,
            id,
            build_keys().for_stages(programs.iter().map(|p| p.stage)),
            &build_keys().all,
            vicity_shader::emit::host_uses_wave32(),
            vicity_shader::emit::differs_by_diagnostics(container),
            &vicity_shader::emit::rules_for(container),
            container,
            translate,
        ),
        None => translate(container),
    }
}

/// The cache entry's converter: the build, host wave mode, diagnostics mark,
/// rules and container in ([`KEYED`] bytes before the container), the encoded
/// translation out. `ran` tells a miss from a hit.
struct Translate<'a, F> {
    /// The converter's name: the translation or its quad mask variant.
    id: &'static str,
    translate: F,
    ran: AtomicBool,
    previous: Option<(&'a Cache, &'a [u8; 32])>,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<'_, F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts.
        2
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        // A player may already have the identical non-mesh translation under
        // the full key. Probe only on a miss and preserve every other key byte.
        // The cache atomically publishes a validated hit under the shared key.
        if let Some((cache, full)) = self.previous {
            let mut old = input.to_vec();
            old[..full.len()].copy_from_slice(full);
            if let Ok(bytes) = std::fs::read(cache.path_for(&CacheKey::new(self, &old))) {
                if decode(&bytes).is_some() {
                    return Ok(bytes);
                }
            }
        }
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[KEYED..]).map_err(anyhow::Error::msg)?;
        let _zone = vicity_tracy::zone!("shader cache: encode");
        Ok(encode(&shader))
    }
}

/// The key's bytes before the container: the build, the host wave mode, the
/// diagnostics mark and the rules.
const KEYED: usize = 32 + 1 + 1 + 32;

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`vicity_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`vicity_shader::emit::rules_for`).
fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    full: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = [&build[..], &[u8::from(wave32)], &[u8::from(diagnostics)], &rules[..], container].concat();
    debug_assert_eq!(input.len(), KEYED + container.len());
    let converter = Translate {
        id,
        translate,
        ran: AtomicBool::new(false),
        previous: (build != full).then_some((cache, full)),
    };
    // Warm launches read thousands of translations. Open each once, avoiding
    // a separate file-attribute query. Keep repair and atomic writes below.
    let path = cache.path_for(&CacheKey::new(&converter, &input));
    if let Some(shader) = std::fs::read(&path).ok().and_then(|b| decode(&b)) {
        HITS.fetch_add(1, Ordering::Relaxed);
        tracing::trace!(path = %path.display(), "shader cache: from the cache");
        return Ok(shader);
    }
    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        let read = {
            let _zone = vicity_tracy::zone!("shader cache: read");
            std::fs::read(&path).ok().and_then(|b| decode(&b))
        };
        if let Some(shader) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
    })
}
