//! The picture of the screen to NV12, on the processor. The rules are those of `convert.hlsl`: BT.709 with the limited
//! range, the colour is the mean of 2 x 2 pixels, and a pixel of a smaller picture is the mean of the area that it covers.
//!
//! The program is compiled for a small size (`opt-level = "z"`). Then the compiler makes no vector code by itself, and
//! this work would take the whole frame time. So the inner loops are written with AVX2. Each of them also exists without
//! AVX2, with the same result to the bit. The tests compare both, and compare them with an exact calculation.

use crate::shape::fit;

/// The order of the bytes in one pixel of the screen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Order {
    Bgrx,
    Rgbx,
    /// 10 bits for each colour in a number of 32 bits. Blue or red has the lowest bits.
    Blue10,
    Red10,
}

/// A picture of the screen.
pub struct Image<'a> {
    pub data: &'a [u8],
    /// Bytes from one line to the next.
    pub stride: usize,
    pub w: usize,
    pub h: usize,
    pub order: Order,
    /// How the compositor turned the picture, as in `wl_output`: 1 to 3 = by 90, 180 or 270 degrees against the clock.
    /// 4 more = left and right were changed before that.
    pub turn: u32,
}

/// An NV12 picture to write to.
pub struct Picture {
    pub y: *mut u8,
    pub uv: *mut u8,
    pub strides: (usize, usize),
    pub w: usize,
    pub h: usize,
    pub at: Place,
}

/// Where a picture for the encoder is. Only `Capture::convert` can write to the ones on a graphics card.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Place {
    Ram,
    /// The addresses are the ones of CUDA (cuda.rs).
    Cuda,
    /// A surface of VA-API: this is its `AVFrame`, and there are no addresses.
    Surface(*mut std::ffi::c_void),
}

/// 16 + 219 / 255 * (0.0722 B + 0.7152 G + 0.2126 R), in units of 1 / 2^15.
const Y: [i16; 3] = [2032, 20127, 5983];
const Y_ADD: i32 = (16 << 15) + (1 << 14);
/// 128 + 224 / 255 * (B - brightness) / 1.8556, and the same with R and 1.5748. For the sum of 4 pixels, in units of
/// 1 / 2^17. The sum of each line is zero, so grey is exactly 128.
const U: [i16; 3] = [14392, -11094, -3298];
const V: [i16; 3] = [-1320, -13072, 14392];
const UV_ADD: i32 = (128 << 17) + (1 << 16);

/// The three lines from above in the order of the pixels.
struct Factors([[i16; 3]; 3]);

impl Factors {
    fn new(order: Order) -> Factors {
        let blue_first = matches!(order, Order::Bgrx | Order::Blue10);
        Factors([Y, U, V].map(|k| if blue_first { k } else { [k[2], k[1], k[0]] }))
    }
}

/// Which pixels of a line (or which lines) make one new pixel, and how much of each. For a smaller picture this is the
/// covered area, for a larger one the two nearest pixels.
struct Taps {
    /// For each new pixel: the first old one.
    first: Vec<u32>,
    /// For each new pixel: `n` weights. Their sum is 2^14.
    weights: Vec<i16>,
    /// An even number.
    n: usize,
}

impl Taps {
    fn new(from: usize, to: usize) -> Taps {
        let step = from as f64 / to as f64;
        let mut all: Vec<(usize, Vec<f64>)> = Vec::with_capacity(to);
        for i in 0..to {
            if step >= 1.0 {
                let (a, b) = (i as f64 * step, ((i + 1) as f64 * step).min(from as f64));
                let x = (a + 1e-6) as usize;
                let end = ((b - 1e-6).ceil() as usize).clamp(x + 1, from);
                all.push((x, (x..end).map(|x| (((x + 1) as f64).min(b) - (x as f64).max(a)) / (b - a)).collect()));
            } else {
                let c = ((i as f64 + 0.5) * step - 0.5).clamp(0.0, (from - 1) as f64);
                all.push((c as usize, vec![1.0 - c.fract(), c.fract()]));
            }
        }
        let n = all.iter().map(|a| a.1.len()).max().unwrap_or(1).next_multiple_of(2);
        let mut weights = vec![0i16; to * n];
        for (w, (_, exact)) in weights.chunks_exact_mut(n).zip(&all) {
            w.iter_mut().zip(exact).for_each(|(w, e)| *w = (e * 16384.0).round() as i16);
            // The rounding must not make the picture darker or lighter.
            let most = (0..n).max_by_key(|i| w[*i]).unwrap();
            w[most] += (16384 - w.iter().map(|w| *w as i32).sum::<i32>()) as i16;
        }
        Taps { first: all.iter().map(|a| a.0 as u32).collect(), weights, n }
    }
}

