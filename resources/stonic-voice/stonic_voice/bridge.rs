//! Engine aur app ke beech ka pul.
//!
//! Fonix ke apne tools (yaadash, web search, screenshot, notes…) app ke andar
//! chalte hain — wohi code jo asal voice assistant ka hai (src/ai-tools). Engine
//! unhein dobara nahi likhta; sirf hukm bhejta hai aur natija leta hai:
//!
//!     engine ──"stonic-tool-call" {id, name, args}──> app   (awaaz wale data channel par)
//!     app    ──POST /beta/tool-result {id, ok, text, image?}──> engine
//!
//! Isi channel par "abhi kya ho raha hai" ki khabrein bhi jati hain
//! ("stonic-activity"), taake screen par kaam nazar aaye.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use tokio::sync::oneshot;

// App se aane wale natije ki haddein (yaad-dasht aur model ke context ki hifazat).
pub const MAX_RESULT_CHARS: usize = 24_000;
pub const MAX_IMAGE_BASE64_CHARS: usize = 6_000_000;

/// Worker jo app ke data channel par frame bhej sakta hai (pipecat ka
/// `worker.queue_frame(RTVIServerMessageFrame(data=...))` ka Rust roop).
#[async_trait::async_trait]
pub trait AppWorker: Send + Sync {
    async fn queue_frame(&self, data: Value) -> Result<(), String>;
}

/// App ko paigham bhejne ka raasta. Pipeline ban jane ke baad `attach` hota hai.
#[derive(Clone, Default)]
pub struct AppChannel {
    worker: Arc<RwLock<Option<Arc<dyn AppWorker>>>>,
}

impl AppChannel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach(&self, worker: Arc<dyn AppWorker>) {
        *self.worker.write() = Some(worker);
    }

    pub async fn send(&self, data: Value) -> bool {
        let worker = self.worker.read().clone();
        let Some(worker) = worker else {
            return false;
        };
        match worker.queue_frame(data.clone()).await {
            Ok(()) => true,
            Err(error) => {
                // session band ho rahi ho to bhi dimagh na gire
                let kind = data.get("type").and_then(Value::as_str).unwrap_or("");
                log::debug!("App ko paigham nahi gaya ({kind}): {error}");
                false
            }
        }
    }
}

/// App ke tool ko bulana aur us ke natije ka intezar.
pub struct ToolBridge {
    channel: AppChannel,
    timeout: f64,
    waiting: Mutex<HashMap<String, oneshot::Sender<Value>>>,
}

impl ToolBridge {
    pub fn new(channel: AppChannel, timeout_secs: f64) -> Self {
        Self {
            channel,
            timeout: timeout_secs,
            waiting: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_default_timeout(channel: AppChannel) -> Self {
        Self::new(channel, 90.0)
    }

    pub fn channel(&self) -> &AppChannel {
        &self.channel
    }

    pub async fn call(&self, name: &str, args: Value) -> Value {
        let call_id = uuid::Uuid::new_v4().simple().to_string();
        let (tx, rx) = oneshot::channel();
        self.waiting.lock().insert(call_id.clone(), tx);
        let message = json!({
            "type": "stonic-tool-call",
            "id": call_id,
            "name": name,
            "args": args,
        });
        if !self.channel.send(message).await {
            self.waiting.lock().remove(&call_id);
            return json!({
                "ok": false,
                "text": format!("{name} could not run: the Fonix app is not connected right now."),
            });
        }
        let secs = if self.timeout.is_finite() && self.timeout > 0.0 {
            self.timeout
        } else {
            0.0
        };
        let result = match tokio::time::timeout(Duration::from_secs_f64(secs), rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => {
                // shortcut: sender dropped without result; treat as timeout, revisit if close() needs a distinct message.
                log::warn!("App ka tool {name} {} s mein jawab na de saka", self.timeout.round() as i64);
                json!({
                    "ok": false,
                    "text": format!("{name} did not answer in time. Do not retry it right now; tell them it did not work."),
                })
            }
            Err(_) => {
                log::warn!("App ka tool {name} {} s mein jawab na de saka", self.timeout.round() as i64);
                json!({
                    "ok": false,
                    "text": format!("{name} did not answer in time. Do not retry it right now; tell them it did not work."),
                })
            }
        };
        self.waiting.lock().remove(&call_id);
        result
    }

    /// App ka jawab. `false` = aisi koi call intezar mein nahi (der se aaya, ya ghalat id).
    pub fn resolve(&self, call_id: impl AsRef<str>, payload: impl AsRef<Value>) -> bool {
        let Some(sender) = self.waiting.lock().remove(call_id.as_ref()) else {
            return false;
        };
        let result = build_result(payload.as_ref());
        sender.send(result).is_ok()
    }

    pub fn close(&self) {
        let pending: Vec<_> = {
            let mut waiting = self.waiting.lock();
            std::mem::take(&mut *waiting).into_values().collect()
        };
        for sender in pending {
            let _ = sender.send(json!({
                "ok": false,
                "text": "The conversation ended before this finished.",
            }));
        }
    }
}

fn build_result(payload: &Value) -> Value {
    let mut result = serde_json::Map::new();
    result.insert(
        "ok".to_string(),
        Value::Bool(payload.get("ok").map(py_truthy).unwrap_or(false)),
    );
    let text = match payload.get("text") {
        Some(value) if py_truthy(value) => py_str(value),
        _ => String::new(),
    };
    result.insert(
        "text".to_string(),
        Value::String(text.chars().take(MAX_RESULT_CHARS).collect()),
    );
    if let Some(image) = payload.get("image").and_then(Value::as_object) {
        if let Some(Value::String(data)) = image.get("data") {
            let data_len = data.chars().count();
            if data_len > 0 && data_len <= MAX_IMAGE_BASE64_CHARS {
                let mime = match image.get("mimeType") {
                    Some(value) if py_truthy(value) => py_str(value),
                    _ => "image/jpeg".to_string(),
                };
                result.insert(
                    "image".to_string(),
                    json!({
                        "data": data,
                        "mimeType": mime.chars().take(40).collect::<String>(),
                    }),
                );
            }
        }
    }
    Value::Object(result)
}

fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
