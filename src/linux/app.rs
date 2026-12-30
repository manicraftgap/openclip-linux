//! The background program: it starts the recorder and looks after it, and has the tray icon, the popups and the socket for
//! the command line. There is no window. Keys belong to the compositor: they start `openclip --save` (see ipc.rs).
//!
//! It is one loop that waits for messages, like the window procedure on Windows, and it has the same messages. The threads of
//! the other parts change nothing here, they post.

use crate::film;
use crate::ipc::{Asker, ASKED};
use crate::os::{mailbox, WM_APP};
use crate::recorder::{self, Config, Shared, STATE_ERROR, STATE_RECORDING, STATE_STARTING, WM_APP_SAVED};
use crate::settings::Settings;
use crate::toast::{show, Kind};
use crate::tray::{Face, Mark, Tray};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The tray menu asks for one of the `CMD_` numbers.
pub const WM_APP_COMMAND: u32 = WM_APP + 8;
/// A question of the command line is in `ipc::ASKED`.
pub const WM_APP_ASKED: u32 = WM_APP + 11;

pub const CMD_SAVE: usize = 1;
pub const CMD_FOLDER: usize = 2;
pub const CMD_SETTINGS: usize = 3;
pub const CMD_QUIT: usize = 6;
pub const CMD_PAUSE: usize = 7;
/// There is a picture for the Discord status.
pub const CMD_COVER: usize = 8;
/// Start or stop a recording.
pub const CMD_RECORD: usize = 9;
/// Choose another screen.
pub const CMD_PICK: usize = 10;
/// Open the window, or bring it to the front.
pub const CMD_WINDOW: usize = 11;

/// So long the program waits at its end for a clip that goes to a slow disk.
const LAST_SAVE: Duration = Duration::from_secs(120);
/// The time between two looks at the recorder and at the window in front.
const LOOK: Duration = Duration::from_secs(2);

struct App {
    settings: Settings,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    tray: Option<Tray>,
    /// The icon shows until this moment that a clip was saved.
    flash: Option<Instant>,
    /// The recorder is stopped by the user. It needs no work and no buffer then.
    paused: bool,
    /// The popup "Replay is on" did not come yet.
    greet: bool,
    /// The user started a recording and did not see a popup for it.
    film_asked: bool,
    /// New settings wait for the end of the recording.
    later: bool,
    guard: recorder::Guard,
    last_saved: String,
    watch: crate::games::Watch,
    /// Who waits for a clip: one entry for each result that will come. Two orders in the same moment give one clip.
    savers: VecDeque<Vec<Asker>>,
    /// Who waits for the end of the recording.
    filmers: Vec<Asker>,
    /// For the log: the game that it has, and the frames and late frames of the last minute.
    noted: Option<String>,
    counted: (Instant, u64, u64),
    quit: bool,
    /// There is a program with a window.
    window: bool,
    /// The status in Discord, what it shows, and the games without a picture.
    discord: Option<crate::discord::Status>,
    playing: Option<crate::discord::Playing>,
    no_cover: Vec<String>,
}

/// Open a file or a folder with the program that the user has for it.
fn open(target: &Path) {
    let target = target.to_path_buf();
    // The other program can stay for hours. Somebody must take its result at the end.
    std::thread::spawn(move || {
        if let Err(e) = crate::ask::with_signals(std::process::Command::new("xdg-open").arg(&target)).status() {
            crate::log::note(format!("xdg-open does not start: {e}"));
        }
    });
}

/// The program with the window, `openclip-ui`. None: only the recorder is installed.
pub fn window() -> Option<PathBuf> {
    crate::ask::find("openclip-ui", "OPENCLIP_UI")
}

/// Open the window. When there is one already, it comes to the front: `openclip-ui` looks after that.
fn open_window() {
    let Some(p) = window() else { return };
    let mut c = std::process::Command::new(p);
    // The permission of the bar to take the keys away from the window in front.
    c.env_remove("XDG_ACTIVATION_TOKEN");
    if let Some(t) = crate::tray::TOKEN.lock().unwrap().take() {
        c.env("XDG_ACTIVATION_TOKEN", t);
    }
    if let Err(e) = crate::ask::start(&mut c) {
        crate::log::note(format!("The window does not start: {e}"));
    }
}

