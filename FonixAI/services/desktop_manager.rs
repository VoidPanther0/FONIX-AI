// Port of FONIX-GEN1/Fonix/services/desktop-manager.js.
//
// The desktop-control request handlers as one `handle(channel, args)` entry:
// active window, window list, screen size, app launch, mouse/scroll,
// keyboard (SendInput) and screenshots are real (Win32 and `start`).
// Screenshots are captured with GDI and
// encoded as 1280px-wide JPEG 50 with the `image` crate.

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
pub fn screenshot(_args: &Value) -> Value {
    #[cfg(windows)]
    {
        let Some((width, height, pixels)) = win32::capture_screen() else {
            return json!({ "success": false, "error": "Screenshot failed: screen capture returned no pixels." });
        };
        match encode_jpeg(&pixels, width, height) {
            Some(data) => json!({ "success": true, "data": data, "mimeType": "image/jpeg" }),
            None => json!({ "success": false, "error": "Screenshot failed: could not encode the captured image." }),
        }
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Screenshot failed: not available on this platform." })
    }
}

/// Turn the GDI capture into the 1280px-wide JPEG 50 the renderer expects.
#[cfg(windows)]
fn encode_jpeg(bgra: &[u8], width: u32, height: u32) -> Option<String> {
    const MAX_WIDTH: u32 = 1280;
    const QUALITY: u8 = 50;

    // GetDIBits gives 32-bit BGRA with an unused alpha byte; RGBA wants red and
    // blue swapped and fully opaque alpha.
    let mut rgba = Vec::with_capacity(bgra.len());
    for pixel in bgra.chunks_exact(4) {
        rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
    }
    let image = image::RgbaImage::from_raw(width, height, rgba)?;

    let (target_width, target_height) = if width > MAX_WIDTH {
        let scaled = (height as u64 * MAX_WIDTH as u64 / width as u64).max(1) as u32;
        (MAX_WIDTH, scaled)
    } else {
        (width, height)
    };
    let resized = if (target_width, target_height) == (width, height) {
        image
    } else {
        image::imageops::resize(&image, target_width, target_height, image::imageops::FilterType::Triangle)
    };

    // JPEG has no alpha channel: flatten the resized pixels to RGB.
    let rgb: Vec<u8> = resized.pixels().flat_map(|pixel| [pixel.0[0], pixel.0[1], pixel.0[2]]).collect();
    let mut jpeg = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, QUALITY);
    image::ImageEncoder::write_image(encoder, &rgb, target_width, target_height, image::ExtendedColorType::Rgb8).ok()?;
    Some(base64_encode(&jpeg))
}

/// Standard-alphabet base64 with `=` padding (no base64 crate in this build).
#[cfg(windows)]
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let triple = (chunk[0] as u32) << 16
            | (chunk.get(1).copied().unwrap_or(0) as u32) << 8
            | chunk.get(2).copied().unwrap_or(0) as u32;
        out.push(ALPHABET[(triple >> 18) as usize & 63] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(triple >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[triple as usize & 63] as char } else { '=' });
    }
    out
}

// ── Mouse / scroll ────────────────────────────────────────────────────────

/// First numeric value among `keys` (coordinates are physical pixels).
fn arg_number(args: &Value, keys: &[&str]) -> Option<i32> {
    keys.iter().find_map(|key| args.get(*key).and_then(Value::as_f64)).map(|n| n as i32)
}

/// `left` / `right` / `middle`, defaulting to left.
fn button_name(args: &Value) -> &'static str {
    match args.get("button").and_then(Value::as_str).map(str::to_ascii_lowercase).as_deref() {
        Some("right") | Some("secondary") => "right",
        Some("middle") | Some("wheel") => "middle",
        _ => "left",
    }
}

/// `{ object: { x, y } }` or flat coordinate keys (first match wins).
fn point_arg(args: &Value, object: &str, x_keys: &[&str], y_keys: &[&str]) -> Option<(i32, i32)> {
    if let Some(point) = args.get(object) {
        if let (Some(x), Some(y)) = (point.get("x").and_then(Value::as_f64), point.get("y").and_then(Value::as_f64)) {
            return Some((x as i32, y as i32));
        }
    }
    Some((arg_number(args, x_keys)?, arg_number(args, y_keys)?))
}

