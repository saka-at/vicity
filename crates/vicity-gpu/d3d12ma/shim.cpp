// The layer's use of D3D12 Memory Allocator (D3D12MemAlloc.h, D3D12MemAlloc.cpp: AMD's, v3.3.0, as
// released; LICENSE.txt, NOTICES.txt), as C functions for `vicity_gpu::texheap`.
//
// A texture is placed in a piece of a heap of one of the allocator's pools (`pool_of`). Five by
// default: the targets (as the lowest heap tier wants them apart), the textures placed on 4 KiB
// (below), and the other textures by size, up to 1 MiB, to 4 MiB and larger, so that pieces of a few
// hundred KiB coming and going do not cut up the free space a texture of megabytes needs. Each pool
// takes the piece that leaves the least behind (`ALLOCATION_FLAG_STRATEGY_MIN_MEMORY`), and the
// pools of the small textures have smaller heaps (`pool_block`), so that a pool's last heap, part
// full, holds less. A non-target texture larger than `XLARGE_MOST` has a heap of its own where the
// heaps are larger than `COMPACT_BLOCK`, and a texture of several samples always has: the five pools'
// heaps are made at 64 KiB alignment (`D3D12MA_RECOMMENDED_POOL_FLAGS`), which such a texture cannot
// be placed at. Three pools (`count` 3) are the layout before: the targets, the others, those on
// 4 KiB, all of heaps of `block`, the first piece that fits. Ported from a fork of this layer
// (GPL-3.0-or-later; its size-segregated pools).
// The pools have a fixed heap size. That is what keeps the allocator's own budget rule out: in its
// default pools, and in a pool that sizes its heaps itself, an allocation made while the process is
// over the system's budget gets a heap of its own before the heaps there are looked at
// (`CalcAllocationParams`, `AllocateMemory`), so their free space is never taken again and every
// texture is a heap. A pool with a fixed heap size has no such path. Whether a pool may make a heap
// is the caller's word (`grow`).
//
// A small texture is placed on 4 KiB where the host allows it (`on_4k`): at the default alignment
// every texture takes a multiple of 64 KiB, and most streamed textures are smaller than that. The
// allocator asks for it only on its own `CreateResource` path, which would own the texture; here
// the caller's `AllocateMemory` is given the sizes the device answers. These textures have heaps of
// their own: tens of thousands of pieces of a few KiB, taken and given back among pieces of
// megabytes, leave free space in which no large texture fits, and a heap is then made for one with
// hundreds of megabytes free (a drive as a Series S: 12 heaps made so with 600 to 870 MB free).
//
// The piece is the texture's private data, so it goes back to the allocator when the host destroys
// the texture, whoever held it last.
#include "D3D12MemAlloc.h"

#include <atomic>
#include <cstring>
#include <shared_mutex>
#include <type_traits>

// {5C2E8E1B-93F4-4B0C-A6D1-3E7F0B2A9C44}
static const GUID PIECE = { 0x5c2e8e1b, 0x93f4, 0x4b0c, { 0xa6, 0xd1, 0x3e, 0x7f, 0x0b, 0x2a, 0x9c, 0x44 } };

struct Heaps {
    D3D12MA::Allocator* allocator;
    // [0] textures that are no targets (of three pools: all of them; of five: up to `MEDIUM_MOST`),
    // [1] targets, [2] textures placed on 4 KiB (no targets); of five, [3] the other textures up to
    // `LARGE_MOST`, [4] those larger. Only the first `count` are made.
    D3D12MA::Pool* pools[5];
    int count;
    UINT64 block;
};

// The bounds of the five pools' sizes, and the heaps from which a non-target texture larger than
// `XLARGE_MOST` has a heap of its own (a whole chain of levels of a BC7 texture of 4096 by 4096 is
// about 21 MiB: in heaps of `COMPACT_BLOCK` it is still placed).
static const UINT64 MEDIUM_MOST = 1ULL << 20;
static const UINT64 LARGE_MOST = 4ULL << 20;
static const UINT64 XLARGE_MOST = 16ULL << 20;
static const UINT64 COMPACT_BLOCK = 32ULL << 20;

static D3D12_HEAP_FLAGS holds(int target) {
    return target ? D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES : D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
}

// The size of the heaps of pool `pool` of `count`, for heaps of `block`: of five, the pools of
// textures up to `MEDIUM_MOST` and up to `LARGE_MOST` have heaps of half of it, the one of textures
// on 4 KiB of a quarter, where `block` is 16 MiB or more.
extern "C" UINT64 vicity_d3d12ma_pool_block(int count, UINT64 block, int pool) {
    if (count != 5 || block < (16ULL << 20)) return block;
    switch (pool) {
        case 0: case 3: return block / 2;
        case 2: return block / 4;
        default: return block;
    }
}

