// Port of FONIX-GEN1/Fonix/services/push-to-talk-keys.js.
// Shortcut table and rules for push-to-talk: a KeyboardEvent code plus
// modifiers become a Windows virtual key, a label and a validation answer.
// The native RegisterHotKey helper that consumes the result is not ported.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::{json, Map, Value};

pub const MOD_ORDER: [&str; 4] = ["ctrl", "alt", "shift", "win"];

fn mod_bit(name: &str) -> Option<u32> {
    match name {
        "alt" => Some(0x1),
        "ctrl" => Some(0x2),
        "shift" => Some(0x4),
        "win" => Some(0x8),
        _ => None,
    }
}

fn mod_label(name: &str) -> &'static str {
    match name {
        "ctrl" => "Ctrl",
        "alt" => "Alt",
        "shift" => "Shift",
        _ => "Win",
    }
}

#[derive(Clone, Copy)]
pub struct KeyDef {
    pub vk: u32,
    pub label: &'static str,
    pub kind: &'static str,
    pub scan: u32,
}

fn key_table() -> &'static HashMap<&'static str, KeyDef> {
    static TABLE: OnceLock<HashMap<&'static str, KeyDef>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table: HashMap<&'static str, KeyDef> = HashMap::new();
        let mut add = |code: &'static str, vk: u32, label: &'static str, kind: &'static str, scan: u32| {
            table.insert(code, KeyDef { vk, label, kind, scan });
        };
        for i in 0..26u32 {
            // "KeyA".."KeyZ" are static strings; leak-free by using a fixed list.
            const LETTERS: [(&str, &str); 26] = [
                ("KeyA", "A"), ("KeyB", "B"), ("KeyC", "C"), ("KeyD", "D"), ("KeyE", "E"),
                ("KeyF", "F"), ("KeyG", "G"), ("KeyH", "H"), ("KeyI", "I"), ("KeyJ", "J"),
                ("KeyK", "K"), ("KeyL", "L"), ("KeyM", "M"), ("KeyN", "N"), ("KeyO", "O"),
                ("KeyP", "P"), ("KeyQ", "Q"), ("KeyR", "R"), ("KeyS", "S"), ("KeyT", "T"),
                ("KeyU", "U"), ("KeyV", "V"), ("KeyW", "W"), ("KeyX", "X"), ("KeyY", "Y"),
                ("KeyZ", "Z"),
            ];
            let (code, label) = LETTERS[i as usize];
            add(code, 0x41 + i, label, "type", 0);
        }
        for i in 0..=9u32 {
            const DIGITS: [(&str, &str); 10] = [
                ("Digit0", "0"), ("Digit1", "1"), ("Digit2", "2"), ("Digit3", "3"), ("Digit4", "4"),
                ("Digit5", "5"), ("Digit6", "6"), ("Digit7", "7"), ("Digit8", "8"), ("Digit9", "9"),
            ];
            let (code, label) = DIGITS[i as usize];
            add(code, 0x30 + i, label, "type", 0);
        }
        const FUNCTION_KEYS: [&str; 24] = [
            "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
            "F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
        ];
        for (i, code) in FUNCTION_KEYS.iter().enumerate() {
            add(code, 0x6f + i as u32 + 1, code, "solo", 0);
        }
        add("Pause", 0x13, "Pause", "solo", 0);
        add("ScrollLock", 0x91, "Scroll Lock", "solo", 0);
        add("Insert", 0x2d, "Insert", "solo", 0);
        add("Space", 0x20, "Space", "nav", 0);
        add("Home", 0x24, "Home", "nav", 0);
        add("End", 0x23, "End", "nav", 0);
        add("PageUp", 0x21, "Page Up", "nav", 0);
        add("PageDown", 0x22, "Page Down", "nav", 0);
        add("ArrowUp", 0x26, "Up", "nav", 0);
        add("ArrowDown", 0x28, "Down", "nav", 0);
        add("ArrowLeft", 0x25, "Left", "nav", 0);
        add("ArrowRight", 0x27, "Right", "nav", 0);
        for i in 0..=9u32 {
            const NUMPAD: [(&str, &str); 10] = [
                ("Numpad0", "Num 0"), ("Numpad1", "Num 1"), ("Numpad2", "Num 2"), ("Numpad3", "Num 3"),
                ("Numpad4", "Num 4"), ("Numpad5", "Num 5"), ("Numpad6", "Num 6"), ("Numpad7", "Num 7"),
                ("Numpad8", "Num 8"), ("Numpad9", "Num 9"),
            ];
            let (code, label) = NUMPAD[i as usize];
            add(code, 0x60 + i, label, "type", 0);
        }
        add("NumpadMultiply", 0x6a, "Num *", "type", 0);
        add("NumpadAdd", 0x6b, "Num +", "type", 0);
        add("NumpadSubtract", 0x6d, "Num -", "type", 0);
        add("NumpadDecimal", 0x6e, "Num .", "type", 0);
        add("NumpadDivide", 0x6f, "Num /", "type", 0);
        add("Backquote", 0xc0, "`", "solo", 0x29);
        add("Minus", 0xbd, "-", "type", 0);
        add("Equal", 0xbb, "=", "type", 0);
        add("BracketLeft", 0xdb, "[", "type", 0);
        add("BracketRight", 0xdd, "]", "type", 0);
        add("Backslash", 0xdc, "\\", "type", 0);
        add("Semicolon", 0xba, ";", "type", 0);
        add("Quote", 0xde, "'", "type", 0);
        add("Comma", 0xbc, ",", "type", 0);
        add("Period", 0xbe, ".", "type", 0);
        add("Slash", 0xbf, "/", "type", 0);
        table
    })
}

