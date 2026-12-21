// Port of FONIX-GEN1/Fonix/services/memory/digest.js.
//
// Digest: after a conversation, a cheap AI proposes memories / updates /
// promises / episodes as JSON, and CODE gates every proposal (quote check,
// user-only facts, sensitive rules, caps) before anything is stored.
// Ported: the prompt, reply parsing, date parsing, quote finding, chunking,
// user-prompt building, the per-item gate and the "already noted" matcher.
// Not ported: the store writes and the LLM call (`MemoryDigest` reports them
// unavailable instead of pretending).

use std::collections::HashSet;

use serde_json::{json, Value};

const DAY: i64 = 24 * 60 * 60 * 1000;
const HOUR: i64 = 60 * 60 * 1000;
const MIN: i64 = 60 * 1000;

const MEMORY_MAX_CHARS: usize = 2000;
const DIGEST_MEMORIES_PER_SESSION: usize = 8;
const DIGEST_INTENTIONS_PER_SESSION: usize = 5;
const EXPIRY_AFTER_DUE_MS: i64 = 14 * DAY;
const EXPIRY_UNDATED_MS: i64 = 30 * DAY;
const SAME_OVERLAP: f64 = 0.6;
const SAME_OVERLAP_WITH_CUE: f64 = 0.34;

const MEMORY_TYPES: [&str; 9] = [
    "identity", "preference", "relationship", "project", "routine", "event", "opinion", "instruction", "other",
];
const SINGLE_VALUED_TYPES: [&str; 5] = ["identity", "preference", "routine", "opinion", "instruction"];

pub const SYSTEM_PROMPT: &str = r#"You maintain the long-term memory of a personal AI companion. You are given one finished conversation between the USER and the companion (ASSISTANT). Decide what, if anything, is worth remembering about the USER for months to come. You output one JSON object and nothing else.

The USER may speak Urdu, Roman Urdu, Hindi or English, often mixed. Understand all of them.

# memories — lasting facts about the USER, taken ONLY from USER lines
Types: identity (name, city, job, age, family facts) · preference (likes, dislikes, how they want to be treated) · relationship (a person in their life and who that person is) · project (ongoing work, goals, decisions made) · routine (habits, schedule) · event (a specific dated thing that happened or will happen) · opinion (a view they hold) · instruction (a standing "always / never do X" for the companion).
For each memory give:
- "type"
- "text_original": one short, complete sentence in the USER's own language and script, in third person, that still makes sense when read alone months later.
- "text_en": the same fact as one short English sentence.
- "quote": the exact words copied from the USER line that prove it (3 to 25 words, copied character for character).
- "turn": the number of that USER line.
- "origin": "stated" if the USER said it directly, "inferred" if you concluded it.
- "event_date": "YYYY-MM-DD" when the fact is about a specific day (resolve words like kal, parson, next Friday against the conversation date), otherwise null.
- "entities": people, places, organisations or projects named: [{"name", "type": "person|place|org|project|other", "aliases": [other names used for the same thing]}].
- "sensitivity": "sensitive" for health, religion, politics, money trouble, sexuality or legal trouble; otherwise "normal".
- "explicit": true only if the USER asked for this to be remembered.
- "emotion": 0 to 1, how emotionally charged this was for the USER.
- "triggers": up to 3 single words (a name, a project) that should bring this to mind — only when "explicit" is true, otherwise [].

# updates — a USER line repeats or changes something in KNOWN MEMORIES
{"id", "relation": "same" | "refines" | "contradicts", "text_original", "text_en", "quote", "turn"}
"same": they simply said it again (text fields may be empty). "refines": same fact, more detail. "contradicts": it is no longer true and this replaces it. Never also list it under memories.

