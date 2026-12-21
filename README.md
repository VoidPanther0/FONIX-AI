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
- `assets/` - fonts and audio
- `backup/` - older host implementations kept for reference
- `src-tauri/` - the Tauri crate: `Cargo.toml`, `build.rs`, `tauri.conf.json`, `capabilities/`, `icons/`, `.cargo/`

## Build

- Host: `cargo build` from the repo root (workspace) or inside `src-tauri/` (edition 2024)
- Frontend: `cd FonixAI/GUI && npm install && npm run build`
- Tauri on Windows needs the MSVC C++ Build Tools and Windows SDK.

## Port status

The file structure mirrors the desktop project completely. Modules whose JS
depended on Electron, SQLite, HTTP, crypto or native addons report
`unavailable` honestly instead of faking success; each file header states what
is ported and what is not.
