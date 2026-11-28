//! The console's ray-tracing node test, `image_bvh_intersect_ray` and
//! `image_bvh64_intersect_ray`, as inline DXIL: the host has no instruction
//! that tests one ray against one node of the title's own structures.
//!
//! [`crate::bvh`] says what the instruction computes and is the reference:
//! the code made here does the same float operations in the same order
//! (DXIL float operations carry no fast-math flags, so the host may not
//! reorder or fuse them), and the tests in `intersect_tests.rs` run it on
//! the card against the reference.
//!
//! The title's nodes are in title memory, named by address: they are read
//! through the host's copies of title memory ([`Lower::memory`]), one look
//! in its directory per node (two for a 128-byte box node).
//!
//! Shape of the code, under the instruction's lane guard:
//!
//! ```text
//! kind = pointer & 7
//! box (4, 5):  4 child pointers; 24 box floats (kind 5) or 24 halves widened (kind 4);
//!              four slab tests; the sorting network
//! triangle (0-3): the id dword, three vertices at the bytes it names; the watertight test
//! other (6, 7): a triangle miss
//! ```
//!
//! Each lane reads only the dwords its node's kind needs: 28 for a 32-bit
//! box node, 16 for a 16-bit one, 10 for a triangle.

use super::{Attr, Bin, Fields, Inst, Lower, Operand, Reg, Term, V, Why, flags, pred};
use crate::bvh;
use crate::emit::{SLOT_RT_HITS, SLOT_TLAS};
use crate::emit::bitcode::Cast;
use crate::emit::rayquery::{RayDesc, op as rq_op, ray_flags};
use crate::resource::BvhNodes;

/// How `image_bvh64_intersect_ray` is lowered on the current thread when
/// [`ray_query_switches`] is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RayQueryMode {
    /// Emulated software BVH node test.
    Off,
    /// Fast 1-hop occlusion-only hardware `RayQuery` for shadow traces.
    ShadowsOnly,
    /// Full 2-hop closest-hit hardware `RayQuery` returning real console
    /// instance nodes (`kind == 6`) and per-thread synthetic triangle metadata
    /// (`SLOT_RT_HITS`) for reflections & GI.
    ClosestHit,
}

