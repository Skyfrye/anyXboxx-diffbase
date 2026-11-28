//! PC keyboard and mouse icons in place of the game's Xbox controller icons, made from the
//! player's own copy of the game.
//!
//! A Rust port of [neverresetbr/iconicpink-blue](https://github.com/neverresetbr/iconicpink-blue)
//! (commit `2cee0d19`), whose tools are Python: `preparar.py` and `rpf9_garimpo.py` (find the
//! icon movie and the interface fonts in `data.rpf`), `fonte_jogo.py` (text as outlines),
//! `teclas_pc.py` (the 38 drawings), `gfx_build.py` (the drawings into the movie), `rpf_patch.py`
//! (the new movie where the old one was), `controle_pc.py`, `ttpf.py`, `detile.py` and
//! `ttpf_patch.py` (the keyboard and mouse picture of the controls screen). Ported so the
//! launcher makes the icons on a PC without Python; the drawings come out byte for byte as the
//! source project's approved set ([`keys::APPROVED`]).
//!
//! Nothing of the game is in this crate, and the game's files are only read. What [`generate`]
//! makes (derived from the game's font and movies) goes to a folder of the player's own, never
//! to a repository: the replacement bytes of one stream of `data.rpf` (read through VIctory's
//! `VICTORY_FILE_OVERLAY`, so no patched copy of the 460 MB archive is made) and a whole
//! `platform.ttpf` (`VICTORY_FILE_REPLACE`).

pub mod controls;
pub mod font;
pub mod gfx;
pub mod keys;
pub mod pyfmt;
pub mod rpf;
pub mod ttpf;

use std::io::Write;
use std::path::{Path, PathBuf};

/// The movie of the controller icons in `data.rpf`, found by an exported name.
pub const ICONS_TAG: &[u8] = b"platform_xbsx.input_icons.Main_Button_30";
/// The interface font library: the smallest movie holding both typefaces (the Western one).
pub const FONT_TAGS: [&[u8]; 2] = [b"gta_art_deco_bold", b"gta_art_deco_condensed_bold"];
/// The controls screen's pack, relative to the game folder.
pub const PLATFORM_TTPF: &str = "data/ttdb/ui/platform.ttpf";
/// Bumped when what [`generate`] writes changes, so older folders are made again.
pub const VERSION: u32 = 1;

/// The file names [`generate`] writes in its folder.
pub const OVERLAY_FILE: &str = "data.rpf.overlay";
pub const TTPF_FILE: &str = "platform.ttpf";
pub const MANIFEST_FILE: &str = "manifest.txt";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("data.rpf: {0}")]
    Rpf(String),
    #[error(transparent)]
    Gfx(#[from] gfx::GfxError),
    #[error(transparent)]
    Ttpf(#[from] ttpf::TtpfError),
    #[error("controls picture: {0}")]
    Picture(String),
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |e| Error::Io(path.to_path_buf(), e)
}

/// The icon movie and the font library found in `data.rpf`, and where the movie's stream is.
pub struct Found {
    pub icons_offset: usize,
    /// The compressed size of the icon movie's stream (the room the new one must fit in).
    pub icons_used: usize,
    /// The second byte of the stream's zlib header (its compression level).
    pub icons_level: u8,
    pub icons: Vec<u8>,
    pub fonts: Vec<u8>,
}

/// Finds the icon movie and the interface fonts (`preparar.py`).
pub fn find(m: &[u8]) -> Result<Found, Error> {
    let mut icons: Option<(usize, Vec<u8>)> = None;
    let mut fonts: Option<(usize, usize, Vec<u8>)> = None;
    rpf::carve(m, |f| {
        if !rpf::is_gfx(&f.data) {
            return true;
        }
        let Some(raw) = rpf::raw_swf(&f.data) else {
            return true;
        };
        if icons.is_none() && rpf::contains(&raw, ICONS_TAG) {
            icons = Some((f.offset, f.data.clone()));
        }
        if FONT_TAGS.iter().all(|t| rpf::contains(&raw, t)) {
            let better = fonts
                .as_ref()
                .is_none_or(|(len, off, _)| (raw.len(), f.offset) < (*len, *off));
            if better {
                fonts = Some((raw.len(), f.offset, f.data));
            }
        }
        true
    });
    let (icons_offset, icons) =
        icons.ok_or_else(|| Error::Rpf("the controller icons were not found".into()))?;
    let (_, _, fonts) =
        fonts.ok_or_else(|| Error::Rpf("the interface fonts were not found".into()))?;
    let (old, used) = rpf::inflate_at(m, icons_offset, rpf::LIMIT)
        .ok_or_else(|| Error::Rpf("the icons' stream does not inflate".into()))?;
    if old != icons {
        return Err(Error::Rpf("the icons span more than one stream".into()));
    }
    Ok(Found {
        icons_offset,
        icons_used: used,
        icons_level: m[icons_offset + 1],
        icons,
        fonts,
    })
}

/// The replacement bytes of the icons' stream (`rpf_patch.py`): the new movie compressed, then
/// zeros to the old stream's size, so the archive's index stays right.
pub fn overlay_bytes(found: &Found, new_movie: &[u8]) -> Result<Vec<u8>, Error> {
    let level = match found.icons_level {
        0x01 => 1,
        0x5E => 4,
        0x9C => 6,
        _ => 9,
    };
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(level));
    z.write_all(new_movie)
        .map_err(|e| Error::Rpf(e.to_string()))?;
    let mut comp = z.finish().map_err(|e| Error::Rpf(e.to_string()))?;
    if comp.len() > found.icons_used {
        return Err(Error::Rpf(format!(
            "the new icons do not fit: {} bytes compressed, room for {}",
            comp.len(),
            found.icons_used
        )));
    }
    comp.resize(found.icons_used, 0);
    Ok(comp)
}

