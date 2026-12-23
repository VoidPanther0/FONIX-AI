//! User ki baari kab khatam: Smart Turn + Google ka poora jumla.
//!
//! Pipecat ka Smart Turn awaaz ke lehje se tay karta hai ke user ki baat poori hui ya
//! wo abhi soch raha hai. "Adhoori" kahe to baari tab khatam hoti hai jab 3 s
//! khamoshi guzar jaye (settings.toml `smart_turn_max_wait_secs`).
//!
//! Masla (naapa, 21 Oct 2026): Smart Turn zyada tar English par sikhaya gaya hai.
//! Chhoti Urdu / Hindi baat ("Baat suno.", "Fonix GF") ko wo aksar "adhoori" kehta
//! hai, aur user 3 s khamoshi + dimagh ke ~3 s ka intezar karta hai — lagta hai
//! Fonix atak gaya. User doosra lafz bole to baari foran khatam (sab ek saath).
//! Asal log: "Fonix GF" ka jawab 7.7 s mein, jis mein ~3.3 s sirf ye intezar.
//!
//! Hal: ek doosri raaye — Google ki likhai. Google jumla poora sun kar hi us ke
//! aakhir mein full stop / sawal ka nishan lagata hai ("Baat suno.", "Acha, ek
//! kaam karo."); adhoori baat par nahi ("So I was thinking that", "اور", "لیکن").
//! Ek-lafzi jawab ("ہاں", "نہیں") par wo aksar nishan nahi lagata — wo alag pehchane
//! jate hain. To:
//!
//!   Smart Turn "poori"                    -> baari foran khatam (pehle jaisa)
//!   Smart Turn "adhoori", Google ka jumla
//!   nishan par khatam ("." "?" "!" "۔"),
//!   ya ek-lafzi jawab                     -> `finished_wait_secs` (1.2 s) khamoshi kaafi
//!   Smart Turn "adhoori", baqi sab        -> 3 s khamoshi (pehle jaisa)
//!
//! Naap (21 Oct 2026, Google TTS ki Hindustani awaaz, asli Google + Fonix Cloud):
//! 14 chhote jumlon mein 5 par Smart Turn ne ghalat "adhoori" kaha (3.2 s intezar).
//!
//! Is dauran user phir bole (VAD) ya Google naye lafz likhe to intezar wahin khatam
//! — baari jaari rehti hai. "..." / "…" baat ka latakna hai, poora jumla nahi.
//!
//! Har baari ke khatam hone par ek line log mein: khamoshi se kitni der baad, kis
//! wajah se (Smart Turn / Google ka jumla / 3 s khamoshi / 5 s watchdog) aur kitne
//! huroof — user ke lafz kabhi nahi. Agli dafa "atak gaya" ho to log batata hai kahan.
//!
//! Port of `turns.py`. Pipecat (`TurnAnalyzerUserTurnStopStrategy`,
//! `ExternalUserTurnStopStrategy`, frames) yahan chhote local types hain; Smart
//! Turn ka asal faisla bahar se `turn_complete` set hota hai.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex as SyncMutex;
use regex::Regex;
use tokio::sync::Mutex;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

pub fn monotonic() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

// Jumle ka aakhri nishan (English, Urdu, Hindi, aur full-width), peeche band hone wale quote / bracket chal sakte hain.
const CLOSERS: &str = "'\")]»”’";
static FINISHED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"[.!?؟۔।！？。][{}]*\s*$",
        regex::escape(CLOSERS)
    ))
    .expect("finished regex")
});
static TRAILING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?:\.\.\.|…)[{}]*\s*$", regex::escape(CLOSERS)))
        .expect("trailing regex")
});
// Ek-lafzi jawab jo apne aap mein poora hai. Google Urdu likhai mein in par aksar
// nishan nahi lagata ("ہاں", "نہیں") aur Smart Turn inhein adhoora samajhta hai
// (naapa: "ہاں" par 3.2 s). "aur" / "lekin" jaise jorne wale lafz yahan NAHI.
const ANSWER_SRC: &str = r"(?:ha+n|ji|jee|nahi+n?|nai|theek(?:\s+hai)?|thik(?:\s+hai)?|achh?a+|ok(?:ay)?|yes|yeah|yep|no|nope|bilkul|shukriya|thanks|thank\s+you|हाँ|हां|जी|नहीं|ठीक(?:\s+है)?|अच्छा|बिल्कुल|शुक्रिया|ہاں|ہا|جی|نہیں|ٹھیک(?:\s+ہے)?|اچھا|بالکل|شکریہ)";
static ANSWER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("(?i)^(?:{ANSWER_SRC})$")).expect("answer regex")
});

