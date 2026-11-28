//! Geometry decoders for host DXR Tier 1.1 BLAS construction.
//!
//! Translates three console geometry sources into flat `f32x3` vertices and
//! `u32` triangle indices suitable for `ID3D12Device5::BuildRaytracingAccelerationStructure`:
//! 1. Standard PC triangle buffers (`R32G32B32_FLOAT`, `R32G32B32A32_FLOAT`,
//!    `R16G16B16A16_FLOAT`, `R16G16B16A16_SNORM` with non-indexed / `R16_UINT` / `R32_UINT`).
//! 2. Format 53 meshlet index streams (16-byte meshlet descriptors + packed
//!    7-bit local triangle indices + 16-bit local-to-global vertex table).
//! 3. Unpacked console 64-byte triangle leaf nodes (`victory-shader/src/bvh.rs`
//!    native format), giving exact unquantized `f32x3` triangles for static
//!    world BLASes whose input vertex format 16 quantization scale is opaque.

use crate::rtcores;

/// Decoded triangle mesh ready for host DXR BLAS upload.
#[derive(Clone, Debug, Default)]
pub struct DecodedMesh {
    pub vertices: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub opaque: bool,
}

impl DecodedMesh {
    /// A stand-in for a geometry the host could not make (procedural boxes,
    /// a failed decode, an unreadable description, no triangles): one
    /// triangle whose vertices' x is NaN, which DXR keeps as an inactive
    /// primitive that no ray hits. Kept in its place, the geometries after it
    /// keep the `GeometryIndex` the title gave them.
    pub fn inactive() -> Self {
        Self { vertices: vec![[f32::NAN, 0.0, 0.0]; 3], indices: vec![0, 1, 2], opaque: true }
    }

    /// Whether this is [`DecodedMesh::inactive`]'s stand-in.
    pub fn is_inactive(&self) -> bool {
        self.indices.len() == 3 && self.vertices.len() == 3 && self.vertices.iter().all(|v| v[0].is_nan())
    }
}

/// DXGI format constants used by XboxBvhBuilder geometry descriptions.
pub mod fmt {
    pub const UNKNOWN: u32 = 0;
    pub const R32G32B32A32_FLOAT: u32 = 2;
    pub const R32G32B32_FLOAT: u32 = 6;
    pub const R16G16B16A16_FLOAT: u32 = 10;
    pub const R16G16B16A16_UNORM: u32 = 11;
    pub const R16G16B16A16_SNORM: u32 = 13;
    pub const QUANTIZED_16: u32 = 16;
    pub const R32_UINT: u32 = 42;
    pub const MESHLET_INDEX_53: u32 = 53;
    pub const R16_UINT: u32 = 57;
}

/// Converts an IEEE-754 binary16 half-float to `f32`.
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x03ff);
    let out = match exp {
        0 => {
            if mant == 0 {
                sign
            } else {
                // Subnormal
                let mut m = mant;
                let mut e = 127 - 14;
                while (m & 0x0400) == 0 {
                    m <<= 1;
                    e -= 1;
                }
                m &= 0x03ff;
                sign | (e << 23) | (m << 13)
            }
        }
        31 => sign | 0x7f80_0000 | (mant << 13),
        _ => sign | ((exp + (127 - 15)) << 23) | (mant << 13),
    };
    f32::from_bits(out)
}

#[inline]
fn apply_transform(v: [f32; 3], m: &[f32; 12]) -> [f32; 3] {
    [
        m[0] * v[0] + m[1] * v[1] + m[2] * v[2] + m[3],
        m[4] * v[0] + m[5] * v[1] + m[6] * v[2] + m[7],
        m[8] * v[0] + m[9] * v[1] + m[10] * v[2] + m[11],
    ]
}

