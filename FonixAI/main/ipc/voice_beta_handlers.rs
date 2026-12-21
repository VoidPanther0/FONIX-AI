// Port of FONIX-GEN1/Fonix/main/ipc/voice-beta-handlers.js.
// The Voice Beta engine is not ported yet. Reminders are plain file reads and
// are ported already (services/voice_reminders.rs).

use serde_json::{json, Value};

use crate::services::voice_reminders;

pub fn handle(channel: &str) -> Option<Value> {
    if !channel.starts_with("voice-beta:") {
        return None;
    }
    if channel == "voice-beta:reminders" {
        return Some(voice_reminders::read_reminders());
    }
    Some(json!({
        "ok": false,
        "code": "not_ready",
        "message": "Voice Beta manager not initialised",
    }))
}
