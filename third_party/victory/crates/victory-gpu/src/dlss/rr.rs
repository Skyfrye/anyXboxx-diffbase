//! DLSS ray reconstruction's guides, and its evaluation in place of the
//! title's upscaler (`VICTORY_DLSS_RR=1`, see the parent module).
//!
//! Ray reconstruction takes the frame's colour before denoising and replaces
//! the denoisers of the ray-traced light as well as the upscaler. Where it
//! runs: at the title's FidelityFX upscale dispatch, as DLSS's super
//! resolution does, with the same colour, depth, motion vectors, exposure
//! and output. What it needs besides, made here by a pass of ours
//! ([`SOURCE`]) recorded just before the evaluation, at the render size.
//! Each guide has a stand-in (the default) and the title's own, by a switch;
//! `VICTORY_DLSS_RR_GUIDES=title` takes the title's for all of them (each
//! switch below still decides its own guide when set):
//!
//! - diffuse albedo: the title's G-buffer target that holds the surfaces'
//!   colour (its first, sRGB, `VICTORY_DLSS_RR_ALBEDO=<index>`), as the
//!   deferred programs last drew to it ([`gbuffer_drawn`]); a grey stand-in
//!   while none was seen. The deferred programs write the base colour times
//!   one minus the metalness there: a diffuse albedo as NGX means it.
//! - normals (`VICTORY_DLSS_RR_NORMALS`): `depth` (stand-in), from the
//!   depth's slopes in view space; or `gbuffer[:<index>]`, the G-buffer's
//!   second target ([`decode_normal`]): the deferred programs store the
//!   shading normal in its green, blue and alpha bytes as one 24-bit word,
//!   two 12-bit halves of an octahedral map (`round down(e * 2047.5 +
//!   2047.5)`, the first axis in the high half). The space those normals are
//!   in is the vertex programs' (world space, by every sign; their view
//!   matrix is not known here, see the camera), so they are turned into view
//!   space by a rotation fitted each frame ([`nearest_orthogonal`]): the
//!   orthogonal matrix that best takes them onto the depth's normals over
//!   the flat pixels of the frame (a 3x3 sum of outer products on the card,
//!   then its polar factor by Newton's iteration). A fit too poor (mean
//!   agreement under 0.6) or not made yet leaves the depth's normals in
//!   their place; `VICTORY_DLSS_RR_SHOW=agreement` shows how well they agree.
//! - roughness (`VICTORY_DLSS_RR_ROUGHNESS`): one value for every surface
//!   (`0.5` by default), or `gbuffer`: one minus the normals target's red,
//!   which the deferred programs write as one minus their roughness (after
//!   their own specular anti-aliasing). Packed in the normals' alpha.
//! - specular albedo (`VICTORY_DLSS_RR_SPECULAR`): `dielectric` (F0 0.04),
//!   or `gbuffer[:<index>]`: the reflectance at normal incidence from the
//!   G-buffer's third target, which the deferred programs write as
//!   `sqrt(1 - sqrt(1 - F0))` per channel ([`decode_f0`]); either way turned
//!   into the share of light reflected towards the eye by the usual analytic
//!   fit of the split-sum's lookup (Karis, "Physically Based Shading on
//!   Mobile", 2014).
//! - the reflections' hit distance: none (optional to NGX).
//! - the camera (`VICTORY_DLSS_RR_CAMERA`): `standin`, a projection made
//!   from the field of view the stand-in for the indirect light takes
//!   (`crate::ambient`: tan 0.45, near 0.1, inverted infinite depth); or
//!   `title`, the projection from what the title gives its upscaler in each
//!   dispatch (FidelityFX's near and far planes and vertical field of view;
//!   [`Lens::of`] checks them, the stand-in stays for values out of range).
//!   World-to-view stays the identity: the title gives its upscaler no view
//!   matrix, and the guides are in view space (normals turned as above).
//!
//! What it does not do: the title still denoises its ray-traced light itself
//! (screen probes' temporal resolve, `CS_ScreenProbes_TemporalResolve_*`; the
//! reflections' `CS_TemporalResolve2_Opaque` and the spatial filters after
//! them) before it composes the colour ray reconstruction gets.
//! `VICTORY_DLSS_RR_SKIP_DENOISE` ([`skips_denoiser`]) leaves those
//! dispatches idle to see what ray reconstruction makes without them.
//!
//! `VICTORY_DLSS_RR_SHOW=<guide>[,<guide>...][@<from s>/<slot s>]` writes a
//! guide over the output after the evaluation, to check it in captures:
//! `albedo`, `normals`, `specular`, `roughness`, `agreement`; with `@`, from
//! that many seconds after the switch was read, each guide for a slot of
//! that many seconds in turn, then the picture again.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use super::{Camera, Feature, Frame, Guides, Inputs};
use crate::external::READ;

/// A ray reconstruction feature was made: the deferred programs' targets
/// are noted from now on.
static WATCHING: AtomicBool = AtomicBool::new(false);

pub(super) fn watch() {
    WATCHING.store(true, Ordering::Relaxed);
}

/// Whether draws of the G-buffer's programs are to be noted
/// ([`gbuffer_drawn`]): for ray reconstruction, or for the traced estimate
/// of the indirect light (`crate::ambient::traced`), which reads them too.
pub(crate) fn watching() -> bool {
    WATCHING.load(Ordering::Relaxed) || crate::ambient::traced_wanted()
}

/// When ray reconstruction was asked for: the clock of
/// `VICTORY_DLSS_RR_SHOW`.
pub(super) fn started() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Whether the switch is on (read alone: shader containers are looked at
/// before NGX starts).
fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| super::switch("VICTORY_DLSS_RR").is_some_and(|v| v.trim() == "1"))
}

/// Whether a pixel program draws the G-buffer, by its name in the
/// container: the title's deferred programs (`PS_*Deferred*`). Looked at
/// only when ray reconstruction or the traced estimate is asked for.
pub(crate) fn gbuffer_program(container: &[u8]) -> bool {
    (asked() || crate::ambient::traced_wanted()) && is_gbuffer_program(container)
}

fn is_gbuffer_program(container: &[u8]) -> bool {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    has(b"Deferred") && !has(b"TL_PS_")
}

/// The title's denoising passes ray reconstruction would replace, by the
/// names in their containers (`VICTORY_DLSS_RR_SKIP_DENOISE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Skip {
    /// The screen probes' temporal resolve (`CS_ScreenProbes_TemporalResolve_*`).
    probes: bool,
    /// The reflections' temporal resolve (`CS_TemporalResolve2_Opaque*`).
    reflections: bool,
    /// The spatial filters after them (the probes' radiance filter and the
    /// reflections' `CS_SpatialFilter_*`).
    spatial: bool,
}

impl Skip {
    /// `0` or nothing: none; `1`: both temporal resolves; else a list of
    /// `probes`, `reflections`, `spatial`.
    fn parse(spec: &str) -> Result<Skip, String> {
        let spec = spec.trim();
        let mut skip = Skip::default();
        match spec {
            "" | "0" => return Ok(skip),
            "1" => {
                skip.probes = true;
                skip.reflections = true;
                return Ok(skip);
            }
            _ => {}
        }
        for part in spec.split(',') {
            match part.trim().to_ascii_lowercase().as_str() {
                "probes" => skip.probes = true,
                "reflections" => skip.reflections = true,
                "spatial" => skip.spatial = true,
                other => {
                    return Err(format!(
                        "VICTORY_DLSS_RR_SKIP_DENOISE: {other:?} is none of 1, probes, reflections, spatial"
                    ));
                }
            }
        }
        Ok(skip)
    }

    fn names(&self) -> Vec<&'static [u8]> {
        let mut names: Vec<&'static [u8]> = Vec::new();
        if self.probes {
            names.push(b"CS_ScreenProbes_TemporalResolve");
        }
        if self.reflections {
            names.push(b"CS_TemporalResolve2_Opaque");
        }
        if self.spatial {
            names.push(b"CS_ScreenProbes_RadianceSpatialFilter");
            names.push(b"CS_SpatialFilter_");
        }
        names
    }

    /// The name of the pass `container` is, if it is one left out.
    fn matching(&self, container: &[u8]) -> Option<&'static [u8]> {
        self.names()
            .into_iter()
            .find(|name| container.windows(name.len()).any(|w| w == *name))
    }
}

fn skip() -> &'static Skip {
    static SKIP: OnceLock<Skip> = OnceLock::new();
    SKIP.get_or_init(|| {
        let spec = std::env::var("VICTORY_DLSS_RR_SKIP_DENOISE").unwrap_or_default();
        let skip = Skip::parse(&spec).unwrap_or_else(|why| {
            tracing::warn!(%why, "DLSS ray reconstruction: the title's denoisers run");
            Skip::default()
        });
        if skip != Skip::default() {
            tracing::info!(?skip, "DLSS ray reconstruction: the title's denoisers left idle");
            println!("dlss rr        the title's denoisers left idle: {skip:?}");
        }
        skip
    })
}

