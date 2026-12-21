// Port of FONIX-GEN1/Fonix/services/platform-utils.js.
//
// One place for OS detection and OS-specific behaviour: bundled Chromium
// lookup, the default Chrome user agent, a shell exec helper, and the macOS
// app launcher / window queries (via `open` and `osascript`).
// Not ported: nothing on Windows; macOS window queries need macOS to run.

use std::path::{Path, PathBuf};

use serde_json::Value;
#[cfg(target_os = "macos")]
use serde_json::json;

pub fn is_windows() -> bool {
    cfg!(windows)
}

pub fn is_mac() -> bool {
    cfg!(target_os = "macos")
}

pub fn is_linux() -> bool {
    cfg!(target_os = "linux")
}

/// Runs `command` through the platform shell and returns trimmed stdout.
pub fn exec_promise(command: &str, timeout_ms: Option<u64>) -> Result<String, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| err.to_string())?;

    // Drain both pipes on threads so a chatty child can never fill them and
    // deadlock before exit.
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let limit = Duration::from_millis(timeout_ms.unwrap_or(15_000));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => return Err(err.to_string()),
        }
    };
    let out = out_thread.join().unwrap_or_default();
    let err = err_thread.join().unwrap_or_default();
    match status {
        Some(status) if status.success() => Ok(String::from_utf8_lossy(&out).trim().to_string()),
        Some(status) => {
            let stderr = String::from_utf8_lossy(&err).trim().to_string();
            Err(if stderr.is_empty() { format!("Command failed with {status}") } else { stderr })
        }
        None => Err("Command timed out".to_string()),
    }
}

// ── Bundled Chromium resolution ──────────────────────────────────────────

/// Relative executable locations inside a Playwright chromium-<rev> folder.
pub fn get_chromium_candidate_subpaths() -> Vec<PathBuf> {
    if cfg!(windows) {
        return vec![
            Path::new("chrome-win64").join("chrome.exe"),
            Path::new("chrome-win").join("chrome.exe"),
        ];
    }
    if cfg!(target_os = "macos") {
        let macos = |root: &str, app: &str, exe: &str| {
            Path::new(root).join(app).join("Contents").join("MacOS").join(exe)
        };
        return vec![
            macos("chrome-mac-arm64", "Google Chrome for Testing.app", "Google Chrome for Testing"),
            macos("chrome-mac-x64", "Google Chrome for Testing.app", "Google Chrome for Testing"),
            macos("chrome-mac", "Google Chrome for Testing.app", "Google Chrome for Testing"),
            macos("chrome-mac-arm64", "Chromium.app", "Chromium"),
            macos("chrome-mac", "Chromium.app", "Chromium"),
        ];
    }
    vec![Path::new("chrome-linux").join("chrome")]
}

/// Scan the given browsers/ directories for a chromium-<rev> folder that
/// contains this platform's executable. Newest revision wins.
pub fn find_bundled_chromium_executable(search_dirs: &[PathBuf]) -> Option<PathBuf> {
    let candidates = get_chromium_candidate_subpaths();
    for browsers_dir in search_dirs {
        if browsers_dir.as_os_str().is_empty() || !browsers_dir.exists() {
            continue;
        }
        let mut entries: Vec<String> = match std::fs::read_dir(browsers_dir) {
            Ok(entries) => entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("chromium-"))
                .collect(),
            Err(_) => continue,
        };
        entries.sort();
        entries.reverse();
        for entry in entries {
            for sub in &candidates {
                let exe = browsers_dir.join(&entry).join(sub);
                if exe.exists() {
                    return Some(exe);
                }
            }
        }
    }
    None
}

/// Platform-appropriate Chrome user agent. The Windows string is the exact
/// one the app has always used.
pub fn get_default_user_agent() -> &'static str {
    if cfg!(target_os = "macos") {
        return "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
    }
    if cfg!(target_os = "linux") {
        return "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
    }
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
}

// ── macOS: open application ──────────────────────────────────────────────

/// Friendly name → macOS application name (used with `open -a`).
const MAC_APP_MAP: [(&str, &str); 47] = [
    ("notepad", "TextEdit"),
    ("textedit", "TextEdit"),
    ("calculator", "Calculator"),
    ("calc", "Calculator"),
    ("paint", "Preview"),
    ("preview", "Preview"),
    ("chrome", "Google Chrome"),
    ("google chrome", "Google Chrome"),
    ("firefox", "Firefox"),
    ("edge", "Microsoft Edge"),
    ("microsoft edge", "Microsoft Edge"),
    ("safari", "Safari"),
    ("explorer", "Finder"),
    ("file explorer", "Finder"),
    ("finder", "Finder"),
    ("cmd", "Terminal"),
    ("command prompt", "Terminal"),
    ("terminal", "Terminal"),
    ("powershell", "Terminal"),
    ("iterm", "iTerm"),
    ("task manager", "Activity Monitor"),
    ("activity monitor", "Activity Monitor"),
    ("word", "Microsoft Word"),
    ("microsoft word", "Microsoft Word"),
    ("excel", "Microsoft Excel"),
    ("microsoft excel", "Microsoft Excel"),
    ("powerpoint", "Microsoft PowerPoint"),
    ("microsoft powerpoint", "Microsoft PowerPoint"),
    ("outlook", "Microsoft Outlook"),
    ("onenote", "Microsoft OneNote"),
    ("teams", "Microsoft Teams"),
    ("microsoft teams", "Microsoft Teams"),
    ("vs code", "Visual Studio Code"),
    ("vscode", "Visual Studio Code"),
    ("visual studio code", "Visual Studio Code"),
    ("spotify", "Spotify"),
    ("discord", "Discord"),
    ("slack", "Slack"),
    ("zoom", "zoom.us"),
    ("whatsapp", "WhatsApp"),
    ("telegram", "Telegram"),
    ("obs", "OBS"),
    ("obs studio", "OBS"),
    ("steam", "Steam"),
    ("vlc", "VLC"),
    ("gimp", "GIMP"),
    ("blender", "Blender"),
];

