//! Ray tracing on the host's own ray-tracing hardware (`VICTORY_RT_CORES=1`,
//! off by default): what the title asks the console's structure builder
//! for, as the builder's own interface says it. `docs/rt-cores.md` has the
//! findings and the plan.
//!
//! The title does not build its structures with compute programs of its
//! own: it calls the console SDK's builder library (`XboxBvhBuilder.dll`,
//! shipped beside the title), whose interface is the PC's
//! (`D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC` with triangle
//! geometry and instance descriptions), and the library records the 52
//! compute programs we see as "the builder's stages". So every structure
//! the title builds is described to us in the terms host D3D12 builds one
//! from: `victory_hle::modules::bvhbuilder` answers the library's imports,
//! tells this module, and passes the call on to the library.
//!
//! Step 1 (this file so far): the calls are read and counted, and a line
//! every [`EVERY`] seconds says what the title built: bottom levels with
//! their geometry, top levels with their instances, copies, and the
//! pre-built ("dehydrated") structures of the static world it has unpacked.
//! Nothing is built on the host yet.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Whether the builder's calls are followed (`VICTORY_RT_CORES=1`).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_CORES").is_some_and(|v| v == "1"))
}

/// `VICTORY_RT_CORES_HIT=1` (with `VICTORY_RT_CORES=1` and
/// `VICTORY_RT_CORES_TRACE=1`; off by default): the reflection and GI traces
/// take the closest-hit hardware lowering (`victory_shader`'s
/// `RayQueryMode::ClosestHit`): the host writes each top level's header and
/// instance nodes into the title's TLAS memory and maps the synthetic hit
/// window. Off, they keep the emulated walk, as before.
pub fn closest_hit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled() && std::env::var_os("VICTORY_RT_CORES_HIT").is_some_and(|v| v == "1"))
}

/// Seconds between two lines.
const EVERY: u64 = 5;

/// `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Inputs {
    /// 0 top level, 1 bottom level.
    pub kind: u32,
    pub flags: u32,
    pub count: u32,
    /// 0 an array of descriptions, 1 an array of pointers to them.
    pub layout: u32,
    /// The instances' address (top level), or the geometry descriptions.
    pub descs: u64,
}

/// `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Build {
    pub dest: u64,
    pub inputs: Inputs,
    pub source: u64,
    pub scratch: u64,
}

/// `D3D12_RAYTRACING_GEOMETRY_DESC` with triangles.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Geometry {
    /// 0 triangles, 1 boxes of procedural primitives.
    pub kind: u32,
    pub flags: u32,
    pub transform: u64,
    pub index_format: u32,
    pub vertex_format: u32,
    pub index_count: u32,
    pub vertex_count: u32,
    pub index_buffer: u64,
    pub vertex_buffer: u64,
    pub vertex_stride: u64,
}

/// `D3D12_RAYTRACING_INSTANCE_DESC`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Instance {
    pub transform: [f32; 12],
    /// The id in the low 24 bits, the mask above.
    pub id_mask: u32,
    /// The hit group contribution in the low 24 bits, the flags above.
    pub hit_flags: u32,
    pub structure: u64,
}

impl Instance {
    /// An instance with no structure: kept in the place of a description that
    /// could not be read, it is never hit.
    pub const NONE: Self = Self { transform: [0.0; 12], id_mask: 0, hit_flags: 0, structure: 0 };
}

const _: () = assert!(size_of::<Build>() == 48 && size_of::<Geometry>() == 56 && size_of::<Instance>() == 64);

