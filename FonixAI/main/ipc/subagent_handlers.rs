// Port of FONIX-GEN1/Fonix/main/ipc/subagent-handlers.js.
// The subagent manager is not ported yet: same manager-unavailable envelope.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    channel
        .starts_with("subagents:")
        .then(|| json!({ "ok": false, "error": "subagent_manager_unavailable" }))
}
