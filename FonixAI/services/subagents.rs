// Port of FONIX-GEN1/Fonix/services/subagents.js.
// Subagent team: profile store on disk, run queue and bookkeeping, request
// building and provider reply parsing. The HTTP call is injected (`Fetcher`);
// without one, run() answers network_unavailable. execute_pending() plays the
// role of the JS fire-and-forget microtask.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Map, Value};

pub const PROVIDERS: [&str; 6] = ["gemini", "openrouter", "openai", "groq", "grok", "nvidia"];
pub const MAX_TASK_LENGTH: usize = 12000;
pub const MAX_CONCURRENT_RUNS: usize = 6;
pub const REQUEST_TIMEOUT_MS: u64 = 120_000;
pub const FINISHED_RUN_TTL_MS: i64 = 30 * 60 * 1000;
pub const FINISHED_RUN_MAX: usize = 100;
pub const MAX_ERROR_LENGTH: usize = 500;

const ACCENTS: [&str; 8] = ["#22d3ee", "#34d399", "#fbbf24", "#a78bfa", "#f472b6", "#60a5fa", "#fb923c", "#f87171"];

/// The six built-in agents, as the JS defaults them.
pub fn default_profiles() -> Value {
    json!([
        {
            "id": "planner", "name": "Atlas", "role": "Planner", "provider": "gemini",
            "model": "gemini-3.8-flash", "accent": "#22d3ee", "enabled": true,
            "systemPrompt": "You are Atlas, a planning subagent. Break goals into clear, ordered steps, surface dependencies and risks, and produce a concise actionable plan."
        },
        {
            "id": "researcher", "name": "Scout", "role": "Researcher", "provider": "gemini",
            "model": "gemini-3.5-flash-lite", "accent": "#34d399", "enabled": true,
            "systemPrompt": "You are Scout, a research subagent. Gather relevant facts, compare options, and report findings with clear evidence and caveats."
        },
        {
            "id": "coder", "name": "Forge", "role": "Coder", "provider": "openrouter",
            "model": "anthropic/claude-sonnet-4.5", "accent": "#fbbf24", "enabled": true,
            "systemPrompt": "You are Forge, a coding subagent. Write correct, minimal, maintainable code and explain important implementation choices briefly."
        },
        {
            "id": "reviewer", "name": "Sentinel", "role": "Reviewer", "provider": "openai",
            "model": "gpt-5.6-luna", "accent": "#a78bfa", "enabled": true,
            "systemPrompt": "You are Sentinel, a review subagent. Inspect work for bugs, regressions, missing edge cases, and security issues. Be direct and specific."
        },
        {
            "id": "writer", "name": "Echo", "role": "Writer", "provider": "groq",
            "model": "llama-3.3-70b-versatile", "accent": "#f472b6", "enabled": true,
            "systemPrompt": "You are Echo, a writing subagent. Produce clear, polished, user-ready text that matches the requested tone and purpose."
        },
        {
            "id": "analyst", "name": "Nova", "role": "Analyst", "provider": "grok",
            "model": "grok-4", "accent": "#60a5fa", "enabled": true,
            "systemPrompt": "You are Nova, an analysis subagent. Reason through data and tradeoffs, identify patterns, and give a grounded recommendation."
        }
    ])
}

fn make_id(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let hash = (nanos as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (count.wrapping_mul(0xbf58_476d_1ce4_e5b9)) ^ std::process::id() as u64;
    // shortcut: ids are time/counter derived, not crypto random like the JS.
    format!("{prefix}_{hash:016x}")
}

fn empty_object() -> &'static Map<String, Value> {
    static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(Map::new)
}

fn as_object(value: Option<&Value>) -> &Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map,
        _ => empty_object(),
    }
}

fn as_string(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// JS `Number(value)`.
fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Bool(false)) => 0.0,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let text = s.trim();
            if text.is_empty() { 0.0 } else { text.parse::<f64>().unwrap_or(f64::NAN) }
        }
        Some(_) => f64::NAN,
    }
}

fn number_or_zero(value: Option<&Value>) -> f64 {
    let n = js_number(value);
    if n.is_nan() { 0.0 } else { n }
}

