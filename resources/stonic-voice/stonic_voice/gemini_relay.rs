//! Gemini ka pul: Claude Code (Agent SDK) ki zubaan -> Google Gemini API.
//!
//! Muft Gemini key wale users ke liye: dimagh wohi Claude Code harness rehta hai
//! (wohi loop, wohi tools, wohi pehra), sirf us ke peeche model Gemini hai.
//!
//!     Claude Code CLI ──Anthropic Messages──> yeh pul ──Gemini REST──> Google
//!                     <──Anthropic SSE──────           <──SSE─────────
//!
//! Teen hifazatein: user ki key CLI ke mahaul mein nahi jati (sirf ticket),
//! pul sirf 127.0.0.1 par aur ticket ke baghair 401, koi third-party proxy nahi.
//!
//! Gemini 3 ke do qaide: function call ka thought signature agli request mein
//! wapas jana lazmi (warna 400), aur function response ka naam wohi jo call ka tha.
//!
//! Port of `gemini_relay.py`. HTTP `httpx` ki jagah `reqwest`, FastAPI ki jagah
//! `axum`; Python ka async generator Rust mein `futures::Stream` (mpsc channel) hai.

use std::collections::{HashMap, HashSet, VecDeque};
use std::pin::Pin;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use bytes::Bytes;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, Utc, Weekday};
use futures::stream::{Stream, StreamExt};
use parking_lot::Mutex;
use rand::RngCore;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::mpsc;

// Pul ka raasta engine ke server par: CLI isay ANTHROPIC_BASE_URL samajhta hai aur
// aage khud "/v1/messages" lagata hai.
pub const PATH: &str = "/relay/gemini";
pub const GEMINI_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
// Google ke docs (Gemini 3, thought signatures): jab pichli call ka dastakhat
// hamare paas na ho (doosre model / purani baat), ye lafz validation chhor deta hai.
pub const BYPASS_SIGNATURE: &str = "skip_thought_signature_validator";
// Sirf aakhri itni tasveerein model ko jati hain; purani ki jagah ek line.
pub const KEEP_IMAGES: usize = 3;
pub const OLD_IMAGE: &str = "[An earlier screenshot was here.]";
pub const MAX_OUTPUT_TOKENS: i64 = 65_536;
pub const DEFAULT_OUTPUT_TOKENS: i64 = 8_192;
// Fi-minute hadd par itni der tak khud intezar (Google ka `retryDelay`), phir CLI ko 429.
pub const MAX_WAIT_SECS: f64 = 65.0;
pub const WAIT_STEP_CAP_SECS: f64 = 30.0;
// Google ke 5xx / 503 par dobara koshish (waqfa, second).
pub const SERVER_RETRIES: [f64; 2] = [2.0, 5.0];
// Model ne toti phooti function call di ya khali jawab: itni dafa dobara.
pub const BAD_REPLY_RETRIES: usize = 2;
// Har call ki yaad (tool_use id -> Gemini ki call id + thought signature).
pub const MAX_CALLS: usize = 4096;
// httpx.Timeout(connect=15, read=180, write=60, pool=15). reqwest mein alag read /
// write timeout nahi hota: connect timeout + poora request timeout yahan hain.
pub const CONNECT_TIMEOUT_SECS: f64 = 15.0;
pub const READ_TIMEOUT_SECS: f64 = 180.0;
pub const WRITE_TIMEOUT_SECS: f64 = 60.0;
pub const POOL_TIMEOUT_SECS: f64 = 15.0;
pub const THINKING_LEVELS: [&str; 3] = ["low", "medium", "high"];
// Flash-Lite par "Low" = medium (kam par model kaam beech mein chhor deta hai).
pub const LITE_MIN_THINKING: &str = "medium";
// Muft Gemini brain ke do models (Google ki din ki hadd har model par alag).
pub const FREE_BRAIN_MODELS: [&str; 2] = ["gemini-3.5-flash-lite", "gemini-3.8-flash"];
pub const FALLBACK_PURPOSES: [&str; 2] = ["voice", "world"];

// Gemini function ke naam ka qaida: harf / _ se shuru, phir harf, adad, _ ; 64 tak.
static NAME_OK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,63}$").expect("name regex"));
static SLUG_BAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^A-Za-z0-9_]").expect("slug regex"));
// JSON Schema ke wo lafz jo Gemini (`parametersJsonSchema`) samajhta hai.
const SCHEMA_KEYS: &[&str] = &[
    "type",
    "description",
    "enum",
    "items",
    "properties",
    "required",
    "additionalProperties",
    "anyOf",
    "oneOf",
    "format",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "minLength",
    "maxLength",
    "title",
    "nullable",
    "prefixItems",
    "$ref",
    "$defs",
    "propertyOrdering",
];
// Wo finishReason jin par Google ne jawab rok diya (pehre ki wajah se).
const BLOCKED: &[&str] = &[
    "SAFETY",
    "RECITATION",
    "BLOCKLIST",
    "PROHIBITED_CONTENT",
    "SPII",
    "IMAGE_SAFETY",
    "LANGUAGE",
];
const BAD_CALL: &[&str] = &[
    "MALFORMED_FUNCTION_CALL",
    "UNEXPECTED_TOOL_CALL",
    "TOO_MANY_TOOL_CALLS",
    "MISSING_THOUGHT_SIGNATURE",
    "MALFORMED_RESPONSE",
];
// CLI ka apna taaruf system prompt mein ("You are Claude Code…") — Gemini ko nahi jata.
const CLI_IDENTITY: [&str; 3] = [
    "you are claude code",
    "you are a claude agent",
    "x-anthropic-billing-header",
];

// ── Ticket: CLI ke paas key nahi, sirf ye ─────────────────────────────────────

/// Ek ticket ka raasta: asli key (sirf is process ki yaad mein), model, soch, kaam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub key: String,
    pub model: String,
    pub thinking: String,
    // "voice" | "world" | "soul" | "visual" | "work" — fallback jaanne ke liye.
    pub purpose: String,
}

impl Route {
    pub fn new(key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            model: model.into(),
            thinking: "low".to_string(),
            purpose: "voice".to_string(),
        }
    }

    pub fn with_thinking(mut self, thinking: impl Into<String>) -> Self {
        self.thinking = thinking.into();
        self
    }

    pub fn with_purpose(mut self, purpose: impl Into<String>) -> Self {
        self.purpose = purpose.into();
        self
    }
}

static PORT: AtomicU32 = AtomicU32::new(0);
static ROUTES: LazyLock<Mutex<HashMap<String, Route>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static TICKETS: LazyLock<Mutex<HashMap<(String, String, String, String), String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Engine ka asli port (server socket kholte hi batata hai).
pub fn set_port(port: u16) {
    PORT.store(u32::from(port), Ordering::SeqCst);
}

/// CLI ka ANTHROPIC_BASE_URL. Port na ho = engine server ke baghair chal raha hai.
pub fn base_url() -> Result<String, String> {
    let port = PORT.load(Ordering::SeqCst);
    if port == 0 {
        return Err("Gemini relay: engine ka port abhi maloom nahi".to_string());
    }
    Ok(format!("http://127.0.0.1:{port}{PATH}"))
}

// (key hash, model) -> waqt jab tak Google kehta hai din ki hadd khatam hai.
static EXHAUSTED: LazyLock<Mutex<HashMap<(String, String), f64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static RETRY_IN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)retry in (?:(\d+)h)?(?:(\d+)m)?([\d.]+)s").expect("retry regex")
});

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_secs_f64())
        .unwrap_or(0.0)
}

fn key_id(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    hex::encode(digest).chars().take(16).collect()
}

fn nth_weekday(year: i32, month: u32, weekday: Weekday, n: u32) -> NaiveDate {
    let first = NaiveDate::from_ymd_opt(year, month, 1).expect("valid month");
    let delta = (weekday.num_days_from_sunday() + 7 - first.weekday().num_days_from_sunday()) % 7;
    first + ChronoDuration::days(i64::from(delta + (n - 1) * 7))
}

fn pacific_offset_secs(date: NaiveDate) -> i64 {
    let start = nth_weekday(date.year(), 3, Weekday::Sun, 2);
    let end = nth_weekday(date.year(), 11, Weekday::Sun, 1);
    if date >= start && date < end {
        -7 * 3600
    } else {
        -8 * 3600
    }
}

/// Agli Pacific midnight (Google ki din ki hadd ka waqt) — epoch seconds.
///
/// Python `zoneinfo("America/Los_Angeles")` leta hai (na ho to 12 ghante ka pehra).
/// Rust mein tzdata nahi: US ke DST qaide se seedha PST/PDT nikalte hain.
fn next_midnight_pacific() -> f64 {
    let now = Utc::now();
    let rough = now + ChronoDuration::seconds(pacific_offset_secs(now.date_naive()));
    let local_date = rough.date_naive();
    let midnight = local_date
        .succ_opt()
        .unwrap_or(local_date)
        .and_hms_opt(0, 0, 0)
        .expect("midnight exists");
    let offset = pacific_offset_secs(midnight.date());
    let target = midnight.and_utc().timestamp() as f64 - offset as f64;
    let now = now_secs();
    now + (target - now).max(60.0) + 60.0
}

