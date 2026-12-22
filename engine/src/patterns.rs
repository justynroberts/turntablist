//! Programmed scratch patterns.
//!
//! A scratch is two hands: one moves the record, the other works the fader.
//! A pattern stores both against musical time, with no sound in it, so the
//! same pattern can be played on any record or pad.
//!
//! Time is in beats. Record position is in beats of audio from where the
//! pattern started: a slope of 1 plays the sound at normal speed, so patterns
//! keep their character at any tempo. The fader is a list of "cuts", the
//! stretches of time it is closed.
//!
//! A pattern is a fixed-size value with no heap memory, so it can be handed
//! to the audio thread and dropped there.

pub const PATTERN_KEYS: usize = 256;
pub const PATTERN_CUTS: usize = 256;

/// A point the record hand passes through.
#[derive(Clone, Copy, Default, Debug)]
pub struct Key {
    pub beat: f32,
    pub pos: f32,
    /// Ease into and out of this move, as a hand does, or move at a steady speed.
    pub smooth: bool,
}

#[derive(Clone, Copy)]
pub struct Pattern {
    pub keys: [Key; PATTERN_KEYS],
    pub key_count: usize,
    /// Stretches of time, in beats, when the fader is closed.
    pub cuts: [(f32, f32); PATTERN_CUTS],
    pub cut_count: usize,
    /// Length in beats.
    pub beats: f32,
}

impl Pattern {
    pub fn keys(&self) -> &[Key] {
        &self.keys[..self.key_count]
    }

    pub fn cuts(&self) -> &[(f32, f32)] {
        &self.cuts[..self.cut_count]
    }

    /// The furthest the record travels from where it started.
    pub fn reach(&self) -> f32 {
        self.keys().iter().fold(0.0, |m, k| m.max(k.pos))
    }

    /// Where the record is at a moment in the pattern.
    pub fn position(&self, beat: f32) -> f32 {
        let keys = self.keys();
        let Some(next) = keys.iter().position(|k| k.beat > beat) else {
            return keys.last().map_or(0.0, |k| k.pos);
        };
        if next == 0 {
            return keys[0].pos;
        }
        let (a, b) = (keys[next - 1], keys[next]);
        let mut f = (beat - a.beat) / (b.beat - a.beat).max(1e-6);
        if b.smooth {
            f = 0.5 - 0.5 * (f * std::f32::consts::PI).cos();
        }
        a.pos + (b.pos - a.pos) * f
    }

    /// Whether the fader is closed at a moment in the pattern.
    pub fn closed(&self, beat: f32) -> bool {
        self.cuts().iter().any(|c| beat >= c.0 && beat < c.1)
    }
}

/// Builds a pattern one hand movement at a time.
#[derive(Clone, Copy)]
struct Draft {
    pattern: Pattern,
    beat: f32,
    pos: f32,
}

impl Draft {
    fn new() -> Self {
        let mut pattern = Pattern {
            keys: [Key::default(); PATTERN_KEYS],
            key_count: 1,
            cuts: [(0.0, 0.0); PATTERN_CUTS],
            cut_count: 0,
            beats: 0.0,
        };
        pattern.keys[0] = Key { beat: 0.0, pos: 0.0, smooth: false };
        Draft { pattern, beat: 0.0, pos: 0.0 }
    }

    fn key(&mut self, smooth: bool) {
        if self.pattern.key_count < PATTERN_KEYS {
            self.pattern.keys[self.pattern.key_count] = Key { beat: self.beat, pos: self.pos, smooth };
            self.pattern.key_count += 1;
        }
    }

    /// Move the record by `by` beats of audio over `beats`, easing like a hand.
    fn hand(&mut self, by: f32, beats: f32) -> &mut Self {
        self.beat += beats;
        self.pos = (self.pos + by).max(0.0);
        self.key(true);
        self
    }

