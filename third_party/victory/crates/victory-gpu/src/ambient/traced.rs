//! `VICTORY_AMBIENT=traced`: an estimate of the indirect light of our own,
//! traced, at the stand-in's place (right after the title's
//! `CS_ScreenProbes_TemporalResolve_*`, in the image it writes its diffuse
//! light to, R9G9B9E5, in its units), with occlusion.
//!
//! Inputs:
//! - the scene's depth the resolve reads (inverted), and its light image;
//! - the light visible surfaces sent out, the frame before: the title's
//!   screen radiance cache (`CS_CacheScreenSpaceRadiance`), copied at the
//!   estimate's size when the title writes it ([`keep`]);
//! - the G-buffer's normals target (its second: green, blue and alpha hold a
//!   24-bit word of two 12-bit octahedral halves, world space; decoded as
//!   `crate::dlss::rr` does) turned to the view by a rotation fitted each
//!   frame to the depth's normals (rr's fit, run here too);
//! - motion: the G-buffer's fifth target (RG16F) where it is one at the
//!   render size, else the texture the title gives its upscaler; turned to
//!   a shift of the screen by the upscaler's motion scale (FidelityFX's
//!   convention: previous = current + motion * scale / render size);
//! - the projection: near, far and vertical field of view the title gives
//!   its upscaler (noted at every FidelityFX dispatch, [`note_upscale`]);
//!   the stand-in's (tan 0.45, near 0.1, infinitely far) until then;
//! - the stand-in's directional estimate of the light around (`ambient.rs`
//!   GATHER), for what the screen does not show.
//!
//! Passes, at a share of the render size (`VICTORY_AMBIENT_TRACED_SCALE`,
//! 0.5 by default), in a view heap of ours:
//! 1. the normals' fit (every second pixel each way) and its solve;
//! 2. normal and distance per texel of the estimate;
//! 3. optionally, hardware traces (DXR 1.1 inline ray queries, "hit or
//!    not", opaque, first hit ends the search, as the shadow traces) of the
//!    same rays against the host's largest top level
//!    (`crate::rtcores::primary_tlas_gpu_va`);
//! 4. a few cosine-weighted rays per texel (`VICTORY_AMBIENT_TRACED_RAYS`,
//!    4) marched through the depth: a ray meeting a surface takes the light
//!    it sent out the frame before (reprojected by the motion); one leaving
//!    the screen or the view, or meeting nothing, takes the light around
//!    from its direction, or, where the hardware trace hit, a share of it
//!    (`VICTORY_AMBIENT_TRACED_BOUNCE`, 0.25);
//! 5. temporal accumulation (reprojected; refused where depth or normal
//!    disagree; up to `VICTORY_AMBIENT_TRACED_HISTORY` frames, 32), the
//!    history kept within three deviations of the neighbourhood;
//! 6. a 5x5 filter that keeps to surfaces;
//! 7. at full size: the four texels around (by depth), times the strength
//!    (`VICTORY_AMBIENT_TRACED_STRENGTH`, 0.8: the play set's level),
//!    written over the title's light: the larger of it and what the
//!    title's resolve left (the sky's light, unoccluded: its rays find
//!    nothing) bounded by `VICTORY_AMBIENT_TRACED_KEEP` (4, as the
//!    stand-in's raise) times the stand-in's own estimate and shaded by the
//!    share of rays nothing near stopped (a blocker shades by its nearness).
//!    0: the estimate alone (outdoors in shade: dark and grey, the title's
//!    sky light gone).
//!
//! The hardware part (`VICTORY_AMBIENT_TRACED_HW`): its rays need the eye's
//! place in the structure's space, and no view matrix reaches us (the
//! orientation is the fitted rotation; the place is not known). `1` traces
//! from the place `VICTORY_AMBIENT_TRACED_EYE=<x,y,z>` says (the origin by
//! default: a structure built around the eye) and checks it: on every 16th
//! texel a ray from the eye to the point seen must meet the structure at the
//! depth's distance. Only once most do are the traces applied (said in the
//! log); where few do, they stop. `force`: applied unchecked. `0`/unset:
//! screen only.
//!
//! `VICTORY_AMBIENT_TRACED_SHOW=gi|ao|history|hw` writes the estimate alone,
//! the share of open rays, the history's length, or the share of hardware
//! hits (dark: hit) as the light (so the title's lighting multiplies it by
//! the surfaces' colour). The log has a line every 150 resolves:
//! `traced GI: ...`.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use crate::host::HostList;

/// What every pass shares (FXC and DXC both read it).
const COMMON: &str = include_str!("traced_common.hlsl");
/// The screen-space passes.
const PASSES: &str = include_str!("traced.hlsl");
/// The hardware traces, compiled by DXC at build time (`build.rs`); empty
/// without DXC.
static HW_CODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/traced_hw.cso"));

// The shaders' flags (`traced_common.hlsl`).
const HAS_GNORMALS: u32 = 1;
const HAS_MOTION: u32 = 2;
const HW_TRACE: u32 = 4;
const HW_APPLY: u32 = 8;
const HISTORY: u32 = 16;
const EYE_CHECK: u32 = 32;

/// The hardware part's switch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hw {
    Off,
    /// Traced and checked; applied once the check holds.
    Check,
    /// Applied unchecked.
    Force,
}

/// What [`Settings::show`] numbers mean (the shaders' `SHOW_*`).
const SHOW_NAMES: [&str; 4] = ["gi", "ao", "history", "hw"];

#[derive(Clone, Debug, PartialEq)]
struct Settings {
    rays: u32,
    scale: f32,
    strength: f32,
    distance: f32,
    thickness: f32,
    bounce: f32,
    keep: f32,
    steps: u32,
    history: f32,
    hw: Hw,
    hw_far: f32,
    eye: [f32; 3],
    /// Motion to a shift of the screen (0..1), in place of the upscaler's.
    motion: Option<[f32; 2]>,
    /// 0: none; 1..=4 as [`SHOW_NAMES`].
    show: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            rays: 4,
            scale: 0.5,
            strength: 0.8,
            distance: 6.0,
            thickness: 0.5,
            bounce: 0.25,
            keep: 4.0,
            steps: 12,
            history: 32.0,
            hw: Hw::Off,
            hw_far: 60.0,
            eye: [0.0; 3],
            motion: None,
            show: 0,
        }
    }
}

fn floats(v: &str) -> Vec<f32> {
    v.split(',').filter_map(|p| p.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).collect()
}

