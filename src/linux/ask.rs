//! A question to the recorder over its socket. The command line (ipc.rs) and the window (shell.rs) use it.
//! The question is one line. The answer is "ok" or "error" in the first line, then text.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

pub fn socket() -> std::path::PathBuf {
    crate::os::runtime_file("openclip.sock")
}

/// None: no recorder runs. `most` = the longest time to wait for the answer: some answers come when a clip is on the disk.
pub fn ask(question: &str, most: Option<Duration>) -> Option<Result<String, String>> {
    let mut s = UnixStream::connect(socket()).ok()?;
    let _ = s.set_read_timeout(most);
    let mut t = String::new();
    let r = s.write_all(format!("{question}\n").as_bytes()).and_then(|_| s.read_to_string(&mut t));
    let (head, text) = t.split_once('\n').unwrap_or((&t, ""));
    if r.is_err() || head != "ok" {
        return Some(Err(if text.is_empty() { "the recorder ended".into() } else { text.trim_end().into() }));
    }
    Some(Ok(text.into()))
}
