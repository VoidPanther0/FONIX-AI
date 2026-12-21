// Port of FONIX-GEN1/Fonix/services/local-api.js.
//
// Local HTTP endpoints as a request -> response handler: balance, cloud proxy,
// feedback, payment config, interview, health, website redirects. The Worker is
// unreachable (no HTTP client), so cloud answers fail closed.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

// ONE place for the website Worker's address.
pub const DEFAULT_API_BASE: &str = "https://fonix-ai-webside.sachin-sapkota-dev.workers.dev";

fn api_base_from(raw: Option<&str>) -> String {
    let raw = raw
        .unwrap_or(DEFAULT_API_BASE)
        .trim()
        .trim_end_matches('/')
        .to_string();
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("https://") || is_local_http(&lower) {
        raw
    } else {
        DEFAULT_API_BASE.to_string()
    }
}

/// /^http:\/\/(localhost|127\.0\.0\.1)(:|\/|$)/i
fn is_local_http(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("http://") else { return false };
    let after = if let Some(after) = rest.strip_prefix("localhost") {
        after
    } else if let Some(after) = rest.strip_prefix("127.0.0.1") {
        after
    } else {
        return false;
    };
    after.is_empty() || after.starts_with(':') || after.starts_with('/')
}

pub fn get_api_base() -> String {
    api_base_from(std::env::var("STONIC_API_BASE").ok().as_deref())
}

pub struct ApiResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl ApiResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn json_response(status: u16, value: &Value, extra: &[(String, String)]) -> ApiResponse {
    let body = value.to_string();
    let mut headers: Vec<(String, String)> = vec![
        ("Content-Type".to_string(), "application/json; charset=utf-8".to_string()),
        ("Cache-Control".to_string(), "no-store".to_string()),
        ("Content-Length".to_string(), body.len().to_string()),
    ];
    for (name, value) in extra {
        if let Some(existing) = headers
            .iter_mut()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
        {
            existing.1 = value.clone();
        } else {
            headers.push((name.clone(), value.clone()));
        }
    }
    ApiResponse { status, headers, body }
}

fn no_cloud(status: u16, code: &str, message: &str) -> ApiResponse {
    json_response(
        status,
        &json!({ "error": { "message": message, "code": code }, "success": false }),
        &[],
    )
}

fn ok_field(value: &Value) -> bool {
    value.get("ok").and_then(Value::as_bool).unwrap_or(false)
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn request_header<'a>(headers: &'a Value, name: &str) -> Option<&'a str> {
    headers
        .as_object()?
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| value.as_str())
}

/// /^Bearer\s+(\S+)$/i
fn parse_bearer(value: &str) -> Option<String> {
    let scheme_end = value.find(char::is_whitespace)?;
    if !value[..scheme_end].eq_ignore_ascii_case("bearer") {
        return None;
    }
    let rest = value[scheme_end..].trim_start();
    if rest.is_empty() || rest.chars().any(char::is_whitespace) {
        return None;
    }
    Some(rest.to_string())
}

/// Access token the app saved after sign-in. The real session file is
/// DPAPI-wrapped by key-store; this reader only understands plain JSON, so an
/// encrypted file reads as signed out.
// shortcut: no DPAPI here, pass the token in or wire key_store for the real file
fn read_stored_token(dir: &Path) -> String {
    for name in ["fonix-session.json", "supabase-session.json"] {
        let Ok(text) = fs::read_to_string(dir.join(name)) else { continue };
        let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
        if value.get("enc").is_some() {
            continue;
        }
        if let Some(token) = value.get("access_token").and_then(Value::as_str) {
            return token.to_string();
        }
    }
    String::new()
}

/// Call the Worker. Returns `{ ok, status, data, date }` and never fails
/// loudly (network error => ok:false, status 0).
pub fn worker_request(pathname: &str, options: &Value) -> Value {
    let _ = (pathname, options);
    // No HTTP transport in this host: same shape as the JS network-error branch.
    json!({
        "ok": false,
        "status": 0,
        "data": null,
        "date": "",
        "error": "HTTP transport is not available in this host",
    })
}

