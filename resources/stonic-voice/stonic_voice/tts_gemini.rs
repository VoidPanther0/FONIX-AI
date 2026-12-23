//! Rust port of `stonic_voice/tts_gemini.py`.
//!
//! Turns a line written by the brain into speech, with delivery directions.
//! Speakers: `KeySpeech` (Gemini TTS on the user's key), `ExpressiveSpeech`
//! (TTS with fallback to Standard), `LiveSpeech` (Gemini Live), plus the
//! `GeminiDirectedTTSService` pipeline wrapper.
//!
//! External `google.genai` / `pipecat` types are represented by local traits
//! and structs with the same semantics.

#![allow(dead_code)]

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

// ── Local async / external-service abstractions ──────────────────────────────

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn spawn_detached<F>(fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    }
}

fn monotonic() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

#[derive(Debug, Clone)]
pub struct GoogleError {
    pub message: String,
    pub code: Option<i32>,
    pub status_code: Option<i32>,
    pub status: Option<i32>,
}

impl GoogleError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
            status_code: None,
            status: None,
        }
    }

    pub fn with_code(message: impl Into<String>, code: i32) -> Self {
        Self {
            message: message.into(),
            code: Some(code),
            status_code: None,
            status: None,
        }
    }
}

impl fmt::Display for GoogleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GoogleError {}

pub trait GoogleErrorInfo {
    fn error_message(&self) -> String;
    fn status_code(&self) -> Option<i32>;
}

impl GoogleErrorInfo for GoogleError {
    fn error_message(&self) -> String {
        self.message.clone()
    }
    fn status_code(&self) -> Option<i32> {
        self.code.or(self.status_code).or(self.status)
    }
}

/// A spoken reply that could not be produced: `code` is the app-facing reason
/// (cloud_signin, rate_limit, ...), `message` the detail for the log.
#[derive(Debug, Clone)]
pub struct SpeechUnavailable {
    pub code: String,
    pub message: String,
}

impl SpeechUnavailable {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for SpeechUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SpeechUnavailable {}

impl GoogleErrorInfo for SpeechUnavailable {
    fn error_message(&self) -> String {
        self.message.clone()
    }
    fn status_code(&self) -> Option<i32> {
        None
    }
}

pub trait GoogleChunkStream: Send {
    fn next_chunk<'a>(&'a mut self) -> BoxFuture<'a, Option<Result<Value, GoogleError>>>;
}

pub trait LiveSession: Send {
    fn send_client_content<'a>(&'a mut self, text: String) -> BoxFuture<'a, Result<(), GoogleError>>;
    fn next_message<'a>(&'a mut self) -> BoxFuture<'a, Option<Result<Value, GoogleError>>>;
    fn close<'a>(&'a mut self) -> BoxFuture<'a, ()>;
}

pub trait GoogleClient: Send + Sync {
    fn models_get<'a>(&'a self, model: &'a str) -> BoxFuture<'a, Result<Value, GoogleError>>;
    fn generate_content_stream<'a>(
        &'a self,
        request: Value,
    ) -> BoxFuture<'a, Result<Box<dyn GoogleChunkStream>, GoogleError>>;
    fn live_connect<'a>(
        &'a self,
        model: &'a str,
        config: Value,
    ) -> BoxFuture<'a, Result<Box<dyn LiveSession>, GoogleError>>;
    fn close<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

pub struct StubGoogleClient;

impl GoogleClient for StubGoogleClient {
    fn models_get<'a>(&'a self, _model: &'a str) -> BoxFuture<'a, Result<Value, GoogleError>> {
        Box::pin(async { Err(GoogleError::new("Google client not configured")) })
    }
    fn generate_content_stream<'a>(
        &'a self,
        _request: Value,
    ) -> BoxFuture<'a, Result<Box<dyn GoogleChunkStream>, GoogleError>> {
        Box::pin(async { Err(GoogleError::new("Google client not configured")) })
    }
    fn live_connect<'a>(
        &'a self,
        _model: &'a str,
        _config: Value,
    ) -> BoxFuture<'a, Result<Box<dyn LiveSession>, GoogleError>> {
        Box::pin(async { Err(GoogleError::new("Google client not configured")) })
    }
}

