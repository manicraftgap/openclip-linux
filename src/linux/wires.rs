//! Which program plays what, for the tracks of their own.
//!
//! The mix of a clip is the sound of the output, as before. Only the separate parts need more: "Voice" is what the programs for
//! voice chat play, and each other stream has a part of its own. A stream is what a mixer such as wiremix shows as one line of
//! its playback list: a game, a tab of a browser, a music player. Nobody has to guess which one is the game. PipeWire shows each
//! stream and its wires to the output. Here the same wires go one more time to streams of ours. So each part has the channels
//! and the loudness that the user hears.

use crate::pw::{self, Link};
use pipewire::keys::*;
use pipewire::node::{Node, NodeChangeMask, NodeListener};
use pipewire::properties::{properties, PropertiesBox};
use pipewire::registry::{GlobalObject, Listener, RegistryRc};
use pipewire::types::ObjectType;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Result;
use std::rc::Rc;

/// Programs for voice chat, as a part of their name in small letters. The first ones are Discord and other programs for it.
const VOICE: [&str; 16] = [
    "discord", "vesktop", "legcord", "armcord", "webcord", "equibop", "goofcord", "dorion", "abaddon", "vencord", "teamspeak", "ts3client", "mumble", "guilded", "skype",
    "webrtc voiceengine",
];

/// Is this a program for voice chat? `get` gives what PipeWire knows about it.
fn is_voice<'a>(get: impl Fn(&str) -> Option<&'a str>, command: impl Fn(&str) -> Option<String>) -> bool {
    let known = |s: &str| VOICE.iter().any(|v| s.to_lowercase().contains(v));
    let binary = get(*APP_PROCESS_BINARY).unwrap_or("");
    [*APP_PROCESS_BINARY, *APP_NAME, *NODE_NAME, *APP_ID, "pipewire.access.portal.app_id"].iter().filter_map(|k| get(k)).any(known)
        // Some packages start the usual Electron with the folder of the program.
        || binary.contains("electron") && get(*APP_PROCESS_ID).and_then(command).is_some_and(|c| known(&c))
}

/// The program behind a stream, and what it plays, for people. The second one can be empty.
fn names<'a>(get: impl Fn(&str) -> Option<&'a str>) -> (String, String) {
    let role = get(*MEDIA_ROLE).unwrap_or("").to_lowercase();
    if role == "notification" || role == "event" {
        // Each sound of the desktop can come from another small program.
        return ("Notifications".into(), String::new());
    }
    // NixOS starts many programs with a script, and the real one has a name such as ".mpv-wrapped".
    let file = |n: &str| n.rsplit('/').next().unwrap_or(n).trim_start_matches('.').trim_end_matches("-wrapped").trim_end_matches(".bin").to_string();
    let binary = file(get(*APP_PROCESS_BINARY).unwrap_or(""));
    let node = get(*NODE_NAME).unwrap_or("");
    let mut n = get(*APP_NAME).unwrap_or("").trim().to_string();
    if let Some(p) = n.strip_prefix("ALSA plug-in [").and_then(|p| p.strip_suffix(']')).or(node.strip_prefix("alsa_playback.")) {
        n = file(p);
    }
    if n.ends_with("-wrapped") {
        n = file(&n);
    }
    // These names say only how a program was made.
    let empty = ["", "sdl application", "audiostream", "playback", "pipewire", "pw-cat", "python", "java", "electron", "openal soft"];
    if empty.contains(&n.to_lowercase().as_str()) || n == "Chromium" && !binary.is_empty() && !binary.contains("chrom") {
        n = [binary, file(node)].into_iter().find(|b| !b.is_empty()).unwrap_or(n);
    }
    let clean = |t: &str, most: usize| t.chars().filter(|c| !c.is_control()).take(most).collect::<String>().trim().to_string();
    let n = clean(&n, 40);
    let mut c = n.chars();
    let n: String = c.next().map_or("Program".into(), |a| a.to_uppercase().chain(c).collect());

    // The title: of a tab, a song. Most programs that have none give one of these words.
    let title = get(*MEDIA_NAME).unwrap_or("").trim();
    let title = if title.starts_with('/') { title.rsplit('/').next().unwrap_or(title) } else { title };
    let low = title.to_lowercase();
    let same = n.to_lowercase();
    let title = ["-", "\u{2013}", "\u{2014}"].iter().find_map(|d| low.strip_suffix(&format!(" {d} {same}")).and_then(|t| title.get(..t.len()))).unwrap_or(title);
    let words = ["audiostream", "audio stream", "audio-stream", "playback", "playstream", "playback stream", "alsa playback", "pulseaudio", "pulse stream", "simple directmedia layer", "audio-src", "audio", "output", "stream", "null"];
    let none = words.contains(&low.as_str()) || low == same || low.starts_with("audio stream #");
    (n, if none { String::new() } else { clean(title, 60) })
}

