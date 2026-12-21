// Port of FONIX-GEN1/Fonix/services/desktop-manager.js.
//
// The desktop-control request handlers as one `handle(channel, args)` entry:
// active window, window list, screen size and app launch are real (Win32 and
// `start`); mouse/keyboard need robotjs and screenshots need Electron's
// desktopCapturer + nativeImage, so those answer `success: false` honestly.
// Screenshot resize/JPEG compression is not ported.

use serde_json::{json, Value};

/// Channels `handle` answers (the JS `registerDesktopHandlers` wiring list).
pub fn register_desktop_handlers() -> Vec<&'static str> {
    [
        "desktop-screenshot",
        "desktop-mouse-move",
        "desktop-mouse-click",
        "desktop-mouse-drag",
        "desktop-mouse-toggle",
        "desktop-scroll",
        "desktop-get-screen-size",
        "desktop-get-active-window",
        "desktop-list-windows",
        "desktop-open-application",
    ]
    .to_vec()
}

/// One of the `desktop-*` channels, or `None` for anything else.
pub fn handle(channel: &str, args: &Value) -> Option<Value> {
    let empty = Value::Null;
    let args = if args.is_object() { args } else { &empty };
    match channel {
        "desktop-screenshot" => Some(screenshot(args)),
        "desktop-mouse-move" => Some(mouse_move(args)),
        "desktop-mouse-click" => Some(mouse_click(args)),
        "desktop-mouse-drag" => Some(mouse_drag(args)),
        "desktop-mouse-toggle" => Some(mouse_toggle(args)),
        "desktop-scroll" => Some(scroll(args)),
        "desktop-get-screen-size" => Some(get_screen_size()),
        "desktop-get-active-window" => Some(get_active_window()),
        "desktop-list-windows" => Some(list_windows()),
        "desktop-open-application" => Some(open_application(args)),
        _ => None,
    }
}

// ── Screenshot ─────────────────────────────────────────────────────────────

/// `desktop-screenshot`. The JS path captures the screen, resizes to 1280px and
/// re-encodes as JPEG 50 before the AI sees it.
// shortcut: no screen capture or image encoding in a std-only build, upgrade
// when a capture + JPEG crate is allowed (or the host supplies raw RGBA).
pub fn screenshot(_args: &Value) -> Value {
    json!({
        "success": false,
        "error": "Screenshot failed: screen capture is not available in this build.",
    })
}

// ── Mouse / scroll ────────────────────────────────────────────────────────

// shortcut: robotjs has no std-only replacement, upgrade when a Win32
// SendInput layer (or the agent-desktop MCP) is wired into this module.

pub fn mouse_move(_args: &Value) -> Value {
    json!({ "success": false, "error": "Mouse move failed: mouse control is not available in this build." })
}

pub fn mouse_click(_args: &Value) -> Value {
    json!({ "success": false, "error": "Mouse click failed: mouse control is not available in this build." })
}

pub fn mouse_drag(_args: &Value) -> Value {
    json!({ "success": false, "error": "Mouse drag failed: mouse control is not available in this build." })
}

pub fn mouse_toggle(_args: &Value) -> Value {
    json!({ "success": false, "error": "Mouse toggle failed: mouse control is not available in this build." })
}

pub fn scroll(_args: &Value) -> Value {
    json!({ "success": false, "error": "Scroll failed: mouse control is not available in this build." })
}

// ── Screen size ───────────────────────────────────────────────────────────

/// `desktop-get-screen-size` in real pixels (gesture coordinates map onto it).
pub fn get_screen_size() -> Value {
    #[cfg(windows)]
    {
        let (width, height) = win32::screen_size();
        if width > 0 && height > 0 {
            return json!({ "success": true, "width": width, "height": height });
        }
        return json!({ "success": false, "error": "Get screen size failed: no display metrics." });
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Get screen size failed: not available on this platform." })
    }
}

// ── Active window / window list ──────────────────────────────────────────

fn window_summary(info: &WindowInfo) -> String {
    format!(
        "Active window: \"{}\" ({}) — Position: ({}, {}), Size: {}x{}",
        info.title, info.process_name, info.x, info.y, info.width, info.height
    )
}

