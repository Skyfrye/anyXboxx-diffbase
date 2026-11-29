//! NVIDIA DLSS in place of the title's FidelityFX upscaler (`VICTORY_DLSS=1`;
//! off by default).
//!
//! The title's FidelityFX calls reach `victory_hle::modules::fidelityfx`,
//! which makes a DLSS [`Feature`] where the title makes an upscaling
//! context, and records its evaluation where the title dispatches the
//! upscale, with the same textures FidelityFX gets ([`dispatch`]). DLSS runs
//! on the host GPU through NVIDIA's NGX runtime, which the driver installs
//! (`_nvngx.dll`); the DLSS model (`nvngx_dlss.dll`) is the user's
//! (`VICTORY_DLSS_DLL`), never shipped here. Without either, or on a card
//! NGX does not run DLSS on, FidelityFX goes on as before ([`readiness`],
//! [`Feature::new`]).
//!
//! `VICTORY_DLSS_MODE` picks the render scale ([`Mode`], Quality by default);
//! the title is made to render at it (`victory_loader::resolution`).
//! `VICTORY_DLSS_PRESET` picks the model, hinted for every mode before the
//! feature is made ([`Preset`]): by default DLSS 4.5's second-generation
//! transformer (preset M) where the model DLL has it (310.5.0 and later),
//! else the DLL's own pick.
//!
//! `VICTORY_DLSS_RR=1` (with `VICTORY_DLSS=1`; off by default) adds DLSS
//! ray reconstruction ([`Kind::RayReconstruction`], NGX's "DLSS-D" feature),
//! which denoises and upscales at once, at the same place: where the title
//! dispatches its upscaler. Its model is a second DLL of the user's,
//! `nvngx_dlssd.dll` (`VICTORY_DLSS_RR_DLL`, the file or its folder);
//! `VICTORY_DLSS_RR_PRESET` picks its model (D, E or default). It needs
//! guides the upscaler does not: the surfaces' diffuse and specular albedo,
//! normals and roughness. [`rr`] makes them before each evaluation and says
//! which of them are stand-ins. Without the DLL, without NGX's ray
//! reconstruction on this card, or once an evaluation fails, DLSS's super
//! resolution upscales as without the switch.

#[cfg(test)]
mod device_tests;
mod ngx;
pub(crate) mod rr;

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};
use windows::core::Interface;

use crate::external::{READ, WRITE};

/// DLSS's quality modes: the render scale (of the output's width and
/// height) and NGX's `PerfQualityValue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
    /// Antialiasing only, at the output size.
    Dlaa,
}

impl Mode {
    /// `VICTORY_DLSS_MODE`'s values.
    pub fn parse(spec: &str) -> Option<Mode> {
        Some(
            match spec
                .trim()
                .to_ascii_lowercase()
                .replace(['-', '_', ' '], "")
                .as_str()
            {
                "quality" | "q" => Mode::Quality,
                "balanced" | "b" => Mode::Balanced,
                "performance" | "perf" | "p" => Mode::Performance,
                "ultraperformance" | "up" => Mode::UltraPerformance,
                "dlaa" | "native" => Mode::Dlaa,
                _ => return None,
            },
        )
    }

    /// The render scale. The title truncates output x scale, so these give
    /// DLSS's own render sizes at 2560x1440 (1707x960 for Quality; checked
    /// against DLSS's optimal settings on an RTX 5080, `device_tests`).
    pub fn scale(self) -> f32 {
        match self {
            Mode::Quality => 0.667,
            Mode::Balanced => 0.5801,
            Mode::Performance => 0.5,
            Mode::UltraPerformance => 0.3334,
            Mode::Dlaa => 1.0,
        }
    }

    /// `NVSDK_NGX_PerfQuality_Value`.
    fn perf_quality(self) -> i32 {
        match self {
            Mode::Performance => 0,
            Mode::Balanced => 1,
            Mode::Quality => 2,
            Mode::UltraPerformance => 3,
            Mode::Dlaa => 5,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Quality => "Quality",
            Mode::Balanced => "Balanced",
            Mode::Performance => "Performance",
            Mode::UltraPerformance => "Ultra Performance",
            Mode::Dlaa => "DLAA",
        }
    }
}

/// A DLL's file version: major, minor, build, revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub [u16; 4]);

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c, d] = self.0;
        write!(f, "{a}.{b}.{c}.{d}")
    }
}

/// DLSS's render presets, the model that runs
/// (`NVSDK_NGX_DLSS_Hint_Render_Preset`, SDK 310.9.16): the ones it still
/// documents for use. A-D are gone from the SDK, E and F deprecated, G-I, N
/// and O fall back to the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// The DLL's own pick for the mode (from 310.5.0: K for DLAA, Quality
    /// and Balanced, M for Performance, L for Ultra Performance).
    Default,
    /// DLSS 4's transformer, near K: less ghosting, more flicker.
    J,
    /// DLSS 4's transformer.
    K,
    /// DLSS 4.5's second-generation transformer, made for Ultra Performance
    /// at 4K.
    L,
    /// DLSS 4.5's second-generation transformer.
    M,
}

impl Preset {
    /// The first model DLL with presets L and M (DLSS 4.5, SDK 310.5.0).
    pub const SECOND_GENERATION_FROM: Version = Version([310, 5, 0, 0]);

    /// `VICTORY_DLSS_PRESET`'s values: a letter, or `default` for the DLL's
    /// own pick.
    pub fn parse(spec: &str) -> Option<Preset> {
        let spec = spec.trim().to_ascii_lowercase();
        let letter = spec.strip_prefix("preset").unwrap_or(&spec).trim();
        Some(match letter {
            "default" | "dll" | "0" => Preset::Default,
            "j" => Preset::J,
            "k" => Preset::K,
            "l" => Preset::L,
            "m" => Preset::M,
            _ => return None,
        })
    }

    /// The preset for `spec` (`VICTORY_DLSS_PRESET`) and a model DLL of
    /// `version`: when none is asked for, M where the DLL has it, else the
    /// DLL's own pick.
    pub fn pick(spec: Option<&str>, version: Option<Version>) -> Result<Preset, String> {
        match spec.map(str::trim).filter(|s| !s.is_empty()) {
            Some(spec) => Preset::parse(spec).ok_or_else(|| {
                format!("VICTORY_DLSS_PRESET={spec}: expected J, K, L, M or default")
            }),
            None if version.is_some_and(|v| v >= Self::SECOND_GENERATION_FROM) => Ok(Preset::M),
            None => Ok(Preset::Default),
        }
    }

    /// `NVSDK_NGX_DLSS_Hint_Render_Preset`.
    fn ngx(self) -> u32 {
        match self {
            Preset::Default => 0,
            Preset::J => 10,
            Preset::K => 11,
            Preset::L => 12,
            Preset::M => 13,
        }
    }

    /// DLSS 4.5's models, which older DLLs do not have.
    pub fn second_generation(self) -> bool {
        matches!(self, Preset::L | Preset::M)
    }

    pub fn name(self) -> &'static str {
        match self {
            Preset::Default => "the DLL's default",
            Preset::J => "J (DLSS 4 transformer)",
            Preset::K => "K (DLSS 4 transformer)",
            Preset::L => "L (DLSS 4.5 second-generation transformer)",
            Preset::M => "M (DLSS 4.5 second-generation transformer)",
        }
    }

    /// Why a DLL of `version` may not run this preset (NGX then runs its
    /// default), if it may not.
    pub fn unsupported(self, version: Option<Version>) -> Option<String> {
        if !self.second_generation() {
            return None;
        }
        match version {
            Some(v) if v >= Self::SECOND_GENERATION_FROM => None,
            Some(v) => Some(format!(
                "the model DLL is {v}; presets L and M came with {}: NGX runs its default",
                Self::SECOND_GENERATION_FROM
            )),
            None => Some(
                "the model DLL has no version: if it is older than 310.5.0, NGX runs its default"
                    .into(),
            ),
        }
    }
}

/// Ray reconstruction's presets (`NVSDK_NGX_RayReconstruction_Hint_Render_Preset`):
/// the transformer models the 310 DLLs document for use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RrPreset {
    /// The DLL's own pick.
    Default,
    /// The first transformer model.
    D,
    /// Its successor.
    E,
}

