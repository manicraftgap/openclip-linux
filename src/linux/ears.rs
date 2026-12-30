//! The sound of a clip as 48 kHz stereo: for the player, for the line of the loudness in the timeline, and for a cut.
//! `cut::Reader` finds the blocks in the file, and libavcodec decodes them.

use crate::audio::{RATE, SOUNDS};
use crate::av::{self, ff};
use crate::cut::{Overlap, Reader};
use std::io::{Error, Result};
use std::path::Path;

/// Left and right.
pub type Point = [f32; 2];

/// One sound track. It reads on from place to place, so it needs no more RAM for a long clip.
pub struct Ear {
    clip: Reader,
    coder: av::Coder,
    frame: av::Frame,
    /// The next block of the file.
    next: usize,
    /// The next point that `read` gives, at 48 kHz.
    pos: i64,
    /// Decoded points in the rate of the file, and the number of the first one.
    have: Vec<Point>,
    first: i64,
    rate: f64,
}

impl Ear {
    fn open(clip: Reader) -> Result<Ear> {
        use ff::AVCodecID::*;
        let (name, header) = clip.format();
        let id = match &name[..] {
            b"mp4a" | b"A_AAC" => AV_CODEC_ID_AAC,
            b"Opus" | b"A_OPUS" => AV_CODEC_ID_OPUS,
            b"fLaC" | b"A_FLAC" => AV_CODEC_ID_FLAC,
            b"A_VORBIS" => AV_CODEC_ID_VORBIS,
            b".mp3" | b"A_MPEG/L3" => AV_CODEC_ID_MP3,
            b"ac-3" | b"A_AC3" => AV_CODEC_ID_AC3,
            b"ec-3" | b"A_EAC3" => AV_CODEC_ID_EAC3,
            b"sowt" | b"A_PCM/INT/LIT" => AV_CODEC_ID_PCM_S16LE,
            b"A_PCM/FLOAT/IEEE" => AV_CODEC_ID_PCM_F32LE,
            _ => return Err(Error::other(format!("no decoder for the sound {}", String::from_utf8_lossy(&name)))),
        };
        let mut coder = av::Coder::decoder(id)?;
        coder.sample_rate = RATE as i32;
        unsafe { ff::av_channel_layout_default(&mut coder.ch_layout, 2) };
        if !header.is_empty() {
            coder.set_header(&header)?;
        }
        coder.open(&[])?;
        let mut e = Ear { clip, coder, frame: av::Frame::new()?, next: 0, pos: 0, have: vec![], first: 0, rate: RATE as f64 };
        e.go(0.0);
        Ok(e)
    }

    /// The next `read` starts at second `t`.
    pub fn go(&mut self, t: f64) {
        self.pos = (t * RATE as f64).round() as i64;
        // The blocks are in the order of time. Each one needs the one before it to sound right.
        let (mut a, mut z) = (0, self.clip.count());
        while a < z {
            let m = (a + z) / 2;
            if self.clip.time(m) <= t { a = m + 1 } else { z = m }
        }
        self.next = a.saturating_sub(3);
        self.coder.flush();
        self.have.clear();
    }

    /// Decode one more block. False: there are no more.
    fn more(&mut self) -> bool {
        if self.next >= self.clip.count() {
            return false;
        }
        let time = self.clip.time(self.next);
        let data = self.clip.read(self.next);
        self.next += 1;
        // A damaged block is silent, and the next ones can be good.
        let sent = data.and_then(|d| self.coder.send_packet(Some(&av::Packet::of(&d.unwrap_or_default())?)));
        if sent.is_err() {
            return true;
        }
        let mut at = time;
        while let Ok(true) = self.coder.receive_frame(&mut self.frame) {
            let f = &self.frame;
            let (n, rate) = (f.nb_samples.max(0) as usize, f.sample_rate.max(1) as f64);
            if rate != self.rate {
                (self.rate, self.have) = (rate, vec![]);
            }
            let start = (at * rate).round() as i64;
            at += n as f64 / rate;
            if self.have.is_empty() {
                self.first = start;
            }
            // The times in an mkv file are in whole ms. Blocks exactly at these times would click, so only a real gap counts.
            let end = self.first + self.have.len() as i64;
            if start - end > rate as i64 / 50 && start - end < 3600 * rate as i64 {
                self.have.resize(self.have.len() + (start - end) as usize, [0.0; 2]);
            }
            points(f, n, &mut self.have);
        }
        true
    }

