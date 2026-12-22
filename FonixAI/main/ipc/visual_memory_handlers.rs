// Port of FONIX-GEN1/Fonix/main/ipc/visual-memory-handlers.js, wired to the real
// service (services/visual-memory/service.rs) instead of a not-initialised stub.

use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{json, Map, Value};

use super::file_memory_handlers;
use crate::services::visual_memory::service::VisualMemoryService;

static SERVICE: OnceLock<Mutex<VisualMemoryService>> = OnceLock::new();

fn service() -> &'static Mutex<VisualMemoryService> {
    SERVICE.get_or_init(|| {
        let mut service = VisualMemoryService::new(
            file_memory_handlers::create_file_memory(),
            crate::data_dir().join("Faces"),
            file_memory_handlers::owner_provider(),
        );
        service.set_log(Arc::new(|level, line| println!("[{level}] {line}")));
        Mutex::new(service)
    })
}

fn text<'a>(arg: &'a Value, key: &str) -> &'a str {
    arg.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Electron: Number(p.side) > 0 ? Math.min(800, Number(p.side)) : undefined.
fn side(arg: &Value) -> Option<usize> {
    let value = arg.get("side").and_then(Value::as_f64).unwrap_or(0.0);
    (value > 0.0).then(|| value.min(800.0) as usize)
}

/// 40 MB ki tasveer base64 mein ~54 MB.
const MAX_IMAGE_CHARS: usize = 56 * 1024 * 1024;

/// Electron imageArg: only clipboard / a path / small base64 data.
fn image_arg(raw: Option<&Value>) -> Value {
    let Some(src) = raw.and_then(Value::as_object) else {
        return json!({});
    };
    if src.get("clipboard") == Some(&Value::Bool(true)) {
        return json!({ "clipboard": true });
    }
    if let Some(path) = src.get("path").and_then(Value::as_str).filter(|path| !path.is_empty()) {
        return json!({ "path": path.chars().take(1024).collect::<String>() });
    }
    if let Some(data) = src.get("data").and_then(Value::as_str).filter(|data| data.len() <= MAX_IMAGE_CHARS) {
        return json!({ "data": data });
    }
    json!({})
}

pub fn handle(channel: &str, args: &[Value]) -> Option<Value> {
    if !channel.starts_with("visual-memory:") {
        return None;
    }
    let arg = args.first().cloned().unwrap_or_else(|| json!({}));
    let arg = if arg.is_object() { arg } else { json!({}) };
    let _gate = file_memory_handlers::gate();
    let mut service = service().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    Some(match channel {
        "visual-memory:status" => service.status(),
        "visual-memory:photos" => service.list_photos(),
        "visual-memory:thumb" => service.thumbnail(text(&arg, "path"), side(&arg)),
        "visual-memory:open" => service.open_photo(text(&arg, "path")),
        "visual-memory:save" => {
            let mut input = arg.clone();
            if let Value::Object(map) = &mut input {
                map.insert("image".to_string(), image_arg(arg.get("image")));
            }
            service.save_photo(&input)
        }
        "visual-memory:update" => {
            let mut patch = Map::new();
            for key in ["description", "body"] {
                if let Some(value) = arg.get(key).and_then(Value::as_str) {
                    patch.insert(key.to_string(), json!(value));
                }
            }
            service.update_photo(text(&arg, "path"), &Value::Object(patch))
        }
        "visual-memory:forget" => service.forget_photo(text(&arg, "path")),
        "visual-memory:face-status" => service.face_status(),
        "visual-memory:face-enroll" => service.enroll_face(&arg, arg.get("photo")),
        "visual-memory:face-photo" => service.face_photo(side(&arg)),
        "visual-memory:face-identify" => {
            service.identify(arg.get("frames").unwrap_or(&Value::Null))
        }
        "visual-memory:face-forget" => service.forget_face(),
        "visual-memory:face-rename" => service.rename_face(text(&arg, "name")),
        _ => json!({ "ok": false, "error": "unknown_channel" }),
    })
}