fn parse_settings(var: impl Fn(&str) -> Option<String>) -> Settings {
    let mut s = Settings::default();
    let number = |name: &str, lo: f32, hi: f32| {
        var(name).and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).map(|v| v.clamp(lo, hi))
    };
    if let Some(v) = number("VICTORY_AMBIENT_TRACED_RAYS", 1.0, 8.0) {
        s.rays = v.round() as u32;
    }
    if let Some(v) = number("VICTORY_AMBIENT_TRACED_SCALE", 0.125, 1.0) {
        s.scale = v;
    }
    if let Some(v) = number("VICTORY_AMBIENT_TRACED_STRENGTH", 0.0, 16.0) {
        s.strength = v;
    }
    if let Some(v) = number("VICTORY_AMBIENT_TRACED_DISTANCE", 0.25, 100.0) {
        s.distance = v;
    }
    if let Some(v) = number("VICTORY_AMBIENT_TRACED_THICKNESS", 0.01, 10.0) {
        s.thickness = v;
    }
    if let Some(v) = number("VICTORY_AMBIENT_TRACED_BOUNCE", 0.0, 1.0) {
        s.bounce = v;
    }
    if let Some(v) = number("VICTORY_AMBIENT_TRACED_KEEP", 0.0, 16.0) {
        s.keep = v;
    }
    if let Some(v) = number("VICTORY_AMBIENT_TRACED_STEPS", 4.0, 48.0) {
        s.steps = v.round() as u32;
    }
    if let Some(v) = number("VICTORY_AMBIENT_TRACED_HISTORY", 1.0, 255.0) {
        s.history = v.round();
    }
    if let Some(v) = number("VICTORY_AMBIENT_TRACED_HW_FAR", 1.0, 10000.0) {
        s.hw_far = v;
    }
    s.hw = match var("VICTORY_AMBIENT_TRACED_HW").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "check") => Hw::Check,
        Some("force") => Hw::Force,
        _ => Hw::Off,
    };
    if let Some(v) = var("VICTORY_AMBIENT_TRACED_EYE").map(|v| floats(&v))
        && v.len() == 3
    {
        s.eye = [v[0], v[1], v[2]];
    }
    if let Some(v) = var("VICTORY_AMBIENT_TRACED_MOTION").map(|v| floats(&v))
        && v.len() == 2
    {
        s.motion = Some([v[0], v[1]]);
    }
    if let Some(v) = var("VICTORY_AMBIENT_TRACED_SHOW") {
        let v = v.trim().to_ascii_lowercase();
        s.show = SHOW_NAMES.iter().position(|n| *n == v).map_or(0, |k| k as u32 + 1);
    }
    s
}

fn settings() -> &'static Settings {
    static SET: OnceLock<Settings> = OnceLock::new();
    SET.get_or_init(|| {
        let s = parse_settings(|name| std::env::var(name).ok());
        tracing::info!(?s, hw_code = HW_CODE.len(), "traced GI: settings (VICTORY_AMBIENT=traced)");
        println!(
            "traced GI      {} rays at {} of the render size, strength {}, hardware {:?}{}",
            s.rays,
            s.scale,
            s.strength,
            s.hw,
            if HW_CODE.is_empty() { " (not built: no DXC at build time)" } else { "" }
        );
        s
    })
}

/// The estimate's size for a render size: the share of it, at least 1.
fn gi_size(render: [u32; 2], scale: f32) -> [u32; 2] {
    render.map(|v| ((v as f32 * scale).round() as u32).max(1))
}

/// What the title gave its upscaler the last time (FidelityFX's dispatch).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct Noted {
    pub(crate) near: f32,
    pub(crate) far: f32,
    pub(crate) fov_y: f32,
    pub(crate) motion_scale: [f32; 2],
    pub(crate) render: [u32; 2],
    /// The title's motion texture (our console object), 0: none.
    pub(crate) motion: usize,
}

static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

/// Notes the upscaler's dispatch values (`crate::dlss::note_upscale`).
pub(crate) fn note_upscale(n: Noted) {
    *NOTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(n);
}

fn noted() -> Option<Noted> {
    *NOTED.lock().unwrap_or_else(|e| e.into_inner())
}

/// The projection the passes take: tan of half the vertical field of view,
/// the near plane, the far one (0: infinitely far).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Lens {
    tan_y: f32,
    near: f32,
    far: f32,
}

/// The stand-in's (`ambient.rs`).
const STAND_IN: Lens = Lens { tan_y: 0.45, near: 0.1, far: 0.0 };

/// The lens of the upscaler's values if they are a camera's (planes in
/// either order; a far plane over a million near ones is infinitely far).
fn lens_of(n: &Noted) -> Option<Lens> {
    let (near, far) = (n.near.min(n.far), n.near.max(n.far));
    if !(near.is_finite() && near > 0.0) || far <= near || far.is_nan() || !(n.fov_y.is_finite() && (0.05..=3.0).contains(&n.fov_y)) {
        return None;
    }
    let far = if far.is_finite() && far <= near * 1e6 { far } else { 0.0 };
    Some(Lens { tan_y: (n.fov_y * 0.5).tan(), near, far })
}

/// Motion to a shift of the screen: FidelityFX's scale over the render size.
fn motion_to_uv(n: &Noted) -> Option<[f32; 2]> {
    let ok = n.render[0] > 0 && n.render[1] > 0 && n.motion_scale.iter().all(|v| v.is_finite());
    ok.then(|| [n.motion_scale[0] / n.render[0] as f32, n.motion_scale[1] / n.render[1] as f32])
}

/// Whether `VICTORY_AMBIENT=traced` (read alone: the G-buffer's programs are
/// recognised when shaders are made, before the stand-in's switch is).
pub(crate) fn wanted() -> bool {
    static SET: OnceLock<bool> = OnceLock::new();
    *SET.get_or_init(|| std::env::var("VICTORY_AMBIENT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("traced")))
}

/// Descriptor sets used in turn, far more than lists in flight.
const SETS: usize = 256;
/// t0-t2, u0-u14.
const PER_SET: usize = 18;
const SRVS: usize = 3;
/// The fit's words (as `crate::dlss::rr`'s).
const FIT_WORDS: u32 = 32;
const FIT_VALID: usize = 25;
const FIT_AGREEMENT: usize = 26;
const FIT_SOLVES: usize = 27;
/// The counters' words (`traced_common.hlsl` `ST_*`, in bytes there).
const STAT_WORDS: u32 = 16;
/// Resolves between two lines in the log; the counters are copied
/// `LOOK_COPY` resolves in and read at the next line.
const LOOK_EVERY: u32 = 150;
const LOOK_COPY: u32 = 20;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    solve: ID3D12PipelineState,
    prepare: ID3D12PipelineState,
    march: ID3D12PipelineState,
    temporal: ID3D12PipelineState,
    spatial: ID3D12PipelineState,
    compose: ID3D12PipelineState,
    /// The hardware traces' root signature and pipeline, where they built.
    hw: Option<(ID3D12RootSignature, ID3D12PipelineState)>,
    heap: ID3D12DescriptorHeap,
    step: usize,
    next: AtomicUsize,
    fit: ID3D12Resource,
    stats: ID3D12Resource,
    /// The counters (then the fit) as last copied, mapped for good.
    look_at: usize,
    look: ID3D12Resource,
}

// SAFETY: D3D12 objects are free-threaded; `look_at` points into a mapped
// readback buffer the pass keeps.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// The source FXC compiles for one entry.
fn source(part: &str) -> String {
    format!("#define {part}\n{COMMON}\n{PASSES}")
}

/// The entries: (define, entry).
const ENTRIES: [(&str, &str); 8] = [
    ("KEEP", "keep_radiance"),
    ("FIT", "fit_gather"),
    ("FIT", "fit_solve"),
    ("PREPARE", "prepare"),
    ("MARCH", "march"),
    ("TEMPORAL", "temporal"),
    ("SPATIAL", "spatial"),
    ("COMPOSE", "compose"),
];

fn compile(part: &str, entry: &str) -> windows::core::Result<Vec<u8>> {
    let name = std::ffi::CString::new(entry).map_err(|_| windows::core::Error::empty())?;
    crate::host::compile(&source(part), PCSTR(name.as_ptr().cast()), windows::core::s!("cs_5_1"))
}

fn pipeline(device: &ID3D12Device, root: &ID3D12RootSignature, code: &[u8]) -> windows::core::Result<ID3D12PipelineState> {
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: a borrowed pointer the description does not release.
        pRootSignature: unsafe { std::mem::transmute_copy(root) },
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
        ..Default::default()
    };
    // SAFETY: plain creation.
    unsafe { device.CreateComputePipelineState(&desc) }
}

