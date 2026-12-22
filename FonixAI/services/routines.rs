// Port of FONIX-GEN1/Fonix/services/routines.js.
// Reminders and recurring instructions: time-rule parsing, next-fire math,
// quiet hours, and the routine engine with JSON storage on disk.
// The setTimeout loop is not ported: call tick() from your scheduler.

use std::collections::{hash_map::DefaultHasher, HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use serde_json::{json, Value};

pub const ALL_DAYS: [i64; 7] = [1, 2, 3, 4, 5, 6, 7];
pub const KINDS: [&str; 4] = ["say", "prompt", "task", "builtin"];
pub const STARTUP_WINDOW_SECONDS: i64 = 3 * 60;
pub const CALM_SECONDS: i64 = 10;

const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
    "December",
];

pub fn grace_seconds(kind: &str) -> i64 {
    match kind {
        "prompt" | "builtin" => 45 * 60,
        "task" => 6 * 3600,
        _ => 2 * 3600,
    }
}

// ── local time ─────────────────────────────────────────────────────────────
// JS Date works in the machine's local zone. Without a time crate we take the
// current UTC offset once and apply it to every date.

#[cfg(windows)]
mod win_time {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct SystemTime {
        pub year: u16,
        pub month: u16,
        pub day_of_week: u16,
        pub day: u16,
        pub hour: u16,
        pub minute: u16,
        pub second: u16,
        pub milliseconds: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(out: *mut SystemTime);
        fn GetSystemTime(out: *mut SystemTime);
    }

    fn seconds_of(st: &SystemTime) -> i64 {
        let days = super::days_from_civil(st.year as i64, st.month as i64, st.day as i64);
        days * 86400 + st.hour as i64 * 3600 + st.minute as i64 * 60 + st.second as i64
    }

    pub fn current_offset_seconds() -> i64 {
        let mut local = SystemTime::default();
        let mut utc = SystemTime::default();
        unsafe {
            GetLocalTime(&mut local);
            GetSystemTime(&mut utc);
        }
        seconds_of(&local) - seconds_of(&utc)
    }
}

// shortcut: one UTC offset for the whole process, so a routine that crosses a
// daylight-saving change can be an hour off; upgrade with a timezone crate.
fn local_offset_seconds() -> i64 {
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        #[cfg(windows)]
        {
            win_time::current_offset_seconds()
        }
        #[cfg(not(windows))]
        {
            0
        }
    })
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { y + 1 } else { y }, month, day)
}

#[derive(Clone, Copy, Debug)]
struct LocalDate {
    year: i64,
    month0: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    weekday: i64, // 0 = Sunday, like Date#getDay
}

fn local_parts(ms: i64) -> LocalDate {
    let local_secs = ms.div_euclid(1000) + local_offset_seconds();
    let days = local_secs.div_euclid(86400);
    let secs = local_secs.rem_euclid(86400);
    let (year, month, day) = civil_from_days(days);
    LocalDate {
        year,
        month0: month - 1,
        day,
        hour: secs / 3600,
        minute: (secs % 3600) / 60,
        second: secs % 60,
        weekday: (days + 4).rem_euclid(7),
    }
}

/// What `new Date(year, month, day, hour, minute)` gives, in epoch ms.
fn local_ms(year: i64, month0: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
    let year = year + month0.div_euclid(12);
    let month0 = month0.rem_euclid(12);
    let days = days_from_civil(year, month0 + 1, 1) + (day - 1);
    days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1000 - local_offset_seconds() * 1000
}

fn last_day_of_month(year: i64, month0: i64) -> i64 {
    let year = year + month0.div_euclid(12);
    let month0 = month0.rem_euclid(12);
    let (next_year, next_month) = if month0 == 11 { (year + 1, 1) } else { (year, month0 + 2) };
    civil_from_days(days_from_civil(next_year, next_month, 1) - 1).2
}

fn iso_weekday(date: LocalDate) -> i64 {
    if date.weekday == 0 { 7 } else { date.weekday }
}

fn pad2(value: i64) -> String {
    format!("{value:02}")
}

fn format_stamp(ms: i64) -> String {
    let date = local_parts(ms);
    format!(
        "{}-{}-{} {}:{}",
        date.year,
        pad2(date.month0 + 1),
        pad2(date.day),
        pad2(date.hour),
        pad2(date.minute)
    )
}

// ── value helpers ─────────────────────────────────────────────────────────

fn js_number_text(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// JS `String(value)` for the JSON values routines carry.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                js_number_text(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS `String(value)` where a missing property is `undefined`.
fn display(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(value) => js_string(value),
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Bool(false)) => 0.0,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let text = s.trim();
            if text.is_empty() { 0.0 } else { text.parse::<f64>().unwrap_or(f64::NAN) }
        }
        Some(_) => f64::NAN,
    }
}

fn parse_int_text(text: &str) -> Option<i64> {
    let value = text.trim();
    let bytes = value.as_bytes();
    let digits = match bytes.first() {
        Some(b'+') | Some(b'-') => &bytes[1..],
        _ => bytes,
    };
    if digits.is_empty() || !digits.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse::<i64>().ok()
}

/// Python-style int(): whole numbers only, no trailing garbage.
fn int_value(value: Option<&Value>) -> Result<i64, String> {
    if let Some(Value::Number(n)) = value {
        if let Some(f) = n.as_f64() {
            if f.is_finite() {
                return Ok(f.trunc() as i64);
            }
        }
    }
    match value {
        None => Err("'undefined' is not a whole number".to_string()),
        Some(other) => {
            let text = js_string(other);
            match parse_int_text(&text) {
                Some(parsed) => Ok(parsed),
                None => Err(format!("'{text}' is not a whole number")),
            }
        }
    }
}

fn clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ── rules ─────────────────────────────────────────────────────────────────

/// "8.30", "08:30", "830" -> (hour, minute).
pub fn parse_hhmm(value: &Value) -> Result<(i64, i64), String> {
    let text = js_string(value).trim().replace('.', ":");
    let colon = text.find(':');
    let (hour_text, minute_text) = match colon {
        Some(at) => (&text[..at], &text[at + 1..]),
        None => (text.as_str(), ""),
    };
    let hour = parse_int_text(hour_text);
    let minute = if minute_text.is_empty() { Some(0) } else { parse_int_text(minute_text) };
    let (Some(hour), Some(minute)) = (hour, minute) else {
        return Err(format!("'{}' is not a time of day (HH:MM)", js_string(value)));
    };
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
        return Err(format!("'{}' is not a time of day (HH:MM)", js_string(value)));
    }
    Ok((hour, minute))
}

pub fn hhmm(value: &Value) -> Result<String, String> {
    let (hour, minute) = parse_hhmm(value)?;
    Ok(format!("{}:{}", pad2(hour), pad2(minute)))
}

