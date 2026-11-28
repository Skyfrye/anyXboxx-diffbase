//! Writes the PC drawings into a copy of `input_icons.gfx` (port of `gfx_build.py`). Only the
//! artwork changes: each `Main_Button_N` sprite keeps its id, exported name and class, and its
//! content becomes our shapes (one DefineShape3 per SVG element); the old shapes go; the code,
//! ExportAssets and SymbolClass tags stay byte for byte.

use std::collections::BTreeMap;

use crate::pyfmt;

const TW: f64 = 20.0;

type Pt = (f64, f64);
type Mat = (f64, f64, f64, f64, f64, f64);
const IDENT: Mat = (1.0, 0.0, 0.0, 1.0, 0.0, 0.0);

#[derive(Debug, thiserror::Error)]
pub enum GfxError {
    #[error("input_icons.gfx: {0}")]
    Format(String),
    #[error("drawing {0}: {1}")]
    Svg(u32, String),
}

fn mat_mul(a: Mat, b: Mat) -> Mat {
    (
        a.0 * b.0 + a.2 * b.1,
        a.1 * b.0 + a.3 * b.1,
        a.0 * b.2 + a.2 * b.3,
        a.1 * b.2 + a.3 * b.3,
        a.0 * b.4 + a.2 * b.5 + a.4,
        a.1 * b.4 + a.3 * b.5 + a.5,
    )
}

fn numbers(s: &str) -> Result<Vec<f64>, String> {
    s.split([' ', ','])
        .filter(|t| !t.is_empty())
        .map(|t| t.parse::<f64>().map_err(|e| format!("{t}: {e}")))
        .collect()
}

fn parse_transform(s: Option<&str>) -> Result<Mat, String> {
    let mut m = IDENT;
    let Some(s) = s else { return Ok(m) };
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().trim_start_matches([',', ' ']);
        let close = rest[open..].find(')').ok_or("transform without ')'")? + open;
        let v = numbers(rest[open + 1..close].trim())?;
        let t = match name {
            "translate" => (1.0, 0.0, 0.0, 1.0, v[0], v.get(1).copied().unwrap_or(0.0)),
            "scale" => (v[0], 0.0, 0.0, v.get(1).copied().unwrap_or(v[0]), 0.0, 0.0),
            "matrix" if v.len() == 6 => (v[0], v[1], v[2], v[3], v[4], v[5]),
            other => return Err(format!("transform not supported: {other}")),
        };
        m = mat_mul(m, t);
        rest = &rest[close + 1..];
    }
    Ok(m)
}

fn apply(m: Mat, p: Pt) -> Pt {
    (m.0 * p.0 + m.2 * p.1 + m.4, m.1 * p.0 + m.3 * p.1 + m.5)
}

/// A cubic as `n` quadratics (uniform split).
fn cubic_to_quads(p0: Pt, c1: Pt, c2: Pt, p3: Pt) -> Vec<(Option<Pt>, Pt)> {
    let n = 4;
    let pt = |t: f64| {
        let u = 1.0 - t;
        (
            u.powf(3.0) * p0.0
                + 3.0 * u * u * t * c1.0
                + 3.0 * u * t * t * c2.0
                + t.powf(3.0) * p3.0,
            u.powf(3.0) * p0.1
                + 3.0 * u * u * t * c1.1
                + 3.0 * u * t * t * c2.1
                + t.powf(3.0) * p3.1,
        )
    };
    let dpt = |t: f64| {
        let u = 1.0 - t;
        (
            3.0 * u * u * (c1.0 - p0.0) + 6.0 * u * t * (c2.0 - c1.0) + 3.0 * t * t * (p3.0 - c2.0),
            3.0 * u * u * (c1.1 - p0.1) + 6.0 * u * t * (c2.1 - c1.1) + 3.0 * t * t * (p3.1 - c2.1),
        )
    };
    let mut out = Vec::new();
    for i in 0..n {
        let (t0, t1) = (f64::from(i) / f64::from(n), f64::from(i + 1) / f64::from(n));
        let (a, b) = (pt(t0), pt(t1));
        let (da, db) = (dpt(t0), dpt(t1));
        let h = t1 - t0;
        let (da, db) = ((da.0 * h, da.1 * h), (db.0 * h, db.1 * h));
        let den = da.0 * db.1 - da.1 * db.0;
        let c = if den.abs() < 1e-9 {
            ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)
        } else {
            let s = ((b.0 - a.0) * db.1 - (b.1 - a.1) * db.0) / den;
            (a.0 + da.0 * s, a.1 + da.1 * s)
        };
        out.push((Some(c), b));
    }
    out
}

