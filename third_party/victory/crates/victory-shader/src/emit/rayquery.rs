//! DXIL 1.5+ inline ray-tracing (`RayQuery` / `TraceRayInline`, DXR Tier 1.1)
//! emission helpers for `victory-shader`.
//!
//! Emits standard SM 6.6 DXIL `dx.op.*` intrinsics for hardware RT-core
//! traversal against a D3D12 `RaytracingAccelerationStructure` bound through
//! `ResourceDescriptorHeap[]` (resource kind 16) with
//! `SHF_RAYTRACING_TIER_1_1` (`flags::RAYTRACING_TIER_1_1`, SFI0 `0x10_0000`).

use super::bitcode::{Attr, Bin, Cast, Term, V};
use super::shader::{Shader, flags};

/// DXIL `ResourceKind::RTAccelerationStructure`.
pub const RESOURCE_KIND_RTAS: u32 = 16;

/// DXIL `RayQuery` opcodes (DXIL 1.5 / SM 6.5+).
pub mod op {
    pub const ALLOCATE_RAY_QUERY: u32 = 178;
    pub const TRACE_RAY_INLINE: u32 = 179;
    pub const PROCEED: u32 = 180;
    pub const ABORT: u32 = 181;
    pub const COMMIT_NON_OPAQUE_TRIANGLE_HIT: u32 = 182;
    pub const COMMITTED_STATUS: u32 = 184;
    pub const CANDIDATE_TYPE: u32 = 185;
    pub const COMMITTED_TRIANGLE_FRONT_FACE: u32 = 192;
    pub const COMMITTED_TRIANGLE_BARYCENTRICS: u32 = 194;
    pub const COMMITTED_RAY_T: u32 = 200;
    pub const COMMITTED_INSTANCE_INDEX: u32 = 207;
    pub const COMMITTED_INSTANCE_ID: u32 = 208;
    pub const COMMITTED_GEOMETRY_INDEX: u32 = 209;
    pub const COMMITTED_PRIMITIVE_INDEX: u32 = 210;
    pub const COMMITTED_INSTANCE_CONTRIBUTION_TO_HIT_GROUP_INDEX: u32 = 215;
}

/// D3D12 `RAY_FLAG` constants used by `TraceRayInline`.
pub mod ray_flags {
    pub const NONE: u32 = 0x00;
    pub const FORCE_OPAQUE: u32 = 0x01;
    pub const FORCE_NON_OPAQUE: u32 = 0x02;
    pub const ACCEPT_FIRST_HIT_AND_END_SEARCH: u32 = 0x04;
    pub const SKIP_CLOSEST_HIT_SHADER: u32 = 0x08;
    pub const CULL_BACK_FACING_TRIANGLES: u32 = 0x10;
    pub const CULL_FRONT_FACING_TRIANGLES: u32 = 0x20;
    pub const CULL_OPAQUE: u32 = 0x40;
    pub const CULL_NON_OPAQUE: u32 = 0x80;
    pub const SKIP_TRIANGLES: u32 = 0x100;
    pub const SKIP_PROCEDURAL_PRIMITIVES: u32 = 0x200;
}

/// A ray described by DXIL SSA values for [`Shader::ray_query_trace_ray_inline`].
#[derive(Clone, Copy)]
pub(crate) struct RayDesc {
    pub origin: [V; 3],
    pub t_min: V,
    pub direction: [V; 3],
    pub t_max: V,
}

impl Shader {
    /// Creates a `RaytracingAccelerationStructure` handle from
    /// `ResourceDescriptorHeap[index]` annotated with `ResourceKind = 16`.
    pub fn rtas_heap_handle(&mut self, block: usize, index: V, nonuniform: bool) -> V {
        self.heap_handle(block, index, false, nonuniform, (RESOURCE_KIND_RTAS, 0))
    }

