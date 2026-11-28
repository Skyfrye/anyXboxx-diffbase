//! The interface's typefaces (DefineFont3 in the game's `gfxfontlib_efigs.gfx`) and text turned
//! into outlines with them (port of `fonte_jogo.py`). The font file comes from the player's copy
//! of the game and is only kept in memory.

use std::collections::HashMap;

use crate::pyfmt;

/// DefineFont3: a 1024-unit em square in twips.
pub const EM: i64 = 1024 * 20;

struct Bits<'a> {
    d: &'a [u8],
    byte: usize,
    bit: u32,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8], pos: usize) -> Self {
        Bits {
            d,
            byte: pos,
            bit: 0,
        }
    }

    fn u(&mut self, n: u32) -> i64 {
        let mut v = 0i64;
        for _ in 0..n {
            let b = self.d.get(self.byte).copied().unwrap_or(0);
            v = (v << 1) | i64::from((b >> (7 - self.bit)) & 1);
            self.bit += 1;
            if self.bit == 8 {
                self.bit = 0;
                self.byte += 1;
            }
        }
        v
    }

    fn s(&mut self, n: u32) -> i64 {
        let v = self.u(n);
        if n > 0 && v & (1 << (n - 1)) != 0 {
            v - (1 << n)
        } else {
            v
        }
    }
}

type Point = (i64, i64);

/// A segment of an outline: start, control point (curves), end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seg {
    pub x0: i64,
    pub y0: i64,
    pub c: Option<Point>,
    pub x1: i64,
    pub y1: i64,
}

struct Edge {
    seg: Seg,
    f0: i64,
    f1: i64,
}

fn glyph_edges(data: &[u8], pos: usize) -> Vec<Edge> {
    let mut b = Bits::new(data, pos);
    let nf = b.u(4) as u32;
    let nl = b.u(4) as u32;
    let (mut x, mut y, mut f0, mut f1) = (0i64, 0i64, 0i64, 0i64);
    let mut edges = Vec::new();
    // A glyph is a few hundred records; the bound only stops a damaged file.
    for _ in 0..100_000 {
        if b.u(1) == 0 {
            let nn = b.u(1);
            let ls = b.u(1);
            let fs1 = b.u(1);
            let fs0 = b.u(1);
            let mv = b.u(1);
            if nn == 0 && ls == 0 && fs1 == 0 && fs0 == 0 && mv == 0 {
                break;
            }
            if mv != 0 {
                let n = b.u(5) as u32;
                x = b.s(n);
                y = b.s(n);
            }
            if fs0 != 0 {
                f0 = b.u(nf);
            }
            if fs1 != 0 {
                f1 = b.u(nf);
            }
            if ls != 0 {
                b.u(nl);
            }
        } else if b.u(1) != 0 {
            let n = b.u(4) as u32 + 2;
            let (dx, dy) = if b.u(1) != 0 {
                let dx = b.s(n);
                (dx, b.s(n))
            } else if b.u(1) != 0 {
                (0, b.s(n))
            } else {
                (b.s(n), 0)
            };
            edges.push(Edge {
                seg: Seg {
                    x0: x,
                    y0: y,
                    c: None,
                    x1: x + dx,
                    y1: y + dy,
                },
                f0,
                f1,
            });
            x += dx;
            y += dy;
        } else {
            let n = b.u(4) as u32 + 2;
            let (cx, cy, ax, ay) = (b.s(n), b.s(n), b.s(n), b.s(n));
            let c = (x + cx, y + cy);
            edges.push(Edge {
                seg: Seg {
                    x0: x,
                    y0: y,
                    c: Some(c),
                    x1: c.0 + ax,
                    y1: c.1 + ay,
                },
                f0,
                f1,
            });
            x = c.0 + ax;
            y = c.1 + ay;
        }
    }
    edges
}

/// The filled segments joined into closed outlines (twips).
fn contours(edges: &[Edge]) -> Vec<Vec<Seg>> {
    let mut segs: Vec<Seg> = edges.iter().filter(|e| e.f1 != 0).map(|e| e.seg).collect();
    segs.extend(
        edges
            .iter()
            .filter(|e| e.f0 != 0 && e.f1 == 0)
            .map(|e| Seg {
                x0: e.seg.x1,
                y0: e.seg.y1,
                c: e.seg.c,
                x1: e.seg.x0,
                y1: e.seg.y0,
            }),
    );
    let mut by_start: HashMap<Point, Vec<usize>> = HashMap::new();
    for (i, s) in segs.iter().enumerate() {
        by_start.entry((s.x0, s.y0)).or_default().push(i);
    }
    let mut used = vec![false; segs.len()];
    let mut out = Vec::new();
    for i in 0..segs.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let s = segs[i];
        let mut lp = vec![s];
        let start = (s.x0, s.y0);
        let mut cur = (s.x1, s.y1);
        while cur != start {
            let next = by_start
                .get(&cur)
                .and_then(|l| l.iter().copied().find(|&t| !used[t]));
            let Some(t) = next else { break };
            used[t] = true;
            lp.push(segs[t]);
            cur = (segs[t].x1, segs[t].y1);
        }
        out.push(lp);
    }
    out
}

pub struct Font {
    pub glyphs: HashMap<char, Vec<Vec<Seg>>>,
    pub advance: HashMap<char, i64>,
    pub ascent: f64,
}

fn u16_at(d: &[u8], p: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*d.get(p)?, *d.get(p + 1)?]))
}

fn u32_at(d: &[u8], p: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *d.get(p)?,
        *d.get(p + 1)?,
        *d.get(p + 2)?,
        *d.get(p + 3)?,
    ]))
}

fn i16_at(d: &[u8], p: usize) -> Option<i64> {
    u16_at(d, p).map(|v| i64::from(v as i16))
}

