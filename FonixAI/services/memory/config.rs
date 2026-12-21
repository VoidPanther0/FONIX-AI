// Port of FONIX-GEN1/Fonix/services/memory/config.js.
//
// Every number of the memory design in one place: write limits, context
// budgets, search weights, agent / digest / intention / job / backup timings
// and the vocabularies (memory types, channels, speakers, turn flags).
// Nothing is left out; the schema version lives in schema.rs, as in the JS.

pub const MIN: i64 = 60 * 1000;
pub const HOUR: i64 = 60 * MIN;
pub const DAY: i64 = 24 * HOUR;

// ── Files ────────────────────────────────────────────────────────────────────
pub mod files {
    /// Folder inside userData; app updates never touch it.
    pub const DIR_NAME: &str = "memory";
    pub const DB_NAME: &str = "memory.db";
    pub const BACKUP_DIR_NAME: &str = "backups";
}

// ── Write limits ────────────────────────────────────────────────────────────
pub mod limits {
    pub const TURN_MAX_CHARS: usize = 8000;
    pub const MEMORY_MAX_CHARS: usize = 2000;
    pub const REMEMBER_PER_SESSION: usize = 30;
    pub const FOLLOW_UPS_PER_SESSION: usize = 8;
    pub const DIGEST_MEMORIES_PER_SESSION: usize = 8;
    pub const DIGEST_INTENTIONS_PER_SESSION: usize = 5;
    pub const PINNED_MAX: usize = 20;
    pub const PINNED_MAX_CHARS: usize = 1400;
    pub const TRIGGER_WORDS_PER_MEMORY: usize = 8;
}

// ── Context budgets (characters; ~4 chars = 1 token) ────────────────────────
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub profile: usize,
    pub intentions: usize,
    pub last_time: usize,
}

pub mod budgets {
    use super::Budget;

    pub const VOICE: Budget = Budget { profile: 700, intentions: 300, last_time: 400 };
    pub const HERMES: Budget = Budget { profile: 2000, intentions: 800, last_time: 900 };
    pub const AWARENESS: Budget = Budget { profile: 400, intentions: 300, last_time: 200 };

    pub mod recall_chars {
        pub const VOICE: usize = 900;
        pub const HERMES: usize = 2400;
        pub const AWARENESS: usize = 500;
    }

    pub fn for_mind(mind: &str) -> Option<Budget> {
        match mind {
            "voice" => Some(VOICE),
            "hermes" => Some(HERMES),
            "awareness" => Some(AWARENESS),
            _ => None,
        }
    }

    pub fn recall_chars_for_mind(mind: &str) -> usize {
        match mind {
            "hermes" => recall_chars::HERMES,
            "awareness" => recall_chars::AWARENESS,
            _ => recall_chars::VOICE,
        }
    }
}

// ── Search ──────────────────────────────────────────────────────────────────
pub mod search {
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Weights {
        pub mem_uni: f64,
        pub mem_tri: f64,
        pub mem_skel: f64,
        pub mem_entity: f64,
        pub mem_trigger: f64,
        pub turn_uni: f64,
        pub turn_tri: f64,
        pub turn_skel: f64,
        pub episode_uni: f64,
        pub episode_skel: f64,
    }

    pub const PER_CHANNEL: usize = 30;
    pub const RRF_K: f64 = 60.0;
    pub const WEIGHTS: Weights = Weights {
        mem_uni: 1.0,
        mem_tri: 0.8,
        mem_skel: 0.45,
        mem_entity: 1.1,
        mem_trigger: 2.0,
        turn_uni: 0.8,
        turn_tri: 0.6,
        turn_skel: 0.35,
        episode_uni: 0.7,
        episode_skel: 0.3,
    };
    pub const ACTIVATION_WEIGHT: f64 = 0.25;
    pub const SALIENCE_WEIGHT: f64 = 0.25;
    pub const ACTIVATION_DECAY: f64 = 0.5;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct SalienceWeights {
        pub explicit: f64,
        pub future: f64,
        pub emotion: f64,
        pub surprise: f64,
        pub useful: f64,
    }

    pub const SALIENCE: SalienceWeights = SalienceWeights {
        explicit: 0.30,
        future: 0.25,
        emotion: 0.20,
        surprise: 0.15,
        useful: 0.10,
    };

    pub const FOUND_COVERAGE: f64 = 0.6;
    pub const WEAK_COVERAGE: f64 = 0.34;
    pub const ABSENT_WEIGHT: f64 = 0.3;
    pub const RARE_SHARE: f64 = 0.02;
    pub const IDF_MIN_DOCS: usize = 40;
    pub const USER_TURN_BOOST: f64 = 1.15;
    pub const COVERAGE_FLOOR: f64 = 0.6;
    pub const PROACTIVE_COVERAGE: f64 = 0.75;
    pub const DEFAULT_K: usize = 6;
    pub const TURN_WINDOW: i64 = 1;
}