fn name_of(p: &Path) -> String {
    p.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())
}

/// Lines of `/proc/self/status` in bytes.
fn memory(name: &str) -> u64 {
    let t = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    t.lines().find_map(|l| l.strip_prefix(name)?.trim_start_matches(':').trim().strip_suffix(" kB")?.parse::<u64>().ok()).unwrap_or(0) * 1024
}

fn cpu_ms() -> i64 {
    // Safe: it only writes to `u`.
    let u = unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        u
    };
    let ms = |t: libc::timeval| t.tv_sec * 1000 + t.tv_usec / 1000;
    ms(u.ru_utime) + ms(u.ru_stime)
}

impl App {
    fn config(&self) -> Config {
        let s = &self.settings;
        Config {
            fps: s.fps,
            clip_seconds: s.longest(),
            rc: crate::encoder::RateControl::Quality(s.quality),
            quality: Some(s.quality),
            height: s.height,
            folder: s.folder.clone(),
            desktop_audio: s.desktop_audio,
            mic: s.mic,
            sound_device: s.sound_device.clone(),
            mic_device: s.mic_device.clone(),
            disk: s.disk,
            test: false,
            probe: 0,
            trim: true,
            no_fill: false,
            no_direct: false,
            no_shader: false,
        }
    }

    fn naming(&self) -> recorder::Naming {
        let s = &self.settings;
        recorder::Naming { pattern: s.name.clone(), date: s.date, folders: s.folders }
    }

    fn state(&self) -> u32 {
        self.shared.state.load(Ordering::Relaxed)
    }

    fn popup(&self, kind: Kind, more: Option<String>) {
        if self.settings.sound {
            match kind {
                Kind::Saved | Kind::Filmed => crate::sound::play(true, false),
                Kind::Failed | Kind::FilmFailed | Kind::FilmFull | Kind::FilmKept | Kind::Stopped => crate::sound::play(false, false),
                _ => {}
            }
        }
        // As on Windows: bad news come also without the popups.
        if self.settings.popup || !matches!(kind, Kind::Saved | Kind::Failed | Kind::Ready | Kind::Filming) {
            show(kind, more);
        }
    }

    fn start_recorder(&mut self) {
        let film = self.filming();
        self.shared = Shared::new();
        // A recording goes on in a new file.
        self.shared.film.store(film, Ordering::Relaxed);
        self.later = false;
        self.shared.notify.store(1, Ordering::Relaxed);
        *self.shared.name.lock().unwrap() = self.naming();
        *self.shared.screen.lock().unwrap() = self.settings.screen.clone();
        self.shared.mic_volume.store(self.settings.mic_volume, Ordering::Relaxed);
        self.guard = Default::default();
        let (cfg, shared) = (self.config(), self.shared.clone());
        self.thread = Some(std::thread::spawn(move || recorder::run(cfg, shared)));
    }

    fn stop_recorder(&mut self) {
        self.shared.quit.store(true, Ordering::Relaxed);
        crate::capture::leave(true);
        if let Some(t) = self.thread.take() {
            self.wait_for(t);
        }
        crate::capture::leave(false);
    }