/// JS numbers print as integers when they are whole; keep JSON the same.
fn json_count(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() <= i64::MAX as f64 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Redact key-like patterns and any literal key value.
pub fn safe_error_message(err: &Value, keys: &Value) -> String {
    let mut msg = match err {
        Value::Object(map) => map.get("message").and_then(Value::as_str).map(str::to_string),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
    .unwrap_or_else(|| match serde_json::to_string(err) {
        Ok(text) => text,
        Err(_) => String::new(),
    });
    if msg.is_empty() {
        msg = "Unknown error".to_string();
    }
    msg = redact_bearer(&msg);
    msg = redact_keywords(&msg);
    msg = redact_query_key(&msg);
    if let Value::Object(map) = keys {
        for value in map.values() {
            if let Value::String(secret) = value {
                if secret.trim().chars().count() >= 8 {
                    msg = msg.replace(secret.as_str(), "[REDACTED]");
                }
            }
        }
    }
    if msg.chars().count() > MAX_ERROR_LENGTH {
        msg = msg.chars().take(MAX_ERROR_LENGTH).collect::<String>() + "...";
    }
    msg
}

fn redact_bearer(text: &str) -> String {
    let lower = text.to_lowercase();
    // Byte offsets only line up when lowercasing kept the length.
    if lower.len() != text.len() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(at) = lower[from..].find("bearer") {
        let pos = from + at;
        out.push_str(&text[from..pos]);
        let after = &text[pos + 6..];
        let spaces = after.len() - after.trim_start_matches(|c: char| c.is_whitespace()).len();
        let token: String = after[spaces..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .collect();
        if spaces > 0 && !token.is_empty() {
            out.push_str("Bearer [REDACTED]");
            from = pos + 6 + spaces + token.len();
        } else {
            out.push_str(&text[pos..pos + 6]);
            from = pos + 6;
        }
    }
    out.push_str(&text[from..]);
    out
}

fn keyword_len(rest: &str) -> Option<usize> {
    for keyword in ["apikey", "api_key", "api-key", "key", "token", "authorization"] {
        if rest.len() >= keyword.len() && rest[..keyword.len()].eq_ignore_ascii_case(keyword) {
            return Some(keyword.len());
        }
    }
    None
}

fn is_key_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '=' | ':')
}

fn redact_keywords(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let Some(keyword) = keyword_len(&text[i..]) else {
            let ch = text[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        };
        let after_keyword = i + keyword;
        let rest = &text[after_keyword..];
        let separators = rest.chars().take_while(|c| is_key_separator(*c)).map(char::len_utf8).sum::<usize>();
        let token: String = rest[separators..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .collect();
        if separators > 0 && token.len() >= 12 {
            out.push_str(&text[i..after_keyword]);
            out.push_str("=[REDACTED]");
            i = after_keyword + separators + token.len();
        } else {
            out.push_str(&text[i..after_keyword]);
            i = after_keyword;
        }
    }
    out
}

fn redact_query_key(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap_or(' ');
        let rest = &text[i + ch.len_utf8()..];
        let starts = matches!(ch, '?' | '&') && rest.get(..4).map(|head| head.eq_ignore_ascii_case("key=")).unwrap_or(false);
        if starts {
            out.push_str("?key=[REDACTED]");
            let mut end = i + ch.len_utf8() + 4;
            while end < text.len() {
                let next = text[end..].chars().next().unwrap_or(' ');
                if next == '&' || next.is_whitespace() {
                    break;
                }
                end += next.len_utf8();
            }
            i = end;
            continue;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn normalize_usage(raw: &Value) -> Value {
    let usage = as_object(Some(raw));
    let prompt_raw = usage.get("promptTokens").filter(|v| js_truthy(v)).or_else(|| usage.get("prompt_tokens").filter(|v| js_truthy(v)));
    let completion_raw = usage
        .get("completionTokens")
        .filter(|v| js_truthy(v))
        .or_else(|| usage.get("completion_tokens").filter(|v| js_truthy(v)));
    let prompt = number_or_zero(prompt_raw);
    let completion = number_or_zero(completion_raw);
    let total = if usage.get("totalTokens").map(js_truthy).unwrap_or(false) {
        number_or_zero(usage.get("totalTokens"))
    } else if usage.get("total_tokens").map(js_truthy).unwrap_or(false) {
        number_or_zero(usage.get("total_tokens"))
    } else {
        prompt + completion
    };
    json!({
        "promptTokens": json_count(prompt.max(0.0).floor()),
        "completionTokens": json_count(completion.max(0.0).floor()),
        "totalTokens": json_count(total.max(0.0).floor()),
    })
}

pub fn default_stats() -> Value {
    json!({ "runs": 0, "completed": 0, "failed": 0, "tokens": 0, "costUsd": 0 })
}

fn stat_value(src: &Map<String, Value>, base: &Map<String, Value>, key: &str) -> f64 {
    let raw = src
        .get(key)
        .filter(|value| !value.is_null())
        .or_else(|| base.get(key).filter(|value| !value.is_null()));
    let n = number_or_zero(raw);
    n.max(0.0)
}

fn skills_from(value: Option<&Value>, trim: bool, limit: usize) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.as_str().map(|s| !s.trim().is_empty()).unwrap_or(false))
            .map(|item| {
                let text = item.as_str().unwrap_or("");
                json!(if trim { text.trim() } else { text })
            })
            .take(limit)
            .collect(),
        _ => Vec::new(),
    }
}

pub fn normalize_profile(input: &Value, defaults: &Value) -> Value {
    let src = as_object(Some(input));
    let base = as_object(Some(defaults));
    let id = {
        let from_src = as_string(src.get("id")).trim();
        if from_src.is_empty() { as_string(base.get("id")).trim().to_string() } else { from_src.to_string() }
    };
    let provider = match src.get("provider").and_then(Value::as_str) {
        Some(provider) if PROVIDERS.contains(&provider) => json!(provider),
        _ => base.get("provider").cloned().unwrap_or(Value::Null),
    };
    let model = {
        let from_src = as_string(src.get("model")).trim();
        if from_src.is_empty() { base.get("model").cloned().unwrap_or(Value::Null) } else { json!(from_src) }
    };
    let name = {
        let from_src = as_string(src.get("name")).trim();
        if from_src.is_empty() { base.get("name").cloned().unwrap_or(Value::Null) } else { json!(from_src) }
    };
    let role = {
        let from_src = as_string(src.get("role")).trim();
        if from_src.is_empty() { base.get("role").cloned().unwrap_or(Value::Null) } else { json!(from_src) }
    };
    let accent = {
        let from_src = as_string(src.get("accent")).trim();
        if from_src.is_empty() { base.get("accent").cloned().unwrap_or(Value::Null) } else { json!(from_src) }
    };
    let system_prompt = {
        let from_src = as_string(src.get("systemPrompt")).trim();
        if from_src.is_empty() { base.get("systemPrompt").cloned().unwrap_or(Value::Null) } else { json!(from_src) }
    };
    let skills = match src.get("skills") {
        Some(Value::Array(_)) => skills_from(src.get("skills"), true, 12),
        _ => skills_from(base.get("skills"), false, 12),
    };
    let enabled = match src.get("enabled") {
        Some(Value::Bool(value)) => *value,
        _ => base.get("enabled").map(js_truthy).unwrap_or(false),
    };
    let stats_src = as_object(src.get("stats"));
    let stats_base = as_object(base.get("stats"));
    json!({
        "id": id,
        "name": name,
        "role": role,
        "provider": provider,
        "model": model,
        "accent": accent,
        "enabled": enabled,
        "systemPrompt": system_prompt,
        "skills": skills,
        "stats": {
            "runs": json_count(stat_value(stats_src, stats_base, "runs")),
            "completed": json_count(stat_value(stats_src, stats_base, "completed")),
            "failed": json_count(stat_value(stats_src, stats_base, "failed")),
            "tokens": json_count(stat_value(stats_src, stats_base, "tokens")),
            "costUsd": json_count(stat_value(stats_src, stats_base, "costUsd")),
        },
    })
}

pub fn build_default_state(defaults: &Value) -> Value {
    let profiles: Vec<Value> = defaults
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|profile| {
                    let mut base = profile.clone();
                    base["stats"] = default_stats();
                    normalize_profile(profile, &base)
                })
                .collect()
        })
        .unwrap_or_default();
    json!({ "version": 1, "profiles": profiles })
}