fn command(pid: &str) -> Option<String> {
    pid.parse::<u32>().ok()?;
    Some(String::from_utf8_lossy(&std::fs::read(format!("/proc/{pid}/cmdline")).ok()?).into_owned())
}

#[derive(Default, Debug)]
struct Point {
    /// A program that plays, and not an output.
    plays: bool,
    output: bool,
    /// A real device. An output without one is a program, for example an equalizer.
    device: bool,
    /// What it is. PipeWire says this a moment later than the rest.
    kind: Kind,
    name: String,
    title: String,
    /// Who made it.
    client: u32,
    /// It only passes on the sound of others.
    filter: bool,
}

#[derive(Default, Debug, PartialEq, Clone, Copy)]
enum Kind {
    #[default]
    Unknown,
    Voice,
    Program,
}

#[derive(Debug)]
struct Port {
    point: u32,
    input: bool,
    channel: String,
}

/// From one port to another one. Each port with its program or device.
#[derive(Clone, Copy, Debug)]
struct Wire {
    from: (u32, u32),
    to: (u32, u32),
}

/// What PipeWire has now, by the numbers there.
#[derive(Default)]
struct Net {
    points: HashMap<u32, Point>,
    ports: HashMap<u32, Port>,
    wires: HashMap<u32, Wire>,
    /// The process of each connection to PipeWire.
    clients: HashMap<u32, u32>,
    /// Programs that play and that are new here, and the ones that went away.
    fresh: Vec<GlobalObject<PropertiesBox>>,
    gone: Vec<u32>,
    changed: bool,
}

/// Our own streams.
#[derive(Clone, Default)]
pub struct Ends {
    pub desktop: u32,
    pub voice: Option<u32>,
    /// All that has no other place.
    pub rest: Option<u32>,
    /// Which stream of a program goes to which one of ours.
    pub programs: Vec<(u32, u32)>,
    /// These streams found no place of their own.
    pub full: Vec<u32>,
}

/// One line in the playback list: its number, the program, and what it plays.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Playback {
    pub id: u32,
    pub program: String,
    pub title: String,
}

/// How the parts are made now.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Plan {
    /// The programs for voice chat that play now. Empty: there is none.
    pub voice: String,
    /// All other streams on the output of the clip, the oldest one first.
    pub programs: Vec<Playback>,
    /// The voice chat goes to another device, for example a headset. So the output does not have it, and the mix needs it.
    pub elsewhere: bool,
    /// The output of the clip.
    pub output: u32,
    /// The ports for our wires.
    wires: Vec<(u32, u32)>,
}

impl Net {
    fn into(&self, point: u32) -> impl Iterator<Item = &Wire> {
        self.wires.values().filter(move |w| w.to.0 == point)
    }

    fn channel(&self, port: u32) -> &str {
        self.ports.get(&port).map_or("", |p| &p.channel)
    }

    fn is(&self, id: u32, f: impl Fn(&Point) -> bool) -> bool {
        self.points.get(&id).is_some_and(f)
    }

    fn kind(&self, id: u32) -> Kind {
        self.points.get(&id).map_or(Kind::Unknown, |p| p.kind)
    }

    /// The outputs where the programs of the clip play. An equalizer has an output of its own: it takes the sound of the
    /// programs there and gives one sound to the device.
    fn places(&self, output: u32, voice: &[&Wire], ours: &[u32]) -> Vec<u32> {
        let mut before: Vec<u32> = self.wires.values().filter(|w| w.to.0 != output && !ours.contains(&w.from.0)).filter(|w| self.is(w.from.0, |p| p.plays) && self.is(w.to.0, |p| p.output && !p.device)).map(|w| w.to.0).collect();
        before.sort();
        before.dedup();
        if self.into(output).any(|w| self.passes(w.from.0, &before)) {
            before.push(output);
            return before;
        }
        // Nothing says that the sound of the other output comes back here. The voice chat is a sure sign.
        let at = voice.iter().map(|w| w.to.0).collect::<Vec<_>>();
        if at.contains(&output) { vec![output] } else { vec![before.into_iter().find(|b| at.contains(b)).unwrap_or(output)] }
    }