/// What [`generate`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub dir: PathBuf,
    /// Where in `data.rpf` the overlay goes.
    pub overlay_offset: u64,
    pub overlay: PathBuf,
    /// The controls screen's pack, when the game folder has one.
    pub ttpf: Option<PathBuf>,
    /// Drawings that hash as the approved set (38 when the game's fonts are the expected ones).
    pub approved: usize,
}

impl Made {
    /// `VICTORY_FILE_OVERLAY`'s value: `data.rpf@<offset>=<file>`.
    pub fn overlay_spec(&self) -> String {
        format!(
            "data.rpf@{:#x}={}",
            self.overlay_offset,
            self.overlay.display()
        )
    }

    /// `VICTORY_FILE_REPLACE`'s value, when there is a pack: `<relative path>=<file>`.
    pub fn replace_spec(&self) -> Option<String> {
        self.ttpf
            .as_ref()
            .map(|p| format!("{PLATFORM_TTPF}={}", p.display()))
    }

    /// Reads a folder [`generate`] finished (its manifest is written last).
    pub fn read(dir: &Path) -> Option<Made> {
        let text = std::fs::read_to_string(dir.join(MANIFEST_FILE)).ok()?;
        let field = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix('=').map(str::trim))
        };
        if field("version")?.parse::<u32>().ok()? != VERSION {
            return None;
        }
        let offset = field("overlay_offset")?;
        let overlay_offset = u64::from_str_radix(offset.trim_start_matches("0x"), 16).ok()?;
        let overlay = dir.join(OVERLAY_FILE);
        let ttpf = (field("platform_ttpf")? == "yes").then(|| dir.join(TTPF_FILE));
        if !overlay.is_file() || ttpf.as_ref().is_some_and(|t| !t.is_file()) {
            return None;
        }
        Some(Made {
            dir: dir.to_path_buf(),
            overlay_offset,
            overlay,
            ttpf,
            approved: field("approved")?.parse().ok()?,
        })
    }
}

/// The key of one copy of the game: the size and write time of `data.rpf` and of the pack.
pub fn copy_key(game_dir: &Path) -> Option<String> {
    let stamp = |p: &Path| -> Option<(u64, u64)> {
        let meta = std::fs::metadata(p).ok()?;
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some((meta.len(), mtime))
    };
    let (rs, rt) = stamp(&game_dir.join("data.rpf"))?;
    let ttpf = stamp(&game_dir.join(PLATFORM_TTPF))
        .map_or("none".to_string(), |(s, t)| format!("{s}-{t}"));
    Some(format!("v{VERSION}-{rs}-{rt}-{ttpf}"))
}

/// The folder of this copy's icons under `root`.
pub fn folder_for(root: &Path, game_dir: &Path) -> Option<PathBuf> {
    copy_key(game_dir).map(|k| root.join(k))
}

