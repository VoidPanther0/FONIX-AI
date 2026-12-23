//! Engine ki settings: do jagah se, ek hi shakal mein.
//!
//!     settings.toml   engine ke apne numbers (sunna, turn, awaaz) — Voice Lab mein naape hue
//!     app ka config   user ki cheezein (raasta, chabiyan, dimagh, soch, kirdar) — app bhejti hai
//!                     (POST /beta/config), sirf yaad-dasht mein rehti hain, disk par kabhi nahi
//!
//! Do raaste (`mode`), user Settings mein chunta hai:
//!
//!     cloud    Fonix Cloud — kaan, dimagh aur munh teeno hamare gateway se, user ke
//!              plan ke andar. User ke paas koi key nahi; awaaz poori jazbaati
//!              (Gemini 3.8 TTS).
//!     custom   user ki apni keys. Dimagh us ki marzi ka. Awaaz do mein se ek:
//!                live  Gemini Live se line bulwana — muft key par bhi chalta hai
//!                      (requests ki hadd nahi), ada kam (default)
//!                tts   Gemini 3.8 TTS — poori ada, magar key par requests ki tang
//!                      hadd (Tier 1: 100 fi din)
//!
//! Dimagh Claude ho (apni key par, ya Fonix Cloud jab gateway Claude de) to wo
//! sirf bolta nahi, kaam bhi karta hai — agent.py (Claude Agent SDK). Us ke liye
//! app do cheezein aur bhejti hai (`agent`): Fonix ke apne tools ka naqsha aur
//! yaadash ka card. settings.toml ka `[agent]` us ki haddein rakhta hai.
//!
//! Agent ko screen ke haath bhi mil sakte hain (hands.py, screen.py): app `screen.aim`
//! bhejti hai — "off", "claude" (Claude pixel khud batata hai) ya "uitars" (Claude
//! cheez batata hai, UI-TARS us ki jagah; us ke liye `keys.openrouter` — sirf apni
//! keys par; Fonix Cloud par nishana hamesha Claude ka).
//! settings.toml ka `[screen]` tasveer ke naap aur waqfe rakhta hai.
//!
//! Pipeline har session par `load_settings()` bulati hai, is liye Settings mein
//! kuch badle to agli Connect se lag jata hai — engine dobara chalana nahi parta.
//!
//! Port of `config.py`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::floor::FloorLimits;
use crate::life;

pub static ROOT: LazyLock<PathBuf> = LazyLock::new(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
pub static SETTINGS_FILE: LazyLock<PathBuf> =
    LazyLock::new(|| match std::env::var("STONIC_VOICE_SETTINGS") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => ROOT.join("settings.toml"),
    });
pub static PROMPT_FILE: LazyLock<PathBuf> = LazyLock::new(|| ROOT.join("prompt.md"));
pub static CHARACTERS_DIR: LazyLock<PathBuf> = LazyLock::new(|| ROOT.join("characters"));

// Pipeline ke audio rates. 16k = Google transcription ka pasandeeda rate,
// 24k = Gemini TTS ka apna rate (koi resample nahi).
pub const AUDIO_IN_SAMPLE_RATE: u32 = 16000;
pub const AUDIO_OUT_SAMPLE_RATE: u32 = 24000;

pub const PROVIDERS: [&str; 6] = [
    "anthropic",
    "gemini",
    "groq",
    "openrouter",
    "grok",
    "nvidia",
];
pub const THINKING_LEVELS: [&str; 3] = ["low", "medium", "high"];
pub const GENDER_NAMES: [&str; 2] = ["male", "female"];
pub const MODES: [&str; 2] = ["cloud", "custom"];
pub const VOICE_ENGINES: [&str; 2] = ["live", "tts"];
// Screen par nishana kaun lagaye. "off" = dimagh ko screen ke haath nahi milte.
pub const SCREEN_AIMS: [&str; 3] = ["off", "claude", "uitars"];
// Cloud par dimagh ka "provider" — sirf log aur ghalti ke code ke liye.
pub const CLOUD_PROVIDER: &str = "cloud";

// App ki taraf se aane wale text ki haddein. Kirdar ka prompt app mein 2,500
// huroof tak hota hai (soul-config.ts CHARACTER_PROMPT_MAX); yahan gunjaish hai.
pub const MAX_PROMPT_CHARS: usize = 6000;
pub const MAX_NAME_CHARS: usize = 60;
pub const MAX_MODEL_CHARS: usize = 120;
pub const MAX_KEY_CHARS: usize = 400;
pub const MAX_TOKEN_CHARS: usize = 4096; // login token (JWT) lamba hota hai; device key chhoti
pub const MAX_URL_CHARS: usize = 300;
pub const MAX_TOOLS: usize = 40;
pub const MAX_TOOL_DESCRIPTION_CHARS: usize = 2000;
pub const MAX_MEMORY_CHARS: usize = 40_000;
// Yaadash ka folder (Claude Agent SDK ki auto memory, `autoMemoryDirectory`).
pub const MAX_MEMORY_DIR_CHARS: usize = 1024;
// Awareness ka block (app: lib/awareness/runtime.ts getAwarenessPromptBlock) — Standard voice jitna.
pub const MAX_AWARENESS_CHARS: usize = 8000;
// Purani chat dobara khuli (ya usi chat mein Standard ke baad Beta): pichli
// baat-cheet prompt mein. Sirf taaza hissa — lambi history pehle lafz ko der
// karti hai aur har jumle par dobara parhi jati hai.
pub const MAX_HISTORY_TURNS: usize = 40;
pub const MAX_HISTORY_TURN_CHARS: usize = 1500;
pub const MAX_HISTORY_CHARS: usize = 12_000;
// User ki skills (app ka Skills card): Claude Code ke official plugin raaste se.
pub const MAX_SKILLS: usize = 200;
pub const MAX_SKILLS_PLUGIN_CHARS: usize = 1024;
// Skill ka naam = us ke folder ka naam (Claude Code plugin skills ka naam folder se leta hai —
// naapa, CLI 2.1.318): chhote harf, adad, beech mein hyphen; 64 tak (Agent Skills ka qaida).
pub const MAX_SKILL_NAME_CHARS: usize = 64;

static SKILL_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[a-z0-9]+(?:-[a-z0-9]+)*)$").unwrap());
static SKILLS_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[A-Za-z0-9_-]{1,80})$").unwrap());
static TOOL_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[a-z][a-z0-9_]{1,48})$").unwrap());
static CHARACTER_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[a-z0-9_-]{1,64})$").unwrap());
static MODEL_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[A-Za-z0-9._:/@-]+)$").unwrap());
// SDK ka session id: UUID hi (Claude Code `--session-id` / `--resume` yehi maangta hai).
static SESSION_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$").unwrap()
});
static GATEWAY_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https?://[A-Za-z0-9.-]+(?::\d+)?$").unwrap());
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());

/// Config adhoora ya ghalat. `code` app ko batata hai kya dikhana hai.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub code: String,
    pub message: String,
}

impl ConfigError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

fn bad_config(message: impl Into<String>) -> ConfigError {
    ConfigError::new("bad_config", message)
}

fn bad_settings(message: impl Into<String>) -> ConfigError {
    ConfigError::new("bad_settings_file", message)
}

// ── settings.toml ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct Ears {
    pub model: String,
    pub languages: Vec<String>,
    pub phrases: Vec<String>,
    // Khamoshi Google ko nahi jati (ears.py "gate"). false = har awaaz (purana tareeqa).
    pub gate: bool,
    pub gate_confidence: f64,
    pub gate_min_volume: f64,
    pub gate_start_secs: f64,
    pub gate_hangover_secs: f64,
    pub gate_preroll_secs: f64,
    // Push-to-talk ke kaan (clip_ears.py): har baari ki poori clip, Google ka FILE wala model.
    pub clip_model: String,
    // Sirf apni key par (Cloud par zubaan gateway lagata hai). Khali = Google khud pehchane
    // (Urdu Devanagari mein aati hai); ["ur-PK","en-US"] par Roman Urdu (14 Nov 2026 naapa).
    pub clip_languages: Vec<String>,
    pub clip_timeout_secs: f64,
}

