// Port of FONIX-GEN1/Fonix/services/staged-updater.js.
//
// The standalone half of the staged Windows updater: version ordering,
// manifest validation with the path-traversal guard, atomic JSON writes,
// hard-link identity checks, swap.log parsing and the post-boot sweep.
// Downloading, hashing and starting the swap helper are not ported.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

pub const FEED_FILE: &str = "staged/latest.json";
pub const READY_MARKER: &str = ".stonic-staged.json";
pub const RELEASES_URL: &str = "https://github.com/VoidPanther0/Stonic-V2/releases/latest";
pub const PCT_INVENTORY_END: u32 = 4;
pub const PCT_LINK_END: u32 = 10;
pub const PCT_DOWNLOAD_END: u32 = 82;

const PREFIX: &str = "[Staged Updater]";

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// `parseInt(n, 10) || 0`: leading integer of the string, 0 when there is none.
fn parse_js_int(text: &str) -> f64 {
    let text = text.trim_start();
    let bytes = text.as_bytes();
    let mut end = 0;
    if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
        end += 1;
    }
    let digits_start = end;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == digits_start {
        return 0.0;
    }
    text[..end].parse::<f64>().unwrap_or(0.0)
}

/// Strictly newer wins; equal is not newer and older is a refused downgrade.
pub fn is_newer_version(remote: &str, local: &str) -> bool {
    let pa: Vec<f64> = remote.split('.').map(parse_js_int).collect();
    let pb: Vec<f64> = local.split('.').map(parse_js_int).collect();
    for i in 0..pa.len().max(pb.len()) {
        let a = pa.get(i).copied().unwrap_or(0.0);
        let b = pb.get(i).copied().unwrap_or(0.0);
        if a > b {
            return true;
        }
        if a < b {
            return false;
        }
    }
    false
}

