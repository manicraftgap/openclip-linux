//! Small copies for Discord. The rules for the size are in share.rs, and there the encoder of Windows is a part of them.
//! They come here with x264 and the encoder of the graphics card, after the cut.

use crate::cut::Sound;
use std::path::{Path, PathBuf};

pub const LIMITS: [(u32, &str); 4] = [(10, "10 MB"), (20, "20 MB"), (50, "50 MB"), (500, "500 MB")];

pub fn fits(_: f64, _: u32) -> bool {
    false
}

pub fn small(_: &Path, _: f64, _: f64, _: &Sound, _: u32, _: &dyn Fn(f32)) -> crate::os::Result<(PathBuf, bool)> {
    Err(std::io::ErrorKind::Unsupported.into())
}
