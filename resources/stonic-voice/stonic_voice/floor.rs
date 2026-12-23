//! Baat-cheet ka ehsaas — "ye baat mujh se hai ya kisi aur se?"
//!
//! Port of `floor.py`. Public API and behaviour mirror the Python module.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

// ── Dimagh ka faisla, har jawab ke shuru mein ────────────────────────────────

pub const QUIET_TAG: &str = "<quiet";
pub const SPEAK_TAG: &str = "<for-me>";
pub const WHYS: [&str; 5] = ["aside", "self", "media", "wait", "rest"];
/// `<` se shuru matn itne huroof tak roka jata hai jab tak tag band (`>`) na ho.
pub const TAG_LIMIT: usize = 32;

fn why(inside: &str) -> String {
    let lower = inside.to_lowercase();
    WHYS.iter()
        .find(|name| lower.contains(**name))
        .map(|s| s.to_string())
        .unwrap_or_else(|| "other".to_string())
}

fn is_ws(c: char) -> bool {
    c.is_whitespace()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn strip_prefix_ws(s: &str) -> &str {
    s.trim_start_matches(is_ws)
}

/// Matches `_QUIET` at the start of a tag string (which ends with `>`).
/// Returns the `([^>]*)` group.
fn match_quiet(tag: &str) -> Option<String> {
    let inner = tag.strip_prefix('<')?;
    let inner = strip_prefix_ws(inner);
    let lower = inner.to_lowercase();
    if !lower.starts_with("quiet") {
        return None;
    }
    // \b after "quiet": next char (if any) must not be a word char.
    let rest = &inner["quiet".len()..];
    if let Some(c) = rest.chars().next() {
        if is_word_char(c) {
            return None;
        }
    }
    let gt = rest.find('>')?;
    Some(rest[..gt].to_string())
}

/// Matches `_SPEAK` against a tag string ending with `>`.
fn match_speak(tag: &str) -> bool {
    let mut chars: Vec<char> = tag.chars().collect();
    if chars.first() != Some(&'<') {
        return false;
    }
    let mut i = 1;
    let n = chars.len();
    while i < n && is_ws(chars[i]) {
        i += 1;
    }
    // "for"
    for expected in ['f', 'o', 'r'] {
        if i >= n || chars[i].to_ascii_lowercase() != expected {
            return false;
        }
        i += 1;
    }
    while i < n && (is_ws(chars[i]) || chars[i] == '_' || chars[i] == '-') {
        i += 1;
    }
    // "me"
    for expected in ['m', 'e'] {
        if i >= n || chars[i].to_ascii_lowercase() != expected {
            return false;
        }
        i += 1;
    }
    while i < n && is_ws(chars[i]) {
        i += 1;
    }
    if i < n && chars[i] == '/' {
        i += 1;
    }
    while i < n && is_ws(chars[i]) {
        i += 1;
    }
    if i < n && chars[i] == '>' {
        i += 1;
    } else {
        return false;
    }
    i == n
}

/// Jawab ka shuru → (faisla, wajah, bolne wala matn).
///
/// * `"wait"` — abhi pata nahi, shuru `<` hai aur tag abhi band nahi hua
/// * `"quiet"` — chup; wajah aside / self / media / wait / rest (na mile to "other")
/// * `"speak"` — bolo; matn `<for-me>` hata kar — ya jaisa tha
pub fn open_reply(start: &str) -> (String, String, String) {
    let text = strip_prefix_ws(start);
    if text.is_empty() {
        return ("wait".into(), "".into(), "".into());
    }
    if !text.starts_with('<') {
        return ("speak".into(), "".into(), start.to_string());
    }
    let close = text.find('>');
    let Some(close) = close else {
        if text.chars().count() < TAG_LIMIT {
            return ("wait".into(), "".into(), "".into());
        }
        if text.to_lowercase().starts_with(QUIET_TAG) {
            return ("quiet".into(), why(text), "".into());
        }
        return ("speak".into(), "".into(), start.to_string());
    };
    let tag = &text[..close + 1];
    if let Some(inside) = match_quiet(tag) {
        return ("quiet".into(), why(&inside), "".into());
    }
    if match_speak(tag) {
        let rest = strip_prefix_ws(&text[close + 1..]);
        return ("speak".into(), "".into(), rest.to_string());
    }
    ("speak".into(), "".into(), start.to_string())
}

/// Matches `_STRAY_SPEAK` at a char slice starting with `<`.
/// Returns the byte length consumed if matched.
fn match_stray_speak(s: &str) -> Option<usize> {
    if !s.starts_with('<') {
        return None;
    }
    let mut it = s.char_indices().peekable();
    // consume '<'
    it.next();
    let skip = |it: &mut std::iter::Peekable<std::str::CharIndices>, pred: &dyn Fn(char) -> bool| {
        while let Some(&(_, c)) = it.peek() {
            if pred(c) {
                it.next();
            } else {
                break;
            }
        }
    };
    skip(&mut it, &is_ws);
    if let Some(&(_, '/')) = it.peek() {
        it.next();
    }
    skip(&mut it, &is_ws);
    for expected in ['f', 'o', 'r'] {
        match it.next() {
            Some((_, c)) if c.to_ascii_lowercase() == expected => {}
            _ => return None,
        }
    }
    skip(&mut it, &|c| is_ws(c) || c == '_' || c == '-');
    for expected in ['m', 'e'] {
        match it.next() {
            Some((_, c)) if c.to_ascii_lowercase() == expected => {}
            _ => return None,
        }
    }
    skip(&mut it, &is_ws);
    if let Some(&(_, '/')) = it.peek() {
        it.next();
    }
    skip(&mut it, &is_ws);
    match it.next() {
        Some((idx, '>')) => Some(idx + 1),
        _ => None,
    }
}

/// Remove all stray `<for-me>` / `</for-me>` tags.
fn strip_stray_speak(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with('<') {
            if let Some(len) = match_stray_speak(&s[i..]) {
                i += len;
                continue;
            }
        }
        let c = s[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Bolne wale matn se bhatka hua `<for-me>` / `</for-me>` nikalta hai.
#[derive(Debug, Clone, Default)]
pub struct SpeakTagScrubber {
    held: String,
}

impl SpeakTagScrubber {
    pub fn new() -> Self {
        Self { held: String::new() }
    }

    pub fn feed(&mut self, text: &str) -> String {
        let joined = strip_stray_speak(&format!("{}{}", self.held, text));
        self.held.clear();
        let mut joined = joined;
        if let Some(cut) = joined.rfind('<') {
            let after = &joined[cut..];
            if !after.contains('>') && joined[cut..].chars().count() < TAG_LIMIT {
                let tail: String = after
                    .to_lowercase()
                    .chars()
                    .filter(|c| !(is_ws(*c) || *c == '_' || *c == '-' || *c == '/'))
                    .collect();
                if "<forme".starts_with(&tail) {
                    self.held = after.to_string();
                    joined.truncate(cut);
                }
            }
        }
        joined
    }

    pub fn flush(&mut self) {
        self.held.clear();
    }
}

/// Paigham ka text khatam (tool shuru hua ya paigham band) aur faisla abhi baqi tha.
pub fn settle_reply(start: &str, at_end: bool) -> (String, String, String) {
    let (verdict, why_, text) = open_reply(start);
    if verdict != "wait" {
        return (verdict, why_, text);
    }
    let lower = start.trim().to_lowercase();
    if lower.is_empty() {
        return if at_end {
            ("quiet".into(), "other".into(), "".into())
        } else {
            ("speak".into(), "".into(), "".into())
        };
    }
    if lower.starts_with("<q") {
        return ("quiet".into(), why(&lower), "".into());
    }
    ("speak".into(), "".into(), "".into())
}

// ── Haddein (settings.toml [floor]) ──────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct FloorLimits {
    pub enabled: bool,
    pub nudge_after_secs: f64,
    pub nudge_again_secs: f64,
    pub max_nudges: u32,
    pub resume_after_secs: f64,
    pub aside_hold_secs: f64,
    pub aside_memory_secs: f64,
}

impl Default for FloorLimits {
    fn default() -> Self {
        Self {
            enabled: true,
            nudge_after_secs: 8.0,
            nudge_again_secs: 20.0,
            max_nudges: 2,
            resume_after_secs: 5.0,
            aside_hold_secs: 15.0,
            aside_memory_secs: 180.0,
        }
    }
}

// ── Is PC ke signals ─────────────────────────────────────────────────────────

/// Is lamhe PC par kya hai. Khali = pata nahi (ya Windows nahi).
#[derive(Debug, Clone, Default)]
pub struct Signals {
    /// saamne wali window ki app ("chrome")
    pub app: String,
    /// us window ka unwan, chhota kiya hua
    pub title: String,
    /// saamne Fonix ki apni window hai
    pub own_window: bool,
    /// doosri apps jo is waqt mic istemal kar rahi hain
    pub mic_apps: Vec<String>,
    /// Koi app screen ko jagaye hue hai (video, presentation)
    pub video: bool,
}

pub const TITLE_LIMIT: usize = 70;

fn clip(text: &str, limit: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= limit {
        return joined;
    }
    let cut: String = joined.chars().take(limit.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

fn ago(secs: f64) -> String {
    let secs = secs.max(0.0);
    if secs < 60.0 {
        return format!("{} s", secs as i64);
    }
    if secs < 3600.0 {
        return format!("{} min", (secs / 60.0) as i64);
    }
    format!("{} h", (secs / 3600.0) as i64)
}

/// Fonix ki line ke aakhri do jumlon mein sawal hai?
pub fn asks(line: &str) -> bool {
    // re.sub(r"\[[^\]]*\]", " ", ...)
    let mut cleaned = String::new();
    let mut in_bracket = false;
    for c in line.chars() {
        if in_bracket {
            if c == ']' {
                in_bracket = false;
            }
        } else if c == '[' {
            in_bracket = true;
            cleaned.push(' ');
        } else {
            cleaned.push(c);
        }
    }
    let text = cleaned.trim().to_string();
    if text.is_empty() {
        return false;
    }
    // re.split(r"(?<=[.!?।؟])\s+", text)
    let mut sentences: Vec<String> = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        current.push(c);
        let is_end = matches!(c, '.' | '!' | '?' | '।' | '؟');
        if is_end && i + 1 < chars.len() && is_ws(chars[i + 1]) {
            // consume the whitespace run as the split separator
            let mut j = i + 1;
            while j < chars.len() && is_ws(chars[j]) {
                j += 1;
            }
            sentences.push(std::mem::take(&mut current));
            i = j;
            continue;
        }
        i += 1;
    }
    if !current.is_empty() {
        sentences.push(current);
    }
    let start = sentences.len().saturating_sub(2);
    let tail: String = sentences[start..].join(" ");
    tail.contains('?') || tail.contains('؟')
}

// ── Windows signals (raw FFI, no external crates) ────────────────────────────

#[cfg(windows)]
mod win {
    use super::{clip, Signals, TITLE_LIMIT};
    use std::ffi::c_void;

    type Hwnd = *mut c_void;
    type Handle = *mut c_void;
    type Hkey = *mut c_void;
    type Dword = u32;
    type Bool = i32;
    type Long = i32;
    type Ulong = u32;

    const QUERY_LIMITED: Dword = 0x1000;
    const SYSTEM_EXECUTION_STATE: i32 = 16;
    const DISPLAY_REQUIRED: u32 = 0x2;
    const HKEY_CURRENT_USER: Hkey = 0x80000001u32 as usize as Hkey;
    const KEY_READ: Dword = 0x20019;
    const ERROR_NO_MORE_ITEMS: Long = 259;
    const ERROR_SUCCESS: Long = 0;

    const MIC_KEY: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone";

    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> Hwnd;
        fn GetWindowTextLengthW(hwnd: Hwnd) -> i32;
        fn GetWindowTextW(hwnd: Hwnd, buf: *mut u16, max_count: i32) -> i32;
        fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut Dword) -> Dword;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: Dword, inherit: Bool, pid: Dword) -> Handle;
        fn QueryFullProcessImageNameW(
            handle: Handle,
            flags: Dword,
            buf: *mut u16,
            size: *mut Dword,
        ) -> Bool;
        fn CloseHandle(handle: Handle) -> Bool;
    }

    #[link(name = "powrprof")]
    extern "system" {
        fn CallNtPowerInformation(
            info_level: i32,
            input: *mut c_void,
            input_len: Ulong,
            output: *mut c_void,
            output_len: Ulong,
        ) -> Long;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: Hkey,
            subkey: *const u16,
            options: Dword,
            sam: Dword,
            result: *mut Hkey,
        ) -> Long;
        fn RegEnumKeyExW(
            hkey: Hkey,
            index: Dword,
            name: *mut u16,
            name_len: *mut Dword,
            reserved: *mut Dword,
            class: *mut u16,
            class_len: *mut Dword,
            last_write: *mut c_void,
        ) -> Long;
        fn RegQueryValueExW(
            hkey: Hkey,
            value_name: *const u16,
            reserved: *mut Dword,
            value_type: *mut Dword,
            data: *mut u8,
            data_len: *mut Dword,
        ) -> Long;
        fn RegCloseKey(hkey: Hkey) -> Long;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn image_path(pid: u32) -> String {
        unsafe {
            let handle = OpenProcess(QUERY_LIMITED, 0, pid);
            if handle.is_null() {
                return String::new();
            }
            let mut size: Dword = 1024;
            let mut buf = vec![0u16; size as usize];
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
            CloseHandle(handle);
            if ok == 0 {
                return String::new();
            }
            String::from_utf16_lossy(&buf[..size as usize])
        }
    }

    fn file_stem(path: &str) -> String {
        let base = path.rsplit(['\\', '/']).next().unwrap_or(path);
        match base.rfind('.') {
            Some(i) if i > 0 => base[..i].to_string(),
            _ => base.to_string(),
        }
    }

    fn foreground(parent_pid: u32) -> (String, String, bool) {
        unsafe {
            let window = GetForegroundWindow();
            if window.is_null() {
                return (String::new(), String::new(), false);
            }
            let mut pid: Dword = 0;
            GetWindowThreadProcessId(window, &mut pid);
            if parent_pid != 0 && pid == parent_pid {
                return (String::new(), String::new(), true);
            }
            let length = GetWindowTextLengthW(window);
            let mut buf = vec![0u16; (length.max(0) + 1) as usize];
            GetWindowTextW(window, buf.as_mut_ptr(), length + 1);
            let title = String::from_utf16_lossy(
                &buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())],
            );
            let app = file_stem(&image_path(pid));
            (app, title, false)
        }
    }

    fn screen_kept_awake() -> bool {
        unsafe {
            let mut state: Ulong = 0;
            let res = CallNtPowerInformation(
                SYSTEM_EXECUTION_STATE,
                std::ptr::null_mut(),
                0,
                &mut state as *mut Ulong as *mut c_void,
                std::mem::size_of::<Ulong>() as Ulong,
            );
            res == 0 && (state & DISPLAY_REQUIRED) != 0
        }
    }

    fn query_qword(key: Hkey, name: &str) -> Option<u64> {
        unsafe {
            let name_w = wide(name);
            let mut value_type: Dword = 0;
            let mut data: [u8; 8] = [0; 8];
            let mut len: Dword = 8;
            let res = RegQueryValueExW(
                key,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut value_type,
                data.as_mut_ptr(),
                &mut len,
            );
            if res != ERROR_SUCCESS {
                return None;
            }
            if len >= 8 {
                Some(u64::from_le_bytes(data))
            } else if len >= 4 {
                Some(u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as u64)
            } else {
                None
            }
        }
    }

    fn busy(root: Hkey, non_packaged: bool, skip: &str, found: &mut Vec<String>) {
        unsafe {
            let mut index: Dword = 0;
            loop {
                let mut name_buf = vec![0u16; 512];
                let mut name_len: Dword = name_buf.len() as Dword;
                let res = RegEnumKeyExW(
                    root,
                    index,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                if res != ERROR_SUCCESS {
                    return;
                }
                index += 1;
                let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                if name == "NonPackaged" || (non_packaged && name.to_lowercase() == skip) {
                    continue;
                }
                let mut sub: Hkey = std::ptr::null_mut();
                let name_w = wide(&name);
                if RegOpenKeyExW(root, name_w.as_ptr(), 0, KEY_READ, &mut sub) != ERROR_SUCCESS {
                    continue;
                }
                let stop = query_qword(sub, "LastUsedTimeStop");
                let start = query_qword(sub, "LastUsedTimeStart");
                RegCloseKey(sub);
                if stop == Some(0) && start.unwrap_or(0) != 0 {
                    if non_packaged {
                        let last = name.rsplit('#').next().unwrap_or(&name);
                        found.push(file_stem(last));
                    } else {
                        let first = name.split('_').next().unwrap_or(&name);
                        let tail = first.rsplit('.').next().unwrap_or(first);
                        found.push(tail.to_string());
                    }
                }
            }
        }
    }

    fn mic_apps(parent_pid: u32) -> Vec<String> {
        let own = if parent_pid != 0 {
            image_path(parent_pid).replace('\\', "#").to_lowercase()
        } else {
            String::new()
        };
        let mut found: Vec<String> = Vec::new();
        unsafe {
            let key_w = wide(MIC_KEY);
            let mut root: Hkey = std::ptr::null_mut();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                key_w.as_ptr(),
                0,
                KEY_READ,
                &mut root,
            ) != ERROR_SUCCESS
            {
                return Vec::new();
            }
            busy(root, false, &own, &mut found);
            let mut non_packaged: Hkey = std::ptr::null_mut();
            let np_w = wide("NonPackaged");
            if RegOpenKeyExW(root, np_w.as_ptr(), 0, KEY_READ, &mut non_packaged)
                == ERROR_SUCCESS
            {
                busy(non_packaged, true, &own, &mut found);
                RegCloseKey(non_packaged);
            }
            RegCloseKey(root);
        }
        let mut seen: Vec<String> = Vec::new();
        for name in found {
            if !name.is_empty()
                && !seen
                    .iter()
                    .any(|item: &String| item.to_lowercase() == name.to_lowercase())
            {
                seen.push(name);
            }
        }
        seen.truncate(4);
        seen
    }

    pub fn read_signals(parent_pid: u32) -> Signals {
        let (app, title, own) = std::panic::catch_unwind(|| foreground(parent_pid))
            .unwrap_or_else(|_| (String::new(), String::new(), false));
        let mic = std::panic::catch_unwind(|| mic_apps(parent_pid)).unwrap_or_default();
        let video = std::panic::catch_unwind(screen_kept_awake).unwrap_or(false);
        Signals {
            app,
            title: clip(&title, TITLE_LIMIT),
            own_window: own,
            mic_apps: mic,
            video,
        }
    }

}

