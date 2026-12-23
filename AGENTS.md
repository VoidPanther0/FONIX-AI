# FONIX-AI

Native Rust desktop onboarding screen: egui/eframe UI, rodio audio, sysinfo.

## Build rule: the agent does not build

- Never run `cargo build`, `cargo run`, `cargo check`, `cargo clippy` or `cargo test` unless the user explicitly asks in that message.
- The user builds and runs the app. Faster, fewer tokens, no long waits.
- After an edit: reply with the changed files and a one-line summary. The user pastes any build error back.
- Do not delete or move `target/`, do not run `cargo clean`. That forces a slow full rebuild.
- When a build log is pasted, fix only the listed errors with the smallest diff.

## Secrets: nothing leaked, ever

- Never write an API key, token, password or device key into a file, workflow, commit, log or chat message. Use environment variables, the OS key store, or GitHub Actions secrets (`${{ secrets.NAME }}`).
- The app reads provider keys at runtime from Settings / the user-data store; a build must never bake a key into the binary or installer.
- `.github/workflows/*` may only reference secrets, never values. Never echo a secret, not even partially.
- Vendored third-party packages under `resources/` can ship public default keys (for example speech_recognition's Google demo key). Do not "fix" that by pasting more keys; report it and let the owner decide.
- A GitHub secret-scanning alert is real until proven otherwise: rotate the key, revoke it at the provider, check the logs, then close the alert. Never close an alert just to make it disappear.
- Check `git diff --cached` for secrets before committing. If a secret was ever committed, rotate it - rewriting history alone is not enough.

## Token discipline

- Do not re-read files already shown in the conversation.
- Read only the needed range of `src/main.rs` (offset/limit or grep), not the whole file.
- No refactors, renames or formatting nobody asked for.
- Terse replies. No long explanations unless asked.
- One fix at a time. Do not retry an unchanged failure.

## Project facts

- `edition = "2024"`, single binary in `src/main.rs`.
- Tauri 2 desktop app: crate in `src-tauri/` (`Cargo.toml`, `build.rs`, `tauri.conf.json`), frameless window (`decorations: false`), frontend from `FonixAI/GUI/dist`, config `app.withGlobalTauri: true`. Build with `cargo build` inside `src-tauri/`.
- Renderer IPC: `window.electronAPI.invoke(channel, ...args)` → Tauri command `ipc` → `dispatch()` in `src/main.rs`.
- `FonixAI/GUI/public/electron-shim.js` maps the old Electron preload API onto Tauri + browser APIs. Copy it to `FonixAI/GUI/dist/` after editing (or rebuild the UI).
- `FonixAI/GUI/` is the Vite/React frontend copied from the Electron project. Rebuild with `npm run build` inside `FonixAI/GUI/` after `npm install`.
- Deps: `tauri 2`, `tauri-build 2`, `serde`, `serde_json`, `sysinfo 0.40.5`.
- Tauri officially needs the MSVC C++ Build Tools + Windows SDK. This machine has them missing; GNU build is unverified.

## Porting notes

- Electron exposed ~290 IPC channels. `dispatch()` implements a small core set; everything else returns `{ ok: false, error: "not implemented..." }`.
- Window controls (`window-control`, `minimize-window`, `close-window`, `start-dragging`) are handled natively in `dispatch()`.
- When adding a channel, mirror the Electron handler's return shape exactly (see `FONIX-GEN1/Fonix/main/ipc`).
- sysinfo 0.40: `System::new()` and `System::new_all()` return `Result<System, Error>`; `physical_core_count` is an associated function.