// The pool of `count` for a piece of `bytes`: of a target with `target`, of a texture placed on
// 4 KiB with `on_small`; -1 where the texture has a heap of its own (larger than its pool's heaps,
// or, of five, of several samples or a non-target larger than `XLARGE_MOST` in heaps larger than
// `COMPACT_BLOCK`).
extern "C" int vicity_d3d12ma_pool_of(int count, UINT64 block, UINT64 bytes, int target, int on_small, int samples) {
    if (count != 5) {
        if (bytes > block) return -1;
        return on_small ? 2 : target ? 1 : 0;
    }
    if (samples > 1) return -1;
    const UINT64 own_over = target || block <= COMPACT_BLOCK ? block : XLARGE_MOST;
    if (bytes > own_over) return -1;
    const int pool = target ? 1 : on_small ? 2 : bytes <= MEDIUM_MOST ? 0 : bytes <= LARGE_MOST ? 3 : 4;
    // A pool of smaller heaps than `block` (an asked size under the bounds above): the texture larger
    // than its heaps has one of its own.
    return bytes > vicity_d3d12ma_pool_block(count, block, pool) ? -1 : pool;
}

// The allocator and its `count` pools (3 or 5), of heaps of `block` bytes (`vicity_d3d12ma_pool_block`).
extern "C" HRESULT vicity_d3d12ma_create(ID3D12Device* device, IDXGIAdapter* adapter, UINT64 block, int count,
                                       Heaps** heaps) {
    *heaps = nullptr;
    D3D12MA::ALLOCATOR_DESC desc = {};
    desc.pDevice = device;
    desc.pAdapter = adapter;
    // A heap is not zeroed at its making: a piece holds what the texture before it held anyway.
    desc.Flags = D3D12MA::ALLOCATOR_FLAG_DEFAULT_POOLS_NOT_ZEROED;
    Heaps made = {};
    made.block = block;
    made.count = count == 3 ? 3 : 5;
    HRESULT hr = D3D12MA::CreateAllocator(&desc, &made.allocator);
    for (int i = 0; SUCCEEDED(hr) && i < made.count; ++i) {
        D3D12MA::POOL_DESC pool = {};
        // Of five, heaps at 64 KiB alignment: a texture of several samples has a heap of its own.
        if (made.count == 5) pool.Flags = D3D12MA_RECOMMENDED_POOL_FLAGS;
        pool.HeapProperties.Type = D3D12_HEAP_TYPE_DEFAULT;
        pool.HeapFlags = holds(i == 1) | D3D12MA_RECOMMENDED_HEAP_FLAGS;
        pool.BlockSize = vicity_d3d12ma_pool_block(made.count, block, i);
        hr = made.allocator->CreatePool(&pool, &made.pools[i]);
    }
    if (FAILED(hr)) {
        for (D3D12MA::Pool* pool : made.pools)
            if (pool) pool->Release();
        if (made.allocator) made.allocator->Release();
        return hr;
    }
    *heaps = new Heaps(made);
    return S_OK;
}

// The most a texture takes at the default alignment for the small alignment to be asked for it.
// The host allows 4 KiB for a texture whose most detailed level is 64 KiB at most, and such a
// texture with all its levels takes under 128 KiB; the device says whether one asked is allowed.
static const UINT64 SMALL_MOST = 128 << 10;

// The device's answers kept by description (`VICITY_TEXTURE_ALLOC_INFO_CACHE`, `vicity_gpu::texheap`;
// adapted from VODKA): the title streams thousands of textures a second, most of a few descriptions,
// and each placing asked the device once or twice (`on_4k` asks again with the 4 KiB alignment named:
// a description of its own). A description as a key: every field, no padding.
struct InfoKey {
    UINT64 words[6];
    bool operator==(const InfoKey& other) const { return std::memcmp(words, other.words, sizeof words) == 0; }
};

struct InfoKeyHash {
    size_t operator()(const InfoKey& key) const {
        UINT64 h = 0xcbf29ce484222325ull;
        for (UINT64 w : key.words) {
            h ^= w;
            h *= 0x100000001b3ull;
            h ^= h >> 29;
        }
        return static_cast<size_t>(h);
    }
};

