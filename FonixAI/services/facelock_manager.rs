// Port of FONIX-GEN1/Fonix/services/facelock-manager.js.
//
// Face Lock state in the main process: boot locked flag, gate/lockout, one-time
// tickets, and face_lock.json through a `FaceLockStore` (host passes key_store).
// Not ported: Electron window events, powerMonitor hooks, and scrypt PIN checks.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const FILE_NAME: &str = "face_lock.json";

// ── Secure storage ─────────────────────────────────────────────────────────

/// What key-store provides in the JS: an encrypted object file.
/// `Send` so the manager can live behind one shared mutex.
pub trait FaceLockStore: Send {
    fn encryption_available(&self) -> bool;
    fn read_object(&self, file_path: &Path) -> Option<Value>;
    fn write_object(&self, file_path: &Path, data: &Value) -> Result<(), String>;
}

/// Honest default: no secure storage, so Face Lock reports itself unsupported.
#[derive(Default)]
pub struct NoStore;

impl FaceLockStore for NoStore {
    fn encryption_available(&self) -> bool {
        false
    }
    fn read_object(&self, _file_path: &Path) -> Option<Value> {
        None
    }
    fn write_object(&self, _file_path: &Path, _data: &Value) -> Result<(), String> {
        Err("no secure store configured".to_string())
    }
}

// ── Manager ────────────────────────────────────────────────────────────────

pub struct FaceLockManager {
    file_path: PathBuf,
    store: Box<dyn FaceLockStore>,
    now: fn() -> f64,
    listeners: Vec<(usize, Box<dyn FnMut(&Value) + Send>)>,
    next_listener: usize,
    ticket: Option<Value>,
    state: Option<Value>,
    locked: bool,
}

impl FaceLockManager {
    pub fn new(user_data_dir: &Path, store: Box<dyn FaceLockStore>) -> Self {
        let mut manager = Self {
            file_path: user_data_dir.join(FILE_NAME),
            store,
            now: now_ms,
            listeners: Vec::new(),
            next_listener: 1,
            ticket: None,
            state: None,
            locked: false,
        };
        manager.state = manager.read_state();
        // Boot: if the lock is enabled it starts locked.
        manager.locked = manager.state.is_some();
        manager
    }

    /// For tests: a fixed clock instead of `Date.now`.
    pub fn with_clock(user_data_dir: &Path, store: Box<dyn FaceLockStore>, now: fn() -> f64) -> Self {
        let mut manager = Self::new(user_data_dir, store);
        manager.now = now;
        manager
    }

    fn now(&self) -> f64 {
        (self.now)()
    }

    // ── Outside API ──────────────────────────────────────────────────────

    /// `listener({ type: 'locked' | 'unlocked' | 'changed', reason, status })`.
    /// Returns an id for `off_change` (JS returns an unsubscribe function).
    pub fn on_change(&mut self, listener: Box<dyn FnMut(&Value) + Send>) -> usize {
        let id = self.next_listener;
        self.next_listener += 1;
        self.listeners.push((id, listener));
        id
    }

    pub fn off_change(&mut self, id: usize) {
        self.listeners.retain(|(listener_id, _)| *listener_id != id);
    }

    /// Windows only, and only when DPAPI is available: face numbers are never
    /// written in plain text.
    pub fn is_supported(&self) -> bool {
        cfg!(windows) && self.store.encryption_available()
    }

    pub fn is_enabled(&self) -> bool {
        self.state.is_some()
    }

    pub fn is_locked(&self) -> bool {
        self.locked && self.state.is_some()
    }

    /// What the renderer sees. Templates and the PIN hash are never in it.
    pub fn status(&self) -> Value {
        let now = self.now();
        let state = self.state.as_ref();
        let template_count = state
            .and_then(|s| s.get("templates"))
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        json!({
            "supported": self.is_supported(),
            "enabled": self.is_enabled(),
            "locked": self.is_locked(),
            "templateCount": template_count,
            "enrolledAt": state.and_then(|s| s.get("createdAt")).cloned().unwrap_or(json!(0)),
            "attemptsLeft": json_num(state.map(attempts_left).unwrap_or(MAX_FREE_ATTEMPTS)),
            "maxAttempts": json_num(MAX_FREE_ATTEMPTS),
            "lockoutMs": json_num(state.map(|s| lockout_remaining(s, now)).unwrap_or(0.0)),
            "threshold": json_num(MATCH_THRESHOLD),
            "pinLength": PIN_LENGTH,
        })
    }

