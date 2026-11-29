//! Live host DXR Tier 1.1 BLAS/TLAS scene manager (`title_va -> host AS`).
//!
//! Bridges `XboxBvhBuilder.dll` interception (`rtcores.rs`) and geometry
//! decoding (`dxr_geom.rs`) to real hardware `ID3D12Device5` BLAS/TLAS buffers
//! (`dxr.rs`), tracking:
//! - `title_blas_va -> CachedBlas` (including `CopyRaytracingAccelerationStructure`
//!   compaction/clone destination aliases)
//! - `title_tlas_va -> HostTlas` (with translated 3x4 transforms, 24-bit
//!   `InstanceID`, 8-bit `InstanceMask`, and 8-bit `InstanceFlags`).

use std::collections::HashMap;
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::dxr::{self, AccelerationStructure, DxrContext, TriangleGeometry};
use crate::dxr_geom::{self, DecodedMesh};
use crate::rtcores;

/// A cached host hardware BLAS shared across alias/compacted title addresses.
pub struct CachedBlas {
    pub as_buf: AccelerationStructure,
    pub triangles: u64,
    pub opaque: bool,
    /// Vertex and index counts of each geometry it was built from: an update
    /// of the same shape refits it in place (`VICTORY_RT_REFIT`).
    pub shape: Vec<(u32, u32)>,
    /// A fingerprint of its geometries' index data and opacity: D3D12 allows
    /// an in-place update only of the same triangles (same indices, same
    /// flags); with equal counts but other indices the result is undefined,
    /// and walking such a structure for the nearest hit hung the card.
    pub topology: u64,
    /// The last frame a top level named it or it was built or refit.
    pub used: std::sync::atomic::AtomicU64,
    /// Its triangles' normals in the pool ([`crate::dxr_normals`]), which
    /// its instances name; given back when it is dropped.
    pub normals: Option<crate::dxr_normals::Block>,
}

/// Frames a BLAS the title builds (not a pre-built one it unpacked, which
/// cannot be made again) stays cached after a top level last named it or it
/// was last built (`VICTORY_RT_BLAS_KEEP_FRAMES`, default 600; 0 keeps every
/// one, as before). Kept forever, the cache grew without end while walking:
/// 1,400 structures after 20 s, 3,400 after 80.
/// The most VRAM the pre-built BLASes the title unpacked may hold
/// (`VICTORY_RT_STATIC_MB`, default 512; 0: no cap, as before). Kept for good,
/// they reached 1.34 GB in 14 minutes of driving on a 12 GB card before the
/// device was removed (tester log, 2026-11-28). Over the cap, those no top
/// level named for a while go, least recently named first; they are made
/// again from the title's geometry ([`DxrScene::remake_of`]) when a top level
/// names them again.
fn static_cap_bytes() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_RT_STATIC_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(512)) << 20
}

/// A fingerprint of decoded meshes: whether the title's memory still holds
/// the mesh a pre-built BLAS was made from when it is made again.
pub fn mesh_fingerprint(meshes: &[DecodedMesh]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |v: u32| {
        h ^= u64::from(v);
        h = h.wrapping_mul(0x0100_0000_01b3);
    };
    for m in meshes {
        eat(m.vertices.len() as u32);
        eat(m.indices.len() as u32);
        for v in &m.vertices {
            eat(v[0].to_bits());
            eat(v[1].to_bits());
            eat(v[2].to_bits());
        }
        for &i in &m.indices {
            eat(i);
        }
    }
    h
}

/// The largest coordinate a vertex the hardware is handed may have: past it
/// (or not finite) the vertex comes from memory that holds no mesh.
const SANE: f32 = 1.0e6;

/// `mesh` as the hardware may take it: D3D12 defines a triangle with a NaN in
/// a vertex's x as inactive, and nothing for other NaNs, infinities, indices
/// past the vertices or absurd coordinates; a nearest-hit walk over such a
/// structure hung the card (closest-hit traces, 2026-11-29: a hang with the
/// hits thrown away too). A bad vertex becomes `[NaN, 0, 0]` (its triangles
/// inactive), a triangle naming a vertex past the end names vertex 0 three
/// times (degenerate, never hit). `None` when nothing needed it.
pub fn sanitized(mesh: &DecodedMesh) -> Option<DecodedMesh> {
    let bad = |v: &[f32; 3]| v.iter().any(|c| !c.is_finite() || c.abs() > SANE);
    let n = mesh.vertices.len() as u32;
    let bad_vertex = mesh.vertices.iter().any(bad);
    let bad_index = mesh.indices.iter().any(|&i| i >= n);
    if !bad_vertex && !bad_index {
        return None;
    }
    let vertices = mesh.vertices.iter().map(|v| if bad(v) { [f32::NAN, 0.0, 0.0] } else { *v }).collect();
    let mut indices = mesh.indices.clone();
    for tri in indices.chunks_mut(3) {
        if tri.iter().any(|&i| i >= n) {
            tri.fill(0);
        }
    }
    Some(DecodedMesh { vertices, indices, opaque: mesh.opaque })
}

/// Whether an instance's object-to-world transform is one the hardware may take.
fn transform_sane(t: &[f32; 12]) -> bool {
    t.iter().all(|c| c.is_finite() && c.abs() <= 1.0e7)
}

/// Whether a top level is built over its last build
/// (`VICTORY_RT_TLAS_IN_PLACE`, on unless `=0`).
fn tlas_in_place() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_TLAS_IN_PLACE").is_none_or(|v| v != "0"))
}

fn blas_keep_frames() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_RT_BLAS_KEEP_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(600))
}

/// `VICTORY_RT_REFIT=0`: every update of a BLAS is a full build into a new
/// structure, as before. On by default: updates the title asks for (about 80
/// of the 83 BLAS builds a frame in the open world) of the same shape refit
/// the structure in place.
fn refit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_REFIT").is_none_or(|v| v != "0"))
}

/// Whether this update refits in place: [`refit`], and in a diagnostics
/// build `VICTORY_RT_REFIT` among `VICTORY_AB`'s switches.
fn refit_now() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_RT_REFIT") {
        return on && refit();
    }
    refit()
}

/// `VICTORY_RT_INSTANCE_ORDER` (on by default; `0` as before): a top level's
/// instances whose BLAS the host does not have (about 290 of 6,100 a frame in
/// the open world) and descriptions it could not read stay in the host TLAS
/// as inactive instances (no BLAS, mask 0: D3D12 never reports a hit on
/// them), so that `InstanceIndex` is the title's index. Dropped, as before,
/// every instance after one shifted down. Rays see the same either way.
pub fn instance_order() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_INSTANCE_ORDER").is_none_or(|v| v != "0"))
}

/// `VICTORY_RT_GEOMETRY_ORDER` (on by default; `0` as before): a bottom
/// level's geometries the host cannot make (procedural boxes, failed
/// decodes, unreadable descriptions, none with triangles) stay in the host
/// BLAS as one inactive triangle each ([`DecodedMesh::inactive`]), so that
/// `GeometryIndex` is the title's index. Rays see the same either way.
pub fn geometry_order() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_GEOMETRY_ORDER").is_none_or(|v| v != "0"))
}

/// The shape [`CachedBlas::shape`] records for an inactive stand-in: no real
/// geometry has it, so an update never refits a stand-in into a real
/// geometry or back (D3D12 does not let an update change whether a primitive
/// is active).
const INACTIVE_SHAPE: (u32, u32) = (u32::MAX, u32::MAX);

/// The instance [`DxrScene::build_tlas`] keeps in the place of one it cannot
/// resolve: mask 0, which no ray's inclusion mask selects, over `blas_gpu_va`
/// (a structure of one inactive triangle): never hit.
fn inactive_instance(blas_gpu_va: u64) -> dxr::Instance {
    dxr::Instance {
        transform: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
        instance_id: 0,
        instance_mask: 0,
        hit_group_offset: 0,
        flags: 0,
        blas_gpu_va,
    }
}

/// A built host hardware TLAS and its instance count.
pub struct HostTlas {
    pub as_buf: AccelerationStructure,
    pub instances: u32,
    /// The BLASes its instances point at: kept alive while the TLAS is, so a
    /// BLAS rebuilt (and its old buffer retired) under a TLAS not rebuilt yet
    /// is never read after it is freed.
    pub blases: Vec<Arc<CachedBlas>>,
    /// The frame it was built in (`crate::frame::current`).
    pub frame: u64,
}

/// A TLAS not built again for this many frames is let go.
const TLAS_STALE_FRAMES: u64 = 60;
/// The TLAS bound for the title's traces is the largest of those built in the
/// last this many frames.
const TLAS_RECENT_FRAMES: u64 = 4;
/// The closest-hit lowering's bindings (`victory_shader::emit::SLOT_TLASES`).
pub const TLAS_BINDINGS: usize = victory_shader::emit::SLOT_TLASES.len();
/// A binding of the closest-hit lowering whose top level was not built for
/// this many frames may go to another (a list recorded since may still trace
/// it: well past the frames a list waits).
const TLAS_SLOT_IDLE: u64 = 16;

