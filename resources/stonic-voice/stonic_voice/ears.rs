//! Kaan jo beech mein nahi kat-te: Google ki ~10 minute wali line ke aar-paar sunna.
//!
//! Google ki Live transcription (gemini-3.5-transcribe-live) ki ek line — ek
//! WebSocket — zyada se zyada ~10 minute chalti hai (ai.google.dev live-transcribe:
//! "up to 10 minutes"; band hone se ~60 s pehle `go_away` aata hai), aur ~60 s tak
//! koi awaaz na pohnche to bhi Google band kar deta hai (1008 "session idle timeout").
//! Ye hadd barhti nahi. Pipecat ka `GeminiSTTService` ek hi line rakhta hai: wo
//! kat-ti to ghalti, aur kaan ki ghalti par baat-cheet band (errors.py `fatal`).
//! 20 Oct 2026 tak har lambi baat-cheet ~9.5 min par khud band hoti thi (gateway
//! logs, 14 din: ek bhi listen session 573 s se lambi nahi).
//!
//! Yahan line kaati nahi jati, BADLI jati hai — munh (tts_gemini.LiveSpeech) ki tarah:
//!
//!   1. Line ~7 min purani ho (ya Google `go_away` bheje): nayi line peeche khulti
//!      hai aur tayyar khadi rehti hai (har 10 s halki khamoshi — warna Google use
//!      60 s par band kar deta hai).
//!   2. Khamoshi ka lamha (VAD chup, aur purani line ka har jumla likha ja chuka):
//!      pichli 0.5 s ki awaaz nayi line ko — user bolna shuru hi kar raha ho to
//!      pehla lafz na kate — phir mic nayi line par, purani band. Purani line ka
//!      baad ka koi lafz aage nahi jata (wo awaaz nayi line ke paas hai), is liye
//!      koi lafz do dafa nahi aata.
//!   3. ~9 min ho gaye aur user lagatar bol raha hai: agle jumle ke waqfe par (VAD
//!      "chup" — wahi lamha jab Google ko "jumla likh do" jata hai) line badalti
//!      hai: purani line apna jumla poora likhti hai, agla jumla nayi line shuru se
//!      sunti hai. Koi lafz beech se nahi kat-ta (asli Google par naapa: lafzon ke
//!      beech badalne se lafz kat-te the — "lemon" -> "Fonix").
//!      Phir bhi koi waqfa na aaye (Google ke kaatne se ~15 s pehle tak): chalta
//!      jumla SHURU se nayi line ko (pichli 45 s ki awaaz yaad-dasht mein rehti hai)
//!      aur purani ka adhoora jumla phenka; jumla bohat lamba ho to aakhri raasta —
//!      lafzon ke beech ki chhoti khamoshi.
//!   4. Chalti line achanak toot jaye (internet, Google): baat-cheet band NAHI —
//!      nayi line khulti hai aur jo awaaz is dauran aayi wo dobara bheji jati hai.
//!      Ghalti sirf tab jab bar bar jurna nakaam ho, ya wajah aisi ho jo dobara
//!      koshish se theek nahi hoti (plan ki hadd, ghalat key — errors.is_permanent).
//!   5. Key do lines ek saath na kholne de (apni key ki hadd): khamoshi ke lamhe
//!      mein pehle purani band, phir nayi — beech ki awaaz yaad-dasht se dobara.
//!   6. Google ne jumle ka kacha hissa likha magar poora nahi kiya, aur user chup
//!      hai: 1 s baad dobara "likh do" (audio_stream_end). Phir bhi 2.5 s kuch na
//!      aaye to line atki hui maani jati hai — 4 wala raasta: nayi line, jumla shuru
//!      se dobara. Pakka jumla na aaye to baari kabhi band nahi hoti (turns.py) aur
//!      Fonix chup khara rehta hai. Asli Google par naapa (21 Oct 2026): "likh do"
//!      har haalat mein ~0.4 s mein pakka jumla laata hai — ye sirf atki line /
//!      internet ki rukawat ke liye hai.
//!
//! ── KHAMOSHI GOOGLE KO NAHI JATI (gate) ─────────────────────────────────────
//!
//! Google is model par har us second ka paisa leta hai jo hum bhejte hain — khamoshi
//! aur shor samet (28 Oct 2026 naapa: Google ke apne token meter par 62 s khamoshi =
//! 1,550 tokens, jab ke us ne `usageMetadata` mein 0 bataya; socket khula magar awaaz
//! na bheji = 0). Asal users ki bheji awaaz mein bolna ~7-10% tha.
//!
//! Is liye awaaz sirf tab jati hai jab koi bol raha ho. Faisla PC par hota hai (Silero
//! VAD ka apna, turn wale se zyada hassaas instance — shak ho to bhejo, lafz chhootna
//! khamoshi bhejne se bura hai):
//!   - bolna shuru: pichli `gate_preroll_secs` ki awaaz (yaad-dasht se) + phir sab live
//!   - bolna ruka: `gate_hangover_secs` tak aur bhejo, phir "likh do" (audio_stream_end)
//!     aur bhejna band
//!   - chup: kuch nahi; line zinda rakhne ko har 10 s 0.1 s (neeche `ping_idle`)
//!   - mute: browser khamoshi bhejta hai = kuch nahi jata
//! Gate ka model na chale to sab kuch bhejo (pehle jaisa) — kabhi lafz kho kar nahi.
//! Line badalte / toot-ne par sirf wohi awaaz dobara jati hai jo gate ne bheji thi.
//!
//! Rust port of `ears.py`. Pipecat (`GeminiSTTService`, Live session, frames) yahan
//! chhote local types/traits hain: asli Google Live connection [`LiveConnector`] se
//! aata hai, VAD [`VadDetector`] se, aur frames [`FrameSink`] se bahar jate hain.
//! In traits ki koi default implementation nahi hai jo nakaami ko chhupa de: model
//! na ho to gate khud band reh jata hai aur har awaaz aage jati hai (Python jaisa).

#![allow(dead_code)]

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use parking_lot::{Mutex as SyncMutex, RwLock};
use regex::Regex;
use serde_json::Value;

use crate::errors;
use crate::turns::{BoxFuture, Clock, TaskId, TaskManager, monotonic};

// Line itni purani ho to nayi line ki tayyari (munh bhi 7 min par badalta hai).
pub const ROTATE_AFTER_SECS: f64 = 7.0 * 60.0;
// Is ke baad khamoshi ka intezar nahi: Google ~570 s par kaat-ta hai (logs).
pub const FORCE_AFTER_SECS: f64 = 9.0 * 60.0;
// Khamoshi ka intezar bhi khatam (pending jumla ho to bhi): Google ke kaatne se pehle.
pub const HARD_AFTER_SECS: f64 = 9.0 * 60.0 + 15.0;
// `go_away` ke baad itna waqt bache to khamoshi ka intezar nahi.
pub const GO_AWAY_MARGIN_SECS: f64 = 10.0;
// `go_away` mein waqt na likha ho to itna maano.
pub const GO_AWAY_DEFAULT_SECS: f64 = 30.0;
// VAD itni der chup = khamoshi ka lamha (VAD khud 0.2 s baad "chup" kehta hai).
pub const QUIET_SECS: f64 = 0.6;
// Nayi line ko pichli itni awaaz: VAD bolna 0.2 s baad pehchanta hai.
pub const PREROLL_SECS: f64 = 0.5;
// Jumlon ke beech ke waqfe par badalte waqt (VAD abhi "chup" bola = pichli 0.2 s
// khamoshi): nayi line ko sirf itni — pichle jumle ka koi hissa nahi.
pub const PAUSE_PREROLL_SECS: f64 = 0.1;
// Purani line par adhoora jumla: us ke likhe jane ka itna intezar.
pub const FINAL_WAIT_SECS: f64 = 4.0;
// Zabardasti badalte waqt jumla itna lamba ho tak shuru se dobara bheja jata hai.
pub const REPLAY_MAX_SECS: f64 = 30.0;
// Awaaz ki yaad-dasht (dobara bhejne ke liye).
pub const RING_SECS: f64 = 45.0;
// Line par itni der koi awaaz na gayi ho to halki khamoshi (Google 60 s par band karta hai).
pub const IDLE_PING_SECS: f64 = 10.0;
pub const PING_AUDIO_SECS: f64 = 0.1;
// Retire hoti line (jis ke jumle abhi aage jate hain): aakhri likhai ke baad itna intezar.
pub const RETIRE_GRACE_SECS: f64 = 2.0;
pub const RETIRE_MAX_SECS: f64 = 8.0;
// Nayi line na khule to itni der baad dobara koshish.
pub const STANDBY_RETRY_SECS: f64 = 5.0;
// Tayyar khadi line itni purani ho jaye (khamoshi ka moqa na mila) to us ki jagah nayi.
pub const STANDBY_MAX_AGE_SECS: f64 = 4.0 * 60.0;
pub const CONNECT_TIMEOUT_SECS: f64 = 15.0;
// Chalti line toot jaye: dobara jurne ki koshishein (pehli foran).
pub const RECOVER_DELAYS_SECS: [f64; 6] = [0.0, 0.5, 1.0, 2.0, 4.0, 8.0];
// Dobara bheji awaaz in tukron mein.
pub const REPLAY_CHUNK_SECS: f64 = 0.1;
// Lambe jumle par lafzon ke beech ki khamoshi: is se dheemi awaaz (int16 RMS) ...
pub const GAP_FLOOR_RMS: f64 = 200.0;
// ... ya bolne ki aam awaaz ka itna hissa.
pub const GAP_SPEECH_RATIO: f64 = 0.2;
// Lambe jumle mein beech ki khamoshi ka zyada se zyada intezar.
pub const SPLIT_WAIT_SECS: f64 = 10.0;
// Kacha jumla, user chup, pakka nahi aaya: aakhri likhai (ya VAD ke chup) se itni der baad dobara "likh do".
pub const NUDGE_AFTER_SECS: f64 = 1.0;
// Dobara kehne ke baad bhi itni der kuch na aaye: line atki — nayi line, jumla shuru se.
pub const STALL_AFTER_SECS: f64 = 2.5;
// Atki line ki wajah se nayi line itni der mein ek hi dafa (shor par bar bar line na khule).
pub const STALL_COOLDOWN_SECS: f64 = 30.0;
pub const TICK_SECS: f64 = 0.2;