    /// Move the record at a steady speed, as when it is let go or dragged evenly.
    fn steady(&mut self, by: f32, beats: f32) -> &mut Self {
        self.beat += beats;
        self.pos = (self.pos + by).max(0.0);
        self.key(false);
        self
    }

    fn hold(&mut self, beats: f32) -> &mut Self {
        self.steady(0.0, beats)
    }

    /// Close the fader from `from` to `to`, counted back from now: `cut(0.5, 0.0)`
    /// closes it for the half beat just drawn.
    fn cut(&mut self, from: f32, to: f32) -> &mut Self {
        let (a, b) = (self.beat - from, self.beat - to);
        if b > a && self.pattern.cut_count < PATTERN_CUTS {
            self.pattern.cuts[self.pattern.cut_count] = (a.max(0.0), b);
            self.pattern.cut_count += 1;
        }
        self
    }

    /// Put `clicks` evenly spaced fader clicks inside the stroke just drawn,
    /// which lasted `beats`. Each click closes the fader for `width` of its slot.
    /// The fader is open at both ends of the stroke, which is what makes a flare.
    fn clicks(&mut self, clicks: usize, beats: f32, width: f32) -> &mut Self {
        let slot = beats / (clicks + 1) as f32;
        for i in 1..=clicks {
            let centre = beats - slot * i as f32;
            self.cut(centre + slot * width / 2.0, centre - slot * width / 2.0);
        }
        self
    }

    fn done(&mut self) -> Pattern {
        // Come back to the start, so a pattern can be looped.
        if self.pos.abs() > 1e-4 {
            self.pos = 0.0;
            self.key(true);
        }
        // Thirds and the like leave crumbs; a pattern is a whole number of sixteenths long.
        let snapped = (self.beat * 4.0).round() / 4.0;
        if (snapped - self.beat).abs() < 1e-3 {
            self.beat = snapped;
        }
        self.pattern.beats = self.beat;
        // Keep the cuts in time order and inside the pattern.
        let n = self.pattern.cut_count;
        let cuts = &mut self.pattern.cuts[..n];
        cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
        for c in cuts.iter_mut() {
            c.1 = c.1.min(self.beat);
        }
        self.pattern
    }
}

// ---------- the techniques, each one stroke or figure long ----------

/// Baby: the record goes forward and back with the fader left open.
fn baby(d: &mut Draft, beats: f32) {
    d.hand(beats / 2.0, beats / 2.0).hand(-beats / 2.0, beats / 2.0);
}

/// Forward: the sound plays forward at normal speed, and the pull back is cut out.
fn forward(d: &mut Draft, beats: f32) {
    d.steady(beats / 2.0, beats / 2.0).hand(-beats / 2.0, beats / 2.0).cut(beats / 2.0, 0.0);
}

/// Backward: the push forward is cut out, and only the pull back is heard.
fn backward(d: &mut Draft, beats: f32) {
    d.hand(beats / 2.0, beats / 2.0).cut(beats / 2.0, 0.0).hand(-beats / 2.0, beats / 2.0);
}

/// Tear: the forward push is broken in two by a pause, then one pull back. Three sounds, no fader.
fn tear(d: &mut Draft, beats: f32) {
    let third = beats / 3.0;
    d.hand(third * 0.55, third * 0.8).hold(third * 0.2).hand(third * 0.55, third * 0.8).hold(third * 0.2).hand(-third * 1.1, third);
}

/// Chirp: the fader closes as the record is pushed and opens as it is pulled,
/// so the turn-around is hidden and each stroke gives one short, bird-like note.
fn chirp(d: &mut Draft, beats: f32) {
    let half = beats / 2.0;
    d.hand(half * 0.9, half).hand(-half * 0.9, half);
    d.cut(half + half * 0.38, half - half * 0.38);
}

/// Stab: a short, hard push with the fader flicked open and shut. One sharp hit.
fn stab(d: &mut Draft, beats: f32) {
    let hit = (beats * 0.28).min(0.14);
    d.steady(hit * 1.7, hit).hand(-hit * 1.7, beats - hit).cut(beats - hit, 0.0);
}