fn feedback_cors(origin: Option<&str>) -> Vec<(String, String)> {
    vec![
        ("Access-Control-Allow-Origin".to_string(), origin.unwrap_or("null").to_string()),
        ("Access-Control-Allow-Methods".to_string(), "POST, OPTIONS".to_string()),
        ("Access-Control-Allow-Headers".to_string(), "Content-Type".to_string()),
        ("Access-Control-Max-Age".to_string(), "86400".to_string()),
        ("Vary".to_string(), "Origin".to_string()),
    ]
}

const HTML_TEMPLATE: &str = r##"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>__TITLE__ — Fonix</title>
<style>
  html,body{height:100%;margin:0}
  body{display:grid;place-items:center;background:#05070b;color:#b6cad5;
       font:15px/1.6 "Segoe UI",system-ui,sans-serif;text-align:center;padding:32px}
  main{max-width:560px}
  h1{margin:0 0 12px;color:#f2fafd;font-size:22px;letter-spacing:.01em}
  p{margin:0;color:#8aa2b1}
  b{color:#5fe1ff;font-weight:600}
</style></head><body><main><h1>__TITLE__</h1><p>__MESSAGE__</p>
<p style="margin-top:22px"><b>Fonix</b> · local build</p></main></body></html>"##;

pub fn html_page(title: &str, message: &str) -> String {
    HTML_TEMPLATE.replace("__TITLE__", title).replace("__MESSAGE__", message)
}

fn append_line(file: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut handle = fs::OpenOptions::new().create(true).append(true).open(file)?;
    writeln!(handle, "{line}")
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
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

fn iso_from_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600_000;
    let minute = (rem / 60_000) % 60;
    let second = (rem / 1000) % 60;
    let millis = rem % 1000;
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
    )
}

fn iso_now() -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    iso_from_ms(ms)
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_value(bytes[i + 1])?;
            let lo = hex_value(bytes[i + 2])?;
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// WHATWG-style removal of "." and ".." path segments.
fn resolve_dot_segments(path: &str) -> String {
    let trailing = path.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." => {}
            ".." => {
                let _ = parts.pop();
            }
            other => parts.push(other),
        }
    }
    let mut joined = parts.join("/");
    if !joined.starts_with('/') {
        joined.insert(0, '/');
    }
    if trailing && !joined.ends_with('/') {
        joined.push('/');
    }
    joined
}

fn pathname_of(url: &str) -> Option<String> {
    let raw = url.split(['?', '#']).next().unwrap_or("");
    let raw = if raw.starts_with('/') { raw.to_string() } else { format!("/{raw}") };
    let resolved = resolve_dot_segments(&raw);
    // decodeURIComponent throws on malformed input; the JS handler then gives up.
    percent_decode(&resolved)
}

pub struct LocalApi {
    data_dir: PathBuf,
}

