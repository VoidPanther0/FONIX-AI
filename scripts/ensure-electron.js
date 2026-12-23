#!/usr/bin/env node
/*
 * ensure-electron.js: ported prerequisite check for the Tauri host.
 *
 * In the Electron project this repaired a broken node_modules/electron binary.
 * Electron is no longer part of the app: the equivalent failure mode is a
 * missing Rust toolchain, WebView2 runtime or MSVC build tools, which makes
 * `cargo run` fail with errors that are hard to read. This script checks them,
 * prints what is missing and how to install it, and changes nothing.
 */
'use strict';

const { spawnSync } = require('child_process');
const fs = require('fs');
const path = require('path');

const ROOT = path.resolve(__dirname, '..');

function run(cmd, args) {
    return spawnSync(cmd, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
}

function version(cmd, args) {
    const r = run(cmd, args);
    if (r.status !== 0) return null;
    return (r.stdout.trim().split(/\r?\n/)[0] || 'ok');
}

let failed = 0;
function check(name, ok, detail = '') {
    console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? ' - ' + detail : ''}`);
    if (!ok) failed++;
}
function warn(name, detail = '') {
    console.log(`WARN  ${name}${detail ? ' - ' + detail : ''}`);
}

const cargo = version('cargo', ['--version']);
check('cargo', Boolean(cargo), cargo || 'install Rust: https://rustup.rs');

const rustc = version('rustc', ['--version']);
check('rustc', Boolean(rustc), rustc || 'install Rust: https://rustup.rs');

const node = version(process.execPath, ['--version']);
check('node', Boolean(node), node || '');

if (process.platform === 'win32') {
    const webview = webview2Version();
    check('WebView2 runtime', Boolean(webview), webview || 'install it: winget install --id Microsoft.EdgeWebView2Runtime -e');

    const msvc = msvcInstalled();
    if (msvc === true) console.log('PASS  MSVC build tools');
    else if (msvc === false) check('MSVC build tools', false, 'install "Desktop development with C++" (Visual Studio Build Tools)');
    else warn('MSVC build tools', 'could not detect them; Tauri needs the MSVC C++ tools and Windows SDK on Windows');
}

const guiModules = path.join(ROOT, 'FonixAI', 'GUI', 'node_modules');
if (fs.existsSync(guiModules)) console.log('PASS  GUI node_modules');
else warn('GUI node_modules', 'run: cd FonixAI/GUI && npm install');

console.log(failed ? `\n${failed} required prerequisite(s) missing` : '\nall prerequisites found');
process.exit(failed ? 1 : 0);

// WebView2 is installed machine-wide, per user, or already shipped with Windows 11.
function webview2Version() {
    const guid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
    const keys = [
        `HKLM\\SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\${guid}`,
        `HKLM\\SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\${guid}`,
        `HKCU\\SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\${guid}`,
    ];
    for (const key of keys) {
        const r = run('reg', ['query', key, '/v', 'pv']);
        if (r.status === 0) {
            const m = /\bpv\b\s+REG_SZ\s+(\S+)/.exec(r.stdout);
            if (m) return `version ${m[1]}`;
        }
    }
    for (const base of [process.env['ProgramFiles(x86)'], process.env.ProgramFiles]) {
        if (base && fs.existsSync(path.join(base, 'Microsoft', 'EdgeWebView', 'Application'))) {
            return 'installed (version not read)';
        }
    }
    return null;
}

// true / false when Visual Studio is found, null when this cannot be determined.
function msvcInstalled() {
    const vswhere = path.join(process.env['ProgramFiles(x86)'] || 'C:\\Program Files (x86)',
        'Microsoft Visual Studio', 'Installer', 'vswhere.exe');
    if (fs.existsSync(vswhere)) {
        const r = run(vswhere, ['-latest', '-products', '*', '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath']);
        if (r.status === 0) return r.stdout.trim().length > 0;
    }
    if (run('where.exe', ['link.exe']).status === 0) return true;
    return null;
}