// Khali baari ka nishan (pipeline.py `build_user_params`): VAD ne awaaz suni (khansi,
// kursi, "hmm") magar Google ne koi lafz nahi likha, aur is baari ne Fonix ko beech
// mein kaata (soch raha tha / bol raha tha). Pipecat aisi baari par context mein ek
// "developer" paigham daal kar dimagh chalata hai (EmptyUserTurnConfig); agent wala
// dimagh (agent_service.py) sirf user ke paigham parhta tha, is liye ye hifazat
// chup chaap bekaar thi. Ab agent ye nishan pehchanta hai — model tak nahi jata.
pub const EMPTY_TURN_CUE: &str = "[stonic:empty-turn]";

// Baari band hone ki wajah (log ke liye).
pub const WHY_SMART: &str = "Smart Turn ne poori kahi";
pub const WHY_GOOGLE: &str = "Smart Turn ne adhoori kahi, Google ka jumla poora";
pub const WHY_SILENCE: &str = "Smart Turn ne adhoori kahi, khamoshi ki hadd guzri";
pub const WHY_TEXT_ONLY: &str = "VAD ne bolna nahi pakra, sirf likhai";
pub const WHY_OUTSIDE: &str = "5 s watchdog / bahar se";

/// Google ne jumla poora likha? Aakhir mein full stop / sawal / hairat ka nishan ("..." nahi),
/// ya poori baat ek-lafzi jawab ("haan", "ہاں") — comma ke saath nahi ("Haan," = aage kuch hai).
pub fn sounds_finished(text: &str) -> bool {
    let clean = text.trim();
    if clean.is_empty() || TRAILING.is_match(clean) {
        return false;
    }
    FINISHED.is_match(clean) || ANSWER.is_match(clean)
}

// ── pipecat ke chhote roop ────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct InterimTranscriptionFrame {
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VADUserStoppedSpeakingFrame {
    pub stop_secs: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    InterimTranscription(InterimTranscriptionFrame),
    VadUserStoppedSpeaking(VADUserStoppedSpeakingFrame),
    Transcription(String),
    Other,
}

/// pipecat ke `ProcessFrameResult` ka placeholder: is port mein koi branch is par
/// nahi chalti, bas wohi natija aage diya jata hai.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessFrameResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaskId(pub u64);

#[async_trait]
pub trait TaskManager: Send + Sync {
    fn create_task(&self, future: BoxFuture<'static, ()>, name: &str) -> TaskId;
    async fn cancel_task(&self, task: TaskId);
}

#[derive(Default)]
pub struct TokioTaskManager {
    next: AtomicU64,
    tasks: SyncMutex<HashMap<u64, tokio::task::JoinHandle<()>>>,
}

impl TokioTaskManager {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl TaskManager for TokioTaskManager {
    fn create_task(&self, future: BoxFuture<'static, ()>, _name: &str) -> TaskId {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let handle = tokio::spawn(future);
        self.tasks.lock().insert(id, handle);
        TaskId(id)
    }

