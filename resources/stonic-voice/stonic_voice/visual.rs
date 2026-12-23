//! Visual Hub ka "drawer" — wohi Claude Agent SDK harness jo user ka dimagh chalata hai.
//!
//! 13 Nov 2026 (Usman): Visual Hub ka apna alag model nahi; jo dimagh user ne chuna
//! hai (Fonix Cloud, apni Claude / OpenRouter key, ya muft Gemini key) wohi Visual
//! Hub ka bhi dimagh hai — wohi raasta, wohi chabi, wohi hisaab (pipeline.agent_env).
//!
//!     app (lib/visual/harness.ts) ──POST /visual/run──> yahan ──> Claude Code (bina tools)
//!     Claude ke lafz ──stdout {"event": "visual", "kind": "delta"}──> app ──> HTML page (Visual Hub)
//!
//! Drawer kaam NAHI karta, sirf likhta hai:
//!   - `tools=[]` — Claude Code ka koi tool nahi (PowerShell, files, screen kuch nahi).
//!     Visual banate waqt PC par kabhi kuch nahi chalta, chahe brief mein kuch bhi likha ho.
//!   - `max_turns=1`, `setting_sources=[]`, notebook disk par nahi (`--no-session-persistence`).
//!   - Prompt (page ka designer) app bhejti hai — wahi us ki maalik hai
//!     (src/lib/visual/designer.ts). Engine sirf chalata hai.
//!
//! Har request naye, saaf dimagh par jati hai (pichli visual ki baat yaad nahi — "isay
//! badlo" ke liye app khud screen wala visual prompt mein bhejti hai). Claude Code ka
//! process uthne mein ~0.5–1.5 s lagte hain, is liye ek visual khatam hote hi agla dimagh
//! peeche se garam kar diya jata hai (`Spare`) — doosra visual foran shuru hota hai.
//!
//! Rust port of `visual.py`. Same public functions/constants/behavior.
//!
//! `claude_agent_sdk` ka koi Rust binding is crate mein nahi hai, is liye SDK ki
//! jagah [`VisualEngine`] / [`VisualClient`] traits hain (asal binding crate jode to
//! [`set_engine`] se lagta hai). Un ke baghair `warm` / `run` saaf `engine_missing`
//! lautta hai. `loguru` ki jagah `log`, aur `stonic_voice.pipeline.agent_env`
//! `crate::pipeline::agent_env` hai (soul.rs wali shakal).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::config::{
    agent_home, agent_thinking, openrouter_claude, work_settings, ConfigError, Settings,
};
use crate::host;

pub static KINDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| HashSet::from(["page"]));
// Hisaab mein ye kharcha "visual" ke naam (gateway ka `x-stonic-purpose`).
pub const PURPOSE: &str = "visual";
// System prompt Windows ki command line par jata hai (SDK `--system-prompt`): ~32k ki hadd se kaafi neeche.
pub const MAX_SYSTEM_CHARS: usize = 20_000;
// User ka paigham stdin se jata hai; "isay badlo" mein screen wala page (~90k) bhi hota hai.
pub const MAX_PROMPT_CHARS: usize = 160_000;
// Model ke jawab ki hadd (Claude Code ka apna switch). Bhara hua page ~6–10 hazaar tokens.
pub static MAX_OUTPUT_TOKENS: LazyLock<HashMap<&'static str, i64>> =
    LazyLock::new(|| HashMap::from([("page", 16_000)]));
// Poore kaam ki ghari (app ki apni ghari is se pehle bajti hai — ye sirf aakhri pehra hai).
pub const RUN_TIMEOUT_SECS: f64 = 200.0;
// Ek waqt mein itne visuals (naya aaye to sab se purana rukta hai).
pub const MAX_RUNS: usize = 2;
// Lafz itni der jama kar ke ek khabar mein (har token par ek stdout line nahi).
pub const DELTA_FLUSH_SECS: f64 = 0.05;
// Garam rakha hua agla dimagh itni der baad band (RAM wapas).
pub const SPARE_IDLE_SECS: u64 = 3 * 60;
const ID_CHARS: usize = 64;

// SDK ki ghalti → app ka chhota code (app usi se user ka paigham chunti hai).
const ASSISTANT_ERRORS: &[(&str, &str)] = &[
    ("authentication_failed", "auth"),
    ("billing_error", "no_credit"),
    ("rate_limit", "rate_limit"),
    ("server_error", "upstream"),
    ("invalid_request", "upstream"),
];
// Jawab ke matn mein gateway / provider ke alfaaz (pehle wale pehle).
// "blocked" = user ki apni hadd/plan khatam (reset ka intezar). Gemini ki muft din ki
// hadd bhi yahin: relay ka paigham "free daily limit" / "GenerateRequestsPerDay" kehta hai.
const BLOCKED_HINTS: &[&str] = &[
    "402", "usage limit", "stonic_rate_limit", "plan_limit", "daily_limit", "monthly_limit",
    "insufficient_balance", "plan_unavailable", "daily limit", "daily quota", "per day",
    "perday", "free daily", "generate requests per day",
];
const AUTH_HINTS: &[&str] = &[
    "401", "invalid x-api-key", "authentication", "api key not valid", "invalid_token",
    "permission_denied",
];
const NO_CREDIT_HINTS: &[&str] = &["credit balance", "billing"];
const RATE_LIMIT_HINTS: &[&str] =
    &["429", "rate_limit", "rate limit", "quota", "resource_exhausted"];
