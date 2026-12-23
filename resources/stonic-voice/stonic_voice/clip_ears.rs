//! Push-to-talk ke kaan: har baari ki POORI clip, ek dafa likhwai.
//!
//! Aam baat-cheet ("Conversation") mein kaan Google ki Live line hain (ears.rs):
//! user kab bolna shuru / band kare, ye pata nahi — line hamesha khuli rehti hai.
//! Push-to-talk mein baari ki shuru aur khatam app batati hai (key daba / chhodi,
//! `/beta/turn` -> pipeline.manual_turn -> ProposedUser*SpeakingFrame). To:
//!
//!     key dabi     -> yahan clip record hone lagti hai (mic ki awaaz + judne se
//!                     pehle ki awaaz jo app ne yaad rakhi thi)
//!     key chhodi   -> clip band (thori `grace_secs` mohlat: raaste mein atki aakhri
//!                     awaaz bhi aa jaye), Opus mein (~3.6 KB fi second — WAV se 9
//!                     guna chhoti, upload foran) -> Google ka FILE wala model
//!                     (gemini-3.5-transcribe) -> ek pakka jumla (TranscriptionFrame)
//!
//! Faide (Usman, 14 Nov 2026: "key dabate hi foran ready, Waking ka intezar nahi"):
//!   - Koi line nahi = baat-cheet "tayyar" khadi reh sakti hai (app ka standby)
//!     bina kisi kharche ke. Live line khuli rakhna ping maangta hai (bill hota hai)
//!     aur ~10 min par badalni padti hai.
//!   - Sirf boli hui clip ka paisa.
//! Naap (14 Nov, Vertex global, Opus): 3-5 s ki clip ~0.45-0.8 s mein likhi gayi;
//! ["ur-PK","en-US"] ke saath Roman Urdu ("mujhe kal subah 9:00 baje ..."); bina
//! zubaan ke Devanagari. "Smart" mode beech ke lafz kha gaya — VERBATIM hi.
//!
//! Raaste:
//!   Fonix Cloud  -> gateway POST /v1/voice-beta/transcribe (plan, hisaab, zubaan wahan)
//!   Apni key      -> seedha Google (user ki Gemini key, wohi jo Live kaan ki hai)
//!
//! Turn ka faisla (turns.PushToTalkStopStrategy) ko yahan se do khabrein seedhi jati
//! hain: "clip likhi ja rahi hai" (chhodte hi — warna wo "khali baari" samajh kar
//! band kar deta) aur "likh di" (lafz mile ya nahi — khali ho to baari foran band).
//!
//! Ghalti: plan / login / chabi ki (dobara koshish bekaar) = ErrorFrame (app wajah
//! dikhati hai, baat-cheet band — Live kaan jaisa). Lamhe bhar ki (internet,
//! Google busy) = ek dafa dobara; phir bhi na ho to baat-cheet NAHI tootti: app ko
//! "stonic-unheard" ("dobara bolo") aur baari khali.
//!
//! Rust port of `clip_ears.py`. Pipecat (`STTService`, frames), Google ka SDK aur
//! soundfile yahan local traits/types hain: transcription [`ClipTranscriber`] se,
//! Google ka file model [`GeminiFileClient`] se, frames [`ClipOutput`] se bahar.
//! Opus encoder is crate mein nahi (koi Opus dependency nahi) is liye WAV raasta
//! chalta hai — Python bhi Opus na banne par WAV bhejta hai.

#![allow(dead_code)]

use std::fmt;
use std::ops::Deref;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use parking_lot::Mutex as SyncMutex;
use serde_json::{json, Map, Value};

use crate::cloud::describe_denial;
use crate::ears::{FrameDirection, time_now_iso8601};
use crate::errors;
use crate::turns::{BoxFuture, Clock, TaskId, TaskManager, monotonic};

pub const TRANSCRIBE_PATH: &str = "/v1/voice-beta/transcribe";
pub const SAMPLE_RATE: u32 = 16000;

