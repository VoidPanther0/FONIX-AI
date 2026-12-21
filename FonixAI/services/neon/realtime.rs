// Port of FONIX-GEN1/Fonix/services/neon/realtime.js.
//
// The Neon Realtime SDK is ESM-only and needs a WebSocket: neither exists in
// this host, so seal() and subscribe() report unavailable after the same
// configuration check, and close() is a no-op. Query sealing, subscription
// state and change handlers are not faked.

use serde_json::Value;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_string()
}

pub fn realtime_url() -> String {
    env("NEON_REALTIME_URL").trim_end_matches('/').to_string()
}

pub fn realtime_secret() -> String {
    env("NEON_REALTIME_SECRET")
}

pub fn configured() -> bool {
    !realtime_url().is_empty() && !realtime_secret().is_empty()
}

fn require_configured() -> Result<(), String> {
    if configured() {
        Ok(())
    } else {
        Err("Neon Realtime is not configured (NEON_REALTIME_URL / NEON_REALTIME_SECRET missing)"
            .to_string())
    }
}

const UNAVAILABLE: &str =
    "Neon Realtime is not available in this host (no websocket client / @neon/realtime SDK)";

// shortcut: no websocket or SDK, add them when the Neon relay ships.

/// Seal a read-only query for an untrusted client (renderer/browser).
pub fn seal(_sql: &str, _params: &[Value]) -> Result<Value, String> {
    require_configured()?;
    Err(UNAVAILABLE.to_string())
}

/// Subscribe from trusted main-process code; onChange/onStateChange handlers
/// have no subscription to attach to here.
pub fn subscribe(_sql: &str, _params: &[Value]) -> Result<Value, String> {
    require_configured()?;
    Err(UNAVAILABLE.to_string())
}

pub fn close() {}
