//! Drawing base for the window on Linux, on the processor and without a graphics card. It has the same `Canvas` as gfx.rs
//! for Windows, so ui.rs draws the same picture with both.
//!
//! tiny-skia makes a mask from a path: the icons and the lines. cosmic-text finds the letters and makes a mask of each one.
//! Everything goes to a list with its place in pixels, and paint.rs makes the picture from it.

pub use crate::look::*;
use crate::os::Result;
use crate::paint::{and, sample, Grain, Image, Ink, Mask, Paint, Px, What, Q};
use cosmic_text::{fontdb, Attrs, AttrsList, CacheKey, CacheKeyFlags, Family, FontSystem, Hinting, LayoutLine, ShapeLine, Shaping, SwashCache, SwashContent, Weight, Wrap};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use tiny_skia::{FillRule, LineCap, LineJoin, Path, PathBuilder, Stroke, Transform};

// ---------------------------------------------------------------- text and icons

struct Fonts {
    sys: FontSystem,
    maker: SwashCache,
    letters: HashMap<CacheKey, Option<Rc<Letter>>>,
    /// The letters of a text and their places, for the size 1.
    lines: HashMap<(String, bool), Rc<LayoutLine>>,
    /// The fonts of the system are here too. They are only loaded for letters that our font does not have.
    all: bool,
    /// Above and below the line that the letters stand on, for the size 1.
    height: (f32, f32),
}

impl Fonts {
    fn new() -> Fonts {
        let mut db = fontdb::Database::new();
        FONTS.iter().for_each(|f| db.load_font_data(f.to_vec()));
        let locale = std::env::var("LANG").ok().and_then(|l| l.split('.').next().map(|l| l.replace('_', "-"))).filter(|l| l.len() > 1).unwrap_or("en-US".into());
        let mut f = Fonts { sys: FontSystem::new_with_locale_and_db(locale, db), maker: SwashCache::new(), letters: HashMap::new(), lines: HashMap::new(), all: false, height: (0.8, 0.2) };
        let l = f.line("x", false);
        f.height = (l.max_ascent, l.max_descent);
        f
    }

    fn line(&mut self, t: &str, bold: bool) -> Rc<LayoutLine> {
        if let Some(l) = self.lines.get(&(t.to_string(), bold)) {
            return l.clone();
        }
        let mut l = self.shape(t, bold);
        if !self.all && l.glyphs.iter().any(|g| g.glyph_id == 0) {
            self.all = true;
            self.sys.db_mut().load_system_fonts();
            self.lines.clear();
            l = self.shape(t, bold);
        }
        if self.lines.len() > 2000 {
            self.lines.clear();
        }
        let l = Rc::new(l);
        self.lines.insert((t.to_string(), bold), l.clone());
        l
    }

    fn shape(&mut self, t: &str, bold: bool) -> LayoutLine {
        let a = Attrs::new().family(Family::Name("Funnel Display")).weight(Weight(if bold { 600 } else { 400 }));
        // One line, whatever the name of a file has in it.
        let one: String = t.chars().map(|c| if c.is_control() || ('\u{2028}'..='\u{2029}').contains(&c) { ' ' } else { c }).collect();
        let s = ShapeLine::new(&mut self.sys, &one, &AttrsList::new(&a), Shaping::Advanced, 4);
        s.layout(1.0, None, Wrap::None, None, None, Hinting::Disabled).into_iter().next().unwrap_or(LayoutLine {
            w: 0.0,
            max_ascent: 0.0,
            max_descent: 0.0,
            line_height_opt: None,
            glyphs: vec![],
            decorations: vec![],
        })
    }
}

/// A letter as a mask or as a small picture, and the place of its left top pixel.
struct Letter {
    at: (i32, i32),
    mask: Option<Arc<Mask>>,
    picture: Option<Arc<Image>>,
}

impl Letter {
    fn new(i: cosmic_text::SwashImage) -> Option<Letter> {
        let (w, h) = (i.placement.width as usize, i.placement.height as usize);
        let mut l = Letter { at: (i.placement.left, -i.placement.top), mask: None, picture: None };
        if i.content == SwashContent::Mask {
            l.mask = Some(Arc::new(Mask { w, h, px: i.data }));
        } else {
            let px = i.data.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255].map(|v| (v as u32 * p[3] as u32 / 255) as u8)).collect();
            l.picture = Some(Arc::new(Image { w, h, px, solid: false }));
        }
        (w * h > 0).then_some(l)
    }
}

pub struct Gfx {
    fonts: RefCell<Fonts>,
    icons: RefCell<HashMap<usize, Rc<Path>>>,
    /// Icons as masks: the shape, its size, the way to draw it, and the part of a pixel where it starts.
    stamps: RefCell<HashMap<(usize, u32, u8, u32, u8), (Arc<Mask>, i32)>>,
    /// The same for lines: their points and their width.
    strokes: RefCell<HashMap<Vec<u32>, Arc<Mask>>>,
}

impl Gfx {
    pub unsafe fn new() -> Result<Gfx> {
        Ok(Gfx { fonts: RefCell::new(Fonts::new()), icons: Default::default(), stamps: Default::default(), strokes: Default::default() })
    }