#[derive(Clone, Debug, Default)]
pub struct WindowInfo {
    pub title: String,
    pub process_name: String,
    pub pid: u32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl WindowInfo {
    fn to_json(&self) -> Value {
        json!({
            "title": self.title,
            "processName": self.process_name,
            "pid": self.pid,
            "x": self.x,
            "y": self.y,
            "width": self.width,
            "height": self.height,
        })
    }
}

/// `desktop-get-active-window`. The JS shells out to PowerShell (or AppleScript).
pub fn get_active_window() -> Value {
    #[cfg(windows)]
    {
        match win32::foreground_window() {
            Some(info) => json!({ "success": true, "result": window_summary(&info), "data": info.to_json() }),
            None => json!({ "success": false, "error": "Failed to get active window: no foreground window." }),
        }
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Failed to get active window: not available on this platform." })
    }
}

/// `desktop-list-windows`.
pub fn list_windows() -> Value {
    #[cfg(windows)]
    {
        let windows = win32::visible_windows();
        let summary = windows
            .iter()
            .enumerate()
            .map(|(i, w)| format!("{}. [{}] {}", i + 1, w.process_name, w.title))
            .collect::<Vec<_>>()
            .join("\n");
        json!({
            "success": true,
            "result": format!("Found {} open windows:\n{}", windows.len(), summary),
            // Same shape as the JS list mapping: no position for the window list.
            "data": windows
                .iter()
                .map(|w| json!({ "title": w.title, "processName": w.process_name, "pid": w.pid }))
                .collect::<Vec<_>>(),
        })
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Failed to list windows: not available on this platform." })
    }
}

// ── Open application ─────────────────────────────────────────────────────

/// Friendly name → launch command, exactly the JS map.
fn app_command(name: &str) -> Option<&'static str> {
    Some(match name {
        "notepad" => "notepad",
        "calculator" | "calc" => "calc",
        "paint" | "mspaint" => "mspaint",
        "chrome" | "google chrome" => "start chrome",
        "firefox" => "start firefox",
        "edge" | "microsoft edge" => "start msedge",
        "explorer" | "file explorer" => "explorer",
        "cmd" | "command prompt" => "start cmd",
        "powershell" => "start powershell",
        "terminal" | "windows terminal" => "start wt",
        "settings" => "start ms-settings:",
        "task manager" => "taskmgr",
        "control panel" => "control",
        "word" | "microsoft word" => "start winword",
        "excel" | "microsoft excel" => "start excel",
        "powerpoint" | "microsoft powerpoint" => "start powerpnt",
        "outlook" => "start outlook",
        "onenote" => "start onenote",
        "teams" | "microsoft teams" => "start msteams:",
        "vs code" | "vscode" | "visual studio code" => "start code",
        "spotify" => "start spotify:",
        "discord" => "start discord:",
        "slack" => "start slack:",
        "zoom" => "start zoommtg:",
        "whatsapp" => "start whatsapp:",
        "telegram" => "start tg:",
        "snipping tool" => "snippingtool",
        "snip & sketch" => "start ms-screenclip:",
        "obs" | "obs studio" => "start obs64",
        "steam" => "start steam:",
        "vlc" => "start vlc",
        "gimp" => "start gimp",
        "blender" => "start blender",
        _ => return None,
    })
}

