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

/// After an update of the system the recorder from before still runs, until the user logs out: `nixos-rebuild` does not end it.
/// It works, but it has none of the news. True: such a recorder has the socket.
// Only the window needs it.
#[allow(dead_code)]
pub fn recorder_is_old() -> bool {
    let Some(runs) = UnixStream::connect(socket()).ok().and_then(|s| owner(&s)).and_then(|pid| std::fs::read_link(format!("/proc/{pid}/exe")).ok()) else { return false };
    is_old(&runs, find("openclip", "").as_deref().and_then(program_of).as_deref())
}

/// The process at the other end.
fn owner(s: &UnixStream) -> Option<i32> {
    use std::os::fd::AsRawFd;
    let mut c = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut n = size_of::<libc::ucred>() as libc::socklen_t;
    // Safe: the place is large enough for the answer.
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut c as *mut _ as *mut _, &mut n) };
    (r == 0 && c.pid > 0).then_some(c.pid)
}

/// The real program behind a small script of Nix: that is next to it as ".openclip-wrapped", and can be a link itself.
fn program_of(p: &Path) -> Option<PathBuf> {
    let p = p.canonicalize().ok()?;
    let real = p.with_file_name(format!(".{}-wrapped", p.file_name()?.to_str()?));
    Some(real.canonicalize().unwrap_or(p))
}

fn is_old(runs: &Path, new: Option<&Path>) -> bool {
    // The file is gone or another one: cargo built it again.
    if runs.to_string_lossy().ends_with(" (deleted)") {
        return true;
    }
    // In the store each version has a folder of its own. Elsewhere two different files say nothing.
    new.is_some_and(|new| new != runs && [new, runs].iter().all(|p| p.starts_with("/nix/store")))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_recorder() {
        let of = |runs: &str, new: &str| is_old(Path::new(runs), Some(Path::new(new)).filter(|n| !n.as_os_str().is_empty()));
        assert!(of("/nix/store/a-openclip-0.3.0/bin/.openclip-wrapped", "/nix/store/b-openclip-0.3.0/bin/.openclip-wrapped"));
        assert!(!of("/nix/store/a-openclip-0.3.0/bin/.openclip-wrapped", "/nix/store/a-openclip-0.3.0/bin/.openclip-wrapped"));
        assert!(of("/home/x/target/release/openclip (deleted)", "/home/x/target/release/openclip"));
        assert!(!of("/home/x/target/release/openclip", "/usr/bin/openclip") && !of("/nix/store/a/bin/openclip", ""));
        // A package that is only links to another one, as `symlinkJoin` makes it.
        let dir = std::env::temp_dir().join(format!("openclip-old-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("raw")).unwrap();
        std::fs::create_dir_all(dir.join("join")).unwrap();
        std::fs::write(dir.join("raw/openclip"), "").unwrap();
        std::fs::write(dir.join("join/openclip"), "").unwrap();
        std::os::unix::fs::symlink(dir.join("raw/openclip"), dir.join("join/.openclip-wrapped")).unwrap();
        std::os::unix::fs::symlink(dir.join("join/openclip"), dir.join("openclip")).unwrap();
        assert_eq!(program_of(&dir.join("openclip")), dir.join("raw/openclip").canonicalize().ok());
        std::fs::remove_dir_all(&dir).unwrap();
        let (a, _b) = UnixStream::pair().unwrap();
        assert_eq!(owner(&a), Some(std::process::id() as i32));
    }
}
