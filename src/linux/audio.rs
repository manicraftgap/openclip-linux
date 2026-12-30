//! Sound with PipeWire: all that goes to the speakers (the monitor of the output), and the microphone.
//! PipeWire converts each device to 48 kHz stereo, and follows when the user changes the default device.
//!
//! Sync rule: as on Windows, see `lanes.rs`. PipeWire gives each packet the time of its cycle on the same clock as the
//! frames of the video, so there is nothing to measure.
//!
//! A program for voice chat has a part of its own, and so has each other stream that plays: see wires.rs. The mix does not
//! change.

use crate::av::{self, ff};
pub use crate::lanes::*;
use crate::os::{now, thread_id, Waker};
use crate::pw::{self, sys, Link};
use crate::wires::{Ends, Playback, Wires};
use pipewire::keys::*;
use pipewire::properties::properties;
use pipewire::spa::{param::ParamType, pod::Pod, pod::Property, utils::Direction, utils::SpaTypes};
use pipewire::stream::{StreamFlags, StreamListener, StreamRc, StreamState};
use std::cell::{Cell, RefCell};
use std::io::{Error, Result};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// The decoder gives input sample s at position s + AAC_DELAY. The encoder of FFmpeg is 1024 samples late, and `Aac`
/// starts with one silent frame more, so that there is one frame out for each frame in. The test below measures both.
pub const AAC_DELAY: i64 = 2 * FRAME;

/// Packets can come this late and still be mixed.
const MARGIN: i64 = RATE * 150 / 1000;
/// No device is believed to be later than this. With more, its sound would come after `MARGIN` and be lost.
const MOST_DELAY: i64 = 100_000_000;
/// The encoder is faster with many frames in one run.
const EVERY: i64 = 250_000_000;

const NS: i64 = 1_000_000_000;

/// The whole output, the voice chat, the microphone, and what has no part of its own. Then the programs.
type Lanes = Rc<RefCell<Vec<Lane>>>;

/// So many streams can have a part of their own at the same time. More share one with the same program, or are in `REST`.
/// Each one that plays needs about 1 % of one processor for its encoder.
const PROGRAMS: usize = 10;

/// Where a sound comes from.
#[derive(Clone, Copy, PartialEq)]
enum From {
    Output,
    Voice,
    Mic,
    Rest,
    Program(usize),
}

impl From {
    fn lane(self) -> usize {
        match self {
            From::Output => 0,
            From::Voice => 1,
            From::Mic => 2,
            From::Rest => 3,
            From::Program(i) => 4 + i,
        }
    }
}

/// The format of all sound here: 48 kHz, stereo, 16 bits.
fn format(channels: u32) -> Vec<u8> {
    use pipewire::spa::param::audio::{AudioFormat, AudioInfoRaw};
    let mut f = AudioInfoRaw::new();
    f.set_format(AudioFormat::S16LE);
    f.set_rate(RATE as u32);
    f.set_channels(channels);
    let mut at = [0; 64];
    let names = if channels == 1 { [sys::SPA_AUDIO_CHANNEL_MONO, 0] } else { [sys::SPA_AUDIO_CHANNEL_FL, sys::SPA_AUDIO_CHANNEL_FR] };
    at[..2].copy_from_slice(&names);
    f.set_position(at);
    pw::param(SpaTypes::ObjectParamFormat, ParamType::EnumFormat, f.into())
}

/// More buffers than usual: when a game needs all the processors, this thread can be late.
fn buffers() -> Vec<u8> {
    pw::param(SpaTypes::ObjectParamBuffers, ParamType::Buffers, vec![Property::new(sys::SPA_PARAM_BUFFERS_buffers, pw::range(16, 4, 64))])
}

/// The open sound of the output, or the microphone. It ends when this ends.
struct Source {
    _news: StreamListener<()>,
    stream: StreamRc,
    /// PipeWire has no device for it now, for example when the only output is unplugged.
    failed: Rc<Cell<bool>>,
}

/// The last line in the log about a source. It is there one time, and not for each try.
type Told = Rc<RefCell<String>>;

fn tell(told: &Told, line: String) {
    if *told.borrow() != line {
        crate::log::note(line.clone());
        *told.borrow_mut() = line;
    }
}