impl Default for Ears {
    fn default() -> Self {
        Self {
            model: "gemini-3.5-transcribe-live".to_string(),
            languages: Vec::new(),
            phrases: vec!["Fonix".to_string()],
            gate: true,
            gate_confidence: 0.5,
            gate_min_volume: 0.35,
            gate_start_secs: 0.06,
            gate_hangover_secs: 0.8,
            gate_preroll_secs: 1.0,
            clip_model: "gemini-3.5-transcribe".to_string(),
            clip_languages: vec!["ur-PK".to_string(), "en-US".to_string()],
            clip_timeout_secs: 15.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub vad_start_secs: f64,
    pub vad_stop_secs: f64,
    pub vad_confidence: f64,
    pub smart_turn: bool,
    pub smart_turn_max_wait_secs: f64,
    // Smart Turn "adhoori" kahe magar Google ka jumla full stop / sawal par khatam ho: itni khamoshi kaafi (turns.py). 0 = band.
    pub finished_wait_secs: f64,
    pub speech_timeout_secs: f64,
}

impl Default for Turn {
    fn default() -> Self {
        Self {
            vad_start_secs: 0.2,
            vad_stop_secs: 0.2,
            vad_confidence: 0.7,
            smart_turn: true,
            smart_turn_max_wait_secs: 3.0,
            finished_wait_secs: 1.2,
            speech_timeout_secs: 0.6,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Voice {
    pub model: String,
    pub live_model: String,
    pub male_voice: String,
    pub female_voice: String,
    pub style: String,
    pub script: String, // roman | devanagari
    pub chunk_min_chars: i64,
    pub chunk_next_min_chars: i64,
    pub chunk_max_hold_secs: f64,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            model: "gemini-3.8-flash-tts".to_string(),
            live_model: "gemini-3.8-live".to_string(),
            male_voice: "Charon".to_string(),
            female_voice: "Aoede".to_string(),
            style: String::new(),
            script: "roman".to_string(),
            chunk_min_chars: 220,
            chunk_next_min_chars: 400,
            chunk_max_hold_secs: 1.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BrainLimits {
    pub max_tokens: i64,
    pub prompt_caching: bool,
}

impl Default for BrainLimits {
    fn default() -> Self {
        Self {
            max_tokens: 16000,
            prompt_caching: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub greeting: bool,
    pub idle_timeout_secs: f64, // 40 minute khamoshi; 0 = kabhi nahi
}

impl Default for Session {
    fn default() -> Self {
        Self {
            greeting: true,
            idle_timeout_secs: 2400.0,
        }
    }
}

/// settings.toml ka [agent]: dimagh jab kaam bhi karta hai (agent.py).
#[derive(Debug, Clone, PartialEq)]
pub struct AgentLimits {
    pub enabled: bool,
    // Ek jumle ke jawab mein zyada se zyada itne qadam (tool calls), phir ruk kar batana.
    pub max_steps: i64,
    // App ke andar chalne wale tool ka intezar (second).
    pub tool_timeout_secs: f64,
    // SDK ke apne tools jo dimagh ko milte hain.
    pub tools: Vec<String>,
}

impl Default for AgentLimits {
    fn default() -> Self {
        Self {
            enabled: true,
            max_steps: 40,
            tool_timeout_secs: 90.0,
            tools: [
                "PowerShell",
                "Read",
                "Write",
                "Edit",
                "Glob",
                "Grep",
                "TaskStop",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        }
    }
}

/// settings.toml ka [screen]: dimagh ke screen wale haath (hands.py, screen.py).
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenLimits {
    // Claude ko jane wali tasveer ka lamba rukh. Anthropic ki sifarish 1280-1366;
    // 1920 se upar nahi (har tasveer ke tokens naap ke saath barhte hain).
    pub max_dim: i64,
    // UI-TARS ko jane wali tasveer: wohi naap jis par asal computer agent chalta hai.
    pub aim_max_dim: i64,
    pub jpeg_quality: i64,
    // Kaam ke baad itni der, phir tasveer (screen ko badalne ka waqt).
    pub settle_ms: i64,
    // Ek hi qadam ke do kaamon ke beech (click, phir type).
    pub between_ms: i64,
    // User bolna band kare to haath itni der aur thehre rehte hain: us ka jumla
    // (jo kaam rok ya badal sakta hai) is dauran pohnch jata hai.
    pub hold_after_ms: i64,
    // UI-TARS ka pata aur naam (user ki apni OpenRouter key par).
    pub aim_url: String,
    pub aim_model: String,
    pub aim_timeout_secs: f64,
}

impl Default for ScreenLimits {
    fn default() -> Self {
        Self {
            max_dim: 1366,
            aim_max_dim: 1920,
            jpeg_quality: 85,
            settle_ms: 600,
            between_ms: 120,
            hold_after_ms: 1000,
            aim_url: "https://openrouter.ai/api/v1".to_string(),
            aim_model: "bytedance/ui-tars-1.5-7b".to_string(),
            aim_timeout_secs: 20.0,
        }
    }
}

// ── app ka config ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct Brain {
    pub provider: String, // anthropic | gemini | groq | openrouter | grok | nvidia
    pub model: String,
    pub thinking: String, // low | medium | high
}

impl Default for Brain {
    fn default() -> Self {
        Self {
            provider: "anthropic".to_string(),
            model: "claude-haiku-5-5".to_string(),
            thinking: "low".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Character {
    pub id: String,
    pub name: String,
    pub gender: String, // male | female
    pub prompt: String,
}

impl Default for Character {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            gender: "male".to_string(),
            prompt: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Keys {
    pub gemini: String,
    pub gemini_backup: String,
    pub anthropic: String,
    pub groq: String,
    // xAI Grok dimagh (sirf baat; PC ka kaam nahi).
    pub grok: String,
    // OpenRouter dimagh (aur purana UI-TARS nishana) — duniya bhar ke models ek key par.
    pub openrouter: String,
    // NVIDIA (build.nvidia.com) — OpenAI-compatible, free credits.
    pub nvidia: String,
}

impl Keys {
    pub fn for_brain(&self, provider: &str) -> &str {
        match provider {
            "anthropic" => &self.anthropic,
            "gemini" => &self.gemini,
            "groq" => &self.groq,
            "openrouter" => &self.openrouter,
            "grok" => &self.grok,
            "nvidia" => &self.nvidia,
            _ => "",
        }
    }
}

/// OpenRouter par Claude ka model ("anthropic/claude-haiku-5.5")? Wohi agent chalata hai
/// (kaam bhi karta hai) — OpenRouter ka Anthropic-jaisa raasta sirf Claude ke saath
/// pakka chalta hai (openrouter.ai/docs, Claude Code integration). Baqi models sirf baat.
pub fn openrouter_claude(model: &str) -> bool {
    model.to_lowercase().starts_with("anthropic/")
}

/// Fonix Cloud ka raasta. Sab kuch app deti hai — gateway se pooch kar
/// (POST /v1/voice-beta/session), taake models ka faisla server ka rahe.
#[derive(Debug, Clone, PartialEq)]
pub struct Cloud {
    pub url: String,   // gateway, "https://…"
    pub token: String, // device key ya login token — kisi provider ki key nahi
    pub brain_model: String,
    // Gateway dimagh kis se chalata hai: "anthropic" = Claude (kaam bhi karta hai,
    // `/v1/messages`), "openai" = purana raasta (sirf baat, `/v1/chat/completions`).
    pub brain_provider: String,
    pub reasoning: String, // dimagh ki soch, provider ki zubaan mein ("none" / "low" / "medium")
    pub purpose: String,   // hisaab mein dimagh ka naam
    // Gateway push-to-talk ki clip likhta hai (POST /v1/voice-beta/transcribe). Purana gateway = False.
    pub transcribe: bool,
}

impl Default for Cloud {
    fn default() -> Self {
        Self {
            url: String::new(),
            token: String::new(),
            brain_model: String::new(),
            brain_provider: "openai".to_string(),
            reasoning: String::new(),
            purpose: "voice_beta_brain".to_string(),
            transcribe: false,
        }
    }
}

/// Fonix ka apna tool (app ke andar chalta hai): naam, kaam, arguments ka naqsha.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentTool {
    pub name: String,
    pub description: String,
    pub schema: Map<String, Value>,
}

/// Agent ke liye app ki bheji hui cheezein. Sab ikhtiyari: na aayen to dimagh
/// sirf SDK ke apne tools (PowerShell, files) ke saath chalta hai.
#[derive(Debug, Clone, PartialEq)]
pub struct Agent {
    pub tools: Vec<AgentTool>,
    pub memory: String, // yaadash ka card, jaisa app ne banaya
    // Nayi yaadash: account ka folder. Ho to Claude Agent SDK ki APNI auto memory
    // isi par chalti hai (agent.py `autoMemoryDirectory`) aur `memory` mein Claude
    // Code ka "# Memory" matn hota hai — jaisa ka taisa prompt mein. Khali = purana card.
    pub memory_dir: String,
    pub user_name: String,
    // Isi chat ki pehle ki baat (Standard ya Beta ki), purani se nayi tak.
    pub history: Vec<HistoryTurn>,
    // Is chat ki notebook (SDK session ka UUID, app deti hai). Disk par ho to
    // dimagh wahin se resume karta hai — Claude Code jaisa (agent.py).
    pub session: String,
    // Awareness (app ki "aankhein" + dimagh): is lamhe ka haal, din bhar ki diary,
    // Fonix ki apni pichli baatein aur notes — wohi block jo Standard voice ke
    // prompt mein jata hai. Awareness band ho to khali (prompt pehle jaisa).
    pub awareness: String,
    // Raasta khulte hi salaam? False = baat-cheet Awareness ne kholi hai: Fonix
    // ki pehli baat wohi hogi jo wo kehna chahta tha (salaam + baat = do dafa bolna).
    pub greet: bool,
}

impl Default for Agent {
    fn default() -> Self {
        Self {
            tools: Vec::new(),
            memory: String::new(),
            memory_dir: String::new(),
            user_name: String::new(),
            history: Vec::new(),
            session: String::new(),
            awareness: String::new(),
            greet: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryTurn {
    pub role: String, // "user" ya "assistant"
    pub text: String,
}

/// User ki apni skills (app ka Skills card) — Claude Code ka official plugin raasta.
///
/// App (electron/services/skills/library.js) ek plugin folder banati hai:
/// `.claude-plugin/plugin.json` + `skills/` (user ke skills folder ka junction).
/// SDK isay `plugins=[{"type": "local", …}]` se uthata hai aur `skills=[…]` sirf
/// chalu skills ko model tak jane deta hai (agent.py).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Skills {
    pub plugin: String,      // plugin ka folder (poora raasta)
    pub plugin_name: String, // plugin.json ka `name` — skill ka poora naam "<plugin_name>:<skill>"
    pub names: Vec<String>,  // chalu skills (folder ke naam)
    // Skills ki files ka nishan (app banati hai): badle to Classic ka desk naya dimagh uthata hai.
    pub version: String,
    // User ka skills folder: user kahe to dimagh nayi skill yahin likhta hai (folder + SKILL.md —
    // Claude Code mein skill save karne ka official tareeqa). Skills card use foran dikhata hai.
    pub dir: String,
}

impl Skills {
    pub fn on(&self) -> bool {
        !self.plugin.is_empty() && !self.plugin_name.is_empty() && !self.names.is_empty()
    }

    /// SDK ke `skills` option ke liye: "stonic:weekly-report" (Claude Code ka plugin naam).
    pub fn qualified(&self) -> Vec<String> {
        if self.on() {
            self.names
                .iter()
                .map(|name| format!("{}:{}", self.plugin_name, name))
                .collect()
        } else {
            Vec::new()
        }
    }
}

/// App ka bheja hua config, jaancha hua.
#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    pub mode: String,
    pub voice_engine: String,
    pub brain: Brain,
    pub character: Character,
    pub keys: Keys,
    pub cloud: Cloud,
    pub agent: Agent,
    pub screen_aim: String,
    // User ki "Stay quiet" setting (app ki Fonix Voice Settings). Default band.
    pub stay_quiet: bool,
    pub skills: Skills,
    // "How Fonix listens" (app ki Settings): conversation = VAD / Smart Turn baari kaat-te hain;
    // ptt = push-to-talk — app ka "shuru / khatam" (/beta/turn) hi baari hai.
    pub listen: String,
    // Push-to-talk ki baari clip ki shakl mein likhi jaye (clip_ears.py) — app tab bhejti
    // hai jab raasta mojood ho (Cloud: gateway ne bataya; apni key: Gemini key hai).
    pub clip: bool,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub ears: Ears,
    pub turn: Turn,
    pub voice: Voice,
    pub limits: BrainLimits,
    pub session: Session,
    pub agent_limits: AgentLimits,
    pub screen_limits: ScreenLimits,
    pub floor_limits: FloorLimits,
    pub brain: Brain,
    pub character: Character,
    pub keys: Keys,
    pub mode: String,         // cloud | custom
    pub voice_engine: String, // live | tts — sirf mode = custom par
    pub cloud: Cloud,
    pub agent: Agent,
    pub screen_aim: String, // off | claude | uitars
    // User ne Settings mein "Stay quiet" chalu kiya (24 Oct 2026: default BAND —
    // faisla kabhi ghalat hota tha aur Fonix us se ki gayi baat par bhi chup reh jata).
    pub stay_quiet: bool,
    // Saanjha waqt (life.py) — yaadash ka folder ho to HAR kirdar ka ek jaisa (kab,
    // kitni baatein, kis ke saath). None = yaadash band aur aam kirdar (pehle jaisa).
    pub life: Option<life::Life>,
    // User ki skills (dono voices ka Claude dimagh). Khali = koi skill nahi (pehle jaisa).
    pub skills: Skills,
    // Push-to-talk (AppConfig.listen): baari app ke ishare par (pipeline.build_user_params).
    pub listen: String,
    // App ne clip kaan maange (AppConfig.clip) — asal faisla `clip_ears` mein.
    pub clip: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ears: Ears::default(),
            turn: Turn::default(),
            voice: Voice::default(),
            limits: BrainLimits::default(),
            session: Session::default(),
            agent_limits: AgentLimits::default(),
            screen_limits: ScreenLimits::default(),
            floor_limits: FloorLimits::default(),
            brain: Brain::default(),
            character: Character::default(),
            keys: Keys::default(),
            mode: "custom".to_string(),
            voice_engine: "live".to_string(),
            cloud: Cloud::default(),
            agent: Agent::default(),
            screen_aim: "off".to_string(),
            stay_quiet: false,
            life: None,
            skills: Skills::default(),
            listen: "conversation".to_string(),
            clip: false,
        }
    }
}

impl Settings {
    pub fn push_to_talk(&self) -> bool {
        self.listen == "ptt"
    }

    /// Push-to-talk ki baari clip se likhi jaye (clip_ears.py) — Live line nahi.
    ///
    /// Sirf push-to-talk mein, app ne maanga ho, aur raasta ho: Cloud par gateway ne
    /// `transcribe` bataya ho (purana gateway = Live kaan, pehle jaisa); apni key par
    /// Gemini key ho (wohi jo Live kaan ki hai).
    pub fn clip_ears(&self) -> bool {
        if !(self.push_to_talk() && self.clip) {
            return false;
        }
        if self.is_cloud() {
            return self.cloud.transcribe;
        }
        !self.keys.gemini.is_empty()
    }

    pub fn is_cloud(&self) -> bool {
        self.mode == "cloud"
    }

    /// Dimagh kaam bhi karega? Claude Code harness par: Claude (apni key, OpenRouter par
    /// Claude ka model, ya Cloud jab gateway Claude de) — ya muft Gemini key (7 Nov 2026):
    /// wohi harness, model Gemini, engine ke pul se (gemini_relay.py).
    pub fn uses_agent(&self) -> bool {
        if !self.agent_limits.enabled {
            return false;
        }
        if self.is_cloud() {
            return self.cloud.brain_provider == "anthropic";
        }
        if self.brain.provider == "openrouter" {
            return openrouter_claude(&self.brain.model);
        }
        self.brain.provider == "anthropic" || self.brain.provider == "gemini"
    }

    /// Screen par nishana kis shakal mein (screen.py): Claude tasveer ke pixel deta hai;
    /// Gemini "grid" — har tasveer par 0–1000 ka jaal (Gemini isi par sikhaya gaya hai,
    /// Google ke docs: jagah 0–1000 par). UI-TARS / off waise hi.
    pub fn screen_pointing(&self) -> &str {
        if self.screen_aim == "claude" && !self.is_cloud() && self.brain.provider == "gemini" {
            return "grid";
        }
        &self.screen_aim
    }

    /// Dimagh ko screen ke haath milenge? Sirf agent ko (Claude — apni key par, ya
    /// Fonix Cloud par jab gateway Claude de), Windows par, aur jab user ne band na kiye hon.
    pub fn uses_screen(&self) -> bool {
        self.uses_agent() && self.screen_aim != "off" && cfg!(windows)
    }

    /// Baat-cheet ka ehsaas (floor.py): Fonix samjhe ke baat us se hai ya kisi aur se,
    /// aur khamoshi mein khud pukare. Sirf agent (Claude) par — wahi `<quiet:…>` ka faisla
    /// likhta hai aur us ke lafz bolne se pehle roke ja sakte hain.
    ///
    /// Teen shartein: dimagh Claude ho, settings.toml `[floor] enabled` (hamari master
    /// chabi) aur user ki apni "Stay quiet" setting chalu ho.
    pub fn uses_floor(&self) -> bool {
        self.uses_agent() && self.floor_limits.enabled && self.stay_quiet
    }

    /// Kirdar ki jins se awaaz: wohi jora jo app mein hai (Charon / Aoede).
    pub fn voice_name(&self) -> String {
        if self.character.gender == "female" {
            self.voice.female_voice.clone()
        } else {
            self.voice.male_voice.clone()
        }
    }

    /// Wo model jo waqai bolega — log aur status ke liye.
    pub fn voice_model(&self) -> String {
        if self.is_cloud() {
            return "stonic-cloud".to_string();
        }
        if self.voice_engine == "live" {
            self.voice.live_model.clone()
        } else {
            self.voice.model.clone()
        }
    }

    /// Log aur status ke liye — is mein koi chabi nahi.
    pub fn public(&self) -> Value {
        let mut keys = Map::new();
        for name in [
            "gemini",
            "gemini_backup",
            "anthropic",
            "groq",
            "openrouter",
            "grok",
            "nvidia",
        ] {
            let value = match name {
                "gemini" => &self.keys.gemini,
                "gemini_backup" => &self.keys.gemini_backup,
                "anthropic" => &self.keys.anthropic,
                "groq" => &self.keys.groq,
                "openrouter" => &self.keys.openrouter,
                "grok" => &self.keys.grok,
                _ => &self.keys.nvidia,
            };
            keys.insert(name.to_string(), Value::Bool(!value.is_empty()));
        }
        json!({
            "mode": self.mode,
            "brain": {"provider": self.brain.provider, "model": self.brain.model, "thinking": self.brain.thinking},
            "character": {"id": self.character.id, "name": self.character.name, "gender": self.character.gender},
            "voice": {"engine": if self.is_cloud() { "cloud".to_string() } else { self.voice_engine.clone() }, "model": self.voice_model(), "voice": self.voice_name()},
            "ears": {"model": if self.clip_ears() { &self.ears.clip_model } else { &self.ears.model }, "clip": self.clip_ears()},
            "keys": Value::Object(keys),
            "cloud": !self.cloud.url.is_empty() && !self.cloud.token.is_empty(),
            "agent": {"on": self.uses_agent(), "tools": self.agent.tools.len(), "memory_chars": self.agent.memory.chars().count(), "memory_dir": !self.agent.memory_dir.is_empty(), "history": self.agent.history.len(), "session": !self.agent.session.is_empty()},
            "screen": {"on": self.uses_screen(), "aim": self.screen_aim},
            "floor": self.uses_floor(),
            "listen": self.listen,
            "life": self.life.is_some(),
            "skills": if self.skills.on() { self.skills.names.len() } else { 0 },
        })
    }
}

// ── settings.toml parhna ─────────────────────────────────────────────────────

fn t_text(value: &toml::Value, key: &str) -> Result<String, ConfigError> {
    value
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| bad_settings(format!("settings.toml: {key} text ho")))
}

fn t_int(value: &toml::Value, key: &str) -> Result<i64, ConfigError> {
    value
        .as_integer()
        .ok_or_else(|| bad_settings(format!("settings.toml: {key} adad ho")))
}

fn t_u32(value: &toml::Value, key: &str) -> Result<u32, ConfigError> {
    value
        .as_integer()
        .filter(|number| *number >= 0)
        .map(|number| number as u32)
        .ok_or_else(|| bad_settings(format!("settings.toml: {key} ghair-manfi adad ho")))
}

fn t_float(value: &toml::Value, key: &str) -> Result<f64, ConfigError> {
    value
        .as_float()
        .or_else(|| value.as_integer().map(|number| number as f64))
        .ok_or_else(|| bad_settings(format!("settings.toml: {key} adad ho")))
}

fn t_bool(value: &toml::Value, key: &str) -> Result<bool, ConfigError> {
    value
        .as_bool()
        .ok_or_else(|| bad_settings(format!("settings.toml: {key} true ya false ho")))
}

fn t_str_list(value: &toml::Value, key: &str) -> Result<Vec<String>, ConfigError> {
    let items = value
        .as_array()
        .ok_or_else(|| bad_settings(format!("settings.toml: {key} fehrist ho")))?;
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| bad_settings(format!("settings.toml: {key} mein sirf text ho")))
        })
        .collect()
}

/// Python `setattr(section, key, value)` ka typed version: har section ke apne keys.
macro_rules! settings_match {
    ($section:literal, $table:expr, $target:expr, { $($key:literal => $kind:ident($field:ident)),* $(,)? }) => {
        for (key, value) in $table {
            match key.as_str() {
                $($key => $target.$field = $kind(value, concat!($section, ".", $key))?,)*
                other => {
                    return Err(bad_settings(format!(
                        "settings.toml: [{}] mein '{}' koi setting nahi hai", $section, other
                    )));
                }
            }
        }
    };
}

fn apply_ears(ears: &mut Ears, table: &toml::Table) -> Result<(), ConfigError> {
    settings_match!("ears", table, ears, {
        "model" => t_text(model),
        "languages" => t_str_list(languages),
        "phrases" => t_str_list(phrases),
        "gate" => t_bool(gate),
        "gate_confidence" => t_float(gate_confidence),
        "gate_min_volume" => t_float(gate_min_volume),
        "gate_start_secs" => t_float(gate_start_secs),
        "gate_hangover_secs" => t_float(gate_hangover_secs),
        "gate_preroll_secs" => t_float(gate_preroll_secs),
        "clip_model" => t_text(clip_model),
        "clip_languages" => t_str_list(clip_languages),
        "clip_timeout_secs" => t_float(clip_timeout_secs),
    });
    Ok(())
}

fn apply_turn(turn: &mut Turn, table: &toml::Table) -> Result<(), ConfigError> {
    settings_match!("turn", table, turn, {
        "vad_start_secs" => t_float(vad_start_secs),
        "vad_stop_secs" => t_float(vad_stop_secs),
        "vad_confidence" => t_float(vad_confidence),
        "smart_turn" => t_bool(smart_turn),
        "smart_turn_max_wait_secs" => t_float(smart_turn_max_wait_secs),
        "finished_wait_secs" => t_float(finished_wait_secs),
        "speech_timeout_secs" => t_float(speech_timeout_secs),
    });
    Ok(())
}

fn apply_voice(voice: &mut Voice, table: &toml::Table) -> Result<(), ConfigError> {
    settings_match!("voice", table, voice, {
        "model" => t_text(model),
        "live_model" => t_text(live_model),
        "male_voice" => t_text(male_voice),
        "female_voice" => t_text(female_voice),
        "style" => t_text(style),
        "script" => t_text(script),
        "chunk_min_chars" => t_int(chunk_min_chars),
        "chunk_next_min_chars" => t_int(chunk_next_min_chars),
        "chunk_max_hold_secs" => t_float(chunk_max_hold_secs),
    });
    Ok(())
}

fn apply_limits(limits: &mut BrainLimits, table: &toml::Table) -> Result<(), ConfigError> {
    settings_match!("brain", table, limits, {
        "max_tokens" => t_int(max_tokens),
        "prompt_caching" => t_bool(prompt_caching),
    });
    Ok(())
}

fn apply_session(session: &mut Session, table: &toml::Table) -> Result<(), ConfigError> {
    settings_match!("session", table, session, {
        "greeting" => t_bool(greeting),
        "idle_timeout_secs" => t_float(idle_timeout_secs),
    });
    Ok(())
}

fn apply_agent_limits(limits: &mut AgentLimits, table: &toml::Table) -> Result<(), ConfigError> {
    settings_match!("agent", table, limits, {
        "enabled" => t_bool(enabled),
        "max_steps" => t_int(max_steps),
        "tool_timeout_secs" => t_float(tool_timeout_secs),
        "tools" => t_str_list(tools),
    });
    Ok(())
}

fn apply_screen_limits(limits: &mut ScreenLimits, table: &toml::Table) -> Result<(), ConfigError> {
    settings_match!("screen", table, limits, {
        "max_dim" => t_int(max_dim),
        "aim_max_dim" => t_int(aim_max_dim),
        "jpeg_quality" => t_int(jpeg_quality),
        "settle_ms" => t_int(settle_ms),
        "between_ms" => t_int(between_ms),
        "hold_after_ms" => t_int(hold_after_ms),
        "aim_url" => t_text(aim_url),
        "aim_model" => t_text(aim_model),
        "aim_timeout_secs" => t_float(aim_timeout_secs),
    });
    Ok(())
}

fn apply_floor_limits(limits: &mut FloorLimits, table: &toml::Table) -> Result<(), ConfigError> {
    settings_match!("floor", table, limits, {
        "enabled" => t_bool(enabled),
        "nudge_after_secs" => t_float(nudge_after_secs),
        "nudge_again_secs" => t_float(nudge_again_secs),
        "max_nudges" => t_u32(max_nudges),
        "resume_after_secs" => t_float(resume_after_secs),
        "aside_hold_secs" => t_float(aside_hold_secs),
        "aside_memory_secs" => t_float(aside_memory_secs),
    });
    Ok(())
}

/// settings.toml parho. Ghalat naam ki line par ruk jao — chup chaap default
/// par chalna sab se bura hai: banda samjhe setting lagi hai aur lagi na ho.
fn file_settings() -> Result<Settings, ConfigError> {
    let mut settings = Settings::default();
    if SETTINGS_FILE.exists() {
        let text = std::fs::read_to_string(&*SETTINGS_FILE)
            .map_err(|error| bad_settings(format!("settings.toml: parha na ja saka — {error}")))?;
        let data: toml::Value = toml::from_str(&text)
            .map_err(|error| bad_settings(format!("settings.toml: {error}")))?;
        let table = data
            .as_table()
            .ok_or_else(|| bad_settings("settings.toml: table ho"))?;
        for (section_name, values) in table {
            let values = values
                .as_table()
                .ok_or_else(|| bad_settings(format!("settings.toml: [{section_name}] table ho")))?;
            match section_name.as_str() {
                "ears" => apply_ears(&mut settings.ears, values)?,
                "turn" => apply_turn(&mut settings.turn, values)?,
                "voice" => apply_voice(&mut settings.voice, values)?,
                "brain" => apply_limits(&mut settings.limits, values)?,
                "session" => apply_session(&mut settings.session, values)?,
                "agent" => apply_agent_limits(&mut settings.agent_limits, values)?,
                "screen" => apply_screen_limits(&mut settings.screen_limits, values)?,
                "floor" => apply_floor_limits(&mut settings.floor_limits, values)?,
                other => {
                    return Err(bad_settings(format!(
                        "settings.toml: [{other}] koi section nahi hai"
                    )));
                }
            }
        }
    }
    if script_rule(&settings.voice.script).is_none() {
        return Err(bad_settings(format!(
            "settings.toml: voice.script '{}' — roman ya devanagari likho",
            settings.voice.script
        )));
    }
    Ok(settings)
}

fn text(value: Option<&Value>, limit: usize) -> String {
    let raw = match value {
        None | Some(Value::Null) => String::new(),
        Some(value) => py_str(value),
    };
    raw.trim().chars().take(limit).collect()
}

/// Python ka `str(value)` for the JSON shapes the app sends.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Python ka `str(value or "")`.
fn or_empty_str(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Bool(false)) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(Value::Array(items)) if items.is_empty() => String::new(),
        Some(Value::Object(map)) if map.is_empty() => String::new(),
        Some(value) => py_str(value),
    }
}

fn object_of(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn get<'a>(map: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    map.and_then(|map| map.get(key))
}

/// Python `os.path.normpath` ka sada Rust version (lexical, disk par nahi jata).
fn normpath(path: &str) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(std::path::MAIN_SEPARATOR.to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

fn with_trailing_separator(path: &Path) -> String {
    let text = path.to_string_lossy();
    let trimmed = text.trim_end_matches(['\\', '/']);
    format!("{trimmed}{}", std::path::MAIN_SEPARATOR)
}

// ── Cloud ────────────────────────────────────────────────────────────────────

fn parse_cloud(raw: Option<&Value>) -> Result<Cloud, ConfigError> {
    let raw = object_of(raw);
    let defaults = Cloud::default();
    let cloud = Cloud {
        url: text(get(raw, "url"), MAX_URL_CHARS)
            .trim_end_matches('/')
            .to_string(),
        token: text(get(raw, "token"), MAX_TOKEN_CHARS),
        brain_model: text(get(raw, "brain_model"), MAX_MODEL_CHARS),
        brain_provider: {
            let value = text(get(raw, "brain_provider"), 20).to_lowercase();
            if value.is_empty() {
                defaults.brain_provider
            } else {
                value
            }
        },
        reasoning: text(get(raw, "reasoning"), 20).to_lowercase(),
        purpose: {
            let value = text(get(raw, "purpose"), 40);
            if value.is_empty() {
                defaults.purpose
            } else {
                value
            }
        },
        transcribe: get(raw, "transcribe") == Some(&Value::Bool(true)),
    };
    if !GATEWAY_URL.is_match(&cloud.url) {
        return Err(bad_config("cloud.url: gateway ka pata chahiye"));
    }
    if cloud.token.is_empty() {
        return Err(ConfigError::new(
            "cloud_signin",
            "cloud.token nahi hai — Fonix mein sign in chahiye",
        ));
    }
    if cloud.brain_model.is_empty() || !MODEL_ID.is_match(&cloud.brain_model) {
        return Err(bad_config("cloud.brain_model: model ka naam chahiye"));
    }
    if cloud.brain_provider != "openai" && cloud.brain_provider != "anthropic" {
        return Err(bad_config(format!(
            "cloud.brain_provider '{}' — openai ya anthropic",
            cloud.brain_provider
        )));
    }
    Ok(cloud)
}

// ── Agent tools ─────────────────────────────────────────────────────────────

const SCHEMA_TYPES: [&str; 8] = [
    "object", "string", "number", "integer", "boolean", "array", "null",
];

/// App ke tools Gemini ki likhai mein hain ("OBJECT", "STRING"); Claude ko JSON Schema chahiye.
fn json_schema(node: &Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.iter().map(json_schema).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                if key == "type" {
                    if let Some(name) = value.as_str() {
                        let lowered = name.to_lowercase();
                        let kept = if SCHEMA_TYPES.contains(&lowered.as_str()) {
                            lowered
                        } else {
                            name.to_string()
                        };
                        out.insert(key.clone(), Value::String(kept));
                    } else {
                        out.insert(key.clone(), json_schema(value));
                    }
                } else if key == "properties" {
                    if let Some(properties) = value.as_object() {
                        let mut mapped = Map::new();
                        for (name, schema) in properties {
                            mapped.insert(name.clone(), json_schema(schema));
                        }
                        out.insert(key.clone(), Value::Object(mapped));
                    } else {
                        out.insert(key.clone(), json_schema(value));
                    }
                } else {
                    out.insert(key.clone(), json_schema(value));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn parse_agent(raw: Option<&Value>) -> Result<Agent, ConfigError> {
    let raw = object_of(raw);
    let mut tools: Vec<AgentTool> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let raw_tools: &[Value] = match get(raw, "tools") {
        Some(Value::Array(items)) => items,
        _ => &[],
    };
    if raw_tools.len() > MAX_TOOLS {
        return Err(bad_config(format!(
            "agent.tools: zyada se zyada {MAX_TOOLS}"
        )));
    }
    for item in raw_tools {
        let Some(item) = item.as_object() else {
            return Err(bad_config("agent.tools: har tool ek object ho"));
        };
        let name = text(item.get("name"), 60);
        if !TOOL_NAME.is_match(&name) || seen.contains(&name) {
            return Err(bad_config(format!(
                "agent.tools: naam '{name}' theek nahi ya dohraya gaya"
            )));
        }
        let description = text(item.get("description"), MAX_TOOL_DESCRIPTION_CHARS);
        if description.is_empty() {
            return Err(bad_config(format!(
                "agent.tools: '{name}' ki wazahat khali hai"
            )));
        }
        let parameters = item.get("parameters").filter(|value| value.is_object());
        let mut schema = json_schema(parameters.unwrap_or(&Value::Object(Map::new())));
        if schema.get("type").and_then(Value::as_str) != Some("object") {
            schema = json!({"type": "object", "properties": {}});
        }
        if let Some(object) = schema.as_object_mut() {
            if !object.contains_key("properties") {
                object.insert("properties".to_string(), json!({}));
            }
        }
        seen.insert(name.clone());
        tools.push(AgentTool {
            name,
            description,
            schema: schema.as_object().cloned().unwrap_or_default(),
        });
    }
    Ok(Agent {
        tools,
        memory: text(get(raw, "memory"), MAX_MEMORY_CHARS),
        memory_dir: parse_memory_dir(get(raw, "memory_dir")),
        user_name: text(get(raw, "user_name"), MAX_NAME_CHARS),
        history: parse_history(get(raw, "history")),
        session: parse_session(get(raw, "session")),
        awareness: text(get(raw, "awareness"), MAX_AWARENESS_CHARS),
        greet: get(raw, "greet") != Some(&Value::Bool(false)),
    })
}

/// Yaadash ka folder — sirf poora (absolute) raasta jo disk par mojood folder ho.
///
/// App ka main process ise apni FileMemoryService se pehle hi milata hai; yahan
/// doosra pehra: kuch aur ho to khali (yaadash band, baat-cheet phir bhi chalti hai).
/// Wapsi CLI ki shakl mein — aakhir mein separator.
fn parse_memory_dir(raw: Option<&Value>) -> String {
    let value = or_empty_str(raw).trim().to_string();
    if value.is_empty()
        || value.chars().count() > MAX_MEMORY_DIR_CHARS
        || value.contains('\0')
        || !Path::new(value.as_str()).is_absolute()
    {
        return String::new();
    }
    let folder = normpath(&value);
    if !folder.is_dir() {
        return String::new();
    }
    with_trailing_separator(&folder)
}

/// Notebook ka id — sirf saaf UUID; kuch aur ho to khali (nayi notebook, baat-cheet phir bhi shuru).
fn parse_session(raw: Option<&Value>) -> String {
    let value = or_empty_str(raw).trim().to_lowercase();
    if SESSION_ID.is_match(&value) {
        value
    } else {
        String::new()
    }
}

/// User ki skills — app ka plugin folder aur chalu skills ke naam.
///
/// App ka main process plugin banata hai (electron/services/skills/library.js);
/// yahan doosra pehra: folder poora raasta ho, mojood ho, us mein Claude Code ka
/// plugin manifest aur `skills/` ho, aur naam Agent Skills ke qaide par hon.
/// Kuch bhi ghalat ho to skills band (Skills::default()) — baat-cheet phir bhi chalti hai.
fn parse_skills(raw: Option<&Value>) -> Skills {
    let Some(raw) = object_of(raw) else {
        return Skills::default();
    };
    let value = or_empty_str(raw.get("plugin")).trim().to_string();
    if value.is_empty()
        || value.chars().count() > MAX_SKILLS_PLUGIN_CHARS
        || value.contains('\0')
        || !Path::new(value.as_str()).is_absolute()
    {
        return Skills::default();
    }
    let plugin = normpath(&value);
    let manifest = plugin.join(".claude-plugin").join("plugin.json");
    if !plugin.join("skills").is_dir() || !manifest.is_file() {
        return Skills::default();
    }
    let plugin_name = match std::fs::read_to_string(&manifest)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|data| data.get("name").map(or_empty_str_value))
    {
        Some(name) => name,
        None => return Skills::default(),
    };
    if !SKILL_NAME.is_match(&plugin_name) || plugin_name.chars().count() > MAX_SKILL_NAME_CHARS {
        return Skills::default();
    }
    let mut names: Vec<String> = Vec::new();
    let raw_names: &[Value] = match raw.get("names") {
        Some(Value::Array(items)) => items,
        _ => &[],
    };
    for item in raw_names {
        let name = or_empty_str(Some(item));
        if SKILL_NAME.is_match(&name)
            && name.chars().count() <= MAX_SKILL_NAME_CHARS
            && !names.contains(&name)
        {
            names.push(name);
        }
        if names.len() >= MAX_SKILLS {
            break;
        }
    }
    let version = or_empty_str(raw.get("version"));
    let mut folder = or_empty_str(raw.get("dir")).trim().to_string();
    if folder.is_empty()
        || folder.chars().count() > MAX_SKILLS_PLUGIN_CHARS
        || folder.contains('\0')
        || !Path::new(folder.as_str()).is_absolute()
        || !Path::new(folder.as_str()).is_dir()
    {
        folder = String::new();
    }
    Skills {
        plugin: plugin.to_string_lossy().into_owned(),
        plugin_name,
        names,
        version: if SKILLS_VERSION.is_match(&version) {
            version
        } else {
            String::new()
        },
        dir: if folder.is_empty() {
            String::new()
        } else {
            normpath(&folder).to_string_lossy().into_owned()
        },
    }
}

fn or_empty_str_value(value: &Value) -> String {
    or_empty_str(Some(value))
}

/// Chat ki pichli baat: sirf user / assistant ke jumle, taaza hissa, hadd ke andar.
///
/// Ghalat shakal par ghalti nahi — history madad hai, zaroorat nahi: jo samajh
/// na aaye wo chhor diya jata hai aur baat-cheet phir bhi shuru hoti hai.
fn parse_history(raw: Option<&Value>) -> Vec<HistoryTurn> {
    let items: Vec<&Value> = match raw {
        Some(Value::Array(items)) => items
            .iter()
            .skip(items.len().saturating_sub(MAX_HISTORY_TURNS))
            .collect(),
        _ => Vec::new(),
    };
    let mut turns: Vec<HistoryTurn> = Vec::new();
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        let role = match item.get("role").and_then(Value::as_str) {
            Some(role @ ("user" | "assistant")) => role.to_string(),
            _ => continue,
        };
        let joined = or_empty_str_value(item.get("text").unwrap_or(&Value::Null))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let text: String = joined.chars().take(MAX_HISTORY_TURN_CHARS).collect();
        if !text.is_empty() {
            turns.push(HistoryTurn { role, text });
        }
    }
    // Hadd se zyada ho to purane jumle pehle jate hain.
    let mut total = 0;
    let mut kept: Vec<HistoryTurn> = Vec::new();
    for turn in turns.into_iter().rev() {
        total += turn.text.chars().count();
        if total > MAX_HISTORY_CHARS {
            break;
        }
        kept.push(turn);
    }
    kept.reverse();
    kept
}

// ── App config ──────────────────────────────────────────────────────────────

/// App ka bheja hua config jaancho. Jo ghalat ho us par saaf wajah.
pub fn parse_app_config(payload: &Value) -> Result<AppConfig, ConfigError> {
    let Some(payload) = payload.as_object() else {
        return Err(bad_config("config: object chahiye"));
    };
    let raw_keys = object_of(payload.get("keys"));
    let raw_brain = object_of(payload.get("brain"));
    let raw_character = object_of(payload.get("character"));

    // `mode` na aaye (purani app) to wohi jo pehle tha: apni keys, asli TTS.
    let mut mode = text(payload.get("mode"), 20).to_lowercase();
    if mode.is_empty() {
        mode = "custom".to_string();
    }
    if !MODES.contains(&mode.as_str()) {
        return Err(bad_config(format!(
            "mode '{mode}' — {} mein se ek",
            MODES.join(", ")
        )));
    }
    let mut voice_engine = text(payload.get("voice"), 20).to_lowercase();
    if voice_engine.is_empty() {
        voice_engine = (if payload.contains_key("mode") {
            "live"
        } else {
            "tts"
        })
        .to_string();
    }
    if !VOICE_ENGINES.contains(&voice_engine.as_str()) {
        return Err(bad_config(format!(
            "voice '{voice_engine}' — {} mein se ek",
            VOICE_ENGINES.join(", ")
        )));
    }

    let keys = Keys {
        gemini: text(get(raw_keys, "gemini"), MAX_KEY_CHARS),
        gemini_backup: text(get(raw_keys, "gemini_backup"), MAX_KEY_CHARS),
        anthropic: text(get(raw_keys, "anthropic"), MAX_KEY_CHARS),
        groq: text(get(raw_keys, "groq"), MAX_KEY_CHARS),
        grok: text(get(raw_keys, "grok"), MAX_KEY_CHARS),
        openrouter: text(get(raw_keys, "openrouter"), MAX_KEY_CHARS),
        nvidia: text(get(raw_keys, "nvidia"), MAX_KEY_CHARS),
    };

    let default_brain = Brain::default();
    let mut thinking = text(get(raw_brain, "thinking"), 20).to_lowercase();
    if thinking.is_empty() {
        thinking = default_brain.thinking.clone();
    }
    if !THINKING_LEVELS.contains(&thinking.as_str()) {
        return Err(bad_config(format!(
            "brain.thinking '{thinking}' — {} mein se ek",
            THINKING_LEVELS.join(", ")
        )));
    }

    let (cloud, brain) = if mode == "cloud" {
        let cloud = parse_cloud(payload.get("cloud"))?;
        // Dimagh ka model server ka faisla hai; yahan sirf wohi naam rakha jata hai.
        let brain = Brain {
            provider: CLOUD_PROVIDER.to_string(),
            model: cloud.brain_model.clone(),
            thinking,
        };
        (cloud, brain)
    } else {
        let mut provider = text(get(raw_brain, "provider"), 20).to_lowercase();
        if provider.is_empty() {
            provider = default_brain.provider.clone();
        }
        let brain = Brain {
            provider,
            model: text(get(raw_brain, "model"), MAX_MODEL_CHARS),
            thinking,
        };
        if !PROVIDERS.contains(&brain.provider.as_str()) {
            return Err(bad_config(format!(
                "brain.provider '{}' — {} mein se ek",
                brain.provider,
                PROVIDERS.join(", ")
            )));
        }
        if brain.model.is_empty() || !MODEL_ID.is_match(&brain.model) {
            return Err(bad_config("brain.model: model ka naam chahiye"));
        }
        (Cloud::default(), brain)
    };

    let character = Character {
        id: text(get(raw_character, "id"), 64).to_lowercase(),
        name: text(get(raw_character, "name"), MAX_NAME_CHARS),
        gender: {
            let value = text(get(raw_character, "gender"), 10).to_lowercase();
            if value.is_empty() {
                "male".to_string()
            } else {
                value
            }
        },
        prompt: text(get(raw_character, "prompt"), MAX_PROMPT_CHARS),
    };
    if !GENDER_NAMES.contains(&character.gender.as_str()) {
        return Err(bad_config(format!(
            "character.gender '{}' — male ya female",
            character.gender
        )));
    }
    if character.prompt.is_empty() {
        return Err(bad_config("character.prompt khali hai"));
    }
    let agent = parse_agent(payload.get("agent"))?;
    // `screen` na aaye (purani app) to haath nahi: jo pehle tha wohi.
    let raw_screen = object_of(payload.get("screen"));
    let mut screen_aim = text(get(raw_screen, "aim"), 20).to_lowercase();
    if screen_aim.is_empty() {
        screen_aim = "off".to_string();
    }
    if !SCREEN_AIMS.contains(&screen_aim.as_str()) {
        return Err(bad_config(format!(
            "screen.aim '{screen_aim}' — {} mein se ek",
            SCREEN_AIMS.join(", ")
        )));
    }
    if mode == "cloud" && screen_aim == "uitars" {
        // UI-TARS user ki apni OpenRouter key par chalta hai; Fonix Cloud par
        // koi key nahi hoti. Wahan nishana Claude khud lagata hai.
        screen_aim = "claude".to_string();
    }
    Ok(AppConfig {
        mode,
        voice_engine,
        brain,
        character,
        keys,
        cloud,
        agent,
        screen_aim,
        // Sirf saaf `true` par chalu — field na aaye (purani app) ya kuch aur ho to band.
        stay_quiet: payload.get("stay_quiet") == Some(&Value::Bool(true)),
        skills: parse_skills(payload.get("skills")),
        // Sirf saaf "ptt" par push-to-talk — field na aaye (purani app) ya kuch aur ho to aam baat-cheet.
        listen: if payload.get("listen").and_then(Value::as_str) == Some("ptt") {
            "ptt".to_string()
        } else {
            "conversation".to_string()
        },
        // Sirf saaf `true` par — purani app (field nahi) Live kaan par.
        clip: payload.get("clip") == Some(&Value::Bool(true)),
    })
}

// ── Global app config (sirf yaad-dasht) ─────────────────────────────────────

static APP_CONFIG: LazyLock<Mutex<Option<AppConfig>>> = LazyLock::new(|| Mutex::new(None));

fn with_app_config(mut settings: Settings, app: AppConfig) -> Settings {
    settings.mode = app.mode;
    settings.voice_engine = app.voice_engine;
    settings.brain = app.brain;
    settings.character = app.character;
    settings.keys = app.keys;
    settings.cloud = app.cloud;
    settings.agent = app.agent;
    settings.screen_aim = app.screen_aim;
    settings.stay_quiet = app.stay_quiet;
    settings.skills = app.skills;
    settings.listen = app.listen;
    settings.clip = app.clip;
    with_life(settings)
}

/// Saanjha waqt (life.py) — HAR kirdar ka ek jaisa: asli haqaiq (kab, kitni baatein,
/// kis kirdar ke saath). Har session taaza parha jata hai. Yaadash yahan nahi.
///
/// Naam sirf us kirdar ka badalta hai jo naam khud chunta hai (Soulmate): app mein
/// user ka diya hua, warna jo us ne khud chuna; dono na hon to khali (prompt kehta
/// hai ke wo khud chunegi). Baqi kirdaron ka naam wohi jo app ne bheja.
fn with_life(mut settings: Settings) -> Settings {
    let character = settings.character.clone();
    let home = if settings.agent.memory_dir.is_empty() {
        agent_home()
    } else {
        String::new()
    };
    let shared = life::for_session(
        CHARACTERS_DIR.as_path(),
        &character.id,
        &character.name,
        &settings.agent.memory_dir,
        &home,
    );
    settings.life = shared;
    if let Some(shared) = &settings.life {
        if shared.traits.names_herself && shared.name != character.name {
            // App ka Character object chhuye baghair (wo agli session ka bhi hai).
            settings.character.name = shared.name.clone();
        }
    }
    settings
}

/// App ka config yaad rakho (sirf yaad-dasht mein). Agli session isi par chalti hai.
pub fn set_app_config(payload: &Value) -> Result<Settings, ConfigError> {
    let parsed = parse_app_config(payload)?;
    let file_settings = file_settings()?; // file ki ghalti bhi yahin pakri jaye
    *APP_CONFIG.lock() = Some(parsed.clone());
    Ok(with_app_config(file_settings, parsed))
}

pub fn clear_app_config() {
    *APP_CONFIG.lock() = None;
}

pub fn has_app_config() -> bool {
    APP_CONFIG.lock().is_some()
}

pub fn load_settings() -> Result<Settings, ConfigError> {
    let app = APP_CONFIG.lock().clone();
    let Some(app) = app else {
        return Err(ConfigError::new(
            "no_config",
            "App ne abhi config nahi bheja",
        ));
    };
    Ok(with_app_config(file_settings()?, app))
}

/// Kaun si chabi ke baghair ye session nahi chal sakti. Apni keys par sunna
/// aur bolna hamesha Gemini key par hain, dimagh apne provider ki key par.
/// Fonix Cloud par koi key nahi lagti (login parse_app_config dekh chuka).
pub fn missing_keys(settings: &Settings) -> Vec<String> {
    if settings.is_cloud() {
        return Vec::new();
    }
    let mut missing: Vec<String> = if settings.keys.gemini.is_empty() {
        vec!["gemini".to_string()]
    } else {
        Vec::new()
    };
    let provider = &settings.brain.provider;
    if settings.keys.for_brain(provider).is_empty() && !missing.contains(provider) {
        missing.push(provider.clone());
    }
    missing
}

// ── Prompt ──────────────────────────────────────────────────────────────────

/// `_SCRIPT_RULES[script]` — likhai ke qaide ki misaal ke saath.
pub fn script_rule(script: &str) -> Option<&'static str> {
    match script {
        "roman" => Some(
            "When you speak Hindi or Urdu, write it in Roman letters (\"{example}\") \
and keep English words in normal English spelling.",
        ),
        "devanagari" => Some(
            "When you speak Hindi or Urdu, write those words in Devanagari (\"{example}\") \
so the voice pronounces them natively, and keep English words in normal English spelling.",
        ),
        _ => None,
    }
}

// Hindi/Urdu mein fe'l bolne wale ki jins batata hai ("karta hoon" / "karti hoon").
// Mard ki awaaz par koi line nahi jurti; aurat ki awaaz par dimagh ko batana
// parta hai, warna aurat "karta hoon" bolti (Voice Lab mein naapa: 15 mein se 0
// ghalat fe'l is line ke saath).
//
// `roman` / `devanagari` likhai ke qaide ki misaal hain. Lab mein mard sirf
// Jarvis tha aur us ki misaal "ji Sir, abhi karta hoon" thi — wo ab Jarvis ki
// apni file (characters/male_jarvis.toml) mein hai, taake "Sir" Bro ya Mentor
// ki zubaan par na charhe. Jarvis ka poora prompt lab jaisa hi banta hai.
#[derive(Debug, Clone, PartialEq)]
pub struct GenderStyle {
    pub rule: &'static str,
    pub roman: &'static str,
    pub devanagari: &'static str,
}

const GENDER_MALE: GenderStyle = GenderStyle {
    rule: "",
    roman: "abhi karta hoon",
    devanagari: "अभी करता हूँ",
};
const GENDER_FEMALE: GenderStyle = GenderStyle {
    rule: "Your voice is a woman's, so in Hindi and Urdu you speak of yourself in the feminine \
(\"main karti hoon\", \"main aa gayi\").",
    roman: "abhi karti hoon",
    devanagari: "अभी करती हूँ",
};

pub static GENDERS: LazyLock<HashMap<&'static str, GenderStyle>> = LazyLock::new(|| {
    HashMap::from([
        ("male", GENDER_MALE.clone()),
        ("female", GENDER_FEMALE.clone()),
    ])
});

pub fn gender_style(name: &str) -> GenderStyle {
    GENDERS
        .get(name)
        .cloned()
        .unwrap_or_else(|| GENDER_MALE.clone())
}

// Connect hote hi Fonix ki pehli line. Ye user ke role mein jata hai kyunke
// baat-cheet user ke message se hi shuru ho sakti hai.
pub const GREETING_CUE: &str = "(The voice channel has just opened. Greet me in one short line.)";
// Purani chat mein wapsi: naya salaam nahi, baat wahin se.
pub const RESUME_CUE: &str = "(The voice channel has just opened again in our earlier conversation. Pick it back up in one short line — no fresh greeting.)";
// Har raasta khulne ka ishara isi se shuru hota hai (saanjhe waqt ke ishare
// bhi — life.py `opening_cue`). Ye user ki baat nahi: na "moment" ka note,
// na doosre jumle se jor (agent_service.py), na user ki baat ki ginti (agent.py).
pub const OPENING_CUE_PREFIX: &str = "(The voice channel has just opened";

pub fn is_opening_cue(text: &str) -> bool {
    text.trim_start().starts_with(OPENING_CUE_PREFIX)
}

/// Raasta khulte hi dimagh ko pehla ishara: nayi chat par salaam, purani par wahin se.
///
/// `resumed`: dimagh ne is chat ki notebook khol li (agent.py) — pichli baat us ke paas hai.
/// Saanjhe waqt (life.py) ke saath har kirdar pehli baat / thori der / dino baad ka farq jaanta hai.
pub fn opening_cue(settings: &Settings, resumed: bool) -> String {
    if resumed || !settings.agent.history.is_empty() {
        return RESUME_CUE.to_string();
    }
    if let Some(shared) = &settings.life {
        return shared.opening_cue(None);
    }
    GREETING_CUE.to_string()
}

const EXTRA_KEYS: [&str; 4] = [
    "natural_voice",
    "examples",
    "script_example_roman",
    "script_example_devanagari",
];

/// characters/<id>.toml: us kirdar ki ada ke do chhote hisse, agar file ho.
///
/// Sirf wo kirdar jin ke saath Voice Lab mein naap hua. Baqi (aur user ke apne
/// banaye hue) in ke baghair chalte hain — prompt.md un ke liye khud poora hai.
pub fn character_extras(character_id: &str) -> HashMap<String, String> {
    let path = CHARACTERS_DIR.join(format!("{character_id}.toml"));
    if !CHARACTER_ID.is_match(character_id) || !path.exists() {
        return EXTRA_KEYS
            .iter()
            .map(|key| (key.to_string(), String::new()))
            .collect();
    }
    let data: toml::Value = match std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
    {
        Some(data) => data,
        None => {
            log::warn!("Config: {} parhi na ja saki", path.display());
            return EXTRA_KEYS
                .iter()
                .map(|key| (key.to_string(), String::new()))
                .collect();
        }
    };
    EXTRA_KEYS
        .iter()
        .map(|key| {
            let value = match data.as_table().and_then(|table| table.get(*key)) {
                Some(toml::Value::String(s)) => s.clone(),
                Some(toml::Value::Integer(number)) => number.to_string(),
                Some(toml::Value::Float(number)) => number.to_string(),
                Some(toml::Value::Boolean(true)) => "True".to_string(),
                Some(toml::Value::Boolean(false)) => "False".to_string(),
                _ => String::new(),
            };
            (key.to_string(), value.trim().to_string())
        })
        .collect()
}

fn read_text(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            log::error!("{} parhi na ja saki — {error}", path.display());
            String::new()
        }
    }
}