    pub unsafe fn text_width(&self, t: &str, size: f32, bold: bool) -> f32 {
        (self.fonts.borrow_mut().line(t, bold).w * size).ceil()
    }

    /// Where the letter `pos` starts, from the left end of the text. The letters are counted as in Windows, in UTF-16.
    pub unsafe fn text_at(&self, t: &[u16], size: f32, bold: bool, pos: u32) -> f32 {
        let (t, at) = (String::from_utf16_lossy(t), String::from_utf16_lossy(&t[..(pos as usize).min(t.len())]).len());
        let l = self.fonts.borrow_mut().line(&t, bold);
        l.glyphs.iter().find(|g| g.start >= at).map_or(l.w, |g| g.x) * size
    }

    /// The place between two letters that is nearest to `x`.
    pub unsafe fn text_hit(&self, t: &[u16], size: f32, bold: bool, x: f32) -> u32 {
        let t = String::from_utf16_lossy(t);
        let l = self.fonts.borrow_mut().line(&t, bold);
        let at = l.glyphs.iter().find(|g| x < (g.x + g.w / 2.0) * size).map_or(t.len(), |g| g.start);
        t[..at].encode_utf16().count() as u32
    }

    fn icon(&self, path: &'static str) -> Option<Rc<Path>> {
        let key = path.as_ptr() as usize;
        if let Some(p) = self.icons.borrow().get(&key) {
            return Some(p.clone());
        }
        let mut b = PathBuilder::new();
        let mut at = (0.0, 0.0);
        svg_path(path, |s| match s {
            Step::Begin(x, y) => {
                b.move_to(x, y);
                at = (x, y);
            }
            Step::Line(x, y) => {
                b.line_to(x, y);
                at = (x, y);
            }
            Step::Curve([x1, y1, x2, y2, x, y]) => {
                b.cubic_to(x1, y1, x2, y2, x, y);
                at = (x, y);
            }
            Step::Arc(rx, ry, turn, large, sweep, x, y) => {
                arc(at, (rx, ry), turn.to_radians(), large, sweep, (x, y), &mut |c| b.cubic_to(c[0], c[1], c[2], c[3], c[4], c[5]));
                at = (x, y);
            }
            Step::End(true) => b.close(),
            Step::End(false) => {}
        });
        let p = Rc::new(b.finish()?);
        self.icons.borrow_mut().insert(key, p.clone());
        Some(p)
    }

    /// An image in memory to draw on, `scale` 1.0 = 96 DPI. Sizes are in pixels.
    pub unsafe fn offscreen(&self, w: u32, h: u32, scale: f32) -> Result<(Pixels, Surface)> {
        let s = Surface::new(w, h, scale);
        Ok((s.px.clone(), s))
    }

    /// Draw something of the size `w` x `h` and get its pixels.
    pub unsafe fn picture(&self, w: f32, h: f32, scale: f32, f: impl FnOnce(&Canvas)) -> Option<(Vec<u8>, usize, usize)> {
        let (pw, ph) = ((w * scale).round() as u32, (h * scale).round() as u32);
        if pw == 0 || ph == 0 {
            return None;
        }
        let s = Surface::new(pw, ph, scale);
        f(&s.canvas(self));
        s.end();
        let px = std::mem::take(&mut s.px.borrow_mut().data);
        Some((px, pw as usize, ph as usize))
    }

    /// For the pictures for review only, so the file is simple and large.
    pub unsafe fn save_png(&self, p: &Pixels, path: &std::path::Path) -> Result<()> {
        let p = p.borrow();
        let mut raw = Vec::with_capacity((p.w * 4 + 1) * p.h);
        for l in p.data.chunks_exact(p.w * 4) {
            raw.push(0);
            for q in l.chunks_exact(4) {
                let a = q[3].max(1) as u32;
                raw.extend([2, 1, 0].map(|i| (q[i] as u32 * 255 / a).min(255) as u8));
                raw.push(q[3]);
            }
        }
        let (mut a, mut b) = (1u32, 0u32);
        for x in raw.chunks(5000) {
            x.iter().for_each(|v| (a, b) = (a + *v as u32, b + a + *v as u32));
            (a, b) = (a % 65521, b % 65521);
        }
        let mut z = vec![0x78, 1];
        let n = raw.chunks(65535).count();
        for (i, c) in raw.chunks(65535).enumerate() {
            z.push((i + 1 == n) as u8);
            z.extend((c.len() as u16).to_le_bytes());
            z.extend((!(c.len() as u16)).to_le_bytes());
            z.extend(c);
        }
        z.extend((b << 16 | a).to_be_bytes());
        let crc = |d: &[u8]| !d.iter().fold(!0u32, |c, x| (0..8).fold(c ^ *x as u32, |c, _| if c & 1 == 1 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 }));
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut part = |name: &[u8; 4], d: &[u8]| {
            out.extend((d.len() as u32).to_be_bytes());
            let t = [name, d].concat();
            out.extend(&t);
            out.extend(crc(&t).to_be_bytes());
        };
        let size = [(p.w as u32).to_be_bytes(), (p.h as u32).to_be_bytes()].concat();
        part(b"IHDR", &[&size[..], &[8, 6, 0, 0, 0]].concat());
        part(b"IDAT", &z);
        part(b"IEND", &[]);
        std::fs::write(path, out)
    }
}