impl Source {
    /// `want`: the name of the device in PipeWire (`node.name`). Empty = the default one.
    /// `output`: the output of the clip, as far as it is known.
    fn open(link: &Link, from: From, want: &str, lanes: &Lanes, start: i64, sh: &Arc<AudioShared>, told: &Told, output: &Rc<Cell<u32>>) -> Result<Source> {
        let (what, name) = match from {
            From::Output => ("Desktop sound", "openclip.desktop"),
            From::Voice => ("Voice chat", "openclip.voice"),
            From::Mic => ("Microphone", "openclip.microphone"),
            From::Rest => ("Other sound", "openclip.other"),
            From::Program(_) => ("One program", "openclip.program"),
        };
        // The others get their wires from wires.rs.
        let device = matches!(from, From::Output | From::Mic);
        let mut p = properties! {
            *MEDIA_TYPE => "Audio",
            *MEDIA_CATEGORY => "Capture",
            *MEDIA_ROLE => "Production",
            *MEDIA_NAME => what,
            *APP_NAME => "OpenClip",
            *NODE_NAME => name,
        };
        if from == From::Output {
            p.insert(*STREAM_CAPTURE_SINK, "true");
        }
        if from != From::Mic {
            // Without a sound the output can sleep, as if nobody listened.
            p.insert(*NODE_PASSIVE, "true");
        }
        if !want.is_empty() {
            p.insert(*TARGET_OBJECT, want);
        }
        let stream = StreamRc::new(link.core.clone(), "OpenClip", p).map_err(pw::err(what))?;
        let (lanes, sh, told, failed) = (lanes.clone(), sh.clone(), told.clone(), Rc::new(Cell::new(false)));
        let (sh2, failed2, output) = (sh.clone(), failed.clone(), output.clone());
        let cycle = Rc::new(Cell::new(std::ptr::null::<sys::spa_io_position>()));
        let cycle2 = cycle.clone();
        let news = stream
            .add_local_listener::<()>()
            .state_changed(move |_, _, _, new| {
                failed2.set(matches!(new, StreamState::Error(_)));
                match new {
                    _ if !device => {}
                    StreamState::Streaming => {
                        sh2.opens.fetch_add(1, Ordering::Relaxed);
                        tell(&told, format!("{what}: on"));
                    }
                    StreamState::Error(e) => tell(&told, format!("{what}: {e}")),
                    _ => {}
                }
            })
            .io_changed(move |_, _, id, area, _| {
                if id == sys::SPA_IO_Position {
                    cycle2.set(area as *const _);
                }
            })
            .process(move |stream, _| {
                // The output that gives the beat plays what the programs made one beat before. So its own sound, and with it the
                // mix, is one beat behind that of the programs. Safe: PipeWire says when this place is gone.
                let ahead = !device && unsafe { cycle.get().as_ref() }.is_some_and(|c| c.clock.id == output.get());
                // How long ago the first sample of a packet was at the device. For the monitor of an output this is nothing.
                let delay = stream.time().map_or(0, |t| t.delay() as i128 * NS as i128 * t.rate().num as i128 / t.rate().denom.max(1) as i128);
                let delay = (delay as i64).clamp(0, MOST_DELAY);
                loop {
                    // Safe: the buffer belongs to us until it goes back.
                    unsafe {
                        let b = stream.dequeue_raw_buffer();
                        if b.is_null() {
                            break;
                        }
                        if let Some((pcm, silent)) = sound_in(b) {
                            let n = pcm.len() as i64 / 2;
                            let ts = if (*b).time > 0 { (*b).time as i64 - delay } else { now() - n * NS / RATE };
                            let at = to_pos(ts, start) + if ahead { n } else { 0 };
                            lanes.borrow_mut()[from.lane()].packet(at, n, (!silent).then_some(pcm), &sh);
                        }
                        stream.queue_raw_buffer(b);
                    }
                }
            })
            .register()
            .map_err(pw::err(what))?;
        let (f, b) = (format(2), buffers());
        let mut params = [Pod::from_bytes(&f).unwrap(), Pod::from_bytes(&b).unwrap()];
        let auto = if device { StreamFlags::AUTOCONNECT } else { StreamFlags::empty() };
        stream.connect(Direction::Input, None, auto | StreamFlags::MAP_BUFFERS, &mut params).map_err(pw::err(what))?;
        Ok(Source { _news: news, stream, failed })
    }
}

