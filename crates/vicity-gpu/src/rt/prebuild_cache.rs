//! Device-local DXR size queries. The driver may examine every CPU field,
//! but GPU addresses only for nullness (GetRaytracingAccelerationStructurePrebuildInfo).
use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

type Inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS;
type Geometry = D3D12_RAYTRACING_GEOMETRY_DESC;
type Sizes = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO;

const SLOTS: usize = 4096;
const MAX_GEOMETRIES: usize = 64;

#[derive(Clone, Copy, Default, Debug, Eq, Hash, PartialEq)]
struct Triangles {
    flags: i32,
    transform: bool,
    index_format: i32,
    vertex_format: i32,
    indices: u32,
    vertices: u32,
    index_buffer: bool,
    vertex_buffer: bool,
    stride: u64,
}

impl Triangles {
    fn new(g: &Geometry) -> Option<Self> {
        if g.Type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
            return None;
        }
        // SAFETY: describe and geometry set this arm for triangles.
        let t = unsafe { g.Anonymous.Triangles };
        Some(Self {
            flags: g.Flags.0,
            transform: t.Transform3x4 != 0,
            index_format: t.IndexFormat.0,
            vertex_format: t.VertexFormat.0,
            indices: t.IndexCount,
            vertices: t.VertexCount,
            index_buffer: t.IndexBuffer != 0,
            vertex_buffer: t.VertexBuffer.StartAddress != 0,
            stride: t.VertexBuffer.StrideInBytes,
        })
    }
}

#[derive(Debug, Eq, Hash, PartialEq)]
enum Descs<'a> {
    Instances(bool),
    One(Triangles),
    Array(std::borrow::Cow<'a, [Triangles]>),
}

#[derive(Debug, Eq, Hash, PartialEq)]
struct Key<'a> {
    flags: i32,
    count: u32,
    descs: Descs<'a>,
}

impl<'a> Key<'a> {
    fn owned(self) -> Key<'static> {
        let descs = match self.descs {
            Descs::Array(a) => Descs::Array(std::borrow::Cow::Owned(a.into_owned())),
            Descs::One(t) => Descs::One(t),
            Descs::Instances(i) => Descs::Instances(i),
        };
        Key { flags: self.flags, count: self.count, descs }
    }

    fn bytes(&self) -> usize {
        match &self.descs {
            Descs::Array(a) => a.len() * size_of::<Triangles>(),
            _ => 0,
        }
    }

    #[cfg(test)]
    fn new(inputs: &Inputs, geometries: &[Geometry]) -> Option<Key<'static>> {
        Key::borrowed(inputs, geometries, &mut [Triangles::default(); MAX_GEOMETRIES]).map(Key::owned)
    }

    // Only host_inputs' ARRAY layout. Unknown layouts/types bypass the cache.
    fn borrowed(inputs: &Inputs, geometries: &[Geometry], temp: &'a mut [Triangles; MAX_GEOMETRIES]) -> Option<Self> {
        if inputs.DescsLayout != D3D12_ELEMENTS_LAYOUT_ARRAY {
            return None;
        }
        let count = inputs.NumDescs;
        let descs = match inputs.Type {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL => {
                // SAFETY: host_inputs sets InstanceDescs for a top level.
                Descs::Instances(unsafe { inputs.Anonymous.InstanceDescs } != 0)
            }
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL
                if count as usize == geometries.len() && geometries.len() <= MAX_GEOMETRIES =>
            {
                match geometries {
                    [one] => Descs::One(Triangles::new(one)?),
                    many => {
                        for (out, g) in temp.iter_mut().zip(many) {
                            *out = Triangles::new(g)?;
                        }
                        Descs::Array(std::borrow::Cow::Borrowed(&temp[..many.len()]))
                    }
                }
            }
            _ => return None,
        };
        Some(Self { flags: inputs.Flags.0, count, descs })
    }

    fn slot(&self) -> usize {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        h.finish() as usize % SLOTS
    }
}

