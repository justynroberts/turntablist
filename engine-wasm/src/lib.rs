//! WebAssembly face of the engine: a plain C-style interface, so the module
//! needs no JavaScript glue and can be instantiated inside an AudioWorklet.
//! Deck arguments count from 0.

use core::ptr::{addr_of, addr_of_mut, slice_from_raw_parts_mut};
use turntablist_engine::{demo_track, pad_sample, scratch_track, Command, Curve, Engine, Track};

const MAX_BLOCK: usize = 2048;

static mut ENGINE: Option<Engine> = None;
static mut OUT_L: [f32; MAX_BLOCK] = [0.0; MAX_BLOCK];
static mut OUT_R: [f32; MAX_BLOCK] = [0.0; MAX_BLOCK];

// The worklet is single-threaded, so one engine behind a static is safe.
fn engine() -> &'static mut Engine {
    unsafe { (&mut *addr_of_mut!(ENGINE)).as_mut().expect("tt_init not called") }
}

#[no_mangle]
pub extern "C" fn tt_init(out_rate: f32) {
    unsafe { *addr_of_mut!(ENGINE) = Some(Engine::new(out_rate)) };
}

/// Reserve room for `n` samples; the caller fills it, then passes it to `tt_load`.
#[no_mangle]
pub extern "C" fn tt_alloc(n: usize) -> *mut f32 {
    Box::into_raw(vec![0.0f32; n].into_boxed_slice()) as *mut f32
}

/// Take ownership of two buffers from `tt_alloc` and put them on a deck.
///
/// # Safety
/// `left` and `right` must each come from `tt_alloc(frames)` and not be reused.
#[no_mangle]
pub unsafe extern "C" fn tt_load(deck: usize, left: *mut f32, right: *mut f32, frames: usize, rate: f32) {
    let left = Box::from_raw(slice_from_raw_parts_mut(left, frames)).into_vec();
    let right = Box::from_raw(slice_from_raw_parts_mut(right, frames)).into_vec();
    drop(engine().apply(Command::Load(deck, Track { left, right, sample_rate: rate })));
}

#[no_mangle]
pub extern "C" fn tt_play(deck: usize, on: i32) {
    engine().apply(Command::Play(deck, on != 0));
}

#[no_mangle]
pub extern "C" fn tt_pitch(deck: usize, p: f32) {
    engine().apply(Command::Pitch(deck, p));
}

#[no_mangle]
pub extern "C" fn tt_scratch_begin(deck: usize) {
    engine().apply(Command::ScratchBegin(deck));
}

#[no_mangle]
pub extern "C" fn tt_scratch_move(deck: usize, seconds: f64) {
    engine().apply(Command::ScratchMove(deck, seconds));
}

#[no_mangle]
pub extern "C" fn tt_scratch_end(deck: usize) {
    engine().apply(Command::ScratchEnd(deck));
}

#[no_mangle]
pub extern "C" fn tt_seek(deck: usize, seconds: f64) {
    engine().apply(Command::Seek(deck, seconds));
}

#[no_mangle]
pub extern "C" fn tt_loop(deck: usize, on: i32) {
    engine().apply(Command::Loop(deck, on != 0));
}

#[no_mangle]
pub extern "C" fn tt_volume(deck: usize, v: f32) {
    engine().apply(Command::Volume(deck, v));
}

#[no_mangle]
pub extern "C" fn tt_crossfader(x: f32) {
    engine().apply(Command::Crossfader(x));
}

/// 0 is the smooth curve, anything else is the cut curve.
#[no_mangle]
pub extern "C" fn tt_curve(cut: i32) {
    engine().apply(Command::CrossfaderCurve(if cut != 0 { Curve::Cut } else { Curve::Smooth }));
}

#[no_mangle]
pub extern "C" fn tt_out_left() -> *const f32 {
    addr_of!(OUT_L) as *const f32
}

#[no_mangle]
pub extern "C" fn tt_out_right() -> *const f32 {
    addr_of!(OUT_R) as *const f32
}

#[no_mangle]
pub extern "C" fn tt_process(frames: usize) {
    let n = frames.min(MAX_BLOCK);
    let (l, r) = unsafe {
        (
            core::slice::from_raw_parts_mut(addr_of_mut!(OUT_L) as *mut f32, n),
            core::slice::from_raw_parts_mut(addr_of_mut!(OUT_R) as *mut f32, n),
        )
    };
    engine().process(l, r);
}

#[no_mangle]
pub extern "C" fn tt_position(deck: usize) -> f64 {
    engine().state(deck).position
}