pub trait AudioStream: Send {
    fn next_chunk<'a>(&'a mut self) -> BoxFuture<'a, Option<Result<Vec<u8>, SpeechUnavailable>>>;
}

pub trait Speaker: Send + Sync {
    fn check<'a>(&'a self) -> BoxFuture<'a, Result<(), SpeechUnavailable>>;
    fn new_reply<'a>(&'a self) -> BoxFuture<'a, ()>;
    fn speak(&self, text: &str, style: &str) -> Box<dyn AudioStream + Send>;
    fn close<'a>(&'a self) -> BoxFuture<'a, ()>;
}

// ── Directions / sounds ──────────────────────────────────────────────────────

pub const SOUNDS: &[&str] = &[
    "argh", "breath", "heavy breath", "exhales", "cackle", "cheer", "chuckle", "cough", "cry",
    "gasp", "giggle", "groan", "growl", "grunt", "grr", "hiss", "laugh", "moan", "pant", "pff",
    "phew", "scream", "shout", "shriek", "sigh", "sneeze", "snicker", "snort", "sob",
    "throat-clearing", "tsk", "whimper", "whispers", "yawn", "short pause", "long pause",
];

const BACK_TO_BASE: &[&str] = &["", "neutral", "normal"];

/// `[laughs]` / `[Sigh]` / `[pause]` / `[soft chuckle]` -> model sound name, else None.
pub fn sound(name: &str) -> Option<String> {
    let name = name.to_lowercase();
    let stem = name.strip_suffix("ing").unwrap_or(&name).to_string();
    let candidates = [
        name.clone(),
        name.strip_suffix('s').unwrap_or(&name).to_string(),
        stem.clone(),
        format!("{stem}e"),
        format!("short {name}"),
    ];
    for candidate in candidates {
        if SOUNDS.contains(&candidate.as_str()) {
            return Some(candidate);
        }
    }
    let words: Vec<&str> = name.split_whitespace().collect();
    if words.len() == 2 {
        return sound(words[1]);
    }
    None
}

fn is_direction(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    let mut count = 1usize;
    for c in chars {
        if !(c.is_ascii_alphabetic() || c == ' ' || c == ',' || c == '\'' || c == '-') {
            return false;
        }
        count += 1;
        if count > 81 {
            return false;
        }
    }
    true
}

/// Find `[inner]` matches (no nested brackets), returning byte ranges and inner text.
fn find_brackets(text: &str) -> Vec<(usize, usize, String)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'[' {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i + 1;
        loop {
            if j >= bytes.len() {
                return out;
            }
            if bytes[j] == b']' {
                out.push((start, j + 1, text[start + 1..j].to_string()));
                i = j + 1;
                break;
            }
            if bytes[j] == b'[' {
                i = j;
                break;
            }
            j += 1;
        }
    }
    out
}

/// `[ \t]*\n\s*\n` at the start of `text`.
pub fn starts_paragraph(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'\n' {
        return false;
    }
    i += 1;
    while i < bytes.len() && (bytes[i] as char).is_whitespace() {
        if bytes[i] == b'\n' {
            return true;
        }
        i += 1;
    }
    false
}

fn split_paragraph_breaks(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let mut j = i + 1;
            let mut last_nl: Option<usize> = None;
            while j < bytes.len() {
                let b = bytes[j];
                if b == b'\n' {
                    last_nl = Some(j);
                    j += 1;
                } else if b == b' ' || b == b'\t' || b == b'\r' || b == 0x0b || b == 0x0c {
                    j += 1;
                } else {
                    break;
                }
            }
            if let Some(nl) = last_nl {
                out.push(text[start..i].to_string());
                start = nl + 1;
                i = nl + 1;
                continue;
            }
        }
        i += 1;
    }
    out.push(text[start..].to_string());
    out
}