/// Decodes `count` vertices from raw bytes according to `vertex_format` and `stride`.
pub fn decode_vertices(
    bytes: &[u8],
    vertex_format: u32,
    vertex_count: u32,
    stride: usize,
    transform: Option<&[f32; 12]>,
) -> Option<Vec<[f32; 3]>> {
    let min_stride = match vertex_format {
        fmt::R32G32B32_FLOAT => 12,
        fmt::R32G32B32A32_FLOAT => 16,
        fmt::R16G16B16A16_FLOAT
        | fmt::R16G16B16A16_UNORM
        | fmt::R16G16B16A16_SNORM
        | fmt::QUANTIZED_16 => 8,
        _ => return None,
    };
    let stride = stride.max(min_stride);
    let count = vertex_count as usize;
    if count == 0 || bytes.len() < (count - 1).checked_mul(stride)?.checked_add(min_stride)? {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = i * stride;
        let v = match vertex_format {
            fmt::R32G32B32_FLOAT | fmt::R32G32B32A32_FLOAT => [
                f32::from_le_bytes(bytes[base..base + 4].try_into().ok()?),
                f32::from_le_bytes(bytes[base + 4..base + 8].try_into().ok()?),
                f32::from_le_bytes(bytes[base + 8..base + 12].try_into().ok()?),
            ],
            fmt::R16G16B16A16_FLOAT => [
                f16_to_f32(u16::from_le_bytes(bytes[base..base + 2].try_into().ok()?)),
                f16_to_f32(u16::from_le_bytes(bytes[base + 2..base + 4].try_into().ok()?)),
                f16_to_f32(u16::from_le_bytes(bytes[base + 4..base + 6].try_into().ok()?)),
            ],
            fmt::R16G16B16A16_UNORM | fmt::QUANTIZED_16 => {
                let u = |o: usize| -> f32 {
                    let bits = u16::from_le_bytes([bytes[o], bytes[o + 1]]);
                    f32::from(bits) / 65535.0
                };
                [u(base), u(base + 2), u(base + 4)]
            }
            fmt::R16G16B16A16_SNORM => {
                let s = |off: usize| {
                    let v = i16::from_le_bytes([bytes[off], bytes[off + 1]]);
                    (f32::from(v) / 32767.0).clamp(-1.0, 1.0)
                };
                [s(base), s(base + 2), s(base + 4)]
            }
            _ => return None,
        };
        out.push(match transform {
            Some(m) => apply_transform(v, m),
            None => v,
        });
    }
    Some(out)
}