    fn wait_for(&self, t: std::thread::JoinHandle<()>) {
        // A thread that hangs in the graphics driver never ends. A long save of a recording is no hang: it has a beat.
        let (mut beat, mut at) = (0, Instant::now());
        while !t.is_finished() {
            let now = self.shared.beat.load(Ordering::Relaxed);
            if now != beat {
                (beat, at) = (now, Instant::now());
            } else if crate::portal::asks() {
                // It waits for the user. It ends after the dialog.
                return;
            } else if at.elapsed().as_secs() >= 5 {
                return crate::log::fault(format!("The recorder does not end, last step \"{}\"", crate::log::last_step().trim()));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Which game is in front? Every two seconds, for the length of the buffer.
    fn look(&mut self) {
        unsafe { self.watch.look((self.settings.longest() / 2) as usize) };
        let game = self.watch.playing.as_ref().map(|g| g.name.clone());
        if game != self.noted {
            crate::log::note(game.as_ref().map_or("The game is closed".to_string(), |g| format!("Game: {g}")));
            self.noted = game;
        }
        *self.shared.film_game.lock().unwrap() = self.watch.game(1);
    }

    /// Tell Discord which game runs. Only while OpenClip records.
    fn tell_discord(&mut self) {
        if !self.settings.discord {
            (self.discord, self.playing) = (None, None);
            return;
        }
        let game = self.watch.playing.clone().filter(|_| !self.paused);
        let new = game.map(|g| {
            // The same game as before: its picture is known.
            let known = self.playing.as_ref().filter(|p| p.game == g.name && !p.cover.is_empty()).map(|p| p.cover.clone());
            let asked = self.no_cover.contains(&g.name);
            let cover = known.or_else(|| if asked { None } else { crate::discord::cover(&g.name) }).unwrap_or_default();
            if cover.is_empty() && !asked {
                self.no_cover.push(g.name.clone());
                crate::discord::ask_cover(&g.name, &g.exe);
            }
            crate::discord::Playing { game: g.name, since: g.since, cover }
        });
        if new != self.playing {
            self.playing = new;
            self.discord.get_or_insert_with(crate::discord::Status::new).show(self.playing.clone());
        }
    }

    /// Save the last `seconds`. Who asked gets the name of the file, or the reason why there is none.
    fn save(&mut self, seconds: u32, asker: Option<Asker>) {
        let no = |asker: Option<Asker>, why: &str| asker.into_iter().for_each(|a| a.answer(Err(why.into())));
        if self.paused {
            return no(asker, "the replay is paused");
        }
        match self.state() {
            STATE_STARTING if crate::capture::waits() => {
                self.popup(Kind::Nothing, None);
                return no(asker, "nothing on the screen changed since the start, so there is no picture yet");
            }
            STATE_STARTING => return no(asker, if crate::portal::asks() { "the dialog for the screen is open" } else { "the recorder starts just now" }),
            // While the recorder tries to start again there is no replay. The user must know that at once.
            STATE_ERROR => {
                crate::log::note("No clip: the recorder does not work at the moment");
                self.savers.push_back(asker.into_iter().collect());
                return recorder::saved(&self.shared, None);
            }
            _ => {}
        }
        self.look();
        *self.shared.game.lock().unwrap() = self.watch.game(seconds as usize / 2);
        // The recorder takes this number and puts zero there. Until then a second order belongs to the same clip.
        if self.shared.save.fetch_max(seconds, Ordering::Relaxed) == 0 || self.savers.is_empty() {
            self.savers.push_back(vec![]);
        }
        self.savers.back_mut().unwrap().extend(asker);
    }

    /// A clip is complete, or it is not possible.
    fn saved(&mut self) {
        // Two clips can be complete at the same moment. Each message has its own result.
        let Some(clip) = recorder::RESULTS.lock().unwrap().pop_front() else { return };
        for a in self.savers.pop_front().unwrap_or_default() {
            a.answer(clip.as_ref().map(|p| p.display().to_string()).ok_or("the clip is not saved. See openclip-log.txt in ~/.local/state/openclip".into()));
        }
        match clip {
            Some(p) => {
                let t = crate::os::local_time();
                self.last_saved = format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond);
                self.flash = Some(Instant::now() + Duration::from_millis(1500));
                self.tidy();
                self.popup(Kind::Saved, Some(name_of(&p)));
            }
            None => self.popup(if self.state() == STATE_ERROR { Kind::Stopped } else { Kind::Failed }, None),
        }
    }

    /// Too many clips? It looks at all files, so it does not happen in this thread.
    fn tidy(&self) {
        if self.settings.limit_gb > 0 {
            std::thread::spawn(crate::tidy::run);
        }
    }

    fn filming(&self) -> bool {
        self.shared.film.load(Ordering::Relaxed)
    }

    /// Start a recording, or stop it. The replay goes on in both cases.
    fn film(&mut self, want: Option<bool>, asker: Option<Asker>) {
        let on = want.unwrap_or(!self.filming());
        let answer = |a: Option<Asker>, t: &str| a.into_iter().for_each(|a| a.answer(Ok(t.into())));
        if on == self.filming() {
            return answer(asker, if on { "a recording goes on already" } else { "there is no recording" });
        }
        crate::log::note(if on { "The user starts a recording" } else { "The user stops the recording" });
        if on {
            if self.paused {
                self.pause();
            }
            self.look();
            self.film_asked = true;
            answer(asker, "recording");
        } else {
            self.filmers.extend(asker);
        }
        self.shared.film.store(on, Ordering::Relaxed);
    }

    /// A recording started or ended. `what` is one of the numbers in film.rs.
    fn film_event(&mut self, what: usize) {
        if what == film::STARTED {
            if std::mem::take(&mut self.film_asked) {
                self.popup(Kind::Filming, None);
            }
            return;
        }
        let path = film::done(what);
        let kind = match what {
            film::SAVED => Kind::Filmed,
            film::FULL => Kind::FilmFull,
            film::KEPT => Kind::FilmKept,
            _ => Kind::FilmFailed,
        };
        for a in self.filmers.drain(..) {
            a.answer(path.as_ref().map(|p| p.display().to_string()).ok_or("the recording is not saved. See openclip-log.txt in ~/.local/state/openclip".into()));
        }
        self.popup(kind, path.as_deref().filter(|_| kind == Kind::Filmed).map(name_of));
        if path.is_some() {
            self.tidy();
        }
        if self.later && !self.filming() && !self.paused {
            self.stop_recorder();
            self.start_recorder();
        }
    }

    /// Does the recorder still work? If not, tell the user and start it again.
    fn check(&mut self) {
        // While the user looks at the dialog of the portal, or while nothing on the screen changes after the start, the
        // recorder waits. That is no fault.
        if self.paused || crate::portal::asks() || crate::capture::waits() {
            return;
        }
        if crate::portal::refused() {
            crate::log::note("The user chose no screen, so the replay is paused");
            self.pause();
            return self.popup(Kind::NoScreen, None);
        }
        let s = &self.shared;
        if self.counted.0.elapsed().as_secs() >= 60 {
            let now = s.stats.lock().map_or((0, 0), |s| (s.frames, s.late));
            let (_, frames, late) = std::mem::replace(&mut self.counted, (Instant::now(), now.0, now.1));
            // A new recorder counts from zero. One late frame in a minute says nothing.
            if now.0 > frames && now.1 >= late && (now.1 - late) * 200 > now.0 - frames {
                crate::log::note(format!("The PC was too slow for {} of the last {} frames", now.1 - late, now.0 - frames));
            }
        }
        // A thread that is gone has no beat, so this finds it too.
        let (state, fails, beat) = (self.state(), s.fails.load(Ordering::Relaxed), s.beat.load(Ordering::Relaxed));
        match self.guard.look(state, fails, beat) {
            Some(recorder::Alarm::Stopped) => self.popup(Kind::Stopped, None),
            Some(recorder::Alarm::Again) => {
                crate::log::note("The recorder works again");
                self.popup(Kind::Again, None)
            }
            Some(recorder::Alarm::Hangs) => {
                crate::log::fault(format!("The recorder hangs and gets a new thread, last step \"{}\"", crate::log::last_step().trim()));
                self.popup(Kind::Stopped, None);
                // Do not wait for a thread that hangs. It ends by itself when its call comes back.
                self.shared.quit.store(true, Ordering::Relaxed);
                self.thread = None;
                if self.shared.save.swap(0, Ordering::Relaxed) > 0 {
                    recorder::saved(&self.shared, None);
                }
                let guard = std::mem::take(&mut self.guard);
                self.start_recorder();
                self.guard = guard;
            }
            None => {}
        }
    }

    /// Stop the recorder and free its buffer, or start it again.
    fn pause(&mut self) {
        self.paused = !self.paused;
        crate::log::note(if self.paused { "The user pauses the replay" } else { "The replay goes on" });
        if self.paused {
            self.shared.film.store(false, Ordering::Relaxed);
            self.stop_recorder();
        } else {
            crate::portal::again();
            self.start_recorder();
        }
    }

    /// Show the dialog of the portal again.
    fn pick(&mut self) {
        crate::log::note("The user wants another screen");
        self.paused = false;
        self.stop_recorder();
        crate::portal::forget();
        self.start_recorder();
    }

    /// The icon follows the recorder.
    fn face(&self) -> Face {
        let (on, filming) = (!self.paused && self.state() == STATE_RECORDING, self.filming());
        let mark = if self.flash.is_some() || filming {
            Mark::Saved
        } else if on {
            Mark::On
        } else if self.paused {
            Mark::Paused
        } else {
            Mark::Off
        };
        let length = crate::words::length_name(self.settings.clip_seconds);
        let mut tip = if filming { "Recording.".to_string() } else { if on { "Replay on." } else if self.paused { "Paused." } else { "Replay off." }.to_string() };
        if !self.last_saved.is_empty() {
            tip.push_str(&format!(" Last clip: {}", self.last_saved));
        }
        Face { mark, tip, paused: self.paused, filming, length, window: self.window }
    }

    fn update_tray(&mut self) {
        let f = self.face();
        if let Some(t) = &mut self.tray {
            t.show(f);
        }
    }

    /// The technical values, one in each line. The names are the same as on Windows.
    fn status(&self) -> String {
        let s = self.shared.stats.lock().unwrap().clone();
        let of = |v: &std::sync::atomic::AtomicU32| v.load(Ordering::Relaxed);
        let state = match self.state() {
            _ if self.paused => "paused",
            _ if crate::portal::asks() => "asks",
            _ if crate::capture::waits() => "waits",
            STATE_RECORDING => "on",
            STATE_ERROR => "error",
            _ => "starting",
        };
        // One more than the length, or 0. See `Shared::film_ms`.
        let film = of(&self.shared.film_ms).saturating_sub(1);
        format!(
            "state={state}\nrecording={}\nrecording_ms={film}\nreplay_ms={}\nreplay_kb={}\ngame={}\nlast_clip={}\nscreen={}\nsrc_w={}\nsrc_h={}\nhz={:.0}\nw={}\nh={}\nfps={}\nencoder={}\nconversion={}\nlimit={}\nms={}\nframes={}\nlate={}\nimages={}\nencoded={}\nbytes={}\nring={}\nram={}\ndisk={}\nlost={}\nsound={}\ntracks={}\nplaying={}\nsound_device={}\nmic_device={}\nopens={}\njumps={}\nsaved_ms={}\nsaved_bytes={}\nprivate={}\nworking={}\ncpu_ms={}\nfails={}\nversion={}",
            self.filming() as u32, of(&self.shared.filled), of(&self.shared.size), self.watch.playing.as_ref().map_or("", |g| &g.name), self.last_saved,
            s.screen, s.source.0, s.source.1, s.source.2, s.video.0, s.video.1, s.video.2, s.encoder, s.conversion, s.limit, s.ms, s.frames, s.late, s.images, s.encoded, s.bytes,
            s.ring, s.ram, s.disk as u32, s.lost, s.sound, s.tracks, s.playing, s.devices[0], s.devices[1], s.opens, s.jumps, s.saved.0, s.saved.1,
            memory("RssAnon"), memory("VmRSS"), cpu_ms(), of(&self.shared.fails), crate::update::VERSION
        )
    }

    fn folder(&self) {
        let _ = std::fs::create_dir_all(&self.settings.folder);
        open(&self.settings.folder);
    }

    /// An order of the tray menu.
    fn command(&mut self, cmd: usize) {
        match cmd {
            CMD_SAVE => self.save(self.settings.clip_seconds, None),
            CMD_FOLDER => self.folder(),
            CMD_WINDOW => open_window(),
            CMD_SETTINGS => open(&Settings::path()),
            CMD_PAUSE => self.pause(),
            CMD_RECORD => self.film(None, None),
            CMD_PICK => self.pick(),
            CMD_COVER => {
                self.no_cover.clear();
                self.tell_discord();
            }
            CMD_QUIT => self.quit = true,
            _ => {}
        }
    }

    /// A question of the command line. See ipc.rs.
    fn asked(&mut self) {
        let Some((q, asker)) = ASKED.lock().unwrap().pop_front() else { return };
        let (what, value) = q.split_once(' ').unwrap_or((&q, ""));
        let on = match value {
            "on" | "start" => Some(true),
            "off" | "stop" => Some(false),
            _ => None,
        };
        match what {
            "save" => return self.save(value.parse().unwrap_or(self.settings.clip_seconds), Some(asker)),
            "record" => return self.film(on, Some(asker)),
            "status" => return asker.answer(Ok(self.status())),
            "pause" => {
                if on != Some(self.paused) {
                    self.pause();
                }
                return asker.answer(Ok(if self.paused { "paused" } else { "on" }.into()));
            }
            "pick" => self.pick(),
            "folder" => self.folder(),
            "reload" => {
                if let Err(e) = self.reload() {
                    return asker.answer(Err(e));
                }
            }
            "quit" => self.quit = true,
            _ => return asker.answer(Err(format!("the recorder does not know \"{what}\". Is it another version?"))),
        }
        asker.answer(Ok(String::new()));
    }

    /// Read `openclip.ini` again. Start the recorder again only when a recorder setting changed.
    fn reload(&mut self) -> Result<(), String> {
        let new = Settings::load();
        if new.unread {
            return Err(format!("{} cannot be read", Settings::path().display()));
        }
        if new == self.settings {
            return Ok(());
        }
        let old = std::mem::replace(&mut self.settings, new);
        if old.log && !self.settings.log {
            crate::log::note("The user turned the log off");
        }
        crate::log::set(self.settings.log);
        if self.settings.log && !old.log {
            crate::log::begin("The user turned the log on", &self.settings);
        } else {
            crate::log::changes(&old, &self.settings);
        }
        self.shared.mic_volume.store(self.settings.mic_volume, Ordering::Relaxed);
        self.watch.set_own(&self.settings.games);
        *self.shared.name.lock().unwrap() = self.naming();
        // On Windows a change of the screen needs no new start.
        if (old.restarts(&self.settings) || old.screen != self.settings.screen) && !self.paused {
            if self.filming() {
                // The recording must not end now. The new settings start after it.
                self.later = true;
            } else {
                self.stop_recorder();
                self.start_recorder();
            }
        }
        Ok(())
    }

    fn message(&mut self, what: u32, value: usize) {
        match what {
            WM_APP_SAVED => self.saved(),
            film::WM_APP_FILM => self.film_event(value),
            WM_APP_COMMAND => self.command(value),
            WM_APP_ASKED => self.asked(),
            _ => {}
        }
    }

    /// Every two seconds.
    fn tick(&mut self) {
        self.look();
        self.tell_discord();
        self.check();
        if self.greet && self.state() == STATE_RECORDING {
            self.greet = false;
            self.popup(Kind::Ready, Some(format!("openclip --save keeps the last {}", crate::words::length_name(self.settings.clip_seconds))));
        }
        // The recorder answers each order. If not, nobody may wait for ever.
        let old = |a: &Asker| a.waits() > LAST_SAVE;
        if self.savers.front().is_some_and(|v| v.iter().any(old)) || self.filmers.iter().any(old) {
            self.savers.clear();
            self.filmers.clear();
        }
    }
}

/// After a crash the recorder starts again as a new process. Not in the first minute: a program that crashes at each start
/// must not start for ever. When systemd started this program, that is the work of systemd (`Restart=on-failure`).
fn start_again() {
    let service = std::env::var("SYSTEMD_EXEC_PID").is_ok_and(|p| p == std::process::id().to_string());
    if !service && crate::START.get().is_some_and(|t| t.elapsed().as_secs() > 60) {
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).arg("--again").spawn();
        }
    }
}