/// The whole shortcut table as the renderer sees it.
pub fn keys() -> Value {
    let mut out = Map::new();
    for (code, def) in key_table() {
        out.insert(
            (*code).to_string(),
            json!({ "vk": def.vk, "label": def.label, "kind": def.kind, "scan": def.scan }),
        );
    }
    Value::Object(out)
}

pub fn default_shortcut() -> Value {
    json!({ "code": "Backquote", "mods": [] })
}

/// Virtual key for a KeyboardEvent code (the helper's RegisterHotKey input).
pub fn vk_for(code: &str) -> Option<KeyDef> {
    key_table().get(code).copied()
}

/// Win32 modifier bits (MOD_ALT 1, MOD_CONTROL 2, MOD_SHIFT 4, MOD_WIN 8).
pub fn mods_bits(mods: &Value) -> u32 {
    mods.as_array()
        .map(|list| list.iter().filter_map(|m| m.as_str()).filter_map(mod_bit).fold(0, |a, b| a | b))
        .unwrap_or(0)
}

pub fn fallback_shortcut() -> Value {
    json!({ "code": "Space", "mods": ["ctrl"] })
}

pub fn legacy_default_shortcut() -> Value {
    json!({ "code": "Space", "mods": ["ctrl", "alt"] })
}

pub fn messages() -> Value {
    json!({
        "bad_key": "That key can’t be used as a shortcut. Try the key below Esc, or Ctrl + Space.",
        "needs_modifier": "Add Ctrl or Alt to this key, so normal typing keeps working.",
        "needs_two": "Use two keys with this one (for example Ctrl + Alt + K), so your usual shortcuts keep working.",
        "blocked": "Windows uses this shortcut. Pick a different one.",
    })
}

fn message(code: &str) -> &'static str {
    match code {
        "bad_key" => "That key can’t be used as a shortcut. Try the key below Esc, or Ctrl + Space.",
        "needs_modifier" => "Add Ctrl or Alt to this key, so normal typing keeps working.",
        "needs_two" => "Use two keys with this one (for example Ctrl + Alt + K), so your usual shortcuts keep working.",
        _ => "Windows uses this shortcut. Pick a different one.",
    }
}

/// JS `String(value)` for the JSON values that can show up here.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(_) | Value::Object(_) => String::new(),
    }
}

/// `String(input?.code || '')`: falsy values become the empty string.
fn code_text(input: &Value) -> String {
    match input.get("code") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(Value::Number(n)) if n.as_f64().unwrap_or(0.0) != 0.0 => n.to_string(),
        Some(Value::Bool(true)) => "true".to_string(),
        _ => String::new(),
    }
}

pub fn normalize_mods(mods: &Value) -> Vec<&'static str> {
    let mut set = std::collections::HashSet::new();
    if let Some(items) = mods.as_array() {
        for item in items {
            let name = js_string(item).to_lowercase();
            if mod_bit(&name).is_some() {
                set.insert(name);
            }
        }
    }
    MOD_ORDER.into_iter().filter(|m| set.contains(*m)).collect()
}