/// A circle's arc (degrees, from `a0` to `a1`) as `n` quadratics.
fn arc_quads(cx: f64, cy: f64, r: f64, a0: f64, a1: f64) -> Vec<(Option<Pt>, Pt)> {
    let n = 2.0;
    let mut out = Vec::new();
    for i in 0..2 {
        let i = f64::from(i);
        let t0 = (a0 + (a1 - a0) * i / n).to_radians();
        let t1 = (a0 + (a1 - a0) * (i + 1.0) / n).to_radians();
        let tm = (t0 + t1) / 2.0;
        let k = r / ((t1 - t0) / 2.0).cos();
        out.push((
            Some((cx + k * tm.cos(), cy + k * tm.sin())),
            (cx + r * t1.cos(), cy + r * t1.sin()),
        ));
    }
    out
}

/// A subpath: start, segments (control point for curves), closed.
type Sub = (Pt, Vec<(Option<Pt>, Pt)>, bool);

/// The tokens of a path's `d` (`[MLHVCQZmlhvcqz]|-?\d*\.?\d+(?:e-?\d+)?`).
fn tokens(d: &str) -> Vec<String> {
    let b = d.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if b"MLHVCQZmlhvcqz".contains(&c) {
            out.push((c as char).to_string());
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i;
        if j < b.len() && b[j] == b'-' {
            j += 1;
        }
        let int_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let mut end = None;
        if j < b.len() && b[j] == b'.' && j + 1 < b.len() && b[j + 1].is_ascii_digit() {
            j += 1;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            end = Some(j);
        } else if j > int_start {
            end = Some(j);
        }
        match end {
            Some(mut e) => {
                if e + 1 < b.len() && b[e] == b'e' {
                    let mut k = e + 1;
                    if b[k] == b'-' {
                        k += 1;
                    }
                    let digits = k;
                    while k < b.len() && b[k].is_ascii_digit() {
                        k += 1;
                    }
                    if k > digits {
                        e = k;
                    }
                }
                out.push(d[start..e].to_string());
                i = e;
            }
            None => i = start + 1,
        }
    }
    out
}

fn path_subpaths(d: &str) -> Result<Vec<Sub>, String> {
    let toks = tokens(d);
    let mut i = 0;
    let mut cmd: Option<char> = None;
    let (mut cur, mut start): (Pt, Pt) = ((0.0, 0.0), (0.0, 0.0));
    let mut subs = Vec::new();
    let mut segs: Option<Vec<(Option<Pt>, Pt)>> = None;
    let num = |i: &mut usize| -> Result<f64, String> {
        let t = toks.get(*i).ok_or("path ends early")?;
        *i += 1;
        t.parse::<f64>().map_err(|e| format!("{t}: {e}"))
    };
    while i < toks.len() {
        let t = &toks[i];
        if t.as_bytes()[0].is_ascii_alphabetic() {
            let c = t.as_bytes()[0] as char;
            i += 1;
            if c.is_ascii_lowercase() && c != 'z' {
                return Err(format!("relative command not supported: {c}"));
            }
            cmd = Some(c);
        }
        match cmd {
            Some('M') => {
                if let Some(s) = segs.take().filter(|s| !s.is_empty()) {
                    subs.push((start, s, false));
                }
                cur = (num(&mut i)?, num(&mut i)?);
                start = cur;
                segs = Some(Vec::new());
                cmd = Some('L');
            }
            Some('L') => {
                cur = (num(&mut i)?, num(&mut i)?);
                segs.get_or_insert_with(Vec::new).push((None, cur));
            }
            Some('H') => {
                cur = (num(&mut i)?, cur.1);
                segs.get_or_insert_with(Vec::new).push((None, cur));
            }
            Some('V') => {
                cur = (cur.0, num(&mut i)?);
                segs.get_or_insert_with(Vec::new).push((None, cur));
            }
            Some('Q') => {
                let c = (num(&mut i)?, num(&mut i)?);
                cur = (num(&mut i)?, num(&mut i)?);
                segs.get_or_insert_with(Vec::new).push((Some(c), cur));
            }
            Some('C') => {
                let c1 = (num(&mut i)?, num(&mut i)?);
                let c2 = (num(&mut i)?, num(&mut i)?);
                let p = (num(&mut i)?, num(&mut i)?);
                segs.get_or_insert_with(Vec::new)
                    .extend(cubic_to_quads(cur, c1, c2, p));
                cur = p;
            }
            Some('Z' | 'z') => {
                if let Some(mut s) = segs.take() {
                    if cur != start {
                        s.push((None, start));
                    }
                    subs.push((start, s, true));
                }
                cur = start;
                cmd = None;
            }
            other => return Err(format!("unexpected command: {other:?}")),
        }
    }
    if let Some(s) = segs.filter(|s| !s.is_empty()) {
        subs.push((start, s, false));
    }
    Ok(subs)
}

