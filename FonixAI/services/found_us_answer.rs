// Port of FONIX-GEN1/Fonix/services/found-us-answer.js.
//
// Cleans the "Where did you first hear about me?" answer before it leaves the
// app, and accepts the website's /found-us.json config with only a shape and
// size check (the renderer normalizes each field). Nothing is not ported.

use serde_json::{json, Map, Value};

const NOTE_MAX: usize = 120;
const CONFIG_MAX_BYTES: usize = 32_000;

fn is_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 30
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn to_int(value: Option<&Value>, min: i64, max: i64) -> Option<i64> {
    let n = value?.as_i64()?;
    (min..=max).contains(&n).then_some(n)
}

fn clean_note(raw: &str) -> String {
    let replaced: String = raw
        .chars()
        .map(|c| if (c as u32) < 0x20 || c == '\u{7f}' { ' ' } else { c })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(NOTE_MAX).collect()
}

/// Clean answer, or `None` when something is wrong (then nothing is sent).
pub fn clean_found_answer(raw: Option<&Value>) -> Option<Value> {
    let raw = raw?.as_object()?;
    let source = raw.get("source").and_then(Value::as_str).unwrap_or("");
    if !is_id(source) {
        return None;
    }
    let mut out = Map::new();
    out.insert("source".to_string(), json!(source));
    if let Some(note) = raw.get("note").and_then(Value::as_str) {
        let note = clean_note(note);
        if !note.is_empty() {
            out.insert("note".to_string(), json!(note));
        }
    }
    if let Some(version) = to_int(raw.get("version"), 1, 100_000) {
        out.insert("version".to_string(), json!(version));
    }
    if let Some(position) = to_int(raw.get("position"), 0, 40) {
        out.insert("position".to_string(), json!(position));
    }
    Some(Value::Object(out))
}

/// The website's /found-us.json: only checks that it is a bounded JSON object
/// with an options list. Every field is cleaned by the renderer.
pub fn accept_found_us_config(data: &Value) -> Option<Value> {
    if !data.is_object() {
        return None;
    }
    if !data.get("options").map(Value::is_array).unwrap_or(false) {
        return None;
    }
    // shortcut: size counted in UTF-8 bytes (JS counts UTF-16 units); only stricter.
    let text = serde_json::to_string(data).ok()?;
    (text.len() <= CONFIG_MAX_BYTES).then(|| data.clone())
}
