// Port of FONIX-GEN1/Fonix/services/facelock-core.js.
//
// The math behind Face Lock without Electron: embedding normalization, cosine
// probe/template matching, PIN rules and lockout bookkeeping. Not ported:
// scrypt PIN hashing (std has no KDF) - `hash_pin` is None, `verify_pin` false.

use std::cmp::Ordering;

use serde_json::{json, Value};

pub const EMBEDDING_DIM: usize = 128;
pub const MIN_TEMPLATES: usize = 3;
pub const MAX_TEMPLATES: usize = 12;
pub const MIN_PROBES: usize = 3;
pub const MAX_PROBES: usize = 8;
pub const MATCH_THRESHOLD: f64 = 0.5;
pub const PROBE_COHERENCE_MIN: f64 = 0.45;
pub const TEMPLATE_COHERENCE_MIN: f64 = 0.3;
pub const PIN_LENGTH: usize = 6;
pub const MAX_FREE_ATTEMPTS: f64 = 5.0;
pub const LOCKOUT_STEPS_MS: [f64; 4] = [30_000.0, 60_000.0, 5.0 * 60_000.0, 15.0 * 60_000.0];
pub const TICKET_TTL_MS: f64 = 2.0 * 60_000.0;

const WEAK_PINS: [&str; 5] = ["123456", "654321", "123123", "112233", "121212"];

pub type Embedding = [f64; EMBEDDING_DIM];

// ── Small JS-compatible helpers ─────────────────────────────────────────────

/// `Number(value)` for the scalar kinds that reach us from JSON.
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

/// `Math.round`: halves go towards +Infinity.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Keeps JSON looking like `JSON.stringify`: integral numbers stay integers.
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

// ── Vectors ────────────────────────────────────────────────────────────────