/// Google jitni der kahe (ya agli Pacific midnight) tak is model ko na chhedo.
fn daily_until(error: &GoogleError) -> f64 {
    let mut delay = error.retry_delay;
    if delay.is_none() {
        if let Some(captures) = RETRY_IN.captures(&error.message) {
            let hours: f64 = captures.get(1).map(|m| m.as_str()).unwrap_or("0").parse().unwrap_or(0.0);
            let minutes: f64 = captures.get(2).map(|m| m.as_str()).unwrap_or("0").parse().unwrap_or(0.0);
            let seconds: f64 = captures.get(3).map(|m| m.as_str()).unwrap_or("0").parse().unwrap_or(0.0);
            delay = Some(hours * 3600.0 + minutes * 60.0 + seconds);
        }
    }
    if let Some(delay) = delay {
        if delay > 60.0 {
            return now_secs() + delay + 60.0;
        }
    }
    next_midnight_pacific()
}

fn mark_exhausted(key: &str, model: &str, error: &GoogleError) {
    EXHAUSTED.lock().insert((key_id(key), model.to_string()), daily_until(error));
}

fn is_exhausted(key: &str, model: &str) -> bool {
    let ident = (key_id(key), model.to_string());
    let mut exhausted = EXHAUSTED.lock();
    let Some(until) = exhausted.get(&ident).copied() else {
        return false;
    };
    if until <= now_secs() {
        exhausted.remove(&ident);
        return false;
    }
    true
}

/// Sirf muft brain ke do models ke darmiyan — koi anjaan/paid model nahi.
fn fallbacks(model: &str) -> Vec<String> {
    if !FREE_BRAIN_MODELS.contains(&model) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in FREE_BRAIN_MODELS {
        if item != model {
            out.push(item.to_string());
        }
    }
    out
}

/// Is waqt is kaam ke liye behtar model: chuna hua, warna doosra muft model.
fn next_model(key: &str, model: &str, purpose: &str) -> String {
    if !FALLBACK_PURPOSES.contains(&purpose) || !is_exhausted(key, model) {
        return model.to_string();
    }
    for alt in fallbacks(model) {
        if !is_exhausted(key, &alt) {
            return alt;
        }
    }
    model.to_string()
}

/// Is key + model + soch + kaam ka ticket (key isi process mein rehti hai).
pub fn ticket_for(
    key: &str,
    model: &str,
    thinking: &str,
    purpose: &str,
) -> Result<String, String> {
    if key.is_empty() {
        return Err("Gemini relay: key khali".to_string());
    }
    let level = if THINKING_LEVELS.contains(&thinking) {
        thinking
    } else {
        "low"
    };
    let chosen = next_model(key, model, purpose);
    if chosen != model {
        log::info!("Gemini relay: {model} din ki hadd par — {chosen} se kaam ({purpose})");
    }
    let ident = (
        key.to_string(),
        chosen.clone(),
        level.to_string(),
        purpose.to_string(),
    );
    let mut tickets = TICKETS.lock();
    if let Some(ticket) = tickets.get(&ident) {
        return Ok(ticket.clone());
    }
    let ticket = format!("stonic-relay-{}", token_urlsafe(32));
    tickets.insert(ident, ticket.clone());
    ROUTES.lock().insert(
        ticket.clone(),
        Route {
            key: key.to_string(),
            model: chosen,
            thinking: level.to_string(),
            purpose: purpose.to_string(),
        },
    );
    Ok(ticket)
}

/// Ticket ka asli model (din ki hadd par fallback ho to wohi) — CLI ke env ke liye.
pub fn model_for(ticket: &str) -> String {
    ROUTES
        .lock()
        .get(ticket)
        .map(|route| route.model.clone())
        .unwrap_or_default()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.ct_eq(b).into()
}

/// Request ke ticket (Authorization: Bearer … ya x-api-key) se raasta. Ghalat = None.
pub fn route_for(headers: &HeaderMap) -> Option<Route> {
    let mut given = String::new();
    if let Some(auth) = headers.get("authorization").and_then(|value| value.to_str().ok()) {
        if auth.to_lowercase().starts_with("bearer ") {
            given = auth[7..].trim().to_string();
        }
    }
    if given.is_empty() {
        given = headers
            .get("x-api-key")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_string();
    }
    if given.is_empty() {
        return None;
    }
    let routes = ROUTES.lock();
    for (ticket, route) in routes.iter() {
        if constant_time_eq(ticket.as_bytes(), given.as_bytes()) {
            return Some(route.clone());
        }
    }
    None
}

/// Sab tickets, calls aur quota ke nishan mita do (sirf tests).
pub fn forget_all() {
    ROUTES.lock().clear();
    TICKETS.lock().clear();
    CALLS.lock().clear();
    EXHAUSTED.lock().clear();
}

/// Gemini ka `thinkingLevel` (Flash-Lite par kam se kam medium).
pub fn thinking_level(route: &Route) -> String {
    if route.model.to_lowercase().contains("flash-lite") && route.thinking == "low" {
        return LITE_MIN_THINKING.to_string();
    }
    route.thinking.clone()
}

// ── Har call ki yaad: Gemini ki call id + thought signature ───────────────────
//
// Gemini 3 har functionCall ke saath ek `id` deta hai; functionResponse mein wohi id
// lautana lazmi. Aur pehli call ka dastakhat agli request mein usi call ke saath.
// Python ka OrderedDict yahan VecDeque hai (insert = end par, purana = aage se).

static CALLS: LazyLock<Mutex<VecDeque<(String, (String, String))>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

fn remember_call(tool_id: &str, call_id: &str, signature: &str) {
    let mut calls = CALLS.lock();
    if let Some(position) = calls.iter().position(|(id, _)| id.as_str() == tool_id) {
        calls.remove(position);
    }
    calls.push_back((tool_id.to_string(), (call_id.to_string(), signature.to_string())));
    while calls.len() > MAX_CALLS {
        calls.pop_front();
    }
}

fn known_call(tool_id: &str) -> Option<(String, String)> {
    CALLS
        .lock()
        .iter()
        .find(|(id, _)| id.as_str() == tool_id)
        .map(|(_, value)| value.clone())
}

/// Gemini ki call id (yaad ho to), warna CLI ka apna id.
fn call_id(tool_id: &str) -> String {
    match known_call(tool_id) {
        Some((id, _)) if !id.is_empty() => id,
        _ => tool_id.to_string(),
    }
}

// ── Python ke chhote helpers ─────────────────────────────────────────────────

fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

/// Python ka `str(value or "")`.
fn text_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(value) if py_truthy(value) => py_str(value),
        _ => String::new(),
    }
}

fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64)),
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn token_urlsafe(bytes: usize) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let mut rng = rand::rngs::OsRng;
    let mut buffer = vec![0u8; bytes];
    rng.fill_bytes(&mut buffer);
    URL_SAFE_NO_PAD.encode(buffer)
}

fn token_hex(bytes: usize) -> String {
    let mut rng = rand::rngs::OsRng;
    let mut buffer = vec![0u8; bytes];
    rng.fill_bytes(&mut buffer);
    hex::encode(buffer)
}

// ── Request: Anthropic -> Gemini ─────────────────────────────────────────────

/// Tool ka naam Gemini ke qaide mein (jo pehle se theek ho wohi rehta hai).
pub fn gemini_name(name: &str) -> String {
    if NAME_OK.is_match(name) {
        return name.to_string();
    }
    // shortcut: Python hashlib.sha1; is crate mein sirf sha2 hai. Naam process ke andar
    // hi stable hona chahiye (declaration, call aur name_map ek hi run mein bante hain),
    // is liye SHA-256[:12] kaafi hai — Python ke naam se harf ba harf nahi milta.
    let slug: String = SLUG_BAD.replace_all(name, "_").chars().take(40).collect();
    let slug = if slug.is_empty() { "tool".to_string() } else { slug };
    let hash: String = hex::encode(Sha256::digest(name.as_bytes()));
    format!("t_{}_{}", &hash[..12], slug).chars().take(64).collect()
}