/// One of our streams for a program, and the streams of the program that go there now.
struct Place {
    holders: Vec<u32>,
    source: Source,
}

/// The name of a track. The first tracks have fixed names, and nothing else may have them.
fn label(p: &Playback) -> String {
    match &p.title[..] {
        "" if p.program == MIX || p.program == REST || PARTS.contains(&&p.program[..]) => format!("{} (program)", p.program),
        "" => p.program.clone(),
        t => format!("{}: {t}", p.program),
    }
}

/// The place for a new stream. `held`: how many streams go to each place now. `rings` are those of the places.
/// A browser makes a new stream after each pause, so one that is free and had the same program is the best. The number after
/// the last one: make a new place. None: all are in use.
fn place(held: &[usize], rings: &[AudioRing], program: &str, name: &str) -> Option<usize> {
    let find = |f: &dyn Fn(usize) -> bool| (0..held.len()).find(|i| f(*i));
    let same = |i: usize| rings[i].program.0 == program;
    find(&|i| held[i] == 0 && same(i) && rings[i].name == name)
        .or_else(|| find(&|i| held[i] == 0 && same(i)))
        .or_else(|| Some(held.len()).filter(|n| *n < PROGRAMS))
        .or_else(|| find(&|i| held[i] == 0 && rings[i].silent()))
        .or_else(|| find(&same))
}

/// The samples in a buffer, and if PipeWire says that they are silence.
unsafe fn sound_in<'a>(b: *mut pipewire::sys::pw_buffer) -> Option<(&'a [i16], bool)> {
    let s = &*(*b).buffer;
    if s.n_datas == 0 || (*s.datas).data.is_null() || (*s.datas).chunk.is_null() {
        return None;
    }
    let (d, c) = (&*s.datas, &*(*s.datas).chunk);
    let from = c.offset.min(d.maxsize);
    let n = c.size.min(d.maxsize - from) as usize / 4 * 2;
    let p = (d.data as *const u8).add(from as usize) as *const i16;
    (n > 0 && p.is_aligned()).then(|| (std::slice::from_raw_parts(p, n), c.flags as u32 & sys::SPA_CHUNK_FLAG_EMPTY != 0))
}

/// The sample position of a moment. `start` is the moment of video frame 0.
fn to_pos(ts: i64, start: i64) -> i64 {
    ((ts - start) as i128 * RATE as i128 / NS as i128) as i64
}

