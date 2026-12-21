// Port of FONIX-GEN1/Fonix/services/memory/llm-relay.js.
//
// The digest's LLM call, relayed from the main process to the renderer: the
// relay only sends a REQUEST and checks the reply that comes back, because the
// cloud token / API key / engine choice all live in the renderer.
//
// Adapted for Rust: the JS version returns a Promise and uses setTimeout. Here
// `request` registers the pending call and sends it; the caller drops it with
// `expire(now)` when the timeout passes. No network and no renderer here.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

pub const DEFAULT_TIMEOUT_MS: i64 = 90 * 1000;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[derive(Clone, Debug, Default)]
pub struct LlmRequest {
    pub system: String,
    pub user: String,
    pub max_output_tokens: Option<i64>,
}

impl LlmRequest {
    pub fn new(system: &str, user: &str, max_output_tokens: Option<i64>) -> Self {
        Self { system: system.to_string(), user: user.to_string(), max_output_tokens }
    }

    pub fn from_json(value: &Value) -> Self {
        Self {
            system: value.get("system").and_then(Value::as_str).unwrap_or("").to_string(),
            user: value.get("user").and_then(Value::as_str).unwrap_or("").to_string(),
            max_output_tokens: value.get("maxOutputTokens").and_then(Value::as_i64),
        }
    }
}

#[derive(Clone, Debug)]
pub struct LlmReply {
    pub text: String,
    pub cost_usd: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RelayError {
    Timeout,
    NoLlm,
    Other(String),
}

impl RelayError {
    pub fn code(&self) -> &str {
        match self {
            RelayError::Timeout => "timeout",
            RelayError::NoLlm => "no_llm",
            RelayError::Other(code) => code.as_str(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Resolution {
    Resolved(LlmReply),
    Failed(String),
    Unknown,
}

struct Pending {
    at: i64,
}

pub struct LlmRelay {
    timeout_ms: i64,
    pending: HashMap<String, Pending>,
    seq: i64,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl LlmRelay {
    pub fn new(timeout_ms: Option<i64>) -> Self {
        Self::with_clock(timeout_ms, now_ms)
    }

    pub fn with_clock<F: Fn() -> i64 + Send + Sync + 'static>(timeout_ms: Option<i64>, clock: F) -> Self {
        Self {
            timeout_ms: timeout_ms.filter(|t| *t > 0).unwrap_or(DEFAULT_TIMEOUT_MS),
            pending: HashMap::new(),
            seq: 0,
            now: Box::new(clock),
        }
    }

    fn now(&self) -> i64 {
        (self.now)()
    }

    /// Registers the request, hands it to `send` and returns its id.
    /// `send` returns false when nobody listens (window closed).
    pub fn request(&mut self, req: &LlmRequest, send: &mut dyn FnMut(&Value) -> bool) -> Result<String, RelayError> {
        self.seq += 1;
        let id = format!("llm-{}-{}", self.now(), self.seq);
        let payload = json!({
            "id": id.clone(),
            "system": &req.system,
            "user": &req.user,
            "maxOutputTokens": req.max_output_tokens,
        });
        let delivered = send(&payload);
        if !delivered {
            return Err(RelayError::NoLlm);
        }
        self.pending.insert(id.clone(), Pending { at: self.now() });
        Ok(id)
    }

    /// The renderer's reply. Unknown or old ids are silently dropped.
    pub fn resolve(&mut self, reply: &Value) -> Resolution {
        let Some(id) = reply.get("id").and_then(Value::as_str) else {
            return Resolution::Unknown;
        };
        if self.pending.remove(id).is_none() {
            return Resolution::Unknown;
        }
        if let Some(error) = reply.get("error").and_then(Value::as_str) {
            return Resolution::Failed(error.chars().take(40).collect());
        }
        let text = reply.get("text").and_then(Value::as_str).unwrap_or("").to_string();
        let cost_usd = reply.get("costUsd").and_then(Value::as_f64);
        Resolution::Resolved(LlmReply { text, cost_usd })
    }

    /// Renderer gone (reload / closed): every waiting request fails now.
    pub fn cancel_all(&mut self, _code: &str) -> Vec<String> {
        let ids: Vec<String> = self.pending.keys().cloned().collect();
        self.pending.clear();
        ids
    }

    /// Timers are explicit in Rust: drops requests older than the timeout.
    pub fn expire(&mut self, now: i64) -> Vec<String> {
        let timeout = self.timeout_ms;
        let mut expired = Vec::new();
        self.pending.retain(|id, pending| {
            if now - pending.at >= timeout {
                expired.push(id.clone());
                false
            } else {
                true
            }
        });
        expired
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }
}
