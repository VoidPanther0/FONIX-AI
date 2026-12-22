// Port of FONIX-GEN1/Fonix/services/memory/search.js.
//
// Recall without any AI, on this PC: query tokens, RRF channel fusion, weighted
// coverage, ACT-R activation, salience and the final score, over the FTS5
// index in the SQLite store. Never invents a hit.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Map, Value};

const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

const RRF_K: f64 = 60.0;
const ACTIVATION_WEIGHT: f64 = 0.25;
const SALIENCE_WEIGHT: f64 = 0.25;
const ACTIVATION_DECAY: f64 = 0.5;
const ABSENT_WEIGHT: f64 = 0.3;
const RARE_SHARE: f64 = 0.02;
const IDF_MIN_DOCS: usize = 40;
const USER_TURN_BOOST: f64 = 1.15;
const COVERAGE_FLOOR: f64 = 0.6;
const FOUND_COVERAGE: f64 = 0.6;
const WEAK_COVERAGE: f64 = 0.34;
const PROACTIVE_COVERAGE: f64 = 0.75;

// ── Pure text helpers ──────────────────────────────────────────────────────

/// Simple local fold (full rules live in normalize.rs, which this module
/// cannot depend on): lowercase, Arabic letter variants merged, non-words to spaces.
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

fn skeleton_local(word: &str) -> String {
    let mut out = String::new();
    for c in word.chars() {
        if c.is_ascii_lowercase() {
            if matches!(c, 'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'h' | 'w' | 'v') {
                continue;
            }
            out.push(c);
        } else if c.is_alphanumeric() {
            out.push(c);
        }
    }
    out
}

/// "karni / karna / karne": drop the trailing vowel run of a long Latin word.
pub fn stem_of(fold: &str) -> Option<String> {
    if fold.chars().count() < 5 || !fold.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    let stem = fold.trim_end_matches(&['a', 'e', 'i', 'o', 'u', 'y'][..]);
    if stem.chars().count() >= 3 && stem != fold { Some(stem.to_string()) } else { None }
}

/// Levenshtein distance, giving up once it is clearly over `max`.
pub fn edit_distance(a: &str, b: &str, max: usize) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > max {
        return max + 1;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        let mut low = cur[0];
        for j in 1..=b.len() {
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + if a[i - 1] == b[j - 1] { 0 } else { 1 });
            low = low.min(cur[j]);
        }
        if low > max {
            return max + 1;
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Words that are about the memory rather than in it; only removed from queries.
fn query_fillers() -> &'static HashSet<String> {
    static SET: std::sync::OnceLock<HashSet<String>> = std::sync::OnceLock::new();
    SET.get_or_init(|| {
        [
            "wali", "wala", "wale", "baat", "baatein", "cheez", "sab", "yaad", "batao", "bata", "bataya",
            "tell", "remember", "recall", "rakhna", "sahab", "sahib", "abhi", "thing", "things", "something",
        ]
        .iter()
        .map(|w| fold_simple(w))
        .collect()
    })
}

/// FTS5 query terms are always quoted, so "or"/"and"/"-" stay words.
pub fn quote_term(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

// ── Tokens ────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alt {
    pub fold: String,
    pub skel: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub raw: String,
    pub fold: String,
    pub skel: String,
    pub alts: Vec<Alt>,
    pub present: bool,
    pub weight: f64,
    pub idf: f64,
    pub rare: bool,
}

impl Token {
    pub fn new(raw: &str, fold: &str, skel: &str) -> Self {
        Self {
            raw: raw.to_string(),
            fold: fold.to_string(),
            skel: skel.to_string(),
            alts: Vec::new(),
            present: false,
            weight: 0.0,
            idf: 0.0,
            rare: false,
        }
    }
}

/// The three FTS query strings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MatchQuery {
    pub uni: String,
    pub tri: String,
    pub skel: String,
}

fn unique_in_order(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    items.into_iter().filter(|item| seen.insert(item.clone())).collect()
}

