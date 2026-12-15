//! `d3d12_xs.dll`: virtual memory setup, device creation, root signature
//! serialization. The device and everything it creates live in
//! `vicity-gpu`.

use std::ffi::c_void;

use vicity_gpu::device;
use vicity_gpu::object::{HRESULT, Iid, Object};

use crate::{HleExport, HleModule};

/// Device creation; first hands the device the title's general allocator
/// (`XMemAlloc`, which honours the title's hooks) for resource memory.
extern "system" fn create_device(
    adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *const Object,
) -> HRESULT {
    vicity_gpu::resource::use_allocator(super::xmem::XMemAlloc, super::xmem::XMemFree);
    vicity_gpu::on_failure(host_gpu_failed);
    vicity_gpu::on_hang(host_gpu_hung);
    device::create(adapter, parameters, iid, out)
}

/// The card has not finished what it was given for 10 s, or has finished
/// it after all (`what` says which): said in the crash log, and the run
/// goes on (the card may still finish, or the device be removed:
/// [`host_gpu_failed`] then). A title that crashes by itself while the
/// card is not responding has these lines before its crash's.
fn host_gpu_hung(what: &str) {
    vicity_loader::log_crash(&format!("vicity: host GPU {what}"));
}

/// A host GPU failure ends the run like a crash: reported to the crash log,
/// then the process ends as the console ends a title.
fn host_gpu_failed(what: &str) -> ! {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    vicity_loader::log_crash(&format!("vicity: host GPU failure: {what}"));
    const DXGI_ERROR_DEVICE_REMOVED: u32 = 0x887A_0005;
    // SAFETY: ends our own process.
    unsafe { TerminateProcess(GetCurrentProcess(), DXGI_ERROR_DEVICE_REMOVED) };
    unreachable!("the process has ended")
}

/// Keeps the host's translations of the title's shaders in `dir` (a
/// folder of the cache) across runs, and its compiled pipelines beside it
/// (`pipelines`).
pub fn use_shader_cache(dir: std::path::PathBuf) {
    vicity_gpu::pipeline::use_pipeline_cache(dir.with_file_name("pipelines"));
    vicity_gpu::shader_cache::use_shader_cache(dir);
}

pub use vicity_gpu::pipeline::{dump_at_stall, precompile, save_pipeline_cache, stacks_at_stall, wait_until_all_made};
/// Every thread's stack at a long time without a present, as `VICITY_HITCH_STACKS` asks (diagnostic).
pub use vicity_gpu::hitchstacks::{Sampler as HitchSampler, stacks_at_hitch};
/// Our own compiled shaders in place of translations, for the run's start and the offline
/// translator.
pub use vicity_gpu::shader_replace;

/// The title's watchdog heartbeat is at `at`: it is fed while the title's
/// threads wait for pipelines.
pub fn feed_watchdog_at(at: usize) {
    vicity_gpu::pipeline::feed_watchdog_at(at);
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "d3d12x",
        dlls: &["d3d12_xs.dll"],
        exports: vec![
            HleExport {
                name: "D3D12ConfigureVirtualMemoryX",
                address: device::configure_virtual_memory as *const () as usize,
            },
            HleExport {
                name: "D3D12XboxCreateDevice",
                address: create_device as *const () as usize,
            },
            HleExport {
                name: "D3D12SerializeRootSignature",
                address: vicity_gpu::root::serialize as *const () as usize,
            },
            HleExport {
                name: "D3D12SerializeVersionedRootSignature",
                address: vicity_gpu::root::serialize_versioned as *const () as usize,
            },
            // The AMD upscaler's (Series S).
            HleExport {
                name: "D3D12CreateRootSignatureDeserializer",
                address: vicity_gpu::root::create_deserializer as *const () as usize,
            },
            // A data import: the title reads the id at this address.
            HleExport {
                name: "IID_ID3D12Device",
                address: (&raw const device::IID) as usize,
            },
        ],
    }
}
