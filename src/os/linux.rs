//! Linux. The files are where the XDG rules want them: the program itself is in a folder that nobody can write, for
//! example `/nix/store`.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;

pub type Error = io::Error;
pub type Result<T> = io::Result<T>;

/// The numbers of the messages start here, as on Windows.
pub const WM_APP: u32 = 0x8000;

pub fn message(e: &Error) -> String {
    e.to_string()
}

/// The last error of a C function, for a result of -1.
fn check(r: i64) -> io::Result<i64> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

fn c_path(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

// ---------------------------------------------------------------- time

fn clock(id: libc::clockid_t) -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(id, &mut t) };
    t.tv_sec * 1_000_000_000 + t.tv_nsec
}

/// `CLOCK_MONOTONIC` in ns. PipeWire uses this clock for the picture and for the sound, so nothing must be converted.
pub fn now() -> i64 {
    clock(libc::CLOCK_MONOTONIC)
}

pub fn ticks_per_second() -> i64 {
    1_000_000_000
}

/// The local time, with the names of Windows: they are in the portable files and in the list of a recording.
#[allow(non_snake_case)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SYSTEMTIME {
    pub wYear: u16,
    pub wMonth: u16,
    pub wDayOfWeek: u16,
    pub wDay: u16,
    pub wHour: u16,
    pub wMinute: u16,
    pub wSecond: u16,
    pub wMilliseconds: u16,
}

pub fn local_time() -> SYSTEMTIME {
    time_of(std::time::SystemTime::now())
}

/// This moment in the time zone of the user.
pub fn time_of(t: std::time::SystemTime) -> SYSTEMTIME {
    let ns = t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64);
    let s = ns / 1_000_000_000;
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&s, &mut t) };
    SYSTEMTIME {
        wYear: (t.tm_year + 1900) as u16,
        wMonth: (t.tm_mon + 1) as u16,
        wDayOfWeek: t.tm_wday as u16,
        wDay: t.tm_mday as u16,
        wHour: t.tm_hour as u16,
        wMinute: t.tm_min as u16,
        wSecond: t.tm_sec as u16,
        wMilliseconds: (ns / 1_000_000 % 1000) as u16,
    }
}

/// Waits for less than one frame, and wakes at the right moment.
pub struct Timer;

impl Timer {
    pub fn new() -> Result<Timer> {
        Ok(Timer)
    }

    /// Wait until `now` gives `due`.
    pub fn until(&self, due: i64, _freq: i64) {
        let t = libc::timespec { tv_sec: due / 1_000_000_000, tv_nsec: due % 1_000_000_000 };
        // A signal ends the wait too early. A time in the past returns at once.
        while unsafe { libc::clock_nanosleep(libc::CLOCK_MONOTONIC, libc::TIMER_ABSTIME, &t, std::ptr::null_mut()) } == libc::EINTR {}
    }
}

/// What this thread used of the processor. For measurements. Linux counts the time and not the cycles.
pub fn thread_cycles() -> u64 {
    clock(libc::CLOCK_THREAD_CPUTIME_ID) as u64
}
pub const CYCLES: &str = "ns";

pub fn thread_id() -> u32 {
    unsafe { libc::gettid() as u32 }
}

/// Give the memory of the start back to the system.
pub fn trim_memory() {
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::malloc_trim(0);
    }
}

// ---------------------------------------------------------------- the recorder

/// Run `f` in a thread that can use the media functions. Nothing to do here.
pub fn media_thread(f: impl FnOnce()) {
    f()
}

pub fn start_media() {
    pipewire::init();
    crate::av::quiet();
    crate::stamp("PipeWire started");
}

/// The lock screen of Wayland is a picture as each other.
pub fn desktop_is_open() -> bool {
    true
}

/// The screen does not come back by itself.
pub fn screen_lost() -> Error {
    io::Error::other("the screen is gone")
}

static MAIL: Mutex<Option<Sender<(u32, usize)>>> = Mutex::new(None);

/// The messages of `post` arrive here: the kind and its value. Only the last receiver gets them.
pub fn mailbox() -> Receiver<(u32, usize)> {
    let (to, from) = channel();
    *MAIL.lock().unwrap() = Some(to);
    from
}