// ── Chhote helpers ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarsError {
    pub message: String,
}

impl EarsError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for EarsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for EarsError {}

pub type EarsResult<T> = Result<T, EarsError>;

static SECONDS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*([0-9]*\.?[0-9]+)\s*s?\s*$").expect("seconds regex"));

/// Google ka waqt ("59s", "1.5s", 59) -> second.
pub fn seconds(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    match value {
        Value::Null => None,
        // Python: isinstance(True, int) bhi sach hai, is liye bool pehle.
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number.as_f64(),
        other => {
            let text = match other {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            SECONDS_RE
                .captures(&text)
                .and_then(|found| found.get(1))
                .and_then(|group| group.as_str().parse::<f64>().ok())
        }
    }
}

/// PCM16 LE ka RMS (numpy ke float32 hisaab jaisa).
pub fn rms(audio: &[u8]) -> f64 {
    if audio.len() < 2 {
        return 0.0;
    }
    let usable = audio.len() / 2 * 2;
    let samples: Vec<f32> = audio[..usable]
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32)
        .collect();
    if samples.is_empty() {
        return 0.0;
    }
    let mean = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    (mean as f64).sqrt()
}

/// Python `_short`: safed jagah ek, 300 huroof, khali ho to "Error".
pub fn short_error(error: &str) -> String {
    let text = error.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        "Error".to_string()
    } else {
        text.chars().take(300).collect()
    }
}

/// pipecat `time_now_iso8601` (millisecond, UTC).
pub fn time_now_iso8601() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

// ── Khamoshi ka darwaza (gate) ───────────────────────────────────────────────

/// Kab awaaz Google ko jaye (settings.toml [ears] gate_*).
#[derive(Debug, Clone, PartialEq)]
pub struct GateSettings {
    pub enabled: bool,
    pub confidence: f64,
    pub min_volume: f64,
    pub start_secs: f64,
    pub hangover_secs: f64,
    pub preroll_secs: f64,
}

impl Default for GateSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            confidence: 0.5,
            min_volume: 0.35,
            start_secs: 0.06,
            hangover_secs: 0.8,
            preroll_secs: 1.0,
        }
    }
}

impl GateSettings {
    /// `GateSettings(enabled=False)` (purana tareeqa: har awaaz Google ko).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }
}

/// pipecat ke `VADState` ka roop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VadState {
    Quiet,
    Starting,
    Speaking,
    Stopping,
}

/// pipecat `VADParams`.
#[derive(Debug, Clone, PartialEq)]
pub struct VadParams {
    pub confidence: f64,
    pub start_secs: f64,
    pub stop_secs: f64,
    pub min_volume: f64,
}

/// Silero VAD ki jagah seam: jo bhi VAD `run_analyzer` de sake.
///
/// Pipecat ka Silero analyzer Python-only hai (onnxruntime). Is crate mein koi VAD
/// dependency nahi, is liye ye trait hai; `Err` wohi hai jo Python mein exception
/// hoti thi. Koi detector na mile to gate khud band reh jata hai aur har awaaz
/// Google ko jati hai (kabhi lafz kho kar nahi).
pub trait VadDetector: Send {
    fn run_analyzer(&mut self, audio: &[u8]) -> Result<VadState, String>;
}

/// Naya VAD banane wala (model load `prepare` mein hota hai).
pub type VadLoader = Arc<dyn Fn(VadParams, u32) -> Option<Box<dyn VadDetector>> + Send + Sync>;

/// Silero VAD — sirf ye batata hai ke is waqt koi bol raha hai (ya abhi abhi ruka).
pub struct SpeechGate {
    pub settings: GateSettings,
    vad: Option<Box<dyn VadDetector>>,
    loader: VadLoader,
}

impl SpeechGate {
    pub fn new(settings: GateSettings, loader: VadLoader) -> Self {
        Self {
            settings,
            vad: None,
            loader,
        }
    }

    /// Model load (~0.2 s) — event loop ke bahar bulao.
    pub fn prepare(&mut self, sample_rate: u32) {
        if self.vad.is_some() {
            return;
        }
        let params = VadParams {
            confidence: self.settings.confidence,
            start_secs: self.settings.start_secs,
            stop_secs: self.settings.hangover_secs,
            min_volume: self.settings.min_volume,
        };
        self.vad = (self.loader)(params, sample_rate);
    }

    pub fn ready(&self) -> bool {
        self.vad.is_some()
    }

    /// True = bolna chal raha hai (ya hangover) — ye tukra bhejo. (~0.5 ms fi 32 ms)
    pub fn voice(&mut self, audio: &[u8]) -> Result<bool, String> {
        let Some(vad) = self.vad.as_mut() else {
            return Err("VAD is not ready".to_string());
        };
        Ok(matches!(
            vad.run_analyzer(audio)?,
            VadState::Speaking | VadState::Stopping
        ))
    }
}

// ── pipecat ke chhote roop ───────────────────────────────────────────────────

pub use crate::turns::{TokioTaskManager, monotonic as monotonic_clock};

/// pipecat `FrameDirection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDirection {
    Upstream,
    Downstream,
}

/// pipecat `Frame` ka itna hi hissa jitna kaan parhta hai.
///
/// `turns::Frame` ke aam frames wohi hain; VAD ke "bolna shuru" wala frame wahan
/// nahi tha, is liye yahan ek variant zyada hai.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    VadUserStartedSpeaking { start_secs: f64 },
    VadUserStoppedSpeaking,
    /// Mic ka tukra: base service ise `_send_audio` ko deti hai.
    InputAudioRaw { audio: Vec<u8> },
    Turn(crate::turns::Frame),
}

impl From<crate::turns::Frame> for Frame {
    fn from(frame: crate::turns::Frame) -> Self {
        Frame::Turn(frame)
    }
}

/// Google Live ka ek paigham (genai `LiveServerMessage` ka itna hissa).
#[derive(Debug, Clone, Default)]
pub struct LiveMessage {
    pub go_away: Option<GoAway>,
    pub server_content: Option<ServerContent>,
}

#[derive(Debug, Clone, Default)]
pub struct GoAway {
    /// `"59s"`, `"1.5s"`, `59` ya kuch bhi ([`seconds`] parhta hai).
    pub time_left: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct ServerContent {
    pub interim_input_transcription: Option<InputTranscription>,
    pub input_transcription: Option<InputTranscription>,
}

#[derive(Debug, Clone, Default)]
pub struct InputTranscription {
    pub text: String,
}

/// Live session: `send_realtime_input` aur `receive()`.
///
/// Har method `Err` de sakta hai — Python mein har awaaz/network ghalti exception
/// hoti hai aur `_line_lost` usi ko sambhalta hai.
#[async_trait]
pub trait LiveLine: Send + Sync {
    /// `session.send_realtime_input(audio=Blob(...))`.
    async fn send_audio(&self, audio: &[u8], mime: &str) -> EarsResult<()>;
    /// `session.send_realtime_input(audio_stream_end=True)`.
    async fn send_stream_end(&self) -> EarsResult<()>;
    /// `session.receive()` ka ek step. `None` = stream khatam.
    async fn next_message(&self) -> Option<EarsResult<LiveMessage>>;
    /// `context.__aexit__`.
    async fn close(&self) -> EarsResult<()>;
}

/// Live config jo `_build_live_config()` banata hai.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveConfig {
    pub model: String,
    pub sample_rate: u32,
    pub languages: Vec<String>,
    pub phrases: Vec<String>,
}

/// `self._client.aio.live.connect(...)` + `context.__aenter__()`.
#[async_trait]
pub trait LiveConnector: Send + Sync {
    async fn connect(&self, model: &str, config: &LiveConfig) -> EarsResult<Arc<dyn LiveLine>>;
}

/// STT settings (`self._settings.model`).
#[derive(Debug, Clone, PartialEq)]
pub struct SttSettings {
    pub model: String,
    pub languages: Vec<String>,
    pub phrases: Vec<String>,
}

impl Default for SttSettings {
    fn default() -> Self {
        Self {
            model: "gemini-3.5-transcribe-live".to_string(),
            languages: Vec::new(),
            phrases: Vec::new(),
        }
    }
}

/// Base `GeminiSTTService` se aage jaane wale frames.
#[derive(Debug, Clone, PartialEq)]
pub enum OutputFrame {
    InterimTranscription { text: String },
    Transcription {
        text: String,
        user_id: String,
        timestamp: String,
        finalized: bool,
    },
}

/// pipecat ka frame processor / base service ka seam.
#[async_trait]
pub trait FrameSink: Send + Sync {
    async fn push_frame(&self, frame: OutputFrame) -> bool;
    /// `push_error(error_msg=..., force_treat_as_permanent=...)`.
    async fn push_error(&self, error: &str, permanent: bool);
}

/// `_call_event_handler` ka seam.
pub type EventHandler = Arc<dyn Fn(&str) -> BoxFuture<'static, ()> + Send + Sync>;

// ── Ek line ─────────────────────────────────────────────────────────────────

/// Google se ek WebSocket (ek "line").
pub struct Line {
    pub number: u64,
    pub session: Arc<dyn LiveLine>,
    pub opened_at: f64,
    pub state: SyncMutex<LineState>,
}

