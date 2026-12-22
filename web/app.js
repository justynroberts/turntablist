// Turntablist web shell. The page never touches audio: it sends commands to
// the engine in the worklet and draws from the state the engine reports.

const $ = (id) => document.getElementById(id);
const REV_S = 1.8; // seconds of audio per revolution at 33 1/3 rpm
const TURN = Math.PI * 2;
const BUCKETS = 200; // waveform columns per second of audio
const WAVE_PX_PER_S = 150;
const STROBE_DOTS = 108; // stand still at exactly 33 1/3 under a 60 Hz lamp

const LABELS = [
  { name: 'Happy to help, poster', src: 'art/happy-to-help-poster-label.webp' },
  { name: 'Happy to help, cartoon', src: 'art/happy-to-help-label.webp' },
  { name: 'FintonLabs, painted', src: 'art/fintonlabs-label.svg' },
];
// Deck A gets a looping beat, deck B a record of sounds to scratch.
const PADS = 8;
const PAD_NAMES = ['Kick', 'Snare', 'Hat', 'Clap', 'Ahh', 'Ooh', 'Stab', 'Zap'];
const PAD_HINT = {
  shot: 'One-shot: a pad plays its sound once, through this deck.',
  scratch: 'Scratch: a pad puts its sound on the platter to scratch. Press it again to go back to the record.',
};
const PRACTICE = [
  { name: 'Practice beat', kind: 0, loop: true },
  { name: 'Scratch sounds', kind: 1, loop: false },
];

let ctx = null;
let node = null;
let analyser = null;
let wasmBytes = null;
let meterBuf = null;
let colors = {};
let lastFrame = performance.now();
let activeDeck = 0;

const send = (m, transfer) => node && node.port.postMessage(m, transfer || []);
const store = {
  get(k) { try { return localStorage.getItem(k); } catch { return null; } },
  set(k, v) { try { localStorage.setItem(k, v); } catch {} },
};

// ---------- audio start-up ----------

let starting = null;
function ensureAudio() {
  if (!starting) starting = startAudio().catch((err) => { starting = null; throw err; });
  return starting.then(() => (ctx.state !== 'running' ? ctx.resume() : undefined));
}

async function startAudio() {
  const ac = new AudioContext({ latencyHint: 'interactive' });
  const res = await fetch('engine.wasm');
  if (!res.ok) throw new Error('engine.wasm is missing. Run: node web/build.mjs');
  wasmBytes = await res.arrayBuffer();
  await ac.audioWorklet.addModule('worklet.js');
  node = new AudioWorkletNode(ac, 'turntablist', {
    numberOfInputs: 0,
    numberOfOutputs: 1,
    outputChannelCount: [2],
    processorOptions: { wasm: wasmBytes },
  });
  analyser = ac.createAnalyser();
  analyser.fftSize = 1024;
  meterBuf = new Float32Array(analyser.fftSize);
  node.connect(analyser);
  node.connect(ac.destination);
  node.port.onmessage = (e) => {
    if (e.data.type !== 'state') return;
    const now = performance.now();
    e.data.decks.forEach((s, i) => decks[i].report(s, now));
    backing.report(e.data.backing);
  };
  ctx = ac;
  pushMixer();
  // Fill every pad with the starter kit.
  const { instance } = await WebAssembly.instantiate(wasmBytes, {});
  const x = instance.exports;
  for (let k = 0; k < PADS; k++) {
    const frames = x.tt_pad_make(k, ctx.sampleRate);
    const left = new Float32Array(x.memory.buffer, x.tt_demo_left(), frames).slice();
    const right = new Float32Array(x.memory.buffer, x.tt_demo_right(), frames).slice();
    for (const deck of decks) deck.setPad(k, left.slice(), right.slice(), ctx.sampleRate, PAD_NAMES[k]);
  }
  $('f-rate').textContent = `${ctx.sampleRate} Hz`;
  const showLatency = () => {
    const s = (ctx.baseLatency || 0) + (ctx.outputLatency || 0);
    $('f-latency').textContent = s > 0 ? `${(s * 1000).toFixed(1)} ms reported by the browser` : 'Not reported';
  };
  setInterval(showLatency, 1000);
  showLatency();
}

// ---------- waveform analysis ----------

