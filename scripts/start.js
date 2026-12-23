// `node scripts/start.js [command]`
//   (none) | app   run the Tauri desktop app (cargo run)   (was: launch Electron)
//   test           smoke test, no network/app launch
//   python-runtime verify base CPython, refresh runtime.json
//   python-embed   fill python-embedded/Lib, fix python311._pth
//   voice-runtime  build voice venv (add --if-missing to skip when present)
//   computer-runtime build computer venv + bundle Tesseract OCR
//   bytecode       precompile .pyc, write voice-runtime/bytecode.json
//   prebuild       python-runtime + python-embed + voice-runtime --if-missing
//                  + computer-runtime --if-missing + bytecode
//
// Ported from FONIX-GEN1/scripts/start.js. The Electron launcher became the
// Tauri launcher. The Python payloads still live in resources/ at the repo
// root, which is also where the Rust services (FonixAI/services/*_runtime.rs)
// look for them.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawn, spawnSync } = require('child_process');

const root = path.resolve(__dirname, '..');
const res = path.join(root, 'resources');
const basePython = path.join(res, 'python-runtime', 'python', 'python.exe');
const venvPython = (name) => path.join(res, name, 'venv', 'Scripts', 'python.exe');
const flags = process.argv.slice(3);

// ---------- shared helpers (python venvs, bytecode) ----------

function run(cmd, args, opts = {}) {
  console.log('[setup]', cmd, args.join(' '));
  const r = spawnSync(cmd, args, { stdio: 'inherit', cwd: root, ...opts });
  if (r.status !== 0) { console.error('[setup] failed:', cmd, 'exit', r.status); process.exit(r.status || 1); }
}

// Find uv: PATH, then common install dirs. The base python has no pip,
// so there is no safe auto-download here; print how to install it instead.
let uvCmd = null;
function findUv() {
  if (uvCmd) return uvCmd;
  const home = os.homedir();
  const local = process.env.LOCALAPPDATA || '';
  const candidates = ['uv', path.join(home, '.local', 'bin', 'uv.exe'), path.join(home, '.cargo', 'bin', 'uv.exe'),
    path.join(local, 'Programs', 'uv', 'uv.exe'), path.join(local, 'Microsoft', 'WinGet', 'Links', 'uv.exe')];
  for (const c of candidates) {
    if ((c === 'uv' || fs.existsSync(c)) && spawnSync(c, ['--version'], { stdio: 'ignore' }).status === 0) return (uvCmd = c);
  }
  console.error('[setup] uv not found. Install it once (winget install --id astral-sh.uv -e, or https://docs.astral.sh/uv) and re-run.');
  process.exit(1);
}

function needBase() {
  if (!fs.existsSync(basePython)) {
    console.error('[setup] base python missing:', basePython);
    process.exit(1);
  }
}

// Create resources/<name>/venv from the bundled base python and install requirements.
function buildVenv(name, requirements, extra = {}, opts = {}) {
  needBase();
  const dir = path.join(res, name);
  const venv = path.join(dir, 'venv');
  const py = path.join(venv, 'Scripts', 'python.exe');
  fs.mkdirSync(dir, { recursive: true });
  // Base python has no ensurepip/pip, so uv (https://docs.astral.sh/uv) builds the venv.
  if (!fs.existsSync(py)) run(findUv(), ['venv', '--python', basePython, venv]);
  if (fs.existsSync(requirements)) {
    // Packages in opts.noDeps (e.g. gui-agents) are installed with --no-deps: their setup.py
    // pulls ~700 MB (paddleocr, scipy, sklearn...) that the code never imports.
    // opts.allNoDeps: requirements.txt is a full lock (every dep pinned), so install with --no-deps.
    const noDeps = opts.noDeps || [];
    const lines = fs.readFileSync(requirements, 'utf8').split(/\r?\n/);
    const isNoDeps = l => noDeps.some(n => l.trim().toLowerCase().startsWith(n.toLowerCase()));
    const normal = lines.filter(l => !isNoDeps(l));
    const tmp = path.join(os.tmpdir(), name + '-requirements.txt');
    fs.writeFileSync(tmp, normal.join('\n'));
    run(findUv(), ['pip', 'install', '--python', py, ...(opts.allNoDeps ? ['--no-deps'] : []), '-r', tmp]);
    for (const l of lines.filter(isNoDeps)) run(findUv(), ['pip', 'install', '--python', py, '--no-deps', l.trim()]);
  }
  else console.warn('[setup] requirements not found, skipped:', requirements);
  const pyVer = spawnSync(py, ['-c', 'import sys;print(sys.version.split()[0])'], { encoding: 'utf8' }).stdout.trim();
  const reqHash = fs.existsSync(requirements)
    ? require('crypto').createHash('sha256').update(fs.readFileSync(requirements)).digest('hex').slice(0, 16) : null;
  fs.writeFileSync(path.join(dir, 'runtime.json'), JSON.stringify({
    layoutVersion: 1,
    builtAt: new Date().toISOString(),
    pythonVersion: pyVer || '3.11',
    requirementsHash: reqHash,
    basePythonHome: path.dirname(basePython),
    ...extra,
  }, null, 2));
  console.log('[setup] done:', venv);
}

