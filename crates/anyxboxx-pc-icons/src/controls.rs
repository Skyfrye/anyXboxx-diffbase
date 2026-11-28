//! The keyboard and mouse picture for the controls screen, in place of the controller drawing of
//! `platform.ttpf` (1024x512), in the same style: white body with a lilac shadow, thick black
//! outline, highlights, and the keys the game uses in glossy black with white letters (port of
//! `controle_pc.py`). Rasterised with resvg.

use crate::font::Font;
use crate::keys::Fonts;

pub const W: u32 = 1024;
pub const H: u32 = 512;
const INK: &str = "#0b0b0f";
const LILAC: &str = "#b9a6e6";
const LILAC_D: &str = "#8f78cc";
const OUT: f64 = 7.0;
const KOUT: f64 = 3.0;

/// The keys the game uses in this mapping: drawn black.
const USED: [&str; 18] = [
    "Esc", "Tab", "Q", "W", "R", "F", "A", "S", "D", "C", "V", "Shift", "Ctrl", "Space", "↑", "↓",
    "←", "→",
];

fn label(fonts: &Fonts<'_>, cx: f64, cy: f64, s: &str, cap: f64, fill: &str) -> String {
    if let Some(pts) = arrow_points(s, cap * 0.55) {
        let pts: Vec<String> = pts
            .iter()
            .map(|(x, y)| format!("{:.1},{:.1}", cx + x, cy + y))
            .collect();
        return format!("<polygon points=\"{}\" fill=\"{fill}\"/>", pts.join(" "));
    }
    if s == "Space" {
        return String::new();
    }
    let font: &Font = if s.chars().count() > 1 {
        fonts.wide
    } else {
        fonts.key
    };
    let o = font.outline(s, cap / 0.7);
    let dx = cx - (o.x0 + o.x1) / 2.0;
    let dy = cy + o.cap / 2.0;
    format!(
        "<path transform=\"translate({dx:.2} {dy:.2})\" d=\"{}\" fill=\"{fill}\"/>",
        o.d
    )
}

fn arrow_points(s: &str, a: f64) -> Option<[(f64, f64); 3]> {
    Some(match s {
        "↑" => [(0.0, -a), (a, a * 0.6), (-a, a * 0.6)],
        "↓" => [(0.0, a), (-a, -a * 0.6), (a, -a * 0.6)],
        "←" => [(-a, 0.0), (a * 0.6, -a), (a * 0.6, a)],
        "→" => [(a, 0.0), (-a * 0.6, a), (-a * 0.6, -a)],
        _ => return None,
    })
}

fn keycap(fonts: &Fonts<'_>, x: f64, y: f64, w: f64, h: f64, s: &str) -> String {
    let used = USED.contains(&s);
    let (r, lip) = (7.0, 6.0);
    let top = if used { "url(#kblack)" } else { "url(#kwhite)" };
    let skirt = if used { "#1d1a26" } else { LILAC };
    let mut out = format!(
        "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"{r}\" fill=\"{skirt}\" stroke=\"{INK}\" stroke-width=\"{KOUT}\"/>"
    );
    out += &format!(
        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"{}\" fill=\"{top}\" stroke=\"{INK}\" stroke-width=\"{}\"/>",
        x + 2.0,
        y + 1.0,
        w - 4.0,
        h - lip - 1.0,
        r - 1.0,
        KOUT - 1.0
    );
    out += &format!(
        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"3\" fill=\"#fff\" fill-opacity=\"{}\"/>",
        x + 7.0,
        y + 5.0,
        (w - 14.0).max(4.0),
        4.0,
        if used { ".55" } else { ".9" }
    );
    if !s.is_empty() {
        let cap = if s.chars().count() == 1 { 13.0 } else { 11.0 };
        out += &label(
            fonts,
            x + w / 2.0,
            y + (h - lip) / 2.0 + 1.0,
            s,
            cap,
            if used { "#fff" } else { "#6b6680" },
        );
    }
    out
}