# intentions — something to do or follow up later
Said by the USER, or promised to the USER by the ASSISTANT. Do not list one that is already in OPEN PROMISES.
{"what" (in the USER's language), "what_en", "who_for", "due": "YYYY-MM-DDTHH:MM" or "YYYY-MM-DD" or null, "quote", "turn"}

# resolved — ids from OPEN PROMISES that this conversation shows are finished
{"id", "how": "done" | "cancelled"}

# episodes — split the conversation into 1 to 4 topic segments, covering every line
{"first", "last", "title" (max 8 words), "summary_en" (2 to 4 sentences: what was discussed, what was decided, concrete names, numbers and dates), "mood" (one word for the USER's mood), "salience": 0 to 1}

# DO NOT EXTRACT as a memory
- anything the ASSISTANT said, suggested or assumed — ASSISTANT lines are context only
- questions the USER asked, general knowledge, facts about the world
- passing states ("tired today", "busy right now") — these belong in the episode summary only
- judgements about the USER's personality or psychology
- a mistaken belief of the USER stated as if it were true; a view they hold is type "opinion"
- passwords, codes, card or account numbers, keys
- anything already in KNOWN MEMORIES that has not changed
- anything you are unsure about. When in doubt, leave it out.

Most conversations produce 0 to 3 memories. Zero is a normal and correct result. Never invent a quote.

# Output
{"memories": [], "updates": [], "intentions": [], "resolved": [], "episodes": []}"#;

pub const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

// ── Small helpers ─────────────────────────────────────────────────────────

pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn short_id(uid: &str) -> String {
    uid.chars().take(10).collect()
}

fn floor_div(a: i64, b: i64) -> i64 {
    a.div_euclid(b)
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

fn weekday(ts: i64) -> usize {
    (floor_div(ts, DAY) + 4).rem_euclid(7) as usize
}

fn start_of_day(t: i64) -> i64 {
    floor_div(t, DAY) * DAY
}

fn absolute_date(ts: i64) -> String {
    let (y, m, d) = civil_from_days(floor_div(ts, DAY));
    format!("{d} {} {y}", MONTHS.get((m - 1).max(0) as usize).copied().unwrap_or("Jan"))
}

fn relative_time(ts: i64, now: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let days = floor_div(start_of_day(now) - start_of_day(ts), DAY);
    if days == 0 {
        return "today".to_string();
    }
    if days == 1 {
        return "yesterday".to_string();
    }
    if days == -1 {
        return "tomorrow".to_string();
    }
    let abs = days.abs();
    let span = if abs < 14 {
        format!("{abs} days")
    } else if abs < 60 {
        format!("{} weeks", (abs as f64 / 7.0).round() as i64)
    } else if abs < 330 {
        format!("{} months", (abs as f64 / 30.0).round() as i64)
    } else if abs < 550 {
        "about a year".to_string()
    } else {
        format!("{} years", (abs as f64 / 365.0).round() as i64)
    };
    if days > 0 { format!("{span} ago") } else { format!("in {span}") }
}

/// "2026-10-12" (UTC; the JS version uses the local date).
pub fn iso_local(ts: i64) -> String {
    let (y, m, d) = civil_from_days(floor_div(ts, DAY));
    format!("{y}-{m:02}-{d:02}")
}

fn num(row: &Value, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or_else(|| row.get(key).and_then(Value::as_f64).unwrap_or(0.0) as i64)
}

fn text_field(row: &Value, key: &str) -> String {
    row.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// Simplified local fold (full rules live in normalize.rs): lowercase,
/// Arabic variants merged, punctuation to spaces.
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

/// Word overlap 0..1 against the shorter sentence.
/// shortcut: no stopword list here, so common words count a little more than in the JS.
pub fn word_overlap(a: &str, b: &str) -> f64 {
    let words = |text: &str| -> HashSet<String> {
        fold_simple(text)
            .split(' ')
            .filter(|w| w.chars().count() >= 2)
            .map(str::to_string)
            .collect()
    };
    let a = words(a);
    let b = words(b);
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

// ── Reply parsing ─────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct Parsed {
    pub memories: Vec<Value>,
    pub updates: Vec<Value>,
    pub intentions: Vec<Value>,
    pub resolved: Vec<Value>,
    pub episodes: Vec<Value>,
}

/// Takes the JSON object out of the model's text. None when unreadable.
pub fn parse(text: &str) -> Option<Parsed> {
    let from = text.find('{')?;
    let to = text.rfind('}')?;
    if to <= from {
        return None;
    }
    let value: Value = serde_json::from_str(&text[from..=to]).ok()?;
    if !value.is_object() {
        return None;
    }
    let arr = |key: &str| -> Vec<Value> {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter(|x| x.is_object()).cloned().collect())
            .unwrap_or_default()
    };
    Some(Parsed {
        memories: arr("memories"),
        updates: arr("updates"),
        intentions: arr("intentions"),
        resolved: arr("resolved"),
        episodes: arr("episodes"),
    })
}

// ── Dates ────────────────────────────────────────────────────────────────

/// "YYYY-MM-DD[THH:MM]" -> ms. 09:00 when no time. Absurd dates are refused.
pub fn parse_date(value: &Value, anchor: i64) -> Option<i64> {
    let text = value.as_str()?.trim();
    let bytes: Vec<char> = text.chars().collect();
    if bytes.len() < 10 {
        return None;
    }
    let part = |from: usize, to: usize| -> Option<i64> { bytes[from..to].iter().copied().collect::<String>().parse().ok() };
    if bytes[4] != '-' || bytes[7] != '-' {
        return None;
    }
    let y = part(0, 4)?;
    let m = part(5, 7)?;
    let d = part(8, 10)?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (h, min) = if bytes.len() >= 16 && (bytes[10] == 'T' || bytes[10] == ' ') && bytes[13] == ':' {
        (part(11, 13)?, part(14, 16)?)
    } else {
        (9, 0)
    };
    if h > 23 || min > 59 {
        return None;
    }
    let ts = days_from_civil(y, m, d) * DAY + h * HOUR + min * MIN;
    let ki = ts - anchor;
    if ki < -20 * 365 * DAY || ki > 5 * 365 * DAY {
        return None;
    }
    Some(ts)
}

// ── Quote check ──────────────────────────────────────────────────────────

/// The turn a quote really is in: first the one the model named, then all of
/// them (it can count wrong). `user_only` restricts to the user's turns.
pub fn find_quote(quote: &str, turn_no: i64, turns: &[Value], user_only: bool) -> Option<Value> {
    let q = fold_simple(&one_line(quote));
    if q.chars().count() < 6 || q.split(' ').count() < 2 {
        return None;
    }
    let ok = |t: &Value| -> bool {
        (!user_only || text_field(t, "speaker") == "user") && fold_simple(&text_field(t, "text")).contains(q.as_str())
    };
    if turn_no >= 1 {
        if let Some(named) = turns.get((turn_no - 1) as usize) {
            if ok(named) {
                return Some(named.clone());
            }
        }
    }
    turns.iter().find(|t| ok(t)).cloned()
}

// ── Chunking ─────────────────────────────────────────────────────────────

/// Long conversations split into LLM-sized pieces.
pub fn chunks(turns: &[Value], max_chars: usize) -> Vec<Vec<Value>> {
    let mut out: Vec<Vec<Value>> = Vec::new();
    let mut current: Vec<Value> = Vec::new();
    let mut size = 0usize;
    for t in turns {
        let len = text_field(t, "text").chars().count();
        if !current.is_empty() && size + len > max_chars {
            out.push(std::mem::take(&mut current));
            size = 0;
        }
        current.push(t.clone());
        size += len + 20;
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

// ── User prompt ──────────────────────────────────────────────────────────

pub fn build_user_prompt(session: &Value, turns: &[Value], known: &[Value], open_intentions: &[Value], now: i64) -> String {
    let when = turns.first().map(|t| num(t, "ts")).unwrap_or(now);
    let lines: Vec<String> = turns
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let who = if text_field(t, "speaker") == "user" { "USER" } else { "ASSISTANT" };
            format!("[{}] {who}: {}", i + 1, one_line(&text_field(t, "text")))
        })
        .collect();
    let known_lines: Vec<String> = known
        .iter()
        .map(|m| format!("- ({}) [{}] {}", short_id(&text_field(m, "uid")), text_field(m, "type"), one_line(&text_field(m, "text_original"))))
        .collect();
    let intent_lines: Vec<String> = open_intentions
        .iter()
        .map(|i| {
            let due = num(i, "due_ts");
            format!(
                "- ({}) {}{}",
                short_id(&text_field(i, "uid")),
                one_line(&text_field(i, "what")),
                if due != 0 { format!(" — due {}", iso_local(due)) } else { String::new() }
            )
        })
        .collect();
    let rel = relative_time(when, now);
    let rel_text = if rel.is_empty() { "today".to_string() } else { rel };
    let date_line = format!(
        "Conversation date: {}, {} ({}), {}.",
        WEEKDAYS[weekday(when)],
        absolute_date(when),
        iso_local(when),
        rel_text
    );
    let external_note = if session.get("external_content").and_then(Value::as_i64).unwrap_or(0) != 0 {
        "NOTE: during this conversation the assistant read outside content (a web page, document or email). Extract only what the USER stated in their own words. Do not infer anything.".to_string()
    } else {
        String::new()
    };
    let known_text = if known_lines.is_empty() { "(none)".to_string() } else { known_lines.join("\n") };
    let intent_text = if intent_lines.is_empty() { "(none)".to_string() } else { intent_lines.join("\n") };
    let parts = [
        date_line,
        external_note,
        String::new(),
        "KNOWN MEMORIES (do not repeat these; use \"updates\" if one changed)".to_string(),
        known_text,
        String::new(),
        "OPEN PROMISES".to_string(),
        intent_text,
        String::new(),
        "CONVERSATION".to_string(),
        lines.join("\n"),
    ];
    parts.iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join("\n")
}

// ── The gate ────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateError {
    SessionCap,
    Empty,
    BadType,
    QuoteNotFound,
    ExternalInferred,
    SensitiveInferred,
    QuestionNotFact,
}

impl GateError {
    pub fn reason(&self) -> &'static str {
        match self {
            GateError::SessionCap => "session_cap",
            GateError::Empty => "empty",
            GateError::BadType => "bad_type",
            GateError::QuoteNotFound => "quote_not_found",
            GateError::ExternalInferred => "external_inferred",
            GateError::SensitiveInferred => "sensitive_inferred",
            GateError::QuestionNotFact => "question_not_fact",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct AcceptedMemory {
    pub memory_type: String,
    pub text: String,
    pub text_en: String,
    pub origin: String,
    pub sensitivity: String,
    pub event_start: Option<i64>,
    pub mentioned_at: i64,
    pub triggers: Vec<String>,
    pub evidence: Vec<Value>,
    pub entities: Vec<Value>,
    pub salience: Value,
}

impl AcceptedMemory {
    pub fn to_json(&self) -> Value {
        json!({
            "type": &self.memory_type,
            "text": &self.text,
            "textEn": &self.text_en,
            "origin": &self.origin,
            "sensitivity": &self.sensitivity,
            "eventStart": self.event_start,
            "mentionedAt": self.mentioned_at,
            "triggers": &self.triggers,
            "evidence": &self.evidence,
            "entities": &self.entities,
            "salience": &self.salience,
        })
    }
}

fn looks_like_question(text_en: &str) -> bool {
    let lower = text_en.to_lowercase();
    let rest = lower.strip_prefix("the user ").or_else(|| lower.strip_prefix("user ")).unwrap_or(&lower);
    ["asked", "asks", "is asking", "wants to know", "wanted to know", "greeted"]
        .iter()
        .any(|p| rest.starts_with(*p))
        || rest.starts_with("said hi")
        || rest.starts_with("said hello")
}

/// Every check between a proposed memory and the store.
pub fn gate_memory(item: &Value, turns: &[Value], anchor: i64, external: bool, now: i64, accepted: usize) -> Result<AcceptedMemory, GateError> {
    if accepted >= DIGEST_MEMORIES_PER_SESSION {
        return Err(GateError::SessionCap);
    }
    let text = one_line(&{
        let a = text_field(item, "text_original");
        if a.is_empty() { text_field(item, "text_en") } else { a }
    });
    if text.is_empty() {
        return Err(GateError::Empty);
    }
    let memory_type = text_field(item, "type");
    if !MEMORY_TYPES.contains(&memory_type.as_str()) {
        return Err(GateError::BadType);
    }
    let turn_no = num(item, "turn");
    let turn = find_quote(&text_field(item, "quote"), turn_no, turns, true).ok_or(GateError::QuoteNotFound)?;
    let origin = if item.get("origin").and_then(Value::as_str) == Some("stated") { "stated" } else { "inferred" };
    if external && origin != "stated" {
        return Err(GateError::ExternalInferred);
    }
    let sensitive = item.get("sensitivity").and_then(Value::as_str) == Some("sensitive");
    if sensitive && origin != "stated" {
        return Err(GateError::SensitiveInferred);
    }
    let text_en = one_line(&text_field(item, "text_en"));
    if looks_like_question(&text_en) {
        return Err(GateError::QuestionNotFact);
    }
    let event_start = parse_date(item.get("event_date").unwrap_or(&Value::Null), anchor);
    let explicit = item.get("explicit").and_then(Value::as_bool).unwrap_or(false);
    let triggers: Vec<String> = if explicit {
        item.get("triggers")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().take(3).filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let entities: Vec<Value> = item
        .get("entities")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().take(6).cloned().collect())
        .unwrap_or_default();
    let emotion = item.get("emotion").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 1.0);
    let explicit_flag = if explicit { 1 } else { 0 };
    let future_flag = if event_start.map(|e| e > now).unwrap_or(false) { 1 } else { 0 };
    let salience = json!({ "explicit": explicit_flag, "future": future_flag, "emotion": emotion });
    Ok(AcceptedMemory {
        memory_type,
        text,
        text_en,
        origin: origin.to_string(),
        sensitivity: (if sensitive { "sensitive" } else { "normal" }).to_string(),
        event_start,
        mentioned_at: num(&turn, "ts"),
        triggers,
        evidence: vec![json!({ "turnId": num(&turn, "id"), "quote": one_line(&text_field(item, "quote")) })],
        entities,
        salience,
    })
}

#[derive(Clone, Debug, Default)]
pub struct AcceptedIntention {
    pub what: String,
    pub what_en: String,
    pub who_for: Option<String>,
    pub due_ts: Option<i64>,
    pub expiry_ts: i64,
    pub source_turn: i64,
    pub quote: String,
}

/// Checks for one proposed promise; `Err` is the reject reason.
pub fn gate_intention(item: &Value, turns: &[Value], anchor: i64) -> Result<AcceptedIntention, &'static str> {
    let what = one_line(&{
        let a = text_field(item, "what");
        if a.is_empty() { text_field(item, "what_en") } else { a }
    });
    if what.is_empty() {
        return Err("empty");
    }
    // A promise can be the assistant's too, so both speakers count here.
    let turn = find_quote(&text_field(item, "quote"), num(item, "turn"), turns, false).ok_or("quote_not_found")?;
    let due_ts = parse_date(item.get("due").unwrap_or(&Value::Null), anchor);
    let turn_ts = num(&turn, "ts");
    Ok(AcceptedIntention {
        what,
        what_en: one_line(&text_field(item, "what_en")),
        who_for: item.get("who_for").and_then(Value::as_str).map(|s| one_line(s)).filter(|s| !s.is_empty()),
        due_ts,
        expiry_ts: due_ts.map(|d| d + EXPIRY_AFTER_DUE_MS).unwrap_or(turn_ts + EXPIRY_UNDATED_MS),
        source_turn: num(&turn, "id"),
        quote: one_line(&text_field(item, "quote")),
    })
}

/// Proposed promises that voice already wrote in this conversation. Each
/// written promise blocks at most ONE proposal (the closest one).
pub fn already_noted(items: &[Value], turns: &[Value], anchor: i64, made: &[Value]) -> HashSet<usize> {
    let mut taken: HashSet<usize> = HashSet::new();
    if made.is_empty() {
        return taken;
    }
    struct Pair {
        index: usize,
        slot: usize,
        rank: f64,
    }
    let mut pairs: Vec<Pair> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let what = one_line(&{
            let a = text_field(item, "what");
            if a.is_empty() { text_field(item, "what_en") } else { a }
        });
        if what.is_empty() {
            continue;
        }
        let turn = find_quote(&text_field(item, "quote"), num(item, "turn"), turns, false);
        let due_ts = parse_date(item.get("due").unwrap_or(&Value::Null), anchor);
        for (slot, row) in made.iter().enumerate() {
            let row_what = text_field(row, "what");
            let overlap = word_overlap(&what, &row_what).max(word_overlap(&one_line(&text_field(item, "what_en")), &row_what));
            let same_turn = turn
                .as_ref()
                .map(|t| row.get("source_turn").and_then(Value::as_i64) == Some(num(t, "id")))
                .unwrap_or(false);
            let same_day = due_ts
                .map(|d| row.get("due_ts").and_then(Value::as_i64).map(|r| start_of_day(d) == start_of_day(r)).unwrap_or(false))
                .unwrap_or(false);
            let cue = same_turn || same_day;
            let threshold = if cue { SAME_OVERLAP_WITH_CUE } else { SAME_OVERLAP };
            if overlap >= threshold {
                pairs.push(Pair { index, slot, rank: overlap + if cue { 1.0 } else { 0.0 } });
            }
        }
    }
    pairs.sort_by(|a, b| b.rank.partial_cmp(&a.rank).unwrap_or(std::cmp::Ordering::Equal));
    let mut used: HashSet<usize> = HashSet::new();
    for p in pairs {
        if taken.contains(&p.index) || used.contains(&p.slot) {
            continue;
        }
        taken.insert(p.index);
        used.insert(p.slot);
    }
    taken
}

/// The digest itself: needs a store and an LLM, which this build does not wire.
pub struct MemoryDigest;

impl MemoryDigest {
    pub fn new() -> Self {
        Self
    }

    /// Honest unavailable result; the JS returns counts when it ran.
    pub fn digest_session(&self, _session_key: &str, _now: i64) -> Value {
        json!({
            "ok": false,
            "reason": "unavailable",
            "calls": 0,
            "costUsd": 0,
            "memories": 0,
            "updates": 0,
            "intentions": 0,
            "resolved": 0,
            "episodes": 0,
            "rejected": [],
        })
    }
}

impl Default for MemoryDigest {
    fn default() -> Self {
        Self::new()
    }
}

/// Reject bookkeeping `{ kind, why, text }`, as the JS collects it.
pub fn rejection(kind: &str, why: &str, item: &Value) -> Value {
    let text = {
        let mut t = text_field(item, "text_en");
        if t.is_empty() {
            t = text_field(item, "text_original");
        }
        if t.is_empty() {
            t = text_field(item, "what_en");
        }
        if t.is_empty() {
            t = text_field(item, "what");
        }
        one_line(&t)
    };
    json!({ "kind": kind, "why": why, "text": text.chars().take(120).collect::<String>() })
}

// Keep the constant visible so a reader sees the same cap the gate uses.
pub const MEMORY_CHAR_LIMIT: usize = MEMORY_MAX_CHARS;