pub const TOP_LEVEL: u32 = 0;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE`.
pub const PERFORM_UPDATE: u32 = 0x20;
/// `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE`.
pub const OPAQUE: u32 = 1;

/// The triangles of one geometry description.
pub fn triangles(g: &Geometry) -> u64 {
    if g.kind != 0 {
        return 0;
    }
    let corners = if g.index_format != 0 && g.index_buffer != 0 { g.index_count } else { g.vertex_count };
    u64::from(corners / 3)
}

/// Whether `build` reads as a build description: the kinds, layouts and
/// flags D3D12 has, and somewhere to build.
pub fn plausible(build: &Build) -> bool {
    build.inputs.kind <= 1
        && build.inputs.layout <= 1
        && build.inputs.flags < 0x100
        && build.inputs.count < 1 << 24
        && build.dest >= 0x1_0000
        && build.dest < 1 << 48
        && build.scratch < 1 << 48
        && build.source < 1 << 48
}

/// The size of one element of the batched build's array (the console SDK's
/// `D3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2`: a
/// build description followed by its post-build information and more),
/// worked out from an array of at least two: the smallest multiple of 8
/// from the build description's size on at which every element reads as a
/// build description. The header that says it is not ours to ship.
pub fn stride(bytes: &[u8], count: usize) -> Option<usize> {
    if count < 2 {
        return None;
    }
    (size_of::<Build>()..=256).step_by(8).find(|&stride| {
        (0..count).all(|n| {
            bytes
                .get(n * stride..n * stride + size_of::<Build>())
                // SAFETY: 48 bytes of plain numbers, read unaligned.
                .is_some_and(|b| plausible(&unsafe { std::ptr::read_unaligned(b.as_ptr().cast::<Build>()) }))
        })
    })
}

#[derive(Default)]
struct Counts {
    calls: u64,
    bottom: u64,
    updates: u64,
    geometries: u64,
    triangles: u64,
    not_opaque: u64,
    boxes: u64,
    top: u64,
    instances: u64,
    instances_most: u32,
    masks: HashMap<u32, u64>,
    instance_flags: HashMap<u32, u64>,
    unknown: u64,
    copies: [u64; 5],
    rehydrated: u64,
    rehydrate_calls: u64,
    /// The geometry the title names for the pre-built structures it unpacks.
    rehydrated_geometries: u64,
    rehydrated_triangles: u64,
    rehydrated_unreadable: u64,
    formats: HashMap<(u32, u32, u64), u64>,
    build_flags: HashMap<u32, u64>,
    // Host hardware DXR Tier 1.1 build telemetry:
    dxr_blas_built: u64,
    dxr_blas_rehydrated: u64,
    dxr_blas_decode_failed: u64,
    /// Geometries kept as inactive stand-ins (`dxr_scene::geometry_order`).
    dxr_geom_inactive: u64,
    dxr_blas_errors: u64,
    dxr_copies_aliased: u64,
    dxr_tlas_built: u64,
    dxr_tlas_resolved: u64,
    dxr_tlas_unresolved: u64,
    dxr_tlas_errors: u64,
}

/// CPU time in the builder, in nanoseconds since the last summary line:
/// [whole calls, waiting for the lock, decoding title geometry, recording
/// host BLAS builds, top levels (all of it), unpacking pre-built structures
/// for them, submitting our list, bottom levels (all of it), opening our
/// list for a bottom level, keeping and retiring after one, every build
/// description (all of it)].
static TIMES: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

/// Frames before a pending unpacked structure that did not unpack is tried
/// again (`VICTORY_RT_RETRY_FRAMES`, default 30; 0 tries at every top level).
#[cfg(windows)]
fn retry_frames() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_RT_RETRY_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(30))
}

/// Frames a replaced top level is kept before its retirement
/// (`VICTORY_RT_OLD_TLAS_FRAMES`, default 10).
#[cfg(windows)]
fn old_tlas_frames() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_RT_OLD_TLAS_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(10))
}

fn add_time(slot: usize, since: Instant) {
    TIMES[slot].fetch_add(since.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Dedicated non-blocking D3D12 command recorder for host DXR BLAS/TLAS builds.
/// Works identically under `VICTORY_THIN=1` (where title command lists do not
/// own a `HostList` during recording) and `VICTORY_THIN=0`, recycling command
/// allocators via a private GPU fence without stalling the CPU.
#[cfg(windows)]
struct DxrRecorder {
    fence: windows::Win32::Graphics::Direct3D12::ID3D12Fence,
    next_fence: u64,
    /// Currently open `(allocator, list)` and whether any commands were recorded.
    active: Option<(
        windows::Win32::Graphics::Direct3D12::ID3D12CommandAllocator,
        windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
        bool,
    )>,
    /// In-flight `(fence_value, allocator, list, buffers it reads)` waiting for
    /// GPU completion: the buffers go when the list is recycled.
    in_flight: std::collections::VecDeque<(
        u64,
        windows::Win32::Graphics::Direct3D12::ID3D12CommandAllocator,
        windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
        Vec<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
    )>,
    /// Upload and scratch buffers of the builds recorded into the open list:
    /// they live until that list's own fence has passed. (Retired against the
    /// host's submissions instead, they could go before this list ran: it is
    /// submitted on a fence of its own, after the retirement.)
    pending: Vec<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
}

#[cfg(windows)]
unsafe impl Send for DxrRecorder {}

#[cfg(windows)]
impl DxrRecorder {
    fn new(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Option<Self> {
        use windows::Win32::Graphics::Direct3D12::*;
        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Self {
            fence,
            next_fence: 1,
            active: None,
            in_flight: std::collections::VecDeque::new(),
            pending: Vec::new(),
        })
    }

    /// The fence value the open list will signal when flushed.
    fn next_value(&self) -> u64 {
        self.next_fence
    }

    /// The fence value the card has reached.
    fn completed(&self) -> u64 {
        // SAFETY: a live fence.
        unsafe { self.fence.GetCompletedValue() }
    }

    /// Keeps `buffers` (a build's upload and scratch) until the open list has run.
    fn keep(&mut self, buffers: Vec<windows::Win32::Graphics::Direct3D12::ID3D12Resource>) {
        self.pending.extend(buffers);
    }

    fn list(
        &mut self,
        device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    ) -> Option<&windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList> {
        use windows::Win32::Graphics::Direct3D12::*;
        if self.active.is_none() {
            let completed = unsafe { self.fence.GetCompletedValue() };
            let pair = if self.in_flight.front().is_some_and(|e| e.0 <= completed) {
                // (Its buffers go here: the list has run.)
                let (_, alloc, list, _buffers) = self.in_flight.pop_front().unwrap();
                unsafe {
                    alloc.Reset().ok()?;
                    list.Reset(&alloc, None).ok()?;
                }
                (alloc, list)
            } else {
                let alloc: ID3D12CommandAllocator =
                    unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.ok()?;
                let list: ID3D12GraphicsCommandList =
                    unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) }.ok()?;
                (alloc, list)
            };
            self.active = Some((pair.0, pair.1, false));
        }
        let (_, list, dirty) = self.active.as_mut()?;
        *dirty = true;
        Some(list)
    }

    fn flush(&mut self, host: &crate::host::Host) {
        let Some((alloc, list, dirty)) = self.active.take() else {
            return;
        };
        if !dirty {
            self.active = Some((alloc, list, false));
            return;
        }
        let buffers = std::mem::take(&mut self.pending);
        if unsafe { list.Close() }.is_ok() {
            let val = self.next_fence;
            self.next_fence += 1;
            if host.submit_dxr_list(&list, &self.fence, val).is_ok() {
                self.in_flight.push_back((val, alloc, list, buffers));
            }
            // (Not submitted: nothing reads the buffers, which go now.)
        }
    }
}

struct State {
    since: Instant,
    frame: u64,
    counts: Counts,
    /// The element size of the batched build's array, once known.
    stride: Option<usize>,
    /// Bottom levels by address: their triangles.
    bottoms: HashMap<u64, u64>,
    /// Top levels the title built, by address.
    tops: HashSet<u64>,
    /// Unpacked static BLAS destination addresses queued for console-leaf extraction.
    #[cfg(windows)]
    pending_rehydrates: HashSet<u64>,
    /// Top levels a newer build replaced, by the frame of that build: kept
    /// [`OLD_TLAS_FRAMES`] frames before they go to the host's retirement.
    /// Lists the title recorded but has not submitted yet bound them; the
    /// retirement counts only submissions, so a trace of such a list read a
    /// freed structure (the card hung in the reflection and GI traces, which
    /// run before the frame's own top-level builds).
    #[cfg(windows)]
    old_tlases: std::collections::VecDeque<(u64, crate::dxr_scene::HostTlas)>,
    /// Pending unpacked structures tried and not unpacked yet (their bytes
    /// may not be there yet): the frame from which to try each again. Every
    /// top level tried them all again before, up to 64 a top level, five top
    /// levels a frame, each reading and walking the whole structure.
    #[cfg(windows)]
    rehydrate_retry: HashMap<u64, u64>,
    /// Live host DXR Tier 1.1 scene manager (lazily initialized once host GPU is up).
    #[cfg(windows)]
    scene: Option<crate::dxr_scene::DxrScene>,
    /// Dedicated non-blocking DXR command list recorder.
    #[cfg(windows)]
    recorder: Option<DxrRecorder>,
    #[cfg(windows)]
    scene_tried: bool,
    said: u32,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| {
        tracing::info!(
            "ray tracing on the host's hardware (VICTORY_RT_CORES=1): the title's calls of the console's structure builder are followed"
        );
        Mutex::new(State {
            since: Instant::now(),
            frame: crate::frame::current(),
            counts: Counts::default(),
            stride: None,
            bottoms: HashMap::new(),
            tops: HashSet::new(),
            #[cfg(windows)]
            pending_rehydrates: HashSet::new(),
            #[cfg(windows)]
            old_tlases: std::collections::VecDeque::new(),
            #[cfg(windows)]
            rehydrate_retry: HashMap::new(),
            #[cfg(windows)]
            scene: None,
            #[cfg(windows)]
            recorder: None,
            #[cfg(windows)]
            scene_tried: false,
            said: 0,
        })
    })
}

/// Returns the live host hardware TLAS GPU virtual address for `title_tlas_va`,
/// if one has been built on the host GPU.
#[cfg(windows)]
pub fn host_tlas_gpu_va(title_tlas_va: u64) -> Option<u64> {
    if !enabled() {
        return None;
    }
    let s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.scene.as_ref()?.tlas_gpu_va(title_tlas_va)
}

/// Returns the GPU virtual address of the primary (largest) live host hardware
/// TLAS (or a valid 0-instance fallback TLAS), for binding to `victory_shader::emit::SLOT_TLAS`.
#[cfg(windows)]
pub fn primary_tlas_gpu_va() -> Option<u64> {
    if !enabled() {
        return None;
    }
    // Read at every draw that binds the slot, on the submitting thread: from
    // the atomic, without the lock the title's threads hold while they decode
    // geometry and build (it was taken per draw).
    let known = PRIMARY_TLAS.load(std::sync::atomic::Ordering::Acquire);
    if known != 0 {
        return Some(known);
    }
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.ensure_scene();
    let va = s.scene.as_ref()?.primary_tlas_gpu_va();
    note_primary(va);
    va
}

/// The TLAS bound for the title's traces ([`primary_tlas_gpu_va`]); 0 none yet.
#[cfg(windows)]
static PRIMARY_TLAS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The TLASes of the closest-hit lowering's bindings
/// (`victory_shader::emit::SLOT_TLASES`); 0 none yet.
#[cfg(windows)]
static SLOT_TLASES: [std::sync::atomic::AtomicU64; crate::dxr_scene::TLAS_BINDINGS] =
    [const { std::sync::atomic::AtomicU64::new(0) }; crate::dxr_scene::TLAS_BINDINGS];

/// Remembers the scene's primary TLAS after a build changed it.
#[cfg(windows)]
fn note_primary(va: Option<u64>) {
    PRIMARY_TLAS.store(va.unwrap_or(0), std::sync::atomic::Ordering::Release);
}

/// Remembers the scene's TLASes of the bindings after a build.
#[cfg(windows)]
fn note_slots(scene: &crate::dxr_scene::DxrScene) {
    for (n, s) in SLOT_TLASES.iter().enumerate() {
        s.store(scene.slot_tlas_gpu_va(n).unwrap_or(0), std::sync::atomic::Ordering::Release);
    }
}

/// The host TLAS of the closest-hit lowering's binding `n` (the empty one
/// when no top level holds it), for `victory_shader::emit::SLOT_TLASES[n]`.
#[cfg(windows)]
pub fn slot_tlas_gpu_va(n: usize) -> Option<u64> {
    if !enabled() {
        return None;
    }
    let known = SLOT_TLASES.get(n)?.load(std::sync::atomic::Ordering::Acquire);
    if known != 0 {
        return Some(known);
    }
    primary_tlas_gpu_va()
}

/// Writes a `RaytracingAccelerationStructure` SRV for the host TLAS matching
/// `title_tlas_va` into `cpu_dest`, returning `true` if the host TLAS exists.
#[cfg(windows)]
pub fn write_host_tlas_srv(
    title_tlas_va: u64,
    cpu_dest: windows::Win32::Graphics::Direct3D12::D3D12_CPU_DESCRIPTOR_HANDLE,
) -> bool {
    if !enabled() {
        return false;
    }
    let s = state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(scene) = s.scene.as_ref() else {
        return false;
    };
    let Some(gpu_va) = scene.tlas_gpu_va(title_tlas_va) else {
        return false;
    };
    scene.dxr.write_tlas_srv(gpu_va, cpu_dest);
    true
}

/// # Safety
/// `at` is readable for `len` bytes or null.
unsafe fn bytes<'a>(at: u64, len: usize) -> Option<&'a [u8]> {
    if at < 0x1_0000 || at >= 1 << 47 {
        return None;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
        // Title memory may be gone or guarded (write watches are fine to
        // read): ask before reading what a description names.
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: asks about an address.
        let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        let end = info.BaseAddress as u64 + info.RegionSize as u64;
        if got == 0 || info.State != MEM_COMMIT || info.Protect & 0x101 != 0 || at + len as u64 > end {
            return None;
        }
    }
    // SAFETY: committed and readable, as asked above.
    Some(unsafe { std::slice::from_raw_parts(at as *const u8, len) })
}

/// A copy of `len` bytes of title memory at `at`, if all of it is readable.
/// The copy that takes the fault (`host::read_into`, as the geometry
/// decoder reads), not [`bytes`]'s `VirtualQuery`: about 1,000 of those a
/// frame in the open world, each taking the address space's lock against
/// the write-watch askings, cost tens of milliseconds a frame on the
/// title's thread (`VICTORY_RT_QUERY_READS=1`: as before).
fn title_copy(at: u64, len: usize) -> Option<Vec<u8>> {
    if at < 0x1_0000 || at >= 1 << 47 {
        return None;
    }
    #[cfg(windows)]
    if !query_reads() {
        let mut out = vec![0u8; len];
        return crate::host::read_into(at as *const u8, &mut out).then_some(out);
    }
    // SAFETY: `bytes` asks before reading.
    unsafe { bytes(at, len) }.map(<[u8]>::to_vec)
}

#[cfg(windows)]
fn query_reads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_QUERY_READS").is_some_and(|v| v == "1"))
}

/// # Safety
/// As [`bytes`].
unsafe fn read<T: Copy>(at: u64) -> Option<T> {
    #[cfg(windows)]
    if !query_reads() {
        if at < 0x1_0000 || at >= 1 << 47 {
            return None;
        }
        let mut out = std::mem::MaybeUninit::<T>::uninit();
        // SAFETY: `out` is `size_of::<T>()` writable bytes.
        let dst = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u8>(), size_of::<T>()) };
        // SAFETY: all bytes written on success; `T` is plain numbers.
        return crate::host::read_into(at as *const u8, dst).then(|| unsafe { out.assume_init() });
    }
    // SAFETY: the caller's; plain numbers read unaligned.
    unsafe { bytes(at, size_of::<T>()).map(|b| std::ptr::read_unaligned(b.as_ptr().cast::<T>())) }
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .chunks(4)
        .map(|c| c.iter().rev().map(|b| format!("{b:02x}")).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

impl State {
    #[cfg(windows)]
    fn ensure_scene(&mut self) {
        if self.scene.is_some() || self.scene_tried {
            return;
        }
        let Some(h) = crate::host::made_host() else {
            return;
        };
        self.scene_tried = true;
        match crate::dxr_scene::DxrScene::new(&h.device) {
            Some(mut scene) => {
                tracing::info!("host DXR Tier 1.1 RT-core scene manager initialized");
                let mut rec = DxrRecorder::new(&h.device);
                if let Some(r) = rec.as_mut() {
                    if let Some(list) = r.list(&h.device) {
                        if let Ok(Some(keep)) = scene.ensure_empty_tlas(list) {
                            r.keep(keep.buffers);
                            r.flush(h);
                        }
                    }
                }
                self.recorder = rec;
                self.scene = Some(scene);
            }
            None => {
                tracing::warn!("host GPU does not support DXR Tier 1.1; RT-core building disabled");
            }
        }
    }

    #[cfg(windows)]
    unsafe fn try_extract_rehydrated(&mut self, title_blas_va: u64) {
        // Not again for a while unless this try unpacks it (`VICTORY_RT_RETRY_FRAMES`, 0 every top level as before).
        let wait = retry_frames();
        if wait > 0 {
            self.rehydrate_retry.insert(title_blas_va, crate::frame::current() + wait);
        }
        let Some(hdr) = title_copy(title_blas_va, 64) else {
            return;
        };
        let version = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) & 0xffff;
        let nodes = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        if version != 6 || nodes == 0 || nodes > 262_144 {
            return;
        }
        let total = (nodes as usize + 1) * 64;
        let Some(raw) = title_copy(title_blas_va, total) else {
            return;
        };
        let Some(h) = crate::host::made_host() else {
            return;
        };
        let (Some(scene), Some(rec)) = (self.scene.as_mut(), self.recorder.as_mut()) else {
            return;
        };
        let Some(list) = rec.list(&h.device) else {
            return;
        };
        match scene.build_blas_from_console_bvh(list, title_blas_va, &raw) {
            Ok(Some((keep, old))) => {
                rec.keep(keep.buffers);
                if let Some(old) = old {
                    crate::host::retire(old);
                }
                self.pending_rehydrates.remove(&title_blas_va);
                scene.mark_static(title_blas_va);
                self.rehydrate_retry.remove(&title_blas_va);
                self.counts.dxr_blas_rehydrated += 1;
            }
            Ok(None) => {}
            Err(_) => {
                self.counts.dxr_blas_errors += 1;
            }
        }
    }

    /// Makes again the pre-built structure at `title_blas_va` from the title's
    /// `geometries`, if they still decode to meshes of `fingerprint`; else it
    /// is not made again.
    #[cfg(windows)]
    unsafe fn remake_static(&mut self, title_blas_va: u64, geometries: &[Geometry], fingerprint: u64) {
        // (A stand-in's geometry does not decode: a stand-in again, as at the
        // first build, `dxr_scene::geometry_order`.)
        let stand_ins = crate::dxr_scene::geometry_order();
        let meshes: Option<Vec<crate::dxr_geom::DecodedMesh>> = geometries
            .iter()
            // SAFETY: `decode_geometry_from_title` validates every read.
            .map(|g| {
                let made = if g.kind == 0 { unsafe { crate::dxr_geom::decode_geometry_from_title(g) } } else { None };
                made.or_else(|| stand_ins.then(crate::dxr_geom::DecodedMesh::inactive))
            })
            .collect();
        let Some(h) = crate::host::made_host() else {
            return;
        };
        let (Some(scene), Some(rec)) = (self.scene.as_mut(), self.recorder.as_mut()) else {
            return;
        };
        let Some(meshes) = meshes.filter(|m| crate::dxr_scene::mesh_fingerprint(m) == fingerprint) else {
            scene.forget_remake(title_blas_va);
            return;
        };
        let Some(list) = rec.list(&h.device) else {
            return;
        };
        if let Ok((keep, old)) = scene.build_blas_from_meshes(list, title_blas_va, &meshes, false) {
            rec.keep(keep.buffers);
            if let Some(old) = old {
                crate::host::retire(old);
            }
            scene.mark_static(title_blas_va);
            scene.remade += 1;
        }
    }

    /// # Safety
    /// `build` is a description the title passed.
    unsafe fn build(&mut self, _list_ptr: usize, build: &Build) {
        #[cfg(windows)]
        self.ensure_scene();

        let c = &mut self.counts;
        *c.build_flags.entry(build.inputs.kind << 8 | build.inputs.flags).or_default() += 1;
        if build.inputs.kind == TOP_LEVEL {
            let top_t0 = Instant::now();
            c.top += 1;
            c.instances += u64::from(build.inputs.count);
            c.instances_most = c.instances_most.max(build.inputs.count);
            self.tops.insert(build.dest);
            #[cfg(feature = "diagnostics")]
            dump::line(format_args!(
                "top {:#x} flags {:#x} instances {} at {:#x} layout {} source {:#x} scratch {:#x}",
                build.dest, build.inputs.flags, build.inputs.count, build.inputs.descs, build.inputs.layout, build.source, build.scratch
            ));
            let count = build.inputs.count.min(1 << 16) as usize;
            #[cfg(windows)]
            let mut instances = Vec::with_capacity(if self.scene.is_some() { count } else { 0 });
            // Batch-read contiguous instance arrays with a single VirtualQuery
            // instead of one syscall per instance (4,900+ VirtualQuery/frame
            // contended on the kernel VAD lock with GetWriteWatch).
            let contig = if build.inputs.layout == 0 && count > 0 {
                title_copy(build.inputs.descs, count * size_of::<Instance>())
            } else {
                None
            };
            let contig = contig.as_deref();
            // Counted here and added to the maps once (two map updates per
            // instance, 33,000 instances a frame, before).
            let (mut masks, mut kinds) = ([0u64; 256], [0u64; 256]);
            for n in 0..count {
                let i = if let Some(buf) = contig {
                    // SAFETY: `buf` is at least `count * 64` bytes.
                    unsafe { std::ptr::read_unaligned(buf.as_ptr().add(n * size_of::<Instance>()).cast::<Instance>()) }
                } else {
                    let at = if build.inputs.layout == 0 {
                        Some(build.inputs.descs + 64 * n as u64)
                    } else {
                        // SAFETY: the title's array of pointers.
                        unsafe { read::<u64>(build.inputs.descs + 8 * n as u64) }
                    };
                    // SAFETY: the title's instance.
                    let Some(inst) = at.and_then(|at| unsafe { read::<Instance>(at) }) else {
                        // Kept as an inactive instance, so the ones after it keep their index.
                        #[cfg(windows)]
                        if self.scene.is_some() && crate::dxr_scene::instance_order() {
                            instances.push(Instance::NONE);
                        }
                        continue;
                    };
                    inst
                };
                #[cfg(feature = "diagnostics")]
                if n < 6 {
                    dump::line(format_args!(
                        "  instance {n} id {:#x} mask {:#x} hit {:#x} flags {:#x} structure {:#x} transform {:?}",
                        i.id_mask & 0xff_ffff, i.id_mask >> 24, i.hit_flags & 0xff_ffff, i.hit_flags >> 24, i.structure, i.transform
                    ));
                }
                masks[(i.id_mask >> 24) as usize] += 1;
                kinds[(i.hit_flags >> 24) as usize] += 1;
                if i.structure != 0 && !self.bottoms.contains_key(&i.structure) {
                    c.unknown += 1;
                }
                #[cfg(windows)]
                if self.scene.is_some() {
                    instances.push(i);
                }
            }
            for (k, (&m, &f)) in masks.iter().zip(&kinds).enumerate() {
                if m > 0 {
                    *c.masks.entry(k as u32).or_default() += m;
                }
                if f > 0 {
                    *c.instance_flags.entry(k as u32).or_default() += f;
                }
            }
            #[cfg(windows)]
            if self.scene.is_some() && self.recorder.is_some() {
                // Lazily extract up to 64 pending static unpacked BLASes referenced by this TLAS.
                let mut extracted = 0usize;
                for inst in &instances {
                    if extracted >= 64 {
                        break;
                    }
                    if inst.structure != 0
                        && self.pending_rehydrates.contains(&inst.structure)
                        && self.rehydrate_retry.get(&inst.structure).is_none_or(|&from| crate::frame::current() >= from)
                        && self.scene.as_ref().is_some_and(|sc| sc.blas_gpu_va(inst.structure).is_none())
                    {
                        // SAFETY: title memory validated by VirtualQuery inside `bytes`.
                        let t0 = Instant::now();
                        unsafe { self.try_extract_rehydrated(inst.structure) };
                        add_time(5, t0);
                        extracted += 1;
                    }
                }
                // Pre-built structures let go over the cap that this top level
                // names again: made again from the title's geometry, if it still
                // holds the same mesh (up to 32 a top level).
                let mut remade = 0usize;
                for inst in &instances {
                    if remade >= 32 || inst.structure == 0 {
                        break;
                    }
                    let Some((geometries, fingerprint)) =
                        self.scene.as_ref().and_then(|sc| sc.remake_of(inst.structure)).cloned()
                    else {
                        continue;
                    };
                    remade += 1;
                    let t0 = Instant::now();
                    unsafe { self.remake_static(inst.structure, &geometries, fingerprint) };
                    add_time(5, t0);
                }
                if let (Some(h), Some(scene), Some(rec)) = (crate::host::made_host(), self.scene.as_mut(), self.recorder.as_mut()) {
                    if let Some(list) = rec.list(&h.device) {
                        match scene.build_tlas(list, build.dest, &instances) {
                            Ok((resolved, keep, old)) => {
                                note_primary(scene.primary_tlas_gpu_va());
                                note_slots(scene);
                                rec.keep(keep.buffers);
                                let now = crate::frame::current();
                                if let Some(old) = old {
                                    self.old_tlases.push_back((now, old));
                                }
                                while self.old_tlases.front().is_some_and(|(at, _)| at + old_tlas_frames() < now) {
                                    let (_, gone) = self.old_tlases.pop_front().expect("an old top level");
                                    crate::host::retire(gone);
                                }
                                self.counts.dxr_tlas_built += 1;
                                self.counts.dxr_tlas_resolved += u64::from(resolved);
                                self.counts.dxr_tlas_unresolved += (instances.len() as u64).saturating_sub(u64::from(resolved));
                            }
                            Err(_) => {
                                self.counts.dxr_tlas_errors += 1;
                            }
                        }
                    }
                }
            }
            add_time(4, top_t0);
            return;
        }
        let bottom_t0 = Instant::now();
        c.bottom += 1;
        if build.inputs.flags & PERFORM_UPDATE != 0 {
            c.updates += 1;
        }
        let mut all = 0;
        #[cfg(windows)]
        let mut decoded_meshes = Vec::new();
        // Of them, those with triangles a ray can hit (not inactive stand-ins).
        #[cfg(windows)]
        let mut decoded_real = 0usize;
        // Whether a geometry the host cannot make keeps its place as an
        // inactive stand-in (`dxr_scene::geometry_order`).
        #[cfg(windows)]
        let stand_ins = self.scene.is_some() && self.recorder.is_some() && crate::dxr_scene::geometry_order();
        #[cfg(windows)]
        let mut inactive = 0u64;
        let gcount = build.inputs.count.min(1 << 12) as usize;
        let gcontig = if build.inputs.layout == 0 && gcount > 0 {
            title_copy(build.inputs.descs, gcount * size_of::<Geometry>())
        } else {
            None
        };
        let gcontig = gcontig.as_deref();
        for n in 0..gcount {
            let g = if let Some(buf) = gcontig {
                // SAFETY: `buf` covers `gcount * 56` bytes.
                unsafe { std::ptr::read_unaligned(buf.as_ptr().add(n * size_of::<Geometry>()).cast::<Geometry>()) }
            } else {
                let at = if build.inputs.layout == 0 {
                    Some(build.inputs.descs + size_of::<Geometry>() as u64 * n as u64)
                } else {
                    // SAFETY: the title's array of pointers.
                    unsafe { read::<u64>(build.inputs.descs + 8 * n as u64) }
                };
                // SAFETY: the title's geometry description.
                let Some(geom) = at.and_then(|at| unsafe { read::<Geometry>(at) }) else {
                    #[cfg(windows)]
                    if stand_ins {
                        decoded_meshes.push(crate::dxr_geom::DecodedMesh::inactive());
                        inactive += 1;
                    }
                    continue;
                };
                geom
            };
            c.geometries += 1;
            if g.kind != 0 {
                c.boxes += 1;
                #[cfg(windows)]
                if stand_ins {
                    decoded_meshes.push(crate::dxr_geom::DecodedMesh::inactive());
                    inactive += 1;
                }
                continue;
            }
            let t = triangles(&g);
            #[cfg(feature = "diagnostics")]
            dump::line(format_args!(
                "  geometry {n} of {:#x} flags {:#x} triangles {t} index format {} count {} at {:#x} vertex format {} count {} at {:#x} stride {} transform {:#x} ; indices {} ; vertices {} ; transform {}",
                build.dest, g.flags, g.index_format, g.index_count, g.index_buffer, g.vertex_format, g.vertex_count, g.vertex_buffer, g.vertex_stride, g.transform,
                // SAFETY: title memory.
                unsafe { dump::raw(g.index_buffer, 24) },
                unsafe { dump::raw(g.vertex_buffer, 48) },
                unsafe { dump::raw(g.transform, 48) },
            ));
            all += t;
            if g.flags & OPAQUE == 0 {
                c.not_opaque += t;
            }
            *c.formats.entry((g.index_format, g.vertex_format, g.vertex_stride)).or_default() += 1;
            #[cfg(windows)]
            if self.scene.is_some() && self.recorder.is_some() && t > 0 {
                // SAFETY: `decode_geometry_from_title` validates every slice via `VirtualQuery`.
                let t0 = Instant::now();
                if let Some(mesh) = unsafe { crate::dxr_geom::decode_geometry_from_title(&g) } {
                    decoded_meshes.push(mesh);
                    decoded_real += 1;
                } else if stand_ins {
                    decoded_meshes.push(crate::dxr_geom::DecodedMesh::inactive());
                    inactive += 1;
                }
                add_time(2, t0);
            } else if stand_ins {
                decoded_meshes.push(crate::dxr_geom::DecodedMesh::inactive());
                inactive += 1;
            }
        }
        c.triangles += all;
        #[cfg(feature = "diagnostics")]
        dump::line(format_args!(
            "bottom {:#x} flags {:#x} geometries {} triangles {all} source {:#x} scratch {:#x}",
            build.dest, build.inputs.flags, build.inputs.count, build.source, build.scratch
        ));
        self.bottoms.insert(build.dest, all);
        #[cfg(windows)]
        if decoded_real > 0 {
            self.counts.dxr_geom_inactive += inactive;
        }
        #[cfg(windows)]
        if let (Some(h), Some(scene), Some(rec)) = (crate::host::made_host(), self.scene.as_mut(), self.recorder.as_mut()) {
            if decoded_real > 0 {
                let open_t0 = Instant::now();
                let opened = rec.list(&h.device);
                add_time(8, open_t0);
                if let Some(list) = opened {
                    let update = build.inputs.flags & PERFORM_UPDATE != 0;
                    let t0 = Instant::now();
                    let made = scene.build_blas_from_meshes(list, build.dest, &decoded_meshes, update);
                    add_time(3, t0);
                    match made {
                        Ok((keep, old)) => {
                            let t0 = Instant::now();
                            rec.keep(keep.buffers);
                            if let Some(old) = old {
                                crate::host::retire(old);
                            }
                            add_time(9, t0);
                            self.counts.dxr_blas_built += 1;
                        }
                        Err(_) => {
                            self.counts.dxr_blas_errors += 1;
                        }
                    }
                }
            } else if all > 0 {
                self.counts.dxr_blas_decode_failed += 1;
            }
        }
        // (The meshes go here, inside the count.)
        #[cfg(windows)]
        drop(decoded_meshes);
        add_time(7, bottom_t0);
    }

    fn line(&mut self) {
        let seconds = self.since.elapsed().as_secs_f64();
        if seconds < EVERY as f64 {
            return;
        }
        let frames = (crate::frame::current() - self.frame).max(1) as f64;
        let c = std::mem::take(&mut self.counts);
        let sorted = |m: &HashMap<u32, u64>| {
            let mut v: Vec<_> = m.iter().map(|(k, n)| (*k, *n)).collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.1));
            v.truncate(6);
            v.iter().map(|(k, n)| format!("{k:#x}: {n}")).collect::<Vec<_>>().join(", ")
        };
        let mut formats: Vec<_> = c.formats.iter().collect();
        formats.sort_by_key(|e| std::cmp::Reverse(*e.1));
        let formats = formats
            .iter()
            .take(4)
            .map(|((index, vertex, stride), n)| format!("index {index} vertex {vertex} stride {stride}: {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        #[cfg(windows)]
        let (dxr_cached_blas, dxr_cached_tlas, dxr_pending) = (
            self.scene.as_ref().map_or(0, |sc| sc.blas_count()),
            self.scene.as_ref().map_or(0, |sc| sc.tlas_count()),
            self.pending_rehydrates.len(),
        );
        #[cfg(not(windows))]
        let (dxr_cached_blas, dxr_cached_tlas, dxr_pending) = (0usize, 0usize, 0usize);
        tracing::info!(
            "the title's structure builder, a frame over {frames:.0} frames: {:.1} calls; bottom levels {:.1} built ({:.1} of them updates) of {:.1} geometries and {:.0} triangles ({:.0} not opaque, {:.1} of boxes); top levels {:.2} of {:.0} instances (the most {}), {:.1} of them of structures not seen built; copies {:.1} clone, {:.1} compact, {:.1} other; pre-built structures unpacked {:.2} in {:.2} calls, the title naming {:.1} geometries of {:.0} triangles for them ({} unreadable). Known so far: {} bottom levels, {} top levels. Host DXR: {:.1} BLAS/f ({:.1} rehydrated/f, {:.1} decode-failed/f, {:.1} geometries kept inactive/f, {} err), {:.1} copies aliased/f, {:.2} TLAS/f ({:.0} resolved / {:.0} unresolved inst/f, {} err); cached {} BLAS, {} TLAS, {} pending unpack. Build flags (kind << 8 | flags): {}. Instance masks: {}. Instance flags: {}. Geometry: {formats}",
            c.calls as f64 / frames,
            c.bottom as f64 / frames,
            c.updates as f64 / frames,
            c.geometries as f64 / frames,
            c.triangles as f64 / frames,
            c.not_opaque as f64 / frames,
            c.boxes as f64 / frames,
            c.top as f64 / frames,
            c.instances as f64 / frames,
            c.instances_most,
            c.unknown as f64 / frames,
            c.copies[0] as f64 / frames,
            c.copies[1] as f64 / frames,
            (c.copies[2] + c.copies[3] + c.copies[4]) as f64 / frames,
            c.rehydrated as f64 / frames,
            c.rehydrate_calls as f64 / frames,
            c.rehydrated_geometries as f64 / frames,
            c.rehydrated_triangles as f64 / frames,
            c.rehydrated_unreadable,
            self.bottoms.len(),
            self.tops.len(),
            c.dxr_blas_built as f64 / frames,
            c.dxr_blas_rehydrated as f64 / frames,
            c.dxr_blas_decode_failed as f64 / frames,
            c.dxr_geom_inactive as f64 / frames,
            c.dxr_blas_errors,
            c.dxr_copies_aliased as f64 / frames,
            c.dxr_tlas_built as f64 / frames,
            c.dxr_tlas_resolved as f64 / frames,
            c.dxr_tlas_unresolved as f64 / frames,
            c.dxr_tlas_errors,
            dxr_cached_blas,
            dxr_cached_tlas,
            dxr_pending,
            sorted(&c.build_flags),
            sorted(&c.masks),
            sorted(&c.instance_flags),
        );
        #[cfg(windows)]
        if let Some(scene) = self.scene.as_ref() {
            let (all, statics, evicted) = scene.blas_bytes();
            let (alive, held, unbound) = scene.tlas_bindings();
            tracing::info!(
                "host TLASes: {alive} alive, the bindings' instances {held:?}, {unbound} builds so far found every binding held"
            );
            let (static_gone, static_remade) = scene.static_churn();
            tracing::info!(
                "host BLASes: {} cached, {} MB ({} MB of pre-built ones), {evicted} let go so far ({static_gone} pre-built over the cap, {static_remade} of those made again)",
                scene.blas_count(),
                all >> 20,
                statics >> 20
            );
            if scene.hit_normals {
                let (pool, used, refused) = scene.normals_bytes();
                tracing::info!(
                    "host BLAS normals: a pool of {} MB, {:.1} MB in blocks, {refused} BLASes found no room",
                    pool >> 20,
                    used as f64 / 1048576.0
                );
            }
        }
        let ms = |slot: usize| TIMES[slot].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / 1e6 / frames;
        tracing::info!(
            "the title's structure builder, CPU a frame: {:.2} ms in calls ({:.2} waiting for the lock), {:.2} ms decoding geometry, {:.2} ms recording host BLAS builds, {:.2} ms in top levels ({:.2} of it unpacking pre-built structures), {:.2} ms submitting; {:.2} ms in bottom levels ({:.2} opening our list, {:.2} keeping and retiring), {:.2} ms in all build descriptions",
            ms(0),
            ms(1),
            ms(2),
            ms(3),
            ms(4),
            ms(5),
            ms(6),
            ms(7),
            ms(8),
            ms(9),
            ms(10),
        );
        self.since = Instant::now();
        self.frame = crate::frame::current();
    }
}

/// The title's batched build: `count` elements at `descs` on the list
/// `list`, before the library records it.
///
/// # Safety
/// `descs` is the array the title passed.
pub unsafe fn built(list: usize, count: u32, descs: u64) {
    // Diagnostic: `VICTORY_RT_HOOK_SLEEP_MS=n` holds the title's thread n ms
    // in every call, as the hook's own cost did before it was cut (the
    // blinking was gone then); under `VICTORY_AB` it alternates.
    static SLEEP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ms = *SLEEP.get_or_init(|| std::env::var("VICTORY_RT_HOOK_SLEEP_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0));
    #[cfg(feature = "diagnostics")]
    let ms = if crate::ab::pick("VICTORY_RT_HOOK_SLEEP_MS") == Some(false) { 0 } else { ms };
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    let t0 = Instant::now();
    // SAFETY: as the caller's.
    unsafe { built_timed(list, count, descs, t0) };
    add_time(0, t0);
}

/// [`built`], `t0` its start.
unsafe fn built_timed(list: usize, count: u32, descs: u64, t0: Instant) {
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    add_time(1, t0);
    s.counts.calls += 1;
    let count = count as usize;
    if s.stride.is_none() && count >= 2 {
        // SAFETY: the title's array; at most what any element size reads.
        let found = (2..=256usize / 8)
            .rev()
            .map(|n| 8 * n * count)
            .find_map(|len| unsafe { bytes(descs, len) })
            .and_then(|b| stride(b, count));
        match found {
            Some(stride) => {
                tracing::info!(stride, count, "the batched build's elements are this many bytes");
                s.stride = Some(stride);
            }
            None if s.said < 8 => {
                s.said += 1;
                tracing::warn!(count, "the batched build's element size is not known from this call");
            }
            None => {}
        }
    }
    if s.said < 4 {
        s.said += 1;
        // SAFETY: the title's array.
        if let Some(b) = unsafe { bytes(descs, 128 * count.min(3)) } {
            tracing::info!(list = format_args!("{list:#x}"), count, "a batched build's first bytes: {}", hex(b));
        }
    }
    let step = s.stride.unwrap_or(size_of::<Build>());
    for n in 0..if s.stride.is_some() { count } else { 1 } {
        // SAFETY: the title's array.
        let Some(build) = (unsafe { read::<Build>(descs + (n * step) as u64) }) else {
            continue;
        };
        if plausible(&build) {
            let t0 = Instant::now();
            // SAFETY: the title's description.
            unsafe { s.build(list, &build) };
            add_time(10, t0);
        }
    }
    #[cfg(windows)]
    {
        let t0 = Instant::now();
        let st = &mut *s;
        if let (Some(h), Some(rec)) = (crate::host::made_host(), st.recorder.as_mut()) {
            if let Some(scene) = st.scene.as_mut() {
                let own = scene.seal_uploads(rec.next_value(), rec.completed());
                rec.keep(own);
            }
            rec.flush(h);
        }
        add_time(6, t0);
    }
    s.line();
}

/// The title's copy of a structure (mode 0 clone, 1 compact, 2 and 3 to and
/// from a serialized form, 4 visualization).
pub fn copied(_list: usize, dest: u64, source: u64, mode: u32) {
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.counts.calls += 1;
    s.counts.copies[(mode as usize).min(4)] += 1;
    #[cfg(feature = "diagnostics")]
    dump::line(format_args!("copy {dest:#x} from {source:#x} mode {mode}"));
    if let Some(&triangles) = s.bottoms.get(&source) {
        s.bottoms.insert(dest, triangles);
    }
    if s.tops.contains(&source) {
        s.tops.insert(dest);
    }
    #[cfg(windows)]
    {
        if s.pending_rehydrates.contains(&source) {
            s.pending_rehydrates.insert(dest);
        }
        if let Some(scene) = s.scene.as_mut() {
            let (aliased, old) = scene.copy_blas(dest, source);
            if aliased {
                s.counts.dxr_copies_aliased += 1;
            }
            if let Some(old) = old {
                crate::host::retire(old);
            }
        }
    }
    s.line();
}

/// The title's unpacking of `count` pre-built structures.
///
/// # Safety
/// `descs` is the array of build descriptions the title passed, `sizes`
/// what it passed beside it (or null).
pub unsafe fn rehydrated(list: usize, count: u32, descs: u64, sizes: u64) {
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.counts.calls += 1;
    s.counts.rehydrate_calls += 1;
    s.counts.rehydrated += u64::from(count);
    if s.said < 8 {
        s.said += 1;
        // SAFETY: the title's arrays.
        let (d, z) = unsafe { (bytes(descs, 48 * (count as usize).min(3)), bytes(sizes, 8 * (count as usize).min(3))) };
        tracing::info!(
            list = format_args!("{list:#x}"),
            count,
            "pre-built structures unpacked, the first descriptions: {} ; beside them: {}",
            d.map(hex).unwrap_or_default(),
            z.map(hex).unwrap_or_default()
        );
    }
    #[cfg(windows)]
    s.ensure_scene();
    for n in 0..u64::from(count) {
        // SAFETY: the title's array.
        if let Some(build) = unsafe { read::<Build>(descs + 48 * n) } {
            #[cfg(feature = "diagnostics")]
            {
                // SAFETY: the title's array beside the descriptions, and the
                // structure in title memory.
                let beside = unsafe { read::<u64>(sizes + 8 * n) };
                let header = unsafe { read::<[u32; 16]>(build.dest) };
                dump::line(format_args!(
                    "unpack {:#x} kind {} flags {:#x} count {} descs {:#x} source {:#x} scratch {:#x} beside {beside:x?} header {header:x?}",
                    build.dest, build.inputs.kind, build.inputs.flags, build.inputs.count, build.inputs.descs, build.source, build.scratch
                ));
                // SAFETY: title memory.
                unsafe { dump::packed(if build.source != 0 { build.source } else { build.dest }) };
            }
            // The geometry it names for the structure.
            let mut all = 0;
            #[cfg(windows)]
            let mut decoded_meshes = Vec::new();
            #[cfg(windows)]
            let mut decoded_real = 0usize;
            #[cfg(windows)]
            let stand_ins = s.scene.is_some() && s.recorder.is_some() && crate::dxr_scene::geometry_order();
            #[cfg(windows)]
            let mut inactive = 0u64;
            // The geometry of each mesh, in step with `decoded_meshes` (a
            // stand-in's: one that does not decode, so a remake stands in too).
            #[cfg(windows)]
            let mut decoded_from: Vec<Geometry> = Vec::new();
            #[cfg(windows)]
            let unmade = Geometry { kind: 1, ..Default::default() };
            for g in 0..u64::from(build.inputs.count.min(1 << 12)) {
                let at = if build.inputs.layout == 0 {
                    Some(build.inputs.descs + size_of::<Geometry>() as u64 * g)
                } else {
                    // SAFETY: the title's array of pointers.
                    unsafe { read::<u64>(build.inputs.descs + 8 * g) }
                };
                // SAFETY: the title's geometry description.
                let Some(geometry) = at.and_then(|at| unsafe { read::<Geometry>(at) }) else {
                    s.counts.rehydrated_unreadable += 1;
                    #[cfg(windows)]
                    if stand_ins {
                        decoded_meshes.push(crate::dxr_geom::DecodedMesh::inactive());
                        decoded_from.push(unmade);
                        inactive += 1;
                    }
                    continue;
                };
                s.counts.rehydrated_geometries += 1;
                let t = triangles(&geometry);
                all += t;
                *s.counts
                    .formats
                    .entry((geometry.index_format, geometry.vertex_format, geometry.vertex_stride))
                    .or_default() += 1;
                #[cfg(windows)]
                if stand_ins && t == 0 {
                    decoded_meshes.push(crate::dxr_geom::DecodedMesh::inactive());
                    decoded_from.push(unmade);
                    inactive += 1;
                }
                #[cfg(windows)]
                if s.scene.is_some() && s.recorder.is_some() && t > 0 {
                    // SAFETY: `decode_geometry_from_title_result` validates every read.
                    match unsafe { crate::dxr_geom::decode_geometry_from_title_result(&geometry) } {
                        Ok(mesh) => {
                            decoded_meshes.push(mesh);
                            decoded_real += 1;
                            decoded_from.push(geometry);
                        }
                        Err(why) => {
                            if stand_ins {
                                decoded_meshes.push(crate::dxr_geom::DecodedMesh::inactive());
                                decoded_from.push(unmade);
                                inactive += 1;
                            }
                            static REHYD_ERR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                            if REHYD_ERR.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
                                tracing::info!(
                                    why,
                                    dest = format_args!("{:#x}", build.dest),
                                    ifmt = geometry.index_format,
                                    vfmt = geometry.vertex_format,
                                    vstride = geometry.vertex_stride,
                                    icount = geometry.index_count,
                                    vcount = geometry.vertex_count,
                                    ibuf = format_args!("{:#x}", geometry.index_buffer),
                                    vbuf = format_args!("{:#x}", geometry.vertex_buffer),
                                    xform = format_args!("{:#x}", geometry.transform),
                                    "rtcores: rehydrate decode failed"
                                );
                            }
                        }
                    }
                }
                #[cfg(feature = "diagnostics")]
                dump::line(format_args!(
                    "  geometry {g} of {:#x} kind {} flags {:#x} triangles {t} index format {} count {} at {:#x} vertex format {} count {} at {:#x} stride {} transform {:#x} ; description {} ; indices {} ; vertices {} ; transform {}",
                    build.dest, geometry.kind, geometry.flags, geometry.index_format, geometry.index_count, geometry.index_buffer, geometry.vertex_format, geometry.vertex_count, geometry.vertex_buffer, geometry.vertex_stride, geometry.transform,
                    // SAFETY: title memory.
                    unsafe { dump::raw(at.unwrap_or(0), 56) },
                    unsafe { dump::raw(geometry.index_buffer, 24) },
                    unsafe { dump::raw(geometry.vertex_buffer, 48) },
                    unsafe { dump::raw(geometry.transform, 48) },
                ));
            }
            s.counts.rehydrated_triangles += all;
            s.bottoms.insert(build.dest, all);
            #[cfg(windows)]
            {
                let mut built_static = false;
                if decoded_real > 0 {
                    s.counts.dxr_geom_inactive += inactive;
                    let st = &mut *s;
                    if let (Some(h), Some(scene), Some(rec)) =
                        (crate::host::made_host(), st.scene.as_mut(), st.recorder.as_mut())
                    {
                        if let Some(list) = rec.list(&h.device) {
                            match scene.build_blas_from_meshes(list, build.dest, &decoded_meshes, false) {
                                Ok((keep, old)) => {
                                    rec.keep(keep.buffers);
                                    if let Some(old) = old {
                                        crate::host::retire(old);
                                    }
                                    st.counts.dxr_blas_rehydrated += 1;
                                    scene.mark_static(build.dest);
                                    let fingerprint = crate::dxr_scene::mesh_fingerprint(&decoded_meshes);
                                    scene.remember_static(build.dest, std::mem::take(&mut decoded_from), fingerprint);
                                    built_static = true;
                                }
                                Err(_) => {
                                    st.counts.dxr_blas_errors += 1;
                                }
                            }
                        }
                    }
                }
                if !built_static {
                    s.pending_rehydrates.insert(build.dest);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        let st = &mut *s;
        if let (Some(h), Some(rec)) = (crate::host::made_host(), st.recorder.as_mut()) {
            if let Some(scene) = st.scene.as_mut() {
                let own = scene.seal_uploads(rec.next_value(), rec.completed());
                rec.keep(own);
            }
            rec.flush(h);
        }
    }
    s.line();
}

/// `VICTORY_RT_CORES_DUMP=<folder>` (diagnostics builds): what the title
/// passed, for looking at the structures' formats beside
/// `VICTORY_MEMORY_DUMP`'s arenas: `calls.txt` with one line a structure
/// (the first [`dump::LINES`]) and `packed-<address>.bin` with the bytes
/// title memory holds of the first [`dump::PACKED`] pre-built structures
/// when the title asks for their unpacking. Local investigation only: the
/// files hold the title's data and stay out of the repository.
#[cfg(feature = "diagnostics")]
mod dump {
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};

    pub(super) const LINES: usize = 20_000;
    pub(super) const PACKED: usize = 24;

    fn folder() -> Option<&'static std::path::PathBuf> {
        static FOLDER: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
        FOLDER.get_or_init(|| std::env::var_os("VICTORY_RT_CORES_DUMP").map(Into::into)).as_ref()
    }

    static WRITTEN: Mutex<(usize, usize)> = Mutex::new((0, 0));

    /// `len` bytes of title memory at `at`, as dwords in hex ("-" if they
    /// cannot be read).
    ///
    /// # Safety
    /// Title memory.
    pub(super) unsafe fn raw(at: u64, len: usize) -> String {
        // SAFETY: the caller's.
        unsafe { super::bytes(at, len) }.map_or_else(|| "-".to_owned(), super::hex)
    }

    pub(super) fn line(text: std::fmt::Arguments) {
        let Some(folder) = folder() else { return };
        let mut w = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        if w.0 >= LINES {
            return;
        }
        w.0 += 1;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(folder.join("calls.txt")) {
            let _ = writeln!(f, "{} {text}", crate::frame::current());
        }
    }

    /// The pre-built structure at `address`, as title memory holds it.
    ///
    /// # Safety
    /// Title memory.
    pub(super) unsafe fn packed(address: u64) {
        let Some(folder) = folder() else { return };
        {
            let mut w = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
            if w.1 >= PACKED {
                return;
            }
            w.1 += 1;
        }
        // SAFETY: the caller's.
        let Some(header) = (unsafe { super::read::<[u32; 2]>(address) }) else { return };
        let len = ((u64::from(header[1]) + 1) * 64).min(8 << 20) as usize;
        // SAFETY: the caller's.
        if let Some(bytes) = unsafe { super::bytes(address, len) } {
            let _ = std::fs::write(folder.join(format!("packed-{address:x}.bin")), bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(build: &Build, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        // SAFETY: 48 bytes of plain numbers into at least 48.
        unsafe { std::ptr::write_unaligned(out.as_mut_ptr().cast::<Build>(), *build) };
        // What follows a description in an element: a count and a pointer.
        out[48..52].copy_from_slice(&1u32.to_le_bytes());
        out[56..64].copy_from_slice(&0x1_2345_6000u64.to_le_bytes());
        out
    }

    #[test]
    fn the_element_size_is_found_from_two_elements() {
        let build = Build {
            dest: 0x2_0000_0000,
            inputs: Inputs { kind: 1, flags: 0x4, count: 3, layout: 0, descs: 0x7ff0_0000 },
            source: 0,
            scratch: 0x3_0000_0000,
        };
        for len in [64usize, 72, 80, 96] {
            let mut bytes = element(&build, len);
            bytes.extend(element(&Build { dest: 0x2_0010_0000, ..build }, len));
            bytes.extend(element(&Build { dest: 0x2_0020_0000, ..build }, len));
            assert_eq!(stride(&bytes, 3), Some(len), "elements of {len} bytes");
        }
        assert_eq!(stride(&element(&build, 64), 1), None);
    }

    #[test]
    fn triangles_are_counted_from_indices_when_there_are_any() {
        let mut g = Geometry { vertex_count: 300, ..Default::default() };
        assert_eq!(triangles(&g), 100);
        g.index_format = 57;
        g.index_buffer = 0x1000;
        g.index_count = 30;
        assert_eq!(triangles(&g), 10);
        g.kind = 1;
        assert_eq!(triangles(&g), 0);
    }
}
