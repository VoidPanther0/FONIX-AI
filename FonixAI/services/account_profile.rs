// Port of FONIX-GEN1/Fonix/services/account-profile.js.
//
// Account identity for the title-bar badge: email, name, avatar. The session is
// an opaque device token, not a JWT, so claims are only read from the token's
// middle part when it happens to be one; no network call happens here.
// The avatar link only passes through when it is `https:`.

use serde_json::{json, Value};

const MAX_URL_LENGTH: usize = 2048;
const MAX_NAME_LENGTH: usize = 80;

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for c in input.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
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

fn decode_claims(jwt: &str) -> Option<Value> {
    let payload = jwt.split('.').nth(1)?;
    if payload.is_empty() {
        return None;
    }
    let bytes = base64url_decode(payload)?;
    let text = String::from_utf8(bytes).ok()?;
    let claims: Value = serde_json::from_str(&text).ok()?;
    claims.is_object().then_some(claims)
}

fn https_url(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    if text.is_empty() || text.len() > MAX_URL_LENGTH {
        return None;
    }
    if !text.to_ascii_lowercase().starts_with("https://") {
        return None;
    }
    // shortcut: no full URL normalization like the WHATWG parser; only
    // https: links without whitespace or control characters get through.
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(text.to_string())
}

fn clean_name(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    let name: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = name.chars().take(MAX_NAME_LENGTH).collect();
    if name.is_empty() { None } else { Some(name) }
}

/// `auth` = the auth store's data (`{ email, token }`).
pub fn profile_from_auth(auth: &Value) -> Value {
    let email = auth.get("email").and_then(Value::as_str).map(str::trim).unwrap_or("");
    if email.is_empty() {
        return Value::Null;
    }

    let claims = auth.get("token").and_then(Value::as_str).and_then(decode_claims);
    let claims = claims.as_ref();

    // A token from another account must not put its face on this email.
    let same_account = match claims.and_then(|c| c.get("email")).and_then(Value::as_str) {
        Some(claim_email) => claim_email.trim().to_lowercase() == email.to_lowercase(),
        None => true,
    };
    let meta = if same_account {
        claims
            .and_then(|c| c.get("user_metadata"))
            .filter(|m| m.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}))
    } else {
        json!({})
    };

    json!({
        "email": email,
        "name": clean_name(meta.get("full_name")).or_else(|| clean_name(meta.get("name"))),
        "avatarUrl": https_url(meta.get("avatar_url")).or_else(|| https_url(meta.get("picture"))),
    })
}
