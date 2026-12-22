//! Turntablist native shell.
//!
//! A window around the same engine the browser runs: two decks with sample
//! pads, a backing deck and a mixer. The engine lives on the sound card's
//! callback thread; the window talks to it only through a lock-free command
//! queue and a few atomics. Everything in the window is drawn by hand.
//!
//! Usage: turntablist [audio file]      (or drop a file on a deck, a pad or the backing deck)
//!        turntablist --selftest        (checks the audio path, no window)
//!        turntablist --snapshot <png>  (saves a picture of the window, then quits)

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod midi;
mod update;

use std::f32::consts::{PI, TAU};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Mesh, Painter, Pos2, Rect, Sense, Shape, Stroke, Vec2};
use rtrb::{Consumer, Producer, RingBuffer};
use turntablist_engine::{demo_track, detect_tempo, pad_sample, pattern, scratch_track, sequence, Command, Curve, Engine, Master, Pattern, Sync, Track, DECKS, LIBRARY, PADS, PAD_NAMES, TECHNIQUES};

const REV_S: f32 = 1.8; // seconds of audio per revolution at 33 1/3 rpm
const BUCKETS: f32 = 200.0; // waveform columns per second
const WAVE_PX_PER_S: f32 = 150.0;
const MAX_BLOCK: usize = 8192;
/// A pad holds a short sound, so a file dropped on one is cut to this.
const PAD_MAX_S: f32 = 20.0;
/// Pitch in percent at the two ends of the fader. Down is faster, as on a real deck.
const PITCH_BOTTOM: f32 = 8.0;
const PITCH_TOP: f32 = -8.0;

// Colours taken from the Turntablist artwork.
const WALL: Color32 = Color32::from_rgb(12, 10, 9);
const BONE: Color32 = Color32::from_rgb(232, 224, 208);
const MUTED: Color32 = Color32::from_rgb(160, 152, 140);
const DECK_COLOR: [Color32; DECKS] = [Color32::from_rgb(240, 104, 40), Color32::from_rgb(120, 205, 200)];
const DECK_NAME: [&str; DECKS] = ["A", "B"];

/// Artwork and typefaces, built into the program.
const LABEL_ART: [&[u8]; 8] = [
    include_bytes!("../../web/art/happy-to-help-poster-label.webp"),
    include_bytes!("../../web/art/happy-to-help-label.webp"),
    include_bytes!("../../web/art/label-melting-smiley.webp"),
    include_bytes!("../../web/art/label-ufo-cow.webp"),
    include_bytes!("../../web/art/label-frog-king.webp"),
    include_bytes!("../../web/art/label-tiger.webp"),
    include_bytes!("../../web/art/label-octopus.webp"),
    include_bytes!("../../web/art/label-cat.webp"),
];
/// Icons from the Solar set (480 Design, CC BY 4.0), as white drawings the app tints.
const ICON_ART: [(&str, &str); 22] = [
    ("load", include_str!("../icons/load.svg")),
    ("beat", include_str!("../icons/beat.svg")),
    ("clear", include_str!("../icons/clear.svg")),
    ("close", include_str!("../icons/close.svg")),
    ("curve", include_str!("../icons/curve.svg")),
    ("done", include_str!("../icons/done.svg")),
    ("label", include_str!("../icons/label.svg")),
    ("less", include_str!("../icons/less.svg")),
    ("loop", include_str!("../icons/loop.svg")),
    ("more", include_str!("../icons/more.svg")),
    ("next", include_str!("../icons/next.svg")),
    ("once", include_str!("../icons/once.svg")),
    ("play", include_str!("../icons/play.svg")),
    ("practice", include_str!("../icons/practice.svg")),
    ("prev", include_str!("../icons/prev.svg")),
    ("scratch", include_str!("../icons/scratch.svg")),
    ("sequence", include_str!("../icons/sequence.svg")),
    ("stop", include_str!("../icons/stop.svg")),
    ("win-close", include_str!("../icons/win-close.svg")),
    ("win-max", include_str!("../icons/win-max.svg")),
    ("win-min", include_str!("../icons/win-min.svg")),
    ("win-restore", include_str!("../icons/win-restore.svg")),
];
const ICON_PX: u32 = 48;
static ICONS: std::sync::OnceLock<std::collections::HashMap<&'static str, egui::TextureId>> = std::sync::OnceLock::new();

/// The sequences are kept in a small text file beside the program: one line each, a number for each move and a dash for a gap.
fn sequences_file() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("turntablist-sequences.txt"))
}

fn load_sequences() -> [Slots; SEQUENCES] {
    let mut all = [[None; SLOTS]; SEQUENCES];
    // Until something is saved, the first sequence holds two babies and a 3-click flare.
    all[0][..3].copy_from_slice(&[Some(0), Some(0), Some(10)]);
    let Some(text) = sequences_file().and_then(|f| std::fs::read_to_string(f).ok()) else { return all };
    for (line, slots) in text.lines().zip(all.iter_mut()) {
        *slots = [None; SLOTS];
        for (word, slot) in line.split_whitespace().zip(slots.iter_mut()) {
            *slot = word.parse::<usize>().ok().filter(|t| *t < TECHNIQUES);
        }
    }
    all
}

fn save_sequences(all: &[Slots; SEQUENCES]) {
    let text: String = all.iter().map(|slots| slots.iter().map(|s| s.map_or("-".to_string(), |t| t.to_string())).collect::<Vec<_>>().join(" ") + "\n").collect();
    if let Some(file) = sequences_file() {
        let _ = std::fs::write(file, text);
    }
}

/// The record box is a list of file paths, one to a line, in a text file beside the program.
fn records_file() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("turntablist-records.txt"))
}

fn load_records() -> Vec<PathBuf> {
    let Some(text) = records_file().and_then(|f| std::fs::read_to_string(f).ok()) else { return Vec::new() };
    text.lines().filter(|l| !l.trim().is_empty()).map(PathBuf::from).collect()
}

fn save_records(all: &[PathBuf]) {
    let text: String = all.iter().map(|f| f.to_string_lossy().into_owned() + "\n").collect();
    if let Some(file) = records_file() {
        let _ = std::fs::write(file, text);
    }
}

fn load_icons(ctx: &egui::Context) -> Vec<egui::TextureHandle> {
    let mut kept = Vec::new();
    let mut ids = std::collections::HashMap::new();
    for (name, svg) in ICON_ART {
        let Ok(tree) = resvg::usvg::Tree::from_str(svg, &resvg::usvg::Options::default()) else { continue };
        let Some(mut pixmap) = resvg::tiny_skia::Pixmap::new(ICON_PX, ICON_PX) else { continue };
        let scale = ICON_PX as f32 / tree.size().width();
        resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
        let pixels = egui::ColorImage::from_rgba_premultiplied([ICON_PX as usize; 2], pixmap.data());
        let texture = ctx.load_texture(format!("icon-{name}"), pixels, egui::TextureOptions::LINEAR);
        ids.insert(name, texture.id());
        kept.push(texture);
    }
    let _ = ICONS.set(ids);
    kept
}

fn icon(p: &Painter, name: &str, centre: Pos2, size: f32, tint: Color32) {
    if let Some(id) = ICONS.get().and_then(|all| all.get(name)) {
        p.image(*id, Rect::from_center_size(centre, Vec2::splat(size)), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), tint);
    }
}

/// One colour for each pad, used when the pads are one-shots.
const DECK_MASTER: [&str; 2] = ["Deck A", "Deck B"];
const PAD_COLOR: [Color32; 8] = [
    Color32::from_rgb(255, 92, 92),
    Color32::from_rgb(255, 160, 60),
    Color32::from_rgb(255, 214, 70),
    Color32::from_rgb(150, 220, 90),
    Color32::from_rgb(90, 210, 190),
    Color32::from_rgb(100, 170, 255),
    Color32::from_rgb(170, 130, 255),
    Color32::from_rgb(255, 120, 200),
];
/// How many moves a deck's own sequence can hold.
const SLOTS: usize = 16;
/// How many sequences are kept.
const SEQUENCES: usize = 8;
type Slots = [Option<usize>; SLOTS];

const BANNER_ART: &[u8] = include_bytes!("../../web/art/turntablist.webp");
const LABEL_PX: u32 = 512;

fn load_labels(ctx: &egui::Context) -> Vec<egui::TextureHandle> {
    LABEL_ART
        .iter()
        .enumerate()
        .filter_map(|(i, bytes)| {
            let art = image::load_from_memory(bytes).ok()?;
            let art = art.resize_exact(LABEL_PX, LABEL_PX, image::imageops::FilterType::Lanczos3).to_rgba8();
            let pixels = egui::ColorImage::from_rgba_unmultiplied([LABEL_PX as usize; 2], art.as_raw());
            Some(ctx.load_texture(format!("label-{i}"), pixels, egui::TextureOptions::LINEAR))
        })
        .collect()
}

/// The banner, with its dark backdrop turned transparent so the paint sits on the window itself.
fn load_banner(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let art = image::load_from_memory(BANNER_ART).ok()?;
    let mut art = art.resize(640, 320, image::imageops::FilterType::Lanczos3).to_rgba8();
    for px in art.pixels_mut() {
        let brightest = px[0].max(px[1]).max(px[2]) as f32;
        px[3] = (((brightest - 14.0) / 50.0).clamp(0.0, 1.0) * 255.0) as u8;
    }
    let size = [art.width() as usize, art.height() as usize];
    let pixels = egui::ColorImage::from_rgba_unmultiplied(size, art.as_raw());
    Some(ctx.load_texture("banner", pixels, egui::TextureOptions::LINEAR))
}

#[derive(Default)]
struct DeckShared {
    position: AtomicU64,
    rate: AtomicU32,
    playing: AtomicBool,
    /// One bit per pad that is sounding as a one-shot.
    sounding: AtomicU32,
    /// A programmed scratch is running, and how far through it is.
    pattern: AtomicBool,
    pattern_progress: AtomicU32,
}

/// What the audio thread publishes for the window to draw.
#[derive(Default)]
struct Shared {
    decks: [DeckShared; DECKS],
    backing_position: AtomicU64,
    backing_playing: AtomicBool,
    block: AtomicUsize,
    peak: AtomicU32,
}

struct Audio {
    _stream: cpal::Stream,
    commands: Producer<Command>,
    /// Tracks the audio thread has finished with, sent back to be freed here.
    retired: Consumer<Track>,
    shared: Arc<Shared>,
    sample_rate: f32,
    description: String,
}

fn start_audio() -> Result<Audio, String> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or("No sound output device found.")?;
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    if config.sample_format() != cpal::SampleFormat::F32 {
        return Err(format!("Output format {:?} is not supported yet.", config.sample_format()));
    }
    let sample_rate = config.sample_rate().0 as f32;
    let channels = config.channels() as usize;
    let description = format!(
        "{} via {}, {} Hz",
        device.name().unwrap_or_else(|_| "Unknown device".into()),
        host.id().name(),
        sample_rate as u32
    );

    let (commands, mut inbox) = RingBuffer::<Command>::new(1024);
    let (mut outbox, retired) = RingBuffer::<Track>::new(64);
    let shared = Arc::new(Shared::default());
    let published = shared.clone();

    let mut engine = Engine::new(sample_rate);
    let mut left = vec![0.0f32; MAX_BLOCK];
    let mut right = vec![0.0f32; MAX_BLOCK];

    let stream = device
        .build_output_stream(
            &config.into(),
            move |data: &mut [f32], _| {
                while let Ok(cmd) = inbox.pop() {
                    if let Some(old) = engine.apply(cmd) {
                        // Hand the old track back rather than freeing it here.
                        let _ = outbox.push(old);
                    }
                }
                published.block.store(data.len() / channels, Relaxed);
                let mut peak = 0.0f32;
                for chunk in data.chunks_mut(MAX_BLOCK * channels) {
                    let frames = chunk.len() / channels;
                    engine.process(&mut left[..frames], &mut right[..frames]);
                    for (i, frame) in chunk.chunks_exact_mut(channels).enumerate() {
                        frame.fill(0.0);
                        frame[0] = left[i];
                        if channels > 1 {
                            frame[1] = right[i];
                        }
                        peak = peak.max(left[i].abs()).max(right[i].abs());
                    }
                }
                published.peak.store(peak.to_bits(), Relaxed);
                for (d, out) in published.decks.iter().enumerate() {
                    let s = engine.state(d);
                    out.position.store(s.position.to_bits(), Relaxed);
                    out.rate.store(s.rate.to_bits(), Relaxed);
                    out.playing.store(s.playing, Relaxed);
                    out.sounding.store(s.pads_sounding as u32, Relaxed);
                    out.pattern.store(s.pattern, Relaxed);
                    out.pattern_progress.store(s.pattern_progress.to_bits(), Relaxed);
                }
                let backing = engine.backing_state();
                published.backing_position.store(backing.position.to_bits(), Relaxed);
                published.backing_playing.store(backing.playing, Relaxed);
            },
            |err| eprintln!("audio stream error: {err}"),
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;

    Ok(Audio { _stream: stream, commands, retired, shared, sample_rate, description })
}

fn decode(path: &Path) -> Result<Track, String> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, stream, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| e.to_string())?;
    let mut format = probed.format;
    let source = format.default_track().ok_or("No audio track in this file.")?;
    let id = source.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&source.codec_params, &DecoderOptions::default())
        .map_err(|e| e.to_string())?;

    let (mut left, mut right, mut rate) = (Vec::new(), Vec::new(), 44_100.0f32);
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(Error::IoError(_)) | Err(Error::ResetRequired) => break,
            Err(e) => return Err(e.to_string()),
        };
        if packet.track_id() != id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => {
                let spec = *buf.spec();
                rate = spec.rate as f32;
                let ch = spec.channels.count().max(1);
                let mut samples = SampleBuffer::<f32>::new(buf.capacity() as u64, spec);
                samples.copy_interleaved_ref(buf);
                for frame in samples.samples().chunks_exact(ch) {
                    left.push(frame[0]);
                    right.push(if ch > 1 { frame[1] } else { frame[0] });
                }
            }
            Err(Error::DecodeError(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    if left.is_empty() {
        return Err("No audio could be decoded from this file.".into());
    }
    Ok(Track { left, right, sample_rate: rate })
}

fn peaks(track: &Track) -> Vec<f32> {
    let step = (track.sample_rate / BUCKETS).max(1.0) as usize;
    track
        .left
        .chunks(step)
        .zip(track.right.chunks(step))
        .map(|(l, r)| l.iter().zip(r).fold(0.0f32, |m, (a, b)| m.max(((a + b) * 0.5).abs())))
        .collect()
}

fn clock(s: f32) -> String {
    let s = s.max(0.0);
    format!("{}:{:04.1}", (s / 60.0) as u32, s % 60.0)
}

type Loaded = Result<(Track, String), String>;

/// Where a sound is headed.
#[derive(Clone, Copy)]
enum Target {
    Deck(usize),
    Pad(usize, usize),
    Backing,
}

/// What the window keeps of a loaded sound: enough to name and draw it.
struct Sound {
    name: String,
    duration: f32,
    peaks: Vec<f32>,
}

impl Sound {
    fn of(track: &Track, name: String) -> Self {
        Sound { name, duration: track.duration() as f32, peaks: peaks(track) }
    }
}

#[derive(Default)]
struct DeckUi {
    record: Option<Sound>,
    pads: [Option<Sound>; PADS],
    /// The pad whose sound is on the platter in place of the record.
    on_platter: Option<usize>,
    /// Whether a pad press puts its sound on the platter, not fires it once.
    scratch_pads: bool,
    want_playing: bool,
    label: usize,
    pitch: f32,
    looping: bool,
    /// The programmed scratch chosen for this deck, whether it repeats, and its shape for drawing.
    pattern: usize,
    pattern_once: bool,
    pattern_shape: Option<(usize, u32, Box<Pattern>)>,
    /// The next pad pressed gets a sound loaded onto it instead of being played.
    pad_loading: bool,
    /// The deck's own sequence: steps of (technique, how many times). It is the entry after the library's last.
    /// A move being dragged in the editor: the technique, and the slot it was lifted from if any.
    drag: Option<(usize, Option<usize>)>,
    seq_editing: bool,
    /// Tempo and the time of a beat, if one was found in the record.
    tempo: Option<(f32, f32)>,
    /// The sequence this deck last used.
    seq_pick: usize,
    /// The label chooser is open in the record's place.
    label_picking: bool,
    /// Counts changes, so the drawing knows when to redraw.
    seq_version: u32,
    last_angle: Option<f32>,
    last_wave_x: Option<f32>,
    status: String,
}

impl DeckUi {

    fn shown(&self) -> Option<&Sound> {
        match self.on_platter {
            Some(k) => self.pads[k].as_ref(),
            None => self.record.as_ref(),
        }
    }
}

struct BackingUi {
    sound: Option<Sound>,
    want_playing: bool,
    looping: bool,
    volume: f32,
    status: String,
    /// Tempo and the time of a beat, if one was found in the track.
    tempo: Option<(f32, f32)>,
}

/// The engine's latest word on a deck.
#[derive(Clone, Copy)]
struct Now {
    position: f32,
    rate: f32,
    playing: bool,
    sounding: u32,
    pattern: bool,
    pattern_progress: f32,
}

// ---------- drawing helpers ----------

fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("display".into()))
}
fn body(size: f32) -> FontId {
    FontId::proportional(size)
}
fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// A soft round patch of colour that fades to nothing at its edge.
fn glow(p: &Painter, c: Pos2, radius: f32, inner: Color32) {
    const N: u32 = 48;
    let mut m = Mesh::default();
    m.colored_vertex(c, inner);
    for i in 0..=N {
        m.colored_vertex(c + Vec2::angled(i as f32 * TAU / N as f32) * radius, Color32::TRANSPARENT);
    }
    for i in 1..=N {
        m.add_triangle(0, i, i + 1);
    }
    p.add(Shape::mesh(m));
}

/// A band of light lying across the vinyl, brightest along the angle `at`.
fn sheen(p: &Painter, c: Pos2, r_in: f32, r_out: f32, at: f32, half_width: f32, strength: f32) {
    const N: u32 = 10;
    let mut m = Mesh::default();
    for i in 0..=N {
        let f = i as f32 / N as f32;
        let dir = Vec2::angled(at - half_width + 2.0 * half_width * f);
        let light = Color32::from_white_alpha((strength * (1.0 - (2.0 * f - 1.0).abs())) as u8);
        m.colored_vertex(c + dir * r_in, light);
        m.colored_vertex(c + dir * r_out, light);
    }
    for i in 0..N {
        let k = i * 2;
        m.add_triangle(k, k + 1, k + 2);
        m.add_triangle(k + 1, k + 3, k + 2);
    }
    p.add(Shape::mesh(m));
}

