// Port of FONIX-GEN1/Fonix/main/ipc/tutorial-handlers.js.
// The tutorial videos are not shipped in this host, so both channels answer
// like the Electron handler does when the media file is missing.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    match channel {
        "tutorial-video:info" => Some(json!({ "ok": false, "available": false })),
        "tutorial-video:open-external" => Some(json!({ "ok": false, "error": "unknown_video" })),
        _ => None,
    }
}
