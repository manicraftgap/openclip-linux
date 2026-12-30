//! Small copies for Discord: a new encode with a fixed size as the target. plan.rs has the rules for the size, and share.rs in
//! the folder above does the same on Windows.
//!
//! libavcodec decodes on the processor, smaller.rs changes the size, and the graphics card encodes (NVENC or VA-API). When no
//! card works, x264 does it. The sound and the final file come from cut.rs, so the index is at the start of the file and
//! Discord can play it at once.

use crate::av::{self, ff};
use crate::colour;
use crate::cut::{self, Reader, Sound};
use crate::ears::Ears;
use crate::eyes::Eyes;
use crate::media::{make_cut, own_name, same_picture};
use crate::mp4::{self, annexb_to_avcc, VideoInfo};
pub use crate::plan::{fits, LIMITS};
use crate::plan::{plan, Plan};
use crate::smaller::Smaller;
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

fn bad(t: &str) -> Error {
    Error::new(ErrorKind::InvalidData, t)
}

#[derive(Clone, PartialEq, Debug)]
enum Kind {
    Nvenc,
    /// The graphics card, as "/dev/dri/renderD128".
    Vaapi(String),
    X264,
}

/// What to try, in this order. The variable is the same as for the recorder, see encoder.rs.
fn kinds() -> Vec<Kind> {
    let want = std::env::var("OPENCLIP_ENCODER").unwrap_or_default();
    let (word, card) = want.split_once(':').unwrap_or((&want, ""));
    let cards = if card.is_empty() { av::cards() } else { vec![card.into()] };
    let mut v = vec![];
    if matches!(word, "" | "nvenc") {
        v.push(Kind::Nvenc);
    }
    if matches!(word, "" | "vaapi") {
        v.extend(cards.into_iter().map(Kind::Vaapi));
    }
    // It always works, and a slow copy is better than none.
    v.push(Kind::X264);
    v
}

/// An encoder for the plan `p`. Its pictures come out in the order of the file, and each one knows its place in time.
struct Encoder {
    coder: av::Coder,
    packet: av::Packet,
    on_card: Option<av::Buffer>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    frames: Vec<mp4::Frame>,
    order: Vec<i64>,
}

impl Encoder {
    /// `like`: a picture of the clip. The copy says the same about its colours.
    fn new(kind: &Kind, p: &Plan, like: &ff::AVFrame) -> Result<Encoder> {
        // Old cards have no B-frames, and some from Intel have only the encoder with low power.
        let card = *kind != Kind::X264;
        let r = Self::open(kind, p, like, 2, false).or_else(|e| if card { Self::open(kind, p, like, 0, false) } else { Err(e) });
        r.or_else(|e| if card { Self::open(kind, p, like, 0, true).map_err(|_| e) } else { Err(e) })
    }

