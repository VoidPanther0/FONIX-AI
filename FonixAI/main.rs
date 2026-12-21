// FONIX Rust host: Tauri window + Electron-style IPC dispatcher.
// The Electron main process is being ported here channel by channel.
// Ported so far: window controls, paths, local key-value stores, system info,
// processes, clipboard, file read/search, folder/file pickers, image save,
// external links, vault and http-fetch.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use serde_json::{json, Value};
use tauri::WebviewWindow;

// Directory mirrors FONIX-GEN1/Fonix/main/. A Rust module cannot be named
// `main` (the crate root file is main.rs), so it is wired with an explicit path.
#[path = "main/mod.rs"]
mod electron_main;
mod services;

fn main() {
    // Only one Fonix runs at a time (main.js requestSingleInstanceLock).
    if already_running() {
        return;
    }
    // Same startup order as Electron: pin the data home, migrate, bootstrap.
    let _ = data_dir();
    let migrated = electron_main::bootstrap::fonix_migrate::migrate_fonix_data();
    if !migrated.is_empty() {
        println!("[Fonix] data migration: {}", migrated.join("; "));
    }
    let _ = electron_main::bootstrap::stonic_bootstrap::ensure_stonic_directories();

    let app = tauri::Builder::default()
        .setup(|_app| {
            // Phone PWA is served from the embedded pwa/ files.
            let _ = services::pwa_server::start();
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![ipc])
        .build(tauri::generate_context!())
        .expect("error while building FONIX");

    app.run(|_app_handle, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            if let Some(store) = CHAT_STORE.get() {
                store.flush_sync();
            }
        }
    });
}

/// Single entry point for `window.electronAPI.invoke(channel, ...args)`.
#[tauri::command]
fn ipc(window: WebviewWindow, channel: String, args: Vec<Value>) -> Value {
    dispatch(&window, &channel, &args)
}

fn dispatch(window: &WebviewWindow, channel: &str, args: &[Value]) -> Value {
    trace_ipc(channel);
    match channel {
        // ── paths / app info ────────────────────────────────────────────────
        "get-app-version" => json!(env!("CARGO_PKG_VERSION")),
        "get-documents-path" => json!(documents_dir().to_string_lossy()),
        "get-notes-path" => json!(data_dir().join("notes").to_string_lossy()),
        "get-stonic-data-path" => json!(data_dir().to_string_lossy()),

        // ── auth (local session store) ───────────────────────────────────────
        "get-stored-user" | "auth-get-stored" | "auth-get-profile" => {
            kv_read(channel).unwrap_or(Value::Null)
        }
        "auth-save" => {
            kv_write(channel, args.first().cloned().unwrap_or(Value::Null));
            json!({ "ok": true })
        }
        "auth-delete" => {
            kv_delete(channel);
            json!({ "ok": true })
        }
        "auth-logout-device" => {
            for key in ["auth-get-stored", "auth-get-profile", "get-stored-user"] {
                kv_delete(key);
            }
            json!({ "ok": true })
        }

        // ── onboarding / system ─────────────────────────────────────────────
        "onboarding:machine-scan" => machine_scan(),
        "onboarding:step" => {
            if let Some(step) = args.first() {
                kv_write("onboarding-step", step.clone());
            }
            kv_read("onboarding-step").unwrap_or(json!(0))
        }
        "get-detailed-system-info" => system_info(),
        "get-processes" => processes(),
        "kill-process" => kill_process(args),

        // ── window ──────────────────────────────────────────────────────────
        "window-control" => window_control(window, args),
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

        // ── updater / startup (updater not ported yet) ──────────────────────
        "check-for-updates" => json!({ "status": "not-available" }),
        "install-update" | "download-update" => {
            json!({ "success": false, "error": "UPDATER_UNAVAILABLE" })
        }
        "get-auto-update-enabled" => json!(false),
        "save-auto-update-enabled" => json!({ "ok": true }),
        "startup:get-launch" => {
            json!({ "success": true, "quiet": quiet_launch() && !QUIET_USED.load(Ordering::Relaxed) })
        }
        "startup:get-state" => json!({ "enabled": false }),
        "startup:set-enabled" => json!({ "ok": true }),
        "startup:used" => {
            QUIET_USED.store(true, Ordering::Relaxed);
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
        "initialize-vault" => json!(vault_dir().to_string_lossy()),
        "open-vault-folder" => open_vault(),
        "open-info-panel" | "close-info-panel" => json!({ "success": true }),
        "get-info-panel-data" => json!({ "success": true, "data": null }),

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
            electron_main::ipc::skills_handlers::handle(channel, args).unwrap_or(Value::Null)
        }

        // ── chat history (services/chat_store.rs) ───────────────────────────
        "save-chats" => json!(chat_store().save(args.first().unwrap_or(&Value::Null))),
        "load-chats" => chat_store().load(),

        // ── generic local stores (settings and similar channels) ────────────
        other if other.starts_with("save-") => {
            kv_write(other, args.first().cloned().unwrap_or(Value::Null));
            json!({ "ok": true })
        }
        other if other.starts_with("load-") => kv_read(other).unwrap_or_else(|| {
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
        }),
        other if other.starts_with("get-") && other.ends_with("-token") => {
            kv_read(other).unwrap_or(json!(""))
        }
        other if other.starts_with("set-") => {
            kv_write(other, args.first().cloned().unwrap_or(Value::Null));
            json!({ "ok": true })
        }
        other if other.starts_with("get-") => kv_read(other).unwrap_or(Value::Null),

        _ => electron_main::ipc::index::dispatch(channel).unwrap_or_else(|| {
            json!({ "ok": false, "error": format!("not implemented in Rust host yet: {channel}") })
        }),
    }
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
        "close" | "quit" => {
            let _ = window.close();
        }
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
    let mut cmd = std::process::Command::new("cmd");
    cmd.args(["/C", "start", "", url]);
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

    let mut cmd = std::process::Command::new("curl.exe");
    cmd.args([
        "-sS",
        "-L",
        "--max-time",
        "30",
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

// ── main.js lifecycle pieces ────────────────────────────────────────────────

static CHAT_STORE: OnceLock<std::sync::Arc<services::chat_store::ChatStore>> = OnceLock::new();
static QUIET_USED: AtomicBool = AtomicBool::new(false);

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
        use std::io::Write;
        let _ = f.write_all(line.as_bytes());
    }
}

/// Windows login / shortcut launch (main.js isQuietLaunch).
fn quiet_launch() -> bool {
    static QUIET: OnceLock<bool> = OnceLock::new();
    *QUIET.get_or_init(|| {
        std::env::args().any(|a| a == "--stonic-startup" || a == "--stonic-quiet-launch")
    })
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