function analyse(left, right, rate) {
  const step = rate / BUCKETS;
  const n = Math.floor(left.length / step);
  const peak = new Float32Array(n), low = new Float32Array(n), high = new Float32Array(n);
  const kLow = 1 - Math.exp(-TURN * 160 / rate);
  const kHigh = 1 - Math.exp(-TURN * 2800 / rate);
  let lp = 0, hp = 0, i = 0;
  for (let b = 0; b < n; b++) {
    const end = Math.min(left.length, Math.floor((b + 1) * step));
    let p = 0, l = 0, h = 0;
    for (; i < end; i++) {
      const x = (left[i] + right[i]) * 0.5;
      lp += (x - lp) * kLow;
      hp += (x - hp) * kHigh;
      const ax = Math.abs(x), al = Math.abs(lp), ah = Math.abs(x - hp);
      if (ax > p) p = ax;
      if (al > l) l = al;
      if (ah > h) h = ah;
    }
    peak[b] = p; low[b] = Math.min(p, l); high[b] = Math.min(p, h);
  }
  return { peak, low, high };
}

function fit(canvas) {
  const dpr = Math.min(devicePixelRatio || 1, 2);
  const w = Math.round(canvas.clientWidth * dpr), h = Math.round(canvas.clientHeight * dpr);
  if (canvas.width !== w || canvas.height !== h) { canvas.width = w; canvas.height = h; }
  return dpr;
}

const clock = (s) => {
  s = Math.max(0, s);
  const m = Math.floor(s / 60);
  return `${m}:${(s - m * 60).toFixed(1).padStart(4, '0')}`;
};

// ---------- a deck ----------

const deckHTML = (i, n) => `
  <header class="deck-head">
    <h2>Deck ${n}</h2>
    <p class="status" role="status">Load the practice record, or drop an audio file on this deck.</p>
  </header>
  <div class="platter-wrap">
    <canvas class="platter" tabindex="0" role="img"
      aria-label="Deck ${n} record. Drag to scratch, or use the left and right arrow keys."></canvas>
  </div>
  <dl class="readouts">
    <div><dt>Time</dt><dd data-r="time">0:00.0</dd></div>
    <div><dt>Remaining</dt><dd data-r="left">0:00.0</dd></div>
    <div><dt>Speed</dt><dd data-r="rate">0.00x</dd></div>
    <div><dt>Pitch</dt><dd data-r="pitch">0.0%</dd></div>
  </dl>
  <div class="fader">
    <label for="pitch-${i}">Pitch, 8% range</label>
    <input type="range" id="pitch-${i}" class="pitch" min="-8" max="8" step="0.1" value="0" disabled>
  </div>
  <button type="button" class="start" aria-pressed="false" disabled>Start</button>
  <div class="load">
    <button type="button" class="demo">Load practice record</button>
    <button type="button" class="open">Open audio file</button>
    <input type="file" accept="audio/*" hidden>
  </div>
  <div class="extras">
    <button type="button" class="quiet loop" aria-pressed="false" disabled>Loop</button>
    <button type="button" class="quiet pitch-reset" disabled>Reset pitch</button>
    <button type="button" class="quiet label-next">Change label</button>
  </div>
  <div class="pads">
    <div class="pads-head">
      <h3>Pads</h3>
      <fieldset class="theme pad-mode">
        <legend class="vh">What a pad does on deck ${n}</legend>
        <label><input type="radio" name="pad-mode-${i}" value="shot" checked><span>One-shot</span></label>
        <label><input type="radio" name="pad-mode-${i}" value="scratch"><span>Scratch</span></label>
      </fieldset>
    </div>
    <div class="pad-grid">${PAD_NAMES.map((name, k) => `
      <button type="button" class="pad" data-pad="${k}" aria-pressed="false"><span class="key">${k + 1}</span><span class="name">${name}</span></button>`).join('')}
    </div>
    <p class="pad-hint">${PAD_HINT.shot} Drop an audio file on a pad to replace its sound.</p>
  </div>`;

class Deck {
  constructor(i) {
    this.i = i;
    this.name = 'AB'[i];
    this.root = document.querySelector(`.deck[data-deck="${i}"]`);
    this.root.innerHTML = deckHTML(i, this.name);
    const q = (s) => this.root.querySelector(s);
    this.el = {
      platter: q('.platter'), start: q('.start'), pitch: q('.pitch'), pitchReset: q('.pitch-reset'),
      demo: q('.demo'), open: q('.open'), file: q('input[type="file"]'), loop: q('.loop'),
      labelNext: q('.label-next'), status: q('.status'),
      pads: [...this.root.querySelectorAll('.pad')], padHint: q('.pad-hint'),
      padModes: [...this.root.querySelectorAll('.pad-mode input')],
      time: q('[data-r="time"]'), left: q('[data-r="left"]'), rate: q('[data-r="rate"]'), pitchOut: q('[data-r="pitch"]'),
    };
    this.strip = document.querySelector(`.display[data-deck="${i}"]`);
    this.wave = this.strip.querySelector('canvas');

    this.track = null; // { name, duration, peak, low, high }
    this.pads = new Array(PADS).fill(null); // same shape as track
    this.padMode = 'shot';
    this.onPlatter = -1; // the pad on the platter, or -1 for the record
    this.sounding = 0;
    this.st = { pos: 0, rate: 0, playing: false, stamp: 0 };
    this.wantPlaying = false;
    this.pitch = 0; // percent
    this.looping = false;
    this.held = false;
    this.motorRate = 0;
    this.strobeAngle = 0;

    const saved = LABELS.findIndex((l) => l.src === store.get(`tt-label-${i}`));
    this.setLabel(saved >= 0 ? saved : i);
    this.bind();
  }

