//! Provider se poochhna: ye chabi chalti hai? aur is par kaun se models hain?
//!
//! App ki Settings ka "Check" button aur model ki list yahin se aati hai. Har
//! provider ki apni sarkari library se (anthropic, google-genai, openai), wohi jo
//! pipeline khud istemal karti hai — is liye jo yahan chale wohi baat-cheet mein
//! chalta hai.
//!
//! Ye sawal muft hain: models ki list maangna kisi provider par bill nahi banata
//! aur awaaz ke requests ki hadd mein nahi ginta.
//!
//! `anthropic` aur `openai` ki libraries sirf us provider ke "Check" par import
//! hoti hain, engine ke boot par nahi: dono mil kar ~1,500 modules hain (naapa,
//! 20 Oct 2026 — boot ka ~5 s), aur ye sawal kabhi kabhar Settings se hi aata hai.
//! Google ki library sunne / bolne ke liye waise bhi load hoti hai.
//!
//! Port of `providers.py`. SDK calls (`anthropic`, `openai`, `google-genai`) yahan
//! seedhe HTTP par hain (`reqwest`), wohi endpoints aur wohi error qismen.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};

use crate::config::{openrouter_claude, Ears, Voice};
use crate::tts_gemini::GoogleErrorInfo;

pub const TIMEOUT_SECS: f64 = 15.0;
pub const GROQ_BASE_URL: &str = "https://api.groq.com/openai/v1";
pub const GROK_BASE_URL: &str = "https://api.x.ai/v1";
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const NVIDIA_BASE_URL: &str = "https://integrate.api.nvidia.com/v1";
const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

/// List ke upar aane wale models, aur un ke saath ek lafz ki wazahat.
/// Tarteeb ahem hai: isi tarteeb se upar wale models aate hain.
const NOTES: &[(&str, &[(&str, &str)])] = &[
    (
        "anthropic",
        &[
            ("claude-haiku-5-5", "Fastest"),
            ("claude-sonnet-5-5", "Balanced"),
            ("claude-opus-5-5", "Smartest"),
        ],
    ),
    // 7 Nov 2026: Gemini ab PC ka kaam bhi karta hai (gemini_relay.py). Muft key par Flash-Lite
    // ki din ki hadd ~500 requests, 3.8 Flash ki ~20 (Google publish nahi karta, 429 se naapi).
    (
        "gemini",
        &[
            ("gemini-3.5-flash-lite", "Recommended for free keys"),
            ("gemini-3.8-flash", "Smarter, low free limit"),
        ],
    ),
    (
        "groq",
        &[
            ("openai/gpt-oss-120b", "Recommended"),
            ("llama-3.3-70b-versatile", "Fast"),
        ],
    ),
    (
        "grok",
        &[("grok-4", "Recommended"), ("grok-4-fast", "Fast")],
    ),
    (
        "nvidia",
        &[
            ("meta/llama-3.3-70b-instruct", "Recommended"),
            ("nvidia/llama-3.1-nemotron-70b-instruct", "Fast"),
        ],
    ),
    // OpenRouter par sirf Claude (OpenRouter ke naam, 14 Oct 2026 ki list se).
    (
        "openrouter",
        &[
            ("anthropic/claude-haiku-5.5", "Recommended"),
            ("anthropic/claude-sonnet-5.5", "Balanced"),
            ("anthropic/claude-opus-5.5", "Smartest"),
        ],
    ),
];