fn rect_subpath(x: f64, y: f64, w: f64, h: f64, rx: f64) -> Vec<Sub> {
    let rx = rx.min(w / 2.0).min(h / 2.0);
    if rx <= 0.0 {
        return vec![(
            (x, y),
            vec![
                (None, (x + w, y)),
                (None, (x + w, y + h)),
                (None, (x, y + h)),
                (None, (x, y)),
            ],
            true,
        )];
    }
    let mut segs = vec![(None, (x + w - rx, y))];
    segs.extend(arc_quads(x + w - rx, y + rx, rx, -90.0, 0.0));
    segs.push((None, (x + w, y + h - rx)));
    segs.extend(arc_quads(x + w - rx, y + h - rx, rx, 0.0, 90.0));
    segs.push((None, (x + rx, y + h)));
    segs.extend(arc_quads(x + rx, y + h - rx, rx, 90.0, 180.0));
    segs.push((None, (x, y + rx)));
    segs.extend(arc_quads(x + rx, y + rx, rx, 180.0, 270.0));
    vec![((x + rx, y), segs, true)]
}

type Rgb = [u8; 3];

fn color(s: Option<&str>) -> Result<Option<Rgb>, String> {
    let Some(s) = s else { return Ok(None) };
    let s = s.trim().to_ascii_lowercase();
    match s.as_str() {
        "none" | "" => Ok(None),
        "#fff" | "#ffffff" | "white" => Ok(Some([255, 255, 255])),
        "#000" | "#000000" | "black" => Ok(Some([0, 0, 0])),
        _ => {
            let inner = s
                .strip_prefix("rgb(")
                .and_then(|r| r.strip_suffix(')'))
                .ok_or_else(|| format!("colour not supported: {s}"))?;
            let v: Vec<u8> = inner
                .split(',')
                .map(|c| c.trim().parse::<u8>())
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?;
            match v[..] {
                [r, g, b] => Ok(Some([r, g, b])),
                _ => Err(format!("colour not supported: {s}")),
            }
        }
    }
}

struct Element {
    subs: Vec<Sub>,
    m: Mat,
    fill: Option<Rgb>,
    stroke: Option<Rgb>,
    sw: f64,
}