/// Builds the three index queries from the query words.
pub fn matches(tokens: &[Token]) -> MatchQuery {
    let mut uni = Vec::new();
    let mut tri = Vec::new();
    let mut skel = Vec::new();
    for t in tokens {
        if t.fold.is_empty() {
            continue;
        }
        uni.push(if t.fold.chars().count() >= 5 {
            format!("{}*", quote_term(&t.fold))
        } else {
            quote_term(&t.fold)
        });
        if t.fold.chars().count() >= 3 {
            tri.push(quote_term(&t.fold));
        }
        if let Some(stem) = stem_of(&t.fold) {
            tri.push(quote_term(&stem));
        }
        if t.skel.chars().count() >= 2 {
            skel.push(quote_term(&t.skel));
        }
        for alt in &t.alts {
            uni.push(quote_term(&alt.fold));
            if alt.skel.chars().count() >= 3 {
                skel.push(quote_term(&alt.skel));
            }
        }
    }
    MatchQuery { uni: uni.join(" OR "), tri: unique_in_order(tri).join(" OR "), skel: unique_in_order(skel).join(" OR ") }
}

// ── Document frequency / idf ──────────────────────────────────────────────

pub fn idf_of(total: usize, d: usize, small: bool) -> f64 {
    if small {
        return 1.0;
    }
    let total = total as f64;
    let d = d as f64;
    (1.0 + (total - d + 0.5) / (d + 0.5)).ln()
}

/// Assigns each token its document-frequency weight. `doc_freq(term)` counts
/// the documents containing a term; `synonyms(fold)` returns its dictionary
/// alternatives. This is `_weigh` without the fts5vocab table.
pub fn weigh(
    tokens: &[Token],
    total_docs: usize,
    doc_freq: &dyn Fn(&str) -> usize,
    synonyms: &dyn Fn(&str) -> Vec<Alt>,
) -> Vec<Token> {
    let small = total_docs < IDF_MIN_DOCS;
    let top = idf_of(total_docs, 0, small);
    let rare_below = (total_docs as f64 * RARE_SHARE).max(3.0);
    tokens
        .iter()
        .map(|t| {
            let alts = synonyms(&t.fold);
            let mut exact = doc_freq(&t.fold);
            for alt in &alts {
                exact += doc_freq(&alt.fold);
            }
            let via_skel = if t.skel.chars().count() >= 2 { doc_freq(&t.skel) } else { 0 };
            let seen = if exact > 0 { exact } else { via_skel };
            let mut out = t.clone();
            out.alts = alts;
            out.present = seen > 0;
            out.weight = if seen > 0 { idf_of(total_docs, seen, small) } else { top * ABSENT_WEIGHT };
            out.idf = if seen > 0 { idf_of(total_docs, seen, small) } else { 0.0 };
            out.rare = seen > 0 && (seen as f64) <= rare_below;
            out
        })
        .collect()
}

// ── Coverage ──────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coverage {
    pub coverage: f64,
    pub strong: bool,
    pub matched: usize,
    pub rare_matched: bool,
    pub absent: usize,
}

/// How much of the question is really in this text, weighted (0..1).
pub fn coverage(tokens: &[Token], fold: &str, skel: &str) -> Coverage {
    if tokens.is_empty() {
        return Coverage { coverage: 0.0, strong: false, matched: 0, rare_matched: false, absent: 0 };
    }
    let words: HashSet<&str> = fold.split(' ').collect();
    let skels: HashSet<&str> = skel.split(' ').collect();
    let mut got = 0.0;
    let mut all = 0.0;
    let mut strong = false;
    let mut matched = 0;
    let mut rare_matched = false;
    for t in tokens {
        let mut best: f64 = 0.0;
        if words.contains(t.fold.as_str()) {
            best = 1.0;
        } else {
            let stem = stem_of(&t.fold);
            for w in &words {
                if t.fold.chars().count() >= 4 && w.starts_with(t.fold.as_str()) {
                    best = best.max(0.9);
                    break;
                }
                if let Some(stem) = &stem {
                    if w.starts_with(stem.as_str()) {
                        best = best.max(0.8);
                    }
                }
            }
            if best < 0.8 && t.fold.chars().count() >= 4 && fold.contains(t.fold.as_str()) {
                best = 0.8;
            }
            if best < 0.9 {
                for alt in &t.alts {
                    if words.contains(alt.fold.as_str()) {
                        best = 0.9;
                        break;
                    }
                    if best < 0.75 && alt.skel.chars().count() >= 4 && skels.contains(alt.skel.as_str()) {
                        best = 0.75;
                    }
                }
            }
            if best < 0.8 && t.skel.chars().count() >= 2 && skels.contains(t.skel.as_str()) {
                let by_skel = if t.skel.chars().count() >= 4 {
                    0.85
                } else if t.skel.chars().count() == 3 {
                    0.7
                } else {
                    0.4
                };
                best = best.max(by_skel);
                // Same consonants and a letter or two apart = same word, other spelling.
                if best < 0.85 && t.fold.chars().count() >= 4 {
                    let allow = if t.fold.chars().count() >= 7 { 2 } else { 1 };
                    for w in &words {
                        if w.chars().count().abs_diff(t.fold.chars().count()) > allow {
                            continue;
                        }
                        if edit_distance(w, &t.fold, allow) <= allow && skeleton_local(w) == t.skel {
                            best = 0.85;
                            break;
                        }
                    }
                }
            }
        }
        if best >= 0.8 {
            strong = true;
        }
        if best >= 0.4 {
            matched += 1;
        }
        if best >= 0.7 && t.rare {
            rare_matched = true;
        }
        got += t.weight * best;
        all += t.weight;
    }
    let absent = tokens.iter().filter(|t| !t.present).count();
    Coverage { coverage: if all > 0.0 { got / all } else { 0.0 }, strong, matched, rare_matched, absent }
}

