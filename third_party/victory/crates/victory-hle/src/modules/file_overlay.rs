//! Game files seen with some bytes, or the whole file, replaced, while the files on disk stay as
//! they are. Off unless set:
//!
//! * `VICTORY_FILE_OVERLAY=<file>@<offset>=<bytes file>;...`: when the title reads a range of
//!   `<file>` (a path relative to the game folder, e.g. `data.rpf`) that meets
//!   `<offset>..<offset + size of the bytes file>`, those bytes come from the bytes file. The
//!   offset is decimal or `0x` hex. Reads through DirectStorage (`dstorage`, how the title reads
//!   its archives) and `ReadFile` see it.
//! * `VICTORY_FILE_REPLACE=<file>=<host file>;...`: the title opening `<file>` (relative to the
//!   game folder) opens the host file instead, for every call that takes a path (`files`).
//!
//! The launcher's PC key icons use both: the icons' stream of `data.rpf` and the controls
//! screen's `data/ttdb/ui/platform.ttpf`, made from the player's own copy (no patched copy of the
//! 460 MB archive). A path is matched on a mounted virtual drive only (`G:\data.rpf`,
//! `G:\.\data\ttdb\ui\platform.ttpf`), case-insensitively, `/` or `\` alike.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

/// Replacement bytes at one offset of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    pub offset: u64,
    pub bytes: Arc<[u8]>,
}

/// Every patch of one file.
#[derive(Debug, PartialEq, Eq)]
pub struct Overlay {
    /// The file, as [`normalize`] writes it.
    pub name: String,
    pub patches: Vec<Patch>,
}

impl Overlay {
    /// Puts the patches' bytes into `buf`, which holds the file's bytes from `offset` on. Returns
    /// how many bytes were replaced.
    pub fn apply(&self, offset: u64, buf: &mut [u8]) -> usize {
        let end = offset.saturating_add(buf.len() as u64);
        let mut done = 0;
        for p in &self.patches {
            let p_end = p.offset.saturating_add(p.bytes.len() as u64);
            let (from, to) = (offset.max(p.offset), end.min(p_end));
            if from >= to {
                continue;
            }
            let n = (to - from) as usize;
            let at = (from - offset) as usize;
            let src = (from - p.offset) as usize;
            buf[at..at + n].copy_from_slice(&p.bytes[src..src + n]);
            done += n;
        }
        done
    }
}

/// A relative path as compared: lower case, `\` between parts, no `.` parts, no leading `\`.
pub fn normalize(path: &str) -> String {
    path.split(['\\', '/'])
        .filter(|p| !p.is_empty() && *p != ".")
        .collect::<Vec<_>>()
        .join("\\")
        .to_lowercase()
}

/// The part of a title path after its drive (`G:\.\data.rpf` -> `data.rpf`), when it has one.
pub fn after_drive(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\").unwrap_or(path);
    let b = rest.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return None;
    }
    Some(normalize(&rest[2..]))
}

fn split_entries(text: &str) -> impl Iterator<Item = &str> {
    text.split(';').map(str::trim).filter(|e| !e.is_empty())
}

/// `VICTORY_FILE_OVERLAY`'s entries: file, offset, bytes file.
pub fn parse_overlays(text: &str) -> Result<Vec<(String, u64, PathBuf)>, String> {
    split_entries(text)
        .map(|entry| {
            let (target, bytes) = entry
                .split_once('=')
                .ok_or_else(|| format!("{entry}: expected <file>@<offset>=<bytes file>"))?;
            let (file, offset) = target
                .rsplit_once('@')
                .ok_or_else(|| format!("{entry}: no @<offset>"))?;
            let offset = offset.trim();
            let offset = match offset
                .strip_prefix("0x")
                .or_else(|| offset.strip_prefix("0X"))
            {
                Some(hex) => u64::from_str_radix(hex, 16),
                None => offset.parse(),
            }
            .map_err(|e| format!("{entry}: offset {offset}: {e}"))?;
            let (file, bytes) = (normalize(file.trim()), bytes.trim().trim_matches('"'));
            if file.is_empty() || bytes.is_empty() {
                return Err(format!("{entry}: an empty file name"));
            }
            Ok((file, offset, PathBuf::from(bytes)))
        })
        .collect()
}