/// Gemini ke baat-cheet wale models: "gemini-3.8-flash", "gemini-3.5-flash-lite",
/// "gemini-3.1-pro-preview", "gemini-flash-latest". Is key par awaaz, tasveer,
/// live aur doosre kaamon ke darjanon models bhi aate hain — wo dimagh nahi hain.
static GEMINI_BRAIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:gemini-(?:\d+(?:\.\d+)?-)?(?:flash|pro)(?:-lite)?(?:-latest|-preview(?:-[\d-]+)?)?)$")
        .expect("gemini brain regex")
});
/// Groq par wo cheezein jo chat model nahi (sunna, bolna, pehra, agent systems).
const GROQ_NOT_A_BRAIN: &[&str] = &[
    "whisper", "tts", "guard", "playai", "orpheus", "compound", "embed", "safeguard",
];
/// NVIDIA par bhi kuch models awaaz/tasveer/embedding ke hain, dimagh nahi.
const NVIDIA_NOT_A_BRAIN: &[&str] = &[
    "embed", "rerank", "retriev", "tts", "riva", "parakeet", "canary", "guard", "safety",
];

/// Ek model jaisa Python dict `{id, label, note}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Model {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub note: String,
}

impl Model {
    fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            note: String::new(),
        }
    }

    fn into_json(self) -> Value {
        json!({"id": self.id, "label": self.label, "note": self.note})
    }
}

fn notes_for(provider: &str) -> &'static [(&'static str, &'static str)] {
    NOTES
        .iter()
        .find(|(name, _)| *name == provider)
        .map(|(_, notes)| *notes)
        .unwrap_or(&[])
}

fn ordered(provider: &str, models: Vec<Model>) -> Vec<Model> {
    let notes = notes_for(provider);
    let mut models = models;
    for model in &mut models {
        model.note = notes
            .iter()
            .find(|(id, _)| *id == model.id.as_str())
            .map(|(_, note)| (*note).to_string())
            .unwrap_or_default();
    }
    let mut featured = Vec::new();
    for (wanted, _) in notes {
        for model in &models {
            if model.id == *wanted {
                featured.push(model.clone());
            }
        }
    }
    featured.extend(
        models
            .into_iter()
            .filter(|model| !notes.iter().any(|(id, _)| *id == model.id.as_str())),
    );
    featured
}

fn one_line(text: &str, limit: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(limit).collect()
}

fn refused(provider: &str, suffix: &str, error: impl std::fmt::Display) -> Value {
    let code = if suffix == "network" {
        "network".to_string()
    } else {
        format!("{provider}_{suffix}")
    };
    json!({
        "ok": false,
        "code": code,
        "message": one_line(&error.to_string(), 240),
    })
}

fn status_suffix(status: u16) -> &'static str {
    match status {
        401 | 403 => "key_invalid",
        429 => "rate_limit",
        _ => "failed",
    }
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs_f64(TIMEOUT_SECS))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn get_text(
    client: &reqwest::Client,
    url: &str,
    bearer: Option<&str>,
    headers: &[(&str, &str)],
) -> Result<(u16, String), reqwest::Error> {
    let mut request = client.get(url);
    if let Some(token) = bearer {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await?;
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    Ok((status, text))
}

fn gemini_is_brain(name: &str) -> bool {
    GEMINI_BRAIN.is_match(name)
}

fn groq_is_brain(id: &str) -> bool {
    let lower = id.to_lowercase();
    !GROQ_NOT_A_BRAIN.iter().any(|tag| lower.contains(tag))
}

fn grok_is_brain(id: &str) -> bool {
    id.starts_with("grok") && !["image", "video", "imagine"].iter().any(|tag| id.contains(tag))
}

fn nvidia_is_brain(id: &str) -> bool {
    let lower = id.to_lowercase();
    !NVIDIA_NOT_A_BRAIN.iter().any(|tag| lower.contains(tag))
}

fn openai_style_models(body: &Value, keep: fn(&str) -> bool) -> Vec<Model> {
    let mut models: Vec<Model> = body
        .get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(Value::as_str)?.to_string();
                    keep(&id).then(|| Model::new(id.clone(), id))
                })
                .collect()
        })
        .unwrap_or_default();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models
}

fn models_json(models: Vec<Model>) -> Value {
    Value::Array(models.into_iter().map(Model::into_json).collect())
}

