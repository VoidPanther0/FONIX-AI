// Port of FONIX-GEN1/Fonix/main/ipc/routine-handlers.js.
// The routine engine is not ported yet: same engine-unavailable envelope.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    channel
        .starts_with("routines:")
        .then(|| json!({ "ok": false, "error": "routine_engine_unavailable" }))
}
