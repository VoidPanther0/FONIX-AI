//! Fonix ki Ruh — awareness ka dimagh, Claude Agent SDK par (wohi harness jo dono voices chalata hai).
//!
//! 23 Nov 2026 (Usman): awareness "ek call wala" dimagh na rahe, Fonix ki ZINDA RUH bane — jo
//! peeche jaagti hai, mehsoos karti hai, aur yaadash ki maalik hai: parhti hai, nayi yaad likhti
//! hai, purani sanwarti hai. Sirf jab Fonix app chal rahi ho (app band = ruh bhi band).
//!
//!     app (lib/awareness/soul.ts) ──POST /soul/think──> yahan ──> Claude Code
//!     qadam ──stdout {"event": "soul", "kind": "step"}──> app   (parha / likha)
//!     jawab ──stdout {"event": "soul", "kind": "done", "text": …}──> app (JSON faisla)
//!
//! Do tarah ki soch (`mode`):
//!   moment  awareness ka ek lamha: yaadash dekho, zaroorat ho to note kholo, kuch seekha
//!           ho to likho, phir JSON faisla (chup / bolo / dekho) — engine.ts wohi chalata hai.
//!   sleep   din mein ek dafa "neend": aaj ki baatein yaadash mein bithao, bikhri yaadein
//!           jodo, apni diary likho. User door ho tab (app phir bhi chal rahi ho).
//!
//! Yaadash = Claude Code ki OFFICIAL auto memory (`autoMemoryDirectory`), wohi folder aur wohi
//! qaide jo New voice ke hain (agent.memory_options). MEMORY.md CLI khud pehle paigham mein laata hai.
//!
//! Ruh PC par sirf yaadash chhoti hai. Pehre (PreToolUse, fail-closed):
//!   - Tools sirf Read / Glob / Grep / Write / Edit — aur sab SIRF yaadash ke folder mein.
//!     PowerShell, web, doosri files: hain hi nahi.
//!   - Likhai sirf `.md` notes par, chhupe folder (".xyz") par nahi.
//!   - YAAD KABHI NAHI MITTI: kisi maujood note par likhne se PEHLE us ki naqal backup mein
//!     (yaadash ke folder se BAHAR — ruh usay chhoo bhi nahi sakti). Note ko aadhe se chhota
//!     karna ya bara hissa mitana rad — jorna / sanwarna haan.
//!   - Har soch mein parhne / likhne ki ginti ki hadd; poori soch ki ghari.
//!
//! Rust port of `soul.py`. Same public functions/types/constants/behavior.
//!
//! `claude_agent_sdk` ka koi Rust binding is crate mein nahi hai, is liye SDK ki
//! jagah [`SoulEngine`] / [`SoulClient`] traits hain (asal binding crate jode to
//! [`set_engine`] se lagta hai). Un ke baghair `think` saaf `engine_missing`
//! lautta hai. Baqi `crate::world`, `crate::visual`, `crate::agent` aur
//! `crate::pipeline` ke apne port hain.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use chrono::{Local, NaiveDate, NaiveDateTime};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::config::{ConfigError, Settings, agent_home, agent_thinking, work_settings};
use crate::host;

// Gateway ke hisaab mein wohi naam jo purani awareness ka tha (ledger mein alag nazar aaye).
pub const PURPOSE: &str = "awareness";
// System prompt Windows ki command line par jata hai (SDK `--system-prompt`): ~32k ki hadd se neeche.
pub const MAX_SYSTEM_CHARS: usize = 24_000;
pub const MAX_PROMPT_CHARS: usize = 60_000;
pub const MAX_MEMORY_DIR_CHARS: usize = 1024;
const ID_CHARS: usize = 64;

// Tasveerein (screen / camera): engine.ts ek soch mein zyada se zyada 1 screen + 3 camera bhejta hai.
pub const MAX_IMAGES: usize = 4;
pub const MAX_IMAGE_B64_CHARS: usize = 4_000_000;
pub const IMAGE_TYPES: [&str; 3] = ["image/jpeg", "image/png", "image/webp"];

// Ruh ka halka Claude: har lamha sochna hai, is liye sab se tez aur sasta (Cloud par model
// gateway tay karta hai — wohi jo Classic ke kaam ka hai).
pub const SOUL_MODEL_ANTHROPIC: &str = "claude-haiku-5-5";
pub const SOUL_MODEL_OPENROUTER: &str = "anthropic/claude-haiku-5.5";

#[derive(Debug, Clone, PartialEq)]
pub struct Mode {
    pub effort: String,
    pub max_turns: i64,
    pub max_reads: i64,
    pub max_writes: i64,
    pub max_output_tokens: i64,
    pub timeout_secs: f64,
}

pub static MODES: LazyLock<HashMap<&'static str, Mode>> = LazyLock::new(|| {
    let mut modes = HashMap::new();
    // Lamha: zyada tar ek do qadam (fehrist dekhi, shayad ek note khola) — phir faisla.
    modes.insert(
        "moment",
        Mode {
            effort: "low".to_string(),
            max_turns: 14,
            max_reads: 8,
            max_writes: 4,
            max_output_tokens: 2_000,
            timeout_secs: 90.0,
        },
    );
    // Neend: poori yaadash dekh kar jorna — lamba magar din mein ek dafa.
    modes.insert(
        "sleep",
        Mode {
            effort: "medium".to_string(),
            max_turns: 48,
            max_reads: 40,
            max_writes: 16,
            max_output_tokens: 8_000,
            timeout_secs: 300.0,
        },
    );
    modes
});

pub const READ_TOOLS: [&str; 3] = ["Read", "Glob", "Grep"];
pub const WRITE_TOOLS: [&str; 2] = ["Write", "Edit"];
pub const TOOLS: [&str; 5] = ["Read", "Glob", "Grep", "Write", "Edit"];

// Note itna chhota ho jaye (purane ke muqable) to "mitana" — rad.
pub const SHRINK_FLOOR: f64 = 0.5;
// Edit mein itne se bara hissa bilkul khali kar dena = mitana — rad.
pub const ERASE_CHARS: usize = 300;
// Backup itne din rakhe jate hain (us ke baad purane din ka folder saaf).
pub const BACKUP_DAYS: i64 = 30;
pub const MAX_NOTE_CHARS: usize = 40_000;