const TEXT_ERRORS: &[(&str, &[&str])] = &[
    ("blocked", BLOCKED_HINTS),
    ("auth", AUTH_HINTS),
    ("no_credit", NO_CREDIT_HINTS),
    ("rate_limit", RATE_LIMIT_HINTS),
];

// ── Chhote helpers ──────────────────────────────────────────────────────────

/// Python `str(value)`, sirf un shaklon ke liye jo app bhejti hai.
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

fn kinds_text() -> String {
    let mut kinds: Vec<&str> = KINDS.iter().copied().collect();
    kinds.sort_unstable();
    kinds.join(" | ")
}

/// Python `int(value or fallback)` for the SDK's numeric fields.
fn int_of(value: Option<&Value>, fallback: i64) -> i64 {
    let number = match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|number| number as i64)),
        Some(Value::String(text)) => text
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| text.trim().parse::<f64>().ok().map(|number| number as i64)),
        Some(Value::Bool(true)) => Some(1),
        Some(Value::Bool(false)) => Some(0),
        _ => None,
    };
    match number {
        Some(number) if number != 0 => number,
        _ => fallback,
    }
}

/// Ghalti ka chhota code: auth | no_credit | rate_limit | blocked | upstream.
pub fn classify(text: &str, assistant_error: &str) -> String {
    let lowered = text.to_lowercase();
    for (code, hints) in TEXT_ERRORS {
        if hints.iter().any(|hint| lowered.contains(hint)) {
            return (*code).to_string();
        }
    }
    if !assistant_error.is_empty() {
        return ASSISTANT_ERRORS
            .iter()
            .find(|(name, _)| *name == assistant_error)
            .map(|(_, code)| (*code).to_string())
            .unwrap_or_else(|| "upstream".to_string());
    }
    "upstream".to_string()
}

/// Drawer kyun nahi chal sakta (code) — `""` = chal sakta hai.
///
/// Wohi raaste jo Classic ke kaam ke hain (config.work_missing), magar "agent_off"
/// yahan rukawat nahi: drawer ke paas koi tool hai hi nahi, wo sirf likhta hai.
pub fn route_missing(settings: &Settings) -> String {
    if settings.is_cloud() {
        return if settings.cloud.brain_provider == "anthropic" {
            String::new()
        } else {
            "cloud_no_agent".to_string()
        };
    }
    let provider = settings.brain.provider.as_str();
    if !matches!(provider, "anthropic" | "openrouter" | "gemini")
        || (provider == "openrouter" && !openrouter_claude(&settings.brain.model))
    {
        return "brain_not_claude".to_string();
    }
    if settings.keys.for_brain(provider).is_empty() {
        format!("{provider}_key_missing")
    } else {
        String::new()
    }
}

/// Drawer ka khali folder (us ke paas file tools hain hi nahi — sirf Claude Code ka cwd).
pub fn visual_workspace() -> String {
    let path = std::path::Path::new(&agent_home()).join("visual");
    let _ = std::fs::create_dir_all(&path);
    path.to_string_lossy().into_owned()
}

/// Is request ka nishan: raasta badle (model, key, cloud) to garam dimagh kaam ka nahi.
pub type RouteKey = Vec<String>;

fn route_key(settings: &Settings, kind: &str, system: &str) -> RouteKey {
    let cloud = &settings.cloud;
    let digest = hex::encode(Sha256::digest(system.as_bytes()));
    vec![
        kind.to_string(),
        digest[..16].to_string(),
        settings.mode.clone(),
        settings.brain.provider.clone(),
        settings.brain.model.clone(),
        settings.keys.for_brain(&settings.brain.provider).to_string(),
        cloud.url.clone(),
        cloud.token.clone(),
        cloud.brain_model.clone(),
    ]
}

// ── Claude Agent SDK ki shakal ──────────────────────────────────────────────
//
// claude_agent_sdk ka Rust binding nahi hai. Ye types wohi cheezein hain jo
// visual.py SDK se leta hai: options, client, aur message ki shakal.

/// Tool permission ka faisla (SDK `PermissionResultAllow` / `PermissionResultDeny`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Permission {
    Allow,
    Deny(String),
}

