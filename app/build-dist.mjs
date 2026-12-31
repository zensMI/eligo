// Copies the built web app (HTML, compiled JS, CSS, icons, vendor) into app/dist for Tauri bundling.
// TypeScript sources, node_modules, caches and the old Python server files are left out.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const out = path.join(here, 'dist');
const skip = new Set([
  'dist', 'node_modules', 'cache', 'icons', 'vendor', 'old.html',
  'player.old.js', 'player.v2.js', 'player.r5.js', 'sw.js',
  'package.json', 'package-lock.json', 'tsconfig.json', 'globals.d.ts',
  'build-dist.mjs', 'fastplay.py', 'server.py', 'topics.py', 'wiki.py', 'yt.py',
]);

fs.rmSync(out, { recursive: true, force: true });
fs.mkdirSync(out, { recursive: true });
for (const name of fs.readdirSync(here)) {
  const full = path.join(here, name);
  const stat = fs.statSync(full);
  if (stat.isDirectory()) {
    if (name === 'icons' || name === 'vendor') {
      fs.cpSync(full, path.join(out, name), { recursive: true });
    }
    continue;
  }
  if (skip.has(name)) continue;
  if (/\.(html|css|js|json|webmanifest|png|jpg|jpeg|svg|ico|woff2?|ttf|txt)$/i.test(name)) {
    fs.copyFileSync(full, path.join(out, name));
  }
}
console.log('frontend dist written to', out);
