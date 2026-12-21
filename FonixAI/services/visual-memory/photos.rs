// Port of FONIX-GEN1/Fonix/services/visual-memory/photos.js.
//
// Photo memories inside the same memory folder, under photo-memory/: the JPEG
// is written by the app, its .md note is an ordinary memory note with an
// `image:` field, and MEMORY.md gets one line per photo. Paths are always
// built by code and resolved through FileMemory; a save is all-or-nothing.
// Fully ported. The image codec is injected (PhotoCodec) because this runtime
// has no native image encoder.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::services::file_memory::official;
use crate::services::file_memory::store::{parse_note, write_atomic, FileMemory, Target, VIRTUAL_ROOT};

pub const FOLDER: &str = "photo-memory";
pub const IMAGE_EXTENSIONS: [&str; 5] = ["jpg", "jpeg", "png", "webp", "gif"];

const INDEX_LINE_CHARS: usize = 150;
const MAX_TITLE: usize = 90;
const MAX_STORY: usize = 4000;
const MAX_PEOPLE: usize = 12;
const MAX_FEELING: usize = 80;
const SOURCES: [&str; 4] = ["camera", "attachment", "clipboard", "panel"];

#[derive(Debug, Clone)]
pub struct PhotoError(pub String);

impl std::fmt::Display for PhotoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PhotoError {}

enum Fail {
    Known(String),
    Unknown,
}

pub struct EncodedPhoto {
    pub ok: bool,
    pub jpeg: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub reason: String,
}

impl Default for EncodedPhoto {
    fn default() -> Self {
        Self { ok: false, jpeg: Vec::new(), width: 0, height: 0, reason: String::new() }
    }
}

pub struct Thumbnail {
    pub ok: bool,
    pub data_url: String,
    pub width: usize,
    pub height: usize,
    pub reason: String,
}

impl Default for Thumbnail {
    fn default() -> Self {
        Self { ok: false, data_url: String::new(), width: 0, height: 0, reason: String::new() }
    }
}

/// The image work the host provides (nativeImage in Electron, none here yet).
pub trait PhotoCodec: Send + Sync {
    fn encode(&self, buf: &[u8]) -> EncodedPhoto;
    fn thumbnail(&self, buf: &[u8], side: Option<usize>) -> Thumbnail;
}

#[derive(Clone)]
pub struct Fields {
    pub title: String,
    pub story: String,
    pub people: Vec<String>,
    pub feeling: String,
    pub source: String,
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

/// JS String(value): null becomes "null", undefined becomes "".
fn js_to_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        other => js_string(Some(other)),
    }
}

fn to_lf(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

fn clean(value: &str, max: usize) -> String {
    let replaced: String = value
        .chars()
        .map(|c| {
            let code = c as u32;
            if code <= 8 || (11..=31).contains(&code) || code == 127 { ' ' } else { c }
        })
        .collect();
    let mut collapsed = String::with_capacity(replaced.len());
    let mut previous_space = false;
    for c in replaced.chars() {
        if c == ' ' || c == '\t' {
            if !previous_space {
                collapsed.push(' ');
            }
            previous_space = true;
        } else {
            collapsed.push(c);
            previous_space = false;
        }
    }
    collapsed.trim().chars().take(max).collect()
}

fn one_line(value: &str, max: usize) -> String {
    let text = clean(value, max.saturating_mul(2));
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(max).collect()
}

/// "Ammi's 60th birthday!" → "ammis-60th-birthday". Urdu/khali → "photo".
pub fn slugify(title: &str) -> String {
    let mut dashed = String::new();
    let mut previous_dash = false;
    for c in title.to_lowercase().chars() {
        if c == '\'' || c == '\u{2019}' || c == '`' {
            continue;
        }
        if c.is_ascii_alphanumeric() {
            dashed.push(c);
            previous_dash = false;
        } else if !previous_dash {
            dashed.push('-');
            previous_dash = true;
        }
    }
    let trimmed = dashed.trim_matches('-');
    let sliced: String = trimmed.chars().take(48).collect();
    let final_slug = sliced.trim_end_matches('-');
    if final_slug.is_empty() { "photo".to_string() } else { final_slug.to_string() }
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

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// shortcut: UTC, std has no local timezone.
fn local_date(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(86_400_000));
    format!("{y:04}-{m:02}-{d:02}")
}

/// "photo-memory/2026-11-23-x.md" → us din ki aadhi raat (ms). Na ho to 0.
pub fn date_from_name(rel: &str) -> i64 {
    let bytes = rel.as_bytes();
    let digits = |slice: &[u8]| -> Option<i64> {
        if slice.iter().all(u8::is_ascii_digit) {
            std::str::from_utf8(slice).ok()?.parse().ok()
        } else {
            None
        }
    };
    let mut i = 0;
    while i + 11 <= bytes.len() {
        let boundary = i == 0 || bytes[i - 1] == b'/';
        if boundary
            && bytes[i + 4] == b'-'
            && bytes[i + 7] == b'-'
            && bytes[i + 10] == b'-'
        {
            if let (Some(y), Some(m), Some(d)) = (
                digits(&bytes[i..i + 4]),
                digits(&bytes[i + 5..i + 7]),
                digits(&bytes[i + 8..i + 10]),
            ) {
                return days_from_civil(y, m, d) * 86_400_000;
            }
        }
        i += 1;
    }
    0
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn human_date(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(86_400_000));
    format!("{d} {} {y}", MONTHS[(m - 1) as usize])
}

fn source_text(source: &str) -> &'static str {
    match source {
        "camera" => "from the camera",
        "attachment" => "from a picture they shared",
        "clipboard" => "from a copied picture",
        _ => "added in the Memory panel",
    }
}

