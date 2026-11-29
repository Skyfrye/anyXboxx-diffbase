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
use crate::emit::{RT_HITS_BASE, RT_HITS_COUNTER, RT_HITS_FIRST_SLOT, RT_HITS_SLOTS, RT_HITS_STEPS, RT_HITS_TLAS_MARK, RT_HITS_TRACES, SLOT_RT_HITS, SLOT_TLAS, SLOT_TLASES};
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
/// `VICTORY_BVH_MISS=1`: the emulated node test misses every node without
/// reading it. While the title's structure builder is off its structures are
/// never built, and a walk of what lies in their memory brings back false hits
/// that the screen-probe and reflection programs turn into light: purple
/// plants, white specks indoors. Never while the title's own builder runs
/// (`VICTORY_BVH_BUILDER=1`), whose structures are real. Programs lowered to
/// hardware ray queries ([`hardware_rt_trace`]) are not affected. Ported from
/// trustno1-coder/VIctory-NVIDIA 0721b910b (from rorodev6's
/// victory-nvidia-megafork).
pub fn bvh_miss() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_BVH_MISS").is_some_and(|v| v == "1")
            && !std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1")
    })
}

pub fn ray_query_switches() -> bool {
    #[cfg(test)]
    if FORCE_SWITCHES.get() {
        return true;
    }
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
    /// The closest-hit lowering's walk sites so far on this thread: each
    /// site's number goes into its ray key, so two walks of one program that
    /// trace the same ray in the same TLAS (a GI program's first walk and its
    /// back-face walk) never take each other's last hit as their own.
    static HIT_SITE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The hardware traces a lane may make in one invocation in the closest-hit
/// lowering: `VICTORY_RT_CORES_HIT_TRACES` (diagnostics: 0 traces nothing),
/// else [`RT_HITS_TRACES`].
/// Diagnostics (`VICTORY_RT_CORES_HIT_DISCARD=1`): the closest-hit lowering
/// traces on the hardware as usual but reports every trace as a miss, to tell
/// a card hang in the traversal itself from one in what the title does with a hit.
pub fn hit_discard() -> bool {
    std::env::var_os("VICTORY_RT_CORES_HIT_DISCARD").is_some_and(|v| v == "1")
}

/// Diagnostics: `VICTORY_RT_CORES_HIT_FIRST=1` makes the closest-hit traces
/// end at the first hit (as the shadow traces); `VICTORY_RT_CORES_HIT_TMAX=<f>`
/// caps their length. Both in the cache key ([`hit_diag_key`]).
pub fn hit_first() -> bool {
    std::env::var_os("VICTORY_RT_CORES_HIT_FIRST").is_some_and(|v| v == "1")
}

pub fn hit_tmax() -> Option<f32> {
    std::env::var("VICTORY_RT_CORES_HIT_TMAX").ok().and_then(|v| v.parse().ok())
}

/// How the closest-hit traces take geometry that is not opaque
/// (`VICTORY_RT_CORES_HIT_CULL_ALPHA`, 1 by default):
/// - `2` (opt-in): as the console does. The hardware hands such a hit to
///   the walk as not opaque, the title's own alpha test takes it or turns it
///   down, and a hit turned down is traced on past (glass, leaves, fences).
///   Wrong while pre-built structures are decoded into one geometry in
///   their own primitive order: the title's test reads another geometry's
///   material. With it a black blot spread over walls in Mandy's save
///   (runs bz-2917860f and bz-alpha1, 2026-11-29).
/// - `1` (default): passed by (missing from reflections and indirect light;
///   light comes in through them).
/// - `0`: taken whole as opaque (a leaf card's cut-out parts shaded black).
pub fn hit_alpha() -> u8 {
    match std::env::var("VICTORY_RT_CORES_HIT_CULL_ALPHA").as_deref() {
        Ok("0") => 0,
        Ok("2") => 2,
        _ => 1,
    }
}

/// Whether the closest-hit traces pass by geometry that is not opaque
/// ([`hit_alpha`] 1).
pub fn hit_cull_alpha() -> bool {
    hit_alpha() == 1
}

/// Whether the host writes the closest-hit lowering's TLAS headers
/// (`VICTORY_RT_CORES_HIT=1`): the shadow traces then read which binding a
/// walk's structure is traced in from them too.
pub fn hit_headers() -> bool {
    #[cfg(test)]
    if FORCE_SWITCHES.get() {
        return FORCE_HEADERS.get();
    }
    std::env::var_os("VICTORY_RT_CORES_HIT").is_some_and(|v| v == "1")
}

/// The face the closest-hit walk is told a hit is on
/// (`VICTORY_RT_CORES_HIT_FACE`): 1 `front` (default), 0 `hw` the hardware's,
/// 2 `back`, 3 `flip` (diagnostics).
///
/// Every hit a front face by default: with the hardware's face, dark blots
/// sat on walls and curbs in Mandy's walk, gone with `front` and worse with
/// `flip` (runs wk56, wf58, wl58, 2026-11-29). The title's GI takes a back
/// face as a probe inside geometry and darkens it; whether a surface is
/// two-sided it reads per geometry, and pre-built structures are decoded
/// into one geometry, so that lookup is another surface's.
pub fn hit_face() -> u8 {
    match std::env::var("VICTORY_RT_CORES_HIT_FACE").as_deref() {
        Ok("hw") => 0,
        Ok("front") => 1,
        Ok("back") => 2,
        Ok("flip") => 3,
        // `mixed` (opt-in): the hardware's face for the
        // structures the title builds, front for the pre-built ones it
        // unpacked (decoded into one geometry: the title's two-sided lookup
        // by geometry is another surface's there). With `front` for all a
        // dark blot stayed on the dock's door; with `hw` for all it went
        // and 39% of still frames blinked (pg76, pi76, 2026-11-29). Mixed: the
        // device was removed at the dock twice (pj79, pj80): opt-in.
        // With each walk site's own key the hardware's face clears the door's
        // blot (rec-dock3) but still blinks 25-28% of still frames, the whole
        // picture darkening at times (pw93, pw94); front stays at 2% (pf95).
        // Mixed (default with real normals, 2026-11-29 afternoon): the door
        // clean AND 2% (pm96, rec-dock5); its earlier crashes (pj79/pj80) were
        // the pool's early retire and the driver state of that morning.
        _ if hit_normals() => 4,
        _ => 1,
    }
}

/// Whether the closest-hit lowering gives the walk the hit triangle's real
/// plane (`VICTORY_RT_CORES_HIT_NORMALS`, on unless `=0`): the three vertices
/// it writes lie in the plane of the host BLAS's triangle (its normal from
/// the host's pool, [`SLOT_RT_NORMALS`]), turned to the face the walk is told
/// ([`hit_face`]), instead of facing the ray. Facing the ray, the program's
/// geometric normal at every hit was the ray turned round: the screen probes
/// read their light along it, behind the surface, and left dark blots on
/// walls and doors (runs pc72 and pe74, 2026-11-29). Without a normal for a
/// hit (no block in the pool) the vertices face the ray, as before.
///
/// [`SLOT_RT_NORMALS`]: crate::emit::SLOT_RT_NORMALS
pub fn hit_normals() -> bool {
    #[cfg(test)]
    if FORCE_SWITCHES.get() {
        return FORCE_NORMALS.get();
    }
    std::env::var_os("VICTORY_RT_CORES_HIT_NORMALS").is_none_or(|v| v != "0")
}

/// A triangle normal (any length) packed for the pool of
/// [`SLOT_RT_NORMALS`](crate::emit::SLOT_RT_NORMALS): octahedral, x in the
/// low 16 bits and y in the high, each a signed 16-bit fraction of 32767.
/// 0 means none (a degenerate, not finite or inactive triangle); the one
/// direction that would pack to 0, `+z`, packs to 1 (1/32767 off).
pub fn pack_normal(n: [f32; 3]) -> u32 {
    let s = n[0].abs() + n[1].abs() + n[2].abs();
    if !s.is_finite() || s < 1e-30 {
        return 0;
    }
    let (mut x, mut y, z) = (n[0] / s, n[1] / s, n[2] / s);
    if z < 0.0 {
        let (ox, oy) = (x, y);
        x = (1.0 - oy.abs()).copysign(ox);
        y = (1.0 - ox.abs()).copysign(oy);
    }
    let q = |c: f32| (c * 32767.0).round().clamp(-32767.0, 32767.0) as i16 as u16 as u32;
    match q(x) | q(y) << 16 {
        0 => 1,
        w => w,
    }
}

/// [`pack_normal`] undone as the closest-hit lowering does: the direction,
/// its components' magnitudes summing to 1; `None` for 0.
pub fn unpack_normal(w: u32) -> Option<[f32; 3]> {
    if w == 0 {
        return None;
    }
    let x = f32::from(w as u16 as i16) * (1.0 / 32767.0);
    let y = f32::from((w >> 16) as u16 as i16) * (1.0 / 32767.0);
    let z = 1.0 - x.abs() - y.abs();
    if z < 0.0 {
        return Some([(1.0 - y.abs()).copysign(x), (1.0 - x.abs()).copysign(y), z]);
    }
    Some([x, y, z])
}

/// The diagnostics switches of the closest-hit lowering, for the cache key.
pub fn hit_diag_key() -> Vec<u8> {
    let mut k = vec![u8::from(hit_discard()), u8::from(hit_first()), hit_alpha(), hit_face(), u8::from(hit_normals())];
    k.extend_from_slice(&hit_tmax().unwrap_or(-1.0).to_le_bytes());
    k
}

pub fn hit_traces() -> u32 {
    std::env::var("VICTORY_RT_CORES_HIT_TRACES").ok().and_then(|v| v.parse().ok()).unwrap_or(RT_HITS_TRACES)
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
    /// The tests' stand-in for the switches ([`ray_query_switches`]), on
    /// this thread only (an environment variable would reach the other
    /// tests' threads).
    pub(in crate::emit) static FORCE_SWITCHES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// With [`FORCE_SWITCHES`]: the tests' stand-in for [`hit_headers`].
    pub(in crate::emit) static FORCE_HEADERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// With [`FORCE_SWITCHES`]: the tests' stand-in for [`hit_normals`].
    pub(in crate::emit) static FORCE_NORMALS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
            RayQueryMode::ShadowsOnly => return self.bvh_hardware_rt(inst, dst, pointer, pointer_high, &ray, guard),
            RayQueryMode::ClosestHit => {
                if let Some(high) = pointer_high {
                    return self.bvh_hardware_rt_closest_hit(inst, dst, pointer, high, &ray, guard);
                }
                // (The 32-bit form keeps the emulated test.)
            }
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
        // With `VICTORY_BVH_MISS=1` every node is missed without being read:
        // a box returns no child and a triangle the triangle miss, so a walk
        // ends at its first node.
        let boxes = if bvh_miss() { [self.s.m.i32(bvh::NONE); 4] } else { self.bvh_boxes(at, kind, &ray, sort) };
        let box_end = self.cur;
        self.s.m.terminate(box_end, Term::Br(join));
        self.cur = triangle_block;
        let triangle = if bvh_miss() { bvh::MISS.map(|f| self.s.m.i32(f.to_bits())) } else { self.bvh_triangle(at, kind, &ray) };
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
    /// `image_bvh64_intersect_ray` (`VICTORY_RT_CORES_TRACE=1`): the shadow
    /// traces, which ask only whether something is hit.
    ///
    /// - **A box node** (`(pointer & 6) == 4`, the root the walk starts at):
    ///   one hardware trace of the ray from 0. On a hit it is kept in the
    ///   lane's variables and three synthetic triangle pointers are returned
    ///   (`0xFFFF_FFF8`, `..F0`, `..E8`, kind 0); on a miss four
    ///   `0xFFFF_FFFF`, so the walk ends.
    /// - **A triangle node**: the hit kept, `[t, 1.0, u, v]`. A second or
    ///   third one tested (the walk turned the one before down: nearer than
    ///   its `TMin`, the surface the ray leaves) is the next hit along the
    ///   ray, traced from just past the last; none while the ray's extent
    ///   ends before that (the walk took the hit).
    ///
    /// The trace is in the TLAS the walk is of: with the closest-hit
    /// lowering's headers ([`hit_headers`]) the binding the root's header
    /// names (`SLOT_TLASES`), else the largest (`SLOT_TLAS`). It was the
    /// largest for every walk, from 0 at every test (the box and the
    /// triangle each traced), and a hit turned down ended the ray lit.
    fn bvh_hardware_rt(
        &mut self,
        inst: &Inst,
        dst: u8,
        pointer: V,
        pointer_high: Option<V>,
        ray: &Ray,
        guard: Option<V>,
    ) -> Result<(), Why> {
        let by_header = pointer_high.filter(|_| hit_headers());
        let mut handles: Vec<V> = Vec::new();
        if by_header.is_some() {
            handles.extend(SLOT_TLASES.map(|slot| self.s.root_rtas_handle(slot)));
        }
        handles.push(self.s.root_rtas_handle(SLOT_TLAS));
        let largest = (handles.len() - 1) as u32;
        let zero = self.s.m.i32(0);
        // The header of the structure the box would be the root of, as the
        // closest-hit lowering looks it up (before the branches).
        let header = by_header.map(|high| {
            let c = self.cur;
            let (k3c, k7c, k29c, k64c) = (self.s.m.i32(3), self.s.m.i32(!7), self.s.m.i32(29), self.s.m.i32(64));
            let node_lo = self.s.m.bin(c, Bin::And, pointer, k7c);
            let node_lo = self.s.m.bin(c, Bin::Shl, node_lo, k3c);
            let carry = self.s.m.bin(c, Bin::LShr, pointer, k29c);
            let node_hi = self.s.m.bin(c, Bin::Shl, high, k3c);
            let node_hi = self.s.m.bin(c, Bin::Or, node_hi, carry);
            let header_lo = self.s.m.bin(c, Bin::Sub, node_lo, k64c);
            self.bvh_memory(header_lo, node_hi, guard)
        });
        let gate = self.begin_guarded(guard);
        let head = self.cur;

        let i32t = self.s.t.i32;
        let f32t = self.s.t.f32;
        let k0 = self.s.m.i32(0);
        let k1 = self.s.m.i32(1);
        let k4 = self.s.m.i32(4);
        let k6 = self.s.m.i32(6);
        let k7 = self.s.m.i32(7);
        let mask = self.s.m.i32(u32::from(RAY_QUERY_MASK.get()));
        let f0 = self.s.m.f32(0.0f32.to_bits());
        let f1_bits = self.s.m.i32(1.0f32.to_bits());
        let invalid = self.s.m.i32(0xffff_ffff);
        let synth = [0xffff_fff8u32, 0xffff_fff0, 0xffff_ffe8].map(|p| self.s.m.i32(p));
        let miss = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));
        let largest_k = self.s.m.i32(largest);

        // The lane's hit kept between the tests of one ray.
        let pending_var = self.s.m.private_global("rt_shadow_pending", k0);
        let t_var = self.s.m.private_global("rt_shadow_t", k0);
        let u_var = self.s.m.private_global("rt_shadow_u", k0);
        let v_var = self.s.m.private_global("rt_shadow_v", k0);
        let bind_var = self.s.m.private_global("rt_shadow_binding", largest_k);

        let kind = self.s.m.bin(head, Bin::And, pointer, k7);
        let pair = self.s.m.bin(head, Bin::And, pointer, k6);
        let is_box = self.s.m.cmp(head, pred::EQ, pair, k4);
        let is_tri = self.s.m.cmp(head, pred::IULT, kind, k4);
        // A ray D3D12 defines a trace for (the console's walk just misses
        // any other): origin and direction finite, a direction, an extent
        // above 0 and finite.
        let inf = self.s.m.f32(f32::INFINITY.to_bits());
        let mut fine = self.s.m.cmp(head, pred::OGT, ray.extent, f0);
        let bounded = self.s.m.cmp(head, pred::OLT, ray.extent, inf);
        fine = self.s.m.bin(head, Bin::And, fine, bounded);
        let mut length = f0;
        self.cur = head;
        for (n, &x) in ray.origin.iter().chain(ray.direction.iter()).enumerate() {
            let size = self.unary(6, x);
            let finite = self.s.m.cmp(head, pred::OLT, size, inf);
            fine = self.s.m.bin(head, Bin::And, fine, finite);
            if n >= 3 {
                length = self.s.m.bin(head, Bin::Add, length, size);
            }
        }
        let some = self.s.m.cmp(head, pred::OGT, length, f0);
        let fine = self.s.m.bin(head, Bin::And, fine, some);

        let box_blk = self.s.m.new_block();
        let not_box = self.s.m.new_block();
        let tri_blk = self.s.m.new_block();
        let join = self.s.m.new_block();
        self.s.m.terminate(head, Term::CondBr(is_box, box_blk, not_box));
        self.s.m.terminate(not_box, Term::CondBr(is_tri, tri_blk, join));
        let mut outs: Vec<(usize, [V; 4])> = vec![(not_box, miss)];

        // The box: the binding of its structure, and the ray's first hit.
        self.cur = box_blk;
        let binding = match header {
            Some((handle, byte, _)) => {
                let words = self.bvh_node_words(NodeAt::Buffer { handle, byte }, None, 0, 16);
                let c = self.cur;
                let mark = self.s.m.i32(RT_HITS_TLAS_MARK);
                let marked = self.s.m.cmp(c, pred::EQ, words[2], mark);
                let named = self.s.m.bin(c, Bin::Sub, words[5], k1);
                let bindings = self.s.m.i32(SLOT_TLASES.len() as u32);
                let bound = self.s.m.cmp(c, pred::IULT, named, bindings);
                let ours = self.s.m.bin(c, Bin::And, marked, bound);
                self.s.m.select(c, ours, named, largest_k)
            }
            None => largest_k,
        };
        let box_end = self.cur;
        self.s.m.store(box_end, bind_var, binding);
        self.s.m.store(box_end, pending_var, k0);
        let box_trace = self.s.m.new_block();
        self.s.m.terminate(box_end, Term::CondBr(fine, box_trace, join));
        outs.push((box_end, [invalid; 4]));
        let (after, hit, found) = self.shadow_trace(box_trace, &handles, binding, mask, ray, f0);
        let pending = self.s.m.select(after, hit, k1, k0);
        self.s.m.store(after, pending_var, pending);
        self.s.m.store(after, t_var, found[0]);
        self.s.m.store(after, u_var, found[1]);
        self.s.m.store(after, v_var, found[2]);
        let children: [V; 4] = std::array::from_fn(|n| match synth.get(n) {
            Some(&p) => self.s.m.select(after, hit, p, invalid),
            None => invalid,
        });
        self.s.m.terminate(after, Term::Br(join));
        outs.push((after, children));

        // A triangle: the hit kept, or the next one along the ray.
        let was_pending = self.s.m.load(tri_blk, pending_var);
        let kept = [t_var, u_var, v_var].map(|var| self.s.m.load(tri_blk, var));
        self.s.m.store(tri_blk, pending_var, k0);
        let is_pending = self.s.m.cmp(tri_blk, pred::EQ, was_pending, k1);
        let more = self.s.m.new_block();
        self.s.m.terminate(tri_blk, Term::CondBr(is_pending, join, more));
        outs.push((tri_blk, [kept[0], f1_bits, kept[1], kept[2]]));
        // (Past the last by 1/4096 of the distance and 0.1 mm: the layers of
        // one surface.)
        let last = self.s.m.cast(more, Cast::Bitcast, kept[0], f32t);
        let grow = self.s.m.f32((1.0f32 + 1.0 / 4096.0).to_bits());
        let nudge = self.s.m.f32(1.0e-4f32.to_bits());
        let past = self.s.m.bin(more, Bin::Mul, last, grow);
        let past = self.s.m.bin(more, Bin::Add, past, nudge);
        let left = self.s.m.cmp(more, pred::OLT, past, ray.extent);
        let can = self.s.m.bin(more, Bin::And, left, fine);
        let again = self.s.m.load(more, bind_var);
        let more_trace = self.s.m.new_block();
        self.s.m.terminate(more, Term::CondBr(can, more_trace, join));
        outs.push((more, miss));
        let (after2, hit2, found2) = self.shadow_trace(more_trace, &handles, again, mask, ray, past);
        let next_t = self.s.m.select(after2, hit2, found2[0], kept[0]);
        self.s.m.store(after2, t_var, next_t);
        let tri_hit = [found2[0], f1_bits, found2[1], found2[2]];
        let tri_out: [V; 4] = std::array::from_fn(|n| self.s.m.select(after2, hit2, tri_hit[n], miss[n]));
        self.s.m.terminate(after2, Term::Br(join));
        outs.push((after2, tri_out));

        self.cur = join;
        let mut results = Vec::with_capacity(4);
        for n in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(phi, outs.iter().map(|(blk, v)| (v[n], *blk)).collect());
            results.push((phi, zero));
        }
        let results = self.end_guarded(gate, &results);
        for (k, &r) in results.iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, guard);
        }
        Ok(())
    }

    /// One hardware trace of `ray` from `t_min`, begun in `from`, in the TLAS
    /// of `handles` that `binding` picks (the last: any other value). The
    /// block it ends in, whether it hit, and the hit's `[t, u, v]` as bits.
    fn shadow_trace(
        &mut self,
        from: usize,
        handles: &[V],
        binding: V,
        mask: V,
        ray: &Ray,
        t_min: V,
    ) -> (usize, V, [V; 3]) {
        let i32t = self.s.t.i32;
        let k0 = self.s.m.i32(0);
        let k1 = self.s.m.i32(1);
        let q = self.s.allocate_ray_query(from, ray_flags::FORCE_OPAQUE | ray_flags::SKIP_PROCEDURAL_PRIMITIVES);
        let loop_hdr = self.s.m.new_block();
        let after = self.s.m.new_block();
        let traced: Vec<usize> = handles.iter().map(|_| self.s.m.new_block()).collect();
        let mut at = from;
        for n in 0..traced.len() {
            if n + 1 == traced.len() {
                self.s.m.terminate(at, Term::Br(traced[n]));
            } else {
                let kn = self.s.m.i32(n as u32);
                let is_n = self.s.m.cmp(at, pred::EQ, binding, kn);
                let next = self.s.m.new_block();
                self.s.m.terminate(at, Term::CondBr(is_n, traced[n], next));
                at = next;
            }
        }
        for (n, &blk) in traced.iter().enumerate() {
            self.s.ray_query_trace_ray_inline(
                blk,
                q,
                handles[n],
                k0,
                mask,
                RayDesc { origin: ray.origin, t_min, direction: ray.direction, t_max: ray.extent },
            );
            self.s.m.terminate(blk, Term::Br(loop_hdr));
        }
        let cont = self.s.ray_query_proceed(loop_hdr, q);
        self.s.m.terminate(loop_hdr, Term::CondBr(cont, loop_hdr, after));
        let status = self.s.ray_query_state_i32(after, rq_op::COMMITTED_STATUS, q);
        let hit = self.s.m.cmp(after, pred::EQ, status, k1);
        let t = self.s.ray_query_state_f32(after, rq_op::COMMITTED_RAY_T, q);
        let u = self.s.ray_query_barycentric(after, q, 0);
        let v = self.s.ray_query_barycentric(after, q, 1);
        let bits = [t, u, v].map(|x| self.s.m.cast(after, Cast::Bitcast, x, i32t));
        (after, hit, bits)
    }

    /// 2-hop closest-hit hardware DXR Tier 1.1 `RayQuery` lowering for
    /// reflections & GI (`RayQueryMode::ClosestHit`, 64-bit form only).
    ///
    /// The title's walk (the console toolchain's ray-query loop) is kept; the
    /// node test is answered so that it visits, after one hardware trace, the
    /// hit's real instance node and then a synthetic triangle node:
    ///
    /// - **A box node outside the window** (the TLAS root the title reads from
    ///   its TLAS header, which the host writes): one `TraceRayInline` against
    ///   `SLOT_TLAS` with the world ray. On a hit it caches the hit in this
    ///   lane's slot of the window ([`RT_HITS_BASE`], `SLOT_RT_HITS`) and returns
    ///   the instance node pointer `(index << 4) + 22` (kind 6, the host's
    ///   instance node `index` at TLAS byte `128 + 128 * index`), whose BLAS root
    ///   pointer and base (written by the host) name the window's node 2.
    /// - **A box node in the window** (that BLAS root): this lane's triangle
    ///   pointer `slot << 3` (kind 0), relative to the window's base.
    /// - **A triangle node in the window**: the cached `[t, ±1, u, v]` (signs as
    ///   the console's denominator: positive for a front face). The walk's
    ///   rejections then run as on the console. It also writes three vertices
    ///   about the hit point, in the object space the operands are in, facing
    ///   the ray and interpolating to the hit point at `(u, v)`: the program
    ///   reads the committed triangle's vertices after the walk for its
    ///   geometric normal (the hardware query has no vertices).
    ///
    /// Whether a pointer lies in the window is told by its whole 64-bit node
    /// address (the operand's low dword holds the structure's base too).
    /// A slot (node) of the window, by lane: dwords 0-8 the vertices, 9-11
    /// the cached `t`, `u`, `v` (sign-flipped for a back face), 12
    /// `geometry << 8 | 1` (opaque), 13 the primitive, 15 the vertex-order byte (`0x09`).
    /// Slots start at [`RT_HITS_FIRST_SLOT`] (1 MiB in): below them the
    /// window stays zero, so its header (node 0) reads as zeros, node 2 is the
    /// BLAS root, and the walk's parent-pointer restart (which reads 4 bytes
    /// per node at `base + 4 * (pointer >> 3)` with a zero header) finds no
    /// parent for any pointer of the window: no restart loops.
    fn bvh_hardware_rt_closest_hit(
        &mut self,
        inst: &Inst,
        dst: u8,
        pointer: V,
        pointer_high: V,
        ray: &Ray,
        guard: Option<V>,
    ) -> Result<(), Why> {
        // The host TLAS of each binding: a walk is traced in the one its
        // header names.
        let tlases = SLOT_TLASES.map(|slot| self.s.root_rtas_handle(slot));
        let rt_hits = self.s.root_uav_handle(SLOT_RT_HITS);
        let zero = self.s.m.i32(0);
        // The header of the structure a box node outside the window would be
        // the root of (node address - 64; a TLAS is 256-byte aligned, so it
        // lies in the root's page): one look in title memory's directory,
        // before the branches, as the emulated test does.
        let c = self.cur;
        let (k3c, k7c, k29c, k64c) = (self.s.m.i32(3), self.s.m.i32(!7), self.s.m.i32(29), self.s.m.i32(64));
        let node_lo = self.s.m.bin(c, Bin::And, pointer, k7c);
        let node_lo = self.s.m.bin(c, Bin::Shl, node_lo, k3c);
        let carry = self.s.m.bin(c, Bin::LShr, pointer, k29c);
        let node_hi = self.s.m.bin(c, Bin::Shl, pointer_high, k3c);
        let node_hi = self.s.m.bin(c, Bin::Or, node_hi, carry);
        let header_lo = self.s.m.bin(c, Bin::Sub, node_lo, k64c);
        let header = self.bvh_memory(header_lo, node_hi, guard);
        let gate = self.begin_guarded(guard);
        let head = self.cur;

        let i32t = self.s.t.i32;
        let void = self.s.t.void;
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let (k0, k1, k3, k4, k6, k7, k8) = (k(self, 0), k(self, 1), k(self, 3), k(self, 4), k(self, 6), k(self, 7), k(self, 8));
        let (k22, k29) = (k(self, 22), k(self, 29));
        let sign_bit = k(self, 0x8000_0000);
        let f1_bits = k(self, 1.0f32.to_bits());
        let vertex_order = k(self, 0x09);
        let invalid = k(self, 0xffff_ffff);
        let miss = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));
        let undef_i32 = self.s.m.undef(i32t);
        let align4 = k(self, 4);
        let mask_xyzw = self.s.m.i8(0xf);
        let mask_xyz = self.s.m.i8(0x7);
        let mask_x = self.s.m.i8(0x1);

        // This lane's slot: handed out by a counter at each hardware trace
        // ([`RT_HITS_COUNTER`]), kept for the invocation in a variable of its
        // own. (It was the thread's position, `x + 2048 y` wrapped at the
        // window's size: lanes 120 rows apart, columns past 2048, and two
        // trace dispatches running at once shared slots, so a lane read
        // another lane's hit after its walk: hits of other places, a new
        // pattern every frame.) A slot is handed out again only after all
        // the window's others: far more than the lanes in flight on a card.
        let slot_var = self.s.m.private_global("rt_hits_slot", k0);
        let held = self.s.m.load(head, slot_var);
        let first_slot = k(self, RT_HITS_FIRST_SLOT + 1);
        // (None yet, as a walk that never traced: a slot no lane is given.)
        let none_yet = self.s.m.cmp(head, pred::EQ, held, k0);
        let counter_slot = k(self, RT_HITS_FIRST_SLOT);
        let slot = self.s.m.select(head, none_yet, counter_slot, held);
        let slot_byte = self.s.m.bin(head, Bin::Shl, slot, k6);
        let at_from = |l: &mut Self, b: usize, base: V, n: u32| {
            let n = l.s.m.i32(n);
            l.s.m.bin(b, Bin::Add, base, n)
        };
        let at = |l: &mut Self, b: usize, n: u32| at_from(l, b, slot_byte, n);

        // The pointer's node (`pointer >> 3`, 64-bit) and whether it lies in the window.
        let lo = self.s.m.bin(head, Bin::LShr, pointer, k3);
        let hi_bits = self.s.m.bin(head, Bin::Shl, pointer_high, k29);
        let node_lo = self.s.m.bin(head, Bin::Or, lo, hi_bits);
        let node_hi = self.s.m.bin(head, Bin::LShr, pointer_high, k3);
        let window_node = k(self, (RT_HITS_BASE >> 6) as u32);
        let rel = self.s.m.bin(head, Bin::Sub, node_lo, window_node);
        let slots = k(self, RT_HITS_SLOTS);
        let below = self.s.m.cmp(head, pred::IULT, rel, slots);
        let high_zero = self.s.m.cmp(head, pred::EQ, node_hi, k0);
        let in_window = self.s.m.bin(head, Bin::And, below, high_zero);

        let kind = self.s.m.bin(head, Bin::And, pointer, k7);
        let pair = self.s.m.bin(head, Bin::And, pointer, k6);
        let is_box = self.s.m.cmp(head, pred::EQ, pair, k4);
        let is_tri = self.s.m.cmp(head, pred::IULT, kind, k4);

        let win_blk = self.s.m.new_block();
        let win_leaf = self.s.m.new_block();
        let out_blk = self.s.m.new_block();
        let check_blk = self.s.m.new_block();
        let tlas_blk = self.s.m.new_block();
        let loop_hdr = self.s.m.new_block();
        let after_trace = self.s.m.new_block();
        let store_hit = self.s.m.new_block();
        let root_blk = self.s.m.new_block();
        let tri_blk = self.s.m.new_block();
        let join = self.s.m.new_block();

        // Every lane's node tests of this lowering, counted in a variable of
        // its own for the whole invocation: past `RT_HITS_STEPS` the tests
        // answer "nothing" (no child, no hit) and trace no more, so no walk of
        // the title's can go on for ever on what the lowering hands it.
        let steps_var = self.s.m.private_global("rt_hits_steps", k0);
        let steps = self.s.m.load(head, steps_var);
        let steps1 = self.s.m.bin(head, Bin::Add, steps, k1);
        self.s.m.store(head, steps_var, steps1);
        let cap = k(self, RT_HITS_STEPS);
        let within = self.s.m.cmp(head, pred::IULT, steps, cap);
        // Spent: a box has no children, a triangle is missed.
        let spent_out: [V; 4] = std::array::from_fn(|n| self.s.m.select(head, is_box, invalid, miss[n]));
        let spent = self.s.m.new_block();
        let go = self.s.m.new_block();
        self.s.m.terminate(head, Term::CondBr(within, go, spent));
        self.s.m.terminate(spent, Term::Br(join));
        self.s.m.terminate(go, Term::CondBr(in_window, win_blk, out_blk));
        self.s.m.terminate(win_blk, Term::CondBr(is_box, root_blk, win_leaf));
        self.s.m.terminate(win_leaf, Term::CondBr(is_tri, tri_blk, join));
        self.s.m.terminate(out_blk, Term::CondBr(is_box, check_blk, join));

        // 0) Only the root of a TLAS whose header the host wrote, naming a
        // binding, is traced; any other box outside the window is passed by.
        self.cur = check_blk;
        let (handle, byte, _) = header;
        let words = self.bvh_node_words(NodeAt::Buffer { handle, byte }, None, 0, 16);
        let check_end = self.cur;
        let mark = k(self, RT_HITS_TLAS_MARK);
        let root = k(self, 0x0d);
        let marked = self.s.m.cmp(check_end, pred::EQ, words[2], mark);
        let binding = self.s.m.bin(check_end, Bin::Sub, words[5], k1);
        let bindings = k(self, SLOT_TLASES.len() as u32);
        let bound = self.s.m.cmp(check_end, pred::IULT, binding, bindings);
        let rooted = self.s.m.cmp(check_end, pred::EQ, words[12], root);
        let ours = self.s.m.bin(check_end, Bin::And, marked, bound);
        let ours = self.s.m.bin(check_end, Bin::And, ours, rooted);
        // And a ray D3D12 defines a trace for: origin and direction finite,
        // a direction, an extent above 0 and finite (a NaN or negative
        // `TMax` is undefined; the console's walk just misses such a ray).
        self.cur = check_end;
        let inf = self.s.m.f32(f32::INFINITY.to_bits());
        let fzero = self.s.m.f32(0.0f32.to_bits());
        let mut fine = ours;
        let mut length = fzero;
        for (n, &x) in ray.origin.iter().chain(ray.direction.iter()).enumerate() {
            let size = self.unary(6, x);
            let finite = self.s.m.cmp(check_end, pred::OLT, size, inf);
            fine = self.s.m.bin(check_end, Bin::And, fine, finite);
            if n >= 3 {
                length = self.s.m.bin(check_end, Bin::Add, length, size);
            }
        }
        let some = self.s.m.cmp(check_end, pred::OGT, length, fzero);
        let ahead = self.s.m.cmp(check_end, pred::OGT, ray.extent, fzero);
        let bounded = self.s.m.cmp(check_end, pred::OLT, ray.extent, inf);
        for c in [some, ahead, bounded] {
            fine = self.s.m.bin(check_end, Bin::And, fine, c);
        }
        // And at most `RT_HITS_TRACES` hardware traces a lane, an invocation.
        let traces_var = self.s.m.private_global("rt_hits_traces", k0);
        let traces = self.s.m.load(check_end, traces_var);
        let traces_cap = k(self, hit_traces());
        let left = self.s.m.cmp(check_end, pred::IULT, traces, traces_cap);
        let fine = self.s.m.bin(check_end, Bin::And, fine, left);
        let traces1 = self.s.m.bin(check_end, Bin::Add, traces, k1);
        let traces_next = self.s.m.select(check_end, fine, traces1, traces);
        self.s.m.store(check_end, traces_var, traces_next);
        let ours = fine;
        let count = words[3];
        self.s.m.terminate(check_end, Term::CondBr(ours, tlas_blk, join));

        // 1) The TLAS: one hardware trace with the world ray, into the
        // lane's slot: taken at its first trace and kept for the invocation
        // (its later traces, past turned-down hits and of later walks, write
        // it again: the title reads a walk's triangle before its next walk),
        // so the slots are handed out once a lane, not once a trace.
        let take_blk = self.s.m.new_block();
        let have_blk = self.s.m.new_block();
        let entry_blk = tlas_blk;
        self.s.m.terminate(tlas_blk, Term::CondBr(none_yet, take_blk, have_blk));
        let counter_at = k(self, RT_HITS_COUNTER);
        let add = k(self, 0);
        let taken = self.s.op(take_blk, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[rt_hits, add, counter_at, undef_i32, undef_i32, k1]);
        let spread = k(self, RT_HITS_SLOTS - RT_HITS_FIRST_SLOT - 1);
        let taken_slot = self.s.m.bin(take_blk, Bin::URem, taken, spread);
        let taken_slot = self.s.m.bin(take_blk, Bin::Add, taken_slot, first_slot);
        self.s.m.store(take_blk, slot_var, taken_slot);
        self.s.m.terminate(take_blk, Term::Br(have_blk));
        let tlas_blk = have_blk;
        let new_slot = self.s.m.phi(tlas_blk, i32t);
        self.s.m.set_phi(new_slot, vec![(taken_slot, take_blk), (held, entry_blk)]);
        let new_byte = self.s.m.bin(tlas_blk, Bin::Shl, new_slot, k6);
        let first = if hit_first() { ray_flags::ACCEPT_FIRST_HIT_AND_END_SEARCH } else { 0 };
        let alpha = hit_alpha();
        let opacity = match alpha {
            0 => ray_flags::FORCE_OPAQUE,
            1 => ray_flags::CULL_NON_OPAQUE,
            _ => 0,
        };
        let q = self.s.allocate_ray_query(tlas_blk, opacity | ray_flags::SKIP_PROCEDURAL_PRIMITIVES | first);
        let program_mask = k(self, u32::from(RAY_QUERY_MASK.get()));
        // A hit at the extent itself is one the walk already committed (it
        // takes only `t < extent`): traced to just short of it, a second
        // visit of the root (a restart) finds only a nearer hit or none, so no
        // visit sequence repeats.
        let shy = self.s.m.f32((1.0f32 - 1.0 / 65536.0).to_bits());
        let t_max = self.s.m.bin(tlas_blk, Bin::Mul, ray.extent, shy);
        let t_max = match hit_tmax() {
            Some(cap) => {
                let cap = self.s.m.f32(cap.to_bits());
                let shorter = self.s.m.cmp(tlas_blk, pred::OLT, cap, t_max);
                self.s.m.select(tlas_blk, shorter, cap, t_max)
            }
            None => t_max,
        };
        // Past a hit the walk turned down: a root visited again with the same
        // ray and extent (nothing committed since) traces on from just past
        // that hit, as the console's walk goes on to the next candidate. (It
        // traced from 0 again: the same hit, turned down again, until the
        // step cap made the ray a miss. A GI ray leaving a wall finds the wall
        // at t about 0, which the program's TMin turns down: the ray went out
        // through the wall to the sky.)
        let f32t = self.s.t.f32;
        let ox = self.s.m.cast(tlas_blk, Cast::Bitcast, ray.origin[0], i32t);
        let dy = self.s.m.cast(tlas_blk, Cast::Bitcast, ray.direction[1], i32t);
        let dz = self.s.m.cast(tlas_blk, Cast::Bitcast, ray.direction[2], i32t);
        // (The ray and the walk's binding, not its extent: the walk shrinks
        // the extent to a hit it takes and comes back to the root, which is
        // the same ray going on, not a new one. With the extent in the key
        // that visit traced again from 0, found the nearer surface the walk
        // had turned down, and wrote it over the lane's slot that held the
        // hit the walk took.)
        // (And the walk site: walks 1 and 4 of the probe program, 1 and 7 of
        // the gathers, trace the same ray in the same TLAS; with one key the
        // back-face walk started past the first walk's hit, found the back of
        // a thin railing, and the probe went black, every update.)
        let site = HIT_SITE.with(|c| {
            let n = c.get().wrapping_add(1);
            c.set(n);
            n
        });
        let k_site = k(self, site.wrapping_mul(0x27d4_eb2f) | 1);
        let k_bind = k(self, 0x85eb_ca6b);
        let bind_mix = self.s.m.bin(tlas_blk, Bin::Mul, binding, k_bind);
        let bind_mix = self.s.m.bin(tlas_blk, Bin::Xor, bind_mix, k_site);
        let key = self.s.m.bin(tlas_blk, Bin::Xor, bind_mix, ox);
        let key = self.s.m.bin(tlas_blk, Bin::Xor, key, dy);
        let k_rot = k(self, 0x9e37_79b9);
        let dz = self.s.m.bin(tlas_blk, Bin::Mul, dz, k_rot);
        let key = self.s.m.bin(tlas_blk, Bin::Xor, key, dz);
        let key_var = self.s.m.private_global("rt_hits_key", k0);
        let last_var = self.s.m.private_global("rt_hits_last_t", k0);
        let last_key = self.s.m.load(tlas_blk, key_var);
        let last_t = self.s.m.load(tlas_blk, last_var);
        let again = self.s.m.cmp(tlas_blk, pred::EQ, key, last_key);
        // Past it by a step that clears the layers of one surface (shirt over
        // skin, hair cards): one float step past each would spend the lane's
        // traces on them and end the ray as a miss (sky light on a character
        // in shade). 1/4096 of the distance and 0.1 mm.
        let last_f = self.s.m.cast(tlas_blk, Cast::Bitcast, last_t, f32t);
        let grow = self.s.m.f32((1.0f32 + 1.0 / 4096.0).to_bits());
        let nudge = self.s.m.f32(1.0e-4f32.to_bits());
        let past = self.s.m.bin(tlas_blk, Bin::Mul, last_f, grow);
        let past = self.s.m.bin(tlas_blk, Bin::Add, past, nudge);
        let t_min = self.s.m.select(tlas_blk, again, past, fzero);
        // Past the extent (the walk took the hit it was given, or one
        // nearer): nothing is left to find, and nothing is traced.
        let over = self.s.m.cmp(tlas_blk, pred::OGE, t_min, t_max);
        // The not-opaque hit taken last (its `t`): none yet.
        let cand_var = self.s.m.private_global("rt_hits_cand_t", k0);
        let none_t = k(self, (-1.0f32).to_bits());
        self.s.m.store(tlas_blk, cand_var, none_t);
        // The instance the walk went into last, of this ray.
        let inst_var = self.s.m.private_global("rt_hits_inst", invalid);
        let before = self.s.m.load(tlas_blk, inst_var);
        let before = self.s.m.select(tlas_blk, again, before, invalid);
        self.s.m.store(tlas_blk, inst_var, before);
        // A new ray: nothing turned down yet.
        self.s.m.store(tlas_blk, key_var, key);
        let kept_t = self.s.m.select(tlas_blk, again, last_t, k0);
        self.s.m.store(tlas_blk, last_var, kept_t);
        // One trace a binding; the walk's binding picks it (the same for
        // every lane of a walk of one top level).
        let traced: Vec<usize> = (0..SLOT_TLASES.len()).map(|_| self.s.m.new_block()).collect();
        let done_blk = self.s.m.new_block();
        let trace_start = self.s.m.new_block();
        self.s.m.terminate(tlas_blk, Term::CondBr(over, done_blk, trace_start));
        // (The root's one child is the instance the walk came back from:
        // it finds it and has no next.)
        self.s.m.terminate(done_blk, Term::Br(join));
        let mut at_blk = trace_start;
        for n in 0..traced.len() {
            if n + 1 == traced.len() {
                self.s.m.terminate(at_blk, Term::Br(traced[n]));
            } else {
                let kn = k(self, n as u32);
                let is_n = self.s.m.cmp(at_blk, pred::EQ, binding, kn);
                let next = self.s.m.new_block();
                self.s.m.terminate(at_blk, Term::CondBr(is_n, traced[n], next));
                at_blk = next;
            }
        }
        for (n, &blk) in traced.iter().enumerate() {
            self.s.ray_query_trace_ray_inline(
                blk,
                q,
                tlases[n],
                k0,
                program_mask,
                RayDesc { origin: ray.origin, t_min, direction: ray.direction, t_max },
            );
            self.s.m.terminate(blk, Term::Br(loop_hdr));
        }
        let cont = self.s.ray_query_proceed(loop_hdr, q);
        // A not-opaque candidate (only with `hit_alpha` 2): taken, its `t`
        // noted; a nearer hit found after it replaces it. The walk's own
        // alpha test decides on it.
        let cand_blk = self.s.m.new_block();
        self.s.m.terminate(loop_hdr, Term::CondBr(cont, cand_blk, after_trace));
        let cand_t = self.s.ray_query_state_f32(cand_blk, 199, q);
        let cand_bits = self.s.m.cast(cand_blk, Cast::Bitcast, cand_t, i32t);
        self.s.ray_query_commit_non_opaque(cand_blk, q);
        self.s.m.store(cand_blk, cand_var, cand_bits);
        self.s.m.terminate(cand_blk, Term::Br(loop_hdr));
        let status = self.s.ray_query_state_i32(after_trace, rq_op::COMMITTED_STATUS, q);
        let hit = self.s.m.cmp(after_trace, pred::EQ, status, k1);
        let hit = if hit_discard() { self.s.m.cmp(after_trace, pred::EQ, k0, k1) } else { hit };
        self.s.m.terminate(after_trace, Term::CondBr(hit, store_hit, join));

        // On a hit: cache it in the slot, and name the hit's instance node.
        let b = store_hit;
        let inst_idx = self.s.ray_query_state_i32(b, rq_op::COMMITTED_INSTANCE_INDEX, q);
        let geom_idx = self.s.ray_query_state_i32(b, rq_op::COMMITTED_GEOMETRY_INDEX, q);
        let prim_idx = self.s.ray_query_state_i32(b, rq_op::COMMITTED_PRIMITIVE_INDEX, q);
        let ray_t_f = self.s.ray_query_state_f32(b, rq_op::COMMITTED_RAY_T, q);
        let bary_u_f = self.s.ray_query_barycentric(b, q, 0);
        let bary_v_f = self.s.ray_query_barycentric(b, q, 1);
        let front = self.s.ray_query_state_i1(b, rq_op::COMMITTED_TRIANGLE_FRONT_FACE, q);
        let ray_t_bits = self.s.m.cast(b, Cast::Bitcast, ray_t_f, i32t);
        let bary_u_bits = self.s.m.cast(b, Cast::Bitcast, bary_u_f, i32t);
        let bary_v_bits = self.s.m.cast(b, Cast::Bitcast, bary_v_f, i32t);
        // The hit triangle's normal from the host's pool (0: none) and whether
        // its structure is a pre-built one ([`hit_normals`]), looked up first:
        // the face below depends on it.
        let (b, looked) = if hit_normals() {
            let block = self.s.ray_query_state_i32(b, rq_op::COMMITTED_INSTANCE_CONTRIBUTION_TO_HIT_GROUP_INDEX, q);
            let (end, packed, prebuilt) = self.s.hit_normal_lookup_flagged(b, block, geom_idx, prim_idx);
            (end, Some((packed, prebuilt)))
        } else {
            (b, None)
        };
        let store_hit_end = b;
        // (`VICTORY_RT_CORES_HIT_FACE`: `front` every hit a front face,
        // `back` every hit a back face, `flip` the hardware's turned round;
        // diagnostics of the face the walk is told.)
        let flip = match hit_face() {
            1 => k0,
            2 => sign_bit,
            3 => self.s.m.select(b, front, sign_bit, k0),
            4 => {
                let hw = self.s.m.select(b, front, k0, sign_bit);
                match looked {
                    Some((_, prebuilt)) => {
                        let is_pre = self.s.m.cmp(b, pred::NE, prebuilt, k0);
                        self.s.m.select(b, is_pre, k0, hw)
                    }
                    None => k0,
                }
            }
            _ => self.s.m.select(b, front, k0, sign_bit),
        };
        let t_num = self.s.m.bin(b, Bin::Xor, ray_t_bits, flip);
        let u_num = self.s.m.bin(b, Bin::Xor, bary_u_bits, flip);
        let v_num = self.s.m.bin(b, Bin::Xor, bary_v_bits, flip);
        // Dword 12: the geometry above bit 8, opaque (bit 0): the hardware
        // trace took the hit as opaque, so the walk must not run its
        // alpha test on it (a rejection there has no next hit to go on to).
        // (Not opaque: the committed hit is the candidate taken last.)
        let taken_t = self.s.m.load(b, cand_var);
        let not_opaque = self.s.m.cmp(b, pred::EQ, taken_t, ray_t_bits);
        let opaque_bit = self.s.m.select(b, not_opaque, k0, k1);
        let geom_shifted = self.s.m.bin(b, Bin::Shl, geom_idx, k8);
        let geom_shifted = self.s.m.bin(b, Bin::Or, geom_shifted, opaque_bit);
        // The hit, should the walk turn it down: traced on from past it.
        self.s.m.store(b, last_var, ray_t_bits);
        let o36 = at_from(self, b, new_byte, 36);
        self.s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[rt_hits, o36, undef_i32, t_num, u_num, v_num, geom_shifted, mask_xyzw, align4]);
        let o52 = at_from(self, b, new_byte, 52);
        self.s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[rt_hits, o52, undef_i32, prim_idx, k0, vertex_order, undef_i32, mask_xyz, align4]);
        let inst_shl = self.s.m.bin(b, Bin::Shl, inst_idx, k4);
        let inst_ptr = self.s.m.bin(b, Bin::Add, inst_shl, k22);
        // (An index past the nodes the host wrote: nothing.)
        let known = self.s.m.cmp(b, pred::IULT, inst_idx, count);
        let inst_ptr = self.s.m.select(b, known, inst_ptr, invalid);
        self.s.m.store(b, inst_var, inst_ptr);
        // The root visited again (the walk came back up from `before`): it
        // looks for the child it came from and goes on to the one after it,
        // so `before` first, then the next hit's instance.
        let came_back = self.s.m.cmp(b, pred::NE, before, invalid);
        let child0 = self.s.m.select(b, came_back, before, inst_ptr);
        let child1 = self.s.m.select(b, came_back, inst_ptr, invalid);
        // The hit triangle's normal, from the host's pool (0: none), for the
        // vertices the walk's triangle test writes ([`hit_normals`]). Kept
        // in a variable of the lane's as the slot is: the walk tests the
        // triangle of the last trace.
        let normal_var = self.s.m.private_global("rt_hits_normal", k0);
        if let Some((packed, _)) = looked {
            self.s.m.store(b, normal_var, packed);
        }
        let _ = store_hit_end;
        let store_end = b;
        self.s.m.terminate(store_end, Term::Br(join));

        // 2) The window's BLAS root: this lane's triangle.
        let tri_ptr = self.s.m.bin(root_blk, Bin::Shl, slot, k3);
        self.s.m.terminate(root_blk, Term::Br(join));

        // 3) The window's triangle: the cached hit, and vertices for the normal.
        let b = tri_blk;
        let ret_ty = self.s.m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let o36 = at(self, b, 36);
        let loaded = self.s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, ret_ty, 139, &[rt_hits, o36, undef_i32, mask_xyz, align4]);
        let t_num_l = self.s.m.extract(b, loaded, 0);
        let u_num_l = self.s.m.extract(b, loaded, 1);
        let v_num_l = self.s.m.extract(b, loaded, 2);
        let flip_l = self.s.m.bin(b, Bin::And, t_num_l, sign_bit);
        let den = self.s.m.bin(b, Bin::Or, flip_l, f1_bits);
        let plane = hit_normals().then(|| self.s.m.load(b, normal_var));
        let vertices = self.bvh_facing_vertices(b, ray, t_num_l, u_num_l, v_num_l, flip_l, plane);
        let o0 = slot_byte;
        let o16 = at(self, b, 16);
        let o32 = at(self, b, 32);
        self.s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[rt_hits, o0, undef_i32, vertices[0], vertices[1], vertices[2], vertices[3], mask_xyzw, align4]);
        self.s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[rt_hits, o16, undef_i32, vertices[4], vertices[5], vertices[6], vertices[7], mask_xyzw, align4]);
        self.s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[rt_hits, o32, undef_i32, vertices[8], undef_i32, undef_i32, undef_i32, mask_x, align4]);
        let tri_end = self.cur;
        self.s.m.terminate(tri_end, Term::Br(join));

        self.cur = join;
        let outs: [(usize, [V; 4]); 9] = [
            (done_blk, [before, invalid, invalid, invalid]),
            (store_end, [child0, child1, invalid, invalid]),
            (after_trace, [invalid; 4]),
            (root_blk, [tri_ptr, invalid, invalid, invalid]),
            (tri_end, [t_num_l, den, u_num_l, v_num_l]),
            (win_leaf, miss),
            (out_blk, miss),
            (check_end, [invalid; 4]),
            (spent, spent_out),
        ];
        let mut results = Vec::with_capacity(4);
        for n in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(phi, outs.iter().map(|(blk, v)| (v[n], *blk)).collect());
            results.push((phi, zero));
        }
        let results = self.end_guarded(gate, &results);
        for (n, &r) in results.iter().enumerate() {
            self.write(inst, Reg::V(dst + n as u8), r, guard);
        }
        Ok(())
    }

    /// Three vertices (nine dwords, vertex after vertex) of a small triangle
    /// at the hit point `origin + t * direction` of `ray` (in the operands'
    /// space), whose barycentrics `(u, v)` land on that point and whose
    /// winding gives the node test's denominator the sign `flip` says
    /// (`0`: positive, a front face): the program's normal from them then
    /// faces the ray after its own facing flip. `t`, `u`, `v` are the cached
    /// bits, sign-flipped by `flip`. Emitted into block `b` (left current).
    ///
    /// With `plane`, a packed normal ([`pack_normal`]; 0: none) of the hit
    /// triangle in the operands' object space (the host BLAS's, which the
    /// title's instance node takes the ray into): the triangle lies in that
    /// plane instead, the normal turned to the ray's side (`n . d > 0` as `d`)
    /// so the winding gives the same face as before and the program's normal
    /// is the surface's on the side the walk is told.
    #[allow(clippy::too_many_arguments)]
    fn bvh_facing_vertices(&mut self, b: usize, ray: &Ray, t: V, u: V, v: V, flip: V, plane: Option<V>) -> [V; 9] {
        self.cur = b;
        let f32t = self.s.t.f32;
        let i32t = self.s.t.i32;
        let unflip = |l: &mut Self, x: V| {
            let x = l.s.m.bin(b, Bin::Xor, x, flip);
            l.s.m.cast(b, Cast::Bitcast, x, f32t)
        };
        let (t, u, v) = (unflip(self, t), unflip(self, u), unflip(self, v));
        let o = ray.origin;
        let fmul = |l: &mut Self, x: V, y: V| l.s.m.bin(b, Bin::Mul, x, y);
        // The direction at about unit size (its components' magnitudes
        // summed), (0, 0, 1) when it has none or is not finite: in object
        // space under a large or tiny scale, `d x a` (of size |d|^2) came out
        // zero or infinite, the program's normal from the triangle NaN, and
        // a NaN spreads through the denoisers as a black blot.
        let d = {
            let m: [V; 3] = std::array::from_fn(|c| self.unary(6, ray.direction[c]));
            let s = self.s.m.bin(b, Bin::Add, m[0], m[1]);
            let s = self.s.m.bin(b, Bin::Add, s, m[2]);
            let inf = self.s.m.f32(f32::INFINITY.to_bits());
            let small = self.s.m.f32(1e-30f32.to_bits());
            let finite = self.s.m.cmp(b, pred::OLT, s, inf);
            let some = self.s.m.cmp(b, pred::OGT, s, small);
            let usable = self.s.m.bin(b, Bin::And, finite, some);
            let one = self.s.m.f32(1.0f32.to_bits());
            let zero = self.s.m.f32(0.0f32.to_bits());
            let safe_s = self.s.m.select(b, usable, s, one);
            let r = self.s.m.bin(b, Bin::SDiv, one, safe_s);
            let fallback = [zero, zero, one];
            let d: [V; 3] = std::array::from_fn(|c| {
                let x = fmul(self, ray.direction[c], r);
                self.s.m.select(b, usable, x, fallback[c])
            });
            d
        };
        // The triangle's plane in the place of the ray's (its normal at the
        // same size: the components' magnitudes sum to 1).
        let d = match plane {
            Some(packed) => {
                let i32t = self.s.t.i32;
                let k0 = self.s.m.i32(0);
                let k16 = self.s.m.i32(16);
                let sign = self.s.m.i32(0x8000_0000);
                let has = self.s.m.cmp(b, pred::NE, packed, k0);
                let lo = self.s.m.bin(b, Bin::Shl, packed, k16);
                let lo = self.s.m.bin(b, Bin::AShr, lo, k16);
                let hi = self.s.m.bin(b, Bin::AShr, packed, k16);
                let frac = self.s.m.f32((1.0f32 / 32767.0).to_bits());
                let one = self.s.m.f32(1.0f32.to_bits());
                let fzero = self.s.m.f32(0.0f32.to_bits());
                let x = self.s.m.cast(b, Cast::SiToFp, lo, f32t);
                let x = fmul(self, x, frac);
                let y = self.s.m.cast(b, Cast::SiToFp, hi, f32t);
                let y = fmul(self, y, frac);
                self.cur = b;
                let (ax, ay) = (self.unary(6, x), self.unary(6, y));
                let z = self.s.m.bin(b, Bin::Sub, one, ax);
                let z = self.s.m.bin(b, Bin::Sub, z, ay);
                // Below the equator: folded back (`(1 - |y|, 1 - |x|)` with
                // the signs of `x` and `y`).
                let folded = self.s.m.cmp(b, pred::OLT, z, fzero);
                let with_sign = |l: &mut Self, mag: V, of: V| {
                    let m = l.s.m.cast(b, Cast::Bitcast, mag, i32t);
                    let o = l.s.m.cast(b, Cast::Bitcast, of, i32t);
                    let o = l.s.m.bin(b, Bin::And, o, sign);
                    let m = l.s.m.bin(b, Bin::Or, m, o);
                    l.s.m.cast(b, Cast::Bitcast, m, f32t)
                };
                let fx = self.s.m.bin(b, Bin::Sub, one, ay);
                let fx = with_sign(self, fx, x);
                let fy = self.s.m.bin(b, Bin::Sub, one, ax);
                let fy = with_sign(self, fy, y);
                let n = [self.s.m.select(b, folded, fx, x), self.s.m.select(b, folded, fy, y), z];
                // Turned to the ray's side.
                let p0 = fmul(self, n[0], d[0]);
                let p1 = fmul(self, n[1], d[1]);
                let p2 = fmul(self, n[2], d[2]);
                let dot = self.s.m.bin(b, Bin::Add, p0, p1);
                let dot = self.s.m.bin(b, Bin::Add, dot, p2);
                let away = self.s.m.cmp(b, pred::OLT, dot, fzero);
                let turn = self.s.m.select(b, away, sign, k0);
                std::array::from_fn(|c| {
                    let bits = self.s.m.cast(b, Cast::Bitcast, n[c], i32t);
                    let bits = self.s.m.bin(b, Bin::Xor, bits, turn);
                    let m = self.s.m.cast(b, Cast::Bitcast, bits, f32t);
                    self.s.m.select(b, has, m, d[c])
                })
            }
            None => d,
        };
        // (The hit point still from the ray as the program has it.)
        let dir = ray.direction;
        let fadd = |l: &mut Self, x: V, y: V| l.s.m.bin(b, Bin::Add, x, y);
        let fsub = |l: &mut Self, x: V, y: V| l.s.m.bin(b, Bin::Sub, x, y);
        let fzero = self.s.m.f32(0.0f32.to_bits());
        let fone = self.s.m.f32(1.0f32.to_bits());
        let tiny = self.s.m.f32(1e-30f32.to_bits());
        let milli = self.s.m.f32(1e-3f32.to_bits());
        // The hit point.
        let p: [V; 3] = std::array::from_fn(|c| {
            let td = fmul(self, t, dir[c]);
            fadd(self, o[c], td)
        });
        // a: perpendicular to d; b = d x a, so a x b points along d.
        let ax_ = self.unary(6, d[0]);
        let az_ = self.unary(6, d[2]);
        let x_big = self.s.m.cmp(b, pred::OGT, ax_, az_);
        let ndy = fsub(self, fzero, d[1]);
        let ndz = fsub(self, fzero, d[2]);
        let a = [
            self.s.m.select(b, x_big, ndy, fzero),
            self.s.m.select(b, x_big, d[0], ndz),
            self.s.m.select(b, x_big, fzero, d[1]),
        ];
        let cross = |l: &mut Self, x: [V; 3], y: [V; 3]| -> [V; 3] {
            std::array::from_fn(|c| {
                let (i, j) = ((c + 1) % 3, (c + 2) % 3);
                let m1 = l.s.m.bin(b, Bin::Mul, x[i], y[j]);
                let m2 = l.s.m.bin(b, Bin::Mul, x[j], y[i]);
                l.s.m.bin(b, Bin::Sub, m1, m2)
            })
        };
        let bb = cross(self, d, a);
        // Each to about the size `1 + |p| / 1000` (|x| as the sum of the
        // components' magnitudes), so the edges stay well above the point's
        // rounding.
        let size = |l: &mut Self, x: [V; 3]| {
            let m: [V; 3] = std::array::from_fn(|c| l.unary(6, x[c]));
            let s = l.s.m.bin(b, Bin::Add, m[0], m[1]);
            l.s.m.bin(b, Bin::Add, s, m[2])
        };
        let p_size = size(self, p);
        let scale = fmul(self, p_size, milli);
        let scale = fadd(self, scale, fone);
        let unit = |l: &mut Self, x: [V; 3]| -> [V; 3] {
            let s = size(l, x);
            let s = l.s.m.bin(b, Bin::Add, s, tiny);
            let r = l.s.m.bin(b, Bin::SDiv, scale, s);
            std::array::from_fn(|c| l.s.m.bin(b, Bin::Mul, x[c], r))
        };
        let a = unit(self, a);
        let bb = unit(self, bb);
        // With edges (a, b) the node test's denominator is negative (a back
        // face); a front face takes (b, a).
        let zero_i = self.s.m.i32(0);
        let front = self.s.m.cmp(b, pred::EQ, flip, zero_i);
        let e1: [V; 3] = std::array::from_fn(|c| self.s.m.select(b, front, bb[c], a[c]));
        let e2: [V; 3] = std::array::from_fn(|c| self.s.m.select(b, front, a[c], bb[c]));
        let v0: [V; 3] = std::array::from_fn(|c| {
            let ue = fmul(self, u, e1[c]);
            let ve = fmul(self, v, e2[c]);
            let s = fadd(self, ue, ve);
            fsub(self, p[c], s)
        });
        let v1: [V; 3] = std::array::from_fn(|c| fadd(self, v0[c], e1[c]));
        let v2: [V; 3] = std::array::from_fn(|c| fadd(self, v0[c], e2[c]));
        let all = [v0[0], v0[1], v0[2], v1[0], v1[1], v1[2], v2[0], v2[1], v2[2]];
        all.map(|x| self.s.m.cast(b, Cast::Bitcast, x, i32t))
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