pub fn mouse_move(args: &Value) -> Value {
    #[cfg(windows)]
    {
        let Some((x, y)) = point_arg(args, "position", &["x"], &["y"]) else {
            return json!({ "success": false, "error": "Mouse move failed: x and y are required." });
        };
        if !win32::move_cursor(x, y) {
            return json!({ "success": false, "error": "Mouse move failed: SetCursorPos was rejected." });
        }
        json!({ "success": true, "result": format!("Mouse moved to ({x}, {y})") })
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Mouse move failed: not available on this platform." })
    }
}

pub fn mouse_click(args: &Value) -> Value {
    #[cfg(windows)]
    {
        let button = button_name(args);
        if let (Some(x), Some(y)) = (arg_number(args, &["x"]), arg_number(args, &["y"])) {
            if !win32::move_cursor(x, y) {
                return json!({ "success": false, "error": "Mouse click failed: SetCursorPos was rejected." });
            }
        }
        if !win32::mouse_button(button, true) || !win32::mouse_button(button, false) {
            return json!({ "success": false, "error": "Mouse click failed: SendInput was rejected." });
        }
        json!({ "success": true, "result": format!("Mouse {button} click") })
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Mouse click failed: not available on this platform." })
    }
}

pub fn mouse_drag(args: &Value) -> Value {
    #[cfg(windows)]
    {
        let from = point_arg(args, "from", &["fromX", "startX", "x1"], &["fromY", "startY", "y1"]);
        let to = point_arg(args, "to", &["toX", "endX", "x2"], &["toY", "endY", "y2"]);
        let (Some((from_x, from_y)), Some((to_x, to_y))) = (from, to) else {
            return json!({ "success": false, "error": "Mouse drag failed: from and to coordinates are required." });
        };
        let button = button_name(args);
        if !win32::move_cursor(from_x, from_y) || !win32::mouse_button(button, true) {
            return json!({ "success": false, "error": "Mouse drag failed: could not press at the start point." });
        }
        let moved = win32::move_cursor(to_x, to_y);
        let released = win32::mouse_button(button, false);
        if !moved || !released {
            return json!({ "success": false, "error": "Mouse drag failed: could not finish the drag." });
        }
        json!({ "success": true, "result": format!("Dragged from ({from_x}, {from_y}) to ({to_x}, {to_y})") })
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Mouse drag failed: not available on this platform." })
    }
}

pub fn mouse_toggle(args: &Value) -> Value {
    #[cfg(windows)]
    {
        let button = button_name(args);
        let requested = args.get("down").and_then(Value::as_bool);
        match win32::toggle_button(button, requested) {
            Some(down) => json!({
                "success": true,
                "down": down,
                "result": format!("Mouse {button} {}", if down { "pressed" } else { "released" }),
            }),
            None => json!({ "success": false, "error": "Mouse toggle failed: SendInput was rejected." }),
        }
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Mouse toggle failed: not available on this platform." })
    }
}

pub fn scroll(args: &Value) -> Value {
    #[cfg(windows)]
    {
        // shortcut: one unit is one wheel notch (WHEEL_DELTA), not a pixel
        // delta; upgrade if the renderer starts sending raw wheel pixels.
        let notches = arg_number(args, &["deltaY", "delta", "amount", "notches"]).unwrap_or(0);
        if notches == 0 {
            return json!({ "success": true, "result": "Scrolled 0" });
        }
        if !win32::wheel(notches) {
            return json!({ "success": false, "error": "Scroll failed: SendInput was rejected." });
        }
        json!({ "success": true, "result": format!("Scrolled {notches} notch(es)") })
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Scroll failed: not available on this platform." })
    }
}

// ── Keyboard ─────────────────────────────────────────────────────────────

/// Type text into the focused window (Unicode, layout independent).
pub fn type_text(args: &Value) -> Value {
    #[cfg(windows)]
    {
        let Some(text) = args.get("text").and_then(Value::as_str) else {
            return json!({ "success": false, "error": "Type text failed: text is required." });
        };
        if !win32::type_unicode(text) {
            return json!({ "success": false, "error": "Type text failed: SendInput was rejected." });
        }
        json!({ "success": true, "result": format!("Typed {} character(s)", text.chars().count()) })
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Type text failed: not available on this platform." })
    }
}

