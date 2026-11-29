//! DLSS ray reconstruction's guides, and its evaluation in place of the
//! title's upscaler (`VICTORY_DLSS_RR=1`, see the parent module).
//!
//! Ray reconstruction takes the frame's colour before denoising and replaces
//! the denoisers of the ray-traced light as well as the upscaler. Where it
//! runs: at the title's FidelityFX upscale dispatch, as DLSS's super
//! resolution does, with the same colour, depth, motion vectors, exposure
//! and output. What it needs besides, made here by a pass of ours
//! ([`SOURCE`]) recorded just before the evaluation, at the render size:
//!
//! - diffuse albedo: the title's G-buffer target that holds the surfaces'
//!   colour (its first, sRGB, `VICTORY_DLSS_RR_ALBEDO=<index>`), as the
//!   deferred programs last drew to it ([`gbuffer_drawn`]); a grey stand-in
//!   while none was seen.
//! - normals: STAND-IN, from the depth's slopes, in view space (the
//!   world-to-view matrix given is the identity); the G-buffer's own are not
//!   read yet (their target and encoding are not known here).
//! - roughness: STAND-IN, one value for every surface
//!   (`VICTORY_DLSS_RR_ROUGHNESS`, 0.5 by default), packed in the normals'
//!   alpha.
//! - specular albedo: from the two above, for a dielectric (F0 0.04), by
//!   the usual analytic fit of the split-sum's lookup (Karis, "Physically
//!   Based Shading on Mobile", 2014).
//! - the reflections' hit distance: none (optional to NGX).
//! - the camera: a projection made from the field of view the stand-in for
//!   the indirect light also takes (`crate::ambient`: tan 0.45, near 0.1,
//!   inverted infinite depth).
//!
//! What it does not do yet: the title still denoises its ray-traced light
//! itself (screen probes' temporal resolve, `CS_ScreenProbes_TemporalResolve_*`;
//! the reflections' `CS_TemporalResolve2_Opaque` and the gathers after them)
//! before it composes the colour ray reconstruction gets. Ray reconstruction
//! earns its place once those passes are left out for it, with real rays
//! (the RT-core work); until then it denoises and upscales a colour that is
//! already denoised.
//!
//! `VICTORY_DLSS_RR_SHOW=<guide>[,<guide>...][@<from s>/<slot s>]` writes a
//! guide over the output after the evaluation, to check it in captures:
//! `albedo`, `normals`, `specular`, `roughness`; with `@`, from that many
//! seconds after the switch was read, each guide for a slot of that many
//! seconds in turn, then the picture again.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use super::{Feature, Frame, Guides, Inputs};
use crate::external::READ;

/// A ray reconstruction feature was made: the deferred programs' targets
/// are noted from now on.
static WATCHING: AtomicBool = AtomicBool::new(false);

pub(super) fn watch() {
    WATCHING.store(true, Ordering::Relaxed);
}

