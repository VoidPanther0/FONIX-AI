// Port of FONIX-GEN1/Fonix/main/ipc/awareness-handlers.js, wired to the real
// manager (services/awareness_manager.rs) instead of a manager-unavailable stub.
// Live signals go to the renderer on `awareness:event`.

use std::sync::{Mutex, Once, OnceLock};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::services::awareness_manager::{
    AwarenessManager, POLL_MS, SAVE_DEBOUNCE_MS, TICK_MS,
};

static MANAGER: OnceLock<Mutex<AwarenessManager>> = OnceLock::new();
static TICKER: Once = Once::new();

fn now() -> i64 {
    crate::now_ms() as i64
}

fn emit_events(app: &AppHandle, events: Vec<Value>) {
    for event in events {
        let _ = app.emit("awareness:event", event);
    }
}

fn manager(app: &AppHandle) -> &'static Mutex<AwarenessManager> {
    let manager = MANAGER.get_or_init(|| {
        Mutex::new(AwarenessManager::new(&crate::data_dir(), now()))
    });
    // The host drives the state machine: poll every POLL_MS, tick every TICK_MS,
    // save on the same debounce as the JS timer.
    TICKER.call_once(|| {
        let app = app.clone();
        std::thread::spawn(move || {
            let mut last_tick = now();
            let mut last_save = now();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(POLL_MS));
                let Some(manager) = MANAGER.get() else { continue };
                let events = {
                    let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
                    if manager.running {
                        let t = now();
                        manager.poll(t);
                        if t - last_tick >= TICK_MS as i64 {
                            last_tick = t;
                            manager.tick(t);
                        }
                        if t - last_save >= SAVE_DEBOUNCE_MS as i64 {
                            last_save = t;
                            manager.save(t);
                        }
                    }
                    manager.drain_events()
                };
                emit_events(&app, events);
            }
        });
    });
    manager
}

/// The real dispatcher: needs the AppHandle to emit `awareness:event`.
pub fn handle_with_app(channel: &str, args: &[Value], app: &AppHandle) -> Option<Value> {
    if !channel.starts_with("awareness:") {
        return None;
    }
    let manager = manager(app);
    let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
    let arg = args.first().cloned().unwrap_or_else(|| json!({}));
    let result = match channel {
        "awareness:configure" => {
            let enabled = arg.get("enabled").and_then(Value::as_bool).unwrap_or(false);
            manager.configure(enabled, now())
        }
        "awareness:snapshot" => manager.snapshot(now()),
        "awareness:screenshot" => manager.capture_screen(),
        "awareness:log" => manager.write_log(
            arg.get("type").and_then(Value::as_str).unwrap_or(""),
            arg.get("message").and_then(Value::as_str).unwrap_or(""),
            arg.get("details"),
        ),
        _ => json!({ "ok": false, "error": "unknown_channel" }),
    };
    let events = manager.drain_events();
    drop(manager);
    emit_events(app, events);
    Some(result)
}

/// Entry used by the registrar (main/ipc/index.rs), which has no AppHandle.
/// The host routes `awareness:` in main.rs to `handle_with_app` first, so this
/// only keeps the old envelope for a direct call.
pub fn handle(channel: &str) -> Option<Value> {
    channel
        .starts_with("awareness:")
        .then(|| json!({ "ok": false, "error": "Awareness manager not initialised" }))
}
