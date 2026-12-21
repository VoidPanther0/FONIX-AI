// Port of FONIX-GEN1/Fonix/services/remote-control.js.
//
// The relay is retired (start() is false), so the approval markup, command
// validation and status shape are ported. Electron windows, robotjs input and
// screen capture report unavailable instead of faking control.

use std::sync::{Mutex, MutexGuard};

use serde_json::{json, Value};

pub const IDLE_MS: u64 = 30 * 60 * 1000;
pub const FRAME_WIDTH: u32 = 800;

pub const ALLOWED_KEYS: &[&str] = &[
    "enter", "escape", "tab", "backspace", "delete", "space", "up", "down", "left", "right",
    "home", "end", "pageup", "pagedown", "f5", "audio_vol_up", "audio_vol_down", "audio_mute",
    "audio_play", "audio_next", "audio_prev",
];
pub const ALLOWED_MODS: &[&str] = &["control", "shift", "alt", "command"];

struct State {
    stopped_by_user: bool,
    active: bool,
    approved: bool,
    watching: bool,
    last_seen_ms: f64,
}

static STATE: Mutex<State> = Mutex::new(State {
    stopped_by_user: false,
    active: false,
    approved: false,
    watching: false,
    last_seen_ms: 0.0,
});

fn lock() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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

/// `String(value)` for the handful of types the command handler sees.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `Number(value)`, with NaN where JS gives NaN.
fn js_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let text = s.trim();
            if text.is_empty() {
                0.0
            } else {
                text.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Array(items) => match items.as_slice() {
            [] => 0.0,
            [one] => js_number(one),
            _ => f64::NAN,
        },
        Value::Object(_) => f64::NAN,
    }
}

/// Math.round: halves round toward +Infinity.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// Clamp a pointer coordinate to 0..=1; anything unparseable is 0.
pub fn num01(value: &Value) -> f64 {
    let n = js_number(value);
    if n.is_finite() { n.clamp(0.0, 1.0) } else { 0.0 }
}

/// Clamp a wheel delta to -20..=20.
pub fn scroll_amount(dy: &Value) -> i32 {
    let n = js_number(dy);
    let n = if n.is_nan() { 0.0 } else { n };
    let rounded = js_round(n);
    rounded.clamp(-20.0, 20.0) as i32
}

/// Text accepted for the `type` command (500 UTF-16 units, like JS length).
pub fn type_text(text: &Value) -> Option<&str> {
    match text {
        Value::String(s) if s.encode_utf16().count() <= 500 => Some(s.as_str()),
        _ => None,
    }
}

