//! Save a part of a clip. cut.rs does the work and never encodes the picture again, only the few pictures before the first
//! keyframe of the cut. Here are the parts that need a decoder and an encoder, the check of the result, and the file names.

use super::recycle;
use crate::av::{self, ff};
use crate::cut::{self, Encode, Sound};
use crate::ears::Ears;
use crate::eyes::Eyes;
use crate::mp4::{annexb_to_avcc, Frame, VideoInfo};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

fn bad(t: &str) -> Error {
    Error::new(ErrorKind::InvalidData, t)
}

/// A name for a file that is only there for a moment. Two processes can work in the same folder.
pub fn own_name(ext: &str) -> String {
    static NR: AtomicU32 = AtomicU32::new(0);
    format!("openclip-{}-{}.{ext}", std::process::id(), NR.fetch_add(1, Ordering::Relaxed))
}

/// Write the part from `a` to `b` seconds, without a new encode of the picture: no quality loss. `how` changes the sound.
/// With `over` the new file takes the place of the old one, and the old one goes to the trash.
pub unsafe fn trim(path: &Path, a: f64, b: f64, how: &Sound, over: bool) -> Result<PathBuf> {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    // A cut of "x cut 2" is "x cut 3".
    let base = stem.rfind(" cut").filter(|i| stem[i + 4..].trim().bytes().all(|b| b.is_ascii_digit())).map_or(&stem[..], |i| &stem[..i]);
    let label = crate::games::label(path);
    // An mkv file becomes an mp4 file.
    let mut out = path.with_extension("mp4");
    let mut i = 1;
    while out.exists() && !(over && out == path) {
        out = path.with_file_name(format!("{base} cut{}.mp4", if i > 1 { format!(" {i}") } else { String::new() }));
        i += 1;
    }
    // Not a clip name: the library does not show it.
    let tmp = path.with_file_name(own_name("openclip-part"));
    let r = make_cut(path, &tmp, a, b, how).and_then(|test| {
        // Never give the user a clip without a picture, and never replace a good clip by it.
        if !same_picture(path, &tmp, a, test) {
            return Err(bad("the new clip does not show the same picture"));
        }
        std::fs::File::open(&tmp)?.sync_all()?;
        let time = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        // The old clip gets another name first. Only when the new one is in its place, the old one goes away.
        let mut old = PathBuf::new();
        if over {
            let ext = path.extension().unwrap_or_default().to_string_lossy();
            old = (1..).map(|i| path.with_file_name(format!("{stem} old{}.{ext}", if i > 1 { format!(" {i}") } else { String::new() }))).find(|p| !p.exists()).unwrap();
            std::fs::rename(path, &old)?;
        }
        // Another program can take the name while the cut runs. Then this one gets a number.
        match crate::mp4::settle(&tmp, &out) {
            Ok(p) => out = p,
            Err(e) => {
                if over {
                    std::fs::rename(&old, path)?;
                }
                return Err(e);
            }
        }
        if over {
            // The user said that this one goes away. When there is no trash for it, it stays next to the new one.
            let (_, stay) = recycle(&[old], true);
            stay.iter().for_each(|p| crate::log::note(format!("The old clip stays as {}", p.display())));
        }
        if let Some(g) = label {
            let _ = crate::games::set(&out, &g);
        }
        // The place in the library stays.
        if let (true, Some(t), Ok(f)) = (over, time, std::fs::File::options().write(true).open(&out)) {
            let _ = f.set_modified(t + std::time::Duration::from_secs(1));
        }
        Ok(())
    });
    let _ = std::fs::remove_file(&tmp);
    r.map(|_| out)
}