/// A part of an ellipse as curves. The rules are in the SVG standard, "Elliptical arc implementation notes".
fn arc(from: (f32, f32), r: (f32, f32), turn: f32, large: bool, sweep: bool, to: (f32, f32), out: &mut dyn FnMut([f32; 6])) {
    let (mut rx, mut ry) = (r.0.abs(), r.1.abs());
    if rx < 1e-6 || ry < 1e-6 || from == to {
        return out([from.0, from.1, to.0, to.1, to.0, to.1]);
    }
    let (s, c) = turn.sin_cos();
    let (dx, dy) = ((from.0 - to.0) / 2.0, (from.1 - to.1) / 2.0);
    let (x, y) = (c * dx + s * dy, c * dy - s * dx);
    let more = (x / rx).powi(2) + (y / ry).powi(2);
    if more > 1.0 {
        (rx, ry) = (rx * more.sqrt(), ry * more.sqrt());
    }
    let q = ((rx * ry).powi(2) / ((rx * y).powi(2) + (ry * x).powi(2)) - 1.0).max(0.0).sqrt() * if large == sweep { -1.0 } else { 1.0 };
    let (mx, my) = (q * rx * y / ry, -q * ry * x / rx);
    let (cx, cy) = (c * mx - s * my + (from.0 + to.0) / 2.0, s * mx + c * my + (from.1 + to.1) / 2.0);
    let a = ((y - my) / ry).atan2((x - mx) / rx);
    let mut d = ((-y - my) / ry).atan2((-x - mx) / rx) - a;
    let all = std::f32::consts::TAU;
    if sweep && d < 0.0 {
        d += all;
    } else if !sweep && d > 0.0 {
        d -= all;
    }
    // One curve for each quarter is near enough.
    let n = (d.abs() / std::f32::consts::FRAC_PI_2 - 0.001).ceil().max(1.0);
    let k = 4.0 / 3.0 * (d / n / 4.0).tan();
    let at = |t: f32, x: f32, y: f32| {
        let (st, ct) = t.sin_cos();
        let (u, v) = (rx * (ct + x * -st), ry * (st + y * ct));
        (cx + c * u - s * v, cy + s * u + c * v)
    };
    for i in 0..n as i32 {
        let (t, e) = (a + d * i as f32 / n, a + d * (i + 1) as f32 / n);
        let (p, q, z) = (at(t, k, k), at(e, -k, -k), if i as f32 == n - 1.0 { to } else { at(e, 0.0, 0.0) });
        out([p.0, p.1, q.0, q.1, z.0, z.1]);
    }
}

// ---------------------------------------------------------------- the picture

pub type Pixels = Rc<RefCell<Paint>>;

/// An image in the size that the window needs.
struct Sized {
    how: [u32; 5],
    image: Arc<Image>,
}

/// A place to draw.
pub struct Surface {
    pub px: Pixels,
    w: usize,
    h: usize,
    scale: f32,
    /// Zero point and size of all drawing.
    at: Cell<(f32, f32, f32)>,
    /// Opacity of all drawing.
    alpha: Cell<f32>,
    /// Drawing is only possible in the last one of these. And the box with round corners that it comes from.
    clips: RefCell<Vec<(Px, Q, f32)>>,
    /// The last picture of the window, for a soft change to the next one.
    old: RefCell<Option<Arc<Image>>>,
    /// The place of `Canvas::hole` in the last picture, and the part of it that is really there.
    pub hole: Cell<Option<(Q, Px)>>,
    /// The last picture with the video in the hole, for `keep`.
    whole: RefCell<Option<Arc<Image>>>,
    images: RefCell<HashMap<String, Sized>>,
    grain: RefCell<HashMap<u32, Arc<Grain>>>,
    frost: RefCell<Option<Arc<Image>>>,
}

impl Surface {
    pub fn new(w: u32, h: u32, scale: f32) -> Surface {
        let (w, h) = (w.max(1) as usize, h.max(1) as usize);
        Surface {
            px: Rc::new(RefCell::new(Paint::new(w, h))),
            w,
            h,
            scale,
            at: Cell::new((0.0, 0.0, 1.0)),
            alpha: Cell::new(1.0),
            clips: Default::default(),
            old: Default::default(),
            hole: Default::default(),
            whole: Default::default(),
            images: Default::default(),
            grain: Default::default(),
            frost: Default::default(),
        }
    }

    /// Has it this size?
    pub fn is(&self, w: u32, h: u32, scale: f32) -> bool {
        (self.w, self.h, self.scale) == (w as usize, h as usize, scale)
    }

    pub unsafe fn begin(&self) {
        self.hole.set(None);
        self.px.borrow_mut().begin();
    }

    pub unsafe fn end(&self) -> bool {
        self.clips.borrow_mut().clear();
        self.whole.take();
        self.px.borrow_mut().end();
        true
    }

    pub fn forget(&self, key: &str) {
        self.images.borrow_mut().remove(key);
    }

