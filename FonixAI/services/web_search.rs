// Port of FONIX-GEN1/Fonix/services/web-search.js.
//
// The web_search tool for Fonix Voice: result formatting, provider response
// parsing, per-key model memory and the Gemini -> Claude key order. HTTP sits
// behind the JsonPoster trait; no network client is linked in this build, so
// UnavailablePoster reports every request as a network failure.

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Map, Value};

pub const GEMINI_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
pub const ANTHROPIC_SEARCH_MODEL: &str = "claude-haiku-5-5";
pub const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
pub const OPENROUTER_SEARCH_MODEL: &str = "anthropic/claude-haiku-5.5";
pub const MAX_QUERY_CHARS: usize = 500;

const GEMINI_TIMEOUT_MS: u64 = 15_000;
const CLAUDE_TIMEOUT_MS: u64 = 35_000;
const CLOUD_TIMEOUT_MS: u64 = 35_000;
const MAX_RESULT_CHARS: usize = 3000;
const MAX_SOURCES: usize = 5;
const GEMINI_SKIP_MS: f64 = 10.0 * 60.0 * 1000.0;
const MAX_MEMORY: usize = 20;

// ── Small helpers ───────────────────────────────────────────────────────────

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(_) => true,
    }
}

fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => i.to_string(),
            (None, Some(f)) if f.fract() == 0.0 && f.abs() < 1e21 => format!("{}", f as i64),
            (None, Some(f)) => f.to_string(),
            _ => n.to_string(),
        },
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn get_path<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(key)?;
    }
    Some(current)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `toLocaleDateString('en-US', { weekday, year, month, day })` in local time.
pub fn today_at(now_ms: i64) -> String {
    const WEEKDAYS: [&str; 7] = [
        "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September",
        "October", "November", "December",
    ];
    let (year, month, day, _, _) = crate::services::awareness_manager::local_parts(now_ms);
    let days = days_from_civil(year as i64, month as i64, day as i64);
    let weekday = (days + 4).rem_euclid(7) as usize;
    format!(
        "{}, {} {}, {}",
        WEEKDAYS[weekday],
        MONTHS[(month - 1) as usize],
        day,
        year
    )
}

pub fn today() -> String {
    today_at(now_ms())
}

pub fn clean_query(value: &Value) -> String {
    let text = match value {
        Value::Null => String::new(),
        other => js_string(other),
    };
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(MAX_QUERY_CHARS).collect()
}

fn short_text(text: &str, limit: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(limit).collect()
}

pub fn short_message(value: &Value, limit: usize) -> String {
    if js_truthy(value) {
        short_text(&js_string(value), limit)
    } else {
        String::new()
    }
}

/// Model-facing result: answer plus sources, within limits.
pub fn format_result(text: &str, sources: &[Value]) -> String {
    let list = sources
        .iter()
        .filter(|s| s.get("uri").map(js_truthy).unwrap_or(false))
        .take(MAX_SOURCES)
        .map(|s| {
            let uri = s.get("uri").and_then(Value::as_str).unwrap_or("");
            let title = s
                .get("title")
                .filter(|t| js_truthy(t))
                .map(js_string)
                .unwrap_or_else(|| uri.to_string());
            format!("• {title}: {uri}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let full = if list.is_empty() {
        text.trim().to_string()
    } else {
        format!("{}\n\nSources:\n{list}", text.trim())
    };
    if full.chars().count() > MAX_RESULT_CHARS {
        format!(
            "{}\n[...truncated]",
            full.chars().take(MAX_RESULT_CHARS).collect::<String>()
        )
    } else {
        full
    }
}

/// Instructions for Claude on both routes.
pub fn search_instruction(now_ms: i64) -> String {
    [
        "You look things up on the web for a voice assistant.".to_string(),
        format!("Today is {}.", today_at(now_ms)),
        "Search the web, then answer the question in a few short sentences with the key facts (names, numbers, dates, places).".to_string(),
        "Base the answer on what the search found, and say plainly when the search did not find it.".to_string(),
    ]
    .join(" ")
}

// ── HTTP seam ───────────────────────────────────────────────────────────────

pub struct PostResult {
    pub status: u16,
    pub data: Option<Value>,
    pub error: Option<String>,
}

impl PostResult {
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("status".into(), json!(self.status));
        map.insert("data".into(), self.data.clone().unwrap_or(Value::Null));
        if let Some(error) = &self.error {
            map.insert("error".into(), json!(error));
        }
        Value::Object(map)
    }
}

/// Synchronous stand-in for the JS `fetch`: callers run it on a worker thread.
pub trait JsonPoster {
    fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
        timeout_ms: u64,
    ) -> PostResult;
}

