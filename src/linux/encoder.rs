//! H.264 with libavcodec: on the graphics card with NVENC (NVIDIA) or VA-API (AMD and Intel). When none of them works,
//! x264 does it on the processor.
//!
//! All three are set in the same way: no B-frames, one reference picture, and one frame out for each frame in. The repeat
//! frames of h264.rs need this. `StreamInfo::parse` looks at the real stream, and without them the recorder still works.

use crate::av::{self, ff};
use crate::card::Device;
use crate::nv12::{Picture, Place};
use std::io::{Error, Result};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq)]
#[allow(dead_code)] // The test mode and the Windows file use all of them.
pub enum RateControl {
    /// Constant quality. Bitrate follows the picture content.
    Quality(u32),
    /// Constant quality with an upper bitrate limit, in bit/s.
    QualityMax(u32, u32),
    /// Variable bitrate with a mean and a peak, in bit/s.
    PeakVbr(u32, u32),
    /// Variable bitrate with a mean, in bit/s.
    Vbr(u32),
}

/// An NV12 picture for the encoder.
pub type Sample = Rc<av::Frame>;

pub struct Encoder {
    coder: av::Coder,
    packet: av::Packet,
    /// Pictures in the memory of the graphics card, for VA-API. The others take the picture from RAM.
    on_card: Option<av::Buffer>,
    /// The samples are on the card, and the picture of the screen goes straight there.
    there: Option<Place>,
    /// The encoder copies a picture before `encode` returns. So two are enough: the newest one, and the next one.
    samples: [Sample; 2],
    /// The newest input frame. With it the encoder can make a keyframe of a still screen.
    last: Option<Sample>,
    /// Frames that are in the encoder now.
    pending: u32,
    frame_time: i64,
    /// The encoder can make a keyframe on request. Then the recorder decides when keyframes come. All of them can.
    pub can_force: bool,
    pub name: String,
    pub notes: Vec<String>,
}

#[derive(Clone, PartialEq, Debug)]
enum Kind {
    Nvenc,
    /// The graphics card, as "/dev/dri/renderD128".
    Vaapi(String),
    X264,
}

impl Kind {
    /// What to try, in this order. `want` is the variable `OPENCLIP_ENCODER`: "nvenc", "vaapi", "vaapi:/dev/dri/renderD129",
    /// "x264", or empty for all.
    fn list(want: &str, cards: Vec<String>) -> Vec<Kind> {
        let all = std::iter::once(Kind::Nvenc).chain(cards.into_iter().map(Kind::Vaapi)).chain([Kind::X264]);
        match want.split_once(':') {
            Some(("vaapi", card)) => vec![Kind::Vaapi(card.into())],
            _ => all.filter(|k| want.is_empty() || k.word() == want).collect(),
        }
    }
    fn word(&self) -> &'static str {
        match self {
            Kind::Nvenc => "nvenc",
            Kind::Vaapi(_) => "vaapi",
            Kind::X264 => "x264",
        }
    }
    fn name(&self) -> String {
        match self {
            Kind::Nvenc => "NVENC".into(),
            Kind::Vaapi(card) => format!("VA-API ({card})"),
            Kind::X264 => "x264 (on the processor)".into(),
        }
    }
}

