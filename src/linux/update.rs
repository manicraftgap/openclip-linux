//! OpenClip does not update itself on Linux: the program is a file of the package manager, and nobody can write to
//! `/nix/store`. `nix flake update` brings a new version.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the window for Windows knows about a new version. Here it is always `Unknown`, and the window shows nothing of this.
#[allow(dead_code)]
#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Unknown,
    Asking,
    Newest,
    Failed,
    New(String),
    Loading(String, f32),
}

#[allow(dead_code)]
impl State {
    pub fn version(&self) -> Option<&str> {
        None
    }
}

/// Load a page with `curl`. This program itself does not speak HTTPS: only the Discord status needs it, for the picture of a game.
#[allow(dead_code)]
pub fn load(url: &str) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind};
    let mut c = std::process::Command::new("curl");
    c.args(["--silent", "--fail", "--location", "--proto", "=https", "--compressed", "--max-time", "60", "--max-filesize", "100M", "--", url]);
    let o = crate::ask::with_signals(&mut c).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output()?;
    if o.status.success() && !o.stdout.is_empty() { Ok(o.stdout) } else { Err(Error::new(ErrorKind::Other, "no answer")) }
}

#[allow(dead_code)]
pub fn look() -> State {
    State::Unknown
}

#[allow(dead_code)]
pub fn install(_: &str, _: &dyn Fn(f32)) -> bool {
    false
}
