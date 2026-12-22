// Writes the Solar icons the native app uses into native/icons as white SVGs.
// Run from a folder where @iconify-json/solar is installed:
//   node <path>/tools/solar-icons.mjs <path>/native/icons
// Solar is by 480 Design, licensed CC BY 4.0.
import { createRequire } from 'node:module';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
const require = createRequire(join(process.cwd(), 'x.js'));
const set = require('@iconify-json/solar/icons.json');
const out = process.argv[2];
const wanted = {
  play: 'play-bold', stop: 'stop-bold', loop: 'repeat-linear', once: 'repeat-one-linear',
  practice: 'music-notes-linear', label: 'gallery-linear', prev: 'alt-arrow-left-linear', next: 'alt-arrow-right-linear',
  scratch: 'vinyl-record-linear', sequence: 'playlist-linear', done: 'check-circle-linear', curve: 'tuning-2-linear',
  less: 'minus-circle-linear', more: 'add-circle-linear', beat: 'music-note-2-linear', clear: 'trash-bin-trash-linear',
  close: 'close-circle-linear', 'win-min': 'minus-square-linear', 'win-max': 'maximize-square-linear',
  'win-restore': 'minimize-square-linear', 'win-close': 'close-square-linear', load: 'folder-open-linear',
};
for (const [name, solar] of Object.entries(wanted)) {
  const icon = set.icons[solar];
  if (!icon) throw new Error('No Solar icon called ' + solar);
  const body = icon.body.replaceAll('currentColor', '#fff');
  writeFileSync(join(out, name + '.svg'), `<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">${body}</svg>\n`);
}
writeFileSync(join(out, 'LICENSE.txt'), 'These icons are from the Solar icon set by 480 Design\n(https://www.figma.com/community/file/1166831539721848736),\nlicensed under CC BY 4.0 (https://creativecommons.org/licenses/by/4.0/).\nThey were recoloured white so the app can tint them.\n');
console.log(Object.keys(wanted).length + ' icons written');
