//! Rust port of `server.py` — the Fonix Voice engine's front door.
//!
//! One axum app serves both voice assistants:
//!   - New voice (WebRTC, `/api/offer`)
//!   - Classic voice work (`/work/*`, `/visual/*`, `/world/*`, `/soul/*`)
//! over the same Claude Agent SDK brain (`stonic_voice/pipeline.rs`).
//!
//! The app (electron/services/voice-beta-manager.js) launches this binary when
//! the user opens Beta and stops it when they go back:
//!
//!     fonix-voice-engine
//!
//! Environment:
//!     STONIC_VOICE_TOKEN       required. Every request must carry it.
//!     STONIC_VOICE_PORT        optional. Absent = the OS picks a free port.
//!     STONIC_VOICE_PARENT_PID  optional. Engine exits when that process dies.
//!     STONIC_VOICE_LOG         optional. Log file path.
//!     STONIC_VOICE_LOG_LEVEL   optional. INFO (default) or DEBUG.
//!
//! The app is told over stdout, one JSON object per line:
//! `{"event": "ready", "port": 51234, ...}` (see `stonic_voice::host::emit`).
//!
//! Safety: listens on this machine only (127.0.0.1), and no request runs
//! without the token — a website open in the user's browser cannot start
//! talking to this engine about the user's keys.
//!
//! # Assumed `pipeline` surface (pipeline.rs is ported separately)
//!
//! `server.py` calls these `pipeline.py` names; their Rust shapes are assumed
//! here and documented so the two ports line up:
//!
//! - `active_sessions() -> Vec<SessionState>` with `SessionState::public() -> Value`
//! - `resolve_tool(id: &str, payload: &Value) -> bool`
//! - `async interrupt_work() -> bool`, `async compact_now() -> bool`
//! - `async awareness_cue(text: &str) -> bool`
//! - `async manual_turn(state: &str, audio: &[u8], sample_rate: u32) -> bool`
//! - `const MAX_BUFFERED_AUDIO_BYTES: usize`
//! - `async end_all_sessions(reason: &str)`
//! - `fn config_received()`, `fn build_user_params(&Settings)`, `fn preload_agent()`
//! - `async run_session(connection: SmallWebRTCConnection)`
//! - `SmallWebRTCRequest::from_dict(Value) -> Result<_, _>` with `pc_id: Option<String>`
//! - `IceCandidate::from_dict(Value) -> Result<_, _>`
//! - `SmallWebRTCPatchRequest::new(pc_id: String, candidates: Vec<IceCandidate>)`
//! - `SmallWebRTCRequestHandler::{new, handle_web_request, handle_patch_request, close}`

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use regex::Regex;
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;

use stonic_voice::config::{self, Settings};
use stonic_voice::host;
use stonic_voice::pipeline::{
    self, IceCandidate, SmallWebRTCPatchRequest, SmallWebRTCRequest, SmallWebRTCRequestHandler,
};
use stonic_voice::{gemini_relay, hands, providers, soul, visual, work, world, VERSION};

/// Awareness cue (`/beta/cue`) is a handful of sentences from the app.
const MAX_CUE_CHARS: usize = 4000;

/// Push-to-talk rates the app may send (`/beta/turn`).
const TURN_RATES: [u32; 3] = [16000, 24000, 48000];

// ── Process setup ───────────────────────────────────────────────────────────

/// `FONIX_*` aliases fall back to the old `STONIC_*` names.
fn alias_env() {
    let found: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| name.to_string_lossy().starts_with("FONIX_"))
        .collect();
    for (name, value) in found {
        let mut stonic = OsString::from("STONIC_");
        stonic.push(&name.to_string_lossy()[6..]);
        if std::env::var_os(&stonic).is_none() {
            // SAFETY: called from main before the runtime (any thread) exists.
            unsafe { std::env::set_var(&stonic, &value) };
        }
    }
}

/// Windows consoles are often cp1252; Pipecat's banner and Urdu/Hindi text do
/// not fit and the engine died at startup. Rust writes UTF-8 bytes, so switch
/// the console code page instead of reconfiguring streams.
#[cfg(windows)]
mod utf8_console {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleOutputCP(code_page: u32) -> i32;
        fn SetConsoleCP(code_page: u32) -> i32;
    }

    pub fn install() {
        unsafe {
            SetConsoleOutputCP(65001);
            SetConsoleCP(65001);
        }
    }
}

#[cfg(not(windows))]
mod utf8_console {
    pub fn install() {}
}

#[cfg(windows)]
mod parent_handle {
    use std::ffi::c_void;

    type Handle = *mut c_void;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_TIMEOUT: u32 = 0x102; // WAIT_TIMEOUT = still running

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
    }

    /// SYNCHRONIZE: only the right to ask "finished or not". The handle is
    /// opened once, so a recycled pid cannot fool the watcher.
    pub fn open(pid: u32) -> usize {
        unsafe { OpenProcess(SYNCHRONIZE, 0, pid) as usize }
    }

    pub fn alive(handle: usize) -> bool {
        handle != 0 && unsafe { WaitForSingleObject(handle as Handle, 0) == WAIT_TIMEOUT }
    }
}

