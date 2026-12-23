//! Ek voice session ki poori pipeline: sunna -> dimagh -> bolna.
//!
//!     mic (app, echo cancel)
//!       -> SeamlessGeminiSTTService  Google transcribe-live: awaaz -> text (ears.py:
//!                                    Google ki ~10 min wali line chup chaap badalti hai)
//!       -> user aggregator         Silero VAD + Smart Turn + Google ka poora jumla
//!                                  (turns.py): "user chup hua?"
//!       -> dimagh                  jawab, lafz ba lafz
//!       -> awaaz                   text -> Charon / Aoede ki awaaz
//!       -> speaker (app)
//!
//! Ye Voice Lab (voice-lab/lab/pipeline.py) ki pipeline hai, hoobahoo: wohi
//! services, wohi tarteeb, wohi numbers. Har hissa Pipecat ka bana banaya service
//! hai. Yahan jo alag hai:
//!   - settings app se aati hain (raasta, chabiyan, dimagh, kirdar), .env se nahi
//!   - do raaste (config.py ke sar-e-warq par tafseel):
//!       Fonix Cloud   teeno hisse hamare gateway se, user ke plan ke andar
//!       apni keys      dimagh Claude / Gemini / Groq; awaaz Gemini Live ya 3.8 TTS
//!   - koi recording nahi: user ki awaaz aur baatein disk par nahi jatin
//!   - dimagh Claude ho to wo kaam bhi karta hai (agent.py — Claude Agent SDK):
//!     PowerShell, files, Fonix ke apne tools (yaadash, web search…) jo app ke
//!     andar chalte hain (bridge.py), aur screen ke haath — mouse / keyboard
//!     (screen.py). Baqi dimagh sirf bolte hain, jaise pehle.
//!
//! Port of `pipeline.py`. Pipecat Python-only hai, is liye us ki chhoti shakalein
//! yahan local types/traits hain (neeche "pipecat ke chhote roop"): [`Frame`],
//! [`Worker`], [`LlmService`], [`LlmContext`], [`PipelineParams`], [`PipelineWorker`],
//! [`SmallWebRTCRequest`]/[`SmallWebRTCRequestHandler`]. Asli jaal (WebRTC, Google
//! Live, Pipecat ka runner) bahar se [`WebRtcBackend`], [`LiveConnector`],
//! [`FrameSink`], [`AgentFactory`] aur [`ChatLlmFactory`] se lagti hai. Jo nahi laga,
//! wo saaf `Err`/`false` deta hai — kabhi jhoothi kaamyabi nahi.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use parking_lot::Mutex as SyncMutex;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use crate::aim::Aimer;
use crate::bridge::{AppChannel, AppWorker, ToolBridge};
use crate::clip_ears::{
    ClipError, ClipOutput, ClipSttService, ClipTranscriber, ClipTurnListener, CloudClipTranscriber,
    DirectClipTranscriber, GeminiFileClient, Notify,
};
use crate::config::{self, AUDIO_IN_SAMPLE_RATE, AUDIO_OUT_SAMPLE_RATE, ConfigError, Settings};
use crate::ears::{
    EarsError, EarsResult, FrameSink, GateSettings, LiveConfig, LiveConnector, LiveLine,
    OutputFrame, SeamlessGeminiSttService, SttSettings,
};
use crate::errors::{self, ErrorCode};
use crate::floor::Floor;
use crate::gemini_relay;
use crate::hands::shared_hands;
use crate::schedules;
use crate::screen::ScreenTools;
use crate::turns::{
    Clock, EMPTY_TURN_CUE, PushToTalkStopStrategy, StonicTurnStopStrategy, TaskManager,
    TokioTaskManager, monotonic,
};

pub const FIRST_AUDIO_PATIENCE_SECS: f64 = 8.0;

// ── pipecat ke chhote roop ───────────────────────────────────────────────────

/// Pipecat ke wo frames jo pipeline khud banati ya aage bhejti hai.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// Mic ka tukra (base input service ise wohi VAD/processing raaste se chalati hai).
    InputAudioRaw {
        audio: Vec<u8>,
        sample_rate: u32,
        num_channels: u32,
    },
    /// Push-to-talk: app ne "shuru" kaha (baari ka ishara).
    ProposedUserStartedSpeaking,
    /// Push-to-talk: app ne "khatam" kaha.
    ProposedUserStoppedSpeaking,
    /// Context mein paigham daal kar dimagh chalao (`LLMMessagesAppendFrame`).
    LlmMessagesAppend { messages: Vec<Value>, run_llm: bool },
    /// Sirf dimagh chalao (`LLMRunFrame`).
    LlmRun,
    /// App ko khabar data channel par (`RTVIServerMessageFrame`).
    RtviServerMessage { data: Value },
    /// Fonix bolna shuru kiya (`BotStartedSpeakingFrame`) — shuru ka hisaab.
    BotStartedSpeaking,
}

/// Pipecat ka frame processor / worker ka seam.
#[async_trait]
pub trait Worker: Send + Sync {
    async fn queue_frames(&self, frames: Vec<Frame>) -> Result<(), String>;

    async fn queue_frame(&self, frame: Frame) -> Result<(), String> {
        self.queue_frames(vec![frame]).await
    }

    /// Baat-cheet band karo (`worker.cancel(reason=...)`).
    async fn cancel(&self, reason: &str);
}

/// App ke data channel par bhejne wala worker ([`crate::bridge::AppWorker`]).
pub struct ChannelWorker {
    worker: Arc<dyn Worker>,
}

impl ChannelWorker {
    pub fn new(worker: Arc<dyn Worker>) -> Self {
        Self { worker }
    }
}

#[async_trait]
impl AppWorker for ChannelWorker {
    async fn queue_frame(&self, data: Value) -> Result<(), String> {
        Worker::queue_frame(self.worker.as_ref(), Frame::RtviServerMessage { data }).await
    }
}

/// Pipecat ka `LLMContext` ka itna hi hissa jitna yahan chahiye.
///
/// Andar `Arc` hai: dimagh aur hooks ek hi context dekhte hain (Python mein bhi
/// wohi ek object dono jagah jata hai).
#[derive(Debug, Default, Clone)]
pub struct LlmContext {
    messages: Arc<SyncMutex<Vec<Value>>>,
}

impl LlmContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_message(&self, message: Value) {
        self.messages.lock().push(message);
    }

    pub fn messages(&self) -> Vec<Value> {
        self.messages.lock().clone()
    }
}

/// Pipecat ka `LLMService` (aur Claude agent ka `AgentBrain`) ka seam.
///
/// Python `hasattr`/`getattr` se jo cheez maujood ho wo chalti thi; Rust mein
/// wohi default methods hain: `None`/`false` = ye feature maujood nahi.
#[async_trait]
pub trait LlmService: Send + Sync {
    /// Agent ko context se joro (`agent_service.py watch_context`).
    fn watch_context(&self, _context: &LlmContext) {}

    /// Claude ka process ab utaaro (`start_brain`, connection judne ke baad).
    fn start_brain(&self) {}

    /// Session ke baad dimagh ka process chhoro.
    async fn discard(&self) {}

    /// Peeche chalte kaam (un ka bayan). Khali = koi nahi.
    fn jobs(&self) -> Vec<String> {
        Vec::new()
    }

    /// Koi reminder jald bajna hai? (`schedules.HOLD_SECS` ke andar)
    fn reminder_soon(&self) -> bool {
        false
    }

    /// Purani notebook kholi ja rahi hai (pichli baat dimagh ke paas hai)?
    fn resuming(&self) -> bool {
        false
    }

    /// Is waqt kaam chal raha hai?
    fn working(&self) -> bool {
        false
    }

    /// Chala kaam roko. `false` = kuch roka nahi gaya.
    async fn interrupt(&self) -> bool {
        false
    }

    /// Compact abhi shuru karo. `None` = ye dimagh compact nahi kar sakta.
    async fn compact_now(&self) -> Option<bool> {
        None
    }

    /// "Pehle khud bolo" ka ishara. `None` = ye dimagh ishara nahi samajhta.
    async fn awareness_cue(&self, _text: &str) -> Option<bool> {
        None
    }
}

/// Pipecat ka `PipelineParams`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PipelineParams {
    pub audio_in_sample_rate: u32,
    pub audio_out_sample_rate: u32,
    pub enable_metrics: bool,
    pub enable_usage_metrics: bool,
}

/// Pipecat ka observer: har frame jo pipeline se guzre.
#[async_trait]
pub trait FrameObserver: Send + Sync {
    async fn on_push_frame(&self, frame: &Frame);
}

/// Pipecat ka `PipelineWorker`: frames aage, observers ko bhi dikhte hain.
pub struct PipelineWorker {
    inner: Arc<dyn Worker>,
    params: PipelineParams,
    observers: Vec<Arc<dyn FrameObserver>>,
    idle_timeout_secs: Option<f64>,
    cancel_on_idle_timeout: bool,
}

impl PipelineWorker {
    pub fn new(
        inner: Arc<dyn Worker>,
        params: PipelineParams,
        observers: Vec<Arc<dyn FrameObserver>>,
        idle_timeout_secs: Option<f64>,
        cancel_on_idle_timeout: bool,
    ) -> Self {
        Self {
            inner,
            params,
            observers,
            idle_timeout_secs,
            cancel_on_idle_timeout,
        }
    }

    pub fn params(&self) -> &PipelineParams {
        &self.params
    }

    pub fn idle_timeout_secs(&self) -> Option<f64> {
        self.idle_timeout_secs
    }

    pub fn cancel_on_idle_timeout(&self) -> bool {
        self.cancel_on_idle_timeout
    }
}

#[async_trait]
impl Worker for PipelineWorker {
    async fn queue_frames(&self, frames: Vec<Frame>) -> Result<(), String> {
        for frame in &frames {
            for observer in &self.observers {
                observer.on_push_frame(frame).await;
            }
        }
        self.inner.queue_frames(frames).await
    }

    async fn cancel(&self, reason: &str) {
        self.inner.cancel(reason).await;
    }
}

// ── WebRTC (pipecat SmallWebRTC ka seam) ────────────────────────────────────

/// Ek ICE candidate (`IceCandidate`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IceCandidate {
    pub candidate: String,
    pub sdp_mid: Option<String>,
    pub sdp_mline_index: Option<i64>,
}

impl IceCandidate {
    pub fn from_dict(value: Value) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| "candidate: JSON object chahiye".to_string())?;
        let candidate = object
            .get("candidate")
            .and_then(Value::as_str)
            .ok_or_else(|| "candidate: candidate chahiye".to_string())?
            .to_string();
        let sdp_mid = object
            .get("sdp_mid")
            .and_then(Value::as_str)
            .map(str::to_string);
        let sdp_mline_index = match object.get("sdp_mline_index") {
            None | Some(Value::Null) => None,
            Some(Value::Number(number)) => Some(
                number
                    .as_i64()
                    .ok_or_else(|| "candidate: sdp_mline_index int chahiye".to_string())?,
            ),
            Some(_) => return Err("candidate: sdp_mline_index int chahiye".to_string()),
        };
        Ok(Self {
            candidate,
            sdp_mid,
            sdp_mline_index,
        })
    }
}

/// App ka WebRTC offer (`SmallWebRTCRequest`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SmallWebRTCRequest {
    pub sdp: String,
    /// `"offer"` / `"answer"` (SDP ka `type`).
    pub kind: String,
    /// Purana peer connection (dobara jorne par); khali = naya.
    pub pc_id: Option<String>,
    pub restart_pc: bool,
}