/// Whether a compute program is one of the title's denoisers left idle for
/// ray reconstruction (`VICTORY_DLSS_RR_SKIP_DENOISE`, off by default; only
/// with `VICTORY_DLSS_RR=1`): its pipeline is made and bound as any other,
/// its dispatches run no groups (`crate::pipeline::is_idle`). What they
/// would have written then holds what it held before (the textures' first
/// contents, or the last frame they ran), so the light the composite reads
/// from them stops changing: ray reconstruction then gets the colour the
/// title composes from the probes' and the reflections' last results, not
/// their noisy rays. This is a diagnostic of what is left once they are
/// gone; feeding ray reconstruction the raw rays needs their inputs bound in
/// their place (a pass of ours copying the traced signal to the resolved
/// one), which their bindings (a dispatch dump) would show. Ray
/// reconstruction failing later leaves them idle all the same.
pub(crate) fn skips_denoiser(container: &[u8]) -> bool {
    if !asked() {
        return false;
    }
    let Some(name) = skip().matching(container) else {
        return false;
    };
    static SAID: Mutex<Vec<&'static [u8]>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&name) {
        said.push(name);
        let name = String::from_utf8_lossy(name);
        tracing::info!(%name, "DLSS ray reconstruction: a denoiser of the title's left idle");
        println!("dlss rr        idle: {name}*");
    }
    true
}

/// The G-buffer targets the deferred programs last drew to (the title's
/// textures, our console objects), and its depth.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GBuffer {
    targets: Vec<usize>,
    depth: usize,
}

static GBUFFER: Mutex<Option<GBuffer>> = Mutex::new(None);
/// The first target, the count and the depth of the set last noted: most
/// draws change nothing, and take no lock.
static LAST: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// A draw of a G-buffer program (`gbuffer_program`) with `targets` and
/// `depth` bound. A set of fewer targets with the same first one (the
/// foliage's three of the six) leaves the larger.
pub(crate) fn gbuffer_drawn(targets: &[usize], depth: usize) {
    if !watching() || targets.len() < 3 || targets[0] == 0 {
        return;
    }
    let key = [targets[0], targets.len(), depth];
    if LAST
        .iter()
        .zip(key)
        .all(|(l, k)| l.load(Ordering::Relaxed) == k)
    {
        return;
    }
    for (l, k) in LAST.iter().zip(key) {
        l.store(k, Ordering::Relaxed);
    }
    let mut gbuffer = GBUFFER.lock().unwrap_or_else(|e| e.into_inner());
    let new = GBuffer {
        targets: targets.to_vec(),
        depth,
    };
    if gbuffer.as_ref().is_some_and(|g| keeps(g, &new)) {
        return;
    }
    say_gbuffer(&new);
    *gbuffer = Some(new);
}

/// Whether `kept` stays in place of `new`: the same set or a larger one of
/// the same first target and depth.
fn keeps(kept: &GBuffer, new: &GBuffer) -> bool {
    kept == new
        || (kept.targets[0] == new.targets[0]
            && kept.depth == new.depth
            && kept.targets.len() > new.targets.len())
}

/// The first few sets, with their formats: which target is which is read
/// from here.
fn say_gbuffer(g: &GBuffer) {
    static SAID: AtomicUsize = AtomicUsize::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) >= 6 {
        return;
    }
    let of = |t: usize| {
        crate::external::host_texture(t as *const _).map_or("not a texture".to_owned(), |h| {
            format!("{}x{} format {}", h.width, h.height, h.format)
        })
    };
    let targets: Vec<String> = g.targets.iter().map(|&t| of(t)).collect();
    tracing::info!(
        ?targets,
        depth = of(g.depth),
        "DLSS ray reconstruction: the G-buffer's targets"
    );
    println!(
        "dlss rr        G-buffer: {} targets [{}], depth {}",
        g.targets.len(),
        targets.join("; "),
        of(g.depth)
    );
}

/// Where the roughness comes from.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Roughness {
    /// One value for every surface.
    Fixed(f32),
    /// One minus the normals target's red.
    GBuffer,
}

/// Where the projection comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CameraFrom {
    StandIn,
    Title,
}

/// What the switches set.
#[derive(Debug, Clone, PartialEq)]
struct Settings {
    /// The G-buffer target the diffuse albedo is taken from (none: grey).
    albedo: Option<usize>,
    /// The G-buffer target the normals (and the roughness, if from there)
    /// are decoded from.
    normals_target: usize,
    /// Whether the normals are the G-buffer's (else the depth's).
    gbuffer_normals: bool,
    roughness: Roughness,
    /// The G-buffer target the reflectance at normal incidence is decoded
    /// from (none: a dielectric's 0.04).
    specular: Option<usize>,
    camera: CameraFrom,
    show: Show,
}

/// `VICTORY_DLSS_RR_SHOW`.
#[derive(Debug, Clone, PartialEq, Default)]
struct Show {
    /// Guides, as [`SOURCE`]'s `show` numbers them (1 albedo, 2 normals, 3
    /// specular albedo, 4 roughness, 5 the agreement of the G-buffer's
    /// turned normals with the depth's).
    guides: Vec<u32>,
    /// From when, and for how long each (none: the first, always).
    slots: Option<(f32, f32)>,
}

impl Show {
    fn parse(spec: &str) -> Result<Show, String> {
        let spec = spec.trim();
        if spec.is_empty() || spec == "0" {
            return Ok(Show::default());
        }
        let (list, slots) = match spec.split_once('@') {
            Some((list, slots)) => {
                let (from, each) = slots.split_once('/').ok_or_else(|| {
                    format!("VICTORY_DLSS_RR_SHOW={spec}: expected @<from s>/<slot s>")
                })?;
                let num = |t: &str| {
                    t.trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                };
                match (num(from), num(each)) {
                    (Some(from), Some(each)) if each > 0.0 => (list, Some((from, each))),
                    _ => {
                        return Err(format!(
                            "VICTORY_DLSS_RR_SHOW={spec}: expected @<from s>/<slot s>"
                        ));
                    }
                }
            }
            None => (spec, None),
        };
        let guides = list
            .split(',')
            .map(|g| match g.trim().to_ascii_lowercase().as_str() {
                "albedo" | "diffuse" => Ok(1),
                "normals" | "normal" => Ok(2),
                "specular" => Ok(3),
                "roughness" => Ok(4),
                "agreement" | "fit" => Ok(5),
                other => Err(format!(
                    "VICTORY_DLSS_RR_SHOW: {other:?} is none of albedo, normals, specular, roughness, agreement"
                )),
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Show { guides, slots })
    }

    /// The guide to show `seconds` after the clock started (0: none).
    fn at(&self, seconds: f32) -> u32 {
        match self.slots {
            _ if self.guides.is_empty() => 0,
            None => self.guides[0],
            Some((from, each)) if seconds >= from => {
                let slot = ((seconds - from) / each) as usize;
                self.guides.get(slot).copied().unwrap_or(0)
            }
            Some(_) => 0,
        }
    }
}

/// The G-buffer target a `gbuffer[:<index>]` value names, `default` without
/// an index; `None` for the stand-in's word (`standin`); an error otherwise.
fn gbuffer_choice(
    name: &str,
    value: &str,
    stand_in: &str,
    default: usize,
) -> Result<Option<usize>, String> {
    let v = value.trim().to_ascii_lowercase();
    if v == stand_in {
        return Ok(None);
    }
    match v.strip_prefix("gbuffer") {
        Some("") => Ok(Some(default)),
        Some(rest) => rest
            .strip_prefix(':')
            .and_then(|i| i.trim().parse().ok())
            .map(Some)
            .ok_or_else(|| format!("{name}={value}: expected {stand_in}, gbuffer or gbuffer:<index>")),
        None => Err(format!(
            "{name}={value}: expected {stand_in}, gbuffer or gbuffer:<index>"
        )),
    }
}

/// The settings from the switches `var` reads (unset or empty: the
/// default, which `VICTORY_DLSS_RR_GUIDES=title` makes the title's); what is
/// not understood is warned of and left at the default.
fn parse_settings(var: impl Fn(&str) -> Option<String>) -> Settings {
    let set = |n: &str| var(n).filter(|v| !v.trim().is_empty());
    let warn = |why: String| tracing::warn!(%why, "DLSS ray reconstruction: a guide's switch");
    let title = match set("VICTORY_DLSS_RR_GUIDES").map(|v| v.trim().to_ascii_lowercase()) {
        None => false,
        Some(v) if v == "title" => true,
        Some(v) if v == "standin" => false,
        Some(v) => {
            warn(format!("VICTORY_DLSS_RR_GUIDES={v}: expected title or standin"));
            false
        }
    };
    let albedo = match set("VICTORY_DLSS_RR_ALBEDO").as_deref().map(str::trim) {
        None => Some(0),
        Some("none") => None,
        Some(n) => n.parse().ok(),
    };
    const NORMALS: usize = 1;
    const SPECULAR: usize = 2;
    let (gbuffer_normals, normals_target) = match set("VICTORY_DLSS_RR_NORMALS") {
        None => (title, NORMALS),
        Some(v) => match gbuffer_choice("VICTORY_DLSS_RR_NORMALS", &v, "depth", NORMALS) {
            Ok(Some(i)) => (true, i),
            Ok(None) => (false, NORMALS),
            Err(why) => {
                warn(why);
                (title, NORMALS)
            }
        },
    };
    let fixed = Roughness::Fixed(0.5);
    let roughness = match set("VICTORY_DLSS_RR_ROUGHNESS") {
        None if title => Roughness::GBuffer,
        None => fixed,
        Some(v) if v.trim().eq_ignore_ascii_case("gbuffer") => Roughness::GBuffer,
        Some(v) => match v.trim().parse::<f32>() {
            Ok(r) if (0.0..=1.0).contains(&r) => Roughness::Fixed(r),
            _ => {
                warn(format!(
                    "VICTORY_DLSS_RR_ROUGHNESS={v}: expected 0 to 1 or gbuffer"
                ));
                fixed
            }
        },
    };
    let specular = match set("VICTORY_DLSS_RR_SPECULAR") {
        None => title.then_some(SPECULAR),
        Some(v) => gbuffer_choice("VICTORY_DLSS_RR_SPECULAR", &v, "dielectric", SPECULAR)
            .unwrap_or_else(|why| {
                warn(why);
                title.then_some(SPECULAR)
            }),
    };
    let default_camera = if title {
        CameraFrom::Title
    } else {
        CameraFrom::StandIn
    };
    let camera = match set("VICTORY_DLSS_RR_CAMERA").map(|v| v.trim().to_ascii_lowercase()) {
        None => default_camera,
        Some(v) if v == "title" => CameraFrom::Title,
        Some(v) if v == "standin" => CameraFrom::StandIn,
        Some(v) => {
            warn(format!("VICTORY_DLSS_RR_CAMERA={v}: expected title or standin"));
            default_camera
        }
    };
    let show = Show::parse(&var("VICTORY_DLSS_RR_SHOW").unwrap_or_default()).unwrap_or_else(|why| {
        tracing::warn!(%why, "DLSS ray reconstruction: no guide shown");
        Show::default()
    });
    Settings {
        albedo,
        normals_target,
        gbuffer_normals,
        roughness,
        specular,
        camera,
        show,
    }
}

fn settings() -> &'static Settings {
    static SET: OnceLock<Settings> = OnceLock::new();
    SET.get_or_init(|| {
        let set = parse_settings(|n| std::env::var(n).ok());
        tracing::info!(?set, "DLSS ray reconstruction: guides");
        set
    })
}

