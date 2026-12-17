//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

/// Asserts a struct's size and field offsets against the Xbox console ABI.
#[cfg(test)]
macro_rules! assert_layout {
    ($t:ty, $size:expr, { $($field:ident: $offset:expr),* $(,)? }) => {{
        assert_eq!(::core::mem::size_of::<$t>(), $size, "size of {}", stringify!($t));
        $(
            assert_eq!(
                ::core::mem::offset_of!($t, $field),
                $offset,
                "{}.{}",
                stringify!($t),
                stringify!($field)
            );
        )*
    }};
}

pub mod coopui;
pub mod drillhook;
pub mod firstperson;
pub mod fov;
mod host;
pub mod modules;
pub mod iconswap;
pub mod joinwake;
pub mod mousehook;
mod registry;
pub mod rainrange;
pub mod runtime;
pub mod screenfx;
pub mod settings;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use vicity_gpu::bvh;
pub use vicity_gpu::cardmem;
pub use vicity_gpu::cardzones;
pub use vicity_gpu::fence;
pub use vicity_gpu::dlss;
pub use vicity_gpu::dlssfg;
pub use vicity_gpu::ffx;
pub use vicity_gpu::fsr;
pub use vicity_gpu::xess;
pub use vicity_gpu::sharpen;
pub use vicity_gpu::console;
pub use vicity_gpu::copyback;
pub use vicity_gpu::descriptor::translate_as_host;
pub use vicity_gpu::reflex;
pub use vicity_gpu::antilag;
pub use vicity_gpu::{set_cursor_wanted, set_on_close};
pub use modules::xmem::{alias_pool_pages, reserve_low_bank};
pub use vicity_gpu::title_wc_heap;
pub use vicity_gpu::wcdemand;
pub use vicity_gpu::descriptor::view_slot_freed;
pub use vicity_gpu::descriptor::view_slot_freeing;
pub use vicity_gpu::heapfeed;
pub use vicity_gpu::mips;
pub use vicity_gpu::slotfree;
#[cfg(feature = "diagnostics")]
pub use vicity_gpu::tableslots;
pub use vicity_gpu::rootsize;
pub use vicity_gpu::pager;
pub use vicity_gpu::pieces;
pub use vicity_gpu::streamed;
pub use vicity_gpu::tablefill;
pub use vicity_gpu::texevents;
pub use vicity_gpu::wcheap;

use vicity_loader::{ImportResolver, Provenance, Resolution};
use vicity_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}