pub const OUTSIDE_MEMORY: &str = "You can only read and write inside your memory folder.";
pub const NO_OTHER_TOOLS: &str =
    "You only have your memory: Read, Glob, Grep, Write and Edit inside the memory folder.";
pub const ONLY_NOTES: &str = "You can only write Markdown notes (.md) in your memory folder, not hidden files or other file types.";
pub const NO_ERASING: &str = "You never erase memories. Do not shorten a note or remove a big part of it — add to it, \
merge, or correct a detail instead.";
pub const READ_LIMIT_TEXT: &str =
    "You have read enough for this moment. Decide now with what you know.";
pub const WRITE_LIMIT_TEXT: &str = "You have written enough for now. Finish with what you have.";
pub const NOTE_TOO_LONG: &str =
    "That note would be too long. Keep notes short; start a new note for a new subject.";

// ── Chhote helpers (Python ki shakl) ─────────────────────────────────────────

/// Python `str(value)`.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Python `str(value or "")`.
fn or_empty(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) if number.as_f64() == Some(0.0) => String::new(),
        Some(Value::Array(items)) if items.is_empty() => String::new(),
        Some(Value::Object(map)) if map.is_empty() => String::new(),
        Some(value) => py_str(value),
    }
}

/// Python ki truthiness.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_string()
    } else {
        text.chars().take(limit).collect()
    }
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

fn run_id(raw: Option<&Value>) -> Result<String, ConfigError> {
    let text = or_empty(raw).trim().to_string();
    if text.is_empty()
        || char_len(&text) > ID_CHARS
        || !text
            .chars()
            .all(|ch| ch.is_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err(ConfigError::new(
            "bad_request",
            "run: chhota naam chahiye (harf, adad, - _)",
        ));
    }
    Ok(text)
}

/// App ka bheja yaadash ka folder: poora raasta aur asli folder ho, warna '' (ruh nahi chalti).
fn memory_dir(raw: Option<&Value>) -> String {
    let value = or_empty(raw).trim().to_string();
    if value.is_empty()
        || char_len(&value) > MAX_MEMORY_DIR_CHARS
        || value.contains('\0')
        || !Path::new(&value).is_absolute()
    {
        return String::new();
    }
    if Path::new(&value).is_dir() {
        value
    } else {
        String::new()
    }
}

// ── Raaste ───────────────────────────────────────────────────────────────────