  say(text, kind) {
    this.el.status.textContent = text;
    if (kind) this.el.status.dataset.kind = kind; else delete this.el.status.dataset.kind;
  }

  send(type, extra) { send({ type, deck: this.i, ...extra }); }

  // Whatever is on the platter: the record, or a pad's sound.
  get shown() { return this.onPlatter >= 0 ? this.pads[this.onPlatter] : this.track; }

  // Bring the buttons and the status line in step with what is on the platter.
  refresh() {
    const ready = !!this.shown;
    for (const el of [this.el.start, this.el.pitch, this.el.pitchReset]) el.disabled = !ready;
    this.el.loop.disabled = !this.track;
    this.el.pads.forEach((b, k) => b.setAttribute('aria-pressed', String(k === this.onPlatter)));
    if (this.onPlatter >= 0) this.say(`On the platter: the ${this.shown.name} pad. Scratch it, or press the pad again to go back to the record.`);
    else if (this.track) this.say(`On the platter: ${this.track.name}. Press Start, then drag the record.`);
    else {
      this.say('Load the practice record, or drop an audio file on this deck.');
      if (this.wantPlaying) this.setPlaying(false);
    }
  }

  setPad(k, left, right, rate, name) {
    this.pads[k] = { name, duration: left.length / rate, ...analyse(left, right, rate) };
    send({ type: 'padLoad', deck: this.i, pad: k, left, right, rate }, [left.buffer, right.buffer]);
    this.el.pads[k].querySelector('.name').textContent = name;
    if (this.onPlatter === k) { this.onPlatter = -1; this.refresh(); }
  }

  async pressPad(k) {
    try { await ensureAudio(); } catch (err) { this.say(`Could not start the sound. ${err.message}`, 'error'); return; }
    if (!this.pads[k]) return;
    if (this.padMode === 'shot') { this.send('padTrigger', { pad: k }); return; }
    this.onPlatter = this.onPlatter === k ? -1 : k;
    this.send('platter', { pad: this.onPlatter < 0 ? null : this.onPlatter });
    this.st.pos = 0; this.st.stamp = performance.now();
    this.refresh();
  }

  async loadPadFile(k, file) {
    if (!file) return;
    try {
      await ensureAudio();
      const audio = await ctx.decodeAudioData(await file.arrayBuffer());
      // A pad holds a short sound, so keep at most the first 20 seconds.
      const keep = Math.min(audio.length, Math.floor(audio.sampleRate * 20));
      const left = audio.getChannelData(0).slice(0, keep);
      const right = (audio.numberOfChannels > 1 ? audio.getChannelData(1) : audio.getChannelData(0)).slice(0, keep);
      this.setPad(k, left, right, audio.sampleRate, file.name.replace(/\.[^.]+$/, ''));
    } catch (err) {
      this.say(`Could not open ${file.name}. Try an MP3, WAV, FLAC or Ogg file.`, 'error');
    }
  }

  // The engine's latest word on this deck.
  report(s, now) {
    this.st.pos = s.pos; this.st.rate = s.rate; this.st.playing = s.playing; this.st.stamp = now;
    if (s.sounding !== this.sounding) {
      this.sounding = s.sounding;
      this.el.pads.forEach((b, k) => b.classList.toggle('sounding', (s.sounding >> k & 1) === 1));
    }
    if (!s.playing && this.wantPlaying && !this.held && this.onPlatter < 0 && s.onPlatter < 0 && this.track && s.pos >= this.track.duration - 0.01) {
      this.setPlaying(false, true);
    }
  }

  // ----- loading -----

  loadSamples(left, right, rate, name, loop) {
    this.track = { name, duration: left.length / rate, ...analyse(left, right, rate) };
    this.setPlaying(false, true);
    send({ type: 'load', deck: this.i, left, right, rate }, [left.buffer, right.buffer]);
    this.st.pos = 0; this.st.rate = 0;
    this.onPlatter = -1;
    this.setLoop(loop);
    this.send('pitch', { value: 1 + this.pitch / 100 });
    this.refresh();
  }