    fn open(kind: &Kind, p: &Plan, like: &ff::AVFrame, between: i32, low: bool) -> Result<Encoder> {
        use ff::{AVColorPrimaries::*, AVColorSpace::*, AVColorTransferCharacteristic::*};
        let mut c = av::Coder::encoder(match kind {
            Kind::Nvenc => "h264_nvenc",
            Kind::Vaapi(_) => "h264_vaapi",
            Kind::X264 => "libx264",
        })?;
        (c.width, c.height) = (p.w as i32, p.h as i32);
        c.time_base = ff::AVRational { num: 1, den: p.fps as i32 };
        c.framerate = ff::AVRational { num: p.fps as i32, den: 1 };
        c.sample_aspect_ratio = ff::AVRational { num: 1, den: 1 };
        c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_NV12;
        // Players guess the colours of small pictures wrongly when the file does not tell them.
        c.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
        let old = colour::is_old(like);
        c.colorspace = if like.colorspace != AVCOL_SPC_UNSPECIFIED { like.colorspace } else if old { AVCOL_SPC_SMPTE170M } else { AVCOL_SPC_BT709 };
        c.color_primaries = if like.color_primaries != AVCOL_PRI_UNSPECIFIED { like.color_primaries } else if old { AVCOL_PRI_SMPTE170M } else { AVCOL_PRI_BT709 };
        c.color_trc = if like.color_trc != AVCOL_TRC_UNSPECIFIED { like.color_trc } else { AVCOL_TRC_BT709 };
        c.profile = ff::AV_PROFILE_H264_HIGH;
        c.gop_size = p.fps as i32 * 4;
        c.max_b_frames = between;
        (c.bit_rate, c.rc_max_rate) = (p.video as i64, p.video as i64 * 2);
        c.rc_buffer_size = p.video.saturating_mul(4).min(i32::MAX as u32) as i32;
        let mut o: Vec<(&str, String)> = vec![];
        let mut on_card = None;
        match kind {
            Kind::Nvenc => o.extend([("preset", "p6"), ("tune", "hq"), ("rc", "vbr"), ("multipass", "fullres"), ("spatial-aq", "1")].map(|(k, v)| (k, v.to_string()))),
            Kind::Vaapi(card) => {
                let pool = av::Buffer::pool(&av::Buffer::card(card)?, p.w, p.h, 0)?;
                c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
                c.hw_frames_ctx = pool.share();
                on_card = Some(pool);
                o.push(("rc_mode", "VBR".into()));
                if low {
                    o.push(("low_power", "1".into()));
                }
            }
            Kind::X264 => {
                c.thread_count = std::thread::available_parallelism().map_or(2, |n| n.get() as i32).clamp(1, 16);
                o.push(("preset", "fast".into()));
            }
        }
        c.open(&o)?;
        Ok(Encoder { coder: c, packet: av::Packet::new()?, on_card, sps: vec![], pps: vec![], frames: vec![], order: vec![] })
    }

    /// None: there are no more pictures.
    fn put(&mut self, f: Option<(&av::Frame, i64)>) -> Result<()> {
        match (f, &self.on_card) {
            (Some((f, n)), Some(pool)) => {
                let mut to = av::Frame::on_card(pool)?;
                to.copy(f)?;
                to.mark(n, ff::AVPictureType::AV_PICTURE_TYPE_NONE);
                self.coder.send(Some(&to))?;
            }
            (Some((f, n)), None) => {
                f.mark(n, ff::AVPictureType::AV_PICTURE_TYPE_NONE);
                self.coder.send(Some(f))?;
            }
            (None, _) => self.coder.send(None)?,
        }
        while self.coder.receive(&mut self.packet)? {
            let mut data = vec![];
            let key = annexb_to_avcc(self.packet.bytes(), &mut data, &mut self.sps, &mut self.pps);
            self.order.push(self.packet.pts);
            self.frames.push(mp4::Frame { data: data.into(), key, index: self.frames.len() as u64 });
        }
        Ok(())
    }
}

/// Encode the picture from `a` to `b` seconds to the file `out`. `step` gets the part that is done.
/// Returns the place of each picture in time, for `cut::join_as`.
fn video(src: &Path, out: &Path, a: f64, b: f64, p: &Plan, kind: &Kind, step: &dyn Fn(f32)) -> Result<Vec<i64>> {
    let mut eyes = Eyes::open(src, true)?;
    let mut i = eyes.clip.at(a + 1e-6);
    let mut more = eyes.decode(i, &|| true)?;
    let small = Smaller::new(&eyes.frame, p.w, p.h)?;
    let mut e = Encoder::new(kind, p, &eyes.frame)?;
    // A copy has a constant frame rate. The picture before fills a gap, and the first one the start.
    let mut last = -1i64;
    let mut now: Option<av::Frame> = None;
    while more && eyes.clip.time(i) < b - 0.001 {
        let t = eyes.clip.time(i);
        // The place in the new frame rate. More pictures than places: the others are left out.
        let n = (((t - a) * p.fps as f64 + 0.01).floor() as i64).max(0);
        if n > last {
            let mut new = av::Frame::nv12(p.w, p.h)?;
            small.draw(&eyes.frame, &mut new)?;
            for k in last + 1..n {
                e.put(Some((now.as_ref().unwrap_or(&new), k)))?;
            }
            e.put(Some((&new, n)))?;
            (last, now) = (n, Some(new));
            step(((t - a) / (b - a)) as f32);
        }
        match eyes.more(false)? {
            Some(k) => i = k,
            None => more = false,
        }
    }
    let Some(now) = now else { return Err(bad("no picture in this part")) };
    for k in last + 1..((b - a) * p.fps as f64).round() as i64 {
        e.put(Some((&now, k)))?;
    }
    e.put(None)?;
    let v = VideoInfo { width: p.w, height: p.h, fps: p.fps, sps: &e.sps, pps: &e.pps, pps2: None };
    // From the round before. `write` never takes the place of another file.
    let _ = std::fs::remove_file(out);
    mp4::write(out, &v, &e.frames, &[])?;
    Ok(e.order)
}

