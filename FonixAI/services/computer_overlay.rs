// Port of FONIX-GEN1/Fonix/services/computer-overlay.js.
//
// The overlay's state reducer: computer-manager events become the HUD snapshot,
// the Python overlay's JSON lines update layout/readiness/stop, and the
// hide/leave/idle deadlines are tracked. Commands for the Python HUD are queued
// in an outbox; main/ipc/computer_handlers.rs owns the process that drains it.

use serde_json::{json, Map, Value};

pub const LINGER_MS: u64 = 6000;
pub const LEAVE_MS: u64 = 450;
pub const IDLE_MS: u64 = 15 * 60 * 1000;
pub const HISTORY_MAX: usize = 40;

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(_) => true,
    }
}

fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => i.to_string(),
            (None, Some(f)) if f.fract() == 0.0 && f.abs() < 1e21 => format!("{}", f as i64),
            (None, Some(f)) => f.to_string(),
            _ => n.to_string(),
        },
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn js_number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Null) | None | Some(Value::Bool(false)) => 0.0,
        _ => 0.0,
    }
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn opt(value: &Value, key: &str) -> Option<Value> {
    value.get(key).cloned()
}

/// JS object property assignment: `undefined` removes the key.
fn set(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    match value {
        Some(value) => {
            map.insert(key.to_string(), value);
        }
        None => {
            map.remove(key);
        }
    }
}

/// `a || b`.
fn fallback(a: Option<Value>, b: Option<Value>) -> Option<Value> {
    if a.as_ref().map(js_truthy).unwrap_or(false) {
        a
    } else {
        b
    }
}

/// `a ?? b`.
fn nullish(a: Option<Value>, b: Option<Value>) -> Option<Value> {
    match a {
        Some(Value::Null) | None => b,
        other => other,
    }
}

/// `value || null`.
fn or_null(value: Option<Value>) -> Value {
    match value {
        Some(value) if js_truthy(&value) => value,
        _ => Value::Null,
    }
}

pub struct ComputerOverlay {
    state: Value,
    layout: Option<Value>,
    ready: bool,
    destroyed: bool,
    outbox: Vec<Value>,
    leave_at: Option<u64>,
    linger_at: Option<u64>,
    idle_at: Option<u64>,
}

impl Default for ComputerOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl ComputerOverlay {
    pub fn new() -> Self {
        Self {
            state: json!({ "phase": "idle" }),
            layout: None,
            ready: false,
            destroyed: false,
            outbox: Vec::new(),
            leave_at: None,
            linger_at: None,
            idle_at: None,
        }
    }

    pub fn get_state(&self) -> Value {
        self.state.clone()
    }

    pub fn layout(&self) -> Option<Value> {
        self.layout.clone()
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// Whether the HUD process should exist right now. The host owns it
    /// (main/ipc/computer_handlers.rs) and spawns it lazily, so this only
    /// reports; nothing is started from here.
    pub fn ensure_process(&mut self) -> Result<(), &'static str> {
        if self.destroyed {
            return Err("overlay destroyed");
        }
        match self.state.get("phase").and_then(Value::as_str) {
            Some("starting") | Some("running") | Some("stopping") => Ok(()),
            _ => Err("overlay idle"),
        }
    }