  async loadPractice() {
    const record = PRACTICE[this.i];
    try {
      this.say('Putting the practice record on.');
      await ensureAudio();
      const { instance } = await WebAssembly.instantiate(wasmBytes, {});
      const x = instance.exports;
      const frames = x.tt_demo_make(record.kind, ctx.sampleRate);
      const left = new Float32Array(x.memory.buffer, x.tt_demo_left(), frames).slice();
      const right = new Float32Array(x.memory.buffer, x.tt_demo_right(), frames).slice();
      this.loadSamples(left, right, ctx.sampleRate, record.name, record.loop);
    } catch (err) {
      this.say(`Could not load the practice record. ${err.message}`, 'error');
    }
  }

  async loadFile(file) {
    if (!file) return;
    try {
      this.say(`Decoding ${file.name}.`);
      await ensureAudio();
      const audio = await ctx.decodeAudioData(await file.arrayBuffer());
      const left = audio.getChannelData(0).slice();
      const right = (audio.numberOfChannels > 1 ? audio.getChannelData(1) : audio.getChannelData(0)).slice();
      this.loadSamples(left, right, audio.sampleRate, file.name.replace(/\.[^.]+$/, ''), false);
    } catch (err) {
      this.say(`Could not open ${file.name}. Try an MP3, WAV, FLAC or Ogg file.`, 'error');
    }
  }

  // ----- transport -----

  setPlaying(on, quiet) {
    this.wantPlaying = on;
    this.el.start.setAttribute('aria-pressed', String(on));
    this.el.start.textContent = on ? 'Stop' : 'Start';
    if (!quiet) this.send('play', { on });
  }

  async toggle() {
    if (!this.shown) return;
    await ensureAudio();
    this.setPlaying(!this.wantPlaying);
  }

  setPitch(percent) {
    this.pitch = percent;
    this.el.pitch.value = String(percent);
    this.el.pitchOut.textContent = `${percent > 0 ? '+' : ''}${percent.toFixed(1)}%`;
    this.send('pitch', { value: 1 + percent / 100 });
  }

  setLoop(on) {
    this.looping = on;
    this.el.loop.setAttribute('aria-pressed', String(on));
    this.send('loop', { on });
  }

  setLabel(index) {
    this.labelIndex = (index + LABELS.length) % LABELS.length;
    this.labelCache = null;
    this.labelImage = new Image();
    this.labelImage.src = LABELS[this.labelIndex].src;
    store.set(`tt-label-${this.i}`, LABELS[this.labelIndex].src);
  }

  hold(on) {
    if (!this.shown || this.held === on) return;
    this.held = on;
    this.el.platter.classList.toggle('held', on);
    this.send(on ? 'scratchBegin' : 'scratchEnd');
  }