// Chhodne ke baad itni der aur suno: WebRTC ki awaaz `/beta/turn` ke "end" se thori
// peeche pohanch sakti hai. App pehle hi chup ka intezar kar ke "end" bhejti hai
// (lib/ptt/controller TRAIL_SILENCE_MS), is liye ye sirf raaste ki der hai.
pub const GRACE_SECS: f64 = 0.12;
// Ek baari ki hadd (app ki TURN_MAX_MS 120 s + mohlat).
pub const MAX_CLIP_SECS: f64 = 125.0;
// Is se chhoti clip mein koi lafz nahi ho sakta.
pub const MIN_CLIP_SECS: f64 = 0.2;
// Poori clip ki sab se oonchi awaaz is se kam = bilkul khamoshi (mute mic, ghalti se
// dabi key): Google ko bhejo hi mat. -56 dBFS — dheemi se dheemi baat bhi is se upar.
pub const SILENT_PEAK: i32 = 50;
// Gateway / Google itni der mein likh na saken to (ek dafa dobara, phir) chhor do.
pub const TIMEOUT_SECS: f64 = 15.0;
pub const CONNECT_TIMEOUT_SECS: f64 = 8.0;
// Connection itni der khali rahe to agli baari shuru hote hi garam kar lo (TLS ka
// intezar chhodne ke baad wale qeemti lamhon mein na aaye).
pub const REWARM_AFTER_SECS: f64 = 60.0;
pub const KEEP_ALIVE_SECS: f64 = 300.0;

// Dobara koshish bekaar (user ko kuch karna hai) — Live kaan jaisa: app wajah dikhati hai.
pub const PERMANENT_CLOUD: [&str; 3] = ["cloud_signin", "cloud_no_plan", "cloud_limit"];

// Shuru / aakhir ki khamoshi: app "end" se pehle ~0.9 s chup ka intezar karti hai, aur key
// dabane ke baad bolne mein lamha lagta hai. Wo awaaz Google ko bhejna = paisa + likhai
// ka kabhi Urdu script mein palatna (14 Nov naapa: khamoshi wali clip ek dafa Urdu script,
// kaati hui hamesha Roman). Kinare par itni awaaz chhorte hain — pehla / aakhri lafz na kate.
pub const TRIM_MARGIN_SECS: f64 = 0.25;
pub const TRIM_FRAME_SECS: f64 = 0.02;
// Kis se kam = khamoshi: clip ki sab se oonchi 20 ms ki taaqat ka itna hissa (ya kam se kam ye RMS).
pub const TRIM_RELATIVE: f64 = 0.02; // -34 dB: dheemi baat (sargoshi) bhi is se upar; kamre ka shor neeche
pub const TRIM_FLOOR_RMS: f64 = 120.0;

// ── Ghalti ──────────────────────────────────────────────────────────────────

/// Clip likhi na ja saki. `code` app ki zubaan mein; `permanent` = dobara koshish bekaar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipError {
    pub code: String,
    pub detail: String,
    pub permanent: bool,
}

impl ClipError {
    pub fn new(code: impl Into<String>, detail: impl Into<String>, permanent: bool) -> Self {
        Self {
            code: code.into(),
            detail: detail.into(),
            permanent,
        }
    }
}

impl fmt::Display for ClipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.detail.is_empty() {
            f.write_str(&self.code)
        } else {
            f.write_str(&self.detail)
        }
    }
}

impl std::error::Error for ClipError {}

fn short(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

// ── Likhne wale: seam ───────────────────────────────────────────────────────

/// Ek clip ko jumla banane wala (Cloud gateway ya Google ka file model).
///
/// Har ghalti [`ClipError`] hai: `permanent` batata hai ke dobara koshish bekaar.
#[async_trait]
pub trait ClipTranscriber: Send + Sync {
    /// Connection garam kar lo (best effort).
    async fn warm(&self);
    async fn transcribe(
        &self,
        audio: &[u8],
        mime: &str,
        vocabulary: &[String],
    ) -> Result<String, ClipError>;
    async fn close(&self);
}

// ── Awaaz ki shakl ──────────────────────────────────────────────────────────

/// PCM16 mono ka WAV container.
pub fn pcm_to_wav(pcm: &[u8], rate: u32) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// Opus (OGG) encoder ki jagah seam.
///
/// Python pipecat ke saath libsndfile (`soundfile`) use karta hai; is crate mein koi
/// Opus dependency nahi. `None` = na bana, WAV par gir jao (Python ka bhi fallback).
pub trait OpusEncoder: Send + Sync {
    fn encode_ogg_opus(&self, pcm: &[u8], rate: u32) -> Option<Vec<u8>>;
}

/// PCM16 mono -> (bytes, mime). Opus pehle — 9 guna chhota; na bane to WAV (hamesha chalta hai).
///
/// Is crate mein koi Opus encoder nahi, is liye ye WAV deta hai (Python ka fallback
/// raasta). Opus chahiye to [`encode_clip_with`] aur [`OpusEncoder`] dekho.
pub fn encode_clip(pcm: &[u8], rate: u32) -> (Vec<u8>, String) {
    (pcm_to_wav(pcm, rate), "audio/wav".to_string())
}

/// Opus encoder ho to wohi, warna WAV (Python `encode_clip` ka poora faisla).
pub fn encode_clip_with(
    pcm: &[u8],
    rate: u32,
    opus: Option<&dyn OpusEncoder>,
) -> (Vec<u8>, String) {
    if let Some(opus) = opus {
        if let Some(data) = opus.encode_ogg_opus(pcm, rate) {
            if data.len() >= 4 && &data[..4] == b"OggS" {
                return (data, "audio/ogg".to_string());
            }
        }
    }
    encode_clip(pcm, rate)
}

fn pcm_samples(pcm: &[u8]) -> impl Iterator<Item = i16> + '_ {
    pcm.chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
}