/// Decodes a format-53 meshlet index stream into flat `u32` triangle indices.
///
/// Observed live title layout (`game_scarlett_master.exe`):
/// - Header (16 bytes):
///   - `d0`: `meshlet_count = d0 & 0x7fff_ffff` (bit 31 set on direct-indexed single-meshlet streams)
///   - `d1`: `total_triangles` (`== index_count / 3`)
///   - `d2`: `total_vertices` (`== vertex_count`)
///   - `d3`: hash / flags
/// - Meshlet table (`meshlet_count * 16` bytes at offset 16)
/// - Packed triangles at `16 + meshlet_count * 16`: `total_triangles` dwords, each holding
///   three 7-bit vertex indices (`i0 = w & 0x7f`, `i1 = (w >> 7) & 0x7f`, `i2 = (w >> 14) & 0x7f`).
/// - For multi-meshlet streams with a `u16` local-to-global remap table after the triangles,
///   remaps local indices through the table.
pub fn decode_meshlet53_indices(bytes: &[u8], vertex_count: u32) -> Option<Vec<u32>> {
    if bytes.len() < 32 {
        return None;
    }
    let u32_at = |off: usize| -> Option<u32> { Some(u32::from_le_bytes(bytes.get(off..off + 4)?.try_into().ok()?)) };

    let d0 = u32_at(0)?;
    let total_tris = u32_at(4)? as usize;
    let total_verts = u32_at(8)?;
    let meshlet_count = (d0 & 0x7fff_ffff) as usize;

    // Live GTA 6 format-53 header:
    // - d0 = meshlet_count | 0x8000_0000
    // - d1 = total_tris (== index_count / 3)
    // - d2 = total_vert_entries (u16 remap table length, or vertex_count for single-meshlet direct)
    // - Meshlet m (0..meshlet_count) at byte 12 + m*16:
    //     dword at offset 16 + m*16 holds `(prim_start << 16) | vert_start`
    // - Packed triangles at `16 + meshlet_count * 16` (`total_tris * 4` bytes)
    // - Optional u16 local-to-global vertex remap table at `prim_offset + total_tris * 4`
    if meshlet_count > 0 && meshlet_count <= (1 << 16) && total_tris > 0 && total_tris <= (1 << 22) {
        let prim_offset = 16usize.checked_add(meshlet_count.checked_mul(16)?)?;
        let prim_bytes = total_tris.checked_mul(4)?;
        let vert_offset = prim_offset.checked_add(prim_bytes)?;
        if bytes.len() >= vert_offset {
            let u16_at = |off: usize| -> Option<u16> {
                Some(u16::from_le_bytes(bytes.get(off..off + 2)?.try_into().ok()?))
            };
            let has_remap = meshlet_count > 1
                && bytes.len() >= vert_offset.saturating_add((total_verts as usize).saturating_mul(2));

            if meshlet_count == 1 && !has_remap {
                let mut indices = Vec::with_capacity(total_tris * 3);
                let mut ok = true;
                for t in 0..total_tris {
                    let pw = u32_at(prim_offset + t * 4)?;
                    let i0 = pw & 0x7f;
                    let i1 = (pw >> 7) & 0x7f;
                    let i2 = (pw >> 14) & 0x7f;
                    if i0 >= vertex_count || i1 >= vertex_count || i2 >= vertex_count {
                        ok = false;
                        break;
                    }
                    indices.push(i0);
                    indices.push(i1);
                    indices.push(i2);
                }
                if ok && !indices.is_empty() {
                    return Some(indices);
                }
            } else if has_remap {
                let mut indices = Vec::with_capacity(total_tris * 3);
                let mut ok = true;
                for m in 0..meshlet_count {
                    let w = u32_at(16 + m * 16)?;
                    let vert_start = (w & 0xffff) as usize;
                    let prim_start = (w >> 16) as usize;
                    let prim_end = if m + 1 < meshlet_count {
                        (u32_at(16 + (m + 1) * 16)? >> 16) as usize
                    } else {
                        total_tris
                    };
                    if prim_start > prim_end || prim_end > total_tris {
                        ok = false;
                        break;
                    }
                    for t in prim_start..prim_end {
                        let pw = u32_at(prim_offset + t * 4)?;
                        let local = [(pw & 0x7f) as usize, ((pw >> 7) & 0x7f) as usize, ((pw >> 14) & 0x7f) as usize];
                        for &l in &local {
                            let Some(g) = u16_at(vert_offset + (vert_start + l) * 2) else {
                                ok = false;
                                break;
                            };
                            let g = u32::from(g);
                            if g >= vertex_count {
                                ok = false;
                                break;
                            }
                            indices.push(g);
                        }
                        if !ok {
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                }
                if ok && !indices.is_empty() {
                    return Some(indices);
                }
            }
        }
    }

    // Fallback: legacy explicit-offset meshlet table layout (unit test compatibility).
    let u16_at = |off: usize| -> Option<u16> { Some(u16::from_le_bytes(bytes.get(off..off + 2)?.try_into().ok()?)) };
    let meshlet_count = d0 as usize;
    let prim_offset = u32_at(4)? as usize;
    let vert_offset = u32_at(8)? as usize;
    if meshlet_count == 0 || meshlet_count > (1 << 20) {
        return None;
    }
    let table_end = 16usize.checked_add(meshlet_count.checked_mul(16)?)?;
    if bytes.len() < table_end {
        return None;
    }

    let mut indices = Vec::new();
    for m in 0..meshlet_count {
        let e = 16 + m * 16;
        let prim_start = u32_at(e)? as usize;
        let prim_count = u32_at(e + 4)? as usize;
        let vert_start = u32_at(e + 8)? as usize;
        let vert_count = u32_at(e + 12)? as usize;
        if prim_count == 0 || vert_count == 0 {
            continue;
        }
        // (A count from title memory: reserve no more than the stream can hold.)
        indices.reserve(prim_count.saturating_mul(3).min(1 << 20));
        for p in 0..prim_count {
            let pw = u32_at(prim_offset.checked_add((prim_start + p).checked_mul(4)?)?)?;
            let local = [(pw & 0x7f) as usize, ((pw >> 7) & 0x7f) as usize, ((pw >> 14) & 0x7f) as usize];
            if local.iter().any(|&l| l >= vert_count) {
                return None;
            }
            let mut global = [0u32; 3];
            for (k, &l) in local.iter().enumerate() {
                let g = u32::from(u16_at(vert_offset.checked_add((vert_start + l).checked_mul(2)?)?)?);
                if g >= vertex_count {
                    return None;
                }
                global[k] = g;
            }
            indices.extend_from_slice(&global);
        }
    }
    (!indices.is_empty()).then_some(indices)
}

/// Decodes triangle indices from raw index buffer bytes (`UNKNOWN`, `R16_UINT`, `R32_UINT`, or `MESHLET_INDEX_53`).
pub fn decode_indices(bytes: &[u8], index_format: u32, index_count: u32, vertex_count: u32) -> Option<Vec<u32>> {
    match index_format {
        fmt::UNKNOWN => {
            let n = (vertex_count / 3) * 3;
            (n > 0).then(|| (0..n).collect())
        }
        fmt::R16_UINT => {
            let n = ((index_count as usize) / 3) * 3;
            if n == 0 || bytes.len() < n * 2 {
                return None;
            }
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let idx = u32::from(u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]));
                if idx >= vertex_count {
                    return None;
                }
                out.push(idx);
            }
            Some(out)
        }
        fmt::R32_UINT => {
            let n = ((index_count as usize) / 3) * 3;
            if n == 0 || bytes.len() < n * 4 {
                return None;
            }
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let idx = u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().ok()?);
                if idx >= vertex_count {
                    return None;
                }
                out.push(idx);
            }
            Some(out)
        }
        fmt::MESHLET_INDEX_53 => {
            let res = decode_meshlet53_indices(bytes, vertex_count);
            if res.is_none() {
                static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
                    let n = (bytes.len() / 4).min(24);
                    let dwords: Vec<String> = (0..n)
                        .map(|i| {
                            let w = u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
                            format!("{w:#010x}")
                        })
                        .collect();
                    tracing::info!(
                        index_count,
                        vertex_count,
                        byte_len = bytes.len(),
                        dwords = dwords.join(" "),
                        "dxr_geom: index=53 sample (failed decode)"
                    );
                }
            }
            res
        }
        _ => None,
    }
}

