//! The Wayland half of the window: the surface, the mouse and the keys, the text field, the clipboard, and the way to the
//! recorder. ui/shell.rs has the same names for Windows, and ui.rs uses only these names.
//!
//! Everything happens in one thread. The loop (`run_loop`) sleeps until Wayland, a timer or another thread has news. A new
//! picture is made only when something changed, and only when the compositor is ready for it (`frame`). A window that nobody
//! can see gets no such call, so it needs no processor time.
//!
//! Orders to the window from ui.rs wait in `SYS` until its function is at its end: then the loop has the window free.

#[path = "film.rs"]
mod film;
#[path = "ime.rs"]
mod ime;

use super::*;
use crate::field::{Field as Letters, To};
use crate::os::Waker;
use crate::paint::{joined, Px};
use smithay_client_toolkit as sctk;
use sctk::activation::{ActivationHandler, ActivationState, RequestData};
use sctk::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
use sctk::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use sctk::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use sctk::data_device_manager::data_source::{CopyPasteSource, DataSourceHandler, DragSource};
use sctk::data_device_manager::{DataDeviceManagerState, WritePipe};
use sctk::output::{OutputHandler, OutputState};
use sctk::reexports::client::globals::registry_queue_init;
use sctk::reexports::client::protocol::{wl_data_device::WlDataDevice, wl_data_device_manager::DndAction, wl_data_source::WlDataSource, wl_keyboard::WlKeyboard, wl_output, wl_pointer::WlPointer, wl_seat::WlSeat, wl_shm, wl_surface::WlSurface};
use sctk::reexports::client::{Connection, Dispatch, EventQueue, QueueHandle};
use sctk::reexports::protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, wp_fractional_scale_v1};
use sctk::reexports::protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use sctk::reexports::protocols::xdg::shell::client::xdg_toplevel::ResizeEdge;
use sctk::registry::{ProvidesRegistryState, RegistryState, SimpleGlobal};
use sctk::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo};
use sctk::seat::pointer::{CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer};
use sctk::seat::{Capability, SeatHandler, SeatState};
use sctk::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use sctk::shell::xdg::XdgShell;
use sctk::shell::WaylandSurface;
use sctk::shm::slot::{Buffer, SlotPool};
use sctk::shm::{Shm, ShmHandler};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::sync::OnceLock;
use std::time::Duration;

/// For a library without clips. The key is in the settings of the desktop.
pub(super) fn how_to_save(_: &Settings) -> String {
    "Press Save clip, or the key that your desktop has for it".into()
}

/// Make a hole for the video, when it lies on the surface below the window (see film.rs). False: draw it.
pub(super) unsafe fn hole(p: &Player, c: &Canvas, b: R, rad: f32) -> bool {
    let is = media::BELOW.load(Ordering::Relaxed) && p.size().is_some();
    if is {
        c.hole(b, rad);
    }
    is
}

pub(super) fn size_of(p: &Player) -> Option<(u32, u32)> {
    p.size()
}

/// Where deleted clips go.
pub(super) const TRASH: &str = "trash";
pub(super) const CANNOT_PLAY: &str = "OpenClip cannot show this file";
pub(super) const NO_SOUND: &str = "Copied without sound: FFmpeg cannot read the sound of this clip";
pub(super) const AUTO_DEVICE: &str = "Same as the desktop";
pub(super) const GONE_DEVICE: &str = "Not connected, same as the desktop";

/// The window. There is only one, and 0 = none: for the tests, and for the pictures for review.
pub type Win = u32;
pub(super) const NO_WIN: Win = 0;
/// The compositor knows where the window was before full screen.
pub(super) type Place = ();

pub(super) const WM_PLAYER: u32 = 1;
const WM_WORKER: u32 = 2;

// ---------------------------------------------------------------- keys

/// The numbers of the keys are the ones of Windows: they are in ui.rs and in the settings file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(non_camel_case_types)]
pub struct VIRTUAL_KEY(pub u16);

macro_rules! keys {
    ($($name:ident $nr:literal)*) => { $(pub(super) const $name: VIRTUAL_KEY = VIRTUAL_KEY($nr);)* };
}
keys! {
    VK_TAB 0x09 VK_RETURN 0x0d VK_SHIFT 0x10 VK_CONTROL 0x11 VK_MENU 0x12 VK_ESCAPE 0x1b VK_SPACE 0x20 VK_PRIOR 0x21 VK_NEXT 0x22
    VK_END 0x23 VK_HOME 0x24 VK_LEFT 0x25 VK_UP 0x26 VK_RIGHT 0x27 VK_DOWN 0x28 VK_DELETE 0x2e VK_BACK 0x08 VK_LWIN 0x5b VK_RWIN 0x5c
    VK_1 0x31 VK_2 0x32 VK_3 0x33 VK_A 0x41 VK_B 0x42 VK_C 0x43 VK_E 0x45 VK_F 0x46 VK_M 0x4d VK_S 0x53 VK_V 0x56 VK_X 0x58 VK_Z 0x5a
}

fn key_of(s: Keysym) -> Option<VIRTUAL_KEY> {
    Some(match s {
        Keysym::Tab | Keysym::ISO_Left_Tab => VK_TAB,
        Keysym::Return | Keysym::KP_Enter => VK_RETURN,
        Keysym::Shift_L | Keysym::Shift_R => VK_SHIFT,
        Keysym::Control_L | Keysym::Control_R => VK_CONTROL,
        Keysym::Alt_L | Keysym::Alt_R => VK_MENU,
        Keysym::Super_L => VK_LWIN,
        Keysym::Super_R => VK_RWIN,
        Keysym::Escape => VK_ESCAPE,
        Keysym::space => VK_SPACE,
        Keysym::Prior | Keysym::KP_Prior => VK_PRIOR,
        Keysym::Next | Keysym::KP_Next => VK_NEXT,
        Keysym::Home | Keysym::KP_Home => VK_HOME,
        Keysym::End | Keysym::KP_End => VK_END,
        Keysym::Left | Keysym::KP_Left => VK_LEFT,
        Keysym::Right | Keysym::KP_Right => VK_RIGHT,
        Keysym::Up | Keysym::KP_Up => VK_UP,
        Keysym::Down | Keysym::KP_Down => VK_DOWN,
        Keysym::Delete | Keysym::KP_Delete => VK_DELETE,
        Keysym::BackSpace => VK_BACK,
        // Letters and digits have the number of their capital letter.
        s => VIRTUAL_KEY(s.key_char().filter(|c| c.is_ascii_alphanumeric())?.to_ascii_uppercase() as u16),
    })
}

