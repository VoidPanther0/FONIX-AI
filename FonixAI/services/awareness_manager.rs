// Port of FONIX-GEN1/Fonix/services/awareness-manager.js.
//
// The "eyes" state machine: idle/away/watching, lock, sleep, focus notes, the
// 18-hour diary (Timeline) and the per-day ledger (DayLedger), saved to
// awareness/diary.json. Focus changes are fed in by the host; the PowerShell
// focus watcher and Electron screen capture are not ported (captureScreen
// reports unavailable). Windows idle time comes from GetLastInputInfo.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

pub const POLL_MS: u64 = 5_000;
pub const TICK_MS: u64 = 10_000;
pub const AWAY_AFTER_S: u64 = 180;
pub const WATCH_AFTER_S: u64 = 120;
pub const WATCH_MAX_IDLE_S: u64 = 3 * 60 * 60;
pub const WATCHED_SHARE: f64 = 0.6;
pub const LONG_AWAY_MS: i64 = 5 * 60 * 1000;
pub const SAVE_DEBOUNCE_MS: u64 = 30 * 1000;
pub const LEDGER_SAVE_MS: i64 = 2 * 60 * 1000;
pub const FOCUS_INTERVAL_MS: u64 = 2000;
pub const MAC_FOCUS_INTERVAL_MS: u64 = 8000;
pub const WATCHER_MAX_RESTARTS: u32 = 4;
pub const LOG_MAX_BYTES: u64 = 1024 * 1024;
pub const OWN_APP_NAME: &str = "Fonix (this app)";

const MAX_ENTRIES: usize = 600;
pub const KEEP_MS: i64 = 18 * 60 * 60 * 1000;
const MIN_SEGMENT_MS: i64 = 45 * 1000;
const TITLE_SETTLE_MS: i64 = 15 * 1000;
const TITLE_MAX: usize = 110;
const DAY_CUT_HOURS: i64 = 5;
const LEDGER_KEEP_DAYS: usize = 8;
const LEDGER_MAX_APPS: usize = 16;
const LEDGER_MIN_ACTIVE_MS: i64 = 5 * 60 * 1000;

const PRIVATE_APPS: &[&str] = &[
    "keepass", "keepassxc", "1password", "bitwarden", "lastpass", "dashlane", "nordpass", "enpass",
];
const PRIVATE_TITLE_WORDS: &[&str] = &["inprivate", "incognito", "private browsing", "private window"];
const CALL_APP_WORDS: &[&str] = &[
    "zoom", "teams", "webex", "skype", "slack", "discord", "whatsapp", "telegram", "signal", "viber",
    "facetime", "chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "comet",
];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

// ── Time helpers (local time, like JS Date) ──────────────────────────────

fn pad2(n: u32) -> String {
    format!("{n:02}")
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's civil_from_days.
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    ((y + (if m <= 2 { 1 } else { 0 })) as i32, m, d)
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - (if m <= 2 { 1 } else { 0 });
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = (y - era * 400) as u64;
    let mp = (if m > 2 { m - 3 } else { m + 9 }) as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Local calendar parts for a Unix-ms instant: (year, month, day, hour, minute).
pub fn local_parts(ms: i64) -> (i32, u32, u32, u32, u32) {
    let (y, m, d, hh, mm, _ss) = local_parts_full(ms);
    (y, m, d, hh, mm)
}

fn local_parts_full(ms: i64) -> (i32, u32, u32, u32, u32, u32) {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let hh = (rem / 3_600_000) as u32;
    let mm = (rem / 60_000 % 60) as u32;
    let ss = (rem / 1000 % 60) as u32;

    #[cfg(windows)]
    {
        let utc = win_time::SystemTime {
            year: y as u16,
            month: m as u16,
            day_of_week: 0,
            day: d as u16,
            hour: hh as u16,
            minute: mm as u16,
            second: ss as u16,
            milliseconds: (rem % 1000) as u16,
        };
        if let Some(local) = win_time::to_local(&utc) {
            return (
                local.year as i32,
                local.month as u32,
                local.day as u32,
                local.hour as u32,
                local.minute as u32,
                local.second as u32,
            );
        }
    }
    (y, m, d, hh, mm, ss)
}

/// HH:MM of an instant.
pub fn clock(ms: i64) -> String {
    let (_, _, _, hh, mm) = local_parts(ms);
    format!("{}:{}", pad2(hh), pad2(mm))
}

/// 95 minutes of ms -> "1h 35m", 7 min -> "7m", 0 -> "<1m".
pub fn human_minutes(ms: i64) -> String {
    let mins = ((ms as f64) / 60_000.0).round() as i64;
    if mins < 1 {
        return "<1m".to_string();
    }
    if mins < 60 {
        return format!("{mins}m");
    }
    let h = mins / 60;
    let m = mins % 60;
    if m > 0 { format!("{h}h {m}m") } else { format!("{h}h") }
}

/// `YYYY-MM-DD`, the day running from 05:00 to 05:00 (night owls stay on one day).
pub fn day_key(t: i64) -> String {
    let (y, m, d, _, _) = local_parts(t - DAY_CUT_HOURS * 3_600_000);
    format!("{y:04}-{}-{}", pad2(m), pad2(d))
}

fn weekday_of(y: i32, m: u32, d: u32) -> usize {
    // 1970-01-01 was a Thursday (4).
    let days = days_from_civil(y, m, d);
    (days + 4).rem_euclid(7) as usize
}

fn entry_t(entry: &Value) -> Option<i64> {
    let t = entry.get("t")?;
    t.as_i64().or_else(|| t.as_f64().map(|n| n as i64)).or_else(|| t.as_u64().map(|n| n as i64))
}

// ── Focus ────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Focus {
    pub app: String,
    pub title: String,
    pub private: bool,
}

