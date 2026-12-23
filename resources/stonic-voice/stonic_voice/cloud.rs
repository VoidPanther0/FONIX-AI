//! Fonix Cloud ka raasta: kaan aur munh hamare gateway se, user ke plan ke andar.
//!
//! Engine ke paas yahan kisi provider ki key nahi hoti — sirf Fonix ka token
//! (device key ya login token) jo app deti hai. Gateway
//! (stonic-cloud-gateway/src/voice-beta.js) us token se user pehchanta hai, plan
//! ki hadd dekhta hai, Google se baat karta hai aur har hisse ka hisaab alag
//! likhta hai:
//!
//!     kaan    WS   /v1/voice-beta/listen/…   Google ki Live transcription ka relay
//!     dimagh  POST /v1/chat/completions      (pipeline.py — Pipecat ka OpenAI service)
//!     munh    POST /v1/voice-beta/speech     Gemini 3.8 TTS, awaaz stream hoti hai
//!
//! Rust port of `cloud.py`. Same public functions/types/behavior.
//!
//! `SpeechUnavailable` lives in `crate::tts_gemini` (ported separately); this
//! file only assumes `SpeechUnavailable::new(code, message)`.
//! `httpx` is replaced by `reqwest`, `loguru` by the `log` crate, and
//! `google.genai.types` by the small local [`HttpOptions`] struct.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures::{Stream, StreamExt};
use serde_json::{json, Map, Value};

use crate::tts_gemini::SpeechUnavailable;

pub const SPEECH_PATH: &str = "/v1/voice-beta/speech";
pub const LISTEN_PATH: &str = "/v1/voice-beta/listen";

// Pehli awaaz aam taur par ~1.1-1.6 s mein (naapa hua, 12 Oct 2026); ek tukre
// ki poori awaaz chand second. Is se lamba intezar = gateway ya Google atka hai.
pub const CONNECT_TIMEOUT_SECS: f64 = 10.0;
pub const READ_TIMEOUT_SECS: f64 = 30.0;
pub const KEEP_ALIVE_SECS: f64 = 300.0;

/// Gateway ka inkaar -> wo code jo app user ko dikha sake.
///
///     401 / 403  login nahi / account band        cloud_signin
///     402        plan nahi                        cloud_no_plan
///     429        plan ki hadd (khud reset hogi)   cloud_limit
///     422        Google ne ye line bolne se inkar kiya
///     baqi       gateway ya Google ka masla       cloud_unavailable
pub fn describe_denial(status: u16, body: &[u8]) -> SpeechUnavailable {
    let (message, resets_at) = denial_fields(body);
    let detail = truncate_chars(&collapse_ws(&message), 200);
    let (code, text) = denial(status, &message, &resets_at, &detail);
    SpeechUnavailable::new(code, text)
}

/// The code and text for one denial, split out so it can be tested without a
/// `SpeechUnavailable`.
fn denial(status: u16, message: &str, resets_at: &str, detail: &str) -> (&'static str, String) {
    match status {
        401 | 403 => (
            "cloud_signin",
            if detail.is_empty() {
                "Fonix Cloud did not accept this sign-in.".to_string()
            } else {
                detail.to_string()
            },
        ),
        402 => (
            "cloud_no_plan",
            if detail.is_empty() {
                "No active Fonix Cloud plan.".to_string()
            } else {
                detail.to_string()
            },
        ),
        429 => {
            if message == "too_many_requests" || message == "queue_timeout" {
                ("cloud_unavailable", "Too many requests at once.".to_string())
            } else if resets_at.is_empty() {
                // `resets_at` alag se: app isi se "kab khulega" likhti hai.
                ("cloud_limit", detail.to_string())
            } else {
                ("cloud_limit", format!("resets_at={resets_at}"))
            }
        }
        422 => (
            "cloud_voice_rejected",
            "The voice model would not speak this line.".to_string(),
        ),
        _ => (
            "cloud_unavailable",
            if detail.is_empty() {
                format!("Fonix Cloud returned {status}.")
            } else {
                detail.to_string()
            },
        ),
    }
}

/// `{"error": {"message": ..., "resets_at": ...}}` -> (message, resets_at).
/// A body that is not JSON reads as empty, like Python's `except ValueError`.
fn denial_fields(body: &[u8]) -> (String, String) {
    let source: &[u8] = if body.is_empty() { b"{}" } else { body };
    let parsed: Value = match serde_json::from_slice(source) {
        Ok(value) => value,
        Err(_) => return (String::new(), String::new()),
    };
    let parsed = if truthy(&parsed) {
        parsed
    } else {
        Value::Object(Map::new())
    };
    let error = match parsed.get("error") {
        Some(value) if truthy(value) => value.clone(),
        _ => Value::Object(Map::new()),
    };
    match &error {
        Value::Object(fields) => (
            py_str_opt(fields.get("message")),
            py_str_opt(fields.get("resets_at")),
        ),
        other => (py_str(other), String::new()),
    }
}