impl SmallWebRTCRequest {
    pub fn from_dict(value: Value) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| "offer: JSON object chahiye".to_string())?;
        let sdp = object
            .get("sdp")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if sdp.is_empty() || kind.is_empty() {
            return Err("offer: sdp aur type chahiye".to_string());
        }
        let pc_id = object
            .get("pc_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|id| !id.is_empty());
        let restart_pc = object
            .get("restart_pc")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(Self {
            sdp,
            kind,
            pc_id,
            restart_pc,
        })
    }
}

/// Naye ICE candidates (`SmallWebRTCPatchRequest`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SmallWebRTCPatchRequest {
    pub pc_id: String,
    pub candidates: Vec<IceCandidate>,
}

impl SmallWebRTCPatchRequest {
    pub fn new(pc_id: String, candidates: Vec<IceCandidate>) -> Self {
        Self { pc_id, candidates }
    }
}

/// WebRTC ka asli jaal (webrtc-rs) is crate ki dependency nahi: jo host ise
/// lagata hai wo ye trait implement karta hai. Koi na lage to offer saaf
/// `Err` deta hai (jhootha SDP answer kabhi nahi).
#[async_trait]
pub trait WebRtcBackend: Send + Sync {
    /// Offer ka jawab: SDP answer + us se juda connection.
    async fn answer(&self, request: &SmallWebRTCRequest) -> Result<WebRtcAnswer, String>;
    /// Patch ke naye candidates us peer connection par.
    async fn add_candidates(&self, pc_id: &str, candidates: &[IceCandidate]) -> Result<(), String>;
    async fn close(&self);
}

/// Backend ka jawab (jo app ko JSON mein jata hai).
#[derive(Clone)]
pub struct WebRtcAnswer {
    pub sdp: String,
    pub kind: String,
    pub pc_id: String,
    pub connection: SmallWebRTCConnection,
}

/// Ek connection ka seam: Pipecat ka `SmallWebRTCConnection` (is_connected /
/// connect / disconnect / transport).
#[async_trait]
pub trait WebRtcConnection: Send + Sync {
    async fn is_connected(&self) -> bool;
    async fn connect(&self) -> Result<(), String>;
    async fn disconnect(&self) -> Result<(), String>;

    /// Is connection par pipeline chalane ka worker. `None` = transport nahi.
    fn make_worker(&self) -> Option<Arc<dyn Worker>> {
        None
    }

    /// Pipeline chalao jab tak baat-cheet khatam na ho.
    async fn run(&self, _worker: Arc<dyn Worker>, _hooks: Arc<SessionHooks>) -> Result<(), String> {
        Err("WebRTC pipeline is not available in this build".to_string())
    }
}

/// Is build mein WebRTC nahi: connect saaf inkaar karta hai.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableConnection;

#[async_trait]
impl WebRtcConnection for UnavailableConnection {
    async fn is_connected(&self) -> bool {
        false
    }

    async fn connect(&self) -> Result<(), String> {
        Err("WebRTC is not available in this build".to_string())
    }

    async fn disconnect(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Pipecat ka `SmallWebRTCConnection` (asli jaal [`WebRtcConnection`] se).
#[derive(Clone)]
pub struct SmallWebRTCConnection {
    inner: Arc<dyn WebRtcConnection>,
}

impl SmallWebRTCConnection {
    pub fn new(inner: Arc<dyn WebRtcConnection>) -> Self {
        Self { inner }
    }

    pub fn unavailable() -> Self {
        Self::new(Arc::new(UnavailableConnection))
    }

    pub async fn is_connected(&self) -> bool {
        self.inner.is_connected().await
    }

    pub async fn connect(&self) -> Result<(), String> {
        self.inner.connect().await
    }

    pub async fn disconnect(&self) -> Result<(), String> {
        self.inner.disconnect().await
    }

    pub fn make_worker(&self) -> Option<Arc<dyn Worker>> {
        self.inner.make_worker()
    }

    pub async fn run(
        &self,
        worker: Arc<dyn Worker>,
        hooks: Arc<SessionHooks>,
    ) -> Result<(), String> {
        self.inner.run(worker, hooks).await
    }
}

/// Pipecat ka `SmallWebRTCRequestHandler`: offer/patch ko backend tak.
pub struct SmallWebRTCRequestHandler {
    backend: SyncMutex<Option<Arc<dyn WebRtcBackend>>>,
    closed: AtomicBool,
}

static DEFAULT_BACKEND: OnceLock<Arc<dyn WebRtcBackend>> = OnceLock::new();

/// Process bhar ka WebRTC backend laga do (offer se pehle).
pub fn set_default_backend(backend: Arc<dyn WebRtcBackend>) -> bool {
    DEFAULT_BACKEND.set(backend).is_ok()
}

impl Default for SmallWebRTCRequestHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl SmallWebRTCRequestHandler {
    pub fn new() -> Self {
        Self {
            backend: SyncMutex::new(DEFAULT_BACKEND.get().cloned()),
            closed: AtomicBool::new(false),
        }
    }

    pub fn with_backend(backend: Arc<dyn WebRtcBackend>) -> Self {
        let handler = Self::new();
        *handler.backend.lock() = Some(backend);
        handler
    }

    pub fn set_backend(&self, backend: Arc<dyn WebRtcBackend>) {
        *self.backend.lock() = Some(backend);
    }

    fn backend(&self) -> Result<Arc<dyn WebRtcBackend>, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("WebRTC handler band hai".to_string());
        }
        self.backend.lock().clone().ok_or_else(|| {
            "WebRTC is not available in this build (no backend installed)".to_string()
        })
    }

    /// Python: `await handler.handle_web_request(request=..., webrtc_connection_callback=...)`.
    pub async fn handle_web_request<F>(
        &self,
        request: SmallWebRTCRequest,
        on_connection: F,
    ) -> Result<Value, String>
    where
        F: FnOnce(SmallWebRTCConnection) + Send + 'static,
    {
        let backend = self.backend()?;
        let answer = backend.answer(&request).await?;
        on_connection(answer.connection.clone());
        Ok(json!({
            "sdp": answer.sdp,
            "type": answer.kind,
            "pc_id": answer.pc_id,
        }))
    }

    pub async fn handle_patch_request(&self, patch: SmallWebRTCPatchRequest) -> Result<(), String> {
        let backend = self.backend()?;
        backend
            .add_candidates(&patch.pc_id, &patch.candidates)
            .await
    }

    pub async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let backend = self.backend.lock().take();
        if let Some(backend) = backend {
            backend.close().await;
        }
    }
}

// ── Chalti session ka haal ───────────────────────────────────────────────────

fn wall_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_secs_f64())
        .unwrap_or(0.0)
}

fn _since(start: Option<f64>) -> String {
    match start {
        Some(start) if start != 0.0 => {
            format!("{} ms", ((monotonic() - start) * 1000.0).round() as i64)
        }
        _ => "?".to_string(),
    }
}

/// Ek session ka haal — `/beta/status` isi ko dikhata hai. Is mein koi baat-cheet nahi.
///
/// Python dataclass ke fields jo doosre tasks badalte hain (`turns`, latency,
/// error, worker, bridge, llm, connected_at) `Arc` ke andar hain, taake registry
/// mein rakha clone bhi wohi haal dekhe.
#[derive(Clone)]
pub struct SessionState {
    pub id: u64,
    pub settings: Settings,
    pub started_at: f64,
    turns: Arc<AtomicU64>,
    last_latency_ms: Arc<SyncMutex<Option<i64>>>,
    last_error: Arc<SyncMutex<Option<Value>>>,
    worker: Arc<SyncMutex<Option<Arc<dyn Worker>>>>,
    bridge: Arc<SyncMutex<Option<Arc<ToolBridge>>>>,
    llm: Arc<SyncMutex<Option<Arc<dyn LlmService>>>>,
    // Shuru ka hisaab (monotonic): session kab bani, config kab aaya, connection kab jura.
    pub started_mono: f64,
    pub config_mono: Option<f64>,
    connected_at: Arc<SyncMutex<Option<f64>>>,
}

impl SessionState {
    pub fn new(id: u64, settings: Settings, config_mono: Option<f64>) -> Self {
        Self {
            id,
            settings,
            started_at: wall_now(),
            turns: Arc::new(AtomicU64::new(0)),
            last_latency_ms: Arc::new(SyncMutex::new(None)),
            last_error: Arc::new(SyncMutex::new(None)),
            worker: Arc::new(SyncMutex::new(None)),
            bridge: Arc::new(SyncMutex::new(None)),
            llm: Arc::new(SyncMutex::new(None)),
            started_mono: monotonic(),
            config_mono,
            connected_at: Arc::new(SyncMutex::new(None)),
        }
    }

    pub fn public(&self) -> Value {
        let mut object = Map::new();
        object.insert("id".to_string(), json!(self.id));
        object.insert(
            "seconds".to_string(),
            json!((wall_now() - self.started_at).round() as i64),
        );
        object.insert("turns".to_string(), json!(self.turns()));
        object.insert("last_latency_ms".to_string(), json!(self.last_latency_ms()));
        object.insert(
            "last_error".to_string(),
            self.last_error().unwrap_or(Value::Null),
        );
        if let Value::Object(settings) = self.settings.public() {
            for (key, value) in settings {
                object.insert(key, value);
            }
        }
        Value::Object(object)
    }

    pub fn turns(&self) -> u64 {
        self.turns.load(Ordering::SeqCst)
    }

