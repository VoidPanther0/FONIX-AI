// Port of FONIX-GEN1/Fonix/main/ipc/neon-handlers.js, wired to the neon
// services (services/neon/). Every channel keeps the `{ ok, data?, error? }`
// contract; services that need an HTTP client report their honest error.

use serde_json::{json, Value};

use crate::services::neon::{ai, auth, functions, index};

fn error_message(error: &str) -> String {
    let text = if error.is_empty() { "unknown error" } else { error };
    text.chars().take(300).collect()
}

fn ok(data: Value) -> Value {
    json!({ "ok": true, "data": data })
}

fn err(error: String) -> Value {
    json!({ "ok": false, "error": error_message(&error), "status": null })
}

pub fn handle(channel: &str, args: &[Value]) -> Option<Value> {
    if !channel.starts_with("neon:") {
        return None;
    }
    let arg = args.first().cloned().unwrap_or(Value::Null);
    Some(match channel {
        "neon:status" => ok(index::status()),
        "neon:auth-config" => ok(auth::auth_config()),
        "neon:auth-session" => match auth::get_session(arg.as_str()) {
            Ok(data) => ok(data),
            Err(error) => err(error),
        },
        "neon:auth-verify" => match auth::verify_token(arg.as_str().unwrap_or("")) {
            Ok(data) => ok(data),
            Err(error) => err(error),
        },
        "neon:ai-models" => match ai::list_models() {
            Ok(data) => ok(data),
            Err(error) => err(error),
        },
        "neon:ai-chat" => match ai::chat(&arg) {
            Ok(data) => ok(data),
            Err(error) => err(error),
        },
        "neon:function-call" => {
            let slug = arg.get("slug").and_then(Value::as_str).unwrap_or("");
            match functions::call(slug, &arg) {
                Ok(data) => ok(data),
                Err(error) => err(error),
            }
        }
        _ => json!({ "ok": false, "error": "unknown_channel", "status": null }),
    })
}
