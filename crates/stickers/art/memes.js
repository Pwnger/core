// Meme stickers: five packs, no text on any of them. draw(pack, id, t) is a pure function of the phase t in 0..1, frame 512 x 512.
(function () {
'use strict';
const PI = Math.PI, TAU = PI * 2, sin = Math.sin, cos = Math.cos, abs = Math.abs;
const r = n => Math.round(n * 100) / 100;
const p = (s, ...v) => s.reduce((a, x, i) => a + x + (i < v.length ? (typeof v[i] == 'number' ? r(v[i]) : v[i]) : ''), '');
const clamp = (x, a = 0, b = 1) => x < a ? a : x > b ? b : x, fr = x => x - Math.floor(x), mix = (a, b, k) => a + (b - a) * k;
const S = (t, n = 1, ph = 0) => sin(TAU * (n * t + ph));
const up = (t, a, b) => { const x = clamp((t - a) / (b - a)); return x * x * (3 - 2 * x); };
const back = x => { x = clamp(x) - 1; return 1 + 2.9 * x * x * x + 1.9 * x * x; };
const pop = (t, a, b, c, d) => back((t - a) / (b - a)) * (1 - up(t, c, d));
const bump = (t, c, w) => { const d = abs(fr(t - c + .5) - .5); return d < w ? .5 + .5 * cos(PI * d / w) : 0; };
const snap = (t, n = 1) => clamp(.5 + 2.6 * S(t, n)); // two poses with a quick jerk between them
const life = x => Math.pow(Math.max(0, sin(PI * x)), .6);
const E = (x, y, a, b = a) => p`M${x - a},${y}a${a},${b} 0 1,0 ${2 * a},0a${a},${b} 0 1,0 ${-2 * a},0Z`;
const R = (x, y, w, h, q) => p`M${x + q},${y}h${w - 2 * q}a${q},${q} 0 0,1 ${q},${q}v${h - 2 * q}a${q},${q} 0 0,1 ${-q},${q}h${2 * q - w}a${q},${q} 0 0,1 ${-q},${-q}v${2 * q - h}a${q},${q} 0 0,1 ${q},${-q}Z`;
const T = (x, y, rot = 0, sx = 1, sy = sx) => p`translate(${x},${y}) rotate(${rot}) scale(${sx},${sy})`;
const HEART = 'M0,30C-56,-10 -30,-48 0,-20C30,-48 56,-10 0,30Z', DROP = 'M0,-20C10,-4 14,2 14,8A14,14 0 1,1 -14,8C-14,2 -10,-4 0,-20Z';
const INK = '#2b2230', W = 8;

// `o` is the white die-cut pass, `a` the artwork on top of it
function board() {
  let o = '', a = '';
  const c = {
    g(t, f) { t = `<g transform="${t}">`; o += t; a += t; f(); o += '</g>'; a += '</g>'; },
    // clips to a rectangle with a nested svg, so no ids are needed
    clip(x, y, w, h, f) { const v = `<svg x="${x}" y="${y}" width="${w}" height="${h}" viewBox="${x} ${y} ${w} ${h}">`; o += v; a += v; f(); o += '</svg>'; a += '</svg>'; },
    // merged silhouette: one ink outline around several paths
    u(ds, fill, line = INK, w = W) {
      for (const d of ds) o += `<path d="${d}" stroke-width="${2 * w + 20}"/>`;
      for (const d of ds) a += `<path d="${d}" fill="${line}" stroke="${line}" stroke-width="${2 * w}"/>`;
      for (const d of ds) a += `<path d="${d}" fill="${fill}"/>`;
    },
    // limb: a thick stroke with an ink outline
    l(d, w, fill, line = INK, e = W) {
      o += `<path d="${d}" fill="none" stroke-width="${w + 2 * e + 20}"/>`;
      a += `<path d="${d}" fill="none" stroke="${line}" stroke-width="${w + 2 * e}"/><path d="${d}" fill="none" stroke="${fill}" stroke-width="${w}"/>`;
    },
    // inner details, no contour
    s(d, col = INK, w = W, fill = 'none', x = '') { a += `<path d="${d}" fill="${fill}" stroke="${col}" stroke-width="${w}" ${x}/>`; },
    f(d, fill, op = 1) { a += `<path d="${d}" fill="${fill}" stroke="none"${op < 1 ? ` opacity="${r(op)}"` : ''}/>`; },
    out: () => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="-10 -10 532 532"><g stroke-linecap="round" stroke-linejoin="round"><g fill="#fff" stroke="#fff">${o}</g>${a}</g></svg>`
  };
  return c;
}
const drop = (c, x, y, s, rot = 0) => { if (s > .05) c.g(T(x, y, rot, s), () => { c.u([DROP], '#7fd0ff', '#1f6fae', 6); }); };
const heart = (c, x, y, s, rot = 0) => { if (s > .05) c.g(T(x, y, rot, s), () => { c.u([HEART], '#ff4d73', '#8c1238', 7); c.s('M-24,-14q3,-10 12,-10', '#fff', 6); }); };
const steam = (c, x, y, t) => { for (let i = 0; i < 3; i++) { const h = fr(t + i / 3), a = life(h); if (a > .1) c.l(p`M${x + (i - 1) * 42},${y - 60 * h}q${-14 * a},${-14 * a} 0,${-28 * a}t0,${-28 * a}`, 9 * a, '#fff', '#9aa0bb', 4); } };

// ================= 1. Sages: marble busts, a solemn face and one small mishap
const M = { a: '#f0eadf', b: '#d3c8ba', c: '#b3a698', d: '#fffdf8' };
const curls = (list, q) => list.map(([x, y, k]) => E(x, y, q * (k || 1)));
const SIDE = [[-84, -92], [-88, -122], [84, -92], [88, -122], [-80, -66], [80, -66]];
const swirl = (c, list, q) => { for (const [x, y, k] of list) { const z = q * (k || 1) * .5; c.s(p`M${x - z},${y + z * .3}a${z},${z} 0 1,1 ${z},${z}`, M.c, 6); } };
const TOP = [[-80, -118], [-86, -158], [-66, -194, 1.1], [-28, -214, 1.15], [14, -217, 1.15], [54, -202, 1.1], [82, -166], [82, -122]];
const BEARD = [[-70, -58], [-66, -18, 1.1], [-46, 20, 1.15], [-14, 44, 1.2], [22, 42, 1.2], [50, 16, 1.15], [68, -20, 1.1], [71, -60], [-20, 6, 1.2], [20, 6, 1.2]];
function bust(c, kind, q) {
  q = Object.assign({ x: 0, y: 0, hr: 0, hx: 0, hy: 0, turn: 0, lx: 0, ly: 0, lid: .22, bl: 0, br: 0, by: 0, m: 'flat', mo: 0, crack: 0, eye: 1, cross: 0 }, q);
  c.g(T(256 + q.x, 396 + q.y), () => {
    c.u([R(-56, 66, 112, 34, 6)], M.b);
    c.u(['M-132,34C-132,-22 -62,-18 -46,-44L46,-44C62,-18 132,-22 132,34C112,72 52,58 40,76H-40C-52,58 -112,72 -132,34Z'], M.a);
    c.f('M46,-44C62,-18 132,-22 132,34C112,72 52,58 40,76H16C40,40 70,30 60,0C54,-18 40,-20 30,-44Z', M.b);
    if (kind == 'lady') c.s('M-104,0Q0,74 104,0M-90,-10Q0,50 90,-10', M.c, 6);
    else c.s('M-112,6C-50,20 10,40 34,70M-86,-10C-20,0 40,24 62,56M-124,30C-80,36 -50,46 -34,66', M.c, 6);
    if (q.under) q.under(c);
    c.g(p`translate(${q.hx},${-34 + q.hy}) rotate(${q.hr}) rotate(${q.turn},0,-100)`, () => {
      if (kind == 'lady') { c.u([E(6, -238, 40, 34)], M.b); c.s('M-20,-246q26,-22 52,0M-22,-230q28,-20 56,0', M.c, 6); }
      if (kind != 'lady') c.u([E(-80, -88, 15, 22), E(80, -88, 15, 22)], M.a);
      if (kind == 'beard') c.u([...curls(BEARD, 27), ...curls(TOP, 26), ...curls(SIDE, 24)], M.b);
      if (kind == 'laurel') c.u(curls(TOP, 24), M.b);
      if (kind == 'lady') c.u(['M-92,-40C-122,-120 -90,-226 0,-226C90,-226 122,-120 92,-40C80,-20 -80,-20 -92,-40Z'], M.b);
      const jaw = 'M-76,-150C-76,-204 76,-204 76,-150L73,-72C66,-22 30,4 0,4C-30,4 -66,-22 -73,-72Z';
      c.u([jaw], M.a);
      c.f('M76,-150L73,-72C66,-22 30,4 0,4C40,-20 52,-50 54,-90L52,-178C66,-172 76,-164 76,-150Z', M.b);
      if (kind == 'beard') { c.f([...curls(BEARD, 26), ...curls(TOP, 25), ...curls(SIDE, 23)].join(''), M.b); swirl(c, SIDE.slice(0, 4), 24); swirl(c, BEARD, 25); swirl(c, TOP, 25); }
      if (kind == 'laurel') {
        c.f(curls(TOP.slice(1, 7), 22).join(''), M.b); swirl(c, TOP, 24);
        for (const s of [-1, 1]) for (let i = 0; i < 5; i++) { const g = -PI / 2 + s * (.26 + i * .29); c.g(T(96 * cos(g), -122 + 92 * sin(g), g * 180 / PI + 90 - s * 52, 1), () => c.u(['M0,20C-17,6 -13,-20 0,-32C13,-20 17,6 0,20Z'], i % 2 ? '#7fae4b' : '#94c25a', '#38521f', 5)); }
      }
      if (kind == 'lady') { c.f('M-80,-92C-74,-150 -30,-176 0,-186C30,-176 74,-150 80,-92L88,-150C70,-216 -70,-216 -88,-150Z', M.b); c.s('M0,-220C-8,-196 -70,-176 -80,-96M0,-220C8,-196 70,-176 80,-96M-40,-204Q-84,-170 -92,-110M40,-204Q84,-170 92,-110', M.c, 6); for (const s of [-1, 1]) c.u([E(s * 84, -38, 9)], '#f2c04a', '#7a5410', 5); }
      // face
      for (const s of [-1, 1]) {
        const x = s * 36, b = s < 0 ? q.bl : q.br;
        c.s(E(x, -104, 21, 17 * q.eye), INK, 6, M.d);
        if (!q.shut) c.f(E(x + 9 * (q.lx - s * q.cross), -104 + 7 * q.ly, 7.5), INK);
        const h = q.shut ? 1 : q.lid;
        if (h > .05) c.s(p`M${x - 23},${-104}C${x - 20},${-126 * 1} ${x + 20},${-126} ${x + 23},${-104}Q${x},${mix(-128, -88, h)} ${x - 23},${-104}Z`, INK, 6, M.b);
        c.s(p`M${x - 25},${-133 + q.by - b - s * 3}Q${x},${-146 + q.by - b} ${x + 25},${-133 + q.by - b + s * 3}`, INK, 9);
      }
      c.s('M-9,-122C-9,-100 -14,-84 -19,-68Q-12,-56 0,-58Q12,-56 19,-68C14,-84 9,-100 9,-122', INK, 6, M.a);
      if (kind == 'beard') c.s('M0,-48C-16,-60 -44,-46 -54,-22C-34,-30 -12,-28 0,-38C12,-28 34,-30 54,-22C44,-46 16,-60 0,-48Z', INK, 5, M.b);
      const y = kind == 'beard' ? -20 : -32;
      if (q.m == 'flat') c.s(p`M-20,${y}H20`, INK, 7);
      if (q.m == 'smile') c.s(p`M-26,${y - 4}Q0,${y + 14} 26,${y - 4}`, INK, 7);
      if (q.m == 'smirk') c.s(p`M-20,${y + 2}Q8,${y + 8} 27,${y - 9}`, INK, 7);
      if (q.m == 'down') c.s(p`M-20,${y + 6}Q0,${y - 8} 20,${y + 6}`, INK, 7);
      if (q.m == 'side') c.s(p`M-18,${y + 3}L20,${y - 4}`, INK, 7);
      if (q.m == 'o') c.s(E(0, y + 4, 10 + 5 * q.mo, 5 + 14 * q.mo), INK, 6, '#5b2536');
      if (q.m == 'laugh') { c.s(p`M-32,${y - 8}Q0,${y - 2} 32,${y - 8}Q28,${y + 14 + 14 * q.mo} 0,${y + 14 + 14 * q.mo}Q-28,${y + 14 + 14 * q.mo} -32,${y - 8}Z`, INK, 6, '#5b2536'); c.f(p`M-24,${y - 5}Q0,${y + 1} 24,${y - 5}L22,${y + 3}Q0,${y + 8} -22,${y + 3}Z`, '#fff'); }
      if (q.crack > .02) { const pts = [[34, -196], [22, -168], [44, -146], [58, -118], [50, -84], [66, -60], [44, -30]], n = q.crack * 6; let d = 'M34,-196'; for (let i = 1; i <= 6; i++) { const k = clamp(n - i + 1); if (k > 0) d += p`L${mix(pts[i - 1][0], pts[i][0], k)},${mix(pts[i - 1][1], pts[i][1], k)}`; } c.s(d, INK, 7); if (n > 3) c.s('M58,-118l14,-12M44,-146l-14,4', INK, 5); }
      if (q.on) q.on(c);
    });
    if (q.over) q.over(c);
  });
}
const shades = (c, y) => { c.g(T(0, y), () => { c.u([R(-68, -124, 62, 42, 12), R(6, -124, 62, 42, 12), R(-76, -124, 152, 11, 5)], '#17131f', '#17131f', 4); c.s('M-52,-94l16,-18M-38,-92l10,-12M22,-94l16,-18M36,-92l10,-12', '#8d86a8', 5); }); };
const SAGES = {
  noarms: ['No hands', '😩 🪰 🤷', 2.6, .6, (c, t) => {
    const a = up(t, .22, .36) * (1 - up(t, .84, .94)), g = TAU * t * 3;
    bust(c, 'beard', { hr: 5 * S(t, 10) * a, cross: .95 * a, ly: .9 * a, lx: (1 - a) * cos(g), lid: .15, bl: 7 * a, br: -3 * a, m: a > .5 ? 'side' : 'flat' });
    c.g(T(mix(256 + 150 * cos(g), 256, a), mix(230 + 46 * sin(g), 296, a), 16 * S(t, 3)), () => {
      for (const k of [-1, 1]) c.g(T(k * 7, -4, k * (48 + 22 * S(t, 13))), () => c.u(['M0,0C-13,-10 -11,-34 0,-36C11,-34 13,-10 0,0Z'], '#d9f0ff', INK, 4));
      c.u([E(0, 0, 11, 14)], '#5a4668', INK, 4); c.f(E(-6, 9, 5) + E(6, 9, 5), '#ff4d73');
    });
  }],
  spin: ['Dizzy', '😵 😵‍💫 🌀', 1.6, .36, (c, t) => { const a = up(t, .08, .82); bust(c, 'laurel', { turn: 360 * a, hy: -16 * life(clamp((t - .05) / .8)), eye: 1.1, lid: 0, lx: cos(TAU * t * 2), ly: sin(TAU * t * 2), m: 'o', mo: .4 }); }],
  crack: ['Cracking up', '😂 🤣 😆', 1.8, .62, (c, t) => { const k = up(t, .15, .55) * (1 - up(t, .94, 1)); bust(c, 'beard', { y: 4 * S(t, 8), hr: 3 * S(t, 4), shut: 1, by: -4, m: 'laugh', mo: .6 + .4 * S(t, 8), crack: k }); for (let i = 0; i < 3; i++) { const h = clamp((t - .45 - i * .07) / .36); if (h > 0 && h < 1) c.g(T(330 + 60 * h + 18 * i, 230 + 30 * i + 190 * h * h, 300 * h, life(h)), () => c.u(['M-12,-8L6,-14L14,6L-4,12Z'], M.b, INK, 5)); } }],
  rock: ['Patience', '🗿 😐 🧘', 2.6, .62, (c, t) => c.g(T(256, 497, 0, .86) + ' translate(-256,-497)', () => {
    const u = up(t, .4, .46) * (1 - up(t, .8, .86)), k = snap(t, 3);
    bust(c, 'laurel', { shut: bump(t, .22, .035) > .3, lid: mix(.4, .1, u), ly: mix(.2, -1, u), by: -5 * u, m: 'flat' });
    c.g(T(256, 158, 0, .36) + ' translate(-256,-482)', () => pigeon(c, { hx: mix(-74, -98, k), hy: mix(-326, -296, k), hr: mix(6, -10, k) }));
  })],
  wise: ['Deal with it', '😎 🧐 🔥', 2, .6, (c, t) => { const a = pop(t, .12, .36, .9, 1); bust(c, 'beard', { hy: 7 * bump(t, .3, .06), m: t > .3 && t < .92 ? 'smirk' : 'flat', on: c => { if (a > .02) shades(c, -190 * (1 - a)); } }); }],
  century: ['Still waiting', '⏳ 🕸️ 🙄', 3, .5, (c, t) => {
    const y = 60 + 74 * (.5 - .5 * cos(TAU * t)); bust(c, 'lady', { lx: .9 * up(t, .3, .36) * (1 - up(t, .7, .76)), ly: .3, lid: .45, m: 'side', on: c => c.s('M-92,-150C-70,-160 -64,-190 -66,-212M-104,-120C-60,-140 -40,-180 -36,-222M-96,-206L-50,-150M-112,-170L-44,-190M-60,-228L-76,-136', '#8d86a8', 4) });
    c.l(p`M424,-20V${190 + y}`, 1, INK, INK, 1.5); c.g(T(424, 206 + y, 6 * S(t, 3)), () => { c.l('M-12,0l-22,-12l-8,16M-12,6l-20,4l-4,18M12,0l22,-12l8,16M12,6l20,4l4,18', 1, INK, INK, 2.5); c.u([E(0, 4, 17, 19)], '#5a4668', INK, 4); c.f(E(-6, 6, 5) + E(6, 6, 5), '#fff'); c.f(E(-6, 8, 2.4) + E(6, 8, 2.4), INK); });
  }],
  pizza: ['Pizza time', '🍕 😋 🍽️', 1.6, .3, (c, t) => { const k = abs(S(t, 2)); bust(c, 'laurel', { lid: .3, ly: 1, m: 'o', mo: .25 + .5 * k, hy: 3 * k, on: c => c.g(T(0, -16 + 5 * k, 0, .9), () => { c.u(['M-54,64Q0,88 54,64L6,-14Q0,-22 -6,-14Z'], '#ffcf4a', '#7a3a10', 7); c.s('M-54,64Q0,88 54,64', '#7a3a10', 26); c.s('M-54,64Q0,88 54,64', '#e39a45', 13); c.f(E(-4, 18, 9) + E(-20, 44, 10) + E(17, 42, 10), '#e0432f'); c.l('M30,50q4,14 0,' + r(24 + 12 * k), 7, '#ffcf4a', '#7a3a10', 4); }) }); }],
  think: ['Thinking', '🤔 🤫 💭', 2.4, .4, (c, t) => { bust(c, 'beard', { lx: -.8 + .3 * S(t, 1), ly: -.9, lid: .1, bl: 8, m: 'side', hr: -5 }); [[392, 236, 9], [420, 206, 13], [450, 164, 19]].forEach(([x, y, z], i) => { const k = pop(t, .1 + .15 * i, .24 + .15 * i, .88, 1); if (k > .1) c.u([E(x, y, z * k)], '#fff', '#8087a8', 5); }); }],
  meh: ['Meh', '😒 🤷 👎', 2, .5, (c, t) => { const a = snap(t); bust(c, 'lady', { hr: mix(-7, 7, a), hx: mix(-6, 6, a), lid: .48, lx: mix(-.8, .8, a), br: 10 * a, bl: 10 * (1 - a), m: 'down' }); }],
  chat: ['Scrolling', '📱 👀 💬', 2, .3, (c, t) => { bust(c, 'beard', { hr: 4, hy: 6, lid: .35, ly: 1, lx: .5 * S(t, 2), over: c => { c.g(T(0, 62, -4), () => { c.u([R(-52, -38, 104, 76, 10)], '#2b2f45'); c.f(R(-42, -28, 84, 56, 5), '#bfe4ff'); for (let i = 0; i < 4; i++) { const y = -22 + 56 * fr(i / 4 + t); if (y < 20) c.f(R(i % 2 ? -4 : -36, y, 40, 9, 4), i % 2 ? '#4f8dff' : '#fff'); } }); } }); }],
  friday: ['Party', '🎉 🥳 🍾', 1.2, .12, (c, t) => { const k = snap(t, 1); bust(c, 'laurel', { hr: mix(-9, 9, k), hy: -8 * abs(S(t, 1)), eye: 1, lid: .2, m: 'flat', on: c => c.g(T(54, -196, 22, .66), () => { c.u(['M-40,0L0,-92L40,0Z'], '#4f8dff'); c.f('M-28,-28L17,-44L9,-68L-17,-54Z', '#ffd23f'); c.u([E(0, -94, 13)], '#ff4d73', INK, 6); }), under: c => { } }); for (let i = 0; i < 14; i++) { const h = fr(t + i * .381), x = i % 2 ? 30 + 100 * fr(i * .73) : 382 + 100 * fr(i * .57); c.g(T(x, 120 + 360 * h, 360 * h + i * 50, life(h)), () => c.u([i % 3 ? R(-10, -5, 20, 10, 2) : E(0, 0, 7)], ['#ff4d73', '#ffd23f', '#4f8dff', '#3ed6a0'][i % 4], ['#ff4d73', '#ffd23f', '#4f8dff', '#3ed6a0'][i % 4], 1)); } }],
  stun: ['Shocked', '😱 😳 😶', 1.8, .4, (c, t) => { const a = pop(t, .1, .2, .85, 1); bust(c, 'lady', { x: 3 * S(t, 12) * a, eye: 1 + .55 * a, lid: .25 * (1 - a), by: -15 * a, m: 'o', mo: .2 + .8 * a, hy: -10 * a }); if (a > .3) for (const s of [-1, 1]) for (let i = 0; i < 3; i++) { const g = -PI / 2 + s * (1.05 + .3 * i); c.l(p`M${256 + 142 * cos(g)},${260 + 142 * sin(g)}L${256 + (142 + 34 * a) * cos(g)},${260 + (142 + 34 * a) * sin(g)}`, 9, '#ffb400', '#8a5800', 4); } }]
};

// ================= 2. Pigeon: one silly move on a loop, eyes empty
const G = { a: '#98a3b8', b: '#7a859d', c: '#59637c', l: '#2c3146', leg: '#ff7f6b' };
function pigeon(c, q) {
  q = Object.assign({ x: 0, y: 0, rot: 0, sx: 1, sy: 1, hx: -78, hy: -318, hr: 0, bk: 0, wing: 0, puff: 0, legs: [0, 0], px: 0, py: 0, z: 1 }, q);
  const foot = (x, dx) => { const h = Math.max(0, dx > 0 ? 0 : 0); c.l(p`M${x},-56L${x + dx},${-6 - h}M${x + dx},-6l-30,4M${x + dx},-6l-16,12M${x + dx},-6l22,6`, 9, G.leg, '#8c2b22', 5); };
  c.g(p`translate(${256 + q.x},${482 + q.y}) rotate(${q.rot}) scale(${q.sx * q.z},${q.sy * q.z})`, () => {
    if (!q.nolegs) { foot(34, q.legs[1]); foot(-22, q.legs[0]); }
    c.u(['M104,-150L212,-122L206,-84L96,-76Z'], G.c, G.l);
    const f = 16 * q.puff;
    c.u([p`M${-108 - f},-150C${-118 - f},-76 -50,-44 14,-46C84,-48 118,-70 150,-104C130,-168 84,-214 4,-222C-60,-226 ${-100 - f},-206 ${-108 - f},-150Z`], G.a, G.l);
    c.f('M-86,-92C-60,-56 -20,-50 14,-50C74,-52 110,-72 140,-104C90,-82 -20,-76 -86,-92Z', G.b);
    // neck, with the shiny band
    const n = [-46, -168], h = [q.hx, q.hy], at = k => [mix(n[0], h[0], k), mix(n[1], h[1], k)];
    const nw = 88 + 34 * q.puff;
    c.l(p`M${n[0]},${n[1]}L${h[0]},${h[1]}`, nw, G.b, G.l);
    c.f(E(n[0] - 2, n[1] + 4, 52 + f, 48), G.a);
    [['#3fae8c', .22, .46], ['#8c63c7', .46, .66]].forEach(([col, a, b]) => { a = at(a); b = at(b); c.s(p`M${a[0]},${a[1]}L${b[0]},${b[1]}`, col, nw, 'none', 'stroke-linecap="butt"'); });
    if (q.neck) q.neck(c, at);
    c.g(T(q.hx, q.hy, q.hr), () => {
      c.u([p`M-40,10L-92,${22 + 6 * q.bk}L-34,34Z`].map(d => d), '#e8a13c', G.l, 7); // lower beak sits under the head
      if (q.bk > .02) { c.g(T(-34, 14, -34 * q.bk), () => c.u(['M0,-2L-66,10L2,24Z'], '#e8a13c', G.l, 7)); c.f(p`M-40,4L-78,${8 + 4 * q.bk}L-36,${20 + 22 * q.bk}Z`, '#8c2440'); }
      c.u([E(0, 0, 57, 53)], G.b, G.l);
      c.g(T(-44, 0, 22 * q.bk), () => { c.u(['M0,-14L-60,8Q-64,18 -54,18L4,16Z'], '#f2b04a', G.l, 7); c.u([E(-6, -12, 14, 9)], '#fff', G.l, 6); });
      const es = q.es || 1;
      c.s(E(-4, -14, 22 * es), G.l, 6, q.eye || '#ff9a2e'); c.f(E(-4 + q.px, -14 + q.py, 8.5), '#17131f'); c.f(E(-7 + q.px, -18 + q.py, 3), '#fff');
      if (q.lid) c.s(p`M-28,-14C-26,-44 18,-44 20,-14Z`, G.l, 6, G.b);
      if (q.hat) q.hat(c);
    });
    // wing
    c.g(p`translate(-14,-176) rotate(${-q.wing}) translate(14,176)`, () => { c.u(['M-30,-186C50,-206 118,-160 164,-106C100,-78 0,-84 -34,-128C-48,-148 -46,-176 -30,-186Z'], G.a, G.l); c.s('M66,-172Q74,-130 50,-94M102,-150Q106,-122 90,-96', G.c, 15); });
    if (q.over) q.over(c);
  });
}
const crumb = (c, x, y, s = 1) => c.u([p`M${x - 8 * s},${y}l${6 * s},${-8 * s}l${10 * s},${3 * s}l0,${9 * s}l${-12 * s},${3 * s}Z`], '#f0b661', '#7a3a10', 4);
const PIGEON = {
  yes: ['Yes', '👍 ✅ 🙂', .7, .25, (c, t) => { const k = snap(t); pigeon(c, { hy: mix(-330, -286, k), hx: mix(-74, -100, k), hr: mix(8, -12, k), sy: 1 - .02 * k }); }],
  no: ['No', '🙅 ❌ 👎', .8, .25, (c, t) => { const k = S(t, 1); c.g(p`translate(${256},0) scale(1,1) translate(-256,0)`, () => pigeon(c, { hx: -78 + 40 * clamp(2 * k, -1, 1), hr: 14 * k, px: -7 * clamp(2 * k, -1, 1), eye: '#ffb22e' })); }],
  coo: ['Cooing', '🥰 😚 💕', 1.6, .5, (c, t) => { const a = .5 - .5 * cos(TAU * t); pigeon(c, { puff: a, hy: -318 + 26 * a, lid: a > .5, y: 0, x: 20 }); heart(c, 84, 104 - 44 * a, 1.2 * a, -12); heart(c, 336, 146 - 48 * a, 1.7 * a, 12); heart(c, 424, 190 - 40 * a, a, 20); }],
  walk: ['On my way', '🚶 🏃 ⏰', .9, .1, (c, t) => { const k = snap(t), w = S(t, 1); pigeon(c, { hx: mix(-52, -118, k), hy: mix(-322, -306, k), y: -6 * abs(w), x: -12, legs: [34 * w, -34 * w] }); for (let i = 0; i < 3; i++) { const x = [476, 450, 482][i]; c.l(p`M${x},${[296, 436, 468][i]}h${-26 * clamp(abs(S(t, 1, i / 3)), .2)}`, 8, '#c9cede', '#59637c', 4); } }],
  spin: ['Spinning', '🔄 🤪 💫', 1, .06, (c, t) => { const k = cos(TAU * t); pigeon(c, { sx: (k < 0 ? -1 : 1) * Math.max(.12, abs(k)), y: -8 * abs(S(t, 2)), wing: 26, x: 10 * S(t, 1) }); c.l('M120,484Q256,504 392,484', 7, '#c9cede', '#59637c', 4); }],
  type: ['Typing', '⌨️ 💻 ✍️', .5, .3, (c, t) => { const k = snap(t); pigeon(c, { x: 50, z: .86, hx: mix(-120, -146, k), hy: mix(-250, -152, k), hr: mix(-18, -50, k), es: 1.05 }); c.g(T(116, 452, 0), () => { c.u([R(-94, 4, 212, 36, 8)], '#e8ebf5'); for (let i = 0; i < 8; i++) c.f(R(-84 + i * 25, 10, 18, 10, 2) + R(-84 + i * 25, 24, 18, 10, 2), (i == 3 || i == 4) && k > .5 ? '#ff9a2e' : '#8f98b3'); }); if (k > .5) c.g(T(96, 372, -14), () => c.l('M-50,-10l-14,-22M-14,-26l-2,-26', 7, '#ffb400', '#8a5800', 4)); }],
  bread: ['Yum', '🍞 🥖 😋', 1.6, .3, (c, t) => { const a = up(t, .06, .16) * (1 - up(t, .5, .56)), h = clamp((t - .16) / .36), ch = t > .58 ? abs(S(t, 5)) : 0; pigeon(c, { x: 50, z: .86, bk: a + .2 * ch, es: 1 + .25 * a, puff: .6 * bump(t, .72, .16), hr: 8 * a, hx: -86 }); if (t < .52 || t > .94) { const e = t > .94 ? (t - .94) / .06 : 1, x = mix(86, 196, up(h, .3, 1)), z = e * mix(1, .35, up(h, .45, 1)); c.g(T(x, mix(130, 216, h), 160 * h, z), () => { c.u(['M-46,-30C-66,-66 66,-66 46,-30V42H-46Z'], '#ffe0a3', '#7a3a10', 9); c.s('M-46,-30C-66,-66 66,-66 46,-30V42H-46Z', '#d98a3a', 9); }); } if (t > .58) for (let i = 0; i < 4; i++) { const k = fr(t * 2.5 + i / 4); crumb(c, 196 - 22 * i, 250 + 130 * k, life(k)); } }],
  stare: ['Staring', '👀 😳 🤨', 2.4, .6, (c, t) => { const a = up(t, .1, .62) * (1 - up(t, .9, .98)); c.g(p`translate(${mix(256, 262, a)},${mix(482, 660, a)}) scale(${mix(.8, 1.62, a)}) translate(-256,-482)`, () => pigeon(c, { x: 26 * a, hx: mix(-78, -30, a), hy: mix(-318, -290, a), px: 5 * a, nolegs: a > .6, es: 1 + .16 * a })); }],
  dance: ['Dancing', '🕺 💃 🎶', 1, .2, (c, t) => { const k = clamp(2 * S(t, 1), -1, 1); pigeon(c, { rot: 9 * k, hx: -78 - 34 * k, hy: -318 + 18 * abs(k), wing: 22 + 22 * S(t, 2), legs: [k > 0 ? -22 : 0, k < 0 ? 22 : 0], hr: -8 * k }); [[404, 150, 0], [452, 226, .5]].forEach(([x, y, h]) => c.g(T(x, y - 14 * S(t, 1, h), 12 * k), () => { c.l('M0,20V-34L30,-42V10', 6, '#8c63c7', INK, 4); c.u([E(-9, 22, 13, 10), E(21, 12, 13, 10)], '#8c63c7', INK, 5); })); }],
  opinion: ['My opinion', '💩 🙃 😏', 2, .75, (c, t) => {
    const h = clamp((t - .3) / .22), sp = up(t, .52, .56) * (1 - up(t, .92, 1)); pigeon(c, { y: -92 - 8 * bump(t, .3, .08), z: .86, x: -22, lid: t > .56 && t < .9, sy: 1 - .06 * bump(t, .28, .07), hr: 5 });
    c.l('M60,398H452', 10, '#b07a48', INK, 7);
    c.g(T(382, 462), () => { c.u([R(-134, -32, 252, 70, 12)], '#fff'); c.f(R(-112, -14, 86, 9, 4) + R(-112, 3, 66, 9, 4), '#aeb6cc'); c.f(R(-6, 4, 16, 18, 3) + R(18, -6, 16, 28, 3), '#4f8dff'); c.f(R(42, -18, 16, 40, 3), '#3ed6a0'); });
    if (h > 0 && h < 1) c.u([E(424, 330 + 100 * h * h, 9, 15)], '#fff', '#6b7288', 6);
    if (sp > .05) c.g(T(436, 434, 0, 1.15 * sp), () => { c.u(['M-34,0C-30,-14 30,-16 36,0C38,14 24,8 22,30C18,38 10,34 10,14C4,6 -4,12 -6,22C-12,30 -18,24 -18,12C-26,14 -36,10 -34,0Z'], '#f7f7f2', '#6b7288', 6); });
  }],
  dead: ['I am dead', '💀 😵 ⚰️', 2, .6, (c, t) => { const a = up(t, .16, .36) * (1 - up(t, .93, 1)), b = bump(t, .39, .05); c.g(p`translate(${mix(0, -124, a)},${mix(0, -142, a) - 14 * b}) rotate(${96 * a},256,440)`, () => pigeon(c, { z: .88, hx: mix(-78, -96, a), hy: mix(-318, -290, a), hr: -14 * a, legs: [mix(0, -16, a), mix(0, 16, a)], bk: .25 * a, eye: a > .7 ? '#fff' : 0, lid: a > .7 })); if (a > .9) for (let i = 0; i < 3; i++) { const x = 300 + 64 * i; c.g(T(x, 150 - 18 * S(t, 2, i / 3), 20 * S(t, 1, i / 3), .8), () => { c.u(['M0,-20L6,-6L20,-5L9,4L13,18L0,10L-13,18L-9,4L-20,-5L-6,-6Z'], '#ffd23f', '#8a5800', 5); }); } }],
  chic: ['Fancy', '😎 🥯 💅', 1.8, .3, (c, t) => { const k = S(t, 1); pigeon(c, { rot: 3 * k, hx: -78 - 8 * k, hr: 6 * k, neck: (c, at) => { const [x, y] = at(.3); c.g(T(x, y, -10), () => { c.o; c.l(E(0, 0, 74, 34), 26, '#e39a45', '#7a3a10', 7); c.s(E(0, -6, 70, 30), '#ffd08a', 7); for (let i = 0; i < 9; i++) { const g = TAU * i / 9; c.f(E(74 * cos(g), 34 * sin(g), 4, 3), '#fff4d8'); } }); }, hat: c => { c.u([R(-36, -32, 52, 34, 12), R(-44, -34, 96, 10, 4)], '#17131f', '#17131f', 3); c.s('M-24,-8l12,-16M-10,-8l9,-12', '#8d86a8', 5); } }); [[400, 120, .2], [446, 200, .6]].forEach(([x, y, h]) => { const s = bump(t, h, .3); if (s > .1) c.g(T(x, y, 0, s), () => c.u(['M0,-30Q4,-4 30,0Q4,4 0,30Q-4,4 -30,0Q-4,-4 0,-30Z'], '#ffe37a', '#8a5800', 6)); }); }]
};

// ================= 3. Dumpling: small, soft, takes everything to heart
const D = { a: '#fdeccb', b: '#f0d09a', c: '#d3a45f', l: '#5c3a1e' };
function pelmen(c, q) {
  q = Object.assign({ x: 0, y: 0, rot: 0, sx: 1, sy: 1, m: 'smile', mo: .5, lx: 0, ly: 0, eye: 'dot', brow: 0, blush: .5, arms: [[-138, -96], [138, -96]], legs: [0, 0], es: 1 }, q);
  c.g(p`translate(${256 + q.x},${478 + q.y}) rotate(${q.rot}) scale(${q.sx},${q.sy})`, () => {
    if (q.behind) q.behind(c);
    if (!q.nolegs) for (const s of [-1, 1]) c.l(p`M${s * 48},-46L${s * 50 + (s < 0 ? q.legs[0] : q.legs[1])},${-10}`, 30, D.b, D.l);
    const rim = []; for (let i = 0; i < 9; i++) { const g = PI + PI * (i + .0) / 8; rim.push(E(134 * cos(g), -150 + 122 * sin(g), 27)); }
    c.u(rim, D.b, D.l);
    c.u(['M-134,-142C-134,-296 134,-296 134,-142C134,-58 80,-28 0,-28C-80,-28 -134,-58 -134,-142Z'], D.a, D.l);
    for (let i = 1; i < 8; i++) { const g = PI + PI * i / 8; c.s(p`M${150 * cos(g)},${-150 + 138 * sin(g)}L${112 * cos(g)},${-150 + 98 * sin(g)}`, D.c, 7); }
    c.f('M-126,-104C-110,-50 -60,-32 0,-32C60,-32 118,-52 128,-120C100,-70 60,-58 0,-58C-60,-58 -104,-70 -126,-104Z', D.b);
    c.f(E(-84, -112, 21, 13) + E(84, -112, 21, 13), '#ff8a80', q.blush);
    for (const s of [-1, 1]) {
      const x = s * 48 + 5 * q.lx, y = -146 + 5 * q.ly;
      if (q.eye == 'dot') { c.f(E(x, y, 14 * q.es, 17 * q.es), INK); c.f(E(x - 4, y - 6, 5 * q.es), '#fff'); }
      if (q.eye == 'wet') { c.f(E(x, y, 23, 26), INK); c.f(E(x - 7, y - 9, 9) + E(x + 8, y + 9, 4.5), '#fff'); c.s(p`M${x - 17},${y + 21}q17,10 34,0`, '#7fd0ff', 7); }
      if (q.eye == 'wide') { c.s(E(x, y, 25 * q.es), INK, 6, '#fff'); c.f(E(x + 4 * q.lx, y + 4 * q.ly, 6), INK); }
      if (q.eye == 'happy') c.s(p`M${x - 17},${y + 7}Q${x},${y - 18} ${x + 17},${y + 7}`, INK, 9);
      if (q.eye == 'shut') c.s(p`M${x - 17},${y}Q${x},${y + 15} ${x + 17},${y}`, INK, 9);
      if (q.eye == 'tired') { c.s(E(x, y, 22), INK, 6, '#fff'); c.f(E(x, y + 7, 7), INK); c.s(p`M${x - 24},${y - 2}C${x - 20},${y - 28} ${x + 20},${y - 28} ${x + 24},${y - 2}Z`, INK, 6, D.b); c.s(p`M${x - 18},${y + 32}q18,10 36,0`, '#a77fae', 8); c.s(p`M${x - 14},${y + 10}l8,-3M${x + 15},${y + 9}l-6,-5`, '#e0432f', 3); }
      if (q.brow) c.s(p`M${x - 16},${y - 38 + s * q.brow}L${x + 16},${y - 38 - s * q.brow}`.replace(/NaN/g, 0), INK, 8);
    }
    const y = -106;
    if (q.m == 'smile') c.s(p`M-20,${y - 4}Q0,${y + 16} 20,${y - 4}`, INK, 8);
    if (q.m == 'sad') c.s(p`M-20,${y + 10}Q0,${y - 10} 20,${y + 10}`, INK, 8);
    if (q.m == 'flat') c.s(p`M-15,${y + 2}H15`, INK, 8);
    if (q.m == 'wavy') c.s(p`M-24,${y + 4}q8,-11 16,0t16,0t16,0`, INK, 7);
    if (q.m == 'open') c.s(p`M-26,${y - 8}Q0,${y - 2} 26,${y - 8}Q26,${y + 12 + 20 * q.mo} 0,${y + 12 + 20 * q.mo}Q-26,${y + 12 + 20 * q.mo} -26,${y - 8}Z`, INK, 7, '#a02c44');
    if (q.m == 'o') c.s(E(0, y + 6, 11 + 5 * q.mo, 7 + 15 * q.mo), INK, 7, '#a02c44');
    if (q.m == 'teeth') { c.s(R(-28, y - 8, 56, 24, 9), INK, 7, '#fff'); c.s(p`M-10,${y - 7}v22M10,${y - 7}v22M-27,${y + 4}h54`, INK, 4); }
    if (q.on) q.on(c);
    if (!q.noarms) q.arms.forEach((a, i) => { const s = i ? 1 : -1; c.l(p`M${s * 112},-106Q${(s * 112 + a[0]) / 2 + s * 14},${(a[1] - 106) / 2 + 12} ${a[0]},${a[1]}`, 27, D.b, D.l); });
    if (q.over) q.over(c);
  });
}
const PELMEN = {
  bath: ['Bliss', '😌 🛁 🍲', 2.4, .3, (c, t) => { steam(c, 256, 128, t); pelmen(c, { y: -62 + 6 * S(t, 1), eye: 'shut', m: 'smile', blush: .9, nolegs: 1, arms: [[-152, -84], [152, -84]] }); c.u(['M36,370H476C470,456 400,496 330,498H182C112,496 42,456 36,370Z'], '#4f8dff'); c.f('M44,378H468L464,404H48Z', '#f6c75a'); c.s(p`M60,392q24,${8 * S(t, 1)} 48,0t48,0t48,0t48,0t48,0t48,0t48,0t48,0`, '#fff1b8', 6); c.f('M56,420C76,466 130,484 182,488H330C240,478 120,470 56,420Z', '#79a9ff'); c.s('M36,370H476', INK, 10); for (const [x, y, h] of [[118, 384, 0], [402, 386, .4], [330, 392, .7]]) c.g(T(x, y + 4 * S(t, 1, h), 20), () => c.s('M-10,0q10,-10 20,0q-10,10 -20,0', '#2f7d32', 4, '#6cc04a')); }],
  fork: ['Panic', '😱 🍴 🆘', 1, .5, (c, t) => { const a = .5 - .5 * cos(TAU * t); pelmen(c, { x: 5 * S(t, 9), sy: 1 - .09 * a, sx: 1 + .05 * a, eye: 'wide', es: 1 + .12 * a, ly: -1, m: 'teeth', brow: -9, blush: 0, arms: [[-150, -196 - 8 * a], [150, -196 - 8 * a]] }); c.g(T(256, 16 + 62 * a), () => { for (const x of [-45, -15, 15, 45]) c.l(p`M${x},20V98`, 13, '#d5dbe8', '#454c63', 7); c.u(['M-17,-140V-46Q-54,-36 -54,0V34Q-54,46 -42,46H42Q54,46 54,34V0Q54,-36 17,-46V-140Z'], '#d5dbe8', '#454c63', 7); for (const x of [-45, -15, 15, 45]) c.f(R(x - 6.5, 28, 13, 40, 6), '#d5dbe8'); c.s('M-38,4Q-36,-20 -14,-28', '#fff', 7); }); drop(c, 92, 262 + 30 * a, 1.1, 24); drop(c, 424, 256 + 30 * a, 1.1, -24); }],
  blanket: ['Cozy', '🥺 🛌 🙈', 2.4, .3, null], // drawn below
  rain: ['Bad day', '😢 🌧️ 😔', 1.6, .3, (c, t) => { pelmen(c, { sy: .95 + .012 * S(t, 2), eye: 'wet', m: 'sad', brow: -9, arms: [[-122, -56], [122, -56]] }); for (let i = 0; i < 9; i++) { const h = fr(t * 2 + i * .37), x = 96 + 40 * i; c.l(p`M${x},${130 + 150 * h + (i % 2) * 20}v${20 * life(h)}`, 6, '#7fd0ff', '#1f6fae', 4); } c.g(T(256 + 6 * S(t, 1), 96), () => { c.u([E(-86, 14, 52, 44), E(-24, -20, 62, 54), E(52, -8, 58, 50), E(104, 20, 44, 36), R(-120, 10, 250, 46, 22)], '#aeb6cc', '#454c63'); c.f(R(-120, 32, 250, 22, 11), '#8c95ae'); }); }],
  tea: ['Sipping tea', '🍵 👀 😌', 2.2, .5, (c, t) => { const a = up(t, .18, .36) * (1 - up(t, .66, .84)); pelmen(c, { eye: 'dot', lx: 2.2 * snap(t, 1) - 1.1, m: 'flat',  arms: [[-36, -58 - 34 * a], [36, -58 - 34 * a]], on: c => c.g(T(0, -62 - 38 * a), () => { c.l('M44,-6q34,2 30,24q-4,18 -36,14', 10, '#ff6f61', D.l, 6); c.u(['M-52,-24H52V22Q50,48 24,48H-24Q-50,48 -52,22Z'], '#ff6f61', D.l); c.f(E(-18, 10, 10) + E(18, 10, 10) + E(0, 30, 10), '#fff'); }) }); steam(c, 256, 176, t); }],
  clap: ['Bravo', '👏 🎉 🙌', .7, .1, (c, t) => { const k = snap(t); pelmen(c, { y: -6 * k, eye: 'happy', m: 'open', mo: .7, blush: .9, arms: [[mix(-14, -84, k), -48], [mix(14, 84, k), -48]] }); if (k < .5) for (const s of [-1, 1]) c.l(p`M${256 + s * 46},396l${s * 20},-18M${256 + s * 54},424l${s * 26},-2`, 7, '#ffb400', '#8a5800', 4); }],
  love: ['For you', '❤️ 🌷 🥰', 1.6, .4, (c, t) => { const a = .5 - .5 * cos(TAU * t); pelmen(c, { rot: 3 * S(t, 1), eye: 'wet', m: 'smile', blush: 1, arms: [[-54, -58], [54, -58]], over: c => heart(c, 0, -66, 1.6 + .2 * a) }); [[84, 0], [430, .5]].forEach(([x, h]) => { const k = fr(t + h); heart(c, x + 10 * S(k, 1), 220 - 120 * k, .85 * life(k), 12 * S(k, 1)); }); }],
  run: ['Running', '🏃 💨 ⏰', .5, .1, (c, t) => { const w = S(t, 1); pelmen(c, { x: -16, y: -20 - 14 * abs(w), rot: 9, eye: 'dot', es: 1.1, lx: 2, m: 'open', mo: .9, brow: -5, legs: [64 * w, -64 * w], arms: [[-158, -110 + 42 * w], [158, -110 - 42 * w]] }); for (let i = 0; i < 3; i++) { const k = fr(t + i / 3); if (life(k) > .2) c.u([E(76 - 46 * k, 476 - 26 * k, 24 * life(k), 20 * life(k)), E(98 - 46 * k, 466 - 26 * k, 18 * life(k))], '#fff', '#8087a8', 5); } drop(c, 90 + 8 * w, 186, .9, 60); }],
  work: ['Working', '💻 😤 📈', .6, .2, (c, t) => { const k = S(t, 1); pelmen(c, { y: -18, eye: 'dot', ly: 1.6, lx: .8 * S(t, 1), m: 'flat', brow: 6, nolegs: 1, arms: [[-70, -34 - 9 * k], [70, -34 + 9 * k]], over: c => { c.u([R(-104, -76, 208, 96, 12)], '#ccd2e2', '#454c63'); c.u([R(-134, 14, 268, 16, 8)], '#aeb6cc', '#454c63'); heart(c, 0, -28, .55); } }); }],
  zombie: ['No sleep', '😵 ☕ 🥱', 2, .3, (c, t) => { pelmen(c, { rot: 3 * S(t, 1), x: 2 * S(t, 8), eye: 'tired', m: 'wavy', blush: 0, arms: [[-124, -60], [116, -168]], over: c => c.g(T(134, -188, 5 * S(t, 4)), () => { c.u(['M-34,-46H34L26,48H-26Z'], '#fff', D.l); c.f('M-31,-14H31L28,24H-28Z', '#a5673f'); c.u([R(-40, -62, 80, 20, 7)], '#6b4a33', D.l); }) }); steam(c, 392, 206, t); }],
  cold: ['Freezing', '🥶 ❄️ 🧊', .8, .3, (c, t) => { pelmen(c, { x: 5 * S(t, 6), eye: 'dot', es: .9, m: 'teeth', brow: -7, blush: 0, arms: [[-30, -56], [30, -72]], on: c => { c.f('M-134,-142C-134,-296 134,-296 134,-142C134,-58 80,-28 0,-28C-80,-28 -134,-58 -134,-142Z', '#6cc7ff', .34); c.u(['M-98,-236C-60,-286 60,-286 98,-236L90,-196L74,-226L56,-184L36,-226L10,-190L-12,-228L-40,-180L-58,-224L-80,-194Z'], '#e6f7ff', '#3c86bd', 6); } }); [[64, 150, 0], [444, 130, .4], [452, 330, .7], [48, 330, .2]].forEach(([x, y, h]) => c.g(T(x, y + 14 * S(t, 1, h), 60 * t), () => c.l('M0,-24V24M-21,-12L21,12M-21,12L21,-12', 6, '#bfe9ff', '#3c86bd', 4))); }],
  cream: ['Splat', '🤦 💦 🙃', 2, .6, (c, t) => {
    const h = up(t, .08, .24), a = pop(t, .24, .32, .93, 1), sq = bump(t, .27, .06);
    pelmen(c, { sy: 1 - .16 * sq, sx: 1 + .1 * sq, eye: t > .24 && t < .95 ? 'dot' : 'happy', es: .95, lx: 0, m: t > .24 && t < .95 ? 'flat' : 'smile', on: c => { if (a > .05) c.g(p`translate(0,-262) scale(${a}) translate(0,262)`, () => { const d = 26 * up(t, .3, .8); c.u([p`M-104,-236C-90,-300 -40,-304 -20,-330C0,-352 30,-346 34,-318C70,-304 100,-284 106,-234C104,${-208 + d} 78,${-206 + d} 74,-228C64,-214 44,-218 34,-230C28,${-190 + d} -2,${-190 + d} -8,-228C-20,-212 -40,-214 -48,-232C-54,${-196 + d * .6} -98,${-200 + d * .6} -104,-236Z`], '#fff', '#7e8399', 7); }); } });
    if (h < 1 && t > .04) c.g(T(256, mix(20, 170, h * h), 0, 1, 1.15), () => c.u(['M0,-50C26,-20 46,-4 46,22C46,60 -46,60 -46,22C-46,-4 -26,-20 0,-50Z'], '#fff', '#7e8399', 7));
  }]
};
// the blanket needs a hole for the face, so it is drawn as one ring over the dumpling
const ring = 'M-164,2C-192,-130 -172,-330 0,-336C172,-330 192,-130 164,2C120,16 -120,16 -164,2ZM0,-222C-78,-222 -110,-184 -110,-136C-110,-92 -64,-74 0,-74C64,-74 110,-92 110,-136C110,-184 78,-222 0,-222Z';
PELMEN.blanket[4] = (c, t) => {
  const bl = bump(t, .72, .04);
  pelmen(c, { rot: 2.5 * S(t, 1), eye: bl > .3 ? 'shut' : 'wet', m: 'wavy', lx: 1.2 * S(t, 1), noarms: 1, nolegs: 1, blush: .8, behind: c => c.u([ring.split('Z')[0] + 'Z'], '#6f5bd0'), over: c => {
    c.s(ring, INK, 15, INK, 'fill-rule="evenodd"'); c.s(ring, 'none', 0, '#7d69e0', 'fill-rule="evenodd"');
    c.f('M-164,2C-172,-40 -174,-80 -168,-120C-150,-60 -60,-46 0,-46C60,-46 150,-60 168,-120C174,-80 172,-40 164,2C120,16 -120,16 -164,2Z', '#6450c4');
    for (const [x, y] of [[-138, -150], [-112, -244], [-34, -286], [60, -280], [124, -226], [140, -130], [-90, -30], [0, -18], [92, -32]]) c.f(E(x, y, 9), '#ffd23f');
    c.s('M-20,-48C-10,-30 -14,-12 -24,4M22,-48C10,-30 16,-10 26,4', INK, 6);
  } });
};

// ================= 4. Cat: a black blob with one crooked tooth and one silly habit per sticker
const K = { a: '#413a5a', b: '#2f2944', c: '#5b5278', l: '#15111f', y: '#ffe04f' };
const PEAR = 'M-106,-18C-134,-150 -84,-214 0,-214C84,-214 134,-150 106,-18C60,0 -60,0 -106,-18Z';
const spark4 = (c, x, y, s, col = '#ffe37a') => { if (s > .08) c.g(T(x, y, 0, s), () => c.u(['M0,-30Q4,-4 30,0Q4,4 0,30Q-4,4 -30,0Q-4,-4 0,-30Z'], col, '#8a5800', 6)); };
const smoke = (c, x, y, s) => { if (s > .12) c.u([E(x - 14 * s, y + 4 * s, 16 * s, 13 * s), E(x + 14 * s, y + 5 * s, 16 * s, 13 * s), E(x, y - 6 * s, 19 * s, 16 * s)], '#fff', '#8087a8', 5); };
function catHead(c, q) {
  q = Object.assign({ x: 0, y: -246, r: 0, s: 1, sy: 1, eye: 'open', pr: 12, lx: 0, ly: 0, lid: 0, m: 'w', mo: .5, ear: 0, es: 1 }, q);
  c.g(T(q.x, q.y, q.r, q.s, q.s * q.sy), () => {
    const ear = s => { const k = 26 * q.ear; return p`M${s * 34},-70L${s * (92 + k)},${-138 + 2.4 * k}L${s * 114},-30Z`; };
    c.u([ear(-1), ear(1), E(0, 0, 120, 92)], K.a, K.l);
    for (const s of [-1, 1]) c.f(p`M${s * 58},-76L${s * (87 + 24 * q.ear)},${-114 + 60 * q.ear}L${s * 98},-54Z`, '#f08aa0');
    c.f('M-116,14C-100,70 -50,92 0,92C50,92 100,70 116,14C90,56 50,70 0,70C-50,70 -90,56 -116,14Z', K.b);
    c.f(E(0, 40, 44, 28), K.c);
    for (const s of [-1, 1]) {
      const x = s * 50, y = -8;
      if (q.eye == 'open') {
        c.s(E(x, y, 34 * q.es), K.l, 6, K.y); c.f(E(x + 14 * q.lx, y + 14 * q.ly, q.pr * (q.slit || 1), q.pr), '#15111f');
        if (q.pr > 8) c.f(E(x + 14 * q.lx - q.pr * .35, y + 14 * q.ly - q.pr * .4, q.pr * .3), '#fff');
        if (q.lid > .03) { const h = mix(-52, 36, q.lid); c.s(p`M${x - 36},${y}C${x - 34},${y - 48} ${x + 34},${y - 48} ${x + 36},${y}Q${x},${y + h * .9} ${x - 36},${y}Z`, K.l, 6, K.a); }
      }
      if (q.eye == 'happy') c.s(p`M${x - 24},${y + 10}Q${x},${y - 24} ${x + 24},${y + 10}`, K.y, 10);
      if (q.eye == 'shut') c.s(p`M${x - 24},${y - 4}Q${x},${y + 20} ${x + 24},${y - 4}`, K.y, 10);
      c.s(p`M${s * 92},34L${s * 146},24M${s * 90},48L${s * 142},58`, K.l, 4);
    }
    const line = '#15111f';
    if (q.m == 'open') { c.s(p`M-26,38Q0,32 26,38Q26,${52 + 26 * q.mo} 0,${54 + 26 * q.mo}Q-26,${52 + 26 * q.mo} -26,38Z`, line, 6, '#b8324f'); }
    else if (q.m == 'flat') c.s('M-18,46H18', line, 7);
    else if (q.m == 'sad') c.s('M-22,54Q0,34 22,54', line, 7);
    else c.s('M-24,40Q-12,56 0,40Q12,56 24,40', line, 7);
    c.s(q.m == 'sad' ? 'M6,45l6,14l7,-10Z' : 'M8,45l6,15l8,-13Z', line, 4, '#fff');
    c.s('M-10,20H10L0,31Z', line, 4, '#f08aa0');
    if (q.on) q.on(c);
  });
}
const tail = (c, w = 0) => c.l(p`M84,-34C${170},-10 ${176 + 20 * w},-80 ${150 + 40 * w},-128`, 26, K.a, K.l);
const paw = (c, x, y, x0, y0) => c.l(p`M${x0},${y0}Q${(x0 + x) / 2},${(y0 + y) / 2 + 14} ${x},${y}`, 32, K.a, K.l);
function cat(c, q) {
  q = Object.assign({ x: 0, y: 0, rot: 0, sx: 1, sy: 1, z: 1, tail: 0, head: {}, paws: 1 }, q);
  c.g(p`translate(${256 + q.x},${484 + q.y}) rotate(${q.rot}) scale(${q.sx * q.z},${q.sy * q.z})`, () => {
    tail(c, q.tail); c.u([PEAR], K.a, K.l);
    c.f('M-104,-60C-90,-24 -40,-14 0,-14C40,-14 90,-24 104,-60C108,-40 106,-26 104,-20C60,-2 -60,-2 -104,-20C-106,-26 -108,-40 -104,-60Z', K.b);
    if (q.body) q.body(c);
    if (q.paws) for (const s of [-1, 1]) { c.u([E(s * 42, -14, 32, 18)], K.a, K.l); c.s(p`M${s * 42 - 9},-8v-9M${s * 42 + 9},-8v-9`, K.l, 4); }
    catHead(c, q.head); if (q.over) q.over(c);
  });
}
const wetEye = c => { for (const s of [-1, 1]) c.f(E(s * 50 + 10, 8, 7), '#fff'); };
const CAT = {
  cup: ['Oops', '😼 ☕ 😈', 2.4, .5, (c, t) => {
    const a = up(t, .1, .5) * (1 - up(t, .82, .95)), f = clamp((t - .5) / .2), back = t > .9 ? (t - .9) / .1 : 1;
    cat(c, { x: -70, y: -92, z: .84, tail: S(t, 2), head: { lx: .1, pr: 13, lid: .42 }, paws: 0 });
    c.u([R(18, 392, 360, 28, 8)], '#c98d55'); c.u([R(60, 418, 26, 88, 4), R(306, 418, 26, 88, 4)], '#a86f3d');
    const x = t > .9 ? 312 : 312 + 74 * up(t, .1, .5) + 34 * f, y = t > .9 ? 352 : 352 + 150 * f * f;
    if (f < 1 || t > .9) c.g(T(x, y, 100 * f * (t < .9), t > .9 ? back : 1), () => { c.l('M22,-10q26,0 24,18q-2,16 -24,14', 8, '#ff6f61', INK, 5); c.u(['M-26,-34H26V20Q26,32 14,32H-14Q-26,32 -26,20Z'], '#ff6f61'); });
    paw(c, 262 + 74 * a, 356, 226, 330); if (t > .7 && t < .86) for (let i = 0; i < 4; i++) c.l(p`M${400 + 14 * i},${488}l${(i - 1.5) * 12},${-22 - 60 * (t - .7)}`, 7, '#ff6f61', INK, 4);
  }],
  toast: ['Good morning', '☀️ 🍞 🥱', 1.8, .4, (c, t) => {
    const a = pop(t, .16, .3, .84, .97);
    c.clip(0, 0, 512, 360, () => c.g(p`translate(0,${250 - 240 * a})`, () => cat(c, { z: .82, y: -78, paws: 0, head: { pr: 6 + 10 * a, es: 1 + .12 * a, ear: .3 * (1 - a) } })));
    const j = 5 * bump(t, .18, .05);
    c.g(p`translate(0,${j})`, () => { c.l(p`M430,${378 + 44 * (1 - a)}h26`, 16, '#ff6f61'); c.u(['M78,492V364Q78,322 122,322H390Q434,322 434,364V492Z'], '#b9d6e8'); c.f('M88,470V410Q160,440 424,430V484H88Z', '#94b6cc'); c.s('M116,348H396', INK, 16); c.f(E(256, 420, 28), '#fff'); c.s('M256,420l12,-14', INK, 6); c.s('M104,378v44', '#fff', 8); });
  }],
  jar: ['Liquid', '🫙 🫠 😌', 2.4, .5, (c, t) => {
    const w = S(t, 1), v = S(t, 2);
    c.u(['M110,196C76,226 74,270 74,300V440Q74,496 130,496H382Q438,496 438,440V300C438,270 436,226 402,196Z'], '#dff3ff', '#3d6d8c');
    c.f(p`M84,${300 + 8 * v}Q170,${276 - 10 * v} 256,${294}T428,${300 - 8 * v}V440Q428,486 382,486H130Q84,486 84,440Z`, K.a); c.f('M84,430V440Q84,486 130,486H382Q428,486 428,440V430Q400,462 256,462Q112,462 84,430Z', K.b);
    c.u([R(98, 164, 316, 36, 14)], '#bfe4f7', '#3d6d8c');
    c.g(p`translate(${256 + 10 * w},484) scale(1.12,${1 + .03 * v})`, () => { catHead(c, { y: -248 + 5 * v, r: 5 * w, eye: 'open', lid: .45, pr: 11, m: 'w' }); });
    for (const s of [-1, 1]) { const x = 256 + s * 62, y = 424 + 4 * v; c.s(E(x, y, 36, 33), K.l, 6, K.c); c.f(E(x, y + 9, 15, 11) + E(x - 18, y - 6, 6, 7) + E(x, y - 14, 6, 7) + E(x + 18, y - 6, 6, 7), '#f6a5b5'); } c.s('M112,292V420', '#fff', 12); c.s('M136,300V340', '#fff', 8);
  }],
  hunt: ['Get ready', '😼 🎯 👀', 1.6, .4, (c, t) => {
    const a = up(t, .06, .2) * (1 - up(t, .9, 1)), w = S(t, 8) * a;
    c.g('translate(256,484)', () => { c.l(p`M96,-120C150,-150 ${176 + 24 * w},-190 ${150 + 40 * w},-250`, 26, K.a, K.l); c.u([p`M-60,-10C-60,-60 ${20 + 12 * w},-196 ${84 + 14 * w},-190C${160 + 14 * w},-184 164,-60 150,-10Z`], K.a, K.l); c.u([E(-96, -14, 40, 18), E(6, -14, 40, 18), E(120, -14, 40, 18)], K.a, K.l); });
    c.g('translate(196,484)', () => catHead(c, { y: -106 + 6 * a, pr: mix(9, 28, a), ear: .25 * a, m: 'w', lx: -.1 }));
  }],
  laser: ['Hypnotized', '🔴 👀 😵‍💫', 1.6, .1, (c, t) => { const x = cos(TAU * t), y = sin(TAU * t); cat(c, { z: .92, x: 0, tail: x, head: { lx: 1.1 * x, ly: .9 * y, pr: 16, r: 9 * x, x: 12 * x, y: -246 + 8 * y } }); const X = 256 + 210 * x, Y = 250 + 176 * y; c.u([E(X, Y, 14)], '#ff2d4a', '#8c1030', 5); c.f(E(X - 3, Y - 4, 5), '#ffb3bf'); }],
  long: ['Stretching', '🥱 📏 😳', 2, .5, (c, t) => { const a = pop(t, .14, .4, .74, .9), h = 170 * a; c.g(p`translate(256,488) scale(.76)`, () => { tail(c, S(t, 1)); c.u([p`M-106,-18C-124,-110 -92,-150 -84,${-200 - h}H84C92,-150 124,-110 106,-18C60,0 -60,0 -106,-18Z`], K.a, K.l); for (let i = 0; i < 4; i++) if (h > 40) c.s(p`M-26,${-150 - h * i / 4}Q0,${-140 - h * i / 4} 26,${-150 - h * i / 4}`, K.c, 7); for (const s of [-1, 1]) c.u([E(s * 42, -14, 32, 18)], K.a, K.l); catHead(c, { y: -246 - 1.12 * h, pr: 11 + 6 * a, m: a > .5 ? 'flat' : 'w', es: 1 + .1 * a }); }); }],
  box: ['If I fits', '📦 😺 🙈', 2, .5, (c, t) => { const a = pop(t, .12, .3, .8, .94); c.clip(0, 0, 512, 350, () => c.g(p`translate(256,${mix(500, 284, a)})`, () => catHead(c, { y: 0, pr: 17, lx: .8 * (snap(t, 2) * 2 - 1) * a, m: 'w' }))); c.u(['M66,336L24,296L96,280L118,336Z', 'M446,336L488,296L416,280L394,336Z'], '#dda766'); c.u([R(66, 334, 380, 160, 6)], '#c98d55'); c.f('M74,440H438V486H74Z', '#b27a45'); c.f(R(226, 334, 60, 56, 0), '#eacb8f'); if (a > .6) for (const s of [-1, 1]) c.u([E(256 + s * 110, 336, 28, 20)], K.a, K.l); }],
  peek: ['Peekaboo', '👀 🫣 👋', 2.2, .45, (c, t) => { const a = up(t, .1, .42) * (1 - up(t, .72, .8)); c.g(p`translate(${640 - 236 * a},300) rotate(${-22 * a})`, () => { catHead(c, { y: 0, s: 1.35, pr: 12 + 6 * a, lx: -.9, m: 'w' }); }); if (a > .5) c.u([E(478, 436, 46, 28)], K.a, K.l); }],
  slap: ['Slap', '👋 😾 💥', .5, .3, (c, t) => { const k = snap(t); cat(c, { x: 56, z: .94, tail: S(t, 1), head: { lid: .3, pr: 8, ear: .7, m: 'flat', x: -8 }, over: c => paw(c, mix(-140, -196, k), mix(-236, -122, k), -70, -120) }); if (k > .6) for (const [x, y, r] of [[52, 330, -50], [34, 384, -90], [60, 434, -130]]) c.g(T(x, y, r), () => c.l('M0,0V-24', 9, '#ffb400', '#8a5800', 4)); }],
  suspicious: ['Suspicious', '🤨 😒 🧐', 2.6, .6, (c, t) => { const a = up(t, .1, .5) * (1 - up(t, .88, .96)); cat(c, { sx: 1 + .02 * S(t, 2), tail: S(t, 2), head: { lid: .62 * a, pr: 13 - 5 * a, slit: 1 - .45 * a, m: 'flat', s: 1 + .16 * a, y: -246 + 10 * a, lx: -.7 * up(t, .54, .58) + 1.4 * up(t, .7, .74) - .7 * up(t, .86, .9) } }); }],
  fish: ['Snack', '🐟 😋 🍽️', 1.8, .3, (c, t) => { const h = up(t, .2, .52), b = t > .52, y = b ? 226 - 90 * up(t, .56, .72) + 30 * up(t, .9, 1) : 70 + 150 * h; cat(c, { z: .9, head: { m: 'open', mo: b && t > .72 ? .3 + .3 * abs(S(t, 6)) : 1, ly: -.5, pr: 17, eye: t > .74 ? 'happy' : 'open' } }); const z = t < .06 ? t / .06 : t > .9 ? 1 - (t - .9) / .1 : 1; if (z > .1) c.g(T(256, y + 40, 0, z), () => { if (!b) { c.u(['M0,60C-44,30 -40,-20 0,-50C40,-20 44,30 0,60Z', 'M0,-40L-32,-78H32Z'], '#58b7e8', '#17496a'); c.f(E(12, 32, 6), '#17131f'); c.s('M-22,12q22,14 44,0M-20,-8q20,12 40,0', '#17496a', 5); } else { c.l('M0,34V-54M-26,-24H26M-22,-2H22M-32,-66L0,-50L32,-66', 9, '#fff', '#6b7288', 5); c.u([E(0, 44, 20, 18)], '#fff', '#6b7288', 5); c.f(E(6, 42, 5), '#6b7288'); } }); }],
  hungry: ['Feed me', '🥺 🍽️ 😿', 1.4, .2, (c, t) => { const k = snap(t, 2); cat(c, { y: -46, z: .88, tail: .4 * S(t, 1), paws: 0, head: { pr: 28, es: 1.05, ly: .1, m: 'sad', ear: .8, r: 4 * S(t, 1), on: wetEye } }); c.g(T(256, 446, 3 * S(t, 2)), () => { c.u(['M-104,-24H104L84,42H-84Z'], '#ff6f61'); c.f('M-92,16H92L84,38H-84Z', '#d94f48'); c.s('M-92,-24H92', '#7a2030', 12); c.f(p`M-16,2a12,12 0 0,1 0,16l-16,-8ZM-18,10h30`, '#fff'); c.s('M-26,10q18,-16 40,0q-22,16 -40,0l-14,-10v20Z', '#fff', 4, '#fff'); }); paw(c, 344, mix(382, 420, k), 322, 350); if (k > .7) c.g(T(424, 384, 40), () => c.l('M0,0v-20M22,10v-20', 7, '#ffb400', '#8a5800', 4)); }],
  zoom: ['Zoomies', '💨 🏃 🤪', .8, .4, (c, t) => { const x = mix(-330, 330, t); for (let i = 0; i < 4; i++) c.l(p`M${x + 60 - 60 * i % 100},${230 + 66 * i}h${-90 - 20 * (i % 2)}`, 8, '#c9cede', '#59637c', 4); c.g(p`translate(${256 + x},${470 - 26 * abs(S(t, 2))}) rotate(${6 * S(t, 2)}) scale(.94)`, () => { const w = S(t, 4); c.l('M-120,-130C-170,-150 -190,-170 -214,-160', 24, K.a, K.l); for (const [a, b] of [[-90, 1], [-50, -1], [50, 1], [90, -1]]) c.l(p`M${a},-70L${a + 46 * w * b},-10`, 28, K.a, K.l); c.u([E(-14, -112, 126, 66)], K.a, K.l); catHead(c, { x: 86, y: -168, s: .84, pr: 26, ear: .6, m: 'open', mo: .8, r: -4 }); }); }],
  melt: ['Sleepy', '😴 💤 🫠', 2.4, .5, (c, t) => { const b = .5 + .5 * S(t, 1); c.g('translate(256,486)', () => { c.l(p`M150,-26C214,-20 220,-70 196,${-90 - 10 * b}`, 24, K.a, K.l); c.u([p`M-206,-14C-214,-70 -120,${-96 - 20 * b} 0,${-104 - 20 * b}C120,${-96 - 20 * b} 214,-70 206,-14C140,0 -140,0 -206,-14Z`], K.a, K.l); catHead(c, { x: -50, y: -96 - 6 * b, r: -7, sy: .8, eye: 'shut', ear: .35, m: 'w', on: c => { c.s(E(26 + 16 * b, 24, 8 + 20 * b), '#2f83c6', 5, '#c9ecff'); c.f(E(20 + 10 * b, 24 - 8 * b, 5 * b + 1), '#fff'); } }); }); for (let i = 0; i < 3; i++) { const h = fr(t + i / 3), z = (.5 + .8 * h) * clamp(5 * h) * (1 - up(h, .8, 1)); if (z > .1) c.g(T(330 + 90 * h, 300 - 200 * h, -8, z), () => c.l('M-18,-20H18L-18,20H18', 9, '#c3ccff', '#3a3f9e', 5)); } }],
  huh: ['Huh', '❓ 🤔 🙃', 2, .5, (c, t) => { const a = pop(t, .14, .34, .82, .96); cat(c, { tail: .5 * S(t, 1), head: { r: 172 * a, pr: 12 + 6 * a, y: -246 - 6 * a } }); if (a > .7) for (const s of [-1, 1]) c.g(T(256 + s * 178, 130, s * 30, .9), () => c.l('M0,0v-30M0,18v1', 11, '#ffd23f', '#8a5800', 5)); }],
  hiss: ['Do not touch', '😾 😡 ⚡', 1, .3, (c, t) => { const a = .5 + .5 * S(t, 1), x = 4 * S(t, 9); c.g(p`translate(${256 + x},488) scale(${.9 + .03 * a})`, () => { let d = ''; const n = 22; for (let i = 0; i <= n; i++) { const g = PI * .92 + PI * 1.16 * i / n, R1 = i % 2 ? 1.22 + .05 * a : 1; d += p`${i ? 'L' : 'M'}${150 * R1 * cos(g)},${-116 + 150 * R1 * sin(g)}`; } c.l('M120,-60C190,-60 200,-160 176,-250', 54, K.a, K.l); c.u([d + 'L110,-14H-110Z'], K.a, K.l); for (const s of [-1, 1]) c.u([E(s * 60, -14, 36, 18)], K.a, K.l); catHead(c, { y: -176, pr: 9, slit: .5, ear: 1, m: 'open', mo: .9, es: 1.06, on: c => { c.s('M-88,-52L-26,-28M88,-52L26,-28', K.l, 13); c.f('M-20,40l5,14l7,-13ZM20,40l-5,14l-7,-13Z', '#fff'); } }); }); }],
  vibe: ['Vibing', '🎧 🎶 😌', .9, .25, (c, t) => { const k = S(t, 1); cat(c, { rot: 3 * k, tail: k, z: .96, head: { x: 12 * k, y: -246 + 14 * abs(k), r: 11 * k, eye: 'shut', on: c => { c.l('M-112,-20C-120,-130 120,-130 112,-20', 12, '#ff4d73', K.l, 6); c.u([R(-138, -34, 36, 66, 14), R(102, -34, 36, 66, 14)], '#ff4d73', K.l); } } }); [[60, 170, 0], [446, 150, .5]].forEach(([x, y, h]) => c.g(T(x, y - 16 * S(t, 1, h), 12 * k), () => { c.l('M0,20V-34L30,-42V10', 6, '#8c63c7', INK, 4); c.u([E(-9, 22, 13, 10), E(21, 12, 13, 10)], '#8c63c7', INK, 5); })); }],
  cry: ['Tragedy', '😿 😭 💔', 1.2, .3, (c, t) => { const k = S(t, 1); c.u([E(256, 484, 214 + 8 * k, 20)], '#7fd0ff', '#1f6fae', 6); cat(c, { y: -8, sy: 1 + .02 * k, z: .95, head: { pr: 27, ear: .9, m: 'sad', y: -246 + 4 * k, on: c => { wetEye(c); for (const s of [-1, 1]) c.s(p`M${s * 58},28Q${s * (74 + 4 * k)},60 ${s * 72},150`, '#7fd0ff', 20); } } }); for (const s of [-1, 1]) for (let i = 0; i < 2; i++) { const h = fr(t + i / 2); drop(c, 256 + s * (90 + 60 * h), 360 + 110 * h * h - 40 * h, .8 * life(h)); } }],
  knead: ['Love', '❤️ 🥰 🐾', 1.2, .25, (c, t) => { const k = S(t, 1); cat(c, { y: -72, z: .84, tail: k, paws: 0, head: { eye: 'happy', r: 3 * k } }); c.g(T(256, 432, 0, 1), () => { c.u([p`M0,62C-150,10 -128,-72 -58,${-58 + 6 * k}C-24,-52 -8,-34 0,-24C8,-34 24,-52 58,${-58 - 6 * k}C128,-72 150,10 0,62Z`], '#ff4d73', '#8c1238'); c.s('M-90,-14q4,-24 26,-26', '#fff', 8); }); paw(c, 206, 376 - 18 * k, 212, 320); paw(c, 306, 376 + 18 * k, 300, 320); [[72, 0], [440, .5]].forEach(([x, h]) => { const e = fr(t + h); heart(c, x, 250 - 130 * e, .8 * life(e), 10 * S(e, 1)); }); }],
  bye: ['Bye', '👋 🕳️ 🫡', 2.2, .4, (c, t) => { const a = up(t, .2, .66), z = t > .88 ? 1 - up(t, .88, 1) : a, w = S(t, 5); c.u([E(256, 452, 190, 40)], '#17131f', '#17131f', 4); c.clip(0, 0, 512, 472, () => c.g(p`translate(0,${330 * z}) translate(256,452) scale(.88) translate(-256,-484)`, () => { if (z < .97) cat(c, { paws: 0, tail: 0, head: { lid: .3, pr: 12, m: 'flat' }, over: c => paw(c, 158 + 16 * w, -240, 92, -130) }); })); }]
};

// ================= 5. Hamster: cheeks, tiny paws, permanent alarm
const Q = { a: '#f4a957', b: '#dc8638', w: '#fff6e6', l: '#5a2d12', p: '#ff9fa6' };
const EGG = 'M0,-306C88,-306 112,-236 122,-172C142,-58 98,-14 0,-14C-98,-14 -142,-58 -122,-172C-112,-236 -88,-306 0,-306Z';
const hand = (c, x, y, s) => { c.l(p`M${s * 92},-128Q${(s * 92 + x) / 2 + s * 10},${(y - 128) / 2 + 14} ${x},${y}`, 24, Q.a, Q.l); c.u([E(x, y, 16, 15)], Q.p, Q.l, 6); };
const seed = (c, x, y, s = 1, r0 = 0) => { if (s > .05) c.g(T(x, y, r0, s), () => { c.u(['M0,-26C20,-6 18,22 0,24C-18,22 -20,-6 0,-26Z'], '#4a4152', '#1d1824', 5); c.s('M-6,-6V14M6,-6V14', '#f3ecdf', 4); }); };
function ham(c, q) {
  q = Object.assign({ x: 0, y: 0, rot: 0, sx: 1, sy: 1, z: 1, ck: 0, eye: 'dot', es: 1, lx: 0, ly: 0, m: 'w', mo: .5, hands: [[-40, -112], [40, -112]], feet: [0, 0], brow: 0, blush: .5 }, q);
  c.g(p`translate(${256 + q.x},${486 + q.y}) rotate(${q.rot}) scale(${q.sx * q.z},${q.sy * q.z})`, () => {
    if (!q.nofeet) c.u([E(-48 + q.feet[0], -12, 34, 15), E(48 + q.feet[1], -12, 34, 15)], Q.p, Q.l, 7);
    c.u([E(-76, -284, 32), E(76, -284, 32)], Q.b, Q.l); c.f(E(-76, -284, 18) + E(76, -284, 18), Q.p);
    const k = q.ck, cheeks = [E(-78 - 26 * k, -176 + 8 * k, 48 + 38 * k, 40 + 34 * k), E(78 + 26 * k, -176 + 8 * k, 48 + 38 * k, 40 + 34 * k)];
    c.u([EGG, ...cheeks], Q.a, Q.l);
    c.f('M0,-150C70,-150 88,-110 86,-74C84,-36 48,-22 0,-22C-48,-22 -84,-36 -86,-74C-88,-110 -70,-150 0,-150Z', Q.w);
    c.f(cheeks.join('') + E(0, -176, 48, 34), Q.w); c.f('M0,-300C20,-270 18,-236 0,-206C-18,-236 -20,-270 0,-300Z', Q.w);
    c.f(E(-86 - 26 * k, -164, 17, 11) + E(86 + 26 * k, -164, 17, 11), '#ff8a80', q.blush);
    for (const s of [-1, 1]) {
      const x = s * 50 + 4 * q.lx, y = -222 + 4 * q.ly;
      if (q.eye == 'dot') { c.f(E(x, y, 15 * q.es, 17 * q.es), '#1d1218'); c.f(E(x - 5, y - 6, 5 * q.es), '#fff'); }
      if (q.eye == 'big') { c.f(E(x, y, 25, 28), '#1d1218'); c.f(E(x - 8, y - 9, 9) + E(x + 8, y + 10, 5), '#fff'); }
      if (q.eye == 'wide') { c.s(E(x, y, 25 * q.es), Q.l, 6, '#fff'); c.f(E(x + 5 * q.lx, y + 5 * q.ly, 8), '#1d1218'); }
      if (q.eye == 'happy') c.s(p`M${x - 17},${y + 7}Q${x},${y - 18} ${x + 17},${y + 7}`, '#1d1218', 9);
      if (q.eye == 'shut') c.s(p`M${x - 17},${y}Q${x},${y + 15} ${x + 17},${y}`, '#1d1218', 9);
      if (q.eye == 'x') c.s(p`M${x - 13},${y - 13}l26,26M${x + 13},${y - 13}l-26,26`, '#1d1218', 9);
      if (q.brow) c.s(p`M${x - 17},${y - 32 + s * q.brow}L${x + 17},${y - 32 - s * q.brow}`, Q.l, 8);
    }
    const y = -174;
    if (q.m == 'open') { c.s(p`M-22,${y}Q0,${y - 6} 22,${y}Q${24},${y + 16 + 30 * q.mo} 0,${y + 16 + 30 * q.mo}Q-24,${y + 16 + 30 * q.mo} -22,${y}Z`, Q.l, 6, '#a02c44'); c.s(R(-10, y - 1, 20, 14, 3), Q.l, 4, '#fff'); }
    else if (q.m == 'flat') c.s(p`M-16,${y + 6}H16`, Q.l, 7);
    else if (q.m == 'sad') c.s(p`M-18,${y + 12}Q0,${y - 4} 18,${y + 12}`, Q.l, 7);
    else { c.s(R(-9, y + 4, 18, 17, 3), Q.l, 4, '#fff'); c.s(p`M-20,${y}Q-10,${y + 14} 0,${y}Q10,${y + 14} 20,${y}`, Q.l, 6); }
    c.s(E(0, -190, 11, 8), Q.l, 4, '#ff7f8c');
    if (q.under) q.under(c);
    if (!q.nohands) q.hands.forEach((h, i) => hand(c, h[0], h[1], i ? 1 : -1));
    if (q.over) q.over(c);
  });
}
const bill = (c, x, y, r0, s = 1) => { if (s > .05) c.g(T(x, y, r0, s), () => { c.u([R(-34, -19, 68, 38, 5)], '#6fcf8a', '#1f6b3b', 5); c.s(E(0, 0, 10), '#1f6b3b', 4, '#c9f2d5'); }); };
const HAMSTER = {
  stuff: ['Stocking up', '🐹 🌰 😋', 2, .75, (c, t) => { const n = Math.min(5, Math.floor(t * 6)), h = fr(t * 6), gone = up(t, .93, 1), ck = (n + (t < .84 ? up(h, .7, 1) : 0)) / 5 * (1 - gone); ham(c, { ck: Math.min(1.15, ck + .05 * S(t, 12)), z: .96, m: t < .84 && h < .8 ? 'open' : 'flat', mo: .3, es: 1 + .15 * ck, hands: [[-24, -118], [24, -118]] }); if (t < .84) seed(c, 256, 40 + 268 * h, 1 - up(h, .84, 1), 0); }],
  shock: ['OMG', '😱 😨 🫢', 1.6, .4, (c, t) => { const a = pop(t, .14, .24, .84, .97), x = 5 * S(t, 14) * a; c.g(p`translate(${256 + x},${mix(486, 620, a)}) scale(${1 + .5 * a}) translate(-256,-486)`, () => ham(c, { eye: a > .3 ? 'wide' : 'dot', es: 1 + .2 * a, m: a > .3 ? 'open' : 'w', mo: a, blush: .2, hands: [[mix(-40, -82, a), mix(-112, -150, a)], [mix(40, 82, a), mix(-112, -150, a)]] })); }],
  wheel: ['Working hard', '🏃 💼 🔄', .8, .2, (c, t) => { const w = S(t, 2); c.l('M256,262L128,494M256,262L384,494M96,494H416', 14, '#8fa3c7', '#33415f', 6); c.l(E(256, 244, 206), 16, '#ff6f61', '#6b1d24', 7); for (let i = 0; i < 8; i++) { const g = TAU * (i / 8 - t / 4); c.l(p`M${256 + 176 * cos(g)},${244 + 176 * sin(g)}L${256 + 196 * cos(g)},${244 + 196 * sin(g)}`, 9, '#ffd1cb', '#6b1d24', 4); } ham(c, { z: .8, y: -58 - 8 * abs(w), rot: 7, m: 'open', mo: .6, brow: -5, nofeet: 1, under: c => { for (const s of [-1, 1]) c.l(p`M${s * 34},-30L${s * 34 + 46 * w * s},-4`, 22, Q.p, Q.l, 7); }, hands: [[-124, -120 + 40 * w], [124, -120 - 40 * w]] }); drop(c, 108, 176, .8, 60); }],
  popcorn: ['Drama time', '🍿 👀 🎬', 1.4, .3, (c, t) => { const h = fr(t * 2), up1 = up(h, .1, .45) * (1 - up(h, .6, .95)); ham(c, { eye: 'big', lx: 1.2 * S(t, 1), ck: .35 + .1 * S(t, 6), m: h > .4 && h < .55 ? 'open' : 'w', mo: .2, hands: [[-66, -70], [mix(40, 14, up1), mix(-108, -160, up1)]], under: c => { c.u([[-34, -114], [-8, -126], [20, -118], [40, -110], [-14, -106], [12, -104]].map(([x, y]) => E(x, y, 17)), '#fff3c4', Q.l, 6); c.u(['M-58,-104H58L44,-10H-44Z'], '#fff', Q.l); c.f('M-46,-100H-24L-20,-14H-36ZM-10,-100H12L10,-14H-8ZM26,-100H50L38,-14H22Z', '#ff4d5e'); } }); }],
  nibble: ['Nom nom', '🥕 😋 🤤', 2.4, .3, (c, t) => { const a = 1 - up(t, .05, .86), k = abs(S(t, 14)), n = t > .92 ? (t - .92) / .08 : 1; ham(c, { ck: .2 + .25 * k, eye: t > .86 ? 'happy' : 'dot', m: 'w', hands: [[-22, -118], [22, -118]], under: c => { if (t < .86 || t > .92) c.g(p`translate(0,${-160 + 2 * k}) scale(${n})`, () => { const e = t > .92 ? 130 : 130 * a; if (e > 12) { c.u([p`M-22,0Q0,-10 22,0L${mix(8, 18, 1 - e / 130)},${e}H${-mix(8, 18, 1 - e / 130)}Z`], '#ff8a2e', '#7a3208', 7); c.l(p`M-8,${e + 4}l-10,22M0,${e + 4}v28M8,${e + 4}l10,22`, 8, '#5fae4a', '#234d1a', 4); } }); } }); for (let i = 0; i < 4; i++) { const h = fr(t * 6 + i / 4); if (t < .84) c.f(E(256 + (i - 1.5) * 34 * (1 + h), 330 + 90 * h, 5 * life(h) + 1), '#ff8a2e'); } }],
  rich: ['Payday', '🤑 💸 💰', 1.2, .2, (c, t) => { const k = snap(t, 2); for (let i = 0; i < 9; i++) { const h = fr(t + i * .37), x = 40 + 430 * fr(i * .618); bill(c, x, 20 + 440 * h, 40 * S(h, 1, i / 9), life(h)); } ham(c, { z: .92, rot: 3 * S(t, 1), m: 'w', eye: 'dot', ck: .2, hands: [[-30, -96], [mix(46, 116, k), mix(-104, -140, k)]], over: c => { c.u([R(-76, -240, 66, 36, 12), R(10, -240, 66, 36, 12), R(-84, -240, 168, 10, 4)], '#17131f', '#17131f', 3); c.s('M-58,-214l14,-16M28,-214l14,-16', '#8d86a8', 5); } }); bill(c, mix(300, 370, k), mix(384, 340, k), mix(-10, 24, k), .9); }],
  glass: ['Squished', '😗 🪟 🫠', 2.4, .5, (c, t) => { const a = pop(t, .1, .22, .9, 1), d = 9 * up(t, .3, .88); c.g(p`translate(256,${486 + d}) scale(${1 + .24 * a},${1 - .02 * a}) translate(-256,-486)`, () => ham(c, { z: .96, ck: .75 * a, eye: 'dot', es: 1 - .15 * a, lx: 0, m: 'open', mo: .25 * a, blush: .8, hands: [[-104, -86 - 24 * a], [104, -86 - 24 * a]] })); if (a > .4) { c.s('M60,120L150,40M90,150L210,44M400,470L470,400', '#fff', 14); c.s('M60,120L150,40M90,150L210,44M400,470L470,400', '#a9d8f2', 7); } }],
  hi: ['Hello', '👋 🐹 😊', .9, .1, (c, t) => ham(c, { rot: 3 * S(t, 1), y: -8 * abs(S(t, 1)), m: 'open', mo: .5, eye: 'dot', es: 1.1, hands: [[-40, -100], [142 + 16 * S(t, 2), -262]] })],
  please: ['Pretty please', '🥺 🙏 👉', 1.6, .3, (c, t) => { const k = S(t, 3); ham(c, { eye: 'big', m: 'sad', brow: -8, blush: .9, rot: 3 * S(t, 1), hands: [[-15, -116 + 5 * k], [15, -116 + 5 * k]] }); spark4(c, 92, 130, bump(t, .3, .25)); spark4(c, 424, 150, bump(t, .75, .25)); }],
  done: ['I am done', '💀 👻 🫠', 2.4, .55, (c, t) => { const h = clamp((t - .1) / .8), s = life(h); c.g('translate(256,486) scale(1,.94) translate(-256,-486)', () => c.g(p`translate(0,-20) rotate(180,256,330)`, () => ham(c, { eye: 'x', m: 'w', blush: .2, hands: [[-112, -86], [112, -86 + 3 * S(t, 2)]], z: .84, y: -16, feet: [0, 3 * S(t, 2)] }))); if (s > .1) c.g(T(256 + 24 * S(h, 1.5), 270 - 170 * h, 8 * S(h, 1), s * .9), () => { c.u([p`M-52,40C-60,-70 60,-70 52,40Q36,${22 + 6 * S(t, 3)} 26,40Q12,56 0,40Q-14,24 -26,40Q-38,56 -52,40Z`, E(-34, -40, 14), E(34, -40, 14)], '#eef6ff', '#7f93bd', 6); c.s('M-26,-14q8,10 16,0M10,-14q8,10 16,0', '#4a5a80', 6); c.f(E(0, 4, 6, 5), '#4a5a80'); }); }],
  gym: ['Strong', '💪 🏋️ 🔥', 1.6, .5, (c, t) => { const a = up(t, .1, .42) * (1 - up(t, .72, .92)), x = 4 * S(t, 14) * a, y = mix(-150, -330, a); ham(c, { x, z: .9, y: 0, sy: 1 - .04 * (1 - a), eye: a > .5 ? 'shut' : 'dot', brow: 8, m: a > .4 ? 'open' : 'flat', mo: .2, blush: .4 + .6 * a, hands: [[-108, y + 6], [108, y + 6]], over: c => { c.l(p`M-190,${y}H190`, 12, '#aeb6cc', '#33415f', 6); for (const s of [-1, 1]) c.u([R(s * 176 - 14, y - 56, 28, 112, 9), R(s * 206 - 11, y - 38, 22, 76, 8)], '#4f5b7a', '#1c2338', 7); hand(c, -108, y + 2, -1); hand(c, 108, y + 2, 1); } }); drop(c, 72, 300 + 20 * a, a, 30); }],
  rage: ['Tiny rage', '😡 🤬 💢', .8, .2, (c, t) => { const k = S(t, 2), h = fr(t * 2); ham(c, { x: 4 * S(t, 7), y: -6 * abs(k), ck: .45, brow: 11, eye: 'dot', m: 'open', mo: .5 + .3 * k, blush: 1, hands: [[-126, -196 + 26 * k], [126, -196 - 26 * k]], under: c => c.f(EGG, '#ff2d3f', .2) }); for (const s of [-1, 1]) { const e = fr(h + (s > 0 ? .5 : 0)); smoke(c, 256 + s * (110 + 50 * e), 150 - 80 * e, 1.3 * life(e)); } }],
  ball: ['Rolling by', '🔮 🌀 🤸', 2, .1, (c, t) => { const x = 42 * S(t, 1), g = 360 * t; c.g(p`translate(${256 + x},262) rotate(${g})`, () => c.g(p`translate(-256,-262)`, () => ham(c, { z: .82, y: -96, eye: 'wide', es: .9, m: 'open', mo: .5, hands: [[-128, -196], [128, -196]] }))); c.f(E(256 + x, 262, 196), '#bfe6ff', .3); c.l(E(256 + x, 262, 196), 6, '#8fd0f5', '#2b6a92', 5); c.g(p`translate(${256 + x},262) rotate(${g})`, () => { for (let i = 0; i < 6; i++) c.f(E(176 * cos(TAU * i / 6), 176 * sin(TAU * i / 6), 8), '#2b6a92'); }); c.s(p`M${122 + x},180Q${150 + x},120 ${206 + x},104`, '#fff', 14); }],
  squad: ['Squad', '👯 🐹 🫂', 1.8, .5, (c, t) => { [[-140, .1, .62], [140, .24, .62], [0, .38, .78]].forEach(([x, d, z], i) => { const a = pop(t, d, d + .16, .86, .98); if (a > .03) c.g(p`translate(${x},${330 * (1 - a) + 14})`, () => ham(c, { z, rot: x / 40, eye: ['dot', 'happy', 'dot'][i], m: i == 1 ? 'open' : 'w', mo: .4, nofeet: 1, hands: i == 2 ? [[-40, -112], [40, -112]] : [[-40, -112], [40, -112]], ck: [0, .2, .1][i] })); }); }],
  sleepy: ['So tired', '🥱 😴 🌙', 2.4, .5, (c, t) => { const a = up(t, .1, .66) * (1 - up(t, .72, .78)), j = bump(t, .78, .06); ham(c, { rot: 13 * a, sy: 1 - .05 * a + .05 * j, eye: a > .35 ? 'shut' : 'dot', es: 1 + .3 * j, m: a > .35 ? 'flat' : 'open', mo: .3, hands: [[-28, -84], [28, -84]], under: c => {}, over: c => { c.u(['M-70,-272Q-30,-370 60,-366Q122,-360 128,-296Q86,-330 70,-272Z'], '#6f7dff', '#2a2f8a'); c.l('M-72,-270Q0,-292 72,-270', 20, '#fff', '#2a2f8a', 6); c.u([E(130, -288, 15)], '#fff', '#2a2f8a', 6); } }); }],
  dance: ['Party dance', '🕺 🎉 💃', .9, .2, (c, t) => { const k = clamp(1.8 * S(t, 1), -1, 1); ham(c, { x: 22 * k, rot: 8 * k, y: -12 * abs(S(t, 1)), eye: 'happy', m: 'open', mo: .5, feet: [k < 0 ? -10 : 0, k > 0 ? 10 : 0], hands: [[-122, -170 - 60 * k], [122, -170 + 60 * k]] }); for (let i = 0; i < 12; i++) { const h = fr(t * .5 * 2 + i * .381), x = i % 2 ? 14 + 74 * fr(i * .73) : 424 + 74 * fr(i * .57), q = ['#ff4d73', '#ffd23f', '#4f8dff', '#3ed6a0'][i % 4]; if (life(h) > .1) c.g(T(x, 40 + 400 * h, 360 * h, life(h)), () => c.u([i % 3 ? R(-10, -5, 20, 10, 2) : E(0, 0, 7)], q, q, 1)); } }]
};

const PACKS = [['sages', 'Sages', SAGES], ['pigeon', 'Pigeon', PIGEON], ['cat', 'Black cat', CAT], ['hamster', 'Hamster', HAMSTER], ['pelmen', 'Dumpling', PELMEN]];
const find = (k, id) => PACKS.find(x => x[0] == k)[2][id];
globalThis.Memes = {
  packs: PACKS.map(([id, name, set]) => ({ id, name, items: Object.keys(set).map(k => ({ id: k, name: set[k][0], hint: set[k][1], seconds: set[k][2], still: set[k][3] })) })),
  draw(k, id, t) {
    const c = board(), f = find(k, id)[4]; t = fr(+t || 0);
    if (k == 'sages') c.g('translate(256,497) scale(1.1) translate(-256,-497)', () => f(c, t)); else f(c, t);
    return c.out();
  }
};
})();