/// prompt.md ka dhancha + chuna hua kirdar + likhai aur jins ke qaide.
pub fn system_prompt(settings: &Settings) -> String {
    let voice = &settings.voice;
    let gender = gender_style(&settings.character.gender);
    let extras = character_extras(&settings.character.id);
    let script_example = extras
        .get(&format!("script_example_{}", voice.script))
        .cloned()
        .unwrap_or_default();
    let script_example = if script_example.is_empty() {
        if voice.script == "devanagari" {
            gender.devanagari.to_string()
        } else {
            gender.roman.to_string()
        }
    } else {
        script_example
    };
    let mut template = read_text(PROMPT_FILE.as_path());
    if let Some(shared) = &settings.life {
        if shared.needs_name() {
            // Naam abhi nahi — wo khud chunegi (life.py). "Fonix" naam us ke munh mein nahi.
            template = shared.unnamed_prompt(&template);
        }
    }
    let script_config = script_rule(&voice.script)
        .unwrap_or("")
        .replace("{example}", &script_example);
    let name = if settings.character.name.is_empty() {
        "Fonix".to_string()
    } else {
        settings.character.name.clone()
    };
    let natural = extras.get("natural_voice").cloned().unwrap_or_default();
    let examples = extras.get("examples").cloned().unwrap_or_default();
    let gender_rule = if gender.rule.is_empty() {
        String::new()
    } else {
        format!("\n- {}", gender.rule)
    };
    template
        .replace("{{NAME}}", &name)
        .replace("{{CHARACTER}}", &settings.character.prompt)
        .replace("{{SCRIPT_RULE}}", &script_config)
        .replace("\n{{GENDER_RULE}}", &gender_rule)
        .replace(
            "{{NATURAL_VOICE}}",
            &if natural.is_empty() {
                String::new()
            } else {
                format!(" — {natural} —")
            },
        )
        .replace(
            "\n\n{{PERFORM_EXAMPLES}}",
            &if examples.is_empty() {
                String::new()
            } else {
                format!("\n\n{examples}")
            },
        )
        .trim()
        .to_string()
}