    /// The next points. After the end, and where the clip has no sound, they are silent. False: the end was there before.
    pub fn read(&mut self, out: &mut [Point]) -> bool {
        let step = self.rate / RATE as f64;
        let last = ((self.pos + out.len() as i64) as f64 * step).ceil() as i64 + 1;
        while self.have.is_empty() || self.first + self.have.len() as i64 <= last {
            if !self.more() {
                break;
            }
        }
        let step = self.rate / RATE as f64;
        let get = |i: i64| usize::try_from(i - self.first).ok().and_then(|i| self.have.get(i)).copied();
        let mut any = false;
        for (k, o) in out.iter_mut().enumerate() {
            let x = (self.pos + k as i64) as f64 * step;
            let (i, part) = (x.floor() as i64, x.fract() as f32);
            let p = get(i);
            any |= p.is_some();
            let p = p.unwrap_or_default();
            *o = if part == 0.0 { p } else { get(i + 1).map_or(p, |q| [p[0] + (q[0] - p[0]) * part, p[1] + (q[1] - p[1]) * part]) };
        }
        self.pos += out.len() as i64;
        let old = ((self.pos as f64 * step) as i64 - self.first - 1).clamp(0, self.have.len() as i64);
        self.have.drain(..old as usize);
        self.first += old;
        any || self.next < self.clip.count()
    }

    pub fn len(&self) -> f64 {
        self.clip.len()
    }
}

/// The points of a decoded block. Of more than two channels, the one in the middle goes to both sides: there are the voices.
fn points(f: &ff::AVFrame, n: usize, out: &mut Vec<Point>) {
    use ff::AVSampleFormat::*;
    let ch = f.ch_layout.nb_channels.max(1) as usize;
    // All known forms of numbers. "P": each channel has its own place.
    let kinds = [AV_SAMPLE_FMT_FLTP, AV_SAMPLE_FMT_FLT, AV_SAMPLE_FMT_S16P, AV_SAMPLE_FMT_S16, AV_SAMPLE_FMT_S32P, AV_SAMPLE_FMT_S32];
    let Some(kind) = kinds.into_iter().find(|k| *k as i32 == f.format) else {
        return out.resize(out.len() + n, [0.0; 2]);
    };
    let own = matches!(kind, AV_SAMPLE_FMT_FLTP | AV_SAMPLE_FMT_S16P | AV_SAMPLE_FMT_S32P);
    // Safe: the decoder made `n` points for each channel. `extended_data` has the places of all channels.
    let get = |c: usize, i: usize| unsafe {
        let (p, i) = if own { (*f.extended_data.add(c), i) } else { (*f.extended_data, i * ch + c) };
        match kind {
            AV_SAMPLE_FMT_FLTP | AV_SAMPLE_FMT_FLT => *(p as *const f32).add(i),
            AV_SAMPLE_FMT_S16P | AV_SAMPLE_FMT_S16 => *(p as *const i16).add(i) as f32 / 32768.0,
            _ => (*(p as *const i32).add(i) as f64 / 2147483648.0) as f32,
        }
    };
    out.extend((0..n).map(|i| {
        let mid = if ch > 2 { get(2, i) * 0.7 } else { 0.0 };
        [get(0, i) + mid, get(1.min(ch - 1), i) + mid]
    }));
}

/// Several tracks at the same time: their sum is what the user hears.
pub struct Ears(pub Vec<Ear>);

