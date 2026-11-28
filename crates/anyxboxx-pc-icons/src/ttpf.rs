//! A copy of a `.ttpf` texture pack (RDS5 header + ETPF records) with one BC7 texture's picture
//! replaced (port of `ttpf.py`, `detile.py` and `ttpf_patch.py`): the picture is compressed to
//! BC7 mode 6, laid out in the console's 64 KiB tiling, put into its zlib block, and the next
//! block's offset in the header is moved. Made for `platform.ttpf` (the controller drawing,
//! 1024x512, one mip, one zlib block at the end of the file). The original is only read.

use flate2::Compression;
use std::io::Write;

use crate::pyfmt;

#[derive(Debug, thiserror::Error)]
#[error("platform.ttpf: {0}")]
pub struct TtpfError(pub String);

fn err(s: impl Into<String>) -> TtpfError {
    TtpfError(s.into())
}

fn u32_at(m: &[u8], p: usize) -> Result<u32, TtpfError> {
    m.get(p..p + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| err("header runs past the end"))
}

struct Block {
    off: usize,
    kind: u32,
    u: usize,
}

struct Texture {
    w: usize,
    h: usize,
    fmt: u32,
    cls: u32,
    u0: usize,
}

struct Pack<'a> {
    m: &'a [u8],
    blocks: Vec<Block>,
    textures: Vec<Texture>,
}

impl<'a> Pack<'a> {
    fn new(m: &'a [u8]) -> Result<Self, TtpfError> {
        if !m.starts_with(b"RDS5") {
            return Err(err("not RDS5"));
        }
        let n = u32_at(m, 4)? as usize;
        let mut blocks = Vec::with_capacity(n);
        for i in 0..n {
            let lo = u32_at(m, 0x18 + 8 * i)? as usize;
            let hi = u32_at(m, 0x18 + 8 * i + 4)? as usize;
            blocks.push(Block {
                off: (lo & 0x3F_FFFF) * 256,
                kind: ((lo >> 26) & 0xF) as u32,
                u: (hi & 0xF_FFFF) * 16384 + (lo >> 30) * 4096,
            });
        }
        let limit = m.len().min(0x20_0000);
        let base = m[..limit]
            .windows(4)
            .position(|w| w == b"ETPF")
            .ok_or_else(|| err("no ETPF records"))?;
        let count = u32_at(m, base + 8)? as usize;
        let mut textures = Vec::with_capacity(count);
        for i in 0..count {
            let at = base + 16 + 16 * i;
            let (d, fm, st) = (u32_at(m, at)?, u32_at(m, at + 4)?, u32_at(m, at + 8)?);
            textures.push(Texture {
                w: (d & 0x3FFF) as usize + 1,
                h: ((d >> 14) & 0x3FFF) as usize + 1,
                fmt: fm & 0xFFFF,
                cls: fm >> 24,
                u0: (st & 0xF_FFFF) as usize * 4096,
            });
        }
        Ok(Pack {
            m,
            blocks,
            textures,
        })
    }

    /// Block `j` inflated (zlib blocks only).
    fn block_bytes(&self, j: usize) -> Result<Vec<u8>, TtpfError> {
        let b = &self.blocks[j];
        let end = self.blocks.get(j + 1).map_or(self.m.len(), |n| n.off);
        let next_u = self
            .blocks
            .get(j + 1)
            .ok_or_else(|| err("no block after the texture's"))?
            .u;
        let usize_ = next_u - b.u;
        let raw = self.m.get(b.off..end.max(b.off)).unwrap_or(&[]);
        if raw.is_empty() || raw.iter().take(64).all(|&c| c == 0) {
            return Err(err("the block is missing"));
        }
        if b.kind != 8 {
            return Err(err("the block is not zlib"));
        }
        let mut out = Vec::new();
        let mut d = flate2::read::ZlibDecoder::new(raw);
        std::io::Read::read_to_end(&mut d, &mut out).map_err(|e| err(format!("zlib: {e}")))?;
        if out.len() != usize_ {
            return Err(err("the block is incomplete"));
        }
        Ok(out)
    }
}

// The console's tiling (GFX10, 2D, one mip, modes without XOR).

