// Port of FONIX-GEN1/Fonix/services/ipc-policy.js.
//
// Input validation and approval policy for the privileged IPC handlers
// (shell, filesystem, open, fetch, kill): size limits, credential-store and
// system-folder protection, dangerous-command detection, open-target
// classification and private-network blocking.
// Not ported: the Electron confirmation dialog is host-supplied here.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Map, Value};

pub const MAX_PATH: usize = 4096;
pub const MAX_COMMAND: usize = 16_000;
pub const MAX_CONTENT: usize = 50 * 1024 * 1024;
pub const POLICY_ERROR_CODE: &str = "E_STONIC_POLICY";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyError {
    pub code: &'static str,
    pub message: String,
}

impl PolicyError {
    fn new(message: impl Into<String>) -> Self {
        Self { code: POLICY_ERROR_CODE, message: message.into() }
    }
}

/// The JS `fail(message)` helper: an error tagged with E_STONIC_POLICY.
pub fn fail(message: impl Into<String>) -> PolicyError {
    PolicyError::new(message)
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PolicyError {}

pub type PolicyResult<T> = Result<T, PolicyError>;

// ── Values ────────────────────────────────────────────────────────────────

pub fn as_object<'a>(v: &'a Value, name: &str) -> PolicyResult<&'a Map<String, Value>> {
    match v {
        Value::Object(map) => Ok(map),
        _ => Err(PolicyError::new(format!("{name}: payload must be an object"))),
    }
}

/// A non-empty string within `max` chars and without NUL. `Ok(None)` when
/// absent and `optional`.
pub fn as_string(v: Option<&Value>, name: &str, max: usize, optional: bool) -> PolicyResult<Option<String>> {
    let absent = match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        _ => false,
    };
    if absent {
        return if optional {
            Ok(None)
        } else {
            Err(PolicyError::new(format!("{name} is required")))
        };
    }
    let Some(Value::String(text)) = v else {
        return Err(PolicyError::new(format!("{name} must be a string")));
    };
    if text.chars().count() > max {
        return Err(PolicyError::new(format!("{name} is too long")));
    }
    if text.contains('\0') {
        return Err(PolicyError::new(format!("{name} contains an invalid character")));
    }
    Ok(Some(text.clone()))
}

// ── Paths ─────────────────────────────────────────────────────────────────

fn normalize_components(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `path.resolve`: absolute and lexically normalized, against the cwd.
pub fn resolve_path(p: &Path) -> PathBuf {
    if p.is_absolute() {
        normalize_components(p)
    } else {
        let cwd = std::env::current_dir().unwrap_or_default();
        normalize_components(&cwd.join(p))
    }
}

fn norm(p: &Path) -> String {
    let text = p.to_string_lossy().into_owned();
    if cfg!(windows) { text.to_lowercase() } else { text }
}

pub fn is_inside(child: &Path, parent: &Path) -> bool {
    let c = norm(&resolve_path(child));
    let p = norm(&resolve_path(parent));
    if c == p {
        return true;
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let prefix = if p.ends_with(sep) { p } else { format!("{p}{sep}") };
    c.starts_with(prefix.as_str())
}

fn strip_verbatim(p: PathBuf) -> PathBuf {
    let text = p.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    p
}

/// Resolve symlinks / junctions on the deepest existing ancestor so a link
/// inside an allowed folder cannot point a write at a protected one.
pub fn real_resolve(p: &Path) -> PathBuf {
    let mut cur = resolve_path(p);
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    for _ in 0..64 {
        match fs::canonicalize(&cur) {
            Ok(real) => {
                let mut out = strip_verbatim(real);
                for part in tail.iter().rev() {
                    out.push(part);
                }
                return out;
            }
            Err(_) => {
                let Some(parent) = cur.parent() else { break };
                if parent == cur {
                    break;
                }
                if let Some(name) = cur.file_name() {
                    tail.push(name.to_os_string());
                }
                cur = parent.to_path_buf();
            }
        }
    }
    resolve_path(p)
}

fn is_drive_root(p: &Path) -> bool {
    p.parent().is_none() && p.has_root()
}

/// The Electron `app` object reduced to what the policy asks of it.
#[derive(Debug, Clone, Default)]
pub struct AppPaths {
    pub user_data_dir: Option<PathBuf>,
    pub app_path: Option<PathBuf>,
    pub resources_path: Option<PathBuf>,
}

pub fn protected_roots(app: &AppPaths) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for key in ["SystemRoot", "windir", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                roots.push(PathBuf::from(value));
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
        }
    }
    if let Some(resources) = &app.resources_path {
        roots.push(resources.clone());
    }
    if let Some(app_path) = &app.app_path {
        roots.push(app_path.clone());
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            roots.push(
                PathBuf::from(appdata)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup"),
            );
        }
    }
    roots
}

