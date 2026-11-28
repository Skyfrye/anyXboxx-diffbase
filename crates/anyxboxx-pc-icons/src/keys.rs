//! The PC drawings (keyboard keys and the mouse) for the 38 symbols
//! `platform_xbsx.input_icons.Main_Button_N`, as SVG in the originals' 64x64 space (port of
//! `teclas_pc.py`). White shapes with black details, the pressed part white and the rest grey, the
//! lettering as outlines in the interface's own typefaces. Written number for number as the
//! Python tool, so the SVGs hash as the source project's approved set ([`APPROVED`]).

use std::collections::BTreeMap;

use crate::font::Font;
use crate::pyfmt::{f, g};

const K: &str = "#000";
const W: &str = "#fff";
const G: &str = "rgb(103,103,103)";
const STROKE: f64 = 3.0;
const SPAN: f64 = 61.0;
const KEY: (f64, f64, f64, f64, f64) = (1.5, 1.5, SPAN, SPAN, 12.0);
const WIDE: (f64, f64, f64, f64, f64) = (1.5, 9.5, SPAN, 45.0, 9.0);
pub const FAMILY_KEY: &str = "gta_art_deco_bold";
pub const FAMILY_WIDE: &str = "gta_art_deco_condensed_bold";
const CAP_KEY: f64 = 25.6;
const CAP_WIDE: f64 = 22.2;
const GAP: f64 = 2.0;
const BLOCK_SPAN: f64 = 73.0;
const MINI: f64 = (BLOCK_SPAN - 2.0 * GAP) / 3.0;
const CAP_MINI: f64 = MINI * 0.55;
const ARROW_W: f64 = 18.0;
const ARROW_H: f64 = 11.0;
const OUTLINE: f64 = 2.5;
const VIEW: (f64, f64) = (-16.0, 96.0);
const BASE: f64 = SPAN / 57.0;
const ARROW_GAP: f64 = 1.0;
const ARROW_TIP: f64 = ARROW_H / 2.0 + OUTLINE / 2.0;

/// The symbols drawn: `Main_Button_N` for these N.
pub const BUTTONS: [u32; 38] = [
    4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28,
    29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 58, 59,
];