/// Days are ISO numbers, 1 = Monday .. 7 = Sunday.
pub fn parse_days(value: Option<&Value>) -> Result<Vec<i64>, String> {
    let empty_string = matches!(value, Some(Value::String(s)) if s.is_empty());
    if value.is_none() || matches!(value, Some(Value::Null)) || empty_string {
        return Ok(ALL_DAYS.to_vec());
    }
    if let Some(Value::Array(items)) = value {
        if items.is_empty() {
            return Ok(ALL_DAYS.to_vec());
        }
    }
    let items: Vec<Value> = match value {
        Some(Value::Array(items)) => items.clone(),
        Some(other) => js_string(other)
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .map(|part| json!(part))
            .collect(),
        None => Vec::new(),
    };
    let mut days = HashSet::new();
    for item in items {
        let text = js_string(&item).trim().to_string();
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(day) = text.parse::<i64>() {
            if (1..=7).contains(&day) {
                days.insert(day);
            }
        }
    }
    if days.is_empty() {
        return Err("days are numbers 1-7, where 1 is Monday".to_string());
    }
    let mut out: Vec<i64> = days.into_iter().collect();
    out.sort_unstable();
    Ok(out)
}

/// The first moment strictly after `after_ms` that `rule` fires, or None.
pub fn next_fire(rule: &Value, after_ms: i64) -> Result<Option<i64>, String> {
    let empty = json!({});
    let r = if rule.is_object() { rule } else { &empty };
    let after = local_parts(after_ms);
    let kind = r.get("type").and_then(Value::as_str).unwrap_or("");

    if kind == "once" {
        let at = number(r.get("at_ts"));
        if !at.is_finite() {
            return Err("a once rule needs 'at_ts'".to_string());
        }
        let at_ms = at.trunc() as i64;
        return Ok(if at_ms > after_ms { Some(at_ms) } else { None });
    }

    let days: HashSet<i64> = match r.get("days") {
        Some(Value::Array(items)) if !items.is_empty() => items.iter().filter_map(Value::as_i64).collect(),
        _ => ALL_DAYS.into_iter().collect(),
    };

    if kind == "weekly" {
        let (hour, minute) = parse_hhmm(r.get("time").unwrap_or(&Value::Null))?;
        for i in 0..8 {
            let candidate = local_ms(after.year, after.month0, after.day + i, hour, minute, 0);
            if candidate > after_ms && days.contains(&iso_weekday(local_parts(candidate))) {
                return Ok(Some(candidate));
            }
        }
        return Ok(None);
    }

    if kind == "monthly" {
        let (hour, minute) = parse_hhmm(r.get("time").unwrap_or(&Value::Null))?;
        let want = int_value(r.get("day"))?;
        let mut year = after.year;
        let mut month0 = after.month0;
        for _ in 0..14 {
            // Day 31 means the month's last day in a shorter month.
            let last = last_day_of_month(year, month0);
            let day = want.min(last);
            let candidate = local_ms(year, month0, day, hour, minute, 0);
            if candidate > after_ms {
                return Ok(Some(candidate));
            }
            if month0 == 11 {
                year += 1;
                month0 = 0;
            } else {
                month0 += 1;
            }
        }
        return Ok(None);
    }

    if kind == "interval" {
        let step = int_value(r.get("minutes"))?.max(5);
        let start_value = r.get("start").filter(|v| truthy(Some(*v))).cloned().unwrap_or(json!("00:00"));
        let end_value = r.get("end").filter(|v| truthy(Some(*v))).cloned().unwrap_or(json!("23:59"));
        let (start_hour, start_minute) = parse_hhmm(&start_value)?;
        let (end_hour, end_minute) = parse_hhmm(&end_value)?;
        for i in 0..8 {
            let base = local_ms(after.year, after.month0, after.day + i, 0, 0, 0);
            let base_date = local_parts(base);
            if !days.contains(&iso_weekday(base_date)) {
                continue;
            }
            let start = local_ms(base_date.year, base_date.month0, base_date.day, start_hour, start_minute, 0);
            let end = local_ms(base_date.year, base_date.month0, base_date.day, end_hour, end_minute, 0);
            let mut candidate = start;
            if after_ms >= start {
                let done = (after_ms - start) / (step * 60 * 1000) + 1;
                candidate = start + step * done * 60 * 1000;
            }
            if start <= candidate && candidate <= end && candidate > after_ms {
                return Ok(Some(candidate));
            }
        }
        return Ok(None);
    }

    Ok(None)
}

pub fn describe_rule(rule: &Value) -> String {
    let empty = json!({});
    let r = if rule.is_object() { rule } else { &empty };
    let kind = r.get("type").and_then(Value::as_str).unwrap_or("");
    let days: Vec<Value> = match r.get("days") {
        Some(Value::Array(items)) if !items.is_empty() => items.clone(),
        _ => ALL_DAYS.iter().map(|day| json!(day)).collect(),
    };
    let same = days.len() == ALL_DAYS.len()
        && days.iter().zip(ALL_DAYS.iter()).all(|(day, expected)| day.as_i64() == Some(*expected));
    let on = if same {
        String::new()
    } else {
        format!(" on days {} (1=Mon)", days.iter().map(js_string).collect::<Vec<_>>().join(","))
    };
    match kind {
        "once" => format!("once at {}", format_stamp(number(r.get("at_ts")).trunc() as i64)),
        "weekly" => format!("at {}{}", display(r.get("time")), if on.is_empty() { " every day".to_string() } else { on }),
        "monthly" => format!("on day {} of every month at {}", display(r.get("day")), display(r.get("time"))),
        "interval" => {
            let start = r.get("start").filter(|v| truthy(Some(*v))).map(js_string).unwrap_or_else(|| "00:00".to_string());
            let end = r.get("end").filter(|v| truthy(Some(*v))).map(js_string).unwrap_or_else(|| "23:59".to_string());
            format!("every {} min, {}-{}{}", display(r.get("minutes")), start, end, on)
        }
        _ => kind.to_string(),
    }
}

/// A tool call's WHEN fields as a rule.
pub fn rule_from_args(args: &Value) -> Result<Value, String> {
    let empty = json!({});
    let a = if args.is_object() { args } else { &empty };
    let days = parse_days(a.get("days"))?;
    let time_of_day = if truthy(a.get("time")) { a.get("time") } else { a.get("daily") };

    if truthy(a.get("every_minutes")) {
        let minutes = int_value(a.get("every_minutes"))?;
        if minutes < 5 {
            return Err("every_minutes must be at least 5".to_string());
        }
        let mut start = "00:00".to_string();
        let mut end = "23:59".to_string();
        if truthy(a.get("between")) {
            let text = js_string(a.get("between").unwrap_or(&Value::Null)).replace(' ', "");
            let dash = text.find('-');
            let (first, last) = match dash {
                Some(at) => (&text[..at], &text[at + 1..]),
                None => (text.as_str(), ""),
            };
            start = hhmm(&json!(first))?;
            end = hhmm(&json!(last))?;
        }
        return Ok(json!({ "type": "interval", "minutes": minutes, "start": start, "end": end, "days": days }));
    }

    if truthy(a.get("monthly_day")) {
        let day = int_value(a.get("monthly_day"))?;
        if !(1..=31).contains(&day) {
            return Err("monthly_day is 1-31".to_string());
        }
        let Some(time_of_day) = time_of_day.filter(|v| truthy(Some(*v))) else {
            return Err("a monthly routine needs a time (HH:MM)".to_string());
        };
        return Ok(json!({ "type": "monthly", "day": day, "time": hhmm(time_of_day)? }));
    }

    if let Some(time_of_day) = time_of_day.filter(|v| truthy(Some(*v))) {
        return Ok(json!({ "type": "weekly", "time": hhmm(time_of_day)?, "days": days }));
    }

    if truthy(a.get("at")) {
        let text = js_string(a.get("at").unwrap_or(&Value::Null)).trim().replace('T', " ");
        if let Some((year, month, day, hour, minute)) = parse_at_text(&text) {
            let when = local_ms(year, month - 1, day, hour, minute, 0);
            let check = local_parts(when);
            if check.year == year && check.month0 == month - 1 && check.day == day && check.hour == hour && check.minute == minute {
                return Ok(json!({ "type": "once", "at_ts": when }));
            }
        }
        return Err("'at' must be 'YYYY-MM-DD HH:MM'".to_string());
    }

    Err("say when: 'at' for once, 'time' (+ 'days') to repeat, 'monthly_day' + 'time', 'every_minutes' (+ 'between'), or on = startup | idle".to_string())
}

