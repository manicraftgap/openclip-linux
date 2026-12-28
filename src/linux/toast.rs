//! The popup: "Clip saved" and other short messages. The notification program of the desktop shows it, for example mako.
//! This is one call over D-Bus, and D-Bus is here already for the portal and the tray icon.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use zbus::wire::Variant;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Saved,
    Failed,
    Ready,
    /// The recorder does not work.
    Stopped,
    /// It works again.
    Again,
    /// The user closed the dialog of the portal.
    NoScreen,
    /// The compositor sent no picture yet.
    Nothing,
    /// A recording from start to stop: it begins, it is saved, the disk is full, it is not saved.
    Filming,
    Filmed,
    FilmFull,
    FilmFailed,
    FilmKept,
}

impl Kind {
    /// Something did not work.
    fn bad(self) -> bool {
        !matches!(self, Kind::Saved | Kind::Ready | Kind::Again | Kind::Filming | Kind::Filmed)
    }

    /// The same words as on Windows.
    fn text(self) -> (&'static str, &'static str) {
        match self {
            Kind::Saved => ("Clip saved", ""),
            Kind::Failed => ("Clip not saved", "Check the save folder"),
            Kind::Ready => ("Replay is on", ""),
            Kind::Stopped => ("Replay stopped", "It starts again by itself"),
            Kind::Again => ("Replay is on again", "The buffer starts from zero"),
            Kind::Nothing => ("No clip yet", "Nothing on the screen changed since the start"),
            Kind::NoScreen => ("Replay is paused", "No screen was chosen. Resume the replay to choose one"),
            Kind::Filming => ("Recording started", "openclip --record stops it"),
            Kind::Filmed => ("Recording saved", ""),
            Kind::FilmFull => ("Recording stopped", "It is saved. The disk is full"),
            Kind::FilmKept => ("Recording not ready yet", "It is safe. OpenClip tries again"),
            Kind::FilmFailed => ("Recording not possible", "Check the save folder"),
        }
    }
}

/// Show it. `more`: the name of the clip, or another text for the second line. A new popup takes the place of the last one.
/// This does not wait for the other program.
pub fn show(kind: Kind, more: Option<String>) {
    static LAST: AtomicU32 = AtomicU32::new(0);
    std::thread::spawn(move || {
        let r = zbus::block_on(send(LAST.load(Ordering::Relaxed), kind, more));
        match r {
            Ok(id) => LAST.store(id, Ordering::Relaxed),
            Err(e) => crate::log::note(format!("No popup for {kind:?}: {e}")),
        }
    });
}

async fn send(last: u32, kind: Kind, more: Option<String>) -> zbus::Result<u32> {
    const NAME: &str = "org.freedesktop.Notifications";
    let (title, text) = kind.text();
    let hints: HashMap<&str, Variant> = HashMap::from([
        ("urgency", Variant::from(1u8)),
        ("desktop-entry", Variant::from("openclip")),
        // Good news need no place in the list of old messages.
        ("transient", Variant::from(!kind.bad())),
    ]);
    let body = more.unwrap_or(text.into());
    let bus = zbus::Connection::session().await?;
    let icon = if kind.bad() { "dialog-warning" } else { "media-record" };
    let message = ("OpenClip", last, icon, title, body, Vec::<&str>::new(), hints, if kind.bad() { 8000 } else { 4000i32 });
    bus.call_method(Some(NAME), "/org/freedesktop/Notifications", Some(NAME), "Notify", &message).await?.body().deserialize()
}