/// The fonts of a font library (an uncompressed or CFX movie), by name.
pub fn load(swf: &[u8]) -> Option<HashMap<String, Font>> {
    let data = crate::rpf::raw_swf(swf)?;
    let mut b = Bits::new(&data, 8);
    let nbits = b.u(5) as usize;
    let mut pos = 8 + (5 + 4 * nbits).div_ceil(8) + 4;
    let mut fonts = HashMap::new();
    while pos < data.len() {
        let h = u16_at(&data, pos)?;
        let (code, mut ln) = (h >> 6, usize::from(h & 0x3F));
        pos += 2;
        if ln == 0x3F {
            ln = u32_at(&data, pos)? as usize;
            pos += 4;
        }
        if code == 75 {
            let (name, font) = font_at(&data, pos)?;
            fonts.insert(name, font);
        }
        pos += ln;
        if code == 0 {
            break;
        }
    }
    Some(fonts)
}

fn font_at(data: &[u8], p: usize) -> Option<(String, Font)> {
    let flags = *data.get(p + 2)?;
    let (wide_off, wide_codes, has_layout) =
        (flags & 0x08 != 0, flags & 0x04 != 0, flags & 0x80 != 0);
    let nl = usize::from(*data.get(p + 4)?);
    let raw_name = data.get(p + 5..p + 5 + nl)?;
    let trimmed = raw_name
        .iter()
        .rposition(|&c| c != 0)
        .map_or(&raw_name[..0], |e| &raw_name[..=e]);
    let name: String = trimmed.iter().map(|&c| char::from(c)).collect();
    let mut q = p + 5 + nl;
    let n = usize::from(u16_at(data, q)?);
    q += 2;
    let table = q;
    let size = if wide_off { 4 } else { 2 };
    let read = |at: usize| -> Option<usize> {
        if wide_off {
            u32_at(data, at).map(|v| v as usize)
        } else {
            u16_at(data, at).map(usize::from)
        }
    };
    let offsets: Vec<usize> = (0..n)
        .map(|i| read(table + i * size))
        .collect::<Option<_>>()?;
    let code_off = read(table + n * size)?;
    let codes_at = table + code_off;
    let (codes, after): (Vec<u32>, usize) = if wide_codes {
        let c = (0..n)
            .map(|i| u16_at(data, codes_at + 2 * i).map(u32::from))
            .collect::<Option<_>>()?;
        (c, codes_at + 2 * n)
    } else {
        (
            data.get(codes_at..codes_at + n)?
                .iter()
                .map(|&c| u32::from(c))
                .collect(),
            codes_at + n,
        )
    };
    let mut glyphs = HashMap::new();
    for (i, &c) in codes.iter().enumerate() {
        let ch = char::from_u32(c)?;
        glyphs.insert(ch, contours(&glyph_edges(data, table + offsets[i])));
    }
    let mut advance = HashMap::new();
    let mut ascent = EM as f64 * 0.8;
    if has_layout {
        ascent = i16_at(data, after)? as f64;
        for (i, &c) in codes.iter().enumerate() {
            advance.insert(char::from_u32(c)?, i16_at(data, after + 6 + 2 * i)?);
        }
    }
    Some((
        name,
        Font {
            glyphs,
            advance,
            ascent,
        },
    ))
}

/// Text as an outline (`text_outline`): the path, its advance, its box and the capital height.
pub struct Outline {
    pub d: String,
    pub w: f64,
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    pub cap: f64,
}

impl Font {
    pub fn outline(&self, s: &str, size: f64) -> Outline {
        let k = size / EM as f64;
        let mut d = String::new();
        let mut x = 0.0f64;
        let (mut xs, mut ys) = (Vec::new(), Vec::new());
        for ch in s.chars() {
            for lp in self.glyphs.get(&ch).map_or(&[][..], |g| &g[..]) {
                for (j, seg) in lp.iter().enumerate() {
                    let (x0, y0, x1, y1) =
                        (seg.x0 as f64, seg.y0 as f64, seg.x1 as f64, seg.y1 as f64);
                    if j == 0 {
                        d += &format!("M{} {}", pyfmt::f(x + x0 * k, 2), pyfmt::f(y0 * k, 2));
                    }
                    match seg.c {
                        Some((cx, cy)) => {
                            d += &format!(
                                "Q{} {} {} {}",
                                pyfmt::f(x + cx as f64 * k, 2),
                                pyfmt::f(cy as f64 * k, 2),
                                pyfmt::f(x + x1 * k, 2),
                                pyfmt::f(y1 * k, 2)
                            );
                        }
                        None => {
                            d += &format!("L{} {}", pyfmt::f(x + x1 * k, 2), pyfmt::f(y1 * k, 2))
                        }
                    }
                    xs.push(x + x0 * k);
                    xs.push(x + x1 * k);
                    ys.push(y0 * k);
                    ys.push(y1 * k);
                }
                d.push('Z');
            }
            x += self.advance.get(&ch).map_or(EM as f64 * 0.5, |&a| a as f64) * k;
        }
        let min = |v: &[f64]| v.iter().copied().fold(f64::INFINITY, f64::min);
        let max = |v: &[f64]| v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        Outline {
            w: x,
            x0: min(&xs),
            x1: max(&xs),
            y0: min(&ys),
            y1: max(&ys),
            cap: self.cap() * k,
            d,
        }
    }

    /// The height of `H` (`font_cap`).
    fn cap(&self) -> f64 {
        let ys: Vec<i64> = self
            .glyphs
            .get(&'H')
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|s| [s.y0, s.y1])
            .collect();
        match ys.iter().min() {
            Some(&m) => -m as f64,
            None => self.ascent * 0.7,
        }
    }
}