impl Encoder {
    pub fn new(device: &Option<Device>, w: u32, h: u32, fps: u32, rc: RateControl, gop_frames: u32) -> Result<Self> {
        let (want, cards) = (std::env::var("OPENCLIP_ENCODER").unwrap_or_default(), av::cards());
        let mut why = vec![];
        if cards.is_empty() && (want.is_empty() || want == "vaapi") {
            why.push("VA-API (there is no /dev/dri/renderD*)".to_string());
        }
        let kinds = Kind::list(&want, cards);
        if kinds.is_empty() && why.is_empty() {
            why.push(format!("OPENCLIP_ENCODER is \"{want}\", but it can only be nvenc, vaapi, vaapi:/dev/dri/renderD128 or x264"));
        }
        for kind in kinds {
            // The way without RAM is only for the encoder on the card of the screen. When it does not work, the usual one does.
            let near = device.as_ref().filter(|d| match (&kind, d) {
                (Kind::Nvenc, Device::Cuda(_)) => true,
                (Kind::Vaapi(card), Device::Render(node)) => card == node,
                _ => false,
            });
            let ways = if near.is_some() { &[(true, false), (true, true), (false, false), (false, true)][..] } else { &[(false, false), (false, true)] };
            // Some cards have only the encoder with low power, and an old one from NVIDIA does not take the wish for one
            // reference picture. So there is a second try with another setting.
            for &(there, second) in ways {
                let last = !there && second;
                match Self::open(&kind, near.filter(|_| there), second, w, h, fps, rc, gop_frames) {
                    Ok(mut e) => {
                        if kind == Kind::X264 && !why.is_empty() {
                            e.notes.push(format!("No encoder of a graphics card works: {}", why.join(", ")));
                        }
                        return Ok(e);
                    }
                    Err(e) if last || kind == Kind::X264 => why.push(format!("{} ({e})", kind.name())),
                    Err(e) if there && second => crate::log::note(format!("{} does not take pictures from its own card: {e}", kind.name())),
                    Err(_) => {}
                }
                if kind == Kind::X264 {
                    break;
                }
            }
        }
        Err(Error::other(format!("no H.264 encoder works: {}", why.join(", "))))
    }

