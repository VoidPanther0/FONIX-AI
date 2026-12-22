// Port of FONIX-GEN1/Fonix/main/ipc/computer-handlers.js, wired to the real
// manager (services/computer_manager.rs) with the repo's bundled runtime.
// Live progress goes to the renderer on `computer:event`.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::services::computer_manager::{ComputerManager, Runtime};
use crate::services::computer_runtime::{self, RuntimePaths};

static MANAGER: OnceLock<Mutex<ComputerManager>> = OnceLock::new();
static TICKER: Once = Once::new();

/// The bundled sidecar runtime, resolved like the wake-word host: the repo's
/// resources folder next to the crate manifest.
fn runtime() -> Runtime {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new("."));
    let resources = repo_root.join("resources");
    let paths = RuntimePaths {
        resources_dir: Some(&resources),
        repo_root,
        python_runtime_root: Some(&resources.join("python-runtime")),
    };
    let described = computer_runtime::describe_runtime(&paths);
    let text = |name: &str| described.get(name).and_then(Value::as_str).map(str::to_string);
    let mut runtime = Runtime::new();
    runtime.python = text("python").map(PathBuf::from);
    runtime.runner = text("runner").map(PathBuf::from);
    runtime.tesseract = text("tesseract").map(PathBuf::from);
    if let Some(env) = described.get("env").and_then(Value::as_object) {
        runtime.launch_env = env
            .iter()
            .filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.to_string())))
            .collect();
    }
    runtime
}

fn manager(app: &AppHandle) -> &'static Mutex<ComputerManager> {
    let manager = MANAGER.get_or_init(|| {
        let mut manager = ComputerManager::new(false);
        manager.set_runtime(runtime());
        Mutex::new(manager)
    });
    // The supervisor's timers and the sidecar's output only advance in tick().
    TICKER.call_once(|| {
        let app = app.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(250));
            let Some(manager) = MANAGER.get() else { continue };
            let events = {
                let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
                manager.tick();
                manager.drain_events()
            };
            for event in events {
                let _ = app.emit("computer:event", event);
            }
        });
    });
    manager
}

/// The real dispatcher: needs the AppHandle for the manager ticker and events.
pub fn handle_with_app(channel: &str, args: &[Value], app: &AppHandle) -> Option<Value> {
    if !channel.starts_with("computer:") {
        return None;
    }
    let manager = manager(app);
    let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
    let arg = args.first().cloned().unwrap_or_else(|| json!({}));
    Some(match channel {
        "computer:configure" => manager.configure(&arg),
        "computer:status" => {
            let mut status = manager.get_status();
            if let Some(map) = status.as_object_mut() {
                map.insert("ok".to_string(), json!(true));
            }
            status
        }
        "computer:run" => {
            let mut input = arg.clone();
            let source = input
                .get("source")
                .and_then(Value::as_str)
                .filter(|source| !source.is_empty())
                .unwrap_or("voice")
                .to_string();
            if let Some(map) = input.as_object_mut() {
                map.insert("source".to_string(), json!(source));
            }
            manager.run_task(&input)
        }
        "computer:stop" => manager.stop(arg.get("taskId").and_then(Value::as_str)),
        "computer:result" => {
            let task_id = arg.get("taskId").and_then(Value::as_str).unwrap_or("");
            let result = manager.get_result(task_id);
            if result.is_null() {
                json!({
                    "ok": true,
                    "done": false,
                    "task": manager.get_status().get("task").cloned().unwrap_or(Value::Null),
                })
            } else {
                json!({ "ok": true, "done": true, "result": result })
            }
        }
        _ => json!({ "ok": false, "error": "unknown_channel" }),
    })
}

/// Before-quit cleanup: stop the supervisor and the sidecar process tree.
pub fn shutdown() {
    if let Some(manager) = MANAGER.get() {
        let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
        manager.shutdown();
    }
}

/// Entry used by the registrar (main/ipc/index.rs), which has no AppHandle.
/// The host routes `computer:` in main.rs to `handle_with_app` first, so this
/// only keeps the old envelope for a direct call.
pub fn handle(channel: &str) -> Option<Value> {
    channel
        .starts_with("computer:")
        .then(|| json!({ "ok": false, "error": "Computer manager not initialised" }))
}