/// Turn a manifest path into one guaranteed to stay inside `root`.
/// Absolute paths, drive letters, UNC paths and `..` escapes are refused.
pub fn safe_join(root: &Path, relative: &str) -> Option<PathBuf> {
    if relative.is_empty() || relative.contains('\0') {
        return None;
    }
    if relative.starts_with('/') || relative.starts_with('\\') {
        return None;
    }
    let bytes = relative.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return None;
    }
    // path.normalize: collapse `.` and `x/..`, keep a leading `..` so it fails.
    let mut parts: Vec<&str> = Vec::new();
    for seg in relative.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().map(|p| *p != "..").unwrap_or(false) {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if parts.iter().any(|p| *p == "..") {
        return None;
    }
    // Windows silently drops trailing dots and spaces from a component, so
    // ".. " would become "..": refuse those names after normalization.
    if cfg!(windows)
        && parts
            .iter()
            .any(|p| p.ends_with('.') || p.ends_with(' '))
    {
        return None;
    }
    let mut out = root.to_path_buf();
    for part in parts {
        out.push(part);
    }
    Some(out)
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// A manifest entry is `{ p: relative path, h: sha256 hex, s: size }`.
/// Anything malformed invalidates the whole manifest.
pub fn validate_manifest(manifest: &Value, expected_version: &str) -> Result<Value, String> {
    let Some(obj) = manifest.as_object() else {
        return Err("manifest is not an object".into());
    };
    if obj.get("schema").and_then(Value::as_i64) != Some(1) {
        return Err(format!(
            "unsupported manifest schema {}",
            obj.get("schema").map(|v| v.to_string()).unwrap_or_else(|| "undefined".into())
        ));
    }
    if obj.get("version").and_then(Value::as_str) != Some(expected_version) {
        return Err(format!(
            "manifest version {} does not match feed version {}",
            obj.get("version").and_then(Value::as_str).unwrap_or("undefined"),
            expected_version
        ));
    }
    let Some(files) = obj.get("files").and_then(Value::as_array) else {
        return Err("manifest has no files".into());
    };
    if files.is_empty() {
        return Err("manifest has no files".into());
    }
    let Some(executable) = obj.get("executable").and_then(Value::as_str).filter(|e| !e.is_empty()) else {
        return Err("manifest has no executable".into());
    };

    let mut seen: Vec<String> = Vec::new();
    for entry in files {
        let Some(e) = entry.as_object() else {
            return Err("manifest entry is malformed".into());
        };
        let (Some(p), Some(h), Some(s)) = (
            e.get("p").and_then(Value::as_str),
            e.get("h").and_then(Value::as_str),
            e.get("s").and_then(Value::as_f64),
        ) else {
            return Err("manifest entry is malformed".into());
        };
        if !is_sha256_hex(h) {
            return Err(format!("manifest entry {p} has a bad hash"));
        }
        if s < 0.0 || !s.is_finite() {
            return Err(format!("manifest entry {p} has a bad size"));
        }
        if safe_join(&std::env::temp_dir(), p).is_none() {
            return Err(format!("manifest entry {p} is not a safe path"));
        }
        let key = p.replace('/', "\\").to_lowercase();
        if seen.contains(&key) {
            return Err(format!("manifest lists {p} twice"));
        }
        seen.push(key);
    }
    let exe_key = executable.to_lowercase();
    let listed = files.iter().any(|entry| {
        entry
            .get("p")
            .and_then(Value::as_str)
            .map(|p| p.replace('/', "\\").to_lowercase() == exe_key)
            .unwrap_or(false)
    });
    if !listed {
        return Err("manifest does not contain its own executable".into());
    }
    Ok(manifest.clone())
}

pub fn read_json_if_present(file: &Path) -> Option<Value> {
    let text = fs::read_to_string(file).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn write_json_atomic(file: &Path, value: &Value) -> io::Result<()> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp-{}", file.to_string_lossy(), std::process::id()));
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".into());
    fs::write(&tmp, text)?;
    if let Err(err) = fs::rename(&tmp, file) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn mtime_ms(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

#[cfg(windows)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // shortcut: std's file_index/volume_serial_number are still unstable
    // (windows_by_handle), so a hard link is recognised by size + last-write
    // time here; upgrade when that API is stable.
    a.file_size() == b.file_size() && a.last_write_time() == b.last_write_time()
}

#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(any(windows, unix)))]
fn same_file(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
    false
}

/// `same` for one file under two names (a hard link), `missing` when `b` is gone,
/// `different` otherwise.
pub fn compare_file(a: &Path, b: &Path) -> &'static str {
    let Ok(sb) = fs::metadata(b) else {
        return "missing";
    };
    let Ok(sa) = fs::metadata(a) else {
        return "different";
    };
    if same_file(&sa, &sb) && sa.len() == sb.len() {
        "same"
    } else {
        "different"
    }
}

fn remove_tree(target: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if meta.is_dir() {
        fs::remove_dir_all(target)
    } else {
        fs::remove_file(target)
    }
}

fn is_retryable(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied
            | io::ErrorKind::DirectoryNotEmpty
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
    ) {
        return true;
    }
    match err.raw_os_error() {
        Some(code) if cfg!(windows) => matches!(code, 4 | 5 | 32 | 33 | 145),
        Some(code) => matches!(code, 1 | 13 | 16 | 23 | 24 | 39),
        None => false,
    }
}

/// Recursive delete with the antivirus backoff: a scanner holding a fresh file
/// refuses the delete for a moment, and that moment is longer than one second.
pub fn rimraf(target: &Path) -> io::Result<()> {
    const BACKOFF_MS: [u64; 6] = [0, 250, 500, 1000, 2000, 4000];
    let mut last: Option<io::Error> = None;
    for wait in BACKOFF_MS {
        if wait > 0 {
            thread::sleep(Duration::from_millis(wait));
        }
        match remove_tree(target) {
            Ok(()) => return Ok(()),
            Err(err) => {
                // force: true - something that vanished is already gone.
                if err.kind() == io::ErrorKind::NotFound {
                    return Ok(());
                }
                if !is_retryable(&err) {
                    return Err(err);
                }
                last = Some(err);
            }
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("could not remove the tree")))
}

