// Port of FONIX-GEN1/Fonix/services/neon/postgres.js.
//
// The connection-string handling is ported (pg's sslmode=require warning is
// fixed by upgrading to verify-full). node-postgres is not available in this
// host, so query(), health() and get_pool() return an honest error instead of
// rows. close() is a no-op: there is no pool to end.

use serde_json::Value;

const NOT_CONFIGURED: &str = "Neon Postgres is not configured (DATABASE_URL missing)";
const DRIVER_UNAVAILABLE: &str =
    "Neon Postgres driver is not available in this host (no node-postgres equivalent)";

fn database_url() -> String {
    std::env::var("DATABASE_URL").unwrap_or_default().trim().to_string()
}

pub fn configured() -> bool {
    !database_url().is_empty()
}

fn normalize_connection_string(url: &str) -> String {
    url.replace("sslmode=require", "sslmode=verify-full")
}

/// Pooled connection string for app traffic.
pub fn connection_string() -> String {
    normalize_connection_string(&database_url())
}

fn require_configured() -> Result<(), String> {
    if configured() { Ok(()) } else { Err(NOT_CONFIGURED.to_string()) }
}

// shortcut: no Postgres driver, add tokio-postgres or sqlx when Neon Postgres is wired.

/// JS returns the shared `pg.Pool`; there is no driver to build one from here.
pub fn get_pool() -> Result<Value, String> {
    require_configured()?;
    Err(DRIVER_UNAVAILABLE.to_string())
}

/// JS runs `pool.query(text, params)` and returns the pg result object.
pub fn query(_text: &str, _params: Option<&Value>) -> Result<Value, String> {
    require_configured()?;
    Err(DRIVER_UNAVAILABLE.to_string())
}

pub fn health() -> Result<Value, String> {
    require_configured()?;
    Err(DRIVER_UNAVAILABLE.to_string())
}

pub fn close() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sslmode_require_is_upgraded() {
        assert_eq!(
            normalize_connection_string("postgres://h/db?sslmode=require"),
            "postgres://h/db?sslmode=verify-full"
        );
        assert_eq!(normalize_connection_string("postgres://h/db"), "postgres://h/db");
    }
}