async fn anthropic_models(key: &str) -> Value {
    let client = http_client();
    let url = format!("{ANTHROPIC_BASE_URL}/v1/models?limit=100");
    let (status, text) = match get_text(
        &client,
        &url,
        None,
        &[("x-api-key", key), ("anthropic-version", "2023-06-01")],
    )
    .await
    {
        Ok(result) => result,
        Err(error) => return refused("anthropic", "network", error),
    };
    if !(200..300).contains(&status) {
        return refused("anthropic", status_suffix(status), one_line(&text, 240));
    }
    let data: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => return refused("anthropic", "failed", error),
    };
    let models = data
        .get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(Value::as_str)?.to_string();
                    let label = item
                        .get("display_name")
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| id.clone());
                    Some(Model::new(id, label))
                })
                .collect()
        })
        .unwrap_or_default();
    json!({"ok": true, "models": models_json(ordered("anthropic", models))})
}

async fn openai_style_models_for(
    provider: &str,
    base_url: &str,
    key: &str,
    keep: fn(&str) -> bool,
) -> Value {
    let client = http_client();
    let url = format!("{base_url}/models");
    let (status, text) = match get_text(&client, &url, Some(key), &[]).await {
        Ok(result) => result,
        Err(error) => return refused(provider, "network", error),
    };
    if !(200..300).contains(&status) {
        return refused(provider, status_suffix(status), one_line(&text, 240));
    }
    let data: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => return refused(provider, "failed", error),
    };
    json!({"ok": true, "models": models_json(ordered(provider, openai_style_models(&data, keep)))})
}

async fn groq_models(key: &str) -> Value {
    openai_style_models_for("groq", GROQ_BASE_URL, key, groq_is_brain).await
}

async fn grok_models(key: &str) -> Value {
    openai_style_models_for("grok", GROK_BASE_URL, key, grok_is_brain).await
}

async fn nvidia_models(key: &str) -> Value {
    openai_style_models_for("nvidia", NVIDIA_BASE_URL, key, nvidia_is_brain).await
}

async fn openrouter_models(key: &str) -> Value {
    let client = http_client();
    // Pehle key ki jaanch (`/key` — muft), phir us par Claude ke models.
    let key_url = format!("{OPENROUTER_BASE_URL}/key");
    let (status, text) = match get_text(&client, &key_url, Some(key), &[]).await {
        Ok(result) => result,
        Err(error) => return refused("openrouter", "network", error),
    };
    if !(200..300).contains(&status) {
        let suffix = if status == 402 {
            "no_credit"
        } else {
            status_suffix(status)
        };
        return refused("openrouter", suffix, one_line(&text, 240));
    }
    let url = format!("{OPENROUTER_BASE_URL}/models");
    let (status, text) = match get_text(&client, &url, Some(key), &[]).await {
        Ok(result) => result,
        Err(error) => return refused("openrouter", "network", error),
    };
    if !(200..300).contains(&status) {
        let suffix = if status == 402 {
            "no_credit"
        } else {
            status_suffix(status)
        };
        return refused("openrouter", suffix, one_line(&text, 240));
    }
    let data: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => return refused("openrouter", "failed", error),
    };
    let mut models = Vec::new();
    for model in data
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let Some(id) = model.get("id").and_then(Value::as_str).map(str::to_string) else {
            continue;
        };
        let modalities: Vec<String> = model
            .get("architecture")
            .and_then(|architecture| architecture.get("output_modalities"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .filter(|items: &Vec<String>| !items.is_empty())
            .unwrap_or_else(|| vec!["text".to_string()]);
        if !openrouter_claude(&id)
            || id.ends_with(":batch")
            || !modalities.iter().any(|m| m.as_str() == "text")
        {
            continue;
        }
        // "Anthropic: Claude Haiku 5.5" -> "Claude Haiku 5.5" (list mein sab Claude hi hain).
        let name = model
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or(id.as_str());
        let label = name.strip_prefix("Anthropic: ").unwrap_or(name).to_string();
        models.push(Model::new(id, label));
    }
    models.sort_by_key(|model| model.label.to_lowercase());
    json!({"ok": true, "models": models_json(ordered("openrouter", models))})
}