/// Clip ke shuru aur aakhir ki khamoshi kaato (beech ki nahi), kinare par `TRIM_MARGIN_SECS` chhor kar.
pub fn trim_silence(pcm: &[u8], rate: u32) -> Vec<u8> {
    let samples: Vec<i16> = pcm_samples(pcm).collect();
    let step = (((rate as f64) * TRIM_FRAME_SECS) as usize).max(1);
    let count = samples.len() / step;
    if count < 3 {
        return pcm.to_vec();
    }
    let mut rms = Vec::with_capacity(count);
    let mut max_rms = 0.0f64;
    for index in 0..count {
        let frame = &samples[index * step..(index + 1) * step];
        let mean = frame
            .iter()
            .map(|sample| (*sample as f64) * (*sample as f64))
            .sum::<f64>()
            / step as f64;
        let value = mean.sqrt();
        max_rms = max_rms.max(value);
        rms.push(value);
    }
    let threshold = TRIM_FLOOR_RMS.max(max_rms * TRIM_RELATIVE);
    let loud: Vec<usize> = (0..count).filter(|index| rms[*index] >= threshold).collect();
    if loud.is_empty() {
        return pcm.to_vec();
    }
    let margin = (TRIM_MARGIN_SECS / TRIM_FRAME_SECS) as usize;
    let first = loud[0].saturating_sub(margin);
    let last = (loud[loud.len() - 1] + 1 + margin).min(count);
    let end = if last >= count {
        samples.len()
    } else {
        last * step
    };
    samples[first * step..end]
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

/// Kisi aur rate ki awaaz 16 kHz par (aam taur par sab 16 kHz hi aati hai).
///
/// numpy `np.interp(np.linspace(0, n-1, count), arange(n), samples)` jaisa.
pub fn resample(pcm: &[u8], rate: u32) -> Vec<u8> {
    if rate == SAMPLE_RATE || pcm.is_empty() {
        return pcm.to_vec();
    }
    let samples: Vec<f32> = pcm_samples(pcm).map(|sample| sample as f32).collect();
    if samples.is_empty() {
        return Vec::new();
    }
    let count = (((samples.len() as f64) * SAMPLE_RATE as f64 / rate as f64) as usize).max(1);
    let last = samples.len() - 1;
    let mut out = Vec::with_capacity(count * 2);
    for index in 0..count {
        let x = if count == 1 {
            0.0
        } else {
            index as f64 * last as f64 / (count - 1) as f64
        };
        let low = x.floor() as usize;
        let high = (low + 1).min(last);
        let frac = (x - low as f64) as f32;
        let value = if low >= last {
            samples[last]
        } else {
            samples[low] + (samples[high] - samples[low]) * frac
        };
        let value = value.trunc().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

/// Ek baari ki clip (record hoti hui).
#[derive(Debug, Clone)]
struct Clip {
    #[allow(dead_code)]
    started: f64,
    pcm: Vec<u8>,
    ending: Option<f64>,
}

impl Clip {
    fn new(started: f64) -> Self {
        Self {
            started,
            pcm: Vec::new(),
            ending: None,
        }
    }

    fn add(&mut self, audio: &[u8], rate: u32) {
        if self.pcm.len() >= (MAX_CLIP_SECS * SAMPLE_RATE as f64) as usize * 2 {
            return;
        }
        self.pcm.extend_from_slice(&resample(audio, rate));
    }

    fn seconds(&self) -> f64 {
        self.pcm.len() as f64 / 2.0 / SAMPLE_RATE as f64
    }

    fn silent(&self) -> bool {
        if self.pcm.is_empty() {
            return true;
        }
        pcm_samples(&self.pcm)
            .map(|sample| (sample as i32).abs())
            .max()
            .unwrap_or(0)
            < SILENT_PEAK
    }
}

// ── Likhne wale: Cloud aur apni key ─────────────────────────────────────────

/// Fonix Cloud ka gateway: plan, zubaan aur hisaab wahan; yahan sirf clip aur khaas lafz.
pub struct CloudClipTranscriber {
    http: reqwest::Client,
    url: String,
    token: String,
}

impl CloudClipTranscriber {
    pub fn new(
        url: impl Into<String>,
        token: impl Into<String>,
        timeout_secs: f64,
    ) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs_f64(CONNECT_TIMEOUT_SECS))
            .timeout(Duration::from_secs_f64(timeout_secs))
            .pool_idle_timeout(Duration::from_secs_f64(KEEP_ALIVE_SECS))
            .build()?;
        Ok(Self {
            http,
            url: url.into(),
            token: token.into(),
        })
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.url.trim_end_matches('/'), path)
    }
}