    async fn cancel_task(&self, task: TaskId) {
        let handle = self.tasks.lock().remove(&task.0);
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Complete,
    Incomplete,
}

/// pipecat base strategy ka wo hissa jo yahan port hota hai.
#[derive(Debug, Clone)]
struct TurnState {
    // pipecat base
    turn_complete: bool,
    vad_stopped: bool,
    vad_user_speaking: bool,
    transcript_finalized: bool,
    text: String,
    // turns.py
    verdict: Option<Verdict>,
    silent_since: f64,
    why: String,
    finish_task: Option<TaskId>,
    generation: u64,
    chars: usize,
}

impl Default for TurnState {
    fn default() -> Self {
        Self {
            turn_complete: false,
            vad_stopped: false,
            vad_user_speaking: false,
            transcript_finalized: false,
            text: String::new(),
            verdict: None,
            silent_since: 0.0,
            why: String::new(),
            finish_task: None,
            generation: 0,
            chars: 0,
        }
    }
}

fn is_finish_ready(state: &TurnState, finished_wait_secs: f64) -> bool {
    finished_wait_secs > 0.0
        && !state.turn_complete
        && state.verdict == Some(Verdict::Incomplete)
        && state.vad_stopped
        && !state.vad_user_speaking
        && state.transcript_finalized
        && sounds_finished(&state.text)
}

fn infer_why(state: &TurnState) -> &'static str {
    if state.verdict == Some(Verdict::Incomplete) {
        WHY_SILENCE // baad mein khamoshi ki hadd ne "poori" kiya
    } else if state.vad_stopped {
        WHY_SMART // VAD ke chup par hi Smart Turn ne "poori" kaha
    } else {
        WHY_TEXT_ONLY
    }
}

/// Pipecat ka Smart Turn wala faisla, magar Google ka poora jumla bhi ginti mein.
#[derive(Clone)]
pub struct StonicTurnStopStrategy {
    finished_wait_secs: f64,
    now: Clock,
    task_manager: Arc<dyn TaskManager>,
    state: Arc<Mutex<TurnState>>,
}

impl StonicTurnStopStrategy {
    pub fn new(task_manager: Arc<dyn TaskManager>, finished_wait_secs: f64, now: Clock) -> Self {
        Self {
            finished_wait_secs,
            now,
            task_manager,
            state: Arc::new(Mutex::new(TurnState::default())),
        }
    }

    pub fn with_defaults(task_manager: Arc<dyn TaskManager>) -> Self {
        Self::new(task_manager, 1.2, Arc::new(monotonic))
    }

    // ── Pipecat ke darwaze ───────────────────────────────────────────────────

    pub async fn process_frame(&self, frame: Frame) -> ProcessFrameResult {
        match &frame {
            Frame::VadUserStoppedSpeaking(vad) => {
                self.handle_vad_user_stopped_speaking(vad).await
            }
            Frame::Transcription(text) => self.handle_transcription(text).await,
            _ => {}
        }
        if matches!(frame, Frame::InterimTranscription(_)) {
            // Google naye lafz likh raha hai: user abhi bol raha hai.
            self.cancel_finish().await;
        }
        ProcessFrameResult
    }

    pub async fn handle_vad_user_stopped_speaking(&self, frame: &VADUserStoppedSpeakingFrame) {
        let mut state = self.state.lock().await;
        state.silent_since = (self.now)() - frame.stop_secs;
        // pipecat base: VAD ne chup kaha; Smart Turn ka faisla bahar se aata hai.
        state.vad_stopped = true;
        if state.vad_stopped {
            state.verdict = Some(if state.turn_complete {
                Verdict::Complete
            } else {
                Verdict::Incomplete
            });
        }
        drop(state);
        self.maybe_finish_early().await;
    }

    pub async fn handle_transcription(&self, text: &str) {
        {
            let mut state = self.state.lock().await;
            // Ginti pehle: upar wala isi jumle par baari khatam kar sakta hai (aur log likhta hai).
            state.chars += text.trim().chars().count();
            state.text.push_str(text);
            state.transcript_finalized = true;
        }
        self.maybe_finish_early().await;
    }

    pub async fn discard_pending_end_of_turn(&self) {
        // User phir bola (ya baari ki hadd): pichla andaza bekaar.
        self.cancel_finish().await;
        let mut state = self.state.lock().await;
        state.verdict = None;
        state.why.clear();
    }

