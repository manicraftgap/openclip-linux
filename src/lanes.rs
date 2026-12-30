//! The sound on its way from the devices to a clip, without the devices: the place of each packet, the silence between
//! them, the buffer with the last seconds, and the encoder with the silence rule. This was in audio.rs before. Now
//! audio.rs has only what is different on each system: the devices, `run`, and the encoder `Aac`.

use crate::audio::Aac;
use crate::os::{Result, Waker};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

pub const RATE: i64 = 48000;
/// Samples in one AAC frame.
pub const FRAME: i64 = 1024;
pub const AAC_BITRATE: u32 = 160_000;
/// One AAC frame (LC, stereo) that decodes to silence. The audio thread uses it for
/// silence and does not run the encoder then. The test `silent_frame_file` checks it.
pub const SILENT_FRAME: [u8; 9] = [0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80];
/// The encoder must get this number of silent frames before the audio thread stops it.
/// Then the encoder holds no sound from before, and the change is not audible.
const SILENT_BEFORE_SKIP: u32 = 4;

/// The last seconds of AAC frames. Frame k has the number `first + position`.
pub struct AudioRing {
    /// The name of its track in a clip.
    pub name: String,
    /// The program that it is for, and a number. Another program in the same ring gets another number.
    pub program: (String, u32),
    pub(crate) frames: VecDeque<Arc<[u8]>>,
    pub first: u64,
    max: usize,
}

impl AudioRing {
    /// Another ring for the same time. With `same` it holds the same sound, else silence.
    pub fn twin(&self, same: bool, name: &str) -> AudioRing {
        let silent: Arc<[u8]> = Arc::from(&SILENT_FRAME[..]);
        let frames = if same { self.frames.clone() } else { self.frames.iter().map(|_| silent.clone()).collect() };
        AudioRing { name: name.into(), program: Default::default(), frames, first: self.first, max: self.max }
    }
    /// All of it is silence.
    #[cfg(target_os = "linux")]
    pub fn silent(&self) -> bool {
        self.frames.iter().all(|f| f[..] == SILENT_FRAME)
    }
    /// Silence until frame `end`.
    pub(crate) fn fill(&mut self, end: u64) {
        while self.end() < end {
            self.push(Arc::from(&SILENT_FRAME[..]));
        }
    }
    pub fn push(&mut self, f: Arc<[u8]>) {
        self.frames.push_back(f);
        if self.frames.len() > self.max {
            self.frames.pop_front();
            self.first += 1;
        }
    }
    pub fn end(&self) -> u64 {
        self.first + self.frames.len() as u64
    }
    /// Frames `from..to` that are in the buffer. Returns the number of the first one.
    pub fn range(&self, from: u64, to: u64) -> (u64, Vec<Arc<[u8]>>) {
        let a = from.max(self.first);
        let b = to.min(self.end());
        if b <= a {
            return (a, Vec::new());
        }
        (a, self.frames.range((a - self.first) as usize..(b - self.first) as usize).cloned().collect())
    }
    pub fn bytes(&self) -> usize {
        self.frames.iter().map(|f| f.len()).sum()
    }
}

/// The name of the track with the mix.
pub const MIX: &str = "OpenClip";
/// The names of the separate tracks in a clip. The editor finds them by these names.
pub const PARTS: [&str; 3] = ["Game", "Voice", "Microphone"];
/// After them come programs, each with its own name: a browser, a music player. So many separate tracks can a clip have.
/// The recorder makes them only on Linux.
pub const SOUNDS: usize = PARTS.len() + 16;
/// The first part: the game on Windows. On Linux each program has a part of its own, and this is the rest.
pub const REST: &str = if cfg!(windows) { PARTS[0] } else { "Other" };

pub struct AudioShared {
    /// The mix of all sound, then `REST`, the voice chat, the microphone, then programs. All but the mix are only there when there is more than one source.
    pub rings: Mutex<Vec<AudioRing>>,
    pub quit: AtomicBool,
    /// Times a source jumped to a new position (after silence or a glitch).
    pub resyncs: AtomicU32,
    /// Packets that came too late for the mixer.
    pub late: AtomicU32,
    /// Times a device was opened.
    pub opens: AtomicU32,
    /// The audio thread. `wake` ends its sleep.
    pub(crate) waker: Mutex<Option<Waker>>,
    /// The ids of the devices in use: desktop sound, microphone.
    pub devices: Mutex<[String; 2]>,
    /// The programs that play now, for the state of the recorder.
    #[cfg(target_os = "linux")]
    pub playing: Mutex<String>,
    /// Loudness of the microphone in percent. It can change while the recorder runs.
    pub(crate) mic_volume: Arc<AtomicU32>,
}