fn strip_exe(app: &str) -> &str {
    match app.len().checked_sub(4).and_then(|i| app.get(i..).map(|tail| (i, tail))) {
        Some((i, tail)) if tail.eq_ignore_ascii_case(".exe") => &app[..i],
        _ => app,
    }
}

/// Clean a window name/title; private windows lose the title.
pub fn sanitize_focus(raw_app: &str, raw_title: &str) -> Focus {
    let app: String = strip_exe(raw_app).trim().chars().take(60).collect();
    let mut title = raw_title.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower_title = title.to_lowercase();
    let private = PRIVATE_TITLE_WORDS.iter().any(|word| lower_title.contains(*word))
        || PRIVATE_APPS.contains(&app.to_lowercase().as_str());
    if private {
        return Focus {
            app: if app.is_empty() { "unknown".to_string() } else { app },
            title: "(private)".to_string(),
            private: true,
        };
    }
    if title.chars().count() > TITLE_MAX {
        title = title.chars().take(TITLE_MAX).collect::<String>().trim_end().to_string();
        title.push('…');
    }
    Focus { app: if app.is_empty() { "unknown".to_string() } else { app }, title, private: false }
}

// ── Timeline (awareness-timeline.js) ─────────────────────────────────────

/// Diary moments: `{ t, kind, ... }`.
#[derive(Clone, Debug, Default)]
pub struct Timeline {
    pub entries: Vec<Value>,
}

impl Timeline {
    pub fn new() -> Self {
        Self { entries: Vec::new() }
    }

