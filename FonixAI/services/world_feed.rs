// Port of FONIX-GEN1/Fonix/services/world-feed.js.
//
// The World Feed data layer: GDELT query building, article normalization and
// selection, the on-disk cache and the snapshot the card renders. The GDELT
// request itself needs an HTTP client, so refresh records a network error, and
// thumbnails (nativeImage) are not ported.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

pub const GDELT_DOC_API: &str = "https://api.gdeltproject.org/api/v2/doc/doc";
pub const ATTRIBUTION: &str = "GDELT Project";
pub const ATTRIBUTION_URL: &str = "https://www.gdeltproject.org/";
pub const USER_AGENT: &str = "StonicAI-Desktop/WorldFeed";

pub const MAX_ITEMS: usize = 20;
const MAX_PER_SOURCE: usize = 5;
const MIN_PER_TOPIC: usize = 6;
const TITLE_MAX: usize = 160;
const TITLE_MIN: usize = 12;
const FRESH_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const MIN_FRESH: usize = 8;
const MAX_AGE_MS: f64 = 72.0 * 60.0 * 60.0 * 1000.0;
const URL_MAX: usize = 2048;
const DATA_URL_MAX: usize = 200 * 1024;
const CACHE_VERSION: i64 = 1;
pub const QUERY_MAX_CHARS: usize = 220;

/// Per-topic outlets: domain -> display name. The query asks only for these,
/// and only their https links are accepted in the answer.
const QUERY_OUTLETS: &[(&str, &[(&str, &str)])] = &[
    (
        "world",
        &[
            ("reuters.com", "Reuters"),
            ("apnews.com", "AP News"),
            ("bbc.co.uk", "BBC"),
            ("aljazeera.com", "Al Jazeera"),
            ("theguardian.com", "The Guardian"),
            ("npr.org", "NPR"),
            ("dw.com", "DW"),
            ("france24.com", "France 24"),
            ("abc.net.au", "ABC News (AU)"),
        ],
    ),
    (
        "science",
        &[
            ("nasa.gov", "NASA"),
            ("space.com", "Space.com"),
            ("nature.com", "Nature"),
            ("arstechnica.com", "Ars Technica"),
            ("theverge.com", "The Verge"),
            ("techcrunch.com", "TechCrunch"),
            ("wired.com", "WIRED"),
            ("livescience.com", "Live Science"),
            ("phys.org", "Phys.org"),
        ],
    ),
];

/// `domain:` is a substring match, so these collide-prone domains get
/// the exact `domainis:` operator instead.
const EXACT_DOMAINS: &[&str] = &["dw.com", "npr.org", "apnews.com", "space.com"];

const NON_ARTICLE_SEGMENTS: &[&str] = &[
    "sounds", "iplayer", "programmes", "podcast", "podcasts", "audio", "author", "authors", "tag",
    "tags", "topic", "topics", "category", "categories", "hub", "section", "sections", "profile",
    "profiles",
];

const NAMED_ENTITIES: &[(&str, &str)] = &[
    ("amp", "&"), ("lt", "<"), ("gt", ">"), ("quot", "\""), ("apos", "'"), ("nbsp", " "),
    ("ndash", "–"), ("mdash", "—"), ("lsquo", "‘"), ("rsquo", "’"), ("ldquo", "“"), ("rdquo", "”"),
    ("sbquo", "‚"), ("bdquo", "„"), ("hellip", "…"), ("laquo", "«"), ("raquo", "»"), ("middot", "·"),
    ("bull", "•"), ("deg", "°"), ("pound", "£"), ("euro", "€"), ("copy", "©"), ("reg", "®"), ("trade", "™"),
    ("eacute", "é"), ("egrave", "è"), ("aacute", "á"), ("agrave", "à"), ("iacute", "í"), ("oacute", "ó"),
    ("uacute", "ú"), ("ntilde", "ñ"), ("ccedil", "ç"), ("uuml", "ü"), ("ouml", "ö"), ("auml", "ä"),
];

#[derive(Clone, Debug)]
pub struct Timings {
    pub ttl_ms: f64,
    pub backoff_ms: f64,
    pub force_min_gap_ms: f64,
    pub query_gap_ms: f64,
    pub retry_delay_ms: f64,
    pub first_load_timeout_ms: f64,
    pub request_timeout_ms: f64,
    pub thumb_timeout_ms: f64,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            ttl_ms: 4.0 * 60.0 * 60.0 * 1000.0,
            backoff_ms: 15.0 * 60.0 * 1000.0,
            force_min_gap_ms: 60.0 * 1000.0,
            query_gap_ms: 6000.0,
            retry_delay_ms: 10_000.0,
            first_load_timeout_ms: 20_000.0,
            request_timeout_ms: 25_000.0,
            thumb_timeout_ms: 8000.0,
        }
    }
}

/// The JS `timings` override: only known keys, finite and non-negative.
pub fn timings_from_json(overrides: &Value) -> Timings {
    let mut cfg = Timings::default();
    let Some(obj) = overrides.as_object() else {
        return cfg;
    };
    let assign = |key: &str, slot: &mut f64| {
        if let Some(v) = obj.get(key).and_then(Value::as_f64) {
            if v.is_finite() && v >= 0.0 {
                *slot = v;
            }
        }
    };
    assign("ttlMs", &mut cfg.ttl_ms);
    assign("backoffMs", &mut cfg.backoff_ms);
    assign("forceMinGapMs", &mut cfg.force_min_gap_ms);
    assign("queryGapMs", &mut cfg.query_gap_ms);
    assign("retryDelayMs", &mut cfg.retry_delay_ms);
    assign("firstLoadTimeoutMs", &mut cfg.first_load_timeout_ms);
    assign("requestTimeoutMs", &mut cfg.request_timeout_ms);
    assign("thumbTimeoutMs", &mut cfg.thumb_timeout_ms);
    cfg
}