    /// This gives the sound of one of these outputs to the device.
    fn passes(&self, id: u32, before: &[u32]) -> bool {
        !before.is_empty() && self.is(id, |p| p.filter || !p.plays || before.iter().any(|b| p.client != 0 && self.is(*b, |b| b.client == p.client)))
    }

    /// `every`: the user did not choose a device, so the voice chat belongs to the clip on each device. `last`: the plan before.
    fn plan(&self, ends: &Ends, every: bool, last: &Plan) -> Plan {
        let ours: Vec<u32> = [Some(ends.desktop), ends.rest, ends.voice].into_iter().flatten().chain(ends.programs.iter().map(|p| p.1)).collect();
        let Some(output) = self.into(ends.desktop).map(|w| w.from.0).next() else { return Plan::default() };
        // The wires of the voice chat to an output.
        let mut voice: Vec<&Wire> = self.wires.values().filter(|w| self.kind(w.from.0) == Kind::Voice && self.is(w.to.0, |p| p.output)).collect();
        let places = self.places(output, &voice, &ours);
        let mut elsewhere = !voice.is_empty() && voice.iter().all(|w| !places.contains(&w.to.0) && self.is(w.to.0, |p| p.device));
        if elsewhere && !every {
            voice.clear();
            elsewhere = false;
        }
        if voice.is_empty() && ends.voice.is_some() {
            // Nobody talks now. Discord plays each short sound with a new stream, and the mix must not change each time.
            elsewhere = last.elsewhere;
        }
        let mut talk: Vec<&str> = voice.iter().map(|w| &self.points[&w.from.0].name[..]).collect();
        talk.sort();
        talk.dedup();
        let rest: Vec<&Wire> = places.iter().flat_map(|p| self.into(*p)).filter(|w| self.kind(w.from.0) != Kind::Voice && !ours.contains(&w.from.0) && !(w.to.0 == output && self.passes(w.from.0, &places[..places.len() - 1]))).collect();
        let mut programs: Vec<Playback> = vec![];
        for w in rest.iter().filter(|w| self.kind(w.from.0) == Kind::Program) {
            if !programs.iter().any(|p| p.id == w.from.0) {
                let p = &self.points[&w.from.0];
                programs.push(Playback { id: w.from.0, program: p.name.clone(), title: p.title.clone() });
            }
        }
        programs.sort_by_key(|p| p.id);

        // The channels of the output as they come to us. This is also right for devices with names of their own.
        let own: Vec<(&str, &str)> = self.into(ends.desktop).map(|w| (self.channel(w.from.1), self.channel(w.to.1))).collect();
        let usual = [("FL", "FL"), ("FR", "FR"), ("MONO", "FL"), ("MONO", "FR"), ("AUX0", "FL"), ("AUX1", "FR")];
        let mut wires = vec![];
        let mut add = |w: &Wire, end: Option<u32>| {
            let to = if w.to.0 == output && !own.is_empty() { &own[..] } else { &usual };
            for (_, name) in to.iter().filter(|t| t.0 == self.channel(w.to.1)) {
                let port = self.ports.iter().find(|p| Some(p.1.point) == end && p.1.input && p.1.channel == *name);
                wires.extend(port.map(|p| (w.from.1, *p.0)));
            }
        };
        let ready = |end: Option<u32>| end.is_some_and(|e| self.ports.values().any(|p| p.point == e));
        voice.iter().for_each(|w| add(w, ends.voice));
        for w in rest {
            let own = ends.programs.iter().find(|p| p.0 == w.from.0).map(|p| p.1);
            // A new stream gets its place in a moment. Until then it is only in the mix, and does not begin in a wrong part.
            let waits = own.is_none() && self.is(w.from.0, |p| p.plays) && !ends.full.contains(&w.from.0);
            if !waits {
                add(w, own.or(ends.rest));
            }
        }
        wires.sort();
        wires.dedup();
        Plan { voice: talk.join(", "), programs, elsewhere: elsewhere && ready(ends.voice), output, wires }
    }
}