    /// Restore from disk; broken or stale entries are silently dropped.
    pub fn load(&mut self, list: Option<&Value>, now: i64) {
        let mut entries: Vec<Value> = list
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter(|e| {
                        entry_t(e).map(|t| now - t < KEEP_MS && t <= now).unwrap_or(false)
                            && e.get("kind").and_then(Value::as_str).is_some()
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        entries.sort_by_key(|e| entry_t(e).unwrap_or(0));
        if entries.len() > MAX_ENTRIES {
            entries.drain(0..entries.len() - MAX_ENTRIES);
        }
        self.entries = entries;
    }

    pub fn to_json(&self) -> Value {
        Value::Array(self.entries.clone())
    }

    /// Insert in time order (an `away` entry is written at its real earlier time).
    pub fn add(&mut self, entry: Value) {
        let Some(t) = entry_t(&entry) else { return };
        let mut i = self.entries.len();
        while i > 0 && entry_t(&self.entries[i - 1]).unwrap_or(0) > t {
            i -= 1;
        }
        self.entries.insert(i, entry);
        if self.entries.len() > MAX_ENTRIES {
            let extra = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(0..extra);
        }
    }

    /// Foreground window changed. `true` = something new was recorded.
    pub fn note_focus(&mut self, focus: &Focus, t: i64) -> bool {
        if let Some(last) = self.entries.last_mut() {
            if last.get("kind").and_then(Value::as_str) == Some("app")
                && last.get("app").and_then(Value::as_str) == Some(focus.app.as_str())
            {
                if last.get("title").and_then(Value::as_str) == Some(focus.title.as_str()) {
                    return false;
                }
                let last_t = entry_t(last).unwrap_or(0);
                if t - last_t < TITLE_SETTLE_MS {
                    // Same app, title flipped quickly: update instead of a new line.
                    if let Value::Object(map) = last {
                        map.insert("title".to_string(), json!(focus.title));
                        map.insert("private".to_string(), json!(focus.private));
                    }
                    return true;
                }
            }
        }
        self.add(json!({ "t": t, "kind": "app", "app": focus.app, "title": focus.title, "private": focus.private }));
        true
    }

    pub fn prune(&mut self, now: i64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| entry_t(e).map(|t| now - t < KEEP_MS).unwrap_or(false));
        before != self.entries.len()
    }

    /// A few readable lines for the model.
    pub fn digest(&self, now: i64, max_lines: usize, since_ms: i64) -> Vec<String> {
        let from = now - since_ms;
        let list: Vec<&Value> = self
            .entries
            .iter()
            .filter(|e| entry_t(e).map(|t| t >= from).unwrap_or(false))
            .collect();
        let mut rows: Vec<Value> = Vec::new();
        let mut seg: Option<(i64, String, BTreeMap<String, i64>)> = None;

        fn close_seg(seg: &mut Option<(i64, String, BTreeMap<String, i64>)>, end_t: i64, rows: &mut Vec<Value>) {
            if let Some((start, app, titles)) = seg.take() {
                let dur = (end_t - start).max(0);
                if dur >= MIN_SEGMENT_MS {
                    let titles: Map<String, Value> = titles.into_iter().map(|(k, v)| (k, json!(v))).collect();
                    rows.push(json!({
                        "type": "app", "start": start, "end": end_t, "app": app, "titles": titles,
                    }));
                }
            }
        }

        for i in 0..list.len() {
            let e = list[i];
            let kind = e.get("kind").and_then(Value::as_str).unwrap_or("");
            let t = entry_t(e).unwrap_or(now);
            if kind == "app" {
                let app = e.get("app").and_then(Value::as_str).unwrap_or("").to_string();
                let title = e.get("title").and_then(Value::as_str).unwrap_or("");
                let next_t = list.get(i + 1).and_then(|n| entry_t(n)).unwrap_or(now);
                if let Some((_, seg_app, titles)) = seg.as_mut() {
                    if *seg_app == app {
                        if !title.is_empty() {
                            *titles.entry(title.to_string()).or_insert(0) += (next_t - t).max(0);
                        }
                        continue;
                    }
                }
                close_seg(&mut seg, t, &mut rows);
                let mut titles = BTreeMap::new();
                if !title.is_empty() {
                    titles.insert(title.to_string(), (next_t - t).max(0));
                }
                seg = Some((t, app, titles));
                continue;
            }
            close_seg(&mut seg, t, &mut rows);
            rows.push(json!({ "type": kind, "t": t, "mins": e.get("mins").cloned().unwrap_or(Value::Null) }));
        }
        if let Some((start, app, titles)) = seg.take() {
            rows.push(json!({
                "type": "app", "start": start, "end": now, "app": app, "current": true,
                "titles": titles.into_iter().map(|(k, v)| (k, json!(v))).collect::<Map<String, Value>>(),
            }));
        }

        let mut lines: Vec<String> = Vec::new();
        for row in &rows {
            let kind = row.get("type").and_then(Value::as_str).unwrap_or("");
            let t = row.get("t").and_then(Value::as_i64).unwrap_or(0);
            let mins = row.get("mins").and_then(Value::as_i64).unwrap_or(0);
            let line = if kind == "app" {
                let start = row.get("start").and_then(Value::as_i64).unwrap_or(0);
                let end = row.get("end").and_then(Value::as_i64).unwrap_or(0);
                let current = row.get("current").and_then(Value::as_bool).unwrap_or(false);
                let app = row.get("app").and_then(Value::as_str).unwrap_or("");
                let mut titles: Vec<(String, i64)> = row
                    .get("titles")
                    .and_then(Value::as_object)
                    .map(|map| map.iter().map(|(k, v)| (k.clone(), v.as_i64().unwrap_or(0))).collect())
                    .unwrap_or_default();
                titles.sort_by(|a, b| b.1.cmp(&a.1));
                let titles = titles
                    .iter()
                    .take(2)
                    .map(|(title, _)| format!("\"{title}\""))
                    .collect::<Vec<_>>()
                    .join("; ");
                let span = if current { format!("{}–now", clock(start)) } else { format!("{}–{}", clock(start), clock(end)) };
                format!(
                    "{span} ({}) {app}{}",
                    human_minutes(end - start),
                    if titles.is_empty() { String::new() } else { format!(" — {titles}") }
                )
            } else if kind == "away" {
                format!("{} stepped away from the computer", clock(t))
            } else if kind == "back" {
                format!("{} came back{}", clock(t), if mins > 0 { format!(" after {}", human_minutes(mins * 60_000)) } else { String::new() })
            } else if kind == "lock" {
                format!("{} locked the computer", clock(t))
            } else if kind == "unlock" {
                format!("{} unlocked the computer", clock(t))
            } else if kind == "sleep" {
                format!("{} computer went to sleep", clock(t))
            } else if kind == "wake" {
                format!("{} computer woke up{}", clock(t), if mins > 0 { format!(" after {}", human_minutes(mins * 60_000)) } else { String::new() })
            } else if kind == "start" {
                format!("{} Fonix was opened", clock(t))
            } else {
                continue;
            };
            lines.push(line);
        }

        if lines.len() <= max_lines {
            return lines;
        }
        let dropped = lines.len() - (max_lines - 1);
        let mut out = vec![format!("(earlier today: {dropped} more entries, not shown)")];
        out.extend(lines.into_iter().skip(dropped));
        out
    }
}

// ── Day ledger (awareness-timeline.js) ───────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct Day {
    pub first: i64,
    pub last: i64,
    pub active_ms: i64,
    pub apps: BTreeMap<String, i64>,
}