const MICRO: [[&[u8; 16]; 5]; 2] = [
    [
        b"x0x1x2x3y0y1y2y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1y2x2",
        b"------x0y0y1x1x2",
        b"--------y0y1x0x1",
    ],
    [
        b"x0x1x2y1y0y2x3y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1x2y2",
        b"------x0y0x1x2y1",
        b"--------x0y0x1y1",
    ],
];

fn pattern(kind: usize, element_log2: usize, block_log2: u32) -> [Vec<u32>; 2] {
    let mut axes: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
    let micro = MICRO[kind][element_log2];
    for bit in 0..8u32 {
        let axis = micro[2 * bit as usize];
        let index = micro[2 * bit as usize + 1].wrapping_sub(b'0') as usize;
        let to = match axis {
            b'x' => &mut axes[0],
            b'y' => &mut axes[1],
            _ => continue,
        };
        while to.len() <= index {
            to.push(0);
        }
        to[index] = bit;
    }
    let order = [1usize, 0];
    for (i, bit) in (8..block_log2).enumerate() {
        axes[order[i % 2]].push(bit);
    }
    axes
}

fn spread(bits: &[u32]) -> Vec<usize> {
    (0..1usize << bits.len())
        .map(|c| {
            bits.iter()
                .enumerate()
                .map(|(i, &to)| ((c >> i) & 1) << to)
                .sum()
        })
        .collect()
}

/// Linear BC blocks into the 64 KiB display tiling (mode 10; the inverse of `detile`).
fn tile(lin: &[u8], w_px: usize, h_px: usize, bpe: usize) -> Vec<u8> {
    let (w, h) = (w_px.div_ceil(4), h_px.div_ceil(4));
    let log2 = 16u32;
    let element_log2 = (usize::BITS - bpe.leading_zeros() - 1) as usize;
    let elements_log2 = log2 as usize - element_log2;
    let bw_log2 = elements_log2.div_ceil(2);
    let (bw, bh) = (1usize << bw_log2, 1usize << (elements_log2 - bw_log2));
    let pitch = w.div_ceil(bw) * bw;
    let rows = h.div_ceil(bh) * bh;
    let mut out = vec![0u8; pitch * rows * bpe];
    let [ax, ay] = pattern(1, element_log2, log2);
    let (px, py) = (spread(&ax), spread(&ay));
    for y in 0..h {
        let row = (((y / bh) * (pitch / bw)) << log2) + py[y % bh];
        for x in 0..w {
            let t = row + ((x / bw) << log2) + px[x % bw];
            let s = (y * w + x) * bpe;
            out[t..t + bpe].copy_from_slice(&lin[s..s + bpe]);
        }
    }
    out
}

// BC7 mode 6.

