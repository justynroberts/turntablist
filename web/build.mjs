// Builds the engine as WebAssembly and copies it next to the page.
// Usage: node web/build.mjs
import { execFileSync } from 'node:child_process';
import { copyFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const run = (args) => execFileSync('cargo', args, { cwd: root, stdio: ['ignore', 'pipe', 'inherit'] }).toString();

run(['build', '-p', 'turntablist-wasm', '--target', 'wasm32-unknown-unknown', '--release']);
const targetDir = JSON.parse(run(['metadata', '--format-version', '1', '--no-deps'])).target_directory;
const wasm = join(targetDir, 'wasm32-unknown-unknown', 'release', 'turntablist_wasm.wasm');
copyFileSync(wasm, join(root, 'web', 'engine.wasm'));
console.log('web/engine.wasm updated');
