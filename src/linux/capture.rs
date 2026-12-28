//! The picture of the screen. The portal (portal.rs) asks the user which screen or window it is, and opens the way to it.
//! Then the compositor sends each new picture through PipeWire. A still screen sends nothing.
//!
//! PipeWire is not another thread here: its loop runs inside of `grab`. So the recorder sleeps in one place, and it wakes
//! when a picture comes.
//!
//! The pictures are in RAM (`MemFd`). The way without a copy (DMA-BUF) is the next step: see `docs/linux.md`.

use crate::nv12::{self, Converter, Image, Order, Picture};
use crate::os::now;
use crate::pw::{self, sys, Link};
use crate::shape::out_size;
use pipewire::keys::*;
use pipewire::properties::properties;
use pipewire::spa::param::{format::FormatProperties, format::MediaSubtype, format::MediaType, video::VideoFormat, video::VideoInfoRaw, ParamType};
use pipewire::spa::pod::{property, ChoiceValue, Pod, Property, Value};
use pipewire::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Id, Rectangle, SpaTypes};
use pipewire::stream::{Stream, StreamFlags, StreamListener, StreamRc, StreamState};
use pipewire::sys::pw_buffer;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Error, Result};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// The formats that we can read, the usual one first.
const FORMATS: [(VideoFormat, Order); 8] = [
    (VideoFormat::BGRx, Order::Bgrx),
    (VideoFormat::BGRA, Order::Bgrx),
    (VideoFormat::RGBx, Order::Rgbx),
    (VideoFormat::RGBA, Order::Rgbx),
    // A screen with 10 bits for each colour.
    (VideoFormat::xRGB_210LE, Order::Blue10),
    (VideoFormat::ARGB_210LE, Order::Blue10),
    (VideoFormat::xBGR_210LE, Order::Red10),
    (VideoFormat::ABGR_210LE, Order::Red10),
];

/// Chooses the picture for each frame by the time when the screen showed it, and not by the time when it arrived.
/// The way through the compositor takes some ms, and not always the same time. When a picture arrives at nearly the same
/// moment as a frame is due, it would be there for one frame and too late for the next, and the motion would shake.
/// So each picture counts from its own time plus the longest delay of the last minute.
struct Queue<T> {
    list: VecDeque<(i64, T)>,
    late: i64,
    /// So many pictures can wait here.
    room: usize,
}

impl<T> Queue<T> {
    /// With a longer delay than one frame, more pictures would have to wait than PipeWire has buffers.
    const MOST: i64 = 16_000_000;
    /// A picture that counts since less than this can come a little later the next time.
    const UNSURE: i64 = 2_000_000;

    fn new() -> Queue<T> {
        Queue { list: VecDeque::new(), late: 0, room: 2 }
    }

    /// A picture from the moment `shown` is here `now`. Returns the oldest one when there are too many.
    fn push(&mut self, shown: i64, now: i64, x: T) -> Option<T> {
        let late = now - shown;
        // Not all programs use this clock, and some give no time.
        let shown = if (0..100_000_000).contains(&late) {
            self.late = (self.late - self.late / 4096).max(late).min(Self::MOST);
            shown
        } else {
            now - self.late
        };
        self.list.push_back((shown, x));
        if self.list.len() > self.room { self.list.pop_front().map(|x| x.1) } else { None }
    }

    /// When the next picture counts.
    fn due(&self) -> Option<i64> {
        self.list.front().map(|x| x.0 + self.late)
    }

    /// The pictures that count now. The last one is the one to show.
    fn take(&mut self, now: i64) -> Vec<T> {
        let count = |t: i64| self.list.iter().take_while(|x| x.0 + self.late <= t).count();
        let mut n = count(now);
        // Two at the same time: when the newest one is there for a moment only, it waits for the next frame. Then each frame
        // gets one picture, and not two and none in turn.
        if n > 1 && count(now - Self::UNSURE) < n {
            n -= 1;
        }
        self.list.drain(..n).map(|x| x.1).collect()
    }
}

/// A picture that does not need PipeWire any more: the bytes, the size and the order of the colours.
type Kept = (Vec<u8>, usize, usize, Order);

/// The last picture of the recorder before this one. After a pause the compositor sends nothing until something changes, so
/// a still screen shows this picture.
static BEFORE: Mutex<Option<Kept>> = Mutex::new(None);