    #[allow(clippy::too_many_arguments)]
    fn open(kind: &Kind, device: Option<&Device>, second: bool, w: u32, h: u32, fps: u32, rc: RateControl, gop_frames: u32) -> Result<Self> {
        let mut c = av::Coder::encoder(match kind {
            Kind::Nvenc => "h264_nvenc",
            Kind::Vaapi(_) => "h264_vaapi",
            Kind::X264 => "libx264",
        })?;
        (c.width, c.height) = (w as i32, h as i32);
        // The time of a frame is its number.
        c.time_base = ff::AVRational { num: 1, den: fps as i32 };
        c.framerate = ff::AVRational { num: fps as i32, den: 1 };
        c.sample_aspect_ratio = ff::AVRational { num: 1, den: 1 };
        c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_NV12;
        c.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
        c.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
        c.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
        c.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        c.profile = ff::AV_PROFILE_H264_HIGH;
        // The keyframes come on request, so the encoder makes none by itself (only each 10 minutes).
        c.gop_size = (gop_frames * 300) as i32;
        c.max_b_frames = 0;
        c.refs = if *kind == Kind::Nvenc && second { 0 } else { 1 };
        let (mean, peak) = match rc {
            RateControl::PeakVbr(mean, peak) => (mean, peak),
            RateControl::Vbr(mean) => (mean, mean * 2),
            RateControl::QualityMax(_, peak) => (peak, peak),
            RateControl::Quality(_) => (0, 0),
        };
        // The quality from 1 to 100 as the number that the encoders use: 51 is bad, 0 is without loss.
        let quant = |q: u32| (40 - q.clamp(1, 100) * 24 / 100).to_string();
        let mut o: Vec<(&str, String)> = vec![];
        let mut on_card = None;
        if peak > 0 {
            (c.bit_rate, c.rc_max_rate, c.rc_buffer_size) = (mean as i64, peak as i64, peak as i32);
        }
        match kind {
            Kind::Nvenc => {
                o.extend([("preset", "p4"), ("tune", "hq"), ("rc", "vbr"), ("zerolatency", "1"), ("delay", "0"), ("forced-idr", "1")].map(|(k, v)| (k, v.to_string())));
                if let RateControl::Quality(q) | RateControl::QualityMax(q, _) = rc {
                    c.bit_rate = 0;
                    o.push(("cq", quant(q)));
                }
            }
            Kind::Vaapi(card) => {
                let pool = av::Buffer::pool(&av::Buffer::card(card)?, w, h, 0)?;
                c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
                c.hw_frames_ctx = pool.share();
                on_card = Some(pool);
                // With a depth of 1 each frame comes out at once. A still screen gives no next frame that would push it out.
                o.push(("async_depth", "1".into()));
                if second {
                    o.push(("low_power", "1".into()));
                }
                if let RateControl::Quality(q) = rc {
                    o.extend([("rc_mode", "CQP".into()), ("qp", quant(q))]);
                }
            }
            Kind::X264 => {
                // The quality for this bitrate (see `recorder::bitrate_for`). The mean is the limit here: it is also the limit
                // of the RAM for the replay.
                let q = match rc {
                    RateControl::Quality(q) | RateControl::QualityMax(q, _) => q,
                    _ => ((mean as f64 / (w as f64 * h as f64 * fps as f64) / 0.2).sqrt() * 100.0) as u32,
                };
                if mean > 0 {
                    (c.bit_rate, c.rc_max_rate, c.rc_buffer_size) = (0, mean as i64, mean as i32 * 2);
                }
                c.thread_count = std::thread::available_parallelism().map_or(2, |n| (n.get() as i32 / 2).clamp(1, 8));
                o.extend([("preset", "veryfast"), ("tune", "zerolatency"), ("forced-idr", "1"), ("x264-params", "scenecut=0")].map(|(k, v)| (k, v.to_string())));
                o.push(("crf", quant(q)));
            }
        }
        let there = match device {
            Some(Device::Cuda(x)) => {
                let pool = av::Buffer::pool(&x.device, w, h, 0)?;
                c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_CUDA;
                c.hw_frames_ctx = pool.share();
                Some(pool)
            }
            // The surfaces of the encoder itself. Then there is nothing to copy.
            Some(Device::Render(_)) => on_card.take(),
            None => None,
        };
        let refused = c.open(&o)?;
        crate::stamp("encoder opened and set");
        let sample = || match &there {
            Some(pool) => av::Frame::on_card(pool),
            None => av::Frame::nv12(w, h),
        }.map(Rc::new);
        Ok(Encoder {
            coder: c,
            packet: av::Packet::new()?,
            on_card,
            samples: [sample()?, sample()?],
            there: device.map(|d| if matches!(d, Device::Cuda(_)) { Place::Cuda } else { Place::Surface(std::ptr::null_mut()) }),
            last: None,
            pending: 0,
            frame_time: 10_000_000 / fps as i64,
            can_force: true,
            name: kind.name() + if there.is_some() { ", straight from the card" } else { "" },
            notes: refused.iter().map(|o| format!("encoder does not know {o}")).collect(),
        })
    }

    /// Get a free input frame, and the place of its pixels.
    pub fn alloc_frame(&mut self, _sink: &mut dyn FnMut(&[u8], i64)) -> Result<(Sample, Picture)> {
        let used = self.last.as_ref().is_some_and(|l| Rc::ptr_eq(l, &self.samples[0]));
        let f = self.samples[used as usize].clone();
        let at = match self.there {
            Some(Place::Surface(_)) => Place::Surface(f.surface()),
            a => a.unwrap_or(Place::Ram),
        };
        let p = Picture { y: f.data[0], uv: f.data[1], strides: (f.linesize[0] as usize, f.linesize[1] as usize), w: f.width as usize, h: f.height as usize, at };
        Ok((f, p))
    }

    /// Give one frame to the encoder. Finished frames go to `sink(data, time)`.
    pub fn encode(&mut self, sample: &Sample, index: u64, keyframe: bool, sink: &mut dyn FnMut(&[u8], i64)) -> Result<()> {
        let kind = if keyframe { ff::AVPictureType::AV_PICTURE_TYPE_I } else { ff::AVPictureType::AV_PICTURE_TYPE_NONE };
        match &self.on_card {
            Some(pool) => {
                let mut f = av::Frame::on_card(pool)?;
                f.copy(sample)?;
                (f.pts, f.pict_type) = (index as i64, kind);
                self.coder.send(Some(&f))?;
            }
            None => {
                sample.mark(index as i64, kind);
                self.coder.send(Some(sample))?;
            }
        }
        self.pending += 1;
        self.last = Some(sample.clone());
        self.poll(sink)
    }

