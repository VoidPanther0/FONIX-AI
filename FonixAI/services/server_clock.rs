// Port of FONIX-GEN1/Fonix/services/server-clock.js.
//
// Token expiry is judged on the server's clock, not the PC's: the offset is
// learned from a fresh token's `iat` and from the HTTP `Date` header, and it
// lives in memory only. Signature and expiry are still enforced server-side;
// this is only a comfort check for deciding when to refresh a token.

use serde_json::Value;

/// Refresh a token this long before it expires.
pub const DEFAULT_REFRESH_SKEW_MS: f64 = 10.0 * 60.0 * 1000.0;

/// Offset big enough to tell the user their clock looks wrong (UI only).
pub const NOTABLE_OFFSET_MS: f64 = 10.0 * 60.0 * 1000.0;

fn system_now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for c in input.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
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

/// JWT claims, or None. The signature is not checked here: that is the
/// server's job.
pub fn read_jwt_claims(jwt: &str) -> Option<Value> {
    let payload = jwt.split('.').nth(1)?;
    if payload.is_empty() {
        return None;
    }
    let bytes = base64url_decode(payload)?;
    let text = String::from_utf8(bytes).ok()?;
    let claims: Value = serde_json::from_str(&text).ok()?;
    claims.is_object().then_some(claims)
}

/// `exp` in milliseconds (server clock), or None.
pub fn token_expiry_ms(jwt: &str) -> Option<f64> {
    let claims = read_jwt_claims(jwt)?;
    claims.get("exp")?.as_f64().map(|exp| exp * 1000.0)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn month_from_name(name: &str) -> Option<i64> {
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let lower = name.trim_end_matches('.').to_ascii_lowercase();
    months.iter().position(|m| *m == lower).map(|i| i as i64 + 1)
}

/// Seconds east of UTC for "GMT", "UTC", "Z", "+0530" or "+05:30".
fn parse_zone(token: &str) -> Option<i64> {
    let token = token.trim();
    if token.eq_ignore_ascii_case("gmt") || token.eq_ignore_ascii_case("utc") || token == "Z" {
        return Some(0);
    }
    let (sign, rest) = match token.as_bytes().first().copied()? {
        b'+' => (1i64, &token[1..]),
        b'-' => (-1i64, &token[1..]),
        _ => return None,
    };
    let digits: String = rest.chars().filter(|c| c.is_ascii_digit()).collect();
    let (hours, minutes) = match digits.len() {
        4 => (digits[..2].parse::<i64>().ok()?, digits[2..].parse::<i64>().ok()?),
        2 => (digits.parse::<i64>().ok()?, 0),
        _ => return None,
    };
    Some(sign * (hours * 3600 + minutes * 60))
}

fn parse_hms(time: &str) -> Option<(i64, i64, i64)> {
    let mut parts = time.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let s: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(0..24).contains(&h) || !(0..60).contains(&m) || !(0..=60).contains(&s)
    {
        return None;
    }
    Some((h, m, s))
}

fn parse_rfc1123(value: &str) -> Option<i64> {
    let mut parts: Vec<&str> = value.split_whitespace().collect();
    if parts.first()?.parse::<i64>().is_err() {
        parts.remove(0); // weekday ("Sun,")
    }
    if parts.len() < 4 {
        return None;
    }
    let day: i64 = parts[0].parse().ok()?;
    let month = month_from_name(parts[1])?;
    let year: i64 = parts[2].parse().ok()?;
    let (h, m, s) = parse_hms(parts[3])?;
    let zone = match parts.get(4) {
        Some(zone) => parse_zone(zone)?,
        None => 0,
    };
    if !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some((days * 86_400 + h * 3600 + m * 60 + s - zone) * 1000)
}

fn parse_iso8601(value: &str) -> Option<i64> {
    let (date, rest) = value.split_once('T')?;
    let mut dp = date.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: i64 = dp.next()?.parse().ok()?;
    let day: i64 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (time, zone_seconds) = match rest.strip_suffix(['Z', 'z']) {
        Some(time) => (time, 0),
        None => {
            // A zone is required: no-zone values are local time in JS and
            // parsing them as UTC would learn a wrong offset.
            let pos = rest.rfind(['+', '-'])?;
            let (time, zone) = rest.split_at(pos);
            (time, parse_zone(zone)?)
        }
    };
    let mut tp = time.split(':');
    let h: i64 = tp.next()?.parse().ok()?;
    let m: i64 = tp.next()?.parse().ok()?;
    let seconds = tp.next()?;
    if tp.next().is_some() || !(0..24).contains(&h) || !(0..60).contains(&m) {
        return None;
    }
    let (s, millis) = match seconds.split_once('.') {
        Some((s, fraction)) => {
            let s: i64 = s.parse().ok()?;
            let fraction: String = fraction.chars().take(3).collect();
            let padded = format!("{fraction:0<3}");
            (s, padded.parse::<i64>().ok()?)
        }
        None => (seconds.parse().ok()?, 0),
    };
    if !(0..=60).contains(&s) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400_000 + (h * 3600 + m * 60 + s - zone_seconds) * 1000 + millis)
}

