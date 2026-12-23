//! Rust port of `stonic_voice/errors.py`.
//
// Error codes, categories, and helpers that mirror the Python module exactly.

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// Python ke jaise error codes (ke baad mein `provider_<code>` ban jata hai).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorCode {
    KeyInvalid,
    KeyMissing,
    RateLimit,
    DailyQuota,
    NoCredit,
    ModelNotFound,
    Signin,
    NoPlan,
    Limit,
    Unavailable,
    Overloaded,
    Network,
    Failed,
    CloudSignin,
    CloudNoPlan,
    CloudLimit,
    CloudVoiceRejected,
    /// Custom/provider-specific codes.
    Other(String),
}

impl ErrorCode {
    pub fn as_str(&self) -> &str {
        match self {
            ErrorCode::KeyInvalid => "key_invalid",
            ErrorCode::KeyMissing => "key_missing",
            ErrorCode::RateLimit => "rate_limit",
            ErrorCode::DailyQuota => "daily_quota",
            ErrorCode::NoCredit => "no_credit",
            ErrorCode::ModelNotFound => "model_not_found",
            ErrorCode::Signin => "signin",
            ErrorCode::NoPlan => "no_plan",
            ErrorCode::Limit => "limit",
            ErrorCode::Unavailable => "unavailable",
            ErrorCode::Overloaded => "overloaded",
            ErrorCode::Network => "network",
            ErrorCode::Failed => "failed",
            ErrorCode::CloudSignin => "cloud_signin",
            ErrorCode::CloudNoPlan => "cloud_no_plan",
            ErrorCode::CloudLimit => "cloud_limit",
            ErrorCode::CloudVoiceRejected => "cloud_voice_rejected",
            ErrorCode::Other(s) => s,
        }
    }
}

/// Python ke jaise TEXT_HINTS mapping (case-insensitive substring match).
static TEXT_HINTS: LazyLock<Vec<(String, Vec<String>)>> = LazyLock::new(|| {
    vec![
        ("limit".to_string(), vec![
            "usage limit reached".to_string(),
            "stonic_rate_limit".to_string(),
            "daily_limit".to_string(),
            "monthly_limit".to_string(),
            "plan_limit".to_string(),
        ]),
        ("no_plan".to_string(), vec![
            "insufficient_balance".to_string(),
            "stonic_billing".to_string(),
            "plan_unavailable".to_string(),
            "subscription_".to_string(),
        ]),
        ("signin".to_string(), vec![
            "invalid_token".to_string(),
            "account_inactive".to_string(),
            "stonic_auth".to_string(),
        ]),
        ("unavailable".to_string(), vec![
            "prepayment credits".to_string(),
            "voice_beta_not_ready".to_string(),
            "upstream_not_configured".to_string(),
            "upstream_unavailable".to_string(),
        ]),
        ("key_invalid".to_string(), vec![
            "api key not valid".to_string(),
            "api_key_invalid".to_string(),
            "invalid x-api-key".to_string(),
            "authentication_error".to_string(),
            "invalid api key".to_string(),
            "incorrect api key".to_string(),
            "invalid_api_key".to_string(),
            "unauthenticated".to_string(),
            "no auth credentials found".to_string(),
            "user not found".to_string(),
        ]),
        ("no_credit".to_string(), vec![
            "credit balance is too low".to_string(),
            "insufficient_quota".to_string(),
            "insufficient credits".to_string(),
            "payment required".to_string(),
            "requires more credits".to_string(),
        ]),
        ("daily_quota".to_string(), vec!["perday".to_string(), "per day".to_string(), "daily limit".to_string()]),
        ("rate_limit".to_string(), vec![
            "resource_exhausted".to_string(),
            "rate_limit".to_string(),
            "rate limit".to_string(),
            "too many requests".to_string(),
            "quota".to_string(),
        ]),
        ("model_not_found".to_string(), vec![
            "not_found_error".to_string(),
            "model_not_found".to_string(),
            "is not found for api version".to_string(),
            "does not exist".to_string(),
            "unknown model".to_string(),
        ]),
        ("overloaded".to_string(), vec!["overloaded".to_string(), "unavailable".to_string(), "internal server error".to_string()]),
        ("network".to_string(), vec![
            "getaddrinfo".to_string(),
            "name resolution".to_string(),
            "connection error".to_string(),
            "connecterror".to_string(),
            "timed out".to_string(),
            "network is unreachable".to_string(),
        ]),
    ]
});

