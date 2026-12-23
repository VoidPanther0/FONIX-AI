// Port of FONIX-GEN1/Fonix/main/ipc/voice-beta-handlers.js, wired to the real
// manager (services/voice_beta_manager.rs) instead of a manager-unavailable stub.
// Reminders are plain file reads (services/voice_reminders.rs).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::services::voice_beta_manager::{Transport, VoiceBetaManager, VoiceRuntime};
use crate::services::voice_reminders;
use crate::services::voice_runtime::{self, RuntimePaths};

static MANAGER: OnceLock<Mutex<VoiceBetaManager>> = OnceLock::new();
static TICKER: Once = Once::new();
static LISTEN_MODE: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static COMPUTER_EVENTS: OnceLock<Mutex<Vec<Value>>> = OnceLock::new();

fn listen_mode() -> &'static Mutex<Option<String>> {
    LISTEN_MODE.get_or_init(|| Mutex::new(None))
}

/// Push-to-talk mode from the renderer (`conversation` or `ptt`). Kept even
/// before the manager starts, so the first engine launch already knows it.
pub fn apply_listen_mode(mode: Option<String>) {
    *listen_mode().lock().unwrap_or_else(|e| e.into_inner()) = mode.clone();
    let Some(manager) = MANAGER.get() else { return };
    let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
    manager.set_listen_mode(mode);
}

/// Computer-agent events for Beta's hands (one mouse). Queued and applied in
/// the voice ticker so the computer supervisor never waits on the engine.
pub fn queue_computer_event(event: &Value) {
    if MANAGER.get().is_none() {
        return;
    }
    let queue = COMPUTER_EVENTS.get_or_init(|| Mutex::new(Vec::new()));
    let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
    if queue.len() >= 100 {
        queue.remove(0);
    }
    queue.push(event.clone());
}

/// A routine "say": Fonix speaks first. Does not start the engine.
pub fn cue_text(text: &str) -> Value {
    let Some(manager) = MANAGER.get() else {
        return json!({ "ok": false, "code": "not_ready", "delivered": false });
    };
    let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
    manager.cue(text)
}

/// App quit: stop the engine and its process tree.
pub fn shutdown() {
    if let Some(manager) = MANAGER.get() {
        let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
        manager.shutdown();
    }
}

fn token(name: &str) -> Option<String> {
    crate::kv_read(name)
        .or_else(|| crate::kv_read(&format!("get-{name}")))
        .or_else(|| crate::kv_read(&format!("save-{name}")))
        .and_then(|value| value.as_str().map(str::to_string))
        .filter(|value| !value.is_empty())
}

/// Copy the saved provider keys into the manager (again on every start, so a
/// key changed in Settings applies without a restart).
fn refresh_app_keys(manager: &mut VoiceBetaManager) {
    manager.set_app_keys(
        token("gemini-token"),
        token("openrouter-token"),
        token("grok-token"),
        token("groq-token"),
        token("nvidia-token"),
    );
}

/// The bundled voice runtime, resolved like the wake-word host does.
fn runtime() -> VoiceRuntime {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new("."));
    let resources = crate::app_main::shared::paths::resources_dir();
    let python_runtime = resources.join("python-runtime");
    let paths = RuntimePaths {
        resources_dir: Some(&resources),
        repo_root,
        python_runtime_root: Some(&python_runtime),
        packaged: crate::app_main::shared::paths::is_packaged(),
    };
    let described = voice_runtime::describe_runtime(&paths);
    let text = |name: &str| described.get(name).and_then(Value::as_str).map(str::to_string);
    let mut runtime = VoiceRuntime::new();
    runtime.python = text("python").map(PathBuf::from);
    runtime.server = text("server").map(PathBuf::from);
    runtime.root = text("root").map(PathBuf::from);
    runtime.launch_mode = text("launchMode").unwrap_or_default();
    runtime.bytecode = described.get("bytecode").map(|value| !value.is_null()).unwrap_or(false);
    if let Some(env) = described.get("env").and_then(Value::as_object) {
        runtime.env = env.iter().filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.to_string()))).collect();
    }
    runtime
}

/// Startup diagnostic: is the bundled voice runtime usable?
pub fn status() -> Value {
    let runtime = runtime();
    runtime.describe_runtime()
}

/// curl.exe does the request: no HTTP client dependency, same as `subagent_handlers`.
struct CurlTransport;

impl Transport for CurlTransport {
    fn request(
        &mut self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<String>,
    ) -> Result<(u16, Value), String> {
        let mut cmd = std::process::Command::new("curl.exe");
        cmd.args(["-sS", "-L", "--max-time", "120", "-X", method, "-w", "\n__STATUS__%{http_code}"]);
        for (key, value) in headers {
            cmd.arg("-H").arg(format!("{key}: {value}"));
        }
        if body.is_some() {
            // Windows caps a command line at 32767 chars and the engine accepts
            // prompts far bigger, so the JSON body goes through stdin.
            cmd.arg("--data-binary").arg("@-");
            cmd.stdin(std::process::Stdio::piped());
        }
        cmd.arg(url);
        cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("curl: {e}"))?;
        if let Some(body) = body {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(body.as_bytes()).map_err(|e| format!("curl: {e}"))?;
            }
        }
        let out = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let Some((body_text, status)) = text.rsplit_once("\n__STATUS__") else {
            return Err(format!("curl: {}", String::from_utf8_lossy(&out.stderr).trim()));
        };
        let status: u16 = status.trim().parse().unwrap_or(0);
        let data = serde_json::from_str(body_text).unwrap_or_else(|_| json!(body_text));
        Ok((status, data))
    }
}

fn emit_events(app: &AppHandle, events: Vec<Value>) {
    for event in events {
        let Some(channel) = event.get("channel").and_then(Value::as_str) else { continue };
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        let _ = app.emit(channel, payload);
    }
}

