// Port of FONIX-GEN1/Fonix/services/static-server.js.
//
// Static file handler for the local HTTP server: decoding, traversal guard,
// MIME, SPA fallback, Range and ETag/304, with byte responses instead of
// streams. Electron's stonic-media:// registration is not ported.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

pub const MEDIA_SCHEME: &str = "stonic-media";
const MAX_URL_LENGTH: usize = 2048;

pub struct StaticResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl StaticResponse {
    fn new(status: u16) -> Self {
        Self { status, headers: Vec::new(), body: Vec::new() }
    }

    fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_string(), value.into()));
        self
    }

    fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub struct StaticServer {
    dist_path: PathBuf,
    media_dir: PathBuf,
}

impl StaticServer {
    pub fn new(dist_path: impl Into<PathBuf>, media_dir: impl Into<PathBuf>) -> Self {
        Self { dist_path: dist_path.into(), media_dir: media_dir.into() }
    }

    /// GET/HEAD handler. `headers` is the request header object (lowercase
    /// names, like Node's `req.headers`).
    pub fn handle(&self, method: &str, url: &str, headers: &Value) -> StaticResponse {
        let head_only = method == "HEAD";
        // Read-only server: nothing else is ever needed, and long URLs are abuse.
        if method != "GET" && !head_only {
            return StaticResponse::new(405).with_header("Allow", "GET, HEAD");
        }
        if url.len() > MAX_URL_LENGTH {
            return StaticResponse::new(414);
        }
        // 1. Decode URL to handle spaces (%20) and special characters.
        let decoded = decode_uri(url);
        // 2. Strip query parameters.
        let parsed = decoded.split('?').next().unwrap_or("");
        if parsed.contains('\0') {
            return StaticResponse::new(400);
        }

        let is_media_route = parsed.starts_with("/videos/");
        let root = if is_media_route { &self.media_dir } else { &self.dist_path };
        let relative = if is_media_route {
            &parsed["/videos/".len()..]
        } else if parsed == "/" {
            "index.html"
        } else {
            parsed.trim_start_matches('/')
        };
        // Security: each root guards its own tree; `..` never escapes it.
        let Some(file_path) = safe_join(root, relative) else {
            return StaticResponse::new(403).with_body(b"Forbidden".to_vec());
        };

        let content_type = mime_type(&file_path);
        let media_type = content_type.starts_with("video/") || content_type.starts_with("audio/");
        let metadata = match fs::metadata(&file_path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return self.missing(is_media_route, head_only),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return self.missing(is_media_route, head_only)
            }
            Err(err) => {
                return StaticResponse::new(500)
                    .with_body(format!("Server Error: {}", io_code(&err)).into_bytes())
            }
        };
        let total = metadata.len();

        // Support HTTP Range Requests for streaming media (like MP4).
        if let (Some(range), true) = (request_header(headers, "range"), media_type) {
            let Ok((start, end)) = parse_range(range, total) else {
                return StaticResponse::new(416)
                    .with_header("Content-Range", format!("bytes */{total}"));
            };
            let chunk = end - start + 1;
            let mut response = StaticResponse::new(206)
                .with_header("Content-Range", format!("bytes {start}-{end}/{total}"))
                .with_header("Accept-Ranges", "bytes")
                .with_header("Content-Length", chunk.to_string())
                .with_header("Content-Type", content_type);
            if !head_only {
                response.body = read_range(&file_path, start, chunk).unwrap_or_default();
            }
            return response;
        }

        if media_type {
            // Media without a Range header (the player's very first request).
            let mut response = StaticResponse::new(200)
                .with_header("Content-Type", content_type)
                .with_header("Content-Length", total.to_string())
                .with_header("Accept-Ranges", "bytes");
            if !head_only {
                // shortcut: whole file in memory instead of a stream.
                response.body = fs::read(&file_path).unwrap_or_default();
            }
            return response;
        }

        // Standard file delivery: Vite's hashed /assets/ could be cached hard,
        // but this build is edited in place, so everything revalidates.
        let etag = format!("W/\"{:x}-{:x}\"", total, mtime_ms(&metadata));
        let mut response = StaticResponse::new(200)
            .with_header("Content-Type", content_type)
            .with_header("ETag", etag.clone())
            .with_header("Cache-Control", "no-cache");
        if request_header(headers, "if-none-match") == Some(etag.as_str()) {
            response.status = 304;
            return response;
        }
        response.headers.push(("Content-Length".to_string(), total.to_string()));
        if !head_only {
            // shortcut: whole file in memory instead of a stream.
            response.body = fs::read(&file_path).unwrap_or_default();
        }
        response
    }

    fn missing(&self, is_media: bool, head_only: bool) -> StaticResponse {
        // A missing media file is a plain 404: handing the SPA's index.html to
        // a <video> element only turns it into an unreadable-format error.
        if is_media {
            return StaticResponse::new(404).with_body(b"Not Found".to_vec());
        }
        match fs::read(self.dist_path.join("index.html")) {
            Ok(content) => {
                let mut response = StaticResponse::new(200)
                    .with_header("Content-Type", "text/html")
                    .with_header("Cache-Control", "no-cache");
                if !head_only {
                    response.body = content;
                }
                response
            }
            Err(_) => StaticResponse::new(500).with_body(b"Server Error".to_vec()),
        }
    }
}