/// Buffers that must remain alive until the command list building a BLAS/TLAS
/// finishes on the GPU.
pub struct BuildKeepAlive {
    pub buffers: Vec<ID3D12Resource>,
}

/// Manages host hardware BLASes and TLASes keyed by title GPU virtual addresses.
pub struct DxrScene {
    pub dxr: DxrContext,
    blases: HashMap<u64, Arc<CachedBlas>>,
    /// Title addresses of pre-built structures it unpacked: evicted only over
    /// [`static_cap_bytes`], and only those that can be made again.
    statics: std::collections::HashSet<u64>,
    /// How to make a pre-built structure again: the title's geometry
    /// descriptions it was decoded from, and the decoded meshes' fingerprint.
    remake: HashMap<u64, (Vec<rtcores::Geometry>, u64)>,
    /// The frame of the last eviction pass, and what it let go so far.
    evicted: (u64, u64),
    /// Pre-built structures let go over the cap so far, and made again.
    evicted_static: u64,
    pub remade: u64,
    tlases: HashMap<u64, HostTlas>,
    /// The title's top levels (their addresses) the closest-hit lowering's
    /// bindings hold, one each: a top level keeps its binding while the
    /// title builds it, so its header names the same one from build to build.
    tlas_slots: [Option<u64>; TLAS_BINDINGS],
    /// Top levels built while every binding was held by another.
    pub tlas_unbound: u64,
    /// Valid 0-instance fallback TLAS so `SLOT_TLAS` is never bound to GPU VA 0.
    empty_tlas: Option<HostTlas>,
    /// A BLAS of one inactive triangle: the structure the inactive
    /// instances name ([`instance_order`]), a valid one rather than address 0.
    inactive_blas: Option<AccelerationStructure>,
    /// Geometry uploads of the builds recorded into the open list.
    uploads: crate::dxr::UploadArena,
    /// Whether BLAS builds fill the pool of normals and instances name their
    /// blocks ([`crate::dxr_normals::normals_on`]).
    pub hit_normals: bool,
    /// The pool of the BLASes' normals (made at the first build that fills it).
    normals: Option<crate::dxr_normals::NormalsPool>,
}

// SAFETY: D3D12 devices and resources are free-threaded; `DxrScene` is
// synchronized by its owning mutex, and retired BLAS/TLAS buffers are dropped
// once after GPU completion.
unsafe impl Send for CachedBlas {}
unsafe impl Sync for CachedBlas {}
unsafe impl Send for HostTlas {}
unsafe impl Send for DxrScene {}

impl DxrScene {
    /// Creates a scene manager if `device` supports DXR Tier 1.1.
    pub fn new(device: &ID3D12Device) -> Option<Self> {
        Some(Self {
            dxr: DxrContext::new(device)?,
            blases: HashMap::new(),
            statics: std::collections::HashSet::new(),
            remake: HashMap::new(),
            evicted: (0, 0),
            evicted_static: 0,
            remade: 0,
            tlases: HashMap::new(),
            tlas_slots: [None; TLAS_BINDINGS],
            tlas_unbound: 0,
            empty_tlas: None,
            inactive_blas: None,
            uploads: crate::dxr::UploadArena::default(),
            hit_normals: crate::dxr_normals::normals_on(),
            normals: None,
        })
    }

    /// Bytes of the pool of normals and of the blocks in it, and the blocks
    /// it had no room for.
    pub fn normals_bytes(&self) -> (u64, u64, u64) {
        self.normals.as_ref().map_or((0, 0, 0), |p| {
            let (all, used) = p.bytes();
            (all, used, p.refused)
        })
    }

    /// The GPU address of the pool of normals (tests).
    #[cfg(test)]
    fn normals_gpu_va(&self) -> u64 {
        self.normals.as_ref().map_or(0, |p| p.gpu_va())
    }

    /// Ensures a valid 0-instance fallback TLAS has been built on `list` so
    /// shaders binding `SLOT_TLAS` before the first world TLAS never fault on GPU VA 0.
    pub fn ensure_empty_tlas(
        &mut self,
        list: &ID3D12GraphicsCommandList,
    ) -> windows::core::Result<Option<BuildKeepAlive>> {
        if self.empty_tlas.is_some() {
            return Ok(None);
        }
        let (as_buf, scratch, inst_buf) = self.dxr.build_tlas(
            list,
            &[],
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
        )?;
        self.empty_tlas = Some(HostTlas { as_buf, instances: 0, blases: Vec::new(), frame: 0 });
        Ok(Some(BuildKeepAlive { buffers: vec![scratch, inst_buf] }))
    }

    pub fn blas_count(&self) -> usize {
        self.blases.len()
    }

    /// Bytes of the cached BLASes (each counted once) and of the static ones
    /// among them; structures let go so far.
    pub fn blas_bytes(&self) -> (u64, u64, u64) {
        let mut seen = std::collections::HashSet::new();
        let (mut all, mut statics) = (0, 0);
        for (va, b) in &self.blases {
            if seen.insert(Arc::as_ptr(b) as usize) {
                all += b.as_buf.size;
                if self.statics.contains(va) {
                    statics += b.as_buf.size;
                }
            }
        }
        (all, statics, self.evicted.1)
    }

    /// Pre-built structures let go over the cap so far, and made again.
    pub fn static_churn(&self) -> (u64, u64) {
        (self.evicted_static, self.remade)
    }

    /// The structure at `title_blas_va` is a pre-built one the title unpacked.
    pub fn mark_static(&mut self, title_blas_va: u64) {
        self.statics.insert(title_blas_va);
        if let (Some(cached), Some(pool)) = (self.blases.get(&title_blas_va), self.normals.as_mut()) {
            if let Some(block) = cached.normals.as_ref() {
                pool.mark_prebuilt(block);
            }
        }
    }

    /// The pre-built structure at `title_blas_va` was made from `geometries`
    /// (decoded to meshes of fingerprint `fingerprint`): it may be let go over
    /// the cap and made again.
    pub fn remember_static(&mut self, title_blas_va: u64, geometries: Vec<rtcores::Geometry>, fingerprint: u64) {
        self.remake.insert(title_blas_va, (geometries, fingerprint));
    }

    /// How to make again the pre-built structure at `title_blas_va`, if it was
    /// let go (or not made) and can be.
    pub fn remake_of(&self, title_blas_va: u64) -> Option<&(Vec<rtcores::Geometry>, u64)> {
        if self.blases.contains_key(&title_blas_va) {
            return None;
        }
        self.remake.get(&title_blas_va)
    }

    /// The title's memory no longer holds that mesh: not made again.
    pub fn forget_remake(&mut self, title_blas_va: u64) {
        self.remake.remove(&title_blas_va);
    }

    pub fn tlas_count(&self) -> usize {
        self.tlases.len()
    }

    /// Resolves a title BLAS address to its host hardware BLAS GPU VA.
    pub fn blas_gpu_va(&self, title_blas_va: u64) -> Option<u64> {
        self.blases.get(&title_blas_va).map(|b| b.as_buf.gpu_va)
    }

    /// Resolves a title TLAS address to its host hardware TLAS GPU VA.
    pub fn tlas_gpu_va(&self, title_tlas_va: u64) -> Option<u64> {
        self.tlases.get(&title_tlas_va).map(|t| t.as_buf.gpu_va)
    }

    /// The host TLAS of binding `n`: that of the top level holding it, or the
    /// empty one.
    pub fn slot_tlas_gpu_va(&self, n: usize) -> Option<u64> {
        self.tlas_slots
            .get(n)
            .copied()
            .flatten()
            .and_then(|va| self.tlases.get(&va))
            .or(self.empty_tlas.as_ref())
            .map(|t| t.as_buf.gpu_va)
    }

    /// For the log: the top levels alive, the instances of each binding's
    /// (0: free), and the builds that found every binding held.
    pub fn tlas_bindings(&self) -> (usize, [u32; TLAS_BINDINGS], u64) {
        let held = self.tlas_slots.map(|s| s.and_then(|va| self.tlases.get(&va)).map_or(0, |t| t.instances));
        (self.tlases.len(), held, self.tlas_unbound)
    }

