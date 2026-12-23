// FONIX Rust host: Tauri window + Electron-style IPC dispatcher.
// The Electron main process is being ported here channel by channel.
// Ported so far: window controls, paths, local key-value stores, system info,
// processes, clipboard, file read/search, folder/file pickers, image save,
// external links, vault and http-fetch, plus the main-process lifecycle
// (single instance, close-to-background, quit, quiet launch, local API server,
// stonic-media protocol, startup and auto-update settings).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Ported service modules are compiled ahead of their IPC wiring; silence
// dead-code noise until each channel is connected.
#![allow(dead_code)]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewWindow, WindowEvent};

// Directory mirrors FONIX-GEN1/Fonix/main/. A Rust module cannot be named
// `main` (the crate root file is main.rs), so it is wired with an explicit path.
#[path = "main/mod.rs"]
mod app_main;
mod services;

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let startup_link = app_main::ipc::app_handlers::find_deep_link(&argv);

    // Only one Fonix runs at a time (main.js requestSingleInstanceLock).
    if already_running() {
        if let Some(url) = startup_link {
            let dir = appdata_dir().join("Fonix_Gen1");
            let _ = app_main::ipc::app_handlers::forward_deep_link(&url, &dir);
        } else if !quiet_launch() {
            // Plain second launch: main.js shows the existing window. A quiet
            // (login) launch stays silent.
            signal_running_instance();
        }
        return;
    }
    // Re-point fonix:// at this Rust executable every start (the old Electron
    // install may own the registry key). Only the primary instance registers,
    // matching main.js.
    app_main::ipc::app_handlers::register_protocol();
    // Same startup order as Electron: pin the data home, migrate, bootstrap.
    let _ = data_dir();
    let migrated = app_main::bootstrap::fonix_migrate::migrate_fonix_data();
    if !migrated.is_empty() {
        println!("[Fonix] data migration: {}", migrated.join("; "));
    }
    let _ = app_main::bootstrap::stonic_bootstrap::ensure_stonic_directories();

    let app = tauri::Builder::default()
        // Electron granted media and notifications without asking; WebView2
        // shows a prompt for each. Grant the same kinds, keep the rest default.
        .on_permission_request(|_webview, kind| {
            use tauri::webview::{PermissionKind, PermissionResponse};
            match kind {
                PermissionKind::Microphone
                | PermissionKind::Camera
                | PermissionKind::Notifications
                | PermissionKind::ClipboardRead
                | PermissionKind::Autoplay
                | PermissionKind::Geolocation => PermissionResponse::Allow,
                _ => PermissionResponse::Default,
            }
        })
        // main.js registerMediaProtocol: stonic-media:// serves videos.
        .register_uri_scheme_protocol(services::static_server::MEDIA_SCHEME, |ctx, request| {
            media_protocol_response(ctx.app_handle(), &request)
        })
        // main.js will-navigate guard: the app frame stays on its own origin;
        // http(s) links open in the browser.
        .plugin(
            tauri::plugin::Builder::<tauri::Wry, ()>::new("fonix-navigation")
                .on_navigation(|_webview, url| {
                    let internal = matches!(url.scheme(), "tauri" | "ipc" | "about")
                        || matches!(url.host_str(), Some("tauri.localhost" | "ipc.localhost"))
                        // Dev server (Vite) only; not the local API port.
                        || matches!(
                            (url.host_str(), url.port()),
                            (Some("localhost" | "127.0.0.1"), None | Some(1420))
                        );
                    if internal {
                        return true;
                    }
                    if matches!(url.scheme(), "http" | "https") {
                        let _ = open_url(url.as_str());
                    }
                    false
                })
                .build(),
        )
        .setup(move |app| {
            let handle = app.handle().clone();
            if let Some(url) = startup_link {
                let h = handle.clone();
                // Give the webview time to load its auth listener.
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(1200));
                    app_main::ipc::app_handlers::handle_deep_link(&url, Some(h));
                });
            }
            let dir = data_dir();
            let listener_handle = handle.clone();
            let _ = app_main::ipc::app_handlers::start_deep_link_listener(&dir, move |url| {
                let h = listener_handle.clone();
                std::thread::spawn(move || {
                    app_main::ipc::app_handlers::handle_deep_link(&url, Some(h));
                });
            });
            // Phone PWA is served from the embedded pwa/ files.
            let _ = services::pwa_server::start();
            // main.js startUiServer: the renderer fetches http://localhost:45678
            // for cloud balance, payment config and the website links. Tauri
            // serves the renderer itself, so only the local API routes stay.
            start_local_api_server(dir);
            // A second launch asks this instance to show its window.
            start_show_listener(handle.clone());
            // Close hides to the background (main.js close -> hideToBackground);
            // only an approved quit really closes the window. The tray is not
            // ported (the tauri `tray-icon` feature is not enabled), so a
            // hidden window comes back on the next launch.
            if let Some(window) = app.get_webview_window("main") {
                let window_for_event = window.clone();
                window.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        if !QUIT_APPROVED.load(Ordering::SeqCst) {
                            api.prevent_close();
                            let _ = window_for_event.hide();
                        }
                    }
                });
            }
            // Push-to-talk: real prefs plus the native global hotkey listener.
            {
                let ptt_handle = handle.clone();
                let mut ptt = ptt_lock();
                ptt.set_helper_hook(Box::new(move |start, shortcut| {
                    start_hotkey_listener(&ptt_handle, start, shortcut);
                }));
                ptt.set_window_present(true);
            }
            // Wake word listener: only when the user turned it on.
            wake_sync(&handle);
            // main.js logs the Neon service status at startup.
            println!("[Fonix] data dir: {}", data_dir().display());
            println!("[Fonix] weather: {}", app_main::ipc::weather_handlers::status());
            println!("[Fonix] computer runtime: {}", app_main::ipc::computer_handlers::status());
            println!("[Fonix] voice runtime: {}", app_main::ipc::voice_beta_handlers::status());
            println!("[Fonix] startup registry: {}", launch_at_login().get_state());
            println!("[Fonix] IPC logging enabled: channel, result and latency per call");
            println!("[Fonix] Neon services: {}", services::neon::index::status());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![ipc])
        .build(tauri::generate_context!())
        .expect("error while building FONIX");

    app.run(|_app_handle, event| match event {
        // Windows shutdown / session end and programmatic quits: let go
        // (main.js session-end / powerMonitor shutdown set quitApproved).
        RunEvent::ExitRequested { .. } => QUIT_APPROVED.store(true, Ordering::SeqCst),
        RunEvent::Exit => shutdown_services(),
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show_main_window(_app_handle),
        // main.js `open-url`: macOS delivers fonix:// links as an event.
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
        RunEvent::Opened { urls } => {
            for url in urls {
                app_main::ipc::app_handlers::handle_deep_link(url.as_str(), Some(_app_handle.clone()));
            }
        }
        _ => {}
    });
}

/// Single entry point for `window.electronAPI.invoke(channel, ...args)`.
/// `async` so a blocking handler (curl, a shell command) runs off the main
/// thread and a second IPC (e.g. system-cancel-command) can still arrive.
#[tauri::command(async)]
fn ipc(window: WebviewWindow, channel: String, args: Vec<Value>) -> Value {
    let started = std::time::Instant::now();
    let result = dispatch(&window, &channel, &args);
    let ms = started.elapsed().as_millis();
    let error = result
        .get("error")
        .and_then(Value::as_str)
        .or_else(|| result.get("__ipc_error").and_then(Value::as_str));
    match error {
        Some(err) => println!("[Fonix][ipc] {channel} ERROR ({ms}ms): {err}"),
        None => println!("[Fonix][ipc] {channel} ok ({ms}ms)"),
    }
    result
}