/// Python `os.path.abspath` + `normpath` (disk par nahi jata).
fn absolute(path: &str) -> PathBuf {
    let path = Path::new(path);
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    normalize(&full)
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(std::path::MAIN_SEPARATOR.to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            Component::Normal(name) => out.push(name),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Python `os.path.realpath` (symlink/junction khol kar); na milay to lexical raasta.
fn real_path(path: &str) -> PathBuf {
    let path = absolute(path);
    if let Ok(real) = std::fs::canonicalize(&path) {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .map(|base| base.join(name))
            .unwrap_or(path),
        _ => path,
    }
}

/// Python `os.path.relpath`.
fn relative(target: &Path, base: &Path) -> PathBuf {
    let target: Vec<Component> = target.components().collect();
    let base: Vec<Component> = base.components().collect();
    let mut shared = 0;
    while shared < target.len() && shared < base.len() && target[shared] == base[shared] {
        shared += 1;
    }
    let mut out = PathBuf::new();
    for _ in shared..base.len() {
        out.push("..");
    }
    for component in &target[shared..] {
        out.push(component.as_os_str());
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Backup yaadash ke folder ke BAHAR, us ke saath wale chhupe folder mein: ruh ki pohnch se door.
///
/// %APPDATA%\\Stonic AI\\Memory\\u-123  →  %APPDATA%\\Stonic AI\\Memory\\.soul-backup\\u-123
pub fn backup_root(memory_dir: &str) -> String {
    let full = absolute(memory_dir);
    let text = full
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_string();
    let trimmed = Path::new(&text);
    let base = trimmed.parent().unwrap_or_else(|| Path::new(""));
    let name = trimmed.file_name().unwrap_or_default();
    base.join(".soul-backup")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

/// Yaadash ke folder ke andar koi hissa "." se shuru hota hai? (.git, .migration.json …)
fn hidden(path: &str, memory_dir: &str) -> bool {
    let target = real_path(path);
    let base = real_path(memory_dir);
    let Ok(relative) = target.strip_prefix(&base) else {
        // Python relpath yahan "..\\…" deta hai, aur ".." bhi "." se shuru hota hai.
        return true;
    };
    relative.components().any(|component| match component {
        Component::Normal(name) => name.to_string_lossy().starts_with('.'),
        _ => false,
    })
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

// ── Ek soch ka hisaab ────────────────────────────────────────────────────────

/// Ek likhai jo pehre ne ijazat di: file (yaadash ke nisbat) aur kya hua.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WriteRecord {
    pub file: String,
    pub action: String,
}

pub struct Run {
    pub id: String,
    pub mode: String,
    pub memory_dir: String,
    pub started: Instant,
    pub started_wall: f64,
    pub client: tokio::sync::Mutex<Option<Arc<dyn SoulClient>>>,
    pub task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub stopped: AtomicBool,
    pub reads: AtomicI64,
    pub turns: AtomicI64,
    // Is soch mein likhi gayi notes: [{"file": "family.md", "action": "created" | "updated"}]
    pub writes: Mutex<Vec<WriteRecord>>,
}

impl Run {
    pub fn new(
        id: impl Into<String>,
        mode: impl Into<String>,
        memory_dir: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            mode: mode.into(),
            memory_dir: memory_dir.into(),
            started: Instant::now(),
            started_wall: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs_f64())
                .unwrap_or(0.0),
            client: tokio::sync::Mutex::new(None),
            task: Mutex::new(None),
            stopped: AtomicBool::new(false),
            reads: AtomicI64::new(0),
            turns: AtomicI64::new(0),
            writes: Mutex::new(Vec::new()),
        }
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// Pehra: (ijazat, wajah). Sirf yaadash ka folder; likhai sirf .md par; mitana nahi.
pub fn review(name: &str, args: &Map<String, Value>, run: &Run, limits: &Mode) -> (bool, String) {
    if !TOOLS.contains(&name) || run.memory_dir.is_empty() {
        return (false, NO_OTHER_TOOLS.to_string());
    }
    if READ_TOOLS.contains(&name) {
        if run.reads.load(Ordering::SeqCst) >= limits.max_reads {
            return (false, READ_LIMIT_TEXT.to_string());
        }
        if name == "Read" {
            return if crate::world::inside(args.get("file_path"), &run.memory_dir) {
                (true, String::new())
            } else {
                (false, OUTSIDE_MEMORY.to_string())
            };
        }
        if let Some(path) = args.get("path") {
            if truthy(path) && !crate::world::inside(Some(path), &run.memory_dir) {
                return (false, OUTSIDE_MEMORY.to_string());
            }
        }
        let pattern = or_empty(args.get("pattern"));
        if name == "Glob"
            && (Path::new(&pattern).is_absolute()
                || pattern
                    .replace('\\', "/")
                    .split('/')
                    .any(|part| part == ".."))
        {
            return (false, OUTSIDE_MEMORY.to_string());
        }
        return (true, String::new());
    }

    // Write / Edit
    let target = or_empty(args.get("file_path"));
    if !crate::world::inside(Some(&Value::String(target.clone())), &run.memory_dir) {
        return (false, OUTSIDE_MEMORY.to_string());
    }
    if !target.to_lowercase().ends_with(".md") || hidden(&target, &run.memory_dir) {
        return (false, ONLY_NOTES.to_string());
    }
    if run.writes.lock().len() as i64 >= limits.max_writes {
        return (false, WRITE_LIMIT_TEXT.to_string());
    }
    let old = if Path::new(&target).is_file() {
        read(&target)
    } else {
        None
    };
    if name == "Write" {
        let content = or_empty(args.get("content"));
        if char_len(&content) > MAX_NOTE_CHARS {
            return (false, NOTE_TOO_LONG.to_string());
        }
        if let Some(old) = old {
            if !old.trim().is_empty()
                && (char_len(content.trim()) as f64) < char_len(old.trim()) as f64 * SHRINK_FLOOR
            {
                return (false, NO_ERASING.to_string());
            }
        }
        return (true, String::new());
    }
    let old_string = or_empty(args.get("old_string"));
    let new_string = or_empty(args.get("new_string"));
    if char_len(&old_string) >= ERASE_CHARS
        && (char_len(new_string.trim()) as f64) < char_len(&old_string) as f64 * SHRINK_FLOOR
    {
        return (false, NO_ERASING.to_string());
    }
    if args.get("replace_all").is_some_and(truthy) && char_len(&new_string) < char_len(&old_string)
    {
        return (false, NO_ERASING.to_string());
    }
    (true, String::new())
}

/// Maujood note ki naqal likhai se PEHLE. Raasta lautta hai ('' = note naya tha / naqal na ho saki).
pub fn back_up(
    target: &str,
    memory_dir: &str,
    now: Option<NaiveDateTime>,
) -> std::io::Result<String> {
    if !Path::new(target).is_file() {
        return Ok(String::new());
    }
    let now = now.unwrap_or_else(|| Local::now().naive_local());
    let relative = relative(&real_path(target), &real_path(memory_dir));
    let safe = relative
        .to_string_lossy()
        .replace('\\', "__")
        .replace('/', "__");
    let folder = Path::new(&backup_root(memory_dir)).join(now.format("%Y-%m-%d").to_string());
    std::fs::create_dir_all(&folder)?;
    let millis = now.timestamp_subsec_micros() / 1000;
    let dest = folder.join(format!("{}-{:03}-{}", now.format("%H%M%S"), millis, safe));
    std::fs::copy(target, &dest)?;
    Ok(dest.to_string_lossy().into_owned())
}

/// BACKUP_DAYS se purane din ke folder saaf (sirf backup — yaadash nahi). Kitne hataye.
pub fn prune_backups(memory_dir: &str, now: Option<NaiveDateTime>) -> std::io::Result<i64> {
    let root = backup_root(memory_dir);
    if !Path::new(&root).is_dir() {
        return Ok(0);
    }
    let now = now.unwrap_or_else(|| Local::now().naive_local());
    let cutoff = now - chrono::Duration::days(BACKUP_DAYS);
    let mut removed = 0;
    for entry in std::fs::read_dir(&root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(day) = NaiveDate::parse_from_str(&name, "%Y-%m-%d") else {
            continue;
        };
        let day = day.and_hms_opt(0, 0, 0).unwrap_or_default();
        if day < cutoff {
            let _ = std::fs::remove_dir_all(entry.path());
            removed += 1;
        }
    }
    Ok(removed)
}

/// Ruh ka model: Cloud par gateway ka; apni key par halka Claude (Haiku); muft Gemini par wohi.
pub fn soul_model(settings: &Settings) -> String {
    if settings.is_cloud() {
        return settings.brain.model.clone();
    }
    if settings.brain.provider == "anthropic" {
        return SOUL_MODEL_ANTHROPIC.to_string();
    }
    if settings.brain.provider == "openrouter" {
        return SOUL_MODEL_OPENROUTER.to_string();
    }
    settings.brain.model.clone()
}

pub fn soul_workspace() -> String {
    let path = Path::new(&agent_home()).join("soul");
    let _ = std::fs::create_dir_all(&path);
    path.to_string_lossy().into_owned()
}

/// App ki tasveerein (data: URL) → Anthropic image blocks. Ghalat / bari tasveer chhor di jati hai.
pub fn parse_images(raw: &Value) -> Vec<Value> {
    let mut blocks = Vec::new();
    let items: &[Value] = raw.as_array().map(Vec::as_slice).unwrap_or(&[]);
    for item in items.iter().take(MAX_IMAGES) {
        let text = or_empty(Some(item));
        if !text.starts_with("data:") || !text.contains(";base64,") {
            continue;
        }
        let Some((head, data)) = text[5..].split_once(";base64,") else {
            continue;
        };
        let media = head.trim().to_lowercase();
        if !IMAGE_TYPES.contains(&media.as_str())
            || data.is_empty()
            || char_len(data) > MAX_IMAGE_B64_CHARS
        {
            continue;
        }
        let first: String = data.chars().take(64).collect();
        let padded = format!("{}{}", first, "=".repeat((4 - first.len() % 4) % 4));
        if base64::engine::general_purpose::STANDARD
            .decode(padded.as_bytes())
            .is_err()
        {
            continue;
        }
        blocks.push(json!({
            "type": "image",
            "source": {"type": "base64", "media_type": media, "data": data},
        }));
    }
    blocks
}

// ── SDK ki shakal ────────────────────────────────────────────────────────────
//
// claude_agent_sdk ka Rust binding nahi hai. Ye types wohi cheezein hain jo
// soul.py SDK se leta hai: options, client, aur message ki shakal.

/// Tool permission ka faisla (SDK `PermissionResultAllow` / `PermissionResultDeny`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Permission {
    Allow,
    Deny(String),
}

/// AssistantMessage ka ek block: text, ya tool use (input + name).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContentBlock {
    pub text: String,
    pub name: Option<String>,
    pub input: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AssistantMessage {
    pub content: Vec<ContentBlock>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResultMessage {
    pub is_error: bool,
    pub errors: Option<Vec<String>>,
    pub result: Option<String>,
    pub subtype: Option<String>,
    pub total_cost_usd: Option<f64>,
    pub usage: Option<Map<String, Value>>,
}

/// SDK ke message jo `receive_response` deta hai.
#[derive(Debug, Clone, PartialEq)]
pub enum SdkMessage {
    Assistant(AssistantMessage),
    Result(ResultMessage),
    Other,
}

/// ClaudeSDKClient ki shakal. Asal SDK binding ise laagu karta hai.
#[async_trait::async_trait]
pub trait SoulClient: Send + Sync {
    async fn connect(&self) -> Result<(), String>;
    async fn query_text(&self, prompt: &str) -> Result<(), String>;
    async fn query_messages(&self, message: Value) -> Result<(), String>;
    async fn receive_response(&self) -> Option<SdkMessage>;
    async fn interrupt(&self) -> Result<(), String>;
    async fn disconnect(&self) -> Result<(), String>;
}

pub type CanUseTool = Arc<dyn Fn(&str, &Map<String, Value>) -> Permission + Send + Sync>;
pub type PreToolUseHook = Arc<dyn Fn(&Map<String, Value>) -> Value + Send + Sync>;

#[derive(Clone)]
pub struct HookMatcher {
    pub hooks: Vec<PreToolUseHook>,
    pub on_failure: String,
}

/// ClaudeAgentOptions ke kwargs, ek struct mein.
#[derive(Clone, Default)]
pub struct Options {
    pub model: String,
    pub system_prompt: Value,
    pub tools: Vec<String>,
    pub permission_mode: String,
    pub can_use_tool: Option<CanUseTool>,
    pub hooks: HashMap<String, Vec<HookMatcher>>,
    pub setting_sources: Vec<String>,
    pub max_turns: i64,
    pub cwd: String,
    pub effort: String,
    pub env: HashMap<String, String>,
    pub extra_args: Map<String, Value>,
    pub stderr: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    pub settings: Option<String>,
    pub thinking: Option<Value>,
}

/// Options se client banane wala. Asal SDK binding ise laagu karta hai.
pub trait SoulEngine: Send + Sync {
    fn client(&self, options: Options) -> Arc<dyn SoulClient>;
}

static ENGINE: Mutex<Option<Arc<dyn SoulEngine>>> = Mutex::new(None);

/// SDK binding crate jode to yahan lagao (ek hi ruh engine).
pub fn set_engine(engine: Option<Arc<dyn SoulEngine>>) {
    *ENGINE.lock() = engine;
}

fn engine() -> Option<Arc<dyn SoulEngine>> {
    ENGINE.lock().clone()
}

// ── Khabar aur soch ─────────────────────────────────────────────────────────

fn emit(run: &Run, kind: &str, fields: Value) {
    let mut message = Map::new();
    message.insert("run".to_string(), json!(run.id));
    message.insert("mode".to_string(), json!(run.mode));
    message.insert("kind".to_string(), json!(kind));
    if let Value::Object(extra) = fields {
        for (key, value) in extra {
            message.insert(key, value);
        }
    }
    host::emit("soul", Value::Object(message));
}

/// Claude Code ke options: halka Claude, sirf yaadash ke tools, official auto memory.
pub fn options_for(settings: &Settings, system: &str, run: &Arc<Run>) -> Options {
    let limits = MODES
        .get(run.mode.as_str())
        .cloned()
        .expect("known soul mode");
    let model = settings.brain.model.clone();
    let mut env = crate::pipeline::agent_env(settings, &agent_home(), "soul");
    env.insert(
        "CLAUDE_CODE_MAX_OUTPUT_TOKENS".to_string(),
        limits.max_output_tokens.to_string(),
    );
    let (memory_env, memory_settings) = crate::agent::memory_options(&run.memory_dir);
    env.extend(memory_env);

    let decide: Arc<dyn Fn(&str, &Map<String, Value>) -> (bool, String) + Send + Sync> = {
        let run = run.clone();
        let limits = limits.clone();
        Arc::new(move |name: &str, args: &Map<String, Value>| {
            let (allowed, reason) = review(name, args, &run, &limits);
            if !allowed {
                log::info!("Soul[{}]: {} rad — {}", run.id, name, clip(&reason, 80));
                return (allowed, reason);
            }
            if READ_TOOLS.contains(&name) {
                let n = run.reads.fetch_add(1, Ordering::SeqCst) + 1;
                let target = {
                    let file = or_empty(args.get("file_path"));
                    if file.is_empty() {
                        or_empty(args.get("pattern"))
                    } else {
                        file
                    }
                };
                let base = Path::new(&target)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                emit(
                    &run,
                    "step",
                    json!({"tool": "read", "file": clip(&base, 80), "n": n}),
                );
                return (true, String::new());
            }
            let target = or_empty(args.get("file_path"));
            let existed = Path::new(&target).is_file();
            if let Err(error) = back_up(&target, &run.memory_dir, None) {
                // Naqal na ban saki to likhai bhi nahi — "yaad kabhi nahi mitti" ka waada pehle.
                log::warn!(
                    "Soul[{}]: backup na ban saka — likhai rad ({error})",
                    run.id
                );
                return (
                    false,
                    "Your memory could not be saved safely right now. Do not write; carry on without it."
                        .to_string(),
                );
            }
            let file = relative(&real_path(&target), &real_path(&run.memory_dir))
                .to_string_lossy()
                .replace('\\', "/");
            let action = if existed { "updated" } else { "created" };
            let n = {
                let mut writes = run.writes.lock();
                writes.push(WriteRecord {
                    file: clip(&file, 120),
                    action: action.to_string(),
                });
                writes.len()
            };
            emit(
                &run,
                "step",
                json!({"tool": "write", "file": clip(&file, 120), "action": action, "n": n}),
            );
            (true, String::new())
        })
    };

    let pre_tool_use: PreToolUseHook = {
        let decide = decide.clone();
        Arc::new(move |input_data: &Map<String, Value>| {
            let name = or_empty(input_data.get("tool_name"));
            let args = input_data
                .get("tool_input")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let (allowed, reason) = decide(&name, &args);
            let mut output = Map::new();
            output.insert("hookEventName".to_string(), json!("PreToolUse"));
            output.insert(
                "permissionDecision".to_string(),
                json!(if allowed { "allow" } else { "deny" }),
            );
            if !allowed {
                output.insert("permissionDecisionReason".to_string(), json!(reason));
            }
            json!({"hookSpecificOutput": output})
        })
    };

    let can_use_tool: CanUseTool = {
        let run = run.clone();
        let limits = limits.clone();
        Arc::new(move |name: &str, args: &Map<String, Value>| {
            // Sirf wo call jis par hook faisla na de saka: pehra phir bhi wohi (ginti dobara nahi).
            let (allowed, reason) = review(name, args, &run, &limits);
            if allowed {
                Permission::Allow
            } else {
                Permission::Deny(reason)
            }
        })
    };

    let mut hooks = HashMap::new();
    hooks.insert(
        "PreToolUse".to_string(),
        vec![HookMatcher {
            hooks: vec![pre_tool_use],
            on_failure: "block".to_string(),
        }],
    );

    let stderr: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|line: &str| {
        let text: String = line.trim_end().chars().take(400).collect();
        log::debug!("claude[soul]: {text}");
    });

    Options {
        model: model.clone(),
        system_prompt: json!({"type": "custom", "prompt": system, "snapshot": false}),
        tools: if run.memory_dir.is_empty() {
            Vec::new()
        } else {
            TOOLS.iter().map(|name| name.to_string()).collect()
        },
        permission_mode: "default".to_string(),
        can_use_tool: Some(can_use_tool),
        hooks,
        setting_sources: Vec::new(),
        max_turns: limits.max_turns,
        cwd: if run.memory_dir.is_empty() {
            soul_workspace()
        } else {
            run.memory_dir.clone()
        },
        effort: limits.effort.clone(),
        env,
        extra_args: {
            let mut map = Map::new();
            map.insert("no-session-persistence".to_string(), Value::Null);
            map
        },
        stderr: Some(stderr),
        settings: memory_settings.and_then(|text| {
            serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| serde_json::to_string(&value).ok())
        }),
        thinking: agent_thinking(&model, &limits.effort),
    }
}

/// App ki request: mode, system, prompt, images, settings, memory_dir), jaanch ke saath.
pub struct Request {
    pub mode: String,
    pub system: String,
    pub prompt: String,
    pub images: Vec<Value>,
    pub settings: Settings,
    pub memory_dir: String,
}

fn request(payload: &Value) -> Result<Request, ConfigError> {
    let Some(payload) = payload.as_object() else {
        return Err(ConfigError::new("bad_request", "JSON object chahiye"));
    };
    let mode = {
        let value = or_empty(payload.get("mode"));
        if value.is_empty() {
            "moment".to_string()
        } else {
            value
        }
    };
    if !MODES.contains_key(mode.as_str()) {
        return Err(ConfigError::new("bad_request", "mode: moment | sleep"));
    }
    let system = or_empty(payload.get("system")).trim().to_string();
    if system.is_empty() || char_len(&system) > MAX_SYSTEM_CHARS {
        return Err(ConfigError::new(
            "bad_request",
            format!("system: 1–{MAX_SYSTEM_CHARS} huroof"),
        ));
    }
    let prompt = or_empty(payload.get("prompt")).trim().to_string();
    if prompt.is_empty() {
        return Err(ConfigError::new("bad_request", "prompt chahiye"));
    }
    let mut settings = work_settings(payload.get("config").unwrap_or(&Value::Null))?;
    settings.brain.model = soul_model(&settings);
    settings.brain.thinking = MODES
        .get(mode.as_str())
        .map(|mode| mode.effort.clone())
        .unwrap_or_default();
    if settings.is_cloud() {
        settings.cloud.purpose = PURPOSE.to_string();
    }
    Ok(Request {
        mode,
        system,
        prompt: clip(&prompt, MAX_PROMPT_CHARS),
        images: parse_images(payload.get("images").unwrap_or(&Value::Null)),
        settings,
        memory_dir: memory_dir(payload.get("memory_dir")),
    })
}

// ── Chal rahi sochon ki fehrist ──────────────────────────────────────────────

static RUNS: LazyLock<Mutex<HashMap<String, Arc<Run>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Ruh ki ek soch (POST /soul/think): {run, mode, system, prompt, images?, config, memory_dir}. Foran lautta hai.
pub async fn think(payload: &Value) -> Result<Value, ConfigError> {
    if !payload.is_object() {
        return Err(ConfigError::new("bad_request", "JSON object chahiye"));
    }
    let run_id = run_id(payload.get("run"))?;
    let request = request(payload)?;
    let missing = crate::visual::route_missing(&request.settings);
    if !missing.is_empty() {
        return Ok(json!({"ok": false, "code": missing}));
    }
    if request.memory_dir.is_empty() {
        // Yaadash nahi (sign out / band) = ruh nahi; app purane halke dimagh par soch leti hai.
        return Ok(json!({"ok": false, "code": "no_memory"}));
    }
    let mut to_stop: Vec<String> = Vec::new();
    {
        let runs = RUNS.lock();
        if runs.contains_key(&run_id) {
            return Ok(json!({"ok": false, "code": "duplicate"}));
        }
        for other in runs.values() {
            if other.mode == "sleep" || request.mode == "sleep" {
                // Neend ke dauran naya lamha (ya lamhe ke dauran neend) nahi: ek waqt mein ek ruh.
                return Ok(json!({"ok": false, "code": "busy"}));
            }
            // Naya lamha purane se taaza hai: purana roko.
            log::info!("Soul[{}]: naya lamha aaya — purana roka", other.id);
            to_stop.push(other.id.clone());
        }
    }
    for id in to_stop {
        stop_id(&id).await?;
    }
    let Some(engine) = engine() else {
        // SDK binding nahi lagi: ruh chal hi nahi sakti (jhooti kamyabi nahi).
        return Ok(json!({"ok": false, "code": "engine_missing"}));
    };
    let current = Arc::new(Run::new(
        run_id.clone(),
        request.mode.clone(),
        request.memory_dir.clone(),
    ));
    RUNS.lock().insert(run_id.clone(), current.clone());
    let task = tokio::spawn(drive(
        current.clone(),
        request.settings,
        request.system,
        request.prompt,
        request.images,
        engine,
    ));
    *current.task.lock() = Some(task);
    Ok(json!({"ok": true, "run": run_id, "mode": request.mode}))
}

/// Query ka paigham: text + image blocks, SDK ke user message ki shakl mein.
fn messages(prompt: &str, images: &[Value]) -> Value {
    let mut content = vec![json!({"type": "text", "text": prompt})];
    content.extend(images.iter().cloned());
    json!({"type": "user", "message": {"role": "user", "content": content}, "parent_tool_use_id": null})
}

enum Stop {
    Cancelled,
    Timeout,
    Failed(String),
}

/// Aakhri khabar: jo bhi ho, ek hi dafa `done` jati hai (task abort ho to Drop se bhi).
struct Finisher {
    run: Arc<Run>,
    model: String,
    status: String,
    error: String,
    detail: String,
    final_text: String,
    cost: Option<f64>,
    usage: Map<String, Value>,
    client: Option<Arc<dyn SoulClient>>,
    finished: bool,
}

impl Finisher {
    fn new(run: Arc<Run>, model: String) -> Self {
        Self {
            run,
            model,
            status: "done".to_string(),
            error: String::new(),
            detail: String::new(),
            final_text: String::new(),
            cost: None,
            usage: Map::new(),
            client: None,
            finished: false,
        }
    }

    fn finalize(&mut self) -> Option<Arc<dyn SoulClient>> {
        if self.finished {
            return None;
        }
        self.finished = true;
        if self.status == "done" {
            if self.run.stopped() {
                self.status = "stopped".to_string();
            } else if self.final_text.trim().is_empty() {
                self.status = "failed".to_string();
                self.error = "empty".to_string();
            }
        }
        RUNS.lock().remove(&self.run.id);
        let writes = confirmed_writes(&self.run);
        *self.run.writes.lock() = writes.clone();
        let ms = self.run.started.elapsed().as_millis() as i64;
        let mut fields = Map::new();
        fields.insert("status".to_string(), json!(self.status));
        fields.insert("error".to_string(), json!(self.error));
        fields.insert("detail".to_string(), json!(self.detail));
        fields.insert(
            "text".to_string(),
            json!(if self.status == "done" {
                clip(&self.final_text, 24_000)
            } else {
                String::new()
            }),
        );
        fields.insert(
            "writes".to_string(),
            serde_json::to_value(&writes).unwrap_or_else(|_| Value::Array(Vec::new())),
        );
        fields.insert(
            "reads".to_string(),
            json!(self.run.reads.load(Ordering::SeqCst)),
        );
        fields.insert(
            "turns".to_string(),
            json!(self.run.turns.load(Ordering::SeqCst)),
        );
        fields.insert("ms".to_string(), json!(ms));
        fields.insert("model".to_string(), json!(self.model));
        if let Some(cost) = self.cost {
            fields.insert("cost_usd".to_string(), json!(cost));
        }
        if !self.usage.is_empty() {
            fields.insert("usage".to_string(), Value::Object(self.usage.clone()));
        }
        emit(&self.run, "done", Value::Object(fields));
        log::info!(
            "Soul[{}] ({}): {}{} — {} ms, {} parhi, {} likhi, {} qadam",
            self.run.id,
            self.run.mode,
            self.status,
            if self.error.is_empty() {
                String::new()
            } else {
                format!(" ({})", self.error)
            },
            ms,
            self.run.reads.load(Ordering::SeqCst),
            writes.len(),
            self.run.turns.load(Ordering::SeqCst)
        );
        self.client.take()
    }

    async fn finish(&mut self) {
        let client = self.finalize();
        if let Some(client) = client {
            if tokio::time::timeout(Duration::from_secs(5), client.disconnect())
                .await
                .is_err()
            {
                log::debug!("Soul: dimagh band karte hue waqt guzar gaya");
            }
        }
    }
}

impl Drop for Finisher {
    fn drop(&mut self) {
        if let Some(client) = self.finalize() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(5), client.disconnect()).await;
                });
            }
        }
    }
}