#[cfg(not(windows))]
pub fn read_signals(_parent_pid: u32) -> Signals {
    Signals::default()
}

#[cfg(windows)]
pub fn read_signals(parent_pid: u32) -> Signals {
    win::read_signals(parent_pid)
}

// ── Moqe ki hidayat (dimagh ko user ki jagah jati hain, qaus mein) ───────────

pub const NUDGE_FIRST: &str = concat!(
    "(moment: it has been quiet for {silence} since you asked them something — \"{line}\" — and they have not answered.{between} ",
    "A person sitting with them would call them once, gently — a few words, the way you would say their name to get their attention. ",
    "If something shows they are busy right now (on a call, talking with someone), let it rest with <quiet:rest> instead.)"
);
pub const NUDGE_AGAIN: &str = concat!(
    "(moment: still no answer — {silence} of quiet since your last line.{between} They are probably busy or away from the desk. ",
    "A few easy words that leave it with them (\"no rush, tell me when you are free\") or simply <quiet:rest>. After this you wait for them.)"
);
pub const RESUME: &str = concat!(
    "(moment: your last line was cut off by talk that was not meant for you, and now it has been quiet for {silence}. ",
    "They did not hear the end of: \"{line}\". If it still matters, pick it back up in a sentence; otherwise let it rest with <quiet:rest>.)"
);
pub const BETWEEN: &str = " In between they were talking with someone else.";
pub const NOW: &str = " Right now — {parts}.";
pub const LINE_LIMIT: usize = 160;