/// The field of view and near plane taken for the camera (as
/// `crate::ambient`'s stand-in does).
const TAN_Y: f32 = 0.45;
const NEAR: f32 = 0.1;

/// The terms of a projection: the tangent of half the vertical field of
/// view, the near plane and the far plane (none: infinitely far), in the
/// title's units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Lens {
    tan_y: f32,
    near: f32,
    far: Option<f32>,
}

/// The stand-in camera.
pub(super) const STAND_IN: Lens = Lens {
    tan_y: TAN_Y,
    near: NEAR,
    far: None,
};

impl Lens {
    /// The projection of the camera the title gave its upscaler, as
    /// FidelityFX reads it: the planes in either order (it takes the nearer
    /// as near), the vertical field of view in radians; a far plane over a
    /// million times the near one, or not finite, is taken as infinitely
    /// far. Values no camera has are refused.
    fn of(c: &Camera) -> Result<Lens, String> {
        let (near, far) = (c.near.min(c.far), c.near.max(c.far));
        if !(near.is_finite() && near > 0.0) {
            return Err(format!("near plane {near}"));
        }
        if !(far > near) {
            return Err(format!("far plane {far} not beyond the near one {near}"));
        }
        if !(c.fov_y.is_finite() && (0.05..=3.0).contains(&c.fov_y)) {
            return Err(format!("vertical field of view {} rad", c.fov_y));
        }
        let far = (far.is_finite() && far <= near * 1e6).then_some(far);
        Ok(Lens {
            tan_y: (c.fov_y * 0.5).tan(),
            near,
            far,
        })
    }

    /// The far plane as [`SOURCE`] takes it (0: infinitely far).
    fn far_word(&self) -> f32 {
        self.far.unwrap_or(0.0)
    }

    /// The distance from the eye of a point at inverted depth `d` (1 at the
    /// near plane, 0 at the far one), as [`SOURCE`]'s `view_z` reckons it.
    #[cfg(test)]
    fn view_z(&self, d: f32) -> f32 {
        let d = d.max(1e-7);
        match self.far {
            Some(f) => self.near * f / ((f - self.near) * d + self.near),
            None => (self.near / d).min(10000.0),
        }
    }
}

/// The projection of `lens` at `aspect` (width over height): row-major for
/// row vectors, view space x right, y up, z away from the eye, depth
/// inverted (1 at the near plane, 0 at the far one or at infinity).
pub(super) fn projection(aspect: f32, lens: &Lens) -> [f32; 16] {
    let (sx, sy) = (1.0 / (lens.tan_y * aspect), 1.0 / lens.tan_y);
    let n = lens.near;
    let (a, b) = match lens.far {
        Some(f) => (-n / (f - n), n * f / (f - n)),
        None => (0.0, n),
    };
    [
        sx, 0.0, 0.0, 0.0, //
        0.0, sy, 0.0, 0.0, //
        0.0, 0.0, a, 1.0, //
        0.0, 0.0, b, 0.0,
    ]
}

/// The stand-in camera's projection at `aspect`.
#[cfg(test)]
pub(super) fn view_to_clip(aspect: f32) -> [f32; 16] {
    projection(aspect, &STAND_IN)
}

pub(super) const IDENTITY: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

/// The lens this frame's guides and NGX take, and says once what it is.
fn lens(frame: &Frame) -> Lens {
    static SAID: AtomicBool = AtomicBool::new(false);
    let say = |what: String| {
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::info!("DLSS ray reconstruction: the camera: {what}");
            println!("dlss rr        camera: {what}");
        }
    };
    if settings().camera == CameraFrom::StandIn {
        say("the stand-in (VICTORY_DLSS_RR_CAMERA=title takes the title's)".into());
        return STAND_IN;
    }
    match frame.camera.as_ref().map(Lens::of) {
        Some(Ok(lens)) => {
            let c = frame.camera.unwrap_or_default();
            say(format!(
                "the title's: near {} far {} vertical field of view {} rad (tan {:.4}{})",
                c.near,
                c.far,
                c.fov_y,
                lens.tan_y,
                if lens.far.is_none() { ", far plane taken as infinite" } else { "" }
            ));
            lens
        }
        Some(Err(why)) => {
            say(format!("the title's is refused ({why}): the stand-in"));
            STAND_IN
        }
        None => {
            say("the title gave none: the stand-in".into());
            STAND_IN
        }
    }
}

/// The deferred programs' normal: the green, blue and alpha bytes of the
/// normals target (one 24-bit word, low byte first) as two 12-bit halves of
/// an octahedral map, the first axis in the high half, each a value of -1
/// to 1 stored as `round down(e * 2047.5 + 2047.5)`; the third axis is the
/// one the map folds over. In the vertex programs' space (axes as stored).
/// [`SOURCE`]'s `title_normal` is this, for the tests.
#[cfg(test)]
pub(crate) fn decode_normal(g: u8, b: u8, a: u8) -> [f32; 3] {
    let w = u32::from(g) | u32::from(b) << 8 | u32::from(a) << 16;
    let half = |q: u32| (q as f32 + 0.5) / 2047.5 - 1.0;
    let (ex, ey) = (half(w >> 12), half(w & 0xfff));
    let mut v = [ex, ey, 1.0 - ex.abs() - ey.abs()];
    if v[2] < 0.0 {
        let sign = |x: f32| if x >= 0.0 { 1.0 } else { -1.0 };
        v = [(1.0 - ey.abs()) * sign(ex), (1.0 - ex.abs()) * sign(ey), v[2]];
    }
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    v.map(|c| c / l)
}

/// The title's side, for the tests: a unit normal to the three bytes its
/// deferred programs store.
#[cfg(test)]
pub(crate) fn encode_normal(n: [f32; 3]) -> (u8, u8, u8) {
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    let fold = (-n[2] / l1).clamp(0.0, 1.0);
    let axis = |c: f32| c / l1 + if c >= 0.0 { fold } else { -fold };
    let q = |e: f32| (e * 2047.5 + 2047.5) as u32;
    let w = q(axis(n[0])) << 12 | q(axis(n[1]));
    (w as u8, (w >> 8) as u8, (w >> 16) as u8)
}

/// The reflectance at normal incidence from the specular target's value
/// `e`, which the deferred programs store as `sqrt(1 - sqrt(1 - F0))`
/// ([`SOURCE`]'s `title_f0`).
#[cfg(test)]
fn decode_f0(e: f32) -> f32 {
    let e = e.clamp(0.0, 1.0);
    let x = 1.0 - e * e;
    1.0 - x * x
}

