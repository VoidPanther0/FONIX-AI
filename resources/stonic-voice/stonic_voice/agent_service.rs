//! Rust port of `stonic_voice/agent_service.py`.
//! Engine lifecycle: start/stop, ready port + token, event cleaning for
//! work / visual / world / soul / run, and the config the engine is started
//! with.

use std::sync::LazyLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Engine state machine constants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineState {
    Stopped,
    Starting,
    Ready,
    Error { code: String, message: String },
}

impl Default for EngineState {
    fn default() -> Self {
        EngineState::Stopped
    }
}

/// Engine config from the beta config file.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub mode: String,
    pub provider: String,
    pub keys: Map<String, Value>,
    pub cloud: Value,
    pub keys_hint: Map<String, String>,
    pub missing: Vec<String>,
    pub ready: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            mode: "custom".to_string(),
            provider: "gemini".to_string(),
            keys: Map::new(),
            cloud: json!({ "signedIn": false }),
            keys_hint: Map::new(),
            missing: Vec::new(),
            ready: false,
        }
    }
}

/// Pending work item that telemetry tracks.
#[derive(Debug, Clone)]
pub struct PendingWork {
    pub kind: String,
    pub started_at: f64,
    pub duration_ms: f64,
}

impl PendingWork {
    pub fn new(kind: &str) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        PendingWork {
            kind: kind.to_string(),
            started_at: now,
            duration_ms: 0.0,
        }
    }

    pub fn set_duration(&mut self, ms: f64) {
        self.duration_ms = ms;
    }
}

/// Main engine manager state.
#[derive(Debug, Clone)]
pub struct EngineManager {
    pub state: EngineState,
    pub config: EngineConfig,
    pub port: LazyLock<Option<u16>>,
    pub token: LazyLock<Option<String>>,
    pub events: LazyLock<Vec<Value>>,
    pub pending: LazyLock<Vec<PendingWork>>,
    pub runs: LazyLock<Vec<Value>>,
    pub child_pid: LazyLock<Option<u32>>,
}

impl Default for EngineManager {
    fn default() -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        EngineManager {
            state: EngineState::default(),
            config: EngineConfig::default(),
            port: LazyLock::new(|| None),
            token: LazyLock::new(|| None),
            events: LazyLock::new(|| Vec::new()),
            pending: LazyLock::new(|| Vec::new()),
            runs: LazyLock::new(|| Vec::new()),
            child_pid: LazyLock::new(|| None),
        }
    }
}

impl EngineManager {
    pub fn new_state(state: EngineState) -> Self {
        EngineManager {
            state,
            ..Default::default()
        }
    }

    pub fn set_state(&mut self, state: EngineState, error: Option<Value>) {
        self.state = state;
        // Broadcast event like Python version
        let _ = self.emit_event(json!({ "state": state_to_str(&self.state), "error": error }));
    }

    pub fn set_port(&mut self, port: u16) {
        *self.port.write() = Some(port);
    }

    pub fn set_token(&mut self, token: String) {
        *self.token.write() = Some(token);
    }

    pub fn add_event(&mut self, event: Value) {
        self.events.write().push(event);
    }

    pub fn drain_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut *self.events.write())
    }

    pub fn add_run(&mut self, run: Value) {
        self.runs.write().push(run);
    }

    pub fn drain_runs(&mut self) -> Vec<Value> {
        std::mem::take(&mut *self.runs.write())
    }

    pub fn set_child_pid(&mut self, pid: u32) {
        *self.child_pid.write() = Some(pid);
    }

    pub fn clear_child_pid(&mut self) {
        *self.child_pid.write() = None;
    }

    pub fn set_pending(&mut self, pending: Vec<PendingWork>) {
        *self.pending.write() = pending;
    }

    pub fn pending_mut(&mut self) -> &mut Vec<PendingWork> {
        &mut *self.pending.write()
    }

    pub fn add_missing(&mut self, missing: String) {
        self.config.missing.push(missing);
    }

    pub fn set_ready(&mut self) {
        self.state = EngineState::Ready;
    }

    pub fn set_error(&mut self, code: String, message: String) {
        self.state = EngineState::Error { code, message };
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.state, EngineState::Ready)
    }

    pub fn is_error(&self) -> bool {
        matches!(self.state, EngineState::Error { .. })
    }
}

fn state_to_str(s: &EngineState) -> String {
    match s {
        EngineState::Stopped => "stopped",
        EngineState::Starting => "starting",
        EngineState::Ready => "ready",
        EngineState::Error { code, message } => {
            format!("error:{{code:{},message:{} }}", code, message)
        }
    }
}

/// Global engine instance (same as Python's singleton manager).
pub static MANAGER: LazyLock<EngineManager> = LazyLock::new(|| EngineManager::default());