// Port of FONIX-GEN1/Fonix/services/push-to-talk.js.
// Preference file, shortcut state and gesture wiring (via push_to_talk_keys
// and push_to_talk_gesture). The Windows RegisterHotKey helper process is
// not ported, so the helper status reports an error instead of getting ready.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::push_to_talk_gesture::PttGesture;
use super::push_to_talk_keys::{default_shortcut as key_default, fallback_shortcut, legacy_default_shortcut, same_shortcut, validate_shortcut};

pub const MODES: [&str; 2] = ["conversation", "ptt"];
pub const READY_TIMEOUT_MS: u64 = 20_000;
pub const MAX_RESTARTS: u32 = 3;
/// Another app already owns the shortcut.
pub const ERROR_HOTKEY_TAKEN: i64 = 1409;
/// The lone key types a letter on this keyboard.
pub const ERROR_TYPES_LETTER: i64 = -2;
/// v2: the shortcut is only stored when the user chose one; null = default.
pub const PREFS_VERSION: i64 = 2;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone)]
struct PttPrefs {
    mode: String,
    custom: Option<Value>,
}

pub struct PushToTalk {
    file: PathBuf,
    prefs: PttPrefs,
    default_blocked: Option<String>,
    status_state: String,
    status_error: Option<String>,
    recording: bool,
    window_present: bool,
    locked: bool,
    gesture: PttGesture,
    restarts: u32,
    /// Host hook: (start, shortcut). Starts/stops the native hotkey listener.
    helper_hook: Option<Box<dyn Fn(bool, &Value) + Send + Sync>>,
}

impl PushToTalk {
    pub fn new(user_data_dir: &Path) -> Self {
        let file = user_data_dir.join("push-to-talk.json");
        let prefs = load_prefs(&file);
        Self {
            file,
            prefs,
            default_blocked: None,
            status_state: "off".to_string(),
            status_error: None,
            recording: false,
            window_present: false,
            locked: false,
            gesture: PttGesture::new(),
            restarts: 0,
            helper_hook: None,
        }
    }

    /// The host provides the native hotkey listener (RegisterHotKey).
    pub fn set_helper_hook(&mut self, hook: Box<dyn Fn(bool, &Value) + Send + Sync>) {
        self.helper_hook = Some(hook);
    }

    /// When the gesture timers should next fire, if any.
    pub fn next_deadline(&self) -> Option<u64> {
        self.gesture.next_deadline()
    }

    /// The host sets status from the hotkey listener (ready / error).
    pub fn set_status_external(&mut self, state: &str, error: Option<&str>) {
        self.set_status(state, error);
    }

    pub fn mode(&self) -> &str {
        &self.prefs.mode
    }

    /// This PC's default: the key below Esc, or Ctrl + Space where it types a letter.
    pub fn default_shortcut(&self) -> Value {
        let base = if self.default_blocked.is_some() { fallback_shortcut() } else { key_default() };
        let checked = validate_shortcut(&base);
        checked.get("shortcut").cloned().unwrap_or(base)
    }

    /// The shortcut in force: the user's choice, else the default.
    pub fn shortcut(&self) -> Value {
        self.prefs.custom.clone().unwrap_or_else(|| self.default_shortcut())
    }

    pub fn state(&self) -> Value {
        let shortcut = self.shortcut();
        json!({
            "mode": self.prefs.mode,
            "shortcut": {
                "code": shortcut.get("code").cloned().unwrap_or(Value::Null),
                "mods": shortcut.get("mods").cloned().unwrap_or(Value::Null),
                "label": shortcut.get("label").cloned().unwrap_or(Value::Null),
            },
            "defaultLabel": self.default_shortcut().get("label").cloned().unwrap_or(Value::Null),
            "defaultBlockedBy": self.default_blocked,
            "supported": { "shortcut": supported_platform() },
            "status": { "state": self.status_state, "error": self.status_error },
        })
    }