/// JSON Schema ko Gemini ke samajhne wale lafzon tak (anjaan lafz par Google 400 deta hai).
pub fn clean_schema(node: &Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.iter().map(clean_schema).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                let name = key.as_str();
                if name == "const" {
                    out.entry("enum".to_string())
                        .or_insert_with(|| Value::Array(vec![value.clone()]));
                } else if name == "exclusiveMinimum" && value.is_number() {
                    out.entry("minimum".to_string())
                        .or_insert_with(|| value.clone());
                } else if name == "exclusiveMaximum" && value.is_number() {
                    out.entry("maximum".to_string())
                        .or_insert_with(|| value.clone());
                } else if !SCHEMA_KEYS.contains(&name) {
                    continue;
                } else if (name == "properties" || name == "$defs") && value.is_object() {
                    let cleaned: Map<String, Value> = value
                        .as_object()
                        .map(|schemas| {
                            schemas
                                .iter()
                                .map(|(schema_name, schema)| (schema_name.clone(), clean_schema(schema)))
                                .collect()
                        })
                        .unwrap_or_default();
                    out.insert(key.clone(), Value::Object(cleaned));
                } else if name == "items" || name == "additionalProperties" {
                    out.insert(
                        key.clone(),
                        if value.is_object() {
                            clean_schema(value)
                        } else {
                            value.clone()
                        },
                    );
                } else if (name == "anyOf" || name == "oneOf" || name == "prefixItems") && value.is_array() {
                    out.insert(
                        key.clone(),
                        Value::Array(value.as_array().map(|items| items.iter().map(clean_schema).collect()).unwrap_or_default()),
                    );
                } else {
                    out.insert(key.clone(), value.clone());
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn tool_schema(raw: Option<&Value>) -> Value {
    let mut schema = match raw {
        Some(value) if value.is_object() => clean_schema(value),
        _ => Value::Object(Map::new()),
    };
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        let properties = schema.get("properties").cloned().unwrap_or(Value::Null);
        let properties = if py_truthy(&properties) {
            properties
        } else {
            json!({})
        };
        schema = json!({"type": "object", "properties": properties});
    }
    if let Value::Object(map) = &mut schema {
        map.entry("properties".to_string()).or_insert_with(|| json!({}));
    }
    schema
}

fn system_text(system: Option<&Value>) -> String {
    let blocks: Vec<String> = match system {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .map(|block| text_or_empty(block.get("text")))
            .collect(),
        _ => Vec::new(),
    };
    blocks
        .into_iter()
        .filter(|text| {
            let trimmed = text.trim();
            !trimmed.is_empty()
                && !CLI_IDENTITY
                    .iter()
                    .any(|identity| trimmed.to_lowercase().starts_with(identity))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn image_count(messages: &[Value]) -> usize {
    let mut total = 0;
    for message in messages {
        let Some(content) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("image") => total += 1,
                Some("tool_result") => {
                    if let Some(inner) = block.get("content").and_then(Value::as_array) {
                        total += inner
                            .iter()
                            .filter(|item| item.get("type").and_then(Value::as_str) == Some("image"))
                            .count();
                    }
                }
                _ => {}
            }
        }
    }
    total
}

fn image_ext(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "img",
    }
}

/// Sirf aakhri KEEP_IMAGES tasveerein; purani ki jagah ek line. Har tasveer ka apna
/// naam (`displayName`) — function ke jawab mein tasveer isi naam se `$ref` hoti hai.
struct Images {
    skip: usize,
    seen: usize,
}

impl Images {
    fn new(total: usize, keep: usize) -> Self {
        Self {
            skip: total.saturating_sub(keep),
            seen: 0,
        }
    }

    fn part(&mut self, block: &Value) -> Option<Value> {
        self.seen += 1;
        if self.seen <= self.skip {
            return Some(json!({"text": OLD_IMAGE}));
        }
        let source = block.get("source").filter(|value| value.is_object());
        let source_type = source.and_then(|value| value.get("type")).and_then(Value::as_str);
        if source_type == Some("base64") {
            if let Some(data) = source.and_then(|value| value.get("data")).filter(|value| py_truthy(*value)) {
                let mime = source
                    .and_then(|value| value.get("media_type"))
                    .map(|value| text_or_empty(Some(value)))
                    .filter(|text| !text.is_empty())
                    .unwrap_or_else(|| "image/png".to_string());
                let name = format!("image-{}.{}", self.seen, image_ext(&mime));
                return Some(json!({
                    "inlineData": {
                        "mimeType": mime,
                        "data": py_str(data),
                        "displayName": name,
                    }
                }));
            }
        }
        if source_type == Some("url") {
            if let Some(url) = source.and_then(|value| value.get("url")).filter(|value| py_truthy(*value)) {
                return Some(json!({"text": format!("[Image: {}]", py_str(url))}));
            }
        }
        None
    }
}

/// tool_result ka text aur us ki tasveerein (Gemini parts).
fn result_parts(block: &Value, images: &mut Images) -> (String, Vec<Value>) {
    let content = block.get("content");
    if let Some(Value::String(text)) = content {
        return (text.clone(), Vec::new());
    }
    let mut texts: Vec<String> = Vec::new();
    let mut pictures: Vec<Value> = Vec::new();
    for inner in content.and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        match inner.get("type").and_then(Value::as_str) {
            Some("text") => texts.push(text_or_empty(inner.get("text"))),
            Some("image") => {
                let Some(part) = images.part(inner) else {
                    continue;
                };
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    texts.push(text.to_string());
                } else {
                    pictures.push(part);
                }
            }
            Some("document") => texts.push("[A document was attached here.]".to_string()),
            _ => {}
        }
    }
    (texts.into_iter().filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n"), pictures)
}

fn document_part(block: &Value) -> Option<Value> {
    let source = block.get("source").filter(|value| value.is_object());
    let source_type = source.and_then(|value| value.get("type")).and_then(Value::as_str);
    if source_type == Some("base64") {
        if let Some(data) = source.and_then(|value| value.get("data")).filter(|value| py_truthy(*value)) {
            let mime = source
                .and_then(|value| value.get("media_type"))
                .map(|value| text_or_empty(Some(value)))
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "application/pdf".to_string());
            return Some(json!({"inlineData": {"mimeType": mime, "data": py_str(data)}}));
        }
    }
    if source_type == Some("text") {
        if let Some(data) = source.and_then(|value| value.get("data")).filter(|value| py_truthy(*value)) {
            return Some(json!({"text": py_str(data)}));
        }
    }
    None
}

fn is_text_only(part: &Value) -> bool {
    part.as_object()
        .map(|map| map.len() == 1 && map.contains_key("text"))
        .unwrap_or(false)
}

/// Function ke jawab wale turn ki baqi tehreer aakhri jawab ke aakhir mein.
fn fold(answers: &mut [Value], texts: &[String]) {
    let joined = texts
        .iter()
        .filter(|text| !text.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n");
    if answers.is_empty() || joined.is_empty() {
        return;
    }
    let Some(answer) = answers.last_mut() else {
        return;
    };
    let Some(function_response) = answer.get_mut("functionResponse").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(response) = function_response.get_mut("response").and_then(Value::as_object_mut) else {
        return;
    };
    let field = if response.contains_key("error") { "error" } else { "output" };
    let existing = response.get(field).map(|value| py_str(value)).unwrap_or_default();
    response.insert(
        field.to_string(),
        Value::String(format!("{existing}\n\n{joined}").trim().to_string()),
    );
}

struct Turn {
    role: String,
    answers: Vec<Value>,
    parts: Vec<Value>,
}

/// Anthropic `messages` -> Gemini `contents` (user / model, baari baari).
pub fn build_contents(messages: &[Value], keep_images: usize) -> Vec<Value> {
    let mut names: HashMap<String, String> = HashMap::new();
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(content) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in content {
            if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                names.insert(
                    text_or_empty(block.get("id")),
                    gemini_name(&text_or_empty(block.get("name"))),
                );
            }
        }
    }
    let mut images = Images::new(image_count(messages), keep_images);
    let mut turns: Vec<Turn> = Vec::new();
    for message in messages {
        if !message.is_object() {
            continue;
        }
        let role = if message.get("role").and_then(Value::as_str) == Some("assistant") {
            "model"
        } else {
            "user"
        };
        let mut answers: Vec<Value> = Vec::new();
        let mut parts: Vec<Value> = Vec::new();
        match message.get("content") {
            Some(Value::String(text)) => {
                if !text.is_empty() {
                    parts.push(json!({"text": text}));
                }
            }
            content => {
                let mut first_call = true;
                for block in content.and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(text) = block.get("text").filter(|value| py_truthy(*value)) {
                                parts.push(json!({"text": py_str(text)}));
                            }
                        }
                        Some("image") => {
                            if let Some(part) = images.part(block) {
                                parts.push(part);
                            }
                        }
                        Some("document") => {
                            if let Some(part) = document_part(block) {
                                parts.push(part);
                            }
                        }
                        Some("tool_use") if role == "model" => {
                            let tool_id = text_or_empty(block.get("id"));
                            let input = block
                                .get("input")
                                .filter(|value| value.is_object())
                                .cloned()
                                .unwrap_or_else(|| json!({}));
                            let mut call = json!({
                                "functionCall": {
                                    "id": call_id(&tool_id),
                                    "name": gemini_name(&text_or_empty(block.get("name"))),
                                    "args": input,
                                }
                            });
                            let signature = known_call(&tool_id).map(|(_, signature)| signature).unwrap_or_default();
                            if !signature.is_empty() {
                                call["thoughtSignature"] = json!(signature);
                            } else if first_call {
                                // Google: har qadam ki PEHLI call par dastakhat lazmi.
                                call["thoughtSignature"] = json!(BYPASS_SIGNATURE);
                            }
                            first_call = false;
                            parts.push(call);
                        }
                        Some("tool_result") => {
                            let (text, pictures) = result_parts(block, &mut images);
                            let tool_id = text_or_empty(block.get("tool_use_id"));
                            let is_error = block.get("is_error").map(py_truthy).unwrap_or(false);
                            let mut response = if is_error {
                                json!({"error": if text.is_empty() { "The tool failed.".to_string() } else { text.clone() }})
                            } else {
                                json!({"output": text.clone()})
                            };
                            if !pictures.is_empty() {
                                let count = pictures.len();
                                for (number, picture) in pictures.iter().enumerate() {
                                    let display = picture
                                        .get("inlineData")
                                        .and_then(|data| data.get("displayName"))
                                        .cloned()
                                        .unwrap_or(Value::Null);
                                    let field = if count == 1 {
                                        "image".to_string()
                                    } else {
                                        format!("image_{}", number + 1)
                                    };
                                    response[field.as_str()] = json!({"$ref": display});
                                }
                            }
                            let mut answer = json!({
                                "functionResponse": {
                                    "id": call_id(&tool_id),
                                    "name": names.get(&tool_id).cloned().unwrap_or_else(|| "tool".to_string()),
                                    "response": response,
                                }
                            });
                            if !pictures.is_empty() {
                                answer["functionResponse"]["parts"] = Value::Array(pictures);
                            }
                            answers.push(answer);
                        }
                        // thinking / redacted_thinking: Claude ki soch, Gemini ke kaam ki nahi.
                        _ => {}
                    }
                }
            }
        }
        if answers.is_empty() && parts.is_empty() {
            continue;
        }
        if let Some(last) = turns.last_mut() {
            if last.role == role {
                last.answers.extend(answers);
                last.parts.extend(parts);
                continue;
            }
        }
        turns.push(Turn {
            role: role.to_string(),
            answers,
            parts,
        });
    }
    let mut contents: Vec<Value> = Vec::new();
    for turn in turns {
        let Turn {
            role,
            mut answers,
            mut parts,
        } = turn;
        if !answers.is_empty() {
            let texts: Vec<String> = parts
                .iter()
                .filter(|part| is_text_only(*part))
                .map(|part| text_or_empty(part.get("text")))
                .collect();
            fold(&mut answers, &texts);
            parts.retain(|part| !is_text_only(part));
        }
        let mut all = answers;
        all.extend(parts);
        contents.push(json!({"role": role, "parts": all}));
    }
    if contents.first().and_then(|content| content.get("role")).and_then(Value::as_str) != Some("user") {
        contents.insert(0, json!({"role": "user", "parts": [{"text": "Continue."}]}));
    }
    if contents.last().and_then(|content| content.get("role")).and_then(Value::as_str) == Some("model") {
        // Gemini 3.5+: aakhri turn model ka (prefill) = 400.
        contents.push(json!({"role": "user", "parts": [{"text": "Continue."}]}));
    }
    contents
}