    /// Allocates a `RayQuery` handle (`dx.op.allocateRayQuery`, opcode 178)
    /// and sets `SHF_RAYTRACING_TIER_1_1` on the shader.
    pub fn allocate_ray_query(&mut self, block: usize, const_ray_flags: u32) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let rf = self.m.i32(const_ray_flags);
        let i32t = self.t.i32;
        self.op(block, "allocateRayQuery", Attr::NoUnwind, i32t, op::ALLOCATE_RAY_QUERY, &[rf])
    }

    /// Begins an inline ray trace (`dx.op.rayQuery_TraceRayInline`, opcode 179).
    pub fn ray_query_trace_ray_inline(
        &mut self,
        block: usize,
        query: V,
        tlas: V,
        dynamic_ray_flags: V,
        instance_mask: V,
        ray: RayDesc,
    ) {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let void = self.t.void;
        self.op(
            block,
            "rayQuery_TraceRayInline",
            Attr::NoUnwind,
            void,
            op::TRACE_RAY_INLINE,
            &[
                query,
                tlas,
                dynamic_ray_flags,
                instance_mask,
                ray.origin[0],
                ray.origin[1],
                ray.origin[2],
                ray.t_min,
                ray.direction[0],
                ray.direction[1],
                ray.direction[2],
                ray.t_max,
            ],
        );
    }

    /// Advances traversal (`dx.op.rayQuery_Proceed.i1`, opcode 180). Returns `i1`
    /// (`true` if a candidate requires shader action, `false` when finished).
    pub fn ray_query_proceed(&mut self, block: usize, query: V) -> V {
        let i1 = self.t.i1;
        self.op(block, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, op::PROCEED, &[query])
    }

    /// Commits a non-opaque triangle candidate hit (opcode 182).
    #[allow(dead_code)]
    pub fn ray_query_commit_non_opaque(&mut self, block: usize, query: V) {
        let void = self.t.void;
        self.op(block, "rayQuery_CommitNonOpaqueTriangleHit", Attr::NoUnwind, void, op::COMMIT_NON_OPAQUE_TRIANGLE_HIT, &[query]);
    }

    /// Reads an `i32` state scalar from a `RayQuery` (`CommittedStatus`,
    /// `CommittedInstanceIndex`, `CommittedInstanceID`, `CommittedGeometryIndex`,
    /// `CommittedPrimitiveIndex`).
    pub fn ray_query_state_i32(&mut self, block: usize, opcode: u32, query: V) -> V {
        let i32t = self.t.i32;
        self.op(block, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, opcode, &[query])
    }

    /// Reads an `f32` state scalar from a `RayQuery` (`CommittedRayT`).
    pub fn ray_query_state_f32(&mut self, block: usize, opcode: u32, query: V) -> V {
        let f32t = self.t.f32;
        self.op(block, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, opcode, &[query])
    }

    /// Reads an `i1` state scalar from a `RayQuery` (`CommittedTriangleFrontFace`).
    pub fn ray_query_state_i1(&mut self, block: usize, opcode: u32, query: V) -> V {
        let i1 = self.t.i1;
        self.op(block, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1, opcode, &[query])
    }

    /// Reads an `f32` component (`element` 0 or 1) of a `RayQuery` vector
    /// state (`CommittedTriangleBarycentrics`, opcode 198).
    pub fn ray_query_barycentric(&mut self, block: usize, query: V, element: u8) -> V {
        let f32t = self.t.f32;
        let elem = self.m.i8(element);
        self.op(
            block,
            "rayQuery_StateVector.f32",
            Attr::ReadOnly,
            f32t,
            op::COMMITTED_TRIANGLE_BARYCENTRICS,
            &[query, elem],
        )
    }

    /// The packed normal of a committed hit from the host's pool of BLAS
    /// normals (root SRV [`super::SLOT_RT_NORMALS`]; its layout there):
    /// `block` the hit's `InstanceContributionToHitGroupIndex`, `geometry` and
    /// `primitive` its indices. Begun in `from`; returns the block it ends in
    /// and the packed normal, 0 when the instance has no block or the
    /// indices lie past it (nothing read then).
    pub fn hit_normal_lookup(&mut self, from: usize, block: V, geometry: V, primitive: V) -> (usize, V) {
        let (end, packed, _) = self.hit_normal_lookup_flagged(from, block, geometry, primitive);
        (end, packed)
    }

    /// [`Self::hit_normal_lookup`], and whether the block is of a pre-built
    /// structure the title unpacked (bit 31 of its count; 0 with no block).
    pub fn hit_normal_lookup_flagged(&mut self, from: usize, block: V, geometry: V, primitive: V) -> (usize, V, V) {
        use super::bitcode::Ty;
        let pool = self.root_srv_handle(super::SLOT_RT_NORMALS);
        let i32t: Ty = self.t.i32;
        let ret = self.m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let undef = self.m.undef(i32t);
        let align4 = self.m.i32(4);
        let (mask_x, mask_xy) = (self.m.i8(0x1), self.m.i8(0x3));
        let (k0, k2, k4) = (self.m.i32(0), self.m.i32(2), self.m.i32(4));
        let unit_shift = self.m.i32(super::RT_NORMALS_UNIT.trailing_zeros());
        let (count_blk, starts_blk, read_blk, end) =
            (self.m.new_block(), self.m.new_block(), self.m.new_block(), self.m.new_block());
        let has = self.m.cmp(from, super::bitcode::pred::NE, block, k0);
        self.m.terminate(from, Term::CondBr(has, count_blk, end));
        // The geometry count.
        let base = self.m.bin(count_blk, Bin::Shl, block, unit_shift);
        let got = self.op(count_blk, "rawBufferLoad.i32", Attr::ReadOnly, ret, 139, &[pool, base, undef, mask_x, align4]);
        let count_word = self.m.extract(count_blk, got, 0);
        let (low31, k31) = (self.m.i32(0x7fff_ffff), self.m.i32(31));
        let count = self.m.bin(count_blk, Bin::And, count_word, low31);
        let prebuilt = self.m.bin(count_blk, Bin::LShr, count_word, k31);
        let known = self.m.cmp(count_blk, super::bitcode::pred::IULT, geometry, count);
        self.m.terminate(count_blk, Term::CondBr(known, starts_blk, end));
        // The geometry's start and the next one's.
        let g4 = self.m.bin(starts_blk, Bin::Shl, geometry, k2);
        let at = self.m.bin(starts_blk, Bin::Add, base, g4);
        let at = self.m.bin(starts_blk, Bin::Add, at, k4);
        let got = self.op(starts_blk, "rawBufferLoad.i32", Attr::ReadOnly, ret, 139, &[pool, at, undef, mask_xy, align4]);
        let start = self.m.extract(starts_blk, got, 0);
        let next = self.m.extract(starts_blk, got, 1);
        let span = self.m.bin(starts_blk, Bin::Sub, next, start);
        let inside = self.m.cmp(starts_blk, super::bitcode::pred::IULT, primitive, span);
        self.m.terminate(starts_blk, Term::CondBr(inside, read_blk, end));
        // The triangle's.
        let word = self.m.bin(read_blk, Bin::Add, start, primitive);
        let word = self.m.bin(read_blk, Bin::Shl, word, k2);
        let at = self.m.bin(read_blk, Bin::Add, base, word);
        let got = self.op(read_blk, "rawBufferLoad.i32", Attr::ReadOnly, ret, 139, &[pool, at, undef, mask_x, align4]);
        let packed = self.m.extract(read_blk, got, 0);
        self.m.terminate(read_blk, Term::Br(end));
        let out = self.m.phi(end, i32t);
        self.m.set_phi(out, vec![(k0, from), (k0, count_blk), (k0, starts_blk), (packed, read_blk)]);
        let flag = self.m.phi(end, i32t);
        self.m.set_phi(flag, vec![(k0, from), (prebuilt, count_blk), (prebuilt, starts_blk), (prebuilt, read_blk)]);
        (end, out, flag)
    }
}