// One per Ready, hence per device. Direct mapped, full equality on every hit.
// Never hold a slot across a driver call (duplicate concurrent misses are OK).
type Slot = Mutex<Option<(Key<'static>, Sizes)>>;
pub(super) struct Cache {
    slots: Box<[Slot]>,
    verify: bool,
    hits: AtomicU64,
    misses: AtomicU64,
    mismatches: AtomicU64,
    bytes: AtomicU64,
}

impl Cache {
    pub(super) fn configured(host: &crate::host::Host) -> Option<Self> {
        let verify = match std::env::var("VICITY_RT_PREBUILD_CACHE").ok()?.trim() {
            "1" => false,
            "verify" => true,
            _ => return None,
        };
        host.is_amd().then(|| Self::new(verify))
    }

    fn new(verify: bool) -> Self {
        Self {
            slots: (0..SLOTS).map(|_| Mutex::new(None)).collect(),
            verify,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            mismatches: AtomicU64::new(0),
            bytes: AtomicU64::new((SLOTS * size_of::<Slot>()) as u64),
        }
    }

    fn query(&self, key: Option<Key<'_>>, live: impl FnOnce() -> bool, driver: impl FnOnce() -> Sizes) -> Sizes {
        if let Some(key) = key.filter(|_| live()) {
            let slot = &self.slots[key.slot()];
            let cached = slot.lock().unwrap_or_else(|e| e.into_inner())
                .as_ref().filter(|(k, _)| k == &key).map(|(_, v)| *v);
            if let Some(sizes) = cached {
                self.hits.fetch_add(1, Ordering::Relaxed);
                if !self.verify {
                    return sizes;
                }
                let actual = driver();
                if actual != sizes {
                    let count = self.mismatches.fetch_add(1, Ordering::Relaxed) + 1;
                    if count <= 8 || count % 256 == 0 {
                        tracing::error!(count, ?sizes, ?actual, "host ray tracing: prebuild cache mismatch");
                    }
                }
                return actual;
            }
            self.misses.fetch_add(1, Ordering::Relaxed);
            let sizes = driver();
            if sizes.ResultDataMaxSizeInBytes != 0 {
                let key = key.owned();
                let mut entry = slot.lock().unwrap_or_else(|e| e.into_inner());
                let old = entry.as_ref().map_or(0, |(k, _)| k.bytes());
                self.bytes.fetch_add((key.bytes() as u64).wrapping_sub(old as u64), Ordering::Relaxed);
                *entry = Some((key, sizes));
            }
            return sizes;
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        driver()
    }
}

impl Ready {
    pub(super) fn sizes(&self, top: bool, flags: u32, count: u32, geometries: &[Geometry], instances: u64) -> Sizes {
        let inputs = host_inputs(top, flags, count, geometries, instances);
        let driver = || {
            let mut info = Sizes::default();
            // SAFETY: host_inputs over geometries live through this call.
            unsafe { self.device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
            info
        };
        let Some(cache) = &self.prebuild else { return driver() };
        // SAFETY: query this Ready's live COM object. Removal is terminal.
        let mut temp = [Triangles::default(); MAX_GEOMETRIES];
        let key = Key::borrowed(&inputs, geometries, &mut temp);
        cache.query(key, || unsafe { self.device.GetDeviceRemovedReason().is_ok() }, driver)
    }
}

impl Cache {
    pub(super) fn summary(&self) {
        let hits = self.hits.load(Ordering::Relaxed);
        tracing::info!(
            verify = self.verify,
            cache_bytes = self.bytes.load(Ordering::Relaxed),
            hits,
            misses = self.misses.load(Ordering::Relaxed),
            queries_avoided = if self.verify { 0 } else { hits },
            mismatches = self.mismatches.load(Ordering::Relaxed),
            "host ray tracing: prebuild cache since start"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bottom(gs: &[Geometry]) -> Option<Key<'static>> {
        Key::new(&host_inputs(false, 0, 0, gs, 0), gs)
    }

    #[test]
    fn every_triangle_field_and_order_matter_but_only_address_presence() {
        let g = Geometry::default();
        let base = bottom(&[g]).unwrap();
        let mut changed = g;
        changed.Flags.0 = 1;
        assert_ne!(base, bottom(&[changed]).unwrap());
        assert_ne!(bottom(&[g, changed]), bottom(&[changed, g]));
        assert_ne!(bottom(&[g]), bottom(&[g, g]));
        macro_rules! field {
            ($($path:ident).+, $value:expr) => {{
                let mut other = g;
                other.Anonymous.Triangles.$($path).+ = $value;
                assert_ne!(base, bottom(&[other]).unwrap());
            }};
        }
        field!(Transform3x4, 256);
        field!(IndexFormat, DXGI_FORMAT_R16_UINT);
        field!(VertexFormat, DXGI_FORMAT_R32G32B32_FLOAT);
        field!(IndexCount, 3);
        field!(VertexCount, 3);
        field!(IndexBuffer, 256);
        field!(VertexBuffer.StartAddress, 256);
        field!(VertexBuffer.StrideInBytes, 12);
        let at = |addr| {
            let mut other = g;
            other.Anonymous.Triangles.Transform3x4 = addr;
            other.Anonymous.Triangles.IndexBuffer = addr;
            other.Anonymous.Triangles.VertexBuffer.StartAddress = addr;
            bottom(&[other])
        };
        assert_eq!(at(256), at(512));
    }

    #[test]
    fn effective_flags_type_layout_count_and_limits() {
        let mut inputs = host_inputs(true, 0, 0, &[], 0);
        let base = Key::new(&inputs, &[]).unwrap();
        assert_ne!(base, bottom(&[]).unwrap());
        inputs.Flags.0 ^= 1;
        assert_ne!(base, Key::new(&inputs, &[]).unwrap());
        inputs.Flags.0 ^= 1;
        inputs.NumDescs = 2;
        let two = Key::new(&inputs, &[]).unwrap();
        assert_ne!(base, two);
        inputs.Anonymous.InstanceDescs = 256;
        assert_ne!(two, Key::new(&inputs, &[]).unwrap());
        inputs.DescsLayout = D3D12_ELEMENTS_LAYOUT_ARRAY_OF_POINTERS;
        assert!(Key::new(&inputs, &[]).is_none());
        let procedural = Geometry { Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS, ..Default::default() };
        assert!(bottom(&[procedural]).is_none());
        assert!(bottom(&[Geometry::default(); MAX_GEOMETRIES + 1]).is_none());
        assert!(SLOTS * (size_of::<Slot>() + MAX_GEOMETRIES * size_of::<Triangles>()) <= 12 << 20);
    }

    #[test]
    fn multi_hit_borrows_and_finished_flags_pass_through() {
        let gs = [Geometry::default(); 2];
        let cache = Cache::new(false);
        for flags in [4, 8, 9] {
            let inputs = host_inputs(false, flags, 2, &gs, 0);
            assert_eq!(inputs.Flags.0 as u32, flags);
            let mut temp = [Triangles::default(); MAX_GEOMETRIES];
            let key = Key::borrowed(&inputs, &gs, &mut temp).unwrap();
            assert!(matches!(key.descs, Descs::Array(std::borrow::Cow::Borrowed(_))));
            cache.query(Some(key), || true, || Sizes { ResultDataMaxSizeInBytes: 1, ..Default::default() });
            cache.query(Key::borrowed(&inputs, &gs, &mut temp), || true, || panic!());
        }
        assert_eq!(cache.hits.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn colliding_entries_never_answer_for_each_other() {
        let cache = Cache::new(false);
        let key = |n| Key::new(&host_inputs(true, 0, n, &[], 256), &[]).unwrap();
        let mut slots = vec![None; SLOTS];
        for n in 1..=SLOTS as u32 + 1 {
            if let Some(first) = slots[key(n).slot()].replace(n) {
                let query = |count| cache.query(Some(key(count)), || true, || Sizes {
                    ResultDataMaxSizeInBytes: u64::from(count), ..Sizes::default()
                });
                assert_ne!(query(first), query(n));
                assert_eq!(query(first).ResultDataMaxSizeInBytes, u64::from(first));
                assert_eq!(cache.misses.load(Ordering::Relaxed), 3);
                return;
            }
        }
        unreachable!();
    }

    #[test]
    fn device_local_hits_removal_zero_and_verify() {
        let cache = Cache::new(false);
        let key = || bottom(&[Geometry::default()]);
        let a = Sizes { ResultDataMaxSizeInBytes: 1, ScratchDataSizeInBytes: 2, UpdateScratchDataSizeInBytes: 3 };
        let b = Sizes { UpdateScratchDataSizeInBytes: 4, ..a };
        assert_eq!(cache.query(key(), || true, Sizes::default), Sizes::default());
        assert_eq!(cache.query(key(), || true, || a), a);
        assert_eq!(cache.query(key(), || true, || panic!()), a);
        assert_eq!(cache.query(key(), || false, || b), b);
        assert_eq!(Cache::new(false).query(key(), || true, || b), b);
        let verify = Cache::new(true);
        assert_eq!(verify.query(key(), || true, || a), a);
        assert_eq!(verify.query(key(), || true, || b), b);
        assert_eq!(verify.mismatches.load(Ordering::Relaxed), 1);
    }
}