/// Tool gate. Python ka `_deny_tools` async hai; ye crate SDK ka sync gate use
/// karti hai (soul.rs wohi shakal).
pub type CanUseTool = Arc<dyn Fn(&str, &Map<String, Value>, &Value) -> Permission + Send + Sync>;

/// StreamEvent: SDK ka raw event (`content_block_delta`, `message_delta`, …).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamEvent {
    pub event: Map<String, Value>,
}

/// AssistantMessage ka ek block (drawer sirf text likhta hai).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContentBlock {
    pub text: String,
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
    pub usage: Option<Map<String, Value>>,
}

/// SDK ke message jo `receive_response` deta hai.
#[derive(Debug, Clone, PartialEq)]
pub enum VisualMessage {
    Stream(StreamEvent),
    Assistant(AssistantMessage),
    Result(ResultMessage),
    Other,
}

/// ClaudeSDKClient ki shakal. Asal SDK binding ise laagu karta hai.
#[async_trait::async_trait]
pub trait VisualClient: Send + Sync {
    async fn connect(&self) -> Result<(), String>;
    async fn query(&self, prompt: &str) -> Result<(), String>;
    async fn receive_response(&self) -> Option<VisualMessage>;
    async fn interrupt(&self) -> Result<(), String>;
    async fn disconnect(&self) -> Result<(), String>;
}

/// ClaudeAgentOptions ke kwargs, ek struct mein (sirf jo visual.rs bhejta hai).
#[derive(Clone, Default)]
pub struct Options {
    pub model: String,
    pub system_prompt: Value,
    pub tools: Vec<String>,
    pub setting_sources: Vec<String>,
    pub include_partial_messages: bool,
    pub max_turns: i64,
    pub cwd: String,
    pub effort: String,
    pub env: HashMap<String, String>,
    pub extra_args: Map<String, Value>,
    pub can_use_tool: Option<CanUseTool>,
    pub stderr: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    pub thinking: Option<Value>,
}

/// Options se client banane wala. Asal SDK binding ise laagu karta hai.
pub trait VisualEngine: Send + Sync {
    fn client(&self, options: Options) -> Arc<dyn VisualClient>;
}

static ENGINE: Mutex<Option<Arc<dyn VisualEngine>>> = Mutex::new(None);

/// SDK binding crate jode to yahan lagao.
pub fn set_engine(engine: Option<Arc<dyn VisualEngine>>) {
    *ENGINE.lock() = engine;
}

fn engine() -> Option<Arc<dyn VisualEngine>> {
    ENGINE.lock().clone()
}

/// Drawer ke paas koi tool nahi; phir bhi koi call aaye to rad (pehra fail-closed).
pub fn deny_tools(name: &str, _args: &Map<String, Value>, _context: &Value) -> Permission {
    log::warn!("Visual: drawer ne tool maanga ({name}) — rad");
    Permission::Deny(
        "The Visual Hub drawer has no tools. Write the visual as text only.".to_string(),
    )
}

/// Claude Code ke options: user ka dimagh, koi tool nahi, ek hi baari, sirf likhna.
pub fn options_for(settings: &Settings, kind: &str, system: &str) -> Options {
    let model = settings.brain.model.clone();
    let mut env = crate::pipeline::agent_env(settings, &agent_home(), PURPOSE);
    // Lambe jawab ki hadd (Claude Code ka official switch) — kharcha qaboo mein.
    env.insert(
        "CLAUDE_CODE_MAX_OUTPUT_TOKENS".to_string(),
        MAX_OUTPUT_TOKENS.get(kind).copied().unwrap_or(16_000).to_string(),
    );
    let mut extra_args = Map::new();
    extra_args.insert("no-session-persistence".to_string(), Value::Null);
    let stderr: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|line: &str| {
        let text: String = line.trim_end().chars().take(400).collect();
        log::debug!("claude[visual]: {text}");
    });
    let can_use_tool: CanUseTool = Arc::new(|name, args, context| {
        deny_tools(name, args, context)
    });
    let thinking = agent_thinking(&model, "low");
    Options {
        model,
        system_prompt: json!({"type": "custom", "prompt": system, "snapshot": false}),
        tools: Vec::new(),
        setting_sources: Vec::new(),
        include_partial_messages: true,
        max_turns: 1,
        cwd: visual_workspace(),
        effort: "low".to_string(),
        env,
        extra_args,
        can_use_tool: Some(can_use_tool),
        stderr: Some(stderr),
        thinking,
    }
}

async fn connect(
    settings: &Settings,
    kind: &str,
    system: &str,
) -> Result<Arc<dyn VisualClient>, String> {
    let engine = engine().ok_or_else(|| "engine_missing".to_string())?;
    let client = engine.client(options_for(settings, kind, system));
    client.connect().await?;
    Ok(client)
}

