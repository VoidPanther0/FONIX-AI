// Port of FONIX-GEN1/Fonix/services/frame-guard.js.
//
// The Visual Hub frame guard: blocks sub-frame navigations from opaque "null"
// origin frames, and the IPC sender trust check. Not ported: the ipcMain patch -
// `IpcSenderGuard` is for the Tauri dispatcher; URL parsing is minimal.

use std::path::PathBuf;

/// A frame chain: entry 0 is the frame itself, the last entry is the top
/// window. This mirrors walking `frame.parent` up to the root.
pub fn is_hub_page_frame(origins: &[&str]) -> bool {
    let Some((frame, ancestors)) = origins.split_first() else { return false };
    if *frame != "null" {
        return false;
    }
    for (i, origin) in ancestors.iter().enumerate() {
        if i + 1 == ancestors.len() {
            // Reached the top window: this is a page under the app.
            return true;
        }
        if *origin != "null" {
            return false;
        }
    }
    false
}

/// The app's own top window: no parent, and a real (not "null") origin. The
/// `will-navigate` guard keeps the top frame from leaving the app, so this
/// identifies navigations the app itself started.
pub fn is_app_top_frame(origins: &[&str]) -> bool {
    origins.len() == 1 && origins[0] != "null"
}

/// One `will-frame-navigate` event.
#[derive(Clone, Debug, Default)]
pub struct FrameNavigation {
    pub is_main_frame: bool,
    pub url: String,
    /// Origin chain of `event.frame` (see `is_hub_page_frame`).
    pub frame: Vec<String>,
    /// Origin chain of `event.initiator`.
    pub initiator: Vec<String>,
}

fn as_refs(chain: &[String]) -> Vec<&str> {
    chain.iter().map(String::as_str).collect()
}

/// `true` = block the navigation.
pub fn should_block_frame_navigation(event: &FrameNavigation) -> bool {
    if event.is_main_frame {
        return false;
    }
    if event.url.starts_with("about:") {
        return false;
    }
    let initiator = as_refs(&event.initiator);
    if is_app_top_frame(&initiator) {
        return false;
    }
    is_hub_page_frame(&as_refs(&event.frame)) || is_hub_page_frame(&initiator)
}

// ── IPC sender guard ───────────────────────────────────────────────────────

/// `installIpcSenderGuard` patched `ipcMain.handle/on/once`. Tauri has no such
/// object, so nothing can be installed from here; the dispatcher must call
/// `IpcSenderGuard::is_trusted` itself.
pub fn install_ipc_sender_guard() -> Result<(), &'static str> {
    Err("ipcMain is not available in Tauri; use IpcSenderGuard in the dispatcher")
}

/// Only the app's own top frame may reach privileged channels:
/// `http://127.0.0.1:<ui_port>` or the exact index.html fallback file.
#[derive(Clone, Debug)]
pub struct IpcSenderGuard {
    ui_port: u16,
    ui_file: Option<PathBuf>,
}

impl IpcSenderGuard {
    /// Create it after the UI port is known (the JS uses a getter for the same reason).
    pub fn new(ui_port: u16, ui_file: Option<PathBuf>) -> Self {
        Self { ui_port, ui_file }
    }

    /// `sender_url` = `event.senderFrame.url`, `has_parent` = it has a parent frame.
    pub fn is_trusted(&self, sender_url: &str, has_parent: bool) -> bool {
        if has_parent {
            return false; // top frames only
        }
        if sender_url.starts_with("file://") {
            let Some(expected) = self.ui_file.as_deref() else { return false };
            let actual = std::path::absolute(file_url_to_path(sender_url))
                .unwrap_or_else(|_| file_url_to_path(sender_url));
            let expected = std::path::absolute(expected).unwrap_or_else(|_| expected.to_path_buf());
            return if cfg!(windows) {
                actual.to_string_lossy().to_lowercase() == expected.to_string_lossy().to_lowercase()
            } else {
                actual == expected
            };
        }
        match http_host_port(sender_url) {
            Some((host, port)) => host == "127.0.0.1" && port == self.ui_port,
            None => false,
        }
    }
}

/// shortcut: minimal URL parsing (no full WHATWG normalization); enough for
/// the two shapes the app produces: http://127.0.0.1:port/... and file:///....
fn http_host_port(raw: &str) -> Option<(String, u16)> {
    let scheme_end = raw.find("://")?;
    if !raw[..scheme_end].eq_ignore_ascii_case("http") {
        return None;
    }
    let rest = &raw[scheme_end + 3..];
    let authority = rest.split(|c| c == '/' || c == '?' || c == '#').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.is_empty() {
        return None;
    }
    // IPv6 like [::1]:5173.
    if let Some(close) = host_port.find(']') {
        let host = host_port[..=close].to_string();
        let port = host_port[close + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(0);
        return Some((host, port));
    }
    match host_port.rsplit_once(':') {
        Some((host, port)) => Some((host.to_ascii_lowercase(), port.parse().ok()?)),
        None => Some((host_port.to_ascii_lowercase(), 0)),
    }
}

fn file_url_to_path(raw: &str) -> PathBuf {
    let rest = raw.strip_prefix("file://").unwrap_or(raw);
    let decoded = percent_decode(rest);
    #[cfg(windows)]
    {
        let text = decoded.replace('/', "\\");
        if let Some(local) = text.strip_prefix('\\') {
            PathBuf::from(local)
        } else {
            // file://server/share -> \\server\share
            PathBuf::from(format!("\\\\{text}"))
        }
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(decoded)
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
