//! The pictures of a clip. cut.rs knows where the frames are in the file, and libavcodec decodes them. So there is no
//! libavformat and no second index of the file: what the window shows is what a cut takes.

use crate::av::{self, ff};
use crate::colour::{self, Colours};
use crate::cut::Reader;
use crate::gfx::Img;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::path::Path;

/// Decodes a clip: single pictures, or one after the other.
pub struct Eyes {
    pub clip: Reader,
    coder: av::Coder,
    pub frame: av::Frame,
    /// The next frame of the file for the decoder. None: it must start at a keyframe.
    next: Option<usize>,
    /// The decoder has all frames of the file, and only gives the last pictures.
    last: bool,
}

impl Eyes {
    /// `many`: for a player. Then the decoder works on several pictures at the same time.
    pub fn open(path: &Path, many: bool) -> Result<Eyes> {
        use ff::AVCodecID::*;
        let clip = Reader::open(path)?;
        let (name, header) = clip.format();
        let mut coder = av::Coder::decoder(match &name[..] {
            b"avc1" | b"avc3" => AV_CODEC_ID_H264,
            b"hvc1" | b"hev1" => AV_CODEC_ID_HEVC,
            b"av01" => AV_CODEC_ID_AV1,
            b"vp09" => AV_CODEC_ID_VP9,
            _ => return Err(Error::new(ErrorKind::Unsupported, format!("no decoder for {}", String::from_utf8_lossy(&name)))),
        })?;
        if !header.is_empty() {
            coder.set_header(&header)?;
        }
        // Parts of one picture at the same time, or whole pictures. These come out later, but NVENC and x264 often make only
        // one part, and then nothing else is faster. The game can need the other processors.
        coder.thread_type = if many { ff::FF_THREAD_FRAME } else { ff::FF_THREAD_SLICE } as i32;
        coder.thread_count = if many { std::thread::available_parallelism().map_or(2, |n| n.get() as i32).clamp(1, 6) } else { 0 };
        coder.open(&[])?;
        Ok(Eyes { clip, coder, frame: av::Frame::new()?, next: None, last: false })
    }

    /// Decode frame `i` of the file into `frame`. `go_on` is asked before each frame.
    pub fn decode(&mut self, i: usize, go_on: &dyn Fn() -> bool) -> Result<bool> {
        let key = self.clip.key(i);
        let mut n = match self.next.take() {
            // The decoder is on the way there already.
            Some(n) if n > key && n <= i => n,
            _ => {
                self.coder.flush();
                self.last = false;
                key
            }
        };
        loop {
            if !go_on() {
                return Ok(false);
            }
            // With B-frames the picture comes only after some more frames of the file.
            let data = if n < i + 32 { self.clip.read(n)? } else { None };
            let p = data.as_deref().map(av::Packet::of).transpose()?;
            if let Some(mut p) = p {
                p.pts = n as i64;
                // A damaged frame is no reason to stop: the picture after it can be good.
                let _ = self.coder.send_packet(Some(&p));
                n += 1;
            } else {
                self.coder.send_packet(None)?;
                self.last = true;
                while self.coder.receive_frame(&mut self.frame)? {
                    if self.frame.pts == i as i64 {
                        return Ok(true);
                    }
                }
                return Err(Error::new(ErrorKind::InvalidData, "no picture at this place"));
            }
            while self.coder.receive_frame(&mut self.frame)? {
                if self.frame.pts == i as i64 {
                    self.next = Some(n);
                    return Ok(true);
                }
            }
        }
    }

    /// Decode the next picture, and give its number. None: there are no more. `all`: also those that no player shows.
    pub fn more(&mut self, all: bool) -> Result<Option<usize>> {
        loop {
            while self.coder.receive_frame(&mut self.frame)? {
                let i = self.frame.pts as usize;
                if all || self.clip.shown(i) {
                    return Ok(Some(i));
                }
            }
            let Some(n) = self.next.filter(|_| !self.last) else { return Ok(None) };
            match self.clip.read(n)? {
                Some(d) => {
                    let mut p = av::Packet::of(&d)?;
                    p.pts = n as i64;
                    let _ = self.coder.send_packet(Some(&p));
                    self.next = Some(n + 1);
                }
                None => {
                    self.coder.send_packet(None)?;
                    (self.last, self.next) = (true, None);
                }
            }
        }
    }