fn dispatch(window: &WebviewWindow, channel: &str, args: &[Value]) -> Value {
    trace_ipc(channel);
    match channel {
        // ── paths / app info ────────────────────────────────────────────────
        "get-app-version" => json!(env!("CARGO_PKG_VERSION")),
        "get-documents-path" => json!(documents_dir().to_string_lossy()),
        "get-notes-path" => json!(data_dir().join("notes.json").to_string_lossy()),
        "get-stonic-data-path" => json!(documents_dir().join("Fonix Data").to_string_lossy()),

        // ── auth (local session store) ───────────────────────────────────────
        // Auth/session/entitlement channels are owned by app_handlers (index.rs).
        // Cloud sign-in now goes through the Fonix website Worker: answer the
        // old renderer honestly instead of pointing it at a retired project.
        "stonic-cloud-supabase-config" | "maya-cloud-supabase-config" => json!({
            "success": false,
            "configured": false,
            "url": "",
            "anonKey": "",
            "error": "cloud_moved_to_worker",
        }),

        // ── onboarding / system ─────────────────────────────────────────────
        "onboarding:machine-scan" => machine_scan(),
        "onboarding:step" => {
            if let Some(step) = args.first() {
                kv_write("onboarding-step", step.clone());
            }
            json!({ "success": true })
        }
        "get-detailed-system-info" => system_info(),
        "get-processes" => processes(),
        "kill-process" => kill_process(args),

        // ── window ──────────────────────────────────────────────────────────
        "window-control" => window_control(window, args),
        // Page zoom, like Electron's webContents.setZoomFactor: the UI scales
        // itself to the screen size (it is designed at ~1920px wide).
        "window:set-zoom" => {
            let factor = args.first().and_then(Value::as_f64).unwrap_or(1.0).clamp(0.25, 3.0);
            match window.set_zoom(factor) {
                Ok(()) => json!(factor),
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            }
        }
        "minimize-window" => {
            let _ = window.minimize();
            json!({ "success": true })
        }
        "start-dragging" => {
            let _ = window.start_dragging();
            json!({ "success": true })
        }
        "close-window" => {
            let _ = window.close();
            json!({ "success": true })
        }

        // ── updater / startup ───────────────────────────────────────────────
        // The staged-updater controller is not ported; these are the same
        // fallback envelopes main.js registers when it cannot start.
        "check-for-updates" => {
            let mut result = services::staged_updater::check_for_updates();
            if result.get("status").is_none() {
                result["status"] = json!("not-available");
            }
            result
        }
        "install-update" => services::staged_updater::install_update(),
        "download-update" => download_update(),
        "get-auto-update-enabled" => json!(auto_update_enabled()),
        "save-auto-update-enabled" => {
            save_auto_update_enabled(args.first().and_then(Value::as_bool).unwrap_or(false));
            json!(true)
        }
        "startup:get-launch" => {
            json!({ "success": true, "quiet": quiet_launch() && !QUIET_USED.load(Ordering::Relaxed) })
        }
        "startup:get-state" => launch_at_login().get_state(),
        "startup:set-enabled" => launch_at_login().set_enabled(args.first().unwrap_or(&Value::Null)),
        "startup:used" => {
            finish_quiet(window);
            json!({ "ok": true })
        }

        // ── files / shell ───────────────────────────────────────────────────
        "read-file-content" => read_file_content(args),
        "search-files-content" => search_files_content(args),
        "pick-folder" => pick_folder(),
        "pick-and-read-files" => pick_and_read_files(),
        "save-image" => save_image(args),
        "open-external-link" | "open-neural-browser" | "play-youtube-video" => {
            open_link(channel, args)
        }
        "system-open" => system_open(args),
        "initialize-vault" => {
            let vault = vault_dir();
            let _ = fs::create_dir_all(&vault);
            json!(vault.to_string_lossy())
        }
        "open-vault-folder" => open_vault(),
        "open-info-panel" | "close-info-panel" => json!({ "success": true }),
        "get-info-panel-data" => json!({ "success": true, "data": null }),
        "read-bootstrap-files" => read_bootstrap_files(),
        "write-bootstrap-file" => write_bootstrap_file(args),
        "found-us:config" => Value::Null,
        "found-us:save" => match services::found_us_answer::clean_found_answer(args.first()) {
            Some(answer) => {
                kv_write("found-us", answer.clone());
                json!({ "success": true, "answer": answer })
            }
            None => json!({ "success": false, "error": "invalid_answer" }),
        },
        "plan-menu" => json!({ "success": false, "error": "Could not check your plan." }),
        "support-contact" => json!({ "success": true }),
        "polar-checkout" | "subscription-portal" => {
            let path = if channel == "polar-checkout" { "/checkout" } else { "/account" };
            let url = format!("{}{path}?from=app", services::local_api::get_api_base());
            match open_url(&url) {
                Ok(()) => json!({ "success": true, "url": url }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        }
        "payment-claim-status" | "payment-claim-submit" => {
            json!({ "success": false, "error": "Not signed in." })
        }
        "report-character" => {
            let arg = args.first().cloned().unwrap_or(Value::Null);
            let character = arg
                .get("character")
                .and_then(Value::as_str)
                .or_else(|| arg.as_str())
                .unwrap_or("");
            let picked = arg.get("picked").and_then(Value::as_bool).unwrap_or(false);
            let mut reporter = character_reporter().lock().unwrap_or_else(|e| e.into_inner());
            let accepted = reporter.report(character, picked);
            json!({ "success": accepted, "state": reporter.state() })
        }
        "get-voice-assistant-mode" => json!(kv_read("get-voice-assistant-mode")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "unified".to_string())),
        "save-voice-assistant-mode" => {
            kv_write("get-voice-assistant-mode", args.first().cloned().unwrap_or(json!("unified")));
            json!(true)
        }
        "get-voice-provider" => json!(kv_read("get-voice-provider")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "gemini".to_string())),
        "save-voice-provider" => {
            kv_write("get-voice-provider", args.first().cloned().unwrap_or(json!("gemini")));
            json!(true)
        }
        "get-sub-agent-config" => kv_read("get-sub-agent-config")
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
        "save-sub-agent-config" => {
            kv_write("get-sub-agent-config", args.first().cloned().unwrap_or(json!({})));
            json!(true)
        }
        "get-custom-models" => kv_read("get-custom-models")
            .filter(Value::is_array)
            .unwrap_or_else(|| json!([])),
        "save-custom-models" => {
            kv_write("get-custom-models", args.first().cloned().unwrap_or(json!([])));
            json!(true)
        }
        "get-prefer-direct-gemini" => json!(kv_read("get-prefer-direct-gemini")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)),
        "save-prefer-direct-gemini" => {
            kv_write("get-prefer-direct-gemini", json!(args.first().and_then(Value::as_bool).unwrap_or(false)));
            json!(true)
        }
        "load-user-profile" => {
            // Template defaults for a new install; saved non-empty fields win.
            let mut profile = json!({
                "name": "Fonix AI",
                "location": "Kathmandu, Nepal",
                "profession": "AI Companion",
                "bio": "",
            });
            if let Some(saved) = kv_read("load-user-profile").filter(Value::is_object) {
                if let (Some(map), Some(saved_map)) = (profile.as_object_mut(), saved.as_object()) {
                    for (key, value) in saved_map {
                        let empty = value.is_null() || value.as_str() == Some("");
                        if !empty {
                            map.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
            profile
        }
        "save-user-profile" => {
            kv_write("load-user-profile", args.first().cloned().unwrap_or(json!({})));
            json!(true)
        }
        "load-history-settings" => kv_read("load-history-settings")
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
        "save-history-settings" => {
            kv_write("load-history-settings", args.first().cloned().unwrap_or(json!({})));
            json!(true)
        }
        "clear-history" => {
            kv_write("load-history", json!([]));
            json!(true)
        }
        // ── wake word (services/wake_word.rs + the Python listener) ─────────
        "get-wake-word-enabled" => json!(wake_lock().service.get_enabled()),
        "set-wake-word-enabled" => {
            let enabled = args.first().and_then(Value::as_bool).unwrap_or(false);
            let value = wake_lock().service.set_enabled(enabled);
            wake_sync(window.app_handle());
            json!(value)
        }
        "set-wake-word-name" => {
            let name = wake_lock().service.set_name(args.first());
            wake_sync(window.app_handle());
            json!(name)
        }

        // ── push-to-talk (services/push_to_talk.rs + native RegisterHotKey) ──
        "ptt:get-state" => ptt_lock().state(),
        "ptt:set-prefs" => {
            let patch = args.first().cloned().unwrap_or(json!({}));
            let reply = ptt_lock().set_prefs(&patch);
            let state = ptt_lock().state();
            let _ = window.emit("ptt:state", state.clone());
            app_main::ipc::voice_beta_handlers::apply_listen_mode(
                state.get("mode").and_then(Value::as_str).map(str::to_string),
            );
            reply
        }
        "ptt:recording" => {
            ptt_lock().set_recording(args.first().and_then(Value::as_bool).unwrap_or(false));
            let _ = window.emit("ptt:state", ptt_lock().state());
            json!({ "ok": true })
        }

        // ── desktop presence / gesture (UI hooks read `.prefs.enabled`) ─────
        "presence:get-state" => presence_state(),
        "presence:set-prefs" => {
            let patch = args.first().cloned().unwrap_or(json!({}));
            let mut prefs = kv_read("presence-prefs")
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            if patch.is_object() {
                for key in ["enabled", "wallpaper"] {
                    if let Some(value) = patch.get(key).and_then(Value::as_bool) {
                        prefs[key] = json!(value);
                    }
                }
                for key in ["size", "show"] {
                    if let Some(value) = patch.get(key).and_then(Value::as_str) {
                        prefs[key] = json!(value);
                    }
                }
                if let Some(value) = patch.get("hideInCalls").and_then(Value::as_bool) {
                    prefs["hideInCalls"] = json!(value);
                }
                kv_write("presence-prefs", prefs);
            }
            presence_state()
        }
        // No presence overlay or gesture HUD exists in this host: these are
        // one-way UI hooks, so acknowledge them like the Electron listeners did.
        "presence:command" | "presence:snapshot" | "presence:frame"
        | "presence:host-ready" | "presence:host-config" | "presence:go-desktop"
        | "presence:open-main" | "presence:overlay-ready" | "presence:hit"
        | "presence:wallpaper-ready" => json!({ "ok": true }),

        // Visual Hub full-page capture (service reports capture_unavailable).
        "visual-hub-capture" | "visual-hub-capture-page" => {
            match services::visual_page_capture::capture_visual_page(args.first().unwrap_or(&Value::Null)) {
                Ok(v) => json!({ "ok": true, "result": v }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "gesture:get-state" => gesture_state(),
        "gesture:hud-init" => Value::Null,
        "gesture:hud" => json!({ "ok": true }),
        "gesture:start" | "gesture:stop" => json!({ "ok": false, "error": "Gesture control is not available in this build." }),
        "gesture:set-prefs" => {
            let patch = args.first().cloned().unwrap_or(json!({}));
            if let Some(reach) = patch.get("reach").and_then(Value::as_str) {
                if matches!(reach, "small" | "medium" | "large") {
                    kv_write("gesture-reach", json!(reach));
                }
            }
            if let Some(natural) = patch.get("naturalScroll").and_then(Value::as_bool) {
                kv_write("gesture-natural-scroll", json!(natural));
            }
            gesture_state()
        }

        // ── clipboard ───────────────────────────────────────────────────────
        "clipboard-read" => json!({
            "text": clipboard_read_text(),
            "html": "",
            "image": null,
        }),
        "clipboard-write" => clipboard_write(args),

        // ── http ────────────────────────────────────────────────────────────
        "http-fetch" => http_fetch(args),

        // ── skills (src/ipc/skills_handlers.rs) ──────────────────────────────
        "skills-get-all" | "skills-load-content" | "skills-save" | "skills-delete"
        | "skills-toggle" | "skills-open-folder" => {
            app_main::ipc::skills_handlers::handle(channel, args).unwrap_or(Value::Null)
        }

        // ── chat history (services/chat_store.rs) ───────────────────────────
        "save-chats" => json!(chat_store().save(args.first().unwrap_or(&Value::Null))),
        "load-chats" => chat_store().load(),

        // ── dashboard settings (Electron stored an object; the modal reads
        // `.interests` and `.refreshInterval` unconditionally) ──────────────
        "load-dashboard-settings" => kv_read("load-dashboard-settings").unwrap_or_else(|| {
            json!({
                "interests": ["Technology", "Artificial Intelligence", "Global Economy"],
                "refreshInterval": 3600,
            })
        }),
        "save-dashboard-settings" => {
            kv_write("load-dashboard-settings", args.first().cloned().unwrap_or(json!({})));
            json!(true)
        }

        // ── misc host channels (app_handlers / system_handlers) ─────────────
        // These start with get-/save- too, so they must win over the generic
        // stores below.
        "get-stored-user" | "get-openrouter-models" | "fetch-dashboard-data"
        | "register-vertex-token" | "mcp-list" | "mcp-add" | "mcp-remove" | "mcp-test" => {
            app_main::ipc::index::dispatch(channel, args).unwrap_or(Value::Null)
        }
        "system-fs-op" => system_fs_op(args),
        "system-exec-command" => system_exec_command(args),
        "system-cancel-command" => system_cancel_command(args),
        "web-search" => web_search_channel(args),

        // ── generic local stores (settings and similar channels) ────────────
        // save-<x>, load-<x>, get-<x> and set-<x> share one key: <x>. The old
        // host stored each under its full channel name, so reads fall back to it.
        other if other.starts_with("save-") => {
            kv_write(&other["save-".len()..], args.first().cloned().unwrap_or(Value::Null));
            json!(true)
        }
        other if other.starts_with("load-") => {
            let base = &other["load-".len()..];
            kv_read(base).or_else(|| kv_read(other)).unwrap_or_else(|| {
                if matches!(
                    other,
                    "load-chats"
                        | "load-contacts"
                        | "load-history"
                        | "load-imported-folders"
                        | "load-memories"
                        | "load-notes"
                        | "load-tasks"
                ) {
                    json!([])
                } else {
                    Value::Null
                }
            })
        }
        other if other.starts_with("get-") && other.ends_with("-token") => {
            let base = &other["get-".len()..];
            kv_read(base).or_else(|| kv_read(other)).unwrap_or(json!(""))
        }
        other if other.starts_with("set-") => {
            kv_write(&other["set-".len()..], args.first().cloned().unwrap_or(Value::Null));
            json!({ "ok": true })
        }
        other if other.starts_with("get-") => {
            let base = &other["get-".len()..];
            kv_read(base).or_else(|| kv_read(other)).unwrap_or(Value::Null)
        }

        // ── subagents (services/subagents.rs; needs the app handle to emit events) ──
        other if other.starts_with("subagents:") => {
            app_main::ipc::subagent_handlers::handle(other, args, window.app_handle())
                .unwrap_or(Value::Null)
        }

        // ── voice beta (services/voice_beta_manager.rs; emits voice-beta:* events) ──
        other if other.starts_with("voice-beta:") => {
            // The engine must know about push-to-talk before it starts listening.
            let mode = ptt_lock().state().get("mode").and_then(Value::as_str).map(str::to_string);
            app_main::ipc::voice_beta_handlers::apply_listen_mode(mode);
            app_main::ipc::voice_beta_handlers::handle(other, args, window.app_handle())
                .unwrap_or(Value::Null)
        }

        // ── awareness (services/awareness_manager.rs; emits awareness:event) ──
        other if other.starts_with("awareness:") => {
            app_main::ipc::awareness_handlers::handle_with_app(other, args, window.app_handle())
                .unwrap_or(Value::Null)
        }

        // ── routines (services/routines.rs; emits routines:event) ──────────
        other if other.starts_with("routines:") => {
            app_main::ipc::routine_handlers::handle_with_app(other, args, window.app_handle())
                .unwrap_or(Value::Null)
        }

        // ── computer use (services/computer_manager.rs; emits computer:event) ──
        other if other.starts_with("computer:") => {
            app_main::ipc::computer_handlers::handle_with_app(other, args, window.app_handle())
                .unwrap_or(Value::Null)
        }

        // ── remote control (services/remote_control.rs) ─────────────────────
        "remote-control-start" | "remote-control-stop" | "remote-control-status" => {
            services::remote_control::handle(channel).unwrap_or(Value::Null)
        }

        _ => app_main::ipc::index::dispatch(channel, args).unwrap_or_else(|| {
            json!({ "ok": false, "error": format!("not implemented in Rust host yet: {channel}") })
        }),
    }
}

// ── bootstrap files / push-to-talk ──────────────────────────────────────────

fn read_bootstrap_files() -> Value {
    let dir = documents_dir().join("Fonix Data");
    let mut files = serde_json::Map::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() || meta.len() > 512 * 1024 {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            if !(lower.ends_with(".md") || lower.ends_with(".txt") || lower.ends_with(".json")) {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                files.insert(name, json!(text));
            }
        }
    }
    json!({ "success": true, "files": files })
}

fn write_bootstrap_file(args: &[Value]) -> Value {
    let payload = args.first().cloned().unwrap_or(json!({}));
    let raw_name = payload
        .get("name")
        .or_else(|| payload.get("file"))
        .and_then(Value::as_str)
        .unwrap_or("MEMORY.md");
    let name = Path::new(raw_name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("MEMORY.md");
    let content = payload.get("content").and_then(Value::as_str).unwrap_or("");
    let dir = documents_dir().join("Fonix Data");
    if let Err(e) = fs::create_dir_all(&dir) {
        return json!({ "success": false, "error": e.to_string() });
    }
    let path = dir.join(name);
    match fs::write(&path, content) {
        Ok(()) => json!({ "success": true, "path": path.to_string_lossy() }),
        Err(e) => json!({ "success": false, "error": e.to_string() }),
    }
}

fn presence_state() -> Value {
    let prefs = kv_read("presence-prefs").unwrap_or_else(|| json!({}));
    let enabled = prefs.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let size = prefs.get("size").and_then(Value::as_str).unwrap_or("m");
    let wallpaper = prefs.get("wallpaper").and_then(Value::as_bool).unwrap_or(false);
    let show = prefs.get("show").and_then(Value::as_str).unwrap_or("always");
    let hide_in_calls = prefs.get("hideInCalls").and_then(Value::as_bool).unwrap_or(true);
    json!({
        "prefs": {
            "enabled": enabled,
            "size": size,
            "wallpaper": wallpaper,
            "show": show,
            "hideInCalls": hide_in_calls,
        },
        // shortcut: no Tauri overlay/wallpaper window is created yet; prefs are
        // saved honestly and the host reports the window as unavailable.
        "supported": { "overlay": false, "wallpaper": false },
        "overlay": false,
        "wallpaper": { "status": "unsupported", "error": null },
    })
}

fn gesture_state() -> Value {
    let reach = kv_read("gesture-reach")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "medium".to_string());
    let natural = kv_read("gesture-natural-scroll")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    json!({
        "phase": "off",
        "prefs": { "reach": reach, "naturalScroll": natural },
        "error": "",
        "delegate": "",
    })
}

// ── push-to-talk: native global hotkey ─────────────────────────────────────

static PTT: OnceLock<Mutex<services::push_to_talk::PushToTalk>> = OnceLock::new();
static PTT_HOTKEY_STOP: OnceLock<Mutex<Option<std::sync::mpsc::Sender<()>>>> = OnceLock::new();

fn ptt_lock() -> std::sync::MutexGuard<'static, services::push_to_talk::PushToTalk> {
    PTT.get_or_init(|| Mutex::new(services::push_to_talk::PushToTalk::new(&data_dir())))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Starts or stops the RegisterHotKey listener thread for the shortcut.
fn start_hotkey_listener(app: &AppHandle, start: bool, shortcut: &Value) {
    let slot = PTT_HOTKEY_STOP.get_or_init(|| Mutex::new(None));
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tx) = slot.take() {
        let _ = tx.send(());
    }
    if !start {
        return;
    }
    let code = shortcut.get("code").and_then(Value::as_str).unwrap_or("Backquote").to_string();
    let mods = shortcut.get("mods").cloned().unwrap_or(json!([]));
    let (tx, rx) = std::sync::mpsc::channel();
    *slot = Some(tx);
    let app = app.clone();
    std::thread::spawn(move || hotkey_loop(app, &code, &mods, rx));
}

fn emit_ptt_events(app: &AppHandle, events: Vec<Value>) {
    for event in events {
        let _ = app.emit("ptt:event", event);
    }
}

#[cfg(windows)]
fn hotkey_loop(app: AppHandle, code: &str, mods: &Value, stop: std::sync::mpsc::Receiver<()>) {
    #[repr(C)]
    struct Msg {
        hwnd: isize,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterHotKey(hwnd: isize, id: i32, modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: isize, id: i32) -> i32;
        fn PeekMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32;
    }
    const WM_HOTKEY: u32 = 0x0312;
    const PM_REMOVE: u32 = 1;

    let Some(key) = services::push_to_talk_keys::vk_for(code) else {
        ptt_lock().on_helper_message(&json!({ "ev": "ready", "ok": 0, "error": 1 }));
        return;
    };
    let modifiers = services::push_to_talk_keys::mods_bits(mods);
    // The previous listener unregisters a moment after it is told to stop (and
    // it may be waiting on the push-to-talk lock this call holds), so retry
    // instead of reporting "taken" on the first refusal.
    let mut registered = false;
    for _ in 0..40 {
        if unsafe { RegisterHotKey(0, 1, modifiers, key.vk) } != 0 {
            registered = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    {
        let mut ptt = ptt_lock();
        if registered {
            // Windows' default repeat values; the JS helper read the real ones.
            ptt.on_helper_message(&json!({ "ev": "ready", "ok": 1, "delay": 500, "interval": 33 }));
        } else {
            ptt.on_helper_message(&json!({
                "ev": "ready",
                "ok": 0,
                "error": services::push_to_talk::ERROR_HOTKEY_TAKEN,
            }));
        }
        let state = ptt.state();
        drop(ptt);
        let _ = app.emit("ptt:state", state);
    }
    if !registered {
        return;
    }
    loop {
        let mut raw = std::mem::MaybeUninit::<Msg>::zeroed();
        unsafe {
            while PeekMessageW(raw.as_mut_ptr(), 0, 0, 0, PM_REMOVE) != 0 {
                let msg = raw.assume_init();
                if msg.message == WM_HOTKEY {
                    let events = ptt_lock().gesture_hotkey(now_ms() as u64);
                    emit_ptt_events(&app, events);
                }
                raw = std::mem::MaybeUninit::zeroed();
            }
        }
        if stop.try_recv().is_ok() {
            break;
        }
        {
            let mut ptt = ptt_lock();
            if ptt.next_deadline().is_some() {
                let events = ptt.gesture_tick(now_ms() as u64);
                drop(ptt);
                emit_ptt_events(&app, events);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    unsafe { UnregisterHotKey(0, 1) };
}

#[cfg(not(windows))]
fn hotkey_loop(_app: AppHandle, _code: &str, _mods: &Value, _stop: std::sync::mpsc::Receiver<()>) {}

// ── wake word: the Python listener ─────────────────────────────────────────

pub struct WakeWordHost {
    pub service: services::wake_word::WakeWordService,
    child: Option<std::process::Child>,
    restarts: u32,
    generation: u64,
}

static WAKE: OnceLock<Mutex<WakeWordHost>> = OnceLock::new();

fn wake_lock() -> std::sync::MutexGuard<'static, WakeWordHost> {
    WAKE.get_or_init(|| {
        Mutex::new(WakeWordHost {
            service: services::wake_word::WakeWordService::new(&data_dir()),
            child: None,
            restarts: 0,
            generation: 0,
        })
    })
    .lock()
    .unwrap_or_else(|e| e.into_inner())
}

/// Tie the listener's life to the app: a job object with KILL_ON_JOB_CLOSE
/// kills it when this process dies, even on a crash or Task Manager kill.
#[cfg(windows)]
fn keep_with_parent(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operations: u64,
        write_operations: u64,
        other_operations: u64,
        read_transfer: u64,
        write_transfer: u64,
        other_transfer: u64,
    }
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut std::ffi::c_void, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: u32, info: *const std::ffi::c_void, length: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
    }
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

    // Held open for the life of the app: closing the handle kills the child.
    static JOB: OnceLock<isize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
        if job == 0 {
            return 0;
        }
        let mut info = ExtendedLimits::default();
        info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<ExtendedLimits>() as u32,
        );
        if ok == 0 { 0 } else { job }
    });
    if job != 0 {
        unsafe { AssignProcessToJobObject(job, child.as_raw_handle() as isize) };
    }
}

#[cfg(not(windows))]
fn keep_with_parent(_child: &std::process::Child) {}

fn emit_wake_status(app: &AppHandle) {
    let mut host = wake_lock();
    // The listener can die on its own (mic gone, crash): reap it so the status
    // does not keep saying "running".
    if host.child.as_mut().and_then(|child| child.try_wait().ok().flatten()).is_some() {
        host.child = None;
    }
    let mut status = host.service.status();
    status["running"] = json!(host.child.is_some());
    drop(host);
    let _ = app.emit("wake-word-status", status);
}

/// (Re)starts or stops the listener to match the saved settings.
fn wake_sync(app: &AppHandle) {
    let mut host = wake_lock();
    if let Some(mut child) = host.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let state = host.service.state();
    if !state.enabled {
        host.service.stop();
        drop(host);
        emit_wake_status(app);
        return;
    }
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new("."));
    let resources = app_main::shared::paths::resources_dir();
    let python_runtime = resources.join("python-runtime");
    let paths = services::voice_runtime::RuntimePaths {
        resources_dir: Some(&resources),
        repo_root,
        python_runtime_root: Some(&python_runtime),
        packaged: false,
    };
    let launch = services::voice_runtime::resolve_launch(&paths);
    // Wake word needs speech_recognition + pyaudio, which only the embedded
    // interpreter ships; the voice engine's venv does not have them.
    let embedded = resources.join("python-embedded").join("python.exe");
    let python = embedded.exists().then_some(embedded).or_else(|| launch.python.clone());
    let Some(python) = python else {
        // Shortcut: no restart backoff; the status shows why it is not running.
        host.service.set_status_error("Python runtime not found for wake word");
        drop(host);
        emit_wake_status(app);
        return;
    };
    let script = repo_root.join("resources").join("wake_word_bg.py");
    let mut cmd = std::process::Command::new(python);
    cmd.arg(&script).arg("--name").arg(&state.name);
    if let Some(env) = launch.env.as_object() {
        for (key, value) in env {
            if let Some(value) = value.as_str() {
                cmd.env(key, value);
            }
        }
    }
    cmd.env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let spawned = cmd.spawn();
    let Ok(mut child) = spawned else {
        host.service.set_status_error("Could not start the wake word listener");
        drop(host);
        emit_wake_status(app);
        return;
    };
    let stdout = child.stdout.take();
    keep_with_parent(&child);
    host.service.set_status_error("");
    host.generation += 1;
    let generation = host.generation;
    host.child = Some(child);
    drop(host);
    let reader_app = app.clone();
    if let Some(stdout) = stdout {
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                let event = {
                    let mut host = wake_lock();
                    let event = host.service.handle_line(&line);
                    // A talking listener is healthy: the restart backoff resets.
                    if event.is_some() {
                        host.restarts = 0;
                    }
                    event
                };
                if let Some(event) = event {
                    match event {
                        services::wake_word::WakeEvent::Detected { text, command, at } => {
                            let _ = reader_app
                                .emit("wake-word-detected", json!({ "text": text, "command": command, "at": at }));
                        }
                        services::wake_word::WakeEvent::Error(_)
                        | services::wake_word::WakeEvent::Info(_) => emit_wake_status(&reader_app),
                    }
                }
            }
            // The listener died (crash, microphone lost): bring it back while
            // the user keeps it enabled.
            schedule_wake_restart(&reader_app, generation);
        });
    }
    emit_wake_status(app);
}