    /// Face check. `purpose: 'manage'` only hands out a Settings ticket;
    /// `'unlock'` (or none) opens the app.
    pub fn verify_face(&mut self, embeddings: &Value, purpose: Option<&str>) -> Value {
        if let Some(gate) = self.gate() {
            return gate;
        }
        let templates = self.templates();
        let result = match_probes(embeddings, &templates);
        let reason = result.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
        // Bad input is the page's mistake, not the person's: do not count it.
        if reason == "bad_input" {
            return self.reply(json!({ "ok": false, "reason": "bad_input" }));
        }
        let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let raw_score = result.get("score").and_then(Value::as_f64).unwrap_or(0.0);
        let score = js_round(raw_score * 1000.0) / 1000.0;
        let extra = json!({ "score": json_num(score), "reason": reason });
        self.settle(ok, purpose, extra)
    }

    /// PIN check: unavailable without scrypt. No failed attempt is counted,
    /// because the user did nothing wrong.
    pub fn verify_pin(&mut self, pin: &str, _purpose: Option<&str>) -> Value {
        if let Some(gate) = self.gate() {
            return gate;
        }
        if verify_pin(pin, self.state.as_ref().and_then(|s| s.get("pin")).unwrap_or(&Value::Null)) {
            return self.settle(true, None, json!({ "reason": "match" }));
        }
        // A real scrypt implementation must go here before wrong PINs count.
        self.reply(json!({ "ok": false, "reason": "unavailable" }))
    }

    /// New face + PIN. First time (lock off) directly; when enabled a ticket is
    /// required, otherwise anyone in the open app could enroll their own face.
    pub fn enroll(&mut self, templates: &Value, pin: &str, ticket: Option<&str>) -> Value {
        if !self.is_supported() {
            return json!({ "ok": false, "reason": "unsupported" });
        }
        if self.state.is_some() && !self.use_ticket(ticket) {
            return json!({ "ok": false, "reason": "verify_first" });
        }
        let prepared = prepare_templates(templates);
        if prepared.get("ok") != Some(&Value::Bool(true)) {
            return json!({ "ok": false, "reason": prepared.get("reason").cloned().unwrap_or(json!("bad_input")) });
        }
        if !is_valid_pin(pin) {
            return json!({ "ok": false, "reason": "weak_pin" });
        }
        // No scrypt -> no PIN record -> nothing is stored.
        self.reply(json!({ "ok": false, "reason": "unavailable" }))
    }

    pub fn change_pin(&mut self, pin: &str, ticket: Option<&str>) -> Value {
        if self.state.is_none() {
            return json!({ "ok": false, "reason": "not_enabled" });
        }
        if !self.use_ticket(ticket) {
            return json!({ "ok": false, "reason": "verify_first" });
        }
        if !is_valid_pin(pin) {
            return json!({ "ok": false, "reason": "weak_pin" });
        }
        self.reply(json!({ "ok": false, "reason": "unavailable" }))
    }