/// Poori Anthropic request -> Gemini `generateContent` ki body.
pub fn build_request(body: &Value, route: &Route) -> Value {
    let messages = body.get("messages").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let mut payload = json!({"contents": build_contents(messages, KEEP_IMAGES)});
    let system = system_text(body.get("system"));
    if !system.is_empty() {
        payload["systemInstruction"] = json!({"parts": [{"text": system}]});
    }
    let mut declarations: Vec<Value> = Vec::new();
    for tool in body.get("tools").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        if !tool.is_object() || !py_truthy(tool.get("name").unwrap_or(&Value::Null)) {
            continue;
        }
        match tool.get("type") {
            None | Some(Value::Null) => {}
            Some(Value::String(kind)) if kind.as_str() == "custom" => {}
            // Anthropic ke server tools (web search waghera) Gemini par nahi.
            _ => continue,
        }
        let name = gemini_name(&text_or_empty(tool.get("name")));
        let description: String = text_or_empty(tool.get("description")).chars().take(8000).collect();
        declarations.push(json!({
            "name": name,
            "description": description,
            "parametersJsonSchema": tool_schema(tool.get("input_schema")),
        }));
    }
    if !declarations.is_empty() {
        payload["tools"] = json!([{"functionDeclarations": declarations}]);
        let choice = body.get("tool_choice").filter(|value| value.is_object());
        let mode = match choice.and_then(|value| value.get("type")).and_then(Value::as_str) {
            Some("any") | Some("tool") => "ANY",
            Some("none") => "NONE",
            _ => "AUTO",
        };
        let mut calling = json!({"mode": mode});
        if choice.and_then(|value| value.get("type")).and_then(Value::as_str) == Some("tool") {
            if let Some(name) = choice.and_then(|value| value.get("name")).filter(|value| py_truthy(*value)) {
                calling["allowedFunctionNames"] = json!([gemini_name(&py_str(name))]);
            }
        }
        payload["toolConfig"] = json!({"functionCallingConfig": calling});
    }
    let wanted = match body.get("max_tokens") {
        Some(value) if py_truthy(value) => py_int(value).unwrap_or(DEFAULT_OUTPUT_TOKENS),
        _ => DEFAULT_OUTPUT_TOKENS,
    };
    let mut generation = json!({
        "maxOutputTokens": wanted.clamp(256, MAX_OUTPUT_TOKENS),
        "thinkingConfig": {"thinkingLevel": thinking_level(route)},
    });
    let stops: Vec<String> = body
        .get("stop_sequences")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(py_str)
                .filter(|stop| !stop.is_empty())
                .take(5)
                .collect()
        })
        .unwrap_or_default();
    if !stops.is_empty() {
        generation["stopSequences"] = json!(stops);
    }
    // temperature / top_p jaan boojh kar nahi: Gemini 3.5+ inhein nazar-andaz karta hai
    // aur aage ke models 400 denge.
    payload["generationConfig"] = generation;
    payload
}

/// Muft andaza (CLI ka `count_tokens`): ~4 huroof = 1 token, har tasveer ~1,100.
pub fn estimate_tokens(body: &Value) -> usize {
    let messages = body.get("messages").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let images = image_count(messages);
    let dump = |value: Option<&Value>| match value {
        Some(value) => serde_json::to_string(value).unwrap_or_else(|_| "null".to_string()),
        None => "null".to_string(),
    };
    let text = format!(
        "{{\"system\": {}, \"messages\": {}, \"tools\": {}}}",
        dump(body.get("system")),
        dump(body.get("messages")),
        dump(body.get("tools"))
    );
    static DATA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""data":\s*"([^"]{200,})""#).expect("data regex"));
    let data: usize = DATA
        .captures_iter(&text)
        .filter_map(|captures| captures.get(1).map(|group| group.as_str().len()))
        .sum();
    let text_len = text.chars().count();
    (text_len.saturating_sub(data) / 4 + images * 1_100).max(1)
}

// ── Google ki ghaltiyan ──────────────────────────────────────────────────────

/// Ek ghalti jo CLI ko Anthropic ki shakal mein milti hai.
#[derive(Debug, Clone)]
pub struct RelayError {
    pub status: u16,
    pub kind: String,
    pub message: String,
    pub retry_after: Option<f64>,
    // Pul ke andar: ye din ki hadd hai (fallback / nishan ke liye).
    pub daily: bool,
}

impl RelayError {
    pub fn new(status: u16, kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            kind: kind.into(),
            message: message.into(),
            retry_after: None,
            daily: false,
        }
    }

    pub fn with_retry_after(mut self, retry_after: Option<f64>) -> Self {
        self.retry_after = retry_after;
        self
    }

    pub fn body(&self) -> Value {
        json!({"type": "error", "error": {"type": self.kind, "message": self.message}})
    }
}

impl std::fmt::Display for RelayError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for RelayError {}

fn delay_secs(value: Option<&Value>) -> Option<f64> {
    static DELAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*([\d.]+)s\s*$").expect("delay regex"));
    let text = text_or_empty(value);
    DELAY
        .captures(&text)
        .and_then(|captures| captures.get(1))
        .and_then(|group| group.as_str().parse::<f64>().ok())
}

/// Google ki ghalti ka saaf roop.
#[derive(Debug, Clone, Default)]
pub struct GoogleError {
    pub status: u16,
    // "RESOURCE_EXHAUSTED", "INVALID_ARGUMENT" …
    pub code: String,
    pub message: String,
    // "API_KEY_INVALID" …
    pub reasons: Vec<String>,
    // "GenerateRequestsPerDayPerProjectPerModel-FreeTier" …
    pub quotas: Vec<String>,
    pub retry_delay: Option<f64>,
}

impl GoogleError {
    pub fn daily(&self) -> bool {
        let mut text = self.quotas.join(" ");
        text.push(' ');
        text.push_str(&self.message);
        let text = text.to_lowercase();
        text.contains("perday") || text.contains("per day")
    }

    pub fn free_tier(&self) -> bool {
        self.quotas.iter().any(|quota| quota.to_lowercase().contains("freetier"))
            || self.message.to_lowercase().contains("free_tier")
    }
}

pub fn parse_google_error(status: u16, raw: &[u8]) -> GoogleError {
    let mut error = GoogleError {
        status,
        ..Default::default()
    };
    let Ok(data) = serde_json::from_slice::<Value>(raw) else {
        error.message = String::from_utf8_lossy(raw).chars().take(400).collect();
        return error;
    };
    let data = match data {
        Value::Array(mut items) if !items.is_empty() => items.remove(0),
        other => other,
    };
    let Some(inner) = data.get("error").and_then(Value::as_object) else {
        return error;
    };
    error.code = text_or_empty(inner.get("status"));
    error.message = text_or_empty(inner.get("message"))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(600)
        .collect();
    for detail in inner.get("details").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        let Some(detail) = detail.as_object() else {
            continue;
        };
        let kind = text_or_empty(detail.get("@type"));
        if kind.ends_with("ErrorInfo") {
            if let Some(reason) = detail.get("reason").filter(|value| py_truthy(*value)) {
                error.reasons.push(py_str(reason));
            }
        } else if kind.ends_with("QuotaFailure") {
            for violation in detail.get("violations").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
                if let Some(quota) = violation.get("quotaId").filter(|value| py_truthy(*value)) {
                    error.quotas.push(py_str(quota));
                }
            }
        } else if kind.ends_with("RetryInfo") {
            error.retry_delay = delay_secs(detail.get("retryDelay"));
        }
    }
    error
}

