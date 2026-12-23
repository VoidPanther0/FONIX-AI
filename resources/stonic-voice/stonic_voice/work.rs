//! Classic voice ka kaam — usi Claude Agent SDK dimagh par jo New chalata hai (agent.rs).
//!
//! Classic mein baat Gemini Live karta hai (app ke andar: awaaz sunna, sochna,
//! bolna). PC ka har kaam — command, files, screen — wo `agent_task` tool se yahan
//! bhejta hai. Yahan ek "desk" hai: ek `AgentBrain` (`voice=False`) — wohi Claude
//! Code harness, wohi pehra (safety.rs), wohi screen ke haath (screen.rs) — jo kaam
//! karta hai aur aakhir mein chhoti si report likhta hai. Report app ke zariye
//! Gemini Live tak jati hai, aur wo user ko apne lafzon mein sunata hai.
//!
//!     Gemini Live ──agent_task──> app ──POST /work/task──> Desk ──> AgentBrain (Claude Code)
//!     AgentBrain ki khabrein ──stdout {"event": "work", …}──> app ──> Gemini Live ko report
//!
//! Loop, tools, context, compaction, peeche ke command (`run_in_background`) — sab
//! Claude Code ke apne. Yahan sirf jor hai: kaam ka shuru, beech ke qadam (screen par
//! dikhane ke liye), aur khatam hone par report.
//!
//! Ek desk = Classic ki ek baat-cheet ka "haath": agla kaam usi dimagh ko jata hai
//! (pichla kaam yaad rehta hai — "ab isay rename bhi kar do"). Kaam chal raha ho aur
//! naya hukm aaye to wo usi kaam mein jata hai (Claude Code ki apni qatar: agle qadam
//! par model dekhta hai). Itni der koi kaam na ho to dimagh band (RAM wapas); agla
//! kaam naye dimagh par.
//!
//! Teen pehre (6 Nov 2026 — Gemini ne "karo" sun kar wohi kaam baar baar bheja):
//!   - Chalte kaam mein wohi hukm dobara, ya sirf "karo / jari rakho": dimagh tak nahi
//!     jata (`duplicate`). Warna Claude wohi kaam do teen dafa karta (email, delete).
//!   - Roko jab dimagh abhi uth hi raha ho: kaam shuru hi nahi hota ("stopped").
//!   - Roka hua kaam band ho raha ho aur naya hukm aaye: us ke band hone ke baad naya
//!     kaam (roke hue kaam mein ghul kar "background job" nahi banta).
//!
//! Rust port of `work.py`.
//!
//! `claude_agent_sdk.AgentBrain` aur `pipeline` ka jor [`WorkBrain`] aur
//! [`BrainFactory`] se hota hai: SDK Cargo.toml mein nahi, is liye asli binding
//! crate assemble hone par [`set_brain_factory`] se lagti hai.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Map, Value};
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::config::{work_missing, work_settings, ConfigError, Settings};
use crate::host;

// Khali desk ka dimagh (Claude Code ka process) itni der baad band.
pub const IDLE_CLOSE_SECS: u64 = 15 * 60;
// Report / qadam ki lambai (app tak jane wali khabar).
pub const MAX_REPORT_CHARS: usize = 6000;
pub const MAX_TASK_CHARS: usize = 8000;
pub const MAX_LABEL_CHARS: usize = 160;
// Desk ka naam (app deti hai).
const DESK_CHARS: usize = 64;
// Roka hua kaam itni der mein band na ho to dimagh hi naya (naya hukm atka na rahe).
pub const STOP_SETTLE_SECS: f64 = 10.0;
// Kaam ke aakhri qadam ke baad joda gaya hukm: Claude Code us par alag jawab shuru
// kare (itni der ke andar) to wo usi hukm ka jawab hai, "peeche ka command" nahi.
pub const FOLLOWUP_SECS: f64 = 30.0;
pub const STOPPED_BEFORE_START: &str = "Stopped before it started — nothing was done on the PC.";
// User ne kaam roka: itni der wohi kaam dobara aaye (Gemini ka dohrana) to nahi chalta.
pub const RESTART_GUARD_SECS: f64 = 30.0;
pub const WORK_INTENTS: [&str; 3] = ["task", "update", "resume"];

/// `time.monotonic()` ka Rust roop (second, float).
fn monotonic() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

/// Python `str(value or "")`.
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

fn clip(text: &str, limit: usize) -> String {
    let text = text.trim();
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    let head: String = text.chars().take(limit.saturating_sub(1)).collect();
    format!("{}…", head.trim_end())
}

fn clip_value(value: Option<&Value>, limit: usize) -> String {
    clip(&py_or_empty(value), limit)
}

// ── Dohraya hukm ─────────────────────────────────────────────────────────────
//
// Chalte kaam mein naya hukm tab hi dimagh tak jata hai jab us mein kuch naya ho.
// Pehra jaan boojh kar ehtiyat wala hai: shak ho to hukm jata hai (zyada se zyada
// Claude ek baat dobara parhta hai), kyunke asli tabdeeli ka gum hona us se bura hai.

static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-z0-9']+").expect("valid word regex"));

