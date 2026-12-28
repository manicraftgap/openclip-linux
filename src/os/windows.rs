//! Windows. This code was in recorder.rs, film.rs, mp4.rs, ring.rs, settings.rs, games.rs, sound.rs and log.rs before.

use std::fs::File;
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT, SND_SYNC};
use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::{GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    CreateMutexW, CreateWaitableTimerExW, GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, ReleaseMutex, SetProcessWorkingSetSize, SetWaitableTimer,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub use windows::core::{Error, Result};
pub use windows::Win32::Foundation::SYSTEMTIME;
pub use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// The text of an error without its number.
pub fn message(e: &Error) -> String {
    e.message()
}

// ---------------------------------------------------------------- time

pub fn now() -> i64 {
    let mut v = 0;
    unsafe {
        let _ = QueryPerformanceCounter(&mut v);
    }
    v
}

/// How many steps `now` makes in one second.
pub fn ticks_per_second() -> i64 {
    let mut v = 0;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut v);
    }
    v
}

pub fn local_time() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

/// Waits for less than one frame, and wakes at the right moment. It closes itself, also after an error.
pub struct Timer(windows::core::Owned<HANDLE>);

impl Timer {
    pub fn new() -> Result<Timer> {
        Ok(Timer(unsafe { windows::core::Owned::new(CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?) }))
    }

    /// Wait until `now` gives `due`. `freq` = `ticks_per_second`.
    pub fn until(&self, due: i64, freq: i64) {
        let wait = due - now();
        if wait > 0 {
            let rel = -(wait * 10_000_000 / freq);
            unsafe {
                if SetWaitableTimer(*self.0, &rel, 0, None, None, false).is_ok() {
                    WaitForSingleObject(*self.0, INFINITE);
                }
            }
        }
    }
}

#[link(name = "kernel32")]
extern "system" {
    pub fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> i32;
}

/// What this thread used of the processor. For measurements.
pub fn thread_cycles() -> u64 {
    let mut c = 0u64;
    unsafe {
        QueryThreadCycleTime(GetCurrentThread(), &mut c);
    }
    c
}

/// The unit of `thread_cycles`.
pub const CYCLES: &str = "cycles";

pub fn thread_id() -> u32 {
    unsafe { GetCurrentThreadId() }
}

/// The start used RAM pages that the recorder never touches again (driver and encoder set-up code). Give them back to
/// Windows.
pub fn trim_memory() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

// ---------------------------------------------------------------- the recorder

/// Run `f` in a thread that can use the media functions.
pub fn media_thread(f: impl FnOnce()) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    f();
    unsafe {
        CoUninitialize();
    }
}

/// Media Foundation starts one time for the life of the program.
pub fn start_media() {
    static MF: std::sync::Once = std::sync::Once::new();
    MF.call_once(|| unsafe {
        let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
    });
    crate::stamp("Media Foundation started");
}

/// False on the lock screen and while Windows asks for the administrator.
pub fn desktop_is_open() -> bool {
    use windows::Win32::System::StationsAndDesktops::*;
    unsafe {
        match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
            Ok(d) => {
                let mut b = [0u16; 32];
                let ok = GetUserObjectInformationW(HANDLE(d.0), UOI_NAME, Some(b.as_mut_ptr() as *mut _), 64, None).is_ok();
                let _ = CloseDesktop(d);
                ok && String::from_utf16_lossy(&b).trim_end_matches('\0') == "Default"
            }
            Err(_) => false,
        }
    }
}

/// The screen does not come back by itself.
pub fn screen_lost() -> Error {
    DXGI_ERROR_ACCESS_LOST.into()
}

/// Send a message to the program with the tray icon. `to` is its window, 0 = there is none.
pub fn post(to: isize, what: u32, value: usize) -> bool {
    to != 0 && unsafe { PostMessageW(HWND(to as *mut _), what, WPARAM(value), LPARAM(0)) }.is_ok()
}

/// Ends the sleep of a thread: `park_timeout`.
pub struct Waker(std::thread::Thread);

impl Waker {
    /// For the thread that calls this.
    pub fn new() -> Waker {
        Waker(std::thread::current())
    }
    pub fn wake(&self) {
        self.0.unpark();
    }
}

// ---------------------------------------------------------------- files

fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain([0]).collect()
}

/// Give a file another name. It never replaces a file.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
    let (a, b) = (wide(from), wide(to));
    unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), MOVE_FILE_FLAGS(0)) }.map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xffff))
}