enum Parent {
    #[cfg(windows)]
    Handle(usize),
    #[cfg(not(windows))]
    Pid(u32),
}

/// Handle to the parent process, to see whether it is still alive.
fn open_parent() -> Option<Parent> {
    let pid: u32 = std::env::var("STONIC_VOICE_PARENT_PID")
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .unwrap_or(0);
    if pid == 0 {
        return None;
    }
    #[cfg(windows)]
    {
        Some(Parent::Handle(parent_handle::open(pid)))
    }
    #[cfg(not(windows))]
    {
        Some(Parent::Pid(pid))
    }
}

fn parent_alive(parent: &Parent) -> bool {
    match parent {
        #[cfg(windows)]
        Parent::Handle(handle) => parent_handle::alive(*handle),
        #[cfg(not(windows))]
        Parent::Pid(pid) => unsafe { libc::kill(*pid as i32, 0) == 0 },
    }
}

/// App crashed or was killed from Task Manager → engine must not linger.
async fn watch_parent() {
    let Some(parent) = open_parent() else { return };
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if !parent_alive(&parent) {
            log::warn!("App band ho gayi — engine bhi band.");
            std::process::exit(0);
        }
    }
}

/// App ne engine kab chalaya (`STONIC_VOICE_SPAWNED_AT`, epoch ms).
fn since_spawn() -> String {
    let spawned: i64 = std::env::var("STONIC_VOICE_SPAWNED_AT")
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .unwrap_or(0);
    if spawned == 0 {
        return "?".to_string();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    format!("{} ms", now.saturating_sub(spawned))
}

// ── Logging (loguru: stderr + optional rotating file) ───────────────────────

const LOG_LIMIT: u64 = 5 * 1024 * 1024; // rotation="5 MB"
const LOG_BACKUPS: u32 = 2; // retention=3 → current + 2

/// Writes to stderr as well as a rotating log file.
struct TeeWriter {
    path: PathBuf,
    file: Option<File>,
    size: u64,
}

impl TeeWriter {
    fn open(path: &PathBuf) -> io::Result<File> {
        OpenOptions::new().create(true).append(true).open(path)
    }

    fn new(path: PathBuf) -> io::Result<Self> {
        let file = Self::open(&path)?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            file: Some(file),
            size,
        })
    }

    fn numbered(&self, n: u32) -> PathBuf {
        let mut name: OsString = self.path.clone().into_os_string();
        name.push(format!(".{n}"));
        PathBuf::from(name)
    }

    fn rotate(&mut self) {
        self.file = None;
        let _ = fs::remove_file(self.numbered(LOG_BACKUPS));
        for n in (1..LOG_BACKUPS).rev() {
            let from = self.numbered(n);
            if from.exists() {
                let _ = fs::rename(&from, self.numbered(n + 1));
            }
        }
        let _ = fs::rename(&self.path, self.numbered(1));
        self.file = Self::open(&self.path).ok();
        self.size = 0;
    }
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = io::stderr().write_all(buf);
        if self.size + buf.len() as u64 > LOG_LIMIT {
            self.rotate();
        }
        if let Some(file) = self.file.as_mut() {
            if file.write_all(buf).is_ok() {
                self.size += buf.len() as u64;
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
        Ok(())
    }
}

fn log_filter() -> log::LevelFilter {
    let level = std::env::var("STONIC_VOICE_LOG_LEVEL")
        .unwrap_or_else(|_| "INFO".to_string())
        .to_uppercase();
    match level.as_str() {
        "TRACE" => log::LevelFilter::Trace,
        "DEBUG" => log::LevelFilter::Debug,
        "WARNING" | "WARN" => log::LevelFilter::Warn,
        "ERROR" | "CRITICAL" => log::LevelFilter::Error,
        _ => log::LevelFilter::Info,
    }
}

/// INFO prints only the session's state (start, stop, delay, error). The
/// user's words and Fonix's answers print only at DEBUG.
fn init_logging() {
    let mut builder = env_logger::Builder::new();
    builder
        .filter_level(log_filter())
        .format_timestamp_secs()
        .target(env_logger::Target::Stderr);
    if let Some(path) = std::env::var_os("STONIC_VOICE_LOG") {
        match TeeWriter::new(PathBuf::from(path)) {
            Ok(tee) => {
                builder.target(env_logger::Target::Pipe(Box::new(tee)));
            }
            Err(_) => {
                builder.target(env_logger::Target::Stderr);
            }
        }
    }
    let _ = builder.try_init();
}

// ── Warm-up (thread, so HTTP routes stay live) ──────────────────────────────

fn warm() {
    let settings = Settings::default();
    let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pipeline::build_user_params(&settings)
    }));
    if let Err(error) = loaded {
        log::debug!("Models pehle se load na ho sake: {error:?}");
    }
    let _ = pipeline::preload_agent();
    log::info!(
        "Engine garam (models + agent ka engine) — app ke chalane ke {} baad",
        since_spawn()
    );
}

