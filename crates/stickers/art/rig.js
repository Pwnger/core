// Sticker rig: one character, twenty emotions. draw() is a pure function of (character, emotion, phase).
(function () {
'use strict';
const PI = Math.PI, TAU = PI * 2, sin = Math.sin, cos = Math.cos;
const r2 = n => Math.round(n * 100) / 100;
// tagged template that rounds every number it interpolates
const p = (s, ...v) => s.reduce((a, x, i) => a + x + (i < v.length ? (typeof v[i] == 'number' ? r2(v[i]) : v[i]) : ''), '');
const clamp = (x, a = 0, b = 1) => x < a ? a : x > b ? b : x, fr = x => x - Math.floor(x), mix = (a, b, k) => a + (b - a) * k;

// ---- timing: everything is periodic in t, so loops are seamless
const S = (t, n = 1, ph = 0) => sin(TAU * (n * t + ph));
const sm = x => { x = clamp(x); return x * x * (3 - 2 * x); };
const up = (t, a, b) => sm((t - a) / (b - a));
const ob = x => { x = clamp(x) - 1; return 1 + 2.9 * x * x * x + 1.9 * x * x; };       // ease out with overshoot
const pop = (t, a, b, c, d) => ob((t - a) / (b - a)) * (1 - up(t, c, d));             // rise, hold, release
const bump = (t, c, w) => { const d = Math.abs(fr(t - c + .5) - .5); return d < w ? .5 + .5 * cos(PI * d / w) : 0; };
const hop = (t, n) => Math.abs(sin(PI * n * t));
const life = ph => Math.pow(Math.max(0, sin(PI * ph)), .6);                           // particle size over its life
const rnd = i => fr(sin(i * 127.1 + 311.7) * 43758.5453);                             // seeded noise

// ---- path helpers
const EL = (cx, cy, rx, ry) => p`M${cx - rx},${cy}a${rx},${ry} 0 1,0 ${2 * rx},0a${rx},${ry} 0 1,0 ${-2 * rx},0Z`;
const RR = (x, y, w, h, q) => p`M${x + q},${y}h${w - 2 * q}a${q},${q} 0 0,1 ${q},${q}v${h - 2 * q}a${q},${q} 0 0,1 ${-q},${q}h${2 * q - w}a${q},${q} 0 0,1 ${-q},${-q}v${2 * q - h}a${q},${q} 0 0,1 ${q},${-q}Z`;
const tr = (x, y, rot = 0, s = 1) => p`translate(${x},${y}) rotate(${rot}) scale(${s})`;
const rp = (x, y, cx, cy, deg) => { const a = deg * PI / 180, dx = x - cx, dy = y - cy; return [cx + dx * cos(a) - dy * sin(a), cy + dx * sin(a) + dy * cos(a)]; };
const L2 = (a, b, k) => [mix(a[0], b[0], k), mix(a[1], b[1], k)];
const BIG = 'M-900,-900H900V900H-900Z';
const HEART = 'M0,15C-28,-5 -15,-24 0,-10C15,-24 28,-5 0,15Z';
const SPARK = 'M0,-24Q3,-3 24,0Q3,3 0,24Q-3,3 -24,0Q-3,-3 0,-24Z';
const DROP = 'M0,-17C9,-4 12,2 12,7A12,12 0 1,1 -12,7C-12,2 -9,-4 0,-17Z';
const STAR = (() => { let d = ''; for (let i = 0; i < 10; i++) { const R = i % 2 ? 11 : 25, a = -PI / 2 + i * PI / 5; d += (i ? 'L' : 'M') + r2(R * cos(a)) + ',' + r2(R * sin(a)); } return d + 'Z'; })();
const INK = '#2a1633', MOUTH = '#7c1d3a', TONGUE = '#ff8296', GOLD = '#ffd23f', GOLDL = '#a86400';

// ---- builder: `o` collects the white die-cut pass, `a` the artwork
function ctx(id) {
  let o = '', a = '', n = 0;
  const c = {
    k: 1, // scale of the current group, so line weight stays constant
    g(t) { t = `<g transform="${t}">`; o += t; a += t; },
    e() { o += '</g>'; a += '</g>'; },
    // merged silhouette of closed paths {d} and strokes {l,w}: contour pass, then fill pass
    u(parts, fill, line, ow = 10) {
      const cw = r2(12 / c.k), w2 = 2 * ow / c.k;
      for (const q of parts) o += q.l ? `<path d="${q.l}" fill="none" stroke-width="${r2(q.w + cw + w2)}"/>` : `<path d="${q.d}" stroke-width="${r2(cw + w2)}"/>`;
      for (const q of parts) a += q.l ? `<path d="${q.l}" fill="none" stroke="${line}" stroke-width="${r2(q.w + cw)}"/>` : `<path d="${q.d}" fill="${line}" stroke="${line}" stroke-width="${cw}"/>`;
      for (const q of parts) a += q.l ? `<path d="${q.l}" fill="none" stroke="${q.c || fill}" stroke-width="${q.w}"/>` : `<path d="${q.d}" fill="${q.c || fill}"/>`;
    },
    // two-tone shading clipped to a shape: light rim top-left, shadow bottom-right
    sh(d, C, inner = '') {
      const k = id + (n++);
      a += `<clipPath id="${k}"><path d="${d}"/></clipPath><g clip-path="url(#${k})">${inner}<path transform="translate(5,6)" d="${BIG}${d}" fill-rule="evenodd" fill="${C.light}"/><path transform="translate(-10,-13)" d="${BIG}${d}" fill-rule="evenodd" fill="${C.dark}"/></g>`;
    },
    s(d, w, col, fill = 'none') { a += `<path d="${d}" fill="${fill}" stroke="${col}" stroke-width="${r2(w / c.k)}"/>`; },
    t(d, w, col, ow = 8) { o += `<path d="${d}" fill="none" stroke-width="${r2((w + 2 * ow) / c.k)}"/>`; c.s(d, w, col); },
    a(s) { a += s; },
    out() { return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512"><g stroke-linecap="round" stroke-linejoin="round"><g fill="#fff" stroke="#fff">${o}</g>${a}</g></svg>`; }
  };
  return c;
}

// ---- props (stage coordinates unless noted)
// A prop is always drawn, at least at an invisible size, so frames keep one structure; below .45 its lines thin out with it.
const MIN = .004;
const prop = (d, fill, line, hl) => (c, x, y, s, rot = 0, f = fill) => {
  s = Math.max(s, MIN);
  c.g(tr(x, y, rot, s)); c.k = Math.max(s, .45); c.u([{ d }], f, line, 7); if (hl) c.s(hl, 4, '#fff'); c.k = 1; c.e();
};
const heart = prop(HEART, '#ff4572', '#9c1038', 'M-12,-9q3,-6 8,-5');
const star = prop(STAR, GOLD, GOLDL);
const spark = prop(SPARK, '#ffe37a', GOLDL);
const drop = prop(DROP, '#7fd0ff', '#1f78bd', 'M-5,6q0,5 4,7');
const CONF = ['#ff4572', GOLD, '#4f8dff', '#3ed6a0', '#b46bff'];
function conf(c, x, y, s, rot, i) {
  s = Math.max(s, MIN);
  c.g(tr(x, y, rot, s)); c.k = Math.max(s, .45); c.u([{ d: i % 3 ? RR(-9, -5, 18, 10, 2) : EL(0, 0, 6.5, 6.5) }], CONF[i % 5], CONF[i % 5], 4); c.k = 1; c.e();
}
function puff(c, x, y, s) {
  s = Math.max(s, MIN);
  c.g(tr(x, y, 0, s)); c.k = Math.max(s, .45); c.u([{ d: EL(-13, 5, 13, 11) }, { d: EL(13, 6, 13, 11) }, { d: EL(0, -3, 16, 14) }], '#fff', '#8087a8', 6); c.k = 1; c.e();
}
function vein(c, x, y, s) {
  c.g(tr(x, y, 0, s)); c.k = s;
  c.s('M-15,-6Q-6,-6 -6,-15M6,-15Q6,-6 15,-6M15,6Q6,6 6,15M-6,15Q-6,6 -15,6', 7, '#d70f37'); c.k = 1; c.e();
}
function hat(c, x, y, rot, s) { // head coordinates
  c.g(tr(x, y, rot, s)); c.k = s;
  c.u([{ d: 'M-36,0L0,-84L36,0Z' }], '#4f8dff', '#1d3c9a');
  c.a('<path d="M-25,-26L17,-44L11,-58L-17,-45Z" fill="#ffd23f"/><path d="M-36,0L30,-14L24,-28L-27,-21Z" fill="#ff4572"/>');
  c.s('M-36,0L0,-84L36,0Z', 6, '#1d3c9a');
  c.u([{ d: EL(0, -88, 12, 12) }], GOLD, GOLDL); c.k = 1; c.e();
}
// particles shared by several emotions
function zzz(P, t, x, y) {
  for (let i = 0; i < 3; i++) {
    const ph = fr(t + i / 3), s = Math.max(MIN, (.55 + .8 * ph) * Math.min(1, ph * 5) * (1 - up(ph, .8, 1)));
    P.front.push(c => { c.g(tr(x + 60 * ph + 10 * S(ph, 1), y - 95 * ph, -8, s)); c.k = Math.max(s, .45); c.u([{ l: 'M-12,-14H12L-12,14H12', w: 7 }], '#c3ccff', '#3a3f9e', 7); c.k = 1; c.e(); });
  }
}
function tears(P, t, n, sides, ex) {
  for (const s of sides) {
    const ph = fr(t * n + (s > 0 ? .5 : 0));
    P.front.push(c => drop(c, s * (ex + 45 * ph), -228 - 70 * ph + 120 * ph * ph, .95 * life(ph), s * (-70 + 90 * ph)));
  }
}
function dots(P, t, s) { // thought bubbles, rising in size
  [[168, -292, 8], [189, -326, 11], [196, -368, 15]].forEach(([x, y, r], i) => {
    const k = pop(t, .15 + .14 * i, .27 + .14 * i, .86, 1);
    P.back.push(c => { if (k > .08) c.u([{ d: EL(s * x, y, r * k, r * k) }], '#fff', '#8087a8', 6); });
  });
}
function marks(P, a, r0) { // surprise strokes around the head
  if (a < .15) return;
  for (const s of [-1, 1]) for (let j = 0; j < 3; j++) {
    const g = -PI / 2 + s * (.55 + .3 * j), r1 = r0 + 26 * a;
    P.back.push(c => c.t(p`M${r0 * cos(g)},${-215 + r0 * sin(g)}L${r1 * cos(g)},${-215 + r1 * sin(g)}`, 8, '#ffb400'));
  }
}

// ---- hands: origin at the palm, fingers towards -y
function hand(c, C, A) {
  if (A.k == 'none') return;
  const s = A.s || 1, col = C.hand, L = C.line, ln = d => c.s(d, 4, L);
  c.g(p`translate(${A.x},${A.y}) rotate(${A.r || 0}) scale(${A.f ? -s : s},${s})`); c.k = s;
  if (A.k == 'fist') { c.u([{ d: RR(-28, -26, 56, 52, 22) }], col, L); ln('M-13,-12q5,-6 10,0M3,-12q5,-6 10,0'); }
  else if (A.k == 'thumb') { c.u([{ l: 'M-8,-16L-15,-58', w: 25 }, { d: RR(-32, -24, 64, 54, 22) }], col, L); ln('M4,-6h20M6,6h19M4,18h18'); }
  else if (A.k == 'open') {
    c.u([{ l: 'M-17,-10L-25,-46', w: 19 }, { l: 'M0,-14L0,-54', w: 19 }, { l: 'M17,-10L25,-46', w: 19 }, { l: 'M-22,8L-45,-8', w: 18 }, { d: EL(0, 6, 29, 28) }], col, L);
    ln('M-10,14q10,8 20,0');
  }
  else if (A.k == 'back') { // the palm is towards the character itself: knuckles, nails and the thumb on the outer side
    const fingers = [[-15, -10, -27, -47], [1, -14, -1, -56], [17, -10, 25, -48]];
    // the shadow of a hand that lies on something: A.c from 0 to 1
    c.a('<g transform="translate(-5,9)" fill="none" stroke-linecap="round"' + p` opacity="${.28 * (A.c || 0)}" stroke="` + C.deep + '">' + fingers.map(([x, y, X, Y]) => p`<path d="M${x},${y}L${X},${Y}" stroke-width="25"/>`).join('') + '<path d="M-2,8L4,6" stroke-width="62"/></g>');
    c.u([...fingers.map(([x, y, X, Y]) => ({ l: p`M${x},${y}L${X},${Y}`, w: 20 })), { l: 'M20,12L47,-7', w: 18 }, { d: EL(1, 6, 30, 27) }], col, L);
    c.a('<g fill="#fff" opacity=".75">' + fingers.map(([, , X, Y]) => p`<ellipse cx="${X}" cy="${Y - 2}" rx="5" ry="6"/>`).join('') + '</g>');
    ln('M-20,-15q5,-6 10,0M-4,-19q5,-6 10,0M13,-15q5,-6 10,0');
  }
  else if (A.k == 'ok') { c.u([{ l: 'M9,-8L13,-50', w: 17 }, { l: 'M18,0L37,-39', w: 17 }, { l: 'M23,10L52,-17', w: 17 }, { d: EL(-6, 8, 9, 9), c: L }, { l: EL(-6, 8, 17, 17), w: 13 }], col, L); }
  else if (A.k == 'point') { c.u([{ l: 'M-6,-18L-6,-64', w: 20 }, { l: 'M-20,4L-36,-10', w: 17 }, { d: RR(-28, -24, 56, 50, 20) }], col, L); ln('M6,-4h15M8,8h13'); }
  else if (A.k == 'pray') {
    // seen a little from the side: far hand behind, near hand, thumb
    c.u([{ d: 'M9,-64C24,-46 30,-8 27,36L4,36Z' }], col, L);
    c.u([{ d: 'M-2,-70C13,-52 18,-18 16,36L-21,36C-25,4 -21,-42 -2,-70Z' }], col, L);
    ln('M-7,-50Q-11,-30 -10,-12M2,-54Q4,-32 4,-12');
    c.u([{ l: 'M-13,16L-19,-12', w: 12 }], col, L);
  }
  c.k = 1; c.e();
}
function limbs(c, P, C, z) {
  for (let i = 0; i < 2; i++) {
    const A = P.A[i], s = i ? 1 : -1;
    if (A.z != z) continue;
    const o = A.o || [s * C.sh[0], C.sh[1]], e = A.t || [A.x, A.y];
    c.u([{ l: p`M${o[0]},${o[1]}Q${(A.q || [(o[0] + e[0]) / 2 + s * 12])[0]},${(A.q || [0, (o[1] + e[1]) / 2 + 16])[1]} ${e[0]},${e[1]}`, w: A.w || C.arm }], C.body, C.line);
    hand(c, C, A);
  }
}

// ---- face, in head coordinates. Eyes are drawn for the right eye and mirrored.
function eye(c, C, F, s, k) {
  const z = F.es || 1, bl = F.blink || 0, L = C.line;
  const hl = (X, Y, R) => p`<circle cx="${s * X}" cy="${Y}" r="${R}" fill="#fff"/>`;
  const ln = d => `<path d="${d}" fill="none" stroke="${INK}" stroke-width="8"/>`;
  let o = '';
  if (k == 'o' || k == 'half') {
    // a blink squashes the eye, the structure of the frame stays the same
    o = p`<ellipse rx="19" ry="${25 * (1 - .86 * bl)}" fill="${INK}"/>` + hl(-6, -9 * (1 - bl), 6.5 * (1 - bl)) + hl(6, 10 * (1 - bl), 3 * (1 - bl));
    if (k == 'half') { const q = F.lid || 0; o += p`<path d="M-28,-36H28V${-4 - q}L-28,${-4 + q}Z" fill="${C.body}"/>` + ln(p`M-23,${-4 + q}L23,${-4 - q}`); }
  }
  else if (k == 'big') o = `<ellipse rx="24" ry="29" fill="${INK}"/><ellipse cy="14" rx="15" ry="9" fill="#6f4aa6"/>` + hl(-8, -11, 9.5) + hl(8, 7, 4.5) + hl(-3, 19, 2.5);
  else if (k == 'wide') o = `<circle r="26" fill="#fff" stroke="${L}" stroke-width="5"/><circle r="9" fill="${INK}"/>` + hl(-3, -3, 3);
  else if (k == 'heart') o = `<path d="${HEART}" transform="translate(0,3) scale(1.5)" fill="${C.heart || '#ff3d6e'}" stroke="#9c1038" stroke-width="3.5"/>` + hl(-11, -9, 4.5);
  else if (k == 'happy') o = ln('M-18,8Q0,-18 18,8');
  else if (k == 'shut') o = ln('M-18,-3Q0,15 18,-3');
  else if (k == 'sq') o = ln('M16,-13L-11,0L16,13');
  else if (k == 'flat') o = ln('M-16,0H16');
  c.a(p`<g transform="translate(${s * C.ex + (F.look[0])},${C.ey + F.look[1]}) scale(${s * z},${z})">` + o + '</g>');
}
function face(c, C, F) {
  const { ex, ey, line: L } = C, w = 28 * (F.mw || 1);
  let my = C.my, m = F.m;
  c.a(p`<g fill="#ff6088" opacity="${Math.min(.95, .3 + .55 * F.blush)}"><ellipse cx="${-ex - 32}" cy="${ey + 36}" rx="${F.blush > 1 ? 25 : 19}" ry="${F.blush > 1 ? 14 : 11}"/><ellipse cx="${ex + 32}" cy="${ey + 36}" rx="${F.blush > 1 ? 25 : 19}" ry="${F.blush > 1 ? 14 : 11}"/></g>`);
  const g = F.glasses;
  if (g == null || Math.abs(g) > 10) { eye(c, C, F, -1, F.eL); eye(c, C, F, 1, F.eR); }
  for (const s of [-1, 1]) {
    const b = s < 0 ? F.bL : F.bR;
    if (b != null) c.a(p`<path d="M-17,0H17" transform="translate(${s * ex},${ey - 43 + (F.by || 0) - 8 * ((F.es || 1) - 1) * 4}) rotate(${-s * b})" fill="none" stroke="${L}" stroke-width="7"/>`);
  }
  const st = d => c.s(d, 7, L), fill = d => c.s(d, 5, L, MOUTH);
  if (m == 'smile') st(p`M${-w},${my}Q0,${my + 22} ${w},${my}`);
  else if (m == 'frown') st(p`M${-w * .8},${my + 10}Q0,${my - 10} ${w * .8},${my + 10}`);
  else if (m == 'flat') st(p`M${-w * .6},${my + 2}H${w * .6}`);
  else if (m == 'smirk') st(p`M${-w * .8},${my + 4}Q6,${my + 16} ${w},${my - 9}`);
  else if (m == 'wavy') st(p`M${-w},${my + 4}q${w / 4},-10 ${w / 2},0t${w / 2},0t${w / 2},0t${w / 2},0`);
  else if (m == 'o') fill(EL(0, my + 6, 13 * (F.mw || 1), 7 + 15 * F.mo));
  else if (m == 'open') {
    const h = 14 + 34 * F.mo;
    fill(p`M${-w},${my - 2}Q0,${my - 7} ${w},${my - 2}Q${w},${my + h} 0,${my + h}Q${-w},${my + h} ${-w},${my - 2}Z`);
    if (h > 26) c.a(p`<ellipse cx="0" cy="${my + h - 9}" rx="${w * .5}" ry="${h * .2}" fill="${TONGUE}"/>`);
  }
  else if (m == 'wail') {
    const h = 22 + 26 * F.mo;
    fill(p`M${-w},${my + h}Q${-w},${my - 6} 0,${my - 6}Q${w},${my - 6} ${w},${my + h}Q0,${my + h - 14} ${-w},${my + h}Z`);
  }
  else if (m == 'grit') { c.s(RR(-w, my - 8, 2 * w, 22, 9), 5, L, '#fff'); c.s(p`M${-w / 3},${my - 7}v20M${w / 3},${my - 7}v20M${-w + 3},${my + 3}H${w - 3}`, 3, L); }
  else if (m == 'tongue') { st(p`M${-w},${my}Q0,${my + 22} ${w},${my}`); c.s(p`M-4,${my + 11}Q-5,${my + 34} 8,${my + 33}Q20,${my + 32} 18,${my + 8}`, 5, L, TONGUE); }
  if (/smile|smirk|open|tongue|flat|frown/.test(m)) c.s(p`M-20,${my + (m == 'open' ? -3 : m == 'frown' ? 5 : 5)}l6,13l6,-11`, 4, L, '#fff');
  for (const d of F.drops || []) drop(c, d[0], d[1], d[2], d[3] || 0);
  if (g != null) {
    const y = ey + g, gl = 7 * (F.glint || 0);
    c.s(p`M${-ex - 33},${y - 8}L${-ex - 62},${y - 14}M${ex + 33},${y - 8}L${ex + 62},${y - 14}M${-ex + 30},${y - 6}Q0,${y - 16} ${ex - 30},${y - 6}`, 7, '#0c0b14');
    for (const s of [-1, 1]) {
      c.s(RR(s * ex - 34, y - 26, 68, 52, 20), 6, '#0c0b14', '#23203a');
      c.s(p`M${s * ex - 14 + gl},${y + 9}l15,-22M${s * ex + 2 + gl},${y + 11}l8,-12`, 5, '#8f8ab8');
    }
  }
}

// ---- characters. Stage origin is the ground point under the character, y grows downwards.
const CH = {
  imp: { name: 'Чёртик', body: '#ee3f4f', light: '#ff8a7c', dark: '#c41f3d', line: '#6b0f2c', hand: '#ffa08c', heart: '#ffc4d6', deep: '#a3193f', ex: 52, ey: 6, my: 58, sh: [54, -108], arm: 22, rest: [76, -76] }
};
const BODY = {
  imp(c, P, C) {
    const L = C.line, w = clamp(P.tail, -1.2, 1.5);
    for (const s of [-1, 1]) {
      c.g(p`translate(${s * 44},-74) rotate(${s * (26 - 40 * P.wing)}) scale(${s * (1.1 - .2 * P.wing)},1.1)`);
      c.u([{ d: 'M0,6L64,-50Q58,-24 72,-8Q52,-10 47,10Q30,0 4,24Z' }], C.deep, L); c.e();
    }
    const e = [122 + 30 * w, -132 - 10 * w], q = [156 + 22 * w, -78 - 14 * w];
    c.u([{ l: p`M30,-42C${112 + 14 * w},-6 ${q[0]},${q[1]} ${e[0]},${e[1]}`, w: 10 }], C.dark, L);
    c.g(tr(e[0], e[1], Math.atan2(e[1] - q[1], e[0] - q[0]) * 180 / PI + 90));
    c.u([{ d: 'M0,-28C14,-12 22,2 11,10C5,14 -5,14 -11,10C-22,2 -14,-12 0,-28Z' }], C.deep, L); c.e();
    limbs(c, P, C, 0);
    c.u([{ d: EL(-28, -10 + P.feet[0], 25, 15) }, { d: EL(28, -10 + P.feet[1], 25, 15) }], C.deep, L);
    const bd = EL(0, -72, 56, 60);
    c.u([{ d: bd }], C.body, L); c.sh(bd, C, `<ellipse cx="0" cy="-58" rx="34" ry="40" fill="${C.hand}"/>`);
    limbs(c, P, C, 1);
    c.g(p`translate(${P.hx},${-215 + P.hy}) rotate(${P.hr},0,90) scale(${P.hsx},${P.hsy})`);
    const horn = s => p`M${s * 58},-90C${s * 50},-132 ${s * 66},-160 ${s * 102},-172C${s * 92},-148 ${s * 100},-118 ${s * 94},-80Z`;
    c.u([{ d: horn(-1) }, { d: horn(1) }], '#ffe3ad', L);
    c.s('M-88,-112q10,-6 22,-3M-90,-134q9,-5 19,-1M68,-116q10,-5 22,-1M72,-138q9,-4 18,1', 4, '#e0a961');
    const hd = EL(0, 0, 125, 106), ear = s => p`M${s * 110},-34L${s * 164},-58L${s * 124},14Z`;
    c.u([{ d: ear(-1) }, { d: ear(1) }, { d: hd }], C.body, L);
    c.a(p`<path d="M-124,-28L-150,-46L-130,-6ZM124,-28L150,-46L130,-6Z" fill="${C.dark}"/>`);
    c.sh(hd, C);
    face(c, C, P.F); for (const f of P.hp) f(c);
    c.e();
  }
};

// ---- emotions. Each sets the pose P for one character at phase t.
const H = (P, i, k, x, y, r = 0, s = 1, z = 1, f = 0, w = 0) => { P.A[i] = { k, x, y, r, s, z, f, w }; };
const pray = (P, x, y, s = 1.15) => { H(P, 0, 'none', x - 14, y + 34 * s, 0, 1, 2); H(P, 1, 'pray', x, y, 0, s, 2); P.A[1].t = [x + 16, y + 34 * s]; };
const EM = {
  like(t, P) {
    const F = P.F; F.m = 'open'; F.mo = .6; F.bL = F.bR = -6;
    const j = hop(t, 2); P.y = -20 * j; P.sy = 1 + .06 * j - .06 * (bump(t, 0, .07) + bump(t, .5, .07)); P.wing = j; F.eR = 'happy';
    H(P, 1, 'thumb', 150, -165 - 24 * j, 8, 1.35 + .2 * j, 2); H(P, 0, 'fist', -70, -82, 0, .85, 1);
  },
  dislike(t, P) {
    const F = P.F; F.eL = F.eR = 'half'; F.m = 'frown'; F.bL = F.bR = 10;
    const d = bump(t, .25, .13) + bump(t, .62, .13); F.m = 'tongue'; P.rot = -4 * d; P.tail = S(t, 3);
    H(P, 1, 'thumb', 150, -178 + 40 * d, 180, 1.4, 2, 1); H(P, 0, 'fist', -70, -82, 0, .85, 1);
  },
  ok(t, P) {
    const F = P.F;
    const a = pop(t, .08, .3, .86, 1); F.eR = a > .85 ? 'happy' : 'o'; F.m = 'open'; F.mo = .5; P.rot = 5 * a;
    H(P, 1, 'ok', 128, -110 - 74 * a, 10, .7 + .7 * a, 2); P.front.push(c => spark(c, 190, -290, 1.2 * bump(t, .45, .15), 90 * t));
  },
  no(t, P) {
    const F = P.F; F.m = 'frown'; F.bL = F.bR = 14;
    F.eL = F.eR = 'sq'; P.hx = 10 * S(t, 3); P.hr = 3 * S(t, 3); P.tail = S(t, 3, .2);
    H(P, 0, 'fist', 64, -166, 35, 1.15, 2, 0, 28); H(P, 1, 'fist', -64, -166, -35, 1.15, 2, 0, 28); P.A[0].o = [-66, -70]; P.A[1].o = [66, -70];
  },
  facepalm(t, P) {
    const F = P.F; F.m = 'flat'; F.bL = F.bR = -8;
    const a = up(t, .1, .24) * (1 - up(t, .86, .98)), hit = bump(t, .26, .06); F.eL = 'flat'; F.eR = 'shut';
    P.hy = 10 * a + 6 * hit; P.hsy = 1 - .07 * hit; P.hr = 4 * a; P.tail = -.6 * a;
    H(P, 1, 'back', mix(150, 22, a), mix(-120, -205, a), mix(-5, -34, a), mix(1, 1.65, a), 2); P.A[1].c = a; P.A[1].t = [mix(150, 44, a), mix(-112, -178, a)]; P.A[1].q = [mix(110, 150, a), mix(-90, -96, a)];
    P.front.push(c => spark(c, 118, -318, 1.2 * bump(t, .29, .09), 20), c => spark(c, -40, -334, .8 * bump(t, .31, .09), 0));
  },
  angry(t, P) {
    const F = P.F; F.eL = F.eR = 'half'; F.lid = 9; F.bL = F.bR = 26; F.by = 10; F.m = 'grit'; F.blush = 0;
    const k = S(t, 2); P.feet = [-16 * Math.max(0, k), -16 * Math.max(0, -k)]; P.y = -5 * hop(t, 4); P.tail = S(t, 4);
    H(P, 0, 'fist', -142, -128 + 10 * S(t, 4), -10, 1.15, 1); H(P, 1, 'fist', 142, -128 - 10 * S(t, 4), 10, 1.15, 1);
    for (const s of [-1, 1]) { const ph = fr(t * 2 + (s > 0 ? .5 : 0)); P.back.push(c => puff(c, s * (176 + 24 * ph), -262 - 70 * ph, 1.25 * life(ph))); }
    P.hp.push(c => vein(c, 4, -74, 1 + .2 * S(t, 4)));
  },
  love(t, P) {
    const F = P.F, beat = bump(t, .12, .1) + .6 * bump(t, .34, .1); F.eL = F.eR = 'heart'; F.blush = 1; F.m = 'open'; F.mo = .4;
    F.es = 1 + .15 * beat; P.tail = S(t, 1); P.held.push(c => heart(c, 0, -92, 2.7 * (1 + .12 * beat), 0, '#ff9ab8'));
    H(P, 0, 'back', -72, -66, 62, .8, 2, 1); H(P, 1, 'back', 72, -66, -62, .8, 2);
  },
  laugh(t, P) {
    const F = P.F; F.eL = F.eR = 'sq'; F.m = 'open'; F.mo = .85 + .15 * S(t, 6); F.bL = F.bR = -10;
    P.rot = -7; P.y = -7 * hop(t, 6); P.hy = 5 * S(t, 6); P.tail = S(t, 3);
    H(P, 1, 'point', 158, -140, 62, 1.3, 2); H(P, 0, 'back', -42, -72, 50, .9, 1, 1); tears(P, t, 2, [-1, 1], 128);
  },
  cry(t, P) {
    const F = P.F; F.bL = F.bR = -22; F.blush = .5;
    F.eL = F.eR = 'sq'; F.m = 'wail'; F.mo = .7 + .3 * S(t, 2); P.hy = -4 + 4 * S(t, 2); P.sy = 1 + .03 * S(t, 2); P.tail = -.8;
    H(P, 0, 'fist', -112, -108 - 6 * S(t, 2), 0, 1, 1); H(P, 1, 'fist', 112, -108 - 6 * S(t, 2), 0, 1, 1);
    P.hp.push(c => { for (const k of [-1, 1]) { const d = p`M${k * 52},22Q${k * (61 + 4 * S(t, 2))},60 ${k * 56},93`; c.s(d, 20, '#1f78bd'); c.s(d, 13, '#7fd0ff'); } });
    for (const k of [-1, 1]) for (let i = 0; i < 2; i++) { const ph = fr(t * 2 + i / 2 + (k > 0 ? .25 : 0)); P.front.push(c => drop(c, k * (62 + 22 * ph), -122 + 80 * ph * ph, .8 * life(ph))); }
  },
  shock(t, P) {
    const F = P.F, a = pop(t, .08, .24, .82, 1), on = a > .05;
    F.eL = F.eR = on ? 'wide' : 'o'; F.m = on ? 'o' : 'flat'; F.mo = a; F.bL = F.bR = -8; F.by = -12 * a; F.blush = 0;
    P.y = -16 * a; P.sy = 1 + .05 * a; P.sx = 1 - .03 * a; P.tail = 1.5 * a; P.wing = a; marks(P, a, 196);
    H(P, 0, 'open', -160, -110 - 100 * a, -30, 1.2, 1, 1); H(P, 1, 'open', 160, -110 - 100 * a, 30, 1.2, 1);
  },
  think(t, P) {
    const F = P.F; F.look = [7, -7]; F.bL = -4; F.bR = -16; F.m = 'flat';
    const tap = bump(t, .2, .07) + bump(t, .4, .07) + bump(t, .6, .07); P.hr = -5; P.tail = 1 + .3 * S(t, 2); F.m = 'smirk';
    H(P, 1, 'point', 46, -126 + 8 * tap, -28, 1.1, 2); dots(P, t, 1);
  },
  hi(t, P) {
    const F = P.F; F.m = 'open'; F.mo = .7; F.bL = F.bR = -8;
    P.rot = 2 + 3 * S(t, 3); P.y = -8 * hop(t, 3); P.wing = .5 + .5 * S(t, 6);
    H(P, 1, 'open', 132 + 8 * S(t, 3), -256, 20 * S(t, 3), 1.35, 2); H(P, 0, 'fist', -70, -82, 0, .85, 1);
  },
  thanks(t, P) {
    const F = P.F; F.eL = F.eR = 'happy'; F.blush = .9;
    const b = bump(t, .25, .15) + bump(t, .68, .15); P.hy = 26 * b; P.hsy = 1 - .05 * b; P.sy = 1 - .05 * b; P.tail = .5 + .5 * S(t, 2);
    if (b > .5) F.eL = F.eR = 'shut'; pray(P, 0, -86);
    P.front.push(c => heart(c, 0, -352, 1.1 * bump(t, .47, .2), 0));
  },
  party(t, P) {
    const F = P.F; F.m = 'open'; F.mo = 1; F.eL = F.eR = 'happy'; F.bL = F.bR = -8;
    const j = hop(t, 2); P.y = -20 * j; P.sy = 1 + .05 * j; P.wing = j; P.tail = S(t, 2);
    H(P, 0, 'fist', -150, -225 - 26 * S(t, 2), -12, 1.15, 2); H(P, 1, 'fist', 150, -225 + 26 * S(t, 2), 12, 1.15, 2);
    P.hp.push(c => hat(c, 0, -98, 4 * S(t, 2), .7));
    for (let i = 0; i < 22; i++) {
      const ph = fr(t + rnd(i)), x = -215 + 430 * rnd(i + 50);
      (Math.abs(x) > 130 ? P.front : P.back).push(c => conf(c, x + 12 * S(ph, 2, rnd(i)), -400 + 400 * ph, 1.2 * sm(ph * 5) * (1 - up(ph, .8, 1)), (i % 2 ? 1 : -1) * 360 * ph + i * 40, i));
    }
  },
  sleep(t, P) {
    const F = P.F; F.eL = F.eR = 'shut'; F.m = 'o'; F.mw = .7; F.mo = .15 + .25 * (.5 + .5 * S(t, 1)); F.blush = .6;
    const a = up(t, .05, .62) * (1 - up(t, .7, .78)); P.hy = 20 * a; P.hr = 11 * a; P.wing = 0; P.tail = -.6 + .1 * S(t, 1);
    P.hp.push(c => c.a(p`<circle cx="${34}" cy="${52 - 12 * a}" r="${5 + 21 * a}" fill="#c9ecff" stroke="#2f83c6" stroke-width="4"/><path d="M${28 - 8 * a},${46 - 22 * a}q${4 * a},${-6 * a} ${10 * a},${-6 * a}" fill="none" stroke="#fff" stroke-width="4"/>`));
    zzz(P, t, 130, -300);
  },
  cool(t, P) {
    const F = P.F; F.m = 'smirk'; F.bL = 4; F.bR = -10; F.by = -14; F.glint = S(t, 1); F.blush = 0;
    const a = pop(t, .18, .36, .88, 1); F.glasses = -62 * (1 - a); F.eL = F.eR = 'half'; F.by = a > .5 ? -14 : 0; P.hy = 8 * bump(t, .24, .08); P.tail = .6 + .4 * S(t, 1);
    if (a < .5) F.bL = F.bR = null;
    H(P, 0, 'fist', -66, -62, 0, .9, 1); H(P, 1, 'fist', 66, -62, 0, .9, 1);
  },
  shy(t, P) {
    const F = P.F; F.blush = 1; F.m = 'wavy'; F.mw = .7; F.bL = F.bR = -12; F.look = [-8, 7];
    const g = 9 * hop(t, 3); F.blush = 1.6; P.rot = 3 * S(t, 1); P.tail = .3 + .4 * S(t, 2); P.feet = [0, -6 * hop(t, 1)];
    H(P, 0, 'point', -93 - g, -112, 90, 1.25, 2); H(P, 1, 'point', 93 + g, -112, -90, 1.25, 2, 1);
  },
  hug(t, P) {
    const F = P.F; F.eL = F.eR = 'happy'; F.m = 'open'; F.mo = .5; F.blush = .8;
    const a = pop(t, .06, .26, .86, 1); P.y = -10 * hop(t, 2) * a; P.wing = a; P.sy = 1 + .04 * a; P.tail = S(t, 2);
    H(P, 0, 'open', mix(-90, -162, a), mix(-80, -184, a) - 8 * S(t, 2) * a, -28 * a, 1.15, 1, 1); H(P, 1, 'open', mix(90, 162, a), mix(-80, -184, a) - 8 * S(t, 2) * a, 28 * a, 1.15, 1);
    for (const k of [-1, 1]) P.front.push(c => heart(c, k * 186, -296 - 10 * a, 1.05 * bump(t, .5, .32), k * 14));
    P.front.push(c => heart(c, 0, -346, 1.2 * bump(t, .45, .3), 0));
  },
  wink(t, P) {
    const F = P.F;
    const w = bump(t, .4, .25), ph = clamp((t - .36) / .5); F.eR = w > .4 ? 'happy' : 'o'; F.m = 'tongue'; P.rot = 4 * w; F.bL = -10; F.bR = 6;
    H(P, 1, 'point', 150, -165 - 12 * w, 48 - 14 * w, 1.3, 2); H(P, 0, 'fist', -70, -82, 0, .85, 1);
    P.front.push(c => star(c, 78 + 112 * ph, -244 - 58 * ph, 1.2 * life(ph), 220 * ph));
  },
  please(t, P) {
    const F = P.F; F.eL = F.eR = 'big'; F.bL = F.bR = -24; F.m = 'wavy'; F.mw = .6; F.blush = .7;
    const k = S(t, 4); F.es = 1.1; P.hy = 3 * k; P.tail = -.3 + .2 * S(t, 2); pray(P, 0, -86 + 6 * k, 1.1);
    P.front.push(c => c.u([{ l: EL(0, -396 + 4 * S(t, 1), 46, 11), w: 9 }], GOLD, GOLDL, 7));
  }
};

// names, loop lengths in seconds and best still phases
const META = {
  like: ['Лайк', 1.4, .25], dislike: ['Дизлайк', 1.6, .25],
  ok: ['Ок', 1.8, .45], no: ['Нет', 1.5, .08],
  facepalm: ['Фейспалм', 2, .5], angry: ['Злой', 1.2, .12],
  love: ['Любовь', 1.4, .12], laugh: ['Смех до слёз', 1.5, .1],
  cry: ['Плачу', 1.6, .3], shock: ['Шок', 1.8, .4],
  think: ['Думаю', 2.4, .5], hi: ['Привет', 1.5, .08],
  thanks: ['Спасибо', 2, .25], party: ['Ура', 1.4, .25],
  sleep: ['Сплю', 2.4, .5], cool: ['Крутой', 2, .6],
  shy: ['Смущён', 1.8, .17], hug: ['Обнимаю', 2, .5],
  wink: ['Подмигиваю', 1.8, .45], please: ['Умоляю', 1.6, .3]
};
const IDS = Object.keys(CH);

function draw(ch, em, t, uid = '') {
  const C = CH[ch]; if (!C || !EM[em]) throw new Error('unknown sticker ' + ch + '/' + em);
  t = fr(+t || 0);
  const P = {
    x: 0, y: 0, rot: 0, sx: 1, sy: 1, hx: 0, hy: 0, hr: 0, hsx: 1, hsy: 1,
    tail: .5 * S(t, 1), wing: .3 + .2 * S(t, 2), feet: [0, 0],
    F: { eL: 'o', eR: 'o', m: 'smile', mo: .5, blink: bump(t, .92, .05), blush: .3, look: [0, 0] },
    A: [0, 1].map(i => ({ k: 'fist', x: (i ? 1 : -1) * C.rest[0], y: C.rest[1], r: 0, s: .85, z: 1 })),
    back: [], held: [], front: [], hp: []
  };
  EM[em](t, P);
  P.sy *= 1 + .012 * S(t, 2, .1); // breathing
  const c = ctx(ch + '-' + em + uid + '-');
  c.g('translate(256,452) scale(.96)');
  for (const f of P.back) f(c);
  c.g(p`translate(${P.x},${P.y}) rotate(${P.rot}) scale(${P.sx},${P.sy})`);
  BODY[ch](c, P, C);
  for (const f of P.held) f(c);
  limbs(c, P, C, 2);
  c.e();
  for (const f of P.front) f(c);
  c.e();
  return c.out();
}

globalThis.Stickers = {
  characters: IDS.map(id => ({ id, name: CH[id].name })),
  emotions: Object.keys(META).map(id => ({ id, name: META[id][0] })),
  draw,
  seconds: (ch, em) => META[em][1],
  still: (ch, em) => META[em][2]
};
})();