/// The second look: a matt black deck with a silver platter, after the SL-1210MK2.
static SILVER_LOOK: AtomicBool = AtomicBool::new(false);
const SILVER: Color32 = Color32::from_rgb(170, 172, 176);
const LAMP: Color32 = Color32::from_rgb(255, 58, 36);

fn sl() -> bool {
    SILVER_LOOK.load(Relaxed)
}

fn look_file() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("turntablist-look.txt"))
}

/// Lettering that sits straight on the deck: pale on the dark look, dark on silver.
fn ink() -> Color32 {
    if sl() { Color32::from_rgb(22, 22, 25) } else { BONE }
}

fn soft() -> Color32 {
    if sl() { Color32::from_rgb(62, 64, 69) } else { MUTED }
}

/// A button's resting colours are see-through, which only works over a dark wall.
fn quiet(fill: Color32) -> Color32 {
    match (sl(), fill) {
        (true, QUIET) => Color32::from_rgb(36, 36, 39),
        (true, PRESSED) => Color32::from_rgb(78, 78, 84),
        _ => fill,
    }
}

/// A sheet of brushed silver, lighter at the top.
fn silver_sheet(p: &Painter, rect: Rect, rounding: f32) {
    let (light, dark) = (Color32::from_rgb(204, 206, 210), Color32::from_rgb(150, 152, 157));
    p.rect_filled(rect, rounding, dark);
    let inset = rect.shrink2(Vec2::new(0.0, rounding));
    let mut sheet = Mesh::default();
    sheet.colored_vertex(inset.left_top(), light);
    sheet.colored_vertex(inset.right_top(), light);
    sheet.colored_vertex(inset.right_bottom(), dark);
    sheet.colored_vertex(inset.left_bottom(), dark);
    sheet.add_triangle(0, 1, 2);
    sheet.add_triangle(0, 2, 3);
    p.add(Shape::mesh(sheet));
    p.rect_filled(Rect::from_min_max(rect.min, Pos2::new(rect.right(), rect.top() + rounding * 2.0)), rounding, light);
    let mut y = rect.top() + 3.0;
    let mut n = 0;
    while y < rect.bottom() - 3.0 {
        let line = if n % 2 == 0 { Color32::from_white_alpha(16) } else { Color32::from_black_alpha(12) };
        p.line_segment([Pos2::new(rect.left() + 4.0, y), Pos2::new(rect.right() - 4.0, y)], Stroke::new(1.0_f32, line));
        y += 2.0;
        n += 1;
    }
    p.rect_stroke(rect, rounding, Stroke::new(1.0_f32, Color32::from_white_alpha(120)));
}

/// A sheet of smoked glass for a group of controls to sit on.
fn glass(p: &Painter, rect: Rect) {
    if sl() {
        // On a silver deck a panel is a black inset, so its pale lettering still reads.
        p.rect_filled(rect, 10.0, Color32::from_rgb(26, 26, 28));
    }
    p.rect_filled(rect, 10.0, Color32::from_white_alpha(6));
    p.rect_stroke(rect, 10.0, Stroke::new(1.0_f32, Color32::from_white_alpha(24)));
}

const QUIET: Color32 = Color32::from_rgba_premultiplied(16, 15, 14, 16);
const PRESSED: Color32 = Color32::from_rgba_premultiplied(58, 55, 50, 58);

/// What a button shows is written "icon|words|hover info". Plain words work too.
fn face(text: &str) -> (Option<&str>, &str, Option<&str>) {
    let mut parts = text.splitn(3, '|');
    let first = parts.next().unwrap_or("");
    match parts.next() {
        None => (None, first, None),
        Some(words) => (Some(first).filter(|s| !s.is_empty()), words, parts.next().filter(|s| !s.is_empty())),
    }
}

fn button(ui: &mut egui::Ui, rect: Rect, id: impl Hash, text: &str, font: FontId, fill: Color32, ink: Color32) -> bool {
    let resp = ui.interact(rect, ui.id().with(id), Sense::click());
    let (picture, words, tip) = face(text);
    let p = ui.painter();
    let fill = quiet(fill);
    p.rect_filled(rect, 6.0, fill);
    if resp.hovered() {
        p.rect_filled(rect, 6.0, Color32::from_white_alpha(if resp.is_pointer_button_down_on() { 36 } else { 16 }));
    }
    p.rect_stroke(rect, 6.0, Stroke::new(1.0_f32, Color32::from_white_alpha(30)));
    let size = (rect.height() * 0.5).clamp(16.0, 26.0).min(rect.width() - 8.0);
    match picture {
        Some(name) if words.is_empty() => icon(p, name, rect.center(), size, ink),
        Some(name) => {
            let galley = p.layout_no_wrap(words.to_string(), font, ink);
            let left = rect.center().x - (size + 8.0 + galley.size().x) / 2.0;
            icon(p, name, Pos2::new(left + size / 2.0, rect.center().y), size, ink);
            p.galley(Pos2::new(left + size + 8.0, rect.center().y - galley.size().y / 2.0), galley, ink);
        }
        None => {
            p.text(rect.center(), Align2::CENTER_CENTER, words, font, ink);
        }
    }
    let clicked = resp.clicked();
    if let Some(tip) = tip {
        resp.on_hover_text(tip);
    }
    clicked
}

fn quiet_button(ui: &mut egui::Ui, rect: Rect, id: impl Hash, text: &str, on: bool) -> bool {
    button(ui, rect, id, text, body(13.0), if on { PRESSED } else { QUIET }, BONE)
}

/// A two-way switch. Returns true when it was flipped.
fn switch(ui: &mut egui::Ui, rect: Rect, id: impl Hash, labels: [&str; 2], second: &mut bool) -> bool {
    let resp = ui.interact(rect, ui.id().with(id), Sense::click());
    let p = ui.painter();
    p.rect_filled(rect, 6.0, if sl() { Color32::from_rgb(26, 26, 28) } else { Color32::from_black_alpha(120) });
    p.rect_stroke(rect, 6.0, Stroke::new(1.0_f32, Color32::from_white_alpha(26)));
    let half = Vec2::new(rect.width() / 2.0, rect.height());
    for (i, text) in labels.iter().enumerate() {
        let side = Rect::from_min_size(rect.min + Vec2::new(half.x * i as f32, 0.0), half).shrink(2.0);
        let chosen = (i == 1) == *second;
        if chosen {
            p.rect_filled(side, 4.0, BONE);
        }
        p.text(side.center(), Align2::CENTER_CENTER, *text, body(12.5), if chosen { WALL } else { MUTED });
    }
    let mut flipped = false;
    if resp.clicked() {
        if let Some(at) = resp.interact_pointer_pos() {
            let want = at.x > rect.center().x;
            flipped = want != *second;
            *second = want;
        }
    }
    flipped
}

/// The size of a fader's cap: big enough for a fingertip.
fn fader_cap(rect: Rect, upright: bool) -> Vec2 {
    if upright { Vec2::new(rect.width().min(52.0), 30.0) } else { Vec2::new(30.0, rect.height().min(52.0)) }
}

/// Screen positions of the `min` and `max` ends of a fader's travel.
fn fader_ends(rect: Rect, upright: bool) -> (f32, f32) {
    let cap = fader_cap(rect, upright);
    if upright { (rect.bottom() - cap.y / 2.0, rect.top() + cap.y / 2.0) } else { (rect.left() + cap.x / 2.0, rect.right() - cap.x / 2.0) }
}

/// The value a fader takes when touched at a point on screen.
fn fader_value(rect: Rect, upright: bool, min: f32, max: f32, at: Pos2) -> f32 {
    let (lo, hi) = fader_ends(rect, upright);
    let along = if upright { at.y } else { at.x };
    min + (max - min) * ((along - lo) / (hi - lo)).clamp(0.0, 1.0)
}

/// A fader with a cap to drag. `min` is at the bottom or left. Double-click
/// goes back to `home`. Returns true when the mouse moved it; fingers are
/// handled separately so that several faders can move at once.
#[allow(clippy::too_many_arguments)]
fn fader(ui: &mut egui::Ui, rect: Rect, id: impl Hash, value: &mut f32, min: f32, max: f32, upright: bool, stripe: Color32, home: Option<f32>) -> bool {
    let resp = ui.interact(rect, ui.id().with(id), Sense::click_and_drag());
    let before = *value;
    let cap = fader_cap(rect, upright);
    let (lo, hi) = fader_ends(rect, upright);
    if resp.double_clicked() {
        if let Some(home) = home {
            *value = home;
        }
    } else if resp.is_pointer_button_down_on() {
        if let Some(at) = resp.interact_pointer_pos() {
            *value = fader_value(rect, upright, min, max, at);
        }
    }
    let place = |v: f32| {
        let along = lo + (hi - lo) * (v - min) / (max - min);
        if upright { Pos2::new(rect.center().x, along) } else { Pos2::new(along, rect.center().y) }
    };
    let p = ui.painter();
    let slot = if upright { Vec2::new(8.0, rect.height() - cap.y) } else { Vec2::new(rect.width() - cap.x, 8.0) };
    let slot = Rect::from_center_size(rect.center(), slot);
    p.rect_filled(slot, 4.0, Color32::from_black_alpha(170));
    p.rect_stroke(slot, 4.0, Stroke::new(1.0_f32, Color32::from_white_alpha(22)));
    if let Some(home) = home {
        let across = if upright { Vec2::new(12.0, 0.0) } else { Vec2::new(0.0, 12.0) };
        p.line_segment([place(home) - across, place(home) + across], Stroke::new(1.0_f32, Color32::from_white_alpha(70)));
    }
    let body_rect = Rect::from_center_size(place(*value), cap);
    p.rect_filled(body_rect.translate(Vec2::new(0.0, 4.0)).expand(2.0), 7.0, Color32::from_black_alpha(100));
    p.rect_filled(body_rect, 5.0, if sl() { Color32::from_rgb(64, 64, 68) } else { Color32::from_rgb(206, 198, 182) });
    let lit = if upright { Rect::from_min_max(body_rect.min, Pos2::new(body_rect.max.x, body_rect.center().y)) } else { Rect::from_min_max(body_rect.min, Pos2::new(body_rect.center().x, body_rect.max.y)) };
    p.rect_filled(lit, 5.0, Color32::from_white_alpha(46));
    let mark = if upright { Vec2::new(cap.x - 10.0, 4.0) } else { Vec2::new(4.0, cap.y - 10.0) };
    p.rect_filled(Rect::from_center_size(place(*value), mark), 1.0, if sl() { BONE } else { stripe });
    *value != before
}

/// What a finger on the screen has hold of.
#[derive(Clone, Copy)]
enum Grab {
    Platter(usize),
    Wave(usize),
    Pitch(usize),
    Volume(usize),
    Crossfader,
    BackingVolume,
}

#[derive(Clone, Copy)]
struct Finger {
    id: u64,
    grab: Grab,
    last: Pos2,
}

// ---------- the app ----------

struct App {
    audio: Audio,
    decks: [DeckUi; DECKS],
    backing: BackingUi,
    labels: Vec<egui::TextureHandle>,
    _icons: Vec<egui::TextureHandle>,
    banner: Option<egui::TextureHandle>,
    volume: [f32; DECKS],
    crossfader: f32,
    cut: bool,
    /// The deck last touched; the number keys play its pads.
    active: usize,
    loading: Vec<(Target, mpsc::Receiver<Loaded>)>,
    /// A file picker is open in its own thread; its answer comes back here.
    picked: (mpsc::Sender<(Option<Target>, Option<PathBuf>)>, mpsc::Receiver<(Option<Target>, Option<PathBuf>)>),
    /// The record box: tracks to load with one press, kept between runs.
    records: Vec<PathBuf>,
    picking: bool,
    // Where things sat last frame, to tell what a file was dropped on and to light the backdrop.
    deck_rects: [Rect; DECKS],
    pad_rects: [[Rect; PADS]; DECKS],
    backing_rect: Rect,
    platter_at: [Pos2; DECKS],
    platter_r: [f32; DECKS],
    wave_rects: [Rect; DECKS],
    start_rects: [Rect; DECKS],
    pitch_rects: [Rect; DECKS],
    volume_rects: [Rect; DECKS],
    cross_rect: Rect,
    run_rects: [Rect; DECKS],
    /// Beats per minute that programmed scratches are played at.
    bpm: f32,
    /// The sequences, shared by both decks and kept between runs.
    sequences: [Slots; SEQUENCES],
    backing_start_rect: Rect,
    backing_volume_rect: Rect,
    /// Fingers on the screen that have hold of something.
    fingers: Vec<Finger>,
    /// The frame the screen was last touched on, or 0 for never.
    last_touch: u32,
    snapshot: Option<PathBuf>,
    frames: u32,
    /// MIDI controllers, the controls taught so far, and the screen for teaching them.
    midi: midi::Midi,
    midi_map: midi::Map,
    /// When the opening splash went up, until it has gone.
    splash: Option<std::time::Instant>,
    /// Whether a newer version is out, and how fetching it is going.
    update: update::State,
    update_events: (mpsc::Sender<update::Event>, mpsc::Receiver<update::Event>),
    midi_open: bool,
    /// The record box is showing in place of the decks, which page of it, and the file on each deck.
    box_open: bool,
    box_page: usize,
    deck_file: [Option<PathBuf>; DECKS],
    midi_learning: Option<midi::Action>,
    midi_last: Option<midi::Message>,
    /// A controller's platter has hold of the record, its touch sensor is pressed, and when it last turned.
    midi_hand: [bool; DECKS],
    midi_touch: [bool; DECKS],
    midi_turned: [Option<std::time::Instant>; DECKS],
}

impl App {
    fn new(ctx: &egui::Context, audio: Audio, file: Option<PathBuf>, snapshot: Option<PathBuf>) -> Self {
        let _ = &snapshot;
        let saved = look_file().and_then(|f| std::fs::read_to_string(f).ok());
        let asked = std::env::var("TURNTABLIST_LOOK").ok().filter(|_| snapshot.is_some());
        SILVER_LOOK.store(asked.or(saved).is_some_and(|look| look.trim() == "1210"), Relaxed);
        let mut app = App {
            audio,
            decks: Default::default(),
            backing: BackingUi {
                sound: None,
                want_playing: false,
                looping: true,
                volume: 0.8,
                status: "A track to scratch over. Drop a file here.".into(),
                tempo: None,
            },
            labels: load_labels(ctx),
            _icons: load_icons(ctx),
            banner: load_banner(ctx),
            volume: [1.0; DECKS],
            crossfader: 0.5,
            cut: false,
            active: 0,
            loading: Vec::new(),
            picked: mpsc::channel(),
            midi: midi::Midi::new(),
            midi_map: midi::Map::load(),
            splash: if snapshot.is_none() || std::env::var_os("TURNTABLIST_SHOW_SPLASH").is_some() { Some(std::time::Instant::now()) } else { None },
            update: update::State::Nothing,
            update_events: mpsc::channel(),
            midi_open: false,
            box_open: false,
            box_page: 0,
            deck_file: Default::default(),
            midi_learning: None,
            midi_last: None,
            midi_hand: [false; DECKS],
            midi_touch: [false; DECKS],
            midi_turned: [None; DECKS],
            records: load_records(),
            picking: false,
            deck_rects: [Rect::NOTHING; DECKS],
            pad_rects: [[Rect::NOTHING; PADS]; DECKS],
            backing_rect: Rect::NOTHING,
            platter_at: [Pos2::ZERO; DECKS],
            platter_r: [0.0; DECKS],
            wave_rects: [Rect::NOTHING; DECKS],
            start_rects: [Rect::NOTHING; DECKS],
            pitch_rects: [Rect::NOTHING; DECKS],
            volume_rects: [Rect::NOTHING; DECKS],
            cross_rect: Rect::NOTHING,
            run_rects: [Rect::NOTHING; DECKS],
            // The practice beat's tempo.
            bpm: 92.0,
            sequences: load_sequences(),
            backing_start_rect: Rect::NOTHING,
            backing_volume_rect: Rect::NOTHING,
            fingers: Vec::new(),
            last_touch: 0,
            snapshot,
            frames: 0,
        };
        if app.snapshot.is_some() && std::env::var_os("TURNTABLIST_SHOW_SEQUENCE").is_some() {
            // For checking the editor by picture.
            app.decks[0].pattern = LIBRARY.len();
            app.decks[0].seq_editing = true;
        }
        if app.snapshot.is_some() && std::env::var_os("TURNTABLIST_SHOW_LABELS").is_some() {
            app.decks[0].label_picking = true;
        }
        if app.snapshot.is_some() && std::env::var_os("TURNTABLIST_SHOW_RECORDS").is_some() {
            app.box_open = true;
        }
        if app.snapshot.is_none() {
            // Ask once, quietly, whether a newer version is out. No answer is no trouble.
            let tell = app.update_events.0.clone();
            std::thread::spawn(move || {
                if let Ok(Some(found)) = update::check() {
                    let _ = tell.send(update::Event::Found(found));
                }
            });
        }
        if app.snapshot.is_some() && std::env::var_os("TURNTABLIST_SHOW_MIDI").is_some() {
            app.midi_open = true;
        }
        let rate = app.audio.sample_rate;
        for d in 0..DECKS {
            app.decks[d].label = d;

            app.load_practice(d);
            for k in 0..PADS {
                app.set_pad(d, k, pad_sample(k, rate), PAD_NAMES[k].into());
            }
        }
        app.set_backing(demo_track(rate), "Practice beat".into());
        if let Some(path) = file {
            app.open(Target::Deck(0), path);
        }
        if app.snapshot.is_some() {
            // Move off the silent start of each record so the picture shows the waveforms.
            app.send(Command::Seek(0, 3.0));
            app.send(Command::Seek(1, 2.4));
        }
        app
    }

    fn send(&mut self, cmd: Command) {
        if self.audio.commands.push(cmd).is_err() {
            self.say(Target::Backing, "The engine is not taking commands. Is the sound device still there?".into());
        }
    }

