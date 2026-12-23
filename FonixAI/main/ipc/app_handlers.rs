// Port of FONIX-GEN1/Fonix/main/ipc/app-handlers.js account/auth part.
//
// Sign-in: `auth-start-callback-server` builds the PKCE login URL exactly like
// the Electron app (the UI opens it in the browser). The browser returns to
// `fonix://auth?ticket=..&state=..`; this host owns that protocol registration,
// forwards second-instance links to the running window, exchanges the ticket
// for the device session and emits `auth-callback-received` to the UI.
//
// Session data uses the same DPAPI-protected `fonix-session.json` as Electron,
// so a login made in either app is visible to the other.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};
use tauri::{AppHandle, Emitter, Manager};

use crate::services::account_profile;
use crate::services::key_store;
use crate::services::local_api;
use crate::services::machine_id;
use crate::services::session_store::{ObjectStore, SessionStore};

const LOGIN_TTL_MS: u64 = 10 * 60 * 1000;
const DEEP_LINK_PORT_FILE: &str = "deep-link.port";
const MAX_DEEP_LINK_LEN: usize = 4096;

struct PendingLogin {
    verifier: String,
    state: String,
    expires: u64,
}

static PENDING_LOGIN: Mutex<Option<PendingLogin>> = Mutex::new(None);
static REFRESH_LOCK: Mutex<()> = Mutex::new(());
static LAST_APPROVED: AtomicBool = AtomicBool::new(false);
/// True once the server gave a real entitlement answer in this run.
static ACCESS_CHECKED: AtomicBool = AtomicBool::new(false);

struct KeyStoreStore;

impl ObjectStore for KeyStoreStore {
    fn read_object(&self, file: &Path) -> Option<Value> {
        key_store::read_object(file)
    }

    fn write_object(&self, file: &Path, value: &Value) -> Result<(), String> {
        key_store::write_object(file, value);
        Ok(())
    }
}

fn session_store() -> SessionStore {
    SessionStore::with_store(crate::data_dir(), Box::new(KeyStoreStore))
}

fn current_session() -> Option<Value> {
    session_store().read()
}

fn save_session(value: &Value) -> bool {
    session_store().write(value).is_ok()
}

/// Clear the local session and best-effort revoke the device token.
fn clear_session() {
    let old = current_session();
    if let Some(token) = old
        .as_ref()
        .and_then(|session| session.get("access_token"))
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
    {
        std::thread::spawn(move || {
            let _ = worker_request(
                "/api/auth/app/logout",
                &json!({ "method": "POST", "token": token, "body": {} }),
            );
        });
    }
    session_store().clear();
}

pub fn handle(channel: &str, args: &[Value]) -> Option<Value> {
    match channel {
        "auth-start-callback-server" => Some(start_google_login()),
        "auth-stop-callback-server" => Some(stop_callback_server()),
        "auth-get-stored" => Some(auth_get_stored()),
        "auth-save" => Some(auth_save(args)),
        "auth-get-profile" => Some(auth_get_profile()),
        "auth-delete" | "auth-logout-device" => Some(clear_and_revoke()),
        "access-check" | "access-get-envelope" => Some(access_safe()),
        "license-passed" => Some(json!(
            access_envelope().get("approved").and_then(Value::as_bool) == Some(true)
        )),
        "license-activate" => Some(license_activate(args)),
        "license-status" => Some(license_status()),
        "stonic-cloud-token" => Some(cloud_token()),
        "stonic-cloud-device-key-get" => Some(device_key_get()),
        "stonic-cloud-device-key-save" => Some(device_key_save(args)),
        "stonic-cloud-device-key-clear" => Some(device_key_clear()),
        "get-stored-user" => Some(stored_user()),
        "fetch-dashboard-data" => Some(json!({ "success": true, "data": {} })),
        "register-vertex-token" => Some(register_vertex_token(args)),
        "get-openrouter-models" => Some(openrouter_models()),
        "mcp-list" | "mcp-add" | "mcp-remove" | "mcp-test" => Some(mcp_handle(channel, args)),
        _ => None,
    }
}

// -- misc app channels (Electron app-handlers.js) ---------------------------

fn json_file_read(file: &Path, fallback: Value) -> Value {
    fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(fallback)
}

/// jsonWrite: pretty JSON through a temp file, so a crash mid-write does not
/// truncate the registry.
fn json_file_write(file: &Path, value: &Value) -> bool {
    let Some(parent) = file.parent() else { return false };
    if fs::create_dir_all(parent).is_err() {
        return false;
    }
    let Ok(text) = serde_json::to_string_pretty(value) else { return false };
    let tmp = file.with_file_name(format!(
        "{}.tmp",
        file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    ));
    if fs::write(&tmp, text).is_err() {
        return false;
    }
    fs::rename(&tmp, file).is_ok()
}