    pub async fn handle_user_turn_started(&self) {
        let mut state = self.state.lock().await;
        state.chars = 0;
        state.silent_since = 0.0;
        state.turn_complete = false;
        state.vad_stopped = false;
        state.transcript_finalized = false;
        state.text.clear();
        state.verdict = None;
        state.vad_user_speaking = true;
    }

    pub async fn handle_user_turn_stopped(&self) {
        self.log_end().await;
        let mut state = self.state.lock().await;
        state.chars = 0;
        state.silent_since = 0.0;
        state.vad_user_speaking = false;
    }

    /// `true` = baari band karne ka ishara (pipecat base ka `_trigger_user_turn_stopped`).
    pub async fn trigger_user_turn_stopped(&self) -> bool {
        {
            let mut state = self.state.lock().await;
            if state.why.is_empty() {
                let inferred = infer_why(&state).to_string();
                state.why = inferred;
            }
        }
        true
    }

    pub async fn cleanup(&self) {
        self.cancel_finish().await;
    }

    /// Smart Turn ka faisla (pipecat base ise audio se bharta hai).
    pub async fn set_turn_complete(&self, complete: bool) {
        self.state.lock().await.turn_complete = complete;
    }

    // ── Google ka poora jumla ────────────────────────────────────────────────

    /// Smart Turn "adhoori", magar user chup hai aur Google ka aakhri jumla poora.
    fn finish_ready(&self, state: &TurnState) -> bool {
        is_finish_ready(state, self.finished_wait_secs)
    }

    pub async fn maybe_finish_early(&self) {
        let (delay, generation) = {
            let mut state = self.state.lock().await;
            if state.finish_task.is_some() || !self.finish_ready(&state) {
                return;
            }
            // Khamoshi ki ginti wahin se jahan user chup hua (Google ka likha ~0.5 s baad aata hai).
            let delay = (state.silent_since + self.finished_wait_secs - (self.now)()).max(0.0);
            state.generation += 1;
            (delay, state.generation)
        };
        let state = self.state.clone();
        let strategy = self.clone();
        let finished_wait_secs = self.finished_wait_secs;
        let future: BoxFuture<'static, ()> = Box::pin(async move {
            tokio::time::sleep(Duration::from_secs_f64(delay)).await;
            {
                let mut state = state.lock().await;
                // Baari khatam karte hi `_discard_pending_end_of_turn` chalta hai: wo is
                // task ko khud na kaate (Pipecat ka `_timeout_handler` bhi yehi karta hai).
                if state.generation == generation {
                    state.generation += 1;
                    state.finish_task = None;
                }
                if !is_finish_ready(&state, finished_wait_secs) {
                    return;
                }
                state.why = WHY_GOOGLE.to_string();
                state.turn_complete = true;
            }
            let _ = strategy.maybe_trigger_user_turn_stopped().await;
        });
        let task = self.task_manager.create_task(future, "finish_early");
        let mut state = self.state.lock().await;
        // Task itni jaldi khatam ho gaya ke generation badal chuki: purana handle na rakho.
        if state.generation == generation {
            state.finish_task = Some(task);
        }
    }

    pub async fn cancel_finish(&self) {
        let task = {
            let mut state = self.state.lock().await;
            state.generation += 1;
            state.finish_task.take()
        };
        if let Some(task) = task {
            self.task_manager.cancel_task(task).await;
        }
    }

    /// pipecat base ka `_maybe_trigger_user_turn_stopped`: baari poori aur user chup ho to.
    pub async fn maybe_trigger_user_turn_stopped(&self) -> bool {
        let (complete, speaking) = {
            let state = self.state.lock().await;
            (state.turn_complete, state.vad_user_speaking)
        };
        if !complete || speaking {
            return false;
        }
        self.trigger_user_turn_stopped().await
    }

    // ── Log ──────────────────────────────────────────────────────────────────

    async fn log_end(&self) {
        let mut state = self.state.lock().await;
        let why = if state.why.is_empty() {
            WHY_OUTSIDE.to_string()
        } else {
            state.why.clone()
        };
        let after = if state.silent_since != 0.0 {
            format!(
                "khamoshi se {} ms baad",
                (((self.now)() - state.silent_since) * 1000.0).round() as i64
            )
        } else {
            "VAD ne khamoshi nahi pakri".to_string()
        };
        log::info!("Baari khatam: {after} — {why} ({} huroof)", state.chars);
        state.why.clear();
    }
}