    fn say(&mut self, target: Target, text: String) {
        match target {
            Target::Deck(d) | Target::Pad(d, _) => self.decks[d].status = text,
            Target::Backing => self.backing.status = text,
        }
    }

    /// Bring a deck's status line in step with what is on its platter.
    fn refresh(&mut self, d: usize) {
        let deck = &self.decks[d];
        let text = match (deck.on_platter, deck.shown()) {
            (Some(_), Some(pad)) => format!("{} pad", pad.name),
            (None, Some(record)) => record.name.clone(),
            _ => "Drop a file here".into(),
        };
        let empty = deck.shown().is_none();
        self.decks[d].status = text;
        if empty && self.decks[d].want_playing {
            self.decks[d].want_playing = false;
            self.send(Command::Play(d, false));
        }
    }

    fn set_record(&mut self, d: usize, track: Track, name: String, looping: bool) {
        let deck = &mut self.decks[d];
        deck.record = Some(Sound::of(&track, name));
        deck.on_platter = None;
        deck.want_playing = false;
        deck.looping = looping;
        deck.tempo = detect_tempo(&track);
        self.send(Command::Load(d, track));
        self.send(Command::Loop(d, looping));
        self.refresh(d);
    }

    fn set_pad(&mut self, d: usize, k: usize, track: Track, name: String) {
        self.decks[d].pads[k] = Some(Sound::of(&track, name));
        if self.decks[d].on_platter == Some(k) {
            // The engine puts the record back when the pad on the platter is replaced.
            self.decks[d].on_platter = None;
            self.refresh(d);
        }
        self.send(Command::PadLoad(d, k, track));
    }

    fn set_backing(&mut self, track: Track, name: String) {
        // Find the tempo and where the beats fall, so programmed scratches land in time.
        match detect_tempo(&track) {
            Some((bpm, offset)) => {
                self.bpm = bpm;
                self.backing.tempo = Some((bpm, offset));
                self.backing.status = format!("{name}, {bpm:.1} BPM found");
            }
            None => {
                self.backing.tempo = None;
                self.backing.status = format!("{name}, no tempo found");
            }
        }
        self.backing.sound = Some(Sound::of(&track, name));
        self.backing.want_playing = false;
        self.send(Command::BackingLoad(track));
        self.send(Command::BackingVolume(self.backing.volume));
        self.send(Command::BackingLoop(self.backing.looping));
    }

    /// Deck A gets a looping beat, deck B a record of sounds to scratch.
    fn load_practice(&mut self, d: usize) {
        self.deck_file[d] = None;
        let rate = self.audio.sample_rate;
        if d == 0 {
            self.set_record(d, demo_track(rate), "Practice beat".into(), true);
        } else {
            self.set_record(d, scratch_track(rate), "Scratch sounds".into(), false);
        }
    }

