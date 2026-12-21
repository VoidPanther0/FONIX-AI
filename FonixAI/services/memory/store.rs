// Port of FONIX-GEN1/Fonix/services/memory/store.js.
//
// Memory Core's store - the one door for reads and writes. Ported here are the
// pure pieces every write depends on: session keys, scopes, JSON fields, word
// overlap, trigger normalization, pin room, short-id lookup and the redaction
// of a quote inside a turn.
// Not ported: the SQLite-backed MemoryStore (better-sqlite3 is an Electron
// native addon; this build has no SQLite driver), which reports itself as
// unavailable instead of pretending.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

const PINNED_MAX: usize = 20;
const PINNED_MAX_CHARS: usize = 1400;
const TRIGGER_WORDS_PER_MEMORY: usize = 8;

// ── Basic helpers ──────────────────────────────────────────────────────────

pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        text.chars().take(max).collect()
    } else {
        text.to_string()
    }
}

pub fn clean(text: Option<&str>) -> String {
    text.unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn parse_json(raw: &str, fallback: Value) -> Value {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Null) | Err(_) => fallback,
        Ok(value) => value,
    }
}

pub fn session_key(channel: &str, session_id: &str) -> String {
    format!("{channel}:{session_id}")
}

/// Every shared scope plus this character's own.
pub fn scopes_for(character_id: Option<&str>) -> Vec<String> {
    match character_id {
        Some(id) if !id.is_empty() => vec!["user".to_string(), format!("character:{id}")],
        _ => vec!["user".to_string()],
    }
}

// ── Local folding / tokenizing ─────────────────────────────────────────────
// shortcut: simplified copies of normalize.js (no syllable rules, no stopword
// list). Good enough for overlap and triggers; upgrade by sharing normalize.rs.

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

fn query_words(text: &str) -> Vec<String> {
    fold_simple(text).split(' ').filter(|w| w.chars().count() >= 2).map(str::to_string).collect()
}