/// A file for the replay. Windows removes it when the program ends, also after a crash.
pub fn temporary_file() -> io::Result<File> {
    const TEMPORARY: u32 = 0x100;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    static NR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let nr = NR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("openclip-replay-{}-{nr}.tmp", std::process::id()));
    // No other program can open it.
    File::options().read(true).write(true).create(true).truncate(true).share_mode(0).attributes(TEMPORARY).custom_flags(DELETE_ON_CLOSE).open(path)
}

pub fn read_at(f: &File, v: &mut [u8], at: u64) -> io::Result<usize> {
    f.seek_read(v, at)
}

pub fn write_at(f: &File, v: &[u8], at: u64) -> io::Result<usize> {
    f.seek_write(v, at)
}

/// Open a file for this program alone. Others can read, but only this program writes. `new`: it must not be there yet.
pub fn open_alone(p: &Path, new: bool) -> io::Result<File> {
    File::options().read(true).write(true).create_new(new).share_mode(1).open(p)
}

/// The error of `open_alone` when another program has the file.
pub fn is_in_use(e: &io::Error) -> bool {
    e.raw_os_error() == Some(32)
}

/// The disk is full, or the drive cannot have a larger file.
pub fn is_full(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(112 | 223))
}

/// The settings are next to the program file: the program is portable.
pub fn config_file(name: &str) -> PathBuf {
    let exe = crate::app::exe().unwrap_or_else(|_| PathBuf::from("openclip.exe"));
    exe.with_file_name(name)
}

/// The log, the list of favorites and so on.
pub fn state_file(name: &str) -> PathBuf {
    config_file(name)
}

/// The path that the user wrote into a file.
pub fn path_of(t: &str) -> PathBuf {
    t.into()
}

/// The Videos folder of this user. It can be on another drive.
pub fn videos() -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Videos, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None) {
            let t = p.to_string();
            CoTaskMemFree(Some(p.0 as *const _));
            if let Ok(t) = t {
                return t.into();
            }
        }
    }
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into())).join("Videos")
}

/// Text in the old code page of this PC.
pub fn code_page(d: &[u8]) -> String {
    use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
    // One byte is never more than one unit.
    let mut v = vec![0u16; d.len()];
    let n = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), d, Some(&mut v)) };
    String::from_utf16_lossy(&v[..n.max(0) as usize])
}

fn stream(clip: &Path) -> PathBuf {
    PathBuf::from(format!("{}:openclip.game", clip.display()))
}

/// The label of a clip: the NTFS stream `openclip.game`.
pub fn read_label(clip: &Path) -> io::Result<String> {
    std::fs::read_to_string(stream(clip))
}

pub fn write_label(clip: &Path, text: &str) -> io::Result<()> {
    std::fs::write(stream(clip), text)
}

// ---------------------------------------------------------------- sound

/// Play a WAV file from memory. `wait`: return when the sound is over. Else it plays while the popup is there.
pub fn play(wav: &'static [u8], wait: bool) {
    unsafe {
        let _ = PlaySoundW(PCWSTR(wav.as_ptr() as *const u16), None, SND_MEMORY | SND_NODEFAULT | if wait { SND_SYNC } else { SND_ASYNC });
    }
}

// ---------------------------------------------------------------- for the log

/// The variables with the folder and the name of the user, and what the log writes for the folder.
pub const PRIVATE: [&str; 3] = ["USERPROFILE", "USERNAME", "%USERPROFILE%"];

/// One process at a time. Otherwise a line of another process is lost while the file gets smaller.
pub struct Alone(HANDLE, bool);

impl Alone {
    pub fn wait() -> Alone {
        unsafe {
            let name = if cfg!(test) { w!("openclip_log_test") } else { w!("openclip_log") };
            let Ok(m) = CreateMutexW(None, false, name) else { return Alone(HANDLE::default(), false) };
            // Abandoned: the other process ended in the middle of it. Then it is ours.
            let got = WaitForSingleObject(m, INFINITE);
            Alone(m, got == WAIT_OBJECT_0 || got == WAIT_ABANDONED)
        }
    }

