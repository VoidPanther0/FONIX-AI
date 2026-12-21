// Port of FONIX-GEN1/Fonix/services/memory/secrets.js.
//
// Memory Core's guard: find passwords, OTPs, card numbers, API keys, private
// keys, CNICs, IBANs and bank accounts in text BEFORE it is stored, and replace
// them with "[redacted <kind>]". Uncertainty means "leave it": numbers are only
// removed with evidence (Luhn / mod-97 / a known shape / a nearby word).
// Pure text in, text out - fully self-contained.
//
// Not ported exactly: the JS uses regex with Unicode properties and lookbehind.
// This is a hand-written scanner covering the same shapes; some of the finer
// sentence-level guards around passwords and weak OTP keywords are simpler.

use std::collections::{HashMap, HashSet};

pub const KINDS: [&str; 9] = [
    "card", "cvv", "otp", "password", "api_key", "private_key", "cnic", "iban", "bank_account",
];

fn rank(kind: &str) -> i32 {
    match kind {
        "private_key" => 0,
        "api_key" => 1,
        "iban" => 2,
        "cnic" => 3,
        "bank_account" => 4,
        "card" => 5,
        "cvv" => 6,
        "otp" => 7,
        "password" => 8,
        _ => 9,
    }
}

const MASK: char = '\u{fffc}';
const MAX_PASSES: usize = 6;

fn placeholder(kind: &str) -> String {
    format!("[redacted {kind}]")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub kind: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactResult {
    pub text: String,
    pub found: Vec<Found>,
}

impl RedactResult {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "text": &self.text,
            "found": self.found.iter().map(|f| serde_json::json!({ "kind": &f.kind })).collect::<Vec<_>>(),
        })
    }
}

// ── Char helpers ────────────────────────────────────────────────────────────

fn starts_with_ci(chars: &[char], at: usize, needle: &str) -> bool {
    let mut i = at;
    for n in needle.chars() {
        let Some(&c) = chars.get(i) else { return false };
        if c.to_lowercase().next() != n.to_lowercase().next() {
            return false;
        }
        i += 1;
    }
    true
}