// ── Small helpers ──────────────────────────────────────────────────────────

pub fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(_) => true,
    }
}

fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => i.to_string(),
            (None, Some(f)) if f.fract() == 0.0 && f.abs() < 1e21 => format!("{}", f as i64),
            (None, Some(f)) => f.to_string(),
            _ => n.to_string(),
        },
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `String(value == null ? '' : value)`.
fn text_of(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => js_string(other),
    }
}

// ── Queries and outlets ────────────────────────────────────────────────────

pub fn topics() -> Vec<&'static str> {
    QUERY_OUTLETS.iter().map(|(topic, _)| *topic).collect()
}

pub fn outlets() -> Value {
    let mut map = Map::new();
    for (_, items) in QUERY_OUTLETS {
        for (domain, name) in *items {
            map.insert((*domain).to_string(), json!(name));
        }
    }
    Value::Object(map)
}

/// Each query with its outlets and domain list, as the JS `QUERIES` export.
pub fn queries() -> Vec<Value> {
    QUERY_OUTLETS
        .iter()
        .map(|(topic, items)| {
            let mut outlet_map = Map::new();
            for (domain, name) in *items {
                outlet_map.insert((*domain).to_string(), json!(name));
            }
            json!({
                "topic": topic,
                "outlets": Value::Object(outlet_map),
                "domains": items.iter().map(|(domain, _)| *domain).collect::<Vec<_>>(),
            })
        })
        .collect()
}

pub fn outlet_for(hostname: &str) -> Option<&'static str> {
    let host = hostname.trim_end_matches('.').to_lowercase();
    for (_, items) in QUERY_OUTLETS {
        for (domain, _) in *items {
            if host == *domain || host.ends_with(&format!(".{domain}")) {
                return Some(*domain);
            }
        }
    }
    None
}

pub fn outlet_name(domain: &str) -> Option<&'static str> {
    for (_, items) in QUERY_OUTLETS {
        for (candidate, name) in *items {
            if *candidate == domain {
                return Some(*name);
            }
        }
    }
    None
}

/// GDELT query: OR-joined domains in parentheses, English only.
pub fn build_query(domains: &[&str]) -> String {
    let parts: Vec<String> = domains
        .iter()
        .map(|d| {
            let op = if EXACT_DOMAINS.contains(d) { "domainis" } else { "domain" };
            format!("{op}:{d}")
        })
        .collect();
    format!("({}) sourcelang:english", parts.join(" OR "))
}

fn form_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(byte as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn form_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len()
                && bytes[i + 1].is_ascii_hexdigit()
                && bytes[i + 2].is_ascii_hexdigit() =>
            {
                match u8::from_str_radix(&text[i + 1..i + 3], 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn build_query_url(domains: &[&str]) -> String {
    let params = [
        ("query", build_query(domains)),
        ("mode", "ArtList".to_string()),
        ("format", "json".to_string()),
        ("maxrecords", "150".to_string()),
        ("timespan", "72h".to_string()),
        ("sort", "DateDesc".to_string()),
    ];
    let encoded = params
        .iter()
        .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{GDELT_DOC_API}?{encoded}")
}

// ── URLs ──────────────────────────────────────────────────────────────────

struct ParsedUrl {
    scheme: String,
    username: String,
    password: String,
    host: String,
    port: Option<u16>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
}

fn parse_url(raw: &str) -> Option<ParsedUrl> {
    let scheme_end = raw.find("://")?;
    let scheme = &raw[..scheme_end];
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let rest = &raw[scheme_end + 3..];
    let after_at = rest.find(|c| matches!(c, '/' | '?' | '#'));
    let (authority, after) = match after_at {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return None;
    }
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(i) => (Some(&authority[..i]), &authority[i + 1..]),
        None => (None, authority),
    };
    let (username, password) = match userinfo {
        Some(info) => match info.split_once(':') {
            Some((user, pass)) => (user.to_string(), pass.to_string()),
            None => (info.to_string(), String::new()),
        },
        None => (String::new(), String::new()),
    };
    let (host, port) = if let Some(stripped) = hostport.strip_prefix('[') {
        let end = stripped.find(']')?;
        let host = format!("[{}]", &stripped[..end]);
        let tail = &stripped[end + 1..];
        let port = match tail.strip_prefix(':') {
            Some(p) if !p.is_empty() => Some(p.parse::<u16>().ok()?),
            _ => None,
        };
        (host, port)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() => {
                if !p.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                (h.to_string(), Some(p.parse::<u16>().ok()?))
            }
            Some((h, _)) => (h.to_string(), None),
            None => (hostport.to_string(), None),
        }
    };
    if host.is_empty() {
        return None;
    }
    let hash_at = after.find('#');
    let (before_hash, fragment) = match hash_at {
        Some(i) => (&after[..i], Some(after[i + 1..].to_string())),
        None => (after, None),
    };
    let query_at = before_hash.find('?');
    let (path, query) = match query_at {
        Some(i) => (&before_hash[..i], Some(before_hash[i + 1..].to_string())),
        None => (before_hash, None),
    };
    Some(ParsedUrl {
        scheme: scheme.to_lowercase(),
        username,
        password,
        host: host.to_lowercase(),
        port,
        path: if path.is_empty() { "/".into() } else { path.to_string() },
        query,
        fragment,
    })
}

/// Only a clean https URL (no login, no odd port). None otherwise.
pub fn safe_https_url(value: &str) -> Option<String> {
    let raw = value.trim();
    if raw.is_empty() || raw.len() > URL_MAX {
        return None;
    }
    let url = parse_url(raw)?;
    if url.scheme != "https" {
        return None;
    }
    if !url.username.is_empty() || !url.password.is_empty() {
        return None;
    }
    if let Some(port) = url.port {
        if port != 443 {
            return None;
        }
    }
    if url.host.is_empty() || !url.host.contains('.') {
        return None;
    }
    // shortcut: the WHATWG parser's dot-segment and percent-encoding
    // normalization is not reproduced; scheme, host, login and port are checked.
    let mut out = format!("https://{}", url.host);
    out.push_str(&url.path);
    if let Some(query) = &url.query {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = &url.fragment {
        out.push('#');
        out.push_str(fragment);
    }
    Some(out)
}

/// An image URL: https, ordinary host, no IP literal / localhost / .local.
pub fn is_safe_image_url(value: &str) -> bool {
    let Some(url) = safe_https_url(value) else {
        return false;
    };
    let Some(parsed) = parse_url(&url) else {
        return false;
    };
    let host = parsed.host.to_lowercase();
    if host.starts_with('[') || host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return false;
    }
    if host == "localhost" {
        return false;
    }
    const LOCAL_SUFFIXES: &[&str] = &["localhost", "local", "internal", "lan", "home", "corp"];
    if host
        .rsplit_once('.')
        .map(|(_, suffix)| LOCAL_SUFFIXES.contains(&suffix))
        .unwrap_or(false)
    {
        return false;
    }
    true
}

fn is_tracking_param(key: &str) -> bool {
    let key = key.to_lowercase();
    key.starts_with("utm_")
        || key.starts_with("at_")
        || matches!(key.as_str(), "fbclid" | "gclid" | "ocid" | "cmpid")
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((key, value)) => (form_decode(key), form_decode(value)),
            None => (form_decode(pair), String::new()),
        })
        .collect()
}

