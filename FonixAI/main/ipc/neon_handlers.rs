// Port of FONIX-GEN1/Fonix/main/ipc/neon-handlers.js.
// No Neon services are configured in this host, so every channel answers the
// same `{ ok, data?, error? }` contract with the services off.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    if !channel.starts_with("neon:") {
        return None;
    }
    Some(match channel {
        "neon:status" => json!({
            "ok": true,
            "data": {
                "postgres": false,
                "auth": false,
                "aiGateway": false,
                "functions": false,
                "realtime": false,
                "branch": null,
                "database": null,
            },
        }),
        // Auth config is a URL pair when configured; null keeps the UI signed out.
        "neon:auth-config" | "neon:auth-session" | "neon:auth-verify" => {
            json!({ "ok": true, "data": null })
        }
        "neon:ai-models" => json!({ "ok": true, "data": [] }),
        _ => json!({ "ok": false, "error": "neon_not_configured", "status": null }),
    })
}
