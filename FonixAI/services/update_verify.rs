// Port of FONIX-GEN1/Fonix/services/update-verify.js.
//
// Verifies the signed update metadata the website Worker returns before an
// update is trusted. The full validation structure is ported, but the Ed25519
// signature check needs a crypto backend that std does not have, so this port
// fails closed: no update is accepted until one is wired.
// Not ported: the actual Ed25519 verification.

use std::fs;
use std::path::Path;

use serde_json::Value;

/// DER prefix around the raw 32-byte Ed25519 key (SPKI).
pub const ED25519_SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for c in input.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Milliseconds since the epoch for `YYYY-MM-DDTHH:MM:SS(.sss)?Z` (or an offset).
fn parse_iso_ms(text: &str) -> Option<i64> {
    let (date, time) = text.split_once('T').or_else(|| text.split_once('t'))?;
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    if d.next().is_some() {
        return None;
    }
    let time = time.trim_end_matches(|c: char| c == 'Z' || c == 'z');
    let (time, offset_minutes) = match time.rfind(|c: char| c == '+' || c == '-') {
        Some(index) => {
            let (t, offset) = time.split_at(index);
            let sign: i64 = if offset.starts_with('-') { -1 } else { 1 };
            let offset = &offset[1..];
            let (hh, mm) = offset.split_once(':').unwrap_or((offset, "0"));
            let hh: i64 = hh.parse().ok()?;
            let mm: i64 = mm.parse().ok()?;
            (t, sign * (hh * 60 + mm))
        }
        None => (time, 0),
    };
    let mut t = time.split(':');
    let hour: i64 = t.next()?.parse().ok()?;
    let minute: i64 = t.next()?.parse().ok()?;
    let seconds = t.next()?.replace(',', ".");
    let (second, millis): (i64, i64) = match seconds.split_once('.') {
        Some((s, fraction)) => {
            let millis: String = fraction.chars().chain("00".chars()).take(3).collect();
            (s.parse().ok()?, millis.parse().ok()?)
        }
        None => (seconds.parse().ok()?, 0),
    };
    let days = days_from_civil(year, month, day);
    let total_seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_minutes * 60;
    Some(total_seconds * 1000 + millis)
}

/// Public key from the environment or a file; `''` when not provisioned.
pub fn read_public_key(env_value: Option<&str>, file_path: Option<&Path>) -> String {
    let from_env = env_value.unwrap_or("").trim();
    if !from_env.is_empty() {
        return from_env.to_string();
    }
    let Some(path) = file_path else {
        return String::new();
    };
    fs::read_to_string(path).map(|text| text.trim().to_string()).unwrap_or_default()
}

/// Same as `read_public_key`, with STONIC_UPDATE_PUBKEY from the process env.
pub fn read_public_key_from_env(file_path: Option<&Path>) -> String {
    let env = std::env::var("STONIC_UPDATE_PUBKEY").ok();
    read_public_key(env.as_deref(), file_path)
}

/// No Ed25519 implementation is available without a crypto backend.
pub fn signature_verification_available() -> bool {
    false
}

fn verify_ed25519(_public_key: &[u8], _message: &[u8], _signature: &[u8]) -> bool {
    // shortcut: std has no Ed25519; upgrade when a crypto backend is added.
    false
}

fn validate_payload(payload_text: &str, expect_platform: Option<&str>, expect_current: Option<&str>, now_ms: i64) -> Option<Value> {
    let payload: Value = serde_json::from_str(payload_text).ok()?;
    let valid_until = payload.get("validUntil").and_then(Value::as_str).and_then(parse_iso_ms)?;
    if valid_until <= now_ms {
        return None;
    }
    if payload.get("kind").and_then(Value::as_str) != Some("exe") {
        return None;
    }
    if let Some(platform) = expect_platform {
        if payload.get("platform").and_then(Value::as_str) != Some(platform) {
            return None;
        }
    }
    if let Some(current) = expect_current {
        if payload.get("current").and_then(Value::as_str) != Some(current) {
            return None;
        }
    }
    Some(payload)
}