/// Returns the time of a keyframe in the new file.
pub fn make_cut(path: &Path, out: &Path, a: f64, b: f64, how: &Sound) -> Result<f64> {
    // A long cut reads its sound in many pieces.
    let open: RefCell<HashMap<PathBuf, Ears>> = Default::default();
    let sound = |q: &Path, x: f64, y: f64| {
        let mut open = open.borrow_mut();
        if !open.contains_key(q) {
            open.insert(q.into(), Ears::open(q, &|| true)?);
        }
        Ok(open.get_mut(q).unwrap().piece(x, y))
    };
    let run = |encode: Encode| cut::cut(path, out, a, b, how, &|_| 0.0, &sound, encode);
    // The places where new and old pictures meet. They must show the same as the old clip.
    let seam = Cell::new(None);
    let t = run(&|x, y, to| {
        seam.set(Some((x, y)));
        again(path, to, x, y)
    })?;
    let good = |x: f64| same_picture(path, out, a, (x - a).max(0.0));
    let len = Eyes::open(path, false)?.clip.len();
    if seam.get().is_none_or(|(x, y)| good(x) && (y > b.min(len) - 0.1 || good(y))) {
        return Ok(t);
    }
    crate::log::note("The new pictures at the start of a cut are not right, so the old ones stay in the file");
    run(&|_, _, _| Err(bad("not right")))
}

/// Encode the pictures from second `a` to `b` again, for the start of a cut: each one, in the same size and with so many
/// bits that nobody sees a difference. There are rarely more than two seconds of them, so x264 is fast enough, and it works
/// on each PC in the same way.
fn again(src: &Path, out: &Path, a: f64, b: f64) -> Result<()> {
    let mut eyes = Eyes::open(src, true)?;
    let mut i = eyes.clip.at(a + 1e-6);
    let mut more = eyes.decode(i, &|| true)?;
    let mut c = av::Coder::encoder("libx264")?;
    {
        let f = &eyes.frame;
        (c.width, c.height) = (f.width, f.height);
        c.pix_fmt = crate::colour::kind(f).ok_or_else(|| bad("this form of the colours"))?;
        // Pictures next to old ones keep what the clip says, or does not say.
        (c.color_range, c.colorspace, c.color_primaries, c.color_trc) = (f.color_range, f.colorspace, f.color_primaries, f.color_trc);
    }
    let fps = (eyes.clip.count() as f64 / eyes.clip.len().max(0.1)).round().clamp(1.0, 1000.0) as i32;
    c.time_base = ff::AVRational { num: 1, den: fps };
    c.framerate = ff::AVRational { num: fps, den: 1 };
    c.sample_aspect_ratio = ff::AVRational { num: 1, den: 1 };
    c.max_b_frames = 0;
    c.thread_count = std::thread::available_parallelism().map_or(2, |n| (n.get() as i32 / 2).clamp(1, 8));
    c.open(&[("preset", "fast".into()), ("crf", "14".into())])?;
    let (mut sps, mut pps, mut frames) = (vec![], vec![], vec![]);
    let mut packet = av::Packet::new()?;
    let mut count = 0;
    loop {
        let on = more && eyes.clip.time(i) < b - 1e-6;
        if on {
            eyes.frame.mark(count, ff::AVPictureType::AV_PICTURE_TYPE_NONE);
            c.send(Some(&eyes.frame))?;
            count += 1;
        } else {
            c.send(None)?;
        }
        while c.receive(&mut packet)? {
            let mut data = vec![];
            let key = annexb_to_avcc(packet.bytes(), &mut data, &mut sps, &mut pps);
            frames.push(Frame { data: data.into(), key, index: frames.len() as u64 });
        }
        if !on {
            break;
        }
        match eyes.more(true)? {
            Some(n) => i = n,
            None => more = false,
        }
    }
    let v = VideoInfo { width: c.width as u32, height: c.height as u32, fps: fps as u32, sps: &sps, pps: &pps, pps2: None };
    crate::mp4::write(out, &v, &frames, &[]).map(|_| ())
}

