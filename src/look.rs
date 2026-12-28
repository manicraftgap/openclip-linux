//! What the window looks like, without the system: colours, places, the shapes that are made of other shapes, and the icons.
//! This was in gfx.rs before. Now gfx.rs has only what draws: Direct2D on Windows, and tiny-skia with cosmic-text on Linux
//! (linux/gfx.rs). Both have a `Canvas` with the same functions.

use crate::gfx::Canvas;

/// Colour: 0xRRGGBB and opacity.
#[derive(Clone, Copy, PartialEq)]
pub struct C(pub u32, pub f32);

pub const FRAME: C = C(0x080808, 1.0);
pub const PANEL: C = C(0x111111, 1.0);
pub const WELL: C = C(0x090909, 1.0);
pub const TEXT: C = C(0xf2f2f2, 1.0);
pub const SUB: C = C(0x9a9a9a, 1.0);
pub const DIM: C = C(0x6e6e6e, 1.0);
pub const WHITE: C = C(0xffffff, 1.0);
pub const INK: C = C(0x0a0a0a, 1.0);

/// Errors only: something did not work.
pub const RED: C = C(0xff5c55, 1.0);

/// The colour between `a` (k = 0) and `b` (k = 1).
pub fn mix(a: C, b: C, k: f32) -> C {
    let k = k.clamp(0.0, 1.0);
    let f = |s: u32| {
        let (x, y) = ((a.0 >> s & 255) as f32, (b.0 >> s & 255) as f32);
        ((x + (y - x) * k).round() as u32) << s
    };
    C(f(16) | f(8) | f(0), a.1 + (b.1 - a.1) * k)
}

/// The font of the program, inside the program file. License: `docs/funnel-display-license.txt`.
pub static FONTS: [&[u8]; 2] = [include_bytes!("../assets/funnel-400.ttf"), include_bytes!("../assets/funnel-600.ttf")];

