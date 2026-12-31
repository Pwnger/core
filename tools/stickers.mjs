// Draws every frame of our stickers: node tools/stickers.mjs. After a change in crates/stickers/art.
// Result: crates/stickers/src/frames.bin, for each sticker `length[4] | deflate(the still and the loop, a line for each frame)`,
// and crates/stickers/src/memes.rs, the names and the emoji of the sets of memes.js.
import { writeFileSync } from 'node:fs';
import { deflateSync } from 'node:zlib';

const FPS = 25;
await import('../crates/stickers/art/rig.js');
await import('../crates/stickers/art/memes.js');
const { Stickers, Memes } = globalThis;
const all = Stickers.characters.flatMap(({ id: who }) => Stickers.emotions.map(({ id: what }) =>
  ({ still: Stickers.still(who, what), seconds: Stickers.seconds(who, what), draw: t => Stickers.draw(who, what, t) })));
for (const { id: who, items } of Memes.packs)
  for (const { id: what, still, seconds } of items) all.push({ still, seconds, draw: t => Memes.draw(who, what, t) });
const out = [];
for (const { still, seconds, draw } of all) {
  const count = Math.round(seconds * FPS);
  const frames = [draw(still)];
  for (let i = 0; i < count; i++) frames.push(draw(i / count));
  const packed = deflateSync(frames.join('\n'), { level: 9 });
  const length = Buffer.alloc(4);
  length.writeUInt32BE(packed.length);
  out.push(length, packed);
}
const src = new URL('../crates/stickers/src/', import.meta.url);
writeFileSync(new URL('frames.bin', src), Buffer.concat(out));
const line = ({ name, hint }) => `    About { name: "${name}", emoji: &[${hint.split(' ').map(e => `"${e}"`).join(', ')}] },\n`;
writeFileSync(new URL('memes.rs', src), `//! Made by tools/stickers.mjs.\n\nuse super::About;\n` +
  Memes.packs.map(({ name, items }) => `\npub(super) const ${name.toUpperCase().replace(' ', '_')}: [About; ${items.length}] = [\n${items.map(line).join('')}];\n`).join(''));
console.log(`${all.length} stickers: ${Buffer.concat(out).length} bytes`);
