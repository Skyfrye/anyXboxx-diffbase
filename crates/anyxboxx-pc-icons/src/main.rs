//! `anyxboxx-pc-icons <game folder> <output folder>`: makes the PC key icons from the game in the
//! game folder (only read) into the output folder, as the launcher does at Play.
//!
//! `anyxboxx-pc-icons --dump <game folder> <folder>`: also writes the steps' outputs there for
//! checks against the Python tools (`svg/botao_NN.svg`, `input_icons.gfx` and
//! `input_icons_full.gfx`, `controls.svg`, `controls.png`). They hold the game's letter shapes:
//! keep them on your PC.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyxboxx_pc_icons as icons;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [flag, game, out] if flag == "--dump" => dump(Path::new(game), Path::new(out)),
        [game, out] => icons::generate(Path::new(game), Path::new(out), |s| println!("{s}"))
            .map(|made| {
                println!("VICTORY_FILE_OVERLAY={}", made.overlay_spec());
                if let Some(r) = made.replace_spec() {
                    println!("VICTORY_FILE_REPLACE={r}");
                }
            })
            .map_err(|e| e.to_string()),
        _ => Err("usage: anyxboxx-pc-icons [--dump] <game folder> <output folder>".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn write(path: PathBuf, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn dump(game: &Path, out: &Path) -> Result<(), String> {
    let m = std::fs::read(game.join("data.rpf")).map_err(|e| e.to_string())?;
    let found = icons::find(&m).map_err(|e| e.to_string())?;
    println!(
        "icons at {:#x}, stream {} bytes",
        found.icons_offset, found.icons_used
    );
    let fonts = icons::font::load(&found.fonts).ok_or("fonts")?;
    let f = icons::keys::Fonts {
        key: &fonts[icons::keys::FAMILY_KEY],
        wide: &fonts[icons::keys::FAMILY_WIDE],
    };
    let drawings = icons::keys::designs(icons::keys::Fonts {
        key: f.key,
        wide: f.wide,
    });
    println!(
        "approved: {}/{}",
        icons::keys::approved_count(&drawings),
        drawings.len()
    );
    std::fs::create_dir_all(out.join("svg")).map_err(|e| e.to_string())?;
    for (n, s) in &drawings {
        write(
            out.join("svg").join(format!("botao_{n:02}.svg")),
            s.as_bytes(),
        )?;
    }
    write(
        out.join("input_icons.gfx"),
        &icons::gfx::build(&found.icons, &drawings, false).map_err(|e| e.to_string())?,
    )?;
    let full = icons::gfx::build(&found.icons, &drawings, true).map_err(|e| e.to_string())?;
    write(out.join("input_icons_full.gfx"), &full)?;
    let overlay = icons::overlay_bytes(&found, &full).map_err(|e| e.to_string())?;
    let compressed = overlay.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    println!(
        "overlay {} bytes ({} compressed)",
        overlay.len(),
        compressed
    );
    write(out.join("data.rpf.overlay"), &overlay)?;
    let svg = icons::controls::svg(&f);
    write(out.join("controls.svg"), svg.as_bytes())?;
    let rgba = icons::controls::raster(&svg)?;
    write(
        out.join("controls.png"),
        &png(icons::controls::W, icons::controls::H, &rgba),
    )?;
    Ok(())
}

/// A plain RGBA PNG (no filters).
fn png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend((body.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(body);
        out.extend(kind);
        out.extend(body);
        out.extend(crc.sum().to_be_bytes());
    }
    let mut raw = Vec::with_capacity(rgba.len() + h as usize);
    for row in rgba.chunks(w as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    let _ = z.write_all(&raw);
    let idat = z.finish().unwrap_or_default();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    out
}
