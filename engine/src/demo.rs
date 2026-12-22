//! A synthesised practice record, so both shells have something to scratch
//! without any audio file: a drum pattern with a vowel-like stab on top.

use crate::Track;
use std::f32::consts::TAU;

const BPM: f32 = 92.0;
const BARS: usize = 4;
const STEPS: usize = 16;

const KICK: [bool; STEPS] = [
    true, false, false, false, false, false, false, false, true, false, true, false, false, false,
    false, false,
];
const SNARE: [bool; STEPS] = [
    false, false, false, false, true, false, false, false, false, false, false, false, true, false,
    false, false,
];
const HAT: [bool; STEPS] = [
    true, false, true, false, true, false, true, false, true, false, true, false, true, false, true,
    true,
];
/// Length of the vowel stab starting on a step, in steps (0 = none).
const VOX: [u8; STEPS] = [5, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 3, 0];

struct Resonator {
    b0: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Resonator {
    fn new(hz: f32, q: f32, rate: f32) -> Self {
        let w = TAU * hz / rate;
        let alpha = w.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Resonator {
            b0: alpha / a0,
            a1: -2.0 * w.cos() / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }
    fn run(&mut self, x: f32) -> f32 {
        let y = self.b0 * (x - self.x2) - self.a1 * self.y1 - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// Seconds since the most recent hit of a pattern within this bar.
fn since(pattern: &[bool; STEPS], step: usize, in_bar: f32, step_len: f32) -> Option<f32> {
    (0..=step)
        .rev()
        .find(|s| pattern[*s])
        .map(|s| in_bar - s as f32 * step_len)
}

pub fn demo_track(rate: f32) -> Track {
    let step_len = 60.0 / BPM / 4.0;
    let bar_len = step_len * STEPS as f32;
    let frames = (bar_len * BARS as f32 * rate) as usize;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);

    let mut seed: u32 = 0x2545_f491;
    let mut noise = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / 8_388_608.0 - 1.0
    };
    let mut prev_noise = 0.0f32;
    let mut f1 = Resonator::new(730.0, 9.0, rate);
    let mut f2 = Resonator::new(1090.0, 11.0, rate);
    let mut f3 = Resonator::new(2440.0, 12.0, rate);

    for n in 0..frames {
        let t = n as f32 / rate;
        let in_bar = t % bar_len;
        let step = ((in_bar / step_len) as usize).min(STEPS - 1);
        let nz = noise();
        let hp = nz - prev_noise;
        prev_noise = nz;

        let mut mono = 0.0f32;
        let mut side = 0.0f32;

        if let Some(dt) = since(&KICK, step, in_bar, step_len) {
            let phase = TAU * (48.0 * dt + 95.0 / 28.0 * (1.0 - (-28.0 * dt).exp()));
            mono += phase.sin() * (-6.5 * dt).exp() * 0.9;
        }
        if let Some(dt) = since(&SNARE, step, in_bar, step_len) {
            mono += nz * (-17.0 * dt).exp() * 0.42;
            mono += (TAU * 188.0 * dt).sin() * (-24.0 * dt).exp() * 0.3;
        }
        if let Some(dt) = since(&HAT, step, in_bar, step_len) {
            side += hp * (-70.0 * dt).exp() * 0.12;
        }

        // Vowel stab: a sawtooth pushed through three formant resonators.
        let mut source = 0.0f32;
        for s in (0..=step).rev() {
            if VOX[s] > 0 {
                let dt = in_bar - s as f32 * step_len;
                let hold = VOX[s] as f32 * step_len;
                if dt < hold + 0.12 {
                    let hz = 146.0 * (1.0 + 0.012 * (TAU * 5.5 * dt).sin());
                    let saw = 2.0 * ((dt * hz) % 1.0) - 1.0;
                    let attack = (dt / 0.012).min(1.0);
                    let release = if dt > hold { (-(dt - hold) * 30.0).exp() } else { 1.0 };
                    source = saw * attack * release;
                }
                break;
            }
        }
        let vowel = f1.run(source) * 1.0 + f2.run(source) * 0.7 + f3.run(source) * 0.35;
        mono += vowel * 0.9;

        left.push((mono - side).tanh() * 0.9);
        right.push((mono + side).tanh() * 0.9);
    }

    Track { left, right, sample_rate: rate }
}

/// A second practice record with things worth scratching: held vowels and
/// short stabs, each starting cleanly so a cut lands on the front of a sound.
pub fn scratch_track(rate: f32) -> Track {
    const AH: [f32; 3] = [730.0, 1090.0, 2440.0];
    const EH: [f32; 3] = [530.0, 1840.0, 2480.0];
    const OH: [f32; 3] = [570.0, 840.0, 2410.0];
    const EE: [f32; 3] = [270.0, 2290.0, 3010.0];
    // start, length, pitch at start, pitch at end, vowel, breathy attack
    let cues: [(f32, f32, f32, f32, [f32; 3], bool); 5] = [
        (0.15, 1.5, 150.0, 138.0, AH, false),
        (2.0, 0.45, 196.0, 196.0, EH, true),
        (2.75, 1.1, 130.0, 98.0, OH, false),
        (4.2, 0.35, 220.0, 247.0, EE, true),
        (4.85, 1.6, 146.0, 110.0, AH, false),
    ];
    let frames = (6.8 * rate) as usize;
    let mut out = Vec::with_capacity(frames);
    let mut seed: u32 = 0x9e37_79b9;
    let mut current = usize::MAX;
    let mut phase = 0.0f32;
    let mut bank = [Resonator::new(AH[0], 9.0, rate), Resonator::new(AH[1], 11.0, rate), Resonator::new(AH[2], 12.0, rate)];

    for n in 0..frames {
        let t = n as f32 / rate;
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = (seed >> 8) as f32 / 8_388_608.0 - 1.0;
        let mut source = 0.0f32;
        let mut breath = 0.0f32;
        if let Some((i, cue)) = cues.iter().enumerate().find(|(_, c)| t >= c.0 && t < c.0 + c.1 + 0.12) {
            if i != current {
                current = i;
                phase = 0.0;
                bank = [Resonator::new(cue.4[0], 9.0, rate), Resonator::new(cue.4[1], 11.0, rate), Resonator::new(cue.4[2], 12.0, rate)];
            }
            let dt = t - cue.0;
            let along = (dt / cue.1).min(1.0);
            let hz = (cue.2 + (cue.3 - cue.2) * along) * (1.0 + 0.01 * (TAU * 5.2 * dt).sin());
            phase = (phase + hz / rate) % 1.0;
            let attack = (dt / 0.008).min(1.0);
            let release = if dt > cue.1 { (-(dt - cue.1) * 32.0).exp() } else { 1.0 };
            source = (2.0 * phase - 1.0) * attack * release;
            if cue.5 {
                breath = noise * (-dt * 45.0).exp() * 0.35;
            }
        }
        let vowel = bank[0].run(source) + bank[1].run(source) * 0.7 + bank[2].run(source) * 0.35;
        out.push((vowel * 3.2 + breath).tanh() * 0.9);
    }
    Track { left: out.clone(), right: out, sample_rate: rate }
}

/// What the starter pads are called, in pad order.
pub const PAD_NAMES: [&str; 8] = ["Kick", "Snare", "Hat", "Clap", "Ahh", "Ooh", "Stab", "Zap"];

/// A starter sound for each pad, so the pads work before any file is loaded.
pub fn pad_sample(index: usize, rate: f32) -> Track {
    const AH: [f32; 3] = [730.0, 1090.0, 2440.0];
    const OO: [f32; 3] = [300.0, 870.0, 2240.0];
    let seconds = [0.42, 0.3, 0.12, 0.3, 0.9, 0.8, 0.5, 0.45][index % 8];
    let frames = (seconds * rate) as usize;
    let mut out = Vec::with_capacity(frames);
    let mut seed: u32 = 0x1234_5678 ^ (index as u32).wrapping_mul(0x9e37_79b9);
    let mut phase = [0.0f32; 3];
    let mut smooth = 0.0f32;
    let vowel = if index % 8 == 5 { OO } else { AH };
    let mut bank = [Resonator::new(vowel[0], 9.0, rate), Resonator::new(vowel[1], 11.0, rate), Resonator::new(vowel[2], 12.0, rate)];
    let mut band = Resonator::new(1500.0, 1.2, rate);

    for n in 0..frames {
        let t = n as f32 / rate;
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = (seed >> 8) as f32 / 8_388_608.0 - 1.0;
        let mut turn = |slot: usize, hz: f32| {
            phase[slot] = (phase[slot] + hz / rate) % 1.0;
            phase[slot]
        };
        let attack = (t / 0.004).min(1.0);
        // Every sound ends at silence, so a pad never stops with a click.
        let close = ((seconds - t) / 0.02).clamp(0.0, 1.0);
        let x = match index % 8 {
            0 => {
                let hz = 48.0 + 130.0 * (-t * 38.0).exp();
                ((TAU * turn(0, hz)).sin() * (-t * 9.0).exp() * 1.6).tanh()
            }
            1 => {
                let body = (TAU * turn(0, 190.0 + 90.0 * (-t * 30.0).exp())).sin() * (-t * 22.0).exp();
                smooth += (noise - smooth) * 0.45;
                (body * 0.7 + (noise - smooth) * (-t * 17.0).exp() * 1.1).tanh() * 0.9
            }
            2 => {
                smooth += (noise - smooth) * 0.25;
                (noise - smooth) * (-t * 55.0).exp() * 0.9
            }
            3 => {
                // Three quick bursts, then the tail.
                let burst = [0.0f32, 0.011, 0.023].iter().map(|s| if t >= *s { (-(t - s) * 160.0).exp() } else { 0.0 }).sum::<f32>();
                let shape = burst * 0.6 + if t >= 0.03 { (-(t - 0.03) * 20.0).exp() } else { 0.0 };
                (band.run(noise) * shape * 2.6).tanh() * 0.9
            }
            4 | 5 => {
                let (from, to) = if index % 8 == 4 { (155.0, 140.0) } else { (196.0, 175.0) };
                let hz = (from + (to - from) * t / seconds) * (1.0 + 0.012 * (TAU * 5.4 * t).sin());
                let saw = 2.0 * turn(0, hz) - 1.0;
                let hold = ((seconds - t) / 0.12).clamp(0.0, 1.0);
                let v = bank[0].run(saw) + bank[1].run(saw) * 0.7 + bank[2].run(saw) * 0.35;
                (v * 3.2 * attack * hold).tanh() * 0.9
            }
            6 => {
                // A minor chord of detuned saws, like a stab lifted off an old record.
                let chord = [110.0f32, 130.8, 164.8];
                let mut sum = 0.0;
                for (slot, hz) in chord.iter().enumerate() {
                    sum += 2.0 * turn(slot, *hz * (1.0 + slot as f32 * 0.004)) - 1.0;
                }
                smooth += (sum / 3.0 - smooth) * (0.08 + 0.5 * (-t * 9.0).exp());
                (smooth * 2.4 * attack * (-t * 5.0).exp()).tanh() * 0.9
            }
            _ => {
                let hz = 180.0 + 2600.0 * (-t * 11.0).exp();
                let square = if turn(0, hz) < 0.5 { 1.0 } else { -1.0 };
                smooth += (square - smooth) * 0.35;
                smooth * attack * (-t * 6.0).exp() * 0.8
            }
        };
        out.push(x * close);
    }
    Track { left: out.clone(), right: out, sample_rate: rate }
}