/// Google ki ghalti ki qism: "rate" | "daily" | "auth" | "other".
///
/// Yahi faisla `tts_gemini.py` ka `classify_google_error` hai. `tts_gemini.rs`
/// abhi wo function nahi deta, is liye us module ke `GoogleErrorInfo` trait par
/// ye chhota local roop likha hai.
fn classify_google_error(error: &dyn GoogleErrorInfo) -> &'static str {
    let text = error.error_message().to_lowercase();
    let code = error.status_code();
    if code == Some(429) || text.contains("resource_exhausted") || text.contains("quota") {
        // Google ka apna naam: "generate_requests_per_model_per_day" / "...PerDayPerProjectPerModel".
        return if text.contains("per_day") || text.contains("perday") || text.contains("per day")
        {
            "daily"
        } else {
            "rate"
        };
    }
    if matches!(code, Some(401) | Some(403))
        || text.contains("api key not valid")
        || text.contains("api_key_invalid")
        || text.contains("permission_denied")
    {
        return "auth";
    }
    "other"
}

struct GoogleHttpError {
    message: String,
    status: Option<i32>,
}

impl GoogleErrorInfo for GoogleHttpError {
    fn error_message(&self) -> String {
        self.message.clone()
    }

    fn status_code(&self) -> Option<i32> {
        self.status
    }
}

