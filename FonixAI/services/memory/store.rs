// Port of FONIX-GEN1/Fonix/services/memory/store.js.
//
// Memory Core's store - the one door for reads and writes, backed by SQLite
// through rusqlite. Every write goes through here: redact secrets, index the
// search shapes, write the audit row, enforce the limits.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::ValueRef;
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Map, Value};

use super::config::{self, turn_flags};
use super::context::{MemoryFilter, MemorySource};
use super::db::MemoryDb;
use super::normalize::{content_hash, fold_text, normalize_for_search, skeleton, Normalized};
use super::secrets::redact_secrets;

const PINNED_MAX: usize = config::limits::PINNED_MAX;
const PINNED_MAX_CHARS: usize = config::limits::PINNED_MAX_CHARS;
const TRIGGER_WORDS_PER_MEMORY: usize = config::limits::TRIGGER_WORDS_PER_MEMORY;
const PROMOTE_AFTER_SESSIONS: i64 = config::digest::PROMOTE_AFTER_SESSIONS;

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

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn num(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn text_of(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

// ── Local folding / tokenizing ─────────────────────────────────────────────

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
        let folded = fold_text(&clean(Some(text)));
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

// ── SQL plumbing ─────────────────────────────────────────────────────────

fn sql_value(v: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as Sql;
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(if *b { 1 } else { 0 }),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Sql::Integer(i),
            None => Sql::Real(n.as_f64().unwrap_or(0.0)),
        },
        Value::String(s) => Sql::Text(s.clone()),
        other => Sql::Text(other.to_string()),
    }
}

fn err_string(err: rusqlite::Error) -> String {
    err.to_string()
}

fn value_ref_to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => json!(n),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
        ValueRef::Blob(_) => Value::Null,
    }
}

pub fn query(conn: &Connection, sql: &str, args: &[Value]) -> Result<Vec<Value>, String> {
    let mut stmt = conn.prepare(sql).map_err(err_string)?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt.query(params_from_iter(args.iter().map(sql_value))).map_err(err_string)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(err_string)? {
        let mut map = Map::new();
        for (i, name) in names.iter().enumerate() {
            map.insert(name.clone(), value_ref_to_json(row.get_ref(i).map_err(err_string)?));
        }
        out.push(Value::Object(map));
    }
    Ok(out)
}

pub fn query_one(conn: &Connection, sql: &str, args: &[Value]) -> Result<Option<Value>, String> {
    Ok(query(conn, sql, args)?.into_iter().next())
}

pub fn exec(conn: &Connection, sql: &str, args: &[Value]) -> Result<usize, String> {
    conn.execute(sql, params_from_iter(args.iter().map(sql_value))).map_err(err_string)
}