// ── Push-to-talk: baari app ke ishare par ────────────────────────────────────
//
// "How Fonix listens" = Push-to-talk (app ki Settings): user shortcut daba ke
// bolta hai, chhodta hai to baari khatam. Engine VAD / Smart Turn se andaza nahi
// lagata — app `/beta/turn` par "start" / "end" bhejti hai, pipeline us ko
// Pipecat ke sarkari `ProposedUserStarted/StoppedSpeakingFrame` mein badalti hai
// (pipeline.manual_turn) aur ye strategy faisla karti hai.
//
// Pipecat ki `ExternalUserTurnStopStrategy` "end" ke baad Google ka pakka jumla
// aane tak rukti hai (sahi — chhoda aur jumla abhi likha ja raha hai). Do kami:
//   1. User ne daba kar kuch kaha hi nahi (ghalti se daba, ya khamosh raha): jumla
//      kabhi nahi aata aur baari HAMESHA khuli rehti — Fonix ki agli baat ruki.
//      Yahan: "end" ke `EMPTY_GRACE_SECS` baad bhi kuch na likha ho to baari band.
//   2. Google ne kacha jumla likha magar pakka nahi kiya (atki line): Pipecat kacche
//      par intezar karta rehta. Yahan: `STUCK_INTERIM_SECS` baad jo likha hai wohi.
// Pipecat 1.12 par jama (requirements.txt); upgrade par ye class dobara milao.

pub const EMPTY_GRACE_SECS: f64 = 1.5;
pub const STUCK_INTERIM_SECS: f64 = 2.5;
// Clip kaan (clip_ears.py): "likh di, lafz mile" ke baad jumla itni der mein pohanchna chahiye.
pub const CLIP_TEXT_WAIT_SECS: f64 = 2.0;
// Clip ki likhai ka zyada se zyada intezar (clip_ears ki apni hadd: 2 x 15 s; ye sirf hifazat).
pub const CLIP_PENDING_MAX_SECS: f64 = 35.0;

/// Pipecat ki `ExternalUserTurnStopStrategy` ka wo hissa jo yahan port hota hai.
#[derive(Debug, Clone, Default)]
pub struct ExternalUserTurnState {
    pub text: String,
    pub user_speaking: bool,
    pub seen_interim_results: bool,
}

impl ExternalUserTurnState {
    pub fn set_seen_interim_results(&mut self, seen: bool) {
        self.seen_interim_results = seen;
    }
}

/// Pipecat ki External stop strategy + khali / atki baari ki hifazat (upar dekho).
///
/// Clip kaan (push-to-talk ka file wala model, clip_ears.py) ke saath: chhodne par
/// likhai foran nahi aati (poori clip pehle jati hai) — clip_ears "likhi ja rahi
/// hai" (`clip_pending`) aur "likh di" (`clip_done`) seedha batata hai. Intezar mein
/// "khali baari" nahi; khali clip par foran band; jumla aate hi foran band (Pipecat
/// ke 0.5 s "aur jumle?" ke intezar ke baghair — clip ka ek hi pakka jumla hota hai).
pub struct PushToTalkStopStrategy {
    now: Clock,
    released_at: f64,
    // Clip kaan: kitni clips likhi ja rahi hain, aur aakhri "lafz mile" kab aaya.
    clips_pending: i64,
    clip_pending_since: f64,
    clip_heard_at: f64,
    pub clip_mode: bool,
    pub state: ExternalUserTurnState,
}

impl PushToTalkStopStrategy {
    pub fn new(now: Clock) -> Self {
        Self {
            now,
            released_at: 0.0,
            clips_pending: 0,
            clip_pending_since: 0.0,
            clip_heard_at: 0.0,
            clip_mode: false,
            state: ExternalUserTurnState::default(),
        }
    }

