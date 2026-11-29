//! The host BLASes' per-triangle normals for the closest-hit lowering
//! (`VICTORY_RT_CORES_HIT_NORMALS`, [`victory_shader::emit::hit_normals`]).
//!
//! The hardware trace reports a hit's instance, geometry and primitive but no
//! vertices; the lowering hands the title's walk a triangle of its own making
//! at the hit point, and the title takes its geometric normal from it. To
//! put that triangle in the real triangle's plane, each host BLAS gets a
//! block in one pool ([`NormalsPool`], bound as root SRV
//! [`victory_shader::emit::SLOT_RT_NORMALS`]): its normals in the host BLAS's
//! own geometry and primitive order (the indices the hardware reports), in
//! the BLAS's object space (the space the title's instance node takes the
//! ray into). A TLAS instance names its BLAS's block in its
//! `InstanceContributionToHitGroupIndex` (in units of
//! [`victory_shader::emit::RT_NORMALS_UNIT`] bytes, 0: none), which inline
//! ray queries do not otherwise use.
//!
//! The pool is CPU-mapped (in the card's memory when the card offers that,
//! else an upload heap), written when a BLAS is built or refit, and kept in
//! a CPU copy for growth: a larger pool takes the copy and the old buffer is
//! retired, so the units the TLASes name stay valid. A BLAS's block goes back
//! to the free list when the BLAS is dropped (after the GPU is done with it,
//! as its structure).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use victory_shader::emit::{RT_NORMALS_UNIT, pack_normal};

use crate::dxr::DxrContext;

/// Dwords of one unit.
const UNIT_WORDS: usize = (RT_NORMALS_UNIT / 4) as usize;
/// Units an instance can name: its 24-bit hit-group field.
pub const MAX_UNITS: u32 = 1 << 24;
/// The pool's first size.
const FIRST_BYTES: u64 = 16 << 20;

/// Whether the host fills the pool and names blocks in the instances: the
/// closest-hit lowering's headers (`VICTORY_RT_CORES=1`, `VICTORY_RT_CORES_HIT=1`)
/// and its normals ([`victory_shader::emit::hit_normals`]).
pub fn normals_on() -> bool {
    crate::rtcores::closest_hit() && victory_shader::emit::hit_normals()
}

/// The most bytes the pool may grow to (`VICTORY_RT_NORMALS_MB`, default and
/// most 256: what 24 bits of 16-byte units name). Past it a BLAS gets no
/// block, and its hits the ray-facing triangle of before.
fn most_bytes() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let most = u64::from(MAX_UNITS) * u64::from(RT_NORMALS_UNIT);
    *N.get_or_init(|| {
        std::env::var("VICTORY_RT_NORMALS_MB").ok().and_then(|v| v.parse::<u64>().ok()).map_or(most, |mb| (mb << 20).min(most))
    })
}

/// The GPU address of the live pool (0: none yet), for the draws that bind
/// [`victory_shader::emit::SLOT_RT_NORMALS`].
static POOL_VA: AtomicU64 = AtomicU64::new(0);

/// The GPU address of the pool to bind, if there is one.
pub fn pool_gpu_va() -> Option<u64> {
    Some(POOL_VA.load(Ordering::Acquire)).filter(|&va| va != 0)
}

/// The geometric normal of the triangle `a b c` in its winding,
/// `(b - a) x (c - a)` (any length; zero for a degenerate one).
pub fn triangle_normal(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    let e1 = [f64::from(b[0]) - f64::from(a[0]), f64::from(b[1]) - f64::from(a[1]), f64::from(b[2]) - f64::from(a[2])];
    let e2 = [f64::from(c[0]) - f64::from(a[0]), f64::from(c[1]) - f64::from(a[1]), f64::from(c[2]) - f64::from(a[2])];
    let n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
    // (Scaled into f32's range: only the direction counts.)
    let m = n[0].abs().max(n[1].abs()).max(n[2].abs());
    if !m.is_finite() || m == 0.0 {
        return [0.0; 3];
    }
    [(n[0] / m) as f32, (n[1] / m) as f32, (n[2] / m) as f32]
}

