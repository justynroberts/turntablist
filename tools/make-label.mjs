// Paints the FintonLabs record label as one self-contained SVG.
//
// Nothing here is a tidy shape: every mark is built the way the tool would
// make it. Brush strokes are bundles of bristles that wobble and run dry,
// spray is thousands of scattered specks, letters are hand-built strokes with
// uneven size and lean, and drips run from wherever paint sits thick.
// The scatter is seeded, so the label is the same on every build.
//
// Usage: node tools/make-label.mjs
import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const font = readFileSync(root + 'web/fonts/sedgwick-ave-display.woff2').toString('base64');

const BLACK = '#0b0a09', BONE = '#ece5d3', TEAL = '#7fcfc6', ORANGE = '#e3562a', STEEL = '#9a9486', DEEP = '#2f6f6a';

let seed = 77003121;
const rnd = () => ((seed = (seed * 1664525 + 1013904223) >>> 0) / 4294967296);
const rr = (a, b) => a + rnd() * (b - a);
const gauss = () => (rnd() + rnd() + rnd() + rnd() - 2) / 0.58;
const f = (n) => n.toFixed(1);

// Catmull-Rom through the given points, sampled about every 5 units.
function smooth(pts) {
  const out = [];
  for (let i = 0; i < pts.length - 1; i++) {
    const p0 = pts[Math.max(0, i - 1)], p1 = pts[i], p2 = pts[i + 1], p3 = pts[Math.min(pts.length - 1, i + 2)];
    const n = Math.max(4, Math.ceil(Math.hypot(p2[0] - p1[0], p2[1] - p1[1]) / 5));
    for (let k = 0; k < n; k++) {
      const t = k / n, t2 = t * t, t3 = t2 * t;
      const c = (a, b, c2, d) => 0.5 * (2 * b + (-a + c2) * t + (2 * a - 5 * b + 4 * c2 - d) * t2 + (-a + 3 * b - 3 * c2 + d) * t3);
      out.push([c(p0[0], p1[0], p2[0], p3[0]), c(p0[1], p1[1], p2[1], p3[1])]);
    }
  }
  out.push(pts[pts.length - 1]);
  return out;
}

// One pull of a loaded brush: bristles side by side, pressure easing off,
// outer bristles and the end of the pull running dry first.
function brush(pts, o) {
  const { width, color, dry = 0.3, t0 = 1, t1 = 0.45, opacity = 1, dx = 0, dy = 0 } = o;
  const p = smooth(pts), m = p.length;
  const n = Math.max(3, Math.round(width / 2.3));
  const groups = ['', '', ''];
  const wobble = [rr(0, 6.28), rr(3, 9)];
  for (let j = 0; j < n; j++) {
    const off = j / (n - 1) - 0.5;
    const ph = [rr(0, 6.28), rr(0, 6.28), rr(0, 6.28)], fr = [rr(5, 13), rr(17, 41), rr(2, 5)];
    const trimA = rnd() < 0.35 ? rr(0, 0.07) : 0;
    const trimB = 1 - (rnd() < 0.6 ? rr(0, 0.14) * (0.5 + Math.abs(off) * 2) : 0);
    let d = '', pen = false;
    for (let i = 0; i < m; i++) {
      const t = i / (m - 1);
      const a = p[Math.max(0, i - 1)], b = p[Math.min(m - 1, i + 1)];
      const tx = b[0] - a[0], ty = b[1] - a[1], L = Math.hypot(tx, ty) || 1;
      const w = width * (t0 + (t1 - t0) * t) * (1 + 0.1 * Math.sin(t * wobble[1] + wobble[0]));
      const side = off * w + Math.sin(t * fr[2] + ph[2]) * 1.3;
      const gap = Math.sin(t * fr[0] + ph[0]) * Math.sin(t * fr[1] + ph[1]);
      const limit = 1 - dry * (0.35 + 1.5 * t) * (0.55 + Math.abs(off) * 1.3);
      if (t >= trimA && t <= trimB && gap < limit) {
        d += (pen ? 'L' : 'M') + f(p[i][0] - ty / L * side + dx) + ' ' + f(p[i][1] + tx / L * side + dy);
        pen = true;
      } else pen = false;
    }
    groups[j % 3] += d;
  }
  const sw = [2.6, 3.4, 4.3], op = [1, 0.92, 0.8];
  return groups.map((d, k) => d
    ? `<path d="${d}" fill="none" stroke="${color}" stroke-width="${sw[k]}" stroke-opacity="${(op[k] * opacity).toFixed(2)}" stroke-linecap="round" stroke-linejoin="round"/>`
    : '').join('');
}