    /// Keep the picture that is on the surface now.
    pub unsafe fn keep(&self) {
        if let Some(w) = self.whole.take() {
            return *self.old.borrow_mut() = Some(w);
        }
        let p = self.px.borrow();
        *self.old.borrow_mut() = Some(Arc::new(Image { w: p.w, h: p.h, px: p.data.clone(), solid: true }));
    }

    /// The video on the surface below will go away, but the window shows its last picture a little longer. So the picture of
    /// the window gets it in its hole.
    pub fn fill_hole(&self, img: &Img) {
        let Some((q, at)) = self.hole.get() else { return };
        let p = self.px.borrow();
        let mut px = p.data.clone();
        let (iw, ih) = (img.w as usize, img.h as usize);
        let k = ((q.r - q.l) / iw as f32, (q.b - q.t) / ih as f32);
        let mut line = vec![0; (at[2] - at[0]) as usize * 4];
        for y in at[1]..at[3] {
            sample(&img.px, (iw, ih), k, (q.l, q.t), y, at[0], &mut line);
            let from = (y as usize * p.w + at[0] as usize) * 4;
            for (to, v) in px[from..from + line.len()].chunks_exact_mut(4).zip(line.chunks_exact(4)) {
                let rest = 255 - to[3] as u32;
                (0..3).for_each(|c| to[c] = (to[c] as u32 + (v[c] as u32 * rest + 127) / 255).min(255) as u8);
                to[3] = 255;
            }
        }
        *self.whole.borrow_mut() = Some(Arc::new(Image { w: p.w, h: p.h, px, solid: true }));
    }

    pub fn drop_old(&self) {
        *self.old.borrow_mut() = None;
    }

    pub fn canvas<'a>(&'a self, g: &'a Gfx) -> Canvas<'a> {
        Canvas { s: self, g }
    }

    /// The place in pixels.
    fn dev(&self, b: R) -> Q {
        let (x, y, k) = self.at.get();
        let (x, y, k) = (x * self.scale, y * self.scale, k * self.scale);
        Q { l: x + k * b.x, t: y + k * b.y, r: x + k * (b.x + b.w), b: y + k * (b.y + b.h) }
    }

    /// Pixels for one unit of the drawing.
    fn k(&self) -> f32 {
        self.at.get().2 * self.scale
    }

    /// Where drawing is possible now.
    fn room(&self) -> Px {
        self.clips.borrow().last().map_or([0, 0, self.w as i32, self.h as i32], |c| c.0)
    }

    fn add(&self, at: Px, what: What) {
        self.px.borrow_mut().add(and(at, self.room()), what);
    }

    /// Fill a box with round corners. `hole`: without this one inside.
    fn shape(&self, q: Q, rad: f32, hole: Option<(Q, f32)>, ink: Ink) {
        self.add(q.px(), What::Box(q, q.round(rad), hole.map(|(h, r)| (h, h.round(r))), ink));
    }
}

pub struct Canvas<'a> {
    pub s: &'a Surface,
    pub g: &'a Gfx,
}

