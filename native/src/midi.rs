//! MIDI input. Every connected controller is listened to, and its messages are
//! matched against a map of controls that the user can teach from the window.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use midir::{Ignore, MidiInput, MidiInputConnection};
use turntablist_engine::PADS;

/// Something a control on the controller can do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Start(usize),
    Cue(usize),
    Sync(usize),
    Scratch(usize),
    PrevScratch(usize),
    NextScratch(usize),
    Jog(usize),
    JogTouch(usize),
    Pitch(usize),
    PitchDown(usize),
    PitchUp(usize),
    Volume(usize),
    Pad(usize, usize),
    Crossfader,
    BackingStart,
    BackingVolume,
}

/// The kind of control an action wants, which decides what is listened for when teaching it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Button,
    Fader,
    Turn,
    Touch,
}

impl Action {
    pub fn deck(d: usize) -> Vec<Action> {
        let mut all = vec![
            Action::Start(d),
            Action::Cue(d),
            Action::Sync(d),
            Action::Jog(d),
            Action::JogTouch(d),
            Action::Scratch(d),
            Action::PrevScratch(d),
            Action::NextScratch(d),
            Action::Pitch(d),
            Action::PitchDown(d),
            Action::PitchUp(d),
            Action::Volume(d),
        ];
        all.extend((0..PADS).map(|k| Action::Pad(d, k)));
        all
    }

    pub fn mixer() -> Vec<Action> {
        vec![Action::Crossfader, Action::BackingStart, Action::BackingVolume]
    }

    pub fn shape(self) -> Shape {
        match self {
            Action::Jog(_) => Shape::Turn,
            Action::JogTouch(_) => Shape::Touch,
            Action::Pitch(_) | Action::Volume(_) | Action::Crossfader | Action::BackingVolume => Shape::Fader,
            _ => Shape::Button,
        }
    }

    pub fn name(self) -> String {
        match self {
            Action::Start(_) => "Start and stop".into(),
            Action::Cue(_) => "Back to the start".into(),
            Action::Sync(_) => "Sync".into(),
            Action::Scratch(_) => "Play the scratch".into(),
            Action::PrevScratch(_) => "Previous scratch".into(),
            Action::NextScratch(_) => "Next scratch".into(),
            Action::Jog(_) => "Platter, turning".into(),
            Action::JogTouch(_) => "Platter, touched".into(),
            Action::Pitch(_) => "Pitch fader".into(),
            Action::PitchDown(_) => "Pitch down a step".into(),
            Action::PitchUp(_) => "Pitch up a step".into(),
            Action::Volume(_) => "Volume".into(),
            Action::Pad(_, k) => format!("Pad {}", k + 1),
            Action::Crossfader => "Crossfader".into(),
            Action::BackingStart => "Backing start and stop".into(),
            Action::BackingVolume => "Backing volume".into(),
        }
    }

    /// The action's name in the saved file.
    pub fn key(self) -> String {
        let deck = |d: usize, what: &str| format!("{}.{what}", if d == 0 { "a" } else { "b" });
        match self {
            Action::Start(d) => deck(d, "start"),
            Action::Cue(d) => deck(d, "cue"),
            Action::Sync(d) => deck(d, "sync"),
            Action::Scratch(d) => deck(d, "scratch"),
            Action::PrevScratch(d) => deck(d, "scratch-prev"),
            Action::NextScratch(d) => deck(d, "scratch-next"),
            Action::Jog(d) => deck(d, "platter"),
            Action::JogTouch(d) => deck(d, "platter-touch"),
            Action::Pitch(d) => deck(d, "pitch"),
            Action::PitchDown(d) => deck(d, "pitch-down"),
            Action::PitchUp(d) => deck(d, "pitch-up"),
            Action::Volume(d) => deck(d, "volume"),
            Action::Pad(d, k) => deck(d, &format!("pad{}", k + 1)),
            Action::Crossfader => "crossfader".into(),
            Action::BackingStart => "backing-start".into(),
            Action::BackingVolume => "backing-volume".into(),
        }
    }

    fn all() -> Vec<Action> {
        let mut all = Action::deck(0);
        all.extend(Action::deck(1));
        all.extend(Action::mixer());
        all
    }
}

/// Which control on the controller: a note (a button) or a control change (a fader, knob or wheel).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Bind {
    pub note: bool,
    pub channel: u8,
    pub number: u8,
    /// Reverse its direction.
    pub flip: bool,
}

impl Bind {
    pub fn words(&self) -> String {
        format!("{} {}, channel {}", if self.note { "Note" } else { "Control" }, self.number, self.channel + 1)
    }
}

/// One message from a controller. A note being released arrives with a value of 0.
#[derive(Clone, Copy)]
pub struct Message {
    pub note: bool,
    pub channel: u8,
    pub number: u8,
    pub value: u8,
}

fn parse(bytes: &[u8]) -> Option<Message> {
    let (&status, &number, &value) = (bytes.first()?, bytes.get(1)?, bytes.get(2)?);
    let channel = status & 0x0F;
    match status & 0xF0 {
        0x90 => Some(Message { note: true, channel, number, value }),
        0x80 => Some(Message { note: true, channel, number, value: 0 }),
        0xB0 => Some(Message { note: false, channel, number, value }),
        _ => None,
    }
}

/// The controls that have been taught, kept in a text file beside the program.
pub struct Map {
    pub binds: Vec<(Action, Bind)>,
    /// How many steps the platter sends in one full turn.
    pub ticks: f32,
}