/// The packed normals of one geometry's triangles, in its primitive order
/// (0 for a triangle naming a vertex past the end, a degenerate or not
/// finite one).
pub fn geometry_normals(vertices: &[[f32; 3]], indices: &[u32]) -> Vec<u32> {
    indices
        .chunks_exact(3)
        .map(|t| {
            let v = |i: u32| vertices.get(i as usize).copied();
            match (v(t[0]), v(t[1]), v(t[2])) {
                (Some(a), Some(b), Some(c)) => pack_normal(triangle_normal(a, b, c)),
                _ => 0,
            }
        })
        .collect()
}

/// A BLAS's block ([`victory_shader::emit::SLOT_RT_NORMALS`]) from its
/// geometries' packed normals in the host BLAS's geometry order: the count,
/// the starts (dwords from the block's start) and the end, the normals;
/// padded to whole units.
pub fn block_words(geometries: &[Vec<u32>]) -> Vec<u32> {
    let g = geometries.len();
    let total: usize = geometries.iter().map(Vec::len).sum();
    let mut words = Vec::with_capacity((2 + g + total).next_multiple_of(UNIT_WORDS));
    words.push(g as u32);
    let mut at = (2 + g) as u32;
    for geometry in geometries {
        words.push(at);
        at += geometry.len() as u32;
    }
    words.push(at);
    for geometry in geometries {
        words.extend_from_slice(geometry);
    }
    words.resize(words.len().next_multiple_of(UNIT_WORDS), 0);
    words
}

/// The packed normal a block holds for `(geometry, primitive)`, as the
/// lowering looks it up ([`victory_shader::emit::rayquery`]'s
/// `hit_normal_lookup`): 0 past its geometries or a geometry's triangles.
pub fn block_lookup(words: &[u32], geometry: u32, primitive: u32) -> u32 {
    let Some(&count) = words.first() else {
        return 0;
    };
    let count = count & 0x7fff_ffff;
    if geometry >= count {
        return 0;
    }
    let (Some(&start), Some(&next)) = (words.get(1 + geometry as usize), words.get(2 + geometry as usize)) else {
        return 0;
    };
    if primitive >= next.wrapping_sub(start) {
        return 0;
    }
    words.get(start.wrapping_add(primitive) as usize).copied().unwrap_or(0)
}

/// A first-fit allocator of units below a limit, unit 0 never handed out
/// (it means "none" in an instance); freed runs are joined with their
/// neighbours, and a run freed at the top lowers it.
#[derive(Debug)]
pub struct Allocator {
    /// Free runs below `top`: start to length.
    free: BTreeMap<u32, u32>,
    /// Units below this were handed out at some time.
    top: u32,
    limit: u32,
}

impl Allocator {
    pub fn new(limit: u32) -> Self {
        Self { free: BTreeMap::new(), top: 1, limit }
    }

    /// The first unit of `units` free ones, if they are to be had.
    pub fn alloc(&mut self, units: u32) -> Option<u32> {
        if units == 0 {
            return None;
        }
        if let Some((&start, &len)) = self.free.iter().find(|&(_, &len)| len >= units) {
            self.free.remove(&start);
            if len > units {
                self.free.insert(start + units, len - units);
            }
            return Some(start);
        }
        let start = self.top;
        if u64::from(start) + u64::from(units) > u64::from(self.limit) {
            return None;
        }
        self.top += units;
        Some(start)
    }

    /// Gives back the `units` from `start` that [`Allocator::alloc`] handed out.
    pub fn free(&mut self, start: u32, units: u32) {
        if units == 0 {
            return;
        }
        let (mut start, mut len) = (start, units);
        if let Some((&before, &before_len)) = self.free.range(..start).next_back()
            && before + before_len == start
        {
            self.free.remove(&before);
            start = before;
            len += before_len;
        }
        if let Some(after_len) = self.free.remove(&(start + len)) {
            len += after_len;
        }
        if start + len == self.top {
            self.top = start;
        } else {
            self.free.insert(start, len);
        }
    }

    /// The first unit never handed out (or given back at the top).
    pub fn top(&self) -> u32 {
        self.top
    }

    /// Free units below the top.
    pub fn free_units(&self) -> u64 {
        self.free.values().map(|&l| u64::from(l)).sum()
    }
}

/// A BLAS's block of the pool: its first unit (what its instances name) and
/// its size. Given back to the pool when dropped.
pub struct Block {
    pub start: u32,
    pub units: u32,
    freed: Arc<Mutex<Vec<(u32, u32)>>>,
}