// Each field in bits of its own: the enums as their 32 bits, so that none spills into its neighbour's.
static InfoKey key_of(const D3D12_RESOURCE_DESC* d) {
    InfoKey k;
    k.words[0] = static_cast<UINT64>(static_cast<UINT32>(d->Dimension)) |
                 static_cast<UINT64>(static_cast<UINT32>(d->Layout)) << 32;
    k.words[1] = d->Alignment;
    k.words[2] = d->Width;
    k.words[3] = static_cast<UINT64>(d->Height) | static_cast<UINT64>(d->DepthOrArraySize) << 32 |
                 static_cast<UINT64>(d->MipLevels) << 48;
    k.words[4] = static_cast<UINT64>(static_cast<UINT32>(d->Format)) |
                 static_cast<UINT64>(static_cast<UINT32>(d->Flags)) << 32;
    k.words[5] = static_cast<UINT64>(d->SampleDesc.Count) | static_cast<UINT64>(d->SampleDesc.Quality) << 32;
    return k;
}

// The most descriptions kept: `INFO_SETS` sets of `INFO_WAYS` slots. A description has one set, by
// its key's hash (`set_of`); a set full gives up the slot answered longest ago (`used`, the insert
// count then), so a description asked again and again stays, the others go one at a time as new
// ones come, and the cache, once full, stays full: nothing is cleared whole. One device a run (the
// allocator's).
static const size_t INFO_WAYS = 8;
static const size_t INFO_SETS = 2048;
static const size_t INFO_KEPT = INFO_WAYS * INFO_SETS;
static_assert((INFO_SETS & (INFO_SETS - 1)) == 0, "a power of two of sets");

struct InfoSlot {
    InfoKey key;
    D3D12_RESOURCE_ALLOCATION_INFO info;
    // The insert count (`g_info_ticks`) at its insert or its last answer: written on a hit under the
    // shared lock (an atomic of its own), read for the eviction under the exclusive one.
    std::atomic<UINT32> used;
    bool kept;
};

static std::atomic<bool> g_info_cache{false};
// None of the cache is destroyed at the process's exit: the title's exit is the CRT's `exit`
// (`vicity_hle` `modules/kernel.rs`), whose static destructors run while the title's render and
// streaming threads may still place textures. So the lock and the slots have no destructor to run,
// and nothing is allocated: the slots are a zeroed static array (no dynamic initializer, nothing
// that can fail to be made). Not a function's static: its first use would take MSVC's thread-safe
// start, a variable of the executable's static TLS (`_Init_thread_epoch`).
static std::shared_mutex g_info_lock;
static_assert(std::is_trivially_destructible_v<std::shared_mutex>, "the lock outlives the exit");
static_assert(std::is_trivially_destructible_v<InfoSlot>, "the slots outlive the exit");
static InfoSlot g_info_slots[INFO_KEPT];
// Inserts so far (wrapping: ages are differences), and slots kept.
static std::atomic<UINT32> g_info_ticks{0};
static std::atomic<size_t> g_info_count{0};

// The first slot of `key`'s set.
static InfoSlot* set_of(const InfoKey& key) {
    const UINT64 h = static_cast<UINT64>(InfoKeyHash{}(key)) * 0x9e3779b97f4a7c15ull;
    return &g_info_slots[((h >> 32) & (INFO_SETS - 1)) * INFO_WAYS];
}

// Whether the device's answers are kept (`allocation_info`): said once, before the allocator is made.
extern "C" void vicity_d3d12ma_info_cache(int on) {
    g_info_cache.store(on != 0, std::memory_order_relaxed);
}

// What `desc` takes: kept by description with the cache (answers the device refused are not kept);
// `hit` (where given) says whether it was kept already. A hit takes the lock shared; a miss asks the
// device with no lock held, then takes it exclusive to insert, looking again first (another thread
// may have inserted the same description meanwhile: kept once). Where the lock cannot be taken the
// device is asked, as without the cache.
static D3D12_RESOURCE_ALLOCATION_INFO allocation_info(ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                                                     bool* hit = nullptr) {
    if (hit) *hit = false;
    if (!g_info_cache.load(std::memory_order_relaxed)) return device->GetResourceAllocationInfo(0, 1, desc);
    const InfoKey key = key_of(desc);
    InfoSlot* const set = set_of(key);
    try {
        std::shared_lock<std::shared_mutex> read(g_info_lock);
        const UINT32 now = g_info_ticks.load(std::memory_order_relaxed);
        for (size_t i = 0; i < INFO_WAYS; ++i) {
            InfoSlot& slot = set[i];
            if (slot.kept && slot.key == key) {
                // Stored only where it changes: hot descriptions' slots are not written at every hit.
                if (slot.used.load(std::memory_order_relaxed) != now) slot.used.store(now, std::memory_order_relaxed);
                if (hit) *hit = true;
                return slot.info;
            }
        }
    } catch (...) {
    }
    const D3D12_RESOURCE_ALLOCATION_INFO info = device->GetResourceAllocationInfo(0, 1, desc);
    if (info.SizeInBytes == UINT64_MAX) return info;
    try {
        std::unique_lock<std::shared_mutex> write(g_info_lock);
        InfoSlot* victim = nullptr;
        UINT32 oldest = 0;
        const UINT32 now = g_info_ticks.load(std::memory_order_relaxed);
        for (size_t i = 0; i < INFO_WAYS; ++i) {
            InfoSlot& slot = set[i];
            if (!slot.kept) {
                if (!victim || victim->kept) victim = &slot;
                continue;
            }
            // Inserted by another thread since the look above: kept once.
            if (slot.key == key) return info;
            const UINT32 age = now - slot.used.load(std::memory_order_relaxed);
            if (!victim || (victim->kept && age > oldest)) {
                victim = &slot;
                oldest = age;
            }
        }
        if (!victim->kept) g_info_count.fetch_add(1, std::memory_order_relaxed);
        victim->key = key;
        victim->info = info;
        victim->kept = true;
        victim->used.store(g_info_ticks.fetch_add(1, std::memory_order_relaxed) + 1, std::memory_order_relaxed);
    } catch (...) {
        // Not kept: asked again next time.
    }
    return info;
}

