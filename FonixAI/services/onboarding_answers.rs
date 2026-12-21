// Port of FONIX-GEN1/Fonix/services/onboarding-answers.js.
//
// Cleans the step-6 onboarding answers for the lead report. The server
// (save-lead) applies the same rules again; this only keeps junk off the
// network. Question text travels with the answer so admin shows exactly what
// the user saw. Nothing is not ported.

use serde_json::{json, Map, Value};

const MAX_ANSWERS: usize = 10;
const MAX_TEXT: usize = 200;

fn is_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 40
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn clean_text(value: Option<&Value>) -> String {
    let Some(text) = value.and_then(Value::as_str) else {
        return String::new();
    };
    let replaced: String = text
        .chars()
        .map(|c| if (c as u32) < 0x20 || c == '\u{7f}' { ' ' } else { c })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(MAX_TEXT).collect()
}

/// Clean list, or `None` when nothing is left (then the field is not sent).
pub fn clean_onboarding_answers(raw: Option<&Value>) -> Option<Vec<Value>> {
    let items = raw?.as_array()?;
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for item in items.iter().take(MAX_ANSWERS) {
        let Some(item) = item.as_object() else {
            continue;
        };
        let q = item.get("q").and_then(Value::as_str).unwrap_or("");
        let a = item.get("a").and_then(Value::as_str).unwrap_or("");
        if !is_id(q) || !is_id(a) || seen.iter().any(|s| s.as_str() == q) {
            continue;
        }
        let question = {
            let cleaned = clean_text(item.get("question"));
            if cleaned.is_empty() { q.to_string() } else { cleaned }
        };
        let answer = {
            let cleaned = clean_text(item.get("answer"));
            if cleaned.is_empty() { a.to_string() } else { cleaned }
        };
        seen.push(q.to_string());
        let mut entry = Map::new();
        entry.insert("q".to_string(), json!(q));
        entry.insert("question".to_string(), json!(question));
        entry.insert("a".to_string(), json!(a));
        entry.insert("answer".to_string(), json!(answer));
        out.push(Value::Object(entry));
    }
    if out.is_empty() { None } else { Some(out) }
}
