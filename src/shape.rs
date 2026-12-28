//! The size of the picture in a clip. This was in capture.rs before.

/// The largest place with the shape of `src` in the middle of `out`. A difference of some pixels is no other shape.
pub fn fit(src: (u32, u32), out: (u32, u32)) -> (u32, u32, u32, u32) {
    let (w, h) = (src.0 as u64 * out.1 as u64, src.1 as u64 * out.0 as u64);
    if w.abs_diff(h) * 100 < w.max(h) {
        return (0, 0, out.0, out.1);
    }
    // Wider than the picture: bars above and below.
    let size = if w > h { (out.0, (h / src.0 as u64) as u32 & !1) } else { ((w / src.1 as u64) as u32 & !1, out.1) };
    ((out.0 - size.0) / 2 & !1, (out.1 - size.1) / 2 & !1, size.0.max(2), size.1.max(2))
}

/// The size of the recording for a screen. `height` = the wish of the user, 0 = as large as the screen.
/// A smaller picture has the same shape: the GPU scales it. The H.264 encoders of graphics cards take no side
/// with more than 4096 pixels.
pub fn out_size(w: u32, h: u32, height: u32) -> (u32, u32) {
    let mut s = (w, h);
    if height >= 144 && height < h {
        s = (w * height / h, height);
    }
    let long = s.0.max(s.1);
    if long > 4096 {
        s = (s.0 * 4096 / long, s.1 * 4096 / long);
    }
    (s.0 & !1, s.1 & !1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(out_size(1920, 1080, 0), (1920, 1080));
        assert_eq!(out_size(3840, 2160, 1080), (1920, 1080));
        assert_eq!(out_size(1366, 768, 1080), (1366, 768));
        // Very wide screens, and one that stands.
        assert_eq!(out_size(5120, 1440, 0), (4096, 1152));
        assert_eq!(out_size(5120, 1440, 1080), (3840, 1080));
        assert_eq!(out_size(7680, 2160, 1440), (4096, 1152));
        assert_eq!(out_size(2880, 5120, 0), (2304, 4096));
    }

    #[test]
    fn other_shapes_get_bars() {
        let hd = (1920, 1080);
        assert_eq!(fit(hd, hd), (0, 0, 1920, 1080));
        assert_eq!(fit((2560, 1440), hd), (0, 0, 1920, 1080));
        // 1366 x 768 is 16:9 but for one pixel.
        assert_eq!(fit((1366, 768), hd), (0, 0, 1920, 1080));
        assert_eq!(fit((3440, 1440), hd), (0, 138, 1920, 802));
        assert_eq!(fit((1080, 1920), hd), (656, 0, 606, 1080));
        assert_eq!(fit(hd, (3440, 1440)), (440, 0, 2560, 1440));
        for src in [(1080, 1920), (3440, 1440), (5120, 1440), (1280, 1024), (800, 1280)] {
            for out in [hd, (2560, 1440), (1080, 1920), (3440, 1440)] {
                let (x, y, w, h) = fit(src, out);
                assert!(x + w <= out.0 && y + h <= out.1 && (x | y | w | h) & 1 == 0, "{src:?} in {out:?}");
            }
        }
    }
}
