//! What the window needs from a clip: pictures of it, a player, a cut, and the way to its file. The recorder does not have
//! this module: it has only `files` (media.rs), and this one takes that over.
//!
//! The player has three threads. `watch` decodes pictures (eyes.rs) and keeps some of them ready. `listen` decodes the sound
//! (ears.rs) and keeps 0.2 s of it ready. speaker.rs gives the sound to PipeWire, and says when it is really heard: that is
//! the clock. The window takes each picture when its time comes (`pick`), so it never waits for one of them.
//!
//! The pictures go to the compositor on a surface of their own below the window: see `Film` in shell.rs. Where that is not
//! possible, and for the pictures for review, `Player::frame` has each picture and the window draws it.

#[path = "media.rs"]
mod files;
pub use files::*;
#[path = "trim.rs"]
pub mod trim;
pub use trim::{make_cut, own_name, same_picture, trim};

use crate::audio::{RATE, SOUNDS};
pub use crate::ears::levels;
use crate::ears::{Ear, Ears, Point};
pub use crate::eyes::{each_frame, thumb, Reel};
use crate::eyes::Eyes;
use crate::gfx::Img;
use crate::os::{now, Waker};
use crate::speaker::{Clock, Tape};
use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The mouse carries a file to another program.
pub unsafe fn carry(p: &Path) {
    crate::ui::carry(p);
}

/// Open the folder of a file in the file manager, with the file selected.
pub unsafe fn show_in_folder(p: &Path) {
    let p = p.to_path_buf();
    std::thread::spawn(move || {
        const NAME: &str = "org.freedesktop.FileManager1";
        let show = async {
            let bus = zbus::Connection::session().await?;
            bus.call_method(Some(NAME), "/org/freedesktop/FileManager1", Some(NAME), "ShowItems", &(vec![crate::ui::url(&p)], "")).await
        };
        if zbus::block_on(show).is_err() {
            // This file manager does not know the call. Then at least the folder.
            crate::ui::open_with_desktop(p.parent().unwrap_or(&p));
        }
    });
}

/// Bring files back from the trash to their old places. Gives the place of each one now: when another file has the old
/// name, it gets a new one. None: it did not come back.
pub unsafe fn restore(list: &[Binned]) -> Vec<Option<PathBuf>> {
    list.iter()
        .map(|(old, bin)| {
            // The folder of a game can be gone when it was empty.
            let _ = std::fs::create_dir_all(old.parent()?);
            let (stem, end) = (old.file_stem()?.to_string_lossy().into_owned(), old.extension().map_or(String::new(), |e| format!(".{}", e.to_string_lossy())));
            for n in 1..1000 {
                let to = if n == 1 { old.clone() } else { old.with_file_name(format!("{stem} ({n}){end}")) };
                match crate::os::rename_new(bin, &to) {
                    Ok(()) => {
                        // The note about the old place. Without the file it is of no use.
                        let name = format!("{}.trashinfo", bin.file_name()?.to_string_lossy());
                        let _ = std::fs::remove_file(bin.parent()?.parent()?.join("info").join(name));
                        return Some(to);
                    }
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => {
                        crate::log::note(format!("A clip does not come back from the trash: {e}"));
                        return None;
                    }
                }
            }
            None
        })
        .collect()
}

/// The compositor can show the video on a surface below the window.
pub static BELOW: AtomicBool = AtomicBool::new(false);

/// So many pictures are ready before their time.
const AHEAD: usize = 4;
/// The same for the sound: blocks of 1024 points.
const BLOCKS: usize = 10;
const BLOCK: usize = 1024;
/// A picture may come so many seconds too early or too late. Without this the pictures would jump to and fro between two
/// moments when the screen and the clip have the same rate.
const ROOM: f64 = 0.004;

/// A picture that is ready.
struct Shot {
    time: f64,
    /// It is the answer to a jump: it comes at once and does not wait for its time.
    now: bool,
    /// The number of its place in the reel. None: the picture is in `img`, else there is only a small one of it.
    place: Option<usize>,
    img: Img,
}

