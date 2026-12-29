//! The picture of the screen. The portal (portal.rs) asks the user which screen or window it is, and opens the way to it.
//! Then the compositor sends each new picture through PipeWire. A still screen sends nothing.
//!
//! PipeWire is not another thread here: its loop runs inside of `grab`. So the recorder sleeps in one place, and it wakes
//! when a picture comes.
//!
//! There are two ways for a picture. The usual one is a DMA-BUF: it stays on the graphics card, and card.rs makes the small
//! picture for the encoder there. When the compositor or the card cannot do that, the picture comes in RAM (`MemFd`), and
//! nv12.rs does the same work on the processor. `openclip --status` and the log say which one it is.

use crate::av::{Buffer, Frame};
use crate::card::{Card, Cards, Device, Shared};
use crate::nv12::{self, Converter, Image, Order, Picture, Place};
use crate::os::now;
use crate::pw::{self, sys, Link};
use crate::shape::out_size;
use pipewire::keys::*;
use pipewire::properties::properties;
use pipewire::spa::param::{format::FormatProperties, format::MediaSubtype, format::MediaType, video::VideoFormat, video::VideoInfoRaw, ParamType};
use pipewire::spa::pod::{property, ChoiceValue, Pod, Property, PropertyFlags, Value};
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

/// The formats that we can read, the usual one first. The numbers of the same formats for the graphics card are in the same
/// order: `card::FORMATS`.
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

/// The way over the graphics card does not work here. Until this program ends, the pictures come in RAM.
static NO_CARD: AtomicBool = AtomicBool::new(false);