    pub fn disable(&mut self, ticket: Option<&str>) -> Value {
        if self.state.is_none() {
            return self.reply(json!({ "ok": true }));
        }
        if !self.use_ticket(ticket) {
            return json!({ "ok": false, "reason": "verify_first" });
        }
        match fs::remove_file(&self.file_path) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => return json!({ "ok": false, "reason": "save_failed" }),
        }
        self.state = None;
        self.locked = false;
        self.emit("changed", "disabled");
        self.reply(json!({ "ok": true }))
    }

    /// Lock (if enabled). `true` = it is locked now.
    pub fn lock(&mut self, reason: &str) -> bool {
        if self.state.is_none() {
            return false;
        }
        if self.locked {
            return true;
        }
        self.locked = true;
        self.ticket = None;
        self.emit("locked", reason);
        true
    }

    // ── Inside ───────────────────────────────────────────────────────────

    fn gate(&self) -> Option<Value> {
        let Some(state) = self.state.as_ref() else {
            return Some(self.reply(json!({ "ok": false, "reason": "not_enabled" })));
        };
        if lockout_remaining(state, self.now()) > 0.0 {
            return Some(self.reply(json!({ "ok": false, "reason": "lockout" })));
        }
        None
    }

    fn settle(&mut self, ok: bool, purpose: Option<&str>, extra: Value) -> Value {
        if !ok {
            let attempts = register_failure(self.state.as_ref().unwrap_or(&Value::Null), self.now());
            self.save_attempts(&attempts);
            return self.reply(merge(json!({ "ok": false }), &extra));
        }
        let dirty = self
            .state
            .as_ref()
            .map(|s| {
                s.get("failCount").and_then(Value::as_f64).unwrap_or(0.0) != 0.0
                    || s.get("lockoutUntil").and_then(Value::as_f64).unwrap_or(0.0) != 0.0
            })
            .unwrap_or(false);
        if dirty {
            self.save_attempts(&clean_attempts());
        }
        if purpose == Some("manage") {
            self.ticket = new_ticket(self.now());
            let mut body = merge(json!({ "ok": true }), &extra);
            let value =
                self.ticket.as_ref().and_then(|t| t.get("value")).cloned().unwrap_or(Value::Null);
            if let Some(map) = body.as_object_mut() {
                map.insert("ticket".to_string(), value);
            }
            return self.reply(body);
        }
        let was_locked = self.locked;
        self.locked = false;
        if was_locked {
            self.emit("unlocked", "verified");
        }
        self.reply(merge(json!({ "ok": true }), &extra))
    }

    fn reply(&self, body: Value) -> Value {
        merge(body, &json!({ "status": self.status() }))
    }

    fn use_ticket(&mut self, value: Option<&str>) -> bool {
        let Some(ticket) = self.ticket.take() else { return false }; // one use only
        let Some(value) = value else { return false };
        let stored = ticket.get("value").and_then(Value::as_str);
        let expires = ticket.get("expiresAt").and_then(Value::as_f64).unwrap_or(0.0);
        stored == Some(value) && expires > self.now()
    }

    fn save_attempts(&mut self, attempts: &Value) {
        let Some(state) = self.state.clone() else { return };
        let next = merge(state, attempts);
        // Even if writing fails, keep counting in memory for this session.
        let _ = self.write_state(&next);
        self.state = Some(next);
    }

    fn templates(&self) -> Vec<Embedding> {
        let Some(list) = self.state.as_ref().and_then(|s| s.get("templates")).and_then(Value::as_array)
        else {
            return Vec::new();
        };
        list.iter().filter_map(raw_embedding).collect()
    }

    fn read_state(&self) -> Option<Value> {
        if !self.is_supported() {
            return None;
        }
        sanitize_state(&self.store.read_object(&self.file_path)?)
    }

    fn write_state(&self, next: &Value) -> bool {
        match self.store.write_object(&self.file_path, next) {
            Ok(()) => true,
            Err(err) => {
                eprintln!("[FaceLock] Could not save state: {err}");
                false
            }
        }
    }

    fn emit(&mut self, kind: &str, reason: &str) {
        let event = json!({ "type": kind, "reason": reason, "status": self.status() });
        for (_, listener) in self.listeners.iter_mut() {
            listener(&event);
        }
    }
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

// ════════════════════════════════════════════════════════════════════════════
//  Core math, mirrored from facelock-core.rs so this module stays standalone.
// ════════════════════════════════════════════════════════════════════════════

const EMBEDDING_DIM: usize = 128;
const MIN_TEMPLATES: usize = 3;
const MAX_TEMPLATES: usize = 12;
const MIN_PROBES: usize = 3;
const MAX_PROBES: usize = 8;
const MATCH_THRESHOLD: f64 = 0.5;
const PROBE_COHERENCE_MIN: f64 = 0.45;
const TEMPLATE_COHERENCE_MIN: f64 = 0.3;
const PIN_LENGTH: usize = 6;
const MAX_FREE_ATTEMPTS: f64 = 5.0;
const LOCKOUT_STEPS_MS: [f64; 4] = [30_000.0, 60_000.0, 5.0 * 60_000.0, 15.0 * 60_000.0];
const TICKET_TTL_MS: f64 = 2.0 * 60_000.0;
const WEAK_PINS: [&str; 5] = ["123456", "654321", "123123", "112233", "121212"];