/// A piece of sound that is ready.
struct Block {
    /// The place of its first point in the clip.
    at: i64,
    used: usize,
    /// The complete sound. After `load_parts` also each separate sound, empty when the clip does not have it.
    lanes: Vec<Vec<Point>>,
}

#[derive(Default, PartialEq)]
enum Sound {
    /// Nobody looked yet, or it is on the way.
    #[default]
    Open,
    On,
    /// The clip has no sound, or no device plays it. Then the time of the PC is the clock.
    None,
}

#[derive(Default)]
struct State {
    /// The place that the user wants to see. Only the newest one counts.
    want: Option<f64>,
    play: bool,
    end: bool,
    /// The place while it does not play, and the place where it started.
    at: f64,
    since: i64,

    len: Option<f64>,
    size: (u32, u32),
    /// A jump is on its way.
    works: bool,
    broken: bool,
    /// There are no more pictures.
    over: bool,
    shots: VecDeque<Shot>,
    /// The time of the newest decoded picture.
    last: f64,

    reel: Option<Arc<Reel>>,
    /// The places in the reel that `watch` can use, the ones that the compositor reads, and the one that it shows.
    free: Vec<usize>,
    held: Vec<usize>,
    shown: Option<usize>,

    sound: Sound,
    clock: Clock,
    blocks: VecDeque<Block>,
    /// The sound goes on from here.
    from: Option<f64>,
    /// There is no more sound.
    quiet: bool,
    listens: bool,
    with_parts: bool,
    volume: f32,
    /// The volume of the last point: it goes to `volume` in small steps, so that nothing clicks.
    soft: f32,
    gain: f32,
    parts: [f32; SOUNDS],
}

impl State {
    /// `watch` can make one more picture.
    fn room(&self) -> bool {
        self.shots.len() < AHEAD && (self.reel.is_none() || !self.free.is_empty())
    }

    /// The pictures of the old place are of no use.
    fn drop_shots(&mut self) {
        let old: Vec<usize> = self.shots.drain(..).filter_map(|s| s.place).collect();
        self.free.extend(old);
    }

    /// It can start: a jump is complete, and the next pictures are there.
    fn ready(&self) -> bool {
        self.want.is_none() && !self.works && (self.shots.len() >= 2 || self.over)
    }

    fn end_of(&self) -> f64 {
        self.len.unwrap_or(f64::MAX)
    }

    /// The place in the clip.
    fn pos(&self) -> f64 {
        if self.want.is_some() || self.works || !self.play {
            return self.at;
        }
        self.clock.at(now()).map_or(self.at, |t| t.max(self.at)).min(self.end_of())
    }

    fn stop(&mut self) {
        if self.play {
            self.at = self.pos();
            self.play = false;
            self.clock.stop();
            self.blocks.clear();
        }
    }
}

#[derive(Default)]
pub struct Core {
    st: Mutex<State>,
    bell: Condvar,
    /// Wakes the thread of the speaker.
    waker: OnceLock<Waker>,
}

impl Core {
    fn state(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap()
    }

    fn wake(&self) {
        self.bell.notify_all();
        if let Some(w) = self.waker.get() {
            w.wake();
        }
    }

    /// The compositor does not read this picture any more.
    pub fn release(&self, n: usize) {
        let mut s = self.state();
        s.held.retain(|h| *h != n);
        if s.shown != Some(n) && !s.free.contains(&n) {
            s.free.push(n);
        }
        drop(s);
        self.bell.notify_all();
    }
}

/// An open clip. Threads do all the work, so the window never waits.
pub struct Player {
    /// The picture that the window has now. With a surface below the window it is only a small one, see `still`.
    pub frame: Option<Img>,
    core: Arc<Core>,
    path: PathBuf,
    news: Cell<bool>,
    drawn: Cell<Instant>,
}

