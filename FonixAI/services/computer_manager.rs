// Port of FONIX-GEN1/Fonix/services/computer-manager.js.
//
// Owner of the computer-use sidecar: one task at a time, lazy prewarm, the
// supervisor state machine (starting / ready / error, restart backoff, load
// stall + cap, start / pending / stop / watchdog timers), task queueing and
// result history. The Python sidecar itself, robotjs/OCR runtime discovery,
// Electron windows, the global shortcut and the system-cursor backstop are not
// here: the runtime is injected, events are drained by the host, and a missing
// runtime is reported instead of being faked.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub const BOOT_DELAY_MS: u64 = 5_000;
// shortcut: the JS reads STONIC_COMPUTER_* env overrides for these tunables,
// upgrade when dev tuning matters (values are the JS defaults).
pub const LOAD_STALL_MS: u64 = 30_000;
pub const LOAD_HARD_CAP_MS: u64 = 15 * 60 * 1000;
pub const RESTART_BACKOFF_MS: u64 = 3_000;
pub const RESTART_BACKOFF_STEPS: [u64; 5] = [1, 3, 10, 20, 40];
pub const RESTART_MAX_MS: u64 = 2 * 60 * 1000;
pub const MAX_START_FAILURES: u32 = 5;
pub const START_TIMEOUT_MS: u64 = 15_000;
pub const START_HARD_CAP_MS: u64 = 3 * 60 * 1000;
pub const PENDING_MAX_MS: u64 = 10 * 60 * 1000;
pub const STOP_GRACE_MS: u64 = 12_000;
pub const TASK_WATCHDOG_MS: u64 = 22 * 60 * 1000;
pub const RESULT_HISTORY: usize = 20;
pub const DEFAULT_MAX_STEPS: u64 = 50;
pub const HARD_MAX_STEPS: u64 = 120;
pub const EMERGENCY_SHORTCUT: &str = "Control+Alt+Escape";
pub const GATEWAY_COMPUTER_PATH: &str = "/v1/computer";
pub const OPENROUTER_API_URL: &str = "https://openrouter.ai/api/v1";
pub const BYOK_PLANNER_MODEL: &str = "openai/gpt-5.6-luna";
pub const BYOK_GROUNDING_MODEL: &str = "bytedance/ui-tars-1.5-7b";
pub const BYOK_NO_KEY_ERROR: &str = "Computer use on your own API keys needs an OpenRouter API key. Tell the user to add it in Settings → AI Engine, and do not retry.";
pub const BYOK_NO_KEY_CODE: &str = "no_key";

const START_FAILURES: [&str; 3] = ["start timeout", "busy", "not delivered"];

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn base36(mut n: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8_lossy(&out).into_owned()
}

/// FNV-1a. The JS hashes the config with SHA-1; this only ever compares two
/// configs inside this process, so a non-cryptographic hash is enough.
// shortcut: FNV-1a instead of SHA-1, upgrade if the fingerprint leaves the process.
fn fingerprint(value: &Value) -> String {
    let text = value.to_string();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Kill the child's whole tree (the real Python is a grandchild on Windows).
pub fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        let pid_text = pid.to_string();
        let _ = Command::new("taskkill")
            .args(["/PID", pid_text.as_str(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
    }
}

/// Restore the user's cursor scheme after a task or a hard kill; the sidecar
/// does it itself on a clean exit too. Best effort: never panics.
pub fn restore_system_cursors() -> bool {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn SystemParametersInfoW(action: u32, param: u32, data: *mut std::ffi::c_void, win_ini: u32) -> i32;
        }
        const SPI_SETCURSORS: u32 = 0x0057;
        unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, std::ptr::null_mut(), 0) != 0 }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

// ── Runtime ─────────────────────────────────────────────────────────────

/// What computer-runtime.js used to discover: Python, the runner script and
/// Tesseract. The host fills it in; empty means "not installed".
#[derive(Clone, Debug, Default)]
pub struct Runtime {
    pub python: Option<PathBuf>,
    pub runner: Option<PathBuf>,
    pub tesseract: Option<PathBuf>,
    /// Extra env for the interpreter (python-runtime.js `pythonSpawnEnv`).
    pub launch_env: Vec<(String, String)>,
}

impl Runtime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn resolve_python(&self) -> Option<String> {
        self.python.as_ref().map(|p| p.to_string_lossy().into_owned())
    }

    pub fn resolve_runner_script(&self) -> Option<String> {
        self.runner.as_ref().map(|p| p.to_string_lossy().into_owned())
    }

    pub fn resolve_tesseract(&self) -> Option<String> {
        self.tesseract.as_ref().map(|p| p.to_string_lossy().into_owned())
    }

    /// `{ ok, python, server, missing }` like computer-runtime.describeRuntime.
    pub fn describe_runtime(&self) -> Value {
        let python = self.resolve_python();
        let server = self.resolve_runner_script();
        let mut missing = Vec::new();
        if python.is_none() {
            missing.push("python");
        }
        if server.is_none() {
            missing.push("runner script");
        }
        json!({ "ok": missing.is_empty(), "python": python, "server": server, "missing": missing })
    }
}

// ── BYOK ────────────────────────────────────────────────────────────────

/// Lifetime route: `allowed()` comes from the server licence, `get_key()` from
/// the user's OpenRouter key store.
pub trait ByokProvider {
    fn allowed(&self) -> bool;
    fn get_key(&self) -> Option<String>;
}

// ── Manager ─────────────────────────────────────────────────────────────

struct ChildHandle {
    id: u64,
    process: Child,
    lines: Receiver<String>,
    stderr: Arc<Mutex<Vec<String>>>,
    ready: bool,
    kill_reason: Option<String>,
}