/// Real HTTP through curl.exe (ships with Windows), like the host's http-fetch.
pub struct CurlPoster;

impl JsonPoster for CurlPoster {
    fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
        timeout_ms: u64,
    ) -> PostResult {
        let max_time = (timeout_ms / 1000).max(1).to_string();
        let mut cmd = std::process::Command::new("curl.exe");
        cmd.args([
            "-sS",
            "-L",
            "--max-time",
            max_time.as_str(),
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-w",
            "\n__STATUS__%{http_code}",
        ]);
        for (key, value) in headers {
            cmd.arg("-H").arg(format!("{key}: {value}"));
        }
        cmd.arg("--data-binary").arg(body.to_string()).arg(url);
        crate::hide_console(&mut cmd);
        match cmd.output() {
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout).into_owned();
                let (data_text, status) = match text.rsplit_once("\n__STATUS__") {
                    Some((data, status)) => (data.to_string(), status.trim().parse::<u16>().unwrap_or(0)),
                    None => (text, 0),
                };
                if status == 0 && !out.status.success() {
                    return PostResult {
                        status: 0,
                        data: None,
                        error: Some(String::from_utf8_lossy(&out.stderr).trim().to_string()),
                    };
                }
                PostResult { status, data: serde_json::from_str(&data_text).ok(), error: None }
            }
            Err(error) => PostResult { status: 0, data: None, error: Some(error.to_string()) },
        }
    }
}

/// No HTTP client is available here; every request fails like a dead network.
pub struct UnavailablePoster;

impl JsonPoster for UnavailablePoster {
    fn post_json(
        &self,
        _url: &str,
        _headers: &[(&str, &str)],
        _body: &Value,
        _timeout_ms: u64,
    ) -> PostResult {
        PostResult {
            status: 0,
            data: None,
            error: Some("network client not available in this build".into()),
        }
    }
}

// ── Key memory ──────────────────────────────────────────────────────────────

fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in data {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

// shortcut: memory ids use FNV-1a, not the JS sha256(key).slice(0,16); the id
// never leaves this module, upgrade if it must match JS across restarts.
fn fingerprint(key: &str) -> String {
    format!("{:016x}", fnv1a64(key.as_bytes()))
}

fn memory() -> &'static Mutex<Vec<(String, Value)>> {
    static MEMORY: OnceLock<Mutex<Vec<(String, Value)>>> = OnceLock::new();
    MEMORY.get_or_init(|| Mutex::new(Vec::new()))
}

fn remember(key: &str, value: Value) {
    let id = fingerprint(key);
    let mut map = memory().lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|(k, _)| k != &id);
    map.push((id, value));
    while map.len() > MAX_MEMORY {
        map.remove(0);
    }
}

/// Only for tests, like the JS `_forgetAll`.
pub fn forget_all() {
    memory().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn remembered(key: &str) -> Value {
    let id = fingerprint(key);
    memory()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(k, _)| k == &id)
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| json!({}))
}

pub fn gemini_search_models() -> Vec<Value> {
    vec![
        json!({ "model": "gemini-3.5-flash-lite", "thinkingConfig": { "thinkingLevel": "minimal" } }),
        json!({ "model": "gemini-2.5-flash", "thinkingConfig": { "thinkingBudget": 0 } }),
        json!({ "model": "gemini-3.8-flash", "thinkingConfig": { "thinkingLevel": "low" } }),
    ]
}

// ── Fonix Cloud ────────────────────────────────────────────────────────────

