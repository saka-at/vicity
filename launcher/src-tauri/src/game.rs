//! The install and the game: where the install is, the title in the game
//! folder, the shader cache, whether the game runs (and ending it). Starting
//! it is `start`.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The install's folder: `VICITY_ROOT`, else the folder of this program or
/// the nearest one above it that has `vicity.ps1` (or `jaxe.ps1`, its name
/// before the rename to ViCity: `names::is_install`); a build run from
/// `launcher\src-tauri\target\...` finds the source tree's `release\`.
pub fn find_root() -> Option<PathBuf> {
    if let Some(r) = std::env::var_os("VICITY_ROOT").map(PathBuf::from) {
        return Some(r);
    }
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent();
    while let Some(d) = dir {
        if crate::names::is_install(d) {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    exe.parent().map(Path::to_path_buf)
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Title {
    pub exe: String,
    pub title_id: String,
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let i = text.find(start)? + start.len();
    let j = text[i..].find(end)? + i;
    Some(text[i..j].trim())
}

/// The title's executable and ID from the folder's `MicrosoftGame.Config`
/// (as `vicity.ps1` Read-TitleInfo reads them).
pub fn read_title(dir: &Path) -> Option<Title> {
    let text = std::fs::read_to_string(dir.join("MicrosoftGame.Config")).ok()?;
    let exe_at = text.find("<Executable")?;
    let exe = between(&text[exe_at..], "Name=\"", "\"")?.to_owned();
    if exe.is_empty() {
        return None;
    }
    let title_id = between(&text, "<TitleId>", "</TitleId>")
        .unwrap_or_default()
        .to_ascii_uppercase();
    Some(Title { exe, title_id })
}

/// The game folder the classic launcher finds by itself when none is saved:
/// the install's parent or the install itself.
pub fn guess_game_dir(root: &Path) -> Option<PathBuf> {
    [root.parent(), Some(root)]
        .into_iter()
        .flatten()
        .find(|d| read_title(d).is_some())
        .map(Path::to_path_buf)
}

/// The release's version as `vicity.ps1` reads it for the shader pack's stamp
/// (`$Version`): 2026.12.09.1 shipped saying .2's files.
pub fn release_version(root: &Path) -> String {
    match version(root).as_str() {
        "" | "2026.12.09.1" => "2026.12.09.2".to_owned(),
        v => v.to_owned(),
    }
}

pub fn version(root: &Path) -> String {
    std::fs::read_to_string(root.join("version.txt"))
        .map(|v| v.trim().to_owned())
        .unwrap_or_default()
}

/// The shared shader cache (`%LOCALAPPDATA%\vicity\cache`, taken over from
/// `%LOCALAPPDATA%\jaxe\cache` by the engine's rule, `renamed`) unless the
/// settings moved it (`CacheDir`).
pub fn cache_dir(setting: &str) -> PathBuf {
    if !setting.trim().is_empty() {
        return PathBuf::from(setting.trim());
    }
    let local = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    crate::renamed::user_item(&local, "cache")
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CacheInfo {
    pub path: String,
    pub bytes: u64,
    pub files: u64,
    /// The pipeline list a finished compile leaves.
    pub has_pipelines: bool,
}

pub fn cache_info(dir: &Path) -> CacheInfo {
    fn walk(d: &Path, bytes: &mut u64, files: &mut u64) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                walk(&e.path(), bytes, files);
            } else if ft.is_file() {
                *files += 1;
                *bytes += e.metadata().map_or(0, |m| m.len());
            }
        }
    }
    let (mut bytes, mut files) = (0, 0);
    walk(dir, &mut bytes, &mut files);
    CacheInfo {
        path: dir.display().to_string(),
        bytes,
        files,
        has_pipelines: dir
            .join("pipelines")
            .join("created-pipelines.bin")
            .is_file(),
    }
}

/// Opens a folder (made first) in Explorer.
pub fn open_folder(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    Command::new("explorer.exe").arg(dir).spawn().map(drop)
}

/// Shows a folder that is there in Explorer (nothing is made: one that is not there is refused).
pub fn show_folder(dir: &Path) -> std::io::Result<()> {
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    Command::new("explorer.exe").arg(dir).spawn().map(drop)
}

/// A message box with OK (for `--play`, which has no window of its own).
#[cfg(windows)]
pub fn message(title: &str, text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};
    use windows::core::HSTRING;
    // SAFETY: two NUL-terminated strings that outlive the call; no owner window.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            &HSTRING::from(title),
            MB_OK | MB_ICONWARNING,
        );
    }
}

#[cfg(not(windows))]
pub fn message(_title: &str, _text: &str) {}

/// The process ids of every running `vicity-engine.exe` (or `jaxe.exe`, an
/// older install's: `names::is_engine_exe`).
#[cfg(windows)]
pub fn game_pids() -> Vec<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut pids = Vec::new();
    // SAFETY: a process snapshot, walked with an entry of the right size, then closed.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return pids;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            if crate::names::is_engine_exe(&String::from_utf16_lossy(&e.szExeFile[..len])) {
                pids.push(e.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    pids
}

#[cfg(not(windows))]
pub fn game_pids() -> Vec<u32> {
    Vec::new()
}

/// Whether `vicity-engine.exe` runs.
pub fn running() -> bool {
    !game_pids().is_empty()
}

/// Ends every `vicity-engine.exe` (a game stuck starting, or with no window) and
/// waits up to 10 seconds for them to go.
#[cfg(windows)]
pub fn end_game() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    for pid in game_pids() {
        // SAFETY: a handle opened for this process only, closed after use.
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) else {
                continue;
            };
            let _ = TerminateProcess(h, 1);
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let _ = WaitForSingleObject(h, left.as_millis() as u32);
            let _ = CloseHandle(h);
        }
    }
}

#[cfg(not(windows))]
pub fn end_game() {}

/// Ends the process `pid` and waits up to 10 seconds for it to go.
#[cfg(windows)]
pub fn end_pid(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };
    // SAFETY: a handle opened for this process only, closed after use.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) else {
            return;
        };
        let _ = TerminateProcess(h, 1);
        let _ = WaitForSingleObject(h, 10_000);
        let _ = CloseHandle(h);
    }
}

#[cfg(not(windows))]
pub fn end_pid(_pid: u32) {}

/// Asks the windows of process `pid` to close, as their close button does (`Process.CloseMainWindow`).
#[cfg(windows)]
pub fn close_windows(pid: u32) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    };
    use windows::core::BOOL;
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let mut owner = 0u32;
        // SAFETY: a window handle EnumWindows gave, and a u32 to fill.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if owner == lp.0 as u32 && IsWindowVisible(hwnd).as_bool() {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        BOOL(1)
    }
    // SAFETY: the callback only reads the handles it is given.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(pid as isize));
    }
}

#[cfg(not(windows))]
pub fn close_windows(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_title() {
        let dir = std::env::temp_dir().join(format!("vicity-title-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("MicrosoftGame.Config"),
            "<Game><ExecutableList><Executable Name=\"game_x.exe\" Id=\"Game\"/></ExecutableList><TitleId> 1a2b3c4d </TitleId></Game>",
        )
        .unwrap();
        assert_eq!(
            read_title(&dir),
            Some(Title {
                exe: "game_x.exe".into(),
                title_id: "1A2B3C4D".into()
            })
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