impl AudioShared {
    pub fn new(seconds: u32, mic_volume: Arc<AtomicU32>) -> Arc<Self> {
        Arc::new(AudioShared {
            rings: Mutex::new(vec![AudioRing { name: MIX.into(), program: Default::default(), frames: VecDeque::new(), first: 0, max: (seconds as i64 * RATE / FRAME + 2) as usize }]),
            quit: AtomicBool::new(false),
            resyncs: AtomicU32::new(0),
            late: AtomicU32::new(0),
            opens: AtomicU32::new(0),
            waker: Mutex::new(None),
            devices: Default::default(),
            #[cfg(target_os = "linux")]
            playing: Default::default(),
            mic_volume,
        })
    }
    /// Make the audio thread work now. A save uses this: it wants the newest sound at once.
    pub fn wake(&self) {
        if let Some(w) = self.waker.lock().unwrap().as_ref() {
            w.wake();
        }
    }
}

/// One second of the sound of one source, addressed by the absolute sample position.
pub(crate) struct Lane {
    buf: Vec<i16>,
    /// The position after the last sample that is not zero.
    sound_end: i64,
    /// All positions before this one are final and were given to the encoder.
    pub(crate) flushed: i64,
    /// Position of the next sample when the stream continues without a gap.
    next: i64,
    /// A new source starts here. What it has from before is there already.
    floor: i64,
}

impl Lane {
    pub(crate) fn new(flushed: i64) -> Self {
        Lane { buf: vec![0; RATE as usize * 2], sound_end: 0, flushed, next: i64::MIN / 2, floor: 0 }
    }

    /// The next packet comes from another source. It takes over where this one ends.
    pub(crate) fn follow(&mut self) {
        self.floor = self.next;
        self.next = i64::MIN / 2;
    }

    /// One packet. `at` is the position of its time stamp. `data` is None for silence.
    pub(crate) fn packet(&mut self, at: i64, frames: i64, data: Option<&[i16]>, sh: &AudioShared) {
        // Small differences are clock jitter. A large one is a real gap.
        if (at - self.next).abs() > RATE / 50 {
            self.next = at;
            sh.resyncs.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(d) = data {
            if !self.add(self.next, d) {
                sh.late.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.next += frames;
    }

    fn add(&mut self, pos: i64, data: &[i16]) -> bool {
        let mut all = true;
        for (i, s) in data.chunks_exact(2).enumerate() {
            let p = pos + i as i64;
            if p < self.floor {
                continue;
            }
            if p < self.flushed || p >= self.flushed + RATE {
                all = false;
                continue;
            }
            if s[0] != 0 || s[1] != 0 {
                let idx = (p % RATE) as usize * 2;
                self.buf[idx] = s[0];
                self.buf[idx + 1] = s[1];
                self.sound_end = self.sound_end.max(p + 1);
            }
        }
        all
    }
    /// Take the next frame. Returns false when the frame is silence (`out` is not written then).
    pub(crate) fn take(&mut self, out: &mut [i16]) -> bool {
        if self.sound_end <= self.flushed {
            self.flushed += FRAME;
            return false;
        }
        for i in 0..FRAME {
            let idx = ((self.flushed + i) % RATE) as usize * 2;
            for k in 0..2 {
                out[i as usize * 2 + k] = std::mem::take(&mut self.buf[idx + k]);
            }
        }
        self.flushed += FRAME;
        true
    }
}

/// The encoder with the silence rule: silence costs no encoder work.
pub struct Coder {
    aac: Aac,
    silent: Arc<[u8]>,
    silent_run: u32,
}

impl Coder {
    pub fn new() -> Result<Self> {
        Ok(Coder { aac: Aac::new()?, silent: Arc::from(&SILENT_FRAME[..]), silent_run: 0 })
    }
    /// For a part that starts with silence. The first frames of a new encoder are not `SILENT_FRAME`.
    pub fn new_quiet() -> Result<Self> {
        Ok(Coder { silent_run: SILENT_BEFORE_SKIP, ..Self::new()? })
    }
    /// True when the encoder holds only silence. Then silent frames do not go through it.
    pub fn quiet(&self) -> bool {
        self.silent_run >= SILENT_BEFORE_SKIP
    }
    /// One frame of 1024 stereo samples. `sound` is false when the frame is silence (`pcm` is not read then).
    pub fn frame(&mut self, pcm: &mut [i16], sound: bool, out: &mut dyn FnMut(Arc<[u8]>)) -> Result<()> {
        if sound {
            self.silent_run = 0;
        } else if self.quiet() {
            out(self.silent.clone());
            return Ok(());
        } else {
            self.silent_run += 1;
            pcm.fill(0);
        }
        self.aac.encode(pcm, &mut |f| out(Arc::from(f)))
    }
}

/// Give the microphone its loudness in percent. Returns false when nothing is left.
pub(crate) fn mic_level(pcm: &mut [i16], percent: u32) -> bool {
    if percent != 100 {
        for x in pcm.iter_mut() {
            *x = (crate::cut::louder(*x as f32 / 32768.0, percent as f32 / 100.0) * 32767.0) as i16;
        }
    }
    percent > 0
}