/// Emits a standalone SM 6.6 hardware `RayQuery` compute shader (`cs_6_6`,
/// `[32, 1, 1]`) for end-to-end DXR Tier 1.1 verification on host RT cores.
///
/// Resource layout in `ResourceDescriptorHeap[]`:
/// - slot 0: `RaytracingAccelerationStructure` (TLAS SRV)
/// - slot 1: raw SRV (`ByteAddressBuffer`) of 48-byte ray records per thread:
///   `[ox, oy, oz, tmin, dx, dy, dz, tmax, ray_flags_u32, instance_mask_u32, 0, 0]`
/// - slot 2: raw UAV (`RWByteAddressBuffer`) of 32-byte hit records per thread:
///   `[status_u32, t_f32, instance_id_u32, primitive_idx_u32, bary_u_f32, bary_v_f32, front_face_u32, geometry_idx_u32]`
pub fn probe_trace_cs() -> Vec<u8> {
    probe_cs(false, false)
}

/// [`probe_trace_cs`] with the instance's index in the TLAS
/// (`CommittedInstanceIndex`) in the place of its `InstanceID`:
/// `[status, t, instance_index, primitive_idx, bary_u, bary_v, front_face, geometry_idx]`.
pub fn probe_trace_ids_cs() -> Vec<u8> {
    probe_cs(true, false)
}

