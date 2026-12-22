//! Turntablist engine core.
//!
//! Two decks, a backing deck and a mixer. Each deck is a track held in memory,
//! read by a playhead whose speed can be anything, forwards or backwards. Each
//! deck also has eight sample pads: a pad can be fired as a one-shot, or put on
//! the platter in place of the record so it can be scratched. The backing deck
//! only plays, and goes straight to the output. The mixer has a volume per
//! deck and a crossfader. The same code is compiled to
//! WebAssembly for the browser and to native code for the desktop shell.
//!
//! Rules for `process`: no allocation, no locks, no I/O.

mod demo;
mod patterns;
mod tempo;
pub use patterns::{pattern, sequence, Entry, Key, Pattern, LIBRARY, TECHNIQUES};
pub use tempo::detect_tempo;
pub use demo::{demo_track, pad_sample, scratch_track, PAD_NAMES};

pub const DECKS: usize = 2;
/// Sample pads per deck.
pub const PADS: usize = 8;

/// A fully decoded stereo track.
pub struct Track {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    pub sample_rate: f32,
}

impl Track {
    pub fn frames(&self) -> usize {
        self.left.len().min(self.right.len())
    }
    pub fn duration(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }
}

/// How the crossfader blends the two decks.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Curve {
    /// Equal-power blend across the whole travel, for mixing.
    Smooth,
    /// Each deck is fully open except in the last sliver at the far end,
    /// so a flick of the fader cuts the sound in and out. For scratching.
    Cut,
}

/// Everything a shell can ask the engine to do. The first field of a deck
/// command is the deck number, counted from 0.
pub enum Command {
    /// Put a track on a deck. The previous track is handed back so the
    /// caller can free it away from the audio thread.
    Load(usize, Track),
    Play(usize, bool),
    /// Motor speed as a multiple of normal speed (1.0 = no pitch change).
    Pitch(usize, f32),
    /// A hand has landed on the record.
    ScratchBegin(usize),
    /// The hand moved the record by this many seconds of audio (signed).
    ScratchMove(usize, f64),
    /// The hand let go; the motor takes over again.
    ScratchEnd(usize),
    /// Jump to a position in seconds.
    Seek(usize, f64),
    /// Start again from the top when the track runs out.
    Loop(usize, bool),
    /// Channel fader, 0.0 to 1.0.
    Volume(usize, f32),
    /// 0.0 is all of deck 0, 1.0 is all of deck 1.
    Crossfader(f32),
    CrossfaderCurve(Curve),
    /// Put a sample on a pad (deck, pad). The previous sample is handed back.
    PadLoad(usize, usize, Track),
    /// Fire a pad as a one-shot (deck, pad). It plays through the deck's channel.
    PadTrigger(usize, usize),
    /// Put a pad's sample on the platter in place of the record, cued to its
    /// start, or `None` to go back to the record where it was left.
    Platter(usize, Option<usize>),
    /// Put a track on the backing deck. The previous track is handed back.
    BackingLoad(Track),
    BackingPlay(bool),
    BackingVolume(f32),
    BackingLoop(bool),
    BackingSeek(f64),
    /// Play a programmed scratch on a deck: the engine moves the record and
    /// works a fader of its own, on whatever is on the platter. With
    /// `on_beat`, it waits for the backing deck's next beat before starting.
    /// With `sync`, it starts on the master's next beat and stays locked to it;
    /// `bpm` is then only used if the master is not playing.
    /// Sent while a pattern is already running, it takes over from the same spot on the sound.
    PatternPlay { deck: usize, pattern: Pattern, bpm: f32, looping: bool, sync: Option<Sync> },
    PatternStop(usize),
    /// Slide a deck's record so its beats fall on the master's. `bpm` and `offset` are the deck's own beat grid.
    /// Set the deck's pitch first, so the two also run at the same tempo.
    Align { deck: usize, bpm: f32, offset: f32, sync: Sync },
}

/// Snapshot of one deck for the interface to draw from.
#[derive(Clone, Copy, Default, Debug)]
pub struct State {
    pub position: f64,
    pub duration: f64,
    pub rate: f32,
    pub playing: bool,
    pub scratching: bool,
    /// The pad whose sample is on the platter, if it is not the record.
    pub on_platter: Option<usize>,
    /// One bit per pad that is sounding as a one-shot.
    pub pads_sounding: u8,
    /// A programmed scratch is running (or waiting for its beat).
    pub pattern: bool,
    /// How far through it is, 0 to 1.
    pub pattern_progress: f32,
}

/// Fastest the record may move, as a multiple of normal speed.
const MAX_RATE: f64 = 12.0;
/// How quickly the playhead closes the gap to the hand, in seconds.
const CHASE_S: f64 = 0.012;
/// Smoothing applied to speed changes while scratching, in seconds.
const SCRATCH_SMOOTH_S: f64 = 0.002;
/// Motor spin-up and brake time constants, in seconds.
const MOTOR_START_S: f64 = 0.05;
const MOTOR_STOP_S: f64 = 0.16;
/// Below this speed the output fades out, as a stationary stylus is silent.
const SILENT_RATE: f64 = 0.02;
/// Smoothing on that fade, so a quick reversal does not punch a hole in the sound.
const GAIN_SMOOTH_S: f64 = 0.0015;
/// Smoothing on fader moves. Short enough for crisp cuts, long enough not to click.
const FADER_SMOOTH_S: f64 = 0.0012;
/// The part of the crossfader's travel over which the Cut curve opens a deck.
const CUT_TRAVEL: f32 = 0.06;
/// How long the leftover of an interrupted sound takes to die away, so that
/// swapping what is on the platter or re-firing a pad does not click.
const TAIL_S: f64 = 0.002;
/// Fade on the backing deck's start and stop.
const BACKING_FADE_S: f64 = 0.004;

/// What sets the beat that programmed scratches follow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Master {
    Backing,
    Deck(usize),
}

/// The master's beat grid: its track's tempo at normal speed, and the time in seconds of one of its beats.
#[derive(Clone, Copy, Debug)]
pub struct Sync {
    pub master: Master,
    pub bpm: f32,
    pub offset: f32,
}

/// A programmed scratch in progress.
struct Run {
    sync: Option<Sync>,
    pattern: Pattern,
    beat: f64,
    beats_per_frame: f64,
    /// Where the pattern's zero is on the sound, in source frames.
    origin: f64,
    /// Source frames per beat of record travel.
    unit: f64,
    looping: bool,
    /// Output frames still to wait for the beat.
    wait: f64,
}

#[derive(Clone, Copy, Default)]
struct Voice {
    pos: f64,
    ratio: f64,
    active: bool,
}

fn one_pole(time_s: f64, rate: f64) -> f64 {
    1.0 - (-1.0 / (time_s * rate)).exp()
}