// Sirf "karo / jari rakho / jaldi" — kaam ke baare mein koi nayi baat nahi.
fn nudge_words() -> &'static [&'static str] {
    &[
        "continue", "continuing", "keep", "keeping", "going", "go", "ahead", "carry", "on",
        "proceed", "resume", "finish", "finishing", "complete", "please", "pls", "now", "just",
        "quickly", "fast", "faster", "hurry", "up", "still", "again", "same", "task", "work",
        "job", "it", "this", "that", "the", "a", "an", "and", "to", "with", "in", "of", "for",
        "do", "doing", "make", "sure", "ok", "okay", "yes", "yeah", "sure",
    ]
}

// "Jari rakho" wala jumla — sirf in mein "purane lafz hi dobara" ko dohraya maana jata hai.
fn continue_words() -> &'static [&'static str] {
    &["continue", "continuing", "keep", "carry", "proceed", "resume", "finish", "go"]
}

// Inkaar / qaid / badal: hamesha nayi baat ("not that one", "only", "instead").
fn change_words() -> &'static [&'static str] {
    &[
        "no", "not", "don't", "dont", "never", "instead", "only", "except", "without", "but",
        "rather", "actually", "other", "another", "different", "stop", "cancel", "undo",
    ]
}

fn words(text: &str) -> Vec<String> {
    WORD.find_iter(&text.to_lowercase())
        .map(|m| m.as_str().to_string())
        .collect()
}

fn stem(word: &str) -> String {
    for suffix in ["ing", "ed", "s"] {
        if word.len() > suffix.len() + 2 && word.ends_with(suffix) {
            return word[..word.len() - suffix.len()].to_string();
        }
    }
    word.to_string()
}

/// Chalte kaam ke liye is hukm mein kuch naya nahi: wohi hukm dobara, ya sirf "karo / jari rakho".
pub fn adds_nothing(text: &str, said: &[String]) -> bool {
    let current = words(text);
    if current.is_empty() {
        return true;
    }
    if said.iter().any(|earlier| current == words(earlier)) {
        return true;
    }
    if current.iter().any(|word| change_words().contains(&word.as_str())) {
        return false;
    }
    let nudge = nudge_words();
    let content: std::collections::HashSet<String> = current
        .iter()
        .filter(|word| !nudge.contains(&word.as_str()))
        .map(|word| stem(word))
        .collect();
    if content.is_empty() {
        return true;
    }
    if !current
        .iter()
        .any(|word| continue_words().contains(&word.as_str()))
    {
        // "Jari rakho" nahi kaha: purane lafz bhi hon to shayad tabdeeli hai — dimagh faisla kare.
        return false;
    }
    let known: std::collections::HashSet<String> = said
        .iter()
        .flat_map(|earlier| words(earlier))
        .map(|word| stem(&word))
        .collect();
    content.is_subset(&known)
}

/// Raasta / chabi / model badle to purana dimagh is kaam ke liye nahi (naya uthta hai).
fn route_key(settings: &Settings) -> Vec<String> {
    let cloud = &settings.cloud;
    vec![
        settings.mode.clone(),
        settings.brain.provider.clone(),
        settings.brain.model.clone(),
        settings.brain.thinking.clone(),
        settings.keys.for_brain(&settings.brain.provider).to_string(),
        cloud.url.clone(),
        cloud.token.clone(),
        cloud.brain_model.clone(),
        settings.screen_aim.clone(),
        // User ne skill banayi / badli / band ki: Claude Code skills session ke shuru mein
        // parhta hai — agla kaam naye dimagh par, taaki wohi skills chalein jo Skills card mein hain.
        settings.skills.qualified().join(","),
        settings.skills.version.clone(),
    ]
}

// ── SDK ka jor ──────────────────────────────────────────────────────────────

/// Claude Agent SDK ke `AgentBrain` ka wo hissa jo work.rs use karta hai.
///
/// Asli `agent.rs` ka `AgentBrain` isay implement karega jab SDK binding jodi
/// jaye. Har ghalti `Err(String)` mein (implementor `"{type}: {message}"` likhe)
/// — Python ka exception wohi kaam karta hai.
#[async_trait]
pub trait WorkBrain: Send + Sync {
    fn closed(&self) -> bool;
    fn working(&self) -> bool;
    async fn start(&self) -> Result<(), String>;
    async fn wait_ready(&self) -> Result<(), String>;
    async fn say(&self, text: &str, mid_job: bool) -> Result<(), String>;
    async fn interrupt(&self) -> Result<(), String>;
    async fn stop(&self) -> Result<(), String>;
}

/// Dimagh ki khabar sunne wala (Python ka `listener=self._on_event`).
pub type EventSink = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Naya dimagh banane wala: `AgentBrain(config, listener=…, screen=…, desktop=…)`.
///
/// Is mein `pipeline::agent_env`, `build_screen` aur `build_desktop` bhi chhupe
/// hain, is liye work.rs ko SDK ke options banane ki zaroorat nahi.
pub type BrainFactory = Arc<dyn Fn(&Settings, EventSink) -> Arc<dyn WorkBrain> + Send + Sync>;

static BRAIN_FACTORY: OnceLock<BrainFactory> = OnceLock::new();

