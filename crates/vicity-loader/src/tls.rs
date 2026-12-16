//! Static TLS of an executable mapped as a DLL.
//!
//! An exe always gets TLS index 0, so title code reaches its thread-local
//! block as `mov r64, gs:[0x58]` (the thread's TLS array) followed by
//! `[r64]`, without reading `_tls_index`. Mapped as a DLL, the image gets
//! another index. Every such load is turned into a call to a thunk that
//! yields `&array[index]` instead, and the image's `_tls_index` (which CRT
//! code does read, and adds to the array pointer) is set to 0.
//!
//! A mod may hook the image's code from its own thread meanwhile (VISE
//! does), so the loads are rewritten with every other thread stopped
//! ([`crate::freeze::write_code`]).

use std::ffi::c_void;

use anyhow::{Result, bail};
use vicity_pe::ImageInfo;
use vicity_pe::layout::{data_directory_offset, optional_header_offset, read_u32, read_u64};
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::freeze::Stopped;

const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const TLS64_ADDRESS_OF_INDEX: usize = 16;
/// `mov r64, gs:[0x58]` is `65 REX 8B ModRM 25 58 00 00 00`.
const LOAD_LEN: usize = 9;
const THUNK_SIZE: usize = 32;
/// The data directory of `IMAGE_TLS_DIRECTORY64`.
const TLS_DIRECTORY: usize = 9;
/// `IMAGE_TLS_DIRECTORY64`: `StartAddressOfRawData` and
/// `EndAddressOfRawData` (u64 VAs), `SizeOfZeroFill` (u32), and its size.
const TLS64_START: usize = 0;
const TLS64_END: usize = 8;
const TLS64_ZERO_FILL: usize = 32;
const TLS64_SIZE: usize = 40;
/// `IMAGE_OPTIONAL_HEADER64`: `Magic` of a PE32+ image (u16), and
/// `SizeOfImage` (u32).
const PE32_PLUS: u16 = 0x20B;
const OPT_SIZE_OF_IMAGE: usize = 56;
/// VISE's `has_valid_title_thread_tls` reads a u32 here in slot 0's block.
const VISE_SLOT0_THREAD_ID_OFFSET: usize = 0x1454;

/// The TLS index the OS gave the title's image (`u32::MAX`: none yet).
static TITLE_INDEX: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// The slot of the thread's TLS array that holds the title's static TLS
/// block (`gs:[0x58]` then `[index]`): what the title's `[gs:58h][0]`
/// reads once its loads are redirected. `None` before the image is mapped,
/// or if it has no static TLS.
pub fn title_tls_index() -> Option<u32> {
    let index = TITLE_INDEX.load(std::sync::atomic::Ordering::Relaxed);
    (index != u32::MAX).then_some(index)
}

/// Redirects the image's TLS-array loads if the OS gave it an index other
/// than 0, and says if VISE then misreads slot 0 ([`warn_of_vise_slot0`]).
/// Returns the number of loads patched, and what stopping the other threads
/// for it took (nothing if no load was to be patched).
///
/// # Safety
/// `base` is the image `info` describes, mapped and not yet running (other
/// threads, a mod's, may patch its code meanwhile).
pub(crate) unsafe fn redirect(base: usize, info: &ImageInfo) -> Result<(usize, Stopped)> {
    let Some(tls) = &info.tls else { return Ok((0, Stopped::default())) };
    // SAFETY: the TLS directory and the index it points to are in the image;
    // the OS relocated the pointer and wrote the index.
    let index_at = unsafe {
        ((base + tls.directory_rva as usize + TLS64_ADDRESS_OF_INDEX) as *const usize).read()
    } as *mut u32;
    // SAFETY: as above.
    let index = unsafe { index_at.read() };
    TITLE_INDEX.store(index, std::sync::atomic::Ordering::Relaxed);
    warn_of_vise_slot0(index);
    if index == 0 {
        return Ok((0, Stopped::default()));
    }
    let thunks = thunks(near(base, info.size_of_image as usize)?, index)?;
    let code: Vec<(usize, usize)> = info
        .sections
        .iter()
        .filter(|s| s.characteristics & SCN_MEM_EXECUTE != 0)
        .map(|s| (base + s.rva as usize, s.virtual_size as usize))
        .collect();
    // SAFETY: the image's code sections, mapped; no title code runs yet.
    let (patched, stopped) = unsafe { redirect_loads(&code, thunks) }?;
    // SAFETY: see `index_at`; `.data` is writable.
    unsafe { index_at.write(0) };
    let Stopped { threads, unparked, late, regions, unrestored, held } = stopped;
    let held_ms = held.as_millis() as u64;
    tracing::debug!(index, patched, threads, regions, held_ms, "static TLS: redirected");
    if unparked + late + unrestored != 0 {
        // `held_ms` is of the attempt that wrote, not of the attempts before
        // it that a full table cut short (`Stopped::held`): about 1000 or
        // more means that attempt's wait for the threads to park ran out;
        // `unparked` above 0 says so for sure.
        tracing::warn!(
            unparked,
            late,
            unrestored,
            held_ms,
            "static TLS: some threads were not seen stopped while the title's code was \
             rewritten, or some of its pages kept a writable protection"
        );
    }
    Ok((patched, stopped))
}

