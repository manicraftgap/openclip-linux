//! The Windows half of the window: its frame, its messages, the text field, and the way to the recorder. This was in ui.rs
//! before. linux/shell.rs has the same names for Wayland, and ui.rs uses only these names.

use super::*;
pub(super) use crate::app::{load_icon, wide, Mark, WINDOW_CLASS, UI_CLASS, WM_APP_EVENT, WM_APP_INFO, WM_APP_PAUSE, WM_APP_RELOAD, WM_APP_SAVE, WM_APP_STATUS};
pub(super) use crate::app::{autostart_is_on, set_autostart};
pub(super) use windows::core::{w, PCWSTR};
pub(super) use windows::Win32::Foundation::*;
pub(super) use windows::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmFlush, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE};
pub(super) use windows::Win32::Graphics::Gdi::*;
pub(super) use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_LITE, MF_VERSION};
pub(super) use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
pub(super) use windows::Win32::System::LibraryLoader::GetModuleHandleW;
pub(super) use windows::Win32::System::Ole::{OleFlushClipboard, OleInitialize, OleSetClipboard};
pub(super) use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
pub(super) use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
pub(super) use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
pub(super) use windows::Win32::UI::Input::KeyboardAndMouse::*;
pub(super) use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, ShellExecuteW, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
pub(super) use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
pub(super) use windows::Win32::UI::WindowsAndMessaging::*;

pub(super) const WM_PLAYER: u32 = WM_APP + 20;
pub(super) const WM_WORKER: u32 = WM_APP + 21;
pub(super) const EM_SETSEL: u32 = 0x00b1;
pub(super) const EM_GETSEL: u32 = 0x00b0;


/// For a library without clips.
pub(super) fn how_to_save(s: &Settings) -> String {
    s.keys_text()
}

/// Windows draws the video into the window like each other picture.
pub(super) unsafe fn hole(_: &Player, _: &Canvas, _: R, _: f32) -> bool {
    false
}

pub(super) fn size_of(p: &Player) -> Option<(u32, u32)> {
    p.frame.as_ref().map(|i| (i.w, i.h))
}

impl Ui {
    pub(super) unsafe fn hold_picture(&mut self) {}
}

/// Where deleted clips go.
pub(super) const TRASH: &str = "recycle bin";
pub(super) const CANNOT_PLAY: &str = "Windows cannot play this file";

/// The sound device that the user did not choose, and one that is gone.
pub(super) const NO_SOUND: &str = "Copied without sound: Windows cannot read the sound of this clip";
pub(super) const AUTO_DEVICE: &str = "Same as Windows";
pub(super) const GONE_DEVICE: &str = "Not connected, same as Windows";

pub(super) type Win = HWND;
/// No window: for the tests, and for the pictures for review.
pub(super) const NO_WIN: Win = HWND(std::ptr::null_mut());
/// The place of the window before full screen, and its style.
pub(super) type Place = (WINDOWPLACEMENT, RECT, i32);

/// The last answer of the recorder. It arrives while the window waits for it.
pub(super) static ANSWER: Mutex<String> = Mutex::new(String::new());

pub(super) fn local(t: SystemTime) -> SYSTEMTIME {
    let ns = t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
    let ft = FILETIME { dwLowDateTime: ns as u32, dwHighDateTime: (ns >> 32) as u32 };
    let (mut utc, mut loc) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        let _ = FileTimeToSystemTime(&ft, &mut utc);
        let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc);
    }
    loc
}

pub fn open_window(args: &[String]) {
    if let Ok(exe) = crate::app::exe() {
        let _ = std::process::Command::new(exe).args(args).spawn();
    }
}