/// Munh, Fonix Cloud par: text aur ada jati hai, awaaz wapas stream hoti hai.
pub struct CloudSpeech {
    voice: String,
    url: String,
    token: String,
    http: reqwest::Client,
}

impl CloudSpeech {
    pub fn new(
        url: impl Into<String>,
        token: impl Into<String>,
        voice: impl Into<String>,
    ) -> Result<Self, reqwest::Error> {
        // httpx khali connection 5 second mein band kar deta hai; do jawabon ke
        // beech is se zyada waqfa aam hai, aur har jawab ka pehla tukra naye TLS
        // handshake ka intezar karta. Connection poori baat-cheet khula rahe.
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs_f64(CONNECT_TIMEOUT_SECS))
            .read_timeout(Duration::from_secs_f64(READ_TIMEOUT_SECS))
            .pool_idle_timeout(Duration::from_secs_f64(KEEP_ALIVE_SECS))
            .build()?;
        Ok(Self {
            voice: voice.into(),
            url: url.into(),
            token: token.into(),
            http,
        })
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.url.trim_end_matches('/'), path)
    }

    /// Gateway tak connection garam kar lo: pehla jawab TLS ka intezar na kare.
    ///
    /// Plan aur login app pehle hi pooch chuki hoti hai (/v1/voice-beta/session),
    /// is liye yahan sirf connection khulta hai.
    pub async fn check(&self) {
        if let Err(error) = self
            .http
            .get(self.endpoint("/health"))
            .bearer_auth(self.token.as_str())
            .send()
            .await
        {
            log::debug!(
                "Fonix Cloud: connection garam na ho saka ({error}) — pehli line par pata chalega"
            );
        }
    }

    pub async fn new_reply(&self) {}

    /// Ek line ki awaaz, tukron mein. Python ka `AsyncGenerator[bytes, None]`:
    /// pehla tukra aate hi bajna shuru ho jata hai.
    pub async fn speak(&self, text: &str, style: &str) -> Result<SpeechStream, SpeechUnavailable> {
        let mut payload = Map::new();
        payload.insert("text".to_string(), json!(text));
        payload.insert("voice".to_string(), json!(self.voice.as_str()));
        if !style.is_empty() {
            payload.insert("style".to_string(), json!(style));
        }
        let response = self
            .http
            .post(self.endpoint(SPEECH_PATH))
            .bearer_auth(self.token.as_str())
            .json(&Value::Object(payload))
            .send()
            .await
            .map_err(|error| http_unavailable(&error))?;
        if response.status().as_u16() != 200 {
            let status = response.status().as_u16();
            let body = response.bytes().await.unwrap_or_default();
            return Err(describe_denial(status, &body));
        }
        let inner = response.bytes_stream().map(|item| item.map(|bytes| bytes.to_vec()));
        Ok(SpeechStream {
            inner: Box::pin(inner),
            got_audio: false,
            finished: false,
        })
    }

    /// Python `await self._http.aclose()`. reqwest ka pool Client girne par
    /// band hota hai, is liye yahan karne ko kuch nahi; rakha sirf is liye ke
    /// caller wohi `close()` bula sake jo Python mein hai.
    pub async fn close(&self) {}
}

type ChunkStream = Pin<Box<dyn Stream<Item = Result<Vec<u8>, reqwest::Error>> + Send>>;

/// Awaaz ka tukra, ya aakhir mein wajah. Python ki tarah "koi awaaz nahi aayi"
/// stream ke khatam hone par ghalti banti hai.
pub struct SpeechStream {
    inner: ChunkStream,
    got_audio: bool,
    finished: bool,
}