// ── App state ──────────────────────────────────────────────────────────────

#[derive(Clone)]
struct AppState {
    token: String,
    handler: Arc<SmallWebRTCRequestHandler>,
}

// ── Small helpers shared by routes ──────────────────────────────────────────

fn json_response(status: StatusCode, value: Value) -> Response {
    (status, Json(value)).into_response()
}

/// `{"ok": false, "code": ..., "message": ..., **extra}` with `status`.
fn refuse(status: StatusCode, code: &str, message: &str, extra: Option<Value>) -> Response {
    let mut object = Map::new();
    object.insert("ok".to_string(), Value::Bool(false));
    object.insert("code".to_string(), Value::String(code.to_string()));
    object.insert("message".to_string(), Value::String(message.to_string()));
    if let Some(Value::Object(extra)) = extra {
        for (key, value) in extra {
            object.insert(key, value);
        }
    }
    json_response(status, Value::Object(object))
}

fn parse_json(body: &[u8]) -> Option<Value> {
    serde_json::from_slice(body).ok()
}

/// Python truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|x| x != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(object) => !object.is_empty(),
    }
}

/// `str(value or "")` for the shapes the app actually sends.
///
/// Non-string containers use JSON text, not Python's `repr` (a documented
/// approximation; the app sends strings here).
fn value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(false) => String::new(),
        Value::Bool(true) => "True".to_string(),
        Value::Number(number) => {
            if number.as_f64() == Some(0.0) {
                String::new()
            } else {
                number.to_string()
            }
        }
        Value::String(text) => text.clone(),
        Value::Array(items) if items.is_empty() => String::new(),
        Value::Object(object) if object.is_empty() => String::new(),
        other => other.to_string(),
    }
}

/// `str(body.get("desk") or "") if isinstance(body, dict) else ""`.
fn desk_of(body: &Value) -> String {
    match body.as_object() {
        Some(object) => object.get("desk").map(value_text).unwrap_or_default(),
        None => String::new(),
    }
}

/// `body.get("run") if isinstance(body, dict) else None`.
fn run_id_of(body: &Value) -> Value {
    match body.as_object() {
        Some(object) => object.get("run").cloned().unwrap_or(Value::Null),
        None => Value::Null,
    }
}

fn clip_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn timing_ms(timing: &Value, name: &str) -> String {
    let number = match timing.get(name) {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::Bool(flag)) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    };
    match number {
        Some(value) if (0.0..3_600_000.0).contains(&value) => format!("{} ms", value.trunc() as i64),
        _ => "?".to_string(),
    }
}

/// App ka "Start" ka hisaab (`voice-beta-manager` `start`) — log only.
fn log_start_timing(timing: Option<&Value>) {
    let Some(timing) = timing else { return };
    if !timing.is_object() {
        return;
    }
    log::info!(
        "Start: app ne {} pehle dabaya — engine ka intezar {}, gateway {}",
        timing_ms(timing, "since_click_ms"),
        timing_ms(timing, "engine_wait_ms"),
        timing_ms(timing, "gateway_ms")
    );
}

// ── Token middleware ───────────────────────────────────────────────────────

fn token_matches(given: &str, token: &str) -> bool {
    use subtle::ConstantTimeEq;
    !token.is_empty() && given.as_bytes().ct_eq(token.as_bytes()).into()
}

async fn require_token(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    // Gemini relay (free-key brain): the Claude Code CLI sends its own ticket,
    // not the engine token. The relay validates the ticket itself.
    let path = request.uri().path();
    if path
        .strip_prefix(gemini_relay::PATH)
        .is_some_and(|rest| rest.starts_with('/'))
    {
        return next.run(request).await;
    }
    let given = request
        .headers()
        .get("x-stonic-voice-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !token_matches(given, &state.token) {
        return refuse(StatusCode::UNAUTHORIZED, "unauthorized", "", None);
    }
    next.run(request).await
}

// ── CORS (Starlette CORSMiddleware equivalent) ──────────────────────────────

static ORIGIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    // Tauri's WebView2 page origin is http://tauri.localhost, not localhost.
    Regex::new(r"^https?://(127\.0\.0\.1|localhost|tauri\.localhost)(:\d+)?$")
        .expect("origin regex")
});

const ALLOWED_METHODS: [&str; 3] = ["GET", "POST", "PATCH"];

fn origin_allowed(origin: &str) -> bool {
    ORIGIN_RE.is_match(origin)
}

fn method_allowed(method: &str) -> bool {
    ALLOWED_METHODS.contains(&method)
}

fn header_value(text: &str) -> HeaderValue {
    HeaderValue::from_str(text).unwrap_or(HeaderValue::from_static("*"))
}