// ---------- commands ----------

// Run the Tauri app (Rust host in src-tauri/, binary FonixAI/main.rs).
function app() {
  const manifest = path.join(root, 'src-tauri', 'Cargo.toml');
  if (!fs.existsSync(manifest)) {
    console.error('[start] Tauri crate not found at:', manifest);
    process.exit(1);
  }

  const child = spawn('cargo', ['run', '--manifest-path', manifest], { cwd: root, stdio: 'inherit', env: process.env });
  child.on('error', (error) => {
    console.error('[start] Failed to launch cargo:', error.message);
    process.exit(1);
  });
  child.on('exit', (code, signal) => {
    if (signal) { process.kill(process.pid, signal); return; }
    process.exit(code ?? 0);
  });
}

// Verify the bundled base CPython and refresh resources/python-runtime/runtime.json.
function pythonRuntime() {
  needBase();
  const r = spawnSync(basePython, ['-c', 'import ssl,sqlite3,ctypes,asyncio,json,encodings;import sys;print(sys.version.split()[0])'], { encoding: 'utf8' });
  if (r.status !== 0) { console.error('[python-runtime] self-test failed:\n', r.stderr); process.exit(1); }
  const file = path.join(res, 'python-runtime', 'runtime.json');
  let meta = {};
  try { meta = JSON.parse(fs.readFileSync(file, 'utf8')); } catch {}
  meta.builtAt = new Date().toISOString();
  meta.pythonVersion = '3.11';
  meta.buildPythonHome = path.dirname(basePython);
  fs.writeFileSync(file, JSON.stringify(meta, null, 2));
  console.log('[python-runtime] OK, python', r.stdout.trim());
}

// Fill resources/python-embedded/Lib with the stdlib from python-runtime and fix python311._pth.
function pythonEmbed() {
  const src = path.join(res, 'python-runtime', 'python', 'Lib');
  const dst = path.join(res, 'python-embedded', 'Lib');
  if (!fs.existsSync(src)) { console.error('[embed] missing', src); process.exit(1); }
  fs.cpSync(src, dst, { recursive: true, force: false, filter: p => !p.includes('site-packages') });
  fs.mkdirSync(path.join(dst, 'site-packages'), { recursive: true });
  fs.writeFileSync(path.join(res, 'python-embedded', 'python311._pth'), 'Lib\r\nLib\\site-packages\r\n.\r\n\r\nimport site\r\n');
  console.log('[embed] done');
}

// Build resources/voice-runtime/venv from stonic-voice/requirements.txt (full pinned lock, --no-deps).
// `--if-missing` (used by prebuild) skips the build when the venv already exists.
function voiceRuntime(args = flags) {
  const venvPy = venvPython('voice-runtime');
  if (args.includes('--if-missing') && fs.existsSync(venvPy)) {
    console.log('[setup] voice-runtime venv present, skipping');
    return;
  }
  buildVenv('voice-runtime', path.join(res, 'stonic-voice', 'requirements.txt'), {}, { allNoDeps: true });
  run(venvPy, [path.join(res, 'stonic-voice', 'tests', 'selftest.py')]); // import verification
}