impl Stream for SpeechStream {
    type Item = Result<Vec<u8>, SpeechUnavailable>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        loop {
            if this.finished {
                return Poll::Ready(None);
            }
            match this.inner.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    this.got_audio = true;
                    return Poll::Ready(Some(Ok(chunk)));
                }
                Poll::Ready(Some(Err(error))) => {
                    this.finished = true;
                    return Poll::Ready(Some(Err(http_unavailable(&error))));
                }
                Poll::Ready(None) => {
                    this.finished = true;
                    if this.got_audio {
                        return Poll::Ready(None);
                    }
                    return Poll::Ready(Some(Err(SpeechUnavailable::new(
                        "cloud_voice_failed",
                        "Fonix Cloud returned no audio for this line.",
                    ))));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// `httpx.HTTPError` -> `cloud_unavailable`, message clipped to 200 chars.
fn http_unavailable<E: std::fmt::Display>(error: &E) -> SpeechUnavailable {
    let kind = std::any::type_name::<E>().rsplit("::").next().unwrap_or("Error");
    let detail = truncate_chars(&format!("{kind}: {error}"), 200);
    SpeechUnavailable::new("cloud_unavailable", detail)
}

/// `google.genai.types.HttpOptions` ka itna hi hissa jitna yahan chahiye.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpOptions {
    pub base_url: String,
}

/// Kaan ka pata: Google ka SDK wohi rehta hai, sirf us ka base URL gateway
/// par mora jata hai. SDK is ke aage Live ka apna raasta jorta hai aur token
/// ko apni "key" samajh kar `x-goog-api-key` header mein bhejta hai.
pub fn listen_http_options(url: &str) -> HttpOptions {
    HttpOptions {
        base_url: format!("{url}{LISTEN_PATH}"),
    }
}

/// The part of the Google Live STT client that [`allow_plain_gateway`] adjusts.
///
/// Python reaches into `stt._client._api_client` and sets
/// `_websocket_base_url` / `_websocket_ssl_ctx` directly. Rust cannot poke
/// another crate's private fields, so the owner of the STT client implements
/// this trait for those two settings.
pub trait LiveGatewayTarget {
    fn set_websocket_base_url(&mut self, url: String);
    /// Use no TLS for the websocket (the local gateway has none).
    fn set_websocket_ssl_ctx_plain(&mut self);
}

/// Sirf development: `http://` gateway (apni machine par chalta hua).
///
/// SDK Live ke liye hamesha `wss://` banata hai; local gateway par TLS nahi
/// hota. Asli gateway `https://` hai aur ye function us par kuch nahi karta.
pub fn allow_plain_gateway(stt: &mut dyn LiveGatewayTarget, url: &str) {
    if !url.starts_with("http://") {
        return;
    }
    stt.set_websocket_base_url(format!(
        "{}{LISTEN_PATH}",
        url.replacen("http://", "ws://", 1)
    ));
    stt.set_websocket_ssl_ctx_plain();
}

// ── Chhote helpers (Python ke builtins ka roop) ──────────────────────────────

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// Python `str(value)`.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Python `str(value or "")`.
fn py_str_opt(value: Option<&Value>) -> String {
    match value {
        Some(value) if truthy(value) => py_str(value),
        _ => String::new(),
    }
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denial_codes_match_the_gateway() {
        assert_eq!(denial(401, "", "", "").0, "cloud_signin");
        assert_eq!(denial(403, "", "", "").0, "cloud_signin");
        assert_eq!(denial(402, "", "", "").0, "cloud_no_plan");
        assert_eq!(denial(422, "", "", "").0, "cloud_voice_rejected");
        assert_eq!(denial(500, "", "", "").0, "cloud_unavailable");
        assert_eq!(denial(500, "", "", "").1, "Fonix Cloud returned 500.");
    }

    #[test]
    fn denial_429_keeps_the_reset_time() {
        assert_eq!(denial(429, "", "2026-10-12T10:00:00Z", "").1, "resets_at=2026-10-12T10:00:00Z");
        assert_eq!(denial(429, "too_many_requests", "", "x").0, "cloud_unavailable");
        assert_eq!(denial(429, "queue_timeout", "", "x").0, "cloud_unavailable");
        assert_eq!(denial(429, "slow down", "", "slow down").1, "slow down");
    }

    #[test]
    fn denial_fields_reads_the_error_object() {
        let body = br#"{"error": {"message": "  bad   token ", "resets_at": "soon"}}"#;
        assert_eq!(denial_fields(body), ("  bad   token ".to_string(), "soon".to_string()));
        assert_eq!(denial_fields(br#"{"error": "nope"}"#), ("nope".to_string(), String::new()));
        assert_eq!(denial_fields(b"not json"), (String::new(), String::new()));
        assert_eq!(denial_fields(b""), (String::new(), String::new()));
        assert_eq!(denial_fields(br#"{"error": null}"#), (String::new(), String::new()));
    }

    #[test]
    fn listen_options_bend_to_the_gateway() {
        assert_eq!(
            listen_http_options("https://api.fonix.ai").base_url,
            "https://api.fonix.ai/v1/voice-beta/listen"
        );
    }

    #[derive(Default)]
    struct Target {
        base: String,
        plain: bool,
    }

    impl LiveGatewayTarget for Target {
        fn set_websocket_base_url(&mut self, url: String) {
            self.base = url;
        }
        fn set_websocket_ssl_ctx_plain(&mut self) {
            self.plain = true;
        }
    }

    #[test]
    fn plain_gateway_only_for_http() {
        let mut local = Target::default();
        allow_plain_gateway(&mut local, "http://127.0.0.1:8787");
        assert_eq!(local.base, "ws://127.0.0.1:8787/v1/voice-beta/listen");
        assert!(local.plain);

        let mut real = Target::default();
        allow_plain_gateway(&mut real, "https://api.fonix.ai");
        assert!(real.base.is_empty());
        assert!(!real.plain);
    }
}