fn make(device: &ID3D12Device) -> windows::core::Result<Pass> {
    let codes: Vec<Vec<u8>> = ENTRIES.iter().map(|(part, entry)| compile(part, entry)).collect::<Result<_, _>>()?;
    // SAFETY: the root signature is inside the shader.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &codes[0])? };
    let mut made = codes.iter().map(|c| pipeline(device, &root, c));
    let mut next = || made.next().unwrap_or_else(|| Err(windows::core::Error::empty()));
    let (keep, gather, solve, prepare) = (next()?, next()?, next()?, next()?);
    let (march, temporal, spatial, compose) = (next()?, next()?, next()?, next()?);
    let hw = if HW_CODE.is_empty() {
        None
    } else {
        // SAFETY: as above, DXC's container with its root signature.
        let built = unsafe { device.CreateRootSignature::<ID3D12RootSignature>(0, HW_CODE) }
            .and_then(|r| pipeline(device, &r, HW_CODE).map(|p| (r, p)));
        built.inspect_err(|e| tracing::warn!(error = %e, "traced GI: the hardware traces did not build")).ok()
    };
    // SAFETY: plain creation and query.
    let (heap, step) = unsafe {
        (
            device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: (SETS * PER_SET) as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?,
            device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize,
        )
    };
    let fit = crate::dlss::rr::buffer(device, D3D12_HEAP_TYPE_DEFAULT, u64::from(FIT_WORDS) * 4, D3D12_RESOURCE_STATE_COMMON)?;
    let stats = crate::dlss::rr::buffer(device, D3D12_HEAP_TYPE_DEFAULT, u64::from(STAT_WORDS) * 4, D3D12_RESOURCE_STATE_COMMON)?;
    let look = crate::dlss::rr::buffer(
        device,
        D3D12_HEAP_TYPE_READBACK,
        u64::from(STAT_WORDS + FIT_WORDS) * 4,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )?;
    let mut at = std::ptr::null_mut();
    // SAFETY: a readback buffer, mapped for good (read only by the CPU).
    unsafe { look.Map(0, None, Some(&mut at))? };
    Ok(Pass {
        root,
        keep,
        gather,
        solve,
        prepare,
        march,
        temporal,
        spatial,
        compose,
        hw,
        heap,
        step,
        next: AtomicUsize::new(0),
        fit,
        stats,
        look_at: at as usize,
        look,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = crate::host::host()?;
        make(&host.device)
            .inspect(|p| {
                let hw = if p.hw.is_some() { "built" } else { "not built" };
                tracing::info!(hw, "traced GI: passes made");
            })
            .inspect_err(|e| tracing::warn!(error = %e, "traced GI: the passes did not build"))
            .ok()
    })
    .as_ref()
}

/// Our textures at one estimate size, in the unordered-access state.
struct Targets {
    size: [u32; 2],
    geo: [ID3D12Resource; 2],
    rad: ID3D12Resource,
    noisy: ID3D12Resource,
    hist: [ID3D12Resource; 2],
    filtered: ID3D12Resource,
    hwmask: ID3D12Resource,
    vish: [ID3D12Resource; 2],
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Targets {}
// SAFETY: as above.
unsafe impl Sync for Targets {}

static TARGETS: Mutex<Option<Arc<Targets>>> = Mutex::new(None);
/// Resolves recorded (the history's turn), and whether the history is new.
static FRAME: AtomicU32 = AtomicU32::new(0);
static FRESH: AtomicBool = AtomicBool::new(true);
/// The check of the eye: 0 not yet said, 1 holds (applied), 2 refused.
static TRUST: AtomicU8 = AtomicU8::new(0);
/// The motion's sign: set when the history, reprojected the other way,
/// finds its surfaces far more often (the log says so).
static FLIPPED: AtomicBool = AtomicBool::new(false);
/// The counters as read at the last line.
static LAST: Mutex<[u32; STAT_WORDS as usize]> = Mutex::new([0; STAT_WORDS as usize]);

fn targets(device: &ID3D12Device, size: [u32; 2]) -> Option<Arc<Targets>> {
    let mut kept = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = kept.as_ref().filter(|t| t.size == size) {
        return Some(t.clone());
    }
    let tex = |format| crate::dlss::rr::texture(device, (size[0], size[1]), format);
    let f16 = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let made = (|| -> Result<Targets, String> {
        Ok(Targets {
            size,
            geo: [tex(f16)?, tex(f16)?],
            rad: tex(f16)?,
            noisy: tex(f16)?,
            hist: [tex(f16)?, tex(f16)?],
            filtered: tex(f16)?,
            hwmask: tex(DXGI_FORMAT_R32_UINT)?,
            vish: [tex(DXGI_FORMAT_R16G16_FLOAT)?, tex(DXGI_FORMAT_R16G16_FLOAT)?],
        })
    })();
    match made {
        Ok(t) => {
            tracing::info!(?size, "traced GI: textures made");
            FRESH.store(true, Ordering::Relaxed);
            let t = Arc::new(t);
            *kept = Some(t.clone());
            Some(t)
        }
        Err(e) => {
            tracing::warn!(%e, "traced GI: no textures");
            None
        }
    }
}

fn uav_tex(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: format, ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D, ..Default::default() }
}

fn uav_buffer(format: DXGI_FORMAT, elements: u32, stride: u32, raw: bool) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                FirstElement: 0,
                NumElements: elements,
                StructureByteStride: stride,
                CounterOffsetInBytes: 0,
                Flags: if raw { D3D12_BUFFER_UAV_FLAG_RAW } else { D3D12_BUFFER_UAV_FLAG_NONE },
            },
        },
    }
}

/// The views of one record.
struct Bound<'a> {
    depth: Option<&'a ID3D12Resource>,
    gnormals: Option<&'a ID3D12Resource>,
    motion: Option<&'a ID3D12Resource>,
    /// u0 and its format: the light image or the radiance cache.
    image: (&'a ID3D12Resource, DXGI_FORMAT),
    points: &'a ID3D12Resource,
    cells: &'a ID3D12Resource,
}