    /// True when all frames came out of the encoder.
    pub fn idle(&self) -> bool {
        self.pending == 0
    }

    /// Encode the newest picture one more time, as a keyframe with the number `index`.
    /// Only when the encoder is idle. Returns false when that is not possible.
    pub fn keyframe_again(&mut self, index: u64, sink: &mut dyn FnMut(&[u8], i64)) -> Result<bool> {
        if !self.can_force || self.pending != 0 {
            return Ok(false);
        }
        let Some(sample) = self.last.clone() else { return Ok(false) };
        self.encode(&sample, index, true, sink)?;
        Ok(true)
    }

    /// Take finished frames out of the encoder. Never waits.
    pub fn poll(&mut self, sink: &mut dyn FnMut(&[u8], i64)) -> Result<()> {
        while self.pending > 0 && self.coder.receive(&mut self.packet)? {
            self.pending -= 1;
            sink(self.packet.bytes(), self.packet.pts * self.frame_time);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{h264, mp4};

    #[test]
    fn order_of_the_encoders() {
        let cards = || vec!["/dev/dri/renderD128".to_string(), "/dev/dri/renderD129".into()];
        let of = |want| Kind::list(want, cards()).iter().map(|k| k.name()).collect::<Vec<_>>().join(" ");
        assert_eq!(of(""), "NVENC VA-API (/dev/dri/renderD128) VA-API (/dev/dri/renderD129) x264 (on the processor)");
        assert_eq!(of("vaapi"), "VA-API (/dev/dri/renderD128) VA-API (/dev/dri/renderD129)");
        assert_eq!(of("vaapi:/dev/dri/renderD129"), "VA-API (/dev/dri/renderD129)");
        assert_eq!(of("x264"), "x264 (on the processor)");
        assert_eq!(of("nvenc"), "NVENC");
        assert_eq!(of("nonsense"), "");
    }

    /// A picture with noise in a moving square, on a soft background.
    fn draw(p: &Picture, n: usize) {
        let mut r = n as u32 * 7919 + 1;
        for y in 0..p.h {
            for x in 0..p.w {
                r = r.wrapping_mul(1664525).wrapping_add(1013904223);
                let inside = (x + p.w - n * 5 % p.w) % p.w < 60 && (60..120).contains(&y);
                unsafe { *p.y.add(y * p.strides.0 + x) = if inside { 40 + (r >> 26) as u8 } else { (40 + (x + y) / 4) as u8 } };
                if y % 2 == 0 {
                    unsafe { *p.uv.add(y / 2 * p.strides.1 + x) = if inside { 90 } else { 128 + (x / 16 % 8) as u8 } };
                }
            }
        }
    }

    /// Encodes with each encoder that this PC has, the way the recorder does it, and decodes the result again:
    /// one frame out for each frame in, keyframes only on request, and the repeat frames show exactly the frame before.
    #[test]
    fn repeat_frames_with_a_real_encoder() {
        crate::av::quiet();
        let want = std::env::var("OPENCLIP_ENCODER").unwrap_or_default();
        let mut worked = 0;
        for kind in Kind::list(&want, av::cards()) {
            let open = |second| Encoder::open(&kind, None, second, 640, 360, 60, RateControl::PeakVbr(3_000_000, 4_500_000), 120);
            let mut enc = match open(false).or_else(|_| open(true)) {
                Ok(e) => e,
                Err(e) => {
                    println!("{}: {e}", kind.name());
                    continue;
                }
            };
            worked += 1;
            assert!(enc.notes.is_empty(), "{:?}", enc.notes);
            let (mut sps, mut pps, mut frames) = (vec![], vec![], vec![]);
            let mut sink = |data: &[u8], time: i64| {
                let mut v = vec![];
                let key = mp4::annexb_to_avcc(data, &mut v, &mut sps, &mut pps);
                frames.push(mp4::Frame { data: v[..].into(), key, index: ((time + 83_333) / 166_666) as u64 });
            };
            // The screen changes at these frame numbers only. At 70 there is a keyframe of the still picture.
            let changes = [0u64, 1, 2, 3, 10, 11, 12, 40, 41, 80, 81, 82, 83];
            for &n in &changes {
                if n == 80 {
                    assert!(enc.keyframe_again(70, &mut sink).unwrap());
                }
                let (sample, picture) = enc.alloc_frame(&mut sink).unwrap();
                draw(&picture, n as usize);
                enc.encode(&sample, n, n == 0, &mut sink).unwrap();
                assert!(enc.idle(), "a frame stays in the encoder");
            }
            drop(sink);
            assert_eq!(frames.iter().map(|f| f.index).collect::<Vec<_>>(), [0, 1, 2, 3, 10, 11, 12, 40, 41, 70, 80, 81, 82, 83]);
            assert_eq!(frames.iter().filter(|f| f.key).map(|f| f.index).collect::<Vec<_>>(), [0, 70]);
            let info = h264::StreamInfo::parse(&sps, &pps).expect("no repeat frames for this stream");
            let all = h264::fill(frames, 0, 90, Some(&info));
            assert_eq!(all.len(), 90);
            let mut dec = av::Coder::decoder(ff::AVCodecID::AV_CODEC_ID_H264).unwrap();
            dec.open(&[]).unwrap();
            let mut f = av::Frame::new().unwrap();
            let mut seen: Vec<Vec<u8>> = vec![];
            for x in &all {
                let mut d = vec![];
                if x.key {
                    for s in [&sps, &pps, &info.pps] {
                        d.extend([0, 0, 0, 1]);
                        d.extend_from_slice(s);
                    }
                }
                let bytes = x.data.read().unwrap();
                let mut at = 0;
                while at < bytes.len() {
                    let n = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
                    d.extend([0, 0, 0, 1]);
                    d.extend_from_slice(&bytes[at + 4..at + 4 + n]);
                    at += 4 + n;
                }
                dec.send_packet(Some(&av::Packet::of(&d).unwrap())).unwrap();
                while dec.receive_frame(&mut f).unwrap() {
                    seen.push(luma(&f));
                }
            }
            dec.send_packet(None).unwrap();
            while dec.receive_frame(&mut f).unwrap() {
                seen.push(luma(&f));
            }
            assert_eq!(seen.len(), 90, "{}", kind.name());
            let mut wrong = vec![];
            for n in 1..90u64 {
                let new = changes.contains(&n) || n == 70;
                let same = seen[n as usize] == seen[n as usize - 1];
                if !new && !same || new && n != 70 && same {
                    wrong.push(n);
                }
            }
            assert!(wrong.is_empty(), "{}: frames {wrong:?}", kind.name());
            // The picture is the one that went in. After the frames with new numbers this shows that nothing broke.
            let mut own = vec![0u8; 640 * 540];
            draw(&Picture { y: own.as_mut_ptr(), uv: unsafe { own.as_mut_ptr().add(640 * 360) }, strides: (640, 640), w: 640, h: 360, at: Place::Ram }, 83);
            let e: f64 = seen[89].iter().zip(&own).map(|(a, b)| (*a as f64 - *b as f64).powi(2)).sum::<f64>() / (640.0 * 360.0);
            println!("{}: works with repeat frames, mean error {:.1}", kind.name(), e.sqrt());
            assert!(e.sqrt() < 6.0);
        }
        assert!(worked > 0, "no encoder works");
    }

    fn luma(f: &av::Frame) -> Vec<u8> {
        (0..f.height as usize).flat_map(|y| unsafe { std::slice::from_raw_parts(f.data[0].add(y * f.linesize[0] as usize), f.width as usize) }.to_vec()).collect()
    }
}
