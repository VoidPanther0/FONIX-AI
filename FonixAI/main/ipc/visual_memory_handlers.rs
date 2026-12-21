// Port of FONIX-GEN1/Fonix/main/ipc/visual-memory-handlers.js.
// The photo/face stores are not ported yet.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    channel
        .starts_with("visual-memory:")
        .then(|| json!({ "ok": false, "error": "Visual memory not initialised" }))
}
