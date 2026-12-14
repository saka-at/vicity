//! Opt-in hardware check of the actual ExecuteIndirect mesh command.
//! Writes one bit per group. No rasterization or game resources required.
use super::*;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::core::Interface;

#[test]
#[ignore = "requires DXC and mesh shader hardware"]
fn mesh_indirect_executes_every_group_on_device() {
    let dir = std::env::temp_dir().join(format!("vicity-mesh-proof-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("proof.hlsl");
    let bin = dir.join("proof.dxil");
    std::fs::write(
        &src,
        r#"
RWByteAddressBuffer bits : register(u0);
struct Vertex { float4 pos : SV_Position; };
[RootSignature("UAV(u0)")]
[outputtopology("triangle")]
[numthreads(1,1,1)]
void main(uint3 gid : SV_GroupID, out vertices Vertex v[3], out indices uint3 tri[1]) {
    SetMeshOutputCounts(3,1);
    v[0].pos = float4(0,0,0,1);
    v[1].pos = float4(0,0,0,1);
    v[2].pos = float4(0,0,0,1);
    tri[0] = uint3(0,1,2);
    uint index = gid.x + 3u * (gid.y + 2u * gid.z);
    bits.InterlockedOr(0, 1u << index);
    bits.InterlockedAdd(4, 1);
}
"#,
    )
    .unwrap();
    let result =
        std::process::Command::new(std::env::var_os("DXC").unwrap_or_else(|| "dxc".into()))
            .args(["-T", "ms_6_5", "-E", "main", "-Fo"])
            .arg(&bin)
            .arg(&src)
            .output()
            .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let code = std::fs::read(&bin).unwrap();
    for file in [src, bin] {
        let _ = std::fs::remove_file(file);
    }
    let _ = std::fs::remove_dir(dir);
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: request a standard device with a live output slot.
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.unwrap();
    let device = device.unwrap();
    let mut g = GraphicsState::default();
    g.depth.DepthEnable = false.into();
    g.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
    let ms = D3D12_SHADER_BYTECODE {
        pShaderBytecode: code.as_ptr().cast(),
        BytecodeLength: code.len(),
    };
    // SAFETY: the compiled shader includes the UAV root signature.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &code) }.unwrap();
    let pso = mesh_pipeline(
        &device,
        &root,
        ms,
        Default::default(),
        &g,
        g.rasterizer,
        D3D12_PIPELINE_STATE_FLAG_NONE,
        u32::MAX,
        false,
        "mesh-execution-check",
    )
    .unwrap();
    let shared = || {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut b: Option<ID3D12Resource> = None;
        let mut p = std::ptr::null_mut();
        // SAFETY: writing within a 256-byte mapping before submission.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut b,
                )
                .unwrap();
            let b = b.unwrap();
            b.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
            (b, p.cast::<u32>())
        }
    };
    let (args, a) = shared();
    let (out, p) = shared();
    let arg = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
        ..Default::default()
    };
    assert_eq!(arg.Type.0, 10);
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: 12,
        NumArgumentDescs: 1,
        pArgumentDescs: &arg,
        NodeMask: 0,
    };
    let mut sig: Option<ID3D12CommandSignature> = None;
    // SAFETY: a single 12-byte record, two live nonoverlapping buffers,
    // a matching pipeline and signature. Read only after queue completion.
    unsafe {
        a.write(3);
        a.add(1).write(2);
        a.add(2).write(4);
        device
            .CreateCommandSignature(&desc, None::<&ID3D12RootSignature>, &mut sig)
            .unwrap();
        let sig = sig.unwrap();
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
            .unwrap();
        let alloc: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap();
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso)
            .unwrap();
        list.SetGraphicsRootSignature(&root);
        list.SetGraphicsRootUnorderedAccessView(0, out.GetGPUVirtualAddress());
        list.ExecuteIndirect(&sig, 1, &args, 0, None::<&ID3D12Resource>, 0);
        list.Close().unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, Default::default()).unwrap();
        assert_eq!(fence.GetCompletedValue(), 1);
        assert_eq!(p.read_volatile(), 0xffffff);
        assert_eq!(p.add(1).read_volatile(), 24);
    }
}