/// Folders whose contents hold credentials; neither read nor written.
pub fn secret_roots(app: &AppPaths) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = &app.user_data_dir {
        roots.push(dir.clone());
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        roots.push(PathBuf::from(home).join(".ssh"));
    }
    roots
}

/// Errors when `resolved` may not be touched by `operation`. Mutating ops are
/// barred from system/install folders; every op is barred from credentials.
pub fn assert_fs_allowed(app: &AppPaths, resolved: &Path, operation: &str) -> PolicyResult<PathBuf> {
    let real = real_resolve(resolved);
    for root in secret_roots(app) {
        if is_inside(&real, &real_resolve(&root)) {
            return Err(PolicyError::new("Access to application credential storage is blocked"));
        }
    }
    let mutating = operation != "read-dir" && operation != "read-file" && operation != "exists";
    if mutating {
        for root in protected_roots(app) {
            if is_inside(&real, &real_resolve(&root)) {
                return Err(PolicyError::new("Modifying system or application folders is blocked"));
            }
        }
        if is_drive_root(&real) {
            return Err(PolicyError::new("Refusing to modify a drive root"));
        }
    }
    Ok(real)
}

// ── Approval ─────────────────────────────────────────────────────────────

/// Native confirmation dialog owned by the main process; the renderer can't
/// forge it. Without a host dialog the action is denied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmRequest {
    pub title: String,
    pub message: String,
    pub detail: String,
}

impl ConfirmRequest {
    pub fn new(title: &str, message: &str, detail: &str) -> Self {
        Self {
            title: if title.is_empty() { "Fonix needs your approval".to_string() } else { title.to_string() },
            message: message.to_string(),
            detail: detail.chars().take(1500).collect(),
        }
    }
}

/// `dialog` returns `Some(true)` only for "Allow once"; anything else denies.
pub fn confirm_action<F: FnOnce(&ConfirmRequest) -> Option<bool>>(dialog: F, request: &ConfirmRequest) -> bool {
    matches!(dialog(request), Some(true))
}