/// Writes one set of views; its place in the heap for the shaders.
fn views(p: &Pass, t: &Targets, b: &Bound, cur: usize) -> (D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_GPU_DESCRIPTOR_HANDLE) {
    let host = crate::host::host().expect("the passes exist only with a host");
    let d = &host.device;
    let at = p.next.fetch_add(1, Ordering::Relaxed) % SETS * PER_SET;
    // SAFETY: plain queries and view creations of live resources into a set
    // no list in flight reads (`SETS`).
    unsafe {
        let (cpu, gpu) = (p.heap.GetCPUDescriptorHandleForHeapStart(), p.heap.GetGPUDescriptorHandleForHeapStart());
        let slot = |k: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + (at + k) * p.step };
        let srv = |r: Option<&ID3D12Resource>, k: usize, fallback: DXGI_FORMAT, view: &dyn Fn(DXGI_FORMAT) -> DXGI_FORMAT| match r {
            Some(r) => d.CreateShaderResourceView(r, Some(&crate::dlss::rr::srv(view(r.GetDesc().Format))), slot(k)),
            None => d.CreateShaderResourceView(None, Some(&crate::dlss::rr::srv(fallback)), slot(k)),
        };
        srv(b.depth, 0, DXGI_FORMAT_R32_FLOAT, &crate::dlss::rr::depth_view);
        srv(b.gnormals, 1, DXGI_FORMAT_R8G8B8A8_UNORM, &|f| crate::dlss::rr::colour_view(f, false));
        srv(b.motion, 2, DXGI_FORMAT_R16G16_FLOAT, &|f| if f == DXGI_FORMAT_R16G16_TYPELESS { DXGI_FORMAT_R16G16_FLOAT } else { f });
        let u = |k: usize| slot(SRVS + k);
        let f16 = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let other = 1 - cur;
        d.CreateUnorderedAccessView(b.image.0, None, Some(&uav_tex(b.image.1)), u(0));
        d.CreateUnorderedAccessView(&t.geo[cur], None, Some(&uav_tex(f16)), u(1));
        d.CreateUnorderedAccessView(&t.geo[other], None, Some(&uav_tex(f16)), u(2));
        d.CreateUnorderedAccessView(&t.rad, None, Some(&uav_tex(f16)), u(3));
        d.CreateUnorderedAccessView(&t.noisy, None, Some(&uav_tex(f16)), u(4));
        d.CreateUnorderedAccessView(&t.hist[cur], None, Some(&uav_tex(f16)), u(5));
        d.CreateUnorderedAccessView(&t.hist[other], None, Some(&uav_tex(f16)), u(6));
        d.CreateUnorderedAccessView(&t.filtered, None, Some(&uav_tex(f16)), u(7));
        d.CreateUnorderedAccessView(&t.hwmask, None, Some(&uav_tex(DXGI_FORMAT_R32_UINT)), u(8));
        let elements = |r: &ID3D12Resource| (r.GetDesc().Width / 16) as u32;
        d.CreateUnorderedAccessView(b.points, None, Some(&uav_buffer(DXGI_FORMAT_UNKNOWN, elements(b.points), 16, false)), u(9));
        d.CreateUnorderedAccessView(b.cells, None, Some(&uav_buffer(DXGI_FORMAT_UNKNOWN, elements(b.cells), 16, false)), u(10));
        d.CreateUnorderedAccessView(&p.fit, None, Some(&uav_buffer(DXGI_FORMAT_R32_UINT, FIT_WORDS, 0, false)), u(11));
        d.CreateUnorderedAccessView(&p.stats, None, Some(&uav_buffer(DXGI_FORMAT_R32_TYPELESS, STAT_WORDS, 0, true)), u(12));
        d.CreateUnorderedAccessView(&t.vish[cur], None, Some(&uav_tex(DXGI_FORMAT_R16G16_FLOAT)), u(13));
        d.CreateUnorderedAccessView(&t.vish[other], None, Some(&uav_tex(DXGI_FORMAT_R16G16_FLOAT)), u(14));
        let handle = |k: usize| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + ((at + k) * p.step) as u64 };
        (handle(0), handle(SRVS))
    }
}

fn barrier(l: &ID3D12GraphicsCommandList) {
    let b = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { l.ResourceBarrier(&[b]) };
}

/// A 2D texture of one slice, one view of its first level: what the passes
/// take (an array or a volume is left to the stand-in).
fn plain(r: &ID3D12Resource) -> bool {
    // SAFETY: a plain query.
    let d = unsafe { r.GetDesc() };
    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.DepthOrArraySize == 1
}

/// The root constants for a record.
fn words(render: [u32; 2], gi: [u32; 2], lens: Lens, flags: u32, mv: [f32; 2]) -> [u32; 32] {
    let s = settings();
    let mut w = [0u32; 32];
    let f = |v: f32| v.to_bits();
    w[0] = render[0];
    w[1] = render[1];
    w[2] = gi[0];
    w[3] = gi[1];
    w[4] = f(lens.tan_y);
    w[5] = f(lens.near);
    w[6] = f(lens.far);
    w[7] = f(render[0] as f32 / render[1].max(1) as f32);
    w[8] = f(s.strength);
    w[9] = s.rays;
    w[10] = FRAME.load(Ordering::Relaxed);
    w[11] = flags;
    w[12] = f(mv[0]);
    w[13] = f(mv[1]);
    w[14] = f(s.distance);
    w[15] = f(s.thickness);
    w[16] = f(s.bounce);
    w[17] = f(s.keep);
    w[18] = s.show;
    w[19] = s.steps;
    w[20] = f(s.eye[0]);
    w[21] = f(s.eye[1]);
    w[22] = f(s.eye[2]);
    w[23] = f(s.hw_far);
    w[24] = f(s.history);
    // The share of the slow mean in the light around, as the raise has it.
    w[25] = f(0.2);
    w
}

/// After the title's radiance cache was written: our copy of it at the
/// estimate's size (none before the first resolve gave the size).
pub(crate) fn keep(list: &HostList, radiance: &ID3D12Resource, points: &ID3D12Resource, cells: &ID3D12Resource) -> bool {
    let (Some(p), Some(t)) = (pass(), TARGETS.lock().unwrap_or_else(|e| e.into_inner()).clone()) else {
        return false;
    };
    if !plain(radiance) {
        return false;
    }
    let b = Bound {
        depth: None,
        gnormals: None,
        motion: None,
        image: (radiance, DXGI_FORMAT_R11G11B10_FLOAT),
        points,
        cells,
    };
    let cur = FRAME.load(Ordering::Relaxed) as usize & 1;
    let (srvs, uavs) = views(p, &t, &b, cur);
    let w = words([1, 1], t.size, STAND_IN, 0, [0.0; 2]);
    list.keep(&t.rad);
    let l = &list.list;
    // SAFETY: an open list; our heap and pipelines; the radiance cache is
    // in the unordered-access state the title's program just wrote it in.
    unsafe {
        barrier(l);
        l.SetDescriptorHeaps(&[Some(p.heap.clone())]);
        l.SetComputeRootSignature(&p.root);
        l.SetComputeRoot32BitConstants(0, 32, w.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, srvs);
        l.SetComputeRootDescriptorTable(2, uavs);
        l.SetPipelineState(&p.keep);
        l.Dispatch(t.size[0].div_ceil(8), t.size[1].div_ceil(8), 1);
        barrier(l);
    }
    true
}