fn map_file() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("turntablist-midi.txt"))
}

impl Map {
    /// The ION Discover DJ, from the Mixxx project's mapping for it.
    pub fn ion() -> Self {
        let note = |number: u8| Bind { note: true, channel: 0, number, flip: false };
        let control = |number: u8, flip: bool| Bind { note: false, channel: 0, number, flip };
        Map {
            binds: vec![
                (Action::Start(0), note(0x4A)),
                (Action::Cue(0), note(0x3B)),
                (Action::Sync(0), note(0x40)),
                (Action::Scratch(0), note(0x33)),
                (Action::PitchDown(0), note(0x43)),
                (Action::PitchUp(0), note(0x44)),
                (Action::Jog(0), control(0x19, false)),
                (Action::JogTouch(0), note(0x4D)),
                (Action::Start(1), note(0x4C)),
                (Action::Cue(1), note(0x42)),
                (Action::Sync(1), note(0x47)),
                (Action::Scratch(1), note(0x3C)),
                (Action::PitchDown(1), note(0x45)),
                (Action::PitchUp(1), note(0x46)),
                (Action::Jog(1), control(0x18, false)),
                (Action::JogTouch(1), note(0x4E)),
                (Action::Crossfader, control(0x0A, true)),
            ],
            ticks: 128.0,
        }
    }

    /// The saved map, or the ION Discover DJ's if nothing has been saved yet.
    pub fn load() -> Self {
        let Some(text) = map_file().and_then(|f| std::fs::read_to_string(f).ok()) else { return Map::ion() };
        let all = Action::all();
        let mut map = Map { binds: Vec::new(), ticks: 128.0 };
        for line in text.lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            match words.as_slice() {
                ["ticks", n] => map.ticks = n.parse().unwrap_or(128.0_f32).clamp(16.0, 4096.0),
                [key, kind, channel, number, rest @ ..] => {
                    let action = all.iter().find(|a| a.key() == *key);
                    if let (Some(&action), Ok(channel), Ok(number)) = (action, channel.parse::<u8>(), number.parse::<u8>()) {
                        map.binds.push((action, Bind { note: *kind == "note", channel: channel & 0x0F, number: number & 0x7F, flip: rest.contains(&"flip") }));
                    }
                }
                _ => {}
            }
        }
        map
    }

    pub fn save(&self) {
        let mut text = format!("ticks {}\n", self.ticks);
        for (action, b) in &self.binds {
            text += &format!("{} {} {} {}{}\n", action.key(), if b.note { "note" } else { "control" }, b.channel, b.number, if b.flip { " flip" } else { "" });
        }
        if let Some(file) = map_file() {
            let _ = std::fs::write(file, text);
        }
    }

    pub fn get(&self, action: Action) -> Option<Bind> {
        self.binds.iter().find(|(a, _)| *a == action).map(|(_, b)| *b)
    }

    /// Give an action a control. A control does one thing, so it is taken off anything else.
    pub fn set(&mut self, action: Action, bind: Bind) {
        self.binds.retain(|(a, b)| *a != action && !(b.note == bind.note && b.channel == bind.channel && b.number == bind.number));
        self.binds.push((action, bind));
    }

    pub fn clear(&mut self, action: Action) {
        self.binds.retain(|(a, _)| *a != action);
    }

    pub fn matching(&self, m: &Message) -> Option<(Action, Bind)> {
        self.binds.iter().find(|(_, b)| b.note == m.note && b.channel == m.channel && b.number == m.number).copied()
    }
}

/// The open connections to every MIDI controller that is plugged in.
pub struct Midi {
    tx: mpsc::Sender<Message>,
    rx: mpsc::Receiver<Message>,
    open: Vec<(String, MidiInputConnection<()>)>,
    scanned: Option<Instant>,
}

impl Midi {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Midi { tx, rx, open: Vec::new(), scanned: None }
    }

    pub fn names(&self) -> Vec<String> {
        self.open.iter().map(|(name, _)| name.clone()).collect()
    }

    /// Messages that have arrived since last time. Also looks for controllers
    /// plugged in or pulled out, every couple of seconds.
    pub fn poll(&mut self) -> Vec<Message> {
        if self.scanned.map_or(true, |t| t.elapsed() > Duration::from_secs(2)) {
            self.scanned = Some(Instant::now());
            self.scan();
        }
        self.rx.try_iter().collect()
    }

    fn scan(&mut self) {
        let Ok(probe) = MidiInput::new("Turntablist") else { return };
        let ports = probe.ports();
        let names: Vec<String> = ports.iter().filter_map(|p| probe.port_name(p).ok()).collect();
        self.open.retain(|(name, _)| names.contains(name));
        for port in &ports {
            let Ok(name) = probe.port_name(port) else { continue };
            if self.open.iter().any(|(n, _)| *n == name) {
                continue;
            }
            let Ok(mut input) = MidiInput::new("Turntablist") else { continue };
            input.ignore(Ignore::All);
            let tx = self.tx.clone();
            let listen = move |_: u64, bytes: &[u8], _: &mut ()| {
                if let Some(m) = parse(bytes) {
                    let _ = tx.send(m);
                }
            };
            if let Ok(connection) = input.connect(port, "turntablist-in", listen, ()) {
                self.open.push((name, connection));
            }
        }
    }
}