/// Makes a picture smaller or larger, line by line.
struct Scaler {
    from: (usize, usize),
    to: (usize, usize),
    down: Taps,
    across: Taps,
    /// One line with the new height and the old width, in units of 1/64. Some zeros follow, so a read can go too far.
    mid: Vec<i16>,
}

impl Scaler {
    fn new(from: (usize, usize), to: (usize, usize)) -> Scaler {
        let (down, across) = (Taps::new(from.1, to.1), Taps::new(from.0, to.0));
        let mid = vec![0; (from.0 + across.n + 8) * 4];
        Scaler { from, to, down, across, mid }
    }

    /// The new line `y`. `row` gives the old lines.
    fn line(&mut self, y: usize, row: &dyn Fn(usize) -> *const u8, out: &mut [u8], fast: bool) {
        let n = self.down.n;
        let first = self.down.first[y] as usize;
        let rows: Vec<*const u8> = (0..n).map(|k| row((first + k).min(self.from.1 - 1))).collect();
        let bytes = self.from.0 * 4;
        assert!(out.len() >= self.to.0 * 4 && self.mid.len() >= bytes + 32);
        // Safe: each line has `bytes` bytes, and `mid` and `out` are long enough.
        unsafe {
            down(&rows, &self.down.weights[y * n..][..n], bytes, self.mid.as_mut_ptr(), fast);
            across(self.mid.as_ptr(), &self.across, out.as_mut_ptr(), fast);
        }
    }
}

/// Converts the pictures of one recording.
pub struct Converter {
    fast: bool,
    scaler: Option<Scaler>,
    /// Two lines in the new size.
    lines: [Vec<u8>; 2],
    /// The picture with 8 bits for each colour and the right side up, when the screen gives another one.
    upright: Vec<u8>,
}

impl Converter {
    pub fn new() -> Converter {
        Converter { fast: fast(), scaler: None, lines: [vec![], vec![]], upright: vec![] }
    }

    pub fn method(&self) -> &'static str {
        if self.fast { "processor (AVX2)" } else { "processor" }
    }

    /// A copy of a picture, with 8 bits for each colour and the right side up: the bytes, the size and the order.
    pub fn keep(&mut self, img: &Image) -> (Vec<u8>, usize, usize, Order) {
        let size = if img.turn % 2 == 1 { (img.h, img.w) } else { (img.w, img.h) };
        let mut v = vec![0; size.0 * size.1 * 4];
        turned(img, size, matches!(img.order, Order::Blue10 | Order::Red10), &mut v, self.fast);
        (v, size.0, size.1, if matches!(img.order, Order::Bgrx | Order::Blue10) { Order::Bgrx } else { Order::Rgbx })
    }

    /// Write `img` into `out`. A picture with another shape gets black bars.
    pub fn convert(&mut self, img: &Image, out: &Picture) {
        assert!(img.w > 0 && img.h > 0 && img.stride >= img.w * 4 && img.data.len() >= img.stride * (img.h - 1) + img.w * 4);
        assert!(out.at == Place::Ram && out.w % 2 == 0 && out.h % 2 == 0 && out.strides.0 >= out.w && out.strides.1 >= out.w);
        let ten = matches!(img.order, Order::Blue10 | Order::Red10);
        let (size, stride, data) = if ten || img.turn != 0 {
            let size = if img.turn % 2 == 1 { (img.h, img.w) } else { (img.w, img.h) };
            self.upright.resize(size.0 * size.1 * 4, 0);
            turned(img, size, ten, &mut self.upright, self.fast);
            (size, size.0 * 4, self.upright.as_ptr())
        } else {
            self.upright = vec![];
            ((img.w, img.h), img.stride, img.data.as_ptr())
        };
        let k = Factors::new(img.order);
        let place = fit((size.0 as u32, size.1 as u32), (out.w as u32, out.h as u32));
        let (x0, y0, w, h) = (place.0 as usize, place.1 as usize, place.2 as usize, place.3 as usize);
        bars(out, x0, y0, w, h);
        // NV12 has no odd sizes: then the last line or column is not in the picture. This is no reason to scale.
        let same = size.0 - size.0.min(w) <= 1 && size.1 - size.1.min(h) <= 1 && w <= size.0 && h <= size.1;
        if !same && self.scaler.as_ref().map_or(true, |s| s.from != size || s.to != (w, h)) {
            self.scaler = Some(Scaler::new(size, (w, h)));
            self.lines.iter_mut().for_each(|l| *l = vec![0; w * 4]);
        }
        let row = |y: usize| unsafe { data.add(y * stride) };
        for y in (0..h).step_by(2) {
            let mut two = [row(y), row(y + 1)];
            if !same {
                for i in 0..2 {
                    self.scaler.as_mut().unwrap().line(y + i, &row, &mut self.lines[i], self.fast);
                    two[i] = self.lines[i].as_ptr();
                }
            }
            // Safe: the asserts above, and the place is inside of `out`.
            unsafe {
                for i in 0..2 {
                    bright(two[i], w, &k, out.y.add((y0 + y + i) * out.strides.0 + x0), self.fast);
                }
                colour(two[0], two[1], w, &k, out.uv.add((y0 + y) / 2 * out.strides.1 + x0), self.fast);
            }
        }
    }
}

