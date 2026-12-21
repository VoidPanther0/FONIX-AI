// Port of FONIX-GEN1/Fonix/main/ipc/app-handlers.js.
//
// The channels with native equivalents are answered by the host dispatcher in
// FonixAI/main.rs: local auth store, paths, startup flags, vault, info panel
// and the updater fallbacks. Account/licence Worker calls are not ported.
//
// Sign-in: `auth-start-callback-server` builds the PKCE login URL exactly like
// the Electron app (the UI opens it in the browser). `auth-stop-callback-server`
// clears the pending login. The `fonix://auth` deep link that finishes the
// exchange is not received yet: that needs OS protocol registration and
// second-instance forwarding, so no callback event is emitted.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::services::local_api;
use crate::services::machine_id;

const LOGIN_TTL_MS: u64 = 10 * 60 * 1000;

struct PendingLogin {
    verifier: String,
    state: String,
    expires: u64,
}

static PENDING_LOGIN: Mutex<Option<PendingLogin>> = Mutex::new(None);

pub fn handle(channel: &str) -> Option<Value> {
    match channel {
        "auth-start-callback-server" => Some(start_google_login()),
        "auth-stop-callback-server" => Some(stop_callback_server()),
        _ => None,
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// OS randomness is a platform API, not a crate: bcrypt on Windows, /dev/urandom elsewhere.
mod os_random {
    #[cfg(windows)]
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: usize, buffer: *mut u8, length: u32, flags: u32) -> i32;
    }

    #[cfg(windows)]
    pub fn fill(buf: &mut [u8]) -> bool {
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        unsafe {
            BCryptGenRandom(0, buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) == 0
        }
    }

    #[cfg(not(windows))]
    pub fn fill(buf: &mut [u8]) -> bool {
        use std::io::Read;
        match std::fs::File::open("/dev/urandom") {
            Ok(mut file) => file.read_exact(buf).is_ok(),
            Err(_) => false,
        }
    }
}

fn random_bytes(len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; len];
    if os_random::fill(&mut buf) { Some(buf) } else { None }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// base64url without padding, like the JS `b64url`.
fn b64url(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(B64[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(B64[n as usize & 63] as char);
        }
    }
    out.replace('+', "-").replace('/', "_")
}

/// SHA-256 through the existing pure implementation in machine_id.
fn sha256(data: &[u8]) -> Vec<u8> {
    machine_id::sha256_hex(data)
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap_or("0"), 16).unwrap_or(0))
        .collect()
}

/// `auth-start-callback-server`: create the verifier/state, remember them, and
/// return the URL the UI opens. Same shape as the JS: `{ success, loginUrl, port }`.
pub fn start_google_login() -> Value {
    let Some(verifier) = random_bytes(48).map(|bytes| b64url(&bytes)) else {
        return json!({ "success": false, "error": "Could not start sign-in." });
    };
    let challenge = b64url(&sha256(verifier.as_bytes()));
    let Some(state) = random_bytes(24).map(|bytes| b64url(&bytes)) else {
        return json!({ "success": false, "error": "Could not start sign-in." });
    };
    if let Ok(mut pending) = PENDING_LOGIN.lock() {
        *pending = Some(PendingLogin {
            verifier,
            state: state.clone(),
            expires: now_ms().saturating_add(LOGIN_TTL_MS),
        });
    }
    let login_url = format!(
        "{}/api/auth/app/start?challenge={}&state={}",
        local_api::get_api_base(),
        challenge,
        state
    );
    json!({ "success": true, "loginUrl": login_url, "port": 0 })
}

/// `auth-stop-callback-server`: the JS closes the login window; here it just
/// forgets the pending login (one shot).
pub fn stop_callback_server() -> Value {
    if let Ok(mut pending) = PENDING_LOGIN.lock() {
        *pending = None;
    }
    json!({ "success": true })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64url_has_no_padding_or_plus_slash() {
        let text = b64url(&[0xfb, 0xff, 0xbf, 0x00]);
        assert!(!text.contains('='));
        assert!(!text.contains('+'));
        assert!(!text.contains('/'));
    }

    #[test]
    fn sha256_matches_known_vector() {
        let digest = sha256(b"abc");
        assert_eq!(digest.len(), 32);
        assert_eq!(digest[0], 0xba);
        assert_eq!(digest[31], 0x15);
    }

    #[test]
    fn start_returns_pkce_url_and_stop_clears_it() {
        let started = start_google_login();
        assert_eq!(started["success"], true);
        let url = started["loginUrl"].as_str().unwrap_or("");
        assert!(url.contains("/api/auth/app/start?challenge="));
        assert!(url.contains("&state="));
        assert_eq!(started["port"], 0);
        assert_eq!(stop_callback_server()["success"], true);
    }
}