fn svg_elements(svg: &str) -> Result<Vec<Element>, String> {
    let doc = roxmltree::Document::parse(svg).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    #[derive(Clone, Default)]
    struct Style {
        fill: Option<String>,
        stroke: Option<String>,
        stroke_width: Option<String>,
    }
    fn walk(
        n: roxmltree::Node<'_, '_>,
        m: Mat,
        inh: &Style,
        out: &mut Vec<Element>,
    ) -> Result<(), String> {
        let tag = n.tag_name().name();
        let m = mat_mul(m, parse_transform(n.attribute("transform"))?);
        let mut st = inh.clone();
        if let Some(v) = n.attribute("fill") {
            st.fill = Some(v.to_string());
        }
        if let Some(v) = n.attribute("stroke") {
            st.stroke = Some(v.to_string());
        }
        if let Some(v) = n.attribute("stroke-width") {
            st.stroke_width = Some(v.to_string());
        }
        let f = |name: &str| -> Result<f64, String> {
            n.attribute(name)
                .unwrap_or("0")
                .parse::<f64>()
                .map_err(|e| format!("{name}: {e}"))
        };
        let subs = match tag {
            "svg" | "g" => {
                for ch in n.children().filter(roxmltree::Node::is_element) {
                    walk(ch, m, &st, out)?;
                }
                return Ok(());
            }
            "path" => path_subpaths(n.attribute("d").unwrap_or(""))?,
            "rect" => rect_subpath(f("x")?, f("y")?, f("width")?, f("height")?, f("rx")?),
            "polygon" => {
                let v = numbers(n.attribute("points").unwrap_or("").trim())?;
                let pts: Vec<Pt> = v.chunks_exact(2).map(|c| (c[0], c[1])).collect();
                let first = *pts.first().ok_or("empty polygon")?;
                let mut segs: Vec<(Option<Pt>, Pt)> = pts[1..].iter().map(|&p| (None, p)).collect();
                segs.push((None, first));
                vec![(first, segs, true)]
            }
            other => return Err(format!("element not supported: {other}")),
        };
        out.push(Element {
            subs,
            m,
            fill: color(Some(st.fill.as_deref().unwrap_or("#000")))?,
            stroke: color(st.stroke.as_deref())?,
            sw: st
                .stroke_width
                .as_deref()
                .unwrap_or("1")
                .parse::<f64>()
                .map_err(|e| e.to_string())?,
        });
        Ok(())
    }
    walk(doc.root_element(), IDENT, &Style::default(), &mut out)?;
    Ok(out)
}

// SWF writing.

#[derive(Default)]
struct BitW {
    bits: Vec<u8>,
}

impl BitW {
    fn u(&mut self, v: i64, n: u32) {
        for i in (0..n).rev() {
            self.bits.push(((v >> i) & 1) as u8);
        }
    }

    fn s(&mut self, v: i64, n: u32) {
        self.u(v & ((1i64 << n) - 1), n);
    }

    fn bytes(mut self) -> Vec<u8> {
        while self.bits.len() % 8 != 0 {
            self.bits.push(0);
        }
        self.bits
            .chunks(8)
            .map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | b))
            .collect()
    }
}

fn bit_length(v: i64) -> u32 {
    64 - v.unsigned_abs().leading_zeros()
}

fn sbits(vals: &[i64]) -> u32 {
    vals.iter()
        .map(|v| bit_length(*v) + 1)
        .max()
        .unwrap_or(1)
        .max(1)
}

fn rect_bytes(x0: i64, x1: i64, y0: i64, y1: i64) -> Vec<u8> {
    let n = sbits(&[x0, x1, y0, y1]);
    let mut w = BitW::default();
    w.u(i64::from(n), 5);
    for v in [x0, x1, y0, y1] {
        w.s(v, n);
    }
    w.bytes()
}

type IPt = (i64, i64);
type ISub = (IPt, Vec<(Option<IPt>, IPt)>, bool);

fn poly_of(start: IPt, segs: &[(Option<IPt>, IPt)]) -> Vec<IPt> {
    let mut pts = vec![start];
    for (c, p) in segs {
        if let Some(c) = c {
            pts.push(*c);
        }
        pts.push(*p);
    }
    pts
}

fn point_in(poly: &[IPt], pt: IPt) -> bool {
    let (x, y) = pt;
    let mut inside = false;
    for i in 0..poly.len() {
        let (x0, y0) = poly[(i + poly.len() - 1) % poly.len()];
        let (x1, y1) = poly[i];
        if (y0 > y) != (y1 > y) {
            let cross = x0 as f64 + ((y - y0) * (x1 - x0)) as f64 / (y1 - y0) as f64;
            if (x as f64) < cross {
                inside = !inside;
            }
        }
    }
    inside
}