// ── Ranking ───────────────────────────────────────────────────────────────

/// ACT-R: recent and often used memories are "awake". 0..1
pub fn activation(times: &[i64], now: i64) -> f64 {
    let mut total = 0.0;
    for &t in times {
        if t == 0 {
            continue;
        }
        let days = ((now - t) as f64 / DAY_MS).max(0.0) + 1.0;
        total += days.powf(-ACTIVATION_DECAY);
    }
    if total <= 0.0 {
        return 0.0;
    }
    1.0 / (1.0 + (-total.ln()).exp())
}

pub fn salience(m: &Value) -> f64 {
    let num = |key: &str| m.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let useful = m.get("useful_count").and_then(Value::as_f64).unwrap_or(0.0);
    0.30 * num("sal_explicit")
        + 0.25 * num("sal_future")
        + 0.20 * num("sal_emotion")
        + 0.15 * num("sal_surprise")
        + 0.10 * (useful / (1.0 + useful))
}

/// Relevance always wins over the channel order.
pub fn relevance(coverage: f64, rrf_ratio: f64) -> f64 {
    coverage * (COVERAGE_FLOOR + (1.0 - COVERAGE_FLOOR) * rrf_ratio)
}

pub fn final_score(coverage: f64, rrf_ratio: f64, speaker_boost: f64, activation: f64, salience: f64, confidence: f64) -> f64 {
    relevance(coverage, rrf_ratio) * speaker_boost * (1.0 + ACTIVATION_WEIGHT * activation + SALIENCE_WEIGHT * salience) * confidence
}

#[derive(Clone, Debug)]
pub struct Fused {
    pub kind: String,
    pub id: i64,
    pub rrf: f64,
    pub channels: Vec<String>,
}

