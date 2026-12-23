// Port of FONIX-GEN1/Fonix/services/weather.js.
//
// MET Norway Locationforecast 2.0 "compact": coordinate cleaning, shaping the
// MET JSON into the short series the renderer reads, `Expires`-based TTL
// clamping, and the per-place cache with failure backoff. The HTTP call is
// injected (`FetchFn`): std has no HTTP client, so the host supplies it.
// Not ported: the in-flight promise dedup (that needs async) and the console
// logging.

use serde_json::{json, Value};

pub const ENDPOINT: &str = "https://api.met.no/weatherapi/locationforecast/2.0/compact";
pub const USER_AGENT: &str = "StonicAI/3 (desktop weather)";
const MIN_TTL_MS: u64 = 10 * 60_000;
const DEFAULT_TTL_MS: u64 = 30 * 60_000;
const MAX_TTL_MS: u64 = 3 * 60 * 60_000;
const FAIL_BACKOFF_MS: u64 = 5 * 60_000;
const BLOCKED_BACKOFF_MS: u64 = 30 * 60_000;
const MAX_POINTS: usize = 36;
const MAX_PLACES: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct Coords {
    pub lat: f64,
    pub lon: f64,
}

fn js_number(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() { 0.0 } else { trimmed.parse().unwrap_or(f64::NAN) }
        }
        Value::Bool(b) => if *b { 1.0 } else { 0.0 },
        Value::Null => 0.0,
        _ => f64::NAN,
    }
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn round2(n: f64) -> f64 {
    js_round(n * 100.0) / 100.0
}

/// JS `String(number)` for the values we produce (2-decimal coordinates).
// shortcut: no exponent formatting; coordinates never need it.
fn js_num_str(n: f64) -> String {
    if n == 0.0 { "0".to_string() } else { format!("{n}") }
}

fn num(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()),
        _ => None,
    }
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

fn parse_iso_ms(text: &str) -> Option<u64> {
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
            (t, sign * (hh.parse::<i64>().ok()? * 60 + mm.parse::<i64>().ok()?))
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
    (total_seconds >= 0).then(|| total_seconds as u64 * 1000 + millis as u64)
}

