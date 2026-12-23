#!/usr/bin/env node
/*
 * protect-js.js: ported production check for the Tauri project.
 *
 * In the Electron app this compiled the main-process JS to V8 bytecode
 * (bytenode) and obfuscated the preload before electron-builder packed the
 * stage. The main process is now Rust (FonixAI/main.rs), so there is no JS main
 * process to compile and no Electron preload: native compilation is the
 * protection for the backend.
 *
 * The JS that still ships is client-side: FonixAI/GUI/dist (the Vite bundle the
 * Tauri window loads) and FonixAI/pwa (served to phones). It cannot be hidden
 * from the user, so this script only checks its release shape and, when
 * javascript-obfuscator is installed, writes obfuscated PWA copies to a
 * disposable stage under the OS temp dir. The GUI bundle is left as Vite built
 * it, like the old script left "Desktop UI" untouched.
 */
'use strict';

const fs = require('fs');
const os = require('os');
const path = require('path');

const ROOT = path.resolve(__dirname, '..');
const UI = path.join(ROOT, 'FonixAI', 'GUI', 'dist');
const PWA = path.join(ROOT, 'FonixAI', 'pwa');
const STAGE = path.join(os.tmpdir(), 'fonix-protected-pwa');

function walk(dir, acc = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full, acc);
    else acc.push(full);
  }
  return acc;
}

let failed = 0;
const check = (name, ok, detail = '') => {
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? ' - ' + detail : ''}`);
  if (!ok) failed++;
};

check('Rust entry point present', fs.existsSync(path.join(ROOT, 'FonixAI', 'main.rs')));
check('GUI dist built', fs.existsSync(path.join(UI, 'index.html')), UI);
check('PWA index.html', fs.existsSync(path.join(PWA, 'index.html')));
check('PWA service worker', fs.existsSync(path.join(PWA, 'sw.js')));

if (fs.existsSync(UI)) {
  const files = walk(UI);
  const sourceMaps = files.filter((f) => f.endsWith('.map'));
  const devSources = files.filter((f) => /\.(jsx|ts|tsx)$/.test(f));
  check('no source maps in GUI dist', sourceMaps.length === 0, sourceMaps.map((f) => path.relative(UI, f)).join(', '));
  check('no unbuilt sources in GUI dist', devSources.length === 0, devSources.map((f) => path.relative(UI, f)).join(', '));
}

// Optional: obfuscate the small PWA scripts. The GUI bundle is intentionally
// not obfuscated (too large, and it is served to the client anyway).
let Obfuscator = null;
try {
  Obfuscator = require(require.resolve('javascript-obfuscator', {
    paths: [__dirname, path.join(ROOT, 'FonixAI', 'GUI'), ROOT],
  }));
} catch { /* not installed */ }

if (!Obfuscator) {
  console.log('[protect] javascript-obfuscator is not installed; PWA scripts left as-is.');
  console.log('[protect] (enable with: cd scripts && npm install javascript-obfuscator)');
} else if (fs.existsSync(PWA)) {
  fs.rmSync(STAGE, { recursive: true, force: true });
  fs.mkdirSync(STAGE, { recursive: true });
  let obfuscated = 0;
  for (const file of fs.readdirSync(PWA).filter((f) => f.endsWith('.js'))) {
    const source = fs.readFileSync(path.join(PWA, file), 'utf8');
    const result = Obfuscator.obfuscate(source, {
      target: 'browser',
      compact: true,
      simplify: true,
      identifierNamesGenerator: 'hexadecimal',
      identifiersPrefix: 'p',
      stringArray: true,
      stringArrayThreshold: 0.75,
      stringArrayEncoding: ['base64'],
      stringArrayRotate: true,
      stringArrayShuffle: true,
      splitStrings: true,
      splitStringsChunkLength: 8,
      controlFlowFlattening: false,
      deadCodeInjection: false,
      selfDefending: false,
      debugProtection: false,
      sourceMap: false,
    });
    fs.writeFileSync(path.join(STAGE, file), result.getObfuscatedCode());
    obfuscated++;
  }
  console.log(`[protect] PWA scripts obfuscated=${obfuscated} -> ${STAGE}`);
}

process.exit(failed ? 1 : 0);
