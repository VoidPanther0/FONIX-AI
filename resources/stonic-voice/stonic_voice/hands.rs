//! Screen ke haath: dekhna, mouse aur keyboard.
//!
//! Beta ka dimagh (agent.py) screen par kaam kare to ye us ke haath hain. Is file
//! mein koi model nahi aur koi faisla nahi — sirf "tasveer lo", "yahan click
//! karo", "ye likho". Kahan click karna hai ye dimagh batata hai (ya UI-TARS,
//! aim.py); yahan sirf wo kaam hota hai. Jor screen.py mein hai.
//!
//! Teen baatein jo is file ko seedha rakhti hain:
//!
//!   1. Jagah hamesha screen ka HISSA hai (0..1), pixel nahi. Tasveer kis naap ki
//!      bheji gayi, ye upar wale ka masla hai; yahan (0.5, 0.5) hamesha beech hai.
//!   2. Mouse Windows ke "absolute" raaste se chalta hai (0..65535 = poori primary
//!      screen). Us mein display scaling (125%, 150%) ka koi dakhal nahi — wo
//!      ghalti jo pixel wale raaste par har click ko khiska deti hai, yahan ho hi
//!      nahi sakti.
//!   3. Tasveer Pillow ka ImageGrab leta hai, jo khud asli pixels deta hai.
//!
//! Likhna Unicode ke raaste se hai (har harf seedha), clipboard ke zariye nahi:
//! Urdu, Hindi aur emoji waise hi likhe jate hain aur user ka clipboard nahi badalta.
//!
//! Sirf Windows, sirf primary screen (asal computer agent ki tarah). Sab kaam ek
//! hi thread par, ek ke baad ek: mouse ek hai.
//!
//! Rust port of `hands.py`. Same public functions/types/constants/behavior.
//!
//! Do cheezein Python ki libraries ki jagah:
//!
//! - `PIL` (ImageGrab, Image, JPEG): Cargo.toml mein koi image crate nahi hai, is
//!   liye [`ImageCodec`] trait hai. Screen asli GDI se parhi jati hai
//!   ([`RgbaImage`]), magar resize aur JPEG likhna codec ka kaam hai. Codec na ho
//!   to `capture`/`zoom` saaf ghalti dete hain — jhooti kamyabi nahi.
//! - `ThreadPoolExecutor(max_workers=1)`: ek asli worker thread, kaam usi par ek
//!   ke baad ek (tokio channel se).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use parking_lot::Mutex as PLMutex;
use regex::Regex;

pub const IS_WINDOWS: bool = cfg!(windows);

// ── Ghaltiyan ────────────────────────────────────────────────────────────────

/// Haath ye kaam na kar sake. Matn angrezi mein: dimagh ko jata hai.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandsError {
    pub message: String,
}

impl HandsError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for HandsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HandsError {}

/// Kaam beech mein roka gaya (Stop, "ruk jao", Esc).
///
/// Python mein ye `HandsError` ki subclass hai; Rust mein inheritance nahi hoti,
/// is liye ye alag type hai jo [`HandsError`] mein badal jata hai.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandsStopped(pub HandsError);

impl HandsStopped {
    pub fn new() -> Self {
        Self(HandsError::new("Stopped."))
    }
}

impl Default for HandsStopped {
    fn default() -> Self {
        Self::new()
    }
}

impl From<HandsStopped> for HandsError {
    fn from(error: HandsStopped) -> Self {
        error.0
    }
}

/// User ne khud mouse hilaya: machine wapas us ki.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserTookMouse(pub HandsError);

impl UserTookMouse {
    pub fn new() -> Self {
        Self(HandsError::new("The user took the mouse."))
    }
}

impl Default for UserTookMouse {
    fn default() -> Self {
        Self::new()
    }
}

impl From<UserTookMouse> for HandsError {
    fn from(error: UserTookMouse) -> Self {
        error.0
    }
}

// ── Naap (sirf hisaab — koi Windows call nahi, is liye akele test hota hai) ───

/// Python ka `round` (banker's rounding): 0.5 bilkul beech ho to qareeb ka juft adad.
fn py_round(value: f64) -> f64 {
    let floor = value.floor();
    if (value - floor - 0.5).abs() <= f64::EPSILON {
        if (floor as i64) % 2 == 0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        value.round()
    }
}

/// Tasveer ka naap: lamba rukh `max_dim` tak, bari kabhi nahi hoti.
///
/// `multiple` > 1 ho to dono rukh us ke qareeb tareen mazrab par aate hain.
/// UI-TARS tasveer ko 28 ke mazrab par khud le aata hai aur jawab usi naap mein
/// deta hai; hum pehle hi wahan hon to us ka jawab seedha hamari tasveer ka hai.
pub fn fit_size(width: i64, height: i64, max_dim: i64, multiple: i64) -> (i64, i64) {
    let scale = (1.0f64).min(max_dim as f64 / width.max(height).max(1) as f64);
    let mut out_w = (1.0f64).max(py_round(width as f64 * scale)) as i64;
    let mut out_h = (1.0f64).max(py_round(height as f64 * scale)) as i64;
    if multiple > 1 {
        out_w = multiple.max(py_round(out_w as f64 / multiple as f64) as i64 * multiple);
        out_h = multiple.max(py_round(out_h as f64 / multiple as f64) as i64 * multiple);
    }
    (out_w, out_h)
}

/// Tasveer ka pixel -> screen ka hissa (pixel ka beech).
pub fn to_fraction(x: f64, y: f64, width: u32, height: u32) -> (f64, f64) {
    (
        ((x + 0.5) / width.max(1) as f64).clamp(0.0, 1.0),
        ((y + 0.5) / height.max(1) as f64).clamp(0.0, 1.0),
    )
}

/// Ek tasveer, model ko bhejne ke liye tayyar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shot {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub mime: String,
}