/// `VICTORY_FILE_REPLACE`'s entries: file, host file.
pub fn parse_replacements(text: &str) -> Result<Vec<(String, PathBuf)>, String> {
    split_entries(text)
        .map(|entry| {
            let (file, host) = entry
                .split_once('=')
                .ok_or_else(|| format!("{entry}: expected <file>=<host file>"))?;
            let (file, host) = (normalize(file.trim()), host.trim().trim_matches('"'));
            if file.is_empty() || host.is_empty() {
                return Err(format!("{entry}: an empty file name"));
            }
            Ok((file, PathBuf::from(host)))
        })
        .collect()
}

/// The overlays, grouped by file, with their bytes read.
pub fn load_overlays(entries: Vec<(String, u64, PathBuf)>) -> Vec<Arc<Overlay>> {
    let mut out: Vec<Overlay> = Vec::new();
    for (file, offset, path) in entries {
        match std::fs::read(&path) {
            Ok(bytes) => {
                tracing::info!(file, offset = format_args!("{offset:#x}"), len = bytes.len(), path = %path.display(), "file overlay");
                let patch = Patch {
                    offset,
                    bytes: bytes.into(),
                };
                match out.iter_mut().find(|o| o.name == file) {
                    Some(o) => o.patches.push(patch),
                    None => out.push(Overlay {
                        name: file,
                        patches: vec![patch],
                    }),
                }
            }
            Err(error) => {
                tracing::warn!(file, path = %path.display(), %error, "file overlay: its bytes could not be read; left out")
            }
        }
    }
    out.into_iter().map(Arc::new).collect()
}

static OVERLAYS: LazyLock<Vec<Arc<Overlay>>> = LazyLock::new(|| {
    let Ok(text) = std::env::var("VICTORY_FILE_OVERLAY") else {
        return Vec::new();
    };
    match parse_overlays(&text) {
        Ok(entries) => load_overlays(entries),
        Err(why) => {
            tracing::warn!("VICTORY_FILE_OVERLAY: {why}; no overlay");
            Vec::new()
        }
    }
});

static REPLACEMENTS: LazyLock<Vec<(String, Vec<u16>)>> = LazyLock::new(|| {
    let Ok(text) = std::env::var("VICTORY_FILE_REPLACE") else {
        return Vec::new();
    };
    match parse_replacements(&text) {
        Ok(entries) => entries
            .into_iter()
            .filter_map(|(file, host)| {
                if !host.is_file() {
                    tracing::warn!(file, host = %host.display(), "VICTORY_FILE_REPLACE: no such file; left out");
                    return None;
                }
                tracing::info!(file, host = %host.display(), "file replaced");
                Some((file, host.as_os_str().encode_wide_nul()))
            })
            .collect(),
        Err(why) => {
            tracing::warn!("VICTORY_FILE_REPLACE: {why}; nothing replaced");
            Vec::new()
        }
    }
});

trait WideNul {
    fn encode_wide_nul(&self) -> Vec<u16>;
}

impl WideNul for std::ffi::OsStr {
    fn encode_wide_nul(&self) -> Vec<u16> {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            self.encode_wide().chain([0]).collect()
        }
        #[cfg(not(windows))]
        {
            self.to_string_lossy().encode_utf16().chain([0]).collect()
        }
    }
}

/// The overlay of the title's file `path` (a path on a virtual drive), if one is set.
pub fn overlay_for(path: &str) -> Option<Arc<Overlay>> {
    if OVERLAYS.is_empty() {
        return None;
    }
    let rel = after_drive(path)?;
    OVERLAYS.iter().find(|o| o.name == rel).cloned()
}

/// The host file (NUL-terminated) the title's `path` (without its NUL, on a virtual drive) is
/// replaced by, if one is set.
pub fn replacement_for(path: &[u16]) -> Option<Vec<u16>> {
    if REPLACEMENTS.is_empty() {
        return None;
    }
    let rel = after_drive(&String::from_utf16_lossy(path))?;
    let (file, host) = REPLACEMENTS.iter().find(|(f, _)| *f == rel)?;
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        tracing::info!(file, "file replaced: the title opened it");
    }
    Some(host.clone())
}

// `ReadFile` on handles the title opened to an overlaid file.

