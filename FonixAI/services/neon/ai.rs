// Port of FONIX-GEN1/Fonix/services/neon/ai.js.
//
// OpenAI-compatible request payload building is ported for the Neon AI
// Gateway. The HTTP calls (model catalog, chat completions, SSE streaming) are
// not: this host has no HTTP client, so chat() and list_models() report
// unavailable after the same configuration and argument checks.

use serde_json::{json, Map, Value};

const NOT_CONFIGURED: &str =
    "Neon AI Gateway is not configured (NEON_AI_GATEWAY_BASE_URL / NEON_AI_GATEWAY_TOKEN missing)";
const UNAVAILABLE: &str = "Neon AI Gateway HTTP calls are not available in this host (no HTTP client)";

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_string()
}

pub fn ai_gateway_base_url() -> String {
    env("NEON_AI_GATEWAY_BASE_URL").trim_end_matches('/').to_string()
}

pub fn ai_gateway_token() -> String {
    env("NEON_AI_GATEWAY_TOKEN")
}

pub fn configured() -> bool {
    !ai_gateway_base_url().is_empty() && !ai_gateway_token().is_empty()
}

fn require_configured() -> Result<(), String> {
    if configured() { Ok(()) } else { Err(NOT_CONFIGURED.to_string()) }
}

// shortcut: no HTTP client, add one (or a gateway transport) when chat is wired.

/// JavaScript truthiness, for defaults the JS code applies with `||`.
fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// The JSON body `chat()` would POST to /v1/chat/completions.
pub fn chat_request_body(args: &Value) -> Result<Value, String> {
    let messages = args.get("messages").and_then(Value::as_array);
    let Some(messages) = messages else {
        return Err("chat needs a non-empty messages array".to_string());
    };
    if messages.is_empty() {
        return Err("chat needs a non-empty messages array".to_string());
    }
    let mut body = Map::new();
    let model = match args.get("model") {
        Some(model) if js_truthy(model) => model.clone(),
        _ => json!("gpt-5-mini"),
    };
    body.insert("model".to_string(), model);
    body.insert("messages".to_string(), Value::Array(messages.clone()));
    if let Some(max_tokens) = args.get("maxTokens").filter(|v| js_truthy(v)) {
        body.insert("max_tokens".to_string(), max_tokens.clone());
    }
    if let Some(temperature) = args.get("temperature").filter(|v| v.is_number()) {
        body.insert("temperature".to_string(), temperature.clone());
    }
    Ok(Value::Object(body))
}

/// Models this branch serves, with enabled/unavailable_reason per model.
pub fn list_models() -> Result<Value, String> {
    require_configured()?;
    Err(UNAVAILABLE.to_string())
}

/// Chat completion through the gateway.
pub fn chat(args: &Value) -> Result<Value, String> {
    let _body = chat_request_body(args)?;
    require_configured()?;
    Err(UNAVAILABLE.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_defaults_model_and_keeps_messages() {
        let body = chat_request_body(&json!({
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .unwrap();
        assert_eq!(body["model"], "gpt-5-mini");
        assert_eq!(body["messages"][0]["role"], "user");
        assert!(body.get("max_tokens").is_none());
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn body_adds_only_truthy_max_tokens_and_numeric_temperature() {
        let body = chat_request_body(&json!({
            "model": "m1",
            "messages": [{ "role": "user", "content": "hi" }],
            "maxTokens": 0,
            "temperature": 0.2
        }))
        .unwrap();
        assert_eq!(body["model"], "m1");
        assert!(body.get("max_tokens").is_none());
        assert_eq!(body["temperature"], 0.2);

        let body = chat_request_body(&json!({
            "messages": [{ "role": "user", "content": "hi" }],
            "maxTokens": 16,
            "temperature": "warm"
        }))
        .unwrap();
        assert_eq!(body["max_tokens"], 16);
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn chat_rejects_empty_messages() {
        assert_eq!(
            chat_request_body(&json!({ "messages": [] })).unwrap_err(),
            "chat needs a non-empty messages array"
        );
        assert!(chat_request_body(&json!({})).is_err());
    }
}