/// `tts_request(model=..., voice=..., text=..., style=...)` as a `generate_content_stream` body.
pub fn tts_request(model: &str, voice: &str, text: &str, style: &str) -> Value {
    let mut part = json!({"text": text});
    if !style.is_empty() {
        part["speech_metadata"] = json!({"style": style});
    }
    json!({
        "model": model,
        "contents": [{"role": "user", "parts": [part]}],
        "config": {
            "response_modalities": ["AUDIO"],
            "speech_config": {"voice_config": {"voice": voice}}
        }
    })
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let cleaned: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for &b in &cleaned {
        if b == b'=' {
            break;
        }
        let v = val(b)?;
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn bytes_from_value(value: &Value) -> Option<Vec<u8>> {
    match value {
        Value::Array(items) => {
            let bytes: Vec<u8> = items.iter().filter_map(|v| v.as_u64().map(|n| n as u8)).collect();
            Some(bytes)
        }
        Value::String(s) => Some(base64_decode(s).unwrap_or_else(|| s.as_bytes().to_vec())),
        _ => None,
    }
}

/// Audio bytes from one stream chunk (raw 16-bit PCM, 24 kHz).
pub fn audio_from_chunk(chunk: &Value) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let candidate = chunk
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first());
    let parts = candidate
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array);
    if let Some(parts) = parts {
        for part in parts {
            if let Some(data) = part.pointer("/inline_data/data") {
                if let Some(bytes) = bytes_from_value(data) {
                    if !bytes.is_empty() {
                        out.push(bytes);
                    }
                }
            }
        }
    }
    out
}

fn flush_segment(segments: &mut Vec<(String, String)>, spoken: &mut String, style: &str) {
    let replaced = spoken.replace('[', " ").replace(']', " ");
    let line = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    spoken.clear();
    if line.chars().any(|c| c.is_alphanumeric()) {
        segments.push((style.to_string(), line));
    }
}

/// Split a line into `(style, spoken text)` segments; returns the carried style.
pub fn split_directions(text: &str, style: &str, base: &str) -> (Vec<(String, String)>, String) {
    let mut segments: Vec<(String, String)> = Vec::new();
    let mut spoken = String::new();
    let mut current_style = style.to_string();
    let mut position = 0usize;

    for (start, end, inner_raw) in find_brackets(text) {
        spoken.push_str(&text[position..start]);
        position = end;
        let inner = inner_raw.trim();
        if let Some(snd) = sound(inner) {
            spoken.push_str(&format!("<{snd}>"));
        } else if inner.is_empty() || is_direction(inner) {
            flush_segment(&mut segments, &mut spoken, &current_style);
            let lower = inner.to_lowercase();
            current_style = if BACK_TO_BASE.contains(&lower.as_str()) {
                base.to_string()
            } else {
                inner.to_string()
            };
        } else {
            spoken.push(' ');
            spoken.push_str(inner);
            spoken.push(' ');
        }
    }
    spoken.push_str(&text[position..]);
    flush_segment(&mut segments, &mut spoken, &current_style);
    (segments, current_style)
}

/// Split one reply chunk into `(style, spoken text)` requests.
pub fn split_reply(text: &str, style: &str, base: &str) -> (Vec<(String, String)>, String) {
    let mut segments: Vec<(String, String)> = Vec::new();
    let mut current_style = style.to_string();
    for (index, paragraph) in split_paragraph_breaks(text).iter().enumerate() {
        if index > 0 {
            current_style = base.to_string();
        }
        let (parts, next_style) = split_directions(paragraph, &current_style, base);
        current_style = next_style;
        for (part_style, spoken) in parts {
            if let Some(last) = segments.last_mut() {
                if last.0 == part_style {
                    last.1 = format!("{} {}", last.1, spoken);
                    continue;
                }
            }
            segments.push((part_style, spoken));
        }
    }
    (segments, current_style)
}

// __PART2__
