// Port of FONIX-GEN1/Fonix/services/chat-store.js.
//
// Chat history file (userData/chats.json): asynchronous, atomic (temp file +
// rename) writes, coalesced so only the newest snapshot waits, sync flush at
// quit, and an unreadable file is moved aside instead of being overwritten.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use serde_json::{json, Value};

const RENAME_RETRIES: u32 = 4;

pub fn looks_like_json_array(text: &str) -> bool {
    for ch in text.chars() {
        if matches!(ch, ' ' | '\n' | '\r' | '\t' | '\u{feff}') {
            continue;
        }
        return ch == '[';
    }
    false
}

/// Parses the chat file into a list; a double-encoded list is unwrapped.
pub fn parse_chats_text(text: &str) -> Option<Vec<Value>> {
    let mut value: Value = serde_json::from_str(text).ok()?;
    if let Value::String(inner) = &value {
        value = serde_json::from_str(inner).ok()?;
    }
    value.as_array().cloned()
}

struct State {
    pending: Option<(u64, String)>,
    next_gen: u64,
    sync_flushed_gen: u64,
}

pub struct ChatStore {
    file_path: PathBuf,
    state: Mutex<State>,
    wake: Condvar,
}

impl ChatStore {
    pub fn new(file_path: PathBuf) -> Arc<Self> {
        let store = Arc::new(Self {
            file_path,
            state: Mutex::new(State { pending: None, next_gen: 0, sync_flushed_gen: 0 }),
            wake: Condvar::new(),
        });
        let worker = store.clone();
        thread::spawn(move || worker.drain_loop());
        store
    }

    fn drain_loop(&self) {
        loop {
            let (generation, text) = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(item) = state.pending.take() {
                        break item;
                    }
                    state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            };
            let _ = self.write_atomic(&text, generation);
        }
    }

    fn write_atomic(&self, text: &str, generation: u64) -> std::io::Result<()> {
        let file = &self.file_path;
        let tmp = PathBuf::from(format!("{}.tmp", file.to_string_lossy()));
        fs::write(&tmp, text)?;
        {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if generation <= state.sync_flushed_gen {
                // A newer snapshot was written synchronously meanwhile.
                let _ = fs::remove_file(&tmp);
                return Ok(());
            }
        }
        if let Err(err) = rename_with_retry(&tmp, file) {
            // A direct write still beats losing the save.
            eprintln!("[Chats] Atomic replace failed ({}); writing in place.", err);
            fs::write(file, text)?;
            let _ = fs::remove_file(&tmp);
        }
        Ok(())
    }

    /// Queue a snapshot: an array or its JSON text. Returns false if rejected.
    pub fn save(&self, chats: &Value) -> bool {
        let text = match chats {
            Value::String(text) => {
                if !looks_like_json_array(text) {
                    eprintln!("[Chats] Refusing to save: payload is not a JSON list.");
                    return false;
                }
                text.clone()
            }
            Value::Array(_) => chats.to_string(),
            _ => {
                eprintln!("[Chats] Refusing to save: payload is not a list.");
                return false;
            }
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let generation = state.next_gen + 1;
        state.next_gen = generation;
        state.pending = Some((generation, text));
        drop(state);
        self.wake.notify_one();
        true
    }

    /// Writes whatever is still waiting, synchronously (quit / session end).
    pub fn flush_sync(&self) -> bool {
        let text = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match state.pending.take() {
                Some((generation, text)) => {
                    state.sync_flushed_gen = generation;
                    text
                }
                None => return false,
            }
        };
        let file = &self.file_path;
        let tmp = PathBuf::from(format!("{}.quit.tmp", file.to_string_lossy()));
        if fs::write(&tmp, &text).is_err() {
            return false;
        }
        if fs::rename(&tmp, file).is_err() {
            let _ = fs::write(file, &text);
            let _ = fs::remove_file(&tmp);
        }
        true
    }

    /// Saved chats, `[]` after an unreadable file, `null` when there is none.
    pub fn load(&self) -> Value {
        let file = &self.file_path;
        let Ok(text) = fs::read_to_string(file) else {
            return Value::Null;
        };
        if let Some(chats) = parse_chats_text(&text) {
            return Value::Array(chats);
        }
        let aside = PathBuf::from(format!("{}.corrupt-{}", file.to_string_lossy(), crate::now_ms()));
        eprintln!("[Chats] chats.json unreadable; keeping it as {}.", aside.to_string_lossy());
        let _ = fs::rename(file, &aside);
        for candidate in [
            format!("{}.tmp", file.to_string_lossy()),
            format!("{}.quit.tmp", file.to_string_lossy()),
        ] {
            if let Ok(text) = fs::read_to_string(&candidate) {
                if let Some(chats) = parse_chats_text(&text) {
                    return Value::Array(chats);
                }
            }
        }
        json!([])
    }
}

fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) => {
                if attempt >= RENAME_RETRIES {
                    return Err(err);
                }
                // Windows: antivirus / the search indexer can hold the target.
                thread::sleep(std::time::Duration::from_millis(40 * (attempt as u64 + 1)));
                attempt += 1;
            }
        }
    }
}