    pub fn with_default_clock() -> Self {
        Self::new(Arc::new(monotonic))
    }

    // ── Clip kaan (clip_ears.ClipSTTService) ─────────────────────────────────

    /// Chhodte hi: clip likhi ja rahi hai — "khali baari" mat samjho.
    pub fn clip_pending(&mut self) {
        self.clip_mode = true;
        self.clips_pending += 1;
        self.clip_pending_since = (self.now)();
    }

    /// Clip likh di gayi. `heard` = lafz mile (jumla raaste mein hai).
    /// `true` = baari band karne ka ishara.
    pub async fn clip_done(&mut self, heard: bool) -> bool {
        self.clips_pending = (self.clips_pending - 1).max(0);
        if heard {
            self.clip_heard_at = (self.now)();
            return false;
        }
        if self.clips_pending != 0 || self.state.user_speaking || self.released_at == 0.0 {
            return false;
        }
        if self.state.text.is_empty() {
            self.finish("khali baari")
        } else {
            self.finish("jumla")
        }
    }

    fn waiting_for_clip(&self) -> bool {
        let now = (self.now)();
        if self.clips_pending != 0 && now - self.clip_pending_since < CLIP_PENDING_MAX_SECS {
            return true;
        }
        self.clip_heard_at != 0.0
            && self.state.text.is_empty()
            && now - self.clip_heard_at < CLIP_TEXT_WAIT_SECS
    }

    pub async fn handle_transcription(&mut self, text: &str) -> bool {
        self.state.text.push_str(text);
        // Clip ka jumla poora hota hai: chhod chuka ho aur koi aur clip baqi na ho to foran.
        if self.clip_mode
            && self.released_at != 0.0
            && !self.state.user_speaking
            && self.clips_pending == 0
            && !self.state.text.is_empty()
        {
            return self.finish("jumla");
        }
        false
    }

    // ── Baari ──────────────────────────────────────────────────────────────

    pub async fn handle_user_turn_started(&mut self) {
        self.released_at = 0.0;
        self.clip_heard_at = 0.0;
        self.state.user_speaking = true;
    }

    pub async fn handle_user_turn_stopped(&mut self) {
        self.released_at = 0.0;
        self.clip_heard_at = 0.0;
        self.state.user_speaking = false;
    }

    pub async fn handle_user_started_speaking(&mut self, _announced_elsewhere: bool) {
        self.released_at = 0.0;
        self.state.user_speaking = true;
    }

    pub async fn handle_user_stopped_speaking(&mut self, _announced_elsewhere: bool) {
        self.released_at = (self.now)();
        self.state.user_speaking = false;
    }

    /// `true` = baari band karne ka ishara.
    pub async fn maybe_trigger_user_turn_stopped(&mut self) -> bool {
        if self.state.user_speaking {
            return false;
        }
        if self.waiting_for_clip() {
            return false;
        }
        let waited = if self.released_at != 0.0 {
            (self.now)() - self.released_at
        } else {
            0.0
        };
        if !self.state.text.is_empty()
            && (!self.state.seen_interim_results || waited >= STUCK_INTERIM_SECS)
        {
            return self.finish(if self.state.seen_interim_results {
                "atka kacha jumla"
            } else {
                "jumla"
            });
        }
        if self.released_at != 0.0 && self.state.text.is_empty() && waited >= EMPTY_GRACE_SECS {
            return self.finish("khali baari");
        }
        false
    }