/// Gateway `/v1/search`. The reply is `{ text, sources: [{title, uri}] }`.
pub fn search_cloud(url: &str, token: &str, query: &str, fetch: &dyn JsonPoster) -> Value {
    let auth = format!("Bearer {token}");
    let res = fetch.post_json(
        &format!("{url}/v1/search"),
        &[("authorization", auth.as_str())],
        &json!({ "query": query }),
        CLOUD_TIMEOUT_MS,
    );
    if res.status == 200 {
        let data = res.data.as_ref().unwrap_or(&Value::Null);
        let text = data.get("text").map(js_string).unwrap_or_default().trim().to_string();
        let sources: Vec<Value> = data
            .get("sources")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|s| s.get("uri").map(js_truthy).unwrap_or(false))
                    .map(|s| {
                        let uri = js_string(s.get("uri").unwrap_or(&Value::Null));
                        let title = s
                            .get("title")
                            .filter(|t| js_truthy(t))
                            .map(js_string)
                            .unwrap_or_else(|| uri.clone());
                        json!({ "title": short_text(&title, 80), "uri": uri })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let text = if text.is_empty() { "No results found.".to_string() } else { text };
        return json!({ "ok": true, "via": "cloud", "text": text, "sources": sources });
    }
    let code = short_message(
        get_path(&res.to_json(), &["data", "error", "message"]).unwrap_or(&Value::Null),
        220,
    );
    if res.status == 402 || code == "insufficient_balance" || code == "plan_required" {
        return json!({ "ok": false, "code": "cloud_no_plan", "permanent": true });
    }
    if res.status == 429 {
        return json!({ "ok": false, "code": "cloud_limit", "permanent": true });
    }
    if res.status == 401 || res.status == 403 {
        return json!({ "ok": false, "code": "cloud_signin", "permanent": true });
    }
    json!({
        "ok": false,
        "code": "cloud_unavailable",
        "permanent": false,
        "detail": res.error.clone().unwrap_or_else(|| format!("HTTP {}", res.status)),
    })
}

// ── Gemini (user's key) ─────────────────────────────────────────────────────

pub fn parse_gemini(data: &Value) -> Value {
    let candidate = data.get("candidates").and_then(|c| c.get(0));
    let text = candidate
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .map(|part| {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        String::new()
                    } else {
                        part.get("text").and_then(Value::as_str).unwrap_or("").to_string()
                    }
                })
                .collect::<String>()
        })
        .unwrap_or_default()
        .trim()
        .to_string();
    let sources: Vec<Value> = candidate
        .and_then(|c| c.get("groundingMetadata"))
        .and_then(|g| g.get("groundingChunks"))
        .and_then(Value::as_array)
        .map(|chunks| {
            chunks
                .iter()
                .filter_map(|chunk| {
                    let web = chunk.get("web")?;
                    let uri = web.get("uri")?;
                    if !js_truthy(uri) {
                        return None;
                    }
                    let uri = js_string(uri);
                    let title = web
                        .get("title")
                        .filter(|t| js_truthy(t))
                        .map(js_string)
                        .unwrap_or_else(|| uri.clone());
                    Some(json!({ "title": short_text(&title, 80), "uri": uri }))
                })
                .collect()
        })
        .unwrap_or_default();
    json!({ "text": text, "sources": sources })
}