const W4: [i64; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

fn axis(px: &[[f64; 4]; 16], mean: &[f64; 4]) -> [f64; 4] {
    let mut cov = [[0.0f64; 4]; 4];
    for p in px {
        let d = [
            p[0] - mean[0],
            p[1] - mean[1],
            p[2] - mean[2],
            p[3] - mean[3],
        ];
        for a in 0..4 {
            for b in a..4 {
                cov[a][b] += d[a] * d[b];
            }
        }
    }
    for a in 0..4 {
        for b in 0..a {
            cov[a][b] = cov[b][a];
        }
    }
    let mut v = [
        cov[0][0] + 1e-3,
        cov[1][1] + 1e-3,
        cov[2][2] + 1e-3,
        cov[3][3] + 1e-3,
    ];
    for _ in 0..8 {
        let mut n = [0.0f64; 4];
        for a in 0..4 {
            n[a] = (0..4).fold(0.0, |s, b| s + cov[a][b] * v[b]);
        }
        let m = n.iter().fold(0.0f64, |m, x| m.max(x.abs()));
        let m = if m == 0.0 { 1.0 } else { m };
        v = [n[0] / m, n[1] / m, n[2] / m, n[3] / m];
    }
    v
}

fn quant(e: f64, p: i64) -> i64 {
    (pyfmt::round((e - p as f64) / 2.0) as i64).clamp(0, 127)
}

fn encode_block(src: &[[u8; 4]; 16]) -> [u8; 16] {
    let opaque: Vec<&[u8; 4]> = src.iter().filter(|p| p[3] > 0).collect();
    let opaque: Vec<&[u8; 4]> = if opaque.is_empty() {
        src.iter().collect()
    } else {
        opaque
    };
    let cm: [f64; 3] = std::array::from_fn(|k| {
        opaque.iter().fold(0.0, |s, p| s + f64::from(p[k])) / opaque.len() as f64
    });
    let px: [[f64; 4]; 16] = std::array::from_fn(|i| {
        let p = src[i];
        if p[3] > 0 {
            p.map(f64::from)
        } else {
            [cm[0], cm[1], cm[2], 0.0]
        }
    });
    let mean: [f64; 4] = std::array::from_fn(|k| px.iter().fold(0.0, |s, p| s + p[k]) / 16.0);
    let ax = axis(&px, &mean);
    let ts: Vec<f64> = px
        .iter()
        .map(|p| (0..4).fold(0.0, |s, k| s + (p[k] - mean[k]) * ax[k]))
        .collect();
    let l2 = ax.iter().fold(0.0, |s, a| s + a * a);
    let l2 = if l2 == 0.0 { 1.0 } else { l2 };
    let t0 = ts.iter().copied().fold(f64::INFINITY, f64::min) / l2;
    let t1 = ts.iter().copied().fold(f64::NEG_INFINITY, f64::max) / l2;
    let e0: [f64; 4] = std::array::from_fn(|k| mean[k] + t0 * ax[k]);
    let e1: [f64; 4] = std::array::from_fn(|k| mean[k] + t1 * ax[k]);
    let mut best: Option<(f64, [i64; 4], [i64; 4], i64, i64, [usize; 16])> = None;
    for p0 in 0..2 {
        for p1 in 0..2 {
            let q0 = e0.map(|v| quant(v, p0));
            let q1 = e1.map(|v| quant(v, p1));
            let a = q0.map(|q| (q << 1) | p0);
            let b = q1.map(|q| (q << 1) | p1);
            let pal: Vec<[i64; 4]> = W4
                .iter()
                .map(|&w| std::array::from_fn(|k| ((64 - w) * a[k] + w * b[k] + 32) >> 6))
                .collect();
            let mut idx = [0usize; 16];
            let mut err = 0.0;
            for (j, p) in px.iter().enumerate() {
                let (mut bi, mut be) = (0usize, f64::from(1u32 << 30));
                let wa = if p[3] > 0.0 { p[3] / 255.0 } else { 0.0 };
                for (i, c) in pal.iter().enumerate() {
                    let sq = |k: usize| (p[k] - c[k] as f64).powi(2);
                    let e = (sq(0) + sq(1) + sq(2)) * wa + 2.0 * sq(3);
                    if e < be {
                        bi = i;
                        be = e;
                    }
                }
                idx[j] = bi;
                err += be;
            }
            if best.as_ref().is_none_or(|b| err < b.0) {
                best = Some((err, q0, q1, p0, p1, idx));
            }
        }
    }
    let Some((_, mut q0, mut q1, mut p0, mut p1, mut idx)) = best else {
        return [0; 16];
    };
    if idx[0] >= 8 {
        // The anchor: the high bit of index 0 must be 0.
        std::mem::swap(&mut q0, &mut q1);
        std::mem::swap(&mut p0, &mut p1);
        idx = idx.map(|i| 15 - i);
    }
    let mut bits: u128 = 1 << 6; // mode 6
    let mut n = 7;
    for v in [q0[0], q1[0], q0[1], q1[1], q0[2], q1[2], q0[3], q1[3]] {
        bits |= (v as u128) << n;
        n += 7;
    }
    bits |= (p0 as u128) << n;
    bits |= (p1 as u128) << (n + 1);
    n += 2;
    for (i, &v) in idx.iter().enumerate() {
        bits |= (v as u128) << n;
        n += if i == 0 { 3 } else { 4 };
    }
    bits.to_le_bytes()
}

/// RGBA (`w` x `h`, straight alpha) as BC7 blocks in row order.
pub fn encode_bc7(w: usize, h: usize, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h);
    for by in (0..h).step_by(4) {
        for bx in (0..w).step_by(4) {
            let px: [[u8; 4]; 16] = std::array::from_fn(|i| {
                let (y, x) = (i / 4, i % 4);
                let o = ((by + y) * w + bx + x) * 4;
                [rgba[o], rgba[o + 1], rgba[o + 2], rgba[o + 3]]
            });
            out.extend(encode_block(&px));
        }
    }
    out
}

