// Port of FONIX-GEN1/Fonix/services/memory/service.js.
//
// Memory Core's service - the one face the rest of the app talks to: it wires
// store, search, context, digest, recall agent and the job queue.
// Ported: the pure orchestration rules (month start, mirror folder, remember
// and follow-up validation and messages, evidence pick, forget-by-query
// decision, follow-up close match).
// Not ported: the SQLite-backed service. `MemoryService::init` reports the
// missing driver honestly and every call answers "off".

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

const MIN: i64 = 60 * 1000;
const HOUR: i64 = 60 * MIN;
pub const DAY: i64 = 24 * HOUR;
const MEMORY_MAX_CHARS: usize = 2000;
const SAME_OVERLAP: f64 = 0.6;

/// Character scopes: everything shared plus this character's own.
pub fn scopes_for(character_id: Option<&str>) -> Vec<String> {
    match character_id {
        Some(id) if !id.is_empty() => vec!["user".to_string(), format!("character:{id}")],
        _ => vec!["user".to_string()],
    }
}

// ── Shapes ─────────────────────────────────────────────────────────────────

/// `{ ok:false, enabled:false, reason }` - the JS "memory is off" answer.
pub fn off(reason: &str) -> Value {
    json!({ "ok": false, "enabled": false, "reason": reason })
}

/// First millisecond of the month (UTC).
pub fn month_start(now: i64) -> i64 {
    let days = now.div_euclid(DAY);
    let (y, m, _) = civil_from_days(days);
    days_from_civil(y, m, 1) * DAY
}

/// Where the backup mirror goes: `<mirrorRoot>/<ownerKey>` or nowhere.
pub fn mirror_dir(mirror_root: Option<&Path>, owner_key: &str) -> Option<PathBuf> {
    mirror_root.map(|root| root.join(owner_key))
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

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

// ── Remember ───────────────────────────────────────────────────────────────

pub fn session_key(channel: &str, session_id: &str) -> String {
    format!("{channel}:{session_id}")
}

/// Cleans the text and refuses empty / over-long ones with the JS message.
pub fn validate_remember(text: &str) -> Result<String, Value> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return Err(json!({ "ok": false, "reason": "empty", "message": "Nothing to remember." }));
    }
    if text.chars().count() > MEMORY_MAX_CHARS {
        return Err(json!({
            "ok": false,
            "reason": "too_long",
            "message": format!(
                "Not saved: that is {} characters and one memory holds at most {MEMORY_MAX_CHARS}. Save it as two or more memories, one topic each.",
                text.chars().count()
            ),
        }));
    }
    Ok(text)
}

pub fn session_limit_error() -> Value {
    json!({
        "ok": false,
        "reason": "session_limit",
        "message": "Too many things saved in this conversation already; this one was not saved.",
    })
}

pub fn secret_only_message() -> &'static str {
    "That looks like a password or code, which is never stored."
}

// ── Local folding / tokens (simplified copy of normalize.js) ──────────────

