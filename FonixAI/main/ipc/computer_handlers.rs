// Port of FONIX-GEN1/Fonix/main/ipc/computer-handlers.js.
// The computer-use manager is not ported yet: same manager-unavailable envelope.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    channel
        .starts_with("computer:")
        .then(|| json!({ "ok": false, "error": "Computer manager not initialised" }))
}