    pub fn is_sure(&self) -> bool {
        self.1
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        unsafe {
            if self.1 {
                let _ = ReleaseMutex(self.0);
            }
            if !self.0.is_invalid() {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Crashes outside of our code go to the log too. The recorder sets its own function after this.
pub fn catch_crashes() {
    unsafe { SetUnhandledExceptionFilter(Some(broken)) };
}

/// A crash outside of our code, for example in the graphics driver: the code, and the file that it happened in.
pub unsafe fn crash_in(e: *const EXCEPTION_POINTERS) {
    let Some(r) = e.as_ref().and_then(|e| e.ExceptionRecord.as_ref()) else { return crate::log::crash("unknown") };
    let mut m = HMODULE::default();
    let from = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let mut name = [0u16; 512];
    let n = match GetModuleHandleExW(from, PCWSTR(r.ExceptionAddress as *const u16), &mut m) {
        Ok(_) => GetModuleFileNameW(m, &mut name) as usize,
        Err(_) => 0,
    };
    let name = String::from_utf16_lossy(&name[..n]);
    let name = name.rsplit('\\').next().filter(|n| !n.is_empty()).unwrap_or("an unknown place");
    crate::log::crash(&format!("{:#010x} in {name} at {:#x}", r.ExceptionCode.0, (r.ExceptionAddress as usize).wrapping_sub(m.0 as usize)));
}

unsafe extern "system" fn broken(e: *const EXCEPTION_POINTERS) -> i32 {
    crash_in(e);
    0 // Windows goes on as without this.
}

/// Windows counts the RAM like this.
const GB: f64 = (1u64 << 30) as f64;

unsafe fn registry(key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut b = [0u16; 256];
    let mut n = std::mem::size_of_val(&b) as u32;
    let mut kind = REG_VALUE_TYPE::default();
    RegGetValueW(HKEY_LOCAL_MACHINE, key, name, RRF_RT_REG_SZ | RRF_RT_REG_DWORD, Some(&mut kind), Some(b.as_mut_ptr() as *mut _), Some(&mut n)).ok().ok()?;
    Some(if kind == REG_DWORD { (b[0] as u32 | (b[1] as u32) << 16).to_string() } else { utf16(&b) })
}

fn utf16(b: &[u16]) -> String {
    String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]).trim().to_string()
}

/// The facts about the PC that explain a fault.
pub fn pc() -> Vec<String> {
    unsafe { facts() }
}

unsafe fn facts() -> Vec<String> {
    let mut out = vec![];
    let win = |n: PCWSTR| registry(w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"), n).unwrap_or("?".into());
    let build = win(w!("CurrentBuild"));
    // Windows 11 still calls itself "Windows 10" there.
    let name = if build.parse::<u32>().map_or(false, |b| b >= 22000) { 11 } else { 10 };
    out.push(format!("Windows {name}, version {}, build {build}.{}", win(w!("DisplayVersion")), win(w!("UBR"))));
    let cpu = registry(w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"), w!("ProcessorNameString"));
    out.push(format!("Processor: {}, {} threads", cpu.unwrap_or("?".into()), std::thread::available_parallelism().map_or(0, |n| n.get())));
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if GlobalMemoryStatusEx(&mut m).is_ok() {
        out.push(format!("RAM: {:.1} GB, {:.1} GB free", m.ullTotalPhys as f64 / GB, m.ullAvailPhys as f64 / GB));
    }
    let screens = crate::screens::list();
    let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
    for a in (0..).map_while(|i| f.EnumAdapters1(i).ok()) {
        let Ok(d) = a.GetDesc1() else { continue };
        // The slow card inside of Windows is there on each PC.
        if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        let driver = a.CheckInterfaceSupport(&IDXGIDevice::IID).map_or("?".into(), |v| {
            [48, 32, 16, 0].map(|s| (v >> s & 0xffff).to_string()).join(".")
        });
        out.push(format!("Graphics card: {}, driver {driver}, {:.1} GB", utf16(&d.Description), d.DedicatedVideoMemory as f64 / GB));
        for o in (0..).map_while(|i| a.EnumOutputs(i).ok()) {
            let Ok(d) = o.GetDesc() else { continue };
            let name = utf16(&d.DeviceName);
            let r = d.DesktopCoordinates;
            let hz = screens.iter().find(|s| s.name == name).map_or("?".into(), |s| s.hz.to_string());
            let hdr = o.cast::<IDXGIOutput6>().and_then(|o| o.GetDesc1()).map_or("?", |d| if d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 { "on" } else { "off" });
            let number = name.trim_start_matches(|c: char| !c.is_ascii_digit());
            let turned = if d.Rotation.0 > 1 { ", turned" } else { "" };
            out.push(format!("  Screen {number}: {} x {}, {hz} Hz, HDR {hdr}{turned}", r.right - r.left, r.bottom - r.top));
        }
    }
    out
}