fn base36(mut n: u128) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// Clear the staging tree; if it cannot be deleted, move it aside so a stale
/// tree never blocks the next update.
pub fn clear_staging_dir(staging_dir: &Path) -> io::Result<Option<PathBuf>> {
    if !staging_dir.exists() {
        return Ok(None);
    }
    match rimraf(staging_dir) {
        Ok(()) => Ok(None),
        Err(err) => {
            let aside = PathBuf::from(format!(
                "{}.stale-{}",
                staging_dir.to_string_lossy(),
                base36(now_ms() as u128)
            ));
            fs::rename(staging_dir, &aside)?;
            eprintln!(
                "{PREFIX} Could not delete the previous staged tree ({err}); moved it to {} and carried on. It is swept after the next boot.",
                aside.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            );
            Ok(Some(aside))
        }
    }
}

pub fn staging_dir(install_dir: &Path) -> PathBuf {
    let parent = install_dir.parent().unwrap_or_else(|| Path::new(""));
    let base = install_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    parent.join(format!("{base}.staging"))
}

pub fn get_cache_dir(base: &Path) -> PathBuf {
    base.join("Fonix-updater").join("staged")
}

/// Reads the feed base from app-update.yml (`url: ...`), `""` when absent.
pub fn get_feed_base(app_update_yml: &Path) -> String {
    let Ok(text) = fs::read_to_string(app_update_yml) else {
        return String::new();
    };
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("url:") else {
            continue;
        };
        let token = rest.trim_start().split_whitespace().next().unwrap_or("");
        let cleaned = token.replace(['\'', '"'], "");
        let cleaned = cleaned.trim_end_matches('/');
        if !cleaned.is_empty() {
            return cleaned.to_string();
        }
    }
    String::new()
}

/// Turns a swap.log that failed into one sentence, and logs it.
pub fn explain_failed_swap(version: &str, swap_log: &Path) -> String {
    let message = match fs::read_to_string(swap_log) {
        Ok(text) => {
            let lines: Vec<&str> = text
                .trim()
                .split('\n')
                .map(|line| line.trim_end_matches('\r'))
                .collect();
            let start = lines
                .iter()
                .enumerate()
                .rev()
                .find(|(_, line)| line.contains("Swap helper started"))
                .map(|(i, _)| i);
            let run: &[&str] = match start {
                Some(i) => &lines[i..],
                None => &lines[lines.len().saturating_sub(20)..],
            };
            let verdict: Vec<&str> = run
                .iter()
                .copied()
                .filter(|line| line.contains("[ERROR]") || line.contains("[WARN]"))
                .collect();
            let tail: Vec<&str> = run.iter().rev().take(3).rev().copied().collect();
            let detail = if verdict.is_empty() {
                tail.join(" | ")
            } else {
                verdict.join(" | ")
            };
            format!("The swap to {version} did not take. swap.log's last run says: {detail}")
        }
        Err(_) => format!(
            "The swap to {version} did not take, and there is no swap.log to say why - the helper never got as far as writing one."
        ),
    };
    eprintln!("{PREFIX} {message}");
    message
}

/// Removes what a completed swap left behind: the previous installation and
/// scrap staged trees, then a staged tree that is no longer ahead of us.
pub fn sweep_finished_swap_leftovers(
    install_dir: &Path,
    cache_dir: &Path,
    running_version: &str,
) -> Vec<String> {
    let mut removed = Vec::new();
    let parent = install_dir.parent().unwrap_or(install_dir);
    let base = install_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_lowercase();
            let leftover = lower.starts_with(&format!("{base}.old-"))
                || lower.starts_with(&format!("{base}.staging.stale-"));
            if !leftover {
                continue;
            }
            eprintln!("{PREFIX} Removing leftover {name}.");
            match rimraf(&entry.path()) {
                Ok(()) => removed.push(name),
                Err(err) => {
                    eprintln!("{PREFIX} Could not remove {name} - will retry next boot: {err}")
                }
            }
        }
    }

    let staging = staging_dir(install_dir);
    if let Some(marker) = read_json_if_present(&staging.join(READY_MARKER)) {
        let version = marker.get("version").and_then(Value::as_str).unwrap_or("");
        if !is_newer_version(version, running_version) {
            eprintln!("{PREFIX} Removing staged tree for {version}; {running_version} is running.");
            let _ = rimraf(&staging);
            let _ = rimraf(&cache_dir.join("staging-intent.json"));
            removed.push(
                staging
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
        }
    }
    removed
}