/// Fehrist / link ke liye: [ ] ( ) aur nayi line link tor dete hain.
fn link_text(text: &str) -> String {
    one_line(text, MAX_TITLE)
        .chars()
        .filter(|c| !matches!(c, '[' | ']' | '(' | ')'))
        .collect::<String>()
        .trim()
        .to_string()
}

fn normalize_input(input: &Value) -> Result<Fields, PhotoError> {
    let title = one_line(
        &input.get("title").map(|value| js_string(Some(value))).unwrap_or_default(),
        MAX_TITLE,
    );
    if title.is_empty() {
        return Err(PhotoError("A photo memory needs a short title (what it is).".to_string()));
    }
    let mut people: Vec<String> = match input.get("people") {
        Some(Value::Array(items)) => items.iter().map(|p| one_line(&js_string(Some(p)), 60)).collect(),
        Some(Value::String(text)) => text.split(',').map(|p| one_line(p, 60)).collect(),
        _ => Vec::new(),
    };
    people.retain(|p| !p.is_empty());
    people.truncate(MAX_PEOPLE);
    let mut unique: Vec<String> = Vec::new();
    for person in people {
        if !unique.contains(&person) {
            unique.push(person);
        }
    }
    let source = input
        .get("source")
        .and_then(Value::as_str)
        .filter(|source| SOURCES.contains(source))
        .unwrap_or("panel");
    let story_raw = js_string(input.get("story"));
    let story_cleaned = clean(&to_lf(&story_raw), MAX_STORY);
    let story = collapse_newlines(&story_cleaned);
    let feeling = one_line(
        &input.get("feeling").map(|value| js_string(Some(value))).unwrap_or_default(),
        MAX_FEELING,
    );
    Ok(Fields { title, story, people: unique, feeling, source: source.to_string() })
}

fn collapse_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0;
    for c in text.chars() {
        if c == '\n' {
            run += 1;
            if run <= 2 {
                out.push(c);
            }
        } else {
            run = 0;
            out.push(c);
        }
    }
    out
}

/// Recall ke liye ek line: kya, kis ke saath, kaisa laga.
pub fn describe(fields: &Fields) -> String {
    let mut parts = vec![format!("Photo of {}", fields.title)];
    if !fields.people.is_empty() {
        parts[0].push_str(&format!(" with {}", fields.people.join(", ")));
    }
    if !fields.feeling.is_empty() {
        parts.push(fields.feeling.clone());
    }
    one_line(&parts.join(" — "), 300)
}

fn first_sentence(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    for i in 0..chars.len() {
        if matches!(chars[i], '.' | '!' | '?')
            && chars.get(i + 1).map(|c| c.is_whitespace()).unwrap_or(false)
        {
            return chars[..=i].iter().collect();
        }
    }
    text.to_string()
}