async fn cors(request: Request, next: Next) -> Response {
    let origin = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let allowed = origin.as_deref().is_some_and(origin_allowed);

    let requested_method = request
        .headers()
        .get(header::ACCESS_CONTROL_REQUEST_METHOD)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let preflight = request.method() == Method::OPTIONS
        && allowed
        && !requested_method.is_empty()
        && method_allowed(requested_method);

    if preflight {
        let requested_headers = request
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("*");
        let mut response = StatusCode::OK.into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            header_value(origin.as_deref().unwrap_or("")),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, PATCH"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            header_value(requested_headers),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        return response;
    }

    let mut response = next.run(request).await;
    if allowed {
        if let Some(origin) = origin {
            if let Ok(value) = HeaderValue::from_str(&origin) {
                response
                    .headers_mut()
                    .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
                response
                    .headers_mut()
                    .append(header::VARY, HeaderValue::from_static("Origin"));
            }
        }
    }
    response
}

// ── Push-to-talk body ──────────────────────────────────────────────────────

struct Turn {
    state: String,
    audio: Vec<u8>,
    rate: u32,
}

struct TurnRefusal {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}

fn turn_refusal(status: StatusCode, code: &'static str, message: &'static str) -> TurnRefusal {
    TurnRefusal {
        status,
        code,
        message,
    }
}

/// Max base64 length: pipeline.MAX_BUFFERED_AUDIO_BYTES with a little slack.
fn max_turn_audio_b64(max_buffered: usize) -> usize {
    (max_buffered * 4) / 3 + 16
}

fn parse_turn(body: &Value, max_buffered: usize) -> Result<Turn, TurnRefusal> {
    if !body.is_object() {
        return Err(turn_refusal(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "object chahiye",
        ));
    }
    let state = body.get("state").map(value_text).unwrap_or_default();
    if state != "start" && state != "end" {
        return Err(turn_refusal(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "state: start | end",
        ));
    }
    let raw_audio = body.get("audio").cloned().unwrap_or(Value::Null);
    let mut audio = Vec::new();
    if truthy(&raw_audio) {
        let Some(text) = raw_audio.as_str() else {
            return Err(turn_refusal(
                StatusCode::PAYLOAD_TOO_LARGE,
                "audio_too_large",
                "awaaz bohat lambi hai",
            ));
        };
        if text.chars().count() > max_turn_audio_b64(max_buffered) {
            return Err(turn_refusal(
                StatusCode::PAYLOAD_TOO_LARGE,
                "audio_too_large",
                "awaaz bohat lambi hai",
            ));
        }
        audio = {
            use base64::engine::general_purpose::STANDARD;
            STANDARD.decode(text).map_err(|_| {
                turn_refusal(StatusCode::BAD_REQUEST, "bad_audio", "awaaz parhi nahi gayi")
            })?
        };
    }
    let rate_value = body.get("rate").cloned().unwrap_or(json!(16000));
    let rate = match rate_value.as_u64() {
        Some(number) if TURN_RATES.contains(&(number as u32)) => number as u32,
        _ => {
            return Err(turn_refusal(
                StatusCode::BAD_REQUEST,
                "bad_rate",
                "rate: 16000 | 24000 | 48000",
            ))
        }
    };
    Ok(Turn { state, audio, rate })
}

// ── Routes ────────────────────────────────────────────────────────────────

async fn health() -> Response {
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "version": VERSION,
            // No Pipecat in the Rust engine; the field stays for the app.
            "pipecat": "",
            "configured": config::has_app_config(),
            "sessions": pipeline::active_sessions().len(),
        }),
    )
}

async fn status() -> Response {
    let sessions: Vec<Value> = pipeline::active_sessions()
        .into_iter()
        .map(|state| state.public())
        .collect();
    // `STONIC_VOICE_AUDIT` (scripts/start.js) listed loaded Python modules.
    // Rust has no runtime module registry, so that debug field is not ported.
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "configured": config::has_app_config(),
            "sessions": sessions,
        }),
    )
}

async fn configure(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_config",
            "JSON parha nahi gaya",
            None,
        );
    };
    let settings = match config::set_app_config(&payload) {
        Ok(settings) => settings,
        Err(error) => return refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    };
    pipeline::config_received();
    log_start_timing(payload.get("timing"));
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "missing": config::missing_keys(&settings),
            "config": settings.public(),
        }),
    )
}

async fn models(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    let provider = payload.get("provider").map(value_text).unwrap_or_default();
    let key = payload
        .get("key")
        .map(value_text)
        .unwrap_or_default()
        .trim()
        .to_string();
    json_response(StatusCode::OK, providers::list_models(&provider, &key).await)
}

async fn forget() -> Response {
    pipeline::end_all_sessions("app ne config hata diya").await;
    config::clear_app_config();
    json_response(StatusCode::OK, json!({"ok": true}))
}

async fn hangup() -> Response {
    pipeline::end_all_sessions("app ne session band ki").await;
    json_response(StatusCode::OK, json!({"ok": true}))
}

async fn tool_result(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    let Some(call_id) = payload.get("id").and_then(Value::as_str) else {
        return refuse(StatusCode::BAD_REQUEST, "bad_request", "id chahiye", None);
    };
    // false = that call's wait is over (timed out or the session ended).
    let delivered = pipeline::resolve_tool(call_id, &payload);
    json_response(StatusCode::OK, json!({"ok": true, "delivered": delivered}))
}