pub struct Wires {
    // They end in this order.
    ours: HashMap<(u32, u32), pipewire::link::Link>,
    bound: HashMap<u32, (NodeListener, Node)>,
    _news: Listener,
    registry: RegistryRc,
    core: pipewire::core::CoreRc,
    net: Rc<RefCell<Net>>,
    last: Plan,
}

impl Wires {
    pub fn new(link: &Link) -> Result<Wires> {
        let registry = link.core.get_registry_rc().map_err(pw::err("the programs that play"))?;
        let net = Rc::new(RefCell::new(Net::default()));
        let (n1, n2) = (net.clone(), net.clone());
        let news = registry
            .add_listener_local()
            .global(move |g| {
                let Some(p) = g.props else { return };
                let mut n = n1.borrow_mut();
                let nr = |k: &str| p.get(k).and_then(|v| v.parse::<u32>().ok());
                match g.type_ {
                    ObjectType::Node => {
                        let kind = p.get(*MEDIA_CLASS).unwrap_or("");
                        let name = p.get(*APP_NAME).or(p.get(*NODE_NAME)).unwrap_or("").to_string();
                        let x = Point { plays: kind == "Stream/Output/Audio", output: kind.starts_with("Audio/Sink") || kind == "Audio/Duplex", device: p.get(*DEVICE_ID).is_some(), name, client: nr(*CLIENT_ID).unwrap_or(0), ..Point::default() };
                        if x.plays {
                            n.fresh.push(g.to_owned());
                        }
                        n.points.insert(g.id, x);
                    }
                    ObjectType::Client => {
                        n.clients.extend(nr("pipewire.sec.pid").map(|pid| (g.id, pid)));
                        return;
                    }
                    ObjectType::Port => {
                        let Some(point) = nr(*NODE_ID) else { return };
                        n.ports.insert(g.id, Port { point, input: p.get(*PORT_DIRECTION) == Some("in"), channel: p.get(*AUDIO_CHANNEL).unwrap_or("").into() });
                    }
                    ObjectType::Link => {
                        let [Some(a), Some(b), Some(c), Some(d)] = [*LINK_OUTPUT_NODE, *LINK_OUTPUT_PORT, *LINK_INPUT_NODE, *LINK_INPUT_PORT].map(nr) else { return };
                        n.wires.insert(g.id, Wire { from: (a, b), to: (c, d) });
                    }
                    _ => return,
                }
                n.changed = true;
            })
            .global_remove(move |id| {
                let mut n = n2.borrow_mut();
                n.clients.remove(&id);
                let known = [n.points.remove(&id).is_some(), n.ports.remove(&id).is_some(), n.wires.remove(&id).is_some()].contains(&true);
                n.changed |= known;
                n.gone.push(id);
            })
            .register();
        Ok(Wires { ours: HashMap::new(), bound: HashMap::new(), _news: news, registry, core: link.core.clone(), net, last: Plan::default() })
    }