    pub fn set_prefs(&mut self, patch: &Value) -> Value {
        if !patch.is_object() {
            return json!({ "ok": false, "code": "bad_request", "state": self.state() });
        }
        let mut changed_shortcut = false;
        if let Some(mode) = patch.get("mode") {
            let Some(mode) = mode.as_str() else {
                return json!({ "ok": false, "code": "bad_mode", "state": self.state() });
            };
            if !MODES.contains(&mode) {
                return json!({ "ok": false, "code": "bad_mode", "state": self.state() });
            }
            self.prefs.mode = mode.to_string();
        }
        if let Some(shortcut) = patch.get("shortcut") {
            let before = self.shortcut().get("label").cloned().unwrap_or(Value::Null);
            if shortcut.as_str() == Some("default") {
                self.prefs.custom = None;
            } else {
                let checked = validate_shortcut(shortcut);
                if checked["ok"] != Value::Bool(true) {
                    return json!({
                        "ok": false,
                        "code": checked["code"],
                        "message": checked["message"],
                        "state": self.state(),
                    });
                }
                self.prefs.custom = checked.get("shortcut").cloned();
            }
            changed_shortcut = self.shortcut().get("label").cloned().unwrap_or(Value::Null) != before;
        }
        self.save();
        if changed_shortcut {
            self.restarts = 0;
            self.stop_helper(false);
        }
        self.sync();
        json!({ "ok": true, "state": self.state() })
    }

    pub fn set_recording(&mut self, active: bool) {
        self.recording = active;
        self.sync();
    }

    pub fn set_window_present(&mut self, present: bool) {
        self.window_present = present;
        self.sync();
    }

    /// Face Lock: no gesture is forwarded except the release.
    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    pub fn shutdown(&mut self) {
        self.stop_helper(false);
    }

    fn wanted(&self) -> bool {
        supported_platform() && self.prefs.mode == "ptt" && !self.recording && self.window_present
    }

    fn sync(&mut self) {
        if self.wanted() {
            self.start_helper();
        } else {
            self.stop_helper(false);
        }
    }

    fn set_status(&mut self, state: &str, error: Option<&str>) {
        if self.status_state == state && self.status_error.as_deref() == error {
            return;
        }
        self.status_state = state.to_string();
        self.status_error = error.map(str::to_string);
    }

    fn start_helper(&mut self) {
        let Some(hook) = &self.helper_hook else {
            // shortcut: no native hotkey listener in this host.
            self.set_status("error", Some("helper"));
            return;
        };
        hook(true, &self.shortcut());
        self.set_status("starting", None);
    }

    fn stop_helper(&mut self, keep_status: bool) {
        self.gesture.reset();
        if let Some(hook) = &self.helper_hook {
            hook(false, &Value::Null);
        }
        if !keep_status {
            let state = if self.wanted() { "starting" } else { "off" };
            self.set_status(state, None);
        }
    }

    /// The helper's "ready" / "hk" lines.
    pub fn on_helper_message(&mut self, msg: &Value) {
        if msg.get("ev").and_then(Value::as_str) == Some("ready") {
            if msg.get("ok").and_then(Value::as_i64).unwrap_or(0) == 1 {
                let delay = msg.get("delay").and_then(Value::as_f64).unwrap_or(0.0);
                let interval = msg.get("interval").and_then(Value::as_f64).unwrap_or(0.0);
                self.gesture.set_timing(delay, interval);
                self.restarts = 0;
                self.set_status("ready", None);
            } else if msg.get("error").and_then(Value::as_i64) == Some(ERROR_TYPES_LETTER) {
                let ch = msg.get("ch").and_then(Value::as_str).unwrap_or("").to_string();
                self.on_types_letter(&ch);
            } else {
                let taken = msg.get("error").and_then(Value::as_i64) == Some(ERROR_HOTKEY_TAKEN);
                self.set_status("error", Some(if taken { "taken" } else { "register" }));
            }
            return;
        }
        if msg.get("ev").and_then(Value::as_str) == Some("hk") {
            let _ = self.gesture.hotkey(now_ms());
        }
    }

    /// The lone key types a letter on this keyboard. Default -> silently Ctrl+Space,
    /// the user's own choice -> a clear error.
    pub fn on_types_letter(&mut self, ch: &str) {
        if self.prefs.custom.is_none() && self.default_blocked.is_none() {
            self.default_blocked = Some(if ch.is_empty() { "?".to_string() } else { ch.to_string() });
            self.restarts = 0;
            self.stop_helper(false);
            self.sync();
            return;
        }
        self.set_status("error", Some("letter"));
    }

    /// A hotkey repeat arrived: returns the `ptt:event` payloads to send.
    pub fn gesture_hotkey(&mut self, at_ms: u64) -> Vec<Value> {
        let events = self.gesture.hotkey(at_ms);
        self.event_payloads(&events, at_ms)
    }

    /// Timers are due: returns the `ptt:event` payloads to send.
    pub fn gesture_tick(&mut self, at_ms: u64) -> Vec<Value> {
        let events = self.gesture.tick(at_ms);
        self.event_payloads(&events, at_ms)
    }