pub fn url_key(url: &str) -> String {
    let Some(parsed) = parse_url(url) else {
        return url.to_string();
    };
    let mut host = parsed.host.clone();
    for prefix in ["www.", "amp.", "m.", "mobile."] {
        if let Some(rest) = host.strip_prefix(prefix) {
            host = rest.to_string();
            break;
        }
    }
    if host == "bbc.co.uk" {
        host = "bbc.com".into();
    }
    let mut params = parsed.query.as_deref().map(parse_query).unwrap_or_default();
    params.retain(|(key, _)| !is_tracking_param(key));
    params.sort_by(|a, b| a.0.cmp(&b.0));
    let query = if params.is_empty() {
        String::new()
    } else {
        format!(
            "?{}",
            params
                .iter()
                .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
                .collect::<Vec<_>>()
                .join("&")
        )
    };
    let path = parsed.path.trim_end_matches('/');
    format!("{host}{path}{query}")
}

// ── Titles and text ───────────────────────────────────────────────────────

fn is_invisible(c: char) -> bool {
    matches!(
        c as u32,
        0x00..=0x1f | 0x7f..=0x9f | 0x200b..=0x200f | 0x202a..=0x202e | 0x2066..=0x2069 | 0xfeff
    )
}

fn strip_tags(text: &str, tag_like: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '<' {
            let mut j = i + 1;
            let mut valid = true;
            if tag_like {
                let mut k = j;
                if chars.get(k) == Some(&'/') {
                    k += 1;
                }
                let mut name_len = 0;
                while k < chars.len() && chars[k].is_ascii_alphabetic() {
                    k += 1;
                    name_len += 1;
                }
                if name_len == 0 {
                    valid = false;
                } else {
                    j = k;
                }
            }
            if valid {
                while j < chars.len() && chars[j] != '>' && (!tag_like || chars[j] != '<') {
                    j += 1;
                }
                if j < chars.len() && chars[j] == '>' {
                    out.push(' ');
                    i = j + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn decode_entity(code: &str) -> Option<String> {
    if let Some(rest) = code.strip_prefix('#') {
        let (digits, radix) = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X')) {
            (hex, 16)
        } else {
            (rest, 10)
        };
        let max_len = if radix == 16 { 6 } else { 7 };
        if digits.is_empty() || digits.len() > max_len || !digits.chars().all(|c| c.is_digit(radix)) {
            return None;
        }
        let n = u32::from_str_radix(digits, radix).ok()?;
        if n == 0 || n > 0x10ffff || (0xd800..=0xdfff).contains(&n) {
            return Some(String::new());
        }
        return Some(char::from_u32(n).map(|c| c.to_string()).unwrap_or_default());
    }
    if code.len() < 2 || code.len() > 16 || !code.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    if !code.chars().next()?.is_ascii_alphabetic() {
        return None;
    }
    let lower = code.to_lowercase();
    NAMED_ENTITIES
        .iter()
        .find(|(name, _)| *name == lower.as_str())
        .map(|(_, value)| (*value).to_string())
}

fn decode_entities_once(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '&' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let mut end = None;
        while j < chars.len() && j <= i + 17 {
            if chars[j] == ';' {
                end = Some(j);
                break;
            }
            j += 1;
        }
        let Some(end) = end else {
            out.push('&');
            i += 1;
            continue;
        };
        let code: String = chars[i + 1..end].iter().collect();
        match decode_entity(&code) {
            Some(decoded) => {
                out.push_str(&decoded);
                i = end + 1;
            }
            None => {
                out.push('&');
                i += 1;
            }
        }
    }
    out
}

/// HTML tags, entities and control characters out; one line of plain text.
pub fn clean_text(value: &str) -> String {
    let mut text = strip_tags(value, false);
    text = decode_entities_once(&decode_entities_once(&text));
    text = strip_tags(&text, true);
    text = text
        .chars()
        .map(|c| if is_invisible(c) { ' ' } else { c })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn alnum(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn split_outlet_tail(text: &str) -> Option<(String, String)> {
    let chars: Vec<char> = text.chars().collect();
    for sep in (0..chars.len()).rev() {
        if !matches!(chars[sep], '|' | '-' | '–' | '—') {
            continue;
        }
        if sep == 0 || !chars[sep - 1].is_whitespace() {
            continue;
        }
        let mut j = sep + 1;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        let tail: String = chars[j..].iter().collect();
        let tail_len = tail.chars().count();
        if !(2..=40).contains(&tail_len) {
            continue;
        }
        if tail.chars().any(|c| matches!(c, '|' | '-' | '–' | '—')) {
            continue;
        }
        let prefix: String = chars[..sep].iter().collect();
        let prefix = prefix.trim_end();
        if prefix.is_empty() {
            continue;
        }
        return Some((prefix.to_string(), tail));
    }
    None
}

fn strip_outlet_suffix(title: &str, source: &str, domain: &str) -> String {
    let mut markers: Vec<String> = vec![
        alnum(source),
        alnum(domain),
        alnum(domain.split('.').next().unwrap_or("")),
    ];
    markers.retain(|m| m.chars().count() >= 2);
    markers.dedup();
    let mut out = title.to_string();
    for _ in 0..2 {
        let Some((prefix, tail)) = split_outlet_tail(&out) else {
            break;
        };
        let tail_key = alnum(&tail);
        if !markers.iter().any(|marker| tail_key.contains(marker.as_str())) {
            break;
        }
        out = prefix;
    }
    out
}

// shortcut: lengths are counted in chars, not UTF-16 code units like the JS.
pub fn clamp_title(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let cut: String = chars[..max.saturating_sub(1)].iter().collect();
    let base = match cut.rfind(' ') {
        Some(space) if (space as f64) > max as f64 * 0.6 => &cut[..space],
        _ => &cut,
    };
    let trimmed = base.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | ':' | '.' | '-' | '–' | '—')
    });
    format!("{trimmed}…")
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn replace_word(text: &str, needle: &str, replacement: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(index) = rest.find(needle) {
        let before = &rest[..index];
        let after = &rest[index + needle.len()..];
        let before_ok = before.chars().next_back().map(|c| !is_word_char(c)).unwrap_or(true);
        let after_ok = after.chars().next().map(|c| !is_word_char(c)).unwrap_or(true);
        out.push_str(before);
        if before_ok && after_ok {
            out.push_str(replacement);
        } else {
            out.push_str(needle);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

fn collapse_digit_colon(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            out.push(chars[i]);
            let mut j = i + 1;
            let mut space_before = false;
            while j < chars.len() && chars[j].is_whitespace() {
                space_before = true;
                j += 1;
            }
            if space_before && chars.get(j) == Some(&':') {
                let mut k = j + 1;
                let mut space_after = false;
                while k < chars.len() && chars[k].is_whitespace() {
                    space_after = true;
                    k += 1;
                }
                if space_after && chars.get(k).map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    out.push(':');
                    i = k;
                    continue;
                }
            }
            i += 1;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn join_hyphen(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ' '
            && chars.get(i + 1) == Some(&'-')
            && chars.get(i + 2) == Some(&' ')
        {
            let prev = out.chars().next_back();
            let next = chars.get(i + 3).copied();
            let prev_ok = prev.map(|c| c.is_alphabetic() || c.is_ascii_digit()).unwrap_or(false);
            let next_ok = next.map(|c| c.is_lowercase()).unwrap_or(false);
            if prev_ok && next_ok {
                out.push('-');
                i += 3;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn remove_space_before_punctuation(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            let start = i;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            let next = chars.get(i).copied();
            if let Some(n) = next {
                if matches!(n, ',' | '.' | ';' | ':' | '!' | '?' | '%' | ')' | ']' | '}') {
                    continue;
                }
            }
            out.extend(chars[start..i].iter().copied());
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn remove_space_after_open(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if matches!(c, '(' | '[' | '{') {
            while chars.peek().map(|n| n.is_whitespace()).unwrap_or(false) {
                chars.next();
            }
        }
    }
    out
}

/// GDELT titles cleaned: markup/entities, outlet suffix, GDELT's own quirks.
pub fn clean_title(value: &str, source: &str, domain: &str) -> String {
    let mut text = clean_text(value);
    if text.is_empty() {
        return String::new();
    }
    text = replace_word(&text, "united kingdom", "UK");
    text = replace_word(&text, "united states", "US");
    text = collapse_digit_colon(&text);
    text = join_hyphen(&text);
    text = remove_space_before_punctuation(&text);
    text = remove_space_after_open(&text);
    text = strip_outlet_suffix(&text, source, domain);
    clamp_title(text.trim(), TITLE_MAX)
}

// ── Dates ─────────────────────────────────────────────────────────────────

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = (if year >= 0 { year } else { year - 399 }) / 400;
    let yoe = (year - era * 400) as u64;
    let mp = (if month > 2 { month - 3 } else { month + 9 }) as u64;
    let doy = (153 * mp + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// "20261104T013000Z" -> ms epoch (UTC). None when malformed.
pub fn parse_seen_date(value: &str) -> Option<f64> {
    let text = value.trim();
    let bytes = text.as_bytes();
    if bytes.len() != 16 || bytes[8] != b'T' || bytes[15] != b'Z' {
        return None;
    }
    let read = |range: std::ops::Range<usize>| -> Option<u32> {
        let part = text.get(range)?;
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse::<u32>().ok()
    };
    let year = read(0..4)?;
    let month = read(4..6)?;
    let day = read(6..8)?;
    let hour = read(9..11)?;
    let minute = read(11..13)?;
    let second = read(13..15)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year as i64, month, day);
    Some((days * 86_400 + hour as i64 * 3600 + minute as i64 * 60 + second as i64) as f64 * 1000.0)
}

// ── GDELT replies ─────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct FeedError {
    pub code: String,
    pub message: String,
}

impl FeedError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_string(), message: message.into() }
    }
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// A short, clean error code for the UI (never GDELT's raw text).
pub fn error_code(err: &FeedError) -> String {
    if (2..=24).contains(&err.code.len())
        && err.code.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
    {
        return err.code.clone();
    }
    "network".into()
}

fn repair_json(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if (c as u32) < 0x20 {
            out.push(' ');
            i += 1;
            continue;
        }
        if c != '\\' {
            out.push(c);
            i += 1;
            continue;
        }
        let next = chars.get(i + 1).copied();
        match next {
            Some(n) if matches!(n, '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') => {
                out.push('\\');
                out.push(n);
                i += 2;
            }
            Some('u') if i + 5 < chars.len()
                && chars[i + 2..i + 6].iter().all(|h| h.is_ascii_hexdigit()) =>
            {
                out.extend(chars[i..i + 6].iter().copied());
                i += 6;
            }
            _ => {
                out.push_str("\\\\");
                i += 1;
            }
        }
    }
    out
}

/// GDELT's reply -> articles[]. A non-JSON reply is an error, not emptiness.
pub fn parse_gdelt_body(text: &str) -> Result<Vec<Value>, FeedError> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
    if body.is_empty() {
        return Ok(Vec::new());
    }
    if !body.starts_with('{') {
        return Err(FeedError::new(
            "bad-response",
            format!("GDELT non-JSON reply: {}", clip(&clean_text(body), 120)),
        ));
    }
    let data: Value = match serde_json::from_str(body) {
        Ok(data) => data,
        Err(_) => match serde_json::from_str(&repair_json(body)) {
            Ok(data) => data,
            Err(_) => return Err(FeedError::new("bad-response", "GDELT reply is not valid JSON")),
        },
    };
    Ok(data
        .get("articles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

// ── Articles ─────────────────────────────────────────────────────────────

fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in data {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

// shortcut: ids are FNV-1a hex, not the JS sha256(url).slice(0,16). The id is
// opaque to the renderer and only used for de-duplication and cache matching.
pub fn hash_id(url: &str) -> String {
    format!("{:016x}", fnv1a64(url.as_bytes()))
}

fn is_non_article_path(path: &str) -> bool {
    path.split('/').any(|segment| {
        let segment = segment.to_lowercase();
        NON_ARTICLE_SEGMENTS.contains(&segment.as_str())
    })
}

/// One GDELT article -> our item (or None). `imageUrl` is internal.
pub fn normalize_article(raw: &Value, topic: &str, now_ms: f64) -> Option<Value> {
    if !raw.is_object() {
        return None;
    }
    let url = safe_https_url(raw.get("url").and_then(Value::as_str)?)?;
    let parsed = parse_url(&url)?;
    let domain = outlet_for(&parsed.host)?;
    if is_non_article_path(&parsed.path) {
        return None;
    }
    if let Some(language) = raw.get("language") {
        if !language.is_null() && js_string(language).trim().to_lowercase() != "english" {
            return None;
        }
    }
    let seen = parse_seen_date(&text_of(raw.get("seendate")))?;
    if now_ms - seen > MAX_AGE_MS {
        return None;
    }
    let source = outlet_name(domain)?;
    let title = clean_title(&text_of(raw.get("title")), source, domain);
    if title.chars().count() < TITLE_MIN {
        return None;
    }
    let country = clip(&clean_text(&text_of(raw.get("sourcecountry"))), 60);
    let image_url = raw
        .get("socialimage")
        .and_then(Value::as_str)
        .filter(|url| is_safe_image_url(url))
        .and_then(safe_https_url);
    Some(json!({
        "id": hash_id(&url),
        "title": title,
        "url": url,
        "source": source,
        "domain": domain,
        "publishedAt": seen.min(now_ms),
        "image": Value::Null,
        "country": if country.is_empty() { Value::Null } else { json!(country) },
        "topic": topic,
        "imageUrl": image_url,
    }))
}

pub fn title_key(title: &str) -> String {
    // shortcut: no NFKD / combining-mark folding (JS normalizes accents away);
    // an accented word keeps its accent here.
    let lowered = title.to_lowercase();
    let mut out = String::new();
    let mut pending_space = false;
    for ch in lowered.chars() {
        if ch.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        } else {
            pending_space = true;
        }
    }
    out.trim().to_string()
}

pub fn newest_first(a: &Value, b: &Value) -> std::cmp::Ordering {
    let pa = a.get("publishedAt").and_then(Value::as_f64).unwrap_or(0.0);
    let pb = b.get("publishedAt").and_then(Value::as_f64).unwrap_or(0.0);
    pb.partial_cmp(&pa)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| {
            a.get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("title").and_then(Value::as_str).unwrap_or(""))
        })
}

fn same_field(a: &Value, b: &Value, key: &str) -> bool {
    a.get(key) == b.get(key)
}

fn pick_from(pool: &mut Vec<Value>, pred: impl Fn(&Value) -> bool) -> Option<Value> {
    let index = pool.iter().position(pred)?;
    Some(pool.remove(index))
}

/// The first three are mixed: second from another topic and outlet, third
/// from a fresh outlet, when possible. The rest stays newest-first.
pub fn interleave_top(list: Vec<Value>) -> Vec<Value> {
    if list.len() < 3 {
        return list;
    }
    let mut pool = list;
    let first = pool.remove(0);
    let mut head = vec![first];
    let h0 = head[0].clone();
    let mut second = pick_from(&mut pool, |it| {
        !same_field(it, &h0, "topic") && !same_field(it, &h0, "source")
    });
    if second.is_none() {
        second = pick_from(&mut pool, |it| !same_field(it, &h0, "source"));
    }
    if second.is_none() && !pool.is_empty() {
        second = Some(pool.remove(0));
    }
    if let Some(item) = second {
        head.push(item);
    }
    let h1 = head.get(1).cloned().unwrap_or_else(|| Value::Null);
    let mut third = pick_from(&mut pool, |it| {
        !same_field(it, &h0, "source") && !same_field(it, &h1, "source")
    });
    if third.is_none() && !pool.is_empty() {
        third = Some(pool.remove(0));
    }
    if let Some(item) = third {
        head.push(item);
    }
    head.extend(pool);
    head
}

/// Dedupe (title + URL) -> keep only 24h items when enough -> at least
/// MIN_PER_TOPIC per topic -> fill newest-first, capped per source -> mix.
pub fn select_items(candidates: Vec<Value>, now_ms: f64, max: usize) -> Vec<Value> {
    let mut sorted: Vec<Value> = candidates.into_iter().filter(|v| !v.is_null()).collect();
    sorted.sort_by(newest_first);

    let mut seen_titles: HashSet<String> = HashSet::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut unique: Vec<Value> = Vec::new();
    for item in sorted {
        let title = title_key(item.get("title").and_then(Value::as_str).unwrap_or(""));
        let url = url_key(item.get("url").and_then(Value::as_str).unwrap_or(""));
        if title.is_empty() || seen_titles.contains(&title) || seen_urls.contains(&url) {
            continue;
        }
        seen_titles.insert(title);
        seen_urls.insert(url);
        unique.push(item);
    }

    let fresh: Vec<Value> = unique
        .iter()
        .filter(|item| {
            now_ms - item.get("publishedAt").and_then(Value::as_f64).unwrap_or(0.0) <= FRESH_MS
        })
        .cloned()
        .collect();
    if fresh.len() >= MIN_FRESH {
        unique = fresh;
    }

    let source_of = |item: &Value| item.get("source").and_then(Value::as_str).unwrap_or("").to_string();
    let mut picked = vec![false; unique.len()];
    let mut picked_count = 0usize;
    let mut per_source: HashMap<String, usize> = HashMap::new();
    let under_cap = |item: &Value, per_source: &HashMap<String, usize>| {
        per_source.get(&source_of(item)).copied().unwrap_or(0) < MAX_PER_SOURCE
    };

    for topic in topics() {
        let mut count = 0;
        for (index, item) in unique.iter().enumerate() {
            if count >= MIN_PER_TOPIC || picked_count >= max {
                break;
            }
            if item.get("topic").and_then(Value::as_str) == Some(topic)
                && !picked[index]
                && under_cap(item, &per_source)
            {
                picked[index] = true;
                picked_count += 1;
                count += 1;
                *per_source.entry(source_of(item)).or_insert(0) += 1;
            }
        }
    }
    for index in 0..unique.len() {
        if picked_count >= max {
            break;
        }
        if !picked[index] && under_cap(&unique[index], &per_source) {
            picked[index] = true;
            picked_count += 1;
            *per_source.entry(source_of(&unique[index])).or_insert(0) += 1;
        }
    }
    // Few outlets: do not leave the list empty because of the cap.
    for index in 0..unique.len() {
        if picked_count >= max {
            break;
        }
        if !picked[index] {
            picked[index] = true;
            picked_count += 1;
        }
    }

    let mut out: Vec<Value> = unique
        .into_iter()
        .enumerate()
        .filter(|(index, _)| picked[*index])
        .map(|(_, item)| item)
        .collect();
    out.sort_by(newest_first);
    interleave_top(out)
}

// ── Images ───────────────────────────────────────────────────────────────

fn read_u32_be(buf: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
}

fn read_u16_be(buf: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([buf[at], buf[at + 1]])
}

/// JPEG/PNG dimensions from the header, without decoding. Other formats -> None.
pub fn image_info(buf: &[u8]) -> Option<Value> {
    if buf.len() < 24 {
        return None;
    }
    if read_u32_be(buf, 0) == 0x8950_4e47
        && read_u32_be(buf, 4) == 0x0d0a_1a0a
        && &buf[12..16] == &b"IHDR"[..]
    {
        return Some(json!({ "type": "png", "width": read_u32_be(buf, 16), "height": read_u32_be(buf, 20) }));
    }
    if buf[0] == 0xff && buf[1] == 0xd8 {
        let mut i = 2usize;
        while i + 8 < buf.len() {
            if buf[i] != 0xff {
                return None;
            }
            let marker = buf[i + 1];
            if marker == 0xff {
                i += 1;
                continue;
            }
            if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
                i += 2;
                continue;
            }
            if marker == 0xd9 || marker == 0xda {
                return None;
            }
            let len = read_u16_be(buf, i + 2) as usize;
            if len < 2 {
                return None;
            }
            // SOF0..SOF15, except DHT (C4), JPG (C8) and DAC (CC).
            if (0xc0..=0xcf).contains(&marker) && marker != 0xc4 && marker != 0xc8 && marker != 0xcc {
                return Some(json!({
                    "type": "jpeg",
                    "height": read_u16_be(buf, i + 5),
                    "width": read_u16_be(buf, i + 7),
                }));
            }
            i += 2 + len;
        }
    }
    None
}

/// A small JPEG/PNG data URL, within the size the renderer accepts.
pub fn is_thumb_data_url(value: &str) -> bool {
    if value.len() > DATA_URL_MAX {
        return false;
    }
    let rest = if let Some(rest) = value.strip_prefix("data:image/jpeg;base64,") {
        rest
    } else if let Some(rest) = value.strip_prefix("data:image/png;base64,") {
        rest
    } else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let body = rest.trim_end_matches('=');
    let padding = rest.len() - body.len();
    if padding > 2 || body.is_empty() {
        return false;
    }
    body.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

// ── Public shapes ────────────────────────────────────────────────────────

fn or_null(value: Value) -> Value {
    if js_truthy(&value) { value } else { Value::Null }
}

pub fn public_item(item: &Value) -> Value {
    let field = |key: &str| item.get(key).cloned().unwrap_or(Value::Null);
    json!({
        "id": field("id"),
        "title": field("title"),
        "url": field("url"),
        "source": field("source"),
        "domain": field("domain"),
        "publishedAt": field("publishedAt"),
        "image": or_null(field("image")),
        "country": or_null(field("country")),
        "topic": field("topic"),
    })
}

/// A cache item is re-checked: the cache file can be edited by hand.
pub fn revive_cached_item(raw: &Value) -> Option<Value> {
    if !raw.is_object() {
        return None;
    }
    let url = safe_https_url(raw.get("url").and_then(Value::as_str)?)?;
    if raw.get("url").and_then(Value::as_str) != Some(url.as_str()) {
        return None;
    }
    let parsed = parse_url(&url)?;
    let domain = outlet_for(&parsed.host)?;
    if is_non_article_path(&parsed.path) {
        return None;
    }
    let published_at = raw.get("publishedAt").and_then(Value::as_f64)?;
    if !published_at.is_finite() || published_at <= 0.0 {
        return None;
    }
    let source = outlet_name(domain)?;
    let title = clamp_title(&clean_text(&text_of(raw.get("title"))), TITLE_MAX);
    if title.chars().count() < TITLE_MIN {
        return None;
    }
    let topic = raw
        .get("topic")
        .and_then(Value::as_str)
        .filter(|topic| topics().contains(topic))
        .unwrap_or("world");
    Some(json!({
        "id": hash_id(&url),
        "title": title,
        "url": url,
        "source": source,
        "domain": domain,
        "publishedAt": published_at,
        "image": raw.get("image").and_then(Value::as_str).filter(|v| is_thumb_data_url(v)).map(|v| json!(v)).unwrap_or(Value::Null),
        "country": or_null(json!(clip(&clean_text(&text_of(raw.get("country"))), 60))),
        "topic": topic,
    }))
}

// ── Cache file ──────────────────────────────────────────────────────────

fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempt = 0u32;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let retryable = matches!(
                    err.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock
                ) || matches!(err.raw_os_error(), Some(5) | Some(32) | Some(33));
                if attempt >= 3 || !retryable {
                    return Err(err);
                }
                thread::sleep(Duration::from_millis(60 * (attempt as u64 + 1)));
                attempt += 1;
            }
        }
    }
}