/// The audio thread. `start` is the moment of video frame 0.
/// `desktop` and `mic`: None = off, else the name of the device (empty = the default one).
pub fn run(sh: Arc<AudioShared>, start: i64, desktop: Option<&str>, mic: Option<&str>) -> Result<()> {
    println!("thread audio {}", thread_id());
    let link = Link::new(None)?;
    // A save ends the sleep of this thread: it wants the newest sound at once.
    let waker = Waker::new()?;
    let woken = Rc::new(Cell::new(false));
    let woken2 = woken.clone();
    let _io = link.main.loop_().add_io(waker.fd(), pipewire::spa::support::system::IoFlags::IN, move |fd| {
        let mut b = [0u8; 8];
        unsafe { libc::read(std::os::fd::AsRawFd::as_raw_fd(fd), b.as_mut_ptr() as *mut _, 8) };
        woken2.set(true);
    });
    *sh.waker.lock().unwrap() = Some(waker);

    let mut coder = Coder::new()?;
    let flushed = {
        // After an error the rings can end at different places.
        let mut r = sh.rings.lock().unwrap();
        let end = r.iter().map(|r| r.end()).max().unwrap_or(0);
        r.iter_mut().for_each(|r| r.fill(end));
        end as i64 * FRAME
    };
    let lanes: Lanes = Rc::new(RefCell::new((0..4).map(|_| Lane::new(flushed)).collect()));
    let mut sources = vec![];
    let output = Rc::new(Cell::new(0));
    for (mic, want) in [(false, desktop), (true, mic)] {
        if let Some(want) = want {
            let told = Told::default();
            sources.push((Source::open(&link, if mic { From::Mic } else { From::Output }, want, &lanes, start, &sh, &told, &output)?, mic, want, told));
            sh.devices.lock().unwrap()[mic as usize] = if want.is_empty() { "default".into() } else { want.into() };
        }
    }
    // More than one source: the parts get their own rings and encoders. After an error they are there already.
    let parts = || -> Result<Vec<Coder>> {
        let mut r = sh.rings.lock().unwrap();
        if r.len() == 1 {
            let parts = [r[0].twin(false, REST), r[0].twin(false, PARTS[1]), r[0].twin(false, PARTS[2])];
            r.extend(parts);
        }
        (1..r.len()).map(|_| Coder::new_quiet()).collect()
    };
    let mut coders: Vec<Coder> = vec![];
    if sources.len() > 1 || sh.rings.lock().unwrap().len() > 1 {
        coders = parts()?;
    }
    // The programs that play, and our streams for them. Each one is there from the first moment on that it is necessary.
    let mut wires = desktop.map(|_| Wires::new(&link)).transpose()?;
    let told_other = Told::default();
    let open = |f: From| Source::open(&link, f, "", &lanes, start, &sh, &told_other, &output);
    let rest = wires.as_ref().map(|_| open(From::Rest)).transpose()?;
    let mut own_voice: Option<Source> = None;
    let mut programs: Vec<Place> = vec![];
    let mut full: Vec<u32> = vec![];
    for i in 4..sh.rings.lock().unwrap().len() {
        lanes.borrow_mut().push(Lane::new(flushed));
        programs.push(Place { holders: vec![], source: open(From::Program(i - 4))? });
    }
    // Does the mix need the voice chat? Each from a moment on.
    let mut ways = std::collections::VecDeque::from([(i64::MIN, false)]);
    let mut look = false;
    // The number of the last program that got a place.
    let mut marks = sh.rings.lock().unwrap().iter().map(|r| r.program.1).max().unwrap_or(0);
    let mut pcm = [0i16; FRAME as usize * 2];
    let mut parts_pcm = vec![[0i16; FRAME as usize * 2]; 4 + PROGRAMS];
    let mut next = now();
    let mut look_at = 0;
    while !sh.quit.load(Ordering::Relaxed) {
        // PipeWire wakes this thread for each packet. That is short work: the packet goes to its lane.
        link.wait(((next - now()) / 1_000_000 + 1).clamp(0, 250));
        if link.is_gone() {
            return Err(Error::other("PipeWire ended"));
        }
        if let (Some(w), Some(want)) = (&mut wires, desktop) {
            if std::mem::take(&mut look) {
                w.again();
            }
            let id = |s: &Option<Source>| s.as_ref().map(|s| s.stream.node_id());
            let ends = Ends {
                desktop: sources[0].0.stream.node_id(),
                voice: id(&own_voice),
                rest: id(&rest),
                programs: programs.iter().flat_map(|p| p.holders.iter().map(|h| (*h, p.source.stream.node_id()))).collect(),
                full: full.clone(),
            };
            if let Some(p) = w.update(&ends, want.is_empty()) {
                output.set(p.output);
                if !(p.voice.is_empty() && p.programs.is_empty()) && coders.is_empty() {
                    coders = parts()?;
                }
                if !p.voice.is_empty() && own_voice.is_none() {
                    own_voice = Some(open(From::Voice)?);
                    look = true;
                }
                if !coders.is_empty() {
                    let was = std::mem::take(&mut full);
                    programs.iter_mut().for_each(|x| x.holders.retain(|h| p.programs.iter().any(|p| p.id == *h)));
                    for new in &p.programs {
                        let mut r = sh.rings.lock().unwrap();
                        if programs.iter().any(|x| x.holders.contains(&new.id)) {
                            continue;
                        }
                        let Some(i) = place(&programs.iter().map(|x| x.holders.len()).collect::<Vec<_>>(), &r[4..], &new.program, &label(new)) else {
                            full.push(new.id);
                            look |= !was.contains(&new.id);
                            continue;
                        };
                        look = true;
                        if i == programs.len() {
                            let (ring, at) = (r[0].twin(false, ""), lanes.borrow()[0].flushed);
                            r.push(ring);
                            lanes.borrow_mut().push(Lane::new(at));
                            coders.push(Coder::new_quiet()?);
                            programs.push(Place { holders: vec![], source: open(From::Program(i))? });
                        }
                        if r[4 + i].program.0 != new.program {
                            marks += 1;
                            r[4 + i].program = (new.program.clone(), marks);
                        }
                        programs[i].holders.push(new.id);
                    }
                    if full != was && !full.is_empty() {
                        crate::log::note(format!("{} streams play. The last ones are together in the track \"{REST}\"", p.programs.len()));
                    }
                    // The names, also of those that began something else.
                    let mut r = sh.rings.lock().unwrap();
                    for (i, x) in programs.iter().enumerate() {
                        let Some(name) = x.holders.first().and_then(|h| p.programs.iter().find(|p| p.id == *h)).map(label) else { continue };
                        let taken = |n: &str| r.iter().enumerate().any(|(k, r)| k != 4 + i && r.name == n);
                        let name = (1..).map(|k| if k == 1 { name.clone() } else { format!("{name} {k}") }).find(|n| !taken(n)).unwrap();
                        if r[4 + i].name != name {
                            crate::log::note(format!("A track of its own: {name}"));
                            r[4 + i].name = name;
                        }
                    }
                }
                *sh.playing.lock().unwrap() = p.programs.iter().map(label).chain(Some(format!("Voice: {}", p.voice)).filter(|_| !p.voice.is_empty())).collect::<Vec<_>>().join("\t");
                if ways.back().unwrap().1 != p.elsewhere {
                    // New wires need a moment.
                    ways.push_back((to_pos(now() + if p.elsewhere { 100_000_000 } else { 0 }, start), p.elsewhere));
                }
                if !p.voice.is_empty() {
                    tell(&told_other, format!("The voice chat has a track of its own: {}{}", p.voice, if p.elsewhere { " (on another device)" } else { "" }));
                }
            }
        }
        let t = now();
        if !woken.replace(false) && t < next {
            continue;
        }
        next = t + EVERY;
        // No device was there. Look for one from time to time.
        if t >= look_at {
            look_at = t + 2 * NS;
            // Maybe an old track is all silence now, and a stream without a place can have it.
            look |= !full.is_empty();
            for (s, mic, want, told) in sources.iter_mut().filter(|s| s.0.failed.get()) {
                *s = Source::open(&link, if *mic { From::Mic } else { From::Output }, want, &lanes, start, &sh, told, &output)?;
                look = true;
            }
        }
        let mut lanes = lanes.borrow_mut();
        while lanes[0].flushed + FRAME <= to_pos(t, start) - MARGIN {
            while ways.get(1).is_some_and(|w| w.0 <= lanes[0].flushed) {
                ways.pop_front();
            }
            let (_, voice) = ways[0];
            let mut on = [false; 4 + PROGRAMS];
            for (i, l) in lanes.iter_mut().enumerate() {
                on[i] = l.take(&mut parts_pcm[i]);
            }
            if on[2] {
                on[2] = mic_level(&mut parts_pcm[2], sh.mic_volume.load(Ordering::Relaxed));
            }
            let any = on[0] || on[1] && voice || on[2];
            if any {
                for (k, o) in pcm.iter_mut().enumerate() {
                    let sum: i32 = [0, 1, 2].into_iter().filter(|i| on[*i] && (*i != 1 || voice)).map(|i| parts_pcm[i][k] as i32).sum();
                    *o = sum.clamp(-32768, 32767) as i16;
                }
            }
            coder.frame(&mut pcm, any, &mut |f| sh.rings.lock().unwrap()[0].push(f))?;
            for (i, c) in coders.iter_mut().enumerate() {
                // The ring of a part has one place more than its coder: the first ring is the mix.
                let from = if i > 2 { i + 1 } else if i == 0 { 3 } else { i };
                c.frame(&mut parts_pcm[from], on[from], &mut |f| sh.rings.lock().unwrap()[i + 1].push(f))?;
            }
        }
    }
    Ok(())
}