#[async_trait]
impl ClipTranscriber for CloudClipTranscriber {
    async fn warm(&self) {
        if let Err(error) = self
            .http
            .get(self.endpoint("/health"))
            .bearer_auth(&self.token)
            .send()
            .await
        {
            log::debug!("Clip kaan: gateway garam na ho saka ({error})");
        }
    }

    async fn transcribe(
        &self,
        audio: &[u8],
        mime: &str,
        vocabulary: &[String],
    ) -> Result<String, ClipError> {
        let mut payload = Map::new();
        payload.insert(
            "audio".to_string(),
            json!(base64::engine::general_purpose::STANDARD.encode(audio)),
        );
        payload.insert("mime".to_string(), json!(mime));
        if !vocabulary.is_empty() {
            payload.insert("vocabulary".to_string(), json!(vocabulary));
        }
        let response = self
            .http
            .post(self.endpoint(TRANSCRIBE_PATH))
            .bearer_auth(&self.token)
            .json(&Value::Object(payload))
            .send()
            .await
            .map_err(|error| {
                ClipError::new(
                    "network",
                    short(&format!("Error: {error}"), 200),
                    false,
                )
            })?;
        let status = response.status().as_u16();
        if status != 200 {
            if status == 404 {
                // Purana gateway (ye raasta abhi laga nahi). App ko session par hi bata
                // diya jata hai (transcribe capability); yahan pohanchna ghalti hai.
                return Err(ClipError::new(
                    "cloud_unavailable",
                    "Fonix Cloud does not have push-to-talk transcription yet.",
                    false,
                ));
            }
            let body = response.bytes().await.unwrap_or_default();
            // `describe_denial` wohi Fonix Cloud ka faisla hai jo munh par lagta hai:
            // SpeechUnavailable ke `code` aur `message` (Python exception ka code aur str()).
            let denial = describe_denial(status, &body);
            let permanent = PERMANENT_CLOUD.contains(&denial.code.as_str());
            return Err(ClipError::new(denial.code, denial.message, permanent));
        }
        let data: Value = response.json().await.map_err(|_| {
            ClipError::new(
                "cloud_unavailable",
                "Fonix Cloud returned an unreadable transcript.",
                false,
            )
        })?;
        let text = match data.get("text") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        Ok(text.split_whitespace().collect::<Vec<_>>().join(" "))
    }

    async fn close(&self) {
        // reqwest ka pool Client girne par band hota hai; Python ka aclose yahan no-op.
    }
}

/// Google ka file wala model (gemini-3.5-transcribe), user ki apni key par.
///
/// `google.genai` Rust mein nahi, is liye ye seam: jo SDK/HTTP client ye call de sake.
/// `Err` mein Google ki ghalti ka text (jise [`errors`] code banata hai).
#[async_trait]
pub trait GeminiFileClient: Send + Sync {
    async fn generate_content(
        &self,
        model: &str,
        audio: &[u8],
        mime: &str,
        languages: &[String],
        vocabulary: &[String],
    ) -> Result<Vec<String>, String>;
    async fn close(&self);
}