/// Extracts exact unquantized `f32x3` triangles from an unpacked console
/// bottom-level acceleration structure (64-byte header + 64-byte triangle leaf
/// nodes, as documented in `docs/fork-ray-tracing.md` and `victory-shader/src/bvh.rs`).
///
/// Each 64-byte triangle leaf node holds up to 5 `f32x3` vertices at bytes
/// `0..60` and a triangle-id/order word at bytes `60..64` (1 byte per triangle
/// `k in 0..4`: bits `1:0` = vertex index of barycentric I, bits `3:2` = vertex
/// index of barycentric J; `TRIANGLE_VERTICES[k]` selects 3 of the 5 vertices).
pub fn extract_console_bvh_triangles(bvh_bytes: &[u8]) -> Option<DecodedMesh> {
    const HEADER: usize = 64;
    const NODE: usize = 64;
    const TRI_VERTS: [[usize; 3]; 4] = [[0, 1, 2], [1, 3, 2], [2, 3, 4], [2, 4, 0]];

    if bvh_bytes.len() < HEADER {
        return None;
    }
    let u32_at = |off: usize| -> Option<u32> { Some(u32::from_le_bytes(bvh_bytes.get(off..off + 4)?.try_into().ok()?)) };

    let magic = u32_at(0)?;
    let version = magic & 0xffff;
    let flags = magic >> 16;
    // Version 6, bottom-level (0x8000), unpacked (not dehydrated 0x0100).
    if version != 6 || (flags & 0x8000) == 0 || (flags & 0x0100) != 0 {
        return None;
    }
    let leaf_count = u32_at(12)? as usize;
    let leaf_offset = u32_at(52)? as usize;
    if leaf_count == 0 || leaf_offset < HEADER {
        return None;
    }
    let end = leaf_offset.checked_add(leaf_count.checked_mul(NODE)?)?;
    if end > bvh_bytes.len() {
        return None;
    }

    let mut vertices = Vec::with_capacity(leaf_count * 3);
    let mut indices = Vec::with_capacity(leaf_count * 3);

    for n in 0..leaf_count {
        let base = leaf_offset + n * NODE;
        let id_word = u32_at(base + 60)?;
        let mut verts = [[0.0f32; 3]; 5];
        for (vi, v) in verts.iter_mut().enumerate() {
            let vo = base + vi * 12;
            *v = [
                f32::from_bits(u32_at(vo)?),
                f32::from_bits(u32_at(vo + 4)?),
                f32::from_bits(u32_at(vo + 8)?),
            ];
        }
        // Triangle 0 is always present; triangles 1..4 are present when their
        // byte in `id_word` is non-zero or has distinct non-degenerate vertices.
        for (k, &tv) in TRI_VERTS.iter().enumerate() {
            let tri_byte = (id_word >> (k * 8)) & 0xff;
            if k > 0 && tri_byte == 0 {
                continue;
            }
            let i_slot = (tri_byte & 3) as usize;
            let j_slot = ((tri_byte >> 2) & 3) as usize;
            let (p0, p1, p2) = if i_slot < 3 && j_slot < 3 && i_slot != j_slot {
                let k_slot = 3 - i_slot - j_slot;
                (verts[tv[k_slot]], verts[tv[i_slot]], verts[tv[j_slot]])
            } else {
                (verts[tv[0]], verts[tv[1]], verts[tv[2]])
            };
            if ![p0, p1, p2].iter().flatten().all(|c| c.is_finite()) {
                continue;
            }
            // Skip zero-area / unused degenerate slots.
            let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let cx = e1[1] * e2[2] - e1[2] * e2[1];
            let cy = e1[2] * e2[0] - e1[0] * e2[2];
            let cz = e1[0] * e2[1] - e1[1] * e2[0];
            if cx * cx + cy * cy + cz * cz <= 0.0 {
                continue;
            }
            let base_idx = vertices.len() as u32;
            vertices.push(p0);
            vertices.push(p1);
            vertices.push(p2);
            indices.push(base_idx);
            indices.push(base_idx + 1);
            indices.push(base_idx + 2);
        }
    }

    (!indices.is_empty()).then_some(DecodedMesh { vertices, indices, opaque: true })
}

