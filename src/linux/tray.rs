//! The icon in the bar and its menu, as a `StatusNotifierItem` over D-Bus. The bar draws both: waybar for example, with the
//! module "tray". Without such a bar the program works in the same way, and the command line does all of this.

use crate::app::{CMD_FOLDER, CMD_PAUSE, CMD_PICK, CMD_QUIT, CMD_RECORD, CMD_SAVE, CMD_SETTINGS, CMD_WINDOW, WM_APP_COMMAND};
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};

/// The icons have 40 x 40 pixels. The numbers are the places in `ICONS`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mark {
    /// White: recording.
    On = 0,
    /// Grey: not recording.
    Off = 1,
    /// Grey with pause bars in place of the triangle.
    Paused = 2,
    /// On a white tile: a clip was saved, or a recording goes on.
    Saved = 3,
}

/// The same pictures as in the `.ico` files, without a format: `assets/make-icons.py` writes both.
const ICONS: [&[u8]; 4] = [include_bytes!("../../assets/tray-on.argb"), include_bytes!("../../assets/tray-off.argb"), include_bytes!("../../assets/tray-paused.argb"), include_bytes!("../../assets/tray-saved.argb")];
const SIDE: i32 = 40;

/// What the bar shows now.
#[derive(Clone, PartialEq, Debug)]
pub struct Face {
    pub mark: Mark,
    pub tip: String,
    pub paused: bool,
    pub filming: bool,
    /// The length of the clip for "Save clip".
    pub length: String,
    /// The program with the window is there.
    pub window: bool,
}

/// What the bar gave with the last click: with it, the window may come to the front.
pub static TOKEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub struct Icon(Face);

fn command(what: usize, token: Option<String>) {
    *TOKEN.lock().unwrap() = token;
    crate::os::post(1, WM_APP_COMMAND, what);
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "openclip".into()
    }
    fn title(&self) -> String {
        "OpenClip".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![ksni::Icon { width: SIDE, height: SIDE, data: ICONS[self.0.mark as usize].to_vec() }]
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "OpenClip".into(), description: self.0.tip.clone(), ..Default::default() }
    }
    /// As on Windows, a click opens the window.
    fn activate(&mut self, _x: i32, _y: i32, token: Option<String>) {
        command(if self.0.window { CMD_WINDOW } else { CMD_FOLDER }, token);
    }
    /// The middle button.
    fn secondary_activate(&mut self, _x: i32, _y: i32, _token: Option<String>) {
        command(CMD_SAVE, None);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let line = |label: &str, what: usize, enabled: bool| {
            // One underscore would be the mark for a key.
            StandardItem { label: label.replace('_', "__"), enabled, activate: Box::new(move |_: &mut Self, token| command(what, token)), ..Default::default() }.into()
        };
        let f = &self.0;
        let mut all = if f.window { vec![line("Open OpenClip", CMD_WINDOW, true), MenuItem::Separator] } else { vec![] };
        all.extend([
            line(&format!("Save the last {}", f.length), CMD_SAVE, !f.paused),
            line(if f.filming { "Stop recording" } else { "Start recording" }, CMD_RECORD, true),
            line(if f.paused { "Resume replay" } else { "Pause replay" }, CMD_PAUSE, true),
            MenuItem::Separator,
            line("Choose the screen...", CMD_PICK, true),
            line("Clips folder", CMD_FOLDER, true),
            line("Settings file", CMD_SETTINGS, true),
            MenuItem::Separator,
            line("Quit", CMD_QUIT, true),
        ]);
        all
    }
}

/// The icon, or nothing when there is no D-Bus.
pub struct Tray(Option<Handle<Icon>>, Face);

impl Tray {
    pub fn new(face: Face) -> Tray {
        // The bar can start after this program. Then the icon comes at that moment.
        let h = Icon(face.clone()).assume_sni_available(true).spawn();
        Tray(h.map_err(|e| crate::log::note(format!("No icon in the bar: {e}"))).ok(), face)
    }

    /// Send only what is new.
    pub fn show(&mut self, face: Face) {
        if self.1 != face {
            self.1 = face.clone();
            if let Some(h) = &self.0 {
                h.update(|i| i.0 = face);
            }
        }
    }

    pub fn close(&mut self) {
        if let Some(h) = self.0.take() {
            h.shutdown().wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_complete() {
        for i in ICONS {
            assert_eq!(i.len(), (SIDE * SIDE * 4) as usize);
            // The first byte of a pixel is how solid it is: a corner is empty, and somewhere there is ink.
            assert!(i[0] == 0 && i.chunks_exact(4).any(|p| p[0] > 200));
        }
        assert!(ICONS.iter().enumerate().all(|(n, a)| ICONS[..n].iter().all(|b| a != b)));
    }
}