/// Google ki ghalti -> CLI ke liye Anthropic ki ghalti, saaf angrezi mein.
pub fn relay_error(error: &GoogleError, model: &str) -> RelayError {
    let said = if error.message.is_empty() {
        format!("HTTP {}", error.status)
    } else {
        error.message.clone()
    };
    let lower = said.to_lowercase();
    if error.status == 429 {
        if error.daily() {
            let where_ = if error.free_tier() { "free daily limit" } else { "daily limit" };
            return RelayError::new(
                400,
                "invalid_request_error",
                format!(
                    "Gemini's {where_} for {model} is used up on this API key (Google: GenerateRequestsPerDay). \
                     It resets at midnight Pacific time. Until then PC tasks need another brain in Settings → AI Engine \
                     (Claude, OpenRouter, or a Gemini key on a paid Google project)."
                ),
            );
        }
        return RelayError::new(
            429,
            "rate_limit_error",
            format!("Gemini is rate-limiting this API key right now (too many requests per minute). {said}"),
        )
        .with_retry_after(Some(error.retry_delay.unwrap_or(10.0)));
    }
    if error.reasons.iter().any(|reason| reason.as_str() == "API_KEY_INVALID")
        || lower.contains("api key not valid")
        || (matches!(error.status, 401 | 403) && lower.contains("key"))
    {
        return RelayError::new(
            400,
            "invalid_request_error",
            format!(
                "Google rejected the Gemini API key (API key not valid, deleted or blocked). Check it in Settings → AI Engine. {said}"
            ),
        );
    }
    if error.status == 404 || lower.contains("not found") {
        return RelayError::new(
            400,
            "invalid_request_error",
            format!(
                "The Gemini model {model} is not available on this API key (model_not_found). Choose another Gemini model in Settings → AI Engine. {said}"
            ),
        );
    }
    if error.status == 402 {
        return RelayError::new(
            400,
            "invalid_request_error",
            format!(
                "The Google project behind this Gemini key has no prepaid credit left (insufficient credits). Add credit in Google AI Studio, or use another brain. {said}"
            ),
        );
    }
    if error.status == 403 {
        let code = if error.code.is_empty() { "PERMISSION_DENIED" } else { error.code.as_str() };
        return RelayError::new(
            400,
            "invalid_request_error",
            format!("Google refused this Gemini API key ({code}). {said}"),
        );
    }
    if lower.contains("location is not supported") {
        return RelayError::new(
            400,
            "invalid_request_error",
            format!(
                "Google's free Gemini API is not offered in this country or region. A paid Google project or another brain is needed. {said}"
            ),
        );
    }
    if error.status >= 500 {
        return RelayError::new(
            529,
            "overloaded_error",
            format!("Google's Gemini service is busy or unavailable right now (overloaded). {said}"),
        );
    }
    let code = if error.code.is_empty() {
        error.status.to_string()
    } else {
        error.code.clone()
    };
    RelayError::new(
        400,
        "invalid_request_error",
        format!("Gemini refused the request ({code}): {said}"),
    )
}

// ── Google se baat ───────────────────────────────────────────────────────────

static CLIENT: LazyLock<Mutex<Option<reqwest::Client>>> = LazyLock::new(|| Mutex::new(None));

fn http() -> reqwest::Client {
    let mut slot = CLIENT.lock();
    slot.get_or_insert_with(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs_f64(CONNECT_TIMEOUT_SECS))
            .timeout(Duration::from_secs_f64(READ_TIMEOUT_SECS))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
    .clone()
}

pub async fn close() {
    *CLIENT.lock() = None;
}

/// Google ka pata. Sirf tests (naqli Google) ke liye mahaul se badal sakta hai — aur
/// sirf isi PC ke pate par, taake koi mahaul ki setting user ki key kisi aur server
/// par na bhej sake.
fn gemini_url() -> String {
    let override_url = std::env::var("STONIC_VOICE_GEMINI_URL").unwrap_or_default();
    let override_url = override_url.trim().trim_end_matches('/');
    if override_url.starts_with("http://127.0.0.1:") || override_url.starts_with("http://localhost:") {
        return override_url.to_string();
    }
    GEMINI_URL.to_string()
}

/// Doosre Gemini model ke liye payload: soch ka level us model ka, aur purane model ke
/// thought signatures ki jagah Google ka bypass lafz.
fn payload_for_model(payload: &Value, route: &Route, model: &str) -> Value {
    let mut data = payload.clone();
    if let Some(thinking) = data
        .get_mut("generationConfig")
        .and_then(Value::as_object_mut)
        .and_then(|generation| generation.get_mut("thinkingConfig"))
        .and_then(Value::as_object_mut)
    {
        let base = (*route).clone();
        let route = Route {
            model: model.to_string(),
            ..base
        };
        thinking.insert("thinkingLevel".to_string(), json!(thinking_level(&route)));
    }
    if let Some(contents) = data.get_mut("contents").and_then(Value::as_array_mut) {
        for content in contents {
            let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) else {
                continue;
            };
            for part in parts {
                if part.get("functionCall").map(Value::is_object).unwrap_or(false) {
                    part["thoughtSignature"] = json!(BYPASS_SIGNATURE);
                }
            }
        }
    }
    data
}

fn http_error_name(error: &reqwest::Error) -> &'static str {
    if error.is_connect() {
        "ConnectError"
    } else if error.is_body() {
        "ReadError"
    } else if error.is_decode() {
        "DecodeError"
    } else {
        "HTTPError"
    }
}

/// Ek model par stream kholo. Minute ki hadd / 5xx par khud ruk kar dobara.
async fn open_model(
    route: &Route,
    payload: &Value,
    model: &str,
) -> Result<reqwest::Response, RelayError> {
    let url = format!("{}/models/{model}:streamGenerateContent?alt=sse", gemini_url());
    let client = http();
    let mut waited = 0.0f64;
    let mut server_tries = 0usize;
    loop {
        let response = client
            .post(url.as_str())
            .header("x-goog-api-key", route.key.as_str())
            .header("content-type", "application/json")
            .json(payload)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                if error.is_timeout() {
                    return Err(RelayError::new(
                        529,
                        "overloaded_error",
                        "Google's Gemini service did not answer in time (timed out).",
                    ));
                }
                return Err(RelayError::new(
                    529,
                    "overloaded_error",
                    format!(
                        "Could not reach Google's Gemini service (connection error: {}). Check the internet connection.",
                        http_error_name(&error)
                    ),
                ));
            }
        };
        let status = response.status().as_u16();
        if status == 200 {
            return Ok(response);
        }
        let raw = response.bytes().await.unwrap_or_default();
        let error = parse_google_error(status, &raw);
        let detail = if !error.quotas.is_empty() {
            format!("{:?}", error.quotas)
        } else {
            format!("{:?}", error.reasons)
        };
        log::warn!(
            "Gemini relay: Google {status} {} {detail} — {}",
            error.code,
            error.message.chars().take(200).collect::<String>()
        );
        if status == 429 && !error.daily() {
            let pause = error.retry_delay.unwrap_or(5.0).clamp(1.0, WAIT_STEP_CAP_SECS);
            if waited + pause <= MAX_WAIT_SECS {
                log::info!("Gemini relay: fi-minute hadd — {pause:.0} s ruk kar dobara");
                tokio::time::sleep(Duration::from_secs_f64(pause)).await;
                waited += pause;
                continue;
            }
        }
        if status >= 500 && server_tries < SERVER_RETRIES.len() {
            tokio::time::sleep(Duration::from_secs_f64(SERVER_RETRIES[server_tries])).await;
            server_tries += 1;
            continue;
        }
        let mut denied = relay_error(&error, model);
        if status == 429 && error.daily() {
            mark_exhausted(&route.key, model, &error);
            denied.daily = true;
        }
        return Err(denied);
    }
}

/// Google ka stream kholo — din ki hadd par doosre muft Gemini model se ek koshish.
async fn open(route: &Route, payload: &Value) -> Result<reqwest::Response, RelayError> {
    let mut model = next_model(&route.key, &route.model, &route.purpose);
    let mut first_daily: Option<RelayError> = None;
    let mut tried: HashSet<String> = HashSet::new();
    while !tried.contains(&model) {
        tried.insert(model.clone());
        let attempt = if model == route.model {
            payload.clone()
        } else {
            payload_for_model(payload, route, &model)
        };
        match open_model(route, &attempt, &model).await {
            Ok(response) => return Ok(response),
            Err(error) => {
                if !error.daily {
                    if let Some(daily) = first_daily {
                        // Fallback apni wajah se nakaam: asli wajah (din ki hadd) dikhe.
                        log::warn!(
                            "Gemini relay: fallback {model} nakaam — {}",
                            error.message.chars().take(160).collect::<String>()
                        );
                        return Err(daily);
                    }
                    return Err(error);
                }
                if first_daily.is_none() {
                    first_daily = Some(error);
                }
                if !FALLBACK_PURPOSES.contains(&route.purpose.as_str()) {
                    break;
                }
                let following = fallbacks(&route.model)
                    .into_iter()
                    .find(|alt| !tried.contains(alt) && !is_exhausted(&route.key, alt))
                    .unwrap_or_default();
                if following.is_empty() {
                    break;
                }
                log::info!(
                    "Gemini relay: {model} din ki hadd khatam — {following} se ek koshish ({})",
                    route.purpose
                );
                model = following;
            }
        }
    }
    Err(first_daily.unwrap_or_else(|| {
        RelayError::new(
            429,
            "rate_limit_error",
            "Gemini is not answering right now (daily limit).",
        )
    }))
}

/// Google ke SSE ki har `data:` line ek GenerateContentResponse.
fn parse_sse_line(line: &str) -> Option<Value> {
    let text = line.strip_prefix("data:")?.trim();
    if text.is_empty() || text == "[DONE]" {
        return None;
    }
    match serde_json::from_str::<Value>(text) {
        Ok(chunk) if chunk.is_object() => Some(chunk),
        Ok(_) => None,
        Err(_) => {
            log::debug!(
                "Gemini relay: parhi na ja saki line — {}",
                text.chars().take(120).collect::<String>()
            );
            None
        }
    }
}

type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>;