fn parse_at_text(text: &str) -> Option<(i64, i64, i64, i64, i64)> {
    let (date, time) = text.split_once(' ')?;
    if time.contains(' ') {
        return None;
    }
    let date_parts: Vec<&str> = date.split('-').collect();
    if date_parts.len() != 3 {
        return None;
    }
    let year = parse_component(date_parts[0], 4)?;
    let month = parse_component(date_parts[1], 2)?;
    let day = parse_component(date_parts[2], 2)?;
    let time_parts: Vec<&str> = time.split(':').collect();
    if time_parts.len() != 2 {
        return None;
    }
    let hour = parse_component(time_parts[0], 2)?;
    let minute = parse_component(time_parts[1], 2)?;
    Some((year, month, day, hour, minute))
}

fn parse_component(text: &str, max_digits: usize) -> Option<i64> {
    if text.is_empty() || text.len() > max_digits || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<i64>().ok()
}

// ── engine ────────────────────────────────────────────────────────────────

/// What the engine can ask the app to do. `Ok(None)` means the method is not
/// available (the JS `typeof host[method] !== 'function'`).
pub trait RoutineHost {
    fn call(&self, method: &str, args: &[Value]) -> Result<Option<Value>, String>;
}

pub struct NoHost;

impl RoutineHost for NoHost {
    fn call(&self, _method: &str, _args: &[Value]) -> Result<Option<Value>, String> {
        Ok(None)
    }
}

pub struct RoutineEngineOptions {
    pub file_path: PathBuf,
    pub host: Box<dyn RoutineHost + Send>,
    pub clock: Option<Box<dyn Fn() -> i64 + Send>>,
    pub tick_ms: Option<u64>,
    pub log: Option<Box<dyn Fn(String) + Send>>,
    pub autostart: bool,
}

impl RoutineEngineOptions {
    pub fn new(file_path: PathBuf) -> Self {
        Self { file_path, host: Box::new(NoHost), clock: None, tick_ms: None, log: None, autostart: true }
    }
}

fn load_doc(file_path: &Path) -> Value {
    let mut doc = match fs::read_to_string(file_path).ok().and_then(|raw| serde_json::from_str::<Value>(&raw).ok()) {
        Some(Value::Object(map)) => Value::Object(map),
        _ => json!({}),
    };
    if doc.get("version").is_none() {
        doc["version"] = json!(1);
    }
    if !doc.get("quiet_hours").map(Value::is_string).unwrap_or(false) {
        doc["quiet_hours"] = json!("");
    }
    if !doc.get("routines").map(Value::is_array).unwrap_or(false) {
        doc["routines"] = json!([]);
    }
    doc
}

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = DefaultHasher::new();
    nanos.hash(&mut hasher);
    count.hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    // shortcut: ids are a time/counter hash, not crypto random like the JS.
    format!("r{:06x}", hasher.finish() & 0xffffff)
}

pub struct RoutineEngine {
    file_path: PathBuf,
    doc: Value,
    host: Box<dyn RoutineHost + Send>,
    clock: Box<dyn Fn() -> i64 + Send>,
    tick_ms: u64,
    log: Box<dyn Fn(String) + Send>,
    firing_routine: Option<Value>,
    started: bool,
    stopped: bool,
    ticking: bool,
    session_at: Option<i64>,
    startup_awake: bool,
    startup_done: HashSet<String>,
    idle_last: HashMap<String, i64>,
}

pub fn create_routine_engine(options: RoutineEngineOptions) -> Result<RoutineEngine, String> {
    if options.file_path.as_os_str().is_empty() {
        return Err("createRoutineEngine requires filePath".to_string());
    }
    let doc = load_doc(&options.file_path);
    let mut engine = RoutineEngine {
        file_path: options.file_path,
        doc,
        host: options.host,
        clock: options.clock.unwrap_or_else(|| Box::new(clock_ms)),
        tick_ms: options.tick_ms.filter(|ms| *ms > 0).unwrap_or(5000),
        log: options.log.unwrap_or_else(|| Box::new(|_| {})),
        firing_routine: None,
        started: false,
        stopped: false,
        ticking: false,
        session_at: None,
        startup_awake: false,
        startup_done: HashSet::new(),
        idle_last: HashMap::new(),
    };
    if options.autostart {
        engine.start();
    }
    Ok(engine)
}