/// MEMORY.md ki line — `- [Title](photo-memory/x.md) — hook (photo)`.
pub fn index_line(
    rel: &str,
    title: &str,
    people: &[String],
    feeling: &str,
    story: &str,
    given_hook: Option<&str>,
) -> String {
    let linked = link_text(title);
    let head = format!("- [{}]({rel})", if linked.is_empty() { "Photo" } else { &linked });
    let suffix = " (photo)";
    let mut hook = match given_hook {
        Some(hook) if !hook.is_empty() => hook.to_string(),
        _ => {
            let mut parts: Vec<String> = Vec::new();
            if !people.is_empty() {
                parts.push(format!("with {}", people.join(", ")));
            }
            if !feeling.is_empty() {
                parts.push(feeling.to_string());
            }
            parts.join(" — ")
        }
    };
    if hook.is_empty() && !story.is_empty() {
        hook = first_sentence(story);
    }
    hook = one_line(&hook, 200);
    let room = INDEX_LINE_CHARS.saturating_sub(head.chars().count() + suffix.chars().count() + 3);
    if hook.is_empty() || room < 8 {
        return format!("{head}{suffix}");
    }
    let clipped = if hook.chars().count() > room {
        format!("{}…", hook.chars().take(room - 1).collect::<String>().trim_end())
    } else {
        hook
    };
    format!("{head} — {clipped}{suffix}")
}

/// Panel ki ek-line description → fehrist ka hook (title pehle se link mein hai).
pub fn hook_from_description(description: &str, title: &str) -> String {
    let mut hook = one_line(description, 300);
    let lower = hook.to_lowercase();
    if lower.starts_with("photo of") {
        let rest = &hook["photo of".len()..];
        if rest.chars().next().map(|c| c.is_whitespace()).unwrap_or(false) {
            hook = rest.trim_start().to_string();
        }
    }
    let name = one_line(title, MAX_TITLE);
    if !name.is_empty() {
        let prefix: String = hook.chars().take(name.chars().count()).collect();
        if prefix.to_lowercase() == name.to_lowercase() {
            let rest = &hook[prefix.len()..];
            if rest.is_empty()
                || rest.starts_with(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | '.' | ':' | ';' | '—' | '–' | '-')
                })
            {
                hook = rest
                    .trim_start_matches(|c: char| {
                        c.is_whitespace() || matches!(c, ',' | '.' | ':' | ';' | '—' | '–' | '-')
                    })
                    .to_string();
            }
        }
    }
    hook.trim().to_string()
}

pub fn note_text(_base: &str, image_file: &str, fields: &Fields, saved_at: i64) -> String {
    let description = serde_json::to_string(&describe(fields)).unwrap_or_else(|_| "\"\"".to_string());
    let mut lines: Vec<String> = vec![
        "---".to_string(),
        format!("name: {}", slugify(&fields.title)),
        format!("description: {description}"),
        format!("image: {image_file}"),
        "metadata:".to_string(),
        "  type: user".to_string(),
        "---".to_string(),
        String::new(),
        format!(
            "Photo memory, saved {} {}. The picture is `{image_file}` in this same folder.",
            human_date(saved_at),
            source_text(&fields.source)
        ),
        String::new(),
        format!("- What: {}", fields.title),
    ];
    if !fields.people.is_empty() {
        lines.push(format!("- Who: {}", fields.people.join(", ")));
    }
    if !fields.feeling.is_empty() {
        lines.push(format!("- Feeling: {}", fields.feeling));
    }
    if !fields.story.is_empty() {
        lines.push(String::new());
        lines.push(fields.story.clone());
    }
    format!("{}\n", lines.join("\n"))
}

fn frontmatter_end(text: &str) -> Option<usize> {
    if !text.starts_with("---") {
        return None;
    }
    let bytes = text.as_bytes();
    let mut i = 3;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if bytes.get(i) != Some(&b'\n') {
        return None;
    }
    let mut from = i + 1;
    while let Some(rel) = text[from..].find("\n---") {
        let nl = from + rel;
        let mut after = nl + 4;
        while after < bytes.len() && (bytes[after] == b' ' || bytes[after] == b'\t') {
            after += 1;
        }
        if after == bytes.len() {
            return Some(after);
        }
        if bytes[after] == b'\n' {
            return Some(after + 1);
        }
        from = nl + 1;
    }
    None
}

