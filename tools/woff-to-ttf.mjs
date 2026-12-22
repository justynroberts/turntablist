// Unpacks a WOFF 1 font into the plain TrueType/OpenType file the native app embeds.
// Usage: node tools/woff-to-ttf.mjs in.woff out.ttf
import { readFileSync, writeFileSync } from 'node:fs';
import { inflateSync } from 'node:zlib';

const [input, output] = process.argv.slice(2);
const woff = readFileSync(input);
if (woff.toString('latin1', 0, 4) !== 'wOFF') throw new Error('not a WOFF 1 file');
const count = woff.readUInt16BE(12);
const tables = [];
for (let i = 0; i < count; i++) {
  const at = 44 + i * 20;
  const offset = woff.readUInt32BE(at + 4), packed = woff.readUInt32BE(at + 8), length = woff.readUInt32BE(at + 12);
  let data = woff.subarray(offset, offset + packed);
  if (packed !== length) data = inflateSync(data);
  tables.push({ tag: woff.subarray(at, at + 4), checksum: woff.readUInt32BE(at + 16), data });
}
const power = 2 ** Math.floor(Math.log2(count));
const head = Buffer.alloc(12 + count * 16);
woff.copy(head, 0, 4, 8); // the font's flavour
head.writeUInt16BE(count, 4);
head.writeUInt16BE(power * 16, 6);
head.writeUInt16BE(Math.log2(power), 8);
head.writeUInt16BE(count * 16 - power * 16, 10);
let at = head.length;
const parts = [head];
tables.forEach((t, i) => {
  const rec = 12 + i * 16;
  t.tag.copy(head, rec);
  head.writeUInt32BE(t.checksum, rec + 4);
  head.writeUInt32BE(at, rec + 8);
  head.writeUInt32BE(t.data.length, rec + 12);
  const padded = Buffer.alloc(Math.ceil(t.data.length / 4) * 4);
  t.data.copy(padded);
  parts.push(padded);
  at += padded.length;
});
writeFileSync(output, Buffer.concat(parts));
