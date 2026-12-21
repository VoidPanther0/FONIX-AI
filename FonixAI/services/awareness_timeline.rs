// Port of FONIX-GEN1/Fonix/services/awareness-timeline.js.
//
// The awareness diary: `Timeline` (focus / away / lock entries and the `digest()`
// lines the model reads) and `DayLedger` (per-day active time, top apps).
// Not ported: the local timezone - all clock and day math here is UTC.

use std::cmp::Ordering;

use serde_json::{json, Map, Value};

pub const KEEP_MS: f64 = 18.0 * 60.0 * 60.0 * 1000.0;
pub const MIN_SEGMENT_MS: f64 = 45.0 * 1000.0;
pub const TITLE_SETTLE_MS: f64 = 15.0 * 1000.0;
pub const DAY_CUT_HOURS: f64 = 5.0;

const MAX_ENTRIES: usize = 600;
const TITLE_MAX: usize = 110;
const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const HOUR_MS: f64 = 60.0 * 60.0 * 1000.0;
const MINUTE_MS: f64 = 60.0 * 1000.0;

const LEDGER_KEEP_DAYS: usize = 8;
const LEDGER_MAX_APPS: usize = 16;
const LEDGER_MIN_ACTIVE_MS: f64 = 5.0 * 60.0 * 1000.0;

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const PRIVATE_TITLE: [&str; 4] = ["inprivate", "incognito", "private browsing", "private window"];
const PRIVATE_APPS: [&str; 8] = [
    "keepass", "keepassxc", "1password", "bitwarden", "lastpass", "dashlane", "nordpass", "enpass",
];

// ── Small JS-compatible helpers ─────────────────────────────────────────────