/// A handle to an overlaid file, with the file's identity when it was opened (a handle closed and
/// given again to another file is not the same file).
struct Tracked {
    handle: usize,
    identity: (u32, u64),
    overlay: Arc<Overlay>,
}

static TRACKED: Mutex<Vec<Tracked>> = Mutex::new(Vec::new());
static ANY_TRACKED: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
fn identity(handle: usize) -> Option<(u32, u64)> {
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a plain query; a bad handle fails.
    if unsafe { GetFileInformationByHandle(handle as _, &mut info) } == 0 {
        return None;
    }
    Some((
        info.dwVolumeSerialNumber,
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

/// The title opened `path` and got `handle`: kept when the file is overlaid.
#[cfg(windows)]
pub fn opened(handle: usize, path: &str) {
    if handle == 0 || handle == usize::MAX {
        return;
    }
    let Some(overlay) = overlay_for(path) else {
        return;
    };
    let Some(identity) = identity(handle) else {
        return;
    };
    let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
    tracked.retain(|t| t.handle != handle);
    tracked.push(Tracked {
        handle,
        identity,
        overlay,
    });
    ANY_TRACKED.store(true, Ordering::Relaxed);
}

/// Before a `ReadFile` of `handle`: the overlay and the file offset the read starts at, when the
/// handle is one of an overlaid file. `overlapped`: the call's OVERLAPPED (its offset), or null
/// (the file pointer's position).
#[cfg(windows)]
pub fn before_read(
    handle: usize,
    overlapped: *const core::ffi::c_void,
) -> Option<(Arc<Overlay>, u64)> {
    if !ANY_TRACKED.load(Ordering::Relaxed) {
        return None;
    }
    let overlay = {
        let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
        let at = tracked.iter().position(|t| t.handle == handle)?;
        if identity(handle) != Some(tracked[at].identity) {
            tracked.swap_remove(at);
            return None;
        }
        Arc::clone(&tracked[at].overlay)
    };
    let offset = if overlapped.is_null() {
        use windows_sys::Win32::Storage::FileSystem::{FILE_CURRENT, SetFilePointerEx};
        let mut pos = 0i64;
        // SAFETY: a move of 0 only reads the position.
        if unsafe { SetFilePointerEx(handle as _, 0, &mut pos, FILE_CURRENT) } == 0 {
            return None;
        }
        pos as u64
    } else {
        // SAFETY: OVERLAPPED: Internal, InternalHigh, then Offset and OffsetHigh.
        unsafe {
            let p = overlapped.cast::<u8>();
            u64::from(p.add(16).cast::<u32>().read_unaligned())
                | (u64::from(p.add(20).cast::<u32>().read_unaligned()) << 32)
        }
    };
    Some((overlay, offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlay(patches: &[(u64, &[u8])]) -> Overlay {
        Overlay {
            name: "data.rpf".into(),
            patches: patches
                .iter()
                .map(|(o, b)| Patch {
                    offset: *o,
                    bytes: (*b).into(),
                })
                .collect(),
        }
    }

    #[test]
    fn reads_that_meet_a_patch_get_its_bytes_and_no_others() {
        let o = overlay(&[(10, b"ABCD")]);
        let file: Vec<u8> = (0..32).collect();
        // Every read of the file, each start and length, against the file patched on disk.
        let mut patched = file.clone();
        patched[10..14].copy_from_slice(b"ABCD");
        for start in 0..32 {
            for len in 0..=(32 - start) {
                let mut buf = file[start..start + len].to_vec();
                let n = o.apply(start as u64, &mut buf);
                assert_eq!(buf, patched[start..start + len], "{start}+{len}");
                let meets = (start..start + len)
                    .filter(|i| (10..14).contains(i))
                    .count();
                assert_eq!(n, meets);
            }
        }
    }

    #[test]
    fn several_patches_of_one_file_all_apply() {
        let o = overlay(&[(2, b"xy"), (6, b"z")]);
        let mut buf = vec![b'.'; 8];
        assert_eq!(o.apply(0, &mut buf), 3);
        assert_eq!(&buf, b"..xy..z.");
        let mut far = vec![0u8; 4];
        assert_eq!(o.apply(u64::MAX - 2, &mut far), 0);
    }

    #[test]
    fn entries_are_read_with_hex_or_decimal_offsets() {
        let e = parse_overlays(
            r" data.rpf@0x117d7000=C:\icons\data.rpf.overlay ; Sub/X.bin@42=D:\b.bin;",
        )
        .unwrap();
        assert_eq!(
            e[0],
            (
                "data.rpf".into(),
                0x117d_7000,
                PathBuf::from(r"C:\icons\data.rpf.overlay")
            )
        );
        assert_eq!(e[1], (r"sub\x.bin".into(), 42, PathBuf::from(r"D:\b.bin")));
        assert!(parse_overlays("data.rpf=C:\\x").is_err());
        assert!(parse_overlays("data.rpf@zz=C:\\x").is_err());
        let r = parse_replacements(r"data/ttdb/ui/platform.ttpf=C:\icons\platform.ttpf").unwrap();
        assert_eq!(
            r[0],
            (
                r"data\ttdb\ui\platform.ttpf".into(),
                PathBuf::from(r"C:\icons\platform.ttpf")
            )
        );
    }

    #[test]
    fn title_paths_are_matched_after_their_drive() {
        assert_eq!(after_drive(r"G:\data.rpf").as_deref(), Some("data.rpf"));
        assert_eq!(
            after_drive(r"G:\.\data\ttdb\UI\platform.ttpf").as_deref(),
            Some(r"data\ttdb\ui\platform.ttpf")
        );
        assert_eq!(after_drive(r"\\?\g:/data.rpf").as_deref(), Some("data.rpf"));
        assert_eq!(after_drive(r"data.rpf"), None);
    }

    #[test]
    fn missing_bytes_files_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("a.bin");
        std::fs::write(&good, b"hi").unwrap();
        let all = load_overlays(vec![
            ("data.rpf".into(), 4, good.clone()),
            ("data.rpf".into(), 9, dir.path().join("missing.bin")),
            ("data.rpf".into(), 20, good),
        ]);
        assert_eq!(all.len(), 1);
        assert_eq!(
            all[0].patches.iter().map(|p| p.offset).collect::<Vec<_>>(),
            [4, 20]
        );
    }

    /// The overlay against a copy of the archive patched on disk (`rpf_patch.py`'s): every
    /// range around the patch, and spot ranges elsewhere, read the same. Run by hand with
    /// `VICTORY_OVERLAY_CHECK=<original>;<patched copy>;<VICTORY_FILE_OVERLAY entry>`.
    #[test]
    #[ignore = "needs the game's data.rpf and a patched copy"]
    fn the_overlay_reads_as_a_patched_copy() {
        use std::io::{Read, Seek, SeekFrom};
        let spec = std::env::var("VICTORY_OVERLAY_CHECK").expect("VICTORY_OVERLAY_CHECK");
        let mut parts = spec.splitn(3, ';');
        let (orig, patched, entry) = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        let o = &load_overlays(parse_overlays(entry).unwrap())[0];
        let (mut a, mut b) = (
            std::fs::File::open(orig).unwrap(),
            std::fs::File::open(patched).unwrap(),
        );
        let size = a.metadata().unwrap().len();
        assert_eq!(size, b.metadata().unwrap().len());
        let p = &o.patches[0];
        let (start, end) = (p.offset, p.offset + p.bytes.len() as u64);
        let mut ranges: Vec<(u64, usize)> = vec![
            (start, p.bytes.len()),
            (start - 4096, 8192),
            (end - 100, 4096),
            (start - 1, 2),
            (end - 1, 2),
            (start & !0xFFFF, 0x4_0000),
            (0, 65536),
            (size - 65536, 65536),
        ];
        for i in 0..64u64 {
            ranges.push((i * (size / 64), 300_000));
        }
        let mut checked = 0;
        for (at, len) in ranges {
            let len = len.min((size - at) as usize);
            let (mut x, mut y) = (vec![0u8; len], vec![0u8; len]);
            a.seek(SeekFrom::Start(at)).unwrap();
            a.read_exact(&mut x).unwrap();
            b.seek(SeekFrom::Start(at)).unwrap();
            b.read_exact(&mut y).unwrap();
            o.apply(at, &mut x);
            assert!(x == y, "range {at:#x}+{len:#x} differs");
            checked += len;
        }
        eprintln!("{checked} bytes in ranges read the same through the overlay");
    }
}
