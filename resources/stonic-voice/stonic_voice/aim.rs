//! Nishana: "ye cheez screen par kahan hai?" — UI-TARS se.
//!
//! Beta ka dimagh (Claude) screen dekh kar faisla karta hai ke kya dabana hai aur
//! use lafzon mein batata hai ("the blue Save button at the bottom right of the
//! dialog"). Ye file wohi jumla aur screen ki taaza tasveer UI-TARS ko deti hai —
//! ek chhota model jo sirf isi kaam par sikhaya gaya hai — aur wo pixel batata hai.
//!
//! Wohi sawal aur wohi jawab ka tareeqa jo asal computer agent mein hai (Agent S3
//! ka `generate_coords`): model ko tasveer ke baad ek line, jawab mein pehle do
//! adad = x, y, usi tasveer ke paimane mein jo bheji gayi.
//!
//! Raasta OpenAI-jaisa `/chat/completions` hai: user ki apni OpenRouter key par
//! seedha OpenRouter. Ghalti ka matn angrezi mein hai — wo dimagh ko jata hai, jo
//! use user ki zubaan mein bolta hai. Chup chaap kisi doosre raaste par girna nahi:
//! nishana na lage to kaam rukta hai aur wajah boli jati hai.
//!
//! Port of `aim.py`. `httpx` -> `reqwest`; `Shot` `crate::hands` se aata hai.

use std::fmt;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

use crate::hands::Shot;

static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)?").expect("aim number regex"));

/// Jawab tasveer se itna bahar ho to wo nishana nahi, model ki ghalti hai.
const SLACK: f64 = 1.02;

/// Nishana na lag saka. `kind` wohi naam hain jo app ka card pehchanta hai (src/lib/api-issue.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AimError {
    pub message: String,
    pub kind: String,
}

impl AimError {
    pub fn new(message: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: kind.into(),
        }
    }
}

impl fmt::Display for AimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AimError {}

pub fn prompt_for(description: &str) -> String {
    format!("Query:{description}\nOutput only the coordinate of one point in your response.\n")
}

/// Python ka `round` (banker's rounding): 0.5 bilkul beech ho to qareeb ka juft adad.
fn py_round(value: f64) -> f64 {
    let floor = value.floor();
    if (value - floor - 0.5).abs() <= f64::EPSILON {
        if (floor as i64) % 2 == 0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        value.round()
    }
}

/// Model ke jawab se x, y (tasveer ke pixel).
pub fn parse_point(text: &str, width: i64, height: i64) -> Result<(i64, i64), AimError> {
    let numbers: Vec<&str> = NUMBER.find_iter(text).map(|m| m.as_str()).collect();
    if numbers.len() < 2 {
        return Err(AimError::new(
            "The pointing model did not return a position. Describe the element differently and try again.",
            "bad_answer",
        ));
    }
    let x: f64 = numbers[0].parse().unwrap_or(0.0);
    let y: f64 = numbers[1].parse().unwrap_or(0.0);
    if x > width as f64 * SLACK || y > height as f64 * SLACK {
        return Err(AimError::new(
            "The pointing model returned a position outside the screen. Describe the element differently and try again.",
            "bad_answer",
        ));
    }
    Ok((
        (py_round(x) as i64).min(width - 1),
        (py_round(y) as i64).min(height - 1),
    ))
}

/// OpenRouter ki rukawat -> saaf wajah (wohi matn jo asal computer agent ka hai, runner.py).
pub fn explain_status(status: i64, body: &str) -> AimError {
    let text = body.to_lowercase();
    let has = |marker: &str| text.contains(marker);
    if has("key limit exceeded") || has("limit exceeded for this key") || has("key spending limit")
    {
        return AimError::new(
            "The OpenRouter API key has reached the spending limit set on it. Raise the key's limit on openrouter.ai, or use another key.",
            "key_limit",
        );
    }
    if status == 401 {
        return AimError::new(
            "OpenRouter rejected the API key saved in Beta settings (wrong, deleted or disabled). A working OpenRouter key is needed there.",
            "invalid_key",
        );
    }
    if status == 402 {
        return AimError::new(
            "The OpenRouter key is fine, but the OpenRouter account has no credits left. Credits are added on openrouter.ai.",
            "no_credits",
        );
    }
    if has("no endpoints found") || has("data policy") || has("no allowed providers") {
        return AimError::new(
            "OpenRouter has no provider for the pointing model with this account's privacy settings. It is allowed on openrouter.ai under Settings, Privacy.",
            "model_unavailable",
        );
    }
    if status == 403 {
        return AimError::new(
            "OpenRouter refused the request (a guardrail or privacy setting on the account, or the key lacks permission).",
            "forbidden",
        );
    }
    if status == 429 {
        return AimError::new(
            "OpenRouter is rate-limiting this key right now. Nothing is wrong with the key; it works again in a minute.",
            "rate_limit",
        );
    }
    if status >= 500 {
        return AimError::new(
            "OpenRouter did not answer. It usually works again in a moment.",
            "unavailable",
        );
    }
    AimError::new(
        format!("The pointing model refused the request (HTTP {status})."),
        "refused",
    )
}

/// UI-TARS se ek nuqta. Ek baat-cheet ke liye ek connection, garam rakha hua.
pub struct Aimer {
    url: String,
    key: String,
    model: String,
    timeout: Duration,
    client: Mutex<Option<reqwest::Client>>,
}

impl Aimer {
    pub fn new(url: impl Into<String>, key: impl Into<String>, model: impl Into<String>, timeout_secs: f64) -> Self {
        Self {
            url: format!("{}/chat/completions", url.into().trim_end_matches('/')),
            key: key.into(),
            model: model.into(),
            timeout: Duration::from_secs_f64(timeout_secs),
            client: Mutex::new(None),
        }
    }