    /// The next `decode` starts at a keyframe.
    pub fn forget(&mut self) {
        self.next = None;
    }

    /// The picture now, not wider than `width`.
    pub fn image(&self, width: u32) -> Result<Img> {
        bgra(&self.frame, width).ok_or_else(|| Error::new(ErrorKind::Unsupported, "this form of the colours"))
    }
}

/// The picture as BGRA. When it gets smaller, each point is the mean of all points that it covers.
fn bgra(f: &ff::AVFrame, width: u32) -> Option<Img> {
    use ff::AVPixelFormat::*;
    let (w, h) = (f.width.max(0) as usize, f.height.max(0) as usize);
    let kind = colour::kind(f)?;
    if w < 2 || h < 2 {
        return None;
    }
    let (ow, oh) = if width as usize >= w { (w, h) } else { (width as usize, (h * width as usize / w).max(1)) };
    let k = Colours::of(f);
    // One line of a plane as numbers of 8 bits. `skip`: the bytes from one point to the next.
    let line = |p: usize, y: usize, n: usize, first: usize, skip: usize, out: &mut Vec<u8>| {
        // Safe: the decoder made the plane for this size.
        let l = unsafe { std::slice::from_raw_parts(f.data[p].offset(y as isize * f.linesize[p] as isize), f.linesize[p].unsigned_abs() as usize) };
        out.clear();
        if kind == AV_PIX_FMT_YUV420P10LE {
            out.extend(l.chunks_exact(2).take(n).map(|b| (u16::from_le_bytes([b[0], b[1]]) >> 2) as u8));
        } else if skip == 1 {
            out.extend(&l[first..first + n]);
        } else {
            out.extend(l[first..].iter().step_by(skip).take(n));
        }
    };
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let two = kind == AV_PIX_FMT_NV12;
    let mut px = vec![255u8; ow * oh * 4];
    let (mut a, mut sums) = (vec![], [vec![0u32; ow], vec![0u32; ow], vec![0u32; ow]]);
    // The points of a plane with `n` points that belong to point `i` of `o`.
    let range = |i: usize, o: usize, n: usize| (i * n / o, ((i + 1) * n / o).max(i * n / o + 1).min(n));
    let cells: [Vec<(usize, usize)>; 2] = [w, cw].map(|n| (0..ow).map(|x| range(x, ow, n)).collect());
    for (oy, out) in px.chunks_exact_mut(ow * 4).enumerate() {
        for (c, sum) in sums.iter_mut().enumerate() {
            let (n, m) = if c == 0 { (w, h) } else { (cw, ch) };
            let (y0, y1) = range(oy, oh, m);
            let cells = &cells[(c > 0) as usize];
            sum.fill(0);
            for y in y0..y1 {
                match (c, two) {
                    (0, _) => line(0, y, n, 0, 1, &mut a),
                    (_, true) => line(1, y, n, c - 1, 2, &mut a),
                    _ => line(c, y, n, 0, 1, &mut a),
                }
                if ow == w && c == 0 {
                    sum.iter_mut().zip(&a).for_each(|(s, v)| *s = *v as u32);
                } else {
                    sum.iter_mut().zip(cells).for_each(|(s, (x0, x1))| *s += a[*x0..*x1].iter().map(|v| *v as u32).sum::<u32>());
                }
            }
            if ow != w || c > 0 {
                sum.iter_mut().zip(cells).for_each(|(s, (x0, x1))| {
                    let n = ((x1 - x0) * (y1 - y0)) as u32;
                    if n > 1 {
                        *s = (*s + n / 2) / n;
                    }
                });
            }
        }
        for (((p, y), u), v) in out.chunks_exact_mut(4).zip(&sums[0]).zip(&sums[1]).zip(&sums[2]) {
            let (y, u, v) = ((*y as i32 - k.black) * k.y + 32768, *u as i32 - 128, *v as i32 - 128);
            p[0] = ((y + k.bu * u) >> 16).clamp(0, 255) as u8;
            p[1] = ((y - k.gu * u - k.gv * v) >> 16).clamp(0, 255) as u8;
            p[2] = ((y + k.rv * v) >> 16).clamp(0, 255) as u8;
        }
    }
    Some(Img { w: ow as u32, h: oh as u32, px })
}