async fn drive(
    current: Arc<Run>,
    settings: Settings,
    system: String,
    prompt: String,
    images: Vec<Value>,
    engine: Arc<dyn SoulEngine>,
) {
    let free = !settings.is_cloud() && settings.brain.provider == "gemini";
    let mut finisher = Finisher::new(current.clone(), settings.brain.model.clone());

    let outcome = async {
        if let Err(error) = prune_backups(&current.memory_dir, None) {
            log::debug!("Soul: backup saaf nahi hue: {error}");
        }
        let limits = MODES
            .get(current.mode.as_str())
            .cloned()
            .expect("known soul mode");
        let client = engine.client(options_for(&settings, &system, &current));
        finisher.client = Some(client.clone());
        client.connect().await.map_err(Stop::Failed)?;
        *current.client.lock().await = Some(client.clone());
        if current.stopped() {
            return Err(Stop::Cancelled);
        }
        emit(&current, "started", json!({"images": images.len()}));
        if images.is_empty() {
            client.query_text(&prompt).await.map_err(Stop::Failed)?;
        } else {
            client
                .query_messages(messages(&prompt, &images))
                .await
                .map_err(Stop::Failed)?;
        }
        let receive = async {
            while let Some(message) = client.receive_response().await {
                if current.stopped() {
                    return Err(Stop::Cancelled);
                }
                match message {
                    SdkMessage::Assistant(message) => {
                        current.turns.fetch_add(1, Ordering::SeqCst);
                        let text: String = message
                            .content
                            .iter()
                            .map(|block| block.text.as_str())
                            .collect();
                        let used_tool = message
                            .content
                            .iter()
                            .any(|block| block.input.is_some() && block.name.is_some());
                        if let Some(error) = message.error {
                            finisher.status = "failed".to_string();
                            finisher.error = crate::visual::classify(&text, &error).to_string();
                            finisher.detail = clip(&text, 300);
                        } else if used_tool {
                            finisher.final_text.clear();
                        } else if !text.trim().is_empty() {
                            finisher.final_text = text;
                        }
                    }
                    SdkMessage::Result(message) => {
                        if message.is_error && finisher.status != "failed" {
                            let reason = message
                                .errors
                                .as_ref()
                                .map(|errors| errors.join("; "))
                                .filter(|text| !text.is_empty())
                                .or_else(|| message.result.clone().filter(|text| !text.is_empty()))
                                .or_else(|| message.subtype.clone().filter(|text| !text.is_empty()))
                                .unwrap_or_default();
                            finisher.status = "failed".to_string();
                            finisher.error = crate::visual::classify(&reason, "").to_string();
                            finisher.detail = clip(&reason, 300);
                        }
                        if !free {
                            finisher.cost = message.total_cost_usd;
                        }
                        if let Some(raw_usage) = message.usage {
                            finisher.usage = raw_usage
                                .into_iter()
                                .filter(|(key, value)| {
                                    [
                                        "input_tokens",
                                        "output_tokens",
                                        "cache_read_input_tokens",
                                        "cache_creation_input_tokens",
                                    ]
                                    .contains(&key.as_str())
                                        && (value.as_i64().is_some() || value.as_u64().is_some())
                                })
                                .collect();
                        }
                    }
                    SdkMessage::Other => {}
                }
            }
            Ok(())
        };
        match tokio::time::timeout(Duration::from_secs_f64(limits.timeout_secs), receive).await {
            Err(_) => Err(Stop::Timeout),
            Ok(result) => result,
        }
    }
    .await;

    match outcome {
        Ok(()) => {}
        Err(Stop::Cancelled) => finisher.status = "stopped".to_string(),
        Err(Stop::Timeout) => {
            finisher.status = "failed".to_string();
            finisher.error = "timeout".to_string();
        }
        Err(Stop::Failed(text)) => {
            let known = finisher.client.is_some();
            finisher.status = "failed".to_string();
            finisher.error = if !known {
                "engine_failed".to_string()
            } else {
                crate::visual::classify(&text, "").to_string()
            };
            finisher.detail = clip(&text, 300);
            log::error!("Soul[{}]: {text}", finisher.run.id);
        }
    }
    finisher.finish().await;
}

