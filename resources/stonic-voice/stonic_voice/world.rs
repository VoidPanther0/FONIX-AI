//! Your world ka brief — wohi Claude Agent SDK harness jo dono voices ka dimagh chalata hai.
//!
//! 14 Nov 2026 (Usman): baayan panel "Your world" ka apna alag sasta model nahi. Jo
//! dimagh user ne chuna hai (Fonix Cloud, apni Claude / OpenRouter key, ya muft Gemini
//! key) wohi Claude Code harness din mein ek dafa:
//!
//!     1. user ki yaadein khud parhta hai   (Read / Glob / Grep — SIRF yaadash ka folder)
//!     2. us ke hisaab se web par dhoondta hai  (`web_search`, zyada se zyada MAX_SEARCHES)
//!     3. aakhir mein ek brief likhta hai    (JSON — app use panel mein dikhati hai)
//!
//!     app (lib/mind/brief-harness.ts) ──POST /world/run──> yahan ──> Claude Code
//!     qadam ──stdout {"event": "world", "kind": "step"}──> app  ("Reading… / Searching…")
//!     search ──stdout {"event": "world", "kind": "search"}──> main process (web-search.js)
//!            <──POST /world/search-result── natija (matn + sources)
//!     brief ──stdout {"event": "world", "kind": "done", "text": …}──> app
//!
//! Ye dimagh PC par kuch nahi karta, sirf parhta aur dhoondta hai:
//!   - Tools sirf Read / Glob / Grep, aur pehra (PreToolUse, fail-closed) unhein yaadash
//!     ke folder se bahar nahi jane deta. PowerShell, Write, Edit — hain hi nahi.
//!   - Web search app ka apna (main process: Cloud gateway ya user ki chabi) — chabiyan
//!     engine tak aati hi nahi. Ginti yahin: MAX_SEARCHES ke baad search rad.
//!   - `setting_sources=[]`, notebook disk par nahi (`--no-session-persistence`).
//!   - Prompt app bhejti hai — wahi us ki maalik hai (src/lib/mind/brief.ts).
//!
//! Rust port of `world.py`.
//!
//! `claude_agent_sdk` Cargo.toml mein nahi: [`WorldClient`], [`Message`] aur
//! [`AgentOptions`] us SDK ka chhota roop hain. Asli binding crate assemble hone par
//! [`set_client_factory`] se lagti hai. `crate::pipeline::agent_env` aur
//! `crate::visual::{classify, route_missing}` sibling ports hain.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use tokio::sync::{oneshot, Notify};
use tokio::task::JoinHandle;

use crate::config::{agent_home, agent_thinking, work_settings, ConfigError, Settings};
use crate::host;
use crate::pipeline::agent_env;
use crate::visual::{classify, route_missing};

// Hisaab mein ye kharcha "world" ke naam (gateway ka `x-stonic-purpose`).
pub const PURPOSE: &str = "world";
// System prompt Windows ki command line par jata hai (SDK `--system-prompt`): ~32k ki hadd se neeche.
pub const MAX_SYSTEM_CHARS: usize = 20_000;
// User ka paigham stdin se: aaj ki tareekh, profile, yaadash ki fehrist (MEMORY.md).
pub const MAX_PROMPT_CHARS: usize = 60_000;
// Ek brief mein web searches ki sakht hadd (app kam maang sakti hai, zyada nahi).
pub const MAX_SEARCHES: i64 = 5;
// Qadam: chhote models ek qadam mein ek hi file parhte hain — is liye hadd khuli, aur
// kharcha yaadon ki ginti (MAX_READS) aur searches (MAX_SEARCHES) se qaboo mein.
pub const MAX_TURNS: i64 = 48;
// Ek brief mein yaadash ke itne tools (Read / Glob / Grep); us ke baad "ab dhoondo".
pub const MAX_READS: i64 = 40;
// Soch: yaadon mein se kya aham hai aur kya dhoondna hai — ye faisla "low" par kamzor hota hai.
pub const EFFORT: &str = "medium";
pub const MAX_OUTPUT_TOKENS: i64 = 6_000;
// Poore kaam ki ghari (app ki apni ghari is se pehle bajti hai — ye aakhri pehra hai).
pub const RUN_TIMEOUT_SECS: f64 = 300.0;
// Ek search ka intezar (main process: Gemini 15 s + Claude 35 s ka silsila).
pub const SEARCH_TIMEOUT_SECS: f64 = 75.0;
// Search ka sawal: ek chhota public topic (lamba matn = yaadon ka hissa bahar jane ka khatra).
pub const MAX_QUERY_CHARS: usize = 160;
pub const MAX_SEARCH_TEXT_CHARS: usize = 6_000;
pub const MAX_SOURCES_PER_SEARCH: usize = 10;
pub const MAX_SOURCES: usize = 60;
// Dimagh ko link ka sirf itna hissa dikhta hai (pehchan ke liye); asli link app ke paas rehta hai.
pub const MAX_SOURCE_SHOWN_CHARS: usize = 90;
pub const MAX_BRIEF_CHARS: usize = 24_000;
pub const MAX_MEMORY_DIR_CHARS: usize = 1024;
const ID_CHARS: usize = 64;