fn keyboard(fonts: &Fonts<'_>, x0: f64, y0: f64, kw: f64, gap: f64) -> String {
    let mut rows: Vec<Vec<(String, f64)>> = Vec::new();
    let keys = |s: &str| s.chars().map(|c| (c.to_string(), 1.0)).collect::<Vec<_>>();
    let named = |list: &[(&str, f64)]| {
        list.iter()
            .map(|(s, u)| ((*s).to_string(), *u))
            .collect::<Vec<_>>()
    };
    rows.push(
        [
            named(&[("Esc", 1.0)]),
            keys("1234567890"),
            named(&[("-", 1.0), ("=", 1.0), ("Bksp", 2.0)]),
        ]
        .concat(),
    );
    rows.push(
        [
            named(&[("Tab", 1.5)]),
            keys("QWERTYUIOP"),
            named(&[("[", 1.0), ("]", 1.0), ("\\", 1.5)]),
        ]
        .concat(),
    );
    rows.push(
        [
            named(&[("Caps", 1.75)]),
            keys("ASDFGHJKL"),
            named(&[(";", 1.0), ("'", 1.0), ("Enter", 2.25)]),
        ]
        .concat(),
    );
    rows.push(
        [
            named(&[("Shift", 2.25)]),
            keys("ZXCVBNM"),
            named(&[
                (",", 1.0),
                (".", 1.0),
                ("/", 1.0),
                ("Shift ", 1.75),
                ("↑", 1.0),
            ]),
        ]
        .concat(),
    );
    rows.push(named(&[
        ("Ctrl", 1.25),
        ("", 1.25),
        ("Alt", 1.25),
        ("Space", 6.25),
        ("Alt ", 1.0),
        ("Fn", 1.0),
        ("←", 1.0),
        ("↓", 1.0),
        ("→", 1.0),
    ]));
    let mut out = String::new();
    for (r, row) in rows.iter().enumerate() {
        let mut x = x0;
        for (s, u) in row {
            let w = kw * u + gap * (u - 1.0);
            out += &keycap(fonts, x, y0 + r as f64 * (kw + gap), w, kw, s.trim());
            x += w + gap;
        }
    }
    out
}

