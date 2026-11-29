//! Fingerprints the shader translator, so that cached translations
//! (`src/shader_cache.rs`) last until the translator itself changes and not
//! only until the next build of anything.

use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn main() {
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let crates = here.join("..");
    let root = crates.join("..");
    // The translator, what it is built from, and the form entries are kept in.
    let mut all = vec![
        crates.join("victory-shader/Cargo.toml"),
        here.join("src/shader_cache.rs"),
        root.join("Cargo.lock"),
        root.join("rust-toolchain.toml"),
    ];
    let source = crates.join("victory-shader/src");
    println!("cargo:rerun-if-changed={}", source.display());
    files(&source, &mut all);
    all.sort();
    let mut hash = blake3::Hasher::new();
    for path in &all {
        println!("cargo:rerun-if-changed={}", path.display());
        // Names and line endings as they are in every checkout.
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let bytes: Vec<u8> = std::fs::read(path).unwrap_or_default().into_iter().filter(|&b| b != 13).collect();
        hash.update(name.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=VICTORY_TRANSLATOR={}", hash.finalize().to_hex());
    traced_hw(&here);
}

/// The traced estimate's hardware traces (`src/ambient/traced_hw.hlsl`):
/// inline ray queries need shader model 6.5, which only DXC compiles. The
/// Windows SDK's `dxc.exe` (or `VICTORY_DXC`) compiles it into the output
/// directory; without one the file is empty and the engine runs that part
/// without its traces (it says so).
fn traced_hw(here: &Path) {
    let source = here.join("src/ambient/traced_hw.hlsl");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed={}", here.join("src/ambient/traced_common.hlsl").display());
    println!("cargo:rerun-if-env-changed=VICTORY_DXC");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default()).join("traced_hw.cso");
    let made = dxc().is_some_and(|dxc| {
        let run = std::process::Command::new(&dxc)
            .args(["-nologo", "-T", "cs_6_5", "-E", "trace", "-HV", "2018", "-O3", "-Fo"])
            .arg(&out)
            .arg(&source)
            .output();
        match run {
            Ok(o) if o.status.success() => true,
            Ok(o) => {
                println!(
                    "cargo:warning=traced_hw.hlsl did not compile with {}: {}",
                    dxc.display(),
                    String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or_default()
                );
                false
            }
            Err(e) => {
                println!("cargo:warning=traced_hw.hlsl: cannot run {}: {e}", dxc.display());
                false
            }
        }
    });
    if !made {
        let _ = std::fs::write(&out, []);
    }
}

/// `VICTORY_DXC`, else the newest Windows SDK's x64 `dxc.exe`.
fn dxc() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("VICTORY_DXC") {
        return Some(p.into());
    }
    let kits = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&kits)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path().join(r"x64\dxc.exe"))
        .filter(|p| p.exists())
        .collect();
    found.sort();
    found.pop()
}
