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
use crate::media::{Core, Reel};
use crate::paint::Q;
use sctk::dispatch2::Dispatch2;
use sctk::reexports::client::protocol::{wl_buffer, wl_buffer::WlBuffer, wl_shm_pool::WlShmPool, wl_subsurface::WlSubsurface};
use sctk::subcompositor::SubcompositorState;

pub struct Film {
    pub surface: WlSurface,
    sub: WlSubsurface,
    viewport: WpViewport,
    /// The pictures of the open clip, as the compositor knows them: complete, and also without a part of the border on the left
    /// and above. The memory is the same.
    reel: Option<(Arc<Reel>, Vec<([usize; 2], Vec<WlBuffer>)>)>,
    /// There is a picture on the surface.
    on: bool,
    /// The compositor did not ask for the next picture yet, since this moment.
    waits: Option<Instant>,
    /// It asked just now: this is the begin of a refresh.
    fresh: bool,
    place: Option<Place>,
}

/// Where the surface is in the window, and which part of the picture it shows. `less`: so many points of the border on the
/// left and above are not in the picture that the compositor gets.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Place {
    at: [i32; 4],
    part: [f64; 4],
    less: [usize; 2],
}

/// After this time the compositor will not ask any more: for example nothing of the surface was visible.
const LONG: Duration = Duration::from_millis(200);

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
        if self.reel.as_ref().is_none_or(|r| !Arc::ptr_eq(&r.0, &reel)) {
            self.forget();
            self.reel = Some((reel.clone(), vec![]));
            self.place = None;
        }
        let less = self.place.map_or([0, 0], |p| p.less);
        let all = &mut self.reel.as_mut().unwrap().1;
        let i = all.iter().position(|b| b.0 == less).unwrap_or_else(|| {
            let (w, h) = reel.size();
            let pool = shm.wl_shm().create_pool(reel.fd(), reel.bytes() as i32, qh, Quiet);
            let from = |i: usize| (i * reel.one() + (less[1] * w + less[0]) * 4) as i32;
            // Without the last line of the border: the lines are complete ones, so the last one would end after the memory.
            let one = |i| pool.create_buffer(from(i), (w - less[0]) as i32, (h - less[1] - 1) as i32, w as i32 * 4, wl_shm::Format::Argb8888, qh, Owner(core.clone(), i));
            all.push((less, (0..reel.count).map(one).collect()));
            pool.destroy();
            all.len() - 1
        });
        self.surface.attach(Some(&all[i].1[n]), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        if self.place.is_none() {
            // Until the window has its hole, this is one point behind it.
            self.viewport.set_source(reel.pad as f64, reel.pad as f64, 1.0, 1.0);
            self.viewport.set_destination(1, 1);
        }
        self.surface.frame(qh, FrameCallbackData(self.surface.clone()));
        self.surface.commit();
        (self.on, self.waits) = (true, Some(Instant::now()));
    }

    /// The hole of the window is at `q`, in the units of the desktop, and `part` of it is visible. True: the surface moves, and
    /// needs its picture one more time.
    fn put(&mut self, q: Q, part: Q, window: (u32, u32)) -> bool {
        let Some((reel, _)) = &self.reel else { return false };
        let Some(new) = place((reel.w, reel.h, reel.pad), q, part, window) else { return false };
        if self.place == Some(new) {
            return false;
        }
        self.place = Some(new);
        let ([l, t, w, h], [x, y, sw, sh]) = (new.at, new.part);
        self.sub.set_position(l, t);
        self.viewport.set_source(x, y, sw, sh);
        self.viewport.set_destination(w, h);
        true
    }

    /// Nobody needs the pictures of this clip any more.
    fn forget(&mut self) {
        self.reel.take().iter().flat_map(|r| &r.1).flat_map(|b| &b.1).for_each(|b| b.destroy());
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

/// The place for a hole at `q`. `reel`: the size of the video, and the border around it. None: nothing is visible.
///
/// The part begins with the corner of the picture, or less than one unit after it. Hyprland (0.57) forgets the begin of the part
/// when it calculates what to draw again. With a begin further inside, a strip on the left and one above kept what was there
/// before, down to the first lines of the clip in a large window. So a hole near the edge of the window gets a picture with
/// less border, and not a part of the complete one.
fn place((w, h, pad): (usize, usize, usize), q: Q, see: Q, window: (u32, u32)) -> Option<Place> {
    // The compositor ends the connection when this goes over the edge. It has 8 bits behind the point.
    let cut = |v: f64| (v * 256.0).floor() / 256.0;
    let side = |a: f32, b: f32, see: [f32; 2], end: u32, n: usize| {
        let k = n as f64 / (b - a) as f64;
        // A menu or the edge of the page can cover a part of the video, for example while the page moves.
        let hidden = see[0] > a + 1.0;
        let first = |less: usize| if hidden { see[0].floor() as f64 } else { (a as f64 - (pad - less) as f64 / k).ceil() };
        // Two units of border are enough that nothing of the clip is missing. At the edge itself there is no border.
        let units = |u: f64| pad.saturating_sub((u * k).ceil() as usize);
        let steps = [0, pad / 4, pad / 2, pad * 3 / 4, units(2.0), units(1.0), pad];
        let less = steps.into_iter().find(|s| hidden || first(*s) >= 0.0).unwrap_or(pad);
        let from = first(less).max(0.0);
        let to = if see[1] < b - 1.0 { see[1].ceil() as f64 } else { (b as f64 + (pad - 1) as f64 / k).floor().min(end as f64) };
        let all = (n + 2 * pad - less - 1) as f64;
        let x = cut(((pad - less) as f64 + (from - a as f64) * k).clamp(0.0, all - 1.0));
        (to > from).then(|| (from as i32, (to - from) as i32, x, cut(((to - from) * k).min(all - x)).max(1.0 / 256.0), less))
    };
    let (l, w, x, sw, left) = side(q.l, q.r, [see.l, see.r], window.0, w)?;
    let (t, h, y, sh, above) = side(q.t, q.b, [see.t, see.b], window.1, h)?;
    Some(Place { at: [l, t, w, h], part: [x, y, sw, sh], less: [left, above] })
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
        if f.put(Q { l: q.l * k, t: q.t * k, r: q.r * k, b: q.b * k }, part, self.size) {
            // Hyprland takes a new size only together with a picture. Without this, the first picture of a clip stayed one point
            // large, and the desktop was visible in the hole until the clip played.
            if let Some((again, core)) = ui().player.as_ref().and_then(|p| Some((p.again()?, p.core()))) {
                f.show(again, core, &self.shm, qh);
            }
        }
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
                f.forget();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Hyprland 0.57 draws again (`CWLSurface::computeDamage`), in the units of the desktop: the damage of the whole picture
    /// goes through the part, but not back to its begin.
    fn drawn_again(Place { at: [l, t, w, h], part: [x, y, sw, sh], .. }: Place) -> [f64; 4] {
        [l as f64 + x * w as f64 / sw, t as f64 + y * h as f64 / sh, (l + w) as f64, (t + h) as f64]
    }

    #[test]
    fn the_video_is_in_its_hole() {
        // The size of the video, the hole and the window: the editor, the viewer, a small window, the full screen, and a wide clip.
        let all = [
            ((2560, 1600), [304.8, 85.6, 1842.4, 1046.4], (1935, 1210)),
            ((2304, 1440), [304.8, 85.6, 1842.4, 1046.4], (1935, 1210)),
            ((1728, 1080), [100.2, 62.4, 1700.7, 1062.7], (1800, 1130)),
            ((2304, 1440), [20.0, 50.0, 500.0, 350.0], (520, 420)),
            ((2560, 1600), [0.0, 0.0, 2048.0, 1280.0], (2048, 1280)),
            ((1152, 720), [0.0, 0.0, 1600.0, 1000.0], (1600, 1000)),
            // The one of the report: the clip begins 366 units from the left, and 1922 are its width.
            ((2560, 1600), [366.0, 92.0, 2288.0, 1293.0], (2419, 1512)),
            // Near the edge, but not on it.
            ((2560, 1600), [7.3, 3.6, 1607.3, 1003.6], (1615, 1010)),
            ((2560, 1080), [0.0, 86.4, 1536.0, 734.4], (1536, 960)),
        ];
        for ((w, h), [l, t, r, b], window) in all {
            let (q, reel) = (Q { l, t, r, b }, (w, h, Reel::border(w, h)));
            let p = place(reel, q, q, window).unwrap();
            let ([x0, y0, dw, dh], [x, y, sw, sh]) = (p.at, p.part);
            // The corners of the video are the ones of the hole.
            let at = |v: f64, x: f64, from: i32, size: i32, part: f64| from as f64 + (v - x) * size as f64 / part;
            let (px, py, k) = ((reel.2 - p.less[0]) as f64, (reel.2 - p.less[1]) as f64, w as f64 / (r - l) as f64);
            for (is, want) in [(at(px, x, x0, dw, sw), l), (at(px + w as f64, x, x0, dw, sw), r), (at(py, y, y0, dh, sh), t), (at(py + h as f64, y, y0, dh, sh), b)] {
                assert!((is - want as f64).abs() < 0.03, "{is} is not {want}");
            }
            // All of it is in the picture, and in the window.
            assert!(x >= 0.0 && y >= 0.0 && x < k * 1.01 && y < k * 1.01 && x + sw <= w as f64 + reel.2 as f64 + px && y + sh <= h as f64 + reel.2 as f64 + py);
            assert!(x0 >= 0 && y0 >= 0 && x0 + dw <= window.0 as i32 && y0 + dh <= window.1 as i32);
            // Everything of the video is drawn again, and the border is large enough for round corners.
            let d = drawn_again(p);
            assert!(d[0] <= l as f64 + 0.001 && d[1] <= t as f64 + 0.001 && d[2] >= r as f64 && d[3] >= b as f64, "{d:?} for {:?}", [l, t, r, b]);
            assert!(l < 20.0 || (px / k >= 11.0 && py / k >= 11.0), "{p:?}");
        }
        // The page moves, and only a part is visible.
        let q = Q { l: 100.0, t: -200.0, r: 900.0, b: 300.0 };
        let Place { at: [l, t, _, h], part: [_, y, _, sh], .. } = place((1600, 1000, 42), q, Q { t: 40.0, ..q }, (1000, 700)).unwrap();
        assert!((l, t) == (80, 40) || (l, t) == (79, 40), "{l} {t}");
        assert!((y - (42.0 + 240.0 * 2.0)).abs() < 0.01 && (sh / h as f64 - 2.0).abs() < 0.01);
        assert!(place((1600, 1000, 42), q, Q { t: 300.0, b: 200.0, ..q }, (1000, 700)).is_none());
    }
}