/// Sirf wo likhai jo waqai disk par hui (pehra ijazat deta hai, magar Edit phir bhi nakaam ho sakta hai).
pub fn confirmed_writes(run: &Run) -> Vec<WriteRecord> {
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for item in run.writes.lock().iter() {
        let path = Path::new(&run.memory_dir).join(&item.file);
        let changed = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map(|since| since.as_secs_f64() >= run.started_wall - 1.0)
            .unwrap_or(false);
        if changed && !seen.contains(&item.file) {
            seen.push(item.file.clone());
            out.push(item.clone());
        }
    }
    out
}

async fn stop_id(id: &str) -> Result<bool, ConfigError> {
    let Some(current) = RUNS.lock().get(id).cloned() else {
        return Ok(false);
    };
    current.stopped.store(true, Ordering::SeqCst);
    let client = current.client.lock().await.clone();
    if let Some(client) = client {
        match tokio::time::timeout(Duration::from_secs(3), client.interrupt()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log::debug!("Soul interrupt: {error}"),
            Err(_) => log::debug!("Soul interrupt: waqt guzar gaya"),
        }
    }
    if let Some(task) = current.task.lock().as_ref() {
        if !task.is_finished() {
            task.abort();
        }
    }
    Ok(true)
}

/// Chalti soch roko (awareness band hui, app band, ya naya lamha).
pub async fn stop(run_id: &Value) -> Result<bool, ConfigError> {
    let id = run_id_checked(run_id)?;
    stop_id(&id).await
}