    fn event_payloads(&self, events: &[&str], at_ms: u64) -> Vec<Value> {
        events
            .iter()
            .filter(|kind| !(self.locked && **kind != "release"))
            .filter(|_| self.window_present)
            .map(|kind| json!({ "type": kind, "at": at_ms }))
            .collect()
    }

    fn save(&self) {
        if let Some(dir) = self.file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let custom = self.prefs.custom.as_ref().map(|shortcut| {
            json!({
                "code": shortcut.get("code").cloned().unwrap_or(Value::Null),
                "mods": shortcut.get("mods").cloned().unwrap_or(Value::Null),
            })
        });
        let doc = json!({ "v": PREFS_VERSION, "mode": self.prefs.mode, "shortcut": custom });
        if let Ok(text) = serde_json::to_string_pretty(&doc) {
            let _ = fs::write(&self.file, text);
        }
    }
}

pub fn supported_platform() -> bool {
    cfg!(windows)
}

fn load_prefs(file: &Path) -> PttPrefs {
    let defaults = PttPrefs { mode: "conversation".to_string(), custom: None };
    let raw = match fs::read_to_string(file) {
        Ok(raw) => raw,
        Err(_) => return defaults,
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return defaults;
    };
    // v1 wrote the shortcut every time: the old default there means no choice.
    let old_default = doc.get("v").and_then(Value::as_i64) != Some(PREFS_VERSION)
        && doc
            .get("shortcut")
            .map(|shortcut| same_shortcut(shortcut, &legacy_default_shortcut()))
            .unwrap_or(false);
    let checked = doc
        .get("shortcut")
        .filter(|value| truthy(value))
        .filter(|_| !old_default)
        .map(validate_shortcut);
    let mode = doc
        .get("mode")
        .and_then(Value::as_str)
        .filter(|mode| MODES.contains(mode))
        .unwrap_or("conversation")
        .to_string();
    let custom = checked.and_then(|checked| {
        if checked["ok"] == Value::Bool(true) { checked.get("shortcut").cloned() } else { None }
    });
    PttPrefs { mode, custom }
}

fn truthy(value: &Value) -> bool {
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

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fonix-ptt-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_are_conversation_and_the_single_key() {
        let dir = temp_dir("defaults");
        let ptt = PushToTalk::new(&dir);
        assert_eq!(ptt.mode(), "conversation");
        let state = ptt.state();
        assert_eq!(state["shortcut"]["code"], "Backquote");
        assert_eq!(state["mode"], "conversation");
        assert_eq!(state["status"]["state"], "off");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prefs_round_trip_through_the_file() {
        let dir = temp_dir("roundtrip");
        let mut ptt = PushToTalk::new(&dir);
        let reply = ptt.set_prefs(&json!({ "mode": "ptt", "shortcut": { "code": "Space", "mods": ["ctrl"] } }));
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["state"]["shortcut"]["label"], "Ctrl + Space");
        let reopened = PushToTalk::new(&dir);
        assert_eq!(reopened.mode(), "ptt");
        assert_eq!(reopened.shortcut()["label"], "Ctrl + Space");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_patches_are_refused() {
        let dir = temp_dir("bad");
        let mut ptt = PushToTalk::new(&dir);
        assert_eq!(ptt.set_prefs(&json!({ "mode": "shout" }))["code"], "bad_mode");
        assert_eq!(ptt.set_prefs(&json!({ "shortcut": { "code": "KeyC", "mods": ["ctrl"] } }))["code"], "needs_two");
        assert_eq!(ptt.set_prefs(&json!("nope"))["code"], "bad_request");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_old_default_means_the_user_chose_nothing() {
        let dir = temp_dir("legacy");
        fs::write(
            dir.join("push-to-talk.json"),
            r#"{ "mode": "ptt", "shortcut": { "code": "Space", "mods": ["ctrl", "alt"] } }"#,
        )
        .unwrap();
        let ptt = PushToTalk::new(&dir);
        assert_eq!(ptt.mode(), "ptt");
        assert_eq!(ptt.shortcut()["code"], "Backquote");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_letter_typing_default_falls_back_to_ctrl_space() {
        let dir = temp_dir("letter");
        let mut ptt = PushToTalk::new(&dir);
        ptt.on_types_letter("ذ");
        assert_eq!(ptt.state()["defaultBlockedBy"], "ذ");
        assert_eq!(ptt.shortcut()["label"], "Ctrl + Space");
        let _ = fs::remove_dir_all(&dir);
    }
}