type Embedding = [f64; EMBEDDING_DIM];

fn js_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let text = s.trim();
            if text.is_empty() {
                Some(0.0)
            } else {
                text.parse::<f64>().ok().filter(|v| v.is_finite())
            }
        }
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Null => Some(0.0),
        _ => None,
    }
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn json_num(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.0e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

fn nums_json(values: &[f64]) -> Value {
    Value::Array(values.iter().map(|v| json_num(*v)).collect())
}

fn normalize_embedding(raw: &Value) -> Option<Embedding> {
    let items = raw.as_array()?;
    if items.len() != EMBEDDING_DIM {
        return None;
    }
    let mut out = [0.0f64; EMBEDDING_DIM];
    let mut sum = 0.0;
    for (i, item) in items.iter().enumerate() {
        let v = js_number(item)?;
        if !v.is_finite() {
            return None;
        }
        out[i] = v;
        sum += v * v;
    }
    let norm = sum.sqrt();
    if !(norm > 1e-6) {
        return None;
    }
    for value in out.iter_mut() {
        *value /= norm;
    }
    Some(out)
}

fn normalize_list(raw: &Value, min: usize, max: usize) -> Option<Vec<Embedding>> {
    let items = raw.as_array()?;
    if items.len() < min || items.len() > max {
        return None;
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(normalize_embedding(item)?);
    }
    Some(out)
}

fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let mut dot = 0.0;
    for i in 0..EMBEDDING_DIM {
        let x = a.get(i).copied().unwrap_or(f64::NAN);
        let y = b.get(i).copied().unwrap_or(f64::NAN);
        dot += x * y;
    }
    dot
}

fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

fn min_pairwise(vectors: &[Embedding]) -> f64 {
    let mut min = 1.0f64;
    for i in 0..vectors.len() {
        for j in (i + 1)..vectors.len() {
            min = min.min(cosine(&vectors[i], &vectors[j]));
        }
    }
    min
}

fn match_probes(raw_probes: &Value, templates: &[Embedding]) -> Value {
    let Some(probes) = normalize_list(raw_probes, MIN_PROBES, MAX_PROBES) else {
        return json!({ "ok": false, "score": 0, "reason": "bad_input" });
    };
    if templates.is_empty() {
        return json!({ "ok": false, "score": 0, "reason": "not_enrolled" });
    }
    let per_probe: Vec<f64> = probes
        .iter()
        .map(|probe| templates.iter().fold(-1.0f64, |best, template| best.max(cosine(probe, template))))
        .collect();
    let score = median(&per_probe);
    if min_pairwise(&probes) < PROBE_COHERENCE_MIN {
        return json!({ "ok": false, "score": json_num(score), "reason": "incoherent" });
    }
    if score < MATCH_THRESHOLD {
        return json!({ "ok": false, "score": json_num(score), "reason": "no_match" });
    }
    json!({ "ok": true, "score": json_num(score), "reason": "match" })
}

fn prepare_templates(raw: &Value) -> Value {
    let Some(templates) = normalize_list(raw, MIN_TEMPLATES, MAX_TEMPLATES) else {
        return json!({ "ok": false, "reason": "bad_input" });
    };
    for template in templates.iter().skip(1) {
        if cosine(&templates[0], template) < TEMPLATE_COHERENCE_MIN {
            return json!({ "ok": false, "reason": "incoherent" });
        }
    }
    let rounded: Vec<Value> = templates
        .iter()
        .map(|t| nums_json(&t.iter().map(|v| js_round(v * 1e6) / 1e6).collect::<Vec<_>>()))
        .collect();
    json!({ "ok": true, "templates": rounded })
}

