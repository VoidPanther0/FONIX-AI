// Port of FONIX-GEN1/Fonix/main/ipc/subagent-handlers.js.
// The subagent manager is not ported yet, but the Agent Town panel must open
// cleanly: read-only channels answer the manager's empty snapshot, and the
// channels that would start work say so honestly.

use serde_json::{json, Value};

const PROVIDERS: [&str; 6] = ["gemini", "openrouter", "openai", "groq", "grok", "nvidia"];

pub fn handle(channel: &str) -> Option<Value> {
    if !channel.starts_with("subagents:") {
        return None;
    }
    Some(match channel {
        "subagents:list" => json!({
            "ok": true,
            "result": {
                "profiles": [],
                "runs": [],
                "keys": PROVIDERS
                    .iter()
                    .map(|p| (p.to_string(), json!(false)))
                    .collect::<serde_json::Map<String, Value>>(),
            },
        }),
        "subagents:result" => json!({ "ok": true, "result": null }),
        "subagents:cancel" => json!({ "ok": true, "result": { "cancelled": false } }),
        _ => json!({ "ok": false, "error": "subagent_manager_unavailable" }),
    })
}