    /// The binding of the top level at `title_tlas_va` (0-based), taken now if
    /// it has none: a free one, or one whose top level the title stopped
    /// building (none for [`TLAS_SLOT_IDLE`] frames). `None` if every binding
    /// is held.
    fn tlas_slot(&mut self, title_tlas_va: u64, now: u64) -> Option<usize> {
        if let Some(n) = self.tlas_slots.iter().position(|s| *s == Some(title_tlas_va)) {
            return Some(n);
        }
        let idle = |s: &Option<u64>| match s {
            None => true,
            Some(va) => self.tlases.get(va).is_none_or(|t| t.frame + TLAS_SLOT_IDLE < now),
        };
        let mut n = self.tlas_slots.iter().position(idle);
        // Every binding held: the one of the fewest instances goes to this
        // top level if it has many more (its header names no binding from
        // its next build on).
        if n.is_none() {
            let size = |s: &Option<u64>| s.and_then(|va| self.tlases.get(&va)).map_or(0, |t| t.instances);
            let mine = self.tlases.get(&title_tlas_va).map_or(0, |t| t.instances);
            n = (0..TLAS_BINDINGS)
                .min_by_key(|&k| size(&self.tlas_slots[k]))
                .filter(|&k| mine >= 16 && mine > 4 * size(&self.tlas_slots[k]));
        }
        match n {
            Some(n) => {
                // The top level that held it: its header names no binding
                // from now (until its next build writes it again), or its
                // walks would trace this one with its own instance indices.
                if let Some(old) = self.tlas_slots[n].filter(|&va| va != title_tlas_va) {
                    clear_binding(old);
                }
                self.tlas_slots[n] = Some(title_tlas_va);
            }
            None => self.tlas_unbound += 1,
        }
        n
    }

    /// Returns the GPU VA of the largest live host TLAS (most resolved instances),
    /// falling back to the valid 0-instance empty TLAS so `SLOT_TLAS` is never null.
    pub fn primary_tlas_gpu_va(&self) -> Option<u64> {
        let now = crate::frame::current();
        self.tlases
            .values()
            .filter(|t| t.instances > 0 && t.frame + TLAS_RECENT_FRAMES >= now)
            .max_by_key(|t| t.instances)
            .or(self.empty_tlas.as_ref())
            .map(|t| t.as_buf.gpu_va)
    }

    /// The open list will signal `fence` when it has run, and the fence
    /// stands at `completed`: the upload chunks it reads are sealed with it,
    /// those of lists that have run come back; the oversized uploads it reads
    /// are returned, to keep with it.
    pub fn seal_uploads(&mut self, fence: u64, completed: u64) -> Vec<ID3D12Resource> {
        self.uploads.reclaim(completed);
        self.uploads.seal(fence)
    }

    /// Records a BLAS copy/compact alias (`CopyRaytracingAccelerationStructure`)
    /// so TLAS instances referencing `dest_va` resolve to the host BLAS built at `src_va`.
    /// Returns any previously cached BLAS displaced at `dest_va` so callers can retire it safely.
    pub fn copy_blas(&mut self, dest_va: u64, src_va: u64) -> (bool, Option<Arc<CachedBlas>>) {
        if let Some(blas) = self.blases.get(&src_va).cloned() {
            if self.statics.contains(&src_va) {
                self.statics.insert(dest_va);
            }
            if let Some(r) = self.remake.get(&src_va).cloned() {
                self.remake.insert(dest_va, r);
            }
            let old = self.blases.insert(dest_va, blas);
            (true, old)
        } else {
            (false, None)
        }
    }

    /// Uploads one or more decoded geometries (preserving per-geometry `GeometryIndex`)
    /// and records a hardware BLAS build onto `list`, caching the resulting BLAS
    /// under `title_blas_va`. Returns any displaced old BLAS in `BuildKeepAlive`
    /// (retired safely by caller) along with upload/scratch buffers.
    pub fn build_blas_from_meshes(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        title_blas_va: u64,
        meshes: &[DecodedMesh],
        update: bool,
    ) -> windows::core::Result<(BuildKeepAlive, Option<Arc<CachedBlas>>)> {
        let mut keep = Vec::with_capacity(meshes.len() * 2 + 1);
        let mut geoms = Vec::with_capacity(meshes.len());
        let mut total_tris = 0u64;
        let mut all_opaque = true;
        let keep_order = geometry_order();
        let mut shape: Vec<(u32, u32)> = Vec::with_capacity(meshes.len());
        let mut real = 0usize;
        let stand_in = DecodedMesh::inactive();
        // Each host geometry's triangle normals, in the host's geometry order.
        let mut normals: Vec<Vec<u32>> = Vec::new();

        for mesh in meshes {
            let empty = mesh.vertices.is_empty() || mesh.indices.len() < 3;
            let inactive = empty || mesh.is_inactive();
            if inactive && !keep_order {
                continue;
            }
            let mesh = if empty { &stand_in } else { mesh };
            let clean = sanitized(mesh);
            let mesh = clean.as_ref().unwrap_or(mesh);
            if self.hit_normals {
                normals.push(crate::dxr_normals::geometry_normals(&mesh.vertices, &mesh.indices));
            }
            real += usize::from(!inactive);
            // SAFETY: `mesh.vertices` and `mesh.indices` are plain POD slices.
            let vbytes = unsafe {
                std::slice::from_raw_parts(
                    mesh.vertices.as_ptr().cast::<u8>(),
                    mesh.vertices.len() * size_of::<[f32; 3]>(),
                )
            };
            let ibytes = unsafe {
                std::slice::from_raw_parts(mesh.indices.as_ptr().cast::<u8>(), mesh.indices.len() * size_of::<u32>())
            };
            let vva = self.uploads.put(&self.dxr, vbytes)?;
            let iva = self.uploads.put(&self.dxr, ibytes)?;

            if !inactive {
                total_tris += (mesh.indices.len() / 3) as u64;
                all_opaque &= mesh.opaque;
            }
            shape.push(if inactive { INACTIVE_SHAPE } else { (mesh.vertices.len() as u32, mesh.indices.len() as u32) });
            geoms.push(TriangleGeometry {
                vertex_gpu_va: vva,
                vertex_count: mesh.vertices.len() as u32,
                vertex_stride: 12,
                vertex_format: DXGI_FORMAT_R32G32B32_FLOAT,
                index_gpu_va: iva,
                index_count: mesh.indices.len() as u32,
                index_format: DXGI_FORMAT_R32_UINT,
                transform_gpu_va: 0,
                flags: if mesh.opaque {
                    D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE
                } else {
                    D3D12_RAYTRACING_GEOMETRY_FLAG_NONE
                },
            });
        }

        // Nothing a ray could hit: no structure, as before (its instances
        // stay unresolved, inactive).
        if real == 0 {
            return Ok((BuildKeepAlive { buffers: keep }, None));
        }

        let topology = {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for mesh in meshes.iter().filter(|m| !m.vertices.is_empty() && m.indices.len() >= 3) {
                h ^= u64::from(mesh.opaque);
                h = h.wrapping_mul(0x0100_0000_01b3);
                for &i in &mesh.indices {
                    h ^= u64::from(i);
                    h = h.wrapping_mul(0x0100_0000_01b3);
                }
            }
            h
        };
        let normals = self.hit_normals.then(|| crate::dxr_normals::block_words(&normals));
        if update && refit_now() {
            if let Some(cached) = self.blases.get(&title_blas_va).filter(|b| b.shape == shape && b.topology == topology) {
                cached.used.store(crate::frame::current(), std::sync::atomic::Ordering::Relaxed);
                // The same triangles moved: their normals again, in place
                // (a list in flight may read some of each, as the structure).
                if let (Some(block), Some(words), Some(pool)) = (&cached.normals, &normals, self.normals.as_mut()) {
                    pool.rewrite(block, words);
                }
                let scratch = self.dxr.update_blas(list, &geoms, &cached.as_buf)?;
                keep.push(scratch);
                return Ok((BuildKeepAlive { buffers: keep }, None));
            }
        }
        let flags = if refit() {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE
                | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE
        };
        let (as_buf, scratch) = self.dxr.build_blas(list, &geoms, flags)?;
        keep.push(scratch);
        let normals = normals.and_then(|words| self.normals.get_or_insert_with(Default::default).place(&self.dxr, &words));
        let old = self.blases.insert(
            title_blas_va,
            Arc::new(CachedBlas {
                as_buf,
                triangles: total_tris,
                opaque: all_opaque,
                shape,
                topology,
                used: std::sync::atomic::AtomicU64::new(crate::frame::current()),
                normals,
            }),
        );
        Ok((BuildKeepAlive { buffers: keep }, old))
    }

    /// Uploads `mesh` and records a hardware BLAS build onto `list`, caching
    /// the resulting BLAS under `title_blas_va`.
    pub fn build_blas_from_mesh(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        title_blas_va: u64,
        mesh: &DecodedMesh,
    ) -> windows::core::Result<BuildKeepAlive> {
        let (keep, _old) = self.build_blas_from_meshes(list, title_blas_va, std::slice::from_ref(mesh), false)?;
        Ok(keep)
    }