async fn disconnect(client: Option<Arc<dyn VisualClient>>) {
    let Some(client) = client else {
        return;
    };
    match tokio::time::timeout(Duration::from_secs(5), client.disconnect()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log::debug!("Visual: drawer band karte hue: {error}"),
        Err(_) => log::debug!("Visual: drawer band karte hue waqt guzar gaya"),
    }
}

// ── Garam rakha hua agla dimagh ─────────────────────────────────────────────

struct Spare {
    key: RouteKey,
    task: tokio::task::JoinHandle<Result<Arc<dyn VisualClient>, String>>,
    made: Instant,
}

static SPARE: LazyLock<Mutex<Option<Spare>>> = LazyLock::new(|| Mutex::new(None));
static SPARE_TIMER: LazyLock<Mutex<Option<tokio::task::JoinHandle<()>>>> =
    LazyLock::new(|| Mutex::new(None));

async fn drop_spare() {
    let spare = SPARE.lock().take();
    let Some(spare) = spare else {
        return;
    };
    if !spare.task.is_finished() {
        spare.task.abort();
    }
    if let Ok(Ok(client)) = spare.task.await {
        disconnect(Some(client)).await;
    }
}

/// Isi raaste ka garam dimagh ho to wohi, warna naya. `(client, garam tha?)`.
async fn take_client(
    settings: &Settings,
    kind: &str,
    system: &str,
) -> Result<(Arc<dyn VisualClient>, bool), String> {
    let key = route_key(settings, kind, system);
    let spare = SPARE.lock().take();
    if let Some(spare) = spare {
        if spare.key == key {
            match spare.task.await {
                Ok(Ok(client)) => return Ok((client, true)),
                Ok(Err(error)) => {
                    log::debug!("Visual: garam dimagh kaam ka nahi ({error}) — naya");
                }
                Err(error) => {
                    log::debug!("Visual: garam dimagh kaam ka nahi ({error}) — naya");
                }
            }
        } else {
            if !spare.task.is_finished() {
                spare.task.abort();
            }
            if let Ok(Ok(client)) = spare.task.await {
                disconnect(Some(client)).await;
            }
        }
    }
    Ok((connect(settings, kind, system).await?, false))
}

/// Agla visual foran shuru ho: isi raaste par ek dimagh peeche se utha kar rakho.
fn warm_next(settings: &Settings, kind: &str, system: &str) {
    if SPARE.lock().is_some() {
        return;
    }
    let settings = settings.clone();
    let kind = kind.to_string();
    let system = system.to_string();
    let key = route_key(&settings, &kind, &system);
    let task = tokio::spawn(async move { connect(&settings, &kind, &system).await });
    *SPARE.lock() = Some(Spare {
        key,
        task,
        made: Instant::now(),
    });
    let mut timer = SPARE_TIMER.lock();
    let stale = match timer.as_ref() {
        None => true,
        Some(handle) => handle.is_finished(),
    };
    if stale {
        *timer = Some(tokio::spawn(spare_idle()));
    }
}

async fn spare_idle() {
    loop {
        if SPARE.lock().is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        let expired = SPARE
            .lock()
            .as_ref()
            .is_some_and(|spare| spare.made.elapsed().as_secs_f64() >= SPARE_IDLE_SECS as f64);
        if expired {
            log::info!(
                "Visual: {} minute koi visual nahi — garam dimagh band",
                SPARE_IDLE_SECS / 60
            );
            drop_spare().await;
        }
    }
}

// ── Ek visual ──────────────────────────────────────────────────────────────

struct Run {
    id: String,
    kind: String,
    started: Instant,
    client: tokio::sync::Mutex<Option<Arc<dyn VisualClient>>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    stopped: AtomicBool,
}

