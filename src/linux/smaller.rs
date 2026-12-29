//! Makes a picture smaller for a copy for Discord: from the decoder's form of the colours to NV12 with 8 bits, the form that
//! each encoder takes.
//!
//! Each new point is a mean of the old points around it, with a cubic curve as the weights (the same as "bicubic" in other
//! programs). First from top to bottom, then from left to right.

use crate::av::{self, ff};
use crate::colour;
use ff::AVPixelFormat::*;
use std::io::{Error, ErrorKind, Result};

/// For each new point of a line: the first old point, and the weight of each one from there. All weights together are 1 << 14.
struct Steps {
    first: Vec<usize>,
    weights: Vec<i32>,
    /// So many weights for each point.
    many: usize,
}

/// The curve: 1 in the middle, 0 at a distance of 1, slightly below 0 up to a distance of 2.
fn curve(x: f64) -> f64 {
    let x = x.abs();
    if x < 1.0 {
        1.5 * x * x * x - 2.5 * x * x + 1.0
    } else if x < 2.0 {
        -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
    } else {
        0.0
    }
}

impl Steps {
    /// `at`: where in its cell a point lies, 0.5 = in the middle. The colours of a video lie at the left side, over the first
    /// of their two points: that is 0.25.
    fn new(from: usize, to: usize, at: f64) -> Steps {
        let k = from as f64 / to as f64;
        // A smaller picture: the curve covers more points, and no small detail is lost or flickers.
        let wide = k.max(1.0);
        let many = ((wide * 4.0).ceil() as usize + 1).min(from);
        let (mut first, mut weights) = (vec![], vec![]);
        for i in 0..to {
            let mid = (i as f64 + at) * k - at;
            let a = (mid - wide * 2.0).ceil() as i64;
            let start = a.clamp(0, (from - many) as i64);
            let mut w = vec![0.0; many];
            for j in a..=(mid + wide * 2.0).floor() as i64 {
                // The points outside of the picture are like the last one inside.
                w[(j.clamp(0, from as i64 - 1) - start).clamp(0, many as i64 - 1) as usize] += curve((j as f64 - mid) / wide);
            }
            let sum: f64 = w.iter().sum();
            let mut w: Vec<i32> = w.iter().map(|x| (x / sum * 16384.0).round() as i32).collect();
            // Exactly 1 in sum: a plain area keeps its colour.
            let rest = 16384 - w.iter().sum::<i32>();
            *w.iter_mut().max().unwrap() += rest;
            first.push(start as usize);
            weights.extend(w);
        }
        Steps { first, weights, many }
    }

    fn of(&self, i: usize) -> (usize, &[i32]) {
        (self.first[i], &self.weights[i * self.many..(i + 1) * self.many])
    }
}

/// From one size to another. Made one time for all pictures of a clip.
pub struct Smaller {
    from: (usize, usize),
    to: (usize, usize),
    /// Across and down, for the brightness and for the colours.
    steps: [(Steps, Steps); 2],
    /// From the numbers of a clip that uses all of 0 to 255 to 16 to 235, or 16 to 240 for the colours.
    full: Option<[[u8; 256]; 2]>,
}

impl Smaller {
    /// For pictures like `f`.
    pub fn new(f: &ff::AVFrame, w: u32, h: u32) -> Result<Smaller> {
        let kind = colour::kind(f).ok_or_else(|| Error::new(ErrorKind::Unsupported, "this form of the colours"))?;
        let (from, to) = ((f.width as usize, f.height as usize), (w as usize, h as usize));
        if from.0 < 2 || from.1 < 2 || to.0 < 2 || to.1 < 2 || to.0 % 2 + to.1 % 2 > 0 {
            return Err(Error::new(ErrorKind::InvalidData, "this size"));
        }
        let half = |v: (usize, usize)| (v.0.div_ceil(2), v.1.div_ceil(2));
        let ((fw, fh), (tw, th)) = (half(from), half(to));
        let full = f.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG || kind == AV_PIX_FMT_YUVJ420P;
        let table = |to: f64, zero: f64, first: f64| std::array::from_fn(|i| ((i as f64 - zero) * to / 255.0 + first).round() as u8);
        Ok(Smaller {
            steps: [(Steps::new(from.0, to.0, 0.5), Steps::new(from.1, to.1, 0.5)), (Steps::new(fw, tw, 0.25), Steps::new(fh, th, 0.5))],
            full: full.then(|| [table(219.0, 0.0, 16.0), table(224.0, 128.0, 128.0)]),
            from,
            to,
        })
    }