/// Word overlap 0..1 against the shorter sentence.
pub fn word_overlap(a: &str, b: &str) -> f64 {
    let a: HashSet<String> = query_words(a).into_iter().collect();
    let b: HashSet<String> = query_words(b).into_iter().collect();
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

// ── Uids ──────────────────────────────────────────────────────────────────
// shortcut: crypto.randomBytes is not available in std; a time-seeded mixer
// with a process counter gives unique ids, not unguessable ones. Upgrade if
// uids must be unpredictable.

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e3779b97f4a7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

pub fn uid(prefix: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let value = mix(now ^ mix(n.wrapping_add(0x51_7c_c1_b7_27_22_0a_95)));
    format!("{prefix}_{value:016x}")
}

// ── Triggers / pin room ──────────────────────────────────────────────────

/// Folded, unique, at least two letters, at most the per-memory cap.
pub fn norm_triggers(list: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let Some(text) = item.as_str() else { continue };
        let folded = fold_simple(&clean(Some(text)));
        if folded.is_empty() || folded.chars().count() < 2 || out.contains(&folded) {
            continue;
        }
        out.push(folded);
        if out.len() >= TRIGGER_WORDS_PER_MEMORY {
            break;
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinUsage {
    pub count: usize,
    pub chars: usize,
    pub max: usize,
    pub max_chars: usize,
}

impl PinUsage {
    pub fn to_json(&self) -> Value {
        json!({ "count": self.count, "chars": self.chars, "max": self.max, "maxChars": self.max_chars })
    }
}

/// `None` when there is room, else the reason (`pin_limit_count:N`).
pub fn pin_room(usage: &PinUsage, extra_chars: usize) -> Option<String> {
    if usage.count + 1 > usage.max {
        return Some(format!("pin_limit_count:{}", usage.max));
    }
    if usage.chars + extra_chars > usage.max_chars {
        return Some(format!("pin_limit_chars:{}", usage.max_chars));
    }
    None
}

pub fn pinned_limits() -> PinUsage {
    PinUsage { count: 0, chars: 0, max: PINNED_MAX, max_chars: PINNED_MAX_CHARS }
}

// ── Short ids ────────────────────────────────────────────────────────────

/// The model writes only the first letters of a uid. Exactly one match wins.
pub fn find_by_short_id<'a>(rows: &'a [Value], short: &str, prefix: &str) -> Option<&'a Value> {
    let s: String = clean(Some(short)).chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    if s.chars().count() < 6 {
        return None;
    }
    let prefix_mark = format!("{prefix}_");
    let like = if s.starts_with(prefix_mark.as_str()) { s } else { format!("{prefix}_{s}") };
    let matches: Vec<&Value> = rows
        .iter()
        .filter(|row| row.get("uid").and_then(Value::as_str).map(|uid| uid.starts_with(like.as_str())).unwrap_or(false))
        .take(2)
        .collect();
    if matches.len() == 1 { Some(matches[0]) } else { None }
}

// ── Redaction ────────────────────────────────────────────────────────────

/// Replaces a quote inside a turn's text; a quote that no longer matches
/// exactly removes the whole turn (the user asked to erase it).
pub fn redact_quote_in_turn(turn_text: &str, quote: &str) -> String {
    const MARK: &str = "[removed by user]";
    let lower_text = turn_text.to_lowercase();
    let lower_quote = quote.to_lowercase();
    match lower_text.find(lower_quote.as_str()) {
        Some(_) if !quote.is_empty() => {
            // Byte offsets from the lowercase copy are not safe when lowercasing
            // changes length; find in the original with a char-safe scan instead.
            let mut byte_at = 0usize;
            let mut matched = true;
            for (i, _) in turn_text.char_indices() {
                let tail = &turn_text[i..];
                let tail_lower: String = tail.chars().take(quote.chars().count()).collect::<String>().to_lowercase();
                if tail_lower == lower_quote {
                    byte_at = i;
                    matched = true;
                    break;
                }
                matched = false;
            }
            if matched {
                let quote_chars = quote.chars().count();
                let end = turn_text[byte_at..].char_indices().nth(quote_chars).map(|(i, _)| byte_at + i).unwrap_or(turn_text.len());
                format!("{}{}{}", &turn_text[..byte_at], MARK, &turn_text[end..])
            } else {
                MARK.to_string()
            }
        }
        _ => MARK.to_string(),
    }
}

// ── The store ────────────────────────────────────────────────────────────

/// UTC ISO timestamp, e.g. 2026-10-12T09:31:00.000Z.
fn iso_utc(ms: i64) -> String {
    const DAY: i64 = 24 * 60 * 60 * 1000;
    let days = ms.div_euclid(DAY);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let rest = ms - days * DAY;
    let h = rest / 3_600_000;
    let min = (rest % 3_600_000) / 60_000;
    let sec = (rest % 60_000) / 1000;
    let milli = rest % 1000;
    format!("{y}-{m:02}-{d:02}T{h:02}:{min:02}:{sec:02}.{milli:03}Z")
}

/// Honest stand-in: the database is not available in this build.
pub struct MemoryStore {
    reason: &'static str,
}

impl MemoryStore {
    /// `Err` because there is no SQLite driver to open a database with.
    pub fn open() -> Result<Self, &'static str> {
        Err("sqlite_unavailable")
    }

    pub fn unavailable() -> Self {
        Self { reason: "sqlite_unavailable" }
    }

    pub fn db_available(&self) -> bool {
        false
    }

    pub fn reason(&self) -> &'static str {
        self.reason
    }

    /// Meta reads fall back; nothing is persisted.
    pub fn get_meta(&self, _key: &str, fallback: Option<&str>) -> Option<String> {
        fallback.map(str::to_string)
    }

    pub fn is_paused(&self) -> bool {
        false
    }

    /// Same keys as the JS stats, all zero: no rows exist without a database.
    pub fn stats(&self) -> Value {
        json!({
            "turns": 0,
            "sessions": 0,
            "memories": 0,
            "candidates": 0,
            "pinned": 0,
            "episodes": 0,
            "openIntentions": 0,
            "characterEvents": 0,
            "firstTurnAt": null,
            "lastTurnAt": null,
            "paused": false,
        })
    }

    /// Export shape kept, with empty lists.
    pub fn export_all(&self, now: i64) -> Value {
        json!({
            "exported_at": iso_utc(now),
            "stats": self.stats(),
            "memories": [],
            "intentions": [],
            "episodes": [],
            "sessions": [],
            "turns": [],
        })
    }
}