/// `{ key, mods }` when the key and every modifier are on the allowlists.
pub fn key_chord(key: &Value, mods: &Value) -> Option<(String, Vec<String>)> {
    let k = js_string(key).to_lowercase();
    let key_ok = ALLOWED_KEYS.contains(&k.as_str())
        || (k.len() == 1 && k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    if !key_ok {
        return None;
    }
    let mut clean: Vec<String> = Vec::new();
    if let Value::Array(items) = mods {
        for item in items {
            let text = js_string(item);
            if ALLOWED_MODS.contains(&text.as_str()) && !clean.contains(&text) {
                clean.push(text);
            }
        }
    }
    Some((k, clean))
}

fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

const APPROVAL_TEMPLATE: &str = r##"<!doctype html><meta charset="utf-8"><style>
      *{box-sizing:border-box}body{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;background:#0b0d11;color:#fff;font-family:'Segoe UI',system-ui,sans-serif;-webkit-user-select:none}
      .card{width:100%;height:100%;padding:26px;border:1px solid rgba(255,255,255,.1);background:radial-gradient(120% 80% at 50% 0%,#161a22 0%,#0b0d11 70%);display:flex;flex-direction:column}
      .tag{font-size:10px;letter-spacing:.18em;color:rgba(255,255,255,.4);font-weight:700}
      h1{font-size:19px;margin:10px 0 6px}p{margin:0;font-size:13px;color:rgba(255,255,255,.6);line-height:1.5}
      .dev{margin:16px 0;padding:10px 12px;border-radius:12px;background:rgba(255,255,255,.05);border:1px solid rgba(255,255,255,.08);font-size:12px;color:rgba(255,255,255,.75);word-break:break-word}
      .row{margin-top:auto;display:flex;gap:10px}a{flex:1;text-align:center;padding:12px;border-radius:12px;font-size:14px;font-weight:700;text-decoration:none}
      .deny{background:rgba(255,255,255,.06);color:#fff;border:1px solid rgba(255,255,255,.1)}.ok{background:#fff;color:#000}
    </style><div class="card"><div class="tag">FONIX REMOTE</div><h1>A phone wants to control this PC</h1>
    <p>It can see your screen and use the mouse and keyboard. Allow only if this is your phone.</p>
    <div class="dev">#DEVICE#</div>
    <div class="row"><a class="deny" href="stonic-remote://deny">Deny</a><a class="ok" href="stonic-remote://allow">Allow</a></div></div>"##;

/// Approval prompt markup (frameless window, no app code exposed to the page).
pub fn approval_html(device: &str) -> String {
    APPROVAL_TEMPLATE.replace("#DEVICE#", &esc(device))
}

// shortcut: no robotjs/screenshot-desktop, add them when the relay ships.

/// Port of handleCommand: validation runs, then the missing input backend is
/// reported. `watch` only toggles the flag (no frame capture exists here).
pub fn handle_command(message: &Value) -> Result<(), String> {
    let kind = message.get("t").and_then(Value::as_str).unwrap_or("");
    match kind {
        "move" | "click" => {
            let _ = num01(message.get("x").unwrap_or(&Value::Null));
            let _ = num01(message.get("y").unwrap_or(&Value::Null));
            Err("Remote input injection is not available in this host (no robotjs)".to_string())
        }
        "scroll" => {
            let _ = scroll_amount(message.get("dy").unwrap_or(&Value::Null));
            Err("Remote input injection is not available in this host (no robotjs)".to_string())
        }
        "type" => {
            let _ = type_text(message.get("text").unwrap_or(&Value::Null));
            Err("Remote input injection is not available in this host (no robotjs)".to_string())
        }
        "key" => {
            let _ = key_chord(
                message.get("key").unwrap_or(&Value::Null),
                message.get("mods").unwrap_or(&Value::Null),
            );
            Err("Remote input injection is not available in this host (no robotjs)".to_string())
        }
        "watch" => {
            lock().watching = message.get("on").map(js_truthy).unwrap_or(false);
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Screenshot + JPEG for the phone view; neither library exists here.
pub fn send_frame() -> Result<Value, String> {
    Err("Screen capture is not available in this host (no screenshot-desktop/nativeImage)"
        .to_string())
}

/// JS start(getWindow): true only when already running. The relay is not
/// implemented, so a configured session still cannot connect.
pub fn start(session: Option<&Value>) -> bool {
    {
        let state = lock();
        if state.active {
            return true;
        }
        if state.stopped_by_user {
            return false;
        }
    }
    let Some(session) = session else { return false };
    if !session.get("access_token").map(js_truthy).unwrap_or(false) {
        return false;
    }
    false
}

pub fn stop() {
    let mut state = lock();
    state.active = false;
    state.approved = false;
    state.watching = false;
    state.last_seen_ms = 0.0;
}

pub fn status() -> Value {
    let state = lock();
    json!({
        "success": true,
        "active": state.active,
        "approved": state.approved,
        "enabled": !state.stopped_by_user,
    })
}

/// IPC channel handling that registerRemoteControlHandlers() would wire.
pub fn handle(channel: &str) -> Option<Value> {
    match channel {
        "remote-control-start" => {
            lock().stopped_by_user = false;
            Some(json!({ "success": start(None) }))
        }
        "remote-control-stop" => {
            lock().stopped_by_user = true;
            stop();
            Some(json!({ "success": true }))
        }
        "remote-control-status" => Some(status()),
        _ => None,
    }
}

/// stopRemoteControl: no reconnect timer exists to clear.
pub fn stop_remote_control() {
    stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_are_clamped() {
        assert_eq!(num01(&json!(0.5)), 0.5);
        assert_eq!(num01(&json!(-3)), 0.0);
        assert_eq!(num01(&json!(9)), 1.0);
        assert_eq!(num01(&json!("nope")), 0.0);
        assert_eq!(num01(&json!("0.25")), 0.25);
    }

    #[test]
    fn scroll_is_clamped() {
        assert_eq!(scroll_amount(&json!(5)), 5);
        assert_eq!(scroll_amount(&json!(500)), 20);
        assert_eq!(scroll_amount(&json!(-500)), -20);
        assert_eq!(scroll_amount(&json!("nope")), 0);
    }

    #[test]
    fn typed_text_is_capped_at_500() {
        assert_eq!(type_text(&json!("hello")), Some("hello"));
        let long = "a".repeat(500);
        assert_eq!(type_text(&json!(long.clone())), Some(long.as_str()));
        assert_eq!(type_text(&json!("a".repeat(501))), None);
        assert_eq!(type_text(&json!(42)), None);
    }

    #[test]
    fn keys_and_modifiers_are_allowlisted() {
        assert_eq!(key_chord(&json!("Enter"), &json!(["control", "evil"])), Some(("enter".to_string(), vec!["control".to_string()])));
        assert_eq!(key_chord(&json!("a"), &json!([])), Some(("a".to_string(), vec![])));
        assert_eq!(key_chord(&json!("f12"), &json!([])), None);
        assert_eq!(key_chord(&json!("ab"), &json!([])), None);
    }

    #[test]
    fn approval_html_escapes_the_device_name() {
        let html = approval_html("<img src=x onerror=1>");
        assert!(html.contains("&lt;img src=x onerror=1&gt;"));
        assert!(!html.contains("<img"));
    }

    #[test]
    fn status_is_disabled_only_after_the_user_stops_it() {
        stop();
        {
            lock().stopped_by_user = false;
        }
        let value = status();
        assert_eq!(value["success"], true);
        assert_eq!(value["active"], false);
        assert_eq!(value["enabled"], true);
    }
}