    pub async fn finish(&mut self, why: &str) -> bool {
        log::info!(
            "Push-to-talk: baari khatam ({why}, {} huroof)",
            self.state.text.chars().count()
        );
        self.released_at = 0.0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock(start: f64) -> (Clock, Arc<SyncMutex<f64>>) {
        let time = Arc::new(SyncMutex::new(start));
        let handle = time.clone();
        let now: Clock = Arc::new(move || *handle.lock());
        (now, time)
    }

    #[test]
    fn finished_on_sentence_punctuation() {
        assert!(sounds_finished("Baat suno."));
        assert!(sounds_finished("Acha, ek kaam karo."));
        assert!(sounds_finished("کیا؟"));
        assert!(sounds_finished("Theek hai!"));
        assert!(sounds_finished("ہاں۔"));
    }

    #[test]
    fn unfinished_on_open_sentence() {
        assert!(!sounds_finished("So I was thinking that"));
        assert!(!sounds_finished("اور"));
        assert!(!sounds_finished("لیکن"));
        assert!(!sounds_finished(""));
        assert!(!sounds_finished("   "));
    }

    #[test]
    fn trailing_dots_are_not_finished() {
        assert!(!sounds_finished("..."));
        assert!(!sounds_finished("…"));
        assert!(!sounds_finished("waqt..."));
        assert!(!sounds_finished("waqt…"));
    }

    #[test]
    fn one_word_answers_finish() {
        for answer in ["haan", "ہاں", "نہیں", "ji", "theek hai", "thank you", "okay"] {
            assert!(sounds_finished(answer), "{answer}");
        }
        assert!(!sounds_finished("Haan,"));
        assert!(!sounds_finished("aur"));
    }

    #[test]
    fn finish_ready_needs_incomplete_and_finished_text() {
        let mut state = TurnState {
            verdict: Some(Verdict::Incomplete),
            vad_stopped: true,
            transcript_finalized: true,
            text: "Baat suno.".to_string(),
            ..Default::default()
        };
        assert!(is_finish_ready(&state, 1.2));
        assert!(!is_finish_ready(&state, 0.0));
        state.verdict = Some(Verdict::Complete);
        assert!(!is_finish_ready(&state, 1.2));
        state.verdict = Some(Verdict::Incomplete);
        state.text = "...".to_string();
        assert!(!is_finish_ready(&state, 1.2));
    }

    #[test]
    fn infer_why_matches_python_order() {
        let state = TurnState {
            verdict: Some(Verdict::Incomplete),
            vad_stopped: true,
            ..Default::default()
        };
        assert_eq!(infer_why(&state), WHY_SILENCE);
        let state = TurnState {
            vad_stopped: true,
            ..Default::default()
        };
        assert_eq!(infer_why(&state), WHY_SMART);
        assert_eq!(infer_why(&TurnState::default()), WHY_TEXT_ONLY);
    }

    #[tokio::test]
    async fn push_to_talk_empty_turn_closes_after_grace() {
        let (now, time) = clock(100.0);
        let mut strategy = PushToTalkStopStrategy::new(now);
        strategy.handle_user_stopped_speaking(false).await;
        *time.lock() = 101.0;
        assert!(!strategy.maybe_trigger_user_turn_stopped().await);
        *time.lock() = 101.5;
        assert!(strategy.maybe_trigger_user_turn_stopped().await);
    }

    #[tokio::test]
    async fn push_to_talk_waits_for_pending_clip() {
        let (now, time) = clock(100.0);
        let mut strategy = PushToTalkStopStrategy::new(now);
        strategy.handle_user_stopped_speaking(false).await;
        strategy.clip_pending();
        *time.lock() = 110.0;
        assert!(!strategy.maybe_trigger_user_turn_stopped().await);
    }

    #[tokio::test]
    async fn push_to_talk_stuck_interim_closes_at_limit() {
        let (now, time) = clock(100.0);
        let mut strategy = PushToTalkStopStrategy::new(now);
        strategy.handle_user_stopped_speaking(false).await;
        strategy.state.text = "kacha jumla".to_string();
        strategy.state.set_seen_interim_results(true);
        *time.lock() = 102.0;
        assert!(!strategy.maybe_trigger_user_turn_stopped().await);
        *time.lock() = 102.5;
        assert!(strategy.maybe_trigger_user_turn_stopped().await);
    }

    #[tokio::test]
    async fn push_to_talk_clip_done_closes_empty_turn() {
        let (now, _time) = clock(100.0);
        let mut strategy = PushToTalkStopStrategy::new(now);
        strategy.handle_user_stopped_speaking(false).await;
        strategy.clip_pending();
        assert!(strategy.clip_done(false).await);
    }
}
