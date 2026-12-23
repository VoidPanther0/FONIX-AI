// Port of FONIX-GEN1/Fonix/services/voice-beta-manager.js.
//
// Beta settings (voice_beta.json, DPAPI-encrypted) and the owner of the Python
// voice engine: spawn/stop/idle-stop, ready port + token, event cleaning for
// work / visual / world / soul / run, and the config the engine is started
// with. Not ported: the engine itself, web-search.js, telemetry.js, the
// Electron overlay/window and HTTP. Requests go through an injected
// `Transport`; without one they answer `engine_unreachable` honestly.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

// ── Limits and sets (the JS constants) ──────────────────────────────────

pub const PROVIDERS: [&str; 6] = ["anthropic", "gemini", "groq", "openrouter", "grok", "nvidia"];
pub const AVAILABLE_PROVIDERS: [&str; 6] = ["anthropic", "openrouter", "gemini", "groq", "grok", "nvidia"];
pub const THINKING: [&str; 3] = ["low", "medium", "high"];
pub const MODES: [&str; 2] = ["cloud", "custom"];
pub const VOICES: [&str; 2] = ["live", "tts"];
pub const AIMS: [&str; 3] = ["off", "claude", "uitars"];
pub const KEY_NAMES: [&str; 7] = ["gemini", "geminiBackup", "anthropic", "groq", "openrouter", "grok", "nvidia"];

/// First model per provider (the user can change it in Settings; the engine
/// fetches the real list with the key).
pub const DEFAULT_MODELS: [(&str, &str); 6] = [
    ("anthropic", "claude-haiku-5-5"),
    ("gemini", "gemini-3.5-flash-lite"),
    ("groq", "openai/gpt-oss-120b"),
    ("grok", "grok-4"),
    ("nvidia", "meta/llama-3.3-70b-instruct"),
    ("openrouter", "anthropic/claude-haiku-5.5"),
];

pub const START_TIMEOUT_MS: u64 = 5 * 60 * 1000;
// shortcut: STONIC_VOICE_* env overrides for these timings are not read,
// upgrade when dev tuning matters (values are the JS defaults).
pub const KEEP_WARM_MS: u64 = 2 * 60 * 1000;
pub const WORK_KEEP_WARM_MS: u64 = 10 * 60 * 1000;
pub const WORK_CLOUD_TTL_MS: i64 = 5 * 60 * 1000;
pub const REQUEST_TIMEOUT_MS: u64 = 20 * 1000;
pub const GATEWAY_TIMEOUT_MS: u64 = 15 * 1000;
const STDERR_TAIL_LINES: usize = 40;
const STDERR_REPORT_LINES: usize = 20;
const STDERR_REPORT_CHARS: usize = 4000;
const MAX_KEY_CHARS: usize = 400;
const MAX_PROMPT_CHARS: usize = 6000;
const MAX_AGENT_TOOLS: usize = 40;
const MAX_AGENT_MEMORY_CHARS: usize = 40_000;
const MAX_AWARENESS_CHARS: usize = 8_000;
const MAX_HISTORY_TURNS: usize = 40;
const MAX_HISTORY_TURN_CHARS: usize = 1500;
const MAX_WORK_TEXT_CHARS: usize = 8000;
const MAX_VISUAL_SYSTEM_CHARS: usize = 20_000;
const MAX_VISUAL_PROMPT_CHARS: usize = 160_000;
const MAX_VISUAL_DELTA_CHARS: usize = 20_000;
const MAX_WORLD_SYSTEM_CHARS: usize = 20_000;
const MAX_WORLD_PROMPT_CHARS: usize = 60_000;
const MAX_WORLD_BRIEF_CHARS: usize = 24_000;
const MAX_WORLD_SOURCES: usize = 60;
const MAX_WORLD_SEARCHES: usize = 5;
const MAX_SOUL_SYSTEM_CHARS: usize = 18_000;
const MAX_SOUL_PROMPT_CHARS: usize = 60_000;
const MAX_SOUL_IMAGES: usize = 4;
const MAX_SOUL_IMAGE_CHARS: usize = 4_000_000;
const MAX_SOUL_TEXT_CHARS: usize = 24_000;
const RUN_MAX_TOOLS: usize = 20;
const ATTACHMENTS_DIR: &str = "voice-beta-attachments";
const MAX_ATTACHMENTS: usize = 5;
const MAX_ATTACHMENT_BYTES: usize = 50 * 1024 * 1024;
const ATTACHMENT_KEEP_MS: i64 = 14 * 24 * 60 * 60 * 1000;
const PYCACHE_DIR: &str = "voice-beta-pycache";
const LEGACY_CACHE_SWEEP_DELAY_MS: u64 = 60 * 1000;

const OPENROUTER_EXTRA_MODELS: [&str; 3] = [
    "moonshotai/kimi-k3.1-pro",
    "nvidia/nemotron-3-ultra-550b-a55b",
    "nvidia/nemotron-3-ultra-550b-a55b:free",
];

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn default_model(provider: &str) -> &'static str {
    DEFAULT_MODELS.iter().find(|(name, _)| *name == provider).map(|(_, model)| *model).unwrap_or("anthropic/claude-haiku-5.5")
}

fn in_list(list: &[&str], value: &str) -> bool {
    list.contains(&value)
}

pub fn model_id_ok(model: &str) -> bool {
    let len = model.chars().count();
    (1..=120).contains(&len)
        && model.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '@' | '-'))
}

pub fn is_openrouter_claude(model: &str) -> bool {
    model.to_lowercase().starts_with("anthropic/")
}

/// Can this model run on this provider? (Gemini only takes gemini-… names.)
pub fn allowed_model(provider: &str, model: &str) -> bool {
    let extra = OPENROUTER_EXTRA_MODELS.contains(&model.to_lowercase().as_str());
    model_id_ok(model)
        && (provider != "openrouter" || is_openrouter_claude(model) || extra)
        && (provider != "gemini" || model.to_lowercase().starts_with("gemini-"))
}

fn character_id_ok(id: &str) -> bool {
    let len = id.chars().count();
    (1..=64).contains(&len) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn work_id_ok(id: &str) -> bool {
    let len = id.chars().count();
    (1..=64).contains(&len) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn tool_name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && (2..=49).contains(&name.chars().count())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn session_id_ok(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12] == [parts[0].len(), parts[1].len(), parts[2].len(), parts[3].len(), parts[4].len()]
        && parts.iter().all(|part| part.chars().all(|c| c.is_ascii_hexdigit()))
}

fn run_kind_ok(kind: &str) -> bool {
    let len = kind.chars().count();
    (1..=40).contains(&len) && kind.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn run_tool_ok(tool: &str) -> bool {
    let len = tool.chars().count();
    (1..=64).contains(&len) && tool.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn soul_image_ok(url: &str) -> bool {
    let prefixes = ["data:image/jpeg;base64,", "data:image/png;base64,", "data:image/webp;base64,"];
    let Some(rest) = prefixes.iter().find_map(|p| url.strip_prefix(p)) else { return false };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
}

/// `String(value ?? '').trim().slice(0, limit)`.
pub fn clean(value: &Value, limit: usize) -> String {
    let text = match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    text.trim().chars().take(limit).collect()
}

/// Keys never contain spaces or newlines; strip them (copy/paste junk).
pub fn clean_key(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    text.chars().filter(|c| !c.is_whitespace()).take(MAX_KEY_CHARS).collect()
}

/// JS `Boolean(value)`.
fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|n| n != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn hint(key: &str) -> String {
    if key.is_empty() {
        String::new()
    } else {
        format!("…{}", key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<String>())
    }
}

// ── Random bytes (no rand crate) ────────────────────────────────────────

/// BCryptGenRandom on Windows; elsewhere a time/pid mix with a shortcut note.
pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    #[cfg(windows)]
    {
        use std::os::raw::c_int;
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(algorithm: usize, buffer: *mut u8, length: u32, flags: u32) -> c_int;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        let ok = unsafe { BCryptGenRandom(0, out.as_mut_ptr(), len as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if ok == 0 {
            return out;
        }
    }
    // shortcut: no CSPRNG off Windows, upgrade with getrandom on other targets.
    let seed = now_ms() as u64 ^ (std::process::id() as u64) << 32;
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = (seed.wrapping_mul(6364136223846793005).wrapping_add(i as u64) >> 33) as u8;
    }
    out
}

pub fn random_hex(len: usize) -> String {
    random_bytes(len).iter().map(|b| format!("{b:02x}")).collect()
}

// ── Base64 ─────────────────────────────────────────────────────────────

pub fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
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

// ── Secure settings file (key-store.js on Windows: DPAPI) ─────────────

const ENC_MARK: &str = "stonic-dpapi-v1";

fn secure_read_object(file: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(file).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    if !parsed.is_object() {
        return None;
    }
    if parsed.get("enc").and_then(Value::as_str) == Some(ENC_MARK) {
        if !cfg!(windows) {
            return None;
        }
        let data = parsed.get("data").and_then(Value::as_str)?;
        let blob = base64_decode(data)?;
        let plain = dpapi::unprotect(&blob)?;
        return serde_json::from_str(&String::from_utf8(plain).ok()?).ok();
    }
    Some(parsed)
}

fn secure_write_object(file: &Path, data: &Value) -> bool {
    let text = serde_json::to_string_pretty(data).unwrap_or_else(|_| "{}".to_string());
    if cfg!(windows) {
        if let Some(blob) = dpapi::protect(text.as_bytes()) {
            let wrapped = json!({ "enc": ENC_MARK, "data": base64_encode(&blob) });
            return std::fs::write(file, wrapped.to_string()).is_ok();
        }
    }
    // shortcut: no OS secret store off Windows, upgrade with the platform keyring.
    std::fs::write(file, text).is_ok()
}

#[cfg(windows)]
mod dpapi {
    use std::os::raw::{c_int, c_void};

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            description: *const u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> c_int;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            description: *mut *mut u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> c_int;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    fn take(blob: DataBlob) -> Vec<u8> {
        if blob.pb_data.is_null() || blob.cb_data == 0 {
            return Vec::new();
        }
        let out = unsafe { std::slice::from_raw_parts(blob.pb_data, blob.cb_data as usize).to_vec() };
        unsafe {
            LocalFree(blob.pb_data as *mut c_void);
        }
        out
    }

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        let input = DataBlob { cb_data: data.len() as u32, pb_data: data.as_ptr() as *mut u8 };
        let mut output = DataBlob { cb_data: 0, pb_data: std::ptr::null_mut() };
        let ok = unsafe {
            CryptProtectData(&input, std::ptr::null(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), 0, &mut output)
        };
        if ok == 0 { None } else { Some(take(output)) }
    }

    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        let input = DataBlob { cb_data: data.len() as u32, pb_data: data.as_ptr() as *mut u8 };
        let mut output = DataBlob { cb_data: 0, pb_data: std::ptr::null_mut() };
        let ok = unsafe {
            CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), 0, &mut output)
        };
        if ok == 0 { None } else { Some(take(output)) }
    }
}

#[cfg(not(windows))]
mod dpapi {
    pub fn protect(_data: &[u8]) -> Option<Vec<u8>> {
        None
    }
    pub fn unprotect(_data: &[u8]) -> Option<Vec<u8>> {
        None
    }
}

// ── File names and attachments ──────────────────────────────────────────

fn ext_by_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some(".png"),
        "image/jpeg" => Some(".jpg"),
        "image/webp" => Some(".webp"),
        "image/gif" => Some(".gif"),
        "image/bmp" => Some(".bmp"),
        _ => None,
    }
}

/// File name only (no folder), Windows-safe; "attachment" when empty.
pub fn safe_file_name(name: &str, mime_type: &str) -> String {
    let normalized = name.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or("");
    let mut base: String = base
        .chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 32 { '_' } else { c })
        .collect();
    while base.ends_with('.') || base.ends_with(' ') {
        base.pop();
    }
    let base = base.trim().to_string();
    let mut base = if base.is_empty() || base.chars().all(|c| c == '.') { "attachment".to_string() } else { base };
    let lower = base.to_lowercase();
    let reserved = ["con", "prn", "aux", "nul"]
        .iter()
        .any(|r| lower == *r || lower.starts_with(&format!("{r}.")))
        || ((lower.starts_with("com") || lower.starts_with("lpt"))
            && lower.chars().nth(3).map(|c| c.is_ascii_digit()).unwrap_or(false)
            && (lower.len() == 4 || lower.chars().nth(4) == Some('.')));
    if reserved {
        base = format!("_{base}");
    }
    if Path::new(&base).extension().is_none() {
        if let Some(ext) = ext_by_mime(mime_type) {
            base.push_str(ext);
        }
    }
    if base.chars().count() > 120 {
        let ext: String = Path::new(&base)
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default()
            .chars()
            .take(16)
            .collect();
        let keep = 120 - ext.chars().count();
        base = base.chars().take(keep).collect::<String>() + ext.as_str();
    }
    base
}

fn normalize_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

// ── Engine launch helpers (exported by the JS) ─────────────────────────

pub fn start_timing(started_at: Value, engine_wait_ms: f64, gateway_ms: Option<f64>, now: i64) -> Value {
    let mut timing = Map::new();
    timing.insert("engine_wait_ms".to_string(), json!(engine_wait_ms.max(0.0).round() as i64));
    if let Some(gateway) = gateway_ms.filter(|g| g.is_finite()) {
        timing.insert("gateway_ms".to_string(), json!(gateway.max(0.0).round() as i64));
    }
    let since = now as f64 - started_at.as_f64().unwrap_or(f64::NAN);
    if since.is_finite() && (0.0..(10.0 * 60.0 * 1000.0)).contains(&since) {
        timing.insert("since_click_ms".to_string(), json!(since.round() as i64));
    }
    Value::Object(timing)
}

/// Old `.pyc` cache dir for this install: `{ prefix, target }`, or null.
pub fn legacy_bytecode_dir(user_data_dir: &Path, source_root: &Path) -> Option<Value> {
    let prefix = user_data_dir.join(PYCACHE_DIR);
    let resolved = normalize_path(source_root);
    let text = resolved.to_string_lossy().to_string();
    // Strip the drive and the leading separators, like the JS regexes.
    let mut stripped = text.as_str();
    if stripped.len() >= 2 && stripped.as_bytes()[1] == b':' {
        stripped = &stripped[2..];
    }
    stripped = stripped.trim_start_matches(['\\', '/']);
    if stripped.is_empty() {
        return None;
    }
    let rel = Path::new(stripped);
    if rel.is_absolute() || rel.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let target = prefix.join(rel);
    if target == prefix {
        return None;
    }
    Some(json!({ "prefix": prefix.to_string_lossy(), "target": target.to_string_lossy() }))
}