impl Ears {
    /// The tracks that together are the complete sound, each sound only once. `go_on`: false stops the search.
    pub fn open(path: &Path, go_on: &dyn Fn() -> bool) -> Result<Ears> {
        let all = Reader::sounds(path)?;
        // The mix of OpenClip has everything. Its parts are only for the editor.
        let ours = all.iter().any(|t| t.1.is_some());
        let mut v = vec![];
        for (r, part) in all {
            // A track without a decoder counts as silent, but a clip that has only such tracks must say it.
            match Ear::open(r) {
                Ok(e) if part.is_none() => v.push(e),
                Err(e) if v.is_empty() => crate::log::note(format!("A sound track is silent: {e}")),
                _ => {}
            }
        }
        if ours || v.len() < 2 {
            v.truncate(1);
            return Ok(Ears(v));
        }
        // Many programs write a mix and its parts. Nothing in the file tells it, so the sound must.
        let len = v.iter().map(|e| e.len()).fold(0.0, f64::max);
        let mut same = Overlap::new(v.len());
        // Most clips are clear after the first 3 s. Of a long one ten pieces are enough.
        let (mut at, mut size) = (0.0, 3.0);
        while at < len && go_on() && !same.sure() {
            let now: Vec<Vec<f32>> = v.iter_mut().map(|e| {
                e.go(at);
                let mut b = vec![[0.0; 2]; (size * RATE as f64) as usize];
                e.read(&mut b);
                b.into_flattened()
            }).collect();
            same.add(&now);
            at += if at == 0.0 { size } else { (len / 10.0).max(size) };
            size = 10.0;
        }
        let need = same.needed();
        let mut v: Vec<Ear> = v.into_iter().enumerate().filter(|(i, _)| need.contains(i)).map(|x| x.1).collect();
        v.iter_mut().for_each(|e| e.go(0.0));
        Ok(Ears(v))
    }

    /// The separate sounds: game, voice, microphone, and the programs.
    pub fn parts(path: &Path) -> [Option<Ear>; SOUNDS] {
        let mut out = [const { None }; SOUNDS];
        for (r, part) in Reader::sounds(path).unwrap_or_default() {
            if let Some(i) = part {
                out[i] = Ear::open(r).ok();
            }
        }
        out
    }

    pub fn go(&mut self, t: f64) {
        self.0.iter_mut().for_each(|e| e.go(t));
    }

    /// The sum of all tracks. False: all of them are at the end.
    pub fn read(&mut self, out: &mut [Point]) -> bool {
        out.fill([0.0; 2]);
        let mut one = vec![[0.0; 2]; out.len()];
        let mut any = false;
        for e in &mut self.0 {
            any |= e.read(&mut one);
            out.iter_mut().zip(&one).for_each(|(o, p)| *o = [o[0] + p[0], o[1] + p[1]]);
        }
        any
    }

    /// The sound from `a` to `b` seconds: left and right, one after the other.
    pub fn piece(&mut self, a: f64, b: f64) -> Vec<f32> {
        let mut v = vec![[0.0; 2]; ((b - a).max(0.0) * RATE as f64).round() as usize];
        self.go(a);
        self.read(&mut v);
        v.into_flattened()
    }
}

/// The loudness in `n` equal parts, 0 to 1. Of several sound tracks, the loudest counts in each part.
pub fn levels(path: &Path, n: usize, go_on: &dyn Fn() -> bool) -> Result<Vec<f32>> {
    let mut v = vec![0f32; n];
    let len = Reader::open(path)?.len().max(0.01);
    for (r, _) in Reader::sounds(path)? {
        let Ok(mut e) = Ear::open(r) else { continue };
        let mut sum = vec![(0f64, 0u32); n];
        let mut block = vec![[0.0; 2]; 960];
        let mut at = 0;
        while go_on() && e.read(&mut block) {
            let cell = &mut sum[((at as f64 / RATE as f64 / len * n as f64) as usize).min(n - 1)];
            // Each third value is enough for a line of some pixels.
            cell.0 += block.iter().step_by(3).map(|p| (p[0] as f64).powi(2) + (p[1] as f64).powi(2)).sum::<f64>();
            cell.1 += 2 * block.len().div_ceil(3) as u32;
            at += block.len();
        }
        // The root makes quiet parts visible, as the ear hears them.
        v.iter_mut().zip(sum).for_each(|(v, c)| *v = v.max(if c.1 == 0 { 0.0 } else { ((c.0 / c.1 as f64).sqrt() as f32).sqrt() }));
    }
    let top = v.iter().fold(0f32, |a, b| a.max(*b));
    if top > 0.05 {
        v.iter_mut().for_each(|x| *x /= top);
    }
    Ok(v)
}