struct Deck {
    out_rate: f64,
    track: Option<Track>,
    /// Source frames advanced per output frame at normal speed.
    ratio: f64,
    len: f64,
    chase: f64,
    /// Playhead, in source frames.
    pos: f64,
    /// Where the hand wants the playhead, in source frames.
    target: f64,
    /// Current speed as a multiple of normal speed.
    rate: f64,
    pitch: f64,
    playing: bool,
    scratching: bool,
    looping: bool,
    gain: f64,
    k_gain: f64,
    k_scratch: f64,
    k_start: f64,
    k_stop: f64,
    pads: [Option<Track>; PADS],
    voices: [Voice; PADS],
    on_platter: Option<usize>,
    /// Where the record was when a pad took its place, in source frames.
    track_pos: f64,
    /// The last frame the platter put out, and the dying leftover of a sound that was cut off.
    last: (f32, f32),
    tail: (f32, f32),
    tail_keep: f32,
    run: Option<Run>,
    /// A change of pattern, waiting for its beat while the old one carries on.
    queued: Option<Run>,
    /// The pattern's own fader, smoothed. Fully open when no pattern is running.
    gate: f32,
    k_gate: f32,
}

impl Deck {
    fn new(out_rate: f64) -> Self {
        Deck {
            out_rate,
            track: None,
            ratio: 1.0,
            len: 0.0,
            chase: 0.0,
            pos: 0.0,
            target: 0.0,
            rate: 0.0,
            pitch: 1.0,
            playing: false,
            scratching: false,
            looping: false,
            gain: 0.0,
            k_gain: one_pole(GAIN_SMOOTH_S, out_rate),
            k_scratch: one_pole(SCRATCH_SMOOTH_S, out_rate),
            k_start: one_pole(MOTOR_START_S, out_rate),
            k_stop: one_pole(MOTOR_STOP_S, out_rate),
            pads: std::array::from_fn(|_| None),
            voices: [Voice::default(); PADS],
            on_platter: None,
            track_pos: 0.0,
            last: (0.0, 0.0),
            tail: (0.0, 0.0),
            tail_keep: (1.0 - one_pole(TAIL_S, out_rate)) as f32,
            run: None,
            queued: None,
            gate: 1.0,
            k_gate: one_pole(FADER_SMOOTH_S, out_rate) as f32,
        }
    }

    fn pattern_play(&mut self, pattern: Pattern, bpm: f64, looping: bool, wait: f64, sync: Option<Sync>) {
        if self.len <= 0.0 || pattern.key_count < 2 || pattern.beats <= 0.0 {
            return;
        }
        let bpm = bpm.clamp(40.0, 240.0);
        let source_rate = self.ratio * self.out_rate;
        // One beat of travel is one beat of audio, unless the sound is too short for the pattern.
        let reach = (pattern.reach() as f64).max(1e-3);
        let unit = (60.0 / bpm * source_rate).min(self.len * 0.96 / reach);
        // A pad starts from its front; a record from wherever it is.
        // Changing pattern mid-scratch keeps the spot the first one started from.
        let origin = match &self.run {
            Some(run) => run.origin,
            None if self.on_platter.is_some() => 0.0,
            None => self.pos,
        };
        let origin = origin.min(self.len - reach * unit).max(0.0);
        if self.run.is_some() && wait > 0.0 {
            self.queued = Some(Run { sync, pattern, beat: 0.0, beats_per_frame: bpm / 60.0 / self.out_rate, origin, unit, looping, wait });
            return;
        }
        if (origin - self.pos).abs() > 1.0 {
            self.pos = origin;
            self.tail = self.last;
            self.gain = 0.0;
        }
        self.target = origin;
        self.run = Some(Run { sync, pattern, beat: 0.0, beats_per_frame: bpm / 60.0 / self.out_rate, origin, unit, looping, wait });
    }

    fn pattern_stop(&mut self) {
        self.run = None;
        self.queued = None;
    }

    /// Point the playhead's sums at whatever is on the platter now.
    fn retarget(&mut self) {
        let source = match self.on_platter {
            Some(i) => self.pads[i].as_ref(),
            None => self.track.as_ref(),
        };
        let (rate, frames) = source.map_or((self.out_rate, 0), |t| (t.sample_rate as f64, t.frames()));
        self.ratio = rate / self.out_rate;
        self.len = frames as f64;
        self.chase = 1.0 / (CHASE_S * self.out_rate * self.ratio);
    }

    fn put_on_platter(&mut self, pad: Option<usize>) {
        self.run = None;
        self.queued = None;
        let pad = pad.filter(|&i| i < PADS && self.pads[i].is_some());
        if pad.is_none() && self.on_platter.is_none() {
            return;
        }
        if self.on_platter.is_none() {
            self.track_pos = self.pos;
        }
        self.on_platter = pad;
        self.pos = if pad.is_some() { 0.0 } else { self.track_pos };
        self.retarget();
        self.target = self.pos;
        // Let the old sound die away under the new one, which fades in.
        self.tail = self.last;
        self.gain = 0.0;
    }

    fn pad_load(&mut self, pad: usize, sample: Track) -> Option<Track> {
        if pad >= PADS {
            return Some(sample);
        }
        if self.on_platter == Some(pad) {
            self.put_on_platter(None);
        }
        self.voices[pad].active = false;
        self.pads[pad].replace(sample)
    }

    fn pad_trigger(&mut self, pad: usize) {
        let Some(sample) = self.pads.get(pad).and_then(|p| p.as_ref()) else { return };
        let voice = &mut self.voices[pad];
        if voice.active {
            // Re-fired while sounding: keep what was cut off as a short tail.
            self.tail.0 += hermite(&sample.left, voice.pos);
            self.tail.1 += hermite(&sample.right, voice.pos);
        }
        *voice = Voice { pos: 0.0, ratio: sample.sample_rate as f64 / self.out_rate, active: true };
    }

    fn load(&mut self, track: Track) -> Option<Track> {
        let old = self.track.replace(track);
        self.run = None;
        self.queued = None;
        self.on_platter = None;
        self.retarget();
        self.pos = 0.0;
        self.target = 0.0;
        self.rate = 0.0;
        self.gain = 0.0;
        self.tail = self.last;
        self.playing = false;
        self.scratching = false;
        old
    }

    fn state(&self) -> State {
        let source = match self.on_platter {
            Some(i) => self.pads[i].as_ref(),
            None => self.track.as_ref(),
        };
        let (position, duration) = match source {
            Some(t) => (self.pos / t.sample_rate as f64, t.duration()),
            None => (0.0, 0.0),
        };
        let pads_sounding = self.voices.iter().enumerate().fold(0u8, |bits, (i, v)| bits | ((v.active as u8) << i));
        State {
            position,
            duration,
            rate: self.rate as f32,
            playing: self.playing,
            scratching: self.scratching,
            on_platter: self.on_platter,
            pads_sounding,
            pattern: self.run.is_some(),
            pattern_progress: self.run.as_ref().map_or(0.0, |r| (r.beat / r.pattern.beats as f64) as f32),
        }
    }