    pub fn with_default_timeout(url: impl Into<String>, key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(url, key, model, 20.0)
    }

    pub fn ready(&self) -> bool {
        !self.key.is_empty()
    }

    fn http(&self) -> reqwest::Client {
        let timeout = self.timeout;
        let mut client = self.client.lock();
        client
            .get_or_insert_with(|| {
                reqwest::Client::builder()
                    .timeout(timeout)
                    .connect_timeout(Duration::from_secs_f64(8.0))
                    .pool_idle_timeout(Duration::from_secs(300))
                    .build()
                    .unwrap_or_else(|_| reqwest::Client::new())
            })
            .clone()
    }

    pub async fn close(&self) {
        let client = self.client.lock().take();
        drop(client);
    }

    /// `description` wali cheez `shot` mein kahan hai — us tasveer ke pixel.
    pub async fn locate(&self, description: &str, shot: &Shot) -> Result<(i64, i64), AimError> {
        if self.key.is_empty() {
            return Err(AimError::new(
                "Screen control is set to UI-TARS, and there is no OpenRouter API key in Beta settings. They can paste one there, or switch Screen control to Claude.",
                "no_key",
            ));
        }
        let body = json!({
            "model": self.model,
            "temperature": 0,
            "max_tokens": 128,
            "stream": false,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": format!("data:{};base64,{}", shot.mime, shot.b64()), "detail": "high"}},
                    {"type": "text", "text": prompt_for(description)},
                ],
            }],
        });
        let started = Instant::now();
        let response = self
            .http()
            .post(&self.url)
            .json(&body)
            .header("Authorization", format!("Bearer {}", self.key))
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    AimError::new(
                        "The pointing model took too long to answer. It usually works on a second try.",
                        "timeout",
                    )
                } else {
                    AimError::new(
                        format!(
                            "The pointing model could not be reached ({}). Check the internet connection.",
                            http_error_name(&error)
                        ),
                        "network",
                    )
                }
            })?;
        let status = response.status().as_u16() as i64;
        let text = response.text().await.unwrap_or_default();
        if status != 200 {
            let head: String = text.chars().take(2000).collect();
            return Err(explain_status(status, &head));
        }
        let data: Value = serde_json::from_str(&text).map_err(|_| {
            AimError::new(
                "The pointing model sent an answer that could not be read.",
                "bad_answer",
            )
        })?;
        if let Some(error) = data.get("error").filter(|value| value.is_object()) {
            // OpenRouter kabhi 200 ke andar ghalti bhejta hai (provider ki rukawat).
            let code = error
                .get("code")
                .and_then(Value::as_i64)
                .unwrap_or(502);
            let message = py_str(error.get("message").unwrap_or(&Value::Null));
            return Err(explain_status(code, &message));
        }
        let answer = data
            .get("choices")
            .and_then(|choices| choices.get(0))
            .and_then(|choice| choice.get("message"))
            .and_then(|message| message.get("content"))
            .map(py_str)
            .ok_or_else(|| {
                AimError::new("The pointing model sent an empty answer.", "bad_answer")
            })?;
        let point = parse_point(&answer, shot.width as i64, shot.height as i64)?;
        log::info!(
            "Nishana: {} ms, {:?} / {}x{}",
            started.elapsed().as_millis(),
            point,
            shot.width,
            shot.height
        );
        log::debug!("Nishana: '{description}' -> {answer:?}");
        Ok(point)
    }
}

fn http_error_name(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "TimeoutException"
    } else if error.is_connect() {
        "ConnectError"
    } else {
        "HTTPError"
    }
}

/// Python ka `str(value)`: None -> "", string waise hi, baqi JSON shakl.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_is_one_line_after_query() {
        assert_eq!(
            prompt_for("the Save button"),
            "Query:the Save button\nOutput only the coordinate of one point in your response.\n"
        );
    }

    #[test]
    fn parses_first_two_numbers() {
        assert_eq!(parse_point("123, 45", 1920, 1080).unwrap(), (123, 45));
        assert_eq!(parse_point("point (7.9, 8.1)", 100, 100).unwrap(), (8, 8));
    }

    #[test]
    fn rounds_like_python() {
        // Python: round(10.5) == 10, round(11.5) == 12
        assert_eq!(parse_point("10.5 11.5", 100, 100).unwrap(), (10, 12));
    }

    #[test]
    fn clamps_to_last_pixel() {
        assert_eq!(parse_point("99.9 99.9", 100, 100).unwrap(), (99, 99));
    }

    #[test]
    fn too_few_numbers_is_bad_answer() {
        let error = parse_point("no numbers here", 100, 100).unwrap_err();
        assert_eq!(error.kind, "bad_answer");
    }

    #[test]
    fn point_outside_screen_is_bad_answer() {
        let error = parse_point("500 10", 100, 100).unwrap_err();
        assert_eq!(error.kind, "bad_answer");
    }

    #[test]
    fn explains_openrouter_statuses() {
        assert_eq!(explain_status(401, "").kind, "invalid_key");
        assert_eq!(explain_status(402, "").kind, "no_credits");
        assert_eq!(explain_status(403, "").kind, "forbidden");
        assert_eq!(explain_status(429, "").kind, "rate_limit");
        assert_eq!(explain_status(500, "").kind, "unavailable");
        assert_eq!(explain_status(418, "").kind, "refused");
        assert_eq!(
            explain_status(400, "Key limit exceeded").kind,
            "key_limit"
        );
        assert_eq!(
            explain_status(400, "No endpoints found").kind,
            "model_unavailable"
        );
    }
}