impl RrPreset {
    /// `VICTORY_DLSS_RR_PRESET`'s values (unset: the DLL's own pick).
    pub fn pick(spec: Option<&str>) -> Result<RrPreset, String> {
        let Some(spec) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(RrPreset::Default);
        };
        let lower = spec.to_ascii_lowercase();
        Ok(
            match lower.strip_prefix("preset").unwrap_or(&lower).trim() {
                "default" | "dll" | "0" => RrPreset::Default,
                "d" => RrPreset::D,
                "e" => RrPreset::E,
                _ => {
                    return Err(format!(
                        "VICTORY_DLSS_RR_PRESET={spec}: expected D, E or default"
                    ));
                }
            },
        )
    }

    fn ngx(self) -> u32 {
        match self {
            RrPreset::Default => 0,
            RrPreset::D => 4,
            RrPreset::E => 5,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RrPreset::Default => "the DLL's default",
            RrPreset::D => "D (transformer)",
            RrPreset::E => "E (transformer)",
        }
    }
}

/// What a feature does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// DLSS: upscaling and antialiasing (`nvngx_dlss.dll`).
    SuperResolution,
    /// DLSS ray reconstruction: denoising too, with guides
    /// (`nvngx_dlssd.dll`).
    RayReconstruction(RrPreset),
}

impl Kind {
    fn feature(self) -> u32 {
        match self {
            Kind::SuperResolution => ngx::FEATURE_SUPER_SAMPLING,
            Kind::RayReconstruction(_) => ngx::FEATURE_RAY_RECONSTRUCTION,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::SuperResolution => "DLSS",
            Kind::RayReconstruction(_) => "DLSS ray reconstruction",
        }
    }
}

/// The size the title renders at for `output` and `scale`: it multiplies in
/// single precision and truncates.
pub fn render_size(output: (u32, u32), scale: f32) -> (u32, u32) {
    (
        (output.0 as f32 * scale) as u32,
        (output.1 as f32 * scale) as u32,
    )
}

/// How many jitter phases a sequence has for `render_width` and
/// `display_width`: FidelityFX's own count (8 x the scale factor squared,
/// truncated; `ffx_fsr3upscaler.cpp`, MIT), which DLSS's guide asks for too,
/// but never below 1: the title divides by it (`victory_loader::resolution`).
pub fn jitter_phase_count(render_width: u32, display_width: u32) -> i32 {
    if render_width == 0 || display_width == 0 {
        return 8;
    }
    let ratio = display_width as f32 / render_width as f32;
    ((8.0 * ratio * ratio) as i32).max(1)
}

/// The jitter offset of frame `index` in a sequence of `phase_count`
/// (FidelityFX's: Halton bases 2 and 3, centred on the pixel); a count below
/// 1 is taken as 1.
pub fn jitter_offset(index: i32, phase_count: i32) -> (f32, f32) {
    let at = index % phase_count.max(1) + 1;
    (halton(at, 2) - 0.5, halton(at, 3) - 0.5)
}

fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut result, mut i) = (1.0f32, 0.0f32, index);
    while i > 0 {
        f /= base as f32;
        result += f * (i % base) as f32;
        i /= base;
    }
    result
}

/// What the title says of its inputs when it makes the upscaler.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    /// The colour is in linear high dynamic range.
    pub hdr: bool,
    /// Motion vectors are at the output size (else at the render size).
    pub motion_at_display: bool,
    /// Motion vectors include the jitter.
    pub motion_jittered: bool,
    /// Depth goes from 1 (near) to 0 (far).
    pub depth_inverted: bool,
    /// No exposure is given: the upscaler works it out.
    pub auto_exposure: bool,
}

impl Flags {
    /// `NVSDK_NGX_DLSS_Feature_Flags`.
    pub fn ngx(self) -> i32 {
        const IS_HDR: i32 = 1 << 0;
        const MV_LOW_RES: i32 = 1 << 1;
        const MV_JITTERED: i32 = 1 << 2;
        const DEPTH_INVERTED: i32 = 1 << 3;
        const AUTO_EXPOSURE: i32 = 1 << 6;
        [
            (self.hdr, IS_HDR),
            (!self.motion_at_display, MV_LOW_RES),
            (self.motion_jittered, MV_JITTERED),
            (self.depth_inverted, DEPTH_INVERTED),
            (self.auto_exposure, AUTO_EXPOSURE),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .fold(0, |flags, (_, bit)| flags | bit)
    }
}

/// A DLSS feature to make: the largest render size, the output size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Create {
    pub render: (u32, u32),
    pub display: (u32, u32),
    pub flags: Flags,
    pub mode: Mode,
}

/// One frame's values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    /// The camera's jitter, in render pixels.
    pub jitter: [f32; 2],
    /// What motion vectors are multiplied by to be in pixels.
    pub motion_scale: [f32; 2],
    /// The part of the inputs rendered this frame.
    pub render: (u32, u32),
    pub reset: bool,
    /// What the colour was multiplied by (1 for none).
    pub pre_exposure: f32,
    pub frame_ms: f32,
    /// The camera as the title described it to its upscaler, if it did
    /// (ray reconstruction's projection, `VICTORY_DLSS_RR_CAMERA=title`).
    pub camera: Option<Camera>,
}

/// The camera of FidelityFX's dispatch description: its near and far
/// planes' distances (in either order, as FidelityFX takes them) and the
/// vertical field of view, in radians.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Camera {
    pub near: f32,
    pub far: f32,
    pub fov_y: f32,
}

/// The title's textures for one evaluation (null for an optional one left
/// out): our console objects, which the title keeps alive until the list it
/// records the upscale into has run.
#[derive(Debug, Clone, Copy)]
pub struct Inputs {
    pub color: *const c_void,
    pub depth: *const c_void,
    pub motion: *const c_void,
    pub exposure: *const c_void,
    pub reactive: *const c_void,
    pub output: *const c_void,
}

// SAFETY: pointers to our console objects, which live while lists name them.
unsafe impl Send for Inputs {}

/// Whether DLSS can be tried, from what needs no device: the switch, the
/// model DLL, NGX's runtime from the driver.
#[derive(Debug, Clone, PartialEq)]
pub enum Readiness {
    /// `VICTORY_DLSS` is not `1`.
    Off,
    /// Asked for, and something is missing (why).
    Unusable(String),
    Ready(Setup),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Setup {
    pub mode: Mode,
    /// The model asked for every mode.
    pub preset: Preset,
    /// The user's `nvngx_dlss.dll`.
    pub model: PathBuf,
    /// Its file version, if it has one.
    pub version: Option<Version>,
    /// The driver's `_nvngx.dll`.
    pub core: PathBuf,
    /// Ray reconstruction, if asked for and its model is there.
    pub rr: Option<RrSetup>,
}

/// Ray reconstruction as asked for (`VICTORY_DLSS_RR=1`).
#[derive(Debug, Clone, PartialEq)]
pub struct RrSetup {
    /// The user's `nvngx_dlssd.dll`.
    pub model: PathBuf,
    pub version: Option<Version>,
    pub preset: RrPreset,
}

/// The model's file name: NGX looks for no other.
pub const MODEL_FILE: &str = "nvngx_dlss.dll";
/// Ray reconstruction's model's file name.
pub const RR_MODEL_FILE: &str = "nvngx_dlssd.dll";

/// Ray reconstruction from its switches: `VICTORY_DLSS_RR=1`,
/// `VICTORY_DLSS_RR_DLL` (the model or its folder), `VICTORY_DLSS_RR_PRESET`.
/// `Ok(None)` if not asked for; why not, if asked for and unusable.
fn check_rr(
    switch: Option<&str>,
    model: Option<&Path>,
    preset: Option<&str>,
    version: impl FnOnce(&Path) -> Option<Version>,
) -> Result<Option<RrSetup>, String> {
    if switch.map(str::trim) != Some("1") {
        return Ok(None);
    }
    let Some(model) = model else {
        return Err(format!(
            "VICTORY_DLSS_RR_DLL is not set: it names your {RR_MODEL_FILE} (DLSS ray reconstruction's model, from a game of yours) or its folder"
        ));
    };
    let model = if model.is_dir() {
        model.join(RR_MODEL_FILE)
    } else {
        model.to_owned()
    };
    if !model
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(RR_MODEL_FILE))
    {
        return Err(format!(
            "VICTORY_DLSS_RR_DLL={}: NGX loads only a file named {RR_MODEL_FILE}",
            model.display()
        ));
    }
    if !model.is_file() {
        return Err(format!(
            "VICTORY_DLSS_RR_DLL: {} is not there",
            model.display()
        ));
    }
    let preset = RrPreset::pick(preset)?;
    Ok(Some(RrSetup {
        version: version(&model),
        model,
        preset,
    }))
}

