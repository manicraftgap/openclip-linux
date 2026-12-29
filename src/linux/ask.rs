//! The ways from one of the two programs to the other, to the command line, and to Hyprland.
//!
//! A question goes over a socket and is one line. The answer is "ok" or "error" in the first line, then text. The recorder
//! has such a socket (ipc.rs), and the window has one too: a second start brings the first window to the front.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub fn socket() -> PathBuf {
    crate::os::runtime_file("openclip.sock")
}

/// None: no recorder runs. `most` = the longest time to wait for the answer: some answers come when a clip is on the disk.
pub fn ask(question: &str, most: Option<Duration>) -> Option<Result<String, String>> {
    ask_at(&socket(), question, most)
}

pub fn ask_at(socket: &Path, question: &str, most: Option<Duration>) -> Option<Result<String, String>> {
    let mut s = UnixStream::connect(socket).ok()?;
    let _ = s.set_read_timeout(most);
    let mut t = String::new();
    let r = s.write_all(format!("{question}\n").as_bytes()).and_then(|_| s.read_to_string(&mut t));
    let (head, text) = t.split_once('\n').unwrap_or((&t, ""));
    if r.is_err() || head != "ok" {
        return Some(Err(if text.is_empty() { "the recorder ended".into() } else { text.trim_end().into() }));
    }
    Some(Ok(text.into()))
}

/// Ask Hyprland over its own socket. None: this is another desktop.
pub fn hyprland(question: &str) -> Option<String> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("hypr").join(std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?);
    let mut s = UnixStream::connect(dir.join(".socket.sock")).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
    s.write_all(question.as_bytes()).ok()?;
    let mut t = vec![];
    s.read_to_end(&mut t).ok()?;
    Some(String::from_utf8_lossy(&t).into_owned())
}

/// The other one of the two programs: next to this one, or somewhere in `PATH`, or where the variable says.
///
/// "Next to" has two meanings. A package of Nix has links to both programs in one folder, and each program is in a folder of
/// its own. `argv[0]` has the first one, also behind the small scripts that Nix makes.
pub fn find(name: &str, var: &str) -> Option<PathBuf> {
    let called = std::env::args_os().next().map(PathBuf::from).filter(|p| p.components().count() > 1).and_then(|p| std::path::absolute(p).ok());
    let near = called.into_iter().chain(std::env::current_exe().ok()).map(|p| p.with_file_name(name));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path: Vec<PathBuf> = std::env::split_paths(&path).map(|d| d.join(name)).collect();
    near.chain(path).chain(std::env::var_os(var).map(PathBuf::from)).find(|p| p.is_file())
}

/// Start a program that stays when this one ends.
pub fn start(c: &mut Command) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut child = with_signals(c).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn()?;
    // It can end before this one, and somebody must take its result.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The recorder holds the signals for its end back (`app::hold_signals`), and a new program would take that over: nobody could
/// end it with `kill` then.
pub fn with_signals(c: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt;
    // Safe: both functions may run between `fork` and `exec`.
    unsafe {
        c.pre_exec(|| {
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            Ok(())
        })
    }
}