/// Apps that are better launched via a URL scheme on macOS.
const MAC_SCHEME_MAP: [(&str, &str); 3] = [
    ("settings", "x-apple.systempreferences:"),
    ("system settings", "x-apple.systempreferences:"),
    ("system preferences", "x-apple.systempreferences:"),
];

#[cfg(target_os = "macos")]
fn run_mac_command(command: &str, timeout_ms: u64) -> Result<String, String> {
    exec_promise(command, Some(timeout_ms))
}

#[cfg(not(target_os = "macos"))]
fn run_mac_command(_command: &str, _timeout_ms: u64) -> Result<String, String> {
    Err("This feature is macOS only".to_string())
}

/// Launches an application on macOS and returns the shell command used.
pub fn mac_open_application(app_name: &str) -> Result<String, String> {
    let name = app_name.trim().to_lowercase();
    let command = if let Some((_, scheme)) = MAC_SCHEME_MAP.iter().find(|(key, _)| *key == name.as_str()) {
        format!("open \"{scheme}\"")
    } else {
        let mac_app = MAC_APP_MAP
            .iter()
            .find(|(key, _)| *key == name.as_str())
            .map(|(_, value)| *value)
            .unwrap_or(app_name);
        format!("open -a \"{}\"", mac_app.replace('"', "\\\""))
    };
    run_mac_command(&command, 10_000).map(|_| command)
}

// ── macOS: windows via AppleScript ───────────────────────────────────────

#[cfg(target_os = "macos")]
const ACTIVE_WINDOW_SCRIPT: &str = r#"
tell application "System Events"
  set frontApp to first application process whose frontmost is true
  set appName to name of frontApp
  set winTitle to ""
  try
    set winTitle to name of front window of frontApp
  end try
  set appPid to unix id of frontApp
  set posList to {0, 0}
  set sizeList to {0, 0}
  try
    set posList to position of front window of frontApp
    set sizeList to size of front window of frontApp
  end try
  return appName & "||" & winTitle & "||" & appPid & "||" & (item 1 of posList) & "||" & (item 2 of posList) & "||" & (item 1 of sizeList) & "||" & (item 2 of sizeList)
end tell"#;

#[cfg(target_os = "macos")]
const LIST_WINDOWS_SCRIPT: &str = r#"
tell application "System Events"
  set out to ""
  repeat with proc in (every application process whose visible is true)
    set procName to name of proc
    try
      repeat with w in (every window of proc)
        set out to out & procName & "||" & (name of w) & "
"
      end repeat
    end try
  end repeat
  return out
end tell"#;

#[cfg(target_os = "macos")]
fn osascript_command(script: &str) -> String {
    format!("osascript -e '{}'", script.replace('\'', "'\\''"))
}

#[cfg(target_os = "macos")]
fn js_parse_int(text: &str) -> i64 {
    let text = text.trim_start();
    let (sign, rest) = if let Some(rest) = text.strip_prefix('-') {
        (-1, rest)
    } else if let Some(rest) = text.strip_prefix('+') {
        (1, rest)
    } else {
        (1, text)
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let value = digits.parse::<i64>().unwrap_or(0);
    if value == 0 { 0 } else { sign * value }
}

#[cfg(target_os = "macos")]
fn parse_active_window(output: &str) -> Value {
    let parts: Vec<&str> = output.split("||").collect();
    let get = |index: usize| parts.get(index).copied().unwrap_or("");
    let app_name = get(0);
    let win_title = get(1);
    json!({
        "title": if win_title.is_empty() { app_name } else { win_title },
        "processName": app_name,
        "pid": js_parse_int(get(2)),
        "x": js_parse_int(get(3)),
        "y": js_parse_int(get(4)),
        "width": js_parse_int(get(5)),
        "height": js_parse_int(get(6)),
    })
}

#[cfg(target_os = "macos")]
fn parse_window_list(output: &str) -> Vec<Value> {
    let mut windows = Vec::new();
    for line in output.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.split("||");
        let process_name = parts.next().unwrap_or("").trim();
        let title = parts.next().unwrap_or("").trim();
        if !title.is_empty() {
            windows.push(json!({ "title": title, "processName": process_name, "pid": 0 }));
        }
    }
    windows
}

/// Frontmost app: `{ title, processName, pid, x, y, width, height }`.
#[cfg(target_os = "macos")]
pub fn mac_get_active_window() -> Result<Value, String> {
    let output = exec_promise(&osascript_command(ACTIVE_WINDOW_SCRIPT), Some(10_000))?;
    Ok(parse_active_window(&output))
}

#[cfg(not(target_os = "macos"))]
pub fn mac_get_active_window() -> Result<Value, String> {
    Err("macGetActiveWindow is macOS only".to_string())
}

/// Visible windows as `[{ title, processName, pid }]`.
#[cfg(target_os = "macos")]
pub fn mac_list_windows() -> Result<Vec<Value>, String> {
    let output = exec_promise(&osascript_command(LIST_WINDOWS_SCRIPT), Some(10_000))?;
    Ok(parse_window_list(&output))
}

#[cfg(not(target_os = "macos"))]
pub fn mac_list_windows() -> Result<Vec<Value>, String> {
    Err("macListWindows is macOS only".to_string())
}