/// AAC with the encoder of FFmpeg.
pub struct Aac {
    coder: av::Coder,
    // One input and one output, used again for each frame.
    frame: av::Frame,
    packet: av::Packet,
    time: i64,
}

impl Aac {
    pub fn new() -> Result<Self> {
        Self::with(AAC_BITRATE)
    }

    pub fn with(bitrate: u32) -> Result<Self> {
        let mut c = av::Coder::encoder("aac")?;
        let mut frame = av::Frame::new()?;
        c.sample_rate = RATE as i32;
        c.sample_fmt = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP;
        c.time_base = ff::AVRational { num: 1, den: RATE as i32 };
        c.bit_rate = bitrate as i64;
        c.profile = ff::AV_PROFILE_AAC_LOW;
        (frame.nb_samples, frame.sample_rate) = (FRAME as i32, RATE as i32);
        frame.format = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32;
        unsafe {
            ff::av_channel_layout_default(&mut c.ch_layout, 2);
            ff::av_channel_layout_default(&mut frame.ch_layout, 2);
        }
        // The default search of FFmpeg 9 takes 29 ms for one second of sound on a slow processor, and this one 11 ms.
        c.open(&[("aac_coder", "fast".into())])?;
        frame.allocate()?;
        let mut a = Aac { coder: c, frame, packet: av::Packet::new()?, time: 0 };
        // The first frame gives nothing. From now on there is one out for each one in.
        a.encode(&[0; FRAME as usize * 2], &mut |_| ())?;
        Ok(a)
    }