impl LocalApi {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self { data_dir: data_dir.into() }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Handles one request. `None` means "not mine", like the JS handler
    /// returning false; the caller then serves static files.
    pub fn handle(
        &self,
        method: &str,
        url: &str,
        headers: &Value,
        body: &str,
    ) -> Option<ApiResponse> {
        let pathname = pathname_of(url)?;
        match pathname.as_str() {
            "/balance" => Some(self.balance(headers)),
            "/v1/chat/completions" | "/v1/device-keys" | "/extra-usage" => {
                Some(self.cloud_proxy(headers, body))
            }
            "/feedback" | "/.netlify/functions/submit-feedback" => {
                Some(self.feedback(method, headers, body))
            }
            "/payment-config" => Some(self.payment_config()),
            "/interview" => Some(if method == "GET" {
                json_response(
                    200,
                    &json!({
                        "success": true,
                        "available": false,
                        "campaign": null,
                        "status": null,
                        "done": 0,
                    }),
                    &[],
                )
            } else {
                json_response(
                    404,
                    &json!({ "success": false, "error": "not_available", "code": "not_available" }),
                    &[],
                )
            }),
            "/health" => Some(json_response(
                200,
                &json!({ "ok": true, "service": "fonix-local", "time": iso_now() }),
                &[],
            )),
            other => {
                // Links the UI opens in the browser; path + query are kept.
                const WEBSITE_PATHS: &[&str] = &[
                    "/terms", "/refund", "/changelog", "/account", "/checkout", "/cloud",
                    "/pricing", "/app", "/download", "/installer",
                ];
                if WEBSITE_PATHS.contains(&other) {
                    Some(ApiResponse {
                        status: 302,
                        headers: vec![
                            ("Location".to_string(), format!("{}{}", get_api_base(), url)),
                            ("Cache-Control".to_string(), "no-store".to_string()),
                        ],
                        body: String::new(),
                    })
                } else {
                    None
                }
            }
        }
    }

    fn bearer(&self, headers: &Value) -> String {
        if let Some(header) = request_header(headers, "authorization") {
            if let Some(token) = parse_bearer(header) {
                return token;
            }
        }
        read_stored_token(&self.data_dir)
    }