  bind() {
    const el = this.el;
    this.root.addEventListener('pointerdown', () => { activeDeck = this.i; }, true);
    el.start.addEventListener('click', () => this.toggle());
    el.pitch.addEventListener('input', () => this.setPitch(Number(el.pitch.value)));
    el.pitch.addEventListener('dblclick', () => this.setPitch(0));
    el.pitchReset.addEventListener('click', () => this.setPitch(0));
    el.loop.addEventListener('click', () => this.setLoop(!this.looping));
    el.demo.addEventListener('click', () => this.loadPractice());
    el.open.addEventListener('click', () => el.file.click());
    el.file.addEventListener('change', () => this.loadFile(el.file.files[0]));
    el.labelNext.addEventListener('click', () => this.setLabel(this.labelIndex + 1));
    el.pads.forEach((b, k) => {
      // Fire on press, not release, so a pad is as quick as a drum.
      b.addEventListener('pointerdown', (e) => { if (e.button === 0) { e.preventDefault(); b.focus(); this.pressPad(k); } });
      b.addEventListener('keydown', (e) => { if ((e.key === 'Enter' || e.key === ' ') && !e.repeat) { e.preventDefault(); this.pressPad(k); } });
      b.addEventListener('dragenter', () => b.classList.add('over'));
      b.addEventListener('dragleave', () => b.classList.remove('over'));
      b.addEventListener('drop', () => b.classList.remove('over'));
    });
    for (const input of el.padModes) {
      input.addEventListener('change', () => {
        if (!input.checked) return;
        this.padMode = input.value;
        el.padHint.textContent = `${PAD_HINT[this.padMode]} Drop an audio file on a pad to replace its sound.`;
        // Leaving scratch mode puts the record back.
        if (this.padMode === 'shot' && this.onPlatter >= 0) {
          this.onPlatter = -1;
          this.send('platter', { pad: null });
          this.refresh();
        }
      });
    }

    // Platter: the angle the pointer sweeps around the spindle moves the record.
    let last = 0;
    const angleOf = (e) => {
      const r = el.platter.getBoundingClientRect();
      return Math.atan2(e.clientY - (r.top + r.height / 2), e.clientX - (r.left + r.width / 2));
    };
    el.platter.addEventListener('pointerdown', (e) => {
      if (!this.shown) return;
      const r = el.platter.getBoundingClientRect();
      const d = Math.hypot(e.clientX - (r.left + r.width / 2), e.clientY - (r.top + r.height / 2));
      if (d > r.width * 0.45 || d < r.width * 0.02) return;
      el.platter.setPointerCapture(e.pointerId);
      last = angleOf(e);
      this.hold(true);
    });
    el.platter.addEventListener('pointermove', (e) => {
      if (!this.held || !el.platter.hasPointerCapture(e.pointerId)) return;
      const events = e.getCoalescedEvents ? e.getCoalescedEvents() : [];
      let total = 0;
      for (const ev of events.length ? events : [e]) {
        const a = angleOf(ev);
        let d = a - last;
        if (d > Math.PI) d -= TURN; else if (d < -Math.PI) d += TURN;
        total += d;
        last = a;
      }
      if (total) this.send('scratchMove', { seconds: total / TURN * REV_S });
    });
    const up = (e) => { if (el.platter.hasPointerCapture(e.pointerId)) this.hold(false); };
    el.platter.addEventListener('pointerup', up);
    el.platter.addEventListener('pointercancel', up);

    // Keyboard path: arrows nudge the record a little each press.
    let release = 0;
    el.platter.addEventListener('keydown', (e) => {
      const dir = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
      if (!dir || !this.shown) return;
      e.preventDefault();
      this.hold(true);
      this.send('scratchMove', { seconds: dir * 0.06 });
      clearTimeout(release);
      release = setTimeout(() => this.hold(false), 180);
    });

    // Waveform strip: drag sideways, like pushing the groove past the needle.
    let lastX = 0;
    this.strip.addEventListener('pointerdown', (e) => {
      if (!this.shown) return;
      activeDeck = this.i;
      this.strip.setPointerCapture(e.pointerId);
      lastX = e.clientX;
      this.hold(true);
    });
    this.strip.addEventListener('pointermove', (e) => {
      if (!this.held || !this.strip.hasPointerCapture(e.pointerId)) return;
      const dx = e.clientX - lastX;
      lastX = e.clientX;
      if (dx) this.send('scratchMove', { seconds: -dx / WAVE_PX_PER_S });
    });
    const stripUp = (e) => { if (this.strip.hasPointerCapture(e.pointerId)) this.hold(false); };
    this.strip.addEventListener('pointerup', stripUp);
    this.strip.addEventListener('pointercancel', stripUp);
  }

  // ----- drawing -----

  get accent() { return colors[this.i ? 'deck-b' : 'color-accent']; }

  // The label artwork is scaled and trimmed to a circle once per size,
  // and that bitmap is spun.
  labelBitmap(px) {
    const img = this.labelImage;
    if (!img.complete || !img.naturalWidth || px < 2) return null;
    if (!this.labelCache || this.labelCache.width !== px) {
      this.labelCache = document.createElement('canvas');
      this.labelCache.width = this.labelCache.height = px;
      const lg = this.labelCache.getContext('2d');
      lg.imageSmoothingQuality = 'high';
      lg.beginPath(); lg.arc(px / 2, px / 2, px / 2, 0, TURN); lg.clip();
      // The artwork's disc stops just short of the image edge, so zoom in a touch.
      const bleed = px * 0.012;
      lg.drawImage(img, -bleed, -bleed, px + bleed * 2, px + bleed * 2);
    }
    return this.labelCache;
  }