impl Run {
    fn new(id: String, kind: String) -> Self {
        Self {
            id,
            kind,
            started: Instant::now(),
            client: tokio::sync::Mutex::new(None),
            task: Mutex::new(None),
            stopped: AtomicBool::new(false),
        }
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

static RUNS: LazyLock<Mutex<HashMap<String, Arc<Run>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn emit(run: &Run, kind: &str, fields: Value) {
    let mut message = Map::new();
    message.insert("run".to_string(), json!(run.id));
    message.insert("kind".to_string(), json!(kind));
    if let Value::Object(extra) = fields {
        for (key, value) in extra {
            message.insert(key, value);
        }
    }
    host::emit("visual", Value::Object(message));
}

fn flush(run: &Run, pending: &mut Vec<String>, last_flush: &mut Instant) {
    if !pending.is_empty() {
        emit(run, "delta", json!({"text": pending.join("")}));
        pending.clear();
    }
    *last_flush = Instant::now();
}

#[derive(Debug, Clone)]
struct Request {
    kind: String,
    system: String,
    settings: Settings,
}

/// App ki request ka kind / system / settings, jaanch ke saath. Wapsi settings drawer ke liye taiyar.
fn request(payload: &Value) -> Result<Request, ConfigError> {
    let Some(payload) = payload.as_object() else {
        return Err(ConfigError::new("bad_request", "JSON object chahiye"));
    };
    let kind = or_empty(payload.get("kind"));
    if !KINDS.contains(kind.as_str()) {
        return Err(ConfigError::new(
            "bad_request",
            format!("kind: {}", kinds_text()),
        ));
    }
    let system = or_empty(payload.get("system")).trim().to_string();
    if system.is_empty() || char_len(&system) > MAX_SYSTEM_CHARS {
        return Err(ConfigError::new(
            "bad_request",
            format!("system: 1–{MAX_SYSTEM_CHARS} huroof"),
        ));
    }
    let mut settings = work_settings(payload.get("config").unwrap_or(&Value::Null))?;
    // Likhai tez: soch kam se kam (effort "low"; Gemini pul ko bhi "low").
    settings.brain.thinking = "low".to_string();
    if settings.is_cloud() {
        settings.cloud.purpose = PURPOSE.to_string();
    }
    Ok(Request {
        kind,
        system,
        settings,
    })
}

/// Voice judi (POST /visual/warm): pehla visual bhi foran shuru ho — dimagh peeche se garam.
///
/// Claude Code ka process uthne mein ~2–3 s lagte hain (naapa, 13 Nov 2026); garam
/// dimagh par pehla lafz ~0.1 s. Koi visual na aaye to `SPARE_IDLE_SECS` baad band.
pub async fn warm(payload: &Value) -> Result<Value, ConfigError> {
    let request = request(payload)?;
    let missing = route_missing(&request.settings);
    if !missing.is_empty() {
        return Ok(json!({"ok": false, "code": missing}));
    }
    if engine().is_none() {
        return Ok(json!({"ok": false, "code": "engine_missing"}));
    }
    warm_next(&request.settings, &request.kind, &request.system);
    Ok(json!({"ok": true}))
}

/// App ka visual (POST /visual/run): {run, kind, system, prompt, config}. Foran lautta hai.
pub async fn run(payload: &Value) -> Result<Value, ConfigError> {
    if !payload.is_object() {
        return Err(ConfigError::new("bad_request", "JSON object chahiye"));
    }
    let run_id = run_id(payload.get("run"))?;
    let request = request(payload)?;
    let prompt = or_empty(payload.get("prompt")).trim().to_string();
    if prompt.is_empty() {
        return Err(ConfigError::new("bad_request", "prompt chahiye"));
    }
    let prompt = clip(&prompt, MAX_PROMPT_CHARS);
    // Dimagh ka raasta wohi jo Classic ke kaam ka hai (Claude, ya muft Gemini key ka pul).
    let missing = route_missing(&request.settings);
    if !missing.is_empty() {
        return Ok(json!({"ok": false, "code": missing}));
    }
    if RUNS.lock().contains_key(&run_id) {
        return Ok(json!({"ok": false, "code": "duplicate"}));
    }
    while RUNS.lock().len() >= MAX_RUNS {
        let oldest = {
            let runs = RUNS.lock();
            runs.values()
                .min_by_key(|item| item.started)
                .map(|item| item.id.clone())
        };
        let Some(oldest) = oldest else {
            break;
        };
        log::info!("Visual[{oldest}]: naya visual aaya — purana roka");
        let _ = stop_id(&oldest).await;
        // Abort khatam hone ka intezar na karo: jagah foran khali.
        RUNS.lock().remove(&oldest);
    }
    if engine().is_none() {
        return Ok(json!({"ok": false, "code": "engine_missing"}));
    }
    let current = Arc::new(Run::new(run_id.clone(), request.kind.clone()));
    RUNS.lock().insert(run_id.clone(), current.clone());
    let task = tokio::spawn(drive(
        current.clone(),
        request.settings,
        request.system,
        prompt,
    ));
    *current.task.lock() = Some(task);
    Ok(json!({"ok": true, "run": run_id}))
}

enum Stop {
    Cancelled,
    Timeout,
    Failed(String),
}

/// Aakhri khabar: jo bhi ho, ek hi dafa `done` jati hai (task abort ho to Drop se bhi).
struct Finisher {
    run: Arc<Run>,
    settings: Settings,
    system: String,
    kind: String,
    status: String,
    error: String,
    detail: String,
    stop_reason: String,
    output_tokens: i64,
    first_at: Option<Instant>,
    warm: bool,
    client: Option<Arc<dyn VisualClient>>,
    finished: bool,
}

impl Finisher {
    fn new(run: Arc<Run>, settings: Settings, system: String) -> Self {
        let kind = run.kind.clone();
        Self {
            kind,
            run,
            settings,
            system,
            status: "done".to_string(),
            error: String::new(),
            detail: String::new(),
            stop_reason: String::new(),
            output_tokens: 0,
            first_at: None,
            warm: false,
            client: None,
            finished: false,
        }
    }

    fn ms(&self) -> i64 {
        self.run.started.elapsed().as_millis() as i64
    }

    fn first_ms(&self) -> i64 {
        self.first_at
            .map(|at| at.saturating_duration_since(self.run.started).as_millis() as i64)
            .unwrap_or(0)
    }

    fn report(&self) {
        emit(
            &self.run,
            "done",
            json!({
                "status": self.status,
                "error": self.error,
                "detail": self.detail,
                "truncated": self.stop_reason == "max_tokens",
                "output_tokens": self.output_tokens,
                "ms": self.ms(),
                "first_ms": self.first_ms(),
                "warm": self.warm,
            }),
        );
        log::info!(
            "Visual[{}]: {} {}{} — {} ms, pehla lafz {} ms, {} tokens{}",
            self.run.id,
            self.kind,
            self.status,
            if self.error.is_empty() {
                String::new()
            } else {
                format!(" ({})", self.error)
            },
            self.ms(),
            self.first_ms(),
            self.output_tokens,
            if self.warm { ", garam dimagh" } else { "" }
        );
    }

    async fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        RUNS.lock().remove(&self.run.id);
        self.report();
        if let Some(client) = self.client.take() {
            disconnect(Some(client)).await;
        }
        if self.status == "done" {
            warm_next(&self.settings, &self.kind, &self.system);
        }
    }
}

impl Drop for Finisher {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        // Task abort hua: Python ka CancelledError bhi status "stopped" karta hai.
        if self.status == "done" && self.run.stopped() {
            self.status = "stopped".to_string();
        }
        RUNS.lock().remove(&self.run.id);
        self.report();
        if let Some(client) = self.client.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(5), client.disconnect()).await;
                });
            }
        }
    }
}