impl Player {
    /// `win` gets the message `what` for each news.
    pub fn open(path: &Path, win: crate::ui::Win, what: u32) -> Player {
        let core = Arc::new(Core::default());
        {
            let mut s = core.state();
            (s.want, s.volume, s.soft, s.gain, s.parts) = (Some(0.0), 1.0, 1.0, 1.0, [1.0; SOUNDS]);
        }
        let (c, file) = (core.clone(), path.to_path_buf());
        std::thread::spawn(move || {
            if let Err(e) = watch(&file, &c, &|| crate::ui::tell(win, what)) {
                crate::log::note(format!("A clip cannot be shown: {e}"));
                {
                    let mut s = c.state();
                    (s.broken, s.works, s.over) = (true, false, true);
                }
                crate::ui::tell(win, what);
            }
            // The decoder had many large buffers. The next clip gets new ones.
            drop(c);
            crate::os::trim_memory();
        });
        Player { frame: None, core, path: path.into(), news: Cell::new(false), drawn: Cell::new(Instant::now()) }
    }

    /// The file can go away at any time: the threads have it open, and Linux keeps it for them.
    pub fn close(self) {}
    pub unsafe fn ready(&self) -> bool {
        self.core.state().len.is_some()
    }
    pub unsafe fn broken(&self) -> bool {
        self.core.state().broken
    }
    pub unsafe fn len(&self) -> f64 {
        self.core.state().len.unwrap_or(0.0)
    }
    /// The size of the video: `frame` can be a small one.
    pub fn size(&self) -> Option<(u32, u32)> {
        Some(self.core.state().size).filter(|s| s.0 > 0)
    }
    pub unsafe fn pos(&self) -> f64 {
        self.core.state().pos()
    }

    pub unsafe fn seek(&self, t: f64) {
        let mut s = self.core.state();
        s.at = t.max(0.0).min(s.end_of());
        s.want = Some(s.at);
        s.from = Some(s.at);
        s.since = now();
        (s.over, s.quiet) = (false, false);
        s.clock.stop();
        s.blocks.clear();
        s.drop_shots();
        drop(s);
        self.core.wake();
    }

    /// A jump is not complete.
    pub fn seeking(&self) -> bool {
        let s = self.core.state();
        s.want.is_some() || s.works
    }

    /// A new picture can come without a click.
    pub unsafe fn moving(&self) -> bool {
        self.news.get() || self.playing() || self.seeking() || self.core.state().shots.front().is_some_and(|s| s.now)
    }

    pub unsafe fn playing(&self) -> bool {
        let s = self.core.state();
        s.play && s.pos() < s.end_of()
    }

    pub unsafe fn play(&self, on: bool) {
        let mut s = self.core.state();
        if !on {
            s.stop();
        } else if !s.play {
            (s.play, s.since, s.quiet) = (true, now(), false);
            s.from = Some(s.at);
            s.clock.stop();
            s.blocks.clear();
            if !std::mem::replace(&mut s.listens, true) {
                s.sound = Sound::Open;
                let (c, path) = (self.core.clone(), self.path.clone());
                std::thread::spawn(move || {
                    if let Err(e) = listen(&path, &c) {
                        crate::log::note(format!("The clip plays without sound: {e}"));
                    }
                    let mut s = c.state();
                    // The next start tries it again.
                    (s.sound, s.listens) = (Sound::None, false);
                });
            }
        }
        drop(s);
        self.core.wake();
    }

    pub unsafe fn volume(&self, percent: u32) {
        self.core.state().volume = percent.min(100) as f32 / 100.0;
    }
    /// Louder or quieter than the file. 1.0 = no change.
    pub fn gain(&self, g: f32) {
        self.core.state().gain = g;
    }
    /// Game, voice and microphone. 1.0 = no change.
    pub fn levels(&self, v: [f32; SOUNDS]) {
        self.core.state().parts = v;
    }
    /// Get the separate sounds of the clip ready, so that `levels` works.
    pub unsafe fn load_parts(&self) {
        self.core.state().with_parts = true;
    }