/// 128 numbers -> unit length. Anything wrong is `None`.
pub fn normalize_embedding(raw: &Value) -> Option<Embedding> {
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

/// Both sides are already unit length, so this is just the dot product.
pub fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let mut dot = 0.0;
    for i in 0..EMBEDDING_DIM {
        // JS indexes past the end as undefined -> NaN; never panic.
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
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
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

/// One attempt's decision.
///
/// Each frame scores against its closest template; the attempt's score is the
/// median of those, so one good or one bad frame cannot swing the decision.
pub fn match_probes(raw_probes: &Value, templates: &[Embedding]) -> Value {
    match_probes_with(raw_probes, templates, MATCH_THRESHOLD)
}

pub fn match_probes_with(raw_probes: &Value, templates: &[Embedding], threshold: f64) -> Value {
    let Some(probes) = normalize_list(raw_probes, MIN_PROBES, MAX_PROBES) else {
        return json!({ "ok": false, "score": 0, "reason": "bad_input" });
    };
    if templates.is_empty() {
        return json!({ "ok": false, "score": 0, "reason": "not_enrolled" });
    }
    let per_probe: Vec<f64> = probes
        .iter()
        .map(|probe| {
            templates
                .iter()
                .fold(-1.0f64, |best, template| best.max(cosine(probe, template)))
        })
        .collect();
    let score = median(&per_probe);
    if min_pairwise(&probes) < PROBE_COHERENCE_MIN {
        return json!({ "ok": false, "score": json_num(score), "reason": "incoherent" });
    }
    if score < threshold {
        return json!({ "ok": false, "score": json_num(score), "reason": "no_match" });
    }
    json!({ "ok": true, "score": json_num(score), "reason": "match" })
}

/// Enrollment templates: right shape, right count, and one person.
pub fn prepare_templates(raw: &Value) -> Value {
    let Some(templates) = normalize_list(raw, MIN_TEMPLATES, MAX_TEMPLATES) else {
        return json!({ "ok": false, "reason": "bad_input" });
    };
    // The first template is the straight-on face; the rest are measured against it.
    for template in templates.iter().skip(1) {
        if cosine(&templates[0], template) < TEMPLATE_COHERENCE_MIN {
            return json!({ "ok": false, "reason": "incoherent" });
        }
    }
    // Six decimals are plenty for float32-level accuracy on disk.
    let rounded: Vec<Value> = templates
        .iter()
        .map(|t| nums_json(&t.iter().map(|v| js_round(v * 1e6) / 1e6).collect::<Vec<_>>()))
        .collect();
    json!({ "ok": true, "templates": rounded })
}

// ── PIN ───────────────────────────────────────────────────────────────────

pub fn is_valid_pin(pin: &str) -> bool {
    let bytes = pin.as_bytes();
    if bytes.len() != PIN_LENGTH || !bytes.iter().all(u8::is_ascii_digit) {
        return false;
    }
    if bytes.iter().all(|c| *c == bytes[0]) {
        return false; // 000000, 111111 ...
    }
    !WEAK_PINS.contains(&pin)
}

/// scrypt is not available in a std-only build, so no PIN record is produced.
pub fn hash_pin(_pin: &str, _salt_hex: Option<&str>) -> Option<Value> {
    // shortcut: std has no scrypt/PBKDF2; upgrade when a Rust scrypt is wired in.
    None
}

/// Always false: without scrypt an existing record cannot be checked.
pub fn verify_pin(_pin: &str, _record: &Value) -> bool {
    false
}

// ── Failed attempts ───────────────────────────────────────────────────────

/// How long the wait still is (ms). 0 = an attempt may run.
pub fn lockout_remaining(state: &Value, now: f64) -> f64 {
    let until = state.get("lockoutUntil").and_then(js_number).unwrap_or(0.0);
    if until <= now {
        return 0.0;
    }
    // If the clock went backwards, never wait longer than the biggest step.
    (until - now).min(LOCKOUT_STEPS_MS[LOCKOUT_STEPS_MS.len() - 1])
}

pub fn attempts_left(state: &Value) -> f64 {
    let fail_count = state.get("failCount").and_then(js_number).unwrap_or(0.0);
    (MAX_FREE_ATTEMPTS - fail_count).max(0.0)
}

/// Record a failure. Returns the new `{ failCount, lockoutUntil }`.
pub fn register_failure(state: &Value, now: f64) -> Value {
    let fail_count = state.get("failCount").and_then(js_number).unwrap_or(0.0) + 1.0;
    let mut lockout_until = 0.0;
    if fail_count >= MAX_FREE_ATTEMPTS {
        let step = ((fail_count - MAX_FREE_ATTEMPTS).max(0.0) as usize)
            .min(LOCKOUT_STEPS_MS.len() - 1);
        lockout_until = now + LOCKOUT_STEPS_MS[step];
    }
    json!({ "failCount": json_num(fail_count), "lockoutUntil": json_num(lockout_until) })
}

/// The JS `CLEAN_ATTEMPTS` frozen object.
pub fn clean_attempts() -> Value {
    json!({ "failCount": 0, "lockoutUntil": 0 })
}

// ── State on disk ─────────────────────────────────────────────────────────

/// Clean up what came from the file. Anything partial or broken -> `None`,
/// meaning "not locked": locking on a half file would lock the owner out.
pub fn sanitize_state(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    if obj.get("enabled") != Some(&Value::Bool(true)) {
        return None;
    }
    let templates = normalize_list(obj.get("templates")?, MIN_TEMPLATES, MAX_TEMPLATES)?;
    let pin = obj.get("pin")?.as_object()?;
    let salt = pin.get("salt")?.as_str()?;
    let hash = pin.get("hash")?.as_str()?;
    let number = |key: &str| obj.get(key).and_then(js_number).unwrap_or(0.0);
    let fail_count = number("failCount").floor().max(0.0);
    let lockout_until = number("lockoutUntil").max(0.0);
    Some(json!({
        "version": 1,
        "enabled": true,
        "templates": templates.iter().map(|t| nums_json(t)).collect::<Vec<_>>(),
        "pin": { "salt": salt, "hash": hash },
        "createdAt": json_num(number("createdAt")),
        "updatedAt": json_num(number("updatedAt")),
        "failCount": json_num(fail_count),
        "lockoutUntil": json_num(lockout_until),
    }))
}

/// A one-time proof that a face/PIN check just passed (Settings actions).
pub fn new_ticket(now: f64) -> Option<Value> {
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

// OS randomness is a platform API, not a crate: bcrypt on Windows, /dev/urandom elsewhere.
mod os_random {
    #[cfg(windows)]
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: isize, buffer: *mut u8, length: u32, flags: u32) -> i32;
    }

    #[cfg(windows)]
    pub fn fill(buf: &mut [u8]) -> bool {
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        unsafe {
            BCryptGenRandom(0, buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) == 0
        }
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