/// Which DLSS a card runs well enough to be picked for the user.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DlssCard {
    /// No tensor cores (GTX, AMD, Intel): the title's own upscaler.
    None,
    /// An RTX of the 20 or 30 series (Turing, Ampere; Titan RTX, Quadro RTX,
    /// RTX A-series): DLSS with DLSS 4's transformer (preset K). DLSS 4.5's
    /// second-generation models lean on FP8, which these cards lack, and
    /// cost them noticeably more.
    Older,
    /// An RTX of the 40 series or later (Ada, Blackwell and after; the
    /// workstation "RTX ... Ada" and "RTX PRO" ones too): DLSS 4.5 (preset M).
    Current,
}

/// [`DlssCard`] of a card of this vendor and name.
pub fn dlss_card(vendor: u32, name: &str) -> DlssCard {
    if vendor != 0x10de {
        return DlssCard::None;
    }
    let up = name.to_ascii_uppercase();
    if up.contains(" ADA") || up.contains("BLACKWELL") || up.contains("RTX PRO") {
        return DlssCard::Current;
    }
    if up.contains("TITAN RTX") || up.contains("QUADRO RTX") {
        return DlssCard::Older;
    }
    let Some(at) = up.find("RTX") else {
        return DlssCard::None;
    };
    let rest = up[at + 3..].trim_start();
    // "RTX A6000", "RTX A4000": Ampere workstation cards.
    if rest.starts_with('A') && rest[1..].starts_with(|c: char| c.is_ascii_digit()) {
        return DlssCard::Older;
    }
    // "RTX 4090", "RTX 5080 Laptop GPU", "RTX 2060": the series is the
    // number's thousands (20, 30, 40, 50...).
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    match (digits.len(), digits.get(..2).and_then(|s| s.parse::<u32>().ok())) {
        (4, Some(series)) if series >= 40 => DlssCard::Current,
        (4, Some(series)) if series >= 20 => DlssCard::Older,
        _ => DlssCard::None,
    }
}

/// Whether a card runs DLSS 4.5 well (the 40 series and later).
pub fn dlss_class_card(vendor: u32, name: &str) -> bool {
    dlss_card(vendor, name) == DlssCard::Current
}

/// The card DXGI lists first (the one the host draws with when no other is
/// asked for): its vendor and name.
#[cfg(windows)]
fn first_card() -> Option<(u32, String)> {
    use windows::Win32::Graphics::Dxgi::*;
    // SAFETY: plain DXGI object creation and queries.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        for n in 0.. {
            let adapter = factory.EnumAdapters1(n).ok()?;
            let desc = adapter.GetDesc1().ok()?;
            // (Not the software one.)
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let name = String::from_utf16_lossy(&desc.Description).trim_end_matches(char::from(0)).to_string();
            return Some((desc.VendorId, name));
        }
        None
    }
}

/// What the exe picks by itself when the switches leave it open
/// (`VICTORY_DLSS` unset), by [`dlss_card`]: DLSS Quality on any RTX (DLSS
/// 4.5's model on the 40 series and later, DLSS 4's transformer, preset K,
/// on the 20 and 30 series), the model found next to the exe or in
/// `%LOCALAPPDATA%/victory/dlss`; on any other card the title's own
/// upscaler (AMD FidelityFX). `VICTORY_DLSS=0` keeps the title's.
fn auto_dlss() -> DlssCard {
    static ON: OnceLock<DlssCard> = OnceLock::new();
    *ON.get_or_init(|| {
        if std::env::var_os("VICTORY_DLSS").is_some() {
            return DlssCard::None;
        }
        #[cfg(windows)]
        let card = first_card();
        #[cfg(not(windows))]
        let card: Option<(u32, String)> = None;
        let class = card.as_ref().map_or(DlssCard::None, |(v, n)| dlss_card(*v, n));
        let name = card.as_ref().map_or("no card found", |(_, n)| n.as_str());
        match class {
            DlssCard::Current => {
                tracing::info!(card = name, "upscaler: picked DLSS Quality (DLSS 4.5) for this card");
                println!("upscaler       auto: {name}: DLSS Quality (DLSS 4.5)");
            }
            DlssCard::Older => {
                tracing::info!(card = name, "upscaler: picked DLSS Quality with DLSS 4's model (preset K) for this card");
                println!("upscaler       auto: {name}: DLSS Quality (DLSS 4, preset K: DLSS 4.5's models cost this card more)");
            }
            DlssCard::None => {
                tracing::info!(card = name, "upscaler: the title's own (AMD FidelityFX) for this card");
                println!("upscaler       auto: {name}: the title's own (AMD FidelityFX)");
            }
        }
        class
    })
}

/// A model file `file` next to the exe or in `%LOCALAPPDATA%/victory/dlss`.
fn found_model(file: &str) -> Option<String> {
    let mut places = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        places.push(dir);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        places.push(PathBuf::from(local).join("victory").join("dlss"));
    }
    places.into_iter().map(|d| d.join(file)).find(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned())
}

/// A DLSS switch as set, or as [`auto_dlss`] picks it.
pub(crate) fn switch(name: &str) -> Option<String> {
    if let Some(v) = std::env::var_os(name) {
        return Some(v.to_string_lossy().into_owned());
    }
    let class = auto_dlss();
    if class == DlssCard::None {
        return None;
    }
    match name {
        "VICTORY_DLSS_PRESET" if class == DlssCard::Older => Some("k".into()),
        // (Ray reconstruction not picked: no visible gain over the title's
        // own denoisers in the runs of 2026-11-29; `VICTORY_DLSS_RR=1` asks.)
        "VICTORY_DLSS" => Some("1".into()),
        "VICTORY_DLSS_MODE" => Some("quality".into()),
        "VICTORY_DLSS_DLL" => found_model("nvngx_dlss.dll"),
        "VICTORY_DLSS_RR_DLL" => found_model("nvngx_dlssd.dll"),
        _ => None,
    }
}

/// [`Readiness`] from the switches: `VICTORY_DLSS=1`, `VICTORY_DLSS_DLL`
/// (the model or its folder), `VICTORY_DLSS_MODE`, `VICTORY_DLSS_PRESET`
/// (or what [`switch`] picks for the card); said once.
pub fn readiness() -> &'static Readiness {
    static READY: OnceLock<Readiness> = OnceLock::new();
    READY.get_or_init(|| {
        let env = |name: &str| switch(name);
        let mut ready = check(
            env("VICTORY_DLSS").as_deref(),
            env("VICTORY_DLSS_MODE").as_deref(),
            env("VICTORY_DLSS_PRESET").as_deref(),
            env("VICTORY_DLSS_DLL").map(PathBuf::from).as_deref(),
            ngx::file_version,
            ngx::core_path,
        );
        let rr = check_rr(
            env("VICTORY_DLSS_RR").as_deref(),
            env("VICTORY_DLSS_RR_DLL").map(PathBuf::from).as_deref(),
            env("VICTORY_DLSS_RR_PRESET").as_deref(),
            ngx::file_version,
        );
        match (&mut ready, rr) {
            (Readiness::Ready(setup), Ok(Some(rr))) => {
                let version = rr.version.map_or("no version".into(), |v| v.to_string());
                tracing::info!(model = %rr.model.display(), %version, preset = rr.preset.name(), "DLSS ray reconstruction: asked for");
                println!(
                    "dlss rr        asked: model {} ({version}), preset {}",
                    rr.model.display(),
                    rr.preset.name()
                );
                rr::started();
                setup.rr = Some(rr);
            }
            (_, Ok(None)) => {}
            (Readiness::Ready(_), Err(why)) => {
                tracing::warn!(%why, "DLSS ray reconstruction: not used; DLSS upscales as without VICTORY_DLSS_RR");
                println!("dlss rr        off: {why}; DLSS upscales as without VICTORY_DLSS_RR");
            }
            (_, _) => {
                tracing::warn!("DLSS ray reconstruction: not used: it needs VICTORY_DLSS=1 and DLSS usable");
                println!("dlss rr        off: it needs VICTORY_DLSS=1 and DLSS usable");
            }
        }
        match &ready {
            Readiness::Off => {}
            Readiness::Unusable(why) => {
                tracing::warn!(%why, "DLSS: not used; the title's own upscaler runs as without VICTORY_DLSS");
                println!("dlss           off: {why}; the title's own upscaler runs as without VICTORY_DLSS");
            }
            Readiness::Ready(s) => {
                let version = s.version.map_or("no version".into(), |v| v.to_string());
                tracing::info!(mode = s.mode.name(), scale = s.mode.scale(), preset = s.preset.name(), model = %s.model.display(), %version, core = %s.core.display(), "DLSS: asked for");
                println!(
                    "dlss           asked: {} (render scale {}), preset {}, model {} ({version}), NGX {}",
                    s.mode.name(),
                    s.mode.scale(),
                    s.preset.name(),
                    s.model.display(),
                    s.core.display()
                );
                if let Some(why) = s.preset.unsupported(s.version) {
                    tracing::warn!(%why, preset = s.preset.name(), "DLSS: the preset may not run");
                    println!("dlss           preset {}: {why}", s.preset.name());
                }
            }
        }
        ready
    })
}