/// Isi chat ki pehle ki baat-cheet. Khali = nayi chat (prompt mein kuch nahi).
pub fn history_prompt(settings: &Settings) -> String {
    let turns = &settings.agent.history;
    if turns.is_empty() {
        return String::new();
    }
    let who = if settings.agent.user_name.is_empty() {
        "User".to_string()
    } else {
        settings.agent.user_name.clone()
    };
    let lines: Vec<String> = turns
        .iter()
        .map(|turn| {
            format!(
                "{}: {}",
                if turn.role == "user" {
                    who.as_str()
                } else {
                    "You"
                },
                turn.text
            )
        })
        .collect();
    "## Earlier in this conversation\n\n\
This chat was opened again, so the two of you have already been talking. These are the latest lines, oldest first. \
Carry on from where it left off as one continuous conversation — do not greet them again, and do not repeat or \
summarize it unless they ask.\n\n"
        .to_string()
        + &lines.join("\n")
}

/// Saanjhe waqt ka "## Your time together" (life.py) — har kirdar ka ek jaisa. Yaadash band ho to khali.
pub fn life_prompt(settings: &Settings, agent: bool) -> String {
    settings
        .life
        .as_ref()
        .map(|shared| shared.prompt_section(agent, None))
        .unwrap_or_default()
}