/// SDK binding lagao (ek dafa). Pehli call jeet ti hai.
pub fn set_brain_factory(factory: BrainFactory) -> bool {
    BRAIN_FACTORY.set(factory).is_ok()
}

// ── Desk ────────────────────────────────────────────────────────────────────

/// `asyncio.Event` ka Rust roop: set / clear / wait.
#[derive(Clone, Default)]
struct Event {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl Event {
    fn set(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn clear(&self) {
        self.flag.store(false, Ordering::SeqCst);
    }

    async fn wait(&self) {
        loop {
            if self.flag.load(Ordering::SeqCst) {
                return;
            }
            let notified = self.notify.notified();
            if self.flag.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }
}

/// Desk ki sari badalti hui halat (ek hi jagah, chhote lock ke saath).
struct DeskInner {
    brain: Option<Arc<dyn WorkBrain>>,
    route: Option<Vec<String>>,
    task: String,       // chalta kaam (app ka id)
    origin: String,     // "task" | "notice" | "followup"
    run_origin: String, // chalte turn ke kaam ka origin — "run" paigham ke liye
    steps: i64,
    text: Vec<String>,   // aakhri tool ke baad ka text = report
    before: Vec<String>, // tool se pehle ka text (report khali ho to yehi)
    error: String,
    error_kind: String,
    jobs: Vec<(String, String)>,
    said: Vec<String>,              // is kaam ke hukm (pehla + beech ke) — dohrane ki pehchan
    added: Vec<(String, i64)>,       // beech mein jode hukm + us waqt tak ke qadam
    stop_asked: bool,               // roko aaya jab kaam abhi dimagh tak pohncha hi nahi tha
    stopping: bool,                 // roka gaya; dimagh ke "turn khatam" ka intezar
    settled: Event,                 // koi kaam nahi chal raha
    late_adds: Option<(f64, Vec<String>)>, // aakhri qadam ke baad jode hukm
    stopped: Option<(f64, Vec<String>)>,   // user ka roka hua aakhri kaam (waqt, hukm)
    last_activity: f64,
    idle: Option<JoinHandle<()>>,
    // Dimagh muft Gemini key par (gemini_relay): CLI ka "kharcha" Claude ki qeemat se
    // andaza hai — Gemini par ghalat, is liye report mein nahi jata.
    free: bool,
}

impl DeskInner {
    fn begin(&mut self, task_id: &str, origin: &str) {
        self.task = task_id.to_string();
        self.origin = origin.to_string();
        self.run_origin = origin.to_string();
        self.steps = 0;
        self.text = Vec::new();
        self.before = Vec::new();
        self.error = String::new();
        self.error_kind = String::new();
        self.said = Vec::new();
        self.added = Vec::new();
        self.stop_asked = false;
        self.stopping = false;
        self.late_adds = None;
        self.settled.clear();
    }

    fn finish(&mut self, desk_id: &str, status: &str, fallback: &str, cost: Option<f64>) {
        if self.task.is_empty() {
            return;
        }
        let joined_text = self.text.join("");
        let joined_before = self.before.join("");
        let report = if !joined_text.trim().is_empty() {
            joined_text.trim().to_string()
        } else if !joined_before.trim().is_empty() {
            joined_before.trim().to_string()
        } else {
            fallback.to_string()
        };
        let mut payload = Map::new();
        payload.insert("task".to_string(), json!(self.task));
        payload.insert("origin".to_string(), json!(self.origin));
        payload.insert("status".to_string(), json!(status));
        payload.insert("report".to_string(), json!(clip(&report, MAX_REPORT_CHARS)));
        payload.insert("steps".to_string(), json!(self.steps));
        payload.insert(
            "jobs".to_string(),
            Value::Array(self.jobs.iter().map(|(_, label)| json!(label)).collect()),
        );
        if !self.error.is_empty() {
            payload.insert("error".to_string(), json!(self.error));
            payload.insert("error_kind".to_string(), json!(self.error_kind));
        }
        if let Some(cost) = cost {
            payload.insert("cost_usd".to_string(), json!(cost));
        }
        log::info!("Work[{desk_id}]: kaam {status} — {} qadam", self.steps);
        emit(desk_id, "done", Value::Object(payload));
        // Aakhri qadam ke baad jode hukm: shayad Claude Code un par alag jawab shuru kare.
        let late: Vec<String> = self
            .added
            .iter()
            .filter(|(_, at_step)| *at_step >= self.steps)
            .map(|(text, _)| text.clone())
            .collect();
        // User ka roka hua kaam: thori der wohi hukm dobara aaye to chalta nahi (RESTART_GUARD_SECS).
        self.stopped = if status == "stopped" && !self.said.is_empty() {
            Some((monotonic(), self.said.clone()))
        } else {
            None
        };
        self.task = String::new();
        self.text = Vec::new();
        self.before = Vec::new();
        self.error = String::new();
        self.error_kind = String::new();
        self.said = Vec::new();
        self.added = Vec::new();
        self.stop_asked = false;
        self.stopping = false;
        self.late_adds = if !late.is_empty() && status == "completed" {
            Some((monotonic(), late))
        } else {
            None
        };
        self.settled.set();
    }
}

fn emit(desk_id: &str, kind: &str, fields: Value) {
    let mut obj = Map::new();
    obj.insert("desk".to_string(), json!(desk_id));
    obj.insert("kind".to_string(), json!(kind));
    if let Value::Object(extra) = fields {
        for (key, value) in extra {
            obj.insert(key, value);
        }
    }
    host::emit("work", Value::Object(obj));
}

/// Classic ki ek baat-cheet ka kaam karne wala dimagh.
pub struct Desk {
    pub id: String,
    inner: Mutex<DeskInner>,
    /// submit / close / idle-close ek waqt mein ek (Python ka `self._lock`).
    lock: AsyncMutex<()>,
}

impl Desk {
    pub fn new(desk_id: &str) -> Self {
        let settled = Event::default();
        settled.set();
        Desk {
            id: desk_id.to_string(),
            inner: Mutex::new(DeskInner {
                brain: None,
                route: None,
                task: String::new(),
                origin: "task".to_string(),
                run_origin: String::new(),
                steps: 0,
                text: Vec::new(),
                before: Vec::new(),
                error: String::new(),
                error_kind: String::new(),
                jobs: Vec::new(),
                said: Vec::new(),
                added: Vec::new(),
                stop_asked: false,
                stopping: false,
                settled,
                late_adds: None,
                stopped: None,
                last_activity: monotonic(),
                idle: None,
                free: false,
            }),
            lock: AsyncMutex::new(()),
        }
    }

    // ── Haal ────────────────────────────────────────────────────────────────

    pub fn busy(&self) -> bool {
        let inner = self.inner.lock();
        brain_open(&inner.brain) && (brain_working(&inner.brain) || !inner.task.is_empty())
    }

    fn brain_working(&self) -> bool {
        brain_working(&self.inner.lock().brain)
    }

    pub fn public(&self) -> Value {
        let inner = self.inner.lock();
        let working = brain_working(&inner.brain);
        json!({
            "desk": self.id,
            "open": brain_open(&inner.brain),
            "busy": brain_open(&inner.brain) && (working || !inner.task.is_empty()),
            "task": inner.task,
            "steps": inner.steps,
            "jobs": inner.jobs.iter().map(|(_, label)| label).collect::<Vec<_>>(),
            // Kaam qubool, dimagh abhi uth raha hai (pehla qadam aane wala hai).
            "starting": !inner.task.is_empty() && !working && !inner.stop_asked,
            "stopping": inner.stopping || inner.stop_asked,
        })
    }

    fn emit(&self, kind: &str, fields: Value) {
        emit(&self.id, kind, fields);
    }

    // ── Kaam ────────────────────────────────────────────────────────────────

    /// Naya kaam, ya chalte kaam mein naya hukm. Foran lautta hai; natija "work" khabron mein.
    ///
    /// Jawab: `joined` = chalte kaam mein gaya; `duplicate` = us mein kuch naya nahi tha,
    /// dimagh tak nahi bheja (kaam pehle se wohi kar raha hai). `intent` = "task" |
    /// "update" | "resume" (Gemini ka tool) — "resume" hi roke hue kaam ko wapas chala sakta hai.
    pub async fn submit(
        self: Arc<Self>,
        settings: &Settings,
        text: &str,
        task_id: &str,
        intent: &str,
    ) -> Value {
        let _guard = self.lock.lock().await;
        self.inner.lock().last_activity = monotonic();
        let (has_task, stopping) = {
            let inner = self.inner.lock();
            (!inner.task.is_empty(), inner.stopping)
        };
        if has_task && stopping {
            // Roka hua kaam abhi band ho raha hai: naya hukm us mein nahi — us ke baad naya kaam.
            self.await_stopped().await;
        }
        let route = route_key(settings);
        let mut brain = self.inner.lock().brain.clone();
        if let Some(current) = brain.clone() {
            let route_changed = self.inner.lock().route.as_ref() != Some(&route);
            if current.closed() || (route_changed && !self.busy()) {
                // Dimagh band ho chuka, ya raasta badla (aur kuch chal nahi raha): naya dimagh.
                self.close_brain().await;
                brain = None;
            }
        }
        let (stop_asked, task_now, said) = {
            let inner = self.inner.lock();
            (inner.stop_asked, inner.task.clone(), inner.said.clone())
        };
        if let Some(current) = &brain {
            if self.busy() && !stop_asked {
                if adds_nothing(text, &said) {
                    log::info!("Work[{}]: chalte kaam mein wohi hukm dobara — dimagh tak nahi bheja", self.id);
                    return json!({"ok": true, "task": task_now, "joined": true, "duplicate": true});
                }
                // Kaam chal raha hai: naya hukm usi kaam mein (Claude Code ki apni qatar).
                log::info!("Work[{}]: chalte kaam mein naya hukm", self.id);
                {
                    let mut inner = self.inner.lock();
                    inner.said.push(text.to_string());
                    let steps = inner.steps;
                    inner.added.push((text.to_string(), steps));
                }
                let _ = current.say(text, true).await;
                return json!({"ok": true, "task": task_now, "joined": true});
            }
        }
        let stopped: Option<Vec<String>> = {
            let inner = self.inner.lock();
            if !inner.task.is_empty() && inner.stop_asked {
                Some(inner.said.clone())
            } else {
                None
            }
        };
        let stopped = match stopped {
            Some(said) => Some(said),
            None => self.recently_stopped(),
        };
        if intent != "resume" {
            if let Some(stopped) = &stopped {
                if adds_nothing(text, stopped) {
                    // User ne abhi roka tha aur ye wohi kaam hai (Gemini ka dohrana): dobara nahi
                    // chalta. User sach mein wapas chahe to Gemini `agent_task_resume` deta hai.
                    log::info!("Work[{}]: roka hua kaam dobara aaya — nahi chalaya (user ne roka tha)", self.id);
                    return json!({"ok": false, "code": "stopped_by_user"});
                }
            }
        }
        let (task_left, stop_asked) = {
            let inner = self.inner.lock();
            (!inner.task.is_empty(), inner.stop_asked)
        };
        if task_left && stop_asked {
            // Shuru hone se pehle roka gaya kaam kabhi nahi chalega; ye naya kaam us ki jagah.
            self.finish("stopped", STOPPED_BEFORE_START, None);
        }
        if intent == "resume" {
            self.inner.lock().stopped = None;
        }
        if brain.is_none() {
            let this = Arc::clone(&self);
            let listener: EventSink = Arc::new(move |event: &str, data: Value| {
                this.on_event(event, data);
            });
            match self.new_brain(settings, listener) {
                Some(fresh) => {
                    brain = Some(Arc::clone(&fresh));
                    {
                        let mut inner = self.inner.lock();
                        inner.brain = Some(Arc::clone(&fresh));
                        inner.route = Some(route);
                    }
                    tokio::spawn(async move {
                        if let Err(error) = brain_start(fresh).await {
                            log::warn!("Work: dimagh shuru na hua — {error}");
                        }
                    });
                }
                None => {
                    // SDK binding nahi lagi: kaam ka natija saaf nakaami (jhooti kaamyabi nahi).
                    log::error!("Work[{}]: AgentBrain ka jor nahi (set_brain_factory)", self.id);
                    return json!({"ok": false, "code": "engine_failed"});
                }
            }
        }
        {
            let mut inner = self.inner.lock();
            inner.begin(task_id, "task");
            inner.said = vec![text.to_string()];
        }
        self.emit("started", json!({"task": task_id, "text": clip(text, 300)}));
        let brain = brain.expect("brain set above");
        let this = Arc::clone(&self);
        let text_owned = text.to_string();
        let task_owned = task_id.to_string();
        tokio::spawn(async move {
            this.send(brain, &text_owned, &task_owned).await;
        });
        self.watch_idle(Arc::clone(&self));
        json!({"ok": true, "task": task_id, "joined": false})
    }

    /// Abhi abhi user ka roka hua kaam (RESTART_GUARD_SECS ke andar) — us ke hukm.
    fn recently_stopped(&self) -> Option<Vec<String>> {
        let stopped = self.inner.lock().stopped.clone();
        match stopped {
            Some((when, said)) if monotonic() - when <= RESTART_GUARD_SECS => Some(said),
            _ => None,
        }
    }

    /// Roke hue kaam ke band hone ka intezar; der lage to dimagh hi naya (atka na rahe).
    async fn await_stopped(&self) {
        let settled = self.inner.lock().settled.clone();
        match tokio::time::timeout(Duration::from_secs_f64(STOP_SETTLE_SECS), settled.wait()).await {
            Ok(()) => {}
            Err(_) => {
                log::warn!(
                    "Work[{}]: roka hua kaam {:.0} s mein band na hua — naya dimagh",
                    self.id,
                    STOP_SETTLE_SECS
                );
                self.close_brain().await;
            }
        }
    }

    async fn send(&self, brain: Arc<dyn WorkBrain>, text: &str, task_id: &str) {
        let outcome: Result<(), String> = async {
            brain.wait_ready().await?;
            let (same, stop_asked) = {
                let inner = self.inner.lock();
                (inner.task == task_id, inner.stop_asked)
            };
            if !same {
                // dimagh uthte uthte kaam khatam (uth na saka) ya badal gaya
                return Ok(());
            }
            if stop_asked {
                self.finish("stopped", STOPPED_BEFORE_START, None);
                return Ok(());
            }
            brain.say(text, false).await
        }
        .await;
        if let Err(error) = outcome {
            // dimagh ki ghalti kaam ki nakaami ban kar app tak
            self.on_event("error", json!({"detail": error, "fatal": true}));
        }
    }

    fn new_brain(&self, settings: &Settings, listener: EventSink) -> Option<Arc<dyn WorkBrain>> {
        let factory = BRAIN_FACTORY.get()?;
        let brain = factory(settings, listener);
        let free = !settings.is_cloud() && settings.brain.provider == "gemini";
        self.inner.lock().free = free;
        log::info!(
            "Work[{}]: naya dimagh — {} ({}{})",
            self.id,
            settings.brain.model,
            settings.mode,
            if free { ", Gemini pul" } else { "" }
        );
        Some(brain)
    }

    fn finish(&self, status: &str, fallback: &str, cost: Option<f64>) {
        self.inner.lock().finish(&self.id, status, fallback, cost);
    }

    /// Chalta kaam roko (dimagh zinda rehta hai — agla kaam usi par).
    ///
    /// Kaam qubool ho chuka magar dimagh abhi uth raha ho (pehla jumla us tak gaya hi
    /// nahi): wo jumla jata hi nahi, kaam "stopped" — "koi kaam nahi chal raha" kehna
    /// jhoot hota aur kaam phir bhi chal parta.
    pub async fn stop(&self) -> bool {
        let brain = self.inner.lock().brain.clone();
        let Some(brain) = brain else {
            return false;
        };
        if brain.closed() {
            return false;
        }
        if brain.working() {
            let has_task = !self.inner.lock().task.is_empty();
            self.inner.lock().stopping = has_task;
            let _ = brain.interrupt().await;
            return true;
        }
        let mut inner = self.inner.lock();
        if !inner.task.is_empty() {
            inner.stop_asked = true;
            return true;
        }
        false
    }

    pub async fn close(&self) {
        let _guard = self.lock.lock().await;
        self.close_brain().await;
        let idle = self.inner.lock().idle.take();
        if let Some(idle) = idle {
            idle.abort();
        }
    }

    async fn close_brain(&self) {
        let (brain, task) = {
            let mut inner = self.inner.lock();
            let brain = inner.brain.take();
            inner.route = None;
            (brain, inner.task.clone())
        };
        if let Some(brain) = brain {
            if !task.is_empty() {
                self.finish("stopped", "The work stopped because the desk closed.", None);
            }
            let _ = brain.stop().await;
        }
    }

    // ── Dimagh ki khabrein ──────────────────────────────────────────────────

    fn on_event(&self, event: &str, data: Value) {
        self.inner.lock().last_activity = monotonic();
        let mut close_brain: Option<Arc<dyn WorkBrain>> = None;
        {
            let mut inner = self.inner.lock();
            if matches!(event, "tool_start" | "text" | "reply_start") && inner.task.is_empty() {
                // Koi kaam nahi chal raha magar dimagh ne khud jawab shuru kiya. Do wajahein:
                //   - pichle kaam ke aakhri qadam ke BAAD joda gaya hukm — Claude Code ne us
                //     par alag jawab shuru kiya ("followup", wohi hukm saath);
                //   - peeche wala command khatam hua (Claude Code ki task-notification, "notice").
                let late = inner.late_adds.take();
                let (origin, text) = match late {
                    Some((when, texts)) if monotonic() - when <= FOLLOWUP_SECS => {
                        ("followup", texts.join(" / "))
                    }
                    _ => ("notice", String::new()),
                };
                let task_id = format!("{}-{}", origin, &uuid::Uuid::new_v4().simple().to_string()[..10]);
                inner.begin(&task_id, origin);
                inner.said = if text.is_empty() { Vec::new() } else { vec![text.clone()] };
                let task = inner.task.clone();
                drop(inner);
                emit(
                    &self.id,
                    "started",
                    json!({"task": task, "origin": origin, "text": clip(&text, 300)}),
                );
                return;
            }
            if event == "tool_start" && inner.stopping && inner.brain.is_some() {
                // Roko ke baad bhi naya qadam (roko CLI tak turn shuru hone se pehle pohncha): dobara roko.
                let brain = inner.brain.clone();
                inner.steps += 1;
                if !inner.text.is_empty() {
                    inner.before = std::mem::take(&mut inner.text);
                }
                let step = inner.steps;
                let task = inner.task.clone();
                let label = clip_value(data.get("label"), MAX_LABEL_CHARS);
                let tool = py_or_empty(data.get("tool"));
                drop(inner);
                emit(
                    &self.id,
                    "step",
                    json!({"task": task, "step": step, "label": label, "tool": tool}),
                );
                if let Some(brain) = brain {
                    tokio::spawn(async move {
                        let _ = brain.interrupt().await;
                    });
                }
                return;
            }
            match event {
                "tool_start" => {
                    inner.steps += 1;
                    if !inner.text.is_empty() {
                        inner.before = std::mem::take(&mut inner.text);
                    }
                    let step = inner.steps;
                    let task = inner.task.clone();
                    let label = clip_value(data.get("label"), MAX_LABEL_CHARS);
                    let tool = py_or_empty(data.get("tool"));
                    drop(inner);
                    emit(
                        &self.id,
                        "step",
                        json!({"task": task, "step": step, "label": label, "tool": tool}),
                    );
                    return;
                }
                "tool_end" => {
                    if data.get("ok") == Some(&Value::Bool(false)) {
                        let step = inner.steps;
                        let task = inner.task.clone();
                        let output = clip_value(data.get("output"), 400);
                        drop(inner);
                        emit(
                            &self.id,
                            "step_failed",
                            json!({"task": task, "step": step, "output": output}),
                        );
                        return;
                    }
                }
                "text" => {
                    inner.text.push(py_or_empty(data.get("text")));
                }
                "job_start" => {
                    let id = py_or_empty(data.get("id"));
                    let label = clip_value(data.get("label"), MAX_LABEL_CHARS);
                    set_job(&mut inner.jobs, &id, &label);
                    let running = inner.jobs.len();
                    let task = inner.task.clone();
                    drop(inner);
                    emit(
                        &self.id,
                        "job",
                        json!({"task": task, "status": "started", "label": label, "running": running}),
                    );
                    return;
                }
                "job_end" => {
                    let id = py_or_empty(data.get("id"));
                    drop_job(&mut inner.jobs, &id);
                    let status = py_or_empty(data.get("status"));
                    let label = clip_value(data.get("label"), MAX_LABEL_CHARS);
                    let running = inner.jobs.len();
                    let task = inner.task.clone();
                    drop(inner);
                    emit(
                        &self.id,
                        "job",
                        json!({"task": task, "status": status, "label": label, "running": running}),
                    );
                    return;
                }
                "error" => {
                    inner.error = clip_value(data.get("detail"), 600);
                    inner.error_kind = {
                        let kind = py_or_empty(data.get("kind"));
                        if kind.is_empty() { py_or_empty(data.get("subtype")) } else { kind }
                    };
                    if data.get("fatal") == Some(&Value::Bool(true)) {
                        // Dimagh uth na saka / toot gaya: kaam nakaam, agla kaam naye dimagh par.
                        let error = inner.error.clone();
                        log::warn!("Work[{}]: dimagh ki ghalti — {}", self.id, &error[..clip_head(&error, 200)]);
                        if !inner.task.is_empty() {
                            inner.finish(&self.id, "failed", "", None);
                        }
                        close_brain = inner.brain.take();
                        inner.route = None;
                    }
                }
                "run" => {
                    // Kaam ka hisaab (sirf ginti + tool ke naam, agent.py `_run_end`) — `turn_end` se
                    // pehle aata hai. Desk band ho to `_finish` pehle chal chuka hota hai: is liye origin
                    // `_run_origin` se (`_task` khali ho chuka). Main process → admin ka Product Insights.
                    let origin = if inner.run_origin.is_empty() {
                        "notice".to_string()
                    } else {
                        inner.run_origin.clone()
                    };
                    let mut fields = data.clone();
                    if let Value::Object(map) = &mut fields {
                        map.insert("origin".to_string(), json!(origin));
                    }
                    inner.run_origin = String::new();
                    drop(inner);
                    host::emit("run", fields);
                    return;
                }
                "turn_end" => {
                    inner.run_origin = String::new();
                    let aborted = data.get("aborted") == Some(&Value::Bool(true));
                    let status = if aborted {
                        "stopped"
                    } else if !inner.error.is_empty() {
                        "failed"
                    } else {
                        "completed"
                    };
                    let free = inner.free;
                    let cost = if free {
                        None
                    } else {
                        data.get("cost_usd").and_then(Value::as_f64)
                    };
                    inner.finish(&self.id, status, "", cost);
                }
                _ => {}
            }
        }
        if let Some(brain) = close_brain {
            tokio::spawn(async move {
                let _ = brain.stop().await;
            });
        }
    }

    // ── Khali desk ──────────────────────────────────────────────────────────

    fn watch_idle(&self, this: Arc<Self>) {
        let mut inner = self.inner.lock();
        if inner.idle.as_ref().is_none_or(|handle| handle.is_finished()) {
            inner.idle = Some(tokio::spawn(idle_loop(this)));
        }
    }
}

async fn brain_start(brain: Arc<dyn WorkBrain>) -> Result<(), String> {
    brain.start().await
}

async fn idle_loop(this: Arc<Desk>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let brain = this.inner.lock().brain.clone();
        let Some(brain) = brain else {
            return;
        };
        if brain.closed() {
            return;
        }
        if this.busy() || !this.inner.lock().jobs.is_empty() {
            continue;
        }
        let idle_for = monotonic() - this.inner.lock().last_activity;
        if idle_for >= IDLE_CLOSE_SECS as f64 {
            log::info!("Work[{}]: {} minute koi kaam nahi — dimagh band", this.id, IDLE_CLOSE_SECS / 60);
            let _guard = this.lock.lock().await;
            if !this.busy() && this.inner.lock().jobs.is_empty() {
                this.close_brain().await;
            }
            return;
        }
    }
}

fn brain_open(brain: &Option<Arc<dyn WorkBrain>>) -> bool {
    match brain {
        Some(brain) => !brain.closed(),
        None => false,
    }
}

fn brain_working(brain: &Option<Arc<dyn WorkBrain>>) -> bool {
    match brain {
        Some(brain) => !brain.closed() && brain.working(),
        None => false,
    }
}

fn set_job(jobs: &mut Vec<(String, String)>, id: &str, label: &str) {
    if let Some(job) = jobs.iter_mut().find(|(key, _)| key == id) {
        job.1 = label.to_string();
    } else {
        jobs.push((id.to_string(), label.to_string()));
    }
}

fn drop_job(jobs: &mut Vec<(String, String)>, id: &str) {
    jobs.retain(|(key, _)| key != id);
}

/// Python slicing ke liye: itne byte jo char boundary par khatam hon.
fn clip_head(text: &str, limit: usize) -> usize {
    let mut end = text.len().min(limit);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

// ── Module ke functions ─────────────────────────────────────────────────────

static DESKS: LazyLock<Mutex<HashMap<String, Arc<Desk>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn desk_id(raw: Option<&Value>) -> Result<String, ConfigError> {
    let text = py_or_empty(raw);
    let text = text.trim();
    if text.is_empty()
        || text.chars().count() > DESK_CHARS
        || !text.chars().all(|ch| ch.is_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err(ConfigError::new(
            "bad_request",
            "desk: chhota naam chahiye (harf, adad, - _)",
        ));
    }
    Ok(text.to_string())
}

/// App ka kaam (POST /work/task): {desk, task, text, config, intent?}.
pub async fn submit(payload: &Value) -> Result<Value, ConfigError> {
    let Some(object) = payload.as_object() else {
        return Err(ConfigError::new("bad_request", "JSON object chahiye"));
    };
    let desk_id = desk_id(object.get("desk"))?;
    let text = clip_value(object.get("text"), MAX_TASK_CHARS);
    if text.is_empty() {
        return Err(ConfigError::new("bad_request", "text chahiye"));
    }
    let task_id = {
        let raw = py_or_empty(object.get("task"));
        let trimmed: String = raw.trim().chars().take(64).collect();
        if trimmed.is_empty() {
            format!("task-{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
        } else {
            trimmed
        }
    };
    let settings = work_settings(object.get("config").unwrap_or(&Value::Null))?;
    let missing = work_missing(&settings);
    if !missing.is_empty() {
        return Ok(json!({"ok": false, "code": missing}));
    }
    let asked = py_or_empty(object.get("intent"));
    let intent = if WORK_INTENTS.contains(&asked.as_str()) { asked } else { "task".to_string() };
    let desk = DESKS
        .lock()
        .entry(desk_id.clone())
        .or_insert_with(|| Arc::new(Desk::new(&desk_id)))
        .clone();
    Ok(desk.submit(&settings, &text, &task_id, &intent).await)
}

pub async fn stop(raw: &Value) -> Result<bool, ConfigError> {
    let id = desk_id(raw)?;
    let desk = DESKS.lock().get(&id).cloned();
    Ok(match desk {
        Some(desk) => desk.stop().await,
        None => false,
    })
}

pub async fn close(raw: &Value) -> Result<bool, ConfigError> {
    let id = desk_id(raw)?;
    let desk = DESKS.lock().remove(&id);
    let Some(desk) = desk else {
        return Ok(false);
    };
    desk.close().await;
    Ok(true)
}

pub fn status(raw: &Value) -> Result<Value, ConfigError> {
    let id = desk_id(raw)?;
    let desk = DESKS.lock().get(&id).cloned();
    Ok(match desk {
        Some(desk) => desk.public(),
        None => json!({
            "desk": py_or_empty(Some(raw)), "open": false, "busy": false, "task": "", "steps": 0,
            "jobs": [], "starting": false, "stopping": false,
        }),
    })
}

pub async fn close_all() {
    let desks: Vec<(String, Arc<Desk>)> = DESKS.lock().drain().collect();
    for (_, desk) in desks {
        desk.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn words_lowercase_and_split() {
        assert_eq!(words("Read THE File 2.txt"), vec!["read", "the", "file", "2", "txt"]);
        assert!(words("").is_empty());
    }

    #[test]
    fn stem_drops_one_suffix() {
        assert_eq!(stem("reading"), "read");
        assert_eq!(stem("files"), "file");
        assert_eq!(stem("is"), "is"); // chhota lafz chhora gaya
    }

    #[test]
    fn empty_adds_nothing() {
        assert!(adds_nothing("", &said(&["read the file"])));
        assert!(adds_nothing("  ", &[]));
    }

    #[test]
    fn same_order_is_duplicate() {
        assert!(adds_nothing("read the file", &said(&["read the file"])));
        assert!(adds_nothing("Read the file", &said(&["read the file"])));
    }

    #[test]
    fn nudge_only_adds_nothing() {
        assert!(adds_nothing("continue", &said(&["read the file"])));
        assert!(adds_nothing("please keep going", &[]));
        // "karo" English nudge list mein nahi: naye lafz hain, dimagh faisla kare.
        assert!(!adds_nothing("karo jaldi", &[]));
    }

    #[test]
    fn change_words_always_pass() {
        assert!(!adds_nothing("not that one", &said(&["open the first file"])));
        assert!(!adds_nothing("only the second", &said(&["open the first file"])));
    }

    #[test]
    fn continue_with_old_words_is_duplicate() {
        assert!(adds_nothing("continue reading the files", &said(&["read the file"])));
        // "jari rakho" nahi kaha: naye purane lafz par dimagh faisla kare.
        assert!(!adds_nothing("also the files", &said(&["read the file"])));
    }

    #[test]
    fn continue_with_new_words_passes() {
        assert!(!adds_nothing("continue with the email", &said(&["read the file"])));
    }

    #[test]
    fn clip_shortens_with_ellipsis() {
        assert_eq!(clip("  hello  ", 10), "hello");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abcdef", 6), "abcdef");
    }

    #[test]
    fn desk_id_validation() {
        assert_eq!(desk_id(Some(&json!("desk-1_a"))).unwrap().as_str(), "desk-1_a");
        assert!(desk_id(Some(&json!("bad name"))).is_err());
        assert!(desk_id(Some(&json!(""))).is_err());
        assert!(desk_id(None).is_err());
        assert!(desk_id(Some(&json!("x".repeat(65)))).is_err());
    }
}