// A burst from a spray can: dense in the middle, thinning to stray specks.
function spray(cx, cy, r, count, color, opacity = 0.8) {
  const g = ['', '', ''];
  for (let i = 0; i < count; i++) {
    const a = rnd() * 6.283, d = Math.abs(gauss()) * r * 0.55;
    g[i % 3] += `M${f(cx + Math.cos(a) * d)} ${f(cy + Math.sin(a) * d * 0.85)}h.01`;
  }
  const sw = [1.3, 2.3, 3.5];
  return g.map((d, k) => `<path d="${d}" fill="none" stroke="${color}" stroke-width="${sw[k]}" stroke-linecap="round" stroke-opacity="${opacity}"/>`).join('');
}
const mist = (cx, cy, r, color, opacity) =>
  `<circle cx="${cx}" cy="${cy}" r="${r}" fill="${color}" opacity="${opacity}" filter="url(#blur)"/>`;

// A fat-cap spray line: a soft core with overspray either side.
function sprayLine(pts, r, color) {
  const p = smooth(pts);
  let d = '', dots = '';
  p.forEach((q, i) => { d += (i ? 'L' : 'M') + f(q[0]) + ' ' + f(q[1]); });
  for (let i = 0; i < p.length; i += 2) dots += spray(p[i][0], p[i][1], r * 1.5, 7, color, 0.7);
  return `<path d="${d}" fill="none" stroke="${color}" stroke-width="${r}" stroke-linecap="round" stroke-linejoin="round" filter="url(#soft)"/>${dots}`;
}

// A run of paint: narrows as it falls, then beads at the bottom.
function drip(x, y, len, w, color) {
  const steps = 8, L = [], R = [];
  for (let i = 0; i <= steps; i++) {
    const t = i / steps;
    const profile = 1 - 0.5 * Math.sin(Math.min(1, t * 1.15) * Math.PI / 2) + (t > 0.8 ? (t - 0.8) * 2.3 : 0);
    const h = w / 2 * profile * rr(0.88, 1.12);
    const cx = x + Math.sin(t * 3 + x) * 1.6;
    L.push([cx - h, y + len * t]);
    R.push([cx + h, y + len * t]);
  }
  const h = (R[steps][0] - L[steps][0]) / 2;
  let d = 'M' + L.map((q) => f(q[0]) + ' ' + f(q[1])).join('L');
  d += `a${f(h)} ${f(h * 1.2)} 0 0 0 ${f(h * 2)} 0`;
  d += 'L' + R.slice(0, steps).reverse().map((q) => f(q[0]) + ' ' + f(q[1])).join('L');
  return `<path d="${d}Z" fill="${color}"/>`;
}

