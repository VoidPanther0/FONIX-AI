// Port of FONIX-GEN1/Fonix/main/ipc/awareness-handlers.js.
// The awareness manager is not ported yet: same manager-unavailable envelope.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    channel
        .starts_with("awareness:")
        .then(|| json!({ "ok": false, "error": "Awareness manager not initialised" }))
}
