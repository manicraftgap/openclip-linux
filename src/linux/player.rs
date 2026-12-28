//! What the window needs from a clip: pictures of it, and the way to its file. The recorder does not have this module: it
//! has only `files` (media.rs), and this one takes that over.
//!
//! cut.rs knows where the frames are in the file, and libavcodec decodes them. So there is no libavformat and no second
//! index of the file: what the window shows is what a cut takes.
//!
//! Not here yet: `Player` shows the picture at each place, but it does not play, and there is no sound. `trim`, `levels` and
//! the copy for Discord come with the editor. See "Phase 2" in `docs/linux.md`.

#[path = "media.rs"]
mod files;
pub use files::*;

use crate::av::{self, ff};
use crate::cut::{Reader, Sound};
use crate::gfx::Img;
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

/// Decodes single pictures of a clip.
struct Eyes {
    clip: Reader,
    coder: av::Coder,
    frame: av::Frame,
    /// The next frame of the file for the decoder. None: it must start at a keyframe.
    next: Option<usize>,
}

impl Eyes {
    fn open(path: &Path) -> Result<Eyes> {
        use ff::AVCodecID::*;
        let clip = Reader::open(path)?;
        let (name, header) = clip.format();
        let mut coder = av::Coder::decoder(match &name {
            b"avc1" | b"avc3" => AV_CODEC_ID_H264,
            b"hvc1" | b"hev1" => AV_CODEC_ID_HEVC,
            b"av01" => AV_CODEC_ID_AV1,
            b"vp09" => AV_CODEC_ID_VP9,
            _ => return Err(Error::new(ErrorKind::Unsupported, format!("no decoder for {}", String::from_utf8_lossy(&name)))),
        })?;
        if !header.is_empty() {
            coder.set_header(&header)?;
        }
        // Parts of one picture at the same time. Whole pictures at the same time would come out later.
        coder.thread_type = ff::FF_THREAD_SLICE as i32;
        coder.thread_count = 0;
        coder.open(&[])?;
        Ok(Eyes { clip, coder, frame: av::Frame::new()?, next: None })
    }

