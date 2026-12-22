//! Finds the tempo of a track and where its beats fall, so programmed
//! scratches can be played in time with it. Runs off the audio thread.

use crate::Track;

/// Returns beats per minute and the time in seconds of a beat near the start,
/// or `None` if the track is too short or has no rhythm to find.
pub fn detect_tempo(track: &Track) -> Option<(f32, f32)> {
    let rate = track.sample_rate as f64;
    // Loudness 200 times a second, over the first minute and a half.
    let hop = (rate / 200.0).round().max(1.0) as usize;
    let env_hz = rate / hop as f64;
    let n = (track.left.len().min(track.right.len()) / hop).min((90.0 * env_hz) as usize);
    if (n as f64) < env_hz * 4.0 {
        return None;
    }
    let mut energy = Vec::with_capacity(n);
    for i in 0..n {
        let mut sum = 0.0f32;
        for j in i * hop..(i + 1) * hop {
            let m = (track.left[j] + track.right[j]) * 0.5;
            sum += m * m;
        }
        energy.push((sum / hop as f32).sqrt());
    }
    // Onsets: the moments the loudness jumps up.
    let mut onset = vec![0.0f32; n];
    for i in 1..n {
        onset[i] = (energy[i] - energy[i - 1]).max(0.0);
    }
    // A rhythm has a few sharp jumps standing well clear of the rest. A drone or a wash does not.
    let mean = onset.iter().sum::<f32>() / n as f32;
    let sharpest = onset.iter().fold(0.0, |m: f32, o| m.max(*o));
    if mean <= 1e-7 || sharpest < mean * 8.0 {
        return None;
    }
    let at = |x: f64| -> f32 {
        let i = x.floor() as usize;
        if i + 1 >= n {
            return 0.0;
        }
        onset[i] + (onset[i + 1] - onset[i]) * (x - i as f64) as f32
    };
    // How well the onsets line up with themselves one, two and four beats later.
    let score = |bpm: f64| -> f64 {
        let lag = env_hz * 60.0 / bpm;
        let mut total = 0.0;
        for (weight, beats) in [(1.0, 1.0), (0.5, 2.0), (0.25, 4.0)] {
            let l = lag * beats;
            let span = n as f64 - l - 1.0;
            if span < env_hz {
                continue;
            }
            let mut sum = 0.0f64;
            for (i, o) in onset.iter().enumerate().take(span as usize) {
                if *o > 0.0 {
                    sum += (*o * at(i as f64 + l)) as f64;
                }
            }
            total += weight * sum / span;
        }
        // Between a tempo and its double or half, lean towards the middle of the usual range.
        let off = (bpm / 115.0).log2() / 0.6;
        total * (-0.5 * off * off).exp()
    };
    let mut best = (0.0f64, 0.0f64);
    let mut bpm = 60.0;
    while bpm <= 180.0 {
        let s = score(bpm);
        if s > best.1 {
            best = (bpm, s);
        }
        bpm += 0.5;
    }
    if best.1 <= 0.0 {
        return None;
    }
    let mut fine = best;
    let mut bpm = best.0 - 0.6;
    while bpm <= best.0 + 0.6 {
        let s = score(bpm);
        if s > fine.1 {
            fine = (bpm, s);
        }
        bpm += 0.02;
    }
    // Most music is made at a whole number of beats per minute.
    let mut bpm = fine.0;
    if (bpm - bpm.round()).abs() < 0.12 {
        bpm = bpm.round();
    }
    // Where the beats fall: slide a comb of beats along and keep the strongest place.
    let period = env_hz * 60.0 / bpm;
    let mut place = (0usize, -1.0f64);
    for p in 0..period.ceil() as usize {
        let mut sum = 0.0f64;
        let mut x = p as f64;
        while x < n as f64 - 1.0 {
            sum += at(x) as f64;
            x += period;
        }
        if sum > place.1 {
            place = (p, sum);
        }
    }
    Some((bpm as f32, (place.0 as f64 / env_hz) as f32))
}