/// Restart backoff for the wake listener: growing delay, capped, only while the
/// user keeps it enabled and the app is not quitting.
fn schedule_wake_restart(app: &AppHandle, generation: u64) {
    if QUIT_APPROVED.load(Ordering::SeqCst) {
        return;
    }
    let attempt = {
        let mut host = wake_lock();
        if host.generation != generation || !host.service.get_enabled() {
            return;
        }
        host.child = None;
        host.restarts = host.restarts.saturating_add(1);
        host.restarts
    };
    let delay = (services::wake_word::RESTART_DELAY_MS
        * 2u64.pow(attempt.saturating_sub(1).min(5)))
    .min(services::wake_word::MAX_RESTART_DELAY_MS);
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(delay));
        if QUIT_APPROVED.load(Ordering::SeqCst) {
            return;
        }
        if wake_lock().service.get_enabled() {
            wake_sync(&app);
        }
    });
}

// ── paths ────────────────────────────────────────────────────────────────────

fn appdata_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir)
}

// Same user-data folder name as the Electron app (main.js pins
// %APPDATA%\Fonix_Gen1). The host's earlier "FONIX-AI" folder is carried over
// once so its local stores are not orphaned.
fn data_dir() -> PathBuf {
    let base = appdata_dir();
    let dir = base.join("Fonix_Gen1");
    let old = base.join("FONIX-AI");
    if !dir.exists() && old.is_dir() {
        let _ = fs::rename(&old, &dir);
    }
    let _ = fs::create_dir_all(&dir);
    dir
}