/// The stream runs, but there is no picture yet, because nothing on the screen changed. The recorder does not hang then, and
/// there is nothing to record.
static WAITS: AtomicBool = AtomicBool::new(false);
/// The recorder must end now, also while it waits for the first picture.
static LEAVE: AtomicBool = AtomicBool::new(false);

pub fn waits() -> bool {
    WAITS.load(Ordering::Relaxed)
}

pub fn leave(now: bool) {
    LEAVE.store(now, Ordering::Relaxed);
}

/// What the news of PipeWire change.
struct View {
    info: VideoInfoRaw,
    queue: Queue<*mut pw_buffer>,
    /// The newest picture that the recorder took. It stays here until the next one comes.
    held: Option<*mut pw_buffer>,
    /// A copy of it, when PipeWire took the memory back.
    kept: Option<Kept>,
    streaming: bool,
    error: Option<String>,
    /// The size or the format is new since this moment, and no picture came yet.
    changed: Option<Instant>,
    /// How many buffers PipeWire has for the pictures.
    buffers: usize,
}

pub struct Capture {
    // They end in this order.
    _news: StreamListener<()>,
    stream: StreamRc,
    link: Link,
    view: Rc<RefCell<View>>,
    converter: Converter,
    /// The encoder takes the picture from RAM, so there is no device to share.
    pub device: (),
    /// For Windows only. Here is never a copy.
    pub direct: bool,
    /// How often the first picture came in another way. For Windows only.
    pub shots: u32,
    /// What the user chose, for the log.
    pub target: String,
    /// The recorder must start again: the user wants to choose another screen.
    pub elsewhere: bool,
    pub src_w: u32,
    pub src_h: u32,
    pub hz: f64,
    pub out_w: u32,
    pub out_h: u32,
    /// How often the pictures stopped.
    pub lost_count: u32,
    was_lost: bool,
    since: Instant,
}

/// Bytes of the picture, and its form. None when there is no picture in the buffer.
unsafe fn image<'a>(b: *mut pw_buffer, info: &VideoInfoRaw) -> Option<Image<'a>> {
    let s = (*b).buffer;
    if (*s).n_datas == 0 || (*(*s).datas).data.is_null() || (*(*s).datas).chunk.is_null() {
        return None;
    }
    let (d, c) = (&*(*s).datas, &*(*(*s).datas).chunk);
    if c.size == 0 || c.flags as u32 & sys::SPA_CHUNK_FLAG_CORRUPTED != 0 {
        return None;
    }
    let meta = |kind, size| sys::spa_buffer_find_meta_data(s, kind, size);
    let head = meta(sys::SPA_META_Header, size_of::<sys::spa_meta_header>()) as *const sys::spa_meta_header;
    if !head.is_null() && (*head).flags & sys::SPA_META_HEADER_FLAG_CORRUPTED != 0 {
        return None;
    }
    let (mut w, mut h) = (info.size().width as usize, info.size().height as usize);
    let stride = if c.stride > 0 { c.stride as usize } else { w * 4 };
    let mut from = c.offset as usize;
    // Some compositors give a window as a part of a larger picture.
    let crop = meta(sys::SPA_META_VideoCrop, size_of::<sys::spa_meta_region>()) as *const sys::spa_meta_region;
    if !crop.is_null() {
        let r = (*crop).region;
        let (x, y, cw, ch) = (r.position.x.max(0) as usize, r.position.y.max(0) as usize, r.size.width as usize, r.size.height as usize);
        if cw > 0 && ch > 0 && x + cw <= w && y + ch <= h {
            (from, w, h) = (from + y * stride + x * 4, cw, ch);
        }
    }
    let turn = meta(sys::SPA_META_VideoTransform, size_of::<sys::spa_meta_videotransform>()) as *const sys::spa_meta_videotransform;
    let turn = if turn.is_null() { 0 } else { (*turn).transform & 7 };
    let order = FORMATS.iter().find(|f| f.0 == info.format())?.1;
    if w < 2 || h < 2 || from + stride * (h - 1) + w * 4 > d.maxsize as usize {
        return None;
    }
    let data = std::slice::from_raw_parts((d.data as *const u8).add(from), stride * (h - 1) + w * 4);
    Some(Image { data, stride, w, h, order, turn })
}

