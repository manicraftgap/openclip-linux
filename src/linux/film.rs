//! The video on a surface of its own below the window (`wl_subsurface`). The window has a hole there (`Canvas::hole`), so
//! everything of the window still lies on top: the controls, menus and messages. The compositor makes the video larger or
//! smaller, and no picture of it goes through paint.rs.
//!
//! Three rules hold this together:
//! * The surface below gets its picture before the window gets its hole, and it goes away after the hole is closed.
//! * The place of the surface changes together with the window: Wayland takes it over with the next picture of the window.
//! * The surface is larger than the hole. Hyprland makes round corners on each surface of a window. Without a border the
//!   corners of the video would be missing, and the desktop would show through. The border is clear: a window that is a little
//!   transparent (`opacity` in Hyprland, or while it opens) would show a dark frame around the clip and below its title.

use super::*;
use crate::media::{Core, EDGE, Reel};
use crate::paint::Q;
use sctk::dispatch2::Dispatch2;
use sctk::reexports::client::protocol::{wl_buffer, wl_buffer::WlBuffer, wl_shm_pool::WlShmPool, wl_subsurface::WlSubsurface};
use sctk::subcompositor::SubcompositorState;

pub struct Film {
    pub surface: WlSurface,
    sub: WlSubsurface,
    viewport: WpViewport,
    /// The pictures of the open clip, as the compositor knows them.
    reel: Option<(Arc<Reel>, Vec<WlBuffer>)>,
    /// There is a picture on the surface.
    on: bool,
    /// The compositor did not ask for the next picture yet, since this moment.
    waits: Option<Instant>,
    /// It asked just now: this is the begin of a refresh.
    fresh: bool,
    /// Where it is, and which part of the picture.
    place: Option<([i32; 4], [f64; 4])>,
}

/// After this time the compositor will not ask any more: for example nothing of the surface was visible.
const LONG: Duration = Duration::from_millis(200);
/// The border behind the window, in the units of the desktop. Larger than each round corner that people use.
const BORDER: f32 = 48.0;

/// For the messages of a picture: whose it is, and its number.
struct Owner(Arc<Core>, usize);

impl Dispatch2<WlBuffer, Shell> for Owner {
    fn event(&self, _: &mut Shell, _: &WlBuffer, e: wl_buffer::Event, _: &Connection, _: &QueueHandle<Shell>) {
        if let wl_buffer::Event::Release = e {
            self.0.release(self.1);
        }
    }
}

struct Quiet;

impl Dispatch2<WlShmPool, Shell> for Quiet {
    fn event(&self, _: &mut Shell, _: &WlShmPool, _: <WlShmPool as sctk::reexports::client::Proxy>::Event, _: &Connection, _: &QueueHandle<Shell>) {}
}

impl Film {
    /// None: the compositor cannot do it, or the user does not want it. Then the window draws the video itself.
    pub fn new(globals: &sctk::reexports::client::globals::GlobalList, qh: &QueueHandle<Shell>, compositor: &CompositorState, parent: &WlSurface, viewporter: Option<&SimpleGlobal<WpViewporter, 1>>) -> Option<Film> {
        if std::env::var_os("OPENCLIP_NO_SUBSURFACE").is_some() {
            return None;
        }
        let viewporter = viewporter?.get().ok()?;
        let all = SubcompositorState::bind(compositor.wl_compositor().clone(), globals, qh).ok()?;
        // The mouse belongs to the window.
        let nothing = sctk::compositor::Region::new(compositor).ok()?;
        let (sub, surface) = all.create_subsurface(parent.clone(), qh);
        surface.set_input_region(Some(nothing.wl_region()));
        sub.place_below(parent);
        // The video has its own rhythm.
        sub.set_desync();
        let viewport = viewporter.get_viewport(&surface, qh, ());
        media::BELOW.store(true, Ordering::Relaxed);
        Some(Film { surface, sub, viewport, reel: None, on: false, waits: None, fresh: false, place: None })
    }

    pub fn asked(&mut self) {
        (self.waits, self.fresh) = (None, true);
    }

    /// Bring a picture to the surface.
    fn show(&mut self, (reel, n): (Arc<Reel>, usize), core: Arc<Core>, shm: &Shm, qh: &QueueHandle<Shell>) {
        let (w, h) = reel.size();
        if self.reel.as_ref().is_none_or(|r| !Arc::ptr_eq(&r.0, &reel)) {
            self.reel.take().iter().flat_map(|r| &r.1).for_each(|b| b.destroy());
            let pool = shm.wl_shm().create_pool(reel.fd(), reel.bytes() as i32, qh, Quiet);
            let all = (0..reel.count).map(|i| pool.create_buffer((i * reel.one()) as i32, w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888, qh, Owner(core.clone(), i))).collect();
            pool.destroy();
            self.reel = Some((reel.clone(), all));
            self.place = None;
        }
        self.surface.attach(Some(&self.reel.as_ref().unwrap().1[n]), 0, 0);
        let (from, more) = ((reel.pad - EDGE) as i32, 2 * EDGE as i32);
        self.surface.damage_buffer(from, from, reel.w as i32 + more, reel.h as i32 + more);
        if self.place.is_none() {
            // Until the window has its hole, this is one point behind it.
            self.viewport.set_source(reel.pad as f64, reel.pad as f64, 1.0, 1.0);
            self.viewport.set_destination(1, 1);
        }
        self.surface.frame(qh, FrameCallbackData(self.surface.clone()));
        self.surface.commit();
        (self.on, self.waits) = (true, Some(Instant::now()));
    }