/// Runtime for the Python engine (voice-runtime.js describes it).
#[derive(Clone, Debug, Default)]
pub struct VoiceRuntime {
    pub python: Option<PathBuf>,
    pub server: Option<PathBuf>,
    pub root: Option<PathBuf>,
    /// Installer ships `.pyc`: run with `-B` and no pycache prefix.
    pub bytecode: bool,
    pub launch_mode: String,
    pub env: Vec<(String, String)>,
}

impl VoiceRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// `{ ok, python, server, missing }`.
    pub fn describe_runtime(&self) -> Value {
        let python = self.python.as_ref().map(|p| p.to_string_lossy().into_owned());
        let server = self.server.as_ref().map(|p| p.to_string_lossy().into_owned());
        let mut missing = Vec::new();
        if python.is_none() {
            missing.push("python");
        }
        if server.is_none() {
            missing.push("server.py");
        }
        json!({ "ok": missing.is_empty(), "python": python, "server": server, "missing": missing })
    }
}

/// The engine's Python args and environment.
pub fn engine_launch(
    runtime: &VoiceRuntime,
    user_data_dir: &Path,
    base_env: &BTreeMap<String, String>,
    token: &str,
    parent_pid: u32,
    log_path: &Path,
    spawned_at: i64,
) -> Value {
    let server = runtime.server.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let shipped = runtime.bytecode;
    let mut env: BTreeMap<String, String> = base_env.clone();
    for (key, value) in &runtime.env {
        env.insert(key.clone(), value.clone());
    }
    env.insert("PYTHONIOENCODING".to_string(), "utf-8".to_string());
    env.insert("PYTHONUTF8".to_string(), "1".to_string());
    env.insert("PYTHONUNBUFFERED".to_string(), "1".to_string());
    env.insert("STONIC_VOICE_TOKEN".to_string(), token.to_string());
    env.insert("STONIC_VOICE_PARENT_PID".to_string(), parent_pid.to_string());
    env.insert("STONIC_VOICE_LOG".to_string(), log_path.to_string_lossy().into_owned());
    env.insert("STONIC_VOICE_SPAWNED_AT".to_string(), spawned_at.to_string());
    env.insert(
        "STONIC_VOICE_AGENT_HOME".to_string(),
        user_data_dir.join("voice-beta-agent").to_string_lossy().into_owned(),
    );
    if shipped {
        env.remove("PYTHONPYCACHEPREFIX");
        env.remove("PYTHONOPTIMIZE");
    } else {
        env.insert("PYTHONPYCACHEPREFIX".to_string(), user_data_dir.join(PYCACHE_DIR).to_string_lossy().into_owned());
    }
    env.remove("PYTHONHOME");
    env.remove("PYTHONPATH");
    // The user's own Claude Code settings must not reach our brain.
    env.retain(|name, _| {
        let upper = name.to_uppercase();
        !(upper.starts_with("ANTHROPIC_") || upper.starts_with("CLAUDE_") || upper.starts_with("CLAUDECODE"))
    });
    let args = if shipped { vec![json!("-B"), json!(server)] } else { vec![json!(server)] };
    let env_map: Map<String, Value> = env.into_iter().map(|(k, v)| (k, json!(v))).collect();
    json!({ "args": args, "env": env_map, "shipped": shipped })
}

// ── HTTP transport ─────────────────────────────────────────────────────

/// The host's HTTP client (reqwest, tauri plugin, the app's pwa server…).
pub trait Transport: Send {
    fn request(
        &mut self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<String>,
    ) -> Result<(u16, Value), String>;
}

// ── Config ─────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Config {
    keys: BTreeMap<String, String>,
    provider: Option<String>,
    models: BTreeMap<String, String>,
    thinking: String,
    mode: Option<String>,
    voice: String,
    screen: Option<String>,
    captions: bool,
    stay_quiet: bool,
    character_id: Option<String>,
}

impl Config {
    fn to_json(&self) -> Value {
        let keys: Map<String, Value> = self.keys.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        let models: Map<String, Value> = self.models.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        json!({
            "keys": keys,
            "provider": self.provider,
            "models": models,
            "thinking": self.thinking,
            "mode": self.mode,
            "voice": self.voice,
            "screen": self.screen,
            "captions": self.captions,
            "stayQuiet": self.stay_quiet,
            "characterId": self.character_id,
        })
    }
}

// ── Manager ────────────────────────────────────────────────────────────

struct EngineHandle {
    process: Child,
    lines: Receiver<String>,
    stderr: Arc<Mutex<Vec<String>>>,
}

/// Settings + engine owner. `tick(now)` drives the timers the JS keeps with
/// setTimeout; `drain_events()` returns `{ channel, payload }` for the renderer.
pub struct VoiceBetaManager {
    user_data_dir: PathBuf,
    config_path: PathBuf,
    log_path: PathBuf,
    runtime: VoiceRuntime,
    transport: Option<Box<dyn Transport>>,
    child: Option<EngineHandle>,
    state: String, // stopped | starting | ready | error
    error: Option<Value>,
    port: Option<u16>,
    token: Option<String>,
    stderr_tail: Vec<String>,
    shutting_down: bool,
    idle_at: Option<Instant>,
    events: Vec<Value>,
    runs: Vec<Value>,

    app_gemini_key: Option<String>,
    app_openrouter_key: Option<String>,
    app_grok_key: Option<String>,
    app_groq_key: Option<String>,
    app_nvidia_key: Option<String>,
    is_allowed: bool,
    cloud_state: Value,
    cloud_access: Value,
    available_providers: Vec<String>,
    skills_for_engine: Option<Value>,
    file_memory_folder: Option<PathBuf>,
    listen_mode: Option<String>,

    screen: Option<Value>,
    screen_runs: u64,
    overlay_run: Option<Value>,
    work_texts: BTreeMap<String, String>,
    computer_busy: bool,
    session: Option<Value>,
    work_tasks: BTreeMap<String, String>,
    classic_live: bool,
    work_cloud: Option<Value>,
    visual_runs: BTreeSet<String>,
    soul_runs: BTreeSet<String>,
    world_runs: BTreeSet<String>,
    legacy_sweep: Option<(Instant, PathBuf, PathBuf)>,
}

impl VoiceBetaManager {
    pub fn new(user_data_dir: &Path) -> Self {
        Self {
            config_path: user_data_dir.join("voice_beta.json"),
            log_path: user_data_dir.join("logs").join("voice-beta.log"),
            user_data_dir: user_data_dir.to_path_buf(),
            runtime: VoiceRuntime::new(),
            transport: None,
            child: None,
            state: "stopped".to_string(),
            error: None,
            port: None,
            token: None,
            stderr_tail: Vec::new(),
            shutting_down: false,
            idle_at: None,
            events: Vec::new(),
            runs: Vec::new(),
            app_gemini_key: None,
            app_openrouter_key: None,
            app_grok_key: None,
            app_groq_key: None,
            app_nvidia_key: None,
            is_allowed: true,
            cloud_state: json!({ "signedIn": false, "active": false }),
            cloud_access: json!({ "ok": false, "code": "cloud_signin" }),
            available_providers: AVAILABLE_PROVIDERS.iter().map(|p| p.to_string()).collect(),
            skills_for_engine: None,
            file_memory_folder: None,
            listen_mode: None,
            screen: None,
            screen_runs: 0,
            overlay_run: None,
            work_texts: BTreeMap::new(),
            computer_busy: false,
            session: None,
            work_tasks: BTreeMap::new(),
            classic_live: false,
            work_cloud: None,
            visual_runs: BTreeSet::new(),
            soul_runs: BTreeSet::new(),
            world_runs: BTreeSet::new(),
            legacy_sweep: None,
        }
    }

    pub fn set_runtime(&mut self, runtime: VoiceRuntime) {
        self.runtime = runtime;
    }

    pub fn set_transport(&mut self, transport: Option<Box<dyn Transport>>) {
        self.transport = transport;
    }

    pub fn set_app_keys(&mut self, gemini: Option<String>, openrouter: Option<String>, grok: Option<String>, groq: Option<String>, nvidia: Option<String>) {
        self.app_gemini_key = gemini;
        self.app_openrouter_key = openrouter;
        self.app_grok_key = grok;
        self.app_groq_key = groq;
        self.app_nvidia_key = nvidia;
    }

    pub fn set_allowed(&mut self, allowed: bool) {
        self.is_allowed = allowed;
    }

    pub fn is_allowed(&self) -> bool {
        self.is_allowed
    }

    /// `{ signedIn, active }` from the main process's own memory (no network).
    pub fn set_cloud_state(&mut self, state: Value) {
        self.cloud_state = state;
    }

    /// `{ ok: true, gateway, token }` or `{ ok: false, code }`.
    pub fn set_cloud_access(&mut self, access: Value) {
        self.cloud_access = access;
    }

    pub fn set_available_providers(&mut self, providers: Vec<String>) {
        if !providers.is_empty() {
            self.available_providers = providers;
        }
    }

    /// The Skills card's library (`forEngine()` result is passed through).
    pub fn set_skills(&mut self, skills: Option<Value>) {
        self.skills_for_engine = skills;
    }

    /// FileMemoryService's current account folder.
    pub fn set_file_memory_folder(&mut self, folder: Option<PathBuf>) {
        self.file_memory_folder = folder;
    }

    /// Push-to-talk: on 'ptt' the engine does not cut turns by itself.
    pub fn set_listen_mode(&mut self, mode: Option<String>) {
        self.listen_mode = mode;
    }

