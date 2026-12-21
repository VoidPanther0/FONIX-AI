// Port of FONIX-GEN1/Fonix/services/visual-memory/faces.js.
//
// Face templates on this PC: <appData>\Fonix_Gen1\Faces\<account>.json keeps
// 128-number embeddings (unit length) and one JPEG per learned face. Matching
// is cosine: >= 0.5 same person, < 0.3 on a clear face = someone else,
// between = unsure. Fully ported; the face model itself lives in the renderer.
// Numbers never go to the renderer and are never logged.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::services::file_memory::store::write_atomic;

pub const VERSION: u32 = 1;
pub const DIM: usize = 128;
pub const MAX_PEOPLE: usize = 24;
pub const MAX_TEMPLATES: usize = 12;
pub const SELF: &str = "self";
pub const MATCH_THRESHOLD: f64 = 0.5;
/// Is se kam = saaf doosra insaan. Sikhane ki photos bhi aapas mein kam se kam itni milen.
pub const UNKNOWN_BELOW: f64 = 0.3;
const MAX_FRAMES: usize = 4;
const MAX_FACES_PER_FRAME: usize = 4;

const ABOUT: &str = "Fonix face recognition on this PC: numbers from your face photo. Never uploaded. \"Forget my face\" in Memory → Photos deletes it.";

/// Faces ka root — yaadash ke root (…\Memory) ka padosi, generation se azaad.
pub fn faces_root_for(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("Fonix_Gen1").join("Faces")
}

fn clean_name(value: &str) -> String {
    let replaced: String = value
        .chars()
        .map(|c| {
            let code = c as u32;
            if code <= 0x1f || code == 0x7f { ' ' } else { c }
        })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(60).collect()
}

fn clean_id(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(40)
        .collect()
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

fn number_of(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        Some(Value::Bool(flag)) => Some(if *flag { 1.0 } else { 0.0 }),
        Some(Value::Null) => Some(0.0),
        _ => None,
    }
}

fn mtime_ms(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// 128 numbers → unit length. Kuch bhi ghalat ho to `None`.
pub fn normalize(raw: &Value) -> Option<Vec<f64>> {
    let items = raw.as_array()?;
    if items.len() != DIM {
        return None;
    }
    let mut out = Vec::with_capacity(DIM);
    let mut sum = 0.0f64;
    for item in items {
        let value = number_of(Some(item))?;
        if !value.is_finite() {
            return None;
        }
        out.push(value);
        sum += value * value;
    }
    let norm = sum.sqrt();
    if !(norm > 1e-6) {
        return None;
    }
    for value in &mut out {
        *value /= norm;
    }
    Some(out)
}

pub fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let mut dot = 0.0;
    for i in 0..DIM.min(a.len()).min(b.len()) {
        dot += a[i] * b[i];
    }
    dot
}

/// Sikhane ki photos ke numbers: 1–12, sab sahi shakal, aur sab ek hi insaan.
pub fn prepare_templates(raw: &Value) -> Value {
    let Some(items) = raw.as_array() else {
        return json!({ "ok": false, "reason": "bad_input" });
    };
    if items.is_empty() || items.len() > MAX_TEMPLATES {
        return json!({ "ok": false, "reason": "bad_input" });
    }
    let mut list: Vec<Vec<f64>> = Vec::with_capacity(items.len());
    for item in items {
        match normalize(item) {
            Some(vector) => list.push(vector),
            None => return json!({ "ok": false, "reason": "bad_input" }),
        }
    }
    for i in 1..list.len() {
        if cosine(&list[0], &list[i]) < UNKNOWN_BELOW {
            return json!({ "ok": false, "reason": "incoherent" });
        }
    }
    let rounded: Vec<Vec<f64>> = list
        .iter()
        .map(|template| template.iter().map(|v| (v * 1e6).round() / 1e6).collect())
        .collect();
    json!({ "ok": true, "templates": rounded })
}

