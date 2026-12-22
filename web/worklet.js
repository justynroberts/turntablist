// Runs on the browser's audio thread. Hosts the Rust engine (as WebAssembly)
// and does nothing else: commands in, audio and state out.

class TurntablistProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const module = new WebAssembly.Module(options.processorOptions.wasm);
    this.x = new WebAssembly.Instance(module, {}).exports;
    this.x.tt_init(sampleRate);
    this.tick = 0;
    this.buffer = null;
    this.port.onmessage = (e) => this.command(e.data);
  }

  // Wasm memory can move when it grows, so views are rebuilt when it does.
  views() {
    const buffer = this.x.memory.buffer;
    if (buffer !== this.buffer) {
      this.buffer = buffer;
      this.left = new Float32Array(buffer, this.x.tt_out_left(), 2048);
      this.right = new Float32Array(buffer, this.x.tt_out_right(), 2048);
    }
  }

  command(m) {
    const x = this.x;
    const d = m.deck | 0;
    switch (m.type) {
      case 'load':
      case 'padLoad':
      case 'backingLoad': {
        const frames = m.left.length;
        const pl = x.tt_alloc(frames);
        const pr = x.tt_alloc(frames);
        new Float32Array(x.memory.buffer, pl, frames).set(m.left);
        new Float32Array(x.memory.buffer, pr, frames).set(m.right);
        if (m.type === 'load') x.tt_load(d, pl, pr, frames, m.rate);
        else if (m.type === 'padLoad') x.tt_pad_load(d, m.pad | 0, pl, pr, frames, m.rate);
        else x.tt_backing_load(pl, pr, frames, m.rate);
        break;
      }
      case 'padTrigger': x.tt_pad_trigger(d, m.pad | 0); break;
      case 'platter': x.tt_platter(d, m.pad == null ? -1 : m.pad | 0); break;
      case 'backingPlay': x.tt_backing_play(m.on ? 1 : 0); break;
      case 'backingVolume': x.tt_backing_volume(m.value); break;
      case 'backingLoop': x.tt_backing_loop(m.on ? 1 : 0); break;
      case 'backingSeek': x.tt_backing_seek(m.seconds); break;
      case 'play': x.tt_play(d, m.on ? 1 : 0); break;
      case 'pitch': x.tt_pitch(d, m.value); break;
      case 'scratchBegin': x.tt_scratch_begin(d); break;
      case 'scratchMove': x.tt_scratch_move(d, m.seconds); break;
      case 'scratchEnd': x.tt_scratch_end(d); break;
      case 'seek': x.tt_seek(d, m.seconds); break;
      case 'loop': x.tt_loop(d, m.on ? 1 : 0); break;
      case 'volume': x.tt_volume(d, m.value); break;
      case 'crossfader': x.tt_crossfader(m.value); break;
      case 'curve': x.tt_curve(m.cut ? 1 : 0); break;
    }
  }

  process(_inputs, outputs) {
    const out = outputs[0];
    const frames = out[0].length;
    const x = this.x;
    x.tt_process(frames);
    this.views();
    out[0].set(this.left.subarray(0, frames));
    if (out[1]) out[1].set(this.right.subarray(0, frames));
    if ((this.tick++ & 1) === 0) {
      this.port.postMessage({
        type: 'state',
        decks: [0, 1].map((d) => ({
          pos: x.tt_position(d), rate: x.tt_rate(d), playing: x.tt_playing(d) === 1,
          onPlatter: x.tt_on_platter(d), sounding: x.tt_pads_sounding(d),
        })),
        backing: { pos: x.tt_backing_position(), playing: x.tt_backing_playing() === 1 },
      });
    }
    return true;
  }
}

registerProcessor('turntablist', TurntablistProcessor);