/// Send a message to the thread with the tray icon. `to`: 0 = there is none.
pub fn post(to: isize, what: u32, value: usize) -> bool {
    to != 0 && MAIL.lock().unwrap().as_ref().is_some_and(|m| m.send((what, value)).is_ok())
}

/// Ends the sleep of a thread that waits for PipeWire. The loop of that thread looks at `fd`.
pub struct Waker(std::sync::Arc<OwnedFd>);

impl Waker {
    pub fn new() -> Result<Waker> {
        let fd = check(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) } as i64)?;
        Ok(Waker(std::sync::Arc::new(unsafe { OwnedFd::from_raw_fd(fd as i32) })))
    }
    pub fn fd(&self) -> std::sync::Arc<OwnedFd> {
        self.0.clone()
    }
    pub fn wake(&self) {
        let one = 1u64;
        unsafe { libc::write(self.0.as_raw_fd(), &one as *const u64 as *const _, 8) };
    }
}

// ---------------------------------------------------------------- files

/// Give a file another name. It never replaces a file.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let (a, b) = (c_path(from)?, c_path(to)?);
    let r = check(unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE) });
    match r {
        Ok(_) => Ok(()),
        // Some file systems do not know this. A second name for the file also fails when the name is taken.
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) => match std::fs::hard_link(from, to) {
            Ok(()) => std::fs::remove_file(from),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
            // FAT has no second names. Nothing better is possible there.
            Err(_) if !to.exists() => std::fs::rename(from, to),
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    }
}

/// For files that nobody needs after a while: `~/.cache/openclip`. Not in `/tmp`: that is often in RAM.
pub fn cache_folder() -> PathBuf {
    let home = folder("XDG_CACHE_HOME", ".cache");
    if std::fs::create_dir_all(&home).is_ok() { home } else { std::env::temp_dir() }
}

/// A file for the replay. It has no name, so it is gone when the program ends, also after a crash.
pub fn temporary_file() -> io::Result<File> {
    let dir = cache_folder();
    let open = || File::options().read(true).write(true).mode(0o600).custom_flags(libc::O_TMPFILE).open(&dir);
    open().or_else(|_| {
        let p = dir.join(format!("replay-{}-{}.tmp", std::process::id(), now()));
        let f = File::options().read(true).write(true).create_new(true).mode(0o600).open(&p)?;
        std::fs::remove_file(p)?;
        Ok(f)
    })
}

pub fn read_at(f: &File, v: &mut [u8], at: u64) -> io::Result<usize> {
    f.read_at(v, at)
}

pub fn write_at(f: &File, v: &[u8], at: u64) -> io::Result<usize> {
    f.write_at(v, at)
}

fn lock(f: &File, how: i32) -> io::Result<()> {
    check(unsafe { libc::flock(f.as_raw_fd(), how) } as i64).map(|_| ())
}

/// Open a file for this program alone: `open_alone` of another one fails. `new`: it must not be there yet.
pub fn open_alone(p: &Path, new: bool) -> io::Result<File> {
    let f = File::options().read(true).write(true).create_new(new).open(p)?;
    match lock(&f, libc::LOCK_EX | libc::LOCK_NB) {
        Err(e) if is_in_use(&e) => Err(e),
        // A network drive without locks. The socket already makes sure that there is one recorder only.
        _ => Ok(f),
    }
}

/// Take a lock for the life of the program. The file can be there already, and it stays.
pub fn lock_file(p: &Path) -> io::Result<File> {
    let f = File::options().create(true).append(true).open(p)?;
    lock(&f, libc::LOCK_EX | libc::LOCK_NB).map(|_| f)
}

/// The error of `open_alone` when another program has the file.
pub fn is_in_use(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::WouldBlock
}

/// The disk is full, or it cannot have a larger file.
pub fn is_full(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EFBIG | libc::EDQUOT))
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| ".".into(), PathBuf::from)
}

/// The path that the user wrote into a file. "~" is the home folder, as in a shell.
pub fn path_of(t: &str) -> PathBuf {
    match t.strip_prefix('~').or_else(|| t.strip_prefix("$HOME")) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => home().join(rest.trim_start_matches('/')),
        _ => t.into(),
    }
}

/// The folder of OpenClip in one of the XDG folders. A relative path in the variable does not count, as the rules say.
fn folder(var: &str, or: &str) -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("openclip-test-{}", std::process::id())).join(or.trim_start_matches('.'));
    }
    let base = std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(or));
    base.join("openclip")
}

