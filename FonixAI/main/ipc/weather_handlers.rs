// Port of FONIX-GEN1/Fonix/main/ipc/weather-handlers.js.
// The MET Norway fetch/cache is not ported yet.

use serde_json::{json, Value};

pub fn handle(channel: &str) -> Option<Value> {
    (channel == "weather:get").then(|| json!({ "ok": false, "error": "weather service not ported" }))
}