fn manager(app: &AppHandle) -> &'static Mutex<VoiceBetaManager> {
    let manager = MANAGER.get_or_init(|| {
        let mut manager = VoiceBetaManager::new(&crate::data_dir());
        manager.set_runtime(runtime());
        manager.set_listen_mode(listen_mode().lock().unwrap_or_else(|e| e.into_inner()).clone());
        refresh_app_keys(&mut manager);
        manager.set_transport(Some(Box::new(CurlTransport)));
        Mutex::new(manager)
    });
    // Engine output and the idle/legacy timers only advance while tick() runs.
    TICKER.call_once(|| {
        let app = app.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let Some(manager) = MANAGER.get() else { continue };
            let events = {
                let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(queue) = COMPUTER_EVENTS.get() {
                    let queued: Vec<Value> =
                        std::mem::take(&mut *queue.lock().unwrap_or_else(|e| e.into_inner()));
                    for event in &queued {
                        manager.on_computer_event(event);
                    }
                }
                manager.tick(0);
                let _ = manager.drain_runs();
                manager.drain_events()
            };
            emit_events(&app, events);
        });
    });
    manager
}

fn apply_cloud(manager: &mut VoiceBetaManager, session: Value) {
    let signed_in = session.get("signedIn").and_then(Value::as_bool).unwrap_or(false);
    let active = session.get("active").and_then(Value::as_bool).unwrap_or(false);
    manager.set_cloud_state(json!({ "signedIn": signed_in, "active": active }));
    manager.set_cloud_access(if signed_in {
        json!({
            "ok": true,
            "gateway": session.get("gateway").cloned().unwrap_or(json!("")),
            "token": session.get("token").cloned().unwrap_or(json!("")),
        })
    } else {
        json!({ "ok": false, "code": "cloud_signin" })
    });
}

pub fn handle(channel: &str, args: &[Value], app: &AppHandle) -> Option<Value> {
    if !channel.starts_with("voice-beta:") {
        return None;
    }
    if channel == "voice-beta:reminders" {
        return Some(voice_reminders::read_reminders());
    }
    let manager = manager(app);
    // Read the cloud state before the lock: a token refresh (or the entitlement
    // check on start) can hit the network.
    let cloud = match channel {
        "voice-beta:start" => Some(super::app_handlers::cloud_session(true)),
        "voice-beta:get-config" => Some(super::app_handlers::cloud_session(false)),
        _ => None,
    };
    let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
    // The only memory folder the engine may read is the one FileMemoryService runs.
    if let Some(folder) = super::file_memory_handlers::current_folder() {
        manager.set_file_memory_folder(Some(folder));
    }
    if let Some(session) = cloud {
        apply_cloud(&mut manager, session);
    }
    manager.set_allowed(super::app_handlers::access_allowed());
    if channel == "voice-beta:start" {
        refresh_app_keys(&mut manager);
        manager.set_skills(Some(crate::services::skills::for_engine()));
    }
    // needsAccess channels from the Electron handler; the rest stay open so a
    // conversation can always be stopped or forgotten.
    let needs_access = matches!(
        channel,
        "voice-beta:save-config"
            | "voice-beta:check-provider"
            | "voice-beta:start"
            | "voice-beta:web-search"
            | "voice-beta:stage-files"
            | "voice-beta:work-task"
            | "voice-beta:work-warm"
            | "voice-beta:visual-run"
            | "voice-beta:visual-warm"
            | "voice-beta:world-run"
            | "voice-beta:soul-think"
    );
    if needs_access && !manager.is_allowed() {
        return Some(json!({ "ok": false, "code": "no_access" }));
    }
    let arg = args.first().cloned().unwrap_or_else(|| json!({}));
    let str_arg = |key: &str| arg.get(key).and_then(Value::as_str).unwrap_or("");
    let result = match channel {
        "voice-beta:get-config" => manager.get_config(),
        "voice-beta:status" => manager.get_status(),
        "voice-beta:save-config" => manager.save_config(&arg),
        "voice-beta:check-provider" => manager.check_provider(str_arg("provider"), str_arg("key")),
        "voice-beta:start" => manager.start(&arg),
        "voice-beta:web-search" => manager.web_search(str_arg("query")),
        "voice-beta:stage-files" => manager.stage_files(arg.get("files").unwrap_or(&Value::Null)),
        "voice-beta:hangup" => manager.hangup(),
        "voice-beta:leave" => manager.leave(),
        "voice-beta:forget-session" => manager.forget_session(str_arg("id")),
        "voice-beta:work-task" => manager.work_task(&arg),
        "voice-beta:work-warm" => manager.work_warm(),
        "voice-beta:work-idle" => manager.work_idle(),
        "voice-beta:work-stop" => manager.work_stop(str_arg("desk")),
        "voice-beta:work-close" => manager.work_close(str_arg("desk")),
        "voice-beta:work-status" => manager.work_status(str_arg("desk")),
        "voice-beta:visual-run" => manager.visual_run(&arg),
        "voice-beta:visual-stop" => manager.visual_stop(str_arg("run")),
        "voice-beta:visual-warm" => manager.visual_warm(str_arg("kind"), str_arg("system")),
        "voice-beta:world-run" => manager.world_run(&arg),
        "voice-beta:world-stop" => manager.world_stop(str_arg("run")),
        "voice-beta:soul-think" => manager.soul_think(&arg),
        "voice-beta:soul-stop" => manager.soul_stop(str_arg("run")),
        _ => json!({ "ok": false, "error": "unknown_channel" }),
    };
    let events = manager.drain_events();
    drop(manager);
    emit_events(app, events);
    Some(result)
}