    /// The hole of the window is at `q`, in the units of the desktop, and `part` of it is visible.
    fn put(&mut self, q: Q, part: Q, window: (u32, u32)) {
        let Some((reel, _)) = &self.reel else { return };
        let k = (reel.w as f32 / (q.r - q.l), reel.h as f32 / (q.b - q.t));
        // It never comes out behind the window.
        let more = |k: f32| BORDER.min(reel.pad as f32 / k - 2.0).max(0.0);
        let (mx, my) = (more(k.0), more(k.1));
        let l = (part.l - mx).max(0.0).floor() as i32;
        let t = (part.t - my).max(0.0).floor() as i32;
        let r = (part.r + mx).min(window.0 as f32).ceil() as i32;
        let b = (part.b + my).min(window.1 as f32).ceil() as i32;
        if r <= l || b <= t {
            return;
        }
        // The compositor ends the connection when this goes over the edge. It has 8 bits behind the point.
        let cut = |v: f64| (v * 256.0).floor() / 256.0;
        let side = |from: i32, to: i32, zero: f32, k: f32, all: usize| {
            let a = cut((reel.pad as f64 + (from as f64 - zero as f64) * k as f64).clamp(0.0, all as f64 - 1.0));
            (a, cut(((to - from) as f64 * k as f64).min(all as f64 - a)).max(1.0 / 256.0))
        };
        let (w, h) = reel.size();
        let ((x, sw), (y, sh)) = (side(l, r, q.l, k.0, w), side(t, b, q.t, k.1, h));
        let new = Some(([l, t, r - l, b - t], [x, y, sw, sh]));
        if self.place != new {
            self.place = new;
            self.sub.set_position(l, t);
            self.viewport.set_source(x, y, sw, sh);
            self.viewport.set_destination(r - l, b - t);
            self.surface.commit();
        }
    }

    /// Take the picture away.
    fn clear(&mut self) {
        if self.on {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
            (self.on, self.waits, self.place) = (false, None, None);
        }
    }
}

impl Shell {
    /// A picture goes to the screen with one of the next refreshes. So it must be the one for that moment. Right after a
    /// refresh the next one is far away, and at another moment it is nearer: `fresh`.
    fn lead(&self, fresh: bool) -> f64 {
        let info = self.output.as_ref().and_then(|o| self.outputs.info(o));
        let rate = info.and_then(|i| i.modes.iter().find(|m| m.current).map(|m| m.refresh_rate)).filter(|r| *r > 10_000).unwrap_or(60_000);
        1000.0 / rate as f64 * if fresh { 1.25 } else { 0.75 }
    }

    /// Show the next picture of the clip, when its time is there. True: there is a new one.
    pub(super) unsafe fn film(&mut self, qh: &QueueHandle<Shell>) -> bool {
        let lead = self.lead(self.film.as_ref().is_some_and(|f| f.fresh));
        let (Some(f), Some(p)) = (&mut self.film, &mut ui().player) else { return false };
        if f.waits.is_some_and(|t| t.elapsed() < LONG) {
            return false;
        }
        f.fresh = false;
        let Some(new) = p.pick(lead) else { return false };
        f.show(new, p.core(), &self.shm, qh);
        true
    }

    /// The time until `film` has something to do.
    pub(super) unsafe fn film_rest(&self) -> Option<Duration> {
        let (f, p) = (self.film.as_ref()?, ui().player.as_ref()?);
        let next = p.rest(self.lead(false))?;
        Some(next.max(f.waits.map_or(Duration::ZERO, |t| LONG.saturating_sub(t.elapsed()))))
    }

    /// The window has a new picture, and maybe its hole is at another place. This comes before `show`.
    pub(super) unsafe fn film_place(&mut self, qh: &QueueHandle<Shell>) {
        let (Some(f), Some(s)) = (&mut self.film, &ui().surf) else { return };
        let Some((q, at)) = s.hole.get() else { return };
        if !f.on {
            if let Some((new, core)) = ui().player.as_ref().and_then(|p| Some((p.again()?, p.core()))) {
                f.show(new, core, &self.shm, qh);
            }
        }
        let k = 1.0 / self.dense as f32;
        let part = Q { l: at[0] as f32 * k, t: at[1] as f32 * k, r: at[2] as f32 * k, b: at[3] as f32 * k };
        f.put(Q { l: q.l * k, t: q.t * k, r: q.r * k, b: q.b * k }, part, self.size);
    }

    /// The same after `show`: without a hole nobody sees the video.
    pub(super) unsafe fn film_end(&mut self) {
        if let (Some(f), Some(None)) = (&mut self.film, ui().surf.as_ref().map(|s| s.hole.get())) {
            // A clip that opens now has its first picture there, and the hole comes with the next picture of the window.
            if !ui().player.as_ref().is_some_and(|p| p.frame.is_some()) {
                f.clear();
            }
            // Without a clip nobody needs its pictures any more.
            if ui().player.is_none() {
                f.reel.take().iter().flat_map(|r| &r.1).for_each(|b| b.destroy());
            }
        }
    }
}