/// [`readiness`]'s decision, apart from the environment (`version` reads
/// the model DLL's version).
fn check(
    switch: Option<&str>,
    mode: Option<&str>,
    preset: Option<&str>,
    model: Option<&Path>,
    version: impl FnOnce(&Path) -> Option<Version>,
    core: impl FnOnce() -> Result<PathBuf, String>,
) -> Readiness {
    if switch.map(str::trim) != Some("1") {
        return Readiness::Off;
    }
    let mode = match mode {
        None => Mode::Quality,
        Some(spec) => match Mode::parse(spec) {
            Some(mode) => mode,
            None => {
                return Readiness::Unusable(format!(
                    "VICTORY_DLSS_MODE={spec}: expected quality, balanced, performance, ultra-performance or dlaa"
                ));
            }
        },
    };
    let Some(model) = model else {
        return Readiness::Unusable(format!(
            "VICTORY_DLSS_DLL is not set: it names your {MODEL_FILE} (the DLSS model, from a game of yours) or its folder"
        ));
    };
    let model = if model.is_dir() {
        model.join(MODEL_FILE)
    } else {
        model.to_owned()
    };
    if !model
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(MODEL_FILE))
    {
        return Readiness::Unusable(format!(
            "VICTORY_DLSS_DLL={}: NGX loads only a file named {MODEL_FILE}",
            model.display()
        ));
    }
    if !model.is_file() {
        return Readiness::Unusable(format!(
            "VICTORY_DLSS_DLL: {} is not there",
            model.display()
        ));
    }
    let version = version(&model);
    let preset = match Preset::pick(preset, version) {
        Ok(preset) => preset,
        Err(why) => return Readiness::Unusable(why),
    };
    match core() {
        Ok(core) => Readiness::Ready(Setup {
            mode,
            preset,
            model,
            version,
            core,
            rr: None,
        }),
        Err(why) => Readiness::Unusable(why),
    }
}

/// NGX started on the host device, and its parameter object (all NGX calls
/// hold `lock`: NGX is not thread-safe).
struct Ngx {
    runtime: ngx::Runtime,
    params: ngx::Params,
    lock: Mutex<()>,
    /// The model asked for every feature.
    preset: Preset,
    /// Ray reconstruction: its preset if NGX runs it here, else why not
    /// (also when not asked for).
    rr: Result<RrPreset, String>,
}

static NGX: OnceLock<Result<Ngx, String>> = OnceLock::new();

/// NGX, started on first use with `setup`.
fn ngx_with(setup: &Setup) -> Result<&'static Ngx, String> {
    NGX.get_or_init(|| start(setup))
        .as_ref()
        .map_err(Clone::clone)
}

fn ngx() -> Result<&'static Ngx, String> {
    match NGX.get() {
        Some(started) => started.as_ref().map_err(Clone::clone),
        None => match readiness() {
            Readiness::Ready(setup) => ngx_with(setup),
            _ => Err("DLSS is not asked for, or cannot be used".into()),
        },
    }
}

fn start(setup: &Setup) -> Result<Ngx, String> {
    let device = crate::external::host_device().ok_or("no host GPU")?;
    // NGX creates root signatures of its own on the device: the pipelines'
    // static samplers take their places before it does.
    if let Some(host) = crate::host::host() {
        crate::pipeline::sampler_order::start(&host.device);
    }
    let runtime = ngx::Runtime::load(&setup.core)?;
    // The super resolution model's folder first: a folder of ray
    // reconstruction's may hold another nvngx_dlss.dll.
    let mut models = vec![setup.model.parent().unwrap_or(Path::new("."))];
    if let Some(rr) = &setup.rr
        && let Some(folder) = rr.model.parent()
        && !models.contains(&folder)
    {
        models.push(folder);
    }
    let data = victory_core::Config::load()
        .ok()
        .and_then(|c| c.cache_subdir("ngx").ok())
        .unwrap_or_else(|| std::env::temp_dir().join("victory-ngx"));
    let _ = std::fs::create_dir_all(&data);
    runtime.init(device, &models, &data)?;
    let params = runtime.capability()?;
    params.check()?;
    let available = params.get_i(ngx::name::AVAILABLE).unwrap_or(0);
    if available != 1 {
        let driver = params.get_i(ngx::name::NEEDS_UPDATED_DRIVER).unwrap_or(0);
        let (major, minor) = (
            params.get_ui(ngx::name::MIN_DRIVER_MAJOR).unwrap_or(0),
            params.get_ui(ngx::name::MIN_DRIVER_MINOR).unwrap_or(0),
        );
        let result = params.get_i(ngx::name::INIT_RESULT).unwrap_or(0);
        return Err(if driver != 0 {
            format!("DLSS needs a newer NVIDIA driver ({major}.{minor} or later)")
        } else {
            format!(
                "NGX runs no DLSS here (not an RTX card, or {} did not load: result {result:#x})",
                setup.model.display()
            )
        });
    }
    tracing::info!(core = %setup.core.display(), model = %setup.model.display(), data = %data.display(), "DLSS: NGX started on the host device");
    let rr = match &setup.rr {
        None => Err("ray reconstruction is not asked for (VICTORY_DLSS_RR)".to_owned()),
        Some(rr) => rr_available(&params, &rr.model).map(|()| rr.preset),
    };
    if setup.rr.is_some() {
        match &rr {
            Ok(preset) => {
                tracing::info!(
                    preset = preset.name(),
                    "DLSS ray reconstruction: NGX runs it here"
                );
            }
            Err(why) => {
                tracing::warn!(%why, "DLSS ray reconstruction: not used; DLSS upscales");
                println!("dlss rr        off: {why}; DLSS upscales as without VICTORY_DLSS_RR");
            }
        }
    }
    Ok(Ngx {
        runtime,
        params,
        lock: Mutex::new(()),
        preset: setup.preset,
        rr,
    })
}

/// Whether NGX runs ray reconstruction here (its capability, after the
/// runtime looked for `model`).
fn rr_available(params: &ngx::Params, model: &Path) -> Result<(), String> {
    use ngx::name::*;
    if params.get_i(RR_AVAILABLE).unwrap_or(0) == 1 {
        return Ok(());
    }
    let driver = params.get_i(RR_NEEDS_UPDATED_DRIVER).unwrap_or(0);
    let (major, minor) = (
        params.get_ui(RR_MIN_DRIVER_MAJOR).unwrap_or(0),
        params.get_ui(RR_MIN_DRIVER_MINOR).unwrap_or(0),
    );
    let result = params.get_i(RR_INIT_RESULT).unwrap_or(0);
    Err(if driver != 0 {
        format!("ray reconstruction needs a newer NVIDIA driver ({major}.{minor} or later)")
    } else {
        format!(
            "NGX runs no ray reconstruction here ({} did not load: result {result:#x})",
            model.display()
        )
    })
}