  drawPlatter(pos) {
    const c = this.el.platter, g = c.getContext('2d');
    fit(c);
    const size = Math.min(c.width, c.height), cx = c.width / 2, cy = c.height / 2;
    const R = size / 2 - 1;
    g.clearRect(0, 0, c.width, c.height);
    if (R < 4) return;

    // Platter rim with strobe dots. Only the dots near the lamp catch its light.
    g.fillStyle = colors['platter-rim'];
    g.beginPath(); g.arc(cx, cy, R, 0, TURN); g.fill();
    const lamp = Math.PI * 0.75;
    const dotR = Math.max(1, R * 0.0085);
    for (let i = 0; i < STROBE_DOTS; i++) {
      const a = this.strobeAngle + i * TURN / STROBE_DOTS;
      const d = Math.abs(((a - lamp) % TURN + TURN + Math.PI) % TURN - Math.PI);
      const lit = Math.max(0, 1 - d / 0.5);
      g.fillStyle = lit > 0 ? this.accent : colors['platter-dot'];
      g.globalAlpha = lit > 0 ? 0.35 + 0.65 * lit : 0.7;
      g.beginPath();
      g.arc(cx + Math.cos(a) * R * 0.962, cy + Math.sin(a) * R * 0.962, dotR, 0, TURN);
      g.fill();
    }
    g.globalAlpha = 1;

    // Slipmat.
    g.fillStyle = colors.mat;
    g.beginPath(); g.arc(cx, cy, R * 0.925, 0, TURN); g.fill();

    if (this.shown) {
      const angle = pos / REV_S * TURN;
      const rv = R * 0.895, rl = R * 0.34;
      g.fillStyle = colors.vinyl;
      g.beginPath(); g.arc(cx, cy, rv, 0, TURN); g.fill();

      // Grooves, with three silent bands like gaps between cuts.
      g.strokeStyle = colors.groove;
      g.lineWidth = Math.max(1, R * 0.002);
      const gaps = [0.52, 0.66, 0.79];
      for (let r = rl * 1.14, k = 0; r < rv * 0.975; r += R * 0.0105, k++) {
        const f = r / R;
        if (gaps.some((q) => Math.abs(f - q) < 0.008)) continue;
        g.globalAlpha = 0.05 + ((k * 7) % 5) * 0.018;
        g.beginPath(); g.arc(cx, cy, r, 0, TURN); g.stroke();
      }
      g.globalAlpha = 1;

      // Room light on the vinyl. It stays put while the record turns under it.
      const sheen = g.createConicGradient(-0.6, cx, cy);
      const hi = 'rgba(255,255,255,0.13)', off = 'rgba(255,255,255,0)';
      for (const [stop, col] of [[0, off], [0.06, hi], [0.13, off], [0.5, off], [0.56, hi], [0.63, off], [1, off]]) sheen.addColorStop(stop, col);
      g.fillStyle = sheen;
      g.beginPath(); g.arc(cx, cy, rv, 0, TURN); g.arc(cx, cy, rl, 0, TURN, true); g.fill();

      g.save();
      g.translate(cx, cy);
      g.rotate(angle);

      // The strip of tape a scratch DJ sticks on to see where the sound starts.
      g.fillStyle = colors.tape;
      g.fillRect(rl * 1.02, -R * 0.011, rv * 0.985 - rl * 1.02, R * 0.022);

      const art = this.labelBitmap(Math.round(rl * 2));
      if (art) {
        g.drawImage(art, -rl, -rl, rl * 2, rl * 2);
      } else {
        g.fillStyle = this.accent;
        g.beginPath(); g.arc(0, 0, rl, 0, TURN); g.fill();
      }
      g.restore();
    }

    // Spindle.
    g.fillStyle = colors['platter-dot'];
    g.beginPath(); g.arc(cx, cy, R * 0.022, 0, TURN); g.fill();
    g.strokeStyle = colors['color-line'];
    g.lineWidth = 1;
    g.stroke();
  }

  drawWave(pos) {
    const c = this.wave, g = c.getContext('2d');
    const dpr = fit(c);
    const W = c.width, H = c.height, mid = H / 2;
    g.clearRect(0, 0, W, H);
    if (this.shown) {
      const t = this.shown;
      const looping = this.looping || this.onPlatter >= 0;
      const pps = WAVE_PX_PER_S * dpr;
      const n = t.peak.length;
      const layers = [[t.peak, colors['wave-body'], 0.94], [t.high, colors['wave-high'], 0.94], [t.low, this.accent, 0.6]];
      for (const [data, color, scale] of layers) {
        g.fillStyle = color;
        g.beginPath();
        for (let x = 0; x < W; x++) {
          let at = pos + (x - W / 2) / pps;
          if (looping) at = ((at % t.duration) + t.duration) % t.duration;
          else if (at < 0) continue;
          const i0 = Math.floor(at * BUCKETS);
          if (i0 >= n) { if (looping) continue; break; }
          const i1 = Math.min(n - 1, Math.floor((at + 1 / pps) * BUCKETS));
          let v = data[i0];
          for (let i = i0 + 1; i <= i1; i++) if (data[i] > v) v = data[i];
          const h = Math.max(dpr * 0.5, v * mid * scale);
          g.rect(x, mid - h, 1, h * 2);
        }
        g.fill();
      }
    } else {
      g.fillStyle = colors['color-line'];
      g.fillRect(0, mid - 0.5, W, 1);
    }
    // The needle, and which deck this strip belongs to.
    g.fillStyle = colors['color-text'];
    g.fillRect(Math.round(W / 2) - dpr, 0, dpr * 2, H);
    g.fillStyle = this.accent;
    g.font = `800 ${15 * dpr}px Anybody, sans-serif`;
    g.textBaseline = 'top';
    g.fillText(this.name, 10 * dpr, 8 * dpr);
  }