    fn balance(&self, headers: &Value) -> ApiResponse {
        let token = self.bearer(headers);
        if token.is_empty() {
            return json_response(
                200,
                &json!({
                    "success": true,
                    "balanceUsd": 0,
                    "usedUsd": 0,
                    "cloudActive": false,
                    "plan": null,
                    "message": "Sign in to use Fonix Cloud.",
                }),
                &[],
            );
        }

        let balance = worker_request("/api/me/balance", &json!({ "token": token.clone() }));
        if ok_field(&balance) && balance.get("data").map(Value::is_object).unwrap_or(false) {
            let mut merged = Map::new();
            merged.insert("success".to_string(), json!(true));
            merged.insert("cloudActive".to_string(), json!(false));
            if let Some(data) = balance.get("data").and_then(Value::as_object) {
                for (key, value) in data {
                    merged.insert(key.clone(), value.clone());
                }
            }
            return json_response(200, &Value::Object(merged), &[]);
        }

        // Endpoint missing/unreachable: report the plan only, never grant cloud.
        let entitlement = worker_request("/api/me/entitlement", &json!({ "token": token }));
        let plan = if ok_field(&entitlement)
            && entitlement
                .get("data")
                .and_then(|data| data.get("approved"))
                .map(js_truthy)
                .unwrap_or(false)
        {
            entitlement
                .get("data")
                .and_then(|data| data.get("plan"))
                .filter(|plan| js_truthy(plan))
                .cloned()
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        json_response(
            200,
            &json!({
                "success": true,
                "balanceUsd": 0,
                "usedUsd": 0,
                "cloudActive": false,
                "plan": plan,
                "message": "Fonix Cloud balance is unavailable right now.",
            }),
            &[],
        )
    }

    fn cloud_proxy(&self, headers: &Value, body: &str) -> ApiResponse {
        let token = self.bearer(headers);
        if token.is_empty() {
            return no_cloud(401, "not_signed_in", "Sign in to use Fonix Cloud.");
        }
        if !body.is_empty() && serde_json::from_str::<Value>(body).is_err() {
            return no_cloud(400, "bad_request", "Invalid request body.");
        }
        // No HTTP client: the upstream cannot be reached.
        no_cloud(
            503,
            "cloud_unreachable",
            "Could not reach Fonix Cloud. Add your own API key in Settings to keep working.",
        )
    }

    fn feedback(&self, method: &str, headers: &Value, body: &str) -> ApiResponse {
        let cors = feedback_cors(request_header(headers, "origin"));
        if method == "OPTIONS" {
            return ApiResponse { status: 204, headers: cors, body: String::new() };
        }
        if method != "POST" {
            return json_response(
                405,
                &json!({ "success": false, "error": "method_not_allowed" }),
                &cors,
            );
        }
        let payload = serde_json::from_str::<Value>(body).ok();
        let sent = payload.as_ref().filter(|value| js_truthy(value));
        let result = match sent {
            Some(payload) => {
                worker_request("/api/feedback", &json!({ "method": "POST", "body": payload }))
            }
            None => json!({ "ok": false }),
        };
        if !ok_field(&result) {
            // Server unreachable: keep it on disk so nothing is lost.
            let line = json!({
                "at": iso_now(),
                "payload": payload.unwrap_or(Value::Null),
            })
            .to_string();
            let _ = append_line(&self.data_dir.join("feedback.jsonl"), &line);
        }
        json_response(200, &json!({ "success": true, "stored": true }), &cors)
    }

    fn payment_config(&self) -> ApiResponse {
        let response = worker_request("/api/config/public", &json!({}));
        let config = if ok_field(&response) {
            response.get("data").and_then(|data| data.get("config")).cloned()
        } else {
            None
        };
        let mut merged = match config {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        // The public config has no website address, but the renderer needs one
        // for "Get key" / pricing links.
        let site = merged
            .get("siteUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();
        let site = if site.to_ascii_lowercase().starts_with("https://") {
            site
        } else {
            get_api_base()
        };
        merged.insert("siteUrl".to_string(), json!(site));

        // { success: true, config: merged, ...merged }
        let mut out = Map::new();
        out.insert("success".to_string(), json!(true));
        out.insert("config".to_string(), Value::Object(merged.clone()));
        for (key, value) in merged {
            out.insert(key, value);
        }
        json_response(200, &Value::Object(out), &[])
    }
}

/// createLocalApi({ userDataDir }): the data dir falls back to the current dir.
pub fn create_local_api(user_data_dir: Option<PathBuf>) -> LocalApi {
    LocalApi::new(user_data_dir.unwrap_or_else(|| std::env::current_dir().unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir() -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fonix-local-api-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn api_base_only_accepts_https_or_loopback_http() {
        assert_eq!(api_base_from(None), DEFAULT_API_BASE);
        assert_eq!(api_base_from(Some("https://example.test/api/")), "https://example.test/api");
        assert_eq!(api_base_from(Some("http://localhost:3000")), "http://localhost:3000");
        assert_eq!(api_base_from(Some("http://127.0.0.1")), "http://127.0.0.1");
        assert_eq!(api_base_from(Some("http://evil.test")), DEFAULT_API_BASE);
        assert_eq!(api_base_from(Some("javascript:alert(1)")), DEFAULT_API_BASE);
        assert_eq!(api_base_from(Some("   ")), DEFAULT_API_BASE);
    }

    #[test]
    fn pathnames_are_decoded_and_resolved() {
        assert_eq!(pathname_of("/health?x=1").as_deref(), Some("/health"));
        assert_eq!(pathname_of("/a/../health").as_deref(), Some("/health"));
        assert_eq!(pathname_of("/a%2Fb").as_deref(), Some("/a/b"));
        assert_eq!(pathname_of("health").as_deref(), Some("/health"));
        assert_eq!(pathname_of("/bad%zz"), None);
    }

    #[test]
    fn health_answers_with_an_iso_time() {
        let api = LocalApi::new(temp_dir());
        let response = api.handle("GET", "/health", &json!({}), "").unwrap();
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["service"], "fonix-local");
        assert!(body["time"].as_str().unwrap().ends_with('Z'));
    }

    #[test]
    fn interview_is_answered_calmly() {
        let api = LocalApi::new(temp_dir());
        let get = api.handle("GET", "/interview", &json!({}), "").unwrap();
        assert_eq!(get.status, 200);
        let body: Value = serde_json::from_str(&get.body).unwrap();
        assert_eq!(body["available"], false);
        assert_eq!(body["campaign"], Value::Null);

        let post = api.handle("POST", "/interview", &json!({}), "").unwrap();
        assert_eq!(post.status, 404);
    }

    #[test]
    fn balance_without_a_token_stays_local() {
        let api = LocalApi::new(temp_dir());
        let response = api.handle("GET", "/balance", &json!({}), "").unwrap();
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(body["success"], true);
        assert_eq!(body["cloudActive"], false);
        assert_eq!(body["message"], "Sign in to use Fonix Cloud.");
    }

    #[test]
    fn cloud_proxy_requires_sign_in_then_fails_closed() {
        let api = LocalApi::new(temp_dir());
        let signed_out = api.handle("POST", "/v1/chat/completions", &json!({}), "{}").unwrap();
        assert_eq!(signed_out.status, 401);

        let headers = json!({ "authorization": "Bearer fnxd_abc" });
        let bad = api.handle("POST", "/v1/chat/completions", &headers, "{oops").unwrap();
        assert_eq!(bad.status, 400);

        let unreachable = api.handle("POST", "/v1/chat/completions", &headers, "{}").unwrap();
        assert_eq!(unreachable.status, 503);
        let body: Value = serde_json::from_str(&unreachable.body).unwrap();
        assert_eq!(body["error"]["code"], "cloud_unreachable");
    }

    #[test]
    fn feedback_is_stored_on_disk_when_the_worker_is_unreachable() {
        let dir = temp_dir();
        let api = LocalApi::new(dir.clone());
        let response = api.handle("POST", "/feedback", &json!({}), "{\"rating\":5}").unwrap();
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(body, json!({ "success": true, "stored": true }));
        let stored = fs::read_to_string(dir.join("feedback.jsonl")).unwrap();
        let line: Value = serde_json::from_str(stored.trim()).unwrap();
        assert_eq!(line["payload"]["rating"], 5);
    }

    #[test]
    fn feedback_cors_preflight_and_methods() {
        let api = LocalApi::new(temp_dir());
        let origin = json!({ "origin": "http://127.0.0.1:5173" });
        let preflight = api.handle("OPTIONS", "/feedback", &origin, "").unwrap();
        assert_eq!(preflight.status, 204);
        assert_eq!(
            preflight.header("Access-Control-Allow-Origin"),
            Some("http://127.0.0.1:5173")
        );
        let wrong = api.handle("GET", "/feedback", &json!({}), "").unwrap();
        assert_eq!(wrong.status, 405);
        assert_eq!(wrong.header("Access-Control-Allow-Origin"), Some("null"));
    }

    #[test]
    fn website_links_redirect_with_path_and_query() {
        let api = LocalApi::new(temp_dir());
        let response = api.handle("GET", "/pricing?from=app", &json!({}), "").unwrap();
        assert_eq!(response.status, 302);
        let expected = format!("{}/pricing?from=app", get_api_base());
        assert_eq!(response.header("Location"), Some(expected.as_str()));
    }

    #[test]
    fn unknown_paths_are_not_handled() {
        let api = LocalApi::new(temp_dir());
        assert!(api.handle("GET", "/assets/index.js", &json!({}), "").is_none());
    }

    #[test]
    fn bearer_parsing_matches_the_js_regex() {
        assert_eq!(parse_bearer("Bearer abc"), Some("abc".to_string()));
        assert_eq!(parse_bearer("bearer   abc"), Some("abc".to_string()));
        assert_eq!(parse_bearer("Basic abc"), None);
        assert_eq!(parse_bearer("Bearer a b"), None);
        assert_eq!(parse_bearer(""), None);
    }

    #[test]
    fn iso_time_formatting() {
        assert_eq!(iso_from_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_from_ms(1_000), "1970-01-01T00:00:01.000Z");
    }

    #[test]
    fn html_page_keeps_the_template() {
        let page = html_page("Done", "All good");
        assert!(page.contains("<title>Done — Fonix</title>"));
        assert!(page.contains("<h1>Done</h1>"));
        assert!(page.contains("<p>All good</p>"));
    }
}