    pub fn add_turn(&self) -> u64 {
        self.turns.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn last_latency_ms(&self) -> Option<i64> {
        *self.last_latency_ms.lock()
    }

    pub fn set_last_latency_ms(&self, value: Option<i64>) {
        *self.last_latency_ms.lock() = value;
    }

    pub fn last_error(&self) -> Option<Value> {
        self.last_error.lock().clone()
    }

    pub fn set_last_error(&self, value: Option<Value>) {
        *self.last_error.lock() = value;
    }

    pub fn worker(&self) -> Option<Arc<dyn Worker>> {
        self.worker.lock().clone()
    }

    pub fn set_worker(&self, value: Option<Arc<dyn Worker>>) {
        *self.worker.lock() = value;
    }

    pub fn bridge(&self) -> Option<Arc<ToolBridge>> {
        self.bridge.lock().clone()
    }

    pub fn set_bridge(&self, value: Option<Arc<ToolBridge>>) {
        *self.bridge.lock() = value;
    }

    pub fn llm(&self) -> Option<Arc<dyn LlmService>> {
        self.llm.lock().clone()
    }

    pub fn set_llm(&self, value: Option<Arc<dyn LlmService>>) {
        *self.llm.lock() = value;
    }

    pub fn connected_at(&self) -> Option<f64> {
        *self.connected_at.lock()
    }

    pub fn set_connected_at(&self, value: Option<f64>) {
        *self.connected_at.lock() = value;
    }
}

static SESSIONS: LazyLock<SyncMutex<BTreeMap<u64, SessionState>>> =
    LazyLock::new(|| SyncMutex::new(BTreeMap::new()));
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
/// Aakhri config kab aaya (POST /beta/config) — shuru ke waqt ka hisaab.
static CONFIG_AT: LazyLock<SyncMutex<Option<f64>>> = LazyLock::new(|| SyncMutex::new(None));

pub fn active_sessions() -> Vec<SessionState> {
    SESSIONS.lock().values().cloned().collect()
}

/// App ke tool ka natija us session ko do jo us ka intezar kar rahi hai.
pub fn resolve_tool(call_id: &str, payload: &Value) -> bool {
    active_sessions().into_iter().any(|state| {
        state
            .bridge()
            .map(|bridge| bridge.resolve(call_id, payload))
            .unwrap_or(false)
    })
}

/// Stop button: jo kaam chal raha hai roko (baat-cheet chalti rehti hai).
pub async fn interrupt_work() -> bool {
    let mut stopped = false;
    for state in active_sessions() {
        if let Some(llm) = state.llm() {
            if llm.working() {
                let _ = llm.interrupt().await;
                stopped = true;
            }
        }
    }
    stopped
}

/// Chat box ka "Compact now": chalti baat-cheet ki purani baat ki summary (Claude ka `/compact`).
///
/// False = koi baat-cheet nahi, dimagh Claude wala nahi, ya abhi kaam / baat chal rahi hai.
pub async fn compact_now() -> bool {
    for state in active_sessions() {
        if let Some(llm) = state.llm() {
            if let Some(started) = llm.compact_now().await {
                return started;
            }
        }
    }
    false
}

/// Awareness ka "pehle khud bolo" ishara chalti baat-cheet ke dimagh ko.
///
/// Agent (Claude): `ClaudeAgentLLMService.awareness_cue` — Floor ke moqe ki tarah,
/// koi tool nahi. Baqi dimagh (sirf baat): ishara user ki jagah context mein jata
/// hai aur jawab shuru hota hai — wohi tareeqa jo Standard voice ka hai.
/// False = koi baat-cheet nahi, ya dimagh is waqt masroof.
pub async fn awareness_cue(text: &str) -> bool {
    for state in active_sessions() {
        if let Some(llm) = state.llm() {
            if let Some(delivered) = llm.awareness_cue(text).await {
                return delivered;
            }
        }
        if let Some(worker) = state.worker() {
            let frame = Frame::LlmMessagesAppend {
                messages: vec![json!({"role": "user", "content": text})],
                run_llm: true,
            };
            return worker.queue_frames(vec![frame]).await.is_ok();
        }
    }
    false
}

// ── Push-to-talk: app ka "shuru / khatam" (server.py /beta/turn) ──────────────

// Pehle se record ki hui awaaz (baat-cheet judne se pehle boli gayi) ki hadd: ~20 s.
pub const MAX_BUFFERED_AUDIO_BYTES: usize = (AUDIO_IN_SAMPLE_RATE as usize) * 2 * 20;
const AUDIO_CHUNK_SECS: f64 = 0.02;

/// PCM16 mono ko 20 ms ke tukron mein — mic ke frames jaisa (input transport usi raaste chalata hai).
pub fn buffered_audio_frames(audio: &[u8], sample_rate: u32) -> Vec<Frame> {
    if audio.is_empty() || sample_rate == 0 {
        return Vec::new();
    }
    let limit = MAX_BUFFERED_AUDIO_BYTES - (MAX_BUFFERED_AUDIO_BYTES % 2);
    let audio = &audio[..audio.len().min(limit)];
    let step = (((sample_rate as f64 * AUDIO_CHUNK_SECS) as usize) * 2).max(2);
    let mut frames = Vec::new();
    let mut start = 0;
    // Python: range(0, len(audio) - 1, step)
    while start + 1 < audio.len() {
        let end = (start + step).min(audio.len());
        let mut chunk = &audio[start..end];
        if chunk.len() % 2 != 0 {
            chunk = &chunk[..chunk.len() - 1];
        }
        if !chunk.is_empty() {
            frames.push(Frame::InputAudioRaw {
                audio: chunk.to_vec(),
                sample_rate,
                num_channels: 1,
            });
        }
        start += step;
    }
    frames
}

/// Push-to-talk ka ishara chalti baat-cheet tak.
///
/// start: baari shuru (Fonix bol raha ho to ruk jata hai) + judne se pehle record hui
///        awaaz, agar ho — Pipecat use mic ki awaaz ke raaste chalata hai.
/// end:   user ne chhora — baari khatam (PushToTalkStopStrategy jumle ka intezar karti hai).
///
/// Baari ke ishare sirf push-to-talk wali baat-cheet mein (aam baat-cheet mein VAD hi maalik
/// hai; app phir bhi mic ka darwaza khud band / khula karti hai). False = koi baat-cheet nahi.
pub async fn manual_turn(state: &str, audio: &[u8], sample_rate: u32) -> bool {
    let mut delivered = false;
    for session in active_sessions() {
        let Some(worker) = session.worker() else {
            continue;
        };
        let mut frames: Vec<Frame> = Vec::new();
        if state == "start" {
            if session.settings.push_to_talk() {
                frames.push(Frame::ProposedUserStartedSpeaking);
            }
            frames.extend(buffered_audio_frames(audio, sample_rate));
        } else if state == "end" && session.settings.push_to_talk() {
            frames.push(Frame::ProposedUserStoppedSpeaking);
        }
        if !frames.is_empty() {
            match worker.queue_frames(frames).await {
                Ok(()) => delivered = true,
                Err(error) => log::warn!(
                    "Voice session {}: baari ka ishara nahi gaya ({error})",
                    session.id
                ),
            }
        }
    }
    delivered
}

/// Mic ek hai, baat-cheet ek: nayi session se pehle purani band.
pub async fn end_all_sessions(reason: &str) {
    for state in active_sessions() {
        if let Some(worker) = state.worker() {
            log::info!("Voice session {} band ki ja rahi hai — {reason}", state.id);
            worker.cancel(reason).await;
        }
    }
}

// ── Connection ka "juda" (Pipecat ka race) aur shuru ka waqt ─────────────────
//
// Pipecat 1.12 (SmallWebRTCConnection) ka ek race — 21 Oct 2026 ko pakra aur
// dohraya (app launch ke foran baad pehli baat-cheet "Waking…" par hamesha atki
// rahi):
//
//   - App ka WebRTC pipeline shuru hone se PEHLE jud jaye to Pipecat "connected"
//     ki khabar rok leta hai (pipeline tayyar nahi), aur pipeline ke `connect()`
//     par `is_connected()` se dobara poochhta hai.
//   - `is_connected()` ka jawab: "app ka aakhri ping 3 s ke andar aaya?" Agar
//     theek us lamhe engine ka loop pehle 3 s se zyada ruka ho (thanda PC,
//     antivirus, bhaari process ka uthna), to jawab "nahi" — aur "connected"
//     KABHI nahi chalta.
//
// Do hifazatein:
//   1. Claude ka process (bhaari, Windows par CreateProcess) sirf "connected" ke
//      BAAD uthta hai (`start_brain`).
//   2. `reconnect_if_missed`: connection Pipecat ke apne hisaab se jura hai magar
//      "connected" ki khabar nahi aayi, to wohi sarkari `connection.connect()`
//      dobara.

pub const CONNECT_GRACE_SECS: f64 = 2.0;
pub const CONNECT_WATCH_SECS: f64 = 30.0;

/// server.py: app ka config aaya (user ne Start dabaya). Waqt ke hisaab ke liye.
pub fn config_received() {
    *CONFIG_AT.lock() = Some(monotonic());
}

/// Hifazat 2 (upar): "connected" chhoot gaya ho to wapas lao.
pub async fn reconnect_if_missed(connection: SmallWebRTCConnection, state: SessionState) {
    let deadline = monotonic() + CONNECT_WATCH_SECS;
    let mut joined_since: Option<f64> = None;
    while state.connected_at().is_none() && monotonic() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if state.connected_at().is_some() {
            return;
        }
        if !connection.is_connected().await {
            joined_since = None;
            continue;
        }
        let now = monotonic();
        let joined = *joined_since.get_or_insert(now);
        if now - joined < CONNECT_GRACE_SECS {
            continue;
        }
        log::warn!(
            "Voice session {}: connection jura hai magar 'connected' ki khabar nahi aayi \
             (Pipecat race) — dobara chalayi, shuru ke {} baad",
            state.id,
            _since(Some(state.started_mono))
        );
        let _ = connection.connect().await;
        return;
    }
}

/// Shuru ka hisaab log mein: pehli awaaz kab nikli (config / session ke kitni der baad).
pub struct StartTimeline {
    state: SessionState,
    done: AtomicBool,
}

