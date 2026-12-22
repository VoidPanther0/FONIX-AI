// Port of FONIX-GEN1/Fonix/services/memory/service.js.
//
// Memory Core's service - the one face the rest of the app talks to: it opens
// the SQLite file and wires store, search and context. The pure orchestration
// rules (month start, mirror folder, remember and follow-up validation and
// messages, evidence pick, forget-by-query decision, follow-up close match)
// are ported, and the SQLite-backed calls go through store.rs.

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

use std::collections::HashMap;

use super::context::{format_recall, MemoryContext, StateCardInput};
use super::db::{self, OpenedMemoryDb};
use super::search::MemorySearch;
use super::store::{self, parse_json, MemoryStore};

fn now_ms() -> i64 {
    store::now_ms()
}

/// The service: opens the database once and answers every memory call.
pub struct MemoryService {
    pub root_dir: Option<PathBuf>,
    pub owner_key: String,
    pub mirror_root: Option<PathBuf>,
    pub enabled: bool,
    pub ready: bool,
    pub reason: String,
    pub busy: bool,
    pub store: Option<MemoryStore>,
    pub search: MemorySearch,
    db_file: Option<PathBuf>,
    remember_count: HashMap<String, usize>,
    follow_up_count: HashMap<String, usize>,
    ask_count: HashMap<String, usize>,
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
            store: None,
            search: MemorySearch::new(),
            db_file: None,
            remember_count: HashMap::new(),
            follow_up_count: HashMap::new(),
            ask_count: HashMap::new(),
        }
    }

    /// Opens the file. Never panics; a failure is a clean "off" answer.
    pub fn init(&mut self) -> Value {
        if self.ready {
            return json!({ "ok": true });
        }
        if !self.enabled {
            self.reason = "disabled".to_string();
            return off("disabled");
        }
        let Some(base) = self.base_dir() else {
            self.reason = "not_started".to_string();
            return off("not_started");
        };
        let marker_root = self.root_dir.clone().unwrap_or_else(|| base.clone());
        if marker_root.join("DISABLED").exists() {
            self.reason = "disabled".to_string();
            return off("disabled");
        }
        match db::open_memory_db(&base, now_ms()) {
            Ok(opened) => {
                let OpenedMemoryDb { db, file, migrated: _, pre_migration_backup: _ } = opened;
                if !db.quick_check() {
                    // Writing to a broken file makes it worse. Backups exist.
                    db.close();
                    self.reason = "corrupt".to_string();
                    return off("corrupt");
                }
                self.db_file = Some(file);
                self.store = Some(MemoryStore::new(db));
                self.ready = true;
                self.reason = String::new();
                json!({ "ok": true })
            }
            Err(_error) => {
                self.reason = "open_failed".to_string();
                off("open_failed")
            }
        }
    }

    pub fn ensure(&self) -> bool {
        self.ready
    }

    /// First use: open the file if it is not open yet.
    pub fn ensure_mut(&mut self) -> bool {
        if self.ready {
            return true;
        }
        self.init().get("ok").and_then(Value::as_bool).unwrap_or(false)
    }

    pub fn status(&self) -> Value {
        if !self.ensure() {
            return json!({ "ok": true, "enabled": false, "ready": false, "reason": &self.reason });
        }
        let Some(store) = self.store.as_ref() else {
            return json!({ "ok": true, "enabled": false, "ready": false, "reason": &self.reason });
        };
        let base = self.base_dir().unwrap_or_default();
        let backups = db::list_backups(&base);
        json!({
            "ok": true,
            "enabled": true,
            "ready": true,
            "paused": store.is_paused(),
            "stats": store.stats(),
            "pinned": store.pinned_usage().to_json(),
            "digest": {
                "enabled": store.get_meta("digest_enabled", Some("1")).as_deref() == Some("1"),
                "hasModel": false,
                "spentThisMonthUsd": 0.0,
                "monthlyCapUsd": store.get_meta("digest_cap_usd", Some("1")).and_then(|v| v.parse::<f64>().ok()).unwrap_or(1.0),
                "queue": { "queued": 0, "running": 0, "done": 0, "dead": 0 },
                "lastError": store.get_meta("digest_last_error", Some("")),
            },
            "backup": {
                "count": backups.len(),
                "lastAt": backups.first().map(|b| b.at),
                "lastCheckOk": store.get_meta("last_backup_check_ok", Some("")),
                "mirrorDir": self.mirror_dir(),
            },
            "folder": db::memory_dir(&base).to_string_lossy(),
        })
    }

    pub fn shutdown(&mut self) {
        self.ready = false;
        self.reason = "stopped".to_string();
        if let Some(store) = self.store.take() {
            store.db.close();
        }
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

    fn store(&self) -> Option<&MemoryStore> {
        self.store.as_ref()
    }

    // ── writing: conversation ─────────────────────────────────────────────

    pub fn append_turns(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        self.store().map(|s| s.append_turns(input)).unwrap_or_else(|| off(&self.reason))
    }

    pub fn session_ended(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        let channel = input.get("channel").and_then(Value::as_str).unwrap_or("");
        let session_id = input.get("sessionId").and_then(Value::as_str).unwrap_or("");
        let Some(store) = self.store() else { return off(&self.reason) };
        let key = store.end_session(channel, session_id);
        self.remember_count.remove(&key);
        self.follow_up_count.remove(&key);
        self.ask_count.remove(&key);
        json!({ "ok": true, "sessionKey": key })
    }

    // ── writing: "remember this" ──────────────────────────────────────────

    /// The user's freshest line that this remembered text seems to come from.
    fn evidence_for(&self, text: &str, key: &str) -> Vec<Value> {
        let Some(store) = self.store() else { return Vec::new() };
        let want: Vec<String> = super::normalize::query_tokens(text).into_iter().map(|t| t.fold).collect();
        if want.is_empty() {
            return Vec::new();
        }
        let mask = super::config::turn_flags::AUTOMATED | super::config::turn_flags::RECALLED;
        let recent = store::query(
            store.conn(),
            "select id, text, fold from turns where session_id = ? and speaker = 'user' and (flags & ?) = 0 order by id desc limit 8",
            &[json!(key), json!(mask)],
        )
        .unwrap_or_default();
        let mut best: Option<Value> = None;
        let mut best_hits = 0usize;
        for turn in recent {
            let fold = turn.get("fold").and_then(Value::as_str).unwrap_or("");
            let words: std::collections::HashSet<&str> = fold.split(' ').collect();
            let hits = want.iter().filter(|w| words.contains(w.as_str())).count();
            if hits > best_hits {
                best = Some(turn);
                best_hits = hits;
            }
        }
        let needed = 2.min(want.len());
        let Some(best) = best else { return Vec::new() };
        if best_hits < needed || (best_hits as f64 / want.len() as f64) < 0.34 {
            return Vec::new();
        }
        let text = best.get("text").and_then(Value::as_str).unwrap_or("");
        let quote: String = text.chars().take(300).collect();
        vec![json!({ "turnId": best.get("id").cloned().unwrap_or(Value::Null), "quote": quote })]
    }

    pub fn remember(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            let mut answer = off(&self.reason);
            answer["message"] = json!("Memory is off.");
            return answer;
        }
        if self.store().map(|s| s.is_paused()).unwrap_or(false) {
            return json!({ "ok": false, "reason": "paused", "message": "Memory is paused, so this was not saved." });
        }
        let text = input.get("text").and_then(Value::as_str).unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return json!({ "ok": false, "reason": "empty", "message": "Nothing to remember." });
        }
        let source = input.get("source").and_then(Value::as_str).unwrap_or("voice");
        let key = match (input.get("channel").and_then(Value::as_str), input.get("sessionId").and_then(Value::as_str)) {
            (Some(channel), Some(session)) if !channel.is_empty() && !session.is_empty() => Some(session_key(channel, session)),
            _ => None,
        };
        if source != "user" {
            if let Some(key) = &key {
                let used = *self.remember_count.get(key).unwrap_or(&0);
                if used >= super::config::limits::REMEMBER_PER_SESSION {
                    return session_limit_error();
                }
                self.remember_count.insert(key.clone(), used + 1);
            }
        }

        let evidence = key.as_deref().map(|k| self.evidence_for(&text, k)).unwrap_or_default();
        let origin = if source == "user" {
            "manual"
        } else if !evidence.is_empty() {
            "stated"
        } else {
            "assistant_tool"
        };
        let about = input.get("about").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let triggers: Vec<Value> = input
            .get("triggers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| if input.get("pin").and_then(Value::as_bool).unwrap_or(false) && !about.is_empty() { vec![json!(about)] } else { Vec::new() });
        let mut base = json!({
            "type": input.get("type").cloned().unwrap_or(Value::Null),
            "text": text,
            "origin": origin,
            "scope": input.get("scope").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("user"),
            "sensitivity": input.get("sensitivity").cloned().unwrap_or(Value::Null),
            "status": "active",
            "triggers": triggers,
            "evidence": evidence,
            "entities": if about.is_empty() { json!([]) } else { json!([{ "name": about, "type": "person" }]) },
            "sourceSession": key,
            "createdBy": source,
            "actor": source,
            "userRequested": true,
            "cause": "remember",
        });
        let pin = input.get("pin").and_then(Value::as_bool).unwrap_or(false);
        base["pinned"] = json!(pin);
        let Some(store) = self.store() else {
            let mut answer = off(&self.reason);
            answer["message"] = json!("Memory is off.");
            return answer;
        };
        let mut made = store.add_memory(&base);
        let mut pin_full = false;
        if !made.get("ok").and_then(Value::as_bool).unwrap_or(false)
            && made.get("reason").and_then(Value::as_str).unwrap_or("").starts_with("pin_limit")
        {
            pin_full = true;
            base["pinned"] = json!(false);
            made = store.add_memory(&base);
        }
        if !made.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            let reason = made.get("reason").and_then(Value::as_str).unwrap_or("error");
            let why = match reason {
                "secret_only" => secret_only_message().to_string(),
                "too_long" => format!(
                    "Not saved: that is {} characters and one memory holds at most {}. Save it as two or more memories, one topic each.",
                    text.chars().count(),
                    super::config::limits::MEMORY_MAX_CHARS
                ),
                _ => "It could not be saved.".to_string(),
            };
            return json!({ "ok": false, "reason": reason, "message": why });
        }
        let id = made.get("id").and_then(Value::as_i64).unwrap_or(0);
        let m = store.get_memory(id);
        json!({
            "ok": true,
            "id": id,
            "uid": m.as_ref().and_then(|m| m.get("uid")).cloned().unwrap_or(Value::Null),
            "pinned": m.as_ref().map(|m| m.get("pinned").and_then(Value::as_i64).unwrap_or(0) != 0).unwrap_or(false),
            "duplicate": made.get("duplicateOf").is_some(),
            "message": if pin_full {
                "Saved, but the always-remember list is full, so it is saved as a normal memory. They can free a slot on the Memory page."
            } else if made.get("duplicateOf").is_some() {
                "Already remembered; noted again."
            } else {
                "Saved to memory."
            },
        })
    }

    /// "Forget that." Finds the clearest match and retracts it.
    pub fn forget_by_query(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            let mut answer = off(&self.reason);
            answer["message"] = json!("Memory is off.");
            return answer;
        }
        if self.store().map(|s| s.is_paused()).unwrap_or(false) {
            return json!({ "ok": false, "reason": "paused", "message": "Memory is paused, so nothing was changed." });
        }
        let mind = input.get("mind").and_then(Value::as_str).unwrap_or("voice");
        let mut search_input = input.clone();
        search_input["mind"] = json!(mind);
        search_input["kinds"] = json!(["memory"]);
        search_input["k"] = json!(3);
        search_input["purpose"] = json!("answer");
        let found = {
            let Some(store) = self.store() else { return off(&self.reason) };
            self.search.recall(store, &search_input)
        };
        let status = found.get("status").and_then(Value::as_str).unwrap_or("NONE");
        let items = found.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
        let top = items.first();
        let second = items.get(1);
        if !forget_is_clear(status, top, second) {
            return json!({ "ok": false, "reason": "not_found", "message": forget_not_found_message() });
        }
        let Some(top) = top else { return json!({ "ok": false, "reason": "not_found", "message": forget_not_found_message() }) };
        let id = top.get("id").and_then(Value::as_i64).unwrap_or(0);
        let text = top.get("text").and_then(Value::as_str).unwrap_or("").to_string();
        let Some(store) = self.store() else { return off(&self.reason) };
        let res = store.forget_memory(id, false, mind, "forget_by_query");
        let ok = res.get("ok").and_then(Value::as_bool).unwrap_or(false);
        json!({
            "ok": ok,
            "id": id,
            "forgotten": text,
            "message": if ok { format!("Forgotten: \"{text}\". It will not come back.") } else { "Could not forget it.".to_string() },
        })
    }

    // ── writing: promises ─────────────────────────────────────────────────

    pub fn follow_up(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            let mut answer = off(&self.reason);
            answer["message"] = json!("Memory is off.");
            return answer;
        }
        if self.store().map(|s| s.is_paused()).unwrap_or(false) {
            return json!({ "ok": false, "reason": "paused", "message": "Memory is paused, so nothing was saved or changed." });
        }
        let what = input.get("what").and_then(Value::as_str).unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
        if what.is_empty() {
            return json!({ "ok": false, "reason": "empty", "message": "Nothing to follow up on." });
        }
        let source = input.get("source").and_then(Value::as_str).unwrap_or("voice");
        let now = now_ms();
        if input.get("done").and_then(Value::as_bool).unwrap_or(false) {
            return self.close_follow_up(&what, source);
        }
        let when_raw = input.get("when").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let due_ts = if when_raw.is_empty() { None } else { parse_when(&when_raw, now) };
        if !when_raw.is_empty() && due_ts.is_none() {
            return bad_when_error(&when_raw);
        }
        let key = match (input.get("channel").and_then(Value::as_str), input.get("sessionId").and_then(Value::as_str)) {
            (Some(channel), Some(session)) if !channel.is_empty() && !session.is_empty() => Some(session_key(channel, session)),
            _ => None,
        };
        if let Some(key) = &key {
            let used = *self.follow_up_count.get(key).unwrap_or(&0);
            if used >= super::config::limits::FOLLOW_UPS_PER_SESSION {
                return json!({ "ok": false, "reason": "session_limit", "message": "Too many follow-ups were saved in this conversation already; this one was not saved." });
            }
            self.follow_up_count.insert(key.clone(), used + 1);
        }
        let evidence = key.as_deref().map(|k| self.evidence_for(&what, k)).unwrap_or_default();
        let first = evidence.first();
        let Some(store) = self.store() else {
            let mut answer = off(&self.reason);
            answer["message"] = json!("Memory is off.");
            return answer;
        };
        let made = store.add_intention(&json!({
            "what": what,
            "cueType": "time",
            "dueTs": due_ts,
            "expiryTs": due_ts.map(|d| d + super::config::intentions::EXPIRY_AFTER_DUE_MS).unwrap_or(now + super::config::intentions::EXPIRY_UNDATED_MS),
            "sourceTurn": first.and_then(|e| e.get("turnId")).cloned().unwrap_or(Value::Null),
            "sourceSession": key,
            "quote": first.and_then(|e| e.get("quote")).cloned().unwrap_or(json!("")),
            "createdBy": source,
            "characterId": input.get("characterId").cloned().unwrap_or(Value::Null),
            "actor": source,
            "cause": "follow_up",
        }));
        if !made.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            return json!({ "ok": false, "reason": made.get("reason").cloned().unwrap_or(json!("error")), "message": "It could not be saved." });
        }
        if made.get("duplicateOf").is_some() {
            return json!({ "ok": true, "id": made.get("id"), "duplicate": true, "dueTs": due_ts, "message": "Already on the follow-up list; nothing new was added." });
        }
        json!({
            "ok": true,
            "id": made.get("id").cloned().unwrap_or(Value::Null),
            "dueTs": due_ts,
            "message": follow_up_saved_message(due_ts, now),
        })
    }

    fn close_follow_up(&mut self, what: &str, actor: &str) -> Value {
        let Some(store) = self.store() else { return off(&self.reason) };
        let rows = store.list_intentions(&json!({ "status": "open", "limit": 200 }));
        match pick_follow_up_to_close(what, &rows) {
            Ok(row) => {
                let id = row.get("id").and_then(Value::as_i64).unwrap_or(0);
                let res = store.resolve_intention(id, "done", actor, "follow_up");
                let ok = res.get("ok").and_then(Value::as_bool).unwrap_or(false);
                json!({
                    "ok": ok,
                    "id": id,
                    "closed": row.get("what").cloned().unwrap_or(Value::Null),
                    "message": if ok { format!("Closed: \"{}\". You will not bring it up again.", row.get("what").and_then(Value::as_str).unwrap_or("")) } else { "Could not close it.".to_string() },
                })
            }
            Err(message) => message,
        }
    }

    // ── reading ───────────────────────────────────────────────────────────

    pub fn recall(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            return json!({ "ok": false, "enabled": false, "status": "NONE", "items": [], "text": "" });
        }
        let mind = input.get("mind").and_then(Value::as_str).filter(|m| super::config::MINDS.contains(m)).unwrap_or("voice");
        let mut search_input = input.clone();
        search_input["mind"] = json!(mind);
        let result = {
            let Some(store) = self.store() else {
                return json!({ "ok": false, "enabled": false, "status": "NONE", "items": [], "text": "" });
            };
            self.search.recall(store, &search_input)
        };
        let ids: Vec<i64> = result
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|i| i.get("kind").and_then(Value::as_str) == Some("memory"))
                    .filter_map(|i| i.get("id").and_then(Value::as_i64))
                    .collect()
            })
            .unwrap_or_default();
        if !ids.is_empty() {
            if let Some(store) = self.store() {
                store.mark_used(&ids, mind, false);
            }
        }
        let text = format_recall(&result, mind, input.get("forPrompt").and_then(Value::as_bool).unwrap_or(false));
        json!({
            "ok": true,
            "status": result.get("status").cloned().unwrap_or(json!("NONE")),
            "items": result.get("items").cloned().unwrap_or(json!([])),
            "text": text,
            "tookMs": result.get("tookMs").cloned().unwrap_or(json!(0)),
        })
    }

    pub fn recall_pack(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        if input.get("question").and_then(Value::as_str).unwrap_or("").trim().is_empty() {
            return json!({ "ok": false, "reason": "empty" });
        }
        // shortcut: the recall agent's prompt packing is not wired to SQLite
        // yet; the literal search below is the on-PC fallback.
        let recall = self.recall(&json!({ "query": input.get("question"), "queryEn": input.get("keywords"), "mind": "voice", "characterId": input.get("characterId") }));
        json!({ "ok": true, "agent": false, "reason": if recall.get("status").and_then(Value::as_str) == Some("NONE") { "empty_memory" } else { "no_llm" }, "stats": recall })
    }

    pub fn recall_finish(&mut self, _input: &Value) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        json!({ "ok": false, "reason": "no_pending" })
    }

    pub fn recall_usage(&mut self, _input: &Value) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        json!({ "ok": true, "paused": self.store().map(|s| s.is_paused()).unwrap_or(false), "asks": 0, "pending": 0 })
    }

    pub fn context_block(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            return json!({ "ok": false, "enabled": false, "text": "" });
        }
        let mind = input.get("mind").and_then(Value::as_str).filter(|m| super::config::MINDS.contains(m)).unwrap_or("voice").to_string();
        let exclude = match (input.get("channel").and_then(Value::as_str), input.get("sessionId").and_then(Value::as_str)) {
            (Some(channel), Some(session)) if !channel.is_empty() && !session.is_empty() => Some(session_key(channel, session)),
            _ => None,
        };
        let Some(store) = self.store() else { return json!({ "ok": false, "enabled": false, "text": "" }) };
        let card = MemoryContext::new(store).state_card(&StateCardInput {
            mind,
            character_id: input.get("characterId").and_then(Value::as_str).map(str::to_string),
            now: Some(now_ms()),
            exclude_session: exclude,
            with_rules: input.get("withRules").and_then(Value::as_bool),
            profile: input.get("profile").and_then(Value::as_bool),
        });
        let mut answer = json!({ "ok": true });
        if let (Value::Object(a), Value::Object(c)) = (&mut answer, card) {
            a.extend(c);
        }
        answer
    }

    pub fn due_intentions(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            return json!({ "ok": false, "enabled": false, "text": "", "items": [] });
        }
        let Some(store) = self.store() else { return json!({ "ok": false, "enabled": false, "text": "", "items": [] }) };
        if store.is_paused() {
            return json!({ "ok": true, "text": "", "items": [] });
        }
        let character_id = input.get("characterId").and_then(Value::as_str);
        let ahead = input.get("aheadMs").and_then(Value::as_i64).unwrap_or(0);
        let block = MemoryContext::new(store).due_block(character_id, Some(now_ms()), ahead);
        let ids: Vec<i64> = block.get("ids").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
        if input.get("surface").and_then(Value::as_bool).unwrap_or(false) {
            for id in &ids {
                store.mark_intention_surfaced(*id);
            }
        }
        let items: Vec<Value> = ids.iter().filter_map(|id| store.get_intention(*id)).collect();
        json!({ "ok": true, "text": block.get("text").cloned().unwrap_or(json!("")), "items": items })
    }

    // ── Memory page (UI) ──────────────────────────────────────────────────

    pub fn list_memories(&mut self, filter: &Value) -> Value {
        if !self.ensure_mut() {
            let mut answer = off(&self.reason);
            answer["items"] = json!([]);
            return answer;
        }
        let rows: Vec<Value> = self
            .store()
            .map(|s| s.list_memories(filter))
            .unwrap_or_default()
            .into_iter()
            .map(|mut m| {
                let triggers = parse_json(m.get("triggers").and_then(Value::as_str).unwrap_or("[]"), json!([]));
                m["triggers"] = triggers;
                m
            })
            .collect();
        json!({ "ok": true, "items": rows })
    }

    pub fn memory_detail(&mut self, id: i64) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        let Some(store) = self.store() else { return off(&self.reason) };
        let Some(mut memory) = store.get_memory(id) else { return json!({ "ok": false, "reason": "not_found" }) };
        memory["triggers"] = parse_json(memory.get("triggers").and_then(Value::as_str).unwrap_or("[]"), json!([]));
        json!({
            "ok": true,
            "memory": memory,
            "evidence": store.get_evidence(id),
            "history": store.list_audit(Some("memory"), Some(id), 30),
        })
    }

    pub fn update_memory(&mut self, id: i64, patch: &Value) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        self.store().map(|s| s.update_memory(id, patch, "user")).unwrap_or_else(|| off(&self.reason))
    }

    pub fn set_pinned(&mut self, id: i64, pinned: bool) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        self.store().map(|s| s.set_pinned(id, pinned, "user")).unwrap_or_else(|| off(&self.reason))
    }

    pub fn forget_memory(&mut self, id: i64, hard: bool) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        self.store().map(|s| s.forget_memory(id, hard, "user", "memory_page")).unwrap_or_else(|| off(&self.reason))
    }

    pub fn list_intentions(&mut self, filter: &Value) -> Value {
        if !self.ensure_mut() {
            let mut answer = off(&self.reason);
            answer["items"] = json!([]);
            return answer;
        }
        json!({ "ok": true, "items": self.store().map(|s| s.list_intentions(filter)).unwrap_or_default() })
    }

    pub fn add_intention(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        let mut data = input.clone();
        if data.get("createdBy").is_none() {
            data["createdBy"] = json!("user");
        }
        data["actor"] = json!("user");
        self.store().map(|s| s.add_intention(&data)).unwrap_or_else(|| off(&self.reason))
    }

    pub fn resolve_intention(&mut self, id: i64, status: &str) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        self.store().map(|s| s.resolve_intention(id, status, "user", "")).unwrap_or_else(|| off(&self.reason))
    }

    pub fn list_sessions(&mut self, filter: &Value) -> Value {
        if !self.ensure_mut() {
            let mut answer = off(&self.reason);
            answer["items"] = json!([]);
            return answer;
        }
        json!({ "ok": true, "items": self.store().map(|s| s.list_sessions(filter)).unwrap_or_default() })
    }

    pub fn session_turns(&mut self, key: &str, opts: &Value) -> Value {
        if !self.ensure_mut() {
            let mut answer = off(&self.reason);
            answer["items"] = json!([]);
            return answer;
        }
        let Some(store) = self.store() else { return off(&self.reason) };
        let limit = opts.get("limit").and_then(Value::as_u64).unwrap_or(500).min(2000) as usize;
        json!({
            "ok": true,
            "session": store.get_session(key),
            "items": store.get_turns(key, 0, limit),
            "episodes": store::query(store.conn(), "select * from episodes where session_id = ? order by start_ts", &[json!(key)]).unwrap_or_default(),
        })
    }

    pub fn set_paused(&mut self, paused: bool) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        if let Some(store) = self.store() {
            store.set_paused(paused, "user");
        }
        json!({ "ok": true, "paused": paused })
    }

    pub fn set_digest_enabled(&mut self, enabled: bool) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        if let Some(store) = self.store() {
            store.set_meta("digest_enabled", if enabled { "1" } else { "0" });
        }
        json!({ "ok": true })
    }

    // ── character side record ────────────────────────────────────────────

    pub fn character_event(&mut self, input: &Value) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        self.store().map(|s| s.add_character_event(input)).unwrap_or_else(|| off(&self.reason))
    }

    pub fn character_events(&mut self, filter: &Value) -> Value {
        if !self.ensure_mut() {
            let mut answer = off(&self.reason);
            answer["items"] = json!([]);
            return answer;
        }
        json!({ "ok": true, "items": self.store().map(|s| s.list_character_events(filter)).unwrap_or_default() })
    }

    // ── export and backup ────────────────────────────────────────────────

    pub fn export_to(&mut self, file: &Path) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        let Some(store) = self.store() else { return off(&self.reason) };
        let data = store.export_all(now_ms());
        match std::fs::write(file, serde_json::to_string_pretty(&data).unwrap_or_default()) {
            Ok(()) => {
                store.audit("user", "export", "store", None, None, None, None);
                json!({ "ok": true, "file": file.to_string_lossy() })
            }
            Err(err) => json!({ "ok": false, "reason": err.to_string() }),
        }
    }

    pub fn backup(&mut self) -> Value {
        if !self.ensure_mut() {
            return off(&self.reason);
        }
        let (Some(base), Some(store)) = (self.base_dir(), self.store()) else { return off(&self.reason) };
        let now = now_ms();
        match db::backup_now(&store.db, &base, now, self.mirror_dir().as_deref()) {
            Ok(made) => {
                store.set_meta("last_backup_at", &now.to_string());
                let mut answer = made;
                answer["ok"] = json!(true);
                answer
            }
            Err(reason) => json!({ "ok": false, "reason": reason }),
        }
    }
}
