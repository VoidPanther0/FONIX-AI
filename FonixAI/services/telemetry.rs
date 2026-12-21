// Port of FONIX-GEN1/Fonix/services/telemetry.js.
//
// Queues "app opened", per-run and onboarding-step events in the userData
// folder and sends them in batches. Telemetry can never break the app: every
// entry point swallows its own errors. Sending is injected (`SendFn`) because
// std has no HTTP client; without one, flush leaves the queue untouched.
// Not ported: axios sending and the background timers (the host schedules
// `flush`), and the local-api default endpoints (empty endpoint = off).

use std::fs;
use std::path::PathBuf;

use serde_json::{json, Map, Value};

/// How long a send may take; also the documented `SendFn` contract.
pub const SEND_TIMEOUT_MS: u64 = 8000;
/// The host schedules `flush` on this cadence for long sessions.
pub const FLUSH_INTERVAL_MS: u64 = 10 * 60 * 1000;
const MAX_QUEUE: usize = 200;
const MAX_ATTEMPTS: u32 = 10;
const MAX_BATCH: usize = 25;
const MAX_RUN_QUEUE: usize = 500;
const MAX_RUN_BATCH: usize = 40;
/// Delay before a run batch is flushed so several runs share one request.
pub const RUN_FLUSH_DELAY_MS: u64 = 30 * 1000;
const MAX_STEP_QUEUE: usize = 300;
const MAX_STEP_BATCH: usize = 40;
/// Delay before an onboarding-step batch is flushed.
pub const STEP_FLUSH_DELAY_MS: u64 = 8 * 1000;
const MAX_STEP_SECONDS: u64 = 6 * 60 * 60;

const FILE_QUEUE: &str = "telemetry-queue.json";
const FILE_RUN_QUEUE: &str = "telemetry-runs.json";
const FILE_STEP_QUEUE: &str = "telemetry-onboarding.json";
const FILE_DEVICE: &str = "telemetry-device.json";

const RUN_FIELDS_TEXT: [&str; 6] = ["mode", "route", "trigger", "origin", "status", "errorKind"];
const RUN_FIELDS_INT: [&str; 6] = ["steps", "toolCalls", "toolErrors", "held", "refused", "durationMs"];
const RUN_MAX_TOOLS: usize = 20;

/// `(endpoint, body)` → ids the server says are done, or an error.
pub type SendFn = Box<dyn Fn(&str, &Value) -> Result<Vec<String>, String>>;
pub type MachineIdFn = Box<dyn Fn() -> Option<String>>;

pub struct TelemetryConfig {
    pub user_data_dir: PathBuf,
    pub app_version: String,
    pub endpoint: String,
    pub runs_endpoint: String,
    pub steps_endpoint: String,
    pub machine_id_fn: Option<MachineIdFn>,
    pub send_fn: Option<SendFn>,
}

impl TelemetryConfig {
    pub fn new(user_data_dir: impl Into<PathBuf>, app_version: impl Into<String>) -> Self {
        Self {
            user_data_dir: user_data_dir.into(),
            app_version: app_version.into(),
            endpoint: String::new(),
            runs_endpoint: String::new(),
            steps_endpoint: String::new(),
            machine_id_fn: None,
            send_fn: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    Opens,
    Runs,
    Steps,
}

#[derive(Clone, Copy)]
struct ChannelDef {
    channel: Channel,
    file: &'static str,
    max: usize,
    batch: usize,
    key: &'static str,
}

const OPENS: ChannelDef = ChannelDef { channel: Channel::Opens, file: FILE_QUEUE, max: MAX_QUEUE, batch: MAX_BATCH, key: "events" };
const RUNS: ChannelDef = ChannelDef { channel: Channel::Runs, file: FILE_RUN_QUEUE, max: MAX_RUN_QUEUE, batch: MAX_RUN_BATCH, key: "runs" };
const STEPS: ChannelDef = ChannelDef { channel: Channel::Steps, file: FILE_STEP_QUEUE, max: MAX_STEP_QUEUE, batch: MAX_STEP_BATCH, key: "steps" };

pub struct Telemetry {
    cfg: Option<TelemetryConfig>,
    device_id: Option<String>,
    account_email: Option<String>,
    session_event_id: Option<String>,
    session_start_ms: Option<u64>,
    session_closed: bool,
    open_recorded: bool,
    flushing_opens: bool,
    flushing_runs: bool,
    flushing_steps: bool,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            cfg: None,
            device_id: None,
            account_email: None,
            session_event_id: None,
            session_start_ms: None,
            session_closed: false,
            open_recorded: false,
            flushing_opens: false,
            flushing_runs: false,
            flushing_steps: false,
        }
    }
}