/// Google says the key itself is wrong or disabled.
pub fn is_bad_key(res: &PostResult) -> bool {
    let data = res.data.as_ref().unwrap_or(&Value::Null);
    let error = data.get("error");
    let text_of = |value: Option<&Value>| match value {
        Some(v) if js_truthy(v) => js_string(v),
        _ => String::new(),
    };
    let details = match error.and_then(|e| e.get("details")).filter(|v| js_truthy(v)) {
        Some(v) => serde_json::to_string(v).unwrap_or_default(),
        None => "\"\"".to_string(),
    };
    let message = format!(
        "{} {} {}",
        text_of(error.and_then(|e| e.get("status"))),
        text_of(error.and_then(|e| e.get("message"))),
        details
    )
    .to_lowercase();
    [
        "api_key_invalid",
        "api key not valid",
        "api key expired",
        "api_key_service_blocked",
        "leaked",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

/// Google Search with the user's Gemini key, models in order; the one that
/// worked is remembered. If none works, Gemini is skipped for a while.
pub fn search_gemini(key: &str, query: &str, fetch: &dyn JsonPoster, now_ms: f64) -> Value {
    let seen = remembered(key);
    if let Some(skip_until) = seen.get("skipUntil").and_then(Value::as_f64) {
        if skip_until > now_ms {
            return json!({
                "ok": false,
                "skipped": true,
                "badKey": seen.get("badKey").map(js_truthy).unwrap_or(false),
                "reason": seen.get("reason").and_then(Value::as_str).unwrap_or(""),
            });
        }
    }

    let mut order = gemini_search_models();
    if let Some(model) = seen.get("model").and_then(Value::as_str) {
        // Stable sort: the remembered model moves to the front.
        order.sort_by_key(|entry| {
            if entry.get("model").and_then(Value::as_str) == Some(model) {
                0
            } else {
                1
            }
        });
    }

    let mut failures: Vec<String> = Vec::new();
    let mut bad_key = false;
    for entry in &order {
        let model = entry.get("model").and_then(Value::as_str).unwrap_or("");
        let body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": query }] }],
            "tools": [{ "googleSearch": {} }],
            "generationConfig": {
                "thinkingConfig": entry.get("thinkingConfig").cloned().unwrap_or_else(|| json!({})),
            },
        });
        let res = fetch.post_json(
            &format!("{GEMINI_BASE}/models/{model}:generateContent"),
            &[("x-goog-api-key", key)],
            &body,
            GEMINI_TIMEOUT_MS,
        );
        if res.status == 0 {
            // Could not reach Google at all: another model would stall too.
            return json!({
                "ok": false,
                "network": true,
                "reason": format!("Google did not answer ({})", res.error.as_deref().unwrap_or("network")),
            });
        }
        if res.status == 200 {
            let parsed = parse_gemini(res.data.as_ref().unwrap_or(&Value::Null));
            let text = parsed.get("text").and_then(Value::as_str).unwrap_or("");
            if !text.is_empty() {
                remember(key, json!({ "model": model }));
                return json!({
                    "ok": true,
                    "via": model,
                    "text": text,
                    "sources": parsed.get("sources").cloned().unwrap_or_else(|| json!([])),
                });
            }
            failures.push(format!("{model}: empty answer"));
            continue;
        }
        failures.push(format!(
            "{model}: {} {}",
            res.status,
            short_message(
                get_path(res.data.as_ref().unwrap_or(&Value::Null), &["error", "message"])
                    .unwrap_or(&Value::Null),
                220
            )
        ));
        if is_bad_key(&res) {
            bad_key = true;
            break;
        }
    }

    let reason = failures.join(" | ");
    remember(
        key,
        json!({
            "model": seen.get("model").cloned().unwrap_or(Value::Null),
            "skipUntil": now_ms + GEMINI_SKIP_MS,
            "reason": &reason,
            "badKey": bad_key,
        }),
    );
    json!({ "ok": false, "badKey": bad_key, "reason": reason })
}

// ── Claude (Anthropic key) ──────────────────────────────────────────────────

pub fn parse_anthropic(data: &Value) -> Value {
    let blocks = data
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let text = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .map(|b| b.get("text").and_then(Value::as_str).unwrap_or(""))
        .collect::<String>()
        .trim()
        .to_string();
    let results: Vec<&Value> = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("web_search_tool_result"))
        .collect();
    let mut sources: Vec<Value> = Vec::new();
    for block in &results {
        let Some(items) = block.get("content").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let Some(url) = item.get("url").and_then(Value::as_str).filter(|u| !u.is_empty()) else {
                continue;
            };
            if sources
                .iter()
                .any(|s| s.get("uri").and_then(Value::as_str) == Some(url))
            {
                continue;
            }
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .unwrap_or(url);
            sources.push(json!({ "title": short_text(title, 80), "uri": url }));
        }
    }
    // Search failures arrive inside a 200 (content is an object, not a list).
    let errors: Vec<String> = results
        .iter()
        .filter(|b| b.get("content").map(|c| !c.is_array()).unwrap_or(false))
        .filter_map(|b| {
            b.get("content")
                .and_then(|c| c.get("error_code"))
                .map(js_string)
                .filter(|e| !e.is_empty())
        })
        .collect();
    let searched = data
        .get("usage")
        .and_then(|u| u.get("server_tool_use"))
        .and_then(|s| s.get("web_search_requests"))
        .map(|n| n.as_f64().unwrap_or(0.0) > 0.0)
        .unwrap_or(false)
        || !sources.is_empty();
    json!({ "text": text, "sources": sources, "errors": errors, "searched": searched })
}