/// False when animations are off in Windows. Then nothing moves here too.
pub fn animations() -> bool {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

/// Wait for the next picture of the screen.
pub unsafe fn next_frame() {
    if DwmFlush().is_err() {
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
}

pub(super) unsafe fn tray_window() -> Option<HWND> {
    #[cfg(test)]
    if let Some(h) = super::live::FAKE.with(|f| f.get()) {
        return Some(HWND(h as *mut _));
    }
    FindWindowW(WINDOW_CLASS, w!("OpenClip")).ok().filter(|h| !h.is_invalid())
}

/// Each thread that works for the window calls this first.
pub(super) fn start_thread() {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// The number of a window, for another thread. 0 = no window.
pub(super) fn id(w: Win) -> isize {
    w.0 as isize
}

/// A thread has a result for this window.
pub(super) fn tell_window(id: isize) {
    if id != 0 {
        let _ = unsafe { PostMessageW(HWND(id as *mut _), WM_WORKER, WPARAM(0), LPARAM(0)) };
    }
}

// ---------------------------------------------------------------- the window

pub(super) unsafe fn is_max(w: Win) -> bool {
    !w.is_invalid() && IsZoomed(w).as_bool()
}

pub(super) unsafe fn is_front(w: Win) -> bool {
    GetForegroundWindow() == w
}

pub(super) unsafe fn is_visible(w: Win) -> bool {
    IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool()
}

/// Draw the window again.
pub(super) fn dirty(w: Win) {
    let _ = unsafe { InvalidateRect(w, None, false) };
}

/// A part of the picture is new. Direct2D has shown it already.
pub(super) fn present(_: Win, _: &Surface, _: Option<R>) {}

pub(super) unsafe fn timer(w: Win, nr: usize, ms: u32) {
    SetTimer(w, nr, ms, None);
}

pub(super) unsafe fn no_timer(w: Win, nr: usize) {
    let _ = KillTimer(w, nr);
}

pub(super) unsafe fn close(w: Win) {
    let _ = PostMessageW(w, WM_CLOSE, WPARAM(0), LPARAM(0));
}

pub(super) unsafe fn appear(w: Win) {
    let _ = ShowWindow(w, SW_SHOW);
}

pub(super) unsafe fn minimize(w: Win) {
    let _ = ShowWindow(w, SW_MINIMIZE);
}

pub(super) unsafe fn maximize(w: Win, on: bool) {
    let _ = ShowWindow(w, if on { SW_MAXIMIZE } else { SW_RESTORE });
}

pub(super) unsafe fn focus(w: Win) {
    let _ = SetFocus(w);
}

/// Until `release_mouse` the window gets the mouse also outside.
pub(super) unsafe fn hold_mouse(w: Win) {
    SetCapture(w);
}

pub(super) unsafe fn release_mouse() {
    let _ = ReleaseCapture();
}

/// Are Ctrl, Alt and Shift down?
pub(super) unsafe fn held() -> (bool, bool, bool) {
    let held = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
    (held(VK_CONTROL), held(VK_MENU), held(VK_SHIFT))
}

pub(super) unsafe fn copy_file(p: &Path) -> bool {
    media::data_object(p).and_then(|d| OleSetClipboard(&d)).and_then(|_| OleFlushClipboard()).is_ok()
}

pub(super) unsafe fn open_folder(w: Win, p: &Path) {
    let t = wide(&p.display().to_string());
    ShellExecuteW(w, w!("open"), PCWSTR(t.as_ptr()), None, None, SW_SHOWNORMAL);
}

/// Handle the messages that wait. Only for the pictures for review.
pub(super) unsafe fn pump() {
    let mut m = MSG::default();
    while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
        DispatchMessageW(&m);
    }
}

// ---------------------------------------------------------------- the text field

/// A field of Windows with this text. `most`: so many letters fit in.
pub(super) unsafe fn edit_open(w: Win, text: &str, most: usize, at: (i32, i32, i32, i32)) -> Option<Win> {
    let t = wide(text);
    let style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x0080); // ES_AUTOHSCROLL
    let e = CreateWindowExW(WINDOW_EX_STYLE(0), w!("EDIT"), PCWSTR(t.as_ptr()), style, at.0, at.1, at.2, at.3, w, HMENU(1 as *mut _), None, None).ok()?;
    // It has no visible area: the window draws the text.
    SetWindowRgn(e, CreateRectRgn(0, 0, 0, 0), false);
    SendMessageW(e, 0x00c5, WPARAM(most), LPARAM(0)); // EM_SETLIMITTEXT
    Some(e)
}

pub(super) unsafe fn edit_select(e: Win, from: u32, to: u32) {
    SendMessageW(e, EM_SETSEL, WPARAM(from as usize), LPARAM(to as isize));
}

pub(super) unsafe fn edit_selection(e: Win) -> (u32, u32) {
    let mut s = (0u32, 0u32);
    SendMessageW(e, EM_GETSEL, WPARAM(&mut s.0 as *mut u32 as usize), LPARAM(&mut s.1 as *mut u32 as isize));
    s
}

pub(super) unsafe fn edit_text(e: Win) -> String {
    let mut b = [0u16; 260];
    let n = GetWindowTextW(e, &mut b);
    String::from_utf16_lossy(&b[..n as usize])
}

/// The text as the window draws it, its selection, and the letters of an input method in it. Windows shows those by itself.
pub(super) unsafe fn edit_view(e: Win) -> (String, (u32, u32), (u32, u32)) {
    (edit_text(e), edit_selection(e), (0, 0))
}

pub(super) unsafe fn edit_set(e: Win, text: &str) {
    let t = wide(text);
    let _ = SetWindowTextW(e, PCWSTR(t.as_ptr()));
}

pub(super) unsafe fn edit_close(e: Win) {
    let _ = DestroyWindow(e);
}

/// The caret blinks with this time in ms. None = it does not blink.
pub(super) unsafe fn blink_time() -> Option<u32> {
    Some(GetCaretBlinkTime()).filter(|b| *b != 0 && *b != u32::MAX)
}

// ---------------------------------------------------------------- the recorder

pub(super) unsafe fn rec_runs() -> bool {
    tray_window().is_some()
}

/// 0 = it does not run, 1 = it starts, 2 = it records, 3 = it cannot record now, 4 = paused.
pub(super) unsafe fn rec_state() -> isize {
    tray_window().map_or(0, |t| SendMessageW(t, WM_APP_STATUS, WPARAM(0), LPARAM(0)).0)
}

/// One more than the value, or 0: 1 = ms in the replay, 2 = keys that another program has, 3 = KB in the replay,
/// 5 = ms of the recording, 6 = its key belongs to another program.
pub(super) unsafe fn rec_info(n: usize) -> isize {
    tray_window().map_or(0, |t| SendMessageW(t, WM_APP_INFO, WPARAM(n), LPARAM(0)).0)
}

/// The technical values, one in each line.
pub(super) unsafe fn rec_values(w: Win) -> String {
    ANSWER.lock().unwrap().clear();
    if let Some(t) = tray_window() {
        SendMessageW(t, WM_APP_INFO, WPARAM(4), LPARAM(w.0 as isize));
    }
    ANSWER.lock().unwrap().clone()
}

pub(super) unsafe fn rec_order(o: Order) {
    let Some(t) = tray_window() else { return };
    let (what, value) = match o {
        Order::Save => (WM_APP_SAVE, 0),
        Order::Pause => (WM_APP_PAUSE, 0),
        Order::Record => (crate::app::WM_APP_COMMAND, crate::app::CMD_RECORD),
        Order::Reload => (WM_APP_RELOAD, 0),
    };
    let _ = PostMessageW(t, what, WPARAM(value), LPARAM(0));
}

// ---------------------------------------------------------------- messages

impl Ui {
    pub(super) unsafe fn paint(&mut self) {
        let mut rc = RECT::default();
        let _ = GetClientRect(self.hwnd, &mut rc);
        let (pw, ph) = ((rc.right).max(1) as u32, (rc.bottom).max(1) as u32);
        (self.w, self.h) = (pw as f32 / self.scale, ph as f32 / self.scale);
        let s = match self.surf.take() {
            Some(s) => {
                if let Some(h) = &s.hwnd_rt {
                    let now = h.GetPixelSize();
                    if (now.width, now.height) != (pw, ph) {
                        let _ = h.Resize(&windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U { width: pw, height: ph });
                    }
                }
                s
            }
            None => match Surface::for_window(&self.g, self.hwnd, pw, ph, self.scale * 96.0) {
                Ok(s) => s,
                Err(_) => return,
            },
        };
        let g = &*(&self.g as *const Gfx);
        s.rt.BeginDraw();
        self.draw(&s.canvas(g));
        // After a graphics driver reset, the next paint makes a new surface.
        if s.rt.EndDraw(None, None).is_ok() {
            self.surf = Some(s);
        } else {
            self.redraw();
        }
        if self.mo.busy {
            self.animate();
        }
        if !self.spin_on && self.spins() {
            self.spin_on = true;
            SetTimer(self.hwnd, 3, 33, None);
        }
    }

    /// The window without borders over the whole screen, and back.
    /// Only the size changes, in one step. The view, the player and all places stay as they are.
    pub(super) unsafe fn full_screen(&mut self) {
        let corner = |h: HWND| {
            let mut p = POINT::default();
            let _ = ClientToScreen(h, &mut p);
            (p.x as f32, p.y as f32)
        };
        let (from, was) = (self.video_at, corner(self.hwnd));
        // Windows must not add its own movement.
        let quick = |on: bool| {
            let v = BOOL(on as i32);
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &v as *const _ as *const _, 4);
        };
        let how = SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_NOCOPYBITS;
        quick(true);
        self.calm = true;
        if let Some((old, q, style)) = self.full.take() {
            SetWindowLongW(self.hwnd, GWL_STYLE, style);
            if old.showCmd == SW_SHOWMAXIMIZED.0 as u32 {
                let _ = SetWindowPlacement(self.hwnd, &old);
            }
            let _ = SetWindowPos(self.hwnd, None, q.left, q.top, q.right - q.left, q.bottom - q.top, how | SWP_NOZORDER);
        } else {
            let mut old = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let mut m = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let mut now = RECT::default();
            if GetWindowPlacement(self.hwnd, &mut old).is_err() || GetWindowRect(self.hwnd, &mut now).is_err() || !GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut m).as_bool() {
                return quick(false);
            }
            let style = GetWindowLongW(self.hwnd, GWL_STYLE);
            self.full = Some((old, now, style));
            self.moved = Instant::now();
            SetWindowLongW(self.hwnd, GWL_STYLE, style & !((WS_OVERLAPPEDWINDOW | WS_MAXIMIZE).0 as i32));
            let q = m.rcMonitor;
            let _ = SetWindowPos(self.hwnd, HWND_TOP, q.left, q.top, q.right - q.left, q.bottom - q.top, how);
        }
        quick(false);
        let now = corner(self.hwnd);
        self.grow = Some((r(from.x + (was.0 - now.0) / self.scale, from.y + (was.1 - now.1) / self.scale, from.w, from.h), Instant::now()));
        // The new picture comes at once. Else Windows shows the old one in the wrong size.
        self.redraw();
        let _ = UpdateWindow(self.hwnd);
    }

    pub(super) unsafe fn browse(&mut self) {
        let Ok(dialog) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else { return };
        let _ = dialog.SetOptions(FOS_PICKFOLDERS);
        if dialog.Show(self.hwnd).is_err() {
            return; // cancelled
        }
        let Ok(p) = dialog.GetResult().and_then(|i| i.GetDisplayName(SIGDN_FILESYSPATH)) else { return };
        let path = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        if !path.is_empty() {
            let mut n = self.s.clone();
            n.folder = path.into();
            self.apply(n);
        }
    }

    /// Ask for the program file of a game.
    pub(super) unsafe fn browse_game(&mut self) {
        let Ok(dialog) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else { return };
        let _ = dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("Programs"), pszSpec: w!("*.exe") }]);
        if dialog.Show(self.hwnd).is_err() {
            return; // cancelled
        }
        let Ok(p) = dialog.GetResult().and_then(|i| i.GetDisplayName(SIGDN_FILESYSPATH)) else { return };
        let path = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        if path.to_lowercase().ends_with(".exe") {
            let name = games::name_of(&path, &games::known_path());
            self.act(Act::GameAdd(path, name));
        }
    }
}

