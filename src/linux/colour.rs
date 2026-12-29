//! A decoded picture as BGRA, for the screen. This runs for each picture of a clip that plays, so it must be fast: with 1080
//! lines there are 2 million points. The compositors take no other colours from RAM: Hyprland only has forms of RGB.
//!
//! `player::bgra` makes the small pictures for the library, with the same numbers.

use crate::av::ff;
use ff::AVPixelFormat::*;

/// The numbers for one kind of colours, in 1/65536.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colours {
    pub black: i32,
    pub y: i32,
    pub rv: i32,
    pub gu: i32,
    pub gv: i32,
    pub bu: i32,
}

/// The forms of pictures that are known here.
pub fn kind(f: &ff::AVFrame) -> Option<ff::AVPixelFormat> {
    [AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUVJ420P, AV_PIX_FMT_NV12, AV_PIX_FMT_YUV420P10LE].into_iter().find(|k| *k as i32 == f.format)
}

/// BT.601 in place of BT.709. Clips of OpenClip say BT.709. Small videos of others that say nothing have the older numbers.
pub fn is_old(f: &ff::AVFrame) -> bool {
    use ff::AVColorSpace::*;
    matches!(f.colorspace, AVCOL_SPC_BT470BG | AVCOL_SPC_SMPTE170M) || f.colorspace == AVCOL_SPC_UNSPECIFIED && f.height < 720
}

impl Colours {
    pub fn of(f: &ff::AVFrame) -> Colours {
        let full = f.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG || kind(f) == Some(AV_PIX_FMT_YUVJ420P);
        let old = is_old(f);
        let (kr, kb) = if old { (0.299, 0.114) } else { (0.2126, 0.0722) };
        let (ys, cs) = if full { (1.0, 1.0) } else { (255.0 / 219.0, 255.0 / 224.0) };
        let fix = |v: f64| (v * 65536.0).round() as i32;
        let kg = 1.0 - kr - kb;
        Colours {
            black: if full { 0 } else { 16 },
            y: fix(ys),
            rv: fix(2.0 * (1.0 - kr) * cs),
            gu: fix(2.0 * (1.0 - kb) * kb / kg * cs),
            gv: fix(2.0 * (1.0 - kr) * kr / kg * cs),
            bu: fix(2.0 * (1.0 - kb) * cs),
        }
    }
}

/// One line of a plane. Safe when the decoder made the plane for at least `y` + 1 lines.
pub unsafe fn plane(f: &ff::AVFrame, p: usize, y: usize, bytes: usize) -> &[u8] {
    std::slice::from_raw_parts(f.data[p].offset(y as isize * f.linesize[p] as isize), bytes)
}

/// For several threads that only read the picture.
pub struct Shared<'a>(&'a ff::AVFrame);

// Safe: the decoder is not at work on a picture that it gave away, and who uses this waits for its threads.
unsafe impl Sync for Shared<'_> {}

impl<'a> Shared<'a> {
    pub fn new(f: &'a ff::AVFrame) -> Self {
        Shared(f)
    }
    pub fn get(&self) -> &ff::AVFrame {
        self.0
    }
}