async fn drive(current: Arc<Run>, settings: Settings, system: String, prompt: String) {
    let mut finisher = Finisher::new(current, settings, system);
    match drive_inner(&mut finisher, prompt).await {
        Ok(()) => {}
        Err(Stop::Cancelled) => finisher.status = "stopped".to_string(),
        Err(Stop::Timeout) => {
            finisher.status = "failed".to_string();
            finisher.error = "timeout".to_string();
        }
        Err(Stop::Failed(text)) => {
            let known = finisher.client.is_some();
            finisher.status = "failed".to_string();
            finisher.error = if known {
                classify(&text, "")
            } else {
                "engine_failed".to_string()
            };
            finisher.detail = clip(&text, 300);
            log::error!("Visual[{}]: {text}", finisher.run.id);
        }
    }
    finisher.finish().await;
}

async fn drive_inner(finisher: &mut Finisher, prompt: String) -> Result<(), Stop> {
    let run = finisher.run.clone();
    let (client, warm) = take_client(&finisher.settings, &finisher.kind, &finisher.system)
        .await
        .map_err(Stop::Failed)?;
    finisher.warm = warm;
    finisher.client = Some(client.clone());
    *run.client.lock().await = Some(client.clone());
    if run.stopped() {
        return Err(Stop::Cancelled);
    }
    emit(&run, "started", json!({"warm": finisher.warm}));
    client.query(&prompt).await.map_err(Stop::Failed)?;

    let mut saw_delta = false;
    let mut pending: Vec<String> = Vec::new();
    let mut last_flush = Instant::now();
    let mut chars: usize = 0;

    let receive = async {
        while let Some(message) = client.receive_response().await {
            if run.stopped() {
                return Err(Stop::Cancelled);
            }
            match message {
                VisualMessage::Stream(stream) => {
                    let event = &stream.event;
                    match event.get("type").and_then(Value::as_str) {
                        Some("content_block_delta") => {
                            let delta = event.get("delta").and_then(Value::as_object);
                            let text = delta
                                .filter(|delta| {
                                    delta.get("type").and_then(Value::as_str)
                                        == Some("text_delta")
                                })
                                .and_then(|delta| delta.get("text"))
                                .and_then(Value::as_str)
                                .filter(|text| !text.is_empty());
                            if let Some(text) = text {
                                if finisher.first_at.is_none() {
                                    finisher.first_at = Some(Instant::now());
                                }
                                saw_delta = true;
                                chars += text.chars().count();
                                pending.push(text.to_string());
                                if last_flush.elapsed().as_secs_f64() >= DELTA_FLUSH_SECS {
                                    flush(&run, &mut pending, &mut last_flush);
                                }
                            }
                        }
                        Some("message_delta") => {
                            if let Some(reason) = event
                                .get("delta")
                                .and_then(Value::as_object)
                                .and_then(|delta| delta.get("stop_reason"))
                            {
                                let reason = or_empty(Some(reason));
                                if !reason.is_empty() {
                                    finisher.stop_reason = reason;
                                }
                            }
                            let tokens = int_of(
                                event
                                    .get("usage")
                                    .and_then(Value::as_object)
                                    .and_then(|usage| usage.get("output_tokens")),
                                finisher.output_tokens,
                            );
                            finisher.output_tokens = tokens;
                        }
                        _ => {}
                    }
                }
                VisualMessage::Assistant(message) => {
                    let text: String =
                        message.content.iter().map(|block| block.text.as_str()).collect();
                    match message.error.as_deref().filter(|error| !error.is_empty()) {
                        Some(error) => {
                            finisher.status = "failed".to_string();
                            finisher.error = classify(&text, error);
                            finisher.detail = clip(&text, 300);
                        }
                        None => {
                            if !text.is_empty() && !saw_delta {
                                // Stream ke tukre na aaye (kisi raaste par): poora jawab ek saath.
                                chars += text.chars().count();
                                pending.push(text);
                                flush(&run, &mut pending, &mut last_flush);
                            }
                        }
                    }
                }
                VisualMessage::Result(message) => {
                    if message.is_error && finisher.status != "failed" {
                        let reason = message
                            .errors
                            .as_ref()
                            .map(|errors| errors.join("; "))
                            .filter(|text| !text.is_empty())
                            .or_else(|| message.result.clone().filter(|text| !text.is_empty()))
                            .unwrap_or_default();
                        finisher.status = "failed".to_string();
                        finisher.error = classify(&reason, "");
                        finisher.detail = clip(&reason, 300);
                    }
                    let tokens = int_of(
                        message
                            .usage
                            .as_ref()
                            .and_then(|usage| usage.get("output_tokens")),
                        finisher.output_tokens,
                    );
                    finisher.output_tokens = tokens;
                }
                VisualMessage::Other => {}
            }
        }
        Ok(())
    };

    match tokio::time::timeout(Duration::from_secs_f64(RUN_TIMEOUT_SECS), receive).await {
        Err(_) => {
            flush(&run, &mut pending, &mut last_flush);
            return Err(Stop::Timeout);
        }
        Ok(result) => result?,
    }
    flush(&run, &mut pending, &mut last_flush);
    if finisher.status == "done" && chars == 0 {
        finisher.status = "failed".to_string();
        finisher.error = "empty".to_string();
    }
    Ok(())
}