/// A picture of the clip for the library, `width` pixels wide, and its length in seconds.
pub unsafe fn thumb(path: &Path, width: u32) -> (Option<Img>, Option<f64>) {
    let len = Reader::open(path).ok().map(|r| r.len());
    let mut v = None;
    let r = each_frame(path, 1, width, &mut |_, i| {
        v = Some(i);
        true
    });
    if let Err(e) = r {
        crate::log::note(format!("No picture for a clip: {e}"));
    }
    (v, len)
}

/// Decode `n` pictures at equal distances, `width` pixels wide. For the timeline. Each one is a keyframe, so this is fast.
/// `sink` gets each picture at once. When it returns false, the work stops.
pub unsafe fn each_frame(path: &Path, n: usize, width: u32, sink: &mut dyn FnMut(usize, Img) -> bool) -> Result<()> {
    let mut e = Eyes::open(path, false)?;
    let len = e.clip.len();
    for i in 0..n {
        let at = e.clip.at(len * (i as f64 + 0.5) / n as f64);
        let key = e.clip.key(at);
        e.forget();
        if e.decode(key, &|| true)? && !sink(i, e.image(width)?) {
            break;
        }
    }
    Ok(())
}

/// So many points around the video have the colour of its edge.
pub const EDGE: usize = 2;

/// Pictures in memory that the compositor can read too. Each one has a border on all sides, and the video lies in the middle:
/// see film.rs for the reason. The border is clear, up to the `EDGE` around the video.
pub struct Reel {
    fd: OwnedFd,
    map: *mut u8,
    /// The size of the video, and of the border.
    pub w: usize,
    pub h: usize,
    pub pad: usize,
    /// How many pictures.
    pub count: usize,
}

// Safe: the map belongs to it alone, and `Player` gives each picture to one thread at a time.
unsafe impl Send for Reel {}
unsafe impl Sync for Reel {}

impl Reel {
    /// The border on each side: 2.5 % of the video. In a window with 700 points these are 17, enough for corners with a radius
    /// of 50.
    pub fn border(w: usize, h: usize) -> usize {
        (w.max(h) / 40 + 2).next_multiple_of(2)
    }