/// Supervisor + task state machine. Call `tick()` regularly (the JS timers)
/// and read renderer events with `drain_events()`.
pub struct ComputerManager {
    prewarm: bool,
    ever_tasked: bool,
    child: Option<ChildHandle>,
    child_seq: u64,
    owner: Option<u64>,
    pub state: String,
    pub error: Option<String>,
    screen: Option<Value>,
    current: Option<Value>,
    results: HashMap<String, Value>,
    result_order: VecDeque<String>,
    events: Vec<Value>,
    runtime: Runtime,
    byok_provider: Option<Box<dyn ByokProvider + Send>>,
    mode: String, // "cloud" | "byok"
    byok_key: Option<String>,
    cloud_base_url: Option<String>,
    cloud_api_key: Option<String>,
    spawned_with: Option<String>,
    failures: u32,
    restart_after_task: bool,
    loading_since: i64,
    loading_for: i64,
    shutting_down: bool,
    warned_override: Cell<bool>,
    warned_runtime: bool,
    task_seq: u64,
    boot_at: Option<Instant>,
    restart_at: Option<Instant>,
    load_stall_at: Option<Instant>,
    load_cap_at: Option<Instant>,
    stop_at: Option<Instant>,
    start_at: Option<Instant>,
    pending_at: Option<Instant>,
    watchdog_at: Option<Instant>,
}

impl ComputerManager {
    pub fn new(prewarm: bool) -> Self {
        Self {
            prewarm,
            ever_tasked: false,
            child: None,
            child_seq: 0,
            owner: None,
            state: "idle".to_string(),
            error: None,
            screen: None,
            current: None,
            results: HashMap::new(),
            result_order: VecDeque::new(),
            events: Vec::new(),
            runtime: Runtime::new(),
            byok_provider: None,
            mode: "cloud".to_string(),
            byok_key: None,
            cloud_base_url: None,
            cloud_api_key: None,
            spawned_with: None,
            failures: 0,
            restart_after_task: false,
            loading_since: 0,
            loading_for: 0,
            shutting_down: false,
            warned_override: Cell::new(false),
            warned_runtime: false,
            task_seq: 0,
            boot_at: None,
            restart_at: None,
            load_stall_at: None,
            load_cap_at: None,
            stop_at: None,
            start_at: None,
            pending_at: None,
            watchdog_at: None,
        }
    }

    pub fn set_runtime(&mut self, runtime: Runtime) {
        self.runtime = runtime;
    }

    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// Config fingerprint the running sidecar was spawned with.
    pub fn spawned_with(&self) -> Option<&str> {
        self.spawned_with.as_deref()
    }

