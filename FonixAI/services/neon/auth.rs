// Port of FONIX-GEN1/Fonix/services/neon/auth.js.
//
// The Auth URL config is ported from the environment. Network calls (health
// probe, JWKS fetch, JWT verification with jose, session lookup) are not:
// this host has no HTTP client or JWT verifier, so they report unavailable.
// summarize_jwks() keeps the JWKS shape logic and can run on fetched data.

use serde_json::{json, Value};

const NOT_CONFIGURED: &str = "Neon Auth is not configured (NEON_AUTH_BASE_URL missing)";
const UNAVAILABLE: &str =
    "Neon Auth network calls are not available in this host (no HTTP client / JWT verifier)";

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_string()
}

fn trim_slash(value: &str) -> String {
    value.trim().trim_end_matches('/').to_string()
}

pub fn auth_base_url() -> String {
    trim_slash(&env("NEON_AUTH_BASE_URL"))
}

pub fn auth_jwks_url() -> String {
    let explicit = trim_slash(&env("NEON_AUTH_JWKS_URL"));
    if !explicit.is_empty() {
        return explicit;
    }
    let base = auth_base_url();
    if base.is_empty() { String::new() } else { format!("{base}/.well-known/jwks.json") }
}

pub fn configured() -> bool {
    !auth_base_url().is_empty()
}

pub fn auth_config() -> Value {
    json!({
        "configured": configured(),
        "baseUrl": auth_base_url(),
        "jwksUrl": auth_jwks_url(),
    })
}

/// JS exports this under both `authConfig` and `config`.
pub fn config() -> Value {
    auth_config()
}

fn require_configured() -> Result<(), String> {
    if configured() { Ok(()) } else { Err(NOT_CONFIGURED.to_string()) }
}

// shortcut: no HTTP client or JWT verifier, add them when Neon Auth is wired.

/// Health probe: Better Auth's /ok endpoint plus the public JWKS.
pub fn ping() -> Result<Value, String> {
    require_configured()?;
    Err(UNAVAILABLE.to_string())
}

/// `{ keys: <count>, algorithms: [<unique alg>] }` for a JWKS document.
pub fn summarize_jwks(data: &Value) -> Value {
    let keys = data.get("keys").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut algorithms: Vec<String> = Vec::new();
    for key in &keys {
        let Some(alg) = key.get("alg").and_then(Value::as_str) else { continue };
        if alg.is_empty() || algorithms.iter().any(|known| known == alg) {
            continue;
        }
        algorithms.push(alg.to_string());
    }
    json!({ "keys": keys.len(), "algorithms": algorithms })
}

pub fn fetch_jwks() -> Result<Value, String> {
    require_configured()?;
    Err(UNAVAILABLE.to_string())
}

/// Verify a Better Auth JWT (EdDSA) against the branch JWKS and return claims.
pub fn verify_token(token: &str) -> Result<Value, String> {
    require_configured()?;
    if token.is_empty() {
        return Err("verifyToken needs a JWT string".to_string());
    }
    Err(UNAVAILABLE.to_string())
}

/// Current session for a bearer token (null when signed out).
pub fn get_session(token: Option<&str>) -> Result<Value, String> {
    require_configured()?;
    match token {
        Some(token) if !token.is_empty() => Err(UNAVAILABLE.to_string()),
        _ => Ok(Value::Null),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwks_summary_counts_keys_and_unique_algorithms() {
        let data = json!({
            "keys": [
                { "kty": "OKP", "alg": "EdDSA" },
                { "kty": "OKP", "alg": "EdDSA" },
                { "kty": "RSA", "alg": "RS256" },
                { "kty": "oct" }
            ]
        });
        assert_eq!(summarize_jwks(&data), json!({ "keys": 4, "algorithms": ["EdDSA", "RS256"] }));
    }

    #[test]
    fn jwks_summary_of_nothing() {
        assert_eq!(summarize_jwks(&Value::Null), json!({ "keys": 0, "algorithms": [] }));
    }

    #[test]
    fn trailing_slashes_are_trimmed() {
        assert_eq!(trim_slash("https://auth.test///"), "https://auth.test");
    }
}