/// Python ke jaise _CATEGORY_SUFFIX mapping.
static CATEGORY_SUFFIX: LazyLock<std::collections::HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    use pipecat::services::llm_service::ErrorCategory; // placeholder
    let mut m = std::collections::HashMap::new();
    // We'll define the mapping inline since we don't have pipecat imported
    m.insert("authentication", "key_invalid");
    m.insert("authorization", "key_invalid");
    m.insert("rate_limit", "rate_limit");
    m.insert("quota", "no_credit");
    m.insert("connectivity", "network");
    m.insert("server", "overloaded");
    m
});

/// ErrorFrame se suffix nikalna (Python _suffix logic ka Rust version).
pub fn suffix_from_text(text: &str, cloud: bool) -> String {
    let lowered = text.to_lowercase();
    for (suffix, hints) in TEXT_HINTS.iter() {
        if cloud && ["limit", "no_plan", "signin", "unavailable"].contains(&suffix.as_str()) {
            continue;
        }
        if hints.iter().any(|hint| lowered.contains(hint)) {
            return suffix.clone();
        }
    }
    // Fallback to category-based mapping
    "failed".to_string()
}

/// Provider-specific code generate karna: `provider_<suffix>`.
pub fn code_for(provider: &str, text: &str, cloud: bool) -> String {
    let suffix = suffix_from_text(text, cloud);
    if suffix == "network" {
        return "network".to_string();
    }
    format!("{}_{}", provider, suffix)
}

/// Python ke jaise is_rate_limited check.
pub fn is_rate_limited(text: &str, cloud: bool) -> bool {
    suffix_from_text(text, cloud) == "rate_limit"
}

/// Python ke jaise is_permanent check.
pub fn is_permanent(text: &str, cloud: bool) -> bool {
    let suffix = suffix_from_text(text, cloud);
    ["key_invalid", "key_missing", "no_credit", "model_not_found", "daily_quota", "signin", "no_plan", "limit"]
        .contains(&suffix.as_str())
}

/// Python ke jaise describe function.
pub fn describe(code: &ErrorCode, text: &str, provider: &str, cloud: bool) -> Value {
    let suffix = suffix_from_text(text, cloud);
    let full_code = if suffix == "network" {
        "network".to_string()
    } else {
        format!("{}_{}", provider, suffix)
    };
    json!({
        "type": "stonic-error",
        "code": full_code,
        "permanent": is_permanent(text, cloud),
        "detail": text,
    })
}

/// Common errors shortcuts.
pub mod shortcuts {
    use super::*;

    pub fn key_invalid() -> Value {
        describe(&ErrorCode::KeyInvalid, "", "gemini", false)
    }

    pub fn key_missing() -> Value {
        describe(&ErrorCode::KeyMissing, "", "gemini", false)
    }

    pub fn rate_limit() -> Value {
        describe(&ErrorCode::RateLimit, "", "gemini", false)
    }

    pub fn no_credit() -> Value {
        describe(&ErrorCode::NoCredit, "", "gemini", false)
    }

    pub fn model_not_found() -> Value {
        describe(&ErrorCode::ModelNotFound, "", "gemini", false)
    }

    pub fn network() -> Value {
        describe(&ErrorCode::Network, "", "gemini", false)
    }

    pub fn unavailable() -> Value {
        describe(&ErrorCode::Unavailable, "", "gemini", false)
    }
}