/// Chalta visual roko (user ne Stop dabaya, ya naya visual aa gaya).
pub async fn stop(run_id: &Value) -> Result<bool, ConfigError> {
    let id = run_id(Some(run_id))?;
    Ok(stop_id(&id).await)
}

async fn stop_id(id: &str) -> bool {
    let Some(current) = RUNS.lock().get(id).cloned() else {
        return false;
    };
    current.stopped.store(true, Ordering::SeqCst);
    let client = current.client.lock().await.clone();
    if let Some(client) = client {
        match tokio::time::timeout(Duration::from_secs(3), client.interrupt()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log::debug!("Visual interrupt: {error}"),
            Err(_) => log::debug!("Visual interrupt: waqt guzar gaya"),
        }
    }
    if let Some(task) = current.task.lock().as_ref() {
        if !task.is_finished() {
            task.abort();
        }
    }
    true
}

pub fn status() -> Value {
    let runs = RUNS.lock();
    let mut items: Vec<&Arc<Run>> = runs.values().collect();
    // Python dict insertion order = shuru hone ka order.
    items.sort_by_key(|item| item.started);
    let list: Vec<Value> = items
        .into_iter()
        .map(|item| json!({"run": item.id, "kind": item.kind}))
        .collect();
    let warm = SPARE.lock().is_some();
    json!({"runs": list, "warm": warm})
}