  frame(now, dt) {
    // Smooth between engine reports so the picture never steps.
    let pos = this.st.pos;
    const shown = this.shown;
    if (shown) {
      pos = this.st.pos + this.st.rate * Math.min(0.05, (now - this.st.stamp) / 1000);
      pos = Math.min(shown.duration, Math.max(0, pos));
    }
    // The platter keeps turning under the slipmat even while the record is held.
    const motorTarget = this.wantPlaying ? 1 + this.pitch / 100 : 0;
    this.motorRate += (motorTarget - this.motorRate) * (1 - Math.exp(-dt / 0.09));
    // Under a strobe the dots seem to move only by how far off-speed the platter is.
    this.strobeAngle = (this.strobeAngle + dt * TURN / REV_S * (this.motorRate - Math.round(this.motorRate))) % TURN;

    this.drawPlatter(pos);
    this.drawWave(pos);
    this.el.time.textContent = clock(pos);
    this.el.left.textContent = shown ? `-${clock(shown.duration - pos)}` : clock(0);
    this.el.rate.textContent = `${this.st.rate < 0 ? '-' : ''}${Math.abs(this.st.rate).toFixed(2)}x`;
  }
}

const decks = [new Deck(0), new Deck(1)];

// ---------- backing deck ----------

const backing = {
  el: { start: $('bk-start'), demo: $('bk-demo'), open: $('bk-open'), file: $('bk-file'), loop: $('bk-loop'), vol: $('bk-vol'), time: $('bk-time'), progress: $('bk-progress'), status: $('bk-status') },
  duration: 0,
  wantPlaying: false,
  looping: true,
  pos: 0,

  say(text, kind) {
    this.el.status.textContent = text;
    if (kind) this.el.status.dataset.kind = kind; else delete this.el.status.dataset.kind;
  },
  report(s) {
    this.pos = s.pos;
    if (!s.playing && this.wantPlaying && !this.looping && s.pos === 0) this.setPlaying(false, true);
  },
  load(left, right, rate, name) {
    this.duration = left.length / rate;
    this.setPlaying(false, true);
    send({ type: 'backingLoad', left, right, rate }, [left.buffer, right.buffer]);
    this.el.start.disabled = false;
    this.say(`Loaded: ${name}.`);
  },
  async loadPractice() {
    try {
      await ensureAudio();
      const { instance } = await WebAssembly.instantiate(wasmBytes, {});
      const x = instance.exports;
      const frames = x.tt_demo_make(0, ctx.sampleRate);
      this.load(new Float32Array(x.memory.buffer, x.tt_demo_left(), frames).slice(), new Float32Array(x.memory.buffer, x.tt_demo_right(), frames).slice(), ctx.sampleRate, 'Practice beat');
    } catch (err) {
      this.say(`Could not load the practice beat. ${err.message}`, 'error');
    }
  },
  async loadFile(file) {
    if (!file) return;
    try {
      this.say(`Decoding ${file.name}.`);
      await ensureAudio();
      const audio = await ctx.decodeAudioData(await file.arrayBuffer());
      const left = audio.getChannelData(0).slice();
      const right = (audio.numberOfChannels > 1 ? audio.getChannelData(1) : audio.getChannelData(0)).slice();
      this.load(left, right, audio.sampleRate, file.name.replace(/\.[^.]+$/, ''));
    } catch (err) {
      this.say(`Could not open ${file.name}. Try an MP3, WAV, FLAC or Ogg file.`, 'error');
    }
  },
  setPlaying(on, quiet) {
    this.wantPlaying = on;
    this.el.start.setAttribute('aria-pressed', String(on));
    this.el.start.textContent = on ? 'Stop' : 'Start';
    if (!quiet) send({ type: 'backingPlay', on });
  },
  async toggle() {
    if (!this.duration) return;
    await ensureAudio();
    this.setPlaying(!this.wantPlaying);
  },
  frame() {
    this.el.time.textContent = `${clock(this.pos)} / ${clock(this.duration)}`;
    this.el.progress.style.transform = `scaleX(${this.duration ? Math.min(1, this.pos / this.duration).toFixed(4) : 0})`;
  },
};
backing.el.start.addEventListener('click', () => backing.toggle());
backing.el.demo.addEventListener('click', () => backing.loadPractice());
backing.el.open.addEventListener('click', () => backing.el.file.click());
backing.el.file.addEventListener('change', () => backing.loadFile(backing.el.file.files[0]));
backing.el.vol.addEventListener('input', () => send({ type: 'backingVolume', value: Number(backing.el.vol.value) }));
backing.el.loop.addEventListener('click', () => {
  backing.looping = !backing.looping;
  backing.el.loop.setAttribute('aria-pressed', String(backing.looping));
  send({ type: 'backingLoop', on: backing.looping });
});