/// The time when the screen showed the picture. 0 = not known.
unsafe fn shown(b: *mut pw_buffer) -> i64 {
    let head = sys::spa_buffer_find_meta_data((*b).buffer, sys::SPA_META_Header, size_of::<sys::spa_meta_header>()) as *const sys::spa_meta_header;
    if head.is_null() { 0 } else { (*head).pts }
}

/// The size of the picture as people see it.
fn upright(i: &Image) -> (u32, u32) {
    let s = (i.w as u32, i.h as u32);
    if i.turn % 2 == 1 { (s.1, s.0) } else { s }
}

/// What we can read, at most `fps` pictures per second. The compositor chooses one.
fn offer(fps: u32) -> Vec<u8> {
    let id = |f: VideoFormat| Id(f.as_raw());
    let of = |num| Fraction { num, denom: 1 };
    let size = |width, height| Rectangle { width, height };
    let choice = ChoiceFlags::empty;
    pw::param(SpaTypes::ObjectParamFormat, ParamType::EnumFormat, vec![
        property!(FormatProperties::MediaType, Id, MediaType::Video),
        property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        property!(FormatProperties::VideoFormat, Value::Choice(ChoiceValue::Id(Choice(choice(), ChoiceEnum::Enum { default: id(FORMATS[0].0), alternatives: FORMATS.iter().map(|f| id(f.0)).collect() })))),
        property!(FormatProperties::VideoSize, Value::Choice(ChoiceValue::Rectangle(Choice(choice(), ChoiceEnum::Range { default: size(1920, 1080), min: size(1, 1), max: size(16384, 16384) })))),
        // 0 = the pictures come when something changes.
        property!(FormatProperties::VideoFramerate, Value::Choice(ChoiceValue::Fraction(Choice(choice(), ChoiceEnum::Range { default: of(0), min: of(0), max: of(1000) })))),
        property!(FormatProperties::VideoMaxFramerate, Value::Choice(ChoiceValue::Fraction(Choice(choice(), ChoiceEnum::Range { default: of(fps), min: of(1), max: of(fps) })))),
    ])
}

/// Our wishes for the buffers and for the facts that come with each picture.
fn wishes() -> Vec<Vec<u8>> {
    let meta = |kind: u32, size: usize| {
        pw::param(SpaTypes::ObjectParamMeta, ParamType::Meta, vec![Property::new(sys::SPA_PARAM_META_type, Value::Id(Id(kind))), Property::new(sys::SPA_PARAM_META_size, Value::Int(size as i32))])
    };
    vec![
        // One is with the recorder, two wait, and the compositor writes the next ones.
        pw::param(SpaTypes::ObjectParamBuffers, ParamType::Buffers, vec![
            Property::new(sys::SPA_PARAM_BUFFERS_buffers, pw::range(6, 3, 8)),
            Property::new(sys::SPA_PARAM_BUFFERS_dataType, pw::flags(1 << sys::SPA_DATA_MemFd | 1 << sys::SPA_DATA_MemPtr)),
        ]),
        meta(sys::SPA_META_Header, size_of::<sys::spa_meta_header>()),
        meta(sys::SPA_META_VideoCrop, size_of::<sys::spa_meta_region>()),
        meta(sys::SPA_META_VideoTransform, size_of::<sys::spa_meta_videotransform>()),
    ]
}

fn give_back(stream: &Stream, b: *mut pw_buffer) {
    // Safe: it came from this stream, and nobody has it any more.
    unsafe { stream.queue_raw_buffer(b) }
}