pub async fn close_all() {
    let ids: Vec<String> = RUNS.lock().keys().cloned().collect();
    for id in ids {
        let _ = stop_id(&id).await;
    }
    let tasks: Vec<tokio::task::JoinHandle<()>> = RUNS
        .lock()
        .values()
        .filter_map(|run| run.task.lock().take())
        .collect();
    futures::future::join_all(tasks).await;
    drop_spare().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_counts_characters() {
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcd", 3), "abc");
        assert_eq!(clip("urdu", 0), "");
        assert_eq!(clip("زبان", 2), "زب");
    }

    #[test]
    fn run_ids_are_short_and_plain() {
        assert_eq!(run_id(Some(&json!("abc-1_2"))).unwrap(), "abc-1_2");
        assert_eq!(run_id(Some(&json!("  abc  "))).unwrap(), "abc");
        assert!(run_id(Some(&json!(""))).is_err());
        assert!(run_id(None).is_err());
        assert!(run_id(Some(&json!("a b"))).is_err());
        assert!(run_id(Some(&json!("abc.def"))).is_err());
        assert!(run_id(Some(&json!("x".repeat(ID_CHARS + 1)))).is_err());
    }

    #[test]
    fn classify_reads_the_text_first() {
        assert_eq!(classify("HTTP 402 usage limit", ""), "blocked");
        assert_eq!(classify("requests per day", ""), "blocked");
        assert_eq!(classify("401 invalid x-api-key", ""), "auth");
        assert_eq!(classify("credit balance low", ""), "no_credit");
        assert_eq!(classify("429 rate limit", ""), "rate_limit");
        assert_eq!(classify("something else", ""), "upstream");
        // Matn pehle: assistant ka code baad mein.
        assert_eq!(classify("quota", "authentication_failed"), "rate_limit");
    }

    #[test]
    fn classify_falls_back_to_the_assistant_error() {
        assert_eq!(classify("", "authentication_failed"), "auth");
        assert_eq!(classify("", "billing_error"), "no_credit");
        assert_eq!(classify("", "rate_limit"), "rate_limit");
        assert_eq!(classify("", "server_error"), "upstream");
        assert_eq!(classify("", "nonsense"), "upstream");
    }

    #[test]
    fn route_missing_follows_the_brain() {
        let mut settings = Settings::default();
        settings.brain.provider = "anthropic".to_string();
        assert_eq!(route_missing(&settings), "anthropic_key_missing");

        settings.keys.anthropic = "key".to_string();
        assert_eq!(route_missing(&settings), "");

        settings.brain.provider = "openrouter".to_string();
        settings.brain.model = "meta/llama".to_string();
        assert_eq!(route_missing(&settings), "brain_not_claude");

        settings.brain.model = "anthropic/claude-haiku".to_string();
        assert_eq!(route_missing(&settings), "openrouter_key_missing");
        settings.keys.openrouter = "key".to_string();
        assert_eq!(route_missing(&settings), "");

        settings.brain.provider = "groq".to_string();
        assert_eq!(route_missing(&settings), "brain_not_claude");
    }

    #[test]
    fn route_missing_cloud_needs_anthropic() {
        let mut settings = Settings::default();
        settings.mode = "cloud".to_string();
        settings.cloud.brain_provider = "anthropic".to_string();
        assert_eq!(route_missing(&settings), "");
        settings.cloud.brain_provider = "openai".to_string();
        assert_eq!(route_missing(&settings), "cloud_no_agent");
    }

    #[test]
    fn route_key_covers_every_route_field() {
        let mut settings = Settings::default();
        let first = route_key(&settings, "page", "system");
        assert_eq!(first, route_key(&settings, "page", "system"));
        assert_eq!(first.len(), 9);
        assert_ne!(first, route_key(&settings, "page", "other system"));
        settings.brain.model = "other".to_string();
        assert_ne!(first, route_key(&settings, "page", "system"));
        settings.keys.anthropic = "key".to_string();
        assert_ne!(
            route_key(&settings, "page", "system"),
            route_key(&Settings::default(), "page", "system")
        );
    }

    #[test]
    fn request_checks_kind_and_system() {
        let error = request(&json!({"kind": "nope", "system": "x"})).unwrap_err();
        assert_eq!(error.code, "bad_request");
        assert!(error.message.contains("page"));

        let long = "x".repeat(MAX_SYSTEM_CHARS + 1);
        let error = request(&json!({"kind": "page", "system": long})).unwrap_err();
        assert_eq!(error.code, "bad_request");

        let error = request(&json!({"kind": "page", "system": "   "})).unwrap_err();
        assert_eq!(error.code, "bad_request");
    }

    #[test]
    fn deny_tools_refuses() {
        match deny_tools("Bash", &Map::new(), &Value::Null) {
            Permission::Deny(message) => assert!(message.contains("no tools")),
            Permission::Allow => panic!("drawer must never allow a tool"),
        }
    }

    #[test]
    fn output_limits_are_per_kind() {
        assert_eq!(MAX_OUTPUT_TOKENS.get("page"), Some(&16_000));
        assert_eq!(MAX_OUTPUT_TOKENS.get("other"), None);
        assert_eq!(kinds_text(), "page");
    }

    #[test]
    fn token_counts_keep_the_old_value_when_empty() {
        assert_eq!(int_of(Some(&json!(12)), 5), 12);
        assert_eq!(int_of(Some(&json!(0)), 5), 5);
        assert_eq!(int_of(Some(&json!("7")), 5), 7);
        assert_eq!(int_of(Some(&json!(null)), 5), 5);
        assert_eq!(int_of(None, 5), 5);
    }
}