pub fn search_anthropic(key: &str, query: &str, fetch: &dyn JsonPoster, now_ms: i64) -> Value {
    let body = json!({
        "model": ANTHROPIC_SEARCH_MODEL,
        "max_tokens": 2048,
        "output_config": { "effort": "low" },
        "system": search_instruction(now_ms),
        "tools": [{ "type": "web_search_20250305", "name": "web_search", "max_uses": 3 }],
        "messages": [{ "role": "user", "content": query }],
    });
    let res = fetch.post_json(
        ANTHROPIC_URL,
        &[("x-api-key", key), ("anthropic-version", "2023-06-01")],
        &body,
        CLAUDE_TIMEOUT_MS,
    );
    if res.status != 200 {
        let code = if res.status == 0 { String::new() } else { res.status.to_string() };
        let message = res
            .data
            .as_ref()
            .and_then(|d| get_path(d, &["error", "message"]))
            .map(js_string)
            .filter(|m| !m.is_empty())
            .or_else(|| res.error.clone())
            .unwrap_or_default();
        return json!({
            "ok": false,
            "network": res.status == 0,
            "reason": format!("Claude: {code} {}", short_text(&message, 220)).trim().to_string(),
        });
    }
    let parsed = parse_anthropic(res.data.as_ref().unwrap_or(&Value::Null));
    let text = parsed.get("text").and_then(Value::as_str).unwrap_or("");
    let searched = parsed.get("searched").and_then(Value::as_bool).unwrap_or(false);
    if text.is_empty() || !searched {
        let errors = parsed
            .get("errors")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(js_string).collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        let detail = if errors.is_empty() { "no search result".to_string() } else { errors };
        return json!({ "ok": false, "reason": format!("Claude web search: {detail}") });
    }
    json!({
        "ok": true,
        "via": ANTHROPIC_SEARCH_MODEL,
        "text": text,
        "sources": parsed.get("sources").cloned().unwrap_or_else(|| json!([])),
    })
}

// ── Claude (OpenRouter key) ─────────────────────────────────────────────────

