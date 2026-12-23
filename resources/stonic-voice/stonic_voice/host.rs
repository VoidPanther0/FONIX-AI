//! Engine se app (main process) ko khabar: stdout par ek JSON line.
//!
//!     {"event": "ready", "port": 51234}
//!     {"event": "screen", "phase": "start"}
//!
//! App (electron/services/voice-beta-manager.js) engine ka stdout line ba line
//! parhta hai. Jo line JSON nahi (kisi library ka chhapa hua kuch) wo wahan
//! nazar-andaz hoti hai, is liye yahan har khabar poori ek line mein jati hai.

use std::io::Write;
use std::sync::Mutex;

use serde_json::{Map, Value};

static LOCK: Mutex<()> = Mutex::new(());

/// Emit one JSON line to stdout: `{"event": event, **fields}`.
///
/// If `fields` is an object containing `"event"`, it overrides `event`
/// (same as Python's `{"event": event, **fields}`).
pub fn emit(event: &str, fields: Value) {
    let mut obj = Map::new();
    obj.insert("event".to_string(), Value::String(event.to_string()));
    if let Value::Object(extra) = fields {
        for (k, v) in extra {
            obj.insert(k, v);
        }
    }
    let line = match serde_json::to_string(&Value::Object(obj)) {
        Ok(s) => s + "\n",
        Err(_) => return,
    };
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // app ja chuki (pipe band): khabar sunne wala koi nahi
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}
