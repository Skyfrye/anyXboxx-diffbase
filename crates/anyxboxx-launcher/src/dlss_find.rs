//! Finds NVIDIA's DLSS model (`nvngx_dlss.dll`) and ray reconstruction's (`nvngx_dlssd.dll`)
//! that PC games installed, so DLSS works without the user looking for them: the engine's own
//! folder (`%LOCALAPPDATA%\victory\dlss`), then the usual game folders of every drive (Steam and
//! its other libraries, Epic, the Xbox app, EA, GOG, Ubisoft, Battle.net, a `Games` folder), a few
//! folders deep, and the newest copy of each by its file version. Nothing is copied: VIctory is
//! told where the files are (`tools/Find-Dlss.ps1` does the same from a terminal).

use std::path::{Path, PathBuf};

use crate::features::{DLSS_MODEL_FILE, RR_MODEL_FILE};

/// Folders below a drive's root where games are usually installed.
const GAME_FOLDERS: &[&str] = &[
    r"Program Files (x86)\Steam\steamapps\common",
    r"Program Files\Steam\steamapps\common",
    r"SteamLibrary\steamapps\common",
    r"Steam\steamapps\common",
    r"Games\Steam\steamapps\common",
    r"Program Files\Epic Games",
    r"Epic Games",
    r"Games\Epic Games",
    r"XboxGames",
    r"Program Files\EA Games",
    r"Program Files (x86)\EA Games",
    r"EA Games",
    r"Program Files\Electronic Arts",
    r"GOG Games",
    r"Program Files (x86)\GOG Galaxy\Games",
    r"Program Files (x86)\Ubisoft\Ubisoft Game Launcher\games",
    r"Program Files (x86)\Battle.net",
    r"Games",
];

/// How deep below a game folder a model is looked for (`bin\x64`, `Engine\Binaries\Win64`...).
const DEPTH: usize = 6;

/// The models found: DLSS's and ray reconstruction's, each the newest copy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Models {
    pub dlss: Option<PathBuf>,
    pub rr: Option<PathBuf>,
}

/// The newest DLSS and ray reconstruction models on this computer, if any.
pub fn find_models() -> Models {
    let mut roots: Vec<PathBuf> = Vec::new();
    // The engine's own folder: a model there is the one the exe would take by itself.
    if let Some(dir) =
        crate::features::engine_model_dir(std::env::var_os("LOCALAPPDATA").as_deref())
    {
        roots.push(dir);
    }
    for letter in b'C'..=b'Z' {
        let drive = PathBuf::from(format!("{}:\\", letter as char));
        if !drive.is_dir() {
            continue;
        }
        for folder in GAME_FOLDERS {
            roots.push(drive.join(folder));
        }
        // Steam's other libraries, from its list of them.
        for steam in [r"Program Files (x86)\Steam", r"Program Files\Steam"] {
            let list = drive.join(steam).join(r"steamapps\libraryfolders.vdf");
            if let Ok(text) = std::fs::read_to_string(list) {
                roots.extend(steam_libraries(&text));
            }
        }
    }
    roots.sort();
    roots.dedup();
    let mut found = Vec::new();
    for root in roots.iter().filter(|r| r.is_dir()) {
        walk(root, DEPTH, &mut found);
    }
    newest(found)
}

/// The newest copy of each model among `found`, by file version then size.
fn newest(mut found: Vec<PathBuf>) -> Models {
    found.sort();
    found.dedup();
    let pick = |file: &str| {
        found
            .iter()
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(file)))
            .max_by_key(|path| (version(path), std::fs::metadata(path).map_or(0, |m| m.len())))
            .cloned()
    };
    Models {
        dlss: pick(DLSS_MODEL_FILE),
        rr: pick(RR_MODEL_FILE),
    }
}

/// The `steamapps\common` folder of each library a `libraryfolders.vdf` lists.
fn steam_libraries(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix("\"path\"")?.trim();
            let path = rest.trim_matches('"').replace("\\\\", "\\");
            (!path.is_empty()).then(|| PathBuf::from(path).join(r"steamapps\common"))
        })
        .collect()
}

fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        if kind.is_file() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.eq_ignore_ascii_case(DLSS_MODEL_FILE) || name.eq_ignore_ascii_case(RR_MODEL_FILE) {
                found.push(path);
            }
        } else if kind.is_dir() && !kind.is_symlink() && depth > 0 {
            walk(&path, depth - 1, found);
        }
    }
}

/// The file version of `path` (major, minor, build, revision); zeros if it has none.
#[cfg(windows)]
pub fn version(path: &Path) -> (u16, u16, u16, u16) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    use windows::core::{PCWSTR, w};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated path; the buffer is as large as the system asked for, and the
    // fixed block it points into lives in that buffer.
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
        if size == 0 {
            return (0, 0, 0, 0);
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(PCWSTR(wide.as_ptr()), None, size, data.as_mut_ptr().cast()).is_err() {
            return (0, 0, 0, 0);
        }
        let mut info: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if !VerQueryValueW(data.as_ptr().cast(), w!("\\"), &mut info, &mut len).as_bool()
            || info.is_null()
            || (len as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>()
        {
            return (0, 0, 0, 0);
        }
        let fixed = &*info.cast::<VS_FIXEDFILEINFO>();
        (
            (fixed.dwFileVersionMS >> 16) as u16,
            fixed.dwFileVersionMS as u16,
            (fixed.dwFileVersionLS >> 16) as u16,
            fixed.dwFileVersionLS as u16,
        )
    }
}

#[cfg(not(windows))]
pub fn version(_: &Path) -> (u16, u16, u16, u16) {
    (0, 0, 0, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steams_library_list_gives_each_librarys_common_folder() {
        let text = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"\n\t}\n}\n";
        assert_eq!(
            steam_libraries(text),
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common"),
                PathBuf::from(r"D:\SteamLibrary\steamapps\common")
            ]
        );
    }

    /// On this computer: what the launcher would pick (`cargo test -- --ignored this_computers_model`).
    #[test]
    #[ignore = "searches this computer's drives"]
    fn this_computers_model() {
        let started = std::time::Instant::now();
        let found = find_models();
        eprintln!(
            "found {:?} version {:?}, rr {:?} version {:?} in {:?}",
            found.dlss,
            found.dlss.as_deref().map(version),
            found.rr,
            found.rr.as_deref().map(version),
            started.elapsed()
        );
    }

    #[test]
    fn a_model_is_found_a_few_folders_deep() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join(r"Game\bin\x64");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("nvngx_dlss.dll"), b"x").unwrap();
        let mut found = Vec::new();
        walk(dir.path(), DEPTH, &mut found);
        assert_eq!(found, vec![deep.join("nvngx_dlss.dll")]);
    }

    #[test]
    fn ray_reconstructions_model_is_found_with_dlss() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join(r"One\bin");
        let two = dir.path().join(r"Two");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        std::fs::write(one.join("nvngx_dlss.dll"), b"x").unwrap();
        std::fs::write(two.join("nvngx_dlssd.dll"), b"xx").unwrap();
        std::fs::write(two.join("other.dll"), b"x").unwrap();
        let mut found = Vec::new();
        walk(dir.path(), DEPTH, &mut found);
        assert_eq!(
            newest(found),
            Models {
                dlss: Some(one.join("nvngx_dlss.dll")),
                rr: Some(two.join("nvngx_dlssd.dll")),
            }
        );
        assert_eq!(newest(Vec::new()), Models::default());
    }
}