/// Rewrites each `mov r64, gs:[0x58]` in `code` (address, length: mapped
/// code) as `call thunks[r]; nop4`, with every other thread stopped and each
/// page's protection put back as it was. Returns the count. `thunks` must
/// be within 2 GiB of `code`.
///
/// # Safety
/// `code` is mapped code of this process that no thread executes yet.
unsafe fn redirect_loads(code: &[(usize, usize)], thunks: usize) -> Result<(usize, Stopped)> {
    // Found first, while other threads still run: the scan is most of the
    // time, and reading code does not fault (a mod does not take read access
    // from code that is to run). Each load is checked again before it is
    // written, so one a mod overwrote meanwhile is left alone, as if the
    // scan had come after it.
    let mut sites = Vec::new();
    for &(start, len) in code {
        // SAFETY: mapped code (the caller's promise), readable.
        unsafe { find_loads(start, len, &mut sites) };
    }
    // SAFETY: the closure reads and writes only the loads found in `code`
    // (made writable), and allocates, logs and locks nothing.
    unsafe {
        crate::freeze::write_code(code, || {
            sites.iter().filter(|&&at| rewrite_load(at, thunks)).count()
        })
    }
}

/// Warns, once, if the title's static TLS has an index other than 0
/// (`index`) and the engine's template, slot 0, reaches the word VISE checks
/// there: the mod menu VISE (`vise_core.dll` 0.6.0) takes slot 0's block
/// for the title's, and runs its script ticks only where that word is not
/// 0xffffffff. Reads only the engine's own headers and template.
fn warn_of_vise_slot0(index: u32) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if index == 0 {
        return;
    }
    ONCE.call_once(|| {
        let Some(Slot0Template { size, word: Some(word) }) = engine_slot0_template() else {
            return;
        };
        tracing::warn!(
            title_tls_index = index,
            engine_tls_template = format_args!("{size:#x}"),
            offset = format_args!("{VISE_SLOT0_THREAD_ID_OFFSET:#x}"),
            word = format_args!("{word:#x}"),
            "static TLS: the mod menu VISE reads TLS slot 0 as the title's block, but slot 0 \
             is the engine's, whose template reaches the word VISE checks; VISE's script \
             ticks may not run with this build"
        );
    });
}

/// An exe's static TLS template as VISE reads it in slot 0: its size, and
/// its first value of the word VISE checks if the template covers it.
#[derive(Debug, PartialEq, Eq)]
struct Slot0Template {
    size: u64,
    word: Option<u32>,
}

/// [`Slot0Template`] of a template of `raw` (its data) followed by
/// `zero_fill` zero bytes.
fn slot0_template(raw: &[u8], zero_fill: u32) -> Slot0Template {
    let size = raw.len() as u64 + u64::from(zero_fill);
    let at = VISE_SLOT0_THREAD_ID_OFFSET;
    let word = (size >= (at + 4) as u64).then(|| {
        u32::from_le_bytes(std::array::from_fn(|i| raw.get(at + i).copied().unwrap_or(0)))
    });
    Slot0Template { size, word }
}