pub fn load_state(file_path: &Path, log: Option<&dyn Fn(String)>, defaults: &Value) -> Value {
    let fallback_defaults = default_profiles();
    let base = if defaults.is_array() { defaults } else { &fallback_defaults };
    let fallback = || build_default_state(base);
    if !file_path.exists() {
        return fallback();
    }
    let raw = match fs::read_to_string(file_path) {
        Ok(raw) => raw,
        Err(err) => {
            if let Some(log) = log {
                log(format!("[subagents] failed to load state: {err}"));
            }
            return fallback();
        }
    };
    let parsed = match serde_json::from_str::<Value>(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            if let Some(log) = log {
                log(format!("[subagents] failed to load state: {err}"));
            }
            return fallback();
        }
    };
    let mut saved: Vec<(String, Value)> = Vec::new();
    if let Some(items) = parsed.get("profiles").and_then(Value::as_array) {
        for item in items {
            let id = as_string(item.get("id")).to_string();
            if id.is_empty() {
                continue;
            }
            if let Some(existing) = saved.iter_mut().find(|(key, _)| *key == id) {
                existing.1 = item.clone();
            } else {
                saved.push((id, item.clone()));
            }
        }
    }
    let mut profiles = Vec::new();
    if let Some(items) = base.as_array() {
        for def in items {
            let def_id = as_string(def.get("id"));
            let found = saved.iter().position(|(key, _)| key == def_id);
            let source = match found {
                Some(index) => saved.remove(index).1,
                None => def.clone(),
            };
            let mut base_profile = def.clone();
            base_profile["stats"] = default_stats();
            profiles.push(normalize_profile(&source, &base_profile));
        }
    }
    for (id, saved_profile) in saved {
        let base_profile = json!({
            "id": id,
            "name": "Agent",
            "role": "Assistant",
            "provider": "gemini",
            "model": "",
            "accent": "#22d3ee",
            "enabled": true,
            "systemPrompt": "You are a helpful subagent.",
            "stats": default_stats(),
        });
        profiles.push(normalize_profile(&saved_profile, &base_profile));
    }
    json!({ "version": 1, "profiles": profiles })
}

pub fn atomic_write_json(file_path: &Path, value: &Value) -> Result<(), String> {
    if let Some(dir) = file_path.parent() {
        fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    }
    let tmp = PathBuf::from(format!(
        "{}.{}.{}.tmp",
        file_path.to_string_lossy(),
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
    ));
    let text = serde_json::to_string_pretty(value).map_err(|err| err.to_string())?;
    fs::write(&tmp, text).map_err(|err| err.to_string())?;
    fs::rename(&tmp, file_path).map_err(|err| err.to_string())
}

pub fn provider_endpoint(provider: &str, model: &str, api_key: &str) -> Result<String, String> {
    match provider {
        "gemini" => Ok(format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
            encode_uri_component(model),
            encode_uri_component(api_key)
        )),
        "openrouter" => Ok("https://openrouter.ai/api/v1/chat/completions".to_string()),
        "openai" => Ok("https://api.openai.com/v1/chat/completions".to_string()),
        "groq" => Ok("https://api.groq.com/openai/v1/chat/completions".to_string()),
        "grok" => Ok("https://api.x.ai/v1/chat/completions".to_string()),
        "nvidia" => Ok("https://integrate.api.nvidia.com/v1/chat/completions".to_string()),
        _ => Err(format!("unsupported_provider:{provider}")),
    }
}

/// The request for one run: URL, headers and the provider body.
pub fn build_request(profile: &Value, task: &str, api_key: &str) -> Result<Value, String> {
    let provider = profile.get("provider").and_then(Value::as_str).unwrap_or("");
    let model = profile.get("model").and_then(Value::as_str).unwrap_or("");
    let skills: Vec<String> = profile
        .get("skills")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let skill_line = if skills.is_empty() {
        String::new()
    } else {
        format!("Your skills: {}. Use them when they fit the task.", skills.join(", "))
    };
    let system_prompt = profile.get("systemPrompt").and_then(Value::as_str).unwrap_or("");
    let system_prompt = {
        let parts: Vec<&str> = [system_prompt, skill_line.as_str()].into_iter().filter(|part| !part.is_empty()).collect();
        parts.join("\n\n")
    };
    let url = provider_endpoint(provider, model, api_key)?;
    let mut headers = Map::new();
    headers.insert("Content-Type".to_string(), json!("application/json"));
    let body;
    if provider == "gemini" {
        body = json!({
            "systemInstruction": { "parts": [{ "text": system_prompt }] },
            "contents": [{ "role": "user", "parts": [{ "text": task }] }],
            "generationConfig": { "temperature": 0.4, "maxOutputTokens": 2048 },
        });
    } else {
        headers.insert("Authorization".to_string(), json!(format!("Bearer {api_key}")));
        if provider == "openrouter" {
            headers.insert("HTTP-Referer".to_string(), json!("https://fonix.ai"));
            headers.insert("X-Title".to_string(), json!("Fonix"));
        }
        if provider == "nvidia" {
            headers.insert("Accept".to_string(), json!("application/json"));
        }
        body = json!({
            "model": model,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": task },
            ],
            "temperature": 0.4,
            "max_tokens": 2048,
        });
    }
    Ok(json!({ "url": url, "headers": Value::Object(headers), "body": body }))
}

pub fn extract_gemini_text(data: &Value) -> Value {
    let candidates = data.get("candidates").and_then(Value::as_array);
    let first = candidates.and_then(|items| items.first()).and_then(|item| item.get("content"));
    let parts = first.and_then(|content| content.get("parts")).and_then(Value::as_array);
    let text = parts
        .map(|items| {
            items
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    let usage = as_object(data.get("usageMetadata"));
    json!({
        "text": text,
        "usage": {
            "promptTokens": json_count(number_or_zero(usage.get("promptTokenCount"))),
            "completionTokens": json_count(number_or_zero(usage.get("candidatesTokenCount"))),
            "totalTokens": json_count(number_or_zero(usage.get("totalTokenCount"))),
        },
    })
}

pub fn extract_chat_text(data: &Value) -> Value {
    let choices = data.get("choices").and_then(Value::as_array);
    let message = choices.and_then(|items| items.first()).and_then(|choice| choice.get("message"));
    let text = match message.and_then(|message| message.get("content")) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|part| match part {
                Value::String(text) => text.clone(),
                other => other.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    };
    let usage = as_object(data.get("usage"));
    json!({
        "text": text,
        "usage": {
            "promptTokens": json_count(number_or_zero(usage.get("prompt_tokens"))),
            "completionTokens": json_count(number_or_zero(usage.get("completion_tokens"))),
            "totalTokens": json_count(number_or_zero(usage.get("total_tokens"))),
        },
    })
}

// ── manager ───────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct FetchReply {
    pub ok: bool,
    pub status: u16,
    pub body: String,
}

/// The HTTP transport, injected so the manager stays testable without a client.
pub type Fetcher = Box<dyn Fn(&str, &Value, &Value) -> Result<FetchReply, String> + Send + Sync>;

pub struct SubagentManagerOptions {
    pub data_dir: PathBuf,
    pub get_keys: Box<dyn Fn() -> Value + Send + Sync>,
    pub emit: Box<dyn Fn(Value) + Send + Sync>,
    pub log: Box<dyn Fn(String) + Send + Sync>,
    pub fetcher: Option<Fetcher>,
    pub now: Box<dyn Fn() -> i64 + Send + Sync>,
    pub default_profiles: Option<Value>,
}

impl SubagentManagerOptions {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            get_keys: Box::new(|| json!({})),
            emit: Box::new(|_| {}),
            log: Box::new(|_| {}),
            fetcher: None,
            now: Box::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0)
            }),
            default_profiles: None,
        }
    }
}