    /// Advance by one output frame and return it.
    #[inline]
    fn tick(&mut self) -> (f32, f32) {
        let mut out = (0.0f32, 0.0f32);
        let source = match self.on_platter {
            Some(i) => self.pads[i].as_ref(),
            None => self.track.as_ref(),
        };
        // A running pattern is a second pair of hands: it moves the target and works its own fader.
        let mut patterned = false;
        let mut gate_target = 1.0;
        let mut finished = false;
        if let Some(next) = self.queued.as_mut() {
            next.wait -= 1.0;
            if next.wait <= 0.0 {
                self.run = self.queued.take();
            }
        }
        if let Some(run) = self.run.as_mut() {
            if run.wait > 0.0 {
                run.wait -= 1.0;
            } else {
                patterned = true;
                let beat = run.beat as f32;
                self.target = (run.origin + run.pattern.position(beat) as f64 * run.unit).clamp(0.0, self.len);
                if run.pattern.closed(beat) {
                    gate_target = 0.0;
                }
                run.beat += run.beats_per_frame;
                if run.beat >= run.pattern.beats as f64 {
                    if run.looping {
                        run.beat -= run.pattern.beats as f64;
                    } else {
                        finished = true;
                    }
                }
            }
        }
        if finished {
            self.run = None;
            if !self.playing {
                // The hand stops the record where the pattern ends; it does not let it coast.
                self.rate = 0.0;
            }
        }
        self.gate += (gate_target - self.gate) * self.k_gate;
        let held = self.scratching || patterned;

        if let Some(track) = source {
            let (want, k) = if held {
                (((self.target - self.pos) * self.chase).clamp(-MAX_RATE, MAX_RATE), self.k_scratch)
            } else if self.playing {
                (self.pitch, self.k_start)
            } else {
                (0.0, self.k_stop)
            };
            self.rate += (want - self.rate) * k;
            self.pos += self.rate * self.ratio;

            // A pad on the platter always comes round again, like the
            // repeated sounds on a scratch record.
            let looping = self.looping || self.on_platter.is_some();
            if self.pos >= self.len {
                if looping && !held && self.len > 0.0 {
                    self.pos -= self.len;
                } else {
                    self.pos = self.len;
                    if self.rate > 0.0 {
                        self.rate = 0.0;
                    }
                    if !held {
                        self.playing = false;
                    }
                }
            } else if self.pos < 0.0 {
                self.pos = 0.0;
                if self.rate < 0.0 {
                    self.rate = 0.0;
                }
            }

            let audible = (self.rate.abs() / SILENT_RATE).min(1.0);
            self.gain += (audible - self.gain) * self.k_gain;
            let gain = self.gain as f32 * self.gate;
            out = (hermite(&track.left, self.pos) * gain, hermite(&track.right, self.pos) * gain);
        }

        self.tail.0 *= self.tail_keep;
        self.tail.1 *= self.tail_keep;
        out.0 += self.tail.0;
        out.1 += self.tail.1;
        self.last = out;

        for (voice, pad) in self.voices.iter_mut().zip(&self.pads) {
            if !voice.active {
                continue;
            }
            match pad {
                Some(sample) if voice.pos < sample.frames() as f64 => {
                    out.0 += hermite(&sample.left, voice.pos);
                    out.1 += hermite(&sample.right, voice.pos);
                    voice.pos += voice.ratio;
                }
                _ => voice.active = false,
            }
        }
        out
    }
}

/// The backing deck: it plays a track at normal speed and nothing else.
struct Backing {
    out_rate: f64,
    track: Option<Track>,
    pos: f64,
    ratio: f64,
    playing: bool,
    looping: bool,
    gain: f32,
    k_fade: f32,
    volume_target: f32,
    volume: f32,
}

impl Backing {
    fn new(out_rate: f64) -> Self {
        Backing {
            out_rate,
            track: None,
            pos: 0.0,
            ratio: 1.0,
            playing: false,
            looping: true,
            gain: 0.0,
            k_fade: one_pole(BACKING_FADE_S, out_rate) as f32,
            volume_target: 0.8,
            volume: 0.8,
        }
    }

    fn load(&mut self, track: Track) -> Option<Track> {
        self.ratio = track.sample_rate as f64 / self.out_rate;
        self.pos = 0.0;
        self.gain = 0.0;
        self.playing = false;
        self.track.replace(track)
    }

    fn state(&self) -> State {
        let (position, duration) = match &self.track {
            Some(t) => (self.pos / t.sample_rate as f64, t.duration()),
            None => (0.0, 0.0),
        };
        State { position, duration, rate: if self.playing { 1.0 } else { 0.0 }, playing: self.playing, ..State::default() }
    }

    #[inline]
    fn tick(&mut self) -> (f32, f32) {
        let Some(track) = &self.track else { return (0.0, 0.0) };
        self.volume += (self.volume_target - self.volume) * self.k_fade;
        let want = if self.playing { 1.0 } else { 0.0 };
        self.gain += (want - self.gain) * self.k_fade;
        if self.gain < 1e-4 {
            return (0.0, 0.0);
        }
        let g = self.gain * self.volume;
        let out = (hermite(&track.left, self.pos) * g, hermite(&track.right, self.pos) * g);
        self.pos += self.ratio;
        let len = track.frames() as f64;
        if self.pos >= len {
            if self.looping && len > 0.0 {
                self.pos -= len;
            } else {
                self.pos = 0.0;
                self.playing = false;
                self.gain = 0.0;
            }
        }
        out
    }
}

pub struct Engine {
    decks: [Deck; DECKS],
    backing: Backing,
    volume_target: [f32; DECKS],
    volume: [f32; DECKS],
    crossfader: f32,
    curve: Curve,
    /// Crossfader gain per deck, smoothed.
    blend: [f32; DECKS],
    k_fader: f32,
}

impl Engine {
    pub fn new(out_rate: f32) -> Self {
        let r = out_rate as f64;
        let mut e = Engine {
            decks: [Deck::new(r), Deck::new(r)],
            backing: Backing::new(r),
            volume_target: [1.0; DECKS],
            volume: [1.0; DECKS],
            crossfader: 0.5,
            curve: Curve::Smooth,
            blend: [0.0; DECKS],
            k_fader: one_pole(FADER_SMOOTH_S, r) as f32,
        };
        e.blend = e.blend_target();
        e
    }

    fn blend_target(&self) -> [f32; DECKS] {
        let x = self.crossfader;
        match self.curve {
            Curve::Smooth => [(1.0 - x).sqrt(), x.sqrt()],
            Curve::Cut => [((1.0 - x) / CUT_TRAVEL).min(1.0), (x / CUT_TRAVEL).min(1.0)],
        }
    }