// A drop that hit the surface: never round.
function blob(cx, cy, r, color, opacity = 1) {
  const n = 9, pts = [], ph = rr(0, 6.28);
  for (let i = 0; i < n; i++) {
    const a = i / n * 6.283, rad = r * (1 + 0.28 * Math.sin(a * 2 + ph) + rr(-0.2, 0.2));
    pts.push([cx + Math.cos(a) * rad, cy + Math.sin(a) * rad]);
  }
  let d = `M${f((pts[n - 1][0] + pts[0][0]) / 2)} ${f((pts[n - 1][1] + pts[0][1]) / 2)}`;
  for (let i = 0; i < n; i++) {
    const p = pts[i], q = pts[(i + 1) % n];
    d += `Q${f(p[0])} ${f(p[1])} ${f((p[0] + q[0]) / 2)} ${f((p[1] + q[1]) / 2)}`;
  }
  return `<path d="${d}Z" fill="${color}" opacity="${opacity}"/>`;
}
function splatter(cx, cy, spread, count, color) {
  let out = '';
  for (let i = 0; i < count; i++) {
    const a = rnd() * 6.283, d = Math.pow(rnd(), 0.5) * spread;
    const r = 1.2 + Math.pow(rnd(), 4) * 13;
    const x = cx + Math.cos(a) * d, y = cy + Math.sin(a) * d;
    out += blob(x, y, r, color);
    if (r > 5 && rnd() < 0.55) {
      const len = r * rr(1.5, 4.5);
      out += `<path d="M${f(x)} ${f(y)}L${f(x + Math.cos(a) * len)} ${f(y + Math.sin(a) * len)}" stroke="${color}" stroke-width="${f(r * 0.45)}" stroke-linecap="round"/>`;
    }
  }
  return out;
}

// ---------- hand-built letters ----------
// Each letter is the strokes a hand would make, in a box 1 high. Top is y 0.
const LETTERS = {
  F: { w: 0.8, s: [[[0.32, -0.06], [0.22, 0.5], [0.1, 1.1]], [[0.02, 0.1], [0.42, 0.0], [1.0, -0.16]], [[0.16, 0.52], [0.44, 0.46], [0.74, 0.4]]] },
  I: { w: 0.42, s: [[[0.3, -0.04], [0.2, 0.5], [0.1, 1.04]]] },
  N: { w: 0.95, s: [[[0.26, -0.02], [0.17, 0.5], [0.06, 1.05]], [[0.24, 0.0], [0.46, 0.52], [0.68, 1.06]], [[0.92, -0.14], [0.8, 0.44], [0.68, 1.04]]] },
  T: { w: 0.88, s: [[[-0.06, 0.12], [0.46, 0.0], [1.06, -0.14]], [[0.56, 0.0], [0.47, 0.5], [0.36, 1.1]]] },
  O: { w: 0.9, s: [[[0.56, 0.02], [0.2, 0.14], [0.08, 0.62], [0.36, 1.02], [0.74, 0.84], [0.86, 0.32], [0.6, 0.0], [0.36, 0.1]]] },
  L: { w: 0.8, s: [[[0.3, -0.08], [0.2, 0.5], [0.1, 1.0]], [[0.08, 0.99], [0.46, 0.95], [0.98, 0.84]]] },
  A: { w: 0.95, s: [[[0.56, -0.08], [0.3, 0.46], [0.02, 1.08]], [[0.54, -0.06], [0.7, 0.5], [0.88, 1.06]], [[0.1, 0.72], [0.5, 0.62], [1.04, 0.5]]] },
  B: { w: 0.9, s: [[[0.26, -0.04], [0.18, 0.5], [0.08, 1.06]], [[0.2, 0.03], [0.7, 0.04], [0.76, 0.3], [0.2, 0.5]], [[0.2, 0.5], [0.86, 0.54], [0.86, 0.9], [0.04, 1.03]]] },
  S: { w: 0.9, s: [[[0.9, 0.14], [0.5, -0.06], [0.14, 0.2], [0.46, 0.5], [0.82, 0.74], [0.5, 1.04], [0.0, 0.9], [-0.3, 1.14]]] },
};

const TILT = -7 * Math.PI / 180;
const turn = (x, y) => {
  const dx = x - 500, dy = y - 500;
  return [500 + dx * Math.cos(TILT) - dy * Math.sin(TILT), 500 + dx * Math.sin(TILT) + dy * Math.cos(TILT)];
};