// Build resources/computer-runtime/venv (gui-agents with --no-deps) and bundle Tesseract OCR.
function computerRuntime(args = flags) {
  if (args.includes('--if-missing') && fs.existsSync(venvPython('computer-runtime'))) {
    console.log('[setup] computer-runtime venv present, skipping');
    return;
  }
  const SYSTEM_TESS = process.env.TESSERACT_HOME || 'C:/Program Files/Tesseract-OCR';
  const bundled = path.join(res, 'computer-runtime', 'tesseract');

  function bundleTesseract() {
    if (fs.existsSync(path.join(bundled, 'tesseract.exe'))) return true;
    if (!fs.existsSync(path.join(SYSTEM_TESS, 'tesseract.exe'))) {
      console.warn('[computer-runtime] Tesseract not found at', SYSTEM_TESS, '- install it (or set TESSERACT_HOME) to bundle OCR.');
      return false;
    }
    fs.mkdirSync(path.join(bundled, 'tessdata'), { recursive: true });
    for (const f of fs.readdirSync(SYSTEM_TESS)) {
      if (/\.(exe|dll)$/i.test(f) && !/^(ambiguous_words|classifier_tester|cntraining|combine_|dawg2wordlist|lstmeval|lstmtraining|merge_unicharsets|mftraining|set_unicharset|shapeclustering|text2image|unicharset_extractor|wordlist2dawg|combine_lang_model|combine_tessdata|tesseract_uninstall|unins)/i.test(f) || f.toLowerCase() === 'tesseract.exe') {
        fs.copyFileSync(path.join(SYSTEM_TESS, f), path.join(bundled, f));
      }
    }
    const td = path.join(SYSTEM_TESS, 'tessdata');
    for (const f of ['eng.traineddata', 'osd.traineddata']) {
      if (fs.existsSync(path.join(td, f))) fs.copyFileSync(path.join(td, f), path.join(bundled, 'tessdata', f));
    }
    if (fs.existsSync(path.join(td, 'configs'))) fs.cpSync(path.join(td, 'configs'), path.join(bundled, 'tessdata', 'configs'), { recursive: true });
    console.log('[computer-runtime] Tesseract bundled ->', bundled);
    return true;
  }

  buildVenv('computer-runtime', path.join(res, 'stonic-computer', 'requirements.txt'),
    { tesseract: bundleTesseract() }, { noDeps: ['gui-agents'] });
}

// Precompile stonic-voice, voice venv site-packages and base stdlib to unchecked-hash .pyc
// and write resources/voice-runtime/bytecode.json. Returns the failure count.
function bytecode() {
  needBase();
  const roots = ['stonic-voice', 'voice-runtime/venv/Lib/site-packages', 'python-runtime/python/Lib']
    .filter(r => fs.existsSync(path.join(res, r)));
  let compiled = 0, failed = 0, pycCount = 0;
  const countPyc = (d) => { for (const e of fs.readdirSync(d, { withFileTypes: true })) { const p = path.join(d, e.name); if (e.isDirectory()) countPyc(p); else if (e.name.endsWith('.pyc')) pycCount++; } };
  for (const r of roots) {
    const p = spawnSync(basePython, ['-m', 'compileall', '-q', '-j', '0', '--invalidation-mode', 'unchecked-hash', path.join(res, r)], { encoding: 'utf8' });
    if (p.status !== 0) failed++;
    compiled++;
    countPyc(path.join(res, r));
  }
  const ver = spawnSync(basePython, ['-c', 'import sys;print(sys.version.split()[0])'], { encoding: 'utf8' }).stdout.trim();
  fs.writeFileSync(path.join(res, 'voice-runtime', 'bytecode.json'), JSON.stringify({
    format: 1, cacheTag: 'cpython-311', invalidation: 'unchecked-hash', python: ver, roots, compiled: pycCount, failed, builtAt: new Date().toISOString(),
  }, null, 2));
  console.log(`[bytecode] roots=${compiled} pyc=${pycCount} failed=${failed}`);
  return failed;
}

// The website project is normally website/. It has been renamed at least once,
// so fall back to the sibling folder that looks like it (neon/ + worker/).
function websiteDir() {
  const direct = path.join(root, 'website');
  if (fs.existsSync(path.join(direct, 'neon', 'migrations'))) return direct;
  for (const entry of fs.readdirSync(root, { withFileTypes: true })) {
    if (!entry.isDirectory() || entry.name === 'node_modules' || entry.name === 'target') continue;
    const candidate = path.join(root, entry.name);
    if (fs.existsSync(path.join(candidate, 'neon', 'migrations')) && fs.existsSync(path.join(candidate, 'worker'))) return candidate;
  }
  return direct;
}