fn file_in(dir: PathBuf, name: &str) -> PathBuf {
    let _ = std::fs::create_dir_all(&dir);
    dir.join(name)
}

/// The settings: `~/.config/openclip`.
pub fn config_file(name: &str) -> PathBuf {
    file_in(folder("XDG_CONFIG_HOME", ".config"), name)
}

/// The log, the token of the portal, the list of favorites and so on: `~/.local/state/openclip`.
pub fn state_file(name: &str) -> PathBuf {
    file_in(folder("XDG_STATE_HOME", ".local/state"), name)
}

/// A folder in `~/.local/share` that other programs use too, for example the trash.
pub fn data_folder(name: &str) -> PathBuf {
    if cfg!(test) {
        return folder("", "data").join(name);
    }
    std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".local/share")).join(name)
}

/// The socket. This folder belongs to the user alone, and it is empty after a new start of the PC.
pub fn runtime_file(name: &str) -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute()) {
        Some(p) => p.join(name),
        None => state_file(name),
    }
}

/// The Videos folder of this user. `xdg-user-dirs` keeps it in a small file, as `XDG_VIDEOS_DIR="$HOME/Videos"`.
pub fn videos() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home().join(".config"), PathBuf::from);
    let text = std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
    std::env::var_os("XDG_VIDEOS_DIR").map(PathBuf::from).or_else(|| videos_in(&text, &home())).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join("Videos"))
}

fn videos_in(text: &str, home: &Path) -> Option<PathBuf> {
    let v = text.lines().find_map(|l| l.trim().strip_prefix("XDG_VIDEOS_DIR="))?.trim().trim_matches('"');
    Some(match v.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => v.into(),
    })
}

/// Text that is not UTF-8. Linux has no other code page.
pub fn code_page(d: &[u8]) -> String {
    String::from_utf8_lossy(d).into_owned()
}

const LABEL: &std::ffi::CStr = c"user.openclip.game";

/// The label of a clip: an extended attribute. With the path of the NTFS stream (`clip.mp4:openclip.game`) Linux would
/// make a second file next to each clip.
pub fn read_label(clip: &Path) -> io::Result<String> {
    let p = c_path(clip)?;
    let mut b = vec![0u8; 1024];
    let n = check(unsafe { libc::getxattr(p.as_ptr(), LABEL.as_ptr(), b.as_mut_ptr() as *mut _, b.len()) } as i64)?;
    Ok(String::from_utf8_lossy(&b[..n as usize]).into_owned())
}

pub fn write_label(clip: &Path, text: &str) -> io::Result<()> {
    let p = c_path(clip)?;
    check(unsafe { libc::setxattr(p.as_ptr(), LABEL.as_ptr(), text.as_ptr() as *const _, text.len(), 0) } as i64).map(|_| ())
}

// ---------------------------------------------------------------- sound

/// Play a WAV file from memory. `wait`: return when the sound is over.
pub fn play(wav: &'static [u8], wait: bool) {
    let t = std::thread::spawn(move || {
        if let Err(e) = crate::audio::play(wav) {
            crate::log::note(format!("The sound of the popup does not play: {e}"));
        }
    });
    if wait {
        let _ = t.join();
    }
}

// ---------------------------------------------------------------- for the log

/// The variables with the folder and the name of the user, and what the log writes for the folder.
pub const PRIVATE: [&str; 3] = ["HOME", "USER", "~"];

/// One process at a time. Otherwise a line of another process is lost while the file gets smaller.
pub struct Alone(Option<File>);

impl Alone {
    pub fn wait() -> Alone {
        // It opens the file again each time: the lock belongs to the open file, so this works between threads too.
        let f = File::options().create(true).append(true).open(state_file("openclip-log.lock"));
        Alone(f.ok().filter(|f| lock(f, libc::LOCK_EX).is_ok()))
    }

    pub fn is_sure(&self) -> bool {
        self.0.is_some()
    }
}

/// A crash outside of our code goes to `coredumpctl`. That tells more than a line in the log.
pub fn catch_crashes() {}