fn is_error_code(text: &str) -> bool {
    (2..=24).contains(&text.len())
        && text.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
}

/// The feed service: cache-backed state plus the refresh loop's bookkeeping.
/// Listeners and the first-items wait are not ported (they need async).
pub struct WorldFeed {
    cache_file: Option<PathBuf>,
    cfg: Timings,
    items: Vec<Value>,
    fetched_at: Option<f64>,
    last_attempt_at: f64,
    next_refresh_at: f64,
    last_error: Option<String>,
    loaded: bool,
    refreshing: bool,
}

impl WorldFeed {
    pub fn new(cache_file: Option<PathBuf>, timings: Timings) -> Self {
        Self {
            cache_file,
            cfg: timings,
            items: Vec::new(),
            fetched_at: None,
            last_attempt_at: 0.0,
            next_refresh_at: 0.0,
            last_error: None,
            loaded: false,
            refreshing: false,
        }
    }

    pub fn load_cache(&mut self) -> bool {
        self.loaded = true;
        let Some(file) = self.cache_file.clone() else {
            return false;
        };
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(err) => {
                if err.kind() != io::ErrorKind::NotFound {
                    eprintln!("[WorldFeed] cache read failed: {err}");
                }
                return false;
            }
        };
        let data: Value = match serde_json::from_str(&text) {
            Ok(data) => data,
            Err(err) => {
                eprintln!("[WorldFeed] cache file ignored (corrupt): {err}");
                return false;
            }
        };
        let version_ok = data.get("version").and_then(Value::as_f64) == Some(CACHE_VERSION as f64);
        let items_ok = data.get("items").map(Value::is_array).unwrap_or(false);
        if !data.is_object() || !version_ok || !items_ok {
            eprintln!("[WorldFeed] cache file ignored (corrupt): unexpected shape");
            return false;
        }
        let num = |value: Option<&Value>| -> f64 {
            value
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite() && *n > 0.0)
                .unwrap_or(0.0)
        };
        let items: Vec<Value> = data
            .get("items")
            .and_then(Value::as_array)
            .map(|items| items.iter().take(MAX_ITEMS).filter_map(revive_cached_item).collect())
            .unwrap_or_default();
        self.items = items;
        self.fetched_at = Some(num(data.get("fetchedAt"))).filter(|n| *n > 0.0);
        self.last_attempt_at = num(data.get("lastAttemptAt"));
        self.next_refresh_at = num(data.get("nextRefreshAt")).min(now_ms() + self.cfg.ttl_ms);
        self.last_error = data
            .get("lastError")
            .and_then(Value::as_str)
            .filter(|text| is_error_code(text))
            .map(str::to_string);
        true
    }

    fn ensure_loaded(&mut self) {
        if !self.loaded {
            self.load_cache();
        }
    }

    pub fn persist(&self) -> bool {
        let Some(file) = &self.cache_file else {
            return true;
        };
        let body = json!({
            "version": CACHE_VERSION,
            "fetchedAt": self.fetched_at,
            "lastAttemptAt": self.last_attempt_at,
            "nextRefreshAt": self.next_refresh_at,
            "lastError": self.last_error.as_deref(),
            "items": self.items.iter().map(public_item).collect::<Vec<_>>(),
        });
        let text = serde_json::to_string(&body).unwrap_or_default();
        let tmp = PathBuf::from(format!(
            "{}.{}.{}.tmp",
            file.to_string_lossy(),
            std::process::id(),
            now_ms() as u128
        ));
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(err) = fs::write(&tmp, text) {
            eprintln!("[WorldFeed] cache write failed: {err}");
            return false;
        }
        match rename_with_retry(&tmp, file) {
            Ok(()) => true,
            Err(err) => {
                eprintln!("[WorldFeed] cache write failed: {err}");
                let _ = fs::remove_file(&tmp);
                false
            }
        }
    }

    pub fn snapshot(&self, now_ms: f64) -> Value {
        let has_items = !self.items.is_empty();
        let stale = self.last_error.is_some()
            || (has_items
                && match self.fetched_at {
                    None => true,
                    Some(fetched) => now_ms - fetched >= self.cfg.ttl_ms,
                });
        let mut map = Map::new();
        map.insert("ok".into(), json!(true));
        map.insert("items".into(), Value::Array(self.items.iter().map(public_item).collect()));
        map.insert("fetchedAt".into(), json!(self.fetched_at));
        map.insert("stale".into(), json!(stale));
        map.insert("refreshing".into(), json!(self.refreshing));
        map.insert("attribution".into(), json!(ATTRIBUTION));
        map.insert("attributionUrl".into(), json!(ATTRIBUTION_URL));
        if let Some(error) = &self.last_error {
            map.insert("error".into(), json!(error));
        }
        Value::Object(map)
    }

    fn snapshot_with_changed(&self, now_ms: f64, changed: bool) -> Value {
        let mut out = self.snapshot(now_ms);
        if let Value::Object(map) = &mut out {
            map.insert("changed".into(), json!(changed));
        }
        out
    }

    /// Only an https link that is in the cache right now may be opened.
    pub fn open(&self, url: &str) -> bool {
        if url.is_empty() || url.len() > URL_MAX {
            return false;
        }
        if safe_https_url(url).as_deref() != Some(url) {
            return false;
        }
        self.items
            .iter()
            .any(|item| item.get("url").and_then(Value::as_str) == Some(url))
    }

    /// Cache answer now; a stale answer also refreshes in the background in the
    /// JS. `force` refreshes, but not more than forceMinGapMs apart.
    pub fn get(&mut self, force: bool, now_ms: f64) -> Value {
        self.ensure_loaded();
        let clock_went_back =
            self.last_attempt_at > 0.0 && now_ms < self.last_attempt_at - self.cfg.force_min_gap_ms;
        let due = now_ms >= self.next_refresh_at || clock_went_back;
        let force_allowed =
            force && (clock_went_back || now_ms - self.last_attempt_at >= self.cfg.force_min_gap_ms);
        if !self.refreshing && (due || force_allowed) {
            let _ = self.refresh(now_ms);
        }
        // shortcut: the JS waits up to firstLoadTimeoutMs for the first items;
        // this synchronous port returns the cache snapshot immediately.
        self.snapshot(now_ms)
    }

    /// One refresh. The GDELT request needs an HTTP client that this build does
    /// not link, so it always records a network failure and backs off, exactly
    /// like the JS does when GDELT cannot be reached.
    pub fn refresh(&mut self, now_ms: f64) -> Value {
        if self.refreshing {
            return self.snapshot_with_changed(now_ms, false);
        }
        self.refreshing = true;
        self.last_attempt_at = now_ms;
        let error = FeedError::new("network", "network client not available in this build");
        self.last_error = Some(error_code(&error));
        self.next_refresh_at = now_ms + self.cfg.backoff_ms;
        self.persist();
        self.refreshing = false;
        self.snapshot_with_changed(now_ms, false)
    }

    /// The JS `_state()`: the raw state with public items.
    pub fn state(&self) -> Value {
        json!({
            "items": self.items.iter().map(public_item).collect::<Vec<_>>(),
            "fetchedAt": self.fetched_at,
            "lastAttemptAt": self.last_attempt_at,
            "nextRefreshAt": self.next_refresh_at,
            "lastError": self.last_error.as_deref(),
        })
    }
}