/// SHA-256 of each approved SVG (`approved/teclas_pc.sha256` of neverresetbr/iconicpink-blue,
/// commit 2cee0d1). Hashes of drawings that contain the game's letter shapes; no shape is kept here.
pub const APPROVED: [(u32, &str); 38] = [
    (
        4,
        "bb2e139f092d3579638c9ca5fc88757007feca5144ff676ec202ac656b1c2487",
    ),
    (
        5,
        "bf1ee79da6cd1a5bafad54b568848fc881a9ecb6f8ec2af9cb1ee19477d42772",
    ),
    (
        6,
        "5f113151189a26b94531cc590a5c3683a1106555ca32d8a37065379c46c8e608",
    ),
    (
        7,
        "25cdec176428258ca1b91c8da7ee61df83df0d095263a1d95c282b9cf8501ce2",
    ),
    (
        8,
        "68c3f4e109aaf603a049f4dcd24f16943bc41771757748d4e227e1ce910fb471",
    ),
    (
        9,
        "2c804b5f3dd8f19871c45c712f97dea978321c8286d0712e8cdbfed6603ebedc",
    ),
    (
        10,
        "2842380c2b0cbb73d38dce6188df39033a8111e8ab3671e6542d45262cc0f805",
    ),
    (
        11,
        "d8ad267b8eeeec3ec17f6ef093c75259d807233438564dc9e1af50f9a59ed292",
    ),
    (
        12,
        "a05c8a44edb935c2b621272b83fc0828aa24b3a2c122a264dc773a195d082117",
    ),
    (
        13,
        "bb53f8645d395a5ee4c17b5792e04692d2de631d464927d69b1e7bfa2d960917",
    ),
    (
        14,
        "00f477aa64b3cd735465f30f96ca74603111971e8669066554fc2494c4731580",
    ),
    (
        15,
        "241a56cf0a921e076c32d521505719ded2c4628c587a449374e2cf3f3d40a22b",
    ),
    (
        16,
        "9cffe3ed0940cf427be1813dbaf0de387d4a7c033c8c6081bc3c698c512dc027",
    ),
    (
        17,
        "500eb5d28eccdacacf02d5b8f8840ccef02134e1b54b0fc1d121f71002e33ce5",
    ),
    (
        18,
        "5f549168147510b666af588582b441710ee4958223ee9c21c3005c88a0984dff",
    ),
    (
        19,
        "6d0de03b39a97e9e7056ad88e4275cf0b15ffee18fcb479d4a423f3f8e4583b1",
    ),
    (
        20,
        "500eb5d28eccdacacf02d5b8f8840ccef02134e1b54b0fc1d121f71002e33ce5",
    ),
    (
        21,
        "b7b91bc24d4314160ca6386b3a0c39858100ed1b782ebcb25db78fdcc9c86031",
    ),
    (
        22,
        "e4e5c9a9547314053ae5b3a5ebd5e152572e3cf51a757fa398e28666fcccbf52",
    ),
    (
        23,
        "4b28c9ed0d7016a091bd652ac13e80e940f2329a31bd44dbd46f561fe0acfc3b",
    ),
    (
        24,
        "7cc6d01da1946bbc7476ec57f4e193f5f07a51077e51019fbb5df53fcb3d9aa0",
    ),
    (
        25,
        "865ea66bef086ca5af4a0c9a3cb5b5030e7c79aa397010e29d789a5836346ef8",
    ),
    (
        26,
        "72f57dca9a4cc869fb74a87d0f5824a7406826b8d88c7277332d500a45c060cb",
    ),
    (
        27,
        "da418a780ff109697c2ee3bf850c83431bd62b237d6a2fa06f829025c029181a",
    ),
    (
        28,
        "10f8e0014ab107fefc76b464743ced1b318b6e5ae142270d1430366d57b100d7",
    ),
    (
        29,
        "23a72b1efc7d5548c237fb2b0057dc9ade7d6c3d06eab88ba21f7a102d0494ca",
    ),
    (
        30,
        "a88a6c58ee5f0c0578d33f3f2f02df1627df6bf231bda096a10ffa7a81ae6697",
    ),
    (
        31,
        "ab063d172549eeb46d37992ccd1220efcdb1a1ba3ba4f35063b50d174af7f12a",
    ),
    (
        32,
        "f59e8a1c2a86f9ff318cafcd2574ccb431268fe3e05fe596f32b4f87a6e9690c",
    ),
    (
        33,
        "966e34fe5c47b4aad99ac80114a885da07a73340e47fa3f8988ff0b4fcdf377c",
    ),
    (
        34,
        "0e7ad7ac3886179c6007c88695442db100524a28d2e5040bd83f32b0018a7aa2",
    ),
    (
        35,
        "93e42ee644e7f8f3a031c07879dd2aa39d2018bea8e43eb7fdee106dcb9c34eb",
    ),
    (
        36,
        "b805572b22f2d5710b218c22475646a806081620f54414f128b39e1a8b95311a",
    ),
    (
        37,
        "8efaf1390e057ad69997c529865a55b3fa040abd944d9b992272760090cb1d0d",
    ),
    (
        38,
        "8bc69f4985ddfa7b13faa25d26fc7e32c4b7ee0d020b018caab25bea9ff22fcd",
    ),
    (
        39,
        "add8ea7377991ab1453f35dd133da0b68b2da2e8c3ff774fbf7b464f5d4f6cd1",
    ),
    (
        58,
        "500eb5d28eccdacacf02d5b8f8840ccef02134e1b54b0fc1d121f71002e33ce5",
    ),
    (
        59,
        "23a72b1efc7d5548c237fb2b0057dc9ade7d6c3d06eab88ba21f7a102d0494ca",
    ),
];

/// The two typefaces the drawings use.
pub struct Fonts<'a> {
    pub key: &'a Font,
    pub wide: &'a Font,
}

struct Draw<'a> {
    fonts: Fonts<'a>,
}

fn svg(body: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{} {} {} {}\" width=\"349\" height=\"349\">{body}</svg>",
        g(VIEW.0),
        g(VIEW.0),
        g(VIEW.1),
        g(VIEW.1)
    )
}