const BLOCKED: [&str; 8] = [
    "alt+F4", "ctrl+F4", "alt+Tab", "ctrl+alt+Delete", "win+KeyL", "win+KeyD", "win+KeyE", "win+KeyR",
];

/// Validate what the renderer sent. Same answer shape as the JS function.
pub fn validate_shortcut(input: &Value) -> Value {
    let code = code_text(input);
    let Some(key) = key_table().get(code.as_str()) else {
        return json!({ "ok": false, "code": "bad_key", "message": message("bad_key") });
    };
    let mods = normalize_mods(&input["mods"]);
    let strong: Vec<&str> = mods.iter().copied().filter(|m| *m != "shift").collect();
    if key.kind == "nav" && strong.is_empty() {
        return json!({ "ok": false, "code": "needs_modifier", "message": message("needs_modifier") });
    }
    if key.kind == "type" && (strong.is_empty() || mods.len() < 2) {
        let code = if strong.is_empty() { "needs_modifier" } else { "needs_two" };
        return json!({ "ok": false, "code": code, "message": message(code) });
    }
    let id = mods.iter().map(|m| m.to_string()).chain(std::iter::once(code.clone())).collect::<Vec<_>>().join("+");
    if BLOCKED.contains(&id.as_str()) {
        return json!({ "ok": false, "code": "blocked", "message": message("blocked") });
    }
    let mod_bits = mods.iter().filter_map(|m| mod_bit(m)).fold(0u32, |bits, bit| bits | bit);
    let label = mods
        .iter()
        .map(|m| mod_label(m))
        .chain(std::iter::once(key.label))
        .collect::<Vec<_>>()
        .join(" + ");
    json!({
        "ok": true,
        "shortcut": { "code": code, "mods": mods, "vk": key.vk, "scan": key.scan, "modBits": mod_bits, "label": label },
    })
}

/// Are two shortcuts the same? Works for old and new preference files.
pub fn same_shortcut(a: &Value, b: &Value) -> bool {
    if !js_truthy(a) || !js_truthy(b) {
        return false;
    }
    let code_a = a.get("code");
    let code_b = b.get("code");
    let codes_equal = match (code_a, code_b) {
        (None, None) => true,
        (Some(x), Some(y)) => x == y,
        _ => false,
    };
    codes_equal && normalize_mods(&a["mods"]).join("+") == normalize_mods(&b["mods"]).join("+")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_the_expected_keys() {
        let table = keys();
        assert_eq!(table["KeyA"]["vk"], 0x41);
        assert_eq!(table["Backquote"]["scan"], 0x29);
        assert_eq!(table["F24"]["vk"], 0x87);
        assert_eq!(table["Space"]["kind"], "nav");
        assert_eq!(table["Digit0"]["label"], "0");
    }

    #[test]
    fn a_single_key_default_is_accepted() {
        let result = validate_shortcut(&json!({ "code": "Backquote", "mods": [] }));
        assert_eq!(result["ok"], true);
        assert_eq!(result["shortcut"]["label"], "`");
        assert_eq!(result["shortcut"]["modBits"], 0);
    }

    #[test]
    fn typing_keys_need_two_modifiers() {
        let one = validate_shortcut(&json!({ "code": "KeyC", "mods": ["ctrl"] }));
        assert_eq!(one["code"], "needs_two");
        let two = validate_shortcut(&json!({ "code": "KeyC", "mods": ["ctrl", "alt"] }));
        assert_eq!(two["ok"], true);
        assert_eq!(two["shortcut"]["modBits"], 0x3);
        assert_eq!(two["shortcut"]["label"], "Ctrl + Alt + C");
    }

    #[test]
    fn navigation_and_unknown_keys_are_checked() {
        assert_eq!(validate_shortcut(&json!({ "code": "ArrowUp", "mods": [] }))["code"], "needs_modifier");
        assert_eq!(validate_shortcut(&json!({ "code": "Nope", "mods": [] }))["code"], "bad_key");
    }

    #[test]
    fn blocked_and_same_shortcut() {
        assert_eq!(validate_shortcut(&json!({ "code": "F4", "mods": ["alt"] }))["code"], "blocked");
        assert!(same_shortcut(
            &json!({ "code": "Space", "mods": ["ctrl", "alt"] }),
            &json!({ "code": "Space", "mods": ["alt", "ctrl"] })
        ));
        assert!(!same_shortcut(&json!({ "code": "Space", "mods": [] }), &json!({ "code": "Space", "mods": ["ctrl"] })));
    }
}