impl RoutineEngine {
    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    pub fn tick_ms(&self) -> u64 {
        self.tick_ms
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn save(&self) {
        let Some(dir) = self.file_path.parent() else { return };
        if let Err(err) = fs::create_dir_all(dir) {
            (self.log)(format!("[Routines] save failed: {err}"));
            return;
        }
        let tmp = PathBuf::from(format!("{}.tmp", self.file_path.to_string_lossy()));
        let text = serde_json::to_string_pretty(&self.doc).unwrap_or_default();
        if let Err(err) = fs::write(&tmp, &text) {
            (self.log)(format!("[Routines] save failed: {err}"));
            return;
        }
        if fs::rename(&tmp, &self.file_path).is_err() {
            // A direct write still beats losing the change.
            let _ = fs::write(&self.file_path, &text);
            let _ = fs::remove_file(&tmp);
        }
    }

    fn find_index(&self, id: &str) -> Option<usize> {
        self.doc
            .get("routines")
            .and_then(Value::as_array)
            .and_then(|items| items.iter().position(|routine| routine.get("id").and_then(Value::as_str) == Some(id)))
    }

    fn routines(&self) -> Vec<Value> {
        self.doc.get("routines").and_then(Value::as_array).cloned().unwrap_or_default()
    }

    fn host_call(&self, method: &str, args: &[Value], fallback: Value) -> Value {
        match self.host.call(method, args) {
            Ok(Some(value)) => value,
            Ok(None) => fallback,
            Err(err) => {
                (self.log)(format!("[Routines] host.{method} failed: {err}"));
                fallback
            }
        }
    }

    fn host_direct(&self, method: &str, args: &[Value]) -> Result<Value, String> {
        match self.host.call(method, args) {
            Ok(Some(value)) => Ok(value),
            Ok(None) => Err(format!("host.{method} is not available")),
            Err(err) => Err(err),
        }
    }

    fn check_trigger_full(&self, trigger: &Value) -> Result<Value, String> {
        let empty = json!({});
        let t = if trigger.is_object() { trigger } else { &empty };
        match t.get("type").and_then(Value::as_str) {
            Some("startup") => Ok(json!({ "type": "startup" })),
            Some("idle") => {
                let minutes = if truthy(t.get("minutes")) { int_value(t.get("minutes"))? } else { 15 };
                let cooldown = if truthy(t.get("cooldown")) { int_value(t.get("cooldown"))? } else { 20 };
                Ok(json!({ "type": "idle", "minutes": minutes.max(1), "cooldown": cooldown.max(1) }))
            }
            Some("time") => match t.get("rule") {
                Some(rule) if rule.is_object() && !rule.is_array() => {
                    let rule = rule.clone();
                    next_fire(&rule, self.now())?; // malformed rules raise here
                    Ok(json!({ "type": "time", "rule": rule }))
                }
                _ => Err("trigger must be time (with a rule), startup or idle".to_string()),
            },
            _ => Err("trigger must be time (with a rule), startup or idle".to_string()),
        }
    }

    pub fn prompt_text(&self, routine: &Value) -> String {
        let dt = local_parts(self.now());
        let stamp = format!(
            "{} {} {} {}, {}:{}",
            WEEKDAYS[dt.weekday as usize],
            pad2(dt.day),
            MONTHS[dt.month0 as usize],
            dt.year,
            pad2(dt.hour),
            pad2(dt.minute)
        );
        format!(
            "[ROUTINE '{}' — set up by the user earlier; nobody asked just now]\nIt is {stamp} for the user.\n{}\nDo it now. Speak to the user in their own language, and use your tools if the instruction needs them. Keep it brief unless it asks for detail.",
            display(routine.get("name")),
            display(routine.get("text"))
        )
    }

    fn fire(&mut self, routine: &Value, manual: bool) -> String {
        let kind = routine.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
        let name = display(routine.get("name"));
        self.firing_routine = Some(routine.clone());
        let outcome: Result<Value, String> = match kind.as_str() {
            "say" => self.host_direct("say", &[routine.get("text").cloned().unwrap_or(json!(""))]),
            "prompt" => self.host_direct("prompt", &[json!(self.prompt_text(routine))]),
            "task" => (|| {
                let raw_minutes = routine.get("minutes").filter(|v| !v.is_null() && v.as_str() != Some(""));
                let minutes = match raw_minutes {
                    Some(value) => int_value(Some(value))?,
                    None => 10,
                };
                let agent = routine.get("agent").and_then(Value::as_str).unwrap_or("general").to_string();
                let deliver = routine.get("deliver").and_then(Value::as_str).unwrap_or("voice").to_string();
                self.host_direct(
                    "startTask",
                    &[
                        routine.get("text").cloned().unwrap_or(json!("")),
                        json!(agent),
                        json!(minutes),
                        json!(deliver),
                    ],
                )
            })(),
            _ => self.host_direct(
                "builtin",
                &[
                    routine.get("builtin").cloned().unwrap_or(Value::Null),
                    routine.get("options").cloned().unwrap_or(json!({})),
                ],
            ),
        };
        let result = match outcome {
            Ok(_) => "ran".to_string(),
            Err(err) => {
                let text = format!("failed: Error: {err}");
                (self.log)(format!("[Routines] '{name}' {text}"));
                text
            }
        };
        self.firing_routine = None;
        if !truthy(routine.get("system")) || manual {
            self.host_call("log", &[json!(format!("SYS: Routine — {name}"))], Value::Null);
        }
        let id = routine.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        if let Some(index) = self.find_index(&id) {
            let now = self.now();
            if let Some(stored) = self.doc.get_mut("routines").and_then(|v| v.get_mut(index)) {
                stored["last_run"] = json!(now);
                let runs = stored.get("runs").and_then(Value::as_f64).unwrap_or(0.0);
                stored["runs"] = json!(runs as i64 + 1);
                stored["last_result"] = json!(result);
            }
            self.save();
        }
        result
    }

    fn advance(&mut self, id: &str, dt_ms: i64, note: Option<&str>) {
        let Some(index) = self.find_index(id) else { return };
        if let Some(note) = note {
            let name = display(self.doc["routines"][index].get("name"));
            (self.log)(format!("[Routines] '{name}' skipped — {note}"));
            self.doc["routines"][index]["last_result"] = json!(format!("skipped: {note}"));
        }
        let rule = self.doc["routines"][index]["trigger"]["rule"].clone();
        let system = truthy(self.doc["routines"][index].get("system"));
        match next_fire(&rule, dt_ms) {
            Ok(Some(next)) => self.doc["routines"][index]["next_ts"] = json!(next),
            Ok(None) => {
                if system {
                    self.doc["routines"][index]["enabled"] = json!(false);
                } else if let Some(Value::Array(items)) = self.doc.get_mut("routines") {
                    items.remove(index);
                }
            }
            Err(err) => (self.log)(format!("[Routines] next time failed: {err}")),
        }
        self.save();
    }

    fn tick_time(&mut self, routine: &Value, now: i64, ready: bool) {
        let next = number(routine.get("next_ts")).trunc() as i64;
        let id = routine.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        if next == 0 {
            self.advance(&id, now, None);
            return;
        }
        if now < next {
            return;
        }
        let late = now - next;
        if truthy(routine.get("quiet")) && self.in_quiet(now) {
            self.advance(&id, now, Some("held back by quiet hours"));
            return;
        }
        let kind = routine.get("kind").and_then(Value::as_str).unwrap_or("");
        if late > grace_seconds(kind) * 1000 {
            let note = format!("missed by {} min", (late as f64 / 60000.0).round() as i64);
            self.advance(&id, now, Some(note.as_str()));
            return;
        }
        if kind != "task" && !ready {
            return; // wait for the assistant, within grace
        }
        self.fire(routine, false);
        self.advance(&id, now, None);
    }

    pub fn tick(&mut self) -> Result<(), String> {
        if self.ticking {
            return Ok(());
        }
        self.ticking = true;
        let result = self.tick_inner();
        self.ticking = false;
        result
    }

    fn tick_inner(&mut self) -> Result<(), String> {
        let now = self.now();
        let ready_value = self.host_call("ready", &[], json!(false));
        let ready = truthy(Some(&ready_value));
        let idle_value = self.host_call("idleSeconds", &[], json!(0));
        let idle = number(Some(&idle_value));
        let idle = if idle.is_finite() { idle } else { 0.0 };
        for routine in self.routines() {
            if !truthy(routine.get("enabled")) {
                continue;
            }
            let trigger_type = routine.get("trigger").and_then(|t| t.get("type")).and_then(Value::as_str).unwrap_or("").to_string();
            let id = routine.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            match trigger_type.as_str() {
                "startup" => {
                    if self.startup_done.contains(&id) || self.session_at.is_none() {
                        continue;
                    }
                    if !self.startup_awake {
                        self.startup_done.insert(id);
                    } else if ready {
                        self.startup_done.insert(id);
                        self.fire(&routine, false);
                    } else if self.now() - self.session_at.unwrap_or(0) > STARTUP_WINDOW_SECONDS * 1000 {
                        self.startup_done.insert(id);
                        (self.log)(format!("[Routines] '{}' skipped: the assistant was not ready after start", display(routine.get("name"))));
                    }
                }
                "idle" => {
                    if !ready || (truthy(routine.get("quiet")) && self.in_quiet(now)) {
                        continue;
                    }
                    let trigger = routine.get("trigger").cloned().unwrap_or(json!({}));
                    let minutes = number(trigger.get("minutes"));
                    if idle < minutes * 60.0 {
                        continue;
                    }
                    let now_ms = self.now();
                    if let Some(last) = self.idle_last.get(&id) {
                        let cooldown = number(trigger.get("cooldown"));
                        if ((now_ms - *last) as f64) < cooldown * 60.0 * 1000.0 {
                            continue;
                        }
                    }
                    self.idle_last.insert(id, now_ms);
                    self.fire(&routine, false);
                }
                "time" => {
                    self.tick_time(&routine, now, ready && idle >= CALM_SECONDS as f64);
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn start(&mut self) {
        if self.started {
            return;
        }
        self.stopped = false;
        self.started = true;
        // shortcut: the timer loop is caller-driven, upgrade with a scheduler
        // thread or async runtime.
    }

    pub fn shutdown(&mut self) {
        self.stopped = true;
        self.started = false;
    }

    /// The assistant just became able to speak: the caller's loop looks again.
    pub fn poke(&mut self) {
        // No timer loop to wake; the next tick() sees the change.
    }

    pub fn session_started(&mut self, awake: bool) {
        if self.session_at.is_none() {
            self.session_at = Some(self.now());
            self.startup_awake = awake;
        }
        self.poke();
    }

    pub fn list(&self) -> Vec<Value> {
        self.routines()
    }

    pub fn get(&self, id: &str) -> Value {
        self.find_index(id)
            .map(|index| self.doc["routines"][index].clone())
            .unwrap_or(Value::Null)
    }

    pub fn find_builtin(&self, name: &str) -> Value {
        self.routines()
            .into_iter()
            .find(|routine| routine.get("builtin").and_then(Value::as_str) == Some(name))
            .unwrap_or(Value::Null)
    }

    pub fn add(&mut self, fields: &Value) -> Result<Value, String> {
        let empty = json!({});
        let f = if fields.is_object() { fields } else { &empty };
        let kind = js_string(f.get("kind").unwrap_or(&Value::Null));
        if !KINDS.contains(&kind.as_str()) {
            return Err(format!("kind must be one of {}", KINDS.join(", ")));
        }
        let text = match f.get("text") {
            None | Some(Value::Null) => String::new(),
            Some(value) => js_string(value),
        };
        if kind != "builtin" && text.trim().is_empty() {
            return Err("a routine needs the text it says or the instruction it carries out".to_string());
        }
        let empty_trigger = json!({});
        let trigger = self.check_trigger_full(f.get("trigger").unwrap_or(&empty_trigger))?;
        // String(f.name || text || f.builtin || ''), flattened, 80 chars.
        let name_text = if truthy(f.get("name")) {
            js_string(f.get("name").unwrap_or(&Value::Null))
        } else if !text.is_empty() {
            text.clone()
        } else if truthy(f.get("builtin")) {
            js_string(f.get("builtin").unwrap_or(&Value::Null))
        } else {
            String::new()
        };
        let name: String = name_text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
        let deliver = f.get("deliver").and_then(Value::as_str).filter(|d| ["voice", "panel", "silent"].contains(d)).unwrap_or("voice");
        let agent = if truthy(f.get("agent")) { js_string(f.get("agent").unwrap_or(&Value::Null)) } else { "general".to_string() };
        let ten = json!(10);
        let minutes_raw = if truthy(f.get("minutes")) { f.get("minutes") } else { Some(&ten) };
        let minutes = int_value(minutes_raw)?.clamp(1, 720);
        let builtin = if truthy(f.get("builtin")) { js_string(f.get("builtin").unwrap_or(&Value::Null)) } else { String::new() };
        let options = if is_plain_object(f.get("options")) { f.get("options").cloned().unwrap_or(json!({})) } else { json!({}) };
        let quiet = match f.get("quiet") {
            None | Some(Value::Null) => trigger.get("type").and_then(Value::as_str) == Some("idle"),
            Some(value) => truthy(Some(value)),
        };
        let enabled = match f.get("enabled") {
            None => true,
            Some(value) => truthy(Some(value)),
        };
        let source = if truthy(f.get("source")) { js_string(f.get("source").unwrap_or(&Value::Null)) } else { String::new() };
        let mut routine = json!({
            "id": new_id(),
            "name": name,
            "kind": kind,
            "builtin": builtin,
            "text": text.trim(),
            "trigger": trigger,
            "options": options,
            "deliver": deliver,
            "agent": agent,
            "minutes": minutes,
            "quiet": quiet,
            "system": truthy(f.get("system")),
            "enabled": enabled,
            "source": source,
            "created": self.now(),
            "next_ts": 0,
            "last_run": 0,
            "runs": 0,
            "last_result": "",
        });
        if trigger.get("type").and_then(Value::as_str) == Some("time") {
            if truthy(f.get("next_ts")) {
                routine["next_ts"] = json!(number(f.get("next_ts")));
            } else {
                let rule = trigger.get("rule").cloned().unwrap_or(json!({}));
                let Some(next) = next_fire(&rule, self.now())? else {
                    return Err("that time has already passed".to_string());
                };
                routine["next_ts"] = json!(next);
            }
        }
        if let Some(items) = self.doc.get_mut("routines").and_then(Value::as_array_mut) {
            items.push(routine.clone());
        }
        self.save();
        self.poke();
        Ok(routine)
    }

    pub fn update(&mut self, id: &str, fields: &Value) -> Result<Value, String> {
        let empty = json!({});
        let f = if fields.is_object() { fields } else { &empty };
        let Some(index) = self.find_index(id) else {
            return Err("no routine with that id".to_string());
        };
        if truthy(f.get("trigger")) {
            let empty_trigger = json!({});
            let trigger = self.check_trigger_full(f.get("trigger").unwrap_or(&empty_trigger))?;
            self.doc["routines"][index]["trigger"] = trigger;
            self.doc["routines"][index]["next_ts"] = json!(0);
        }
        if truthy(f.get("options")) {
            let mut merged = self.doc["routines"][index].get("options").cloned().unwrap_or(json!({}));
            if let (Some(base), Some(patch)) = (merged.as_object_mut(), f.get("options").and_then(Value::as_object)) {
                for (key, value) in patch {
                    base.insert(key.clone(), value.clone());
                }
            }
            self.doc["routines"][index]["options"] = merged;
        }
        let was_enabled = truthy(f.get("enabled"));
        for key in ["name", "text", "deliver", "agent", "minutes", "quiet", "enabled"] {
            if let Some(value) = f.get(key) {
                if !value.is_null() {
                    self.doc["routines"][index][key] = value.clone();
                }
            }
        }
        let is_time = self.doc["routines"][index]["trigger"]["type"].as_str() == Some("time");
        let next_zero = !truthy(self.doc["routines"][index].get("next_ts"));
        if is_time && (next_zero || was_enabled) {
            let rule = self.doc["routines"][index]["trigger"]["rule"].clone();
            let Some(next) = next_fire(&rule, self.now())? else {
                return Err("that time has already passed".to_string());
            };
            self.doc["routines"][index]["next_ts"] = json!(next);
        }
        self.save();
        self.poke();
        Ok(self.doc["routines"][index].clone())
    }

    pub fn remove(&mut self, id: &str) -> Result<bool, String> {
        let Some(index) = self.find_index(id) else {
            return Ok(false);
        };
        if truthy(self.doc["routines"][index].get("system")) {
            return Err("a built-in routine can be turned off, not deleted".to_string());
        }
        if let Some(Value::Array(items)) = self.doc.get_mut("routines") {
            items.remove(index);
        }
        self.save();
        Ok(true)
    }

    pub fn run_now(&mut self, id: &str) -> Result<String, String> {
        let routine = self.get(id);
        if routine.is_null() {
            return Err("no routine with that id".to_string());
        }
        Ok(self.fire(&routine, true))
    }

    pub fn quiet_hours(&self) -> String {
        self.doc.get("quiet_hours").and_then(Value::as_str).unwrap_or("").to_string()
    }

    pub fn set_quiet_hours(&mut self, between: &Value) -> Result<String, String> {
        let mut text = match between {
            Value::Null => String::new(),
            other => js_string(other),
        }
        .replace(' ', "");
        if !text.is_empty() {
            let Some(dash) = text.find('-') else {
                return Err("quiet hours are 'HH:MM-HH:MM'".to_string());
            };
            let start = hhmm(&json!(&text[..dash]))?;
            let end = hhmm(&json!(&text[dash + 1..]))?;
            text = format!("{start}-{end}");
        }
        self.doc["quiet_hours"] = json!(text);
        self.save();
        Ok(text)
    }

    /// One window for the whole app; handles a window across midnight.
    pub fn in_quiet(&self, date_ms: i64) -> bool {
        let quiet = self.quiet_hours();
        if quiet.is_empty() {
            return false;
        }
        let Some(dash) = quiet.find('-') else {
            return false;
        };
        let Ok((start_hour, start_minute)) = parse_hhmm(&json!(&quiet[..dash])) else {
            return false;
        };
        let Ok((end_hour, end_minute)) = parse_hhmm(&json!(&quiet[dash + 1..])) else {
            return false;
        };
        let date = local_parts(date_ms);
        let now = date.hour * 60 + date.minute;
        let start = start_hour * 60 + start_minute;
        let end = end_hour * 60 + end_minute;
        if start < end { now >= start && now < end } else { now >= start || now < end }
    }

    pub fn describe(&self, routine: &Value) -> String {
        let trigger = routine.get("trigger").cloned().unwrap_or(json!({}));
        match trigger.get("type").and_then(Value::as_str) {
            Some("startup") => "when the assistant starts".to_string(),
            Some("idle") => format!(
                "after {} min of quiet, at most every {} min",
                display(trigger.get("minutes")),
                display(trigger.get("cooldown"))
            ),
            Some("time") => {
                let empty = json!({});
                describe_rule(trigger.get("rule").unwrap_or(&empty))
            }
            _ => String::new(),
        }
    }

    pub fn mark_seeded(&mut self) {
        self.doc["seeded"] = json!(true);
        self.save();
    }

    pub fn seeded(&self) -> bool {
        truthy(self.doc.get("seeded"))
    }

    pub fn firing(&self) -> Value {
        self.firing_routine.clone().unwrap_or(Value::Null)
    }
}

fn is_plain_object(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Object(_)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI64;
    use std::sync::{Arc, Mutex};

    fn local(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
        local_ms(year, month - 1, day, hour, minute, second)
    }

    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fonix-routines-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("routines.json")
    }

    struct TestHost {
        said: Arc<Mutex<Vec<String>>>,
        ready: bool,
        idle: f64,
    }

    impl TestHost {
        fn new(said: Arc<Mutex<Vec<String>>>) -> Self {
            Self { said, ready: true, idle: 999.0 }
        }
    }

    impl RoutineHost for TestHost {
        fn call(&self, method: &str, args: &[Value]) -> Result<Option<Value>, String> {
            match method {
                "ready" => Ok(Some(json!(self.ready))),
                "idleSeconds" => Ok(Some(json!(self.idle))),
                "say" => {
                    self.said.lock().unwrap().push(args.first().map(|v| v.as_str().unwrap_or("").to_string()).unwrap_or_default());
                    Ok(Some(Value::Null))
                }
                "log" => Ok(Some(Value::Null)),
                _ => Ok(None),
            }
        }
    }

    fn engine(file: &Path, host: TestHost, now: Arc<AtomicI64>) -> RoutineEngine {
        let clock_now = now.clone();
        create_routine_engine(RoutineEngineOptions {
            file_path: file.to_path_buf(),
            host: Box::new(host),
            clock: Some(Box::new(move || clock_now.load(Ordering::SeqCst))),
            tick_ms: None,
            log: None,
            autostart: false,
        })
        .unwrap()
    }

    #[test]
    fn parse_hhmm_reads_hh_mm_and_h_dot_mm() {
        assert_eq!(parse_hhmm(&json!("08:30")).unwrap(), (8, 30));
        assert_eq!(parse_hhmm(&json!("8.05")).unwrap(), (8, 5));
        assert_eq!(parse_hhmm(&json!("7")).unwrap(), (7, 0));
        assert!(parse_hhmm(&json!("24:00")).unwrap_err().contains("not a time of day"));
        assert!(parse_hhmm(&json!("abc")).unwrap_err().contains("not a time of day"));
    }

    #[test]
    fn parse_days_reads_numbers_and_defaults_to_every_day() {
        assert_eq!(parse_days(Some(&json!(""))).unwrap(), ALL_DAYS.to_vec());
        assert_eq!(parse_days(Some(&json!("1,3,5"))).unwrap(), vec![1, 3, 5]);
        assert_eq!(parse_days(Some(&json!(["7", 2]))).unwrap(), vec![2, 7]);
        assert!(parse_days(Some(&json!("mon"))).unwrap_err().contains("days are numbers 1-7"));
    }

    #[test]
    fn next_fire_once_is_strictly_after() {
        let at = local(2026, 1, 5, 12, 0, 0);
        let rule = json!({ "type": "once", "at_ts": at });
        assert_eq!(next_fire(&rule, at - 1000).unwrap(), Some(at));
        assert_eq!(next_fire(&rule, at).unwrap(), None);
    }

    #[test]
    fn next_fire_weekly_honours_time_and_days() {
        let rule = json!({ "type": "weekly", "time": "08:30", "days": [1, 2, 3, 4, 5] });
        // Monday 5 Jan 2026.
        assert_eq!(next_fire(&rule, local(2026, 1, 5, 8, 0, 0)).unwrap(), Some(local(2026, 1, 5, 8, 30, 0)));
        assert_eq!(next_fire(&rule, local(2026, 1, 5, 8, 30, 0)).unwrap(), Some(local(2026, 1, 6, 8, 30, 0)));
        let mondays = json!({ "type": "weekly", "time": "08:30", "days": [1] });
        assert_eq!(next_fire(&mondays, local(2026, 1, 5, 9, 0, 0)).unwrap(), Some(local(2026, 1, 12, 8, 30, 0)));
    }

    #[test]
    fn next_fire_monthly_day_31_means_the_last_day() {
        let rule = json!({ "type": "monthly", "day": 31, "time": "09:00" });
        assert_eq!(next_fire(&rule, local(2026, 2, 1, 0, 0, 0)).unwrap(), Some(local(2026, 2, 28, 9, 0, 0)));
        assert_eq!(next_fire(&rule, local(2026, 2, 28, 10, 0, 0)).unwrap(), Some(local(2026, 3, 31, 9, 0, 0)));
    }

    #[test]
    fn next_fire_interval_aligns_to_the_step_inside_the_window() {
        let rule = json!({ "type": "interval", "minutes": 30, "start": "08:00", "end": "23:00", "days": ALL_DAYS });
        assert_eq!(next_fire(&rule, local(2026, 1, 5, 8, 0, 0)).unwrap(), Some(local(2026, 1, 5, 8, 30, 0)));
        assert_eq!(next_fire(&rule, local(2026, 1, 5, 8, 10, 0)).unwrap(), Some(local(2026, 1, 5, 8, 30, 0)));
        assert_eq!(next_fire(&rule, local(2026, 1, 5, 8, 31, 0)).unwrap(), Some(local(2026, 1, 5, 9, 0, 0)));
        assert_eq!(next_fire(&rule, local(2026, 1, 5, 23, 0, 0)).unwrap(), Some(local(2026, 1, 6, 8, 0, 0)));
        let monday_only = json!({ "type": "interval", "minutes": 30, "start": "08:00", "end": "23:00", "days": [1] });
        assert_eq!(next_fire(&monday_only, local(2026, 1, 6, 12, 0, 0)).unwrap(), Some(local(2026, 1, 12, 8, 0, 0)));
    }

    #[test]
    fn describe_rule_renders_each_type() {
        assert_eq!(describe_rule(&json!({ "type": "weekly", "time": "08:30", "days": ALL_DAYS })), "at 08:30 every day");
        assert_eq!(describe_rule(&json!({ "type": "weekly", "time": "08:30", "days": [1, 3] })), "at 08:30 on days 1,3 (1=Mon)");
        assert_eq!(describe_rule(&json!({ "type": "monthly", "day": 31, "time": "09:00" })), "on day 31 of every month at 09:00");
        assert_eq!(
            describe_rule(&json!({ "type": "interval", "minutes": 30, "start": "08:00", "end": "23:00", "days": [2] })),
            "every 30 min, 08:00-23:00 on days 2 (1=Mon)"
        );
        assert_eq!(describe_rule(&json!({ "type": "once", "at_ts": local(2026, 1, 5, 12, 0, 0) })), "once at 2026-01-05 12:00");
    }

    #[test]
    fn rule_from_args_builds_weekly_monthly_and_interval_rules() {
        assert_eq!(rule_from_args(&json!({ "time": "8.30", "days": "1,2" })).unwrap(), json!({ "type": "weekly", "time": "08:30", "days": [1, 2] }));
        assert_eq!(rule_from_args(&json!({ "monthly_day": 31, "time": "09:00" })).unwrap(), json!({ "type": "monthly", "day": 31, "time": "09:00" }));
        assert_eq!(
            rule_from_args(&json!({ "every_minutes": 30, "between": "08:00-23:00" })).unwrap(),
            json!({ "type": "interval", "minutes": 30, "start": "08:00", "end": "23:00", "days": ALL_DAYS })
        );
        assert!(rule_from_args(&json!({ "every_minutes": 2 })).unwrap_err().contains("at least 5"));
        assert!(rule_from_args(&json!({ "monthly_day": 40, "time": "09:00" })).unwrap_err().contains("monthly_day is 1-31"));
        assert!(rule_from_args(&json!({})).unwrap_err().contains("say when"));
    }

    #[test]
    fn quiet_hours_handle_a_window_across_midnight() {
        let file = temp_file("quiet");
        let now = Arc::new(AtomicI64::new(local(2026, 1, 5, 8, 0, 0)));
        let said = Arc::new(Mutex::new(Vec::new()));
        let mut engine = engine(&file, TestHost::new(said), now);
        assert_eq!(engine.set_quiet_hours(&json!("23:00 - 07:00")).unwrap(), "23:00-07:00");
        assert!(engine.in_quiet(local(2026, 1, 5, 23, 0, 0)));
        assert!(engine.in_quiet(local(2026, 1, 5, 23, 30, 0)));
        assert!(engine.in_quiet(local(2026, 1, 6, 0, 30, 0)));
        assert!(engine.in_quiet(local(2026, 1, 6, 6, 59, 0)));
        assert!(!engine.in_quiet(local(2026, 1, 6, 7, 0, 0)));
        assert!(!engine.in_quiet(local(2026, 1, 6, 12, 0, 0)));
        assert_eq!(engine.set_quiet_hours(&json!("09:00-17:00")).unwrap(), "09:00-17:00");
        assert!(!engine.in_quiet(local(2026, 1, 5, 8, 59, 0)));
        assert!(engine.in_quiet(local(2026, 1, 5, 9, 0, 0)));
        assert!(!engine.in_quiet(local(2026, 1, 5, 17, 0, 0)));
        assert_eq!(engine.set_quiet_hours(&json!("")).unwrap(), "");
        assert!(!engine.in_quiet(local(2026, 1, 5, 12, 0, 0)));
        let _ = fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn an_interval_routine_fires_on_the_clock_and_advances() {
        let file = temp_file("interval");
        let now = Arc::new(AtomicI64::new(local(2026, 1, 5, 8, 0, 0)));
        let said = Arc::new(Mutex::new(Vec::new()));
        let mut engine = engine(&file, TestHost::new(said.clone()), now.clone());
        let routine = engine
            .add(&json!({
                "name": "Water",
                "kind": "say",
                "text": "Drink water",
                "trigger": { "type": "time", "rule": { "type": "interval", "minutes": 30, "start": "08:00", "end": "23:00", "days": ALL_DAYS } },
            }))
            .unwrap();
        assert_eq!(routine["next_ts"], local(2026, 1, 5, 8, 30, 0));

        now.store(local(2026, 1, 5, 8, 29, 0), Ordering::SeqCst);
        engine.tick().unwrap();
        assert!(said.lock().unwrap().is_empty());

        now.store(local(2026, 1, 5, 8, 30, 0), Ordering::SeqCst);
        engine.tick().unwrap();
        assert_eq!(*said.lock().unwrap(), vec!["Drink water".to_string()]);
        let stored = engine.get(routine["id"].as_str().unwrap_or(""));
        assert_eq!(stored["next_ts"], local(2026, 1, 5, 9, 0, 0));
        assert_eq!(stored["runs"], 1);
        assert_eq!(stored["last_result"], "ran");

        // The store is on disk: a second engine sees the same routine.
        let reopened_now = now.clone();
        let reopened = create_routine_engine(RoutineEngineOptions {
            file_path: file.clone(),
            host: Box::new(TestHost::new(said)),
            clock: Some(Box::new(move || reopened_now.load(Ordering::SeqCst))),
            tick_ms: None,
            log: None,
            autostart: false,
        })
        .unwrap();
        assert_eq!(reopened.list().len(), 1);
        assert_eq!(reopened.get(routine["id"].as_str().unwrap_or(""))["next_ts"], local(2026, 1, 5, 9, 0, 0));
        let _ = fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn quiet_hours_hold_back_a_quiet_routine_and_advance_it() {
        let file = temp_file("hold");
        let now = Arc::new(AtomicI64::new(local(2026, 1, 5, 8, 0, 0)));
        let said = Arc::new(Mutex::new(Vec::new()));
        let mut engine = engine(&file, TestHost::new(said.clone()), now.clone());
        engine.set_quiet_hours(&json!("08:00-09:00")).unwrap();
        let routine = engine
            .add(&json!({
                "kind": "say",
                "text": "Check in",
                "quiet": true,
                "trigger": { "type": "time", "rule": { "type": "interval", "minutes": 30, "start": "08:00", "end": "23:00", "days": ALL_DAYS } },
            }))
            .unwrap();
        now.store(local(2026, 1, 5, 8, 30, 0), Ordering::SeqCst);
        engine.tick().unwrap();
        assert!(said.lock().unwrap().is_empty());
        let stored = engine.get(routine["id"].as_str().unwrap_or(""));
        assert_eq!(stored["last_result"], "skipped: held back by quiet hours");
        assert_eq!(stored["next_ts"], local(2026, 1, 5, 9, 0, 0));

        now.store(local(2026, 1, 5, 9, 0, 0), Ordering::SeqCst);
        engine.tick().unwrap();
        assert_eq!(*said.lock().unwrap(), vec!["Check in".to_string()]);
        let _ = fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_one_off_removes_itself_after_firing() {
        let file = temp_file("once");
        let now = Arc::new(AtomicI64::new(local(2026, 1, 5, 8, 0, 0)));
        let said = Arc::new(Mutex::new(Vec::new()));
        let mut engine = engine(&file, TestHost::new(said.clone()), now.clone());
        let at = now.load(Ordering::SeqCst) + 60_000;
        let routine = engine
            .add(&json!({ "kind": "say", "text": "Ping", "trigger": { "type": "time", "rule": { "type": "once", "at_ts": at } } }))
            .unwrap();
        assert_eq!(engine.list().len(), 1);
        now.store(at, Ordering::SeqCst);
        engine.tick().unwrap();
        assert_eq!(*said.lock().unwrap(), vec!["Ping".to_string()]);
        assert_eq!(engine.list().len(), 0);
        assert!(engine.get(routine["id"].as_str().unwrap_or("")).is_null());
        let _ = fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_startup_routine_fires_once_when_the_session_starts_awake() {
        let file = temp_file("startup");
        let now = Arc::new(AtomicI64::new(local(2026, 1, 5, 8, 0, 0)));
        let said = Arc::new(Mutex::new(Vec::new()));
        let mut engine = engine(&file, TestHost::new(said.clone()), now.clone());
        engine.add(&json!({ "kind": "say", "text": "Good morning", "trigger": { "type": "startup" } })).unwrap();
        engine.tick().unwrap();
        assert!(said.lock().unwrap().is_empty());

        engine.session_started(true);
        now.store(now.load(Ordering::SeqCst) + 1000, Ordering::SeqCst);
        engine.tick().unwrap();
        assert_eq!(*said.lock().unwrap(), vec!["Good morning".to_string()]);

        now.store(now.load(Ordering::SeqCst) + 60_000, Ordering::SeqCst);
        engine.tick().unwrap();
        assert_eq!(*said.lock().unwrap(), vec!["Good morning".to_string()]);
        let _ = fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn an_idle_routine_respects_its_cooldown() {
        let file = temp_file("idle");
        let now = Arc::new(AtomicI64::new(local(2026, 1, 5, 8, 0, 0)));
        let said = Arc::new(Mutex::new(Vec::new()));
        let host = TestHost { said: said.clone(), ready: true, idle: 20.0 * 60.0 };
        let mut engine = engine(&file, host, now.clone());
        engine.add(&json!({ "kind": "say", "text": "Still there?", "trigger": { "type": "idle", "minutes": 15, "cooldown": 30 } })).unwrap();

        engine.tick().unwrap();
        assert_eq!(*said.lock().unwrap(), vec!["Still there?".to_string()]);

        now.store(now.load(Ordering::SeqCst) + 10 * 60 * 1000, Ordering::SeqCst);
        engine.tick().unwrap();
        assert_eq!(*said.lock().unwrap(), vec!["Still there?".to_string()]);

        now.store(now.load(Ordering::SeqCst) + 21 * 60 * 1000, Ordering::SeqCst);
        engine.tick().unwrap();
        assert_eq!(*said.lock().unwrap(), vec!["Still there?".to_string(), "Still there?".to_string()]);
        let _ = fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn add_update_remove_round_trip() {
        let file = temp_file("crud");
        let now = Arc::new(AtomicI64::new(local(2026, 1, 5, 8, 0, 0)));
        let said = Arc::new(Mutex::new(Vec::new()));
        let mut engine = engine(&file, TestHost::new(said), now);
        assert!(engine.add(&json!({ "kind": "nope", "text": "x" })).is_err());
        assert!(engine.add(&json!({ "kind": "say", "text": "  " })).is_err());
        let routine = engine.add(&json!({ "kind": "say", "text": "Hi", "trigger": { "type": "startup" } })).unwrap();
        let id = routine["id"].as_str().unwrap();
        assert_eq!(engine.get(id)["text"], "Hi");
        let updated = engine.update(id, &json!({ "text": "Hello", "enabled": false })).unwrap();
        assert_eq!(updated["text"], "Hello");
        assert_eq!(updated["enabled"], false);
        assert_eq!(engine.remove(id).unwrap(), true);
        assert_eq!(engine.remove(id).unwrap(), false);
        let _ = fs::remove_dir_all(file.parent().unwrap());
    }
}
