// Port of FONIX-GEN1/Fonix/main/ipc/file-memory-handlers.js.
// The file-memory service is not ported yet: same missing-service envelope.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    channel.starts_with("file-memory:").then(|| {
        json!({ "ok": false, "enabled": false, "reason": "not_initialised" })
    })
}