fn documents_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(data_dir)
        .join("Documents")
}

fn downloads_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(data_dir)
        .join("Downloads")
}

fn vault_dir() -> PathBuf {
    documents_dir().join("Fonix_Vault")
}

/// Credential stores stay off limits to renderer-supplied paths.
fn is_sensitive_path(path: &Path) -> bool {
    let normalize = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase()
    };
    let target = normalize(path);
    let root = normalize(&data_dir());
    target == root || target.starts_with(&format!("{root}\\"))
}

// ── key-value store ─────────────────────────────────────────────────────────

fn kv_path(channel: &str) -> PathBuf {
    let safe: String = channel
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let dir = data_dir().join("kv");
    let _ = fs::create_dir_all(&dir);
    dir.join(format!("{safe}.json"))
}

fn kv_read(channel: &str) -> Option<Value> {
    let text = fs::read_to_string(kv_path(channel)).ok()?;
    serde_json::from_str(&text).ok()
}

fn kv_write(channel: &str, value: Value) {
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        let _ = fs::write(kv_path(channel), text);
    }
}

fn kv_delete(channel: &str) {
    let _ = fs::remove_file(kv_path(channel));
}

// ── system info ─────────────────────────────────────────────────────────────

fn round_memory_gb(bytes: u64) -> u64 {
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if !gb.is_finite() || gb <= 0.0 {
        return 0;
    }
    let sizes = [2, 4, 6, 8, 12, 16, 20, 24, 32, 48, 64, 96, 128, 192, 256];
    sizes
        .iter()
        .copied()
        .find(|s| gb <= *s as f64 && gb > *s as f64 * 0.86)
        .unwrap_or(gb.round() as u64)
}