fn rect(x: f64, y: f64, w: f64, h: f64, r: f64, fill: &str, stroke: f64) -> String {
    format!(
        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"{fill}\" stroke=\"{K}\" stroke-width=\"{}\"/>",
        g(x),
        g(y),
        g(w),
        g(h),
        g(r),
        g(stroke)
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dir {
    Up,
    Left,
    Down,
    Right,
}

const DIRS: [Dir; 4] = [Dir::Up, Dir::Left, Dir::Down, Dir::Right];

#[allow(clippy::too_many_arguments)]
fn tri(
    cx: f64,
    cy: f64,
    d: Dir,
    a: f64,
    b: f64,
    color: &str,
    sw: f64,
    outline: Option<&str>,
) -> String {
    let pts = match d {
        Dir::Up => [(cx, cy - b), (cx + a, cy + b), (cx - a, cy + b)],
        Dir::Down => [(cx, cy + b), (cx - a, cy - b), (cx + a, cy - b)],
        Dir::Left => [(cx - b, cy), (cx + b, cy - a), (cx + b, cy + a)],
        Dir::Right => [(cx + b, cy), (cx - b, cy + a), (cx - b, cy - a)],
    };
    let points: Vec<String> = pts
        .iter()
        .map(|p| format!("{},{}", g(p.0), g(p.1)))
        .collect();
    format!(
        "<polygon points=\"{}\" fill=\"{color}\" stroke=\"{}\" stroke-width=\"{}\" stroke-linejoin=\"round\"/>",
        points.join(" "),
        outline.unwrap_or(color),
        g(sw)
    )
}

fn arrow(cx: f64, cy: f64, d: Dir) -> String {
    tri(cx, cy, d, ARROW_W / 2.0, ARROW_H / 2.0, W, OUTLINE, Some(K))
}

fn space_symbol(cx: f64, cy: f64) -> String {
    let (w, h) = (36.0, 11.0);
    format!(
        "<path d=\"M{} {} L{} {} L{} {} L{} {}\" fill=\"none\" stroke=\"{K}\" stroke-width=\"4.5\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
        g(cx - w / 2.0),
        g(cy - h / 2.0),
        g(cx - w / 2.0),
        g(cy + h / 2.0),
        g(cx + w / 2.0),
        g(cy + h / 2.0),
        g(cx + w / 2.0),
        g(cy - h / 2.0)
    )
}

impl Draw<'_> {
    fn text(&self, x: f64, y: f64, s: &str, cap: f64, wide: bool) -> String {
        let size = cap / 0.7;
        let font = if wide {
            self.fonts.wide
        } else {
            self.fonts.key
        };
        let o = font.outline(s, size);
        let dx = x - (o.x0 + o.x1) / 2.0;
        let dy = y + o.cap / 2.0;
        format!(
            "<path transform=\"translate({} {})\" d=\"{}\" fill=\"{K}\"/>",
            f(dx, 2),
            f(dy, 2),
            o.d
        )
    }

    fn keycap(&self, label: &str, wide: bool) -> String {
        let (x, y, w, h, r) = if wide { WIDE } else { KEY };
        let out = rect(x, y, w, h, r, W, STROKE);
        if label == "SPACE" {
            return out + &space_symbol(x + w / 2.0, y + h / 2.0 + 2.0);
        }
        if wide {
            return out + &self.text(x + w / 2.0, y + h / 2.0, label, CAP_WIDE, true);
        }
        out + &self.text(x + w / 2.0, y + h / 2.0, label, CAP_KEY, false)
    }

    fn keycap_arrow(&self, d: Dir) -> String {
        let (x, y, w, h, r) = KEY;
        rect(x, y, w, h, r, W, STROKE) + &tri(x + w / 2.0, y + h / 2.0, d, 12.5, 8.0, K, 2.0, None)
    }

    /// Four keys in a T; `on`: the pressed ones (white), the others grey; `None`: all white.
    fn t_block(&self, labels: Option<[&str; 4]>, on: Option<&[Dir]>) -> String {
        let total_h = MINI * 2.0 + GAP;
        let y_top = 32.0 - total_h / 2.0;
        let y_bot = y_top + MINI + GAP;
        let xs = [
            32.0 - MINI * 1.5 - GAP,
            32.0 - MINI / 2.0,
            32.0 + MINI / 2.0 + GAP,
        ];
        let pos = |d: Dir| match d {
            Dir::Up => (xs[1], y_top),
            Dir::Left => (xs[0], y_bot),
            Dir::Down => (xs[1], y_bot),
            Dir::Right => (xs[2], y_bot),
        };
        let mut out = String::new();
        for (i, key) in DIRS.into_iter().enumerate() {
            let (x, y) = pos(key);
            let fill = if on.is_none_or(|on| on.contains(&key)) {
                W
            } else {
                G
            };
            out += &rect(x, y, MINI, MINI, MINI * 0.2, fill, STROKE);
            match labels {
                Some(l) => out += &self.text(x + MINI / 2.0, y + MINI / 2.0, l[i], CAP_MINI, false),
                None => {
                    out += &tri(
                        x + MINI / 2.0,
                        y + MINI / 2.0,
                        key,
                        MINI * 0.26,
                        MINI * 0.16,
                        K,
                        1.0,
                        None,
                    )
                }
            }
        }
        out
    }

    fn wasd(&self, on: Option<&[Dir]>) -> String {
        // In DIRS order: up, left, down, right.
        self.t_block(Some(["W", "A", "S", "D"]), on)
    }

    fn arrow_keys(&self, on: Option<&[Dir]>) -> String {
        self.t_block(None, on)
    }
}

/// The approved mouse; parts without a colour of their own take the body's.
fn mouse_shape(body: &str, left: Option<&str>, right: Option<&str>) -> String {
    let (left, right, wheel) = (left.unwrap_or(body), right.unwrap_or(body), body);
    let b = "M32 4 C45 4 50 13 50 24 L50 44 C50 54 42 61 32 61 C22 61 14 54 14 44 L14 24 C14 13 19 4 32 4 Z";
    let lb = "M32 4 C19 4 14 13 14 24 L14 28 L32 28 Z";
    let rb = "M32 4 C45 4 50 13 50 24 L50 28 L32 28 Z";
    let p = |d: &str, fill: &str| {
        format!(
            "<path d=\"{d}\" fill=\"{fill}\" stroke=\"{K}\" stroke-width=\"{}\" stroke-linejoin=\"round\"/>",
            g(STROKE)
        )
    };
    p(b, body)
        + &p(lb, left)
        + &p(rb, right)
        + &format!(
            "<rect x=\"28.5\" y=\"10\" width=\"7\" height=\"13\" rx=\"3.5\" fill=\"{wheel}\" stroke=\"{K}\" stroke-width=\"2.5\"/>"
        )
}

fn mouse_with(body: &str, left: Option<&str>, right: Option<&str>) -> String {
    let (scale, cx, cy) = (1.0, 32.0, 32.0);
    let shape = mouse_shape(body, left, right);
    let s = BASE * scale;
    let shape = shape.replace(
        "stroke-width=\"3\"",
        &format!("stroke-width=\"{}\"", g(STROKE / s)),
    );
    let shape = shape.replace(
        "stroke-width=\"2.5\"",
        &format!("stroke-width=\"{}\"", g(2.5 / s)),
    );
    format!(
        "<g transform=\"translate({} {}) scale({}) translate(-32 -32.5)\">{shape}</g>",
        g(cx),
        g(cy),
        g(s)
    )
}

fn mouse() -> String {
    mouse_with(W, None, None)
}

fn mouse_button(left: bool) -> String {
    if left {
        mouse_with(G, Some(W), None)
    } else {
        mouse_with(G, None, Some(W))
    }
}

fn mouse_outer(scale: f64) -> (f64, f64) {
    let s = BASE * scale;
    (18.0 * s + STROKE / 2.0, 28.5 * s + STROKE / 2.0)
}

fn mouse_arrows(dirs: &[Dir]) -> String {
    let mut out = mouse();
    let (hw, hh) = mouse_outer(1.0);
    let off_v = hh + ARROW_GAP + ARROW_TIP;
    let off_h = hw + ARROW_GAP + ARROW_TIP;
    for &d in dirs {
        let (x, y) = match d {
            Dir::Up => (32.0, 32.0 - off_v),
            Dir::Down => (32.0, 32.0 + off_v),
            Dir::Left => (32.0 - off_h, 32.0),
            Dir::Right => (32.0 + off_h, 32.0),
        };
        out += &arrow(x, y, d);
    }
    out
}

/// The 38 drawings, by N, as SVG text.
pub fn designs(fonts: Fonts<'_>) -> BTreeMap<u32, String> {
    use Dir::{Down, Left, Right, Up};
    let dr = Draw { fonts };
    let mut d = BTreeMap::new();
    // D-pad -> arrow keys; one direction is one big key.
    d.insert(4, dr.keycap_arrow(Up));
    d.insert(5, dr.keycap_arrow(Down));
    d.insert(6, dr.keycap_arrow(Left));
    d.insert(7, dr.keycap_arrow(Right));
    d.insert(8, dr.arrow_keys(Some(&[])));
    d.insert(9, dr.arrow_keys(Some(&DIRS)));
    d.insert(10, dr.arrow_keys(Some(&[Up, Down])));
    d.insert(11, dr.arrow_keys(Some(&[Left, Right])));
    // Left stick -> WASD.
    d.insert(12, dr.keycap("W", false));
    d.insert(13, dr.keycap("S", false));
    d.insert(14, dr.keycap("A", false));
    d.insert(15, dr.keycap("D", false));
    d.insert(16, dr.keycap("Ctrl", true));
    d.insert(17, dr.wasd(None));
    d.insert(18, dr.wasd(Some(&[Up, Down])));
    d.insert(19, dr.wasd(Some(&[Left, Right])));
    d.insert(20, dr.wasd(None));
    d.insert(58, dr.wasd(None));
    // Right stick -> the mouse with arrows.
    d.insert(21, mouse_arrows(&[Up]));
    d.insert(22, mouse_arrows(&[Down]));
    d.insert(23, mouse_arrows(&[Left]));
    d.insert(24, mouse_arrows(&[Right]));
    d.insert(25, dr.keycap("C", false));
    d.insert(26, mouse());
    d.insert(27, mouse_arrows(&[Up, Down]));
    d.insert(28, mouse_arrows(&[Left, Right]));
    // Rotate: nobody rotates a mouse; "move the mouse" (4 arrows).
    d.insert(29, mouse_arrows(&[Up, Down, Left, Right]));
    d.insert(59, mouse_arrows(&[Up, Down, Left, Right]));
    // Buttons.
    d.insert(30, dr.keycap("Shift", true));
    d.insert(31, dr.keycap("R", false));
    d.insert(32, dr.keycap("SPACE", true));
    d.insert(33, dr.keycap("F", false));
    d.insert(34, dr.keycap("Tab", true));
    d.insert(35, mouse_button(false));
    d.insert(36, dr.keycap("Q", false));
    d.insert(37, mouse_button(true));
    d.insert(38, dr.keycap("Esc", true));
    d.insert(39, dr.keycap("V", false));
    d.into_iter().map(|(n, body)| (n, svg(&body))).collect()
}

/// How many drawings hash as the approved set.
pub fn approved_count(drawings: &BTreeMap<u32, String>) -> usize {
    use sha2::{Digest, Sha256};
    APPROVED
        .iter()
        .filter(|(n, want)| {
            drawings.get(n).is_some_and(|s| {
                let hash: String = Sha256::digest(s.as_bytes())
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                hash == *want
            })
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mouse_needs_no_font_and_is_pythons() {
        // `teclas_pc.py`'s mouse(): the stroke scaled back by BASE (61/57).
        let m = mouse();
        assert!(
            m.starts_with("<g transform=\"translate(32 32) scale(1.07018) translate(-32 -32.5)\">"),
            "{m}"
        );
        assert!(m.contains("stroke-width=\"2.80328\""), "{m}");
        assert!(m.contains("stroke-width=\"2.33607\""), "{m}");
    }

    #[test]
    fn every_symbol_has_an_approved_hash() {
        let ns: Vec<u32> = APPROVED.iter().map(|(n, _)| *n).collect();
        assert_eq!(ns, BUTTONS);
        assert!(APPROVED.iter().all(|(_, h)| h.len() == 64));
    }
}