impl Canvas<'_> {
    /// With the opacity of the group.
    fn c(&self, c: C) -> C {
        C(c.0, c.1 * self.s.alpha.get())
    }

    /// Move the zero point of all drawing.
    #[allow(dead_code)] // For the pictures for review.
    pub unsafe fn set_origin(&self, x: f32, y: f32) {
        self.s.at.set((x, y, 1.0));
    }

    /// Draw a group with opacity `a`, moved by `dy`, and with size `k` around the middle of `b`.
    pub unsafe fn group(&self, a: f32, dy: f32, k: f32, b: R, f: impl FnOnce()) {
        let (p, old) = (self.s.at.get(), self.s.alpha.get());
        let (cx, cy) = (b.x + b.w / 2.0, b.y + b.h / 2.0);
        self.s.alpha.set(old * a.clamp(0.0, 1.0));
        self.s.at.set((p.0 + p.2 * (cx - cx * k), p.1 + p.2 * (cy - cy * k + dy), p.2 * k));
        f();
        self.s.at.set(p);
        self.s.alpha.set(old);
    }

    /// Draw a group moved to the side by `dx`.
    pub unsafe fn moved(&self, dx: f32, f: impl FnOnce()) {
        let p = self.s.at.get();
        self.s.at.set((p.0 + p.2 * dx, p.1, p.2));
        f();
        self.s.at.set(p);
    }

    pub unsafe fn keep(&self) {
        self.s.keep();
    }

    pub fn drop_old(&self) {
        self.s.drop_old();
    }

    /// The part `b` of the picture from `keep`, over the new one.
    pub unsafe fn old(&self, b: R, a: f32, dx: f32) {
        let old = self.s.old.borrow();
        let Some(o) = old.as_ref().filter(|o| a > 0.0 && (o.w, o.h) == (self.s.w, self.s.h)) else { return };
        let (q, d) = (self.s.dev(b), (dx * self.s.scale).round());
        let q = Q { l: (q.l + d).round(), t: q.t.round(), r: (q.r + d).round(), b: q.b.round() };
        // A part of the old picture can be outside of the window now.
        let q = Q { l: q.l.max(d), r: q.r.min(d + o.w as f32), ..q };
        self.s.shape(q, 0.0, None, Ink::Image(o.clone(), d as i32, 0, a));
    }

    /// Take away everything here, so that the video on the surface below the window is visible.
    pub fn hole(&self, b: R, rad: f32) {
        let q = self.s.dev(b);
        let rad = q.round(rad * self.s.k());
        let at = and(q.px(), self.s.room());
        self.s.hole.set(Some((q, at)));
        self.s.add(at, What::Hole(q, rad));
    }

    pub unsafe fn clear(&self, c: C) {
        self.s.add([0, 0, self.s.w as i32, self.s.h as i32], What::Clear(c.0));
    }

    pub unsafe fn fill(&self, b: R, rad: f32, c: C) {
        let c = self.c(c);
        if c.1 > 0.0 {
            self.s.shape(self.s.dev(b), rad * self.s.k(), None, Ink::Colour(c, c, 0.0, 0.0));
        }
    }

    /// The colours of the lines between `top` and `bottom`. Transparent colours are mixed by their opacity, as Direct2D does it.
    fn vertical(&self, q: Q, top: C, bottom: C) -> Ink {
        Ink::Colour(self.c(top), self.c(bottom), q.t, q.b)
    }

    pub unsafe fn fill_v(&self, b: R, rad: f32, top: C, bottom: C) {
        let q = self.s.dev(b);
        self.s.shape(q, rad * self.s.k(), None, self.vertical(q, top, bottom));
    }

    fn outline(&self, b: R, rad: f32, width: f32, ink: Ink) {
        let (q, k) = (self.s.dev(b), self.s.k());
        let (d, rad) = (width * k / 2.0, rad * k);
        self.s.shape(q.grow(d), if rad > 0.0 { rad + d } else { 0.0 }, Some((q.grow(-d), (rad - d).max(0.0))), ink);
    }

    /// A 1 px line inside the edge, from the `top` colour to the `bottom` colour.
    pub unsafe fn edge(&self, b: R, rad: f32, top: C, bottom: C) {
        self.outline(b.grow(-0.5), rad - 0.5, 1.0, self.vertical(self.s.dev(b), top, bottom));
    }

    pub unsafe fn ring(&self, b: R, rad: f32, c: C, width: f32) {
        let c = self.c(c);
        if c.1 > 0.0 {
            self.outline(b, rad, width, Ink::Colour(c, c, 0.0, 0.0));
        }
    }

    /// Only for the two backgrounds: the window frame and the main panel.
    pub unsafe fn grain(&self, b: R, rad: f32, strength: f32) {
        let k = strength * self.s.alpha.get();
        let g = self.s.grain.borrow_mut().entry(k.to_bits()).or_insert_with(|| Arc::new(Grain::new(k))).clone();
        self.s.shape(self.s.dev(b), rad * self.s.k(), None, Ink::Grain(g));
    }

    pub unsafe fn text(&self, t: &str, b: R, size: f32, bold: bool, al: Al, c: C) {
        let c = self.c(c);
        if t.is_empty() || c.1 <= 0.0 || b.w <= 0.0 {
            return;
        }
        let f = &mut *self.g.fonts.borrow_mut();
        let l = f.line(t, bold);
        let (q, k) = (self.s.dev(b), self.s.k());
        // While something grows, the size changes with each picture. Steps of 1/8 pixel are not visible, and the masks
        // of the letters can be used again.
        let px = (size * k * 8.0).round() / 8.0;
        let wide = b.w * k + 0.5;
        // Too long: as many letters as fit, and three dots.
        let dots = (l.w * px > wide).then(|| f.line("\u{2026}", bold));
        let end = wide - dots.as_ref().map_or(0.0, |d| d.w * px);
        let fits: Vec<_> = l.glyphs.iter().take_while(|g| dots.is_none() || (g.x + g.w) * px <= end).collect();
        let w = if dots.is_some() { fits.last().map_or(0.0, |g| g.x + g.w) } else { l.w };
        let all = (w + dots.as_ref().map_or(0.0, |d| d.w)) * px;
        let x = match al {
            Al::L => q.l,
            Al::C => q.l + (q.r - q.l - all) / 2.0,
            Al::R => q.r - all,
        };
        let y = ((q.t + q.b) / 2.0 + (f.height.0 - f.height.1) * px / 2.0).round();
        let room = self.s.room();
        let room = [room[0].max(q.l.floor() as i32 - 1), room[1].max(q.t.floor() as i32), room[2].min(q.r.ceil() as i32 + 1), room[3].min(q.b.ceil() as i32)];
        let letters = fits.into_iter().map(|g| (g, 0.0)).chain(dots.iter().flat_map(|d| d.glyphs.iter().map(|g| (g, w))));
        let mut all = vec![];
        for (g, more) in letters {
            let at = (x + (g.x + more + g.x_offset) * px, y - (g.y + g.y_offset) * px);
            let (key, gx, gy) = CacheKey::new(g.font_id, g.glyph_id, px, (at.0, at.1.round()), g.font_weight, CacheKeyFlags::empty());
            if f.letters.len() > 6000 {
                f.letters.clear();
            }
            let l = f.letters.entry(key).or_insert_with(|| f.maker.get_image_uncached(&mut f.sys, key).and_then(Letter::new).map(Rc::new));
            let Some(l) = l else { continue };
            let (gx, gy) = (gx + l.at.0, gy + l.at.1);
            if let Some(m) = &l.mask {
                all.push((m.clone(), gx, gy));
            }
            if let Some(i) = &l.picture {
                let q = Q { l: gx as f32, t: gy as f32, r: (gx + i.w as i32) as f32, b: (gy + i.h as i32) as f32 };
                self.s.add(and(q.px(), room), What::Box(q, 0.0, None, Ink::Image(i.clone(), gx, gy, c.1)));
            }
        }
        self.masks(all, c, room);
    }

    /// Put a colour through these masks.
    fn masks(&self, m: Vec<(Arc<Mask>, i32, i32)>, c: C, room: Px) {
        let sides = m.iter().map(|(m, x, y)| [*x, *y, x + m.w as i32, y + m.h as i32]);
        if let Some(at) = sides.reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]) {
            self.s.add(and(at, room), What::Masks(c, m));
        }
    }

    /// The signs to minimize, maximize and close. Windows has a font for them.
    pub unsafe fn native_glyph(&self, ch: char, b: R, size: f32, c: C) {
        let (x, y, d) = ((b.x + b.w / 2.0).round(), (b.y + b.h / 2.0).round(), size / 2.0);
        match ch {
            // Close
            '\u{e8bb}' => {
                self.line(&[(x - d, y - d), (x + d, y + d)], c, 1.0);
                self.line(&[(x + d, y - d), (x - d, y + d)], c, 1.0);
            }
            // Minimize
            '\u{e921}' => self.fill(r(x - d, y, size, 1.0), 0.0, c),
            // Maximize
            '\u{e922}' => self.ring(r(x - d + 0.5, y - d + 0.5, size - 1.0, size - 1.0), 1.0, c, 1.0),
            // Back to the small size
            _ => {
                self.ring(r(x - d + 0.5, y - d + 2.5, size - 3.0, size - 3.0), 1.0, c, 1.0);
                self.fill(r(x - d + 2.0, y - d, size - 2.0, 1.0), 0.0, c);
                self.fill(r(x + d - 1.0, y - d + 1.0, 1.0, size - 3.0), 0.0, c);
            }
        }
    }

    /// A line through points.
    pub unsafe fn line(&self, p: &[(f32, f32)], c: C, width: f32) {
        let (c, k) = (self.c(c), self.s.k());
        if p.len() < 2 || c.1 <= 0.0 {
            return;
        }
        let q: Vec<Q> = p.iter().map(|p| self.s.dev(r(p.0, p.1, 0.0, 0.0))).collect();
        let d = width * k / 2.0 + 1.0;
        let edge = |f: fn(f32, f32) -> f32, g: fn(&Q) -> f32| q.iter().map(g).reduce(f).unwrap();
        let (l, t) = ((edge(f32::min, |q| q.l) - d).floor(), (edge(f32::min, |q| q.t) - d).floor());
        let (w, h) = ((edge(f32::max, |q| q.l) + d - l).ceil() as u32, (edge(f32::max, |q| q.t) + d - t).ceil() as u32);
        let key: Vec<u32> = q.iter().flat_map(|q| [q.l - l, q.t - t]).chain([width * k]).map(f32::to_bits).collect();
        let mut all = self.g.strokes.borrow_mut();
        if all.len() > 300 {
            all.clear();
        }
        let have = all.get(&key).cloned().or_else(|| {
            let mut b = PathBuilder::new();
            b.move_to(q[0].l - l, q[0].t - t);
            q[1..].iter().for_each(|q| b.line_to(q.l - l, q.t - t));
            let m = Arc::new(drawn(&b.finish()?, w, h, false, Some(width * k), Transform::identity())?);
            all.insert(key, m.clone());
            Some(m)
        });
        if let Some(m) = have {
            self.masks(vec![(m, l as i32, t as i32)], c, self.s.room());
        }
    }

    pub unsafe fn draw_icon(&self, path: &'static str, b: R, size: f32, c: C, how: Icon, line: f32) {
        let (c, k) = (self.c(c), self.s.k());
        if c.1 <= 0.0 {
            return;
        }
        let q = self.s.dev(r(b.x + (b.w - size) / 2.0, b.y + (b.h - size) / 2.0, size, size));
        // Quarters of a pixel, so the mask can be used again.
        let part = |v: f32| ((v - v.floor()) * 4.0) as i32;
        let (px, line, fx, fy) = ((size * k * 8.0).round() / 8.0, line * k, part(q.l), part(q.t));
        let key = (path.as_ptr() as usize, px.to_bits(), how as u8, line.to_bits(), (fx * 4 + fy) as u8);
        let have = self.g.stamps.borrow().get(&key).cloned();
        let m = match have {
            Some(m) => m,
            None => {
                // Some icons are a little larger than their box.
                let pad = (px / 12.0 + line).ceil();
                let n = (px + 2.0 * pad + 1.0).ceil() as u32;
                let t = Transform::from_scale(px / 24.0, px / 24.0).post_translate(pad + fx as f32 / 4.0, pad + fy as f32 / 4.0);
                let Some(m) = self.g.icon(path).and_then(|p| drawn(&p, n, n, how != Icon::Line, (how != Icon::Fill).then_some(line), t)) else { return };
                let m = (Arc::new(m), -pad as i32);
                let mut all = self.g.stamps.borrow_mut();
                if all.len() > 1000 {
                    all.clear();
                }
                all.insert(key, m.clone());
                m
            }
        };
        self.masks(vec![(m.0, q.l.floor() as i32 + m.1, q.t.floor() as i32 + m.1)], c, self.s.room());
    }

    pub unsafe fn dot(&self, x: f32, y: f32, rad: f32, c: C) {
        self.fill(r(x - rad, y - rad, 2.0 * rad, 2.0 * rad), rad, c);
    }

    /// The part of an image behind `b`, very soft, like frosted glass. The image lies at `v`.
    /// It is made from a few points only, so it costs little also while a clip plays.
    pub unsafe fn frost(&self, img: &Img, v: R, b: R, rad: f32) {
        let Some((px, w, h)) = frosted(img, v, b) else { return };
        let (q, k) = (self.s.dev(b), self.s.k());
        let (f, off) = (FROST * k, FROST_MORE as f32 * FROST * k);
        // The same points again: then the glass did not change.
        let mut last = self.s.frost.borrow_mut();
        let i = last.take().filter(|i| (i.w, i.h) == (w, h) && i.px == px).unwrap_or_else(|| Arc::new(Image { w, h, px, solid: true }));
        *last = Some(i.clone());
        self.s.shape(q, rad * k, None, Ink::Soft(i, (f, f), (q.l - off, q.t - off), self.s.alpha.get()));
    }

    /// Pixels with multiplied alpha that are new in each frame.
    pub unsafe fn pixels(&self, px: &[u8], w: usize, h: usize, b: R) {
        assert!(px.len() >= w * h * 4);
        let q = self.s.dev(b);
        let k = ((q.r - q.l) / w as f32, (q.b - q.t) / h as f32);
        let i = Arc::new(Image { w, h, px: px[..w * h * 4].to_vec(), solid: false });
        self.s.shape(q, 0.0, None, Ink::Soft(i, k, (q.l, q.t), self.s.alpha.get()));
    }

    /// On Windows this brings an image to the graphics card. Here it is always ready.
    pub unsafe fn load(&self, _: &str, _: &Img, _: Option<f32>) -> bool {
        true
    }

    /// The same as `image`, with the image larger inside of its place.
    pub unsafe fn image_zoom(&self, key: &str, img: &Img, b: R, rad: f32, zoom: f32) {
        let (iw, ih) = (img.w as usize, img.h as usize);
        if iw == 0 || ih == 0 || img.px.len() < iw * ih * 4 {
            return;
        }
        let q = self.s.dev(b);
        let k = ((q.r - q.l) / iw as f32).max((q.b - q.t) / ih as f32) * zoom;
        let at = (q.l + (q.r - q.l - iw as f32 * k) / 2.0, q.t + (q.b - q.t - ih as f32 * k) / 2.0);
        // The image in this size stays for the next picture. Only its place may change, by whole pixels.
        let (x0, y0) = (q.l.floor(), q.t.floor());
        let (w, h) = ((q.r.ceil() - x0) as usize, (q.b.ceil() - y0) as usize);
        if w == 0 || h == 0 || w * h > 1 << 26 {
            return;
        }
        let how = [k.to_bits(), (at.0 - x0).to_bits(), (at.1 - y0).to_bits(), w as u32, h as u32];
        let mut all = self.s.images.borrow_mut();
        if all.len() > 200 {
            all.clear();
        }
        let have = all.get(key).filter(|s| s.how == how).map(|s| s.image.clone()).unwrap_or_else(|| {
            let mut px = vec![0; w * h * 4];
            for (y, l) in px.chunks_exact_mut(w * 4).enumerate() {
                sample(&img.px, (iw, ih), (k, k), (at.0 - x0, at.1 - y0), y as i32, 0, l);
                // The bytes for alpha have no meaning in an image.
                l.chunks_exact_mut(4).for_each(|p| p[3] = 255);
            }
            let image = Arc::new(Image { w, h, px, solid: true });
            all.insert(key.to_string(), Sized { how, image: image.clone() });
            image
        });
        self.s.shape(q, rad * self.s.k(), None, Ink::Image(have, x0 as i32, y0 as i32, self.s.alpha.get()));
    }

    /// Draw only inside a rounded shape until `unclip`.
    pub unsafe fn clip(&self, b: R, rad: f32) {
        let q = self.s.dev(b);
        let rad = q.round(rad * self.s.k());
        self.s.add(q.px(), What::Clip(q, rad));
        let inside = [q.l, q.t, q.r, q.b].map(|v| v.round() as i32);
        let at = and(self.s.room(), inside);
        self.s.clips.borrow_mut().push((at, q, rad));
    }

    pub unsafe fn unclip(&self) {
        let c = self.s.clips.borrow_mut().pop();
        if let Some((_, q, rad)) = c {
            self.s.add(q.px(), What::Unclip(q, rad));
        }
    }
}