struct ActiveRun {
    run: Value,
    agent_id: String,
    cancelled: bool,
}

pub struct SubagentManager {
    state_path: PathBuf,
    state: Value,
    get_keys: Box<dyn Fn() -> Value + Send + Sync>,
    emit: Box<dyn Fn(Value) + Send + Sync>,
    log: Box<dyn Fn(String) + Send + Sync>,
    fetcher: Option<Fetcher>,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
    active_runs: HashMap<String, ActiveRun>,
    active_order: Vec<String>,
    runs_by_id: HashMap<String, Value>,
    runs_order: Vec<String>,
    active_by_agent: HashMap<String, String>,
}

pub fn create_subagent_manager(options: SubagentManagerOptions) -> Result<SubagentManager, String> {
    if options.data_dir.as_os_str().is_empty() {
        return Err("dataDir is required".to_string());
    }
    let state_path = options.data_dir.join("subagents.json");
    let defaults = options.default_profiles.clone().unwrap_or_else(default_profiles);
    let state = load_state(&state_path, Some(&*options.log), &defaults);
    Ok(SubagentManager {
        state_path,
        state,
        get_keys: options.get_keys,
        emit: options.emit,
        log: options.log,
        fetcher: options.fetcher,
        now: options.now,
        active_runs: HashMap::new(),
        active_order: Vec::new(),
        runs_by_id: HashMap::new(),
        runs_order: Vec::new(),
        active_by_agent: HashMap::new(),
    })
}

impl SubagentManager {
    fn now(&self) -> i64 {
        (self.now)()
    }

    fn profiles(&self) -> &Vec<Value> {
        static EMPTY: Vec<Value> = Vec::new();
        self.state.get("profiles").and_then(Value::as_array).unwrap_or(&EMPTY)
    }

    fn profiles_mut(&mut self) -> &mut Vec<Value> {
        if !self.state.get("profiles").map(Value::is_array).unwrap_or(false) {
            self.state["profiles"] = json!([]);
        }
        self.state.get_mut("profiles").and_then(Value::as_array_mut).expect("profiles array")
    }

    fn profile_index(&self, agent_id: &str) -> Option<usize> {
        self.profiles().iter().position(|profile| profile.get("id").and_then(Value::as_str) == Some(agent_id))
    }

    fn persist(&self) {
        let profiles: Vec<Value> = self.profiles().iter().map(|profile| normalize_profile(profile, profile)).collect();
        let doc = json!({ "version": 1, "profiles": profiles });
        if let Err(err) = atomic_write_json(&self.state_path, &doc) {
            (self.log)(format!("[subagents] persist failed: {err}"));
        }
    }

    fn keys_value(&self) -> Value {
        (self.get_keys)()
    }

    fn keys_snapshot(&self) -> Value {
        let keys_value = self.keys_value();
        let keys = as_object(Some(&keys_value));
        let mut out = Map::new();
        for provider in PROVIDERS {
            let value = keys.get(provider);
            let flag = match value {
                Some(Value::String(text)) => !text.trim().is_empty(),
                Some(other) => js_truthy(other),
                None => false,
            };
            out.insert(provider.to_string(), json!(flag));
        }
        Value::Object(out)
    }

    fn key_for_provider(&self, provider: &str) -> String {
        let keys = self.keys_value();
        let value = keys.get(provider);
        match value {
            Some(Value::String(text)) => text.trim().to_string(),
            Some(other) if js_truthy(other) => js_string(other),
            _ => String::new(),
        }
    }

    fn remove_run(&mut self, id: &str) {
        self.runs_by_id.remove(id);
        self.runs_order.retain(|key| key != id);
    }