// ---------------------------------------------------------------- what the loop must do

/// Orders to the window.
enum Do {
    Close,
    Minimize,
    Maximize(bool),
    Full(bool),
    /// To the clipboard: what it is, and its bytes.
    Copy(Vec<(&'static str, String)>),
    Drag(PathBuf),
}

#[derive(Default)]
struct Sys {
    /// The next picture must be complete.
    dirty: Cell<bool>,
    /// The picture is new, and not on the screen yet.
    new: Cell<bool>,
    /// When, and how often after that in ms.
    timers: Cell<[Option<(Instant, u32)>; 6]>,
    /// The size of the picture in pixels.
    size: Cell<(u32, u32)>,
    max: Cell<bool>,
    front: Cell<bool>,
    /// Ctrl, Alt and Shift.
    held: Cell<(bool, bool, bool)>,
    orders: RefCell<Vec<Do>>,
    letters: RefCell<Letters>,
    /// Each open text field has its own number.
    field_nr: Cell<u32>,
    /// The last answer of the recorder. None: it does not run.
    recorder: RefCell<Option<HashMap<String, String>>>,
}

thread_local!(static SYS: Sys = Sys::default());

fn order(o: Do) {
    SYS.with(|s| s.orders.borrow_mut().push(o));
}

/// News from other threads.
#[derive(Default)]
struct News {
    player: bool,
    worker: bool,
    /// For `recorder_event`.
    recorder: Vec<usize>,
    pasted: Option<String>,
    /// Another start wants the window in front, with the permission of the desktop for that, or an empty text.
    show: Option<String>,
}

static NEWS: Mutex<News> = Mutex::new(News { player: false, worker: false, recorder: vec![], pasted: None, show: None });
static WAKER: OnceLock<Waker> = OnceLock::new();

fn news(f: impl FnOnce(&mut News)) {
    f(&mut NEWS.lock().unwrap());
    if let Some(w) = WAKER.get() {
        w.wake();
    }
}

/// A thread has something for the window.
pub fn tell(w: Win, what: u32) {
    if w != NO_WIN {
        news(|n| if what == WM_PLAYER { n.player = true } else { n.worker = true });
    }
}

/// The loop looks again what it has to do. The player calls it when the next picture or its time is known.
pub fn nudge() {
    if let Some(w) = WAKER.get() {
        w.wake();
    }
}

pub(super) fn tell_window(id: isize) {
    tell(id as Win, WM_WORKER);
}

pub(super) fn id(w: Win) -> isize {
    w as isize
}

pub(super) fn start_thread() {}

pub(super) fn start_media() {
    crate::av::quiet();
}

/// For the pictures for review. The threads write their results to a channel, so nothing waits here.
pub(super) unsafe fn pump() {}

// ---------------------------------------------------------------- the names that ui.rs uses

pub(super) fn local(t: SystemTime) -> crate::os::SYSTEMTIME {
    crate::os::time_of(t)
}

/// The desktop has no common switch for this. Programs of GTK and Qt look at this variable too.
pub(super) fn animations() -> bool {
    std::env::var("GTK_ENABLE_ANIMATIONS").map_or(true, |v| v != "0")
}

/// The package manager or Hyprland starts the recorder.
pub(super) fn autostart_is_on() -> bool {
    false
}

pub(super) fn set_autostart(_: bool) {}

pub(super) unsafe fn is_max(_: Win) -> bool {
    SYS.with(|s| s.max.get())
}

pub(super) unsafe fn is_front(w: Win) -> bool {
    w != NO_WIN && SYS.with(|s| s.front.get())
}

/// Wayland does not say it. A hidden window only gets no calls for new pictures.
pub(super) unsafe fn is_visible(w: Win) -> bool {
    w != NO_WIN
}

pub(super) fn dirty(_: Win) {
    SYS.with(|s| s.dirty.set(true));
}

/// The surface has a new picture. It knows itself which parts are new.
pub(super) fn present(_: Win, _: &Surface, _: Option<R>) {
    SYS.with(|s| s.new.set(true));
}

pub(super) unsafe fn timer(_: Win, nr: usize, ms: u32) {
    SYS.with(|s| {
        let mut t = s.timers.get();
        t[nr] = Some((Instant::now() + Duration::from_millis(ms as u64), ms));
        s.timers.set(t);
    });
}

pub(super) unsafe fn no_timer(_: Win, nr: usize) {
    SYS.with(|s| {
        let mut t = s.timers.get();
        t[nr] = None;
        s.timers.set(t);
    });
}

pub(super) unsafe fn close(_: Win) {
    order(Do::Close);
}

/// The window stays visible while a thread writes a file, so there is nothing to do.
pub(super) unsafe fn appear(_: Win) {}

pub(super) unsafe fn minimize(_: Win) {
    order(Do::Minimize);
}

pub(super) unsafe fn maximize(_: Win, on: bool) {
    order(Do::Maximize(on));
}

/// The text field is not a window here, so the focus stays where it is. The compositor holds the mouse for the window that
/// got the click, until the button goes up.
pub(super) unsafe fn focus(_: Win) {}
pub(super) unsafe fn hold_mouse(_: Win) {}
pub(super) unsafe fn release_mouse() {}

pub(super) unsafe fn held() -> (bool, bool, bool) {
    SYS.with(|s| s.held.get())
}

/// The form of a path in a list of files.
pub fn url(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    format!("file://{}", media::escape(std::path::absolute(p).unwrap_or(p.into()).as_os_str().as_bytes()))
}

fn file_kinds(p: &Path) -> Vec<(&'static str, String)> {
    let u = url(p);
    vec![("text/uri-list", format!("{u}\r\n")), ("x-special/gnome-copied-files", format!("copy\n{u}")), ("text/plain;charset=utf-8", p.display().to_string())]
}

/// Copy a file, so that Discord or a file manager can paste it.
pub(super) unsafe fn copy_file(p: &Path) -> bool {
    order(Do::Copy(file_kinds(p)));
    p.exists()
}

/// The mouse takes a file to another program.
pub fn carry(p: &Path) {
    order(Do::Drag(p.into()));
}

pub fn open_with_desktop(p: &Path) {
    let p = p.to_path_buf();
    // The other program can stay for hours. Somebody must take its result at the end.
    std::thread::spawn(move || {
        if let Err(e) = std::process::Command::new("xdg-open").arg(&p).status() {
            crate::log::note(format!("xdg-open does not start: {e}"));
        }
    });
}

pub(super) unsafe fn open_folder(_: Win, p: &Path) {
    open_with_desktop(p);
}

// ---------------------------------------------------------------- the text field

pub(super) unsafe fn edit_open(w: Win, text: &str, most: usize, _: (i32, i32, i32, i32)) -> Option<Win> {
    SYS.with(|s| {
        s.letters.replace(Letters::new(text, most));
        s.field_nr.set(s.field_nr.get() + 1);
    });
    Some(w)
}

pub(super) unsafe fn edit_select(_: Win, from: u32, to: u32) {
    SYS.with(|s| s.letters.borrow_mut().select(from, to));
}

/// The text as the window draws it, its selection, and the letters of an input method in it.
pub(super) unsafe fn edit_view(_: Win) -> (String, (u32, u32), (u32, u32)) {
    let v = SYS.with(|s| s.letters.borrow().view());
    (v.text, (v.sel.0 as u32, v.sel.1 as u32), (v.draft.0 as u32, v.draft.1 as u32))
}

pub(super) unsafe fn edit_text(_: Win) -> String {
    SYS.with(|s| s.letters.borrow().text())
}

pub(super) unsafe fn edit_set(_: Win, text: &str) {
    SYS.with(|s| s.letters.borrow_mut().set(text));
}

pub(super) unsafe fn edit_close(_: Win) {}

pub(super) unsafe fn blink_time() -> Option<u32> {
    Some(530)
}

// ---------------------------------------------------------------- the recorder

/// It answers at once. When it does not, for example while it changes the screen, the last answer stays.
const PATIENCE: Duration = Duration::from_millis(300);

/// Start the recorder.
pub(super) fn open_window(args: &[String]) {
    let mut c = std::process::Command::new(crate::ask::find("openclip", "").unwrap_or("openclip".into()));
    // Its menu in the bar can open this window again.
    if let Some(p) = crate::ask::find("openclip-ui", "") {
        c.env("OPENCLIP_UI", p);
    }
    if let Err(e) = crate::ask::start(c.args(args).env_remove("XDG_ACTIVATION_TOKEN")) {
        crate::log::fault(format!("The recorder does not start: {e}"));
    }
}

fn value<T: std::str::FromStr + Default>(name: &str) -> T {
    SYS.with(|s| s.recorder.borrow().as_ref().and_then(|v| v.get(name)?.parse().ok()).unwrap_or_default())
}

pub(super) unsafe fn rec_runs() -> bool {
    SYS.with(|s| s.recorder.borrow().is_some())
}

/// Ask the recorder. The other functions read the same answer.
pub(super) unsafe fn rec_state() -> isize {
    let new = match crate::ask::ask("status", Some(PATIENCE)) {
        Some(Ok(t)) => Some(t.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()),
        Some(Err(_)) => SYS.with(|s| s.recorder.take()),
        None => None,
    };
    SYS.with(|s| s.recorder.replace(new));
    match value::<String>("state").as_str() {
        "" => 0,
        "on" => 2,
        "error" => 3,
        "paused" => 4,
        // It starts, the dialog of the portal is open, or it waits for the first picture.
        _ => 1,
    }
}

pub(super) unsafe fn rec_info(n: usize) -> isize {
    match n {
        1 => value::<isize>("replay_ms") + 1,
        3 => value::<isize>("replay_kb") + 1,
        5 if value::<u32>("recording") > 0 => value::<isize>("recording_ms") + 1,
        5 => 0,
        // Hyprland has the keys, so no other program can take them.
        _ => 1,
    }
}

pub(super) unsafe fn rec_values(_: Win) -> String {
    SYS.with(|s| s.recorder.borrow().iter().flatten().map(|(k, v)| format!("{k}={v}\n")).collect())
}

/// The answer to an order can take some time: it comes when a clip is on the disk.
pub(super) unsafe fn rec_order(o: Order) {
    std::thread::spawn(move || {
        let q = match o {
            Order::Save => "save",
            Order::Pause => "pause",
            Order::Record => "record",
            Order::Reload => "reload",
            Order::Screen => "pick",
        };
        let r = crate::ask::ask(q, None);
        if let Some(Err(e)) = &r {
            crate::log::note(format!("The recorder does not do \"{q}\": {e}"));
        }
        // The numbers of `WM_APP_EVENT` in app.rs.
        let what = match (o, r) {
            (Order::Save, r) => matches!(r, Some(Ok(_))) as usize,
            (Order::Record, Some(Ok(t))) if t.starts_with('/') => 5,
            (Order::Record, Some(Err(_))) => 6,
            _ => 3,
        };
        news(|n| n.recorder.push(what));
    });
}

// ---------------------------------------------------------------- the parts of `Ui` that are different here

impl Ui {
    pub(super) unsafe fn paint(&mut self) {
        let (pw, ph) = SYS.with(|s| s.size.get());
        (self.w, self.h) = (pw as f32 / self.scale, ph as f32 / self.scale);
        let s = self.surf.take().filter(|s| s.is(pw, ph, self.scale)).unwrap_or_else(|| Surface::new(pw, ph, self.scale));
        let g = &*(&self.g as *const Gfx);
        s.begin();
        self.draw(&s.canvas(g));
        s.end();
        present(self.hwnd, &s, None);
        self.surf = Some(s);
        if self.mo.busy {
            self.animate();
        }
        if !self.spin_on && self.spins() {
            self.spin_on = true;
            timer(self.hwnd, 3, 33);
        }
    }

    /// The video lies on its own surface, and the player will go away now. Its last picture stays for the window.
    pub(super) unsafe fn hold_picture(&mut self) {
        let Some(p) = &mut self.player else { return };
        if p.still() {
            if let (Some(s), Some(i)) = (&self.surf, &p.frame) {
                s.fill_hole(i);
                s.forget("video");
            }
        }
    }

    /// The clip over the whole screen, and back. The compositor changes the size, and the next picture has it.
    pub(super) unsafe fn full_screen(&mut self) {
        let on = self.full.is_none();
        self.calm = true;
        self.full = on.then_some(());
        self.moved = Instant::now();
        self.grow = Some((self.video_at, Instant::now()));
        order(Do::Full(on));
        self.redraw();
    }

    /// Choose another folder for the clips, in the dialog of the desktop.
    pub(super) unsafe fn browse(&mut self) {
        use ashpd::desktop::file_chooser::SelectedFiles;
        let now = self.s.folder.clone();
        self.in_thread(move |tell| {
            let ask = async {
                let r = SelectedFiles::open_file().title("Folder for the clips").modal(true).directory(true).current_folder(&now)?.send().await?.response()?;
                Ok::<_, ashpd::Error>(r.uris().first().and_then(|u| path_of_url(u.as_str())))
            };
            match zbus::block_on(ask) {
                Ok(Some(p)) => tell(Done::Folder(Some(p))),
                Ok(None) | Err(ashpd::Error::Response(_)) => {}
                // The portal of Hyprland shows no dialog for files. The one of GTK does, on each desktop.
                Err(e) => {
                    crate::log::note(format!("No dialog for the folder: {e}"));
                    tell(Done::Folder(None));
                }
            }
        });
    }

    /// The list of games is not in the settings for Linux yet.
    pub(super) unsafe fn browse_game(&mut self) {}
}

fn path_of_url(u: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let (mut out, mut b) = (vec![], u.strip_prefix("file://")?.bytes());
    while let Some(c) = b.next() {
        out.push(if c == b'%' { u8::from_str_radix(std::str::from_utf8(&[b.next()?, b.next()?]).ok()?, 16).ok()? } else { c });
    }
    Some(std::ffi::OsString::from_vec(out).into())
}

// ---------------------------------------------------------------- Wayland

struct Shell {
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    shm: Shm,
    compositor: CompositorState,
    pool: SlotPool,
    window: Window,
    viewporter: Option<SimpleGlobal<WpViewporter, 1>>,
    viewport: Option<WpViewport>,
    /// Each buffer and the parts of it that are old.
    buffers: Vec<(Buffer, Vec<Px>)>,
    /// The video below the window.
    film: Option<film::Film>,
    /// The screen with the window.
    output: Option<wl_output::WlOutput>,

    /// The size of the window in the units of the desktop, and pixels for one of them.
    size: (u32, u32),
    dense: f64,
    ready: bool,
    /// The compositor did not ask for the next picture yet.
    waits: bool,
    /// Tiled, at the edge of the screen, or over all of it: the user cannot change the size at the edges.
    fixed: bool,
    full: bool,
    end: bool,

    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<ThemedPointer>,
    icon: Option<CursorIcon>,
    /// The mouse in the units of `Ui`, and the last click: when, where, its number.
    at: (f32, f32),
    click: Option<(Instant, (f32, f32))>,
    serial: u32,
    alt: bool,
    logo: bool,
    /// Delay and pause of a held key in ms, and the key with the time of its next step.
    repeat: Option<(u32, u32)>,
    key: Option<(KeyEvent, Instant)>,

    clipboard: Option<DataDeviceManagerState>,
    device: Option<DataDevice>,
    ime: Option<ime::Ime>,
    activation: Option<ActivationState>,
    copied: Option<(CopyPasteSource, Vec<(&'static str, String)>)>,
    dragged: Option<(DragSource, Vec<(&'static str, String)>)>,
}

/// There is one `Ui`, and only this thread uses it. The functions here never keep it.
#[allow(static_mut_refs)]
unsafe fn ui() -> &'static mut Ui {
    &mut *UI
}

impl Shell {
    /// The size or the scale is new.
    fn resized(&mut self) {
        let px = |v: u32| ((v as f64 * self.dense).round() as u32).max(1);
        let (w, h) = (px(self.size.0), px(self.size.1));
        // A tile can be smaller than the smallest size of the layout. Then everything gets a little smaller, and nothing
        // lies on top of something else.
        let k = (self.size.0 as f32 / MIN.0).min(self.size.1 as f32 / MIN.1).clamp(0.4, 1.0);
        SYS.with(|s| s.size.set((w, h)));
        let ui = unsafe { ui() };
        ui.scale = self.dense as f32 * k;
        if let Some(v) = &self.viewport {
            v.set_destination(self.size.0 as i32, self.size.1 as i32);
        }
        if self.buffers.iter().any(|b| (b.0.stride() as u32 / 4, b.0.height() as u32) != (w, h)) {
            self.buffers.clear();
        }
        ui.redraw();
    }

    /// From the units of the desktop to the units of `Ui`.
    fn place(&self, p: (f64, f64)) -> (f32, f32) {
        let k = self.dense / unsafe { ui() }.scale as f64;
        ((p.0 * k) as f32, (p.1 * k) as f32)
    }

    /// Give the new parts of the picture to the compositor.
    fn show(&mut self, qh: &QueueHandle<Shell>) {
        let Some(s) = (unsafe { &ui().surf }) else { return };
        let mut p = s.px.borrow_mut();
        let surface = self.window.wl_surface();
        // Without a new pixel the compositor only tells when the next picture can come.
        if !p.new.is_empty() {
            let (w, h) = (p.w, p.h);
            let i = match self.buffers.iter().position(|b| b.0.canvas(&mut self.pool).is_some()) {
                Some(i) => i,
                // The compositor reads all of them. More than three would only be memory.
                None if self.buffers.len() >= 3 => return SYS.with(|s| s.new.set(true)),
                None => match self.pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888) {
                    Ok((b, _)) => {
                        self.buffers.push((b, vec![p.all()]));
                        self.buffers.len() - 1
                    }
                    Err(e) => {
                        crate::log::fault(format!("No memory for the picture of the window: {e}"));
                        self.end = true;
                        return;
                    }
                },
            };
            let new = std::mem::take(&mut p.new);
            // Each buffer has an older picture, and needs everything that is new since then.
            self.buffers.iter_mut().for_each(|b| b.1 = joined(&[&b.1[..], &new].concat(), p.all()));
            let (b, old) = &mut self.buffers[i];
            if let Some(to) = b.canvas(&mut self.pool) {
                for [l, t, r, b] in std::mem::take(old).into_iter().map(|b| b.map(|v| v as usize)) {
                    for y in t..b {
                        let l = (y * w + l) * 4..(y * w + r) * 4;
                        to[l.clone()].copy_from_slice(&p.data[l]);
                    }
                }
            }
            new.iter().for_each(|n| surface.damage_buffer(n[0], n[1], n[2] - n[0], n[3] - n[1]));
            if self.viewport.is_none() {
                surface.set_buffer_scale(self.dense as i32);
            }
            if let Err(e) = b.attach_to(surface) {
                return crate::log::note(format!("The picture does not get to the screen: {e}"));
            }
        }
        surface.frame(qh, FrameCallbackData(surface.clone()));
        self.window.commit();
        self.waits = true;
    }

    /// The orders of ui.rs.
    fn orders(&mut self, qh: &QueueHandle<Shell>) {
        for o in SYS.with(|s| s.orders.take()) {
            match o {
                Do::Close => {
                    if unsafe { ui().must_wait() } {
                        // `worker_results` closes it when the file is complete.
                        unsafe { ui().say("The window closes when the clip is ready") };
                    } else {
                        self.end = true;
                    }
                }
                Do::Minimize => self.window.set_minimized(),
                Do::Maximize(true) => self.window.set_maximized(),
                Do::Maximize(false) => self.window.unset_maximized(),
                Do::Full(true) => self.window.set_fullscreen(None),
                Do::Full(false) => self.window.unset_fullscreen(),
                Do::Copy(v) => {
                    if let (Some(c), Some(d)) = (&self.clipboard, &self.device) {
                        let s = c.create_copy_paste_source(qh, v.iter().map(|k| k.0));
                        s.set_selection(d, self.serial);
                        self.copied = Some((s, v));
                    }
                }
                Do::Drag(p) => {
                    if let (Some(c), Some(d)) = (&self.clipboard, &self.device) {
                        let v = file_kinds(&p);
                        let s = c.create_drag_and_drop_source(qh, v.iter().map(|k| k.0), DndAction::Copy);
                        s.start_drag(d, self.window.wl_surface(), None, self.serial);
                        self.dragged = Some((s, v));
                    }
                }
            }
        }
    }

    fn set_icon(&mut self, conn: &Connection) {
        let ui = unsafe { ui() };
        let edge = if ui.down.is_none() { ui.area(self.at.0, self.at.1, self.fixed) } else { Area::Inside };
        let i = match (edge, ui.pointer()) {
            (Area::Edge(-1, -1) | Area::Edge(1, 1), _) => CursorIcon::NwseResize,
            (Area::Edge(1, -1) | Area::Edge(-1, 1), _) => CursorIcon::NeswResize,
            (Area::Edge(0, _), _) => CursorIcon::NsResize,
            (Area::Edge(..), _) => CursorIcon::EwResize,
            (_, Pointer::Text) => CursorIcon::Text,
            (_, Pointer::UpDown) => CursorIcon::NsResize,
            (_, Pointer::Sides) => CursorIcon::EwResize,
            _ => CursorIcon::Default,
        };
        if self.icon != Some(i) && self.pointer.as_ref().is_some_and(|p| p.set_cursor(conn, i).is_ok()) {
            self.icon = Some(i);
        }
    }

    unsafe fn press(&mut self, button: u32, serial: u32) {
        let ui = ui();
        self.serial = serial;
        if ime::settle() {
            self.ime.iter_mut().for_each(|i| i.reset());
        }
        let (x, y) = self.at;
        match button {
            // Left
            0x110 => {
                let now = Instant::now();
                let twice = self.click.take().is_some_and(|(t, p)| t.elapsed().as_millis() < 400 && (p.0 - x).abs() + (p.1 - y).abs() < 6.0);
                self.click = (!twice).then_some((now, (x, y)));
                match (ui.area(x, y, self.fixed), &self.seat) {
                    (Area::Edge(a, b), Some(s)) => {
                        use ResizeEdge::*;
                        let e = [[TopLeft, Top, TopRight], [Left, None, Right], [BottomLeft, Bottom, BottomRight]][(b + 1) as usize][(a + 1) as usize];
                        self.window.resize(s, serial, e);
                    }
                    (Area::Title, _) if twice => maximize(ui.hwnd, !is_max(ui.hwnd)),
                    (Area::Title, Some(s)) => {
                        // A click there closes an open text field, as on Windows.
                        ui.close_field(true);
                        self.window.move_(s, serial);
                    }
                    _ => ui.mouse_down(x, y, twice, held().2),
                }
            }
            _ => {}
        }
    }

    unsafe fn release(&mut self, button: u32) {
        let ui = ui();
        match button {
            0x110 => ui.mouse_up(held().0, held().2),
            0x111 => ui.mouse_right(self.at.0, self.at.1),
            // The buttons at the side of the mouse.
            0x113 | 0x116 => ui.act(Act::Back),
            0x114 | 0x115 => ui.act(Act::Forward),
            _ => {}
        }
    }

    unsafe fn on_key(&mut self, e: &KeyEvent) {
        let ui = ui();
        // These belong to the compositor.
        if self.logo {
            return;
        }
        let (ctrl, alt, shift) = held();
        let vk = key_of(e.keysym);
        if ui.field.is_none() {
            // Only Alt with left and right means something here.
            if let Some(k) = vk.filter(|k| !alt || [VK_LEFT, VK_RIGHT].contains(k)) {
                ui.key(k.0 as u32);
            }
            return;
        }
        if vk.is_some_and(|k| ui.field_key(k, ctrl && !alt)) {
            return;
        }
        let mut copy = None;
        let changed = SYS.with(|s| {
            let l = &mut *s.letters.borrow_mut();
            let mut go = |to: To| {
                l.go(to, shift);
                false
            };
            match vk {
                Some(VK_LEFT) => go(if ctrl { To::WordLeft } else { To::Left }),
                Some(VK_RIGHT) => go(if ctrl { To::WordRight } else { To::Right }),
                Some(VK_HOME) => go(To::Start),
                Some(VK_END) => go(To::End),
                Some(VK_BACK) => l.delete(if ctrl { To::WordLeft } else { To::Left }),
                Some(VK_DELETE) => l.delete(if ctrl { To::WordRight } else { To::Right }),
                Some(VK_Z) if ctrl => l.undo(),
                Some(k @ (VK_C | VK_X)) if ctrl => {
                    copy = Some(l.selected()).filter(|t| !t.is_empty());
                    k == VK_X && copy.is_some() && l.delete(To::Left)
                }
                _ if ctrl && !alt => false,
                _ => e.utf8.as_deref().is_some_and(|t| l.put(t)),
            }
        });
        if let Some(t) = copy {
            order(Do::Copy(vec![("text/plain;charset=utf-8", t.clone()), ("UTF8_STRING", t)]));
        }
        if ctrl && vk == Some(VK_V) {
            self.paste();
        }
        ui.read_field();
        if changed {
            ui.field_changed();
        }
    }

    /// The other program writes the text, so a thread waits for it.
    fn paste(&self) {
        let Some(o) = self.device.as_ref().and_then(|d| d.data().selection_offer()) else { return };
        let kind = o.with_mime_types(|m| ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"].into_iter().find(|k| m.iter().any(|x| x == k)));
        let Some(mut p) = kind.and_then(|k| o.receive(k.into()).ok()) else { return };
        std::thread::spawn(move || {
            let mut v = vec![];
            if (&mut p).take(100_000).read_to_end(&mut v).is_ok() {
                news(|n| n.pasted = Some(String::from_utf8_lossy(&v).into_owned()));
            }
        });
    }

    /// Bring the window to the front.
    fn to_front(&self, token: String, qh: &QueueHandle<Shell>) {
        // Hyprland only marks a window that asks for this, if the user did not set `misc:focus_on_activate`. But the user asked
        // for this window. The first form is for the settings in Lua, the second one for those before.
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            std::thread::spawn(|| {
                let forms = ["dispatch hl.dsp.focus({ window = \"class:^(openclip-ui)$\" })", "dispatch focuswindow class:^(openclip-ui)$"];
                if !forms.iter().any(|f| crate::ask::hyprland(f).is_some_and(|t| t.starts_with("ok"))) {
                    crate::log::note("Hyprland does not bring the window to the front".to_string());
                }
            });
            return;
        }
        let Some(a) = &self.activation else { return };
        let surface = self.window.wl_surface();
        if token.is_empty() {
            // Without the permission of the program in front, most desktops only mark the window. The last key or click in this
            // window is no permission: it is old, and sway refuses the wish completely then.
            let own = RequestData { app_id: Some("openclip-ui".into()), seat_and_serial: None, surface: None, udata: () };
            a.request_token(qh, own);
        } else {
            a.activate::<Shell>(surface, token);
        }
    }

    /// Timers, held keys and the news of the threads.
    unsafe fn work(&mut self, qh: &QueueHandle<Shell>) {
        let ui = ui();
        let n = std::mem::take(&mut *NEWS.lock().unwrap());
        if let Some(t) = n.show {
            self.to_front(t, qh);
        }
        n.recorder.into_iter().for_each(|w| ui.recorder_event(w));
        if n.worker {
            ui.worker_results();
        }
        if n.player {
            ui.player_event();
        }
        if let Some(t) = n.pasted.filter(|_| ui.field.is_some()) {
            if SYS.with(|s| s.letters.borrow_mut().put(&t)) {
                ui.read_field();
                ui.field_changed();
            }
        }
        let now = Instant::now();
        for nr in 1..6 {
            let mut t = SYS.with(|s| s.timers.get());
            let Some((when, ms)) = t[nr].filter(|t| t.0 <= now) else { continue };
            t[nr] = Some(((when + Duration::from_millis(ms as u64)).max(now), ms));
            SYS.with(|s| s.timers.set(t));
            // While something moves, each new picture makes its own step: see `frame`.
            if nr != 2 || !self.waits {
                ui.tick(nr as u32);
            }
        }
        if let Some((k, when)) = self.key.clone().filter(|k| k.1 <= now) {
            let pause = self.repeat.map_or(1000, |r| r.1);
            self.key = Some((k.clone(), when.max(now) + Duration::from_millis(pause as u64)));
            self.on_key(&k);
        }
    }

    /// The time until something must happen, also without news.
    fn rest(&self) -> Option<Duration> {
        let t = SYS.with(|s| s.timers.get());
        // The timer for movements has nothing to do while the compositor works on a picture.
        let t = t.iter().enumerate().filter(|(i, _)| *i != 2 || !self.waits).filter_map(|t| Some((*t.1)?.0));
        t.chain(self.key.as_ref().map(|k| k.1)).min().map(|t| t.saturating_duration_since(Instant::now()))
    }
}

/// The socket for a second start of this program.
fn socket() -> PathBuf {
    crate::os::runtime_file("openclip-ui.sock")
}

/// Wait for other starts of this program. They only want this window in front.
fn listen() -> std::io::Result<()> {
    use std::io::BufRead;
    let _ = std::fs::remove_file(socket());
    let l = std::os::unix::net::UnixListener::bind(socket())?;
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            let mut q = String::new();
            if std::io::BufReader::new((&s).take(1000)).read_line(&mut q).is_ok() {
                if let Some(t) = q.trim().strip_prefix("show") {
                    news(|n| n.show = Some(t.trim().into()));
                    let _ = s.write_all(b"ok\n");
                }
            }
        }
    });
    Ok(())
}

/// Open the window, and stay until the user closes it. Returns the exit code.
pub fn run() -> i32 {
    // For this window alone, not for the programs that it starts. Safe: there is no other thread yet.
    let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
    unsafe { std::env::remove_var("XDG_ACTIVATION_TOKEN") };
    // Two windows would write the same settings.
    let only = match crate::os::lock_file(&crate::os::runtime_file("openclip-ui.lock")) {
        Ok(f) => f,
        Err(e) if crate::os::is_in_use(&e) => {
            // The first one can be at its own start.
            for _ in 0..20 {
                if let Some(Ok(_)) = crate::ask::ask_at(&socket(), &format!("show {token}"), Some(Duration::from_secs(2))) {
                    return 0;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            eprintln!("openclip-ui: the window is open already, and it does not answer");
            return 1;
        }
        Err(e) => {
            eprintln!("openclip-ui: {e}");
            return 1;
        }
    };
    crate::log::open("window");
    if let Err(e) = listen() {
        crate::log::note(format!("No socket for the window: {e}"));
    }
    let r = open(only, token);
    if let Err(e) = &r {
        eprintln!("openclip-ui: {e}");
        crate::log::fault(format!("The window does not open: {e}"));
    }
    crate::log::finish(Duration::from_secs(1));
    r.is_err() as i32
}

/// `only`: the mark that there is one window. `token`: the permission to come to the front, if this start has one.
fn open(only: std::fs::File, token: String) -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland desktop here: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Shell>(&conn)?;
    let qh = queue.handle();
    let _ = WAKER.set(Waker::new()?);
    let compositor = CompositorState::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let window = XdgShell::bind(&globals, &qh)?.create_window(compositor.create_surface(&qh), WindowDecorations::RequestClient, &qh);
    window.set_title("OpenClip");
    window.set_app_id("openclip-ui");
    window.set_min_size(Some((MIN.0 as u32, MIN.1 as u32)));
    // A scale between whole numbers, for example 1.5. Both parts are necessary.
    let viewporter = SimpleGlobal::<WpViewporter, 1>::bind(&globals, &qh).ok();
    let fraction = globals.bind::<WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, ()).ok();
    let viewport = match (&viewporter, &fraction) {
        (Some(v), Some(f)) => {
            f.get_fractional_scale(window.wl_surface(), &qh, ());
            Some(v.get()?.get_viewport(window.wl_surface(), &qh, ()))
        }
        _ => None,
    };
    let film = film::Film::new(&globals, &qh, &compositor, window.wl_surface(), viewporter.as_ref());
    unsafe {
        start_media();
        UI = Box::into_raw(Box::new(Ui::new(1, Settings::load())?));
        ui().read_favs();
    }
    let mut sh = Shell {
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        pool: SlotPool::new((WIN.0 * WIN.1) as usize * 4 * 2, &shm)?,
        shm,
        compositor,
        window,
        viewporter,
        viewport,
        buffers: vec![],
        film,
        output: None,
        size: (WIN.0 as u32, WIN.1 as u32),
        dense: 1.0,
        ready: false,
        waits: false,
        fixed: false,
        full: false,
        end: false,
        seat: None,
        keyboard: None,
        pointer: None,
        icon: None,
        at: (-1.0, -1.0),
        click: None,
        serial: 0,
        alt: false,
        logo: false,
        repeat: Some((500, 33)),
        key: None,
        clipboard: DataDeviceManagerState::bind(&globals, &qh).ok(),
        device: None,
        ime: ime::Ime::new(&globals, &qh),
        activation: ActivationState::bind(&globals, &qh).ok(),
        copied: None,
        dragged: None,
    };
    // The compositor answers with the size.
    sh.window.commit();
    unsafe {
        ui().refresh();
        timer(1, 1, 1000);
        if let (Some(a), false) = (&sh.activation, token.is_empty()) {
            a.activate::<Shell>(sh.window.wl_surface(), token);
        }
        let r = run_loop(&conn, &mut queue, &qh, &mut sh);
        let _ = std::fs::remove_file(socket());
        r?;
        // Threads of the player end with it.
        ui().player = None;
        stay(&mut queue, &mut sh, only)
    }
}

/// On Wayland the clipboard is in the program that copied something, and a copy for Discord must still be there when the window
/// is closed. So the program stays without a window until somebody copies something else. A new start opens a new window.
unsafe fn stay(queue: &mut EventQueue<Shell>, sh: &mut Shell, only: std::fs::File) -> Result<(), Box<dyn std::error::Error>> {
    if sh.copied.is_none() {
        return Ok(());
    }
    sh.film = None;
    sh.window.wl_surface().attach(None, 0, 0);
    sh.window.commit();
    sh.pointer = None;
    if let Some(k) = sh.keyboard.take() {
        k.release();
    }
    queue.roundtrip(sh)?;
    drop(only);
    // This needs no pictures any more.
    sh.buffers.clear();
    sh.pool = SlotPool::new(4096, &sh.shm)?;
    let ui = ui();
    (ui.surf, ui.last_pic) = (None, None);
    ui.imgs.clear();
    crate::os::trim_memory();
    while sh.copied.is_some() {
        queue.blocking_dispatch(sh)?;
    }
    Ok(())
}

unsafe fn run_loop(conn: &Connection, queue: &mut EventQueue<Shell>, qh: &QueueHandle<Shell>, sh: &mut Shell) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::fd::AsRawFd;
    let wake = WAKER.get().unwrap().fd();
    loop {
        queue.dispatch_pending(sh)?;
        sh.work(qh);
        if sh.film(qh) && !ui().playing() {
            ui().player_event();
        }
        sh.orders(qh);
        if sh.end {
            return Ok(());
        }
        if sh.ready && !sh.waits {
            if SYS.with(|s| s.dirty.replace(false)) {
                ui().paint();
                sh.film_place(qh);
            }
            if SYS.with(|s| s.new.take()) {
                sh.show(qh);
                sh.film_end();
            }
        }
        let k = ui().scale / sh.dense as f32;
        sh.ime.iter_mut().for_each(|i| i.tell(k));
        // A picture can ask for more: then there is no time to sleep.
        let more = sh.ready && !sh.waits && SYS.with(|s| s.dirty.get()) || SYS.with(|s| !s.orders.borrow().is_empty());
        let _ = conn.flush();
        let Some(guard) = queue.prepare_read() else { continue };
        let mut f = [guard.connection_fd().as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        let ms = if more { 0 } else { sh.rest().into_iter().chain(sh.film_rest()).min().map_or(-1, |t| t.as_micros().div_ceil(1000).min(60_000) as i32) };
        libc::poll(f.as_mut_ptr(), 2, ms);
        if f[1].revents != 0 {
            let mut n = 0u64;
            libc::read(wake.as_raw_fd(), &mut n as *mut u64 as *mut _, 8);
        }
        if f[0].revents != 0 {
            guard.read()?;
        }
    }
}

impl CompositorHandler for Shell {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, s: &WlSurface, new: i32) {
        // Only without the protocol for other scales.
        if self.viewport.is_none() && s == self.window.wl_surface() {
            self.dense = new.max(1) as f64;
            self.resized();
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: wl_output::Transform) {}
    /// The compositor wants the next picture.
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, s: &WlSurface, _: u32) {
        if let Some(f) = self.film.as_mut().filter(|f| f.surface == *s) {
            f.asked();
        }
        if s == self.window.wl_surface() {
            self.waits = false;
            let ui = unsafe { ui() };
            if ui.mo.busy {
                unsafe { ui.step() };
            }
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, s: &WlSurface, o: &wl_output::WlOutput) {
        if s == self.window.wl_surface() {
            self.output = Some(o.clone());
        }
    }
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: &wl_output::WlOutput) {}
}