/// Per-day totals: when the day started, ended, active time, top apps.
#[derive(Clone, Debug, Default)]
pub struct DayLedger {
    pub days: BTreeMap<String, Day>,
}

fn is_day_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() })
}

impl DayLedger {
    pub fn new() -> Self {
        Self { days: BTreeMap::new() }
    }

    pub fn load(&mut self, raw: Option<&Value>, now: i64) {
        self.days.clear();
        let Some(map) = raw.and_then(Value::as_object) else { return };
        for (key, d) in map {
            if !is_day_key(key) || !d.is_object() {
                continue;
            }
            let first = d.get("first").and_then(Value::as_f64);
            let last = d.get("last").and_then(Value::as_f64);
            let active = d.get("activeMs").and_then(Value::as_f64);
            let (Some(first), Some(last), Some(active)) = (first, last, active) else { continue };
            if first > now as f64 {
                continue;
            }
            let mut apps = BTreeMap::new();
            if let Some(app_map) = d.get("apps").and_then(Value::as_object) {
                for (app, ms) in app_map {
                    if let Some(ms) = ms.as_f64() {
                        if ms > 0.0 {
                            apps.insert(app.chars().take(60).collect::<String>(), ms as i64);
                        }
                    }
                }
            }
            self.days.insert(
                key.clone(),
                Day { first: first as i64, last: (last as i64).min(now), active_ms: (active as i64).max(0), apps },
            );
        }
        self.prune();
    }

    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        for (key, day) in &self.days {
            let apps: Map<String, Value> = day.apps.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            map.insert(
                key.clone(),
                json!({ "first": day.first, "last": day.last, "activeMs": day.active_ms, "apps": apps }),
            );
        }
        Value::Object(map)
    }

    /// User was present for `delta_ms`, ending at `t`, in `app`.
    pub fn note(&mut self, t: i64, app: &str, delta_ms: i64) {
        if delta_ms <= 0 {
            return;
        }
        let key = day_key(t);
        if !self.days.contains_key(&key) {
            self.days.insert(key.clone(), Day { first: t - delta_ms, last: t, active_ms: 0, apps: BTreeMap::new() });
            self.prune();
        }
        let Some(day) = self.days.get_mut(&key) else { return };
        day.last = day.last.max(t);
        day.active_ms += delta_ms;
        if !app.is_empty() {
            *day.apps.entry(app.to_string()).or_insert(0) += delta_ms;
            while day.apps.len() > LEDGER_MAX_APPS {
                if let Some(smallest) = day.apps.iter().min_by_key(|(_, ms)| **ms).map(|(k, _)| k.clone()) {
                    day.apps.remove(&smallest);
                } else {
                    break;
                }
            }
        }
    }

    pub fn prune(&mut self) {
        while self.days.len() > LEDGER_KEEP_DAYS {
            let oldest = self.days.keys().next().cloned();
            match oldest {
                Some(key) => {
                    self.days.remove(&key);
                }
                None => break,
            }
        }
    }

    /// Today so far: active minutes and when the day started.
    pub fn today(&self, now: i64) -> Value {
        match self.days.get(&day_key(now)) {
            Some(day) => json!({
                "activeMinutes": ((day.active_ms as f64) / 60_000.0).round() as i64,
                "firstSeenAt": day.first,
            }),
            None => Value::Null,
        }
    }

    /// Today's top apps (Fonix itself excluded), at least 5 minutes each.
    pub fn top_apps(&self, now: i64, max: usize) -> Vec<Value> {
        let Some(day) = self.days.get(&day_key(now)) else { return Vec::new() };
        let mut apps: Vec<(&String, &i64)> = day
            .apps
            .iter()
            .filter(|(app, ms)| !app.is_empty() && app.as_str() != "Fonix" && app.as_str() != "Stonic" && **ms >= LEDGER_MIN_ACTIVE_MS)
            .collect();
        apps.sort_by(|a, b| b.1.cmp(a.1));
        apps.into_iter()
            .take(max)
            .map(|(name, ms)| json!({ "name": name, "minutes": ((*ms as f64) / 60_000.0).round() as i64 }))
            .collect()
    }

    /// Previous days, newest first, one sentence each. Today excluded.
    pub fn lines(&self, now: i64, max: usize) -> Vec<String> {
        let today_key = day_key(now);
        let yesterday_key = day_key(now - 24 * 60 * 60 * 1000);
        let mut keys: Vec<&String> = self
            .days
            .iter()
            .filter(|(key, day)| key.as_str() < today_key.as_str() && day.active_ms >= LEDGER_MIN_ACTIVE_MS)
            .map(|(key, _)| key)
            .collect();
        keys.sort();
        keys.reverse();
        keys.into_iter()
            .take(max)
            .map(|key| {
                let Some(day) = self.days.get(key) else { return String::new() };
                let parts: Vec<i32> = key.split('-').filter_map(|p| p.parse().ok()).collect();
                let (y, m, d) = if parts.len() == 3 { (parts[0], parts[1] as u32, parts[2] as u32) } else { (1970, 1, 1) };
                let weekday = WEEKDAYS[weekday_of(y, m, d)];
                let label = if key == &yesterday_key {
                    format!("Yesterday ({weekday})")
                } else {
                    format!("{weekday} {d} {}", MONTHS[(m.saturating_sub(1)) as usize % 12])
                };
                let mut apps: Vec<(&String, &i64)> = day.apps.iter().collect();
                apps.sort_by(|a, b| b.1.cmp(a.1));
                let apps: Vec<&str> = apps.iter().take(3).map(|(name, _)| name.as_str()).collect();
                format!(
                    "{label}: at the computer {}–{}, about {} of it active{}.",
                    clock(day.first),
                    clock(day.last),
                    human_minutes(day.active_ms),
                    if apps.is_empty() { String::new() } else { format!(" — mostly {}", apps.join(", ")) }
                )
            })
            .filter(|line| !line.is_empty())
            .collect()
    }
}