impl StartTimeline {
    pub fn new(state: SessionState) -> Self {
        Self {
            state,
            done: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl FrameObserver for StartTimeline {
    async fn on_push_frame(&self, frame: &Frame) {
        if self.done.load(Ordering::SeqCst) || !matches!(frame, Frame::BotStartedSpeaking) {
            return;
        }
        self.done.store(true, Ordering::SeqCst);
        let state = &self.state;
        log::info!(
            "Voice session {}: pehli awaaz — session ke {} baad, config ke {} baad",
            state.id,
            _since(Some(state.started_mono)),
            _since(state.config_mono)
        );
    }
}

/// Chalti session ke event handlers (Pipecat ke `event_handler` ka seam).
///
/// Asli backend inhein bulata hai: latency naapne par, pipeline ki ghalti par,
/// khamoshi ki hadd par, aur app ke judne / chhorne par.
pub struct SessionHooks {
    state: SessionState,
    worker: Arc<dyn Worker>,
    llm: Option<Arc<dyn LlmService>>,
    context: LlmContext,
    settings: Settings,
}

impl SessionHooks {
    pub fn new(
        state: SessionState,
        worker: Arc<dyn Worker>,
        llm: Option<Arc<dyn LlmService>>,
        context: LlmContext,
        settings: Settings,
    ) -> Self {
        Self {
            state,
            worker,
            llm,
            context,
            settings,
        }
    }

    /// `on_latency_measured`: jawab kitni der mein aaya.
    pub async fn latency_measured(&self, seconds: f64) {
        let ms = (seconds * 1000.0).round() as i64;
        self.state.add_turn();
        self.state.set_last_latency_ms(Some(ms));
        log::info!("Voice session {}: jawab {ms} ms mein", self.state.id);
        let _ = self
            .worker
            .queue_frame(Frame::RtviServerMessage {
                data: json!({"type": "stonic-latency", "ms": ms}),
            })
            .await;
    }

    /// `on_pipeline_error`: ghalti ko app ke lafz mein bado.
    pub async fn pipeline_error(&self, detail: &str) {
        let provider = error_provider(&self.settings);
        let message = errors::describe(
            &ErrorCode::Other("pipeline".to_string()),
            detail,
            &provider,
            self.settings.is_cloud(),
        );
        let mut stored = message.clone();
        if let Value::Object(object) = &mut stored {
            object.insert("at".to_string(), json!(wall_now().round() as i64));
        }
        self.state.set_last_error(Some(stored));
        log::warn!(
            "Voice session {}: {} — {detail}",
            self.state.id,
            message
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("failed")
        );
        let _ = self
            .worker
            .queue_frame(Frame::RtviServerMessage { data: message })
            .await;
    }

    /// `on_idle_timeout`: khamoshi par band, magar peeche kaam / reminder ho to nahi.
    pub async fn idle_timeout(&self) {
        let llm = self.llm.as_ref();
        if llm.map(|llm| !llm.jobs().is_empty()).unwrap_or(false) {
            log::info!(
                "Voice session {}: khamoshi, magar peeche kaam chal raha hai — khuli rehti hai",
                self.state.id
            );
            return;
        }
        if llm.map(|llm| llm.reminder_soon()).unwrap_or(false) {
            // Harness ki ghari sirf chalte dimagh mein chalti hai: abhi band karein to
            // reminder apne waqt par bajega hi nahi (schedules.py, HOLD_SECS).
            log::info!(
                "Voice session {}: khamoshi, magar ek reminder qareeb hai — khuli rehti hai",
                self.state.id
            );
            return;
        }
        log::info!("Voice session {}: lambi khamoshi — band", self.state.id);
        let _ = self
            .worker
            .queue_frame(Frame::RtviServerMessage {
                data: json!({"type": "stonic-idle"}),
            })
            .await;
        self.worker.cancel("idle timeout").await;
    }

    /// `on_client_connected`: salaam (sirf pehli dafa), Claude ka process ab.
    pub async fn client_connected(&self) {
        if self.state.connected_at().is_some() {
            return;
        }
        self.state.set_connected_at(Some(monotonic()));
        log::info!(
            "Voice session {}: connection jura — session ke {} baad",
            self.state.id,
            _since(Some(self.state.started_mono))
        );
        if let Some(llm) = &self.llm {
            llm.start_brain();
        }
        if self.settings.session.greeting && self.settings.agent.greet {
            let resumed = self.llm.as_ref().map(|llm| llm.resuming()).unwrap_or(false);
            self.context.add_message(json!({
                "role": "user",
                "content": config::opening_cue(&self.settings, resumed),
            }));
            let _ = self.worker.queue_frames(vec![Frame::LlmRun]).await;
        }
    }

    /// `on_client_disconnected`: pipeline band.
    pub async fn client_disconnected(&self) {
        self.worker.cancel("").await;
    }
}

fn error_provider(settings: &Settings) -> String {
    if settings.is_cloud() {
        "cloud".to_string()
    } else {
        settings.brain.provider.clone()
    }
}

/// Ek app connection = ek session.
pub async fn run_session(connection: SmallWebRTCConnection) {
    let settings = match config::load_settings() {
        Ok(settings) => settings,
        Err(error) => {
            log::error!("Voice session shuru nahi ho saki: {error}");
            let _ = connection.disconnect().await;
            return;
        }
    };
    let missing = config::missing_keys(&settings);
    if !missing.is_empty() {
        log::error!(
            "Voice session shuru nahi ho saki — chabiyan nahi hain: {}",
            missing.join(", ")
        );
        let _ = connection.disconnect().await;
        return;
    }

    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst) + 1;
    let config_mono = *CONFIG_AT.lock();
    let state = SessionState::new(id, settings.clone(), config_mono);
    SESSIONS.lock().insert(id, state.clone());
    log::info!(
        "Voice session {id} shuru (config ke {} baad) — {}",
        _since(state.config_mono),
        settings.public()
    );

    let mut watch: Option<tokio::task::JoinHandle<()>> = None;
    let outcome: Result<(), ConfigError> = async {
        let channel = AppChannel::new();
        if settings.uses_agent() && !settings.agent.tools.is_empty() {
            state.set_bridge(Some(Arc::new(ToolBridge::new(
                channel.clone(),
                settings.agent_limits.tool_timeout_secs,
            ))));
        }

        // Bhaari imports aur models event loop ke BAHAR.
        let _ = tokio::task::spawn_blocking(preload_agent).await;
        let params_settings = settings.clone();
        let user_params = tokio::task::spawn_blocking(move || build_user_params(&params_settings))
            .await
            .map_err(|error| ConfigError::new("runtime_missing", format!("models: {error}")))?;

        let llm = build_llm(&settings, channel.clone(), state.bridge())?;
        state.set_llm(Some(llm.clone()));

        let _stt = if settings.clip_ears() {
            Stt::Clip(build_clip_stt(
                &settings,
                ptt_stop_strategy(&user_params)
                    .map(|stop| -> Arc<dyn ClipTurnListener> { Arc::new(stop) }),
                Some(channel_notify(&channel)),
            ))
        } else {
            Stt::Live(build_stt(&settings))
        };
        let _tts = build_tts(&settings, Some(channel_notify(&channel)));

        let context = LlmContext::new();
        llm.watch_context(&context);

        let Some(inner) = connection.make_worker() else {
            return Err(ConfigError::new(
                "runtime_missing",
                "WebRTC pipeline is not available in this build",
            ));
        };
        let idle_timeout = if settings.clip_ears() {
            None
        } else if settings.session.idle_timeout_secs != 0.0 {
            Some(settings.session.idle_timeout_secs)
        } else {
            None
        };
        let observers: Vec<Arc<dyn FrameObserver>> =
            vec![Arc::new(StartTimeline::new(state.clone()))];
        let worker: Arc<dyn Worker> = Arc::new(PipelineWorker::new(
            inner,
            PipelineParams {
                audio_in_sample_rate: AUDIO_IN_SAMPLE_RATE,
                audio_out_sample_rate: AUDIO_OUT_SAMPLE_RATE,
                enable_metrics: true,
                enable_usage_metrics: true,
            },
            observers,
            idle_timeout,
            // Band karne ka faisla `idle_timeout` hook mein: peeche kaam ho to khuli.
            false,
        ));
        state.set_worker(Some(worker.clone()));
        channel.attach(Arc::new(ChannelWorker::new(worker.clone())));

        let hooks = Arc::new(SessionHooks::new(
            state.clone(),
            worker.clone(),
            Some(llm),
            context,
            settings.clone(),
        ));
        watch = Some(tokio::spawn(reconnect_if_missed(
            connection.clone(),
            state.clone(),
        )));
        connection
            .run(worker, hooks)
            .await
            .map_err(|message| ConfigError::new("runtime_missing", message))
    }
    .await;

    if let Err(error) = outcome {
        log::error!("Voice session {id} shuru nahi ho saki: {error}");
        let _ = connection.disconnect().await;
    }
    if let Some(watch) = watch {
        watch.abort();
    }
    if let Some(bridge) = state.bridge() {
        bridge.close();
    }
    // Dimagh ka process kabhi bina maalik na rahe.
    if let Some(llm) = state.llm() {
        llm.discard().await;
    }
    SESSIONS.lock().remove(&id);
    let last = match state.last_latency_ms() {
        Some(ms) => format!("{ms} ms"),
        None => "None ms".to_string(),
    };
    log::info!(
        "Voice session {id} band — {} jawab, aakhri {last}, {} s",
        state.turns(),
        (wall_now() - state.started_at).round() as i64
    );
}

/// STT ek ya do shaklon mein: Live line ya push-to-talk clip.
pub enum Stt {
    Live(SeamlessGeminiSttService),
    Clip(ClipSttService),
}

/// App ko paigham dene wala `notify` (`channel.send`).
pub fn channel_notify(channel: &AppChannel) -> Notify {
    let channel = channel.clone();
    Arc::new(move |data| {
        let channel = channel.clone();
        Box::pin(async move {
            channel.send(data).await;
        })
    })
}

// ── Builders ────────────────────────────────────────────────────────────────

/// Push-to-talk ke kaan (clip_ears.py): har baari ki clip ek dafa — koi Live line nahi.
pub fn build_clip_stt(
    settings: &Settings,
    turn_listener: Option<Arc<dyn ClipTurnListener>>,
    notify: Option<Notify>,
) -> ClipSttService {
    let ears = &settings.ears;
    let transcriber: Arc<dyn ClipTranscriber> = if settings.is_cloud() {
        match CloudClipTranscriber::new(
            settings.cloud.url.clone(),
            settings.cloud.token.clone(),
            ears.clip_timeout_secs,
        ) {
            Ok(transcriber) => Arc::new(transcriber),
            Err(error) => {
                log::warn!("Clip kaan: Fonix Cloud ka client nahi bana ({error})");
                Arc::new(MissingTranscriber::new(format!(
                    "Fonix Cloud clip kaan is not available: {error}"
                )))
            }
        }
    } else {
        match GEMINI_FILE_CLIENT.get() {
            Some(factory) => Arc::new(DirectClipTranscriber::new(
                factory(&settings.keys.gemini),
                ears.clip_model.clone(),
                ears.clip_languages.clone(),
            )),
            None => Arc::new(MissingTranscriber::new(
                "Google ka file wala client is build mein nahi hai".to_string(),
            )),
        }
    };
    let mut service = ClipSttService::new(
        transcriber,
        Arc::new(DiscardClipOutput),
        Arc::new(TokioTaskManager::new()),
    )
    .with_vocabulary(config::hint_phrases(settings))
    .with_timeout_secs(ears.clip_timeout_secs);
    if let Some(listener) = turn_listener {
        service = service.with_turn_listener(listener);
    }
    if let Some(notify) = notify {
        service = service.with_notify(notify);
    }
    service
}

/// Google ka file wala client banane wala (clip_ears [`GeminiFileClient`]).
pub type GeminiFileClientFactory = Arc<dyn Fn(&str) -> Arc<dyn GeminiFileClient> + Send + Sync>;

static GEMINI_FILE_CLIENT: OnceLock<GeminiFileClientFactory> = OnceLock::new();

/// Asli Google file client laga do (crate mein `google.genai` nahi).
pub fn set_gemini_file_client(factory: GeminiFileClientFactory) -> bool {
    GEMINI_FILE_CLIENT.set(factory).is_ok()
}

/// Jab client na laga ho: saaf ghalti, jhoothi kaamyabi nahi.
struct MissingTranscriber {
    reason: String,
}

impl MissingTranscriber {
    fn new(reason: String) -> Self {
        Self { reason }
    }
}

#[async_trait]
impl ClipTranscriber for MissingTranscriber {
    async fn warm(&self) {}

    async fn transcribe(
        &self,
        _audio: &[u8],
        _mime: &str,
        _vocabulary: &[String],
    ) -> Result<String, ClipError> {
        Err(ClipError::new("unavailable", self.reason.clone(), false))
    }

    async fn close(&self) {}
}

/// Clip ke frames kahan jate hain: is build mein koi receiver nahi, is liye
/// `push_frame` `false` (nahi pohncha) kehta hai.
struct DiscardClipOutput;

#[async_trait]
impl ClipOutput for DiscardClipOutput {
    async fn push_frame(&self, _frame: crate::clip_ears::Frame) -> bool {
        false
    }

    async fn push_error(&self, error: &str) {
        log::debug!("Clip kaan ki ghalti: {error}");
    }
}

/// Push-to-talk ka turn wala (clip kaan ise "likhi ja rahi hai / likh di" batate hain).
pub fn ptt_stop_strategy(user_params: &LlmUserAggregatorParams) -> Option<PttStop> {
    for strategy in &user_params.user_turn_strategies.stop {
        if let TurnStop::PushToTalk(stop) = strategy {
            return Some(stop.clone());
        }
    }
    None
}

/// Push-to-talk ki stop strategy ka handle (clip kaan ke listener ke liye).
#[derive(Clone)]
pub struct PttStop {
    inner: Arc<Mutex<PushToTalkStopStrategy>>,
}

impl PttStop {
    pub fn new(now: Clock) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PushToTalkStopStrategy::new(now))),
        }
    }

    pub fn with_default_clock() -> Self {
        Self::new(Arc::new(monotonic))
    }
}

#[async_trait]
impl ClipTurnListener for PttStop {
    fn clip_pending(&self) {
        // shortcut: sync hook, async mutex; agar lock is lamhe kisi aur ke paas
        // ho to ye khabar chhoot jati hai, upgrade to a sync state channel.
        match self.inner.try_lock() {
            Ok(mut strategy) => strategy.clip_pending(),
            Err(_) => log::debug!("Push-to-talk: clip_pending abhi qataar mein hai"),
        }
    }

    async fn clip_done(&self, heard: bool) {
        let mut strategy = self.inner.lock().await;
        let _ = strategy.clip_done(heard).await;
    }
}