impl Shot {
    pub fn new(data: Vec<u8>, width: u32, height: u32, mime: impl Into<String>) -> Self {
        Self {
            data,
            width,
            height,
            mime: mime.into(),
        }
    }

    pub fn jpeg(data: Vec<u8>, width: u32, height: u32) -> Self {
        Self::new(data, width, height, "image/jpeg")
    }

    pub fn b64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(&self.data)
    }
}

// ── Keyboard ke naam ─────────────────────────────────────────────────────────
//
// Dimagh keys ke wohi naam likhta hai jo Anthropic ke computer tool mein hain
// ("Return", "ctrl+s", "Page_Down", "super"); aam naam ("enter", "win") bhi.

fn explicit_vk() -> &'static HashMap<&'static str, u16> {
    static VK: OnceLock<HashMap<&'static str, u16>> = OnceLock::new();
    VK.get_or_init(|| {
        let rows: &[(&str, u16)] = &[
            ("ctrl", 0x11),
            ("control", 0x11),
            ("control_l", 0xA2),
            ("control_r", 0xA3),
            ("ctrl_l", 0xA2),
            ("ctrl_r", 0xA3),
            ("shift", 0x10),
            ("shift_l", 0xA0),
            ("shift_r", 0xA1),
            ("alt", 0x12),
            ("alt_l", 0xA4),
            ("alt_r", 0xA5),
            ("option", 0x12),
            ("super", 0x5B),
            ("super_l", 0x5B),
            ("super_r", 0x5C),
            ("win", 0x5B),
            ("windows", 0x5B),
            ("meta", 0x5B),
            ("cmd", 0x5B),
            ("command", 0x5B),
            ("return", 0x0D),
            ("enter", 0x0D),
            ("kp_enter", 0x0D),
            ("escape", 0x1B),
            ("esc", 0x1B),
            ("tab", 0x09),
            ("space", 0x20),
            ("backspace", 0x08),
            ("delete", 0x2E),
            ("del", 0x2E),
            ("insert", 0x2D),
            ("ins", 0x2D),
            ("home", 0x24),
            ("end", 0x23),
            ("page_up", 0x21),
            ("pageup", 0x21),
            ("pgup", 0x21),
            ("prior", 0x21),
            ("page_down", 0x22),
            ("pagedown", 0x22),
            ("pgdn", 0x22),
            ("next", 0x22),
            ("up", 0x26),
            ("down", 0x28),
            ("left", 0x25),
            ("right", 0x27),
            ("caps_lock", 0x14),
            ("capslock", 0x14),
            ("num_lock", 0x90),
            ("numlock", 0x90),
            ("scroll_lock", 0x91),
            ("print", 0x2C),
            ("printscreen", 0x2C),
            ("print_screen", 0x2C),
            ("prtsc", 0x2C),
            ("pause", 0x13),
            ("menu", 0x5D),
            ("apps", 0x5D),
            ("kp_add", 0x6B),
            ("kp_subtract", 0x6D),
            ("kp_multiply", 0x6A),
            ("kp_divide", 0x6F),
            ("kp_decimal", 0x6E),
            ("volumeup", 0xAF),
            ("volume_up", 0xAF),
            ("volumedown", 0xAE),
            ("volume_down", 0xAE),
            ("volumemute", 0xAD),
            ("mute", 0xAD),
            ("playpause", 0xB3),
            ("play_pause", 0xB3),
            ("nexttrack", 0xB0),
            ("prevtrack", 0xB1),
            // Alamaton ke naam (US keyboard ki jagah — shortcuts isi par likhe jate hain).
            ("plus", 0xBB),
            ("equal", 0xBB),
            ("minus", 0xBD),
            ("comma", 0xBC),
            ("period", 0xBE),
            ("slash", 0xBF),
            ("semicolon", 0xBA),
            ("apostrophe", 0xDE),
            ("grave", 0xC0),
            ("backslash", 0xDC),
            ("bracketleft", 0xDB),
            ("bracketright", 0xDD),
            ("+", 0xBB),
            ("=", 0xBB),
            ("-", 0xBD),
            (",", 0xBC),
            (".", 0xBE),
            ("/", 0xBF),
            (";", 0xBA),
            ("'", 0xDE),
            ("`", 0xC0),
            ("\\", 0xDC),
            ("[", 0xDB),
            ("]", 0xDD),
        ];
        rows.iter().copied().collect()
    })
}

fn vk(name: &str) -> Option<u16> {
    if let Some(&code) = explicit_vk().get(name) {
        return Some(code);
    }
    if let Some(number) = name.strip_prefix('f') {
        if let Ok(number) = number.parse::<u16>() {
            if (1..=24).contains(&number) {
                return Some(0x6F + number);
            }
        }
    }
    if let Some(number) = name.strip_prefix("kp_") {
        if let Ok(number) = number.parse::<u16>() {
            if number <= 9 {
                return Some(0x60 + number);
            }
        }
    }
    let mut chars = name.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        if ch.is_ascii_alphabetic() {
            return Some(ch.to_ascii_uppercase() as u16);
        }
        if ch.is_ascii_digit() {
            return Some(ch as u16);
        }
    }
    None
}

/// Wo keys jo dabi hui (hold) reh sakti hain click ya scroll ke dauran.
pub const MODIFIERS: [u16; 12] = [
    0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5,
];

// Wo keys jin ke saath "extended" ka nishan lazmi hai — warna Shift ke saath
// teer (arrow) number pad ke ginti ban jate hain.
const EXTENDED: [u16; 24] = [
    0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2D, 0x2E, 0x5B, 0x5C, 0x5D, 0xA3, 0xA5, 0x6F,
    0x90, 0x2C, 0xAD, 0xAE, 0xAF, 0xB0, 0xB1, 0xB3,
];

fn is_extended(code: u16) -> bool {
    EXTENDED.contains(&code)
}