// ── Idle time ────────────────────────────────────────────────────────────

/// Seconds since the last mouse/keyboard input, the Rust equivalent of
/// Electron's `powerMonitor.getSystemIdleTime()`. `None` = not available.
pub fn system_idle_seconds() -> Option<u64> {
    #[cfg(windows)]
    {
        return win_idle::idle_seconds();
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
mod win_idle {
    use std::os::raw::c_int;

    #[repr(C)]
    struct LastInputInfo {
        cb_size: u32,
        dw_time: u32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetLastInputInfo(info: *mut LastInputInfo) -> c_int;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTickCount() -> u32;
    }

    pub fn idle_seconds() -> Option<u64> {
        let mut info = LastInputInfo { cb_size: std::mem::size_of::<LastInputInfo>() as u32, dw_time: 0 };
        if unsafe { GetLastInputInfo(&mut info) } == 0 {
            return None;
        }
        let now = unsafe { GetTickCount() };
        Some((now.wrapping_sub(info.dw_time) / 1000) as u64)
    }
}

#[cfg(windows)]
mod win_time {
    use std::os::raw::c_int;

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
        fn SystemTimeToTzSpecificLocalTime(
            zone: *const std::ffi::c_void,
            universal: *const SystemTime,
            local: *mut SystemTime,
        ) -> c_int;
    }

    pub fn to_local(utc: &SystemTime) -> Option<SystemTime> {
        let mut local = SystemTime::default();
        let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), utc, &mut local) };
        if ok == 0 { None } else { Some(local) }
    }
}

// ── Manager ──────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct ActiveFocus {
    app: String,
    title: String,
    private: bool,
    own: bool,
    since: i64,
}

impl ActiveFocus {
    fn to_json(&self) -> Value {
        json!({
            "app": self.app, "title": self.title, "private": self.private,
            "own": self.own, "since": self.since,
        })
    }
}

/// State machine behind `awareness:event`. The host drives it with
/// `poll(now)` / `tick(now)` and forwards focus and lock/sleep events.
pub struct AwarenessManager {
    dir: PathBuf,
    diary_path: PathBuf,
    pub running: bool,
    boot_at: i64,
    start_logged: bool,
    active_since: i64,
    away: bool,
    away_since: i64,
    locked: bool,
    suspended_at: i64,
    focus: Option<ActiveFocus>,
    mic_in_call_by: Option<String>,
    screen_awake: bool,
    idle_ticks: u64,
    idle_awake_ticks: u64,
    last_poll_at: i64,
    ledger_saved_at: i64,
    pub timeline: Timeline,
    pub ledger: DayLedger,
    dirty: bool,
    on_battery: bool,
    events: Vec<Value>,
}

impl AwarenessManager {
    pub fn new(user_data_dir: &Path, now: i64) -> Self {
        let dir = user_data_dir.join("awareness");
        Self {
            diary_path: dir.join("diary.json"),
            dir,
            running: false,
            boot_at: now,
            start_logged: false,
            active_since: now,
            away: false,
            away_since: 0,
            locked: false,
            suspended_at: 0,
            focus: None,
            mic_in_call_by: None,
            screen_awake: false,
            idle_ticks: 0,
            idle_awake_ticks: 0,
            last_poll_at: 0,
            ledger_saved_at: 0,
            timeline: Timeline::new(),
            ledger: DayLedger::new(),
            dirty: false,
            on_battery: false,
            events: Vec::new(),
        }
    }

