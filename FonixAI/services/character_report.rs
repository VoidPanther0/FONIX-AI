// Port of FONIX-GEN1/Fonix/services/character-report.js.
//
// Reporting which character a paid user is on: id validation, `character|picked`
// dedupe, approval gate, failure counting; `begin_flush`/`finish_flush` split the
// async flush so the host does the request. Not ported: the axios POST and timer.

use serde_json::{json, Value};

pub const SEND_TIMEOUT_MS: u64 = 8000;
pub const RETRY_DELAY_MS: u64 = 2 * 60 * 1000;
pub const MAX_RETRIES: u32 = 3;

/// Built-in id or `<gender>_custom`. The server (set-character.cjs) agrees.
pub fn is_character_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("female_").or_else(|| value.strip_prefix("male_")) else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 30
        && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// Identity for de-duplication: `picked` is part of it, so a user who was on the
/// default Jarvis and then picks Jarvis himself still gets reported once.
pub fn key_of(character: &str, picked: bool) -> String {
    format!("{character}|{}", if picked { 1 } else { 0 })
}

/// `POST {api_base}/api/me/character`.
pub fn default_endpoint(api_base: &str) -> String {
    format!("{api_base}/api/me/character")
}

#[derive(Clone, Debug)]
struct Pending {
    character: String,
    picked: bool,
    key: String,
}

/// One send the host should perform.
#[derive(Clone, Debug)]
pub struct FlushRequest {
    pub character: String,
    pub picked: bool,
    pub key: String,
}

/// What the host should do after `finish_flush`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushNext {
    /// Nothing left to do.
    Nothing,
    /// A newer character is waiting: call `begin_flush` again.
    SendAgain,
    /// The send failed: call `begin_flush` again after `RETRY_DELAY_MS`
    /// (only one retry timer at a time).
    RetryLater,
}

#[derive(Default)]
pub struct CharacterReporter {
    last_sent: Option<String>,
    pending: Option<Pending>,
    sending: bool,
    failures: u32,
}

impl CharacterReporter {
    pub fn new() -> Self {
        Self::default()
    }

    /// The renderer says "this character is running now". Returns immediately;
    /// the host then drives `begin_flush`.
    ///
    /// `picked` is true only when the user chose the character; a default
    /// character is false. An old renderer that sends nothing counts as
    /// default, which is the honest guess.
    pub fn report(&mut self, character: &str, picked: bool) -> bool {
        if !is_character_id(character) {
            return false;
        }
        let key = key_of(character, picked);
        self.pending = Some(Pending { character: character.to_string(), picked, key: key.clone() });
        // A new situation is a new attempt: old failures no longer count.
        if self.last_sent.as_deref() != Some(key.as_str()) {
            self.failures = 0;
        }
        true
    }

    /// The part of `flush()` before the network call. `approved` is the last
    /// access check; without it the pending report stays for later.
    pub fn begin_flush(&mut self, approved: bool) -> Option<FlushRequest> {
        if self.sending {
            return None;
        }
        let pending = self.pending.as_ref()?;
        if self.last_sent.as_deref() == Some(pending.key.as_str()) {
            self.pending = None;
            return None;
        }
        if !approved {
            return None;
        }
        self.sending = true;
        Some(FlushRequest {
            character: pending.character.clone(),
            picked: pending.picked,
            key: pending.key.clone(),
        })
    }

    /// The part of `flush()` after the network call. `sent_ok` = the POST (and
    /// the bearer lookup) succeeded.
    pub fn finish_flush(&mut self, key: &str, sent_ok: bool) -> FlushNext {
        self.sending = false;
        if sent_ok {
            self.last_sent = Some(key.to_string());
            self.failures = 0;
            if self.pending.as_ref().map(|p| p.key.as_str()) == Some(key) {
                self.pending = None;
            }
        } else {
            self.failures += 1;
            if self.failures >= MAX_RETRIES {
                // Stop for this process; the next launch sends again.
                return FlushNext::Nothing;
            }
            return FlushNext::RetryLater;
        }
        // The user changed character while we were sending: send the new one too.
        match &self.pending {
            Some(pending) if self.last_sent.as_deref() != Some(pending.key.as_str()) => FlushNext::SendAgain,
            _ => FlushNext::Nothing,
        }
    }

    /// The JS `_state()` for logs and tests.
    pub fn state(&self) -> Value {
        json!({
            "lastSent": self.last_sent.clone(),
            "pending": self.pending.as_ref().map(|p| json!({
                "character": p.character.clone(),
                "picked": p.picked,
                "key": p.key.clone(),
            })),
            "failures": self.failures,
            "sending": self.sending,
        })
    }
}