    /// The picture whose time is now. `lead`: so many seconds later it is on the screen.
    fn next(&self, lead: f64) -> Option<Shot> {
        let mut s = self.core.state();
        let t = now();
        if !s.shots.front()?.now {
            if !s.play {
                return None;
            }
            // Without sound the PC has the time. Also when PipeWire does not start: a clip must never stand still.
            let alone = s.sound == Sound::None || t - s.since > 1_000_000_000;
            if !s.clock.runs() && alone && s.ready() {
                let at = s.at;
                s.clock.tell(t, at);
            }
            let place = s.clock.at(t)? + lead;
            // The PC was too slow, or the window was hidden.
            while s.shots.len() > 1 && s.shots[1].time <= place - ROOM {
                let old = s.shots.pop_front().unwrap();
                s.free.extend(old.place);
            }
            if s.shots.front()?.time > place + ROOM {
                return None;
            }
        }
        let shot = s.shots.pop_front();
        drop(s);
        self.core.bell.notify_all();
        shot
    }

    /// A new picture for the surface below the window: the reel and the place in it.
    pub fn pick(&mut self, lead: f64) -> Option<(Arc<Reel>, usize)> {
        let shot = self.next(lead)?;
        let n = shot.place?;
        self.frame = Some(shot.img);
        self.news.set(true);
        let mut s = self.core.state();
        s.held.push(n);
        if let Some(old) = s.shown.replace(n).filter(|o| !s.held.contains(o)) {
            s.free.push(old);
        }
        Some((s.reel.clone()?, n))
    }

    /// The picture that `pick` gave last, one more time.
    pub fn again(&self) -> Option<(Arc<Reel>, usize)> {
        let mut s = self.core.state();
        let n = s.shown?;
        if !s.held.contains(&n) {
            s.held.push(n);
        }
        Some((s.reel.clone()?, n))
    }

    /// The time until `pick` has something. None: a thread will say it.
    pub fn rest(&self, lead: f64) -> Option<Duration> {
        let s = self.core.state();
        let next = s.shots.front().filter(|_| s.play)?;
        Some(Duration::from_secs_f64((next.time - ROOM - s.clock.at(now())? - lead).clamp(0.001, 1.0)))
    }

    /// For the messages of the compositor.
    pub fn core(&self) -> Arc<Core> {
        self.core.clone()
    }

    /// Get the complete picture that is on the surface below.
    pub fn still(&mut self) -> bool {
        let s = self.core.state();
        // Safe: `watch` does not touch the shown place, and it cannot become free while this has the lock.
        let Some(i) = s.shown.zip(s.reel.as_ref()).map(|(n, r)| unsafe { r.copy(n, 1) }) else { return false };
        drop(s);
        self.frame = Some(i);
        true
    }

    /// Is there a new picture for the window to draw?
    pub unsafe fn update(&mut self) -> bool {
        if BELOW.load(Ordering::Relaxed) {
            // The video itself is on the screen already. The window follows with the time and the glass, 30 times per second.
            let is = self.news.get() && (!self.playing() || self.drawn.get().elapsed().as_millis() >= 30);
            if is {
                self.news.set(false);
                self.drawn.set(Instant::now());
            }
            return is;
        }
        let new = self.next(0.0);
        let is = new.is_some();
        self.frame = new.map(|s| s.img).or(self.frame.take());
        is
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // The threads end by themselves after the work that they do now.
        self.core.state().end = true;
        self.core.wake();
    }
}