impl Drop for Block {
    fn drop(&mut self) {
        self.freed.lock().unwrap_or_else(|e| e.into_inner()).push((self.start, self.units));
    }
}

/// The pool of the host BLASes' normals.
pub struct NormalsPool {
    alloc: Allocator,
    /// Blocks dropped since the last placement (their BLASes let go).
    freed: Arc<Mutex<Vec<(u32, u32)>>>,
    /// The pool's words as last written (its buffer is not read back).
    mirror: Vec<u32>,
    /// The buffer and its mapping.
    buffer: Option<(ID3D12Resource, *mut u8)>,
    va: u64,
    /// Whether the buffer lies in the card's memory.
    pub in_card: bool,
    /// Blocks that found no room.
    pub refused: u64,
    /// Grown-out buffers and the frame they were replaced in: retired
    /// [`OLD_FRAMES`] frames later.
    old: std::collections::VecDeque<(u64, ID3D12Resource)>,
}

/// Frames a grown-out pool buffer is kept before it is retired.
const OLD_FRAMES: u64 = 10;

// SAFETY: the mapping is only written under the scene's lock.
unsafe impl Send for NormalsPool {}

impl Default for NormalsPool {
    fn default() -> Self {
        Self::new(most_bytes())
    }
}

impl NormalsPool {
    /// An empty pool that may grow to `most` bytes (no buffer yet).
    pub fn new(most: u64) -> Self {
        let units = (most / u64::from(RT_NORMALS_UNIT)).min(u64::from(MAX_UNITS)) as u32;
        Self {
            alloc: Allocator::new(units),
            freed: Arc::default(),
            mirror: Vec::new(),
            buffer: None,
            va: 0,
            in_card: false,
            refused: 0,
            old: std::collections::VecDeque::new(),
        }
    }

    /// The buffer's GPU address (0: none yet).
    pub fn gpu_va(&self) -> u64 {
        self.va
    }

    /// Bytes of the buffer, and of the blocks in it.
    pub fn bytes(&self) -> (u64, u64) {
        // (Unit 0, never handed out, not counted.)
        let units = u64::from(self.alloc.top()) - 1 - self.alloc.free_units();
        ((self.mirror.len() * 4) as u64, units * u64::from(RT_NORMALS_UNIT))
    }

    /// A block holding `words` (whole units), written; `None` when the pool
    /// has no room or cannot grow.
    /// Retires the grown-out buffers kept [`OLD_FRAMES`] frames.
    fn retire_old(&mut self) {
        let now = crate::frame::current();
        while self.old.front().is_some_and(|(at, _)| at + OLD_FRAMES < now) {
            let (_, gone) = self.old.pop_front().expect("an old buffer");
            crate::host::retire_resource(gone);
        }
    }

    pub fn place(&mut self, dxr: &DxrContext, words: &[u32]) -> Option<Block> {
        self.retire_old();
        for (start, units) in std::mem::take(&mut *self.freed.lock().unwrap_or_else(|e| e.into_inner())) {
            self.alloc.free(start, units);
        }
        let units = words.len().div_ceil(UNIT_WORDS) as u32;
        let Some(start) = self.alloc.alloc(units) else {
            self.refused += 1;
            return None;
        };
        if !self.room(dxr, start + units) {
            self.alloc.free(start, units);
            self.refused += 1;
            return None;
        }
        self.write(start, words);
        Some(Block { start, units, freed: self.freed.clone() })
    }

    /// Writes `words` over `block` (a refit of its BLAS: the same triangles
    /// moved); false when they do not fit it.
    /// Marks `block` as a pre-built structure's (bit 31 of its count, which
    /// the lowering reads for the face it tells the walk).
    pub fn mark_prebuilt(&mut self, block: &Block) {
        let at = block.start as usize * UNIT_WORDS;
        if let Some(&count) = self.mirror.get(at) {
            self.write(block.start, &[count | 0x8000_0000]);
        }
    }

    pub fn rewrite(&mut self, block: &Block, words: &[u32]) -> bool {
        if words.len() > block.units as usize * UNIT_WORDS {
            return false;
        }
        self.write(block.start, words);
        true
    }

