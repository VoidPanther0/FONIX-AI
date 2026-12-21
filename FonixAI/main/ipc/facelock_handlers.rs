// Port of FONIX-GEN1/Fonix/main/ipc/facelock-handlers.js.
// Face Lock (camera + face mesh + onnx model) is not ported: report it as
// unsupported rather than pretending to lock. No fake security.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    match channel {
        // Read-only status, every window may ask.
        "facelock:status" => {
            Some(json!({ "supported": false, "enabled": false, "locked": false }))
        }
        other if other.starts_with("facelock:") => Some(json!({ "ok": false, "reason": "unavailable" })),
        _ => None,
    }
}