// Minimal regression check: `node scripts/start.js test`. No network, no app launch.
function smokeTest() {
  const py = (p) => path.join(res, p, 'Scripts', 'python.exe');
  let fail = 0;
  const check = (name, ok, info = '') => { console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${info ? ' - ' + info : ''}`); if (!ok) fail++; };
  const skip = (name) => console.log(`SKIP  ${name}`);
  const sh = (cmd, args, opts = {}) => spawnSync(cmd, args, { encoding: 'utf8', cwd: root, ...opts });

  // Tauri/Rust wiring (the Electron package.json is gone).
  check('workspace Cargo.toml exists', fs.existsSync(path.join(root, 'Cargo.toml')));
  check('Tauri crate manifest exists', fs.existsSync(path.join(root, 'src-tauri', 'Cargo.toml')));
  check('Rust entry point exists', fs.existsSync(path.join(root, 'FonixAI', 'main.rs')));
  let conf = null;
  try { conf = JSON.parse(fs.readFileSync(path.join(root, 'src-tauri', 'tauri.conf.json'), 'utf8')); } catch {}
  check('tauri.conf.json parses', Boolean(conf));
  if (conf) {
    const dist = path.resolve(path.join(root, 'src-tauri'), (conf.build && conf.build.frontendDist) || '');
    check('frontendDist exists', fs.existsSync(dist), conf.build && conf.build.frontendDist);
    check('app identifier set', Boolean(conf.identifier), conf.identifier);
    check('renderer index.html present', fs.existsSync(path.join(dist, 'index.html')));
  }

  // JavaScript syntax (scripts/ only: renderer sources are .jsx, built by Vite).
  const walk = (d, out = []) => {
    for (const f of fs.readdirSync(d, { withFileTypes: true })) {
      if (f.name === 'node_modules') continue;
      const p = path.join(d, f.name);
      f.isDirectory() ? walk(p, out) : /\.js$/.test(f.name) && out.push(p);
    }
    return out;
  };
  const bad = [];
  const scriptFiles = walk(path.join(root, 'scripts'));
  for (const f of scriptFiles) {
    if (sh(process.execPath, ['--check', f]).status !== 0) bad.push(path.relative(root, f));
  }
  check('JS syntax (scripts/)', bad.length === 0, bad.join(', '));

  // Module resolution: every relative require() must point at a real file.
  const missingRequires = [];
  for (const f of scriptFiles) {
    const source = fs.readFileSync(f, 'utf8');
    for (const m of source.matchAll(/require\(\s*['"](\.[^'"]+)['"]\s*\)/g)) {
      const base = path.resolve(path.dirname(f), m[1]);
      if (![base, `${base}.js`, `${base}.json`, path.join(base, 'index.js')].some((c) => fs.existsSync(c))) {
        missingRequires.push(`${path.relative(root, f)} -> ${m[1]}`);
      }
    }
  }
  check('local require targets exist', missingRequires.length === 0, missingRequires.join(', '));

  // Client assets: GUI dist is what Tauri serves; the PWA is served to phones.
  for (const f of ['index.html', 'manifest.json', 'sw.js', 'app.js']) {
    check(`PWA ${f}`, fs.existsSync(path.join(root, 'FonixAI', 'pwa', f)));
  }

  // Neon schema shared by the Rust host and the website Worker.
  for (const dir of [path.join(root, 'FonixAI', 'services', 'neon', 'migrations'), path.join(websiteDir(), 'neon', 'migrations')]) {
    check(`migrations ${path.relative(root, dir)}`, fs.existsSync(dir) && fs.readdirSync(dir).some((f) => f.endsWith('.sql')));
  }

  // Update signing key: absent is valid (updates fail closed), malformed is not.
  const updateKey = path.join(root, 'FonixAI', 'config', 'update-public-key.txt');
  if (fs.existsSync(updateKey)) {
    check('update public key is 32-byte base64', Buffer.from(fs.readFileSync(updateKey, 'utf8').trim(), 'base64').length === 32);
  } else {
    skip('update-public-key.txt not provisioned (updates fail closed; node scripts/generate-update-keys.js)');
  }

  // Python runtimes: only checked when the resources/ payload is staged.
  if (!fs.existsSync(res)) {
    skip('Python runtime checks (resources/ is not present in this checkout)');
  } else {
    if (fs.existsSync(basePython)) {
      check('base python imports', sh(basePython, ['-c', 'import ssl,sqlite3,ctypes,asyncio,json']).status === 0);
    } else skip(`base python missing (${basePython})`);

    const emb = path.join(res, 'python-embedded', 'python.exe');
    if (fs.existsSync(emb)) check('python-embedded starts', sh(emb, ['-c', 'import encodings']).status === 0);
    else skip('python-embedded not built');

    for (const [name, mods] of [['voice-runtime', 'pipecat,fastapi,uvicorn,loguru'], ['computer-runtime', 'pyautogui,pytesseract,gui_agents,cv2']]) {
      if (!fs.existsSync(py(name + '/venv'))) { skip(`${name} venv not built (node scripts/start.js ${name})`); continue; }
      check(`${name} imports`, sh(py(name + '/venv'), ['-c', 'import ' + mods]).status === 0, mods);
    }

    for (const d of ['stonic-voice', 'stonic-computer']) {
      const dir = path.join(res, d);
      if (!fs.existsSync(dir)) { skip(`${d} sources missing`); continue; }
      if (!fs.existsSync(basePython)) { skip(`${d} compiles (base python missing)`); continue; }
      const r = sh(basePython, ['-c', `import compileall,sys;sys.exit(0 if compileall.compile_dir(r'${dir}',quiet=1,legacy=False,force=True,maxlevels=10) else 1)`]);
      check(`${d} compiles`, r.status === 0);
    }

    // Installer bytecode marker: voice_runtime.rs only trusts format 1,
    // unchecked-hash and compiled > 0 with the venv's Python cache tag.
    const bcFile = path.join(res, 'voice-runtime', 'bytecode.json');
    if (fs.existsSync(bcFile)) {
      let bc = null; try { bc = JSON.parse(fs.readFileSync(bcFile, 'utf8')); } catch {}
      check('bytecode.json fields', Boolean(bc) && bc.format === 1 && bc.invalidation === 'unchecked-hash' && Number(bc.compiled) > 0, bc ? `compiled=${bc.compiled}` : 'unreadable');
    } else skip('bytecode.json missing (node scripts/start.js bytecode)');

    if (fs.existsSync(path.join(res, 'stonic-voice'))) {
      check('voice selftest exists', fs.existsSync(path.join(res, 'stonic-voice', 'tests', 'selftest.py')));
    }

    const voiceVenv = py('voice-runtime/venv');
    if (fs.existsSync(voiceVenv) && fs.existsSync(path.join(res, 'stonic-voice', 'tests'))) {
      const r = sh(voiceVenv, ['-m', 'unittest', 'discover', '-s', path.join(res, 'stonic-voice', 'tests'), '-p', 'test_desktop.py']);
      check('stonic-voice unit tests', r.status === 0);
    } else skip('stonic-voice unit tests (voice-runtime venv not built)');

    const tess = path.join(res, 'computer-runtime', 'tesseract', 'tesseract.exe');
    if (fs.existsSync(tess)) check('bundled tesseract runs', sh(tess, ['--version']).status === 0);
    else skip('bundled tesseract missing (node scripts/start.js computer-runtime)');
  }

  // Rust unit tests are the project's own job: `cargo test` (not run here).
  console.log(fail ? `\n${fail} check(s) failed` : '\nall checks passed');
  return fail;
}

// ---------- dispatch ----------

const commands = {
  app,
  test: () => process.exit(smokeTest() ? 1 : 0),
  'python-runtime': pythonRuntime,
  'python-embed': pythonEmbed,
  'voice-runtime': () => voiceRuntime(),
  'computer-runtime': () => computerRuntime(),
  bytecode: () => process.exit(bytecode() ? 1 : 0),
  prebuild: () => {
    pythonRuntime();
    pythonEmbed();
    voiceRuntime(['--if-missing']);
    computerRuntime(['--if-missing']);
    process.exit(bytecode() ? 1 : 0);
  },
};

const cmd = process.argv[2] || 'app';
if (!commands[cmd]) {
  console.error(`[start] unknown command "${cmd}". Use: ${Object.keys(commands).join(' | ')}`);
  process.exit(1);
}
commands[cmd]();