async fn mouse(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    let busy = payload.get("busy").map(truthy).unwrap_or(false);
    hands::set_mouse_taken(busy);
    json_response(StatusCode::OK, json!({"ok": true, "busy": busy}))
}

async fn cue(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    let text = payload.get("text").map(value_text).unwrap_or_default();
    let text = text.trim();
    if text.is_empty() {
        return refuse(StatusCode::BAD_REQUEST, "bad_request", "text chahiye", None);
    }
    // false = no conversation, or the brain is busy (the app retries).
    let delivered = pipeline::awareness_cue(&clip_chars(text, MAX_CUE_CHARS)).await;
    json_response(StatusCode::OK, json!({"ok": true, "delivered": delivered}))
}

async fn interrupt() -> Response {
    json_response(
        StatusCode::OK,
        json!({"ok": true, "stopped": pipeline::interrupt_work().await}),
    )
}

async fn compact() -> Response {
    json_response(
        StatusCode::OK,
        json!({"ok": true, "started": pipeline::compact_now().await}),
    )
}

async fn turn(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    let turn = match parse_turn(&payload, pipeline::MAX_BUFFERED_AUDIO_BYTES as usize) {
        Ok(turn) => turn,
        Err(refusal) => return refuse(refusal.status, refusal.code, refusal.message, None),
    };
    let audio = if turn.state == "start" {
        turn.audio
    } else {
        Vec::new()
    };
    let delivered = pipeline::manual_turn(&turn.state, &audio, turn.rate).await;
    json_response(StatusCode::OK, json!({"ok": true, "delivered": delivered}))
}

// ── Classic voice work (work.py) ──────────────────────────────────────────

async fn read_desk(body: Bytes) -> String {
    match parse_json(&body) {
        Some(value) => desk_of(&value),
        None => String::new(),
    }
}

async fn work_task(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    let result = match work::submit(&payload).await {
        Ok(result) => result,
        Err(error) => return refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    };
    if !result.get("ok").map(truthy).unwrap_or(false) {
        let code = result.get("code").map(value_text).unwrap_or_default();
        let code = if code.is_empty() {
            "work_unavailable".to_string()
        } else {
            code
        };
        return refuse(StatusCode::CONFLICT, &code, "", None);
    }
    json_response(StatusCode::OK, result)
}

async fn work_stop(body: Bytes) -> Response {
    let desk = Value::String(read_desk(body).await);
    match work::stop(&desk).await {
        Ok(stopped) => json_response(StatusCode::OK, json!({"ok": true, "stopped": stopped})),
        Err(error) => refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    }
}

async fn work_close(body: Bytes) -> Response {
    let desk = Value::String(read_desk(body).await);
    match work::close(&desk).await {
        Ok(closed) => json_response(StatusCode::OK, json!({"ok": true, "closed": closed})),
        Err(error) => refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    }
}

async fn work_status(body: Bytes) -> Response {
    let desk = Value::String(read_desk(body).await);
    match work::status(&desk) {
        Ok(report) => {
            let mut object = Map::new();
            object.insert("ok".to_string(), Value::Bool(true));
            if let Value::Object(fields) = report {
                for (key, value) in fields {
                    object.insert(key, value);
                }
            }
            json_response(StatusCode::OK, Value::Object(object))
        }
        Err(error) => refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    }
}

// ── Visual Hub (visual.py) ────────────────────────────────────────────────

async fn visual_run(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    let result = match visual::run(&payload).await {
        Ok(result) => result,
        Err(error) => return refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    };
    if !result.get("ok").map(truthy).unwrap_or(false) {
        let code = result.get("code").map(value_text).unwrap_or_default();
        let code = if code.is_empty() {
            "visual_unavailable".to_string()
        } else {
            code
        };
        return refuse(StatusCode::CONFLICT, &code, "", None);
    }
    json_response(StatusCode::OK, result)
}

async fn visual_warm(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    let result = match visual::warm(&payload).await {
        Ok(result) => result,
        Err(error) => return refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    };
    if !result.get("ok").map(truthy).unwrap_or(false) {
        let code = result.get("code").map(value_text).unwrap_or_default();
        let code = if code.is_empty() {
            "visual_unavailable".to_string()
        } else {
            code
        };
        return refuse(StatusCode::CONFLICT, &code, "", None);
    }
    json_response(StatusCode::OK, result)
}

async fn visual_stop(body: Bytes) -> Response {
    let payload = parse_json(&body).unwrap_or(Value::Null);
    match visual::stop(&run_id_of(&payload)).await {
        Ok(stopped) => json_response(StatusCode::OK, json!({"ok": true, "stopped": stopped})),
        Err(error) => refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    }
}

// ── Your world (world.py) ─────────────────────────────────────────────────