#[derive(Debug, Clone)]
pub struct LineState {
    pub last_sent: f64,
    /// Is waqt se pehle ki awaaz pichhli line ke zimme thi (dobara bhejte hue is se peeche nahi).
    pub responsible_from: f64,
    pub task: Option<TaskId>,
    /// Google ka `go_away`: is waqt line band hogi.
    pub deadline: Option<f64>,
    /// Jumla likha ja raha hai (interim aaya), abhi poora nahi hua.
    pub open_text: bool,
    pub open_since: f64,
    pub last_output_at: f64,
    pub last_final_at: f64,
    /// Kacha jumla atka to Google ko dobara "likh do" kab kaha (0 = kabhi nahi).
    pub nudged_at: f64,
    pub retired_at: f64,
    /// Retire hone ke baad bhi is ke poore jumle aage jate hain.
    pub keep_finals: bool,
    pub dead: bool,
    pub closed: bool,
}

impl Line {
    fn new(number: u64, session: Arc<dyn LiveLine>, now: f64) -> Self {
        Self {
            number,
            session,
            opened_at: now,
            state: SyncMutex::new(LineState {
                last_sent: now,
                responsible_from: now,
                task: None,
                deadline: None,
                open_text: false,
                open_since: 0.0,
                last_output_at: 0.0,
                last_final_at: 0.0,
                nudged_at: 0.0,
                retired_at: 0.0,
                keep_finals: false,
                dead: false,
                closed: false,
            }),
        }
    }

    pub fn is_dead(&self) -> bool {
        self.state.lock().dead
    }
    pub fn is_closed(&self) -> bool {
        self.state.lock().closed
    }
    fn mark_closed(&self) {
        self.state.lock().closed = true;
    }
    fn set_task(&self, task: TaskId) {
        self.state.lock().task = Some(task);
    }
    fn take_task(&self) -> Option<TaskId> {
        self.state.lock().task.take()
    }
    pub fn open_text(&self) -> bool {
        self.state.lock().open_text
    }
    fn open_since(&self) -> f64 {
        self.state.lock().open_since
    }
    pub fn last_output_at(&self) -> f64 {
        self.state.lock().last_output_at
    }
    fn last_final_at(&self) -> f64 {
        self.state.lock().last_final_at
    }
    fn responsible_from(&self) -> f64 {
        self.state.lock().responsible_from
    }
    fn set_responsible_from(&self, value: f64) {
        self.state.lock().responsible_from = value;
    }
    fn retired_at(&self) -> f64 {
        self.state.lock().retired_at
    }
    fn set_retired_at(&self, value: f64) {
        self.state.lock().retired_at = value;
    }
    fn keep_finals(&self) -> bool {
        self.state.lock().keep_finals
    }
    fn set_keep_finals(&self, value: bool) {
        self.state.lock().keep_finals = value;
    }
    fn last_sent(&self) -> f64 {
        self.state.lock().last_sent
    }
    fn set_last_sent(&self, value: f64) {
        self.state.lock().last_sent = value;
    }
    fn deadline(&self) -> Option<f64> {
        self.state.lock().deadline
    }
}

// ── Hisaab aur waqt ki haddein ──────────────────────────────────────────────

/// Python ka `stats` dict (sab values float, jaise dict mein int/float milte hain).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub lines: f64,
    pub switches: f64,
    pub recoveries: f64,
    pub replayed_secs: f64,
    pub nudges: f64,
    pub stalls: f64,
    pub heard_secs: f64,
    pub sent_secs: f64,
    pub gate_opens: f64,
}

impl Stats {
    /// Python `stats.get(key)`.
    pub fn get(&self, key: &str) -> Option<f64> {
        Some(match key {
            "lines" => self.lines,
            "switches" => self.switches,
            "recoveries" => self.recoveries,
            "replayed_secs" => self.replayed_secs,
            "nudges" => self.nudges,
            "stalls" => self.stalls,
            "heard_secs" => self.heard_secs,
            "sent_secs" => self.sent_secs,
            "gate_opens" => self.gate_opens,
            _ => return None,
        })
    }
}

/// Waqt ki haddein: test inhein chhota karte hain (Python mein ye attributes hain).
#[derive(Debug, Clone, PartialEq)]
pub struct Limits {
    pub rotate_after_secs: f64,
    pub force_after_secs: f64,
    pub hard_after_secs: f64,
    pub go_away_margin_secs: f64,
    pub quiet_secs: f64,
    pub preroll_secs: f64,
    pub final_wait_secs: f64,
    pub replay_max_secs: f64,
    pub ring_secs: f64,
    pub idle_ping_secs: f64,
    pub retire_grace_secs: f64,
    pub retire_max_secs: f64,
    pub standby_retry_secs: f64,
    pub connect_timeout_secs: f64,
    pub recover_delays_secs: Vec<f64>,
    pub split_wait_secs: f64,
    pub nudge_after_secs: f64,
    pub stall_after_secs: f64,
    pub stall_cooldown_secs: f64,
    pub tick_secs: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            rotate_after_secs: ROTATE_AFTER_SECS,
            force_after_secs: FORCE_AFTER_SECS,
            hard_after_secs: HARD_AFTER_SECS,
            go_away_margin_secs: GO_AWAY_MARGIN_SECS,
            quiet_secs: QUIET_SECS,
            preroll_secs: PREROLL_SECS,
            final_wait_secs: FINAL_WAIT_SECS,
            replay_max_secs: REPLAY_MAX_SECS,
            ring_secs: RING_SECS,
            idle_ping_secs: IDLE_PING_SECS,
            retire_grace_secs: RETIRE_GRACE_SECS,
            retire_max_secs: RETIRE_MAX_SECS,
            standby_retry_secs: STANDBY_RETRY_SECS,
            connect_timeout_secs: CONNECT_TIMEOUT_SECS,
            recover_delays_secs: RECOVER_DELAYS_SECS.to_vec(),
            split_wait_secs: SPLIT_WAIT_SECS,
            nudge_after_secs: NUDGE_AFTER_SECS,
            stall_after_secs: STALL_AFTER_SECS,
            stall_cooldown_secs: STALL_COOLDOWN_SECS,
            tick_secs: TICK_SECS,
        }
    }
}

struct RingEntry {
    seq: u64,
    at: f64,
    audio: Vec<u8>,
    wanted: bool,
}

#[derive(Default)]
struct State {
    line: Option<Arc<Line>>,
    standby: Option<Arc<Line>>,
    retiring: Vec<Arc<Line>>,
    line_count: u64,
    supervisor: Option<TaskId>,
    opening: Option<TaskId>,
    opening_done: bool,
    recovering: Option<TaskId>,
    recovering_done: bool,
    helpers: Vec<TaskId>,
    recover_from: f64,
    standby_retry_at: f64,
    rotate_requested: bool,
    // Key do lines ek saath nahi kholne deti: pehle purani band, phir nayi.
    break_first: bool,
    // Waqt khatam ho raha hai: agle jumle ke waqfe (VAD chup) par line badlo.
    pause_due: bool,
    // Lamba jumla: is waqt tak lafzon ke beech ki khamoshi par line badalni hai.
    split_due: Option<f64>,
    closing: bool,
    // Atki line ki wajah se aakhri nayi line kab kholi.
    stall_recovered_at: f64,
    ring: VecDeque<RingEntry>,
    ring_seq: u64,
    // VAD ka haal.
    speaking: bool,
    utt_start: f64,
    utt_starts: VecDeque<f64>,
    quiet_since: f64,
    speech_level: f64,
    stats: Stats,
}

impl State {
    fn new(now: f64) -> Self {
        Self {
            stall_recovered_at: f64::NEG_INFINITY,
            quiet_since: now,
            ..Default::default()
        }
    }
}

struct Shared {
    cloud: bool,
    gate_settings: GateSettings,
    gate: SyncMutex<Option<SpeechGate>>,
    gate_open: AtomicBool,
    now: Clock,
    limits: RwLock<Limits>,
    state: SyncMutex<State>,
    /// Python ka `self._lock`: sends ek ke baad ek.
    lock: tokio::sync::Mutex<()>,
    tasks: Arc<dyn TaskManager>,
    connector: Arc<dyn LiveConnector>,
    vad_loader: VadLoader,
    settings: SttSettings,
    sample_rate: AtomicU32,
    event: Option<EventHandler>,
    sink: Arc<dyn FrameSink>,
    user_id: String,
}

/// Pipecat ka GeminiSTTService, magar Google ki line badalti rehti hai aur baat-cheet nahi kat-ti.
#[derive(Clone)]
pub struct SeamlessGeminiSttService {
    shared: Arc<Shared>,
}