    /// Something changed, maybe: look at it, and lay our wires. None: all is as before.
    pub fn update(&mut self, ends: &Ends, every: bool) -> Option<Plan> {
        let (fresh, gone) = {
            let mut n = self.net.borrow_mut();
            if !std::mem::take(&mut n.changed) {
                return None;
            }
            (std::mem::take(&mut n.fresh), std::mem::take(&mut n.gone))
        };
        gone.iter().for_each(|id| drop(self.bound.remove(id)));
        for g in fresh.iter().filter(|g| !gone.contains(&g.id)) {
            // The list says only the name. The rest is in an answer that comes soon.
            let Ok(node) = self.registry.bind::<Node, _>(g) else {
                self.net.borrow_mut().points.entry(g.id).and_modify(|p| p.kind = Kind::Program);
                continue;
            };
            let (net, id) = (self.net.clone(), g.id);
            let news = node
                .add_listener_local()
                .info(move |i| {
                    // Most news are only about its state, and then the rest is missing.
                    let Some(p) = i.props().filter(|_| i.change_mask().contains(NodeChangeMask::PROPS)) else { return };
                    let mut n = net.borrow_mut();
                    // A program that speaks to PipeWire itself does not give its process, but PipeWire knows it.
                    let pid = p.get(*CLIENT_ID).and_then(|c| n.clients.get(&c.parse().ok()?)).map(|p| p.to_string());
                    let pid = p.get(*APP_PROCESS_ID).map(String::from).or(pid);
                    let exe = pid.as_ref().filter(|_| p.get(*APP_PROCESS_BINARY).is_none()).and_then(|p| std::fs::read_link(format!("/proc/{p}/exe")).ok()).map(|e| e.to_string_lossy().into_owned());
                    let get = |k: &str| p.get(k).or(if k == *APP_PROCESS_ID { pid.as_deref() } else if k == *APP_PROCESS_BINARY { exe.as_deref() } else { None });
                    let kind = if is_voice(get, command) { Kind::Voice } else { Kind::Program };
                    let new = if kind == Kind::Voice { (p.get(*APP_NAME).or(p.get(*NODE_NAME)).unwrap_or("").to_string(), String::new()) } else { names(get) };
                    let Some(x) = n.points.get_mut(&id) else { return };
                    let changed = x.kind != kind || x.name != new.0 || x.title != new.1;
                    (x.kind, (x.name, x.title), x.filter) = (kind, new, p.get(*NODE_LINK_GROUP).is_some());
                    n.changed |= changed;
                })
                .register();
            self.bound.insert(id, (news, node));
        }
        let plan = self.net.borrow().plan(ends, every, &self.last);
        self.last = plan.clone();
        self.ours.retain(|w, _| plan.wires.contains(w));
        for w in &plan.wires {
            if self.ours.contains_key(w) {
                continue;
            }
            let p = properties! {
                *LINK_OUTPUT_PORT => w.0.to_string(),
                *LINK_INPUT_PORT => w.1.to_string(),
                // The output can sleep, as if we were not there.
                *LINK_PASSIVE => "true",
                *OBJECT_LINGER => "false",
            };
            if let Ok(l) = self.core.create_object::<pipewire::link::Link>("link-factory", &p) {
                self.ours.insert(*w, l);
            }
        }
        Some(plan)
    }

    /// Our own streams are new, so look again.
    pub fn again(&self) {
        self.net.borrow_mut().changed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_for_voice_chat() {
        let of = |v: &'static [(&'static str, &'static str)], c: &'static str| is_voice(move |k| v.iter().find(|x| x.0 == k).map(|x| x.1), |_| Some(c.into()));
        assert!(of(&[("application.process.binary", ".Discord-wrapped"), ("application.name", "WEBRTC VoiceEngine")], ""));
        assert!(of(&[("node.name", "WEBRTC VoiceEngine")], "") && of(&[("application.name", "vesktop")], "") && of(&[("application.process.binary", "ts3client_linux_amd64")], ""));
        assert!(of(&[("pipewire.access.portal.app_id", "com.discordapp.Discord")], ""));
        let electron = &[("application.process.binary", "electron"), ("application.process.id", "7"), ("application.name", "Chromium")];
        assert!(of(electron, "/nix/store/x-electron/electron\0/nix/store/y-vesktop-1.6/opt/Vesktop/app.asar") && !of(electron, "electron\0/opt/player/app.asar"));
        assert!(!of(&[("application.process.binary", "game.x86_64"), ("application.process.id", "7"), ("application.name", "Some Game")], "discord") && !of(&[], ""));
    }

    #[test]
    fn names_for_people() {
        let of = |v: &'static [(&'static str, &'static str)]| {
            let (a, b) = names(move |k| v.iter().find(|x| x.0 == k).map(|x| x.1));
            if b.is_empty() { a } else { format!("{a}|{b}") }
        };
        assert_eq!(of(&[("application.name", "Firefox"), ("application.process.binary", ".firefox-wrapped"), ("media.name", "AudioStream")]), "Firefox");
        assert_eq!(of(&[("application.name", "Firefox"), ("media.name", "Lo-fi \u{2014} live - YouTube")]), "Firefox|Lo-fi \u{2014} live - YouTube");
        assert_eq!(of(&[("application.name", "Chromium"), ("application.process.binary", "chromium"), ("media.name", "Playback")]), "Chromium");
        assert_eq!(of(&[("application.name", "Google Chrome"), ("media.name", "playStream")]), "Google Chrome");
        assert_eq!(of(&[("application.name", ".mpv-wrapped"), ("node.name", ".mpv-wrapped"), ("media.name", "/home/x/song.mp3 - mpv")]), "Mpv|song.mp3");
        assert_eq!(of(&[("application.name", "spotify"), ("application.process.binary", "spotify"), ("media.name", "Spotify")]), "Spotify");
        assert_eq!(of(&[("application.name", "ALSA plug-in [.vlc-wrapped]"), ("node.name", "alsa_playback..vlc-wrapped"), ("media.name", "ALSA Playback")]), "Vlc");
        assert_eq!(of(&[("application.name", "SDL Application"), ("application.process.binary", "/opt/x/hollow_knight.bin")]), "Hollow_knight");
        assert_eq!(of(&[("application.name", "eldenring.exe"), ("application.process.binary", "wine64-preloader"), ("media.name", "audio stream #1")]), "Eldenring.exe");
        assert_eq!(of(&[("application.name", "Chromium"), ("application.process.binary", "tidal-hifi")]), "Tidal-hifi");
        assert_eq!(of(&[("application.name", "libcanberra"), ("media.role", "event"), ("media.name", "bell")]), "Notifications");
        assert_eq!(of(&[]), "Program");
        assert_eq!(of(&[("application.name", "0123456789012345678901234567890123456789 and more")]).len(), 40);
    }