/// The RVA of the TLS directory of the PE32+ image whose headers are
/// `headers`, and the image's size; `None` if it has no TLS directory.
fn tls_directory(headers: &[u8]) -> Option<(usize, usize)> {
    let opt = optional_header_offset(headers)?;
    let magic = headers.get(opt..opt.checked_add(2)?)?;
    if u16::from_le_bytes([magic[0], magic[1]]) != PE32_PLUS {
        return None;
    }
    let size_of_image = read_u32(headers, opt.checked_add(OPT_SIZE_OF_IMAGE)?)? as usize;
    let at = data_directory_offset(headers, TLS_DIRECTORY)?;
    let (rva, size) = (read_u32(headers, at)? as usize, read_u32(headers, at.checked_add(4)?)?);
    let inside = rva.checked_add(TLS64_SIZE)? <= size_of_image;
    (rva != 0 && size != 0 && inside).then_some((rva, size_of_image))
}

/// [`Slot0Template`] of this process's exe (the engine, TLS index 0), read
/// from its mapped TLS directory; `None` if it has none.
fn engine_slot0_template() -> Option<Slot0Template> {
    // SAFETY: a null name asks for the exe's own module; its handle is its
    // base.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    if base == 0 {
        return None;
    }
    // SAFETY: the exe's headers are mapped, a page at least (its section
    // alignment), and read-only.
    let headers = unsafe { std::slice::from_raw_parts(base as *const u8, 4096) };
    let (rva, size_of_image) = tls_directory(headers)?;
    // SAFETY: the directory lies in the mapped exe (checked above).
    let dir = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, TLS64_SIZE) };
    let start = read_u64(dir, TLS64_START)? as usize;
    let end = read_u64(dir, TLS64_END)? as usize;
    if start < base || end < start || end > base + size_of_image {
        return None;
    }
    // SAFETY: the template's data lies in the mapped exe (checked above), at
    // its relocated addresses.
    let raw = unsafe { std::slice::from_raw_parts(start as *const u8, end - start) };
    Some(slot0_template(raw, read_u32(dir, TLS64_ZERO_FILL)?))
}

/// The register `c` loads if it is `mov r64, gs:[0x58]` (not `rsp`).
fn load_reg(c: &[u8; LOAD_LEN]) -> Option<usize> {
    let rex = c[1];
    let reg = usize::from((c[3] >> 3) & 7) | if rex & 4 != 0 { 8 } else { 0 };
    // shortcut: a byte match, not a decode. In the title all
    // 53,246 hits are instruction starts and none is missed (checked
    // against a full disassembly); decode .text if a title shows one.
    (c[0] == 0x65
        && (rex == 0x48 || rex == 0x4C)
        && c[2] == 0x8B
        && c[3] & 0xC7 == 0x04
        && c[4..] == [0x25, 0x58, 0, 0, 0]
        && reg != 4)
        .then_some(reg)
}

/// Appends the address of each `mov r64, gs:[0x58]` in the `len` bytes at
/// `start` to `sites`: from the start, a match is skipped whole, anything
/// else by a byte.
///
/// # Safety
/// The bytes are readable. Another thread may write them meanwhile.
unsafe fn find_loads(start: usize, len: usize, sites: &mut Vec<usize>) {
    let code = start as *const u8;
    // SAFETY (all reads): inside the `len` readable bytes; volatile, as a
    // mod's thread may write the code meanwhile.
    let byte = |i: usize| unsafe { code.add(i).read_volatile() };
    let mut i = 0;
    while i + LOAD_LEN <= len {
        if byte(i) == 0x65 && load_reg(&std::array::from_fn(|k| byte(i + k))).is_some() {
            sites.push(start + i);
            i += LOAD_LEN;
        } else {
            i += 1;
        }
    }
}