    pub fn new(w: usize, h: usize, count: usize) -> Result<Reel> {
        let pad = Self::border(w, h);
        // Safe: plain system calls. The memory is only there when somebody writes to it.
        unsafe {
            let fd = libc::memfd_create(c"openclip-film".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return Err(Error::last_os_error());
            }
            let mut r = Reel { fd: OwnedFd::from_raw_fd(fd), map: std::ptr::null_mut(), w, h, pad, count };
            if libc::ftruncate(fd, r.bytes() as i64) != 0 {
                return Err(Error::last_os_error());
            }
            let p = libc::mmap(std::ptr::null_mut(), r.bytes(), libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
            if p == libc::MAP_FAILED {
                return Err(Error::last_os_error());
            }
            r.map = p as *mut u8;
            Ok(r)
        }
    }

    /// The size of a picture with its border.
    pub fn size(&self) -> (usize, usize) {
        (self.w + 2 * self.pad, self.h + 2 * self.pad)
    }
    /// Bytes for one picture.
    pub fn one(&self) -> usize {
        self.size().0 * self.size().1 * 4
    }
    pub fn bytes(&self) -> usize {
        self.one() * self.count
    }
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// The bytes of picture `n` from the left top point of the video on.
    /// Safe when no other thread has this picture.
    #[allow(clippy::mut_from_ref)]
    unsafe fn picture(&self, n: usize) -> &mut [u8] {
        let from = (self.pad * self.size().0 + self.pad) * 4;
        std::slice::from_raw_parts_mut(self.map.add(n * self.one() + from), self.one() - from)
    }

    /// Bring a decoded picture to place `n`. False: it has another size or form.
    /// Safe when no other thread has this picture.
    pub unsafe fn put(&self, n: usize, f: &ff::AVFrame) -> bool {
        let ok = (f.width as usize, f.height as usize) == (self.w, self.h) && colour::draw(f, self.picture(n), self.size().0 * 4, EDGE);
        if ok {
            self.edges(n);
        }
        ok
    }

    /// `draw` makes the points at the right and below. The ones at the left and above must be there too: a picture that the
    /// compositor makes larger mixes them into its first lines, and without them the clip has a dark edge there.
    unsafe fn edges(&self, n: usize) {
        let skip = self.size().0 * 4;
        let all = std::slice::from_raw_parts_mut(self.map.add(n * self.one()), self.one());
        let (l, len) = ((self.pad - EDGE) * 4, (self.w + 2 * EDGE) * 4);
        for y in self.pad..self.pad + self.h + EDGE {
            let line = &mut all[y * skip + l..][..len];
            let first: [u8; 4] = line[EDGE * 4..][..4].try_into().unwrap();
            line[..EDGE * 4].chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&first));
        }
        let top = self.pad * skip + l;
        (1..=EDGE).for_each(|i| all.copy_within(top..top + len, top - i * skip));
    }

    /// A copy of picture `n`. `part`: only each so many-th point in both directions.
    /// Safe when no other thread changes this picture.
    pub unsafe fn copy(&self, n: usize, part: usize) -> Img {
        let (w, h) = ((self.w / part).max(1), (self.h / part).max(1));
        let (all, skip) = (self.picture(n), self.size().0 * 4);
        let mut px = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let l = &all[y * part * skip..];
            if part == 1 {
                px.extend_from_slice(&l[..w * 4]);
            } else {
                (0..w).for_each(|x| px.extend_from_slice(&l[x * part * 4..x * part * 4 + 4]));
            }
        }
        Img { w: w as u32, h: h as u32, px }
    }
}