/// `Math.round`: halves go towards +Infinity (Rust's `round` goes away from 0).
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Keeps JSON looking like `JSON.stringify`: integral numbers stay integers.
fn json_num(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.0e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

// ── Calendar math (UTC) ────────────────────────────────────────────────────

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[derive(Clone, Copy, Default)]
struct DateParts {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
}

fn date_parts(t_ms: f64) -> DateParts {
    let ms = if t_ms.is_finite() { t_ms.trunc() as i64 } else { 0 };
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    DateParts {
        year,
        month,
        day,
        hour: rem / 3_600_000,
        minute: (rem % 3_600_000) / 60_000,
    }
}

fn pad2(n: i64) -> String {
    format!("{n:02}")
}

fn clock(t_ms: f64) -> String {
    let p = date_parts(t_ms);
    format!("{}:{}", pad2(p.hour), pad2(p.minute))
}

fn weekday_of(y: i64, m: i64, d: i64) -> usize {
    ((days_from_civil(y, m, d).rem_euclid(7) + 4) % 7) as usize
}

/// `YYYY-MM-DD` for the "day" that starts at 05:00 (a 3am worker is on yesterday).
pub fn day_key(t_ms: f64) -> String {
    let p = date_parts(t_ms - DAY_CUT_HOURS * HOUR_MS);
    format!("{}-{}-{}", p.year, pad2(p.month), pad2(p.day))
}

fn is_day_key(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && [0, 1, 2, 3, 5, 6, 8, 9].iter().all(|&i| b[i].is_ascii_digit())
}

/// 95 -> "1h 35m", 7 -> "7m", 0 -> "<1m".
pub fn human_minutes(ms: f64) -> String {
    let mins = js_round(ms / MINUTE_MS);
    if mins < 1.0 {
        return "<1m".to_string();
    }
    if mins < 60.0 {
        return format!("{}m", mins as i64);
    }
    let h = (mins / 60.0).floor();
    let m = mins % 60.0;
    if m != 0.0 {
        format!("{}h {}m", h as i64, m as i64)
    } else {
        format!("{}h", h as i64)
    }
}

// ── Focus sanitizing ───────────────────────────────────────────────────────

fn strip_exe_suffix(app: &str) -> &str {
    match app.get(app.len().saturating_sub(4)..) {
        Some(tail) if tail.eq_ignore_ascii_case(".exe") => &app[..app.len() - 4],
        _ => app,
    }
}

fn is_word_char(c: Option<char>) -> bool {
    matches!(c, Some(c) if c.is_ascii_alphanumeric() || c == '_')
}

/// JS `\bphrase\b` on an already lowercased string, `\b` being ASCII word based.
fn contains_word_phrase(haystack: &str, phrase: &str) -> bool {
    if phrase.is_empty() {
        return false;
    }
    let mut from = 0;
    while from < haystack.len() {
        let Some(rel) = haystack[from..].find(phrase) else { return false };
        let start = from + rel;
        let end = start + phrase.len();
        let before = haystack[..start].chars().next_back();
        let after = haystack[end..].chars().next();
        if !is_word_char(before) && !is_word_char(after) {
            return true;
        }
        from = end;
    }
    false
}

/// Window name/title cleaned, and hidden when it is private browsing or a password manager.
pub fn sanitize_focus(raw_app: &str, raw_title: &str) -> Value {
    let app: String = strip_exe_suffix(raw_app).trim().chars().take(60).collect();
    let title: String = raw_title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title_lower = title.to_lowercase();
    let is_private = PRIVATE_TITLE.iter().any(|p| contains_word_phrase(&title_lower, p))
        || PRIVATE_APPS.contains(&app.to_lowercase().as_str());
    let app_name = if app.is_empty() { "unknown".to_string() } else { app };
    if is_private {
        return json!({ "app": app_name, "title": "(private)", "private": true });
    }
    // shortcut: limits count chars, the JS counts UTF-16 units; only differs for emoji.
    let title = if title.chars().count() > TITLE_MAX {
        let clipped: String = title.chars().take(TITLE_MAX).collect();
        format!("{}…", clipped.trim_end())
    } else {
        title
    };
    json!({ "app": app_name, "title": title, "private": false })
}

// ── Timeline ──────────────────────────────────────────────────────────────

fn entry_t(entry: &Value) -> f64 {
    entry.get("t").and_then(Value::as_f64).unwrap_or(f64::NAN)
}

#[derive(Default)]
pub struct Timeline {
    entries: Vec<Value>,
}

#[derive(Clone, Copy)]
pub struct DigestOptions {
    pub max_lines: usize,
    pub since_ms: f64,
}

impl Default for DigestOptions {
    fn default() -> Self {
        Self { max_lines: 14, since_ms: 12.0 * HOUR_MS }
    }
}

struct Seg {
    start: f64,
    app: Value,
    titles: Vec<(String, f64)>,
}

enum Row {
    App { start: f64, end: f64, app: Value, titles: Vec<(String, f64)>, current: bool },
    Event { kind: String, t: f64, mins: Option<f64> },
}

fn add_title(titles: &mut Vec<(String, f64)>, title: &str, ms: f64) {
    if let Some(entry) = titles.iter_mut().find(|(t, _)| t.as_str() == title) {
        entry.1 += ms;
    } else {
        titles.push((title.to_string(), ms));
    }
}

fn push_seg(rows: &mut Vec<Row>, seg: Seg, end_t: f64) {
    let dur = (end_t - seg.start).max(0.0);
    if dur >= MIN_SEGMENT_MS {
        rows.push(Row::App { start: seg.start, end: end_t, app: seg.app, titles: seg.titles, current: false });
    }
}

impl Timeline {
    pub fn new() -> Self {
        Self { entries: Vec::new() }
    }

    /// Restore from disk. Broken or old entries are dropped silently.
    pub fn load(&mut self, list: &Value, now: f64) {
        let mut items: Vec<Value> = list
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|e| {
                        let t = entry_t(e);
                        e.get("kind").and_then(Value::as_str).is_some()
                            && t.is_finite()
                            && now - t < KEEP_MS
                            && t <= now
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        items.sort_by(|a, b| entry_t(a).partial_cmp(&entry_t(b)).unwrap_or(Ordering::Equal));
        if items.len() > MAX_ENTRIES {
            let drop_n = items.len() - MAX_ENTRIES;
            items.drain(0..drop_n);
        }
        self.entries = items;
    }

    pub fn to_json(&self) -> Value {
        Value::Array(self.entries.clone())
    }

    pub fn entries(&self) -> &[Value] {
        &self.entries
    }

    /// Insert in time order; `away` keeps its real (earlier) time.
    pub fn add(&mut self, entry: Value) {
        let t = entry_t(&entry);
        if !t.is_finite() {
            return;
        }
        let mut i = self.entries.len();
        while i > 0 && entry_t(&self.entries[i - 1]) > t {
            i -= 1;
        }
        self.entries.insert(i, entry);
        if self.entries.len() > MAX_ENTRIES {
            let drop_n = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(0..drop_n);
        }
    }

    /// The foreground window changed. `true` = something was written.
    pub fn note_focus(&mut self, focus: &Value, t: f64) -> bool {
        let app = focus.get("app").cloned().unwrap_or(Value::Null);
        let title = focus.get("title").cloned().unwrap_or(Value::Null);
        let private = focus.get("private").cloned().unwrap_or(Value::Bool(false));
        if let Some(last) = self.entries.last_mut() {
            if last.get("kind").and_then(Value::as_str) == Some("app") && last.get("app") == Some(&app) {
                if last.get("title") == Some(&title) {
                    return false;
                }
                let last_t = entry_t(last);
                if t - last_t < TITLE_SETTLE_MS {
                    if let Some(obj) = last.as_object_mut() {
                        obj.insert("title".to_string(), title.clone());
                        obj.insert("private".to_string(), private.clone());
                    }
                    return true;
                }
            }
        }
        self.add(json!({ "t": t, "kind": "app", "app": app, "title": title, "private": private }));
        true
    }

    pub fn prune(&mut self, now: f64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| now - entry_t(e) < KEEP_MS);
        before != self.entries.len()
    }

    /// A few lines the model can read, with the default 14 lines / 12 hours.
    pub fn digest(&self, now: f64) -> Vec<String> {
        self.digest_with(now, DigestOptions::default())
    }

    /// Consecutive entries of one app become one line (with its two longest
    /// titles), windows shorter than 45s are dropped, old lines collapse.
    pub fn digest_with(&self, now: f64, options: DigestOptions) -> Vec<String> {
        let from = now - options.since_ms;
        let list: Vec<&Value> = self.entries.iter().filter(|e| entry_t(e) >= from).collect();
        let mut rows: Vec<Row> = Vec::new();
        let mut seg: Option<Seg> = None;

        for (i, e) in list.iter().enumerate() {
            let t = entry_t(e);
            let next_t = list.get(i + 1).map(|n| entry_t(n)).unwrap_or(now);
            let kind = e.get("kind").and_then(Value::as_str).unwrap_or("");
            if kind == "app" {
                let app = e.get("app").cloned().unwrap_or(Value::Null);
                let title = e.get("title").and_then(Value::as_str).unwrap_or("").to_string();
                if let Some(current) = seg.as_mut() {
                    if current.app == app {
                        if !title.is_empty() {
                            add_title(&mut current.titles, &title, next_t - t);
                        }
                        continue;
                    }
                }
                if let Some(previous) = seg.take() {
                    push_seg(&mut rows, previous, t);
                }
                let mut fresh = Seg { start: t, app, titles: Vec::new() };
                if !title.is_empty() {
                    fresh.titles.push((title, next_t - t));
                }
                seg = Some(fresh);
                continue;
            }
            if let Some(previous) = seg.take() {
                push_seg(&mut rows, previous, t);
            }
            rows.push(Row::Event {
                kind: kind.to_string(),
                t,
                mins: e.get("mins").and_then(Value::as_f64),
            });
        }
        // The window still in front always gets a line, even if just opened.
        if let Some(current) = seg.take() {
            rows.push(Row::App {
                start: current.start,
                end: now,
                app: current.app,
                titles: current.titles,
                current: true,
            });
        }

        let mut lines: Vec<String> = Vec::new();
        for row in &rows {
            match row {
                Row::App { start, end, app, titles, current } => {
                    let mut sorted = titles.clone();
                    sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));
                    sorted.truncate(2);
                    let titles_text =
                        sorted.iter().map(|(t, _)| format!("\"{t}\"")).collect::<Vec<_>>().join("; ");
                    let span = if *current {
                        format!("{}–now", clock(*start))
                    } else {
                        format!("{}–{}", clock(*start), clock(*end))
                    };
                    let app_text = match app {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    lines.push(format!(
                        "{span} ({}) {app_text}{}",
                        human_minutes(end - start),
                        if titles_text.is_empty() { String::new() } else { format!(" — {titles_text}") }
                    ));
                }
                Row::Event { kind, t, mins } => {
                    let suffix = match mins {
                        Some(m) if m.is_finite() && *m != 0.0 => {
                            format!(" after {}", human_minutes(m * MINUTE_MS))
                        }
                        _ => String::new(),
                    };
                    let line = match kind.as_str() {
                        "away" => Some(format!("{} stepped away from the computer", clock(*t))),
                        "back" => Some(format!("{} came back{suffix}", clock(*t))),
                        "lock" => Some(format!("{} locked the computer", clock(*t))),
                        "unlock" => Some(format!("{} unlocked the computer", clock(*t))),
                        "sleep" => Some(format!("{} computer went to sleep", clock(*t))),
                        "wake" => Some(format!("{} computer woke up{suffix}", clock(*t))),
                        "start" => Some(format!("{} Fonix was opened", clock(*t))),
                        _ => None,
                    };
                    if let Some(line) = line {
                        lines.push(line);
                    }
                }
            }
        }

        if lines.len() <= options.max_lines {
            return lines;
        }
        let keep = options.max_lines.saturating_sub(1);
        let dropped = lines.len() - keep;
        let mut out = vec![format!("(earlier today: {dropped} more entries, not shown)")];
        out.extend(lines[dropped..].iter().cloned());
        out
    }
}