fn no_card(why: &str) {
    if !NO_CARD.swap(true, Ordering::Relaxed) {
        let why = format!("The graphics card cannot take the pictures, so they come in RAM: {why}");
        println!("{why}");
        crate::log::note(why);
    }
}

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
        if self.list.len() <= self.room {
            return None;
        }
        // They cannot wait that long here. So the next one counts now, and from now on the delay is shorter. Without this, each
        // new picture could push out the one before it, always just before its time, and the clip would show only a few of them.
        let old = self.list.pop_front();
        if let Some(next) = self.list.front() {
            self.late = self.late.min((now - next.0).max(0));
        }
        old.map(|x| x.1)
    }

    /// PipeWire has `n` buffers now. The recorder has one of them, and the compositor writes to another one.
    fn buffers(&mut self, n: usize) {
        self.room = n.saturating_sub(2).clamp(1, 5);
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
    /// The pictures are DMA-BUFs.
    shared: bool,
    /// The cards that could read them, until the first picture says which one it is.
    cards: Option<Cards>,
    card: Option<Card>,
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

impl View {
    /// The card for this picture.
    fn card(&mut self, s: &Shared) -> Result<&mut Card> {
        if self.card.is_none() {
            let all = self.cards.take().ok_or_else(|| Error::other("no graphics card is open"))?;
            self.card = Some(all.open(s)?);
        }
        Ok(self.card.as_mut().unwrap())
    }

    /// A copy of the picture in RAM, upright.
    fn keep(&mut self, b: *mut pw_buffer) -> Option<Kept> {
        match unsafe { source(b, &self.info, self.shared) }? {
            Source::Ram(i) => Some(Converter::new().keep(&i)),
            Source::Card(s) => {
                let k = self.card.as_mut()?.keep(&s).ok()?;
                Some(if s.turn == 0 { k } else { Converter::new().keep(&Image { data: &k.0, stride: k.1 * 4, w: k.1, h: k.2, order: k.3, turn: s.turn }) })
            }
        }
    }
}

pub struct Capture {
    // They end in this order.
    _news: StreamListener<()>,
    stream: StreamRc,
    link: Link,
    view: Rc<RefCell<View>>,
    converter: Converter,
    /// The way from the card of the screen to its encoder.
    pub device: Option<Device>,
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
    fps: u32,
    pub out_w: u32,
    pub out_h: u32,
    /// How often the pictures stopped.
    pub lost_count: u32,
    was_lost: bool,
    since: Instant,
}

/// Where a picture is.
enum Source<'a> {
    Ram(Image<'a>),
    Card(Shared),
}

/// The place of the picture, and its form. None when there is no picture in the buffer.
unsafe fn source<'a>(b: *mut pw_buffer, info: &VideoInfoRaw, shared: bool) -> Option<Source<'a>> {
    let s = (*b).buffer;
    if (*s).n_datas == 0 || (*(*s).datas).chunk.is_null() || shared != ((*(*s).datas).type_ == sys::SPA_DATA_DmaBuf) || !shared && (*(*s).datas).data.is_null() {
        return None;
    }
    let (d, c) = (&*(*s).datas, &*(*(*s).datas).chunk);
    // For a DMA-BUF the size means nothing.
    if c.size == 0 && !shared || c.flags as u32 & sys::SPA_CHUNK_FLAG_CORRUPTED != 0 {
        return None;
    }
    let meta = |kind, size| sys::spa_buffer_find_meta_data(s, kind, size);
    let head = meta(sys::SPA_META_Header, size_of::<sys::spa_meta_header>()) as *const sys::spa_meta_header;
    if !head.is_null() && (*head).flags & sys::SPA_META_HEADER_FLAG_CORRUPTED != 0 {
        return None;
    }
    let (mut w, mut h) = (info.size().width as usize, info.size().height as usize);
    let stride = if c.stride > 0 { c.stride as usize } else { w * 4 };
    let all = (w, h);
    let mut from = c.offset as usize;
    let mut part = (0, 0, w, h);
    // Some compositors give a window as a part of a larger picture.
    let crop = meta(sys::SPA_META_VideoCrop, size_of::<sys::spa_meta_region>()) as *const sys::spa_meta_region;
    if !crop.is_null() {
        let r = (*crop).region;
        let (x, y, cw, ch) = (r.position.x.max(0) as usize, r.position.y.max(0) as usize, r.size.width as usize, r.size.height as usize);
        if cw > 0 && ch > 0 && x + cw <= w && y + ch <= h {
            (from, w, h) = (from + y * stride + x * 4, cw, ch);
            part = (x, y, cw, ch);
        }
    }
    let turn = meta(sys::SPA_META_VideoTransform, size_of::<sys::spa_meta_videotransform>()) as *const sys::spa_meta_videotransform;
    let turn = if turn.is_null() { 0 } else { (*turn).transform & 7 };
    let kind = FORMATS.iter().position(|f| f.0 == info.format())?;
    let order = FORMATS[kind].1;
    if w < 2 || h < 2 {
        return None;
    }
    if shared {
        let planes = std::slice::from_raw_parts((*s).datas, (*s).n_datas.min(4) as usize);
        let planes = planes.iter().take_while(|p| p.type_ == sys::SPA_DATA_DmaBuf && !p.chunk.is_null()).map(|p| (p.fd as i32, (*p.chunk).offset, (*p.chunk).stride as u32)).collect();
        return Some(Source::Card(Shared { planes, fourcc: crate::card::FORMATS[kind], modifier: info.modifier(), size: all, part, turn }));
    }
    if from + stride * (h - 1) + w * 4 > d.maxsize as usize {
        return None;
    }
    let data = std::slice::from_raw_parts((d.data as *const u8).add(from), stride * (h - 1) + w * 4);
    Some(Source::Ram(Image { data, stride, w, h, order, turn }))
}

/// The time when the screen showed the picture. 0 = not known.
unsafe fn shown(b: *mut pw_buffer) -> i64 {
    let head = sys::spa_buffer_find_meta_data((*b).buffer, sys::SPA_META_Header, size_of::<sys::spa_meta_header>()) as *const sys::spa_meta_header;
    if head.is_null() { 0 } else { (*head).pts }
}

/// The size of the picture as people see it.
fn upright(i: &Source) -> (u32, u32) {
    let (w, h, turn) = match i {
        Source::Ram(i) => (i.w, i.h, i.turn),
        Source::Card(s) => (s.part.2, s.part.3, s.turn),
    };
    if turn % 2 == 1 { (h as u32, w as u32) } else { (w as u32, h as u32) }
}

/// How many pictures to ask for. The portal of Hyprland waits for at least 6 ms after each picture, and longer when it thinks
/// that we have enough. With a fast screen the pictures then come in turn after one refresh and after two, and motion shakes.
/// So it gets a larger number there. One more picture costs nearly nothing on the card, but much in RAM.
fn rate(fps: u32, card: bool, hyprland: bool) -> u32 {
    if card && hyprland { fps * 3 / 2 } else { fps }
}

/// What we can read, at most `fps` pictures per second. The compositor chooses one. `formats`: the numbers in `FORMATS`.
/// `lies`: for DMA-BUFs, how the pixels may lie in the memory.
fn offer(fps: u32, formats: &[usize], lies: &[u64]) -> Vec<u8> {
    let id = |f: VideoFormat| Id(f.as_raw());
    let of = |num| Fraction { num, denom: 1 };
    let size = |width, height| Rectangle { width, height };
    let choice = ChoiceFlags::empty;
    let mut v = vec![
        property!(FormatProperties::MediaType, Id, MediaType::Video),
        property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        property!(FormatProperties::VideoFormat, Value::Choice(ChoiceValue::Id(Choice(choice(), ChoiceEnum::Enum { default: id(FORMATS[formats[0]].0), alternatives: formats.iter().map(|f| id(FORMATS[*f].0)).collect() })))),
        property!(FormatProperties::VideoSize, Value::Choice(ChoiceValue::Rectangle(Choice(choice(), ChoiceEnum::Range { default: size(1920, 1080), min: size(1, 1), max: size(16384, 16384) })))),
        // 0 = the pictures come when something changes.
        property!(FormatProperties::VideoFramerate, Value::Choice(ChoiceValue::Fraction(Choice(choice(), ChoiceEnum::Range { default: of(0), min: of(0), max: of(1000) })))),
        property!(FormatProperties::VideoMaxFramerate, Value::Choice(ChoiceValue::Fraction(Choice(choice(), ChoiceEnum::Range { default: of(fps), min: of(1), max: of(fps) })))),
    ];
    if let Some(first) = lies.first() {
        // Only the compositor knows which one its card can make, so it chooses.
        v.insert(3, Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
            value: Value::Choice(ChoiceValue::Long(Choice(choice(), ChoiceEnum::Enum { default: *first as i64, alternatives: lies.iter().map(|m| *m as i64).collect() }))),
        });
    }
    pw::param(SpaTypes::ObjectParamFormat, ParamType::EnumFormat, v)
}