// ── Dangerous commands ───────────────────────────────────────────────────
// The JS list is a set of regexes. With no regex crate, each one is matched
// with small word-boundary helpers that keep the same ASCII semantics.

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find_word_from(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    let mut i = from;
    while i + n.len() <= h.len() {
        if &h[i..i + n.len()] == n {
            let before = i == 0 || !is_word_char(h[i - 1]);
            let after = i + n.len() == h.len() || !is_word_char(h[i + n.len()]);
            if before && after {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn word(hay: &str, needle: &str) -> bool {
    find_word_from(hay, needle, 0).is_some()
}

fn trim_ws(s: &str) -> &str {
    s.trim_start_matches(|c: char| c.is_whitespace())
}

/// `\bword\s+rest`
fn word_ws_starts(hay: &str, word_text: &str, rest: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = find_word_from(hay, word_text, from) {
        let after = &hay[pos + word_text.len()..];
        let trimmed = trim_ws(after);
        if trimmed.len() < after.len() && trimmed.starts_with(rest) {
            return true;
        }
        from = pos + 1;
    }
    false
}

/// `\bword\s+verb\b`
fn word_ws_word(hay: &str, word_text: &str, verb: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = find_word_from(hay, word_text, from) {
        let after = &hay[pos + word_text.len()..];
        let trimmed = trim_ws(after);
        if trimmed.len() < after.len() && find_word_from(trimmed, verb, 0) == Some(0) {
            return true;
        }
        from = pos + 1;
    }
    false
}

/// `contains(needle)` where the char after `needle` must not be a word char.
fn contains_bounded(hay: &str, needle: &str) -> bool {
    let h = hay.as_bytes();
    let mut from = 0;
    while let Some(pos) = hay[from..].find(needle) {
        let start = from + pos;
        let end = start + needle.len();
        if end == h.len() || !is_word_char(h[end]) {
            return true;
        }
        from = start + 1;
    }
    false
}

/// `\brm\s+-[a-z]*r`
fn rm_recursive(hay: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = find_word_from(hay, "rm", from) {
        let after = trim_ws(&hay[pos + 2..]);
        if let Some(rest) = after.strip_prefix('-') {
            let letters: String = rest.chars().take_while(|c| c.is_ascii_lowercase()).collect();
            if letters.contains('r') {
                return true;
            }
        }
        from = pos + 1;
    }
    false
}

/// `\bdel(ete)?\s+(\/[a-z]\s+)*[^\s|&]`
fn del_command(hay: &str) -> bool {
    for word_text in ["del", "delete"] {
        let mut from = 0;
        while let Some(pos) = find_word_from(hay, word_text, from) {
            let after = &hay[pos + word_text.len()..];
            let mut rest = trim_ws(after);
            if rest.len() == after.len() {
                from = pos + 1;
                continue;
            }
            while rest.starts_with('/') && rest.len() > 2 {
                let flag = rest.as_bytes()[1];
                if !flag.is_ascii_alphabetic() {
                    break;
                }
                let after_flag = &rest[2..];
                let trimmed = trim_ws(after_flag);
                if trimmed.len() == after_flag.len() {
                    break;
                }
                rest = trimmed;
            }
            if let Some(first) = rest.chars().next() {
                if !first.is_whitespace() && first != '|' && first != '&' {
                    return true;
                }
            }
            from = pos + 1;
        }
    }
    false
}

/// `\b(reg|sc)(\.exe)?\s+(verb...)`
fn tool_verb(hay: &str, tool: &str, verbs: &[&str]) -> bool {
    let mut from = 0;
    while let Some(pos) = find_word_from(hay, tool, from) {
        let mut after_pos = pos + tool.len();
        if hay[after_pos..].starts_with(".exe") {
            after_pos += 4;
        }
        let after = &hay[after_pos..];
        let trimmed = trim_ws(after);
        if trimmed.len() < after.len() && verbs.iter().any(|verb| trimmed.starts_with(*verb)) {
            return true;
        }
        from = pos + 1;
    }
    false
}

/// `\bset-itemproperty\b.*\\(run|policies)`
fn set_itemproperty_run(hay: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = find_word_from(hay, "set-itemproperty", from) {
        let after = &hay[pos..];
        if after.contains("\\run") || after.contains("\\policies") {
            return true;
        }
        from = pos + 1;
    }
    false
}

/// `\bschtasks\b.*\/create`
fn schtasks_create(hay: &str) -> bool {
    match find_word_from(hay, "schtasks", 0) {
        Some(pos) => hay[pos..].contains("/create"),
        None => false,
    }
}

/// `\bnetsh\b.*(firewall|advfirewall)` ("advfirewall" contains "firewall")
fn netsh_firewall(hay: &str) -> bool {
    match find_word_from(hay, "netsh", 0) {
        Some(pos) => hay[pos..].contains("firewall"),
        None => false,
    }
}

/// `\b(fetcher)\b[^|]*\|\s*(runner)`
fn download_and_exec(hay: &str) -> bool {
    const FETCHERS: [&str; 8] = ["invoke-webrequest", "iwr", "invoke-restmethod", "irm", "curl", "wget", "bitsadmin", "certutil"];
    const RUNNERS: [&str; 6] = ["iex", "invoke-expression", "powershell", "cmd", "sh", "bash"];
    for fetcher in FETCHERS {
        let mut from = 0;
        while let Some(pos) = find_word_from(hay, fetcher, from) {
            let after = &hay[pos + fetcher.len()..];
            if let Some(pipe) = after.find('|') {
                let rest = trim_ws(&after[pipe + 1..]);
                if RUNNERS.iter().any(|runner| rest.starts_with(*runner)) {
                    return true;
                }
            }
            from = pos + 1;
        }
    }
    false
}

/// `\bstart-process\b.*-verb\s+runas`
fn start_process_runas(hay: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = find_word_from(hay, "start-process", from) {
        let after = &hay[pos..];
        let mut verb_from = 0;
        while let Some(verb) = after[verb_from..].find("-verb") {
            let at = verb_from + verb;
            let rest = trim_ws(&after[at + 5..]);
            if rest.starts_with("runas") {
                return true;
            }
            verb_from = at + 1;
        }
        from = pos + 1;
    }
    false
}

pub fn is_dangerous_command(command: &str) -> bool {
    let c = command.to_lowercase();
    word(&c, "remove-item")
        || word_ws_starts(&c, "ri", "-r")
        || rm_recursive(&c)
        || word(&c, "rmdir")
        || word_ws_starts(&c, "rd", "/s")
        || del_command(&c)
        || word(&c, "erase")
        || word(&c, "format")
        || word(&c, "diskpart")
        || word(&c, "clear-disk")
        || word_ws_starts(&c, "cipher", "/w")
        || tool_verb(&c, "reg", &["delete", "add", "import", "load"])
        || set_itemproperty_run(&c)
        || word(&c, "shutdown")
        || word(&c, "restart-computer")
        || word(&c, "stop-computer")
        || word(&c, "bcdedit")
        || word(&c, "vssadmin")
        || word(&c, "wbadmin")
        || word(&c, "takeown")
        || word(&c, "icacls")
        || word_ws_word(&c, "net", "user")
        || word_ws_word(&c, "net", "localgroup")
        || schtasks_create(&c)
        || tool_verb(&c, "sc", &["create", "delete", "config"])
        || netsh_firewall(&c)
        || word(&c, "set-mppreference")
        || word(&c, "disable-windowsoptionalfeature")
        || contains_bounded(&c, "-encodedcommand")
        || contains_bounded(&c, "-enc")
        || word(&c, "iex")
        || word(&c, "invoke-expression")
        || download_and_exec(&c)
        || word(&c, "stop-process")
        || word(&c, "taskkill")
        || word(&c, "kill")
        || start_process_runas(&c)
}

// ── Open targets ─────────────────────────────────────────────────────────

const EXECUTABLE_EXT: [&str; 23] = [
    ".exe", ".com", ".bat", ".cmd", ".ps1", ".psm1", ".vbs", ".vbe", ".js", ".jse", ".wsf", ".wsh",
    ".msi", ".msp", ".scr", ".lnk", ".hta", ".jar", ".reg", ".cpl", ".dll", ".appx", ".msix",
];

fn looks_like_scheme(target: &str) -> bool {
    let bytes = target.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    let mut i = 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b':' {
            return i >= 2;
        }
        if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.') {
            return false;
        }
        i += 1;
    }
    false
}

fn looks_like_drive_path(target: &str) -> bool {
    let b = target.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn split_scheme(target: &str) -> Option<(&str, &str)> {
    let bytes = target.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    for (i, b) in bytes.iter().enumerate().skip(1) {
        if *b == b':' {
            return Some((&target[..i], &target[i + 1..]));
        }
        if !(b.is_ascii_alphanumeric() || *b == b'+' || *b == b'-' || *b == b'.') {
            return None;
        }
    }
    None
}

fn has_http_authority(rest: &str) -> bool {
    let Some(rest) = rest.strip_prefix("//") else {
        return false;
    };
    let authority = rest.split(|c: char| c == '/' || c == '?' || c == '#').next().unwrap_or("");
    !authority.rsplit('@').next().unwrap_or("").is_empty()
}

/// shortcut: no WHATWG URL normalization (host case, default ports,
/// percent-encoding); scheme is lowercased and a bare host gets a `/`.
fn normalize_web_target(scheme: &str, rest: &str) -> String {
    if scheme == "http" || scheme == "https" {
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        let split = rest.find(|c: char| c == '/' || c == '?' || c == '#').unwrap_or(rest.len());
        let authority = &rest[..split];
        let tail = &rest[split..];
        let mut out = format!("{scheme}://{authority}");
        if tail.is_empty() {
            out.push('/');
        } else if !tail.starts_with('/') {
            out.push('/');
            out.push_str(tail);
        } else {
            out.push_str(tail);
        }
        out
    } else {
        format!("{scheme}:{rest}")
    }
}

fn extension_lower(target: &str) -> String {
    let base = target.rsplit(|c: char| c == '/' || c == '\\').next().unwrap_or(target);
    match base.rfind('.') {
        None | Some(0) => String::new(),
        Some(index) => base[index..].to_ascii_lowercase(),
    }
}

/// Classify a system-open target as `{ kind: "web"|"file"|"blocked", target, risky }`.
pub fn classify_open_target(raw: Option<&Value>) -> PolicyResult<Value> {
    let target = as_string(raw, "target", 2048, false)?.unwrap_or_default();
    if looks_like_scheme(&target) && !looks_like_drive_path(&target) {
        let Some((scheme, rest)) = split_scheme(&target) else {
            return Ok(json!({ "kind": "blocked", "target": target }));
        };
        let scheme = scheme.to_ascii_lowercase();
        let is_http = scheme == "http" || scheme == "https";
        if is_http && !has_http_authority(rest) {
            return Ok(json!({ "kind": "blocked", "target": target }));
        }
        if is_http || scheme == "mailto" || scheme == "tel" {
            return Ok(json!({ "kind": "web", "target": normalize_web_target(&scheme, rest), "risky": false }));
        }
        // file:, javascript:, ms-*:, custom handlers
        return Ok(json!({ "kind": "blocked", "target": target }));
    }
    let ext = extension_lower(&target);
    let risky = EXECUTABLE_EXT.contains(&ext.as_str());
    Ok(json!({ "kind": "file", "target": target, "risky": risky }))
}

// ── Network ──────────────────────────────────────────────────────────────

fn parse_ipv4(text: &str) -> Option<[u32; 4]> {
    let parts: Vec<&str> = text.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut out = [0u32; 4];
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out[i] = part.parse().ok()?;
    }
    Some(out)
}

pub fn is_private_host(hostname: &str) -> bool {
    let h = hostname
        .trim_matches(|c: char| c == '[' || c == ']')
        .to_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") || h.ends_with(".internal") {
        return true;
    }
    if h.contains(':') {
        if h == "::1" || h == "::" || h.starts_with("fe80:") || h.starts_with("fc") || h.starts_with("fd") {
            return true;
        }
        // IPv4-mapped (::ffff:7f00:1 or ::ffff:127.0.0.1): judge the IPv4 part.
        if let Some(rest) = h.strip_prefix("::ffff:") {
            if let Some(ip) = parse_ipv4(rest) {
                return is_private_host(&format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]));
            }
            let parts: Vec<&str> = rest.split(':').collect();
            if parts.len() == 2 {
                if let (Ok(hi), Ok(lo)) = (u32::from_str_radix(parts[0], 16), u32::from_str_radix(parts[1], 16)) {
                    return is_private_host(&format!("{}.{}.{}.{}", hi >> 8, hi & 255, lo >> 8, lo & 255));
                }
            }
        }
        return false;
    }
    if let Some([a, b, _, _]) = parse_ipv4(&h) {
        return a == 0
            || a == 10
            || a == 127
            || (a == 169 && b == 254)
            || (a == 172 && (16..=31).contains(&b))
            || (a == 192 && b == 168)
            || (a == 100 && (64..=127).contains(&b));
    }
    false
}

