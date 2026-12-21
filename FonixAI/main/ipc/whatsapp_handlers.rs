// Port of FONIX-GEN1/Fonix/main/ipc/whatsapp-handlers.js.
// Synthetic keyboard input is not available in the Rust host yet.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    matches!(channel, "keyboard-press" | "keyboard-type").then(|| {
        json!({ "ok": false, "error": "keyboard injection is not available in the Rust host yet" })
    })
}