/// Is there a sound between these seconds? An error: there are sound tracks, but FFmpeg cannot read them.
fn loud(src: &Path, a: f64, b: f64) -> Result<bool> {
    if Reader::sounds(src)?.is_empty() {
        return Ok(false);
    }
    let mut ears = Ears::open(src, &|| true)?;
    if ears.0.is_empty() {
        return Err(bad("no decoder for the sound"));
    }
    let mut at = a;
    while at < b {
        if ears.piece(at, (at + 30.0).min(b)).iter().any(|x| x.abs() > 1e-4) {
            return Ok(true);
        }
        at += 30.0;
    }
    Ok(false)
}

/// Delete the copies that nobody needs any more: those of this program, and of programs that ended.
fn clean(all: &Path) {
    for f in std::fs::read_dir(all).into_iter().flatten().flatten() {
        // Only the folders from here. Something else can have the same place.
        let name = f.file_name();
        let owner = name.to_str().and_then(|n| n.strip_prefix("copy-openclip-")?.strip_suffix(".dir")?.split_once('-')).filter(|x| x.1.parse::<u32>().is_ok());
        let Some(pid) = owner.and_then(|x| x.0.parse::<u32>().ok()) else { continue };
        // A link can lead to files that are not from here.
        if !f.path().symlink_metadata().is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let runs = || std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|t| t.contains("openclip"));
        if pid == std::process::id() || !runs() {
            for x in std::fs::read_dir(f.path()).into_iter().flatten().flatten().filter(|x| x.path().extension().is_some_and(|e| e == "mp4" || e == "part")) {
                let _ = std::fs::remove_file(x.path());
            }
            // Works only for an empty folder.
            let _ = std::fs::remove_dir(f.path());
        }
    }
}

/// Make a file for Discord with the part from `a` to `b` seconds. It is never larger than `mb`.
/// The file is in a new folder in `~/.cache/openclip` and stays until the next one.
/// True: FFmpeg cannot decode the sound of the clip, so the copy has none.
pub fn small(src: &Path, a: f64, b: f64, how: &Sound, mb: u32, step: &dyn Fn(f32)) -> Result<(PathBuf, bool)> {
    // MB can mean 1 000 000 or 1 048 576 bytes. The smaller one is always right.
    let limit = mb as u64 * 1_000_000;
    let all = crate::os::cache_folder();
    clean(&all);
    // A program that still reads the old copy keeps its file. So each copy has its own folder.
    let dir = all.join(format!("copy-{}", own_name("dir")));
    std::fs::create_dir_all(&dir)?;
    let r = small_in(&dir, src, a, b, how, limit, step);
    if r.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    r
}

