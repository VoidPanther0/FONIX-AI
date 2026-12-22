// Port of FONIX-GEN1/Fonix/services/wake-word.js.
//
// Wake-word settings on disk (wake_word.json), name cleaning, and the JSON
// lines the Python listener prints (WAKE_WORD / ERROR / INFO).
// Not ported: the listener process itself, restart backoff and renderer IPC
// (the host has no Python runtime resolution here).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

pub const RESTART_DELAY_MS: u64 = 2500;
pub const MAX_RESTART_DELAY_MS: u64 = 30_000;
pub const STOP_KILL_MS: u64 = 1500;

pub fn as_bool(value: Option<&Value>, fallback: bool) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|v| v != 0.0).unwrap_or(false),
        Some(Value::String(s)) => match s.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => fallback,
        },
        _ => fallback,
    }
}

/// First word only, 40 chars: wake_word_bg.py takes just the first word, so
/// file and argv must agree.
pub fn clean_name(value: Option<&Value>) -> String {
    let Some(raw) = value.and_then(Value::as_str) else {
        return String::new();
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    raw.split_whitespace()
        .next()
        .unwrap_or("")
        .chars()
        .take(40)
        .collect()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn iso_now() -> String {
    let ms = now_ms();
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        ms % 1000
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WakeWordState {
    pub enabled: bool,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeEvent {
    Detected { text: String, command: String, at: u64 },
    Error(String),
    Info(String),
}

#[derive(Debug)]
pub struct WakeWordService {
    file: PathBuf,
    last_error: String,
}

impl WakeWordService {
    pub fn new(user_data_dir: &Path) -> Self {
        Self { file: user_data_dir.join("wake_word.json"), last_error: String::new() }
    }

    pub fn file_path(&self) -> &Path {
        &self.file
    }

    fn read_file(&self) -> Value {
        fs::read_to_string(&self.file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({}))
    }

    fn save(&self, patch: &[(&str, Value)]) -> Value {
        let mut next = match self.read_file() {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        for (key, value) in patch {
            next.insert((*key).to_string(), value.clone());
        }
        next.insert("updatedAt".to_string(), json!(iso_now()));
        let out = Value::Object(next);
        if let Some(dir) = self.file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(&self.file, serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".to_string()));
        out
    }

    pub fn state(&self) -> WakeWordState {
        let data = self.read_file();
        WakeWordState {
            enabled: as_bool(data.get("enabled"), false),
            name: clean_name(data.get("name")),
        }
    }

    pub fn get_enabled(&self) -> bool {
        self.state().enabled
    }

    pub fn set_enabled(&mut self, value: bool) -> bool {
        self.save(&[("enabled", json!(value))]);
        if value {
            let _ = self.start();
        } else {
            self.stop();
        }
        value
    }

    pub fn set_name(&mut self, value: Option<&Value>) -> String {
        let name = clean_name(value);
        let before = self.state();
        // The UI re-sends the saved name at startup; restarting for an
        // unchanged name only spawns a second process.
        if before.name == name {
            return name;
        }
        self.save(&[("name", json!(name))]);
        if before.enabled {
            let _ = self.restart("name-changed");
        }
        name
    }

    /// The listener needs a Python runtime that this host does not resolve.
    /// Returns the same `{ ok, reason }` shape as the JS service.
    pub fn start(&mut self) -> Value {
        let state = self.state();
        if !state.enabled {
            return json!({ "ok": false, "reason": "disabled" });
        }
        // shortcut: wake_word_bg.py + Python runtime resolution lives in the
        // host; upgrade when the host provides a launch config.
        self.last_error = "Python runtime not found for wake word".to_string();
        json!({ "ok": false, "reason": "python-missing" })
    }

    pub fn stop(&mut self) -> Value {
        self.status()
    }

    pub fn restart(&mut self, _reason: &str) -> Value {
        self.start()
    }

    pub fn sync(&mut self) -> Value {
        if self.state().enabled { self.start() } else { self.stop() }
    }

    pub fn shutdown(&mut self) -> Value {
        self.last_error.clear();
        self.stop()
    }

    /// The host could not launch the listener.
    pub fn set_status_error(&mut self, message: &str) {
        self.last_error = message.to_string();
    }

    pub fn status(&self) -> Value {
        let state = self.state();
        json!({
            "enabled": state.enabled,
            "name": state.name,
            "running": false,
            "error": self.last_error,
        })
    }

    /// Parses one stdout line of the Python listener.
    pub fn handle_line(&mut self, line: &str) -> Option<WakeEvent> {
        let raw = line.trim();
        if raw.is_empty() {
            return None;
        }
        let msg: Value = serde_json::from_str(raw).ok()?;
        let msg = msg.as_object()?;
        match msg.get("type").and_then(Value::as_str)? {
            "WAKE_WORD" => Some(WakeEvent::Detected {
                text: msg.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
                command: msg.get("command").and_then(Value::as_str).unwrap_or("").to_string(),
                at: now_ms(),
            }),
            "ERROR" => {
                let err = msg
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or("Unknown wake word error")
                    .to_string();
                self.last_error = err.clone();
                Some(WakeEvent::Error(err))
            }
            "INFO" => {
                let info = msg.get("msg").and_then(Value::as_str).unwrap_or("").to_string();
                if info.is_empty() { None } else { Some(WakeEvent::Info(info)) }
            }
            _ => None,
        }
    }
}