impl WindowHandler for Shell {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        order(Do::Close);
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, c: WindowConfigure, _: u32) {
        let ui = unsafe { ui() };
        let most = c.suggested_bounds.filter(|b| b.0 > 0 && b.1 > 0).unwrap_or((u32::MAX, u32::MAX));
        // Without a wish of the compositor the window keeps its size. The first one fits on the screen.
        let now = if self.ready { self.size } else { (self.size.0.min(most.0), self.size.1.min(most.1)) };
        let size = (c.new_size.0.map_or(now.0, |v| v.get()), c.new_size.1.map_or(now.1, |v| v.get()));
        SYS.with(|s| s.max.set(c.is_maximized() || c.is_tiled()));
        if SYS.with(|s| s.front.replace(c.is_activated())) != c.is_activated() {
            ui.redraw();
        }
        self.fixed = c.is_maximized() || c.is_tiled() || c.is_fullscreen();
        // The user can leave full screen with a key of the compositor.
        if self.full && !c.is_fullscreen() && ui.full.take().is_some() {
            ui.calm = true;
        }
        self.full = c.is_fullscreen();
        if size != self.size || !self.ready {
            (self.size, self.ready) = (size, true);
            self.resized();
        }
        // The compositor waits for a picture as the answer, also when it is the same one.
        self.waits = false;
        ui.redraw();
    }
}