// Lay a word out by hand: letters jostle, lean and change size.
function word(text, x0, base, unit, height) {
  const strokes = [];
  let x = x0;
  for (const ch of text) {
    const L = LETTERS[ch], sc = rr(0.9, 1.12), lean = rr(-0.07, 0.07), lift = rr(-12, 12);
    for (const s of L.s) {
      strokes.push(s.map(([u, v]) => {
        const px = u * unit * sc, py = -(1 - v) * height * sc;
        const X = x + px * Math.cos(lean) - py * Math.sin(lean) + (1 - v) * height * 0.13;
        const Y = base + lift + px * Math.sin(lean) + py * Math.cos(lean);
        return turn(X, Y);
      }));
    }
    x += L.w * unit * sc - unit * 0.07;
  }
  return strokes;
}

function paintWord(strokes, width) {
  let under = '', shadow = '', main = '', light = '', runs = '';
  for (const s of strokes) {
    under += brush(s, { width: width * 1.75, color: BLACK, dry: 0, t1: 0.8 });
    shadow += brush(s, { width, color: ORANGE, dry: 0.22, dx: 9, dy: 11, t1: 0.5 });
    main += brush(s, { width, color: BONE, dry: 0.3, t1: 0.42 });
    if (rnd() < 0.7) light += brush(s, { width: 5, color: TEAL, dry: 0.75, dx: -5, dy: -6, t1: 0.7, opacity: 0.9 });
    // Paint sits thickest where a stroke starts; sometimes it runs.
    if (rnd() < 0.3) runs += drip(s[0][0] + rr(-4, 4), s[0][1] + rr(4, 14), rr(40, 130), rr(6, 11), BONE);
  }
  return under + shadow + main + light + runs;
}

const row1 = word('FINTON', 172, 446, 128, 205);
const row2 = word('LABS', 318, 772, 140, 198);

const art = [
  // Far back: two bursts of can paint.
  mist(290, 650, 150, DEEP, 0.55), spray(290, 650, 210, 1500, TEAL, 0.75),
  mist(720, 300, 130, ORANGE, 0.3), spray(720, 300, 190, 1100, ORANGE, 0.7),
  // A wide dry drag of chrome behind the name.
  brush([[40, 600], [300, 520], [620, 430], [960, 360]], { width: 170, color: STEEL, dry: 0.75, t1: 0.7, opacity: 0.5 }),
  // Orange brush pulls over the top.
  brush([[330, 215], [520, 130], [760, 150], [915, 300]], { width: 74, color: ORANGE, dry: 0.5 }),
  brush([[610, 120], [760, 110], [880, 190]], { width: 30, color: ORANGE, dry: 0.6 }),
  // Teal pulls underneath.
  brush([[70, 610], [250, 760], [560, 810], [905, 640]], { width: 66, color: TEAL, dry: 0.45 }),
  brush([[120, 700], [260, 800], [430, 850]], { width: 26, color: TEAL, dry: 0.6 }),
  drip(236, 760, 96, 20, TEAL), drip(300, 790, 58, 13, TEAL), drip(384, 808, 118, 17, TEAL), drip(452, 815, 40, 10, TEAL),
  drip(742, 172, 150, 15, ORANGE), drip(806, 205, 70, 11, ORANGE), drip(690, 160, 44, 9, ORANGE),
  // A fat-cap halo line round the lower edge.
  sprayLine([[150, 790], [330, 905], [560, 930], [790, 850]], 13, BLACK),
  sprayLine([[160, 780], [335, 892], [560, 916], [780, 842]], 6, BONE),
  // The name.
  paintWord(row1, 31),
  paintWord(row2, 33),
  // Marker scribbles: crown, star, arrows, loops, a scratched underline.
  brush([[188, 196], [202, 140], [232, 176], [258, 122], [286, 172], [318, 130], [326, 192]].map(([x, y]) => turn(x, y)), { width: 8, color: BONE, dry: 0.4, t1: 0.8 }),
  brush([[186, 204], [258, 192], [330, 200]].map(([x, y]) => turn(x, y)), { width: 7, color: BONE, dry: 0.5 }),
  brush([[838, 470], [884, 516]], { width: 6, color: BONE, dry: 0.3 }), brush([[884, 468], [840, 518]], { width: 6, color: BONE, dry: 0.3 }),
  brush([[861, 458], [862, 528]], { width: 5, color: BONE, dry: 0.3 }), brush([[828, 493], [896, 492]], { width: 5, color: BONE, dry: 0.3 }),
  brush([[118, 500], [150, 380], [232, 300]], { width: 9, color: TEAL, dry: 0.5 }),
  brush([[196, 296], [240, 292], [236, 338]], { width: 8, color: TEAL, dry: 0.3, t1: 0.9 }),
  brush([[640, 250], [760, 190], [890, 215], [860, 285], [730, 300], [650, 262], [700, 210]], { width: 5, color: TEAL, dry: 0.45, t1: 0.8 }),
  brush([[300, 812], [420, 790], [396, 820], [540, 792], [514, 822], [700, 778], [820, 742]].map(([x, y]) => turn(x, y + 22)), { width: 9, color: ORANGE, dry: 0.4 }),
  brush([[790, 716], [836, 734], [800, 772]].map(([x, y]) => turn(x, y + 22)), { width: 8, color: ORANGE, dry: 0.3, t1: 0.9 }),
  // Flung paint.
  splatter(240, 640, 170, 40, TEAL), splatter(770, 330, 150, 30, ORANGE), splatter(600, 600, 260, 26, BONE), splatter(430, 240, 120, 12, BONE),
].join('\n');