fn fold_simple(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.to_lowercase().chars() {
        let mapped = match c {
            '\u{064a}' | '\u{0649}' | '\u{06d0}' => '\u{06cc}',
            '\u{0643}' => '\u{06a9}',
            '\u{0647}' | '\u{0629}' => '\u{06c1}',
            '\u{0901}' => '\u{0902}',
            _ => c,
        };
        if mapped.is_alphanumeric() {
            out.push(mapped);
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn query_tokens(text: &str) -> Vec<String> {
    fold_simple(text).split(' ').filter(|w| w.chars().count() >= 2).map(str::to_string).collect()
}

/// Word overlap 0..1 against the shorter sentence.
/// shortcut: no stopword list, so common words count more than in the JS.
pub fn word_overlap(a: &str, b: &str) -> f64 {
    let a: std::collections::HashSet<String> = query_tokens(a).into_iter().collect();
    let b: std::collections::HashSet<String> = query_tokens(b).into_iter().collect();
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let hits = a.iter().filter(|w| b.contains(*w)).count();
    let smaller = a.len().min(b.len());
    if smaller < 2 {
        return if a.len() == b.len() && hits == a.len() { 1.0 } else { 0.0 };
    }
    hits as f64 / smaller as f64
}

/// The user's freshest line that this remembered text seems to come from.
pub fn evidence_for(text: &str, recent_user_turns: &[Value]) -> Vec<Value> {
    let want = query_tokens(text);
    if want.is_empty() {
        return Vec::new();
    }
    let mut best: Option<&Value> = None;
    let mut best_hits = 0usize;
    for turn in recent_user_turns {
        let fold = turn.get("fold").and_then(Value::as_str).unwrap_or("");
        let words: std::collections::HashSet<&str> = fold.split(' ').collect();
        let hits = want.iter().filter(|w| words.contains(w.as_str())).count();
        if hits > best_hits {
            best = Some(turn);
            best_hits = hits;
        }
    }
    // At least two words (or half of them): one common word is no evidence.
    let needed = 2.min(want.len());
    let Some(best) = best else { return Vec::new() };
    if best_hits < needed || (best_hits as f64 / want.len() as f64) < 0.34 {
        return Vec::new();
    }
    let text = best.get("text").and_then(Value::as_str).unwrap_or("");
    let quote: String = text.chars().take(300).collect();
    vec![json!({ "turnId": best.get("id").cloned().unwrap_or(Value::Null), "quote": quote })]
}

// ── Follow-ups ────────────────────────────────────────────────────────────

pub fn bad_when_error(when_raw: &str) -> Value {
    let shown: String = when_raw.chars().take(40).collect();
    json!({
        "ok": false,
        "reason": "bad_when",
        "message": format!(
            "Not saved: \"{shown}\" is not a time you can use (unreadable, or already past). Write it as \"+10m\", \"+2h\", \"today 17:00\", \"tomorrow 09:00\", \"fri 15:00\" or \"2026-10-12 10:00\"."
        ),
    })
}

/// A follow-up's due time: None when no time was given, Err(bad_when) when it
/// cannot be understood.
pub fn follow_up_due(when: Option<&str>, now: i64) -> Result<Option<i64>, Value> {
    let raw = when.unwrap_or("").trim();
    if raw.is_empty() {
        return Ok(None);
    }
    match parse_when(raw, now) {
        Some(ts) => Ok(Some(ts)),
        None => Err(bad_when_error(raw)),
    }
}

pub fn follow_up_saved_message(due_ts: Option<i64>, now: i64) -> String {
    match due_ts {
        Some(ts) => format!("Saved. It is due {}.", due_text(ts, now)),
        None => "Saved to follow-ups, with no time set.".to_string(),
    }
}

/// Picks the open promise a "that's done" refers to. Ambiguity closes nothing.
pub fn pick_follow_up_to_close(what: &str, rows: &[Value]) -> Result<Value, Value> {
    let mut scored: Vec<(f64, &Value)> = rows
        .iter()
        .map(|row| {
            let a = word_overlap(what, row.get("what").and_then(Value::as_str).unwrap_or(""));
            let b = word_overlap(what, row.get("what_en").and_then(Value::as_str).unwrap_or(""));
            (a.max(b), row)
        })
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let top = scored.first().copied();
    let second = scored.get(1).copied();
    match top {
        Some((score, row)) if score >= SAME_OVERLAP && second.map(|(s, _)| s < score).unwrap_or(true) => Ok(Value::clone(row)),
        _ => Err(json!({
            "ok": false,
            "reason": "not_found",
            "message": "No clear match among the open follow-ups, so nothing was closed. Ask them which one they mean, or tell them they can close it on the Memory page.",
        })),
    }
}

// ── Forget by query ──────────────────────────────────────────────────────

/// Is the top search hit clear enough to erase? Weak or tied hits erase nothing.
pub fn forget_is_clear(status: &str, top: Option<&Value>, second: Option<&Value>) -> bool {
    let Some(top) = top else { return false };
    let score = |v: Option<&Value>| v.and_then(|x| x.get("score")).and_then(Value::as_f64).unwrap_or(0.0);
    let strong = top.get("strong").and_then(Value::as_bool).unwrap_or(false);
    let coverage = top.get("coverage").and_then(Value::as_f64).unwrap_or(0.0);
    status == "FOUND"
        || (strong
            && coverage >= 0.5
            && second.map(|s| score(Some(top)) >= 1.3 * score(Some(s))).unwrap_or(true))
}

pub fn forget_not_found_message() -> &'static str {
    "No clear match in memory. Ask them which memory they mean, or tell them they can remove it on the Memory page."
}

// ── Time: parse and format (same shapes as timefmt.js) ────────────────────

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn weekday_index(ts: i64) -> usize {
    (ts.div_euclid(DAY) + 4).rem_euclid(7) as usize
}

fn start_of_day(t: i64) -> i64 {
    t.div_euclid(DAY) * DAY
}

fn absolute_date(ts: i64) -> String {
    let (y, m, d) = civil_from_days(ts.div_euclid(DAY));
    format!("{d} {} {y}", MONTHS.get((m - 1).max(0) as usize).copied().unwrap_or("Jan"))
}

fn clock_text(ts: i64) -> String {
    let day = ts.div_euclid(DAY) * DAY;
    let ms = ts - day;
    let hour = (ms / HOUR) % 24;
    let minute = (ms % HOUR) / MIN;
    let hour12 = if hour % 12 == 0 { 12 } else { hour % 12 };
    format!("{hour12}:{minute:02} {}", if hour < 12 { "AM" } else { "PM" })
}

fn due_text(ts: i64, now: i64) -> String {
    let clock = clock_text(ts);
    let diff = ts - now;
    if (0..90 * MIN).contains(&diff) {
        let mins = ((diff as f64 / MIN as f64).round() as i64).max(1);
        return format!("in {mins} {} ({clock})", if mins == 1 { "minute" } else { "minutes" });
    }
    let days = (start_of_day(ts) - start_of_day(now)).div_euclid(DAY);
    if days == 0 {
        return format!("today at {clock}");
    }
    if days == 1 {
        return format!("tomorrow at {clock}");
    }
    const NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    format!("on {} {} at {clock}", NAMES[weekday_index(ts)], absolute_date(ts))
}

fn at(now: i64, days: i64, hour: i64, minute: i64) -> i64 {
    let (y, m, d) = civil_from_days(now.div_euclid(DAY));
    days_from_civil(y, m, d + days) * DAY + hour * HOUR + minute * MIN
}

fn parse_clock(text: &str) -> Option<(i64, i64)> {
    let text = text.trim();
    let mut rest = text;
    let mut ampm: Option<&str> = None;
    for suffix in ["am", "pm"] {
        if let Some(stripped) = rest.strip_suffix(suffix) {
            ampm = Some(suffix);
            rest = stripped.trim_end();
            break;
        }
    }
    let mut parts = rest.split(':');
    let h_text = parts.next()?.trim();
    if h_text.is_empty() || !h_text.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut h: i64 = h_text.parse().ok()?;
    let m_text = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let m: i64 = match m_text {
        Some(t) => {
            let t = t.trim();
            if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            t.parse().ok()?
        }
        None => 0,
    };
    if m_text.is_none() && ampm.is_none() {
        return None;
    }
    if let Some(meridiem) = ampm {
        if !(1..=12).contains(&h) {
            return None;
        }
        h = (h % 12) + if meridiem == "pm" { 12 } else { 0 };
    }
    if h > 23 || m > 59 { None } else { Some((h, m)) }
}

/// Same accepted shapes as timefmt.parseWhen; None when unreadable or past.
pub fn parse_when(value: &str, now: i64) -> Option<i64> {
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    if text.is_empty() {
        return None;
    }
    const MAX_AHEAD: i64 = 5 * 365 * DAY;
    let in_range = |ts: i64| if ts > now && ts <= now + MAX_AHEAD { Some(ts) } else { None };

    if let Some(body) = text.strip_prefix('+').or_else(|| text.strip_prefix("in ")) {
        let body = body.trim_start();
        let split = body.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(body.len());
        let (num, unit) = body.split_at(split);
        let unit_ms = match unit.trim() {
            "m" | "min" | "mins" | "minute" | "minutes" => Some(MIN),
            "h" | "hr" | "hrs" | "hour" | "hours" => Some(HOUR),
            "d" | "day" | "days" => Some(DAY),
            _ => None,
        };
        if let (Ok(n), Some(unit_ms)) = (num.parse::<f64>(), unit_ms) {
            if n.is_finite() && n >= 0.0 {
                return in_range(now + (n * unit_ms as f64).round() as i64);
            }
        }
        return None;
    }

    if let Some((h, m)) = parse_clock(&text) {
        let today = at(now, 0, h, m);
        return in_range(if today > now { today } else { at(now, 1, h, m) });
    }

    let first = text.split(' ').next().unwrap_or("");
    const NAMES: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
    let prefix = ["today", "tomorrow"].iter().find(|p| first.starts_with(*p)).copied().or_else(|| {
        NAMES.iter().find(|p| first.starts_with(*p)).copied()
    });
    if let Some(prefix) = prefix {
        let rest = text[first.len()..].trim();
        let rest = rest.strip_prefix("at ").unwrap_or(rest).trim();
        let (h, m) = if rest.is_empty() { (9, 0) } else { parse_clock(rest)? };
        if prefix == "today" {
            let target = at(now, 0, h, m);
            return in_range(if rest.is_empty() { target.max(now + HOUR) } else { target });
        }
        if prefix == "tomorrow" {
            return in_range(at(now, 1, h, m));
        }
        let index = NAMES.iter().position(|d| *d == prefix)? as i64;
        let ahead = (index - weekday_index(now) as i64 + 7) % 7;
        let target = at(now, ahead, h, m);
        return in_range(if target > now { target } else { at(now, ahead + 7, h, m) });
    }

    let mut date_part = text.as_str();
    let mut clock_part = None;
    if let Some(pos) = text.find(&['t', ' '][..]) {
        date_part = &text[..pos];
        clock_part = Some(text[pos + 1..].trim());
    }
    let mut pieces = date_part.split('-');
    let (Some(y), Some(mo), Some(d), None) = (pieces.next(), pieces.next(), pieces.next(), pieces.next()) else {
        return None;
    };
    if y.len() != 4 || mo.len() != 2 || d.len() != 2 {
        return None;
    }
    let (Ok(y), Ok(mo), Ok(d)) = (y.parse::<i64>(), mo.parse::<i64>(), d.parse::<i64>()) else {
        return None;
    };
    let (h, m) = match clock_part {
        Some(c) => {
            let c = c.trim().strip_prefix("at ").unwrap_or(c.trim());
            parse_clock(c)?
        }
        None => (9, 0),
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    in_range(days_from_civil(y, mo, d) * DAY + h * HOUR + m * MIN)
}

// ── The service ─────────────────────────────────────────────────────────

pub const MAINTENANCE_EVERY_MS: i64 = 6 * HOUR;

/// The service shell. It keeps the JS answers while the database-backed core
/// is unavailable.
pub struct MemoryService {
    pub root_dir: Option<PathBuf>,
    pub owner_key: String,
    pub mirror_root: Option<PathBuf>,
    pub enabled: bool,
    pub ready: bool,
    pub reason: String,
    pub busy: bool,
}

impl MemoryService {
    pub fn new(root_dir: Option<PathBuf>, owner_key: &str, mirror_root: Option<PathBuf>, enabled: bool) -> Self {
        Self {
            root_dir,
            owner_key: owner_key.to_string(),
            mirror_root,
            enabled,
            ready: false,
            reason: "not_started".to_string(),
            busy: false,
        }
    }

    /// Honest: there is no SQLite driver, so memory stays off. Never panics.
    pub fn init(&mut self) -> Value {
        if self.ready {
            return json!({ "ok": true });
        }
        if !self.enabled {
            self.reason = "disabled".to_string();
            return off("disabled");
        }
        if let Some(root) = &self.root_dir {
            if root.join("DISABLED").exists() {
                self.reason = "disabled".to_string();
                return off("disabled");
            }
        }
        self.reason = "driver".to_string();
        off("driver")
    }

    pub fn ensure(&self) -> bool {
        false
    }

    pub fn status(&self) -> Value {
        if !self.ensure() {
            return json!({ "ok": true, "enabled": false, "ready": false, "reason": &self.reason });
        }
        off("driver")
    }

    pub fn shutdown(&mut self) {
        self.ready = false;
        self.reason = "stopped".to_string();
    }

    pub fn base_dir(&self) -> Option<PathBuf> {
        let key = if self.owner_key.is_empty() { "_none" } else { self.owner_key.as_str() };
        self.root_dir.as_ref().map(|root| root.join(key))
    }

    pub fn mirror_dir(&self) -> Option<PathBuf> {
        mirror_dir(self.mirror_root.as_deref(), &self.owner_key)
    }

    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
    }

    /// Not ported: no store to write to.
    pub fn remember(&self, _input: &Value) -> Value {
        let mut answer = off("driver");
        answer["message"] = json!("Memory is off.");
        answer
    }

    /// Not ported: no store to write to.
    pub fn follow_up(&self, _input: &Value) -> Value {
        let mut answer = off("driver");
        answer["message"] = json!("Memory is off.");
        answer
    }

    /// Not ported: no search index.
    pub fn recall(&self, _input: &Value) -> Value {
        json!({ "ok": false, "enabled": false, "status": "NONE", "items": [], "text": "" })
    }

    /// Not ported: backups need a live database.
    pub fn backup(&self) -> Value {
        off("driver")
    }
}