/// The orthogonal matrix nearest `m` (row-major), as [`SOURCE`]'s
/// `fit_solve` finds it: `m` scaled to unit size, then `X = (X + X^-T) / 2`
/// sixteen times. `None` for a matrix too near a singular one to say.
#[cfg(test)]
pub(crate) fn nearest_orthogonal(m: [[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let size = m.iter().flatten().map(|v| v * v).sum::<f32>().sqrt();
    if size <= 0.0 {
        return None;
    }
    let mut x = m.map(|r| r.map(|v| v / size));
    if dot(x[0], cross(x[1], x[2])).abs() < 0.01 {
        return None;
    }
    for _ in 0..16 {
        let c = [cross(x[1], x[2]), cross(x[2], x[0]), cross(x[0], x[1])];
        let det = dot(x[0], c[0]);
        for (row, c) in x.iter_mut().zip(c) {
            for (v, c) in row.iter_mut().zip(c) {
                *v = 0.5 * (*v + c / det);
            }
        }
    }
    Some(x)
}

/// The guides' pass: depth, the title's albedo, normals and specular
/// targets in (t0-t3); normals with roughness, specular albedo, diffuse
/// albedo out (u0-u2); the output a guide is shown on (u3); the fit of the
/// G-buffer's normals to the view (u4, [`FIT_WORDS`] words).
pub(crate) const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=12, b0), DescriptorTable(SRV(t0, numDescriptors=4)), DescriptorTable(UAV(u0, numDescriptors=5))"
cbuffer Set : register(b0) {
    uint width; uint height; float tan_y; float near;
    float far_plane; float roughness; uint flags; uint show;
    float grey; uint unused0; uint unused1; uint unused2;
};
Texture2D<float> depth : register(t0);
Texture2D<float4> albedo : register(t1);
Texture2D<float4> gnormals : register(t2);
Texture2D<float4> gspecular : register(t3);
RWTexture2D<float4> normals : register(u0);
RWTexture2D<float4> specular : register(u1);
RWTexture2D<float4> diffuse : register(u2);
RWTexture2D<float4> output : register(u3);
RWBuffer<uint> fit : register(u4);

#define HAS_ALBEDO 1u
#define GBUFFER_NORMALS 2u
#define GBUFFER_ROUGHNESS 4u
#define GBUFFER_SPECULAR 8u
#define RESET 16u

// The fit's words: nine sums of view normal times G-buffer normal (row,
// column; fixed point), the count of pixels summed; the rotation (nine
// floats, view = Q g), whether it holds, the mean agreement, the solves.
#define FIT_COUNT 9
#define FIT_Q 16
#define FIT_VALID 25
#define FIT_AGREEMENT 26
#define FIT_SOLVES 27
#define FIT_SCALE 256.0
#define FIT_MIN_PIXELS 4096u
#define FIT_MIN_AGREEMENT 0.6

// The distance from the eye at inverted depth d (far 0: infinitely far).
float view_z(float d) {
    d = max(d, 1e-7);
    return far_plane > 0.0 ? near * far_plane / ((far_plane - near) * d + near) : min(near / d, 10000.0);
}

// The point seen at a texel (x right, y up, z away from the eye).
float3 seen(int2 p) {
    float2 size = float2(width, height);
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = view_z(d);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

// The normal from the depth's slopes, facing the eye; whether the texel's
// neighbours lie on one plane with it (for the fit).
float3 depth_normal(int2 p, float3 c, out bool planar) {
    float3 l = seen(p + int2(-1, 0)), r = seen(p + int2(1, 0));
    float3 u = seen(p + int2(0, -1)), w = seen(p + int2(0, 1));
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(w.z - c.z) ? c - u : w - c;
    float bend = 0.01 * c.z;
    planar = abs((c.z - l.z) - (r.z - c.z)) < bend && abs((c.z - u.z) - (w.z - c.z)) < bend;
    float3 n = normalize(cross(dy, dx) + float3(0.0, 0.0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    return n;
}

// The deferred programs' normal (green, blue, alpha: a 24-bit word of two
// 12-bit octahedral halves, the first axis high), in their space.
float3 title_normal(float4 t) {
    uint3 b = uint3(round(saturate(t.gba) * 255.0));
    uint w = b.x | (b.y << 8) | (b.z << 16);
    float2 e = (float2(uint2(w >> 12, w & 0xfffu)) + 0.5) / 2047.5 - 1.0;
    float3 v = float3(e, 1.0 - abs(e.x) - abs(e.y));
    if (v.z < 0.0) {
        float2 s = float2(e.x >= 0.0 ? 1.0 : -1.0, e.y >= 0.0 ? 1.0 : -1.0);
        v.xy = (1.0 - abs(e.yx)) * s;
    }
    return normalize(v);
}

// The reflectance at normal incidence (stored as sqrt(1 - sqrt(1 - F0))).
float3 title_f0(float4 t) {
    float3 x = 1.0 - saturate(t.rgb) * saturate(t.rgb);
    return 1.0 - x * x;
}

float3x3 fit_rotation() {
    float3x3 q = (float3x3)0;
    [unroll] for (uint e = 0; e < 9; e++) q[e / 3][e % 3] = asfloat(fit[FIT_Q + e]);
    return q;
}

// The G-buffer's normal turned into view space, if the fit holds.
bool turned_normal(int2 p, out float3 n) {
    bool holds = fit[FIT_VALID] != 0;
    float3 g = title_normal(gnormals.Load(int3(p, 0)));
    n = holds ? normalize(mul(fit_rotation(), g)) : float3(0.0, 0.0, -1.0);
    return holds;
}

// The share of light a surface of reflectance f0 at normal incidence
// reflects towards the eye (the split sum's lookup, fitted: Karis 2014).
float3 specular_albedo(float3 f0, float r, float nov) {
    float4 c0 = float4(-1.0, -0.0275, -0.572, 0.022);
    float4 c1 = float4(1.0, 0.0425, 1.04, -0.04);
    float4 k = r * c0 + c1;
    float a004 = min(k.x * k.x, exp2(-9.28 * nov)) * k.x + k.y;
    float2 ab = float2(-1.04, 1.04) * a004 + k.zw;
    return saturate(f0 * ab.x + ab.y);
}

groupshared float sums[64][10];

// The sums of the fit over the flat pixels that face the eye.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void fit_gather(uint3 at : SV_DispatchThreadID, uint i : SV_GroupIndex) {
    float v[10] = { 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0 };
    if (at.x < width && at.y < height) {
        int2 p = int2(at.xy);
        float d = depth.Load(int3(p, 0));
        if (d > 0.0) {
            float3 c = seen(p);
            bool planar;
            float3 n = depth_normal(p, c, planar);
            if (planar && -dot(n, normalize(c)) > 0.2) {
                float3 g = title_normal(gnormals.Load(int3(p, 0)));
                [unroll] for (uint e = 0; e < 9; e++) v[e] = n[e / 3] * g[e % 3];
                v[9] = 1.0;
            }
        }
    }
    [unroll] for (uint f = 0; f < 10; f++) sums[i][f] = v[f];
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 32; s > 0; s >>= 1) {
        if (i < s) {
            [unroll] for (uint h = 0; h < 10; h++) sums[i][h] += sums[i + s][h];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (i == 0) {
        [unroll] for (uint j = 0; j < 9; j++) {
            InterlockedAdd(fit[j], asuint(int(round(sums[0][j] * FIT_SCALE))));
        }
        InterlockedAdd(fit[FIT_COUNT], uint(sums[0][9]));
    }
}

float3x3 inverse_transpose(float3x3 m) {
    float3x3 c;
    c[0] = cross(m[1], m[2]);
    c[1] = cross(m[2], m[0]);
    c[2] = cross(m[0], m[1]);
    return c / dot(m[0], c[0]);
}

// The rotation from the sums: the orthogonal matrix nearest them (their
// polar factor), with a tenth of the last one's weight when it held and
// the camera did not cut; the sums cleared for the next frame.
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void fit_solve() {
    float3x3 sum = (float3x3)0;
    [unroll] for (uint a = 0; a < 9; a++) sum[a / 3][a % 3] = float(asint(fit[a])) / FIT_SCALE;
    uint count = fit[FIT_COUNT];
    [unroll] for (uint b = 0; b < 10; b++) fit[b] = 0;
    float size = sqrt(dot(sum[0], sum[0]) + dot(sum[1], sum[1]) + dot(sum[2], sum[2]));
    if (count < FIT_MIN_PIXELS || size <= 0.0) return;
    float3x3 m = sum / size;
    if (fit[FIT_VALID] != 0 && (flags & RESET) == 0) m += 0.1 * fit_rotation();
    if (abs(determinant(m)) < 0.01) return;
    [loop] for (uint c = 0; c < 16; c++) m = 0.5 * (m + inverse_transpose(m));
    float agreement = (dot(m[0], sum[0]) + dot(m[1], sum[1]) + dot(m[2], sum[2])) / float(count);
    [unroll] for (uint o = 0; o < 9; o++) fit[FIT_Q + o] = asuint(m[o / 3][o % 3]);
    fit[FIT_VALID] = agreement > FIT_MIN_AGREEMENT ? 1u : 0u;
    fit[FIT_AGREEMENT] = asuint(agreement);
    fit[FIT_SOLVES] = fit[FIT_SOLVES] + 1;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void prepare(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float d = depth.Load(int3(p, 0));
    float3 c = seen(p);
    float3 n = float3(0.0, 0.0, -1.0);
    if (d > 0.0) {
        bool planar;
        n = depth_normal(p, c, planar);
        float3 t = float3(0.0, 0.0, -1.0);
        if ((flags & GBUFFER_NORMALS) != 0 && turned_normal(p, t)) n = t;
    }
    float r = roughness;
    if ((flags & GBUFFER_ROUGHNESS) != 0) r = saturate(1.0 - gnormals.Load(int3(p, 0)).r);
    normals[p] = float4(n, r);
    float3 a = (flags & HAS_ALBEDO) != 0 ? saturate(albedo.Load(int3(p, 0)).rgb) : grey.xxx;
    diffuse[p] = float4(a, 1.0);
    float3 f0 = (flags & GBUFFER_SPECULAR) != 0 ? title_f0(gspecular.Load(int3(p, 0))) : float3(0.04, 0.04, 0.04);
    float nov = saturate(dot(n, -normalize(c)));
    specular[p] = float4(specular_albedo(f0, r, max(nov, 1e-3)), 1.0);
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void show_guide(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 v = 0.0;
    if (show == 1) v = diffuse[p].rgb;
    else if (show == 2) v = normals[p].rgb * 0.5 + 0.5;
    else if (show == 3) v = specular[p].rgb;
    else if (show == 4) v = normals[p].aaa;
    else {
        // Grey: how far the turned G-buffer normal agrees with the depth's
        // (white: the same); red: no fit holds; blue: sky.
        float d = depth.Load(int3(p, 0));
        float3 t = float3(0.0, 0.0, -1.0);
        if (d <= 0.0) v = float3(0.0, 0.0, 0.5);
        else if (!turned_normal(p, t)) v = float3(1.0, 0.0, 0.0);
        else {
            bool planar;
            v = saturate(dot(t, depth_normal(p, seen(p), planar))).xxx;
        }
    }
    output[p] = float4(v, 1.0);
}
"#;

/// Descriptor sets in the pass's heap, used in turn: far more than lists in
/// flight.
const SETS: usize = 128;
/// Views a set holds: t0-t3, u0-u4.
const PER_SET: usize = 9;
/// The fit's words (`SOURCE`'s `FIT_*`).
const FIT_WORDS: u32 = 32;
const FIT_Q: usize = 16;
const FIT_VALID: usize = 25;
const FIT_AGREEMENT: usize = 26;
const FIT_SOLVES: usize = 27;
/// Evaluations between two looks at the fit (for the log).
const FIT_LOOK_EVERY: usize = 600;

/// `SOURCE`'s flags.
const HAS_ALBEDO: u32 = 1;
const GBUFFER_NORMALS: u32 = 2;
const GBUFFER_ROUGHNESS: u32 = 4;
const GBUFFER_SPECULAR: u32 = 8;
const RESET: u32 = 16;

struct Pass {
    root: ID3D12RootSignature,
    gather: ID3D12PipelineState,
    solve: ID3D12PipelineState,
    prepare: ID3D12PipelineState,
    show: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    step: usize,
    next: AtomicUsize,
    /// The fit's words, on the card (unordered access between evaluations).
    fit: ID3D12Resource,
    /// A copy of them the CPU reads now and then (mapped for good).
    look: ID3D12Resource,
    look_at: usize,
}

// SAFETY: D3D12 objects are free-threaded; `look_at` points into a mapped
// readback buffer the pass keeps.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: D3D12_HEAP_TYPE,
    bytes: u64,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: kind,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if kind == D3D12_HEAP_TYPE_DEFAULT {
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        } else {
            D3D12_RESOURCE_FLAG_NONE
        },
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation into our out value (a committed buffer starts
    // zeroed).
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            state,
            None,
            &mut made,
        )?;
    }
    made.ok_or_else(windows::core::Error::empty)
}

fn make(device: &ID3D12Device) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(SOURCE, entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let gather = pipeline(s!("fit_gather"))?;
    let solve = pipeline(s!("fit_solve"))?;
    let prepare = pipeline(s!("prepare"))?;
    let show = pipeline(s!("show_guide"))?;
    // SAFETY: plain creation and query.
    let (heap, step) = unsafe {
        (
            device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: (SETS * PER_SET) as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?,
            device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize,
        )
    };
    let bytes = u64::from(FIT_WORDS) * 4;
    let fit = buffer(
        device,
        D3D12_HEAP_TYPE_DEFAULT,
        bytes,
        D3D12_RESOURCE_STATE_COMMON,
    )?;
    let look = buffer(
        device,
        D3D12_HEAP_TYPE_READBACK,
        bytes,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )?;
    let mut at = std::ptr::null_mut();
    // SAFETY: a readback buffer, mapped for good (read only by the CPU).
    unsafe { look.Map(0, None, Some(&mut at))? };
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        gather,
        solve,
        prepare,
        show,
        heap,
        step,
        next: AtomicUsize::new(0),
        fit,
        look,
        look_at: at as usize,
    })
}

fn pass() -> Result<&'static Pass, String> {
    static PASS: OnceLock<Result<Pass, String>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = crate::host::host().ok_or("no host GPU")?;
        make(&host.device).map_err(|e| format!("the guides' pass did not build: {e}"))
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// What the last copy of the fit says, for the log: read without waiting
/// for the card (the copy was recorded 540 evaluations before; a copy
/// being written would read as an odd line, nothing worse).
fn say_fit(p: &Pass) {
    let words: Vec<u32> = (0..FIT_WORDS as usize)
        // SAFETY: inside the mapped buffer of `FIT_WORDS` words.
        .map(|k| unsafe { std::ptr::read_volatile((p.look_at as *const u32).add(k)) })
        .collect();
    if words[FIT_SOLVES] == 0 {
        return;
    }
    let q: Vec<String> = words[FIT_Q..FIT_Q + 9]
        .iter()
        .map(|w| format!("{:.3}", f32::from_bits(*w)))
        .collect();
    let agreement = f32::from_bits(words[FIT_AGREEMENT]);
    let holds = words[FIT_VALID] != 0;
    tracing::info!(
        solves = words[FIT_SOLVES],
        agreement,
        holds,
        rotation = ?q,
        "DLSS ray reconstruction: the G-buffer normals' fit"
    );
    println!(
        "dlss rr        normals fit: {} solves, agreement {agreement:.3} ({}), rotation [{}]",
        words[FIT_SOLVES],
        if holds { "holds" } else { "too poor: depth normals" },
        q.join(" ")
    );
}

/// Our guide textures at one render size, in the unordered-access state
/// between evaluations.
struct Targets {
    size: (u32, u32),
    normals: ID3D12Resource,
    specular: ID3D12Resource,
    diffuse: ID3D12Resource,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Targets {}
// SAFETY: as above.
unsafe impl Sync for Targets {}

const NORMALS_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
const ALBEDO_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;

pub(crate) fn texture(
    device: &ID3D12Device,
    (w, h): (u32, u32),
    format: DXGI_FORMAT,
) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(w),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation into our out value.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            None,
            &mut made,
        )
    }
    .map_err(|e| format!("no guide texture of {w}x{h}: {e}"))?;
    made.ok_or_else(|| "no guide texture".to_owned())
}