/// All black.
pub fn black(out: &Picture) {
    bars(out, 0, 0, 0, 0);
}

/// Black around the picture.
fn bars(out: &Picture, x0: usize, y0: usize, w: usize, h: usize) {
    if (w, h) == (out.w, out.h) {
        return;
    }
    for (plane, stride, black, part) in [(out.y, out.strides.0, 16, 1), (out.uv, out.strides.1, 128, 2)] {
        for y in 0..out.h / part {
            let inside = y >= y0 / part && y < (y0 + h) / part;
            // Safe: both parts are inside of the line.
            unsafe {
                let line = plane.add(y * stride);
                std::ptr::write_bytes(line, black, if inside { x0 } else { out.w });
                if inside {
                    std::ptr::write_bytes(line.add(x0 + w), black, out.w - x0 - w);
                }
            }
        }
    }
}

/// Undo the turn of the compositor, and make 8 bits of 10. The order of the colours stays.
fn turned(img: &Image, size: (usize, usize), ten: bool, out: &mut [u8], fast: bool) {
    let (w, h) = size;
    // The place of pixel (x, y) of the upright picture in the picture that we have.
    let place = |x: usize, y: usize| {
        let x = if img.turn & 4 != 0 { w - 1 - x } else { x };
        let (a, b) = match img.turn & 3 {
            1 => (y, w - 1 - x),
            2 => (w - 1 - x, h - 1 - y),
            3 => (h - 1 - y, x),
            _ => (x, y),
        };
        b * img.stride + a * 4
    };
    if img.turn == 0 {
        for y in 0..h {
            out[y * w * 4..][..w * 4].copy_from_slice(&img.data[y * img.stride..][..w * 4]);
        }
    } else {
        assert!(out.len() >= w * h * 4 && [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)].iter().all(|c| place(c.0, c.1) + 4 <= img.data.len()));
        // One pixel more to the right, and one more down, are always the same distance.
        let start = place(0, 0) as isize;
        let (right, below) = (place(1.min(w - 1), 0) as isize - start, place(0, 1.min(h - 1)) as isize - start);
        // 16 lines at the same time: then all the bytes that the processor loads are of use.
        for block in (0..h).step_by(16) {
            let lines = (h - block).min(16);
            for x in 0..w {
                // Safe: the four corners are inside, so all the others are too.
                unsafe {
                    let mut from = img.data.as_ptr().offset(start + block as isize * below + x as isize * right);
                    let mut to = (out.as_mut_ptr() as *mut u32).add(block * w + x);
                    for _ in 0..lines {
                        to.write_unaligned((from as *const u32).read_unaligned());
                        from = from.wrapping_offset(below);
                        to = to.wrapping_add(w);
                    }
                }
            }
        }
    }
    if ten {
        eight_bits(&mut out[..w * h * 4], fast);
    }
}

fn eight_bits(v: &mut [u8], fast: bool) {
    #[allow(unused_mut)]
    let mut done = 0;
    #[cfg(target_arch = "x86_64")]
    if fast {
        done = unsafe { avx2::eight_bits(v.as_mut_ptr(), v.len() / 4) };
    }
    let _ = fast;
    for p in v[done * 4..].chunks_exact_mut(4) {
        let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
        p.copy_from_slice(&((v >> 2) & 0xff | (v >> 4) & 0xff00 | (v >> 6) & 0xff0000).to_le_bytes());
    }
}

/// `w` pixels to brightness.
unsafe fn bright(src: *const u8, w: usize, k: &Factors, out: *mut u8, fast: bool) {
    let mut x = 0;
    #[cfg(target_arch = "x86_64")]
    if fast {
        x = avx2::bright(src, w, &k.0[0], out);
    }
    let _ = fast;
    let k = k.0[0].map(|k| k as i32);
    while x < w {
        let p = src.add(x * 4);
        *out.add(x) = ((*p as i32 * k[0] + *p.add(1) as i32 * k[1] + *p.add(2) as i32 * k[2] + Y_ADD) >> 15) as u8;
        x += 1;
    }
}