/// The signals for the end: from `systemctl stop`, from the end of the session, and Ctrl+C.
fn end_signals() -> libc::sigset_t {
    // Safe: these functions only write to `set`.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        set
    }
}

/// These signals must not end the program in the middle of a recording. Call this before the first thread starts: each new
/// thread takes the rule over, and one thread without it is enough for the end.
pub fn hold_signals() {
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &end_signals(), std::ptr::null_mut()) };
}

/// They end the program in the normal way, so a recording gets its index.
fn end_on_signals() {
    std::thread::spawn(|| loop {
        let mut s = 0;
        if unsafe { libc::sigwait(&end_signals(), &mut s) } == 0 {
            crate::log::note(format!("The system wants the end (signal {s})"));
            crate::os::post(1, WM_APP_COMMAND, CMD_QUIT);
        }
    });
}

/// `again` = the program before this one crashed. `paused` = the user does not want to record yet.
pub fn run(again: bool, paused: bool) {
    std::panic::set_hook(Box::new(|e| {
        eprintln!("{e}");
        // Only one recorder runs at a time, and the new one waits for the end of this one.
        let _ = std::fs::remove_file(crate::os::runtime_file("openclip.sock"));
        start_again();
        crate::log::crash(&e.to_string());
        std::process::exit(1);
    }));
    let mail = mailbox();
    end_on_signals();
    let only = match crate::ipc::serve(LAST_SAVE + Duration::from_secs(8)) {
        Ok(Some(o)) => o,
        Ok(None) => return eprintln!("openclip: it runs already. See `openclip --status`"),
        Err(e) => return eprintln!("openclip: no socket for the command line: {e}"),
    };
    let settings = Settings::load();
    if !Settings::path().exists() {
        let _ = settings.save();
    }
    let mut app = App {
        shared: Shared::new(),
        thread: None,
        tray: None,
        flash: None,
        paused,
        greet: settings.popup && !again && !paused,
        film_asked: false,
        later: false,
        guard: Default::default(),
        last_saved: String::new(),
        watch: Default::default(),
        savers: Default::default(),
        filmers: vec![],
        noted: None,
        counted: (Instant::now(), 0, 0),
        quit: false,
        window: window().is_some(),
        discord: None,
        playing: None,
        no_cover: vec![],
        settings,
    };
    crate::log::begin(if again { "OpenClip starts again after a crash" } else if paused { "OpenClip starts and stays paused" } else { "OpenClip starts" }, &app.settings);
    app.watch.set_own(&app.settings.games);
    if !paused {
        app.start_recorder();
    }
    // Also when the recorder does not start now.
    app.shared.notify.store(1, Ordering::Relaxed);
    film::rescue_later(app.settings.folder.clone(), app.naming(), app.shared.clone());
    app.tray = Some(Tray::new(app.face()));
    if again {
        app.popup(Kind::Again, None);
    }
    let mut next = Instant::now() + LOOK;
    while !app.quit {
        let until = app.flash.map_or(next, |f| f.min(next));
        match mail.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok((what, value)) => app.message(what, value),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if app.flash.is_some_and(|f| f <= Instant::now()) {
            app.flash = None;
        }
        if Instant::now() >= next {
            next = Instant::now() + LOOK;
            app.tick();
        }
        app.update_tray();
    }
    // The icon goes at once: the recorder may need a moment to finish a clip.
    app.tray.iter_mut().for_each(|t| t.close());
    app.stop_recorder();
    recorder::wait_for_saves(LAST_SAVE);
    // The last results: somebody can still wait for them.
    while let Ok((what, value)) = mail.try_recv() {
        if what != WM_APP_COMMAND && what != WM_APP_ASKED {
            app.message(what, value);
        }
    }
    crate::portal::close();
    crate::log::note("OpenClip ends");
    drop(only);
}