/// The guide textures for `size`, made anew when the size changes (lists in
/// flight keep the old ones: [`evaluate_in`] has them kept).
fn targets(device: &ID3D12Device, size: (u32, u32)) -> Result<Arc<Targets>, String> {
    static TARGETS: Mutex<Option<Arc<Targets>>> = Mutex::new(None);
    let mut kept = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = kept.as_ref().filter(|t| t.size == size) {
        return Ok(t.clone());
    }
    let made = Arc::new(Targets {
        size,
        normals: texture(device, size, NORMALS_FORMAT)?,
        specular: texture(device, size, ALBEDO_FORMAT)?,
        diffuse: texture(device, size, ALBEDO_FORMAT)?,
    });
    tracing::info!(?size, "DLSS ray reconstruction: guide textures made");
    *kept = Some(made.clone());
    Ok(made)
}

/// The format a shader reads a depth texture of `format` through.
pub(crate) fn depth_view(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        }
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => {
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS
        }
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_D16_UNORM => DXGI_FORMAT_R16_UNORM,
        other => other,
    }
}

/// The format a shader reads (or writes) a colour texture of `format`
/// through: a typeless one as the title draws it (its G-buffer's albedo is
/// sRGB).
pub(crate) fn colour_view(format: DXGI_FORMAT, srgb: bool) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_R8G8B8A8_TYPELESS if srgb => DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS if srgb => DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R32G32B32A32_TYPELESS => DXGI_FORMAT_R32G32B32A32_FLOAT,
        other => other,
    }
}