/// Two lines with `w` pixels to one line of colour.
unsafe fn colour(a: *const u8, b: *const u8, w: usize, k: &Factors, out: *mut u8, fast: bool) {
    let mut x = 0;
    #[cfg(target_arch = "x86_64")]
    if fast {
        x = avx2::colour(a, b, w, &k.0[1], &k.0[2], out);
    }
    let _ = fast;
    while x + 1 < w {
        for (i, k) in k.0[1..].iter().enumerate() {
            let mut s = UV_ADD;
            for (c, k) in k.iter().enumerate() {
                let sum = |p: *const u8| *p.add(x * 4 + c) as i32 + *p.add(x * 4 + 4 + c) as i32;
                s += (sum(a) + sum(b)) * *k as i32;
            }
            *out.add(x + i) = (s >> 17) as u8;
        }
        x += 2;
    }
}

/// The weighted sum of some lines, in units of 1/64.
unsafe fn down(rows: &[*const u8], weights: &[i16], bytes: usize, out: *mut i16, fast: bool) {
    let mut x = 0;
    #[cfg(target_arch = "x86_64")]
    if fast {
        x = avx2::down(rows, weights, bytes, out);
    }
    let _ = fast;
    while x < bytes {
        let mut s = 1 << 7;
        for (r, w) in rows.iter().zip(weights) {
            s += *r.add(x) as i32 * *w as i32;
        }
        *out.add(x) = (s >> 8) as i16;
        x += 1;
    }
}

/// The weighted sum of some pixels of this line, as bytes.
unsafe fn across(mid: *const i16, t: &Taps, out: *mut u8, fast: bool) {
    let mut x = 0;
    #[cfg(target_arch = "x86_64")]
    if fast {
        x = avx2::across(mid, &t.first, &t.weights, t.n, out);
    }
    let _ = fast;
    while x < t.first.len() {
        let p = mid.add(t.first[x] as usize * 4);
        for c in 0..4 {
            let mut s = 1 << 19;
            for (k, w) in t.weights[x * t.n..][..t.n].iter().enumerate() {
                s += *p.add(k * 4 + c) as i32 * *w as i32;
            }
            *out.add(x * 4 + c) = (s >> 20) as u8;
        }
        x += 1;
    }
}

/// Can this processor do AVX2?
fn fast() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