/// The G-buffer's normals and the motion, moved to a readable state, if
/// they are at the render size.
fn gbuffer_inputs<'a>(pass: &mut crate::external::Pass<'a>, size: [u32; 2]) -> (Option<&'a ID3D12Resource>, Option<&'a ID3D12Resource>, bool) {
    use crate::dlss::rr::{BYTES, DECODED_SET, gbuffer_target};
    let size = (size[0], size[1]);
    let normals = gbuffer_target(pass, 1, size, DECODED_SET, BYTES);
    let rg16 = [DXGI_FORMAT_R16G16_FLOAT.0 as u32, DXGI_FORMAT_R16G16_TYPELESS.0 as u32];
    let mut from_gbuffer = true;
    let mut motion = gbuffer_target(pass, 4, size, DECODED_SET, &rg16);
    if motion.is_none()
        && let Some(n) = noted()
        && n.motion != 0
        && crate::external::host_texture(n.motion as *const _)
            .is_some_and(|h| (h.width, h.height) == (u64::from(size.0), size.1) && rg16.contains(&h.format))
    {
        from_gbuffer = false;
        motion = pass.resource(n.motion as *const _, crate::external::READ, false);
    }
    (normals, motion, from_gbuffer)
}

/// After the title's resolve: our estimate written over its light image.
pub(crate) fn resolve(
    list: &HostList,
    light: &ID3D12Resource,
    depth: &ID3D12Resource,
    size: [u32; 2],
    points: &ID3D12Resource,
    cells: &ID3D12Resource,
) -> bool {
    let Some(p) = pass() else {
        return false;
    };
    let s = settings();
    if !plain(light) || !plain(depth) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!("traced GI: the light or the depth is no plain texture; nothing written");
        }
        return false;
    }
    let Some(host) = crate::host::host() else {
        return false;
    };
    let gi = gi_size(size, s.scale);
    let Some(t) = targets(&host.device, gi) else {
        return false;
    };
    let mut external = crate::external::Pass::new(list);
    let (gnormals, motion, motion_from_gbuffer) = gbuffer_inputs(&mut external, size);
    let noted = noted();
    let lens = noted.as_ref().and_then(lens_of).unwrap_or(STAND_IN);
    let mv = s.motion.or_else(|| noted.as_ref().and_then(motion_to_uv));
    say_inputs(gnormals.is_some(), motion.map(|_| motion_from_gbuffer), noted.is_some() && lens != STAND_IN, mv.is_some(), lens);
    let n = FRAME.fetch_add(1, Ordering::Relaxed);
    let cur = n as usize & 1;
    let fresh = FRESH.swap(false, Ordering::Relaxed);
    let tlas = (s.hw != Hw::Off && p.hw.is_some() && TRUST.load(Ordering::Relaxed) != 2)
        .then(crate::rtcores::primary_tlas_gpu_va)
        .flatten();
    let apply = tlas.is_some() && (s.hw == Hw::Force || TRUST.load(Ordering::Relaxed) == 1);
    let flags = [
        (gnormals.is_some(), HAS_GNORMALS),
        (motion.is_some() && mv.is_some(), HAS_MOTION),
        (tlas.is_some(), HW_TRACE),
        (apply, HW_APPLY),
        (!fresh, HISTORY),
        (tlas.is_some() && s.hw == Hw::Check, EYE_CHECK),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .fold(0, |f, (_, bit)| f | bit);
    let b = Bound { depth: Some(depth), gnormals, motion, image: (light, DXGI_FORMAT_R32_UINT), points, cells };
    let (srvs, uavs) = views(p, &t, &b, cur);
    let sign = if FLIPPED.load(Ordering::Relaxed) { -1.0 } else { 1.0 };
    let w = words(size, gi, lens, flags, mv.map_or([0.0; 2], |m| [m[0] * sign, m[1] * sign]));
    if n.is_multiple_of(LOOK_EVERY) && n > 0 {
        look(p, s);
    }
    let copy = n % LOOK_EVERY == LOOK_COPY;
    let ours = [&t.geo[0], &t.geo[1], &t.rad, &t.noisy, &t.hist[0], &t.hist[1], &t.filtered, &t.hwmask, &t.vish[0], &t.vish[1]];
    for r in ours {
        list.keep(r);
    }
    let l = external.list();
    let (x, y) = (gi[0].div_ceil(8), gi[1].div_ceil(8));
    // SAFETY: an open list; our heap, pipelines, buffers and textures; the
    // title's light image and depth in the states its resolve just used
    // them in, the G-buffer's targets moved to readable ones above; the
    // structure the host keeps for the title's traces.
    unsafe {
        barrier(l);
        l.SetDescriptorHeaps(&[Some(p.heap.clone())]);
        let bind = |root: &ID3D12RootSignature| {
            l.SetComputeRootSignature(root);
            l.SetComputeRoot32BitConstants(0, 32, w.as_ptr().cast(), 0);
            l.SetComputeRootDescriptorTable(1, srvs);
            l.SetComputeRootDescriptorTable(2, uavs);
        };
        let run = |pso: &ID3D12PipelineState, x: u32, y: u32| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, 1);
            barrier(l);
        };
        bind(&p.root);
        if gnormals.is_some() {
            run(&p.gather, size[0].div_ceil(16), size[1].div_ceil(16));
            run(&p.solve, 1, 1);
        }
        run(&p.prepare, x, y);
        if let (Some(va), Some((root, pso))) = (tlas, p.hw.as_ref()) {
            bind(root);
            l.SetComputeRootShaderResourceView(3, va);
            run(pso, x, y);
            bind(&p.root);
        }
        run(&p.march, x, y);
        run(&p.temporal, x, y);
        run(&p.spatial, x, y);
        run(&p.compose, size[0].div_ceil(8), size[1].div_ceil(8));
        if copy {
            let to = |r: &ID3D12Resource, a, b| crate::host::transition(r, a, b);
            let (uav, src) = (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
            l.ResourceBarrier(&[to(&p.stats, uav, src), to(&p.fit, uav, src)]);
            l.CopyBufferRegion(&p.look, 0, &p.stats, 0, u64::from(STAT_WORDS) * 4);
            l.CopyBufferRegion(&p.look, u64::from(STAT_WORDS) * 4, &p.fit, 0, u64::from(FIT_WORDS) * 4);
            l.ResourceBarrier(&[to(&p.stats, src, uav), to(&p.fit, src, uav)]);
        }
    }
    true
}