// ---------- mixer ----------

const mixer = { xf: $('xf'), curve: $('curve'), vol: [$('vol-0'), $('vol-1')], cut: false };

function pushMixer() {
  send({ type: 'crossfader', value: Number(mixer.xf.value) });
  send({ type: 'curve', cut: mixer.cut });
  mixer.vol.forEach((el, i) => send({ type: 'volume', deck: i, value: Number(el.value) }));
  send({ type: 'backingVolume', value: Number(backing.el.vol.value) });
  send({ type: 'backingLoop', on: backing.looping });
}
mixer.xf.addEventListener('input', () => send({ type: 'crossfader', value: Number(mixer.xf.value) }));
mixer.xf.addEventListener('dblclick', () => { mixer.xf.value = '0.5'; pushMixer(); });
mixer.vol.forEach((el, i) => el.addEventListener('input', () => send({ type: 'volume', deck: i, value: Number(el.value) })));
mixer.curve.addEventListener('click', () => {
  mixer.cut = !mixer.cut;
  mixer.curve.setAttribute('aria-pressed', String(mixer.cut));
  mixer.curve.textContent = mixer.cut ? 'Curve: cut' : 'Curve: smooth';
  send({ type: 'curve', cut: mixer.cut });
});

// ---------- page-wide input ----------

addEventListener('dragover', (e) => e.preventDefault());
addEventListener('drop', (e) => {
  e.preventDefault();
  const file = e.dataTransfer.files[0];
  const within = (sel) => (e.target.closest ? e.target.closest(sel) : null);
  if (within('.backing')) { backing.loadFile(file); return; }
  const home = within('[data-deck]');
  const deck = decks[home ? Number(home.dataset.deck) : activeDeck];
  const pad = within('.pad');
  if (pad) deck.loadPadFile(Number(pad.dataset.pad), file);
  else deck.loadFile(file);
});

addEventListener('keydown', (e) => {
  const tag = e.target.tagName;
  if (e.repeat || e.ctrlKey || e.metaKey || e.altKey || (tag === 'INPUT' && e.target.type !== 'range')) return;
  const key = e.key.toLowerCase();
  if (key === 'z') decks[0].toggle();
  else if (key === 'm') decks[1].toggle();
  else if (key === 'b') backing.toggle();
  else if (/^Digit[1-8]$/.test(e.code)) decks[activeDeck].pressPad(Number(e.code.slice(5)) - 1);
  else if (e.code === 'Space' && tag !== 'BUTTON' && tag !== 'INPUT') { e.preventDefault(); decks[activeDeck].toggle(); }
});

// ---------- theme ----------

function readColors() {
  const cs = getComputedStyle(document.documentElement);
  for (const k of ['color-bg', 'color-text', 'color-muted', 'color-line', 'color-accent', 'deck-b',
    'display-bg', 'wave-body', 'wave-high', 'platter-rim', 'platter-dot', 'mat', 'vinyl', 'groove', 'tape']) {
    colors[k] = cs.getPropertyValue(`--${k}`).trim();
  }
}
{
  const saved = store.get('tt-theme');
  const current = saved === 'light' || saved === 'dark' ? saved : 'auto';
  for (const input of document.querySelectorAll('input[name="theme"]')) {
    input.checked = input.value === current;
    input.addEventListener('change', () => {
      if (input.value === 'auto') delete document.documentElement.dataset.theme;
      else document.documentElement.dataset.theme = input.value;
      store.set('tt-theme', input.value);
      readColors();
    });
  }
  matchMedia('(prefers-color-scheme: dark)').addEventListener('change', readColors);
  readColors();
}

// ---------- frame loop ----------

function frame(now) {
  const dt = Math.min(0.1, (now - lastFrame) / 1000);
  lastFrame = now;
  for (const deck of decks) deck.frame(now, dt);
  backing.frame();
  if (analyser) {
    analyser.getFloatTimeDomainData(meterBuf);
    let peak = 0;
    for (let i = 0; i < meterBuf.length; i++) peak = Math.max(peak, Math.abs(meterBuf[i]));
    $('level').style.transform = `scaleY(${Math.min(1, peak).toFixed(3)})`;
  }
  requestAnimationFrame(frame);
}
document.fonts.ready.then(() => requestAnimationFrame(frame));

// For checking the engine from the console.
window.__tt = {
  decks,
  backing,
  send,
  level() {
    if (!analyser) return 0;
    analyser.getFloatTimeDomainData(meterBuf);
    return Math.sqrt(meterBuf.reduce((a, v) => a + v * v, 0) / meterBuf.length);
  },
};
