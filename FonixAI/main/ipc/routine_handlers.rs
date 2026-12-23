// Port of FONIX-GEN1/Fonix/main/ipc/routine-handlers.js, wired to the real
// engine (services/routines.rs) instead of an engine-unavailable stub.
// Changes and manual runs go to the renderer on `routines:event`.

use std::sync::{Mutex, Once, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::services::routines::{self, RoutineEngine, RoutineEngineOptions, RoutineHost};

static ENGINE: OnceLock<Mutex<RoutineEngine>> = OnceLock::new();
static TICKER: Once = Once::new();

/// What the engine can ask the app to do. The Electron host speaks through the
/// voice assistant and runs tasks through the subagent manager; those managers
/// live inside other handler modules, so only the shareable parts are here.
struct AppHost {
    app: AppHandle,
}

impl RoutineHost for AppHost {
    fn call(&self, method: &str, args: &[Value]) -> Result<Option<Value>, String> {
        match method {
            // shortcut: the JS asks the voice manager whether it is ready; that
            // state is not shared across handler modules, so the app counts as
            // ready (the renderer that acts on routines:event is running).
            "ready" => Ok(Some(json!(true))),
            "idleSeconds" => Ok(Some(json!(
                crate::services::awareness_manager::system_idle_seconds().unwrap_or(0)
            ))),
            "log" => {
                let text = args.first().and_then(Value::as_str).unwrap_or("");
                println!("[Routines] {text}");
                let _ = self.app.emit("routines:event", json!({ "type": "log", "text": text }));
                Ok(Some(Value::Null))
            }
            "builtin" => {
                let name = args.first().and_then(Value::as_str).unwrap_or("");
                println!("[Routines] builtin: {name}");
                let _ = self.app.emit("routines:event", json!({ "type": "builtin", "name": name }));
                Ok(Some(Value::Null))
            }
            // say/prompt go to the voice engine's cue path; the subagent manager
            // lives in another handler module, so startTask stays unwired.
            "say" | "prompt" => {
                let text = args.first().and_then(Value::as_str).unwrap_or("");
                let result = super::voice_beta_handlers::cue_text(text);
                if result.get("ok").and_then(Value::as_bool) == Some(true) {
                    Ok(Some(result))
                } else {
                    Err(result
                        .get("code")
                        .and_then(Value::as_str)
                        .unwrap_or("voice_unavailable")
                        .to_string())
                }
            }
            "startTask" => Err("subagent manager is not wired in this host".to_string()),
            _ => Ok(None),
        }
    }
}

fn engine(app: &AppHandle) -> &'static Mutex<RoutineEngine> {
    let engine = ENGINE.get_or_init(|| {
        let mut options = RoutineEngineOptions::new(crate::data_dir().join("routines.json"));
        options.host = Box::new(AppHost { app: app.clone() });
        options.log = Some(Box::new(|line| println!("{line}")));
        let mut engine = routines::create_routine_engine(options).expect("routine engine");
        engine.session_started(true);
        Mutex::new(engine)
    });
    // Due routines only run while someone calls tick(); 30 s is fine for the
    // minute-level time rules the engine accepts.
    TICKER.call_once(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(30));
            let Some(engine) = ENGINE.get() else { continue };
            let mut engine = engine.lock().unwrap_or_else(|e| e.into_inner());
            let _ = engine.tick();
        });
    });
    engine
}

fn notify(app: &AppHandle, payload: Value) {
    let _ = app.emit("routines:event", payload);
}

/// The real dispatcher: needs the AppHandle for the engine host and events.
pub fn handle_with_app(channel: &str, args: &[Value], app: &AppHandle) -> Option<Value> {
    if !channel.starts_with("routines:") {
        return None;
    }
    let engine = engine(app);
    let mut engine = engine.lock().unwrap_or_else(|e| e.into_inner());
    let arg = args.first().cloned().unwrap_or(Value::Null);
    let result: Result<Value, String> = match channel {
        "routines:list" => Ok(json!(engine.list())),
        "routines:add" => engine.add(&arg).map(|routine| {
            notify(app, json!({ "type": "changed", "action": "add", "routine": &routine }));
            routine
        }),
        "routines:update" => {
            let id = arg.as_str().unwrap_or("");
            let fields = args.get(1).cloned().unwrap_or(json!({}));
            engine.update(id, &fields).map(|routine| {
                notify(app, json!({ "type": "changed", "action": "update", "routine": &routine }));
                routine
            })
        }
        "routines:remove" => {
            let id = arg.as_str().unwrap_or("");
            engine.remove(id).map(|removed| {
                if removed {
                    notify(app, json!({ "type": "changed", "action": "remove", "id": id }));
                }
                json!(removed)
            })
        }
        "routines:run-now" => {
            let id = arg.as_str().unwrap_or("");
            engine.run_now(id).map(|ran| {
                notify(app, json!({ "type": "ran", "routine": engine.get(id), "result": &ran }));
                json!(ran)
            })
        }
        "routines:set-quiet-hours" => engine.set_quiet_hours(&arg).map(|quiet_hours| {
            notify(app, json!({ "type": "changed", "action": "quiet-hours", "quietHours": &quiet_hours }));
            json!(quiet_hours)
        }),
        "routines:get-quiet-hours" => Ok(json!(engine.quiet_hours())),
        _ => Err("unknown_channel".to_string()),
    };
    Some(match result {
        Ok(result) => json!({ "ok": true, "result": result }),
        Err(error) => json!({ "ok": false, "error": error }),
    })
}

/// Entry used by the registrar (main/ipc/index.rs), which has no AppHandle.
/// The host routes `routines:` in main.rs to `handle_with_app` first, so this
/// only keeps the old envelope for a direct call.
pub fn handle(channel: &str) -> Option<Value> {
    channel
        .starts_with("routines:")
        .then(|| json!({ "ok": false, "error": "routine_engine_unavailable" }))
}