/// Scribble: a tense, tiny back-and-forth, far faster than a baby.
fn scribble(d: &mut Draft, beats: f32) {
    let moves = (beats * 8.0).round().max(2.0) as usize;
    let each = beats / moves as f32;
    for i in 0..moves {
        d.hand(if i % 2 == 0 { each * 0.7 } else { -each * 0.7 }, each);
    }
}

/// Transformer: one slow drag forward and back, with the fader tapped open in rhythm.
fn transformer(d: &mut Draft, beats: f32, taps_per_beat: f32) {
    let half = beats / 2.0;
    for direction in [1.0, -1.0] {
        d.hand(direction * half * 0.75, half);
        let taps = (half * taps_per_beat).round().max(1.0) as usize;
        let slot = half / taps as f32;
        // The fader rests closed: each tap opens it for just over half a slot.
        for i in 0..taps {
            let start = half - slot * i as f32;
            d.cut(start - slot * 0.58, start - slot);
        }
    }
}

/// A flare stroke pair, also called an orbit: forward then back, each with the
/// same number of clicks. The fader is open at the turn, so a flare with
/// n clicks gives n + 1 sounds in each direction.
fn flare(d: &mut Draft, beats: f32, clicks: usize) {
    let half = beats / 2.0;
    let width = if clicks > 4 { 0.42 } else { 0.34 };
    d.hand(half * 0.85, half).clicks(clicks, half, width);
    d.hand(-half * 0.85, half).clicks(clicks, half, width);
}

/// A burst of clicks crowded into the front of each stroke.
fn burst(d: &mut Draft, beats: f32, clicks: usize, share: f32) {
    let half = beats / 2.0;
    for direction in [1.0, -1.0] {
        d.hand(direction * half * 0.85, half);
        let slot = half * share / clicks as f32;
        for i in 0..clicks {
            let start = half - slot * (i as f32 + 0.5);
            d.cut(start, start - slot * 0.5);
        }
    }
}

/// Crab: four fingers rattle the fader at the front of each stroke.
fn crab(d: &mut Draft, beats: f32) {
    burst(d, beats, 4, 0.45);
}

/// Twiddle: the same idea with two fingers.
fn twiddle(d: &mut Draft, beats: f32) {
    burst(d, beats, 2, 0.3);
}

/// Drag: a slow, heavy push and pull that bends the sound down.
fn drag(d: &mut Draft, beats: f32) {
    d.hand(beats * 0.3, beats / 2.0).hand(-beats * 0.3, beats / 2.0);
}

/// Reverse tear: one push, then the pull back broken in two.
fn reverse_tear(d: &mut Draft, beats: f32) {
    let third = beats / 3.0;
    d.hand(third * 1.1, third).hand(-third * 0.55, third * 0.8).hold(third * 0.2).hand(-third * 0.55, third * 0.8).hold(third * 0.2);
}

/// Clover tear: the push in two and the pull in two. Four sounds, no fader.
fn clover(d: &mut Draft, beats: f32) {
    let quarter = beats / 4.0;
    for direction in [1.0, 1.0, -1.0, -1.0] {
        d.hand(direction * quarter * 0.6, quarter * 0.8).hold(quarter * 0.2);
    }
}

/// Tip: a tiny tap at the very front of the sound, then a rest.
fn tip(d: &mut Draft, beats: f32) {
    let tap = (beats * 0.3).min(0.12);
    d.hand(tap * 0.9, tap).hand(-tap * 0.9, tap).hold(beats - tap * 2.0);
}

/// Delayed flare: a flare that starts with the fader closed, so it comes in late.
fn delayed_flare(d: &mut Draft, beats: f32, clicks: usize) {
    flare(d, beats, clicks);
    let slot = beats / 2.0 / (clicks + 1) as f32;
    d.cut(beats, beats - slot * 0.5);
}