    /// Commands for the Python process, in order: `state`, `hide`, `shutdown`.
    pub fn take_commands(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.outbox)
    }

    pub fn next_deadline(&self) -> Option<u64> {
        [self.leave_at, self.linger_at, self.idle_at]
            .into_iter()
            .flatten()
            .min()
    }

    fn clear_timers(&mut self) {
        self.leave_at = None;
        self.linger_at = None;
        self.idle_at = None;
    }

    fn push_state(&mut self) {
        if !self.ready {
            return;
        }
        self.outbox
            .push(json!({ "cmd": "state", "state": self.state.clone() }));
    }

    fn schedule_hide(&mut self, now_ms: u64) {
        self.clear_timers();
        self.leave_at = Some(now_ms + (LINGER_MS - LEAVE_MS));
        self.linger_at = Some(now_ms + LINGER_MS);
    }

    fn arm_idle(&mut self, now_ms: u64) {
        self.idle_at = Some(now_ms + IDLE_MS);
    }

    fn hide_now(&mut self, now_ms: u64) {
        self.clear_timers();
        self.state = json!({ "phase": "idle" });
        self.outbox.push(json!({ "cmd": "hide" }));
        self.arm_idle(now_ms);
    }

    fn kill(&mut self, _why: &str) {
        if !self.ready {
            return;
        }
        self.ready = false;
        self.outbox.push(json!({ "cmd": "shutdown" }));
    }

    /// Advance the leave/linger/idle deadlines. The JS uses timers; call this
    /// from whatever tick loop the host has.
    pub fn tick(&mut self, now_ms: u64) {
        if let Some(at) = self.leave_at {
            if now_ms >= at {
                self.leave_at = None;
                if let Value::Object(map) = &mut self.state {
                    map.insert("leaving".into(), json!(true));
                }
                self.push_state();
            }
        }
        if let Some(at) = self.linger_at {
            if now_ms >= at {
                self.linger_at = None;
                self.hide_now(now_ms);
            }
        }
        if let Some(at) = self.idle_at {
            if now_ms >= at {
                self.idle_at = None;
                if self.state.get("phase").and_then(Value::as_str) == Some("idle") {
                    self.kill("idle");
                }
            }
        }
    }

    /// One ComputerManager event (the JS `event()`), reduced into the HUD state.
    pub fn event(&mut self, ev: &Value, now_ms: u64) {
        if self.destroyed || ev.get("event").and_then(Value::as_str).is_none() {
            return;
        }
        let kind = ev.get("event").and_then(Value::as_str).unwrap_or("");
        let s = self.state.clone();
        match kind {
            "task_queued" => {
                self.clear_timers();
                let mut map = Map::new();
                map.insert("phase".into(), json!("starting"));
                set(&mut map, "id", opt(ev, "id"));
                set(&mut map, "task", opt(ev, "task"));
                map.insert(
                    "source".into(),
                    fallback(opt(ev, "source"), Some(json!("unknown")))
                        .unwrap_or_else(|| json!("unknown")),
                );
                set(&mut map, "maxSteps", opt(ev, "max_steps"));
                map.insert("step".into(), json!(0));
                map.insert("startedAt".into(), json!(now_ms));
                map.insert("history".into(), json!([]));
                self.state = Value::Object(map);
                let _ = self.ensure_process();
            }
            "task_starting" => {
                // The sidecar's heartbeat: "alive, loading the agent".
                let phase = s.get("phase").and_then(Value::as_str).unwrap_or("");
                let same_id = match (
                    ev.get("id").and_then(Value::as_str),
                    s.get("id").and_then(Value::as_str),
                ) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                };
                if phase != "starting" || !same_id {
                    return;
                }
                let mut map = object(&s);
                let elapsed = js_number(ev.get("elapsed"));
                map.insert(
                    "loadingFor".into(),
                    json!(if elapsed.is_finite() { elapsed } else { 0.0 }),
                );
                self.state = Value::Object(map);
            }
            "task_started" => {
                let phase = s.get("phase").and_then(Value::as_str).unwrap_or("");
                let same_id = match (
                    ev.get("id").and_then(Value::as_str),
                    s.get("id").and_then(Value::as_str),
                ) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                };
                if phase == "idle" || !same_id {
                    return;
                }
                let mut map = object(&s);
                map.insert("phase".into(), json!("running"));
                set(&mut map, "id", fallback(opt(ev, "id"), opt(&s, "id")));
                set(&mut map, "maxSteps", nullish(opt(ev, "max_steps"), opt(&s, "maxSteps")));
                self.state = Value::Object(map);
            }
            "step" => {
                let phase = s.get("phase").and_then(Value::as_str).unwrap_or("");
                let same_id = match (
                    ev.get("id").and_then(Value::as_str),
                    s.get("id").and_then(Value::as_str),
                ) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                };
                if phase == "idle" || !same_id {
                    return;
                }
                let mut map = object(&s);
                map.insert(
                    "phase".into(),
                    json!(if phase == "stopping" { "stopping" } else { "running" }),
                );
                set(&mut map, "step", opt(ev, "step"));
                set(&mut map, "maxSteps", nullish(opt(ev, "max_steps"), opt(&s, "maxSteps")));
                set(&mut map, "thought", fallback(opt(ev, "thought"), opt(&s, "thought")));
                set(&mut map, "action", opt(ev, "action"));

                let mut history = s
                    .get("history")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let started = s.get("startedAt").and_then(Value::as_u64).unwrap_or(now_ms);
                history.push(json!({
                    "step": ev.get("step").cloned().unwrap_or(Value::Null),
                    "thought": ev.get("thought").and_then(Value::as_str).unwrap_or(""),
                    "action": ev.get("action").and_then(Value::as_str).unwrap_or(""),
                    "at": now_ms.saturating_sub(started),
                }));
                if history.len() > HISTORY_MAX {
                    let extra = history.len() - HISTORY_MAX;
                    history.drain(0..extra);
                }
                map.insert("history".into(), Value::Array(history));
                self.state = Value::Object(map);
            }
            "stopping" => {
                let phase = s.get("phase").and_then(Value::as_str).unwrap_or("");
                if phase == "idle" || phase == "done" {
                    return;
                }
                let mut map = object(&s);
                map.insert("phase".into(), json!("stopping"));
                self.state = Value::Object(map);
            }
            "task_done" => {
                let phase = s.get("phase").and_then(Value::as_str).unwrap_or("");
                let same_id = match (
                    ev.get("id").and_then(Value::as_str),
                    s.get("id").and_then(Value::as_str),
                ) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                };
                if phase == "idle" || !same_id {
                    return;
                }
                let mut map = object(&s);
                map.insert("phase".into(), json!("done"));
                set(&mut map, "status", opt(ev, "status"));
                set(&mut map, "summary", opt(ev, "summary"));
                set(&mut map, "steps", nullish(opt(ev, "steps"), opt(&s, "step")));
                map.insert("finishedAt".into(), json!(now_ms));
                self.state = Value::Object(map);
                self.schedule_hide(now_ms);
            }
            "process_exit" => {
                // task_done usually came first; a process without one just hides.
                if s.get("phase").and_then(Value::as_str) != Some("done")
                    && s.get("phase").and_then(Value::as_str) != Some("idle")
                {
                    self.hide_now(now_ms);
                }
                return;
            }
            _ => return,
        }
        self.push_state();
    }

    /// One JSON line from the overlay process. `stop` returns the task id the
    /// caller should hand to `manager.stop()`; other lines return None.
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let ev: Value = serde_json::from_str(line).ok()?;
        match ev.get("event").and_then(Value::as_str) {
            Some("ready") => {
                self.ready = true;
                self.push_state();
                None
            }
            Some("layout") => {
                self.layout = Some(json!({
                    "pill": or_null(ev.get("pill").cloned()),
                    "stop": or_null(ev.get("stop").cloned()),
                    "panel": or_null(ev.get("panel").cloned()),
                }));
                None
            }
            Some("stop") => {
                let id = fallback(opt(&ev, "id"), self.state.get("id").cloned())
                    .unwrap_or(Value::Null);
                Some(if id.is_null() { String::new() } else { js_string(&id) })
            }
            Some("error") => None,
            _ => None,
        }
    }

    /// The HUD process is gone; the next one has to say `ready` again.
    pub fn process_exited(&mut self) {
        self.ready = false;
    }

    /// The app is shutting down.
    pub fn destroy(&mut self) {
        self.destroyed = true;
        self.clear_timers();
        self.state = json!({ "phase": "idle" });
        if self.ready {
            self.ready = false;
            self.outbox.push(json!({ "cmd": "shutdown" }));
        }
    }
}