/// One channel's ranking folded into the fused score (RRF).
pub fn add_channel(fused: &mut HashMap<String, Fused>, kind: &str, ids: &[i64], weight: f64, channel: &str) {
    for (rank, id) in ids.iter().enumerate() {
        let key = format!("{kind}:{id}");
        let entry = fused.entry(key).or_insert_with(|| Fused {
            kind: kind.to_string(),
            id: *id,
            rrf: 0.0,
            channels: Vec::new(),
        });
        entry.rrf += weight / (RRF_K + rank as f64 + 1.0);
        if !entry.channels.iter().any(|c| c == channel) {
            entry.channels.push(channel.to_string());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gate {
    pub found: bool,
    pub weak: bool,
}

/// The found / weak decision for one ranked item.
pub fn gate(
    cov: &Coverage,
    coverage_value: f64,
    triggered: bool,
    entity_channel: bool,
    variant_size: usize,
) -> Gate {
    let found = triggered
        || (coverage_value >= FOUND_COVERAGE
            && cov.strong
            && cov.absent == 0
            && (variant_size == 1 || cov.matched >= 2));
    let weak = cov.rare_matched || coverage_value >= WEAK_COVERAGE || entity_channel;
    Gate { found, weak }
}

/// Keeps the first (best) of the same thing: a memory and its evidence turn,
/// or neighbouring turns of one conversation.
pub fn dedupe(sorted: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut turns_taken: HashSet<i64> = HashSet::new();
    for item in sorted {
        match item.get("kind").and_then(Value::as_str).unwrap_or("") {
            "memory" => {
                if let Some(turn) = item.get("turnId").and_then(Value::as_i64) {
                    turns_taken.insert(turn);
                }
                out.push(item);
            }
            "turn" => {
                let near: Vec<i64> = item
                    .get("context")
                    .and_then(Value::as_array)
                    .map(|rows| rows.iter().filter_map(|r| r.get("id").and_then(Value::as_i64)).collect())
                    .unwrap_or_default();
                if near.iter().any(|id| turns_taken.contains(id)) {
                    continue;
                }
                for id in near {
                    turns_taken.insert(id);
                }
                out.push(item);
            }
            _ => out.push(item),
        }
    }
    out
}

// ── The search itself ─────────────────────────────────────────────────────

use super::lexicon::synonyms_of;
use super::normalize::query_tokens;
use super::store::{MemoryStore, parse_json};
use super::timefmt::when_text;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn meaningful(text: &str) -> Vec<Token> {
    let all: Vec<Token> = query_tokens(text)
        .into_iter()
        .filter(|t| !t.fold.is_empty())
        .map(|t| Token::new(&t.raw, &t.fold, &t.skel))
        .collect();
    let kept: Vec<Token> = all.iter().filter(|t| !query_fillers().contains(&t.fold)).cloned().collect();
    if kept.is_empty() { all } else { kept }
}

pub struct MemorySearch;

impl MemorySearch {
    pub fn new() -> Self {
        Self
    }

    pub fn db_available(&self) -> bool {
        true
    }

    /// FTS5 channel: the index's own ranking, ids only. A malformed query
    /// empties this channel instead of failing the whole search.
    fn fts(store: &MemoryStore, table: &str, match_query: &str, limit: usize) -> Vec<i64> {
        if match_query.is_empty() {
            return Vec::new();
        }
        let sql = format!("select rowid as id from {table} where {table} match ? order by rank limit ?");
        super::store::query(store.conn(), &sql, &[json!(match_query), json!(limit)])
            .map(|rows| rows.iter().filter_map(|r| r.get("id").and_then(Value::as_i64)).collect())
            .unwrap_or_default()
    }

    /// Word weights from the fts5vocab tables (document frequency = idf).
    fn weigh(tokens: &[Token], store: &MemoryStore) -> Vec<Token> {
        let _ = store.conn().execute_batch(
            "create virtual table if not exists temp.mem_vocab_turns using fts5vocab('main', 'turns_uni', 'row');
             create virtual table if not exists temp.mem_vocab_turns_skel using fts5vocab('main', 'turns_skel', 'row');
             create virtual table if not exists temp.mem_vocab_mem using fts5vocab('main', 'memories_uni', 'row');
             create virtual table if not exists temp.mem_vocab_mem_skel using fts5vocab('main', 'memories_skel', 'row');",
        );
        let total = super::store::query_one(
            store.conn(),
            "select (select count(*) from turns) + (select count(*) from memories) as n",
            &[],
        )
        .ok()
        .flatten()
        .map(|r| r.get("n").and_then(Value::as_i64).unwrap_or(0))
        .unwrap_or(0) as usize;
        let df = |table: &str, term: &str| -> usize {
            if term.is_empty() {
                return 0;
            }
            super::store::query_one(store.conn(), &format!("select doc from temp.{table} where term = ?"), &[json!(term)])
                .ok()
                .flatten()
                .map(|r| r.get("doc").and_then(Value::as_u64).unwrap_or(0) as usize)
                .unwrap_or(0)
        };
        let doc_freq = |term: &str| df("mem_vocab_turns", term) + df("mem_vocab_mem", term);
        let skel_freq = |term: &str| df("mem_vocab_turns_skel", term) + df("mem_vocab_mem_skel", term);
        // The existing weighing helper knows exact words; fold the skeleton
        // channel in by hand so a skeleton-only hit still counts as present.
        let mut weighed = weigh(tokens, total, &doc_freq, &|fold: &str| {
            synonyms_of(fold).into_iter().map(|s| Alt { fold: s.fold, skel: s.skel }).collect()
        });
        for token in &mut weighed {
            if !token.present && token.skel.chars().count() >= 2 {
                let seen = skel_freq(&token.skel);
                if seen > 0 {
                    let small = total < IDF_MIN_DOCS;
                    token.present = true;
                    token.weight = idf_of(total, seen, small);
                    token.idf = token.weight;
                    token.rare = (seen as f64) <= (total as f64 * RARE_SHARE).max(3.0);
                }
            }
        }
        weighed
    }

    fn triggered(store: &MemoryStore, tokens: &[Token], scopes: &[String]) -> Vec<i64> {
        if scopes.is_empty() {
            return Vec::new();
        }
        let folds: HashSet<String> = tokens.iter().map(|t| t.fold.clone()).collect();
        let marks = vec!["?"; scopes.len()].join(",");
        let sql = format!(
            "select id, triggers from memories where deleted = 0 and status = 'active' and triggers != '[]' and scope in ({marks}) order by pinned desc, mentioned_at desc"
        );
        let args: Vec<Value> = scopes.iter().map(|s| json!(s)).collect();
        let mut out = Vec::new();
        for row in super::store::query(store.conn(), &sql, &args).unwrap_or_default() {
            let triggers = parse_json(row.get("triggers").and_then(Value::as_str).unwrap_or("[]"), json!([]));
            if triggers.as_array().map(|list| list.iter().any(|w| w.as_str().map(|w| folds.contains(w)).unwrap_or(false))).unwrap_or(false) {
                if let Some(id) = row.get("id").and_then(Value::as_i64) {
                    out.push(id);
                }
            }
        }
        out
    }

    /// Open one candidate and pass the gates. `None` = it stays out.
    fn load(store: &MemoryStore, fused: &Fused, ctx: &Value, now: i64, mind: &str, purpose: &str, scopes: &[String], character_id: Option<&str>) -> Option<Value> {
        let include_past = ctx.get("includePast").and_then(Value::as_bool).unwrap_or(false);
        let since = ctx.get("since").and_then(Value::as_i64).filter(|n| *n != 0);
        let until = ctx.get("until").and_then(Value::as_i64).filter(|n| *n != 0);
        let text_field = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let number_field = |v: &Value, key: &str| v.get(key).and_then(Value::as_i64).unwrap_or(0);

        if fused.kind == "memory" {
            let m = store.get_memory(fused.id)?;
            if !scopes.contains(&text_field(&m, "scope")) {
                return None;
            }
            if text_field(&m, "status") == "retracted" {
                return None;
            }
            if text_field(&m, "status") == "superseded" && !include_past {
                return None;
            }
            if text_field(&m, "status") == "candidate" && purpose != "answer" {
                return None;
            }
            if text_field(&m, "sensitivity") == "sensitive" && purpose == "proactive" {
                return None;
            }
            let when = m.get("event_start").and_then(Value::as_i64).filter(|n| *n != 0).unwrap_or(number_field(&m, "mentioned_at"));
            if let Some(since) = since {
                if when < since {
                    return None;
                }
            }
            if let Some(until) = until {
                if when > until {
                    return None;
                }
            }
            let ev = super::store::query_one(
                store.conn(),
                "select quote, turn_id from memory_evidence where memory_id = ? order by id limit 1",
                &[json!(m.get("id").cloned().unwrap_or(Value::Null))],
            )
            .ok()
            .flatten();
            let mut times = vec![number_field(&m, "mentioned_at"), number_field(&m, "recorded_at")];
            times.extend(store.activation_times(fused.id, 12));
            let sal = salience(&m);
            let confidence = m.get("confidence").and_then(Value::as_f64).unwrap_or(1.0);
            return Some(json!({
                "kind": "memory",
                "id": fused.id,
                "uid": m.get("uid").cloned().unwrap_or(Value::Null),
                "type": m.get("type").cloned().unwrap_or(Value::Null),
                "text": m.get("text_original").cloned().unwrap_or(Value::Null),
                "textEn": m.get("text_en").cloned().unwrap_or(Value::Null),
                "when": when,
                "whenText": when_text(when, now),
                "origin": m.get("origin").cloned().unwrap_or(Value::Null),
                "status": m.get("status").cloned().unwrap_or(Value::Null),
                "pinned": m.get("pinned").and_then(Value::as_i64).unwrap_or(0) != 0,
                "sensitive": text_field(&m, "sensitivity") == "sensitive",
                "confidence": confidence,
                "quote": ev.as_ref().and_then(|e| e.get("quote")).cloned().unwrap_or(json!("")),
                "turnId": ev.as_ref().and_then(|e| e.get("turn_id")).cloned().unwrap_or(Value::Null),
                "past": text_field(&m, "status") == "superseded",
                "_fold": m.get("fold").cloned().unwrap_or(json!("")),
                "_skel": m.get("skel").cloned().unwrap_or(json!("")),
                "_A": activation(&times, now),
                "_S": sal,
                "_C": if text_field(&m, "status") == "candidate" { confidence.min(0.7) } else { confidence },
            }));
        }

        if fused.kind == "turn" {
            let t = store.get_turn(fused.id)?;
            let flags = number_field(&t, "flags");
            if flags & (super::config::turn_flags::AUTOMATED | super::config::turn_flags::FORGOTTEN) != 0 {
                return None;
            }
            let turn_character = text_field(&t, "character_id");
            if mind != "hermes" && !turn_character.is_empty() {
                if let Some(who) = character_id.filter(|c| !c.is_empty()) {
                    if turn_character != who {
                        return None;
                    }
                }
            }
            let ts = number_field(&t, "ts");
            if let Some(since) = since {
                if ts < since {
                    return None;
                }
            }
            if let Some(until) = until {
                if ts > until {
                    return None;
                }
            }
            if purpose == "proactive" {
                return None;
            }
            let window: Vec<Value> = store
                .get_turn_window(fused.id, super::config::search::TURN_WINDOW as usize)
                .into_iter()
                .filter(|w| number_field(w, "flags") & (super::config::turn_flags::AUTOMATED | super::config::turn_flags::FORGOTTEN) == 0)
                .map(|w| json!({ "id": w.get("id").cloned().unwrap_or(Value::Null), "speaker": w.get("speaker").cloned().unwrap_or(Value::Null), "text": w.get("text").cloned().unwrap_or(Value::Null) }))
                .collect();
            return Some(json!({
                "kind": "turn",
                "id": fused.id,
                "text": t.get("text").cloned().unwrap_or(Value::Null),
                "speaker": t.get("speaker").cloned().unwrap_or(Value::Null),
                "channel": t.get("channel").cloned().unwrap_or(Value::Null),
                "sessionKey": t.get("session_id").cloned().unwrap_or(Value::Null),
                "characterId": t.get("character_id").cloned().unwrap_or(Value::Null),
                "when": ts,
                "whenText": when_text(ts, now),
                "context": window,
                "confidence": 1,
                "_fold": t.get("fold").cloned().unwrap_or(json!("")),
                "_skel": t.get("skel").cloned().unwrap_or(json!("")),
                "_A": activation(&[ts], now),
                "_S": 0.0,
                "_C": 1.0,
            }));
        }

        if fused.kind == "episode" {
            let e = store.get_episode(fused.id)?;
            let episode_character = text_field(&e, "character_id");
            if mind != "hermes" && !episode_character.is_empty() {
                if let Some(who) = character_id.filter(|c| !c.is_empty()) {
                    if episode_character != who {
                        return None;
                    }
                }
            }
            let end_ts = number_field(&e, "end_ts");
            let start_ts = number_field(&e, "start_ts");
            if let Some(since) = since {
                if end_ts < since {
                    return None;
                }
            }
            if let Some(until) = until {
                if start_ts > until {
                    return None;
                }
            }
            if purpose == "proactive" {
                return None;
            }
            return Some(json!({
                "kind": "episode",
                "id": fused.id,
                "uid": e.get("uid").cloned().unwrap_or(Value::Null),
                "text": e.get("title").cloned().unwrap_or(Value::Null),
                "summary": e.get("summary_en").cloned().unwrap_or(Value::Null),
                "sessionKey": e.get("session_id").cloned().unwrap_or(Value::Null),
                "firstTurn": e.get("first_turn").cloned().unwrap_or(Value::Null),
                "lastTurn": e.get("last_turn").cloned().unwrap_or(Value::Null),
                "when": end_ts,
                "whenText": when_text(end_ts, now),
                "confidence": 0.9,
                "_fold": e.get("fold").cloned().unwrap_or(json!("")),
                "_skel": e.get("skel").cloned().unwrap_or(json!("")),
                "_A": activation(&[end_ts], now),
                "_S": e.get("salience").and_then(Value::as_f64).unwrap_or(0.0),
                "_C": 0.9,
            }));
        }
        None
    }

    /// The search itself over the FTS5 index and the SQLite store.
    pub fn recall(&self, store: &MemoryStore, input: &Value) -> Value {
        let started = std::time::Instant::now();
        let now = input.get("now").and_then(Value::as_i64).filter(|n| *n != 0).unwrap_or_else(now_ms);
        let mind = input.get("mind").and_then(Value::as_str).unwrap_or("voice").to_string();
        let purpose = input.get("purpose").and_then(Value::as_str).unwrap_or("answer").to_string();
        let k = input.get("k").and_then(Value::as_i64).unwrap_or(super::config::search::DEFAULT_K as i64).clamp(1, 20) as usize;
        let kinds: HashSet<String> = input
            .get("kinds")
            .and_then(Value::as_array)
            .filter(|list| !list.is_empty())
            .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_else(|| ["memory", "turn", "episode"].iter().map(|s| s.to_string()).collect());
        let character_id = input.get("characterId").and_then(Value::as_str);
        let keep_none = input.get("keepNone").and_then(Value::as_bool).unwrap_or(false);
        let empty = |status: &str| json!({ "status": status, "items": [], "tokens": [], "tookMs": started.elapsed().as_millis() as i64 });
        if store.is_paused() {
            return empty("NONE");
        }

        let own = Self::weigh(&meaningful(input.get("query").and_then(Value::as_str).unwrap_or("")), store);
        let english = Self::weigh(&meaningful(input.get("queryEn").and_then(Value::as_str).unwrap_or("")), store);
        let mut seen: HashSet<String> = HashSet::new();
        let mut tokens: Vec<Token> = Vec::new();
        for t in own.iter().chain(english.iter()) {
            if seen.insert(t.fold.clone()) {
                tokens.push(t.clone());
            }
        }
        if tokens.is_empty() {
            return empty("NONE");
        }
        let variants: Vec<Vec<Token>> = [own, english].into_iter().filter(|list| !list.is_empty()).collect();
        let coverage_of = |fold: &str, skel: &str| -> Coverage {
            let mut best: Option<(Coverage, usize)> = None;
            for list in &variants {
                let c = coverage(list, fold, skel);
                if best.as_ref().map(|(b, _)| c.coverage > b.coverage).unwrap_or(true) {
                    best = Some((c, list.len()));
                }
            }
            best.map(|(c, _)| c).unwrap_or(Coverage { coverage: 0.0, strong: false, matched: 0, rare_matched: false, absent: 0 })
        };

        let match_query = matches(&tokens);
        let n = super::config::search::PER_CHANNEL;
        let w = super::config::search::WEIGHTS;
        let mut fused: HashMap<String, Fused> = HashMap::new();
        let scopes = if mind == "hermes" { vec!["user".to_string()] } else { super::store::scopes_for(character_id) };

        if kinds.contains("memory") {
            add_channel(&mut fused, "memory", &Self::fts(store, "memories_uni", &match_query.uni, n), w.mem_uni, "uni");
            add_channel(&mut fused, "memory", &Self::fts(store, "memories_tri", &match_query.tri, n), w.mem_tri, "tri");
            add_channel(&mut fused, "memory", &Self::fts(store, "memories_skel", &match_query.skel, n), w.mem_skel, "skel");
            let folds: Vec<String> = tokens.iter().map(|t| t.fold.clone()).collect();
            let skels: Vec<String> = tokens.iter().map(|t| t.skel.clone()).collect();
            let entity_ids = store.entities_by_aliases(&folds, &skels);
            add_channel(&mut fused, "memory", &store.memories_for_entities(&entity_ids, n), w.mem_entity, "entity");
            add_channel(&mut fused, "memory", &Self::triggered(store, &tokens, &scopes), w.mem_trigger, "trigger");
        }
        if kinds.contains("turn") {
            add_channel(&mut fused, "turn", &Self::fts(store, "turns_uni", &match_query.uni, n), w.turn_uni, "uni");
            add_channel(&mut fused, "turn", &Self::fts(store, "turns_tri", &match_query.tri, n), w.turn_tri, "tri");
            add_channel(&mut fused, "turn", &Self::fts(store, "turns_skel", &match_query.skel, n), w.turn_skel, "skel");
        }
        if kinds.contains("episode") {
            add_channel(&mut fused, "episode", &Self::fts(store, "episodes_uni", &match_query.uni, n), w.episode_uni, "uni");
            add_channel(&mut fused, "episode", &Self::fts(store, "episodes_skel", &match_query.skel, n), w.episode_skel, "skel");
        }
        if fused.is_empty() {
            let mut answer = empty("NONE");
            answer["tokens"] = json!(tokens.iter().map(|t| &t.fold).collect::<Vec<_>>());
            return answer;
        }

        let max_rrf = fused.values().map(|f| f.rrf).fold(0.0, f64::max);
        let mut scored: Vec<Value> = Vec::new();
        for f in fused.values() {
            let Some(mut item) = Self::load(store, f, input, now, &mind, &purpose, &scopes, character_id) else { continue };
            let fold = item.get("_fold").and_then(Value::as_str).unwrap_or("").to_string();
            let skel = item.get("_skel").and_then(Value::as_str).unwrap_or("").to_string();
            let cov = coverage_of(&fold, &skel);
            let triggered_channel = f.channels.iter().any(|c| c == "trigger");
            let entity_channel = f.channels.iter().any(|c| c == "entity");
            let coverage_value = if triggered_channel { cov.coverage.max(FOUND_COVERAGE) } else { cov.coverage };
            let r = if max_rrf > 0.0 { f.rrf / max_rrf } else { 0.0 };
            let strong = cov.strong || triggered_channel || entity_channel;
            let g = gate(&cov, coverage_value, triggered_channel, entity_channel, variants.first().map(Vec::len).unwrap_or(0).max(1));
            item["coverage"] = json!((coverage_value * 1000.0).round() / 1000.0);
            item["strong"] = json!(strong);
            item["channels"] = json!(f.channels);
            let activation_value = item.get("_A").and_then(Value::as_f64).unwrap_or(0.0);
            let salience_value = item.get("_S").and_then(Value::as_f64).unwrap_or(0.0);
            let confidence = item.get("_C").and_then(Value::as_f64).unwrap_or(1.0);
            let speaker_boost = if item.get("kind").and_then(Value::as_str) == Some("turn")
                && item.get("speaker").and_then(Value::as_str) == Some("user")
            {
                USER_TURN_BOOST
            } else {
                1.0
            };
            item["score"] = json!(final_score(coverage_value, r, speaker_boost, activation_value, salience_value, confidence));
            item["_gate"] = json!({ "found": g.found, "weak": g.weak });
            scored.push(item);
        }
        scored.sort_by(|a, b| {
            b.get("score").and_then(Value::as_f64).unwrap_or(0.0)
                .partial_cmp(&a.get("score").and_then(Value::as_f64).unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let ranked = dedupe(scored);
        let first = ranked.first();
        let mut status = "NONE";
        if let Some(first) = first {
            let gate = &first["_gate"];
            if gate.get("found").and_then(Value::as_bool).unwrap_or(false) {
                status = "FOUND";
            } else if gate.get("weak").and_then(Value::as_bool).unwrap_or(false) {
                status = "WEAK";
            }
        }
        if purpose == "proactive" {
            let ok = first
                .map(|f| {
                    f["_gate"].get("found").and_then(Value::as_bool).unwrap_or(false)
                        && f.get("coverage").and_then(Value::as_f64).unwrap_or(0.0) >= PROACTIVE_COVERAGE
                })
                .unwrap_or(false);
            if !ok {
                status = "NONE";
            }
        }
        let kept: Vec<Value> = if status == "FOUND" || keep_none {
            ranked
        } else {
            ranked
                .into_iter()
                .filter(|it| {
                    it["_gate"].get("weak").and_then(Value::as_bool).unwrap_or(false)
                        || it["_gate"].get("found").and_then(Value::as_bool).unwrap_or(false)
                })
                .collect()
        };
        let items: Vec<Value> = kept
            .into_iter()
            .take(k)
            .map(|it| {
                let score = it.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                let mut map = match it {
                    Value::Object(map) => map,
                    _ => Map::new(),
                };
                map.retain(|key, _| !key.starts_with('_'));
                map.insert("score".to_string(), json!((score * 10000.0).round() / 10000.0));
                Value::Object(map)
            })
            .collect();

        let items = if status == "NONE" && !keep_none { Vec::new() } else { items };
        json!({
            "status": status,
            "items": items,
            "tokens": tokens.iter().map(|t| &t.fold).collect::<Vec<_>>(),
            "tookMs": started.elapsed().as_millis() as i64,
        })
    }
}

impl Default for MemorySearch {
    fn default() -> Self {
        Self::new()
    }
}