/// Says once which inputs are the title's.
fn say_inputs(normals: bool, motion: Option<bool>, camera: bool, scale: bool, lens: Lens) {
    static SAID: AtomicU8 = AtomicU8::new(0);
    let key = 1 | u8::from(normals) << 1 | u8::from(motion.is_some()) << 2 | u8::from(camera) << 3 | u8::from(scale) << 4;
    if SAID.swap(key, Ordering::Relaxed) == key {
        return;
    }
    let motion = match motion {
        Some(true) => "the G-buffer's fifth target",
        Some(false) => "the upscaler's",
        None => "none (no reprojection)",
    };
    tracing::info!(
        normals,
        motion,
        camera,
        motion_scale = scale,
        ?lens,
        "traced GI: inputs (normals: the G-buffer's, else the depth's; camera: the upscaler's, else the stand-in's)"
    );
    println!(
        "traced GI      inputs: normals {}, motion {motion}{}, camera {} (tan {:.4}, near {}, far {})",
        if normals { "G-buffer" } else { "depth" },
        if scale { "" } else { " (no scale known: unused)" },
        if camera { "upscaler's" } else { "stand-in" },
        lens.tan_y,
        lens.near,
        lens.far
    );
}

/// The counters since the last line, as fractions, for the log.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    frames: u32,
    rays_per_pixel: f32,
    screen_hits: f32,
    left: f32,
    hw_hits: f32,
    eye_rays: u32,
    eye_hit: f32,
    eye_agree: f32,
    resets: f32,
    /// As `resets`, with the motion turned round, and without motion.
    resets_flipped: f32,
    resets_still: f32,
}

fn looked(now: &[u32], before: &[u32]) -> Look {
    let d = |k: usize| now[k].wrapping_sub(before[k]);
    let share = |a: u32, b: u32| if b == 0 { 0.0 } else { a as f32 / b as f32 };
    let rays = d(0);
    let pixels = d(9);
    Look {
        frames: d(10),
        rays_per_pixel: share(rays, pixels),
        screen_hits: share(d(1), rays),
        left: share(d(2), rays),
        hw_hits: share(d(3), d(4)),
        eye_rays: d(5),
        eye_hit: share(d(6), d(5)),
        eye_agree: share(d(7), d(5)),
        resets: share(d(8), pixels),
        resets_flipped: share(d(11), pixels),
        resets_still: share(d(12), pixels),
    }
}

/// Whether the motion's sign is better the other way: with it turned round
/// the history misses under half as often, by two points at least.
fn flip_motion(l: &Look) -> bool {
    l.frames >= 30 && l.resets_flipped < 0.5 * l.resets && l.resets - l.resets_flipped > 0.02
}

/// What the check of the eye makes of a look: `Some(true)` holds, `Some(false)`
/// refused, `None` not enough rays or between.
fn verdict(l: &Look) -> Option<bool> {
    if l.eye_rays < 32 {
        return None;
    }
    if l.eye_agree >= 0.6 {
        Some(true)
    } else if l.eye_agree < 0.3 {
        Some(false)
    } else {
        None
    }
}

/// Reads the last copy of the counters and the fit (copied 130 resolves
/// before: long run), says them, and decides on the hardware traces.
fn look(p: &Pass, s: &Settings) {
    let words: Vec<u32> = (0..(STAT_WORDS + FIT_WORDS) as usize)
        // SAFETY: inside the mapped buffer.
        .map(|k| unsafe { std::ptr::read_volatile((p.look_at as *const u32).add(k)) })
        .collect();
    let (now, fit) = words.split_at(STAT_WORDS as usize);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let l = looked(now, &last[..]);
    last.copy_from_slice(now);
    drop(last);
    if l.frames == 0 {
        return;
    }
    let agreement = f32::from_bits(fit[FIT_AGREEMENT]);
    let holds = fit[FIT_VALID] != 0;
    tracing::info!(?l, fit_solves = fit[FIT_SOLVES], agreement, holds, "traced GI");
    println!(
        "traced GI      {} frames: {:.1} rays a texel, on screen {:.0}%, off screen {:.0}%, hardware hits {:.0}%, eye check {}: {:.0}% hit, {:.0}% at the depth, history resets {:.1}% (motion turned round {:.1}%, none {:.1}%), normals fit {agreement:.3} ({})",
        l.frames,
        l.rays_per_pixel,
        l.screen_hits * 100.0,
        l.left * 100.0,
        l.hw_hits * 100.0,
        l.eye_rays,
        l.eye_hit * 100.0,
        l.eye_agree * 100.0,
        l.resets * 100.0,
        l.resets_flipped * 100.0,
        l.resets_still * 100.0,
        if holds { "holds" } else { "too poor: depth normals, no hardware traces" }
    );
    if s.motion.is_none() && flip_motion(&l) {
        let now = !FLIPPED.fetch_xor(true, Ordering::Relaxed);
        tracing::warn!(flipped = now, "traced GI: the history finds its surfaces far more often with the motion turned round: turned");
        println!("traced GI      motion turned round (history resets {:.1}% against {:.1}%)", l.resets_flipped * 100.0, l.resets * 100.0);
    }
    if s.hw != Hw::Check {
        return;
    }
    match verdict(&l) {
        Some(true) if TRUST.swap(1, Ordering::Relaxed) != 1 => {
            tracing::info!("traced GI: the structure has the surfaces where the depth has them: hardware traces applied");
            println!("traced GI      eye check holds: hardware traces applied");
        }
        Some(false) if TRUST.swap(2, Ordering::Relaxed) != 2 => {
            tracing::warn!(
                eye = ?s.eye,
                "traced GI: the structure has no surfaces where the depth has them seen from this eye: hardware traces stop"
            );
            println!("traced GI      eye check refused ({:?} is not the eye's place): hardware traces stop", s.eye);
        }
        _ => {}
    }
}

#[cfg(test)]
mod mirror {
    //! The shaders' math on the CPU, for the tests.

    pub(super) fn view_z(lens: super::Lens, d: f32) -> f32 {
        let d = d.max(1e-7);
        if lens.far > 0.0 {
            lens.near * lens.far / ((lens.far - lens.near) * d + lens.near)
        } else {
            (lens.near / d).min(10000.0)
        }
    }

    pub(super) fn at_uv(lens: super::Lens, aspect: f32, uv: [f32; 2], z: f32) -> [f32; 3] {
        let ndc = [uv[0] * 2.0 - 1.0, uv[1] * 2.0 - 1.0];
        [ndc[0] * lens.tan_y * aspect * z, -ndc[1] * lens.tan_y * z, z]
    }

    pub(super) fn to_uv(lens: super::Lens, aspect: f32, v: [f32; 3]) -> [f32; 2] {
        let ndc = [v[0] / (v[2] * lens.tan_y * aspect), -v[1] / (v[2] * lens.tan_y)];
        [ndc[0] * 0.5 + 0.5, ndc[1] * 0.5 + 0.5]
    }

    pub(super) fn basis(n: [f32; 3]) -> ([f32; 3], [f32; 3]) {
        let s = if n[2] >= 0.0 { 1.0 } else { -1.0 };
        let a = -1.0 / (s + n[2]);
        let c = n[0] * n[1] * a;
        ([1.0 + s * n[0] * n[0] * a, s * c, -s * n[0]], [c, s + n[1] * n[1] * a, -n[1]])
    }