    /// Renderer events for `computer:event` (and the overlay).
    pub fn drain_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.events)
    }

    fn broadcast(&mut self, event: &Value) {
        self.events.push(event.clone());
    }

    // ── Config ──────────────────────────────────────────────────────────

    /// Renderer tells where the gateway is and the device key.
    pub fn configure(&mut self, patch: &Value) -> Value {
        let mode = patch.get("mode").and_then(Value::as_str);
        if mode == Some("byok") {
            let Some(provider) = &self.byok_provider else {
                return json!({ "ok": false, "error": "custom API is only available on a Lifetime licence" });
            };
            if !provider.allowed() {
                return json!({ "ok": false, "error": "custom API is only available on a Lifetime licence" });
            }
            let or_key = provider.get_key().unwrap_or_default().trim().to_string();
            if or_key.is_empty() {
                // BYOK without a key is locked to BYOK: never fall back to Cloud.
                if self.mode != "byok" || self.byok_key.is_some() {
                    self.mode = "byok".to_string();
                    self.byok_key = None;
                    self.apply_config_change();
                }
                return json!({ "ok": false, "error": BYOK_NO_KEY_ERROR, "code": BYOK_NO_KEY_CODE });
            }
            if self.mode == "byok" && self.byok_key.as_deref() == Some(or_key.as_str()) {
                return json!({ "ok": true, "changed": false });
            }
            self.mode = "byok".to_string();
            self.byok_key = Some(or_key);
            self.apply_config_change();
            return json!({ "ok": true, "changed": true });
        }

        let base = patch.get("baseUrl").and_then(Value::as_str).unwrap_or("").trim_end_matches('/').to_string();
        let key = patch.get("apiKey").and_then(Value::as_str).unwrap_or("").to_string();
        if self.mode == "cloud" && Some(base.clone()) == self.cloud_base_url && Some(key.clone()) == self.cloud_api_key {
            return json!({ "ok": true, "changed": false });
        }
        self.mode = "cloud".to_string();
        self.byok_key = None;
        self.cloud_base_url = if base.is_empty() { None } else { Some(base) };
        self.cloud_api_key = if key.is_empty() { None } else { Some(key) };
        self.apply_config_change();
        json!({ "ok": true, "changed": true })
    }

    pub fn set_byok_provider(&mut self, provider: Option<Box<dyn ByokProvider + Send>>) {
        self.byok_provider = provider;
    }

    fn apply_config_change(&mut self) {
        self.failures = 0;
        if self.state == "error" {
            self.state = "idle".to_string();
            self.error = None;
        }
        if self.child.is_some() {
            if self.current.is_none() {
                self.kill_child("config changed");
            } else {
                self.restart_after_task = true;
            }
        }
        self.start_later("config");
    }

    /// In a packaged app the dev override is ignored: it is a silent billing
    /// bypass. The JS asks Electron `app.isPackaged`; here the debug/release
    /// build is the closest signal.
    // shortcut: cfg!(debug_assertions) instead of Electron's app.isPackaged.
    fn dev_override_allowed(&self) -> bool {
        cfg!(debug_assertions)
    }

    /// The exact `{ apiUrl, apiKey, route, plannerModel, groundingModel,
    /// groundingWidth, groundingHeight }` shape the runner env is built from.
    pub fn resolved_config(&self) -> Value {
        let dev = self.dev_override_allowed();
        let dev_url = if dev { std::env::var("STONIC_COMPUTER_API_URL").ok() } else { None };
        let dev_key = if dev { std::env::var("STONIC_COMPUTER_API_KEY").ok() } else { None };

        if !dev && (std::env::var("STONIC_COMPUTER_API_URL").is_ok() || std::env::var("STONIC_COMPUTER_API_KEY").is_ok()) && !self.warned_override.get() {
            self.warned_override.set(true);
            eprintln!("[Computer] STONIC_COMPUTER_API_* ignored — packaged builds always use the cloud gateway.");
        }
        if dev && dev_url.is_some() && !self.warned_override.get() {
            self.warned_override.set(true);
            eprintln!("[Computer] DEV override active: spend is NOT billed to Fonix Cloud.");
        }

        if dev_url.is_none() && self.mode == "byok" {
            let Some(key) = &self.byok_key else {
                return json!({
                    "apiUrl": null, "apiKey": null, "route": "byok",
                    "plannerModel": "", "groundingModel": "", "groundingWidth": "", "groundingHeight": "",
                });
            };
            return json!({
                "apiUrl": OPENROUTER_API_URL,
                "apiKey": key,
                "route": "byok",
                "plannerModel": BYOK_PLANNER_MODEL,
                "groundingModel": BYOK_GROUNDING_MODEL,
                "groundingWidth": "",
                "groundingHeight": "",
            });
        }

        let api_url = dev_url.or_else(|| {
            self.cloud_base_url
                .as_ref()
                .map(|base| format!("{base}{GATEWAY_COMPUTER_PATH}"))
        });
        let api_key = dev_key.or_else(|| self.cloud_api_key.clone());
        let planner = if dev { std::env::var("STONIC_COMPUTER_PLANNER_MODEL").ok() } else { None };
        let grounding = if dev { std::env::var("STONIC_COMPUTER_GROUNDING_MODEL").ok() } else { None };
        let grounding_width = if dev { std::env::var("STONIC_COMPUTER_GROUNDING_WIDTH").ok() } else { None };
        let grounding_height = if dev { std::env::var("STONIC_COMPUTER_GROUNDING_HEIGHT").ok() } else { None };
        json!({
            "apiUrl": api_url,
            "apiKey": api_key,
            "route": "cloud",
            // Logical names: the gateway maps them to real models (its env).
            "plannerModel": planner.unwrap_or_else(|| "stonic-computer-planner".to_string()),
            "groundingModel": grounding.unwrap_or_else(|| "stonic-computer-grounding".to_string()),
            // Grounding size is deliberately empty: the runner derives it from
            // the screenshot it actually sends.
            "groundingWidth": grounding_width.unwrap_or_default(),
            "groundingHeight": grounding_height.unwrap_or_default(),
        })
    }

    pub fn is_configured(&self) -> bool {
        let config = self.resolved_config();
        let url = config.get("apiUrl").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false);
        let key = config.get("apiKey").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false);
        url && key
    }

    /// The native brain's settings, from the same resolved config the sidecar
    /// gets. `None` when there is no gateway URL or no model name.
    pub fn brain_config(&self) -> Option<crate::services::computer_brain::BrainConfig> {
        let config = self.resolved_config();
        let api_url = config.get("apiUrl").and_then(Value::as_str)?.trim().to_string();
        if api_url.is_empty() {
            return None;
        }
        let api_key = config.get("apiKey").and_then(Value::as_str).unwrap_or("").to_string();
        let model = ["plannerModel", "groundingModel"]
            .iter()
            .find_map(|name| config.get(*name).and_then(Value::as_str).filter(|model| !model.is_empty()))?
            .to_string();
        Some(crate::services::computer_brain::BrainConfig { api_url, api_key, model })
    }

    fn agent_state(&self) -> &'static str {
        if self.state == "ready" && self.child.is_some() {
            return "ready";
        }
        if self.state == "starting" && self.child.is_some() {
            return "loading";
        }
        if self.state == "error" {
            return "error";
        }
        "idle"
    }

    pub fn get_status(&self) -> Value {
        let python = self.runtime.resolve_python();
        let available = python.is_some() && self.runtime.resolve_runner_script().is_some();
        let agent_state = self.agent_state();
        let loading_for = if self.state == "starting" && self.loading_since > 0 {
            ((now_ms() - self.loading_since).max(0) as f64 / 1000.0).round() as i64
        } else {
            0
        };
        json!({
            "available": available,
            "configured": self.is_configured(),
            "state": self.state,
            "agentState": agent_state,
            "agentReady": agent_state == "ready",
            "loadingFor": loading_for,
            "error": self.error,
            "busy": self.current.is_some(),
            "task": self.current.clone().unwrap_or(Value::Null),
            "screen": self.screen.clone().unwrap_or(Value::Null),
            "python": python,
            "tesseract": self.runtime.resolve_tesseract(),
        })
    }

    // ── Tasks ───────────────────────────────────────────────────────────

    fn current_str(&self, field: &str) -> Option<String> {
        self.current.as_ref()?.get(field)?.as_str().map(str::to_string)
    }

    fn set_current(&mut self, field: &str, value: Value) {
        if let Some(Value::Object(map)) = self.current.as_mut() {
            map.insert(field.to_string(), value);
        }
    }

    /// Queue a task. Returns at once; the result comes from `get_result`.
    pub fn run_task(&mut self, args: &Value) -> Value {
        let text = args.get("task").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if text.is_empty() {
            return json!({ "ok": false, "error": "task is empty" });
        }
        if self.shutting_down {
            return json!({ "ok": false, "error": "app is shutting down" });
        }
        if let Some(current) = &self.current {
            return json!({
                "ok": false, "error": "busy",
                "busyWith": { "id": current.get("id").cloned().unwrap_or(Value::Null), "task": current.get("task").cloned().unwrap_or(Value::Null) },
            });
        }
        let runtime = self.runtime.describe_runtime();
        if runtime.get("ok").and_then(Value::as_bool) != Some(true) {
            let missing = runtime.get("missing").and_then(Value::as_array).cloned().unwrap_or_default();
            let first = missing.first().and_then(Value::as_str).unwrap_or("runtime");
            for item in &missing {
                eprintln!("[Computer] Runtime incomplete: {}", item.as_str().unwrap_or(""));
            }
            return json!({ "ok": false, "error": format!("computer runtime not installed — {first}") });
        }
        if !self.is_configured() {
            if self.mode == "byok" {
                return json!({ "ok": false, "error": BYOK_NO_KEY_ERROR, "code": BYOK_NO_KEY_CODE });
            }
            return json!({ "ok": false, "error": "computer control not configured (no cloud credentials yet)" });
        }

        self.task_seq += 1;
        let id = format!("cu-{}-{:06x}", base36(now_ms() as u64), self.task_seq);
        let requested = args.get("maxSteps").and_then(Value::as_u64).filter(|n| *n > 0).unwrap_or(DEFAULT_MAX_STEPS);
        let steps = requested.min(HARD_MAX_STEPS).max(1);
        let source = args.get("source").and_then(Value::as_str).unwrap_or("unknown");
        let fast = args.get("fast").and_then(Value::as_bool).unwrap_or(false);
        let overlay = args.get("overlay").and_then(Value::as_bool).unwrap_or(true);
        self.current = Some(json!({
            "id": id.clone(), "task": text.clone(), "source": source, "startedAt": now_ms(), "step": 0,
            "maxSteps": steps, "status": "starting", "fast": fast, "overlay": overlay,
            "dispatchedAt": Value::Null,
        }));
        if self.state == "error" {
            self.state = "idle".to_string();
            self.error = None;
            self.failures = 0;
        }
        self.ever_tasked = true;
        self.register_shortcut();
        self.arm_watchdog();
        self.broadcast(&json!({ "event": "task_queued", "id": id.clone(), "task": text, "source": source, "max_steps": steps }));

        if self.child.is_some() && self.state == "ready" {
            self.dispatch();
        } else {
            self.arm_pending();
            self.clear_restart_timer();
            self.ensure_process("task");
        }
        let agent_ready = self.agent_state() == "ready"
            && self.current.as_ref().map(|t| t.get("dispatchedAt").map(|v| !v.is_null()).unwrap_or(false)).unwrap_or(false);
        json!({ "ok": true, "taskId": id, "maxSteps": steps, "agentReady": agent_ready })
    }

    /// Stop the running task (any task when `task_id` is None).
    pub fn stop(&mut self, task_id: Option<&str>) -> Value {
        let Some(current) = &self.current else {
            return json!({ "ok": false, "error": "no such task running" });
        };
        let id = current.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        if let Some(task_id) = task_id {
            if task_id != id {
                return json!({ "ok": false, "error": "no such task running" });
            }
        }
        self.set_current("status", json!("stopping"));
        let dispatched = self.current.as_ref().and_then(|t| t.get("dispatchedAt")).map(|v| !v.is_null()).unwrap_or(false);
        if !dispatched {
            self.finish_not_started(&id, json!({ "status": "stopped", "summary": "Task stopped before it started.", "error": null }));
            return json!({ "ok": true, "taskId": id });
        }
        self.send(&json!({ "cmd": "stop", "id": id }));
        self.broadcast(&json!({ "event": "stopping", "id": id }));
        // The sidecar cancels the cloud call in 1-2 s; this is the hang guard.
        if self.stop_at.is_none() {
            self.stop_at = Some(Instant::now() + Duration::from_millis(STOP_GRACE_MS));
        }
        json!({ "ok": true, "taskId": id })
    }

    pub fn get_result(&self, task_id: &str) -> Value {
        self.results.get(task_id).cloned().unwrap_or(Value::Null)
    }

    /// Long-poll replacement: the async wait is the host's loop over
    /// `tick()` + `get_result()`.
    // shortcut: no futures in a std-only module, upgrade with an async runtime.
    pub fn wait_for(&self, task_id: &str, _timeout_ms: u64) -> Value {
        self.get_result(task_id)
    }

    // ── Supervisor ──────────────────────────────────────────────────────

    fn start_later(&mut self, _why: &str) {
        if self.shutting_down || self.boot_at.is_some() {
            return;
        }
        self.boot_at = Some(Instant::now() + Duration::from_millis(BOOT_DELAY_MS));
    }

    fn clear_boot_timer(&mut self) {
        self.boot_at = None;
    }

    fn ensure_process(&mut self, why: &str) {
        if self.shutting_down || self.child.is_some() {
            return;
        }
        // Keeping it warm is off and no task has come yet: nobody needs it.
        if !self.prewarm && !self.ever_tasked && why != "task" {
            return;
        }
        if self.failures >= MAX_START_FAILURES {
            self.state = "error".to_string();
            return;
        }
        if !self.is_configured() {
            return;
        }
        let runtime = self.runtime.describe_runtime();
        if runtime.get("ok").and_then(Value::as_bool) != Some(true) {
            if !self.warned_runtime {
                self.warned_runtime = true;
                let missing = runtime.get("missing").and_then(Value::as_array).cloned().unwrap_or_default();
                let names: Vec<String> = missing.iter().filter_map(Value::as_str).map(str::to_string).collect();
                eprintln!("[Computer] Runtime incomplete — sidecar cannot start: {}", names.join(", "));
            }
            return;
        }
        self.clear_restart_timer();
        let config = self.resolved_config();
        let fp = fingerprint(&config);
        self.spawn(&config, fp);
    }

    fn schedule_restart(&mut self, killed_by: Option<&str>, reached_ready: bool, reason: &str) {
        if self.shutting_down || killed_by == Some("app quit") || self.child.is_some() || self.restart_at.is_some() {
            return;
        }
        let deliberate = killed_by.is_some();
        if !reached_ready && !deliberate {
            self.failures += 1;
        } else if reached_ready {
            self.failures = 0;
        } else if matches!(killed_by, Some("load stalled") | Some("load timeout")) {
            self.failures += 1;
        }

        if self.failures >= MAX_START_FAILURES {
            self.state = "error".to_string();
            self.error = Some(format!("computer agent failed to start {} times ({reason})", self.failures));
            if let Some(task) = self.current.clone() {
                if task.get("dispatchedAt").map(Value::is_null).unwrap_or(true) {
                    let id = task.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                    self.finish_not_started(
                        &id,
                        json!({ "status": "error", "summary": format!("Computer agent could not start: {reason}. Please try again."), "error": reason }),
                    );
                }
            }
            return;
        }
        let index = (self.failures.max(1) as usize).min(RESTART_BACKOFF_STEPS.len()) - 1;
        let step = RESTART_BACKOFF_STEPS[index];
        let delay = if deliberate { RESTART_BACKOFF_MS.min(1000) } else { RESTART_MAX_MS.min(RESTART_BACKOFF_MS * step) };
        self.restart_at = Some(Instant::now() + Duration::from_millis(delay));
    }

    fn clear_restart_timer(&mut self) {
        self.restart_at = None;
    }

    // ── Child process ───────────────────────────────────────────────────

    fn spawn(&mut self, config: &Value, fp: String) {
        let Some(python) = self.runtime.python.clone() else { return };
        let Some(runner) = self.runtime.runner.clone() else { return };
        self.state = "starting".to_string();
        self.error = None;
        self.spawned_with = Some(fp);
        self.loading_since = now_ms();
        self.loading_for = 0;
        self.child_seq += 1;
        let child_id = self.child_seq;

        let mut command = Command::new(&python);
        command.arg(&runner);
        if let Some(dir) = runner.parent() {
            command.current_dir(dir);
        }
        command.env("PYTHONIOENCODING", "utf-8").env("PYTHONUNBUFFERED", "1");
        // Keep the sidecar's __pycache__ out of resources/: the venv and the
        // stonic-computer scripts are shipped files, not a build folder.
        let pycache = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("APPDATA"))
            .map(|base| PathBuf::from(base).join("Fonix_Gen1").join("pycache-computer"))
            .unwrap_or_else(|| std::env::temp_dir().join("fonix-pycache-computer"));
        command.env("PYTHONPYCACHEPREFIX", pycache);
        for (key, value) in &self.runtime.launch_env {
            command.env(key, value);
        }
        let env_pairs = [
            ("STONIC_COMPUTER_API_URL", config.get("apiUrl").cloned()),
            ("STONIC_COMPUTER_API_KEY", config.get("apiKey").cloned()),
            ("STONIC_COMPUTER_ROUTE", config.get("route").cloned()),
            ("STONIC_COMPUTER_PLANNER_MODEL", config.get("plannerModel").cloned()),
            ("STONIC_COMPUTER_GROUNDING_MODEL", config.get("groundingModel").cloned()),
            ("STONIC_COMPUTER_GROUNDING_WIDTH", config.get("groundingWidth").cloned()),
            ("STONIC_COMPUTER_GROUNDING_HEIGHT", config.get("groundingHeight").cloned()),
        ];
        for (key, value) in env_pairs {
            let text = match value {
                Some(Value::String(text)) => text,
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };
            // Empty width/height means "work it out yourself" (never a stale env).
            let text = if (key.ends_with("WIDTH") || key.ends_with("HEIGHT")) && text.is_empty() {
                "0".to_string()
            } else {
                text
            };
            command.env(key, text);
        }
        if let Some(tesseract) = self.runtime.resolve_tesseract() {
            command.env("STONIC_COMPUTER_TESSERACT", tesseract);
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }

        let mut process = match command.spawn() {
            Ok(process) => process,
            Err(err) => {
                self.state = "idle".to_string();
                self.error = Some(err.to_string());
                self.schedule_restart(None, false, &err.to_string());
                return;
            }
        };

        let (tx, rx) = mpsc::channel::<String>();
        if let Some(stdout) = process.stdout.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        let stderr_tail = Arc::new(Mutex::new(Vec::<String>::new()));
        if let Some(stderr) = process.stderr.take() {
            let tail = stderr_tail.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if line.trim().is_empty() {
                        continue;
                    }
                    eprintln!("[Computer/py] {line}");
                    if let Ok(mut tail) = tail.lock() {
                        tail.push(line);
                        if tail.len() > 40 {
                            tail.remove(0);
                        }
                    }
                }
            });
        }

        self.child = Some(ChildHandle {
            id: child_id,
            process,
            lines: rx,
            stderr: stderr_tail,
            ready: false,
            kill_reason: None,
        });
        self.arm_load_timers();
    }

    fn arm_load_timers(&mut self) {
        self.arm_load_stall();
        self.load_cap_at = Some(Instant::now() + Duration::from_millis(LOAD_HARD_CAP_MS));
    }

    fn arm_load_stall(&mut self) {
        self.load_stall_at = Some(Instant::now() + Duration::from_millis(LOAD_STALL_MS));
    }

    fn clear_load_timers(&mut self) {
        self.load_stall_at = None;
        self.load_cap_at = None;
    }

    fn send(&mut self, message: &Value) -> bool {
        let Some(child) = self.child.as_mut() else { return false };
        let Some(stdin) = child.process.stdin.as_mut() else { return false };
        let line = format!("{message}\n");
        match stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()) {
            Ok(()) => true,
            Err(err) => {
                eprintln!("[Computer] Could not send to the sidecar: {err}");
                false
            }
        }
    }

    // ── Lines from the sidecar ──────────────────────────────────────────

    fn on_line(&mut self, line: &str) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            eprintln!("[Computer/py] {line}");
            return;
        };
        let name = event.get("event").and_then(Value::as_str).unwrap_or("").to_string();
        match name.as_str() {
            "booting" => {
                if let Some(screen) = event.get("screen") {
                    self.screen = Some(screen.clone());
                }
                self.arm_load_stall();
            }
            "loading" => {
                self.loading_for = event.get("elapsed").and_then(Value::as_i64).unwrap_or(0);
                self.arm_load_stall();
                if let Some(current) = &self.current {
                    if current.get("dispatchedAt").map(Value::is_null).unwrap_or(true) {
                        let id = current.get("id").cloned().unwrap_or(Value::Null);
                        let stage = event.get("stage").and_then(Value::as_str).unwrap_or("loading agent");
                        self.broadcast(&json!({ "event": "task_starting", "id": id, "elapsed": self.loading_for, "stage": stage }));
                    }
                }
                self.broadcast(&json!({ "event": "agent_state", "state": "loading", "loadingFor": self.loading_for }));
                return;
            }
            "ready" => {
                self.state = "ready".to_string();
                self.error = None;
                if let Some(screen) = event.get("screen") {
                    self.screen = Some(screen.clone());
                }
                if let Some(child) = self.child.as_mut() {
                    child.ready = true;
                }
                self.failures = 0;
                self.clear_load_timers();
                self.broadcast(&json!({ "event": "agent_state", "state": "ready" }));
                let dispatch = self
                    .current
                    .as_ref()
                    .map(|t| {
                        t.get("dispatchedAt").map(Value::is_null).unwrap_or(true)
                            && t.get("status").and_then(Value::as_str) == Some("starting")
                    })
                    .unwrap_or(false);
                if dispatch {
                    self.dispatch();
                }
                return;
            }
            "load_error" => {
                let message = event.get("message").and_then(Value::as_str).unwrap_or("agent load failed");
                eprintln!("[Computer] Agent load failed: {message}");
                self.error = Some(message.to_string());
            }
            "warm" => {}
            "task_started" => {
                let id = event.get("id").and_then(Value::as_str).unwrap_or("");
                if self.current_str("id").as_deref() == Some(id) {
                    self.set_current("status", json!("running"));
                    self.clear_start_timer();
                }
            }
            "task_starting" => {
                let id = event.get("id").and_then(Value::as_str).unwrap_or("");
                let matches = self.current_str("id").as_deref() == Some(id)
                    && self.current_str("status").as_deref() == Some("starting");
                if matches {
                    if let Some(dispatched) = self.current.as_ref().and_then(|t| t.get("dispatchedAt")).and_then(Value::as_i64) {
                        if now_ms() - dispatched < START_HARD_CAP_MS as i64 {
                            self.arm_start_timer(id);
                        }
                    }
                }
            }
            "step" => {
                let id = event.get("id").and_then(Value::as_str).unwrap_or("");
                if self.current_str("id").as_deref() == Some(id) {
                    self.set_current("step", event.get("step").cloned().unwrap_or(json!(0)));
                    self.set_current("status", json!("running"));
                    self.set_current("thought", event.get("thought").cloned().unwrap_or(Value::Null));
                }
            }
            "task_done" => {
                self.finish(event.clone());
            }
            "error" => {
                let message = event.get("message").and_then(Value::as_str).unwrap_or("");
                let id = event.get("id").and_then(Value::as_str).unwrap_or("");
                if !id.is_empty() && self.current_str("id").as_deref() == Some(id) {
                    if message == "busy" {
                        // Sidecar and manager disagree about the running task:
                        // replace the process and retry the same task.
                        self.kill_child("busy");
                    } else {
                        let id = id.to_string();
                        self.finish(json!({
                            "id": id, "status": "error", "steps": 0,
                            "summary": format!("Computer agent error: {message}"), "error": message, "notes": [],
                        }));
                    }
                }
            }
            _ => {}
        }
        self.broadcast(&event);
    }

    fn finish(&mut self, mut result: Value) {
        let id = result.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        if self.current_str("id").as_deref() == Some(id.as_str()) {
            if let (Some(task), Some(map)) = (self.current.as_ref(), result.as_object_mut()) {
                map.insert("task".to_string(), task.get("task").cloned().unwrap_or(Value::Null));
                map.insert("source".to_string(), task.get("source").cloned().unwrap_or(Value::Null));
                map.insert("startedAt".to_string(), task.get("startedAt").cloned().unwrap_or(Value::Null));
            }
            self.current = None;
            self.owner = None;
        }
        if let Value::Object(map) = &mut result {
            map.insert("finishedAt".to_string(), json!(now_ms()));
        }
        self.results.insert(id.clone(), result.clone());
        self.result_order.push_back(id);
        while self.result_order.len() > RESULT_HISTORY {
            if let Some(old) = self.result_order.pop_front() {
                self.results.remove(&old);
            }
        }
        self.stop_at = None;
        self.watchdog_at = None;
        self.start_at = None;
        self.pending_at = None;
        self.unregister_shortcut();
        if self.restart_after_task && self.child.is_some() && !self.shutting_down {
            self.restart_after_task = false;
            self.kill_child("config changed");
        }
        if self.child.is_none() && self.restart_at.is_none() && !self.shutting_down {
            self.start_later("after task");
        }
        super::agent_cursor::restore_cursor();
        restore_system_cursors();
    }

    fn finish_not_started(&mut self, task_id: &str, outcome: Value) {
        let mut result = json!({ "id": task_id, "steps": 0, "seconds": 0, "notes": [] });
        if let (Some(map), Some(extra)) = (result.as_object_mut(), outcome.as_object()) {
            for (key, value) in extra {
                map.insert(key.clone(), value.clone());
            }
        }
        self.finish(result.clone());
        // The JS spreads the whole result into the HUD event.
        let mut event = json!({ "event": "task_done" });
        if let (Some(map), Some(result_map)) = (event.as_object_mut(), result.as_object()) {
            for (key, value) in result_map {
                map.insert(key.clone(), value.clone());
            }
        }
        self.broadcast(&event);
    }

    fn detach_and_kill(&mut self, why: &str) {
        let Some(mut handle) = self.child.take() else { return };
        handle.kill_reason = Some(why.to_string());
        let pid = handle.process.id();
        // Kill the tree first: once the root is reaped the pid may be gone.
        kill_process_tree(pid);
        let _ = handle.process.kill();
        let _ = handle.process.wait();
        self.state = "idle".to_string();
        self.clear_load_timers();
        self.after_exit(handle, why.to_string());
    }

    fn after_exit(&mut self, handle: ChildHandle, reason: String) {
        let reached_ready = handle.ready;
        let killed_by = handle.kill_reason.clone();
        let mine = self.owner == Some(handle.id);
        let _ = &handle.stderr;
        self.state = "idle".to_string();

        // Supervisor first, so a task retry knows a new process is coming.
        self.schedule_restart(killed_by.as_deref(), reached_ready, &reason);

        if let Some(task) = self.current.clone() {
            if mine {
                let steps = task.get("step").and_then(Value::as_i64).unwrap_or(0);
                if let Some(killed) = killed_by.as_deref().filter(|k| START_FAILURES.contains(k)) {
                    self.retry_or_finish(killed);
                } else {
                    let killed = killed_by.as_deref();
                    let outcome = if killed == Some("stop timeout") || killed == Some("app quit") {
                        json!({ "status": "stopped", "summary": format!("Task stopped after {steps} steps."), "error": null })
                    } else if killed == Some("watchdog") {
                        json!({
                            "status": "error",
                            "summary": format!("Task ran past its {}-minute limit after {steps} steps and was stopped. It may be stuck on a screen it cannot get past.", TASK_WATCHDOG_MS / 60000),
                            "error": "watchdog timeout",
                        })
                    } else {
                        json!({ "status": "error", "summary": format!("Computer agent process died ({reason}) after {steps} steps."), "error": reason })
                    };
                    let id = task.get("id").cloned().unwrap_or(Value::Null);
                    let mut result = json!({ "id": id, "steps": steps, "notes": [] });
                    if let (Some(map), Some(extra)) = (result.as_object_mut(), outcome.as_object()) {
                        for (key, value) in extra {
                            map.insert(key.clone(), value.clone());
                        }
                    }
                    self.finish(result);
                }
            } else if task.get("dispatchedAt").map(Value::is_null).unwrap_or(true) && killed_by.as_deref() == Some("app quit") {
                let id = task.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                self.finish_not_started(&id, json!({ "status": "stopped", "summary": "Task stopped before it started.", "error": null }));
            }
        }
        // Only when nothing is left queued: the HUD stays 'starting' otherwise.
        if self.current.is_none() {
            self.broadcast(&json!({ "event": "process_exit", "reason": reason }));
        }
        super::agent_cursor::restore_cursor();
        restore_system_cursors();
    }

    // ── Dispatch, start guard, one retry ───────────────────────────────

    fn dispatch(&mut self) {
        let Some(task) = self.current.clone() else { return };
        let Some(child_id) = self.child.as_ref().map(|c| c.id) else { return };
        self.owner = Some(child_id);
        self.set_current("dispatchedAt", json!(now_ms()));
        self.clear_pending_timer();
        let id = task.get("id").cloned().unwrap_or(Value::Null);
        let text = task.get("task").cloned().unwrap_or(Value::Null);
        let max_steps = task.get("maxSteps").cloned().unwrap_or(Value::Null);
        let fast = task.get("fast").cloned().unwrap_or(json!(false));
        let overlay = task.get("overlay").cloned().unwrap_or(json!(true));
        let sent = self.send(&json!({ "cmd": "run", "id": id, "task": text, "max_steps": max_steps, "fast": fast, "overlay": overlay }));
        if !sent {
            self.kill_child("not delivered");
            return;
        }
        // The sidecar begins this task now: swap in the agent cursor (guarded
        // inside agent_cursor, so repeats are no-ops).
        super::agent_cursor::set_agent_cursor();
        self.arm_start_timer_from_current();
    }

    fn arm_start_timer_from_current(&mut self) {
        let Some(id) = self.current_str("id") else { return };
        self.arm_start_timer(&id);
    }

    fn arm_start_timer(&mut self, _task_id: &str) {
        self.start_at = Some(Instant::now() + Duration::from_millis(START_TIMEOUT_MS));
    }

    fn clear_start_timer(&mut self) {
        self.start_at = None;
    }

    fn arm_pending(&mut self) {
        self.pending_at = Some(Instant::now() + Duration::from_millis(PENDING_MAX_MS));
    }

    fn clear_pending_timer(&mut self) {
        self.pending_at = None;
    }

    fn retry_or_finish(&mut self, why: &str) {
        let Some(task) = self.current.clone() else { return };
        self.clear_start_timer();
        let id = task.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        if task.get("status").and_then(Value::as_str) == Some("stopping") {
            self.finish_not_started(&id, json!({ "status": "stopped", "summary": "Task stopped before it started.", "error": null }));
            return;
        }
        if task.get("retried").and_then(Value::as_bool) != Some(true) {
            self.set_current("retried", json!(true));
            self.set_current("dispatchedAt", Value::Null);
            self.set_current("status", json!("starting"));
            self.owner = None;
            self.arm_pending();
            if self.child.is_some() && self.state == "ready" {
                self.dispatch();
            } else {
                self.ensure_process("retry");
            }
            return;
        }
        self.finish_not_started(
            &id,
            json!({ "status": "error", "summary": format!("Computer agent did not start ({why}). Please try again."), "error": why }),
        );
    }

    // ── Watchdog / shortcut ────────────────────────────────────────────

    fn arm_watchdog(&mut self) {
        self.watchdog_at = Some(Instant::now() + Duration::from_millis(TASK_WATCHDOG_MS));
    }

    fn register_shortcut(&mut self) {
        // shortcut: Electron globalShortcut is not available here, the host
        // registers EMERGENCY_SHORTCUT and calls stop(None) itself.
    }

    fn unregister_shortcut(&mut self) {}

    // ── Timers ─────────────────────────────────────────────────────────

    fn due(deadline: &Option<Instant>) -> bool {
        deadline.map(|at| Instant::now() >= at).unwrap_or(false)
    }

    /// Advance every timer and read the sidecar's output. Call it often.
    pub fn tick(&mut self) {
        self.pump();
        if Self::due(&self.boot_at) {
            self.boot_at = None;
            self.ensure_process("config");
        }
        if Self::due(&self.restart_at) {
            self.restart_at = None;
            self.ensure_process("restart");
        }
        if Self::due(&self.load_stall_at) {
            self.load_stall_at = None;
            if self.child.is_some() && self.state == "starting" {
                eprintln!("[Computer] Sidecar silent for {}s while loading — replacing it.", LOAD_STALL_MS / 1000);
                self.kill_child("load stalled");
            }
        }
        if Self::due(&self.load_cap_at) {
            self.load_cap_at = None;
            if self.child.is_some() && self.state == "starting" {
                eprintln!("[Computer] Agent did not load within {} minutes — replacing the process.", LOAD_HARD_CAP_MS / 60000);
                self.kill_child("load timeout");
            }
        }
        if Self::due(&self.stop_at) {
            self.stop_at = None;
            if self.current.is_some() {
                self.kill_child("stop timeout");
            }
        }
        if Self::due(&self.start_at) {
            self.start_at = None;
            let starting = self.current_str("status").as_deref() == Some("starting");
            if starting {
                eprintln!("[Computer] Task did not start within {}s — replacing the sidecar.", START_TIMEOUT_MS / 1000);
                if self.child.is_some() {
                    self.kill_child("start timeout");
                } else {
                    self.retry_or_finish("start timeout");
                }
            }
        }
        if Self::due(&self.pending_at) {
            self.pending_at = None;
            let waiting = self
                .current
                .as_ref()
                .map(|t| t.get("dispatchedAt").map(Value::is_null).unwrap_or(true))
                .unwrap_or(false);
            if waiting {
                let id = self.current_str("id").unwrap_or_default();
                self.finish_not_started(
                    &id,
                    json!({
                        "status": "error",
                        "summary": format!("Computer agent is still loading after {} minutes. Please try again shortly.", PENDING_MAX_MS / 60000),
                        "error": "agent not ready",
                    }),
                );
            }
        }
        if Self::due(&self.watchdog_at) {
            self.watchdog_at = None;
            if self.current.is_some() {
                if self.child.is_some() {
                    self.kill_child("watchdog");
                } else {
                    let id = self.current_str("id").unwrap_or_default();
                    self.finish_not_started(&id, json!({ "status": "error", "summary": "Task timed out before the agent could start.", "error": "watchdog timeout" }));
                }
            }
        }
    }

    fn pump(&mut self) {
        loop {
            let next = self.child.as_ref().map(|h| h.lines.try_recv());
            match next {
                Some(Ok(line)) => self.on_line(&line),
                Some(Err(TryRecvError::Empty)) | None => break,
                Some(Err(TryRecvError::Disconnected)) => {
                    self.handle_natural_exit();
                    return;
                }
            }
        }
        let exited = self.child.as_mut().and_then(|h| h.process.try_wait().ok().flatten());
        if let Some(status) = exited {
            let reason = format!("exit {}", status.code().unwrap_or(-1));
            self.handle_natural_exit_with(reason);
        }
    }

    fn handle_natural_exit(&mut self) {
        self.handle_natural_exit_with("sidecar closed its output".to_string());
    }

    fn handle_natural_exit_with(&mut self, reason: String) {
        let Some(handle) = self.child.take() else { return };
        self.clear_load_timers();
        self.after_exit(handle, reason);
    }

    fn kill_child(&mut self, why: &str) {
        self.detach_and_kill(why);
    }

    /// App is quitting: stop the supervisor, kill the whole tree now.
    pub fn shutdown(&mut self) {
        self.shutting_down = true;
        self.boot_at = None;
        self.restart_at = None;
        self.clear_load_timers();
        self.watchdog_at = None;
        self.start_at = None;
        self.pending_at = None;
        self.stop_at = None;
        self.unregister_shortcut();
        if self.child.is_some() {
            self.send(&json!({ "cmd": "shutdown" }));
            self.kill_child("app quit");
        }
        super::agent_cursor::restore_cursor();
        restore_system_cursors();
    }
}