fn chunks(response: reqwest::Response) -> impl Stream<Item = Result<Value, RelayError>> + Send {
    let stream: ByteStream = Box::pin(response.bytes_stream());
    futures::stream::unfold(
        (stream, Vec::<u8>::new(), false, false),
        |(mut stream, mut buffer, mut done, mut failed)| async move {
            loop {
                if let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
                    let raw: Vec<u8> = buffer.drain(..=position).collect();
                    let line = String::from_utf8_lossy(&raw[..raw.len().saturating_sub(1)])
                        .trim_end_matches('\r')
                        .to_string();
                    if let Some(value) = parse_sse_line(&line) {
                        return Some((Ok(value), (stream, buffer, done, failed)));
                    }
                    continue;
                }
                if done {
                    if !buffer.is_empty() {
                        let line = String::from_utf8_lossy(&buffer).to_string();
                        buffer.clear();
                        if let Some(value) = parse_sse_line(&line) {
                            return Some((Ok(value), (stream, buffer, done, failed)));
                        }
                    }
                    if failed {
                        return Some((
                            Err(RelayError::new(
                                529,
                                "overloaded_error",
                                "Google's Gemini stream broke (connection error).",
                            )),
                            (stream, buffer, false, false),
                        ));
                    }
                    return None;
                }
                match stream.next().await {
                    Some(Ok(bytes)) => buffer.extend_from_slice(&bytes),
                    Some(Err(_)) => {
                        done = true;
                        failed = true;
                    }
                    None => done = true,
                }
            }
        },
    )
}

/// Gemini ke jawab ka ek tukra.
#[derive(Debug, Clone, Default)]
pub struct Event {
    // "text" | "tool" | "end"
    pub kind: String,
    pub text: String,
    pub name: String,
    pub args: Value,
    pub signature: String,
    // tool: Gemini ki apni call id
    pub call_id: String,
    // end: Anthropic ka stop_reason
    pub stop: String,
    pub usage: HashMap<String, i64>,
}

impl Event {
    fn text(text: String) -> Self {
        Self {
            kind: "text".to_string(),
            text,
            ..Default::default()
        }
    }

    fn tool(name: String, args: Value, signature: String, call_id: String) -> Self {
        Self {
            kind: "tool".to_string(),
            name,
            args,
            signature,
            call_id,
            ..Default::default()
        }
    }

    fn end(stop: &str, usage: HashMap<String, i64>) -> Self {
        Self {
            kind: "end".to_string(),
            stop: stop.to_string(),
            usage,
            ..Default::default()
        }
    }
}

fn usage_of(meta: Option<&Value>) -> HashMap<String, i64> {
    let Some(meta) = meta.filter(|value| value.is_object()) else {
        return HashMap::new();
    };
    let token = |key: &str| {
        meta.get(key)
            .and_then(py_int)
            .unwrap_or(0)
    };
    let mut usage = HashMap::new();
    usage.insert("input_tokens".to_string(), token("promptTokenCount"));
    usage.insert(
        "output_tokens".to_string(),
        token("candidatesTokenCount") + token("thoughtsTokenCount"),
    );
    usage
}

pub type EventStream = Pin<Box<dyn Stream<Item = Result<Event, RelayError>> + Send>>;
pub type SseStream = Pin<Box<dyn Stream<Item = String> + Send>>;

fn stream_from_receiver<T: Send + 'static>(rx: mpsc::Receiver<T>) -> impl Stream<Item = T> + Send {
    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
}

/// Gemini ka jawab, Anthropic ke tukron mein: text, tool calls, aakhir.
pub fn events(route: Route, payload: Value, names: HashMap<String, String>) -> EventStream {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        events_task(route, payload, names, tx).await;
    });
    Box::pin(stream_from_receiver(rx))
}

async fn events_task(
    route: Route,
    payload: Value,
    names: HashMap<String, String>,
    tx: mpsc::Sender<Result<Event, RelayError>>,
) {
    let mut said_text = false;
    for attempt in 0..=BAD_REPLY_RETRIES {
        let response = match open(&route, &payload).await {
            Ok(response) => response,
            Err(error) => {
                let _ = tx.send(Err(error)).await;
                return;
            }
        };
        let mut finish = String::new();
        let mut usage: HashMap<String, i64> = HashMap::new();
        let mut calls = 0usize;
        let mut produced = false;
        let mut blocked = String::new();
        let mut source = Box::pin(chunks(response));
        while let Some(item) = source.next().await {
            let chunk = match item {
                Ok(chunk) => chunk,
                Err(error) => {
                    let _ = tx.send(Err(error)).await;
                    return;
                }
            };
            let chunk_usage = usage_of(chunk.get("usageMetadata"));
            if !chunk_usage.is_empty() {
                usage = chunk_usage;
            }
            let feedback = chunk.get("promptFeedback").filter(|value| value.is_object());
            if let Some(reason) = feedback
                .and_then(|value| value.get("blockReason"))
                .filter(|value| py_truthy(*value))
            {
                blocked = py_str(reason);
            }
            for candidate in chunk
                .get("candidates")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[])
                .iter()
                .take(1)
            {
                if !candidate.is_object() {
                    continue;
                }
                if let Some(reason) = candidate.get("finishReason").filter(|value| py_truthy(*value)) {
                    finish = py_str(reason);
                }
                let content = candidate.get("content").filter(|value| value.is_object());
                for part in content
                    .and_then(|value| value.get("parts"))
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[])
                {
                    if !part.is_object() || part.get("thought").map(py_truthy).unwrap_or(false) {
                        continue;
                    }
                    let call = part.get("functionCall").filter(|value| value.is_object());
                    let called = call
                        .and_then(|value| value.get("name"))
                        .map(py_truthy)
                        .unwrap_or(false);
                    if called {
                        calls += 1;
                        produced = true;
                        let name = text_or_empty(call.and_then(|value| value.get("name")));
                        let args = call
                            .and_then(|value| value.get("args"))
                            .filter(|value| value.is_object())
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let event = Event::tool(
                            names.get(&name).cloned().unwrap_or_else(|| name.clone()),
                            args,
                            text_or_empty(part.get("thoughtSignature")),
                            text_or_empty(call.and_then(|value| value.get("id"))),
                        );
                        if tx.send(Ok(event)).await.is_err() {
                            return;
                        }
                    } else if py_truthy(part.get("text").unwrap_or(&Value::Null)) && !(said_text && attempt > 0) {
                        produced = true;
                        said_text = true;
                        let event = Event::text(text_or_empty(part.get("text")));
                        if tx.send(Ok(event)).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
        if !blocked.is_empty() || BLOCKED.contains(&finish.as_str()) {
            let reason = if !blocked.is_empty() { blocked } else { finish };
            log::warn!("Gemini relay: Google ne jawab roka ({reason})");
            let _ = tx
                .send(Ok(Event::text(format!(
                    "\n\n(Google's safety filter stopped this reply: {reason}.)"
                ))))
                .await;
            let _ = tx.send(Ok(Event::end("end_turn", usage))).await;
            return;
        }
        if BAD_CALL.contains(&finish.as_str()) && calls == 0 && attempt < BAD_REPLY_RETRIES {
            log::info!("Gemini relay: {finish} — dobara koshish ({})", attempt + 1);
            continue;
        }
        if !produced && !BAD_CALL.contains(&finish.as_str()) && attempt == 0 {
            // Bilkul khali jawab (na lafz, na call): ek dafa dobara. Phir bhi khali = khali.
            log::info!(
                "Gemini relay: khali jawab ({}) — dobara koshish",
                if finish.is_empty() { "no finishReason" } else { finish.as_str() }
            );
            continue;
        }
        if BAD_CALL.contains(&finish.as_str()) && calls == 0 {
            let _ = tx
                .send(Ok(Event::text(
                    "\n\n(Gemini could not form the next action. Ask again to continue.)".to_string(),
                )))
                .await;
        }
        let stop = if calls > 0 {
            "tool_use"
        } else if finish == "MAX_TOKENS" {
            "max_tokens"
        } else {
            "end_turn"
        };
        let _ = tx.send(Ok(Event::end(stop, usage))).await;
        return;
    }
}

// ── Jawab: Gemini -> Anthropic ───────────────────────────────────────────────

fn sse(kind: &str, data: &Value) -> String {
    format!(
        "event: {kind}\ndata: {}\n\n",
        serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string())
    )
}

fn tool_id() -> String {
    format!("toolu_{}", token_hex(12))
}

fn message_id() -> String {
    format!("msg_{}", token_hex(12))
}

fn model_name(body: &Value, route: &Route) -> String {
    match body.get("model") {
        Some(value) if py_truthy(value) => py_str(value),
        _ => route.model.clone(),
    }
}

/// Anthropic ka SSE (message_start … message_stop) — CLI isi ko parhta hai.
pub fn stream_messages(route: Route, body: Value, first: Option<Event>, rest: EventStream) -> SseStream {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        stream_task(route, body, first, rest, tx).await;
    });
    Box::pin(stream_from_receiver(rx))
}