/// STT settings jo `build_stt` banata hai.
pub fn build_stt_settings(settings: &Settings) -> (SttSettings, GateSettings) {
    let ears = &settings.ears;
    let stt_settings = SttSettings {
        model: ears.model.clone(),
        // Khali list = zubaan khud pehchano (code-switching ke liye).
        languages: ears.languages.clone(),
        phrases: config::hint_phrases(settings),
    };
    // Google ko sirf bolne wali awaaz (ears.py "gate") — Cloud par bhi, apni key par bhi.
    let gate = GateSettings {
        enabled: ears.gate,
        confidence: ears.gate_confidence,
        min_volume: ears.gate_min_volume,
        start_secs: ears.gate_start_secs,
        hangover_secs: ears.gate_hangover_secs,
        preroll_secs: ears.gate_preroll_secs,
    };
    (stt_settings, gate)
}

/// Asli Google Live line laga kar STT banao.
///
/// `allow_plain_gateway` (cloud.py) yahan nahi chalta: `SeamlessGeminiSttService`
/// `LiveGatewayTarget` implement nahi karti (us ke websocket fields bahar se
/// set nahi hote) — ye cross-module seam abhi khula hai.
pub fn build_stt_with(
    settings: &Settings,
    connector: Arc<dyn LiveConnector>,
    tasks: Arc<dyn TaskManager>,
    sink: Arc<dyn FrameSink>,
) -> SeamlessGeminiSttService {
    let (stt_settings, gate) = build_stt_settings(settings);
    SeamlessGeminiSttService::new(connector, tasks, sink)
        .with_cloud(settings.is_cloud())
        .with_gate(gate)
        .with_settings(stt_settings)
}

/// `build_stt`: bina asli connector ke (jo host laga de, [`build_stt_with`] se).
pub fn build_stt(settings: &Settings) -> SeamlessGeminiSttService {
    build_stt_with(
        settings,
        Arc::new(UnavailableLiveConnector),
        Arc::new(TokioTaskManager::new()),
        Arc::new(DiscardSink),
    )
}

/// Google Live ka connector jab tak asli client na lage.
struct UnavailableLiveConnector;

#[async_trait]
impl LiveConnector for UnavailableLiveConnector {
    async fn connect(&self, _model: &str, _config: &LiveConfig) -> EarsResult<Arc<dyn LiveLine>> {
        Err(EarsError::new(
            "Google Live connector is not available in this build",
        ))
    }
}

/// STT ke frames kahan jate hain: is build mein koi receiver nahi.
struct DiscardSink;

#[async_trait]
impl FrameSink for DiscardSink {
    async fn push_frame(&self, _frame: OutputFrame) -> bool {
        false
    }

    async fn push_error(&self, error: &str, _permanent: bool) {
        log::debug!("STT ki ghalti: {error}");
    }
}

/// Awaaz kahan se banegi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakerKind {
    Cloud,
    Live,
    Expressive,
}

/// Awaaz ka chuna hua raasta (bina client ke bhi pata chalta hai).
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakerPlan {
    pub kind: SpeakerKind,
    pub model: String,
    pub voice: String,
    /// Key lanes (`SpeechLanes`): ("key", …), ("backup", …).
    pub keys: Vec<(String, String)>,
}

/// User ka chuna hua raasta: Cloud, Live, ya Expressive (TTS + Standard fallback).
pub fn speaker_plan(settings: &Settings) -> SpeakerPlan {
    let voice = &settings.voice;
    let voice_name = settings.voice_name();
    if settings.is_cloud() {
        return SpeakerPlan {
            kind: SpeakerKind::Cloud,
            model: String::new(),
            voice: voice_name,
            keys: Vec::new(),
        };
    }
    if settings.voice_engine == "live" {
        return SpeakerPlan {
            kind: SpeakerKind::Live,
            model: voice.live_model.clone(),
            voice: voice_name,
            keys: Vec::new(),
        };
    }
    SpeakerPlan {
        kind: SpeakerKind::Expressive,
        model: voice.model.clone(),
        voice: voice_name,
        keys: vec![
            ("key".to_string(), settings.keys.gemini.clone()),
            ("backup".to_string(), settings.keys.gemini_backup.clone()),
        ],
    }
}

/// Bana hua speaker: Cloud par asli [`crate::cloud::CloudSpeech`]; Live / Expressive
/// ka client is crate mein nahi (tts_gemini.rs ne sirf us ke helpers port kiye).
pub struct PlannedSpeaker {
    plan: SpeakerPlan,
    cloud: Option<crate::cloud::CloudSpeech>,
    notify: Option<Notify>,
}

impl PlannedSpeaker {
    pub fn plan(&self) -> &SpeakerPlan {
        &self.plan
    }

    /// Kya is speaker se awaaz waqai nikal sakti hai?
    pub fn available(&self) -> bool {
        self.cloud.is_some()
    }

    pub fn notify(&self) -> Option<Notify> {
        self.notify.clone()
    }

    pub async fn check(&self) {
        if let Some(cloud) = &self.cloud {
            cloud.check().await;
        }
    }

    pub async fn close(&self) {
        if let Some(cloud) = &self.cloud {
            cloud.close().await;
        }
    }
}

/// Awaaz kahan se banegi — user ka chuna hua raasta.
pub fn build_speaker(settings: &Settings, notify: Option<Notify>) -> PlannedSpeaker {
    let plan = speaker_plan(settings);
    let cloud = if plan.kind == SpeakerKind::Cloud {
        match crate::cloud::CloudSpeech::new(
            settings.cloud.url.clone(),
            settings.cloud.token.clone(),
            plan.voice.clone(),
        ) {
            Ok(speech) => Some(speech),
            Err(error) => {
                log::warn!("Cloud awaaz ka client nahi bana: {error}");
                None
            }
        }
    } else {
        None
    };
    PlannedSpeaker {
        plan,
        cloud,
        notify,
    }
}

/// Pipecat ka `GeminiDirectedTTSService` ka seam: speaker + ada + chunking.
pub struct DirectedTts {
    pub speaker: PlannedSpeaker,
    pub style: String,
    pub chunk_min_chars: i64,
    pub chunk_next_min_chars: i64,
    pub chunk_max_hold_secs: f64,
    /// Pipecat itni der awaaz ka intezar karta hai (default 3 s).
    pub stop_frame_timeout_s: f64,
    pub settings_model: String,
    pub settings_voice: String,
}

/// TTS: dimagh ki likhi ada ("[soft, slow]", "[sigh]") awaaz tak le jao.
pub fn build_tts(settings: &Settings, notify: Option<Notify>) -> DirectedTts {
    let voice = &settings.voice;
    DirectedTts {
        speaker: build_speaker(settings, notify),
        style: voice.style.clone(),
        chunk_min_chars: voice.chunk_min_chars,
        chunk_next_min_chars: voice.chunk_next_min_chars,
        chunk_max_hold_secs: voice.chunk_max_hold_secs,
        stop_frame_timeout_s: FIRST_AUDIO_PATIENCE_SECS,
        settings_model: settings.voice_model(),
        settings_voice: settings.voice_name(),
    }
}

// ── "User chup ho gaya?" ka nizaam ───────────────────────────────────────────

/// Pipecat ka `VADParams` ka itna hi hissa jo yahan set hota hai.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VadParams {
    pub confidence: f64,
    pub start_secs: f64,
    pub stop_secs: f64,
}

/// Pipecat ka `SileroVADAnalyzer` ka seam (asli model `VadDetector` hai, ears.rs).
#[derive(Debug, Clone, PartialEq)]
pub struct SileroVadAnalyzer {
    pub params: VadParams,
}

/// Pipecat ka `EmptyUserTurnConfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptyUserTurnConfig {
    pub interrupted_prompt: String,
    pub max_consecutive_recoveries: u32,
}

impl Default for EmptyUserTurnConfig {
    fn default() -> Self {
        Self {
            interrupted_prompt: String::new(),
            max_consecutive_recoveries: 0,
        }
    }
}

impl EmptyUserTurnConfig {
    /// Agent wala dimagh: khali baari par aakhri baat ka jawab dobara (`EMPTY_TURN_CUE`).
    pub fn agent() -> Self {
        Self {
            interrupted_prompt: EMPTY_TURN_CUE.to_string(),
            max_consecutive_recoveries: 2,
        }
    }
}

/// Baari shuru karne ka tareeqa.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TurnStart {
    Vad,
    /// `TranscriptionUserTurnStartStrategy(use_interim=False)`: sirf pakka jumla.
    TranscriptionFinal,
    /// Push-to-talk: app ka ishara.
    External {
        enable_interruptions: bool,
    },
}

/// Baari khatam karne ka tareeqa.
#[derive(Clone)]
pub enum TurnStop {
    SpeechTimeout { user_speech_timeout: f64 },
    Stonic(StonicTurnStopStrategy),
    PushToTalk(PttStop),
}

impl std::fmt::Debug for TurnStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TurnStop::SpeechTimeout {
                user_speech_timeout,
            } => f
                .debug_struct("SpeechTimeout")
                .field("user_speech_timeout", user_speech_timeout)
                .finish(),
            TurnStop::Stonic(_) => f.write_str("Stonic"),
            TurnStop::PushToTalk(_) => f.write_str("PushToTalk"),
        }
    }
}

/// Pipecat ka `UserTurnStrategies`.
#[derive(Debug, Clone)]
pub struct UserTurnStrategies {
    pub start: Vec<TurnStart>,
    pub stop: Vec<TurnStop>,
}

/// Pipecat ka `LLMUserAggregatorParams`.
#[derive(Debug, Clone)]
pub struct LlmUserAggregatorParams {
    pub vad_analyzer: SileroVadAnalyzer,
    pub user_turn_strategies: UserTurnStrategies,
    pub empty_user_turn: EmptyUserTurnConfig,
}

/// "User chup ho gaya?" ka poora nizaam.
pub fn build_user_params(settings: &Settings) -> LlmUserAggregatorParams {
    let turn = &settings.turn;
    let vad = SileroVadAnalyzer {
        params: VadParams {
            confidence: turn.vad_confidence,
            start_secs: turn.vad_start_secs,
            stop_secs: turn.vad_stop_secs,
        },
    };
    if settings.push_to_talk() {
        // Push-to-talk: baari sirf app ke "shuru / khatam" par (manual_turn). VAD phir bhi
        // chalta hai — kaan (ears.py) isi ke "chup" par Google se jumla pakka karwate hain
        // — magar baari nahi kaat-ta: kamre ka shor / TV Fonix ko nahi kaat-te.
        let empty_turn = if settings.uses_agent() {
            EmptyUserTurnConfig::agent()
        } else {
            EmptyUserTurnConfig::default()
        };
        return LlmUserAggregatorParams {
            vad_analyzer: vad,
            user_turn_strategies: UserTurnStrategies {
                start: vec![TurnStart::External {
                    enable_interruptions: true,
                }],
                stop: vec![TurnStop::PushToTalk(PttStop::with_default_clock())],
            },
            empty_user_turn: empty_turn,
        };
    }
    let stop_strategy = if turn.smart_turn {
        // Smart Turn + Google ka poora jumla (turns.py): chhoti Urdu baat par 3 s ka intezar nahi.
        TurnStop::Stonic(StonicTurnStopStrategy::new(
            Arc::new(TokioTaskManager::new()),
            turn.finished_wait_secs,
            Arc::new(monotonic),
        ))
    } else {
        TurnStop::SpeechTimeout {
            user_speech_timeout: turn.speech_timeout_secs,
        }
    };
    // Baari shuru: VAD (awaaz), ya Google ka PAKKA jumla (VAD na pakre to). Pipecat
    // ka default Google ke kacche likhe (interim) par bhi baari shuru karta hai —
    // aur har nayi baari Fonix ko kaat-ti hai.
    let start_strategies = vec![TurnStart::Vad, TurnStart::TranscriptionFinal];
    let empty_turn = if settings.uses_agent() {
        EmptyUserTurnConfig::agent()
    } else {
        EmptyUserTurnConfig::default()
    };
    LlmUserAggregatorParams {
        vad_analyzer: vad,
        user_turn_strategies: UserTurnStrategies {
            start: start_strategies,
            stop: vec![stop_strategy],
        },
        empty_user_turn: empty_turn,
    }
}

