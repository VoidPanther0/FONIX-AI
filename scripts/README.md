# scripts

Ported from the Electron project's `scripts/`. This repo has no root
`package.json`, so each script is run directly with `node` (or PowerShell).

| Script | What it does |
| --- | --- |
| `start.js` | `app` runs the Tauri host (`cargo run`); `test` is a static smoke test; `python-runtime`, `python-embed`, `voice-runtime`, `computer-runtime`, `bytecode`, `prebuild` build the Python payloads in `resources/`. |
| `ensure-electron.js` | Electron binary repair is obsolete: checks the Tauri prerequisites instead (Rust toolchain, WebView2, MSVC build tools, GUI `node_modules`). |
| `protect-js.js` | Electron bytecode/obfuscation is obsolete (the main process is Rust): checks the shipped GUI/PWA assets and optionally obfuscates the PWA scripts. |
| `verify-session-storage.js` | Runs the Rust `session_store` tests (the Electron version used `safeStorage`/DPAPI). |
| `generate-update-keys.js` | Writes the Ed25519 public key to `FonixAI/config/update-public-key.txt` and prints the private key once for the Worker secret. |
| `commit-push-batches.ps1` | Commits pending changes in batches and pushes each batch. |
| `neon-migrate.js` | Applies both Neon migration folders (Rust host + website) using the direct connection string. |
| `neon-smoke.js` | Read-only smoke test of the Neon Postgres schema and the Auth JWKS endpoint. |
| `neon-isolation-check.js` | Cross-user isolation/lifecycle probes on a disposable database branch (always rolls back). |

Setup for the Neon scripts: `cd scripts` then `npm install pg dotenv`.
`protect-js.js` can additionally use `javascript-obfuscator` if installed.
Python runtime scripts expect `resources/` at the repo root, the same place the
Rust services in `FonixAI/services/*_runtime.rs` look for it.
The website project is normally `website/`; `neon-migrate.js` and `start.js`
fall back to the sibling folder that contains `neon/` + `worker/` if it has
been renamed.
