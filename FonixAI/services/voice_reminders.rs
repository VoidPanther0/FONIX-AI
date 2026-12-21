// Port of FONIX-GEN1/Fonix/services/voice-reminders.js.
// Read-only list of the reminders the Fonix Voice brain keeps in
// ~/.claude/scheduled_tasks.json.

use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};

const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_ITEMS: usize = 100;
const MAX_PROMPT_CHARS: usize = 600;
const MAX_CRON_CHARS: usize = 80;

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

pub fn reminders_file() -> PathBuf {
    home_dir().join(".claude").join("scheduled_tasks.json")
}

/// A missing or broken file is an empty list, not an error.
pub fn read_reminders() -> Value {
    let file = reminders_file();
    let Ok(meta) = fs::metadata(&file) else {
        return json!({ "ok": true, "items": [] });
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return json!({ "ok": true, "items": [] });
    }
    let raw = fs::read_to_string(&file).unwrap_or_default();
    json!({ "ok": true, "items": parse_reminders(&raw) })
}

pub fn parse_reminders(raw: &str) -> Vec<Value> {
    let Ok(data) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let tasks = data.get("tasks").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut items = Vec::new();
    for task in tasks {
        let Some(id) = task.get("id").and_then(Value::as_str) else { continue };
        let Some(cron) = task.get("cron").and_then(Value::as_str) else { continue };
        let Some(prompt) = task.get("prompt").and_then(Value::as_str) else { continue };
        if id.is_empty() || id.len() > 64 || cron.trim().is_empty() || cron.len() > MAX_CRON_CHARS {
            continue;
        }
        items.push(json!({
            "id": id,
            "cron": cron.split_whitespace().collect::<Vec<_>>().join(" "),
            "prompt": clip(prompt, MAX_PROMPT_CHARS),
            "recurring": task.get("recurring").and_then(Value::as_bool).unwrap_or(false),
            "createdAt": task.get("createdAt").and_then(Value::as_f64).filter(|n| *n > 0.0).unwrap_or(0.0),
        }));
        if items.len() >= MAX_ITEMS {
            break;
        }
    }
    items
}

fn clip(text: &str, limit: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= limit {
        return flat;
    }
    let mut out: String = flat.chars().take(limit - 1).collect();
    out.push('…');
    out
}