    /// Encode one block of 1024 stereo samples. Each finished AAC frame goes to `sink`.
    pub fn encode(&mut self, pcm: &[i16], sink: &mut dyn FnMut(&[u8])) -> Result<()> {
        assert_eq!(pcm.len(), FRAME as usize * 2);
        self.frame.writable()?;
        for c in 0..2 {
            // Safe: `allocate` made a plane with 1024 numbers for each channel.
            let out = unsafe { std::slice::from_raw_parts_mut(self.frame.data[c] as *mut f32, FRAME as usize) };
            for (o, s) in out.iter_mut().zip(pcm.chunks_exact(2)) {
                *o = s[c] as f32 / 32768.0;
            }
        }
        self.frame.pts = self.time;
        self.time += FRAME;
        self.coder.send(Some(&self.frame))?;
        while self.coder.receive(&mut self.packet)? {
            if self.packet.size > 0 {
                sink(self.packet.bytes());
            }
        }
        Ok(())
    }
}

/// All devices that are there now: the id, and the name for people. True = microphones.
pub fn devices(mic: bool) -> Vec<(String, String)> {
    let list = || -> Result<Vec<(String, String)>> {
        let link = Link::new(None)?;
        let registry = link.core.get_registry_rc().map_err(pw::err("the list of devices"))?;
        let found = Rc::new(RefCell::new(vec![]));
        let found2 = found.clone();
        let want = if mic { "Audio/Source" } else { "Audio/Sink" };
        let _news = registry
            .add_listener_local()
            .global(move |g| {
                let Some(p) = g.props else { return };
                let kind = p.get(*MEDIA_CLASS).unwrap_or("");
                // Also "Audio/Source/Virtual": a microphone after a noise filter.
                if kind.starts_with(want) || kind == "Audio/Duplex" {
                    if let Some(id) = p.get(*NODE_NAME) {
                        found2.borrow_mut().push((id.to_string(), p.get(*NODE_DESCRIPTION).unwrap_or(id).to_string()));
                    }
                }
            })
            .register();
        // The answer to this comes after all the objects.
        let done = Rc::new(Cell::new(false));
        let done2 = done.clone();
        let last = link.core.sync(0).map_err(pw::err("PipeWire"))?;
        let _end = link.core.add_listener_local().done(move |id, seq| done2.set(done2.get() || (id == 0 && seq == last))).register();
        let t = std::time::Instant::now();
        while !done.get() && !link.is_gone() && t.elapsed().as_secs() < 2 {
            link.wait(100);
        }
        let v = found.borrow().clone();
        Ok(v)
    };
    list().unwrap_or_default()
}