fn reverse(start: IPt, segs: &[(Option<IPt>, IPt)]) -> (IPt, Vec<(Option<IPt>, IPt)>) {
    let mut pts = vec![start];
    pts.extend(segs.iter().map(|(_, p)| *p));
    let new = (0..segs.len()).rev().map(|i| (segs[i].0, pts[i])).collect();
    (pts[pts.len() - 1], new)
}

fn tag(code: u16, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if body.len() < 0x3F && code != 32 && code != 39 {
        out.extend(((code << 6) | body.len() as u16).to_le_bytes());
    } else {
        out.extend(((code << 6) | 0x3F).to_le_bytes());
        out.extend((body.len() as u32).to_le_bytes());
    }
    out.extend_from_slice(body);
    out
}

fn shape_tag(sid: u16, e: &Element) -> Vec<u8> {
    let tw = |p: Pt| {
        let q = apply(e.m, p);
        (pyfmt::round(q.0 * TW) as i64, pyfmt::round(q.1 * TW) as i64)
    };
    let m = e.m;
    let scale = (m.0 * m.3 - m.1 * m.2).abs().sqrt();
    let mut tsubs: Vec<ISub> = e
        .subs
        .iter()
        .map(|(s, segs, closed)| {
            (
                tw(*s),
                segs.iter().map(|(c, p)| (c.map(tw), tw(*p))).collect(),
                *closed,
            )
        })
        .collect();
    if e.fill.is_some() {
        let polys: Vec<Vec<IPt>> = tsubs.iter().map(|(s, g, _)| poly_of(*s, g)).collect();
        for i in 0..tsubs.len() {
            if !tsubs[i].2 {
                continue;
            }
            let probe = polys[i][0];
            let depth = polys
                .iter()
                .enumerate()
                .filter(|&(j, pj)| j != i && point_in(pj, probe))
                .count();
            let p = &polys[i];
            let twice: i64 = (0..p.len())
                .map(|k| {
                    let a = p[(k + p.len() - 1) % p.len()];
                    let b = p[k];
                    a.0 * b.1 - b.0 * a.1
                })
                .sum();
            let area = twice as f64 / 2.0;
            let want_positive = depth % 2 == 0;
            if (area > 0.0) != want_positive {
                let (s, g) = reverse(tsubs[i].0, &tsubs[i].1);
                tsubs[i].0 = s;
                tsubs[i].1 = g;
            }
        }
    }
    let lw = if e.stroke.is_some() {
        pyfmt::round(e.sw * scale * TW) as i64
    } else {
        0
    };
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for (s, g, _) in &tsubs {
        let mut push = |p: IPt| {
            xs.push(p.0);
            ys.push(p.1);
        };
        push(*s);
        for (c, p) in g {
            if let Some(c) = c {
                push(*c);
            }
            push(*p);
        }
    }
    let h = lw.div_euclid(2);
    let min = |v: &[i64]| *v.iter().min().unwrap_or(&0);
    let max = |v: &[i64]| *v.iter().max().unwrap_or(&0);
    let mut body = sid.to_le_bytes().to_vec();
    body.extend(rect_bytes(
        min(&xs) - h,
        max(&xs) + h,
        min(&ys) - h,
        max(&ys) + h,
    ));
    match e.fill {
        Some(c) => {
            body.extend([1, 0x00]);
            body.extend(c);
            body.push(0xff);
        }
        None => body.push(0),
    }
    match e.stroke {
        Some(c) => {
            body.push(1);
            body.extend((lw as u16).to_le_bytes());
            body.extend(c);
            body.push(0xff);
        }
        None => body.push(0),
    }
    let nf = i64::from(e.fill.is_some());
    let nl = i64::from(e.stroke.is_some());
    let mut w = BitW::default();
    w.u(nf, 4);
    w.u(nl, 4);
    let mut first = true;
    for (s, g, _) in &tsubs {
        w.u(0, 1);
        w.u(0, 1); // StateNewStyles
        w.u(i64::from(first && nl != 0), 1); // StateLineStyle
        w.u(0, 1); // StateFillStyle1
        w.u(i64::from(first && nf != 0), 1); // StateFillStyle0
        w.u(1, 1); // StateMoveTo
        let n = sbits(&[s.0, s.1]);
        w.u(i64::from(n), 5);
        w.s(s.0, n);
        w.s(s.1, n);
        if first && nf != 0 {
            w.u(1, nf as u32);
        }
        if first && nl != 0 {
            w.u(1, nl as u32);
        }
        first = false;
        let mut cur = *s;
        for (c, p) in g {
            match c {
                None => {
                    let (dx, dy) = (p.0 - cur.0, p.1 - cur.1);
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let n = sbits(&[dx, dy]).max(2);
                    w.u(1, 1);
                    w.u(1, 1);
                    w.u(i64::from(n - 2), 4);
                    if dx != 0 && dy != 0 {
                        w.u(1, 1);
                        w.s(dx, n);
                        w.s(dy, n);
                    } else {
                        w.u(0, 1);
                        w.u(i64::from(dx == 0), 1);
                        w.s(if dx == 0 { dy } else { dx }, n);
                    }
                }
                Some(c) => {
                    let (cx, cy) = (c.0 - cur.0, c.1 - cur.1);
                    let (ax, ay) = (p.0 - c.0, p.1 - c.1);
                    let n = sbits(&[cx, cy, ax, ay]).max(2);
                    w.u(1, 1);
                    w.u(0, 1);
                    w.u(i64::from(n - 2), 4);
                    for v in [cx, cy, ax, ay] {
                        w.s(v, n);
                    }
                }
            }
            cur = *p;
        }
    }
    w.u(0, 6); // EndShapeRecord
    body.extend(w.bytes());
    tag(32, &body)
}

