// Port of FONIX-GEN1/Fonix/services/file-memory/migrate.js.
//
// One-time move of the old memory into the new folder: the old Memory Core
// sqlite database (through an injected opener), Hermes MEMORY.md / USER.md,
// the old profile MEMORY.md and memories.json. Every source is backed up
// first, notes get stable names, and .migration.json stops it running twice.
// Fully ported; the sqlite driver itself is injected by the caller because
// this project has none.
// shortcut: text normalization is not NFKC and dates are UTC, not local time.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::store::{parse_note, FileMemory};

pub const MIGRATION_VERSION: u32 = 1;
pub const MARKER_FILE: &str = ".migration.json";
pub const BACKUP_DIR: &str = ".old-memory-backup";
pub const ORIGIN: &str = "old-stonic-memory";

const MAX_ATTEMPTS: u32 = 3;
const PART_CHARS: usize = 18_000;
const DESCRIPTION_CHARS: usize = 240;
const DAY_MS: f64 = 86_400_000.0;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const STOP_WORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "of", "to", "in", "on", "for", "at", "by", "with", "from", "as", "into",
    "is", "are", "was", "were", "be", "been", "has", "have", "had", "do", "does", "did", "will", "would", "should",
    "that", "this", "these", "those", "it", "its", "he", "she", "they", "them", "his", "her", "their", "him",
    "user", "users", "wants", "want", "said", "says", "told", "tells", "likes", "which", "who", "when", "also", "very",
    "ne", "ki", "ka", "ke", "hai", "hain", "ko", "se", "aur", "bhi", "ye", "woh", "wo",
];

// ── Injected sqlite ─────────────────────────────────────────────────────────

