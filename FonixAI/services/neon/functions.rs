// Port of FONIX-GEN1/Fonix/services/neon/functions.js.
//
// Function URL building is ported: https://<branch-id>-<slug><host-suffix><path>.
// Calling a function needs an HTTP client, which this host does not have, so
// call() reports unavailable while build_request() still returns the exact
// request it would send.

use serde_json::{json, Map, Value};

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_string()
}

pub fn branch_id() -> String {
    env("NEON_BRANCH_ID")
}

pub fn function_host_suffix() -> String {
    let suffix = env("NEON_FUNCTION_HOST_SUFFIX");
    if suffix.is_empty() {
        return String::new();
    }
    if suffix.starts_with('.') { suffix } else { format!(".{suffix}") }
}

pub fn configured() -> bool {
    !branch_id().is_empty() && !function_host_suffix().is_empty()
}

fn require_configured() -> Result<(), String> {
    if configured() {
        Ok(())
    } else {
        Err("Neon Functions are not configured (NEON_BRANCH_ID / NEON_FUNCTION_HOST_SUFFIX missing)"
            .to_string())
    }
}

// shortcut: no HTTP client, add one when function calls are wired.

fn valid_slug(slug: &str) -> bool {
    (1..=20).contains(&slug.len())
        && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn clean_path(path: Option<&str>) -> String {
    match path {
        Some(path) if !path.is_empty() && path != "/" => {
            format!("/{}", path.trim_start_matches('/'))
        }
        _ => "/".to_string(),
    }
}

/// Public invocation URL for a function slug.
pub fn function_url(slug: &str, path: Option<&str>) -> Result<String, String> {
    require_configured()?;
    let clean_slug = slug.trim();
    if !valid_slug(clean_slug) {
        return Err(format!("Invalid function slug: {slug}"));
    }
    let clean_path = clean_path(path);
    Ok(format!(
        "https://{}-{}{}{}",
        branch_id(),
        clean_slug,
        function_host_suffix(),
        clean_path
    ))
}

/// The request `call()` would make: `{ url, method, headers, body? }`.
pub fn build_request(slug: &str, options: &Value) -> Result<Value, String> {
    let path = options.get("path").and_then(Value::as_str);
    let url = function_url(slug, path)?;
    let method = options.get("method").and_then(Value::as_str).unwrap_or("GET");
    let mut headers = match options.get("headers") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let mut request = Map::new();
    request.insert("url".to_string(), json!(url));
    request.insert("method".to_string(), json!(method));
    if let Some(body) = options.get("body") {
        let text = match body {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        if !headers.keys().any(|key| key == "Content-Type") {
            headers.insert("Content-Type".to_string(), json!("application/json"));
        }
        request.insert("body".to_string(), json!(text));
    }
    request.insert("headers".to_string(), Value::Object(headers));
    Ok(Value::Object(request))
}

/// Call a function and return `{ ok, status, body, url }`.
pub fn call(slug: &str, options: &Value) -> Result<Value, String> {
    let request = build_request(slug, options)?;
    let url = request.get("url").and_then(Value::as_str).unwrap_or("");
    Err(format!("Neon Functions call is not available in this host (no HTTP client): {url}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_short_lowercase_alphanumeric() {
        assert!(valid_slug("hello"));
        assert!(valid_slug("a1"));
        assert!(!valid_slug(""));
        assert!(!valid_slug("Hello"));
        assert!(!valid_slug("has-dash"));
        let long = "x".repeat(21);
        assert!(!valid_slug(&long));
    }

    #[test]
    fn paths_are_normalized() {
        assert_eq!(clean_path(None), "/");
        assert_eq!(clean_path(Some("")), "/");
        assert_eq!(clean_path(Some("/")), "/");
        assert_eq!(clean_path(Some("//api/x")), "/api/x");
        assert_eq!(clean_path(Some("api/x")), "/api/x");
    }
}