/// Whether draws of the G-buffer's programs are to be noted
/// ([`gbuffer_drawn`]).
pub(crate) fn watching() -> bool {
    WATCHING.load(Ordering::Relaxed)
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
/// only when ray reconstruction is asked for.
pub(crate) fn gbuffer_program(container: &[u8]) -> bool {
    asked() && is_gbuffer_program(container)
}

fn is_gbuffer_program(container: &[u8]) -> bool {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    has(b"Deferred") && !has(b"TL_PS_")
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

/// What the switches set.
#[derive(Debug, Clone, PartialEq)]
struct Settings {
    /// The G-buffer target the diffuse albedo is taken from (none: grey).
    albedo: Option<usize>,
    roughness: f32,
    show: Show,
}

/// `VICTORY_DLSS_RR_SHOW`.
#[derive(Debug, Clone, PartialEq, Default)]
struct Show {
    /// Guides, as [`SOURCE`]'s `show` numbers them (1 albedo, 2 normals, 3
    /// specular albedo, 4 roughness).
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
                other => Err(format!(
                    "VICTORY_DLSS_RR_SHOW: {other:?} is none of albedo, normals, specular, roughness"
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

fn settings() -> &'static Settings {
    static SET: OnceLock<Settings> = OnceLock::new();
    SET.get_or_init(|| {
        let var = |n| std::env::var(n).ok();
        let albedo = match var("VICTORY_DLSS_RR_ALBEDO").as_deref().map(str::trim) {
            None | Some("") => Some(0),
            Some("none") => None,
            Some(n) => n.parse().ok(),
        };
        let roughness = var("VICTORY_DLSS_RR_ROUGHNESS")
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| (0.0..=1.0).contains(v))
            .unwrap_or(0.5);
        let show =
            Show::parse(&var("VICTORY_DLSS_RR_SHOW").unwrap_or_default()).unwrap_or_else(|why| {
                tracing::warn!(%why, "DLSS ray reconstruction: no guide shown");
                Show::default()
            });
        let set = Settings {
            albedo,
            roughness,
            show,
        };
        tracing::info!(?set, "DLSS ray reconstruction: guides");
        set
    })
}

/// The field of view and near plane taken for the camera (as
/// `crate::ambient`'s stand-in does).
const TAN_Y: f32 = 0.45;
const NEAR: f32 = 0.1;

/// The projection taken for the camera at `aspect` (width over height):
/// row-major for row vectors, depth inverted to an infinite far plane.
pub(super) fn view_to_clip(aspect: f32) -> [f32; 16] {
    let (sx, sy) = (1.0 / (TAN_Y * aspect), 1.0 / TAN_Y);
    [
        sx, 0.0, 0.0, 0.0, //
        0.0, sy, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, //
        0.0, 0.0, NEAR, 0.0,
    ]
}

pub(super) const IDENTITY: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

/// The guides' pass: depth and the title's albedo in (t0, t1); normals with
/// roughness, specular albedo, diffuse albedo out (u0-u2); the output a
/// guide is shown on (u3).
pub(crate) const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=8, b0), DescriptorTable(SRV(t0, numDescriptors=2)), DescriptorTable(UAV(u0, numDescriptors=4))"
cbuffer Set : register(b0) {
    uint width; uint height; float tan_y; float near;
    float roughness; uint has_albedo; uint show; float grey;
};
Texture2D<float> depth : register(t0);
Texture2D<float4> albedo : register(t1);
RWTexture2D<float4> normals : register(u0);
RWTexture2D<float4> specular : register(u1);
RWTexture2D<float4> diffuse : register(u2);
RWTexture2D<float4> output : register(u3);

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p) {
    float2 size = float2(width, height);
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 10000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

// The share of light a dielectric reflects towards the eye (the split sum's
// lookup, fitted: Karis 2014).
float specular_albedo(float f0, float r, float nov) {
    float4 c0 = float4(-1.0, -0.0275, -0.572, 0.022);
    float4 c1 = float4(1.0, 0.0425, 1.04, -0.04);
    float4 k = r * c0 + c1;
    float a004 = min(k.x * k.x, exp2(-9.28 * nov)) * k.x + k.y;
    float2 ab = float2(-1.04, 1.04) * a004 + k.zw;
    return saturate(f0 * ab.x + ab.y);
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
        float3 l = seen(p + int2(-1, 0)), r = seen(p + int2(1, 0));
        float3 u = seen(p + int2(0, -1)), w = seen(p + int2(0, 1));
        float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
        float3 dy = abs(u.z - c.z) < abs(w.z - c.z) ? c - u : w - c;
        n = normalize(cross(dy, dx) + float3(0.0, 0.0, -1e-9));
        if (dot(n, c) > 0.0) n = -n;
    }
    normals[p] = float4(n, roughness);
    float3 a = has_albedo != 0 ? saturate(albedo.Load(int3(p, 0)).rgb) : grey.xxx;
    diffuse[p] = float4(a, 1.0);
    float nov = saturate(dot(n, -normalize(c)));
    specular[p] = float4(specular_albedo(0.04, roughness, max(nov, 1e-3)).xxx, 1.0);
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
    else v = normals[p].aaa;
    output[p] = float4(v, 1.0);
}
"#;

/// Descriptor sets in the pass's heap, used in turn: far more than lists in
/// flight.
const SETS: usize = 128;
/// Views a set holds: t0, t1, u0-u3.
const PER_SET: usize = 6;

struct Pass {
    root: ID3D12RootSignature,
    prepare: ID3D12PipelineState,
    show: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    step: usize,
    next: AtomicUsize,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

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
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        prepare,
        show,
        heap,
        step,
        next: AtomicUsize::new(0),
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

fn texture(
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
fn depth_view(format: DXGI_FORMAT) -> DXGI_FORMAT {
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
fn colour_view(format: DXGI_FORMAT, srgb: bool) -> DXGI_FORMAT {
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

fn srv(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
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

/// The G-buffer's albedo target, if one was seen at the render size, moved
/// to a shader-readable state on `pass`'s list.
fn gbuffer_albedo<'a>(
    pass: &mut crate::external::Pass<'a>,
    size: (u32, u32),
) -> Option<&'a ID3D12Resource> {
    let index = settings().albedo?;
    let target = {
        let gbuffer = GBUFFER.lock().unwrap_or_else(|e| e.into_inner());
        *gbuffer.as_ref()?.targets.get(index)?
    };
    let host = crate::external::host_texture(target as *const _)?;
    if (host.width, host.height) != (u64::from(size.0), size.1) {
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

/// Says once whether the albedo is the title's or the grey stand-in.
fn say_albedo(title: bool) {
    static SAID: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    if !SAID[usize::from(title)].swap(true, Ordering::Relaxed) {
        let what = if title {
            "the diffuse albedo is the G-buffer's"
        } else {
            "no G-buffer albedo at the render size seen: a grey stand-in"
        };
        tracing::info!("DLSS ray reconstruction: {what}");
        println!("dlss rr        {what}");
    }
}

/// Ray reconstruction's evaluation at this place of the title's list: the
/// guides made, then NGX's evaluation with them; a guide shown over the
/// output if asked for.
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
    let albedo = gbuffer_albedo(pass, size);
    say_albedo(albedo.is_some());
    let set = settings();
    let show = shown().unwrap_or_else(|| set.show.at(started().elapsed().as_secs_f32()));
    let at = p.next.fetch_add(1, Ordering::Relaxed) % SETS * PER_SET;
    // SAFETY: plain queries; views of live textures written into a set no
    // list in flight reads (`SETS`).
    let (cpu, gpu) = unsafe {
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
        match albedo {
            Some(a) => d.CreateShaderResourceView(
                a,
                Some(&srv(colour_view(a.GetDesc().Format, true))),
                slot(1),
            ),
            None => {
                d.CreateShaderResourceView(None, Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM)), slot(1))
            }
        }
        d.CreateUnorderedAccessView(&t.normals, None, Some(&uav(NORMALS_FORMAT)), slot(2));
        d.CreateUnorderedAccessView(&t.specular, None, Some(&uav(ALBEDO_FORMAT)), slot(3));
        d.CreateUnorderedAccessView(&t.diffuse, None, Some(&uav(ALBEDO_FORMAT)), slot(4));
        if show != 0 {
            let format = store_view(textures.output.GetDesc().Format);
            d.CreateUnorderedAccessView(textures.output, None, Some(&uav(format)), slot(5));
        } else {
            d.CreateUnorderedAccessView(
                None,
                None,
                Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)),
                slot(5),
            );
        }
        (cpu, gpu)
    };
    let _ = cpu;
    let table = |k: usize| D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: gpu.ptr + ((at + k) * p.step) as u64,
    };
    let words: [u32; 8] = [
        size.0,
        size.1,
        TAN_Y.to_bits(),
        NEAR.to_bits(),
        set.roughness.to_bits(),
        u32::from(albedo.is_some()),
        show,
        0.5f32.to_bits(),
    ];
    let mine = [&t.normals, &t.specular, &t.diffuse];
    let uav_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let read = D3D12_RESOURCE_STATES(READ as i32);
    let l = pass.list();
    // SAFETY: an open list; our pass, heap and textures, the title's
    // textures in the states their views need (`textures_in`).
    unsafe {
        l.SetDescriptorHeaps(&[Some(p.heap.clone())]);
        l.SetComputeRootSignature(&p.root);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, table(0));
        l.SetComputeRootDescriptorTable(2, table(2));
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
        view_to_clip: view_to_clip(aspect),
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
            let wrote = || D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            };
            l.ResourceBarrier(&[wrote()]);
            l.SetDescriptorHeaps(&[Some(p.heap.clone())]);
            l.SetComputeRootSignature(&p.root);
            l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            l.SetComputeRootDescriptorTable(1, table(0));
            l.SetComputeRootDescriptorTable(2, table(2));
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

    #[test]
    fn views_of_typeless_textures() {
        assert_eq!(depth_view(DXGI_FORMAT_R32_TYPELESS), DXGI_FORMAT_R32_FLOAT);
        assert_eq!(depth_view(DXGI_FORMAT_D32_FLOAT), DXGI_FORMAT_R32_FLOAT);
        assert_eq!(depth_view(DXGI_FORMAT_R32_FLOAT), DXGI_FORMAT_R32_FLOAT);
        assert_eq!(
            colour_view(DXGI_FORMAT_R8G8B8A8_TYPELESS, true),
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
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