impl PointerHandler for Shell {
    fn pointer_frame(&mut self, conn: &Connection, _: &QueueHandle<Self>, _: &WlPointer, events: &[PointerEvent]) {
        let own = self.window.wl_surface().clone();
        for e in events.iter().filter(|e| e.surface == own) {
            unsafe {
                match &e.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        if matches!(e.kind, PointerEventKind::Enter { .. }) {
                            self.icon = None;
                        }
                        self.at = self.place(e.position);
                        ui().mouse_move(self.at.0, self.at.1);
                    }
                    PointerEventKind::Leave { .. } => ui().mouse_gone(),
                    PointerEventKind::Press { button, serial, .. } => self.press(*button, *serial),
                    PointerEventKind::Release { button, .. } => self.release(*button),
                    PointerEventKind::Axis { vertical: v, .. } => {
                        // One step of a wheel has 120. A touchpad tells pixels.
                        let d = if v.value120 != 0 { v.value120 as f64 / 120.0 * 108.0 } else if v.discrete != 0 { v.discrete as f64 * 108.0 } else { v.absolute * 1.5 };
                        if d != 0.0 {
                            ui().wheel(-d as f32);
                        }
                    }
                }
            }
        }
        self.set_icon(conn);
    }
}

impl KeyboardHandler for Shell {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, _: &WlSurface, serial: u32, _: &[u32], _: &[Keysym]) {
        self.serial = serial;
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, _: &WlSurface, _: u32) {
        self.key = None;
        SYS.with(|s| s.held.set(Default::default()));
        ime::settle();
        // As on Windows: a field without the keys takes what is in it.
        unsafe { ui().close_field(true) };
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, serial: u32, e: KeyEvent) {
        self.serial = serial;
        unsafe { self.on_key(&e) };
        let held = key_of(e.keysym).is_some_and(|k| [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].contains(&k));
        if let Some((delay, _)) = self.repeat.filter(|_| !held) {
            self.key = Some((e, Instant::now() + Duration::from_millis(delay as u64)));
        }
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, _: u32, e: KeyEvent) {
        unsafe { self.on_key(&e) };
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, _: u32, e: KeyEvent) {
        self.key.take_if(|k| k.0.raw_code == e.raw_code);
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, _: u32, m: Modifiers, _: RawModifiers, _: u32) {
        (self.alt, self.logo) = (m.alt, m.logo);
        SYS.with(|s| s.held.set((m.ctrl, m.alt, m.shift)));
    }
    fn update_repeat_info(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, i: RepeatInfo) {
        self.repeat = match i {
            RepeatInfo::Repeat { rate, delay } => Some((delay, 1000 / rate.get().min(1000))),
            RepeatInfo::Disable => None,
        };
    }
}