pub fn search_openrouter(key: &str, query: &str, fetch: &dyn JsonPoster, now_ms: i64) -> Value {
    let auth = format!("Bearer {key}");
    let body = json!({
        "model": OPENROUTER_SEARCH_MODEL,
        "max_tokens": 2048,
        "plugins": [{ "id": "web", "max_results": MAX_SOURCES }],
        "messages": [
            { "role": "system", "content": search_instruction(now_ms) },
            { "role": "user", "content": query },
        ],
    });
    let res = fetch.post_json(
        OPENROUTER_URL,
        &[
            ("authorization", auth.as_str()),
            ("HTTP-Referer", "http://localhost:45678"),
            ("X-Title", "Fonix"),
        ],
        &body,
        CLAUDE_TIMEOUT_MS,
    );
    if res.status != 200 {
        let code = if res.status == 0 { String::new() } else { res.status.to_string() };
        let message = res
            .data
            .as_ref()
            .and_then(|d| get_path(d, &["error", "message"]))
            .map(js_string)
            .filter(|m| !m.is_empty())
            .or_else(|| res.error.clone())
            .unwrap_or_default();
        return json!({
            "ok": false,
            "network": res.status == 0,
            "reason": format!("OpenRouter: {code} {}", short_text(&message, 220)).trim().to_string(),
        });
    }
    let data = res.data.as_ref().unwrap_or(&Value::Null);
    let message = data
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let text = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mut sources: Vec<Value> = Vec::new();
    for note in message.get("annotations").and_then(Value::as_array).cloned().unwrap_or_default() {
        let cite = if note.get("type").and_then(Value::as_str) == Some("url_citation") {
            note.get("url_citation").cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let Some(url) = cite.get("url").and_then(Value::as_str).filter(|u| !u.is_empty()) else {
            continue;
        };
        if sources.iter().any(|s| s.get("uri").and_then(Value::as_str) == Some(url)) {
            continue;
        }
        let title = cite
            .get("title")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .unwrap_or(url);
        sources.push(json!({ "title": short_text(title, 80), "uri": url }));
    }
    if text.is_empty() {
        return json!({ "ok": false, "reason": "OpenRouter web search: empty answer" });
    }
    json!({ "ok": true, "via": OPENROUTER_SEARCH_MODEL, "text": text, "sources": sources })
}

// ── Custom API: the whole chain ─────────────────────────────────────────────

/// Search with the user's own keys: Gemini first, then Claude (whichever key
/// exists). `keys` is `{ gemini, anthropic, openrouter }`.
pub fn search_with_own_keys(
    keys: &Value,
    query: &str,
    fetch: &dyn JsonPoster,
    now_ms: f64,
    log: &dyn Fn(&str),
) -> Value {
    let key_of = |name: &str| {
        keys.get(name)
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .map(str::to_string)
    };
    let gemini = key_of("gemini");
    let anthropic = key_of("anthropic");
    let openrouter = key_of("openrouter");

    let mut reasons: Vec<String> = Vec::new();
    let mut network = false;

    if let Some(key) = &gemini {
        let result = search_gemini(key, query, fetch, now_ms);
        if result.get("ok").map(js_truthy).unwrap_or(false) {
            return result;
        }
        network = result.get("network").map(js_truthy).unwrap_or(false);
        let reason = result.get("reason").and_then(Value::as_str).unwrap_or("");
        reasons.push(format!("Gemini key - {reason}"));
        let skipped = result.get("skipped").map(js_truthy).unwrap_or(false);
        log(&format!(
            "Gemini search failed{}: {reason}",
            if skipped { " (remembered)" } else { "" }
        ));
    }

    if !network {
        if let Some(key) = anthropic.as_ref().or(openrouter.as_ref()) {
            let result = if anthropic.is_some() {
                search_anthropic(key, query, fetch, now_ms as i64)
            } else {
                search_openrouter(key, query, fetch, now_ms as i64)
            };
            if result.get("ok").map(js_truthy).unwrap_or(false) {
                return result;
            }
            network = result.get("network").map(js_truthy).unwrap_or(false);
            let reason = result.get("reason").and_then(Value::as_str).unwrap_or("");
            reasons.push(reason.to_string());
            log(&format!("Claude search failed: {reason}"));
        }
    }

    if network {
        return json!({ "ok": false, "code": "search_network", "permanent": false, "reason": reasons.join(" | ") });
    }
    if gemini.is_none() && anthropic.is_none() && openrouter.is_none() {
        return json!({ "ok": false, "code": "search_no_key", "permanent": true, "reason": "no Gemini or Claude key" });
    }
    json!({ "ok": false, "code": "search_unavailable", "permanent": true, "reason": reasons.join(" | ") })
}

/// What to tell the model about a failed search.
pub fn failure_text(result: &Value) -> String {
    match result.get("code").and_then(Value::as_str) {
        Some("cloud_no_plan") => "Web search could not run: the Fonix Cloud plan is not active. Tell the user in one short line that web search needs an active plan (Fonix Cloud), and continue without it.".into(),
        Some("cloud_limit") => "Web search could not run: the Fonix Cloud usage limit is reached for now. Tell the user in one short line, and continue without the search.".into(),
        Some("cloud_signin") => "Web search could not run: the Fonix Cloud sign-in needs refreshing. Tell the user in one short line to sign in again from Settings.".into(),
        Some("search_no_key") => "Web search needs an API key. Tell the user in one short line to add their Gemini key (or Claude key) in New voice Settings, and continue without the search.".into(),
        Some("search_unavailable") => {
            let reason = result.get("reason").and_then(Value::as_str).unwrap_or("");
            let reason = short_text(reason, 400);
            format!(
                "Web search is not available on the user's own API keys right now. Details: {reason}. Tell the user in one short line: Google allows web search on Gemini keys with billing turned on (aistudio.google.com), and answer from what you already know if you can. Wait for the user before searching again."
            )
        }
        _ => "The web search did not go through this time (network). Try once more with a shorter query; if it fails again, tell the user in one short line.".into(),
    }
}