/// The slice of better-sqlite3 that migrate.js uses. The host app opens the
/// file; this module only sends SQL and rows come back as JSON objects.
pub trait SqliteConnection {
    fn all(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Value>, String>;
    fn get(&mut self, sql: &str, params: &[Value]) -> Result<Option<Value>, String>;
    fn close(&mut self);
}

pub trait SqliteOpener: Send + Sync {
    fn open(&self, file: &Path) -> Result<Box<dyn SqliteConnection>, String>;
}

#[derive(Default, Clone)]
pub struct MigrationSources {
    pub legacy_db: Option<PathBuf>,
    pub legacy_hermes_dir: Option<PathBuf>,
    pub bootstrap_memory: Option<PathBuf>,
    pub memories_json: Option<PathBuf>,
}

// ── Chhote madadgar ────────────────────────────────────────────────────────

fn clean(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn one_line(value: &str, max: usize) -> String {
    let text = clean(value);
    if text.chars().count() <= max {
        return text;
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", head.trim_end())
}

fn pad2(n: u32) -> String {
    format!("{n:02}")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + if m <= 2 { 1 } else { 0 }, m as u32, d as u32)
}

fn date_of_days(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{}-{}", pad2(m), pad2(d))
}

fn date_of(ms: f64) -> String {
    if !ms.is_finite() || ms <= 0.0 {
        return String::new();
    }
    date_of_days((ms / DAY_MS).floor() as i64)
}

fn date_time_of(ms: f64) -> String {
    if !ms.is_finite() || ms <= 0.0 {
        return String::new();
    }
    let total = ms as i64;
    let rem = total.rem_euclid(DAY_MS as i64);
    format!("{} {}:{}", date_of(ms), pad2((rem / 3_600_000) as u32), pad2(((rem / 60_000) % 60) as u32))
}

fn iso_of(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let secs = rem / 1000;
    format!(
        "{y:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        m,
        d,
        secs / 3600,
        (secs / 60) % 60,
        secs % 60,
        rem % 1000
    )
}

/// Matlab ki pehchan: chhote bare harf, nishaan aur faasle ka farq nahi.
fn same_key(text: &str) -> String {
    let lower = text.to_lowercase();
    let mapped: String = lower
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn sha1_hex(input: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (input.len() as u64) * 8;
    let mut msg = input.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

fn short_hash(value: &str) -> String {
    sha1_hex(value.as_bytes()).chars().take(6).collect()
}

fn reserved_slug(slug: &str) -> bool {
    matches!(slug, "con" | "prn" | "aux" | "nul")
        || (slug.len() == 4
            && (slug.starts_with("com") || slug.starts_with("lpt"))
            && slug.as_bytes()[3].is_ascii_digit())
}

/// Angrezi / Roman matn se chhota naam ("usman-bought-new-motorcycle").
pub fn slug_from(text: &str) -> String {
    let ascii: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect();
    let words: Vec<&str> = ascii
        .split_whitespace()
        .filter(|word| word.len() > 1 && !STOP_WORDS.contains(word))
        .collect();
    let mut slug = String::new();
    for word in words {
        let next = if slug.is_empty() { word.to_string() } else { format!("{slug}-{word}") };
        if next.len() > 48 {
            break;
        }
        slug = next;
        if slug.split('-').count() >= 6 {
            break;
        }
    }
    if slug.len() < 4 {
        return String::new();
    }
    if reserved_slug(&slug) {
        format!("{slug}-note")
    } else {
        slug
    }
}

/// "female_girlfriend" → "Girlfriend".
pub fn character_label(id: &str) -> String {
    let raw = id
        .strip_prefix("female_")
        .or_else(|| id.strip_prefix("male_"))
        .unwrap_or(id)
        .replace('_', " ");
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    if raw == "custom" {
        return "a custom character".to_string();
    }
    raw.split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn unique_rel(base: &str, taken: &mut HashSet<String>) -> String {
    let stem = if base.is_empty() { "note" } else { base };
    let mut rel = format!("{stem}.md");
    let mut i = 2;
    while taken.contains(&rel.to_lowercase()) {
        rel = format!("{stem}-{i}.md");
        i += 1;
    }
    taken.insert(rel.to_lowercase());
    rel
}

fn strip_md_suffix(rel: &str) -> String {
    rel.strip_suffix(".md").unwrap_or(rel).to_string()
}

fn prefix_by_type(kind: &str) -> &'static str {
    match kind {
        "identity" => "about-you",
        "preference" => "likes",
        "instruction" => "how-to-talk",
        "project" => "project",
        "opinion" => "opinion",
        "relationship" => "people",
        _ => "note",
    }
}

fn official_type(kind: &str) -> Option<&'static str> {
    match kind {
        "identity" | "preference" | "opinion" | "relationship" => Some("user"),
        "instruction" => Some("feedback"),
        "project" => Some("project"),
        _ => None,
    }
}

fn header(name: &str, description: &str, kind: &str) -> String {
    let description = serde_json::to_string(&one_line(description, DESCRIPTION_CHARS))
        .unwrap_or_else(|_| "\"\"".to_string());
    format!("---\nname: {name}\ndescription: {description}\nmetadata:\n  type: {kind}\n  origin: {ORIGIN}\n---\n")
}

fn js_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(other) => other.to_string(),
    }
}

fn value_str(row: &Value, key: &str) -> String {
    js_string(row.get(key))
}

fn number_of(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(f64::NAN),
        Some(Value::Bool(flag)) => {
            if *flag {
                1.0
            } else {
                0.0
            }
        }
        Some(Value::Null) => 0.0,
        _ => f64::NAN,
    }
}