pub type Clock = Box<dyn Fn() -> f64 + Send + Sync>;

/// Is PC ka haal, dimagh ke liye chhote tukron mein.
pub fn signal_parts(signals: Option<&Signals>) -> Vec<String> {
    let Some(signals) = signals else {
        return Vec::new();
    };
    let mut parts: Vec<String> = Vec::new();
    if signals.own_window {
        parts.push("on screen: your own window".to_string());
    } else if !signals.title.is_empty() || !signals.app.is_empty() {
        let shown = if !signals.title.is_empty() {
            format!("\"{}\"", signals.title)
        } else {
            "a window".to_string()
        };
        let mut line = format!("on screen: {shown}");
        if !signals.app.is_empty() {
            line.push_str(&format!(" in {}", signals.app));
        }
        parts.push(line);
    }
    if !signals.mic_apps.is_empty() {
        parts.push(format!(
            "also using the microphone: {}",
            signals.mic_apps.join(", ")
        ));
    }
    if signals.video {
        parts.push(
            "a video or call is keeping the screen awake, so its sound may be what you heard"
                .to_string(),
        );
    }
    parts
}

fn fmt_template(template: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (k, v) in pairs {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

fn local_hour_minute_ampm(wall_secs: f64) -> String {
    // Python: time.strftime("%I:%M %p", time.localtime(...)).lstrip("0")
    // No chrono dependency: compute from wall seconds in UTC offset-less form
    // is wrong for local time. Use the OS local time via a tiny FFI on Windows,
    // else fall back to UTC. To stay dependency-free we use libc-like `localtime`
    // only where available; here we approximate with the platform call below.
    let secs = wall_secs as i64;
    let _ = secs;
    local_time_hhmm(secs)
}

#[cfg(windows)]
fn local_time_hhmm(_secs: i64) -> String {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(st: *mut SystemTime);
    }
    let mut st = SystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    let h24 = st.hour as i32;
    let min = st.minute as i32;
    let (h12, ampm) = if h24 % 12 == 0 {
        (12, if h24 < 12 { "AM" } else { "PM" })
    } else {
        (h24 % 12, if h24 < 12 { "AM" } else { "PM" })
    };
    format!("{h12}:{min:02} {ampm}")
}

#[cfg(not(windows))]
fn local_time_hhmm(secs: i64) -> String {
    // Fallback: UTC. Good enough on non-Windows where signals are empty anyway.
    let day_secs = secs.rem_euclid(86400);
    let h24 = (day_secs / 3600) as i32;
    let min = ((day_secs % 3600) / 60) as i32;
    let (h12, ampm) = if h24 % 12 == 0 {
        (12, if h24 < 12 { "AM" } else { "PM" })
    } else {
        (h24 % 12, if h24 < 12 { "AM" } else { "PM" })
    };
    format!("{h12}:{min:02} {ampm}")
}

/// Ek baat-cheet ka "floor" — kaun bol raha hai, kis se, aur Fonix ka moqa kab hai.
pub struct Floor {
    pub limits: FloorLimits,
    clock: Clock,
    wall: Clock,
    // Fonix.
    bot_speaking: bool,
    line: String,
    spoke_at: Option<f64>,
    asked: bool,
    nudges: u32,
    cue_line: bool,
    initiative: bool,
    // User.
    user_speaking: bool,
    user_at: Option<f64>,
    cut_pending: bool,
    resume: bool,
    resume_line: String,
    // Faisle.
    pending: Option<String>,
    aside_at: Option<f64>,
    asides: u32,
    waiting: bool,
}

impl Floor {
    pub fn new(limits: FloorLimits) -> Self {
        let start = Instant::now();
        let clock: Clock = Box::new(move || start.elapsed().as_secs_f64());
        let wall: Clock = Box::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0)
        });
        Self::with_clocks(limits, clock, wall)
    }

    pub fn with_clocks(limits: FloorLimits, clock: Clock, wall: Clock) -> Self {
        Self {
            limits,
            clock,
            wall,
            bot_speaking: false,
            line: String::new(),
            spoke_at: None,
            asked: false,
            nudges: 0,
            cue_line: false,
            initiative: false,
            user_speaking: false,
            user_at: None,
            cut_pending: false,
            resume: false,
            resume_line: String::new(),
            pending: None,
            aside_at: None,
            asides: 0,
            waiting: false,
        }
    }

    // ── Pipeline se ─────────────────────────────────────────────────────────

    pub fn reply_started(&mut self) {
        self.line.clear();
    }

    pub fn stonic_text(&mut self, text: &str) {
        self.line.push_str(text);
    }

    pub fn bot_speaking(&mut self, speaking: bool) {
        let now = (self.clock)();
        if speaking {
            if !self.bot_speaking && self.pending.is_none() {
                self.cut_pending = false;
            }
            self.bot_speaking = true;
            return;
        }
        if !self.bot_speaking {
            return;
        }
        self.bot_speaking = false;
        self.spoke_at = Some(now);
        if self.cut_pending {
            self.asked = false;
            self.resume_line = self.line.clone();
            return;
        }
        self.asked = asks(&self.line) && !self.initiative;
        if !self.cue_line {
            self.nudges = 0;
        }
    }

    pub fn user_speaking(&mut self, speaking: bool) {
        let now = (self.clock)();
        if speaking && self.bot_speaking {
            self.cut_pending = true;
        }
        self.user_speaking = speaking;
        self.user_at = Some(now);
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// User ka mukammal jumla aaya: dimagh ke liye moment ka note.
    pub fn heard(&mut self, signals: Option<&Signals>) -> String {
        let now = (self.clock)();
        self.pending = Some("user".to_string());
        self.cue_line = false;
        self.initiative = false;
        let wall_secs = (self.wall)();
        let mut parts: Vec<String> =
            vec![local_hour_minute_ampm(wall_secs).trim_start_matches('0').to_string()];
        if self.cut_pending {
            parts.push("they started while you were still speaking".to_string());
        } else if self.spoke_at.is_none() {
            parts.push("you have not spoken yet".to_string());
        } else {
            let mut s = format!(
                "you last spoke {} ago",
                ago(now - self.spoke_at.unwrap_or(now))
            );
            if self.asked {
                s.push_str(" and asked them something");
            }
            parts.push(s);
        }
        if self.asides > 0
            && self.aside_at.is_some()
            && now - self.aside_at.unwrap_or(now) <= self.limits.aside_memory_secs
        {
            let count = if self.asides == 1 {
                "1 line".to_string()
            } else {
                format!("{} lines", self.asides)
            };
            parts.push(format!(
                "just before this, {count} not meant for you (last {} ago) — they may still be talking with that person",
                ago(now - self.aside_at.unwrap_or(now))
            ));
        }
        if self.waiting {
            parts.push("they had asked you to wait".to_string());
        }
        parts.extend(signal_parts(signals));
        parts.push("begin with <for-me> or <quiet:…>".to_string());
        format!("[moment: {}]", parts.join(" · "))
    }

    /// Agli line Fonix ki apni pehal hai, kisi sawal ka jawab nahi.
    pub fn initiative(&mut self) {
        self.initiative = true;
    }

    /// Moqe ki hidayat mein is lamhe ka haal — faisle ke liye.
    pub fn with_signals(cue: &str, signals: Option<&Signals>) -> String {
        let parts = signal_parts(signals);
        if parts.is_empty() || !cue.ends_with(')') {
            return cue.to_string();
        }
        let now = fmt_template(NOW, &[("parts", &parts.join("; "))]);
        format!("{}{})", &cue[..cue.len() - 1], now)
    }

    /// Dimagh ka faisla — `kind` "speak" ya "quiet". Sirf intezar wale jumle / moqe par lagta hai.
    pub fn decided(&mut self, kind: &str, why: &str) {
        let source = self.pending.take();
        let Some(source) = source else {
            return;
        };
        let now = (self.clock)();
        if source == "cue" {
            if kind == "speak" {
                self.cue_line = true;
            }
            return;
        }
        let cut = std::mem::replace(&mut self.cut_pending, false);
        if kind == "speak" {
            self.asides = 0;
            self.waiting = false;
            self.resume = false;
            return;
        }
        if why == "wait" {
            self.waiting = true;
            self.asked = false;
            self.resume = false;
            return;
        }
        self.aside_at = Some(now);
        self.asides += 1;
        if cut && !self.resume_line.trim().is_empty() {
            self.resume = true;
        }
    }

    /// Khamoshi mein Fonix ka moqa? Hidayat (dimagh ko jati hai) ya None.
    pub fn due(&mut self, busy: bool) -> Option<String> {
        if busy
            || self.pending.is_some()
            || self.waiting
            || self.bot_speaking
            || self.user_speaking
        {
            return None;
        }
        let now = (self.clock)();
        let mut marks: Vec<f64> = Vec::new();
        if let Some(at) = self.spoke_at {
            marks.push(at);
        }
        if let Some(at) = self.user_at {
            marks.push(at);
        }
        if marks.is_empty() {
            return None;
        }
        let last = marks.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let silence = now - last;
        if let Some(at) = self.aside_at {
            if now - at < self.limits.aside_hold_secs {
                return None;
            }
        }
        let between = if self.asides > 0 { BETWEEN } else { "" };
        if self.resume && silence >= self.limits.resume_after_secs {
            self.resume = false;
            self.pending = Some("cue".to_string());
            return Some(fmt_template(
                RESUME,
                &[
                    ("silence", &ago(silence)),
                    ("line", &clip(&self.resume_line, LINE_LIMIT)),
                ],
            ));
        }
        if self.asked && self.nudges < self.limits.max_nudges {
            let wait = if self.nudges == 0 {
                self.limits.nudge_after_secs
            } else {
                self.limits.nudge_again_secs
            };
            if silence >= wait {
                self.nudges += 1;
                self.pending = Some("cue".to_string());
                let template = if self.nudges == 1 {
                    NUDGE_FIRST
                } else {
                    NUDGE_AGAIN
                };
                return Some(fmt_template(
                    template,
                    &[
                        ("silence", &ago(silence)),
                        ("line", &clip(&self.line, LINE_LIMIT)),
                        ("between", between),
                    ],
                ));
            }
        }
        None
    }
}