fn small_in(dir: &Path, src: &Path, a: f64, b: f64, how: &Sound, limit: u64, step: &dyn Fn(f32)) -> Result<(PathBuf, bool)> {
    // The name can have dots in it.
    let mut name = src.file_stem().unwrap_or_default().to_os_string();
    name.push(".mp4");
    let out = dir.join(name);
    let clip = Eyes::open(src, false)?.clip;
    let (len, fps) = (clip.len(), clip.count() as f64 / clip.len().max(0.1));
    let (a, b) = (a.max(0.0), b.min(len));
    let how = Sound { only_mix: true, ..*how };

    let (w, h, ten) = {
        let mut e = Eyes::open(src, false)?;
        let i = e.clip.at(a + 1e-6);
        e.decode(i, &|| true)?;
        (e.frame.width as u32, e.frame.height as u32, colour::kind(&e.frame) == Some(ff::AVPixelFormat::AV_PIX_FMT_YUV420P10LE))
    };

    // Small enough already? Then no new encode. Discord shows only H.264 everywhere, and only with 8 bits for each colour.
    let size = std::fs::metadata(src)?.len() as f64;
    if !ten && size * (b - a) / len.max(0.01) < limit as f64 * 1.1 {
        if let Ok(t) = make_cut(src, &out, a, b, &how) {
            if std::fs::metadata(&out)?.len() <= limit && cut::is_h264(&out) && !cut::hides(&out, false) && same_picture(src, &out, a, t) {
                step(1.0);
                return Ok((out, false));
            }
        }
    }

    // The clip can be AV1 or HEVC. H.264 needs up to 2.5 times more for the same picture.
    let most = (size * 8.0 / len.max(0.01) * 2.5).max(2_000_000.0);
    let mut p = plan(w, h, fps, b - a, limit as f64, most);
    let (pic, sound) = (dir.join("picture.part"), dir.join("sound.part"));
    let mut lost = false;
    let voice = match make_cut(src, &sound, a, b, &Sound { no_video: true, bitrate: p.audio, ..how }) {
        Ok(_) => true,
        // Nobody hears that the sound is missing until it is too late.
        Err(e) => match loud(src, a, b) {
            Ok(true) => return Err(e),
            Ok(false) => false,
            // The player is silent too, but the user must know it.
            Err(_) => {
                lost = true;
                false
            }
        },
    };
    let mut kinds = kinds();
    // The last round is always for x264: it hits the size better than some graphics cards.
    for round in 0..5 {
        if round == 4 {
            kinds.drain(..kinds.len() - 1);
        }
        let order = loop {
            match video(src, &pic, a, b, &p, &kinds[0], step) {
                Ok(o) => break o,
                Err(e) if kinds.len() == 1 => return Err(e),
                // Without the graphics card it is slow, but it works.
                Err(e) => {
                    crate::log::note(format!("Copy for Discord without {:?}: {e}", kinds.remove(0)));
                }
            }
        };
        cut::join_as(&pic, voice.then_some(sound.as_path()), &out, &order)?;
        let size = std::fs::metadata(&out)?.len();
        #[cfg(test)]
        println!("   {:?} {p:?}: {size} bytes", kinds[0]);
        if size <= limit {
            let _ = std::fs::remove_file(&pic);
            let _ = std::fs::remove_file(&sound);
            return Ok((out, lost));
        }
        p.video = (p.video as f64 * limit as f64 / size as f64 * 0.94) as u32;
    }
    Err(bad("the copy does not get small enough"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::trim::tests::{all, clip, done, marks, FPS};

    /// A new encode has the right pictures at the right time, its sound at the old place, and never more bytes than allowed.
    #[test]
    fn a_small_copy() {
        let p = clip("small", 6);
        let dir = p.parent().unwrap().join("copy");
        for (a, b, limit) in [(0.0, 1e9, 200_000), (1.5, 5.0, 120_000)] {
            std::fs::create_dir_all(&dir).unwrap();
            let steps = std::cell::Cell::new(0);
            let (q, lost) = small_in(&dir, &p, a, b, &Sound::SAME, limit, &|_| steps.set(steps.get() + 1)).unwrap();
            assert!(!lost && steps.get() > 50);
            assert_eq!(q.file_stem(), p.file_stem());
            assert!(std::fs::metadata(&q).unwrap().len() <= limit && cut::is_h264(&q) && !cut::hides(&q, false));
            let len = b.min(6.0) - a;
            let first = (a * FPS as f64) as usize;
            let v = all(&q);
            assert_eq!(v.iter().map(|x| x.0).collect::<Vec<_>>(), (first..first + (len * FPS as f64).round() as usize).collect::<Vec<_>>());
            assert!(v.iter().enumerate().all(|(i, x)| (x.1 - i as f64 / FPS as f64).abs() < 0.002), "{v:?}");
            // Only the mix is in the copy.
            assert_eq!((Reader::sounds(&q).unwrap().len(), cut::parts(&q).iter().flatten().count()), (1, 0));
            let want: Vec<f64> = (1..6).map(|t| t as f64 - a).filter(|t| *t > 0.03 && *t < len).collect();
            let mut got = marks(&q, len);
            got.retain(|t| *t > 0.03);
            assert!(got.len() == want.len() && got.iter().zip(&want).all(|(g, w)| (g - w).abs() < 0.008), "{got:?}, not {want:?}");
            // Nothing else stays.
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            std::fs::remove_dir_all(&dir).unwrap();
        }
        done(&p);
    }

    /// A clip that is small enough keeps its pictures, and each new copy deletes the one before.
    #[test]
    fn small_already() {
        let p = clip("fits", 3);
        let (q, _) = small(&p, 0.0, 1e9, &Sound::SAME, 10, &|_| {}).unwrap();
        assert_eq!(cut::samples(&q).0.iter().map(|s| s.0.len()).collect::<Vec<_>>(), cut::samples(&p).0.iter().map(|s| s.0.len()).collect::<Vec<_>>());
        let (r, _) = small(&p, 0.5, 2.0, &Sound::SAME, 10, &|_| {}).unwrap();
        assert!(!q.exists() && !q.parent().unwrap().exists() && r.exists() && r.starts_with(crate::os::cache_folder()));
        assert_eq!(all(&r).len(), 45);
        clean(&crate::os::cache_folder());
        assert!(!r.exists());
        done(&p);
    }

    /// Each file in OPENCLIP_TEST_FILES, with the limit OPENCLIP_TEST_MB. The results go to OPENCLIP_TEST_OUT.
    #[test]
    #[ignore]
    fn small_files() {
        let mb: u32 = std::env::var("OPENCLIP_TEST_MB").map_or(20, |v| v.parse().unwrap());
        let to = PathBuf::from(std::env::var("OPENCLIP_TEST_OUT").unwrap());
        for (n, f) in std::env::var("OPENCLIP_TEST_FILES").unwrap().split(';').enumerate() {
            let src = Path::new(f);
            let len = Reader::open(src).unwrap().len();
            for (k, (a, b)) in [(0.0, 1e9), (len * 0.31, len * 0.62)].into_iter().enumerate() {
                let t = std::time::Instant::now();
                let (out, lost) = small(src, a, b, &Sound::SAME, mb, &|_| {}).unwrap();
                let ms = t.elapsed().as_millis();
                let size = std::fs::metadata(&out).unwrap().len();
                let (want, got) = (b.min(len) - a, Reader::open(&out).unwrap().len());
                // The same picture at three places?
                let same = [0.2, 0.5, 0.8].map(|x| same_picture(src, &out, a, want * x));
                println!("{} {a:.1} s: {:.1} -> {:.2} MB in {ms} ms, {got:.2} of {want:.2} s, lost {lost}, picture {same:?}", src.file_name().unwrap().to_string_lossy(), std::fs::metadata(src).unwrap().len() as f64 / 1e6, size as f64 / 1e6);
                assert!(size <= mb as u64 * 1_000_000 && (got - want).abs() < 0.1);
                std::fs::copy(&out, to.join(format!("small {n} {k}.mp4"))).unwrap();
            }
        }
    }
}