pub const MAX_CHORD_KEYS: usize = 6;
pub const MAX_CHORDS: usize = 40;

/// "ctrl+s" / "Return" / "Down Down Return" -> har dabao ki keys (virtual key codes).
///
/// `+` keys ko ek saath dabata hai; khali jagah alag alag dabao hain.
pub fn parse_keys(text: &str) -> Result<Vec<Vec<u16>>, HandsError> {
    static PLUS_SPACES: OnceLock<Regex> = OnceLock::new();
    static SPLIT_PLUS: OnceLock<Regex> = OnceLock::new();
    let plus_spaces = PLUS_SPACES.get_or_init(|| Regex::new(r"\s*\+\s*(?=\S)").unwrap());
    let split_plus = SPLIT_PLUS.get_or_init(|| Regex::new(r"\+(?=.)").unwrap());
    let cleaned = plus_spaces.replace_all(text.trim(), "+").into_owned();
    let mut chords: Vec<Vec<u16>> = Vec::new();
    for word in cleaned.split_whitespace() {
        let mut keys: Vec<u16> = Vec::new();
        for name in split_plus.split(word) {
            let code = vk(&name.to_lowercase()).or_else(|| vk(name));
            let Some(code) = code else {
                return Err(HandsError::new(format!(
                    "\"{name}\" is not a key I know. Use names like ctrl, shift, alt, win, Return, Escape, Tab, Up, F5, or a single letter."
                )));
            };
            keys.push(code);
        }
        if keys.is_empty() || keys.len() > MAX_CHORD_KEYS {
            return Err(HandsError::new(format!("\"{word}\" is not a key press.")));
        }
        chords.push(keys);
    }
    if chords.is_empty() {
        return Err(HandsError::new("No key was given."));
    }
    if chords.len() > MAX_CHORDS {
        return Err(HandsError::new(format!(
            "That is {} key presses in one call; send at most {MAX_CHORDS}.",
            chords.len()
        )));
    }
    Ok(chords)
}

/// Click ya scroll ke saath dabi hui keys ("shift", "ctrl+shift"). Khali = koi nahi.
pub fn modifier_keys(text: &str) -> Result<Vec<u16>, HandsError> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let keys: Vec<u16> = parse_keys(text)?.into_iter().flatten().collect();
    if keys.iter().any(|code| !MODIFIERS.contains(code)) {
        return Err(HandsError::new(
            "Only ctrl, shift, alt or win can be held during a click.",
        ));
    }
    Ok(keys)
}

// ── Windows ka SendInput (minimal extern "system", desktop.rs ki tarah) ─────

#[cfg(windows)]
mod sys {
    use super::HandsError;
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Point {
        pub x: i32,
        pub y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MouseInput {
        dx: i32,
        dy: i32,
        mouse_data: u32,
        flags: u32,
        time: u32,
        extra: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KeyInput {
        vk: u16,
        scan: u16,
        flags: u32,
        time: u32,
        extra: usize,
    }

    #[repr(C)]
    union InputUnion {
        mi: MouseInput,
        ki: KeyInput,
    }

    #[repr(C)]
    struct Input {
        kind: u32,
        data: InputUnion,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        size: u32,
        width: i32,
        height: i32,
        planes: u16,
        bit_count: u16,
        compression: u32,
        size_image: u32,
        x_pels: i32,
        y_pels: i32,
        clr_used: u32,
        clr_important: u32,
    }

    #[repr(C)]
    struct BitmapInfo {
        header: BitmapInfoHeader,
        colors: [u8; 4],
    }

    type Handle = *mut c_void;

    const INPUT_MOUSE: u32 = 0;
    const INPUT_KEYBOARD: u32 = 1;
    const KEY_EXTENDED: u32 = 0x0001;
    const KEY_UP: u32 = 0x0002;
    const KEY_UNICODE: u32 = 0x0004;
    const SRCCOPY: u32 = 0x00CC_0020;
    const DIB_RGB_COLORS: u32 = 0;
    const BI_RGB: u32 = 0;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendInput(count: u32, inputs: *const Input, size: i32) -> u32;
        fn GetCursorPos(point: *mut Point) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
        fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
        fn SetThreadDpiAwarenessContext(context: isize) -> isize;
        fn GetDC(hwnd: Handle) -> Handle;
        fn ReleaseDC(hwnd: Handle, hdc: Handle) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: Handle) -> Handle;
        fn CreateCompatibleBitmap(hdc: Handle, width: i32, height: i32) -> Handle;
        fn SelectObject(hdc: Handle, obj: Handle) -> Handle;
        fn BitBlt(
            dst: Handle,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            src: Handle,
            src_x: i32,
            src_y: i32,
            rop: u32,
        ) -> i32;
        fn GetDIBits(
            hdc: Handle,
            bitmap: Handle,
            start: u32,
            lines: u32,
            bits: *mut c_void,
            info: *mut BitmapInfo,
            usage: u32,
        ) -> i32;
        fn DeleteObject(obj: Handle) -> i32;
        fn DeleteDC(hdc: Handle) -> i32;
    }