    fn write(&mut self, start: u32, words: &[u32]) {
        let at = start as usize * UNIT_WORDS;
        self.mirror[at..at + words.len()].copy_from_slice(words);
        if let Some((_, data)) = &self.buffer {
            // SAFETY: `at + words.len()` lies in the mapping, as in the mirror.
            unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), data.cast::<u32>().add(at), words.len()) };
        }
    }

    /// Whether the buffer holds `units` units, grown (doubled at least) if
    /// not: a new buffer with the words so far, the old one retired.
    fn room(&mut self, dxr: &DxrContext, units: u32) -> bool {
        let need = units as usize * UNIT_WORDS;
        if need <= self.mirror.len() {
            return true;
        }
        let most = self.alloc.limit as usize * UNIT_WORDS;
        let words = need.max(self.mirror.len() * 2).max((FIRST_BYTES / 4) as usize).min(most);
        let bytes = (words * 4) as u64;
        let made = crate::host::host().and_then(|h| h.mapped_card_buffer(bytes, false)).map(|b| (b, true));
        let made = match made {
            Some(m) => Some(m),
            None => dxr.mapped_upload(bytes).ok().map(|(buffer, data, _)| ((buffer, data), false)),
        };
        let Some(((buffer, data), in_card)) = made else {
            tracing::warn!(bytes, "no buffer for the BLAS normals");
            return false;
        };
        crate::host::name(&buffer, || "host BLAS normals".into());
        self.mirror.resize(words, 0);
        let live = self.alloc.top() as usize * UNIT_WORDS;
        // SAFETY: a fresh mapping of `words` dwords; `live <= words`.
        unsafe { std::ptr::copy_nonoverlapping(self.mirror.as_ptr(), data.cast::<u32>(), live.min(words)) };
        // SAFETY: a live buffer.
        let va = unsafe { buffer.GetGPUVirtualAddress() };
        // The old buffer: kept some frames before it is retired. Lists the
        // title recorded and has not sent yet still bind it, and retiring
        // counts only what was sent (the device was removed seconds after a
        // growth, runs pj79 and pj80).
        if let Some((old, _)) = self.buffer.replace((buffer, data)) {
            self.old.push_back((crate::frame::current(), old));
        }
        self.retire_old();
        self.va = va;
        self.in_card = in_card;
        POOL_VA.store(va, Ordering::Release);
        tracing::info!(mb = bytes >> 20, in_card, "host BLAS normals pool");
        true
    }

    /// The words of the block at `start` as written (tests).
    #[cfg(test)]
    pub fn words(&self, block: &Block) -> &[u32] {
        let at = block.start as usize * UNIT_WORDS;
        &self.mirror[at..at + block.units as usize * UNIT_WORDS]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use victory_shader::emit::unpack_normal;

    #[test]
    fn the_allocator_hands_out_reuses_and_joins_runs() {
        let mut a = Allocator::new(100);
        assert_eq!(a.alloc(0), None);
        let x = a.alloc(10).unwrap();
        assert_eq!(x, 1, "unit 0 is never handed out");
        let y = a.alloc(20).unwrap();
        let z = a.alloc(5).unwrap();
        assert_eq!((y, z, a.top()), (11, 31, 36));
        // A hole, first fit, and the rest of the hole kept.
        a.free(y, 20);
        assert_eq!(a.alloc(8), Some(11));
        assert_eq!(a.free_units(), 12);
        assert_eq!(a.alloc(12), Some(19));
        assert_eq!(a.free_units(), 0);
        // Neighbours joined; a run at the top lowers it.
        a.free(11, 8);
        a.free(19, 12);
        assert_eq!(a.alloc(20), Some(11), "the two runs are one again");
        a.free(11, 20);
        a.free(z, 5);
        assert_eq!(a.top(), 11, "the joined run at the top lowered it");
        assert_eq!(a.free_units(), 0);
        a.free(x, 10);
        assert_eq!(a.top(), 1);
        // The limit.
        assert_eq!(a.alloc(99), Some(1));
        assert_eq!(a.alloc(1), None);
        a.free(1, 99);
        assert_eq!(a.alloc(100), None, "unit 0 counts against the limit");
    }

    #[test]
    fn a_block_lists_its_geometries_normals_in_order() {
        // Geometry 0: two triangles in the xy plane, the second wound the
        // other way; geometry 1: a stand-in (inactive, NaN); geometry 2: one
        // in the xz plane and one naming a vertex past the end.
        let quad = [[0.0, 0.0, 5.0], [2.0, 0.0, 5.0], [0.0, 2.0, 5.0], [2.0, 2.0, 5.0]];
        let g0 = geometry_normals(&quad, &[0, 1, 2, 1, 2, 3]);
        let g1 = geometry_normals(&[[f32::NAN, 0.0, 0.0]; 3], &[0, 1, 2]);
        let wall = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
        let g2 = geometry_normals(&wall, &[0, 1, 2, 0, 1, 7]);
        let words = block_words(&[g0, g1, g2]);
        assert_eq!(words.len() % UNIT_WORDS, 0, "whole units");
        assert_eq!(&words[..5], &[3, 5, 7, 8, 10], "count, starts, end");
        let n = |g, p| unpack_normal(block_lookup(&words, g, p));
        let up = n(0, 0).unwrap();
        assert!(up[2] > 0.9999 && up[0].abs() < 1e-4 && up[1].abs() < 1e-4, "+z packs 1/32767 off: {up:?}");
        let back = n(0, 1).unwrap();
        assert!(back[2] < -0.999 && back[0].abs() < 1e-4 && back[1].abs() < 1e-4, "wound the other way: -z ({back:?})");
        assert_eq!(n(1, 0), None, "an inactive triangle has none");
        assert_eq!(n(2, 0), Some([0.0, -1.0, 0.0]), "x cross z is -y");
        assert_eq!(n(2, 1), None, "past the vertices");
        assert_eq!(block_lookup(&words, 0, 2), 0, "past the geometry's triangles");
        assert_eq!(block_lookup(&words, 3, 0), 0, "past the geometries");
    }

    #[test]
    fn triangle_normals_follow_the_winding_at_any_scale() {
        let n = triangle_normal([0.0, 0.0, 0.0], [1e-20, 0.0, 0.0], [0.0, 1e-20, 0.0]);
        assert_eq!(n, [0.0, 0.0, 1.0], "tiny triangles keep their direction");
        let n = triangle_normal([0.0, 0.0, 0.0], [0.0, 3e5, 0.0], [3e5, 0.0, 0.0]);
        assert_eq!(n, [0.0, 0.0, -1.0]);
        assert_eq!(triangle_normal([1.0; 3], [1.0; 3], [2.0; 3]), [0.0; 3], "degenerate");
    }

    /// On the card: blocks are written where they are placed, freed blocks
    /// are reused, and growing the pool keeps what was written.
    #[test]
    fn the_pool_places_frees_and_grows() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let Some(dxr) = DxrContext::new(&host.device) else {
            return;
        };
        let mut pool = NormalsPool::new(64 << 20);
        let a = pool.place(&dxr, &[1, 2, 3, 4, 5, 6, 7, 8]).expect("placed");
        assert_eq!((a.start, a.units), (1, 2));
        assert_ne!(pool.gpu_va(), 0);
        let (first, _) = pool.bytes();
        assert_eq!(first, FIRST_BYTES);
        let b = pool.place(&dxr, &[9; 4]).expect("placed");
        assert_eq!(b.start, 3);
        drop(a);
        let c = pool.place(&dxr, &[10; 4]).expect("placed");
        assert_eq!(c.start, 1, "the freed block is reused");
        // Past the first size: grown, the blocks so far kept.
        let big = vec![11u32; (FIRST_BYTES / 4) as usize];
        let d = pool.place(&dxr, &big).expect("grown");
        let (grown, used) = pool.bytes();
        assert!(grown > first, "grew to {grown}");
        assert_eq!(used, u64::from(b.units + c.units + d.units) * 16, "units in use");
        assert_eq!(pool.words(&b), &[9; 4]);
        assert_eq!(pool.words(&c), &[10; 4]);
        assert!(pool.rewrite(&c, &[12; 4]));
        assert!(!pool.rewrite(&c, &[12; 8]), "a refit never outgrows its block");
        assert_eq!(pool.words(&c), &[12; 4]);
        // Past its most: refused.
        let mut small = NormalsPool::new(1 << 10);
        assert!(small.place(&dxr, &[1; 1024]).is_none());
        assert_eq!(small.refused, 1);
    }
}