fn valid_memory_rel(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("photo-memory/") else {
        return false;
    };
    let Some(stem) = rest.strip_suffix(".md") else {
        return false;
    };
    if stem.contains('/') {
        return false;
    }
    let mut chars = stem.chars();
    let Some(first) = chars.next() else { return false };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    stem.chars().count() <= 121
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[derive(Clone)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub relation: String,
    pub templates: Vec<Vec<f64>>,
    pub photo: bool,
    pub memory: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Person {
    fn to_file_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "relation": self.relation,
            "templates": self.templates,
            "photo": self.photo,
            "memory": self.memory,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
        })
    }

    fn to_status_json(&self, photo_exists: bool) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "relation": self.relation,
            "templates": self.templates.len(),
            "photo": self.photo && photo_exists,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
        })
    }
}

fn sanitize_person(raw: &Value) -> Option<Person> {
    if !raw.is_object() {
        return None;
    }
    // Pehle Face Lock se copy hua chehra — ab us se koi taalluq nahi.
    if raw.get("source").and_then(Value::as_str) == Some("face-lock") {
        return None;
    }
    let templates: Vec<Vec<f64>> = raw
        .get("templates")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(normalize).take(MAX_TEMPLATES).collect())
        .unwrap_or_default();
    if templates.is_empty() {
        return None;
    }
    let id = clean_id(&js_string(raw.get("id")));
    if id.is_empty() {
        return None;
    }
    let relation = {
        let relation = clean_name(&js_string(raw.get("relation")));
        if !relation.is_empty() {
            relation
        } else if id == SELF {
            SELF.to_string()
        } else {
            "other".to_string()
        }
    };
    Some(Person {
        name: clean_name(&js_string(raw.get("name"))),
        relation,
        templates,
        photo: raw.get("photo") == Some(&Value::Bool(true)),
        memory: {
            let memory = js_string(raw.get("memory"));
            if valid_memory_rel(&memory) { memory } else { String::new() }
        },
        created_at: number_of(raw.get("createdAt")).filter(|n| n.is_finite()).unwrap_or(0.0) as i64,
        updated_at: number_of(raw.get("updatedAt")).filter(|n| n.is_finite()).unwrap_or(0.0) as i64,
        id,
    })
}

struct Cache {
    file: PathBuf,
    mtime_ms: f64,
    people: Vec<Person>,
}

pub struct FaceStore {
    pub root_dir: PathBuf,
    owner_provider: Arc<dyn Fn() -> String + Send + Sync>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    log: Arc<dyn Fn(&str, &str) + Send + Sync>,
    cache: Option<Cache>,
}