    pub fn apply(&mut self, cmd: Command) -> Option<Track> {
        match cmd {
            Command::Crossfader(x) => self.crossfader = x.clamp(0.0, 1.0),
            Command::CrossfaderCurve(c) => self.curve = c,
            Command::Volume(d, v) => {
                if let Some(t) = self.volume_target.get_mut(d) {
                    *t = v.clamp(0.0, 1.0);
                }
            }
            Command::PadLoad(d, pad, sample) => {
                return match self.decks.get_mut(d) {
                    Some(deck) => deck.pad_load(pad, sample),
                    None => Some(sample),
                }
            }
            Command::PadTrigger(d, pad) => {
                if let Some(deck) = self.decks.get_mut(d) {
                    deck.pad_trigger(pad);
                }
            }
            Command::Platter(d, pad) => {
                if let Some(deck) = self.decks.get_mut(d) {
                    deck.put_on_platter(pad);
                }
            }
            Command::BackingLoad(track) => return self.backing.load(track),
            Command::BackingPlay(on) => self.backing.playing = on && self.backing.track.is_some(),
            Command::BackingVolume(v) => self.backing.volume_target = v.clamp(0.0, 1.0),
            Command::BackingLoop(on) => self.backing.looping = on,
            Command::BackingSeek(seconds) => {
                if let Some(t) = &self.backing.track {
                    self.backing.pos = (seconds * t.sample_rate as f64).clamp(0.0, t.frames() as f64);
                    self.backing.gain = 0.0;
                }
            }
            Command::Load(d, track) => return self.decks.get_mut(d).and_then(|deck| deck.load(track)),
            Command::Play(d, on) => {
                if let Some(deck) = self.decks.get_mut(d) {
                    if on && deck.len > 0.0 && deck.pos >= deck.len - 1.0 {
                        deck.pos = 0.0;
                    }
                    deck.playing = on;
                }
            }
            Command::Pitch(d, p) => {
                if let Some(deck) = self.decks.get_mut(d) {
                    deck.pitch = (p as f64).clamp(0.5, 1.5);
                }
            }
            Command::PatternPlay { deck, pattern, bpm, looping, sync } => {
                // Start on the master's next beat, at the master's tempo, if it is playing.
                let mut wait = 0.0;
                let mut bpm = bpm as f64;
                if let Some((beats, speed)) = sync.filter(|s| s.master != Master::Deck(deck)).and_then(|s| self.master_beat(s).map(|b| (b, s))).map(|((beats, speed), s)| (beats, speed * s.bpm as f64)) {
                    bpm = speed;
                    let to_go = 1.0 - beats.rem_euclid(1.0);
                    if to_go < 0.97 {
                        wait = to_go * 60.0 / bpm.clamp(40.0, 240.0) * self.backing.out_rate;
                    }
                }
                if let Some(d) = self.decks.get_mut(deck) {
                    d.pattern_play(pattern, bpm, looping, wait, sync);
                }
            }
            Command::Align { deck, bpm, offset, sync } => {
                let master = if sync.master == Master::Deck(deck) { None } else { self.master_beat(sync) };
                if let (Some((beats, _)), Some(d)) = (master, self.decks.get_mut(deck)) {
                    let source_rate = d.ratio * d.out_rate;
                    let bpm = (bpm as f64).clamp(40.0, 240.0);
                    let own = (d.pos / source_rate - offset as f64) * bpm / 60.0;
                    // The shortest slide, forward or back, that lines the beats up.
                    let mut slide = beats.rem_euclid(1.0) - own.rem_euclid(1.0);
                    if slide > 0.5 {
                        slide -= 1.0;
                    } else if slide < -0.5 {
                        slide += 1.0;
                    }
                    let to = d.pos + slide * 60.0 / bpm * source_rate;
                    if d.len > 0.0 {
                        d.pos = if d.looping { to.rem_euclid(d.len) } else { to.clamp(0.0, d.len) };
                        d.target = d.pos;
                        d.tail = d.last;
                        d.gain = 0.0;
                        if d.playing && !d.scratching {
                            // Take the new speed at once, so the beats do not slip while the motor catches up.
                            d.rate = d.pitch;
                        }
                    }
                }
            }
            Command::PatternStop(d) => {
                if let Some(deck) = self.decks.get_mut(d) {
                    deck.pattern_stop();
                }
            }
            Command::ScratchBegin(d) => {
                if let Some(deck) = self.decks.get_mut(d) {
                    // A hand on the record takes over from a pattern.
                    deck.run = None;
                    deck.queued = None;
                    deck.target = deck.pos;
                    deck.scratching = true;
                }
            }
            Command::ScratchMove(d, seconds) => {
                if let Some(deck) = self.decks.get_mut(d) {
                    deck.target = (deck.target + seconds * deck.ratio * deck.out_rate).clamp(0.0, deck.len);
                }
            }
            Command::ScratchEnd(d) => {
                if let Some(deck) = self.decks.get_mut(d) {
                    deck.scratching = false;
                }
            }
            Command::Seek(d, seconds) => {
                if let Some(deck) = self.decks.get_mut(d) {
                    deck.pos = (seconds * deck.ratio * deck.out_rate).clamp(0.0, deck.len);
                    deck.target = deck.pos;
                }
            }
            Command::Loop(d, on) => {
                if let Some(deck) = self.decks.get_mut(d) {
                    deck.looping = on;
                }
            }
        }
        None
    }

    pub fn state(&self, deck: usize) -> State {
        self.decks.get(deck).map(Deck::state).unwrap_or_default()
    }

    pub fn backing_state(&self) -> State {
        self.backing.state()
    }

    /// Fill one block of stereo output with the mix of both decks.
    /// Where the master is on its beat grid, in beats, and how fast it is playing. `None` if it is not keeping time.
    fn master_beat(&self, sync: Sync) -> Option<(f64, f64)> {
        let bpm = sync.bpm as f64;
        match sync.master {
            Master::Backing => {
                let track = self.backing.track.as_ref()?;
                self.backing.playing.then(|| ((self.backing.pos / track.sample_rate as f64 - sync.offset as f64) * bpm / 60.0, 1.0))
            }
            Master::Deck(i) => {
                let d = self.decks.get(i)?;
                let steady = d.playing && !d.scratching && d.run.is_none() && d.on_platter.is_none() && d.rate > 0.5 && d.rate < 2.0;
                steady.then(|| ((d.pos / (d.ratio * d.out_rate) - sync.offset as f64) * bpm / 60.0, d.rate))
            }
        }
    }

    /// Keep each running pattern in step with its master: match its tempo, and ease out any drift.
    fn hold_time(&mut self) {
        for d in 0..DECKS {
            let Some(sync) = self.decks[d].run.as_ref().filter(|r| r.wait <= 0.0).and_then(|r| r.sync) else { continue };
            if sync.master == Master::Deck(d) {
                continue;
            }
            let Some((beats, speed)) = self.master_beat(sync) else { continue };
            let out_rate = self.decks[d].out_rate;
            if let Some(run) = self.decks[d].run.as_mut() {
                run.beats_per_frame = sync.bpm as f64 * speed / 60.0 / out_rate;
                let mut late = beats.rem_euclid(1.0) - run.beat.rem_euclid(1.0);
                if late > 0.5 {
                    late -= 1.0;
                } else if late < -0.5 {
                    late += 1.0;
                }
                run.beat = (run.beat + late * 0.1).max(0.0);
            }
        }
    }

    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.hold_time();
        let n = left.len().min(right.len());
        let blend_target = self.blend_target();
        let k = self.k_fader;
        let [a, b] = &mut self.decks;
        for i in 0..n {
            for d in 0..DECKS {
                self.blend[d] += (blend_target[d] - self.blend[d]) * k;
                self.volume[d] += (self.volume_target[d] - self.volume[d]) * k;
            }
            let ga = self.blend[0] * self.volume[0];
            let gb = self.blend[1] * self.volume[1];
            let (al, ar) = a.tick();
            let (bl, br) = b.tick();
            // The backing deck does not pass through the crossfader.
            let (kl, kr) = self.backing.tick();
            left[i] = soft(al * ga + bl * gb + kl);
            right[i] = soft(ar * ga + br * gb + kr);
        }
    }
}

