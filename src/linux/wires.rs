//! Which program plays what, for the voice chat with a track of its own.
//!
//! The mix of a clip is the sound of the output, as before. Only the separate parts need more: "Voice" is what the programs for
//! voice chat play, and "Game" is what all others play. PipeWire shows each program that plays, and its wires to the output.
//! Here the same wires go one more time to two streams of ours. So each part has the channels and the loudness that the user
//! hears.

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
    voice: bool,
    name: String,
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
    /// Programs that play and that are new here, and the ones that went away.
    fresh: Vec<GlobalObject<PropertiesBox>>,
    gone: Vec<u32>,
    changed: bool,
}

/// Our own streams.
#[derive(Clone, Copy, Default)]
pub struct Ends {
    pub desktop: u32,
    pub game: Option<u32>,
    pub voice: Option<u32>,
}

/// How the parts are made now.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Plan {
    /// The programs for voice chat that play now. Empty: there is none.
    pub voice: String,
    /// The part "Game" has a stream of its own. Else it is the whole output.
    pub game: bool,
    /// The voice chat goes to another device, for example a headset. So the output does not have it, and the mix needs it.
    pub elsewhere: bool,
    /// The output with all programs that belong to the clip.
    mix: Option<u32>,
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

    /// `every`: the user did not choose a device, so the voice chat belongs to the clip on each device. `last`: the plan before.
    fn plan(&self, ends: &Ends, every: bool, last: &Plan) -> Plan {
        let ours = [Some(ends.desktop), ends.game, ends.voice];
        let output = self.into(ends.desktop).map(|w| w.from.0).next();
        // The wires of the voice chat to an output.
        let is = |id: u32, f: fn(&Point) -> bool| self.points.get(&id).is_some_and(f);
        let voice: Vec<&Wire> = self.wires.values().filter(|w| is(w.from.0, |p| p.voice) && is(w.to.0, |p| p.output)).collect();
        let mut names: Vec<&str> = voice.iter().map(|w| &self.points[&w.from.0].name[..]).collect();
        names.sort();
        names.dedup();
        let Some(output) = output.filter(|_| !voice.is_empty() || ends.voice.is_some()) else { return Plan::default() };
        let here = voice.iter().any(|w| w.to.0 == output);
        let mut elsewhere = !here && voice.iter().all(|w| is(w.to.0, |p| p.device));
        if elsewhere && !every && !voice.is_empty() {
            return Plan::default();
        }
        // An equalizer takes the sound of all programs and gives one sound to the device. Then the parts come from before it.
        let mut mix = if here { Some(output) } else if elsewhere { None } else { voice.iter().map(|w| w.to.0).min() };
        if voice.is_empty() {
            // Nobody talks now. The game keeps its lane: Discord plays each short sound with a new stream, and the parts must not
            // change each time.
            (elsewhere, mix) = (last.elsewhere, last.mix.map(|m| if self.into(m).next().is_some() { m } else { output }));
        }
        // The channels of the output as they come to us. This is also right for devices with names of their own.
        let mut to: Vec<(&str, &str)> = self.into(ends.desktop).map(|w| (self.channel(w.from.1), self.channel(w.to.1))).collect();
        if mix != Some(output) || to.is_empty() {
            to = vec![("FL", "FL"), ("FR", "FR"), ("MONO", "FL"), ("MONO", "FR"), ("AUX0", "FL"), ("AUX1", "FR")];
        }
        let mut wires = vec![];
        let mut add = |w: &Wire, end: Option<u32>| {
            for (_, name) in to.iter().filter(|t| t.0 == self.channel(w.to.1)) {
                let port = self.ports.iter().find(|p| Some(p.1.point) == end && p.1.input && p.1.channel == *name);
                wires.extend(port.map(|p| (w.from.1, *p.0)));
            }
        };
        voice.iter().for_each(|w| add(w, ends.voice));
        if let Some(mix) = mix {
            self.into(mix).filter(|w| !is(w.from.0, |p| p.voice) && !ours.contains(&Some(w.from.0))).for_each(|w| add(w, ends.game));
        }
        wires.sort();
        wires.dedup();
        let ready = |end: Option<u32>| end.is_some_and(|e| self.ports.values().any(|p| p.point == e));
        Plan { voice: names.join(", "), game: mix.is_some() && ready(ends.game), elsewhere: elsewhere && ready(ends.voice), mix, wires }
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
                        let x = Point { plays: kind == "Stream/Output/Audio", output: kind.starts_with("Audio/Sink") || kind == "Audio/Duplex", device: p.get(*DEVICE_ID).is_some(), voice: false, name };
                        if x.plays {
                            n.fresh.push(g.to_owned());
                        }
                        n.points.insert(g.id, x);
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
            let Ok(node) = self.registry.bind::<Node, _>(g) else { continue };
            let (net, id) = (self.net.clone(), g.id);
            let news = node
                .add_listener_local()
                .info(move |i| {
                    // Most news are only about its state, and then the rest is missing.
                    let Some(p) = i.props().filter(|_| i.change_mask().contains(NodeChangeMask::PROPS)) else { return };
                    let voice = is_voice(|k| p.get(k), command);
                    let mut n = net.borrow_mut();
                    if n.points.get_mut(&id).is_some_and(|x| std::mem::replace(&mut x.voice, voice) != voice) {
                        n.changed = true;
                    }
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

    /// Output 10 with our stream 1 on it. The game is 20 and the voice chat 30, both with two channels.
    fn net(voice_to: u32) -> Net {
        let mut n = Net::default();
        let port = |n: &mut Net, id: u32, point: u32, input: bool, c: &str| n.ports.insert(id, Port { point, input, channel: c.into() });
        for (id, output, device, voice) in [(10, true, true, false), (11, true, false, false), (12, true, true, false), (20, false, false, false), (30, false, false, true), (1, false, false, false)] {
            n.points.insert(id, Point { plays: id >= 20, output, device, voice, name: format!("p{id}") });
            for (k, c) in ["FL", "FR"].iter().enumerate() {
                port(&mut n, id * 10 + k as u32, id, id < 20, c);
                port(&mut n, id * 10 + 5 + k as u32, id, false, c);
            }
        }
        for (id, c) in [(2, "FL"), (2, "FR"), (3, "FL"), (3, "FR")] {
            port(&mut n, id * 10 + (c == "FR") as u32, id, true, c);
        }
        for (a, b) in [(105, 10), (106, 11), (200, 100), (201, 101), (300, voice_to * 10), (301, voice_to * 10 + 1)] {
            n.wires.insert(a, Wire { from: (a / 10, a), to: (b / 10, b) });
        }
        n
    }

    const ENDS: Ends = Ends { desktop: 1, game: Some(2), voice: Some(3) };

    #[test]
    fn where_the_wires_go() {
        // The usual case: both on the same output.
        let p = net(10).plan(&ENDS, true, &Plan::default());
        assert_eq!((p.game, p.elsewhere, &p.voice[..], &p.wires[..]), (true, false, "p30", &[(200, 20), (201, 21), (300, 30), (301, 31)][..]));
        // Our streams are not there yet.
        let p = net(10).plan(&Ends { desktop: 1, ..Ends::default() }, true, &Plan::default());
        assert_eq!((p.game, &p.voice[..], p.wires.len()), (false, "p30", 0));
        // The voice chat plays on a headset, and the game on the speakers.
        let p = net(12).plan(&ENDS, true, &Plan::default());
        assert_eq!((p.game, p.elsewhere, &p.wires[..]), (false, true, &[(300, 30), (301, 31)][..]));
        // The same, but the user wants only the speakers.
        assert_eq!(net(12).plan(&ENDS, false, &Plan::default()), Plan::default());
        // An equalizer: the programs play into 11, and it plays into the device.
        let mut n = net(11);
        n.wires.insert(200, Wire { from: (20, 200), to: (11, 110) });
        n.wires.insert(201, Wire { from: (20, 201), to: (11, 111) });
        n.points.insert(40, Point { plays: true, ..Point::default() });
        n.ports.insert(400, Port { point: 40, input: false, channel: "FL".into() });
        n.wires.insert(400, Wire { from: (40, 400), to: (10, 100) });
        let p = n.plan(&ENDS, true, &Plan::default());
        assert_eq!((p.game, p.elsewhere, &p.wires[..]), (true, false, &[(200, 20), (201, 21), (300, 30), (301, 31)][..]));
        // Nobody talks, and nobody did before. Then somebody did, and the game keeps its lane.
        let mut n = net(10);
        n.points.get_mut(&30).unwrap().voice = false;
        assert_eq!(n.plan(&Ends { desktop: 1, ..Ends::default() }, true, &Plan::default()), Plan::default());
        n.wires.retain(|_, w| w.from.0 != 30);
        let p = n.plan(&ENDS, true, &net(10).plan(&ENDS, true, &Plan::default()));
        assert_eq!((p.game, p.elsewhere, &p.voice[..], &p.wires[..]), (true, false, "", &[(200, 20), (201, 21)][..]));
        // A voice with one channel goes to both sides.
        let mut n = net(12);
        n.ports.get_mut(&120).unwrap().channel = "MONO".into();
        n.wires.remove(&301);
        assert_eq!(n.plan(&ENDS, true, &Plan::default()).wires, [(300, 30), (300, 31)]);
    }
}