/// The copy of the pack (`original`) with texture `index`'s picture replaced by `rgba`.
pub fn patch(
    original: &[u8],
    rgba: &[u8],
    w: usize,
    h: usize,
    index: usize,
) -> Result<Vec<u8>, TtpfError> {
    let pack = Pack::new(original)?;
    let t = pack
        .textures
        .get(index)
        .ok_or_else(|| err("no such texture"))?;
    if (t.fmt >> 4) & 0xFF != 0x31 || t.cls != 0 {
        return Err(err("only BC7 in the 64 KiB tiling (class 0) is supported"));
    }
    if (w, h) != (t.w, t.h) || rgba.len() != w * h * 4 {
        return Err(err(format!("the picture must be {}x{}", t.w, t.h)));
    }
    let size = t.w * t.h;
    let j = pack
        .blocks
        .partition_point(|b| b.u <= t.u0)
        .checked_sub(1)
        .ok_or_else(|| err("no block for the texture"))?;
    let next = pack
        .blocks
        .get(j + 1)
        .ok_or_else(|| err("no block after the texture's"))?;
    if pack.blocks[j].kind != 8 || t.u0 + size > next.u {
        return Err(err("the texture must sit whole in one zlib block"));
    }
    let old = pack.block_bytes(j)?;
    let tiled = tile(&encode_bc7(w, h, rgba), w, h, 16);
    let s = t.u0 - pack.blocks[j].u;
    let mut new = old;
    if s + tiled.len() > new.len() {
        return Err(err("texture larger than its block"));
    }
    new[s..s + tiled.len()].copy_from_slice(&tiled);
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), Compression::new(9));
    z.write_all(&new).map_err(|e| err(e.to_string()))?;
    let comp = z.finish().map_err(|e| err(e.to_string()))?;
    let off = pack.blocks[j].off;
    if next.off != original.len() {
        return Err(err("expected the texture's block at the end of the file"));
    }
    let mut body = comp;
    body.resize(body.len().div_ceil(256) * 256, 0);
    let mut head = original[..off].to_vec();
    let at = 0x18 + 8 * (j + 1);
    let lo = u32_at(&head, at)?;
    let lo = (lo & !0x3F_FFFF) | (((off + body.len()) / 256) as u32);
    head[at..at + 4].copy_from_slice(&lo.to_le_bytes());
    head.extend(body);
    Ok(head)
}

/// The size of texture `index` of a pack.
pub fn texture_size(original: &[u8], index: usize) -> Result<(usize, usize), TtpfError> {
    let pack = Pack::new(original)?;
    let t = pack
        .textures
        .get(index)
        .ok_or_else(|| err("no such texture"))?;
    Ok((t.w, t.h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tiling_is_a_permutation() {
        let (w, h) = (256usize, 128usize);
        let lin: Vec<u8> = (0..w / 4 * h / 4)
            .flat_map(|i| (i as u32).to_le_bytes().repeat(4))
            .collect();
        let t = tile(&lin, w, h, 16);
        let mut seen: Vec<u32> = t
            .chunks(16)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        seen.sort_unstable();
        let mut want: Vec<u32> = (0..(w / 4 * h / 4) as u32).collect();
        // Padding to whole 64x64-element tiles holds zeros.
        while want.len() < seen.len() {
            want.insert(0, 0);
        }
        assert_eq!(seen, want);
    }

    #[test]
    fn a_flat_block_decodes_to_its_colour() {
        let block = encode_block(&[[200, 100, 50, 255]; 16]);
        assert_eq!(block[0] & 0x7F, 1 << 6);
        // Mode 6: endpoints 7 bits + p bit; a flat colour has both endpoints near it.
        let bits = u128::from_le_bytes(block);
        let r0 = ((bits >> 7) & 0x7F) as i64;
        let p0 = ((bits >> 63) & 1) as i64;
        assert!((((r0 << 1) | p0) - 200).abs() <= 2);
    }
}
