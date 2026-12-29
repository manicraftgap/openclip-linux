//! The picture of the window on Linux: from a list of things to draw to pixels, on the processor.
//!
//! ui.rs draws the complete window each time, as a graphics card likes it. Here everything goes to a list first. At the end
//! of a picture the list is compared with the one of the picture before, and only the places where something is different
//! get new pixels. So a button under the mouse costs one button and not one window, and the compositor hears it too.
//! Large places are cut into strips, one for each thread. That is possible because no thing looks at pixels next to it.
//!
//! The picture is BGRA with multiplied alpha, as Wayland wants it (`Argb8888`).

use crate::look::{mix, C};
use std::sync::Arc;

/// Pixels: left, top, right, bottom. The last two are outside.
pub type Px = [i32; 4];

pub fn and(a: Px, b: Px) -> Px {
    let (l, t) = (a[0].max(b[0]), a[1].max(b[1]));
    [l, t, a[2].min(b[2]).max(l), a[3].min(b[3]).max(t)]
}

fn or(a: Px, b: Px) -> Px {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn size(a: &Px) -> i64 {
    (a[2] - a[0]).max(0) as i64 * (a[3] - a[1]).max(0) as i64
}

/// A box, not always on whole pixels: left, top, right, bottom.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Q {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Q {
    pub fn grow(&self, d: f32) -> Q {
        Q { l: self.l - d, t: self.t - d, r: self.r + d, b: self.b + d }
    }

    /// All pixels that it touches.
    pub fn px(&self) -> Px {
        [self.l.floor() as i32, self.t.floor() as i32, self.r.ceil() as i32, self.b.ceil() as i32]
    }

    /// Corners cannot be larger than the box.
    pub fn round(&self, rad: f32) -> f32 {
        rad.min((self.r - self.l) / 2.0).min((self.b - self.t) / 2.0).max(0.0)
    }

    /// How much of the pixel is inside, with round corners.
    fn part(&self, rad: f32, x: i32, y: i32) -> f32 {
        let (x, y) = (x as f32, y as f32);
        let line = |a: f32, lo: f32, hi: f32| ((a + 1.0).min(hi) - a.max(lo)).clamp(0.0, 1.0);
        let (mx, my) = (x + 0.5, y + 0.5);
        let (dx, dy) = ((self.l + rad - mx).max(mx - self.r + rad), (self.t + rad - my).max(my - self.b + rad));
        if rad > 0.0 && dx > 0.0 && dy > 0.0 {
            return (rad + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
        }
        line(x, self.l, self.r) * line(y, self.t, self.b)
    }

    /// The pixels of line `y`: from the first to the last one, and the part between that is the same from left to right.
    fn row(&self, rad: f32, y: i32) -> [i32; 4] {
        let m = y as f32 + 0.5;
        let side = if m < self.t + rad || m > self.b - rad { rad } else { 0.0 };
        let (a, z) = (self.l.floor() as i32, self.r.ceil() as i32);
        let p = ((self.l + side).ceil() as i32).clamp(a, z);
        [a, p, ((self.r - side).floor() as i32).clamp(p, z), z]
    }
}

/// The form of a letter, an icon or a line: one byte for each pixel.
pub struct Mask {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

pub struct Image {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
    /// Alpha is full everywhere.
    pub solid: bool,
}

pub const GRAIN: usize = 256;

/// Fixed random dots, white and black, in a tile of 256 pixels: with what the picture is multiplied, and what comes to it.
pub struct Grain(Vec<u16>, Vec<u16>);

impl Grain {
    pub fn new(strength: f32) -> Grain {
        let mut g = Grain(vec![], vec![]);
        let mut s = 0x9e37_79b9u32;
        for _ in 0..GRAIN * GRAIN {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let v = (s >> 8 & 255) as i32 - 128;
            let a = (v.unsigned_abs() / 4) as f32 * strength;
            g.0.extend([(65535.0 - a * 257.0) as u16; 4]);
            let c = if v > 0 { (a * 256.0) as u16 } else { 0 };
            g.1.extend([c, c, c, (a * 256.0) as u16]);
        }
        g
    }
}

/// What a box is full of.
pub enum Ink {
    /// From one colour at the line `from` to another one at `to`.
    Colour(C, C, f32, f32),
    Grain(Arc<Grain>),
    /// Pixel for pixel, with the left top one here, and an opacity.
    Image(Arc<Image>, i32, i32, f32),
    /// Larger or smaller: how many pixels of the picture one of the image has, and where it starts.
    Soft(Arc<Image>, (f32, f32), (f32, f32), f32),
}

pub enum What {
    Clear(u32),
    /// With round corners. The second box is a hole.
    Box(Q, f32, Option<(Q, f32)>, Ink),
    Masks(C, Vec<(Arc<Mask>, i32, i32)>),
    /// Nothing at all: what lies below the window is visible there.
    Hole(Q, f32),
    /// From here on the round corners of this box stay free, until `Unclip`.
    Clip(Q, f32),
    Unclip(Q, f32),
}

/// One thing to draw.
struct Op {
    /// It changes no pixel outside of this.
    at: Px,
    /// Two things with the same number are the same.
    id: u64,
    what: What,
}

/// A number from everything that a thing has.
fn id(at: Px, w: &What) -> u64 {
    let mut n = 0u64;
    let mut add = |v: u64| n = (n.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    let f = |a: f32, b: f32| (a.to_bits() as u64) << 32 | b.to_bits() as u64;
    let c = |c: &C| (c.0 as u64) << 32 | c.1.to_bits() as u64;
    // An image or a mask never changes, and the last list keeps its own. So a new one has another address.
    let p = |p: *const u8| p as usize as u64;
    at.iter().for_each(|v| add(*v as u64));
    let mut q = |q: &Q, rad: f32| [f(q.l, q.t), f(q.r, q.b), rad.to_bits() as u64].map(&mut add);
    match w {
        What::Box(b, rad, hole, _) => {
            q(b, *rad);
            if let Some((h, rad)) = hole {
                q(h, *rad);
            }
        }
        What::Clip(b, rad) | What::Unclip(b, rad) | What::Hole(b, rad) => drop(q(b, *rad)),
        _ => {}
    }
    match w {
        What::Clear(c) => add(*c as u64),
        What::Box(.., Ink::Colour(a, b, from, to)) => [c(a), c(b), f(*from, *to)].into_iter().for_each(add),
        What::Box(.., Ink::Grain(g)) => add(p(Arc::as_ptr(g).cast())),
        What::Box(.., Ink::Image(i, x, y, a)) => [p(Arc::as_ptr(i).cast()), (*x as u64) << 32 | *y as u32 as u64, a.to_bits() as u64].into_iter().for_each(add),
        What::Box(.., Ink::Soft(i, k, at, a)) => [p(Arc::as_ptr(i).cast()), f(k.0, k.1), f(at.0, at.1), a.to_bits() as u64].into_iter().for_each(add),
        What::Masks(col, v) => {
            add(c(col));
            v.iter().for_each(|(m, x, y)| {
                add(p(Arc::as_ptr(m).cast()));
                add((*x as u64) << 32 | *y as u32 as u64);
            });
        }
        What::Clip(..) => add(1),
        What::Unclip(..) => add(2),
        What::Hole(..) => add(3),
    }
    n ^ n >> 29
}

pub struct Paint {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
    /// The things of the new picture, and the ones that are on the picture now.
    ops: Vec<Op>,
    last: Vec<Op>,
    /// These places got something on top of the last complete picture.
    over: Vec<Px>,
    /// The places that are new, until somebody takes them.
    pub new: Vec<Px>,
}

impl Paint {
    pub fn new(w: usize, h: usize) -> Paint {
        Paint { w, h, data: vec![0; w * h * 4], ops: vec![], last: vec![], over: vec![], new: vec![] }
    }

    pub fn all(&self) -> Px {
        [0, 0, self.w as i32, self.h as i32]
    }

    pub fn add(&mut self, at: Px, what: What) {
        if size(&at) > 0 || matches!(what, What::Clip(..) | What::Unclip(..)) {
            self.ops.push(Op { at, id: id(at, &what), what });
        }
    }

    pub fn begin(&mut self) {
        self.ops.clear();
    }

    /// Bring the list to the picture. A list that does not start with `Clear` goes on top of what is there.
    pub fn end(&mut self) {
        let ops = std::mem::take(&mut self.ops);
        let whole = matches!(ops.first(), Some(Op { what: What::Clear(_), .. }));
        let mut new = vec![];
        if !whole {
            new.extend(ops.iter().map(|o| o.at).reduce(or));
        } else if self.last.is_empty() {
            new.push(self.all());
        } else {
            differences(&self.last, &ops, &mut new);
            new.append(&mut self.over);
        }
        let new = joined(&new, self.all());
        draw(&mut self.data, self.w, &ops, &new);
        self.new = joined(&[&self.new[..], &new].concat(), self.all());
        if whole {
            self.last = ops;
        } else {
            self.over.extend(new);
        }
    }
}

/// The places where the two lists do not have the same things in the same order. When all things that touch a pixel are the
/// same, its colour is the same too.
fn differences(a: &[Op], b: &[Op], out: &mut Vec<Px>) {
    let end = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x.id == y.id).count();
    let (a, b) = (&a[..a.len() - end], &b[..b.len() - end]);
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        // The nearest place where both lists go on with the same thing.
        let same = |m: usize, n: usize| a.get(i + m).zip(b.get(j + n)).is_some_and(|(x, y)| x.id == y.id);
        let (m, n) = (0..100).find_map(|s| (0..=s).map(|m| (m, s - m)).find(|(m, n)| same(*m, *n))).unwrap_or((a.len() - i, b.len() - j));
        out.extend(a[i..i + m].iter().chain(&b[j..j + n]).map(|o| o.at));
        (i, j) = (i + m + 1, j + n + 1);
        if i > a.len() || j > b.len() {
            break;
        }
    }
}

/// Boxes that are near to each other become one. There are never many.
pub fn joined(v: &[Px], all: Px) -> Vec<Px> {
    let mut out: Vec<Px> = vec![];
    for b in v {
        let mut b = and(*b, all);
        if size(&b) == 0 {
            continue;
        }
        let mut i = 0;
        while i < out.len() {
            let both = or(b, out[i]);
            if size(&both) <= size(&b) + size(&out[i]) + 4000 || out.len() > 11 {
                b = both;
                out.swap_remove(i);
                i = 0;
            } else {
                i += 1;
            }
        }
        out.push(b);
    }
    if out.iter().map(size).sum::<i64>() > size(&all) * 3 / 4 {
        return vec![all];
    }
    out
}

/// The place where this thing hides everything below it.
fn solid(o: &Op) -> Option<Px> {
    let (q, rad, full) = match &o.what {
        What::Box(q, rad, None, Ink::Colour(a, b, ..)) => (q, rad, a.1.min(b.1) >= 1.0),
        What::Box(q, rad, None, Ink::Image(i, _, _, a)) => (q, rad, i.solid && *a >= 1.0),
        What::Hole(q, rad) => (q, rad, true),
        _ => return None,
    };
    let b = [q.l.ceil() as i32, (q.t + rad).ceil() as i32, q.r.floor() as i32, (q.b - rad).floor() as i32];
    let b = and(b, o.at);
    (full && size(&b) > 0).then_some(b)
}

/// For each thing: the largest place that one of the next things hides. A shadow of seven layers lies below nearly every
/// box, and nobody sees its middle. A clip keeps the pixels in its corners, so nothing looks across it.
fn hidden(ops: &[Op]) -> Vec<Px> {
    let mut out = vec![[0; 4]; ops.len()];
    let mut next: Vec<(usize, Px)> = vec![];
    for (i, o) in ops.iter().enumerate().rev() {
        next.retain(|n| n.0 < i + 16);
        out[i] = next.iter().map(|n| n.1).max_by_key(|p| size(&and(*p, o.at))).unwrap_or([0; 4]);
        match o.what {
            What::Clip(..) | What::Unclip(..) => next.clear(),
            _ => next.extend(solid(o).map(|p| (i, p))),
        }
    }
    out
}

/// Draw the things again, but only in these places.
fn draw(data: &mut [u8], w: usize, ops: &[Op], places: &[Px]) {
    let Some(all) = places.iter().copied().reduce(or) else { return };
    let hidden = &hidden(ops);
    let strip = |data: &mut [u8], top: i32| {
        let rows = (data.len() / (w * 4)) as i32;
        for p in places {
            let room = and(*p, [0, top, w as i32, top + rows]);
            if size(&room) > 0 {
                Strip { data, w, top, room, corners: vec![] }.run(ops, hidden);
            }
        }
    };
    let strip = &strip;
    // A thread starts in 0.05 ms. The user wants most of the processor for the game.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4) as i64;
    let n = (places.iter().map(size).sum::<i64>() / 60_000).clamp(1, threads);
    let rows = ((all[3] - all[1]) as i64 as usize).div_ceil(n as usize);
    let part = &mut data[all[1] as usize * w * 4..all[3] as usize * w * 4];
    std::thread::scope(|s| {
        let mut parts = part.chunks_mut(rows * w * 4).enumerate().map(|(i, d)| (d, all[1] + (i * rows) as i32));
        let first = parts.next();
        parts.for_each(|(d, top)| drop(s.spawn(move || strip(d, top))));
        if let Some((d, top)) = first {
            strip(d, top);
        }
    });
}

/// The part of a line without the hidden place: left of it, and right of it.
fn cut(no: &Px, y: i32, l: i32, r: i32) -> [(i32, i32); 2] {
    if y < no[1] || y >= no[3] || r <= no[0] || l >= no[2] {
        return [(l, r), (0, 0)];
    }
    [(l, no[0]), (no[2], r)]
}

/// Some complete lines of the picture.
struct Strip<'a> {
    data: &'a mut [u8],
    w: usize,
    /// The number of the first line.
    top: i32,
    /// Only here are new pixels.
    room: Px,
    /// For each `Clip`: the picture in the corners before.
    corners: Vec<Vec<(Px, Vec<u8>)>>,
}