    fn prune_finished_runs(&mut self) {
        let cutoff = self.now() - FINISHED_RUN_TTL_MS;
        let stale: Vec<String> = self
            .runs_by_id
            .iter()
            .filter(|(id, _)| !self.active_runs.contains_key(*id))
            .filter(|(_, run)| {
                let updated = number_or_zero(run.get("updatedAt"));
                updated < cutoff as f64
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            self.remove_run(&id);
        }
        let finished: Vec<String> = self
            .runs_order
            .iter()
            .filter(|id| !self.active_runs.contains_key(*id))
            .cloned()
            .collect();
        if finished.len() > FINISHED_RUN_MAX {
            for id in &finished[..finished.len() - FINISHED_RUN_MAX] {
                self.remove_run(id);
            }
        }
    }

    fn remember_run(&mut self, run: &Value) {
        let id = run.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        self.runs_by_id.insert(id.clone(), run.clone());
        if !self.runs_order.contains(&id) {
            self.runs_order.push(id);
        }
        self.prune_finished_runs();
    }

    fn push_message(&mut self, run_id: &str, text: &str) {
        let at = self.now();
        let update = |run: &mut Value| {
            if let Some(messages) = run.get_mut("messages").and_then(Value::as_array_mut) {
                messages.push(json!({ "at": at, "text": text }));
            }
            run["updatedAt"] = json!(at);
        };
        if let Some(run) = self.runs_by_id.get_mut(run_id) {
            update(run);
        }
        if let Some(entry) = self.active_runs.get_mut(run_id) {
            update(&mut entry.run);
        }
    }

    fn emit_event(&self, event: Value) {
        (self.emit)(event);
    }

    fn finalize_run(&mut self, run_id: &str, status: &str, patch: Value) {
        let Some(mut entry) = self.active_runs.remove(run_id) else { return };
        self.active_order.retain(|id| id != run_id);
        if let Value::Object(run) = &mut entry.run {
            if let Value::Object(patch) = &patch {
                for (key, value) in patch {
                    run.insert(key.clone(), value.clone());
                }
            }
        }
        entry.run["status"] = json!(status);
        entry.run["updatedAt"] = json!(self.now());
        if self.active_by_agent.get(&entry.agent_id).map(|id| id == run_id).unwrap_or(false) {
            self.active_by_agent.remove(&entry.agent_id);
        }
        self.runs_by_id.insert(run_id.to_string(), entry.run);
        self.prune_finished_runs();
    }

    fn bump_stats(&mut self, agent_id: &str, completed: bool, tokens: f64) {
        let Some(index) = self.profile_index(agent_id) else { return };
        let profiles = self.profiles_mut();
        let profile = &mut profiles[index];
        if let Some(Value::Object(stats)) = profile.get_mut("stats") {
            let runs = number_or_zero(stats.get("runs")) + 1.0;
            stats.insert("runs".to_string(), json_count(runs));
            if completed {
                let done = number_or_zero(stats.get("completed")) + 1.0;
                stats.insert("completed".to_string(), json_count(done));
                let total = number_or_zero(stats.get("tokens")) + tokens;
                stats.insert("tokens".to_string(), json_count(total));
            } else {
                let failed = number_or_zero(stats.get("failed")) + 1.0;
                stats.insert("failed".to_string(), json_count(failed));
            }
        }
    }

    fn execute_run(&mut self, run_id: &str) {
        let Some(entry) = self.active_runs.get(run_id) else { return };
        let agent_id = entry.agent_id.clone();
        if entry.cancelled {
            self.push_message(run_id, "Cancelled");
            self.finalize_run(run_id, "cancelled", json!({ "error": Value::Null }));
            let run = self.result_value(run_id);
            self.emit_event(json!({ "type": "subagent:cancelled", "run": run }));
            return;
        }
        let Some(index) = self.profile_index(&agent_id) else { return };
        let profile = self.profiles()[index].clone();
        let task = self.active_runs[run_id].run.get("task").and_then(Value::as_str).unwrap_or("").to_string();
        let provider = profile.get("provider").and_then(Value::as_str).unwrap_or("").to_string();
        let api_key = self.key_for_provider(&provider);

        self.push_message(run_id, "Request started");
        let run = self.result_value(run_id);
        self.emit_event(json!({ "type": "subagent:progress", "run": run }));

        let request = build_request(&profile, &task, &api_key);
        let fetched: Result<FetchReply, String> = match request {
            Err(err) => Err(err),
            Ok(request) => match &self.fetcher {
                None => Err("fetch is not available".to_string()),
                Some(fetcher) => {
                    let url = request["url"].as_str().unwrap_or("");
                    fetcher(url, &request["headers"], &request["body"])
                }
            },
        };
        let outcome: Result<Value, String> = match fetched {
            Err(err) => Err(err),
            Ok(reply) if !reply.ok => {
                let snippet = if reply.body.chars().count() > 500 {
                    reply.body.chars().take(500).collect::<String>() + "..."
                } else {
                    reply.body.clone()
                };
                Err(format!("{provider}_http_{}: {snippet}", reply.status))
            }
            Ok(reply) => match serde_json::from_str::<Value>(&reply.body) {
                Ok(data) => {
                    let parsed = if provider == "gemini" { extract_gemini_text(&data) } else { extract_chat_text(&data) };
                    let text = parsed.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let final_text = if text.is_empty() { "No text returned.".to_string() } else { text };
                    let usage = normalize_usage(parsed.get("usage").unwrap_or(&Value::Null));
                    self.bump_stats(&agent_id, true, number_or_zero(usage.get("totalTokens")));
                    self.push_message(run_id, "Response received");
                    self.finalize_run(
                        run_id,
                        "completed",
                        json!({ "finalText": final_text, "error": Value::Null, "usage": usage }),
                    );
                    self.persist();
                    let run = self.result_value(run_id);
                    self.emit_event(json!({ "type": "subagent:progress", "run": run }));
                    let run = self.result_value(run_id);
                    self.emit_event(json!({ "type": "subagent:completed", "run": run }));
                    return;
                }
                Err(err) => Err(format!("invalid response: {err}")),
            },
        };
        if let Err(err) = outcome {
            let cancelled = self.active_runs.get(run_id).map(|entry| entry.cancelled).unwrap_or(false);
            if cancelled {
                self.push_message(run_id, "Cancelled");
                self.finalize_run(run_id, "cancelled", json!({ "error": Value::Null }));
                let run = self.result_value(run_id);
                self.emit_event(json!({ "type": "subagent:cancelled", "run": run }));
                return;
            }
            let is_timeout = err == "timeout";
            let mut keys_map = Map::new();
            keys_map.insert(provider.clone(), json!(api_key));
            let keys = Value::Object(keys_map);
            let message = if is_timeout {
                "Request timed out after 120 seconds.".to_string()
            } else {
                safe_error_message(&json!(err), &keys)
            };
            self.bump_stats(&agent_id, false, 0.0);
            self.push_message(run_id, &format!("Failed: {message}"));
            self.finalize_run(run_id, "failed", json!({ "error": message }));
            self.persist();
            let run = self.result_value(run_id);
            self.emit_event(json!({ "type": "subagent:failed", "run": run }));
        }
    }

    fn result_value(&self, run_id: &str) -> Value {
        self.runs_by_id.get(run_id).cloned().unwrap_or(Value::Null)
    }

    /// The JS `run()` returns immediately and works in the background; here the
    /// caller drains the queue with execute_pending().
    pub fn run(&mut self, input: &Value) -> Value {
        let payload = as_object(Some(input));
        let agent_id = as_string(payload.get("agentId")).trim().to_string();
        let Some(index) = self.profile_index(&agent_id) else {
            return json!({ "ok": false, "error": "unknown_agent" });
        };
        let profile = self.profiles()[index].clone();
        if !profile.get("enabled").map(js_truthy).unwrap_or(false) {
            return json!({ "ok": false, "error": "agent_disabled" });
        }
        let task = as_string(payload.get("task")).trim().to_string();
        if task.is_empty() {
            return json!({ "ok": false, "error": "task_required" });
        }
        if task.chars().count() > MAX_TASK_LENGTH {
            return json!({ "ok": false, "error": "task_too_long" });
        }
        if self.active_by_agent.contains_key(&agent_id) {
            return json!({ "ok": false, "error": "agent_busy" });
        }
        if self.active_runs.len() >= MAX_CONCURRENT_RUNS {
            return json!({ "ok": false, "error": "too_many_runs" });
        }
        let provider = profile.get("provider").and_then(Value::as_str).unwrap_or("");
        let api_key = self.key_for_provider(provider);
        if api_key.is_empty() {
            return json!({ "ok": false, "error": format!("missing_key:{provider}") });
        }
        if self.fetcher.is_none() {
            // shortcut: no HTTP client in this crate, upgrade by passing a Fetcher.
            return json!({ "ok": false, "error": "network_unavailable" });
        }
        let now = self.now();
        let run = json!({
            "id": make_id("run"),
            "agentId": profile.get("id").cloned().unwrap_or(Value::Null),
            "agentName": profile.get("name").cloned().unwrap_or(Value::Null),
            "task": task,
            "status": "running",
            "startedAt": now,
            "updatedAt": now,
            "messages": [],
            "finalText": Value::Null,
            "error": Value::Null,
            "usage": { "promptTokens": 0, "completionTokens": 0, "totalTokens": 0 },
        });
        let run_id = run.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        self.active_runs.insert(run_id.clone(), ActiveRun { run: run.clone(), agent_id: agent_id.clone(), cancelled: false });
        self.active_order.push(run_id.clone());
        self.active_by_agent.insert(agent_id, run_id);
        self.remember_run(&run);
        self.emit_event(json!({ "type": "subagent:started", "run": run.clone() }));
        json!({ "ok": true, "run": run })
    }

    /// Runs every queued subagent request, one after the other.
    pub fn execute_pending(&mut self) {
        let ids: Vec<String> = self.active_order.clone();
        for id in ids {
            if self.active_runs.contains_key(&id) {
                self.execute_run(&id);
            }
        }
    }

    pub fn cancel(&mut self, run_id: &str) -> bool {
        let id = run_id.trim();
        match self.active_runs.get_mut(id) {
            Some(entry) => {
                entry.cancelled = true;
                true
            }
            None => false,
        }
    }

    pub fn result(&mut self, run_id: &str) -> Value {
        let id = run_id.trim();
        if id.is_empty() {
            return Value::Null;
        }
        self.prune_finished_runs();
        self.runs_by_id.get(id).cloned().unwrap_or(Value::Null)
    }

    pub fn get_run(&mut self, run_id: &str) -> Value {
        self.result(run_id)
    }

    pub fn list(&mut self) -> Value {
        self.prune_finished_runs();
        let profiles: Vec<Value> = self.profiles().clone();
        let runs: Vec<Value> = self
            .active_order
            .iter()
            .filter_map(|id| self.active_runs.get(id).map(|entry| entry.run.clone()))
            .collect();
        json!({ "profiles": profiles, "runs": runs, "keys": self.keys_snapshot() })
    }

    pub fn update_profile(&mut self, agent_id: &str, patch: &Value) -> Value {
        let Some(index) = self.profile_index(agent_id.trim()) else {
            return Value::Null;
        };
        let src = as_object(Some(patch));
        {
            let profiles = self.profiles_mut();
            let profile = &mut profiles[index];
            if src.contains_key("name") {
                let name = as_string(src.get("name")).trim();
                if !name.is_empty() {
                    profile["name"] = json!(name);
                }
            }
            if src.contains_key("model") {
                let model = as_string(src.get("model")).trim();
                if !model.is_empty() {
                    profile["model"] = json!(model);
                }
            }
            if src.contains_key("provider") {
                let provider = as_string(src.get("provider")).trim();
                if PROVIDERS.contains(&provider) {
                    profile["provider"] = json!(provider);
                }
            }
            if src.contains_key("systemPrompt") {
                let prompt = as_string(src.get("systemPrompt")).trim();
                if !prompt.is_empty() {
                    profile["systemPrompt"] = json!(prompt);
                }
            }
            if src.contains_key("role") {
                let role = as_string(src.get("role")).trim();
                if !role.is_empty() {
                    profile["role"] = json!(role);
                }
            }
            if src.contains_key("skills") {
                profile["skills"] = json!(skills_from(src.get("skills"), true, 12));
            }
            if src.contains_key("enabled") {
                profile["enabled"] = json!(src.get("enabled").map(js_truthy).unwrap_or(false));
            }
        }
        self.persist();
        let next = self.profiles()[index].clone();
        self.emit_event(json!({ "type": "subagent:profile", "profile": next.clone() }));
        next
    }

    pub fn create_profile(&mut self, patch: &Value) -> Result<Value, String> {
        let src = as_object(Some(patch));
        let name = as_string(src.get("name")).trim().to_string();
        if name.is_empty() {
            return Err("name_required".to_string());
        }
        let provider = as_string(src.get("provider")).trim().to_string();
        if !PROVIDERS.contains(&provider.as_str()) {
            return Err("unknown_provider".to_string());
        }
        let model = as_string(src.get("model")).trim().to_string();
        if model.is_empty() {
            return Err("model_required".to_string());
        }
        let role: String = {
            let role = as_string(src.get("role")).trim();
            let role = if role.is_empty() { "Assistant" } else { role };
            role.chars().take(40).collect()
        };
        let purpose: String = {
            let prompt = as_string(src.get("systemPrompt")).trim();
            let purpose = if prompt.is_empty() { as_string(src.get("purpose")).trim() } else { prompt };
            purpose.chars().take(4000).collect()
        };
        let skills = skills_from(src.get("skills"), true, 12);
        let id = make_id("agent");
        let accent = {
            let accent = as_string(src.get("accent")).trim();
            if accent.is_empty() { ACCENTS[self.profiles().len() % ACCENTS.len()] } else { accent }
        };
        let role_lower = role.to_lowercase();
        let system_prompt = if purpose.is_empty() {
            format!("You are {name}, a {role_lower} subagent. Help the user with {role_lower} work.")
        } else {
            purpose
        };
        let input = json!({
            "id": id, "name": name, "provider": provider, "model": model, "role": role,
            "accent": accent, "skills": skills, "enabled": true, "systemPrompt": system_prompt,
        });
        let base = json!({
            "id": id, "name": name, "provider": provider, "model": model, "role": role,
            "accent": accent, "skills": skills, "enabled": true, "systemPrompt": "", "stats": default_stats(),
        });
        let profile = normalize_profile(&input, &base);
        self.profiles_mut().push(profile);
        self.persist();
        let next = self.profiles().last().cloned().unwrap_or(Value::Null);
        self.emit_event(json!({ "type": "subagent:profile", "profile": next.clone() }));
        Ok(next)
    }

    pub fn delete_profile(&mut self, agent_id: &str) -> Value {
        let id = agent_id.trim();
        let Some(index) = self.profile_index(id) else {
            return Value::Null;
        };
        let removed = self.profiles_mut().remove(index);
        self.persist();
        self.emit_event(json!({ "type": "subagent:removed", "agentId": id }));
        removed
    }

    pub fn stop_all(&mut self) {
        for entry in self.active_runs.values_mut() {
            entry.cancelled = true;
        }
    }

    pub fn shutdown(&mut self) {
        self.stop_all();
        self.active_runs.clear();
        self.active_order.clear();
        self.active_by_agent.clear();
    }
}

fn js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fonix-subagents-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn gemini_ok() -> FetchReply {
        FetchReply {
            ok: true,
            status: 200,
            body: serde_json::to_string(&json!({
                "candidates": [{ "content": { "parts": [{ "text": "hello" }] } }],
                "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 2, "totalTokenCount": 7 },
            }))
            .unwrap(),
        }
    }