impl SeamlessGeminiSttService {
    /// Python ke `__init__(cloud=False, gate=None, **kwargs)` ka hissa.
    ///
    /// `connector`, `tasks` aur `sink` pipecat/base ke seam hain (neeche traits).
    pub fn new(
        connector: Arc<dyn LiveConnector>,
        tasks: Arc<dyn TaskManager>,
        sink: Arc<dyn FrameSink>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                cloud: false,
                // `None` / band = har tukra Google ko (purana tareeqa).
                gate_settings: GateSettings::disabled(),
                gate: SyncMutex::new(None),
                gate_open: AtomicBool::new(false),
                now: Arc::new(monotonic),
                limits: RwLock::new(Limits::default()),
                state: SyncMutex::new(State::new(0.0)),
                lock: tokio::sync::Mutex::new(()),
                tasks,
                connector,
                vad_loader: Arc::new(
                    |_: VadParams, _: u32| -> Option<Box<dyn VadDetector>> { None },
                ),
                settings: SttSettings::default(),
                sample_rate: AtomicU32::new(0),
                event: None,
                sink,
                user_id: String::new(),
            }),
        }
    }

    pub fn with_cloud(mut self, cloud: bool) -> Self {
        self.shared_mut(|shared| shared.cloud = cloud);
        self
    }

    pub fn with_gate(mut self, gate: GateSettings) -> Self {
        self.shared_mut(|shared| shared.gate_settings = gate);
        self
    }

    pub fn with_clock(mut self, now: Clock) -> Self {
        self.shared_mut(|shared| shared.now = now);
        self
    }

    pub fn with_vad_loader(mut self, loader: VadLoader) -> Self {
        self.shared_mut(|shared| shared.vad_loader = loader);
        self
    }

    pub fn with_settings(mut self, settings: SttSettings) -> Self {
        self.shared_mut(|shared| shared.settings = settings);
        self
    }

    pub fn with_sample_rate(self, rate: u32) -> Self {
        self.shared.sample_rate.store(rate, Ordering::SeqCst);
        self
    }

    pub fn with_event_handler(mut self, handler: EventHandler) -> Self {
        self.shared_mut(|shared| shared.event = Some(handler));
        self
    }

    pub fn with_user_id(mut self, user_id: impl Into<String>) -> Self {
        self.shared_mut(|shared| shared.user_id = user_id.into());
        self
    }

    /// Constructor ke waqt `Shared` akela hota hai. Clone ke baad set nahi hota.
    ///
    /// shortcut: cloned service par builder chalta nahi, upgrade to interior mutability.
    fn shared_mut(&mut self, set: impl FnOnce(&mut Shared)) {
        if let Some(shared) = Arc::get_mut(&mut self.shared) {
            set(shared);
        }
    }

    // ── Pipecat ke darwaze ───────────────────────────────────────────────────

    /// Pehli line. Ye na khule to session shuru hi nahi hoti (pehle jaisa).
    pub async fn connect(&self) -> EarsResult<()> {
        {
            let state = self.shared.state.lock();
            if state.line.is_some() || state.supervisor.is_some() {
                return Ok(());
            }
        }
        let now = (self.shared.now)();
        {
            let mut state = self.shared.state.lock();
            state.closing = false;
            state.quiet_since = now;
        }
        self.prepare_gate().await;
        let line = self.open_line().await?;
        self.activate(&line);
        self.call_event_handler("on_connected").await;
        let this = self.clone();
        let task = self.shared.tasks.create_task(
            Box::pin(async move { this.supervise().await }),
            "stonic-ears",
        );
        self.shared.state.lock().supervisor = Some(task);
        Ok(())
    }

    pub async fn disconnect(&self) {
        self.shared.state.lock().closing = true;
        let tasks = {
            let mut state = self.shared.state.lock();
            [
                state.supervisor.take(),
                state.opening.take(),
                state.recovering.take(),
            ]
        };
        for task in tasks.into_iter().flatten() {
            self.shared.tasks.cancel_task(task).await;
        }
        // Band hoti lines ko poora band hone do (beech mein kaata to socket latka
        // rehta). Python helpers ko 2 s deta hai; yahan TaskManager sirf cancel
        // jaanta hai, is liye seedha cancel (neeche "not 1:1" mein likha hai).
        let helpers: Vec<TaskId> = std::mem::take(&mut self.shared.state.lock().helpers);
        for task in helpers {
            self.shared.tasks.cancel_task(task).await;
        }
        let (lines, had_line) = {
            let mut state = self.shared.state.lock();
            let had_line = state.line.is_some();
            let mut lines: Vec<Arc<Line>> = Vec::new();
            if let Some(line) = state.line.take() {
                lines.push(line);
            }
            if let Some(line) = state.standby.take() {
                lines.push(line);
            }
            lines.extend(state.retiring.drain(..));
            (lines, had_line)
        };
        self.shared.state.lock().ring.clear();
        self.shared.gate_open.store(false, Ordering::SeqCst);
        let stats = self.stats();
        let (heard, sent) = (stats.heard_secs, stats.sent_secs);
        if heard != 0.0 && had_line {
            log::info!(
                "Kaan: {:.0} s suna, {:.0} s Google ko gaya ({:.0}% bachat; gate {}, {:.0} dafa khula)",
                heard,
                sent,
                (100.0 * (1.0 - sent / heard)).max(0.0),
                if self.gate_active() { "on" } else { "off" },
                stats.gate_opens
            );
        }
        for line in lines {
            self.close_line(&line).await;
        }
        if had_line {
            self.call_event_handler("on_disconnected").await;
        }
    }

    /// Settings badlin (zubaan, khaas lafz): nayi line nayi settings se, khamoshi mein.
    pub async fn do_reconnect(&self) -> EarsResult<()> {
        if self.shared.state.lock().closing {
            return Ok(());
        }
        let (line_none, recovering_running) = {
            let state = self.shared.state.lock();
            (state.line.is_none(), state.recovering.is_some() && !state.recovering_done)
        };
        if line_none && !recovering_running {
            return self.connect().await;
        }
        self.shared.state.lock().rotate_requested = true;
        let standby = self.shared.state.lock().standby.take();
        if let Some(standby) = standby {
            self.close_line(&standby).await;
        }
        Ok(())
    }

    pub async fn process_frame(&self, frame: Frame) {
        match frame {
            Frame::VadUserStartedSpeaking { start_secs } => self.vad_started(start_secs),
            Frame::VadUserStoppedSpeaking => self.vad_stopped(),
            Frame::InputAudioRaw { audio } => self.send_audio(&audio).await,
            Frame::Turn(_) => {}
        }
        // Base GeminiSTTService ka process_frame (frames aage bhejna) FrameSink ka
        // kaam hai; yahan sirf VAD ka hissa port hua hai.
    }

    fn vad_started(&self, start_secs: f64) {
        let mut state = self.shared.state.lock();
        state.speaking = true;
        state.utt_start = (self.shared.now)() - start_secs;
        if state.utt_starts.len() == 20 {
            state.utt_starts.pop_front();
        }
        state.utt_starts.push_back(state.utt_start);
    }

    fn vad_stopped(&self) {
        let mut state = self.shared.state.lock();
        state.speaking = false;
        state.quiet_since = (self.shared.now)();
    }

    async fn send_audio(&self, audio: &[u8]) {
        let now = (self.shared.now)();
        let rate = self.rate_or_default();
        {
            self.shared.state.lock().stats.heard_secs +=
                audio.len() as f64 / (2.0 * rate as f64);
        }
        let wanted = self.wanted(audio);
        let entry = self.remember(now, audio, wanted);
        let gap = self.is_gap(rms(audio));
        let split_due = self.shared.state.lock().split_due;
        if let Some(due) = split_due {
            if gap || now >= due {
                let standby = self.shared.state.lock().standby.clone();
                if let Some(standby) = standby.filter(|line| !line.is_dead()) {
                    self.switch(&standby, "split", false).await;
                } else {
                    self.shared.state.lock().split_due = None;
                }
            }
        }
        if !wanted {
            if self.shared.gate_open.swap(false, Ordering::SeqCst) {
                // Bolna (aur us ke baad ka thehrao) khatam: jo suna wo Google abhi
                // likh de, phir bhejna band — line ko sirf `ping_idle` zinda rakhta hai.
                self.send_finalization_signal().await;
            }
            return;
        }
        let mut preroll: Vec<Vec<u8>> = Vec::new();
        if !self.shared.gate_open.load(Ordering::SeqCst) {
            self.shared.gate_open.store(true, Ordering::SeqCst);
            if self.gate_active() {
                self.shared.state.lock().stats.gate_opens += 1.0;
                preroll = self.take_preroll(now, entry);
            }
        }
        let mime = format!("audio/pcm;rate={rate}");
        let mut failed: Option<(Arc<Line>, EarsError)> = None;
        {
            let _guard = self.shared.lock.lock().await;
            let line = self.shared.state.lock().line.clone();
            let Some(line) = line else {
                return; // line jur rahi hai: ye awaaz yaad-dasht se dobara jayegi
            };
            if line.is_dead() {
                return;
            }
            let per_piece = |piece: &[u8]| piece.len() as f64 / (2.0 * rate as f64);
            let mut sent = 0.0;
            for piece in &preroll {
                match line.session.send_audio(piece, &mime).await {
                    Ok(()) => sent += per_piece(piece),
                    Err(error) => {
                        failed = Some((line.clone(), error));
                        break;
                    }
                }
            }
            if failed.is_none() {
                match line.session.send_audio(audio, &mime).await {
                    Ok(()) => sent += per_piece(audio),
                    Err(error) => failed = Some((line.clone(), error)),
                }
            }
            if failed.is_none() {
                line.set_last_sent(now);
                self.shared.state.lock().stats.sent_secs += sent;
            }
        }
        if let Some((line, error)) = failed {
            self.line_lost(&line, &error.to_string()).await;
        }
    }

    // ── Khamoshi ka darwaza (gate) ───────────────────────────────────────────

    /// Gate chal raha hai? (band ho ya model na ho = har awaaz Google ko)
    pub fn gate_active(&self) -> bool {
        if !self.shared.gate_settings.enabled {
            return false;
        }
        self.shared
            .gate
            .lock()
            .as_ref()
            .is_some_and(SpeechGate::ready)
    }

    /// Is lamhe awaaz Google ko ja rahi hai?
    pub fn gate_open(&self) -> bool {
        self.shared.gate_open.load(Ordering::SeqCst)
    }

    async fn prepare_gate(&self) {
        if !self.shared.gate_settings.enabled || self.gate_active() {
            return;
        }
        let settings = self.shared.gate_settings.clone();
        let loader = self.shared.vad_loader.clone();
        let rate = self.rate_or_default();
        let prepared = tokio::task::spawn_blocking(move || {
            let mut gate = SpeechGate::new(settings, loader);
            gate.prepare(rate);
            gate
        })
        .await;
        match prepared {
            Ok(gate) if gate.ready() => *self.shared.gate.lock() = Some(gate),
            Ok(_) => log::warn!(
                "Kaan: gate ka VAD load nahi hua (koi detector nahi mila) — har awaaz Google ko (pehle jaisa)"
            ),
            Err(error) => log::warn!(
                "Kaan: gate ka VAD load nahi hua ({}) — har awaaz Google ko (pehle jaisa)",
                short_error(&error.to_string())
            ),
        }
    }

    /// Ye tukra Google ko jaye? Shak ho to haan.
    fn wanted(&self, audio: &[u8]) -> bool {
        if !self.gate_active() {
            return true;
        }
        let mut slot = self.shared.gate.lock();
        let result = {
            let Some(gate) = slot.as_mut() else {
                return true;
            };
            gate.voice(audio)
        };
        match result {
            // Turn wala VAD (kam hassaas, magar alag nazar) bole ke banda bol raha hai to bhi bhejo.
            Ok(voice) => voice || self.speaking(),
            Err(error) => {
                log::warn!(
                    "Kaan: gate ka VAD nakaam ({}) — ab har awaaz Google ko (pehle jaisa)",
                    short_error(&error)
                );
                *slot = None;
                true
            }
        }
    }

    /// Bolna abhi pakra gaya: us se pehle ki thori awaaz (pehla lafz na kate).
    fn take_preroll(&self, now: f64, current: u64) -> Vec<Vec<u8>> {
        let start = now - self.shared.gate_settings.preroll_secs;
        let mut state = self.shared.state.lock();
        let mut pieces = Vec::new();
        for entry in state.ring.iter_mut() {
            if entry.seq == current || entry.at < start || entry.wanted {
                continue;
            }
            // Ab ye Google ki hai — line badle to dobara bhi jaye.
            entry.wanted = true;
            pieces.push(entry.audio.clone());
        }
        pieces
    }

    fn rate_or_default(&self) -> u32 {
        let rate = self.shared.sample_rate.load(Ordering::SeqCst);
        if rate == 0 { 16000 } else { rate }
    }

    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate.load(Ordering::SeqCst)
    }

    pub fn set_sample_rate(&self, rate: u32) {
        self.shared.sample_rate.store(rate, Ordering::SeqCst);
    }

    /// User chup hua: jumla abhi likh do (Google ke apne intezar ke baghair).
    ///
    /// Line badalne ka waqt aa chuka ho to yahi sab se saaf lamha hai: jumla
    /// purani line par poora, agla jumla nayi line par shuru se.
    async fn send_finalization_signal(&self) {
        let mut failed: Option<(Arc<Line>, EarsError)> = None;
        let line = {
            let _guard = self.shared.lock.lock().await;
            let line = self.shared.state.lock().line.clone();
            match line {
                Some(line) if !line.is_dead() => {
                    if let Err(error) = line.session.send_stream_end().await {
                        failed = Some((line.clone(), error));
                    }
                    Some(line)
                }
                _ => return,
            }
        };
        if let Some((line, error)) = failed {
            self.line_lost(&line, &error.to_string()).await;
            return;
        }
        let line = line.expect("line checked above");
        let (pause_due, closing) = {
            let state = self.shared.state.lock();
            (state.pause_due, state.closing)
        };
        if !pause_due || closing {
            return;
        }
        if self.shared.state.lock().break_first {
            self.swap_in_place(&line, (self.shared.now)(), "pause").await;
            return;
        }
        let standby = self.shared.state.lock().standby.clone();
        if let Some(standby) = standby.filter(|line| !line.is_dead()) {
            self.switch(&standby, "pause", false).await;
        }
    }

    pub fn is_keepalive_ready(&self) -> bool {
        false // khamoshi ka apna intezam (ping_idle)
    }

    // ── Lines ───────────────────────────────────────────────────────────────

    fn mime(&self) -> String {
        format!("audio/pcm;rate={}", self.rate_or_default())
    }

    fn build_live_config(&self) -> LiveConfig {
        LiveConfig {
            model: self.shared.settings.model.clone(),
            sample_rate: self.rate_or_default(),
            languages: self.shared.settings.languages.clone(),
            phrases: self.shared.settings.phrases.clone(),
        }
    }

    async fn open_line(&self) -> EarsResult<Arc<Line>> {
        let model = self.shared.settings.model.clone();
        let config = self.build_live_config();
        let timeout = self.limits().connect_timeout_secs;
        let session = match tokio::time::timeout(
            std::time::Duration::from_secs_f64(timeout),
            self.shared.connector.connect(&model, &config),
        )
        .await
        {
            Ok(result) => result?,
            Err(_) => return Err(EarsError::new("TimeoutError: live connect timed out")),
        };
        let now = (self.shared.now)();
        let number = {
            let mut state = self.shared.state.lock();
            state.line_count += 1;
            state.stats.lines += 1.0;
            state.line_count
        };
        let line = Arc::new(Line::new(number, session, now));
        let this = self.clone();
        let listening = line.clone();
        let task = self.shared.tasks.create_task(
            Box::pin(async move { this.listen(listening).await }),
            &format!("stonic-ears-line-{number}"),
        );
        line.set_task(task);
        Ok(line)
    }

    fn activate(&self, line: &Arc<Line>) {
        let mut state = self.shared.state.lock();
        state.line = Some(line.clone());
        // Nayi line taaza hai: pichli line ke "badlo" wale ishare us par nahi.
        state.pause_due = false;
        state.split_due = None;
        state.rotate_requested = false;
    }

    async fn close_line(&self, line: &Arc<Line>) {
        if line.is_closed() {
            return;
        }
        line.mark_closed();
        match tokio::time::timeout(std::time::Duration::from_secs(5.0), line.session.close()).await {
            Ok(Ok(())) => {}
            // Band hoti line ki ghalti kisi kaam ki nahi.
            Ok(Err(error)) => log::debug!(
                "Kaan: line #{} band karte hue: {}",
                line.number,
                short_error(&error.to_string())
            ),
            Err(_) => log::debug!("Kaan: line #{} 5 s mein band nahi hui", line.number),
        }
        // Socket band = sunne wala task khud khatam. Rust TaskManager ke paas
        // sirf cancel hai, is liye seedha cancel (Python pehle 1 s wait karta hai).
        if let Some(task) = line.take_task() {
            self.shared.tasks.cancel_task(task).await;
        }
    }

    /// Line ke apne task ke andar se bhi band karna mehfooz rahe.
    fn close_later(&self, line: Arc<Line>) {
        let this = self.clone();
        let task = self.shared.tasks.create_task(
            Box::pin(async move { this.close_line(&line).await }),
            "stonic-ears-close",
        );
        self.shared.state.lock().helpers.push(task);
    }

    async fn listen(&self, line: Arc<Line>) {
        while !line.is_closed() {
            match line.session.next_message().await {
                Some(Ok(message)) => self.on_message(&line, message).await,
                Some(Err(error)) => {
                    // Har toot-na `line_lost` tay karta hai.
                    if !line.is_closed() {
                        self.line_lost(&line, &error.to_string()).await;
                    }
                    return;
                }
                None => {
                    if !line.is_closed() {
                        self.line_lost(&line, "Live receive khali lauta").await;
                    }
                    return;
                }
            }
        }
    }

    async fn on_message(&self, line: &Arc<Line>, message: LiveMessage) {
        let now = (self.shared.now)();
        if let Some(go_away) = &message.go_away {
            let left = seconds(go_away.time_left.as_ref());
            line.state.lock().deadline = Some(now + left.unwrap_or(GO_AWAY_DEFAULT_SECS));
            log::info!(
                "Kaan: Google ka go_away line #{} par ({} s baqi, line {:.0} s purani)",
                line.number,
                left.map(|value| format!("{value}")).unwrap_or_else(|| "?".to_string()),
                now - line.opened_at
            );
        }
        let Some(content) = &message.server_content else {
            return;
        };
        if let Some(interim) = &content.interim_input_transcription {
            if !interim.text.is_empty() {
                {
                    let mut state = line.state.lock();
                    if !state.open_text {
                        state.open_since = now;
                    }
                    state.open_text = true;
                    state.last_output_at = now;
                }
                if self.is_current(line) {
                    self.handle_interim_transcription(&interim.text, &message).await;
                }
            }
        }
        if let Some(final_text) = &content.input_transcription {
            if !final_text.text.is_empty() {
                {
                    let mut state = line.state.lock();
                    state.open_text = false;
                    state.open_since = 0.0;
                    state.last_output_at = now;
                    state.last_final_at = now;
                }
                let is_current = self.is_current(line);
                let keep_retiring = {
                    let state = self.shared.state.lock();
                    line.keep_finals() && state.retiring.iter().any(|old| Arc::ptr_eq(old, line))
                };
                if is_current || keep_retiring {
                    self.handle_input_transcription(&final_text.text, &message).await;
                } else {
                    log::debug!(
                        "Kaan: line #{} ka jumla chhora — wo awaaz nayi line ke paas hai ({} huroof)",
                        line.number,
                        final_text.text.chars().count()
                    );
                }
            }
        }
    }

    async fn line_lost(&self, line: &Arc<Line>, error: &str) {
        if line.is_dead() || line.is_closed() || self.shared.state.lock().closing {
            return;
        }
        line.state.lock().dead = true;
        let text = short_error(error);
        if !self.is_current(line) {
            let was_standby = {
                let mut state = self.shared.state.lock();
                if state.standby.as_ref().is_some_and(|old| Arc::ptr_eq(old, line)) {
                    state.standby = None;
                    state.standby_retry_at = (self.shared.now)() + self.limits().standby_retry_secs;
                    true
                } else {
                    state.retiring.retain(|old| !Arc::ptr_eq(old, line));
                    false
                }
            };
            if was_standby {
                log::info!(
                    "Kaan: tayyar khadi line #{} band hui ({text}) — baad mein nayi",
                    line.number
                );
            } else {
                log::debug!("Kaan: purani line #{} band: {text}", line.number);
            }
            self.close_later(line.clone());
            return;
        }
        let now = (self.shared.now)();
        let replay_from = self.replay_point(line, now);
        self.shared.state.lock().line = None;
        self.close_later(line.clone());
        if errors::is_permanent(&text, self.shared.cloud) {
            log::warn!(
                "Kaan: line #{} band — dobara jurna bekaar ({text})",
                line.number
            );
            self.give_up(&text, Some(error)).await;
            return;
        }
        log::warn!(
            "Kaan: chalti line #{} achanak band ({text}) — nayi line, beech ki awaaz dobara",
            line.number
        );
        self.start_recovery(replay_from);
    }

    /// Toot-ti line ke baad nayi line ko kahan se awaaz dobara jaye: jo likha nahi gaya wo sab.
    fn replay_point(&self, line: &Arc<Line>, now: f64) -> f64 {
        let mut start = now - self.limits().preroll_secs;
        let (speaking, utt_start, utt_starts) = {
            let state = self.shared.state.lock();
            (
                state.speaking,
                state.utt_start,
                state.utt_starts.iter().copied().collect::<Vec<f64>>(),
            )
        };
        if speaking {
            start = start.min(utt_start - self.limits().preroll_secs);
        }
        let (open_text, open_since, last_final_at, last_output_at, responsible_from) = {
            let state = line.state.lock();
            (
                state.open_text,
                state.open_since,
                state.last_final_at,
                state.last_output_at,
                state.responsible_from,
            )
        };
        if open_text && open_since != 0.0 {
            start = start.min((open_since - 1.5).max(last_final_at));
        }
        // Jo jumle bole gaye magar is line ne un par kuch nahi likha (line chup chaap mari ho).
        let answered = last_output_at.max(responsible_from);
        for began in utt_starts {
            if began > answered {
                start = start.min(began - self.limits().preroll_secs);
                break;
            }
        }
        // Is line se pehle ki awaaz pichhli line likh chuki — wo dobara nahi.
        start
            .max(responsible_from)
            .max(now - self.limits().ring_secs)
    }

    fn start_recovery(&self, replay_from: f64) {
        let mut state = self.shared.state.lock();
        if state.recovering.is_some() && !state.recovering_done {
            state.recover_from = state.recover_from.min(replay_from);
            return;
        }
        state.recover_from = replay_from;
        state.recovering_done = false;
        let this = self.clone();
        let task = self.shared.tasks.create_task(
            Box::pin(async move {
                this.recover().await;
                this.shared.state.lock().recovering_done = true;
            }),
            "stonic-ears-recover",
        );
        state.recovering = Some(task);
    }

    async fn recover(&self) {
        let mut last_error = "line nahi jur saki".to_string();
        for delay in self.limits().recover_delays_secs {
            if delay > 0.0 {
                tokio::time::sleep(std::time::Duration::from_secs_f64(delay)).await;
            }
            if self.shared.state.lock().closing {
                return;
            }
            let standby = {
                let mut state = self.shared.state.lock();
                if state.standby.as_ref().is_some_and(|line| !line.is_dead()) {
                    state.standby.take()
                } else {
                    state.standby = None;
                    None
                }
            };
            let line = match standby {
                Some(line) => line,
                None => match self.open_line().await {
                    Ok(line) => line,
                    Err(error) => {
                        last_error = short_error(&error.to_string());
                        if errors::is_permanent(&last_error, self.shared.cloud) {
                            self.give_up(&last_error, Some(last_error.as_str())).await;
                            return;
                        }
                        log::warn!("Kaan: nayi line nahi khuli ({last_error}) — dobara koshish");
                        continue;
                    }
                },
            };
            if self.shared.state.lock().closing {
                self.close_line(&line).await;
                return;
            }
            let mut replayed = 0.0;
            let mut failure: Option<EarsError> = None;
            let recover_from = self.shared.state.lock().recover_from;
            {
                let _guard = self.shared.lock.lock().await;
                self.activate(&line);
                line.set_responsible_from(recover_from);
                match self.replay(&line, Some(recover_from)).await {
                    Ok(secs) => {
                        replayed = secs;
                        if !self.speaking() && replayed > 0.0 {
                            // Jumla jur-ne ke dauran poora ho chuka: abhi likh do.
                            let _ = line.session.send_stream_end().await;
                        }
                    }
                    Err(error) => {
                        failure = Some(error);
                        line.state.lock().dead = true;
                        self.shared.state.lock().line = None;
                    }
                }
            }
            if let Some(error) = failure {
                last_error = short_error(&error.to_string());
                self.close_later(line);
                log::warn!(
                    "Kaan: nayi line par awaaz nahi gayi ({last_error}) — dobara koshish"
                );
                continue;
            }
            self.shared.state.lock().stats.recoveries += 1.0;
            log::info!(
                "Kaan: line #{} chalu — {replayed:.1} s awaaz dobara bheji, baat-cheet jaari",
                line.number
            );
            // Wrapper bhi set karta hai; yahan pehle set karna chhoti race band karta hai.
            self.shared.state.lock().recovering_done = true;
            return;
        }
        self.give_up(&last_error, None).await;
    }

    /// Ab baat-cheet nahi chal sakti: wohi ghalti jo pehle foran aati thi (errors.py: kaan = fatal).
    async fn give_up(&self, text: &str, _error: Option<&str>) {
        self.shared.state.lock().line = None;
        self.shared
            .sink
            .push_error(&format!("connection error: {text}"), true)
            .await;
    }

    /// Yaad-dasht ki awaaz (`start` ke baad ki) nayi line ko. Second lautata hai.
    async fn replay(&self, line: &Arc<Line>, start: Option<f64>) -> EarsResult<f64> {
        let Some(start) = start else {
            return Ok(0.0);
        };
        // Sirf wo awaaz jo Google ke liye thi — gate ne jo khamoshi roki wo dobara bhi nahi.
        let audio: Vec<u8> = {
            let state = self.shared.state.lock();
            state
                .ring
                .iter()
                .filter(|entry| entry.at >= start && entry.wanted)
                .flat_map(|entry| entry.audio.iter().copied())
                .collect()
        };
        if audio.is_empty() {
            return Ok(0.0);
        }
        let rate = self.rate_or_default();
        let step = (((rate as f64 * REPLAY_CHUNK_SECS) as usize) * 2).max(2);
        let mime = self.mime();
        let mut sent = 0.0;
        for piece in audio.chunks(step) {
            line.session.send_audio(piece, &mime).await?;
            sent += piece.len() as f64 / (2.0 * rate as f64);
        }
        line.set_last_sent((self.shared.now)());
        let seconds = audio.len() as f64 / (rate as f64 * 2.0);
        {
            let mut state = self.shared.state.lock();
            state.stats.sent_secs += sent;
            state.stats.replayed_secs += seconds;
        }
        Ok(seconds)
    }

    fn remember(&self, now: f64, audio: &[u8], wanted: bool) -> u64 {
        let mut state = self.shared.state.lock();
        let seq = state.ring_seq;
        state.ring_seq += 1;
        state.ring.push_back(RingEntry {
            seq,
            at: now,
            audio: audio.to_vec(),
            wanted,
        });
        let oldest = now - self.limits().ring_secs;
        while state.ring.front().is_some_and(|entry| entry.at < oldest) {
            state.ring.pop_front();
        }
        seq
    }

    /// Lafzon ke beech ki chhoti khamoshi? (lambe jumle mein line badalne ki jagah)
    fn is_gap(&self, level: f64) -> bool {
        let speaking = self.speaking();
        let mut state = self.shared.state.lock();
        if speaking && level > GAP_FLOOR_RMS {
            state.speech_level = if state.speech_level == 0.0 {
                level
            } else {
                0.9 * state.speech_level + 0.1 * level
            };
        }
        gap_decision(level, state.speech_level)
    }

    // ── Nigrani: line kab aur kaise badle ────────────────────────────────────

    async fn supervise(&self) {
        loop {
            let tick = self.limits().tick_secs;
            tokio::time::sleep(std::time::Duration::from_secs_f64(tick)).await;
            if let Err(error) = self.tick().await {
                // Nigrani kabhi na ruke.
                log::error!("Kaan ki nigrani mein ghalti: {error}");
            }
        }
    }

    async fn tick(&self) -> EarsResult<()> {
        let now = (self.shared.now)();
        self.tidy_retiring(now).await;
        self.ping_idle(now).await;
        let line = self.shared.state.lock().line.clone();
        let Some(line) = line else {
            return Ok(());
        };
        if line.is_dead() || self.shared.state.lock().closing {
            return Ok(());
        }
        {
            let state = self.shared.state.lock();
            if state.recovering.is_some() && !state.recovering_done {
                return Ok(());
            }
        }
        if self.watch_unfinished(&line, now).await {
            return Ok(()); // line atki thi: nayi line jur rahi hai
        }
        let age = now - line.opened_at;
        let deadline = line.deadline();
        let rotate_requested = self.shared.state.lock().rotate_requested;
        let limits = self.limits();
        if !(rotate_requested || age >= limits.rotate_after_secs || deadline.is_some()) {
            return Ok(());
        }
        let left = deadline.map(|deadline| deadline - now);
        let force = age >= limits.force_after_secs
            || left.is_some_and(|left| left <= limits.go_away_margin_secs);
        let hard = age >= limits.hard_after_secs || left.is_some_and(|left| left <= 4.0);
        let quiet = self.quiet(&line, now);
        let announce = {
            let mut state = self.shared.state.lock();
            if force && !state.pause_due {
                state.pause_due = true;
                true
            } else {
                false
            }
        };
        if announce {
            // Ab khamoshi ka intezar nahi: agle jumle ke waqfe par (send_finalization_signal).
            log::info!(
                "Kaan: line #{} {age:.0} s purani — agle waqfe par badlegi",
                line.number
            );
        }

        if self.shared.state.lock().break_first {
            if quiet {
                self.swap_in_place(&line, now, "quiet").await;
            } else if hard {
                self.swap_in_place(&line, now, "hard").await;
            }
            return Ok(());
        }

        let standby = self.shared.state.lock().standby.clone();
        let standby = match standby {
            Some(standby) if !standby.is_dead() => standby,
            _ => {
                self.shared.state.lock().standby = None;
                self.ensure_standby(now);
                if hard {
                    // Nayi line waqt par tayyar nahi: Google ke kaatne se behtar khud badalna.
                    self.swap_in_place(&line, now, "hard").await;
                }
                return Ok(());
            }
        };

        if quiet {
            self.switch(&standby, "quiet", false).await;
        } else if !hard || self.shared.state.lock().split_due.is_some() {
            return Ok(());
        } else if self.speaking() {
            // Google ke kaatne se pehle koi waqfa nahi aaya.
            if self.replay_ok(&line, now) {
                self.switch(&standby, "replay", false).await;
            } else {
                let mut deadline = now + limits.split_wait_secs;
                if let Some(left) = left {
                    deadline = deadline.min(now + (left - 3.0).max(0.0));
                }
                self.shared.state.lock().split_due = Some(deadline);
                log::info!(
                    "Kaan: line #{} lamba jumla, koi waqfa nahi — lafzon ke beech ki khamoshi par badlegi",
                    line.number
                );
            }
        } else {
            // Jumla poora hua magar Google ne abhi likha nahi: purani line likh kar band ho.
            self.switch(&standby, "quiet", true).await;
        }
        Ok(())
    }

    /// Kacha jumla jo Google ne poora nahi likha, aur user chup hai (upar 6).
    ///
    /// Pehle dobara "likh do"; us ke baad bhi kuch na aaye to line atki hui —
    /// nayi line, jumla shuru se. True = line nayi line ke hawale (recovery).
    async fn watch_unfinished(&self, line: &Arc<Line>, now: f64) -> bool {
        if !line.open_text() || self.speaking() {
            return false;
        }
        let (nudged_at, last_output_at) = {
            let state = line.state.lock();
            (state.nudged_at, state.last_output_at)
        };
        if nudged_at <= last_output_at {
            // Is likhai ke baad abhi dobara nahi kaha. VAD ne bolna na pakra ho to sirf likhai se ginti.
            let quiet_since = self.shared.state.lock().quiet_since;
            if now - last_output_at.max(quiet_since) < self.limits().nudge_after_secs {
                return false;
            }
            let mut failed: Option<EarsError> = None;
            {
                let _guard = self.shared.lock.lock().await;
                if !self.is_current(line) || line.is_dead() {
                    return false;
                }
                match line.session.send_stream_end().await {
                    Ok(()) => line.state.lock().nudged_at = now,
                    Err(error) => failed = Some(error),
                }
            }
            if let Some(error) = failed {
                self.line_lost(line, &error.to_string()).await;
                return true;
            }
            self.shared.state.lock().stats.nudges += 1.0;
            log::info!(
                "Kaan: line #{} ka jumla adhoora reh gaya (user chup) — Google ko dobara 'likh do'",
                line.number
            );
            return false;
        }
        if now - nudged_at < self.limits().stall_after_secs {
            return false;
        }
        if now - self.shared.state.lock().stall_recovered_at
            < self.limits().stall_cooldown_secs
        {
            return false; // abhi abhi nayi line khuli thi: shor par bar bar nahi
        }
        self.shared.state.lock().stall_recovered_at = now;
        self.shared.state.lock().stats.stalls += 1.0;
        log::warn!(
            "Kaan: line #{} ne {:.1} s se jumla poora nahi likha — line atki, nayi line par jumla shuru se",
            line.number,
            now - last_output_at
        );
        self.line_lost(line, "jumla poora nahi likha gaya (line atki)")
            .await;
        true
    }

    fn quiet(&self, line: &Arc<Line>, now: f64) -> bool {
        if self.speaking() || now - self.shared.state.lock().quiet_since < self.limits().quiet_secs
        {
            return false;
        }
        let (open_text, last_output_at) = {
            let state = line.state.lock();
            (state.open_text, state.last_output_at)
        };
        !(open_text && now - last_output_at < self.limits().final_wait_secs)
    }

    /// Chalta jumla shuru se nayi line ko bheja ja sakta hai, bina kisi lafz ko dohraye?
    fn replay_ok(&self, line: &Arc<Line>, now: f64) -> bool {
        let (utt_start, ring_secs) = {
            let state = self.shared.state.lock();
            (state.utt_start, self.limits().ring_secs)
        };
        let start = utt_start - self.limits().preroll_secs;
        if now - start > self.limits().replay_max_secs.min(ring_secs - 1.0) {
            return false;
        }
        if start < line.responsible_from() {
            return false; // jumle ka shuru pichhli line ke paas tha
        }
        if line.last_final_at() >= start {
            return false; // Google is jumle ka kuch hissa likh chuka
        }
        !(line.open_text() && line.open_since() < start) // pichla jumla abhi likha ja raha
    }

    fn ensure_standby(&self, now: f64) {
        let mut state = self.shared.state.lock();
        if state.opening.is_some() && !state.opening_done {
            return;
        }
        if now < state.standby_retry_at {
            return;
        }
        state.opening_done = false;
        let this = self.clone();
        let task = self.shared.tasks.create_task(
            Box::pin(async move {
                this.prepare_standby().await;
                this.shared.state.lock().opening_done = true;
            }),
            "stonic-ears-standby",
        );
        state.opening = Some(task);
    }

    async fn prepare_standby(&self) {
        let line = match self.open_line().await {
            Ok(line) => line,
            Err(error) => {
                let text = short_error(&error.to_string());
                self.shared.state.lock().standby_retry_at =
                    (self.shared.now)() + self.limits().standby_retry_secs;
                if errors::is_rate_limited(&text, self.shared.cloud) {
                    self.shared.state.lock().break_first = true;
                    log::info!(
                        "Kaan: key do lines ek saath nahi kholne deti ({text}) — khamoshi mein pehle purani band, phir nayi"
                    );
                } else {
                    log::warn!(
                        "Kaan: nayi line nahi khuli ({text}) — {:.0} s baad dobara",
                        self.limits().standby_retry_secs
                    );
                }
                return;
            }
        };
        if self.shared.state.lock().closing {
            self.close_line(&line).await;
            return;
        }
        self.shared.state.lock().standby = Some(line.clone());
        let current = self.shared.state.lock().line.clone();
        if let Some(current) = current {
            log::info!(
                "Kaan: nayi line #{} tayyar (chalti line #{} {:.0} s purani)",
                line.number,
                current.number,
                (self.shared.now)() - current.opened_at
            );
        }
    }

    /// Mic nayi line par.
    ///
    /// `mode`:  quiet   khamoshi ka lamha — pichli 0.5 s saath, purani ka baad ka likha nahi
    ///          pause   jumlon ke beech ka waqfa — purani apna jumla likhti hai, nayi agla
    ///          replay  koi waqfa nahi aaya — chalta jumla shuru se nayi line ko
    ///          split   aakhri raasta — lafzon ke beech
    async fn switch(
        &self,
        new: &Arc<Line>,
        mode: &str,
        keep_old_finals: bool,
    ) {
        let mut failure: Option<EarsError> = None;
        let mut replayed = 0.0;
        let mut old_number = 0;
        let mut new_number = 0;
        let mut keep = false;
        let mut now = 0.0f64;
        {
            let _guard = self.shared.lock.lock().await;
            let old = self.shared.state.lock().line.clone();
            let Some(old) = old else {
                return;
            };
            if Arc::ptr_eq(&old, new) || new.is_dead() || old.is_dead() {
                return;
            }
            now = (self.shared.now)();
            let start: Option<f64> = match mode {
                "quiet" => Some(now - self.limits().preroll_secs),
                "pause" => Some(now - PAUSE_PREROLL_SECS),
                "replay" => Some(self.shared.state.lock().utt_start - self.limits().preroll_secs),
                _ => None,
            };
            keep = match mode {
                "quiet" => keep_old_finals || old.open_text(),
                "replay" => false,
                _ => true,
            };
            self.activate(new);
            new.set_responsible_from(start.unwrap_or(now));
            {
                let mut state = self.shared.state.lock();
                if state.standby.as_ref().is_some_and(|line| Arc::ptr_eq(line, new)) {
                    state.standby = None;
                }
            }
            old.set_retired_at(now);
            old.set_keep_finals(keep);
            self.shared.state.lock().retiring.push(old.clone());
            match self.replay(new, start).await {
                Ok(secs) => replayed = secs,
                Err(error) => failure = Some(error),
            }
            // Purani line: jo jumla adhoora hai wo abhi likh de (keep_finals par aage jata hai).
            let _ = old.session.send_stream_end().await;
            old_number = old.number;
            new_number = new.number;
        }
        if let Some(error) = failure {
            self.line_lost(new, &error.to_string()).await;
            return;
        }
        self.shared.state.lock().stats.switches += 1.0;
        let reason = match mode {
            "quiet" => "khamoshi mein",
            "pause" => "jumlon ke beech ke waqfe par",
            "replay" => "jumla shuru se dobara",
            "split" => "lafzon ke beech",
            other => other,
        };
        log::info!(
            "Kaan: line #{old_number} -> #{new_number} ({reason}; purani {:.0} s, {replayed:.1} s awaaz saath{})",
            now,
            if keep { ", purane jumle aage" } else { "" }
        );
    }

    /// Nayi line saath nahi khul sakti: purani band, phir nayi — beech ki awaaz yaad-dasht se.
    ///
    /// `mode`: quiet (khamoshi) | pause (jumlon ke beech ka waqfa) | hard (Google ke kaatne se pehle).
    async fn swap_in_place(&self, line: &Arc<Line>, now: f64, mode: &str) {
        let mut replay_from = now - self.limits().preroll_secs;
        {
            let _guard = self.shared.lock.lock().await;
            if !self.is_current(line) || line.is_dead() {
                return;
            }
            let (speaking, utt_start) = {
                let state = self.shared.state.lock();
                (state.speaking, state.utt_start)
            };
            let keep = if mode == "pause" {
                replay_from = now - PAUSE_PREROLL_SECS;
                true
            } else if mode == "hard" && speaking && self.replay_ok(line, now) {
                replay_from = utt_start - self.limits().preroll_secs;
                false
            } else if mode == "hard" && speaking {
                replay_from = now;
                true
            } else {
                line.open_text()
            };
            {
                let mut state = self.shared.state.lock();
                state.line = None;
                state.pause_due = false;
                state.split_due = None;
                state.rotate_requested = false;
            }
            line.set_retired_at(now);
            line.set_keep_finals(keep);
            self.shared.state.lock().retiring.push(line.clone());
            let _ = line.session.send_stream_end().await;
        }
        let reason = match mode {
            "quiet" => "khamoshi mein",
            "pause" => "jumlon ke beech ke waqfe par",
            "hard" => "waqt khatam",
            other => other,
        };
        log::info!(
            "Kaan: line #{} badal rahe hain — pehle purani band, phir nayi ({reason})",
            line.number
        );
        self.start_recovery(replay_from.max(now - self.limits().ring_secs));
    }

    async fn tidy_retiring(&self, now: f64) {
        let mut close: Vec<Arc<Line>> = Vec::new();
        {
            let mut state = self.shared.state.lock();
            state.retiring.retain(|line| {
                let settled = !line.open_text()
                    && now - line.retired_at().max(line.last_output_at())
                        >= self.limits().retire_grace_secs;
                let drop_it = !line.keep_finals()
                    || line.is_dead()
                    || settled
                    || now - line.retired_at() >= self.limits().retire_max_secs;
                if drop_it {
                    close.push(line.clone());
                }
                !drop_it
            });
            // Tayyar khadi line bhi Google ke 10 minute mein gin-ti hai: bohat purani ho to nayi.
            let standby = state.standby.clone();
            if let Some(standby) = standby {
                if !standby.is_dead() && now - standby.opened_at >= STANDBY_MAX_AGE_SECS {
                    state.standby = None;
                    log::info!(
                        "Kaan: tayyar khadi line #{} purani ho gayi — nayi khulegi",
                        standby.number
                    );
                    close.push(standby);
                }
            }
        }
        for line in close {
            self.close_later(line);
        }
    }

    /// Jis line par der se awaaz nahi gayi (tayyar khadi line, ya mic chup) usay halki khamoshi.
    async fn ping_idle(&self, now: f64) {
        let rate = self.sample_rate();
        if rate == 0 {
            return;
        }
        let silence = vec![0u8; ((rate as f64 * PING_AUDIO_SECS) as usize) * 2];
        let lines: Vec<Arc<Line>> = {
            let state = self.shared.state.lock();
            [state.line.clone(), state.standby.clone()]
                .into_iter()
                .flatten()
                .collect()
        };
        let mime = self.mime();
        for line in lines {
            if line.is_dead() || now - line.last_sent() < self.limits().idle_ping_secs {
                continue;
            }
            let mut failed: Option<EarsError> = None;
            {
                let _guard = self.shared.lock.lock().await;
                if line.is_dead() {
                    continue;
                }
                match line.session.send_audio(&silence, &mime).await {
                    Ok(()) => {
                        line.set_last_sent(now);
                        self.shared.state.lock().stats.sent_secs += PING_AUDIO_SECS;
                    }
                    Err(error) => failed = Some(error),
                }
            }
            if let Some(error) = failed {
                self.line_lost(&line, &error.to_string()).await;
            }
        }
    }

    // ── Base ke chhote hisse ─────────────────────────────────────────────────

    async fn handle_interim_transcription(&self, text: &str, _message: &LiveMessage) {
        let _ = self
            .shared
            .sink
            .push_frame(OutputFrame::InterimTranscription {
                text: text.to_string(),
            })
            .await;
    }

    async fn handle_input_transcription(&self, text: &str, _message: &LiveMessage) {
        let _ = self
            .shared
            .sink
            .push_frame(OutputFrame::Transcription {
                text: text.to_string(),
                user_id: self.shared.user_id.clone(),
                timestamp: time_now_iso8601(),
                // Gemini Live ka pakka jumla aakhri hota hai (pipecat base).
                finalized: true,
            })
            .await;
    }

    async fn call_event_handler(&self, name: &str) {
        let event = self.shared.event.clone();
        if let Some(event) = event {
            event(name).await;
        }
    }

    // ── Chhote accessors ─────────────────────────────────────────────────────

    fn limits(&self) -> Limits {
        self.shared.limits.read().clone()
    }

    /// Tests ke liye: haddein badlo (Python tests attributes set karte hain).
    pub fn set_limits(&self, limits: Limits) {
        *self.shared.limits.write() = limits;
    }

    pub fn stats(&self) -> Stats {
        self.shared.state.lock().stats.clone()
    }

    fn speaking(&self) -> bool {
        self.shared.state.lock().speaking
    }

    fn is_current(&self, line: &Arc<Line>) -> bool {
        self.shared
            .state
            .lock()
            .line
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, line))
    }
}