/// `Mon, 21 Dec 2026 10:00:00 GMT` (the `Expires` header format).
fn parse_http_date(text: &str) -> Option<u64> {
    let mut parts = text.split_whitespace();
    let _weekday = parts.next()?;
    let day: u32 = parts.next()?.trim_end_matches(',').parse().ok()?;
    let month = match parts.next()? {
        "Jan" => 1, "Feb" => 2, "Mar" => 3, "Apr" => 4, "May" => 5, "Jun" => 6,
        "Jul" => 7, "Aug" => 8, "Sep" => 9, "Oct" => 10, "Nov" => 11, "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.next()?.parse().ok()?;
    let mut t = parts.next()?.split(':');
    let hour: i64 = t.next()?.parse().ok()?;
    let minute: i64 = t.next()?.parse().ok()?;
    let second: i64 = t.next()?.parse().ok()?;
    let days = days_from_civil(year, month, day);
    let total = days * 86_400 + hour * 3600 + minute * 60 + second;
    (total >= 0).then(|| total as u64 * 1000)
}

fn parse_date(text: &str) -> Option<u64> {
    parse_iso_ms(text).or_else(|| parse_http_date(text))
}

/// lat/lon within range, rounded to 2 decimals; else `None`.
pub fn clean_coords(lat: &Value, lon: &Value) -> Option<Coords> {
    let la = js_number(lat);
    let lo = js_number(lon);
    if !la.is_finite() || !lo.is_finite() {
        return None;
    }
    if !(-90.0..=90.0).contains(&la) || !(-180.0..=180.0).contains(&lo) {
        return None;
    }
    Some(Coords { lat: round2(la), lon: round2(lo) })
}

/// MET JSON → `{ updatedAt, series: MetPoint[] }`. Junk → `None`.
pub fn shape_forecast(data: &Value) -> Option<Value> {
    let props = data.get("properties")?;
    let list = props.get("timeseries")?.as_array()?;
    let mut series = Vec::new();
    for entry in list {
        if series.len() >= MAX_POINTS {
            break;
        }
        let Some(t) = entry.get("time").and_then(Value::as_str).and_then(parse_iso_ms) else {
            continue;
        };
        let data = entry.get("data");
        let Some(details) = data.and_then(|d| d.get("instant")).and_then(|i| i.get("details")) else {
            continue;
        };
        let Some(temp) = num(details.get("air_temperature")) else {
            continue;
        };
        let next_1 = data.and_then(|d| d.get("next_1_hours"));
        let next_6 = data.and_then(|d| d.get("next_6_hours"));
        let sym = next_1
            .and_then(|n| n.get("summary"))
            .and_then(|s| s.get("symbol_code"))
            .and_then(Value::as_str)
            .or_else(|| {
                next_6
                    .and_then(|n| n.get("summary"))
                    .and_then(|s| s.get("symbol_code"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("");
        series.push(json!({
            "t": t,
            "temp": temp,
            "rh": num(details.get("relative_humidity")),
            "wind": num(details.get("wind_speed")),
            "dir": num(details.get("wind_from_direction")),
            "cloud": num(details.get("cloud_area_fraction")),
            "sym": sym.chars().take(40).collect::<String>(),
            "p1": next_1.and_then(|n| n.get("details")).and_then(|d| num(d.get("precipitation_amount"))),
            "p6": next_6.and_then(|n| n.get("details")).and_then(|d| num(d.get("precipitation_amount"))),
        }));
    }
    if series.is_empty() {
        return None;
    }
    let updated_at = props
        .get("meta")
        .and_then(|m| m.get("updated_at"))
        .and_then(Value::as_str)
        .and_then(parse_iso_ms);
    Some(json!({ "updatedAt": updated_at, "series": series }))
}

/// Cache lifetime from the `Expires` header, clamped.
pub fn ttl_from(expires_header: Option<&str>, now_ms: u64) -> u64 {
    let Some(at) = expires_header.and_then(parse_date) else {
        return DEFAULT_TTL_MS;
    };
    at.saturating_sub(now_ms).clamp(MIN_TTL_MS, MAX_TTL_MS)
}

// ── Injected HTTP ────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct FetchResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl FetchResponse {
    pub fn new(status: u16, body: impl Into<String>) -> Self {
        Self { status, headers: Vec::new(), body: body.into() }
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    Timeout,
    Network(String),
}

pub type FetchFn = Box<dyn Fn(&str, &[(&str, &str)]) -> Result<FetchResponse, FetchError> + Send + Sync>;
pub type ClockFn = Box<dyn Fn() -> u64 + Send + Sync>;

#[derive(Debug, Clone, Default)]
struct CacheEntry {
    data: Option<Value>,
    fetched_at: u64,
    expires: u64,
    last_modified: String,
    retry_at: u64,
}

fn answer(entry: &CacheEntry, extra: Value) -> Value {
    let data = entry.data.as_ref();
    let mut out = json!({
        "ok": true,
        "updatedAt": data.and_then(|d| d.get("updatedAt")).cloned().unwrap_or(Value::Null),
        "fetchedAt": entry.fetched_at,
        "expires": entry.expires,
        "series": data.and_then(|d| d.get("series")).cloned().unwrap_or(Value::Null),
    });
    if let (Value::Object(out), Value::Object(extra)) = (&mut out, extra) {
        for (key, value) in extra {
            out.insert(key, value);
        }
    }
    out
}

pub struct Weather {
    fetch_impl: FetchFn,
    now: ClockFn,
    /// Insertion-ordered like the JS Map; the oldest place is dropped first.
    cache: Vec<(String, CacheEntry)>,
}

pub fn create_weather(fetch_impl: FetchFn) -> Weather {
    Weather {
        fetch_impl,
        now: Box::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        }),
        cache: Vec::new(),
    }
}

impl Weather {
    pub fn new(fetch_impl: FetchFn) -> Self {
        create_weather(fetch_impl)
    }

    pub fn with_clock(fetch_impl: FetchFn, now: ClockFn) -> Self {
        Self { fetch_impl, now, cache: Vec::new() }
    }

    fn now_ms(&self) -> u64 {
        (self.now)()
    }

    fn cached(&self, key: &str) -> Option<CacheEntry> {
        self.cache.iter().find(|(k, _)| k.as_str() == key).map(|(_, entry)| entry.clone())
    }

    fn remember(&mut self, key: &str, entry: CacheEntry) {
        self.cache.retain(|(k, _)| k.as_str() != key);
        self.cache.push((key.to_string(), entry));
        while self.cache.len() > MAX_PLACES {
            self.cache.remove(0);
        }
    }

    /// `{ ok, updatedAt, fetchedAt, expires, series, ... }` or an error object.
    pub fn get(&mut self, lat: &Value, lon: &Value) -> Value {
        let Some(coords) = clean_coords(lat, lon) else {
            return json!({ "ok": false, "error": "bad_coords" });
        };
        let key = format!("{},{}", js_num_str(coords.lat), js_num_str(coords.lon));
        let prev = self.cached(&key);
        let at = self.now_ms();
        if let Some(prev) = &prev {
            if prev.data.is_some() && prev.expires > at {
                return answer(prev, json!({ "cached": true }));
            }
            if prev.retry_at > at {
                return if prev.data.is_some() {
                    answer(prev, json!({ "stale": true }))
                } else {
                    json!({ "ok": false, "error": "retry_later", "retryAt": prev.retry_at })
                };
            }
        }
        self.fetch_fresh(&key, &coords, prev)
    }

    fn fetch_fresh(&mut self, key: &str, coords: &Coords, prev: Option<CacheEntry>) -> Value {
        let at = self.now_ms();
        let mut headers: Vec<(&str, &str)> = vec![("User-Agent", USER_AGENT), ("Accept", "application/json")];
        let last_modified = prev.as_ref().map(|p| p.last_modified.clone()).unwrap_or_default();
        if !last_modified.is_empty() {
            headers.push(("If-Modified-Since", last_modified.as_str()));
        }
        let url = format!("{}?lat={}&lon={}", ENDPOINT, js_num_str(coords.lat), js_num_str(coords.lon));
        let res = match (self.fetch_impl)(&url, &headers) {
            Ok(res) => res,
            Err(err) => {
                let reason = if err == FetchError::Timeout { "timeout" } else { "network" };
                return self.fail(key, prev, at, FAIL_BACKOFF_MS, reason);
            }
        };
        if res.status == 304 {
            if let Some(prev_entry) = prev.clone() {
                if prev_entry.data.is_some() {
                    let entry = CacheEntry {
                        expires: at + ttl_from(res.header("expires"), at),
                        retry_at: 0,
                        ..prev_entry
                    };
                    self.remember(key, entry.clone());
                    return answer(&entry, json!({ "cached": false }));
                }
            }
        }
        if res.status == 403 || res.status == 429 {
            return self.fail(key, prev, at, BLOCKED_BACKOFF_MS, &format!("http_{}", res.status));
        }
        if !(200..300).contains(&res.status) {
            return self.fail(key, prev, at, FAIL_BACKOFF_MS, &format!("http_{}", res.status));
        }
        let data = serde_json::from_str::<Value>(&res.body)
            .ok()
            .and_then(|value| shape_forecast(&value));
        let Some(data) = data else {
            return self.fail(key, prev, at, FAIL_BACKOFF_MS, "bad_data");
        };
        let entry = CacheEntry {
            data: Some(data),
            fetched_at: at,
            expires: at + ttl_from(res.header("expires"), at),
            last_modified: res.header("last-modified").unwrap_or("").to_string(),
            retry_at: 0,
        };
        self.remember(key, entry.clone());
        answer(&entry, json!({ "cached": false }))
    }

    /// Failure: stale data if there is any, else the error; retry later.
    fn fail(&mut self, key: &str, prev: Option<CacheEntry>, at: u64, backoff: u64, reason: &str) -> Value {
        if let Some(prev) = prev {
            if prev.data.is_some() {
                let entry = CacheEntry { retry_at: at + backoff, ..prev };
                self.remember(key, entry.clone());
                return answer(&entry, json!({ "stale": true, "error": reason }));
            }
        }
        self.remember(
            key,
            CacheEntry { data: None, fetched_at: 0, expires: 0, last_modified: String::new(), retry_at: at + backoff },
        );
        json!({ "ok": false, "error": reason, "retryAt": at + backoff })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coords_are_range_checked_and_rounded() {
        assert_eq!(clean_coords(&json!(52.5206), &json!(13.4049)), Some(Coords { lat: 52.52, lon: 13.4 }));
        assert_eq!(clean_coords(&json!("52.5"), &json!(13)), Some(Coords { lat: 52.5, lon: 13.0 }));
        assert_eq!(clean_coords(&json!(91), &json!(0)), None);
        assert_eq!(clean_coords(&json!("x"), &json!(0)), None);
    }

    #[test]
    fn forecast_is_shaped_and_junk_is_dropped() {
        let met = json!({
            "properties": {
                "meta": { "updated_at": "2026-12-21T09:00:00Z" },
                "timeseries": [
                    { "time": "2026-12-21T10:00:00Z", "data": { "instant": { "details": { "air_temperature": 4.5, "wind_speed": 2.0 } }, "next_1_hours": { "summary": { "symbol_code": "cloudy" }, "details": { "precipitation_amount": 0.2 } } } },
                    { "time": "not-a-date", "data": { "instant": { "details": { "air_temperature": 1 } } } },
                    { "time": "2026-12-21T11:00:00Z", "data": { "instant": { "details": {} } } }
                ]
            }
        });
        let shaped = shape_forecast(&met).unwrap();
        assert_eq!(shaped["series"].as_array().unwrap().len(), 1);
        assert_eq!(shaped["series"][0]["temp"], json!(4.5));
        assert_eq!(shaped["series"][0]["sym"], json!("cloudy"));
        assert_eq!(shaped["series"][0]["rh"], Value::Null);
        assert_eq!(shape_forecast(&json!({})), None);
    }

    #[test]
    fn expiring_cache_answers_from_memory_then_backs_off() {
        let calls = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let counter = calls.clone();
        let fetch: FetchFn = Box::new(move |_url, _headers| {
            counter.set(counter.get() + 1);
            Err(FetchError::Network("offline".to_string()))
        });
        let clock = std::rc::Rc::new(std::cell::Cell::new(1_000u64));
        let handle = clock.clone();
        let mut weather = Weather::with_clock(fetch, Box::new(move || handle.get()));

        let first = weather.get(&json!(52.52), &json!(13.4));
        assert_eq!(first["ok"], json!(false));
        assert_eq!(first["error"], json!("network"));
        let retry_at = first["retryAt"].as_u64().unwrap();
        assert_eq!(retry_at, 1_000 + FAIL_BACKOFF_MS);

        // Inside the backoff window: no second fetch.
        let second = weather.get(&json!(52.52), &json!(13.4));
        assert_eq!(second["error"], json!("retry_later"));
        assert_eq!(calls.get(), 1);
        assert_eq!(weather.cache.len(), 1);
    }

    #[test]
    fn http_date_expiry_is_clamped() {
        let now = parse_http_date("Mon, 21 Dec 2026 10:00:00 GMT").unwrap();
        assert_eq!(ttl_from(Some("Mon, 21 Dec 2026 10:10:00 GMT"), now), MIN_TTL_MS);
        assert_eq!(ttl_from(Some("Mon, 21 Dec 2026 14:00:00 GMT"), now), MAX_TTL_MS);
        assert_eq!(ttl_from(None, now), DEFAULT_TTL_MS);
    }
}