const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000" width="1000" height="1000" role="img" aria-label="FintonLabs record label">
<title>FintonLabs record label</title>
<defs>
  <style>
    @font-face { font-family: 'Tag'; src: url(data:font/woff2;base64,${font}) format('woff2'); }
    .tag { font-family: 'Tag', 'Segoe Script', 'Brush Script MT', cursive; }
  </style>
  <clipPath id="disc"><circle cx="500" cy="500" r="490"/></clipPath>
  <filter id="blur" x="-60%" y="-60%" width="220%" height="220%"><feGaussianBlur stdDeviation="34"/></filter>
  <filter id="soft" x="-20%" y="-20%" width="140%" height="140%"><feGaussianBlur stdDeviation="2.2"/></filter>
  <!-- Wet edges and uneven coverage, so nothing reads as a clean vector. -->
  <filter id="paint" x="-5%" y="-5%" width="110%" height="110%">
    <feTurbulence type="fractalNoise" baseFrequency="0.055" numOctaves="3" seed="9" result="warp"/>
    <feDisplacementMap in="SourceGraphic" in2="warp" scale="7" xChannelSelector="R" yChannelSelector="G" result="shape"/>
    <feTurbulence type="fractalNoise" baseFrequency="0.75" numOctaves="2" seed="31" result="tooth"/>
    <feColorMatrix in="tooth" type="matrix" values="0 0 0 0 0  0 0 0 0 0  0 0 0 0 0  1.7 0 0 0 0.12" result="cover"/>
    <feComposite in="shape" in2="cover" operator="in"/>
  </filter>
</defs>
<g clip-path="url(#disc)">
  <circle cx="500" cy="500" r="490" fill="${BLACK}"/>
  <g filter="url(#paint)">
${art}
    <g class="tag">
      <text x="196" y="560" font-size="44" fill="${BONE}" transform="rotate(-14 196 560)" text-anchor="middle">33 1/3</text>
      <text x="852" y="712" font-size="50" fill="${BONE}" transform="rotate(-16 852 712)" text-anchor="middle">side A</text>
    </g>
  </g>
  <circle cx="500" cy="500" r="477" fill="none" stroke="${BONE}" stroke-width="2.5" opacity="0.85"/>
  <circle cx="500" cy="500" r="40" fill="${BLACK}"/>
  <circle cx="500" cy="500" r="40" fill="none" stroke="${BONE}" stroke-width="2" opacity="0.6"/>
</g>
</svg>
`;

writeFileSync(root + 'web/art/fintonlabs-label.svg', svg);
console.log(`web/art/fintonlabs-label.svg written (${(svg.length / 1024).toFixed(0)} KB)`);
