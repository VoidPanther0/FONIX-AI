// Port of FONIX-GEN1/Fonix/services/neon/index.js.
//
// Service facade at the environment level: status() reports what the env
// configures, and selfTest() marks configured checks unavailable (no Neon
// driver, HTTP client or websocket here). The per-service modules are separate.

use serde_json::{json, Map, Value};

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_string()
}

fn trim_slash(value: &str) -> String {
    value.trim_end_matches('/').to_string()
}

fn database_name() -> String {
    let url = env("DATABASE_URL");
    let Some(authority) = url.find("://").map(|i| &url[i + 3..]) else {
        return "neondb".to_string();
    };
    let authority = authority.split(['?', '#']).next().unwrap_or(authority);
    let path = authority.find('/').map(|i| &authority[i..]).unwrap_or("/");
    let name = path.split(['?', '#']).next().unwrap_or("").strip_prefix('/').unwrap_or("").trim();
    if name.is_empty() { "neondb".to_string() } else { name.to_string() }
}

pub fn has(service: &str) -> bool {
    // shortcut: these checks mirror neon/config.rs so this file compiles alone;
    // call config::has when the neon modules are wired together.
    match service {
        "postgres" => !env("DATABASE_URL").is_empty(),
        "auth" => !trim_slash(&env("NEON_AUTH_BASE_URL")).is_empty(),
        "aiGateway" => {
            !trim_slash(&env("NEON_AI_GATEWAY_BASE_URL")).is_empty()
                && !env("NEON_AI_GATEWAY_TOKEN").is_empty()
        }
        "functions" => {
            !env("NEON_BRANCH_ID").is_empty() && !env("NEON_FUNCTION_HOST_SUFFIX").is_empty()
        }
        "realtime" => {
            !trim_slash(&env("NEON_REALTIME_URL")).is_empty()
                && !env("NEON_REALTIME_SECRET").is_empty()
        }
        _ => false,
    }
}

pub fn status() -> Value {
    let branch = env("NEON_BRANCH");
    let branch = if branch.is_empty() { Value::Null } else { json!(branch) };
    json!({
        "postgres": has("postgres"),
        "auth": has("auth"),
        "aiGateway": has("aiGateway"),
        "functions": has("functions"),
        "realtime": has("realtime"),
        "branch": branch,
        "database": database_name(),
    })
}

pub fn error_message(message: &str) -> String {
    let text = if message.is_empty() { "unknown error" } else { message };
    text.chars().take(400).collect()
}

/// Exercise every configured service end to end. No check can run here, so a
/// configured service is `{ ok: false, ms: 0, error }` and an unconfigured one
/// is `{ ok: false, skipped: true, error }`, like the JS results on failure.
pub fn self_test(only: Option<&[&str]>) -> Value {
    let checks = ["postgres", "auth", "aiGateway", "functions", "realtime"];
    let mut results = Map::new();
    for name in checks {
        if let Some(only) = only {
            if !only.contains(&name) {
                continue;
            }
        }
        let result = if has(name) {
            json!({
                "ok": false,
                "ms": 0,
                "error": format!("{name} self-test is not available in this host"),
            })
        } else {
            json!({ "ok": false, "skipped": true, "error": format!("{name} is not configured") })
        };
        results.insert(name.to_string(), result);
    }
    Value::Object(results)
}

pub fn shutdown() {}