    fn open(&mut self, target: Target, path: PathBuf) {
        let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Track").to_string();
        self.say(target, format!("Decoding {name}."));
        if let Target::Deck(d) = target {
            self.deck_file[d] = Some(path.clone());
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(decode(&path).map(|t| (t, name)));
        });
        self.loading.push((target, rx));
    }

    fn toggle(&mut self, d: usize) {
        if self.decks[d].shown().is_none() {
            return;
        }
        self.decks[d].want_playing = !self.decks[d].want_playing;
        self.send(Command::Play(d, self.decks[d].want_playing));
    }

    fn toggle_backing(&mut self) {
        if self.backing.sound.is_none() {
            return;
        }
        self.backing.want_playing = !self.backing.want_playing;
        self.send(Command::BackingPlay(self.backing.want_playing));
    }

    /// The deck's chosen scratch: one from the library, or its own sequence.
    fn deck_pattern(&self, d: usize) -> Pattern {
        let deck = &self.decks[d];
        if deck.pattern >= LIBRARY.len() {
            let steps: Vec<(usize, usize)> = self.sequences[self.sequence_of(d)].iter().flatten().map(|t| (*t, 1)).collect();
            sequence(&steps).0
        } else {
            pattern(deck.pattern)
        }
    }

    /// What sets the beat for a scratch on deck `d` (or for the display, with no deck):
    /// the backing deck if it is playing, else another deck that is playing a record with a beat.
    /// Gives the master's tempo as it sounds now, its beat grid, and its name.
    fn master(&self, d: Option<usize>) -> (f32, Option<Sync>, &'static str) {
        if let (true, Some((bpm, offset))) = (self.backing.want_playing, self.backing.tempo) {
            return (bpm, Some(Sync { master: Master::Backing, bpm, offset }), "Backing");
        }
        for other in (0..DECKS).filter(|o| Some(*o) != d) {
            let deck = &self.decks[other];
            let scratching = self.audio.shared.decks[other].pattern.load(Relaxed);
            if let (true, None, false, Some((bpm, offset))) = (deck.want_playing, deck.on_platter, scratching, deck.tempo) {
                return (bpm * (1.0 + deck.pitch / 100.0), Some(Sync { master: Master::Deck(other), bpm, offset }), DECK_MASTER[other]);
            }
        }
        (self.bpm, None, "Set by hand")
    }

    /// Move the master tempo by hand: the playing master's own, to correct what was found, or the hand-set one.
    fn nudge_tempo(&mut self, by: f32) {
        match self.master(None).1.map(|s| s.master) {
            Some(Master::Backing) => {
                if let Some(t) = self.backing.tempo.as_mut() {
                    t.0 = (t.0 + by).clamp(60.0, 180.0);
                }
            }
            Some(Master::Deck(i)) => {
                if let Some(t) = self.decks[i].tempo.as_mut() {
                    t.0 = (t.0 + by).clamp(60.0, 180.0);
                }
            }
            None => self.bpm = (self.bpm + by).clamp(60.0, 180.0),
        }
    }

    /// Match this deck's tempo and beat to the master's.
    fn sync(&mut self, d: usize) {
        let Some((own_bpm, own_offset)) = self.decks[d].tempo.filter(|_| self.decks[d].on_platter.is_none() && self.decks[d].record.is_some()) else {
            self.decks[d].status = "No beat found to sync".into();
            return;
        };
        let (now, Some(sync), name) = self.master(Some(d)) else {
            self.decks[d].status = "Nothing playing to sync to".into();
            return;
        };
        // If the two are far apart, meet at half or double time instead of bending the record out of shape.
        let mut speed = now / own_bpm;
        while speed > 1.42 {
            speed /= 2.0;
        }
        while speed < 0.71 {
            speed *= 2.0;
        }
        self.set_pitch(d, (speed - 1.0) * 100.0);
        self.send(Command::Align { deck: d, bpm: own_bpm, offset: own_offset, sync });
        self.decks[d].status = format!("Synced to {name}");
    }

    fn sequence_of(&self, d: usize) -> usize {
        self.decks[d].pattern.saturating_sub(LIBRARY.len()).min(SEQUENCES - 1)
    }

    fn play_pattern(&mut self, d: usize) {
        if self.decks[d].shown().is_some() {
            let (bpm, sync, _) = self.master(Some(d));
            let cmd = Command::PatternPlay { deck: d, pattern: self.deck_pattern(d), bpm, looping: !self.decks[d].pattern_once, sync };
            self.send(cmd);
        }
    }

    /// Start the deck's chosen scratch, or stop the one that is running.
    fn toggle_pattern(&mut self, d: usize) {
        if self.audio.shared.decks[d].pattern.load(Relaxed) {
            self.send(Command::PatternStop(d));
        } else {
            self.play_pattern(d);
        }
    }

    /// The chosen scratch changed. If one is playing, the new one takes over on the next beat.
    fn pattern_changed(&mut self, d: usize) {
        self.decks[d].seq_version += 1;
        if self.audio.shared.decks[d].pattern.load(Relaxed) {
            self.play_pattern(d);
        }
    }

    fn sequence_words(&self, d: usize) -> String {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for t in self.sequences[self.sequence_of(d)].iter().flatten() {
            match runs.last_mut() {
                Some(last) if last.0 == *t => last.1 += 1,
                _ => runs.push((*t, 1)),
            }
        }
        if runs.is_empty() {
            return "Empty. Drag moves onto the grid.".into();
        }
        runs.iter().map(|(t, n)| format!("{n} {}", LIBRARY[*t].name)).collect::<Vec<_>>().join(", ")
    }

    /// The label chooser, shown in the record's place: click a label to put it on this deck's records.
    fn labels_ui(&mut self, ui: &mut egui::Ui, d: usize, room: Rect) {
        let p = ui.painter().clone();
        let color = DECK_COLOR[d];
        let count = self.labels.len();
        let columns = 4.min(count.max(1));
        let rows = count.div_ceil(columns);
        let head = 50.0;
        // The biggest discs that fit the room.
        let cell = ((room.width() - 32.0) / columns as f32).min((room.height() - head - 32.0) / rows as f32).clamp(60.0, 190.0);
        let panel = Rect::from_center_size(room.center(), Vec2::new(cell * columns as f32 + 32.0, cell * rows as f32 + head + 32.0));
        glass(&p, panel);
        let inner = panel.shrink(16.0);
        p.text(inner.left_top(), Align2::LEFT_TOP, "Choose a label", display(20.0), BONE);
        let close = Rect::from_min_size(Pos2::new(inner.right() - 100.0, inner.top()), Vec2::new(100.0, 40.0));
        if quiet_button(ui, close, ("labels-close", d), "close|Close|Keep the label it has", false) {
            self.decks[d].label_picking = false;
        }
        for i in 0..count {
            let c = Pos2::new(inner.left() + cell * ((i % columns) as f32 + 0.5), inner.top() + head + cell * ((i / columns) as f32 + 0.5));
            let r = cell * 0.5 - 8.0;
            let resp = ui.interact(Rect::from_center_size(c, Vec2::splat(r * 2.0)), ui.id().with(("label-choice", d, i)), Sense::click());
            let chosen = self.decks[d].label == i;
            if chosen {
                glow(&p, c, r * 1.5, color.gamma_multiply(0.3));
            }
            const RIM: u32 = 64;
            let mut disc = Mesh::with_texture(self.labels[i].id());
            let vertex = |pos: Pos2, uv: Pos2| egui::epaint::Vertex { pos, uv, color: Color32::WHITE };
            disc.vertices.push(vertex(c, Pos2::new(0.5, 0.5)));
            for k in 0..=RIM {
                let a = k as f32 * TAU / RIM as f32;
                disc.vertices.push(vertex(c + Vec2::angled(a) * r, Pos2::new(0.5 + a.cos() * 0.494, 0.5 + a.sin() * 0.494)));
            }
            for k in 1..=RIM {
                disc.add_triangle(0, k, k + 1);
            }
            p.add(Shape::mesh(disc));
            let edge = if chosen { Stroke::new(3.0_f32, color) } else if resp.hovered() { Stroke::new(2.0_f32, BONE) } else { Stroke::new(1.5_f32, Color32::from_black_alpha(200)) };
            p.circle_stroke(c, r, edge);
            if resp.clicked() {
                self.decks[d].label = i;
                self.decks[d].label_picking = false;
            }
        }
    }

    /// The sequence editor, shown in the record's place: moves on top, and a grid to drag them onto.
    fn sequence_ui(&mut self, ui: &mut egui::Ui, d: usize, room: Rect) {
        let p = ui.painter().clone();
        let color = DECK_COLOR[d];
        let panel = Rect::from_center_size(room.center(), Vec2::new(room.width().min(700.0), room.height().min(480.0)));
        glass(&p, panel);
        let inner = panel.shrink(14.0);
        let cell_of = |r: Rect, i: usize, columns: usize, rows: usize| {
            let gap = 6.0;
            let w = (r.width() - gap * (columns - 1) as f32) / columns as f32;
            let h = (r.height() - gap * (rows - 1) as f32) / rows as f32;
            Rect::from_min_size(r.min + Vec2::new((w + gap) * (i % columns) as f32, (h + gap) * (i / columns) as f32), Vec2::new(w, h))
        };
        let which = self.sequence_of(d);
        let mut slots = self.sequences[which];
        let mut go_to = None;
        let mut drag = self.decks[d].drag;
        let mut changed = false;
        let mut dropped = false;

        p.text(inner.left_top() + Vec2::new(0.0, 8.0), Align2::LEFT_TOP, format!("Sequence {}", which + 1), display(20.0), BONE);
        let done = Rect::from_min_size(Pos2::new(inner.right() - 100.0, inner.top()), Vec2::new(100.0, 42.0));
        let clear = Rect::from_min_size(Pos2::new(done.left() - 106.0, inner.top()), Vec2::new(100.0, 42.0));
        if quiet_button(ui, done, ("seq-done", d), "done|Done|Close the editor", true) {
            self.decks[d].seq_editing = false;
        }
        if quiet_button(ui, clear, ("seq-clear", d), "clear|Clear|Empty the grid", false) {
            slots = [None; SLOTS];
            changed = true;
        }

        // One tab for each sequence. A dot marks the ones with something in them.
        let tabs = Rect::from_min_size(Pos2::new(inner.left(), inner.top() + 50.0), Vec2::new(inner.width(), 36.0));
        for i in 0..SEQUENCES {
            let tab = cell_of(tabs, i, SEQUENCES, 1);
            if quiet_button(ui, tab, ("seq-tab", d, i), &format!("|{}|Sequence {}", i + 1, i + 1), i == which) {
                go_to = Some(i);
            }
            if i == which {
                p.rect_stroke(tab, 6.0, Stroke::new(2.0_f32, color));
            }
            if self.sequences[i].iter().any(|s| s.is_some()) {
                p.circle_filled(tab.right_top() + Vec2::new(-9.0, 9.0), 3.0, color);
            }
        }
        let top = tabs.bottom() + 10.0;
        let foot = inner.bottom() - 22.0;
        let shelf = Rect::from_min_max(Pos2::new(inner.left(), top), Pos2::new(inner.right(), top + (foot - top) * 0.56 - 8.0));
        let grid = Rect::from_min_max(Pos2::new(inner.left(), shelf.bottom() + 16.0), Pos2::new(inner.right(), foot));
        let pointer = ui.input(|i| i.pointer.interact_pos());

        // The shelf of moves. Drag one to the grid, or press it to put it in the next free place.
        for t in 0..TECHNIQUES {
            let cell = cell_of(shelf, t, 5, 4);
            let resp = ui.interact(cell, ui.id().with(("seq-move", d, t)), Sense::click_and_drag());
            p.rect_filled(cell, 6.0, QUIET);
            if resp.hovered() {
                p.rect_filled(cell, 6.0, Color32::from_white_alpha(16));
            }
            p.rect_stroke(cell, 6.0, Stroke::new(1.0_f32, Color32::from_white_alpha(30)));
            p.with_clip_rect(cell.shrink(3.0)).text(cell.center(), Align2::CENTER_CENTER, LIBRARY[t].name, display(12.5), BONE);
            if resp.drag_started() {
                drag = Some((t, None));
            }
            if resp.drag_stopped() {
                dropped = true;
            }
            if resp.clicked() {
                if let Some(free) = slots.iter().position(|s| s.is_none()) {
                    slots[free] = Some(t);
                    changed = true;
                }
            }
            resp.on_hover_text(LIBRARY[t].about);
        }

        // The grid. Drag a move to another place to swap them, or off the grid to take it out.
        let over = pointer.and_then(|at| (0..SLOTS).find(|i| cell_of(grid, *i, 8, 2).contains(at)));
        for i in 0..SLOTS {
            let cell = cell_of(grid, i, 8, 2);
            let resp = ui.interact(cell, ui.id().with(("seq-slot", d, i)), Sense::click_and_drag());
            let lifted = matches!(drag, Some((_, Some(from))) if from == i);
            let aimed = drag.is_some() && over == Some(i);
            p.rect_filled(cell, 6.0, if aimed { color.gamma_multiply(0.3) } else { Color32::from_black_alpha(120) });
            p.rect_stroke(cell, 6.0, if aimed { Stroke::new(2.0_f32, color) } else { Stroke::new(1.0_f32, Color32::from_white_alpha(26)) });
            if let (Some(t), false) = (slots[i], lifted) {
                let chip = cell.shrink(3.0);
                p.rect_filled(chip, 4.0, color.gamma_multiply(0.24));
                let galley = p.layout(LIBRARY[t].name.to_string(), display(11.5), BONE, chip.width() - 6.0);
                p.with_clip_rect(chip).galley(chip.center() - galley.size() / 2.0 + Vec2::new(0.0, 4.0), galley, BONE);
            }
            p.text(cell.left_top() + Vec2::new(6.0, 4.0), Align2::LEFT_TOP, (i + 1).to_string(), mono(9.5), MUTED);
            if let Some(t) = slots[i] {
                if resp.drag_started() {
                    drag = Some((t, Some(i)));
                }
                resp.clone().on_hover_text("Drag to move it. Drag it off the grid to take it out.");
            }
            if resp.drag_stopped() {
                dropped = true;
            }
        }

        if dropped {
            if let Some((t, from)) = drag.take() {
                match (over, from) {
                    (Some(to), Some(from)) if to != from => {
                        slots.swap(to, from);
                        changed = true;
                    }
                    (Some(to), None) => {
                        slots[to] = Some(t);
                        changed = true;
                    }
                    (None, Some(from)) => {
                        slots[from] = None;
                        changed = true;
                    }
                    _ => {}
                }
            }
        } else if drag.is_some() && !ui.input(|i| i.pointer.any_down()) {
            drag = None;
        }
        // The move in hand follows the pointer, above everything else.
        if let (Some((t, _)), Some(at)) = (drag, pointer) {
            let top_layer = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, ui.id().with(("seq-drag", d))));
            let chip = Rect::from_center_size(at, Vec2::new(128.0, 40.0));
            top_layer.rect_filled(chip.translate(Vec2::new(0.0, 4.0)), 6.0, Color32::from_black_alpha(120));
            top_layer.rect_filled(chip, 6.0, color);
            top_layer.text(chip.center(), Align2::CENTER_CENTER, LIBRARY[t].name, display(12.5), WALL);
        }

        let steps: Vec<(usize, usize)> = slots.iter().flatten().map(|t| (*t, 1)).collect();
        let (shape, fitted) = sequence(&steps);
        let words = if steps.is_empty() {
            "Drag moves onto the grid. They play in number order.".to_string()
        } else if fitted < steps.len() {
            format!("Too long to play in full: only the first {fitted} of {} moves fit.", steps.len())
        } else {
            format!("{} moves, {} beats long.", steps.len(), shape.beats)
        };
        p.text(inner.left_bottom(), Align2::LEFT_BOTTOM, words, body(12.0), MUTED);

        self.sequences[which] = slots;
        self.decks[d].drag = drag;
        if changed {
            save_sequences(&self.sequences);
            // Both decks may be playing this sequence.
            for deck in 0..DECKS {
                self.pattern_changed(deck);
            }
        }
        if let Some(i) = go_to {
            self.decks[d].pattern = LIBRARY.len() + i;
            self.decks[d].drag = None;
            self.pattern_changed(d);
        }
    }

    /// Open a file picker for a record, a pad's sound or the backing track.
    fn browse(&mut self, target: Target) {
        if self.picking {
            return;
        }
        self.picking = true;
        let answer = self.picked.0.clone();
        let title = match target {
            Target::Deck(d) => format!("Load a record onto Deck {}", DECK_NAME[d]),
            Target::Pad(d, k) => format!("Load a sound onto pad {} of Deck {}", k + 1, DECK_NAME[d]),
            Target::Backing => "Load a backing track".to_string(),
        };
        // The picker waits for the user, so it has a thread of its own and the decks keep running.
        std::thread::spawn(move || {
            let file = rfd::FileDialog::new().set_title(title).add_filter("MP3 and WAV audio", &["mp3", "wav"]).pick_file();
            let _ = answer.send((Some(target), file));
        });
    }

    /// Open a file picker to add tracks to the record box.
    fn browse_records(&mut self) {
        if self.picking {
            return;
        }
        self.picking = true;
        let answer = self.picked.0.clone();
        std::thread::spawn(move || {
            let files = rfd::FileDialog::new().set_title("Add tracks to the record box").add_filter("MP3 and WAV audio", &["mp3", "wav"]).pick_files();
            for file in files.unwrap_or_default() {
                let _ = answer.send((None, Some(file)));
            }
            let _ = answer.send((None, None));
        });
    }

    /// The record box, shown in place of the decks: one list for both decks. Each track has
    /// an A and a B button, lit when the track is on that deck.
    fn records_ui(&mut self, ui: &mut egui::Ui, area: Rect) {
        let p = ui.painter().clone();
        glass(&p, area);
        let inner = area.shrink(18.0);
        p.text(inner.left_top() + Vec2::new(0.0, 4.0), Align2::LEFT_TOP, "Record box", display(22.0), BONE);
        let done = Rect::from_min_size(Pos2::new(inner.right() - 120.0, inner.top()), Vec2::new(120.0, 42.0));
        let add = Rect::from_min_size(Pos2::new(done.left() - 146.0, inner.top()), Vec2::new(138.0, 42.0));
        if button(ui, done, "box-done", "done|Done|Back to the decks", display(14.0), BONE, WALL) {
            self.box_open = false;
        }
        if quiet_button(ui, add, "box-add", "load|Add files|Add MP3 or WAV files to the record box", true) {
            self.browse_records();
        }
        p.text(inner.left_top() + Vec2::new(0.0, 40.0), Align2::LEFT_TOP, "Press A or B to put a track on that deck. A lit letter shows where it is now.", body(13.0), MUTED);

        let top = inner.top() + 76.0;
        let foot = inner.bottom() - 48.0;
        let row_h = 50.0;
        let rows = (((foot - top) / row_h) as usize).max(1);
        let pages = self.records.len().div_ceil(rows).max(1);
        let page = self.box_page.min(pages - 1);
        let (mut load, mut remove) = (None, None);
        if self.records.is_empty() {
            p.text(Pos2::new(inner.left(), top + 8.0), Align2::LEFT_TOP, "Nothing here yet. Press Add files and choose your tracks.", body(13.0), MUTED);
        }
        for (n, i) in (page * rows..self.records.len().min((page + 1) * rows)).enumerate() {
            let row = Rect::from_min_size(Pos2::new(inner.left(), top + row_h * n as f32), Vec2::new(inner.width(), row_h - 6.0));
            let out = Rect::from_min_max(Pos2::new(row.right() - 46.0, row.top()), row.max);
            let on: [bool; DECKS] = std::array::from_fn(|d| self.deck_file[d].as_ref() == Some(&self.records[i]));
            let mut right = out.left() - 6.0;
            for d in (0..DECKS).rev() {
                let cell = Rect::from_min_max(Pos2::new(right - 84.0, row.top()), Pos2::new(right, row.bottom()));
                right = cell.left() - 6.0;
                let face = format!("|{}|Put this on Deck {}", DECK_NAME[d], DECK_NAME[d]);
                if button(ui, cell, ("box-deck", d, i), &face, display(16.0), if on[d] { DECK_COLOR[d] } else { QUIET }, if on[d] { WALL } else { DECK_COLOR[d] }) {
                    load = Some((d, i));
                }
            }
            let main = Rect::from_min_max(row.min, Pos2::new(right, row.bottom()));
            let name = self.records[i].file_stem().map_or("Track".into(), |s| s.to_string_lossy().into_owned());
            p.rect_filled(main, 6.0, QUIET);
            p.rect_stroke(main, 6.0, Stroke::new(1.0_f32, Color32::from_white_alpha(30)));
            let where_now = match on {
                [true, true] => "On both decks",
                [true, false] => "On Deck A",
                [false, true] => "On Deck B",
                _ => "",
            };
            p.text(main.right_center() - Vec2::new(12.0, 0.0), Align2::RIGHT_CENTER, where_now, body(12.0), MUTED);
            let clip = Rect::from_min_max(main.min, Pos2::new(main.right() - if where_now.is_empty() { 8.0 } else { 120.0 }, main.bottom()));
            p.with_clip_rect(clip).text(main.left_center() + Vec2::new(12.0, 0.0), Align2::LEFT_CENTER, &name, display(14.0), BONE);
            if quiet_button(ui, out, ("box-out", i), "clear||Take this out of the record box. The file is not deleted", false) {
                remove = Some(i);
            }
        }
        let pager = Rect::from_min_max(Pos2::new(inner.left(), inner.bottom() - 40.0), inner.max);
        if pages > 1 {
            let back = Rect::from_min_size(pager.min, Vec2::new(60.0, pager.height()));
            let forward = Rect::from_min_max(Pos2::new(pager.right() - 60.0, pager.top()), pager.max);
            if quiet_button(ui, back, "box-back", "prev||Previous page", false) {
                self.box_page = page.saturating_sub(1);
            }
            if quiet_button(ui, forward, "box-on", "next||Next page", false) {
                self.box_page = (page + 1).min(pages - 1);
            }
            p.text(pager.center(), Align2::CENTER_CENTER, format!("Page {} of {pages}", page + 1), body(12.0), MUTED);
        }
        if let Some((d, i)) = load {
            let file = self.records[i].clone();
            self.open(Target::Deck(d), file);
        } else if let Some(i) = remove {
            self.records.remove(i);
            save_records(&self.records);
        }
    }

    fn press_pad(&mut self, d: usize, k: usize) {
        if self.decks[d].pad_loading {
            self.decks[d].pad_loading = false;
            self.browse(Target::Pad(d, k));
            return;
        }
        if self.decks[d].pads[k].is_none() {
            return;
        }
        if !self.decks[d].scratch_pads {
            self.send(Command::PadTrigger(d, k));
            return;
        }
        let next = if self.decks[d].on_platter == Some(k) { None } else { Some(k) };
        self.set_platter(d, next);
    }

    fn set_platter(&mut self, d: usize, pad: Option<usize>) {
        self.decks[d].on_platter = pad;
        self.send(Command::Platter(d, pad));
        self.refresh(d);
    }

    fn now(&self, d: usize) -> Now {
        let s = &self.audio.shared.decks[d];
        Now {
            position: f64::from_bits(s.position.load(Relaxed)) as f32,
            rate: f32::from_bits(s.rate.load(Relaxed)),
            playing: s.playing.load(Relaxed),
            sounding: s.sounding.load(Relaxed),
            pattern: s.pattern.load(Relaxed),
            pattern_progress: f32::from_bits(s.pattern_progress.load(Relaxed)),
        }
    }

    // ---------- setters shared by the mouse and by fingers ----------

    fn set_pitch(&mut self, d: usize, percent: f32) {
        self.decks[d].pitch = percent;
        self.send(Command::Pitch(d, 1.0 + percent / 100.0));
    }

    fn set_volume(&mut self, d: usize, volume: f32) {
        self.volume[d] = volume;
        self.send(Command::Volume(d, volume));
    }

    fn set_crossfader(&mut self, x: f32) {
        self.crossfader = x;
        self.send(Command::Crossfader(x));
    }

    fn set_backing_volume(&mut self, volume: f32) {
        self.backing.volume = volume;
        self.send(Command::BackingVolume(volume));
    }

    fn step_pattern(&mut self, d: usize, forward: bool) {
        let count = LIBRARY.len() + SEQUENCES;
        self.decks[d].pattern = (self.decks[d].pattern + if forward { 1 } else { count - 1 }) % count;
        self.pattern_changed(d);
    }

    // ---------- MIDI ----------

    /// Take in what the controllers sent: teach a control if one is being taught, otherwise act on it.
    fn midi_poll(&mut self) {
        use midi::Shape;
        for m in self.midi.poll() {
            self.midi_last = Some(m);
            if let Some(action) = self.midi_learning {
                let fits = match action.shape() {
                    Shape::Fader | Shape::Turn => !m.note,
                    Shape::Touch => m.note && m.value > 0,
                    Shape::Button => (m.note && m.value > 0) || (!m.note && m.value >= 64),
                };
                if fits {
                    self.midi_map.set(action, midi::Bind { note: m.note, channel: m.channel, number: m.number, flip: false });
                    self.midi_map.save();
                    self.midi_learning = None;
                }
                continue;
            }
            if let Some((action, bind)) = self.midi_map.matching(&m) {
                self.midi_act(action, bind, m);
            }
        }
        // A platter with no touch sensor lets go of the record once it stops turning.
        for d in 0..DECKS {
            let still = self.midi_turned[d].map_or(true, |t| t.elapsed() > std::time::Duration::from_millis(120));
            if self.midi_hand[d] && !self.midi_touch[d] && still {
                self.midi_hand[d] = false;
                self.send(Command::ScratchEnd(d));
            }
        }
    }

    fn midi_act(&mut self, action: midi::Action, bind: midi::Bind, m: midi::Message) {
        use midi::Action;
        let down = if m.note { m.value > 0 } else { m.value >= 64 };
        let x = if bind.flip { 1.0 - m.value as f32 / 127.0 } else { m.value as f32 / 127.0 };
        match action {
            Action::Start(d) if down => self.toggle(d),
            Action::Cue(d) if down => self.send(Command::Seek(d, 0.0)),
            Action::Sync(d) if down => self.sync(d),
            Action::Scratch(d) if down => self.toggle_pattern(d),
            Action::PrevScratch(d) if down => self.step_pattern(d, false),
            Action::NextScratch(d) if down => self.step_pattern(d, true),
            Action::Jog(d) => {
                // The wheel sends how far it moved since last time: 1 to 63 one way, 127 down to 64 the other.
                let mut steps = if m.value >= 64 { m.value as f32 - 128.0 } else { m.value as f32 };
                if bind.flip {
                    steps = -steps;
                }
                if steps != 0.0 {
                    if !self.midi_hand[d] {
                        self.midi_hand[d] = true;
                        self.send(Command::ScratchBegin(d));
                    }
                    self.send(Command::ScratchMove(d, (steps / self.midi_map.ticks * REV_S) as f64));
                    self.midi_turned[d] = Some(std::time::Instant::now());
                }
            }
            Action::JogTouch(d) => {
                self.midi_touch[d] = down;
                if down && !self.midi_hand[d] {
                    self.midi_hand[d] = true;
                    self.send(Command::ScratchBegin(d));
                } else if !down && self.midi_hand[d] {
                    self.midi_hand[d] = false;
                    self.send(Command::ScratchEnd(d));
                }
            }
            Action::Pitch(d) => self.set_pitch(d, PITCH_TOP + (PITCH_BOTTOM - PITCH_TOP) * x),
            Action::PitchDown(d) if down => self.set_pitch(d, (self.decks[d].pitch - 0.5).max(PITCH_TOP)),
            Action::PitchUp(d) if down => self.set_pitch(d, (self.decks[d].pitch + 0.5).min(PITCH_BOTTOM)),
            Action::Volume(d) => self.set_volume(d, x),
            Action::Pad(d, k) if down => self.press_pad(d, k),
            Action::Crossfader => self.set_crossfader(x),
            Action::BackingStart if down => self.toggle_backing(),
            Action::BackingVolume => self.set_backing_volume(x),
            _ => {}
        }
    }

    /// One control on the MIDI screen: press it, then move the control on the controller.
    fn midi_row(&mut self, ui: &mut egui::Ui, row: Rect, action: midi::Action) {
        use midi::Shape;
        let p = ui.painter().clone();
        let key = action.key();
        let bind = self.midi_map.get(action);
        let learning = self.midi_learning == Some(action);
        let can_flip = matches!(action.shape(), Shape::Fader | Shape::Turn);
        let clear = Rect::from_min_max(Pos2::new(row.right() - 38.0, row.top()), row.max);
        let flip = Rect::from_min_max(Pos2::new(clear.left() - 56.0, row.top()), Pos2::new(clear.left() - 4.0, row.bottom()));
        let main = Rect::from_min_max(row.min, Pos2::new(if can_flip { flip.left() } else { clear.left() } - 4.0, row.bottom()));
        let resp = ui.interact(main, ui.id().with(("midi-row", &key)), Sense::click());
        p.rect_filled(main, 5.0, if learning { PRESSED } else { QUIET });
        if resp.hovered() {
            p.rect_filled(main, 5.0, Color32::from_white_alpha(16));
        }
        p.rect_stroke(main, 5.0, Stroke::new(1.0_f32, if learning { BONE } else { Color32::from_white_alpha(30) }));
        p.text(main.left_center() + Vec2::new(10.0, 0.0), Align2::LEFT_CENTER, action.name(), body(13.0), BONE);
        let words = match (learning, action.shape(), bind) {
            (true, Shape::Button, _) => "Press it now".to_string(),
            (true, Shape::Touch, _) => "Touch it now".to_string(),
            (true, _, _) => "Move it now".to_string(),
            (false, _, Some(b)) => b.words(),
            (false, _, None) => "Not set".to_string(),
        };
        p.text(main.right_center() - Vec2::new(10.0, 0.0), Align2::RIGHT_CENTER, words, body(12.0), if learning { BONE } else { MUTED });
        if resp.clicked() {
            self.midi_learning = if learning { None } else { Some(action) };
        }
        resp.on_hover_text("Press here, then use the control on your controller");
        if let Some(b) = bind {
            if can_flip && quiet_button(ui, flip, ("midi-flip", &key), "|Flip|Reverse this control's direction", b.flip) {
                self.midi_map.set(action, midi::Bind { flip: !b.flip, ..b });
                self.midi_map.save();
            }
            if quiet_button(ui, clear, ("midi-clear", &key), "close||Forget this control", false) {
                self.midi_map.clear(action);
                self.midi_map.save();
            }
        }
    }

    /// The MIDI screen, shown in place of the decks.
    fn midi_ui(&mut self, ui: &mut egui::Ui, area: Rect) {
        let p = ui.painter().clone();
        glass(&p, area);
        let inner = area.shrink(18.0);
        p.text(inner.left_top() + Vec2::new(0.0, 4.0), Align2::LEFT_TOP, "MIDI controller", display(22.0), BONE);
        let done = Rect::from_min_size(Pos2::new(inner.right() - 120.0, inner.top()), Vec2::new(120.0, 42.0));
        if button(ui, done, "midi-done", "done|Done|Back to the decks", display(14.0), BONE, WALL) {
            self.midi_open = false;
            self.midi_learning = None;
        }
        let names = self.midi.names();
        let devices = if names.is_empty() { "No MIDI controller found. Plug one in and it is picked up within a couple of seconds.".to_string() } else { format!("Listening to: {}", names.join(", ")) };
        p.text(inner.left_top() + Vec2::new(0.0, 40.0), Align2::LEFT_TOP, devices, body(13.0), if names.is_empty() { MUTED } else { BONE });
        let last = match self.midi_last {
            Some(m) => format!("Last message: {} {}, value {}, channel {}", if m.note { "note" } else { "control" }, m.number, m.value, m.channel + 1),
            None => "Nothing received yet. Move a control to check that it arrives.".to_string(),
        };
        p.text(inner.left_top() + Vec2::new(0.0, 60.0), Align2::LEFT_TOP, last, body(13.0), MUTED);

        let top = inner.top() + 94.0;
        let gap = 22.0;
        let col_w = (inner.width() - gap * 2.0) / 3.0;
        let row_h = ((inner.bottom() - top - 30.0) / 20.0).min(36.0);
        for c in 0..3 {
            let left = inner.left() + (col_w + gap) * c as f32;
            let (title, color, actions) = match c {
                0 | 1 => (format!("Deck {}", DECK_NAME[c]), DECK_COLOR[c], midi::Action::deck(c)),
                _ => ("Mixer and backing".to_string(), BONE, midi::Action::mixer()),
            };
            p.text(Pos2::new(left, top), Align2::LEFT_TOP, title, display(16.0), color);
            for (n, action) in actions.iter().enumerate() {
                let row = Rect::from_min_size(Pos2::new(left, top + 30.0 + row_h * n as f32), Vec2::new(col_w, row_h - 4.0));
                self.midi_row(ui, row, *action);
            }
            if c == 2 {
                let mut y = top + 30.0 + row_h * actions.len() as f32 + 18.0;
                p.text(Pos2::new(left, y + 20.0), Align2::LEFT_CENTER, "Platter steps in one turn", body(13.0), BONE);
                let more = Rect::from_min_size(Pos2::new(left + col_w - 44.0, y), Vec2::new(44.0, 40.0));
                let less = Rect::from_min_size(Pos2::new(more.left() - 120.0, y), Vec2::new(44.0, 40.0));
                p.text(Pos2::new((less.right() + more.left()) / 2.0, y + 20.0), Align2::CENTER_CENTER, format!("{:.0}", self.midi_map.ticks), mono(15.0), BONE);
                let step = if quiet_button(ui, less, "midi-ticks-less", "less||Fewer steps: the record moves further for the same turn", false) {
                    -16.0
                } else if quiet_button(ui, more, "midi-ticks-more", "more||More steps: the record moves less for the same turn", false) {
                    16.0
                } else {
                    0.0
                };
                if step != 0.0 {
                    self.midi_map.ticks = (self.midi_map.ticks + step).clamp(16.0, 4096.0);
                    self.midi_map.save();
                }
                y += 58.0;
                let ion = Rect::from_min_size(Pos2::new(left, y), Vec2::new(col_w, 42.0));
                if quiet_button(ui, ion, "midi-ion", "|Use the ION Discover DJ map|Replace everything here with the map for the ION Discover DJ", false) {
                    self.midi_map = midi::Map::ion();
                    self.midi_map.save();
                    self.midi_learning = None;
                }
                y += 50.0;
                let forget = Rect::from_min_size(Pos2::new(left, y), Vec2::new(col_w, 42.0));
                if quiet_button(ui, forget, "midi-forget", "clear|Forget every control|Start again with nothing set", false) {
                    self.midi_map.binds.clear();
                    self.midi_map.save();
                    self.midi_learning = None;
                }
                y += 60.0;
                let notes = "To teach a control, press its row, then press or move it on the controller. Press the row again to cancel.\n\nThe ION Discover DJ map comes from the Mixxx project's mapping for that controller. Its Reverse buttons play the deck's scratch here.";
                let galley = p.layout(notes.to_string(), body(12.5), MUTED, col_w);
                p.galley(Pos2::new(left, y), galley, MUTED);
            }
        }
    }

    /// The opening splash: the artwork large, the version and who made it. It holds for a
    /// moment, then fades to the decks; a click or a key sends it away at once.
    /// Returns how solid it is, 0 to 1.
    fn splash_ui(&mut self, ui: &mut egui::Ui, full: Rect) -> f32 {
        const HOLD_S: f32 = 2.6;
        const FADE_S: f32 = 0.5;
        let Some(since) = self.splash else { return 0.0 };
        let age = if self.snapshot.is_some() { 0.0 } else { since.elapsed().as_secs_f32() };
        let skip = ui.input(|i| i.pointer.any_pressed() || i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. })));
        if age >= HOLD_S + FADE_S || (skip && age > 0.25) {
            self.splash = None;
            return 0.0;
        }
        let solid = (1.0 - (age - HOLD_S) / FADE_S).clamp(0.0, 1.0);
        let tint = |c: Color32| c.gamma_multiply(solid);
        let p = ui.painter().clone();
        p.rect_filled(full, 0.0, Color32::from_rgba_unmultiplied(9, 8, 7, (255.0 * solid) as u8));
        let centre = full.center() - Vec2::new(0.0, full.height() * 0.06);
        glow(&p, centre, full.width() * 0.42, tint(DECK_COLOR[0]).gamma_multiply(0.10));
        glow(&p, centre + Vec2::new(full.width() * 0.12, 40.0), full.width() * 0.34, tint(DECK_COLOR[1]).gamma_multiply(0.08));
        let mut below = centre.y + 60.0;
        match &self.banner {
            Some(banner) => {
                let shape = banner.size_vec2();
                let w = (full.width() * 0.62).min((full.height() * 0.6) * shape.x / shape.y);
                let art = Rect::from_center_size(centre, Vec2::new(w, w * shape.y / shape.x));
                p.image(banner.id(), art, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), tint(Color32::WHITE));
                below = art.bottom() + 26.0;
            }
            None => {
                p.text(centre, Align2::CENTER_CENTER, "Turntablist", display(96.0), tint(BONE));
            }
        }
        p.text(Pos2::new(full.center().x, below), Align2::CENTER_TOP, "Scratch decks", display(22.0), tint(BONE));
        p.text(Pos2::new(full.center().x, below + 34.0), Align2::CENTER_TOP, concat!("Version ", env!("CARGO_PKG_VERSION")), mono(14.0), tint(MUTED));
        p.text(full.center_bottom() - Vec2::new(0.0, 40.0), Align2::CENTER_BOTTOM, "FintonLabs", display(15.0), tint(BONE));
        p.text(full.center_bottom() - Vec2::new(0.0, 20.0), Align2::CENTER_BOTTOM, "Press anything to start", body(12.0), tint(MUTED));
        solid
    }

    // ---------- fingers ----------
    //
    // The window toolkit follows one pointer, which is no good for a DJ: one
    // hand is on a record while the other works the crossfader or a pad. So
    // every finger is tracked here by its own id, against where the controls
    // were drawn last frame.

    /// True while the screen is being used by touch, so the single mouse pointer
    /// the toolkit makes up from the first finger is not acted on a second time.
    fn touching(&self) -> bool {
        self.last_touch != 0 && self.frames - self.last_touch < 30
    }

    fn touches(&mut self, ctx: &egui::Context) {
        let events: Vec<(u64, egui::TouchPhase, Pos2)> = ctx.input(|i| {
            i.raw
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Touch { id, phase, pos, .. } => Some((id.0, *phase, *pos)),
                    _ => None,
                })
                .collect()
        });
        for (id, phase, at) in events {
            self.last_touch = self.frames;
            match phase {
                egui::TouchPhase::Start => self.touch_down(id, at),
                egui::TouchPhase::Move => self.touch_move(id, at),
                egui::TouchPhase::End | egui::TouchPhase::Cancel => self.touch_up(id),
            }
        }
    }

    fn touch_down(&mut self, id: u64, at: Pos2) {
        if self.splash.is_some() {
            self.splash = None;
            return;
        }
        if self.midi_open || self.box_open {
            return;
        }
        // Things that act the moment they are touched.
        for d in 0..DECKS {
            if let Some(k) = self.pad_rects[d].iter().position(|r| r.contains(at)) {
                self.active = d;
                self.press_pad(d, k);
                return;
            }
            if self.start_rects[d].contains(at) {
                self.active = d;
                self.toggle(d);
                return;
            }
            if self.run_rects[d].contains(at) {
                self.active = d;
                self.toggle_pattern(d);
                return;
            }
        }
        if self.backing_start_rect.contains(at) {
            self.toggle_backing();
            return;
        }
        // Things a finger takes hold of and moves.
        let on_deck = (0..DECKS).find_map(|d| {
            let loaded = self.decks[d].shown().is_some();
            if self.pitch_rects[d].contains(at) {
                Some(Grab::Pitch(d))
            } else if self.volume_rects[d].contains(at) {
                Some(Grab::Volume(d))
            } else if loaded && !self.decks[d].seq_editing && !self.decks[d].label_picking && (at - self.platter_at[d]).length() <= self.platter_r[d] {
                Some(Grab::Platter(d))
            } else if loaded && self.wave_rects[d].contains(at) {
                Some(Grab::Wave(d))
            } else {
                None
            }
        });
        let grab = on_deck.or_else(|| {
            if self.cross_rect.contains(at) {
                Some(Grab::Crossfader)
            } else if self.backing_volume_rect.contains(at) {
                Some(Grab::BackingVolume)
            } else {
                None
            }
        });
        let Some(grab) = grab else { return };
        if let Grab::Platter(d) | Grab::Wave(d) = grab {
            // One hand per record.
            if self.fingers.iter().any(|f| matches!(f.grab, Grab::Platter(x) | Grab::Wave(x) if x == d)) {
                return;
            }
            self.active = d;
            self.send(Command::ScratchBegin(d));
        }
        self.fingers.push(Finger { id, grab, last: at });
        self.touch_move(id, at);
    }

    fn touch_move(&mut self, id: u64, at: Pos2) {
        let Some(i) = self.fingers.iter().position(|f| f.id == id) else { return };
        let Finger { grab, last, .. } = self.fingers[i];
        self.fingers[i].last = at;
        match grab {
            Grab::Platter(d) => {
                let c = self.platter_at[d];
                let mut turn = (at - c).angle() - (last - c).angle();
                if turn > PI {
                    turn -= TAU;
                } else if turn < -PI {
                    turn += TAU;
                }
                if turn != 0.0 {
                    self.send(Command::ScratchMove(d, (turn / TAU * REV_S) as f64));
                }
            }
            Grab::Wave(d) => {
                let seconds = -(at.x - last.x) / WAVE_PX_PER_S;
                if seconds != 0.0 {
                    self.send(Command::ScratchMove(d, seconds as f64));
                }
            }
            Grab::Pitch(d) => self.set_pitch(d, fader_value(self.pitch_rects[d], true, PITCH_BOTTOM, PITCH_TOP, at)),
            Grab::Volume(d) => self.set_volume(d, fader_value(self.volume_rects[d], true, 0.0, 1.0, at)),
            Grab::Crossfader => self.set_crossfader(fader_value(self.cross_rect, false, 0.0, 1.0, at)),
            Grab::BackingVolume => self.set_backing_volume(fader_value(self.backing_volume_rect, false, 0.0, 1.0, at)),
        }
    }

    fn touch_up(&mut self, id: u64) {
        let Some(i) = self.fingers.iter().position(|f| f.id == id) else { return };
        let finger = self.fingers.swap_remove(i);
        if let Grab::Platter(d) | Grab::Wave(d) = finger.grab {
            self.send(Command::ScratchEnd(d));
        }
    }

    // ---------- drawing ----------

    /// One deck's waveform strip. Drag sideways to scratch.
    fn wave_ui(&mut self, ui: &mut egui::Ui, d: usize, r: Rect, now: Now) {
        let resp = ui.interact(r, ui.id().with(("wave", d)), Sense::drag());
        self.wave_rects[d] = r;
        let p = ui.painter().with_clip_rect(r);
        let color = DECK_COLOR[d];
        p.rect_filled(r, 8.0, if sl() { Color32::from_rgb(16, 16, 18) } else { Color32::from_black_alpha(150) });
        let deck = &self.decks[d];
        let mid = r.center().y;
        if let Some(sound) = deck.shown() {
            let looping = deck.looping || deck.on_platter.is_some();
            let body_ink = Color32::from_rgba_unmultiplied(232, 224, 208, 80);
            let mut x = r.left() + 1.0;
            while x < r.right() - 1.0 {
                let mut t = now.position + (x - r.center().x) / WAVE_PX_PER_S;
                if looping && sound.duration > 0.0 {
                    t = t.rem_euclid(sound.duration);
                }
                if t >= 0.0 {
                    if let Some(peak) = sound.peaks.get((t * BUCKETS) as usize) {
                        // What has gone past the needle is dimmer than what is coming.
                        let fade = if x < r.center().x { 0.45 } else { 1.0 };
                        let h = (peak * r.height() * 0.46).max(0.5);
                        p.line_segment([Pos2::new(x, mid - h), Pos2::new(x, mid + h)], Stroke::new(1.0_f32, body_ink.gamma_multiply(fade)));
                        let core = h * 0.5;
                        p.line_segment([Pos2::new(x, mid - core), Pos2::new(x, mid + core)], Stroke::new(1.0_f32, color.gamma_multiply(fade)));
                    }
                }
                x += 1.0;
            }
        } else {
            p.line_segment([Pos2::new(r.left(), mid), Pos2::new(r.right(), mid)], Stroke::new(1.0_f32, Color32::from_white_alpha(30)));
        }
        // The needle, with a little light around it.
        let needle = Rect::from_center_size(r.center(), Vec2::new(2.0, r.height()));
        p.rect_filled(needle.expand2(Vec2::new(5.0, 0.0)), 0.0, Color32::from_white_alpha(14));
        p.rect_filled(needle.expand2(Vec2::new(2.0, 0.0)), 0.0, Color32::from_white_alpha(26));
        p.rect_filled(needle, 0.0, BONE);
        ui.painter().rect_stroke(r, 8.0, Stroke::new(1.0_f32, Color32::from_white_alpha(24)));

        if self.touching() {
            return;
        }
        if resp.drag_started() {
            self.active = d;
            self.send(Command::ScratchBegin(d));
            self.decks[d].last_wave_x = resp.interact_pointer_pos().map(|at| at.x);
        }
        if resp.dragged() {
            if let (Some(at), Some(last)) = (resp.interact_pointer_pos(), self.decks[d].last_wave_x) {
                let seconds = -(at.x - last) / WAVE_PX_PER_S;
                if seconds != 0.0 {
                    self.send(Command::ScratchMove(d, seconds as f64));
                }
                self.decks[d].last_wave_x = Some(at.x);
            }
        }
        if resp.drag_stopped() {
            self.decks[d].last_wave_x = None;
            self.send(Command::ScratchEnd(d));
        }
    }

    fn platter_ui(&mut self, ui: &mut egui::Ui, d: usize, c: Pos2, side: f32, now: Now) {
        let resp = ui.interact(Rect::from_center_size(c, Vec2::splat(side)), ui.id().with(("platter", d)), Sense::drag());
        let p = ui.painter().clone();
        let color = DECK_COLOR[d];
        let radius = side * 0.5 - 4.0;
        self.platter_at[d] = c;
        self.platter_r[d] = radius;

        // Shadow under the platter, then the platter and its strobe dots.
        glow(&p, c + Vec2::new(0.0, radius * 0.07), radius * 1.16, Color32::from_black_alpha(210));
        if sl() {
            // A cast aluminium platter: a bright top edge, a bevel carrying four rows of
            // strobe dots, and a red lamp at the lower left that lights the dots passing it.
            let lamp_at = PI * 0.75;
            let pod = c + Vec2::angled(lamp_at) * radius * 1.075;
            p.circle_filled(pod, radius * 0.06, Color32::from_rgb(30, 30, 32));
            p.circle_stroke(pod, radius * 0.06, Stroke::new(1.0_f32, Color32::from_white_alpha(40)));
            p.circle_filled(c, radius, SILVER);
            p.circle_stroke(c, radius * 0.962, Stroke::new(radius * 0.072, Color32::from_rgb(128, 130, 134)));
            p.circle_stroke(c, radius, Stroke::new(1.5_f32, Color32::from_white_alpha(150)));
            for (row, count) in [186_u32, 180, 174, 168].into_iter().enumerate() {
                let at = radius * (0.989 - row as f32 * 0.0178);
                for i in 0..count {
                    let a = i as f32 * TAU / count as f32;
                    let near = 1.0 - ((a - lamp_at).abs() / 0.42).min(1.0);
                    let dot = if near > 0.0 { Color32::from_rgb(60 + (195.0 * near) as u8, 44 + (40.0 * near) as u8, 40) } else { Color32::from_rgb(44, 44, 47) };
                    p.circle_filled(c + Vec2::angled(a) * at, (radius * 0.0052).max(0.9), dot);
                }
            }
            glow(&p, c + Vec2::angled(lamp_at) * radius * 1.0, radius * 0.2, LAMP.gamma_multiply(0.3));
            p.circle_filled(pod, radius * 0.03, LAMP);
            glow(&p, pod, radius * 0.1, LAMP.gamma_multiply(0.45));
            // The rubber mat.
            p.circle_filled(c, radius * 0.925, Color32::from_rgb(15, 15, 16));
            p.circle_stroke(c, radius * 0.925, Stroke::new(1.0_f32, Color32::from_black_alpha(160)));
        }
        p.circle_filled(c, if sl() { 0.0 } else { radius }, Color32::from_rgb(40, 36, 33));
        p.circle_stroke(c, radius, Stroke::new(1.0_f32, Color32::from_white_alpha(34)));
        for i in 0..if sl() { 0 } else { 108 } {
            let a = i as f32 * TAU / 108.0;
            // The dots near the strobe lamp catch its light.
            let near = 1.0 - ((a - PI * 0.75).abs() / 0.5).min(1.0);
            let dot = if near > 0.0 { color.gamma_multiply(0.35 + 0.65 * near) } else { Color32::from_rgb(96, 90, 84) };
            p.circle_filled(c + Vec2::angled(a) * radius * 0.962, (radius * 0.0085).max(1.0), dot);
        }
        if !sl() {
            glow(&p, c + Vec2::angled(PI * 0.75) * radius * 0.97, radius * 0.22, color.gamma_multiply(0.22));
            p.circle_filled(c, radius * 0.925, Color32::from_rgb(20, 18, 17));
        }

        let deck = &self.decks[d];
        if deck.shown().is_some() {
            let vinyl = radius * 0.895;
            let label = radius * 0.34;
            p.circle_filled(c, vinyl, Color32::from_rgb(7, 6, 6));
            let mut ring = label * 1.14;
            while ring < vinyl * 0.975 {
                p.circle_stroke(c, ring, Stroke::new(1.0_f32, Color32::from_white_alpha(7)));
                ring += (radius * 0.021).max(3.0);
            }
            // Room light on the vinyl. It stays put while the record turns under it.
            for at in [-0.62, PI - 0.62] {
                sheen(&p, c, label * 1.04, vinyl, at, 0.34, 13.0);
                sheen(&p, c, label * 1.04, vinyl, at + 0.04, 0.09, 16.0);
            }
            let angle = now.position / REV_S * TAU;
            let dir = Vec2::angled(angle);
            // The strip of tape that shows where the sound starts.
            p.line_segment([c + dir * label, c + dir * vinyl * 0.985], Stroke::new(radius * 0.022, BONE));
            if let Some(art) = self.labels.get(deck.label) {
                // The artwork as a disc of triangles, turned with the record.
                const RIM: u32 = 96;
                let mut disc = Mesh::with_texture(art.id());
                let vertex = |pos: Pos2, uv: Pos2| egui::epaint::Vertex { pos, uv, color: Color32::WHITE };
                disc.vertices.push(vertex(c, Pos2::new(0.5, 0.5)));
                for i in 0..=RIM {
                    let a = i as f32 * TAU / RIM as f32;
                    // The artwork's disc stops just short of the image edge, so stay inside it.
                    let uv = Pos2::new(0.5 + a.cos() * 0.494, 0.5 + a.sin() * 0.494);
                    disc.vertices.push(vertex(c + Vec2::angled(a + angle) * label, uv));
                }
                for i in 1..=RIM {
                    disc.add_triangle(0, i, i + 1);
                }
                p.add(Shape::mesh(disc));
                // A little of the room light carries across the paper too.
                sheen(&p, c, radius * 0.03, label, -0.62, 0.4, 10.0);
            } else {
                p.circle_filled(c, label, color);
                p.circle_filled(c - dir * label * 0.62, label * 0.09, Color32::from_black_alpha(170));
            }
            p.circle_stroke(c, label, Stroke::new(1.5_f32, Color32::from_black_alpha(200)));
            if let (Some(_), Some(pad)) = (deck.on_platter, deck.shown()) {
                // A pad's sound is on the platter: say which, on a tinted tag.
                let tag = Rect::from_center_size(c + Vec2::new(0.0, radius * 0.62), Vec2::new((radius * 0.5).max(120.0), 30.0));
                p.rect_filled(tag, 15.0, Color32::from_black_alpha(190));
                p.rect_stroke(tag, 15.0, Stroke::new(1.0_f32, color.gamma_multiply(0.8)));
                p.text(tag.center(), Align2::CENTER_CENTER, format!("{} pad", pad.name), display(14.0), color);
            }
        }
        p.circle_filled(c, radius * 0.026, if sl() { SILVER } else { Color32::from_rgb(200, 194, 182) });
        p.circle_filled(c - Vec2::splat(radius * 0.007), radius * 0.011, Color32::from_white_alpha(150));

        if self.touching() {
            return;
        }
        let angle_at = |at: Pos2| (at - c).angle();
        if resp.drag_started() {
            self.active = d;
            self.send(Command::ScratchBegin(d));
            self.decks[d].last_angle = resp.interact_pointer_pos().map(angle_at);
        }
        if resp.dragged() {
            if let (Some(at), Some(last)) = (resp.interact_pointer_pos(), self.decks[d].last_angle) {
                let a = angle_at(at);
                let mut turn = a - last;
                if turn > PI {
                    turn -= TAU;
                } else if turn < -PI {
                    turn += TAU;
                }
                if turn != 0.0 {
                    self.send(Command::ScratchMove(d, (turn / TAU * REV_S) as f64));
                }
                self.decks[d].last_angle = Some(a);
            }
        }
        if resp.drag_stopped() {
            self.decks[d].last_angle = None;
            self.send(Command::ScratchEnd(d));
        }
    }

    /// One deck's column: waveform on top, controls along the bottom, and the
    /// record given all the room that is left. `mirror` puts the pitch fader on
    /// the left, so both decks keep theirs on the side nearest the mixer.
    fn deck_ui(&mut self, ui: &mut egui::Ui, d: usize, rect: Rect, now: Now, mirror: bool) {
        let p = ui.painter().clone();
        let color = DECK_COLOR[d];
        self.deck_rects[d] = rect;
        let row = |bottom: f32, height: f32| Rect::from_min_max(Pos2::new(rect.left(), bottom - height), Pos2::new(rect.right(), bottom));
        let split = |r: Rect, i: usize, n: usize, gap: f32| {
            let w = (r.width() - gap * (n - 1) as f32) / n as f32;
            Rect::from_min_size(r.min + Vec2::new((w + gap) * i as f32, 0.0), Vec2::new(w, r.height()))
        };

        self.wave_ui(ui, d, Rect::from_min_size(rect.min, Vec2::new(rect.width(), 54.0)), now);

        // Title on the left, readouts on the right, and what is on the platter between them.
        let head = Rect::from_min_size(rect.min + Vec2::new(0.0, 64.0), Vec2::new(rect.width(), 36.0));
        p.text(head.left_center(), Align2::LEFT_CENTER, format!("Deck {}", DECK_NAME[d]), display(24.0), ink());
        p.rect_filled(Rect::from_min_size(head.left_bottom() + Vec2::new(0.0, 1.0), Vec2::new(94.0, 3.0)), 1.0, color);
        let duration = self.decks[d].shown().map_or(0.0, |s| s.duration);
        let values = [
            ("Pitch", format!("{:+.1}%", self.decks[d].pitch)),
            ("Speed", format!("{:+.2}x", now.rate)),
            ("Remaining", format!("-{}", clock(duration - now.position))),
            ("Time", clock(now.position)),
        ];
        let cell_w = 96.0;
        for (i, (name, value)) in values.iter().enumerate() {
            let right = head.right() - cell_w * i as f32;
            p.text(Pos2::new(right, head.top()), Align2::RIGHT_TOP, *name, body(11.0), soft());
            p.text(Pos2::new(right, head.bottom()), Align2::RIGHT_BOTTOM, value, mono(15.0), ink());
        }
        let load = Rect::from_min_size(Pos2::new(head.left() + 112.0, head.center().y - 17.0), Vec2::new(40.0, 34.0));
        if quiet_button(ui, load, ("load", d), "load||Open the record box", false) {
            self.active = d;
            self.box_open = true;
        }
        let status = Rect::from_min_max(Pos2::new(load.right() + 10.0, head.top()), Pos2::new(head.right() - cell_w * 4.0 - 8.0, head.bottom()));
        if status.width() > 60.0 {
            p.with_clip_rect(status).text(status.left_center(), Align2::LEFT_CENTER, &self.decks[d].status, body(12.5), soft());
        }

        // Pads: one row of eight along the bottom edge, where thumbs rest.
        let mut bottom = rect.bottom();
        let cells = row(bottom, 70.0);
        let pressed_now = ui.input(|i| i.pointer.primary_pressed()) && !self.touching();
        let mut load_pad = None;
        for k in 0..PADS {
            let cell = split(cells, k, PADS, 6.0);
            self.pad_rects[d][k] = cell;
            let resp = ui.interact(cell, ui.id().with(("pad", d, k)), Sense::click());
            let lit = now.sounding >> k & 1 == 1;
            let on_platter = self.decks[d].on_platter == Some(k);
            let name = self.decks[d].pads[k].as_ref().map_or("Empty", |s| s.name.as_str());
            // One-shots each have a colour of their own; in scratch mode the pads take the deck's.
            let tone = if self.decks[d].scratch_pads { color } else { PAD_COLOR[k % PAD_COLOR.len()] };
            if lit {
                glow(&p, cell.center(), cell.width() * 0.8, tone.gamma_multiply(0.25));
            }
            if sl() {
                p.rect_filled(cell, 7.0, Color32::from_rgb(30, 30, 33));
            }
            p.rect_filled(cell, 7.0, if lit { tone } else if on_platter { color.gamma_multiply(0.28) } else { quiet(QUIET) });
            if resp.hovered() && !lit {
                p.rect_filled(cell, 7.0, Color32::from_white_alpha(16));
            }
            let edge = if on_platter { Stroke::new(2.5_f32, color) } else { Stroke::new(1.5_f32, tone.gamma_multiply(0.8)) };
            p.rect_stroke(cell.shrink(0.75), 7.0, edge);
            if resp.secondary_clicked() {
                load_pad = Some(k);
            }
            if self.decks[d].pad_loading {
                p.rect_stroke(cell.shrink(3.0), 5.0, Stroke::new(1.5_f32, BONE));
            }
            let tip = if self.decks[d].pad_loading {
                format!("Load a sound onto pad {}", k + 1)
            } else if self.decks[d].scratch_pads { format!("{name}: puts this sound on the platter. Key {}", k + 1) } else { format!("{name}: plays once. Key {}. Right-click to load a sound", k + 1) };
            resp.clone().on_hover_text(tip);
            p.text(cell.left_top() + Vec2::new(9.0, 7.0), Align2::LEFT_TOP, (k + 1).to_string(), mono(11.0), if lit { WALL } else { MUTED });
            p.with_clip_rect(cell.shrink(4.0)).text(cell.left_bottom() + Vec2::new(9.0, -8.0), Align2::LEFT_BOTTOM, name, display(14.0), if lit { WALL } else { BONE });
            // Fire on press, not release, so a pad is as quick as a drum.
            if pressed_now && resp.contains_pointer() {
                self.active = d;
                self.press_pad(d, k);
            }
        }
        if let Some(k) = load_pad {
            self.browse(Target::Pad(d, k));
        }
        bottom -= 70.0 + 10.0;

        // Start, the pad switch and the smaller buttons share one tall row.
        let actions = row(bottom, 64.0);
        let start = Rect::from_min_size(actions.min, Vec2::new(actions.width() * 0.36, actions.height()));
        self.start_rects[d] = start;
        let playing = self.decks[d].want_playing;
        if playing {
            p.rect_filled(start.expand(4.0), 10.0, color.gamma_multiply(0.18));
        }
        let (start_fill, start_ink) = match (sl(), playing) {
            (true, true) => (Color32::from_rgb(196, 40, 28), BONE),
            (true, false) => (Color32::from_rgb(40, 40, 43), BONE),
            (false, true) => (color, WALL),
            (false, false) => (BONE, WALL),
        };
        let start_pressed = button(ui, start, ("start", d), if playing { "stop|Stop|Stop the record" } else { "play|Start|Start the record" }, display(22.0), start_fill, start_ink);
        if sl() {
            p.rect_stroke(start.shrink(1.0), 6.0, Stroke::new(2.0_f32, SILVER));
        }
        if start_pressed && !self.touching() {
            self.active = d;
            self.toggle(d);
        }
        let rest = Rect::from_min_max(Pos2::new(start.right() + 10.0, actions.top()), actions.max);
        let tools = Rect::from_min_max(Pos2::new(rest.right() - 50.0 * 4.0 - 18.0, rest.top()), rest.max);
        let pads_area = Rect::from_min_max(rest.min, Pos2::new(tools.left() - 10.0, rest.bottom()));
        p.text(pads_area.left_top() + Vec2::new(0.0, 1.0), Align2::LEFT_TOP, "Pads", display(14.0), ink());
        let arming = self.decks[d].pad_loading;
        let arm = Rect::from_min_max(Pos2::new(pads_area.left() + 48.0, pads_area.top() - 2.0), Pos2::new(pads_area.right(), pads_area.top() + 20.0));
        if button(ui, arm, ("pad-load", d), if arming { "load|Now press a pad|Press the pad to load a sound onto, or press here to cancel" } else { "load|Load|Load a sound onto a pad from a file (MP3 or WAV)" }, body(11.5), if arming { color } else { QUIET }, if arming { WALL } else { BONE }) {
            self.decks[d].pad_loading = !arming;
        }
        let mut scratch = self.decks[d].scratch_pads;
        let mode = Rect::from_min_max(Pos2::new(pads_area.left(), pads_area.top() + 24.0), pads_area.max);
        if switch(ui, mode, ("pad-mode", d), ["One-shot", "Scratch"], &mut scratch) {
            self.decks[d].scratch_pads = scratch;
            // Leaving scratch mode puts the record back.
            if !scratch && self.decks[d].on_platter.is_some() {
                self.set_platter(d, None);
            }
        }
        if button(ui, split(tools, 0, 4, 6.0), ("sync", d), "|Sync|Match this deck's tempo and beat to the master", display(13.0), QUIET, BONE) {
            self.active = d;
            self.sync(d);
        }
        if quiet_button(ui, split(tools, 1, 4, 6.0), ("loop", d), "loop||Loop: the record plays round and round", self.decks[d].looping) {
            self.decks[d].looping = !self.decks[d].looping;
            self.send(Command::Loop(d, self.decks[d].looping));
        }
        if quiet_button(ui, split(tools, 2, 4, 6.0), ("practice", d), "practice||Load the practice record", false) {
            self.load_practice(d);
        }
        if quiet_button(ui, split(tools, 3, 4, 6.0), ("label", d), "label||Choose the record label", self.decks[d].label_picking) && !self.labels.is_empty() {
            self.decks[d].label_picking = !self.decks[d].label_picking;
        }
        bottom -= 64.0 + 12.0;

        // Programmed scratches: choose one, see its shape, and let the engine play it on whatever is on the platter.
        let strip = row(bottom, 60.0);
        let side_w = 46.0;
        let run_w = (strip.width() * 0.2).clamp(96.0, 170.0);
        let prev = Rect::from_min_size(strip.min, Vec2::new(side_w, strip.height()));
        let run = Rect::from_min_max(Pos2::new(strip.right() - run_w, strip.top()), strip.max);
        let once = Rect::from_min_max(Pos2::new(run.left() - 6.0 - side_w, strip.top()), Pos2::new(run.left() - 6.0, strip.bottom()));
        let seq_button = Rect::from_min_max(Pos2::new(once.left() - 6.0 - side_w, strip.top()), Pos2::new(once.left() - 6.0, strip.bottom()));
        let next = Rect::from_min_max(Pos2::new(seq_button.left() - 6.0 - side_w, strip.top()), Pos2::new(seq_button.left() - 6.0, strip.bottom()));
        let graph = Rect::from_min_max(Pos2::new(prev.right() + 6.0, strip.top()), Pos2::new(next.left() - 6.0, strip.bottom()));
        // One past the library is the deck's own sequence.
        if quiet_button(ui, prev, ("pattern-prev", d), "prev||Previous scratch", false) {
            self.step_pattern(d, false);
        }
        if quiet_button(ui, next, ("pattern-next", d), "next||Next scratch", false) {
            self.step_pattern(d, true);
        }
        if quiet_button(ui, once, ("pattern-once", d), if self.decks[d].pattern_once { "once||Plays once. Press to make it repeat" } else { "loop||Repeats. Press to make it play once" }, false) {
            self.decks[d].pattern_once = !self.decks[d].pattern_once;
            self.pattern_changed(d);
        }
        // The deck's own sequence has a button of its own: one press goes to it and opens its editor.
        if self.decks[d].pattern < LIBRARY.len() {
            self.decks[d].seq_editing = false;
        }
        let open = self.decks[d].seq_editing;
        let on_sequence = self.decks[d].pattern >= LIBRARY.len();
        if quiet_button(ui, seq_button, ("pattern-edit", d), if open { "done||Close the sequence editor" } else { "sequence||Sequences: build a scratch from moves" }, on_sequence) {
            if on_sequence {
                self.decks[d].seq_editing = !open;
            } else {
                self.decks[d].pattern = LIBRARY.len() + self.decks[d].seq_pick.min(SEQUENCES - 1);
                self.decks[d].seq_editing = true;
                self.pattern_changed(d);
            }
            self.decks[d].label_picking = false;
        }
        let custom = self.decks[d].pattern >= LIBRARY.len();
        if custom {
            self.decks[d].seq_pick = self.sequence_of(d);
        }
        self.run_rects[d] = run;
        if now.pattern {
            p.rect_filled(run.expand(4.0), 10.0, color.gamma_multiply(0.18));
        }
        if button(ui, run, ("pattern-run", d), if now.pattern { "stop|Stop|Stop the scratch" } else { "scratch|Scratch|Play this scratch on whatever is on the platter" }, display(17.0), if now.pattern { color } else { PRESSED }, if now.pattern { WALL } else { BONE }) && !self.touching() {
            self.active = d;
            self.toggle_pattern(d);
        }
        {
            // The shape of the scratch: the line is the record hand, the dark bands are the fader closed.
            let index = self.decks[d].pattern;
            let version = self.decks[d].seq_version;
            if self.decks[d].pattern_shape.as_ref().map(|s| (s.0, s.1)) != Some((index, version)) {
                self.decks[d].pattern_shape = Some((index, version, Box::new(self.deck_pattern(d))));
            }
            let (name, about) = if custom { (format!("Sequence {}", self.sequence_of(d) + 1), self.sequence_words(d)) } else { (LIBRARY[index].name.to_string(), LIBRARY[index].about.to_string()) };
            let shape = &self.decks[d].pattern_shape.as_ref().expect("just set").2;
            let q = p.with_clip_rect(graph);
            q.rect_filled(graph, 7.0, if sl() { Color32::from_rgb(16, 16, 18) } else { Color32::from_black_alpha(150) });
            let plot = graph.shrink2(Vec2::new(8.0, 8.0));
            let x_of = |beat: f32| plot.left() + plot.width() * beat / shape.beats.max(1e-3);
            let reach = shape.reach().max(1e-3);
            for beat in 1..shape.beats as usize {
                let x = x_of(beat as f32);
                q.line_segment([Pos2::new(x, graph.top()), Pos2::new(x, graph.bottom())], Stroke::new(1.0_f32, Color32::from_white_alpha(14)));
            }
            let steps = (plot.width() / 2.0).max(8.0) as usize;
            let line: Vec<Pos2> = (0..=steps)
                .map(|i| {
                    let beat = shape.beats * i as f32 / steps as f32;
                    Pos2::new(x_of(beat), plot.bottom() - plot.height() * shape.position(beat) / reach)
                })
                .collect();
            q.add(Shape::line(line, Stroke::new(2.0_f32, color.gamma_multiply(0.85))));
            for cut in shape.cuts() {
                let band = Rect::from_min_max(Pos2::new(x_of(cut.0), graph.top()), Pos2::new(x_of(cut.1), graph.bottom()));
                q.rect_filled(band, 0.0, Color32::from_black_alpha(185));
            }
            if now.pattern {
                let x = x_of(now.pattern_progress.clamp(0.0, 1.0) * shape.beats);
                q.rect_filled(Rect::from_center_size(Pos2::new(x, graph.center().y), Vec2::new(2.0, graph.height())), 0.0, BONE);
            }
            // The words sit on a strip of shade so they read over the drawing.
            let name_box = q.text(graph.left_top() + Vec2::new(10.0, 6.0), Align2::LEFT_TOP, &name, display(15.0), BONE);
            q.rect_filled(name_box.expand(3.0), 3.0, Color32::from_black_alpha(150));
            q.text(graph.left_top() + Vec2::new(10.0, 6.0), Align2::LEFT_TOP, &name, display(15.0), BONE);
            let about_box = q.text(graph.left_bottom() + Vec2::new(10.0, -6.0), Align2::LEFT_BOTTOM, &about, body(11.5), MUTED);
            q.rect_filled(about_box.expand(3.0), 3.0, Color32::from_black_alpha(170));
            q.text(graph.left_bottom() + Vec2::new(10.0, -6.0), Align2::LEFT_BOTTOM, &about, body(11.5), BONE.gamma_multiply(0.85));
            p.rect_stroke(graph, 7.0, Stroke::new(1.0_f32, Color32::from_white_alpha(24)));
        }
        bottom -= 60.0 + 12.0;

        // The record, with the pitch fader standing beside it like on a real deck.
        let top = head.bottom() + 12.0;
        let lane = 60.0;
        let room = if mirror {
            Rect::from_min_max(Pos2::new(rect.left() + lane, top), Pos2::new(rect.right(), bottom))
        } else {
            Rect::from_min_max(Pos2::new(rect.left(), top), Pos2::new(rect.right() - lane, bottom))
        };
        let side = room.width().min(room.height()).max(120.0);
        let record_showing = !self.decks[d].label_picking && !self.decks[d].seq_editing;
        if sl() && record_showing {
            // The deck's top plate: brushed silver, lighter at the top, with a screw in each corner.
            let plate = Rect::from_min_max(Pos2::new(rect.left() - 4.0, top - 6.0), Pos2::new(rect.right() + 4.0, bottom + 4.0));
            p.rect_stroke(plate, 8.0, Stroke::new(1.0_f32, Color32::from_black_alpha(70)));
            p.rect_stroke(plate.shrink(1.0), 8.0, Stroke::new(1.0_f32, Color32::from_white_alpha(110)));
            for corner in [plate.left_top() + Vec2::new(14.0, 14.0), plate.right_top() + Vec2::new(-14.0, 14.0), plate.left_bottom() + Vec2::new(14.0, -14.0), plate.right_bottom() + Vec2::new(-14.0, -14.0)] {
                p.circle_filled(corner, 4.5, Color32::from_rgb(96, 98, 102));
                p.circle_stroke(corner, 4.5, Stroke::new(1.0_f32, Color32::from_white_alpha(110)));
                p.line_segment([corner - Vec2::new(2.6, 2.6), corner + Vec2::new(2.6, 2.6)], Stroke::new(1.0_f32, Color32::from_black_alpha(150)));
            }
        }
        if self.decks[d].label_picking {
            self.platter_r[d] = 0.0;
            self.labels_ui(ui, d, room);
        } else if self.decks[d].seq_editing {
            // The editor takes the record's place; nothing there to grab meanwhile.
            self.platter_r[d] = 0.0;
            self.sequence_ui(ui, d, room);
        } else {
            self.platter_ui(ui, d, room.center(), side, now);
            if sl() {
                // The tonearm, resting on the outer grooves. It is only a picture: touches go through to the record.
                let (c, r) = (room.center(), side * 0.5 - 4.0);
                let pivot = Pos2::new(if mirror { room.left() + 30.0 } else { room.right() - 30.0 }, room.top() + 44.0);
                let needle = c + Vec2::angled(if mirror { PI + 0.62 } else { -0.62 }) * r * 0.80;
                let along = (needle - pivot).normalized();
                let across = along.rot90();
                let shadow = Vec2::new(3.0, 6.0);
                p.line_segment([pivot + shadow, needle + shadow], Stroke::new(7.0_f32, Color32::from_black_alpha(60)));
                p.circle_filled(pivot + shadow, 30.0, Color32::from_black_alpha(50));
                p.circle_filled(pivot, 30.0, Color32::from_rgb(34, 34, 37));
                p.circle_stroke(pivot, 30.0, Stroke::new(1.5_f32, Color32::from_white_alpha(90)));
                p.circle_stroke(pivot, 21.0, Stroke::new(3.0_f32, SILVER));
                // Counterweight behind the pivot, then the arm tube, then the headshell.
                p.line_segment([pivot - along * 16.0, pivot - along * 46.0], Stroke::new(22.0_f32, Color32::from_rgb(120, 122, 127)));
                p.line_segment([pivot - along * 20.0, pivot - along * 42.0], Stroke::new(14.0_f32, Color32::from_rgb(176, 178, 182)));
                p.line_segment([pivot - along * 16.0, needle - along * 30.0], Stroke::new(6.0_f32, Color32::from_rgb(214, 216, 220)));
                p.line_segment([pivot - along * 16.0 + across * 2.0, needle - along * 30.0 + across * 2.0], Stroke::new(1.5_f32, Color32::from_black_alpha(70)));
                p.circle_filled(pivot, 9.0, Color32::from_rgb(196, 198, 202));
                p.circle_stroke(pivot, 9.0, Stroke::new(1.0_f32, Color32::from_black_alpha(140)));
                p.line_segment([needle - along * 32.0, needle + along * 6.0], Stroke::new(15.0_f32, Color32::from_rgb(30, 30, 33)));
                p.line_segment([needle - along * 32.0, needle - along * 26.0], Stroke::new(15.0_f32, SILVER));
                p.line_segment([needle - along * 6.0 + across * 7.5, needle - along * 6.0 + across * 19.0], Stroke::new(4.0_f32, Color32::from_rgb(214, 216, 220)));
            }
        }

        let lane_x = if mirror { rect.left() } else { rect.right() - lane + 4.0 };
        let travel = (side * 0.78).min(room.height() - 40.0).max(100.0);
        let slot = Rect::from_center_size(Pos2::new(lane_x + (lane - 4.0) / 2.0, room.center().y), Vec2::new(lane - 4.0, travel));
        self.pitch_rects[d] = slot;
        if sl() {
            // The pitch control sits in a black panel set into the plate.
            let panel = slot.expand2(Vec2::new(0.0, 24.0));
            p.rect_filled(panel, 6.0, Color32::from_rgb(20, 20, 22));
            p.rect_stroke(panel, 6.0, Stroke::new(1.0_f32, Color32::from_black_alpha(160)));
        }
        p.text(slot.center_top() - Vec2::new(0.0, 6.0), Align2::CENTER_BOTTOM, "slower", body(10.5), MUTED);
        p.text(slot.center_bottom() + Vec2::new(0.0, 6.0), Align2::CENTER_TOP, "faster", body(10.5), MUTED);
        // Sync can set a pitch beyond the fader's reach; the cap then rests at its end.
        let mut pitch = self.decks[d].pitch.clamp(PITCH_TOP, PITCH_BOTTOM);
        if sl() {
            // A scale down both sides of the slot, and the green light that shows the pitch is at zero.
            let cap = fader_cap(slot, true);
            let (top, bottom) = (slot.top() + cap.y / 2.0, slot.bottom() - cap.y / 2.0);
            for i in 0..=16 {
                let y = top + (bottom - top) * i as f32 / 16.0;
                let long = if i % 4 == 0 { 7.0 } else { 4.0 };
                for side in [-1.0_f32, 1.0] {
                    let x = slot.center().x + side * 9.0;
                    p.line_segment([Pos2::new(x, y), Pos2::new(x + side * long, y)], Stroke::new(1.0_f32, Color32::from_white_alpha(if i == 8 { 200 } else { 90 })));
                }
            }
            let led = Pos2::new(slot.center().x + if mirror { 20.0 } else { -20.0 }, slot.center().y);
            let zero = self.decks[d].pitch.abs() < 0.05;
            if zero {
                glow(&p, led, 12.0, Color32::from_rgb(70, 230, 110).gamma_multiply(0.5));
            }
            p.circle_filled(led, 3.2, if zero { Color32::from_rgb(90, 240, 130) } else { Color32::from_rgb(26, 50, 32) });
        }
        if fader(ui, slot, ("pitch", d), &mut pitch, PITCH_BOTTOM, PITCH_TOP, true, color, Some(0.0)) {
            self.set_pitch(d, pitch);
        }
    }

    /// The middle column: window buttons, the artwork, the mixer and the backing deck.
    fn centre_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, rect: Rect) {
        let p = ui.painter().clone();
        let mut y = rect.top();

        // The artwork. Dragging it moves the window too.
        let art_h = match &self.banner {
            Some(banner) => rect.width() * banner.size_vec2().y / banner.size_vec2().x,
            None => 60.0,
        };
        let art = Rect::from_min_size(Pos2::new(rect.left(), y), Vec2::new(rect.width(), art_h));
        match &self.banner {
            Some(banner) => {
                p.image(banner.id(), art, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            }
            None => {
                p.text(art.center(), Align2::CENTER_CENTER, "Turntablist", display(26.0), BONE);
            }
        }
        if ui.interact(art, ui.id().with("move-window"), Sense::drag()).drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        y += art_h + 6.0;

        // The backing deck sits at the bottom; the mixer takes what is between.
        let backing_h = 300.0;
        let info_h = 30.0;
        let backing = Rect::from_min_size(Pos2::new(rect.left(), rect.bottom() - info_h - backing_h), Vec2::new(rect.width(), backing_h));
        let mixer = Rect::from_min_max(Pos2::new(rect.left(), y), Pos2::new(rect.right(), backing.top() - 10.0));
        self.mixer_ui(ui, mixer);
        self.backing_ui(ui, backing);

        let block = self.audio.shared.block.load(Relaxed);
        let info = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - info_h + 6.0), rect.max);
        let q = p.with_clip_rect(info);
        q.text(info.left_top(), Align2::LEFT_TOP, &self.audio.description, body(10.5), MUTED.gamma_multiply(0.8));
        q.text(info.left_bottom(), Align2::LEFT_BOTTOM, format!("Block {block} frames, {:.1} ms", block as f32 / self.audio.sample_rate * 1000.0), body(10.5), MUTED.gamma_multiply(0.8));
    }

    fn mixer_ui(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let p = ui.painter().clone();
        if sl() { silver_sheet(&p, rect, 10.0) } else { glass(&p, rect) }
        let inner = rect.shrink(14.0);
        p.text(inner.left_top(), Align2::LEFT_TOP, "Mixer", display(18.0), ink());

        // From the bottom up: curve button, A and B, crossfader. The channel faders get the rest.
        let curve = Rect::from_min_max(Pos2::new(inner.left(), inner.bottom() - 42.0), inner.max);
        if quiet_button(ui, curve, "curve", if self.cut { "curve|Cut|Crossfader curve: opens at once. Press for smooth" } else { "curve|Smooth|Crossfader curve: fades across. Press for cut" }, self.cut) {
            self.cut = !self.cut;
            self.send(Command::CrossfaderCurve(if self.cut { Curve::Cut } else { Curve::Smooth }));
        }
        let ends_y = curve.top() - 26.0;
        p.text(Pos2::new(inner.left() + 4.0, ends_y), Align2::LEFT_TOP, "A", display(14.0), if sl() { Color32::from_rgb(190, 62, 8) } else { DECK_COLOR[0] });
        p.text(Pos2::new(inner.right() - 4.0, ends_y), Align2::RIGHT_TOP, "B", display(14.0), if sl() { Color32::from_rgb(0, 104, 100) } else { DECK_COLOR[1] });
        let cross = Rect::from_min_max(Pos2::new(inner.left(), ends_y - 60.0), Pos2::new(inner.right(), ends_y - 4.0));
        self.cross_rect = cross;
        p.text(cross.left_top() - Vec2::new(0.0, 4.0), Align2::LEFT_BOTTOM, "Crossfader", body(11.5), soft());
        // While a programmed scratch plays, the crossfader shows its cuts: it snaps away from
        // that deck when the scratch closes the fader and back when it opens. Where you left
        // it is kept, and it returns there when the scratch ends.
        let mut x = self.crossfader;
        let mut cutting = None;
        for d in 0..DECKS {
            let now = self.now(d);
            if let (true, Some((_, _, shape))) = (now.pattern, self.decks[d].pattern_shape.as_ref()) {
                cutting = Some(d);
                if shape.closed(now.pattern_progress.clamp(0.0, 1.0) * shape.beats) {
                    x = if d == 0 { 1.0 } else { 0.0 };
                }
            }
        }
        if let Some(d) = cutting {
            let tint = if sl() { ink() } else { DECK_COLOR[d] };
            p.text(cross.right_top() - Vec2::new(0.0, 4.0), Align2::RIGHT_BOTTOM, format!("Deck {} scratch", DECK_NAME[d]), body(11.5), tint);
        }
        let shown = x;
        if fader(ui, cross, "crossfader", &mut x, 0.0, 1.0, false, WALL, Some(0.5)) && (cutting.is_none() || x != shown) {
            self.set_crossfader(x);
        }

        let faders = Rect::from_min_max(inner.left_top() + Vec2::new(0.0, 34.0), Pos2::new(inner.right(), cross.top() - 48.0));
        if faders.height() < 60.0 {
            return;
        }
        for d in 0..DECKS {
            let x = if d == 0 { faders.left() + 6.0 } else { faders.right() - 62.0 };
            let slot = Rect::from_min_size(Pos2::new(x, faders.top()), Vec2::new(56.0, faders.height()));
            self.volume_rects[d] = slot;
            let mut volume = self.volume[d];
            if fader(ui, slot, ("volume", d), &mut volume, 0.0, 1.0, true, DECK_COLOR[d], None) {
                self.set_volume(d, volume);
            }
            p.text(Pos2::new(slot.center().x, faders.bottom() + 4.0), Align2::CENTER_TOP, format!("Volume {}", DECK_NAME[d]), body(11.5), soft());
        }
        // Output level, between the two channel faders.
        let level = f32::from_bits(self.audio.shared.peak.load(Relaxed)).min(1.0);
        let meter = Rect::from_center_size(faders.center(), Vec2::new(8.0, faders.height() - 30.0));
        p.rect_filled(meter, 4.0, Color32::from_black_alpha(170));
        let mut lit = meter;
        lit.set_top(meter.bottom() - meter.height() * level);
        if level > 0.01 {
            p.rect_filled(lit.expand2(Vec2::new(3.0, 0.0)), 5.0, Color32::from_white_alpha(18));
            p.rect_filled(lit, 4.0, if level > 0.9 { DECK_COLOR[0] } else { BONE });
        }
    }

    fn backing_ui(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let p = ui.painter().clone();
        self.backing_rect = rect;
        if sl() { silver_sheet(&p, rect, 10.0) } else { glass(&p, rect) }
        let inner = rect.shrink(14.0);
        let line = |y: f32, h: f32| Rect::from_min_size(Pos2::new(inner.left(), y), Vec2::new(inner.width(), h));
        let mut y = inner.top();
        p.text(Pos2::new(inner.left(), y), Align2::LEFT_TOP, "Backing", display(18.0), ink());
        y += 26.0;
        let status = line(y, 18.0);
        p.with_clip_rect(status).text(status.left_center(), Align2::LEFT_CENTER, &self.backing.status, body(12.0), soft());
        y += 18.0 + 8.0;

        let playing = self.backing.want_playing;
        let start = line(y, 52.0);
        self.backing_start_rect = start;
        if button(ui, start, "backing-start", if playing { "stop|Stop|Stop the backing track" } else { "play|Start|Start the backing track" }, display(18.0), if playing { PRESSED } else if sl() { Color32::from_rgb(40, 40, 43) } else { BONE }, if playing || sl() { BONE } else { WALL }) && !self.touching() {
            self.toggle_backing();
        }
        y += 52.0 + 10.0;

        let shared = &self.audio.shared;
        let position = f64::from_bits(shared.backing_position.load(Relaxed)) as f32;
        let duration = self.backing.sound.as_ref().map_or(0.0, |s| s.duration);
        if playing && !shared.backing_playing.load(Relaxed) && !self.backing.looping && position == 0.0 && self.frames_since_backing_start() {
            self.backing.want_playing = false;
        }
        p.text(Pos2::new(inner.left(), y), Align2::LEFT_TOP, format!("{} / {}", clock(position), clock(duration)), mono(13.0), ink());
        y += 20.0;
        let bar = line(y, 4.0);
        p.rect_filled(bar, 2.0, Color32::from_black_alpha(170));
        if duration > 0.0 {
            let mut done = bar;
            done.set_right(bar.left() + bar.width() * (position / duration).clamp(0.0, 1.0));
            p.rect_filled(done, 2.0, BONE);
        }
        y += 4.0 + 6.0;

        let slot = line(y, 46.0);
        self.backing_volume_rect = slot;
        let mut volume = self.backing.volume;
        if fader(ui, slot, "backing-volume", &mut volume, 0.0, 1.0, false, WALL, None) {
            self.set_backing_volume(volume);
        }
        y += 46.0 + 4.0;

        let buttons = line(y, 34.0);
        // Tempo for programmed scratches. The practice beat is 92.
        let tempo = line(y + 34.0 + 8.0, 40.0);
        let (less, more) = (Rect::from_min_size(tempo.min, Vec2::new(44.0, tempo.height())), Rect::from_min_max(Pos2::new(tempo.right() - 44.0, tempo.top()), tempo.max));
        if quiet_button(ui, less, "tempo-less", "less||Master tempo down 1 BPM", false) {
            self.nudge_tempo(-1.0);
        }
        if quiet_button(ui, more, "tempo-more", "more||Master tempo up 1 BPM", false) {
            self.nudge_tempo(1.0);
        }
        // The master tempo: scratches start on its beat and stay locked to it.
        let (master_bpm, following, master_name) = self.master(None);
        p.text(tempo.center() - Vec2::new(0.0, 9.0), Align2::CENTER_CENTER, format!("Master: {master_name}"), body(10.5), if following.is_some() { ink() } else { soft() });
        p.text(tempo.center() + Vec2::new(0.0, 8.0), Align2::CENTER_CENTER, format!("{master_bpm:.1} BPM"), mono(14.0), ink());
        let open = Rect::from_min_size(buttons.min, Vec2::new(44.0, buttons.height()));
        if quiet_button(ui, open, "backing-load", "load||Load a backing track from a file (MP3 or WAV)", false) {
            self.browse(Target::Backing);
        }
        let buttons = Rect::from_min_max(Pos2::new(open.right() + 6.0, buttons.top()), buttons.max);
        let left = Rect::from_min_size(buttons.min, Vec2::new(buttons.width() * 0.6 - 3.0, buttons.height()));
        let right = Rect::from_min_max(Pos2::new(left.right() + 6.0, buttons.top()), buttons.max);
        if quiet_button(ui, left, "backing-practice", "beat|Beat|Load the practice beat", false) {
            let rate = self.audio.sample_rate;
            self.set_backing(demo_track(rate), "Practice beat".into());
        }
        if quiet_button(ui, right, "backing-loop", "loop||Loop the backing track", self.backing.looping) {
            self.backing.looping = !self.backing.looping;
            self.send(Command::BackingLoop(self.backing.looping));
        }
    }

    /// The engine takes a moment to act on Start, so do not read "stopped" as "finished" straight away.
    fn frames_since_backing_start(&self) -> bool {
        self.frames > 20
    }

    /// Ask for a picture of the window once it has settled, save it, and quit.
    fn take_snapshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.snapshot.clone() else { return };
        if self.frames == 30 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
        }
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let rgba: Vec<u8> = image.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b(), 255]).collect();
            if let Err(e) = write_png(&path, image.size[0] as u32, image.size[1] as u32, &rgba) {
                eprintln!("could not save the snapshot: {e}");
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frames = self.frames.saturating_add(1);
        // Free retired tracks on this thread.
        while self.audio.retired.pop().is_ok() {}
        while let Ok((target, file)) = self.picked.1.try_recv() {
            self.picking = false;
            match (target, file) {
                (Some(target), Some(file)) => self.open(target, file),
                (None, Some(file)) => {
                    if !self.records.contains(&file) {
                        self.records.push(file);
                        save_records(&self.records);
                    }
                }
                _ => {}
            }
        }
        while let Ok(event) = self.update_events.1.try_recv() {
            self.update = match event {
                update::Event::Found(found) => update::State::Available(found),
                update::Event::Installed(version) => update::State::Ready(version),
                update::Event::Failed(why) => update::State::Failed(why),
            };
        }
        self.midi_poll();
        self.touches(ctx);

        let mut done = Vec::new();
        self.loading.retain(|(target, rx)| match rx.try_recv() {
            Ok(result) => {
                done.push((*target, result));
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => false,
        });
        for (target, result) in done {
            match (result, target) {
                (Ok((track, name)), Target::Deck(d)) => self.set_record(d, track, name, false),
                (Ok((mut track, name)), Target::Pad(d, k)) => {
                    let keep = (PAD_MAX_S * track.sample_rate) as usize;
                    track.left.truncate(keep);
                    track.right.truncate(keep);
                    self.set_pad(d, k, track, name);
                }
                (Ok((track, name)), Target::Backing) => self.set_backing(track, name),
                (Err(e), target) => {
                    if let Target::Deck(d) = target {
                        self.deck_file[d] = None;
                    }
                    self.say(target, format!("Could not open that file. {e}"));
                }
            }
        }
        // A dropped file goes to whatever it was dropped on: a pad, the backing deck or a deck.
        if let Some(path) = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone())) {
            let at = ctx.input(|i| i.pointer.latest_pos()).unwrap_or(Pos2::ZERO);
            let pad = (0..DECKS).flat_map(|d| (0..PADS).map(move |k| (d, k))).find(|&(d, k)| self.pad_rects[d][k].contains(at));
            let target = match pad {
                Some((d, k)) => Target::Pad(d, k),
                None if self.backing_rect.contains(at) => Target::Backing,
                None => Target::Deck(self.deck_rects.iter().position(|r| r.contains(at)).unwrap_or(0)),
            };
            self.open(target, path);
        }

        let now = [self.now(0), self.now(1)];
        for d in 0..DECKS {
            let deck = &mut self.decks[d];
            let at_end = deck.record.as_ref().is_some_and(|r| now[d].position >= r.duration - 0.02);
            if deck.want_playing && !now[d].playing && deck.on_platter.is_none() && at_end {
                deck.want_playing = false;
            }
        }
        let keys = ctx.input(|i| {
            let digits = [egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4, egui::Key::Num5, egui::Key::Num6, egui::Key::Num7, egui::Key::Num8];
            (i.key_pressed(egui::Key::Z), i.key_pressed(egui::Key::M), i.key_pressed(egui::Key::B), digits.iter().position(|k| i.key_pressed(*k)))
        });
        if keys.0 {
            self.toggle(0);
        }
        if keys.1 {
            self.toggle(1);
        }
        if keys.2 {
            self.toggle_backing();
        }
        if let Some(k) = keys.3 {
            self.press_pad(self.active, k);
        }

        egui::CentralPanel::default().frame(egui::Frame::none().fill(WALL)).show(ctx, |ui| {
            let full = ui.max_rect();
            let p = ui.painter().clone();

            // Backdrop: a wall that is a little warmer at the top, with each deck's colour thrown on it.
            let mut wall = Mesh::default();
            let warm = if sl() { Color32::from_rgb(14, 14, 15) } else { Color32::from_rgb(27, 21, 17) };
            wall.colored_vertex(full.left_top(), warm);
            wall.colored_vertex(full.right_top(), warm);
            wall.colored_vertex(full.right_bottom(), WALL);
            wall.colored_vertex(full.left_bottom(), WALL);
            wall.add_triangle(0, 1, 2);
            wall.add_triangle(0, 2, 3);
            p.add(Shape::mesh(wall));
            for d in 0..DECKS {
                if self.platter_at[d] != Pos2::ZERO && !sl() {
                    glow(&p, self.platter_at[d], self.platter_r[d] * 1.9, DECK_COLOR[d].gamma_multiply(0.13));
                }
            }

            // Two decks as large as the window allows, with one narrow column between them.
            // A slim dark handle in place of the title bar: drag it to move the window,
            // double-click it to fill the screen or not, and use its buttons on the right.
            let handle = Rect::from_min_size(full.min, Vec2::new(full.width(), 32.0));
            p.rect_filled(handle, 0.0, Color32::from_black_alpha(170));
            p.line_segment([handle.left_bottom(), handle.right_bottom()], Stroke::new(1.0_f32, Color32::from_white_alpha(18)));
            p.text(handle.left_center() + Vec2::new(18.0, 0.0), Align2::LEFT_CENTER, "Turntablist", display(13.0), MUTED);
            // Grip dots in the middle, to say "hold here".
            for i in -3..=3 {
                p.circle_filled(handle.center() + Vec2::new(i as f32 * 9.0, 0.0), 1.6, Color32::from_white_alpha(60));
            }
            let filled = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            let button_w = 46.0;
            let slot = |i: f32| Rect::from_min_size(Pos2::new(handle.right() - button_w * (3.0 - i), handle.top()), Vec2::new(button_w, handle.height())).shrink2(Vec2::new(3.0, 3.0));
            let midi_button = Rect::from_min_size(Pos2::new(handle.right() - button_w * 3.0 - 74.0, handle.top()), Vec2::new(68.0, handle.height())).shrink2(Vec2::new(0.0, 3.0));
            let box_button = Rect::from_min_size(Pos2::new(midi_button.left() - 112.0, midi_button.top()), Vec2::new(106.0, midi_button.height()));
            let look_button = Rect::from_min_size(Pos2::new(box_button.left() - 110.0, box_button.top()), Vec2::new(104.0, box_button.height()));
            // A button appears beside the others only when there is an update to say something about.
            let update_button = Rect::from_min_size(Pos2::new(look_button.left() - 196.0, look_button.top()), Vec2::new(190.0, look_button.height()));
            let update_face = match &self.update {
                update::State::Nothing => None,
                update::State::Available(found) => Some(format!("|Update to {}|A newer version is out. Press to fetch it; the music keeps playing", found.version)),
                update::State::Installing(version) => Some(format!("|Fetching {version}|The new version is on its way")),
                update::State::Ready(version) => Some(format!("|Restart for {version}|The new version is in place. Press to restart into it")),
                update::State::Failed(why) => Some(format!("|Update failed|{why} Press to try again next time you open Turntablist")),
            };
            let grip_end = if update_face.is_some() { update_button.left() } else { look_button.left() };
            if let Some(update_face) = update_face {
                if button(ui, update_button, "update", &update_face, body(13.0), DECK_COLOR[0], WALL) {
                    match std::mem::replace(&mut self.update, update::State::Nothing) {
                        update::State::Available(found) => {
                            let tell = self.update_events.0.clone();
                            self.update = update::State::Installing(found.version.clone());
                            std::thread::spawn(move || {
                                let _ = tell.send(match update::install(&found) {
                                    Ok(()) => update::Event::Installed(found.version),
                                    Err(why) => update::Event::Failed(why),
                                });
                            });
                        }
                        update::State::Ready(_) => {
                            update::restart();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        update::State::Installing(version) => self.update = update::State::Installing(version),
                        _ => {}
                    }
                }
            }
            let grip = Rect::from_min_max(handle.min, Pos2::new(grip_end - 6.0, handle.bottom()));
            if quiet_button(ui, look_button, "look", if sl() { "|1210 look|The SL-1210MK2 look is on. Press for the dark look" } else { "|Dark look|The dark look is on. Press for the SL-1210MK2 look" }, false) {
                SILVER_LOOK.store(!sl(), Relaxed);
                if let Some(file) = look_file() {
                    let _ = std::fs::write(file, if sl() { "1210" } else { "dark" });
                }
            }
            if quiet_button(ui, midi_button, "midi-open", "|MIDI|Set up a MIDI controller", self.midi_open) {
                self.midi_open = !self.midi_open;
                self.midi_learning = None;
                self.box_open = false;
            }
            if quiet_button(ui, box_button, "box-open", "load|Records|The record box: your tracks, for either deck", self.box_open) {
                self.box_open = !self.box_open;
                self.midi_open = false;
            }
            let held = ui.interact(grip, ui.id().with("window-handle"), Sense::click_and_drag());
            if held.double_clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!filled));
            } else if held.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if quiet_button(ui, slot(0.0), "win-min", "win-min||Minimise", false) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
            if quiet_button(ui, slot(1.0), "win-size", if filled { "win-restore||Restore" } else { "win-max||Maximise" }, false) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!filled));
            }
            if quiet_button(ui, slot(2.0), "win-close", "win-close||Close Turntablist", false) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            // With no frame to pull on, a corner to resize by when the window is not filling the screen.
            if !filled {
                let corner = Rect::from_min_max(full.max - Vec2::splat(22.0), full.max);
                for i in 1..=3 {
                    let d = i as f32 * 6.0;
                    p.line_segment([full.max - Vec2::new(d, 2.0), full.max - Vec2::new(2.0, d)], Stroke::new(1.5_f32, Color32::from_white_alpha(70)));
                }
                if ui.interact(corner, ui.id().with("window-resize"), Sense::drag()).drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(egui::ResizeDirection::SouthEast));
                }
            }

            let area = Rect::from_min_max(full.min + Vec2::new(18.0, handle.height() + 12.0), full.max - Vec2::new(18.0, 14.0));
            let (centre_w, gap) = (236.0, 22.0);
            let deck_w = (area.width() - centre_w - gap * 2.0) / 2.0;
            let deck_a = Rect::from_min_size(area.min, Vec2::new(deck_w, area.height()));
            let deck_b = Rect::from_min_size(Pos2::new(area.right() - deck_w, area.top()), Vec2::new(deck_w, area.height()));
            let centre = Rect::from_min_size(Pos2::new(deck_a.right() + gap, area.top()), Vec2::new(centre_w, area.height()));
            let covered = self.splash.is_some_and(|t| self.snapshot.is_some() || t.elapsed().as_secs_f32() < 2.6);
            if covered {
                self.platter_r = [0.0; DECKS];
            } else if self.midi_open {
                self.platter_r = [0.0; DECKS];
                self.midi_ui(ui, area);
            } else if self.box_open {
                self.platter_r = [0.0; DECKS];
                self.records_ui(ui, area);
            } else {
                if sl() {
                    // Each deck sits on a matt black plinth with a soft light along its top edge.
                    for plinth in [deck_a.expand(9.0), deck_b.expand(9.0)] {
                        silver_sheet(&p, plinth, 10.0);
                    }
                }
                self.deck_ui(ui, 0, deck_a, now[0], false);
                self.deck_ui(ui, 1, deck_b, now[1], true);
                self.centre_ui(ui, ctx, centre);
            }

            self.splash_ui(ui, full);

            let touched = ui.input(|i| if i.pointer.primary_pressed() { i.pointer.interact_pos() } else { None });
            if let Some(at) = touched {
                if let Some(d) = self.deck_rects.iter().position(|r| r.contains(at)) {
                    self.active = d;
                }
            }
        });

        self.take_snapshot(ctx);
        ctx.request_repaint();
    }
}