/// Verify a signed update payload and return the parsed payload, or `None`.
///
/// `signed` is `{ alg, payload, signature }` and `expect_platform` /
/// `expect_current` are optional checks. Never accepts anything without a
/// working signature check.
pub fn verify_signed_payload(
    public_key_b64: &str,
    signed: Option<&Value>,
    expect_platform: Option<&str>,
    expect_current: Option<&str>,
    now_ms: i64,
) -> Option<Value> {
    if public_key_b64.is_empty() {
        return None;
    }
    let signed = signed?.as_object()?;
    if signed.get("alg").and_then(Value::as_str) != Some("Ed25519") {
        return None;
    }
    let payload_text = signed.get("payload").and_then(Value::as_str)?;
    let signature = signed.get("signature").and_then(Value::as_str)?;
    let key = base64_decode(public_key_b64)?;
    let signature = base64_decode(signature)?;
    if !verify_ed25519(&key, payload_text.as_bytes(), &signature) {
        return None;
    }
    validate_payload(payload_text, expect_platform, expect_current, now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    const ANY_KEY: &str = "a2V5";

    // The "correctly signed payload" cases need Ed25519 signing, which std
    // cannot do; they stay in the JS suite. Everything else is ported here.

    #[test]
    fn no_configured_public_key_means_no_update() {
        let signed = json!({ "alg": "Ed25519", "payload": "{}", "signature": "AAAA" });
        assert_eq!(verify_signed_payload("", Some(&signed), Some("win32"), None, 0), None);
    }

    #[test]
    fn tampered_or_foreign_signatures_are_rejected() {
        let valid = json!({ "kind": "exe", "platform": "win32", "current": "1.0.0", "validUntil": "2999-01-01T00:00:00.000Z", "version": "1.0.1" });
        let text = serde_json::to_string(&valid).unwrap();
        let signed = json!({ "alg": "Ed25519", "keyId": "k1", "payload": text, "signature": "AAAA" });
        assert_eq!(verify_signed_payload(ANY_KEY, Some(&signed), Some("win32"), Some("1.0.0"), 0), None);
        let mut tampered = signed.clone();
        tampered["payload"] = json!(text.replace("1.0.1", "9.9.9"));
        assert_eq!(verify_signed_payload(ANY_KEY, Some(&tampered), Some("win32"), None, 0), None);
    }

    #[test]
    fn non_ed25519_and_malformed_blocks_are_rejected() {
        let signed = json!({ "alg": "Ed25519", "payload": "{}", "signature": "AAAA" });
        assert_eq!(verify_signed_payload(ANY_KEY, Some(&json!({ "alg": "none", "payload": signed["payload"].clone(), "signature": signed["signature"].clone() })), None, None, 0), None);
        assert_eq!(verify_signed_payload(ANY_KEY, Some(&json!({ "alg": "Ed25519", "payload": "{}", "signature": "!!!" })), None, None, 0), None);
        assert_eq!(verify_signed_payload(ANY_KEY, None, None, None, 0), None);
    }

    #[test]
    fn payload_checks_reject_expired_wrong_platform_and_wrong_version() {
        let now = 1_700_000_000_000i64;
        let good = json!({ "kind": "exe", "platform": "win32", "current": "1.0.0", "validUntil": "2026-12-21T10:00:00.000Z", "version": "1.0.1" });
        let text = serde_json::to_string(&good).unwrap();
        // now is before validUntil
        assert!(validate_payload(&text, Some("win32"), Some("1.0.0"), now).is_some());
        assert!(validate_payload(&text, Some("darwin"), None, now).is_none());
        assert!(validate_payload(&text, Some("win32"), Some("0.9.0"), now).is_none());
        let expired = json!({ "kind": "exe", "platform": "win32", "current": "1.0.0", "validUntil": "2023-11-14T00:00:00.000Z", "version": "1.0.1" });
        assert!(validate_payload(&serde_json::to_string(&expired).unwrap(), Some("win32"), None, now).is_none());
        let not_exe = json!({ "kind": "zip", "validUntil": "2026-12-21T10:00:00.000Z" });
        assert!(validate_payload(&serde_json::to_string(&not_exe).unwrap(), None, None, now).is_none());
    }

    #[test]
    fn signature_verification_reports_unavailable() {
        assert!(!signature_verification_available());
    }

    #[test]
    fn read_public_key_prefers_the_environment_then_the_file() {
        let dir = std::env::temp_dir().join(format!("fonix-upd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("update-public-key.txt");
        std::fs::write(&file, "key-from-file\n").unwrap();
        assert_eq!(read_public_key(None, Some(&file)), "key-from-file");
        assert_eq!(read_public_key(Some("env-key"), Some(&file)), "env-key");
        assert_eq!(read_public_key(None, Some(&dir.join("missing.txt"))), "");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
