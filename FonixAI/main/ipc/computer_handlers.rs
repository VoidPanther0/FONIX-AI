// Port of FONIX-GEN1/Fonix/main/ipc/computer-handlers.js, wired to the real
// manager (services/computer_manager.rs) with the repo's bundled runtime.
// Live progress goes to the renderer on `computer:event`.
//
// The overlay HUD (services/computer_overlay.rs +
// resources/stonic-computer/overlay_hud.py) is supervised here too: spawned
// lazily when a task first needs it, fed the reducer's commands, and killed on
// shutdown.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::services::computer_brain;
use crate::services::computer_manager::{ComputerManager, Runtime, DEFAULT_MAX_STEPS, HARD_MAX_STEPS};
use crate::services::computer_overlay::ComputerOverlay;
use crate::services::computer_runtime::{self, RuntimePaths};
use crate::services::overlay_window::OverlayWindow;

static MANAGER: OnceLock<Mutex<ComputerManager>> = OnceLock::new();
static OVERLAY: OnceLock<Mutex<OverlayHost>> = OnceLock::new();
static TICKER: Once = Once::new();
/// Stop flag of the opt-in native loop, set by `computer:stop`.
static NATIVE_STOP: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The repo root: resources/ and the crate live under it.
fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new("."))
}

/// The bundled sidecar runtime, resolved like the wake-word host: the repo's
/// resources folder next to the crate manifest.
fn runtime() -> Runtime {
    let resources = crate::app_main::shared::paths::resources_dir();
    let python_runtime = resources.join("python-runtime");
    let paths = RuntimePaths {
        resources_dir: Some(&resources),
        repo_root: repo_root(),
        python_runtime_root: Some(&python_runtime),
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

/// Startup diagnostic: is the bundled computer sidecar runtime usable?
pub fn status() -> Value {
    let resources = crate::app_main::shared::paths::resources_dir();
    let python_runtime = resources.join("python-runtime");
    let paths = RuntimePaths {
        resources_dir: Some(&resources),
        repo_root: repo_root(),
        python_runtime_root: Some(&python_runtime),
    };
    computer_runtime::describe_runtime(&paths)
}

// ── Overlay HUD process ────────────────────────────────────────────────

/// The Python HUD: its handle, its stdin, and the lines its stdout reader
/// thread sends. Reading on a thread keeps the ticker's 250 ms loop free.
struct OverlayProcess {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
}

/// The HUD reducer plus the process (or native window) drawing it.
struct OverlayHost {
    overlay: ComputerOverlay,
    process: Option<OverlayProcess>,
    /// The in-process HUD, used instead of `process` when STONIC_NATIVE_HUD is on.
    native: Option<OverlayWindow>,
    /// Runtime or script missing, or the HUD failed: say so, stay unready,
    /// and try again only from the next task.
    failed: bool,
    shutting_down: bool,
}

/// Kill the HUD's whole tree (the venv Python may sit under a launcher), then
/// reap it so a failed taskkill cannot leave the ticker waiting forever.
fn kill_child(child: &mut Child) {
    computer_runtime::kill_process_tree(child.id(), true);
    let _ = child.kill();
    let _ = child.wait();
}

/// The native HUD is on only when `STONIC_NATIVE_HUD` says so; otherwise the
/// Python HUD runs exactly as before.
fn native_hud_requested() -> bool {
    std::env::var("STONIC_NATIVE_HUD")
        .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        .unwrap_or(false)
}

impl OverlayHost {
    fn new() -> Self {
        Self {
            overlay: ComputerOverlay::new(),
            process: None,
            native: None,
            failed: false,
            shutting_down: false,
        }
    }

    /// One ticker pass: manager events in, the task ids to stop out.
    fn tick(&mut self, events: &[Value]) -> Vec<String> {
        let now = now_ms();
        for event in events {
            self.overlay.event(event, now);
        }
        self.overlay.tick(now);
        if self.overlay.get_state().get("phase").and_then(Value::as_str) == Some("idle") {
            // Nothing is on screen: the next task may try a fresh HUD.
            self.failed = false;
        }
        let stops = self.pump(now);
        self.ensure_process();
        self.write_commands(now);
        stops
    }

    /// Spawn the HUD lazily, the first time a task is on screen.
    fn ensure_process(&mut self) {
        if self.shutting_down || self.process.is_some() || self.native.is_some() || self.failed {
            return;
        }
        if self.overlay.ensure_process().is_err() {
            return; // idle: nobody needs the HUD
        }
        if native_hud_requested() {
            if let Some(window) = OverlayWindow::open() {
                // The window is the HUD now: tell the reducer it is ready, as
                // the Python HUD's first stdout line would.
                let _ = self.overlay.handle_line("{\"event\":\"ready\"}");
                self.native = Some(window);
                return;
            }
            eprintln!("[Overlay] the native HUD window could not be created - falling back to the Python HUD.");
        }
        let runtime = runtime();
        let Some(python) = runtime.python else {
            eprintln!("[Overlay] Python runtime not available - the overlay HUD cannot start.");
            self.failed = true;
            return;
        };
        let script = crate::app_main::shared::paths::resources_dir().join("stonic-computer").join("overlay_hud.py");
        if !script.exists() {
            eprintln!("[Overlay] {} not found - the overlay HUD cannot start.", script.display());
            self.failed = true;
            return;
        }

        let mut command = Command::new(&python);
        command.arg(&script);
        if let Some(dir) = script.parent() {
            command.current_dir(dir);
        }
        command
            .env("PYTHONIOENCODING", "utf-8")
            .env("PYTHONUNBUFFERED", "1")
            // No __pycache__ inside resources/: the overlay scripts are shipped files.
            .env("PYTHONDONTWRITEBYTECODE", "1");
        for (key, value) in &runtime.launch_env {
            command.env(key, value);
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                eprintln!("[Overlay] could not start the overlay HUD: {err}");
                self.failed = true;
                return;
            }
        };
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
            eprintln!("[Overlay] the overlay HUD's pipes are unavailable");
            kill_child(&mut child);
            self.failed = true;
            return;
        };
        let (tx, lines) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        if let Some(stderr) = child.stderr.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if !line.trim().is_empty() {
                        eprintln!("[Overlay/py] {line}");
                    }
                }
            });
        }
        self.process = Some(OverlayProcess { child, stdin, lines });
    }

    /// Read whatever the HUD wrote, without blocking; `stop` lines name the
    /// task the manager has to stop.
    fn pump(&mut self, now: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let mut ended = false;
        if let Some(process) = self.process.as_ref() {
            loop {
                match process.lines.try_recv() {
                    Ok(line) => lines.push(line),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        ended = true;
                        break;
                    }
                }
            }
        }
        let mut stops = Vec::new();
        for line in lines {
            if let Some(id) = self.overlay.handle_line(&line) {
                stops.push(id);
            }
        }
        if ended {
            self.retire(now);
        }
        stops
    }

    /// Write the reducer's queued commands as JSON lines. Small writes are
    /// fine on the ticker; a broken pipe only costs this HUD process.
    fn write_commands(&mut self, now: u64) {
        let commands = self.overlay.take_commands();
        if commands.is_empty() {
            return;
        }
        if self.native.is_some() {
            let mut closed = false;
            if let Some(window) = self.native.as_mut() {
                for command in commands {
                    match command.get("cmd").and_then(Value::as_str) {
                        Some("state") => {
                            if let Some(state) = command.get("state") {
                                window.update(state);
                            }
                        }
                        Some("hide") => window.hide(),
                        Some("shutdown") => {
                            window.close();
                            closed = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            if closed {
                self.native = None;
            }
            return;
        }
        let mut broken = false;
        if let Some(process) = self.process.as_mut() {
            for command in commands {
                let line = format!("{command}\n");
                if let Err(err) = process.stdin.write_all(line.as_bytes()).and_then(|()| process.stdin.flush()) {
                    eprintln!("[Overlay] could not send to the HUD: {err}");
                    broken = true;
                    break;
                }
            }
        }
        if broken {
            self.retire(now);
        }
    }

    /// Drop a dead or unusable HUD process. It is not restarted for the task
    /// that was on screen; the next task starts a fresh one.
    fn retire(&mut self, now: u64) {
        if let Some(mut process) = self.process.take() {
            kill_child(&mut process.child);
        }
        self.overlay.process_exited();
        self.overlay.event(&json!({ "event": "process_exit" }), now);
        let phase = self
            .overlay
            .get_state()
            .get("phase")
            .and_then(Value::as_str)
            .map(str::to_string);
        if !matches!(phase.as_deref(), Some("idle") | Some("done") | None) {
            eprintln!("[Overlay] the HUD exited while a task was on screen; not restarting it for this task.");
            self.failed = true;
        }
    }

    /// App is quitting: tell the HUD to shut down, then take it out.
    fn shutdown(&mut self) {
        self.shutting_down = true;
        self.overlay.destroy();
        self.write_commands(now_ms());
        if let Some(mut window) = self.native.take() {
            window.close();
        }
        if let Some(mut process) = self.process.take() {
            kill_child(&mut process.child);
        }
    }
}

fn overlay_tick(events: &[Value]) -> Vec<String> {
    let host = OVERLAY.get_or_init(|| Mutex::new(OverlayHost::new()));
    let mut host = host.lock().unwrap_or_else(|e| e.into_inner());
    host.tick(events)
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
            // The HUD sees the same events; a stop it reports (real Esc) is
            // the manager's to perform.
            let stops = overlay_tick(&events);
            if !stops.is_empty() {
                let mut manager = manager.lock().unwrap_or_else(|e| e.into_inner());
                for id in stops {
                    manager.stop(if id.is_empty() { None } else { Some(id.as_str()) });
                }
            }
            for event in events {
                // Beta's hands yield while the computer agent works (one mouse).
                super::voice_beta_handlers::queue_computer_event(&event);
                let _ = app.emit("computer:event", event);
            }
        });
    });
    manager
}