impl Strip<'_> {
    fn line(&mut self, y: i32, l: i32, r: i32) -> &mut [u8] {
        let at = (y - self.top) as usize * self.w * 4;
        &mut self.data[at + l as usize * 4..at + r as usize * 4]
    }

    fn run(&mut self, ops: &[Op], hidden: &[Px]) {
        for (o, no) in ops.iter().zip(hidden) {
            let at = and(o.at, self.room);
            match &o.what {
                What::Clip(q, rad) => self.clip(at, q, *rad),
                What::Unclip(q, rad) => self.unclip(q, *rad),
                _ if size(&at) == 0 => {}
                What::Clear(c) => {
                    for y in at[1]..at[3] {
                        cut(no, y, at[0], at[2]).into_iter().filter(|p| p.0 < p.1).for_each(|(l, r)| flat(self.line(y, l, r), *c, 1.0));
                    }
                }
                What::Box(q, rad, hole, ink) => self.fill(at, no, q, *rad, hole, ink),
                What::Hole(q, rad) => self.hole(at, q, *rad),
                What::Masks(c, v) => {
                    for (m, x, y) in v {
                        let p = and(at, [*x, *y, x + m.w as i32, y + m.h as i32]);
                        if p[0] == p[2] {
                            continue;
                        }
                        for l in p[1]..p[3] {
                            let from = (l - y) as usize * m.w;
                            through(self.line(l, p[0], p[2]), *c, &m.px[from + (p[0] - x) as usize..from + (p[2] - x) as usize]);
                        }
                    }
                }
            }
        }
    }

    fn fill(&mut self, at: Px, no: &Px, q: &Q, rad: f32, hole: &Option<(Q, f32)>, ink: &Ink) {
        let (mut cov, mut src) = (vec![], vec![]);
        for y in at[1]..at[3] {
            let [a, p, s, z] = q.row(rad, y);
            let full = q.part(0.0, (q.l.ceil() as i32).min(z - 1), y);
            // The parts of this line with one way each: single pixels (None), or all the same.
            let mut parts = [(a, p, None), (p, s, Some(full)), (s, z, None)];
            if let Some((h, hr)) = hole {
                let [ha, hp, hs, hz] = h.row(*hr, y);
                if ha < hz && h.part(0.0, hp.min(hz - 1), y) > 0.0 {
                    let inside = y as f32 >= h.t && (y + 1) as f32 <= h.b && hp < hs;
                    parts = if inside { [(a, hp, None), (hs, z, None), (0, 0, None)] } else { [(a, z, None), (0, 0, None), (0, 0, None)] };
                }
            }
            for (l, r, same) in parts.into_iter().flat_map(|(l, r, same)| cut(no, y, l.max(at[0]), r.min(at[2])).map(|(l, r)| (l, r, same))) {
                if l >= r {
                    continue;
                }
                if same.is_none() {
                    cov.clear();
                    cov.extend((l..r).map(|x| {
                        let v = q.part(rad, x, y) - hole.as_ref().map_or(0.0, |(h, hr)| h.part(*hr, x, y));
                        (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
                    }));
                }
                let mask: &[u8] = if same.is_some() { &[] } else { &cov };
                let to = self.line(y, l, r);
                match ink {
                    Ink::Colour(top, bottom, t, b) => {
                        let c = if top == bottom { *top } else { mix(*top, *bottom, ((y as f32 + 0.5 - t) / (b - t).max(0.01)).clamp(0.0, 1.0)) };
                        match same {
                            Some(k) => flat(to, c.0, c.1 * k),
                            None => through(to, c, mask),
                        }
                    }
                    Ink::Grain(g) => grain(to, g, l as usize, y as usize, mask),
                    Ink::Image(i, x0, y0, a) => {
                        let from = ((y - y0) as usize * i.w + (l - x0) as usize) * 4;
                        image(to, &i.px[from..from + (r - l) as usize * 4], i.solid, *a * same.unwrap_or(1.0), mask);
                    }
                    Ink::Soft(i, k, from, a) => {
                        src.resize(to.len(), 0);
                        sample(&i.px, (i.w, i.h), *k, *from, y, l, &mut src);
                        image(to, &src, i.solid, *a * same.unwrap_or(1.0), mask);
                    }
                }
            }
        }
    }

    /// Take the picture away inside of this box. At the round corners a part of it stays.
    fn hole(&mut self, at: Px, q: &Q, rad: f32) {
        for y in at[1]..at[3] {
            let [a, p, s, z] = q.row(rad, y);
            let whole = q.part(0.0, p.min(z - 1), y) >= 1.0;
            for (x, v) in (at[0]..at[2]).zip(self.line(y, at[0], at[2]).chunks_exact_mut(4)) {
                if whole && x >= p && x < s {
                    v.fill(0);
                } else if x >= a && x < z {
                    let k = 256 - (q.part(rad, x, y) * 256.0 + 0.5) as u32;
                    v.iter_mut().for_each(|v| *v = (*v as u32 * k >> 8) as u8);
                }
            }
        }
    }

    fn clip(&mut self, at: Px, q: &Q, rad: f32) {
        let (n, [l, t, r, b]) = (rad.ceil() as i32, q.px());
        let mut all = vec![];
        for (x, y) in [(l, t), (r - n, t), (l, b - n), (r - n, b - n)].into_iter().filter(|_| n > 0) {
            let c = and(at, [x, y, x + n, y + n]);
            if size(&c) > 0 {
                let old = (c[1]..c[3]).flat_map(|y| self.line(y, c[0], c[2]).to_vec()).collect();
                all.push((c, old));
            }
        }
        self.corners.push(all);
    }

    fn unclip(&mut self, q: &Q, rad: f32) {
        for (c, old) in self.corners.pop().unwrap_or_default() {
            for (y, old) in (c[1]..c[3]).zip(old.chunks_exact((c[2] - c[0]) as usize * 4)) {
                let cov: Vec<u8> = (c[0]..c[2]).map(|x| 255 - (q.part(rad, x, y) * 255.0 + 0.5) as u8).collect();
                image(self.line(y, c[0], c[2]), old, false, 1.0, &cov);
            }
        }
    }
}