    /// Output 10 with our stream 1 on it. A game is 20, the voice chat 30 and a browser 50, all with two channels. 12 is
    /// another device, and 11 is the output of an equalizer. Our streams: 2 = the rest, 3 = the voice chat, 4 = the browser,
    /// 5 = the game.
    fn net(voice_to: u32) -> Net {
        let mut n = Net::default();
        let port = |n: &mut Net, id: u32, point: u32, input: bool, c: &str| n.ports.insert(id, Port { point, input, channel: c.into() });
        for (id, output, device, kind) in [(10, true, true, Kind::Unknown), (11, true, false, Kind::Unknown), (12, true, true, Kind::Unknown), (20, false, false, Kind::Program), (30, false, false, Kind::Voice), (50, false, false, Kind::Program), (1, false, false, Kind::Unknown)] {
            n.points.insert(id, Point { plays: id >= 20, output, device, kind, name: format!("p{id}"), ..Point::default() });
            for (k, c) in ["FL", "FR"].iter().enumerate() {
                port(&mut n, id * 10 + k as u32, id, id < 20, c);
                port(&mut n, id * 10 + 5 + k as u32, id, false, c);
            }
        }
        for (id, c) in [(2, "FL"), (2, "FR"), (3, "FL"), (3, "FR"), (4, "FL"), (4, "FR"), (5, "FL"), (5, "FR")] {
            port(&mut n, id * 10 + (c == "FR") as u32, id, true, c);
        }
        lay(&mut n, 10, 1);
        n.wires.retain(|_, w| w.from.0 != 10);
        for (a, b) in [(105, 10), (106, 11)] {
            n.wires.insert(a, Wire { from: (10, a), to: (1, b) });
        }
        lay(&mut n, 20, 10);
        lay(&mut n, 30, voice_to);
        n
    }

    /// From one program to an output.
    fn lay(n: &mut Net, from: u32, to: u32) {
        for k in 0..2 {
            n.wires.insert(from * 10 + k, Wire { from: (from, from * 10 + k), to: (to, to * 10 + k) });
        }
    }

    fn ends() -> Ends {
        Ends { desktop: 1, rest: Some(2), voice: Some(3), programs: vec![(50, 4), (20, 5)], full: vec![] }
    }

    fn numbers(p: &Plan) -> Vec<u32> {
        p.programs.iter().map(|p| p.id).collect()
    }

    #[test]
    fn where_the_wires_go() {
        let none = Plan::default();
        let game = [(200, 50), (201, 51)];
        let voice = [(300, 30), (301, 31)];
        // The usual case: both on the same output.
        let p = net(10).plan(&ends(), true, &none);
        assert_eq!((numbers(&p), p.elsewhere, &p.voice[..], &p.wires[..]), (vec![20], false, "p30", &[game, voice].concat()[..]));
        // Our streams are not there yet.
        let p = net(10).plan(&Ends { desktop: 1, ..Ends::default() }, true, &none);
        assert_eq!((numbers(&p), &p.voice[..], p.wires.len()), (vec![20], "p30", 0));
        // The voice chat plays on a headset, and the game on the speakers.
        let p = net(12).plan(&ends(), true, &none);
        assert_eq!((p.elsewhere, &p.wires[..]), (true, &[game, voice].concat()[..]));
        // The same, but the user wants only the speakers.
        let p = net(12).plan(&Ends { voice: None, ..ends() }, false, &none);
        assert_eq!((p.elsewhere, &p.voice[..], &p.wires[..]), (false, "", &game[..]));
        // Nobody talks now, and the mix does not change.
        let mut n = net(12);
        n.wires.retain(|_, w| w.from.0 != 30);
        let p = n.plan(&ends(), true, &net(12).plan(&ends(), true, &none));
        assert_eq!((p.elsewhere, &p.voice[..], &p.wires[..]), (true, "", &game[..]));
        // A voice with one channel goes to both sides.
        let mut n = net(12);
        n.ports.get_mut(&120).unwrap().channel = "MONO".into();
        n.wires.retain(|_, w| w.from.1 != 301 && w.from.0 != 20);
        assert_eq!(n.plan(&ends(), true, &none).wires, [(300, 30), (300, 31)]);
    }