fn truthy_number(n: f64) -> bool {
    n.is_finite() && n != 0.0
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().map(|n| n != 0.0 && !n.is_nan()).unwrap_or(false),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn first_nonempty(values: &[String]) -> String {
    values
        .iter()
        .find(|value| !value.is_empty())
        .cloned()
        .unwrap_or_default()
}

// ── Purane zariye parhna ───────────────────────────────────────────────────

fn has_table(db: &mut Box<dyn SqliteConnection>, table: &str) -> Result<bool, String> {
    Ok(db
        .get(
            "select name from sqlite_master where type = 'table' and name = ?",
            &[json!(table)],
        )?
        .is_some())
}

/// Memory Core ki database se teen cheezein.
pub fn read_legacy_db(open: &dyn SqliteOpener, db_file: &Path) -> Result<Value, String> {
    let mut db = open.open(db_file)?;
    let result = (|| -> Result<Value, String> {
        let memories = if has_table(&mut db, "memories")? {
            db.all(
                "select uid, type, text_original, text_en, pinned, scope, mentioned_at, recorded_at, updated_at \
                 from memories where deleted = 0 and status = 'active' order by id",
                &[],
            )?
        } else {
            Vec::new()
        };
        let intentions = if has_table(&mut db, "intentions")? {
            db.all(
                "select uid, what, what_en, due_ts, character_id, created_at \
                 from intentions where status = 'open' order by id",
                &[],
            )?
        } else {
            Vec::new()
        };
        let episodes = if has_table(&mut db, "episodes")? {
            db.all(
                "select uid, title, summary_en, character_id, start_ts from episodes order by start_ts, id",
                &[],
            )?
        } else {
            Vec::new()
        };
        Ok(json!({ "memories": memories, "intentions": intentions, "episodes": episodes }))
    })();
    db.close();
    result
}

fn bracket_date(text: &str) -> Option<(String, &str)> {
    let rest = text.strip_prefix('[')?;
    let end = rest.find(']')?;
    let inner = &rest[..end];
    let groups: Vec<&str> = inner.split(|c| c == '/' || c == '.' || c == '-').collect();
    if groups.len() != 3 {
        return None;
    }
    let sizes = [4usize, 2, 4];
    for (group, max) in groups.iter().zip(sizes) {
        if group.is_empty() || group.len() > max || !group.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
    }
    Some((inner.to_string(), &rest[end + 1..]))
}

fn bracket_category(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('[')?;
    let end = rest.find(']')?;
    let inner = &rest[..end];
    let mut chars = inner.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() || inner.chars().count() < 2 || inner.chars().count() > 31 {
        return None;
    }
    if !inner
        .chars()
        .all(|c| c.is_ascii_alphabetic() || matches!(c, '/' | ' ' | '_' | '-'))
    {
        return None;
    }
    Some(&rest[end + 1..])
}

fn is_initialized_noise(text: &str) -> bool {
    let lower = text.trim().trim_end_matches('.').to_lowercase();
    lower == "stonic memory system initialised" || lower == "stonic memory system initialized"
}

/// Legacy Hermes / purani MEMORY.md ki "§" se alag baatein → saaf jumle.
pub fn parse_entries(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for raw in text.split('§') {
        let mut current = raw.trim().to_string();
        if current.starts_with('-') || current.starts_with('*') {
            let rest = &current[1..];
            if rest.chars().next().map(|c| c.is_whitespace()).unwrap_or(false) {
                current = rest.trim_start().to_string();
            }
        }
        let mut noted = String::new();
        if let Some((date, rest)) = bracket_date(&current) {
            noted = date;
            current = rest.trim_start().to_string();
        }
        if let Some(rest) = bracket_category(&current) {
            current = rest.trim_start().to_string();
        }
        let text = clean(&current);
        if text.is_empty() || is_initialized_noise(&text) {
            continue;
        }
        out.push(json!({ "text": text, "noted": noted }));
    }
    out
}

fn read_text(file: Option<&Path>) -> String {
    match file {
        Some(path) if path.exists() => fs::read(path)
            .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn with_source(mut entry: Value, label: &str) -> Value {
    if let Value::Object(map) = &mut entry {
        map.insert("source".to_string(), json!(label));
    }
    entry
}

/// Hermes, purana profile aur memories.json — sab ki baatein ek list mein.
pub fn read_extras(sources: &MigrationSources) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    if let Some(dir) = &sources.legacy_hermes_dir {
        for entry in parse_entries(&read_text(Some(&dir.join("USER.md")))) {
            out.push(with_source(entry, "Hermes notes about you"));
        }
        for entry in parse_entries(&read_text(Some(&dir.join("MEMORY.md")))) {
            out.push(with_source(entry, "Hermes notes"));
        }
    }
    if let Some(file) = &sources.bootstrap_memory {
        for entry in parse_entries(&read_text(Some(file))) {
            out.push(with_source(entry, "Fonix profile notes"));
        }
    }
    if let Some(file) = &sources.memories_json {
        let text = read_text(Some(file));
        if let Ok(Value::Array(list)) =
            serde_json::from_str::<Value>(if text.is_empty() { "[]" } else { text.as_str() })
        {
            for item in list {
                let raw_text = match item.get("content") {
                    Some(value) if truthy(Some(value)) => js_string(Some(value)),
                    _ => js_string(item.get("text")),
                };
                let text = clean(&raw_text);
                if text.is_empty() {
                    continue;
                }
                let noted = item
                    .get("timestamp")
                    .filter(|value| truthy(Some(value)))
                    .map(|value| date_of(number_of(Some(value))))
                    .unwrap_or_default();
                out.push(with_source(json!({ "text": text, "noted": noted }), "Fonix saved memories"));
            }
        }
    }
    out
}

// ── Mansooba: kaun sa note kis naam se ────────────────────────────────────

#[derive(Clone)]
pub struct PlannedNote {
    pub rel: String,
    pub text: String,
    pub mtime_ms: i64,
}

impl PlannedNote {
    pub fn to_json(&self) -> Value {
        json!({ "rel": self.rel, "text": self.text, "mtimeMs": self.mtime_ms })
    }
}

#[derive(Default, Clone, Copy)]
pub struct MigrationCounts {
    pub memories: usize,
    pub follow_ups: usize,
    pub conversation_notes: usize,
    pub extras: usize,
    pub duplicates_skipped: usize,
}

impl MigrationCounts {
    pub fn to_json(self) -> Value {
        json!({
            "memories": self.memories,
            "followUps": self.follow_ups,
            "conversationNotes": self.conversation_notes,
            "extras": self.extras,
            "duplicatesSkipped": self.duplicates_skipped,
        })
    }
}

fn build_plan(
    legacy: &Value,
    extras: &[Value],
    taken: &mut HashSet<String>,
    now: i64,
) -> (Vec<PlannedNote>, MigrationCounts) {
    let mut notes: Vec<PlannedNote> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut counts = MigrationCounts::default();

    // 1. Chalti yaadein.
    for row in legacy.get("memories").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        let original = clean(&value_str(row, "text_original"));
        let english = clean(&value_str(row, "text_en"));
        let main = if !english.is_empty() { english.clone() } else { original.clone() };
        if main.is_empty() {
            continue;
        }
        let key = same_key(&main);
        if seen.contains(&key) {
            counts.duplicates_skipped += 1;
            continue;
        }
        seen.insert(key);
        if !original.is_empty() {
            seen.insert(same_key(&original));
        }
        let row_type = value_str(row, "type");
        let base = {
            let slug = slug_from(&english);
            if !slug.is_empty() {
                slug
            } else {
                let slug = slug_from(&original);
                if !slug.is_empty() {
                    slug
                } else {
                    format!(
                        "{}-{}",
                        prefix_by_type(&row_type),
                        short_hash(&first_nonempty(&[value_str(row, "uid"), main.clone()]))
                    )
                }
            }
        };
        let rel = unique_rel(&base, taken);
        let mut meta: Vec<String> = vec![format!(
            "Kind: {}",
            if row_type.is_empty() { "note" } else { row_type.as_str() }
        )];
        if truthy(row.get("pinned")) {
            meta.push("marked important".to_string());
        }
        let scope = value_str(row, "scope");
        if let Some(kind) = scope.strip_prefix("character:") {
            let label = character_label(kind);
            meta.push(format!(
                "told to {}",
                if label.is_empty() { "one character".to_string() } else { label }
            ));
        }
        let noted = date_of(if truthy_number(number_of(row.get("mentioned_at"))) {
            number_of(row.get("mentioned_at"))
        } else {
            number_of(row.get("recorded_at"))
        });
        let mut lines: Vec<String> = vec![header(
            &strip_md_suffix(&rel),
            &main,
            official_type(&row_type).unwrap_or("user"),
        )];
        lines.push(if !original.is_empty() { original.clone() } else { english.clone() });
        if !english.is_empty() && !original.is_empty() && english != original {
            lines.push(String::new());
            lines.push(format!("In English: {english}"));
        }
        let mut tail = "From Fonix's earlier memory".to_string();
        if !noted.is_empty() {
            tail.push_str(&format!(" — first noted {noted}"));
        }
        tail.push_str(&format!(". {}.", meta.join(" · ")));
        lines.push(String::new());
        lines.push(tail);
        let important = truthy(row.get("pinned")) || row_type == "identity" || row_type == "instruction";
        let when = {
            let updated = number_of(row.get("updated_at"));
            if truthy_number(updated) {
                updated
            } else {
                let recorded = number_of(row.get("recorded_at"));
                if truthy_number(recorded) { recorded } else { now as f64 }
            }
        };
        let mtime = if important { now } else { when.min(now as f64) as i64 };
        notes.push(PlannedNote { rel, text: lines.join("\n"), mtime_ms: mtime });
        counts.memories += 1;
    }

    // 2. Khule waade.
    for row in legacy.get("intentions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        let what_en = clean(&value_str(row, "what_en"));
        let what_raw = clean(&value_str(row, "what"));
        let what = if !what_en.is_empty() { what_en.clone() } else { what_raw.clone() };
        if what.is_empty() {
            continue;
        }
        let due = if number_of(row.get("due_ts")) > 0.0 {
            date_time_of(number_of(row.get("due_ts")))
        } else {
            String::new()
        };
        let base = format!(
            "follow-up-{}",
            first_nonempty(&[
                slug_from(&what_en),
                slug_from(&what_raw),
                short_hash(&first_nonempty(&[value_str(row, "uid"), what.clone()])),
            ])
        );
        let base: String = base.chars().take(60).collect();
        let rel = unique_rel(base.trim_end_matches('-'), taken);
        let description = format!(
            "Follow-up: {what}{}",
            if due.is_empty() { String::new() } else { format!(" — due {due}") }
        );
        let mut lines: Vec<String> = vec![
            header(&strip_md_suffix(&rel), &description, "project"),
            if what_raw.is_empty() { what.clone() } else { what_raw.clone() },
        ];
        if !what_en.is_empty() && !what_raw.is_empty() && what_en != what_raw {
            lines.push(String::new());
            lines.push(format!("In English: {what_en}"));
        }
        let by = character_label(&value_str(row, "character_id"));
        let due_text = if due.is_empty() {
            "No time was set.".to_string()
        } else {
            format!("Due: {due}.")
        };
        let by_text = if by.is_empty() {
            String::new()
        } else {
            format!(" Promised by {by}.")
        };
        let noted = {
            let date = date_of(number_of(row.get("created_at")));
            if date.is_empty() { "earlier".to_string() } else { date }
        };
        lines.push(String::new());
        lines.push(format!("Status: open. {due_text}{by_text} Noted {noted}."));
        notes.push(PlannedNote { rel, text: lines.join("\n"), mtime_ms: now });
        counts.follow_ups += 1;
    }

    // 3. Purani baat-cheet ke khulase — hafte ka ek note (bara ho to hisson mein).
    let mut weeks: BTreeMap<String, (i64, Vec<Value>)> = BTreeMap::new();
    for row in legacy.get("episodes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        let start = number_of(row.get("start_ts"));
        if !start.is_finite() || start <= 0.0 {
            continue;
        }
        let days = (start / DAY_MS).floor() as i64;
        let weekday = (days + 4).rem_euclid(7); // 0 = Sunday, like JS getDay
        let monday = days - ((weekday + 6) % 7);
        weeks
            .entry(date_of_days(monday))
            .or_insert((monday, Vec::new()))
            .1
            .push(row.clone());
    }
    for (key, (monday, rows)) in weeks {
        let sunday = monday + 6;
        let (_my, mm, md) = civil_from_days(monday);
        let (sy, sm, sd) = civil_from_days(sunday);
        let range = if mm == sm {
            format!("{md}–{sd} {} {sy}", MONTHS[(sm - 1) as usize])
        } else {
            format!(
                "{md} {} – {sd} {} {sy}",
                MONTHS[(mm - 1) as usize],
                MONTHS[(sm - 1) as usize]
            )
        };
        let mut parts: Vec<Vec<(String, Value)>> = Vec::new();
        let mut current: Vec<(String, Value)> = Vec::new();
        let mut size = 0usize;
        for row in rows {
            let who = character_label(&value_str(&row, "character_id"));
            let title = clean(&value_str(&row, "title"));
            let summary = clean(&value_str(&row, "summary_en"));
            let block = format!(
                "## {} — {}{}\n{}\n",
                date_time_of(number_of(row.get("start_ts"))),
                if title.is_empty() { "Conversation".to_string() } else { title },
                if who.is_empty() { String::new() } else { format!(" (with {who})") },
                if summary.is_empty() { "(no summary)".to_string() } else { summary }
            );
            if size + block.chars().count() > PART_CHARS && !current.is_empty() {
                parts.push(current);
                current = Vec::new();
                size = 0;
            }
            size += block.chars().count();
            current.push((block, row));
        }
        if !current.is_empty() {
            parts.push(current);
        }
        let total = parts.len();
        for (i, part) in parts.iter().enumerate() {
            let titles: Vec<String> = part
                .iter()
                .map(|(_, row)| clean(&value_str(row, "title")))
                .filter(|title| !title.is_empty())
                .collect();
            let label = if total > 1 { format!(" (part {} of {total})", i + 1) } else { String::new() };
            let description = format!(
                "Summaries of past conversations, {range}{label}: {}",
                titles.join("; ")
            );
            let rel = unique_rel(
                &format!(
                    "past-conversations-{key}{}",
                    if total > 1 { format!("-part-{}", i + 1) } else { String::new() }
                ),
                taken,
            );
            let last_ts = part
                .iter()
                .map(|(_, row)| number_of(row.get("start_ts")))
                .fold(0.0f64, f64::max);
            let text = format!(
                "{}{}",
                header(&strip_md_suffix(&rel), &description, "project"),
                part.iter().map(|(block, _)| block.clone()).collect::<Vec<_>>().join("\n")
            );
            let mtime = if truthy_number(last_ts) {
                last_ts.min(now as f64)
            } else {
                now as f64
            };
            notes.push(PlannedNote { rel, text, mtime_ms: mtime as i64 });
            counts.conversation_notes += 1;
        }
    }

    // 4. Hermes / purana profile / memories.json — jo Memory Core mein pehle se nahi.
    for entry in extras {
        let text = value_str(entry, "text");
        let key = same_key(&text);
        if key.is_empty() || seen.contains(&key) {
            counts.duplicates_skipped += 1;
            continue;
        }
        seen.insert(key);
        let base = first_nonempty(&[slug_from(&text), format!("note-{}", short_hash(&text))]);
        let rel = unique_rel(&base, taken);
        let source = value_str(entry, "source");
        let noted = value_str(entry, "noted");
        let body = format!(
            "{}\n{}\n\nFrom {}{}.",
            header(&strip_md_suffix(&rel), &text, "user"),
            text,
            source,
            if noted.is_empty() { String::new() } else { format!(" (noted {noted})") }
        );
        notes.push(PlannedNote { rel, text: body, mtime_ms: now - 1000 });
        counts.extras += 1;
    }

    (notes, counts)
}

/// Pura mansooba (JSON): `{ notes: [{rel,text,mtimeMs}], counts: {...} }`.
pub fn plan_migration(legacy: &Value, extras: &[Value], taken: &mut HashSet<String>, now: i64) -> Value {
    let (notes, counts) = build_plan(legacy, extras, taken, now);
    json!({
        "notes": notes.iter().map(PlannedNote::to_json).collect::<Vec<_>>(),
        "counts": counts.to_json(),
    })
}

// ── Backup ─────────────────────────────────────────────────────────────────

fn stamp_of(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{:02}{:02}-{:02}{:02}{:02}",
        m,
        d,
        rem / 3_600_000,
        (rem / 60_000) % 60,
        (rem / 1000) % 60
    )
}