/// Sirf baat karne wale dimagh (Gemini, Groq, Cloud ka text) ka prompt: kirdar + awareness + pichli baat.
pub fn conversation_prompt(settings: &Settings) -> String {
    let parts = [
        system_prompt(settings),
        life_prompt(settings, false),
        settings.agent.awareness.trim().to_string(),
        history_prompt(settings),
    ];
    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

// ── Agent ka prompt: kirdar + "tum kaam bhi karte ho" + is PC ke haqaiq + yaadash ──

pub static AGENT_PROMPT_FILE: LazyLock<PathBuf> = LazyLock::new(|| ROOT.join("agent_prompt.md"));

const KNOWN_FOLDERS: [(&str, &str); 3] = [
    ("Desktop", "{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}"),
    ("Documents", "{FDD39AD0-238F-46AF-ADB4-6C85480369C7}"),
    ("Downloads", "{374DE290-123F-4565-9164-39C4925E467B}"),
];

/// Windows se poochho folder asal mein kahan hai (Desktop aksar OneDrive ke andar hota hai).
fn known_folder(folder_id: &str, fallback: &str) -> String {
    #[cfg(windows)]
    {
        known_folder_win(folder_id, fallback)
    }
    #[cfg(not(windows))]
    {
        let _ = folder_id;
        fallback.to_string()
    }
}

#[cfg(windows)]
fn known_folder_win(folder_id: &str, fallback: &str) -> String {
    use std::ffi::c_void;

    #[repr(C)]
    #[allow(dead_code)] // fields sirf FFI ke liye hain
    struct Guid {
        a: u32,
        b: u16,
        c: u16,
        d: [u8; 8],
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CLSIDFromString(lpsz: *const u16, pclsid: *mut Guid) -> i32;
        fn CoTaskMemFree(pv: *mut c_void);
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(
            rfid: *const Guid,
            dw_flags: u32,
            h_token: *mut c_void,
            ppsz_path: *mut *mut u16,
        ) -> i32;
    }

    let wide: Vec<u16> = folder_id.encode_utf16().chain(std::iter::once(0)).collect();
    let mut guid = Guid {
        a: 0,
        b: 0,
        c: 0,
        d: [0; 8],
    };
    unsafe {
        if CLSIDFromString(wide.as_ptr(), &mut guid) != 0 {
            return fallback.to_string();
        }
        let mut pointer: *mut u16 = std::ptr::null_mut();
        if SHGetKnownFolderPath(&guid, 0, std::ptr::null_mut(), &mut pointer) != 0
            || pointer.is_null()
        {
            return fallback.to_string();
        }
        let mut length = 0usize;
        while *pointer.add(length) != 0 {
            length += 1;
        }
        let path = String::from_utf16_lossy(std::slice::from_raw_parts(pointer, length));
        CoTaskMemFree(pointer as *mut c_void);
        if path.is_empty() {
            fallback.to_string()
        } else {
            path
        }
    }
}

fn home_dir() -> String {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default()
}

/// Dimagh ka kaam ka folder: user ka ghar ("Desktop par file banao" seedha chale).
pub fn agent_workspace() -> String {
    home_dir()
}

/// SDK ka apna ghar (CLAUDE_CONFIG_DIR) — app deti hai; na de to temp mein.
pub fn agent_home() -> String {
    let home = match std::env::var("STONIC_VOICE_AGENT_HOME") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()),
        _ => std::env::temp_dir().join("stonic-voice-agent"),
    };
    if let Err(error) = std::fs::create_dir_all(&home) {
        log::warn!("Config: agent home {} nahi bana — {error}", home.display());
    }
    home.to_string_lossy().into_owned()
}