impl Telemetry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Once, at app start. Only remembers config: no network, no heavy disk work.
    pub fn init(&mut self, mut config: TelemetryConfig) -> bool {
        if config.user_data_dir.as_os_str().is_empty() {
            return false;
        }
        if config.endpoint.is_empty() {
            config.endpoint = std::env::var("STONIC_TELEMETRY_ENDPOINT").unwrap_or_default();
        }
        if config.runs_endpoint.is_empty() {
            config.runs_endpoint = std::env::var("STONIC_RUNS_ENDPOINT").unwrap_or_default();
        }
        if config.steps_endpoint.is_empty() {
            config.steps_endpoint = std::env::var("STONIC_ONBOARDING_ENDPOINT").unwrap_or_default();
        }
        self.cfg = Some(config);
        true
    }

    fn file_path(&self, name: &str) -> Option<PathBuf> {
        self.cfg.as_ref().map(|cfg| cfg.user_data_dir.join(name))
    }

    fn read_json(&self, name: &str, fallback: Value) -> Value {
        let Some(path) = self.file_path(name) else { return fallback };
        let Ok(text) = fs::read_to_string(path) else { return fallback };
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Null) | Err(_) => fallback,
            Ok(value) => value,
        }
    }

    fn write_json(&self, name: &str, value: &Value) -> bool {
        let Some(path) = self.file_path(name) else { return false };
        fs::write(path, value.to_string()).is_ok()
    }

    fn endpoint(&self, def: ChannelDef) -> String {
        let Some(cfg) = &self.cfg else { return String::new() };
        match def.channel {
            Channel::Opens => cfg.endpoint.clone(),
            Channel::Runs => cfg.runs_endpoint.clone(),
            Channel::Steps => cfg.steps_endpoint.clone(),
        }
    }

    fn read_queue(&self, def: ChannelDef) -> Vec<Value> {
        match self.read_json(def.file, json!([])) {
            Value::Array(items) => items,
            _ => Vec::new(),
        }
    }

    /// Too full → the OLDEST events are dropped: a machine that was offline for
    /// a month is better served by the newer days.
    fn write_queue(&self, def: ChannelDef, events: Vec<Value>) -> bool {
        let trimmed = if events.len() > def.max {
            events[events.len() - def.max..].to_vec()
        } else {
            events
        };
        self.write_json(def.file, &Value::Array(trimmed))
    }

    fn enqueue(&self, event: Value, def: ChannelDef) {
        // No endpoint = analytics off; do not even write the event to disk.
        if self.cfg.is_none() || self.endpoint(def).is_empty() {
            return;
        }
        let mut queue = self.read_queue(def);
        queue.push(event);
        self.write_queue(def, queue);
    }

    // ── Device id ────────────────────────────────────────────────────────

    fn resolve_device_id(&self) -> String {
        let saved = self.read_json(FILE_DEVICE, Value::Null);
        if let Some(id) = saved.get("id").and_then(Value::as_str) {
            if id.len() >= 16 {
                return id.to_string();
            }
        }
        let mut id: Option<String> = None;
        if let Some(machine_id) = self.cfg.as_ref().and_then(|cfg| cfg.machine_id_fn.as_ref()) {
            if let Some(hardware) = machine_id() {
                if hardware.len() >= 16 {
                    id = Some(hardware);
                }
            }
        }
        let id = id.unwrap_or_else(random_hex_32);
        self.write_json(FILE_DEVICE, &json!({ "id": id, "createdAt": iso_now() }));
        id
    }

    fn device_id(&mut self) -> String {
        if let Some(id) = &self.device_id {
            return id.clone();
        }
        let id = self.resolve_device_id();
        self.device_id = Some(id.clone());
        id
    }

    // ── Public API ───────────────────────────────────────────────────────

    /// "App opened": called after a successful login. Only once per process.
    pub fn record_open(&mut self, email: &str) {
        if self.cfg.is_none() {
            return;
        }
        if email.is_empty() || !email.contains('@') {
            return;
        }
        let email = email.to_lowercase().trim().to_string();
        self.account_email = Some(email.clone());
        if self.open_recorded {
            return;
        }
        self.open_recorded = true;

        let device = self.device_id();
        let id = uuid_v4();
        self.session_event_id = Some(id.clone());
        self.session_start_ms = Some(now_ms());
        self.session_closed = false;
        let app_version = self.cfg.as_ref().map(|cfg| cfg.app_version.clone()).unwrap_or_else(|| "unknown".to_string());
        self.enqueue(
            json!({
                "id": id,
                "type": "open",
                "eventName": "app_opened",
                "email": email,
                "deviceId": device,
                "appVersion": app_version,
                "platform": node_platform(),
                "osVersion": os_version(),
                "openedAt": iso_now(),
                "attempts": 0,
            }),
            OPENS,
        );
        self.flush();
    }

    /// App closing: keep the session length. Deliberately synchronous and
    /// deliberately sends nothing now; the event goes out on the next launch.
    pub fn end_session(&mut self) {
        if self.cfg.is_none() {
            return;
        }
        let Some(id) = self.session_event_id.clone() else { return };
        if self.session_closed {
            return;
        }
        self.session_closed = true;
        let start = self.session_start_ms.unwrap_or(0);
        let seconds = (now_ms().saturating_sub(start) as f64 / 1000.0).round() as u64;
        self.enqueue(
            json!({ "id": id, "type": "close", "sessionSeconds": seconds, "attempts": 0 }),
            OPENS,
        );
    }

    /// Flush all queues; one failing queue never stops another.
    pub fn flush(&mut self) {
        for def in [OPENS, RUNS, STEPS] {
            self.flush_internal(def);
        }
    }

    fn is_flushing(&self, channel: Channel) -> bool {
        match channel {
            Channel::Opens => self.flushing_opens,
            Channel::Runs => self.flushing_runs,
            Channel::Steps => self.flushing_steps,
        }
    }

    fn set_flushing(&mut self, channel: Channel, value: bool) {
        match channel {
            Channel::Opens => self.flushing_opens = value,
            Channel::Runs => self.flushing_runs = value,
            Channel::Steps => self.flushing_steps = value,
        }
    }

    fn flush_internal(&mut self, def: ChannelDef) {
        if self.cfg.is_none() || self.is_flushing(def.channel) || self.endpoint(def).is_empty() {
            return;
        }
        if self.cfg.as_ref().and_then(|cfg| cfg.send_fn.as_ref()).is_none() {
            // No HTTP client wired: leave the queue untouched instead of
            // aging events out for sends that never happened.
            return;
        }
        let queue = self.read_queue(def);
        if queue.is_empty() {
            return;
        }
        self.set_flushing(def.channel, true);
        let batch: Vec<Value> = queue.into_iter().take(def.batch).collect();
        let body = {
            let mut map = Map::new();
            map.insert(def.key.to_string(), Value::Array(batch.iter().map(strip_attempts).collect()));
            Value::Object(map)
        };
        let endpoint = self.endpoint(def);
        let sent: Option<Result<Vec<String>, String>> =
            match self.cfg.as_ref().and_then(|cfg| cfg.send_fn.as_ref()) {
                Some(send) => Some(send(&endpoint, &body)),
                None => None,
            };
        match sent {
            Some(Ok(done)) => {
                let after: Vec<Value> = self
                    .read_queue(def)
                    .into_iter()
                    .filter(|event| !done.contains(&event_id(event)))
                    .collect();
                self.write_queue(def, after);
            }
            Some(Err(_)) => {
                // Every event in the batch counts one attempt; at the limit it
                // is dropped so one stubborn event cannot jam the queue.
                let batch_ids: Vec<String> = batch.iter().map(event_id).collect();
                let after: Vec<Value> = self
                    .read_queue(def)
                    .into_iter()
                    .filter_map(|mut event| {
                        if batch_ids.contains(&event_id(&event)) {
                            let attempts = event.get("attempts").and_then(Value::as_u64).unwrap_or(0) + 1;
                            if let Value::Object(map) = &mut event {
                                map.insert("attempts".to_string(), json!(attempts));
                            }
                        }
                        let attempts = event.get("attempts").and_then(Value::as_u64).unwrap_or(0);
                        (attempts < MAX_ATTEMPTS as u64).then_some(event)
                    })
                    .collect();
                self.write_queue(def, after);
            }
            None => {}
        }
        self.set_flushing(def.channel, false);
    }

    /// One unit of work (a New or Classic voice turn). Only known fields are
    /// copied; nothing the user typed can reach the server through this.
    pub fn record_run(&mut self, run: &Value) {
        if self.cfg.is_none() {
            return;
        }
        let Some(email) = self.account_email.clone() else { return };
        let Some(run) = run.as_object() else { return };

        let mut event = Map::new();
        event.insert("id".to_string(), json!(uuid_v4()));
        event.insert("email".to_string(), json!(email));
        event.insert("deviceId".to_string(), self.device_id.as_ref().map(|id| json!(id)).unwrap_or(Value::Null));
        event.insert(
            "appVersion".to_string(),
            json!(self.cfg.as_ref().map(|cfg| cfg.app_version.as_str()).unwrap_or("unknown")),
        );
        event.insert("at".to_string(), json!(iso_now()));
        for name in RUN_FIELDS_TEXT {
            if let Some(text) = run.get(name).and_then(Value::as_str) {
                if !text.is_empty() {
                    event.insert(name.to_string(), json!(text.chars().take(40).collect::<String>()));
                }
            }
        }
        if !event.contains_key("errorKind") {
            event.insert("errorKind".to_string(), json!(""));
        }
        for name in RUN_FIELDS_INT {
            let n = run.get(name).map(js_number).unwrap_or(0.0);
            let value = if n.is_finite() && n > 0.0 { n.floor() as i64 } else { 0 };
            event.insert(name.to_string(), json!(value));
        }
        let tools: Vec<Value> = run
            .get("tools")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .take(RUN_MAX_TOOLS)
            .filter(|tool| tool.get("name").and_then(Value::as_str).map(|name| !name.is_empty()).unwrap_or(false))
            .map(|tool| {
                let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
                let count = |field: &str| {
                    let n = js_number(tool.get(field).unwrap_or(&Value::Null));
                    if n.is_finite() { n.floor().max(0.0) as i64 } else { 0 }
                };
                json!({
                    "name": name.chars().take(64).collect::<String>(),
                    "calls": count("calls"),
                    "errors": count("errors"),
                })
            })
            .collect();
        event.insert("tools".to_string(), Value::Array(tools));
        if !event.contains_key("mode") || !event.contains_key("status") {
            return;
        }
        event.insert("attempts".to_string(), json!(0));
        self.enqueue(Value::Object(event), RUNS);
    }

    /// One onboarding step. No login needed; identity is the anonymous install id.
    pub fn record_onboarding_step(&mut self, input: &Value) {
        if self.cfg.is_none() {
            return;
        }
        let Some(input) = input.as_object() else { return };
        let step = input.get("step").and_then(Value::as_str).unwrap_or("");
        if !is_step(step) {
            return;
        }
        let mut event = Map::new();
        event.insert("id".to_string(), json!(uuid_v4()));
        event.insert("step".to_string(), json!(step));
        event.insert(
            "appVersion".to_string(),
            json!(self.cfg.as_ref().map(|cfg| cfg.app_version.as_str()).unwrap_or("unknown")),
        );
        event.insert("at".to_string(), json!(iso_now()));
        if let Some(detail) = input.get("detail").and_then(Value::as_str) {
            if is_detail(detail) {
                event.insert("detail".to_string(), json!(detail));
            }
        }
        if let Some(from) = input.get("from").and_then(Value::as_str) {
            if is_step(from) {
                event.insert("from".to_string(), json!(from));
                let seconds = js_number(input.get("fromSeconds").unwrap_or(&Value::Null)).floor();
                if seconds.is_finite() && seconds > 0.0 {
                    event.insert("fromSeconds".to_string(), json!(seconds.min(MAX_STEP_SECONDS as f64) as u64));
                }
            }
        }
        if let Some(character) = input.get("character").and_then(Value::as_str) {
            if is_character(character) {
                event.insert("character".to_string(), json!(character));
            }
        }
        let device = self.device_id();
        event.insert("device".to_string(), json!(device));
        event.insert("attempts".to_string(), json!(0));
        self.enqueue(Value::Object(event), STEPS);
    }
}