/// pickString: a plain string, or the first of these fields on an object.
fn pick_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Object(map)) => ["token", "value", "apiKey", "key"]
            .iter()
            .find_map(|key| map.get(*key).and_then(Value::as_str))
            .map(|text| text.trim().to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// `get-stored-user`: the saved profile, with the signed-in account's email
/// (and name when the profile has none) merged in; null when there is neither.
fn stored_user() -> Value {
    let mut profile = match json_file_read(&crate::data_dir().join("user_profile.json"), json!({})) {
        Value::Object(map) => Value::Object(map),
        _ => json!({}),
    };
    let session = current_session();
    let user = session
        .as_ref()
        .and_then(|session| session.get("user"))
        .filter(|user| user.is_object());
    let Some(user) = user else {
        return if profile.as_object().map(|map| map.is_empty()).unwrap_or(true) {
            Value::Null
        } else {
            profile
        };
    };
    let email = user.get("email").and_then(Value::as_str).unwrap_or("");
    let token = session
        .as_ref()
        .and_then(|session| session.get("access_token"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let from_auth = account_profile::profile_from_auth(&json!({ "email": email, "token": token }));
    let profile_name = profile
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    let name = profile_name
        .or_else(|| from_auth.get("name").and_then(Value::as_str).map(str::to_string))
        .or_else(|| {
            user.get("user_metadata")
                .and_then(|meta| meta.get("full_name"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    if let Some(map) = profile.as_object_mut() {
        map.insert("email".to_string(), json!(email));
        map.insert("name".to_string(), json!(name));
    }
    profile
}

/// `register-vertex-token`: the token goes to vertex_token.json, like Electron.
fn register_vertex_token(args: &[Value]) -> Value {
    let token = pick_string(args.first());
    json_file_write(
        &crate::data_dir().join("vertex_token.json"),
        &json!({ "token": token, "updatedAt": now_ms() }),
    );
    json!({ "success": true })
}

/// The saved provider token: `gemini-token`, falling back to the old full
/// channel name `get-gemini-token`.
fn saved_token(base: &str) -> String {
    crate::kv_read(base)
        .or_else(|| crate::kv_read(&format!("get-{base}")))
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// `get-openrouter-models`: the OpenRouter model list, or `{ error }`.
fn openrouter_models() -> Value {
    let token = saved_token("openrouter-token");
    if token.is_empty() {
        return json!({ "error": "OpenRouter Key missing" });
    }
    let response = crate::http_fetch(&[json!({
        "url": "https://openrouter.ai/api/v1/models",
        "method": "GET",
        "headers": {
            "Authorization": format!("Bearer {token}"),
            "HTTP-Referer": "http://localhost:45678",
            "X-Title": "Fonix",
        },
    })]);
    if response.get("success").and_then(Value::as_bool) != Some(true) {
        let why = response
            .get("error")
            .and_then(Value::as_str)
            .filter(|why| !why.is_empty())
            .unwrap_or("Could not reach OpenRouter");
        return json!({ "error": why });
    }
    let text = response.get("data").and_then(Value::as_str).unwrap_or("");
    match serde_json::from_str::<Value>(text) {
        Ok(data) => data,
        Err(error) => json!({ "error": format!("OpenRouter returned invalid JSON: {error}") }),
    }
}

// -- MCP registry (plain JSON in the user-data folder, like Electron) --------

fn mcp_file() -> std::path::PathBuf {
    crate::data_dir().join("mcp_servers.json")
}

fn mcp_servers() -> Vec<Value> {
    match json_file_read(&mcp_file(), json!([])) {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

fn mcp_name(item: &Value) -> String {
    item.get("name")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn mcp_handle(channel: &str, args: &[Value]) -> Value {
    match channel {
        "mcp-list" => json!(mcp_servers()),
        "mcp-add" => {
            let entry = args.first().filter(|value| value.is_object()).cloned().unwrap_or_else(|| json!({}));
            let name = mcp_name(&entry);
            if name.is_empty() {
                return json!({ "success": false, "error": "A server name is required." });
            }
            let mut servers: Vec<Value> = mcp_servers().into_iter().filter(|item| mcp_name(item) != name).collect();
            servers.push(entry);
            json_file_write(&mcp_file(), &json!(servers));
            json!({ "success": true, "servers": servers })
        }
        "mcp-remove" => {
            let name = pick_string(args.first());
            let servers: Vec<Value> = mcp_servers().into_iter().filter(|item| mcp_name(item) != name).collect();
            json_file_write(&mcp_file(), &json!(servers));
            json!({ "success": true, "servers": servers })
        }
        "mcp-test" => mcp_test(args.first()),
        _ => Value::Null,
    }
}

/// `command` on PATH (with PATHEXT), like Electron's shallow check.
fn command_on_path(command: &str) -> bool {
    if Path::new(command).exists() {
        return true;
    }
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".EXE;.CMD;.BAT".to_string())
        .split(';')
        .map(|ext| ext.to_ascii_lowercase())
        .collect();
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| {
        if dir.as_os_str().is_empty() {
            return false;
        }
        dir.join(command).exists()
            || exts.iter().any(|ext| dir.join(format!("{command}{ext}")).exists())
    })
}

/// Shallow check: a url server is fetched once, a command server only has to
/// exist on PATH (it is not launched).
fn mcp_test(value: Option<&Value>) -> Value {
    let name = pick_string(value);
    let stored = mcp_servers().into_iter().find(|item| mcp_name(item) == name);
    let entry = stored.or_else(|| value.filter(|value| value.is_object()).cloned());
    let Some(entry) = entry else {
        return json!({ "success": false, "error": "MCP server not found." });
    };
    let url = entry.get("url").and_then(Value::as_str).unwrap_or("");
    if !url.is_empty() {
        let response = crate::http_fetch(&[json!({ "url": url, "method": "GET", "timeoutSec": 5 })]);
        if response.get("success").and_then(Value::as_bool) == Some(true) {
            let status = response.get("status").and_then(Value::as_u64).unwrap_or(0);
            return json!({ "success": true, "message": format!("Reachable (HTTP {status}).") });
        }
        let why = response
            .get("error")
            .and_then(Value::as_str)
            .filter(|why| !why.is_empty())
            .unwrap_or("network error");
        return json!({ "success": false, "error": format!("Cannot reach {url}: {why}") });
    }
    let command = entry.get("command").and_then(Value::as_str).unwrap_or("");
    if command.is_empty() {
        return json!({ "success": false, "error": "No command or url configured." });
    }
    if command_on_path(command) {
        json!({ "success": true, "message": "Command found (server was not launched)." })
    } else {
        json!({ "success": false, "error": format!("Command not found: {command}") })
    }
}

fn clear_and_revoke() -> Value {
    clear_session();
    if let Ok(mut pending) = PENDING_LOGIN.lock() {
        *pending = None;
    }
    json!({ "success": true })
}

fn access_safe() -> Value {
    access_envelope()
}

fn cloud_token() -> Value {
    let Some(current) = ensure_fresh_session() else {
        return json!({ "success": false, "error": "Not signed in." });
    };
    let token = current.get("access_token").and_then(Value::as_str).unwrap_or("");
    if token.is_empty() {
        return json!({ "success": false, "error": "Not signed in." });
    }
    let refresh = current.get("refresh_token").and_then(Value::as_str).unwrap_or("");
    let email = current
        .get("user")
        .and_then(|user| user.get("email"))
        .and_then(Value::as_str)
        .unwrap_or("");
    json!({
        "success": true,
        "token": token,
        "refreshToken": refresh,
        "baseUrl": local_api::get_api_base(),
        "email": email,
    })
}

fn device_info() -> (String, String) {
    let data_dir = crate::data_dir();
    let raw = machine_id::get_machine_id(Some(data_dir.as_path()));
    let device_id = if raw.is_empty() {
        String::new()
    } else {
        safe_device_id(&raw)
    };
    let name = std::env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "This PC".to_string());
    let device_name: String = name.chars().take(80).collect();
    (device_id, device_name)
}

fn license_activate(args: &[Value]) -> Value {
    let key = args
        .first()
        .and_then(|payload| match payload {
            Value::Object(map) => map.get("key"),
            Value::String(_) => Some(payload),
            _ => None,
        })
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let key_ok = key.len() >= 8
        && key.len() <= 64
        && key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !key_ok {
        return json!({
            "success": false,
            "ok": false,
            "code": "invalid_key",
            "message": "That license key is not valid. Check it and try again.",
        });
    }
    let Some(current) = ensure_fresh_session() else {
        return json!({
            "success": false,
            "ok": false,
            "code": "not_signed_in",
            "message": "Please sign in again.",
        });
    };
    let token = current
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    if token.is_empty() {
        return json!({
            "success": false,
            "ok": false,
            "code": "not_signed_in",
            "message": "Please sign in again.",
        });
    }
    let (device_id, device_name) = device_info();
    if device_id.is_empty() {
        return json!({
            "success": false,
            "ok": false,
            "code": "no_device",
            "message": "Could not read this PC's device id.",
        });
    }
    let r = worker_request(
        "/api/license/activate",
        &json!({
            "method": "POST",
            "token": token,
            "body": { "key": key, "deviceId": device_id, "deviceName": device_name },
        }),
    );
    let status = r.get("status").and_then(Value::as_u64).unwrap_or(0);
    let d = r.get("data").filter(|d| d.is_object());
    if let Some(code) = d.and_then(|d| d.get("code")).and_then(Value::as_str) {
        let ok = d.and_then(|d| d.get("ok")).and_then(Value::as_bool) == Some(true);
        return json!({
            "success": ok,
            "ok": ok,
            "code": code,
            "plan": d.and_then(|d| d.get("plan")).cloned().filter(|p| !p.is_null()).unwrap_or(Value::Null),
            "message": d.and_then(|d| d.get("message")).and_then(Value::as_str).unwrap_or(""),
        });
    }
    if status == 0 {
        return json!({
            "success": false,
            "ok": false,
            "code": "network",
            "message": "Could not reach the Fonix server.",
        });
    }
    json!({
        "success": false,
        "ok": false,
        "code": "unavailable",
        "message": "Activation is not available right now. Please try again later.",
    })
}

fn license_status() -> Value {
    let (device_id, device_name) = device_info();
    let base = json!({
        "success": false,
        "active": false,
        "deviceMatch": false,
        "deviceId": device_id,
        "deviceName": device_name,
        "device": { "id": device_id, "name": device_name },
    });
    let Some(current) = ensure_fresh_session() else { return base };
    let token = current
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    if token.is_empty() || device_id.is_empty() {
        return base;
    }
    let path = format!("/api/license/status?deviceId={}", url_encode(&device_id));
    let r = worker_request(&path, &json!({ "token": token }));
    if r.get("ok").and_then(Value::as_bool) != Some(true) {
        return base;
    }
    let Some(d) = r.get("data").filter(|d| d.is_object()) else {
        return base;
    };
    let name = d
        .get("deviceName")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| device_name.clone());
    json!({
        "success": true,
        "active": d.get("active").and_then(Value::as_bool) == Some(true),
        "deviceMatch": d.get("deviceMatch").and_then(Value::as_bool) == Some(true),
        "plan": d.get("plan").cloned().filter(|p| !p.is_null()).unwrap_or(Value::Null),
        "keyHint": d.get("keyHint").cloned().filter(|k| !k.is_null()).unwrap_or(Value::Null),
        "licenseKey": d.get("licenseKey").and_then(Value::as_str).map(|k| json!(k)).unwrap_or(Value::Null),
        "deviceId": device_id,
        "deviceName": name,
        "device": { "id": device_id, "name": name },
        "expiresAt": d.get("expiresAt").and_then(Value::as_str).map(|v| json!(v)).unwrap_or(Value::Null),
        "daysLeft": d.get("daysLeft").filter(|v| v.is_number()).cloned().unwrap_or(Value::Null),
        "durationDays": d.get("durationDays").filter(|v| v.is_number()).cloned().unwrap_or(Value::Null),
        "expired": d.get("expired").and_then(Value::as_bool) == Some(true),
        "lifetime": d.get("lifetime").and_then(Value::as_bool) == Some(true),
        "bound": d.get("bound").and_then(Value::as_bool) == Some(true),
    })
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn device_key_file() -> std::path::PathBuf {
    crate::data_dir().join("device_key.json")
}

fn device_key_get() -> Value {
    let data = fs::read_to_string(device_key_file())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_else(|| json!({}));
    json!({
        "success": true,
        "key": data.get("key").and_then(Value::as_str).unwrap_or(""),
        "deviceId": data.get("deviceId").and_then(Value::as_str).unwrap_or(""),
    })
}

fn device_key_save(args: &[Value]) -> Value {
    let payload = args.first().and_then(Value::as_object);
    let key = payload
        .and_then(|p| p.get("key").and_then(Value::as_str).or_else(|| p.get("deviceKey").and_then(Value::as_str)))
        .unwrap_or("");
    let device_id = payload
        .and_then(|p| p.get("deviceId"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let file = device_key_file();
    if let Some(parent) = file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(
        file,
        serde_json::to_string_pretty(&json!({ "key": key, "deviceId": device_id })).unwrap_or_default(),
    );
    json!({ "success": true })
}

fn device_key_clear() -> Value {
    let _ = fs::remove_file(device_key_file());
    json!({ "success": true })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// OS randomness is a platform API, not a crate: bcrypt on Windows, /dev/urandom elsewhere.
mod os_random {
    #[cfg(windows)]
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: usize, buffer: *mut u8, length: u32, flags: u32) -> i32;
    }

    #[cfg(windows)]
    pub fn fill(buf: &mut [u8]) -> bool {
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        unsafe {
            BCryptGenRandom(0, buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) == 0
        }
    }

    #[cfg(not(windows))]
    pub fn fill(buf: &mut [u8]) -> bool {
        use std::io::Read;
        match std::fs::File::open("/dev/urandom") {
            Ok(mut file) => file.read_exact(buf).is_ok(),
            Err(_) => false,
        }
    }
}

fn random_bytes(len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; len];
    if os_random::fill(&mut buf) { Some(buf) } else { None }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// base64url without padding, like the JS `b64url`.
fn b64url(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(B64[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(B64[n as usize & 63] as char);
        }
    }
    out.replace('+', "-").replace('/', "_")
}

/// SHA-256 through the existing pure implementation in machine_id.
fn sha256(data: &[u8]) -> Vec<u8> {
    machine_id::sha256_hex(data)
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap_or("0"), 16).unwrap_or(0))
        .collect()
}

/// `auth-start-callback-server`: create the verifier/state, remember them, and
/// return the URL the UI opens. Same shape as the JS: `{ success, loginUrl, port }`.
pub fn start_google_login() -> Value {
    let Some(verifier) = random_bytes(48).map(|bytes| b64url(&bytes)) else {
        return json!({ "success": false, "error": "Could not start sign-in." });
    };
    let challenge = b64url(&sha256(verifier.as_bytes()));
    let Some(state) = random_bytes(24).map(|bytes| b64url(&bytes)) else {
        return json!({ "success": false, "error": "Could not start sign-in." });
    };
    if let Ok(mut pending) = PENDING_LOGIN.lock() {
        *pending = Some(PendingLogin {
            verifier,
            state: state.clone(),
            expires: now_ms().saturating_add(LOGIN_TTL_MS),
        });
    }
    let login_url = format!(
        "{}/api/auth/app/start?challenge={}&state={}",
        local_api::get_api_base(),
        challenge,
        state
    );
    json!({ "success": true, "loginUrl": login_url, "port": 0 })
}

/// `auth-stop-callback-server`: the JS closes the login window; here it just
/// forgets the pending login (one shot).
pub fn stop_callback_server() -> Value {
    if let Ok(mut pending) = PENDING_LOGIN.lock() {
        *pending = None;
    }
    json!({ "success": true })
}

// -- Worker HTTP (curl.exe ships with Windows) -------------------------------

fn worker_request(pathname: &str, options: &Value) -> Value {
    let url = format!(
        "{}{}",
        local_api::get_api_base().trim_end_matches('/'),
        pathname
    );
    let method = options
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let body_text = match options.get("body") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(other) => Some(other.to_string()),
    };

    let mut cmd = Command::new("curl.exe");
    cmd.args([
        "-sS",
        "-L",
        "--max-time",
        "30",
        "-X",
        method.as_str(),
        "-w",
        "\n__STATUS__%{http_code}",
    ]);
    let mut has_content_type = false;
    if let Some(headers) = options.get("headers").and_then(Value::as_object) {
        for (key, value) in headers {
            if let Some(value) = value.as_str() {
                if key.eq_ignore_ascii_case("content-type") {
                    has_content_type = true;
                }
                cmd.arg("-H").arg(format!("{key}: {value}"));
            }
        }
    }
    if body_text.is_some() && !has_content_type {
        cmd.arg("-H").arg("Content-Type: application/json");
    }
    if let Some(token) = options
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
    {
        cmd.arg("-H").arg(format!("Authorization: Bearer {token}"));
    }
    if let Some(text) = body_text {
        cmd.arg("--data-binary").arg(text);
    }
    cmd.arg(&url);
    crate::hide_console(&mut cmd);

    match cmd.output() {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout);
            let (data_text, status) = match text.rsplit_once("\n__STATUS__") {
                Some((data, status)) => (data.to_string(), status.trim().parse::<u16>().unwrap_or(0)),
                None => (text.to_string(), 0),
            };
            if status == 0 && !out.status.success() {
                return json!({
                    "ok": false,
                    "status": 0,
                    "data": null,
                    "error": String::from_utf8_lossy(&out.stderr).trim().to_string(),
                });
            }
            let data: Value = serde_json::from_str(&data_text).unwrap_or(Value::Null);
            let ok = (200..300).contains(&status);
            let error = if ok {
                String::new()
            } else {
                data.get("message")
                    .and_then(Value::as_str)
                    .or_else(|| data.get("error").and_then(Value::as_str))
                    .or_else(|| {
                        data.get("error")
                            .and_then(Value::as_object)
                            .and_then(|err| err.get("message"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("")
                    .to_string()
            };
            json!({ "ok": ok, "status": status, "data": data, "error": error })
        }
        Err(e) => json!({ "ok": false, "status": 0, "data": null, "error": e.to_string() }),
    }
}

// -- session / entitlement ---------------------------------------------------

fn session_from_auth_response(data: &Value, now: u64) -> Option<Value> {
    let access = data
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())?;
    let refresh = data.get("refresh_token").and_then(Value::as_str).unwrap_or("");
    let expires_in = data
        .get("expires_in")
        .and_then(Value::as_f64)
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .unwrap_or(3600.0);
    let expires_at = now.saturating_add((expires_in * 1000.0) as u64);
    let user = data.get("user").cloned().unwrap_or(Value::Null);
    Some(json!({
        "access_token": access,
        "refresh_token": refresh,
        "expires_at": expires_at,
        "user": user,
    }))
}

fn ensure_fresh_session() -> Option<Value> {
    // Refresh tokens rotate; two parallel refreshes would invalidate each other.
    let _refresh_guard = REFRESH_LOCK.lock().ok();
    let current = current_session()?;
    let token = current.get("access_token").and_then(Value::as_str).unwrap_or("");
    if token.is_empty() {
        return None;
    }
    let now = now_ms();
    let expires = current.get("expires_at").and_then(Value::as_u64).unwrap_or(0);
    if expires > 0 && expires.saturating_sub(now) > 120_000 {
        return Some(current);
    }
    let refresh = current.get("refresh_token").and_then(Value::as_str).unwrap_or("");
    if refresh.is_empty() {
        return Some(current);
    }

    let r = worker_request(
        "/api/auth/app/refresh",
        &json!({ "method": "POST", "body": { "refresh_token": refresh } }),
    );
    if r.get("ok").and_then(Value::as_bool) != Some(true) {
        let status = r.get("status").and_then(Value::as_u64).unwrap_or(0);
        // Only a real "token is dead" answer signs the user out.
        if matches!(status, 400 | 401 | 403) {
            clear_session();
            return None;
        }
        return Some(current);
    }
    let Some(data) = r.get("data").and_then(|d| d.get("session")).and_then(Value::as_object) else {
        return Some(current);
    };
    let data_value = Value::Object(data.clone());
    let Some(mut next) = session_from_auth_response(&data_value, now) else {
        return Some(current);
    };
    if let Some(map) = next.as_object_mut() {
        if map.get("user").map(|u| u.is_null()).unwrap_or(true) {
            if let Some(user) = current.get("user") {
                map.insert("user".to_string(), user.clone());
            }
        }
        if map.get("refresh_token").and_then(Value::as_str).unwrap_or("").is_empty() {
            if let Some(token) = current.get("refresh_token") {
                map.insert("refresh_token".to_string(), token.clone());
            }
        }
    }
    if save_session(&next) {
        Some(next)
    } else {
        Some(current)
    }
}

fn valid_device_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else { return false };
    if !first.is_ascii_alphanumeric() || !(6..=128).contains(&id.len()) {
        return false;
    }
    id.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

fn safe_device_id(id: &str) -> String {
    if valid_device_id(id) {
        id.to_string()
    } else {
        machine_id::sha256_hex(id.as_bytes())
    }
}

fn as_object_or(value: Option<&Value>, fallback: Value) -> Value {
    match value {
        Some(value) if value.is_object() => value.clone(),
        _ => fallback,
    }
}

fn as_array_or(value: Option<&Value>) -> Value {
    match value {
        Some(value) if value.is_array() => value.clone(),
        _ => json!([]),
    }
}

fn access_envelope() -> Value {
    let Some(current) = ensure_fresh_session() else {
        LAST_APPROVED.store(false, Ordering::Relaxed);
        return json!({ "success": false, "approved": false, "error": "Not signed in." });
    };
    let Some(user) = current.get("user").filter(|user| user.is_object()) else {
        LAST_APPROVED.store(false, Ordering::Relaxed);
        return json!({ "success": false, "approved": false, "error": "Not signed in." });
    };

    let data_dir = crate::data_dir();
    let device = machine_id::get_machine_id(Some(data_dir.as_path()));
    let mut path = "/api/me/entitlement".to_string();
    let mut headers = Map::new();
    if !device.is_empty() {
        path.push_str(&format!("?deviceId={}", safe_device_id(&device)));
        headers.insert("X-Stonic-Device".to_string(), json!(device));
    }
    let token = current.get("access_token").and_then(Value::as_str).unwrap_or("");
    let r = worker_request(
        &path,
        &json!({ "token": token, "headers": Value::Object(headers) }),
    );
    let ok = r.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let data = r.get("data").filter(|data| data.is_object());
    let Some(ent) = data.filter(|_| ok) else {
        LAST_APPROVED.store(false, Ordering::Relaxed);
        let status = r.get("status").and_then(Value::as_u64).unwrap_or(0);
        let why = if status == 401 {
            "Please sign in again.".to_string()
        } else if status == 0 {
            "Could not reach the Fonix server.".to_string()
        } else {
            format!("Server said {status}.")
        };
        return json!({
            "success": false,
            "approved": false,
            "error": format!("Could not check your plan. {why}"),
        });
    };

    let approved = ent.get("approved").and_then(Value::as_bool) == Some(true);
    LAST_APPROVED.store(approved, Ordering::Relaxed);
    ACCESS_CHECKED.store(true, Ordering::Relaxed);
    let plan = ent
        .get("plan")
        .and_then(Value::as_str)
        .filter(|plan| !plan.is_empty())
        .map(|plan| json!(plan))
        .unwrap_or(Value::Null);
    let status = ent
        .get("status")
        .and_then(Value::as_str)
        .filter(|status| !status.is_empty())
        .unwrap_or("none");
    let period_end = ent.get("periodEnd").cloned().unwrap_or(Value::Null);
    let email = ent
        .get("email")
        .and_then(Value::as_str)
        .filter(|email| !email.is_empty())
        .or_else(|| user.get("email").and_then(Value::as_str))
        .unwrap_or("");
    let byok = ent.get("byok").and_then(Value::as_bool).unwrap_or(true);
    let cloud = as_object_or(
        ent.get("cloud"),
        json!({ "active": false, "includedWithLifetime": false, "lastPlan": null }),
    );
    let limits = match ent.get("limits") {
        Some(value) if !value.is_null() => value.clone(),
        _ => Value::Null,
    };
    let models = as_array_or(ent.get("models"));
    let plans = as_array_or(ent.get("plans"));
    let device = as_object_or(ent.get("device"), json!({ "current": true }));

    json!({
        "success": true,
        "approved": approved,
        "plan": plan,
        "status": status,
        "periodEnd": period_end,
        "email": email,
        "license": {
            "plan": plan,
            "status": status,
            "periodEnd": period_end,
            "includedWithLifetime": plan.as_str() == Some("lifetime"),
            "byok": byok,
        },
        "cloud": cloud,
        "limits": limits,
        "models": models,
        "plans": plans,
        "device": device,
    })
}

/// Cloud state and gateway access for the voice engine (voice_beta_manager):
/// the login token plus the entitlement answer, never a provider key.
/// `fresh` asks the server now (start); otherwise the last answer is reused.
pub fn cloud_session(fresh: bool) -> Value {
    let gateway = crate::services::local_api::get_api_base();
    let Some(current) = ensure_fresh_session() else {
        return json!({ "signedIn": false, "active": false, "gateway": gateway, "token": "" });
    };
    let token = current.get("access_token").and_then(Value::as_str).unwrap_or("");
    let signed_in = !token.is_empty();
    let active = signed_in
        && if fresh {
            access_envelope()
                .get("cloud")
                .and_then(|cloud| cloud.get("active"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        } else {
            LAST_APPROVED.load(Ordering::Relaxed)
        };
    json!({ "signedIn": signed_in, "active": active, "gateway": gateway, "token": token })
}

/// False only when the last real entitlement answer said "not approved";
/// before any answer this run the app stays usable, as before.
pub fn access_allowed() -> bool {
    !ACCESS_CHECKED.load(Ordering::Relaxed) || LAST_APPROVED.load(Ordering::Relaxed)
}

fn auth_get_stored() -> Value {
    let Some(current) = current_session() else { return Value::Null };
    let Some(user) = current.get("user").and_then(Value::as_object) else { return Value::Null };
    let Some(email) = user.get("email").and_then(Value::as_str).filter(|email| !email.is_empty()) else {
        return Value::Null;
    };
    let token = current.get("access_token").and_then(Value::as_str).unwrap_or("");
    let refresh = current.get("refresh_token").and_then(Value::as_str).unwrap_or("");
    json!({
        "email": email,
        "token": token,
        "refreshToken": refresh,
        "hasRefreshToken": !refresh.is_empty(),
        "approved": LAST_APPROVED.load(Ordering::Relaxed),
        "userId": user.get("id").cloned().unwrap_or(Value::Null),
    })
}

fn auth_save(args: &[Value]) -> Value {
    let mut current = current_session().unwrap_or_else(|| json!({}));
    if let Some(payload) = args.first().and_then(Value::as_object) {
        if let Some(map) = current.as_object_mut() {
            for (key, value) in payload {
                map.insert(key.clone(), value.clone());
            }
            if let Some(token) = payload.get("token").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                map.insert("access_token".to_string(), json!(token));
            }
            if let Some(refresh) = payload
                .get("refreshToken")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            {
                map.insert("refresh_token".to_string(), json!(refresh));
            }
        }
    }
    save_session(&current);
    json!({ "success": true })
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn auth_get_profile() -> Value {
    let Some(current) = current_session() else { return Value::Null };
    let Some(user) = current.get("user").and_then(Value::as_object) else { return Value::Null };
    let Some(email) = user.get("email").and_then(Value::as_str).filter(|email| !email.is_empty()) else {
        return Value::Null;
    };

    let token = ensure_fresh_session()
        .and_then(|session| session.get("access_token").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| current.get("access_token").and_then(Value::as_str).unwrap_or("").to_string());
    let row = if user.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()).is_some() {
        let r = worker_request("/api/me/profile", &json!({ "token": token }));
        if r.get("ok").and_then(Value::as_bool) == Some(true) {
            r.get("data")
                .and_then(|data| data.get("profile"))
                .filter(|profile| profile.is_object())
                .cloned()
        } else {
            None
        }
    } else {
        None
    };

    let profile = account_profile::profile_from_auth(&json!({ "email": email, "token": token }));
    let meta = user.get("user_metadata").and_then(Value::as_object);
    let name = row
        .as_ref()
        .and_then(|row| non_empty_str(row.get("display_name")).or_else(|| non_empty_str(row.get("full_name"))))
        .or_else(|| meta.and_then(|meta| non_empty_str(meta.get("full_name")).or_else(|| non_empty_str(meta.get("name")))))
        .or_else(|| non_empty_str(profile.get("name")));
    let avatar_url = row
        .as_ref()
        .and_then(|row| non_empty_str(row.get("avatar_url")))
        .or_else(|| non_empty_str(profile.get("avatarUrl")));

    json!({ "email": email, "name": name, "avatarUrl": avatar_url })
}

// -- fonix:// deep link + single instance forwarding -------------------------

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_query_value(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                    (Some(high), Some(low)) => {
                        out.push(high * 16 + low);
                        i += 3;
                    }
                    _ => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_fonix_url(text: &str) -> bool {
    text.get(..8)
        .map(|prefix| prefix.eq_ignore_ascii_case("fonix://"))
        .unwrap_or(false)
}

fn parse_auth_deep_link(raw: &str) -> Option<(String, String)> {
    let raw = raw.trim();
    if !is_fonix_url(raw) {
        return None;
    }
    let rest = &raw[8..];
    let authority_end = rest.find(|c: char| matches!(c, '/' | '?' | '#')).unwrap_or(rest.len());
    if !rest[..authority_end].eq_ignore_ascii_case("auth") {
        return None;
    }
    let query = rest[authority_end..]
        .split_once('?')
        .map(|(_, query)| query)
        .unwrap_or("")
        .split('#')
        .next()
        .unwrap_or("");
    let mut ticket = String::new();
    let mut state = String::new();
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "ticket" => ticket = decode_query_value(value),
            "state" => state = decode_query_value(value),
            _ => {}
        }
    }
    Some((ticket, state))
}

pub fn find_deep_link(args: &[String]) -> Option<String> {
    args.iter().find(|arg| is_fonix_url(arg.as_str())).cloned()
}

/// Register `fonix://` for the current user to this executable. Used for
/// browser callbacks after Google sign-in.
pub fn register_protocol() {
    #[cfg(windows)]
    {
        const KEY: &str = r"HKCU\Software\Classes\fonix";
        let Ok(exe) = std::env::current_exe() else { return };
        let command = format!("\"{}\" \"%1\"", exe.to_string_lossy());
        let command_key = format!("{KEY}\\shell\\open\\command");
        let run = |args: &[&str]| {
            let mut cmd = Command::new("reg.exe");
            cmd.args(args);
            crate::hide_console(&mut cmd);
            let _ = cmd.output();
        };
        run(&["add", KEY, "/ve", "/d", "URL:fonix Protocol", "/f"]);
        run(&["add", KEY, "/v", "URL Protocol", "/t", "REG_SZ", "/d", "", "/f"]);
        run(&["add", command_key.as_str(), "/ve", "/d", command.as_str(), "/f"]);
    }
}

pub fn forward_deep_link(url: &str, dir: &Path) -> bool {
    let Ok(text) = fs::read_to_string(dir.join(DEEP_LINK_PORT_FILE)) else { return false };
    let Ok(port) = text.trim().parse::<u16>() else { return false };
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(800)) else { return false };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let mut payload = url.as_bytes().to_vec();
    payload.push(b'\n');
    if stream.write_all(&payload).is_err() {
        return false;
    }
    let _ = stream.flush();
    true
}

pub fn start_deep_link_listener<F>(dir: &Path, on_url: F) -> Result<(), String>
where
    F: Fn(String) + Send + 'static,
{
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    fs::write(dir.join(DEEP_LINK_PORT_FILE), port.to_string()).map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(1000)));
            let mut buf = Vec::new();
            let n = std::io::Read::by_ref(&mut stream)
                .take(MAX_DEEP_LINK_LEN as u64 + 1)
                .read_to_end(&mut buf)
                .unwrap_or(0);
            if n == 0 || n > MAX_DEEP_LINK_LEN {
                continue;
            }
            let text = String::from_utf8_lossy(&buf);
            let url = text.trim();
            if is_fonix_url(url) {
                on_url(url.to_string());
            }
        }
    });
    Ok(())
}

/// Handle a `fonix://auth?...` callback: validate state/expiry, exchange the
/// one-time ticket + PKCE verifier for the device session, persist it and tell
/// the UI.
pub fn handle_deep_link(raw_url: &str, app: Option<AppHandle>) {
    let Some((ticket, state)) = parse_auth_deep_link(raw_url) else { return };
    let pending = PENDING_LOGIN
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    let Some(pending) = pending else { return };
    if pending.expires < now_ms() || state.is_empty() || state != pending.state || ticket.is_empty() {
        return;
    }

    let r = worker_request(
        "/api/auth/app/exchange",
        &json!({
            "method": "POST",
            "body": { "ticket": ticket, "verifier": pending.verifier },
        }),
    );
    if r.get("ok").and_then(Value::as_bool) != Some(true) {
        return;
    }
    let Some(session_data) = r.get("data").and_then(|d| d.get("session")).and_then(Value::as_object) else {
        return;
    };
    let session_value = Value::Object(session_data.clone());
    let Some(next) = session_from_auth_response(&session_value, now_ms()) else { return };
    if !save_session(&next) {
        return;
    }

    let user = next.get("user").cloned().unwrap_or_else(|| json!({}));
    let email = user.get("email").and_then(Value::as_str).unwrap_or("");
    let token = next.get("access_token").and_then(Value::as_str).unwrap_or("");
    let refresh = next.get("refresh_token").and_then(Value::as_str).unwrap_or("");
    // Best effort profile row sync, same as Electron's handleAuthDeepLink.
    if !email.is_empty() && !token.is_empty() {
        let meta = user.get("user_metadata").and_then(Value::as_object);
        let name = meta
            .and_then(|meta| {
                non_empty_str(meta.get("full_name")).or_else(|| non_empty_str(meta.get("name")))
            })
            .unwrap_or_else(|| email.split('@').next().unwrap_or(email).to_string());
        let _ = worker_request(
            "/api/me/profile",
            &json!({
                "method": "PATCH",
                "token": token,
                "body": { "email": email, "display_name": name },
            }),
        );
    }
    if let Some(handle) = app {
        let _ = handle.emit(
            "auth-callback-received",
            json!({ "email": email, "token": token, "refreshToken": refresh }),
        );
        if let Some(window) = handle.get_webview_window("main") {
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64url_has_no_padding_or_plus_slash() {
        let text = b64url(&[0xfb, 0xff, 0xbf, 0x00]);
        assert!(!text.contains('='));
        assert!(!text.contains('+'));
        assert!(!text.contains('/'));
    }

    #[test]
    fn sha256_matches_known_vector() {
        let digest = sha256(b"abc");
        assert_eq!(digest.len(), 32);
        assert_eq!(digest[0], 0xba);
        assert_eq!(digest[31], 0x15);
    }

    #[test]
    fn start_returns_pkce_url_and_stop_clears_it() {
        let started = start_google_login();
        assert_eq!(started["success"], true);
        let url = started["loginUrl"].as_str().unwrap_or("");
        assert!(url.contains("/api/auth/app/start?challenge="));
        assert!(url.contains("&state="));
        assert_eq!(started["port"], 0);
        assert_eq!(stop_callback_server()["success"], true);
    }

    #[test]
    fn deep_link_parses_only_fonix_auth_urls() {
        let (ticket, state) =
            parse_auth_deep_link("fonix://auth?ticket=a%2Bb&state=xyz_1").unwrap();
        assert_eq!(ticket, "a+b");
        assert_eq!(state, "xyz_1");
        assert!(parse_auth_deep_link("https://auth?ticket=x").is_none());
        assert!(parse_auth_deep_link("fonix://something-else?ticket=x").is_none());
        assert_eq!(find_deep_link(&["exe".to_string(), "FONIX://auth?ticket=x".to_string()]).as_deref(), Some("FONIX://auth?ticket=x"));
    }

    #[test]
    fn session_from_auth_response_keeps_tokens_and_expiry() {
        let session = session_from_auth_response(
            &json!({
                "access_token": "fnxd_test",
                "refresh_token": "fnxd_test",
                "expires_in": 60,
                "user": { "id": "u1", "email": "a@b.c" }
            }),
            1000,
        )
        .unwrap();
        assert_eq!(session["access_token"], "fnxd_test");
        assert_eq!(session["refresh_token"], "fnxd_test");
        assert_eq!(session["expires_at"], 61000);
        assert_eq!(session["user"]["email"], "a@b.c");
        assert!(session_from_auth_response(&json!({}), 0).is_none());
    }

    #[test]
    fn device_ids_match_worker_pattern_or_hash() {
        assert_eq!(safe_device_id("abc123"), "abc123");
        assert_eq!(safe_device_id("bad id"), machine_id::sha256_hex(b"bad id"));
    }
}