    /// Decode frame `i` of the file into `frame`. `go_on` is asked before each frame.
    fn decode(&mut self, i: usize, go_on: &dyn Fn() -> bool) -> Result<bool> {
        let key = self.clip.key(i);
        let mut n = match self.next.take() {
            // The decoder is on the way there already.
            Some(n) if n > key && n <= i => n,
            _ => {
                self.coder.flush();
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

    /// The picture now, not wider than `width`.
    fn image(&self, width: u32) -> Result<Img> {
        bgra(&self.frame, width).ok_or_else(|| Error::new(ErrorKind::Unsupported, "this form of the colours"))
    }
}

/// The picture as BGRA. When it gets smaller, each point is the mean of all points that it covers.
fn bgra(f: &ff::AVFrame, width: u32) -> Option<Img> {
    use ff::AVPixelFormat::*;
    let (w, h) = (f.width.max(0) as usize, f.height.max(0) as usize);
    let kind = [AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUVJ420P, AV_PIX_FMT_NV12, AV_PIX_FMT_YUV420P10LE].into_iter().find(|k| *k as i32 == f.format)?;
    if w < 2 || h < 2 {
        return None;
    }
    let (ow, oh) = if width as usize >= w { (w, h) } else { (width as usize, (h * width as usize / w).max(1)) };
    let full = f.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG || kind == AV_PIX_FMT_YUVJ420P;
    // Clips of OpenClip say BT.709. Small videos of others that say nothing have the older numbers.
    use ff::AVColorSpace::*;
    let old = matches!(f.colorspace, AVCOL_SPC_BT470BG | AVCOL_SPC_SMPTE170M) || f.colorspace == AVCOL_SPC_UNSPECIFIED && h < 720;
    let (kr, kb) = if old { (0.299, 0.114) } else { (0.2126, 0.0722) };
    let (ys, cs) = if full { (1.0, 1.0) } else { (255.0 / 219.0, 255.0 / 224.0) };
    // In 1/65536.
    let fix = |v: f64| (v * 65536.0).round() as i32;
    let (cy, crr, cbb) = (fix(ys), fix(2.0 * (1.0 - kr) * cs), fix(2.0 * (1.0 - kb) * cs));
    let kg = 1.0 - kr - kb;
    let (cgr, cgb) = (fix(2.0 * (1.0 - kr) * kr / kg * cs), fix(2.0 * (1.0 - kb) * kb / kg * cs));
    let black = if full { 0 } else { 16 };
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
            let (y, u, v) = ((*y as i32 - black) * cy + 32768, *u as i32 - 128, *v as i32 - 128);
            p[0] = ((y + cbb * u) >> 16).clamp(0, 255) as u8;
            p[1] = ((y - cgb * u - cgr * v) >> 16).clamp(0, 255) as u8;
            p[2] = ((y + crr * v) >> 16).clamp(0, 255) as u8;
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
    let mut e = Eyes::open(path)?;
    let len = e.clip.len();
    for i in 0..n {
        let at = e.clip.at(len * (i as f64 + 0.5) / n as f64);
        let key = e.clip.key(at);
        e.next = None;
        if e.decode(key, &|| true)? && !sink(i, e.image(width)?) {
            break;
        }
    }
    Ok(())
}

fn later() -> Error {
    Error::new(ErrorKind::Unsupported, "this comes with the next part of the window")
}

/// The loudness of the clip for the timeline.
pub unsafe fn levels(_: &Path, _: usize, _: &dyn Fn() -> bool) -> Result<Vec<f32>> {
    Err(later())
}

pub unsafe fn trim(_: &Path, _: f64, _: f64, _: &Sound, _: bool) -> Result<PathBuf> {
    Err(later())
}

/// The mouse carries a file to another program.
pub unsafe fn carry(p: &Path) {
    crate::ui::carry(p);
}

/// Open the folder of a file in the file manager, with the file selected.
pub unsafe fn show_in_folder(p: &Path) {
    let p = p.to_path_buf();
    std::thread::spawn(move || {
        const NAME: &str = "org.freedesktop.FileManager1";
        let show = async {
            let bus = zbus::Connection::session().await?;
            bus.call_method(Some(NAME), "/org/freedesktop/FileManager1", Some(NAME), "ShowItems", &(vec![crate::ui::url(&p)], "")).await
        };
        if zbus::block_on(show).is_err() {
            // This file manager does not know the call. Then at least the folder.
            crate::ui::open_with_desktop(p.parent().unwrap_or(&p));
        }
    });
}

/// Bring files back from the trash to their old places. Gives the place of each one now: when another file has the old
/// name, it gets a new one. None: it did not come back.
pub unsafe fn restore(list: &[Binned]) -> Vec<Option<PathBuf>> {
    list.iter()
        .map(|(old, bin)| {
            // The folder of a game can be gone when it was empty.
            let _ = std::fs::create_dir_all(old.parent()?);
            let (stem, end) = (old.file_stem()?.to_string_lossy().into_owned(), old.extension().map_or(String::new(), |e| format!(".{}", e.to_string_lossy())));
            for n in 1..1000 {
                let to = if n == 1 { old.clone() } else { old.with_file_name(format!("{stem} ({n}){end}")) };
                match crate::os::rename_new(bin, &to) {
                    Ok(()) => {
                        // The note about the old place. Without the file it is of no use.
                        let name = format!("{}.trashinfo", bin.file_name()?.to_string_lossy());
                        let _ = std::fs::remove_file(bin.parent()?.parent()?.join("info").join(name));
                        return Some(to);
                    }
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => {
                        crate::log::note(format!("A clip does not come back from the trash: {e}"));
                        return None;
                    }
                }
            }
            None
        })
        .collect()
}

#[derive(Default)]
struct State {
    /// The place that the user wants to see. Only the newest one counts.
    want: Option<f64>,
    /// A picture is on its way.
    works: bool,
    got: Option<Img>,
    len: Option<f64>,
    broken: bool,
    end: bool,
}

type Shared = Arc<(Mutex<State>, Condvar)>;

/// An open clip. A thread decodes, so the window never waits.
pub struct Player {
    pub frame: Option<Img>,
    shared: Shared,
    pos: std::cell::Cell<f64>,
}

impl Player {
    /// `win` gets the message `what` for each news.
    pub fn open(path: &Path, win: crate::ui::Win, what: u32) -> Player {
        let shared = Shared::default();
        shared.0.lock().unwrap().want = Some(0.0);
        let (s, path) = (shared.clone(), path.to_path_buf());
        std::thread::spawn(move || {
            let tell = |f: &dyn Fn(&mut State)| {
                f(&mut s.0.lock().unwrap());
                crate::ui::tell(win, what);
            };
            if let Err(e) = watch(&path, &s, &tell) {
                crate::log::note(format!("A clip cannot be shown: {e}"));
                tell(&|s| (s.broken, s.works) = (true, false));
            }
        });
        Player { frame: None, shared, pos: Default::default() }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.0.lock().unwrap()
    }
    pub fn close(self) {}
    pub unsafe fn ready(&self) -> bool {
        self.state().len.is_some()
    }
    pub unsafe fn broken(&self) -> bool {
        self.state().broken
    }
    pub unsafe fn len(&self) -> f64 {
        self.state().len.unwrap_or(0.0)
    }
    pub unsafe fn pos(&self) -> f64 {
        self.pos.get()
    }
    pub unsafe fn seek(&self, t: f64) {
        self.pos.set(t.max(0.0));
        self.state().want = Some(t.max(0.0));
        self.shared.1.notify_all();
    }
    pub fn seeking(&self) -> bool {
        let s = self.state();
        s.want.is_some() || s.works
    }
    /// A new picture can come without a click.
    pub unsafe fn moving(&self) -> bool {
        self.seeking() || self.state().got.is_some()
    }
    pub unsafe fn playing(&self) -> bool {
        false
    }
    /// Take the new picture. False: there is none.
    pub unsafe fn update(&mut self) -> bool {
        let new = self.state().got.take();
        let is = new.is_some();
        self.frame = new.or(self.frame.take());
        is
    }
    // For the sound and the playback.
    pub unsafe fn play(&self, _: bool) {}
    pub unsafe fn volume(&self, _: u32) {}
    pub fn gain(&self, _: f32) {}
    pub fn levels(&self, _: [f32; 3]) {}
    pub unsafe fn load_parts(&self) {}
}

impl Drop for Player {
    fn drop(&mut self) {
        // The thread ends by itself after the picture that it makes now.
        self.state().end = true;
        self.shared.1.notify_all();
    }
}

fn watch(path: &Path, s: &Shared, tell: &dyn Fn(&dyn Fn(&mut State))) -> Result<()> {
    let mut eyes = Eyes::open(path)?;
    let len = eyes.clip.len();
    loop {
        let t = {
            let mut g = s.1.wait_while(s.0.lock().unwrap(), |s| s.want.is_none() && !s.end).unwrap();
            if g.end {
                return Ok(());
            }
            g.works = true;
            g.want.take().unwrap()
        };
        let i = eyes.clip.at(t);
        // While the user drags, a newer place makes this one useless.
        let stay = || {
            let g = s.0.lock().unwrap();
            !g.end && g.want.is_none()
        };
        let img = if eyes.decode(i, &stay)? { Some(eyes.image(u32::MAX)?) } else { None };
        let img = std::cell::Cell::new(img);
        tell(&|s| {
            s.works = false;
            s.len = Some(len);
            s.got = img.take().or(s.got.take());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Out of the trash, also when another file has the old name now.
    #[test]
    fn back_from_the_trash() {
        unsafe {
            let dir = std::env::temp_dir().join(format!("openclip-restore-{}", std::process::id()));
            let (files, info) = (dir.join("Trash/files"), dir.join("Trash/info"));
            let _ = [&files, &info].map(|d| std::fs::create_dir_all(d).unwrap());
            let old = dir.join("Game/a clip.mp4");
            for round in 0..2 {
                std::fs::write(files.join("a clip.mp4"), [round]).unwrap();
                std::fs::write(info.join("a clip.mp4.trashinfo"), "x").unwrap();
                let back = restore(&[(old.clone(), files.join("a clip.mp4"))]);
                let to = if round == 0 { old.clone() } else { dir.join("Game/a clip (2).mp4") };
                assert_eq!(back, [Some(to.clone())]);
                assert_eq!(std::fs::read(to).unwrap(), [round]);
                assert!(!info.join("a clip.mp4.trashinfo").exists());
            }
            assert_eq!(restore(&[(old, files.join("not there.mp4"))]), [None]);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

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
            for w in [64, 1000, 20] {
                let i = bgra(&f, w).unwrap();
                assert_eq!((i.w, i.h), if w == 20 { (20, 11) } else { (64, 36) });
                assert!(i.px.chunks_exact(4).all(|p| p[..3].iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 1) && p[3] == 255), "{y} {u} {v}: {:?}", &i.px[..4]);
            }
        }
    }
}