/// All offers, the best one first.
fn offers(fps: u32, cards: Option<&Cards>) -> Vec<Vec<u8>> {
    let hyprland = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some();
    let nr = |f: &u32| crate::card::FORMATS.iter().position(|x| x == f).unwrap();
    let mut v: Vec<_> = cards.iter().flat_map(|c| c.offers()).map(|(f, m)| offer(rate(fps, true, hyprland), &f.iter().map(nr).collect::<Vec<_>>(), &m)).collect();
    v.push(offer(rate(fps, false, hyprland), &[0, 1, 2, 3, 4, 5, 6, 7], &[]));
    v
}

/// Our wishes for the buffers and for the facts that come with each picture.
fn wishes(shared: bool) -> Vec<Vec<u8>> {
    let kinds = if shared { 1 << sys::SPA_DATA_DmaBuf } else { 1 << sys::SPA_DATA_MemFd | 1 << sys::SPA_DATA_MemPtr };
    let buffers = |(best, least, most)| {
        pw::param(SpaTypes::ObjectParamBuffers, ParamType::Buffers, vec![
            Property::new(sys::SPA_PARAM_BUFFERS_buffers, pw::range(best, least, most)),
            Property::new(sys::SPA_PARAM_BUFFERS_dataType, pw::flags(kinds)),
        ])
    };
    let meta = |kind: u32, size: usize| {
        pw::param(SpaTypes::ObjectParamMeta, ParamType::Meta, vec![Property::new(sys::SPA_PARAM_META_type, Value::Id(Id(kind))), Property::new(sys::SPA_PARAM_META_size, Value::Int(size as i32))])
    };
    vec![
        // One is with the recorder, the compositor writes to the next one, and the others wait for their time (`Queue`). A fast
        // screen needs more of them. PipeWire takes the number that the compositor likes best, and for Hyprland that is 4. So the
        // first wish has a higher least number. The second one is for a compositor that has not so many.
        buffers(if shared { (8, 6, 16) } else { (6, 5, 8) }),
        buffers((4, 2, 8)),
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
        let mut c = Self::open(fps, height, target)?;
        // A look at the first picture shows if the card can do it, before the encoder needs to know.
        if let Err(e) = c.try_card() {
            no_card(&e.to_string());
            drop(c);
            c = Self::open(fps, height, target)?;
        }
        Ok(c)
    }

    fn open(fps: u32, height: u32, target: &str) -> Result<Self> {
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
        // "soft" is for the tests: the card that is only a program.
        let want = std::env::var("OPENCLIP_DMABUF").unwrap_or_default();
        let cards = if NO_CARD.load(Ordering::Relaxed) || want == "0" { None } else { Cards::find(want == "soft").map_err(|e| no_card(&e.to_string())).ok() };
        let all = offers(fps, cards.as_ref());
        crate::stamp("graphics cards known");
        let view = Rc::new(RefCell::new(View { info: VideoInfoRaw::new(), shared: false, cards, card: None, queue: Queue::new(), held: None, kept: None, streaming: false, error: None, changed: None, buffers: 0 }));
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
                    v.shared = param.as_object().is_ok_and(|o| o.find_prop(Id(FormatProperties::VideoModifier.as_raw())).is_some());
                }
                let w = wishes(v2.borrow().shared);
                let mut w: Vec<&Pod> = w.iter().map(|w| Pod::from_bytes(w).unwrap()).collect();
                let _ = stream.update_params(&mut w);
            })
            .add_buffer(move |_, _, _| {
                let mut v = v5.borrow_mut();
                v.buffers += 1;
                let n = v.buffers;
                v.queue.buffers(n);
            })
            .remove_buffer(move |_, _, b| {
                let mut v = v3.borrow_mut();
                v.buffers = v.buffers.saturating_sub(1);
                v.queue.list.retain(|x| x.1 != b);
                if v.held == Some(b) {
                    // The size changes, or the compositor starts again. Until the next picture this one stays.
                    v.held = None;
                    v.kept = v.keep(b);
                }
            })
            .process(move |stream, _| {
                let mut v = v4.borrow_mut();
                loop {
                    let b = unsafe { stream.dequeue_raw_buffer() };
                    if b.is_null() {
                        break;
                    }
                    let old = if unsafe { source(b, &v.info, v.shared) }.is_none() {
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
        let mut params: Vec<&Pod> = all.iter().map(|f| Pod::from_bytes(f).unwrap()).collect();
        // When the screen goes away, no other camera or screen may take its place.
        stream.connect(Direction::Input, node, StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT, &mut params).map_err(pw::err("the screen"))?;
        let mut c = Capture {
            _news: news, stream, link, view, converter: Converter::new(), device: None, direct: false, shots: 0, target: name, elsewhere: false,
            src_w: 0, src_h: 0, hz: 0.0, fps, out_w: 0, out_h: 0, lost_count: 0, was_lost: false, since: Instant::now(),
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
            // Hyprland draws a picture for each new stream. So when none comes, it cannot fill the DMA-BUF.
            if ms >= 3000 && self.view.borrow().shared && std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
                self.view.borrow_mut().error.get_or_insert("the compositor sends no picture".into());
            }
            self.link.wait(50);
            if let Some(e) = self.problem() {
                // The offer itself can be the reason ("no more input formats"). The next start is without it.
                if !self.link.is_gone() && (self.view.borrow().shared || e.contains("format")) {
                    no_card(&e);
                }
                return Err(Error::other(e));
            }
        }
        Ok(())
    }

    /// Convert the first picture on the card, also into a picture of the encoder. An error: the card cannot do it.
    fn try_card(&mut self) -> Result<()> {
        let v = &mut *self.view.borrow_mut();
        let Some(Source::Card(s)) = v.held.and_then(|b| unsafe { source(b, &v.info, v.shared) }) else { return Ok(()) };
        let (w, h) = (self.out_w as usize, self.out_h as usize);
        let card = v.card(&s)?;
        let mut ram = vec![0u8; w * h * 3 / 2];
        let (cuda, node) = (card.cuda.clone(), card.node.clone());
        card.convert(&s, &Picture { y: ram.as_mut_ptr(), uv: unsafe { ram.as_mut_ptr().add(w * h) }, strides: (w, w), w, h, at: Place::Ram })?;
        // A picture of the encoder must get the same.
        let mut same = |pool: Buffer, at: fn(&Frame) -> Place| {
            let f = Frame::on_card(&pool)?;
            let p = Picture { y: f.data[0], uv: f.data[1], strides: (f.linesize[0] as usize, f.linesize[1] as usize), w, h, at: at(&f) };
            card.convert(&s, &p)?;
            card.same_there(&p)
        };
        let (pw, ph) = (w as u32, h as u32);
        let r = if let Some(cuda) = cuda {
            Buffer::pool(&cuda.device, pw, ph, 1).and_then(|p| same(p, |_| Place::Cuda)).map(|_| Device::Cuda(cuda))
        } else if let Some(node) = node {
            Buffer::card(&node).and_then(|c| Buffer::pool(&c, pw, ph, 1)).and_then(|p| same(p, |f| Place::Surface(f.surface()))).map(|_| Device::Render(node))
        } else {
            Err(Error::other(card.no_cuda.clone()))
        };
        match r {
            Ok(d) => self.device = Some(d),
            Err(e) => {
                card.cuda = None;
                crate::log::note(format!("The small pictures go through RAM to the encoder: {e}"));
            }
        }
        crate::stamp("card tried");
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
        let v = self.view.borrow();
        match &v.card {
            Some(c) if v.shared => format!("graphics card ({})", c.name),
            _ => format!("{}, pictures in RAM", self.converter.method()),
        }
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
                if self.view.borrow().shared {
                    no_card("no picture came with the new size");
                }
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
        if let Some(i) = unsafe { source(new, &v.info, v.shared) } {
            (self.src_w, self.src_h) = upright(&i);
            let of = |f: Fraction| if f.denom > 0 { f.num as f64 / f.denom as f64 } else { 0.0 };
            self.hz = of(v.info.framerate()).max(of(v.info.max_framerate())).min(self.fps as f64);
        }
        true
    }

    /// Convert the newest picture to NV12 and write it into `target`.
    pub fn convert(&mut self, target: &Picture) -> Result<()> {
        let v = &mut *self.view.borrow_mut();
        let held = v.held.and_then(|b| unsafe { source(b, &v.info, v.shared) });
        if let Some(Source::Card(s)) = &held {
            let r = v.card(s).and_then(|c| c.convert(s, target));
            if let Err(e) = &r {
                // The recorder starts again, and then the pictures come in RAM.
                no_card(&e.to_string());
                self.elsewhere = true;
            } else {
                return r;
            }
        }
        let c = &mut self.converter;
        let mut write = |out: &Picture| match (&held, &v.kept) {
            (Some(Source::Ram(i)), _) => c.convert(i, out),
            (None, Some((data, w, h, order))) => c.convert(&Image { data, stride: w * 4, w: *w, h: *h, order: *order, turn: 0 }, out),
            _ => nv12::black(out),
        };
        if target.at == Place::Ram {
            write(target);
            return Ok(());
        }
        // The encoder waits for a picture on its card, but this one is in RAM.
        let (w, h) = (target.w, target.h);
        let mut ram = vec![0u8; w * h * 3 / 2];
        let ram = Picture { y: ram.as_mut_ptr(), uv: unsafe { ram.as_mut_ptr().add(w * h) }, strides: (w, w), w, h, at: Place::Ram };
        write(&ram);
        self.device.as_ref().map_or(Ok(()), |d| d.upload(&ram, target))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // Without this the next start would first try the way that is dead now.
        if self.problem().is_some() {
            return crate::portal::close();
        }
        let v = &mut *self.view.borrow_mut();
        let held = v.held.and_then(|b| v.keep(b));
        *BEFORE.lock().unwrap() = held.or(v.kept.take());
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

    /// One minute with this many buffers and pictures per second. Each 5 s some pictures are 15 ms late: a busy card. The frames
    /// can be just before the time when a picture counts, and stay there: `phase` is their place, in ms.
    /// Returns how many of 100 frames show no new picture.
    fn repeats(buffers: usize, per_second: f64, phase: f64) -> f64 {
        let (mut q, mut r, mut k, mut twice) = (Queue::new(), 1u32, 0i64, 0);
        q.buffers(buffers);
        for n in 60..3600i64 {
            let t = n * 1_000_000_000 / 60 + (phase * 1e6) as i64;
            loop {
                r = r.wrapping_mul(1664525).wrapping_add(1013904223);
                let shown = (k as f64 * 1e9 / per_second) as i64;
                let at = shown + if k as f64 / per_second % 5.0 < 0.1 { 15_000_000 } else { 1_500_000 } + (r >> 16) as i64 * 500_000 / 65536;
                if at > t {
                    break;
                }
                q.push(shown, at, k);
                k += 1;
            }
            twice += q.take(t).is_empty() as u32;
        }
        twice as f64 / 35.4
    }

    #[test]
    fn no_picture_waits_for_nothing() {
        for buffers in [3, 4, 6, 8] {
            for per_second in [60.0, 82.5, 120.0] {
                let worst = (0..34).map(|p| repeats(buffers, per_second, p as f64 * 0.5)).fold(0.0, f64::max);
                println!("{buffers} buffers, {per_second} pictures per second: at worst {worst:.1} % of the frames show nothing new");
                assert!(worst < 2.0);
            }
        }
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