    fn send_inputs(inputs: &[Input]) -> Result<(), HandsError> {
        if inputs.is_empty() {
            return Ok(());
        }
        let count = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<Input>() as i32,
            )
        };
        if count != inputs.len() as u32 {
            return Err(HandsError::new(
                "Windows did not accept the input (a protected or administrator window may be in front).",
            ));
        }
        Ok(())
    }

    fn send_one(input: Input) -> Result<(), HandsError> {
        send_inputs(&[input])
    }

    pub fn mouse(flags: u32, dx: i32, dy: i32, data: i32) -> Result<(), HandsError> {
        send_one(Input {
            kind: INPUT_MOUSE,
            data: InputUnion {
                mi: MouseInput {
                    dx,
                    dy,
                    mouse_data: data as u32,
                    flags,
                    time: 0,
                    extra: 0,
                },
            },
        })
    }

    pub fn key(code: u16, up: bool, extended: bool) -> Result<(), HandsError> {
        let flags = (if extended { KEY_EXTENDED } else { 0 }) | (if up { KEY_UP } else { 0 });
        let scan = unsafe { MapVirtualKeyW(code as u32, 0) } as u16;
        send_one(Input {
            kind: INPUT_KEYBOARD,
            data: InputUnion {
                ki: KeyInput {
                    vk: code,
                    scan,
                    flags,
                    time: 0,
                    extra: 0,
                },
            },
        })
    }

    pub fn unicode_batch(units: &[u16]) -> Result<(), HandsError> {
        let mut inputs = Vec::with_capacity(units.len() * 2);
        for &unit in units {
            inputs.push(Input {
                kind: INPUT_KEYBOARD,
                data: InputUnion {
                    ki: KeyInput {
                        vk: 0,
                        scan: unit,
                        flags: KEY_UNICODE,
                        time: 0,
                        extra: 0,
                    },
                },
            });
            inputs.push(Input {
                kind: INPUT_KEYBOARD,
                data: InputUnion {
                    ki: KeyInput {
                        vk: 0,
                        scan: unit,
                        flags: KEY_UNICODE | KEY_UP,
                        time: 0,
                        extra: 0,
                    },
                },
            });
        }
        send_inputs(&inputs)
    }

    pub fn cursor() -> (i32, i32) {
        let mut point = Point { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut point) };
        (point.x, point.y)
    }

    pub fn screen_size() -> (i32, i32) {
        unsafe { (GetSystemMetrics(0), GetSystemMetrics(1)) }
    }

    pub fn thread_init() {
        // PER_MONITOR_AWARE_V2: haathon ka thread asli pixels mein dekhe.
        unsafe { SetThreadDpiAwarenessContext(-4) };
    }

    pub fn grab() -> Result<super::RgbaImage, HandsError> {
        unsafe {
            let (width, height) = screen_size();
            let width = width.max(1);
            let height = height.max(1);
            let screen = GetDC(std::ptr::null_mut());
            if screen.is_null() {
                return Err(HandsError::new("The screen could not be read."));
            }
            let memory = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            let old = SelectObject(memory, bitmap);
            let copied = BitBlt(memory, 0, 0, width, height, screen, 0, 0, SRCCOPY);
            let mut info = BitmapInfo {
                header: BitmapInfoHeader {
                    size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    width,
                    height: -height,
                    planes: 1,
                    bit_count: 32,
                    compression: BI_RGB,
                    size_image: 0,
                    x_pels: 0,
                    y_pels: 0,
                    clr_used: 0,
                    clr_important: 0,
                },
                colors: [0; 4],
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
            SelectObject(memory, old);
            DeleteObject(bitmap);
            DeleteDC(memory);
            ReleaseDC(std::ptr::null_mut(), screen);
            if copied == 0 || lines == 0 {
                return Err(HandsError::new("The screen could not be read."));
            }
            // GDI BGRA deta hai; RgbaImage RGBA rakhta hai.
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            Ok(super::RgbaImage {
                data: pixels,
                width: width as u32,
                height: height as u32,
            })
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::HandsError;

    pub fn mouse(_flags: u32, _dx: i32, _dy: i32, _data: i32) -> Result<(), HandsError> {
        Err(HandsError::new("Screen control works on Windows only."))
    }

    pub fn key(_code: u16, _up: bool, _extended: bool) -> Result<(), HandsError> {
        Err(HandsError::new("Screen control works on Windows only."))
    }

    pub fn unicode_batch(_units: &[u16]) -> Result<(), HandsError> {
        Err(HandsError::new("Screen control works on Windows only."))
    }

    pub fn cursor() -> (i32, i32) {
        (0, 0)
    }

    pub fn screen_size() -> (i32, i32) {
        (1, 1)
    }

    pub fn thread_init() {}

    pub fn grab() -> Result<super::RgbaImage, HandsError> {
        Err(HandsError::new("Screen control works on Windows only."))
    }
}

const MOVE: u32 = 0x0001;
const ABSOLUTE: u32 = 0x8000;
const WHEEL: u32 = 0x0800;
const HWHEEL: u32 = 0x1000;
const WHEEL_NOTCH: i32 = 120;
const BUTTON_LEFT: (u32, u32) = (0x0002, 0x0004);
const BUTTON_RIGHT: (u32, u32) = (0x0008, 0x0010);
const BUTTON_MIDDLE: (u32, u32) = (0x0020, 0x0040);
const VK_RETURN: u16 = 0x0D;
const VK_TAB: u16 = 0x09;

fn button_flags(button: &str) -> Result<(u32, u32), HandsError> {
    match button {
        "left" => Ok(BUTTON_LEFT),
        "right" => Ok(BUTTON_RIGHT),
        "middle" => Ok(BUTTON_MIDDLE),
        other => Err(HandsError::new(format!(
            "\"{other}\" is not a mouse button."
        ))),
    }
}

fn send_key(code: u16, up: bool) -> Result<(), HandsError> {
    sys::key(code, up, is_extended(code))
}

fn send_mouse(flags: u32, dx: i32, dy: i32, data: i32) -> Result<(), HandsError> {
    sys::mouse(flags, dx, dy, data)
}

// Ek lambi tehreer ke harf ek saath nahi bheje jate: kuch apps tez aamad mein
// harf gira deti hain. Itne harf, phir chhota sa waqfa.
const TYPE_BURST: usize = 12;
const TYPE_GAP_SECS: f64 = 0.012;
pub const MAX_TYPE_CHARS: usize = 8000;
pub const MAX_WAIT_SECS: f64 = 30.0;
pub const MAX_SCROLL: i32 = 30;
pub const MAX_KEY_REPEAT: i32 = 100;

// ── Rokna ────────────────────────────────────────────────────────────────────

/// Python ka `threading.Event`: kisi bhi thread se set/clear, aur `wait` beech mein uthta hai.
struct Cancel {
    flag: Mutex<bool>,
    signal: Condvar,
}

impl Cancel {
    fn new() -> Self {
        Self {
            flag: Mutex::new(false),
            signal: Condvar::new(),
        }
    }

    fn set(&self) {
        if let Ok(mut flag) = self.flag.lock() {
            *flag = true;
        }
        self.signal.notify_all();
    }

    fn clear(&self) {
        if let Ok(mut flag) = self.flag.lock() {
            *flag = false;
        }
    }

    fn is_set(&self) -> bool {
        self.flag.lock().map(|flag| *flag).unwrap_or(false)
    }

    fn pause(&self, seconds: f64) -> Result<(), HandsError> {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds.max(0.0));
        let mut flag = self.flag.lock().map_err(|_| HandsError::new("Stopped."))?;
        loop {
            if *flag {
                return Err(HandsStopped::new().into());
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(());
            }
            let (next, _) = self
                .signal
                .wait_timeout(flag, deadline - now)
                .map_err(|_| HandsError::new("Stopped."))?;
            flag = next;
        }
    }

    fn check(&self) -> Result<(), HandsError> {
        if self.is_set() {
            Err(HandsStopped::new().into())
        } else {
            Ok(())
        }
    }
}

// ── Tasveer ka codec ─────────────────────────────────────────────────────────

/// Asli pixels: har pixel 4 byte, R, G, B, A.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// `PIL` ki jagah: resize aur JPEG likhna.
///
/// Cargo.toml mein koi image crate nahi hai, is liye ye crate khud JPEG nahi likh
/// sakta. Jo crate jode, wo is trait ka ek implementation `Hands::with_codec` ko
/// de. Bina codec ke tasveer wale kaam saaf ghalti dete hain.
pub trait ImageCodec: Send + Sync {
    fn resize(&self, image: &RgbaImage, width: u32, height: u32) -> RgbaImage;
    fn encode_jpeg(&self, image: &RgbaImage, quality: u8) -> Result<Vec<u8>, HandsError>;
}

fn encode(
    image: &RgbaImage,
    quality: i64,
    codec: &Option<Arc<dyn ImageCodec>>,
) -> Result<Shot, HandsError> {
    let Some(codec) = codec else {
        return Err(HandsError::new(
            "No image codec is set: this build cannot make a JPEG screenshot. Give Hands an ImageCodec.",
        ));
    };
    let data = codec.encode_jpeg(image, quality.clamp(0, 100) as u8)?;
    Ok(Shot::jpeg(data, image.width, image.height))
}

fn resize(
    image: &RgbaImage,
    width: u32,
    height: u32,
    codec: &Option<Arc<dyn ImageCodec>>,
) -> Result<RgbaImage, HandsError> {
    let Some(codec) = codec else {
        return Err(HandsError::new(
            "No image codec is set: this build cannot resize a screenshot. Give Hands an ImageCodec.",
        ));
    };
    Ok(codec.resize(image, width, height))
}

fn crop(image: &RgbaImage, left: u32, top: u32, right: u32, bottom: u32) -> RgbaImage {
    let width = right.saturating_sub(left);
    let height = bottom.saturating_sub(top);
    let mut data = Vec::with_capacity(width as usize * height as usize * 4);
    for row in top..bottom {
        let start = (row as usize * image.width as usize + left as usize) * 4;
        let end = start + width as usize * 4;
        data.extend_from_slice(&image.data[start..end]);
    }
    RgbaImage {
        data,
        width,
        height,
    }
}

fn grab_image() -> Result<RgbaImage, HandsError> {
    sys::grab()
}

fn cursor_fraction() -> (f64, f64) {
    let (x, y) = sys::cursor();
    let (width, height) = sys::screen_size();
    (
        x as f64 / width.max(1) as f64,
        y as f64 / height.max(1) as f64,
    )
}

fn absolute(fx: f64, fy: f64) -> (i32, i32) {
    (
        py_round(fx.clamp(0.0, 1.0) * 65535.0) as i32,
        py_round(fy.clamp(0.0, 1.0) * 65535.0) as i32,
    )
}

type LeftAt = Mutex<Option<(f64, f64)>>;

fn move_cursor(fx: f64, fy: f64, left_at: &LeftAt) -> Result<(), HandsError> {
    let (dx, dy) = absolute(fx, fy);
    send_mouse(MOVE | ABSOLUTE, dx, dy, 0)?;
    if let Ok(mut at) = left_at.lock() {
        *at = Some((fx, fy));
    }
    Ok(())
}

fn with_modifiers(
    keys: &[u16],
    cancel: &Cancel,
    action: impl FnOnce() -> Result<(), HandsError>,
) -> Result<(), HandsError> {
    let mut held: Vec<u16> = Vec::new();
    let result = (|| {
        for &code in keys {
            send_key(code, false)?;
            held.push(code);
        }
        if !held.is_empty() {
            cancel.pause(0.03)?;
        }
        action()
    })();
    for &code in held.iter().rev() {
        let _ = send_key(code, true);
    }
    result
}

// ── Ek thread, ek ke baad ek ─────────────────────────────────────────────────

type Job = Box<dyn FnOnce() + Send + 'static>;

/// Mouse, keyboard aur tasveer. `run()` ke zariye bulao: har kaam apne thread
/// par, ek ke baad ek.
pub struct Hands {
    pub available: bool,
    sender: tokio::sync::mpsc::UnboundedSender<Job>,
    cancel: Arc<Cancel>,
    // Jahan haathon ne cursor chhora (screen ka hissa). User ne is ke baad
    // mouse hilaya ho to agla kaam nahi hota.
    left_at: Arc<LeftAt>,
    codec: Option<Arc<dyn ImageCodec>>,
}

impl Hands {
    pub fn new() -> Self {
        Self::with_codec(None)
    }

    /// Codec ke saath: tasveer wale kaam isi se resize aur JPEG hoti hain.
    pub fn with_codec(codec: Option<Arc<dyn ImageCodec>>) -> Self {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<Job>();
        std::thread::Builder::new()
            .name("stonic-hands".to_string())
            .spawn(move || {
                if IS_WINDOWS {
                    sys::thread_init();
                }
                while let Some(job) = receiver.blocking_recv() {
                    job();
                }
            })
            .expect("stonic-hands thread");
        Self {
            available: IS_WINDOWS,
            sender,
            cancel: Arc::new(Cancel::new()),
            left_at: Arc::new(Mutex::new(None)),
            codec,
        }
    }

    /// Kaam haathon ke apne thread par, ek ke baad ek.
    pub async fn run<F, T>(&self, job: F) -> T
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        if self
            .sender
            .send(Box::new(move || {
                let _ = sender.send(job());
            }))
            .is_err()
        {
            panic!("hands worker");
        }
        receiver.await.expect("hands worker")
    }

    // ── Rokna ───────────────────────────────────────────────────────────────

    /// Chalta kaam (lambi tehreer, drag, intezar) abhi ruke. Kisi bhi thread se.
    pub fn cancel(&self) {
        self.cancel.set();
    }

    pub async fn resume(&self) {
        let cancel = self.cancel.clone();
        self.run(move || cancel.clear()).await;
    }

    /// Naya kaam: pichhli jagah ka hisaab nahi (user beech mein mouse chala chuka hoga).
    pub async fn forget_cursor(&self) {
        let left_at = self.left_at.clone();
        self.run(move || {
            if let Ok(mut at) = left_at.lock() {
                *at = None;
            }
        })
        .await;
    }

    // ── Dekhna ──────────────────────────────────────────────────────────────

    /// Poori primary screen, lamba rukh `max_dim` tak.
    pub async fn capture(
        &self,
        max_dim: i64,
        quality: i64,
        multiple: i64,
    ) -> Result<Shot, HandsError> {
        let codec = self.codec.clone();
        self.run(move || {
            let image = grab_image()?;
            let (width, height) =
                fit_size(image.width as i64, image.height as i64, max_dim, multiple);
            let image = if (width as u32, height as u32) != (image.width, image.height) {
                resize(&image, width.max(1) as u32, height.max(1) as u32, &codec)?
            } else {
                image
            };
            encode(&image, quality, &codec)
        })
        .await
    }

    /// Screen ka ek hissa (hisson mein: baayan, upar, daayan, neeche), bara kar ke.
    pub async fn zoom(
        &self,
        region: (f64, f64, f64, f64),
        max_dim: i64,
        quality: i64,
    ) -> Result<Shot, HandsError> {
        let codec = self.codec.clone();
        self.run(move || {
            let image = grab_image()?;
            let (left, top, right, bottom) = (
                region.0.clamp(0.0, 1.0),
                region.1.clamp(0.0, 1.0),
                region.2.clamp(0.0, 1.0),
                region.3.clamp(0.0, 1.0),
            );
            let box_ = (
                (left * image.width as f64) as u32,
                (top * image.height as f64) as u32,
                (right * image.width as f64).ceil() as u32,
                (bottom * image.height as f64).ceil() as u32,
            );
            if box_.2.saturating_sub(box_.0) < 8 || box_.3.saturating_sub(box_.1) < 8 {
                return Err(HandsError::new(
                    "That region is too small to zoom into. Give two opposite corners of the area.",
                ));
            }
            let crop = crop(&image, box_.0, box_.1, box_.2, box_.3);
            // Chhota hissa bara dikhe (parhne ke liye), magar teen guna se zyada nahi: us ke aage sirf dhundla hota hai.
            let scale = (max_dim as f64 / crop.width.max(crop.height).max(1) as f64).min(3.0);
            let width = ((crop.width as f64 * scale) as f64).round().max(1.0) as u32;
            let height = ((crop.height as f64 * scale) as f64).round().max(1.0) as u32;
            let image = resize(&crop, width, height, &codec)?;
            encode(&image, quality, &codec)
        })
        .await
    }

    // ── Mouse ───────────────────────────────────────────────────────────────

    /// Cursor abhi kahan hai (screen ka hissa).
    pub async fn cursor(&self) -> (f64, f64) {
        self.run(cursor_fraction).await
    }

    /// Haathon ke aakhri kaam ke baad user ne khud mouse hilaya?
    pub async fn user_moved(&self) -> Result<bool, HandsError> {
        let left_at = self.left_at.clone();
        self.run(move || {
            let at = *left_at
                .lock()
                .map_err(|_| HandsError::new("The hands are stuck."))?;
            let Some((left_x, left_y)) = at else {
                return Ok(false);
            };
            let (width, height) = sys::screen_size();
            let (width, height) = (width.max(1) as f64, height.max(1) as f64);
            let (fx, fy) = cursor_fraction();
            let moved = ((fx - left_x) * width).hypot((fy - left_y) * height);
            // 1080p par 60 pixel (asal computer agent wali hadd), bari screen par usi nisbat se.
            Ok(moved > 40.0f64.max(width * 0.031))
        })
        .await
    }

    /// Python ka `move` (Rust mein `move` keyword hai).
    pub async fn move_to(&self, fx: f64, fy: f64) -> Result<(), HandsError> {
        let cancel = self.cancel.clone();
        let left_at = self.left_at.clone();
        self.run(move || {
            cancel.check()?;
            move_cursor(fx, fy, &left_at)
        })
        .await
    }

    pub async fn click(
        &self,
        fx: f64,
        fy: f64,
        button: &str,
        count: i32,
        keys: &[u16],
    ) -> Result<(), HandsError> {
        let (down, up) = button_flags(button)?;
        let keys = keys.to_vec();
        let cancel = self.cancel.clone();
        let left_at = self.left_at.clone();
        self.run(move || {
            cancel.check()?;
            with_modifiers(&keys, &cancel, || {
                move_cursor(fx, fy, &left_at)?;
                cancel.pause(0.06)?; // app ko cursor ke aane ki khabar ho (hover), phir dabao
                for index in 0..count.clamp(1, 3) {
                    if index > 0 {
                        cancel.pause(0.07)?;
                    }
                    send_mouse(down, 0, 0, 0)?;
                    cancel.pause(0.03)?;
                    send_mouse(up, 0, 0, 0)?;
                }
                Ok(())
            })
        })
        .await
    }

    pub async fn drag(
        &self,
        start: (f64, f64),
        end: (f64, f64),
        keys: &[u16],
    ) -> Result<(), HandsError> {
        let (down, up) = BUTTON_LEFT;
        let keys = keys.to_vec();
        let cancel = self.cancel.clone();
        let left_at = self.left_at.clone();
        self.run(move || {
            cancel.check()?;
            with_modifiers(&keys, &cancel, || {
                move_cursor(start.0, start.1, &left_at)?;
                cancel.pause(0.08)?;
                send_mouse(down, 0, 0, 0)?;
                let result = (|| {
                    cancel.pause(0.1)?;
                    // Beech ke qadam: bohat si apps drag tab hi manti hain jab mouse chalta hua aaye.
                    let steps = 14;
                    for step in 1..=steps {
                        let ratio = step as f64 / steps as f64;
                        move_cursor(
                            start.0 + (end.0 - start.0) * ratio,
                            start.1 + (end.1 - start.1) * ratio,
                            &left_at,
                        )?;
                        cancel.pause(0.02)?;
                    }
                    cancel.pause(0.1)
                })();
                let _ = send_mouse(up, 0, 0, 0);
                result
            })
        })
        .await
    }

    pub async fn scroll(
        &self,
        direction: &str,
        amount: i32,
        at: Option<(f64, f64)>,
        keys: &[u16],
    ) -> Result<(), HandsError> {
        let notches = amount.clamp(1, MAX_SCROLL);
        let (flag, sign): (u32, i32) = match direction {
            "up" => (WHEEL, 1),
            "down" => (WHEEL, -1),
            "right" => (HWHEEL, 1),
            "left" => (HWHEEL, -1),
            other => {
                return Err(HandsError::new(format!(
                    "\"{other}\" is not a scroll direction."
                )));
            }
        };
        let keys = keys.to_vec();
        let cancel = self.cancel.clone();
        let left_at = self.left_at.clone();
        self.run(move || {
            cancel.check()?;
            with_modifiers(&keys, &cancel, || {
                if let Some((x, y)) = at {
                    move_cursor(x, y, &left_at)?;
                    cancel.pause(0.05)?;
                }
                for _ in 0..notches {
                    send_mouse(flag, 0, 0, sign * WHEEL_NOTCH)?;
                    cancel.pause(0.015)?;
                }
                if at.is_none() {
                    let (fx, fy) = cursor_fraction();
                    if let Ok(mut at) = left_at.lock() {
                        *at = Some((fx, fy));
                    }
                }
                Ok(())
            })
        })
        .await
    }

    // ── Keyboard ────────────────────────────────────────────────────────────

    /// Tehreer, harf ba harf — kisi bhi zubaan mein. Nayi line = Enter, tab = Tab.
    pub async fn type_text(&self, text: &str) -> Result<(), HandsError> {
        let text = text.to_string();
        if text.chars().count() > MAX_TYPE_CHARS {
            return Err(HandsError::new(format!(
                "That is {} characters; type at most {MAX_TYPE_CHARS} at a time, or write a file instead.",
                text.chars().count()
            )));
        }
        let cancel = self.cancel.clone();
        let left_at = self.left_at.clone();
        self.run(move || {
            cancel.check()?;
            let mut burst: Vec<u16> = Vec::new();
            let flush = |burst: &mut Vec<u16>| -> Result<(), HandsError> {
                if !burst.is_empty() {
                    sys::unicode_batch(burst)?;
                    burst.clear();
                    cancel.pause(TYPE_GAP_SECS)?;
                }
                Ok(())
            };
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            for ch in normalized.chars() {
                if ch == '\n' || ch == '\t' {
                    flush(&mut burst)?;
                    let code = if ch == '\n' { VK_RETURN } else { VK_TAB };
                    send_key(code, false)?;
                    send_key(code, true)?;
                    cancel.pause(TYPE_GAP_SECS)?;
                    continue;
                }
                let mut units = [0u16; 2];
                for unit in ch.encode_utf16(&mut units) {
                    burst.push(*unit);
                }
                if burst.len() >= TYPE_BURST {
                    flush(&mut burst)?;
                }
            }
            flush(&mut burst)?;
            let (fx, fy) = cursor_fraction();
            if let Ok(mut at) = left_at.lock() {
                *at = Some((fx, fy));
            }
            Ok(())
        })
        .await
    }

    /// Keys dabana. Har dabao mein keys tarteeb se dabti hain aur ulti tarteeb se uthti hain.
    pub async fn press(&self, chords: Vec<Vec<u16>>, repeat: i32) -> Result<(), HandsError> {
        let cancel = self.cancel.clone();
        let left_at = self.left_at.clone();
        self.run(move || {
            cancel.check()?;
            for _ in 0..repeat.clamp(1, MAX_KEY_REPEAT) {
                for chord in &chords {
                    let mut held: Vec<u16> = Vec::new();
                    let result = (|| {
                        for &code in chord {
                            send_key(code, false)?;
                            held.push(code);
                            cancel.pause(0.012)?;
                        }
                        Ok(())
                    })();
                    for &code in held.iter().rev() {
                        let _ = send_key(code, true);
                    }
                    result?;
                    cancel.pause(0.03)?;
                }
            }
            let (fx, fy) = cursor_fraction();
            if let Ok(mut at) = left_at.lock() {
                *at = Some((fx, fy));
            }
            Ok(())
        })
        .await
    }

    pub async fn wait(&self, seconds: f64) -> Result<(), HandsError> {
        let cancel = self.cancel.clone();
        self.run(move || cancel.pause(seconds.clamp(0.0, MAX_WAIT_SECS)))
            .await
    }
}