fn held(m: &Mutex<()>) -> std::sync::MutexGuard<'_, ()> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A DLSS feature (NGX's handle) and what it was made for. Let go of once
/// nothing records with it, and released once the card has run what did.
pub struct Feature {
    handle: usize,
    pub create: Create,
    /// Super resolution or ray reconstruction (with its preset).
    pub kind: Kind,
    /// The model asked for (super resolution's).
    pub preset: Preset,
    /// DLSS's own render size for the mode and output, for the log.
    pub optimal: Option<(u32, u32)>,
    /// What making it added to DLSS's memory on the card, in bytes.
    pub vram: Option<u64>,
    /// The first evaluation was said.
    said: std::sync::atomic::AtomicBool,
}

impl Feature {
    /// Starts NGX if needed and makes DLSS's feature for `create`, waiting
    /// for the card to have run its setup. Why not, if not: then the title's
    /// own upscaler goes on.
    pub fn new(create: Create) -> Result<Arc<Feature>, String> {
        let ngx = ngx()?;
        Self::made(ngx, create)
    }

    /// [`Feature::new`] of ray reconstruction (`VICTORY_DLSS_RR=1`): why
    /// not, if NGX does not run it here or it was not asked for; then DLSS's
    /// super resolution goes on.
    pub fn new_rr(create: Create) -> Result<Arc<Feature>, String> {
        let ngx = ngx()?;
        let preset = ngx.rr.clone()?;
        let feature = Self::made_as(ngx, create, Kind::RayReconstruction(preset), ngx.preset)?;
        rr::watch();
        Ok(feature)
    }

    fn made(ngx: &'static Ngx, create: Create) -> Result<Arc<Feature>, String> {
        Self::made_with(ngx, create, ngx.preset)
    }

    fn made_with(
        ngx: &'static Ngx,
        create: Create,
        preset: Preset,
    ) -> Result<Arc<Feature>, String> {
        Self::made_as(ngx, create, Kind::SuperResolution, preset)
    }

    fn made_as(
        ngx: &'static Ngx,
        create: Create,
        kind: Kind,
        preset: Preset,
    ) -> Result<Arc<Feature>, String> {
        let (w, h) = create.render;
        if w == 0 || h == 0 || create.display.0 < w || create.display.1 < h {
            return Err(format!(
                "render size {w}x{h} for an output of {}x{}",
                create.display.0, create.display.1
            ));
        }
        let optimal = optimal_size(ngx, kind, create.display, create.mode);
        let before = vram_bytes(ngx, kind);
        let made = crate::external::run_now(|pass| {
            use ngx::name::*;
            // (Released before the card runs it: other lists' evaluations
            // need the lock meanwhile.)
            let _held = held(&ngx.lock);
            let p = &ngx.params;
            p.set_ui(CREATION_NODE_MASK, 1);
            p.set_ui(VISIBILITY_NODE_MASK, 1);
            p.set_ui(WIDTH, w);
            p.set_ui(HEIGHT, h);
            p.set_ui(OUT_WIDTH, create.display.0);
            p.set_ui(OUT_HEIGHT, create.display.1);
            p.set_i(PERF_QUALITY, create.mode.perf_quality());
            p.set_i(CREATE_FLAGS, create.flags.ngx());
            p.set_i(OUTPUT_SUBRECTS, 0);
            match kind {
                Kind::SuperResolution => {
                    // Every mode's hint: NGX reads the one of the mode made.
                    for hint in PRESET_HINTS {
                        p.set_ui(hint, preset.ngx());
                    }
                }
                Kind::RayReconstruction(rr) => {
                    // The unified denoiser; roughness in the normals' alpha;
                    // the title's depth as the hardware wrote it.
                    p.set_i(DENOISE_MODE, 1);
                    p.set_i(ROUGHNESS_MODE, 1);
                    p.set_i(USE_HW_DEPTH, 1);
                    for hint in RR_PRESET_HINTS {
                        p.set_ui(hint, rr.ngx());
                    }
                }
            }
            ngx.runtime.create(pass.command_list(), kind.feature(), p)
        })
        .ok_or("no host GPU")?;
        let handle = made.map_err(|result| {
            format!(
                "NGX did not make the {} feature (result {result:#x})",
                kind.name()
            )
        })?;
        // What the feature took on the card tells the model (`vram_bytes`).
        let vram = vram_bytes(ngx, kind);
        let added = vram
            .zip(before)
            .map(|(after, before)| after.saturating_sub(before));
        let mib = |b: Option<u64>| b.map_or("?".into(), |b| format!("{:.1}", b as f64 / 1048576.0));
        let model = match kind {
            Kind::SuperResolution => format!("preset {} (hint {})", preset.name(), preset.ngx()),
            Kind::RayReconstruction(rr) => format!("preset {} (hint {})", rr.name(), rr.ngx()),
        };
        tracing::info!(
            kind = kind.name(),
            render = format_args!("{w}x{h}"),
            output = format_args!("{}x{}", create.display.0, create.display.1),
            mode = create.mode.name(),
            %model,
            flags = format_args!("{:#x}", create.flags.ngx()),
            ?optimal,
            vram_mib = %mib(vram),
            added_mib = %mib(added),
            "DLSS: feature made"
        );
        println!(
            "dlss           {} feature made: {w}x{h} to {}x{} ({}), {model} asked; it holds {} MiB on the card, {} MiB of it added by this feature",
            kind.name(),
            create.display.0,
            create.display.1,
            create.mode.name(),
            mib(vram),
            mib(added)
        );
        Ok(Arc::new(Feature {
            handle: handle as usize,
            create,
            kind,
            preset,
            optimal,
            vram: added,
            said: Default::default(),
        }))
    }

    /// Records the evaluation on `list` with host textures `t` and `frame`
    /// (ray reconstruction: with `t.guides`).
    fn record(
        &self,
        list: &ID3D12GraphicsCommandList,
        t: &Textures,
        frame: &Frame,
    ) -> Result<(), String> {
        use ngx::name::*;
        let ngx = ngx()?;
        let raw = |r: Option<&ID3D12Resource>| r.map_or(std::ptr::null_mut(), Interface::as_raw);
        let (w, h) = clamp_render(frame.render, self.create.render);
        let guides = match (self.kind, &t.guides) {
            (Kind::SuperResolution, _) => None,
            (Kind::RayReconstruction(_), Some(g)) => Some(g),
            (Kind::RayReconstruction(_), None) => {
                return Err("ray reconstruction was given no guides".into());
            }
        };
        let _held = held(&ngx.lock);
        let p = &ngx.params;
        p.set_resource(COLOR, t.color.as_raw());
        p.set_resource(OUTPUT, t.output.as_raw());
        p.set_resource(DEPTH, t.depth.as_raw());
        p.set_resource(MOTION_VECTORS, t.motion.as_raw());
        p.set_f(JITTER_X, frame.jitter[0]);
        p.set_f(JITTER_Y, frame.jitter[1]);
        p.set_f(SHARPNESS, 0.0);
        p.set_i(RESET, i32::from(frame.reset));
        p.set_f(MV_SCALE_X, nonzero(frame.motion_scale[0]));
        p.set_f(MV_SCALE_Y, nonzero(frame.motion_scale[1]));
        p.set_resource(TRANSPARENCY_MASK, std::ptr::null_mut());
        p.set_resource(EXPOSURE_TEXTURE, raw(t.exposure));
        p.set_resource(BIAS_COLOR_MASK, raw(t.reactive));
        for base in SUBRECT_BASES {
            p.set_ui(base, 0);
        }
        p.set_ui(RENDER_WIDTH, w);
        p.set_ui(RENDER_HEIGHT, h);
        p.set_f(PRE_EXPOSURE, nonzero(frame.pre_exposure));
        p.set_f(EXPOSURE_SCALE, 1.0);
        p.set_i(INVERT_X, 0);
        p.set_i(INVERT_Y, 0);
        p.set_f(FRAME_MS, frame.frame_ms);
        // NGX reads the matrices during the call: they live through it.
        let matrices = guides.map(|g| (g.world_to_view, g.view_to_clip));
        if let (Some(g), Some((to_view, to_clip))) = (guides, &matrices) {
            p.set_resource(DIFFUSE_ALBEDO, g.diffuse.as_raw());
            p.set_resource(SPECULAR_ALBEDO, g.specular.as_raw());
            p.set_resource(NORMALS, g.normals.as_raw());
            // (Packed: in the normals' alpha.)
            p.set_resource(ROUGHNESS, std::ptr::null_mut());
            p.set_resource(SPECULAR_HIT_DISTANCE, raw(g.hit_distance));
            for base in RR_SUBRECT_BASES {
                p.set_ui(base, 0);
            }
            p.set_ptr(WORLD_TO_VIEW, to_view.as_ptr().cast_mut().cast());
            p.set_ptr(VIEW_TO_CLIP, to_clip.as_ptr().cast_mut().cast());
        }
        let result = ngx
            .runtime
            .evaluate(list.as_raw(), self.handle as *mut c_void, p);
        if ngx::succeeded(result) {
            Ok(())
        } else {
            Err(format!(
                "NGX did not evaluate {} (result {result:#x})",
                self.kind.name()
            ))
        }
    }
}