async fn stream_task(
    route: Route,
    body: Value,
    first: Option<Event>,
    mut rest: EventStream,
    tx: mpsc::Sender<String>,
) {
    let start = json!({
        "type": "message_start",
        "message": {
            "id": message_id(), "type": "message", "role": "assistant", "model": model_name(&body, &route),
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": estimate_tokens(&body), "output_tokens": 1},
        },
    });
    if tx.send(sse("message_start", &start)).await.is_err() {
        return;
    }
    let mut index: i64 = -1;
    let mut open_text = false;
    let mut queued: Option<Result<Event, RelayError>> = first.map(Ok);
    loop {
        let item = match queued.take() {
            Some(item) => item,
            None => match rest.next().await {
                Some(item) => item,
                None => return,
            },
        };
        let event = match item {
            Ok(event) => event,
            Err(error) => {
                // Jawab shuru ho chuka tha (dobara koshish mein ghalti): SSE ki apni ghalti.
                let _ = tx.send(sse("error", &error.body())).await;
                return;
            }
        };
        match event.kind.as_str() {
            "text" => {
                if !open_text {
                    index += 1;
                    open_text = true;
                    let data = json!({"type": "content_block_start", "index": index, "content_block": {"type": "text", "text": ""}});
                    if tx.send(sse("content_block_start", &data)).await.is_err() {
                        return;
                    }
                }
                let data = json!({
                    "type": "content_block_delta", "index": index,
                    "delta": {"type": "text_delta", "text": event.text},
                });
                if tx.send(sse("content_block_delta", &data)).await.is_err() {
                    return;
                }
            }
            "tool" => {
                if open_text {
                    let data = json!({"type": "content_block_stop", "index": index});
                    if tx.send(sse("content_block_stop", &data)).await.is_err() {
                        return;
                    }
                    open_text = false;
                }
                index += 1;
                let id = tool_id();
                if !event.signature.is_empty() || !event.call_id.is_empty() {
                    remember_call(&id, &event.call_id, &event.signature);
                }
                let data = json!({
                    "type": "content_block_start", "index": index,
                    "content_block": {"type": "tool_use", "id": id, "name": event.name, "input": {}},
                });
                if tx.send(sse("content_block_start", &data)).await.is_err() {
                    return;
                }
                let partial = serde_json::to_string(&event.args).unwrap_or_else(|_| "{}".to_string());
                let data = json!({
                    "type": "content_block_delta", "index": index,
                    "delta": {"type": "input_json_delta", "partial_json": partial},
                });
                if tx.send(sse("content_block_delta", &data)).await.is_err() {
                    return;
                }
                let data = json!({"type": "content_block_stop", "index": index});
                if tx.send(sse("content_block_stop", &data)).await.is_err() {
                    return;
                }
            }
            "end" => {
                if open_text {
                    let data = json!({"type": "content_block_stop", "index": index});
                    if tx.send(sse("content_block_stop", &data)).await.is_err() {
                        return;
                    }
                }
                let mut usage = Map::new();
                usage.insert(
                    "output_tokens".to_string(),
                    json!(event.usage.get("output_tokens").copied().unwrap_or(0)),
                );
                if let Some(input) = event.usage.get("input_tokens") {
                    if *input != 0 {
                        usage.insert("input_tokens".to_string(), json!(input));
                    }
                }
                let data = json!({
                    "type": "message_delta",
                    "delta": {"stop_reason": event.stop, "stop_sequence": null},
                    "usage": usage,
                });
                let _ = tx.send(sse("message_delta", &data)).await;
                let _ = tx.send(sse("message_stop", &json!({"type": "message_stop"}))).await;
                return;
            }
            _ => {}
        }
    }
}