// ── Recall Agent ────────────────────────────────────────────────────────────
pub mod agent {
    pub const RECENT_MESSAGES: usize = 15;
    pub const RECENT_MESSAGE_MAX_CHARS: usize = 600;
    pub const QUESTION_MAX_CHARS: usize = 1200;
    pub const KEYWORDS_MAX_CHARS: usize = 200;
    pub const FACTS_MAX_CHARS: usize = 120000;
    pub const EPISODES_MAX_CHARS: usize = 24000;
    pub const TURNS_MAX_CHARS: usize = 40000;
    pub const TURN_MAX_CHARS: usize = 500;
    pub const FOLLOW_UPS_MAX: usize = 40;
    pub const OLDER_HITS: usize = 6;
    pub const ANSWER_MAX_CHARS: usize = 1100;
    pub const MAX_OUTPUT_TOKENS: usize = 500;
    pub const TIMEOUT_MS: i64 = 8000;
    pub const ASKS_PER_SESSION: usize = 40;
    pub const PENDING_TTL_MS: i64 = 5 * super::MIN;
}

// ── Digest and "sleep" ──────────────────────────────────────────────────────
pub mod digest {
    pub const QUIET_MS: i64 = 15 * super::MIN;
    pub const MIN_USER_TURNS: usize = 2;
    pub const MAX_CHARS_PER_CALL: usize = 14000;
    pub const MAX_ATTEMPTS: i64 = 3;
    pub const PROMPT_VERSION: &str = "d2";
    pub const PROMOTE_AFTER_SESSIONS: i64 = 2;
    pub const CANDIDATE_STALE_DAYS: i64 = 90;
    pub const MONTHLY_CAP_USD: f64 = 1.0;
    pub const DAILY_CALL_CAP: i64 = 60;
    pub const FALLBACK_COST_USD: f64 = 0.002;
}

// ── Promises (follow-ups) ───────────────────────────────────────────────────
pub mod intentions {
    pub const EXPIRY_AFTER_DUE_MS: i64 = 14 * super::DAY;
    pub const EXPIRY_UNDATED_MS: i64 = 30 * super::DAY;
    pub const SAME_OVERLAP: f64 = 0.6;
    pub const SAME_OVERLAP_WITH_CUE: f64 = 0.34;
}

pub mod jobs {
    pub const LEASE_MS: i64 = 5 * super::MIN;
    pub const RETRY_BASE_MS: i64 = 2 * super::MIN;
    pub const TICK_MS: i64 = 60 * 1000;
}

pub mod backup {
    pub const FIRST_CHECK_MS: i64 = 10 * super::MIN;
    pub const MIN_INTERVAL_MS: i64 = 20 * super::HOUR;
    pub const KEEP_DAILY: usize = 7;
    pub const KEEP_WEEKLY: usize = 4;
    pub const KEEP_MONTHLY: usize = 12;
}

// ── Kinds of things ─────────────────────────────────────────────────────────
pub const MEMORY_TYPES: &[&str] = &[
    "identity",
    "preference",
    "relationship",
    "project",
    "routine",
    "event",
    "opinion",
    "instruction",
    "other",
];

/// In these types only one thing is true at a time; a new one supersedes.
pub const SINGLE_VALUED_TYPES: &[&str] = &["identity", "preference", "routine", "opinion", "instruction"];
pub const MEMORY_STATUSES: &[&str] = &["candidate", "active", "superseded", "retracted"];
pub const ORIGINS: &[&str] = &["stated", "inferred", "assistant_tool", "manual", "imported", "agent_action"];
pub const CHANNELS: &[&str] = &["voice", "hermes", "awareness", "remote"];
pub const SPEAKERS: &[&str] = &["user", "assistant", "awareness"];
pub const MINDS: &[&str] = &["voice", "hermes", "awareness"];

pub fn is_single_valued(memory_type: &str) -> bool {
    SINGLE_VALUED_TYPES.contains(&memory_type)
}

/// `turns.flags` bits.
pub mod turn_flags {
    /// Text was shown to the model as a memory; it must not become a memory again.
    pub const RECALLED: i64 = 1;
    /// Web page / document / email was read in this session.
    pub const EXTERNAL: i64 = 2;
    pub const REDACTED: i64 = 4;
    /// Automated record (archive prompt, memory note) - not a digest source.
    pub const AUTOMATED: i64 = 8;
    pub const TRUNCATED: i64 = 16;
    /// The user said "forget it" about the memory made from this turn.
    pub const FORGOTTEN: i64 = 32;
}

/// Text the human did not say - Stonic's own automated prompts.
pub const AUTOMATED_PREFIXES: &[&str] = &[
    "[Automated record",
    "[Memory note via Fonix",
    "[Memory request via Fonix",
    "[MEMORY NOTE]",
    "[SYSTEM_MEMORY_INJECTION]",
];

pub fn starts_automated(text: &str) -> bool {
    AUTOMATED_PREFIXES.iter().any(|prefix| text.starts_with(*prefix))
}

/// Same names as the JS grouped export, flattened for direct use.
pub mod flat {
    pub const TURN_MAX_CHARS: usize = super::limits::TURN_MAX_CHARS;
    pub const MEMORY_MAX_CHARS: usize = super::limits::MEMORY_MAX_CHARS;
    pub const PINNED_MAX: usize = super::limits::PINNED_MAX;
    pub const PINNED_MAX_CHARS: usize = super::limits::PINNED_MAX_CHARS;
    pub const DEFAULT_K: usize = super::search::DEFAULT_K;
    pub const PROMPT_VERSION: &str = super::digest::PROMPT_VERSION;
}