    pub fn diary_path(&self) -> &Path {
        &self.diary_path
    }

    /// On/off from the renderer (`configure({ enabled })`).
    pub fn configure(&mut self, enabled: bool, now: i64) -> Value {
        if enabled {
            self.start(now);
        } else {
            self.stop(now);
            self.drop_stale_diary(now);
        }
        self.status()
    }

    pub fn status(&self) -> Value {
        json!({ "ok": true, "running": self.running, "focusWatcher": false })
    }

    pub fn start(&mut self, now: i64) {
        if self.running {
            return;
        }
        self.running = true;
        let _ = fs::create_dir_all(&self.dir);
        if let Ok(text) = fs::read_to_string(&self.diary_path) {
            if let Ok(saved) = serde_json::from_str::<Value>(&text) {
                self.timeline.load(saved.get("entries"), now);
                self.ledger.load(saved.get("days"), now);
            }
        }
        // One "opened" per process, however often the setting toggles.
        if !self.start_logged {
            self.start_logged = true;
            self.timeline.add(json!({ "t": self.boot_at, "kind": "start" }));
        }
        self.active_since = now;
        self.away = false;
        self.last_poll_at = now;
        self.idle_ticks = 0;
        self.idle_awake_ticks = 0;
        self.mark_dirty();
    }

    pub fn stop(&mut self, now: i64) {
        if !self.running {
            return;
        }
        self.running = false;
        self.focus = None;
        self.mic_in_call_by = None;
        self.screen_awake = false;
        self.dirty = true;
        self.save(now);
    }

    /// Awareness is off and the diary is old: remove it from disk.
    pub fn drop_stale_diary(&self, now: i64) {
        let Ok(meta) = fs::metadata(&self.diary_path) else { return };
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if now - modified < KEEP_MS {
            return;
        }
        let _ = fs::remove_file(&self.diary_path);
    }

    /// No input, but something keeps the screen awake: the user is watching.
    pub fn watching(&self, idle_seconds: u64) -> bool {
        self.screen_awake && idle_seconds >= WATCH_AFTER_S && idle_seconds < WATCH_MAX_IDLE_S
    }

    /// Renderer clock; carries the moment signals (away, call, screen, stretch).
    pub fn tick(&mut self, now: i64) -> Value {
        let idle = system_idle_seconds().unwrap_or(0);
        let payload = json!({
            "type": "tick",
            "idleSeconds": idle,
            "away": self.away,
            "locked": self.locked,
            "watching": self.watching(idle),
            "micInCallBy": self.mic_in_call_by,
            "screenAwake": self.screen_awake,
            "stretchMinutes": ((now - self.active_since).max(0) as f64 / 60_000.0).round() as i64,
        });
        self.emit(&payload);
        payload
    }

    pub fn poll(&mut self, now: i64) {
        let idle = system_idle_seconds();
        self.poll_with_idle(now, idle);
    }

    /// Poll with the idle time supplied (tests, platforms without a reader).
    /// `None` = idle time unavailable, the JS catch returns early.
    pub fn poll_with_idle(&mut self, now: i64, idle: Option<u64>) {
        if !self.running {
            return;
        }
        let Some(idle) = idle else { return };
        // After sleep or a stuck clock one poll must not become "hours".
        let delta = (now - (if self.last_poll_at > 0 { self.last_poll_at } else { now }))
            .clamp(0, 3 * POLL_MS as i64);
        self.last_poll_at = now;

        if idle >= AWAY_AFTER_S {
            self.idle_ticks += 1;
            if self.screen_awake {
                self.idle_awake_ticks += 1;
            }
        } else if !self.away {
            self.idle_ticks = 0;
            self.idle_awake_ticks = 0;
        }

        // Screen busy means not away - up to the long-film limit.
        let watching = self.screen_awake && idle < WATCH_MAX_IDLE_S;
        if !self.away && idle >= AWAY_AFTER_S && !watching {
            self.away = true;
            // A video that just stopped still counts as watching: away from then.
            self.away_since = if self.watched_while_idle() { now } else { now - idle as i64 * 1000 };
            self.timeline.add(json!({ "t": self.away_since, "kind": "away" }));
            self.mark_dirty();
        } else if self.away && idle < 10 && !self.locked {
            self.come_back(now, "back");
        }

        if !self.locked && !self.away && (idle < AWAY_AFTER_S || watching) {
            let app = match &self.focus {
                Some(focus) => {
                    if focus.own {
                        "Fonix".to_string()
                    } else {
                        focus.app.clone()
                    }
                }
                None => String::new(),
            };
            self.ledger.note(now, &app, delta);
            if now - self.ledger_saved_at >= LEDGER_SAVE_MS {
                self.ledger_saved_at = now;
                self.mark_dirty();
            }
        }
        if self.timeline.prune(now) {
            self.mark_dirty();
        }
    }