pub fn wa(a: f32) -> C {
    C(0xffffff, a)
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct R {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub fn r(x: f32, y: f32, w: f32, h: f32) -> R {
    R { x, y, w, h }
}

impl R {
    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn grow(&self, d: f32) -> R {
        r(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Al {
    L,
    C,
    R,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Line,
    Fill,
    Both,
}

/// Pixels in memory (BGRA).
#[derive(Clone)]
pub struct Img {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Canvas<'_> {
    /// A soft shadow under a rounded shape, made of thin layers.
    pub unsafe fn shadow(&self, b: R, rad: f32, size: f32, strength: f32) {
        let n = (size / 1.5).ceil().max(3.0);
        for i in 0..n as i32 {
            let d = size * (1.0 - i as f32 / n);
            let q = r(b.x - d * 0.7, b.y - d * 0.35 + size * 0.3, b.w + d * 1.4, b.h + d * 1.05);
            // The outer layers are weaker, so the shadow has no visible end.
            let k = (i as f32 + 1.0) / n;
            self.fill(q, rad + d * 0.7, C(0, strength / n * 2.6 * k * k));
        }
    }

    /// A control: flat, with a thin outline. Only background boxes look lifted (`raised`).
    /// `k` 0 = resting, 1 = under the mouse.
    pub unsafe fn flat(&self, b: R, rad: f32, k: f32) {
        // Solid, so the grain of the background does not show through.
        let v = (0x1d as f32 + 13.0 * k).round() as u32;
        self.fill(b, rad, C(v << 16 | v << 8 | v, 1.0));
        self.ring(b.grow(-0.5), rad - 0.5, wa(0.13 + 0.12 * k), 1.0);
    }

    /// A lifted box: shadow, light from the top, bright top edge.
    /// `k` 0 = resting, 1 = under the mouse.
    pub unsafe fn raised(&self, b: R, rad: f32, k: f32) {
        self.shadow(b, rad, 5.0 + 5.0 * k, 0.5);
        let u = |v: u32| v << 16 | v << 8 | v;
        let d = (k * 9.0) as u32;
        self.fill_v(b, rad, C(u(0x25 + d), 1.0), C(u(0x1a + d), 1.0));
        self.edge(b, rad, wa(0.20 + 0.10 * k), wa(0.07 + 0.05 * k));
    }

    /// A field or track: flat and dark, with a thin outline.
    pub unsafe fn sunk(&self, b: R, rad: f32) {
        self.fill(b, rad, WELL);
        self.ring(b.grow(-0.5), rad - 0.5, wa(0.11), 1.0);
    }

    /// A Tabler icon in the middle of `b`, alone, without text.
    pub unsafe fn icon(&self, path: &'static str, b: R, size: f32, c: C) {
        self.draw_icon(path, b, size, c, Icon::Line, 1.5);
    }

    /// The size of an icon next to a text of `text` px.
    pub fn icon_size(text: f32) -> f32 {
        (text * 1.25).round()
    }

    /// An icon next to text: always the size, the line weight and the colour of that text.
    /// It starts at `b.x`. Returns its width.
    pub unsafe fn icon_text(&self, path: &'static str, b: R, text: f32, bold: bool, c: C) -> f32 {
        let s = Self::icon_size(text);
        self.draw_icon(path, r(b.x, b.y, s, b.h), s, c, Icon::Line, text * if bold { 0.118 } else { 0.09 });
        s
    }

    /// An icon of the filled set: only the shape, without a line.
    pub unsafe fn icon_fill(&self, path: &'static str, b: R, size: f32, c: C) {
        self.draw_icon(path, b, size, c, Icon::Fill, 1.5);
    }

    /// The same icon as a full shape. Only for icons that are one closed line, for example the star.
    pub unsafe fn icon_full(&self, path: &'static str, b: R, size: f32, c: C) {
        self.draw_icon(path, b, size, c, Icon::Both, 1.5);
    }

    /// Fill `b` with an image. The image keeps its shape and is cut at the sides.
    /// `key` names the image, so its copy on the graphics card is used again.
    pub unsafe fn image(&self, key: &str, img: &Img, b: R, rad: f32) {
        self.image_zoom(key, img, b, rad, 1.0);
    }
}

/// One point of the frosted glass is so many pixels wide.
pub const FROST: f32 = 8.0;
/// The blur needs some points around its place.
pub const FROST_MORE: usize = 6;

/// The frosted glass behind `b`: its points (BGRA), and how many there are in both directions. The first one lies
/// `FROST_MORE` points left of `b` and above it. The image lies at `v`.
pub fn frosted(img: &Img, v: R, b: R) -> Option<(Vec<u8>, usize, usize)> {
    let (w, h) = ((b.w / FROST).ceil() as usize + 2 * FROST_MORE, (b.h / FROST).ceil() as usize + 2 * FROST_MORE);
    if img.w == 0 || img.h == 0 || img.px.len() < (img.w * img.h * 4) as usize || v.w <= 0.0 || v.h <= 0.0 {
        return None;
    }
    let mut px = vec![[0f32; 3]; w * h];
    for (i, p) in px.iter_mut().enumerate() {
        let (x, y) = ((i % w) as f32 - FROST_MORE as f32, (i / w) as f32 - FROST_MORE as f32);
        for (dx, dy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
            let u = (b.x + (x + dx) * FROST - v.x) / v.w * img.w as f32;
            let t = (b.y + (y + dy) * FROST - v.y) / v.h * img.h as f32;
            let at = ((t.max(0.0) as u32).min(img.h - 1) * img.w + (u.max(0.0) as u32).min(img.w - 1)) as usize * 4;
            for (sum, q) in p.iter_mut().zip(&img.px[at..at + 3]) {
                *sum += *q as f32 / 4.0;
            }
        }
    }
    // Two times the mean of seven cells in both directions is a soft blur.
    for step in [1, w, 1, w] {
        let old = px.clone();
        for (i, p) in px.iter_mut().enumerate() {
            let (at, n) = if step == 1 { (i % w, w) } else { (i / w, h) };
            *p = [0.0; 3];
            for d in 0..7usize {
                let k = (at + d).saturating_sub(3).min(n - 1);
                let q = old[i + k * step - at * step];
                (0..3).for_each(|c| p[c] += q[c] / 7.0);
            }
        }
    }
    let out: Vec<u8> = px.iter().flat_map(|p| [p[0] as u8, p[1] as u8, p[2] as u8, 255]).collect();
    Some((out, w, h))
}

/// One step of a shape.
pub enum Step {
    Begin(f32, f32),
    Line(f32, f32),
    /// Two control points and the end.
    Curve([f32; 6]),
    /// Both radii, the turn in degrees, the long way, the way of the clock, and the end.
    Arc(f32, f32, f32, bool, bool, f32, f32),
    /// True: a line back to the begin.
    End(bool),
}

/// The steps of a shape from SVG path data.
pub fn svg_path(d: &str, mut to: impl FnMut(Step)) {
    let b = d.as_bytes();
    let mut i = 0;
    let (mut x, mut y, mut sx, mut sy) = (0f32, 0f32, 0f32, 0f32);
    let (mut cx, mut cy) = (0f32, 0f32); // last control point, for `s`
    let mut open = false;
    let mut cmd = b'M';
    let skip = |i: &mut usize| {
        while *i < b.len() && (b[*i].is_ascii_whitespace() || b[*i] == b',') {
            *i += 1;
        }
    };
    let num = |i: &mut usize| -> f32 {
        skip(i);
        let s = *i;
        let mut dot = false;
        while *i < b.len() {
            let c = b[*i];
            let ok = c.is_ascii_digit() || (c == b'-' && *i == s) || (c == b'.' && !dot);
            if !ok {
                break;
            }
            dot |= c == b'.';
            *i += 1;
        }
        d[s..*i].parse().unwrap_or(0.0)
    };
    loop {
        skip(&mut i);
        if i >= b.len() {
            break;
        }
        if b[i].is_ascii_alphabetic() {
            cmd = b[i];
            i += 1;
        } else if !(b[i].is_ascii_digit() || b[i] == b'-' || b[i] == b'.') {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
        let up = cmd.to_ascii_uppercase();
        if up == b'M' {
            if open {
                to(Step::End(false));
                open = false;
            }
            x = ox + num(&mut i);
            y = oy + num(&mut i);
            (sx, sy) = (x, y);
            cmd = if rel { b'l' } else { b'L' };
            continue;
        }
        if up == b'Z' {
            if open {
                to(Step::End(true));
                open = false;
            }
            (x, y) = (sx, sy);
            continue;
        }
        if !open {
            to(Step::Begin(x, y));
            open = true;
        }
        let mut control = None;
        match up {
            b'L' => {
                x = ox + num(&mut i);
                y = oy + num(&mut i);
                to(Step::Line(x, y));
            }
            b'H' => {
                x = ox + num(&mut i);
                to(Step::Line(x, y));
            }
            b'V' => {
                y = oy + num(&mut i);
                to(Step::Line(x, y));
            }
            b'C' | b'S' => {
                let p1 = if up == b'C' { (ox + num(&mut i), oy + num(&mut i)) } else { (2.0 * x - cx, 2.0 * y - cy) };
                let p2 = (ox + num(&mut i), oy + num(&mut i));
                x = ox + num(&mut i);
                y = oy + num(&mut i);
                to(Step::Curve([p1.0, p1.1, p2.0, p2.1, x, y]));
                control = Some(p2);
            }
            b'A' => {
                let (rx, ry, rot) = (num(&mut i), num(&mut i), num(&mut i));
                let flag = |i: &mut usize| {
                    skip(i);
                    *i += 1;
                    b[*i - 1] == b'1'
                };
                let (large, sweep) = (flag(&mut i), flag(&mut i));
                x = ox + num(&mut i);
                y = oy + num(&mut i);
                to(Step::Arc(rx, ry, rot, large, sweep, x, y));
            }
            _ => break,
        }
        (cx, cy) = control.unwrap_or((x, y));
    }
    if open {
        to(Step::End(false));
    }
}