/// Attempts to decode a `rtcores::Geometry` description from live title memory,
/// returning `Err(reason)` on failure for diagnostics.
///
/// # Safety
/// The addresses inside `g` must point to readable title memory.
pub unsafe fn decode_geometry_from_title_result(g: &rtcores::Geometry) -> Result<DecodedMesh, &'static str> {
    if g.kind != 0 || g.vertex_count == 0 || g.vertex_buffer < 0x1_0000 {
        return Err("invalid_header");
    }
    let stride = match g.vertex_format {
        fmt::R32G32B32_FLOAT => (g.vertex_stride as usize).max(12),
        fmt::R32G32B32A32_FLOAT => (g.vertex_stride as usize).max(16),
        fmt::R16G16B16A16_FLOAT
        | fmt::R16G16B16A16_UNORM
        | fmt::R16G16B16A16_SNORM
        | fmt::QUANTIZED_16 => (g.vertex_stride as usize).max(8),
        _ => return Err("unsupported_vfmt"),
    };
    let vlen = (g.vertex_count as usize).checked_mul(stride).ok_or("vlen_overflow")?;
    if vlen > (128 << 20) {
        return Err("vlen_huge");
    }
    let mut vbuf = vec![0u8; vlen];
    if !crate::host::read_into(g.vertex_buffer as *const u8, &mut vbuf) {
        return Err("vbuf_unreadable");
    }
    let transform = if g.transform >= 0x1_0000 {
        let mut tbytes = [0u8; 48];
        if !crate::host::read_into(g.transform as *const u8, &mut tbytes) {
            return Err("xform_unreadable");
        }
        let mut m = [0.0f32; 12];
        for i in 0..12 {
            m[i] = f32::from_le_bytes(tbytes[i * 4..i * 4 + 4].try_into().map_err(|_| "xform_bytes")?);
        }
        Some(m)
    } else {
        None
    };
    let vertices = decode_vertices(&vbuf, g.vertex_format, g.vertex_count, stride, transform.as_ref())
        .ok_or("vdecode_failed")?;

    let indices = if g.index_format == fmt::UNKNOWN || g.index_buffer < 0x1_0000 {
        decode_indices(&[], fmt::UNKNOWN, g.vertex_count, g.vertex_count).ok_or("nonindexed_failed")?
    } else {
        let ilen = match g.index_format {
            fmt::R16_UINT => (g.index_count as usize).checked_mul(2).filter(|&n| n <= 128 << 20).ok_or("ilen_huge")?,
            fmt::R32_UINT => (g.index_count as usize).checked_mul(4).filter(|&n| n <= 128 << 20).ok_or("ilen_huge")?,
            fmt::MESHLET_INDEX_53 => {
                let mut hdr = [0u8; 16];
                if !crate::host::read_into(g.index_buffer as *const u8, &mut hdr) {
                    return Err("ihdr_unreadable");
                }
                let meshlets = (u32::from_le_bytes(hdr[0..4].try_into().unwrap()) & 0x7fff_ffff) as usize;
                let tris = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
                let verts = u32::from_le_bytes(hdr[8..12].try_into().unwrap()) as usize;
                let needed = 16usize
                    .saturating_add(meshlets.saturating_mul(16))
                    .saturating_add(tris.saturating_mul(4))
                    .saturating_add(if meshlets > 1 { verts.saturating_mul(2) } else { 0 });
                needed.max(64).min(64 << 20)
            }
            _ => return Err("unsupported_ifmt"),
        };
        let mut ibuf = vec![0u8; ilen];
        if !crate::host::read_into(g.index_buffer as *const u8, &mut ibuf) {
            return Err("ibuf_unreadable");
        }
        decode_indices(&ibuf, g.index_format, g.index_count, g.vertex_count).ok_or("idecode_failed")?
    };

    Ok(DecodedMesh {
        vertices,
        indices,
        opaque: (g.flags & rtcores::OPAQUE) != 0,
    })
}