/// `desktop-open-application`. Like the JS, a launch that cmd rejects is still
/// reported as "attempted": some `start` commands exit non-zero after opening.
pub fn open_application(args: &Value) -> Value {
    let app_name = args.get("appName").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if app_name.is_empty() {
        return json!({ "success": false, "error": "Application name is required." });
    }

    #[cfg(windows)]
    {
        let name = app_name.to_lowercase();
        let command = match app_command(&name) {
            Some(command) => command.to_string(),
            None => format!("start \"\" \"{app_name}\""),
        };
        match std::process::Command::new("cmd").args(["/C", &command]).spawn() {
            // The child is not waited for: `exec` in the JS only waits for the
            // launcher, and blocking on e.g. notepad would freeze the caller.
            Ok(_) => json!({ "success": true, "result": format!("Application \"{app_name}\" launched successfully") }),
            Err(_) => json!({
                "success": true,
                "result": format!("Attempted to launch \"{app_name}\". The application should be opening."),
            }),
        }
    }
    #[cfg(target_os = "macos")]
    {
        match std::process::Command::new("open").args(["-a", &app_name]).spawn() {
            Ok(_) => json!({ "success": true, "result": format!("Application \"{app_name}\" launched successfully") }),
            Err(_) => json!({
                "success": true,
                "result": format!("Attempted to launch \"{app_name}\". The application should be opening."),
            }),
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        json!({ "success": false, "error": "Opening applications is not supported on this platform." })
    }
}

// ── Win32 ────────────────────────────────────────────────────────────────

#[cfg(windows)]
mod win32 {
    use std::os::raw::c_int;

    use super::WindowInfo;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    type Bool = c_int;
    type Hwnd = isize;
    type Handle = isize;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> Hwnd;
        fn GetWindowTextW(hwnd: Hwnd, text: *mut u16, max: c_int) -> c_int;
        fn GetWindowTextLengthW(hwnd: Hwnd) -> c_int;
        fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut u32) -> u32;
        fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> Bool;
        fn IsWindowVisible(hwnd: Hwnd) -> Bool;
        fn EnumWindows(proc: unsafe extern "system" fn(Hwnd, isize) -> Bool, lparam: isize) -> Bool;
        fn GetSystemMetrics(index: c_int) -> c_int;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: Bool, pid: u32) -> Handle;
        fn QueryFullProcessImageNameW(handle: Handle, flags: u32, name: *mut u16, size: *mut u32) -> Bool;
        fn CloseHandle(handle: Handle) -> Bool;
    }

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    fn window_title(hwnd: Hwnd) -> String {
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as c_int) };
        if copied <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..copied as usize])
    }

    /// Process id and its exe name (no `.exe`, like PowerShell's ProcessName).
    fn process_of(hwnd: Hwnd) -> (u32, String) {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            return (0, String::new());
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle == 0 {
            return (pid, String::new());
        }
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) };
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return (pid, String::new());
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        let exe = full.rsplit(['\\', '/']).next().unwrap_or("").to_string();
        let name = exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(&exe);
        (pid, name.to_string())
    }

    fn info_for(hwnd: Hwnd) -> WindowInfo {
        let (pid, process_name) = process_of(hwnd);
        let mut rect = Rect::default();
        let has_rect = unsafe { GetWindowRect(hwnd, &mut rect) } != 0;
        WindowInfo {
            title: window_title(hwnd),
            process_name,
            pid,
            x: if has_rect { rect.left } else { 0 },
            y: if has_rect { rect.top } else { 0 },
            width: if has_rect { rect.right - rect.left } else { 0 },
            height: if has_rect { rect.bottom - rect.top } else { 0 },
        }
    }

    pub fn foreground_window() -> Option<WindowInfo> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd == 0 {
            return None;
        }
        let info = info_for(hwnd);
        if info.title.is_empty() {
            return None;
        }
        Some(info)
    }

    pub fn visible_windows() -> Vec<WindowInfo> {
        unsafe extern "system" fn collect(hwnd: Hwnd, lparam: isize) -> Bool {
            if unsafe { IsWindowVisible(hwnd) } == 0 {
                return 1;
            }
            let list = unsafe { &mut *(lparam as *mut Vec<WindowInfo>) };
            let info = info_for(hwnd);
            if !info.title.is_empty() {
                list.push(info);
            }
            1
        }
        let mut list: Vec<WindowInfo> = Vec::new();
        unsafe { EnumWindows(collect, &mut list as *mut Vec<WindowInfo> as isize) };
        list
    }

    pub fn screen_size() -> (i32, i32) {
        let width = unsafe { GetSystemMetrics(0) };
        let height = unsafe { GetSystemMetrics(1) };
        (width, height)
    }
}