    struct Fixture {
        manager: SubagentManager,
        emitted: Rc<RefCell<Vec<Value>>>,
    }

    fn make_manager(data_dir: &Path, keys: Value, fetcher: Option<Fetcher>) -> Fixture {
        let emitted = Rc::new(RefCell::new(Vec::new()));
        let sink = emitted.clone();
        let manager = create_subagent_manager(SubagentManagerOptions {
            data_dir: data_dir.to_path_buf(),
            get_keys: Box::new(move || keys.clone()),
            emit: Box::new(move |event| sink.borrow_mut().push(event)),
            log: Box::new(|_| {}),
            fetcher,
            now: Box::new(|| 1_700_000_000_000),
            default_profiles: None,
        })
        .unwrap();
        Fixture { manager, emitted }
    }

    fn default_fetcher() -> Option<Fetcher> {
        Some(Box::new(|_url, _headers, _body| Ok(gemini_ok())))
    }

    #[test]
    fn list_returns_the_six_default_profiles_and_key_flags() {
        let dir = temp_dir("list");
        let mut fixture = make_manager(&dir, json!({ "gemini": "test-gemini-key-1234567890", "groq": "   " }), None);
        let snapshot = fixture.manager.list();
        assert_eq!(snapshot["profiles"].as_array().unwrap().len(), 6);
        let ids: Vec<&str> = snapshot["profiles"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap_or("")).collect();
        assert_eq!(ids, vec!["planner", "researcher", "coder", "reviewer", "writer", "analyst"]);
        assert_eq!(snapshot["keys"]["gemini"], true);
        assert_eq!(snapshot["keys"]["groq"], false);
        assert_eq!(snapshot["keys"]["nvidia"], false);
        assert_eq!(snapshot["runs"], json!([]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_rejects_unknown_agent_empty_task_and_missing_key() {
        let dir = temp_dir("reject");
        let mut fixture = make_manager(&dir, json!({}), None);
        assert_eq!(fixture.manager.run(&json!({ "agentId": "nobody", "task": "x" })), json!({ "ok": false, "error": "unknown_agent" }));
        assert_eq!(fixture.manager.run(&json!({ "agentId": "planner", "task": "   " })), json!({ "ok": false, "error": "task_required" }));
        assert_eq!(fixture.manager.run(&json!({ "agentId": "planner", "task": "x" })), json!({ "ok": false, "error": "missing_key:gemini" }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_rejects_tasks_longer_than_the_limit() {
        let dir = temp_dir("long");
        let mut fixture = make_manager(&dir, json!({ "gemini": "test-gemini-key-1234567890" }), default_fetcher());
        let task = "a".repeat(12001);
        assert_eq!(fixture.manager.run(&json!({ "agentId": "planner", "task": task })), json!({ "ok": false, "error": "task_too_long" }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_successful_gemini_run_stores_text_usage_stats_and_events() {
        let dir = temp_dir("success");
        let mut fixture = make_manager(&dir, json!({ "gemini": "test-gemini-key-1234567890" }), default_fetcher());
        let started = fixture.manager.run(&json!({ "agentId": "planner", "task": "say hello" }));
        assert_eq!(started["ok"], true);
        assert_eq!(started["run"]["status"], "running");
        let run_id = started["run"]["id"].as_str().unwrap().to_string();
        fixture.manager.execute_pending();
        let run = fixture.manager.result(&run_id);
        assert_eq!(run["status"], "completed");
        assert_eq!(run["finalText"], "hello");
        assert_eq!(run["usage"], json!({ "promptTokens": 5, "completionTokens": 2, "totalTokens": 7 }));
        let snapshot = fixture.manager.list();
        let planner = snapshot["profiles"].as_array().unwrap().iter().find(|p| p["id"] == "planner").unwrap();
        assert_eq!(planner["stats"]["runs"], 1);
        assert_eq!(planner["stats"]["completed"], 1);
        assert_eq!(planner["stats"]["tokens"], 7);
        assert!(fixture.emitted.borrow().iter().any(|event| event["type"] == "subagent:started"));
        assert!(fixture.emitted.borrow().iter().any(|event| event["type"] == "subagent:completed"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_run_for_the_same_agent_is_refused_while_busy() {
        let dir = temp_dir("busy");
        let mut fixture = make_manager(&dir, json!({ "gemini": "test-gemini-key-1234567890" }), default_fetcher());
        let first = fixture.manager.run(&json!({ "agentId": "planner", "task": "one" }));
        assert_eq!(first["ok"], true);
        assert_eq!(fixture.manager.run(&json!({ "agentId": "planner", "task": "two" })), json!({ "ok": false, "error": "agent_busy" }));
        assert!(fixture.manager.cancel(first["run"]["id"].as_str().unwrap()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_errors_surface_the_provider_status_and_redact_the_key() {
        let dir = temp_dir("http");
        let api_key = "test-gemini-key-1234567890";
        let body = format!("quota exceeded for key={api_key}");
        let fetcher: Fetcher = Box::new(move |_url, _headers, _body| Ok(FetchReply { ok: false, status: 429, body: body.clone() }));
        let mut fixture = make_manager(&dir, json!({ "gemini": api_key }), Some(fetcher));
        let started = fixture.manager.run(&json!({ "agentId": "planner", "task": "go" }));
        let run_id = started["run"]["id"].as_str().unwrap().to_string();
        fixture.manager.execute_pending();
        let run = fixture.manager.result(&run_id);
        assert_eq!(run["status"], "failed");
        let error = run["error"].as_str().unwrap_or("");
        assert!(error.contains("gemini_http_429"), "{error}");
        assert!(!error.contains(api_key), "api key must be redacted: {error}");
        let snapshot = fixture.manager.list();
        let planner = snapshot["profiles"].as_array().unwrap().iter().find(|p| p["id"] == "planner").unwrap();
        assert_eq!(planner["stats"]["failed"], 1);
        assert!(fixture.emitted.borrow().iter().any(|event| event["type"] == "subagent:failed"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_aborts_a_queued_request_as_cancelled() {
        let dir = temp_dir("cancel");
        let mut fixture = make_manager(&dir, json!({ "gemini": "test-gemini-key-1234567890" }), default_fetcher());
        let started = fixture.manager.run(&json!({ "agentId": "planner", "task": "long job" }));
        let run_id = started["run"]["id"].as_str().unwrap().to_string();
        assert_eq!(fixture.manager.cancel(&run_id), true);
        fixture.manager.execute_pending();
        let run = fixture.manager.result(&run_id);
        assert_eq!(run["status"], "cancelled");
        assert_eq!(fixture.manager.cancel("run_nope"), false);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_profile_persists_edits_for_the_next_manager() {
        let dir = temp_dir("update");
        let mut fixture = make_manager(&dir, json!({ "gemini": "test-gemini-key-1234567890" }), None);
        let updated = fixture.manager.update_profile("planner", &json!({ "name": "Planner X", "enabled": false, "provider": "openai" }));
        assert_eq!(updated["name"], "Planner X");
        assert_eq!(updated["enabled"], false);
        assert_eq!(updated["provider"], "openai");
        assert!(fixture.emitted.borrow().iter().any(|event| event["type"] == "subagent:profile"));
        assert_eq!(fixture.manager.update_profile("nobody", &json!({ "name": "x" })), Value::Null);

        let mut reloaded = make_manager(&dir, json!({}), None);
        let snapshot = reloaded.manager.list();
        let planner = snapshot["profiles"].as_array().unwrap().iter().find(|p| p["id"] == "planner").unwrap();
        assert_eq!(planner["name"], "Planner X");
        assert_eq!(planner["enabled"], false);
        assert_eq!(planner["provider"], "openai");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_profile_and_delete_profile_manage_the_team() {
        let dir = temp_dir("team");
        let mut fixture = make_manager(&dir, json!({}), None);
        let before = fixture.manager.list()["profiles"].as_array().unwrap().len();
        let created = fixture
            .manager
            .create_profile(&json!({
                "name": "Nova 2",
                "provider": "nvidia",
                "model": "meta/llama-3.3-70b-instruct",
                "role": "Researcher",
                "purpose": "Find facts and cite them.",
            }))
            .unwrap();
        assert!(created["id"].as_str().unwrap().starts_with("agent_"));
        assert_eq!(created["provider"], "nvidia");
        assert_eq!(created["role"], "Researcher");
        assert_eq!(fixture.manager.list()["profiles"].as_array().unwrap().len(), before + 1);
        let created_id = created["id"].as_str().unwrap().to_string();
        assert!(fixture
            .emitted
            .borrow()
            .iter()
            .any(|event| event["type"] == "subagent:profile" && event["profile"]["id"] == created_id.as_str()));
        let removed = fixture.manager.delete_profile(&created_id);
        assert_eq!(removed["id"], created_id.as_str());
        assert_eq!(fixture.manager.list()["profiles"].as_array().unwrap().len(), before);
        assert_eq!(fixture.manager.delete_profile("nobody"), Value::Null);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn result_is_null_for_unknown_ids_and_survives_completion() {
        let dir = temp_dir("result");
        let mut fixture = make_manager(&dir, json!({ "gemini": "test-gemini-key-1234567890" }), default_fetcher());
        assert_eq!(fixture.manager.result("run_missing"), Value::Null);
        let started = fixture.manager.run(&json!({ "agentId": "researcher", "task": "look" }));
        let run_id = started["run"]["id"].as_str().unwrap().to_string();
        fixture.manager.execute_pending();
        assert_eq!(fixture.manager.get_run(&run_id)["status"], "completed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn request_building_and_reply_parsing_match_providers() {
        let profile = json!({
            "provider": "gemini", "model": "gemini 3.8", "systemPrompt": "Be brief.",
            "skills": ["search", "write"],
        });
        let request = build_request(&profile, "hello", "k e y").unwrap();
        assert!(request["url"].as_str().unwrap().contains("gemini%203.8"));
        assert!(request["url"].as_str().unwrap().contains("key=k%20e%20y"));
        assert_eq!(request["body"]["generationConfig"]["maxOutputTokens"], 2048);
        assert_eq!(request["body"]["systemInstruction"]["parts"][0]["text"], "Be brief.\n\nYour skills: search, write. Use them when they fit the task.");

        let openai = build_request(&json!({ "provider": "openai", "model": "gpt", "systemPrompt": "s" }), "t", "secret").unwrap();
        assert_eq!(openai["headers"]["Authorization"], "Bearer secret");
        assert_eq!(openai["body"]["max_tokens"], 2048);

        assert!(provider_endpoint("nope", "m", "k").is_err());
        let parsed = extract_gemini_text(&json!({
            "candidates": [{ "content": { "parts": [{ "text": "a" }, { "text": "b" }] } }],
            "usageMetadata": { "promptTokenCount": 3, "candidatesTokenCount": 1, "totalTokenCount": 4 },
        }));
        assert_eq!(parsed["text"], "ab");
        assert_eq!(parsed["usage"]["totalTokens"], 4);
        let chat = extract_chat_text(&json!({
            "choices": [{ "message": { "content": [{ "type": "text", "text": "hi" }, " there"] } }],
            "usage": { "prompt_tokens": 2, "completion_tokens": 3, "total_tokens": 5 },
        }));
        assert_eq!(chat["text"], "hi there");
        assert_eq!(chat["usage"]["completionTokens"], 3);
    }

    #[test]
    fn error_messages_are_redacted() {
        let keys = json!({ "gemini": "literal-secret-value" });
        let msg = safe_error_message(
            &json!("Bearer abc.def-123 failed api_key=supersecret123456 and ?key=zzz literal-secret-value here"),
            &keys,
        );
        assert!(!msg.contains("abc.def-123"), "{msg}");
        assert!(!msg.contains("supersecret123456"), "{msg}");
        assert!(!msg.contains("zzz"), "{msg}");
        assert!(!msg.contains("literal-secret-value"), "{msg}");
        assert!(msg.contains("[REDACTED]"));
    }
}