// ── Dimagh ka raasta ────────────────────────────────────────────────────────

/// Chuna hua dimagh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmKind {
    Agent,
    Cloud,
    Anthropic,
    Gemini,
    OpenRouter,
    Grok,
    Nvidia,
    Groq,
}

/// Dimagh ka poora faisla (route selection) — bina client ke bhi test hota hai.
#[derive(Debug, Clone, PartialEq)]
pub struct LlmPlan {
    pub kind: LlmKind,
    pub provider: String,
    pub model: String,
    pub api_key: String,
    pub base_url: Option<String>,
    pub prompt: String,
    pub extra: Value,
    pub thinking: Option<Value>,
    pub reasoning_effort: Option<String>,
}

/// Kaun sa dimagh, kis model par, kis raaste se.
pub fn llm_plan(settings: &Settings) -> LlmPlan {
    let brain = &settings.brain;
    if settings.uses_agent() {
        // Python build_llm yahan foran agent par chala jata hai (prompt bhi nahi banata).
        return LlmPlan {
            kind: LlmKind::Agent,
            provider: brain.provider.clone(),
            model: brain.model.clone(),
            api_key: String::new(),
            base_url: None,
            prompt: String::new(),
            extra: Value::Null,
            thinking: None,
            reasoning_effort: None,
        };
    }
    let prompt = config::conversation_prompt(settings);
    if settings.is_cloud() {
        let cloud = &settings.cloud;
        let mut extra = json!({"extra_body": {"stonic_purpose": cloud.purpose}});
        if !cloud.reasoning.is_empty() {
            extra["reasoning_effort"] = json!(cloud.reasoning);
        }
        return LlmPlan {
            kind: LlmKind::Cloud,
            provider: "cloud".to_string(),
            model: cloud.brain_model.clone(),
            api_key: cloud.token.clone(),
            base_url: Some(format!("{}/v1", cloud.url)),
            prompt,
            extra,
            thinking: None,
            reasoning_effort: None,
        };
    }
    let key = settings.keys.for_brain(&brain.provider).to_string();
    match brain.provider.as_str() {
        "anthropic" => LlmPlan {
            kind: LlmKind::Anthropic,
            provider: brain.provider.clone(),
            model: brain.model.clone(),
            api_key: key,
            base_url: None,
            prompt,
            extra: config::claude_extra(&brain.model, &brain.thinking),
            thinking: config::claude_thinking(&brain.model, &brain.thinking),
            reasoning_effort: None,
        },
        "gemini" => LlmPlan {
            kind: LlmKind::Gemini,
            provider: brain.provider.clone(),
            model: brain.model.clone(),
            api_key: key,
            base_url: None,
            prompt,
            extra: Value::Null,
            thinking: config::gemini_thinking(&brain.model, &brain.thinking),
            reasoning_effort: None,
        },
        "openrouter" => LlmPlan {
            kind: LlmKind::OpenRouter,
            provider: brain.provider.clone(),
            model: brain.model.clone(),
            api_key: key,
            base_url: None,
            prompt,
            extra: json!({"extra_body": {"reasoning": config::openrouter_reasoning(&brain.thinking)}}),
            thinking: None,
            reasoning_effort: None,
        },
        "grok" => LlmPlan {
            kind: LlmKind::Grok,
            provider: brain.provider.clone(),
            model: brain.model.clone(),
            api_key: key,
            base_url: None,
            prompt,
            extra: Value::Null,
            thinking: None,
            reasoning_effort: None,
        },
        "nvidia" => LlmPlan {
            kind: LlmKind::Nvidia,
            provider: brain.provider.clone(),
            model: brain.model.clone(),
            api_key: key,
            // NVIDIA build.nvidia.com OpenAI-compatible hai: sirf base URL badalta hai.
            base_url: Some("https://integrate.api.nvidia.com/v1".to_string()),
            prompt,
            extra: Value::Null,
            thinking: None,
            reasoning_effort: None,
        },
        _ => LlmPlan {
            kind: LlmKind::Groq,
            provider: brain.provider.clone(),
            model: brain.model.clone(),
            api_key: key,
            base_url: None,
            prompt,
            extra: Value::Null,
            thinking: None,
            reasoning_effort: config::groq_reasoning(&brain.model, &brain.thinking),
        },
    }
}

/// Pipecat ke chat LLM service banane wala (jo host laga de).
pub type ChatLlmFactory =
    Arc<dyn Fn(LlmPlan) -> Result<Arc<dyn LlmService>, ConfigError> + Send + Sync>;

static CHAT_LLM_FACTORY: OnceLock<ChatLlmFactory> = OnceLock::new();

/// Pipecat ke chat LLM service laga do (crate mein pipecat nahi).
pub fn set_chat_llm_factory(factory: ChatLlmFactory) -> bool {
    CHAT_LLM_FACTORY.set(factory).is_ok()
}

/// Dimagh. Claude = agent (kaam bhi karta hai); baqi Pipecat ke apne services, sirf baat.
pub fn build_llm(
    settings: &Settings,
    channel: AppChannel,
    bridge: Option<Arc<ToolBridge>>,
) -> Result<Arc<dyn LlmService>, ConfigError> {
    if settings.uses_agent() {
        return build_agent_llm(settings, channel, bridge);
    }
    let plan = llm_plan(settings);
    let Some(factory) = CHAT_LLM_FACTORY.get() else {
        return Err(ConfigError::new(
            "runtime_missing",
            format!(
                "is dimagh ka engine is build mein nahi hai ({:?})",
                plan.kind
            ),
        ));
    };
    factory(plan)
}

/// Agent ka config (agent.py `AgentConfig`).
pub struct AgentConfig {
    pub model: String,
    pub system_prompt: String,
    pub env: HashMap<String, String>,
    pub cwd: String,
    pub effort: String,
    pub thinking: Option<Value>,
    pub builtin_tools: Vec<String>,
    pub app_tools: Vec<config::AgentTool>,
    pub max_turns: i64,
    pub floor: bool,
    pub session_id: String,
    pub resume: bool,
    pub fresh_system_prompt: Option<String>,
    pub memory_dir: String,
    pub life: Option<crate::life::Life>,
    pub skills_plugin: String,
    pub skills: Vec<String>,
    pub voice_gender: String,
    pub voice_script: String,
}

/// Agent ke SDK ke bagair jo cheezein service ko chahiye (screen, desktop, floor).
pub struct AgentExtras {
    pub screen: Option<ScreenTools>,
    pub desktop: Option<DesktopTools>,
    pub floor: Option<Floor>,
    pub parent_pid: u32,
}

/// Agent ka service banane wala (Claude Agent SDK is crate mein nahi).
pub type AgentFactory = Arc<
    dyn Fn(
            AgentConfig,
            AppChannel,
            Option<Arc<ToolBridge>>,
            AgentExtras,
        ) -> Result<Arc<dyn LlmService>, ConfigError>
        + Send
        + Sync,
>;

static AGENT_FACTORY: OnceLock<AgentFactory> = OnceLock::new();

/// Claude Agent SDK wala service laga do.
pub fn set_agent_factory(factory: AgentFactory) -> bool {
    AGENT_FACTORY.set(factory).is_ok()
}

/// Dimagh jo kaam bhi karta hai: Claude Agent SDK (agent.py).
pub fn build_agent_llm(
    settings: &Settings,
    channel: AppChannel,
    bridge: Option<Arc<ToolBridge>>,
) -> Result<Arc<dyn LlmService>, ConfigError> {
    let Some(factory) = AGENT_FACTORY.get() else {
        return Err(ConfigError::new(
            "runtime_missing",
            "Agent ka engine is build mein nahi hai: Claude Agent SDK",
        ));
    };
    let brain = &settings.brain;
    // Is chat ki notebook (Claude Code jaisi): disk par ho to wahin se.
    let home = config::agent_home();
    let session = settings.agent.session.clone();
    let resume = !session.is_empty() && saved_session(&home, &session);
    let mut builtin_tools = settings.agent_limits.tools.clone();
    for name in schedules::SCHEDULE_TOOLS {
        if !builtin_tools.iter().any(|known| known.as_str() == name) {
            builtin_tools.push(name.to_string());
        }
    }
    let agent_config = AgentConfig {
        model: brain.model.clone(),
        system_prompt: config::agent_system_prompt(settings, !resume),
        env: agent_env(settings, &home, "voice"),
        cwd: config::agent_workspace(),
        effort: brain.thinking.clone(),
        thinking: config::agent_thinking(&brain.model, &brain.thinking),
        builtin_tools,
        app_tools: config::agent_tools(settings),
        max_turns: settings.agent_limits.max_steps,
        floor: settings.uses_floor(),
        session_id: session,
        resume,
        fresh_system_prompt: if resume {
            Some(config::agent_system_prompt(settings, true))
        } else {
            None
        },
        memory_dir: settings.agent.memory_dir.clone(),
        life: settings.life.clone(),
        skills_plugin: if settings.skills.on() {
            settings.skills.plugin.clone()
        } else {
            String::new()
        },
        skills: settings.skills.qualified(),
        voice_gender: settings.character.gender.clone(),
        voice_script: settings.voice.script.clone(),
    };
    let extras = AgentExtras {
        screen: match build_screen(settings) {
            Ok(screen) => screen,
            Err(error) => {
                log::warn!("Screen ke haath nahi bane: {error}");
                None
            }
        },
        desktop: build_desktop(),
        floor: if settings.uses_floor() {
            Some(Floor::new(settings.floor_limits.clone()))
        } else {
            None
        },
        parent_pid: parent_pid(),
    };
    factory(agent_config, channel, bridge, extras)
}

/// Session ke bhaari hisse abhi kar lo — event loop ke BAHAR.
///
/// Rust mein modules compile time par judte hain; "preload" ka matlab yahan
/// factories ka garam hona hai. False = is runtime mein agent ka engine nahi.
pub fn preload_agent() -> bool {
    let hot = AGENT_FACTORY.get().is_some();
    if !hot {
        log::debug!("Agent ka engine pehle se load nahi hua: factory install nahi hai");
    }
    hot
}

/// App ka process (engine ko wahi chalata hai).
pub fn parent_pid() -> u32 {
    std::env::var("STONIC_VOICE_PARENT_PID")
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .unwrap_or(0)
}

/// Dimagh ke screen wale haath (screen.py), ya None agar user ne band rakhe hon.
pub fn build_screen(settings: &Settings) -> Result<Option<ScreenTools>, String> {
    if !settings.uses_screen() {
        return Ok(None);
    }
    let limits = &settings.screen_limits;
    let aimer = if settings.screen_aim == "uitars" {
        // Key na ho to bhi banta hai: pehle click par dimagh ko saaf wajah milti
        // hai ("OpenRouter key nahi") aur wo user ko batata hai.
        Some(Aimer::new(
            limits.aim_url.clone(),
            settings.keys.openrouter.clone(),
            limits.aim_model.clone(),
            limits.aim_timeout_secs,
        ))
    } else {
        None
    };
    ScreenTools::new(
        settings.screen_pointing(),
        shared_hands(),
        limits.clone(),
        aimer,
        settings.agent_limits.max_steps as i32,
    )
    .map(Some)
}