impl SeatHandler for Shell {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: WlSeat, c: Capability) {
        if self.seat.is_none() {
            self.device = self.clipboard.as_ref().map(|c| c.get_data_device(qh, &seat));
            self.seat = Some(seat.clone());
            self.ime.iter_mut().for_each(|i| i.seat(Some(&seat), qh));
        }
        if c == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seats.get_keyboard(qh, &seat, None).ok();
        }
        if c == Capability::Pointer && self.pointer.is_none() {
            let s = self.compositor.create_surface(qh);
            self.pointer = self.seats.get_pointer_with_theme::<_, ()>(qh, &seat, self.shm.wl_shm(), s, ThemeSpec::default()).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat, c: Capability) {
        match c {
            Capability::Keyboard => drop(self.keyboard.take().map(|k| k.release())),
            Capability::Pointer => self.pointer = None,
            _ => {}
        }
    }
    fn remove_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, s: WlSeat) {
        if self.seat.take_if(|x| *x == s).is_some() {
            self.ime.iter_mut().for_each(|i| i.seat(None, qh));
        }
    }
}

fn write_to(mut to: WritePipe, v: &[(&'static str, String)], kind: &str) {
    if let Some(t) = v.iter().find(|k| k.0 == kind).map(|k| k.1.clone()) {
        // The other program reads when it wants.
        std::thread::spawn(move || to.write_all(t.as_bytes()));
    }
}

impl DataSourceHandler for Shell {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}
    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, s: &WlDataSource, kind: String, to: WritePipe) {
        if let Some(c) = self.copied.as_ref().filter(|c| c.0.inner() == s) {
            write_to(to, &c.1, &kind);
        } else if let Some(d) = self.dragged.as_ref().filter(|d| d.0.inner() == s) {
            write_to(to, &d.1, &kind);
        }
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, s: &WlDataSource) {
        self.copied.take_if(|c| c.0.inner() == s);
        self.dragged.take_if(|d| d.0.inner() == s);
    }
    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, s: &WlDataSource) {
        self.dragged.take_if(|d| d.0.inner() == s);
    }
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