fn copy_if_exists(from: Option<&Path>, to: &Path) -> bool {
    let Some(from) = from else { return false };
    match fs::metadata(from) {
        Ok(meta) if meta.is_file() => fs::copy(from, to).is_ok(),
        _ => false,
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", path.to_string_lossy()))
}

/// Sab purani files ki copy — muntaqli se PEHLE.
pub fn make_backup(account_dir: &Path, sources: &MigrationSources, now: i64) -> Value {
    let dir = account_dir.join(BACKUP_DIR).join(stamp_of(now));
    let _ = fs::create_dir_all(&dir);
    let mut copied: Vec<String> = Vec::new();
    if let Some(db) = &sources.legacy_db {
        if copy_if_exists(Some(db), &dir.join("memory.db")) {
            copied.push("memory.db".to_string());
            for suffix in ["-wal", "-shm"] {
                copy_if_exists(Some(&sibling(db, suffix)), &dir.join(format!("memory.db{suffix}")));
            }
        }
    }
    if let Some(hermes) = &sources.legacy_hermes_dir {
        if copy_if_exists(Some(&hermes.join("MEMORY.md")), &dir.join("hermes-MEMORY.md")) {
            copied.push("hermes-MEMORY.md".to_string());
        }
        if copy_if_exists(Some(&hermes.join("USER.md")), &dir.join("hermes-USER.md")) {
            copied.push("hermes-USER.md".to_string());
        }
    }
    if copy_if_exists(sources.bootstrap_memory.as_deref(), &dir.join("stonic-data-MEMORY.md")) {
        copied.push("stonic-data-MEMORY.md".to_string());
    }
    if copy_if_exists(sources.memories_json.as_deref(), &dir.join("memories.json")) {
        copied.push("memories.json".to_string());
    }
    let readme = [
        format!("Copy of Fonix's earlier memory, made on {} when memory moved to this folder.", date_time_of(now as f64)),
        "Nothing here is used anymore; it is kept only as a safety copy.".to_string(),
        String::new(),
        "memory.db holds every earlier conversation word for word (table \"turns\").".to_string(),
        format!("Copied: {}.", if copied.is_empty() { "nothing — there was no earlier memory".to_string() } else { copied.join(", ") }),
        String::new(),
    ]
    .join("\r\n");
    let _ = fs::write(dir.join("README.txt"), readme);
    json!({ "dir": dir.to_string_lossy(), "copied": copied })
}

/// Database ko us ki COPY ki bhi temp copy se kholna.
fn read_legacy_from_backup(
    open: Option<&dyn SqliteOpener>,
    backup_dir: &Path,
    now: i64,
) -> Result<Value, String> {
    let source = backup_dir.join("memory.db");
    if !source.exists() {
        return Ok(json!({ "memories": [], "intentions": [], "episodes": [] }));
    }
    let Some(open) = open else {
        return Err("sqlite_unavailable".to_string());
    };
    let work = std::env::temp_dir().join(format!(
        "stonic-memory-move-{}-{now}",
        std::process::id()
    ));
    fs::create_dir_all(&work).map_err(|err| err.to_string())?;
    let result = (|| -> Result<Value, String> {
        let db = work.join("memory.db");
        fs::copy(&source, &db).map_err(|err| err.to_string())?;
        for suffix in ["-wal", "-shm"] {
            copy_if_exists(Some(&sibling(&source, suffix)), &sibling(&db, suffix));
        }
        read_legacy_db(open, &db)
    })();
    // Temp hai; Windows khud bhi saaf kar deta hai agar ye fail ho.
    let _ = fs::remove_dir_all(&work);
    result
}

// ── Asal kaam ───────────────────────────────────────────────────────────────

fn read_marker(file: &Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(file).ok()?).ok()
}