/// Lambe jumle mein beech ki khamoshi ka faisla (RMS aur chalte speech level se).
pub fn gap_decision(level: f64, speech_level: f64) -> bool {
    level < GAP_FLOOR_RMS.max(GAP_SPEECH_RATIO * speech_level)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_reads_google_durations() {
        assert_eq!(seconds(Some(&Value::from(59))), Some(59.0));
        assert_eq!(seconds(Some(&Value::from(1.5))), Some(1.5));
        assert_eq!(seconds(Some(&Value::from("59s"))), Some(59.0));
        assert_eq!(seconds(Some(&Value::from(" 1.5 s "))), Some(1.5));
        assert_eq!(seconds(Some(&Value::from("soon"))), None);
        assert_eq!(seconds(None), None);
        assert_eq!(seconds(Some(&Value::Bool(true))), Some(1.0));
    }

    #[test]
    fn rms_is_zero_for_silence_and_short_audio() {
        assert_eq!(rms(&[]), 0.0);
        assert_eq!(rms(&[0]), 0.0);
        assert_eq!(rms(&[0, 0, 0, 0]), 0.0);
        // 3 samples ka RMS: sqrt((100^2 + (-100)^2 + 200^2)/3)
        let audio: Vec<u8> = [100i16, -100, 200]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let expected = (((100.0f64).powi(2) + (100.0f64).powi(2) + (200.0f64).powi(2)) / 3.0).sqrt();
        assert!((rms(&audio) - expected).abs() < 0.01);
    }

    #[test]
    fn gap_decision_uses_floor_or_share_of_speech() {
        assert!(gap_decision(50.0, 0.0));
        assert!(!gap_decision(500.0, 0.0));
        // Speech level 5000 -> hadd 1000 (0.2 ka hissa), floor 200 se upar.
        assert!(gap_decision(900.0, 5000.0));
        assert!(!gap_decision(1200.0, 5000.0));
    }

    #[test]
    fn gate_settings_defaults_match_settings_toml() {
        let settings = GateSettings::default();
        assert!(settings.enabled);
        assert_eq!(settings.confidence, 0.5);
        assert_eq!(settings.min_volume, 0.35);
        assert_eq!(settings.start_secs, 0.06);
        assert_eq!(settings.hangover_secs, 0.8);
        assert_eq!(settings.preroll_secs, 1.0);
        assert!(!GateSettings::disabled().enabled);
    }

    struct FixedVad(VadState);
    impl VadDetector for FixedVad {
        fn run_analyzer(&mut self, _audio: &[u8]) -> Result<VadState, String> {
            Ok(self.0)
        }
    }

    #[test]
    fn speech_gate_reports_speaking_and_stopping_only() {
        let loader: VadLoader = Arc::new(
            |_: VadParams, _: u32| -> Option<Box<dyn VadDetector>> {
                Some(Box::new(FixedVad(VadState::Speaking)))
            },
        );
        let mut gate = SpeechGate::new(GateSettings::default(), loader);
        assert!(!gate.ready());
        gate.prepare(16000);
        assert!(gate.ready());
        assert_eq!(gate.voice(&[0, 0]), Ok(true));
    }

    #[test]
    fn speech_gate_without_model_is_not_ready() {
        let loader: VadLoader =
            Arc::new(|_: VadParams, _: u32| -> Option<Box<dyn VadDetector>> { None });
        let mut gate = SpeechGate::new(GateSettings::default(), loader);
        gate.prepare(16000);
        assert!(!gate.ready());
        assert!(gate.voice(&[0, 0]).is_err());
    }

    #[test]
    fn short_error_collapses_and_clips() {
        assert_eq!(short_error("  a   b  "), "a b");
        assert_eq!(short_error(""), "Error");
        assert_eq!(short_error(&"x".repeat(400)).chars().count(), 300);
    }
}
