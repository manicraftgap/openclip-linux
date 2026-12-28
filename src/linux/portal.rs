//! The permission to record the screen. A program on Wayland cannot read the screen by itself. It asks
//! `xdg-desktop-portal`, that shows a dialog of the compositor, and the user chooses a screen or a window there.
//!
//! The portal gives a token for the next time, and then there is no dialog. It is in `~/.local/state/openclip/screen-token`.
//! Each token works one time, and each answer has the next one. With Hyprland the user must allow this: with the box
//! "Remember this choice for future requests" in the dialog, or with `allow_token_by_default` in `xdph.conf`.

use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, ResponseError, Session};
use std::io::{Error, Result};
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// The way to the pictures.
pub struct Grant {
    pub fd: OwnedFd,
    pub node: u32,
    /// What the user chose, for the log.
    pub what: String,
    /// The portal showed this screen before, with the same permission.
    pub again: bool,
}

struct Open {
    portal: Screencast,
    session: Session<Screencast>,
    node: u32,
    what: String,
}

/// The permission stays while the program runs. So a change of the settings needs no new one.
static OPEN: Mutex<Option<Open>> = Mutex::new(None);
/// The dialog is open. The recorder waits for the user, and it does not hang.
static ASKS: AtomicBool = AtomicBool::new(false);
/// The user closed the dialog. It must not come back every two seconds.
static REFUSED: AtomicBool = AtomicBool::new(false);

pub const NO_CHOICE: &str = "no screen was chosen";

pub fn asks() -> bool {
    ASKS.load(Ordering::Relaxed)
}

pub fn refused() -> bool {
    REFUSED.load(Ordering::Relaxed)
}

fn token_path() -> std::path::PathBuf {
    crate::os::state_file("screen-token")
}

/// Get the way to the screen. It asks the user only when there is no token.
pub fn open() -> Result<Grant> {
    // One dialog at a time. A second recorder waits for the answer to the first one, and takes it over.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap();
    if refused() {
        return Err(Error::other(NO_CHOICE));
    }
    ASKS.store(true, Ordering::Relaxed);
    // Nobody may wait for `OPEN` while the user looks at the dialog.
    let old = OPEN.lock().unwrap().take();
    let r = zbus::block_on(async {
        let way = |o: Open, again: bool| async move {
            let fd = o.portal.open_pipe_wire_remote(&o.session, Default::default()).await?;
            let g = Grant { fd, node: o.node, what: o.what.clone(), again };
            *OPEN.lock().unwrap() = Some(o);
            Ok(g)
        };
        if let Some(o) = old {
            // The recorder starts again, with other settings for example.
            if let Ok(g) = way(o, true).await {
                return Ok(g);
            }
        }
        way(ask().await?, false).await
    });
    ASKS.store(false, Ordering::Relaxed);
    r.map_err(|e: ashpd::Error| match e {
        ashpd::Error::Response(ResponseError::Cancelled) => {
            REFUSED.store(true, Ordering::Relaxed);
            Error::other(NO_CHOICE)
        }
        e => Error::other(format!("xdg-desktop-portal: {e}")),
    })
}

async fn ask() -> ashpd::Result<Open> {
    let portal = Screencast::new().await?;
    let session = portal.create_session(Default::default()).await?;
    let token = std::fs::read_to_string(token_path()).ok().filter(|t| !t.trim().is_empty());
    // The pointer is a part of the picture. As a fact of its own (`METADATA`) Hyprland does not offer it.
    let cursor = portal.available_cursor_modes().await.unwrap_or(CursorMode::HIDDEN);
    let cursor = if cursor.contains(CursorMode::EMBEDDED) { CursorMode::EMBEDDED } else { CursorMode::HIDDEN };
    let wish = SelectSourcesOptions::default()
        .set_cursor_mode(cursor)
        .set_sources(portal.available_source_types().await.unwrap_or(SourceType::MONITOR) & (SourceType::MONITOR | SourceType::WINDOW))
        .set_multiple(false)
        .set_persist_mode(PersistMode::ExplicitlyRevoked)
        .set_restore_token(token.as_deref().map(str::trim));
    portal.select_sources(&session, wish).await?.response()?;
    let answer = portal.start(&session, None, Default::default()).await?.response()?;
    // The old token does not work any more.
    let _ = match answer.restore_token() {
        Some(t) => write_private(t),
        None => std::fs::remove_file(token_path()),
    };
    crate::log::note(if answer.restore_token().is_some() { "The portal gave a token: no dialog the next time" } else { "The portal gave no token: it asks again the next time" });
    let s = answer.streams().first().ok_or(ashpd::Error::NoResponse)?;
    let kind = if s.source_type() == Some(SourceType::WINDOW) { "window" } else { "screen" };
    let what = match (s.id(), s.position()) {
        (Some(id), _) if !id.is_empty() => format!("{kind} {id}"),
        (_, Some(p)) => format!("{kind} at {},{}", p.0, p.1),
        _ => kind.into(),
    };
    Ok(Open { node: s.pipe_wire_node_id(), what, portal, session })
}

/// Who has the token can record the screen, so it is only for the user.
fn write_private(token: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let p = token_path();
    let _ = std::fs::remove_file(&p);
    std::fs::File::options().write(true).create_new(true).mode(0o600).open(p)?.write_all(token.as_bytes())
}

/// Give the permission back. The next `open` starts from the beginning, with the token.
pub fn close() {
    if let Some(o) = OPEN.lock().unwrap().take() {
        let _ = zbus::block_on(o.session.close());
    }
}

/// The user wants to choose. The next `open` shows the dialog, also when there is a token.
pub fn forget() {
    close();
    let _ = std::fs::remove_file(token_path());
    REFUSED.store(false, Ordering::Relaxed);
}

/// The user starts the recording by hand: the dialog may come again.
pub fn again() {
    REFUSED.store(false, Ordering::Relaxed);
}