/// The mask of a path: filled, or as a line with this width, or both.
fn drawn(p: &Path, w: u32, h: u32, full: bool, line: Option<f32>, t: Transform) -> Option<Mask> {
    let mut m = tiny_skia::Mask::new(w.min(8192), h.min(8192))?;
    if full {
        m.fill_path(p, FillRule::Winding, true, t);
    }
    if let Some(width) = line {
        let s = Stroke { width: width / t.sx, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
        m.fill_path(&p.stroke(&s, t.sx)?, FillRule::Winding, true, t);
    }
    Some(Mask { w: m.width() as usize, h: m.height() as usize, px: m.take() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &Surface, x: usize, y: usize) -> [u8; 4] {
        unsafe { s.end() };
        let p = s.px.borrow();
        p.data[(y * p.w + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn boxes_lines_and_clips() {
        unsafe {
            let g = Gfx::new().unwrap();
            let s = Surface::new(100, 60, 1.0);
            let c = s.canvas(&g);
            c.clear(C(0x102030, 1.0));
            assert_eq!(at(&s, 0, 0), [0x30, 0x20, 0x10, 255]);
            c.fill(r(10.0, 10.0, 20.0, 20.0), 0.0, C(0xff0000, 1.0));
            assert_eq!([at(&s, 9, 10), at(&s, 10, 10), at(&s, 29, 29), at(&s, 30, 29)], [[0x30, 0x20, 0x10, 255], [0, 0, 255, 255], [0, 0, 255, 255], [0x30, 0x20, 0x10, 255]]);
            // Half of a pixel, and half of the opacity.
            c.fill(r(40.5, 10.0, 5.0, 5.0), 0.0, C(0xffffff, 1.0));
            assert_eq!(at(&s, 40, 12)[0], ((0x30 + 255) as f32 / 2.0).round() as u8);
            c.fill(r(50.0, 10.0, 5.0, 5.0), 0.0, wa(0.5));
            assert_eq!(at(&s, 52, 12), [152, 144, 136, 255]);
            // Round corners: the corner is free, the middle is not. A ring leaves the middle free.
            c.fill(r(60.0, 10.0, 20.0, 20.0), 10.0, WHITE);
            assert_eq!([at(&s, 60, 10)[0], at(&s, 70, 20)[0]], [0x30, 255]);
            assert!(at(&s, 70, 10)[0] > 245);
            c.ring(r(10.5, 40.5, 19.0, 9.0), 0.0, WHITE, 1.0);
            assert_eq!([at(&s, 10, 45)[0], at(&s, 11, 45)[0], at(&s, 20, 40)[0], at(&s, 20, 41)[0], at(&s, 29, 49)[0], at(&s, 30, 49)[0]], [255, 0x30, 255, 0x30, 255, 0x30]);
            // Nothing outside of the clip, and the round corner has the old picture.
            c.clip(r(50.0, 40.0, 20.0, 16.0), 6.0);
            c.fill(r(0.0, 35.0, 100.0, 25.0), 0.0, C(0x00ff00, 1.0));
            c.unclip();
            assert_eq!([at(&s, 49, 48), at(&s, 50, 40), at(&s, 60, 48)], [[0x30, 0x20, 0x10, 255], [0x30, 0x20, 0x10, 255], [0, 255, 0, 255]]);
            assert!(s.end());
        }
    }

    /// The text field needs these: the place of each letter, and the letter at each place.
    #[test]
    fn places_of_letters() {
        unsafe {
            let g = Gfx::new().unwrap();
            let t: Vec<u16> = "Größe \u{1f600} ok".encode_utf16().collect();
            let at: Vec<f32> = (0..=t.len() as u32).map(|i| g.text_at(&t, 13.0, false, i)).collect();
            assert!(at.windows(2).all(|w| w[1] >= w[0]) && at[0] == 0.0 && *at.last().unwrap() > 40.0, "{at:?}");
            for (i, x) in at.iter().enumerate() {
                let hit = g.text_hit(&t, 13.0, false, *x + 0.1);
                // The two halves of the picture are one letter.
                assert!(hit as usize == i || i == 7, "{i} {hit}");
            }
            assert_eq!((g.text_hit(&t, 13.0, false, -5.0), g.text_hit(&t, 13.0, false, 999.0)), (0, t.len() as u32));
            assert!(g.text_width("Bold text", 13.0, true) > g.text_width("Bold text", 13.0, false));
            assert_eq!(g.text_width("", 13.0, true), 0.0);
        }
    }

    #[test]
    fn long_text_gets_dots() {
        unsafe {
            let g = Gfx::new().unwrap();
            let s = Surface::new(200, 30, 1.0);
            let c = s.canvas(&g);
            c.text("A name that is much too long for this place", r(10.0, 5.0, 80.0, 20.0), 13.0, false, Al::L, WHITE);
            let used: Vec<usize> = (0..200).filter(|x| (0..30).any(|y| at(&s, *x, y)[3] > 0)).collect();
            assert!(used[0] >= 10 && *used.last().unwrap() <= 91, "{used:?}");
            // In the middle of its box: the same room above the x as below it, about.
            let rows: Vec<usize> = (0..30).filter(|y| (0..200).any(|x| at(&s, x, *y)[3] > 100)).collect();
            assert!((8..=12).contains(&rows[0]) && (17..=22).contains(rows.last().unwrap()), "{rows:?}");
        }
    }
}