/// The picture as SVG text.
pub fn svg(fonts: &Fonts<'_>) -> String {
    let (kw, gap) = (44.0, 6.0);
    let cols = 15.0;
    let kb_w = cols * kw + (cols - 1.0) * gap;
    let kb_h = 5.0 * kw + 4.0 * gap;
    let pad = 24.0;
    let bx = 16.0;
    let by = ((512.0 - (5.0 * kw + 4.0 * gap + 2.0 * pad) - 14.0) / 2.0_f64).floor();
    let (bw, bh) = (kb_w + 2.0 * pad, kb_h + 2.0 * pad);
    let kb = keyboard(fonts, bx + pad, by + pad, kw, gap);
    let body = format!(
        r##"
<defs>
  <linearGradient id="case" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#ffffff"/><stop offset=".55" stop-color="#f3f0fa"/>
    <stop offset="1" stop-color="{LILAC}"/></linearGradient>
  <linearGradient id="kwhite" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#ffffff"/><stop offset="1" stop-color="#ece8f6"/></linearGradient>
  <linearGradient id="kblack" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#3a3646"/><stop offset=".5" stop-color="#15131c"/>
    <stop offset="1" stop-color="#050408"/></linearGradient>
  <linearGradient id="mouse" x1="0" y1="0" x2="1" y2="1">
    <stop offset="0" stop-color="#ffffff"/><stop offset=".6" stop-color="#f1edf9"/>
    <stop offset="1" stop-color="{LILAC}"/></linearGradient>
  <linearGradient id="wheel" x1="0" y1="0" x2="1" y2="0">
    <stop offset="0" stop-color="#2a2633"/><stop offset=".5" stop-color="#55506a"/>
    <stop offset="1" stop-color="#15131c"/></linearGradient>
</defs>
<rect x="{sx}" y="{sy}" width="{bw}" height="{bh}" rx="30" fill="{LILAC_D}" stroke="{INK}" stroke-width="{OUT}"/>
<rect x="{bx}" y="{by}" width="{bw}" height="{bh}" rx="30" fill="url(#case)" stroke="{INK}" stroke-width="{OUT}"/>
<path d="M{h0} {h1} L{h2} {h1} L{h3} {h4} L{h5} {h4} Z" fill="#fff" fill-opacity=".9"/>
{kb}
<polygon points="{a0},{t} {a1},{t} {a2},{b} {a3},{b}" fill="#ffffff" opacity=".16"/>
<polygon points="{c0},{t} {c1},{t} {c2},{b} {c3},{b}" fill="#ffffff" opacity=".22"/>
"##,
        sx = bx + 6.0,
        sy = by + 14.0,
        h0 = bx + 40.0,
        h1 = by + 10.0,
        h2 = bx + bw * 0.45,
        h3 = bx + bw * 0.38,
        h4 = by + 22.0,
        h5 = bx + 34.0,
        t = by + 6.0,
        b = by + bh - 6.0,
        a0 = bx + bw * 0.53,
        a1 = bx + bw * 0.60,
        a2 = bx + bw * 0.45,
        a3 = bx + bw * 0.38,
        c0 = bx + bw * 0.63,
        c1 = bx + bw * 0.65,
        c2 = bx + bw * 0.50,
        c3 = bx + bw * 0.48,
    );
    let s = 4.5;
    let kb_right = bx + bw;
    let mx = kb_right + (1024.0 - kb_right) / 2.0 - 4.0;
    let my = by + bh / 2.0;
    let mouse = format!(
        r##"
<g transform="translate({mx:.1} {my:.1}) scale({s}) translate(-32 -32.5)">
  <path d="M32 6 C46 6 52 15 52 26 L52 45 C52 56 43 63 32 63 C21 63 12 56 12 45 L12 26 C12 15 18 6 32 6 Z" transform="translate(2 3)" fill="{LILAC_D}" stroke="{INK}" stroke-width="{o:.3}"/>
  <path d="M32 4 C45 4 50 13 50 24 L50 44 C50 54 42 61 32 61 C22 61 14 54 14 44 L14 24 C14 13 19 4 32 4 Z" fill="url(#mouse)" stroke="{INK}" stroke-width="{o:.3}" stroke-linejoin="round"/>
  <path d="M32 4 C19 4 14 13 14 24 L14 28 L32 28 Z" fill="url(#kwhite)" stroke="{INK}" stroke-width="{k:.3}" stroke-linejoin="round"/>
  <path d="M32 4 C45 4 50 13 50 24 L50 28 L32 28 Z" fill="url(#kwhite)" stroke="{INK}" stroke-width="{k:.3}" stroke-linejoin="round"/>
  <rect x="28.5" y="10" width="7" height="13" rx="3.5" fill="url(#wheel)" stroke="{INK}" stroke-width="{k2:.3}"/>
  <path d="M19 11 C21 8 25 6.5 28 6.5" fill="none" stroke="#fff" stroke-width="{w3:.3}" stroke-linecap="round"/>
  <path d="M18 34 C17 40 18 47 21 52" fill="none" stroke="#fff" stroke-opacity=".85" stroke-width="{w4:.3}" stroke-linecap="round"/>
</g>"##,
        o = OUT / s,
        k = KOUT / s * 1.4,
        k2 = KOUT / s * 1.2,
        w3 = 3.0 / s,
        w4 = 4.0 / s,
    );
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {W} {H}\" width=\"{W}\" height=\"{H}\">{body}{mouse}</svg>"
    )
}

/// The picture as straight (not premultiplied) RGBA, `W` x `H`.
pub fn raster(svg: &str) -> Result<Vec<u8>, String> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).map_err(|e| e.to_string())?;
    let mut pixmap = tiny_skia::Pixmap::new(W, H).ok_or("no pixmap")?;
    let size = tree.size();
    let t = tiny_skia::Transform::from_scale(W as f32 / size.width(), H as f32 / size.height());
    resvg::render(&tree, t, &mut pixmap.as_mut());
    let mut out = Vec::with_capacity((W * H * 4) as usize);
    for p in pixmap.pixels() {
        let c = p.demultiply();
        out.extend([c.red(), c.green(), c.blue(), c.alpha()]);
    }
    Ok(out)
}
