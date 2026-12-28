//! The command line talks to the recorder: `openclip --save`. A key binding of Hyprland can start this, so OpenClip reads no
//! keyboard and needs no rights for it.
//!
//! The way is a socket in `$XDG_RUNTIME_DIR`, that only this user can open. The question is one line. The answer is "ok" or
//! "error" in the first line, then text. A question can wait: `--save` ends when the clip is on the disk.

use crate::app::WM_APP_ASKED;
use crate::ask::socket;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const HELP: &str = "\
OpenClip records your screen all the time and saves the last seconds when you want.

  openclip                start the recorder
  openclip --paused       start it, but do not record yet
  openclip --save [N]     save the last N seconds and print the name of the file.
                          Without N: `clip_seconds` in openclip.ini
  openclip --record       start a recording from start to stop, or stop it. Also: --record start, --record stop
  openclip --pause        pause the replay, or let it go on. Also: --pause on, --pause off
  openclip --pick         choose another screen or window
  openclip --status       print the state, one value in each line
  openclip --folder       open the folder with the clips
  openclip --reload       read openclip.ini again
  openclip --quit         end the recorder
  openclip --devices      print the sound devices, for `sound_device` and `mic_device`
  openclip --test [N]     record for N seconds, save a clip and print what happened. No recorder may run
  openclip --version

