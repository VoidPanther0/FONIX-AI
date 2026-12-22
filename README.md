# FONIX-AI

Native Rust desktop host for FONIX, ported from the Electron `Fonix` app.
Tauri 2 window plus one IPC dispatcher: the renderer keeps calling
`window.electronAPI.invoke(channel, ...args)` through the shim, and Rust answers.

## Layout

- `FonixAI/` - the Rust host, mirroring the Electron project 1:1
  - `main.rs` - Tauri entry and `dispatch()` for every IPC channel
  - `main/` - bootstrap, IPC handler modules, shared paths
  - `services/` - one Rust module per Electron service (`memory/`, `neon/`, `file-memory/`, `visual-memory/` included)
  - `pwa/` - phone PWA files
  - `config/` - update signing key
  - `GUI/` - Vite/React frontend (formerly `ui/`); `GUI/dist/` is the built renderer
- `src-tauri/` - the Tauri crate: `Cargo.toml`, `build.rs`, `tauri.conf.json`, `capabilities/`, `icons/`, `.cargo/`
- `resources/` - bundled runtimes and assets ported 1:1 from FONIX-GEN1: `computer-runtime/`, `python-runtime/`, `python-embedded/`, `voice-runtime/`, `stonic-computer/`, `stonic-voice/`, `public/`, `videos/`, `app-update.yml`, `elevate.exe`, `swap-helper.exe`, `wake_word_bg.py`, `stonic-gen3.marker`. `claude.exe` (326 MB) is stored with Git LFS (`.gitattributes`).

## Build

- Host: `cargo build` from the repo root (workspace) or inside `src-tauri/` (edition 2024)
- Frontend: `cd FonixAI/GUI && npm install && npm run build`
- Tauri on Windows needs the MSVC C++ Build Tools and Windows SDK.

## Port status

The file structure mirrors the desktop project completely. Modules whose JS
depended on Electron, SQLite, HTTP, crypto or native addons report
`unavailable` honestly instead of faking success; each file header states what
is ported and what is not.

## Known issues

- `asset not found: index.html C:\Users\sachi\Desktop\FONIX-GEN1` - printed by the old Electron app, not the Rust host. The `fonix://` protocol is still registered to the Electron build (`HKCU\Software\Classes\fonix`), so auth deep links open it. The Rust host was run directly and does not produce this error.
- Google sign-in: the Rust host builds the PKCE login URL (`auth-start-callback-server`) and opens the browser, but the `fonix://auth` callback is not received yet, so the ticket exchange cannot finish.
- `dead_code` warnings are expected: every service module is compiled, but not all are dispatched from `main.rs` yet.