fn theme(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let faces: [(&str, &'static [u8]); 3] = [
        ("anybody-500", include_bytes!("../fonts/anybody-500.ttf")),
        ("anybody-800", include_bytes!("../fonts/anybody-800.ttf")),
        ("azeret-mono-500", include_bytes!("../fonts/azeret-mono-500.ttf")),
    ];
    for (name, bytes) in faces {
        fonts.font_data.insert(name.into(), egui::FontData::from_static(bytes));
    }
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "anybody-500".into());
    fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "azeret-mono-500".into());
    // The heavy cut for titles, falling back to the usual faces for anything it lacks.
    let mut display_faces = vec!["anybody-800".to_string()];
    display_faces.extend(fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default());
    fonts.families.insert(FontFamily::Name("display".into()), display_faces);
    ctx.set_fonts(fonts);

    // One look, whatever the system theme: the artwork is dark.
    let mut v = egui::Visuals::dark();
    v.panel_fill = WALL;
    v.window_fill = WALL;
    v.override_text_color = Some(BONE);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, v);
}

// ---------- a small PNG writer, so a snapshot needs no extra library ----------

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (!(crc & 1)).wrapping_add(1));
        }
    }
    !crc
}

fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) -> std::io::Result<()> {
    let row = w as usize * 4;
    let mut raw = Vec::with_capacity((row + 1) * h as usize);
    for line in rgba.chunks_exact(row) {
        raw.push(0);
        raw.extend_from_slice(line);
    }
    // Uncompressed zlib stream: fine for a one-off picture.
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65_535).peekable();
    while let Some(block) = blocks.next() {
        z.push(blocks.peek().is_none() as u8);
        z.extend_from_slice(&(block.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        z.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut header = Vec::new();
    header.extend_from_slice(&w.to_be_bytes());
    header.extend_from_slice(&h.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &header);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    std::fs::write(path, out)
}

/// Drives the real sound device with silent tracks and reports what the
/// engine did, so the audio path can be checked without a person listening.
fn selftest(audio: &mut Audio) -> Result<(), Box<dyn std::error::Error>> {
    use std::{thread::sleep, time::Duration};
    let rate = audio.sample_rate;
    let silent = |seconds: f32| {
        let frames = (rate * seconds) as usize;
        Track { left: vec![0.0; frames], right: vec![0.0; frames], sample_rate: rate }
    };
    let read = |a: &Audio, d: usize| {
        let s = &a.shared.decks[d];
        (f64::from_bits(s.position.load(Relaxed)), f32::from_bits(s.rate.load(Relaxed)))
    };
    let push = |a: &mut Audio, cmd: Command| a.commands.push(cmd).map_err(|_| "queue full");
    push(audio, Command::Load(0, silent(5.0)))?;
    push(audio, Command::Load(1, silent(5.0)))?;
    push(audio, Command::Play(0, true))?;
    sleep(Duration::from_millis(1000));
    let (p1, r1) = read(audio, 0);
    push(audio, Command::ScratchBegin(0))?;
    push(audio, Command::ScratchMove(0, -0.5))?;
    sleep(Duration::from_millis(400));
    let (p2, r2) = read(audio, 0);
    let (b_idle, _) = read(audio, 1);
    push(audio, Command::ScratchEnd(0))?;
    push(audio, Command::Pitch(1, 1.05))?;
    push(audio, Command::Play(1, true))?;
    sleep(Duration::from_millis(500));
    let (p3, r3) = read(audio, 0);
    let (b_pos, b_rate) = read(audio, 1);

    // A pad fired once, a pad put on the platter, and the backing deck.
    push(audio, Command::PadLoad(0, 2, silent(0.3)))?;
    push(audio, Command::PadLoad(1, 5, silent(0.4)))?;
    push(audio, Command::BackingLoad(silent(5.0)))?;
    push(audio, Command::PadTrigger(0, 2))?;
    push(audio, Command::Platter(1, Some(5)))?;
    push(audio, Command::BackingPlay(true))?;
    sleep(Duration::from_millis(100));
    let fired = audio.shared.decks[0].sounding.load(Relaxed);
    sleep(Duration::from_millis(500));
    let finished = audio.shared.decks[0].sounding.load(Relaxed);
    let (pad_pos, _) = read(audio, 1);
    let backing = f64::from_bits(audio.shared.backing_position.load(Relaxed));
    push(audio, Command::Platter(1, None))?;
    sleep(Duration::from_millis(100));
    let (record_pos, _) = read(audio, 1);

    let block = audio.shared.block.load(Relaxed);
    println!("device: {}", audio.description);
    println!("block: {block} frames ({:.1} ms)", block as f32 / rate * 1000.0);
    println!("deck A after 1.0 s of play: position {p1:.3} s, rate {r1:.3}");
    println!("deck A held after pulling back 0.5 s: position {p2:.3} s, rate {r2:.3}");
    println!("deck A 0.5 s after release: position {p3:.3} s, rate {r3:.3}");
    println!("deck B while idle: position {b_idle:.3} s; after 0.5 s at +5%: position {b_pos:.3} s, rate {b_rate:.3}");
    println!("pad 3 on deck A: sounding bits {fired:#b} when fired, {finished:#b} once finished");
    println!("pad 6 on deck B's platter (0.4 s long) after 0.6 s: position {pad_pos:.3} s; record back at {record_pos:.3} s");
    println!("backing deck after 0.6 s: position {backing:.3} s");
    let ok = block > 0
        && (p1 - 1.0).abs() < 0.15
        && (p2 - (p1 - 0.5)).abs() < 0.01
        && (r3 - 1.0).abs() < 0.01
        && p3 > p2 + 0.3
        && b_idle == 0.0
        && b_pos > 0.3
        && (b_rate - 1.05).abs() < 0.01
        && fired == 0b100
        && finished == 0
        && pad_pos < 0.4
        && record_pos > b_pos
        && (backing - 0.6).abs() < 0.15;
    println!("{}", if ok { "selftest passed" } else { "selftest FAILED" });
    if ok { Ok(()) } else { Err("selftest failed".into()) }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().map(PathBuf::from);
    if first.as_deref().and_then(Path::to_str) == Some("--update") {
        return update::run_from_command_line();
    }
    let mut audio = start_audio()?;
    let (file, snapshot) = match first.as_deref().and_then(Path::to_str) {
        Some("--selftest") => return selftest(&mut audio),
        Some("--snapshot") => (None, Some(args.next().map(PathBuf::from).ok_or("--snapshot needs a file name")?)),
        _ => (first, None),
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1600.0, 900.0])
            .with_min_inner_size([1180.0, 720.0])
            // No title bar: the whole screen is the instrument. The window's own buttons are in the middle column.
            .with_decorations(false)
            .with_maximized(true)
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Turntablist",
        options,
        Box::new(move |cc| {
            theme(&cc.egui_ctx);
            Ok(Box::new(App::new(&cc.egui_ctx, audio, file, snapshot)))
        }),
    )?;
    Ok(())
}