/// Laser: the record is thrown forward far faster than it plays, for a zip.
fn laser(d: &mut Draft, beats: f32) {
    let zip = (beats * 0.2).min(0.12);
    d.steady(zip * 3.4, zip).hand(-zip * 3.4, beats - zip).cut(beats - zip, 0.0);
}

/// Release: let the record play, as a breath between figures.
fn release(d: &mut Draft, beats: f32) {
    d.steady(beats, beats);
}

pub struct Entry {
    pub name: &'static str,
    pub about: &'static str,
    pub combo: bool,
}

/// The first `TECHNIQUES` entries of the library are single techniques, which can be put in a sequence.
pub const TECHNIQUES: usize = 20;

pub const LIBRARY: [Entry; 26] = [
    Entry { name: "Baby", about: "Forward and back, fader open. The first scratch everyone learns.", combo: false },
    Entry { name: "Forward", about: "The sound plays forward; the pull back is cut out.", combo: false },
    Entry { name: "Backward", about: "The push is cut out; only the pull back is heard.", combo: false },
    Entry { name: "Tear", about: "The push is broken in two by a pause. Three sounds, no fader.", combo: false },
    Entry { name: "Chirp", about: "The fader hides the turn-around, leaving short bird-like notes.", combo: false },
    Entry { name: "Stab", about: "A short, hard push with the fader flicked open and shut.", combo: false },
    Entry { name: "Scribble", about: "A tense, tiny back-and-forth, eight moves to the beat.", combo: false },
    Entry { name: "Transformer", about: "A slow drag with the fader tapped open in sixteenths.", combo: false },
    Entry { name: "1-click flare", about: "One click in each stroke: four sounds per orbit.", combo: false },
    Entry { name: "2-click flare", about: "Two clicks in each stroke: six sounds per orbit.", combo: false },
    Entry { name: "3-click flare", about: "Three clicks in each stroke: eight sounds per orbit.", combo: false },
    Entry { name: "Crab", about: "Four fingers rattle the fader at the front of each stroke.", combo: false },
    Entry { name: "8-click flare", about: "Eight clicks in each stroke: eighteen sounds per orbit. Not for human hands.", combo: false },
    Entry { name: "Drag", about: "A slow, heavy push and pull that bends the sound down.", combo: false },
    Entry { name: "Reverse tear", about: "One push, then the pull back broken in two.", combo: false },
    Entry { name: "Clover tear", about: "The push in two and the pull in two. Four sounds, no fader.", combo: false },
    Entry { name: "Tip", about: "A tiny tap at the very front of the sound, then a rest.", combo: false },
    Entry { name: "Twiddle", about: "Two fingers click the fader at the front of each stroke.", combo: false },
    Entry { name: "Delayed flare", about: "A 2-click flare that starts with the fader closed.", combo: false },
    Entry { name: "Laser", about: "The record thrown forward much faster than it plays, for a zip.", combo: false },
    Entry { name: "Combo: warm-up", about: "Babies, a tear, then stabs to finish the bar.", combo: true },
    Entry { name: "Combo: chirp flare", about: "Two chirps answered by a 2-click orbit.", combo: true },
    Entry { name: "Combo: build", about: "Transformer into crabs into an 8-click flare.", combo: true },
    Entry { name: "Combo: call and answer", about: "Forwards, scribble, flare, then the sound let go.", combo: true },
    Entry { name: "Combo: tears and tips", about: "Clover tear, tips, a reverse tear, then a 3-click orbit.", combo: true },
    Entry { name: "Combo: lasers", about: "Lasers and twiddles traded bar for bar, ending on a drag.", combo: true },
];

/// How long one figure of each technique is, in beats.
const FIGURE_BEATS: [f32; TECHNIQUES] = [0.5, 1.0, 1.0, 1.0, 0.5, 0.5, 1.0, 2.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 1.0, 1.0, 0.5, 1.0, 1.0, 0.5];

