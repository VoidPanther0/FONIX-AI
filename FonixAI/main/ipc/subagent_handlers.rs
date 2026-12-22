// Port of FONIX-GEN1/Fonix/main/ipc/subagent-handlers.js, wired to the real
// manager (services/subagents.rs) instead of a manager-unavailable stub.

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::services::subagents::{self, FetchReply, SubagentManager, SubagentManagerOptions};

static MANAGER: OnceLock<Mutex<SubagentManager>> = OnceLock::new();

fn token(name: &str) -> Value {
    crate::kv_read(name)
        .or_else(|| crate::kv_read(&format!("get-{name}")))
        .or_else(|| crate::kv_read(&format!("save-{name}")))
        .unwrap_or(json!(""))
}

fn keys() -> Value {
    let mut out = serde_json::Map::new();
    for provider in subagents::PROVIDERS {
        out.insert(provider.to_string(), token(&format!("{provider}-token")));
    }
    Value::Object(out)
}

/// curl.exe does the request: no HTTP client dependency, same as `http_fetch`.
fn curl_fetch(url: &str, headers: &Value, body: &Value) -> Result<FetchReply, String> {
    let mut cmd = std::process::Command::new("curl.exe");
    cmd.args(["-sS", "-L", "--max-time", "120", "-X", "POST", "-w", "\n__STATUS__%{http_code}"]);
    if let Some(map) = headers.as_object() {
        for (key, value) in map {
            if let Some(value) = value.as_str() {
                cmd.arg("-H").arg(format!("{key}: {value}"));
            }
        }
    }
    cmd.arg("--data-binary").arg(body.to_string());
    cmd.arg(url);
    let out = cmd.output().map_err(|e| format!("curl: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let Some((body_text, status)) = text.rsplit_once("\n__STATUS__") else {
        return Err(format!("curl: {}", String::from_utf8_lossy(&out.stderr).trim()));
    };
    let status: u16 = status.trim().parse().unwrap_or(0);
    Ok(FetchReply { ok: (200..300).contains(&status), status, body: body_text.to_string() })
}

fn manager(app: &AppHandle) -> &'static Mutex<SubagentManager> {
    MANAGER.get_or_init(|| {
        let handle = app.clone();
        let mut options = SubagentManagerOptions::new(crate::data_dir());
        options.get_keys = Box::new(keys);
        options.emit = Box::new(move |event| {
            let _ = handle.emit("subagent:event", event);
        });
        options.log = Box::new(|line| println!("{line}"));
        options.fetcher = Some(Box::new(curl_fetch));
        Mutex::new(subagents::create_subagent_manager(options).expect("subagent manager"))
    })
}

pub fn handle(channel: &str, args: &[Value], app: &AppHandle) -> Option<Value> {
    if !channel.starts_with("subagents:") {
        return None;
    }
    let manager = manager(app);
    let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
    let arg = args.first().cloned().unwrap_or(Value::Null);
    Some(match channel {
        "subagents:list" => json!({ "ok": true, "result": manager.list() }),
        "subagents:result" => {
            json!({ "ok": true, "result": manager.result(arg.as_str().unwrap_or("")) })
        }
        "subagents:cancel" => {
            json!({ "ok": true, "result": { "cancelled": manager.cancel(arg.as_str().unwrap_or("")) } })
        }
        "subagents:create" => match manager.create_profile(&arg) {
            Ok(profile) => json!({ "ok": true, "result": profile }),
            Err(err) => json!({ "ok": false, "error": err }),
        },
        "subagents:update" => {
            let agent_id = arg.get("agentId").and_then(Value::as_str).unwrap_or("");
            let patch = arg.get("patch").cloned().unwrap_or(json!({}));
            json!({ "ok": true, "result": manager.update_profile(agent_id, &patch) })
        }
        "subagents:delete" => {
            json!({ "ok": true, "result": manager.delete_profile(arg.as_str().unwrap_or("")) })
        }
        "subagents:run" => {
            let started = manager.run(&arg);
            let accepted = started.get("ok").and_then(Value::as_bool).unwrap_or(false);
            drop(manager);
            if accepted {
                // shortcut: the run holds the manager lock while the request is
                // in flight, so other subagents:* calls wait; upgrade to a
                // worker thread with a command queue if that blocks the UI.
                std::thread::spawn(|| {
                    if let Some(manager) = MANAGER.get() {
                        let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
                        manager.execute_pending();
                    }
                });
            }
            json!({ "ok": true, "result": started })
        }
        _ => json!({ "ok": false, "error": "unknown_channel" }),
    })
}
