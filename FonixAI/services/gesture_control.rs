// Port of FONIX-GEN1/Fonix/services/gesture-control.js.
//
// Gesture Control's main-process glue: prefs on disk, the `{phase, prefs,
// error, delegate}` state and the HUD telemetry sanitizers. Not ported: the HUD
// window, robotjs motor wiring, hotkey, power hooks and ipcMain - `start()` says so.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

pub const HUD_SIZE: f64 = 320.0;
pub const PREFS_FILE: &str = "gesture-control.json";
pub const START_TIMEOUT_MS: u64 = 30_000;
pub const STOP_HOTKEY: &str = "CommandOrControl+Alt+G";
pub const TELEMETRY_MIN_MS: f64 = 80.0;
pub const REACH: [&str; 3] = ["small", "medium", "large"];
pub const MOTOR_ACTIONS: [&str; 8] = [
    "taskview", "forward", "desktop", "screenshot", "back", "playpause", "vol_up", "vol_down",
];
pub const MODES: [&str; 8] = ["none", "arming", "hover", "press", "right", "scroll", "wheel", "volume"];

pub fn default_prefs() -> Value {
    json!({ "reach": "medium", "naturalScroll": true })
}

/// Keeps only known fields with valid types; everything else comes from `base`.
pub fn sanitize_prefs(raw: &Value, base: &Value) -> Value {
    let mut out: Map<String, Value> = match base {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    if let Some(obj) = raw.as_object() {
        if let Some(reach) = obj.get("reach").and_then(Value::as_str) {
            if REACH.contains(&reach) {
                out.insert("reach".to_string(), json!(reach));
            }
        }
        if let Some(scroll) = obj.get("naturalScroll").and_then(Value::as_bool) {
            out.insert("naturalScroll".to_string(), json!(scroll));
        }
    }
    Value::Object(out)
}

fn num(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

fn unit(v: &Value) -> f64 {
    let n = num(v);
    if n.is_finite() { clamp(n, 0.0, 1.0) } else { f64::NAN }
}

fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// `Math.round`: halves go towards +Infinity.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Keeps JSON looking like `JSON.stringify`: integral numbers stay integers.
fn json_num(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.0e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// What the HUD sends about the camera frame: only known fields, bounded.
pub fn sanitize_telemetry(d: &Value) -> Value {
    let Some(obj) = d.as_object() else { return Value::Null };
    let points = match obj.get("points").and_then(Value::as_array) {
        Some(list)
            if list.len() == 42
                && list.iter().all(|v| v.as_f64().map(f64::is_finite).unwrap_or(false)) =>
        {
            Value::Array(list.clone())
        }
        _ => Value::Null,
    };
    let box_value = obj
        .get("box")
        .and_then(Value::as_object)
        .and_then(|b| {
            let x = b.get("x")?.as_f64()?;
            let y = b.get("y")?.as_f64()?;
            let w = b.get("w")?.as_f64()?;
            let h = b.get("h")?.as_f64()?;
            if [x, y, w, h].iter().all(|v| v.is_finite()) {
                Some(json!({ "x": json_num(x), "y": json_num(y), "w": json_num(w), "h": json_num(h) }))
            } else {
                None
            }
        })
        .unwrap_or(Value::Null);
    let mode = obj
        .get("mode")
        .and_then(Value::as_str)
        .filter(|m| MODES.contains(m))
        .unwrap_or("none");
    let pinch = unit(obj.get("pinch").unwrap_or(&Value::Null));
    let pinch = if pinch.is_finite() { pinch } else { 0.0 };
    let raw_fps = num(obj.get("fps").unwrap_or(&Value::Null));
    let raw_fps = if raw_fps == 0.0 || !raw_fps.is_finite() { 0.0 } else { raw_fps };
    let fps = js_round(raw_fps).min(120.0).max(0.0);
    let raw_infer = num(obj.get("inferMs").unwrap_or(&Value::Null));
    let raw_infer = if raw_infer == 0.0 || !raw_infer.is_finite() { 0.0 } else { raw_infer };
    let infer_ms = js_round(raw_infer).min(10000.0).max(0.0);
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.chars().take(40).collect::<String>())
        .unwrap_or_default();
    let raw_action_at = num(obj.get("actionAt").unwrap_or(&Value::Null));
    let action_at = if raw_action_at.is_finite() { raw_action_at } else { 0.0 };
    json!({
        "mode": mode,
        "points": points,
        "box": box_value,
        "pinch": json_num(pinch),
        "fps": json_num(fps),
        "inferMs": json_num(infer_ms),
        "action": action,
        "actionAt": json_num(action_at),
    })
}

/// The part of GestureControl that is not tied to an Electron window.
pub struct GestureControl {
    prefs_path: PathBuf,
    prefs: Value,
    phase: String, // "off" | "starting" | "running"
    error: String,
    delegate: String,
}

impl GestureControl {
    pub fn new(user_data_dir: &Path) -> Self {
        let prefs_path = user_data_dir.join(PREFS_FILE);
        let prefs = read_prefs(&prefs_path);
        Self {
            prefs_path,
            prefs,
            phase: "off".to_string(),
            error: String::new(),
            delegate: String::new(),
        }
    }

    pub fn get_state(&self) -> Value {
        json!({
            "phase": self.phase.clone(),
            "prefs": self.prefs.clone(),
            "error": self.error.clone(),
            "delegate": self.delegate.clone(),
        })
    }

    pub fn prefs(&self) -> &Value {
        &self.prefs
    }

    pub fn phase(&self) -> &str {
        &self.phase
    }

    /// The JS creates a transparent HUD window here; that window (camera,
    /// MediaPipe, gesture machine) is Electron/renderer work and is not ported.
    pub fn start(&mut self, is_locked: bool) -> Value {
        if self.phase != "off" {
            return self.get_state();
        }
        if is_locked {
            self.error = "Unlock Fonix first.".to_string();
            return self.get_state();
        }
        // Same message the JS uses when robotjs cannot be loaded.
        self.error = "Mouse control is not available on this PC.".to_string();
        self.get_state()
    }

    pub fn stop(&mut self, error: &str) -> Value {
        self.phase = "off".to_string();
        self.delegate.clear();
        self.error = error.to_string();
        self.get_state()
    }

    /// Face Lock engaged.
    pub fn handle_lock(&mut self) {
        if self.phase != "off" {
            self.stop("");
        }
    }

    pub fn shutdown(&mut self) {
        self.stop("");
    }

    pub fn set_prefs(&mut self, patch: &Value) -> Value {
        self.prefs = sanitize_prefs(patch, &self.prefs);
        self.save_prefs();
        self.get_state()
    }

    fn save_prefs(&self) {
        let text = serde_json::to_string_pretty(&self.prefs).unwrap_or_else(|_| "{}".to_string());
        if let Err(err) = fs::write(&self.prefs_path, text) {
            eprintln!("[Gesture] could not save settings: {err}");
        }
    }
}

fn read_prefs(path: &Path) -> Value {
    let Ok(text) = fs::read_to_string(path) else { return default_prefs() };
    match serde_json::from_str::<Value>(&text) {
        Ok(raw) => sanitize_prefs(&raw, &default_prefs()),
        Err(_) => default_prefs(),
    }
}