/// Frontmatter ke baad ka hissa (note ka matn).
pub fn split_note(raw: &str) -> (String, String) {
    let text = to_lf(raw);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
    match frontmatter_end(&text) {
        Some(end) => (text[..end].to_string(), text[end..].to_string()),
        None => (String::new(), text),
    }
}

/// Frontmatter ki ek top-level line badlo (na ho to `metadata:` se pehle jor do).
pub fn set_frontmatter_field(head: &str, key: &str, value: &str) -> String {
    let line = format!("{key}: {}", serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string()));
    let mut start = 0usize;
    let mut found: Option<(usize, usize)> = None;
    for segment in head.split_inclusive('\n') {
        let content = segment.trim_end_matches('\n');
        let content_end = start + content.len();
        if let Some(rest) = content.strip_prefix(key) {
            let rest = rest.trim_start_matches(|c: char| c == ' ' || c == '\t');
            if rest.starts_with(':') {
                found = Some((start, content_end));
                break;
            }
        }
        start += segment.len();
    }
    if let Some((at, end)) = found {
        return format!("{}{line}{}", &head[..at], &head[end..]);
    }
    // Pehli `metadata:` line se pehle.
    let mut at = 0usize;
    for segment in head.split_inclusive('\n') {
        let content = segment.trim_end_matches('\n');
        if let Some(rest) = content.strip_prefix("metadata") {
            if rest.trim_start_matches(|c: char| c == ' ' || c == '\t').starts_with(':') {
                return format!("{}{line}\n{}", &head[..at], &head[at..]);
            }
        }
        at += segment.len();
    }
    head.to_string()
}

/// Note ke `image:` wala naam: sirf saada naam, isi folder ki tasveer.
pub fn image_name(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else { return false };
    if stem.is_empty() || stem.chars().count() > 151 {
        return false;
    }
    let mut chars = stem.chars();
    let Some(first) = chars.next() else { return false };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-') {
        return false;
    }
    matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "webp")
}

pub fn is_image_ext(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    IMAGE_EXTENSIONS.iter().any(|ext| lower.ends_with(&format!(".{ext}")))
}