/// createStaticHandler({ distPath, getMediaDir }): resolve the media dir first.
pub fn create_static_handler(
    dist_path: impl Into<PathBuf>,
    media_dir: impl Into<PathBuf>,
) -> StaticServer {
    StaticServer::new(dist_path, media_dir)
}

/// stonic-media://local/videos/<name> (or /<name>) -> file in the media dir.
/// Range requests are forwarded by the real protocol handler; here only the
/// mapping and the two guards are kept.
pub fn media_url_to_path(url: &str, media_dir: &Path) -> Result<PathBuf, u16> {
    let (scheme, rest) = url.split_once("://").ok_or(404u16)?;
    if !scheme.eq_ignore_ascii_case(MEDIA_SCHEME) {
        return Err(404);
    }
    let pathname = match rest.find('/') {
        Some(index) => &rest[index..],
        None => "/",
    };
    let pathname = pathname.split(['?', '#']).next().unwrap_or("");
    let decoded = percent_decode(pathname).ok_or(404u16)?;
    let mut relative = decoded.trim_start_matches('/');
    if let Some(stripped) = relative.strip_prefix("videos/") {
        relative = stripped;
    }
    if relative.is_empty() {
        return Err(403);
    }
    let file = safe_join(media_dir, relative).ok_or(403u16)?;
    if !fs::metadata(&file).map(|m| m.is_file()).unwrap_or(false) {
        return Err(404);
    }
    Ok(file)
}

/// Electron `protocol.registerSchemesAsPrivileged`: belongs to the Tauri
/// builder in this host, not to a service module.
pub fn register_media_scheme() -> Result<(), String> {
    Err(format!(
        "Electron protocol registration is not available in this host; register the {} scheme with the Tauri builder",
        MEDIA_SCHEME
    ))
}

/// Electron `protocol.handle`: same reason as register_media_scheme.
pub fn register_media_protocol(_media_dir: &Path) -> Result<(), String> {
    Err("Electron protocol handlers are not available in this host; use the Tauri protocol API"
        .to_string())
}

fn mime_type(file: &Path) -> &'static str {
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html",
        "js" => "application/javascript",
        "css" => "text/css",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        "task" => "application/octet-stream",
        _ => "application/octet-stream",
    }
}

fn request_header<'a>(headers: &'a Value, name: &str) -> Option<&'a str> {
    headers
        .as_object()?
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| value.as_str())
}

fn mtime_ms(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn io_code(err: &std::io::Error) -> &'static str {
    match err.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        _ => "EIO",
    }
}

fn read_range(file: &Path, start: u64, length: u64) -> Option<Vec<u8>> {
    let mut handle = fs::File::open(file).ok()?;
    handle.seek(SeekFrom::Start(start)).ok()?;
    let mut buffer = Vec::new();
    handle.take(length).read_to_end(&mut buffer).ok()?;
    Some(buffer)
}

/// parseInt-like: an optional sign and the leading digits, else None.
fn js_parse_int(text: &str) -> Option<i64> {
    let mut chars = text.trim_start().chars();
    let mut sign = 1i64;
    let mut digits = String::new();
    match chars.next() {
        Some('-') => sign = -1,
        Some('+') => {}
        Some(c) if c.is_ascii_digit() => digits.push(c),
        _ => return None,
    }
    for c in chars {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            break;
        }
    }
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i64>().ok().map(|n| sign * n)
}

fn parse_range(range: &str, total: u64) -> Result<(u64, u64), ()> {
    let spec = range.replacen("bytes=", "", 1);
    let mut parts = spec.split('-');
    let start = js_parse_int(parts.next().unwrap_or("")).ok_or(())?;
    let end = match parts.next() {
        Some(text) if !text.is_empty() => js_parse_int(text).ok_or(())?,
        _ => total as i64 - 1,
    };
    if start < 0 || end < 0 || start > end || start >= total as i64 || end >= total as i64 {
        return Err(());
    }
    Ok((start as u64, end as u64))
}

fn safe_join(root: &Path, relative: &str) -> Option<PathBuf> {
    let root = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(root)
    };
    let mut out = root;
    let mut depth = 0usize;
    for part in relative.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return None;
                }
                out.pop();
                depth -= 1;
            }
            _ => {
                // A drive or stream prefix would reset the path on Windows.
                if cfg!(windows) && part.contains(':') {
                    return None;
                }
                out.push(part);
                depth += 1;
            }
        }
    }
    Some(out)
}