// ── Day ledger ────────────────────────────────────────────────────────────

#[derive(Clone)]
struct Day {
    first: f64,
    last: f64,
    active_ms: f64,
    apps: Vec<(String, f64)>,
}

#[derive(Default)]
pub struct DayLedger {
    days: std::collections::BTreeMap<String, Day>,
}

impl DayLedger {
    pub fn new() -> Self {
        Self { days: std::collections::BTreeMap::new() }
    }

    pub fn load(&mut self, raw: &Value, now: f64) {
        self.days.clear();
        let Some(map) = raw.as_object() else { return };
        for (key, d) in map {
            if !is_day_key(key) {
                continue;
            }
            let Some(obj) = d.as_object() else { continue };
            let (Some(first), Some(last), Some(active_ms)) = (
                obj.get("first").and_then(Value::as_f64),
                obj.get("last").and_then(Value::as_f64),
                obj.get("activeMs").and_then(Value::as_f64),
            ) else {
                continue;
            };
            if first > now {
                continue;
            }
            let mut apps: Vec<(String, f64)> = Vec::new();
            if let Some(apps_map) = obj.get("apps").and_then(Value::as_object) {
                for (app, ms) in apps_map {
                    let Some(ms) = ms.as_f64() else { continue };
                    if !(ms > 0.0) {
                        continue;
                    }
                    let name: String = app.chars().take(60).collect();
                    if let Some(existing) = apps.iter_mut().find(|(n, _)| *n == name) {
                        existing.1 = ms;
                    } else {
                        apps.push((name, ms));
                    }
                }
            }
            self.days.insert(
                key.clone(),
                Day { first, last: last.min(now), active_ms: active_ms.max(0.0), apps },
            );
        }
        self.prune();
    }

    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        for (key, d) in &self.days {
            let mut apps = Map::new();
            for (name, ms) in &d.apps {
                apps.insert(name.clone(), json_num(*ms));
            }
            out.insert(
                key.clone(),
                json!({
                    "first": json_num(d.first),
                    "last": json_num(d.last),
                    "activeMs": json_num(d.active_ms),
                    "apps": Value::Object(apps),
                }),
            );
        }
        Value::Object(out)
    }

    /// The user was in front for `delta_ms`, ending at `t`, in `app`.
    pub fn note(&mut self, t: f64, app: &str, delta_ms: f64) {
        if !t.is_finite() || !(delta_ms > 0.0) {
            return;
        }
        let key = day_key(t);
        if !self.days.contains_key(&key) {
            self.days.insert(
                key.clone(),
                Day { first: t - delta_ms, last: t, active_ms: 0.0, apps: Vec::new() },
            );
            self.prune();
        }
        let Some(day) = self.days.get_mut(&key) else { return };
        day.last = day.last.max(t);
        day.active_ms += delta_ms;
        if !app.is_empty() {
            if let Some(entry) = day.apps.iter_mut().find(|(name, _)| name.as_str() == app) {
                entry.1 += delta_ms;
            } else {
                day.apps.push((app.to_string(), delta_ms));
            }
            if day.apps.len() > LEDGER_MAX_APPS {
                let mut sorted = day.apps.clone();
                sorted.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal));
                if let Some((name, _)) = sorted.first() {
                    day.apps.retain(|(n, _)| n != name);
                }
            }
        }
    }

    pub fn prune(&mut self) {
        let keys: Vec<String> = self.days.keys().cloned().collect();
        let drop_n = keys.len().saturating_sub(LEDGER_KEEP_DAYS);
        for key in keys.into_iter().take(drop_n) {
            self.days.remove(&key);
        }
    }

    /// Today so far: active minutes and when the day started.
    pub fn today(&self, now: f64) -> Value {
        match self.days.get(&day_key(now)) {
            None => Value::Null,
            Some(d) => json!({
                "activeMinutes": json_num(js_round(d.active_ms / MINUTE_MS)),
                "firstSeenAt": json_num(d.first),
            }),
        }
    }

    /// Where today's time went (Fonix itself excluded), apps under 5 minutes skipped.
    pub fn top_apps(&self, now: f64, max: usize) -> Value {
        let Some(d) = self.days.get(&day_key(now)) else { return json!([]) };
        let mut list: Vec<&(String, f64)> = d
            .apps
            .iter()
            .filter(|(app, ms)| !app.is_empty() && app.as_str() != "Fonix" && app.as_str() != "Stonic" && *ms >= LEDGER_MIN_ACTIVE_MS)
            .collect();
        list.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));
        list.truncate(max);
        json!(list
            .iter()
            .map(|(name, ms)| json!({ "name": name, "minutes": json_num(js_round(ms / MINUTE_MS)) }))
            .collect::<Vec<_>>())
    }

    /// Previous days, newest first, for the model. Today is not included.
    pub fn lines(&self, now: f64, max: usize) -> Vec<String> {
        let today_key = day_key(now);
        let yesterday_key = day_key(now - DAY_MS);
        let mut keys: Vec<&String> = self
            .days
            .iter()
            .filter(|(key, d)| key.as_str() < today_key.as_str() && d.active_ms >= LEDGER_MIN_ACTIVE_MS)
            .map(|(key, _)| key)
            .collect();
        keys.sort();
        keys.reverse();
        keys.truncate(max);
        keys.into_iter()
            .filter_map(|key| {
                let d = self.days.get(key)?;
                let mut parts = key.split('-');
                let y: i64 = parts.next()?.parse().ok()?;
                let m: i64 = parts.next()?.parse().ok()?;
                let day: i64 = parts.next()?.parse().ok()?;
                let weekday = weekday_of(y, m, day);
                let label = if key == &yesterday_key {
                    format!("Yesterday ({})", WEEKDAYS[weekday])
                } else {
                    format!(
                        "{} {} {}",
                        WEEKDAYS[weekday],
                        day,
                        MONTHS.get((m - 1) as usize).copied().unwrap_or("undefined")
                    )
                };
                let mut apps: Vec<&(String, f64)> = d.apps.iter().collect();
                apps.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));
                apps.truncate(3);
                let app_names: Vec<&str> = apps.iter().map(|(name, _)| name.as_str()).collect();
                let mostly =
                    if app_names.is_empty() { String::new() } else { format!(" — mostly {}", app_names.join(", ")) };
                Some(format!(
                    "{label}: at the computer {}–{}, about {} of it active{mostly}.",
                    clock(d.first),
                    clock(d.last),
                    human_minutes(d.active_ms)
                ))
            })
            .collect()
    }
}