Keys in Hyprland, in hyprland.lua (from version 0.55):
  hl.bind(\"F8\", hl.dsp.exec_cmd(\"openclip --save\"))
  hl.bind(\"CTRL + F8\", hl.dsp.exec_cmd(\"openclip --record\"))
The same in the old hyprland.conf (up to version 0.56):
  bind = , F8, exec, openclip --save
  bind = CTRL, F8, exec, openclip --record
";

// ---------------------------------------------------------------- the command line

/// The question in these arguments. None: start the recorder. Err: these arguments are wrong.
fn question(args: &[String]) -> Result<Option<String>, String> {
    let Some(first) = args.first() else { return Ok(None) };
    let (name, value) = match first.split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (first.as_str(), args.get(1).map(|a| a.as_str())),
    };
    if args.len() > if first.contains('=') { 1 } else { 2 } {
        return Err(format!("too many arguments after {name}"));
    }
    let word = |all: &[&str]| match value {
        None => Ok(Some(name[2..].to_string())),
        Some(v) if all.contains(&v) => Ok(Some(format!("{} {v}", &name[2..]))),
        Some(v) => Err(format!("{name} does not know {v}")),
    };
    match name {
        "--again" | "--paused" | "--tidy" => Ok(None),
        "--save" => match value {
            None => word(&[]),
            // The same forms as in the settings of the window: "90", "1:30" and "2 min".
            Some(v) => crate::settings::parse_length(v).map(|n| Some(format!("save {n}"))).ok_or(format!("{v} is no length")),
        },
        "--record" => word(&["start", "stop"]),
        "--pause" => word(&["on", "off"]),
        "--pick" | "--status" | "--folder" | "--reload" | "--quit" => word(&[]),
        _ => Err(format!("unknown argument {first}")),
    }
}

/// Handle the arguments, when they are not for the recorder itself. Returns the exit code: 1 = it did not work, 2 = wrong
/// arguments.
pub fn client(args: &[String]) -> Option<i32> {
    match args.first().map(|a| a.as_str()) {
        Some("--help" | "-h") => {
            print!("{HELP}");
            return Some(0);
        }
        Some("--version" | "-V") => {
            println!("openclip {}", crate::update::VERSION);
            return Some(0);
        }
        Some("--devices") => {
            pipewire::init();
            for (title, mic) in [("sound_device", false), ("mic_device", true)] {
                crate::audio::devices(mic).iter().for_each(|(id, name)| println!("{title}={id}    {name}"));
            }
            return Some(0);
        }
        _ => {}
    }
    let q = match question(args) {
        Ok(None) => return None,
        Ok(Some(q)) => q,
        Err(e) => {
            eprintln!("openclip: {e}\n\n{HELP}");
            return Some(2);
        }
    };
    let text = match crate::ask::ask(&q, None) {
        Some(Ok(t)) => t,
        Some(Err(e)) => {
            eprintln!("openclip: {e}");
            return Some(1);
        }
        None => {
            eprintln!("openclip: the recorder does not run. Start it with `openclip`");
            return Some(1);
        }
    };
    // The reader of a pipe can be gone. This is no reason for a panic.
    let _ = std::io::stdout().write_all(text.as_bytes());
    Some(0)
}

// ---------------------------------------------------------------- the recorder

/// Somebody who waits for an answer.
pub struct Asker(UnixStream, Instant);

impl Asker {
    /// Answer, and close the connection.
    pub fn answer(mut self, r: Result<String, String>) {
        let (head, text) = match r {
            Ok(t) => ("ok", t),
            Err(t) => ("error", t),
        };
        let end = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
        // They can be gone.
        let _ = self.0.set_write_timeout(Some(Duration::from_millis(500)));
        let _ = self.0.write_all(format!("{head}\n{text}{end}").as_bytes());
    }

    pub fn waits(&self) -> Duration {
        self.1.elapsed()
    }
}

/// The questions that the program did not see yet. One `WM_APP_ASKED` comes for each.
pub static ASKED: Mutex<VecDeque<(String, Asker)>> = Mutex::new(VecDeque::new());

/// The mark that this recorder runs: the lock and the socket.
pub struct Only {
    _lock: std::fs::File,
}

impl Drop for Only {
    fn drop(&mut self) {
        // First the socket: a new recorder sees then that this one ends, and waits for the lock.
        let _ = std::fs::remove_file(socket());
    }
}

/// Open the socket. None: another recorder runs. After `--quit` the old one can need some time to end, and this waits then.
pub fn serve(most: Duration) -> std::io::Result<Option<Only>> {
    let t = Instant::now();
    let path = crate::os::runtime_file("openclip.lock");
    let lock = loop {
        // The file stays there. A new one at the same place would be another lock.
        match crate::os::lock_file(&path) {
            Ok(f) => break f,
            Err(e) if !crate::os::is_in_use(&e) => return Err(e),
            Err(_) if UnixStream::connect(socket()).is_ok() || t.elapsed() > most => return Ok(None),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let _ = std::fs::remove_file(socket());
    let l = UnixListener::bind(socket())?;
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            // One after another: a question is some bytes, and they come at once.
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            let mut q = String::new();
            if BufReader::new((&s).take(1000)).read_line(&mut q).is_ok_and(|n| n > 0) {
                ASKED.lock().unwrap().push_back((q.trim().to_string(), Asker(s, Instant::now())));
                crate::os::post(1, WM_APP_ASKED, 0);
            }
        }
    });
    Ok(Some(Only { _lock: lock }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let of = |a: &str| question(&a.split_whitespace().map(String::from).collect::<Vec<_>>());
        let ok = |q: &str| Ok(Some(q.to_string()));
        assert_eq!(of(""), Ok(None));
        assert_eq!(of("--again"), Ok(None));
        assert_eq!(of("--save"), ok("save"));
        assert_eq!(of("--save 60"), ok("save 60"));
        assert_eq!(of("--save=1:30"), ok("save 90"));
        assert_eq!(of("--save 2min"), ok("save 120"));
        assert_eq!(of("--record"), ok("record"));
        assert_eq!(of("--record stop"), ok("record stop"));
        assert_eq!(of("--pause on"), ok("pause on"));
        assert_eq!(of("--status"), ok("status"));
        for wrong in ["--save x", "--record now", "--pause 1 2", "--quit now", "--nonsense", "save"] {
            assert!(of(wrong).is_err(), "{wrong}");
        }
    }

    /// The whole way of a question, and a second recorder that finds the first one.
    #[test]
    fn questions_and_answers() {
        // The other tests do not post, so the messages are for this one.
        let mail = crate::os::mailbox();
        let only = serve(Duration::ZERO).unwrap().unwrap();
        assert!(serve(Duration::ZERO).unwrap().is_none());
        let t = std::thread::spawn(|| {
            let ask = |q: &str| {
                let mut s = UnixStream::connect(socket()).unwrap();
                s.write_all(format!("{q}\n").as_bytes()).unwrap();
                let mut t = String::new();
                s.read_to_string(&mut t).unwrap();
                t
            };
            [ask("save 60"), ask("status")]
        });
        for r in [Ok("/a/b.mp4".to_string()), Err("no\nclip".to_string())] {
            assert_eq!(mail.recv_timeout(Duration::from_secs(5)).unwrap().0, WM_APP_ASKED);
            let (q, a) = ASKED.lock().unwrap().pop_front().unwrap();
            assert_eq!(q, if r.is_ok() { "save 60" } else { "status" });
            a.answer(r);
        }
        assert_eq!(t.join().unwrap(), ["ok\n/a/b.mp4\n", "error\nno\nclip\n"]);
        drop(only);
        assert!(!socket().exists());
        assert!(serve(Duration::ZERO).unwrap().is_some());
    }
}