fn clean_cpu(model: &str) -> String {
    let mut out = model
        .replace("(R)", "")
        .replace("(TM)", "")
        .replace("(C)", "")
        .replace("CPU", "");
    if let Some(pos) = out.find('@') {
        out.truncate(pos);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn machine_scan() -> Value {
    let Ok(mut sys) = sysinfo::System::new_all() else {
        return json!({ "ok": false, "error": "could not read system info" });
    };
    sys.refresh_memory();
    let cpu = sys.cpus().first().map(|c| clean_cpu(c.brand())).unwrap_or_default();
    json!({
        "ok": true,
        "host": std::env::var("COMPUTERNAME").unwrap_or_default(),
        "user": std::env::var("USERNAME").unwrap_or_default(),
        "osName": "Windows",
        "osBuild": "",
        "arch": std::env::consts::ARCH,
        "cpu": cpu,
        "threads": sys.cpus().len(),
        "memoryGb": round_memory_gb(sys.total_memory()),
        "displays": [],
        "appVersion": env!("CARGO_PKG_VERSION"),
    })
}

fn system_info() -> Value {
    let Ok(mut sys) = sysinfo::System::new_all() else {
        return json!({ "error": "could not read system info" });
    };
    sys.refresh_all();
    let cpu = sys.cpus().first().map(|c| c.brand().to_string()).unwrap_or_default();
    json!({
        "cpu": {
            "brand": clean_cpu(&cpu),
            "cores": sys.cpus().len(),
            "physicalCores": sysinfo::System::physical_core_count().unwrap_or(0),
        },
        "mem": {
            "total": sys.total_memory(),
            "used": sys.used_memory(),
            "available": sys.available_memory(),
        },
        "os": {
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "hostname": std::env::var("COMPUTERNAME").unwrap_or_default(),
        },
        "graphics": [],
        "network": [],
        "battery": {},
    })
}

/// Top 20 processes by CPU, shape of systeminformation's list.
fn processes() -> Value {
    let Ok(mut sys) = sysinfo::System::new_all() else {
        return json!({ "error": "could not read system info" });
    };
    sys.refresh_all();
    let total_mem = sys.total_memory().max(1) as f64;
    let mut list: Vec<(f32, u32, String, f64)> = sys
        .processes()
        .values()
        .map(|p| {
            (
                p.cpu_usage(),
                p.pid().as_u32(),
                p.name().to_string_lossy().to_string(),
                (p.memory() as f64 / total_mem) * 100.0,
            )
        })
        .collect();
    list.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    list.truncate(20);
    let items: Vec<Value> = list
        .iter()
        .map(|(cpu, pid, name, mem)| json!({ "name": name, "pid": pid, "cpu": cpu, "mem": mem }))
        .collect();
    json!(items)
}

fn kill_process(args: &[Value]) -> Value {
    let pid = args
        .first()
        .and_then(|v| v.get("pid"))
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    if pid <= 4 || pid as u32 == std::process::id() {
        return json!({ "error": "Invalid pid" });
    }
    let mut cmd = std::process::Command::new("taskkill");
    cmd.args(["/PID", &pid.to_string(), "/F"]);
    hide_console(&mut cmd);
    match cmd.output() {
        Ok(out) if out.status.success() => json!({ "success": true }),
        Ok(out) => json!({ "error": String::from_utf8_lossy(&out.stderr).trim().to_string() }),
        Err(e) => json!({ "error": e.to_string() }),
    }
}

// ── window ──────────────────────────────────────────────────────────────────

fn window_control(window: &WebviewWindow, args: &[Value]) -> Value {
    let action = args
        .first()
        .and_then(|v| v.get("action"))
        .and_then(Value::as_str)
        .unwrap_or("");
    match action {
        "minimize" => {
            let _ = window.minimize();
        }
        "maximize" => {
            if window.is_maximized().unwrap_or(false) {
                let _ = window.unmaximize();
            } else {
                let _ = window.maximize();
            }
        }
        "unmaximize" => {
            let _ = window.unmaximize();
        }
        "fullscreen" => {
            let current = window.is_fullscreen().unwrap_or(false);
            let _ = window.set_fullscreen(!current);
        }
        "close" => {
            // Hides to the background; the CloseRequested handler decides.
            let _ = window.close();
        }
        "quit" => request_quit(window.app_handle()),
        _ => {}
    }
    json!({ "success": true })
}

// ── shell helpers ───────────────────────────────────────────────────────────

fn hide_console(_cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        _cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
}

fn run_powershell(script: &str) -> Option<String> {
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", script]);
    hide_console(&mut cmd);
    let out = cmd.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

fn open_url(url: &str) -> Result<(), String> {
    if url.contains('"') {
        return Err("Blocked link.".to_string());
    }
    let mut cmd = std::process::Command::new("cmd");
    // cmd splits on '&' unless the URL is quoted: auth links carry ?challenge=..&state=..
    // raw_arg keeps our quotes literal; Command::arg would escape them as \" and
    // cmd.exe does not read that as a quote.
    cmd.args(["/C", "start", ""]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(format!("\"{url}\""));
    }
    #[cfg(not(windows))]
    cmd.arg(format!("\"{url}\""));
    hide_console(&mut cmd);
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

fn open_link(channel: &str, args: &[Value]) -> Value {
    let raw = args.first().and_then(Value::as_str).unwrap_or("").trim().to_string();
    if channel == "play-youtube-video" {
        let target = if raw.starts_with("http://") || raw.starts_with("https://") {
            raw
        } else {
            let query = if raw.is_empty() { "Fonix" } else { raw.as_str() };
            format!("https://www.youtube.com/results?search_query={}", percent_encode(query))
        };
        return match open_url(&target) {
            Ok(()) => json!({ "success": true }),
            Err(e) => json!({ "success": false, "error": e }),
        };
    }
    if raw.is_empty() {
        return json!({ "success": false, "error": "Empty link." });
    }
    let lower = raw.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")) {
        return json!({ "success": false, "error": "Blocked link." });
    }
    match open_url(&raw) {
        Ok(()) => json!({ "success": true }),
        Err(e) => json!({ "success": false, "error": e }),
    }
}

fn system_open(args: &[Value]) -> Value {
    let target = args
        .first()
        .and_then(|v| v.get("target"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if target.is_empty() {
        return json!({ "error": "Empty target" });
    }
    let lower = target.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:") {
        return match open_url(&target) {
            Ok(()) => json!(true),
            Err(e) => json!({ "error": e }),
        };
    }
    if lower.contains("://") {
        return json!({ "error": "This kind of link cannot be opened" });
    }
    let path = PathBuf::from(&target);
    if !path.exists() {
        return json!({ "error": format!("Path not found: {target}") });
    }
    let mut cmd = std::process::Command::new("explorer");
    cmd.arg(&target);
    hide_console(&mut cmd);
    match cmd.spawn() {
        Ok(_) => json!(true),
        Err(e) => json!({ "error": e.to_string() }),
    }
}

fn open_vault() -> Value {
    let vault = vault_dir();
    let _ = fs::create_dir_all(&vault);
    let mut cmd = std::process::Command::new("explorer");
    cmd.arg(&vault);
    hide_console(&mut cmd);
    match cmd.spawn() {
        Ok(_) => json!({ "success": true, "path": vault.to_string_lossy() }),
        Err(e) => json!({ "success": false, "error": e.to_string() }),
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ── file reading / searching ────────────────────────────────────────────────

fn read_file_content(args: &[Value]) -> Value {
    let file_path = args
        .first()
        .and_then(|v| v.get("path"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if file_path.is_empty() {
        return json!({ "error": "File not found" });
    }
    let path = PathBuf::from(file_path);
    if !path.is_file() {
        return json!({ "error": "File not found" });
    }
    if is_sensitive_path(&path) {
        return json!({ "error": "Access to this location is blocked" });
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext.as_str(), "pdf" | "docx" | "xlsx" | "xls" | "doc") {
        return json!({ "error": format!(".{ext} parsing not ported to the Rust host yet") });
    }
    match fs::read(&path) {
        Ok(bytes) => {
            if bytes.len() > 20 * 1024 * 1024 {
                return json!({ "error": "File too large" });
            }
            match String::from_utf8(bytes) {
                Ok(text) => json!({ "content": text }),
                Err(_) => json!({
                    "content": format!(
                        "[Binary/Image File: {}]. The content of this file is visual or binary.",
                        path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
                    )
                }),
            }
        }
        Err(e) => json!({ "error": e.to_string() }),
    }
}

const SEARCH_MAX_RESULTS: usize = 50;
const SEARCH_MAX_DEPTH: usize = 5;
const SEARCH_MAX_FILE_SIZE: u64 = 5 * 1024 * 1024;
const DEFAULT_SEARCH_EXTS: &[&str] = &[
    ".txt", ".md", ".json", ".js", ".ts", ".tsx", ".jsx", ".css", ".html", ".py", ".java", ".cpp",
    ".c", ".h", ".xml", ".yaml", ".yml", ".csv", ".log", ".ini", ".cfg", ".env", ".sh", ".bat",
    ".ps1",
];

fn search_files_content(args: &[Value]) -> Value {
    let payload = args.first().cloned().unwrap_or(Value::Null);
    let query = payload.get("query").and_then(Value::as_str).unwrap_or("").to_string();
    let search_path = payload.get("searchPath").and_then(Value::as_str).map(str::to_string);
    let file_types = payload.get("fileTypes").and_then(Value::as_str).map(str::to_string);

    let base = search_path
        .map(PathBuf::from)
        .unwrap_or_else(|| documents_dir().join("Fonix Data"));
    if !base.exists() {
        return json!({ "success": false, "error": format!("Path does not exist: {}", base.to_string_lossy()) });
    }
    if is_sensitive_path(&base) {
        return json!({ "success": false, "error": "Access to this location is blocked" });
    }

    let exts: Vec<String> = match file_types {
        Some(list) => list
            .split(',')
            .map(|e| {
                let e = e.trim().to_ascii_lowercase();
                if e.starts_with('.') { e } else { format!(".{e}") }
            })
            .filter(|e| e.len() > 1)
            .collect(),
        None => DEFAULT_SEARCH_EXTS.iter().map(|e| e.to_string()).collect(),
    };

    let needle = query.to_ascii_lowercase();
    let mut results: Vec<Value> = Vec::new();
    search_dir(&base, &needle, &exts, &mut results, 0);

    json!({
        "success": true,
        "query": query,
        "searchPath": base.to_string_lossy(),
        "totalMatches": results.len(),
        "results": results,
    })
}

// shortcut: plain case-insensitive substring match, not the JS RegExp the
// renderer sends; upgrade to a regex engine if query patterns matter.
fn search_dir(dir: &Path, needle: &str, exts: &[String], results: &mut Vec<Value>, depth: usize) {
    if depth > SEARCH_MAX_DEPTH || results.len() >= SEARCH_MAX_RESULTS {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if results.len() >= SEARCH_MAX_RESULTS {
            break;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name == "node_modules" || name == "__pycache__" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            search_dir(&path, needle, exts, results, depth + 1);
        } else if path.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
                .unwrap_or_default();
            if !exts.iter().any(|e| *e == ext) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.len() > SEARCH_MAX_FILE_SIZE {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let mut matches = Vec::new();
            for (i, line) in text.lines().enumerate() {
                let hit = needle.is_empty() || line.to_ascii_lowercase().contains(needle);
                if hit {
                    matches.push(json!({
                        "line": i + 1,
                        "content": line.trim().chars().take(200).collect::<String>(),
                    }));
                    if matches.len() >= 5 {
                        break;
                    }
                }
            }
            if !matches.is_empty() {
                results.push(json!({
                    "file": path.to_string_lossy(),
                    "fileName": name,
                    "matchCount": matches.len(),
                    "matches": matches,
                }));
            }
        }
    }
}

// ── native dialogs (PowerShell / WinForms) ──────────────────────────────────

fn pick_folder() -> Value {
    const SCRIPT: &str = r#"Add-Type -AssemblyName System.Windows.Forms
$d = New-Object System.Windows.Forms.FolderBrowserDialog
if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { [Console]::Out.Write($d.SelectedPath) }"#;
    match run_powershell(SCRIPT) {
        Some(path) => json!(path),
        None => Value::Null,
    }
}

fn pick_and_read_files() -> Value {
    const SCRIPT: &str = r#"Add-Type -AssemblyName System.Windows.Forms
$d = New-Object System.Windows.Forms.OpenFileDialog
$d.Multiselect = $true
if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { $d.FileNames | ForEach-Object { [Console]::Out.WriteLine($_) } }"#;
    let Some(out) = run_powershell(SCRIPT) else {
        return json!([]);
    };
    let mut results = Vec::new();
    for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let path = PathBuf::from(line);
        let Ok(meta) = fs::metadata(&path) else { continue };
        if meta.len() > 50 * 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else { continue };
        results.push(json!({
            "name": path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            "data": base64_encode(&bytes),
            "mimeType": mime_for(&path),
            "path": path.to_string_lossy(),
        }));
    }
    json!(results)
}

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain",
        Some("md") => "text/markdown",
        Some("json") => "application/json",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("mpeg") | Some("mpg") => "video/mpeg",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

fn save_image(args: &[Value]) -> Value {
    let raw = args
        .first()
        .and_then(|v| v.get("base64Data"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if raw.is_empty() {
        return json!({ "error": "No image data" });
    }
    let payload = raw.split_once("base64,").map(|(_, rest)| rest).unwrap_or(raw);
    let Some(bytes) = base64_decode(payload) else {
        return json!({ "error": "Invalid image data" });
    };
    let dir = downloads_dir();
    let _ = fs::create_dir_all(&dir);
    let file = dir.join(format!("stonic_ai_{}.png", now_ms()));
    match fs::write(&file, bytes) {
        Ok(()) => json!(file.to_string_lossy()),
        Err(e) => json!({ "error": e.to_string() }),
    }
}

// ── base64 / time ───────────────────────────────────────────────────────────

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for c in input.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

// ── clipboard ───────────────────────────────────────────────────────────────

#[cfg(windows)]
mod win_clipboard {
    use std::os::raw::{c_int, c_uint, c_void};

    const CF_UNICODETEXT: c_uint = 13;
    const GMEM_MOVEABLE: c_uint = 0x0002;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd: isize) -> c_int;
        fn CloseClipboard() -> c_int;
        fn EmptyClipboard() -> c_int;
        fn GetClipboardData(format: c_uint) -> isize;
        fn SetClipboardData(format: c_uint, mem: isize) -> isize;
        fn IsClipboardFormatAvailable(format: c_uint) -> c_int;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: c_uint, bytes: usize) -> isize;
        fn GlobalLock(mem: isize) -> *mut c_void;
        fn GlobalUnlock(mem: isize) -> c_int;
        fn GlobalFree(mem: isize) -> isize;
    }

    pub fn read_text() -> String {
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 || OpenClipboard(0) == 0 {
                return String::new();
            }
            let data = GetClipboardData(CF_UNICODETEXT);
            let mut out = String::new();
            if data != 0 {
                let ptr = GlobalLock(data) as *const u16;
                if !ptr.is_null() {
                    let mut len = 0usize;
                    while *ptr.add(len) != 0 {
                        len += 1;
                    }
                    out = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                    GlobalUnlock(data);
                }
            }
            CloseClipboard();
            out
        }
    }

    pub fn write_text(text: &str) -> bool {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * 2;
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if mem == 0 {
                return false;
            }
            let ptr = GlobalLock(mem) as *mut u16;
            if ptr.is_null() {
                GlobalFree(mem);
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            GlobalUnlock(mem);
            if OpenClipboard(0) == 0 {
                GlobalFree(mem);
                return false;
            }
            EmptyClipboard();
            let ok = SetClipboardData(CF_UNICODETEXT, mem) != 0;
            CloseClipboard();
            if !ok {
                GlobalFree(mem);
            }
            ok
        }
    }
}

#[cfg(windows)]
fn clipboard_read_text() -> String {
    win_clipboard::read_text()
}
#[cfg(windows)]
fn clipboard_write_text(text: &str) -> bool {
    win_clipboard::write_text(text)
}
#[cfg(not(windows))]
fn clipboard_read_text() -> String {
    String::new()
}
#[cfg(not(windows))]
fn clipboard_write_text(_text: &str) -> bool {
    false
}

fn clipboard_write(args: &[Value]) -> Value {
    let payload = args.first().cloned().unwrap_or(Value::Null);
    let text = payload.get("text").and_then(Value::as_str).unwrap_or("");
    // shortcut: only plain text is written; html/image formats need more Win32 code.
    if !text.is_empty() && !clipboard_write_text(text) {
        return json!({ "error": "Could not write to the clipboard" });
    }
    json!({ "success": true })
}

// ── HTTP (curl.exe ships with Windows) ──────────────────────────────────────

fn http_fetch(args: &[Value]) -> Value {
    let payload = args.first().cloned().unwrap_or(Value::Null);
    let url = payload.get("url").and_then(Value::as_str).unwrap_or("");
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return json!({ "error": "Unsupported URL" });
    }
    let method = payload
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let body_text = match payload.get("body") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    };

    // Optional shorter budget for shallow reachability checks (mcp-test).
    let max_time = payload
        .get("timeoutSec")
        .and_then(Value::as_u64)
        .unwrap_or(30)
        .clamp(1, 300)
        .to_string();
    let mut cmd = std::process::Command::new("curl.exe");
    cmd.args([
        "-sS",
        "-L",
        "--max-time",
        max_time.as_str(),
        "-X",
        &method,
        "-w",
        "\n__STATUS__%{http_code}",
    ]);
    if let Some(headers) = payload.get("headers").and_then(Value::as_object) {
        for (key, value) in headers {
            if let Some(value) = value.as_str() {
                cmd.arg("-H").arg(format!("{key}: {value}"));
            }
        }
    }
    if let Some(text) = body_text {
        cmd.arg("--data-binary").arg(text);
    }
    cmd.arg(url);
    hide_console(&mut cmd);

    match cmd.output() {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout);
            let (data, status) = match text.rsplit_once("\n__STATUS__") {
                Some((data, status)) => (data.to_string(), status.trim().parse::<u16>().unwrap_or(0)),
                None => (text.to_string(), 0),
            };
            if status == 0 && !out.status.success() {
                return json!({ "error": String::from_utf8_lossy(&out.stderr).trim().to_string() });
            }
            // shortcut: response headers are not captured yet; add curl -D if the UI needs them.
            json!({ "success": true, "status": status, "data": data, "headers": {} })
        }
        Err(e) => json!({ "error": e.to_string() }),
    }
}

// ── system-fs-op (Electron system-handlers.js) ─────────────────────────────

/// JS `path.isAbsolute` on Windows also accepts rooted paths like `/x`.
fn js_is_absolute(path: &str) -> bool {
    Path::new(path).is_absolute() || path.starts_with('/') || path.starts_with('\\')
}

/// Drops the literal `${resolvedNotesPath}` / `$resolvedNotesPath` template
/// the model sometimes emits, plus one following separator.
fn strip_notes_placeholder(text: &str) -> String {
    const BRACED: &str = "${resolvedNotesPath}";
    const PLAIN: &str = "$resolvedNotesPath";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let (at, len) = match (rest.find(BRACED), rest.find(PLAIN)) {
            (Some(braced), Some(plain)) if plain < braced => (plain, PLAIN.len()),
            (Some(braced), _) => (braced, BRACED.len()),
            (None, Some(plain)) => (plain, PLAIN.len()),
            (None, None) => break,
        };
        out.push_str(&rest[..at]);
        rest = &rest[at + len..];
        if let Some(tail) = rest.strip_prefix('\\').or_else(|| rest.strip_prefix('/')) {
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// Relative AI paths land in Documents\Fonix Data, exactly like Electron.
fn resolve_fs_target(raw: &str) -> PathBuf {
    let docs = documents_dir();
    let stripped = strip_notes_placeholder(raw);
    if stripped != raw {
        if stripped.is_empty() {
            return docs.join("Fonix Data");
        }
        return docs.join("Fonix Data").join(stripped);
    }
    if js_is_absolute(raw) {
        return PathBuf::from(raw);
    }
    if raw.starts_with("Documents\\") || raw.starts_with("Documents/") {
        docs.join(&raw["Documents\\".len()..])
    } else if raw.starts_with("Fonix Data\\") || raw.starts_with("Fonix Data/") {
        docs.join(raw)
    } else {
        docs.join("Fonix Data").join(raw)
    }
}

/// Native yes/no for deletes outside the app data folder. The path travels in
/// an environment variable, so it can never become PowerShell code.
fn confirm_delete(path: &str) -> bool {
    const SCRIPT: &str = r#"Add-Type -AssemblyName System.Windows.Forms
$r = [System.Windows.Forms.MessageBox]::Show("Fonix wants to permanently delete:" + [Environment]::NewLine + $env:FONIX_CONFIRM_DETAIL, "Fonix", [System.Windows.Forms.MessageBoxButtons]::YesNo, [System.Windows.Forms.MessageBoxIcon]::Warning)
if ($r -eq [System.Windows.Forms.DialogResult]::Yes) { [Console]::Out.Write('yes') }"#;
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", SCRIPT]);
    cmd.env("FONIX_CONFIRM_DETAIL", path);
    hide_console(&mut cmd);
    match cmd.output() {
        Ok(out) => String::from_utf8_lossy(&out.stdout).trim() == "yes",
        Err(_) => false,
    }
}

fn system_fs_op(args: &[Value]) -> Value {
    match fs_op(args) {
        Ok(value) => value,
        Err(error) => json!({ "success": false, "error": error }),
    }
}

fn fs_op(args: &[Value]) -> Result<Value, String> {
    use services::ipc_policy;
    let payload = args
        .first()
        .ok_or_else(|| "system-fs-op: payload must be an object".to_string())?;
    let raw = ipc_policy::as_object(payload, "system-fs-op").map_err(|error| error.message)?;
    let operation = ipc_policy::as_string(raw.get("operation"), "operation", 32, false)
        .map_err(|error| error.message)?
        .unwrap_or_default();
    let target_path = ipc_policy::as_string(raw.get("path"), "path", ipc_policy::MAX_PATH, false)
        .map_err(|error| error.message)?
        .unwrap_or_default();
    let dest = ipc_policy::as_string(raw.get("dest"), "dest", ipc_policy::MAX_PATH, true)
        .map_err(|error| error.message)?;
    let content = match raw.get("content") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            if text.chars().count() > ipc_policy::MAX_CONTENT {
                return Err("content is too large".to_string());
            }
            Some(text.clone())
        }
        Some(_) => return Err("content must be a string".to_string()),
    };

    let app_paths = ipc_policy::AppPaths {
        user_data_dir: Some(data_dir()),
        ..Default::default()
    };
    let resolved = ipc_policy::assert_fs_allowed(&app_paths, &resolve_fs_target(&target_path), &operation)
        .map_err(|error| error.message)?;
    let resolved_dest = match dest.as_deref() {
        Some(dest) => Some(
            ipc_policy::assert_fs_allowed(&app_paths, &resolve_fs_target(dest), "write-file")
                .map_err(|error| error.message)?,
        ),
        None => None,
    };

    if operation == "delete" {
        let data_root = documents_dir().join("Fonix Data");
        if !ipc_policy::is_inside(&ipc_policy::real_resolve(&resolved), &ipc_policy::real_resolve(&data_root))
            && !confirm_delete(&resolved.to_string_lossy())
        {
            return Err("Delete was denied by the user".to_string());
        }
    }

    match operation.as_str() {
        "read-dir" => {
            let names: Vec<String> = fs::read_dir(&resolved)
                .map_err(|error| error.to_string())?
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            Ok(json!(names))
        }
        "create-dir" => {
            if !resolved.exists() {
                fs::create_dir_all(&resolved).map_err(|error| error.to_string())?;
            }
            Ok(json!(true))
        }
        "write-file" => {
            if let Some(parent) = resolved.parent() {
                if !parent.exists() {
                    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
                }
            }
            fs::write(&resolved, content.unwrap_or_default()).map_err(|error| error.to_string())?;
            Ok(json!(true))
        }
        "read-file" => fs::read_to_string(&resolved)
            .map(|text| json!(text))
            .map_err(|error| error.to_string()),
        "delete" => {
            let result = if resolved.is_dir() {
                fs::remove_dir_all(&resolved)
            } else {
                fs::remove_file(&resolved)
            };
            match result {
                Ok(()) => Ok(json!(true)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!(true)),
                Err(error) => Err(error.to_string()),
            }
        }
        "exists" => Ok(json!(resolved.exists())),
        "rename" => {
            let dest = resolved_dest.ok_or_else(|| "dest is required".to_string())?;
            fs::rename(&resolved, dest).map_err(|error| error.to_string())?;
            Ok(json!(true))
        }
        "copy-file" => {
            let dest = resolved_dest.ok_or_else(|| "dest is required".to_string())?;
            fs::copy(&resolved, dest).map_err(|error| error.to_string())?;
            Ok(json!(true))
        }
        _ => Ok(Value::Null),
    }
}

// ── system-exec-command / system-cancel-command ────────────────────────────

static ACTIVE_COMMANDS: OnceLock<Mutex<std::collections::HashMap<String, services::shell_runner::RunControl>>> =
    OnceLock::new();
static COMMAND_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn active_commands() -> &'static Mutex<std::collections::HashMap<String, services::shell_runner::RunControl>> {
    ACTIVE_COMMANDS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Native yes/no before a command that can change or delete things. The
/// command travels in an environment variable, never as script text.
fn confirm_command(command: &str) -> bool {
    const SCRIPT: &str = r#"Add-Type -AssemblyName System.Windows.Forms
$r = [System.Windows.Forms.MessageBox]::Show("Fonix wants to run a command that can change or delete things:" + [Environment]::NewLine + [Environment]::NewLine + $env:FONIX_CONFIRM_DETAIL, "Fonix", [System.Windows.Forms.MessageBoxButtons]::YesNo, [System.Windows.Forms.MessageBoxIcon]::Warning)
if ($r -eq [System.Windows.Forms.DialogResult]::Yes) { [Console]::Out.Write('yes') }"#;
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", SCRIPT]);
    cmd.env("FONIX_CONFIRM_DETAIL", command);
    hide_console(&mut cmd);
    match cmd.output() {
        Ok(out) => String::from_utf8_lossy(&out.stdout).trim() == "yes",
        Err(_) => false,
    }
}

fn system_exec_command(args: &[Value]) -> Value {
    use services::ipc_policy;
    let payload = match args.first() {
        Some(payload) => payload,
        None => return json!({ "success": false, "error": "system-exec-command: payload must be an object" }),
    };
    let raw = match ipc_policy::as_object(payload, "system-exec-command") {
        Ok(raw) => raw.clone(),
        Err(error) => return json!({ "success": false, "error": error.message }),
    };
    let command = match ipc_policy::as_string(raw.get("command"), "command", ipc_policy::MAX_COMMAND, false) {
        Ok(Some(command)) => command,
        Ok(None) => return json!({ "success": false, "error": "command is required" }),
        Err(error) => return json!({ "success": false, "error": error.message }),
    };
    let command_id = match ipc_policy::as_string(raw.get("commandId"), "commandId", 128, true) {
        Ok(id) => id,
        Err(error) => return json!({ "success": false, "error": error.message }),
    };
    let working_dir = match ipc_policy::as_string(raw.get("workingDir"), "workingDir", ipc_policy::MAX_PATH, true) {
        Ok(dir) => dir,
        Err(error) => return json!({ "success": false, "error": error.message }),
    };
    if let Some(dir) = &working_dir {
        if !Path::new(dir).is_dir() {
            return json!({ "success": false, "error": "workingDir is not an existing directory" });
        }
    }
    // Electron: Math.max(5000, Math.min(timeout || 30000, 300000)).
    let timeout = raw
        .get("timeout")
        .and_then(Value::as_f64)
        .filter(|timeout| timeout.is_finite())
        .unwrap_or(30000.0);
    let effective_timeout = (timeout as u64).clamp(5000, 300_000);
    let resolved_id = command_id.unwrap_or_else(|| {
        format!(
            "cmd-{}-{}",
            now_ms(),
            COMMAND_COUNTER.fetch_add(1, Ordering::Relaxed)
        )
    });
    if ipc_policy::is_dangerous_command(&command) && !confirm_command(&command) {
        return json!({
            "success": false,
            "error": "Command was denied by the user",
            "denied": true,
            "commandId": resolved_id,
        });
    }

    let control = services::shell_runner::RunControl::new();
    active_commands()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(resolved_id.clone(), control.clone());

    let (sender, receiver) = std::sync::mpsc::channel::<Value>();
    let thread_id = resolved_id.clone();
    let thread_control = control.clone();
    std::thread::spawn(move || {
        let mut result = services::shell_runner::run_windows_command(
            &command,
            working_dir.as_deref().map(Path::new),
            effective_timeout,
            &thread_control,
        );
        if let Some(map) = result.as_object_mut() {
            map.insert("commandId".to_string(), Value::String(thread_id.clone()));
        }
        active_commands()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&thread_id);
        let _ = sender.send(result);
    });

    match receiver.recv() {
        Ok(result) => result,
        Err(_) => json!({
            "success": false,
            "error": "Command runner stopped unexpectedly",
            "commandId": resolved_id,
        }),
    }
}