fn run_id_checked(raw: &Value) -> Result<String, ConfigError> {
    run_id(Some(raw))
}

pub fn status() -> Value {
    let runs = RUNS.lock();
    let list: Vec<Value> = runs
        .values()
        .map(|item| {
            json!({
                "run": item.id,
                "mode": item.mode,
                "reads": item.reads.load(Ordering::SeqCst),
                "writes": item.writes.lock().len(),
            })
        })
        .collect();
    json!({"runs": list})
}

pub async fn close_all() {
    let runs: Vec<Arc<Run>> = RUNS.lock().values().cloned().collect();
    for run in &runs {
        let _ = stop_id(&run.id).await;
    }
    let tasks: Vec<tokio::task::JoinHandle<()>> = runs
        .iter()
        .filter_map(|run| run.task.lock().take())
        .collect();
    futures::future::join_all(tasks).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("stonic-soul-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn moment() -> Mode {
        MODES.get("moment").cloned().unwrap()
    }

    fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect()
    }

    #[test]
    fn clip_counts_characters() {
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcd", 3), "abc");
        assert_eq!(clip("urdu", 0), "");
    }

    #[test]
    fn run_ids_are_short_and_plain() {
        assert_eq!(run_id(Some(&json!("abc-1_2"))).unwrap(), "abc-1_2");
        assert_eq!(run_id(Some(&json!("  abc  "))).unwrap(), "abc");
        assert!(run_id(None).is_err());
        assert!(run_id(Some(&json!(""))).is_err());
        assert!(run_id(Some(&json!("a b"))).is_err());
        assert!(run_id(Some(&json!("a/b"))).is_err());
        assert!(run_id(Some(&json!("x".repeat(ID_CHARS + 1)))).is_err());
    }

    #[test]
    fn backup_root_sits_beside_memory_in_a_hidden_folder() {
        let dir = std::env::temp_dir()
            .join("Stonic AI")
            .join("Memory")
            .join("u-123");
        let expected = std::env::temp_dir()
            .join("Stonic AI")
            .join("Memory")
            .join(".soul-backup")
            .join("u-123");
        assert_eq!(PathBuf::from(backup_root(&dir.to_string_lossy())), expected);
        // Trailing separator ka koi asar nahi.
        assert_eq!(
            backup_root(&format!("{}\\", dir.to_string_lossy())),
            backup_root(&dir.to_string_lossy())
        );
    }

    #[test]
    fn hidden_sees_dot_folders_inside_memory_only() {
        let root = temp_dir("hidden");
        let note = root.join("family.md");
        fs::write(&note, "x").unwrap();
        let dot = root.join(".git");
        fs::create_dir_all(&dot).unwrap();
        let root_text = root.to_string_lossy();
        assert!(!hidden(&note.to_string_lossy(), &root_text));
        assert!(hidden(&dot.join("config").to_string_lossy(), &root_text));
        assert!(hidden(
            &std::env::temp_dir().join("elsewhere.md").to_string_lossy(),
            &root_text
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn images_must_be_small_valid_data_urls() {
        let good = "data:image/png;base64,aGVsbG8=";
        let blocks = parse_images(&json!([
            good,
            "data:image/gif;base64,aGVsbG8=",
            "data:image/png;base64,!!!!",
            "not a data url",
            12
        ]));
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["source"]["media_type"], "image/png");
        assert_eq!(blocks[0]["source"]["data"], "aGVsbG8=");
        // Zyada tasveerein chhor di jati hain.
        let many: Vec<Value> = (0..MAX_IMAGES + 2).map(|_| json!(good)).collect();
        assert_eq!(parse_images(&Value::Array(many)).len(), MAX_IMAGES);
    }

    #[test]
    fn review_guards_memory() {
        let root = temp_dir("review");
        let root_text = root.to_string_lossy().into_owned();
        let note = root.join("family.md");
        fs::write(&note, "a long old note").unwrap();
        let hidden_note = root.join(".private").join("x.md");
        fs::create_dir_all(hidden_note.parent().unwrap()).unwrap();
        fs::write(&hidden_note, "x").unwrap();

        let run = Run::new("r", "moment", root_text.clone());
        let limits = moment();

        let read = args(&[("file_path", json!(note.to_string_lossy()))]);
        assert_eq!(review("Read", &read, &run, &limits), (true, String::new()));
        let outside = args(&[("file_path", json!("C:\\Windows\\win.ini"))]);
        assert_eq!(review("Read", &outside, &run, &limits).0, false);
        let shell = args(&[]);
        assert_eq!(review("PowerShell", &shell, &run, &limits).0, false);

        let new_note = args(&[
            ("file_path", json!(root.join("new.md").to_string_lossy())),
            ("content", json!("hello")),
        ]);
        assert_eq!(
            review("Write", &new_note, &run, &limits),
            (true, String::new())
        );

        let shrink = args(&[
            ("file_path", json!(note.to_string_lossy())),
            ("content", json!("tiny")),
        ]);
        assert_eq!(review("Write", &shrink, &run, &limits).1, NO_ERASING);

        let hidden_write = args(&[
            ("file_path", json!(hidden_note.to_string_lossy())),
            ("content", json!("hello")),
        ]);
        assert_eq!(review("Write", &hidden_write, &run, &limits).1, ONLY_NOTES);

        let non_note = args(&[
            ("file_path", json!(root.join("x.txt").to_string_lossy())),
            ("content", json!("hello")),
        ]);
        assert_eq!(review("Write", &non_note, &run, &limits).1, ONLY_NOTES);

        let erase = args(&[
            ("file_path", json!(note.to_string_lossy())),
            ("old_string", json!("x".repeat(ERASE_CHARS))),
            ("new_string", json!("")),
        ]);
        assert_eq!(review("Edit", &erase, &run, &limits).1, NO_ERASING);

        let replace_all_shrink = args(&[
            ("file_path", json!(note.to_string_lossy())),
            ("old_string", json!("aa")),
            ("new_string", json!("a")),
            ("replace_all", json!(true)),
        ]);
        assert_eq!(
            review("Edit", &replace_all_shrink, &run, &limits).1,
            NO_ERASING
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_limit_stops_reads() {
        let root = temp_dir("limit");
        let root_text = root.to_string_lossy().into_owned();
        let note = root.join("a.md");
        fs::write(&note, "x").unwrap();
        let run = Run::new("r", "moment", root_text);
        run.reads.store(moment().max_reads, Ordering::SeqCst);
        let read = args(&[("file_path", json!(note.to_string_lossy()))]);
        assert_eq!(review("Read", &read, &run, &moment()).1, READ_LIMIT_TEXT);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn backups_copy_before_writing_and_prune_old_days() {
        let root = temp_dir("backup").join("u-1");
        fs::create_dir_all(&root).unwrap();
        let note = root.join("family.md");
        fs::write(&note, "old").unwrap();
        let now = NaiveDate::from_ymd_opt(2026, 11, 23)
            .unwrap()
            .and_hms_milli_opt(10, 20, 30, 456)
            .unwrap();
        let dest = back_up(&note.to_string_lossy(), &root.to_string_lossy(), Some(now)).unwrap();
        assert!(dest.contains(".soul-backup"));
        assert!(dest.ends_with("102030-456-family.md"));
        assert_eq!(fs::read_to_string(&dest).unwrap(), "old");

        // Purane din ka folder saaf, naya rehta hai.
        let old = Path::new(&backup_root(&root.to_string_lossy())).join("2020-01-01");
        fs::create_dir_all(&old).unwrap();
        let removed = prune_backups(&root.to_string_lossy(), Some(now)).unwrap();
        assert_eq!(removed, 1);
        assert!(!old.exists());
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }
}