/// [`probe_trace_ids_cs`] that also looks the hit's normal up as the
/// closest-hit lowering does ([`Shader::hit_normal_lookup`], the pool at root
/// SRV [`super::SLOT_RT_NORMALS`], the only root parameter):
/// `[status, t, instance_index, primitive_idx, bary_u, bary_v, packed_normal, geometry_idx]`.
pub fn probe_trace_normals_cs() -> Vec<u8> {
    probe_cs(true, true)
}

fn probe_cs(instance_index: bool, normals: bool) -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([32, 1, 1]);

    let entry = s.entry;
    let loop_hdr = s.m.new_block();
    let done = s.m.new_block();

    // Thread ID along X (`dx.op.threadId.i32`, opcode 93, component 0).
    let c0 = s.m.i32(0);
    let i32t = s.t.i32;
    let tid = s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[c0]);

    // Handles from ResourceDescriptorHeap: 0 = TLAS, 1 = rays SRV, 2 = hits UAV.
    let c1 = s.m.i32(1);
    let c2 = s.m.i32(2);
    let tlas = s.rtas_heap_handle(entry, c0, false);
    let rays = s.heap_handle(entry, c1, false, false, (11, 0));
    let hits = s.heap_handle(entry, c2, false, false, (11 | 0x1000, 0));

    // Byte offsets: ray record = 48 bytes, hit record = 32 bytes.
    let c48 = s.m.i32(48);
    let c16 = s.m.i32(16);
    let c32 = s.m.i32(32);
    let ray_off0 = s.m.bin(entry, Bin::Mul, tid, c48);
    let ray_off1 = s.m.bin(entry, Bin::Add, ray_off0, c16);
    let ray_off2 = s.m.bin(entry, Bin::Add, ray_off0, c32);

    let res_ret_f32 = s.t.res_ret;
    let res_ret_i32 = s.m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
    let undef_i32 = s.m.undef(i32t);
    let mask_xyzw = s.m.i8(0x0f);
    let align4 = s.m.i32(4);

    let r0 = s.op(entry, "rawBufferLoad.f32", Attr::ReadOnly, res_ret_f32, 139, &[rays, ray_off0, undef_i32, mask_xyzw, align4]);
    let r1 = s.op(entry, "rawBufferLoad.f32", Attr::ReadOnly, res_ret_f32, 139, &[rays, ray_off1, undef_i32, mask_xyzw, align4]);
    let r2 = s.op(entry, "rawBufferLoad.i32", Attr::ReadOnly, res_ret_i32, 139, &[rays, ray_off2, undef_i32, mask_xyzw, align4]);

    let ox = s.m.extract(entry, r0, 0);
    let oy = s.m.extract(entry, r0, 1);
    let oz = s.m.extract(entry, r0, 2);
    let t_min = s.m.extract(entry, r0, 3);
    let dx = s.m.extract(entry, r1, 0);
    let dy = s.m.extract(entry, r1, 1);
    let dz = s.m.extract(entry, r1, 2);
    let t_max = s.m.extract(entry, r1, 3);
    let dyn_flags = s.m.extract(entry, r2, 0);
    let inst_mask = s.m.extract(entry, r2, 1);

    let q = s.allocate_ray_query(entry, ray_flags::FORCE_OPAQUE | ray_flags::SKIP_PROCEDURAL_PRIMITIVES);
    s.ray_query_trace_ray_inline(
        entry,
        q,
        tlas,
        dyn_flags,
        inst_mask,
        RayDesc { origin: [ox, oy, oz], t_min, direction: [dx, dy, dz], t_max },
    );
    s.m.terminate(entry, Term::Br(loop_hdr));

    // while (q.Proceed()) {}
    let cont = s.ray_query_proceed(loop_hdr, q);
    s.m.terminate(loop_hdr, Term::CondBr(cont, loop_hdr, done));

    // Read committed hit state.
    let status = s.ray_query_state_i32(done, op::COMMITTED_STATUS, q);
    let ray_t_f = s.ray_query_state_f32(done, op::COMMITTED_RAY_T, q);
    let ray_t = s.m.cast(done, Cast::Bitcast, ray_t_f, i32t);
    let which = if instance_index { op::COMMITTED_INSTANCE_INDEX } else { op::COMMITTED_INSTANCE_ID };
    let inst_id = s.ray_query_state_i32(done, which, q);
    let prim_idx = s.ray_query_state_i32(done, op::COMMITTED_PRIMITIVE_INDEX, q);
    let bary_u_f = s.ray_query_barycentric(done, q, 0);
    let bary_v_f = s.ray_query_barycentric(done, q, 1);
    let bary_u = s.m.cast(done, Cast::Bitcast, bary_u_f, i32t);
    let bary_v = s.m.cast(done, Cast::Bitcast, bary_v_f, i32t);
    let front_i1 = s.ray_query_state_i1(done, op::COMMITTED_TRIANGLE_FRONT_FACE, q);
    let front = s.m.cast(done, Cast::ZExt, front_i1, i32t);
    let geom_idx = s.ray_query_state_i32(done, op::COMMITTED_GEOMETRY_INDEX, q);

    let (done, front) = if normals {
        let contribution = s.ray_query_state_i32(done, op::COMMITTED_INSTANCE_CONTRIBUTION_TO_HIT_GROUP_INDEX, q);
        let hit = s.m.cmp(done, super::bitcode::pred::EQ, status, c1);
        let block = s.m.select(done, hit, contribution, c0);
        s.hit_normal_lookup(done, block, geom_idx, prim_idx)
    } else {
        (done, front)
    };
    let hit_off0 = s.m.bin(done, Bin::Mul, tid, c32);
    let hit_off1 = s.m.bin(done, Bin::Add, hit_off0, c16);
    let void = s.t.void;
    s.op(done, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[hits, hit_off0, undef_i32, status, ray_t, inst_id, prim_idx, mask_xyzw, align4]);
    s.op(done, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[hits, hit_off1, undef_i32, bary_u, bary_v, front, geom_idx, mask_xyzw, align4]);
    s.m.terminate(done, Term::Ret);

    s.finish()
}