fn write_marker(file: &Path, data: &Value) {
    if let Ok(text) = serde_json::to_string_pretty(data) {
        let _ = fs::write(file, format!("{text}\n"));
    }
}

fn copied_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

fn marker_object(
    done: bool,
    attempts: u32,
    backup: &str,
    copied: &[String],
    error: Option<&str>,
) -> Value {
    let mut map = Map::new();
    map.insert("version".to_string(), json!(MIGRATION_VERSION));
    map.insert("done".to_string(), json!(done));
    map.insert("attempts".to_string(), json!(attempts));
    map.insert("backup".to_string(), json!(backup));
    map.insert("copied".to_string(), json!(copied));
    if let Some(error) = error {
        map.insert("error".to_string(), json!(error));
    }
    Value::Object(map)
}

/// Purani yaadein naye folder mein — EK dafa, har account ke liye.
pub fn run_migration(
    store: &mut FileMemory,
    account_dir: &Path,
    sources: &MigrationSources,
    open_sqlite: Option<&dyn SqliteOpener>,
    now: i64,
    log: &dyn Fn(&str, &str),
) -> Value {
    let marker_file = account_dir.join(MARKER_FILE);
    let previous = read_marker(&marker_file);
    if let Some(prev) = &previous {
        if prev.get("done").and_then(Value::as_bool) == Some(true) {
            return json!({ "ok": true, "skipped": true, "marker": prev });
        }
    }
    let attempts = previous
        .as_ref()
        .and_then(|prev| prev.get("attempts"))
        .and_then(Value::as_f64)
        .filter(|n| *n != 0.0)
        .map(|n| n as u32)
        .unwrap_or(0)
        + 1;

    // 1. Backup — sirf pehli koshish par.
    let mut backup_dir = previous
        .as_ref()
        .and_then(|prev| prev.get("backup"))
        .and_then(Value::as_str)
        .filter(|dir| Path::new(dir).exists())
        .map(str::to_string)
        .unwrap_or_default();
    let mut copied = previous
        .as_ref()
        .map(|prev| copied_list(prev.get("copied")))
        .unwrap_or_default();
    if backup_dir.is_empty() {
        let made = make_backup(account_dir, sources, now);
        backup_dir = made.get("dir").and_then(Value::as_str).unwrap_or("").to_string();
        copied = copied_list(made.get("copied"));
    }

    // 2. Purani database. Na khule to agli dafa dobara (3 dafa tak).
    let mut legacy = json!({ "memories": [], "intentions": [], "episodes": [] });
    let mut legacy_error = String::new();
    match read_legacy_from_backup(open_sqlite, Path::new(&backup_dir), now) {
        Ok(value) => legacy = value,
        Err(err) => {
            legacy_error = err.chars().take(200).collect();
            let lower = legacy_error.to_lowercase();
            let driver_problem = lower.contains("sqlite_unavailable")
                || lower.contains("cannot find module")
                || lower.contains("compiled against")
                || lower.contains("node_module_version")
                || lower.contains("dlopen")
                || lower.contains(".node");
            let marker = marker_object(false, attempts, &backup_dir, &copied, Some(&legacy_error));
            if driver_problem {
                write_marker(&marker_file, &marker);
                log(
                    "warn",
                    &format!("[FileMemory] purani database ka driver nahi chala ({legacy_error}) — agli dafa dobara"),
                );
                return json!({ "ok": false, "retry": true, "error": legacy_error });
            }
            if attempts < MAX_ATTEMPTS {
                write_marker(&marker_file, &marker);
                log(
                    "warn",
                    &format!("[FileMemory] purani database nahi khuli ({legacy_error}) — agli dafa dobara ({attempts}/{MAX_ATTEMPTS})"),
                );
                return json!({ "ok": false, "retry": true, "error": legacy_error });
            }
            log(
                "error",
                &format!("[FileMemory] purani database {MAX_ATTEMPTS} dafa nahi khuli — baqi zariye muntaqil, database backup mein mehfooz"),
            );
        }
    }

    // 3. Mansooba. Folder mein pehle se mojood naam (jo muntaqli ke nahi) chhor kar.
    let mut taken: HashSet<String> = HashSet::new();
    for note in store.scan() {
        let file = account_dir.join(&note.rel);
        let mut origin = String::new();
        if let Ok(bytes) = fs::read(&file) {
            let text = String::from_utf8_lossy(&bytes);
            let parsed = parse_note(&text);
            origin = parsed
                .get("metadata")
                .and_then(|meta| meta.get("origin"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if origin.is_empty() {
                origin = parsed
                    .get("fields")
                    .and_then(|fields| fields.get("origin"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
            }
        }
        if origin != ORIGIN {
            taken.insert(note.rel.to_lowercase());
        }
    }
    let extras = read_extras(sources);
    let (planned, counts) = build_plan(&legacy, &extras, &mut taken, now);

    // 4. Likhna — ek saath, fehrist ek dafa.
    let result = if planned.is_empty() {
        json!({ "written": 0, "failed": [] })
    } else {
        let notes: Vec<Value> = planned.iter().map(PlannedNote::to_json).collect();
        store.bulk_write(&notes)
    };
    let written = result.get("written").and_then(Value::as_u64).unwrap_or(0) as usize;
    let failed: Vec<Value> = result
        .get("failed")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut marker = Map::new();
    marker.insert("version".to_string(), json!(MIGRATION_VERSION));
    marker.insert("done".to_string(), json!(true));
    marker.insert("at".to_string(), json!(iso_of(now)));
    marker.insert("attempts".to_string(), json!(attempts));
    marker.insert("backup".to_string(), json!(backup_dir));
    marker.insert("copied".to_string(), json!(copied));
    let mut counts_json = counts.to_json();
    if let Value::Object(map) = &mut counts_json {
        map.insert("notesWritten".to_string(), json!(written));
        map.insert("notesFailed".to_string(), json!(failed.len()));
    }
    marker.insert("counts".to_string(), counts_json);
    if !legacy_error.is_empty() {
        marker.insert("legacyError".to_string(), json!(legacy_error));
    }
    if !failed.is_empty() {
        let first: Vec<Value> = failed.iter().take(20).cloned().collect();
        marker.insert("failed".to_string(), json!(first));
    }
    let marker = Value::Object(marker);
    write_marker(&marker_file, &marker);
    log(
        "info",
        &format!(
            "[FileMemory] muntaqli mukammal: {written} notes ({} yaadein, {} waade, {} khulase, {} doosri files){}",
            counts.memories,
            counts.follow_ups,
            counts.conversation_notes,
            counts.extras,
            if failed.is_empty() { String::new() } else { format!(", {} nakaam", failed.len()) }
        ),
    );
    json!({ "ok": true, "marker": marker })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_matches_known_vector() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn entries_split_on_section_sign() {
        let entries = parse_entries("- [2026/11/23] likes tea\n§\n[user] lives in Lahore");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["text"], json!("likes tea"));
        assert_eq!(entries[0]["noted"], json!("2026/11/23"));
        assert_eq!(entries[1]["text"], json!("lives in Lahore"));
    }

    #[test]
    fn slugs_are_stable_and_safe() {
        assert_eq!(slug_from("Usman bought a new motorcycle"), "usman-bought-new-motorcycle");
        assert_eq!(slug_from("con"), "");
        assert_eq!(slug_from("بیٹی"), "");
    }
}