    /// `out` is an NV12 picture with the new size, and `f` has the size and the form of the first one.
    pub fn draw(&self, f: &ff::AVFrame, out: &mut av::Frame) -> Result<()> {
        let kind = colour::kind(f).filter(|_| (f.width as usize, f.height as usize) == self.from);
        let kind = kind.ok_or_else(|| Error::new(ErrorKind::Unsupported, "the size of the clip changes"))?;
        let half = |v: usize| v.div_ceil(2);
        let (w, h) = self.to;
        // Safe: `out` has these planes, and no thread writes to the same one.
        let planes = unsafe {
            [(0, h), (1, h / 2)].map(|(p, n)| std::slice::from_raw_parts_mut(out.data[p], out.linesize[p] as usize * (n - 1) + w))
        };
        let [light, colours] = planes;
        let (ls, cs) = (out.linesize[0] as usize, out.linesize[1] as usize);
        let f = &colour::Shared::new(f);
        let full = |c: usize| self.full.as_ref().map(|t| &t[c]);
        std::thread::scope(|s| {
            // The brightness has two thirds of the work, so it gets two threads.
            let (top, low) = light.split_at_mut(ls * (h / 2));
            for (first, part) in [(0, top), (h / 2, low)] {
                s.spawn(move || {
                    let read = |y: usize, o: &mut [u8]| unsafe { line(f.get(), kind, 0, y, o) };
                    plane(&self.steps[0], self.from.0, first, part, ls, w, full(0), &read);
                });
            }
            for c in 0..2 {
                let mut one = vec![0u8; w / 2 * (h / 2)];
                let read = |y: usize, o: &mut [u8]| unsafe { line(f.get(), kind, c + 1, y, o) };
                plane(&self.steps[1], half(self.from.0), 0, &mut one, w / 2, w / 2, full(1), &read);
                for (o, v) in colours.chunks_mut(cs).zip(one.chunks_exact(w / 2)) {
                    o[c..].iter_mut().step_by(2).zip(v).for_each(|(o, v)| *o = *v);
                }
            }
        });
        Ok(())
    }
}

/// Line `y` of a plane with 8 bits for each point. Safe when the decoder made the plane for at least `y` + 1 lines.
unsafe fn line(f: &ff::AVFrame, kind: ff::AVPixelFormat, p: usize, y: usize, out: &mut [u8]) {
    let n = out.len();
    let two = kind == AV_PIX_FMT_NV12 && p > 0;
    if two {
        let l = colour::plane(f, 1, y, n * 2);
        out.iter_mut().zip(l[p - 1..].iter().step_by(2)).for_each(|(o, v)| *o = *v);
    } else if kind == AV_PIX_FMT_YUV420P10LE {
        let l = colour::plane(f, p, y, n * 2);
        out.iter_mut().zip(l.chunks_exact(2)).for_each(|(o, b)| *o = ((u16::from_le_bytes([b[0], b[1]]) + 2) >> 2).min(255) as u8);
    } else {
        out.copy_from_slice(colour::plane(f, p, y, n));
    }
}

/// The lines from `first` on into `out`, which has `skip` bytes from one line to the next and `w` points in each.
#[allow(clippy::too_many_arguments)]
fn plane(steps: &(Steps, Steps), from: usize, first: usize, out: &mut [u8], skip: usize, w: usize, full: Option<&[u8; 256]>, read: &dyn Fn(usize, &mut [u8])) {
    let (across, down) = steps;
    // The old lines that the next new line needs too.
    let mut ring: Vec<(usize, Vec<u8>)> = (0..down.many).map(|_| (usize::MAX, vec![0; from])).collect();
    let mut tall = vec![0i32; from];
    for (i, out) in out.chunks_mut(skip).enumerate() {
        let (a, weights) = down.of(first + i);
        tall.fill(1 << 7);
        for (k, v) in weights.iter().enumerate().filter(|v| *v.1 != 0) {
            let y = a + k;
            let l = &mut ring[y % down.many];
            if l.0 != y {
                read(y, &mut l.1);
                l.0 = y;
            }
            add(&mut tall, &l.1, *v);
        }
        // 6 bits more than the result.
        tall.iter_mut().for_each(|v| *v >>= 8);
        for (x, o) in out[..w].iter_mut().enumerate() {
            let (a, weights) = across.of(x);
            let sum: i32 = tall[a..a + across.many].iter().zip(weights).map(|(p, v)| p * v).sum();
            *o = ((sum + (1 << 19)) >> 20).clamp(0, 255) as u8;
        }
        if let Some(t) = full {
            out[..w].iter_mut().for_each(|v| *v = t[*v as usize]);
        }
    }
}