pub(super) fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xffff) as i16 as i32, (lp.0 >> 16 & 0xffff) as i16 as i32)
}

pub(super) unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if UI.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let ui = &mut *UI;
    let scale = ui.scale;
    match msg {
        WM_NCCALCSIZE if wp.0 == 1 => {
            // The whole window is ours, so Windows draws no line around it. `WM_NCHITTEST` makes the edges.
            if ui.full.is_none() && IsZoomed(hwnd).as_bool() {
                // A maximized window is larger than the screen by its edges.
                let p = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                let d = GetDpiForWindow(hwnd);
                let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, d);
                let (x, y) = (GetSystemMetricsForDpi(SM_CXSIZEFRAME, d) + pad, GetSystemMetricsForDpi(SM_CYSIZEFRAME, d) + pad);
                let q = &mut p.rgrc[0];
                (q.left, q.top, q.right, q.bottom) = (q.left + x, q.top + y, q.right - x, q.bottom - y);
            }
            return LRESULT(0);
        }
        WM_NCHITTEST => {
            let d = DefWindowProcW(hwnd, msg, wp, lp);
            if d.0 != HTCLIENT as isize {
                return d;
            }
            let (sx, sy) = xy(lp);
            let mut p = POINT { x: sx, y: sy };
            let _ = ScreenToClient(hwnd, &mut p);
            let (x, y) = (p.x as f32 / scale, p.y as f32 / scale);
            let area = match ui.area(x, y, ui.full.is_some() || IsZoomed(hwnd).as_bool()) {
                Area::Edge(-1, -1) => HTTOPLEFT,
                Area::Edge(1, -1) => HTTOPRIGHT,
                Area::Edge(-1, 1) => HTBOTTOMLEFT,
                Area::Edge(1, 1) => HTBOTTOMRIGHT,
                Area::Edge(-1, _) => HTLEFT,
                Area::Edge(_, -1) => HTTOP,
                Area::Edge(1, _) => HTRIGHT,
                Area::Edge(..) => HTBOTTOM,
                Area::Title => HTCAPTION,
                Area::Inside => HTCLIENT,
            };
            return LRESULT(area as isize);
        }
        WM_GETMINMAXINFO => {
            let m = &mut *(lp.0 as *mut MINMAXINFO);
            // A small screen can be smaller than that.
            let q = work_area();
            m.ptMinTrackSize = POINT { x: ((MIN.0 * scale).ceil() as i32).min(q.right - q.left), y: ((MIN.1 * scale).ceil() as i32).min(q.bottom - q.top) };
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            ui.paint();
            let _ = ValidateRect(hwnd, None);
        }
        WM_SIZE => {
            ui.redraw();
        }
        WM_DPICHANGED => {
            ui.scale = (wp.0 & 0xffff) as f32 / 96.0;
            ui.surf = None;
            let q = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, q.left, q.top, q.right - q.left, q.bottom - q.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            let mut e = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut e);
            ui.mouse_move(x as f32 / scale, y as f32 / scale);
        }
        WM_SETCURSOR if lp.0 as u32 & 0xffff == HTCLIENT => {
            let id = match ui.pointer() {
                Pointer::Text => IDC_IBEAM,
                Pointer::UpDown => IDC_SIZENS,
                Pointer::Sides => IDC_SIZEWE,
                Pointer::Arrow => IDC_ARROW,
            };
            SetCursor(LoadCursorW(None, id).unwrap_or_default());
            return LRESULT(1);
        }
        // The balls in the save button turn only in the active window.
        WM_ACTIVATE => {
            ui.redraw();
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_APP_EVENT => ui.recorder_event(wp.0),
        WM_DISPLAYCHANGE => {
            ui.screens = screens::list();
            ui.redraw();
        }
        WM_MOUSELEAVE => ui.mouse_gone(),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = xy(lp);
            ui.mouse_down(x as f32 / scale, y as f32 / scale, msg == WM_LBUTTONDBLCLK, wp.0 & 0x0004 != 0);
        }
        WM_LBUTTONUP => ui.mouse_up(wp.0 & 0x0008 != 0, wp.0 & 0x0004 != 0),
        WM_RBUTTONUP => {
            let (x, y) = xy(lp);
            ui.mouse_right(x as f32 / scale, y as f32 / scale);
        }
        // A mouse button as a key for clips. Its "button up" must not go back in the views.
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK | WM_XBUTTONDOWN | WM_XBUTTONDBLCLK if ui.capture_key.is_some() => {
            ui.key_mouse = true;
            ui.key(if matches!(msg, WM_MBUTTONDOWN | WM_MBUTTONDBLCLK) { 4 } else { 4 + (wp.0 >> 16 & 0xffff) as u32 });
        }
        WM_MBUTTONUP => ui.key_mouse = false,
        WM_XBUTTONUP if std::mem::take(&mut ui.key_mouse) || ui.s.keys().iter().chain(&ui.s.record()).any(|k| k.vk == 4 + (wp.0 >> 16 & 0xffff) as u32) => {}
        WM_XBUTTONUP => ui.act(if wp.0 >> 16 & 0xffff == 1 { Act::Back } else { Act::Forward }),
        WM_MOUSEWHEEL => ui.wheel((wp.0 >> 16) as u16 as i16 as f32 * 0.9),
        WM_KEYDOWN => ui.key(wp.0 as u32),
        WM_SYSKEYDOWN if ui.capture_key.is_some() || [VK_LEFT.0, VK_RIGHT.0].contains(&(wp.0 as u16)) => ui.key(wp.0 as u32),
        WM_COMMAND => {
            // 0x300 = the text changed, 0x200 = the field lost the focus
            if ui.field.is_some() {
                ui.read_field();
                match wp.0 >> 16 {
                    0x300 => ui.field_changed(),
                    0x200 => ui.close_field(true),
                    _ => {}
                }
            }
        }
        WM_TIMER => ui.tick(wp.0 as u32),
        WM_PLAYER => ui.player_event(),
        WM_WORKER => ui.worker_results(),
        // The technical values. Only from the recorder.
        WM_COPYDATA => {
            let d = &*(lp.0 as *const windows::Win32::System::DataExchange::COPYDATASTRUCT);
            if d.dwData == crate::app::DATA_STATS && d.cbData < 100_000 && !d.lpData.is_null() && tray_window().map_or(false, |t| t.0 as usize == wp.0) {
                let t = std::slice::from_raw_parts(d.lpData as *const u8, d.cbData as usize);
                *ANSWER.lock().unwrap() = String::from_utf8_lossy(t).into_owned();
            }
        }
        WM_CLOSE if ui.must_wait() => {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        // The user opened the window again.
        WM_SHOWWINDOW if wp.0 == 1 => {
            ui.closing = false;
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_DESTROY => {
            ui.player = None;
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

/// The screen without the taskbar.
pub(super) unsafe fn work_area() -> RECT {
    let mut q = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
    let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut q as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    q
}

pub(super) unsafe fn start_media() {
    let _ = OleInitialize(None);
    let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
}

/// `updated` = the first start after an update.
pub fn run(updated: bool) {
    unsafe {
        // Only one window. A second start shows the first one.
        if let Some(old) = FindWindowW(UI_CLASS, None).ok().filter(|h| !h.is_invalid()) {
            if IsIconic(old).as_bool() {
                let _ = ShowWindow(old, SW_RESTORE);
            }
            if !IsWindowVisible(old).as_bool() {
                let _ = ShowWindow(old, SW_SHOW);
            }
            let _ = SetForegroundWindow(old);
            return;
        }
        update::clean(true);
        let Some(hwnd) = create() else { return };
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        if updated {
            (*UI).say(&format!("Updated to {}", update::VERSION));
        }
        if (*UI).s.updates {
            (*UI).look_for_update();
        }

        run_loop(hwnd, None);
        // From here on no file changes its place any more.
        let _files = update::FILES.lock();
        // The user closed the window during a recording: the new version comes with the next start of the program.
        if (*UI).restart && (*UI).film.is_none() {
            update::restart((*UI).state);
        }
    }
}

/// The main loop. `until` is only for tests.
pub(super) unsafe fn run_loop(hwnd: HWND, until: Option<Instant>) {
        let mut msg = MSG::default();
        let mut last = Instant::now();
        while until.map_or(true, |u| Instant::now() < u) {
            // While something moves: one picture for each picture of the screen. Else the program sleeps.
            if (*UI).mo.busy && !IsIconic(hwnd).as_bool() {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        return;
                    }
                    // This loop makes the steps itself. The timer is for the time without this loop, for example while the window moves.
                    if msg.message == WM_TIMER && msg.wParam.0 == 2 {
                        continue;
                    }
                    handle(hwnd, &msg);
                }
                (*UI).step();
                let _ = UpdateWindow(hwnd);
                // 120 pictures per second are enough. A 240 Hz screen would double the work.
                let t = Instant::now();
                next_frame();
                if last.elapsed().as_secs_f32() < 0.006 && t.elapsed().as_secs_f32() < 0.006 {
                    next_frame();
                }
                last = Instant::now();
            } else if GetMessageW(&mut msg, None, 0, 0).as_bool() {
                handle(hwnd, &msg);
            } else {
                return;
            }
        }
}

pub(super) unsafe fn handle(_: HWND, msg: &MSG) {
    let ui = &mut *UI;
    if let Some((e, _)) = ui.field.filter(|f| f.0 == msg.hwnd) {
        if msg.message == WM_KEYDOWN {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0 && GetKeyState(VK_MENU.0 as i32) >= 0;
            if ui.field_key(VIRTUAL_KEY(msg.wParam.0 as u16), ctrl) {
                return;
            }
        }
        let _ = TranslateMessage(msg);
        DispatchMessageW(msg);
        if ui.field.map_or(false, |f| f.0 == e) {
            ui.read_field();
        }
        return;
    }
    let _ = TranslateMessage(msg);
    DispatchMessageW(msg);
}

/// Make the window. It is not visible yet.
pub(super) unsafe fn create() -> Option<HWND> {
    start_media();
    let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let class = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: UI_CLASS,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        hIcon: load_icon(Mark::App, GetSystemMetrics(SM_CXICON)),
        ..Default::default()
    };
    RegisterClassW(&class);
    let Ok(hwnd) = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        UI_CLASS,
        w!("OpenClip"),
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        1080,
        700,
        None,
        None,
        instance,
        None,
    ) else {
        return None;
    };
    let Ok(mut ui) = Ui::new(hwnd, Settings::load()) else { return None };
    ui.scale = GetDpiForWindow(hwnd) as f32 / 96.0;
    let scale = ui.scale;
    UI = Box::into_raw(Box::new(ui));
    (*UI).read_favs();
    let on = BOOL(1);
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as *const _, 4);
    // Windows keeps its shadow around the window, but draws no line. Windows 11 has a colour for that line.
    let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 1, cyBottomHeight: 0 });
    let none = 0xffff_fffeu32;
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as *const _, 4);
    // The new size also makes Windows ask for the frame again (WM_NCCALCSIZE).
    let q = work_area();
    let (sw, sh) = (q.right - q.left, q.bottom - q.top);
    let (w, h) = (((WIN.0 * scale) as i32).min(sw), ((WIN.1 * scale) as i32).min(sh));
    let _ = SetWindowPos(hwnd, None, q.left + (sw - w) / 2, q.top + (sh - h) / 2, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    let ui = &mut *UI;
    ui.refresh();
    SetTimer(hwnd, 1, 1000, None);
    Some(hwnd)
}