/// How bright the picture is at 64 x 36 points. That is enough to know a picture again.
fn bright(e: &Eyes) -> Vec<u8> {
    let f = &e.frame;
    let (w, h) = (f.width.max(1) as usize, f.height.max(1) as usize);
    let many = crate::colour::kind(f) == Some(ff::AVPixelFormat::AV_PIX_FMT_YUV420P10LE);
    // Safe: the decoder made the first plane for this size.
    (0..36 * 64).map(|i| unsafe {
        let l = f.data[0].offset((i / 64 * h / 36) as isize * f.linesize[0] as isize);
        let x = i % 64 * w / 64;
        if many { (u16::from_le_bytes([*l.add(x * 2), *l.add(x * 2 + 1)]) >> 2) as u8 } else { *l.add(x) }
    }).collect()
}

/// Does the new clip show the same picture at `t` as the old one at `a + t`?
pub fn same_picture(old: &Path, new: &Path, a: f64, t: f64) -> bool {
    let look = || -> Result<f64> {
        let (mut o, mut n) = (Eyes::open(old, true)?, Eyes::open(new, true)?);
        let i = o.clip.at(a + t + 0.004);
        o.decode(i, &|| true)?;
        // A cut starts at the nearest picture. When it is in the second half of this one, that is the next one.
        let mut want = vec![bright(&o)];
        if o.more(false)?.is_some() {
            want.push(bright(&o));
        }
        // The times can differ by a part of a frame. So look at all pictures near that time.
        let mut best = f64::MAX;
        let mut i = n.clip.at(t);
        let mut more = n.decode(i, &|| true)?;
        while more && n.clip.time(i) <= t + 0.06 {
            let b = bright(&n);
            let diff = |w: &Vec<u8>| w.iter().zip(&b).map(|(x, y)| (*x as f64 - *y as f64).abs()).sum::<f64>() / b.len() as f64;
            best = want.iter().map(diff).fold(best, f64::min);
            match n.more(false)? {
                Some(k) => i = k,
                None => more = false,
            }
        }
        Ok(best)
    };
    look().is_ok_and(|d| d < 6.0)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::audio::{Coder, AAC_BITRATE, AAC_DELAY, FRAME, MIX, PARTS, RATE};
    use crate::mp4::AudioInfo;

    pub const FPS: usize = 30;
    const W: usize = 320;
    const H: usize = 180;

    /// A clip as the recorder writes it, `len` seconds long, with a keyframe each second. Each picture shows its own number:
    /// ten bars, white = 1. The sound is a tone in each part. The first one is much louder for 0.1 s at each full second.
    pub fn clip(name: &str, len: usize) -> PathBuf {
        clip_of(name, len, PARTS)
    }

    /// The same, with other names for the three sounds.
    fn clip_of(name: &str, len: usize, parts: [&str; 3]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("openclip-player-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("Game 2026-01-01 10-00-00.mp4");
        let mut c = av::Coder::encoder("libx264").unwrap();
        (c.width, c.height, c.pix_fmt) = (W as i32, H as i32, ff::AVPixelFormat::AV_PIX_FMT_YUV420P);
        c.time_base = ff::AVRational { num: 1, den: FPS as i32 };
        (c.gop_size, c.max_b_frames) = (FPS as i32, 0);
        c.open(&[("preset", "veryfast".into()), ("crf", "23".into()), ("x264-params", "scenecut=0".into())]).unwrap();
        let (mut sps, mut pps, mut frames) = (vec![], vec![], vec![]);
        let mut p = av::Packet::new().unwrap();
        for n in 0..=len * FPS {
            if n < len * FPS {
                let mut f = av::Frame::new().unwrap();
                (f.width, f.height, f.format, f.pts) = (W as i32, H as i32, ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32, n as i64);
                f.allocate().unwrap();
                for (p, h) in [(0, H), (1, H / 2), (2, H / 2)] {
                    for y in 0..h {
                        let l = unsafe { std::slice::from_raw_parts_mut(f.data[p].add(y * f.linesize[p] as usize), if p == 0 { W } else { W / 2 }) };
                        l.iter_mut().enumerate().for_each(|(x, v)| *v = if p > 0 { 128 } else if n >> (x / 32) & 1 == 1 { 220 } else { 30 });
                    }
                }
                c.send(Some(&f)).unwrap();
            } else {
                c.send(None).unwrap();
            }
            while c.receive(&mut p).unwrap() {
                let mut d = vec![];
                let key = annexb_to_avcc(p.bytes(), &mut d, &mut sps, &mut pps);
                frames.push(Frame { data: d.into(), key, index: frames.len() as u64 });
            }
        }
        let tone = |part: usize, k: i64| {
            let loud = if part == 0 && k % RATE < RATE / 10 { 12000.0 } else { 2000.0 };
            (k as f32 * [440.0, 1000.0, 3000.0][part] * std::f32::consts::TAU / RATE as f32).sin() * loud
        };
        let sound: Vec<AudioInfo> = (0..4).map(|t| {
            let mut c = Coder::new_quiet().unwrap();
            let mut frames = vec![];
            for b in 0..len as i64 * RATE / FRAME + 3 + AAC_DELAY / FRAME {
                let mut pcm = [0i16; FRAME as usize * 2];
                for i in 0..FRAME {
                    let x: f32 = if t == 0 { (0..3).map(|p| tone(p, b * FRAME + i)).sum() } else { tone(t - 1, b * FRAME + i) };
                    pcm[i as usize * 2..][..2].fill(x as i16);
                }
                c.frame(&mut pcm, true, &mut |f| frames.push(f)).unwrap();
            }
            frames.drain(..(AAC_DELAY / FRAME) as usize);
            AudioInfo { frames, lead_ms: 0, bitrate: AAC_BITRATE, name: if t == 0 { MIX } else { parts[t - 1] }.into() }
        }).collect();
        let v = VideoInfo { width: W as u32, height: H as u32, fps: FPS as u32, sps: &sps, pps: &pps, pps2: None };
        crate::mp4::write(&out, &v, &frames, &sound).unwrap().1
    }

    /// The number that the picture shows.
    pub fn number(y: impl Fn(usize) -> u8) -> usize {
        (0..10).map(|i| ((y(i * 32 + 16) > 125) as usize) << i).sum()
    }

    fn seen(e: &Eyes) -> usize {
        number(|x| unsafe { *e.frame.data[0].add(90 * e.frame.linesize[0] as usize + x) })
    }

    /// The numbers and times of all pictures that a player shows.
    pub fn all(p: &Path) -> Vec<(usize, f64)> {
        let mut e = Eyes::open(p, true).unwrap();
        let i = e.clip.at(0.0);
        assert!(e.decode(i, &|| true).unwrap());
        let mut v = vec![(seen(&e), e.clip.time(i))];
        while let Some(i) = e.more(false).unwrap() {
            v.push((seen(&e), e.clip.time(i)));
        }
        v
    }

    fn loudness(v: &[f32]) -> f32 {
        (v.iter().map(|x| x * x).sum::<f32>() / v.len().max(1) as f32).sqrt()
    }

    /// The moments when the sound gets loud, in seconds.
    pub fn marks(p: &Path, len: f64) -> Vec<f64> {
        let v = Ears::open(p, &|| true).unwrap().piece(0.0, len);
        let part = RATE as usize / 500 * 2;
        let l: Vec<bool> = v.chunks(part).map(|c| loudness(c) > 0.12).collect();
        // Loud for at least 20 ms, and quiet for at least 20 ms before.
        (10..l.len().saturating_sub(10)).filter(|i| l[*i..i + 10].iter().filter(|x| **x).count() >= 8 && l[*i] && !l[i - 10..*i].contains(&true)).map(|i| i as f64 / 500.0).collect()
    }

    pub fn done(p: &Path) {
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }

    #[test]
    fn each_place_shows_its_picture() {
        let p = clip("places", 5);
        let mut e = Eyes::open(&p, true).unwrap();
        assert!((e.clip.len() - 5.0).abs() < 0.001, "{}", e.clip.len());
        // Forward, back, near, far, the last one, and behind the end.
        for n in [0, 1, 2, 40, 41, 39, 149, 3, 100, 131, 60] {
            let i = e.clip.at((n as f64 + 0.5) / FPS as f64);
            assert!(e.decode(i, &|| true).unwrap());
            assert_eq!(seen(&e), n);
        }
        // From there each next one, to the end.
        for n in 61..150 {
            e.more(false).unwrap().unwrap();
            assert_eq!(seen(&e), n);
        }
        assert_eq!(e.more(false).unwrap(), None);
        let i = e.clip.at(99.0);
        assert!(e.decode(i, &|| true).unwrap());
        assert_eq!(seen(&e), 149);
        done(&p);
    }

    /// The new clip has exactly the pictures from the start to the end of the cut, and the sound is at its old place.
    #[test]
    fn a_cut_is_exact() {
        let p = clip("exact", 8);
        for (nr, (from, to)) in [(47, 200), (60, 151), (0, 100), (31, 240), (121, 139)].into_iter().enumerate() {
            let (a, b) = (from as f64 / FPS as f64, if to == 240 { 1e9 } else { to as f64 / FPS as f64 });
            let q = unsafe { trim(&p, a, b, &Sound::SAME, false) }.unwrap();
            assert_eq!(q.file_name().unwrap().to_str().unwrap(), format!("Game 2026-01-01 10-00-00 cut{}.mp4", if nr > 0 { format!(" {}", nr + 1) } else { String::new() }));
            let v = all(&q);
            assert_eq!(v.iter().map(|x| x.0).collect::<Vec<_>>(), (from..to).collect::<Vec<_>>());
            for (i, x) in v.iter().enumerate() {
                assert!((x.1 - i as f64 / FPS as f64).abs() < 0.002, "picture {} at {}", x.0, x.1);
            }
            assert!(!cut::hides(&q, true), "pictures before the cut are in the file");
            assert_eq!(cut::parts(&q).iter().flatten().collect::<Vec<_>>(), ["Game", "Voice", "Microphone"]);
            let len = (to - from) as f64 / FPS as f64;
            let first = a.ceil();
            let want: Vec<f64> = (0..20).map(|i| first + i as f64 - a).filter(|t| *t > 0.03 && *t < len - 0.05).collect();
            let mut got = marks(&q, len);
            // A cut inside of a loud part has up to 21 ms of silence in front, see `cut::cut`.
            got.retain(|t| *t > 0.03 && *t < len - 0.05);
            assert!(got.len() == want.len() && got.iter().zip(&want).all(|(g, w)| (g - w).abs() < 0.006), "{got:?}, not {want:?}");
            // A cut of the cut: now there are parameter sets inside of the data.
            if nr == 0 {
                let r = unsafe { trim(&q, 10.0 / FPS as f64, 100.0 / FPS as f64, &Sound::SAME, false) }.unwrap();
                assert_eq!(all(&r).iter().map(|x| x.0).collect::<Vec<_>>(), (from + 10..from + 100).collect::<Vec<_>>());
                std::fs::remove_file(r).unwrap();
            }
        }
        done(&p);
    }

    /// Louder, and without one of the separate sounds.
    #[test]
    fn a_cut_with_another_sound() {
        let p = clip("sound", 4);
        let level = |p: &Path| loudness(&Ears::open(p, &|| true).unwrap().piece(0.3, 0.9));
        let old = level(&p);
        let louder = unsafe { trim(&p, 0.0, 1e9, &Sound { gain: 1.5, ..Sound::SAME }, false) }.unwrap();
        assert!((level(&louder) / old - 1.5).abs() < 0.03, "{} and {old}", level(&louder));
        assert_eq!(all(&louder).len(), 4 * FPS);
        // Only the game: one of three equal tones.
        let game = unsafe { trim(&p, 0.0, 1e9, &Sound { parts: std::array::from_fn(|i| if i == 0 { 1.0 } else { 0.0 }), ..Sound::SAME }, false) }.unwrap();
        assert!((level(&game) / old - 0.577).abs() < 0.03, "{} and {old}", level(&game));
        let got = marks(&game, 4.0);
        assert!(got.len() == 3 && got.iter().zip([1.0, 2.0, 3.0]).all(|(g, w)| (g - w).abs() < 0.006), "{got:?}");
        done(&p);
    }

    /// A browser and a music player in the clip: each one has its place, and its loudness goes to the new file.
    #[test]
    fn a_cut_with_programs() {
        let p = clip_of("programs", 4, ["Game", "Firefox", "Spotify"]);
        let names = |p: &Path| cut::parts(p).iter().enumerate().filter_map(|(i, n)| Some((i, n.clone()?))).collect::<Vec<_>>();
        assert_eq!(names(&p), [(0, "Game".to_string()), (3, "Firefox".into()), (4, "Spotify".into())]);
        let part = |p: &Path, i: usize| {
            let mut v = vec![[0.0; 2]; RATE as usize / 2];
            let mut e = Ears::parts(p)[i].take().unwrap();
            e.go(0.3);
            e.read(&mut v);
            loudness(v.as_flattened())
        };
        let mut how = Sound::SAME;
        // The browser twice as loud, and no music.
        (how.parts[3], how.parts[4]) = (2.0, 0.0);
        let q = unsafe { trim(&p, 0.0, 1e9, &how, false) }.unwrap();
        assert_eq!(names(&q), [(0, "Game".to_string()), (3, "Firefox".into())]);
        assert!((part(&q, 0) / part(&p, 0) - 1.0).abs() < 0.03 && (part(&q, 3) / part(&p, 3) - 2.0).abs() < 0.06);
        // The mix has both: 1 and 2 together are 2.236.
        let mix = loudness(&Ears::open(&q, &|| true).unwrap().piece(0.3, 0.8));
        assert!((mix / part(&p, 0) - 2.236).abs() < 0.08, "{}", mix / part(&p, 0));
        done(&p);
    }

    #[test]
    fn the_line_of_the_loudness() {
        let p = clip("levels", 4);
        let v = crate::ears::levels(&p, 40, &|| true).unwrap();
        // The last one has a little of the next second.
        for (i, x) in v[..39].iter().enumerate() {
            assert!(if i % 10 == 0 { *x > 0.9 } else { *x < 0.7 && *x > 0.2 }, "{i}: {v:?}");
        }
        done(&p);
    }

    /// The user puts the handles anywhere, also in the middle of a picture. The check of the result must not refuse a good cut.
    #[test]
    fn a_cut_can_start_anywhere() {
        let p = clip("anywhere", 4);
        for a in [1.001, 1.012, 1.018, 1.03, 2.999, 0.018] {
            let out = p.with_file_name("cut.mp4");
            // The second way is for clips without a new encode at the start, as with HEVC and AV1.
            for old in [false, true] {
                let t = if old {
                    let sound = |q: &Path, x: f64, y: f64| Ok(Ears::open(q, &|| true)?.piece(x, y));
                    cut::cut(&p, &out, a, 3.5, &Sound::SAME, &|_| 0.0, &sound, &|_, _, _| Err(bad("no")))
                } else {
                    make_cut(&p, &out, a, 3.5, &Sound::SAME)
                }.unwrap();
                assert!(same_picture(&p, &out, a, t), "{a} {old}");
                let first = all(&out)[0].0 as f64;
                assert!((first - a * FPS as f64).abs() <= 0.51, "{a} {old}: {first}");
                // And a clip with other pictures is found.
                assert!(!same_picture(&p, &out, a + 0.4, t), "{a} {old}");
            }
        }
        done(&p);
    }
}