/// Press a key or chord: `enter`, `a`, `ctrl+c`, `shift+arrowleft`.
pub fn key_press(args: &Value) -> Value {
    #[cfg(windows)]
    {
        let Some(key) = args.get("key").and_then(Value::as_str) else {
            return json!({ "success": false, "error": "Key press failed: key is required." });
        };
        if !win32::key_chord(key) {
            return json!({ "success": false, "error": format!("Key press failed: unknown key or SendInput rejected \"{key}\".") });
        }
        json!({ "success": true, "result": format!("Pressed {key}") })
    }
    #[cfg(not(windows))]
    {
        json!({ "success": false, "error": "Key press failed: not available on this platform." })
    }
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
    use std::os::raw::{c_int, c_void};
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::WindowInfo;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    /// BITMAPINFOHEADER from wingdi.h.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    #[allow(dead_code)] // Fields are written for the OS, never read in Rust.
    struct BitmapInfoHeader {
        size: u32,
        width: i32,
        height: i32,
        planes: u16,
        bit_count: u16,
        compression: u32,
        size_image: u32,
        x_pixels_per_meter: i32,
        y_pixels_per_meter: i32,
        colors_used: u32,
        colors_important: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    #[allow(dead_code)] // Fields are written for the OS, never read in Rust.
    struct RgbQuad {
        blue: u8,
        green: u8,
        red: u8,
        reserved: u8,
    }

    /// BITMAPINFO with the single palette entry a 32-bit BI_RGB bitmap needs.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    #[allow(dead_code)] // Fields are written for the OS, never read in Rust.
    struct BitmapInfo {
        header: BitmapInfoHeader,
        colors: [RgbQuad; 1],
    }

    /// MOUSEINPUT from winuser.h.
    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)] // Fields are written for the OS, never read in Rust.
    struct MouseInput {
        dx: i32,
        dy: i32,
        mouse_data: u32,
        flags: u32,
        time: u32,
        extra_info: usize,
    }

    /// KEYBDINPUT from winuser.h. Smaller than MouseInput, so the union below
    /// stays 32 bytes and INPUT stays 40 bytes on x64.
    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)] // Fields are written for the OS, never read in Rust.
    struct KeyboardInput {
        vk: u16,
        scan: u16,
        flags: u32,
        time: u32,
        extra_info: usize,
    }

    #[repr(C)]
    #[allow(dead_code)]
    union InputData {
        mouse: MouseInput,
        key: KeyboardInput,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct Input {
        input_type: u32,
        data: InputData,
    }

    // x64 INPUT is type (4 bytes) + padding + the 32-byte union.
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<Input>() == 40);

    type Bool = c_int;
    type Hwnd = isize;
    type Handle = isize;
    type Hdc = isize;
    type Hbitmap = isize;
    type Hgdiobj = isize;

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
        fn SetCursorPos(x: c_int, y: c_int) -> Bool;
        fn SendInput(count: u32, inputs: *const Input, size: c_int) -> u32;
        fn GetDC(hwnd: Hwnd) -> Hdc;
        fn ReleaseDC(hwnd: Hwnd, hdc: Hdc) -> c_int;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: Hdc) -> Hdc;
        fn CreateCompatibleBitmap(hdc: Hdc, width: c_int, height: c_int) -> Hbitmap;
        fn SelectObject(hdc: Hdc, object: Hgdiobj) -> Hgdiobj;
        fn BitBlt(
            dest: Hdc,
            x: c_int,
            y: c_int,
            width: c_int,
            height: c_int,
            src: Hdc,
            src_x: c_int,
            src_y: c_int,
            rop: u32,
        ) -> Bool;
        fn GetDIBits(
            hdc: Hdc,
            bitmap: Hbitmap,
            start: u32,
            lines: u32,
            bits: *mut c_void,
            info: *mut BitmapInfo,
            usage: u32,
        ) -> c_int;
        fn DeleteObject(object: Hgdiobj) -> Bool;
        fn DeleteDC(hdc: Hdc) -> Bool;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: Bool, pid: u32) -> Handle;
        fn QueryFullProcessImageNameW(handle: Handle, flags: u32, name: *mut u16, size: *mut u32) -> Bool;
        fn CloseHandle(handle: Handle) -> Bool;
    }

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    const INPUT_MOUSE: u32 = 0;
    const INPUT_KEYBOARD: u32 = 1;
    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const KEYEVENTF_UNICODE: u32 = 0x0004;
    const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
    const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
    const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
    const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
    const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
    const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
    const MOUSEEVENTF_WHEEL: u32 = 0x0800;
    const WHEEL_DELTA: i32 = 120;
    const SRCCOPY: u32 = 0x00CC_0020;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;

    /// Buttons currently held by `toggle_button`: bit 0 left, 1 right, 2 middle.
    static HELD: AtomicU8 = AtomicU8::new(0);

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

    /// Copy the whole screen into a top-down 32-bit BGRA buffer.
    pub fn capture_screen() -> Option<(u32, u32, Vec<u8>)> {
        let (width, height) = screen_size();
        if width <= 0 || height <= 0 {
            return None;
        }
        unsafe {
            let screen = GetDC(0);
            if screen == 0 {
                return None;
            }
            let memory = CreateCompatibleDC(screen);
            let bitmap = if memory != 0 { CreateCompatibleBitmap(screen, width, height) } else { 0 };
            if memory == 0 || bitmap == 0 {
                if bitmap != 0 {
                    DeleteObject(bitmap);
                }
                if memory != 0 {
                    DeleteDC(memory);
                }
                ReleaseDC(0, screen);
                return None;
            }
            let previous = SelectObject(memory, bitmap);
            let copied = BitBlt(memory, 0, 0, width, height, screen, 0, 0, SRCCOPY);
            // GetDIBits requires the bitmap not to be selected into a DC.
            if previous != 0 {
                SelectObject(memory, previous);
            }
            // Negative height asks for a top-down buffer.
            let mut info = BitmapInfo {
                header: BitmapInfoHeader {
                    size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    width,
                    height: -height,
                    planes: 1,
                    bit_count: 32,
                    compression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = vec![0u8; width as usize * height as usize * 4];
            let lines = if copied != 0 {
                GetDIBits(
                    memory,
                    bitmap,
                    0,
                    height as u32,
                    pixels.as_mut_ptr() as *mut c_void,
                    &mut info,
                    DIB_RGB_COLORS,
                )
            } else {
                0
            };
            DeleteObject(bitmap);
            DeleteDC(memory);
            ReleaseDC(0, screen);
            if lines == 0 {
                return None;
            }
            Some((width as u32, height as u32, pixels))
        }
    }

    pub fn move_cursor(x: i32, y: i32) -> bool {
        unsafe { SetCursorPos(x, y) != 0 }
    }

    fn send_mouse(flags: u32, dx: i32, dy: i32, data: u32) -> bool {
        let input = Input {
            input_type: INPUT_MOUSE,
            data: InputData { mouse: MouseInput { dx, dy, mouse_data: data, flags, time: 0, extra_info: 0 } },
        };
        unsafe { SendInput(1, &input, std::mem::size_of::<Input>() as c_int) == 1 }
    }

    pub fn mouse_button(button: &str, down: bool) -> bool {
        let flags = match (button, down) {
            ("right", true) => MOUSEEVENTF_RIGHTDOWN,
            ("right", false) => MOUSEEVENTF_RIGHTUP,
            ("middle", true) => MOUSEEVENTF_MIDDLEDOWN,
            ("middle", false) => MOUSEEVENTF_MIDDLEUP,
            (_, true) => MOUSEEVENTF_LEFTDOWN,
            (_, false) => MOUSEEVENTF_LEFTUP,
        };
        send_mouse(flags, 0, 0, 0)
    }

    fn button_bit(button: &str) -> u8 {
        match button {
            "right" => 2,
            "middle" => 4,
            _ => 1,
        }
    }

    /// Press or release `button`; without `down` it flips the held state.
    /// Returns the new state, or `None` when SendInput failed.
    pub fn toggle_button(button: &str, down: Option<bool>) -> Option<bool> {
        let bit = button_bit(button);
        let held = HELD.load(Ordering::Relaxed) & bit != 0;
        let down = down.unwrap_or(!held);
        if !mouse_button(button, down) {
            return None;
        }
        if down {
            HELD.fetch_or(bit, Ordering::Relaxed);
        } else {
            HELD.fetch_and(!bit, Ordering::Relaxed);
        }
        Some(down)
    }

    pub fn wheel(notches: i32) -> bool {
        send_mouse(MOUSEEVENTF_WHEEL, 0, 0, notches.wrapping_mul(WHEEL_DELTA) as u32)
    }

    fn send_keyboard(vk: u16, scan: u16, flags: u32) -> bool {
        let input = Input {
            input_type: INPUT_KEYBOARD,
            data: InputData { key: KeyboardInput { vk, scan, flags, time: 0, extra_info: 0 } },
        };
        unsafe { SendInput(1, &input, std::mem::size_of::<Input>() as c_int) == 1 }
    }

    /// Type `text` as Unicode: one down+up per UTF-16 code unit, so any layout
    /// is bypassed and the active keyboard language does not matter.
    pub fn type_unicode(text: &str) -> bool {
        for unit in text.encode_utf16() {
            if !send_keyboard(0, unit, KEYEVENTF_UNICODE) {
                return false;
            }
            if !send_keyboard(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP) {
                return false;
            }
        }
        true
    }

    /// Held-key virtual codes for a chord segment (`ctrl`, `alt`, `shift`, `win`).
    fn modifier_vk(name: &str) -> Option<u16> {
        Some(match name {
            "ctrl" | "control" => 0x11,
            "shift" => 0x10,
            "alt" => 0x12,
            "win" | "meta" | "cmd" | "super" => 0x5B,
            _ => return None,
        })
    }

    /// Virtual-key code for a key name, a single character, or `f1`..`f24`.
    fn vk_for(name: &str) -> Option<u16> {
        let named = match name {
            "enter" | "return" => 0x0D,
            "tab" => 0x09,
            "escape" | "esc" => 0x1B,
            "space" | "spacebar" => 0x20,
            "backspace" | "back" => 0x08,
            "delete" | "del" => 0x2E,
            "insert" | "ins" => 0x2D,
            "home" => 0x24,
            "end" => 0x23,
            "pageup" | "pgup" => 0x21,
            "pagedown" | "pgdn" => 0x22,
            "arrowleft" | "left" => 0x25,
            "arrowup" | "up" => 0x26,
            "arrowright" | "right" => 0x27,
            "arrowdown" | "down" => 0x28,
            "capslock" => 0x14,
            "printscreen" => 0x2C,
            "pause" => 0x13,
            "menu" | "contextmenu" => 0x5D,
            _ => {
                if let Some(number) = name.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
                    if (1..=24).contains(&number) {
                        return Some(0x70 + number - 1);
                    }
                }
                // Letters, digits and punctuation: the VK of a single ASCII
                // character is its upper-case code.
                let mut chars = name.chars();
                let (first, rest) = (chars.next()?, chars.next());
                if rest.is_some() || !first.is_ascii() {
                    return None;
                }
                first.to_ascii_uppercase() as u16
            }
        };
        Some(named)
    }

    /// `ctrl+c`, `alt+tab`, `shift+arrowleft`: hold the modifiers in order,
    /// tap the key, then release the modifiers in reverse.
    pub fn key_chord(spec: &str) -> bool {
        let segments: Vec<&str> =
            spec.split(['+', ',']).map(str::trim).filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return false;
        }
        let mut modifiers: Vec<u16> = Vec::new();
        let mut key: Option<u16> = None;
        for segment in &segments {
            let name = segment.to_ascii_lowercase();
            if let Some(vk) = modifier_vk(&name) {
                modifiers.push(vk);
            } else if let Some(vk) = vk_for(&name) {
                key = Some(vk);
            } else {
                return false;
            }
        }
        // A lone modifier ("ctrl") taps that key.
        let key = key.or_else(|| modifiers.pop());
        let Some(key) = key else {
            return false;
        };
        for &modifier in &modifiers {
            if !send_keyboard(modifier, 0, 0) {
                return false;
            }
        }
        let tapped = send_keyboard(key, 0, 0) && send_keyboard(key, 0, KEYEVENTF_KEYUP);
        for &modifier in modifiers.iter().rev() {
            send_keyboard(modifier, 0, KEYEVENTF_KEYUP);
        }
        tapped
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{arg_number, button_name, point_arg};

    #[test]
    fn mouse_arg_parsing() {
        assert_eq!(arg_number(&json!({ "x": 10.7 }), &["x"]), Some(10));
        assert_eq!(button_name(&json!({ "button": "RIGHT" })), "right");
        assert_eq!(button_name(&json!({})), "left");
        let nested = json!({ "from": { "x": 1, "y": 2 } });
        assert_eq!(point_arg(&nested, "from", &["fromX"], &["fromY"]), Some((1, 2)));
        let flat = json!({ "fromX": 3, "fromY": 4 });
        assert_eq!(point_arg(&flat, "from", &["fromX"], &["fromY"]), Some((3, 4)));
        assert_eq!(point_arg(&json!({ "fromX": 3 }), "from", &["fromX"], &["fromY"]), None);
    }

    #[cfg(windows)]
    #[test]
    fn base64_padding() {
        assert_eq!(super::base64_encode(b""), "");
        assert_eq!(super::base64_encode(b"f"), "Zg==");
        assert_eq!(super::base64_encode(b"fo"), "Zm8=");
        assert_eq!(super::base64_encode(b"foo"), "Zm9v");
    }
}