fn find_ci(chars: &[char], needle: &str, from: usize) -> Option<usize> {
    if needle.is_empty() || from >= chars.len() {
        return None;
    }
    let mut i = from;
    while i < chars.len() {
        if starts_with_ci(chars, i, needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_plain(chars: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || needle.len() > chars.len() {
        return None;
    }
    let mut i = from;
    while i + needle.len() <= chars.len() {
        if &chars[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_start(chars: &[char], i: usize) -> bool {
    i == 0 || !is_word_char(chars[i - 1])
}

fn word_end(chars: &[char], i: usize) -> bool {
    i >= chars.len() || !is_word_char(chars[i])
}

fn text_of(chars: &[char], start: usize, end: usize) -> String {
    let start = start.min(chars.len());
    let end = end.clamp(start, chars.len());
    chars[start..end].iter().copied().collect()
}

fn digit(c: Option<&char>) -> bool {
    c.map(|c| c.is_ascii_digit()).unwrap_or(false)
}

// ── Preparation ────────────────────────────────────────────────────────────

/// Foreign digits -> ASCII, NBSP -> space, dashes -> '-', and existing
/// placeholders masked so their own words cannot make a later number secret.
pub fn prepare(text: &str) -> Vec<char> {
    let mut chars: Vec<char> = Vec::with_capacity(text.len());
    for c in text.chars() {
        let n = c as u32;
        let mapped = if (0x0660..=0x0669).contains(&n) {
            char::from_u32('0' as u32 + (n - 0x0660))
        } else if (0x06f0..=0x06f9).contains(&n) {
            char::from_u32('0' as u32 + (n - 0x06f0))
        } else if (0x0966..=0x096f).contains(&n) {
            char::from_u32('0' as u32 + (n - 0x0966))
        } else if matches!(n, 0x00a0 | 0x2007 | 0x2009 | 0x202f) {
            Some(' ')
        } else if (0x2010..=0x2013).contains(&n) || n == 0x2212 {
            Some('-')
        } else {
            Some(c)
        };
        chars.push(mapped.unwrap_or(c));
    }
    // Mask "[redacted kind]" as U+FFFC of the same length.
    let mut i = 0;
    while i < chars.len() {
        if starts_with_ci(&chars, i, "[redacted ") {
            if let Some(close) = chars[i + 10..].iter().position(|c| *c == ']') {
                let end = i + 10 + close + 1;
                if chars[i + 10..i + 10 + close].iter().all(|c| c.is_ascii_lowercase() || *c == '_') {
                    for slot in &mut chars[i..end] {
                        *slot = MASK;
                    }
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    chars
}

// ── Quantity / year guard ──────────────────────────────────────────────────

const UNIT_WORDS: &str = "rupees rupee rupay rupaye rupiya rupaiye rs pkr inr usd dollars dollar percent \
saal sal year years month months mahine mahina din day days ghante ghanta hour hours hrs \
minute minutes min mins second seconds sec secs baje bajay am pm \
lines line users user log dafa baar times km kg gb mb px items item characters chars digits \
روپے سال بجے فیصد دن منٹ रुपये साल बजे दिन मिनट";
const AFTER_YEAR: &str = "mein main me men se tak ka ki ke ko wala wali میں سے تک کا کی کے کو में से तक का की के को";

fn unit_word(word: &str) -> bool {
    UNIT_WORDS.split_whitespace().any(|u| u == word)
}

fn after_year(word: &str) -> bool {
    AFTER_YEAR.split_whitespace().any(|u| u == word)
}

fn is_year(chars: &[char], start: usize, end: usize) -> bool {
    let s = text_of(chars, start, end);
    if s.len() != 4 || !s.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    s.starts_with("19") || s.starts_with("20")
}

/// "OTP wali transaction Rs 5000 ki thi": a nearby unit or currency word
/// means the number is a quantity, not a secret.
fn looks_like_quantity(chars: &[char], start: usize, end: usize) -> bool {
    let before = text_of(chars, start.saturating_sub(12), start).to_lowercase();
    let trimmed = before.trim_end_matches(&[' ', '\t'][..]);
    for money in ["rs", "rs.", "pkr", "inr", "usd", "rupees", "rupay", "روپے", "रुपये", "$", "₨", "₹", "€", "£"] {
        if trimmed.ends_with(money) {
            return true;
        }
    }
    let mut i = end;
    while chars.get(i) == Some(&' ') || chars.get(i) == Some(&'\t') {
        i += 1;
    }
    if chars.get(i) == Some(&'%') {
        return true;
    }
    let mut j = i;
    while let Some(c) = chars.get(j) {
        if c.is_alphabetic() {
            j += 1;
        } else {
            break;
        }
    }
    let next: String = chars[i..j].iter().copied().collect::<String>().to_lowercase();
    if next.is_empty() {
        return false;
    }
    unit_word(&next) || (after_year(&next) && is_year(chars, start, end))
}

// ── Private keys ──────────────────────────────────────────────────────────

fn base64_like(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')
}

fn find_private_keys(chars: &[char], spans: &mut Vec<Span>) {
    let begin: Vec<char> = "-----BEGIN".chars().collect();
    if find_plain(chars, &begin, 0).is_none() {
        return;
    }
    let mut from = 0;
    while let Some(pos) = find_plain(chars, &begin, from) {
        // "-----BEGIN {label}PRIVATE KEY{ BLOCK}-----"
        let label_start = pos + 11;
        let mut chosen: Option<(usize, bool)> = None;
        for len in 0..=40 {
            let at = label_start + len;
            if starts_with_ci(chars, at, "PRIVATE KEY") {
                chosen = Some((len, starts_with_ci(chars, at + 11, " BLOCK")));
                break;
            }
            match chars.get(at) {
                Some(c) if c.is_ascii_uppercase() || c.is_ascii_digit() || *c == ' ' => continue,
                _ => break,
            }
        }
        let Some((label_len, block)) = chosen else {
            from = pos + 1;
            continue;
        };
        let label = text_of(chars, label_start, label_start + label_len);
        let after_label = label_start + label_len + "PRIVATE KEY".len() + if block { " BLOCK".len() } else { 0 };
        if !starts_with_ci(chars, after_label, "-----") {
            from = pos + 1;
            continue;
        }
        let body_start = after_label + 5;
        let end_line = format!("-----END {label}PRIVATE KEY{}-----", if block { " BLOCK" } else { "" });
        let end = match find_ci(chars, &end_line, body_start) {
            Some(at) => at + end_line.chars().count(),
            None => {
                // Half-pasted key: take the long base64-like chunks only.
                let mut at = body_start;
                let mut last = body_start;
                loop {
                    while chars.get(at).map(|c| c.is_whitespace()).unwrap_or(false) {
                        at += 1;
                    }
                    let run_start = at;
                    while chars.get(at).map(|c| base64_like(*c)).unwrap_or(false) {
                        at += 1;
                    }
                    if at - run_start >= 16 {
                        last = at;
                    } else {
                        break;
                    }
                }
                last
            }
        };
        if end > pos {
            spans.push(Span { start: pos, end, kind: "private_key" });
        }
        from = end.max(pos + 1);
    }
}

// ── API keys ──────────────────────────────────────────────────────────────

fn entropy(token: &str) -> f64 {
    if token.is_empty() {
        return 0.0;
    }
    let mut counts: HashMap<char, usize> = HashMap::new();
    for c in token.chars() {
        *counts.entry(c).or_insert(0) += 1;
    }
    let len = token.chars().count() as f64;
    let mut bits = 0.0;
    for n in counts.values() {
        let p = *n as f64 / len;
        bits -= p * p.log2();
    }
    bits
}

fn wordlike(part: &str) -> bool {
    if part.is_empty() {
        return true;
    }
    if !part.is_ascii() {
        return false;
    }
    let letters = part.chars().take_while(|c| c.is_ascii_alphabetic()).count();
    if letters == part.len() {
        return true;
    }
    if letters > 0 && part[letters..].chars().all(|c| c.is_ascii_digit()) && part.len() - letters <= 4 {
        return true;
    }
    if part.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let digits = part.chars().take_while(|c| c.is_ascii_digit()).count();
    if (1..=4).contains(&digits)
        && part[digits..].chars().all(|c| c.is_ascii_alphabetic())
        && part.len() - digits <= 5
    {
        return true;
    }
    false
}

fn made_of_words(token: &str) -> bool {
    token.split(&['-', '_'][..]).all(wordlike)
}

fn is_uuid_at(chars: &[char], i: usize) -> Option<usize> {
    let hex = |c: char| c.is_ascii_hexdigit();
    let group = |at: usize, n: usize| (0..n).all(|k| chars.get(at + k).map(|c| hex(*c)).unwrap_or(false));
    if group(i, 8) && chars.get(i + 8) == Some(&'-') && group(i + 9, 4)
        && chars.get(i + 13) == Some(&'-') && group(i + 14, 4)
        && chars.get(i + 18) == Some(&'-') && group(i + 19, 4)
        && chars.get(i + 23) == Some(&'-') && group(i + 24, 12)
    {
        return Some(i + 36);
    }
    None
}

fn looks_random(token: &str) -> bool {
    // Remove UUIDs: they identify, they are not keys.
    let mut rest = String::new();
    let chars: Vec<char> = token.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if let Some(end) = is_uuid_at(&chars, i) {
            i = end;
            continue;
        }
        rest.push(chars[i]);
        i += 1;
    }
    if rest.chars().count() < 32 || !rest.chars().any(|c| c.is_ascii_alphabetic()) || !rest.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    if made_of_words(&rest) {
        return false;
    }
    let digit_groups = rest.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).count();
    if digit_groups <= 2 {
        // Code identifier? Most letters sitting in ordinary lowercase words.
        let mut in_words = 0;
        let mut run = String::new();
        let mut chunks: Vec<String> = Vec::new();
        for c in rest.chars() {
            if c.is_ascii_lowercase() {
                run.push(c);
            } else {
                if !run.is_empty() {
                    chunks.push(std::mem::take(&mut run));
                }
            }
        }
        if !run.is_empty() {
            chunks.push(run);
        }
        for chunk in chunks {
            if chunk.chars().count() >= 3 {
                in_words += chunk.chars().count();
            }
        }
        let letters = rest.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if letters > 0 && in_words as f64 >= letters as f64 * 0.8 {
            return false;
        }
    }
    let hex_only = rest.chars().all(|c| c.is_ascii_hexdigit()) || rest.starts_with("0x") && rest[2..].chars().all(|c| c.is_ascii_hexdigit());
    let min_entropy = if hex_only { 3.0 } else { 3.5 };
    entropy(&rest) >= min_entropy
}

fn prefixed_key(token: &str) -> bool {
    let has = |rest: &str, set: &dyn Fn(char) -> bool, min: usize| rest.len() >= min && rest.chars().all(|c| set(c));
    let alnum = |c: char| c.is_ascii_alphanumeric();
    let alnum_dash = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if let Some(rest) = token.strip_prefix("sk-") {
        if has(rest, &alnum_dash, 20) { return true; }
    }
    for prefix in ["sk_live_", "sk_test_", "pk_live_", "pk_test_", "rk_live_", "rk_test_"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            if has(rest, &alnum, 16) { return true; }
        }
    }
    if let Some(rest) = token.strip_prefix("whsec_") {
        if has(rest, &|c: char| c.is_ascii_alphanumeric() || "+/=_-".contains(c), 16) { return true; }
    }
    if let Some(rest) = token.strip_prefix("AIza") {
        if has(rest, &alnum_dash, 30) { return true; }
    }
    for prefix in ["ghp_", "gho_", "ghu_", "ghs_"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            if has(rest, &alnum, 20) { return true; }
        }
    }
    if let Some(rest) = token.strip_prefix("github_pat_") {
        if has(rest, &|c: char| c.is_ascii_alphanumeric() || c == '_', 20) { return true; }
    }
    for prefix in ["xoxb-", "xoxp-", "xoxa-"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            if has(rest, &|c: char| c.is_ascii_alphanumeric() || c == '-', 10) { return true; }
        }
    }
    if let Some(rest) = token.strip_prefix("AKIA") {
        if rest.len() == 16 && rest.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
            return true;
        }
    }
    for prefix in ["polar_", "hf_", "gsk_"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            if has(rest, &|c: char| c.is_ascii_alphanumeric() || c == '_', 20) { return true; }
        }
    }
    if let Some(rest) = token.strip_prefix("sb_secret_") {
        if has(rest, &alnum_dash, 16) { return true; }
    }
    false
}

fn wordy_prefix(token: &str) -> bool {
    token.starts_with("sk-") || token.starts_with("polar_") || token.starts_with("hf_")
}

fn file_ext_after(chars: &[char], end: usize) -> bool {
    if chars.get(end) != Some(&'.') {
        return false;
    }
    let Some(first) = chars.get(end + 1) else { return false };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let mut i = end + 2;
    let mut n = 0;
    while let Some(c) = chars.get(i) {
        if c.is_ascii_alphanumeric() && n < 4 {
            i += 1;
            n += 1;
        } else {
            break;
        }
    }
    n >= 1 && chars.get(i).map(|c| !c.is_ascii_alphanumeric()).unwrap_or(true)
}

fn hash_label_before(chars: &[char], start: usize) -> bool {
    let window: String = text_of(chars, start.saturating_sub(16), start).to_lowercase();
    let trimmed = window.trim_end_matches(&[' ', ':', '=', '#'][..]);
    if trimmed.ends_with("commit") || trimmed.ends_with("md5") || trimmed.ends_with("hash") || trimmed.ends_with("checksum") {
        return true;
    }
    let last = trimmed.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').filter(|s| !s.is_empty()).last().unwrap_or("");
    last == "sha" || last == "sha1" || last == "sha256" || last == "sha-1" || last == "sha-256"
}

fn find_api_keys(chars: &[char], spans: &mut Vec<Span>, has_digit: bool) {
    let alnum_dash = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut i = 0;
    while i < chars.len() {
        if !alnum_dash(chars[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && alnum_dash(chars[i]) {
            i += 1;
        }
        let token = text_of(chars, start, i);
        if prefixed_key(&token) {
            if wordy_prefix(&token) && (!token.chars().any(|c| c.is_ascii_digit()) || made_of_words(&token)) {
                continue;
            }
            spans.push(Span { start, end: i, kind: "api_key" });
            continue;
        }
        if !has_digit || token.chars().count() < 32 {
            continue;
        }
        if !looks_random(&token) || file_ext_after(chars, i) || hash_label_before(chars, start) {
            continue;
        }
        spans.push(Span { start, end: i, kind: "api_key" });
    }

    // JSON Web Tokens: eyJ.... .
    let mut from = 0;
    while let Some(pos) = find_ci(chars, "eyj", from) {
        if pos > 0 && is_word_char(chars[pos - 1]) {
            from = pos + 1;
            continue;
        }
        let part = |at: usize, min: usize, allow_empty: bool| -> Option<usize> {
            let mut j = at;
            while let Some(c) = chars.get(j) {
                if c.is_ascii_alphanumeric() || *c == '_' || *c == '-' {
                    j += 1;
                } else {
                    break;
                }
            }
            let n = j - at;
            if allow_empty && n == 0 { Some(j) } else if n >= min { Some(j) } else { None }
        };
        let end = part(pos, 5, false)
            .and_then(|a| {
                if chars.get(a) == Some(&'.') { part(a + 1, 5, false) } else { None }
            })
            .and_then(|b| {
                if chars.get(b) == Some(&'.') { part(b + 1, 0, true) } else { None }
            });
        match end {
            Some(end) => {
                spans.push(Span { start: pos, end, kind: "api_key" });
                from = end;
            }
            None => from = pos + 1,
        }
    }
}

// ── Cards ──────────────────────────────────────────────────────────────────

fn luhn(digits: &str) -> bool {
    let mut sum = 0u32;
    let mut double = false;
    for c in digits.chars().rev() {
        let Some(d) = c.to_digit(10) else { return false };
        let mut n = d;
        if double {
            n *= 2;
            if n > 9 {
                n -= 9;
            }
        }
        sum += n;
        double = !double;
    }
    sum % 10 == 0
}

#[derive(Clone, Copy)]
struct Group {
    at: usize,
    len: usize,
}

fn card_shape(groups: &[Group], from: usize, to: usize, whole: bool) -> bool {
    let count = to - from + 1;
    if count == 1 {
        return true;
    }
    if !whole && count > 5 {
        return false;
    }
    let lens: Vec<usize> = (from..=to).map(|i| groups[i].len).collect();
    let joined: Vec<String> = lens.iter().map(|n| n.to_string()).collect();
    if matches!(joined.join("-").as_str(), "4-4-4-4" | "4-4-4-4-3" | "4-6-5" | "4-6-4") {
        return true;
    }
    let size = lens[0];
    if !whole || size > 4 {
        return false;
    }
    lens.iter().enumerate().all(|(i, len)| if i < count - 1 { *len == size } else { *len <= size })
}

fn find_cards(chars: &[char], spans: &mut Vec<Span>) {
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // \d(?:[ -]?\d)*
        let start = i;
        i += 1;
        while i < chars.len() {
            if chars[i].is_ascii_digit() {
                i += 1;
            } else if (chars[i] == ' ' || chars[i] == '-') && chars.get(i + 1).map(|c| c.is_ascii_digit()).unwrap_or(false) {
                i += 2;
            } else {
                break;
            }
        }
        let end = i;
        let run: Vec<char> = chars[start..end].to_vec();
        if run.len() < 13 {
            continue;
        }
        let prev = if start > 0 { chars[start - 1] } else { ' ' };
        let next = chars.get(end).copied().unwrap_or(' ');
        if prev.is_ascii_alphabetic() || prev == '_' || prev == '+' || next.is_ascii_alphabetic() || next == '_' {
            continue;
        }
        if (prev == '.' || prev == ',') && start >= 2 && chars[start - 2].is_ascii_digit() {
            continue;
        }
        let mut groups: Vec<Group> = Vec::new();
        let mut group_at = 0;
        for (idx, c) in run.iter().enumerate() {
            if *c == ' ' || *c == '-' {
                groups.push(Group { at: group_at, len: idx - group_at });
                group_at = idx + 1;
            }
        }
        groups.push(Group { at: group_at, len: run.len() - group_at });
        if run.len() - (groups.len() - 1) < 13 {
            continue;
        }
        // IMEI is a phone identity, not a card.
        let before: String = text_of(chars, start.saturating_sub(28), start).to_lowercase();
        if let Some(imei_at) = before.rfind("imei") {
            let after: String = before[imei_at + 4..].chars().filter(|c| !c.is_ascii_digit()).collect();
            let before_chars: Vec<char> = before.chars().collect();
            let imei_char = before[..imei_at].chars().count();
            if after.chars().count() <= 20 && word_start(&before_chars, imei_char) {
                continue;
            }
        }

        let mut gi = 0;
        while gi < groups.len() {
            let lead = run[groups[gi].at].to_digit(10).unwrap_or(0);
            if !(2..=6).contains(&lead) {
                gi += 1;
                continue;
            }
            let mut ends: Vec<usize> = Vec::new();
            let mut digits = 0;
            let mut j = gi;
            while j < groups.len() && digits + groups[j].len <= 19 {
                digits += groups[j].len;
                if digits >= 13 {
                    ends.push(j);
                }
                j += 1;
            }
            let mut advanced = false;
            for &last in ends.iter().rev() {
                let whole = gi == 0 && last == groups.len() - 1;
                if !card_shape(&groups, gi, last, whole) {
                    continue;
                }
                let from = groups[gi].at;
                let to = groups[last].at + groups[last].len;
                let number: String = run[from..to].iter().copied().filter(|c| c.is_ascii_digit()).collect();
                let first = number.chars().next().and_then(|c| c.to_digit(10)).unwrap_or(0);
                let second = number.chars().nth(1).and_then(|c| c.to_digit(10)).unwrap_or(0);
                let start_ok = (first == 2 && (2..=7).contains(&second)) || (3..=6).contains(&first);
                if !start_ok || !luhn(&number) {
                    continue;
                }
                spans.push(Span { start: start + from, end: start + to, kind: "card" });
                gi = last + 1;
                advanced = true;
                break;
            }
            if !advanced {
                gi += 1;
            }
        }
    }
}

// ── CVV ────────────────────────────────────────────────────────────────────

const CVV_KEYWORDS: [&str; 8] = [
    "cvv", "cvc", "cv2", "security code", "security-code", "card verification code",
    "card verification value", "card verification number",
];

fn find_cvvs(chars: &[char], spans: &mut Vec<Span>) {
    for keyword in CVV_KEYWORDS {
        let mut from = 0;
        while let Some(pos) = find_ci(chars, keyword, from) {
            let end = pos + keyword.chars().count();
            from = end;
            if !word_start(chars, pos) || !word_end(chars, end) {
                continue;
            }
            let mut i = end;
            let stop = |c: char| c.is_ascii_digit() || matches!(c, '\n' | '.' | '!' | '?' | '۔' | ',' | ';' | '،' | '؛' | MASK);
            while i < chars.len() && i - end <= 16 && !stop(chars[i]) {
                i += 1;
            }
            let mut j = i;
            while j < chars.len() && chars[j].is_ascii_digit() && j - i < 4 {
                j += 1;
            }
            let n = j - i;
            if !(3..=4).contains(&n) {
                continue;
            }
            if digit(chars.get(j)) {
                continue;
            }
            if chars.get(j) == Some(&'-') && digit(chars.get(j + 1)) {
                continue;
            }
            if matches!(chars.get(j).copied(), Some('.') | Some(':') | Some('/')) && digit(chars.get(j + 1)) {
                continue;
            }
            if looks_like_quantity(chars, i, j) {
                continue;
            }
            spans.push(Span { start: i, end: j, kind: "cvv" });
        }
    }
}

// ── OTP / PIN ──────────────────────────────────────────────────────────────

const OTP_STRONG: [&str; 6] = ["otp", "o t p", "o.t.p", "one time password", "passcode", "pass code"];
const OTP_WEAK: [&str; 2] = ["code", "pin"];
const OTP_PREFIXES: [&str; 20] = [
    "verification", "confirmation", "security", "login", "auth", "authentication", "2fa", "sms",
    "activation", "otp", "atm", "upi", "debit", "credit", "card", "sim", "transaction",
    "سکیورٹی", "تصدیقی", "सत्यापन",
];
const CODE_NOT_SECRET: &str = "promo coupon discount voucher referral refer invite area zip postal post country \
dialing dial city std branch swift sort ifsc hs product item sku model part color colour hex employee student \
course subject tracking booking error status exit response http source qr bar morse dress cheat machine binary \
html css python javascript js java vs studio visual";

fn sentence_end(c: char) -> bool {
    matches!(c, '!' | '?' | '۔' | '\n' | MASK)
}

fn code_at(chars: &[char], i: usize) -> Option<(usize, usize)> {
    let tail_bad = |end: usize| -> bool {
        if digit(chars.get(end)) {
            return true;
        }
        if matches!(chars.get(end).copied(), Some(' ') | Some('-')) && digit(chars.get(end + 1)) {
            return true;
        }
        if matches!(chars.get(end).copied(), Some('.') | Some(',') | Some(':') | Some('/')) && digit(chars.get(end + 1)) {
            return true;
        }
        matches!(chars.get(end), Some(c) if c.is_alphabetic() || *c == '_')
    };
    // 482-913
    if i + 7 <= chars.len()
        && chars[i].is_ascii_digit()
        && chars[i + 1].is_ascii_digit()
        && chars[i + 2].is_ascii_digit()
        && chars[i + 3] == '-'
        && chars[i + 4].is_ascii_digit()
        && chars[i + 5].is_ascii_digit()
        && chars[i + 6].is_ascii_digit()
        && !tail_bad(i + 7)
    {
        return Some((i, i + 7));
    }
    if !chars.get(i).map(|c| c.is_ascii_digit()).unwrap_or(false) {
        return None;
    }
    let mut j = i;
    let mut digits = 0;
    while digits < 8 {
        if chars.get(j).map(|c| c.is_ascii_digit()).unwrap_or(false) {
            digits += 1;
            j += 1;
        } else {
            break;
        }
        if digits < 8 && chars.get(j) == Some(&' ') && digit(chars.get(j + 1)) {
            j += 1;
        }
    }
    if digits < 4 || tail_bad(j) {
        return None;
    }
    Some((i, j))
}

fn copula_before(chars: &[char], i: usize) -> bool {
    // Ends just before i with is/hai/hay/hy/ہے/है/[:=]
    let window: String = text_of(chars, i.saturating_sub(8), i).to_lowercase();
    let trimmed = window.trim_end_matches(&[' ', '\t'][..]);
    trimmed.ends_with(":") || trimmed.ends_with("=") || ["is", "hai", "hay", "hy", "ہے", "है"].iter().any(|w| trimmed.ends_with(*w))
}

fn code_in_window(chars: &[char], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    let limit = from + 48;
    let mut first: Option<(usize, usize)> = None;
    while i < limit && i < chars.len() {
        if sentence_end(chars[i]) {
            break;
        }
        if let Some((start, end)) = code_at(chars, i) {
            if !looks_like_quantity(chars, start, end) {
                if copula_before(chars, start) {
                    return Some((start, end));
                }
                if first.is_none() {
                    first = Some((start, end));
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    first
}

fn find_otps(chars: &[char], spans: &mut Vec<Span>) {
    // Strong keywords.
    for keyword in OTP_STRONG {
        let mut from = 0;
        while let Some(pos) = find_ci(chars, keyword, from) {
            let end = pos + keyword.chars().count();
            from = end;
            if !word_start(chars, pos) || !word_end(chars, end) {
                continue;
            }
            if let Some((s, e)) = code_in_window(chars, end) {
                spans.push(Span { start: s, end: e, kind: "otp" });
            }
            if let Some((s, e)) = code_before(chars, pos, true) {
                spans.push(Span { start: s, end: e, kind: "otp" });
            }
        }
    }
    // Weak keywords: "code", "pin" - stronger evidence needed.
    for keyword in OTP_WEAK {
        let mut from = 0;
        while let Some(pos) = find_ci(chars, keyword, from) {
            let end = pos + keyword.chars().count();
            from = end;
            if !word_start(chars, pos) || !word_end(chars, end) {
                continue;
            }
            let previous_word: String = text_of(chars, pos.saturating_sub(14), pos).to_lowercase();
            let previous = previous_word.split(|c: char| !c.is_alphabetic()).filter(|s| !s.is_empty()).last().unwrap_or("");
            if CODE_NOT_SECRET.split_whitespace().any(|w| w == previous) {
                continue;
            }
            let strong = OTP_PREFIXES.iter().any(|p| previous == *p);
            let postal = keyword == "pin" && previous == "code";
            // Gap: is / hai / number / : / =
            let mut i = end;
            for _ in 0..3 {
                while chars.get(i) == Some(&' ') {
                    i += 1;
                }
                let word_start_at = i;
                while chars.get(i).map(|c| c.is_alphabetic()).unwrap_or(false) {
                    i += 1;
                }
                let word: String = text_of(chars, word_start_at, i).to_lowercase();
                if matches!(word.as_str(), "is" | "hai" | "hay" | "number" | "no" | "ye" | "to" | "mera" | "my") {
                    continue;
                }
                break;
            }
            while matches!(chars.get(i).copied(), Some(':') | Some('=') | Some('#') | Some('-')) {
                i += 1;
            }
            while chars.get(i) == Some(&' ') {
                i += 1;
            }
            if let Some((s, e)) = code_at(chars, i) {
                let digits = text_of(chars, s, e).chars().filter(|c| c.is_ascii_digit()).count();
                let postal_hit = postal && (digits == 5 || digits == 6);
                if !postal_hit && !looks_like_quantity(chars, s, e) {
                    spans.push(Span { start: s, end: e, kind: "otp" });
                }
            }
            if !postal && strong {
                if let Some((s, e)) = code_before(chars, pos, true) {
                    spans.push(Span { start: s, end: e, kind: "otp" });
                }
            }
        }
    }
}

/// "4821 mera pin hai": a code just before the keyword.
fn code_before(chars: &[char], keyword_at: usize, strong: bool) -> Option<(usize, usize)> {
    let from = keyword_at.saturating_sub(64);
    let window: Vec<char> = chars[from..keyword_at].to_vec();
    // Walk back over optional owner words and copulas.
    let mut end = window.len();
    let trim_spaces = |end: &mut usize, w: &[char]| {
        while *end > 0 && w[*end - 1] == ' ' {
            *end -= 1;
        }
    };
    trim_spaces(&mut end, &window);
    let mut had_copula = false;
    let mut had_owner = false;
    for _ in 0..3 {
        let mut start = end;
        while start > 0 && window[start - 1].is_alphabetic() {
            start -= 1;
        }
        let word: String = window[start..end].iter().copied().collect::<String>().to_lowercase();
        if matches!(word.as_str(), "is" | "hai" | "hay" | "hy" | "ہے" | "है") && !had_copula {
            had_copula = true;
            end = start;
            trim_spaces(&mut end, &window);
        } else if matches!(word.as_str(), "my" | "mera" | "meri" | "the" | "your" | "apka" | "aapka")
            && !had_owner
        {
            had_owner = true;
            end = start;
            trim_spaces(&mut end, &window);
        } else {
            break;
        }
    }
    if !strong && !had_copula && !had_owner {
        return None;
    }
    let mut start = end;
    while start > 0 && window[start - 1].is_ascii_digit() {
        start -= 1;
    }
    let n = end - start;
    if !(4..=8).contains(&n) {
        return None;
    }
    if start > 0 && (window[start - 1].is_ascii_alphanumeric() || window[start - 1] == '_' || window[start - 1] == '+') {
        return None;
    }
    if start > 1 && window[start - 1] == ' ' && window[start - 2].is_ascii_digit() {
        return None;
    }
    let abs_start = from + start;
    let abs_end = from + end;
    if looks_like_quantity(chars, abs_start, abs_end) {
        return None;
    }
    let lead: String = text_of(chars, abs_start.saturating_sub(24), abs_start).to_lowercase();
    let last_word = lead
        .trim_end()
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .last()
        .unwrap_or("");
    if matches!(last_word, "in" | "since" | "from" | "until" | "till" | "by" | "during" | "year" | "saal" | "sal" | "san" | "سال" | "साल") {
        return None;
    }
    Some((abs_start, abs_end))
}

// ── CNIC ──────────────────────────────────────────────────────────────────

const CNIC_KEYWORDS: [&str; 9] = [
    "cnic", "nic", "shanakhti", "shnakhti", "shinakhti", "id card", "identity card", "national id", "شناختی",
];

/// Case-insensitive keyword with non-letter boundaries (a tiny `\b...\b`).
fn has_keyword(text: &str, keyword: &str) -> bool {
    if keyword.is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(keyword) {
        let at = from + pos;
        let end = at + keyword.len();
        let before_ok = at == 0 || !lower[..at].chars().last().map(|c| c.is_alphanumeric()).unwrap_or(false);
        let after_ok = end >= lower.len() || !lower[end..].chars().next().map(|c| c.is_alphanumeric()).unwrap_or(false);
        if before_ok && after_ok {
            return true;
        }
        from = at + keyword.len().max(1);
    }
    false
}

fn find_cnics(chars: &[char], spans: &mut Vec<Span>) {
    let mut i = 0;
    while i < chars.len() {
        // Dashed: 5-7-1
        if chars[i].is_ascii_digit() && (i == 0 || !chars[i - 1].is_ascii_digit()) {
            let mut j = i;
            let mut ok = true;
            for (n, want) in [(5usize, false), (7, false), (1, true)] {
                for _ in 0..n {
                    if !chars.get(j).map(|c| c.is_ascii_digit()).unwrap_or(false) {
                        ok = false;
                        break;
                    }
                    j += 1;
                }
                if !ok {
                    break;
                }
                if !want && chars.get(j) == Some(&'-') {
                    j += 1;
                }
            }
            if ok && !digit(chars.get(j)) && j - i >= 13 {
                spans.push(Span { start: i, end: j, kind: "cnic" });
                i = j;
                continue;
            }
        }
        i += 1;
    }
    // Plain 13 digits (or 5 7 1 with spaces) near a keyword.
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() || (i > 0 && (chars[i - 1].is_ascii_digit() || chars[i - 1] == '+')) {
            i += 1;
            continue;
        }
        let mut j = i;
        let mut digits = 0;
        while digits < 13 {
            match chars.get(j) {
                Some(c) if c.is_ascii_digit() => {
                    digits += 1;
                    j += 1;
                }
                Some(c) if *c == ' ' && (digits == 5 || digits == 12) => {
                    j += 1;
                }
                _ => break,
            }
        }
        if digits == 13 && !digit(chars.get(j)) {
            let before: String = text_of(chars, i.saturating_sub(48), i).to_lowercase();
            let after: String = text_of(chars, j, j + 32).to_lowercase();
            let near = CNIC_KEYWORDS.iter().any(|k| has_keyword(&before, k) || has_keyword(&after, k));
            if near {
                spans.push(Span { start: i, end: j, kind: "cnic" });
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

// ── IBAN ─────────────────────────────────────────────────────────────────

fn mod97(iban: &str) -> bool {
    let chars: Vec<char> = iban.chars().collect();
    let moved: String = chars[4.min(chars.len())..]
        .iter()
        .chain(chars[..4.min(chars.len())].iter())
        .copied()
        .collect::<String>()
        .to_uppercase();
    let mut rem: u64 = 0;
    for c in moved.chars() {
        if let Some(d) = c.to_digit(10) {
            rem = (rem * 10 + d as u64) % 97;
        } else if c.is_ascii_uppercase() {
            let v = c as u64 - 'A' as u64 + 10;
            rem = (rem * 100 + v) % 97;
        } else {
            return false;
        }
    }
    rem == 1
}

fn find_ibans(chars: &[char], spans: &mut Vec<Span>) {
    // Pakistan's shape is unmistakable, with or without separators.
    let mut i = 0;
    while i < chars.len() {
        if starts_with_ci(chars, i, "pk") && word_start(chars, i) {
            let mut j = i + 2;
            while chars.get(j) == Some(&' ') || chars.get(j) == Some(&'-') {
                j += 1;
            }
            let mut digits = 0;
            while digits < 2 {
                if chars.get(j).map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    digits += 1;
                    j += 1;
                } else {
                    break;
                }
            }
            while chars.get(j) == Some(&' ') || chars.get(j) == Some(&'-') {
                j += 1;
            }
            let mut letters = 0;
            while letters < 4 {
                if chars.get(j).map(|c| c.is_ascii_alphabetic()).unwrap_or(false) {
                    letters += 1;
                    j += 1;
                } else {
                    break;
                }
            }
            let mut total = 0;
            while total < 16 {
                if chars.get(j).map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    total += 1;
                    j += 1;
                } else if (chars.get(j) == Some(&' ') || chars.get(j) == Some(&'-'))
                    && chars.get(j + 1).map(|c| c.is_ascii_digit()).unwrap_or(false)
                {
                    j += 1;
                } else {
                    break;
                }
            }
            if digits == 2 && letters == 4 && total == 16 && !digit(chars.get(j)) {
                spans.push(Span { start: i, end: j, kind: "iban" });
                i = j;
                continue;
            }
        }
        i += 1;
    }

    // Generic IBAN: two letters, two digits, 11..30 alphanumerics, mod-97.
    let mut i = 0;
    while i + 4 <= chars.len() {
        if chars[i].is_ascii_alphabetic()
            && chars[i + 1].is_ascii_alphabetic()
            && chars[i + 2].is_ascii_digit()
            && chars[i + 3].is_ascii_digit()
            && word_start(chars, i)
        {
            let head: String = chars[i..i + 4].iter().copied().collect();
            let mut j = i + 4;
            while chars.get(j).map(|c| c.is_ascii_alphanumeric()).unwrap_or(false) {
                j += 1;
            }
            let body: String = chars[i + 4..j].iter().copied().collect();
            if (11..=30).contains(&body.chars().count()) && !chars.get(j).map(|c| c.is_ascii_alphanumeric()).unwrap_or(false) {
                if mod97(&format!("{head}{body}")) {
                    spans.push(Span { start: i, end: j, kind: "iban" });
                    i = j;
                    continue;
                }
            }
            // Grouped form: "PK36 SCBL 0000 1234 5678 9012 3456" style.
            let mut compact = head.clone();
            let mut at = i + 4;
            let mut ends: Vec<(usize, String)> = Vec::new();
            while compact.chars().count() < 34 {
                if chars.get(at) != Some(&' ') {
                    break;
                }
                let mut k = at + 1;
                while chars.get(k).map(|c| c.is_ascii_alphanumeric()).unwrap_or(false) && k - at <= 4 {
                    k += 1;
                }
                if k == at + 1 {
                    break;
                }
                let group: String = chars[at + 1..k].iter().copied().collect();
                compact.push_str(&group);
                at = k;
                let n = compact.chars().count();
                if (15..=34).contains(&n) {
                    ends.push((at, compact.clone()));
                }
                if group.chars().count() < 4 {
                    break;
                }
            }
            let mut done = false;
            for (end, text) in ends.iter().rev() {
                let body_text: String = text.chars().skip(4).collect();
                if body_text.chars().any(|c| c.is_ascii_digit()) && mod97(text) {
                    spans.push(Span { start: i, end: *end, kind: "iban" });
                    i = *end;
                    done = true;
                    break;
                }
            }
            if done {
                continue;
            }
        }
        i += 1;
    }
}

// ── Bank account ─────────────────────────────────────────────────────────

const ACCOUNT_KEYWORDS: [&str; 6] = ["account number", "account no", "account #", "a/c", "acct", "khata number"];

fn find_bank_accounts(chars: &[char], spans: &mut Vec<Span>) {
    for keyword in ACCOUNT_KEYWORDS {
        let mut from = 0;
        while let Some(pos) = find_ci(chars, keyword, from) {
            let end = pos + keyword.chars().count();
            from = end;
            let mut i = end;
            let stop = |c: char| c.is_ascii_digit() || matches!(c, '\n' | '.' | '!' | '?' | '۔' | ',' | ';' | '،' | '؛' | MASK);
            while i < chars.len() && i - end <= 24 && !stop(chars[i]) {
                i += 1;
            }
            if !chars.get(i).map(|c| c.is_ascii_digit()).unwrap_or(false) {
                continue;
            }
            let start = i;
            let mut j = i;
            let mut last_digit = i;
            while j < chars.len() {
                if chars[j].is_ascii_digit() {
                    last_digit = j;
                    j += 1;
                } else if (chars[j] == ' ' || chars[j] == '-') && chars.get(j + 1).map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    j += 1;
                } else {
                    break;
                }
            }
            if start > 0 && (chars[start - 1].is_ascii_alphabetic() || chars[start - 1] == '_' || chars[start - 1] == '+') {
                continue;
            }
            let run: String = chars[start..=last_digit].iter().copied().collect();
            let digits = run.chars().filter(|c| c.is_ascii_digit()).count();
            // Date shapes are not accounts.
            let date_like = run.chars().filter(|c| *c == '-').count() == 2
                && digits >= 6
                && (run.starts_with("19") || run.starts_with("20") || run.split('-').count() == 3);
            if date_like {
                continue;
            }
            let mut length = run.chars().count();
            if !(8..=20).contains(&digits) {
                let lead = run.chars().take_while(|c| c.is_ascii_digit()).count();
                if !(8..=20).contains(&lead) {
                    continue;
                }
                length = lead;
            }
            spans.push(Span { start, end: start + length, kind: "bank_account" });
        }
    }
}

// ── Passwords ────────────────────────────────────────────────────────────

const PW_ORDINARY: &str = "the a an my your his her their our its this that these those it he she we they you me \
not no yes too very so also still now just only always never ever what which where when why how who \
same different there here in on at for of to with by from as like than then and or but if because \
being been be am are was were is going gone get got set kept stored saved written required needed need \
protected encrypted hashed case sensitive something nothing anything everything unknown known \
secret private public personal confidential important compromised leaked stolen hacked expired \
changed updated reset shared lost forgotten forgot working fine done ready available null none undefined \
correct incorrect wrong invalid valid right true false empty blank missing hidden visible long short \
old new bad good weak strong simple easy hard secure safe unsafe optional mandatory default temporary \
random unique please pls thanks ok okay sure probably maybe actually really already mine yours \
hai hain tha thi ho hoga hogi hota hoti hua hui gaya gayi kya kia kyun kyu kab kahan kidhar kaise \
kaisa kaun kon kis jis jo wo woh ye yeh yah us un mera meri mere tera teri tere tumhara tumhari \
apka aapka apna apni apne uska uski iska iski inka unka hamara humara sabka koi kuch sab har ek \
nahi nahin nhi nai na mat haan han ji galat ghalat sahi theek thik purana purani naya nayi lamba \
chota bara mushkil asaan asan kamzor mazboot mehfooz yaad yad bhool bhul maloom malum pata zaroori \
lazmi wohi wahi yehi yahi aisa waisa itna bohat bohot bahut kafi thora bilkul sirf bas abhi ab phir \
bhi hi toh tou lekin magar aur ya par pe mein main ko se ka ki ke tak liye wala wali bhai yaar yar \
dost sir janab shayad zaroor change badal badlo badla badalna likho likha likh batao bata btao bta \
bataya dalo daalo dala daal lagao laga lagaya rakho rakha rakh bhejo bheja bhej send do de dena dedo \
diya dia karo kar karna karni kiya chahiye chahye mila dekho dekha yahan wahan alag khali gayab band \
save leak hack expire block blocked lock locked open closed enabled disabled on off pehle baad \
string str text varchar char boolean bool number int any object type nil \
show hide view copy paste enter click tap dikhao chupao dabao";

fn ordinary_word(word: &str) -> bool {
    if PW_ORDINARY.split_whitespace().any(|w| w == word) {
        return true;
    }
    let parts: Vec<&str> = word.split(&[' ', '-'][..]).filter(|p| !p.is_empty()).collect();
    parts.len() > 1 && parts.iter().all(|p| PW_ORDINARY.split_whitespace().any(|w| w == *p))
}

const PW_KEYWORDS: [&str; 6] = ["password", "passwd", "passcode", "passphrase", "pwd", "pass"];

fn find_passwords(chars: &[char], spans: &mut Vec<Span>) {
    for keyword in PW_KEYWORDS {
        let mut from = 0;
        while let Some(pos) = find_ci(chars, keyword, from) {
            let end = pos + keyword.chars().count();
            from = end;
            if !word_end(chars, end) {
                continue;
            }
            // "pass"/"pwd" only with = or : after them.
            if matches!(keyword, "pass" | "pwd") {
                let mut k = end;
                while chars.get(k) == Some(&' ') {
                    k += 1;
                }
                if !matches!(chars.get(k).copied(), Some(':') | Some('=')) {
                    continue;
                }
            }
            let mut at = end;
            // Particle: "password to Abc123 hai"
            for _ in 0..2 {
                let save = at;
                while chars.get(at) == Some(&' ') {
                    at += 1;
                }
                let word_start_at = at;
                while chars.get(at).map(|c| c.is_alphabetic()).unwrap_or(false) {
                    at += 1;
                }
                let word: String = text_of(chars, word_start_at, at).to_lowercase();
                if matches!(word.as_str(), "to" | "toh" | "tou" | "ye" | "yeh" | "yah") {
                    continue;
                }
                at = save;
                break;
            }
            // Head: quotes, spaces, copula, separators.
            let mut head = String::new();
            let mut quoted_head = false;
            if matches!(chars.get(at).copied(), Some('"') | Some('\'') | Some('“') | Some('”') | Some('’')) {
                quoted_head = true;
                at += 1;
            }
            while chars.get(at) == Some(&' ') {
                at += 1;
            }
            let mut word_end_at = at;
            while chars.get(word_end_at).map(|c| c.is_alphabetic()).unwrap_or(false) {
                word_end_at += 1;
            }
            let copula: String = text_of(chars, at, word_end_at).to_lowercase();
            let is_copula = matches!(copula.as_str(), "is" | "hai" | "hay" | "hy" | "ہے" | "है");
            if is_copula {
                head = "copula".to_string();
                at = word_end_at;
                while chars.get(at) == Some(&' ') {
                    at += 1;
                }
            }
            let mut assign = false;
            {
                let mut k = at;
                while matches!(chars.get(k).copied(), Some(':') | Some('=') | Some('-') | Some('>')) {
                    if matches!(chars.get(k).copied(), Some(':') | Some('=')) {
                        assign = true;
                    }
                    k += 1;
                }
                if k > at {
                    at = k;
                    while chars.get(at) == Some(&' ') {
                        at += 1;
                    }
                }
            }
            if head.is_empty() && !assign {
                if quoted_head {
                    let _ = quote_start(chars, at);
                } else {
                    // Need a space right after the keyword.
                    if !matches!(chars.get(at).copied(), Some(' ') | Some('\t')) {
                        continue;
                    }
                    while matches!(chars.get(at).copied(), Some(' ') | Some('\t')) {
                        at += 1;
                    }
                }
            }

            // Token.
            let (mut token, mut start) = if let Some((content_start, content_end, _close_at)) = quote_at(chars, at) {
                (text_of(chars, content_start, content_end), content_start)
            } else {
                let mut j = at;
                while j < chars.len() && !chars[j].is_whitespace() {
                    j += 1;
                }
                (text_of(chars, at, j), at)
            };
            if token.is_empty() {
                continue;
            }
            // Leading brackets are not part of it.
            let lead: String = token.chars().take_while(|c| matches!(*c, '(' | '"' | '\'' | '“' | '‘' | '[' | '{' | '<')).collect();
            if !lead.is_empty() {
                token = token[lead.len()..].to_string();
                start += lead.chars().count();
            }
            if token.chars().count() > 128 || token.contains(MASK) {
                continue;
            }
            // "?password=Abc123&user=ali"
            if assign {
                if let Some(amp) = token.find('&') {
                    let rest = &token[amp + 1..];
                    if rest.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false) && rest.contains('=') {
                        token = token[..amp].to_string();
                    }
                }
            }
            let lower = token.to_lowercase();
            if lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("www.")
                || lower.contains("://")
                || lower.starts_with("~/")
                || lower.starts_with("./")
                || lower.starts_with("/")
                || token.chars().all(|c| matches!(c, '*' | '•' | '●' | '·'))
                || token.chars().all(|c| c.is_ascii_digit() || c == '%')
                || token.chars().all(|c| c.is_ascii_digit() || matches!(c, '/' | ':' | '.' | ',' | '-'))
            {
                continue;
            }
            let token: String = token
                .trim_end_matches(|c: char| matches!(c, ')' | ']' | '}' | '>' | '"' | '\'' | '”' | '’' | '.' | ',' | ';' | ':' | '۔' | '،'))
                .to_string();
            if token.is_empty() {
                continue;
            }
            let signal = token.chars().any(|c| c.is_ascii_digit() || matches!(c, '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*' | '+' | '=' | '?' | '~' | '|' | '\\' | '_'));
            let ordinary = ordinary_word(&lower);
            let digits_only = token.chars().all(|c| c.is_ascii_digit());
            let end_at = start + token.chars().count();
            if digits_only && looks_like_quantity(chars, start, end_at) {
                continue;
            }
            // Is a copula right after it? ("password sunshine hai")
            let mut k = end_at;
            while chars.get(k) == Some(&' ') {
                k += 1;
            }
            let mut closed_word_end = k;
            while chars.get(closed_word_end).map(|c| c.is_alphabetic()).unwrap_or(false) {
                closed_word_end += 1;
            }
            let closed: String = text_of(chars, k, closed_word_end).to_lowercase();
            let closed = matches!(closed.as_str(), "hai" | "hay" | "hy" | "he" | "tha" | "ہے" | "تھا" | "है" | "था");
            let ok = if assign {
                token.chars().count() >= 3
                    && !ordinary
                    && (signal || !token.chars().all(|c| !c.is_ascii()))
            } else if !head.is_empty() {
                if signal {
                    token.chars().count() >= 3
                } else if quoted_head {
                    !ordinary
                } else {
                    token.chars().count() >= 3
                        && !ordinary
                        && token.chars().all(|c| c.is_ascii_alphabetic() || matches!(c, '\'' | '’' | '-'))
                        && closed
                }
            } else if signal {
                let min = if closed { 3 } else if digits_only { 4 } else { 6 };
                token.chars().count() >= min && !token.contains('@')
            } else if quoted_head {
                token.chars().count() >= 3 && !ordinary && closed
            } else {
                false
            };
            if ok {
                spans.push(Span { start, end: end_at, kind: "password" });
            }
        }
    }

    // URL credentials: scheme://user:password@host
    if chars.iter().any(|c| *c == ':') {
        let mut i = 0;
        while i + 3 < chars.len() {
            if chars[i] == ':' && chars[i + 1] == '/' && chars[i + 2] == '/' {
                let mut j = i + 3;
                let mut colon = None;
                while j < chars.len() && !chars[j].is_whitespace() && chars[j] != '/' && j - (i + 3) < 80 {
                    if chars[j] == ':' {
                        colon = Some(j);
                        break;
                    }
                    j += 1;
                }
                if let Some(c) = colon {
                    let mut k = c + 1;
                    while k < chars.len() && !chars[k].is_whitespace() && chars[k] != '/' && chars[k] != '@' && k - (c + 1) <= 128 {
                        k += 1;
                    }
                    if chars.get(k) == Some(&'@') && k - (c + 1) >= 3 && !chars[c + 1..k].contains(&MASK) {
                        spans.push(Span { start: c + 1, end: k, kind: "password" });
                        i = k;
                    }
                }
            }
            i += 1;
        }
    }
}

fn quote_at(chars: &[char], at: usize) -> Option<(usize, usize, usize)> {
    let open = *chars.get(at)?;
    let close = match open {
        '"' => '"',
        '\'' => '\'',
        '“' => '”',
        '`' => '`',
        _ => return None,
    };
    let mut j = at + 1;
    while j < chars.len() {
        if chars[j] == close {
            return Some((at + 1, j, j + 1));
        }
        if chars[j] == '\n' || j - (at + 1) > 80 {
            return None;
        }
        j += 1;
    }
    None
}

fn quote_start(chars: &[char], at: usize) -> Option<usize> {
    quote_at(chars, at).map(|(_, _, close)| close)
}

// ── Detect / redact ──────────────────────────────────────────────────────

/// Where the secrets are, merged and in order.
pub fn detect(text: &str) -> Vec<Span> {
    let chars = prepare(text);
    let mut spans: Vec<Span> = Vec::new();
    let has_digit = chars.iter().any(|c| c.is_ascii_digit());

    find_private_keys(&chars, &mut spans);
    find_api_keys(&chars, &mut spans, has_digit);
    find_passwords(&chars, &mut spans);
    if has_digit {
        find_ibans(&chars, &mut spans);
        find_cnics(&chars, &mut spans);
        find_bank_accounts(&chars, &mut spans);
        find_cards(&chars, &mut spans);
        find_cvvs(&chars, &mut spans);
        find_otps(&chars, &mut spans);
    }
    if spans.len() < 2 {
        return spans;
    }
    spans.sort_by(|a, b| a.start.cmp(&b.start).then(rank(a.kind).cmp(&rank(b.kind))));
    let mut merged: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(last) = merged.last_mut() {
            if span.start < last.end {
                last.end = last.end.max(span.end);
                if rank(span.kind) < rank(last.kind) {
                    last.kind = span.kind;
                }
                continue;
            }
        }
        merged.push(span);
    }
    merged
}

pub fn has_secret(text: &str) -> bool {
    !text.is_empty() && !detect(text).is_empty()
}

struct Mark {
    at: usize,
    kind: String,
}

/// Replaces every secret with "[redacted <kind>]", pass after pass until
/// nothing new is found (a removed secret can uncover another one).
pub fn redact_secrets(input: &str) -> RedactResult {
    if input.is_empty() {
        return RedactResult { text: String::new(), found: Vec::new() };
    }
    let mut chars: Vec<char> = input.chars().collect();
    let mut marks: Vec<Mark> = Vec::new();
    for _ in 0..MAX_PASSES {
        let spans = detect(&chars.iter().copied().collect::<String>());
        if spans.is_empty() {
            break;
        }
        let mut out: Vec<char> = Vec::with_capacity(chars.len());
        let mut moved: Vec<Mark> = Vec::new();
        let mut cursor = 0;
        let mut shift: i64 = 0;
        let mut i = 0;
        for span in &spans {
            while i < marks.len() && marks[i].at < span.end {
                if marks[i].at < span.start {
                    moved.push(Mark { at: (marks[i].at as i64 + shift).max(0) as usize, kind: marks[i].kind.clone() });
                }
                i += 1;
            }
            out.extend_from_slice(&chars[cursor.min(span.start)..span.start]);
            moved.push(Mark { at: out.len(), kind: span.kind.to_string() });
            let mark = placeholder(span.kind);
            let mark_len = mark.chars().count() as i64;
            out.extend(mark.chars());
            shift += mark_len - (span.end - span.start) as i64;
            cursor = span.end;
        }
        while i < marks.len() {
            moved.push(Mark { at: (marks[i].at as i64 + shift).max(0) as usize, kind: marks[i].kind.clone() });
            i += 1;
        }
        out.extend_from_slice(&chars[cursor.min(chars.len())..]);
        chars = out;
        marks = moved;
    }
    RedactResult {
        text: chars.into_iter().collect(),
        found: marks.into_iter().map(|m| Found { kind: m.kind }).collect(),
    }
}