// `allocation_info` for the tests (`texheap`'s, on the software adapter): its answer, whether it was
// kept already (`hit`), and how many descriptions are kept.
extern "C" UINT64 vicity_d3d12ma_allocation_info(ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                                               D3D12_RESOURCE_ALLOCATION_INFO* info, int* hit) {
    bool kept = false;
    *info = allocation_info(device, desc, &kept);
    *hit = kept ? 1 : 0;
    return g_info_count.load(std::memory_order_relaxed);
}

// What `desc` takes placed on 4 KiB, where that is allowed and is less than `whole` (what it takes
// at the default alignment): `desc` then names that alignment, as the placed texture's description
// must. Not for a target (the host allows those only the default) nor a texture of several samples.
// A host that cannot place on 4 KiB answers with the default alignment, with a size made larger so
// that it can align the texture itself (vkd3d-proton, where the driver wants more), or with no
// size: each leaves `desc` as it was.
static bool on_4k(ID3D12Device* device, D3D12_RESOURCE_DESC* desc, D3D12_RESOURCE_ALLOCATION_INFO* whole) {
    if (whole->SizeInBytes > SMALL_MOST || desc->Alignment != 0 || desc->SampleDesc.Count != 1 ||
        desc->Layout != D3D12_TEXTURE_LAYOUT_UNKNOWN || desc->Dimension == D3D12_RESOURCE_DIMENSION_BUFFER ||
        (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)))
        return false;
    desc->Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
    const D3D12_RESOURCE_ALLOCATION_INFO on = allocation_info(device, desc);
    if (on.SizeInBytes != UINT64_MAX && on.Alignment == D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT &&
        on.SizeInBytes < whole->SizeInBytes) {
        *whole = on;
        return true;
    }
    desc->Alignment = 0;
    return false;
}

// A texture of `desc` in `state`, placed in a piece of `info`'s size and alignment (what the device
// answered for `desc`) of a heap, of the pool of the textures on 4 KiB with `on_small`; `how` as
// `vicity_d3d12ma_texture`'s, without the 4.
static HRESULT place(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                     const D3D12_RESOURCE_ALLOCATION_INFO* info, bool on_small, D3D12_RESOURCE_STATES state, BOOL grow,
                     ID3D12Resource** texture, UINT32* how) {
    *texture = nullptr;
    *how = 0;
    const int target = (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) != 0;
    D3D12MA::Allocation* piece = nullptr;
    HRESULT hr;
    const int pool = vicity_d3d12ma_pool_of(heaps->count, heaps->block, info->SizeInBytes, target, on_small,
                                          (int)desc->SampleDesc.Count);
    if (pool < 0) {
        D3D12MA::ALLOCATION_DESC own = {};
        own.HeapType = D3D12_HEAP_TYPE_DEFAULT;
        own.ExtraHeapFlags = holds(target);
        own.Flags = D3D12MA::ALLOCATION_FLAG_COMMITTED;
        hr = heaps->allocator->AllocateMemory(&own, info, &piece);
        *how = 2;
    } else {
        const D3D12MA::ALLOCATION_FLAGS strategy =
            heaps->count == 5 ? D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY : D3D12MA::ALLOCATION_FLAG_NONE;
        D3D12MA::ALLOCATION_DESC in = {};
        in.CustomPool = heaps->pools[pool];
        in.Flags = strategy | (grow ? D3D12MA::ALLOCATION_FLAG_NONE : D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE);
        hr = heaps->allocator->AllocateMemory(&in, info, &piece);
        if (FAILED(hr) && !grow) {
            in.Flags = strategy;
            hr = heaps->allocator->AllocateMemory(&in, info, &piece);
            *how = 1;
        }
    }
    if (FAILED(hr)) return hr;
    hr = device->CreatePlacedResource(piece->GetHeap(), piece->GetOffset(), desc, state, nullptr, IID_PPV_ARGS(texture));
    if (SUCCEEDED(hr)) hr = (*texture)->SetPrivateDataInterface(PIECE, piece);
    // The texture holds the piece now; where it does not, this gives the piece back.
    piece->Release();
    if (FAILED(hr) && *texture) {
        (*texture)->Release();
        *texture = nullptr;
    }
    return hr;
}

