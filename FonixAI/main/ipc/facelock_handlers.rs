// Port of FONIX-GEN1/Fonix/main/ipc/facelock-handlers.js.
// Wired to the real manager (services/facelock_manager.rs). Face Lock still has
// no secure store (only NoStore implements FaceLockStore), so every channel
// answers honestly: status reports supported:false and enroll/change-pin/
// verify-* never claim success. No fake security.

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::services::facelock_manager::{FaceLockManager, NoStore};

static MANAGER: OnceLock<Mutex<FaceLockManager>> = OnceLock::new();

fn manager() -> &'static Mutex<FaceLockManager> {
    MANAGER.get_or_init(|| {
        Mutex::new(FaceLockManager::new(&crate::data_dir(), Box::new(NoStore)))
    })
}

pub fn handle(channel: &str, args: &[Value]) -> Option<Value> {
    if !channel.starts_with("facelock:") {
        return None;
    }
    let arg = args.first().cloned().unwrap_or_else(|| json!({}));
    let text = |key: &str| arg.get(key).and_then(Value::as_str).unwrap_or("");
    let mut mgr = manager().lock().unwrap_or_else(|e| e.into_inner());
    Some(match channel {
        // Read-only status, every window may ask.
        "facelock:status" => mgr.status(),
        "facelock:lock-now" => json!({ "ok": mgr.lock("manual"), "status": mgr.status() }),
        "facelock:verify-face" => mgr.verify_face(
            arg.get("embeddings").unwrap_or(&Value::Null),
            arg.get("purpose").and_then(Value::as_str),
        ),
        "facelock:verify-pin" => mgr.verify_pin(text("pin"), arg.get("purpose").and_then(Value::as_str)),
        "facelock:enroll" => mgr.enroll(
            arg.get("templates").unwrap_or(&Value::Null),
            text("pin"),
            arg.get("ticket").and_then(Value::as_str),
        ),
        "facelock:change-pin" => {
            mgr.change_pin(text("pin"), arg.get("ticket").and_then(Value::as_str))
        }
        "facelock:disable" => mgr.disable(arg.get("ticket").and_then(Value::as_str)),
        _ => json!({ "ok": false, "reason": "unsupported" }),
    })
}