/// Leaves normal levels untouched and rounds off anything that would clip.
#[inline]
fn soft(x: f32) -> f32 {
    const KNEE: f32 = 0.8;
    let a = x.abs();
    if a <= KNEE {
        x
    } else {
        (KNEE + (1.0 - KNEE) * ((a - KNEE) / (1.0 - KNEE)).tanh()).copysign(x)
    }
}

#[inline]
fn at(buf: &[f32], i: isize) -> f32 {
    if i < 0 {
        0.0
    } else {
        buf.get(i as usize).copied().unwrap_or(0.0)
    }
}

/// Four-point cubic (Hermite) read at a fractional position.
/// Good enough for now; the finished engine needs band-limited
/// interpolation so fast spins do not alias.
#[inline]
fn hermite(buf: &[f32], pos: f64) -> f32 {
    let base = pos.floor();
    let t = (pos - base) as f32;
    let i = base as isize;
    let y0 = at(buf, i - 1);
    let y1 = at(buf, i);
    let y2 = at(buf, i + 1);
    let y3 = at(buf, i + 2);
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + y1
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    fn sine_track(seconds: f32, hz: f32) -> Track {
        let n = (seconds * RATE) as usize;
        let s: Vec<f32> = (0..n).map(|i| (i as f32 * hz * std::f32::consts::TAU / RATE).sin() * 0.7).collect();
        Track { left: s.clone(), right: s, sample_rate: RATE }
    }

    fn run(e: &mut Engine, seconds: f64) -> Vec<f32> {
        let mut out = Vec::new();
        let mut l = [0.0f32; 128];
        let mut r = [0.0f32; 128];
        let blocks = (seconds * RATE as f64 / 128.0).ceil() as usize;
        for _ in 0..blocks {
            e.process(&mut l, &mut r);
            out.extend_from_slice(&l);
        }
        out
    }

    fn peak(out: &[f32]) -> f32 {
        out.iter().fold(0.0, |m, s| m.max(s.abs()))
    }

    /// Deck 0 loaded, crossfader hard over to it.
    fn loaded() -> Engine {
        let mut e = Engine::new(RATE);
        e.apply(Command::Crossfader(0.0));
        e.apply(Command::Load(0, sine_track(4.0, 220.0)));
        e
    }

    #[test]
    fn silent_until_played() {
        let mut e = loaded();
        assert!(peak(&run(&mut e, 0.1)) < 1e-6);
    }

    #[test]
    fn plays_forward_at_normal_speed() {
        let mut e = loaded();
        e.apply(Command::Play(0, true));
        run(&mut e, 1.0);
        let s = e.state(0);
        assert!((s.rate - 1.0).abs() < 1e-3, "rate {}", s.rate);
        assert!(s.position > 0.9 && s.position < 1.0, "pos {}", s.position);
    }

    #[test]
    fn pitch_changes_speed() {
        let mut e = loaded();
        e.apply(Command::Pitch(0, 1.08));
        e.apply(Command::Play(0, true));
        run(&mut e, 1.0);
        assert!((e.state(0).rate - 1.08).abs() < 1e-3);
    }

    #[test]
    fn scratch_follows_the_hand_both_ways() {
        let mut e = loaded();
        e.apply(Command::Seek(0, 2.0));
        e.apply(Command::ScratchBegin(0));
        e.apply(Command::ScratchMove(0, 0.25));
        run(&mut e, 0.2);
        assert!((e.state(0).position - 2.25).abs() < 0.001, "fwd {}", e.state(0).position);
        e.apply(Command::ScratchMove(0, -0.5));
        let mid = run(&mut e, 0.01);
        assert!(e.state(0).rate < 0.0, "should be reversing");
        assert!(peak(&mid) > 0.01, "reverse should be audible");
        run(&mut e, 0.3);
        assert!((e.state(0).position - 1.75).abs() < 0.001, "back {}", e.state(0).position);
    }

    #[test]
    fn held_record_is_silent_and_release_resumes() {
        let mut e = loaded();
        e.apply(Command::Play(0, true));
        run(&mut e, 0.5);
        e.apply(Command::ScratchBegin(0));
        let held = run(&mut e, 0.3);
        assert!(peak(&held[held.len() - 1024..]) < 1e-3, "held record should be silent");
        e.apply(Command::ScratchEnd(0));
        run(&mut e, 0.5);
        assert!((e.state(0).rate - 1.0).abs() < 1e-2, "motor should take over");
    }

    #[test]
    fn output_never_jumps() {
        // A 220 Hz sine at up to 12x cannot change faster than this per sample.
        let limit = 0.7 * 220.0 * std::f32::consts::TAU / RATE * 12.0 * 1.5;
        let mut e = loaded();
        e.apply(Command::Seek(0, 2.0));
        e.apply(Command::Play(0, true));
        let mut out = run(&mut e, 0.2);
        e.apply(Command::ScratchBegin(0));
        for step in 0..40 {
            let d = if step % 8 < 4 { 0.03 } else { -0.035 };
            e.apply(Command::ScratchMove(0, d));
            // Slam the crossfader and flip its curve while scratching.
            e.apply(Command::Crossfader(if step % 3 == 0 { 1.0 } else { 0.0 }));
            e.apply(Command::CrossfaderCurve(if step % 5 == 0 { Curve::Cut } else { Curve::Smooth }));
            out.extend(run(&mut e, 0.016));
        }
        e.apply(Command::ScratchEnd(0));
        out.extend(run(&mut e, 0.3));
        assert!(out.iter().all(|s| s.is_finite()));
        let worst = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(worst < limit, "jump of {worst} exceeds {limit}");
    }

    #[test]
    fn stops_at_the_end_and_clamps_at_the_start() {
        let mut e = Engine::new(RATE);
        e.apply(Command::Load(0, sine_track(0.5, 220.0)));
        e.apply(Command::Play(0, true));
        run(&mut e, 1.0);
        assert!(!e.state(0).playing);
        e.apply(Command::ScratchBegin(0));
        e.apply(Command::ScratchMove(0, -5.0));
        run(&mut e, 1.0);
        assert!(e.state(0).position < 1e-6);
    }

    #[test]
    fn a_looping_deck_keeps_playing() {
        let mut e = Engine::new(RATE);
        e.apply(Command::Load(0, sine_track(0.5, 220.0)));
        e.apply(Command::Loop(0, true));
        e.apply(Command::Play(0, true));
        run(&mut e, 1.3);
        let s = e.state(0);
        assert!(s.playing && s.position < 0.5, "pos {}", s.position);
    }

    #[test]
    fn resamples_tracks_at_other_rates() {
        let n = 44_100;
        let s: Vec<f32> = (0..n).map(|i| (i as f32 * 0.03).sin()).collect();
        let mut e = Engine::new(RATE);
        e.apply(Command::Load(0, Track { left: s.clone(), right: s, sample_rate: 44_100.0 }));
        e.apply(Command::Play(0, true));
        run(&mut e, 0.5);
        let p = e.state(0).position;
        assert!(p > 0.4 && p < 0.5, "pos {p}");
    }

    #[test]
    fn decks_run_independently() {
        let mut e = Engine::new(RATE);
        e.apply(Command::Load(0, sine_track(4.0, 220.0)));
        e.apply(Command::Load(1, sine_track(4.0, 330.0)));
        e.apply(Command::Play(1, true));
        e.apply(Command::Pitch(1, 0.95));
        run(&mut e, 1.0);
        assert_eq!(e.state(0).position, 0.0);
        assert!((e.state(1).rate - 0.95).abs() < 1e-3);
        assert!(e.state(1).position > 0.85);
    }

    #[test]
    fn crossfader_and_volume_shape_the_mix() {
        let mut e = Engine::new(RATE);
        e.apply(Command::Load(0, sine_track(4.0, 220.0)));
        e.apply(Command::Load(1, sine_track(4.0, 330.0)));
        e.apply(Command::Play(1, true));
        let level = |e: &mut Engine| {
            run(e, 0.05);
            peak(&run(e, 0.05))
        };
        // Only deck 1 is playing, so the level is deck 1's share of the mix.
        e.apply(Command::Crossfader(1.0));
        let full = level(&mut e);
        assert!((full - 0.7).abs() < 0.02, "full {full}");
        e.apply(Command::Crossfader(0.0));
        assert!(level(&mut e) < 1e-4, "deck 1 should be cut");
        e.apply(Command::Crossfader(0.5));
        let half = level(&mut e);
        assert!((half - 0.7 * 0.5f32.sqrt()).abs() < 0.02, "smooth centre {half}");
        // The cut curve opens fully almost at once.
        e.apply(Command::CrossfaderCurve(Curve::Cut));
        e.apply(Command::Crossfader(0.1));
        assert!((level(&mut e) - full).abs() < 0.02, "cut curve should be open at 10%");
        e.apply(Command::Volume(1, 0.5));
        assert!((level(&mut e) - full * 0.5).abs() < 0.02, "volume should halve it");
    }

    #[test]
    fn a_pad_fires_as_a_one_shot_through_its_deck() {
        let mut e = Engine::new(RATE);
        e.apply(Command::Crossfader(0.0));
        e.apply(Command::PadLoad(0, 3, sine_track(0.2, 440.0)));
        assert!(peak(&run(&mut e, 0.05)) < 1e-6, "silent until fired");
        e.apply(Command::PadTrigger(0, 3));
        assert_eq!(e.state(0).pads_sounding, 0b1000);
        assert!(peak(&run(&mut e, 0.1)) > 0.5);
        // Fired again mid-sound, then left to finish.
        e.apply(Command::PadTrigger(0, 3));
        let out = run(&mut e, 0.3);
        assert_eq!(e.state(0).pads_sounding, 0);
        assert!(peak(&out[out.len() - 512..]) < 1e-4);
        // The crossfader cuts a deck's pads along with its record.
        e.apply(Command::Crossfader(1.0));
        run(&mut e, 0.05);
        e.apply(Command::PadTrigger(0, 3));
        assert!(peak(&run(&mut e, 0.3)) < 1e-4);
        // An empty pad does nothing.
        e.apply(Command::PadTrigger(0, 5));
        assert_eq!(e.state(0).pads_sounding, 0);
    }

    #[test]
    fn a_pad_can_take_the_records_place_on_the_platter() {
        let mut e = loaded();
        e.apply(Command::PadLoad(0, 1, sine_track(0.5, 330.0)));
        e.apply(Command::Play(0, true));
        run(&mut e, 1.0);
        let left_at = e.state(0).position;
        e.apply(Command::Platter(0, Some(1)));
        let s = e.state(0);
        assert_eq!(s.on_platter, Some(1));
        assert!((s.duration - 0.5).abs() < 1e-3 && s.position < 0.01);
        // It scratches like a record.
        e.apply(Command::ScratchBegin(0));
        e.apply(Command::ScratchMove(0, 0.3));
        run(&mut e, 0.2);
        assert!((e.state(0).position - 0.3).abs() < 0.002, "pos {}", e.state(0).position);
        e.apply(Command::ScratchEnd(0));
        // Left to play, it comes round again and the motor keeps running.
        run(&mut e, 1.2);
        assert!(e.state(0).playing && e.state(0).position < 0.5);
        // Back to the record, where it was left.
        e.apply(Command::Platter(0, None));
        let s = e.state(0);
        assert_eq!(s.on_platter, None);
        assert!((s.position - left_at).abs() < 0.01 && (s.duration - 4.0).abs() < 1e-3);
        // An empty pad cannot go on the platter.
        e.apply(Command::Platter(0, Some(6)));
        assert_eq!(e.state(0).on_platter, None);
    }

    #[test]
    fn swapping_the_platter_and_refiring_pads_never_jumps() {
        let limit = 0.7 * 440.0 * std::f32::consts::TAU / RATE * 3.0;
        let mut e = loaded();
        e.apply(Command::PadLoad(0, 0, sine_track(0.4, 330.0)));
        e.apply(Command::PadLoad(0, 1, sine_track(0.4, 440.0)));
        e.apply(Command::Volume(0, 0.5));
        e.apply(Command::Play(0, true));
        let mut out = run(&mut e, 0.2);
        for step in 0..24 {
            match step % 4 {
                0 => e.apply(Command::Platter(0, Some(0))),
                1 => e.apply(Command::PadTrigger(0, 1)),
                2 => e.apply(Command::Platter(0, None)),
                _ => e.apply(Command::PadTrigger(0, 1)),
            };
            out.extend(run(&mut e, 0.037));
        }
        let worst = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(worst < limit, "jump of {worst} exceeds {limit}");
    }

    #[test]
    fn the_backing_deck_plays_past_the_crossfader() {
        let mut e = Engine::new(RATE);
        e.apply(Command::BackingLoad(sine_track(0.5, 220.0)));
        assert!(peak(&run(&mut e, 0.05)) < 1e-6);
        e.apply(Command::BackingVolume(1.0));
        e.apply(Command::BackingPlay(true));
        for x in [0.0, 1.0] {
            e.apply(Command::Crossfader(x));
            run(&mut e, 0.05);
            assert!((peak(&run(&mut e, 0.05)) - 0.7).abs() < 0.02, "crossfader at {x}");
        }
        e.apply(Command::BackingVolume(0.5));
        run(&mut e, 0.05);
        assert!((peak(&run(&mut e, 0.05)) - 0.35).abs() < 0.02);
        // It loops by default, and stops at the end when told not to.
        run(&mut e, 1.0);
        assert!(e.backing_state().playing);
        e.apply(Command::BackingLoop(false));
        run(&mut e, 1.0);
        let s = e.backing_state();
        assert!(!s.playing && s.position == 0.0);
        e.apply(Command::BackingPlay(false));
        assert!(peak(&run(&mut e, 0.1)[2048..]) < 1e-4);
    }

    #[test]
    fn the_starter_pads_are_sane() {
        for i in 0..PADS {
            let t = pad_sample(i, RATE);
            let p = peak(&t.left);
            assert!(t.duration() > 0.05 && t.duration() < 2.5, "{} is {} s", PAD_NAMES[i], t.duration());
            assert!(p > 0.3 && p <= 1.0, "{} peaks at {p}", PAD_NAMES[i]);
            assert!(t.left.iter().all(|s| s.is_finite()));
            let end = t.left[t.left.len() - 1].abs();
            assert!(end < 0.02, "{} ends at {end}", PAD_NAMES[i]);
        }
    }

    #[test]
    fn the_pattern_library_is_well_formed() {
        for (i, entry) in LIBRARY.iter().enumerate() {
            let p = pattern(i);
            let keys = p.keys();
            assert!(p.key_count >= 2 && p.key_count < patterns::PATTERN_KEYS, "{}: {} keys", entry.name, p.key_count);
            assert!(p.cut_count < patterns::PATTERN_CUTS, "{}: {} cuts", entry.name, p.cut_count);
            assert!(p.beats >= 2.0 && p.beats <= 8.0 && (p.beats * 2.0).fract() == 0.0, "{}: {} beats", entry.name, p.beats);
            assert!(keys.windows(2).all(|w| w[1].beat >= w[0].beat), "{}: keys out of order", entry.name);
            assert!(keys.iter().all(|k| k.pos >= 0.0 && k.pos.is_finite()), "{}: record goes before its start", entry.name);
            assert!(keys[0].pos == 0.0 && keys[keys.len() - 1].pos.abs() < 1e-4, "{}: does not come home", entry.name);
            assert!((keys[keys.len() - 1].beat - p.beats).abs() < 1e-3 || keys[keys.len() - 1].beat <= p.beats, "{}", entry.name);
            assert!(p.cuts().iter().all(|c| c.0 >= 0.0 && c.1 <= p.beats + 1e-4 && c.1 > c.0), "{}: bad cut", entry.name);
            assert!(p.cuts().windows(2).all(|w| w[1].0 >= w[0].1 - 1e-4), "{}: cuts overlap", entry.name);
            // No stroke should need the record to move absurdly fast.
            let fastest = keys.windows(2).filter(|w| w[1].beat > w[0].beat).map(|w| ((w[1].pos - w[0].pos) / (w[1].beat - w[0].beat)).abs()).fold(0.0, f32::max);
            assert!(fastest < 4.0, "{}: stroke at {fastest}x", entry.name);
        }
        // A flare has its clicks inside each stroke and the fader open at every turn.
        for (index, clicks, strokes) in [(8, 1, 4), (9, 2, 4), (10, 3, 4), (12, 8, 2)] {
            let p = pattern(index);
            assert_eq!(p.cut_count, clicks * strokes, "{}", LIBRARY[index].name);
            let stroke = p.beats / strokes as f32;
            for turn in 0..=strokes {
                assert!(!p.closed(turn as f32 * stroke - 0.001) && !p.closed(turn as f32 * stroke + 0.001), "{}: closed at a turn", LIBRARY[index].name);
            }
        }
    }

    #[test]
    fn a_pattern_moves_the_record_and_works_the_fader() {
        let mut e = loaded();
        e.apply(Command::Seek(0, 1.0));
        // Forward scratch at 120 bpm: a quarter-second of sound, then a silent quarter-second pull back, twice.
        e.apply(Command::PatternPlay { deck: 0, pattern: pattern(1), bpm: 120.0, looping: false, sync: Some(Sync { master: Master::Backing, bpm: 120.0, offset: 0.0 }) });
        assert!(e.state(0).pattern);
        let heard = run(&mut e, 0.2);
        assert!(peak(&heard[2400..]) > 0.5, "forward stroke should be heard");
        assert!((e.state(0).rate - 1.0).abs() < 0.05, "forward stroke at normal speed, got {}", e.state(0).rate);
        run(&mut e, 0.1);
        let cut = run(&mut e, 0.15);
        assert!(e.state(0).rate < 0.0, "should be pulling back");
        assert!(peak(&cut[1024..]) < 1e-3, "pull back should be cut out");
        run(&mut e, 0.2);
        assert!((e.state(0).position - 1.14).abs() < 0.03, "second stroke under way at {}", e.state(0).position);
        run(&mut e, 1.2);
        let s = e.state(0);
        assert!(!s.pattern, "pattern should have ended");
        assert!((s.position - 1.0).abs() < 0.01, "record should be home, at {}", s.position);
        // With the pattern over the fader is open again and the deck plays normally.
        e.apply(Command::Play(0, true));
        run(&mut e, 0.2);
        assert!(peak(&run(&mut e, 0.1)) > 0.5);
    }

    #[test]
    fn a_pattern_fits_short_sounds_loops_and_yields_to_a_hand() {
        let mut e = Engine::new(RATE);
        e.apply(Command::Crossfader(0.0));
        // The transformer drags 1.5 beats (0.75 s at 120); the pad is only 0.3 s long.
        e.apply(Command::PadLoad(0, 0, sine_track(0.3, 330.0)));
        e.apply(Command::Platter(0, Some(0)));
        e.apply(Command::PatternPlay { deck: 0, pattern: pattern(7), bpm: 120.0, looping: true, sync: None });
        let mut furthest = 0.0f64;
        let mut out = Vec::new();
        for _ in 0..60 {
            out.extend(run(&mut e, 0.05));
            furthest = furthest.max(e.state(0).position);
        }
        assert!(furthest > 0.2 && furthest < 0.3, "should stay inside the sound, reached {furthest}");
        assert!(e.state(0).pattern, "a looping pattern keeps going");
        assert!(out.iter().all(|s| s.is_finite()));
        let worst = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(worst < 0.12, "fader clicks should not click the speaker: {worst}");
        e.apply(Command::ScratchBegin(0));
        assert!(!e.state(0).pattern, "a hand takes over");
        e.apply(Command::ScratchEnd(0));
        e.apply(Command::PatternPlay { deck: 0, pattern: pattern(0), bpm: 120.0, looping: true, sync: None });
        e.apply(Command::PatternStop(0));
        assert!(!e.state(0).pattern);
    }

    #[test]
    fn techniques_can_be_put_in_a_sequence() {
        // Two babies and one 3-click flare.
        let (p, fitted) = sequence(&[(0, 2), (10, 1)]);
        assert_eq!(fitted, 3);
        assert_eq!(p.beats, 2.0);
        assert_eq!(p.cut_count, 6);
        assert!(!p.closed(0.5) && p.position(0.25) > 0.2 && p.position(1.0).abs() < 1e-4);
        // Far too long: cut off at a whole figure, never overflowing.
        let (long, fitted) = sequence(&[(12, 4); 8]);
        assert!(fitted > 4 && fitted < 32, "fitted {fitted}");
        assert_eq!(long.beats, fitted as f32 * 2.0);
        assert_eq!(long.cut_count, fitted * 16);
        let (empty, fitted) = sequence(&[]);
        assert!(fitted == 0 && empty.beats == 0.0);
        let mut e = loaded();
        e.apply(Command::PatternPlay { deck: 0, pattern: empty, bpm: 120.0, looping: true, sync: None });
        assert!(!e.state(0).pattern, "an empty sequence does nothing");
    }

    #[test]
    fn changing_pattern_mid_scratch_keeps_its_place() {
        let mut e = loaded();
        e.apply(Command::Seek(0, 1.0));
        e.apply(Command::PatternPlay { deck: 0, pattern: pattern(0), bpm: 120.0, looping: true, sync: None });
        let mut out = run(&mut e, 0.1);
        assert!(e.state(0).position > 1.02);
        e.apply(Command::PatternPlay { deck: 0, pattern: pattern(1), bpm: 120.0, looping: false, sync: None });
        out.extend(run(&mut e, 0.2));
        assert!((e.state(0).rate - 1.0).abs() < 0.05, "the new pattern should be playing, rate {}", e.state(0).rate);
        out.extend(run(&mut e, 1.2));
        assert!(!e.state(0).pattern);
        assert!((e.state(0).position - 1.0).abs() < 0.01, "home is where the first pattern began, got {}", e.state(0).position);
        let worst = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(worst < 0.12, "no click on the change: {worst}");
    }

    #[test]
    fn tempo_is_found_from_the_sound() {
        let (bpm, offset) = detect_tempo(&demo_track(RATE)).expect("the practice beat has a tempo");
        assert!((bpm - 92.0).abs() < 0.3, "practice beat is 92, found {bpm}");
        let beat = 60.0 / 92.0;
        let off = offset.rem_euclid(beat);
        assert!(off < 0.03 || off > beat - 0.03, "beats start at zero, found {offset}");
        assert!(detect_tempo(&sine_track(6.0, 220.0)).is_none(), "a steady tone has no beat");
        assert!(detect_tempo(&sine_track(1.0, 220.0)).is_none());
        // A beat that starts late: the offset lets a pattern wait for the right moment.
        let mut e = loaded();
        e.apply(Command::BackingLoad(sine_track(4.0, 110.0)));
        e.apply(Command::BackingVolume(0.0));
        e.apply(Command::BackingPlay(true));
        run(&mut e, 0.25);
        e.apply(Command::PatternPlay { deck: 0, pattern: pattern(1), bpm: 120.0, looping: false, sync: Some(Sync { master: Master::Backing, bpm: 120.0, offset: 0.4 }) });
        run(&mut e, 0.1);
        assert!(e.state(0).position < 0.001, "the beat is at 0.4 s, not yet");
        run(&mut e, 0.2);
        assert!(e.state(0).position > 0.05, "started on the offset beat");
    }

    #[test]
    fn a_pattern_stays_locked_to_the_master_deck() {
        let mut e = Engine::new(RATE);
        e.apply(Command::Load(0, demo_track(RATE)));
        e.apply(Command::Loop(0, true));
        e.apply(Command::Load(1, sine_track(8.0, 330.0)));
        e.apply(Command::Pitch(0, 1.05));
        e.apply(Command::Play(0, true));
        run(&mut e, 0.83);
        let sync = Some(Sync { master: Master::Deck(0), bpm: 92.0, offset: 0.0 });
        // The hand-set tempo is wrong on purpose: the master's is the one that counts.
        e.apply(Command::PatternPlay { deck: 1, pattern: pattern(0), bpm: 140.0, looping: true, sync });
        let apart = |e: &Engine| {
            let master = (e.state(0).position * 92.0 / 60.0).rem_euclid(1.0);
            let pattern = (e.state(1).pattern_progress as f64 * 2.0).rem_euclid(1.0);
            let d = (master - pattern).abs();
            d.min(1.0 - d)
        };
        for second in 0..14 {
            for _ in 0..100 {
                let (mut l, mut r) = ([0.0f32; 480], [0.0f32; 480]);
                e.process(&mut l, &mut r);
            }
            assert!(e.state(1).pattern);
            assert!(apart(&e) < 0.03, "{} of a beat apart after {second} s", apart(&e));
        }
        // Speed the master up mid-scratch: the pattern goes with it.
        e.apply(Command::Pitch(0, 0.94));
        for _ in 0..400 {
            let (mut l, mut r) = ([0.0f32; 480], [0.0f32; 480]);
            e.process(&mut l, &mut r);
        }
        assert!(apart(&e) < 0.03, "{} of a beat apart after a pitch change", apart(&e));
        // A sequence that is not a whole number of beats is rested out to the next beat.
        assert_eq!(sequence(&[(0, 3)]).0.beats, 2.0);
    }

    #[test]
    fn sync_lines_one_decks_beats_up_with_anothers() {
        let mut e = Engine::new(RATE);
        for d in 0..2 {
            e.apply(Command::Load(d, demo_track(RATE)));
            e.apply(Command::Loop(d, true));
        }
        e.apply(Command::Pitch(0, 1.03));
        e.apply(Command::Play(0, true));
        run(&mut e, 0.4);
        e.apply(Command::Play(1, true));
        let mut out = run(&mut e, 1.37);
        let apart = |e: &Engine| {
            let d = ((e.state(0).position - e.state(1).position) * 92.0 / 60.0).rem_euclid(1.0);
            d.min(1.0 - d)
        };
        assert!(apart(&e) > 0.05, "they start out of step");
        e.apply(Command::Pitch(1, 1.03));
        e.apply(Command::Align { deck: 1, bpm: 92.0, offset: 0.0, sync: Sync { master: Master::Deck(0), bpm: 92.0, offset: 0.0 } });
        out.extend(run(&mut e, 0.05));
        assert!(apart(&e) < 0.005, "in step at once: {}", apart(&e));
        out.extend(run(&mut e, 12.0));
        assert!(apart(&e) < 0.005, "and still in step later: {}", apart(&e));
        assert!((e.state(1).rate - 1.03).abs() < 1e-3);
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn a_pattern_can_wait_for_the_backing_decks_beat() {
        let mut e = loaded();
        e.apply(Command::BackingLoad(sine_track(4.0, 110.0)));
        e.apply(Command::BackingVolume(0.0));
        e.apply(Command::BackingPlay(true));
        run(&mut e, 0.25); // a quarter of a second in: half a beat at 120 bpm
        e.apply(Command::PatternPlay { deck: 0, pattern: pattern(1), bpm: 120.0, looping: false, sync: Some(Sync { master: Master::Backing, bpm: 120.0, offset: 0.0 }) });
        run(&mut e, 0.15);
        assert!(e.state(0).pattern && e.state(0).position < 0.001, "should still be waiting");
        run(&mut e, 0.3);
        assert!(e.state(0).position > 0.1, "should have started on the beat");
    }

    #[test]
    fn loud_mixes_are_rounded_not_clipped() {
        assert_eq!(soft(0.5), 0.5);
        assert!(soft(3.0) <= 1.0 && soft(3.0) > 0.95);
        assert!(soft(-3.0) >= -1.0);
        assert!(soft(0.9) < 0.9 && soft(0.9) > 0.8);
    }

    #[test]
    fn practice_records_are_sane() {
        for t in [demo_track(RATE), scratch_track(RATE)] {
            assert!(t.duration() > 4.0);
            let p = peak(&t.left);
            assert!(p > 0.3 && p <= 1.0, "peak {p}");
        }
    }
}