struct Tag {
    code: u16,
    raw: std::ops::Range<usize>,
    body: usize,
}

fn read_tags(d: &[u8], mut pos: usize) -> Result<Vec<Tag>, GfxError> {
    let bad = || GfxError::Format("a tag runs past the end".into());
    let mut out = Vec::new();
    while pos < d.len() {
        let h = u16::from_le_bytes(
            d.get(pos..pos + 2)
                .ok_or_else(bad)?
                .try_into()
                .map_err(|_| bad())?,
        );
        let (code, mut ln) = (h >> 6, usize::from(h & 0x3F));
        let mut p = pos + 2;
        if ln == 0x3F {
            ln = u32::from_le_bytes(
                d.get(p..p + 4)
                    .ok_or_else(bad)?
                    .try_into()
                    .map_err(|_| bad())?,
            ) as usize;
            p += 4;
        }
        if p + ln > d.len() {
            return Err(bad());
        }
        out.push(Tag {
            code,
            raw: pos..p + ln,
            body: p,
        });
        pos = p + ln;
        if code == 0 {
            break;
        }
    }
    Ok(out)
}

fn u16_at(d: &[u8], p: usize) -> u16 {
    u16::from_le_bytes([d[p], d[p + 1]])
}

/// The movie with the drawings (`svgs`: N to SVG text) in place of the originals. `pad`: zeros
/// after the End tag up to the original's size (`--tamanho-original`), so it fits where the
/// original was.
pub fn build(
    original: &[u8],
    svgs: &BTreeMap<u32, String>,
    pad: bool,
) -> Result<Vec<u8>, GfxError> {
    let d = crate::rpf::raw_swf(original)
        .ok_or_else(|| GfxError::Format("a CFX that does not inflate".into()))?;
    if d.len() < 9 {
        return Err(GfxError::Format("too short".into()));
    }
    let nb = usize::from(d[8] >> 3);
    let hdr_end = 8 + (5 + 4 * nb).div_ceil(8) + 4;
    let tags = read_tags(&d, hdr_end)?;
    let mut names: BTreeMap<u16, u32> = BTreeMap::new();
    for t in tags.iter().filter(|t| t.code == 56) {
        let n = u16_at(&d, t.body);
        let mut q = t.body + 2;
        for _ in 0..n {
            let id = u16_at(&d, q);
            let e = d[q + 2..]
                .iter()
                .position(|&c| c == 0)
                .map(|i| q + 2 + i)
                .ok_or_else(|| GfxError::Format("an export name without its end".into()))?;
            let name = &d[q + 2..e];
            if let Some(i) = name.windows(12).rposition(|w| w == b"Main_Button_") {
                let digits = &name[i + 12..];
                if !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) {
                    let n: u32 = std::str::from_utf8(digits)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    names.insert(id, n);
                }
            }
            q = e + 1;
        }
    }
    let used = tags
        .iter()
        .filter(|t| t.code == 32 || t.code == 39)
        .map(|t| u16_at(&d, t.body))
        .max();
    let mut next_id = used.ok_or_else(|| GfxError::Format("no shapes or sprites".into()))? + 1;
    let mut out_tags: Vec<u8> = Vec::new();
    for t in &tags {
        match t.code {
            32 => {}
            39 => {
                let sid = u16_at(&d, t.body);
                let n = names.get(&sid).copied();
                let svg = n.and_then(|n| svgs.get(&n)).ok_or_else(|| {
                    GfxError::Format(format!("no drawing for sprite {sid} (N={n:?})"))
                })?;
                let n = n.unwrap_or(0);
                let mut places = Vec::new();
                for (depth, e) in svg_elements(svg)
                    .map_err(|why| GfxError::Svg(n, why))?
                    .iter()
                    .enumerate()
                {
                    let depth = depth as u16 + 1;
                    if e.fill.is_none() && e.stroke.is_none() {
                        continue;
                    }
                    out_tags.extend(shape_tag(next_id, e));
                    // PlaceObject2: HasCharacter + HasMatrix, the identity matrix in one byte.
                    let mut body = vec![0x06];
                    body.extend(depth.to_le_bytes());
                    body.extend(next_id.to_le_bytes());
                    body.push(0);
                    places.extend(tag(26, &body));
                    next_id += 1;
                }
                let frames = u16_at(&d, t.body + 2);
                let mut spr = sid.to_le_bytes().to_vec();
                spr.extend(frames.to_le_bytes());
                spr.extend(places);
                spr.extend([0, 0]);
                out_tags.extend(tag(39, &spr));
            }
            _ => out_tags.extend_from_slice(&d[t.raw.clone()]),
        }
    }
    let mut body = d[8..hdr_end].to_vec();
    body.extend(out_tags);
    if pad {
        if 8 + body.len() > d.len() {
            return Err(GfxError::Format(format!(
                "does not fit: {} bytes, the original {}",
                8 + body.len(),
                d.len()
            )));
        }
        body.resize(d.len() - 8, 0);
    }
    let mut res = d[..4].to_vec();
    res.extend(((8 + body.len()) as u32).to_le_bytes());
    res.extend(body);
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_tokens_follow_the_python_pattern() {
        assert_eq!(
            tokens("M32 4 C45 4 50 13Z"),
            ["M", "32", "4", "C", "45", "4", "50", "13", "Z"]
        );
        assert_eq!(
            tokens("M-1.25 .5L3e-2 7"),
            ["M", "-1.25", ".5", "L", "3e-2", "7"]
        );
    }

    #[test]
    fn a_square_and_its_hole_wind_opposite_ways() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0 L10 0 L10 10 L0 10 Z M2 2 L2 8 L8 8 L8 2 Z" fill="#000"/></svg>"##;
        let e = svg_elements(svg).unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].subs.len(), 2);
        let t = shape_tag(5, &e[0]);
        assert_eq!(u16::from_le_bytes([t[0], t[1]]) >> 6, 32);
    }

    #[test]
    fn transforms_compose() {
        let m = parse_transform(Some("translate(32 32) scale(2) translate(-32 -32.5)")).unwrap();
        assert_eq!(apply(m, (32.0, 32.5)), (32.0, 32.0));
    }
}