// The window takes no files from other programs.
impl DataDeviceHandler for Shell {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64, _: &WlSurface) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
}

impl DataOfferHandler for Shell {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

impl OutputHandler for Shell {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ActivationHandler for Shell {
    type RequestUdata = ();
    fn new_token(&mut self, token: String, _: &RequestData<()>) {
        if let Some(a) = &self.activation {
            a.activate::<Shell>(self.window.wl_surface(), token);
        }
    }
}

impl ShmHandler for Shell {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Shell {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    sctk::registry_handlers!(OutputState, SeatState);
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Shell {
    fn event(sh: &mut Self, _: &wp_fractional_scale_v1::WpFractionalScaleV1, e: wp_fractional_scale_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = e {
            sh.dense = scale as f64 / 120.0;
            sh.resized();
        }
    }
}

sctk::reexports::client::delegate_noop!(Shell: WpViewporter);
sctk::reexports::client::delegate_noop!(Shell: WpViewport);
sctk::reexports::client::delegate_noop!(Shell: WpFractionalScaleManagerV1);
sctk::delegate_registry!(Shell);
sctk::delegate_dispatch2!(Shell);

impl AsMut<SimpleGlobal<WpViewporter, 1>> for Shell {
    fn as_mut(&mut self) -> &mut SimpleGlobal<WpViewporter, 1> {
        self.viewporter.as_mut().unwrap()
    }
}