/// http-fetch is for public web resources: no loopback / LAN / metadata hosts.
pub fn assert_public_http_url(raw: Option<&Value>) -> PolicyResult<String> {
    let text = as_string(raw, "url", 4096, false)?.unwrap_or_default();
    let Some((scheme, rest)) = split_scheme(&text) else {
        return Err(PolicyError::new("Invalid URL"));
    };
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(PolicyError::new("Only http(s) URLs are allowed"));
    }
    let Some(after_slashes) = rest.strip_prefix("//") else {
        return Err(PolicyError::new("Invalid URL"));
    };
    let authority = after_slashes.split(|c: char| c == '/' || c == '?' || c == '#').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let hostname = if let Some(stripped) = host_port.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if hostname.is_empty() {
        return Err(PolicyError::new("Invalid URL"));
    }
    if is_private_host(hostname) {
        return Err(PolicyError::new("Requests to local or private network addresses are blocked"));
    }
    let tail = &after_slashes[authority.len()..];
    Ok(normalize_web_target(&scheme, &format!("//{authority}{tail}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    #[test]
    fn private_hosts_are_recognised() {
        for host in ["localhost", "127.0.0.1", "10.1.2.3", "192.168.1.5", "172.20.0.1", "169.254.169.254", "::1", "fd00::1"] {
            assert!(is_private_host(host), "{host}");
        }
        for host in ["example.com", "8.8.8.8", "104.16.0.1"] {
            assert!(!is_private_host(host), "{host}");
        }
    }

    #[test]
    fn http_fetch_only_accepts_public_http_urls() {
        let ok = assert_public_http_url(Some(&json!("https://example.com/a?b=1"))).unwrap();
        assert!(ok.starts_with("https://example.com/a?b=1"), "{ok}");
        for bad in [
            "http://localhost:45678/",
            "http://127.0.0.1/",
            "http://169.254.169.254/latest/meta-data",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
        ] {
            assert!(assert_public_http_url(Some(&json!(bad))).is_err(), "{bad}");
        }
    }

    #[test]
    fn open_targets_classify_by_scheme_and_extension() {
        let kind = |target: &str| classify_open_target(Some(&json!(target))).unwrap()["kind"].clone();
        let risky = |target: &str| classify_open_target(Some(&json!(target))).unwrap()["risky"].clone();
        assert_eq!(kind("https://example.com"), json!("web"));
        assert_eq!(kind("file:///C:/Windows/win.ini"), json!("blocked"));
        assert_eq!(kind("javascript:alert(1)"), json!("blocked"));
        assert_eq!(risky(r"C:\tools\setup.exe"), json!(true));
        assert_eq!(risky(r"C:\notes\readme.txt"), json!(false));
    }

    #[test]
    fn credential_store_is_refused() {
        let user_data = temp("fonix-policy-userdata");
        let app = AppPaths { user_data_dir: Some(user_data.clone()), ..Default::default() };
        let inside = user_data.join("supabase-session.json");
        let err = assert_fs_allowed(&app, &inside, "read-file").unwrap_err();
        assert!(err.message.contains("credential storage"), "{}", err.message);
        let nested = user_data.join("nested").join("key.json");
        let err = assert_fs_allowed(&app, &nested, "write-file").unwrap_err();
        assert!(err.message.contains("credential storage"), "{}", err.message);
    }

    #[test]
    fn ordinary_documents_stay_readable_and_writable() {
        let app = AppPaths { user_data_dir: Some(temp("fonix-policy-userdata")), ..Default::default() };
        let file = temp("fonix-policy-docs").join("notes.md");
        assert!(assert_fs_allowed(&app, &file, "read-file").is_ok());
        assert!(assert_fs_allowed(&app, &file, "write-file").is_ok());
    }

    #[test]
    fn mutating_the_installation_is_refused_but_reading_is_not() {
        let app_root = temp("fonix-policy-app");
        let app = AppPaths { app_path: Some(app_root.clone()), ..Default::default() };
        let file = app_root.join("resources").join("app.asar");
        let err = assert_fs_allowed(&app, &file, "write-file").unwrap_err();
        assert!(err.message.contains("system or application folders"), "{}", err.message);
        assert!(assert_fs_allowed(&app, &file, "read-file").is_ok());
    }
}
