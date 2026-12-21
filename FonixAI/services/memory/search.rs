// Port of FONIX-GEN1/Fonix/services/memory/search.js.
//
// Recall without any AI, on this PC: query tokens, RRF channel fusion, weighted
// coverage, ACT-R activation, salience and the final score. All of that scoring
// is ported. Not ported: the FTS5 index and the SQL lookups (no SQLite driver
// here), so `MemorySearch::recall` honestly reports NONE instead of inventing
// hits.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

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

/// The search itself. Its index lives in the SQLite database, which this
/// build does not have.
pub struct MemorySearch;

impl MemorySearch {
    pub fn new() -> Self {
        Self
    }

    pub fn db_available(&self) -> bool {
        false
    }

    /// Always NONE: no FTS index to search. Never invents a hit.
    pub fn recall(&self, _input: &Value) -> Value {
        json!({ "status": "NONE", "items": [], "tokens": [], "tookMs": 0 })
    }
}

impl Default for MemorySearch {
    fn default() -> Self {
        Self::new()
    }
}