/// Bina stream wali request: wohi jawab ek JSON mein.
pub async fn collect_message(
    route: Route,
    body: Value,
    first: Option<Event>,
    mut rest: EventStream,
) -> Result<Value, RelayError> {
    let mut content: Vec<Value> = Vec::new();
    let mut stop = "end_turn".to_string();
    let mut usage = Map::new();
    usage.insert("input_tokens".to_string(), json!(estimate_tokens(&body)));
    usage.insert("output_tokens".to_string(), json!(0));
    let mut queued = first;
    loop {
        let item = match queued.take() {
            Some(event) => Ok(event),
            None => match rest.next().await {
                Some(item) => item,
                None => break,
            },
        };
        let event = item?;
        match event.kind.as_str() {
            "text" => {
                if let Some(last) = content.last_mut() {
                    if last.get("type").and_then(Value::as_str) == Some("text") {
                        let existing = last.get("text").map(|value| py_str(value)).unwrap_or_default();
                        last["text"] = json!(format!("{existing}{}", event.text));
                        continue;
                    }
                }
                content.push(json!({"type": "text", "text": event.text}));
            }
            "tool" => {
                let id = tool_id();
                if !event.signature.is_empty() || !event.call_id.is_empty() {
                    remember_call(&id, &event.call_id, &event.signature);
                }
                content.push(json!({"type": "tool_use", "id": id, "name": event.name, "input": event.args}));
            }
            "end" => {
                stop = event.stop;
                for (key, value) in event.usage {
                    if value != 0 {
                        usage.insert(key, json!(value));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(json!({
        "id": message_id(), "type": "message", "role": "assistant", "model": model_name(&body, &route),
        "content": content, "stop_reason": stop, "stop_sequence": null, "usage": usage,
    }))
}

/// Gemini ka naam -> asal tool naam (jo CLI ne bheja).
pub fn name_map(body: &Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for tool in body.get("tools").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        if let Some(name) = tool.get("name").filter(|value| py_truthy(*value)) {
            let real = py_str(name);
            out.insert(gemini_name(&real), real);
        }
    }
    out
}

pub enum Outcome {
    Stream(SseStream),
    Json(Value),
    Error(RelayError),
}

/// Pehla tukra stream shuru karne SE PEHLE liya jata hai: Google ki ghalti (key,
/// hadd) CLI ko asli HTTP status ke saath milti hai, adhoore stream mein nahi.
pub async fn handle_messages(route: Route, body: Value) -> Outcome {
    let started = Instant::now();
    let payload = build_request(&body, &route);
    let mut stream = events(route.clone(), payload, name_map(&body));
    let first = match stream.next().await {
        None => None,
        Some(Ok(event)) => Some(event),
        Some(Err(error)) => return Outcome::Error(error),
    };
    log::debug!(
        "Gemini relay: pehla tukra {:.1} s mein ({})",
        started.elapsed().as_secs_f64(),
        next_model(&route.key, &route.model, &route.purpose)
    );
    if body.get("stream").map(py_truthy).unwrap_or(false) {
        return Outcome::Stream(stream_messages(route, body, first, stream));
    }
    match collect_message(route, body, first, stream).await {
        Ok(value) => Outcome::Json(value),
        Err(_) => Outcome::Error(RelayError::new(
            500,
            "api_error",
            "Gemini relay failed (RelayError).",
        )),
    }
}

// ── Engine ke server par raaste (server.rs jorta hai) ────────────────────────

fn json_reply(value: Value, status: StatusCode, retry_after: Option<f64>) -> Response {
    let mut response = (status, axum::Json(value)).into_response();
    if let Some(secs) = retry_after {
        if let Ok(value) = axum::http::HeaderValue::try_from((secs as i64).to_string()) {
            response.headers_mut().insert("retry-after", value);
        }
    }
    response
}

fn sse_reply(stream: SseStream) -> Response {
    let body = Body::from_stream(
        stream.map(|item| Ok::<String, std::convert::Infallible>(item)),
    );
    let mut response = Response::new(body);
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, header::HeaderValue::from_static("text/event-stream"));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-cache"));
    response
}

async fn relay_messages(headers: HeaderMap, body: Bytes) -> Response {
    let Some(route) = route_for(&headers) else {
        return json_reply(
            RelayError::new(401, "authentication_error", "Unknown relay ticket.").body(),
            StatusCode::UNAUTHORIZED,
            None,
        );
    };
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return json_reply(
                RelayError::new(400, "invalid_request_error", "Body is not JSON.").body(),
                StatusCode::BAD_REQUEST,
                None,
            );
        }
    };
    if !parsed.is_object() {
        return json_reply(
            RelayError::new(400, "invalid_request_error", "Body must be an object.").body(),
            StatusCode::BAD_REQUEST,
            None,
        );
    }
    match handle_messages(route, parsed).await {
        Outcome::Error(error) => json_reply(
            error.body(),
            StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            error.retry_after,
        ),
        Outcome::Stream(stream) => sse_reply(stream),
        Outcome::Json(value) => json_reply(value, StatusCode::OK, None),
    }
}

async fn relay_count(headers: HeaderMap, body: Bytes) -> Response {
    if route_for(&headers).is_none() {
        return json_reply(
            RelayError::new(401, "authentication_error", "Unknown relay ticket.").body(),
            StatusCode::UNAUTHORIZED,
            None,
        );
    }
    let parsed: Value = serde_json::from_slice(&body).unwrap_or_else(|_| Value::Object(Map::new()));
    let parsed = if parsed.is_object() {
        parsed
    } else {
        Value::Object(Map::new())
    };
    json_reply(json!({"input_tokens": estimate_tokens(&parsed)}), StatusCode::OK, None)
}

/// FastAPI app par pul ke raaste. Ticket ki jaanch server.rs ke middleware mein hai.
pub fn install(router: Router) -> Router {
    router
        .route(&format!("{PATH}/v1/messages"), post(relay_messages))
        .route(&format!("{PATH}/v1/messages/count_tokens"), post(relay_count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderName, HeaderValue};

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::try_from(*value).unwrap(),
            );
        }
        map
    }

    fn messages(value: Value) -> Vec<Value> {
        value.as_array().cloned().unwrap_or_default()
    }

    #[test]
    fn gemini_name_keeps_valid_and_slugs_the_rest() {
        assert_eq!(gemini_name("PowerShell"), "PowerShell");
        assert_eq!(gemini_name("mcp__computer__left_click"), "mcp__computer__left_click");
        let slugged = gemini_name("my tool/name");
        assert!(slugged.starts_with("t_"));
        assert!(slugged.ends_with("_my_tool_name"));
        assert!(slugged.len() <= 64);
        assert_eq!(gemini_name("my tool/name"), slugged);
        assert!(!gemini_name("naam").is_empty());
    }

    #[test]
    fn clean_schema_keeps_only_known_words() {
        let schema = json!({
            "type": "object",
            "properties": {"x": {"type": "string", "const": "a", "exclusiveMinimum": 2, "weird": 1}},
            "weird": true,
        });
        let cleaned = clean_schema(&schema);
        assert!(cleaned.get("weird").is_none());
        let x = &cleaned["properties"]["x"];
        assert_eq!(x["enum"], json!(["a"]));
        assert_eq!(x["minimum"], json!(2));
        assert!(x.get("const").is_none());
        assert!(x.get("exclusiveMinimum").is_none());
        assert!(x.get("weird").is_none());
    }

    #[test]
    fn system_text_drops_cli_identity() {
        let system = json!([
            {"type": "text", "text": "You are Claude Code, Anthropic's CLI."},
            {"type": "text", "text": "Fonix ka apna prompt."},
            {"type": "text", "text": "   "},
        ]);
        assert_eq!(system_text(Some(&system)), "Fonix ka apna prompt.");
        assert_eq!(system_text(Some(&json!("hello"))), "hello");
        assert_eq!(system_text(None), "");
    }

    #[test]
    fn build_contents_tool_round_trip() {
        let _guard = TEST_LOCK.lock();
        let messages = messages(json!([
            {"role": "user", "content": "hello"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "mcp__computer__left_click", "input": {"x": 1}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "done"}]}
        ]));
        let contents = build_contents(&messages, KEEP_IMAGES);
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(contents[1]["parts"][0]["functionCall"]["name"], "mcp__computer__left_click");
        assert_eq!(contents[1]["parts"][0]["thoughtSignature"], BYPASS_SIGNATURE);
        assert_eq!(contents[2]["role"], "user");
        assert_eq!(contents[2]["parts"][0]["functionResponse"]["name"], "mcp__computer__left_click");
        assert_eq!(contents[2]["parts"][0]["functionResponse"]["response"]["output"], "done");
    }

    #[test]
    fn build_contents_fixes_first_and_last_turn() {
        let first_model = messages(json!([{"role": "assistant", "content": "hi"}]));
        let contents = build_contents(&first_model, KEEP_IMAGES);
        assert_eq!(contents[0]["parts"][0]["text"], "Continue.");
        assert_eq!(contents[1]["role"], "model");
        let last = contents.last().unwrap();
        assert_eq!(last["role"], "user");
        assert_eq!(last["parts"][0]["text"], "Continue.");
    }

    #[test]
    fn build_contents_keeps_only_last_images() {
        let image = |n: usize| json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": format!("data{n}")}});
        let messages = messages(json!([{"role": "user", "content": [
            image(1), image(2), image(3), image(4)
        ]}]));
        let contents = build_contents(&messages, KEEP_IMAGES);
        let parts = contents[0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0]["text"], OLD_IMAGE);
        assert_eq!(parts[1]["inlineData"]["displayName"], "image-2.png");
        assert_eq!(parts[3]["inlineData"]["displayName"], "image-4.png");
    }

    #[test]
    fn build_request_translates_tools_and_limits() {
        let body = json!({
            "model": "gemini-3.5-flash-lite",
            "max_tokens": 100,
            "system": [{"type": "text", "text": "You are Claude Code"}, {"type": "text", "text": "Fonix prompt"}],
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"name": "PowerShell", "description": "run", "input_schema": {"type": "object", "properties": {"cmd": {"type": "string"}}}},
                {"name": "web", "type": "web_search_20250305"}
            ],
            "tool_choice": {"type": "any"},
            "stop_sequences": ["END"]
        });
        let route = Route::new("k", "gemini-3.5-flash-lite");
        let payload = build_request(&body, &route);
        assert_eq!(payload["systemInstruction"]["parts"][0]["text"], "Fonix prompt");
        assert_eq!(payload["tools"][0]["functionDeclarations"].as_array().unwrap().len(), 1);
        assert_eq!(payload["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
        // 100 -> kam se kam 256.
        assert_eq!(payload["generationConfig"]["maxOutputTokens"], json!(256));
        assert_eq!(payload["generationConfig"]["thinkingConfig"]["thinkingLevel"], "medium");
        assert_eq!(payload["generationConfig"]["stopSequences"][0], "END");
    }

    #[test]
    fn ticket_route_matching() {
        let _guard = TEST_LOCK.lock();
        forget_all();
        assert!(ticket_for("", "m", "low", "voice").is_err());
        let ticket = ticket_for("key-1", "gemini-3.5-flash-lite", "high", "voice").unwrap();
        assert_eq!(model_for(&ticket), "gemini-3.5-flash-lite");
        assert_eq!(
            ticket_for("key-1", "gemini-3.5-flash-lite", "high", "voice").unwrap(),
            ticket
        );
        let route = route_for(&headers(&[("authorization", &format!("Bearer {ticket}"))])).unwrap();
        assert_eq!(route.key, "key-1");
        assert_eq!(route.thinking, "high");
        assert!(route_for(&headers(&[("x-api-key", &ticket)])).is_some());
        assert!(route_for(&headers(&[("x-api-key", "nope")])).is_none());
        assert!(route_for(&HeaderMap::new()).is_none());
        assert_eq!(model_for("unknown"), "");
        forget_all();
    }

    #[test]
    fn daily_exhaustion_switches_free_models_only_for_voice_and_world() {
        let _guard = TEST_LOCK.lock();
        forget_all();
        let error = GoogleError {
            status: 429,
            retry_delay: Some(3600.0),
            ..Default::default()
        };
        mark_exhausted("k", "gemini-3.5-flash-lite", &error);
        assert!(is_exhausted("k", "gemini-3.5-flash-lite"));
        assert_eq!(next_model("k", "gemini-3.5-flash-lite", "voice"), "gemini-3.8-flash");
        assert_eq!(next_model("k", "gemini-3.5-flash-lite", "world"), "gemini-3.8-flash");
        assert_eq!(next_model("k", "gemini-3.5-flash-lite", "soul"), "gemini-3.5-flash-lite");
        forget_all();
    }

    #[test]
    fn base_url_needs_a_port() {
        let _guard = TEST_LOCK.lock();
        PORT.store(0, Ordering::SeqCst);
        assert!(base_url().is_err());
        set_port(4321);
        assert_eq!(base_url().unwrap(), "http://127.0.0.1:4321/relay/gemini");
        PORT.store(0, Ordering::SeqCst);
    }

    #[test]
    fn parse_google_error_reads_quota_and_retry() {
        let raw = br#"{"error":{"status":"RESOURCE_EXHAUSTED","message":"Quota  exceeded","details":[
            {"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaId":"GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]},
            {"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"7s"}]}}"#;
        let error = parse_google_error(429, raw);
        assert_eq!(error.code, "RESOURCE_EXHAUSTED");
        assert_eq!(error.message, "Quota exceeded");
        assert!(error.daily());
        assert!(error.free_tier());
        assert_eq!(error.retry_delay, Some(7.0));
        assert_eq!(parse_google_error(500, b"boom").message, "boom");
    }

    #[test]
    fn relay_error_maps_google_to_anthropic() {
        let daily = GoogleError {
            status: 429,
            quotas: vec!["GenerateRequestsPerDayPerProjectPerModel-FreeTier".to_string()],
            ..Default::default()
        };
        let mapped = relay_error(&daily, "gemini-3.5-flash-lite");
        assert_eq!(mapped.status, 400);
        assert!(mapped.message.contains("free daily limit"));
        let rate = GoogleError {
            status: 429,
            ..Default::default()
        };
        let mapped = relay_error(&rate, "m");
        assert_eq!(mapped.status, 429);
        assert_eq!(mapped.retry_after, Some(10.0));
        let key = GoogleError {
            status: 400,
            reasons: vec!["API_KEY_INVALID".to_string()],
            message: "API key not valid".to_string(),
            ..Default::default()
        };
        assert_eq!(relay_error(&key, "m").status, 400);
        let missing = GoogleError {
            status: 404,
            ..Default::default()
        };
        assert!(relay_error(&missing, "m").message.contains("model_not_found"));
        let busy = GoogleError {
            status: 503,
            ..Default::default()
        };
        let mapped = relay_error(&busy, "m");
        assert_eq!(mapped.status, 529);
        assert_eq!(mapped.kind, "overloaded_error");
    }

    #[test]
    fn estimate_tokens_counts_images_and_text() {
        let small = json!({"messages": [{"role": "user", "content": "hi"}]});
        assert!(estimate_tokens(&small) >= 1);
        let with_image = json!({"messages": [{"role": "user", "content": [
            {"type": "image", "source": {"type": "base64", "data": "x".repeat(400)}}
        ]}]});
        assert!(estimate_tokens(&with_image) > estimate_tokens(&small));
    }

    #[test]
    fn sse_lines_parse_only_data_objects() {
        assert!(parse_sse_line("event: message").is_none());
        assert_eq!(parse_sse_line("data: {\"a\":1}").unwrap()["a"], json!(1));
        assert!(parse_sse_line("data: [DONE]").is_none());
        assert!(parse_sse_line("data: nope").is_none());
    }

    #[test]
    fn next_pacific_midnight_is_in_the_future() {
        let until = next_midnight_pacific();
        assert!(until > now_secs() + 60.0);
    }
}