/// The facts about the PC that explain a fault.
pub fn pc() -> Vec<String> {
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    // "NAME: value" and "NAME=value"
    let get = |t: &str, name: &str| t.lines().find_map(|l| l.strip_prefix(name)?.trim_start().strip_prefix([':', '=']).map(|v| v.trim().trim_matches('"').to_string()));
    let mut out = vec![];
    let system = get(&read("/etc/os-release"), "PRETTY_NAME").unwrap_or("Linux".into());
    out.push(format!("{system}, kernel {}", read("/proc/sys/kernel/osrelease").trim()));
    let of = |k: &str| std::env::var(k).unwrap_or("?".into());
    out.push(format!("Desktop: {}, {}", of("XDG_CURRENT_DESKTOP"), of("XDG_SESSION_TYPE")));
    out.push(format!("Processor: {}, {} threads", get(&read("/proc/cpuinfo"), "model name").unwrap_or("?".into()), std::thread::available_parallelism().map_or(0, |n| n.get())));
    let memory = read("/proc/meminfo");
    let gb = |name: &str| get(&memory, name).and_then(|v| v.split(' ').next()?.parse::<f64>().ok()).unwrap_or(0.0) / (1 << 20) as f64;
    out.push(format!("RAM: {:.1} GB, {:.1} GB free", gb("MemTotal"), gb("MemAvailable")));
    let mut cards: Vec<PathBuf> = std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().map(|e| e.path()).collect();
    // "card1", and not its sockets such as "card1-DP-1".
    cards.retain(|p| p.file_name().and_then(|n| n.to_str()?.strip_prefix("card")).is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())));
    cards.sort();
    for c in cards {
        let id = |n: &str| std::fs::read_to_string(c.join("device").join(n)).unwrap_or_default().trim().trim_start_matches("0x").to_string();
        let driver = std::fs::read_link(c.join("device/driver")).ok().and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()));
        out.push(format!("Graphics card: {}:{}, driver {}", id("vendor"), id("device"), driver.unwrap_or("?".into())));
    }
    out.push(format!("FFmpeg {}", crate::av::version()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("openclip-os-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_name_is_never_taken_twice() {
        let d = dir("rename");
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::write(&a, "new").unwrap();
        std::fs::write(&b, "old").unwrap();
        assert_eq!(rename_new(&a, &b).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "old");
        rename_new(&a, &d.join("c")).unwrap();
        assert!(!a.exists() && std::fs::read_to_string(d.join("c")).unwrap() == "new");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Also inside of one process: the rescue must not take the file of a recording that goes on.
    #[test]
    fn one_writer_only() {
        let d = dir("alone");
        let p = d.join("x");
        let first = open_alone(&p, true).unwrap();
        assert!(is_in_use(&open_alone(&p, false).unwrap_err()));
        assert_eq!(open_alone(&p, true).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        drop(first);
        assert!(open_alone(&p, false).is_ok());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn the_timer_is_exact() {
        let t = Timer::new().unwrap();
        let mut worst = 0;
        for _ in 0..20 {
            let due = now() + 4_000_000;
            t.until(due, 0);
            assert!(now() >= due);
            worst = worst.max(now() - due);
        }
        println!("at most {:.2} ms late", worst as f64 / 1e6);
        // The past does not wait.
        let before = now();
        t.until(before - 1_000_000_000, 0);
        assert!(now() - before < 1_000_000_000);
    }

    #[test]
    fn folder_for_videos() {
        let h = Path::new("/home/a");
        assert_eq!(videos_in("# x\nXDG_MUSIC_DIR=\"$HOME/Music\"\nXDG_VIDEOS_DIR=\"$HOME/My Films\"\n", h), Some("/home/a/My Films".into()));
        assert_eq!(videos_in("XDG_VIDEOS_DIR=\"/data/v\"", h), Some("/data/v".into()));
        assert_eq!(videos_in("", h), None);
        assert!(path_of("~/a b") == home().join("a b") && path_of("~") == home() && path_of("$HOME/x") == home().join("x"));
        assert!(path_of("~other/x") == Path::new("~other/x") && path_of("/a/~") == Path::new("/a/~"));
    }

    #[test]
    fn errors_of_the_disk() {
        assert!([libc::ENOSPC, libc::EFBIG, libc::EDQUOT].iter().all(|e| is_full(&io::Error::from_raw_os_error(*e))));
        // These are the numbers of Windows. Here they mean something else.
        assert!(![112, 32].iter().any(|e| is_full(&io::Error::from_raw_os_error(*e)) || is_in_use(&io::Error::from_raw_os_error(*e))));
    }
}