    #[test]
    fn streams_get_their_own_wires() {
        let none = Plan::default();
        let mut n = net(10);
        lay(&mut n, 50, 10);
        let p = n.plan(&ends(), true, &none);
        assert_eq!((numbers(&p), &p.wires[..]), (vec![20, 50], &[(200, 50), (201, 51), (300, 30), (301, 31), (500, 40), (501, 41)][..]));
        // A new stream waits for its place.
        let p = n.plan(&Ends { programs: vec![(20, 5)], ..ends() }, true, &none);
        assert_eq!((numbers(&p), p.wires.len()), (vec![20, 50], 4));
        // There is none: it is in the rest.
        let p = n.plan(&Ends { programs: vec![(20, 5)], full: vec![50], ..ends() }, true, &none);
        assert_eq!(p.wires[4..], [(500, 20), (501, 21)]);
        // Two streams share a place.
        let p = n.plan(&Ends { programs: vec![(20, 5), (50, 5)], ..ends() }, true, &none);
        assert_eq!(p.wires[4..], [(500, 50), (501, 51)]);
        // PipeWire did not say yet what it is.
        n.points.get_mut(&50).unwrap().kind = Kind::Unknown;
        let p = n.plan(&Ends { programs: vec![(20, 5)], ..ends() }, true, &none);
        assert_eq!((numbers(&p), p.wires.len()), (vec![20], 4));
        // Something else that plays, without the class of a stream, as programs for JACK do.
        n.points.get_mut(&50).unwrap().plays = false;
        let p = n.plan(&Ends { programs: vec![(20, 5)], ..ends() }, true, &none);
        assert_eq!((numbers(&p), &p.wires[4..]), (vec![20], &[(500, 20), (501, 21)][..]));
        // It plays on another device: it is not in the clip.
        let mut n = net(10);
        lay(&mut n, 50, 12);
        assert_eq!(numbers(&n.plan(&ends(), true, &none)), [20]);
    }

    #[test]
    fn behind_an_equalizer() {
        let none = Plan::default();
        // All play into 11, and the program 60 gives the sound to the device.
        let mut n = net(11);
        (0..2).for_each(|k| drop(n.ports.insert(600 + k, Port { point: 60, input: false, channel: ["FL", "FR"][k as usize].into() })));
        n.points.insert(60, Point { plays: true, kind: Kind::Program, name: "eq".into(), ..Point::default() });
        [(20, 11), (50, 11), (60, 10)].iter().for_each(|(a, b)| lay(&mut n, *a, *b));
        let all = [(200, 50), (201, 51), (300, 30), (301, 31), (500, 40), (501, 41)];
        // Nothing tells what 60 is, but the voice chat goes to 11.
        let p = n.plan(&ends(), true, &none);
        assert_eq!((numbers(&p), p.elsewhere, &p.wires[..]), (vec![20, 50], false, &all[..]));
        // Now it is known: as a filter, as no program, or by its owner. One game plays past the equalizer.
        lay(&mut n, 20, 10);
        for i in 0..3 {
            let x = n.points.get_mut(&60).unwrap();
            (x.filter, x.plays, x.client) = (i == 0, i != 1, 7 * (i == 2) as u32);
            n.points.get_mut(&11).unwrap().client = 7;
            let p = n.plan(&ends(), true, &none);
            assert_eq!((numbers(&p), &p.wires[..]), (vec![20, 50], &all[..]), "{i}");
            n.points.get_mut(&11).unwrap().client = 0;
        }
        // An output for another purpose, for example for a stream: the clip does not have its sound.
        let mut n = net(10);
        lay(&mut n, 50, 11);
        assert_eq!(n.plan(&ends(), true, &none).wires.len(), 4);
    }
}
