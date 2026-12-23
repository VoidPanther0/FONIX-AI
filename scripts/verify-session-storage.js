'use strict';

// verify-session-storage.js: ported from the Electron project.
//
// The Electron version used safeStorage (Windows DPAPI) inside the real
// Electron runtime to prove that the session file is an encrypted envelope, has
// no token plaintext, and round-trips. The session store is now Rust
// (FonixAI/services/session_store.rs) and DPAPI lives in
// FonixAI/services/key_store.rs, so the equivalent check is the Rust unit test
// suite for the session store:
//
//   node scripts/verify-session-storage.js
//
// Limitation: this exercises the store seam with an in-memory store. The
// Windows DPAPI calls in key_store.rs are not unit tested, so this does not
// prove an end-to-end DPAPI round-trip; it proves the envelope/migration/
// corrupt-file behavior around it.

const { spawnSync } = require('child_process');
const path = require('path');

const manifest = path.join(__dirname, '..', 'src-tauri', 'Cargo.toml');

console.log('[verify-session-storage] cargo test session_store');
const result = spawnSync('cargo', ['test', '--manifest-path', manifest, 'session_store', '--', '--nocapture'], {
  stdio: 'inherit',
});

if (result.error) {
  console.error('[verify-session-storage] could not run cargo:', result.error.message);
  process.exit(1);
}
const ok = result.status === 0;
console.log(ok ? '[verify-session-storage] PASS' : '[verify-session-storage] FAIL');
process.exit(ok ? 0 : 1);