fn add(to: &mut [i32], l: &[u8], v: i32) {
    to.iter_mut().zip(l).for_each(|(o, p)| *o += *p as i32 * v);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(w: usize, h: usize, kind: ff::AVPixelFormat, y: impl Fn(usize, usize) -> u8, c: impl Fn(usize, usize, usize) -> u8) -> av::Frame {
        let mut f = av::Frame::new().unwrap();
        (f.width, f.height, f.format) = (w as i32, h as i32, kind as i32);
        f.allocate().unwrap();
        let ten = kind == AV_PIX_FMT_YUV420P10LE;
        let put = |p: usize, x: usize, yy: usize, v: u8| unsafe {
            let l = f.data[p].add(yy * f.linesize[p] as usize);
            if ten { (l as *mut u16).add(x).write((v as u16) << 2) } else { *l.add(x) = v }
        };
        for yy in 0..h {
            (0..w).for_each(|x| put(0, x, yy, y(x, yy)));
        }
        for yy in 0..h.div_ceil(2) {
            for x in 0..w.div_ceil(2) {
                for p in 0..2 {
                    if kind == AV_PIX_FMT_NV12 { put(1, x * 2 + p, yy, c(p, x, yy)) } else { put(p + 1, x, yy, c(p, x, yy)) }
                }
            }
        }
        f
    }

    fn get(f: &av::Frame, p: usize, x: usize, y: usize) -> i32 {
        unsafe { *f.data[p].add(y * f.linesize[p] as usize + x) as i32 }
    }

    #[test]
    fn plain_colours_and_soft_ones() {
        for kind in [AV_PIX_FMT_NV12, AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUV420P10LE, AV_PIX_FMT_YUVJ420P] {
            for (w, h) in [(1920, 1080), (1921, 1081), (640, 480)] {
                // A slope: each new point has the brightness of its own place. The colours have a slope too.
                let f = picture(w, h, kind, |x, y| (20 + x * 100 / w + y * 90 / h) as u8, |p, x, _| if p == 0 { 77 } else { (60 + x * 2 * 120 / w) as u8 });
                for (tw, th) in [(1280, 720), (852, 480), (480, 270), (w / 2 * 2, h / 2 * 2)] {
                    if tw > w {
                        continue;
                    }
                    let mut o = av::Frame::nv12(tw as u32, th as u32).unwrap();
                    Smaller::new(&f, tw as u32, th as u32).unwrap().draw(&f, &mut o).unwrap();
                    let full = kind == AV_PIX_FMT_YUVJ420P;
                    let (light, colour) = (|v: f64| if full { v * 219.0 / 255.0 + 16.0 } else { v }, |v: f64| if full { (v - 128.0) * 224.0 / 255.0 + 128.0 } else { v });
                    for y in (0..th).step_by(37).chain([th - 1]) {
                        for x in (0..tw).step_by(41).chain([tw - 1]) {
                            let want = light(20.0 + (x as f64 + 0.5) / tw as f64 * 100.0 + (y as f64 + 0.5) / th as f64 * 90.0 - 1.0);
                            assert!((get(&o, 0, x, y) as f64 - want).abs() <= 1.6, "{kind:?} {w}x{h} {tw}x{th} {x},{y}: {} {want}", get(&o, 0, x, y));
                        }
                    }
                    for y in (0..th / 2).step_by(23) {
                        for x in (0..tw / 2).step_by(29) {
                            assert_eq!(get(&o, 1, x * 2, y) as f64, colour(77.0).round(), "{kind:?}");
                            // The place of a colour is over the left one of its two points.
                            let want = colour(60.0 + (x as f64 * 2.0 + 0.5) / tw as f64 * 120.0 - 0.7);
                            assert!((get(&o, 1, x * 2 + 1, y) as f64 - want).abs() <= 1.6, "{kind:?} {w}x{h} {tw}x{th} {x},{y}: {} {want}", get(&o, 1, x * 2 + 1, y));
                        }
                    }
                }
            }
        }
    }

    /// Without a change of the size the picture stays exactly the same, also with sharp edges.
    #[test]
    fn the_same_size() {
        let y = |x: usize, y: usize| (x * 7919 + y * 104729) as u8;
        let c = |p: usize, x: usize, y: usize| (x * 31 + y * 57 + p * 91) as u8;
        let f = picture(322, 180, AV_PIX_FMT_YUV420P, y, c);
        let mut o = av::Frame::nv12(322, 180).unwrap();
        Smaller::new(&f, 322, 180).unwrap().draw(&f, &mut o).unwrap();
        assert!((0..180).all(|b| (0..322).all(|a| get(&o, 0, a, b) == y(a, b) as i32)));
        assert!((0..90).all(|b| (0..161).all(|a| (0..2).all(|p| get(&o, 1, a * 2 + p, b) == c(p, a, b) as i32))));
    }

    #[test]
    #[ignore]
    fn smaller_time() {
        let f = picture(1920, 1080, AV_PIX_FMT_YUV420P, |x, y| (x ^ y) as u8, |_, x, _| x as u8);
        for (w, h) in [(1280, 720), (852, 480), (1920, 1080)] {
            let (s, mut o) = (Smaller::new(&f, w, h).unwrap(), av::Frame::nv12(w, h).unwrap());
            let t = std::time::Instant::now();
            (0..100).for_each(|_| s.draw(&f, &mut o).unwrap());
            println!("{w}x{h}: {:.2} ms", t.elapsed().as_secs_f64() * 10.0);
        }
    }
}