// ── Helpers ──────────────────────────────────────────────────────────────

fn event_id(event: &Value) -> String {
    event.get("id").and_then(Value::as_str).unwrap_or_default().to_string()
}

fn strip_attempts(event: &Value) -> Value {
    match event {
        Value::Object(map) => {
            let mut copy = map.clone();
            copy.remove("attempts");
            Value::Object(copy)
        }
        other => other.clone(),
    }
}

fn js_number(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() { 0.0 } else { trimmed.parse().unwrap_or(f64::NAN) }
        }
        Value::Bool(b) => if *b { 1.0 } else { 0.0 },
        Value::Null => 0.0,
        _ => f64::NAN,
    }
}

fn is_step(text: &str) -> bool {
    !text.is_empty() && text.len() <= 24 && text.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

fn is_detail(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 24
        && text.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn is_character(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("female_").or_else(|| text.strip_prefix("male_")) else {
        return false;
    };
    !rest.is_empty() && rest.len() <= 30 && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn iso_now() -> String {
    let ms = now_ms();
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        ms % 1000
    )
}

fn node_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

fn os_version() -> String {
    // shortcut: no uname here; on Windows only the OS family is exposed.
    if cfg!(windows) { std::env::var("OS").unwrap_or_default() } else { String::new() }
}

fn random_bytes(len: usize) -> Vec<u8> {
    use std::hash::{BuildHasher, Hasher};

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u32(std::process::id());
        hasher.write_usize(out.len());
        out.extend_from_slice(&hasher.finish().to_le_bytes());
    }
    out.truncate(len);
    out
}

// shortcut: std hash randomness, not a CSPRNG; these ids are not secrets.
fn random_hex_32() -> String {
    random_bytes(16).iter().map(|b| format!("{b:02x}")).collect()
}

fn uuid_v4() -> String {
    let mut bytes = random_bytes(16);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}
