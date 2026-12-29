//! The size and the bitrates of a copy for Discord. share.rs makes the copy, on each system with its own encoders.

/// The limits of Discord in MB: free now, free before, Nitro Basic, Nitro.
pub const LIMITS: [(u32, &str); 4] = [(10, "10 MB"), (20, "20 MB"), (50, "50 MB"), (500, "500 MB")];

/// How the small file looks. Bitrates in bit/s.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Plan {
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub video: u32,
    /// 0 = the sound stays as it is.
    pub audio: u32,
}

/// The bits per second that a clip with this length can have.
fn bits(len: f64, bytes: f64) -> f64 {
    // The index needs about 1 %, and the encoder does not hit its target exactly. Too large means one more encode.
    bytes * 8.0 * 0.92 / len.max(0.5)
}

/// Is a clip with this length still worth a look inside the limit? 20 MB are enough for 12 minutes.
pub fn fits(len: f64, mb: u32) -> bool {
    bits(len, mb as f64 * 1e6) > 196_000.0
}

/// The best size and frame rate for this many bits. A sharp small picture is better than a large one with blocks.
/// `most` = more bits than that do not help.
pub fn plan(w: u32, h: u32, fps: f64, len: f64, bytes: f64, most: f64) -> Plan {
    let all = bits(len, bytes);
    let audio = if all < 1_000_000.0 { 96_000 } else { 0 };
    let video = all - if audio > 0 { audio } else { crate::audio::AAC_BITRATE } as f64;
    let video = video.clamp(100_000.0, 60_000_000.0);
    let fps = fps.round().max(1.0) as u32;
    // The H.264 encoders of graphics cards take no side with more than 4096 pixels.
    let long = w.max(h).max(4096);
    let (w, h) = (w * 4096 / long, h * 4096 / long);
    // Bits for each pixel. Below that, games show blocks.
    let fits = |h2: u32, f: u32| video / (w as f64 * h2 as f64 / h as f64 * h2 as f64 * f as f64) >= 0.055;
    let steps = [(h, 60), (1080, 60), (720, 60), (720, 30), (540, 30), (480, 30), (360, 30), (270, 30)];
    let (h2, f) = steps.into_iter().map(|(x, f)| (x.min(h), f.min(fps))).find(|(x, f)| fits(*x, *f)).unwrap_or((270.min(h), 30.min(fps)));
    let even = |x: f64| ((x / 2.0).round() as u32 * 2).max(2);
    Plan { w: even(w as f64 * h2 as f64 / h as f64), h: even(h2 as f64), fps: f, video: video.min(most) as u32, audio }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans() {
        let p = |len, mb: f64| plan(1920, 1080, 60.0, len, mb * 1e6, 1e9);
        for (len, mb) in [(15.0, 20.0), (30.0, 20.0), (60.0, 20.0), (120.0, 20.0), (300.0, 20.0), (600.0, 20.0), (30.0, 500.0)] {
            println!("{len} s in {mb} MB: {:?}", p(len, mb));
        }
        assert_eq!((p(15.0, 20.0).h, p(15.0, 20.0).fps), (1080, 60));
        assert_eq!((p(30.0, 20.0).h, p(30.0, 20.0).fps), (720, 60));
        assert_eq!((p(60.0, 20.0).h, p(60.0, 20.0).fps), (720, 30));
        let q = plan(7680, 2160, 60.0, 5.0, 5e8, 1e9);
        assert_eq!((q.w, q.h), (4096, 1152));
        // Never larger than the clip itself, and always even.
        let q = plan(853, 480, 30.0, 5.0, 2e7, 1e9);
        assert_eq!((q.w, q.h, q.fps), (854, 480, 30));
        assert!(fits(600.0, 20) && fits(300.0, 10) && !fits(900.0, 10));
    }
}