/// The same loops with 32 bytes at the same time. Each one returns how far it came, and the loop above does the rest.
/// The small parts are macros: with `opt-level = "z"` the compiler would make a call of a function for each pixel.
#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::{UV_ADD, Y_ADD};
    use std::arch::x86_64::*;

    /// Two weights for `madd`.
    fn pair(a: i16, b: i16) -> i32 {
        (a as u16 as u32 | (b as u16 as u32) << 16) as i32
    }

    /// The three factors of a colour, and zero for the fourth byte, for two pixels in each half.
    #[target_feature(enable = "avx2")]
    unsafe fn factors(k: &[i16; 3]) -> __m256i {
        _mm256_set1_epi64x((pair(k[0], k[1]) as u32 as u64 | (pair(k[2], 0) as u32 as u64) << 32) as i64)
    }

    /// Four times 8 numbers to 32 bytes, in order.
    macro_rules! pack {
        ($a:expr, $b:expr, $c:expr, $d:expr, $order:expr) => {
            _mm256_permutevar8x32_epi32(_mm256_packus_epi16(_mm256_packs_epi32($a, $b), _mm256_packs_epi32($c, $d)), $order)
        };
    }

    #[target_feature(enable = "avx2")]
    pub unsafe fn bright(src: *const u8, w: usize, k: &[i16; 3], out: *mut u8) -> usize {
        let (k, add, zero, order) = (factors(k), _mm256_set1_epi32(Y_ADD), _mm256_setzero_si256(), _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7));
        /// 8 pixels.
        macro_rules! part {
            ($p:expr) => {{
                let v = _mm256_loadu_si256($p as *const _);
                let a = _mm256_madd_epi16(_mm256_unpacklo_epi8(v, zero), k);
                let b = _mm256_madd_epi16(_mm256_unpackhi_epi8(v, zero), k);
                _mm256_srai_epi32::<15>(_mm256_add_epi32(_mm256_hadd_epi32(a, b), add))
            }};
        }
        let mut x = 0;
        while x + 32 <= w {
            let p = src.add(x * 4);
            _mm256_storeu_si256(out.add(x) as *mut _, pack!(part!(p), part!(p.add(32)), part!(p.add(64)), part!(p.add(96)), order));
            x += 32;
        }
        x
    }

    #[target_feature(enable = "avx2")]
    pub unsafe fn colour(a: *const u8, b: *const u8, w: usize, u: &[i16; 3], v: &[i16; 3], out: *mut u8) -> usize {
        let (u, v, add, zero, order) = (factors(u), factors(v), _mm256_set1_epi32(UV_ADD), _mm256_setzero_si256(), _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7));
        /// 2 x 8 pixels to 4 pairs of colour.
        macro_rules! part {
            ($at:expr) => {{
                let (a, b) = (_mm256_loadu_si256(a.add($at) as *const _), _mm256_loadu_si256(b.add($at) as *const _));
                let lo = _mm256_add_epi16(_mm256_unpacklo_epi8(a, zero), _mm256_unpacklo_epi8(b, zero));
                let hi = _mm256_add_epi16(_mm256_unpackhi_epi8(a, zero), _mm256_unpackhi_epi8(b, zero));
                let s = _mm256_add_epi16(_mm256_unpacklo_epi64(lo, hi), _mm256_unpackhi_epi64(lo, hi));
                // u0 u1 v0 v1 to u0 v0 u1 v1
                let r = _mm256_shuffle_epi32::<0b11011000>(_mm256_hadd_epi32(_mm256_madd_epi16(s, u), _mm256_madd_epi16(s, v)));
                _mm256_srai_epi32::<17>(_mm256_add_epi32(r, add))
            }};
        }
        let mut x = 0;
        while x + 32 <= w {
            let at = x * 4;
            _mm256_storeu_si256(out.add(x) as *mut _, pack!(part!(at), part!(at + 32), part!(at + 64), part!(at + 96), order));
            x += 32;
        }
        x
    }

    #[target_feature(enable = "avx2")]
    pub unsafe fn down(rows: &[*const u8], weights: &[i16], bytes: usize, out: *mut i16) -> usize {
        let (n, zero) = (rows.len(), _mm256_setzero_si256());
        let (rows, weights) = (rows.as_ptr(), weights.as_ptr());
        let mut x = 0;
        while x + 32 <= bytes {
            let mut s0 = _mm256_set1_epi32(1 << 7);
            let (mut s1, mut s2, mut s3) = (s0, s0, s0);
            let mut i = 0;
            while i < n {
                let k = _mm256_set1_epi32(pair(*weights.add(i), *weights.add(i + 1)));
                let a = _mm256_loadu_si256((*rows.add(i)).add(x) as *const _);
                let b = _mm256_loadu_si256((*rows.add(i + 1)).add(x) as *const _);
                let (lo, hi) = (_mm256_unpacklo_epi8(a, b), _mm256_unpackhi_epi8(a, b));
                s0 = _mm256_add_epi32(s0, _mm256_madd_epi16(_mm256_unpacklo_epi8(lo, zero), k));
                s1 = _mm256_add_epi32(s1, _mm256_madd_epi16(_mm256_unpackhi_epi8(lo, zero), k));
                s2 = _mm256_add_epi32(s2, _mm256_madd_epi16(_mm256_unpacklo_epi8(hi, zero), k));
                s3 = _mm256_add_epi32(s3, _mm256_madd_epi16(_mm256_unpackhi_epi8(hi, zero), k));
                i += 2;
            }
            // Bytes 0 to 7 and 16 to 23, then 8 to 15 and 24 to 31.
            let a = _mm256_packs_epi32(_mm256_srai_epi32::<8>(s0), _mm256_srai_epi32::<8>(s1));
            let b = _mm256_packs_epi32(_mm256_srai_epi32::<8>(s2), _mm256_srai_epi32::<8>(s3));
            _mm256_storeu_si256(out.add(x) as *mut _, _mm256_permute2x128_si256::<0x20>(a, b));
            _mm256_storeu_si256(out.add(x + 16) as *mut _, _mm256_permute2x128_si256::<0x31>(a, b));
            x += 32;
        }
        x
    }

    #[target_feature(enable = "avx2")]
    pub unsafe fn across(mid: *const i16, first: &[u32], weights: &[i16], n: usize, out: *mut u8) -> usize {
        // Two pixels side by side to pairs of the same colour.
        let order = _mm_setr_epi8(0, 1, 8, 9, 2, 3, 10, 11, 4, 5, 12, 13, 6, 7, 14, 15);
        let (half, count) = (_mm_set1_epi32(1 << 19), first.len());
        let (mut first, mut w) = (first.as_ptr(), weights.as_ptr() as *const i32);
        /// One new pixel: 4 numbers. Each step takes two old pixels.
        macro_rules! pixel {
            () => {{
                let mut p = mid.add(*first as usize * 4) as *const __m128i;
                let end = w.add(n / 2);
                let mut s = half;
                loop {
                    let v = _mm_shuffle_epi8(_mm_loadu_si128(p), order);
                    s = _mm_add_epi32(s, _mm_madd_epi16(v, _mm_set1_epi32(w.read_unaligned())));
                    (p, w) = (p.add(1), w.add(1));
                    if w == end {
                        break;
                    }
                }
                first = first.add(1);
                _mm_srai_epi32::<20>(s)
            }};
        }
        let mut x = 0;
        while x + 4 <= count {
            let (a, b, c, d) = (pixel!(), pixel!(), pixel!(), pixel!());
            _mm_storeu_si128(out.add(x * 4) as *mut _, _mm_packus_epi16(_mm_packs_epi32(a, b), _mm_packs_epi32(c, d)));
            x += 4;
        }
        x
    }

    #[target_feature(enable = "avx2")]
    pub unsafe fn eight_bits(p: *mut u8, pixels: usize) -> usize {
        let mut x = 0;
        while x + 8 <= pixels {
            let at = p.add(x * 4) as *mut __m256i;
            let v = _mm256_loadu_si256(at);
            let a = _mm256_and_si256(_mm256_srli_epi32::<2>(v), _mm256_set1_epi32(0xff));
            let b = _mm256_and_si256(_mm256_srli_epi32::<4>(v), _mm256_set1_epi32(0xff00));
            let c = _mm256_and_si256(_mm256_srli_epi32::<6>(v), _mm256_set1_epi32(0xff0000));
            _mm256_storeu_si256(at, _mm256_or_si256(_mm256_or_si256(a, b), c));
            x += 8;
        }
        x
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The picture of the test in the Windows file: soft areas, fine lines, noise and hard colour edges.
    fn desk(w: usize, h: usize) -> Vec<u8> {
        let mut r = 1u32;
        (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                r = r.wrapping_mul(1664525).wrapping_add(1013904223);
                match (x * 4 / w, y * 2 / h) {
                    (0, 0) => [(x / 2) as u8, (y / 3) as u8, ((x + y) / 7) as u8, 255],
                    (1, 0) => [if x % 5 == 0 { 255 } else { 20 }, 200, if y % 7 == 0 { 0 } else { 180 }, 255],
                    (2, 0) => [(r >> 24) as u8, (r >> 16) as u8, (r >> 8) as u8, 255],
                    (_, 0) => [[0, 0, 255, 255], [255, 0, 0, 255], [0, 255, 0, 255], [255; 4], [0, 0, 0, 255]][(x / 31 + y / 17) % 5],
                    _ => [((x * y) >> 9) as u8, (x / 9 * 5) as u8, (y / 11 * 9) as u8, 0],
                }
            })
            .collect()
    }

    struct Out(Vec<u8>, usize, usize);

    impl Out {
        fn new(w: usize, h: usize) -> Out {
            Out(vec![77; w * h * 3 / 2], w, h)
        }
        fn picture(&mut self) -> Picture {
            let (w, h) = (self.1, self.2);
            Picture { y: self.0.as_mut_ptr(), uv: unsafe { self.0.as_mut_ptr().add(w * h) }, strides: (w, w), w, h, at: Place::Ram }
        }
        fn y(&self, x: usize, y: usize) -> f64 {
            self.0[y * self.1 + x] as f64
        }
        fn uv(&self, x: usize, y: usize, k: usize) -> f64 {
            self.0[(self.2 + y) * self.1 + x * 2 + k] as f64
        }
    }

    fn make(data: &[u8], (w, h): (usize, usize), order: Order, turn: u32, (ow, oh): (usize, usize), fast: bool) -> Out {
        let mut out = Out::new(ow, oh);
        Converter { fast, ..Converter::new() }.convert(&Image { data, stride: w * 4, w, h, order, turn }, &out.picture());
        out
    }

    /// The mean of the area that a pixel covers, exactly. Blue, green, red.
    fn mean(data: &[u8], (w, h): (usize, usize), (x0, x1): (f64, f64), (y0, y1): (f64, f64)) -> [f64; 3] {
        let (mut s, mut area) = ([0.0; 3], 0.0);
        for y in y0 as usize..(y1.ceil() as usize).min(h) {
            for x in x0 as usize..(x1.ceil() as usize).min(w) {
                let k = (((x + 1) as f64).min(x1) - (x as f64).max(x0)) * (((y + 1) as f64).min(y1) - (y as f64).max(y0));
                area += k;
                (0..3).for_each(|c| s[c] += data[(y * w + x) * 4 + c] as f64 * k);
            }
        }
        s.map(|v| v / area)
    }

    /// The same check as `shader_picture_is_right`: the difference to an exact calculation.
    #[test]
    fn picture_is_right() {
        let from = (960, 540);
        let d = desk(from.0, from.1);
        for to in [(960, 540), (720, 404), (640, 360), (480, 270), (426, 240), (320, 180)] {
            for fast in [true, false] {
                let got = make(&d, from, Order::Bgrx, 0, to, fast && super::fast());
                let (sx, sy) = (from.0 as f64 / to.0 as f64, from.1 as f64 / to.1 as f64);
                let luma = |c: [f64; 3]| c[2] * 0.2126 + c[1] * 0.7152 + c[0] * 0.0722;
                let mut top = [0.0f64; 2];
                for y in 0..to.1 {
                    for x in 0..to.0 {
                        let c = mean(&d, from, (x as f64 * sx, (x + 1) as f64 * sx), (y as f64 * sy, (y + 1) as f64 * sy));
                        top[0] = top[0].max((got.y(x, y) - (luma(c) * 219.0 / 255.0 + 16.0)).abs());
                        if x % 2 + y % 2 == 0 {
                            let c = mean(&d, from, (x as f64 * sx, (x + 2) as f64 * sx), (y as f64 * sy, (y + 2) as f64 * sy));
                            let l = luma(c);
                            for (k, want) in [(c[0] - l) / 1.8556, (c[2] - l) / 1.5748].into_iter().enumerate() {
                                top[1] = top[1].max((got.uv(x / 2, y / 2, k) - (want * 224.0 / 255.0 + 128.0)).abs());
                            }
                        }
                    }
                }
                println!("{from:?} to {to:?}: at most {:.2} (brightness) and {:.2} (colour) from the exact picture", top[0], top[1]);
                // Half a step is the rounding. The Windows test allows 1.6.
                let most = if to == from { 0.52 } else { 1.05 };
                assert!(top[0] < most && top[1] < most, "{top:?}");
            }
        }
    }

    /// The vector code gives the same bytes, for each width and also when the memory has no nice place.
    #[test]
    fn both_ways_are_equal() {
        if !super::fast() {
            return;
        }
        let d = desk(400, 90);
        for w in (2..=130).chain([254, 256, 322, 398]) {
            for order in [Order::Bgrx, Order::Rgbx, Order::Blue10, Order::Red10] {
                for to in [(w & !1, 40), ((w * 3 / 4).max(2) & !1, 30), ((w * 2) & !1, 80)] {
                    let at = (w % 5) * 4;
                    let of = |fast| {
                        let mut out = Out::new(to.0, to.1);
                        Converter { fast, ..Converter::new() }.convert(&Image { data: &d[at..], stride: 1600, w, h: 40, order, turn: 0 }, &out.picture());
                        out.0
                    };
                    assert!(of(true) == of(false), "{w} pixels, {order:?}, to {to:?}");
                }
            }
        }
    }

    /// Known colours: white, black, grey, and the three pure ones, in each order of the bytes.
    #[test]
    fn known_colours() {
        // Blue, green, red, and the values of BT.709 for them.
        for (c, want) in [([255; 3], [235, 128, 128]), ([0; 3], [16, 128, 128]), ([128; 3], [126, 128, 128]), ([255, 0, 0], [32, 240, 118]), ([0, 255, 0], [173, 42, 26]), ([0, 0, 255], [63, 102, 240])] {
            for order in [Order::Bgrx, Order::Rgbx, Order::Blue10, Order::Red10] {
                let v = if matches!(order, Order::Bgrx | Order::Blue10) { c } else { [c[2], c[1], c[0]] };
                let px = match order {
                    Order::Bgrx | Order::Rgbx => [v[0], v[1], v[2], 9],
                    // 255 is 1023 with 10 bits.
                    _ => v.iter().rev().fold(3u32, |n, x| n << 10 | (*x as u32) << 2 | (*x as u32) >> 6).to_le_bytes(),
                };
                let got = make(&px.repeat(64 * 8), (64, 8), order, 0, (64, 8), super::fast());
                assert_eq!([got.0[0], got.0[64 * 8], got.0[64 * 8 + 1]], want, "{c:?} {order:?}");
            }
        }
    }

    /// The compositor turns a picture, and we turn it back.
    #[test]
    fn turned_screens() {
        // A picture with 4 x 2 pixels, each with its own green.
        let (w, h) = (4usize, 2usize);
        let px = |x: usize, y: usize| [0u8, (y * w + x + 1) as u8 * 20, 0, 0];
        for turn in 0..8 {
            // Turn it as the compositor does it: first the mirror, then each quarter against the clock.
            let mut now: Vec<Vec<[u8; 4]>> = (0..h).map(|y| (0..w).map(|x| px(x, y)).collect()).collect();
            if turn & 4 != 0 {
                now.iter_mut().for_each(|l| l.reverse());
            }
            for _ in 0..turn & 3 {
                let (nw, nh) = (now[0].len(), now.len());
                now = (0..nw).map(|y| (0..nh).map(|x| now[x][nw - 1 - y]).collect()).collect();
            }
            let (tw, th) = (now[0].len(), now.len());
            let data: Vec<u8> = now.concat().concat();
            let mut out = vec![0; w * h * 4];
            turned(&Image { data: &data, stride: tw * 4, w: tw, h: th, order: Order::Bgrx, turn }, (w, h), false, &mut out, true);
            assert_eq!(out, (0..w * h).flat_map(|i| px(i % w, i / w)).collect::<Vec<u8>>(), "turn {turn}");
        }
    }

    #[test]
    fn other_shapes() {
        // A square in a wide picture: black bars left and right, white between.
        let got = make(&[255; 200 * 200 * 4], (200, 200), Order::Bgrx, 0, (320, 180), super::fast());
        let line: Vec<u8> = got.0[90 * 320..][..320].to_vec();
        assert!(line[..70].iter().chain(&line[250..]).all(|v| *v == 16) && line[70..250].iter().all(|v| *v == 235));
        let line = &got.0[(180 + 45) * 320..][..320];
        assert!(line.iter().all(|v| *v == 128));
        // An odd size is cut, not scaled: the first pixels stay as they are.
        let d = desk(333, 101);
        let (odd, even) = (make(&d, (333, 101), Order::Bgrx, 0, (332, 100), super::fast()), desk(333, 101));
        let y = |x: usize, y: usize| (luma_of(&even[(y * 333 + x) * 4..]) + 0.5) as u8;
        assert!((0..100).all(|r| (0..332).all(|c| odd.0[r * 332 + c].abs_diff(y(c, r)) <= 1)));
        // The bars go away when the shape changes back.
        let mut c = Converter::new();
        let mut out = Out::new(320, 180);
        c.convert(&Image { data: &[255; 200 * 200 * 4], stride: 800, w: 200, h: 200, order: Order::Bgrx, turn: 0 }, &out.picture());
        c.convert(&Image { data: &[255; 320 * 180 * 4], stride: 1280, w: 320, h: 180, order: Order::Bgrx, turn: 0 }, &out.picture());
        assert!(out.0[..320 * 180].iter().all(|v| *v == 235));
    }

    fn luma_of(p: &[u8]) -> f64 {
        (p[2] as f64 * 0.2126 + p[1] as f64 * 0.7152 + p[0] as f64 * 0.0722) * 219.0 / 255.0 + 16.0
    }

    /// Measurement: the time for one picture.
    #[test]
    #[ignore]
    fn time_for_one_picture() {
        for (from, to, order, turn) in [
            ((1920, 1080), (1920, 1080), Order::Bgrx, 0),
            ((2560, 1440), (2560, 1440), Order::Bgrx, 0),
            ((3840, 2160), (3840, 2160), Order::Bgrx, 0),
            ((2560, 1440), (1920, 1080), Order::Bgrx, 0),
            ((3840, 2160), (1920, 1080), Order::Bgrx, 0),
            ((2560, 1440), (2560, 1440), Order::Blue10, 0),
            ((1440, 2560), (2560, 1440), Order::Bgrx, 1),
        ] {
            let d = desk(from.0, from.1);
            for fast in [true, false] {
                let mut c = Converter { fast, ..Converter::new() };
                let mut out = Out::new(to.0, to.1);
                let mut one = || {
                    let t = std::time::Instant::now();
                    c.convert(&Image { data: &d, stride: from.0 * 4, w: from.0, h: from.1, order, turn }, &out.picture());
                    t.elapsed().as_secs_f64() * 1000.0
                };
                one();
                let mut all: Vec<f64> = (0..15).map(|_| one()).collect();
                all.sort_by(f64::total_cmp);
                println!("{from:?} to {to:?} {order:?} turn {turn}, {}: {:.2} ms", if fast { "AVX2" } else { "plain" }, all[7]);
            }
        }
    }
}
