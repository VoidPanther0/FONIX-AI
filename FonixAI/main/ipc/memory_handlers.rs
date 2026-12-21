// Port of FONIX-GEN1/Fonix/main/ipc/memory-handlers.js.
// The memory engine is not ported yet: answer the exact envelope the Electron
// handler returns when its service is missing, so the renderer falls back.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    channel.starts_with("memory:").then(|| {
        json!({ "ok": false, "enabled": false, "reason": "not_initialised" })
    })
}
