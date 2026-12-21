// Port of FONIX-GEN1/Fonix/services/neon/config.js.
//
// Neon service config from the process environment (a root .env is loaded by
// the host, not here). Values are account-wide credentials: never log them.
// Nothing in this module touches the network.

use serde_json::{json, Value};

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_string()
}

fn trim_slash(value: &str) -> String {
    value.trim().trim_end_matches('/').to_string()
}

pub fn database_url() -> String {
    env("DATABASE_URL")
}

/// Direct (non-pooled) URL: migrations, dumps and session state only.
pub fn database_url_unpooled() -> String {
    let unpooled = env("DATABASE_URL_UNPOOLED");
    if unpooled.is_empty() { database_url() } else { unpooled }
}

/// Database name embedded in the connection string, e.g. "neondb".
pub fn database_name() -> String {
    database_name_from_url(&database_url())
}

fn database_name_from_url(url: &str) -> String {
    let url = url.trim();
    // `new URL(url)` throws without a scheme; both cases fall back to neondb.
    let Some(authority) = url.find("://").map(|i| &url[i + 3..]) else {
        return "neondb".to_string();
    };
    let authority = authority.split(['?', '#']).next().unwrap_or(authority);
    let path = authority.find('/').map(|i| &authority[i..]).unwrap_or("/");
    let path = path.split(['?', '#']).next().unwrap_or("");
    let name = path.strip_prefix('/').unwrap_or(path).trim();
    if name.is_empty() { "neondb".to_string() } else { name.to_string() }
}

pub fn branch_id() -> String {
    env("NEON_BRANCH_ID")
}

/// Host suffix for function URLs, e.g. ".compute.c-8.us-east-2.aws.neon.tech".
pub fn function_host_suffix() -> String {
    let suffix = env("NEON_FUNCTION_HOST_SUFFIX");
    if suffix.is_empty() {
        return String::new();
    }
    if suffix.starts_with('.') { suffix } else { format!(".{suffix}") }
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

pub fn realtime_url() -> String {
    trim_slash(&env("NEON_REALTIME_URL"))
}

pub fn realtime_secret() -> String {
    env("NEON_REALTIME_SECRET")
}

pub fn ai_gateway_base_url() -> String {
    trim_slash(&env("NEON_AI_GATEWAY_BASE_URL"))
}

pub fn ai_gateway_token() -> String {
    env("NEON_AI_GATEWAY_TOKEN")
}

pub fn has(service: &str) -> bool {
    match service {
        "postgres" => !database_url().is_empty(),
        "auth" => !auth_base_url().is_empty(),
        "aiGateway" => !ai_gateway_base_url().is_empty() && !ai_gateway_token().is_empty(),
        "functions" => !branch_id().is_empty() && !function_host_suffix().is_empty(),
        "realtime" => !realtime_url().is_empty() && !realtime_secret().is_empty(),
        _ => false,
    }
}

/// Which services are configured. Booleans only: safe to log or send to the UI.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_name_comes_from_the_url_path() {
        assert_eq!(database_name_from_url("postgres://u:p@h:5432/neondb?sslmode=require"), "neondb");
        assert_eq!(database_name_from_url("postgres://h/fonix"), "fonix");
    }

    #[test]
    fn database_name_falls_back_to_neondb() {
        assert_eq!(database_name_from_url(""), "neondb");
        assert_eq!(database_name_from_url("not a url"), "neondb");
        assert_eq!(database_name_from_url("postgres://h:5432"), "neondb");
        assert_eq!(database_name_from_url("postgres://h/"), "neondb");
    }

    #[test]
    fn trailing_slashes_are_trimmed() {
        assert_eq!(trim_slash(" https://example.test/// "), "https://example.test");
        assert_eq!(trim_slash(""), "");
    }
}