fn system_cancel_command(args: &[Value]) -> Value {
    use services::ipc_policy;
    let payload = args.first().cloned().unwrap_or(Value::Null);
    let raw = match ipc_policy::as_object(&payload, "system-cancel-command") {
        Ok(raw) => raw.clone(),
        Err(error) => return json!({ "success": false, "error": error.message }),
    };
    let command_id = match ipc_policy::as_string(raw.get("commandId"), "commandId", 128, false) {
        Ok(Some(id)) => id,
        Ok(None) => return json!({ "success": false, "error": "commandId is required" }),
        Err(error) => return json!({ "success": false, "error": error.message }),
    };
    let control = active_commands()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&command_id)
        .cloned();
    let Some(control) = control else {
        return json!({ "success": false, "commandId": command_id, "alreadyFinished": true });
    };
    services::shell_runner::cancel(&control);
    json!({ "success": true, "commandId": command_id })
}

// ── web-search (services/web_search.rs over curl.exe) ──────────────────────

fn kv_token(base: &str) -> String {
    kv_read(base)
        .or_else(|| kv_read(&format!("get-{base}")))
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn web_search_channel(args: &[Value]) -> Value {
    let query = args
        .first()
        .and_then(|payload| payload.get("query"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if query.is_empty() {
        return json!({ "error": "query is required" });
    }
    let keys = json!({
        "gemini": kv_token("gemini-token"),
        "anthropic": kv_token("anthropic-token"),
        "openrouter": kv_token("openrouter-token"),
    });
    let poster = services::web_search::CurlPoster;
    let result = services::web_search::search_with_own_keys(&keys, &query, &poster, now_ms() as f64, &|_line| {});
    if result.get("ok").and_then(Value::as_bool) == Some(true) {
        return json!({
            "ok": true,
            "text": result.get("text").cloned().unwrap_or_else(|| json!("")),
            "sources": result.get("sources").cloned().unwrap_or_else(|| json!([])),
        });
    }
    let reason = result.get("reason").and_then(Value::as_str).unwrap_or("");
    json!({
        "ok": false,
        "error": if reason.is_empty() { services::web_search::failure_text(&result) } else { reason.to_string() },
    })
}

// ── main.js lifecycle pieces ────────────────────────────────────────────────

static CHAT_STORE: OnceLock<std::sync::Arc<services::chat_store::ChatStore>> = OnceLock::new();
static CHARACTER_REPORTER: OnceLock<Mutex<services::character_report::CharacterReporter>> = OnceLock::new();
static QUIET_USED: AtomicBool = AtomicBool::new(false);
static QUIT_APPROVED: AtomicBool = AtomicBool::new(false);

fn character_reporter() -> &'static Mutex<services::character_report::CharacterReporter> {
    CHARACTER_REPORTER.get_or_init(|| Mutex::new(services::character_report::CharacterReporter::new()))
}

fn chat_store() -> &'static std::sync::Arc<services::chat_store::ChatStore> {
    CHAT_STORE.get_or_init(|| services::chat_store::ChatStore::new(data_dir().join("chats.json")))
}

/// STONIC_IPC_TRACE=1 writes channel names to %TEMP%\stonic-ipc-trace.jsonl,
/// like preload.js forwards them in Electron.
fn trace_ipc(channel: &str) {
    if std::env::var("STONIC_IPC_TRACE").as_deref() != Ok("1") {
        return;
    }
    let file = std::env::temp_dir().join("stonic-ipc-trace.jsonl");
    // shortcut: epoch millis instead of the JS ISO timestamp.
    let line = format!(
        "{{\"at\":{},\"phase\":\"call\",\"channel\":\"{}\"}}\n",
        now_ms(),
        channel.replace('"', "")
    );
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Windows login / shortcut launch (main.js isQuietLaunch).
///
/// main.js also created the big window hidden on a quiet start because the
/// floating presence was the visible face. This host has no presence overlay,
/// so the window stays visible; the renderer still gets the quiet flag.
fn quiet_launch() -> bool {
    static QUIET: OnceLock<bool> = OnceLock::new();
    *QUIET.get_or_init(|| {
        let argv: Vec<String> = std::env::args().collect();
        let simulate = std::env::var("STONIC_SIMULATE_STARTUP").ok();
        services::launch_at_login::is_quiet_launch(&argv, simulate.as_deref())
    })
}

/// The first show ends a quiet start and tells the renderer, like main.js
/// `showMainWindow` / the `startup:used` handler. The shim must forward
/// `startup:launch` for the UI to hear it.
fn finish_quiet(window: &WebviewWindow) {
    if quiet_launch() && !QUIET_USED.swap(true, Ordering::SeqCst) {
        let _ = window.emit("startup:launch", json!({ "quiet": false }));
    }
}

/// Bring the main window forward (main.js showMainWindow).
fn show_main_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else { return };
    finish_quiet(&window);
    if window.is_minimized().unwrap_or(false) {
        let _ = window.unminimize();
    }
    let _ = window.show();
    let _ = window.set_focus();
    // Windows keeps a background app behind the foreground lock; main.js did
    // the same short always-on-top round trip to raise the window.
    if !window.is_always_on_top().unwrap_or(false) {
        let _ = window.set_always_on_top(true);
        let _ = window.set_always_on_top(false);
    }
}

/// Quit from the tray/UI/Ctrl+Q (main.js requestQuit -> approveQuit).
fn request_quit(app: &AppHandle) {
    // Face Lock is not ported (facelock_handlers reports it unsupported), so
    // there is no lock screen to pass first.
    QUIT_APPROVED.store(true, Ordering::SeqCst);
    app.exit(0);
}

/// before-quit cleanup: flush what owns state and stop the background services
/// that can hold resources (main.js does the same for its managers).
fn shutdown_services() {
    if let Some(store) = CHAT_STORE.get() {
        store.flush_sync();
    }
    if let Some(wake) = WAKE.get() {
        let mut wake = wake.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = wake.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    if let Some(slot) = PTT_HOTKEY_STOP.get() {
        if let Some(tx) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(());
        }
    }
    app_main::ipc::voice_beta_handlers::shutdown();
    services::remote_control::stop_remote_control();
    app_main::ipc::computer_handlers::shutdown();
    services::neon::index::shutdown();
}

// ── second instance: show the running window ───────────────────────────────

const SHOW_PORT_FILE: &str = "show.port";

/// A plain second launch has no Electron `second-instance` event to hook, so
/// it connects to the running instance's loopback listener instead.
fn signal_running_instance() {
    let Ok(text) = fs::read_to_string(data_dir().join(SHOW_PORT_FILE)) else { return };
    let Ok(port) = text.trim().parse::<u16>() else { return };
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) {
        let _ = stream.write_all(b"show\n");
    }
}