    /// Extracts exact unquantized triangles from an unpacked console BLAS
    /// (64-byte header + 64-byte triangle leaf nodes) and builds a host hardware BLAS.
    pub fn build_blas_from_console_bvh(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        title_blas_va: u64,
        bvh_bytes: &[u8],
    ) -> windows::core::Result<Option<(BuildKeepAlive, Option<Arc<CachedBlas>>)>> {
        let Some(mesh) = dxr_geom::extract_console_bvh_triangles(bvh_bytes) else {
            return Ok(None);
        };
        self.build_blas_from_meshes(list, title_blas_va, std::slice::from_ref(&mesh), false).map(Some)
    }

    /// Translates `rtcores::Instance` descriptors (resolving each title BLAS VA
    /// via `self.blases`) and records a hardware TLAS build onto `list`, caching
    /// it under `title_tlas_va`. Returns `(resolved_count, keep_alive, displaced_tlas)`.
    pub fn build_tlas(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        title_tlas_va: u64,
        instances: &[rtcores::Instance],
    ) -> windows::core::Result<(u32, BuildKeepAlive, Option<HostTlas>)> {
        let mut host_instances = Vec::with_capacity(instances.len());
        let mut used: Vec<Arc<CachedBlas>> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let now = crate::frame::current();
        let keep_order = instance_order();
        let mut resolved = 0u32;
        let mut extra = Vec::new();
        let stand_in = if keep_order && instances.iter().any(|i| !self.blases.contains_key(&i.structure)) {
            self.inactive_blas_va(list, &mut extra)?
        } else {
            0
        };
        let mut resolved_src: Vec<(u32, rtcores::Instance)> = Vec::with_capacity(instances.len());
        for (orig_idx, inst) in instances.iter().enumerate() {
            let Some(blas) = self.blases.get(&inst.structure) else {
                if keep_order {
                    host_instances.push(inactive_instance(stand_in));
                    // Its node too: node `n` must be the host's instance `n`.
                    resolved_src.push((orig_idx as u32, *inst));
                }
                continue;
            };
            resolved += 1;
            let blas_va = blas.as_buf.gpu_va;
            if seen.insert(Arc::as_ptr(blas) as usize) {
                blas.used.store(now, std::sync::atomic::Ordering::Relaxed);
                used.push(blas.clone());
            }
            resolved_src.push((orig_idx as u32, *inst));
            // A transform the hardware may not take: the identity, never hit
            // (a non-finite one would poison the structure's bounds).
            let sane = transform_sane(&inst.transform);
            let t = if sane { inst.transform } else { [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0] };
            host_instances.push(dxr::Instance {
                transform: [[t[0], t[1], t[2], t[3]], [t[4], t[5], t[6], t[7]], [t[8], t[9], t[10], t[11]]],
                instance_id: inst.id_mask & 0x00ff_ffff,
                instance_mask: if sane { (inst.id_mask >> 24) as u8 } else { 0 },
                // With the normals, the BLAS's block in the pool (inline ray
                // queries do not use the field; the title's own value is in
                // its instance node, which the walk reads).
                hit_group_offset: if self.hit_normals {
                    blas.normals.as_ref().map_or(0, |b| b.start)
                } else {
                    inst.hit_flags & 0x00ff_ffff
                },
                flags: (inst.hit_flags >> 24) as u8,
                blas_gpu_va: blas_va,
            });
        }
        // Populate the console 64B TLAS header + 128B instance nodes at `title_tlas_va`
        // so closest-hit hardware RayQuery shaders (reflections & GI) read real
        // InstanceID, InstanceIndex, HitGroup, WorldToObject, and SYNTH_HIT_BASE_VA.
        // (Only for the closest-hit lowering: otherwise title memory is left
        // alone, as before.) Node `n` is the host's instance `n`, which is the
        // title's instance `n` with `instance_order`.
        // Built over the top level's last build when it has the room
        // (`VICTORY_RT_TLAS_IN_PLACE=0`: a new buffer every build, as before).
        // The lists bind a TLAS by address when they are recorded, and the
        // instance nodes in title memory are written here, now: a list
        // recorded before this build and run after it traced the build
        // before with this one's nodes (another instance's material and
        // transform for a frame, where the instances had changed). Over the
        // same buffer, what a list traces when it runs and the nodes it reads
        // are both the last build's.
        let before = self.tlases.get(&title_tlas_va).filter(|_| tlas_in_place()).map(|t| AccelerationStructure {
            buffer: t.as_buf.buffer.clone(),
            gpu_va: t.as_buf.gpu_va,
            size: t.as_buf.size,
            update_scratch: t.as_buf.update_scratch,
        });
        let (as_buf, scratch, inst_buf) = self.dxr.build_tlas_from(
            list,
            &host_instances,
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            Some(&mut self.uploads),
            before.as_ref(),
            tlas_in_place(),
        )?;
        let frame = crate::frame::current();
        let host_va = as_buf.gpu_va;
        let old = self.tlases.insert(title_tlas_va, HostTlas { as_buf, instances: resolved, blases: used, frame });
        if crate::rtcores::closest_hit() {
            // The binding this top level is traced in: the header names it, and
            // the lowering traces a walk of it there (and from no header
            // without one). It was the largest recent TLAS for every header
            // that said "bound", written at each one's build: a top level
            // walked after another grew larger traced that one with its own
            // instance indices (other instances' nodes), and the others' walks
            // found nothing.
            let _ = host_va;
            let slot = self.tlas_slot(title_tlas_va, frame);
            write_console_tlas_metadata(title_tlas_va, &resolved_src, slot.map_or(0, |n| n as u32 + 1));
        }
        // TLASes the title stopped building: long past any list that read them
        // (the bound one is always among the recent).
        self.tlases.retain(|_, t| t.frame + TLAS_STALE_FRAMES >= frame);
        // BLASes the title builds that nothing named for a while: let go (the
        // top levels that named them hold them until their lists have run).
        let keep = blas_keep_frames();
        if keep > 0 && frame >= self.evicted.0 + 30 {
            self.evicted.0 = frame;
            let statics = &self.statics;
            let mut gone = Vec::new();
            self.blases.retain(|va, b| {
                let stays = statics.contains(va) || b.used.load(std::sync::atomic::Ordering::Relaxed) + keep >= frame;
                if !stays {
                    gone.push(b.clone());
                }
                stays
            });
            // Pre-built ones over the cap: those that can be made again and no
            // top level named for 60 frames, least recently named first.
            let cap = static_cap_bytes();
            if cap > 0 {
                let mut seen = std::collections::HashSet::new();
                let mut held = 0u64;
                let mut idle: Vec<(u64, u64, usize)> = Vec::new();
                for (va, b) in &self.blases {
                    if !self.statics.contains(va) || !seen.insert(Arc::as_ptr(b) as usize) {
                        continue;
                    }
                    held += b.as_buf.size;
                    let used = b.used.load(std::sync::atomic::Ordering::Relaxed);
                    if self.remake.contains_key(va) && used + 60 < frame {
                        idle.push((used, *va, Arc::as_ptr(b) as usize));
                    }
                }
                if held > cap {
                    idle.sort_unstable();
                    let mut going = std::collections::HashSet::new();
                    for (_, va, ptr) in idle {
                        if held <= cap {
                            break;
                        }
                        if let Some(b) = self.blases.get(&va) {
                            held = held.saturating_sub(b.as_buf.size);
                        }
                        going.insert(ptr);
                    }
                    self.blases.retain(|_, b| {
                        let stays = !going.contains(&(Arc::as_ptr(b) as usize));
                        if !stays {
                            gone.push(b.clone());
                        }
                        stays
                    });
                    self.evicted_static += going.len() as u64;
                }
            }
            self.evicted.1 += gone.len() as u64;
            if !gone.is_empty() {
                crate::host::retire(gone);
            }
        }
        extra.push(scratch);
        extra.extend(inst_buf);
        Ok((resolved, BuildKeepAlive { buffers: extra }, old))
    }

    /// The GPU address of the BLAS of one inactive triangle, recorded onto
    /// `list` the first time (its scratch into `keep`).
    fn inactive_blas_va(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        keep: &mut Vec<ID3D12Resource>,
    ) -> windows::core::Result<u64> {
        if let Some(b) = &self.inactive_blas {
            return Ok(b.gpu_va);
        }
        let mesh = DecodedMesh::inactive();
        // SAFETY: plain floats and integers.
        let vbytes = unsafe { std::slice::from_raw_parts(mesh.vertices.as_ptr().cast::<u8>(), 36) };
        let ibytes = unsafe { std::slice::from_raw_parts(mesh.indices.as_ptr().cast::<u8>(), 12) };
        let vertex_gpu_va = self.uploads.put(&self.dxr, vbytes)?;
        let index_gpu_va = self.uploads.put(&self.dxr, ibytes)?;
        let geom = TriangleGeometry {
            vertex_gpu_va,
            vertex_count: 3,
            vertex_stride: 12,
            vertex_format: DXGI_FORMAT_R32G32B32_FLOAT,
            index_gpu_va,
            index_count: 3,
            index_format: DXGI_FORMAT_R32_UINT,
            transform_gpu_va: 0,
            flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        };
        let (as_buf, scratch) =
            self.dxr.build_blas(list, &[geom], D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE)?;
        keep.push(scratch);
        let va = as_buf.gpu_va;
        self.inactive_blas = Some(as_buf);
        Ok(va)
    }
}