    fn listen(&self) -> &'static str {
        match self.listen_mode.as_deref() {
            Some("ptt") => "ptt",
            _ => "conversation",
        }
    }

    /// Renderer events for the window (`voice-beta:*`) and the overlay.
    pub fn drain_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.events)
    }

    /// Cleaned run records that telemetry.js used to receive.
    pub fn drain_runs(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.runs)
    }

    fn broadcast(&mut self, payload: Value) {
        self.events.push(json!({ "channel": "voice-beta:state", "payload": payload }));
    }

    fn set_state(&mut self, state: &str, error: Option<Value>) {
        self.state = state.to_string();
        self.error = error.clone();
        self.broadcast(json!({ "state": state, "error": error }));
    }

    // ── Settings ───────────────────────────────────────────────────────

    fn read_config(&self) -> Config {
        let stored = secure_read_object(&self.config_path).unwrap_or_else(|| json!({}));
        let mut keys = BTreeMap::new();
        for name in KEY_NAMES {
            keys.insert(name.to_string(), clean_key(stored.pointer(&format!("/keys/{name}")).unwrap_or(&Value::Null)));
        }
        let mut models = BTreeMap::new();
        for provider in PROVIDERS {
            let model = clean(stored.pointer(&format!("/models/{provider}")).unwrap_or(&Value::Null), 120);
            models.insert(
                provider.to_string(),
                if allowed_model(provider, &model) { model } else { default_model(provider).to_string() },
            );
        }
        let pick = |field: &str| stored.get(field).and_then(Value::as_str).map(str::to_string);
        Config {
            keys,
            provider: pick("provider").filter(|p| in_list(&PROVIDERS, p)),
            models,
            thinking: pick("thinking").filter(|t| in_list(&THINKING, t)).unwrap_or_else(|| "low".to_string()),
            mode: pick("mode").filter(|m| in_list(&MODES, m)),
            voice: pick("voice").filter(|v| in_list(&VOICES, v)).unwrap_or_else(|| "live".to_string()),
            screen: pick("screen").filter(|s| in_list(&AIMS, s)),
            captions: stored.get("captions").and_then(Value::as_bool) != Some(false),
            stay_quiet: stored.get("stayQuiet").and_then(Value::as_bool) == Some(true),
            character_id: pick("characterId").filter(|id| character_id_ok(id)),
        }
    }

    fn gemini_key(&self, config: &Config) -> (String, Option<&'static str>) {
        if let Some(key) = self.app_gemini_key.as_deref().map(|k| clean_key(&json!(k))).filter(|k| !k.is_empty()) {
            return (key, Some("stonic"));
        }
        match config.keys.get("gemini").cloned().unwrap_or_default() {
            key if !key.is_empty() => (key, Some("beta")),
            _ => (String::new(), None),
        }
    }

    fn groq_key(&self, config: &Config) -> String {
        self.app_groq_key.clone().filter(|k| !k.is_empty()).unwrap_or_else(|| config.keys.get("groq").cloned().unwrap_or_default())
    }

    fn nvidia_key(&self, config: &Config) -> String {
        self.app_nvidia_key.clone().filter(|k| !k.is_empty()).unwrap_or_else(|| config.keys.get("nvidia").cloned().unwrap_or_default())
    }

    fn grok_key(&self, config: &Config) -> String {
        self.app_grok_key.clone().filter(|k| !k.is_empty()).unwrap_or_else(|| config.keys.get("grok").cloned().unwrap_or_default())
    }

    fn openrouter_key(&self, config: &Config) -> (String, Option<&'static str>) {
        if let Some(key) = self.app_openrouter_key.as_deref().filter(|k| !k.is_empty()) {
            return (key.to_string(), Some("stonic"));
        }
        match config.keys.get("openrouter").cloned().unwrap_or_default() {
            key if !key.is_empty() => (key, Some("beta")),
            _ => (String::new(), None),
        }
    }

    /// Screen aiming is always Claude's own (the setting was removed).
    fn aim(&self) -> &'static str {
        "claude"
    }

    fn provider(&self, config: &Config) -> String {
        if let Some(provider) = &config.provider {
            if self.available_providers.contains(provider) {
                return provider.clone();
            }
        }
        let has_anthropic = self.available_providers.iter().any(|p| p == "anthropic");
        if has_anthropic && (config.keys.get("anthropic").map(|k| !k.is_empty()).unwrap_or(false) || self.available_providers.len() == 1) {
            return "anthropic".to_string();
        }
        if self.available_providers.iter().any(|p| p == "gemini") {
            return "gemini".to_string();
        }
        self.available_providers.first().cloned().unwrap_or_else(|| "gemini".to_string())
    }

    fn brain_key(&self, config: &Config, provider: &str) -> String {
        match provider {
            "gemini" => self.gemini_key(config).0,
            "openrouter" => self.openrouter_key(config).0,
            "grok" => self.grok_key(config),
            "groq" => self.groq_key(config),
            "nvidia" => self.nvidia_key(config),
            other => config.keys.get(other).cloned().unwrap_or_default(),
        }
    }

    fn acts(&self, config: &Config, provider: &str) -> bool {
        if provider == "anthropic" || provider == "gemini" {
            return true;
        }
        provider == "openrouter"
            && is_openrouter_claude(config.models.get("openrouter").map(String::as_str).unwrap_or(""))
    }

    fn cloud_state(&self) -> Value {
        let signed_in = self.cloud_state.get("signedIn").and_then(Value::as_bool).unwrap_or(false);
        let active = signed_in && self.cloud_state.get("active").and_then(Value::as_bool).unwrap_or(false);
        json!({ "signedIn": signed_in, "active": active })
    }

    fn mode(&self, config: &Config) -> String {
        if let Some(mode) = &config.mode {
            return mode.clone();
        }
        if self.cloud_state().get("active").and_then(Value::as_bool).unwrap_or(false) { "cloud".to_string() } else { "custom".to_string() }
    }

    fn missing(&self, config: &Config) -> Vec<String> {
        if self.mode(config) == "cloud" {
            return Vec::new();
        }
        let provider = self.provider(config);
        let mut missing = Vec::new();
        if self.gemini_key(config).0.is_empty() {
            missing.push("gemini".to_string());
        }
        if self.brain_key(config, &provider).is_empty() && !missing.contains(&provider) {
            missing.push(provider);
        }
        missing
    }

    /// Settings for the renderer — never a key.
    pub fn get_config(&self) -> Value {
        let config = self.read_config();
        let gemini = self.gemini_key(&config);
        let openrouter = self.openrouter_key(&config);
        let missing = self.missing(&config);
        let mode = self.mode(&config);
        let cloud = self.cloud_state();
        let groq = self.groq_key(&config);
        let grok = self.grok_key(&config);
        let nvidia = self.nvidia_key(&config);
        json!({
            "ok": true,
            "mode": mode,
            "modeChosen": config.mode.is_some(),
            "voice": config.voice,
            "screen": { "aim": self.aim(), "chosen": false },
            "cloud": cloud,
            "keys": {
                "gemini": { "set": !gemini.0.is_empty(), "hint": hint(&gemini.0), "source": gemini.1 },
                "geminiBackup": { "set": !config.keys.get("geminiBackup").cloned().unwrap_or_default().is_empty(), "hint": hint(config.keys.get("geminiBackup").map(String::as_str).unwrap_or("")) },
                "anthropic": { "set": !config.keys.get("anthropic").cloned().unwrap_or_default().is_empty(), "hint": hint(config.keys.get("anthropic").map(String::as_str).unwrap_or("")) },
                "groq": { "set": !groq.is_empty(), "hint": hint(&groq) },
                "grok": { "set": !grok.is_empty(), "hint": hint(&grok) },
                "nvidia": { "set": !nvidia.is_empty(), "hint": hint(&nvidia) },
                "openrouter": { "set": !openrouter.0.is_empty(), "hint": hint(&openrouter.0), "source": openrouter.1 },
            },
            "provider": self.provider(&config),
            "availableProviders": self.available_providers,
            "models": config.models,
            "thinking": config.thinking,
            "captions": config.captions,
            "stayQuiet": config.stay_quiet,
            "characterId": config.character_id,
            "missing": missing,
            "ready": if mode == "cloud" { cloud.get("signedIn").cloned().unwrap_or(json!(false)) } else { json!(missing.is_empty()) },
        })
    }

    /// Merge a patch into the settings; an empty key string removes a key.
    pub fn save_config(&mut self, patch: &Value) -> Value {
        let mut config = self.read_config();
        if let Some(keys) = patch.get("keys").and_then(Value::as_object) {
            for name in KEY_NAMES {
                if let Some(value) = keys.get(name) {
                    if value.is_string() {
                        config.keys.insert(name.to_string(), clean_key(value));
                    }
                }
            }
        }
        if let Some(provider) = patch.get("provider") {
            let provider = provider.as_str().unwrap_or("");
            if !self.available_providers.iter().any(|p| p == provider) {
                return json!({ "ok": false, "code": "bad_provider" });
            }
            config.provider = Some(provider.to_string());
        }
        if let Some(models) = patch.get("models").and_then(Value::as_object) {
            for provider in PROVIDERS {
                let Some(value) = models.get(provider) else { continue };
                let model = clean(value, 120);
                if !allowed_model(provider, &model) {
                    return json!({ "ok": false, "code": "bad_model" });
                }
                config.models.insert(provider.to_string(), model);
            }
        }
        if let Some(thinking) = patch.get("thinking") {
            let thinking = thinking.as_str().unwrap_or("");
            if !in_list(&THINKING, thinking) {
                return json!({ "ok": false, "code": "bad_thinking" });
            }
            config.thinking = thinking.to_string();
        }
        if let Some(mode) = patch.get("mode") {
            let mode = mode.as_str().unwrap_or("");
            if !in_list(&MODES, mode) {
                return json!({ "ok": false, "code": "bad_mode" });
            }
            config.mode = Some(mode.to_string());
        }
        if let Some(voice) = patch.get("voice") {
            let voice = voice.as_str().unwrap_or("");
            if !in_list(&VOICES, voice) {
                return json!({ "ok": false, "code": "bad_voice" });
            }
            config.voice = voice.to_string();
        }
        if let Some(screen) = patch.get("screen") {
            let screen = screen.as_str().unwrap_or("");
            if !in_list(&AIMS, screen) {
                return json!({ "ok": false, "code": "bad_screen" });
            }
            config.screen = Some(screen.to_string());
        }
        if let Some(captions) = patch.get("captions") {
            config.captions = js_truthy(captions);
        }
        if let Some(stay_quiet) = patch.get("stayQuiet") {
            let Some(stay_quiet) = stay_quiet.as_bool() else {
                return json!({ "ok": false, "code": "bad_stay_quiet" });
            };
            config.stay_quiet = stay_quiet;
        }
        if let Some(character) = patch.get("characterId") {
            let id = match character {
                Value::String(id) => id.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            config.character_id = if character_id_ok(&id) { Some(id) } else { None };
        }
        let mut stored = config.to_json();
        if let Value::Object(map) = &mut stored {
            map.insert("version".to_string(), json!(1));
            map.insert("updatedAt".to_string(), json!(now_ms()));
        }
        if !secure_write_object(&self.config_path, &stored) {
            return json!({ "ok": false, "code": "save_failed" });
        }
        self.get_config()
    }

    fn character_payload(&self, character: Option<&Value>) -> Value {
        let character = character.cloned().unwrap_or(Value::Null);
        let id = character.get("id").and_then(Value::as_str).unwrap_or("");
        json!({
            "id": if character_id_ok(id) { id.to_lowercase() } else { "custom".to_string() },
            "name": clean(character.get("name").unwrap_or(&Value::Null), 60),
            "gender": if character.get("gender").and_then(Value::as_str) == Some("female") { "female" } else { "male" },
            "prompt": clean(character.get("prompt").unwrap_or(&Value::Null), MAX_PROMPT_CHARS),
        })
    }

    /// Renderer's agent block, cleaned. Null when there is nothing.
    fn agent_payload(&self, agent: Option<&Value>) -> Option<Value> {
        let agent = agent?;
        if !agent.is_object() {
            return None;
        }
        let tools: Vec<Value> = agent
            .get("tools")
            .and_then(Value::as_array)
            .map(|tools| {
                tools
                    .iter()
                    .filter(|tool| {
                        tool_name_ok(tool.get("name").and_then(Value::as_str).unwrap_or(""))
                            && !clean(tool.get("description").unwrap_or(&Value::Null), 2000).is_empty()
                    })
                    .take(MAX_AGENT_TOOLS)
                    .map(|tool| {
                        json!({
                            "name": tool.get("name").cloned().unwrap_or(Value::Null),
                            "description": clean(tool.get("description").unwrap_or(&Value::Null), 2000),
                            "parameters": tool.get("parameters").cloned().filter(|p| p.is_object()).unwrap_or_else(|| json!({})),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let history: Vec<Value> = agent
            .get("history")
            .and_then(Value::as_array)
            .map(|history| {
                let turns: Vec<Value> = history
                    .iter()
                    .filter(|turn| {
                        matches!(turn.get("role").and_then(Value::as_str), Some("user") | Some("assistant"))
                            && !clean(turn.get("text").unwrap_or(&Value::Null), MAX_HISTORY_TURN_CHARS).is_empty()
                    })
                    .map(|turn| {
                        json!({
                            "role": turn.get("role").cloned().unwrap_or(Value::Null),
                            "text": clean(turn.get("text").unwrap_or(&Value::Null), MAX_HISTORY_TURN_CHARS),
                        })
                    })
                    .collect();
                turns.into_iter().rev().take(MAX_HISTORY_TURNS).collect::<Vec<_>>().into_iter().rev().collect()
            })
            .unwrap_or_default();
        let awareness = clean(agent.get("awareness").unwrap_or(&Value::Null), MAX_AWARENESS_CHARS);
        let memory_dir = self.memory_dir(agent.get("memory_dir").and_then(Value::as_str).unwrap_or(""));
        let session = agent.get("session").and_then(Value::as_str).unwrap_or("").to_lowercase();
        let mut out = Map::new();
        out.insert("tools".to_string(), json!(tools));
        out.insert("memory".to_string(), json!(clean(agent.get("memory").unwrap_or(&Value::Null), MAX_AGENT_MEMORY_CHARS)));
        if !memory_dir.is_empty() {
            out.insert("memory_dir".to_string(), json!(memory_dir));
        }
        out.insert("user_name".to_string(), json!(clean(agent.get("user_name").unwrap_or(&Value::Null), 60)));
        if !awareness.is_empty() {
            out.insert("awareness".to_string(), json!(awareness));
        }
        if agent.get("greet").and_then(Value::as_bool) == Some(false) {
            out.insert("greet".to_string(), json!(false));
        }
        if !history.is_empty() {
            out.insert("history".to_string(), json!(history));
        }
        if session_id_ok(&session) {
            out.insert("session".to_string(), json!(session));
        }
        Some(Value::Object(out))
    }

    /// The renderer's folder only reaches the engine when it is exactly the
    /// folder FileMemoryService runs right now (signed out / other account =
    /// empty). Returned CLI-style, with a trailing separator.
    fn memory_dir(&self, requested: &str) -> String {
        let asked = clean(&json!(requested), 1024);
        if asked.is_empty() {
            return String::new();
        }
        let Some(folder) = &self.file_memory_folder else { return String::new() };
        let actual = folder.to_string_lossy().to_string();
        if actual.is_empty() {
            return String::new();
        }
        let norm = |p: &str| normalize_path(Path::new(p));
        let left = norm(&asked);
        let right = norm(&actual);
        let same = if cfg!(windows) {
            left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase()
        } else {
            left == right
        };
        if same {
            format!("{}{}", right.to_string_lossy(), std::path::MAIN_SEPARATOR)
        } else {
            String::new()
        }
    }

    fn skills_payload(&self) -> Option<Value> {
        self.skills_for_engine.clone().filter(|s| !s.is_null())
    }

    /// Full engine config for one session.
    fn engine_payload(&self, config: &Config, character: Option<&Value>, cloud: Option<&Value>, agent: Option<&Value>) -> Value {
        let extra = self.agent_payload(agent);
        let skills = self.skills_payload();
        let mut out = Map::new();
        if let Some(cloud) = cloud {
            let aim = if cloud.get("brain_provider").and_then(Value::as_str) == Some("anthropic") { self.aim() } else { "off" };
            out.insert("mode".to_string(), json!("cloud"));
            out.insert("cloud".to_string(), cloud.clone());
            out.insert("brain".to_string(), json!({ "thinking": config.thinking }));
            out.insert("character".to_string(), self.character_payload(character));
            out.insert("screen".to_string(), json!({ "aim": aim }));
            out.insert("stay_quiet".to_string(), json!(config.stay_quiet));
            out.insert("listen".to_string(), json!(self.listen()));
            out.insert("clip".to_string(), json!(self.clip_ears(config, Some(cloud))));
        } else {
            let provider = self.provider(config);
            let aim = if self.acts(config, &provider) { self.aim() } else { "off" };
            out.insert("mode".to_string(), json!("custom"));
            out.insert("voice".to_string(), json!(config.voice));
            out.insert(
                "keys".to_string(),
                json!({
                    "gemini": self.gemini_key(config).0,
                    // Only one Gemini key in Settings now; the old backup is dead.
                    "gemini_backup": "",
                    "anthropic": if provider == "anthropic" { config.keys.get("anthropic").cloned().unwrap_or_default() } else { String::new() },
                    "groq": if provider == "groq" { self.groq_key(config) } else { String::new() },
                    "grok": if provider == "grok" { self.grok_key(config) } else { String::new() },
                    "nvidia": if provider == "nvidia" { self.nvidia_key(config) } else { String::new() },
                    "openrouter": if provider == "openrouter" { self.openrouter_key(config).0 } else { String::new() },
                }),
            );
            out.insert(
                "brain".to_string(),
                json!({ "provider": provider, "model": config.models.get(&provider).cloned().unwrap_or_default(), "thinking": config.thinking }),
            );
            out.insert("character".to_string(), self.character_payload(character));
            out.insert("screen".to_string(), json!({ "aim": aim }));
            out.insert("stay_quiet".to_string(), json!(config.stay_quiet));
            out.insert("listen".to_string(), json!(self.listen()));
            out.insert("clip".to_string(), json!(self.clip_ears(config, None)));
        }
        if let Some(extra) = extra {
            out.insert("agent".to_string(), extra);
        }
        if let Some(skills) = skills {
            out.insert("skills".to_string(), skills);
        }
        Value::Object(out)
    }

    /// Push-to-talk with clip ears: whole clip per turn instead of a Live line.
    fn clip_ears(&self, config: &Config, cloud: Option<&Value>) -> bool {
        if self.listen() != "ptt" {
            return false;
        }
        if std::env::var("STONIC_VOICE_PTT_CLIP").map(|v| v.trim() == "0").unwrap_or(false) {
            return false;
        }
        if let Some(cloud) = cloud {
            return cloud.get("transcribe").and_then(Value::as_bool) == Some(true);
        }
        !self.gemini_key(config).0.is_empty()
    }

    // ── Engine lifecycle ───────────────────────────────────────────────

    pub fn get_status(&self) -> Value {
        json!({ "ok": true, "state": self.state, "error": self.error, "running": self.child.is_some() })
    }

    fn tail(&self) -> String {
        let lines: Vec<&String> = self.stderr_tail.iter().rev().take(STDERR_REPORT_LINES).collect::<Vec<_>>().into_iter().rev().collect();
        let text = lines.iter().map(|l| l.as_str()).collect::<Vec<_>>().join("\n");
        if text.is_empty() {
            return String::new();
        }
        let clipped: String = text.chars().rev().take(STDERR_REPORT_CHARS).collect::<Vec<_>>().into_iter().rev().collect();
        format!("Last lines:\n{clipped}")
    }

    /// Start the engine (if needed) and wait until it is ready.
    fn ensure_engine(&mut self) -> Result<(), Value> {
        if self.child.is_some() && self.state == "ready" {
            return Ok(());
        }
        self.spawn()
    }

    fn spawn(&mut self) -> Result<(), Value> {
        let runtime = self.runtime.describe_runtime();
        if runtime.get("ok").and_then(Value::as_bool) != Some(true) {
            let missing = runtime.get("missing").and_then(Value::as_array).cloned().unwrap_or_default();
            let names: Vec<String> = missing.iter().filter_map(Value::as_str).map(str::to_string).collect();
            let error = json!({ "code": "runtime_missing", "message": names.join(" ") });
            self.set_state("error", Some(error.clone()));
            return Err(error);
        }
        let Some(python) = self.runtime.python.clone() else {
            return Err(json!({ "code": "runtime_missing", "message": "python" }));
        };
        if let Some(dir) = self.log_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let token = random_hex(32);
        self.token = Some(token.clone());
        self.port = None;
        let base_env: BTreeMap<String, String> = std::env::vars().collect();
        let launch = engine_launch(&self.runtime, &self.user_data_dir, &base_env, &token, std::process::id(), &self.log_path, now_ms());
        self.set_state("starting", None);
        self.stderr_tail.clear();

        let args: Vec<String> = launch
            .get("args")
            .and_then(Value::as_array)
            .map(|args| args.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let env: Vec<(String, String)> = launch
            .get("env")
            .and_then(Value::as_object)
            .map(|env| env.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
            .unwrap_or_default();

        let mut command = Command::new(&python);
        command.args(&args).current_dir(&self.user_data_dir);
        command.env_clear();
        command.envs(env);
        // stdin ignored: the engine never reads it.
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut process = match command.spawn() {
            Ok(process) => process,
            Err(err) => {
                let error = json!({ "code": "engine_failed", "message": format!("Engine could not start: {err}") });
                self.set_state("error", Some(error.clone()));
                return Err(error);
            }
        };

        let (tx, rx) = mpsc::channel::<String>();
        if let Some(stdout) = process.stdout.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        let stderr_tail = Arc::new(Mutex::new(Vec::<String>::new()));
        if let Some(mut stderr) = process.stderr.take() {
            let tail = stderr_tail.clone();
            std::thread::spawn(move || {
                let mut buffer = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buffer) {
                    if n == 0 {
                        break;
                    }
                    let text = String::from_utf8_lossy(&buffer[..n]).to_string();
                    if let Ok(mut tail) = tail.lock() {
                        for line in text.lines() {
                            tail.push(line.to_string());
                            if tail.len() > STDERR_TAIL_LINES {
                                tail.remove(0);
                            }
                        }
                    }
                }
            });
        }
        self.child = Some(EngineHandle { process, lines: rx, stderr: stderr_tail });

        let deadline = Instant::now() + Duration::from_millis(START_TIMEOUT_MS);
        loop {
            self.pump();
            if self.state == "ready" {
                if launch.get("shipped").and_then(Value::as_bool) == Some(true) {
                    self.schedule_legacy_cache_sweep();
                }
                return Ok(());
            }
            if self.state == "error" {
                self.kill_engine();
                return Err(self.error.clone().unwrap_or_else(|| json!({ "code": "engine_failed" })));
            }
            if self.child.is_none() {
                return Err(json!({ "code": "engine_failed", "message": "Engine exited while starting." }));
            }
            if Instant::now() >= deadline {
                let message = format!("Engine did not get ready in {} s. {}", START_TIMEOUT_MS / 1000, self.tail());
                let error = json!({ "code": "engine_timeout", "message": message });
                self.set_state("error", Some(error.clone()));
                self.kill_engine();
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn pump(&mut self) {
        loop {
            let next = self.child.as_ref().map(|h| h.lines.try_recv());
            match next {
                Some(Ok(line)) => self.on_engine_line(&line),
                Some(Err(TryRecvError::Empty)) | None => break,
                Some(Err(TryRecvError::Disconnected)) => {
                    self.handle_exit();
                    return;
                }
            }
        }
        let exited = self.child.as_mut().and_then(|h| h.process.try_wait().ok().flatten());
        if exited.is_some() {
            self.handle_exit();
        }
    }

    fn on_engine_line(&mut self, line: &str) {
        let Ok(message) = serde_json::from_str::<Value>(line) else { return };
        match message.get("event").and_then(Value::as_str).unwrap_or("") {
            "ready" => {
                if let Some(port) = message.get("port").and_then(Value::as_u64).filter(|p| *p > 0 && *p <= 65535) {
                    self.port = Some(port as u16);
                    self.set_state("ready", None);
                }
            }
            "fatal" => {
                let text = message.get("message").and_then(Value::as_str).unwrap_or("engine fatal").to_string();
                self.set_state("error", Some(json!({ "code": "engine_failed", "message": text })));
            }
            "screen" => self.on_screen(&message),
            "work" => self.on_work(&message),
            "visual" => self.on_visual(&message),
            "world" => self.on_world(&message),
            "soul" => self.on_soul(&message),
            "run" => self.on_run(&message),
            _ => {}
        }
    }

    fn handle_exit(&mut self) {
        let Some(handle) = self.child.take() else { return };
        if let Ok(lines) = handle.stderr.lock() {
            self.stderr_tail = lines.clone();
        }
        self.port = None;
        self.token = None;
        self.end_screen("stopped", None);
        self.fail_open_work("The engine stopped before the work finished.");
        self.fail_open_visuals();
        self.fail_open_worlds();
        self.fail_open_souls();
        let tail = self.tail();
        if self.shutting_down {
            return;
        }
        if self.state == "starting" {
            self.set_state("error", Some(json!({ "code": "engine_failed", "message": format!("Engine exited right after starting. {tail}") })));
        } else if self.state == "ready" {
            self.set_state("error", Some(json!({ "code": "engine_exited", "message": format!("Engine stopped (code unknown). {tail}").trim() })));
        }
    }

    fn kill_engine(&mut self) {
        let Some(mut handle) = self.child.take() else { return };
        let pid = handle.process.id();
        #[cfg(windows)]
        {
            let pid_text = pid.to_string();
            let _ = Command::new("taskkill")
                .args(["/PID", pid_text.as_str(), "/T", "/F"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
        }
        let _ = handle.process.kill();
        let _ = handle.process.wait();
    }

    /// Engine off, all open runs failed, state stopped.
    pub fn stop(&mut self) -> Value {
        self.cancel_idle_stop();
        self.end_screen("stopped", None);
        self.fail_open_work("The engine was stopped before the work finished.");
        self.fail_open_visuals();
        self.fail_open_worlds();
        self.fail_open_souls();
        self.session = None;
        self.work_cloud = None;
        self.kill_engine();
        self.port = None;
        self.token = None;
        if self.state != "stopped" {
            self.set_state("stopped", None);
        }
        json!({ "ok": true })
    }

    /// App is quitting: whole tree, now.
    pub fn shutdown(&mut self) {
        self.shutting_down = true;
        self.cancel_idle_stop();
        self.kill_engine();
        self.state = "stopped".to_string();
    }

    // ── HTTP to the engine ────────────────────────────────────────────

    fn http(&mut self, method: &str, url: &str, headers: Vec<(String, String)>, body: Option<&Value>) -> Result<(u16, Value), String> {
        let Some(transport) = self.transport.as_mut() else {
            return Err("no HTTP transport in this build".to_string());
        };
        let body = body.map(|b| b.to_string());
        transport.request(method, url, &headers, body)
    }

    fn request(&mut self, method: &str, route: &str, body: Option<&Value>) -> Result<(u16, Value), Value> {
        let (Some(port), Some(token)) = (self.port, self.token.clone()) else {
            return Err(json!({ "code": "engine_stopped", "message": "Engine is not running." }));
        };
        if self.child.is_none() {
            return Err(json!({ "code": "engine_stopped", "message": "Engine is not running." }));
        }
        let url = format!("http://127.0.0.1:{port}{route}");
        let headers = vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("x-stonic-voice-token".to_string(), token),
        ];
        self.http(method, &url, headers, body)
            .map_err(|err| json!({ "code": "engine_unreachable", "message": err }))
    }

    /// Gateway session (plan + brain model) before a conversation starts.
    fn open_cloud_session(&mut self, config: &Config) -> Result<Value, Value> {
        let access = self.cloud_access.clone();
        if access.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(json!({ "code": access.get("code").cloned().unwrap_or(json!("cloud_signin")) }));
        }
        let (Some(gateway), Some(token)) = (access.get("gateway").and_then(Value::as_str), access.get("token").and_then(Value::as_str)) else {
            return Err(json!({ "code": "cloud_signin" }));
        };
        let url = gateway
            .trim_end_matches('/')
            .replacen("wss:", "https:", 1)
            .replacen("ws:", "http:", 1);
        let headers = vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("authorization".to_string(), format!("Bearer {token}")),
        ];
        // An empty object body: Google's edge answers 411 to a bodyless POST.
        let (status, body) = self
            .http("POST", &format!("{url}/v1/voice-beta/session"), headers, Some(&json!({})))
            .map_err(|err| json!({ "code": "cloud_unavailable", "message": err }))?;
        if status != 200 {
            let code = match status {
                401 | 403 => "cloud_signin",
                402 => "cloud_no_plan",
                429 => "cloud_limit",
                404 => "cloud_not_live",
                _ => "cloud_unavailable",
            };
            let resets = body.pointer("/error/resets_at").and_then(Value::as_str).unwrap_or("");
            return Err(json!({ "code": code, "message": if code == "cloud_limit" && !resets.is_empty() { format!("resets_at={resets}") } else { String::new() } }));
        }
        let model = clean(body.pointer("/brain/model").unwrap_or(&Value::Null), 120);
        if !model_id_ok(&model) {
            return Err(json!({ "code": "cloud_unavailable", "message": "gateway did not name a model" }));
        }
        let reasoning = clean(body.pointer(&format!("/brain/reasoning/{}", config.thinking)).unwrap_or(&Value::Null), 20);
        let purpose = clean(body.pointer("/brain/purpose").unwrap_or(&Value::Null), 40);
        let transcribe = model_id_ok(&clean(body.pointer("/transcribe/model").unwrap_or(&Value::Null), 120));
        let mut cloud = Map::new();
        cloud.insert("url".to_string(), json!(url));
        cloud.insert("token".to_string(), json!(token));
        cloud.insert("brain_model".to_string(), json!(model));
        cloud.insert(
            "brain_provider".to_string(),
            json!(if body.pointer("/brain/provider").and_then(Value::as_str) == Some("anthropic") { "anthropic" } else { "openai" }),
        );
        cloud.insert("reasoning".to_string(), json!(reasoning));
        cloud.insert("purpose".to_string(), json!(if purpose.is_empty() { "voice_beta_brain".to_string() } else { purpose }));
        if transcribe {
            cloud.insert("transcribe".to_string(), json!(true));
        }
        Ok(Value::Object(cloud))
    }

    fn work_cloud_session(&mut self, config: &Config) -> Result<Value, Value> {
        if let Some(cached) = &self.work_cloud {
            let at = cached.get("at").and_then(Value::as_i64).unwrap_or(0);
            if now_ms() - at < WORK_CLOUD_TTL_MS {
                if let Some(cloud) = cached.get("cloud") {
                    return Ok(cloud.clone());
                }
            }
        }
        let opened = self.open_cloud_session(config)?;
        self.work_cloud = Some(json!({ "at": now_ms(), "cloud": opened.clone() }));
        Ok(opened)
    }

    /// Classic work route: cloud, own Claude / OpenRouter-Claude key, or Gemini.
    fn work_route(&self, config: &Config) -> Value {
        let mode = self.mode(config);
        if mode == "cloud" {
            return json!({ "ok": true, "mode": mode });
        }
        let provider = self.provider(config);
        if !self.acts(config, &provider) {
            return json!({ "ok": false, "code": "brain_not_claude" });
        }
        if self.brain_key(config, &provider).is_empty() {
            return json!({ "ok": false, "code": format!("{provider}_key_missing") });
        }
        json!({ "ok": true, "mode": mode, "provider": provider })
    }

    // ── Screen work (the engine's hands) ─────────────────────────────

    fn on_screen(&mut self, message: &Value) {
        let phase = message.get("phase").and_then(Value::as_str).unwrap_or("");
        if phase == "start" {
            self.end_screen("stopped", None);
            self.screen_runs += 1;
            let max_steps = message.get("max_steps").and_then(Value::as_u64).filter(|n| *n > 0);
            let overlay_id = self.overlay_run.as_ref().and_then(|r| r.get("id")).cloned();
            let id = format!("beta-{}", self.screen_runs);
            let mut screen = Map::new();
            screen.insert("id".to_string(), json!(id));
            if let Some(max_steps) = max_steps {
                screen.insert("maxSteps".to_string(), json!(max_steps));
            }
            if let Some(overlay_id) = &overlay_id {
                screen.insert("overlayId".to_string(), overlay_id.clone());
            }
            self.screen = Some(Value::Object(screen));
            let task = clean(message.get("task").unwrap_or(&Value::Null), 200);
            if let Some(overlay_id) = overlay_id {
                self.overlay_event(json!({
                    "event": "step", "id": overlay_id, "step": 0,
                    "max_steps": max_steps, "thought": clean(message.get("task").unwrap_or(&Value::Null), 120),
                    "action": "",
                }));
            } else {
                let id = self.screen.as_ref().and_then(|s| s.get("id")).cloned().unwrap_or(Value::Null);
                self.overlay_event(json!({
                    "event": "task_queued", "id": id, "source": "voice", "max_steps": max_steps,
                    "task": if task.is_empty() { "Working on your screen".to_string() } else { task },
                }));
                self.overlay_event(json!({ "event": "task_started", "id": id, "max_steps": max_steps }));
            }
        } else if phase == "step" && self.screen.is_some() {
            let screen = self.screen.clone().unwrap_or(Value::Null);
            let id = screen.get("overlayId").or_else(|| screen.get("id")).cloned().unwrap_or(Value::Null);
            let max_steps = screen.get("maxSteps").cloned().unwrap_or(Value::Null);
            self.overlay_event(json!({
                "event": "step", "id": id, "step": message.get("step").and_then(Value::as_i64).unwrap_or(0),
                "max_steps": max_steps, "thought": clean(message.get("label").unwrap_or(&Value::Null), 120), "action": "",
            }));
        } else if phase == "end" {
            let status = match message.get("status").and_then(Value::as_str) {
                Some(s @ ("done" | "stopped" | "interrupted")) => s,
                _ => "done",
            };
            self.end_screen(status, message.get("steps").and_then(Value::as_u64));
        }
    }

    /// Classic PC work also shows on the overlay: one frame at a time.
    fn overlay_work(&mut self, event: &Value) {
        let id = event.get("task").and_then(Value::as_str).unwrap_or("").to_string();
        let kind = event.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == "started" {
            if self.overlay_run.is_some() {
                return;
            }
            self.overlay_run = Some(json!({ "id": id }));
            let text = self.work_texts.get(&id).cloned().or_else(|| event.get("text").and_then(Value::as_str).map(str::to_string)).unwrap_or_else(|| "Working on your PC".to_string());
            self.overlay_event(json!({ "event": "task_queued", "id": id, "source": "voice", "task": text }));
            self.overlay_event(json!({ "event": "task_started", "id": id }));
            return;
        }
        let same = self.overlay_run.as_ref().and_then(|r| r.get("id")).and_then(Value::as_str) == Some(id.as_str());
        if !same {
            return;
        }
        if kind == "step" {
            self.overlay_event(json!({
                "event": "step", "id": id, "step": event.get("step").cloned().unwrap_or(json!(0)),
                "thought": event.get("label").cloned().unwrap_or(Value::Null), "action": "",
            }));
        } else if kind == "done" {
            self.overlay_run = None;
            if self.screen.as_ref().and_then(|s| s.get("overlayId")).and_then(Value::as_str) == Some(id.as_str()) {
                self.screen = None;
            }
            let status = match event.get("status").and_then(Value::as_str) {
                Some("completed") => "done",
                Some(other) => other,
                None => "done",
            };
            self.overlay_event(json!({
                "event": "task_done", "id": id, "status": status,
                "summary": event.get("report").cloned().unwrap_or(Value::Null),
                "steps": event.get("steps").cloned().unwrap_or(json!(0)),
            }));
        }
    }

    fn end_screen(&mut self, status: &str, steps: Option<u64>) {
        let Some(screen) = self.screen.take() else { return };
        if screen.get("overlayId").is_none() {
            self.overlay_event(json!({ "event": "task_done", "id": screen.get("id").cloned().unwrap_or(Value::Null), "status": status, "steps": steps, "summary": "" }));
        }
    }

    fn overlay_event(&mut self, event: Value) {
        self.events.push(json!({ "channel": "overlay", "payload": event }));
    }

    /// The real computer agent is busy: Beta's hands yield (one mouse).
    pub fn on_computer_event(&mut self, event: &Value) {
        let busy = match event.get("event").and_then(Value::as_str) {
            Some("task_queued" | "task_starting" | "task_started" | "step" | "stopping") => Some(true),
            Some("task_done" | "process_exit") => Some(false),
            _ => None,
        };
        let Some(busy) = busy else { return };
        if busy == self.computer_busy {
            return;
        }
        self.computer_busy = busy;
        self.push_mouse();
        if busy && self.screen.is_some() {
            self.interrupt_work();
        }
    }

    fn push_mouse(&mut self) {
        if self.child.is_none() || self.state != "ready" {
            return;
        }
        let busy = self.computer_busy;
        let _ = self.request("POST", "/beta/mouse", Some(&json!({ "busy": busy })));
    }

    /// Stop the running PC work (HUD Esc). The conversation keeps going.
    pub fn interrupt_work(&mut self) -> Value {
        if self.child.is_none() || self.state != "ready" {
            return json!({ "ok": true, "stopped": false });
        }
        match self.request("POST", "/beta/interrupt", None) {
            Ok((_, data)) => json!({ "ok": true, "stopped": data.get("stopped").and_then(Value::as_bool).unwrap_or(false) }),
            Err(_) => json!({ "ok": true, "stopped": false }),
        }
    }

    /// A routine cue: Fonix speaks first (`/beta/cue`).
    pub fn cue(&mut self, text: &str) -> Value {
        let body = text.trim();
        if body.is_empty() {
            return json!({ "ok": false, "code": "bad_request", "delivered": false });
        }
        if self.child.is_none() || self.state != "ready" {
            return json!({ "ok": false, "code": "not_ready", "delivered": false });
        }
        match self.request("POST", "/beta/cue", Some(&json!({ "text": body.chars().take(4000).collect::<String>() }))) {
            Ok((_, data)) => json!({ "ok": true, "delivered": data.get("delivered").and_then(Value::as_bool).unwrap_or(false) }),
            Err(_) => json!({ "ok": false, "code": "engine_unreachable", "delivered": false }),
        }
    }

    // ── Classic voice work (engine work.py) ──────────────────────────

    /// Voice joined Classic: keep the engine warm so the first PC task is fast.
    pub fn work_warm(&mut self) -> Value {
        self.classic_live = true;
        let config = self.read_config();
        let route = self.work_route(&config);
        if route.get("ok").and_then(Value::as_bool) != Some(true) {
            return json!({ "ok": true, "warmed": false, "code": route.get("code").cloned().unwrap_or(Value::Null) });
        }
        self.cancel_idle_stop();
        if let Err(err) = self.ensure_engine() {
            return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")) });
        }
        if route.get("mode").and_then(Value::as_str) == Some("cloud") {
            if let Err(err) = self.work_cloud_session(&config) {
                return json!({ "ok": true, "warmed": true, "cloud": false, "code": err.get("code").cloned().unwrap_or(Value::Null) });
            }
        }
        json!({ "ok": true, "warmed": true })
    }

    /// Classic conversation over: stop the engine after a while, unless needed.
    pub fn work_idle(&mut self) -> Value {
        self.classic_live = false;
        if self.child.is_some() && self.session.is_none() {
            self.schedule_idle_stop(WORK_KEEP_WARM_MS);
        }
        json!({ "ok": true })
    }

    /// Gemini Live's `agent_task`: hand the work to the engine's brain.
    pub fn work_task(&mut self, args: &Value) -> Value {
        let desk = args.get("desk").and_then(Value::as_str).unwrap_or("");
        let text = clean(args.get("text").unwrap_or(&Value::Null), MAX_WORK_TEXT_CHARS);
        if !work_id_ok(desk) || text.is_empty() {
            return json!({ "ok": false, "code": "bad_request" });
        }
        let requested_task = args.get("task").and_then(Value::as_str).unwrap_or("");
        let task_id = if work_id_ok(requested_task) { requested_task.to_string() } else { format!("task-{}", random_hex(5)) };
        let config = self.read_config();
        let route = self.work_route(&config);
        if route.get("ok").and_then(Value::as_bool) != Some(true) {
            return route;
        }
        self.cancel_idle_stop();
        if let Err(err) = self.ensure_engine() {
            return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) });
        }
        let mut cloud: Option<Value> = None;
        if route.get("mode").and_then(Value::as_str) == Some("cloud") {
            match self.work_cloud_session(&config) {
                Ok(opened) => {
                    if opened.get("brain_provider").and_then(Value::as_str) != Some("anthropic") {
                        return json!({ "ok": false, "code": "cloud_no_agent" });
                    }
                    cloud = Some(opened);
                }
                Err(err) => {
                    return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(Value::Null), "message": err.get("message").cloned().unwrap_or(json!("")) });
                }
            }
        }
        let mut payload = self.engine_payload(&config, None, cloud.as_ref(), None);
        let brain_is_gemini = payload.pointer("/brain/provider").and_then(Value::as_str) == Some("gemini");
        if let Some(old) = payload.get("keys").and_then(Value::as_object).cloned() {
            if let Some(map) = payload.get_mut("keys").and_then(Value::as_object_mut) {
                let mut new = old;
                if !brain_is_gemini {
                    new.insert("gemini".to_string(), json!(""));
                }
                new.insert("gemini_backup".to_string(), json!(""));
                *map = new;
            }
        }
        if let Value::Object(map) = &mut payload {
            map.insert("agent".to_string(), json!({ "user_name": clean(args.get("userName").unwrap_or(&Value::Null), 60) }));
        }
        let intent = match args.get("intent").and_then(Value::as_str) {
            Some(i @ ("task" | "update" | "resume")) => i,
            _ => "task",
        };
        let body = json!({ "desk": desk, "task": task_id, "text": text, "config": payload, "intent": intent });
        match self.request("POST", "/work/task", Some(&body)) {
            Ok((status, data)) => {
                if status != 200 || data.get("ok").and_then(Value::as_bool) != Some(true) {
                    return json!({ "ok": false, "code": data.get("code").cloned().unwrap_or(json!("work_rejected")), "message": data.get("message").cloned().unwrap_or(json!("")) });
                }
                let started = data.get("task").and_then(Value::as_str).unwrap_or(task_id.as_str()).to_string();
                self.work_tasks.insert(started.clone(), desk.to_string());
                self.work_texts.insert(started.clone(), text);
                self.push_mouse();
                let mut out = Map::new();
                out.insert("ok".to_string(), json!(true));
                out.insert("task".to_string(), json!(started));
                out.insert("joined".to_string(), json!(data.get("joined").and_then(Value::as_bool).unwrap_or(false)));
                if data.get("duplicate").and_then(Value::as_bool) == Some(true) {
                    out.insert("duplicate".to_string(), json!(true));
                }
                Value::Object(out)
            }
            Err(err) => json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) }),
        }
    }

    pub fn work_stop(&mut self, desk: &str) -> Value {
        if !work_id_ok(desk) {
            return json!({ "ok": false, "code": "bad_request" });
        }
        if self.child.is_none() || self.state != "ready" {
            return json!({ "ok": true, "stopped": false });
        }
        match self.request("POST", "/work/stop", Some(&json!({ "desk": desk }))) {
            Ok((_, data)) => json!({ "ok": true, "stopped": data.get("stopped").and_then(Value::as_bool).unwrap_or(false) }),
            Err(_) => json!({ "ok": true, "stopped": false }),
        }
    }

    pub fn work_close(&mut self, desk: &str) -> Value {
        if !work_id_ok(desk) {
            return json!({ "ok": false, "code": "bad_request" });
        }
        if self.child.is_none() || self.state != "ready" {
            return json!({ "ok": true, "closed": false });
        }
        match self.request("POST", "/work/close", Some(&json!({ "desk": desk }))) {
            Ok((_, data)) => json!({ "ok": true, "closed": data.get("closed").and_then(Value::as_bool).unwrap_or(false) }),
            Err(_) => json!({ "ok": true, "closed": false }),
        }
    }

    pub fn work_status(&mut self, desk: &str) -> Value {
        if !work_id_ok(desk) {
            return json!({ "ok": false, "code": "bad_request" });
        }
        if self.child.is_none() || self.state != "ready" {
            return json!({ "ok": true, "open": false, "busy": false, "task": "", "steps": 0, "jobs": [] });
        }
        match self.request("POST", "/work/status", Some(&json!({ "desk": desk }))) {
            Ok((_, data)) => {
                let jobs: Vec<String> = data
                    .get("jobs")
                    .and_then(Value::as_array)
                    .map(|jobs| jobs.iter().map(|j| clean(j, 160)).filter(|j| !j.is_empty()).collect())
                    .unwrap_or_default();
                let mut out = Map::new();
                out.insert("ok".to_string(), json!(true));
                out.insert("open".to_string(), json!(data.get("open").and_then(Value::as_bool).unwrap_or(false)));
                out.insert("busy".to_string(), json!(data.get("busy").and_then(Value::as_bool).unwrap_or(false)));
                out.insert("task".to_string(), json!(data.get("task").and_then(Value::as_str).unwrap_or("")));
                out.insert("steps".to_string(), json!(data.get("steps").and_then(Value::as_i64).unwrap_or(0)));
                out.insert("jobs".to_string(), json!(jobs));
                if data.get("starting").and_then(Value::as_bool) == Some(true) {
                    out.insert("starting".to_string(), json!(true));
                }
                if data.get("stopping").and_then(Value::as_bool) == Some(true) {
                    out.insert("stopping".to_string(), json!(true));
                }
                Value::Object(out)
            }
            Err(_) => json!({ "ok": true, "open": false, "busy": false, "task": "", "steps": 0, "jobs": [] }),
        }
    }

    // ── Visual Hub drawer ─────────────────────────────────────────────

    pub fn visual_run(&mut self, args: &Value) -> Value {
        let run = args.get("run").and_then(Value::as_str).unwrap_or("");
        let kind = args.get("kind").and_then(Value::as_str).unwrap_or("");
        let system = args.get("system").and_then(Value::as_str).unwrap_or("").trim();
        let prompt = args.get("prompt").and_then(Value::as_str).unwrap_or("").trim();
        if !work_id_ok(run) || kind != "page" || system.is_empty() || prompt.is_empty() {
            return json!({ "ok": false, "code": "bad_request" });
        }
        if system.chars().count() > MAX_VISUAL_SYSTEM_CHARS {
            return json!({ "ok": false, "code": "bad_request", "message": "system prompt too long" });
        }
        let config = self.read_config();
        let route = self.work_route(&config);
        if route.get("ok").and_then(Value::as_bool) != Some(true) {
            return route;
        }
        self.cancel_idle_stop();
        if let Err(err) = self.ensure_engine() {
            return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) });
        }
        let mut cloud: Option<Value> = None;
        if route.get("mode").and_then(Value::as_str) == Some("cloud") {
            match self.work_cloud_session(&config) {
                Ok(opened) => {
                    if opened.get("brain_provider").and_then(Value::as_str) != Some("anthropic") {
                        self.idle_after_visual();
                        return json!({ "ok": false, "code": "cloud_no_agent" });
                    }
                    cloud = Some(opened);
                }
                Err(err) => {
                    self.idle_after_visual();
                    return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(Value::Null), "message": err.get("message").cloned().unwrap_or(json!("")) });
                }
            }
        }
        let mut payload = self.engine_payload(&config, None, cloud.as_ref(), None);
        self.strip_extra_gemini_key(&mut payload);
        let prompt: String = prompt.chars().take(MAX_VISUAL_PROMPT_CHARS).collect();
        let body = json!({ "run": run, "kind": kind, "system": system, "prompt": prompt, "config": payload });
        let result = match self.request("POST", "/visual/run", Some(&body)) {
            Ok((status, data)) => {
                if status != 200 || data.get("ok").and_then(Value::as_bool) != Some(true) {
                    json!({ "ok": false, "code": data.get("code").cloned().unwrap_or(json!("visual_rejected")), "message": data.get("message").cloned().unwrap_or(json!("")) })
                } else {
                    self.visual_runs.insert(run.to_string());
                    let via = if route.get("mode").and_then(Value::as_str) == Some("cloud") { "cloud".to_string() } else { route.get("provider").and_then(Value::as_str).unwrap_or("unknown").to_string() };
                    json!({ "ok": true, "run": run, "route": via })
                }
            }
            Err(err) => json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) }),
        };
        self.idle_after_visual();
        result
    }

    pub fn visual_warm(&mut self, kind: &str, system: &str) -> Value {
        let system = system.trim();
        if kind != "page" || system.is_empty() || system.chars().count() > MAX_VISUAL_SYSTEM_CHARS {
            return json!({ "ok": false, "code": "bad_request" });
        }
        if self.child.is_none() || self.state != "ready" {
            return json!({ "ok": true, "warmed": false });
        }
        let config = self.read_config();
        let route = self.work_route(&config);
        if route.get("ok").and_then(Value::as_bool) != Some(true) {
            return json!({ "ok": true, "warmed": false, "code": route.get("code").cloned().unwrap_or(Value::Null) });
        }
        let mut cloud: Option<Value> = None;
        if route.get("mode").and_then(Value::as_str) == Some("cloud") {
            match self.work_cloud_session(&config) {
                Ok(opened) if opened.get("brain_provider").and_then(Value::as_str) == Some("anthropic") => cloud = Some(opened),
                _ => return json!({ "ok": true, "warmed": false }),
            }
        }
        let mut payload = self.engine_payload(&config, None, cloud.as_ref(), None);
        self.strip_extra_gemini_key(&mut payload);
        match self.request("POST", "/visual/warm", Some(&json!({ "kind": kind, "system": system, "config": payload }))) {
            Ok((status, data)) => json!({ "ok": true, "warmed": status == 200 && data.get("ok").and_then(Value::as_bool) == Some(true) }),
            Err(_) => json!({ "ok": true, "warmed": false }),
        }
    }

    pub fn visual_stop(&mut self, run: &str) -> Value {
        if !work_id_ok(run) {
            return json!({ "ok": false, "code": "bad_request" });
        }
        if self.child.is_none() || self.state != "ready" {
            return json!({ "ok": true, "stopped": false });
        }
        match self.request("POST", "/visual/stop", Some(&json!({ "run": run }))) {
            Ok((_, data)) => json!({ "ok": true, "stopped": data.get("stopped").and_then(Value::as_bool).unwrap_or(false) }),
            Err(_) => json!({ "ok": true, "stopped": false }),
        }
    }

    fn idle_after_visual(&mut self) {
        if self.child.is_some() && self.session.is_none() && !self.classic_live {
            self.schedule_idle_stop(WORK_KEEP_WARM_MS);
        }
    }

    fn strip_extra_gemini_key(&self, payload: &mut Value) {
        let brain_is_gemini = payload.pointer("/brain/provider").and_then(Value::as_str) == Some("gemini");
        if let Some(keys) = payload.get_mut("keys").and_then(Value::as_object_mut) {
            if !brain_is_gemini {
                keys.insert("gemini".to_string(), json!(""));
            }
            keys.insert("gemini_backup".to_string(), json!(""));
        }
    }

    fn on_visual(&mut self, message: &Value) {
        let run = message.get("run").and_then(Value::as_str).unwrap_or("");
        let kind = message.get("kind").and_then(Value::as_str).unwrap_or("");
        if !work_id_ok(run) {
            return;
        }
        if kind == "delta" {
            let text: String = message.get("text").and_then(Value::as_str).unwrap_or("").chars().take(MAX_VISUAL_DELTA_CHARS).collect();
            if !text.is_empty() {
                self.send_visual(json!({ "run": run, "kind": kind, "text": text }));
            }
        } else if kind == "started" {
            self.send_visual(json!({ "run": run, "kind": kind, "warm": message.get("warm").and_then(Value::as_bool).unwrap_or(false) }));
        } else if kind == "done" {
            self.visual_runs.remove(run);
            let status = match message.get("status").and_then(Value::as_str) {
                Some(s @ ("done" | "failed" | "stopped")) => s,
                _ => "failed",
            };
            self.send_visual(json!({
                "run": run, "kind": kind, "status": status,
                "error": clean(message.get("error").unwrap_or(&Value::Null), 40),
                "detail": clean(message.get("detail").unwrap_or(&Value::Null), 300),
                "truncated": message.get("truncated").and_then(Value::as_bool).unwrap_or(false),
                "outputTokens": message.get("output_tokens").and_then(Value::as_i64).unwrap_or(0),
                "ms": message.get("ms").and_then(Value::as_i64).unwrap_or(0),
                "firstMs": message.get("first_ms").and_then(Value::as_i64).unwrap_or(0),
                "warm": message.get("warm").and_then(Value::as_bool).unwrap_or(false),
            }));
            self.idle_after_visual();
        }
    }

    fn send_visual(&mut self, event: Value) {
        self.events.push(json!({ "channel": "voice-beta:visual", "payload": event }));
    }

    fn fail_open_visuals(&mut self) {
        let runs: Vec<String> = self.visual_runs.iter().cloned().collect();
        for run in runs {
            self.send_visual(json!({
                "run": run, "kind": "done", "status": "failed", "error": "engine_stopped", "detail": "",
                "truncated": false, "outputTokens": 0, "ms": 0, "firstMs": 0, "warm": false,
            }));
        }
        self.visual_runs.clear();
    }

    // ── Your world brief ──────────────────────────────────────────────

    pub fn world_run(&mut self, args: &Value) -> Value {
        let run = args.get("run").and_then(Value::as_str).unwrap_or("");
        let system = args.get("system").and_then(Value::as_str).unwrap_or("").trim();
        let prompt = args.get("prompt").and_then(Value::as_str).unwrap_or("").trim();
        if !work_id_ok(run) || system.is_empty() || prompt.is_empty() {
            return json!({ "ok": false, "code": "bad_request" });
        }
        if system.chars().count() > MAX_WORLD_SYSTEM_CHARS {
            return json!({ "ok": false, "code": "bad_request", "message": "system prompt too long" });
        }
        let config = self.read_config();
        let route = self.work_route(&config);
        if route.get("ok").and_then(Value::as_bool) != Some(true) {
            return json!({ "ok": false, "code": route.get("code").cloned().unwrap_or(Value::Null) });
        }
        self.cancel_idle_stop();
        if let Err(err) = self.ensure_engine() {
            return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) });
        }
        let mut cloud: Option<Value> = None;
        if route.get("mode").and_then(Value::as_str) == Some("cloud") {
            match self.work_cloud_session(&config) {
                Ok(opened) => {
                    if opened.get("brain_provider").and_then(Value::as_str) != Some("anthropic") {
                        self.idle_after_visual();
                        return json!({ "ok": false, "code": "cloud_no_agent" });
                    }
                    cloud = Some(opened);
                }
                Err(err) => {
                    self.idle_after_visual();
                    return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(Value::Null), "message": err.get("message").cloned().unwrap_or(json!("")) });
                }
            }
        }
        let mut payload = self.engine_payload(&config, None, cloud.as_ref(), None);
        self.strip_extra_gemini_key(&mut payload);
        let memory_dir = self.world_memory_dir();
        self.world_runs.insert(run.to_string());
        let prompt: String = prompt.chars().take(MAX_WORLD_PROMPT_CHARS).collect();
        let mut body = Map::new();
        body.insert("run".to_string(), json!(run));
        body.insert("system".to_string(), json!(system));
        body.insert("prompt".to_string(), json!(prompt));
        body.insert("config".to_string(), payload);
        body.insert("max_searches".to_string(), json!(MAX_WORLD_SEARCHES));
        if !memory_dir.is_empty() {
            body.insert("memory_dir".to_string(), json!(memory_dir));
        }
        let result = match self.request("POST", "/world/run", Some(&Value::Object(body))) {
            Ok((status, data)) => {
                if status != 200 || data.get("ok").and_then(Value::as_bool) != Some(true) {
                    self.world_runs.remove(run);
                    json!({ "ok": false, "code": data.get("code").cloned().unwrap_or(json!("world_rejected")), "message": data.get("message").cloned().unwrap_or(json!("")) })
                } else {
                    let via = if route.get("mode").and_then(Value::as_str) == Some("cloud") { "cloud".to_string() } else { route.get("provider").and_then(Value::as_str).unwrap_or("unknown").to_string() };
                    json!({ "ok": true, "run": run, "route": via, "memory": data.get("memory").and_then(Value::as_bool).unwrap_or(false) })
                }
            }
            Err(err) => {
                self.world_runs.remove(run);
                json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) })
            }
        };
        self.idle_after_visual();
        result
    }

    pub fn world_stop(&mut self, run: &str) -> Value {
        if !work_id_ok(run) {
            return json!({ "ok": false, "code": "bad_request" });
        }
        if self.child.is_none() || self.state != "ready" {
            return json!({ "ok": true, "stopped": false });
        }
        match self.request("POST", "/world/stop", Some(&json!({ "run": run }))) {
            Ok((_, data)) => json!({ "ok": true, "stopped": data.get("stopped").and_then(Value::as_bool).unwrap_or(false) }),
            Err(_) => json!({ "ok": true, "stopped": false }),
        }
    }

    fn world_memory_dir(&self) -> String {
        match &self.file_memory_folder {
            Some(folder) => self.memory_dir(&folder.to_string_lossy()),
            None => String::new(),
        }
    }

    fn on_world(&mut self, message: &Value) {
        let run = message.get("run").and_then(Value::as_str).unwrap_or("");
        let kind = message.get("kind").and_then(Value::as_str).unwrap_or("");
        if !work_id_ok(run) || !self.world_runs.contains(run) {
            return;
        }
        if kind == "search" {
            let id = message.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            let query = message.get("query").and_then(Value::as_str).unwrap_or("").to_string();
            let n = message.get("n").and_then(Value::as_i64).unwrap_or(0);
            self.world_search(run, &id, &query, n);
        } else if kind == "started" {
            self.send_world(json!({ "run": run, "kind": kind, "memory": message.get("memory").and_then(Value::as_bool).unwrap_or(false) }));
        } else if kind == "step" {
            let tool = message.get("tool").and_then(Value::as_str).unwrap_or("");
            if !matches!(tool, "read" | "search" | "write") {
                return;
            }
            self.send_world(json!({
                "run": run, "kind": kind, "tool": tool,
                "detail": clean(message.get("detail").unwrap_or(&Value::Null), 120),
                "n": message.get("n").and_then(Value::as_i64).unwrap_or(0),
            }));
        } else if kind == "done" {
            self.world_runs.remove(run);
            let status = match message.get("status").and_then(Value::as_str) {
                Some(s @ ("done" | "failed" | "stopped")) => s,
                _ => "failed",
            };
            let sources: Vec<Value> = message
                .get("sources")
                .and_then(Value::as_array)
                .map(|sources| {
                    sources
                        .iter()
                        .filter(|s| s.get("uri").and_then(Value::as_str).map(|u| u.to_lowercase().starts_with("https://")).unwrap_or(false))
                        .take(MAX_WORLD_SOURCES)
                        .map(|s| {
                            json!({
                                "uri": s.get("uri").and_then(Value::as_str).unwrap_or("").chars().take(2000).collect::<String>(),
                                "title": clean(s.get("title").unwrap_or(&Value::Null), 160),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let text: String = message.get("text").and_then(Value::as_str).unwrap_or("").chars().take(MAX_WORLD_BRIEF_CHARS).collect();
            let mut event = Map::new();
            event.insert("run".to_string(), json!(run));
            event.insert("kind".to_string(), json!(kind));
            event.insert("status".to_string(), json!(status));
            event.insert("error".to_string(), json!(clean(message.get("error").unwrap_or(&Value::Null), 40)));
            event.insert("detail".to_string(), json!(clean(message.get("detail").unwrap_or(&Value::Null), 300)));
            event.insert("text".to_string(), json!(text));
            event.insert("sources".to_string(), json!(sources));
            event.insert("searches".to_string(), json!(message.get("searches").and_then(Value::as_i64).unwrap_or(0)));
            event.insert("reads".to_string(), json!(message.get("reads").and_then(Value::as_i64).unwrap_or(0)));
            event.insert("ms".to_string(), json!(message.get("ms").and_then(Value::as_i64).unwrap_or(0)));
            if let Some(cost) = message.get("cost_usd").and_then(Value::as_f64) {
                event.insert("costUsd".to_string(), json!(cost));
            }
            self.send_world(Value::Object(event));
            self.idle_after_visual();
        }
    }

    fn world_search(&mut self, run: &str, id: &str, raw_query: &str, n: i64) {
        let query = raw_query.split_whitespace().collect::<Vec<_>>().join(" ");
        self.send_world(json!({ "run": run, "kind": "step", "tool": "search", "detail": query.chars().take(120).collect::<String>(), "n": n }));
        let result = self.search(&query);
        let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let code = result.get("code").cloned().unwrap_or(Value::Null);
        self.send_world(json!({ "run": run, "kind": "searched", "ok": ok, "code": code, "n": n }));
        let text = if ok {
            result.get("text").and_then(Value::as_str).unwrap_or("").to_string()
        } else {
            crate::services::web_search::failure_text(&result)
        };
        let body = json!({
            "run": run, "id": id, "ok": ok, "text": text,
            "sources": result.get("sources").cloned().unwrap_or_else(|| json!([])),
        });
        let _ = self.request("POST", "/world/search-result", Some(&body));
    }

    fn send_world(&mut self, event: Value) {
        self.events.push(json!({ "channel": "voice-beta:world", "payload": event }));
    }

    fn fail_open_worlds(&mut self) {
        let runs: Vec<String> = self.world_runs.iter().cloned().collect();
        for run in runs {
            self.send_world(json!({
                "run": run, "kind": "done", "status": "failed", "error": "engine_stopped", "detail": "",
                "text": "", "sources": [], "searches": 0, "reads": 0, "ms": 0,
            }));
        }
        self.world_runs.clear();
    }

    // ── Stonic's soul (awareness brain) ───────────────────────────────

    pub fn soul_think(&mut self, args: &Value) -> Value {
        let run = args.get("run").and_then(Value::as_str).unwrap_or("");
        let mode = args.get("mode").and_then(Value::as_str).unwrap_or("");
        let system = args.get("system").and_then(Value::as_str).unwrap_or("").trim();
        let prompt = args.get("prompt").and_then(Value::as_str).unwrap_or("").trim();
        if !work_id_ok(run) || !matches!(mode, "moment" | "sleep") || system.is_empty() || prompt.is_empty() {
            return json!({ "ok": false, "code": "bad_request" });
        }
        if system.chars().count() > MAX_SOUL_SYSTEM_CHARS {
            return json!({ "ok": false, "code": "bad_request", "message": "system prompt too long" });
        }
        let images: Vec<String> = args
            .get("images")
            .and_then(Value::as_array)
            .map(|images| {
                images
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|url| url.len() <= MAX_SOUL_IMAGE_CHARS && soul_image_ok(url))
                    .take(MAX_SOUL_IMAGES)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let config = self.read_config();
        let route = self.work_route(&config);
        if route.get("ok").and_then(Value::as_bool) != Some(true) {
            return json!({ "ok": false, "code": route.get("code").cloned().unwrap_or(Value::Null) });
        }
        if self.file_memory_folder.is_none() {
            return json!({ "ok": false, "code": "no_memory" });
        }
        self.cancel_idle_stop();
        if let Err(err) = self.ensure_engine() {
            return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) });
        }
        let mut cloud: Option<Value> = None;
        if route.get("mode").and_then(Value::as_str) == Some("cloud") {
            match self.work_cloud_session(&config) {
                Ok(opened) => {
                    if opened.get("brain_provider").and_then(Value::as_str) != Some("anthropic") {
                        self.idle_after_visual();
                        return json!({ "ok": false, "code": "cloud_no_agent" });
                    }
                    cloud = Some(opened);
                }
                Err(err) => {
                    self.idle_after_visual();
                    return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(Value::Null), "message": err.get("message").cloned().unwrap_or(json!("")) });
                }
            }
        }
        let mut payload = self.engine_payload(&config, None, cloud.as_ref(), None);
        self.strip_extra_gemini_key(&mut payload);
        let memory_dir = self.world_memory_dir();
        if memory_dir.is_empty() {
            self.idle_after_visual();
            return json!({ "ok": false, "code": "no_memory" });
        }
        self.soul_runs.insert(run.to_string());
        let prompt: String = prompt.chars().take(MAX_SOUL_PROMPT_CHARS).collect();
        // The app prompt; Claude Code's "# Memory" rules would be appended by
        // FileMemoryService.agentSetup, which is not part of this module.
        let system = system.to_string();
        let body = json!({
            "run": run, "mode": mode, "system": system, "prompt": prompt, "images": images,
            "config": payload, "memory_dir": memory_dir,
        });
        let result = match self.request("POST", "/soul/think", Some(&body)) {
            Ok((status, data)) => {
                if status != 200 || data.get("ok").and_then(Value::as_bool) != Some(true) {
                    self.soul_runs.remove(run);
                    json!({ "ok": false, "code": data.get("code").cloned().unwrap_or(json!("soul_rejected")), "message": data.get("message").cloned().unwrap_or(json!("")) })
                } else {
                    let via = if route.get("mode").and_then(Value::as_str) == Some("cloud") { "cloud".to_string() } else { route.get("provider").and_then(Value::as_str).unwrap_or("unknown").to_string() };
                    json!({ "ok": true, "run": run, "route": via })
                }
            }
            Err(err) => {
                self.soul_runs.remove(run);
                json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) })
            }
        };
        self.idle_after_visual();
        result
    }

    pub fn soul_stop(&mut self, run: &str) -> Value {
        if !work_id_ok(run) {
            return json!({ "ok": false, "code": "bad_request" });
        }
        if self.child.is_none() || self.state != "ready" {
            return json!({ "ok": true, "stopped": false });
        }
        match self.request("POST", "/soul/stop", Some(&json!({ "run": run }))) {
            Ok((_, data)) => json!({ "ok": true, "stopped": data.get("stopped").and_then(Value::as_bool).unwrap_or(false) }),
            Err(_) => json!({ "ok": true, "stopped": false }),
        }
    }

    fn on_soul(&mut self, message: &Value) {
        let run = message.get("run").and_then(Value::as_str).unwrap_or("");
        let kind = message.get("kind").and_then(Value::as_str).unwrap_or("");
        if !work_id_ok(run) || !self.soul_runs.contains(run) {
            return;
        }
        if kind == "started" {
            self.send_soul(json!({ "run": run, "kind": kind, "images": message.get("images").and_then(Value::as_i64).unwrap_or(0) }));
        } else if kind == "step" {
            let tool = message.get("tool").and_then(Value::as_str).unwrap_or("");
            if !matches!(tool, "read" | "write") {
                return;
            }
            self.send_soul(json!({
                "run": run, "kind": kind, "tool": tool,
                "file": clean(message.get("file").unwrap_or(&Value::Null), 120),
                "action": clean(message.get("action").unwrap_or(&Value::Null), 12),
                "n": message.get("n").and_then(Value::as_i64).unwrap_or(0),
            }));
        } else if kind == "done" {
            self.soul_runs.remove(run);
            let status = match message.get("status").and_then(Value::as_str) {
                Some(s @ ("done" | "failed" | "stopped")) => s,
                _ => "failed",
            };
            let writes: Vec<Value> = message
                .get("writes")
                .and_then(Value::as_array)
                .map(|writes| {
                    writes
                        .iter()
                        .filter(|w| w.get("file").and_then(Value::as_str).is_some())
                        .take(20)
                        .map(|w| json!({
                            "file": clean(w.get("file").unwrap_or(&Value::Null), 120),
                            "action": if w.get("action").and_then(Value::as_str) == Some("created") { "created" } else { "updated" },
                        }))
                        .collect()
                })
                .unwrap_or_default();
            let text: String = message.get("text").and_then(Value::as_str).unwrap_or("").chars().take(MAX_SOUL_TEXT_CHARS).collect();
            let mut event = Map::new();
            event.insert("run".to_string(), json!(run));
            event.insert("kind".to_string(), json!(kind));
            event.insert("status".to_string(), json!(status));
            event.insert("error".to_string(), json!(clean(message.get("error").unwrap_or(&Value::Null), 40)));
            event.insert("detail".to_string(), json!(clean(message.get("detail").unwrap_or(&Value::Null), 300)));
            event.insert("text".to_string(), json!(text));
            event.insert("writes".to_string(), json!(writes));
            event.insert("reads".to_string(), json!(message.get("reads").and_then(Value::as_i64).unwrap_or(0)));
            event.insert("ms".to_string(), json!(message.get("ms").and_then(Value::as_i64).unwrap_or(0)));
            event.insert("model".to_string(), json!(clean(message.get("model").unwrap_or(&Value::Null), 80)));
            if let Some(cost) = message.get("cost_usd").and_then(Value::as_f64) {
                event.insert("costUsd".to_string(), json!(cost));
            }
            self.send_soul(Value::Object(event));
            self.idle_after_visual();
        }
    }

    fn send_soul(&mut self, event: Value) {
        self.events.push(json!({ "channel": "voice-beta:soul", "payload": event }));
    }

    fn fail_open_souls(&mut self) {
        let runs: Vec<String> = self.soul_runs.iter().cloned().collect();
        for run in runs {
            self.send_soul(json!({
                "run": run, "kind": "done", "status": "failed", "error": "engine_stopped", "detail": "",
                "text": "", "writes": [], "reads": 0, "ms": 0, "model": "",
            }));
        }
        self.soul_runs.clear();
    }

    // ── Classic work events ───────────────────────────────────────────

    fn on_work(&mut self, message: &Value) {
        let kind = message.get("kind").and_then(Value::as_str).unwrap_or("");
        if !matches!(kind, "started" | "step" | "step_failed" | "job" | "done") {
            return;
        }
        let desk = message.get("desk").and_then(Value::as_str).unwrap_or("");
        let task = message.get("task").and_then(Value::as_str).unwrap_or("");
        if !work_id_ok(desk) || !work_id_ok(task) {
            return;
        }
        let mut event = Map::new();
        event.insert("desk".to_string(), json!(desk));
        event.insert("task".to_string(), json!(task));
        event.insert("kind".to_string(), json!(kind));
        if kind == "started" {
            self.work_tasks.insert(task.to_string(), desk.to_string());
            let origin = match message.get("origin").and_then(Value::as_str) {
                Some(o @ ("task" | "notice" | "followup")) => o,
                _ => "task",
            };
            event.insert("origin".to_string(), json!(origin));
            if origin == "followup" {
                event.insert("text".to_string(), json!(clean(message.get("text").unwrap_or(&Value::Null), 300)));
            }
        } else if kind == "step" {
            event.insert("step".to_string(), json!(message.get("step").and_then(Value::as_i64).unwrap_or(0)));
            event.insert("label".to_string(), json!(clean(message.get("label").unwrap_or(&Value::Null), 160)));
        } else if kind == "step_failed" {
            event.insert("step".to_string(), json!(message.get("step").and_then(Value::as_i64).unwrap_or(0)));
            event.insert("output".to_string(), json!(clean(message.get("output").unwrap_or(&Value::Null), 400)));
        } else if kind == "job" {
            event.insert("status".to_string(), json!(clean(message.get("status").unwrap_or(&Value::Null), 20)));
            event.insert("label".to_string(), json!(clean(message.get("label").unwrap_or(&Value::Null), 160)));
            event.insert("running".to_string(), json!(message.get("running").and_then(Value::as_i64).unwrap_or(0)));
        } else if kind == "done" {
            self.work_tasks.remove(task);
            self.work_texts.remove(task);
            let origin = match message.get("origin").and_then(Value::as_str) {
                Some(o @ ("task" | "notice" | "followup")) => o,
                _ => "task",
            };
            event.insert("origin".to_string(), json!(origin));
            let error_text = format!(
                "{} {}",
                message.get("error_kind").and_then(Value::as_str).unwrap_or(""),
                message.get("error").and_then(Value::as_str).unwrap_or("")
            )
            .to_lowercase();
            let auth_failure = ["auth", "billing", "401", "402", "403", "signin", "sign-in", "sign in", "plan"]
                .iter()
                .any(|needle| error_text.contains(*needle));
            if message.get("status").and_then(Value::as_str) == Some("failed") && auth_failure {
                self.work_cloud = None;
            }
            let status = match message.get("status").and_then(Value::as_str) {
                Some(s @ ("completed" | "failed" | "stopped")) => s,
                _ => "failed",
            };
            event.insert("status".to_string(), json!(status));
            event.insert("report".to_string(), json!(clean(message.get("report").unwrap_or(&Value::Null), 6000)));
            event.insert("steps".to_string(), json!(message.get("steps").and_then(Value::as_i64).unwrap_or(0)));
            let jobs: Vec<String> = message
                .get("jobs")
                .and_then(Value::as_array)
                .map(|jobs| jobs.iter().map(|job| clean(job, 160)).filter(|job| !job.is_empty()).collect())
                .unwrap_or_default();
            event.insert("jobs".to_string(), json!(jobs));
            if let Some(error) = message.get("error").filter(|e| !e.is_null()) {
                event.insert("error".to_string(), json!(clean(error, 600)));
            }
            if let Some(error_kind) = message.get("error_kind").filter(|e| !e.is_null()) {
                event.insert("errorKind".to_string(), json!(clean(error_kind, 40)));
            }
            if message.get("error").map(|e| !e.is_null()).unwrap_or(false) {
                let config = self.read_config();
                if self.mode(&config) == "custom" {
                    event.insert("provider".to_string(), json!(self.provider(&config)));
                }
            }
        }
        let event = Value::Object(event);
        self.overlay_work(&event);
        self.send_work(event);
    }

    fn send_work(&mut self, event: Value) {
        self.events.push(json!({ "channel": "voice-beta:work", "payload": event }));
    }

    fn fail_open_work(&mut self, reason: &str) {
        let tasks: Vec<(String, String)> = self.work_tasks.iter().map(|(t, d)| (t.clone(), d.clone())).collect();
        for (task, desk) in tasks {
            self.send_work(json!({
                "desk": desk, "task": task, "kind": "done", "origin": "task",
                "status": "failed", "report": "", "steps": 0, "jobs": [], "error": reason,
            }));
        }
        self.work_tasks.clear();
        self.work_texts.clear();
        if let Some(overlay) = self.overlay_run.take() {
            let id = overlay.get("id").cloned().unwrap_or(Value::Null);
            self.overlay_event(json!({ "event": "task_done", "id": id, "status": "error", "summary": reason, "steps": 0 }));
        }
    }

    // ── Run accounting (telemetry) ───────────────────────────────────

    fn on_run(&mut self, message: &Value) {
        let mode = message.get("mode").and_then(Value::as_str).unwrap_or("");
        let status = message.get("status").and_then(Value::as_str).unwrap_or("");
        if !matches!(mode, "new" | "classic") || !matches!(status, "completed" | "failed" | "stopped") {
            return;
        }
        let count = |value: Option<&Value>, max: i64| -> i64 {
            match value.and_then(Value::as_f64) {
                Some(n) if n.is_finite() && n > 0.0 => (n.floor() as i64).min(max),
                _ => 0,
            }
        };
        let tools: Vec<Value> = message
            .get("tools")
            .and_then(Value::as_array)
            .map(|items| {
                let mut tools: Vec<Value> = Vec::new();
                for item in items {
                    if tools.len() >= RUN_MAX_TOOLS {
                        break;
                    }
                    let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                    if !run_tool_ok(name) || tools.iter().any(|t| t.get("name").and_then(Value::as_str) == Some(name)) {
                        continue;
                    }
                    tools.push(json!({ "name": name, "calls": count(item.get("calls"), 10000), "errors": count(item.get("errors"), 10000) }));
                }
                tools
            })
            .unwrap_or_default();
        let error_kind = message.get("error_kind").and_then(Value::as_str).filter(|k| run_kind_ok(*k)).unwrap_or("");
        let mut run = Map::new();
        run.insert("mode".to_string(), json!(mode));
        run.insert("route".to_string(), json!(self.run_route()));
        run.insert(
            "trigger".to_string(),
            json!(match message.get("trigger").and_then(Value::as_str) {
                Some(t @ ("user" | "cue" | "notice")) => t,
                _ => "user",
            }),
        );
        run.insert("status".to_string(), json!(status));
        run.insert("errorKind".to_string(), json!(if status == "failed" { if error_kind.is_empty() { "unknown" } else { error_kind } } else { "" }));
        run.insert("steps".to_string(), json!(count(message.get("steps"), 10000)));
        run.insert("toolCalls".to_string(), json!(count(message.get("tool_calls"), 10000)));
        run.insert("toolErrors".to_string(), json!(count(message.get("tool_errors"), 10000)));
        run.insert("held".to_string(), json!(count(message.get("held"), 10000)));
        run.insert("refused".to_string(), json!(count(message.get("refused"), 10000)));
        run.insert("durationMs".to_string(), json!(count(message.get("duration_ms"), 24 * 60 * 60 * 1000)));
        run.insert("tools".to_string(), json!(tools));
        if mode == "classic" {
            run.insert(
                "origin".to_string(),
                json!(match message.get("origin").and_then(Value::as_str) {
                    Some(o @ ("task" | "notice" | "followup")) => o,
                    _ => "task",
                }),
            );
        }
        self.runs.push(Value::Object(run));
    }

    fn run_route(&self) -> &'static str {
        let config = self.read_config();
        if self.mode(&config) == "cloud" {
            return "cloud";
        }
        match self.provider(&config).as_str() {
            "anthropic" => "anthropic",
            "openrouter" => "openrouter",
            "gemini" => "gemini",
            _ => "unknown",
        }
    }

    // ── Public session API ───────────────────────────────────────────

    pub fn start(&mut self, args: &Value) -> Value {
        self.cancel_idle_stop();
        let config = self.read_config();
        let missing = self.missing(&config);
        let character = args.get("character");
        let starting = !clean(character.and_then(|c| c.get("prompt")).unwrap_or(&Value::Null), MAX_PROMPT_CHARS).is_empty();
        let wait_from = Instant::now();
        if let Err(err) = self.ensure_engine() {
            return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null), "missing": missing });
        }
        let engine_wait_ms = wait_from.elapsed().as_millis() as f64;
        let mut cloud: Option<Value> = None;
        let mut gateway_ms: Option<f64> = None;
        if starting && self.mode(&config) == "cloud" {
            let from = Instant::now();
            match self.open_cloud_session(&config) {
                Ok(opened) => {
                    gateway_ms = Some(from.elapsed().as_millis() as f64);
                    cloud = Some(opened);
                }
                Err(err) => {
                    return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("cloud_unavailable")), "message": err.get("message").cloned().unwrap_or(json!("")), "missing": missing });
                }
            }
        }
        let agent = args.get("agent");
        let mut payload = self.engine_payload(&config, character, cloud.as_ref(), agent);
        if starting {
            if let Value::Object(map) = &mut payload {
                map.insert(
                    "timing".to_string(),
                    start_timing(args.get("startedAt").cloned().unwrap_or(Value::Null), engine_wait_ms, gateway_ms, now_ms()),
                );
            }
        }
        let mut agent_on = false;
        if starting {
            match self.request("POST", "/beta/config", Some(&payload)) {
                Ok((status, data)) => {
                    if status != 200 {
                        return json!({ "ok": false, "code": data.get("code").cloned().unwrap_or(json!("config_rejected")), "message": data.get("message").cloned().unwrap_or(json!("")) });
                    }
                    agent_on = data.pointer("/config/agent/on").and_then(Value::as_bool) == Some(true);
                    self.session = Some(json!({
                        "mode": if cloud.is_some() { "cloud" } else { "custom" },
                        "provider": if cloud.is_some() { Value::Null } else { json!(self.provider(&config)) },
                    }));
                    self.push_mouse();
                }
                Err(err) => {
                    return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) });
                }
            }
        }
        let clip = starting && payload.get("clip").and_then(Value::as_bool) == Some(true);
        json!({
            "ok": true,
            "url": format!("http://127.0.0.1:{}", self.port.unwrap_or(0)),
            "token": self.token,
            "missing": missing,
            "agent": agent_on,
            "clip": clip,
        })
    }

    /// Provider's models (also the key check). Without a key, the saved one.
    pub fn check_provider(&mut self, provider: &str, key: &str) -> Value {
        if !in_list(&PROVIDERS, provider) {
            return json!({ "ok": false, "code": "bad_provider" });
        }
        let config = self.read_config();
        let draft = clean_key(&json!(key));
        let use_key = if draft.is_empty() { self.brain_key(&config, provider) } else { draft };
        if use_key.is_empty() {
            return json!({ "ok": false, "code": format!("{provider}_key_missing") });
        }
        self.cancel_idle_stop();
        if let Err(err) = self.ensure_engine() {
            return json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) });
        }
        match self.request("POST", "/beta/models", Some(&json!({ "provider": provider, "key": use_key }))) {
            Ok((_, data)) => {
                if !data.is_null() {
                    data
                } else {
                    json!({ "ok": false, "code": "engine_failed" })
                }
            }
            Err(err) => json!({ "ok": false, "code": err.get("code").cloned().unwrap_or(json!("engine_failed")), "message": err.get("message").cloned().unwrap_or(Value::Null) }),
        }
    }

    /// The brain's web_search tool.
    pub fn web_search(&mut self, query: &str) -> Value {
        let query = query.trim();
        if query.is_empty() {
            return json!({ "ok": false, "text": "query parameter is required and must be a non-empty string." });
        }
        let result = self.search(query);
        if result.get("ok").and_then(Value::as_bool) == Some(true) {
            return json!({
                "ok": true,
                "text": result.get("text").cloned().unwrap_or_else(|| json!("")),
                "sources": result.get("sources").cloned().unwrap_or_else(|| json!([])),
            });
        }
        json!({ "ok": false, "text": crate::services::web_search::failure_text(&result) })
    }

    /// One web search through the host's search service (curl).
    // shortcut: runs inline under the manager lock; the engine is waiting for
    // the answer, so other manager work queues behind it for a few seconds.
    fn search(&self, query: &str) -> Value {
        let config = self.read_config();
        let keys = json!({
            "gemini": self.brain_key(&config, "gemini"),
            "anthropic": self.brain_key(&config, "anthropic"),
            "openrouter": self.brain_key(&config, "openrouter"),
        });
        crate::services::web_search::search_with_own_keys(
            &keys,
            query,
            &crate::services::web_search::CurlPoster,
            now_ms() as f64,
            &|_line| {},
        )
    }

    /// The conversation ended (engine stays warm).
    pub fn hangup(&mut self) -> Value {
        self.end_screen("stopped", None);
        if self.child.is_none() || self.state != "ready" {
            return json!({ "ok": true });
        }
        let _ = self.request("POST", "/beta/hangup", None);
        json!({ "ok": true })
    }

    /// The user left Beta: conversation off, keys forgotten, engine later.
    pub fn leave(&mut self) -> Value {
        self.end_screen("stopped", None);
        self.session = None;
        if self.child.is_none() {
            return json!({ "ok": true });
        }
        if self.state == "ready" {
            let _ = self.request("POST", "/beta/forget", None);
        }
        self.schedule_idle_stop(KEEP_WARM_MS);
        json!({ "ok": true })
    }

    fn schedule_idle_stop(&mut self, ms: u64) {
        self.cancel_idle_stop();
        self.idle_at = Some(Instant::now() + Duration::from_millis(ms));
    }

    fn cancel_idle_stop(&mut self) {
        self.idle_at = None;
    }

    /// Drives the idle-stop and legacy-cache timers.
    pub fn tick(&mut self, _now: i64) {
        self.pump();
        if self.idle_at.map(|at| Instant::now() >= at).unwrap_or(false) {
            self.idle_at = None;
            if !self.classic_live {
                if !self.work_tasks.is_empty()
                    || !self.visual_runs.is_empty()
                    || !self.world_runs.is_empty()
                    || !self.soul_runs.is_empty()
                {
                    self.schedule_idle_stop(KEEP_WARM_MS);
                } else {
                    self.stop();
                }
            }
        }
        if let Some((at, prefix, target)) = self.legacy_sweep.clone() {
            if Instant::now() >= at {
                self.legacy_sweep = None;
                let _ = self.sweep_legacy_cache(&prefix, &target);
            }
        }
    }

    fn schedule_legacy_cache_sweep(&mut self) {
        if self.legacy_sweep.is_some() {
            return;
        }
        let Some(root) = self.runtime.root.clone() else { return };
        let Some(dirs) = legacy_bytecode_dir(&self.user_data_dir, &root) else { return };
        let prefix = PathBuf::from(dirs.get("prefix").and_then(Value::as_str).unwrap_or(""));
        let target = PathBuf::from(dirs.get("target").and_then(Value::as_str).unwrap_or(""));
        if prefix.as_os_str().is_empty() || target.as_os_str().is_empty() {
            return;
        }
        self.legacy_sweep = Some((Instant::now() + Duration::from_millis(LEGACY_CACHE_SWEEP_DELAY_MS), prefix, target));
    }

    fn sweep_legacy_cache(&self, prefix: &Path, target: &Path) -> bool {
        if !target.exists() {
            return false;
        }
        let _ = std::fs::remove_dir_all(target);
        let mut dir = target.parent().map(Path::to_path_buf);
        while let Some(current) = dir {
            if !current.starts_with(prefix) {
                break;
            }
            let empty = std::fs::read_dir(&current).map(|mut d| d.next().is_none()).unwrap_or(false);
            if !empty {
                break;
            }
            if std::fs::remove_dir(&current).is_err() {
                break;
            }
            if current.as_path() == prefix {
                break;
            }
            dir = current.parent().map(Path::to_path_buf);
        }
        true
    }

    // ── Notebooks and attachments ────────────────────────────────────

    /// Delete a Beta notebook (SDK session file and its sub-agent folder).
    pub fn forget_session(&self, id: &str) -> Value {
        let session_id = id.to_lowercase();
        if !session_id_ok(&session_id) {
            return json!({ "ok": false, "code": "bad_session" });
        }
        let projects = self.user_data_dir.join("voice-beta-agent").join("projects");
        let mut removed = 0;
        if let Ok(entries) = std::fs::read_dir(&projects) {
            for entry in entries.flatten() {
                if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                for name in [format!("{session_id}.jsonl"), session_id.clone()] {
                    let target = entry.path().join(name);
                    if !target.exists() {
                        continue;
                    }
                    if std::fs::remove_dir_all(&target).or_else(|_| std::fs::remove_file(&target)).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        json!({ "ok": true, "removed": removed })
    }

    /// Pasted files that have no disk path: write them under the user data
    /// folder and return the paths. `files` = `[{ name, mimeType, data }]`.
    pub fn stage_files(&mut self, files: &Value) -> Value {
        let Some(files) = files.as_array() else {
            return json!({ "ok": false, "code": "bad_files" });
        };
        if files.is_empty() || files.len() > MAX_ATTACHMENTS {
            return json!({ "ok": false, "code": "bad_files" });
        }
        let mut decoded: Vec<(String, Vec<u8>)> = Vec::new();
        for file in files {
            let raw = file.get("data").and_then(Value::as_str).unwrap_or("");
            let payload = match raw.find(',') {
                Some(index) if raw.starts_with("data:") => &raw[index + 1..],
                _ => raw,
            };
            let Some(buffer) = base64_decode(payload) else {
                return json!({ "ok": false, "code": "bad_files" });
            };
            if buffer.is_empty() || buffer.len() > MAX_ATTACHMENT_BYTES {
                return json!({ "ok": false, "code": "bad_files" });
            }
            let name = safe_file_name(file.get("name").and_then(Value::as_str).unwrap_or(""), file.get("mimeType").and_then(Value::as_str).unwrap_or(""));
            decoded.push((name, buffer));
        }
        let root = self.user_data_dir.join(ATTACHMENTS_DIR);
        self.sweep_attachments(&root);
        let dir = root.join(format!("{}-{}", now_ms(), random_hex(4)));
        if let Err(err) = std::fs::create_dir_all(&dir) {
            return json!({ "ok": false, "code": "stage_failed", "message": err.to_string() });
        }
        let mut used: BTreeSet<String> = BTreeSet::new();
        let mut paths = Vec::new();
        for (name, buffer) in decoded {
            let ext = Path::new(&name).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
            let stem = name.strip_suffix(ext.as_str()).unwrap_or(name.as_str()).to_string();
            let mut unique = name.clone();
            let mut n = 2;
            while used.contains(&unique.to_lowercase()) {
                unique = format!("{stem} ({n}){ext}");
                n += 1;
            }
            used.insert(unique.to_lowercase());
            let target = dir.join(unique.as_str());
            match std::fs::write(&target, &buffer) {
                Ok(()) => paths.push(json!(target.to_string_lossy().to_string())),
                Err(err) => return json!({ "ok": false, "code": "stage_failed", "message": err.to_string() }),
            }
        }
        json!({ "ok": true, "paths": paths })
    }

    fn sweep_attachments(&self, root: &Path) {
        let Ok(entries) = std::fs::read_dir(root) else { return };
        let cutoff_ms = now_ms() - ATTACHMENT_KEEP_MS;
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let target = entry.path();
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
            if let Some(modified) = modified {
                if modified < cutoff_ms {
                    let _ = std::fs::remove_dir_all(&target);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn start_timing_keeps_only_sane_numbers() {
        let timing = start_timing(json!(1000), 12.4, Some(3.6), 4000);
        assert_eq!(timing["engine_wait_ms"], json!(12));
        assert_eq!(timing["gateway_ms"], json!(4));
        assert_eq!(timing["since_click_ms"], json!(3000));

        let timing = start_timing(json!(1000), -5.0, Some(f64::NAN), 4000);
        assert_eq!(timing["engine_wait_ms"], json!(0));
        assert!(timing.get("gateway_ms").is_none());

        // Older than ten minutes or an unreadable stamp: no since_click_ms.
        let stale = start_timing(json!(0), 0.0, None, 10 * 60 * 1000 + 1);
        assert!(stale.get("since_click_ms").is_none());
        let unknown = start_timing(Value::Null, 0.0, None, 4000);
        assert!(unknown.get("since_click_ms").is_none());
    }

    #[test]
    fn engine_launch_shipped_bytecode_runs_without_pycache() {
        let mut runtime = VoiceRuntime::new();
        runtime.server = Some(PathBuf::from(r"C:\voice\server.py"));
        runtime.bytecode = true;
        let launch = engine_launch(&runtime, Path::new(r"C:\data"), &BTreeMap::new(), "tok", 42, Path::new(r"C:\data\log"), 1000);
        assert_eq!(launch["args"], json!(["-B", r"C:\voice\server.py"]));
        assert_eq!(launch["env"]["STONIC_VOICE_TOKEN"], json!("tok"));
        assert_eq!(launch["env"]["STONIC_VOICE_PARENT_PID"], json!("42"));
        assert!(launch["env"].get("PYTHONPYCACHEPREFIX").is_none());
        assert_eq!(launch["shipped"], json!(true));
    }

    #[test]
    fn engine_launch_source_run_moves_pycache_and_drops_user_brain_env() {
        let mut runtime = VoiceRuntime::new();
        runtime.server = Some(PathBuf::from(r"C:\voice\server.py"));
        runtime.bytecode = false;
        let mut base = BTreeMap::new();
        base.insert("ANTHROPIC_API_KEY".to_string(), "user-key".to_string());
        base.insert("KEEP_ME".to_string(), "1".to_string());
        let launch = engine_launch(&runtime, Path::new(r"C:\data"), &base, "tok", 1, Path::new(r"C:\data\log"), 1000);
        assert_eq!(launch["args"], json!([r"C:\voice\server.py"]));
        assert_eq!(launch["env"]["KEEP_ME"], json!("1"));
        assert!(launch["env"].get("ANTHROPIC_API_KEY").is_none());
        let prefix = launch["env"]["PYTHONPYCACHEPREFIX"].as_str().unwrap();
        assert!(prefix.starts_with(r"C:\data"));
    }

    #[cfg(windows)]
    #[test]
    fn memory_dir_only_releases_the_service_folder() {
        let mut manager = VoiceBetaManager::new(Path::new(r"C:\data"));
        manager.set_file_memory_folder(Some(PathBuf::from(r"C:\Memory")));
        let actual = Path::new(r"C:\Memory").to_string_lossy().to_string();
        assert_eq!(manager.memory_dir(r"c:\memory"), format!("{actual}{}", std::path::MAIN_SEPARATOR));
        assert_eq!(manager.memory_dir(r"C:\Other"), "");
        assert_eq!(manager.memory_dir(""), "");
    }
}