/// Write the picture to `out`: `skip` bytes from one line to the next. False: this form is not known.
/// `more` points at the right edge and below get the colour of the last one, so that a smooth larger picture has clean edges.
pub fn draw(f: &ff::AVFrame, out: &mut [u8], skip: usize, more: usize) -> bool {
    let Some(kind) = kind(f) else { return false };
    let (w, h) = (f.width as usize, f.height as usize);
    if w < 2 || h < 2 || out.len() < (h + more - 1) * skip + (w + more) * 4 {
        return false;
    }
    let c = Colours::of(f);
    let half = w.div_ceil(2);
    let shared = Shared(f);
    let lines = |first: usize, out: &mut [u8]| {
        let f = shared.get();
        let mut own = [vec![0u8; w], vec![0u8; half], vec![0u8; half]];
        for (i, to) in out.chunks_mut(skip).enumerate() {
            // Below the picture: its last line again.
            let y = (first + i).min(h - 1);
            // Safe: the decoder made all planes for this size.
            let [l, u, v] = unsafe {
                match kind {
                    AV_PIX_FMT_NV12 => {
                        let [_, u, v] = &mut own;
                        for ((u, v), p) in u.iter_mut().zip(v.iter_mut()).zip(plane(f, 1, y / 2, half * 2).chunks_exact(2)) {
                            (*u, *v) = (p[0], p[1]);
                        }
                        [plane(f, 0, y, w), &own[1], &own[2]]
                    }
                    AV_PIX_FMT_YUV420P10LE => {
                        for (p, o) in own.iter_mut().enumerate() {
                            let n = o.len();
                            for (o, b) in o.iter_mut().zip(plane(f, p, if p == 0 { y } else { y / 2 }, n * 2).chunks_exact(2)) {
                                *o = (u16::from_le_bytes([b[0], b[1]]) >> 2) as u8;
                            }
                        }
                        [&own[0][..], &own[1], &own[2]]
                    }
                    _ => [plane(f, 0, y, w), plane(f, 1, y / 2, half), plane(f, 2, y / 2, half)],
                }
            };
            line(l, u, v, &c, &mut to[..w * 4]);
            let last: [u8; 4] = to[w * 4 - 4..w * 4].try_into().unwrap();
            to[w * 4..].chunks_exact_mut(4).take(more).for_each(|p| p.copy_from_slice(&last));
        }
    };
    let all = h + more;
    let out = &mut out[..(all - 1) * skip + (w + more) * 4];
    // One processor is enough for 1440 lines. For 4K each picture would need too long.
    let lines = &lines;
    let n = if w * h > 4_000_000 { std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 4) } else { 1 };
    if n == 1 {
        lines(0, out);
    } else {
        let rows = all.div_ceil(n);
        std::thread::scope(|s| out.chunks_mut(rows * skip).enumerate().for_each(|(i, d)| drop(s.spawn(move || lines(i * rows, d)))));
    }
    true
}

fn line(y: &[u8], u: &[u8], v: &[u8], c: &Colours, out: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // Safe: this processor has it.
        return unsafe { line_avx2(y, u, v, c, out) };
    }
    points(y, u, v, c, out)
}

/// The same code. The compiler may use larger registers for it.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn line_avx2(y: &[u8], u: &[u8], v: &[u8], c: &Colours, out: &mut [u8]) {
    points(y, u, v, c, out)
}

#[inline(always)]
fn points(y: &[u8], u: &[u8], v: &[u8], c: &Colours, out: &mut [u8]) {
    const N: usize = 16;
    let one = |y: i32, u: i32, v: i32| {
        let y = (y - c.black) * c.y + 32768;
        let b = ((y + c.bu * u) >> 16).clamp(0, 255);
        let g = ((y - c.gu * u - c.gv * v) >> 16).clamp(0, 255);
        let r = ((y + c.rv * v) >> 16).clamp(0, 255);
        b | g << 8 | r << 16 | 255 << 24
    };
    let n = y.len() / N;
    for (((q, y), u), v) in out.chunks_exact_mut(N * 4).zip(y.chunks_exact(N)).zip(u.chunks_exact(N / 2)).zip(v.chunks_exact(N / 2)) {
        let (mut a, mut b) = ([0i32; N], [0i32; N]);
        for i in 0..N / 2 {
            (a[2 * i], a[2 * i + 1]) = (u[i] as i32 - 128, u[i] as i32 - 128);
            (b[2 * i], b[2 * i + 1]) = (v[i] as i32 - 128, v[i] as i32 - 128);
        }
        let mut p = [0i32; N];
        for i in 0..N {
            p[i] = one(y[i] as i32, a[i], b[i]);
        }
        for (q, p) in q.chunks_exact_mut(4).zip(p) {
            q.copy_from_slice(&p.to_le_bytes());
        }
    }
    for i in n * N..y.len() {
        out[i * 4..i * 4 + 4].copy_from_slice(&one(y[i] as i32, u[i / 2] as i32 - 128, v[i / 2] as i32 - 128).to_le_bytes());
    }
}