// ---------------------------------------------------------------- lines of pixels

// These loops have 16 bits for each number: eight or more of them fit in one register of each processor, and the compiler
// finds that by itself. A colour is 255 * 256 at most, and an opacity 65535.

/// A part of one byte of the picture, with 8 more bits.
#[inline(always)]
fn part(q: u8, m: u16) -> u16 {
    ((((q as u16) << 8) as u32 * m as u32) >> 16) as u16
}

fn near(a: f32) -> u32 {
    (a.clamp(0.0, 1.0) * 65536.0 + 0.5) as u32
}

fn bytes(c: u32) -> [u32; 4] {
    [c & 255, c >> 8 & 255, c >> 16 & 255, 255]
}

/// One colour with one opacity.
fn flat(to: &mut [u8], c: u32, a: f32) {
    let a = near(a);
    if a == 0 {
        return;
    }
    if a == 65536 {
        let p = bytes(c).map(|v| v as u8);
        return to.chunks_exact_mut(4).for_each(|q| q.copy_from_slice(&p));
    }
    let v = bytes(c).map(|v| (v * a >> 8) as u16 + 128);
    let add: [u16; 16] = std::array::from_fn(|i| v[i % 4]);
    let m = (65536 - a) as u16;
    let mut all = to.chunks_exact_mut(16);
    for q in &mut all {
        for i in 0..16 {
            q[i] = ((part(q[i], m) + add[i]) >> 8) as u8;
        }
    }
    for (q, v) in all.into_remainder().iter_mut().zip(add) {
        *q = ((part(*q, m) + v) >> 8) as u8;
    }
}