/// Typed stores: an sRGB format's linear twin (unordered access takes no sRGB).
fn store_view(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match colour_view(format, false) {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

/// The formats the normals and specular targets are decoded from: 8 bits a
/// channel, read as plain unsigned values (never as sRGB).
pub(crate) const BYTES: &[u32] = &[
    DXGI_FORMAT_R8G8B8A8_TYPELESS.0 as u32,
    DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
];
/// The fewest targets of the set the normals and specular are decoded
/// from: the deferred programs' full set (five or six; a set of three is
/// another pass's, with other encodings).
pub(crate) const DECODED_SET: usize = 5;

pub(crate) fn srv(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    }
}

fn uav(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        ..Default::default()
    }
}

fn fit_uav() -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_UINT,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                FirstElement: 0,
                NumElements: FIT_WORDS,
                ..Default::default()
            },
        },
    }
}

/// G-buffer target `index`, if one was seen at the render size (in a set of
/// at least `set` targets, of one of `formats`; any for none), moved to a
/// shader-readable state on `pass`'s list.
pub(crate) fn gbuffer_target<'a>(
    pass: &mut crate::external::Pass<'a>,
    index: usize,
    size: (u32, u32),
    set: usize,
    formats: &[u32],
) -> Option<&'a ID3D12Resource> {
    let target = {
        let gbuffer = GBUFFER.lock().unwrap_or_else(|e| e.into_inner());
        let g = gbuffer.as_ref()?;
        if g.targets.len() < set {
            return None;
        }
        *g.targets.get(index)?
    };
    let host = crate::external::host_texture(target as *const _)?;
    if (host.width, host.height) != (u64::from(size.0), size.1) {
        return None;
    }
    if !formats.is_empty() && !formats.contains(&host.format) {
        return None;
    }
    pass.resource(target as *const _, READ, false)
}

/// The guide the tests ask to show, if they do.
#[cfg(test)]
static SHOW_TESTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
pub(super) fn show_for_test(guide: u32) {
    SHOW_TESTED.store(guide, Ordering::Relaxed);
}

fn shown() -> Option<u32> {
    #[cfg(test)]
    return Some(SHOW_TESTED.load(Ordering::Relaxed));
    #[cfg(not(test))]
    None
}

/// Says once for each of the guides whether it is the title's or a stand-in.
fn say_guides(albedo: bool, normals: bool, roughness: bool, specular: bool) {
    static SAID: [AtomicBool; 8] = [const { AtomicBool::new(false) }; 8];
    let set = settings();
    let lines = [
        (
            albedo,
            "the diffuse albedo is the G-buffer's",
            "no G-buffer albedo at the render size seen: a grey stand-in",
        ),
        (
            normals,
            "the normals are the G-buffer's, turned to the view by a fitted rotation",
            if set.gbuffer_normals {
                "no G-buffer normals target at the render size seen: the depth's normals"
            } else {
                "the normals are the depth's (VICTORY_DLSS_RR_NORMALS=gbuffer takes the G-buffer's)"
            },
        ),
        (
            roughness,
            "the roughness is the G-buffer's",
            "the roughness is one value (VICTORY_DLSS_RR_ROUGHNESS)",
        ),
        (
            specular,
            "the specular albedo is from the G-buffer's reflectance",
            "the specular albedo is a dielectric's (VICTORY_DLSS_RR_SPECULAR=gbuffer takes the G-buffer's)",
        ),
    ];
    for (k, (title, yes, no)) in lines.into_iter().enumerate() {
        if !SAID[k * 2 + usize::from(title)].swap(true, Ordering::Relaxed) {
            let what = if title { yes } else { no };
            tracing::info!("DLSS ray reconstruction: {what}");
            println!("dlss rr        {what}");
        }
    }
}

