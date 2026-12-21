// Rust side of the phone PWA (FONIX-GEN1/Fonix/pwa).
//
// The PWA itself is browser code and stays exactly as it was; what the Electron
// app never had in this folder was a server, so this module serves the copied
// files over loopback HTTP. The files are embedded at compile time, so the
// server works the same from a dev run and a packaged build, and a request can
// only ever reach one of the known assets (no path handling, no traversal).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

const PWA_PORT: u16 = 45679;

const INDEX_HTML: &str = include_str!("../pwa/index.html");
const APP_JS: &str = include_str!("../pwa/app.js");
const STYLE_CSS: &str = include_str!("../pwa/style.css");
const SW_JS: &str = include_str!("../pwa/sw.js");
const MANIFEST_JSON: &str = include_str!("../pwa/manifest.json");
const LOGO_PNG: &[u8] = include_bytes!("../pwa/logo.png");
const LOGO_BACKUP_PNG: &[u8] = include_bytes!("../pwa/logo_backup.png");
const ICON_192_PNG: &[u8] = include_bytes!("../pwa/icon-192.png");
const ICON_512_PNG: &[u8] = include_bytes!("../pwa/icon-512.png");

/// Starts the PWA server on 127.0.0.1 and returns the port it got.
/// Loopback only: the remote-control transport is retired, so nothing needs
/// to be reachable from the phone yet.
pub fn start() -> Option<u16> {
    let listener = TcpListener::bind(("127.0.0.1", PWA_PORT))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .ok()?;
    let port = listener.local_addr().ok()?.port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            std::thread::spawn(move || handle(stream));
        }
    });
    Some(port)
}

fn handle(mut stream: TcpStream) {
    let mut buf = [0u8; 4096];
    let Ok(n) = stream.read(&mut buf) else { return };
    let request = String::from_utf8_lossy(&buf[..n]);
    let first = request.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let head_only = method == "HEAD";

    if method != "GET" && !head_only {
        respond(&mut stream, 405, "text/plain", b"Method Not Allowed", head_only);
        return;
    }

    let path = target.split(['?', '#']).next().unwrap_or("/");
    let path = match path.strip_prefix("/pwa") {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest,
        _ => path,
    };
    let path = if path.is_empty() || path == "/" { "/index.html" } else { path };

    match asset(path) {
        Some((mime, body)) => respond(&mut stream, 200, mime, body, head_only),
        None => respond(&mut stream, 404, "text/plain", b"Not Found", head_only),
    }
}

fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match path {
        "/index.html" => ("text/html; charset=utf-8", INDEX_HTML.as_bytes()),
        "/app.js" => ("text/javascript; charset=utf-8", APP_JS.as_bytes()),
        "/style.css" => ("text/css; charset=utf-8", STYLE_CSS.as_bytes()),
        "/sw.js" => ("text/javascript; charset=utf-8", SW_JS.as_bytes()),
        "/manifest.json" => ("application/manifest+json", MANIFEST_JSON.as_bytes()),
        "/logo.png" => ("image/png", LOGO_PNG),
        "/logo_backup.png" => ("image/png", LOGO_BACKUP_PNG),
        "/icon-192.png" => ("image/png", ICON_192_PNG),
        "/icon-512.png" => ("image/png", ICON_512_PNG),
        _ => return None,
    })
}

fn respond(stream: &mut TcpStream, status: u16, mime: &str, body: &[u8], head_only: bool) {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    if !head_only {
        let _ = stream.write_all(body);
    }
    let _ = stream.flush();
}