/// Rewrites the load at `at` as `call thunks[r]; nop4` if it still is one;
/// says if it did. `thunks` must be within 2 GiB of `at`.
///
/// # Safety
/// The 9 bytes at `at` are writable, and no other thread uses them.
unsafe fn rewrite_load(at: usize, thunks: usize) -> bool {
    let site = at as *mut [u8; LOAD_LEN];
    // SAFETY: the caller's promise.
    let Some(reg) = load_reg(&unsafe { site.read_unaligned() }) else {
        return false;
    };
    let rel = (thunks + reg * THUNK_SIZE) as i64 - (at + 5) as i64;
    let mut call = [0xE8, 0, 0, 0, 0, 0x0F, 0x1F, 0x40, 0x00];
    call[1..5].copy_from_slice(&(rel as i32).to_le_bytes());
    // SAFETY: the caller's promise.
    unsafe { site.write_unaligned(call) };
    true
}

/// Fills `block` with one thunk per register: `mov r, gs:[0x58];
/// lea r, [r + index * 8]; ret` (flags untouched, like the load it replaces).
fn thunks(block: *mut u8, index: u32) -> Result<usize> {
    let disp = (index * 8).to_le_bytes();
    for reg in 0..16u8 {
        let (r, low) = (reg >> 3, reg & 7);
        let mut code = vec![0x65, 0x48 | r << 2, 0x8B, low << 3 | 4, 0x25, 0x58, 0, 0, 0];
        code.extend([0x48 | r << 2 | r, 0x8D, 0x80 | low << 3 | low]);
        if low == 4 {
            code.push(0x24); // SIB: [r12 + disp32]
        }
        code.extend(disp);
        code.push(0xC3);
        // SAFETY: `block` holds 16 thunks and is still writable.
        unsafe {
            std::ptr::copy_nonoverlapping(
                code.as_ptr(),
                block.add(usize::from(reg) * THUNK_SIZE),
                code.len(),
            )
        };
    }
    let mut old = 0;
    // SAFETY: `block` is our allocation of one page.
    if unsafe { VirtualProtect(block as _, 4096, PAGE_EXECUTE_READ, &mut old) } == 0 {
        bail!(
            "VirtualProtect(TLS thunks) failed: {}",
            std::io::Error::last_os_error()
        );
    }
    // The block now contains executable code; flush it before the first call.
    unsafe {
        FlushInstructionCache(GetCurrentProcess(), block as _, 4096);
    }
    Ok(block as usize)
}

/// One writable page within `rel32` reach of `[base, base + size)`. Leaked:
/// title code calls into it for the life of the process (these thunks, and
/// the blocks of `crate::detour`).
pub(crate) fn near(base: usize, size: usize) -> Result<*mut u8> {
    near_block(base, size, 4096)
}