/// The thread that decodes the pictures. `tell`: the window has something to do.
fn watch(path: &Path, core: &Core, tell: &dyn Fn()) -> Result<()> {
    let mut eyes = Eyes::open(path, true)?;
    let len = eyes.clip.len();
    let below = BELOW.load(Ordering::Relaxed);
    let mut skipped = 0;
    loop {
        let (jump, place) = {
            let idle = |s: &mut State| !s.end && s.want.is_none() && !(s.play && !s.over && s.room());
            let mut s = core.bell.wait_while(core.state(), idle).unwrap();
            if s.end {
                return Ok(());
            }
            let jump = s.want.take();
            s.works |= jump.is_some();
            // The window was hidden for a while, and only the sound went on: go there at once.
            let place = s.clock.at(now());
            (jump.or(place.filter(|p| *p > s.last + 1.0 && *p < len).map(|p| p + 0.2)), place)
        };
        let is_jump = core.state().works;
        let got = match jump {
            Some(t) => {
                let i = eyes.clip.at(t);
                // While the user drags, a newer place makes this one useless.
                let stay = || {
                    let s = core.state();
                    !s.end && s.want.is_none()
                };
                match eyes.decode(i, &stay) {
                    Ok(true) => Ok(Some(i)),
                    Ok(false) => continue,
                    Err(e) => Err(e),
                }
            }
            None => eyes.more(false),
        };
        let i = match got {
            Ok(Some(i)) => i,
            r => {
                let mut s = core.state();
                // A clip without its first picture is no clip. A damaged part later only ends it.
                if let (Err(e), true) = (&r, s.len.is_none()) {
                    return Err(Error::new(e.kind(), e.to_string()));
                }
                (s.over, s.works) = (true, false);
                drop(s);
                tell();
                continue;
            }
        };
        let time = eyes.clip.time(i);
        // Much too late: the change of the colours would be work for nothing. But some pictures must always come.
        if !is_jump && place.is_some_and(|p| time < p - 0.05) && skipped < 4 {
            skipped += 1;
            core.state().last = time;
            continue;
        }
        skipped = 0;
        let (w, h) = (eyes.frame.width.max(0) as usize, eyes.frame.height.max(0) as usize);
        let (n, img) = if below {
            let mut s = core.state();
            if s.reel.is_none() {
                // One for the screen, one that the compositor still reads, and one that is in work.
                let r = Reel::new(w, h, AHEAD + 3)?;
                (s.free, s.reel) = ((0..r.count).collect(), Some(Arc::new(r)));
            }
            let mut s = core.bell.wait_while(s, |s| !s.end && s.free.is_empty() && s.want.is_none()).unwrap();
            let Some(n) = s.free.pop() else { continue };
            let r = s.reel.clone().unwrap();
            drop(s);
            // Safe: this place is in no list now, so only this thread has it.
            if unsafe { !r.put(n, &eyes.frame) } {
                let mut s = core.state();
                s.free.push(n);
                if s.len.is_none() {
                    return Err(Error::new(ErrorKind::Unsupported, "this form of the colours"));
                }
                (s.works, s.last) = (false, time);
                continue;
            }
            (Some(n), unsafe { r.copy(n, 8) })
        } else {
            (None, eyes.image(u32::MAX)?)
        };
        let mut s = core.state();
        (s.len, s.size) = (Some(len), (w as u32, h as u32));
        if is_jump {
            s.drop_shots();
            s.works = false;
        } else if s.want.is_some() {
            // The user jumped away in the meantime.
            s.free.extend(n);
            continue;
        }
        s.last = time;
        let first = s.shots.is_empty();
        s.shots.push_back(Shot { time, now: is_jump, place: n, img });
        drop(s);
        if is_jump {
            tell();
        } else if first {
            crate::ui::nudge();
        }
    }
}