/// One colour through a mask.
fn through(to: &mut [u8], c: C, cov: &[u8]) {
    let (a, c) = (near(c.1), bytes(c.0));
    for (q, m) in to.chunks_exact_mut(4).zip(cov) {
        if *m == 0 {
            continue;
        }
        let a = a * (*m as u32 + (*m as u32 >> 7)) >> 8;
        for i in 0..4 {
            q[i] = ((q[i] as u32 * (65536 - a) + c[i] * a + 32768) >> 16) as u8;
        }
    }
}

fn grain(to: &mut [u8], g: &Grain, x: usize, y: usize, cov: &[u8]) {
    let old = if cov.is_empty() { vec![] } else { to.to_vec() };
    let (mut at, mut rest) = (x % GRAIN * 4, &mut *to);
    let y = y % GRAIN * GRAIN * 4;
    while !rest.is_empty() {
        let n = rest.len().min(GRAIN * 4 - at);
        let (now, next) = rest.split_at_mut(n);
        for ((q, m), v) in now.iter_mut().zip(&g.0[y + at..y + at + n]).zip(&g.1[y + at..y + at + n]) {
            *q = ((part(*q, *m) + *v + 128) >> 8) as u8;
        }
        (rest, at) = (next, 0);
    }
    // The dots are so weak that the round corners can take them in full or not at all.
    for ((q, o), c) in to.chunks_exact_mut(4).zip(old.chunks_exact(4)).zip(cov) {
        if *c < 128 {
            q.copy_from_slice(o);
        }
    }
}

