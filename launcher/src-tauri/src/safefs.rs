//! The file-system calls of Saves' Compare, Back up and Add (`savesafe`). Every change those make is one of
//! the three functions marked CHANGE here, and nothing else in the launcher calls them:
//!
//! - [`create_dir_new`]: a new folder where nothing is (`CreateDirectoryW`).
//! - [`create_file_new`]: a new file where nothing is (`CREATE_NEW`), written, flushed and read back through its
//!   own handle.
//! - [`move_dir_no_replace`]: a folder moved through a handle to it, never onto an existing name.
//!
//! Nothing is deleted, replaced or written in place. Paths are opened without following links
//! (`FILE_FLAG_OPEN_REPARSE_POINT`): a reparse point (a junction, a symbolic link or any other kind) anywhere on a
//! path read or written here is refused ([`Fail::Linked`]). Every folder from the volume's root down to the one
//! worked in is held open without delete sharing ([`pin`]) for as long as the work goes on, so none of them can be
//! renamed, removed or swapped for a link meanwhile.

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf, Prefix};

/// Why a call refused.
#[derive(Debug)]
pub enum Fail {
    /// A reparse point (junction, symbolic link, ...) on the path.
    Linked(PathBuf),
    /// A file with more names than the rule allows (a hard link).
    HardLinked(PathBuf),
    /// The name is taken.
    Exists(PathBuf),
    /// Larger than the limit the caller gave: not read.
    TooBig(PathBuf),
    /// Not what was checked or written (or not a folder/file where one was expected).
    Changed(PathBuf),
    /// The path is not a plain absolute one (`.`, `..`, a stream, a relative path).
    BadPath(PathBuf),
    Io(PathBuf, io::Error),
    /// Test only: an interruption at this call.
    #[cfg(test)]
    Cut,
}

impl Fail {
    pub fn not_found(&self) -> bool {
        matches!(self, Fail::Io(_, e) if e.kind() == io::ErrorKind::NotFound)
    }
}

pub type F<T> = Result<T, Fail>;

/// What a handle says of its file or folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub attrs: u32,
    pub links: u32,
    pub size: u64,
    pub volume: u32,
    pub index: u64,
}

const ATTR_READONLY: u32 = 0x1;
const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE: u32 = 0x400;

impl Info {
    pub fn dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }
    pub fn reparse(&self) -> bool {
        self.attrs & ATTR_REPARSE != 0
    }
    pub fn readonly(&self) -> bool {
        self.attrs & ATTR_READONLY != 0
    }
}

/// An open folder or file, checked not to be a reparse point.
pub struct Handle {
    pub file: File,
    pub info: Info,
    pub path: PathBuf,
}