/// Makes the icons from the game in `game_dir` (only read) into `dir`. `say` hears each step.
pub fn generate(game_dir: &Path, dir: &Path, mut say: impl FnMut(&str)) -> Result<Made, Error> {
    let rpf_path = game_dir.join("data.rpf");
    say("reading data.rpf (read only)");
    let m = std::fs::read(&rpf_path).map_err(io(&rpf_path))?;
    let found = find(&m)?;
    drop(m);
    say(&format!(
        "controller icons at {:#x}, interface fonts found",
        found.icons_offset
    ));
    let fonts = font::load(&found.fonts)
        .ok_or_else(|| Error::Rpf("the font library does not read".into()))?;
    let key = fonts
        .get(keys::FAMILY_KEY)
        .ok_or_else(|| Error::Rpf(format!("no {}", keys::FAMILY_KEY)))?;
    let wide = fonts
        .get(keys::FAMILY_WIDE)
        .ok_or_else(|| Error::Rpf(format!("no {}", keys::FAMILY_WIDE)))?;
    let drawings = keys::designs(keys::Fonts { key, wide });
    let approved = keys::approved_count(&drawings);
    say(&format!(
        "{} drawings, {approved} as the approved set",
        drawings.len()
    ));
    let movie = gfx::build(&found.icons, &drawings, true)?;
    let overlay = overlay_bytes(&found, &movie)?;
    std::fs::create_dir_all(dir).map_err(io(dir))?;
    let manifest = dir.join(MANIFEST_FILE);
    let _ = std::fs::remove_file(&manifest);
    let overlay_path = dir.join(OVERLAY_FILE);
    std::fs::write(&overlay_path, &overlay).map_err(io(&overlay_path))?;
    let ttpf_src = game_dir.join(PLATFORM_TTPF);
    let ttpf = if ttpf_src.is_file() {
        say("drawing the keyboard and mouse for the controls screen");
        let original = std::fs::read(&ttpf_src).map_err(io(&ttpf_src))?;
        let (w, h) = ttpf::texture_size(&original, 0)?;
        if (w, h) != (controls::W as usize, controls::H as usize) {
            return Err(Error::Picture(format!(
                "the controls picture is {w}x{h}, not 1024x512"
            )));
        }
        let rgba =
            controls::raster(&controls::svg(&keys::Fonts { key, wide })).map_err(Error::Picture)?;
        let patched = ttpf::patch(&original, &rgba, w, h, 0)?;
        let out = dir.join(TTPF_FILE);
        std::fs::write(&out, patched).map_err(io(&out))?;
        Some(out)
    } else {
        None
    };
    let text = format!(
        "version={VERSION}\nsource={}\noverlay_offset={:#x}\noverlay_len={}\napproved={approved}\nplatform_ttpf={}\n",
        copy_key(game_dir).unwrap_or_default(),
        found.icons_offset,
        overlay.len(),
        if ttpf.is_some() { "yes" } else { "no" }
    );
    std::fs::write(&manifest, text).map_err(io(&manifest))?;
    say("done");
    Ok(Made {
        dir: dir.to_path_buf(),
        overlay_offset: found.icons_offset as u64,
        overlay: overlay_path,
        ttpf,
        approved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_reads_back_and_a_missing_file_voids_it() {
        let dir = std::env::temp_dir().join(format!("pc-icons-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(OVERLAY_FILE), [0u8; 4]).unwrap();
        std::fs::write(
            dir.join(MANIFEST_FILE),
            format!(
                "version={VERSION}\noverlay_offset=0x117d7000\napproved=38\nplatform_ttpf=no\n"
            ),
        )
        .unwrap();
        let made = Made::read(&dir).unwrap();
        assert_eq!(made.overlay_offset, 0x117d_7000);
        assert!(made.overlay_spec().starts_with("data.rpf@0x117d7000="));
        assert_eq!(made.replace_spec(), None);
        std::fs::write(
            dir.join(MANIFEST_FILE),
            format!("version={VERSION}\noverlay_offset=0x10\napproved=38\nplatform_ttpf=yes\n"),
        )
        .unwrap();
        assert_eq!(Made::read(&dir), None, "the pack is missing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_overlay_is_the_old_streams_size() {
        let found = Found {
            icons_offset: 0,
            icons_used: 400,
            icons_level: 0xDA,
            icons: Vec::new(),
            fonts: Vec::new(),
        };
        let bytes = overlay_bytes(&found, &[7u8; 2000]).unwrap();
        assert_eq!(bytes.len(), 400);
        let (back, _) = rpf::inflate_at(&bytes, 0, bytes.len()).unwrap();
        assert_eq!(back, vec![7u8; 2000]);
        let small = Found {
            icons_used: 5,
            ..found
        };
        assert!(overlay_bytes(&small, &[7u8; 2000]).is_err());
    }
}