/// RFC 1123 Date header (and an ISO 8601 subset), in milliseconds.
// shortcut: other Date.parse formats (RFC 850, asctime) are not parsed.
fn parse_http_date(value: &str) -> Option<i64> {
    if value.trim().is_empty() {
        return None;
    }
    parse_rfc1123(value).or_else(|| parse_iso8601(value))
}

pub struct ServerClock {
    local_now: Box<dyn Fn() -> f64>,
    offset_ms: f64,
    has_sample: bool,
}

impl ServerClock {
    pub fn new() -> Self {
        Self::with_local_now(system_now_ms)
    }

    /// `local_now` is injectable so tests can use a fake clock.
    pub fn with_local_now<F: Fn() -> f64 + 'static>(local_now: F) -> Self {
        Self { local_now: Box::new(local_now), offset_ms: 0.0, has_sample: false }
    }

    fn note(&mut self, server_ms: f64) -> bool {
        if !server_ms.is_finite() || server_ms <= 0.0 {
            return false;
        }
        self.offset_ms = (server_ms - (self.local_now)()).round();
        self.has_sample = true;
        true
    }

    /// Server time now (ms).
    pub fn now(&self) -> f64 {
        (self.local_now)() + self.offset_ms
    }

    /// Server − PC (ms). Positive = the PC clock is behind.
    pub fn offset_ms(&self) -> f64 {
        self.offset_ms
    }

    pub fn has_sample(&self) -> bool {
        self.has_sample
    }

    /// Is the offset big enough to tell the user? (UI only)
    pub fn is_offset_notable(&self) -> bool {
        self.has_sample && self.offset_ms.abs() >= NOTABLE_OFFSET_MS
    }

    /// Learn from a response `Date` header (RFC 1123, second precision). The
    /// header is the start of that second, hence the +500ms midpoint guess.
    pub fn note_date_header(&mut self, value: &str) -> bool {
        match parse_http_date(value) {
            Some(ms) => self.note(ms as f64 + 500.0),
            None => false,
        }
    }

    /// Learn from a token that just came from the server (PKCE exchange or
    /// refresh). Never pass an old token read from disk: its `iat` is old.
    pub fn note_fresh_token(&mut self, jwt: &str) -> bool {
        let Some(claims) = read_jwt_claims(jwt) else { return false };
        let Some(iat) = claims.get("iat").and_then(Value::as_f64) else { return false };
        self.note(iat * 1000.0 + 500.0)
    }

    /// Is the token still usable on the server clock, `skew_ms` before expiry?
    pub fn is_token_usable(&self, jwt: &str, skew_ms: f64) -> bool {
        match token_expiry_ms(jwt) {
            Some(expires_at) => expires_at - skew_ms > self.now(),
            None => false,
        }
    }
}

impl Default for ServerClock {
    fn default() -> Self {
        Self::new()
    }
}