fn decode_uri(input: &str) -> String {
    // On a decode error the JS keeps the original URL and carries on.
    percent_decode(input).unwrap_or_else(|| input.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir() -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fonix-static-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mime_types_by_extension() {
        assert_eq!(mime_type(Path::new("a/index.html")), "text/html");
        assert_eq!(mime_type(Path::new("a/B.MP4")), "video/mp4");
        assert_eq!(mime_type(Path::new("a/model.task")), "application/octet-stream");
        assert_eq!(mime_type(Path::new("a/unknown.zzz")), "application/octet-stream");
    }

    #[test]
    fn traversal_never_escapes_the_root() {
        let root = temp_dir();
        assert_eq!(safe_join(&root, "a/b.txt"), Some(root.join("a").join("b.txt")));
        assert_eq!(safe_join(&root, "a/../b.txt"), Some(root.join("b.txt")));
        assert_eq!(safe_join(&root, "../secret"), None);
        assert_eq!(safe_join(&root, "a/../../secret"), None);
    }

    #[test]
    fn ranges_are_validated() {
        assert_eq!(parse_range("bytes=0-4", 10), Ok((0, 4)));
        assert_eq!(parse_range("bytes=5-", 10), Ok((5, 9)));
        assert_eq!(parse_range("bytes=0-9", 10), Ok((0, 9)));
        assert_eq!(parse_range("bytes=5-10", 10), Err(()));
        assert_eq!(parse_range("bytes=9-5", 10), Err(()));
        assert_eq!(parse_range("bytes=abc", 10), Err(()));
        assert_eq!(parse_range("bytes=0-0", 0), Err(()));
    }

    #[test]
    fn files_are_served_with_etag_and_304() {
        let root = temp_dir();
        fs::write(root.join("index.html"), "<h1>hi</h1>").unwrap();
        let server = StaticServer::new(root.clone(), root.clone());

        let first = server.handle("GET", "/", &json!({}));
        assert_eq!(first.status, 200);
        assert_eq!(first.header("Content-Type"), Some("text/html"));
        assert_eq!(first.header("Cache-Control"), Some("no-cache"));
        assert_eq!(first.body, b"<h1>hi</h1>".to_vec());
        let etag = first.header("ETag").unwrap().to_string();

        let second = server.handle("GET", "/", &json!({ "if-none-match": etag }));
        assert_eq!(second.status, 304);
        assert!(second.body.is_empty());
    }

    #[test]
    fn unknown_routes_fall_back_to_the_spa_shell() {
        let root = temp_dir();
        fs::write(root.join("index.html"), "shell").unwrap();
        let server = StaticServer::new(root.clone(), root.clone());
        let response = server.handle("GET", "/some/route?x=1", &json!({}));
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"shell".to_vec());
    }

    #[test]
    fn missing_shell_is_a_500_and_missing_media_a_404() {
        let root = temp_dir();
        let server = StaticServer::new(root.clone(), root.clone());
        assert_eq!(server.handle("GET", "/nope", &json!({})).status, 500);
        assert_eq!(server.handle("GET", "/videos/nope.mp4", &json!({})).status, 404);
    }

    #[test]
    fn traversal_requests_are_forbidden() {
        let root = temp_dir();
        let server = StaticServer::new(root.clone(), root.clone());
        assert_eq!(server.handle("GET", "/..%2Fsecret", &json!({})).status, 403);
    }

    #[test]
    fn media_range_requests_return_206() {
        let root = temp_dir();
        fs::write(root.join("clip.mp4"), b"hello world").unwrap();
        let server = StaticServer::new(root.clone(), root.clone());
        let response = server.handle("GET", "/videos/clip.mp4", &json!({ "range": "bytes=0-4" }));
        assert_eq!(response.status, 206);
        assert_eq!(response.header("Content-Range"), Some("bytes 0-4/11"));
        assert_eq!(response.header("Accept-Ranges"), Some("bytes"));
        assert_eq!(response.body, b"hello".to_vec());

        let bad = server.handle("GET", "/videos/clip.mp4", &json!({ "range": "bytes=0-99" }));
        assert_eq!(bad.status, 416);
        assert_eq!(bad.header("Content-Range"), Some("bytes */11"));
    }

    #[test]
    fn methods_other_than_get_and_head_are_405() {
        let root = temp_dir();
        let server = StaticServer::new(root.clone(), root.clone());
        let response = server.handle("POST", "/", &json!({}));
        assert_eq!(response.status, 405);
        assert_eq!(response.header("Allow"), Some("GET, HEAD"));
    }

    #[test]
    fn media_urls_map_into_the_media_dir() {
        let root = temp_dir();
        fs::write(root.join("walkthrough.mp4"), b"x").unwrap();
        assert_eq!(
            media_url_to_path("stonic-media://local/videos/walkthrough.mp4", &root),
            Ok(root.join("walkthrough.mp4"))
        );
        assert_eq!(
            media_url_to_path("stonic-media://local/walkthrough.mp4", &root),
            Ok(root.join("walkthrough.mp4"))
        );
        assert_eq!(media_url_to_path("stonic-media://local/videos/../x", &root), Err(403));
        assert_eq!(media_url_to_path("stonic-media://local/videos/none.mp4", &root), Err(404));
    }
}
