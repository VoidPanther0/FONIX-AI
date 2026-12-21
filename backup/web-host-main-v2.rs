// FONIX Rust host: serves the Vite UI and answers Electron-style IPC over HTTP.
// The Electron main process is being ported here channel by channel.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use include_dir::{include_dir, Dir};
use serde::Deserialize;
use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server};

static DIST: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/ui/dist");

#[derive(Deserialize)]
struct IpcCall {
    channel: String,
    #[serde(default)]
    args: Vec<Value>,
}

fn main() {
    let server = match Server::http("127.0.0.1:0") {
        Ok(server) => server,
        Err(err) => {
            eprintln!("FONIX: could not start local server: {err}");
            std::process::exit(1);
        }
    };
    let port = match server.server_addr().to_ip() {
        Some(addr) => addr.port(),
        None => {
            eprintln!("FONIX: no local port");
            std::process::exit(1);
        }
    };
    let url = format!("http://127.0.0.1:{port}/");
    println!("FONIX running at {url}");
    open_window(&url);

    for request in server.incoming_requests() {
        handle(request);
    }
}

fn handle(mut request: Request) {
    let url = request.url().split('?').next().unwrap_or("/").to_string();

    if request.method() == &Method::Post && url == "/ipc" {
        let mut body = String::new();
        if request.as_reader().read_to_string(&mut body).is_err() {
            respond_json(request, json!({ "__ipc_error": "could not read request body" }));
            return;
        }
        let reply = match serde_json::from_str::<IpcCall>(&body) {
            Ok(call) => dispatch(&call.channel, &call.args),
            Err(err) => json!({ "__ipc_error": format!("bad IPC payload: {err}") }),
        };
        respond_json(request, reply);
        return;
    }

    let rel = if url == "/" { "index.html" } else { url.trim_start_matches('/') };
    if let Some(file) = DIST.get_file(rel) {
        respond_file(request, rel, file.contents());
    } else if Path::new(rel).extension().is_none() {
        // SPA fallback.
        match DIST.get_file("index.html") {
            Some(file) => respond_file(request, "index.html", file.contents()),
            None => respond_404(request),
        }
    } else {
        respond_404(request);
    }
}

fn respond_file(request: Request, path: &str, bytes: &[u8]) {
    let header = Header::from_bytes(&b"Content-Type"[..], mime(path).as_bytes()).unwrap();
    let _ = request.respond(Response::from_data(bytes.to_vec()).with_header(header));
}

fn respond_json(request: Request, value: Value) {
    let header = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
    let _ = request.respond(Response::from_string(value.to_string()).with_header(header));
}

fn respond_404(request: Request) {
    let _ = request.respond(Response::from_string("not found").with_status_code(404));
}

fn mime(path: &str) -> &'static str {
    match Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "wasm" => "application/wasm",
        "map" => "application/json",
        _ => "application/octet-stream",
    }
}

fn open_window(url: &str) {
    #[cfg(target_os = "windows")]
    {
        let candidates = [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ];
        for exe in candidates {
            if Path::new(exe).exists() {
                let profile = data_dir().join("browser");
                let _ = fs::create_dir_all(&profile);
                let _ = Command::new(exe)
                    .arg(format!("--app={url}"))
                    .arg("--window-size=1366,768")
                    .arg("--autoplay-policy=no-user-gesture-required")
                    .arg(format!("--user-data-dir={}", profile.display()))
                    .arg("--no-first-run")
                    .arg("--no-default-browser-check")
                    .spawn();
                return;
            }
        }
        let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(url).spawn();
    }
}

fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("FONIX-AI");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn documents_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(data_dir)
        .join("Documents")
}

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

fn dispatch(channel: &str, args: &[Value]) -> Value {
    match channel {
        "get-app-version" => json!(env!("CARGO_PKG_VERSION")),
        "get-documents-path" => json!(documents_dir().to_string_lossy()),
        "get-notes-path" => json!(data_dir().join("notes").to_string_lossy()),
        "get-stonic-data-path" => json!(data_dir().to_string_lossy()),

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

        "onboarding:machine-scan" => machine_scan(),
        "onboarding:step" => {
            if let Some(step) = args.first() {
                kv_write("onboarding-step", step.clone());
            }
            kv_read("onboarding-step").unwrap_or(json!(0))
        }
        "get-detailed-system-info" => system_info(),

        // The UI runs in a browser app window, so native window actions are no-ops.
        "minimize-window" | "close-window" | "window-control" => json!({ "ok": true }),

        "check-for-updates" => json!({ "ok": true, "updateAvailable": false }),
        "install-update" => json!({ "ok": true }),
        "get-auto-update-enabled" => json!(false),
        "save-auto-update-enabled" => json!({ "ok": true }),
        "startup:get-launch" | "startup:get-state" => json!({ "enabled": false }),
        "startup:set-enabled" | "startup:used" => json!({ "ok": true }),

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

        _ => json!({ "ok": false, "error": format!("not implemented in Rust host yet: {channel}") }),
    }
}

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
