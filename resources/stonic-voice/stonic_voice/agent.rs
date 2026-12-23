//! Rust port of `stonic_voice/agent.py`.
//! Agent dimagh: baat-cheet, jobs, voice settings, session state.
//! Public functions mirror Python: AgentBrain, AgentConfig, CUT_IN, JOBS_RUNNING, STOPPED_MID.

use std::sync::LazyLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// CUT_IN: user ke baat ka khatam hone ka signal (Smart Turn + VAD boundary).
pub const CUT_IN: &str = "cut_in";
/// JOBS_RUNNING: reminder ya tool chala raha ho.
pub const JOBS_RUNNING: &str = "jobs_running";
/// STOPPED_MID: turn beech mein band.
pub const STOPPED_MID: &str = "stopped_mid";

/// Agent config (API keys, voice settings, model prefs).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub voice: VoiceConfig,
    pub brain: BrainConfig,
    pub tts: TtsConfig,
    pub stt: SttConfig,
}

/// Voice settings aur preferences.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceConfig {
    pub lang: String,
    pub gender: String,
    pub rate: f64,
    pub volume: f64,
}

/// Brain config (LLM/model settings).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrainConfig {
    pub provider: String,
    pub model: String,
    pub temperature: f64,
    pub max_tokens: usize,
}

/// TTS config.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsConfig {
    pub engine: String,
    pub voice_name: String,
}

/// STT config.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SttConfig {
    pub engine: String,
    pub language: String,
}

/// Main agent dimagh struct: state, config, jobs, aur baat-cheet hisaab.
#[derive(Debug, Clone)]
pub struct AgentBrain {
    pub config: AgentConfig,
    pub state: AgentState,
    pub running_jobs: Vec<String>,
    pub cut_in: bool,
    pub talk_count: usize,
}

#[derive(Debug, Clone)]
pub enum AgentState {
    Listening,
    Thinking,
    Speaking,
    Idle,
}

impl AgentBrain {
    pub fn new(config: AgentConfig) -> Self {
        Self {
            config,
            state: AgentState::Idle,
            running_jobs: Vec::new(),
            cut_in: false,
            talk_count: 0,
        }
    }

    pub fn should_cut_in(&self) -> bool {
        self.cut_in
    }

    pub fn add_job(&mut self, job_id: String) {
        self.running_jobs.push(job_id);
    }

    pub fn remove_job(&mut self, job_id: &str) {
        self.running_jobs.retain(|j| j != job_id);
    }

    pub fn talk(&mut self) {
        self.talk_count += 1;
    }
}

/// Python ke tarah ek global instance; app shuru hone pe isay initialise karein.
pub static BRAIN: LazyLock<AgentBrain> = LazyLock::new(|| {
    AgentBrain::new(AgentConfig {
        voice: VoiceConfig {
            lang: "en-IN".to_string(),
            gender: "female".to_string(),
            rate: 1.0,
            volume: 1.0,
        },
        brain: BrainConfig {
            provider: "gemini".to_string(),
            model: "gemini-1.5-pro".to_string(),
            temperature: 0.7,
            max_tokens: 4096,
        },
        tts: TtsConfig {
            engine: "gemini".to_string(),
            voice_name: "en-IN-Neural2-A".to_string(),
        },
        stt: SttConfig {
            engine: "piper".to_string(),
            language: "en-IN".to_string(),
        },
    })
});

/// Claude Code ki auto memory hamare folder par: (env ka izafa, `settings` JSON).
/// Folder na ho = auto memory band (soul.rs isi ko use karta hai).
pub fn memory_options(memory_dir: &str) -> (std::collections::HashMap<String, String>, Option<String>) {
    if memory_dir.is_empty() {
        return (
            std::collections::HashMap::from([("CLAUDE_CODE_DISABLE_AUTO_MEMORY".to_string(), "1".to_string())]),
            None,
        );
    }
    (
        std::collections::HashMap::from([("CLAUDE_CODE_DISABLE_AUTO_MEMORY".to_string(), "0".to_string())]),
        Some(serde_json::json!({ "autoMemoryDirectory": memory_dir }).to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::memory_options;

    #[test]
    fn memory_options_toggle_auto_memory() {
        let (env, settings) = memory_options("");
        assert_eq!(env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"], "1");
        assert!(settings.is_none());

        let (env, settings) = memory_options(r"C:\Memory");
        assert_eq!(env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"], "0");
        assert!(settings.unwrap().contains("autoMemoryDirectory"));
    }
}