/// The thread that decodes the sound. It starts the one for PipeWire.
fn listen(path: &Path, core: &Arc<Core>) -> Result<()> {
    let mut ears = Ears::open(path, &|| !core.state().end)?;
    if ears.0.is_empty() {
        core.state().sound = Sound::None;
        // It has nothing to do until the player ends. Without this each start would look at the file again.
        drop(core.bell.wait_while(core.state(), |s| !s.end).unwrap());
        return Ok(());
    }
    if core.waker.get().is_none() {
        let _ = core.waker.set(Waker::new()?);
    }
    core.state().sound = Sound::On;
    let failed = Arc::new(AtomicBool::new(false));
    let (c, f, name) = (core.clone(), failed.clone(), path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
    std::thread::spawn(move || {
        if let Err(e) = crate::speaker::run(std::rc::Rc::new(Mouth(c.clone())), &name, c.waker.get().unwrap()) {
            crate::log::note(format!("The clip plays without sound: {e}"));
            f.store(true, Ordering::Relaxed);
            c.bell.notify_all();
        }
    });
    let mut parts: Option<[Option<Ear>; SOUNDS]> = None;
    let mut pos = 0;
    loop {
        let (jump, with_parts) = {
            let idle = |s: &mut State| !s.end && !failed.load(Ordering::Relaxed) && s.from.is_none() && !(s.play && !s.quiet && s.blocks.len() < BLOCKS);
            let mut s = core.bell.wait_while(core.state(), idle).unwrap();
            if s.end || failed.load(Ordering::Relaxed) {
                return Ok(());
            }
            (s.from.take(), s.with_parts)
        };
        if with_parts && parts.is_none() {
            let mut p = Ears::parts(path);
            p.iter_mut().flatten().for_each(|e| e.go(pos as f64 / RATE as f64));
            parts = Some(p);
        }
        if let Some(t) = jump {
            ears.go(t);
            parts.iter_mut().flatten().flatten().for_each(|e| e.go(t));
            pos = (t * RATE as f64).round() as i64;
        }
        let mut lanes = vec![vec![[0.0; 2]; BLOCK]];
        let any = ears.read(&mut lanes[0]);
        for p in parts.iter_mut().flatten() {
            let mut v = vec![];
            if let Some(e) = p {
                v.resize(BLOCK, [0.0; 2]);
                e.read(&mut v);
            }
            lanes.push(v);
        }
        let mut s = core.state();
        // The user jumped away in the meantime.
        if s.from.is_none() {
            if any {
                s.blocks.push_back(Block { at: pos, used: 0, lanes });
            } else {
                s.quiet = true;
            }
            pos += BLOCK as i64;
        }
    }
}

/// Gives the sound to PipeWire.
struct Mouth(Arc<Core>);

impl Tape for Mouth {
    fn plays(&self) -> Option<bool> {
        let s = self.0.state();
        (!s.end).then_some(s.play)
    }

    fn fill(&self, out: &mut [Point], heard: i64) {
        out.fill([0.0; 2]);
        let mut s = self.0.state();
        if !s.play || !s.clock.runs() && !s.ready() {
            return;
        }
        let new = !s.clock.runs();
        let (volume, gain, parts) = (s.volume, s.gain, s.parts);
        let mut soft = s.soft;
        let mut done = 0;
        while done < out.len() {
            let Some(b) = s.blocks.front_mut() else { break };
            let from = b.used;
            let n = (BLOCK - from).min(out.len() - done);
            // The levels of the separate sounds. Without a change the complete sound of the clip is right, and exactly the same.
            let own = b.lanes.len() > 1 && parts != [1.0; SOUNDS];
            for (k, o) in out[done..done + n].iter_mut().enumerate() {
                soft += (volume - soft) * 0.002;
                for c in 0..2 {
                    let v = if own { b.lanes[1..].iter().zip(&parts).filter_map(|(l, level)| Some(l.get(from + k)?[c] * level)).sum() } else { b.lanes[0][from + k][c] };
                    // With a louder part the sum can be too much, as with more loudness for all.
                    o[c] = if gain == 1.0 && !own { v } else { crate::cut::louder(v, gain) } * soft;
                }
            }
            b.used += n;
            let place = (b.at + from as i64) as f64 / RATE as f64;
            if b.used == BLOCK {
                s.blocks.pop_front();
            }
            if done == 0 {
                s.clock.tell(heard, place);
            }
            done += n;
        }
        s.soft = soft;
        if new && done == 0 && s.quiet {
            // Behind the end of the sound there are only pictures.
            let at = s.at;
            s.clock.tell(heard, at);
        }
        // Nobody looks: the window is hidden, and the clip is over.
        if s.quiet && s.clock.at(heard).is_some_and(|t| t > s.end_of() + 0.3) {
            s.at = s.end_of();
            s.play = false;
            s.clock.stop();
        }
        drop(s);
        self.0.bell.notify_all();
        if new {
            crate::ui::nudge();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Out of the trash, also when another file has the old name now.
    #[test]
    fn back_from_the_trash() {
        unsafe {
            let dir = std::env::temp_dir().join(format!("openclip-restore-{}", std::process::id()));
            let (files, info) = (dir.join("Trash/files"), dir.join("Trash/info"));
            let _ = [&files, &info].map(|d| std::fs::create_dir_all(d).unwrap());
            let old = dir.join("Game/a clip.mp4");
            for round in 0..2 {
                std::fs::write(files.join("a clip.mp4"), [round]).unwrap();
                std::fs::write(info.join("a clip.mp4.trashinfo"), "x").unwrap();
                let back = restore(&[(old.clone(), files.join("a clip.mp4"))]);
                let to = if round == 0 { old.clone() } else { dir.join("Game/a clip (2).mp4") };
                assert_eq!(back, [Some(to.clone())]);
                assert_eq!(std::fs::read(to).unwrap(), [round]);
                assert!(!info.join("a clip.mp4.trashinfo").exists());
            }
            assert_eq!(restore(&[(old, files.join("not there.mp4"))]), [None]);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Without a window and without PipeWire: the pictures come in their order and at their time, and then it is over.
    #[test]
    fn it_plays() {
        unsafe {
            let path = super::trim::tests::clip("play", 2);
            let mut p = Player::open(&path, 0, 0);
            let wait = |p: &mut Player| {
                let t = Instant::now();
                while !p.update() {
                    assert!(t.elapsed().as_secs() < 10 && !p.broken(), "no picture");
                    std::thread::sleep(Duration::from_millis(2));
                }
                let i = p.frame.as_ref().unwrap();
                super::trim::tests::number(|x| i.px[(90 * i.w as usize + x) * 4])
            };
            assert_eq!((wait(&mut p), p.pos(), p.playing()), (0, 0.0, false));
            // Several jumps at once: the last one counts.
            [0.2, 1.9, 1.0].into_iter().for_each(|t| p.seek(t));
            assert_eq!(p.pos(), 1.0);
            let mut n = wait(&mut p);
            while p.seeking() {
                n = wait(&mut p);
            }
            assert_eq!((n, p.pos()), (30, 1.0));
            p.play(true);
            assert!(p.playing());
            let mut v = vec![];
            while p.playing() {
                if p.update() {
                    let i = p.frame.as_ref().unwrap();
                    v.push((super::trim::tests::number(|x| i.px[(90 * i.w as usize + x) * 4]), p.pos()));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(v.len() > 24 && v.windows(2).all(|w| w[0].0 < w[1].0), "{v:?}");
            // Each one at its own time. The PC of a test can be busy, so a few may be late.
            let good = v.iter().filter(|(n, t)| (*n as f64 / 30.0 - t).abs() < 0.04).count();
            assert!(good * 10 >= v.len() * 8, "{good} of {v:?}");
            assert!((p.pos() - 2.0).abs() < 0.001);
            // Stop in the middle, and go on from there.
            p.seek(0.5);
            p.play(false);
            p.play(true);
            let t = Instant::now();
            while p.pos() < 0.8 {
                assert!(t.elapsed().as_secs() < 5);
                p.update();
                std::thread::sleep(Duration::from_millis(2));
            }
            p.play(false);
            let at = p.pos();
            std::thread::sleep(Duration::from_millis(100));
            assert!(p.pos() == at && at < 0.95, "{at}");
            drop(p);
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    /// The clock follows small differences slowly, and large ones at once.
    #[test]
    fn clock() {
        let mut c = Clock::default();
        assert!(c.at(5).is_none());
        c.tell(1_000_000_000, 3.0);
        assert!((c.at(1_500_000_000).unwrap() - 3.5).abs() < 1e-9);
        c.tell(2_000_000_000, 4.02);
        assert!((c.at(2_000_000_000).unwrap() - 4.001).abs() < 1e-9);
        c.tell(3_000_000_000, 5.5);
        assert!((c.at(3_000_000_000).unwrap() - 5.5).abs() < 1e-9);
    }
}
