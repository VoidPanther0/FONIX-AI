// Port of FONIX-GEN1/Fonix/main/ipc/world-feed-handlers.js.
// The cached news fetch is not ported yet.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    channel
        .starts_with("world-feed:")
        .then(|| json!({ "ok": false, "error": "world feed service not ported" }))
}