/// Emits a minimal SM 6.6 compute shader that binds the TLAS directly via
/// root SRV `t<SLOT_TLAS>, space<ROOT_CBV_SPACE>` (`root_rtas_handle`) —
/// zero descriptor heap slots needed for the TLAS — and traces one ray from
/// `(0, 0, 0)` along `(0, 0, 1)` up to `tMax = 100.0`, storing
/// `[status, ray_t_bits, inst_id, prim_idx]` into `ResourceDescriptorHeap[0]`.
pub fn probe_root_tlas_trace_cs() -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([1, 1, 1]);
    let entry = s.entry;
    let loop_hdr = s.m.new_block();
    let done = s.m.new_block();

    let c0 = s.m.i32(0);
    let c255 = s.m.i32(255);
    let f0 = s.m.f32(0.0f32.to_bits());
    let f1 = s.m.f32(1.0f32.to_bits());
    let f100 = s.m.f32(100.0f32.to_bits());
    let i32t = s.t.i32;
    let undef_i32 = s.m.undef(i32t);
    let align4 = s.m.i32(4);
    let mask_xyzw = s.m.i8(0xf);

    let tlas = s.root_rtas_handle(super::SLOT_TLAS);
    let hits = s.heap_handle(entry, c0, false, false, (11 | 0x1000, 0));

    let q = s.allocate_ray_query(entry, ray_flags::FORCE_OPAQUE | ray_flags::SKIP_PROCEDURAL_PRIMITIVES);
    s.ray_query_trace_ray_inline(
        entry,
        q,
        tlas,
        c0,
        c255,
        RayDesc { origin: [f0, f0, f0], t_min: f0, direction: [f0, f0, f1], t_max: f100 },
    );
    s.m.terminate(entry, Term::Br(loop_hdr));

    let cont = s.ray_query_proceed(loop_hdr, q);
    s.m.terminate(loop_hdr, Term::CondBr(cont, loop_hdr, done));

    let status = s.ray_query_state_i32(done, op::COMMITTED_STATUS, q);
    let ray_t_f = s.ray_query_state_f32(done, op::COMMITTED_RAY_T, q);
    let ray_t = s.m.cast(done, Cast::Bitcast, ray_t_f, i32t);
    let inst_id = s.ray_query_state_i32(done, op::COMMITTED_INSTANCE_ID, q);
    let prim_idx = s.ray_query_state_i32(done, op::COMMITTED_PRIMITIVE_INDEX, q);

    let void = s.t.void;
    s.op(done, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[hits, c0, undef_i32, status, ray_t, inst_id, prim_idx, mask_xyzw, align4]);
    s.m.terminate(done, Term::Ret);

    s.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_trace_cs_emits_valid_dxil() {
        let mut bytes = probe_trace_cs();
        let container = crate::Container::parse(&bytes).expect("DXBC container parses");
        let sfi0 = container.part(crate::FourCC::SFI0).expect("SFI0 present").data;
        let features = u64::from_le_bytes(sfi0.try_into().unwrap());
        assert_ne!(features & 0x10_0000, 0, "SFI0 missing RAYTRACING_TIER_1_1: {features:#x}");
        assert_ne!(features & 0x200_0000, 0, "SFI0 missing RESOURCE_HEAP: {features:#x}");
        #[cfg(windows)]
        {
            let path = std::env::var_os(concat!("VICTORY_", "DXIL")).map(std::path::PathBuf::from);
            if let Ok(mut v) = crate::emit::validator::Validator::load(path.as_deref()) {
                v.validate(&mut bytes).expect("dxil.dll validates RayQuery SM 6.6 shader");
            }
        }
    }

    #[test]
    fn probe_root_tlas_trace_cs_emits_valid_dxil() {
        let mut bytes = probe_root_tlas_trace_cs();
        let container = crate::Container::parse(&bytes).expect("DXBC container parses");
        let sfi0 = container.part(crate::FourCC::SFI0).expect("SFI0 present").data;
        let features = u64::from_le_bytes(sfi0.try_into().unwrap());
        assert_ne!(features & 0x10_0000, 0, "SFI0 missing RAYTRACING_TIER_1_1: {features:#x}");
        #[cfg(windows)]
        {
            let path = std::env::var_os(concat!("VICTORY_", "DXIL")).map(std::path::PathBuf::from);
            if let Ok(mut v) = crate::emit::validator::Validator::load(path.as_deref()) {
                v.validate(&mut bytes).expect("dxil.dll validates Root SRV RTAS RayQuery shader");
            }
        }
    }
}