async fn world_run(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    let result = match world::run(&payload).await {
        Ok(result) => result,
        Err(error) => return refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    };
    if !result.get("ok").map(truthy).unwrap_or(false) {
        let code = result.get("code").map(value_text).unwrap_or_default();
        let code = if code.is_empty() {
            "world_unavailable".to_string()
        } else {
            code
        };
        return refuse(StatusCode::CONFLICT, &code, "", None);
    }
    json_response(StatusCode::OK, result)
}

async fn world_search_result(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    match world::search_result(&payload) {
        Ok(delivered) => {
            json_response(StatusCode::OK, json!({"ok": true, "delivered": delivered}))
        }
        Err(error) => refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    }
}

async fn world_stop(body: Bytes) -> Response {
    let payload = parse_json(&body).unwrap_or(Value::Null);
    match world::stop(&run_id_of(&payload)).await {
        Ok(stopped) => json_response(StatusCode::OK, json!({"ok": true, "stopped": stopped})),
        Err(error) => refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    }
}

// ── Fonix ki Ruh (soul.py) ────────────────────────────────────────────────

async fn soul_think(body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "JSON parha nahi gaya",
            None,
        );
    };
    let result = match soul::think(&payload).await {
        Ok(result) => result,
        Err(error) => return refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    };
    if !result.get("ok").map(truthy).unwrap_or(false) {
        let code = result.get("code").map(value_text).unwrap_or_default();
        let code = if code.is_empty() {
            "soul_unavailable".to_string()
        } else {
            code
        };
        return refuse(StatusCode::CONFLICT, &code, "", None);
    }
    json_response(StatusCode::OK, result)
}

async fn soul_stop(body: Bytes) -> Response {
    let payload = parse_json(&body).unwrap_or(Value::Null);
    match soul::stop(&run_id_of(&payload)).await {
        Ok(stopped) => json_response(StatusCode::OK, json!({"ok": true, "stopped": stopped})),
        Err(error) => refuse(StatusCode::BAD_REQUEST, &error.code, &error.message, None),
    }
}

// ── WebRTC offer (New voice) ─────────────────────────────────────────────

async fn offer(State(state): State<AppState>, body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_offer",
            "offer parha nahi gaya",
            None,
        );
    };
    let Ok(webrtc_request) = SmallWebRTCRequest::from_dict(payload) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_offer",
            "offer parha nahi gaya",
            None,
        );
    };

    // New connection: say what is missing before a session even starts, so
    // the app can show a clear message (not a silent connection).
    if webrtc_request
        .pc_id
        .as_deref()
        .unwrap_or("")
        .is_empty()
    {
        let settings = match config::load_settings() {
            Ok(settings) => settings,
            Err(error) => {
                return refuse(StatusCode::CONFLICT, &error.code, &error.message, None)
            }
        };
        let missing = config::missing_keys(&settings);
        if !missing.is_empty() {
            return refuse(
                StatusCode::CONFLICT,
                "key_missing",
                "chabi nahi hai",
                Some(json!({"missing": missing})),
            );
        }
        pipeline::end_all_sessions("nayi session shuru ho rahi hai").await;
    }

    let on_connection = |connection| {
        // FastAPI BackgroundTasks runs this after the response; Tokio spawn
        // is the equivalent fire-and-forget task.
        tokio::spawn(pipeline::run_session(connection));
    };
    match state
        .handler
        .handle_web_request(webrtc_request, on_connection)
        .await
    {
        Ok(reply) => json_response(StatusCode::OK, reply),
        Err(message) => refuse(StatusCode::BAD_REQUEST, "bad_offer", &message, None),
    }
}

fn build_patch(body: &Value) -> Result<SmallWebRTCPatchRequest, ()> {
    let Some(object) = body.as_object() else {
        return Err(());
    };
    let pc_id = object
        .get("pc_id")
        .and_then(Value::as_str)
        .ok_or(())?
        .to_string();
    let candidates = match object.get("candidates") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .cloned()
            .map(IceCandidate::from_dict)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| ())?,
        Some(_) => return Err(()),
    };
    Ok(SmallWebRTCPatchRequest::new(pc_id, candidates))
}

async fn ice_candidates(State(state): State<AppState>, body: Bytes) -> Response {
    let Some(payload) = parse_json(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_candidates",
            "ICE candidates parhe nahi gaye",
            None,
        );
    };
    let Ok(patch) = build_patch(&payload) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_candidates",
            "ICE candidates parhe nahi gaye",
            None,
        );
    };
    match state.handler.handle_patch_request(patch).await {
        Ok(()) => json_response(StatusCode::OK, json!({"status": "success"})),
        Err(message) => refuse(StatusCode::BAD_REQUEST, "bad_candidates", &message, None),
    }
}

// ── Router ────────────────────────────────────────────────────────────────