/// The opt-in native loop is on only when `STONIC_NATIVE_BRAIN` says so.
fn native_brain_requested() -> bool {
    std::env::var("STONIC_NATIVE_BRAIN")
        .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        .unwrap_or(false)
}

/// Same delivery as the ticker: the renderer event, and Beta's hands yield.
fn emit_computer_event(app: &AppHandle, event: Value) {
    super::voice_beta_handlers::queue_computer_event(&event);
    let _ = app.emit("computer:event", event);
}

/// Run the Rust brain loop instead of the Python sidecar. It emits the same
/// events as the sidecar (plus an id) and leaves the manager untouched.
fn run_native(manager: &ComputerManager, input: &Value, source: &str, app: &AppHandle) -> Value {
    let task = input.get("task").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if task.is_empty() {
        return json!({ "ok": false, "error": "task is empty" });
    }
    let Some(config) = manager.brain_config() else {
        return json!({ "ok": false, "error": "native brain not configured" });
    };
    let steps = input
        .get("maxSteps")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_MAX_STEPS)
        .min(HARD_MAX_STEPS)
        .max(1) as u32;
    let id = format!("native-{}", now_ms());
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut current = NATIVE_STOP.lock().unwrap_or_else(|e| e.into_inner());
        if current.is_some() {
            return json!({ "ok": false, "error": "busy" });
        }
        *current = Some(stop.clone());
    }
    emit_computer_event(
        app,
        json!({ "event": "task_queued", "id": id.clone(), "task": task.clone(), "source": source, "max_steps": steps }),
    );

    let app = app.clone();
    std::thread::spawn(move || {
        emit_computer_event(&app, json!({ "event": "task_started", "id": id.clone() }));
        // Esc stops the task (the agent itself presses Esc too, so this only
        // flips the stop flag the loop already checks).
        let esc_stop = stop.clone();
        let mut esc = crate::services::esc_guard::EscGuard::start(move || {
            esc_stop.store(true, Ordering::SeqCst);
        });
        let mut emit = |event: Value| {
            let mut event = event;
            if let Some(map) = event.as_object_mut() {
                if !map.contains_key("id") {
                    map.insert("id".to_string(), Value::String(id.clone()));
                }
            }
            emit_computer_event(&app, event);
        };
        computer_brain::run_task(&config, &task, steps, &stop, &mut emit);
        esc.stop();
        let mut current = NATIVE_STOP.lock().unwrap_or_else(|e| e.into_inner());
        if current.as_ref().is_some_and(|flag| Arc::ptr_eq(flag, &stop)) {
            *current = None;
        }
    });
    json!({ "ok": true, "native": true })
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
            if native_brain_requested() {
                run_native(&manager, &input, &source, app)
            } else {
                manager.run_task(&input)
            }
        }
        "computer:stop" => {
            let native = NATIVE_STOP
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|flag| {
                    flag.store(true, Ordering::SeqCst);
                    true
                })
                .unwrap_or(false);
            if native {
                json!({ "ok": true })
            } else {
                manager.stop(arg.get("taskId").and_then(Value::as_str))
            }
        }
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

/// Before-quit cleanup: stop the supervisor, the sidecar process tree and the
/// overlay HUD.
pub fn shutdown() {
    if let Some(host) = OVERLAY.get() {
        let mut host = host.lock().unwrap_or_else(|e| e.into_inner());
        host.shutdown();
    }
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