/// Attempts to decode a `rtcores::Geometry` description from live title memory.
///
/// # Safety
/// The addresses inside `g` must point to readable title memory (or be invalid,
/// in which case `read_into` returns false and this returns `None`).
pub unsafe fn decode_geometry_from_title(g: &rtcores::Geometry) -> Option<DecodedMesh> {
    unsafe { decode_geometry_from_title_result(g) }.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_meshlet53_indices() {
        // 1 meshlet: 2 triangles (0,1,2) and (1,3,2), local->global table [10, 20, 30, 40].
        let mut buf = Vec::new();
        let prim_off = 32u32;
        let vert_off = 40u32;
        // Header (16B)
        buf.extend_from_slice(&1u32.to_le_bytes()); // meshlet_count = 1
        buf.extend_from_slice(&prim_off.to_le_bytes());
        buf.extend_from_slice(&vert_off.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        // Meshlet 0 (16B): prim_start=0, prim_count=2, vert_start=0, vert_count=4
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&4u32.to_le_bytes());
        // Packed triangles at offset 32: (0,1,2) and (1,3,2)
        let tri0 = 0u32 | (1 << 7) | (2 << 14);
        let tri1 = 1u32 | (3 << 7) | (2 << 14);
        buf.extend_from_slice(&tri0.to_le_bytes());
        buf.extend_from_slice(&tri1.to_le_bytes());
        // Local->global u16 table at offset 40
        for g in [10u16, 20, 30, 40] {
            buf.extend_from_slice(&g.to_le_bytes());
        }
        let idx = decode_meshlet53_indices(&buf, 64).expect("meshlet53 decode");
        assert_eq!(idx, vec![10, 20, 30, 20, 40, 30]);
    }

    #[test]
    fn extracts_console_bvh_triangle_leaf_nodes() {
        // 64B header + 1 leaf node (64B) holding 2 triangles (v0,v1,v2) and (v1,v3,v2).
        let mut bvh = vec![0u8; 128];
        // Header: version 6 | bottom-level 0x8000 | rehydrated 0x0002
        bvh[0..4].copy_from_slice(&((0x8002u32 << 16) | 6).to_le_bytes());
        bvh[4..8].copy_from_slice(&2u32.to_le_bytes()); // size in nodes
        bvh[12..16].copy_from_slice(&1u32.to_le_bytes()); // leaf_count = 1
        bvh[52..56].copy_from_slice(&64u32.to_le_bytes()); // leaf_offset = 64

        // Leaf node at offset 64: 5 vertices (v0..v4)
        let verts: [[f32; 3]; 5] = [
            [0.0, 0.0, 5.0],
            [2.0, 0.0, 5.0],
            [0.0, 2.0, 5.0],
            [2.0, 2.0, 5.0],
            [0.0, 0.0, 0.0],
        ];
        for (i, v) in verts.iter().enumerate() {
            let o = 64 + i * 12;
            bvh[o..o + 4].copy_from_slice(&v[0].to_bits().to_le_bytes());
            bvh[o + 4..o + 8].copy_from_slice(&v[1].to_bits().to_le_bytes());
            bvh[o + 8..o + 12].copy_from_slice(&v[2].to_bits().to_le_bytes());
        }
        // id_word: tri0 (i=1, j=2 -> byte 0x09), tri1 (i=1, j=2 -> byte 0x09), tri2/3 unused (0)
        let id_word = 0x09u32 | (0x09u32 << 8);
        bvh[124..128].copy_from_slice(&id_word.to_le_bytes());

        let mesh = extract_console_bvh_triangles(&bvh).expect("extract console leaf");
        assert_eq!(mesh.indices.len(), 6, "2 triangles = 6 indices");
        assert_eq!(mesh.vertices[0], [0.0, 0.0, 5.0]);
        assert_eq!(mesh.vertices[1], [2.0, 0.0, 5.0]);
        assert_eq!(mesh.vertices[2], [0.0, 2.0, 5.0]);
        assert_eq!(mesh.vertices[3], [2.0, 0.0, 5.0]);
        assert_eq!(mesh.vertices[4], [2.0, 2.0, 5.0]);
        assert_eq!(mesh.vertices[5], [0.0, 2.0, 5.0]);
    }
}