impl Capture {
    /// `target`: empty = ask the portal. "pipewire:<name>" = this source of PipeWire, for example the one of gamescope.
    /// `height`: the wish of the user, 0 = as large as the screen.
    pub fn new(fps: u32, height: u32, _use_shader: bool, target: &str) -> Result<Self> {
        let mut p = properties! {
            *MEDIA_TYPE => "Video",
            *MEDIA_CATEGORY => "Capture",
            *MEDIA_ROLE => "Screen",
            *APP_NAME => "OpenClip",
            *NODE_NAME => "openclip.screen",
        };
        let (link, node, name, again) = match target.strip_prefix("pipewire:") {
            Some(name) => {
                p.insert(*TARGET_OBJECT, name);
                (Link::new(None)?, None, name.to_string(), false)
            }
            None => {
                let g = crate::portal::open()?;
                (Link::new(Some(g.fd))?, Some(g.node), g.what, g.again)
            }
        };
        let before = BEFORE.lock().unwrap().take().filter(|_| again);
        crate::stamp("way to the screen open");
        let stream = StreamRc::new(link.core.clone(), "OpenClip", p).map_err(pw::err("the screen"))?;
        let view = Rc::new(RefCell::new(View { info: VideoInfoRaw::new(), queue: Queue::new(), held: None, kept: None, streaming: false, error: None, changed: None, buffers: 0 }));
        let (v1, v2, v3, v4, v5) = (view.clone(), view.clone(), view.clone(), view.clone(), view.clone());
        let news = stream
            .add_local_listener::<()>()
            .state_changed(move |_, _, _, new| {
                let mut v = v1.borrow_mut();
                v.streaming = new == StreamState::Streaming;
                match new {
                    StreamState::Error(e) => v.error = Some(e),
                    StreamState::Unconnected => v.error = Some("the screen is gone".into()),
                    _ => {}
                }
            })
            .param_changed(move |stream, _, id, param| {
                let Some(param) = param.filter(|_| id == ParamType::Format.as_raw()) else { return };
                {
                    let mut v = v2.borrow_mut();
                    if v.info.parse(param).is_err() {
                        return;
                    }
                    v.changed = Some(Instant::now());
                }
                let w = wishes();
                let mut w: Vec<&Pod> = w.iter().map(|w| Pod::from_bytes(w).unwrap()).collect();
                let _ = stream.update_params(&mut w);
            })
            .add_buffer(move |_, _, _| {
                let mut v = v5.borrow_mut();
                v.buffers += 1;
                // One is with the recorder, and the compositor needs two.
                v.queue.room = v.buffers.saturating_sub(3).clamp(1, 3);
            })
            .remove_buffer(move |_, _, b| {
                let mut v = v3.borrow_mut();
                v.buffers = v.buffers.saturating_sub(1);
                v.queue.list.retain(|x| x.1 != b);
                if v.held == Some(b) {
                    // The size changes, or the compositor starts again. Until the next picture this one stays.
                    v.held = None;
                    v.kept = unsafe { image(b, &v.info) }.map(|i| Converter::new().keep(&i));
                }
            })
            .process(move |stream, _| {
                let mut v = v4.borrow_mut();
                loop {
                    let b = unsafe { stream.dequeue_raw_buffer() };
                    if b.is_null() {
                        break;
                    }
                    let old = if unsafe { image(b, &v.info) }.is_none() {
                        Some(b)
                    } else {
                        v.changed = None;
                        v.queue.push(unsafe { shown(b) }, now(), b)
                    };
                    old.into_iter().for_each(|b| give_back(stream, b));
                }
            })
            .register()
            .map_err(pw::err("the screen"))?;
        let f = offer(fps);
        let mut params = [Pod::from_bytes(&f).unwrap()];
        // When the screen goes away, no other camera or screen may take its place.
        stream.connect(Direction::Input, node, StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT, &mut params).map_err(pw::err("the screen"))?;
        let mut c = Capture {
            _news: news, stream, link, view, converter: Converter::new(), device: (), direct: false, shots: 0, target: name, elsewhere: false,
            src_w: 0, src_h: 0, hz: 0.0, out_w: 0, out_h: 0, lost_count: 0, was_lost: false, since: Instant::now(),
        };
        let r = c.first(before);
        WAITS.store(false, Ordering::Relaxed);
        r?;
        (c.out_w, c.out_h) = out_size(c.src_w, c.src_h, height);
        c.converter = Converter::new();
        Ok(c)
    }

