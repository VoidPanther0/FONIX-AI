// Port of FONIX-GEN1/Fonix/main/ipc/memory-handlers.js.
//
// Routes every `memory:*` channel to the one MemoryService. The service is
// created on first use (the Rust app has no boot-time service registry) and
// every answer is an object; a broken memory never takes the app down.

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::services::memory::db;
use crate::services::memory::service::MemoryService;

fn service() -> &'static Mutex<MemoryService> {
    static SERVICE: OnceLock<Mutex<MemoryService>> = OnceLock::new();
    SERVICE.get_or_init(|| {
        Mutex::new(MemoryService::new(Some(crate::data_dir().join("memory-core")), "local", None, true))
    })
}

pub fn handle(channel: &str, args: &[Value]) -> Option<Value> {
    if !channel.starts_with("memory:") {
        return None;
    }
    let payload = args.first().cloned().unwrap_or_else(|| json!({}));
    let payload = if payload.is_object() { payload } else { json!({}) };
    Some(call(channel, &payload))
}

fn call(channel: &str, p: &Value) -> Value {
    let guard = service().lock();
    let mut svc = match guard {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    // First use opens the file; later calls are no-ops.
    let _ = svc.ensure_mut();

    let number = |key: &str| p.get(key).and_then(Value::as_i64).unwrap_or(0);
    let flag = |key: &str| p.get(key).and_then(Value::as_bool).unwrap_or(false);
    let empty = json!({});

    match channel {
        "memory:status" => svc.status(),
        "memory:append-turns" => svc.append_turns(p),
        "memory:session-ended" => svc.session_ended(p),
        "memory:set-busy" => {
            svc.set_busy(flag("busy"));
            json!({ "ok": true })
        }
        "memory:remember" => svc.remember(p),
        "memory:forget-query" => svc.forget_by_query(p),
        "memory:follow-up" => svc.follow_up(p),
        "memory:recall" => svc.recall(p),
        "memory:recall-pack" => svc.recall_pack(p),
        "memory:recall-finish" => svc.recall_finish(p),
        "memory:recall-usage" => svc.recall_usage(p),
        "memory:context" => svc.context_block(p),
        "memory:due" => svc.due_intentions(p),
        "memory:list" => svc.list_memories(p),
        "memory:detail" => svc.memory_detail(number("id")),
        "memory:update" => svc.update_memory(number("id"), p.get("patch").unwrap_or(&empty)),
        "memory:pin" => svc.set_pinned(number("id"), flag("pinned")),
        "memory:forget" => svc.forget_memory(number("id"), flag("hard")),
        "memory:intentions" => svc.list_intentions(p),
        "memory:intention-add" => svc.add_intention(p),
        "memory:intention-resolve" => svc.resolve_intention(number("id"), p.get("status").and_then(Value::as_str).unwrap_or("done")),
        "memory:sessions" => svc.list_sessions(p),
        "memory:session-turns" => {
            let key = p.get("sessionKey").and_then(Value::as_str).unwrap_or("");
            svc.session_turns(key, p)
        }
        "memory:set-paused" => svc.set_paused(flag("paused")),
        "memory:set-digest" => svc.set_digest_enabled(flag("enabled")),
        "memory:backup" => svc.backup(),
        "memory:export" => {
            let file = p.get("file").and_then(Value::as_str).map(std::path::PathBuf::from).unwrap_or_else(|| {
                let stamp = db::stamp(crate::services::memory::store::now_ms());
                crate::documents_dir().join(format!("stonic-memory-{}-{}-{}.json", &stamp[0..4], &stamp[4..6], &stamp[6..8]))
            });
            svc.export_to(&file)
        }
        "memory:character-event" => svc.character_event(p),
        "memory:character-events" => svc.character_events(p),
        // There is no renderer-side LLM relay in this build; the digest is off.
        "memory:llm-ready" => json!({ "ok": true }),
        "memory:llm-reply" => json!({ "ok": false }),
        _ => json!({ "ok": false, "reason": "unknown" }),
    }
}