/// Pixels with multiplied alpha, with one more opacity, through a mask. An empty mask is full everywhere.
fn image(to: &mut [u8], src: &[u8], solid: bool, a: f32, cov: &[u8]) {
    let n = near(a);
    if cov.is_empty() && solid {
        if n == 65536 {
            return to.copy_from_slice(src);
        }
        let (m, a) = ((65536 - n).min(65535) as u16, n as u16);
        for (q, s) in to.iter_mut().zip(src) {
            *q = ((part(*q, m) + part(*s, a) + 128) >> 8) as u8;
        }
        return;
    }
    let a = n >> 8;
    let one = |q: &mut [u8], s: &[u8], a: u32| {
        let rest = 65536 - (s[3] as u32 * a * 257 >> 8);
        for i in 0..4 {
            q[i] = ((q[i] as u32 * rest + (s[i] as u32 * a << 8) + 32768) >> 16).min(255) as u8;
        }
    };
    if cov.is_empty() {
        to.chunks_exact_mut(4).zip(src.chunks_exact(4)).filter(|(_, s)| s[3] > 0).for_each(|(q, s)| one(q, s, a));
    } else {
        to.chunks_exact_mut(4).zip(src.chunks_exact(4)).zip(cov).for_each(|((q, s), m)| one(q, s, a * (*m as u32 + (*m as u32 >> 7)) >> 8));
    }
}