    /// Wait for the first picture: it says how large the video is. Hyprland draws one for each new stream. Other compositors
    /// send it only when something on the screen changes, and that can take long.
    fn first(&mut self, before: Option<Kept>) -> Result<()> {
        let t = Instant::now();
        while !self.take() {
            let ms = t.elapsed().as_millis();
            let size = self.view.borrow().info.size();
            let same = |k: &Kept| [(k.1, k.2), (k.2, k.1)].contains(&(size.width as usize, size.height as usize));
            if self.is_lost() {
                if ms >= 10_000 {
                    self.view.borrow_mut().error.get_or_insert("the compositor does not start the stream".into());
                }
            } else if LEAVE.load(Ordering::Relaxed) {
                // Nobody needs a picture any more, and the recorder ends before it asks for one.
                (self.src_w, self.src_h) = (size.width, size.height);
                return Ok(());
            } else if let Some(k) = before.as_ref().filter(|k| ms >= 300 && same(k)) {
                (self.src_w, self.src_h) = (k.1 as u32, k.2 as u32);
                self.view.borrow_mut().kept = Some(k.clone());
                return Ok(());
            } else if ms >= 2000 && !WAITS.swap(true, Ordering::Relaxed) {
                let why = "No picture yet: the compositor sends the first one when something on the screen changes";
                println!("{why}");
                crate::log::note(why);
            }
            self.link.wait(50);
            if let Some(e) = self.problem() {
                return Err(Error::other(e));
            }
        }
        Ok(())
    }

    fn problem(&self) -> Option<String> {
        if self.link.is_gone() { Some("PipeWire ended".into()) } else { self.view.borrow().error.clone() }
    }

    /// The user wants another screen.
    pub fn aim(&mut self, _target: &str) {
        self.elsewhere = true;
    }

    pub fn method(&self) -> String {
        self.converter.method().into()
    }

    /// Take no more pictures.
    pub fn close(&mut self) {
        let _ = self.stream.disconnect();
    }

    /// The time in ms before a frame when the image goes back. For Windows only: the pictures of PipeWire do not wait for us.
    pub fn holds(&self) -> Option<f64> {
        None
    }

    pub fn release(&mut self) {}

    /// No pictures can come now.
    pub fn is_lost(&self) -> bool {
        !self.view.borrow().streaming || self.problem().is_some()
    }

    /// Is there a new picture? Waits up to `wait_ms` for one.
    pub fn grab(&mut self, wait_ms: u32) -> bool {
        let end = now() + wait_ms as i64 * 1_000_000;
        self.link.wait(0);
        loop {
            // After a new size the compositor sends a picture at once. When none comes, it never will: some portals lose their
            // way here. Without this look the recorder would go on for hours with the old picture.
            let silent = self.view.borrow().changed.is_some_and(|t| t.elapsed().as_secs() >= 3);
            if silent {
                self.view.borrow_mut().error.get_or_insert("the compositor sends no picture with the new size".into());
            }
            let lost = self.is_lost();
            if lost && !self.was_lost {
                self.lost_count += 1;
                if let Some(e) = self.problem() {
                    crate::log::note(format!("No picture any more: {e}"));
                }
            }
            self.was_lost = lost;
            // This stream does not come back, so the recorder starts again at once. But not again and again without a break.
            self.elsewhere |= self.since.elapsed().as_secs() >= 2 && self.problem().is_some();
            if self.take() {
                return true;
            }
            let t = now();
            if t >= end {
                return false;
            }
            if lost {
                // The loop of a dead connection does not wait.
                std::thread::sleep(std::time::Duration::from_millis(((end - t) / 1_000_000).clamp(1, 50) as u64));
            }
            let next = self.view.borrow().queue.due().map_or(end, |d| d.min(end));
            self.link.wait((next - t) / 1_000_000 + 1);
        }
    }

    /// Take the newest picture whose time is there.
    fn take(&mut self) -> bool {
        let v = &mut *self.view.borrow_mut();
        let mut all = v.queue.take(now());
        let Some(new) = all.pop() else { return false };
        all.extend(v.held.replace(new));
        all.into_iter().for_each(|b| give_back(&self.stream, b));
        v.kept = None;
        if let Some(i) = unsafe { image(new, &v.info) } {
            (self.src_w, self.src_h) = upright(&i);
            let of = |f: Fraction| if f.denom > 0 { f.num as f64 / f.denom as f64 } else { 0.0 };
            self.hz = of(v.info.framerate()).max(of(v.info.max_framerate()));
        }
        true
    }