fn valid_photo_rel(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("photo-memory/") else {
        return false;
    };
    let Some((stem, ext)) = rest.rsplit_once('.') else {
        return false;
    };
    if ext != "md" && ext != "jpg" {
        return false;
    }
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

fn check_rel(rel: &str, ext: Option<&str>) -> Result<String, PhotoError> {
    let value = rel.replace('\\', "/");
    let value = if let Some(rest) = value.strip_prefix("memories/") {
        rest.to_string()
    } else if let Some(rest) = value.strip_prefix("/memories/") {
        rest.to_string()
    } else {
        value
    };
    if !valid_photo_rel(&value) || ext.map(|ext| !value.ends_with(ext)).unwrap_or(false) {
        return Err(PhotoError("That is not a photo memory.".to_string()));
    }
    Ok(value)
}

fn mtime_of(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

pub struct PhotoMemory {
    codec: Box<dyn PhotoCodec>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    log: Arc<dyn Fn(&str, &str) + Send + Sync>,
    thumbs: HashMap<String, (f64, String)>,
}

impl PhotoMemory {
    pub fn new(codec: Box<dyn PhotoCodec>) -> Self {
        Self {
            codec,
            now: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0)
            }),
            log: Arc::new(|_, _| {}),
            thumbs: HashMap::new(),
        }
    }

    pub fn set_now(&mut self, now: Arc<dyn Fn() -> i64 + Send + Sync>) {
        self.now = now;
    }

    pub fn set_log(&mut self, log: Arc<dyn Fn(&str, &str) + Send + Sync>) {
        self.log = log;
    }

    pub fn now_ms(&self) -> i64 {
        (self.now.as_ref())()
    }

    fn target(&self, store: &FileMemory, rel: &str) -> Result<Target, Fail> {
        store
            .resolve(&format!("{VIRTUAL_ROOT}/{rel}"))
            .map_err(|err| Fail::Known(err.0))
    }

    /// Note ka `image:` → usi folder ki tasveer (sirf saada naam).
    fn image_of(&self, store: &FileMemory, note_rel: &str, parsed: &Value) -> Option<(String, Target)> {
        let name = parsed
            .get("fields")
            .and_then(|fields| fields.get("image"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !image_name(&name) {
            return None;
        }
        let dir = note_rel.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
        let rel = if dir.is_empty() { name } else { format!("{dir}/{name}") };
        self.target(store, &rel).ok().map(|target| (rel, target))
    }

    /// Is naam ka koi note ya tasveer pehle se? To "-2", "-3"…
    fn free_base(&self, store: &FileMemory, base: &str) -> Result<String, Fail> {
        for n in 1..1000 {
            let candidate = if n == 1 { base.to_string() } else { format!("{base}-{n}") };
            let md = self.target(store, &format!("{FOLDER}/{candidate}.md"))?;
            let jpg = self.target(store, &format!("{FOLDER}/{candidate}.jpg"))?;
            if !md.abs.exists() && !jpg.abs.exists() {
                return Ok(candidate);
            }
        }
        Err(Fail::Known(
            "Too many photos with that name today. Give it a different title.".to_string(),
        ))
    }

    // ── Save ─────────────────────────────────────────────────────────────

    /// Nayi tasveer wali yaad. `image` = koi bhi tasveer ke bytes.
    pub fn save(&mut self, store: &mut FileMemory, input: &Value, image: &[u8]) -> Value {
        let fields = match normalize_input(input) {
            Ok(fields) => fields,
            Err(err) => return json!({ "ok": false, "text": err.0 }),
        };
        let encoded = self.codec.encode(image);
        if !encoded.ok {
            let text = match encoded.reason.as_str() {
                "too_big" => "That picture is too large to keep (over 40 MB).",
                "empty" => "There was no picture to save.",
                _ => "That picture could not be read. JPG and PNG pictures work.",
            };
            return json!({ "ok": false, "text": text });
        }

        let saved_at = self.now_ms();
        let mut written: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<Value, Fail> {
            let base = self.free_base(
                store,
                &format!("{}-{}", local_date(saved_at), slugify(&fields.title)),
            )?;
            let image_file = format!("{base}.jpg");
            let jpg = self.target(store, &format!("{FOLDER}/{image_file}"))?;
            let md = self.target(store, &format!("{FOLDER}/{base}.md"))?;
            if let Some(parent) = jpg.abs.parent() {
                fs::create_dir_all(parent).map_err(|_| Fail::Unknown)?;
            }

            write_atomic(&jpg.abs, &encoded.jpeg).map_err(|_| Fail::Unknown)?;
            written.push(jpg.abs.clone());
            let text = official::stamp_note(
                &note_text(&base, &image_file, &fields, saved_at),
                &json!({ "now": saved_at }),
            );
            write_atomic(&md.abs, text.as_bytes()).map_err(|_| Fail::Unknown)?;
            written.push(md.abs.clone());
            let line = index_line(
                &md.rel,
                &fields.title,
                &fields.people,
                &fields.feeling,
                &fields.story,
                None,
            );
            store.append_index_lines(&[line]);

            store.emit_changed(json!({ "op": "create", "path": md.virtual_path.clone() }));
            (self.log.as_ref())(
                "info",
                &format!("[PhotoMemory] saved {} ({}×{})", md.rel, encoded.width, encoded.height),
            );
            Ok(json!({
                "ok": true,
                "text": format!("Saved the photo memory \"{}\" ({}).", fields.title, md.virtual_path),
                "path": md.virtual_path,
                "image": jpg.virtual_path,
                "title": fields.title.clone(),
            }))
        })();
        if result.is_err() {
            for file in written.iter().rev() {
                let _ = fs::remove_file(file);
            }
        }
        match result {
            Ok(value) => value,
            Err(Fail::Known(message)) => json!({ "ok": false, "text": message }),
            Err(Fail::Unknown) => {
                (self.log.as_ref())("error", "[PhotoMemory] save nakaam");
                json!({ "ok": false, "text": "The photo memory could not be saved right now. Nothing was changed." })
            }
        }
    }

    // ── Album ──────────────────────────────────────────────────────────────

    /// Sab tasveer wali yaadein, naye pehle. Jis note ki tasveer gayab ho wo `missing`.
    pub fn list(&mut self, store: &mut FileMemory) -> Vec<Value> {
        let notes = store.scan();
        notes
            .into_iter()
            .filter(|note| note.rel.starts_with(&format!("{FOLDER}/")) && !note.image.is_empty())
            .map(|note| {
                let image = if image_name(&note.image) {
                    self.target(store, &format!("{FOLDER}/{}", note.image)).ok()
                } else {
                    None
                };
                let exists = image.as_ref().map(|target| target.abs.exists()).unwrap_or(false);
                let created = date_from_name(&note.rel);
                json!({
                    "path": note.path,
                    "rel": note.rel,
                    "image": image.as_ref().map(|target| target.rel.clone()).unwrap_or_default(),
                    "title": note.name,
                    "description": note.description,
                    "updatedAt": note.mtime_ms,
                    "createdAt": if created != 0 { json!(created) } else { json!(note.mtime_ms) },
                    "missing": !exists,
                })
            })
            .collect()
    }

    /// Album ki chhoti tasveer.
    pub fn thumbnail(&mut self, store: &FileMemory, rel: &str, side: Option<usize>) -> Value {
        let outcome = (|| -> Result<Value, Fail> {
            let note_rel = check_rel(rel, Some(".md")).map_err(|err| Fail::Known(err.0))?;
            let (_, _, parsed) = self.read_note(store, &note_rel)?;
            let Some((image_rel, image)) = self.image_of(store, &note_rel, &parsed) else {
                return Ok(json!({ "ok": false, "text": "This memory has no picture." }));
            };
            let Ok(stat) = fs::metadata(&image.abs) else {
                return Ok(json!({ "ok": false, "text": "The picture could not be read." }));
            };
            let key = format!("{image_rel}|{}", side.unwrap_or(0));
            if let Some((mtime, data_url)) = self.thumbs.get(&key) {
                if *mtime == mtime_of(&stat) {
                    return Ok(json!({ "ok": true, "dataUrl": data_url }));
                }
            }
            let Ok(bytes) = fs::read(&image.abs) else {
                return Ok(json!({ "ok": false, "text": "The picture could not be read." }));
            };
            let thumb = self.codec.thumbnail(&bytes, side);
            if !thumb.ok {
                return Ok(json!({ "ok": false, "text": "The picture could not be read." }));
            }
            if self.thumbs.len() > 400 {
                self.thumbs.clear();
            }
            self.thumbs.insert(key, (mtime_of(&stat), thumb.data_url.clone()));
            Ok(json!({ "ok": true, "dataUrl": thumb.data_url }))
        })();
        match outcome {
            Ok(value) => value,
            Err(Fail::Known(message)) => json!({ "ok": false, "text": message }),
            Err(Fail::Unknown) => json!({ "ok": false, "text": "The picture could not be read." }),
        }
    }

    /// Bari tasveer + note (panel ka "kholo").
    pub fn open(&mut self, store: &FileMemory, rel: &str) -> Value {
        let outcome = (|| -> Result<Value, Fail> {
            let note_rel = check_rel(rel, Some(".md")).map_err(|err| Fail::Known(err.0))?;
            let (_, raw, parsed) = self.read_note(store, &note_rel)?;
            let image = self.image_of(store, &note_rel, &parsed);
            let mut data_url = String::new();
            if let Some((_, target)) = &image {
                if target.abs.exists() {
                    if let Ok(bytes) = fs::read(&target.abs) {
                        let big = self.codec.thumbnail(&bytes, Some(1600));
                        if big.ok {
                            data_url = big.data_url;
                        }
                    }
                }
            }
            let (_, body) = split_note(&raw);
            Ok(json!({
                "ok": true,
                "path": format!("{VIRTUAL_ROOT}/{note_rel}"),
                "title": parsed.get("name").cloned().unwrap_or(json!("")),
                "description": parsed.get("description").cloned().unwrap_or(json!("")),
                "body": body.trim_start_matches('\n'),
                "dataUrl": data_url,
                "missing": data_url.is_empty(),
            }))
        })();
        match outcome {
            Ok(value) => value,
            Err(Fail::Known(message)) => json!({ "ok": false, "text": message }),
            Err(Fail::Unknown) => json!({ "ok": false, "text": "This photo memory could not be opened." }),
        }
    }

    fn read_note(&self, store: &FileMemory, note_rel: &str) -> Result<(Target, String, Value), Fail> {
        let target = self.target(store, note_rel)?;
        let Ok(bytes) = fs::read(&target.abs) else {
            return Err(Fail::Known("This photo memory is gone.".to_string()));
        };
        let raw = String::from_utf8_lossy(&bytes).to_string();
        let parsed = parse_note(&raw);
        Ok((target, raw, parsed))
    }

    /// Panel se kahani badli: frontmatter wohi, sirf description aur matn.
    pub fn update(&mut self, store: &mut FileMemory, rel: &str, patch: &Value) -> Value {
        let outcome = (|| -> Result<Value, Fail> {
            let note_rel = check_rel(rel, Some(".md")).map_err(|err| Fail::Known(err.0))?;
            let (target, raw, _) = self.read_note(store, &note_rel)?;
            let (head, old_body) = split_note(&raw);
            if head.is_empty() {
                return Err(Fail::Known(
                    "This photo memory has no header and cannot be edited here.".to_string(),
                ));
            }
            let next_description: Option<String> = patch
                .get("description")
                .map(|value| one_line(&js_string(Some(value)), 300));
            let next_body = match patch.get("body") {
                None => old_body,
                Some(value) => format!(
                    "\n{}\n",
                    clean(&to_lf(&js_to_string(value)), 12_000).trim_start_matches('\n')
                ),
            };
            let next_head = match &next_description {
                Some(description) if !description.is_empty() => {
                    set_frontmatter_field(&head, "description", description)
                }
                _ => head.clone(),
            };
            let text = official::stamp_note(
                &format!("{next_head}{next_body}"),
                &json!({ "now": self.now_ms() }),
            );
            write_atomic(&target.abs, text.as_bytes()).map_err(|_| Fail::Unknown)?;
            let old_description = parse_note(&raw)
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Some(description) = &next_description {
                if !description.is_empty() && *description != old_description {
                    let title = what_line(&next_body)
                        .or_else(|| {
                            parse_note(&raw)
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .unwrap_or_default();
                    store.remove_pointers(&note_rel);
                    let hook = hook_from_description(description, &title);
                    let line = index_line(&note_rel, &title, &[], "", "", Some(&hook));
                    store.append_index_lines(&[line]);
                }
            }
            store.emit_changed(json!({ "op": "update", "path": target.virtual_path }));
            Ok(json!({ "ok": true, "text": "Saved." }))
        })();
        match outcome {
            Ok(value) => value,
            Err(Fail::Known(message)) => json!({ "ok": false, "text": message }),
            Err(Fail::Unknown) => json!({ "ok": false, "text": "It was not saved." }),
        }
    }

    /// Bhool jao: tasveer + note + fehrist ki line — teeno.
    pub fn forget(&mut self, store: &mut FileMemory, rel: &str) -> Value {
        let outcome = (|| -> Result<Value, Fail> {
            let note_rel = check_rel(rel, Some(".md")).map_err(|err| Fail::Known(err.0))?;
            let target = self.target(store, &note_rel)?;
            let mut image: Option<(String, Target)> = None;
            if target.abs.exists() {
                let (_, _, parsed) = self.read_note(store, &note_rel)?;
                image = self.image_of(store, &note_rel, &parsed);
            }
            // Note gayab ho to bhi usi naam ki tasveer (save ke waqt dono ka ek naam).
            let same_name_rel = format!(
                "{}.jpg",
                note_rel.strip_suffix(".md").unwrap_or(&note_rel)
            );
            let same_name = self.target(store, &same_name_rel)?;
            let files = [
                image.as_ref().map(|(_, target)| target.abs.clone()),
                Some(same_name.abs),
                Some(target.abs),
            ];
            for file in files.into_iter().flatten() {
                match fs::remove_file(&file) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err(Fail::Unknown),
                }
            }
            store.remove_pointers(&note_rel);
            if let Some((image_rel, _)) = &image {
                let prefix = format!("{image_rel}|");
                self.thumbs.retain(|key, _| !key.starts_with(&prefix));
            }
            store.emit_changed(json!({ "op": "delete", "path": target.virtual_path.clone() }));
            Ok(json!({ "ok": true, "text": "Forgotten." }))
        })();
        match outcome {
            Ok(value) => value,
            Err(Fail::Known(message)) => json!({ "ok": false, "text": message }),
            Err(Fail::Unknown) => json!({ "ok": false, "text": "It was not deleted." }),
        }
    }

    pub fn count(&mut self, store: &mut FileMemory) -> usize {
        self.list(store).len()
    }
}

fn what_line(body: &str) -> Option<String> {
    body.lines().find_map(|line| {
        line.strip_prefix("- What:")
            .map(|rest| rest.trim().to_string())
            .filter(|text| !text.is_empty())
    })
}