fn build_router(state: AppState) -> Router {
    let router = Router::new()
        .route("/beta/health", get(health))
        .route("/beta/status", get(status))
        .route("/beta/config", post(configure))
        .route("/beta/models", post(models))
        .route("/beta/forget", post(forget))
        .route("/beta/hangup", post(hangup))
        .route("/beta/tool-result", post(tool_result))
        .route("/beta/mouse", post(mouse))
        .route("/beta/cue", post(cue))
        .route("/beta/interrupt", post(interrupt))
        .route("/beta/compact", post(compact))
        .route("/beta/turn", post(turn))
        .route("/work/task", post(work_task))
        .route("/work/stop", post(work_stop))
        .route("/work/close", post(work_close))
        .route("/work/status", post(work_status))
        .route("/visual/run", post(visual_run))
        .route("/visual/warm", post(visual_warm))
        .route("/visual/stop", post(visual_stop))
        .route("/world/run", post(world_run))
        .route("/world/search-result", post(world_search_result))
        .route("/world/stop", post(world_stop))
        .route("/soul/think", post(soul_think))
        .route("/soul/stop", post(soul_stop))
        .route("/api/offer", post(offer).patch(ice_candidates))
        .with_state(state.clone());

    // Gemini relay: Classic/New Claude Code brain on a free Gemini key.
    let router = gemini_relay::install(router);

    // Same nesting as FastAPI: CORS outermost, token middleware inside it.
    router
        .layer(middleware::from_fn_with_state(state, require_token))
        .layer(middleware::from_fn(cors))
}

// ── Main ─────────────────────────────────────────────────────────────────

async fn shutdown_signal() {
    // uvicorn's equivalent: stop on Ctrl-C, then run the lifespan cleanup.
    let _ = tokio::signal::ctrl_c().await;
}

async fn serve() {
    let token = std::env::var("STONIC_VOICE_TOKEN")
        .unwrap_or_default()
        .trim()
        .to_string();
    if token.is_empty() {
        host::emit(
            "fatal",
            json!({"code": "no_token", "message": "STONIC_VOICE_TOKEN nahi mila"}),
        );
        std::process::exit(2);
    }

    // The socket is opened here: port 0 = the system picks a free port, and
    // that same socket goes to the server (no "saw a port, someone took it").
    let requested: u16 = std::env::var("STONIC_VOICE_PORT")
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .unwrap_or(0);
    let listener = match TcpListener::bind(("127.0.0.1", requested)).await {
        Ok(listener) => listener,
        Err(error) => {
            host::emit(
                "fatal",
                json!({"code": "port_busy", "message": error.to_string()}),
            );
            std::process::exit(3);
        }
    };
    let port = listener
        .local_addr()
        .map(|address| address.port())
        .unwrap_or(requested);
    gemini_relay::set_port(port);

    let handler = Arc::new(SmallWebRTCRequestHandler::new());
    let app = build_router(AppState {
        token,
        handler: handler.clone(),
    });

    // Lifespan start: watcher + warm-up, then "ready".
    let watcher = tokio::spawn(watch_parent());
    let warm = tokio::task::spawn_blocking(warm);
    host::emit(
        "ready",
        json!({"port": port, "version": VERSION, "pipecat": ""}),
    );
    log::info!(
        "Engine tayyar (ready) — app ke chalane ke {} baad",
        since_spawn()
    );

    let _ = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;

    // Lifespan cleanup, in the same order as server.py.
    watcher.abort();
    warm.abort();
    pipeline::end_all_sessions("engine band ho raha hai").await;
    work::close_all().await;
    visual::close_all().await;
    world::close_all().await;
    soul::close_all().await;
    gemini_relay::close().await;
    handler.close().await;
}