    /// Convert the newest picture to NV12 and write it into `target`.
    pub fn convert(&mut self, target: &Picture) -> Result<()> {
        let v = self.view.borrow();
        let held = v.held.and_then(|b| unsafe { image(b, &v.info) });
        match (held, &v.kept) {
            (Some(i), _) => self.converter.convert(&i, target),
            (None, Some((data, w, h, order))) => self.converter.convert(&Image { data, stride: w * 4, w: *w, h: *h, order: *order, turn: 0 }, target),
            _ => nv12::black(target),
        }
        Ok(())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // Without this the next start would first try the way that is dead now.
        if self.problem().is_some() {
            return crate::portal::close();
        }
        let v = self.view.borrow();
        let held = v.held.and_then(|b| unsafe { image(b, &v.info) }).map(|i| self.converter.keep(&i));
        *BEFORE.lock().unwrap() = held.or(v.kept.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen with `hz` and a recording with 60 fps for one minute. The way of each picture takes 2 to 5 ms.
    /// Counts the frames that show a picture for the second time, and the pictures that no frame shows.
    fn run(hz: f64, by_time: bool) -> (u32, u32) {
        let (mut q, mut r) = (Queue::new(), 1u32);
        let mut random = |most: i64| {
            r = r.wrapping_mul(1664525).wrapping_add(1013904223);
            (r >> 16) as i64 * most / 65536
        };
        let arrivals: Vec<_> = (0..(60.0 * hz) as i64).map(|k| {
            let shown = (k as f64 * 1e9 / hz) as i64;
            (shown + 2_000_000 + random(3_000_000), shown, k)
        }).collect();
        let (mut next, mut last) = (0, 0);
        let (mut twice, mut never) = (0, 0);
        for n in 60..3500i64 {
            // The timer wakes up to 0.1 ms late.
            let t = n * 1_000_000_000 / 60 + random(100_000);
            let mut new = None;
            while next < arrivals.len() && arrivals[next].0 <= t {
                let (at, shown, k) = arrivals[next];
                // The first second is only to fill the queue.
                if n > 61 || !by_time {
                    let lost = q.push(if by_time { shown } else { at }, at, k);
                    assert!(lost.is_none() || !by_time);
                }
                next += 1;
            }
            if by_time {
                new = q.take(t).pop();
            } else {
                // The simple way: the newest picture that is here.
                new = q.list.drain(..).last().map(|x| x.1).or(new);
            }
            if n > 63 {
                match new {
                    Some(k) => never += (k - last - 1) as u32,
                    None => twice += 1,
                }
            }
            last = new.unwrap_or(last);
        }
        (twice, never)
    }

    #[test]
    fn motion_does_not_shake() {
        // The difference of both clocks: 3 of 3440 frames must repeat a picture, or 3 pictures have no frame.
        for (hz, must) in [(59.95, (3, 0)), (60.05, (0, 3)), (60.0, (0, 0))] {
            let (simple, ours) = (run(hz, false), run(hz, true));
            println!("{hz} Hz, frames that show a picture twice and pictures without a frame: {simple:?} for the newest picture, {ours:?} by time stamp");
            assert!(ours.0 <= must.0 && ours.1 <= must.1);
        }
    }

    #[test]
    fn strange_time_stamps() {
        let mut q = Queue::new();
        // No time, another clock, the future: the picture counts at once.
        for (n, shown) in [0, -5, 1 << 60, 7_000_000_000].into_iter().enumerate() {
            let now = 5_000_000_000 + n as i64 * 16_000_000;
            assert!(q.push(shown, now, n).is_none());
            assert_eq!(q.take(now), [n]);
        }
        // A good time: it waits as long as the slowest one before.
        q.push(6_000_000_000, 6_004_000_000, 7);
        assert_eq!((q.due(), q.take(6_003_999_999), q.take(6_004_000_000)), (Some(6_004_000_000), vec![], vec![7]));
        q.push(6_016_000_000, 6_017_000_000, 8);
        assert!(q.take(6_017_000_000).is_empty() && q.take(6_020_000_000) == [8]);
        // Never more than two wait.
        assert_eq!([1, 2, 3, 4].map(|n| q.push(7_000_000_000, 7_000_000_001, n)), [None, None, Some(1), Some(2)]);
        // Two that are both sure: only the newest one counts. One that is just there waits for the next frame.
        assert_eq!(q.take(7_010_000_000), [3, 4]);
        q.push(8_000_000_000, 8_001_000_000, 5);
        q.push(8_016_000_000, 8_017_000_000, 6);
        assert_eq!(q.take(8_016_000_000 + q.late + 1_000_000), [5]);
        assert_eq!(q.take(8_016_000_000 + q.late + 1_000_000), [6]);
    }
}
