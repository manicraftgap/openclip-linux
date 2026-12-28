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

#[allow(dead_code)]
pub fn look() -> State {
    State::Unknown
}

#[allow(dead_code)]
pub fn install(_: &str, _: &dyn Fn(f32)) -> bool {
    false
}