/// User ki apni Gemini key: seedha Google (wohi key jo Live kaan ki hai).
pub struct DirectClipTranscriber {
    client: Arc<dyn GeminiFileClient>,
    model: String,
    languages: Vec<String>,
}

impl DirectClipTranscriber {
    /// Python ka `api_key` seam ke andar hai: [`GeminiFileClient`] khud key rakhta hai.
    pub fn new(
        client: Arc<dyn GeminiFileClient>,
        model: impl Into<String>,
        languages: Vec<String>,
    ) -> Self {
        Self {
            client,
            model: model.into(),
            languages,
        }
    }
}

#[async_trait]
impl ClipTranscriber for DirectClipTranscriber {
    async fn warm(&self) {}

    async fn transcribe(
        &self,
        audio: &[u8],
        mime: &str,
        vocabulary: &[String],
    ) -> Result<String, ClipError> {
        match self
            .client
            .generate_content(&self.model, audio, mime, &self.languages, vocabulary)
            .await
        {
            Ok(parts) => Ok(parts.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")),
            Err(text) => {
                let code = errors::code_for("gemini", &text, false);
                let permanent = errors::is_permanent(&text, false);
                Err(ClipError::new(code, short(&text, 300), permanent))
            }
        }
    }

    async fn close(&self) {
        self.client.close().await;
    }
}

// ── Pipecat ki service ─────────────────────────────────────────────────────

/// `turns.PushToTalkStopStrategy` — baari ka faisla clip ke intezar mein.
#[async_trait]
pub trait ClipTurnListener: Send + Sync {
    fn clip_pending(&self);
    async fn clip_done(&self, heard: bool);
}

/// pipecat `InputAudioRawFrame`.
#[derive(Debug, Clone, PartialEq)]
pub struct InputAudioRawFrame {
    pub audio: Vec<u8>,
    pub sample_rate: u32,
}

/// pipecat `TranscriptionFrame`.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptionFrame {
    pub text: String,
    pub user_id: String,
    pub timestamp: String,
    pub finalized: bool,
}

/// pipecat `Frame` ka itna hi hissa jitna clip kaan dekhta hai.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    InputAudioRaw(InputAudioRawFrame),
    ProposedUserStartedSpeaking,
    ProposedUserStoppedSpeaking,
    Transcription(TranscriptionFrame),
    Other,
}

/// pipecat base STT service ka seam: frames aur ghaltiyan aage bhejna.
#[async_trait]
pub trait ClipOutput: Send + Sync {
    async fn push_frame(&self, frame: Frame) -> bool;
    async fn push_error(&self, error: &str);
}

/// App ko khabar (e.g. `{"type": "stonic-unheard", ...}`).
pub type Notify = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// Push-to-talk: baari ki clip record, chhodne par ek dafa likhwao (upar dekho).
///
/// Andar sab `Arc<Inner>` hai (crate ke doosre modules ki tarah), is liye tasks ke
/// liye `Clone` halka hai aur har method `&self` leta hai.
#[derive(Clone)]
pub struct ClipSttService {
    inner: Arc<Inner>,
}

impl Deref for ClipSttService {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.inner
    }
}

impl std::ops::DerefMut for ClipSttService {
    fn deref_mut(&mut self) -> &mut Inner {
        // shortcut: builder clone ke baad chalta nahi, upgrade to interior mutability.
        Arc::get_mut(&mut self.inner).expect("ClipSttService builder clone se pehle chalta hai")
    }
}

/// `ClipSttService` ka andar (public sirf `Deref` ke liye; fields private hain).
pub struct Inner {
    transcriber: Arc<dyn ClipTranscriber>,
    vocabulary: Vec<String>,
    turn_listener: Option<Arc<dyn ClipTurnListener>>,
    notify: Option<Notify>,
    grace_secs: f64,
    timeout_secs: f64,
    clip: SyncMutex<Option<Arc<SyncMutex<Clip>>>>,
    // Clips ek ke baad ek likhi jati hain — jumle tarteeb se aayein.
    lock: tokio::sync::Mutex<()>,
    jobs: SyncMutex<Vec<TaskId>>,
    last_call: SyncMutex<f64>,
    clips_done: AtomicUsize,
    now: Clock,
    tasks: Arc<dyn TaskManager>,
    output: Arc<dyn ClipOutput>,
    user_id: String,
}