/// A part of one line of an image, larger or smaller, with soft steps. `k` = pixels of the picture for one of the image,
/// `at` = where the image starts.
pub fn sample(img: &[u8], (w, h): (usize, usize), (kx, ky): (f32, f32), at: (f32, f32), y: i32, x: i32, out: &mut [u8]) {
    let v = ((y as f32 + 0.5 - at.1) / ky - 0.5).clamp(0.0, (h - 1) as f32);
    let (y0, fy) = (v as usize, ((v - v.floor()) * 256.0) as u32);
    let y1 = (y0 + 1).min(h - 1);
    let (a, b) = (&img[y0 * w * 4..(y0 + 1) * w * 4], &img[y1 * w * 4..(y1 + 1) * w * 4]);
    // The place in the image, with 32 bits behind the point. It must not depend on where the part starts.
    const ONE: f64 = (1u64 << 32) as f64;
    let step = (ONE / kx as f64) as i64;
    let (mut u, last) = ((((0.5 - at.0 as f64) / kx as f64 - 0.5) * ONE) as i64 + step * x as i64, ((w - 1) as i64) << 32);
    for q in out.chunks_exact_mut(4) {
        let p = u.clamp(0, last);
        let (i, fx) = ((p >> 32) as usize * 4, (p >> 24 & 255) as u32);
        let j = (i + 4).min(w * 4 - 4);
        let (a0, a1, b0, b1) = (&a[i..i + 4], &a[j..j + 4], &b[i..i + 4], &b[j..j + 4]);
        for c in 0..4 {
            let t = a0[c] as u32 * (256 - fx) + a1[c] as u32 * fx;
            let l = b0[c] as u32 * (256 - fx) + b1[c] as u32 * fx;
            q[c] = ((t * (256 - fy) + l * fy + 32768) >> 16) as u8;
        }
        u += step;
    }
}

