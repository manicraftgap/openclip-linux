//! OpenClip does not update itself on Linux: the program is a file of the package manager, and nobody can write to
//! `/nix/store`. `nix flake update` brings a new version. But the recorder from before goes on after that, and the window has a
//! button to start the new one: here `New` means this.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the window knows about a new version.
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
        match self {
            State::New(v) | State::Loading(v, _) => Some(v),
            _ => None,
        }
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
/// End the old recorder. The window starts the new one then.
pub fn install(_: &str, _: &dyn Fn(f32)) -> bool {
    use std::time::Duration;
    let _ = crate::ask::ask("quit", Some(Duration::from_secs(10)));
    let t = std::time::Instant::now();
    while std::os::unix::net::UnixStream::connect(crate::ask::socket()).is_ok() {
        if t.elapsed().as_secs() > 10 {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}