async fn gemini_models(key: &str) -> Value {
    let client = http_client();
    let url = format!("{GEMINI_BASE_URL}/models");
    let (status, text) = match get_text(&client, &url, None, &[("x-goog-api-key", key)]).await {
        Ok(result) => result,
        Err(error) => return refused("gemini", "network", error),
    };
    if !(200..300).contains(&status) {
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|value| {
                value
                    .get("error")
                    .and_then(|error| error.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| one_line(&text, 240));
        let error = GoogleHttpError {
            message: message.clone(),
            status: Some(status as i32),
        };
        let suffix = match classify_google_error(&error) {
            "auth" => "key_invalid",
            "rate" => "rate_limit",
            "daily" => "daily_quota",
            _ => "failed",
        };
        return refused("gemini", suffix, message);
    }
    let data: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        // network ki ghalti library ke apne naam se nahi aati
        Err(error) => return refused("gemini", "network", error),
    };
    let mut names: HashMap<String, Vec<String>> = HashMap::new();
    let mut labels: HashMap<String, String> = HashMap::new();
    for model in data
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let raw = model.get("name").and_then(Value::as_str).unwrap_or("");
        let name = raw.strip_prefix("models/").unwrap_or(raw).to_string();
        if name.is_empty() {
            continue;
        }
        let actions: Vec<String> = model
            .get("supportedActions")
            .or_else(|| model.get("supportedGenerationMethods"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        names.insert(name.clone(), actions);
        let display = model
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        labels.insert(
            name.clone(),
            if display.is_empty() {
                name.clone()
            } else {
                display.to_string()
            },
        );
    }
    let mut entries: Vec<(&String, &Vec<String>)> = names.iter().collect();
    entries.sort_by(|a, b| b.0.cmp(a.0));
    let brains: Vec<Model> = entries
        .into_iter()
        .filter(|(name, actions)| {
            gemini_is_brain(name) && actions.iter().any(|action| action.as_str() == "generateContent")
        })
        .map(|(name, _)| Model::new(name.clone(), labels[name].clone()))
        .collect();
    let ears = Ears::default().model;
    let voice = Voice::default().model;
    json!({
        "ok": true,
        "models": models_json(ordered("gemini", brains)),
        // Sunna aur bolna isi key par hain: ye models na hon to baat-cheet nahi chalegi.
        "ears": names.contains_key(&ears),
        "voice": names.contains_key(&voice),
    })
}

/// `{ok: True, models: [{id, label, note}]}` ya `{ok: False, code, message}`.
pub async fn list_models(provider: &str, key: &str) -> Value {
    if key.is_empty() {
        return json!({"ok": false, "code": format!("{provider}_key_missing"), "message": ""});
    }
    match provider {
        "anthropic" => anthropic_models(key).await,
        "gemini" => gemini_models(key).await,
        "groq" => groq_models(key).await,
        "openrouter" => openrouter_models(key).await,
        "grok" => grok_models(key).await,
        "nvidia" => nvidia_models(key).await,
        _ => json!({"ok": false, "code": "bad_provider", "message": provider}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str) -> Model {
        Model::new(id, id)
    }

    #[test]
    fn ordered_puts_noted_models_first_in_note_order() {
        let result = ordered(
            "groq",
            vec![model("other"), model("llama-3.3-70b-versatile"), model("openai/gpt-oss-120b")],
        );
        let ids: Vec<&str> = result.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["openai/gpt-oss-120b", "llama-3.3-70b-versatile", "other"]);
        assert_eq!(result[0].note, "Recommended");
        assert_eq!(result[2].note, "");
    }

    #[test]
    fn unknown_provider_has_no_notes() {
        let result = ordered("nope", vec![model("a"), model("b")]);
        assert_eq!(result.len(), 2);
        assert!(result.iter().all(|m| m.note.is_empty()));
    }

    #[test]
    fn filters_voice_and_image_models() {
        assert!(groq_is_brain("llama-3.3-70b-versatile"));
        assert!(!groq_is_brain("whisper-large-v3"));
        assert!(!groq_is_brain("playai-tts"));
        assert!(grok_is_brain("grok-4"));
        assert!(!grok_is_brain("grok-2-image"));
        assert!(!grok_is_brain("grok-video"));
        assert!(nvidia_is_brain("meta/llama-3.3-70b-instruct"));
        assert!(!nvidia_is_brain("nvidia/embed-qa-4"));
    }

    #[test]
    fn gemini_brain_is_fullmatch() {
        for name in [
            "gemini-3.8-flash",
            "gemini-3.5-flash-lite",
            "gemini-3.1-pro-preview",
            "gemini-flash-latest",
            "gemini-2.5-pro",
        ] {
            assert!(gemini_is_brain(name), "{name}");
        }
        for name in [
            "gemini-3.8-flash-tts",
            "gemini-embedding-001",
            "gemini-3.8-live",
            "gemini-2.5-flash-image",
        ] {
            assert!(!gemini_is_brain(name), "{name}");
        }
    }

    #[test]
    fn openai_style_list_sorts_by_id() {
        let body = json!({"data": [{"id": "b"}, {"id": "a"}, {"id": "whisper-1"}]});
        let models = openai_style_models(&body, groq_is_brain);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn refusal_code_is_prefixed_except_network() {
        assert_eq!(refused("groq", "rate_limit", "slow down")["code"], "groq_rate_limit");
        assert_eq!(refused("groq", "network", "offline")["code"], "network");
    }

    #[test]
    fn refusal_message_is_one_line_and_short() {
        let long = format!("first\nsecond   {}", "x".repeat(400));
        let value = refused("gemini", "failed", long);
        let message = value["message"].as_str().unwrap();
        assert!(!message.contains('\n'));
        assert_eq!(message.chars().count(), 240);
        assert!(message.starts_with("first second"));
    }

    #[test]
    fn gemini_error_classification() {
        let rate = GoogleHttpError {
            message: "Quota exceeded".into(),
            status: Some(429),
        };
        assert_eq!(classify_google_error(&rate), "rate");
        let daily = GoogleHttpError {
            message: "Quota exceeded per_day".into(),
            status: Some(429),
        };
        assert_eq!(classify_google_error(&daily), "daily");
        let auth = GoogleHttpError {
            message: "API key not valid".into(),
            status: Some(400),
        };
        assert_eq!(classify_google_error(&auth), "auth");
        let other = GoogleHttpError {
            message: "boom".into(),
            status: Some(500),
        };
        assert_eq!(classify_google_error(&other), "other");
    }
}