/// Ray reconstruction's evaluation at this place of the title's list: the
/// guides made (after the fit of the G-buffer's normals, if they are
/// taken), then NGX's evaluation with them; a guide shown over the output
/// if asked for.
pub(super) fn evaluate_in(
    feature: &Arc<Feature>,
    pass: &mut crate::external::Pass,
    i: &Inputs,
    frame: &Frame,
) -> Result<(), String> {
    let mut textures = super::textures_in(pass, i)?;
    let size = feature.create.render;
    let host = crate::host::host().ok_or("no host GPU")?;
    let p = self::pass()?;
    let t = targets(&host.device, size)?;
    let set = settings();
    let albedo = set
        .albedo
        .and_then(|index| gbuffer_target(pass, index, size, 0, &[]));
    let wants_normals = set.gbuffer_normals || set.roughness == Roughness::GBuffer;
    let gnormals = if wants_normals {
        gbuffer_target(pass, set.normals_target, size, DECODED_SET, BYTES)
    } else {
        None
    };
    let gspecular = set
        .specular
        .and_then(|index| gbuffer_target(pass, index, size, DECODED_SET, BYTES));
    let fitted = set.gbuffer_normals && gnormals.is_some();
    let rough = match set.roughness {
        Roughness::GBuffer if gnormals.is_some() => None,
        Roughness::GBuffer => Some(0.5),
        Roughness::Fixed(r) => Some(r),
    };
    say_guides(albedo.is_some(), fitted, rough.is_none(), gspecular.is_some());
    let lens = lens(frame);
    let show = shown().unwrap_or_else(|| set.show.at(started().elapsed().as_secs_f32()));
    let evaluation = p.next.fetch_add(1, Ordering::Relaxed);
    let at = evaluation % SETS * PER_SET;
    // SAFETY: plain queries; views of live textures written into a set no
    // list in flight reads (`SETS`).
    let gpu = unsafe {
        let (cpu, gpu) = (
            p.heap.GetCPUDescriptorHandleForHeapStart(),
            p.heap.GetGPUDescriptorHandleForHeapStart(),
        );
        let slot = |k: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu.ptr + (at + k) * p.step,
        };
        let d = &host.device;
        let depth_format = depth_view(textures.depth.GetDesc().Format);
        d.CreateShaderResourceView(textures.depth, Some(&srv(depth_format)), slot(0));
        let colour = |r: Option<&ID3D12Resource>, srgb: bool, k: usize| match r {
            Some(r) => d.CreateShaderResourceView(
                r,
                Some(&srv(colour_view(r.GetDesc().Format, srgb))),
                slot(k),
            ),
            None => d.CreateShaderResourceView(None, Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM)), slot(k)),
        };
        colour(albedo, true, 1);
        colour(gnormals, false, 2);
        colour(gspecular, false, 3);
        d.CreateUnorderedAccessView(&t.normals, None, Some(&uav(NORMALS_FORMAT)), slot(4));
        d.CreateUnorderedAccessView(&t.specular, None, Some(&uav(ALBEDO_FORMAT)), slot(5));
        d.CreateUnorderedAccessView(&t.diffuse, None, Some(&uav(ALBEDO_FORMAT)), slot(6));
        if show != 0 {
            let format = store_view(textures.output.GetDesc().Format);
            d.CreateUnorderedAccessView(textures.output, None, Some(&uav(format)), slot(7));
        } else {
            d.CreateUnorderedAccessView(
                None,
                None,
                Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)),
                slot(7),
            );
        }
        d.CreateUnorderedAccessView(&p.fit, None, Some(&fit_uav()), slot(8));
        gpu
    };
    let table = |k: usize| D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: gpu.ptr + ((at + k) * p.step) as u64,
    };
    let flags = [
        (albedo.is_some(), HAS_ALBEDO),
        (fitted, GBUFFER_NORMALS),
        (rough.is_none(), GBUFFER_ROUGHNESS),
        (gspecular.is_some(), GBUFFER_SPECULAR),
        (frame.reset, RESET),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .fold(0, |f, (_, bit)| f | bit);
    let words: [u32; 12] = [
        size.0,
        size.1,
        lens.tan_y.to_bits(),
        lens.near.to_bits(),
        lens.far_word().to_bits(),
        rough.unwrap_or(0.5).to_bits(),
        flags,
        show,
        0.5f32.to_bits(),
        0,
        0,
        0,
    ];
    let mine = [&t.normals, &t.specular, &t.diffuse];
    let uav_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let read = D3D12_RESOURCE_STATES(READ as i32);
    let wrote = || D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        ..Default::default()
    };
    // A copy of the fit 60 evaluations in and every `FIT_LOOK_EVERY` after,
    // read (and said) when the next is due.
    let look = fitted && evaluation % FIT_LOOK_EVERY == 60;
    if fitted && evaluation % FIT_LOOK_EVERY == 0 && evaluation > 0 {
        say_fit(p);
    }
    let l = pass.list();
    // SAFETY: an open list; our pass, heap, buffers and textures, the
    // title's textures in the states their views need (`textures_in`,
    // `gbuffer_target`).
    unsafe {
        l.SetDescriptorHeaps(&[Some(p.heap.clone())]);
        l.SetComputeRootSignature(&p.root);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, table(0));
        l.SetComputeRootDescriptorTable(2, table(4));
        if fitted {
            l.SetPipelineState(&p.gather);
            l.Dispatch(size.0.div_ceil(8), size.1.div_ceil(8), 1);
            l.ResourceBarrier(&[wrote()]);
            l.SetPipelineState(&p.solve);
            l.Dispatch(1, 1, 1);
            l.ResourceBarrier(&[wrote()]);
            if look {
                l.ResourceBarrier(&[crate::host::transition(
                    &p.fit,
                    uav_state,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                l.CopyBufferRegion(&p.look, 0, &p.fit, 0, u64::from(FIT_WORDS) * 4);
                l.ResourceBarrier(&[crate::host::transition(
                    &p.fit,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    uav_state,
                )]);
            }
        }
        l.SetPipelineState(&p.prepare);
        l.Dispatch(size.0.div_ceil(8), size.1.div_ceil(8), 1);
        let to_read: Vec<_> = mine
            .iter()
            .map(|r| crate::host::transition(r, uav_state, read))
            .collect();
        l.ResourceBarrier(&to_read);
    }
    // Ours and the feature live until the card has run this list.
    let list = pass.host_list();
    for r in mine {
        list.keep(r);
    }
    let keep = (feature.clone(), t.clone());
    list.defer_host(move || {
        let _ = &keep;
    });
    let aspect = size.0 as f32 / size.1.max(1) as f32;
    textures.guides = Some(Guides {
        diffuse: &t.diffuse,
        specular: &t.specular,
        normals: &t.normals,
        hit_distance: None,
        world_to_view: IDENTITY,
        view_to_clip: projection(aspect, &lens),
    });
    if !feature.said.swap(true, Ordering::Relaxed) {
        super::say_first(feature, &textures, frame);
    }
    let done = feature.record(l, &textures, frame);
    // SAFETY: as above; NGX set heaps and a pipeline of its own, which ours
    // replace for the guide shown.
    unsafe {
        let back: Vec<_> = mine
            .iter()
            .map(|r| crate::host::transition(r, read, uav_state))
            .collect();
        l.ResourceBarrier(&back);
        if show != 0 && done.is_ok() {
            l.ResourceBarrier(&[wrote()]);
            l.SetDescriptorHeaps(&[Some(p.heap.clone())]);
            l.SetComputeRootSignature(&p.root);
            l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            l.SetComputeRootDescriptorTable(1, table(0));
            l.SetComputeRootDescriptorTable(2, table(4));
            l.SetPipelineState(&p.show);
            l.Dispatch(size.0.div_ceil(8), size.1.div_ceil(8), 1);
            l.ResourceBarrier(&[wrote()]);
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_programs_are_the_gbuffer_s() {
        assert!(is_gbuffer_program(
            b"..PS_DeferredTextured_a9c57b97_Wrapped.."
        ));
        assert!(is_gbuffer_program(
            b"..PS_PropFoliageDeferredTo_GBuffer_33e09f97.."
        ));
        assert!(!is_gbuffer_program(
            b"..TL_PS_PBR_MATERIAL_TERRAIN_GLINTS_Deferred.."
        ));
        assert!(!is_gbuffer_program(b"..PS_CompositeIndirectDrawBlend.."));
    }

    #[test]
    fn a_smaller_set_of_the_same_first_target_leaves_the_larger() {
        let six = GBuffer {
            targets: vec![1, 2, 3, 4, 5, 6],
            depth: 9,
        };
        let three = GBuffer {
            targets: vec![1, 2, 3],
            depth: 9,
        };
        assert!(keeps(&six, &three));
        assert!(keeps(&six, &six.clone()));
        assert!(!keeps(&three, &six));
        let other = GBuffer {
            targets: vec![7, 2, 3],
            depth: 9,
        };
        assert!(!keeps(&six, &other));
        let other_depth = GBuffer {
            targets: vec![1, 2, 3],
            depth: 8,
        };
        assert!(!keeps(&six, &other_depth));
    }

    #[test]
    fn shown_guides_follow_their_slots() {
        assert_eq!(Show::parse("").unwrap(), Show::default());
        assert_eq!(Show::parse("0").unwrap().at(5.0), 0);
        let one = Show::parse("normals").unwrap();
        assert_eq!((one.at(0.0), one.at(500.0)), (2, 2));
        let all = Show::parse("albedo, normals,specular,roughness@104/8").unwrap();
        assert_eq!(all.guides, [1, 2, 3, 4]);
        assert_eq!(all.slots, Some((104.0, 8.0)));
        let at: Vec<u32> = [50.0, 104.0, 111.9, 112.0, 120.0, 128.0, 136.0, 500.0]
            .map(|s| all.at(s))
            .to_vec();
        assert_eq!(at, [0, 1, 1, 2, 3, 4, 0, 0]);
        assert_eq!(Show::parse("agreement").unwrap().guides, [5]);
        assert!(Show::parse("depth").is_err());
        assert!(Show::parse("albedo@10").is_err());
        assert!(Show::parse("albedo@10/0").is_err());
    }

    #[test]
    fn the_projection_inverts_depth_to_infinity() {
        let m = view_to_clip(16.0 / 9.0);
        // A point 10 m ahead on the axis: clip z / w = near / z.
        let (z, w) = (10.0 * m[10] + m[14], 10.0 * m[11] + m[15]);
        assert!((z / w - NEAR / 10.0).abs() < 1e-6);
        // The top of the view at 1 m: y / w = 1.
        assert!((TAN_Y * m[5] - 1.0).abs() < 1e-6);
        assert_eq!(IDENTITY.iter().sum::<f32>(), 4.0);
    }

    /// Clip z over w of a point `z` ahead.
    fn depth_of(m: &[f32; 16], z: f32) -> f32 {
        (z * m[10] + m[14]) / (z * m[11] + m[15])
    }

    #[test]
    fn the_title_s_camera_makes_a_finite_inverted_projection() {
        // FidelityFX takes the planes in either order.
        for (near, far) in [(0.15, 4000.0), (4000.0, 0.15)] {
            let lens = Lens::of(&Camera {
                near,
                far,
                fov_y: 0.8,
            })
            .unwrap();
            assert_eq!((lens.near, lens.far), (0.15, Some(4000.0)));
            assert!((lens.tan_y - 0.4f32.tan()).abs() < 1e-6);
            let m = projection(2.0, &lens);
            assert!((depth_of(&m, 0.15) - 1.0).abs() < 1e-5);
            assert!(depth_of(&m, 4000.0).abs() < 1e-5);
            // The guides' pass reads the same distances back from depth.
            for z in [0.5f32, 3.0, 40.0, 900.0] {
                let back = lens.view_z(depth_of(&m, z));
                assert!((back - z).abs() / z < 1e-3, "{z} came back as {back}");
            }
            // Right edge at 1 m: x / w = 1.
            assert!((lens.tan_y * 2.0 * m[0] - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn a_far_plane_out_of_reach_is_infinite_and_bad_cameras_are_refused() {
        let lens = Lens::of(&Camera {
            near: 0.1,
            far: f32::INFINITY,
            fov_y: 0.9,
        })
        .unwrap();
        assert_eq!(lens.far, None);
        assert_eq!(lens.far_word(), 0.0);
        let m = projection(1.0, &lens);
        assert!((depth_of(&m, 10.0) - 0.01).abs() < 1e-6);
        assert!((lens.view_z(0.01) - 10.0).abs() < 1e-3);
        let huge = Lens::of(&Camera {
            near: 0.1,
            far: 1e9,
            fov_y: 0.9,
        });
        assert_eq!(huge.unwrap().far, None);
        for bad in [
            Camera::default(),
            Camera {
                near: 0.1,
                far: 100.0,
                fov_y: 60.0,
            },
            Camera {
                near: -1.0,
                far: 100.0,
                fov_y: 1.0,
            },
            Camera {
                near: 5.0,
                far: 5.0,
                fov_y: 1.0,
            },
            Camera {
                near: f32::NAN,
                far: 100.0,
                fov_y: 1.0,
            },
        ] {
            assert!(Lens::of(&bad).is_err(), "{bad:?}");
        }
    }

    fn unit(v: [f32; 3]) -> [f32; 3] {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        v.map(|c| c / l)
    }

    #[test]
    fn the_title_s_normals_come_back_from_their_bytes() {
        let mut worst: f32 = 1.0;
        for (i, raw) in [
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
            [1.0, 0.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.3, -0.5, 0.8],
            [-0.7, 0.2, -0.6],
            [0.01, 0.99, -0.05],
            [-0.4, -0.4, -0.4],
            [0.9, -0.1, 0.3],
        ]
        .into_iter()
        .enumerate()
        {
            let n = unit(raw);
            let (g, b, a) = encode_normal(n);
            let back = decode_normal(g, b, a);
            let cos = n.iter().zip(back).map(|(x, y)| x * y).sum::<f32>();
            worst = worst.min(cos);
            assert!(cos > 0.99999, "{i}: {n:?} came back as {back:?}");
        }
        // 12 bits a half: well under a tenth of a degree.
        assert!(worst.acos().to_degrees() < 0.1);
    }

    #[test]
    fn the_high_half_is_the_first_axis() {
        // +x only: the high half at its top, the low half in the middle.
        let (g, b, a) = encode_normal([1.0, 0.0, 0.0]);
        let w = u32::from(g) | u32::from(b) << 8 | u32::from(a) << 16;
        assert_eq!((w >> 12, w & 0xfff), (4095, 2047));
        let n = decode_normal(g, b, a);
        assert!(n[0] > 0.9999 && n[1].abs() < 1e-3 && n[2].abs() < 1e-3);
    }

    #[test]
    fn reflectance_comes_back_from_its_encoding() {
        for f0 in [0.0f32, 0.02, 0.04, 0.08, 0.5, 0.9, 1.0] {
            let e = (1.0 - (1.0 - f0).sqrt()).sqrt();
            assert!((decode_f0(e) - f0).abs() < 1e-5, "{f0}");
        }
        // As 8 bits keep it: dielectrics within 0.004.
        let e = ((1.0 - (1.0f32 - 0.04).sqrt()).sqrt() * 255.0).round() / 255.0;
        assert!((decode_f0(e) - 0.04).abs() < 0.004);
    }

    fn times(a: [[f32; 3]; 3], b: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
        let mut m = [[0.0; 3]; 3];
        for (i, row) in m.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
            }
        }
        m
    }

    fn close(a: [[f32; 3]; 3], b: [[f32; 3]; 3], within: f32) -> bool {
        a.iter().flatten().zip(b.iter().flatten()).all(|(x, y)| (x - y).abs() < within)
    }

    #[test]
    fn the_fit_finds_the_rotation_from_the_title_s_space_to_the_view() {
        // A camera turned 30 degrees about y then 20 about x; a sum of
        // outer products view x G-buffer over surfaces facing three ways
        // in unequal shares (R times a positive diagonal).
        let (a, b) = (30f32.to_radians(), 20f32.to_radians());
        let yaw = [[a.cos(), 0.0, a.sin()], [0.0, 1.0, 0.0], [-a.sin(), 0.0, a.cos()]];
        let pitch = [[1.0, 0.0, 0.0], [0.0, b.cos(), -b.sin()], [0.0, b.sin(), b.cos()]];
        let r = times(pitch, yaw);
        let shares = [[0.5, 0.0, 0.0], [0.0, 0.3, 0.0], [0.0, 0.0, 0.2]];
        let found = nearest_orthogonal(times(r, shares)).unwrap();
        assert!(close(found, r, 1e-4), "{found:?} for {r:?}");
        // An improper map (the title's axes in another order) is found as
        // well: the fit assumes no handedness.
        let swap = [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
        let improper = times(r, swap);
        let found = nearest_orthogonal(times(improper, shares)).unwrap();
        assert!(close(found, improper, 1e-4));
        // Noise in the sums moves it little.
        let mut noisy = times(r, shares);
        noisy[0][1] += 0.02;
        noisy[2][0] -= 0.02;
        assert!(close(nearest_orthogonal(noisy).unwrap(), r, 0.1));
        // One plane alone says too little.
        let flat = [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
        assert!(nearest_orthogonal(flat).is_none());
        assert!(nearest_orthogonal([[0.0; 3]; 3]).is_none());
    }

    fn settings_of(pairs: &[(&str, &str)]) -> Settings {
        let pairs: Vec<(String, String)> =
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        parse_settings(|n| pairs.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()))
    }

    #[test]
    fn guides_are_stand_ins_unless_asked() {
        let s = settings_of(&[]);
        assert_eq!(s.albedo, Some(0));
        assert!(!s.gbuffer_normals);
        assert_eq!(s.roughness, Roughness::Fixed(0.5));
        assert_eq!(s.specular, None);
        assert_eq!(s.camera, CameraFrom::StandIn);
        let t = settings_of(&[("VICTORY_DLSS_RR_GUIDES", "title")]);
        assert!(t.gbuffer_normals);
        assert_eq!(t.normals_target, 1);
        assert_eq!(t.roughness, Roughness::GBuffer);
        assert_eq!(t.specular, Some(2));
        assert_eq!(t.camera, CameraFrom::Title);
        // Each switch still decides its own guide.
        let mixed = settings_of(&[
            ("VICTORY_DLSS_RR_GUIDES", "title"),
            ("VICTORY_DLSS_RR_NORMALS", "depth"),
            ("VICTORY_DLSS_RR_ROUGHNESS", "0.3"),
            ("VICTORY_DLSS_RR_SPECULAR", "gbuffer:4"),
            ("VICTORY_DLSS_RR_CAMERA", "standin"),
        ]);
        assert!(!mixed.gbuffer_normals);
        assert_eq!(mixed.roughness, Roughness::Fixed(0.3));
        assert_eq!(mixed.specular, Some(4));
        assert_eq!(mixed.camera, CameraFrom::StandIn);
        let one = settings_of(&[
            ("VICTORY_DLSS_RR_NORMALS", "gbuffer:3"),
            ("VICTORY_DLSS_RR_ROUGHNESS", "gbuffer"),
            ("VICTORY_DLSS_RR_ALBEDO", "none"),
        ]);
        assert!(one.gbuffer_normals);
        assert_eq!(one.normals_target, 3);
        assert_eq!(one.roughness, Roughness::GBuffer);
        assert_eq!(one.albedo, None);
        // Not understood: the default.
        let bad = settings_of(&[
            ("VICTORY_DLSS_RR_NORMALS", "gbuffer:x"),
            ("VICTORY_DLSS_RR_ROUGHNESS", "2"),
            ("VICTORY_DLSS_RR_CAMERA", "fov"),
        ]);
        assert!(!bad.gbuffer_normals);
        assert_eq!(bad.roughness, Roughness::Fixed(0.5));
        assert_eq!(bad.camera, CameraFrom::StandIn);
    }

    #[test]
    fn the_denoisers_left_idle_are_found_by_name() {
        assert_eq!(Skip::parse("").unwrap(), Skip::default());
        assert_eq!(Skip::parse("0").unwrap(), Skip::default());
        let both = Skip::parse("1").unwrap();
        assert!(both.probes && both.reflections && !both.spatial);
        let probes = b"..CS_ScreenProbes_TemporalResolve_ReflectiveCaustics_a911b49c_Wrapped..";
        let reflections = b"..CS_TemporalResolve2_Opaque_FrameStatistics_357e0818_Wrapped..";
        let spatial = b"..CS_SpatialFilter_be0b86ce_Wrapped..";
        let probe_filter = b"..CS_ScreenProbes_RadianceSpatialFilter_bd3e0c64_Wrapped..";
        let alpha = b"..CS_TemporalResolve1_Alpha_68979fba_Wrapped..";
        let cache = b"..CS_SpatialFilterAlpha_08e7839f_Wrapped..";
        let primary = b"..CS_Primary_SpatialFilter_79016aae_Wrapped..";
        assert!(both.matching(probes).is_some());
        assert!(both.matching(reflections).is_some());
        assert!(both.matching(spatial).is_none());
        assert!(both.matching(alpha).is_none());
        let filters = Skip::parse("spatial").unwrap();
        assert!(filters.matching(spatial).is_some());
        assert!(filters.matching(probe_filter).is_some());
        assert!(filters.matching(cache).is_none());
        assert!(filters.matching(primary).is_none());
        assert!(filters.matching(probes).is_none());
        let list = Skip::parse("reflections, spatial").unwrap();
        assert!(!list.probes && list.reflections && list.spatial);
        assert!(Skip::parse("all").is_err());
    }

    #[test]
    fn views_of_typeless_textures() {
        assert_eq!(depth_view(DXGI_FORMAT_R32_TYPELESS), DXGI_FORMAT_R32_FLOAT);
        assert_eq!(depth_view(DXGI_FORMAT_D32_FLOAT), DXGI_FORMAT_R32_FLOAT);
        assert_eq!(depth_view(DXGI_FORMAT_R32_FLOAT), DXGI_FORMAT_R32_FLOAT);
        assert_eq!(
            colour_view(DXGI_FORMAT_R8G8B8A8_TYPELESS, true),
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        );
        // The normals and specular targets are read as plain bytes.
        assert_eq!(
            colour_view(DXGI_FORMAT_R8G8B8A8_TYPELESS, false),
            DXGI_FORMAT_R8G8B8A8_UNORM
        );
        assert_eq!(
            colour_view(DXGI_FORMAT_R8G8B8A8_UNORM, false),
            DXGI_FORMAT_R8G8B8A8_UNORM
        );
        assert_eq!(
            colour_view(DXGI_FORMAT_R16G16B16A16_TYPELESS, false),
            DXGI_FORMAT_R16G16B16A16_FLOAT
        );
        assert_eq!(
            store_view(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
            DXGI_FORMAT_R8G8B8A8_UNORM
        );
        assert_eq!(
            store_view(DXGI_FORMAT_R11G11B10_FLOAT),
            DXGI_FORMAT_R11G11B10_FLOAT
        );
        // As the run logs said the G-buffer: 27 and 28.
        assert_eq!(BYTES, &[27, 28]);
    }

    /// The pass compiles with the system's compiler and the host takes it.
    #[test]
    fn the_guides_pass_builds() {
        let Some(host) = crate::host::host() else {
            eprintln!("no host GPU: skipped");
            return;
        };
        make(&host.device).expect("the guides' pass builds");
    }
}
