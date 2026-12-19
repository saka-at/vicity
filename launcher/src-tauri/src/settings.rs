//! `vicity.ini`: the settings file `vicity.ps1` reads and writes (one `Key=value` per
//! line, UTF-8 with a byte-order mark, as Windows PowerShell's
//! `Set-Content -Encoding UTF8` writes it). Both launchers share it, so a key
//! this one does not know is kept as it is, in its place.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use crate::i18n::tr;

/// The file's entries in their order.
pub type Entries = Vec<(String, String)>;

fn is_key(k: &str) -> bool {
    !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Reads the file; a missing file is no entries. Lines that are not
/// `Key=value` (the launcher writes none) are dropped, as `vicity.ps1` drops them.
pub fn load(path: &Path) -> io::Result<Entries> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut out: Entries = Vec::new();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if !is_key(k) {
            continue;
        }
        // A key written twice: the last one counts (as `vicity.ps1` reads it).
        if let Some(slot) = out.iter_mut().find(|(ok, _)| ok == k) {
            slot.1 = v.to_owned();
        } else {
            out.push((k.to_owned(), v.to_owned()));
        }
    }
    Ok(out)
}

/// Puts `updates` over the file's entries (new keys at the end) and writes it
/// whole, through a temporary file so a crash never leaves half a file.
pub fn save(path: &Path, updates: &BTreeMap<String, String>) -> io::Result<Entries> {
    let mut entries = load(path)?;
    for (k, v) in updates {
        if !is_key(k) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                tr!("settings.bad_key", key = format!("{k:?}")),
            ));
        }
        // One line per key: a line break in a value would split it in two.
        let v: String = v
            .chars()
            .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
            .collect();
        if let Some(slot) = entries.iter_mut().find(|(ek, _)| ek == k) {
            slot.1 = v;
        } else {
            entries.push((k.clone(), v));
        }
    }
    let mut text = String::from("\u{feff}");
    for (k, v) in &entries {
        text.push_str(k);
        text.push('=');
        text.push_str(v);
        text.push_str("\r\n");
    }
    use io::Write;
    let tmp = path.with_extension(format!(
        "ini.{}.{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let mut file = fs::File::create_new(&tmp)?;
    let saved = file
        .write_all(text.as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    if let Err(e) = saved.and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(tmp);
        return Err(e);
    }
    Ok(entries)
}

/// The one-time changes `vicity.ps1` (Load-Settings) makes to an older install's
/// settings at its first start, as updates to save. ViCity makes them itself
/// when it opens such a file: made later, by the Play run's `vicity.ps1 -NoGui`,
/// they would put back picks made here in the meantime.
pub fn migrate(entries: &Entries) -> BTreeMap<String, String> {
    let get = |k: &str| {
        entries
            .iter()
            .find(|(ek, _)| ek == k)
            .map(|(_, v)| v.as_str())
    };
    let mut up = BTreeMap::new();
    let mut once = get("SmoothOnce").unwrap_or("").to_owned();
    if once != "3" && once != "4" {
        up.insert("Compile".to_owned(), "Smooth".to_owned());
        up.insert("CrashData".to_owned(), "Off".to_owned());
        once = "3".to_owned();
    }
    if once != "4" {
        for (k, v) in [
            ("FrameGen", "Off"),
            ("Upscaler", "Profile"),
            ("UpscaleQuality", "Profile"),
            ("Resolution", "Profile"),
        ] {
            up.insert(k.to_owned(), v.to_owned());
        }
        up.insert("SmoothOnce".to_owned(), "4".to_owned());
    }
    // Global illumination at ultra speckles reflections: not offered, a saved ultra goes to high.
    if get("D_global_illumination_quality") == Some("ultra") {
        up.insert(
            "D_global_illumination_quality".to_owned(),
            "high".to_owned(),
        );
    }
    up
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_order_unknown_keys_and_bom() {
        let dir = std::env::temp_dir().join(format!("vicity-ini-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("vicity.ini");
        fs::write(
            &p,
            "\u{feff}GameDir=D:\\Spiele\\Ä\r\nOddKey=1\r\nnot a line\r\nProfile=Auto\r\n",
        )
        .unwrap();
        let mut up = BTreeMap::new();
        up.insert("Profile".to_owned(), "High end".to_owned());
        up.insert("NewKey".to_owned(), "a\nb".to_owned());
        save(&p, &up).unwrap();
        let bytes = fs::read(&p).unwrap();
        assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
        let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
        assert_eq!(
            text,
            "GameDir=D:\\Spiele\\Ä\r\nOddKey=1\r\nProfile=High end\r\nNewKey=a b\r\n"
        );
        assert!(save(&p, &BTreeMap::from([("bad key".to_owned(), String::new())])).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn migrates_like_vicity_ps1() {
        let e = |s: &[(&str, &str)]| -> Entries {
            s.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert!(migrate(&e(&[("SmoothOnce", "4"), ("Upscaler", "XeSS")])).is_empty());
        let m = migrate(&e(&[
            ("SmoothOnce", "3"),
            ("Upscaler", "XeSS"),
            ("Compile", "Complete"),
        ]));
        assert_eq!(m.get("Upscaler").map(String::as_str), Some("Profile"));
        assert_eq!(m.get("SmoothOnce").map(String::as_str), Some("4"));
        assert!(!m.contains_key("Compile"));
        let m = migrate(&e(&[
            ("SmoothOnce", ""),
            ("D_global_illumination_quality", "ultra"),
        ]));
        assert_eq!(m.get("Compile").map(String::as_str), Some("Smooth"));
        assert_eq!(
            m.get("D_global_illumination_quality").map(String::as_str),
            Some("high")
        );
    }

    #[test]
    fn failed_rename_cleans_temp() {
        let t = crate::fetch::TempDir::new("ini-fail").unwrap();
        let p = t.join("vicity.ini");
        fs::write(&p, "Mods=Off").unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _held = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&p)
                .unwrap();
            assert!(save(&p, &BTreeMap::new()).is_err());
            assert_eq!(fs::read_dir(&t.0).unwrap().count(), 1);
        }
    }
    #[test]
    fn missing_file_is_empty() {
        assert!(
            load(Path::new("Z:\\definitely\\not\\here.ini"))
                .unwrap()
                .is_empty()
        );
    }
}