fn raw_embedding(raw: &Value) -> Option<Embedding> {
    let items = raw.as_array()?;
    if items.len() != EMBEDDING_DIM {
        return None;
    }
    let mut out = [0.0f64; EMBEDDING_DIM];
    for (i, item) in items.iter().enumerate() {
        out[i] = item.as_f64()?;
    }
    Some(out)
}

fn is_valid_pin(pin: &str) -> bool {
    let bytes = pin.as_bytes();
    if bytes.len() != PIN_LENGTH || !bytes.iter().all(u8::is_ascii_digit) {
        return false;
    }
    if bytes.iter().all(|c| *c == bytes[0]) {
        return false;
    }
    !WEAK_PINS.contains(&pin)
}

fn verify_pin(_pin: &str, _record: &Value) -> bool {
    false // scrypt records cannot be checked without scrypt
}

fn lockout_remaining(state: &Value, now: f64) -> f64 {
    let until = state.get("lockoutUntil").and_then(js_number).unwrap_or(0.0);
    if until <= now {
        return 0.0;
    }
    (until - now).min(LOCKOUT_STEPS_MS[LOCKOUT_STEPS_MS.len() - 1])
}

fn attempts_left(state: &Value) -> f64 {
    let fail_count = state.get("failCount").and_then(js_number).unwrap_or(0.0);
    (MAX_FREE_ATTEMPTS - fail_count).max(0.0)
}

fn register_failure(state: &Value, now: f64) -> Value {
    let fail_count = state.get("failCount").and_then(js_number).unwrap_or(0.0) + 1.0;
    let mut lockout_until = 0.0;
    if fail_count >= MAX_FREE_ATTEMPTS {
        let step = ((fail_count - MAX_FREE_ATTEMPTS).max(0.0) as usize).min(LOCKOUT_STEPS_MS.len() - 1);
        lockout_until = now + LOCKOUT_STEPS_MS[step];
    }
    json!({ "failCount": json_num(fail_count), "lockoutUntil": json_num(lockout_until) })
}

fn clean_attempts() -> Value {
    json!({ "failCount": 0, "lockoutUntil": 0 })
}

fn sanitize_state(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    if obj.get("enabled") != Some(&Value::Bool(true)) {
        return None;
    }
    let templates = normalize_list(obj.get("templates")?, MIN_TEMPLATES, MAX_TEMPLATES)?;
    let pin = obj.get("pin")?.as_object()?;
    let salt = pin.get("salt")?.as_str()?;
    let hash = pin.get("hash")?.as_str()?;
    let number = |key: &str| obj.get(key).and_then(js_number).unwrap_or(0.0);
    Some(json!({
        "version": 1,
        "enabled": true,
        "templates": templates.iter().map(|t| nums_json(t)).collect::<Vec<_>>(),
        "pin": { "salt": salt, "hash": hash },
        "createdAt": json_num(number("createdAt")),
        "updatedAt": json_num(number("updatedAt")),
        "failCount": json_num(number("failCount").floor().max(0.0)),
        "lockoutUntil": json_num(number("lockoutUntil").max(0.0)),
    }))
}

fn new_ticket(now: f64) -> Option<Value> {
    let value = random_hex(24)?;
    Some(json!({ "value": value, "expiresAt": json_num(now + TICKET_TTL_MS) }))
}

fn random_hex(bytes: usize) -> Option<String> {
    let mut buf = vec![0u8; bytes];
    if !os_random::fill(&mut buf) {
        return None;
    }
    Some(buf.iter().map(|b| format!("{b:02x}")).collect())
}

fn merge(mut base: Value, extra: &Value) -> Value {
    if let (Some(map), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            map.insert(key.clone(), value.clone());
        }
    }
    base
}

mod os_random {
    #[cfg(windows)]
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: usize, buffer: *mut u8, length: u32, flags: u32) -> i32;
    }

    #[cfg(windows)]
    pub fn fill(buf: &mut [u8]) -> bool {
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        unsafe { BCryptGenRandom(0, buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) == 0 }
    }

    #[cfg(not(windows))]
    pub fn fill(buf: &mut [u8]) -> bool {
        use std::io::Read;
        match std::fs::File::open("/dev/urandom") {
            Ok(mut file) => file.read_exact(buf).is_ok(),
            Err(_) => false,
        }
    }
}