/// Draw one figure of a technique. Every figure brings the record back to where it began.
fn figure(d: &mut Draft, technique: usize) {
    let beats = FIGURE_BEATS[technique % TECHNIQUES];
    match technique % TECHNIQUES {
        0 => baby(d, beats),
        1 => forward(d, beats),
        2 => backward(d, beats),
        3 => tear(d, beats),
        4 => chirp(d, beats),
        5 => stab(d, beats),
        6 => scribble(d, beats),
        7 => transformer(d, beats, 4.0),
        8 => flare(d, beats, 1),
        9 => flare(d, beats, 2),
        10 => flare(d, beats, 3),
        11 => crab(d, beats),
        12 => flare(d, beats, 8),
        13 => drag(d, beats),
        14 => reverse_tear(d, beats),
        15 => clover(d, beats),
        16 => tip(d, beats),
        17 => twiddle(d, beats),
        18 => delayed_flare(d, beats, 2),
        _ => laser(d, beats),
    }
}

/// Build a pattern from steps of (technique, how many times). Returns the pattern
/// and how many figures fitted; a very long sequence is cut off at a whole figure.
pub fn sequence(steps: &[(usize, usize)]) -> (Pattern, usize) {
    let mut d = Draft::new();
    let mut fitted = 0;
    'steps: for &(technique, times) in steps {
        for _ in 0..times {
            let before = d;
            figure(&mut d, technique);
            if d.pattern.key_count > PATTERN_KEYS - 2 || d.pattern.cut_count > PATTERN_CUTS - 1 {
                d = before;
                break 'steps;
            }
            fitted += 1;
        }
    }
    // Rest out the last beat, so a repeating sequence always comes round on the beat.
    let over = d.beat.fract();
    if fitted > 0 && over > 1e-3 && over < 1.0 - 1e-3 {
        d.hold(1.0 - over);
    }
    (d.done(), fitted)
}

/// Build pattern number `index` of the library.
pub fn pattern(index: usize) -> Pattern {
    let mut d = Draft::new();
    let index = index % LIBRARY.len();
    match index {
        7 => transformer(&mut d, 4.0, 4.0),
        i if i < TECHNIQUES => {
            // Enough figures to fill two beats.
            let times = (2.0 / FIGURE_BEATS[i]).round().max(1.0) as usize;
            (0..times).for_each(|_| figure(&mut d, i));
        }
        20 => {
            (0..4).for_each(|_| baby(&mut d, 0.5));
            tear(&mut d, 1.0);
            (0..2).for_each(|_| stab(&mut d, 0.5));
        }
        21 => {
            for _ in 0..2 {
                (0..2).for_each(|_| chirp(&mut d, 0.5));
                flare(&mut d, 1.0, 2);
            }
        }
        22 => {
            transformer(&mut d, 2.0, 4.0);
            (0..2).for_each(|_| crab(&mut d, 1.0));
            transformer(&mut d, 2.0, 8.0);
            flare(&mut d, 2.0, 8);
        }
        23 => {
            (0..2).for_each(|_| forward(&mut d, 0.5));
            scribble(&mut d, 1.0);
            flare(&mut d, 1.0, 1);
            release(&mut d, 0.5);
            d.hand(-0.5, 0.5).cut(0.5, 0.0);
        }
        24 => {
            clover(&mut d, 1.0);
            (0..2).for_each(|_| tip(&mut d, 0.5));
            reverse_tear(&mut d, 1.0);
            flare(&mut d, 1.0, 3);
        }
        _ => {
            for _ in 0..2 {
                (0..2).for_each(|_| laser(&mut d, 0.5));
                twiddle(&mut d, 1.0);
            }
            (0..2).for_each(|_| laser(&mut d, 0.5));
            drag(&mut d, 1.0);
        }
    }
    d.done()
}
