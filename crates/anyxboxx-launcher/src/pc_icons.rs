//! PC key icons: keyboard and mouse drawings in place of the controller's buttons, made once per
//! copy of the game from the player's own `data.rpf` (`anyxboxx-pc-icons`, a port of
//! neverresetbr/iconicpink-blue) into `%LOCALAPPDATA%\AnyXboxX-diffbase\pc-icons\<copy>`. The game
//! folder is only read; VIctory sees the new bytes through `VICTORY_FILE_OVERLAY` and
//! `VICTORY_FILE_REPLACE`, and the stand-in pad takes the icons' keys (`VICTORY_PAD_KEYS=pc`).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

pub use anyxboxx_pc_icons::Made;

use crate::env::Pair;

pub const FILE_OVERLAY: &str = "VICTORY_FILE_OVERLAY";
pub const FILE_REPLACE: &str = "VICTORY_FILE_REPLACE";
pub const PAD_KEYS: &str = "VICTORY_PAD_KEYS";

/// Where the icons of every copy go: `%LOCALAPPDATA%\AnyXboxX-diffbase\pc-icons`.
pub fn root(local_app_data: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    local_app_data.filter(|v| !v.is_empty()).map(|local| {
        PathBuf::from(local)
            .join(crate::store::APP_DIR)
            .join("pc-icons")
    })
}

fn this_root() -> Option<PathBuf> {
    root(std::env::var_os("LOCALAPPDATA").as_deref())
}

/// This copy's folder under `root`, `None` when the game folder has no `data.rpf`.
pub fn folder(root: &Path, game_dir: &Path) -> Option<PathBuf> {
    anyxboxx_pc_icons::folder_for(root, game_dir)
}

/// The icons made for the game in `game_dir`, when they are there.
pub fn ready(game_dir: &Path) -> Option<Made> {
    ready_in(&this_root()?, game_dir)
}

pub fn ready_in(root: &Path, game_dir: &Path) -> Option<Made> {
    Made::read(&folder(root, game_dir)?)
}

/// The variables that show `made` in game, with the icons' keys on the stand-in pad.
pub fn env_pairs(made: &Made) -> Vec<Pair> {
    let mut pairs = vec![(FILE_OVERLAY.to_string(), made.overlay_spec())];
    if let Some(replace) = made.replace_spec() {
        pairs.push((FILE_REPLACE.to_string(), replace));
    }
    pairs.push((PAD_KEYS.to_string(), "pc".to_string()));
    pairs
}

/// Makes the icons for the game in `game_dir` (seconds: `data.rpf` is read whole).
pub fn make(game_dir: &Path) -> Result<Made, String> {
    let root = this_root().ok_or("LOCALAPPDATA is not set: no folder for the icons")?;
    make_in(&root, game_dir)
}

pub fn make_in(root: &Path, game_dir: &Path) -> Result<Made, String> {
    let dir =
        folder(root, game_dir).ok_or_else(|| format!("no data.rpf in {}", game_dir.display()))?;
    // Older copies' folders (the game updated, or an older generator) are of no more use.
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path != dir && path.join(anyxboxx_pc_icons::MANIFEST_FILE).is_file() {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
    anyxboxx_pc_icons::generate(game_dir, &dir, |_| {}).map_err(|e| e.to_string())
}

/// [`make`] on a thread: its result once done.
pub fn spawn(game_dir: PathBuf) -> Option<Receiver<Result<Made, String>>> {
    let (to, from) = mpsc::channel();
    std::thread::Builder::new()
        .name("pc-icons".into())
        .spawn(move || {
            let _ = to.send(make(&game_dir));
        })
        .ok()?;
    Some(from)
}

/// What the Features card says about the icons.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum State {
    /// Not looked at, or nothing made yet.
    #[default]
    Idle,
    Making,
    Ready(Made),
    /// The last try for this copy failed (the key of the copy, why).
    Failed(String, String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_is_under_the_launchers_data() {
        let r = root(Some(std::ffi::OsStr::new(r"C:\Users\x\AppData\Local"))).unwrap();
        assert_eq!(
            r,
            PathBuf::from(r"C:\Users\x\AppData\Local\AnyXboxX-diffbase\pc-icons")
        );
        assert_eq!(root(Some(std::ffi::OsStr::new(""))), None);
        assert_eq!(root(None), None);
    }

    #[test]
    fn a_copy_without_icons_is_not_ready_and_its_variables_follow_what_was_made() {
        let game = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        assert_eq!(ready_in(root.path(), game.path()), None, "no data.rpf");
        std::fs::write(game.path().join("data.rpf"), b"RPF9").unwrap();
        assert_eq!(ready_in(root.path(), game.path()), None, "nothing made");
        let made = Made {
            dir: root.path().to_path_buf(),
            overlay_offset: 0x117d_7000,
            overlay: PathBuf::from(r"C:\i\data.rpf.overlay"),
            ttpf: Some(PathBuf::from(r"C:\i\platform.ttpf")),
            approved: 38,
        };
        assert_eq!(
            env_pairs(&made),
            vec![
                (
                    FILE_OVERLAY.to_string(),
                    r"data.rpf@0x117d7000=C:\i\data.rpf.overlay".to_string()
                ),
                (
                    FILE_REPLACE.to_string(),
                    r"data/ttdb/ui/platform.ttpf=C:\i\platform.ttpf".to_string()
                ),
                (PAD_KEYS.to_string(), "pc".to_string()),
            ]
        );
    }

    #[test]
    fn making_from_a_folder_that_is_not_the_game_says_why() {
        let game = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(game.path().join("data.rpf"), [0u8; 64]).unwrap();
        let error = make_in(root.path(), game.path()).unwrap_err();
        assert!(error.contains("not found"), "{error}");
    }
}