/// Desktop ke tools (desktop.py): doosre programs ki windows aur un ka chalna.
///
/// Windows ke bahar kuch nahi. `desktop.rs` ne abhi `DesktopTools` class port nahi
/// ki (sirf us ke functions) — ye marker us ka seam hai.
#[derive(Debug, Clone, Copy, Default)]
pub struct DesktopTools;

impl DesktopTools {
    pub fn new() -> Self {
        Self
    }
}

pub fn build_desktop() -> Option<DesktopTools> {
    if cfg!(windows) {
        Some(DesktopTools::new())
    } else {
        None
    }
}

// ── Agent ka process ka mahaul ──────────────────────────────────────────────
//
// Ye helpers agent.py ke hain; agent.rs mein ye port nahi hui, is liye yahan
// hain (agent_env unhein istemal karti hai).

/// Har raaste par ek jaisa hissa.
///
/// `home` SDK ka apna ghar hai (CLAUDE_CONFIG_DIR): user ke apne Claude Code
/// (~/.claude) se bilkul alag.
pub fn base_env(home: &str) -> HashMap<String, String> {
    [
        ("CLAUDE_CONFIG_DIR", home),
        // Default band: auto memory sirf tab jab app yaadash ka folder de.
        ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
        // Update ki jaanch, telemetry aur error report: Fonix ke andar in ka koi kaam nahi.
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("DISABLE_AUTOUPDATER", "1"),
        // Windows par Git Bash ho ya na ho, hukm PowerShell mein chalein.
        ("CLAUDE_CODE_USE_POWERSHELL_TOOL", "1"),
        // Hamare apne tools thore hain: un ka naqsha shuru se saamne ho.
        ("ENABLE_TOOL_SEARCH", "false"),
        // SDK ka sarkari label (User-Agent): request kis app se aayi.
        ("CLAUDE_AGENT_SDK_CLIENT_APP", "stonic-ai"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect()
}

/// Custom API: user ki apni Anthropic key, seedha Anthropic par.
pub fn key_env(api_key: &str) -> HashMap<String, String> {
    HashMap::from([("ANTHROPIC_API_KEY".to_string(), api_key.to_string())])
}

/// OpenRouter ka Anthropic-jaisa raasta.
pub const OPENROUTER_ANTHROPIC_URL: &str = "https://openrouter.ai/api";

/// Custom API, OpenRouter par Claude.
pub fn openrouter_env(api_key: &str, model: &str) -> HashMap<String, String> {
    [
        ("ANTHROPIC_BASE_URL", OPENROUTER_ANTHROPIC_URL.to_string()),
        ("ANTHROPIC_AUTH_TOKEN", api_key.to_string()),
        ("ANTHROPIC_API_KEY", String::new()),
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL", model.to_string()),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL", model.to_string()),
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", model.to_string()),
        ("CLAUDE_CODE_SUBAGENT_MODEL", model.to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

/// Custom API, muft Gemini key par: request isi engine ke pul se Google tak.
pub fn gemini_env(relay_url: &str, ticket: &str, model: &str) -> HashMap<String, String> {
    [
        ("ANTHROPIC_BASE_URL", relay_url.to_string()),
        ("ANTHROPIC_AUTH_TOKEN", ticket.to_string()),
        ("ANTHROPIC_API_KEY", String::new()),
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL", model.to_string()),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL", model.to_string()),
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", model.to_string()),
        ("CLAUDE_CODE_SUBAGENT_MODEL", model.to_string()),
        ("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "1".to_string()),
        ("DISABLE_NON_ESSENTIAL_MODEL_CALLS", "1".to_string()),
        // Pul isi PC par hai: user ki machine ka proxy beech mein na aaye.
        ("NO_PROXY", "127.0.0.1,localhost".to_string()),
        ("no_proxy", "127.0.0.1,localhost".to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

/// Fonix Cloud: Claude ki request hamare gateway se guzarti hai (`/v1/messages`).
pub fn cloud_env(gateway_url: &str, token: &str, purpose: &str) -> HashMap<String, String> {
    HashMap::from([
        ("ANTHROPIC_BASE_URL".to_string(), gateway_url.to_string()),
        ("ANTHROPIC_AUTH_TOKEN".to_string(), token.to_string()),
        (
            "ANTHROPIC_CUSTOM_HEADERS".to_string(),
            format!("x-stonic-purpose: {purpose}"),
        ),
    ])
}

/// Claude Code (SDK ka process) ka mahaul: apna ghar + raasta (Cloud gateway /
/// apni key / OpenRouter / Gemini relay).
///
/// New ki baat-cheet aur Classic ka kaam (work.py) — dono isi se: ek hi raasta,
/// ek hi qaida. `purpose` sirf Gemini ke pul ke liye: din ki hadd par kaun sa
/// kaam doosre muft model par ja sakta hai (voice / world), aur kaun sa nahi
/// (soul / visual / work).
pub fn agent_env(settings: &Settings, home: &str, purpose: &str) -> HashMap<String, String> {
    let brain = &settings.brain;
    let auth: HashMap<String, String> = if settings.is_cloud() {
        let cloud = &settings.cloud;
        cloud_env(&cloud.url, &cloud.token, &cloud.purpose)
    } else if brain.provider == "openrouter" {
        openrouter_env(&settings.keys.openrouter, &brain.model)
    } else if brain.provider == "gemini" {
        // Muft Gemini key: wohi Claude Code dimagh, model Gemini — engine ke pul se.
        match gemini_relay::ticket_for(
            &settings.keys.gemini,
            &brain.model,
            &brain.thinking,
            purpose,
        ) {
            Ok(ticket) => {
                let relay_url = gemini_relay::base_url().unwrap_or_else(|error| {
                    log::warn!("Gemini relay ka pata nahi: {error}");
                    String::new()
                });
                let model = gemini_relay::model_for(&ticket);
                let model = if model.is_empty() {
                    brain.model.clone()
                } else {
                    model
                };
                gemini_env(&relay_url, &ticket, &model)
            }
            Err(error) => {
                // shortcut: ticket na bane to sirf base env; CLI khud saaf auth
                // error dega. Upgrade: agent_env ko Result banana.
                log::warn!("Gemini relay ka ticket nahi bana: {error}");
                HashMap::new()
            }
        }
    } else {
        key_env(&settings.keys.anthropic)
    };
    let mut env = base_env(home);
    env.extend(auth);
    env
}

/// Is chat ki notebook disk par hai? (`CLAUDE_CONFIG_DIR/projects/<folder>/<id>.jsonl`)
pub fn saved_session(home: &str, session_id: &str) -> bool {
    if home.is_empty() || session_id.is_empty() {
        return false;
    }
    let projects = Path::new(home).join("projects");
    let Ok(entries) = std::fs::read_dir(projects) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path().join(format!("{session_id}.jsonl"));
        if path.is_file() && path.metadata().map(|meta| meta.len() > 0).unwrap_or(false) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex as SyncMutex;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn settings_with(listen: &str) -> Settings {
        let mut settings = Settings::default();
        settings.listen = listen.to_string();
        settings
    }

    #[test]
    fn max_buffered_audio_is_twenty_seconds_of_pcm16() {
        assert_eq!(MAX_BUFFERED_AUDIO_BYTES, 16000 * 2 * 20);
    }

    #[test]
    fn buffered_audio_frames_slices_twenty_ms_chunks() {
        // 16000 Hz -> 320 samples -> 640 bytes per chunk.
        let audio = vec![0u8; 1300];
        let frames = buffered_audio_frames(&audio, 16000);
        assert_eq!(frames.len(), 3); // 0..640, 640..1280, 1280..1300 (even part)
        let Frame::InputAudioRaw {
            audio,
            sample_rate,
            num_channels,
        } = &frames[0]
        else {
            panic!("input audio frame");
        };
        assert_eq!(audio.len(), 640);
        assert_eq!(*sample_rate, 16000);
        assert_eq!(*num_channels, 1);
    }

    #[test]
    fn buffered_audio_frames_drops_odd_tail_and_empty_input() {
        assert!(buffered_audio_frames(&[], 16000).is_empty());
        assert!(buffered_audio_frames(&[0u8; 10], 0).is_empty());
        // 1 byte: range(0, 0, step) khali.
        assert!(buffered_audio_frames(&[0u8; 1], 16000).is_empty());
    }

    #[test]
    fn buffered_audio_frames_clips_to_the_limit() {
        let audio = vec![0u8; MAX_BUFFERED_AUDIO_BYTES + 1000];
        let frames = buffered_audio_frames(&audio, 16000);
        let total: usize = frames
            .iter()
            .map(|frame| match frame {
                Frame::InputAudioRaw { audio, .. } => audio.len(),
                _ => 0,
            })
            .sum();
        assert!(total <= MAX_BUFFERED_AUDIO_BYTES);
    }

    #[test]
    fn push_to_talk_params_use_external_start_and_ptt_stop() {
        let mut settings = settings_with("ptt");
        settings.agent_limits.enabled = true;
        let params = build_user_params(&settings);
        assert_eq!(
            &params.user_turn_strategies.start,
            &vec![TurnStart::External {
                enable_interruptions: true
            }]
        );
        assert!(ptt_stop_strategy(&params).is_some());
        assert_eq!(params.empty_user_turn, EmptyUserTurnConfig::agent());
    }

    #[test]
    fn push_to_talk_without_agent_has_default_empty_turn() {
        let mut settings = settings_with("ptt");
        settings.agent_limits.enabled = false;
        let params = build_user_params(&settings);
        assert_eq!(params.empty_user_turn, EmptyUserTurnConfig::default());
    }

    #[test]
    fn smart_turn_selects_stonic_stop_and_default_selects_speech_timeout() {
        let mut settings = Settings::default();
        settings.turn.smart_turn = true;
        settings.turn.finished_wait_secs = 1.7;
        let params = build_user_params(&settings);
        assert!(matches!(
            &params.user_turn_strategies.stop[0],
            TurnStop::Stonic(_)
        ));
        assert_eq!(
            params.user_turn_strategies.start,
            vec![TurnStart::Vad, TurnStart::TranscriptionFinal]
        );

        settings.turn.smart_turn = false;
        settings.turn.speech_timeout_secs = 2.5;
        let params = build_user_params(&settings);
        match &params.user_turn_strategies.stop[0] {
            TurnStop::SpeechTimeout {
                user_speech_timeout,
            } => {
                assert_eq!(*user_speech_timeout, 2.5)
            }
            other => panic!("expected speech timeout, got {other:?}"),
        }
    }

    #[test]
    fn vad_params_come_from_settings() {
        let mut settings = Settings::default();
        settings.turn.vad_confidence = 0.42;
        settings.turn.vad_start_secs = 0.11;
        settings.turn.vad_stop_secs = 0.66;
        let params = build_user_params(&settings);
        assert_eq!(
            params.vad_analyzer.params,
            VadParams {
                confidence: 0.42,
                start_secs: 0.11,
                stop_secs: 0.66
            }
        );
    }

    #[test]
    fn agent_env_always_has_the_base_route() {
        let settings = Settings::default();
        let env = agent_env(&settings, r"C:\Home", "voice");
        assert_eq!(env["CLAUDE_CONFIG_DIR"], r"C:\Home");
        assert_eq!(env["CLAUDE_CODE_USE_POWERSHELL_TOOL"], "1");
        assert_eq!(env["ENABLE_TOOL_SEARCH"], "false");
        assert_eq!(env["CLAUDE_AGENT_SDK_CLIENT_APP"], "stonic-ai");
    }

    #[test]
    fn agent_env_anthropic_uses_the_user_key() {
        let mut settings = Settings::default();
        settings.brain.provider = "anthropic".to_string();
        settings.keys.anthropic = "sk-ant".to_string();
        let env = agent_env(&settings, "home", "voice");
        assert_eq!(env["ANTHROPIC_API_KEY"], "sk-ant");
        assert!(!env.contains_key("ANTHROPIC_BASE_URL"));
    }

    #[test]
    fn agent_env_openrouter_switches_the_base_url() {
        let mut settings = Settings::default();
        settings.brain.provider = "openrouter".to_string();
        settings.brain.model = "anthropic/claude".to_string();
        settings.keys.openrouter = "sk-or".to_string();
        let env = agent_env(&settings, "home", "voice");
        assert_eq!(env["ANTHROPIC_BASE_URL"], OPENROUTER_ANTHROPIC_URL);
        assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "sk-or");
        assert_eq!(env["ANTHROPIC_API_KEY"], "");
        assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "anthropic/claude");
        assert_eq!(env["CLAUDE_CODE_SUBAGENT_MODEL"], "anthropic/claude");
    }

    #[test]
    fn agent_env_cloud_uses_the_gateway_and_purpose() {
        let mut settings = Settings::default();
        settings.mode = "cloud".to_string();
        settings.cloud.url = "https://cloud.example".to_string();
        settings.cloud.token = "device".to_string();
        settings.cloud.purpose = "voice-beta".to_string();
        let env = agent_env(&settings, "home", "world");
        assert_eq!(env["ANTHROPIC_BASE_URL"], "https://cloud.example");
        assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "device");
        assert_eq!(
            env["ANTHROPIC_CUSTOM_HEADERS"],
            "x-stonic-purpose: voice-beta"
        );
    }

    #[test]
    fn llm_plan_selects_the_agent_first() {
        let settings = Settings::default();
        assert_eq!(llm_plan(&settings).kind, LlmKind::Agent);
    }

    #[test]
    fn llm_plan_covers_every_provider() {
        let mut settings = Settings::default();
        settings.agent_limits.enabled = false;
        for (provider, kind) in [
            ("anthropic", LlmKind::Anthropic),
            ("gemini", LlmKind::Gemini),
            ("openrouter", LlmKind::OpenRouter),
            ("grok", LlmKind::Grok),
            ("nvidia", LlmKind::Nvidia),
            ("groq", LlmKind::Groq),
            ("something-else", LlmKind::Groq),
        ] {
            settings.brain.provider = provider.to_string();
            assert_eq!(llm_plan(&settings).kind, kind, "{provider}");
        }
    }

    #[test]
    fn llm_plan_cloud_uses_the_gateway() {
        let mut settings = Settings::default();
        settings.agent_limits.enabled = false;
        settings.mode = "cloud".to_string();
        settings.cloud.url = "https://cloud.example".to_string();
        settings.cloud.brain_model = "brain".to_string();
        settings.cloud.token = "device".to_string();
        settings.cloud.reasoning = "low".to_string();
        let plan = llm_plan(&settings);
        assert_eq!(plan.kind, LlmKind::Cloud);
        assert_eq!(plan.model, "brain");
        assert_eq!(plan.api_key, "device");
        assert_eq!(plan.base_url.as_deref(), Some("https://cloud.example/v1"));
        assert_eq!(plan.extra["reasoning_effort"], "low");
    }

    #[test]
    fn speaker_plan_follows_the_route() {
        let mut settings = Settings::default();
        settings.mode = "cloud".to_string();
        assert_eq!(speaker_plan(&settings).kind, SpeakerKind::Cloud);

        settings.mode = "custom".to_string();
        settings.voice_engine = "live".to_string();
        assert_eq!(speaker_plan(&settings).kind, SpeakerKind::Live);

        settings.voice_engine = "tts".to_string();
        settings.keys.gemini = "g".to_string();
        settings.keys.gemini_backup = "b".to_string();
        let plan = speaker_plan(&settings);
        assert_eq!(plan.kind, SpeakerKind::Expressive);
        assert_eq!(
            plan.keys,
            vec![
                ("key".to_string(), "g".to_string()),
                ("backup".to_string(), "b".to_string())
            ]
        );
    }

    #[test]
    fn build_tts_keeps_the_chunking_numbers() {
        let mut settings = Settings::default();
        settings.voice.chunk_min_chars = 12;
        settings.voice.chunk_next_min_chars = 34;
        settings.voice.chunk_max_hold_secs = 0.7;
        settings.voice.style = "warm".to_string();
        let tts = build_tts(&settings, None);
        assert_eq!(tts.chunk_min_chars, 12);
        assert_eq!(tts.chunk_next_min_chars, 34);
        assert_eq!(tts.chunk_max_hold_secs, 0.7);
        assert_eq!(tts.style, "warm");
        assert_eq!(tts.stop_frame_timeout_s, FIRST_AUDIO_PATIENCE_SECS);
    }

    #[test]
    fn saved_session_needs_a_nonempty_notebook() {
        let root = std::env::temp_dir().join(format!("stonic-pipeline-{}", std::process::id()));
        let folder = root.join("projects").join("work");
        std::fs::create_dir_all(&folder).unwrap();
        assert!(!saved_session(root.to_str().unwrap(), "abc"));
        std::fs::write(folder.join("abc.jsonl"), b"{}").unwrap();
        assert!(saved_session(root.to_str().unwrap(), "abc"));
        assert!(!saved_session(root.to_str().unwrap(), ""));
        assert!(!saved_session("", "abc"));
        std::fs::write(folder.join("empty.jsonl"), b"").unwrap();
        assert!(!saved_session(root.to_str().unwrap(), "empty"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn webrtc_request_parses_the_offer() {
        let request = SmallWebRTCRequest::from_dict(json!({
            "sdp": "v=0",
            "type": "offer",
            "pc_id": "pc-1",
            "restart_pc": true,
        }))
        .unwrap();
        assert_eq!(request.sdp, "v=0");
        assert_eq!(request.kind, "offer");
        assert_eq!(request.pc_id.as_deref(), Some("pc-1"));
        assert!(request.restart_pc);

        let fresh = SmallWebRTCRequest::from_dict(json!({"sdp": "v=0", "type": "offer"})).unwrap();
        assert_eq!(fresh.pc_id, None);

        assert!(SmallWebRTCRequest::from_dict(json!({"sdp": "v=0"})).is_err());
        assert!(SmallWebRTCRequest::from_dict(json!("v=0")).is_err());
    }

    #[test]
    fn ice_candidates_parse_and_reject_bad_shapes() {
        let candidate = IceCandidate::from_dict(json!({
            "candidate": "candidate:1",
            "sdp_mid": "audio",
            "sdp_mline_index": 0,
        }))
        .unwrap();
        assert_eq!(candidate.candidate, "candidate:1");
        assert_eq!(candidate.sdp_mid.as_deref(), Some("audio"));
        assert_eq!(candidate.sdp_mline_index, Some(0));

        assert!(IceCandidate::from_dict(json!({})).is_err());
        assert!(
            IceCandidate::from_dict(json!({"candidate": "x", "sdp_mline_index": "0"})).is_err()
        );
    }

    struct FakeConnection;

    #[async_trait]
    impl WebRtcConnection for FakeConnection {
        async fn is_connected(&self) -> bool {
            true
        }

        async fn connect(&self) -> Result<(), String> {
            Ok(())
        }

        async fn disconnect(&self) -> Result<(), String> {
            Ok(())
        }
    }

    struct FakeBackend {
        candidates: SyncMutex<Vec<(String, usize)>>,
    }

    #[async_trait]
    impl WebRtcBackend for FakeBackend {
        async fn answer(&self, request: &SmallWebRTCRequest) -> Result<WebRtcAnswer, String> {
            Ok(WebRtcAnswer {
                sdp: format!("answer for {}", request.sdp),
                kind: "answer".to_string(),
                pc_id: request.pc_id.clone().unwrap_or_else(|| "new".to_string()),
                connection: SmallWebRTCConnection::new(Arc::new(FakeConnection)),
            })
        }

        async fn add_candidates(
            &self,
            pc_id: &str,
            candidates: &[IceCandidate],
        ) -> Result<(), String> {
            self.candidates
                .lock()
                .push((pc_id.to_string(), candidates.len()));
            Ok(())
        }

        async fn close(&self) {}
    }

    #[tokio::test]
    async fn request_handler_needs_a_backend() {
        let handler = SmallWebRTCRequestHandler::new();
        let request =
            SmallWebRTCRequest::from_dict(json!({"sdp": "v=0", "type": "offer"})).unwrap();
        let result = handler.handle_web_request(request, |_connection| {}).await;
        assert!(result.is_err());
        assert!(
            handler
                .handle_patch_request(SmallWebRTCPatchRequest::new("pc".to_string(), Vec::new()))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn request_handler_answers_and_forwards_candidates() {
        let backend = Arc::new(FakeBackend {
            candidates: SyncMutex::new(Vec::new()),
        });
        let handler = SmallWebRTCRequestHandler::with_backend(backend.clone());
        let request = SmallWebRTCRequest::from_dict(json!({
            "sdp": "v=0",
            "type": "offer",
            "pc_id": "pc-1",
        }))
        .unwrap();
        let called = Arc::new(AtomicUsize::new(0));
        let flag = called.clone();
        let reply = handler
            .handle_web_request(request, move |_connection| {
                flag.fetch_add(1, Ordering::SeqCst);
            })
            .await
            .unwrap();
        assert_eq!(called.load(Ordering::SeqCst), 1);
        assert_eq!(reply["sdp"], "answer for v=0");
        assert_eq!(reply["type"], "answer");
        assert_eq!(reply["pc_id"], "pc-1");

        handler
            .handle_patch_request(SmallWebRTCPatchRequest::new(
                "pc-1".to_string(),
                vec![IceCandidate {
                    candidate: "c".to_string(),
                    ..Default::default()
                }],
            ))
            .await
            .unwrap();
        assert_eq!(
            backend.candidates.lock().as_slice(),
            &[("pc-1".to_string(), 1)]
        );

        handler.close().await;
        let request =
            SmallWebRTCRequest::from_dict(json!({"sdp": "v=0", "type": "offer"})).unwrap();
        assert!(handler.handle_web_request(request, |_| {}).await.is_err());
    }

    #[tokio::test]
    async fn manual_turn_without_a_session_delivers_nothing() {
        assert!(!manual_turn("start", &[0u8; 640], 16000).await);
        assert!(!manual_turn("end", &[], 16000).await);
    }

    #[tokio::test]
    async fn session_state_settles_the_public_status() {
        let mut settings = Settings::default();
        settings.mode = "custom".to_string();
        let state = SessionState::new(7, settings, Some(1.0));
        state.add_turn();
        state.set_last_latency_ms(Some(123));
        state.set_last_error(Some(json!({"code": "network"})));
        let public = state.public();
        assert_eq!(public["id"], 7);
        assert_eq!(public["turns"], 1);
        assert_eq!(public["last_latency_ms"], 123);
        assert_eq!(public["last_error"]["code"], "network");
        assert!(public.get("mode").is_some());
    }

    #[tokio::test]
    async fn config_received_records_a_monotonic_stamp() {
        config_received();
        assert!(CONFIG_AT.lock().is_some());
    }

    #[test]
    fn since_formats_known_starts_only() {
        assert_eq!(_since(None), "?");
        assert_eq!(_since(Some(0.0)), "?");
        assert!(_since(Some(monotonic())).ends_with(" ms"));
    }
}