    fn watched_while_idle(&self) -> bool {
        self.idle_ticks > 0 && self.idle_awake_ticks as f64 / self.idle_ticks as f64 >= WATCHED_SHARE
    }

    fn come_back(&mut self, now: i64, kind: &str) {
        let away_ms = if self.away_since > 0 { now - self.away_since } else { 0 };
        let mins = ((away_ms.max(0) as f64) / 60_000.0).round() as i64;
        let watched = self.watched_while_idle();
        self.away = false;
        self.away_since = 0;
        self.idle_ticks = 0;
        self.idle_awake_ticks = 0;
        self.timeline.add(json!({ "t": now, "kind": "back", "mins": mins }));
        if away_ms >= LONG_AWAY_MS {
            self.active_since = now;
        }
        self.mark_dirty();
        self.emit(&json!({ "type": kind, "awayMinutes": mins, "watched": watched }));
    }

    pub fn on_lock(&mut self, now: i64) {
        self.locked = true;
        self.timeline.add(json!({ "t": now, "kind": "lock" }));
        self.mark_dirty();
    }

    pub fn on_unlock(&mut self, now: i64) {
        self.locked = false;
        self.timeline.add(json!({ "t": now, "kind": "unlock" }));
        // The idle clock keeps running while locked; unlocking is coming back.
        if self.away {
            self.come_back(now, "unlock");
        } else {
            self.emit(&json!({ "type": "unlock", "awayMinutes": 0 }));
        }
        self.mark_dirty();
    }

    pub fn on_suspend(&mut self, now: i64) {
        self.suspended_at = now;
        self.timeline.add(json!({ "t": now, "kind": "sleep" }));
        self.dirty = true;
        self.save(now);
    }

    pub fn on_resume(&mut self, now: i64) {
        let slept_ms = if self.suspended_at > 0 { now - self.suspended_at } else { 0 };
        let mins = ((slept_ms.max(0) as f64) / 60_000.0).round() as i64;
        self.suspended_at = 0;
        self.timeline.add(json!({ "t": now, "kind": "wake", "mins": mins }));
        if slept_ms >= LONG_AWAY_MS {
            self.active_since = now;
        }
        // Waking up is coming back: the old away count means nothing.
        self.away = false;
        self.away_since = 0;
        self.idle_ticks = 0;
        self.idle_awake_ticks = 0;
        self.last_poll_at = now;
        self.mark_dirty();
        self.emit(&json!({ "type": "wake", "awayMinutes": mins }));
    }

    /// Foreground window from the host (`_onFocus`). `own` = it is our window.
    pub fn on_focus(&mut self, app: &str, title: &str, own: bool, now: i64) {
        if !self.running {
            return;
        }
        let mut focus = sanitize_focus(app, title);
        if own {
            focus = Focus { app: OWN_APP_NAME.to_string(), title: String::new(), private: false };
        }
        let same_app = self.focus.as_ref().map(|f| f.app == focus.app).unwrap_or(false);
        let changed = !same_app || self.focus.as_ref().map(|f| f.title != focus.title).unwrap_or(true);
        let since = if same_app { self.focus.as_ref().map(|f| f.since).unwrap_or(now) } else { now };
        self.focus = Some(ActiveFocus {
            app: focus.app.clone(),
            title: focus.title.clone(),
            private: focus.private,
            own,
            since,
        });
        if self.timeline.note_focus(&focus, now) {
            self.mark_dirty();
        }
        // The engine reasons on this; the title stays on disk, not in the event.
        if changed {
            self.emit(&json!({ "type": "focus", "own": own, "appChanged": !same_app }));
        }
    }

    /// Mic users reported by the focus watcher, `a.exe|b.exe`.
    pub fn set_mic(&mut self, list: &str) {
        let own = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_default()
            .to_lowercase();
        let caller = list
            .split('|')
            .map(str::trim)
            .filter(|name| !name.is_empty() && name.to_lowercase() != own && !name.to_lowercase().contains("stonic"))
            .find(|name| {
                let lower = name.to_lowercase();
                CALL_APP_WORDS.iter().any(|word| lower.contains(*word))
            });
        self.mic_in_call_by = caller.map(|name| {
            let mut name = name.to_string();
            if name.to_lowercase().ends_with(".exe") {
                name.truncate(name.len() - 4);
            }
            // Drop a "_<10+ alnum>" build suffix.
            if let Some(pos) = name.rfind('_') {
                let suffix = &name[pos + 1..];
                if suffix.len() >= 10 && suffix.chars().all(|c| c.is_ascii_alphanumeric()) {
                    name.truncate(pos);
                }
            }
            name
        });
    }