/// The host takes DXR Tier 1.1 ray queries ([`set_host_ray_query`]).
static HOST_RAY_QUERY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says whether the host device takes DXR Tier 1.1 (`TraceRayInline`); set
/// when the device is made, before any shader is translated.
pub fn set_host_ray_query(on: bool) {
    HOST_RAY_QUERY.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether `image_bvh64_intersect_ray` lowers to host hardware DXR Tier 1.1
/// `RayQuery` (`TraceRayInline`) against `SLOT_TLAS`: `VICTORY_RT_CORES_TRACE=1`
/// with `VICTORY_RT_CORES=1` (which builds and binds the TLAS) on a host that
/// takes ray queries. Otherwise the slot would be read unbound. (Tests take
/// the trace switch alone.)
pub fn ray_query_switches() -> bool {
    let on = |name: &str| std::env::var_os(name).is_some_and(|v| v == "1");
    on("VICTORY_RT_CORES_TRACE")
        && (cfg!(test) || (on("VICTORY_RT_CORES") && HOST_RAY_QUERY.load(std::sync::atomic::Ordering::Relaxed)))
}

thread_local! {
    /// Which hardware ray-query lowering the program being translated on this
    /// thread uses ([`ray_query_mode`]).
    static RAY_QUERY_MODE: std::cell::Cell<RayQueryMode> = const { std::cell::Cell::new(RayQueryMode::ShadowsOnly) };
    /// The instance inclusion mask the ray-query lowering traces with
    /// ([`ray_query_mask`]).
    static RAY_QUERY_MASK: std::cell::Cell<u8> = const { std::cell::Cell::new(0xff) };
}

/// For the next translations on this thread: the instance inclusion mask the
/// hardware trace passes (`0xff` every instance, as before). The title's walk
/// tests each instance node's mask against its ray's own mask itself; the
/// hardware trace never visits the title's instance nodes, so without the
/// program's mask here it hits instances the program would skip.
pub fn ray_query_mask(mask: u8) {
    RAY_QUERY_MASK.set(mask);
}

/// Sets the hardware ray-query lowering mode for the next translations on this thread.
pub fn ray_query_mode(mode: RayQueryMode) {
    RAY_QUERY_MODE.set(mode);
}

/// Convenience wrapper for [`ray_query_mode`]: `true` selects `ShadowsOnly`,
/// `false` selects `Off`.
pub fn ray_query_here(on: bool) {
    RAY_QUERY_MODE.set(if on { RayQueryMode::ShadowsOnly } else { RayQueryMode::Off });
}

/// Active hardware ray-query mode for this translation.
pub fn active_ray_query_mode() -> RayQueryMode {
    if !ray_query_switches() {
        return RayQueryMode::Off;
    }
    RAY_QUERY_MODE.get()
}

/// Whether this translation lowers the BVH node test to a ray query.
pub fn hardware_rt_trace() -> bool {
    active_ray_query_mode() != RayQueryMode::Off
}

#[cfg(test)]
thread_local! {
    /// The tests' stand-in for title memory ([`Lower::bvh_memory`]): a
    /// heap slot holding a raw buffer, and the title address of its first
    /// byte. (The card tests have no host to keep copies of title memory
    /// and their directory.)
    pub(in crate::emit) static TEST_MEMORY: std::cell::Cell<Option<(u32, u64)>> =
        const { std::cell::Cell::new(None) };
}

/// Where the instruction's node is.
#[derive(Clone, Copy)]
enum NodeAt {
    /// At this byte of a raw buffer of the host.
    Buffer { handle: V, byte: V },
    /// In title memory: the raw view of the host copy holding the node's
    /// first 64 bytes and the node's byte in it ([`Lower::bvh_memory`]),
    /// the node's address, for the second half of a 128-byte node, and
    /// whether there is a copy.
    Memory { handle: V, byte: V, low: V, high: V, mapped: V },
}

/// The ray operands, as floats.
struct Ray {
    extent: V,
    origin: [V; 3],
    direction: [V; 3],
    inverse: [V; 3],
}

impl<'a> Lower<'a> {
    /// `image_bvh_intersect_ray` and `image_bvh64_intersect_ray`.
    pub(super) fn bvh(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Image {
            data,
            addr,
            rsrc,
            dmask,
            a16,
            d16,
            tfe,
            lwe,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        if *a16 || *d16 || *tfe || *lwe || *dmask != 0xf {
            return Err("a ray-tracing node test with 16-bit operands or a partial result");
        }
        let wide = inst.name() == "image_bvh64_intersect_ray";
        // Operand VGPRs in order: the node pointer (two dwords in the
        // 64-bit form), the ray's extent, origin, direction and inverse
        // direction.
        let mut regs = Vec::new();
        for a in addr {
            if let Operand::Vector { reg, dwords } = *a {
                regs.extend((0..dwords).map(|k| reg + k));
            }
        }
        if regs.len() != if wide { 12 } else { 11 } {
            return Err("a ray-tracing node test's operands");
        }
        let Operand::Vector { reg: dst, .. } = *data else {
            return Err("a ray-tracing node test's result");
        };
        let site = (b, i);
        let nodes = self
            .x
            .res
            .bvh
            .iter()
            .find(|n| n.0 == site)
            .map(|n| n.1)
            .ok_or("an untracked ray-tracing structure")?;
        let (sort, barycentrics) = match nodes {
            BvhNodes::Resource => (true, true),
            BvhNodes::Memory { word1, word3 } => (
                word1 & bvh::BOX_SORT != 0,
                word3 & bvh::RETURN_BARYCENTRICS != 0,
            ),
        };
        if !barycentrics {
            // Mode 0 returns a triangle id and a hit status in the last two
            // dwords; no program of the title asks for it.
            return Err("a ray-tracing structure that returns triangle ids");
        }
        let guard = self.guard(b, i)?;
        let mut x = Vec::with_capacity(regs.len());
        for &r in &regs {
            let v = inst.read(Reg::V(r)).ok_or("an unread operand")?;
            x.push(self.i32_of(v)?);
        }
        let pointer = x[0];
        let pointer_high = wide.then(|| x[1]);
        let f: Vec<V> = x[1 + usize::from(wide)..]
            .iter()
            .map(|&v| self.as_float(v))
            .collect();
        let ray = Ray {
            extent: f[0],
            origin: [f[1], f[2], f[3]],
            direction: [f[4], f[5], f[6]],
            inverse: [f[7], f[8], f[9]],
        };
        match active_ray_query_mode() {
            RayQueryMode::ShadowsOnly => return self.bvh_hardware_rt(inst, dst, pointer, &ray, guard),
            RayQueryMode::ClosestHit => return self.bvh_hardware_rt_closest_hit(inst, dst, pointer, &ray, guard),
            RayQueryMode::Off => {}
        }
        let c = self.cur;
        let at = match nodes {
            BvhNodes::Resource => {
                let src = self
                    .descriptors
                    .get(&(site, false))
                    .copied()
                    .ok_or("an untracked ray-tracing structure")?;
                let handle = self.handle(site, src, false, (11, 0))?;
                // (pointer >> 3) << 6 from the buffer's start.
                let (kind_bits, k3) = (self.s.m.i32(!7), self.s.m.i32(3));
                let byte = self.s.m.bin(c, Bin::And, pointer, kind_bits);
                let byte = self.s.m.bin(c, Bin::Shl, byte, k3);
                NodeAt::Buffer { handle, byte }
            }
            BvhNodes::Memory { .. } => {
                let Operand::Scalar { code, .. } = *rsrc else {
                    return Err("a ray-tracing structure descriptor not in SGPRs");
                };
                let mut words = [pointer; 2];
                for (k, w) in words.iter_mut().enumerate() {
                    let v = inst
                        .read(Reg::S(code + k as u8))
                        .ok_or("an unread operand")?;
                    *w = self.i32_of(v)?;
                }
                let (low, high) = self.bvh_address(words[0], words[1], pointer, pointer_high);
                // One look for the node's copy, before the branches: a
                // node is 64 bytes on 64, so its first half lies in one
                // 64 KiB page whatever its kind.
                let (handle, byte, mapped) = self.bvh_memory(low, high, guard);
                NodeAt::Memory {
                    handle,
                    byte,
                    low,
                    high,
                    mapped,
                }
            }
        };
        let zero = self.s.m.i32(0);
        let gate = self.begin_guarded(guard);
        let head = self.cur;
        let (k4, k6, k7) = (self.s.m.i32(4), self.s.m.i32(6), self.s.m.i32(7));
        let kind = self.s.m.bin(head, Bin::And, pointer, k7);
        let pair = self.s.m.bin(head, Bin::And, pointer, k6);
        let is_box = self.s.m.cmp(head, pred::EQ, pair, k4);
        let is_triangle = self.s.m.cmp(head, pred::IULT, kind, k4);
        let (box_block, leaf_block) = (self.s.m.new_block(), self.s.m.new_block());
        let (triangle_block, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s
            .m
            .terminate(head, Term::CondBr(is_box, box_block, leaf_block));
        self.s
            .m
            .terminate(leaf_block, Term::CondBr(is_triangle, triangle_block, join));
        self.cur = box_block;
        let boxes = self.bvh_boxes(at, kind, &ray, sort);
        let box_end = self.cur;
        self.s.m.terminate(box_end, Term::Br(join));
        self.cur = triangle_block;
        let triangle = self.bvh_triangle(at, kind, &ray);
        let triangle_end = self.cur;
        self.s.m.terminate(triangle_end, Term::Br(join));
        self.cur = join;
        // Kinds 6 and 7 (an instance, a procedural primitive): not known
        // what the console returns; the title's programs do not read it.
        let other = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));
        let i32t = self.s.t.i32;
        let mut results = Vec::with_capacity(4);
        for k in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(
                phi,
                vec![
                    (boxes[k], box_end),
                    (triangle[k], triangle_end),
                    (other[k], leaf_block),
                ],
            );
            results.push((phi, zero));
        }
        let results = self.end_guarded(gate, &results);
        for (k, &r) in results.iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, guard);
        }
        Ok(())
    }

    /// Hardware DXR Tier 1.1 `RayQuery` (`TraceRayInline`) lowering for
    /// `image_bvh64_intersect_ray` (`VICTORY_RT_CORES_TRACE=1`).
    ///
    /// Binds the live host hardware TLAS via `SLOT_TLAS` root SRV (`t251, space1`).
    /// - For a box node (`(pointer & 6) == 4`): runs `TraceRayInline` on the RT cores.
    ///   On hit, returns `[0xFFFF_FFF8, 0xFFFF_FFFF, 0xFFFF_FFFF, 0xFFFF_FFFF]`
    ///   (a synthetic triangle node pointer with `kind == 0`); on miss, returns
    ///   four `0xFFFF_FFFF` sentinels so the traversal loop exits immediately.
    /// - For a triangle node (`(pointer & 7) < 4`): runs `TraceRayInline` and returns
    ///   `[CommittedRayT, 1.0, bary_u, bary_v]` on hit or `bvh::MISS` on miss.
    fn bvh_hardware_rt(
        &mut self,
        inst: &Inst,
        dst: u8,
        pointer: V,
        ray: &Ray,
        guard: Option<V>,
    ) -> Result<(), Why> {
        let tlas = self.s.root_rtas_handle(SLOT_TLAS);
        let zero = self.s.m.i32(0);
        let gate = self.begin_guarded(guard);
        let head = self.cur;

        let k0 = self.s.m.i32(0);
        let k1 = self.s.m.i32(1);
        let k4 = self.s.m.i32(4);
        let k6 = self.s.m.i32(6);
        let k7 = self.s.m.i32(7);
        let mask = self.s.m.i32(u32::from(RAY_QUERY_MASK.get()));
        let f0 = self.s.m.f32(0.0f32.to_bits());
        let f1_bits = self.s.m.i32(1.0f32.to_bits());
        let invalid = self.s.m.i32(0xffff_ffff);
        let synth_tri = self.s.m.i32(0xffff_fff8);
        let miss = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));

        let kind = self.s.m.bin(head, Bin::And, pointer, k7);
        let pair = self.s.m.bin(head, Bin::And, pointer, k6);
        let is_box = self.s.m.cmp(head, pred::EQ, pair, k4);
        let is_tri = self.s.m.cmp(head, pred::IULT, kind, k4);
        let do_trace = self.s.m.bin(head, Bin::Or, is_box, is_tri);

        let trace_blk = self.s.m.new_block();
        let loop_hdr = self.s.m.new_block();
        let after_trace = self.s.m.new_block();
        let join = self.s.m.new_block();

        self.s.m.terminate(head, Term::CondBr(do_trace, trace_blk, join));

        // Execute hardware RayQuery on RT cores.
        let q = self.s.allocate_ray_query(
            trace_blk,
            ray_flags::FORCE_OPAQUE | ray_flags::SKIP_PROCEDURAL_PRIMITIVES,
        );
        self.s.ray_query_trace_ray_inline(
            trace_blk,
            q,
            tlas,
            k0,
            mask,
            RayDesc {
                origin: ray.origin,
                t_min: f0,
                direction: ray.direction,
                t_max: ray.extent,
            },
        );
        self.s.m.terminate(trace_blk, Term::Br(loop_hdr));

        let cont = self.s.ray_query_proceed(loop_hdr, q);
        self.s.m.terminate(loop_hdr, Term::CondBr(cont, loop_hdr, after_trace));

        let status = self.s.ray_query_state_i32(after_trace, rq_op::COMMITTED_STATUS, q);
        let hit = self.s.m.cmp(after_trace, pred::EQ, status, k1);

        let ray_t_f = self.s.ray_query_state_f32(after_trace, rq_op::COMMITTED_RAY_T, q);
        let bary_u_f = self.s.ray_query_barycentric(after_trace, q, 0);
        let bary_v_f = self.s.ray_query_barycentric(after_trace, q, 1);
        let i32t = self.s.t.i32;
        let ray_t = self.s.m.cast(after_trace, Cast::Bitcast, ray_t_f, i32t);
        let bary_u = self.s.m.cast(after_trace, Cast::Bitcast, bary_u_f, i32t);
        let bary_v = self.s.m.cast(after_trace, Cast::Bitcast, bary_v_f, i32t);

        // Box result: [synth_tri if hit else invalid, invalid, invalid, invalid]
        let box0 = self.s.m.select(after_trace, hit, synth_tri, invalid);
        let box_res = [box0, invalid, invalid, invalid];

        // Triangle result: [ray_t, 1.0, bary_u, bary_v] if hit else bvh::MISS
        let tri_hit = [ray_t, f1_bits, bary_u, bary_v];
        let mut out_trace = [zero; 4];
        for k in 0..4 {
            let tri_k = self.s.m.select(after_trace, hit, tri_hit[k], miss[k]);
            out_trace[k] = self.s.m.select(after_trace, is_box, box_res[k], tri_k);
        }
        self.s.m.terminate(after_trace, Term::Br(join));

        self.cur = join;
        let mut results = Vec::with_capacity(4);
        for k in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(phi, vec![(out_trace[k], after_trace), (miss[k], head)]);
            results.push((phi, zero));
        }
        let results = self.end_guarded(gate, &results);
        for (k, &r) in results.iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, guard);
        }
        Ok(())
    }

    /// 2-hop closest-hit hardware DXR Tier 1.1 `RayQuery` lowering for
    /// reflections & GI (`RayQueryMode::ClosestHit`).
    ///
    /// - **TLAS box (`is_box && pointer != 0x15`)**: runs ONE hardware
    ///   `TraceRayInline` against `SLOT_TLAS`. On hit, writes `[t_num, t_den, u_num, v_num]`
    ///   to `SLOT_RT_HITS[slot*64 + 0]` and `[geom_idx << 8, prim_idx]` to
    ///   `SLOT_RT_HITS[slot*64 + 48]`, then returns the real `kind == 6` console
    ///   instance node pointer `((inst_idx * 2 + 2) << 3) | 6` so the shader
    ///   reads real `InstanceID`, `InstanceIndex`, `HitGroup`, `WorldToObject`,
    ///   and pushes `blas_root_ptr = 0x15`.
    /// - **BLAS root box (`is_box && pointer == 0x15`)**: returns the per-thread
    ///   synthetic triangle node pointer `(slot << 3) | 0` (`kind == 0`).
    /// - **Triangle node (`kind < 4`)**: loads `[t_num, t_den, u_num, v_num]`
    ///   from `SLOT_RT_HITS[slot*64 + 0]` (zero second `TraceRayInline`), after
    ///   which the shader reads `geom_idx` and `prim_idx` from `SYNTH_HIT_BASE_VA + slot*64 + 48/52`.
    fn bvh_hardware_rt_closest_hit(
        &mut self,
        inst: &Inst,
        dst: u8,
        pointer: V,
        ray: &Ray,
        guard: Option<V>,
    ) -> Result<(), Why> {
        let tlas = self.s.root_rtas_handle(SLOT_TLAS);
        let rt_hits = self.s.root_uav_handle(SLOT_RT_HITS);
        let zero = self.s.m.i32(0);
        let gate = self.begin_guarded(guard);
        let head = self.cur;

        let i32t = self.s.t.i32;
        let void = self.s.t.void;
        let k0 = self.s.m.i32(0);
        let k1 = self.s.m.i32(1);
        let k2 = self.s.m.i32(2);
        let k3 = self.s.m.i32(3);
        let k4 = self.s.m.i32(4);
        let k6 = self.s.m.i32(6);
        let k7 = self.s.m.i32(7);
        let k8 = self.s.m.i32(8);
        let k22 = self.s.m.i32(22);
        let k48 = self.s.m.i32(48);
        let k255 = self.s.m.i32(255);
        let k2048 = self.s.m.i32(2048);
        let k65536 = self.s.m.i32(65536);
        let slot_mask = self.s.m.i32(0x3_ffff); // 262,144 slots * 64B = 16 MiB
        let blas_root = self.s.m.i32(0x15); // (128 >> 3) | 5
        let sign_bit = self.s.m.i32(0x8000_0000);
        let f0 = self.s.m.f32(0.0f32.to_bits());
        let f1_bits = self.s.m.i32(1.0f32.to_bits());
        let invalid = self.s.m.i32(0xffff_ffff);
        let miss = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));
        let undef_i32 = self.s.m.undef(i32t);
        let align4 = self.s.m.i32(4);
        let mask_xyzw = self.s.m.i8(0xf);
        let mask_xy = self.s.m.i8(0x3);

        // Compute per-thread 64-byte slot in SLOT_RT_HITS (0..262,144).
        let tid_x = self.s.op(head, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let tid_y = self.s.op(head, "threadId.i32", Attr::ReadNone, i32t, 93, &[k1]);
        let tid_z = self.s.op(head, "threadId.i32", Attr::ReadNone, i32t, 93, &[k2]);
        let y_off = self.s.m.bin(head, Bin::Mul, tid_y, k2048);
        let z_off = self.s.m.bin(head, Bin::Mul, tid_z, k65536);
        let xy = self.s.m.bin(head, Bin::Add, tid_x, y_off);
        let xyz = self.s.m.bin(head, Bin::Add, xy, z_off);
        let slot = self.s.m.bin(head, Bin::And, xyz, slot_mask);
        let slot_byte = self.s.m.bin(head, Bin::Shl, slot, k6);

        let kind = self.s.m.bin(head, Bin::And, pointer, k7);
        let pair = self.s.m.bin(head, Bin::And, pointer, k6);
        let is_box = self.s.m.cmp(head, pred::EQ, pair, k4);
        let is_tri = self.s.m.cmp(head, pred::IULT, kind, k4);
        let is_blas_root = self.s.m.cmp(head, pred::EQ, pointer, blas_root);

        let box_dispatch = self.s.m.new_block();
        let non_box = self.s.m.new_block();
        let tlas_blk = self.s.m.new_block();
        let loop_hdr = self.s.m.new_block();
        let after_trace = self.s.m.new_block();
        let store_hit = self.s.m.new_block();
        let blas_blk = self.s.m.new_block();
        let tri_blk = self.s.m.new_block();
        let join = self.s.m.new_block();

        self.s.m.terminate(head, Term::CondBr(is_box, box_dispatch, non_box));
        self.s.m.terminate(box_dispatch, Term::CondBr(is_blas_root, blas_blk, tlas_blk));
        self.s.m.terminate(non_box, Term::CondBr(is_tri, tri_blk, join));

        // 1) TLAS root box: execute hardware RayQuery on RT cores.
        let q = self.s.allocate_ray_query(
            tlas_blk,
            ray_flags::FORCE_OPAQUE | ray_flags::SKIP_PROCEDURAL_PRIMITIVES,
        );
        self.s.ray_query_trace_ray_inline(
            tlas_blk,
            q,
            tlas,
            k0,
            k255,
            RayDesc {
                origin: ray.origin,
                t_min: f0,
                direction: ray.direction,
                t_max: ray.extent,
            },
        );
        self.s.m.terminate(tlas_blk, Term::Br(loop_hdr));

        let cont = self.s.ray_query_proceed(loop_hdr, q);
        self.s.m.terminate(loop_hdr, Term::CondBr(cont, loop_hdr, after_trace));

        let status = self.s.ray_query_state_i32(after_trace, rq_op::COMMITTED_STATUS, q);
        let hit = self.s.m.cmp(after_trace, pred::EQ, status, k1);
        self.s.m.terminate(after_trace, Term::CondBr(hit, store_hit, join));

        // On hit: store real [t_num, t_den, u_num, v_num] and [geom_idx << 8, prim_idx] into SLOT_RT_HITS.
        let inst_idx = self.s.ray_query_state_i32(store_hit, rq_op::COMMITTED_INSTANCE_INDEX, q);
        let geom_idx = self.s.ray_query_state_i32(store_hit, rq_op::COMMITTED_GEOMETRY_INDEX, q);
        let prim_idx = self.s.ray_query_state_i32(store_hit, rq_op::COMMITTED_PRIMITIVE_INDEX, q);
        let ray_t_f = self.s.ray_query_state_f32(store_hit, rq_op::COMMITTED_RAY_T, q);
        let bary_u_f = self.s.ray_query_barycentric(store_hit, q, 0);
        let bary_v_f = self.s.ray_query_barycentric(store_hit, q, 1);
        let front = self.s.ray_query_state_i1(store_hit, rq_op::COMMITTED_TRIANGLE_FRONT_FACE, q);

        let ray_t_bits = self.s.m.cast(store_hit, Cast::Bitcast, ray_t_f, i32t);
        let bary_u_bits = self.s.m.cast(store_hit, Cast::Bitcast, bary_u_f, i32t);
        let bary_v_bits = self.s.m.cast(store_hit, Cast::Bitcast, bary_v_f, i32t);
        let flip = self.s.m.select(store_hit, front, k0, sign_bit);
        let t_num = self.s.m.bin(store_hit, Bin::Xor, ray_t_bits, flip);
        let t_den = self.s.m.bin(store_hit, Bin::Xor, f1_bits, flip);
        let u_num = self.s.m.bin(store_hit, Bin::Xor, bary_u_bits, flip);
        let v_num = self.s.m.bin(store_hit, Bin::Xor, bary_v_bits, flip);

        self.s.op(
            store_hit,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[rt_hits, slot_byte, undef_i32, t_num, t_den, u_num, v_num, mask_xyzw, align4],
        );
        let geom_shifted = self.s.m.bin(store_hit, Bin::Shl, geom_idx, k8);
        let meta_off = self.s.m.bin(store_hit, Bin::Add, slot_byte, k48);
        self.s.op(
            store_hit,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[rt_hits, meta_off, undef_i32, geom_shifted, prim_idx, undef_i32, undef_i32, mask_xy, align4],
        );
        // inst_ptr = ((inst_idx * 2 + 2) << 3) | 6 = (inst_idx << 4) + 22
        let inst_shl = self.s.m.bin(store_hit, Bin::Shl, inst_idx, k4);
        let inst_ptr = self.s.m.bin(store_hit, Bin::Add, inst_shl, k22);
        self.s.m.terminate(store_hit, Term::Br(join));

        // 2) BLAS root box (pointer == 0x15): return per-thread triangle node ptr `(slot << 3) | 0`.
        let tri_ptr = self.s.m.bin(blas_blk, Bin::Shl, slot, k3);
        self.s.m.terminate(blas_blk, Term::Br(join));

        // 3) Triangle node (kind < 4): load cached [t_num, t_den, u_num, v_num] from SLOT_RT_HITS.
        let ret_ty = self.s.m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let loaded = self.s.op(
            tri_blk,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            ret_ty,
            139,
            &[rt_hits, slot_byte, undef_i32, mask_xyzw, align4],
        );
        let tri_out = [
            self.s.m.extract(tri_blk, loaded, 0),
            self.s.m.extract(tri_blk, loaded, 1),
            self.s.m.extract(tri_blk, loaded, 2),
            self.s.m.extract(tri_blk, loaded, 3),
        ];
        self.s.m.terminate(tri_blk, Term::Br(join));

        self.cur = join;
        let tlas_hit_out = [inst_ptr, invalid, invalid, invalid];
        let tlas_miss_out = [invalid, invalid, invalid, invalid];
        let blas_out = [tri_ptr, invalid, invalid, invalid];
        let mut results = Vec::with_capacity(4);
        for k in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(
                phi,
                vec![
                    (tlas_hit_out[k], store_hit),
                    (tlas_miss_out[k], after_trace),
                    (blas_out[k], blas_blk),
                    (tri_out[k], tri_blk),
                    (miss[k], non_box),
                ],
            );
            results.push((phi, zero));
        }
        let results = self.end_guarded(gate, &results);
        for (k, &r) in results.iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, guard);
        }
        Ok(())
    }

    /// Title memory at `low`/`high` for a node's bytes: the raw view of the
    /// host copy holding the address and the byte in that view
    /// ([`Lower::memory`]: a page the host has no copy of reads zeros and
    /// is left for the host to fetch, for lanes that run).
    fn bvh_memory(&mut self, low: V, high: V, guard: Option<V>) -> (V, V, V) {
        #[cfg(test)]
        if let Some((slot, base)) = TEST_MEMORY.get() {
            // The buffer at heap slot `slot` holds the bytes from title
            // address `base` on; any other address reads past its end,
            // which is zeros.
            let c = self.cur;
            let slot = self.s.m.i32(slot);
            let handle = self.s.heap_handle(c, slot, false, false, (11, 0));
            let (base_low, base_high) =
                (self.s.m.i32(base as u32), self.s.m.i32((base >> 32) as u32));
            let at = self.s.m.bin(c, Bin::Sub, low, base_low);
            let in_low = self.s.m.cmp(c, pred::IUGE, low, base_low);
            let in_high = self.s.m.cmp(c, pred::EQ, high, base_high);
            let inside = self.s.m.bin(c, Bin::And, in_low, in_high);
            let outside = self.s.m.i32(0xffff_ff00);
            let at = self.s.m.select(c, inside, at, outside);
            return (handle, at, inside);
        }
        let (handle, byte) = self.memory(low, high, guard, false);
        let mapped = self.page_there.expect("memory says");
        (handle, byte, mapped)
    }

    /// The second 64 bytes of a 128-byte node: in a page, and in a copy, of
    /// their own maybe. Goes on in another block.
    fn bvh_second_half(&mut self, at: NodeAt) -> NodeAt {
        match at {
            NodeAt::Buffer { handle, byte } => {
                let size = self.s.m.i32(64);
                let byte = self.s.m.bin(self.cur, Bin::Add, byte, size);
                NodeAt::Buffer { handle, byte }
            }
            NodeAt::Memory { low, high, .. } => {
                let (low, high) = self.address_plus(low, high, 64);
                // Every lane in this block runs the instruction.
                let (handle, byte, mapped) = self.bvh_memory(low, high, None);
                NodeAt::Memory {
                    handle,
                    byte,
                    low,
                    high,
                    mapped,
                }
            }
        }
    }

    /// `count` dwords of 64 bytes of a node from their byte `base` + `offset`
    /// (`base` computed, `offset` fixed), read four at a time.
    fn bvh_node_words(&mut self, at: NodeAt, base: Option<V>, offset: u32, count: u32) -> Vec<V> {
        let (undef, align) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        let (handle, start_byte) = match at {
            NodeAt::Buffer { handle, byte } | NodeAt::Memory { handle, byte, .. } => (handle, byte),
        };
        let mut out = Vec::with_capacity(count as usize);
        for start in (0..count).step_by(4) {
            let n = (count - start).min(4);
            let node_byte = offset + 4 * start;
            let mut byte = start_byte;
            let c = self.cur;
            if let Some(b) = base {
                byte = self.s.m.bin(c, Bin::Add, byte, b);
            }
            let k = self.s.m.i32(node_byte);
            let byte = self.s.m.bin(c, Bin::Add, byte, k);
            let mask = self.s.m.i8((1u8 << n) - 1);
            let r = self.s.op(
                c,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                self.s.t.res_ret,
                139,
                &[handle, byte, undef, mask, align],
            );
            for k in 0..n {
                let f = self.s.m.extract(c, r, k);
                out.push(self.as_int(f));
            }
        }
        out
    }

    /// The node's title address, [`bvh::node_address`]: the descriptor's
    /// base (dword 0 and the low byte of dword 1, in 256-byte units) plus
    /// `(pointer >> 3) << 6`.
    fn bvh_address(&mut self, word0: V, word1: V, pointer: V, pointer_high: Option<V>) -> (V, V) {
        let c = self.cur;
        let i64t = self.s.m.int(64);
        let (zero, byte) = (self.s.m.i32(0), self.s.m.i32(0xff));
        let base_high = self.s.m.bin(c, Bin::And, word1, byte);
        let base = self.join64(word0, base_high);
        let k8 = self.s.m.int_const(i64t, 8);
        let base = self.s.m.bin(c, Bin::Shl, base, k8);
        let p = self.join64(pointer, pointer_high.unwrap_or(zero));
        let (k3, k6) = (self.s.m.int_const(i64t, 3), self.s.m.int_const(i64t, 6));
        let p = self.s.m.bin(c, Bin::LShr, p, k3);
        let p = self.s.m.bin(c, Bin::Shl, p, k6);
        let a = self.s.m.bin(c, Bin::Add, base, p);
        self.s.flags |= flags::INT64;
        self.split64(a)
    }

    /// The box test ([`bvh::boxes`]): four result dwords. Starts in the
    /// current block and leaves `self.cur` at the block it ends in.
    fn bvh_boxes(&mut self, at: NodeAt, kind: V, ray: &Ray, sort: bool) -> [V; 4] {
        let head = self.cur;
        let children = self.bvh_node_words(at, None, 0, 4);
        let k5 = self.s.m.i32(5);
        let wide = self.s.m.cmp(head, pred::EQ, kind, k5);
        let (wide_block, half_block) = (self.s.m.new_block(), self.s.m.new_block());
        let join = self.s.m.new_block();
        self.s
            .m
            .terminate(head, Term::CondBr(wide, wide_block, half_block));
        // 32-bit floats: 24 dwords from byte 16.
        self.cur = wide_block;
        let k16 = self.s.m.i32(16);
        let mut words = self.bvh_node_words(at, None, 16, 12);
        let second = self.bvh_second_half(at);
        words.extend(self.bvh_node_words(second, None, 0, 12));
        let floats: Vec<V> = words.iter().map(|&w| self.as_float(w)).collect();
        // (The look for the second half goes on in another block.)
        let wide_block = self.cur;
        self.s.m.terminate(wide_block, Term::Br(join));
        // 16-bit floats: 24 halves in 12 dwords from byte 16, the low half
        // of a dword first.
        self.cur = half_block;
        let words = self.bvh_node_words(at, None, 16, 12);
        let f32t = self.s.t.f32;
        let mut halves = Vec::with_capacity(24);
        for n in 0..24 {
            let mut h = words[n / 2];
            if n % 2 == 1 {
                h = self.s.m.bin(half_block, Bin::LShr, h, k16);
            }
            // The conversion reads the low 16 bits.
            halves.push(self.s.op(
                half_block,
                "legacyF16ToF32",
                Attr::ReadNone,
                f32t,
                131,
                &[h],
            ));
        }
        self.s.m.terminate(half_block, Term::Br(join));
        self.cur = join;
        // A page that is not there reads zeros, which are a child and a box:
        // no child of it is hit. (The last two boxes of a 128-byte node are in
        // its second half.)
        let there = match (at, second) {
            (NodeAt::Memory { mapped: first, .. }, NodeAt::Memory { mapped: last, .. }) => {
                let i1t = self.s.m.type_of(first);
                let mapped = self.s.m.phi(join, i1t);
                self.s
                    .m
                    .set_phi(mapped, vec![(last, wide_block), (first, half_block)]);
                let both = self.s.m.bin(join, Bin::And, first, mapped);
                Some([first, first, both, both])
            }
            _ => None,
        };
        let mut coords = Vec::with_capacity(24);
        for n in 0..24 {
            let phi = self.s.m.phi(join, f32t);
            self.s
                .m
                .set_phi(phi, vec![(floats[n], wide_block), (halves[n], half_block)]);
            coords.push(phi);
        }
        // The inverse direction held finite ([`bvh::boxes`]).
        let (most, least) = (
            self.s.m.f32(f32::MAX.to_bits()),
            self.s.m.f32((-f32::MAX).to_bits()),
        );
        let inverse = ray.inverse.map(|x| {
            let x = self.binary(35, x, least);
            self.binary(36, x, most)
        });
        let c = join;
        let (none, infinity, fzero) = (
            self.s.m.i32(bvh::NONE),
            self.s.m.f32(f32::INFINITY.to_bits()),
            self.s.m.f32(0),
        );
        let mut ids = [none; 4];
        let mut distances = [infinity; 4];
        for n in 0..4 {
            let bx = &coords[6 * n..6 * n + 6];
            let (mut near, mut far) = ([fzero; 3], [fzero; 3]);
            for a in 0..3 {
                let low = self.s.m.bin(c, Bin::Sub, bx[a], ray.origin[a]);
                let low = self.s.m.bin(c, Bin::Mul, low, inverse[a]);
                let high = self.s.m.bin(c, Bin::Sub, bx[3 + a], ray.origin[a]);
                let high = self.s.m.bin(c, Bin::Mul, high, inverse[a]);
                near[a] = self.binary(36, low, high);
                far[a] = self.binary(35, low, high);
            }
            let enter = self.binary(35, near[0], near[1]);
            let enter = self.binary(35, enter, near[2]);
            let leave = self.binary(36, far[0], far[1]);
            let leave = self.binary(36, leave, far[2]);
            let from = self.binary(35, enter, fzero);
            // Ordered compares: a NaN anywhere is a miss.
            let through = self.s.m.cmp(c, pred::OGE, leave, from);
            let before = self.s.m.cmp(c, pred::OLT, enter, ray.extent);
            let off = self.is_nan_f32(bx[0]);
            let on = self.s.m.bool(true);
            let on = self.s.m.bin(c, Bin::Xor, off, on);
            let hit = self.s.m.bin(c, Bin::And, through, before);
            let hit = self.s.m.bin(c, Bin::And, hit, on);
            let child = self.s.m.cmp(c, pred::NE, children[n], none);
            let hit = self.s.m.bin(c, Bin::And, hit, child);
            let hit = match there {
                Some(there) => self.s.m.bin(c, Bin::And, hit, there[n]),
                None => hit,
            };
            ids[n] = self.s.m.select(c, hit, children[n], none);
            distances[n] = self.s.m.select(c, hit, enter, infinity);
        }
        if sort {
            for (a, b) in [(0, 1), (2, 3), (0, 2), (1, 3), (1, 2)] {
                let swap = self.s.m.cmp(c, pred::OLT, distances[b], distances[a]);
                let (da, db) = (distances[a], distances[b]);
                distances[a] = self.s.m.select(c, swap, db, da);
                distances[b] = self.s.m.select(c, swap, da, db);
                let (ia, ib) = (ids[a], ids[b]);
                ids[a] = self.s.m.select(c, swap, ib, ia);
                ids[b] = self.s.m.select(c, swap, ia, ib);
            }
        }
        ids
    }

    /// The triangle test ([`bvh::triangle`] of [`bvh::triangle_vertices`]):
    /// four result dwords, made in the current block.
    fn bvh_triangle(&mut self, at: NodeAt, kind: V, ray: &Ray) -> [V; 4] {
        let c = self.cur;
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        // The triangle's byte of the dword at byte 60: which of its
        // vertices barycentric I and J weigh.
        let id = self.bvh_node_words(at, None, 60, 1)[0];
        let (k2, k3, k12, k15) = (k(self, 2), k(self, 3), k(self, 12), k(self, 15));
        let shift = self.s.m.bin(c, Bin::Shl, kind, k3);
        let id = self.s.m.bin(c, Bin::LShr, id, shift);
        let i = self.s.m.bin(c, Bin::And, id, k3);
        let j = self.s.m.bin(c, Bin::LShr, id, k2);
        let j = self.s.m.bin(c, Bin::And, j, k3);
        let first = self.s.m.bin(c, Bin::Sub, k3, i);
        let first = self.s.m.bin(c, Bin::Sub, first, j);
        let first = self.s.m.bin(c, Bin::And, first, k3);
        // The node's vertices the triangle is made of, four bits each.
        let (k0, k1) = (k(self, 0), k(self, 1));
        let maps: [V; 4] = std::array::from_fn(|n| k(self, bvh::vertex_map(n as u32)));
        let (is0, is1, is2) = (
            self.s.m.cmp(c, pred::EQ, kind, k0),
            self.s.m.cmp(c, pred::EQ, kind, k1),
            self.s.m.cmp(c, pred::EQ, kind, k2),
        );
        let map = self.s.m.select(c, is2, maps[2], maps[3]);
        let map = self.s.m.select(c, is1, maps[1], map);
        let map = self.s.m.select(c, is0, maps[0], map);
        let mut p = Vec::with_capacity(3);
        for n in [first, i, j] {
            let nibble = self.s.m.bin(c, Bin::Shl, n, k2);
            let vertex = self.s.m.bin(c, Bin::LShr, map, nibble);
            let vertex = self.s.m.bin(c, Bin::And, vertex, k15);
            let byte = self.s.m.bin(c, Bin::Mul, vertex, k12);
            let words = self.bvh_node_words(at, Some(byte), 0, 3);
            // Relative to the ray's origin.
            let r: Vec<V> = (0..3)
                .map(|a| {
                    let f = self.as_float(words[a]);
                    self.s.m.bin(c, Bin::Sub, f, ray.origin[a])
                })
                .collect();
            p.push([r[0], r[1], r[2]]);
        }
        // The ray's largest axis z, and x and y after it in an order that
        // keeps the winding.
        let fzero = self.s.m.f32(0);
        let size = ray.direction.map(|d| self.unary(6, d));
        let xy = self.s.m.cmp(c, pred::OGE, size[0], size[1]);
        let xz = self.s.m.cmp(c, pred::OGE, size[0], size[2]);
        let yz = self.s.m.cmp(c, pred::OGE, size[1], size[2]);
        let z0 = self.s.m.bin(c, Bin::And, xy, xz);
        let on = self.s.m.bool(true);
        let not_xy = self.s.m.bin(c, Bin::Xor, xy, on);
        let z1 = self.s.m.bin(c, Bin::And, not_xy, yz);
        // Component (kz + n) % 3 of `q`.
        let pick = |l: &mut Self, q: [V; 3], n: usize| {
            let rest = l.s.m.select(c, z1, q[(1 + n) % 3], q[(2 + n) % 3]);
            l.s.m.select(c, z0, q[n % 3], rest)
        };
        let dz = pick(self, ray.direction, 0);
        let backwards = self.s.m.cmp(c, pred::OLT, dz, fzero);
        // (x, y, z) of `q`: the two after the largest axis, swapped for a
        // ray that runs backwards along it.
        let axes = |l: &mut Self, q: [V; 3]| {
            let (x, y) = (pick(l, q, 1), pick(l, q, 2));
            [
                l.s.m.select(c, backwards, y, x),
                l.s.m.select(c, backwards, x, y),
                pick(l, q, 0),
            ]
        };
        let d = axes(self, ray.direction);
        let sz = pick(self, ray.inverse, 0);
        let sx = self.s.m.bin(c, Bin::Mul, d[0], sz);
        let sy = self.s.m.bin(c, Bin::Mul, d[1], sz);
        let mut sheared = Vec::with_capacity(3);
        for r in p {
            let r = axes(self, r);
            let x = self.s.m.bin(c, Bin::Mul, sx, r[2]);
            let x = self.s.m.bin(c, Bin::Sub, r[0], x);
            let y = self.s.m.bin(c, Bin::Mul, sy, r[2]);
            let y = self.s.m.bin(c, Bin::Sub, r[1], y);
            let z = self.s.m.bin(c, Bin::Mul, sz, r[2]);
            sheared.push((x, y, z));
        }
        let [(ax, ay, az), (bx, by, bz), (cx, cy, cz)] = sheared[..] else {
            unreachable!()
        };
        // p * q - r * s.
        let cross = |l: &mut Self, p: V, q: V, r: V, s: V| {
            let a = l.s.m.bin(c, Bin::Mul, p, q);
            let b = l.s.m.bin(c, Bin::Mul, r, s);
            l.s.m.bin(c, Bin::Sub, a, b)
        };
        let u = cross(self, cx, by, cy, bx);
        let v = cross(self, ax, cy, ay, cx);
        let w = cross(self, bx, ay, by, ax);
        let any = |l: &mut Self, p: u8| {
            let a = l.s.m.cmp(c, p, u, fzero);
            let b = l.s.m.cmp(c, p, v, fzero);
            let d = l.s.m.cmp(c, p, w, fzero);
            let a = l.s.m.bin(c, Bin::Or, a, b);
            l.s.m.bin(c, Bin::Or, a, d)
        };
        let behind = any(self, pred::OLT);
        let before = any(self, pred::OGT);
        let outside = self.s.m.bin(c, Bin::And, behind, before);
        let inside = self.s.m.bin(c, Bin::Xor, outside, on);
        let det = self.s.m.bin(c, Bin::Add, v, w);
        let det = self.s.m.bin(c, Bin::Add, u, det);
        let t = self.s.m.bin(c, Bin::Mul, u, az);
        let t2 = self.s.m.bin(c, Bin::Mul, v, bz);
        let t = self.s.m.bin(c, Bin::Add, t, t2);
        let t2 = self.s.m.bin(c, Bin::Mul, w, cz);
        let t = self.s.m.bin(c, Bin::Add, t, t2);
        // The distance is not negative: the numerator has the
        // denominator's sign (or is 0). Ordered compares: a denominator
        // of 0 or a NaN is a miss.
        let front = self.s.m.cmp(c, pred::OGT, det, fzero);
        let front_ahead = self.s.m.cmp(c, pred::OGE, t, fzero);
        let front = self.s.m.bin(c, Bin::And, front, front_ahead);
        let back = self.s.m.cmp(c, pred::OLT, det, fzero);
        let back_ahead = self.s.m.cmp(c, pred::OLE, t, fzero);
        let back = self.s.m.bin(c, Bin::And, back, back_ahead);
        let ahead = self.s.m.bin(c, Bin::Or, front, back);
        let hit = self.s.m.bin(c, Bin::And, inside, ahead);
        let miss = bvh::MISS.map(|f| self.s.m.f32(f.to_bits()));
        let out = [t, det, v, w];
        std::array::from_fn(|n| {
            let f = self.s.m.select(c, hit, out[n], miss[n]);
            self.as_int(f)
        })
    }
}