fn main() {
    alias_env();
    utf8_console::install();
    init_logging();
    host::emit("starting", Value::Null);

    // Smart App Control has no native loudness DLL to block in the Rust port:
    // loudness_guard is the built-in BS.1770 implementation.
    let _ = stonic_voice::loudness_guard::install();

    // Own runtime, built after the env aliasing above (edition 2024 set_var
    // needs no other thread running).
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(serve());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn refusal(result: Result<Turn, TurnRefusal>) -> (StatusCode, &'static str) {
        match result {
            Ok(_) => panic!("expected a refusal"),
            Err(refusal) => (refusal.status, refusal.code),
        }
    }

    #[test]
    fn truthiness_matches_python() {
        assert!(!truthy(&Value::Null));
        assert!(!truthy(&json!(false)));
        assert!(truthy(&json!(true)));
        assert!(!truthy(&json!(0)));
        assert!(truthy(&json!(-1)));
        assert!(!truthy(&json!("")));
        assert!(truthy(&json!("x")));
        assert!(!truthy(&json!([])));
        assert!(truthy(&json!([1])));
        assert!(!truthy(&json!({})));
        assert!(truthy(&json!({"a": 1})));
    }

    #[test]
    fn value_text_follows_or_empty() {
        assert_eq!(value_text(&Value::Null), "");
        assert_eq!(value_text(&json!(false)), "");
        assert_eq!(value_text(&json!(true)), "True");
        assert_eq!(value_text(&json!(0)), "");
        assert_eq!(value_text(&json!(5)), "5");
        assert_eq!(value_text(&json!("hi")), "hi");
        assert_eq!(value_text(&json!([])), "");
    }

    #[test]
    fn desk_of_reads_only_objects() {
        assert_eq!(desk_of(&json!({"desk": "a"})), "a");
        assert_eq!(desk_of(&json!({"desk": ""})), "");
        assert_eq!(desk_of(&json!({})), "");
        assert_eq!(desk_of(&json!(["desk"])), "");
        assert_eq!(desk_of(&json!("a")), "");
    }

    #[test]
    fn run_id_keeps_raw_value() {
        assert_eq!(run_id_of(&json!({"run": 5})), json!(5));
        assert_eq!(run_id_of(&json!({})), Value::Null);
        assert_eq!(run_id_of(&json!([1])), Value::Null);
    }

    #[test]
    fn turn_requires_an_object_and_known_state() {
        assert_eq!(
            refusal(parse_turn(&json!("start"), 100)),
            (StatusCode::BAD_REQUEST, "bad_request")
        );
        assert_eq!(
            refusal(parse_turn(&json!({"state": "middle"}), 100)),
            (StatusCode::BAD_REQUEST, "bad_request")
        );
    }

    #[test]
    fn turn_defaults_rate_and_decodes_audio() {
        let turn = parse_turn(&json!({"state": "start", "audio": "aGVsbG8="}), 100).ok().unwrap();
        assert_eq!(turn.state, "start");
        assert_eq!(turn.audio, "hello".as_bytes().to_vec());
        assert_eq!(turn.rate, 16000);

        let turn = parse_turn(&json!({"state": "end", "rate": 48000}), 100).ok().unwrap();
        assert!(turn.audio.is_empty());
        assert_eq!(turn.rate, 48000);
    }

    #[test]
    fn turn_rejects_bad_rate_shapes() {
        assert_eq!(
            refusal(parse_turn(&json!({"state": "start", "rate": 44100}), 100)),
            (StatusCode::BAD_REQUEST, "bad_rate")
        );
        // JSON float 16000.0 is not a Python int.
        assert_eq!(
            refusal(parse_turn(&json!({"state": "start", "rate": 16000.0}), 100)),
            (StatusCode::BAD_REQUEST, "bad_rate")
        );
        assert_eq!(
            refusal(parse_turn(&json!({"state": "start", "rate": true}), 100)),
            (StatusCode::BAD_REQUEST, "bad_rate")
        );
    }

    #[test]
    fn turn_checks_audio_size_and_base64() {
        // max_buffered 3 -> 3*4/3 + 16 = 20 base64 chars allowed.
        let too_long = "A".repeat(21);
        assert_eq!(
            refusal(parse_turn(&json!({"state": "start", "audio": too_long}), 3)),
            (StatusCode::PAYLOAD_TOO_LARGE, "audio_too_large")
        );
        // A truthy non-string audio is "too large" in server.py too.
        assert_eq!(
            refusal(parse_turn(&json!({"state": "start", "audio": 5}), 100)),
            (StatusCode::PAYLOAD_TOO_LARGE, "audio_too_large")
        );
        assert_eq!(
            refusal(parse_turn(&json!({"state": "start", "audio": "!!!"}), 100)),
            (StatusCode::BAD_REQUEST, "bad_audio")
        );
    }

    #[test]
    fn audio_limit_uses_the_python_formula() {
        assert_eq!(max_turn_audio_b64(640_000), 640_000 * 4 / 3 + 16);
    }

    #[test]
    fn cors_allows_only_local_pages() {
        assert!(origin_allowed("http://127.0.0.1:5173"));
        assert!(origin_allowed("http://localhost"));
        assert!(origin_allowed("https://tauri.localhost"));
        assert!(!origin_allowed("http://localhost.evil.com"));
        assert!(!origin_allowed("https://evil.com"));
        assert!(!origin_allowed("file://"));
    }

    #[test]
    fn token_needs_exact_nonempty_match() {
        assert!(token_matches("secret", "secret"));
        assert!(!token_matches("secreT", "secret"));
        assert!(!token_matches("", ""));
        assert!(!token_matches("secret", ""));
        assert!(!token_matches("", "secret"));
    }

    #[test]
    fn timing_formats_only_sane_numbers() {
        let timing = json!({"a": 5, "b": -1, "c": 3_600_000, "d": "5", "e": true});
        assert_eq!(timing_ms(&timing, "a"), "5 ms");
        assert_eq!(timing_ms(&timing, "b"), "?");
        assert_eq!(timing_ms(&timing, "c"), "?");
        assert_eq!(timing_ms(&timing, "d"), "?");
        assert_eq!(timing_ms(&timing, "e"), "1 ms");
        assert_eq!(timing_ms(&timing, "missing"), "?");
    }

    #[test]
    fn clip_counts_chars_not_bytes() {
        // Each Urdu letter is 2 bytes in UTF-8.
        assert_eq!(clip_chars("اردو", 2), "ار");
        assert_eq!(clip_chars("abc", 10), "abc");
    }
}