    pub fn set_screen_awake(&mut self, awake: bool) {
        self.screen_awake = awake;
    }

    pub fn set_on_battery(&mut self, on_battery: bool) {
        self.on_battery = on_battery;
    }

    /// Full state for the renderer / Mind panel. The JS shape, field for field.
    pub fn snapshot(&self, now: i64) -> Value {
        let idle = system_idle_seconds().unwrap_or(0);
        json!({
            "ok": true,
            "running": self.running,
            "now": now,
            "idleSeconds": idle,
            "away": self.away,
            "locked": self.locked,
            "watching": self.watching(idle),
            "onBattery": self.on_battery,
            "active": self.focus.as_ref().map(|f| f.to_json()).unwrap_or(Value::Null),
            "micInCallBy": self.mic_in_call_by,
            "focusWatcher": false,
            "activeStretchMinutes": ((now - self.active_since).max(0) as f64 / 60_000.0).round() as i64,
            "appOpenMinutes": ((now - self.boot_at).max(0) as f64 / 60_000.0).round() as i64,
            "digest": if self.running { self.timeline.digest(now, 14, 12 * 60 * 60 * 1000) } else { Vec::<String>::new() },
            "today": if self.running { self.ledger.today(now) } else { Value::Null },
            "todayApps": if self.running { self.ledger.top_apps(now, 3) } else { Vec::<Value>::new() },
            "recentDays": if self.running { self.ledger.lines(now, 3) } else { Vec::<String>::new() },
        })
    }

    /// A screen picture, only when the Mind asks for one.
    // shortcut: Electron's desktopCapturer + JPEG encoding is not available in a
    // std-only build, upgrade when a capture path is wired in.
    pub fn capture_screen(&self) -> Value {
        if !self.running {
            return json!({ "ok": false, "error": "awareness_off" });
        }
        if let Some(focus) = &self.focus {
            if focus.private {
                return json!({ "ok": false, "error": "private_window" });
            }
            if focus.own {
                return json!({ "ok": false, "error": "stonic_window" });
            }
        }
        if self.locked {
            return json!({ "ok": false, "error": "locked" });
        }
        json!({ "ok": false, "error": "unavailable" })
    }

    /// The Mind's decisions on disk: awareness/awareness.log, one line each.
    pub fn write_log(&self, kind: &str, message: &str, details: Option<&Value>) -> Value {
        let result = (|| -> std::io::Result<()> {
            fs::create_dir_all(&self.dir)?;
            let file = self.dir.join("awareness.log");
            if let Ok(meta) = fs::metadata(&file) {
                if meta.len() > LOG_MAX_BYTES {
                    let _ = fs::rename(&file, self.dir.join("awareness.log.old"));
                }
            }
            let mut extra = String::new();
            if let Some(details) = details {
                if !details.is_null() {
                    let text = match details {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    let clipped: String = flat.chars().take(600).collect();
                    extra = format!(" | {clipped}");
                }
            }
            let kind = if kind.is_empty() { "info" } else { kind };
            let message: String = message.chars().take(300).collect();
            let line = format!("{} [{kind}] {message}{extra}\n", iso_now());
            use std::io::Write;
            let mut handle = fs::OpenOptions::new().create(true).append(true).open(&file)?;
            handle.write_all(line.as_bytes())
        })();
        match result {
            Ok(()) => json!({ "ok": true }),
            Err(err) => json!({ "ok": false, "error": err.to_string() }),
        }
    }

    /// Queue an event for the renderer (`awareness:event` with `at` added).
    fn emit(&mut self, payload: &Value) {
        let mut event = payload.clone();
        if let Value::Object(map) = &mut event {
            map.insert("at".to_string(), json!(crate_now()));
        }
        self.events.push(event);
    }

    pub fn drain_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.events)
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        // The JS debounces the disk write with a 30 s timer; the host calls
        // `save` on the same cadence (or at quit with `save` directly).
    }

    /// Write the diary if anything changed.
    pub fn save(&mut self, now: i64) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let _ = fs::create_dir_all(&self.dir);
        let diary = json!({
            "savedAt": now,
            "entries": self.timeline.to_json(),
            "days": self.ledger.to_json(),
        });
        if let Err(err) = fs::write(&self.diary_path, diary.to_string()) {
            eprintln!("[Awareness] Diary save failed: {err}");
        }
    }
}

fn crate_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `new Date().toISOString()` for the log line.
fn iso_now() -> String {
    let ms = crate_now();
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let hh = rem / 3_600_000;
    let mm = rem / 60_000 % 60;
    let ss = rem / 1000 % 60;
    format!("{y:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", m, d, hh, mm, ss, rem % 1000)
}