impl Drop for Feature {
    fn drop(&mut self) {
        /// The handle, released when dropped.
        struct Release(usize);
        impl Drop for Release {
            fn drop(&mut self) {
                if let Ok(ngx) = ngx() {
                    let _held = held(&ngx.lock);
                    let result = ngx.runtime.release(self.0 as *mut c_void);
                    tracing::info!(
                        result = format_args!("{result:#x}"),
                        "DLSS: feature released"
                    );
                }
            }
        }
        // After what was submitted so far has run.
        crate::host::retire(Release(self.handle));
    }
}

/// DLSS's own render size for `display` and `mode` (its optimal-settings
/// call, of the kind's model), for the log.
fn optimal_size(ngx: &Ngx, kind: Kind, display: (u32, u32), mode: Mode) -> Option<(u32, u32)> {
    use ngx::name::*;
    type Callback = unsafe extern "C" fn(*mut ngx::Param) -> ngx::NgxResult;
    let _held = held(&ngx.lock);
    let p = &ngx.params;
    let name = match kind {
        Kind::SuperResolution => OPTIMAL_SETTINGS,
        Kind::RayReconstruction(_) => RR_OPTIMAL_SETTINGS,
    };
    let callback = p.get_ptr(name).filter(|f| !f.is_null())?;
    p.set_ui(WIDTH, display.0);
    p.set_ui(HEIGHT, display.1);
    p.set_i(PERF_QUALITY, mode.perf_quality());
    p.set_i(RTX_VALUE, 0);
    // SAFETY: NGX's callback of this signature, with its parameter object.
    let result = unsafe { std::mem::transmute::<*mut c_void, Callback>(callback)(p.0) };
    if !ngx::succeeded(result) {
        return None;
    }
    Some((p.get_ui(OUT_WIDTH)?, p.get_ui(OUT_HEIGHT)?))
}

/// What the kind's model holds on the card for its features and its cache,
/// in bytes (its stats callback). The model shows in it: NVIDIA's
/// programming guide gives about 144 MB for presets J and K at 2560x1440 on
/// RTX 40 and 50 cards, 201 MB for L, 204 MB for M.
fn vram_bytes(ngx: &Ngx, kind: Kind) -> Option<u64> {
    use ngx::name::*;
    type Callback = unsafe extern "C" fn(*mut ngx::Param) -> ngx::NgxResult;
    let _held = held(&ngx.lock);
    let p = &ngx.params;
    let name = match kind {
        Kind::SuperResolution => STATS,
        Kind::RayReconstruction(_) => RR_STATS,
    };
    let callback = p.get_ptr(name).filter(|f| !f.is_null())?;
    // SAFETY: NGX's callback of this signature, with its parameter object.
    let result = unsafe { std::mem::transmute::<*mut c_void, Callback>(callback)(p.0) };
    if !ngx::succeeded(result) {
        return None;
    }
    p.get_ull(SIZE_IN_BYTES)
}

/// NGX takes 0 as "not given" only in its helpers: 1 here.
fn nonzero(v: f32) -> f32 {
    if v == 0.0 { 1.0 } else { v }
}

/// The rendered part, at most the feature's render size (0: all of it).
fn clamp_render(frame: (u32, u32), feature: (u32, u32)) -> (u32, u32) {
    let pick = |f: u32, m: u32| if f == 0 { m } else { f.min(m) };
    (pick(frame.0, feature.0), pick(frame.1, feature.1))
}

/// The host textures of one evaluation.
struct Textures<'a> {
    color: &'a ID3D12Resource,
    depth: &'a ID3D12Resource,
    motion: &'a ID3D12Resource,
    exposure: Option<&'a ID3D12Resource>,
    reactive: Option<&'a ID3D12Resource>,
    output: &'a ID3D12Resource,
    /// Ray reconstruction's (none for super resolution).
    guides: Option<Guides<'a>>,
}

/// Ray reconstruction's guides ([`rr`] makes them), in a state shaders read.
pub(crate) struct Guides<'a> {
    /// Diffuse albedo (RGB).
    pub(crate) diffuse: &'a ID3D12Resource,
    /// Specular albedo (RGB): the share of light the surface reflects.
    pub(crate) specular: &'a ID3D12Resource,
    /// Normals in RGB (in the space `world_to_view` takes to the view's),
    /// roughness in alpha.
    pub(crate) normals: &'a ID3D12Resource,
    /// The reflections' hit distance, if known.
    pub(crate) hit_distance: Option<&'a ID3D12Resource>,
    /// Row-major, for row vectors (`v * M`).
    pub(crate) world_to_view: [f32; 16],
    pub(crate) view_to_clip: [f32; 16],
}

/// Notes the camera and motion values of a title's upscale dispatch, at
/// every one, DLSS or not: the traced estimate of the indirect light
/// (`VICTORY_AMBIENT=traced`) takes its projection (planes and vertical
/// field of view), its motion scale and, where the G-buffer has none, the
/// motion texture from here. `motion` is the title's texture (our console
/// object) or null.
pub fn note_upscale(near: f32, far: f32, fov_y: f32, motion_scale: [f32; 2], render: [u32; 2], motion: *const c_void) {
    if !crate::ambient::traced_wanted() {
        return;
    }
    crate::ambient::traced::note_upscale(crate::ambient::traced::Noted {
        near,
        far,
        fov_y,
        motion_scale,
        render,
        motion: motion as usize,
    });
}

/// Records DLSS's evaluation with `feature` at this place of title list
/// `list`, with the textures FidelityFX would have been given. It runs when
/// the list's translation gets there; `failed` is called then if it could
/// not (a texture that is none of the title's, or NGX's refusal). False if
/// `list` records nothing now (not one of ours, or closed). A ray
/// reconstruction feature makes its guides first ([`rr::evaluate_in`]).
pub fn dispatch(
    feature: &Arc<Feature>,
    list: *const c_void,
    inputs: Inputs,
    frame: Frame,
    failed: impl FnOnce(String) + Send + 'static,
) -> bool {
    let feature = feature.clone();
    crate::external::record(list, move |pass| {
        let done = match feature.kind {
            Kind::SuperResolution => evaluate_in(&feature, pass, &inputs, &frame),
            Kind::RayReconstruction(_) => rr::evaluate_in(&feature, pass, &inputs, &frame),
        };
        if let Err(why) = done {
            failed(why);
        }
    })
}

/// The title's textures of `i` on `pass`'s list, in the states DLSS takes
/// them in; no guides.
fn textures_in<'a>(
    pass: &mut crate::external::Pass<'a>,
    i: &Inputs,
) -> Result<Textures<'a>, String> {
    let mut need = |texture: *const c_void, what: &str, write: bool| {
        let state = if write { WRITE } else { READ };
        pass.resource(texture, state, write)
            .ok_or_else(|| format!("the {what} ({texture:?}) is not a texture of the title"))
    };
    let color = need(i.color, "colour", false)?;
    let depth = need(i.depth, "depth", false)?;
    let motion = need(i.motion, "motion vectors", false)?;
    let exposure = if i.exposure.is_null() {
        None
    } else {
        need(i.exposure, "exposure", false).ok()
    };
    let reactive = if i.reactive.is_null() {
        None
    } else {
        need(i.reactive, "reactive mask", false).ok()
    };
    let output = need(i.output, "output", true)?;
    Ok(Textures {
        color,
        depth,
        motion,
        exposure,
        reactive,
        output,
        guides: None,
    })
}