/// Turns the manifest of a successful swap into the inventory cache, so the
/// next update needs no hashing. Returns the number of records written.
pub fn promote_pending_manifest(
    pending: &Value,
    install_dir: &Path,
    cache_dir: &Path,
) -> io::Result<usize> {
    let files = match pending.get("files").and_then(Value::as_array) {
        Some(files) if !files.is_empty() => files,
        _ => return Ok(0),
    };
    let started = now_ms();
    let mut records = Vec::new();
    let mut missing = 0usize;
    for entry in files {
        let (Some(p), Some(h), Some(s)) = (
            entry.get("p").and_then(Value::as_str),
            entry.get("h").and_then(Value::as_str),
            entry.get("s").and_then(Value::as_f64),
        ) else {
            missing += 1;
            continue;
        };
        let Some(full) = safe_join(install_dir, p) else {
            missing += 1;
            continue;
        };
        match fs::metadata(&full) {
            Ok(meta) if meta.len() as f64 == s => {
                records.push(json!({
                    "p": p.replace('/', "\\").to_lowercase(),
                    "h": h,
                    "s": s,
                    "m": mtime_ms(&meta),
                }));
            }
            _ => missing += 1,
        }
    }
    let version = pending.get("version").cloned().unwrap_or(Value::Null);
    let count = records.len();
    write_json_atomic(
        &cache_dir.join("installed-manifest.json"),
        &json!({ "schema": 2, "version": version, "files": records }),
    )?;
    eprintln!(
        "{PREFIX} Promoted manifest for {}: {} file(s) recorded{} in {}ms. The next update needs no rehash.",
        pending.get("version").map(|v| v.to_string()).unwrap_or_else(|| "undefined".into()),
        count,
        if missing > 0 { format!(", {missing} skipped") } else { String::new() },
        now_ms() - started
    );
    Ok(count)
}

pub struct BootRecovery {
    pub promoted: usize,
    pub discarded: Option<String>,
    pub explained: Option<String>,
}

/// Finishes a swap interrupted by a power cut and promotes the manifest of one
/// that succeeded. Call once at boot; the leftover sweep is a separate call the
/// caller can delay (the JS waits 45 s so boot stays fast).
pub fn recover_after_boot(install_dir: &Path, cache_dir: &Path, running_version: &str) -> BootRecovery {
    let mut out = BootRecovery {
        promoted: 0,
        discarded: None,
        explained: None,
    };
    let pending_path = cache_dir.join("pending-manifest.json");
    if let Some(pending) = read_json_if_present(&pending_path) {
        let version = pending
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("undefined")
            .to_string();
        if version == running_version {
            out.promoted = promote_pending_manifest(&pending, install_dir, cache_dir).unwrap_or(0);
        } else {
            eprintln!("{PREFIX} Discarding pending manifest for {version} (running {running_version}).");
            out.explained = Some(explain_failed_swap(&version, &cache_dir.join("swap.log")));
            out.discarded = Some(version);
        }
        let _ = rimraf(&pending_path);
    }
    out
}

// ── Not ported: network, hashing and the swap helper ────────────────────────

/// The controller (IPC handlers, renderer events, timers, swap) needs Electron
/// and an HTTP client; callers get a named failure instead of a silent one.
pub fn setup_staged_updater() -> Result<(), String> {
    Err("staged updater controller not ported: needs Electron IPC, the renderer and a network client".into())
}

/// The feed and blobs are fetched with Node's http/https in the JS.
pub fn http_get_text(_url: &str) -> Result<String, String> {
    Err("network client not available in this build".into())
}

/// The helper exe is shipped in resources/ by the Electron build.
pub fn materialise_swap_helper(_cache_dir: &Path) -> Result<PathBuf, String> {
    Err("the swap helper is not shipped with this port".into())
}

/// Starting the detached helper needs the Electron quit path.
pub fn start_swap(_plan_path: &Path, _helper_path: &Path, _relaunch: bool) -> Result<u32, String> {
    Err("starting the swap helper is not ported".into())
}

/// Same envelope the renderer gets when a check cannot run.
pub fn check_for_updates() -> Value {
    json!({ "success": false, "version": null })
}

/// Same envelope the renderer gets when no staged tree is armed.
pub fn install_update() -> Value {
    json!({ "success": false, "error": "UPDATE_NOT_READY" })
}