fn start_show_listener(app: AppHandle) {
    let Ok(listener) = TcpListener::bind(("127.0.0.1", 0)) else { return };
    let Ok(port) = listener.local_addr().map(|addr| addr.port()) else { return };
    let dir = data_dir();
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(dir.join(SHOW_PORT_FILE), port.to_string());
    std::thread::spawn(move || {
        for _ in listener.incoming().flatten() {
            show_main_window(&app);
        }
    });
}

// ── local API server (main.js startUiServer, renderer part dropped) ────────

const LOCAL_API_PORT: u16 = 45678;

/// Tauri serves the renderer from `frontendDist`; the UI still fetches
/// `http://localhost:45678` for cloud balance, payment config, feedback and
/// the website links, so those local API routes stay on main.js's port.
fn start_local_api_server(data_dir: PathBuf) {
    let Ok(listener) = TcpListener::bind(("127.0.0.1", LOCAL_API_PORT)) else {
        println!("[Fonix] local API not started: port {LOCAL_API_PORT} is busy");
        return;
    };
    let api = Arc::new(services::local_api::create_local_api(Some(data_dir)));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let api = api.clone();
            std::thread::spawn(move || {
                let _ = serve_local_api(stream, &api);
            });
        }
    });
    println!("[Fonix] local API serving at http://127.0.0.1:{LOCAL_API_PORT}");
}