pub const READ_TOOLS: [&str; 3] = ["Read", "Glob", "Grep"];
pub const SERVER: &str = "world";
pub const SEARCH_TOOL: &str = "web_search";
pub const SEARCH_LIMIT_TEXT: &str =
    "Search limit reached for this brief. Write the brief now from what you already found.";
pub const READ_LIMIT_TEXT: &str =
    "You have read enough of the notes. Search the web now, then write the brief.";
pub const OUTSIDE_MEMORY: &str =
    "You can only read inside the memory folder. Read the notes there, then search the web.";
pub const NO_OTHER_TOOLS: &str =
    "This brief only reads the memory folder and searches the web.";

/// `mcp__{SERVER}__{SEARCH_TOOL}`.
pub fn search_tool_full() -> String {
    format!("mcp__{SERVER}__{SEARCH_TOOL}")
}

fn py_or_empty(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Bool(false)) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) if number.as_f64() == Some(0.0) => String::new(),
        Some(Value::Array(items)) if items.is_empty() => String::new(),
        Some(Value::Object(fields)) if fields.is_empty() => String::new(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(other) => other.to_string(),
    }
}

fn clip_str(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn clip(value: Option<&Value>, limit: usize) -> String {
    clip_str(&py_or_empty(value), limit)
}

fn run_id(raw: Option<&Value>) -> Result<String, ConfigError> {
    let text = py_or_empty(raw);
    let text = text.trim();
    if text.is_empty()
        || text.chars().count() > ID_CHARS
        || !text.chars().all(|ch| ch.is_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err(ConfigError::new(
            "bad_request",
            "run: chhota naam chahiye (harf, adad, - _)",
        ));
    }
    Ok(text.to_string())
}

/// App ka bheja yaadash ka folder: poora raasta aur asli folder ho, warna "" (yaadein nahi).
fn memory_dir(raw: Option<&Value>) -> String {
    let value = py_or_empty(raw);
    let value = value.trim();
    if value.is_empty()
        || value.chars().count() > MAX_MEMORY_DIR_CHARS
        || value.contains('\0')
        || !Path::new(value).is_absolute()
    {
        return String::new();
    }
    if Path::new(value).is_dir() {
        value.to_string()
    } else {
        String::new()
    }
}

fn strip_verbatim(text: &str) -> String {
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    text.strip_prefix(r"\\?\").unwrap_or(text).to_string()
}

/// `os.path.normcase(os.path.realpath(path)).rstrip("\\/")`.
fn real(path: &str) -> std::io::Result<String> {
    let resolved = std::fs::canonicalize(path)?;
    let text = strip_verbatim(&resolved.to_string_lossy());
    let text = if cfg!(windows) { text.to_lowercase() } else { text };
    Ok(text.trim_end_matches(['\\', '/']).to_string())
}

/// Ye raasta (shortcut / junction khol kar) is folder ke andar hai?
pub fn inside(path: Option<&Value>, root: &str) -> bool {
    let path = py_or_empty(path);
    if root.is_empty() || path.is_empty() {
        return false;
    }
    let (target, base) = match (real(&path), real(root)) {
        (Ok(target), Ok(base)) => (target, base),
        _ => return false,
    };
    target == base || target.starts_with(&format!("{base}{}", std::path::MAIN_SEPARATOR))
}

/// Pehra: sirf yaadash ke folder ka parhna aur (hadd ke andar) web search. (ijazat, wajah)
pub fn review(
    name: &str,
    args: &Map<String, Value>,
    memory_dir: &str,
    searches: i64,
    max_searches: i64,
    reads: i64,
) -> (bool, String) {
    if name == search_tool_full() {
        return if searches < max_searches {
            (true, String::new())
        } else {
            (false, SEARCH_LIMIT_TEXT.to_string())
        };
    }
    if !READ_TOOLS.contains(&name) || memory_dir.is_empty() {
        return (false, NO_OTHER_TOOLS.to_string());
    }
    if reads >= MAX_READS {
        return (false, READ_LIMIT_TEXT.to_string());
    }
    if name == "Read" {
        return if inside(args.get("file_path"), memory_dir) {
            (true, String::new())
        } else {
            (false, OUTSIDE_MEMORY.to_string())
        };
    }
    // Glob / Grep: raasta na ho to cwd (= yaadash ka folder); ho to usi ke andar.
    if let Some(path) = args.get("path") {
        if !py_or_empty(Some(path)).is_empty() && !inside(Some(path), memory_dir) {
            return (false, OUTSIDE_MEMORY.to_string());
        }
    }
    let pattern = py_or_empty(args.get("pattern"));
    if name == "Glob"
        && (Path::new(&pattern).is_absolute()
            || pattern.replace('\\', "/").split('/').any(|part| part == ".."))
    {
        return (false, OUTSIDE_MEMORY.to_string());
    }
    (true, String::new())
}

/// Yaadash ka folder na ho to dimagh ka khali cwd (us ke paas file tools hote hi nahi).
pub fn world_workspace() -> String {
    let path = Path::new(&agent_home()).join("world");
    if let Err(error) = std::fs::create_dir_all(&path) {
        log::warn!("World: workspace {} nahi bana — {error}", path.display());
    }
    path.to_string_lossy().into_owned()
}

// ── Ek brief ─────────────────────────────────────────────────────────────────

struct RunState {
    client: Option<Arc<dyn WorldClient>>,
    task: Option<JoinHandle<()>>,
    stopped: bool,
    searches: i64,
    reads: i64,
    turns: i64,
    waiting: HashMap<String, oneshot::Sender<Value>>,
    // uri -> title, jis tarteeb mein search ne diye (app sirf inhi links ko asli maanti hai).
    sources: Vec<(String, String)>,
}

/// Ek chalta brief.
pub struct Run {
    pub id: String,
    pub memory_dir: String,
    pub max_searches: i64,
    started: Instant,
    state: Mutex<RunState>,
    stop: Notify,
}

impl Run {
    fn new(id: &str, memory_dir: &str, max_searches: i64) -> Self {
        Run {
            id: id.to_string(),
            memory_dir: memory_dir.to_string(),
            max_searches,
            started: Instant::now(),
            state: Mutex::new(RunState {
                client: None,
                task: None,
                stopped: false,
                searches: 0,
                reads: 0,
                turns: 0,
                waiting: HashMap::new(),
                sources: Vec::new(),
            }),
            stop: Notify::new(),
        }
    }

    fn stopped(&self) -> bool {
        self.state.lock().stopped
    }

    fn emit(&self, kind: &str, fields: Value) {
        let mut obj = Map::new();
        obj.insert("run".to_string(), json!(self.id));
        obj.insert("kind".to_string(), json!(kind));
        if let Value::Object(extra) = fields {
            for (key, value) in extra {
                obj.insert(key, value);
            }
        }
        host::emit("world", Value::Object(obj));
    }
}

static RUNS: LazyLock<Mutex<HashMap<String, Arc<Run>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

// ── SDK ka jor ──────────────────────────────────────────────────────────────

/// Ek content block jitna world.rs ko chahiye: text, aur tool ka naam / input.
#[derive(Debug, Clone, Default)]
pub struct ContentBlock {
    pub text: String,
    pub name: Option<String>,
    pub input: Option<Value>,
}

/// SDK ke paighamaat ka wohi hissa jo world.rs parhta hai.
#[derive(Debug, Clone)]
pub enum Message {
    Assistant {
        content: Vec<ContentBlock>,
        error: String,
    },
    Result {
        is_error: bool,
        errors: Vec<String>,
        result: String,
        subtype: String,
        total_cost_usd: Option<f64>,
    },
}

/// `claude_agent_sdk.ClaudeSDKClient` ka chhota roop.
#[async_trait]
pub trait WorldClient: Send + Sync {
    async fn connect(&self) -> Result<(), String>;
    async fn query(&self, prompt: &str) -> Result<(), String>;
    fn receive_response(&self) -> BoxStream<'static, Message>;
    async fn interrupt(&self) -> Result<(), String>;
    async fn disconnect(&self) -> Result<(), String>;
}

pub type WorldClientFactory = Arc<dyn Fn(AgentOptions) -> Arc<dyn WorldClient> + Send + Sync>;

static CLIENT_FACTORY: OnceLock<WorldClientFactory> = OnceLock::new();

/// SDK binding lagao (ek dafa). Pehli call jeet ti hai.
pub fn set_client_factory(factory: WorldClientFactory) -> bool {
    CLIENT_FACTORY.set(factory).is_ok()
}

/// `ClaudeAgentOptions` ka wohi hissa jo world.rs set karta hai.
///
/// `hooks`, `can_use_tool` aur `stderr` SDK binding ke paas jate hain: is file mein
/// [`pre_tool_use`] aur [`can_use_tool`] un ka kaam hain.
#[derive(Debug, Clone, Default)]
pub struct AgentOptions {
    pub model: String,
    pub system_prompt: Value,
    pub tools: Vec<String>,
    pub mcp_servers: Vec<String>,
    pub permission_mode: String,
    pub setting_sources: Vec<String>,
    pub max_turns: i64,
    pub cwd: String,
    pub effort: String,
    pub env: HashMap<String, String>,
    pub extra_args: Vec<(String, Option<String>)>,
    pub thinking: Option<Value>,
}

/// `claude_agent_sdk.PermissionResultAllow` / `PermissionResultDeny`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionResult {
    Allow,
    Deny { message: String },
}

/// Search tool ka SDK jor: handler [`SearchTool::call`] hai.
#[derive(Clone)]
pub struct SearchTool {
    pub run: Arc<Run>,
}

impl SearchTool {
    /// Python ka handler `handler(args)`.
    pub async fn call(&self, args: &Value) -> Value {
        let run = &self.run;
        let query: String = args
            .get("query")
            .map(|value| py_or_empty(Some(value)))
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
        if query.is_empty() {
            return tool_error("query is required.");
        }
        let searches = run.state.lock().searches;
        if searches >= run.max_searches {
            return tool_error(SEARCH_LIMIT_TEXT);
        }
        let number = {
            let mut state = run.state.lock();
            state.searches += 1;
            state.searches
        };
        let call_id = uuid::Uuid::new_v4().simple().to_string()[..16].to_string();
        let (sender, receiver) = oneshot::channel();
        run.state.lock().waiting.insert(call_id.clone(), sender);
        run.emit("search", json!({"id": call_id, "query": query, "n": number}));
        let result = match tokio::time::timeout(
            Duration::from_secs_f64(SEARCH_TIMEOUT_SECS),
            receiver,
        )
        .await
        {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => json!({"ok": false, "text": "The brief stopped before this search finished."}),
            Err(_) => {
                log::warn!(
                    "World[{}]: search {:.0} s mein jawab na de saka",
                    run.id,
                    SEARCH_TIMEOUT_SECS
                );
                json!({"ok": false, "text": "The search did not answer in time. Carry on with what you have."})
            }
        };
        run.state.lock().waiting.remove(&call_id);
        let text = result.get("text").map(|v| py_or_empty(Some(v))).unwrap_or_default();
        let text = text.trim().to_string();
        if result.get("ok") != Some(&Value::Bool(true)) {
            let message: &str = if text.is_empty() {
                "The search did not work."
            } else {
                text.as_str()
            };
            return tool_error(message);
        }
        // Har link ko is brief mein ek number: dimagh brief mein sirf number likhta hai
        // ("ref": 3) — lamba link copy nahi karta (Google ke links 200+ huroof ke hote hain).
        let mut lines: Vec<String> = Vec::new();
        {
            let mut state = run.state.lock();
            let items = result
                .get("sources")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for source in items {
                let uri = py_or_empty(source.get("uri"));
                let title = py_or_empty(source.get("title"));
                if !uri.starts_with("https://") {
                    continue;
                }
                if !state.sources.iter().any(|(known, _)| known == &uri) {
                    if state.sources.len() >= MAX_SOURCES {
                        continue;
                    }
                    state.sources.push((uri.clone(), title.clone()));
                }
                let number = state
                    .sources
                    .iter()
                    .position(|(known, _)| known == &uri)
                    .unwrap_or(0)
                    + 1;
                let shown_title = if title.is_empty() { "source" } else { title.as_str() };
                lines.push(format!(
                    "[{number}] {shown_title} — {}",
                    clip_str(&uri, MAX_SOURCE_SHOWN_CHARS)
                ));
            }
        }
        let mut body = if text.is_empty() {
            "No results found.".to_string()
        } else {
            text
        };
        if !lines.is_empty() {
            body = format!("{body}\n\nSources:\n{}", lines.join("\n"));
        }
        json!({"content": [{"type": "text", "text": body}]})
    }
}

fn tool_error(message: &str) -> Value {
    json!({"content": [{"type": "text", "text": message}], "is_error": true})
}

pub fn search_tool(run: Arc<Run>) -> SearchTool {
    SearchTool { run }
}

/// Pehra ka faisla + ginti. (ijazat, wajah)
fn decide(run: &Run, name: &str, args: &Map<String, Value>) -> (bool, String) {
    let (searches, reads) = {
        let state = run.state.lock();
        (state.searches, state.reads)
    };
    let (allowed, reason) = review(name, args, &run.memory_dir, searches, run.max_searches, reads);
    if !allowed {
        log::info!(
            "World[{}]: {} rad — {}",
            run.id,
            name,
            reason.chars().take(80).collect::<String>()
        );
    } else if READ_TOOLS.contains(&name) {
        let n = {
            let mut state = run.state.lock();
            state.reads += 1;
            state.reads
        };
        let target = {
            let file = py_or_empty(args.get("file_path"));
            if file.is_empty() { py_or_empty(args.get("pattern")) } else { file }
        };
        let name = Path::new(&target)
            .file_name()
            .map(|part| part.to_string_lossy().into_owned())
            .unwrap_or_default();
        run.emit(
            "step",
            json!({"tool": "read", "detail": clip_str(&name, 80), "n": n}),
        );
    }
    (allowed, reason)
}

/// `PreToolUse` hook (fail-closed: hook gire to tool nahi chalta).
pub fn pre_tool_use(run: &Run, input_data: &Value) -> Value {
    let name = py_or_empty(input_data.get("tool_name"));
    let args = input_data
        .get("tool_input")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let (allowed, reason) = decide(run, &name, &args);
    let mut output = Map::new();
    output.insert("hookEventName".to_string(), json!("PreToolUse"));
    output.insert(
        "permissionDecision".to_string(),
        json!(if allowed { "allow" } else { "deny" }),
    );
    if !allowed {
        output.insert("permissionDecisionReason".to_string(), json!(reason));
    }
    json!({"hookSpecificOutput": Value::Object(output)})
}

/// Sirf wo call jis par upar wala hook faisla na de saka: wohi pehra dobara.
pub fn can_use_tool(run: &Run, name: &str, args: &Map<String, Value>) -> PermissionResult {
    let (allowed, reason) = decide(run, name, args);
    if allowed {
        PermissionResult::Allow
    } else {
        PermissionResult::Deny { message: reason }
    }
}

/// Claude Code ke options: user ka dimagh, sirf parhna + web search, likhna kuch nahi.
pub fn options_for(settings: &Settings, system: &str, run: &Run) -> AgentOptions {
    let model = settings.brain.model.clone();
    let mut env = agent_env(settings, &agent_home(), "world");
    env.insert(
        "CLAUDE_CODE_MAX_OUTPUT_TOKENS".to_string(),
        MAX_OUTPUT_TOKENS.to_string(),
    );
    let thinking = agent_thinking(&model, EFFORT);
    AgentOptions {
        model,
        system_prompt: json!({"type": "custom", "prompt": system, "snapshot": false}),
        // Yaadash ka folder na ho (sign out / yaadash band) to file tools hi nahi.
        tools: if run.memory_dir.is_empty() {
            Vec::new()
        } else {
            READ_TOOLS.iter().map(|name| name.to_string()).collect()
        },
        mcp_servers: vec![SERVER.to_string()],
        permission_mode: "default".to_string(),
        // Pehra fail-closed: hook gire to tool NAHI chalta.
        setting_sources: Vec::new(),
        max_turns: MAX_TURNS,
        cwd: if run.memory_dir.is_empty() {
            world_workspace()
        } else {
            run.memory_dir.clone()
        },
        effort: EFFORT.to_string(),
        env,
        extra_args: vec![("no-session-persistence".to_string(), None)],
        thinking,
    }
}

/// App ki request: (system, prompt, settings, memory_dir, max_searches), jaanch ke saath.
pub struct Request {
    pub system: String,
    pub prompt: String,
    pub settings: Settings,
    pub memory_dir: String,
    pub max_searches: i64,
}

fn request(payload: &Value) -> Result<Request, ConfigError> {
    let Some(object) = payload.as_object() else {
        return Err(ConfigError::new("bad_request", "JSON object chahiye"));
    };
    let system = py_or_empty(object.get("system"));
    let system = system.trim().to_string();
    if system.is_empty() || system.chars().count() > MAX_SYSTEM_CHARS {
        return Err(ConfigError::new(
            "bad_request",
            format!("system: 1–{MAX_SYSTEM_CHARS} huroof"),
        ));
    }
    let prompt = py_or_empty(object.get("prompt"));
    let prompt = prompt.trim().to_string();
    if prompt.is_empty() {
        return Err(ConfigError::new("bad_request", "prompt chahiye"));
    }
    let mut settings = work_settings(object.get("config").unwrap_or(&Value::Null))?;
    settings.brain.thinking = EFFORT.to_string();
    if settings.is_cloud() {
        settings.cloud.purpose = PURPOSE.to_string();
    }
    let asked = match object.get("max_searches") {
        None | Some(Value::Null) => MAX_SEARCHES,
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(MAX_SEARCHES),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(MAX_SEARCHES),
        Some(Value::Bool(true)) => 1,
        Some(_) => MAX_SEARCHES,
    };
    let asked = if asked == 0 { MAX_SEARCHES } else { asked };
    Ok(Request {
        system,
        prompt: clip_str(&prompt, MAX_PROMPT_CHARS),
        settings,
        memory_dir: memory_dir(object.get("memory_dir")),
        max_searches: asked.clamp(1, MAX_SEARCHES),
    })
}

/// App ka brief (POST /world/run): {run, system, prompt, config, memory_dir?, max_searches?}. Foran lautta hai.
pub async fn run(payload: &Value) -> Result<Value, ConfigError> {
    if !payload.is_object() {
        return Err(ConfigError::new("bad_request", "JSON object chahiye"));
    }
    let id = run_id(payload.get("run"))?;
    let Request {
        system,
        prompt,
        settings,
        memory_dir,
        max_searches,
    } = request(payload)?;
    // Dimagh ka raasta wohi jo Classic ke kaam / Visual Hub ka hai (Claude, ya muft Gemini key ka pul).
    let missing = route_missing(&settings);
    if !missing.is_empty() {
        return Ok(json!({"ok": false, "code": missing}));
    }
    if RUNS.lock().contains_key(&id) {
        return Ok(json!({"ok": false, "code": "duplicate"}));
    }
    // Ek waqt mein ek hi brief: naya aaye (app dobara khuli) to purana rukta hai.
    let others: Vec<String> = RUNS.lock().keys().cloned().collect();
    for other in others {
        log::info!("World[{other}]: naya brief aaya — purana roka");
        stop_key(&other).await;
    }
    let current = Arc::new(Run::new(&id, &memory_dir, max_searches));
    RUNS.lock().insert(id.clone(), Arc::clone(&current));
    let task = tokio::spawn(drive(Arc::clone(&current), settings, system, prompt));
    current.state.lock().task = Some(task);
    Ok(json!({"ok": true, "run": id, "memory": !memory_dir.is_empty()}))
}

enum DriveFailure {
    Cancelled,
    Timeout,
    Failed(String),
}

async fn drive(current: Arc<Run>, settings: Settings, system: String, prompt: String) {
    let mut status = "done".to_string();
    let mut error = String::new();
    let mut detail = String::new();
    // aakhri paigham jis mein koi tool nahi = brief
    let mut final_text = String::new();
    let mut cost: Option<f64> = None;
    let free = !settings.is_cloud() && settings.brain.provider == "gemini";
    let mut client_slot: Option<Arc<dyn WorldClient>> = None;

    let outcome: Result<(), DriveFailure> = async {
        let factory = CLIENT_FACTORY.get().cloned().ok_or_else(|| {
            DriveFailure::Failed("engine_failed: Claude SDK client binding is not set".to_string())
        })?;
        let options = options_for(&settings, &system, &current);
        let client = factory(options);
        client.connect().await.map_err(DriveFailure::Failed)?;
        current.state.lock().client = Some(Arc::clone(&client));
        client_slot = Some(Arc::clone(&client));
        if current.stopped() {
            return Err(DriveFailure::Cancelled);
        }
        current.emit("started", json!({"memory": !current.memory_dir.is_empty()}));
        client.query(&prompt).await.map_err(DriveFailure::Failed)?;
        let mut stream = client.receive_response();
        let deadline = Instant::now() + Duration::from_secs_f64(RUN_TIMEOUT_SECS);
        loop {
            if current.stopped() {
                return Err(DriveFailure::Cancelled);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(DriveFailure::Timeout);
            }
            let notified = current.stop.notified();
            let next = tokio::select! {
                _ = notified => return Err(DriveFailure::Cancelled),
                next = tokio::time::timeout(left, stream.next()) => match next {
                    Err(_) => return Err(DriveFailure::Timeout),
                    Ok(next) => next,
                },
            };
            let Some(message) = next else {
                break;
            };
            match message {
                Message::Assistant {
                    content,
                    error: message_error,
                } => {
                    current.state.lock().turns += 1;
                    let text: String = content.iter().map(|block| block.text.as_str()).collect();
                    let used_tool = content
                        .iter()
                        .any(|block| block.input.is_some() && block.name.is_some());
                    if !message_error.is_empty() {
                        status = "failed".to_string();
                        error = classify(&text, &message_error);
                        detail = clip_str(&text, 300);
                    } else if used_tool {
                        final_text.clear();
                    } else if !text.trim().is_empty() {
                        final_text = text;
                        current.emit("step", json!({"tool": "write", "detail": "", "n": 0}));
                    }
                }
                Message::Result {
                    is_error,
                    errors,
                    result,
                    subtype,
                    total_cost_usd,
                } => {
                    if is_error && status != "failed" {
                        let reason = if !errors.is_empty() {
                            errors.join("; ")
                        } else if !result.is_empty() {
                            result
                        } else {
                            subtype
                        };
                        status = "failed".to_string();
                        error = classify(&reason, "");
                        detail = clip_str(&reason, 300);
                    }
                    if !free {
                        cost = total_cost_usd;
                    }
                }
            }
        }
        Ok(())
    }
    .await;

    match outcome {
        Ok(()) => {
            if status == "done" && final_text.trim().is_empty() {
                status = "failed".to_string();
                error = "empty".to_string();
            }
        }
        Err(DriveFailure::Cancelled) => status = "stopped".to_string(),
        Err(DriveFailure::Timeout) => {
            status = "failed".to_string();
            error = "timeout".to_string();
        }
        Err(DriveFailure::Failed(text)) => {
            status = "failed".to_string();
            error = if client_slot.is_none() {
                "engine_failed".to_string()
            } else {
                classify(&text, "")
            };
            detail = clip_str(&text, 300);
            log::error!("World[{}]: {text}", current.id);
        }
    }

    // finally
    RUNS.lock().remove(&current.id);
    let waiters: Vec<oneshot::Sender<Value>> = {
        let mut state = current.state.lock();
        state.waiting.drain().map(|(_, sender)| sender).collect()
    };
    for sender in waiters {
        let _ = sender.send(json!({"ok": false, "text": "The brief stopped before this search finished."}));
    }
    let ms = current.started.elapsed().as_millis() as i64;
    let (sources, searches, reads, turns) = {
        let state = current.state.lock();
        (
            state.sources.clone(),
            state.searches,
            state.reads,
            state.turns,
        )
    };
    let mut fields = Map::new();
    fields.insert("status".to_string(), json!(status.clone()));
    fields.insert("error".to_string(), json!(error.clone()));
    fields.insert("detail".to_string(), json!(detail));
    fields.insert(
        "text".to_string(),
        json!(if status == "done" {
            clip_str(&final_text, MAX_BRIEF_CHARS)
        } else {
            String::new()
        }),
    );
    fields.insert(
        "sources".to_string(),
        Value::Array(
            sources
                .iter()
                .map(|(uri, title)| json!({"uri": uri, "title": title}))
                .collect(),
        ),
    );
    fields.insert("searches".to_string(), json!(searches));
    fields.insert("reads".to_string(), json!(reads));
    fields.insert("turns".to_string(), json!(turns));
    fields.insert("ms".to_string(), json!(ms));
    if let Some(cost) = cost {
        fields.insert("cost_usd".to_string(), json!(cost));
    }
    current.emit("done", Value::Object(fields));
    log::info!(
        "World[{}]: {}{} — {ms} ms, {reads} yaadein, {searches} searches, {turns} qadam",
        current.id,
        status,
        if error.is_empty() {
            String::new()
        } else {
            format!(" ({error})")
        }
    );
    if let Some(client) = client_slot {
        let _ = tokio::time::timeout(Duration::from_secs(5), client.disconnect()).await;
    }
}

/// Main process ka search ka natija (POST /world/search-result). False = koi intezar mein nahi.
pub fn search_result(payload: &Value) -> Result<bool, ConfigError> {
    let Some(object) = payload.as_object() else {
        return Err(ConfigError::new("bad_request", "JSON object chahiye"));
    };
    let id = run_id(object.get("run"))?;
    let current = RUNS.lock().get(&id).cloned();
    let Some(current) = current else {
        return Ok(false);
    };
    let call_id = py_or_empty(object.get("id"));
    let sender = current.state.lock().waiting.remove(&call_id);
    let Some(sender) = sender else {
        return Ok(false);
    };
    if sender.is_closed() {
        return Ok(false);
    }
    let raw = object.get("sources");
    let mut sources: Vec<Value> = Vec::new();
    if let Some(items) = raw.and_then(Value::as_array) {
        for item in items.iter().take(MAX_SOURCES_PER_SEARCH) {
            let Some(item) = item.as_object() else {
                continue;
            };
            let uri = clip(item.get("uri"), 2000);
            let title = clip(item.get("title"), 160)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            sources.push(json!({"uri": uri, "title": title}));
        }
    }
    let ok = object.get("ok") == Some(&Value::Bool(true));
    let text = clip(object.get("text"), MAX_SEARCH_TEXT_CHARS);
    let _ = sender.send(json!({"ok": ok, "text": text, "sources": sources}));
    Ok(true)
}

async fn stop_key(id: &str) -> bool {
    let current = RUNS.lock().get(id).cloned();
    let Some(current) = current else {
        return false;
    };
    {
        let mut state = current.state.lock();
        state.stopped = true;
    }
    current.stop.notify_waiters();
    let client = current.state.lock().client.clone();
    if let Some(client) = client {
        let _ = tokio::time::timeout(Duration::from_secs(3), client.interrupt()).await;
    }
    // Python task ko cancel karta hai; yahan drive khud `stopped` par nikalta hai taake
    // uska `finally` (done khabar, search ke intezar, client band) poora chale.
    true
}

/// Chalta brief roko (user ne Stop dabaya, app band, ya naya brief aa gaya).
pub async fn stop(id: &Value) -> Result<bool, ConfigError> {
    let id = run_id(Some(id))?;
    Ok(stop_key(&id).await)
}

pub fn status() -> Value {
    let runs = RUNS.lock();
    let items: Vec<Value> = runs
        .values()
        .map(|run| {
            let state = run.state.lock();
            json!({"run": run.id, "searches": state.searches, "reads": state.reads})
        })
        .collect();
    json!({"runs": items})
}

pub async fn close_all() {
    let runs: Vec<Arc<Run>> = RUNS.lock().values().cloned().collect();
    let tasks: Vec<JoinHandle<()>> = runs
        .iter()
        .filter_map(|run| run.state.lock().task.take())
        .collect();
    for run in &runs {
        stop_key(&run.id).await;
    }
    for task in tasks {
        let _ = task.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs.iter().map(|(key, value)| (key.to_string(), value.clone())).collect()
    }

    #[test]
    fn clip_keeps_head() {
        assert_eq!(clip(Some(&json!("abcdef")), 4), "abcd");
        assert_eq!(clip(None, 10), "");
    }

    #[test]
    fn run_id_validation() {
        assert_eq!(run_id(Some(&json!("abc-1"))).unwrap().as_str(), "abc-1");
        assert!(run_id(Some(&json!("bad id"))).is_err());
        assert!(run_id(None).is_err());
        assert!(run_id(Some(&json!("x".repeat(65)))).is_err());
    }

    #[test]
    fn memory_dir_must_be_absolute_existing() {
        assert_eq!(memory_dir(Some(&json!("relative"))), "");
        let temp = std::env::temp_dir();
        assert_eq!(
            memory_dir(Some(&json!(temp.to_string_lossy()))),
            temp.to_string_lossy().to_string()
        );
        let missing = temp.join("stonic-missing-dir-xyz");
        assert_eq!(memory_dir(Some(&json!(missing.to_string_lossy()))), "");
    }

    #[test]
    fn inside_resolves_real_paths() {
        let root = std::env::temp_dir().join("stonic-world-inside-test");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let file = root.join("sub").join("note.md");
        std::fs::write(&file, "x").unwrap();
        let root_text = root.to_string_lossy().into_owned();
        assert!(inside(Some(&json!(file.to_string_lossy())), &root_text));
        assert!(inside(Some(&json!(root_text.clone())), &root_text));
        assert!(!inside(Some(&json!(std::env::temp_dir().to_string_lossy())), &root_text));
        assert!(!inside(Some(&json!(file.to_string_lossy())), ""));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn review_search_limit() {
        let full = search_tool_full();
        let empty = Map::new();
        assert_eq!(review(&full, &empty, "", 0, 5, 0), (true, String::new()));
        assert_eq!(review(&full, &empty, "", 5, 5, 0), (false, SEARCH_LIMIT_TEXT.to_string()));
    }

    #[test]
    fn review_reads_only_inside_memory() {
        let root = std::env::temp_dir().join("stonic-world-review-test");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("note.md");
        std::fs::write(&file, "x").unwrap();
        let root_text = root.to_string_lossy().into_owned();
        let read = args(&[("file_path", json!(file.to_string_lossy()))]);
        assert_eq!(review("Read", &read, &root_text, 0, 5, 0), (true, String::new()));
        let outside = args(&[("file_path", json!(std::env::temp_dir().join("other.md").to_string_lossy()))]);
        assert_eq!(review("Read", &outside, &root_text, 0, 5, 0), (false, OUTSIDE_MEMORY.to_string()));
        assert_eq!(review("Read", &read, "", 0, 5, 0), (false, NO_OTHER_TOOLS.to_string()));
        assert_eq!(review("Read", &read, &root_text, 0, 5, MAX_READS), (false, READ_LIMIT_TEXT.to_string()));
        assert_eq!(review("PowerShell", &empty_args(), &root_text, 0, 5, 0), (false, NO_OTHER_TOOLS.to_string()));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn empty_args() -> Map<String, Value> {
        Map::new()
    }

    #[test]
    fn review_glob_pattern_not_escaping() {
        let root = std::env::temp_dir().join("stonic-world-glob-test");
        std::fs::create_dir_all(&root).unwrap();
        let root_text = root.to_string_lossy().into_owned();
        let good = args(&[("pattern", json!("**/*.md"))]);
        assert_eq!(review("Glob", &good, &root_text, 0, 5, 0), (true, String::new()));
        let escape = args(&[("pattern", json!("../secret/*"))]);
        assert_eq!(review("Glob", &escape, &root_text, 0, 5, 0), (false, OUTSIDE_MEMORY.to_string()));
        let _ = std::fs::remove_dir_all(&root);
    }
}