/// createServerClock(): the real clock; ServerClock::with_local_now is the
/// injectable variant used by tests.
pub fn create_server_clock() -> ServerClock {
    ServerClock::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn base64url(data: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = *chunk.get(1).unwrap_or(&0) as u32;
            let b2 = *chunk.get(2).unwrap_or(&0) as u32;
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(ALPHABET[(n >> 18) as usize & 63] as char);
            out.push(ALPHABET[(n >> 12) as usize & 63] as char);
            if chunk.len() > 1 {
                out.push(ALPHABET[(n >> 6) as usize & 63] as char);
            }
            if chunk.len() > 2 {
                out.push(ALPHABET[n as usize & 63] as char);
            }
        }
        out
    }

    fn jwt(claims: &Value) -> String {
        format!(
            "{}.{}.sig",
            base64url(b"{\"alg\":\"EdDSA\"}"),
            base64url(claims.to_string().as_bytes())
        )
    }

    #[test]
    fn claims_and_expiry_are_read_from_the_payload() {
        let token = jwt(&serde_json::json!({ "exp": 2000, "iat": 1000 }));
        assert_eq!(read_jwt_claims(&token).unwrap()["iat"], 1000);
        assert_eq!(token_expiry_ms(&token), Some(2_000_000.0));
    }

    #[test]
    fn broken_tokens_have_no_claims() {
        assert!(read_jwt_claims("").is_none());
        assert!(read_jwt_claims("not.a.jwt").is_none());
        assert_eq!(token_expiry_ms("a.b.c"), None);
    }

    #[test]
    fn clock_learns_the_offset_and_keeps_it_in_memory() {
        let local = Rc::new(Cell::new(1_000_000.0));
        let handle = local.clone();
        let mut clock = ServerClock::with_local_now(move || handle.get());
        assert!(!clock.has_sample());
        assert_eq!(clock.now(), 1_000_000.0);

        // 1000 seconds after the epoch, +500ms midpoint.
        assert!(clock.note_date_header("Thu, 01 Jan 1970 00:16:40 GMT"));
        assert!(clock.has_sample());
        assert_eq!(clock.offset_ms(), 500.0);
        assert_eq!(clock.now(), 1_000_500.0);

        local.set(2_000_000.0);
        assert_eq!(clock.now(), 2_000_500.0);
        assert!(!clock.is_offset_notable());
    }

    #[test]
    fn bad_offsets_are_ignored() {
        let mut clock = ServerClock::with_local_now(|| 1000.0);
        assert!(!clock.note_date_header("not a date"));
        assert!(!clock.note_date_header(""));
        assert!(!clock.has_sample());
        assert!(!clock.note_fresh_token("a.b.c"));
        assert!(!clock.has_sample());
    }

    #[test]
    fn fresh_token_iat_is_learned() {
        let mut clock = ServerClock::with_local_now(|| 1_000_000.0);
        let token = jwt(&serde_json::json!({ "iat": 900 }));
        assert!(clock.note_fresh_token(&token));
        // 900s server time + 500ms midpoint - 1000s local.
        assert_eq!(clock.offset_ms(), -99_500.0);
    }

    #[test]
    fn token_usability_uses_the_server_clock() {
        let clock = ServerClock::with_local_now(|| 1_000_000.0);
        let token = jwt(&serde_json::json!({ "exp": 2000 }));
        assert!(clock.is_token_usable(&token, 600_000.0));
        assert!(!clock.is_token_usable(&token, 1_500_000.0));
        assert!(!clock.is_token_usable("nope", 0.0));
    }

    #[test]
    fn dates_round_trip_through_the_civil_calendar() {
        for (y, m, d) in [(1970, 1, 1), (2026, 12, 21), (2000, 2, 29), (1969, 12, 31)] {
            assert_eq!(civil_from_days(days_from_civil(y, m, d)), (y, m, d));
        }
    }

    #[test]
    fn iso_dates_parse_with_a_zone() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_iso8601("1970-01-01T00:00:00.500Z"), Some(500));
        assert_eq!(parse_iso8601("1970-01-01T00:00:00"), None);
    }
}