fn last_id(conn: &Connection) -> i64 {
    conn.last_insert_rowid()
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

/// The SQLite-backed store.
pub struct MemoryStore {
    pub db: MemoryDb,
}

impl MemoryStore {
    pub fn new(db: MemoryDb) -> Self {
        Self { db }
    }

    pub fn conn(&self) -> &Connection {
        &self.db.conn
    }

    pub fn now(&self) -> i64 {
        now_ms()
    }

    fn q(&self, sql: &str, args: &[Value]) -> Vec<Value> {
        query(self.conn(), sql, args).unwrap_or_default()
    }

    fn q1(&self, sql: &str, args: &[Value]) -> Option<Value> {
        self.q(sql, args).into_iter().next()
    }

    fn run(&self, sql: &str, args: &[Value]) -> usize {
        exec(self.conn(), sql, args).unwrap_or(0)
    }

    // ── meta ──────────────────────────────────────────────────────────────

    pub fn get_meta(&self, key: &str, fallback: Option<&str>) -> Option<String> {
        self.q1("select value from meta where key = ?", &[json!(key)])
            .and_then(|row| row.get("value").and_then(Value::as_str).map(str::to_string))
            .or_else(|| fallback.map(str::to_string))
    }

    pub fn set_meta(&self, key: &str, value: &str) -> usize {
        self.run(
            "insert into meta(key, value) values (?, ?) on conflict(key) do update set value = excluded.value",
            &[json!(key), json!(value)],
        )
    }

    pub fn is_paused(&self) -> bool {
        self.get_meta("paused", Some("0")).as_deref() == Some("1")
    }

    pub fn set_paused(&self, paused: bool, actor: &str) -> usize {
        let n = self.set_meta("paused", if paused { "1" } else { "0" });
        self.audit(actor, if paused { "pause" } else { "resume" }, "store", None, None, None, None);
        n
    }

    // ── audit ─────────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn audit(
        &self,
        actor: &str,
        op: &str,
        target_kind: &str,
        target_id: Option<i64>,
        before: Option<&Value>,
        after: Option<&Value>,
        cause: Option<&str>,
    ) -> usize {
        let pack = |v: Option<&Value>| -> Value {
            match v {
                None | Some(Value::Null) => Value::Null,
                Some(Value::String(s)) => json!(clip(s, 2000)),
                Some(other) => json!(clip(&other.to_string(), 2000)),
            }
        };
        self.run(
            "insert into memory_events(ts, actor, op, target_kind, target_id, before, after, cause) values (?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                json!(now_ms()),
                json!(if actor.is_empty() { "system" } else { actor }),
                json!(op),
                json!(target_kind),
                match target_id { Some(id) => json!(id.to_string()), None => Value::Null },
                pack(before),
                pack(after),
                cause.map(|c| json!(clip(c, 500))).unwrap_or(Value::Null),
            ],
        )
    }

    pub fn list_audit(&self, target_kind: Option<&str>, target_id: Option<i64>, limit: usize) -> Vec<Value> {
        if let (Some(kind), Some(id)) = (target_kind, target_id) {
            return self.q(
                "select * from memory_events where target_kind = ? and target_id = ? order by id desc limit ?",
                &[json!(kind), json!(id.to_string()), json!(limit)],
            );
        }
        self.q("select * from memory_events order by id desc limit ?", &[json!(limit)])
    }

    // ── sessions and turns ────────────────────────────────────────────────

    pub fn append_turns(&self, input: &Value) -> Value {
        let channel_raw = text_of(input, "channel");
        let channel = if config::CHANNELS.contains(&channel_raw.as_str()) { Some(channel_raw) } else { None };
        let session_id = clean(input.get("sessionId").and_then(Value::as_str));
        let mut out = json!({
            "ok": false, "sessionKey": "", "added": 0, "updated": 0, "skipped": 0,
            "redacted": 0, "turnIds": [],
        });
        let (Some(channel), false) = (channel.clone(), session_id.is_empty()) else {
            return out;
        };
        let key = session_key(&channel, &session_id);
        out["sessionKey"] = json!(key);
        if self.is_paused() {
            out["ok"] = json!(true);
            out["paused"] = json!(true);
            return out;
        }

        let turns = input.get("turns").and_then(Value::as_array).cloned().unwrap_or_default();
        let character_id: Option<String> = input
            .get("characterId")
            .and_then(Value::as_str)
            .map(|id| clip(&clean(Some(id)), 80))
            .filter(|id| !id.is_empty());
        let title = input.get("title").and_then(Value::as_str);
        let external = input.get("external").and_then(Value::as_bool).unwrap_or(false);
        let now = now_ms();

        let tx = match self.conn().unchecked_transaction() {
            Ok(tx) => tx,
            Err(_) => return out,
        };
        let mut added = 0i64;
        let mut updated = 0i64;
        let mut skipped = 0i64;
        let mut redacted = 0i64;
        let mut turn_ids: Vec<i64> = Vec::new();
        let mut last_ts = 0i64;
        let mut first_ts = 0i64;

        for turn in &turns {
            let speaker_raw = text_of(turn, "speaker");
            let speaker = if config::SPEAKERS.contains(&speaker_raw.as_str()) { Some(speaker_raw) } else { None };
            let raw = turn.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let (Some(speaker), false) = (speaker, raw.is_empty()) else {
                skipped += 1;
                continue;
            };

            let mut flags = turn.get("flags").and_then(Value::as_i64).unwrap_or(0);
            let red = redact_secrets(&raw);
            let mut text = red.text.clone();
            if !red.found.is_empty() {
                flags |= turn_flags::REDACTED;
                redacted += red.found.len() as i64;
            }
            if text.chars().count() > config::limits::TURN_MAX_CHARS {
                text = text.chars().take(config::limits::TURN_MAX_CHARS).collect();
                flags |= turn_flags::TRUNCATED;
            }
            if config::starts_automated(&text) {
                flags |= turn_flags::AUTOMATED;
            }
            if external {
                flags |= turn_flags::EXTERNAL;
            }

            let ts = turn.get("ts").and_then(Value::as_i64).filter(|n| *n > 0).unwrap_or(now);
            let source_ref: Option<String> = turn
                .get("sourceRef")
                .and_then(Value::as_str)
                .map(|r| clip(&clean(Some(r)), 200))
                .filter(|r| !r.is_empty());
            let norm = normalize_for_search(&text);

            if first_ts == 0 || ts < first_ts {
                first_ts = ts;
            }
            if ts > last_ts {
                last_ts = ts;
            }
            self.ensure_session(&key, &channel, character_id.as_deref(), title, ts);

            if let Some(reference) = &source_ref {
                if let Some(existing) = self.q1(
                    "select id, text from turns where channel = ? and source_ref = ?",
                    &[json!(channel), json!(reference)],
                ) {
                    let old_text = text_of(&existing, "text");
                    if old_text != text && text.chars().count() > old_text.chars().count() {
                        let _ = exec(
                            &tx,
                            "update turns set text = ?, fold = ?, skel = ?, script = ?, flags = flags | ? where id = ?",
                            &[
                                json!(text),
                                json!(norm.fold),
                                json!(norm.skel),
                                json!(norm.script),
                                json!(flags),
                                existing.get("id").cloned().unwrap_or(Value::Null),
                            ],
                        );
                        updated += 1;
                        turn_ids.push(num(&existing, "id"));
                    } else {
                        skipped += 1;
                    }
                    continue;
                }
            }

            let args = [
                json!(key), json!(ts), json!(speaker), json!(channel),
                character_id.clone().map(Value::String).unwrap_or(Value::Null),
                json!(text), json!(norm.fold), json!(norm.skel), json!(norm.script),
                source_ref.map(Value::String).unwrap_or(Value::Null),
                json!(flags), json!(now),
            ];
            if exec(
                &tx,
                "insert into turns(session_id, ts, speaker, channel, character_id, text, fold, skel, script, source_ref, flags, created_at) values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                &args,
            )
            .is_ok()
            {
                added += 1;
                turn_ids.push(last_id(&tx));
            }
        }

        if added > 0 {
            let _ = exec(
                &tx,
                "update sessions set turn_count = turn_count + ?, last_turn_at = max(last_turn_at, ?), external_content = max(external_content, ?), character_id = coalesce(?, character_id), ended_at = null where id = ?",
                &[
                    json!(added),
                    json!(if last_ts != 0 { last_ts } else { now }),
                    json!(if external { 1 } else { 0 }),
                    character_id.clone().map(Value::String).unwrap_or(Value::Null),
                    json!(key),
                ],
            );
        }
        let _ = tx.commit();

        out["ok"] = json!(true);
        out["added"] = json!(added);
        out["updated"] = json!(updated);
        out["skipped"] = json!(skipped);
        out["redacted"] = json!(redacted);
        out["turnIds"] = json!(turn_ids);
        let _ = first_ts;
        out
    }

    fn ensure_session(&self, key: &str, channel: &str, character_id: Option<&str>, title: Option<&str>, ts: i64) {
        self.run(
            "insert into sessions(id, channel, character_id, title, started_at, last_turn_at) values (?, ?, ?, ?, ?, ?) on conflict(id) do nothing",
            &[
                json!(key),
                json!(channel),
                character_id.map(|c| json!(c)).unwrap_or(Value::Null),
                title.map(|t| json!(clip(&clean(Some(t)), 200))).unwrap_or(Value::Null),
                json!(ts),
                json!(ts),
            ],
        );
    }

    pub fn end_session(&self, channel: &str, session_id: &str) -> String {
        let key = session_key(channel, session_id);
        self.run("update sessions set ended_at = ? where id = ?", &[json!(now_ms()), json!(key)]);
        key
    }

    pub fn get_session(&self, key: &str) -> Option<Value> {
        self.q1("select * from sessions where id = ?", &[json!(key)])
    }

    pub fn list_sessions(&self, filter: &Value) -> Vec<Value> {
        let limit = filter.get("limit").and_then(Value::as_i64).unwrap_or(50);
        let offset = filter.get("offset").and_then(Value::as_i64).unwrap_or(0);
        match filter.get("channel").and_then(Value::as_str).filter(|c| !c.is_empty()) {
            Some(channel) => self.q(
                "select * from sessions where channel = ? order by last_turn_at desc limit ? offset ?",
                &[json!(channel), json!(limit), json!(offset)],
            ),
            None => self.q(
                "select * from sessions order by last_turn_at desc limit ? offset ?",
                &[json!(limit), json!(offset)],
            ),
        }
    }

    pub fn get_turns(&self, key: &str, after_id: i64, limit: usize) -> Vec<Value> {
        self.q(
            "select * from turns where session_id = ? and id > ? order by id limit ?",
            &[json!(key), json!(after_id), json!(limit)],
        )
    }

    pub fn get_turn(&self, id: i64) -> Option<Value> {
        self.q1("select * from turns where id = ?", &[json!(id)])
    }

    pub fn get_turn_window(&self, turn_id: i64, radius: usize) -> Vec<Value> {
        let Some(turn) = self.get_turn(turn_id) else { return Vec::new() };
        let session_id = text_of(&turn, "session_id");
        let mut before = self.q(
            "select * from turns where session_id = ? and id < ? order by id desc limit ?",
            &[json!(session_id), json!(turn_id), json!(radius)],
        );
        before.reverse();
        let after = self.q(
            "select * from turns where session_id = ? and id > ? order by id limit ?",
            &[json!(session_id), json!(turn_id), json!(radius)],
        );
        before.push(turn);
        before.extend(after);
        before
    }

    // ── entities ──────────────────────────────────────────────────────────

    pub fn upsert_entity(&self, input: &Value) -> Option<i64> {
        let name = clip(&clean(input.get("name").and_then(Value::as_str)), 80);
        if name.is_empty() {
            return None;
        }
        let mut names = vec![name.clone()];
        if let Some(aliases) = input.get("aliases").and_then(Value::as_array) {
            for alias in aliases {
                let a = clip(&clean(alias.as_str()), 80);
                if !a.is_empty() {
                    names.push(a);
                }
            }
        }
        let folds: Vec<String> = names.iter().map(|n| fold_text(n)).filter(|f| !f.is_empty()).collect::<HashSet<_>>().into_iter().collect();
        if folds.is_empty() {
            return None;
        }
        let mut id: Option<i64> = None;
        for f in &folds {
            if let Some(row) = self.q1("select entity_id from entity_aliases where alias_fold = ? limit 1", &[json!(f)]) {
                id = row.get("entity_id").and_then(Value::as_i64);
                break;
            }
        }
        let id = match id {
            Some(id) => id,
            None => {
                let entity_type = clean(input.get("type").and_then(Value::as_str));
                let _ = self.run(
                    "insert into entities(uid, canonical_name, type, created_at) values (?, ?, ?, ?)",
                    &[
                        json!(uid("e")),
                        json!(name),
                        json!(if entity_type.is_empty() { "other".to_string() } else { entity_type }),
                        json!(now_ms()),
                    ],
                );
                self.conn().last_insert_rowid()
            }
        };
        for n in &names {
            let f = fold_text(n);
            if f.is_empty() {
                continue;
            }
            self.run(
                "insert or ignore into entity_aliases(entity_id, alias_fold, alias_skel) values (?, ?, ?)",
                &[json!(id), json!(f), json!(skeleton(n))],
            );
        }
        Some(id)
    }

    pub fn entity_names(&self, memory_id: i64) -> Vec<Value> {
        self.q(
            "select e.canonical_name as name, a.alias_fold as alias from memory_entities me join entities e on e.id = me.entity_id left join entity_aliases a on a.entity_id = e.id where me.memory_id = ?",
            &[json!(memory_id)],
        )
    }

    pub fn entities_by_aliases(&self, folds: &[String], skels: &[String]) -> Vec<i64> {
        let mut ids: HashSet<i64> = HashSet::new();
        for f in folds {
            for row in self.q("select entity_id from entity_aliases where alias_fold = ?", &[json!(f)]) {
                if let Some(id) = row.get("entity_id").and_then(Value::as_i64) {
                    ids.insert(id);
                }
            }
        }
        for s in skels {
            if s.chars().count() < 3 {
                continue;
            }
            for row in self.q("select entity_id from entity_aliases where alias_skel = ?", &[json!(s)]) {
                if let Some(id) = row.get("entity_id").and_then(Value::as_i64) {
                    ids.insert(id);
                }
            }
        }
        ids.into_iter().collect()
    }

    pub fn memories_for_entities(&self, entity_ids: &[i64], limit: usize) -> Vec<i64> {
        if entity_ids.is_empty() {
            return Vec::new();
        }
        let marks = vec!["?"; entity_ids.len()].join(",");
        let sql = format!(
            "select distinct m.id from memories m join memory_entities me on me.memory_id = m.id where me.entity_id in ({marks}) and m.deleted = 0 order by m.mentioned_at desc limit ?"
        );
        let mut args: Vec<Value> = entity_ids.iter().map(|id| json!(id)).collect();
        args.push(json!(limit));
        self.q(&sql, &args).iter().filter_map(|r| r.get("id").and_then(Value::as_i64)).collect()
    }

    // ── memories ──────────────────────────────────────────────────────────

    fn search_text(&self, text: &str, text_en: &str, triggers: &[String], memory_id: Option<i64>) -> Normalized {
        let extra: Vec<String> = match memory_id {
            Some(id) => self
                .entity_names(id)
                .iter()
                .flat_map(|r| [text_of(r, "name"), text_of(r, "alias")])
                .filter(|s| !s.is_empty())
                .collect(),
            None => Vec::new(),
        };
        let mut parts: Vec<String> = vec![text.to_string(), text_en.to_string()];
        parts.extend(triggers.iter().cloned());
        parts.extend(extra);
        let joined = parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
        normalize_for_search(&joined)
    }

    pub fn pinned_usage(&self) -> PinUsage {
        let row = self.q1(
            "select count(*) as n, coalesce(sum(length(text_original)), 0) as chars from memories where pinned = 1 and deleted = 0 and status = 'active'",
            &[],
        );
        let n = row.as_ref().map(|r| num(r, "n")).unwrap_or(0);
        let chars = row.as_ref().map(|r| num(r, "chars")).unwrap_or(0);
        PinUsage { count: n as usize, chars: chars as usize, max: PINNED_MAX, max_chars: PINNED_MAX_CHARS }
    }

    fn pin_room(&self, extra_chars: usize) -> Option<String> {
        pin_room(&self.pinned_usage(), extra_chars)
    }

    pub fn add_memory(&self, input: &Value) -> Value {
        let actor = input.get("actor").and_then(Value::as_str).unwrap_or("system").to_string();
        let red = redact_secrets(&clean(input.get("text").and_then(Value::as_str)));
        let text = red.text;
        if text.is_empty() {
            return json!({ "ok": false, "reason": "empty" });
        }
        if text.chars().count() > config::limits::MEMORY_MAX_CHARS {
            return json!({ "ok": false, "reason": "too_long" });
        }
        // The whole "memory" was a secret (only a password): nothing left to keep.
        let secret_only = text.split_whitespace().all(|w| w.starts_with("[redacted ") && w.ends_with(']'));
        if secret_only && text.contains("[redacted ") {
            return json!({ "ok": false, "reason": "secret_only" });
        }

        let text_en = clip(&redact_secrets(&clean(input.get("textEn").and_then(Value::as_str))).text, config::limits::MEMORY_MAX_CHARS);
        let memory_type = input
            .get("type")
            .and_then(Value::as_str)
            .filter(|t| config::MEMORY_TYPES.contains(t))
            .unwrap_or("other")
            .to_string();
        let origin = input
            .get("origin")
            .and_then(Value::as_str)
            .filter(|o| config::ORIGINS.contains(o))
            .unwrap_or("inferred")
            .to_string();
        let scope = {
            let s = clean(input.get("scope").and_then(Value::as_str));
            if s.is_empty() { "user".to_string() } else { s }
        };
        let status = input
            .get("status")
            .and_then(Value::as_str)
            .filter(|s| config::MEMORY_STATUSES.contains(s))
            .map(str::to_string)
            .unwrap_or_else(|| if origin == "inferred" { "candidate".to_string() } else { "active".to_string() });
        let hash = content_hash(&text);
        let now = now_ms();
        let explicit = matches!(origin.as_str(), "manual" | "stated" | "assistant_tool");

        if self.is_tombstoned(&hash) {
            let user_requested = input.get("userRequested").and_then(Value::as_bool).unwrap_or(false);
            if !(explicit && user_requested) {
                return json!({ "ok": false, "reason": "forgotten" });
            }
            self.run("delete from tombstones where content_hash = ?", &[json!(hash)]);
        }

        let dup = self.q1(
            "select id, status from memories where content_hash = ? and scope = ? and deleted = 0 and status in ('active', 'candidate') order by id limit 1",
            &[json!(hash), json!(scope)],
        );
        if let Some(dup) = dup {
            let id = num(&dup, "id");
            let evidence = input.get("evidence").and_then(Value::as_array).cloned().unwrap_or_default();
            let source_session = input.get("sourceSession").and_then(Value::as_str);
            self.reinforce(id, &evidence, source_session, text_of(&dup, "status") == "active");
            if input.get("pinned").and_then(Value::as_bool).unwrap_or(false) {
                self.set_pinned(id, true, &actor);
            }
            return json!({ "ok": true, "id": id, "duplicateOf": id });
        }

        let pinned = input.get("pinned").and_then(Value::as_bool).unwrap_or(false);
        if pinned {
            if let Some(reason) = self.pin_room(text.chars().count()) {
                return json!({ "ok": false, "reason": reason });
            }
        }

        let triggers = norm_triggers(input.get("triggers").and_then(Value::as_array).cloned().unwrap_or_default().as_slice());
        let norm = self.search_text(&text, &text_en, &triggers, None);
        let salience = input.get("salience").cloned().unwrap_or(json!({}));
        let sal = |key: &str| salience.get(key).and_then(Value::as_f64).unwrap_or(0.0);

        let trust_tier = input.get("trustTier").and_then(Value::as_i64).filter(|n| *n != 0).unwrap_or(if origin == "inferred" { 2 } else { 1 });
        let confidence = input
            .get("confidence")
            .and_then(Value::as_f64)
            .map(|c| c.clamp(0.0, 1.0))
            .unwrap_or(if origin == "inferred" { 0.6 } else { 1.0 });
        let sensitivity = if input.get("sensitivity").and_then(Value::as_str) == Some("sensitive") { "sensitive" } else { "normal" };
        let event_start = input.get("eventStart").and_then(Value::as_i64).filter(|n| *n != 0);
        let event_end = input.get("eventEnd").and_then(Value::as_i64).filter(|n| *n != 0);
        let mentioned_at = input.get("mentionedAt").and_then(Value::as_i64).filter(|n| *n != 0).unwrap_or(now);
        let valid_from = input.get("validFrom").and_then(Value::as_i64).filter(|n| *n != 0).unwrap_or(mentioned_at);
        let source_session = input.get("sourceSession").and_then(Value::as_str).map(str::to_string);
        let created_by = input.get("createdBy").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| actor.clone());
        let prompt_version = input.get("promptVersion").and_then(Value::as_str).map(str::to_string);
        let memory_uid = uid("m");

        let tx = match self.conn().unchecked_transaction() {
            Ok(tx) => tx,
            Err(_) => return json!({ "ok": false, "reason": "db" }),
        };
        let args = [
            json!(memory_uid), json!(memory_type), json!(text), json!(text_en), json!(norm.fold), json!(norm.skel),
            json!(origin), json!(trust_tier), json!(confidence), json!(scope), json!(sensitivity), json!(status),
            json!(if pinned { 1 } else { 0 }), json!(Value::Array(triggers.iter().map(|t| json!(t)).collect())),
            event_start.map(|n| json!(n)).unwrap_or(Value::Null),
            event_end.map(|n| json!(n)).unwrap_or(Value::Null),
            json!(mentioned_at), json!(now), json!(valid_from),
            json!(if sal("explicit") != 0.0 { sal("explicit") } else if explicit { 1.0 } else { 0.0 }),
            json!(sal("future")), json!(sal("emotion")), json!(sal("surprise")),
            json!(hash), source_session.map(Value::String).unwrap_or(Value::Null),
            json!(created_by), prompt_version.map(Value::String).unwrap_or(Value::Null), json!(now),
        ];
        if let Err(_err) = exec(
            &tx,
            "insert into memories(uid, type, text_original, text_en, fold, skel, origin, trust_tier, confidence, evidence_count, session_count, scope, sensitivity, status, pinned, triggers, event_start, event_end, mentioned_at, recorded_at, valid_from, sal_explicit, sal_future, sal_emotion, sal_surprise, content_hash, source_session, created_by, prompt_version, updated_at) values (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &args,
        ) {
            return json!({ "ok": false, "reason": "db" });
        }
        let id = last_id(&tx);
        self.add_evidence_on(&tx, id, input.get("evidence").and_then(Value::as_array).cloned().unwrap_or_default().as_slice());
        if let Some(entities) = input.get("entities").and_then(Value::as_array) {
            if !entities.is_empty() {
                for e in entities {
                    if let Some(entity_id) = self.upsert_entity(e) {
                        let _ = exec(&tx, "insert or ignore into memory_entities(memory_id, entity_id) values (?, ?)", &[json!(id), json!(entity_id)]);
                    }
                }
                let with_names = self.search_text(&text, &text_en, &triggers, Some(id));
                let _ = exec(&tx, "update memories set fold = ?, skel = ? where id = ?", &[json!(with_names.fold), json!(with_names.skel), json!(id)]);
            }
        }
        let _ = exec(
            &tx,
            "insert into memory_events(ts, actor, op, target_kind, target_id, before, after, cause) values (?, ?, 'add', 'memory', ?, null, ?, ?)",
            &[
                json!(now),
                json!(actor),
                json!(id.to_string()),
                json!(json!({ "type": memory_type, "text": text, "origin": origin, "status": status, "scope": scope, "pinned": pinned }).to_string()),
                input.get("cause").and_then(Value::as_str).map(|c| json!(c)).unwrap_or(Value::Null),
            ],
        );
        let _ = tx.commit();
        let memory_uid = self.get_memory(id).map(|m| text_of(&m, "uid")).unwrap_or_default();
        json!({ "ok": true, "id": id, "uid": memory_uid })
    }

    fn add_evidence_on(&self, conn: &Connection, memory_id: i64, evidence: &[Value]) {
        for ev in evidence {
            let turn_id = ev.get("turnId").and_then(Value::as_i64);
            let turn = turn_id.and_then(|id| query_one(conn, "select * from turns where id = ?", &[json!(id)]).ok().flatten());
            let session = match &turn {
                Some(t) => t.get("session_id").cloned().unwrap_or(Value::Null),
                None => ev.get("sessionId").cloned().unwrap_or(Value::Null),
            };
            let _ = exec(
                conn,
                "insert into memory_evidence(memory_id, turn_id, session_id, quote, created_at) values (?, ?, ?, ?, ?)",
                &[
                    json!(memory_id),
                    turn.as_ref().and_then(|t| t.get("id")).cloned().unwrap_or(Value::Null),
                    session,
                    json!(clip(&clean(ev.get("quote").and_then(Value::as_str)), 400)),
                    json!(now_ms()),
                ],
            );
        }
    }

    pub fn reinforce(&self, id: i64, evidence: &[Value], source_session: Option<&str>, promote: bool) -> bool {
        let Some(m) = self.get_memory(id) else { return false };
        let mut sessions: HashSet<String> = self
            .q("select distinct session_id from memory_evidence where memory_id = ? and session_id is not null", &[json!(id)])
            .iter()
            .filter_map(|r| r.get("session_id").and_then(Value::as_str).map(str::to_string))
            .collect();
        if let Some(s) = m.get("source_session").and_then(Value::as_str) {
            sessions.insert(s.to_string());
        }
        let before = sessions.len();
        self.add_evidence_on(self.conn(), id, evidence);
        for ev in evidence {
            if let Some(turn) = ev.get("turnId").and_then(Value::as_i64).and_then(|t| self.get_turn(t)) {
                if let Some(s) = turn.get("session_id").and_then(Value::as_str) {
                    sessions.insert(s.to_string());
                }
            }
        }
        if let Some(s) = source_session {
            sessions.insert(s.to_string());
        }
        let session_count = num(&m, "session_count").max(sessions.len() as i64).max(before as i64);
        let status = text_of(&m, "status");
        let should_promote = status == "candidate" && (promote || session_count >= PROMOTE_AFTER_SESSIONS);
        let old_confidence = m.get("confidence").and_then(Value::as_f64).unwrap_or(1.0);
        let confidence = if should_promote { old_confidence.max(0.9) } else { (old_confidence + 0.1).min(0.9) };
        let now = now_ms();
        self.run(
            "update memories set evidence_count = evidence_count + 1, session_count = ?, mentioned_at = ?, confidence = ?, status = ?, updated_at = ? where id = ?",
            &[
                json!(session_count),
                json!(now),
                json!(if text_of(&m, "origin") == "inferred" { confidence } else { old_confidence }),
                json!(if should_promote { "active".to_string() } else { status }),
                json!(now),
                json!(id),
            ],
        );
        if should_promote {
            self.audit("system", "promote", "memory", Some(id), Some(&json!({ "status": "candidate" })), Some(&json!({ "status": "active" })), Some("evidence"));
        }
        true
    }

    pub fn get_memory(&self, id: i64) -> Option<Value> {
        self.q1("select * from memories where id = ? and deleted = 0", &[json!(id)])
    }

    pub fn get_memory_by_uid(&self, uid: &str) -> Option<Value> {
        self.q1("select * from memories where uid = ? and deleted = 0", &[json!(uid)])
    }

    pub fn find_memory_by_short_id(&self, short: &str) -> Option<Value> {
        let s: String = clean(Some(short)).chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if s.chars().count() < 6 {
            return None;
        }
        let like = if s.starts_with("m_") { format!("{s}%") } else { format!("m_{s}%") };
        let rows = self.q("select * from memories where uid like ? and deleted = 0 limit 2", &[json!(like)]);
        if rows.len() == 1 { rows.into_iter().next() } else { None }
    }

    pub fn get_evidence(&self, memory_id: i64) -> Vec<Value> {
        self.q(
            "select ev.*, t.text as turn_text, t.ts as turn_ts, t.speaker as turn_speaker from memory_evidence ev left join turns t on t.id = ev.turn_id where ev.memory_id = ? order by ev.id",
            &[json!(memory_id)],
        )
    }

    fn list_memories_core(
        &self,
        statuses: &[String],
        memory_type: Option<&str>,
        scopes: Option<&[String]>,
        pinned: Option<bool>,
        limit: usize,
        offset: usize,
        order: Option<&str>,
    ) -> Vec<Value> {
        let mut where_parts: Vec<String> = vec!["deleted = 0".to_string()];
        let mut args: Vec<Value> = Vec::new();
        let statuses = if statuses.is_empty() { vec!["active".to_string(), "candidate".to_string()] } else { statuses.to_vec() };
        where_parts.push(format!("status in ({})", vec!["?"; statuses.len()].join(",")));
        args.extend(statuses.iter().map(|s| json!(s)));
        if let Some(t) = memory_type {
            where_parts.push("type = ?".to_string());
            args.push(json!(t));
        }
        if let Some(scopes) = scopes.filter(|s| !s.is_empty()) {
            where_parts.push(format!("scope in ({})", vec!["?"; scopes.len()].join(",")));
            args.extend(scopes.iter().map(|s| json!(s)));
        }
        if let Some(p) = pinned {
            where_parts.push("pinned = ?".to_string());
            args.push(json!(if p { 1 } else { 0 }));
        }
        let order_sql = if order == Some("type") {
            "type, pinned desc, mentioned_at desc"
        } else {
            "pinned desc, mentioned_at desc"
        };
        args.push(json!(limit.min(1000)));
        args.push(json!(offset));
        let sql = format!("select * from memories where {} order by {order_sql} limit ? offset ?", where_parts.join(" and "));
        self.q(&sql, &args)
    }

    pub fn list_memories(&self, filter: &Value) -> Vec<Value> {
        let statuses: Vec<String> = match filter.get("status") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(list)) => list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            _ => vec!["active".to_string(), "candidate".to_string()],
        };
        let scopes: Option<Vec<String>> = filter
            .get("scopes")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect());
        let pinned = filter.get("pinned").and_then(Value::as_bool);
        let limit = filter.get("limit").and_then(Value::as_u64).unwrap_or(200) as usize;
        let offset = filter.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        self.list_memories_core(
            &statuses,
            filter.get("type").and_then(Value::as_str),
            scopes.as_deref(),
            pinned,
            limit,
            offset,
            filter.get("order").and_then(Value::as_str),
        )
    }

    pub fn update_memory(&self, id: i64, patch: &Value, actor: &str) -> Value {
        let Some(m) = self.get_memory(id) else { return json!({ "ok": false, "reason": "not_found" }) };
        let text = match patch.get("text") {
            Some(Value::String(_)) => redact_secrets(&clean(patch.get("text").and_then(Value::as_str))).text,
            _ => text_of(&m, "text_original"),
        };
        if text.is_empty() {
            return json!({ "ok": false, "reason": "empty" });
        }
        if patch.get("text").is_some() && text.chars().count() > config::limits::MEMORY_MAX_CHARS {
            return json!({ "ok": false, "reason": "too_long" });
        }
        let text_en = match patch.get("textEn") {
            Some(Value::String(_)) => clip(&clean(patch.get("textEn").and_then(Value::as_str)), config::limits::MEMORY_MAX_CHARS),
            _ => text_of(&m, "text_en"),
        };
        let triggers: Vec<String> = match patch.get("triggers") {
            Some(Value::Array(list)) => norm_triggers(list),
            _ => parse_json(&text_of(&m, "triggers"), json!([]))
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
        };
        let memory_type = patch
            .get("type")
            .and_then(Value::as_str)
            .filter(|t| config::MEMORY_TYPES.contains(t))
            .map(str::to_string)
            .unwrap_or_else(|| text_of(&m, "type"));
        let sensitivity = match patch.get("sensitivity").and_then(Value::as_str) {
            Some("sensitive") => "sensitive".to_string(),
            Some("normal") => "normal".to_string(),
            _ => text_of(&m, "sensitivity"),
        };
        let scope = match patch.get("scope").and_then(Value::as_str) {
            Some(s) => {
                let c = clean(Some(s));
                if c.is_empty() { "user".to_string() } else { c }
            }
            None => text_of(&m, "scope"),
        };
        let norm = self.search_text(&text, &text_en, &triggers, Some(id));
        let is_user = actor == "user";
        self.run(
            "update memories set text_original = ?, text_en = ?, fold = ?, skel = ?, type = ?, triggers = ?, sensitivity = ?, scope = ?, content_hash = ?, updated_at = ?, origin = case when ? then 'manual' else origin end, status = case when ? and status = 'candidate' then 'active' else status end, confidence = case when ? then 1.0 else confidence end where id = ?",
            &[
                json!(text), json!(text_en), json!(norm.fold), json!(norm.skel), json!(memory_type),
                json!(Value::Array(triggers.iter().map(|t| json!(t)).collect())), json!(sensitivity), json!(scope),
                json!(content_hash(&text)), json!(now_ms()),
                json!(if is_user { 1 } else { 0 }), json!(if is_user { 1 } else { 0 }), json!(if is_user { 1 } else { 0 }),
                json!(id),
            ],
        );
        self.audit(
            actor,
            "update",
            "memory",
            Some(id),
            Some(&json!({ "text": text_of(&m, "text_original"), "type": text_of(&m, "type"), "triggers": text_of(&m, "triggers") })),
            Some(&json!({ "text": text.clone(), "type": memory_type, "triggers": triggers })),
            Some("edit"),
        );
        json!({ "ok": true, "id": id })
    }

    pub fn set_pinned(&self, id: i64, pinned: bool, actor: &str) -> Value {
        let Some(m) = self.get_memory(id) else { return json!({ "ok": false, "reason": "not_found" }) };
        let was = num(&m, "pinned") != 0;
        if was == pinned {
            return json!({ "ok": true });
        }
        if pinned {
            if text_of(&m, "status") != "active" {
                return json!({ "ok": false, "reason": "not_active" });
            }
            if let Some(reason) = self.pin_room(text_of(&m, "text_original").chars().count()) {
                return json!({ "ok": false, "reason": reason });
            }
        }
        self.run("update memories set pinned = ?, updated_at = ? where id = ?", &[json!(if pinned { 1 } else { 0 }), json!(now_ms()), json!(id)]);
        self.audit(actor, if pinned { "pin" } else { "unpin" }, "memory", Some(id), None, None, None);
        json!({ "ok": true })
    }

    pub fn forget_memory(&self, id: i64, hard: bool, actor: &str, cause: &str) -> Value {
        let Some(m) = self.get_memory(id) else { return json!({ "ok": false, "reason": "not_found" }) };
        let now = now_ms();
        let tx = match self.conn().unchecked_transaction() {
            Ok(tx) => tx,
            Err(_) => return json!({ "ok": false, "reason": "db" }),
        };
        let hash = text_of(&m, "content_hash");
        let _ = exec(
            &tx,
            "insert or ignore into tombstones(content_hash, created_at, note) values (?, ?, ?)",
            &[json!(hash), json!(now), json!(if hard { "hard" } else { "soft" })],
        );
        if !hard {
            let turn_ids: Vec<i64> = self
                .get_evidence(id)
                .iter()
                .filter_map(|ev| ev.get("turn_id").and_then(Value::as_i64))
                .collect();
            for turn_id in turn_ids {
                let _ = exec(&tx, "update turns set flags = flags | ? where id = ?", &[json!(turn_flags::FORGOTTEN), json!(turn_id)]);
            }
            let _ = exec(
                &tx,
                "update memories set status = 'retracted', pinned = 0, valid_to = ?, updated_at = ? where id = ?",
                &[json!(now), json!(now), json!(id)],
            );
            let _ = exec(
                &tx,
                "insert into memory_events(ts, actor, op, target_kind, target_id, before, after, cause) values (?, ?, 'forget', 'memory', ?, ?, ?, ?)",
                &[
                    json!(now), json!(actor), json!(id.to_string()),
                    json!(json!({ "text": text_of(&m, "text_original") }).to_string()),
                    json!(json!({ "status": "retracted" }).to_string()),
                    json!(cause),
                ],
            );
            let _ = tx.commit();
            return json!({ "ok": true, "hard": false });
        }
        for ev in self.get_evidence(id) {
            let (Some(turn_id), Some(quote)) = (ev.get("turn_id").and_then(Value::as_i64), ev.get("quote").and_then(Value::as_str).filter(|q| !q.is_empty())) else { continue };
            self.redact_in_turn(turn_id, quote);
        }
        let _ = exec(&tx, "delete from memories where id = ?", &[json!(id)]);
        let _ = exec(
            &tx,
            "insert into memory_events(ts, actor, op, target_kind, target_id, before, after, cause) values (?, ?, 'hard_forget', 'memory', ?, null, null, ?)",
            &[json!(now), json!(actor), json!(id.to_string()), json!(cause)],
        );
        let _ = tx.commit();
        json!({ "ok": true, "hard": true })
    }

    pub fn hide_turns(&self, turn_ids: &[i64]) -> usize {
        for id in turn_ids {
            self.run("update turns set flags = flags | ? where id = ?", &[json!(turn_flags::FORGOTTEN), json!(id)]);
        }
        turn_ids.len()
    }

    fn redact_in_turn(&self, turn_id: i64, quote: &str) -> bool {
        let Some(turn) = self.get_turn(turn_id) else { return false };
        let text = redact_quote_in_turn(&text_of(&turn, "text"), quote);
        let norm = normalize_for_search(&text);
        self.run(
            "update turns set text = ?, fold = ?, skel = ?, flags = flags | ? where id = ?",
            &[json!(text), json!(norm.fold), json!(norm.skel), json!(turn_flags::REDACTED), json!(turn_id)],
        );
        true
    }

    pub fn is_tombstoned(&self, hash: &str) -> bool {
        self.q1("select 1 from tombstones where content_hash = ?", &[json!(hash)]).is_some()
    }

    pub fn mark_used(&self, ids: &[i64], mind: &str, useful: bool) {
        let now = now_ms();
        let Ok(tx) = self.conn().unchecked_transaction() else { return };
        for id in ids {
            let _ = exec(
                &tx,
                "insert into access_log(memory_id, ts, mind, useful) values (?, ?, ?, ?)",
                &[json!(id), json!(now), json!(mind), json!(if useful { 1 } else { 0 })],
            );
            if useful {
                let _ = exec(&tx, "update memories set useful_count = useful_count + 1, last_used_at = ? where id = ?", &[json!(now), json!(id)]);
            }
        }
        let _ = tx.commit();
    }

    pub fn activation_times(&self, memory_id: i64, limit: usize) -> Vec<i64> {
        self.q("select ts from access_log where memory_id = ? and useful = 1 order by ts desc limit ?", &[json!(memory_id), json!(limit)])
            .iter()
            .filter_map(|r| r.get("ts").and_then(Value::as_i64))
            .collect()
    }

    // ── intentions ────────────────────────────────────────────────────────

    pub fn add_intention(&self, input: &Value) -> Value {
        let what = clip(&redact_secrets(&clean(input.get("what").and_then(Value::as_str))).text, 300);
        if what.is_empty() {
            return json!({ "ok": false, "reason": "empty" });
        }
        let hash = content_hash(&what);
        if let Some(dup) = self.q1(
            "select id from intentions where content_hash = ? and status = 'open' limit 1",
            &[json!(hash)],
        ) {
            let id = num(&dup, "id");
            return json!({ "ok": true, "id": id, "duplicateOf": id });
        }
        let now = now_ms();
        let cue_type = input
            .get("cueType")
            .and_then(Value::as_str)
            .filter(|c| matches!(*c, "time" | "event" | "context"))
            .unwrap_or("time");
        let confidence = input.get("confidence").and_then(Value::as_f64).unwrap_or(1.0);
        let scope = {
            let s = clean(input.get("scope").and_then(Value::as_str));
            if s.is_empty() { "user".to_string() } else { s }
        };
        let args = [
            json!(uid("i")),
            json!(what),
            json!(clip(&clean(input.get("whatEn").and_then(Value::as_str)), 300)),
            input.get("whoFor").and_then(Value::as_str).map(|w| json!(clip(&clean(Some(w)), 80))).unwrap_or(Value::Null),
            json!(cue_type),
            input.get("cueText").and_then(Value::as_str).map(|c| json!(clip(&clean(Some(c)), 200))).unwrap_or(Value::Null),
            input.get("dueTs").and_then(Value::as_i64).filter(|n| *n != 0).map(|n| json!(n)).unwrap_or(Value::Null),
            input.get("expiryTs").and_then(Value::as_i64).filter(|n| *n != 0).map(|n| json!(n)).unwrap_or(Value::Null),
            input.get("sourceTurn").and_then(Value::as_i64).filter(|n| *n != 0).map(|n| json!(n)).unwrap_or(Value::Null),
            input.get("sourceSession").and_then(Value::as_str).map(|s| json!(s)).unwrap_or(Value::Null),
            json!(clip(&clean(input.get("quote").and_then(Value::as_str)), 400)),
            json!(confidence),
            json!(input.get("createdBy").and_then(Value::as_str).unwrap_or("system")),
            input.get("characterId").and_then(Value::as_str).map(|c| json!(c)).unwrap_or(Value::Null),
            json!(scope),
            json!(now),
            json!(hash),
        ];
        if exec(
            self.conn(),
            "insert into intentions(uid, what, what_en, who_for, cue_type, cue_text, due_ts, expiry_ts, source_turn, source_session, quote, confidence, created_by, character_id, scope, created_at, content_hash) values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &args,
        )
        .is_err()
        {
            return json!({ "ok": false, "reason": "db" });
        }
        let id = self.conn().last_insert_rowid();
        let actor = input.get("actor").and_then(Value::as_str).or_else(|| input.get("createdBy").and_then(Value::as_str)).unwrap_or("system");
        self.audit(actor, "add", "intention", Some(id), None, Some(&json!({ "what": what, "due": input.get("dueTs").cloned().unwrap_or(Value::Null) })), input.get("cause").and_then(Value::as_str));
        json!({ "ok": true, "id": id })
    }

    pub fn get_intention(&self, id: i64) -> Option<Value> {
        self.q1("select * from intentions where id = ?", &[json!(id)])
    }

    pub fn find_intention_by_short_id(&self, short: &str) -> Option<Value> {
        let s: String = clean(Some(short)).chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if s.chars().count() < 6 {
            return None;
        }
        let like = if s.starts_with("i_") { format!("{s}%") } else { format!("i_{s}%") };
        let rows = self.q("select * from intentions where uid like ? limit 2", &[json!(like)]);
        if rows.len() == 1 { rows.into_iter().next() } else { None }
    }

    pub fn intentions_from_session(&self, session_key: &str, created_by: &str) -> Vec<Value> {
        self.q("select * from intentions where source_session = ? and created_by = ? order by id", &[json!(session_key), json!(created_by)])
    }

    pub fn intentions_by_status(&self, status: &str, limit: usize) -> Vec<Value> {
        self.q("select * from intentions where status = ? order by coalesce(due_ts, created_at) limit ?", &[json!(status), json!(limit)])
    }

    pub fn list_intentions(&self, filter: &Value) -> Vec<Value> {
        let status = filter.get("status").and_then(Value::as_str).unwrap_or("open");
        let limit = filter.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
        self.intentions_by_status(status, limit)
    }

    pub fn due_intentions(&self, now: i64, ahead_ms: i64, scopes: &[String]) -> Vec<Value> {
        if scopes.is_empty() {
            return Vec::new();
        }
        let marks = vec!["?"; scopes.len()].join(",");
        let sql = format!(
            "select * from intentions where status = 'open' and due_ts is not null and due_ts <= ? and (expiry_ts is null or expiry_ts > ?) and scope in ({marks}) order by due_ts"
        );
        let mut args = vec![json!(now + ahead_ms), json!(now)];
        args.extend(scopes.iter().map(|s| json!(s)));
        self.q(&sql, &args)
    }

    pub fn resolve_intention(&self, id: i64, status: &str, actor: &str, cause: &str) -> Value {
        if !matches!(status, "done" | "dismissed" | "expired" | "open") {
            return json!({ "ok": false, "reason": "bad_status" });
        }
        let Some(row) = self.get_intention(id) else { return json!({ "ok": false, "reason": "not_found" }) };
        let before = text_of(&row, "status");
        self.run(
            "update intentions set status = ?, resolved_at = ? where id = ?",
            &[json!(status), if status == "open" { Value::Null } else { json!(now_ms()) }, json!(id)],
        );
        self.audit(actor, status, "intention", Some(id), Some(&json!({ "status": before })), Some(&json!({ "status": status })), Some(cause));
        json!({ "ok": true })
    }

    pub fn mark_intention_surfaced(&self, id: i64) {
        self.run("update intentions set last_surfaced_at = ?, surfaced_count = surfaced_count + 1 where id = ?", &[json!(now_ms()), json!(id)]);
    }

    pub fn expire_intentions(&self, now: i64) -> i64 {
        self.run(
            "update intentions set status = 'expired', resolved_at = ? where status = 'open' and expiry_ts is not null and expiry_ts <= ?",
            &[json!(now), json!(now)],
        ) as i64
    }

    // ── character events ─────────────────────────────────────────────────

    pub fn add_character_event(&self, input: &Value) -> Value {
        let character_id = clean(input.get("characterId").and_then(Value::as_str));
        let kind = clean(input.get("kind").and_then(Value::as_str));
        if character_id.is_empty() || kind.is_empty() || self.is_paused() {
            return json!({ "ok": false });
        }
        let text = clip(&redact_secrets(input.get("text").and_then(Value::as_str).unwrap_or("").trim()).text, 2000);
        let meta = clip(&input.get("meta").cloned().unwrap_or(json!({})).to_string(), 2000);
        let ts = input.get("ts").and_then(Value::as_i64).filter(|n| *n > 0).unwrap_or_else(now_ms);
        let changes = self.run(
            "insert or ignore into character_events(ts, character_id, kind, text, meta, screen_derived, session_id, source_ref) values (?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                json!(ts),
                json!(clip(&character_id, 80)),
                json!(clip(&kind, 40)),
                json!(text),
                json!(meta),
                json!(if input.get("screenDerived").and_then(Value::as_bool).unwrap_or(false) { 1 } else { 0 }),
                input.get("sessionId").and_then(Value::as_str).map(|s| json!(s)).unwrap_or(Value::Null),
                input.get("sourceRef").and_then(Value::as_str).map(|r| json!(clip(&clean(Some(r)), 200))).unwrap_or(Value::Null),
            ],
        );
        json!({ "ok": true, "added": changes > 0 })
    }

    pub fn list_character_events(&self, filter: &Value) -> Vec<Value> {
        let character_id = filter.get("characterId").and_then(Value::as_str).unwrap_or("");
        let since = filter.get("since").and_then(Value::as_i64).unwrap_or(0);
        let limit = filter.get("limit").and_then(Value::as_u64).unwrap_or(200);
        let kinds: Option<Vec<String>> = filter
            .get("kinds")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect());
        match kinds.filter(|k| !k.is_empty()) {
            Some(kinds) => {
                let marks = vec!["?"; kinds.len()].join(",");
                let sql = format!(
                    "select * from character_events where character_id = ? and ts >= ? and kind in ({marks}) order by ts desc limit ?"
                );
                let mut args = vec![json!(character_id), json!(since)];
                args.extend(kinds.iter().map(|k| json!(k)));
                args.push(json!(limit));
                self.q(&sql, &args)
            }
            None => self.q(
                "select * from character_events where character_id = ? and ts >= ? order by ts desc limit ?",
                &[json!(character_id), json!(since), json!(limit)],
            ),
        }
    }

    // ── episodes ─────────────────────────────────────────────────────────

    pub fn add_episode(&self, input: &Value) -> i64 {
        let title = {
            let t = clip(&clean(input.get("title").and_then(Value::as_str)), 160);
            if t.is_empty() { "Conversation".to_string() } else { t }
        };
        let summary = clip(&clean(input.get("summaryEn").and_then(Value::as_str)), 1200);
        let norm = normalize_for_search(&format!("{title} {summary}"));
        let salience = input.get("salience").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 1.0);
        let _ = self.run(
            "insert into episodes(uid, session_id, channel, character_id, first_turn, last_turn, start_ts, end_ts, title, summary_en, fold, skel, mood, salience, digest_version, created_at) values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                json!(uid("ep")),
                input.get("sessionKey").cloned().unwrap_or(Value::Null),
                input.get("channel").cloned().unwrap_or(Value::Null),
                input.get("characterId").cloned().unwrap_or(Value::Null),
                input.get("firstTurn").cloned().unwrap_or(Value::Null),
                input.get("lastTurn").cloned().unwrap_or(Value::Null),
                input.get("startTs").cloned().unwrap_or(Value::Null),
                input.get("endTs").cloned().unwrap_or(Value::Null),
                json!(title),
                json!(summary),
                json!(norm.fold),
                json!(norm.skel),
                input.get("mood").and_then(Value::as_str).map(|m| json!(clip(&clean(Some(m)), 40))).unwrap_or(Value::Null),
                json!(salience),
                input.get("digestVersion").and_then(Value::as_str).map(|v| json!(v)).unwrap_or(Value::Null),
                json!(now_ms()),
            ],
        );
        self.conn().last_insert_rowid()
    }

    pub fn get_episode(&self, id: i64) -> Option<Value> {
        self.q1("select * from episodes where id = ?", &[json!(id)])
    }

    pub fn recent_episodes(&self, limit: usize, character_id: Option<&str>, channel: Option<&str>) -> Vec<Value> {
        let mut where_parts: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        if let Some(id) = character_id.filter(|s| !s.is_empty()) {
            where_parts.push("character_id = ?".to_string());
            args.push(json!(id));
        }
        if let Some(c) = channel.filter(|s| !s.is_empty()) {
            where_parts.push("channel = ?".to_string());
            args.push(json!(c));
        }
        args.push(json!(limit));
        let sql = format!(
            "select * from episodes {} order by end_ts desc limit ?",
            if where_parts.is_empty() { String::new() } else { format!("where {}", where_parts.join(" and ")) }
        );
        self.q(&sql, &args)
    }

    // ── counts and export ────────────────────────────────────────────────

    fn count(&self, sql: &str) -> i64 {
        self.q1(sql, &[]).map(|r| num(&r, "n")).unwrap_or(0)
    }

    pub fn stats(&self) -> Value {
        json!({
            "turns": self.count("select count(*) as n from turns"),
            "sessions": self.count("select count(*) as n from sessions"),
            "memories": self.count("select count(*) as n from memories where deleted = 0 and status = 'active'"),
            "candidates": self.count("select count(*) as n from memories where deleted = 0 and status = 'candidate'"),
            "pinned": self.count("select count(*) as n from memories where deleted = 0 and status = 'active' and pinned = 1"),
            "episodes": self.count("select count(*) as n from episodes"),
            "openIntentions": self.count("select count(*) as n from intentions where status = 'open'"),
            "characterEvents": self.count("select count(*) as n from character_events"),
            "firstTurnAt": self.q1("select min(ts) as n from turns", &[]).and_then(|r| r.get("n").and_then(Value::as_i64)),
            "lastTurnAt": self.q1("select max(ts) as n from turns", &[]).and_then(|r| r.get("n").and_then(Value::as_i64)),
            "paused": self.is_paused(),
        })
    }

    pub fn export_all(&self, now: i64) -> Value {
        json!({
            "exported_at": iso_utc(now),
            "stats": self.stats(),
            "memories": self.q("select uid, type, text_original, text_en, origin, status, scope, sensitivity, pinned, triggers, confidence, evidence_count, event_start, mentioned_at, valid_to from memories where deleted = 0 order by id", &[]),
            "intentions": self.q("select uid, what, who_for, due_ts, status, created_at from intentions order by id", &[]),
            "episodes": self.q("select uid, session_id, title, summary_en, start_ts, end_ts from episodes order by id", &[]),
            "sessions": self.q("select id, channel, character_id, started_at, last_turn_at, turn_count from sessions order by started_at", &[]),
            "turns": self.q("select session_id, ts, speaker, character_id, text from turns order by id", &[]),
        })
    }
}

