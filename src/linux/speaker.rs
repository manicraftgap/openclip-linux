//! The sound of the player goes to PipeWire, and PipeWire tells when each point of it is really heard. That is the clock of
//! the player: the pictures follow the sound and never the other way round, because an ear hears each correction.

use crate::audio::RATE;
use crate::os::now;
use crate::pw::{self, sys, Link};
use pipewire::keys::*;
use pipewire::properties::properties;
use pipewire::spa::{param::ParamType, pod::Pod, utils::Direction, utils::SpaTypes};
use pipewire::stream::{StreamFlags, StreamRc, StreamState};
use std::cell::Cell;
use std::io::Result;
use std::rc::Rc;

/// The place in the clip that is heard now.
#[derive(Default, Clone, Copy)]
pub struct Clock(Option<(i64, f64)>);

impl Clock {
    /// At the moment `t` (in ns) second `place` of the clip is heard.
    pub fn tell(&mut self, t: i64, place: f64) {
        let place = match self.at(t) {
            // The reports of PipeWire shake a little. The pictures would shake with them, so the clock takes a small part of
            // each difference. A large one is real, for example after another device was chosen.
            Some(old) if (place - old).abs() < 0.04 => old + (place - old) * 0.05,
            _ => place,
        };
        self.0 = Some((t, place));
    }

    pub fn at(&self, t: i64) -> Option<f64> {
        self.0.map(|(t0, p)| p + (t - t0) as f64 / 1e9)
    }

    pub fn stop(&mut self) {
        self.0 = None;
    }

    pub fn runs(&self) -> bool {
        self.0.is_some()
    }
}

/// What the speaker asks its owner. All calls come from the thread of `run`.
pub trait Tape {
    /// Fill this with the next sound. `heard`: the moment when its first point is heard.
    fn fill(&self, out: &mut [[f32; 2]], heard: i64);
    /// Does it play now? None: this is the end.
    fn plays(&self) -> Option<bool>;
}

/// Send the sound to the default device until `Tape::plays` says that it is over.
pub fn run(tape: Rc<dyn Tape>, name: &str, waker: &crate::os::Waker) -> Result<()> {
    let link = Link::new(None)?;
    let _io = link.main.loop_().add_io(waker.fd(), pipewire::spa::support::system::IoFlags::IN, |fd| {
        let mut b = [0u8; 8];
        unsafe { libc::read(std::os::fd::AsRawFd::as_raw_fd(fd), b.as_mut_ptr() as *mut _, 8) };
    });
    let p = properties! {
        *MEDIA_TYPE => "Audio",
        *MEDIA_CATEGORY => "Playback",
        *MEDIA_ROLE => "Movie",
        *MEDIA_NAME => name,
        *APP_NAME => "OpenClip",
        *NODE_NAME => "openclip.player",
        // About 21 ms. A shorter time would wake the processor more often, and nobody hears the difference.
        *NODE_LATENCY => "1024/48000",
    };
    let stream = StreamRc::new(link.core.clone(), "OpenClip", p).map_err(pw::err("the sound of the player"))?;
    let failed = Rc::new(Cell::new(false));
    let (failed2, tape2) = (failed.clone(), tape.clone());
    let _news = stream
        .add_local_listener::<()>()
        .state_changed(move |_, _, _, new| {
            if let StreamState::Error(e) = &new {
                crate::log::note(format!("The sound of the player: {e}"));
            }
            failed2.set(matches!(new, StreamState::Error(_)));
        })
        .process(move |stream, _| {
            // Safe: the buffer belongs to us until it goes back.
            unsafe {
                let b = stream.dequeue_raw_buffer();
                if b.is_null() {
                    return;
                }
                let s = &*(*b).buffer;
                if s.n_datas > 0 && !(*s.datas).data.is_null() && !(*s.datas).chunk.is_null() {
                    let d = &*s.datas;
                    let most = d.maxsize as usize / 8;
                    let n = if (*b).requested > 0 { most.min((*b).requested as usize) } else { most.min(1024) };
                    // Before this sound come the parts that wait in PipeWire, and the way to the speaker.
                    let heard = stream.time().map_or(now(), |t| {
                        let way = t.delay() as i128 * 1_000_000_000 * t.rate().num as i128 / t.rate().denom.max(1) as i128;
                        let wait = (t.queued() + t.buffered()) as i64 * 1_000_000_000 / RATE;
                        (if t.now() > 0 { t.now() } else { now() }) + way as i64 + wait
                    });
                    tape2.fill(std::slice::from_raw_parts_mut(d.data as *mut [f32; 2], n), heard);
                    let c = &mut *d.chunk;
                    (c.offset, c.stride, c.size) = (0, 8, n as u32 * 8);
                    // In the unit of `queued`.
                    (*b).size = n as u64;
                }
                stream.queue_raw_buffer(b);
            }
        })
        .register()
        .map_err(pw::err("the sound of the player"))?;
    let f = {
        use pipewire::spa::param::audio::{AudioFormat, AudioInfoRaw};
        let mut f = AudioInfoRaw::new();
        f.set_format(AudioFormat::F32LE);
        f.set_rate(RATE as u32);
        f.set_channels(2);
        let mut at = [0; 64];
        at[..2].copy_from_slice(&[sys::SPA_AUDIO_CHANNEL_FL, sys::SPA_AUDIO_CHANNEL_FR]);
        f.set_position(at);
        pw::param(SpaTypes::ObjectParamFormat, ParamType::EnumFormat, f.into())
    };
    let mut params = [Pod::from_bytes(&f).unwrap()];
    stream.connect(Direction::Output, None, StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::INACTIVE, &mut params).map_err(pw::err("the sound of the player"))?;
    let mut on = false;
    loop {
        let Some(want) = tape.plays() else { return Ok(()) };
        if want != on {
            on = want;
            stream.set_active(on).map_err(pw::err("the sound of the player"))?;
        }
        if failed.get() || link.is_gone() {
            return Err(std::io::Error::other("no device plays it"));
        }
        link.wait(if on { 250 } else { 5000 });
    }
}
