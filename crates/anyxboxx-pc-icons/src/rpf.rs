//! Finding files in an RPF9 archive without its index (port of `rpf9_garimpo.py`): the index is
//! encrypted, the contents are not. Each file is one or more plain zlib streams aligned on 16
//! bytes; a large file is a chain of 64 KiB blocks (a block that inflates to exactly 65,536 bytes
//! goes on in the next aligned stream). Only reads.

use flate2::{Decompress, FlushDecompress, Status};

/// The size a block of a chained file inflates to.
pub const FULL: usize = 65536;
/// How much compressed input one stream may take (`inflate_at`'s limit in the Python tool).
pub const LIMIT: usize = 4 * FULL;

/// Inflates the zlib stream at `off` (input taken from at most `limit` bytes): the bytes and how
/// many compressed bytes the stream used. `None` when no whole stream starts there.
pub fn inflate_at(m: &[u8], off: usize, limit: usize) -> Option<(Vec<u8>, usize)> {
    let end = off.checked_add(limit)?.min(m.len());
    let input = m.get(off..end)?;
    let mut d = Decompress::new(true);
    let mut out = Vec::with_capacity(4 * input.len().min(FULL));
    loop {
        if out.capacity() - out.len() < FULL {
            out.reserve(FULL);
        }
        let before_in = d.total_in();
        let before_out = d.total_out();
        let at = d.total_in() as usize;
        let status = d
            .decompress_vec(&input[at..], &mut out, FlushDecompress::None)
            .ok()?;
        match status {
            Status::StreamEnd => return Some((out, d.total_in() as usize)),
            Status::Ok | Status::BufError => {
                if d.total_in() == before_in && d.total_out() == before_out {
                    // Input used up (or no progress) before the stream ended.
                    return None;
                }
            }
        }
    }
}

/// One file found: where its first stream starts and its bytes (blocks joined).
pub struct Found {
    pub offset: usize,
    pub data: Vec<u8>,
}

/// Every file of the archive, in order (`carve` of the Python tool). `visit` sees each one and
/// returns `false` to stop.
pub fn carve(m: &[u8], mut visit: impl FnMut(Found) -> bool) {
    let Some(toc) = m.get(4..8) else { return };
    let toc_end = u32::from_le_bytes([toc[0], toc[1], toc[2], toc[3]]) as usize;
    let mut pos = (toc_end + 15) & !15;
    while pos + 1 < m.len() {
        // The Python tool searches `\x78[\x01\x5e\x9c\xda]` and keeps the aligned hits only.
        let off = pos;
        if !(m[off] == 0x78 && matches!(m[off + 1], 0x01 | 0x5e | 0x9c | 0xda)) {
            pos += 16;
            continue;
        }
        let Some((out, used)) = inflate_at(m, off, LIMIT).filter(|(out, _)| out.len() >= 16) else {
            pos = off + 16;
            continue;
        };
        let mut data = out;
        let mut last = data.len();
        let mut next = (off + used + 15) & !15;
        while last == FULL {
            let Some((more, used2)) = inflate_at(m, next, LIMIT) else {
                break;
            };
            last = more.len();
            data.extend_from_slice(&more);
            next = (next + used2 + 15) & !15;
        }
        if !visit(Found { offset: off, data }) {
            return;
        }
        pos = next;
    }
}

/// An uncompressed SWF of a GFX/CFX file (`raw` of `preparar.py`): CFX is zlib after 8 bytes.
pub fn raw_swf(data: &[u8]) -> Option<Vec<u8>> {
    if data.starts_with(b"CFX") {
        let mut out = data.get(..8)?.to_vec();
        let mut d = flate2::read::ZlibDecoder::new(data.get(8..)?);
        std::io::Read::read_to_end(&mut d, &mut out).ok()?;
        Some(out)
    } else {
        Some(data.to_vec())
    }
}

/// Whether `data` starts like a Scaleform movie.
pub fn is_gfx(data: &[u8]) -> bool {
    data.starts_with(b"GFX") || data.starts_with(b"CFX")
}

/// Whether `needle` is somewhere in `hay`.
pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(9));
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn archive(files: &[Vec<u8>]) -> (Vec<u8>, Vec<usize>) {
        let mut m = vec![0u8; 32];
        m[4..8].copy_from_slice(&20u32.to_le_bytes());
        let mut offsets = Vec::new();
        for f in files {
            while m.len() % 16 != 0 {
                m.push(0);
            }
            offsets.push(m.len());
            for (i, block) in f.chunks(FULL).enumerate() {
                if i > 0 {
                    while m.len() % 16 != 0 {
                        m.push(0);
                    }
                }
                m.extend(zlib(block));
            }
        }
        m.extend([0u8; 16]);
        (m, offsets)
    }

    #[test]
    fn single_and_chained_files_are_found_where_they_start() {
        let small: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        let big: Vec<u8> = (0..(FULL * 2 + 5000) as u32)
            .map(|i| (i % 251) as u8)
            .collect();
        let (m, offsets) = archive(&[small.clone(), big.clone()]);
        let mut seen = Vec::new();
        carve(&m, |f| {
            seen.push((f.offset, f.data));
            true
        });
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], (offsets[0], small));
        assert_eq!(seen[1], (offsets[1], big));
    }

    #[test]
    fn a_stream_cut_short_is_not_a_stream() {
        let z = zlib(&[1u8; 5000]);
        assert!(inflate_at(&z, 0, z.len()).is_some());
        assert!(inflate_at(&z, 0, z.len() - 3).is_none());
        let (out, used) = inflate_at(&[z.clone(), vec![0; 40]].concat(), 0, LIMIT).unwrap();
        assert_eq!((out.len(), used), (5000, z.len()));
    }
}