/// Inverts a row-major 3×4 affine transform `m = [r00,r01,r02,tx, r10,r11,r12,ty, r20,r21,r22,tz]`,
/// returning `(inv_translation, inv_3x3_row_major)`. Falls back to identity if singular.
fn invert_3x4(m: &[f32; 12]) -> ([f32; 3], [f32; 9]) {
    let (a, b, c, tx) = (m[0], m[1], m[2], m[3]);
    let (d, e, f, ty) = (m[4], m[5], m[6], m[7]);
    let (g, h, i, tz) = (m[8], m[9], m[10], m[11]);

    let c00 = e * i - f * h;
    let c01 = -(d * i - f * g);
    let c02 = d * h - e * g;
    let det = a * c00 + b * c01 + c * c02;
    if !det.is_finite() || det.abs() < 1e-20 {
        return ([0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    }
    let inv = 1.0 / det;
    let r00 = c00 * inv;
    let r01 = -(b * i - c * h) * inv;
    let r02 = (b * f - c * e) * inv;
    let r10 = c01 * inv;
    let r11 = (a * i - c * g) * inv;
    let r12 = -(a * f - c * d) * inv;
    let r20 = c02 * inv;
    let r21 = -(a * h - b * g) * inv;
    let r22 = (a * e - b * d) * inv;

    let itx = -(r00 * tx + r01 * ty + r02 * tz);
    let ity = -(r10 * tx + r11 * ty + r12 * tz);
    let itz = -(r20 * tx + r21 * ty + r22 * tz);
    let out = ([itx, ity, itz], [r00, r01, r02, r10, r11, r12, r20, r21, r22]);
    // (A nearly singular transform can leave a finite determinant and an
    // infinite or NaN inverse: the hit's object ray would carry it.)
    if out.0.iter().chain(out.1.iter()).any(|x| !x.is_finite()) {
        return ([0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    }
    out
}

/// Writes the 64-byte console TLAS header (`root_node_ptr = 0x0d` at +48) and
/// `resolved.len()` 128-byte console instance nodes at `title_tlas_va + 128 + i*128`
/// (matching the exact offsets read by `CS_ScreenProbes_TraceRays` & `CS_RaytraceVBuffer`).
/// Writes 0 over the binding (dword 5) of the TLAS header at `title_tlas_va`,
/// if that memory is still committed and writable.
fn clear_binding(title_tlas_va: u64) {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_READWRITE, VirtualQuery};
    let at = title_tlas_va + 20;
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: asks about an address.
    let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
    let prot = info.Protect & 0xff;
    if got == 0 || info.State != MEM_COMMIT || !(prot == PAGE_READWRITE || prot == PAGE_EXECUTE_READWRITE) || info.Protect & PAGE_GUARD != 0 {
        return;
    }
    // SAFETY: committed, writable, not guarded; 4-byte aligned in a header.
    unsafe { (at as *mut u32).write_volatile(0) };
}

fn write_console_tlas_metadata(title_tlas_va: u64, resolved: &[(u32, rtcores::Instance)], binding: u32) {
    if title_tlas_va < 0x1_0000 || title_tlas_va >= (1u64 << 47) || resolved.is_empty() {
        return;
    }
    // Header, root (zeros), the nodes, then zeros where the walk's
    // parent-pointer restart looks (4 bytes per 8-byte pointer unit, the
    // nodes' pointers reaching `2 * n + 2`): it finds no parent, so it ends.
    let nodes_end = 128usize.saturating_add(resolved.len().saturating_mul(128));
    let parents = 4 * (2 * resolved.len() + 4);
    let needed = nodes_end + parents;
    // The whole range must be committed and writable, and not guarded (it may
    // span several regions).
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_READWRITE, VirtualQuery,
    };
    let end = title_tlas_va.saturating_add(needed as u64);
    let mut at = title_tlas_va;
    while at < end {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: asks about an address.
        let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        let prot = info.Protect & 0xff;
        let writable = prot == PAGE_READWRITE || prot == PAGE_EXECUTE_READWRITE;
        if got == 0 || info.State != MEM_COMMIT || !writable || info.Protect & PAGE_GUARD != 0 || info.RegionSize == 0 {
            return;
        }
        at = info.BaseAddress as u64 + info.RegionSize as u64;
    }

    let synth_base_shifted = (crate::memory::SYNTH_HIT_BASE_VA >> 8) as u32;
    let dst = title_tlas_va as *mut u8;

    // 64-byte TLAS header (only fields read by traversal).
    let mut hdr = [0u32; 16];
    hdr[0] = 6; // version 6 TLAS
    hdr[1] = (2 + resolved.len() * 2) as u32; // size in 64B nodes
    // Ours: the lowering traces only from a header with the mark, of the
    // bound TLAS, and only takes instance indices below the count.
    hdr[2] = victory_shader::emit::RT_HITS_TLAS_MARK;
    hdr[3] = resolved.len() as u32; // element count
    hdr[5] = binding;
    hdr[12] = 0x0000_000d; // offset +48: root box node pointer ((64 >> 3) | 5)
    // +52, +56: where the parent-pointer array lies, as the walk computes it:
    // `base + 4 * ((pointer >> 3) - (d13 >> 6) + (d14 >> 2))`, here the zeros
    // after the nodes.
    hdr[13] = 0;
    hdr[14] = nodes_end as u32;
    // SAFETY: `dst..dst+needed` verified committed and writable above.
    unsafe {
        std::ptr::copy_nonoverlapping(hdr.as_ptr().cast::<u8>(), dst, 64);
    }

    for (i, &(orig_idx, inst)) in resolved.iter().enumerate() {
        let mut node = [0u32; 32]; // 128 bytes
        for k in 0..12 {
            node[k] = inst.transform[k].to_bits();
        }
        node[12] = inst.id_mask; // +48: (mask << 24) | instance_id
        // +52: (flags << 24) | hit-group contribution. The hardware trace took
        // every hit as opaque (no any-hit pass of the title's); the walk must
        // too: force-opaque set, force-non-opaque cleared, or it hands the
        // hit to the program's own any-hit loop (alpha test, commit) as a
        // candidate. And front-counterclockwise (0x02) cleared: the hardware
        // took it already in the face it reports (the walk's sign), so the
        // walk taking it again turned the faces of such instances round.
        // With the title's alpha test (`hit_alpha` 2) the instance's own
        // opacity flags stay: the hardware took them as the title set them.
        let flags = if victory_shader::emit::hit_alpha() == 2 {
            (inst.hit_flags >> 24) & !0x02
        } else {
            ((inst.hit_flags >> 24) & !0x0a) | 0x04
        };
        node[13] = (inst.hit_flags & 0x00ff_ffff) | flags << 24;
        // +116: the node's parent, the TLAS root: where the walk goes back to
        // when it leaves the instance without a hit it took, to go on to the
        // next one. (Left 0, it went to no node and the ray ended: no hit
        // behind glass, a light volume or one nearer than TMin was found.)
        node[29] = 0x0000_000d;
        node[14] = 0x0000_0015; // +56: blas_root_ptr sentinel ((128 >> 3) | 5)
        node[15] = synth_base_shifted; // +60: SYNTH_HIT_BASE_VA >> 8
        let (inv_t, inv_r) = invert_3x4(&inst.transform);
        node[16] = inv_t[0].to_bits(); // +64: WorldToObject translation
        node[17] = inv_t[1].to_bits();
        node[18] = inv_t[2].to_bits();
        for k in 0..9 {
            node[19 + k] = inv_r[k].to_bits(); // +76..111: WorldToObject 3x3
        }
        node[28] = orig_idx & 0xffff; // +112 (0x70): CommittedInstanceIndex
        // SAFETY: `128 + i * 128 + 128 <= needed`, verified committed & writable.
        unsafe {
            std::ptr::copy_nonoverlapping(node.as_ptr().cast::<u8>(), dst.add(128 + i * 128), 128);
        }
    }
    // SAFETY: `nodes_end + parents == needed`, verified committed & writable;
    // the root box at +64 reads as zeros too (no children: the walk takes
    // what the lowering returns, never these bytes).
    unsafe {
        std::ptr::write_bytes(dst.add(nodes_end), 0, parents);
        std::ptr::write_bytes(dst.add(64), 0, 64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End-to-end Phase 2 test on live RTX 5080 RT cores:
    /// 1. Builds a synthetic unpacked console version-6 BLAS (64B header + 64B leaf node with 2 triangles).
    /// 2. Extracts unquantized triangles via `DxrScene::build_blas_from_console_bvh`.
    /// 3. Compacts/aliases the BLAS address via `DxrScene::copy_blas`.
    /// 4. Builds a hardware TLAS from `rtcores::Instance` referencing the compacted title VA.
    /// 5. Traces rays against the TLAS using our `victory-shader` `RayQuery` compute shader on RT cores.
    #[test]
    fn console_bvh_extract_copy_and_hardware_trace_on_rt_cores() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let Some(mut scene) = DxrScene::new(&host.device) else {
            return;
        };

        // Synthetic unpacked console BLAS: 2 triangles forming a 2x2 quad at z = 6.0.
        let mut bvh = vec![0u8; 128];
        bvh[0..4].copy_from_slice(&((0x8002u32 << 16) | 6).to_le_bytes());
        bvh[4..8].copy_from_slice(&2u32.to_le_bytes());
        bvh[12..16].copy_from_slice(&1u32.to_le_bytes());
        bvh[52..56].copy_from_slice(&64u32.to_le_bytes());
        let verts: [[f32; 3]; 5] = [
            [0.0, 0.0, 6.0],
            [2.0, 0.0, 6.0],
            [0.0, 2.0, 6.0],
            [2.0, 2.0, 6.0],
            [0.0, 0.0, 0.0],
        ];
        for (i, v) in verts.iter().enumerate() {
            let o = 64 + i * 12;
            bvh[o..o + 4].copy_from_slice(&v[0].to_bits().to_le_bytes());
            bvh[o + 4..o + 8].copy_from_slice(&v[1].to_bits().to_le_bytes());
            bvh[o + 8..o + 12].copy_from_slice(&v[2].to_bits().to_le_bytes());
        }
        let id_word = 0x09u32 | (0x09u32 << 8);
        bvh[124..128].copy_from_slice(&id_word.to_le_bytes());

        let raw_blas_va = 0x3_0000_1000u64;
        let compacted_blas_va = 0x3_0000_9000u64;
        let tlas_va = 0x3_0001_0000u64;

        let list = host.new_list().expect("list");
        list.close();
        list.reset();

        let (_keep_blas, _old) = scene
            .build_blas_from_console_bvh(&list.list, raw_blas_va, &bvh)
            .expect("console BLAS build")
            .expect("console BLAS parsed");
        assert!(scene.copy_blas(compacted_blas_va, raw_blas_va).0, "compacted alias");

        let instances = [rtcores::Instance {
            transform: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            id_mask: 0x0000_0777 | (0xFF << 24),
            hit_flags: 0,
            structure: compacted_blas_va,
        }];
        let (resolved, _keep_tlas, _old_tlas) = scene.build_tlas(&list.list, tlas_va, &instances).expect("TLAS build");
        assert_eq!(resolved, 1);
        let host_tlas_va = scene.tlas_gpu_va(tlas_va).expect("TLAS registered");

        // Trace 2 rays: one hitting triangle 0 (0.5, 0.5), one hitting triangle 1 (1.5, 1.5).
        let ray_rec = |o: [f32; 3]| -> [u32; 12] {
            [
                o[0].to_bits(),
                o[1].to_bits(),
                o[2].to_bits(),
                0.001f32.to_bits(),
                0.0f32.to_bits(),
                0.0f32.to_bits(),
                1.0f32.to_bits(),
                100.0f32.to_bits(),
                0,
                0xFF,
                0,
                0,
            ]
        };
        let mut rays = [[0u32; 12]; 32];
        rays[0] = ray_rec([0.5, 0.5, 0.0]);
        rays[1] = ray_rec([1.5, 1.5, 0.0]);
        let rbytes = unsafe { std::slice::from_raw_parts(rays.as_ptr().cast::<u8>(), size_of_val(&rays)) };
        let rbuf = scene.dxr.create_upload_buffer(rbytes).expect("ray upload");
        let hit_bytes = 32 * 32u64;
        let hbuf = scene.dxr.create_as_buffer(hit_bytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).expect("hit uav");
        let readback = host.read_back_buffer(hit_bytes).expect("readback");

        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 4,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let heap: ID3D12DescriptorHeap = unsafe { scene.dxr.device5.CreateDescriptorHeap(&heap_desc) }.expect("heap");
        let inc = unsafe { scene.dxr.device5.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        let base_cpu = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        let slot = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base_cpu.ptr + (i * inc) as usize };
        scene.dxr.write_tlas_srv(host_tlas_va, slot(0));

        let rays_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: (size_of_val(&rays) / 4) as u32,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        let hits_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: (hit_bytes / 4) as u32,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        unsafe {
            scene.dxr.device5.CreateShaderResourceView(&rbuf, Some(&rays_srv), slot(1));
            scene.dxr.device5.CreateUnorderedAccessView(&hbuf, None, Some(&hits_uav), slot(2));
        }

        let rs_desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                    ..Default::default()
                },
            },
        };
        let mut blob = None;
        unsafe { D3D12SerializeVersionedRootSignature(&rs_desc, &mut blob, None) }.expect("serialize rs");
        let blob = blob.expect("rs blob");
        let rs_bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        let rs: ID3D12RootSignature = unsafe { scene.dxr.device5.CreateRootSignature(0, rs_bytes) }.expect("rs");
        let cs_bytes = victory_shader::emit::rayquery::probe_trace_cs();
        let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: unsafe { std::mem::transmute_copy(&rs) },
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: cs_bytes.as_ptr().cast(), BytecodeLength: cs_bytes.len() },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = unsafe { scene.dxr.device5.CreateComputePipelineState(&pso_desc) }.expect("pso");

        let to_copy = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(&hbuf) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        };
        unsafe {
            list.list.SetDescriptorHeaps(&[Some(heap)]);
            list.list.SetComputeRootSignature(&rs);
            list.list.SetPipelineState(&pso);
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[to_copy]);
            list.list.CopyBufferRegion(&readback, 0, &hbuf, 0, hit_bytes);
        }
        list.close();
        host.execute(&[&list]);

        let mut ptr = std::ptr::null_mut();
        unsafe { readback.Map(0, None, Some(&mut ptr)) }.expect("map");
        let out = unsafe { std::slice::from_raw_parts(ptr.cast::<[u32; 8]>(), 2) }.to_vec();
        unsafe { readback.Unmap(0, None) };

        assert_eq!(out[0][0], 1, "ray 0 must hit console triangle 0");
        assert!((f32::from_bits(out[0][1]) - 6.0).abs() < 1e-4, "ray 0 t=6.0");
        assert_eq!(out[0][2], 0x777, "ray 0 instance_id");
        assert_eq!(out[0][3], 0, "ray 0 prim 0");

        assert_eq!(out[1][0], 1, "ray 1 must hit console triangle 1");
        assert!((f32::from_bits(out[1][1]) - 6.0).abs() < 1e-4, "ray 1 t=6.0");
        assert_eq!(out[1][2], 0x777, "ray 1 instance_id");
        assert_eq!(out[1][3], 1, "ray 1 prim 1");
    }

    /// Live RTX 5080 RT-core test verifying `SLOT_TLAS` bound directly via
    /// `SetComputeRootShaderResourceView` (zero descriptor heap slot for TLAS).
    #[test]
    fn root_srv_tlas_hardware_trace_on_rt_cores() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let Some(mut scene) = DxrScene::new(&host.device) else {
            return;
        };
        let mesh = DecodedMesh {
            vertices: vec![[-2.0, -2.0, 9.0], [2.0, -2.0, 9.0], [0.0, 2.0, 9.0]],
            indices: vec![0, 1, 2],
            opaque: true,
        };
        let list = host.new_list().expect("list");
        list.close();
        list.reset();

        let blas_va = 0x4_0000_1000u64;
        let tlas_va = 0x4_0000_2000u64;
        let _keep_b = scene.build_blas_from_mesh(&list.list, blas_va, &mesh).expect("blas");
        let inst = [rtcores::Instance {
            transform: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            id_mask: 0x0000_0321 | (0xFF << 24),
            hit_flags: 0,
            structure: blas_va,
        }];
        let (resolved, _keep_t, _) = scene.build_tlas(&list.list, tlas_va, &inst).expect("tlas");
        assert_eq!(resolved, 1);
        let host_tlas_va = scene.primary_tlas_gpu_va().expect("primary tlas");

        let hit_bytes = 16u64;
        let hbuf = scene.dxr.create_as_buffer(hit_bytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).expect("hits");
        let readback: ID3D12Resource = {
            let hp = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: hit_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut r = None;
            unsafe { scene.dxr.device5.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut r) }.expect("rb");
            r.unwrap()
        };

        let heap: ID3D12DescriptorHeap = unsafe {
            scene.dxr.device5.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }.expect("heap");
        let hits_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: 4,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        let cpu0 = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        unsafe { scene.dxr.device5.CreateUnorderedAccessView(&hbuf, None, Some(&hits_uav), cpu0) };

        let param = D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: u32::from(victory_shader::emit::SLOT_TLAS),
                    RegisterSpace: victory_shader::emit::ROOT_CBV_SPACE,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let rs_desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: 1,
                    pParameters: &param,
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                    ..Default::default()
                },
            },
        };
        let mut blob = None;
        unsafe { D3D12SerializeVersionedRootSignature(&rs_desc, &mut blob, None) }.expect("serialize rs");
        let blob = blob.expect("rs blob");
        let rs_bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        let rs: ID3D12RootSignature = unsafe { scene.dxr.device5.CreateRootSignature(0, rs_bytes) }.expect("rs");

        let cs_bytes = victory_shader::emit::rayquery::probe_root_tlas_trace_cs();
        let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: unsafe { std::mem::transmute_copy(&rs) },
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: cs_bytes.as_ptr().cast(), BytecodeLength: cs_bytes.len() },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = unsafe { scene.dxr.device5.CreateComputePipelineState(&pso_desc) }.expect("pso");

        let to_copy = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(&hbuf) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        };
        unsafe {
            list.list.SetDescriptorHeaps(&[Some(heap)]);
            list.list.SetComputeRootSignature(&rs);
            list.list.SetComputeRootShaderResourceView(0, host_tlas_va);
            list.list.SetPipelineState(&pso);
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[to_copy]);
            list.list.CopyBufferRegion(&readback, 0, &hbuf, 0, hit_bytes);
        }
        list.close();
        host.execute(&[&list]);

        let mut ptr = std::ptr::null_mut();
        unsafe { readback.Map(0, None, Some(&mut ptr)) }.expect("map");
        let out = unsafe { *(ptr.cast::<[u32; 4]>()) };
        unsafe { readback.Unmap(0, None) };

        assert_eq!(out[0], 1, "root SRV RTAS trace must hit");
        assert!((f32::from_bits(out[1]) - 9.0).abs() < 1e-4, "expected t=9.0, got {}", f32::from_bits(out[1]));
        assert_eq!(out[2], 0x321, "expected instance_id=0x321");
        assert_eq!(out[3], 0, "expected prim=0");
    }

    /// Stage 1 host id fixes on the card: a top level naming two structures the
    /// host does not have before two it has keeps them as inactive instances,
    /// and a bottom level whose first geometries the host could not make keeps
    /// stand-ins for them, so the hardware's `InstanceIndex` and
    /// `GeometryIndex` are the title's (2 and 3; 2), and nothing hits the
    /// stand-ins.
    #[test]
    fn unresolved_instances_and_dropped_geometries_keep_their_indices() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let Some(mut scene) = DxrScene::new(&host.device) else {
            return;
        };
        assert!(instance_order() && geometry_order(), "the id fixes are on by default");
        let list = host.new_list().expect("list");
        list.close();
        list.reset();

        let blas_va = 0x5_0000_1000u64;
        let tlas_va = 0x5_0000_9000u64;
        let quad = DecodedMesh {
            vertices: vec![[0.0, 0.0, 5.0], [2.0, 0.0, 5.0], [0.0, 2.0, 5.0], [2.0, 2.0, 5.0]],
            indices: vec![0, 1, 2, 1, 3, 2],
            opaque: true,
        };
        // Geometry 0: nothing the host could decode; geometry 1: a failed
        // decode's stand-in; geometry 2: the quad.
        let meshes = [DecodedMesh::default(), DecodedMesh::inactive(), quad];
        let (_keep_b, _) = scene.build_blas_from_meshes(&list.list, blas_va, &meshes, false).expect("blas");
        let unknown = rtcores::Instance {
            transform: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            id_mask: 0x11 | (0xFF << 24),
            hit_flags: 0,
            structure: 0x6_0000_0000,
        };
        let at = |x: f32, id: u32| rtcores::Instance {
            transform: [1.0, 0.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            id_mask: id | (0xFF << 24),
            hit_flags: 0,
            structure: blas_va,
        };
        let instances = [unknown, rtcores::Instance::NONE, at(0.0, 0x222), at(10.0, 0x333)];
        let (resolved, _keep_t, _) = scene.build_tlas(&list.list, tlas_va, &instances).expect("tlas");
        assert_eq!(resolved, 2, "two instances resolve");
        let host_tlas_va = scene.tlas_gpu_va(tlas_va).expect("TLAS registered");

        let ray = |o: [f32; 3]| -> [u32; 12] {
            let (z, one) = (0.0f32.to_bits(), 1.0f32.to_bits());
            [o[0].to_bits(), o[1].to_bits(), o[2].to_bits(), 0.001f32.to_bits(), z, z, one, 100.0f32.to_bits(), 0, 0xFF, 0, 0]
        };
        let mut rays = [[0u32; 12]; 32];
        rays[0] = ray([0.5, 0.5, 0.0]);
        rays[1] = ray([11.5, 1.5, 0.0]);
        rays[2] = ray([5.0, 5.0, 0.0]);
        let out = trace_ids(host, &mut scene, &list, host_tlas_va, &rays, 3, None);

        assert_eq!(out[0][0], 1, "ray 0 hits");
        assert_eq!(out[0][2], 2, "ray 0: the title's instance index");
        assert_eq!(out[0][7], 2, "ray 0: the title's geometry index");
        assert_eq!(out[0][3], 0, "ray 0: primitive 0");
        assert!((f32::from_bits(out[0][1]) - 5.0).abs() < 1e-4, "ray 0 t=5");
        assert_eq!(out[1][0], 1, "ray 1 hits");
        assert_eq!(out[1][2], 3, "ray 1: the title's instance index");
        assert_eq!(out[1][7], 2, "ray 1: the title's geometry index");
        assert_eq!(out[1][3], 1, "ray 1: primitive 1");
        assert_eq!(out[2][0], 0, "ray 2 misses");
    }

    /// The hit normals on the card: with the pool filled at the BLAS builds
    /// and the instances naming their blocks, a traced hit looks up (as the
    /// closest-hit lowering does) the normal of the triangle the hardware
    /// hit, by its geometry and primitive in the host BLAS, stand-ins and
    /// all, under a rotated instance in object space; an instance without a
    /// block and a miss find none. A refit writes the moved triangles'
    /// normals into the same block.
    #[test]
    fn a_traced_hit_reads_its_triangles_normal_from_the_pool() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let Some(mut scene) = DxrScene::new(&host.device) else {
            return;
        };
        scene.hit_normals = true;
        let list = host.new_list().expect("list");
        list.close();
        list.reset();

        let blas_va = 0x7_0000_1000u64;
        let turned_va = 0x7_0000_2000u64;
        let bare_va = 0x7_0000_3000u64;
        let tlas_va = 0x7_0000_9000u64;
        // Geometry 2: a quad at z = 5 whose second triangle is wound the
        // other way; geometry 3: a triangle slanted in x and z.
        let quad = DecodedMesh {
            vertices: vec![[0.0, 0.0, 5.0], [2.0, 0.0, 5.0], [0.0, 2.0, 5.0], [2.0, 2.0, 5.0]],
            indices: vec![0, 1, 2, 3, 1, 2],
            opaque: true,
        };
        let slant = DecodedMesh {
            vertices: vec![[20.0, 0.0, 6.0], [24.0, 0.0, 10.0], [20.0, 4.0, 6.0]],
            indices: vec![0, 1, 2],
            opaque: true,
        };
        let meshes = [DecodedMesh::default(), DecodedMesh::inactive(), quad.clone(), slant];
        let (_keep_b, _) = scene.build_blas_from_meshes(&list.list, blas_va, &meshes, false).expect("blas");
        let (_keep_s, _) = scene.build_blas_from_meshes(&list.list, turned_va, &[quad.clone()], false).expect("blas");
        // One without a block: the switch off for its build.
        scene.hit_normals = false;
        let (_keep_n, _) = scene.build_blas_from_meshes(&list.list, bare_va, &[quad], false).expect("blas");
        scene.hit_normals = true;
        let block = scene.blases[&blas_va].normals.as_ref().map(|b| b.start).expect("a block");
        assert!(scene.blases[&bare_va].normals.is_none());

        let ident = |x: f32| [1.0, 0.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let inst = |transform: [f32; 12], structure: u64| rtcores::Instance {
            transform,
            id_mask: 0x44 | (0xFF << 24),
            hit_flags: 0x00ab_cdef,
            structure,
        };
        // Instance 1: the quad alone, turned 90 degrees about y and moved to
        // x = 100 (object z is world x): its plane is world x = 105.
        let turned = [0.0, 0.0, 1.0, 100.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0];
        let instances = [inst(ident(0.0), blas_va), inst(turned, turned_va), inst(ident(50.0), bare_va)];
        let (resolved, _keep_t, _) = scene.build_tlas(&list.list, tlas_va, &instances).expect("tlas");
        assert_eq!(resolved, 3);
        let host_tlas_va = scene.tlas_gpu_va(tlas_va).expect("TLAS registered");
        let pool = scene.normals_gpu_va();
        assert_ne!(pool, 0, "the pool is made");

        let ray = |o: [f32; 3], d: [f32; 3]| -> [u32; 12] {
            let b = |x: f32| x.to_bits();
            [b(o[0]), b(o[1]), b(o[2]), b(0.001), b(d[0]), b(d[1]), b(d[2]), b(100.0), 0, 0xFF, 0, 0]
        };
        let mut rays = [[0u32; 12]; 32];
        rays[0] = ray([0.5, 0.5, 0.0], [0.0, 0.0, 1.0]);
        rays[1] = ray([1.5, 1.5, 0.0], [0.0, 0.0, 1.0]);
        rays[2] = ray([21.0, 0.5, 0.0], [0.0, 0.0, 1.0]);
        // Into the turned quad from -x: world x = 105, object z = 5.
        rays[3] = ray([90.0, 0.5, -0.5], [1.0, 0.0, 0.0]);
        rays[4] = ray([50.5, 0.5, 0.0], [0.0, 0.0, 1.0]);
        rays[5] = ray([-5.0, -5.0, 0.0], [0.0, 0.0, 1.0]);
        let out = trace_ids(host, &mut scene, &list, host_tlas_va, &rays, 6, Some(pool));
        let normal = |r: usize| victory_shader::emit::unpack_normal(out[r][6]);
        let near = |r: usize, want: [f32; 3]| {
            let n = normal(r).unwrap_or_else(|| panic!("ray {r} found a normal: {:?}", out[r]));
            assert!(n.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3), "ray {r}: {n:?}, not {want:?}");
        };

        assert_eq!(out[0][0], 1, "ray 0 hits");
        assert_eq!((out[0][7], out[0][3]), (2, 0), "geometry 2, primitive 0");
        near(0, [0.0, 0.0, 1.0]);
        assert_eq!((out[1][7], out[1][3]), (2, 1), "geometry 2, primitive 1");
        near(1, [0.0, 0.0, -1.0]);
        assert_eq!((out[2][7], out[2][3]), (3, 0), "geometry 3");
        // (4, 0, 4) x (0, 4, 0) = (-16, 0, 16).
        near(2, [-0.5, 0.0, 0.5]);
        assert_eq!((out[3][0], out[3][2]), (1, 1), "the turned instance");
        assert!((f32::from_bits(out[3][1]) - 15.0).abs() < 1e-3, "at x = 105");
        near(3, [0.0, 0.0, 1.0]);
        assert_eq!((out[4][0], out[4][2]), (1, 2), "the instance without a block hits");
        assert_eq!(normal(4), None, "and finds no normal");
        assert_eq!(out[5][0], 0, "ray 5 misses");
        assert_eq!(normal(5), None);

        // A refit with the quad's far corner raised: geometry 2's second
        // triangle tilts, in the same block.
        let raised = DecodedMesh {
            vertices: vec![[0.0, 0.0, 5.0], [2.0, 0.0, 5.0], [0.0, 2.0, 5.0], [2.0, 2.0, 7.0]],
            indices: vec![0, 1, 2, 3, 1, 2],
            opaque: true,
        };
        let meshes = [DecodedMesh::default(), DecodedMesh::inactive(), raised, meshes[3].clone()];
        let list = host.new_list().expect("list");
        list.close();
        list.reset();
        let (_keep_r, displaced) = scene.build_blas_from_meshes(&list.list, blas_va, &meshes, true).expect("refit");
        assert!(displaced.is_none(), "refit in place");
        let again = scene.blases[&blas_va].normals.as_ref().map(|b| b.start);
        assert_eq!(again, Some(block), "the same block");
        let words = scene.normals.as_ref().unwrap().words(scene.blases[&blas_va].normals.as_ref().unwrap()).to_vec();
        let n = victory_shader::emit::unpack_normal(crate::dxr_normals::block_lookup(&words, 2, 1)).unwrap();
        // (0, -2, -2) x (-2, 0, -2) = (4, 4, -4).
        assert!((n[0] - 1.0 / 3.0).abs() < 1e-3 && (n[1] - 1.0 / 3.0).abs() < 1e-3 && (n[2] + 1.0 / 3.0).abs() < 1e-3, "tilted: {n:?}");
        list.close();
        host.execute(&[&list]);
    }

    /// Runs `probe_trace_ids_cs` over `rays` against `tlas` on `list` and reads
    /// back the first `n` hit records; with `normals` (the pool's address)
    /// `probe_trace_normals_cs`, whose dword 6 is the hit's packed normal.
    fn trace_ids(
        host: &crate::host::Host,
        scene: &mut DxrScene,
        list: &crate::host::HostList,
        tlas: u64,
        rays: &[[u32; 12]; 32],
        n: usize,
        normals: Option<u64>,
    ) -> Vec<[u32; 8]> {
        let rbytes = unsafe { std::slice::from_raw_parts(rays.as_ptr().cast::<u8>(), size_of_val(rays)) };
        let rbuf = scene.dxr.create_upload_buffer(rbytes).expect("ray upload");
        let hit_bytes = 32 * 32u64;
        let hbuf = scene.dxr.create_as_buffer(hit_bytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).expect("hit uav");
        let readback = host.read_back_buffer(hit_bytes).expect("readback");
        let heap: ID3D12DescriptorHeap = unsafe {
            scene.dxr.device5.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 4,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }
        .expect("heap");
        let inc = unsafe { scene.dxr.device5.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        let base_cpu = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        let slot = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base_cpu.ptr + (i * inc) as usize };
        scene.dxr.write_tlas_srv(tlas, slot(0));
        let rays_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: (size_of_val(rays) / 4) as u32,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        let hits_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: (hit_bytes / 4) as u32,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        unsafe {
            scene.dxr.device5.CreateShaderResourceView(&rbuf, Some(&rays_srv), slot(1));
            scene.dxr.device5.CreateUnorderedAccessView(&hbuf, None, Some(&hits_uav), slot(2));
        }
        // With the normals: the pool as the one root SRV.
        let pool_param = D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: u32::from(victory_shader::emit::SLOT_RT_NORMALS),
                    RegisterSpace: victory_shader::emit::ROOT_CBV_SPACE,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let rs_desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: u32::from(normals.is_some()),
                    pParameters: if normals.is_some() { &pool_param } else { std::ptr::null() },
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                    ..Default::default()
                },
            },
        };
        let mut blob = None;
        unsafe { D3D12SerializeVersionedRootSignature(&rs_desc, &mut blob, None) }.expect("serialize rs");
        let blob = blob.expect("rs blob");
        let rs_bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        let rs: ID3D12RootSignature = unsafe { scene.dxr.device5.CreateRootSignature(0, rs_bytes) }.expect("rs");
        let cs_bytes = if normals.is_some() {
            victory_shader::emit::rayquery::probe_trace_normals_cs()
        } else {
            victory_shader::emit::rayquery::probe_trace_ids_cs()
        };
        let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: unsafe { std::mem::transmute_copy(&rs) },
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: cs_bytes.as_ptr().cast(), BytecodeLength: cs_bytes.len() },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = unsafe { scene.dxr.device5.CreateComputePipelineState(&pso_desc) }.expect("pso");
        let to_copy = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(&hbuf) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        };
        unsafe {
            list.list.SetDescriptorHeaps(&[Some(heap)]);
            list.list.SetComputeRootSignature(&rs);
            if let Some(pool) = normals {
                list.list.SetComputeRootShaderResourceView(0, pool);
            }
            list.list.SetPipelineState(&pso);
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[to_copy]);
            list.list.CopyBufferRegion(&readback, 0, &hbuf, 0, hit_bytes);
        }
        list.close();
        host.execute(&[list]);
        let mut ptr = std::ptr::null_mut();
        unsafe { readback.Map(0, None, Some(&mut ptr)) }.expect("map");
        let out = unsafe { std::slice::from_raw_parts(ptr.cast::<[u32; 8]>(), n) }.to_vec();
        unsafe { readback.Unmap(0, None) };
        out
    }
}