#[no_mangle]
pub extern "C" fn tt_duration(deck: usize) -> f64 {
    engine().state(deck).duration
}

#[no_mangle]
pub extern "C" fn tt_rate(deck: usize) -> f32 {
    engine().state(deck).rate
}

#[no_mangle]
pub extern "C" fn tt_playing(deck: usize) -> i32 {
    engine().state(deck).playing as i32
}

// The page (not the worklet) uses these to render a practice record, so it
// can draw the waveform and then load it like any other track.
static mut DEMO: Option<Track> = None;

/// 0 is the beat, anything else is the record of scratch sounds.
#[no_mangle]
pub extern "C" fn tt_demo_make(kind: i32, rate: f32) -> usize {
    let t = if kind == 0 { demo_track(rate) } else { scratch_track(rate) };
    let frames = t.frames();
    unsafe { *addr_of_mut!(DEMO) = Some(t) };
    frames
}

#[no_mangle]
pub extern "C" fn tt_demo_left() -> *const f32 {
    unsafe { (&*addr_of!(DEMO)).as_ref().map_or(core::ptr::null(), |t| t.left.as_ptr()) }
}

#[no_mangle]
pub extern "C" fn tt_demo_right() -> *const f32 {
    unsafe { (&*addr_of!(DEMO)).as_ref().map_or(core::ptr::null(), |t| t.right.as_ptr()) }
}

// ---------- sample pads ----------

/// Take ownership of two buffers from `tt_alloc` and put them on a pad.
///
/// # Safety
/// `left` and `right` must each come from `tt_alloc(frames)` and not be reused.
#[no_mangle]
pub unsafe extern "C" fn tt_pad_load(deck: usize, pad: usize, left: *mut f32, right: *mut f32, frames: usize, rate: f32) {
    let left = Box::from_raw(slice_from_raw_parts_mut(left, frames)).into_vec();
    let right = Box::from_raw(slice_from_raw_parts_mut(right, frames)).into_vec();
    drop(engine().apply(Command::PadLoad(deck, pad, Track { left, right, sample_rate: rate })));
}

#[no_mangle]
pub extern "C" fn tt_pad_trigger(deck: usize, pad: usize) {
    engine().apply(Command::PadTrigger(deck, pad));
}

/// Put a pad on the platter, or the record back with a negative pad number.
#[no_mangle]
pub extern "C" fn tt_platter(deck: usize, pad: i32) {
    engine().apply(Command::Platter(deck, usize::try_from(pad).ok()));
}

/// The pad on the platter, or -1 for the record.
#[no_mangle]
pub extern "C" fn tt_on_platter(deck: usize) -> i32 {
    engine().state(deck).on_platter.map_or(-1, |p| p as i32)
}

#[no_mangle]
pub extern "C" fn tt_pads_sounding(deck: usize) -> u32 {
    engine().state(deck).pads_sounding as u32
}

/// Render a starter pad sound; read it with `tt_demo_left` and `tt_demo_right`.
#[no_mangle]
pub extern "C" fn tt_pad_make(index: usize, rate: f32) -> usize {
    let t = pad_sample(index, rate);
    let frames = t.frames();
    unsafe { *addr_of_mut!(DEMO) = Some(t) };
    frames
}

// ---------- backing deck ----------

/// # Safety
/// `left` and `right` must each come from `tt_alloc(frames)` and not be reused.
#[no_mangle]
pub unsafe extern "C" fn tt_backing_load(left: *mut f32, right: *mut f32, frames: usize, rate: f32) {
    let left = Box::from_raw(slice_from_raw_parts_mut(left, frames)).into_vec();
    let right = Box::from_raw(slice_from_raw_parts_mut(right, frames)).into_vec();
    drop(engine().apply(Command::BackingLoad(Track { left, right, sample_rate: rate })));
}

#[no_mangle]
pub extern "C" fn tt_backing_play(on: i32) {
    engine().apply(Command::BackingPlay(on != 0));
}

#[no_mangle]
pub extern "C" fn tt_backing_volume(v: f32) {
    engine().apply(Command::BackingVolume(v));
}

#[no_mangle]
pub extern "C" fn tt_backing_loop(on: i32) {
    engine().apply(Command::BackingLoop(on != 0));
}

#[no_mangle]
pub extern "C" fn tt_backing_seek(seconds: f64) {
    engine().apply(Command::BackingSeek(seconds));
}

#[no_mangle]
pub extern "C" fn tt_backing_position() -> f64 {
    engine().backing_state().position
}

#[no_mangle]
pub extern "C" fn tt_backing_playing() -> i32 {
    engine().backing_state().playing as i32
}