/// `len` writable, zeroed bytes within `rel32` reach of `[base, base +
/// size)`, leaked like [`near`]'s page.
pub(crate) fn near_block(base: usize, size: usize, len: usize) -> Result<*mut u8> {
    const GRANULE: usize = 0x1_0000;
    // The search spans 1 GiB each side, so every call site stays in reach.
    if size >= 1 << 30 {
        bail!("image too large for a page of ours within rel32 reach");
    }
    let above = (base + size).next_multiple_of(GRANULE);
    for k in 0..(1usize << 14) {
        for hint in [
            base.checked_sub(len.next_multiple_of(GRANULE) + k * GRANULE),
            Some(above + k * GRANULE),
        ] {
            let Some(hint) = hint else { continue };
            // SAFETY: a fresh allocation at a free address, or null.
            let p = unsafe {
                VirtualAlloc(
                    hint as *const c_void,
                    len,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            if !p.is_null() {
                return Ok(p.cast());
            }
        }
    }
    bail!("no free page near the image")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A template of `len` bytes of data, `fill` at VISE's word if they
    /// cover it, then `zero_fill` zeros.
    fn template(len: usize, fill: u32, zero_fill: u32) -> Slot0Template {
        let mut raw = vec![0xAB; len];
        let at = VISE_SLOT0_THREAD_ID_OFFSET;
        if let Some(word) = raw.get_mut(at..at + 4) {
            word.copy_from_slice(&fill.to_le_bytes());
        }
        slot0_template(&raw, zero_fill)
    }

    #[test]
    fn vise_reads_the_word_only_where_the_template_covers_it() {
        let at = VISE_SLOT0_THREAD_ID_OFFSET;
        // Short of the word, or ending at its start: past the end.
        let short = |size: u64| Slot0Template { size, word: None };
        assert_eq!(template(0x142C, u32::MAX, 0), short(0x142C));
        assert_eq!(template(at, u32::MAX, 0), short(at as u64));
        assert_eq!(template(at + 3, u32::MAX, 0).word, None);
        // Covering it: its value, 0xffffffff or another.
        let covered = |size: u64, word: u32| Slot0Template { size, word: Some(word) };
        assert_eq!(template(0x14F4, u32::MAX, 0), covered(0x14F4, u32::MAX));
        assert_eq!(template(at + 4, 0x1234, 0), covered(at as u64 + 4, 0x1234));
        // The zero fill counts toward the size and reads as zeros, also for
        // a word half in the data.
        assert_eq!(template(0x1000, u32::MAX, 0x500), covered(0x1500, 0));
        assert_eq!(template(at + 2, 0, 2).word, Some(0xABAB));
        assert_eq!(template(0x1000, 0, 0x457).word, None);
    }

    #[test]
    fn the_tls_directory_is_found_in_pe32_plus_headers() {
        let mut headers = vec![0u8; 0x400];
        let opt = 0x80 + 24;
        headers[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        headers[opt..opt + 2].copy_from_slice(&PE32_PLUS.to_le_bytes());
        headers[opt + OPT_SIZE_OF_IMAGE..][..4].copy_from_slice(&0x10_0000u32.to_le_bytes());
        headers[opt + 108..][..4].copy_from_slice(&16u32.to_le_bytes());
        let tls = opt + 112 + TLS_DIRECTORY * 8;
        assert_eq!(tls_directory(&headers), None);
        headers[tls..tls + 4].copy_from_slice(&0x5_0000u32.to_le_bytes());
        headers[tls + 4..tls + 8].copy_from_slice(&0x28u32.to_le_bytes());
        assert_eq!(tls_directory(&headers), Some((0x5_0000, 0x10_0000)));
        // A directory past the image's end, or no directory 9: none.
        headers[tls..tls + 4].copy_from_slice(&(0x10_0000u32 - 0x27).to_le_bytes());
        assert_eq!(tls_directory(&headers), None);
        headers[tls..tls + 4].copy_from_slice(&0x5_0000u32.to_le_bytes());
        headers[opt + 108..][..4].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(tls_directory(&headers), None);
        headers[opt + 108..][..4].copy_from_slice(&16u32.to_le_bytes());
        headers[opt] = 0x0B;
        headers[opt + 1] = 0x01;
        assert_eq!(tls_directory(&headers), None);
    }

    /// The test exe has static TLS (the standard library's), read as the
    /// engine's is.
    #[test]
    fn this_exe_has_a_template() {
        assert!(engine_slot0_template().is_some_and(|t| t.size > 0));
    }

    /// The byte loop `redirect` used before the loads were found first and
    /// written with every other thread stopped: the reference for what is
    /// rewritten, and how.
    fn old_patch(code: &mut [u8], at: usize, thunks: usize) -> usize {
        let mut count = 0;
        let mut i = 0;
        while i + LOAD_LEN <= code.len() {
            let c = &code[i..i + LOAD_LEN];
            let rex = c[1];
            let reg = usize::from((c[3] >> 3) & 7) | if rex & 4 != 0 { 8 } else { 0 };
            if c[0] == 0x65
                && (rex == 0x48 || rex == 0x4C)
                && c[2] == 0x8B
                && c[3] & 0xC7 == 0x04
                && c[4..] == [0x25, 0x58, 0, 0, 0]
                && reg != 4
            {
                let rel = (thunks + reg * THUNK_SIZE) as i64 - (at + i + 5) as i64;
                code[i] = 0xE8;
                code[i + 1..i + 5].copy_from_slice(&(rel as i32).to_le_bytes());
                code[i + 5..i + 9].copy_from_slice(&[0x0F, 0x1F, 0x40, 0x00]);
                count += 1;
                i += LOAD_LEN;
            } else {
                i += 1;
            }
        }
        count
    }

    /// Code full of loads, loads that just miss (other REX, ModRM, `rsp`,
    /// displacement), loads that overlap, and one cut by the end.
    fn code_with_loads(seed: u64, len: usize) -> Vec<u8> {
        let mut state = seed;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as u8
        };
        let mut code = Vec::with_capacity(len + 32);
        while code.len() < len {
            let pick = next();
            let reg = next() & 7;
            let rex = [0x48, 0x4C, 0x49, 0x4D][usize::from(next() & 3)];
            let modrm = [0x04, 0x44, 0x05, 0x84][usize::from(next() & 3)] | reg << 3;
            let disp = [0x58, 0x58, 0x58, 0x60][usize::from(next() & 3)];
            let load = [0x65, rex, 0x8B, modrm, 0x25, disp, 0, 0, 0];
            match pick % 8 {
                0..=2 => code.extend(load),
                3 => code.extend(&load[..usize::from(next() % 9)]),
                4 => code.extend([0x65, 0x65, 0x48, 0x8B, 0x04 | reg << 3, 0x25, 0x58, 0, 0, 0]),
                _ => code.push(next()),
            }
        }
        code.truncate(len - 4);
        code.extend([0x65, 0x48, 0x8B, 0x04]);
        code
    }

    /// The loads found, checked again and written are the old loop's, and
    /// become the same bytes.
    #[test]
    fn the_loads_rewritten_are_the_old_loops() {
        for seed in 0..16 {
            let mut old = code_with_loads(seed, 1 << 16);
            let mut new = old.clone();
            let thunks = 0x7000_0000;
            let at = old.as_ptr() as usize;
            let old_count = old_patch(&mut old, at, at + thunks);
            let start = new.as_mut_ptr() as usize;
            let mut sites = Vec::new();
            // SAFETY: the bytes of `new`, which no other thread uses.
            unsafe { find_loads(start, new.len(), &mut sites) };
            // SAFETY: as above, and every site lies inside `new`.
            let written = sites.iter().filter(|&&at| unsafe { rewrite_load(at, start + thunks) });
            assert_eq!(written.count(), old_count, "seed {seed}");
            assert!(old_count > 1000, "seed {seed}: {old_count}");
            assert!(old == new, "seed {seed}: other bytes");
            // A load overwritten meanwhile is left as it is.
            let mut again = code_with_loads(seed, 1 << 16);
            let at = again.as_mut_ptr() as usize;
            let mut sites = Vec::new();
            // SAFETY: as above, for `again`.
            unsafe { find_loads(at, again.len(), &mut sites) };
            let first = sites[0] - at;
            again[first + 5] = 0x60; // now `gs:[0x60]`
            // SAFETY: as above.
            assert!(!unsafe { rewrite_load(sites[0], at + thunks) });
        }
    }
}

/// `redirect` while the mod menu VISE hooks the title: on a mapped image
/// (this test exe, prepared like a title: static TLS of its own), a thread
/// keeps hooking the code as VISE does (make a byte's page writable, the
/// work of a hook, write the byte, put the old protection back) while
/// `redirect` runs, round after round. A write into the code that faults,
/// ours or the mod's, is counted, and its page made writable so the write
/// goes on: a race fails the test instead of ending the process.
#[cfg(test)]
mod vise_race {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, FreeLibrary};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
    };
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryExW;
    use windows_sys::Win32::System::Memory::{
        MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect,
        VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;

    use super::{LOAD_LEN, SCN_MEM_EXECUTE, find_loads, redirect};

    const PAGE: usize = 4096;
    const ROUNDS: usize = 24;

    /// The code being watched (start, end).
    static WATCHED: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
    /// Writes into it that faulted: by the mod's thread, and by any other.
    static MOD_FAULTS: AtomicUsize = AtomicUsize::new(0);
    static OUR_FAULTS: AtomicUsize = AtomicUsize::new(0);
    static MOD_THREAD: AtomicU32 = AtomicU32::new(0);
    /// Odd while the mod hooks [`TARGETS`]; [`IDLE`] is the even value it
    /// last saw once it stopped touching the code.
    static ARMED: AtomicUsize = AtomicUsize::new(0);
    static IDLE: AtomicUsize = AtomicUsize::new(0);
    static STOP: AtomicBool = AtomicBool::new(false);
    static HOOKS: AtomicUsize = AtomicUsize::new(0);
    static TARGETS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes a valid record.
        let record = unsafe { &*(*info).ExceptionRecord };
        let at = record.ExceptionInformation[1];
        let watched = WATCHED[0].load(SeqCst)..WATCHED[1].load(SeqCst);
        if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION
            || record.NumberParameters < 2
            || record.ExceptionInformation[0] != 1
            || !watched.contains(&at)
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: a plain query.
        if unsafe { GetCurrentThreadId() } == MOD_THREAD.load(SeqCst) {
            MOD_FAULTS.fetch_add(1, SeqCst);
        } else {
            OUR_FAULTS.fetch_add(1, SeqCst);
        }
        let mut old = 0;
        // SAFETY: a page of the mapped test image.
        unsafe { VirtualProtect(at as *const c_void, 1, PAGE_EXECUTE_READWRITE, &mut old) };
        EXCEPTION_CONTINUE_EXECUTION
    }

    /// The mod's thread: hooks one target after another while armed.
    fn hook_like_vise() {
        // SAFETY: a plain query.
        MOD_THREAD.store(unsafe { GetCurrentThreadId() }, SeqCst);
        let (mut targets, mut armed_as, mut i) = (Vec::new(), 0, 0usize);
        while !STOP.load(SeqCst) {
            let armed = ARMED.load(SeqCst);
            if armed.is_multiple_of(2) {
                IDLE.store(armed, SeqCst);
                std::thread::yield_now();
                continue;
            }
            if armed != armed_as {
                targets = TARGETS.lock().unwrap().clone();
                armed_as = armed;
            }
            let Some(&at) = targets.get(i % targets.len().max(1)) else { continue };
            i = i.wrapping_add(7);
            let at = at as *mut u8;
            let mut old = 0;
            // SAFETY: a byte of the mapped test image's code, outside every
            // TLS load; the image stays mapped while armed.
            unsafe {
                assert_ne!(VirtualProtect(at.cast(), 1, PAGE_EXECUTE_READWRITE, &mut old), 0);
                for _ in 0..200 {
                    std::hint::spin_loop(); // the hook's own work (a trampoline)
                }
                at.write_volatile(at.read_volatile());
                VirtualProtect(at.cast(), 1, old, &mut old);
            }
            HOOKS.fetch_add(1, SeqCst);
        }
    }

    /// One byte outside every load in each page of `code` that holds one.
    fn targets(code: &[(usize, usize)], sites: &[usize]) -> Vec<usize> {
        let in_load = |b: usize| {
            let k = sites.partition_point(|&s| s <= b);
            k > 0 && b < sites[k - 1] + LOAD_LEN
        };
        let mut pages: Vec<usize> = sites.iter().map(|s| s & !(PAGE - 1)).collect();
        pages.dedup();
        pages
            .into_iter()
            .filter_map(|page| {
                let (start, len) = code.iter().find(|(s, l)| (*s..s + l).contains(&page.max(*s)))?;
                (page.max(*start)..(page + PAGE).min(start + len)).find(|&b| !in_load(b))
            })
            .collect()
    }

    fn protection(at: usize) -> u32 {
        // SAFETY: zeroed is a valid MEMORY_BASIC_INFORMATION.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query of our own address space.
        assert_ne!(unsafe { VirtualQuery(at as _, &mut info, size_of_val(&info)) }, 0);
        info.Protect
    }

    #[test]
    fn loads_are_redirected_while_a_mod_hooks_the_code() {
        let exe = std::env::current_exe().unwrap();
        let prepared = crate::prepare(&std::fs::read(&exe).unwrap()).unwrap();
        let dir = std::env::temp_dir().join("vicity-loader-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(prepared.file_name());
        crate::windows::write_if_changed(&path, &prepared.bytes).unwrap();
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();

        // SAFETY: counts and mends only faults in the watched code.
        let handler = unsafe { AddVectoredExceptionHandler(1, Some(on_fault)) };
        assert!(!handler.is_null());
        let vise = std::thread::spawn(hook_like_vise);
        let (mut loads, mut overlapping, mut left, mut moved, mut writable) = (0, 0, 0, 0, 0);
        let (mut unparked, mut late, mut unrestored, mut held) = (0, 0, 0, Duration::ZERO);
        for round in 0..ROUNDS {
            // SAFETY: the prepared copy has no entry point and no imports:
            // mapping it runs none of its code.
            let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0) };
            assert!(!module.is_null(), "{}", std::io::Error::last_os_error());
            let base = module as usize;
            let code: Vec<(usize, usize)> = prepared
                .info
                .sections
                .iter()
                .filter(|s| s.characteristics & SCN_MEM_EXECUTE != 0)
                .map(|s| (base + s.rva as usize, s.virtual_size as usize))
                .collect();
            let mut sites = Vec::new();
            for &(start, len) in &code {
                // SAFETY: the mapped image's code.
                unsafe { find_loads(start, len, &mut sites) };
            }
            assert!(sites.len() > 10, "round {round}: {} loads", sites.len());
            let targets = targets(&code, &sites);
            // SAFETY: readable code of the mapped image.
            let bytes: Vec<u8> = targets.iter().map(|&t| unsafe { (t as *const u8).read() }).collect();
            *TARGETS.lock().unwrap() = targets.clone();
            let end = code.iter().map(|(s, l)| s + l).max().unwrap();
            WATCHED[1].store(end, SeqCst);
            WATCHED[0].store(code[0].0, SeqCst);

            // The mod hooks; `redirect` runs in the midst of it.
            let hooks = HOOKS.load(SeqCst);
            ARMED.fetch_add(1, SeqCst);
            while HOOKS.load(SeqCst) < hooks + 50 {
                std::thread::yield_now();
            }
            let before = HOOKS.load(SeqCst);
            // SAFETY: just mapped, none of its code runs.
            let (patched, stopped) = unsafe { redirect(base, &prepared.info) }.unwrap();
            unparked += stopped.unparked;
            late += stopped.late;
            unrestored += stopped.unrestored;
            held = held.max(stopped.held);
            overlapping += HOOKS.load(SeqCst) - before;
            let armed = ARMED.fetch_add(1, SeqCst) + 1;
            while IDLE.load(SeqCst) != armed {
                std::thread::yield_now();
            }

            loads += patched;
            assert_eq!(patched, sites.len(), "round {round}");
            let mut rest = Vec::new();
            for &(start, len) in &code {
                // SAFETY: as above.
                unsafe { find_loads(start, len, &mut rest) };
            }
            left += rest.len();
            // SAFETY: as above.
            moved += targets.iter().zip(&bytes).filter(|(t, b)| unsafe { *(**t as *const u8) } != **b).count();
            for &(start, len) in &code {
                writable += (start..start + len)
                    .step_by(PAGE)
                    .filter(|&page| protection(page) != PAGE_EXECUTE_READ)
                    .count();
            }
            WATCHED[0].store(0, SeqCst);
            WATCHED[1].store(0, SeqCst);
            // SAFETY: none of its code ran, and nothing of it is used again.
            unsafe { FreeLibrary(module) };
        }
        STOP.store(true, SeqCst);
        vise.join().unwrap();
        // SAFETY: the handler added above.
        unsafe { RemoveVectoredExceptionHandler(handler) };
        // Kept only if another run of this exe has it mapped.
        let _ = std::fs::remove_file(&path);

        let (ours, mods) = (OUR_FAULTS.load(SeqCst), MOD_FAULTS.load(SeqCst));
        let summary = format!(
            "{ROUNDS} rounds, {loads} loads rewritten, {overlapping} hooks while redirecting: \
             {ours} faults of ours, {mods} of the mod's, {left} loads left, {moved} hooked \
             bytes changed, {writable} code pages left with another protection; threads \
             {unparked} not seen parked, {late} late, {unrestored} regions not put back, \
             held at most {held:?}"
        );
        eprintln!("vise race: {summary}");
        assert!(overlapping > 0, "the mod never hooked while redirecting: {summary}");
        assert_eq!((ours, mods, left, moved, writable), (0, 0, 0, 0, 0), "{summary}");
        assert_eq!((unparked, unrestored), (0, 0), "{summary}");
    }
}