fn evaluate_in(
    feature: &Arc<Feature>,
    pass: &mut crate::external::Pass,
    i: &Inputs,
    frame: &Frame,
) -> Result<(), String> {
    let textures = textures_in(pass, i)?;
    if !feature
        .said
        .swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        say_first(feature, &textures, frame);
    }
    // The feature lives until the card has run this list.
    let keep = feature.clone();
    pass.host_list().defer_host(move || {
        let _ = &keep;
    });
    feature.record(pass.list(), &textures, frame)
}

/// The first evaluation of a feature, for the log: sizes and formats.
fn say_first(feature: &Feature, t: &Textures, frame: &Frame) {
    let of = |r: &ID3D12Resource| {
        // SAFETY: a live resource.
        let d = unsafe { r.GetDesc() };
        format!(
            "{}x{} format {} flags {:#x}",
            d.Width, d.Height, d.Format.0, d.Flags.0
        )
    };
    tracing::info!(
        color = of(t.color),
        depth = of(t.depth),
        motion = of(t.motion),
        output = of(t.output),
        exposure = t.exposure.is_some(),
        reactive = t.reactive.is_some(),
        render = format_args!("{}x{}", frame.render.0, frame.render.1),
        jitter = ?frame.jitter,
        motion_scale = ?frame.motion_scale,
        mode = feature.create.mode.name(),
        preset = feature.preset.name(),
        kind = ?feature.kind,
        guides = t.guides.is_some(),
        "DLSS: first evaluation"
    );
    let model = match feature.kind {
        Kind::SuperResolution => feature.preset.name(),
        Kind::RayReconstruction(rr) => rr.name(),
    };
    println!(
        "dlss           {}: {}x{} to {}x{} ({}, preset {model})",
        feature.kind.name(),
        frame.render.0,
        frame.render.1,
        feature.create.display.0,
        feature.create.display.1,
        feature.create.mode.name(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dlss_is_picked_for_rtx_40_and_later_only() {
        let nv = 0x10de;
        for name in ["NVIDIA GeForce RTX 5080", "NVIDIA GeForce RTX 4060 Ti", "NVIDIA GeForce RTX 4090 Laptop GPU", "NVIDIA RTX 6000 Ada Generation", "NVIDIA RTX PRO 6000 Blackwell"] {
            assert!(dlss_class_card(nv, name), "{name}");
        }
        for name in ["NVIDIA GeForce RTX 3080", "NVIDIA GeForce RTX 2060", "NVIDIA GeForce GTX 1080 Ti", "NVIDIA RTX A6000"] {
            assert!(!dlss_class_card(nv, name), "{name}");
        }
        assert!(!dlss_class_card(0x1002, "AMD Radeon RX 7900 XTX"));
        assert!(!dlss_class_card(0x8086, "Intel(R) Arc(TM) A770"));
    }

    #[test]
    fn older_rtx_cards_get_dlss_4_and_cards_without_tensor_cores_none() {
        let nv = 0x10de;
        for name in ["NVIDIA GeForce RTX 3080", "NVIDIA GeForce RTX 3060 Laptop GPU", "NVIDIA GeForce RTX 2060 SUPER", "NVIDIA TITAN RTX", "Quadro RTX 5000", "NVIDIA RTX A6000"] {
            assert_eq!(dlss_card(nv, name), DlssCard::Older, "{name}");
        }
        for name in ["NVIDIA GeForce GTX 1080 Ti", "NVIDIA GeForce GTX 1660 SUPER", "NVIDIA GeForce MX450"] {
            assert_eq!(dlss_card(nv, name), DlssCard::None, "{name}");
        }
        assert_eq!(dlss_card(nv, "NVIDIA GeForce RTX 5080"), DlssCard::Current);
        assert_eq!(dlss_card(0x1002, "AMD Radeon RX 7900 XTX"), DlssCard::None);
    }

    #[test]
    fn modes_give_dlss_render_sizes_at_1440p() {
        let at = |m: Mode| render_size((2560, 1440), m.scale());
        assert_eq!(at(Mode::Quality), (1707, 960));
        assert_eq!(at(Mode::Balanced), (1485, 835));
        assert_eq!(at(Mode::Performance), (1280, 720));
        assert_eq!(at(Mode::UltraPerformance), (853, 480));
        assert_eq!(at(Mode::Dlaa), (2560, 1440));
        assert_eq!(
            render_size((3840, 2160), Mode::Quality.scale()),
            (2561, 1440)
        );
    }

    #[test]
    fn modes_parse() {
        assert_eq!(Mode::parse("Quality"), Some(Mode::Quality));
        assert_eq!(
            Mode::parse(" ultra-performance "),
            Some(Mode::UltraPerformance)
        );
        assert_eq!(
            Mode::parse("ultra_performance"),
            Some(Mode::UltraPerformance)
        );
        assert_eq!(Mode::parse("perf"), Some(Mode::Performance));
        assert_eq!(Mode::parse("DLAA"), Some(Mode::Dlaa));
        assert_eq!(Mode::parse("max"), None);
        assert_eq!(
            [
                Mode::Quality,
                Mode::Balanced,
                Mode::Performance,
                Mode::UltraPerformance,
                Mode::Dlaa
            ]
            .map(Mode::perf_quality),
            [2, 1, 0, 3, 5]
        );
    }

    #[test]
    fn the_phase_count_is_fidelityfx_s_and_never_zero() {
        assert_eq!(jitter_phase_count(1280, 1920), 18);
        assert_eq!(jitter_phase_count(1707, 2560), 17);
        assert_eq!(jitter_phase_count(1280, 2560), 32);
        assert_eq!(jitter_phase_count(2560, 2560), 8);
        // A display smaller than a third of the render size gave 0.
        assert_eq!(jitter_phase_count(2560, 800), 1);
        assert_eq!(jitter_phase_count(0, 2560), 8);
        assert_eq!(jitter_phase_count(1280, 0), 8);
    }

    #[test]
    fn jitter_offsets_follow_halton_2_3() {
        assert_eq!(jitter_offset(0, 8), (0.0, 1.0 / 3.0 - 0.5));
        assert_eq!(jitter_offset(1, 8), (-0.25, 2.0 / 3.0 - 0.5));
        assert_eq!(jitter_offset(8, 8), jitter_offset(0, 8));
        // A zero count is one phase, not a division by zero.
        assert_eq!(jitter_offset(5, 0), jitter_offset(0, 1));
        for i in 0..64 {
            let (x, y) = jitter_offset(i, 32);
            assert!((-0.5..0.5).contains(&x) && (-0.5..0.5).contains(&y));
        }
    }

    #[test]
    fn flags_map_to_ngx() {
        // The title's 0x29: HDR, inverted depth, auto exposure; motion at
        // render size without jitter.
        let title = Flags {
            hdr: true,
            depth_inverted: true,
            auto_exposure: true,
            ..Flags::default()
        };
        assert_eq!(title.ngx(), 1 | 2 | 8 | 64);
        let other = Flags {
            motion_at_display: true,
            motion_jittered: true,
            ..Flags::default()
        };
        assert_eq!(other.ngx(), 4);
    }

    #[test]
    fn render_is_clamped_to_the_feature() {
        assert_eq!(clamp_render((0, 0), (1707, 960)), (1707, 960));
        assert_eq!(clamp_render((1280, 720), (1707, 960)), (1280, 720));
        assert_eq!(clamp_render((2560, 1440), (1707, 960)), (1707, 960));
        assert_eq!(nonzero(0.0), 1.0);
        assert_eq!(nonzero(0.5), 0.5);
    }

    #[test]
    fn presets_parse() {
        assert_eq!(Preset::parse("M"), Some(Preset::M));
        assert_eq!(Preset::parse(" l "), Some(Preset::L));
        assert_eq!(Preset::parse("K"), Some(Preset::K));
        assert_eq!(Preset::parse("j"), Some(Preset::J));
        assert_eq!(Preset::parse("Preset M"), Some(Preset::M));
        assert_eq!(Preset::parse("preset_k"), None);
        assert_eq!(Preset::parse("Default"), Some(Preset::Default));
        assert_eq!(Preset::parse("0"), Some(Preset::Default));
        // Gone, deprecated or falling back to the default in the SDK.
        for gone in ["A", "D", "E", "F", "G", "N", "O", "Z", "MM", "", "4.5"] {
            assert_eq!(Preset::parse(gone), None, "{gone}");
        }
        // NVSDK_NGX_DLSS_Hint_Render_Preset's values.
        assert_eq!(
            [Preset::Default, Preset::J, Preset::K, Preset::L, Preset::M].map(Preset::ngx),
            [0, 10, 11, 12, 13]
        );
    }

    #[test]
    fn the_preset_is_dlss_4_5_s_where_the_dll_has_it() {
        let v = |a, b, c| Some(Version([a, b, c, 0]));
        // None asked: M from 310.5.0 (the user's 310.9.1), else the DLL's pick.
        assert_eq!(Preset::pick(None, v(310, 9, 1)), Ok(Preset::M));
        assert_eq!(Preset::pick(None, v(310, 5, 0)), Ok(Preset::M));
        assert_eq!(Preset::pick(Some(" "), v(310, 9, 1)), Ok(Preset::M));
        assert_eq!(Preset::pick(None, v(310, 4, 0)), Ok(Preset::Default));
        assert_eq!(Preset::pick(None, v(3, 10, 0)), Ok(Preset::Default));
        assert_eq!(Preset::pick(None, None), Ok(Preset::Default));
        // Asked: as asked, whatever the DLL.
        assert_eq!(Preset::pick(Some("k"), v(310, 9, 1)), Ok(Preset::K));
        assert_eq!(
            Preset::pick(Some("default"), v(310, 9, 1)),
            Ok(Preset::Default)
        );
        assert_eq!(Preset::pick(Some("L"), v(310, 2, 1)), Ok(Preset::L));
        let why = Preset::pick(Some("E"), v(310, 9, 1)).unwrap_err();
        assert!(why.contains("VICTORY_DLSS_PRESET=E"), "{why}");
        // An older DLL is said not to run DLSS 4.5's presets.
        assert_eq!(Preset::M.unsupported(v(310, 9, 1)), None);
        assert_eq!(Preset::K.unsupported(v(310, 2, 1)), None);
        assert_eq!(Preset::Default.unsupported(None), None);
        let why = Preset::L.unsupported(v(310, 2, 1)).unwrap();
        assert!(
            why.contains("310.2.1.0") && why.contains("310.5.0.0"),
            "{why}"
        );
        assert!(Preset::M.unsupported(None).is_some());
        assert_eq!(Version([310, 9, 1, 0]).to_string(), "310.9.1.0");
        assert!(Version([310, 10, 0, 0]) > Version([310, 9, 16, 0]));
    }

    #[test]
    fn readiness_falls_back_when_something_is_missing() {
        let dir = std::env::temp_dir().join(format!("victory-dlss-ready-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join(MODEL_FILE);
        std::fs::write(&model, b"not a dll").unwrap();
        let wrong = dir.join("dlss.dll");
        std::fs::write(&wrong, b"not a dll").unwrap();
        let core = || Ok(PathBuf::from("C:/driver/_nvngx.dll"));
        const NEW: Option<Version> = Some(Version([310, 9, 1, 0]));
        let new = |_: &Path| NEW;
        let ready = |m: Mode, p: Preset, model: &Path, version: Option<Version>| {
            Readiness::Ready(Setup {
                mode: m,
                preset: p,
                model: model.to_owned(),
                version,
                core: "C:/driver/_nvngx.dll".into(),
                rr: None,
            })
        };
        let check = |switch, mode, preset, model: Option<&Path>| {
            check(switch, mode, preset, model, new, core)
        };
        assert_eq!(check(None, None, None, Some(&model)), Readiness::Off);
        assert_eq!(check(Some("0"), None, None, Some(&model)), Readiness::Off);
        assert_eq!(
            check(Some("1"), None, None, Some(&model)),
            ready(Mode::Quality, Preset::M, &model, NEW)
        );
        // The folder names the model too.
        assert_eq!(
            check(Some("1"), Some("performance"), Some("K"), Some(&dir)),
            ready(Mode::Performance, Preset::K, &model, NEW)
        );
        assert_eq!(
            check(Some("1"), Some("dlaa"), Some("default"), Some(&model)),
            ready(Mode::Dlaa, Preset::Default, &model, NEW)
        );
        // The version is read from the model itself; without one, the DLL picks.
        let mut read = None;
        assert_eq!(
            super::check(
                Some("1"),
                None,
                None,
                Some(&dir),
                |p| {
                    read = Some(p.to_owned());
                    None
                },
                core
            ),
            ready(Mode::Quality, Preset::Default, &model, None)
        );
        assert_eq!(read.as_deref(), Some(model.as_path()));
        let unusable = |r: Readiness, says: &str| match r {
            Readiness::Unusable(why) => assert!(why.contains(says), "{why}"),
            other => panic!("{other:?}"),
        };
        unusable(
            check(Some("1"), None, None, None),
            "VICTORY_DLSS_DLL is not set",
        );
        unusable(
            check(Some("1"), None, None, Some(&wrong)),
            "only a file named nvngx_dlss.dll",
        );
        unusable(
            check(
                Some("1"),
                None,
                None,
                Some(&dir.join("gone").join(MODEL_FILE)),
            ),
            "is not there",
        );
        unusable(
            check(Some("1"), Some("fast"), None, Some(&model)),
            "VICTORY_DLSS_MODE=fast",
        );
        unusable(
            check(Some("1"), None, Some("X"), Some(&model)),
            "VICTORY_DLSS_PRESET=X",
        );
        unusable(
            super::check(Some("1"), None, None, Some(&model), new, || {
                Err("no NGXCore key".into())
            }),
            "no NGXCore key",
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ray_reconstruction_presets_parse() {
        assert_eq!(RrPreset::pick(None), Ok(RrPreset::Default));
        assert_eq!(RrPreset::pick(Some(" ")), Ok(RrPreset::Default));
        assert_eq!(RrPreset::pick(Some("D")), Ok(RrPreset::D));
        assert_eq!(RrPreset::pick(Some("preset e")), Ok(RrPreset::E));
        assert_eq!(RrPreset::pick(Some("default")), Ok(RrPreset::Default));
        let why = RrPreset::pick(Some("M")).unwrap_err();
        assert!(why.contains("VICTORY_DLSS_RR_PRESET=M"), "{why}");
        assert_eq!(
            [RrPreset::Default, RrPreset::D, RrPreset::E].map(RrPreset::ngx),
            [0, 4, 5]
        );
        assert_eq!(
            (
                Kind::SuperResolution.feature(),
                Kind::RayReconstruction(RrPreset::D).feature()
            ),
            (1, 13)
        );
    }

    #[test]
    fn ray_reconstruction_is_off_unless_asked_and_its_model_is_there() {
        let dir = std::env::temp_dir().join(format!("victory-dlss-rr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join(RR_MODEL_FILE);
        std::fs::write(&model, b"not a dll").unwrap();
        let v = |_: &Path| Some(Version([310, 9, 16, 0]));
        assert_eq!(check_rr(None, Some(&model), None, v), Ok(None));
        assert_eq!(check_rr(Some("0"), Some(&model), None, v), Ok(None));
        let asked = check_rr(Some("1"), Some(&dir), Some("E"), v)
            .unwrap()
            .unwrap();
        assert_eq!(
            asked,
            RrSetup {
                model: model.clone(),
                version: Some(Version([310, 9, 16, 0])),
                preset: RrPreset::E,
            }
        );
        let why = check_rr(Some("1"), None, None, v).unwrap_err();
        assert!(why.contains("VICTORY_DLSS_RR_DLL is not set"), "{why}");
        // The super resolution model is not ray reconstruction's.
        let wrong = dir.join(MODEL_FILE);
        std::fs::write(&wrong, b"not a dll").unwrap();
        let why = check_rr(Some("1"), Some(&wrong), None, v).unwrap_err();
        assert!(why.contains("only a file named nvngx_dlssd.dll"), "{why}");
        let why = check_rr(
            Some("1"),
            Some(&dir.join("gone").join(RR_MODEL_FILE)),
            None,
            v,
        )
        .unwrap_err();
        assert!(why.contains("is not there"), "{why}");
        let why = check_rr(Some("1"), Some(&model), Some("Z"), v).unwrap_err();
        assert!(why.contains("VICTORY_DLSS_RR_PRESET=Z"), "{why}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