impl Default for Hands {
    fn default() -> Self {
        Self::new()
    }
}

// Mouse ek hai, aur Fonix mein use chalane wale do hain: ye haath (Beta ka
// dimagh) aur asal computer agent (chat, phone ya asal voice assistant ka diya
// hua kaam). App batati hai ke doosra kab chal raha hai (POST /beta/mouse); us
// dauran ye haath screen nahi chherte.
static TAKEN_ELSEWHERE: AtomicBool = AtomicBool::new(false);

pub fn set_mouse_taken(taken: bool) {
    TAKEN_ELSEWHERE.store(taken, Ordering::SeqCst);
}

pub fn mouse_taken() -> bool {
    TAKEN_ELSEWHERE.load(Ordering::SeqCst)
}

static SHARED: PLMutex<Option<Arc<Hands>>> = PLMutex::new(None);

/// Mouse ek hai, is liye haath bhi ek: har baat-cheet yehi istemal karti hai.
pub fn shared_hands() -> Arc<Hands> {
    let mut shared = SHARED.lock();
    shared.get_or_insert_with(|| Arc::new(Hands::new())).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_size_keeps_the_long_side() {
        assert_eq!(fit_size(1920, 1080, 1366, 1), (1366, 768));
        assert_eq!(fit_size(800, 600, 1000, 1), (800, 600));
        assert_eq!(fit_size(0, 0, 100, 1), (1, 1));
    }

    #[test]
    fn fit_size_snaps_to_a_multiple() {
        assert_eq!(fit_size(1920, 1080, 1366, 28), (1372, 756));
        assert_eq!(fit_size(10, 10, 100, 28), (28, 28));
    }

    #[test]
    fn fraction_is_the_pixel_centre() {
        assert_eq!(to_fraction(0.0, 0.0, 100, 100), (0.005, 0.005));
        assert_eq!(to_fraction(50.0, 50.0, 100, 100), (0.505, 0.505));
        assert_eq!(to_fraction(99.0, 99.0, 100, 100), (0.995, 0.995));
        assert_eq!(to_fraction(-5.0, 500.0, 100, 100), (0.0, 1.0));
        assert_eq!(to_fraction(0.0, 0.0, 0, 0), (0.5, 0.5));
    }

    #[test]
    fn absolute_uses_the_whole_windows_range() {
        assert_eq!(absolute(0.0, 1.0), (0, 65535));
        assert_eq!(absolute(0.5, 0.5), (32768, 32768));
        assert_eq!(absolute(-1.0, 2.0), (0, 65535));
    }

    #[test]
    fn keys_parse_chords_and_sequences() {
        assert_eq!(parse_keys("ctrl+s").unwrap(), vec![vec![0x11, 0x53]]);
        assert_eq!(parse_keys("Return").unwrap(), vec![vec![0x0D]]);
        assert_eq!(
            parse_keys("Down Down Return").unwrap(),
            vec![vec![0x28], vec![0x28], vec![0x0D]]
        );
        assert_eq!(
            parse_keys("shift + ctrl + a").unwrap(),
            vec![vec![0x10, 0x11, 0x41]]
        );
        assert_eq!(parse_keys("F5").unwrap(), vec![vec![0x74]]);
        assert_eq!(parse_keys("kp_3").unwrap(), vec![vec![0x63]]);
        assert_eq!(parse_keys("super+Tab").unwrap(), vec![vec![0x5B, 0x09]]);
    }

    #[test]
    fn keys_reject_the_unknown_and_the_absurd() {
        assert!(parse_keys("").is_err());
        assert!(parse_keys("   ").is_err());
        assert!(parse_keys("nonsense_key").is_err());
        assert!(parse_keys("ctrl+shift+alt+win+a+b+c").is_err());
        let many = vec!["a"; MAX_CHORDS + 1].join(" ");
        assert!(parse_keys(&many).is_err());
        assert!(parse_keys(&vec!["a"; MAX_CHORDS].join(" ")).is_ok());
    }

    #[test]
    fn modifiers_only_hold_modifiers() {
        assert_eq!(modifier_keys("").unwrap(), Vec::<u16>::new());
        assert_eq!(modifier_keys("shift").unwrap(), vec![0x10]);
        assert_eq!(modifier_keys("ctrl+shift").unwrap(), vec![0x11, 0x10]);
        assert!(modifier_keys("ctrl+a").is_err());
    }

    #[test]
    fn shot_base64_is_standard_padding() {
        let shot = Shot::jpeg(b"hi".to_vec(), 10, 20);
        assert_eq!(shot.b64(), "aGk=");
        assert_eq!(shot.mime, "image/jpeg");
    }

    #[test]
    fn known_keys_have_codes() {
        assert_eq!(vk("a"), Some(0x41));
        assert_eq!(vk("A"), Some(0x41));
        assert_eq!(vk("0"), Some(0x30));
        assert_eq!(vk("f24"), Some(0x87));
        assert_eq!(vk("kp_9"), Some(0x69));
        assert_eq!(vk("page_down"), Some(0x22));
        assert_eq!(vk("nope"), None);
    }
}