#[cfg(test)]
impl Paint {
    /// The next picture is new everywhere.
    pub fn again(&mut self) {
        self.last.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Many random pictures, each one a little different from the one before. To draw only the differences must give
    /// exactly the same pixels as to draw everything.
    #[test]
    fn a_part_is_like_all() {
        let mut s = 7u32;
        let mut n = move |most: u32| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            s % most
        };
        const W: usize = 420;
        const H: usize = 300;
        let grain = Arc::new(Grain::new(0.3));
        let img = |solid: bool| Arc::new(Image { w: 90, h: 60, px: (0..90 * 60).flat_map(|i| if solid { [i as u8, (i / 90) as u8 * 4, 200, 255] } else { [40, 20, i as u8 / 4, 90] }).collect(), solid });
        let (solid, thin) = (img(true), img(false));
        let mask = Arc::new(Mask { w: 13, h: 9, px: (0..13 * 9).map(|i| (i * 37 % 256) as u8).collect() });
        let mut any = |room: Px| -> (Px, What) {
            let (x, y) = (n(W as u32 * 4) as f32 / 4.0 - 20.0, n(H as u32 * 4) as f32 / 4.0 - 20.0);
            let q = Q { l: x, t: y, r: x + 4.0 + n(300) as f32 / 4.0, b: y + 4.0 + n(200) as f32 / 4.0 };
            let c = |a: u32| C(a.wrapping_mul(2654435761) >> 8, (a % 5) as f32 / 4.0);
            let rad = q.round(n(16) as f32);
            let (x0, y0) = (q.l.floor() as i32, q.t.floor() as i32);
            let ink = match n(6) {
                0 => Ink::Grain(grain.clone()),
                1 => Ink::Image(solid.clone(), x0, y0, 1.0),
                2 => Ink::Image(solid.clone(), x0, y0, 0.3),
                3 => Ink::Soft(thin.clone(), (0.8, 1.3), (q.l, q.t), 0.9),
                _ => Ink::Colour(c(n(999)), c(n(999)), q.t, q.b),
            };
            match n(6) {
                5 => (and(q.px(), room), What::Hole(q, rad)),
                0 => (and([x0, y0, x0 + 13, y0 + 9], room), What::Masks(c(n(999)), vec![(mask.clone(), x0, y0)])),
                1 => {
                    let h = q.grow(-1.5);
                    (and(q.px(), room), What::Box(q, rad, Some((h, h.round(rad - 1.5))), ink))
                }
                _ => (and(q.px(), room), What::Box(q, rad, None, ink)),
            }
        };
        let mut r = 99u32;
        let mut rnd = move |most: usize| {
            r = r.wrapping_mul(1664525).wrapping_add(1013904223);
            (r >> 8) as usize % most
        };
        let same = |w: &What| match w {
            What::Clear(c) => What::Clear(*c),
            What::Masks(c, v) => What::Masks(*c, v.clone()),
            What::Hole(q, r) => What::Hole(*q, *r),
            What::Clip(q, r) => What::Clip(*q, *r),
            What::Unclip(q, r) => What::Unclip(*q, *r),
            What::Box(q, r, h, i) => What::Box(*q, *r, *h, match i {
                Ink::Colour(a, b, c, d) => Ink::Colour(*a, *b, *c, *d),
                Ink::Grain(g) => Ink::Grain(g.clone()),
                Ink::Image(i, x, y, a) => Ink::Image(i.clone(), *x, *y, *a),
                Ink::Soft(i, k, p, a) => Ink::Soft(i.clone(), *k, *p, *a),
            }),
        };
        let all = [0, 0, W as i32, H as i32];
        let panel = Q { l: 30.0, t: 20.0, r: 390.0, b: 280.0 };
        let (mut out, mut inside): (Vec<_>, Vec<_>) = ((0..30).map(|_| any(all)).collect(), (0..60).map(|_| any(panel.px())).collect());
        let mut p = Paint::new(W, H);
        let mut small = 0;
        for round in 0..400 {
            for _ in 0..rnd(3) {
                let v = if rnd(2) == 0 { (&mut out, all) } else { (&mut inside, panel.px()) };
                let at = rnd(v.0.len());
                match rnd(3) {
                    0 => v.0[at] = any(v.1),
                    1 => v.0.insert(at, any(v.1)),
                    _ if v.0.len() > 10 => drop(v.0.remove(at)),
                    _ => {}
                }
            }
            let list = |p: &mut Paint| {
                p.begin();
                p.add(all, What::Clear(0x102030));
                p.add(panel.px(), What::Clip(panel, 12.0));
                inside.iter().for_each(|(at, w)| p.add(*at, same(w)));
                p.add(panel.px(), What::Unclip(panel, 12.0));
                out.iter().for_each(|(at, w)| p.add(*at, same(w)));
                p.end();
            };
            p.new.clear();
            list(&mut p);
            small += (p.new.iter().map(size).sum::<i64>() < size(&all) / 2) as u32;
            let mut full = Paint::new(W, H);
            list(&mut full);
            if let Some(i) = p.data.iter().zip(&full.data).position(|(a, b)| a != b) {
                panic!("picture {round}: pixel {}, {} is {} and not {}", i / 4 % W, i / 4 / W, p.data[i], full.data[i]);
            }
            // Something small on top, as the turning sign of the button. It is gone in the next picture.
            if rnd(4) == 0 {
                p.begin();
                let (at, w) = any(all);
                p.add(at, w);
                p.end();
            }
        }
        assert!(small > 300, "only {small} of 400 pictures were small");
    }

    #[test]
    fn colours_are_exact() {
        for (a, q) in [(0.0, 77u8), (0.5, 0), (0.25, 255), (0.004, 17), (0.999, 200)] {
            let mut v = vec![q; 4 * 37];
            flat(&mut v, 0x4080ff, a);
            for (i, c) in [255u32, 128, 64, 255].into_iter().enumerate() {
                let want = q as f32 * (1.0 - a) + c as f32 * a;
                assert!(v.iter().skip(i).step_by(4).all(|v| (*v as f32 - want).abs() < 0.51), "{a} {q} {c}: {} and not {want}", v[i]);
            }
        }
    }
}