    pub(super) fn cosine_dir(n: [f32; 3], u: [f32; 2]) -> [f32; 3] {
        let r = u[0].sqrt();
        let phi = 2.0 * std::f32::consts::PI * u[1];
        let (t, b) = basis(n);
        let z = (1.0 - u[0]).max(0.0).sqrt();
        let v: Vec<f32> = (0..3).map(|i| t[i] * r * phi.cos() + b[i] * r * phi.sin() + n[i] * z).collect();
        let l = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        [v[0] / l, v[1] / l, v[2] / l]
    }

    pub(super) fn r2(start: [f32; 2], k: u32) -> [f32; 2] {
        let f = |x: f32| x - x.floor();
        [f(start[0] + 0.754_877_7 * (k + 1) as f32), f(start[1] + 0.569_840_3 * (k + 1) as f32)]
    }

    /// R9G9B9E5 as the shaders pack and unpack it.
    pub(super) fn pack(c: [f32; 3]) -> u32 {
        let c = c.map(|v| v.clamp(0.0, 65408.0));
        let top = c[0].max(c[1]).max(c[2]);
        let mut e = (top.max(1e-9).log2().floor() as i32 + 16).clamp(0, 31);
        let mut scale = 2f32.powi(24 - e);
        if top * scale >= 511.5 {
            e = (e + 1).min(31);
            scale = 2f32.powi(24 - e);
        }
        let m = c.map(|v| ((v * scale + 0.5) as u32).min(511));
        m[0] | m[1] << 9 | m[2] << 18 | (e as u32) << 27
    }

    pub(super) fn unpack(v: u32) -> [f32; 3] {
        let s = 2f32.powi((v >> 27) as i32 - 24);
        [(v & 511) as f32 * s, ((v >> 9) & 511) as f32 * s, ((v >> 18) & 511) as f32 * s]
    }
}

#[cfg(test)]
mod tests {
    use super::mirror::*;
    use super::*;

    fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    #[test]
    fn switches() {
        let none = parse_settings(|_| None);
        assert_eq!(none, Settings::default());
        assert_eq!(none.rays, 4);
        assert_eq!(none.hw, Hw::Off);
        let set = |pairs: &'static [(&'static str, &'static str)]| {
            parse_settings(move |n| pairs.iter().find(|p| p.0 == n).map(|p| p.1.to_owned()))
        };
        let s = set(&[
            ("VICTORY_AMBIENT_TRACED_RAYS", "6"),
            ("VICTORY_AMBIENT_TRACED_SCALE", "0.25"),
            ("VICTORY_AMBIENT_TRACED_STRENGTH", "1.2"),
            ("VICTORY_AMBIENT_TRACED_HW", "1"),
            ("VICTORY_AMBIENT_TRACED_SHOW", "ao"),
            ("VICTORY_AMBIENT_TRACED_EYE", "1, 2,3"),
            ("VICTORY_AMBIENT_TRACED_MOTION", "0.5,-0.5"),
        ]);
        assert_eq!((s.rays, s.scale, s.strength, s.hw, s.show), (6, 0.25, 1.2, Hw::Check, 2));
        assert_eq!(s.eye, [1.0, 2.0, 3.0]);
        assert_eq!(s.motion, Some([0.5, -0.5]));
        let s = set(&[("VICTORY_AMBIENT_TRACED_RAYS", "40"), ("VICTORY_AMBIENT_TRACED_HW", "force"), ("VICTORY_AMBIENT_TRACED_SHOW", "hw")]);
        assert_eq!((s.rays, s.hw, s.show), (8, Hw::Force, 4));
        let s = set(&[("VICTORY_AMBIENT_TRACED_SCALE", "nan"), ("VICTORY_AMBIENT_TRACED_SHOW", "what")]);
        assert_eq!((s.scale, s.show), (0.5, 0));
    }

    #[test]
    fn sizes() {
        assert_eq!(gi_size([1707, 960], 0.5), [854, 480]);
        assert_eq!(gi_size([1707, 960], 0.25), [427, 240]);
        assert_eq!(gi_size([1, 1], 0.125), [1, 1]);
    }

    #[test]
    fn the_upscalers_camera() {
        let n = Noted { near: 0.1, far: 5000.0, fov_y: 0.9, motion_scale: [1707.0, 960.0], render: [1707, 960], motion: 0 };
        let l = lens_of(&n).unwrap();
        assert!((l.tan_y - 0.45f32.tan()).abs() < 1e-6 && l.near == 0.1 && l.far == 5000.0);
        // Planes in either order; infinitely far past a million near planes.
        let l = lens_of(&Noted { near: f32::INFINITY, far: 0.2, ..n }).unwrap();
        assert_eq!((l.near, l.far), (0.2, 0.0));
        assert!(lens_of(&Noted { fov_y: 0.0, ..n }).is_none());
        assert!(lens_of(&Noted { near: 0.0, ..n }).is_none());
        assert_eq!(motion_to_uv(&n), Some([1.0, 1.0]));
        assert_eq!(motion_to_uv(&Noted { render: [0, 960], ..n }), None);
    }

    #[test]
    fn view_space_round_trips() {
        let lens = Lens { tan_y: 0.45, near: 0.1, far: 2000.0 };
        // Inverted depth: 1 at the near plane, 0 at the far one.
        assert!((view_z(lens, 1.0) - 0.1).abs() < 1e-6);
        assert!((view_z(lens, 0.0) - 2000.0).abs() < 2000.0 * 0.01);
        assert!((view_z(STAND_IN, 0.01) - 10.0).abs() < 1e-4);
        for uv in [[0.5, 0.5], [0.1, 0.9], [0.95, 0.05]] {
            let v = at_uv(lens, 16.0 / 9.0, uv, 7.0);
            let back = to_uv(lens, 16.0 / 9.0, v);
            assert!((back[0] - uv[0]).abs() < 1e-5 && (back[1] - uv[1]).abs() < 1e-5, "{uv:?} {back:?}");
        }
        // Up on screen is up in the view.
        assert!(at_uv(lens, 1.0, [0.5, 0.0], 1.0)[1] > 0.0);
    }

    #[test]
    fn reprojection_follows_the_upscalers_convention() {
        // FidelityFX: previous = current + motion * scale / render size; a
        // motion of -10 pixels across a 1000-wide render moves 0.01 left.
        let n = Noted { near: 0.1, far: 1000.0, fov_y: 0.9, motion_scale: [1000.0, 500.0], render: [1000, 500], motion: 0 };
        let s = motion_to_uv(&n).unwrap();
        let mv = [-10.0 / 1000.0, 5.0 / 500.0];
        let prev = [0.5 + mv[0] * s[0], 0.5 + mv[1] * s[1]];
        assert!((prev[0] - 0.49).abs() < 1e-6 && (prev[1] - 0.51).abs() < 1e-6);
    }

    #[test]
    fn bases_are_orthonormal() {
        for n in [[0.0, 0.0, 1.0], [0.0, 0.0, -1.0], [0.6, 0.0, 0.8], [0.0, -0.6, -0.8], [0.577, 0.577, 0.577]] {
            let l = dot(n, n).sqrt();
            let n = n.map(|c| c / l);
            let (t, b) = basis(n);
            for (x, y) in [(t, b), (t, n), (b, n)] {
                assert!(dot(x, y).abs() < 1e-5);
            }
            assert!((dot(t, t) - 1.0).abs() < 1e-5 && (dot(b, b) - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn rays_are_cosine_weighted_in_the_hemisphere() {
        let n = {
            let v = [0.3f32, -0.5, -0.8];
            let l = dot(v, v).sqrt();
            v.map(|c| c / l)
        };
        let mut sum = 0.0;
        let count = 4096;
        for k in 0..count {
            let d = cosine_dir(n, r2([0.13, 0.71], k));
            let c = dot(d, n);
            assert!(c >= -1e-5, "below the surface: {c}");
            sum += c;
        }
        // The mean cosine of a cosine-weighted hemisphere is 2/3.
        let mean = sum / count as f32;
        assert!((mean - 2.0 / 3.0).abs() < 0.01, "{mean}");
    }

    #[test]
    fn r2_spreads_a_few_rays() {
        // Four rays from any start: no two closer than a sixth in the square
        // (torus distance).
        for start in [[0.0, 0.0], [0.37, 0.91], [0.99, 0.5]] {
            let s: Vec<[f32; 2]> = (0..4).map(|k| r2(start, k)).collect();
            for i in 0..4 {
                for j in i + 1..4 {
                    let t = |a: f32, b: f32| {
                        let d = (a - b).abs();
                        d.min(1.0 - d)
                    };
                    let d = (t(s[i][0], s[j][0]).powi(2) + t(s[i][1], s[j][1]).powi(2)).sqrt();
                    assert!(d > 1.0 / 6.0, "{start:?}: {d}");
                }
            }
        }
    }

    #[test]
    fn the_light_image_packs_as_the_title_reads_it() {
        for c in [[0.0, 0.0, 0.0], [0.8, 0.7, 0.5], [12.0, 0.01, 3.0], [1000.0, 900.0, 0.0]] {
            let back = unpack(pack(c));
            for i in 0..3 {
                let top = c[0].max(c[1]).max(c[2]);
                assert!((back[i] - c[i]).abs() <= top / 256.0 + 1e-6, "{c:?} {back:?}");
            }
        }
    }

    #[test]
    fn world_rays_from_the_fitted_rotation() {
        // A camera turned about two axes: view = R world. The fit of
        // G-buffer normals (world) to view normals finds R; the hardware
        // rays go back by its transpose.
        let (a, b) = (0.7f32, -0.3f32);
        let ry = [[a.cos(), 0.0, a.sin()], [0.0, 1.0, 0.0], [-a.sin(), 0.0, a.cos()]];
        let rx = [[1.0, 0.0, 0.0], [0.0, b.cos(), -b.sin()], [0.0, b.sin(), b.cos()]];
        let mul = |m: [[f32; 3]; 3], v: [f32; 3]| [dot(m[0], v), dot(m[1], v), dot(m[2], v)];
        let r: [[f32; 3]; 3] = std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| rx[i][k] * ry[k][j]).sum()));
        let mut m = [[0.0f32; 3]; 3];
        for k in 0..64 {
            let w = cosine_dir([0.0, 1.0, 0.0], r2([0.2, 0.4], k));
            // Through the G-buffer's encoding, as the deferred programs store it.
            let (g0, g1, g2) = crate::dlss::rr::encode_normal(w);
            let g = crate::dlss::rr::decode_normal(g0, g1, g2);
            let v = mul(r, w);
            for (i, row) in m.iter_mut().enumerate() {
                for (j, x) in row.iter_mut().enumerate() {
                    *x += v[i] * g[j];
                }
            }
        }
        let q = crate::dlss::rr::nearest_orthogonal(m).unwrap();
        let view_ray = [0.2f32, 0.1, 0.97];
        // world = transpose(Q) view: the shader's mul(view, Q).
        let world: [f32; 3] = std::array::from_fn(|j| (0..3).map(|i| view_ray[i] * q[i][j]).sum());
        let back = mul(r, world);
        for i in 0..3 {
            assert!((back[i] - view_ray[i]).abs() < 0.01, "{back:?}");
        }
    }

    #[test]
    fn the_eye_check_decides_only_on_enough_rays() {
        let base = Look {
            frames: 150,
            rays_per_pixel: 4.0,
            screen_hits: 0.3,
            left: 0.4,
            hw_hits: 0.2,
            eye_rays: 100,
            eye_hit: 0.9,
            eye_agree: 0.8,
            resets: 0.01,
            resets_flipped: 0.02,
            resets_still: 0.05,
        };
        assert_eq!(verdict(&base), Some(true));
        assert_eq!(verdict(&Look { eye_agree: 0.1, ..base }), Some(false));
        assert_eq!(verdict(&Look { eye_agree: 0.45, ..base }), None);
        assert_eq!(verdict(&Look { eye_rays: 10, ..base }), None);
        assert!(!flip_motion(&base));
        assert!(flip_motion(&Look { resets: 0.18, resets_flipped: 0.04, ..base }));
        assert!(!flip_motion(&Look { resets: 0.18, resets_flipped: 0.12, ..base }));
        assert!(!flip_motion(&Look { resets: 0.18, resets_flipped: 0.04, frames: 5, ..base }));
        let now = [40, 12, 16, 4, 20, 100, 90, 80, 1, 10, 150, 0, 0, 0, 0, 0];
        let l = looked(&now, &[0; 16]);
        assert_eq!((l.frames, l.eye_rays), (150, 100));
        assert!((l.rays_per_pixel - 4.0).abs() < 1e-6 && (l.screen_hits - 0.3).abs() < 1e-6);
        assert!((l.hw_hits - 0.2).abs() < 1e-6 && (l.eye_agree - 0.8).abs() < 1e-6);
        // Counters wrap.
        let l = looked(&[5; 16], &[u32::MAX; 16]);
        assert_eq!(l.frames, 6);
    }

    /// Every screen-space pass compiles with the system's compiler (FXC),
    /// and the hardware traces were compiled by DXC at build time into a
    /// signed container with its root signature.
    #[test]
    fn the_shaders_compile() {
        for (part, entry) in ENTRIES {
            compile(part, entry).unwrap_or_else(|e| panic!("{part} {entry}: {e}"));
        }
        if !HW_CODE.is_empty() {
            assert_eq!(&HW_CODE[..4], b"DXBC");
            // Signed: the container's digest is not all zeroes.
            assert!(HW_CODE[4..20].iter().any(|&b| b != 0), "unsigned DXIL");
            let has = |part: &[u8]| HW_CODE.windows(4).any(|w| w == part);
            assert!(has(b"RTS0") && has(b"DXIL"));
        }
    }

    /// The passes build on the host GPU, where there is one.
    #[test]
    fn the_passes_build() {
        if crate::host::host().is_none() {
            return;
        }
        let p = pass().expect("the traced passes");
        assert_eq!(p.hw.is_some(), !HW_CODE.is_empty());
    }
}