/// Play a WAV file with 16 bits and one channel (see sound.rs). Returns when it is over.
pub fn play(wav: &[u8]) -> Result<()> {
    let samples: Rc<Vec<u8>> = Rc::new(wav.get(44..).unwrap_or_default().to_vec());
    let link = Link::new(None)?;
    let p = properties! {
        *MEDIA_TYPE => "Audio",
        *MEDIA_CATEGORY => "Playback",
        *MEDIA_ROLE => "Notification",
        *MEDIA_NAME => "Clip",
        *APP_NAME => "OpenClip",
        *NODE_NAME => "openclip.sound",
    };
    let stream = StreamRc::new(link.core.clone(), "OpenClip", p).map_err(pw::err("the sound"))?;
    let end = Rc::new(Cell::new(None));
    let (end2, end3, at) = (end.clone(), end.clone(), Cell::new(0));
    let _news = stream
        .add_local_listener::<()>()
        .state_changed(move |_, _, _, new| {
            if let StreamState::Error(e) = new {
                end2.set(Some(Err(Error::other(e))));
            }
        })
        .drained(move |_, _| end3.set(Some(Ok(()))))
        .process(move |stream, _| {
            let Some(mut b) = stream.dequeue_buffer() else { return };
            let Some(d) = b.datas_mut().first_mut() else { return };
            let rest = &samples[at.get()..];
            let mut n = 0;
            if let Some(out) = d.data() {
                n = rest.len().min(out.len()) & !1;
                out[..n].copy_from_slice(&rest[..n]);
            }
            let c = d.chunk_mut();
            (*c.offset_mut(), *c.stride_mut(), *c.size_mut()) = (0, 2, n as u32);
            at.set(at.get() + n);
            drop(b);
            if n == 0 {
                let _ = stream.flush(true);
            }
        })
        .register()
        .map_err(pw::err("the sound"))?;
    let f = format(1);
    let mut params = [Pod::from_bytes(&f).unwrap()];
    stream.connect(Direction::Output, None, StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS, &mut params).map_err(pw::err("the sound"))?;
    let t = std::time::Instant::now();
    loop {
        link.wait(100);
        if let Some(r) = end.take() {
            return r;
        }
        if link.is_gone() || t.elapsed().as_secs() > 5 {
            return Err(Error::other("no device plays it"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(frames: &[Vec<u8>]) -> Vec<f32> {
        let mut d = av::Coder::decoder(ff::AVCodecID::AV_CODEC_ID_AAC).unwrap();
        d.sample_rate = RATE as i32;
        unsafe { ff::av_channel_layout_default(&mut d.ch_layout, 2) };
        // The two bytes that `mp4.rs` writes for this format.
        d.set_header(&[0x11, 0x90]).unwrap();
        d.open(&[]).unwrap();
        let mut f = av::Frame::new().unwrap();
        let mut out = vec![];
        for x in frames {
            d.send_packet(Some(&av::Packet::of(x).unwrap())).unwrap();
            while d.receive_frame(&mut f).unwrap() {
                out.extend_from_slice(unsafe { std::slice::from_raw_parts(f.data[0] as *const f32, f.nb_samples as usize) });
            }
        }
        out
    }

    /// Where is a click after the encoder and the decoder? The second click shows that the silence rule does not move the
    /// sound, and the third one the same for a part that starts with silence.
    #[test]
    fn the_delay_of_the_encoder() {
        crate::av::quiet();
        for quiet in [false, true] {
            let mut c = if quiet { Coder::new_quiet() } else { Coder::new() }.unwrap();
            let clicks = [5000i64, 48_000 + 777, 100_000];
            let mut frames: Vec<Vec<u8>> = vec![];
            for k in 0..120 {
                let mut pcm = [0i16; FRAME as usize * 2];
                let mut on = false;
                for i in 0..FRAME {
                    if clicks.iter().any(|c| (0..24).contains(&(k * FRAME + i - c))) {
                        let v = if (k * FRAME + i) / 6 % 2 == 0 { 26_000 } else { -26_000 };
                        (pcm[i as usize * 2], pcm[i as usize * 2 + 1], on) = (v, v, true);
                    }
                }
                let before = frames.len();
                c.frame(&mut pcm, on, &mut |f| frames.push(f.to_vec())).unwrap();
                assert_eq!(frames.len(), before + 1, "one frame out for each frame in");
            }
            let pcm = decode(&frames);
            for at in clicks {
                let near = (at + AAC_DELAY - 2000).max(0) as usize..(at + AAC_DELAY + 2000) as usize;
                let top = pcm[near.clone()].iter().map(|v| v.abs()).fold(0f32, f32::max);
                let first = near.clone().find(|i| pcm[*i].abs() > top * 0.5).unwrap() as i64;
                println!("quiet start: {quiet}, click at {at}: found at {first}, loudness {top:.2}");
                assert!(top > 0.4 && (first - at - AAC_DELAY).abs() <= 6);
            }
        }
    }

    /// The bytes in `SILENT_FRAME` are silence for this decoder too, and they fit between frames of this encoder.
    #[test]
    fn silent_frames() {
        crate::av::quiet();
        let pcm = decode(&vec![SILENT_FRAME.to_vec(); 5]);
        assert!(pcm.len() == 5 * FRAME as usize && pcm.iter().all(|v| *v == 0.0));
    }

    /// Measurement: the time for one minute of sound.
    #[test]
    fn places_for_streams() {
        let sh = AudioShared::new(10, Default::default());
        let ring = |program: &str, name: &str, sound: bool| {
            let mut r = sh.rings.lock().unwrap()[0].twin(false, name);
            r.program = (program.into(), 1);
            r.push(Arc::from(if sound { &[1u8, 2][..] } else { &SILENT_FRAME[..] }));
            r
        };
        let mut v = vec![ring("Firefox", "Firefox: a", true), ring("Firefox", "Firefox: b", true), ring("Mpv", "Mpv", false)];
        // A tab goes on after a pause, another one too, and a third one while both play.
        assert_eq!(place(&[0, 0, 1], &v, "Firefox", "Firefox: b"), Some(1));
        assert_eq!(place(&[1, 0, 1], &v, "Firefox", "Firefox: c"), Some(1));
        assert_eq!(place(&[1, 1, 1], &v, "Firefox", "Firefox: c"), Some(3));
        // No room: a place that was silent for the whole replay, or one with the same program.
        v.extend((3..PROGRAMS).map(|i| ring("X", &format!("X {i}"), true)));
        let held: Vec<usize> = (0..PROGRAMS).map(|i| (i != 2) as usize).collect();
        assert_eq!(place(&held, &v, "Spotify", "Spotify"), Some(2));
        assert_eq!(place(&[1; PROGRAMS], &v, "Firefox", "Firefox: c"), Some(0));
        assert_eq!(place(&[1; PROGRAMS], &v, "Spotify", "Spotify"), None);
        let of = |program: &str, title: &str| label(&Playback { id: 1, program: program.into(), title: title.into() });
        assert_eq!([of("Firefox", "A song"), of("Game", ""), of("OpenClip", "")], ["Firefox: A song", "Game (program)", "OpenClip (program)"]);
    }

    #[test]
    #[ignore]
    fn time_for_one_minute() {
        let mut a = Aac::new().unwrap();
        let mut r = 1u32;
        let t = std::time::Instant::now();
        let mut bytes = 0;
        for k in 0..60 * RATE / FRAME {
            let mut pcm = [0i16; FRAME as usize * 2];
            for (i, s) in pcm.iter_mut().enumerate() {
                r = r.wrapping_mul(1664525).wrapping_add(1013904223);
                *s = (((k * FRAME * 2 + i as i64) as f32 * 0.03).sin() * 9000.0) as i16 + (r >> 20) as i16;
            }
            a.encode(&pcm, &mut |f| bytes += f.len()).unwrap();
        }
        println!("{:.0} ms, {:.0} kbit/s", t.elapsed().as_secs_f64() * 1000.0, bytes as f64 * 8.0 / 60_000.0);
    }

    /// What PipeWire has now. Needs a session.
    #[test]
    #[ignore]
    fn list_of_devices() {
        pipewire::init();
        println!("outputs {:?}\nmicrophones {:?}", devices(false), devices(true));
    }
}