// ── context.rs's data needs, served from the same SQLite store ─────────────

impl MemorySource for MemoryStore {
    fn now(&self) -> i64 {
        now_ms()
    }

    fn is_paused(&self) -> bool {
        MemoryStore::is_paused(self)
    }

    fn list_memories(&self, filter: &MemoryFilter) -> Vec<Value> {
        self.list_memories_core(
            &filter.statuses,
            None,
            filter.scopes.as_deref(),
            filter.pinned,
            filter.limit,
            filter.offset,
            filter.order.as_deref(),
        )
    }

    fn list_intentions(&self, status: &str, limit: usize) -> Vec<Value> {
        self.intentions_by_status(status, limit)
    }

    fn list_sessions(&self, limit: usize) -> Vec<Value> {
        self.q("select * from sessions order by last_turn_at desc limit ?", &[json!(limit)])
    }

    fn episodes_for_session(&self, session_id: &str, limit: usize) -> Vec<Value> {
        self.q("select * from episodes where session_id = ? order by start_ts limit ?", &[json!(session_id), json!(limit)])
    }

    fn recent_turns_for_session(&self, session_id: &str, limit: usize) -> Vec<Value> {
        self.q("select * from turns where session_id = ? order by id desc limit ?", &[json!(session_id), json!(limit)])
    }

    fn due_intentions(&self, now: i64, ahead_ms: i64, scopes: &[String]) -> Vec<Value> {
        MemoryStore::due_intentions(self, now, ahead_ms, scopes)
    }
}