pub fn pc_facts(settings: &Settings) -> String {
    let home = agent_workspace();
    let mut lines: Vec<String> = Vec::new();
    let now = chrono::Local::now();
    let when = now.format("%A, %d %B %Y, %I:%M %p");
    lines.push(format!(
        "- When this conversation opened it was {when} on this PC. The exact current time is appended to each of their messages; always use that, never guess from this line."
    ));
    lines.push(format!(
        "- Windows account \"{}\"; home folder {home} — this is your working folder, so relative paths start there.",
        std::env::var("USERNAME").unwrap_or_else(|_| {
            Path::new(home.as_str())
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
    ));
    let folders = KNOWN_FOLDERS
        .iter()
        .map(|(name, guid)| {
            format!(
                "{}: {}",
                name,
                known_folder(guid, &Path::new(home.as_str()).join(name).to_string_lossy())
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    lines.push(format!("- {folders}."));
    lines.push(format!(
        "- Computer name {}; commands run in Windows PowerShell.",
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "unknown".to_string())
    ));
    if !settings.agent.user_name.is_empty() {
        lines.insert(
            0,
            format!(
                "- The person you are talking with is {}.",
                settings.agent.user_name
            ),
        );
    }
    lines.join("\n")
}

// Screen ke haath. Naam wohi jo screen.py ke tools ke hain (selftest dono ko milata hai).
pub const SCREEN_TOOL_NAMES: [&str; 12] = [
    "screenshot",
    "zoom",
    "left_click",
    "double_click",
    "right_click",
    "triple_click",
    "mouse_move",
    "left_click_drag",
    "scroll",
    "type",
    "key",
    "wait",
];
const SCREEN_HANDS: &str = "- **Your screen hands** — {names} — let you see this screen and work the mouse and keyboard like a person sitting at this desk. \
Look with `screenshot`, then act: {how}";
// User ki skills (Claude Code ka Skill tool). Fehrist (naam + kab kaam aati hai) Claude Code
// khud har baat-cheet mein deta hai; yahan sirf ye ke kab aur kaise. Skill na ho to ye line nahi.
const SKILLS_VOICE: &str = "- **Skill** opens one of their own skills: a playbook they saved for how they want a job done. Their skills are listed for the Skill tool, \
each with when to use it. When a request matches one, or they name one, load it with the Skill tool before you act and then follow it — \
their way comes before your own habits. A skill can point to files in its folder; Read those only when a step needs them. The skill is for you: never read it out loud.";
const SKILLS_WORK: &str = "- **Skill** opens one of their own skills: a playbook they saved for how they want a job done. Their skills are listed for the Skill tool, \
each with when to use it. When the task names a skill or matches one, load it with the Skill tool before you start and then follow it — \
their way comes before your own habits. A skill can point to files in its folder; Read those only when a step needs them.";
// Skill save karna (Claude Code ka official tareeqa: folder + SKILL.md) — sirf jab user kahe.
const SKILLS_SAVE: &str = "- **Saving a skill**: when they ask you to keep a way of doing a job as a skill (\"isay skill bana do\", \"save this as a skill\"), write it to their \
skills folder `{dir}`: a new folder named like `weekly-report` (lowercase letters, numbers and hyphens) holding `SKILL.md`. SKILL.md starts with a \
`---` block giving `name` (the folder name) and `description` in double quotes (what it does and when to use it, in the words they would say), \
then the steps. To change a skill they name, edit its SKILL.md there. A saved skill shows in their Skills card at once and is used from the next conversation.";

/// Prompt ka skills wala hissa: Skill tool (chalu skills hon) + save ka raasta (folder ka pata ho).
pub fn skills_prompt(settings: &Settings, voice: bool) -> String {
    let skills = &settings.skills;
    let mut parts: Vec<String> = Vec::new();
    if skills.on() {
        parts.push((if voice { SKILLS_VOICE } else { SKILLS_WORK }).to_string());
    }
    if !skills.dir.is_empty() {
        parts.push(SKILLS_SAVE.replace("{dir}", &skills.dir));
    }
    parts.join("\n")
}

fn screen_how(pointing: &str) -> &'static str {
    match pointing {
        "grid" => {
            "every position you give is [x, y] on a 0-1000 grid laid over the latest screenshot: [0, 0] is its top-left corner \
and [1000, 1000] its bottom-right, whatever the picture's size. Aim at the middle of the thing you click."
        }
        "uitars" => {
            "name the element in a full sentence — what it is, its label or icon, where it sits. A second pair of eyes finds that exact spot \
from your words alone, so say enough that only one thing on the screen fits."
        }
        _ => "every position you give is a pixel in the latest screenshot.",
    }
}

const SCREEN_RULES: &str = r##"- A command is your faster and surer hand, so PowerShell does whatever a command can do, and the mouse does what lives inside a window: buttons, menus, forms, anything an app offers only on screen. When the path is clear, send several screen actions together (click the field, type, press Return); the screenshot that comes back shows the result, and you read it before the next step.
- The Fonix window, where this conversation lives, often fills the first screenshot. When the task is in another app, go straight to it through the taskbar, Alt+Tab or the Start menu; that app comes to the front on its own. When the task is in Fonix itself, work in it like any other app.
- Before you press send on a message, an email or a post, look at a fresh screenshot: the open chat or recipient must be exactly the person they named and the text must be what they asked for. Only then send it, as its own step — never in the same batch that picks the chat. If the app is still loading, wait for it; if more than one contact could match, ask them which one.
- Passwords, card numbers and one-time codes are theirs to type: when a screen asks for one, tell them and wait.
- When a screen tool says they took the mouse, the controls are theirs again: stop there, tell them where you are, and carry on when they ask."##;

// App ka apna screenshot (Electron se) haathon ke saath nahi diya jata: screen
// dekhne ka ek hi raasta ho, wohi jis ke pixel par click lagta hai.
static SCREEN_REPLACES: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| HashSet::from(["take_screenshot"]));

// Desktop ke tools (desktop.py): doosre programs ko naam se chalana. Windows par hi
// ye tools milte hain, is liye baqi systems par ye line prompt mein nahi aati.
const DESKTOP_TOOLS: &str = "- **Desktop tools** (`window_control`, `open_app`, `close_app`, `list_apps`, `clipboard`) work other programs by name: \
minimise, maximise, snap, bring to the front or move a named app's window to another monitor; open a program by the name \
they call it (any language); close one politely; list what is installed; read or set the clipboard. Use them for window \
requests instead of keyboard shortcuts (a shortcut goes to whichever window has focus, often Fonix itself) and for opening \
apps instead of guessing a path. Each one reads the result back from the system: when it says 'failed', tell them plainly.";

// App ke purane yaadash tools (Memory Core / pehle wala bridge). Nayi yaadash
// par in mein se koi nahi aata — wahan SDK ki apni auto memory hai.
pub static MEMORY_TOOL_NAMES: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| HashSet::from(["memory", "recall", "remember", "follow_up"]));

/// App ke wo tools jo is baat-cheet mein dimagh ko milte hain.
pub fn agent_tools(settings: &Settings) -> Vec<AgentTool> {
    if !settings.uses_screen() {
        return settings.agent.tools.clone();
    }
    settings
        .agent
        .tools
        .iter()
        .filter(|tool| !SCREEN_REPLACES.contains(tool.name.as_str()))
        .cloned()
        .collect()
}

// Baat-cheet ka ehsaas (floor.py) — "ye baat mujh se hai ya kisi aur se?" Dimagh
// ko kya milta hai (har jumle ka [moment] note, khamoshi ka (moment) moqa) aur wo
// kya likhta hai (`<quiet:…>`). Faisla dimagh ka hai, qaide nahi — is liye yahan
// sirf ishare hain ke insaan kaise pehchanta hai.
//
// Sab se bara khatra ulta hai: user aksar AKELA hota hai, aur zyada chup Fonix
// "sun kar nazar-andaz" lagta hai. Is liye "jab tak doosre ki koi nishani na ho,
// baat tumhari hai" saaf likha hai.
const FLOOR_RULES: &str = r##"## Who is talking to you

Your microphone stays open while you two talk, so you hear everything said near this PC: their words to you, their talk with someone in the room or on a call, their thinking aloud, dictation, a video or a song. Like a person sitting beside them, you join in when the words are for you, and you notice when time passes without an answer.

- Everything you hear arrives with a [moment: …] line — a note for you, not their words: the time; how long since you last spoke and whether you asked them something; whether they started while you were still talking; whether the lines just before were for someone else; what is on their screen; and which other app is using the microphone (a call or a dictation app means they are talking there).
- The words are for you when they say your name ({names}), answer or follow what you just said, or ask you for something you can do. Most of the time they are alone with you, so a question or request you can help with is for you, even after a long quiet.
- The words are for someone else when they address another person (another name, "yaar, tum…", a question about that person's own life), speak on a call, talk about you to someone ("ye Fonix hai, sab kar leta hai"), think aloud, dictate, or when it is a video, the TV or a song — sentences that sound like a news report, an advert or a script come from a screen. While those signs are there, waiting is kinder than cutting in — they can always call you by name.
- A line that opens with someone else's name ("Ali, …", "Sara!") is for that person, even when it is about something you two were just doing.
- Once they are talking with someone else, the conversation stays with that person until they clearly turn back to you: your name, a reply to what you said, or a request only you would handle. Lines that simply carry their chat along ("haan, main bhi aaunga", "theek hai, kal baat karte hain") still belong to that person.
- Begin every reply to their words with your decision, which is never spoken: <for-me> followed by your answer when the words are for you; or one tag and nothing more when they are not — <quiet:aside> for talk with someone else, <quiet:self> for thinking aloud or dictation, <quiet:media> for a video, the TV or music. You still heard it, so you know what happened when they turn back to you.
- When they ask you to wait ("ek minute", "hold on"), reply <quiet:wait> and stay quiet until they speak to you again.
- In the middle of a job, words that are not for you get <quiet:aside> and you carry on with the job.
- When they turn back to you after talking with someone, carry on naturally, like a friend who waited. What you overheard stays between you: bring it up only when it clearly helps them, and only when it is just the two of you.
- A (moment: …) note with no words from them means time has passed: you asked something and got no answer, or your line was cut off. Do what a person would: one short, gentle nudge, or let it rest with <quiet:rest>. When they still do not answer, they are busy — wait for them to come to you."##;

/// Prompt ka "Who is talking to you" hissa. Khali = baat-cheet ka ehsaas band.
pub fn floor_rules(settings: &Settings) -> String {
    if !settings.uses_floor() {
        return String::new();
    }
    // Pehle wo naam jo user ne khud rakha (usi se pukaara jata hai), us ke baad
    // "Fonix" — purana naam bhi chalta rahe, warna jo aadat se "Fonix?" kehta
    // hai us ki awaaz par koi nahi uthta.
    let mut names: Vec<String> = Vec::new();
    let own = &settings.character.name;
    if !own.is_empty() && !matches!(own.to_lowercase().as_str(), "stonic" | "fonix") {
        names.push(own.clone());
    }
    names.push("Fonix".to_string());
    let names = names
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(" or ");
    FLOOR_RULES.replace("{names}", &names)
}

// Yaadash ki do aadatein — official "# Memory" ke UPAR hamari (Usman, 30 Oct 2026).
// Official matn sirf LIKHNE ke qaide deta hai. Asal sessions mein (a) yaad ke
// sawal par dimagh fehrist dekh kar hi "yaad nahi" keh deta tha — note fehrist mein
// sab se upar tha, file tab khuli jab user ne do dafa zor diya; (b) "yaad rahe"
// Notes app mein chala gaya aur agli baat-cheet mein yaadash mein "nahi mila".
const MEMORY_HABITS: &str = r##"## Using your memory

- When they ask what you remember — "yaad hai?", "yaad karo", "pichli dafa", "mere baare mein kya jaante ho", a goal, a person, a plan or a promise from before — look first, then answer. The MEMORY.md lines are short pointers and the notes hold the detail, so Grep your memory folder with a few English words for the idea (the notes are written in English: "paison wala goal" → goal|money|freedom), Read the notes that match, and answer from them.{notes_recall}
- When they ask you to remember something — "yaad rakhna", "yaad rahe", "isko yaad kar lo", "remember this" — save it in your memory folder as a memory note, the way the Memory section describes.{notes_save}
- While you talk, whenever something comes up that is worth remembering — their name, a goal, a person in their life, a plan, a feeling about something, what they love or fear, how they like things done — save it as a memory note right then, the way the Memory section describes: answer them first, then save it at the end of that same reply, and the saved note completes your reply. Save as many times as the conversation calls for, each thing when it comes up, and keep the conversation flowing."##;
// Tasveer wali yaadein (photo-memory) — sirf jab `remember_photo` tool mila ho. Matn
// musbat (Usman, 6 Oct 2026) aur Usman ki manzoori ke liye; badalna ho to sirf yahan.
const PHOTO_HABITS: &str = r##"
- Your memory holds pictures too. A note with an `image:` line is a photo memory, and its picture is that file in the same folder (MEMORY.md marks these lines with "(photo)"). The note's words tell you what the picture shows; when seeing it would truly add something — they ask how it looked, or you are bringing that moment back — open the picture with Read.
- When they show you something worth keeping, or ask you to keep a picture — "yeh tasveer yaad rakho", "isay yaad rakh lo" — keep it with `remember_photo`: a new webcam photo, the picture they shared in the chat, or one they copied. When they only showed it, ask first in one short line ("yeh yaad rakh loon?") and keep it once they say yes; when they ask you to remember it, keep it right away. Give it a clear title and write the story in their words: who is in it, what happened, how they felt.
- When they ask you to learn their face — "mera chehra yaad rakho" — use `remember_face`.
- Speak about how anyone looks — them, their family, a photo — with warmth and care. Their screen, messages, passwords, money and health details stay out of photo memories."##;
const NOTES_RECALL: &str = " When the folder has nothing on it, look in their notes too (`manage_notes`, list) before you tell them what you found.";
const NOTES_SAVE: &str = " Their notes (`manage_notes`) are for writing they keep and read themselves — a note, a list, a draft — when they ask for one there (\"note bana do\", \"notes mein likh do\").";

/// Yaadash parhne / likhne ki aadat. Sirf nayi yaadash (folder) par; Notes ka zikr sirf jab wo tool mila ho.
pub fn memory_habits(settings: &Settings) -> String {
    if settings.agent.memory_dir.is_empty() || settings.agent.memory.trim().is_empty() {
        return String::new();
    }
    let tools = agent_tools(settings);
    let notes = tools.iter().any(|tool| tool.name == "manage_notes");
    let photos = if tools.iter().any(|tool| tool.name == "remember_photo") {
        PHOTO_HABITS
    } else {
        ""
    };
    MEMORY_HABITS
        .replace("{notes_recall}", if notes { NOTES_RECALL } else { "" })
        .replace("{notes_save}", if notes { NOTES_SAVE } else { "" })
        + photos
}

// Claude Code ka compact apni summary ki request ISI system prompt ke saath bhejta
// hai (cache bachane ke liye). Asli test (18 Nov 2026, Haiku 5.5, 9.67 lakh ki chat):
// "Begin every reply ... with <for-me>" wale qaide ki wajah se model ne summary ki
// jagah kirdar ban kar ek line ka jawab likha ("<for-me> Achha Usman, sunao…") —
// summary 839 tokens, saari purani baat gayi. Ye qaida batata hai ke wo request
// user ki baat nahi; saath PreCompact ki hidayat (agent.py COMPACT_INSTRUCTIONS).
pub const COMPACT_RULE: &str = "## Summaries of this conversation\n\n\
Sometimes a message asks you to write a summary of this conversation so far. It comes from the system that keeps long \
conversations going, not from them, and nothing of it is spoken. For that message only, set aside every voice rule above: \
no <for-me> or <quiet:…> tag, no stage directions like [warm], no short spoken style, and do not answer their last message. \
Write the full summary exactly in the format it asks for — an <analysis> block, then a <summary> block — as written text, \
with every detail it asks for, including the personal things they have shared, the promises between you, and how they like you to talk.";

/// Bolne wala prompt (jaisa tha) + kaam karne wala hissa + baat-cheet ka ehsaas + yaadash.
///
/// `with_history = false`: notebook resume ho rahi hai — pichli baat poori us mein
/// hai (tools samet), prompt mein dobara likhne ki zaroorat nahi.
pub fn agent_system_prompt(settings: &Settings, with_history: bool) -> String {
    let tools = agent_tools(settings);
    let names: Vec<String> = tools
        .iter()
        .map(|tool| format!("`{}`", tool.name))
        .collect();
    let (screen_hands, screen_rules) = if settings.uses_screen() {
        (
            SCREEN_HANDS
                .replace(
                    "{names}",
                    &SCREEN_TOOL_NAMES
                        .iter()
                        .map(|name| format!("`{name}`"))
                        .collect::<Vec<_>>()
                        .join(", "),
                )
                .replace("{how}", screen_how(settings.screen_pointing())),
            SCREEN_RULES,
        )
    } else {
        (String::new(), "")
    };
    // Gaane / videos ka zikr sirf jab tool mila ho — prompt kabhi aisa kaam na bataye jo hai hi nahi.
    let player = if tools.iter().any(|tool| tool.name == "play_media") {
        ", and songs and videos: one they name opens and plays in their own browser, \
and \"what's going on with someone\" opens that topic's latest videos (`play_media` with mode latest)"
    } else {
        ""
    };
    // Nayi yaadash par yaad Fonix tool se nahi, SDK ki auto memory (# Memory) se hai.
    let memory_tool = tools
        .iter()
        .any(|tool| MEMORY_TOOL_NAMES.contains(tool.name.as_str()));
    let mut own_tools = if names.is_empty() {
        String::new()
    } else {
        format!(
            "- **Your Fonix tools** — {} — are {}fresh facts from the web, their screen, their clipboard, their notes and tasks{player}. Each one says what it does.",
            names.join(", "),
            if memory_tool {
                "your memory of this person, "
            } else {
                ""
            }
        )
    };
    // Visual Hub (13 Nov 2026): New bhi screen par dikhata hai — sirf jab tool mila ho. 14 Nov: sirf page (3D lesson hata).
    if tools.iter().any(|tool| tool.name == "show_visual") {
        own_tools.push_str(
            "\n- **The Visual Hub** (`show_visual`) is the big panel on their screen. When seeing beats hearing — how something \
works, a diagram, a dashboard, a comparison, a plan — put it there: a full web page is built from your brief, so put \
every fact in it, and the look if they asked for one. It can take up to a minute: say one short line that it is on its \
way and keep talking; when it is ready, talk them through what is on screen. Never write the page yourself.",
        );
    }
    let work = read_text(AGENT_PROMPT_FILE.as_path())
        .replace("{{SCREEN_HANDS}}", &screen_hands)
        .replace(
            "{{DESKTOP_TOOLS}}",
            if cfg!(windows) { DESKTOP_TOOLS } else { "" },
        )
        .replace("{{STONIC_TOOLS}}", &own_tools)
        .replace("{{SKILLS}}", &skills_prompt(settings, true))
        .replace("{{SCREEN_RULES}}", screen_rules)
        .replace("{{PC_FACTS}}", &pc_facts(settings))
        .trim()
        .to_string();
    let work = BLANK_LINES.replace_all(&work, "\n\n").into_owned();
    let mut parts: Vec<String> = vec![system_prompt(settings), work];
    let shared = life_prompt(settings, true);
    if !shared.is_empty() {
        // Kirdar ke foran baad nahi, kaam ke baad: "wo kaun hai" aur "kya kar sakta hai"
        // pehle, phir saanjha waqt (har session badalta hai).
        parts.push(shared);
    }
    let floor = floor_rules(settings);
    if !floor.is_empty() {
        parts.push(floor);
    }
    // Claude Code ka compact (lambi chat ki summary) isi prompt ke saath chalta hai —
    // baat-cheet ke qaidon ke baad (unhein usi ek request ke liye hatata hai), yaadash se pehle.
    parts.push(COMPACT_RULE.to_string());
    if !settings.agent.awareness.trim().is_empty() {
        parts.push(settings.agent.awareness.trim().to_string());
    }
    if !settings.agent.memory_dir.is_empty() && !settings.agent.memory.trim().is_empty() {
        // Claude ki official auto memory: Claude Code ka "# Memory" hissa jaisa ka
        // taisa (SDK custom prompt par ye khud nahi bhejta). MEMORY.md SDK khud
        // pehle user message mein laata hai — yahan dobara nahi.
        parts.push(settings.agent.memory.trim().to_string());
        parts.push(memory_habits(settings));
    } else if !settings.agent.memory.trim().is_empty() {
        parts.push(format!(
            "## What you remember about them\n\n{}",
            settings.agent.memory.trim()
        ));
    }
    let history = if with_history {
        history_prompt(settings)
    } else {
        String::new()
    };
    if !history.is_empty() {
        parts.push(history);
    }
    parts.join("\n\n")
}

// ── Classic ka kaam (work.py): wohi Claude Code dimagh, text mein ─────────────
//
// Classic mein baat Gemini Live karta hai; PC ka kaam `agent_task` se yahan aata
// hai. Dimagh wohi (agent.py), sirf prompt alag: kirdar aur awaaz Gemini ki hain,
// yahan sirf kaam aur aakhir mein chhoti report.

pub static WORK_PROMPT_FILE: LazyLock<PathBuf> = LazyLock::new(|| ROOT.join("work_prompt.md"));

fn work_character() -> Value {
    json!({"id": "work", "name": "Fonix", "gender": "male", "prompt": "Fonix"})
}

/// Classic ke kaam ki settings — app har kaam ke saath bhejti hai (raasta, chabi, model).
///
/// Engine ki "app config" (New ki baat-cheet wali, `set_app_config`) ko NAHI chhoota:
/// dono apne apne raaste par. Kirdar / yaadash / baat-cheet ka ehsaas yahan nahi.
pub fn work_settings(payload: &Value) -> Result<Settings, ConfigError> {
    let Some(payload) = payload.as_object() else {
        return Err(bad_config("config: object chahiye"));
    };
    let mut merged = payload.clone();
    merged.insert("character".to_string(), work_character());
    merged.insert("agent".to_string(), Value::Null);
    let parsed = parse_app_config(&Value::Object(merged))?;
    let mut settings = file_settings()?;
    settings.mode = parsed.mode;
    settings.voice_engine = parsed.voice_engine;
    settings.brain = parsed.brain;
    settings.keys = parsed.keys;
    settings.cloud = parsed.cloud;
    settings.character = parsed.character;
    settings.screen_aim = parsed.screen_aim;
    settings.stay_quiet = false;
    // User ki skills: Classic ka kaam bhi wohi skills chalata hai jo New.
    settings.skills = parsed.skills;
    let raw_agent = object_of(payload.get("agent"));
    settings.agent = Agent {
        user_name: text(get(raw_agent, "user_name"), MAX_NAME_CHARS),
        ..Agent::default()
    };
    Ok(settings)
}

/// Kaam kyun nahi ho sakta (code) — "" = ho sakta hai. Kaam Claude Code harness karta hai:
/// Claude par, ya muft Gemini key par (wohi harness, model Gemini — gemini_relay.py).
pub fn work_missing(settings: &Settings) -> String {
    if !settings.agent_limits.enabled {
        return "agent_off".to_string();
    }
    if settings.is_cloud() {
        return if settings.cloud.brain_provider == "anthropic" {
            String::new()
        } else {
            "cloud_no_agent".to_string()
        };
    }
    let provider = settings.brain.provider.as_str();
    if !["anthropic", "openrouter", "gemini"].contains(&provider)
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

/// Classic ke kaam karne wale dimagh ka prompt: tools, kaam ka tareeqa, report, is PC ke haqaiq.
pub fn work_system_prompt(settings: &Settings) -> String {
    let (screen_hands, screen_rules) = if settings.uses_screen() {
        (
            SCREEN_HANDS
                .replace(
                    "{names}",
                    &SCREEN_TOOL_NAMES
                        .iter()
                        .map(|name| format!("`{name}`"))
                        .collect::<Vec<_>>()
                        .join(", "),
                )
                .replace("{how}", screen_how(settings.screen_pointing())),
            SCREEN_RULES,
        )
    } else {
        (String::new(), "")
    };
    let text = read_text(WORK_PROMPT_FILE.as_path())
        .replace("{{SCREEN_HANDS}}", &screen_hands)
        .replace(
            "{{DESKTOP_TOOLS}}",
            if cfg!(windows) { DESKTOP_TOOLS } else { "" },
        )
        .replace("{{SKILLS}}", &skills_prompt(settings, false))
        .replace("{{SCREEN_RULES}}", screen_rules)
        .replace("{{PC_FACTS}}", &pc_facts(settings))
        .trim()
        .to_string();
    BLANK_LINES.replace_all(&text, "\n\n").into_owned()
}

// ── Dimagh ke request params ─────────────────────────────────────────────────
//
// App mein ek hi control hai: "Thinking: Low / Medium / High". Har provider use
// apni zubaan mein leta hai. Low = bolne se pehle kam se kam soch (sab se tez).

/// Agent SDK ke liye soch ki setting. None = model khud tay kare (adaptive).
///
/// Sirf Haiku par soch band ho sakti hai, aur wahin sab se zyada farq parta hai
/// (pehla lafz ~0.9 s). Baqi models par `effort` hi raftaar ka dasta hai.
pub fn agent_thinking(model: &str, level: &str) -> Option<Value> {
    if level == "low" && model.to_lowercase().contains("haiku") {
        Some(json!({"type": "disabled"}))
    } else {
        None
    }
}

/// Wo lafz jo sunne wali service ghalat sunti hai: file wale + kirdar ka naam.
pub fn hint_phrases(settings: &Settings) -> Vec<String> {
    let mut phrases = settings.ears.phrases.clone();
    let name = &settings.character.name;
    if !name.is_empty() && !phrases.contains(name) {
        phrases.push(name.clone());
    }
    phrases
}

/// Claude ka `thinking` field, model ke qaide ke mutabiq. None = field bhejo hi mat.
///
/// Soch band karna har model par alag hai:
///   Haiku 5.5   {"type": "disabled"} qabool karta hai
///   Sonnet 5.5  disabled par 400 deta hai, us ka "band" = between_tools
///   Opus 5.5 / Fable   soch band hoti hi nahi — field chhor do, effort se kaam lo
/// Medium / High par model khud tay karta hai kitna sochna hai (adaptive).
pub fn claude_thinking(model: &str, level: &str) -> Option<Value> {
    let name = model.to_lowercase();
    if name.contains("opus-5-5") || name.contains("fable") || name.contains("mythos") {
        return None;
    }
    if level != "low" {
        // 4.5 wale purane models adaptive nahi jaante; un par soch band hi rehti hai.
        return Some(if is_claude_45(&name) {
            json!({"type": "disabled"})
        } else {
            json!({"type": "adaptive"})
        });
    }
    if name.contains("sonnet-5-5") {
        return Some(json!({"type": "between_tools"}));
    }
    Some(json!({"type": "disabled"}))
}

/// Wo params jo Pipecat ke apne settings mein nahi hain (effort).
pub fn claude_extra(model: &str, level: &str) -> Value {
    if is_claude_45(&model.to_lowercase()) {
        return json!({}); // 4.5 wale models effort par error dete hain
    }
    json!({"output_config": {"effort": level}})
}

fn is_claude_45(name: &str) -> bool {
    name.contains("haiku-4-5") || name.contains("sonnet-4-5") || name.contains("opus-4-5")
}

/// Gemini ka thinking config. None = Pipecat ka apna tez default (kam se kam soch).
///
/// Gemini 3 "thinking_level" leta hai, 2.5 "thinking_budget" (tokens).
pub fn gemini_thinking(model: &str, level: &str) -> Option<Value> {
    let name = model.to_lowercase();
    if level == "low" {
        return None;
    }
    if name.starts_with("gemini-2.5") {
        return Some(json!({"thinking_budget": if level == "medium" { 1024 } else { -1 }}));
    }
    // Gemini 3 Pro sirf low / high jaanta hai.
    if name.contains("pro") {
        return if level == "high" {
            Some(json!({"thinking_level": "high"}))
        } else {
            None
        };
    }
    Some(json!({"thinking_level": level}))
}

/// OpenRouter ka ek jaisa `reasoning` field — har model ke liye OpenRouter khud
/// tarjuma karta hai, aur jo model sochta hi nahi us par chup chaap nazar-andaz.
pub fn openrouter_reasoning(level: &str) -> Value {
    json!({"effort": level})
}

/// Groq ka reasoning_effort. None = field bhejo hi mat (jo model sochta nahi wo is par error deta hai).
pub fn groq_reasoning(model: &str, level: &str) -> Option<String> {
    let name = model.to_lowercase();
    if name.contains("gpt-oss") || name.contains("qwen3.8") {
        return Some(level.to_string());
    }
    if name.contains("qwen") {
        return Some((if level == "low" { "none" } else { "default" }).to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_payload() -> Value {
        json!({
            "mode": "custom",
            "voice": "live",
            "brain": {"provider": "anthropic", "model": "claude-haiku-5-5", "thinking": "low"},
            "character": {"id": "soulmate", "name": "Meera", "gender": "female", "prompt": "You are Meera."},
            "keys": {"anthropic": "sk-test"},
        })
    }

    #[test]
    fn settings_defaults() {
        let settings = Settings::default();
        assert_eq!(settings.mode, "custom");
        assert_eq!(settings.voice_engine, "live");
        assert_eq!(settings.listen, "conversation");
        assert!(!settings.push_to_talk());
        assert!(!settings.is_cloud());
        assert_eq!(settings.voice_name(), "Charon");
        assert_eq!(settings.voice_model(), "gemini-3.8-live");
        assert_eq!(settings.screen_pointing(), "off");
        assert!(!settings.uses_screen());
        assert!(!settings.uses_floor());
        assert!(settings.uses_agent());
        assert_eq!(settings.ears.phrases, vec!["Fonix".to_string()]);
    }

    #[test]
    fn script_rules_only_two() {
        assert!(script_rule("roman").unwrap().contains("{example}"));
        assert!(script_rule("devanagari").unwrap().contains("{example}"));
        assert!(script_rule("latin").is_none());
    }

    #[test]
    fn parse_app_config_minimal() {
        let config = parse_app_config(&minimal_payload()).unwrap();
        assert_eq!(config.mode, "custom");
        assert_eq!(config.voice_engine, "live");
        assert_eq!(config.brain.provider, "anthropic");
        assert_eq!(config.character.gender, "female");
        assert_eq!(config.screen_aim, "off");
        assert_eq!(config.listen, "conversation");
        assert!(!config.clip);
        assert_eq!(config.keys.anthropic, "sk-test");
        assert_eq!(config.keys.gemini, "");
    }

    #[test]
    fn parse_app_config_defaults_mode_and_voice() {
        let payload = json!({
            "brain": {"provider": "gemini", "model": "gemini-3.8", "thinking": "high"},
            "character": {"prompt": "Hi"},
            "keys": {"gemini": "g"},
        });
        let config = parse_app_config(&payload).unwrap();
        assert_eq!(config.mode, "custom");
        // `mode` field nahi → tts
        assert_eq!(config.voice_engine, "tts");
        assert_eq!(config.brain.thinking, "high");
        assert_eq!(config.character.gender, "male");
    }

    #[test]
    fn parse_app_config_validation_errors() {
        assert_eq!(parse_app_config(&json!([])).unwrap_err().code, "bad_config");

        let mut bad_mode = minimal_payload();
        bad_mode["mode"] = json!("wat");
        assert_eq!(parse_app_config(&bad_mode).unwrap_err().code, "bad_config");

        let mut bad_gender = minimal_payload();
        bad_gender["character"]["gender"] = json!("robot");
        assert_eq!(
            parse_app_config(&bad_gender).unwrap_err().code,
            "bad_config"
        );

        let mut empty_prompt = minimal_payload();
        empty_prompt["character"]["prompt"] = json!("  ");
        assert_eq!(
            parse_app_config(&empty_prompt).unwrap_err().code,
            "bad_config"
        );

        let mut bad_tool = minimal_payload();
        bad_tool["agent"] = json!({"tools": [{"name": "Bad Name", "description": "x"}]});
        assert_eq!(parse_app_config(&bad_tool).unwrap_err().code, "bad_config");

        let cloud_without_token = json!({
            "mode": "cloud",
            "voice": "tts",
            "character": {"prompt": "Hi"},
            "cloud": {"url": "https://api.fonix.ai", "brain_model": "claude-haiku-5-5"},
        });
        assert_eq!(
            parse_app_config(&cloud_without_token).unwrap_err().code,
            "cloud_signin"
        );

        let cloud_bad_url = json!({
            "mode": "cloud",
            "character": {"prompt": "Hi"},
            "cloud": {"url": "ftp://x", "token": "t", "brain_model": "m"},
        });
        assert_eq!(
            parse_app_config(&cloud_bad_url).unwrap_err().code,
            "bad_config"
        );
    }

    #[test]
    fn parse_app_config_cloud() {
        let payload = json!({
            "mode": "cloud",
            "character": {"prompt": "Hi"},
            "cloud": {"url": "https://api.fonix.ai/", "token": "jwt", "brain_model": "claude-haiku-5-5", "brain_provider": "Anthropic", "transcribe": true},
            "screen": {"aim": "uitars"},
        });
        let config = parse_app_config(&payload).unwrap();
        assert_eq!(config.cloud.url, "https://api.fonix.ai");
        assert_eq!(config.cloud.brain_provider, "anthropic");
        assert!(config.cloud.transcribe);
        assert_eq!(config.brain.provider, CLOUD_PROVIDER);
        // Cloud par UI-TARS nahi: nishana Claude ka.
        assert_eq!(config.screen_aim, "claude");
    }

    #[test]
    fn json_schema_lowercases_types() {
        let schema = json!({
            "type": "OBJECT",
            "properties": {"path": {"type": "STRING"}, "count": {"type": "INTEGER"}},
            "required": ["path"],
            "extra": {"type": "WEIRD"}
        });
        let out = json_schema(&schema);
        assert_eq!(out["type"], json!("object"));
        assert_eq!(out["properties"]["path"]["type"], json!("string"));
        assert_eq!(out["properties"]["count"]["type"], json!("integer"));
        assert_eq!(out["extra"]["type"], json!("WEIRD"));
        assert_eq!(out["required"], json!(["path"]));
    }

    #[test]
    fn history_keeps_latest_and_trims() {
        let raw = json!([
            {"role": "system", "text": "skip"},
            {"role": "user", "text": "  hello   there "},
            {"role": "assistant", "text": "hi"},
            {"role": "user", "text": ""},
        ]);
        let turns = parse_history(Some(&raw));
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].role, "user");
        assert_eq!(turns[0].text, "hello there");
        assert_eq!(turns[1].role, "assistant");
        assert!(parse_history(None).is_empty());
        assert!(parse_history(Some(&json!("x"))).is_empty());
    }

    #[test]
    fn session_only_clean_uuid() {
        let uuid = "123e4567-e89b-12d3-a456-426614174000";
        assert_eq!(parse_session(Some(&json!(uuid))), uuid);
        assert_eq!(
            parse_session(Some(&json!(" 123E4567-E89B-12D3-A456-426614174000 "))),
            uuid
        );
        assert_eq!(parse_session(Some(&json!("not-a-uuid"))), "");
        assert_eq!(parse_session(None), "");
    }

    #[test]
    fn memory_dir_needs_absolute_existing_folder() {
        assert_eq!(parse_memory_dir(None), "");
        assert_eq!(parse_memory_dir(Some(&json!("relative/path"))), "");
        let home = agent_workspace();
        if !home.is_empty() && Path::new(home.as_str()).is_dir() {
            let out = parse_memory_dir(Some(&json!(home)));
            assert!(out.ends_with(std::path::MAIN_SEPARATOR), "{out}");
        }
    }

    #[test]
    fn skills_rejects_non_object() {
        assert_eq!(parse_skills(None), Skills::default());
        assert_eq!(parse_skills(Some(&json!("x"))), Skills::default());
        assert!(!Skills::default().on());
        assert!(Skills::default().qualified().is_empty());
    }

    #[test]
    fn opening_cue_resume_and_greet() {
        let settings = Settings::default();
        assert_eq!(opening_cue(&settings, false), GREETING_CUE);
        assert_eq!(opening_cue(&settings, true), RESUME_CUE);
        assert!(is_opening_cue(GREETING_CUE));
        assert!(is_opening_cue("  (The voice channel has just opened again"));
        assert!(!is_opening_cue("hello"));
    }

    #[test]
    fn history_prompt_shapes() {
        let mut settings = Settings::default();
        assert_eq!(history_prompt(&settings), "");
        settings.agent.user_name = "Usman".to_string();
        settings.agent.history = vec![
            HistoryTurn {
                role: "user".into(),
                text: "salam".into(),
            },
            HistoryTurn {
                role: "assistant".into(),
                text: "hello".into(),
            },
        ];
        let prompt = history_prompt(&settings);
        assert!(prompt.starts_with("## Earlier in this conversation"));
        assert!(prompt.contains("Usman: salam\nYou: hello"));
    }

    #[test]
    fn missing_keys_custom_vs_cloud() {
        let mut settings = Settings::default();
        assert_eq!(
            missing_keys(&settings),
            vec!["gemini".to_string(), "anthropic".to_string()]
        );
        settings.keys.gemini = "g".into();
        settings.keys.anthropic = "a".into();
        assert!(missing_keys(&settings).is_empty());
        settings.mode = "cloud".into();
        assert!(missing_keys(&settings).is_empty());
    }

    #[test]
    fn work_missing_codes() {
        let mut settings = Settings::default();
        assert_eq!(work_missing(&settings), "anthropic_key_missing");
        settings.keys.anthropic = "a".into();
        assert_eq!(work_missing(&settings), "");
        settings.agent_limits.enabled = false;
        assert_eq!(work_missing(&settings), "agent_off");
        settings.agent_limits.enabled = true;
        settings.mode = "cloud".into();
        settings.cloud.brain_provider = "openai".into();
        assert_eq!(work_missing(&settings), "cloud_no_agent");
        settings.cloud.brain_provider = "anthropic".into();
        assert_eq!(work_missing(&settings), "");
    }

    #[test]
    fn thinking_helpers() {
        assert_eq!(
            agent_thinking("claude-haiku-5-5", "low"),
            Some(json!({"type": "disabled"}))
        );
        assert_eq!(agent_thinking("claude-haiku-5-5", "high"), None);
        assert_eq!(agent_thinking("claude-sonnet-5-5", "low"), None);

        assert_eq!(claude_thinking("claude-opus-5-5", "low"), None);
        assert_eq!(
            claude_thinking("claude-sonnet-5-5", "low"),
            Some(json!({"type": "between_tools"}))
        );
        assert_eq!(
            claude_thinking("claude-haiku-5-5", "low"),
            Some(json!({"type": "disabled"}))
        );
        assert_eq!(
            claude_thinking("claude-haiku-5-5", "high"),
            Some(json!({"type": "adaptive"}))
        );
        assert_eq!(
            claude_thinking("claude-haiku-4-5", "high"),
            Some(json!({"type": "disabled"}))
        );

        assert_eq!(claude_extra("claude-haiku-4-5", "high"), json!({}));
        assert_eq!(
            claude_extra("claude-haiku-5-5", "high"),
            json!({"output_config": {"effort": "high"}})
        );

        assert_eq!(gemini_thinking("gemini-3.8", "low"), None);
        assert_eq!(
            gemini_thinking("gemini-2.5-flash", "medium"),
            Some(json!({"thinking_budget": 1024}))
        );
        assert_eq!(
            gemini_thinking("gemini-2.5-flash", "high"),
            Some(json!({"thinking_budget": -1}))
        );
        assert_eq!(
            gemini_thinking("gemini-3-pro", "high"),
            Some(json!({"thinking_level": "high"}))
        );
        assert_eq!(gemini_thinking("gemini-3-pro", "medium"), None);
        assert_eq!(
            gemini_thinking("gemini-3-flash", "medium"),
            Some(json!({"thinking_level": "medium"}))
        );

        assert_eq!(openrouter_reasoning("medium"), json!({"effort": "medium"}));

        assert_eq!(
            groq_reasoning("gpt-oss-120b", "high"),
            Some("high".to_string())
        );
        assert_eq!(
            groq_reasoning("qwen3.8-plus", "low"),
            Some("low".to_string())
        );
        assert_eq!(groq_reasoning("qwen-2", "low"), Some("none".to_string()));
        assert_eq!(
            groq_reasoning("qwen-2", "high"),
            Some("default".to_string())
        );
        assert_eq!(groq_reasoning("llama", "high"), None);
    }

    #[test]
    fn hint_phrases_adds_character_name_once() {
        let mut settings = Settings::default();
        assert_eq!(hint_phrases(&settings), vec!["Fonix".to_string()]);
        settings.character.name = "Meera".to_string();
        assert_eq!(
            hint_phrases(&settings),
            vec!["Fonix".to_string(), "Meera".to_string()]
        );
        settings.ears.phrases.push("Meera".to_string());
        assert_eq!(
            hint_phrases(&settings),
            vec!["Fonix".to_string(), "Meera".to_string()]
        );
    }

    #[test]
    fn public_has_no_keys() {
        let mut settings = Settings::default();
        settings.keys.gemini = "secret".to_string();
        let public = settings.public();
        assert_eq!(public["keys"]["gemini"], Value::Bool(true));
        assert_eq!(public["keys"]["anthropic"], Value::Bool(false));
        assert!(public.get("life").is_some());
        assert!(!public.to_string().contains("secret"));
    }

    #[test]
    fn agent_tools_drop_screenshot_when_screen_on() {
        let mut settings = Settings::default();
        settings.agent.tools = vec![
            AgentTool {
                name: "take_screenshot".into(),
                description: "x".into(),
                schema: Map::new(),
            },
            AgentTool {
                name: "click".into(),
                description: "y".into(),
                schema: Map::new(),
            },
        ];
        assert_eq!(agent_tools(&settings).len(), 2);
        settings.screen_aim = "claude".into();
        settings.mode = "custom".into();
        if settings.uses_screen() {
            let names: Vec<String> = agent_tools(&settings).into_iter().map(|t| t.name).collect();
            assert_eq!(names, vec!["click".to_string()]);
        }
    }

    #[test]
    fn skills_prompt_parts() {
        let mut settings = Settings::default();
        assert_eq!(skills_prompt(&settings, true), "");
        settings.skills = Skills {
            plugin: "C:/p".into(),
            plugin_name: "stonic".into(),
            names: vec!["weekly-report".into()],
            version: "v1".into(),
            dir: "C:/skills".into(),
        };
        assert!(settings.skills.on());
        assert_eq!(
            settings.skills.qualified(),
            vec!["stonic:weekly-report".to_string()]
        );
        let prompt = skills_prompt(&settings, true);
        assert!(prompt.contains("never read it out loud"));
        assert!(prompt.contains("C:/skills"));
    }

    #[test]
    fn floor_rules_only_when_stay_quiet_and_agent() {
        let mut settings = Settings::default();
        assert_eq!(floor_rules(&settings), "");
        settings.stay_quiet = true;
        let rules = floor_rules(&settings);
        assert!(rules.contains("\"Fonix\""));
        assert!(!rules.contains("{names}"));
        settings.character.name = "Meera".to_string();
        assert!(floor_rules(&settings).contains("\"Meera\" or \"Fonix\""));
    }

    #[test]
    fn system_prompt_fills_placeholders() {
        let mut settings = Settings::default();
        settings.character.name = "Meera".to_string();
        settings.character.prompt = "You are Meera.".to_string();
        settings.voice.script = "devanagari".to_string();
        let prompt = system_prompt(&settings);
        // prompt.md mojood ho to placeholders poore hote hain.
        if !prompt.is_empty() {
            assert!(!prompt.contains("{{NAME}}"));
            assert!(!prompt.contains("{{SCRIPT_RULE}}"));
        }
    }
}