impl ClipSttService {
    /// Python ke `__init__(transcriber=..., vocabulary=..., ...)` ka hissa.
    ///
    /// `tasks` aur `output` pipecat base ke seam hain (neeche traits).
    pub fn new(
        transcriber: Arc<dyn ClipTranscriber>,
        output: Arc<dyn ClipOutput>,
        tasks: Arc<dyn TaskManager>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
            transcriber,
            vocabulary: Vec::new(),
            turn_listener: None,
            notify: None,
            grace_secs: GRACE_SECS,
            timeout_secs: TIMEOUT_SECS,
            clip: SyncMutex::new(None),
            lock: tokio::sync::Mutex::new(()),
            jobs: SyncMutex::new(Vec::new()),
            last_call: SyncMutex::new(0.0),
            clips_done: AtomicUsize::new(0),
            now: Arc::new(monotonic),
            tasks,
            output,
            user_id: String::new(),
            }),
        }
    }

    pub fn with_vocabulary(mut self, vocabulary: Vec<String>) -> Self {
        // 24 sab se zyada, khali lafz nahi (Python: [:24]).
        self.vocabulary = vocabulary
            .into_iter()
            .map(|word| word.to_string())
            .filter(|word| !word.trim().is_empty())
            .take(24)
            .collect();
        self
    }

    pub fn with_turn_listener(mut self, listener: Arc<dyn ClipTurnListener>) -> Self {
        self.turn_listener = Some(listener);
        self
    }

    pub fn with_notify(mut self, notify: Notify) -> Self {
        self.notify = Some(notify);
        self
    }

    pub fn with_grace_secs(mut self, grace_secs: f64) -> Self {
        self.grace_secs = grace_secs;
        self
    }

    pub fn with_timeout_secs(mut self, timeout_secs: f64) -> Self {
        self.timeout_secs = timeout_secs;
        self
    }

    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    pub fn with_user_id(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = user_id.into();
        self
    }

    pub fn clips_done(&self) -> usize {
        self.clips_done.load(Ordering::SeqCst)
    }

    pub fn can_generate_metrics(&self) -> bool {
        false
    }

    // ── Pipecat ke darwaze ──

    pub async fn start(&self, _frame: &Frame) {
        let this = self.clone();
        self.spawn(Box::pin(async move { this.warm().await }), "warm");
    }

    pub async fn stop(&self, _frame: &Frame) {
        self.drop_jobs().await;
        self.transcriber.close().await;
    }

    pub async fn cancel(&self, _frame: &Frame) {
        self.drop_jobs().await;
        self.transcriber.close().await;
    }

    /// Har 20 ms ka tukra yahan nahi aata (neeche `process_audio_frame`): clip poori hone par likhai.
    pub fn run_stt(&self, _audio: &[u8]) -> Vec<Option<Frame>> {
        vec![None]
    }

    pub async fn process_audio_frame(&self, frame: &InputAudioRawFrame) {
        if frame.audio.is_empty() {
            return;
        }
        let clip = self.clip.lock().clone();
        if let Some(clip) = clip {
            let rate = if frame.sample_rate == 0 {
                SAMPLE_RATE
            } else {
                frame.sample_rate
            };
            clip.lock().add(&frame.audio, rate);
        }
    }

    pub async fn process_frame(&self, frame: Frame, direction: FrameDirection) {
        // Baari ke ishare aage (turn ka faisla) jane se PEHLE: "end" par turn wala
        // pehle se jaanta ho ke clip likhi ja rahi hai.
        if direction == FrameDirection::Downstream {
            match frame {
                Frame::ProposedUserStartedSpeaking => self.begin(),
                Frame::ProposedUserStoppedSpeaking => self.end(),
                _ => {}
            }
        }
        // Base STTService.process_frame (frames aage bhejna) ClipOutput ka kaam hai.
    }

    // ── Clip ──

    fn begin(&self) {
        {
            let slot = self.clip.lock();
            if let Some(current) = slot.as_ref() {
                if current.lock().ending.is_none() {
                    return; // baari pehle se chal rahi hai (dohra "start")
                }
            }
        }
        // Pichli clip mohlat mein ho to wo apne task mein jo hai us par likhi jayegi.
        *self.clip.lock() = Some(Arc::new(SyncMutex::new(Clip::new((self.now)()))));
        let now = (self.now)();
        let mut last = self.last_call.lock();
        if now - *last > REWARM_AFTER_SECS {
            // User bol raha hai: gateway tak connection abhi garam — chhodne ke baad TLS ka intezar nahi.
            *last = now;
            drop(last);
            let this = self.clone();
            self.spawn(Box::pin(async move { this.warm().await }), "rewarm");
        }
    }

    fn end(&self) {
        let finished = {
            let slot = self.clip.lock();
            let Some(clip) = slot.as_ref() else {
                return;
            };
            let mut inner = clip.lock();
            if inner.ending.is_some() {
                return;
            }
            inner.ending = Some((self.now)());
            drop(inner);
            clip.clone()
        };
        if let Some(listener) = &self.turn_listener {
            listener.clip_pending();
        }
        let this = self.clone();
        self.spawn(Box::pin(async move { this.finish(finished).await }), "clip");
    }

    async fn finish(&self, clip: Arc<SyncMutex<Clip>>) {
        tokio::time::sleep(Duration::from_secs_f64(self.grace_secs)).await;
        {
            let mut slot = self.clip.lock();
            if slot
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &clip))
            {
                *slot = None;
            }
        }
        let _guard = self.lock.lock().await;
        let text = self.transcribe(&clip).await;
        let heard = !text.is_empty();
        // Pehle turn wale ko "likh di" — phir jumla: jumla pohanchte hi wo
        // jaanta ho ke aur clip baqi nahi (foran baari band, 0.5 s ka intezar nahi).
        if let Some(listener) = &self.turn_listener {
            listener.clip_done(heard).await;
        }
        if !text.is_empty() {
            let _ = self
                .output
                .push_frame(Frame::Transcription(TranscriptionFrame {
                    text,
                    user_id: self.user_id.clone(),
                    timestamp: time_now_iso8601(),
                    finalized: true,
                }))
                .await;
        }
    }

    async fn transcribe(&self, clip: &Arc<SyncMutex<Clip>>) -> String {
        let (seconds, silent, pcm) = {
            let inner = clip.lock();
            (inner.seconds(), inner.silent(), inner.pcm.clone())
        };
        if seconds < MIN_CLIP_SECS || silent {
            log::info!("Clip kaan: {seconds:.1} s — khamoshi, Google ko nahi bheja");
            return String::new();
        }
        let trimmed = match tokio::task::spawn_blocking(move || trim_silence(&pcm, SAMPLE_RATE)).await
        {
            Ok(trimmed) => trimmed,
            Err(error) => {
                log::warn!("Clip kaan: trim nakaam ({error})");
                return String::new();
            }
        };
        let (audio, mime) = encode_clip(&trimmed, SAMPLE_RATE);
        let seconds = trimmed.len() as f64 / 2.0 / SAMPLE_RATE as f64;
        let started = (self.now)();
        for attempt in [1, 2] {
            *self.last_call.lock() = (self.now)();
            let outcome = tokio::time::timeout(
                Duration::from_secs_f64(self.timeout_secs),
                self.transcriber
                    .transcribe(&audio, &mime, &self.vocabulary),
            )
            .await;
            let failure = match outcome {
                Ok(Ok(text)) => {
                    self.clips_done.fetch_add(1, Ordering::SeqCst);
                    log::info!(
                        "Clip kaan: {seconds:.1} s ({:.1} KB {}) -> {} huroof, {} ms",
                        audio.len() as f64 / 1024.0,
                        mime.rsplit('/').next().unwrap_or(""),
                        text.chars().count(),
                        (((self.now)() - started) * 1000.0).round() as i64
                    );
                    return text;
                }
                Ok(Err(error)) => error,
                Err(_) => ClipError::new("network", "transcription timed out", false),
            };
            if failure.permanent {
                log::warn!("Clip kaan: {} — {}", failure.code, failure.detail);
                self.output
                    .push_error(&format!("stonic:{}: {}", failure.code, failure.detail))
                    .await;
                return String::new();
            }
            if attempt == 1 {
                log::warn!(
                    "Clip kaan: {} ({}) — dobara koshish",
                    failure.code,
                    failure.detail
                );
                continue;
            }
            log::warn!(
                "Clip kaan: likhai nahi hui ({}) — baari khali, user ko 'dobara bolo'",
                failure.code
            );
            self.tell(json!({"type": "stonic-unheard", "code": failure.code}))
                .await;
            return String::new();
        }
        String::new()
    }

    async fn tell(&self, data: Value) {
        let notify = self.notify.clone();
        if let Some(notify) = notify {
            notify(data).await;
        }
    }

    async fn warm(&self) {
        *self.last_call.lock() = (self.now)();
        self.transcriber.warm().await;
    }

    fn spawn(&self, future: BoxFuture<'static, ()>, name: &str) {
        let task = self.tasks.create_task(future, name);
        self.jobs.lock().push(task);
    }

    async fn drop_jobs(&self) {
        let jobs: Vec<TaskId> = std::mem::take(&mut *self.jobs.lock());
        for task in jobs {
            self.tasks.cancel_task(task).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_wraps_pcm() {
        let pcm = [1u8, 0, 2, 0, 3, 0];
        let wav = pcm_to_wav(&pcm, 16000);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + pcm.len());
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 6);
        assert_eq!(&wav[44..], &pcm[..]);
        // 16 kHz mono 16-bit -> byte rate 32000.
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 32000);
    }

    #[test]
    fn encode_clip_falls_back_to_wav() {
        let (data, mime) = encode_clip(&[0u8; 8], SAMPLE_RATE);
        assert_eq!(mime, "audio/wav");
        assert_eq!(&data[..4], b"RIFF");
        let (data, mime) = encode_clip_with(&[0u8; 8], SAMPLE_RATE, None);
        assert_eq!(mime, "audio/wav");
        assert_eq!(&data[..4], b"RIFF");
    }

    struct FakeOpus;
    impl OpusEncoder for FakeOpus {
        fn encode_ogg_opus(&self, _pcm: &[u8], _rate: u32) -> Option<Vec<u8>> {
            Some(b"OggS-fake".to_vec())
        }
    }

    #[test]
    fn encode_clip_uses_a_real_ogg_stream_only() {
        let (data, mime) = encode_clip_with(&[0u8; 8], SAMPLE_RATE, Some(&FakeOpus));
        assert_eq!(mime, "audio/ogg");
        assert_eq!(&data[..4], b"OggS");
    }

    #[test]
    fn trim_silence_keeps_the_margin_around_speech() {
        let rate = 16000u32;
        let step = (rate as f64 * TRIM_FRAME_SECS) as usize; // 320 samples
        assert_eq!(step, 320);
        let mut samples: Vec<i16> = Vec::new();
        samples.extend(std::iter::repeat(0i16).take(25 * step)); // 0.5 s khamoshi
        samples.extend(std::iter::repeat(3000i16).take(10 * step)); // 0.2 s bolna
        samples.extend(std::iter::repeat(0i16).take(15 * step)); // 0.3 s khamoshi
        let pcm: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let trimmed = trim_silence(&pcm, rate);
        // margin = 12 frames; loud 25..=34 -> first 13, last 47.
        assert_eq!(trimmed.len(), (47 - 13) * step * 2);
        // Kinare par loud samples mojood hain.
        assert!(trimmed.iter().any(|byte| *byte != 0));
    }

    #[test]
    fn trim_silence_leaves_short_audio_alone() {
        let pcm: Vec<u8> = std::iter::repeat(0i16)
            .take(2 * 320)
            .flat_map(|s| s.to_le_bytes())
            .collect();
        assert_eq!(trim_silence(&pcm, 16000), pcm);
    }

    #[test]
    fn resample_changes_length_proportionally() {
        let pcm: Vec<u8> = (0..800i16).flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(resample(&pcm, SAMPLE_RATE), pcm);
        assert_eq!(resample(&pcm, 8000).len(), 1600 * 2);
        assert!(resample(&[], 8000).is_empty());
    }

    #[test]
    fn clip_measures_and_detects_silence() {
        let mut clip = Clip::new(0.0);
        assert!(clip.silent());
        assert_eq!(clip.seconds(), 0.0);
        clip.add(&[0u8; 3200], SAMPLE_RATE); // 0.1 s
        assert!(clip.silent());
        assert!((clip.seconds() - 0.1).abs() < 1e-9);
        let loud: Vec<u8> = std::iter::repeat(100i16)
            .take(1600)
            .flat_map(|s| s.to_le_bytes())
            .collect();
        clip.add(&loud, SAMPLE_RATE);
        assert!(!clip.silent());
    }
}