// A texture of `asked` in `state`, placed in a piece of a heap; `bytes` is the piece's size. With
// `grow` its pool may make a heap for it; without, it is placed in the heaps there are, and only
// where none has room is a heap made all the same (`how` 1: the texture is needed). A texture
// `vicity_d3d12ma_pool_of` gives no pool (larger than its pool's heaps; of five pools, also one of
// several samples or a large non-target) gets a heap of its own (`how` 2). `how` has 4 added for a
// texture placed on 4 KiB, and `saved` is what that took less than the default alignment would
// have. A texture the device said it places on 4 KiB and then does not is placed at the default
// alignment.
extern "C" HRESULT vicity_d3d12ma_texture(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* asked,
                                           D3D12_RESOURCE_STATES state, BOOL grow, ID3D12Resource** texture,
                                           UINT64* bytes, UINT32* how, UINT64* saved) {
    *texture = nullptr;
    *how = 0;
    *saved = 0;
    D3D12_RESOURCE_DESC desc = *asked;
    const D3D12_RESOURCE_ALLOCATION_INFO whole = allocation_info(device, &desc);
    if (whole.SizeInBytes == UINT64_MAX) return E_INVALIDARG;
    D3D12_RESOURCE_ALLOCATION_INFO info = whole;
    if (on_4k(device, &desc, &info)) {
        *bytes = info.SizeInBytes;
        if (SUCCEEDED(place(heaps, device, &desc, &info, true, state, grow, texture, how))) {
            *how += 4;
            *saved = whole.SizeInBytes - info.SizeInBytes;
            return S_OK;
        }
        desc.Alignment = 0;
    }
    *bytes = whole.SizeInBytes;
    return place(heaps, device, &desc, &whole, false, state, grow, texture, how);
}

// The bytes of the allocator's heaps of the card's own memory, and those of them in pieces taken (the
// allocator's own counts; no pass over its heaps).
extern "C" void vicity_d3d12ma_bytes(Heaps* heaps, UINT64* all, UINT64* taken) {
    D3D12MA::Budget own = {};
    heaps->allocator->GetBudget(&own, nullptr);
    *all = own.Stats.BlockBytes;
    *taken = own.Stats.AllocationBytes;
}

// The pools' heaps: their count and bytes (a pass over them, for a line said now and then). What
// `vicity_d3d12ma_bytes` counts beyond these bytes is in heaps of one texture.
extern "C" void vicity_d3d12ma_blocks(Heaps* heaps, UINT64* count, UINT64* bytes) {
    *count = 0;
    *bytes = 0;
    for (int i = 0; i < heaps->count; ++i) {
        D3D12MA::Statistics s = {};
        heaps->pools[i]->GetStatistics(&s);
        *count += s.BlockCount;
        *bytes += s.BlockBytes;
    }
}

// Pool `pool`'s heaps, for a diagnostics line: their count and bytes, the bytes in pieces taken, the count of
// free ranges and the largest of them (a heap wholly free shows as a free range of the pool's heap size; the
// allocator keeps at most one such heap a pool). A pass over the pool's heaps: for a line, not a frame.
extern "C" void vicity_d3d12ma_pool_detail(Heaps* heaps, int pool, UINT64* out) {
    for (int i = 0; i < 5; ++i) out[i] = 0;
    if (pool < 0 || pool >= heaps->count) return;
    D3D12MA::DetailedStatistics s = {};
    heaps->pools[pool]->CalculateStatistics(&s);
    out[0] = s.Stats.BlockCount;
    out[1] = s.Stats.BlockBytes;
    out[2] = s.Stats.AllocationBytes;
    out[3] = s.UnusedRangeCount;
    out[4] = s.UnusedRangeCount ? s.UnusedRangeSizeMax : 0;
}