impl FaceStore {
    pub fn new(root_dir: PathBuf, owner_provider: Arc<dyn Fn() -> String + Send + Sync>) -> Self {
        Self {
            root_dir,
            owner_provider,
            now: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0)
            }),
            log: Arc::new(|_, _| {}),
            cache: None,
        }
    }

    pub fn set_now(&mut self, now: Arc<dyn Fn() -> i64 + Send + Sync>) {
        self.now = now;
    }

    pub fn set_log(&mut self, log: Arc<dyn Fn(&str, &str) + Send + Sync>) {
        self.log = log;
    }

    fn owner(&self) -> String {
        let owner = (self.owner_provider.as_ref())().to_string();
        let valid = !owner.is_empty()
            && owner.len() <= 80
            && owner
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if valid { owner } else { String::new() }
    }

    /// Is account ki file. Sign out = khali raasta.
    pub fn file_path(&self) -> PathBuf {
        let owner = self.owner();
        if owner.is_empty() {
            PathBuf::new()
        } else {
            self.root_dir.join(format!("{owner}.json"))
        }
    }

    /// Is shakhs ki photo ka raasta (khali = sign out / ghalat id).
    pub fn photo_path(&self, id: &str) -> PathBuf {
        let owner = self.owner();
        let safe = clean_id(id);
        if owner.is_empty() || safe.is_empty() {
            PathBuf::new()
        } else {
            self.root_dir.join(format!("{owner}-{safe}.jpg"))
        }
    }

    fn read(&mut self) -> Vec<Person> {
        let file = self.file_path();
        if file.as_os_str().is_empty() {
            return Vec::new();
        }
        let Ok(stat) = fs::metadata(&file) else {
            self.cache = None;
            return Vec::new();
        };
        let mtime = mtime_ms(&stat);
        if let Some(cache) = &self.cache {
            if cache.file == file && cache.mtime_ms == mtime {
                return cache.people.clone();
            }
        }
        let mut people: Vec<Person> = Vec::new();
        if let Ok(bytes) = fs::read(&file) {
            // Toota hua file = koi chehra nahi (dobara sikhaya ja sakta hai).
            if let Ok(raw) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(items) = raw.get("people").and_then(Value::as_array) {
                    people = items.iter().filter_map(sanitize_person).take(MAX_PEOPLE).collect();
                }
            }
        }
        self.cache = Some(Cache { file, mtime_ms: mtime, people: people.clone() });
        people
    }

    fn write(&mut self, people: &[Person]) -> std::io::Result<bool> {
        let file = self.file_path();
        if file.as_os_str().is_empty() {
            return Ok(false);
        }
        if people.is_empty() {
            match fs::remove_file(&file) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
            self.cache = None;
            return Ok(true);
        }
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = json!({
            "version": VERSION,
            "about": ABOUT,
            "people": people.iter().map(Person::to_file_json).collect::<Vec<_>>(),
        });
        write_atomic(&file, format!("{body}\n").as_bytes())?;
        self.cache = None;
        Ok(true)
    }

    // ── Bahar ke liye (numbers kabhi nahi) ─────────────────────────────────

    pub fn status(&mut self) -> Value {
        let owner = self.owner();
        if owner.is_empty() {
            return json!({ "ok": false, "reason": "signed_out", "people": [], "self": null });
        }
        let people: Vec<Value> = self
            .read()
            .iter()
            .map(|person| {
                let photo_exists = person.photo && self.photo_path(&person.id).exists();
                person.to_status_json(photo_exists)
            })
            .collect();
        let me = people
            .iter()
            .find(|person| person.get("id").and_then(Value::as_str) == Some(SELF))
            .cloned()
            .unwrap_or(Value::Null);
        json!({ "ok": true, "people": people, "self": me })
    }

    pub fn has_faces(&mut self) -> bool {
        !self.read().is_empty()
    }

    /// Webcam ki photo se chehra sikhao. `photo` = JPEG jo panel mein dikhti hai.
    pub fn enroll(&mut self, input: &Value, photo: Option<&[u8]>) -> Value {
        if self.owner().is_empty() {
            return json!({ "ok": false, "reason": "signed_out" });
        }
        let prepared = prepare_templates(input.get("templates").unwrap_or(&Value::Null));
        if prepared.get("ok").and_then(Value::as_bool) != Some(true) {
            return json!({
                "ok": false,
                "reason": prepared.get("reason").cloned().unwrap_or(json!("bad_input")),
            });
        }
        let templates: Vec<Vec<f64>> = prepared
            .get("templates")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|template| {
                        template
                            .as_array()
                            .map(|values| values.iter().filter_map(Value::as_f64).collect())
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let safe_id = {
            let id = clean_id(input.get("id").and_then(Value::as_str).unwrap_or(""));
            if id.is_empty() { SELF.to_string() } else { id }
        };
        let mut people = self.read();
        people.retain(|person| person.id != safe_id);
        if people.len() >= MAX_PEOPLE {
            return json!({ "ok": false, "reason": "full" });
        }
        let before = self.read().into_iter().find(|person| person.id == safe_id);
        let now = (self.now.as_ref())();
        let photo_bytes = photo.filter(|bytes| !bytes.is_empty());
        let result = (|| -> std::io::Result<()> {
            if let Some(bytes) = photo_bytes {
                fs::create_dir_all(&self.root_dir)?;
                write_atomic(&self.photo_path(&safe_id), bytes)?;
            }
            let name = clean_name(input.get("name").and_then(Value::as_str).unwrap_or(""));
            let relation = clean_name(input.get("relation").and_then(Value::as_str).unwrap_or(""));
            people.insert(
                0,
                Person {
                    id: safe_id.clone(),
                    name: if name.is_empty() {
                        before.as_ref().map(|person| person.name.clone()).unwrap_or_default()
                    } else {
                        name
                    },
                    relation: if relation.is_empty() { SELF.to_string() } else { relation },
                    templates,
                    photo: photo_bytes.is_some() || before.as_ref().map(|p| p.photo).unwrap_or(false),
                    memory: before.as_ref().map(|p| p.memory.clone()).unwrap_or_default(),
                    created_at: now,
                    updated_at: now,
                },
            );
            self.write(&people).map(|_| ())
        })();
        match result {
            Ok(()) => json!({ "ok": true, "status": self.status() }),
            Err(err) => {
                let code = err
                    .raw_os_error()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "error".to_string());
                (self.log.as_ref())("error", &format!("[Faces] save nakaam: {code}"));
                json!({ "ok": false, "reason": "save_failed" })
            }
        }
    }

    /// Album mein is chehre ki aakhri tasveer wali yaad ('' = nahi).
    pub fn memory_of(&mut self, id: &str) -> String {
        self.read()
            .into_iter()
            .find(|person| person.id == id)
            .map(|person| person.memory)
            .unwrap_or_default()
    }

    pub fn set_memory(&mut self, id: &str, rel: &str) -> bool {
        let mut people = self.read();
        let Some(person) = people.iter_mut().find(|person| person.id == id) else {
            return false;
        };
        person.memory = if valid_memory_rel(rel) { rel.to_string() } else { String::new() };
        self.write(&people).is_ok()
    }

    pub fn rename(&mut self, id: &str, name: &str) -> Value {
        let mut people = self.read();
        let Some(person) = people.iter_mut().find(|person| person.id == id) else {
            return json!({ "ok": false, "reason": "not_found" });
        };
        person.name = clean_name(name);
        person.updated_at = (self.now.as_ref())();
        if self.write(&people).is_err() {
            return json!({ "ok": false, "reason": "save_failed" });
        }
        json!({ "ok": true, "status": self.status() })
    }

    /// "Forget my face": us shakhs ke numbers aur photo foran. `id` na ho = sab.
    pub fn forget(&mut self, id: Option<&str>) -> Value {
        let outcome = (|| -> std::io::Result<()> {
            let all = self.read();
            let (gone, kept): (Vec<Person>, Vec<Person>) = match id {
                Some(wanted) => (
                    all.iter().filter(|p| p.id == wanted).cloned().collect(),
                    all.iter().filter(|p| p.id != wanted).cloned().collect(),
                ),
                None => (all.clone(), Vec::new()),
            };
            self.write(&kept)?;
            let mut ids: Vec<String> = gone.iter().map(|person| person.id.clone()).collect();
            match id {
                Some(wanted) => ids.push(clean_id(wanted)),
                None => ids.push(SELF.to_string()),
            }
            for one in ids {
                let file = self.photo_path(&one);
                if file.as_os_str().is_empty() {
                    continue;
                }
                match fs::remove_file(&file) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                }
            }
            Ok(())
        })();
        match outcome {
            Ok(()) => json!({ "ok": true, "status": self.status() }),
            Err(err) => {
                let code = err
                    .raw_os_error()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "error".to_string());
                (self.log.as_ref())("error", &format!("[Faces] forget nakaam: {code}"));
                json!({ "ok": false, "reason": "save_failed" })
            }
        }
    }

    /// Camera par kaun hai? `frames` = har tasveer ke chehre: [[{embedding, clear}]].
    pub fn identify(&mut self, frames: &Value) -> Value {
        let people = self.read();
        let mut empty = Map::new();
        empty.insert("ok".to_string(), json!(true));
        empty.insert("enrolled".to_string(), json!(!people.is_empty()));
        empty.insert("known".to_string(), json!([]));
        empty.insert("unknown".to_string(), json!(0));
        empty.insert("unclear".to_string(), json!(0));
        empty.insert("faces".to_string(), json!(0));
        let empty = Value::Object(empty);
        let Some(frame_list) = frames.as_array() else {
            return empty;
        };
        if people.is_empty() {
            return empty;
        }

        struct Row {
            faces: usize,
            known: HashSet<String>,
            unknown: usize,
            unclear: usize,
        }
        let mut best: HashMap<String, f64> = HashMap::new();
        let mut per_frame: Vec<Row> = Vec::new();
        for frame in frame_list.iter().take(MAX_FRAMES) {
            let faces = frame
                .as_array()
                .map(|items| items.iter().take(MAX_FACES_PER_FRAME))
                .into_iter()
                .flatten();
            let mut row = Row { faces: 0, known: HashSet::new(), unknown: 0, unclear: 0 };
            for face in faces {
                let Some(vector) = normalize(face.get("embedding").unwrap_or(&Value::Null)) else {
                    continue;
                };
                row.faces += 1;
                let mut top_id = String::new();
                let mut top_score = -1.0f64;
                for person in &people {
                    let mut score = -1.0f64;
                    for template in &person.templates {
                        score = score.max(cosine(&vector, template));
                    }
                    if score > top_score {
                        top_id = person.id.clone();
                        top_score = score;
                    }
                }
                let clear = face.get("clear") == Some(&Value::Bool(true));
                if top_score >= MATCH_THRESHOLD {
                    row.known.insert(top_id.clone());
                    let entry = best.entry(top_id).or_insert(0.0);
                    *entry = (*entry).max(top_score);
                } else if top_score < UNKNOWN_BELOW && clear {
                    row.unknown += 1;
                } else {
                    row.unclear += 1;
                }
            }
            per_frame.push(row);
        }
        let known_total = best.len();
        // Ek hi insaan ek tasveer mein pehchana gaya aur doosri mein sar ghuma hua tha:
        // us ko "ajnabi" na gino. Fi tasveer: chehre − (kul pehchane gaye).
        let mut unknown = 0usize;
        let mut unclear = 0usize;
        let mut faces = 0usize;
        for row in &per_frame {
            faces = faces.max(row.faces);
            let room = row.faces.saturating_sub(known_total);
            let row_unknown = row.unknown.min(room);
            unknown = unknown.max(row_unknown);
            unclear = unclear.max(row.unclear.min(room - row_unknown));
        }
        let mut known: Vec<Value> = best
            .iter()
            .map(|(id, score)| {
                let person = people.iter().find(|person| &person.id == id);
                json!({
                    "id": id,
                    "name": person.map(|p| p.name.clone()).unwrap_or_default(),
                    "relation": person.map(|p| p.relation.clone()).unwrap_or_default(),
                    "score": (score * 1000.0).round() / 1000.0,
                })
            })
            .collect();
        known.sort_by(|a, b| {
            let a_self = a.get("relation").and_then(Value::as_str) == Some(SELF);
            let b_self = b.get("relation").and_then(Value::as_str) == Some(SELF);
            if a_self {
                Ordering::Less
            } else if b_self {
                Ordering::Greater
            } else {
                let a_score = a.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                let b_score = b.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                b_score.partial_cmp(&a_score).unwrap_or(Ordering::Equal)
            }
        });
        json!({
            "ok": true,
            "enrolled": true,
            "known": known,
            "unknown": unknown,
            "unclear": unclear,
            "faces": faces,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_are_normalized_and_coherent_checked() {
        let mut vec = vec![0.0; DIM];
        vec[0] = 3.0;
        vec[1] = 4.0;
        let prepared = prepare_templates(&json!([vec]));
        assert_eq!(prepared["ok"], json!(true));
        let template = prepared["templates"][0].as_array().unwrap();
        assert!((template[0].as_f64().unwrap() - 0.6).abs() < 1e-6);
        assert!((template[1].as_f64().unwrap() - 0.8).abs() < 1e-6);
    }
}