impl Drop for Reel {
    fn drop(&mut self) {
        if !self.map.is_null() {
            unsafe { libc::munmap(self.map as *mut _, self.bytes()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colour::draw;

    /// The numbers of BT.709: grey, white and red, large and small.
    #[test]
    fn colours() {
        for (y, u, v, want) in [(16, 128, 128, [0, 0, 0]), (235, 128, 128, [255, 255, 255]), (126, 128, 128, [128, 128, 128]), (63, 102, 240, [0, 0, 255])] {
            let mut f = av::Frame::new().unwrap();
            (f.width, f.height, f.format) = (64, 36, ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32);
            f.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            f.allocate().unwrap();
            for (p, c, h) in [(0, y, 36), (1, u, 18), (2, v, 18)] {
                unsafe { std::ptr::write_bytes(f.data[p], c, h * f.linesize[p] as usize) };
            }
            // For the screen: the same colours, with two more points at the right and below.
            let mut big = vec![0; 80 * 4 * 40];
            assert!(draw(&f, &mut big, 80 * 4, 2));
            for (x, y) in [(0, 0), (63, 35), (65, 37), (31, 20)] {
                let p = &big[y * 320 + x * 4..][..4];
                assert!(p[..3].iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 1) && p[3] == 255, "{p:?} at {x}, {y}");
            }
            assert_eq!(big[66 * 4..70 * 4], [0; 16]);
            for w in [64, 1000, 20] {
                let i = bgra(&f, w).unwrap();
                assert_eq!((i.w, i.h), if w == 20 { (20, 11) } else { (64, 36) });
                assert!(i.px.chunks_exact(4).all(|p| p[..3].iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 1) && p[3] == 255), "{y} {u} {v}: {:?}", &i.px[..4]);
            }
        }
    }

    /// All four edges go on for some points, and the rest of the border stays clear.
    #[test]
    fn border() {
        let mut f = av::Frame::new().unwrap();
        (f.width, f.height, f.format) = (64, 40, ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32);
        f.allocate().unwrap();
        for y in 0..40 {
            for x in 0..64 {
                unsafe { *f.data[0].add(y * f.linesize[0] as usize + x) = (30 + x + 3 * y) as u8 };
            }
        }
        (1..3).for_each(|p| unsafe { std::ptr::write_bytes(f.data[p], 128, 20 * f.linesize[p] as usize) });
        let r = Reel::new(64, 40, 2).unwrap();
        assert!(unsafe { r.put(1, &f) });
        let (w, h) = r.size();
        let all = unsafe { std::slice::from_raw_parts(r.map, r.bytes()) };
        assert!(all[..r.one()].iter().all(|b| *b == 0));
        let at = |x: usize, y: usize| <[u8; 4]>::try_from(&all[r.one() + (y * w + x) * 4..][..4]).unwrap();
        for y in 0..h {
            for x in 0..w {
                let near = |v: usize, n: usize| v + EDGE >= r.pad && v < r.pad + n + EDGE;
                let want = if near(x, 64) && near(y, 40) { at(x.clamp(r.pad, r.pad + 63), y.clamp(r.pad, r.pad + 39)) } else { [0; 4] };
                assert!(at(x, y) == want && (want == [0; 4] || want[3] == 255), "{x}, {y}");
            }
        }
    }

    /// Both ways to the colours must give the same picture, else it would flash when the user stops the clip.
    #[test]
    fn both_ways_are_the_same() {
        use ff::AVPixelFormat::*;
        for (kind, w, h) in [(AV_PIX_FMT_YUV420P, 70, 38), (AV_PIX_FMT_NV12, 70, 38), (AV_PIX_FMT_YUV420P10LE, 66, 34), (AV_PIX_FMT_YUVJ420P, 101, 51)] {
            let mut f = av::Frame::new().unwrap();
            (f.width, f.height, f.format) = (w, h, kind as i32);
            f.allocate().unwrap();
            let mut s = 1u32;
            for p in (0..3).filter(|p| !f.data[*p].is_null()) {
                let n = f.linesize[p] as usize * if p == 0 { h as usize } else { (h as usize).div_ceil(2) };
                for i in 0..n {
                    s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                    let v = (s >> 16) as u8;
                    unsafe { *f.data[p].add(i) = if kind == AV_PIX_FMT_YUV420P10LE && i % 2 == 1 { v & 3 } else { v } };
                }
            }
            let slow = bgra(&f, 10_000).unwrap();
            let skip = (w as usize + 2) * 4;
            let mut fast = vec![0; skip * (h as usize + 2)];
            assert!(draw(&f, &mut fast, skip, 2));
            for (y, l) in slow.px.chunks_exact(w as usize * 4).enumerate() {
                assert_eq!(l, &fast[y * skip..][..w as usize * 4], "{kind:?}, line {y}");
            }
        }
    }

    /// For one picture with 1080 lines: `cargo test ... colour_time -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn colour_time() {
        let mut f = av::Frame::new().unwrap();
        (f.width, f.height, f.format) = (1920, 1080, ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32);
        f.allocate().unwrap();
        let mut to = vec![0; 1922 * 4 * 1082];
        let t = std::time::Instant::now();
        (0..100).for_each(|_| assert!(draw(&f, &mut to, 1922 * 4, 2)));
        println!("{:.2} ms", t.elapsed().as_secs_f32() * 10.0);
    }
}