/// The folders of a path held open (see the module's note); released when dropped.
pub struct Pin(#[allow(dead_code)] Vec<Handle>);

thread_local! {
    static LOOKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` (which only reads) with every folder and file it opens shared for writing and deleting too: a look at
/// the saves while the game may run never stops the game from writing or tidying them. What is read so may change
/// meanwhile; whatever changes the saves reads them again without this.
pub fn looking<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            LOOKING.with(|l| l.set(self.0));
        }
    }
    let _reset = Reset(LOOKING.with(|l| l.replace(true)));
    f()
}

fn is_looking() -> bool {
    LOOKING.with(|l| l.get())
}

/// `p` as an absolute path of plain names only, in the `\\?\` form (no reinterpretation, no length limit).
fn plain(p: &Path) -> F<Vec<u16>> {
    let bad = || Fail::BadPath(p.to_path_buf());
    let mut out = String::new();
    let mut rooted = false;
    for c in p.components() {
        match c {
            Component::Prefix(pre) => match pre.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    out = format!(r"\\?\{}:", d as char);
                }
                Prefix::UNC(s, h) | Prefix::VerbatimUNC(s, h) => {
                    out = format!(
                        r"\\?\UNC\{}\{}",
                        s.to_str().ok_or_else(bad)?,
                        h.to_str().ok_or_else(bad)?
                    );
                }
                _ => return Err(bad()),
            },
            Component::RootDir => rooted = true,
            Component::Normal(n) => {
                let n = n.to_str().ok_or_else(bad)?;
                if n.contains(':') || n.contains('/') || n.is_empty() {
                    return Err(bad());
                }
                out.push('\\');
                out.push_str(n);
            }
            Component::CurDir | Component::ParentDir => return Err(bad()),
        }
    }
    if out.is_empty() || !rooted {
        return Err(bad());
    }
    Ok(out.encode_utf16().chain(std::iter::once(0)).collect())
}

/// The names of `p` from below its root, each as a whole path (`D:\a`, `D:\a\b`, ...).
fn prefixes(p: &Path) -> F<Vec<PathBuf>> {
    plain(p)?;
    let mut acc = PathBuf::new();
    let mut out = Vec::new();
    for c in p.components() {
        acc.push(c.as_os_str());
        if matches!(c, Component::Normal(_)) {
            out.push(acc.clone());
        }
    }
    Ok(out)
}

/// Every folder of `dir` from below the volume's root to `dir` itself held open, each checked to be a folder and no
/// reparse point.
pub fn pin(dir: &Path) -> F<Pin> {
    let mut held = Vec::new();
    for p in prefixes(dir)? {
        held.push(open_dir(&p, false)?);
    }
    Ok(Pin(held))
}

/// `pin` of `base` (already pinned by the caller) extended by the relative folders `rel`.
pub fn pin_under(base: &Path, rel: &[&str]) -> F<Pin> {
    let mut held = Vec::new();
    let mut p = base.to_path_buf();
    for r in rel {
        p.push(r);
        held.push(open_dir(&p, false)?);
    }
    Ok(Pin(held))
}

/// The entries of the folder `dir` (pinned by the caller): name and whether a folder. A reparse point among them
/// is refused.
pub fn list(dir: &Path) -> F<Vec<(String, bool)>> {
    let io = |e| Fail::Io(dir.to_path_buf(), e);
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).map_err(io)? {
        let e = e.map_err(io)?;
        let path = e.path();
        let m = e.metadata().map_err(|e| Fail::Io(path.clone(), e))?;
        let attrs = attrs_of(&m);
        if attrs & ATTR_REPARSE != 0 {
            return Err(Fail::Linked(path));
        }
        let name = e
            .file_name()
            .into_string()
            .map_err(|_| Fail::BadPath(path.clone()))?;
        // (A name Windows would read as another: the folder listed would not be the one opened by it.)
        if name.ends_with('.') || name.ends_with(' ') {
            return Err(Fail::BadPath(path));
        }
        out.push((name, attrs & ATTR_DIRECTORY != 0));
    }
    out.sort();
    Ok(out)
}

/// The first `n` bytes of the file `p` (all of it when shorter; its folders pinned by the caller), read with
/// writers shut out (within `looking`, shared with all), and what its handle says. A reparse point or folder there is
/// refused.
pub fn read_head(p: &Path, n: u64) -> F<(Vec<u8>, Info)> {
    let share = if is_looking() {
        imp::SHARE_ALL
    } else {
        imp::SHARE_READ
    };
    let f = imp::open(p, imp::READ, share, imp::OPEN_EXISTING, 0)?;
    let info = imp::info(&f, p)?;
    if info.reparse() {
        return Err(Fail::Linked(p.to_path_buf()));
    }
    if info.dir() {
        return Err(Fail::Changed(p.to_path_buf()));
    }
    let mut data = Vec::new();
    (&f).take(n)
        .read_to_end(&mut data)
        .map_err(|e| Fail::Io(p.to_path_buf(), e))?;
    Ok((data, info))
}

/// The bytes of the file `p` (its folders pinned by the caller), read with writers shut out, and what its handle
/// says. A reparse point or folder there is refused.
pub fn read_file(p: &Path, max: u64) -> F<(Vec<u8>, Info)> {
    let share = if is_looking() {
        imp::SHARE_ALL
    } else {
        imp::SHARE_READ
    };
    let (data, h) = read_open(p, max, share)?;
    Ok((data, h.info))
}

/// The file `p` (its folders pinned by the caller) opened and held, not read yet: until the handle is dropped nobody
/// writes, renames or removes it (it is shared for reading only). A reparse point or folder there is refused.
pub fn hold_open(p: &Path) -> F<Handle> {
    let f = imp::open(p, imp::READ, imp::SHARE_READ, imp::OPEN_EXISTING, 0)?;
    let info = imp::info(&f, p)?;
    if info.reparse() {
        return Err(Fail::Linked(p.to_path_buf()));
    }
    if info.dir() {
        return Err(Fail::Changed(p.to_path_buf()));
    }
    Ok(Handle {
        file: f,
        info,
        path: p.to_path_buf(),
    })
}

/// The bytes of the held file `h` from its start, given to `each` a piece of at most 1 MiB at a time (never the
/// whole file at once); refused unless they are exactly its size.
pub fn stream(h: &Handle, each: &mut dyn FnMut(&[u8])) -> F<()> {
    let io = |e| Fail::Io(h.path.clone(), e);
    let mut f = &h.file;
    f.rewind().map_err(io)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > h.info.size {
            return Err(Fail::Changed(h.path.clone()));
        }
        each(&buf[..n]);
    }
    if total != h.info.size {
        return Err(Fail::Changed(h.path.clone()));
    }
    Ok(())
}

/// The bytes of the held file `h` (at most `max`: larger is refused before anything is read).
pub fn read_held(h: &Handle, max: u64) -> F<Vec<u8>> {
    if h.info.size > max {
        return Err(Fail::TooBig(h.path.clone()));
    }
    let mut data = Vec::with_capacity(h.info.size as usize);
    stream(h, &mut |b| data.extend_from_slice(b))?;
    Ok(data)
}

fn read_open(p: &Path, max: u64, share: u32) -> F<(Vec<u8>, Handle)> {
    let f = imp::open(p, imp::READ, share, imp::OPEN_EXISTING, 0)?;
    let info = imp::info(&f, p)?;
    if info.reparse() {
        return Err(Fail::Linked(p.to_path_buf()));
    }
    if info.dir() {
        return Err(Fail::Changed(p.to_path_buf()));
    }
    if info.size > max {
        return Err(Fail::TooBig(p.to_path_buf()));
    }
    let mut data = Vec::with_capacity(info.size as usize);
    (&f).take(max + 1)
        .read_to_end(&mut data)
        .map_err(|e| Fail::Io(p.to_path_buf(), e))?;
    if data.len() as u64 != info.size {
        return Err(Fail::Changed(p.to_path_buf()));
    }
    Ok((
        data,
        Handle {
            file: f,
            info,
            path: p.to_path_buf(),
        },
    ))
}

/// The named data streams of the file or folder `p` (`:name:$DATA`), its own data aside. A copy would leave them
/// out, so what has any is refused where it matters.
pub fn named_streams(p: &Path) -> F<Vec<String>> {
    imp::streams(p)
}

/// The name of the file `p` and all its names (hard links, itself among them), each as the volume knows it
/// without the drive (`\Users\...\0`; long names, whatever path reached it).
pub fn link_names(p: &Path) -> F<(String, Vec<String>)> {
    let f = imp::open(p, imp::HOLD, imp::SHARE_ALL, imp::OPEN_EXISTING, 0)?;
    if imp::info(&f, p)?.reparse() {
        return Err(Fail::Linked(p.to_path_buf()));
    }
    Ok((imp::final_name(&f, p)?, imp::link_names(p)?))
}

/// Opens the existing folder `p` without following a link; `delete`: with delete access (for a move). Shares
/// reading and writing but not deleting: while it is open nobody renames or removes it (within `looking`, deleting
/// is shared too).
pub fn open_dir(p: &Path, delete: bool) -> F<Handle> {
    let access = imp::HOLD | if delete { imp::DELETE } else { 0 };
    let share = if is_looking() && !delete {
        imp::SHARE_ALL
    } else {
        imp::SHARE_READ_WRITE
    };
    let file = imp::open(p, access, share, imp::OPEN_EXISTING, 0)?;
    let info = imp::info(&file, p)?;
    if info.reparse() {
        return Err(Fail::Linked(p.to_path_buf()));
    }
    if !info.dir() {
        return Err(Fail::Changed(p.to_path_buf()));
    }
    Ok(Handle {
        file,
        info,
        path: p.to_path_buf(),
    })
}

/// CHANGE 1 of 3: a new, empty folder at `p` (its parent pinned by the caller), refused when anything is there;
/// held open with delete access.
pub fn create_dir_new(p: &Path) -> F<Handle> {
    cut(false)?;
    imp::create_dir(p)?;
    let h = open_dir(p, true)?;
    if !list(p)?.is_empty() {
        return Err(Fail::Changed(p.to_path_buf()));
    }
    Ok(h)
}

/// CHANGE 2 of 3: a new file at `p` (its folders pinned by the caller) holding `data`, refused when anything is
/// there. Written and flushed through its own handle, opened for nobody else, then read back through it.
pub fn create_file_new(p: &Path, data: &[u8]) -> F<Info> {
    #[cfg_attr(not(test), allow(unused_variables))]
    let torn = cut(true)?;
    let mut f = imp::open(
        p,
        imp::READ | imp::WRITE,
        0,
        imp::CREATE_NEW,
        imp::ATTRIBUTE_NORMAL,
    )?;
    let io = |e| Fail::Io(p.to_path_buf(), e);
    #[cfg(test)]
    if torn {
        f.write_all(&data[..data.len() / 2]).map_err(io)?;
        return Err(Fail::Cut);
    }
    f.write_all(data).map_err(io)?;
    f.sync_all().map_err(io)?;
    let info = imp::info(&f, p)?;
    if info.links != 1 || info.reparse() || info.dir() || info.size != data.len() as u64 {
        return Err(Fail::Changed(p.to_path_buf()));
    }
    f.rewind().map_err(io)?;
    let mut back = Vec::with_capacity(data.len());
    f.read_to_end(&mut back).map_err(io)?;
    if back != data {
        return Err(Fail::Changed(p.to_path_buf()));
    }
    Ok(info)
}

/// CHANGE 3 of 3: the folder `h` (opened with delete access) moved to `to` on the same volume; refused when
/// anything has that name. The handle is the folder checked: what is moved is that folder, wherever its name points.
pub fn move_dir_no_replace(h: &Handle, to: &Path) -> F<()> {
    cut(false)?;
    if !h.info.dir() || h.info.reparse() {
        return Err(Fail::Changed(h.path.clone()));
    }
    // One attempt: when anything holds a file in it (another program, a scanner), the move fails and the caller
    // refuses. It is never tried again without checking everything again.
    imp::rename(&h.file, to)
}

/// A lock by name for the whole Windows session, across processes (a named mutex): taken only when nobody holds it,
/// held until dropped, and let go by Windows when the process holding it ends. Dropped on the thread that took it.
pub struct NamedLock {
    handle: isize,
    _here: std::marker::PhantomData<*const ()>,
}

/// The lock `name` taken now, or None when another holds it (another process, or another thread of this one).
pub fn named_lock(name: &str) -> Option<NamedLock> {
    imp::mutex_take(name).map(|handle| NamedLock {
        handle,
        _here: std::marker::PhantomData,
    })
}

impl Drop for NamedLock {
    fn drop(&mut self) {
        imp::mutex_let_go(self.handle);
    }
}

#[cfg(windows)]
fn attrs_of(m: &std::fs::Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    m.file_attributes()
}
#[cfg(not(windows))]
fn attrs_of(m: &std::fs::Metadata) -> u32 {
    (if m.file_type().is_symlink() {
        ATTR_REPARSE
    } else {
        0
    }) | (if m.is_dir() { ATTR_DIRECTORY } else { 0 })
}

#[cfg(windows)]
mod imp {
    use super::{F, Fail, Info, plain};
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use windows_sys::Win32::Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_HANDLE_EOF, ERROR_MORE_DATA, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem as fs;

    pub const READ: u32 = fs::FILE_GENERIC_READ;
    pub const WRITE: u32 = fs::FILE_GENERIC_WRITE;
    /// A folder held open and what its handle says read. (With listing rights: a handle with attribute rights
    /// alone is not checked against others' sharing, and would stop no rename.)
    pub const HOLD: u32 = fs::FILE_LIST_DIRECTORY | fs::FILE_READ_ATTRIBUTES | fs::SYNCHRONIZE;
    pub const DELETE: u32 = fs::DELETE;
    pub const SHARE_READ: u32 = fs::FILE_SHARE_READ;
    pub const SHARE_READ_WRITE: u32 = fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE;
    pub const SHARE_ALL: u32 = SHARE_READ_WRITE | fs::FILE_SHARE_DELETE;
    pub const OPEN_EXISTING: u32 = fs::OPEN_EXISTING;
    pub const CREATE_NEW: u32 = fs::CREATE_NEW;
    pub const ATTRIBUTE_NORMAL: u32 = fs::FILE_ATTRIBUTE_NORMAL;

    fn exists(e: &io::Error) -> bool {
        matches!(e.raw_os_error(), Some(c) if c as u32 == ERROR_ALREADY_EXISTS || c as u32 == ERROR_FILE_EXISTS)
    }

    pub fn open(p: &Path, access: u32, share: u32, disposition: u32, attrs: u32) -> F<File> {
        let w = plain(p)?;
        // SAFETY: `w` is NUL-terminated; the handle returned is owned by the File made of it.
        let h = unsafe {
            fs::CreateFileW(
                w.as_ptr(),
                access,
                share,
                std::ptr::null(),
                disposition,
                attrs | fs::FILE_FLAG_OPEN_REPARSE_POINT | fs::FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            let e = io::Error::last_os_error();
            return Err(if exists(&e) {
                Fail::Exists(p.to_path_buf())
            } else {
                Fail::Io(p.to_path_buf(), e)
            });
        }
        // SAFETY: a valid handle just opened, owned from here on.
        Ok(unsafe { File::from_raw_handle(h as _) })
    }

    pub fn info(f: &File, p: &Path) -> F<Info> {
        let mut i = fs::BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: a valid handle and a struct of the documented size.
        if unsafe { fs::GetFileInformationByHandle(f.as_raw_handle() as HANDLE, &mut i) } == 0 {
            return Err(Fail::Io(p.to_path_buf(), io::Error::last_os_error()));
        }
        Ok(Info {
            attrs: i.dwFileAttributes,
            links: i.nNumberOfLinks,
            size: (u64::from(i.nFileSizeHigh) << 32) | u64::from(i.nFileSizeLow),
            volume: i.dwVolumeSerialNumber,
            index: (u64::from(i.nFileIndexHigh) << 32) | u64::from(i.nFileIndexLow),
        })
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(attrs: *const core::ffi::c_void, owner: i32, name: *const u16) -> HANDLE;
        fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32;
        fn ReleaseMutex(h: HANDLE) -> i32;
        fn CloseHandle(h: HANDLE) -> i32;
    }

    pub fn mutex_take(name: &str) -> Option<isize> {
        let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `w` is NUL-terminated; the handle is closed below or by `mutex_let_go`.
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, w.as_ptr()) };
        if h.is_null() {
            return None;
        }
        // Taken (0), or taken from a process that ended holding it (0x80).
        // SAFETY: a valid handle.
        match unsafe { WaitForSingleObject(h, 0) } {
            0 | 0x80 => Some(h as isize),
            _ => {
                // SAFETY: a valid handle, not used again.
                unsafe { CloseHandle(h) };
                None
            }
        }
    }

    pub fn mutex_let_go(h: isize) {
        // SAFETY: the handle `mutex_take` gave, held by this thread.
        unsafe {
            ReleaseMutex(h as HANDLE);
            CloseHandle(h as HANDLE);
        }
    }

    pub fn create_dir(p: &Path) -> F<()> {
        let w = plain(p)?;
        // SAFETY: `w` is NUL-terminated.
        if unsafe { fs::CreateDirectoryW(w.as_ptr(), std::ptr::null()) } == 0 {
            let e = io::Error::last_os_error();
            return Err(if exists(&e) {
                Fail::Exists(p.to_path_buf())
            } else {
                Fail::Io(p.to_path_buf(), e)
            });
        }
        Ok(())
    }

    pub fn rename(f: &File, to: &Path) -> F<()> {
        let w = plain(to)?;
        let name_bytes = (w.len() - 1) * 2;
        let head = std::mem::size_of::<fs::FILE_RENAME_INFO>();
        // Room for the struct and the whole name after its first unit (u64s: aligned for the struct).
        let mut buf = vec![0u64; (head + name_bytes).div_ceil(8) + 1];
        let info = buf.as_mut_ptr().cast::<fs::FILE_RENAME_INFO>();
        // SAFETY: `buf` is large enough and aligned; the name is copied within it.
        unsafe {
            (*info).Anonymous.ReplaceIfExists = false;
            (*info).RootDirectory = std::ptr::null_mut();
            (*info).FileNameLength = name_bytes as u32;
            std::ptr::copy_nonoverlapping(
                w.as_ptr(),
                std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
                w.len() - 1,
            );
        }
        // SAFETY: a valid handle and the buffer above with its size.
        let ok = unsafe {
            fs::SetFileInformationByHandle(
                f.as_raw_handle() as HANDLE,
                fs::FileRenameInfo,
                buf.as_ptr().cast(),
                (buf.len() * 8) as u32,
            )
        };
        if ok == 0 {
            let e = io::Error::last_os_error();
            return Err(if exists(&e) {
                Fail::Exists(to.to_path_buf())
            } else {
                Fail::Io(to.to_path_buf(), e)
            });
        }
        Ok(())
    }

    pub fn streams(p: &Path) -> F<Vec<String>> {
        let w = plain(p)?;
        let mut data = fs::WIN32_FIND_STREAM_DATA::default();
        let eof = |e: &io::Error| e.raw_os_error() == Some(ERROR_HANDLE_EOF as i32);
        // SAFETY: `w` is NUL-terminated; `data` is the struct this level fills.
        let h = unsafe {
            fs::FindFirstStreamW(
                w.as_ptr(),
                fs::FindStreamInfoStandard,
                std::ptr::addr_of_mut!(data).cast(),
                0,
            )
        };
        let mut out = Vec::new();
        if h == INVALID_HANDLE_VALUE {
            // (A folder without streams has none at all to list.)
            let e = io::Error::last_os_error();
            return if eof(&e) {
                Ok(out)
            } else {
                Err(Fail::Io(p.to_path_buf(), e))
            };
        }
        let done = loop {
            let n = data
                .cStreamName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(data.cStreamName.len());
            let name = String::from_utf16_lossy(&data.cStreamName[..n]);
            if name != "::$DATA" {
                out.push(name);
            }
            // SAFETY: the search handle opened above and the same struct.
            if unsafe { fs::FindNextStreamW(h, std::ptr::addr_of_mut!(data).cast()) } == 0 {
                let e = io::Error::last_os_error();
                break if eof(&e) {
                    Ok(out)
                } else {
                    Err(Fail::Io(p.to_path_buf(), e))
                };
            }
        };
        // SAFETY: the search handle opened above.
        unsafe { fs::FindClose(h) };
        done
    }

    pub fn final_name(f: &File, p: &Path) -> F<String> {
        let mut buf = vec![0u16; 1024];
        loop {
            // SAFETY: a valid handle; `buf` holds the length passed.
            let n = unsafe {
                fs::GetFinalPathNameByHandleW(
                    f.as_raw_handle() as HANDLE,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    fs::VOLUME_NAME_NONE,
                )
            } as usize;
            if n == 0 {
                return Err(Fail::Io(p.to_path_buf(), io::Error::last_os_error()));
            }
            if n < buf.len() {
                return Ok(String::from_utf16_lossy(&buf[..n]));
            }
            buf = vec![0u16; n + 1];
        }
    }

    pub fn link_names(p: &Path) -> F<Vec<String>> {
        let w = plain(p)?;
        let io = |e| Fail::Io(p.to_path_buf(), e);
        let more = |e: &io::Error| e.raw_os_error() == Some(ERROR_MORE_DATA as i32);
        let mut out = Vec::new();
        let mut buf = vec![0u16; 1024];
        let h = loop {
            let mut len = buf.len() as u32;
            // SAFETY: `w` is NUL-terminated; `buf` holds `len` units.
            let h = unsafe { fs::FindFirstFileNameW(w.as_ptr(), 0, &mut len, buf.as_mut_ptr()) };
            if h != INVALID_HANDLE_VALUE {
                let n = (len as usize).saturating_sub(1).min(buf.len());
                out.push(String::from_utf16_lossy(&buf[..n]));
                break h;
            }
            let e = io::Error::last_os_error();
            if !more(&e) || len as usize <= buf.len() {
                return Err(io(e));
            }
            buf = vec![0u16; len as usize];
        };
        let done = loop {
            let mut len = buf.len() as u32;
            // SAFETY: as above, with the search handle.
            if unsafe { fs::FindNextFileNameW(h, &mut len, buf.as_mut_ptr()) } != 0 {
                let n = (len as usize).saturating_sub(1).min(buf.len());
                out.push(String::from_utf16_lossy(&buf[..n]));
                continue;
            }
            let e = io::Error::last_os_error();
            if more(&e) && len as usize > buf.len() {
                buf = vec![0u16; len as usize];
                continue;
            }
            // The end of the names, or a failure: a name not read must not pass for none.
            break if e.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
                Ok(out)
            } else {
                Err(io(e))
            };
        };
        // SAFETY: the search handle opened above.
        unsafe { fs::FindClose(h) };
        done
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{F, Fail, Info};
    use std::fs::File;
    use std::io;
    use std::path::Path;
    pub const READ: u32 = 1;
    pub const WRITE: u32 = 2;
    pub const HOLD: u32 = 4;
    pub const DELETE: u32 = 8;
    pub const SHARE_READ: u32 = 0;
    pub const SHARE_READ_WRITE: u32 = 0;
    pub const SHARE_ALL: u32 = 0;
    pub const OPEN_EXISTING: u32 = 0;
    pub const CREATE_NEW: u32 = 1;
    pub const ATTRIBUTE_NORMAL: u32 = 0;
    fn no(p: &Path) -> Fail {
        Fail::Io(p.to_path_buf(), io::Error::from(io::ErrorKind::Unsupported))
    }
    pub fn open(p: &Path, _: u32, _: u32, _: u32, _: u32) -> F<File> {
        Err(no(p))
    }
    pub fn info(_: &File, p: &Path) -> F<Info> {
        Err(no(p))
    }
    pub fn mutex_take(_: &str) -> Option<isize> {
        Some(0)
    }

    pub fn mutex_let_go(_: isize) {}

    pub fn create_dir(p: &Path) -> F<()> {
        Err(no(p))
    }
    pub fn rename(_: &File, to: &Path) -> F<()> {
        Err(no(to))
    }
    pub fn final_name(_: &File, p: &Path) -> F<String> {
        Err(no(p))
    }
    pub fn streams(p: &Path) -> F<Vec<String>> {
        Err(no(p))
    }
    pub fn link_names(p: &Path) -> F<Vec<String>> {
        Err(no(p))
    }
}

// ---- interruptions, for the tests: the n-th change of this thread fails before it is made (or, `torn`, a file is
// left half written) ----

#[cfg(test)]
thread_local! {
    static CUT_AT: std::cell::Cell<Option<(u32, bool)>> = const { std::cell::Cell::new(None) };
    static SEEN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Test only: the `n`-th change from now (1-based) fails; `torn`: when it writes a file, half of it is written
/// first. `None`: none fails.
#[cfg(test)]
pub fn cut_at(n: Option<u32>, torn: bool) {
    CUT_AT.with(|c| c.set(n.map(|n| (n, torn))));
    SEEN.with(|s| s.set(0));
}

/// Test only: the changes counted since `cut_at`.
#[cfg(test)]
pub fn changes_seen() -> u32 {
    SEEN.with(|s| s.get())
}

/// Counts a change; fails it when it is the one `cut_at` named. Ok(true): write half the file, then fail.
#[cfg(test)]
fn cut(file: bool) -> F<bool> {
    let n = SEEN.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    match CUT_AT.with(|c| c.get()) {
        Some((at, true)) if at == n && file => Ok(true),
        Some((at, _)) if at == n => Err(Fail::Cut),
        _ => Ok(false),
    }
}

#[cfg(not(test))]
fn cut(_file: bool) -> F<bool> {
    Ok(false)
}