fn serve_local_api(mut stream: TcpStream, api: &services::local_api::LocalApi) -> Option<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok()?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        raw.extend_from_slice(&chunk[..read]);
        if let Some(position) = raw.windows(4).position(|bytes| bytes == &b"\r\n\r\n"[..]) {
            break position;
        }
        if raw.len() > 64 * 1024 {
            return None;
        }
    };

    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split_whitespace();
    let method = request_line.next()?.to_string();
    let target = request_line.next()?.to_string();

    let mut headers = serde_json::Map::new();
    let mut content_length = 0usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        if name == "content-length" {
            content_length = value.parse().unwrap_or(0);
        }
        headers.insert(name, json!(value));
    }
    let headers = Value::Object(headers);

    let mut body = raw[head_end + 4..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }

    // main.js isLocalRequestAllowed: only loopback Host values, and only the
    // app's own origins (the Tauri webview is no longer this server's origin).
    if !local_request_allowed(&headers, LOCAL_API_PORT) {
        write_http(&mut stream, 403, "text/plain", &[], b"Forbidden", false);
        return Some(());
    }
    let origin = headers.get("origin").and_then(Value::as_str).unwrap_or("").to_string();
    let mut cors = cors_headers(&origin);
    if method == "OPTIONS" {
        // Browsers preflight any non-simple header; echo what the app asked
        // for instead of guessing (the origin is already restricted above).
        if let Some(requested) = headers.get("access-control-request-headers").and_then(Value::as_str) {
            cors.retain(|(name, _)| !name.eq_ignore_ascii_case("Access-Control-Allow-Headers"));
            cors.push(("Access-Control-Allow-Headers".to_string(), requested.to_string()));
        }
        write_http(&mut stream, 204, "", &cors, b"", false);
        return Some(());
    }

    let body_text = String::from_utf8_lossy(&body).into_owned();
    let head_only = method == "HEAD";
    match api.handle(&method, &target, &headers, &body_text) {
        Some(response) => {
            let mut extra = cors;
            for (name, value) in response.headers {
                // We write our own length and close the connection.
                if name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("connection") {
                    continue;
                }
                // The handler may set its own CORS header; never send two.
                if extra.iter().any(|(existing, _)| existing.eq_ignore_ascii_case(&name)) {
                    continue;
                }
                extra.push((name, value));
            }
            write_http(&mut stream, response.status, "", &extra, response.body.as_bytes(), head_only);
        }
        None => write_http(&mut stream, 404, "text/plain", &cors, b"Not Found", head_only),
    }
    Some(())
}

fn local_request_allowed(headers: &Value, port: u16) -> bool {
    let header = |name: &str| headers.get(name).and_then(Value::as_str).unwrap_or("");
    let host_ok = |value: &str| {
        let value = value.trim().to_ascii_lowercase();
        let (host, got_port) = match value.rsplit_once(':') {
            Some((host, port)) => (host, port.parse::<u16>().ok()),
            None => (value.as_str(), None),
        };
        matches!(host, "127.0.0.1" | "localhost") && got_port == Some(port)
    };
    if !host_ok(header("host")) {
        return false;
    }
    let origin = header("origin");
    if origin.is_empty() {
        return true;
    }
    let Ok(url) = origin.parse::<tauri::Url>() else { return false };
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "tauri.localhost"))
}

fn cors_headers(origin: &str) -> Vec<(String, String)> {
    if origin.is_empty() {
        return Vec::new();
    }
    vec![
        ("Access-Control-Allow-Origin".to_string(), origin.to_string()),
        ("Vary".to_string(), "Origin".to_string()),
        ("Access-Control-Allow-Methods".to_string(), "GET, POST, OPTIONS".to_string()),
        ("Access-Control-Allow-Headers".to_string(), "Content-Type, Authorization".to_string()),
        ("Access-Control-Max-Age".to_string(), "600".to_string()),
    ]
}

fn write_http(
    stream: &mut TcpStream,
    status: u16,
    mime: &str,
    headers: &[(String, String)],
    body: &[u8],
    head_only: bool,
) {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "OK",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n",
        body.len()
    );
    if !mime.is_empty() {
        head.push_str(&format!("Content-Type: {mime}\r\n"));
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    if !head_only {
        let _ = stream.write_all(body);
    }
    let _ = stream.flush();
}

// ── stonic-media protocol (main.js registerMediaProtocol) ──────────────────

fn media_protocol_response(
    app: &AppHandle,
    request: &tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    // Packaged: <resources>/videos next to the exe. Development: the repo's
    // resources/videos (the exe runs from D:/fonix-target/debug).
    let mut media_dir = app.path().resource_dir().unwrap_or_default().join("videos");
    if !media_dir.is_dir() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new("."));
        media_dir = repo.join("resources").join("videos");
    }
    let raw = request.uri().to_string();
    // WebView2 exposes custom schemes as http://stonic-media.localhost/...
    let mapped = match raw.parse::<tauri::Url>() {
        Ok(url)
            if matches!(url.host_str(), Some("stonic-media" | "stonic-media.localhost")) =>
        {
            format!("{}://local{}", services::static_server::MEDIA_SCHEME, url.path())
        }
        _ => raw,
    };
    let status_body = match services::static_server::media_url_to_path(&mapped, &media_dir) {
        Ok(file) => match fs::read(&file) {
            // shortcut: whole file in memory, no Range requests; upgrade if
            // large videos ever ship with the app.
            Ok(bytes) => {
                return tauri::http::Response::builder()
                    .status(200)
                    .header("Content-Type", services::static_server::mime_type(&file))
                    .header("Cache-Control", "no-cache")
                    .body(bytes)
                    .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()));
            }
            Err(_) => (500, Vec::new()),
        },
        Err(status) => (status, Vec::new()),
    };
    tauri::http::Response::builder()
        .status(status_body.0)
        .body(status_body.1)
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}

// ── launch-at-login / auto-update settings ──────────────────────────────────

fn launch_at_login() -> services::launch_at_login::LaunchAtLogin {
    let exec = std::env::current_exe().unwrap_or_default();
    services::launch_at_login::LaunchAtLogin::new(
        &data_dir(),
        cfg!(not(debug_assertions)),
        &exec,
    )
}

fn auto_update_file() -> PathBuf {
    data_dir().join("auto_update.json")
}

fn auto_update_enabled() -> bool {
    fs::read_to_string(auto_update_file())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("enabled").and_then(Value::as_bool))
        .unwrap_or(true)
}

fn save_auto_update_enabled(enabled: bool) {
    let _ = fs::write(
        auto_update_file(),
        serde_json::to_string_pretty(&json!({ "enabled": enabled })).unwrap_or_default(),
    );
}

/// main.js `download-update` opens the website's download page.
fn download_update() -> Value {
    let url = format!("{}/download", services::local_api::get_api_base());
    match open_url(&url) {
        Ok(()) => json!({ "success": true, "url": url }),
        Err(error) => json!({ "success": false, "error": error }),
    }
}

#[cfg(windows)]
#[allow(non_snake_case)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(
        attrs: *mut std::os::raw::c_void,
        owner: i32,
        name: *const u16,
    ) -> isize;
    fn GetLastError() -> u32;
}

/// Named mutex = the single-instance lock. The handle is intentionally kept
/// for the whole process lifetime.
#[cfg(windows)]
fn already_running() -> bool {
    const ERROR_ALREADY_EXISTS: u32 = 183;
    let name: Vec<u16> = "Fonix_Gen1_SingleInstance"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr());
        if handle == 0 {
            return false;
        }
        GetLastError() == ERROR_ALREADY_EXISTS
    }
}

#[cfg(not(windows))]
fn already_running() -> bool {
    false
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[test]
    fn local_api_only_accepts_loopback_hosts_and_app_origins() {
        let ok = json!({ "host": "localhost:45678", "origin": "http://tauri.localhost" });
        assert!(local_request_allowed(&ok, 45678));
        assert!(local_request_allowed(&json!({ "host": "127.0.0.1:45678" }), 45678));
        assert!(!local_request_allowed(&json!({ "host": "evil.example:45678" }), 45678));
        assert!(!local_request_allowed(&json!({ "host": "localhost:45678", "origin": "https://evil.example" }), 45678));
        assert!(!local_request_allowed(&json!({ "host": "localhost:1" }), 45678));
    }
}
