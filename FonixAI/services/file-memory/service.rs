// Port of FONIX-GEN1/Fonix/services/file-memory/service.js.
//
// The one face of memory for the rest of the app: the per-account folder under
// %APPDATA%\Fonix_Gen1\Memory, the one-time migration, the prompt cards for
// each AI, the memory-tool / Grep entry points and the Memory page operations.
// All ported except the folder watcher: std has no recursive file watch, so
// files written directly by the SDK are seen on the next call, not instantly.
// shortcut: ready() has no 4 s timeout because the Rust migration is
// synchronous; callers that must not block should run it on a worker thread.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use super::migrate::{run_migration, MigrationSources, SqliteOpener, MARKER_FILE};
use super::official;
use super::rules::{build_agent_rules, build_classic_card, build_index_only};
use super::store::FileMemory;

pub const READY_WAIT_MS: u64 = 4000;
pub const WATCH_DEBOUNCE_MS: u64 = 300;

fn off(reason: &str) -> Value {
    json!({ "ok": false, "enabled": false, "reason": reason })
}

/// Yaadash ka root — har generation ke liye wohi.
pub fn memory_root_for(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("Fonix_Gen1").join("Memory")
}

#[derive(Default, Clone)]
pub struct LegacyOptions {
    pub memory_root: Option<PathBuf>,
    pub legacy_hermes_dir: Option<PathBuf>,
    pub bootstrap_memory: Option<PathBuf>,
    pub memories_json: Option<PathBuf>,
}

pub struct FileMemoryService {
    pub root_dir: PathBuf,
    owner_provider: Arc<dyn Fn() -> String + Send + Sync>,
    pub enabled: bool,
    pub watch_folder: bool,
    pub legacy: LegacyOptions,
    open_sqlite: Option<Box<dyn SqliteOpener>>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    log: Arc<dyn Fn(&str, &str) + Send + Sync>,
    changed: Option<Arc<dyn Fn(&Value) + Send + Sync>>,
    store: Option<FileMemory>,
    owner: String,
    migrations: HashMap<String, bool>,
}

impl FileMemoryService {
    pub fn new(root_dir: PathBuf, owner_provider: Arc<dyn Fn() -> String + Send + Sync>) -> Self {
        Self {
            root_dir,
            owner_provider,
            enabled: true,
            watch_folder: true,
            legacy: LegacyOptions::default(),
            open_sqlite: None,
            now: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0)
            }),
            log: Arc::new(|_, _| {}),
            changed: None,
            store: None,
            owner: String::new(),
            migrations: HashMap::new(),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn set_watch(&mut self, watch: bool) {
        self.watch_folder = watch;
    }

    pub fn set_legacy(&mut self, legacy: LegacyOptions) {
        self.legacy = legacy;
    }

    pub fn set_open_sqlite(&mut self, opener: Box<dyn SqliteOpener>) {
        self.open_sqlite = Some(opener);
    }

    pub fn set_now(&mut self, now: Arc<dyn Fn() -> i64 + Send + Sync>) {
        self.now = now;
    }

    pub fn set_log(&mut self, log: Arc<dyn Fn(&str, &str) + Send + Sync>) {
        self.log = log;
    }

    pub fn on_changed(&mut self, callback: Arc<dyn Fn(&Value) + Send + Sync>) {
        self.changed = Some(callback);
    }

    fn current_owner(&self) -> String {
        (self.owner_provider.as_ref())().to_string()
    }

    /// Is waqt ke account ki yaadash. Sign out / band = None.
    pub fn current(&mut self) -> Option<&mut FileMemory> {
        if !self.enabled {
            return None;
        }
        let owner = self.current_owner();
        if owner.is_empty() {
            self.stop_watching();
            return None;
        }
        if self.store.is_some() && self.owner == owner {
            return self.store.as_mut();
        }
        let dir = self.root_dir.join(&owner);
        let mut store = FileMemory::new(dir);
        store.set_now(self.now.clone());
        store.set_log(self.log.clone());
        if let Some(changed) = &self.changed {
            let changed = changed.clone();
            store.on_changed(Arc::new(move |info: &Value| changed(info)));
        }
        if let Err(err) = store.ensure() {
            (self.log.as_ref())("error", &format!("[FileMemory] folder nahi bana ({err})"));
            return None;
        }
        self.stop_watching();
        self.store = Some(store);
        self.owner = owner;
        self.start_watching();
        self.store.as_mut()
    }

    /// Folder par nazar: std mein recursive watch nahi hai.
    pub fn watch_available() -> bool {
        false
    }

    fn start_watching(&mut self) {
        if self.watch_folder && !Self::watch_available() {
            (self.log.as_ref())(
                "warn",
                "[FileMemory] folder ki nigrani shuru nahi hui: is build mein recursive file watch nahi hai",
            );
        }
    }

    fn stop_watching(&mut self) {}

    /// App band ho rahi ho.
    pub fn close(&mut self) {
        self.stop_watching();
    }

    /// Is account ki muntaqli (pehli dafa chalegi, baad mein foran).
    pub fn ready(&mut self) -> bool {
        if self.current().is_none() {
            return false;
        }
        let owner = self.owner.clone();
        if let Some(done) = self.migrations.get(&owner) {
            return *done;
        }
        let result = self.migrate_once();
        let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let retry = result.get("retry").and_then(Value::as_bool).unwrap_or(false);
        if !retry {
            self.migrations.insert(owner, ok);
        }
        ok
    }

    fn migrate_once(&mut self) -> Value {
        let now = (self.now.as_ref())();
        let owner = self.owner.clone();
        let sources = MigrationSources {
            legacy_db: self
                .legacy
                .memory_root
                .as_ref()
                .map(|root| root.join(&owner).join("memory.db")),
            legacy_hermes_dir: self
                .legacy
                .legacy_hermes_dir
                .as_ref()
                .map(|dir| dir.join("memories")),
            bootstrap_memory: self.legacy.bootstrap_memory.clone(),
            memories_json: self.legacy.memories_json.clone(),
        };
        let opener = self.open_sqlite.as_deref();
        let log = self.log.clone();
        match self.store.as_mut() {
            Some(store) => {
                let account_dir = store.dir.clone();
                run_migration(store, &account_dir, &sources, opener, now, log.as_ref())
            }
            None => json!({ "ok": false, "retry": false, "error": "no_store" }),
        }
    }

    /// Muntaqli ka intezar (Rust mein kaam synchronous hai, is liye seedha).
    pub fn when_ready(&mut self) -> bool {
        self.ready()
    }

    pub fn status(&mut self) -> Value {
        if !self.enabled {
            return off("disabled");
        }
        let Some(store) = self.current() else {
            return off("signed_out");
        };
        let dir = store.dir.clone();
        let stats = store.stats();
        let migrated = std::fs::read_to_string(dir.join(MARKER_FILE))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|marker| marker.get("done").and_then(Value::as_bool))
            .unwrap_or(false);
        json!({
            "ok": true,
            "enabled": true,
            "dir": dir.to_string_lossy(),
            "migrated": migrated,
            "notes": stats.get("notes").cloned().unwrap_or(json!(0)),
            "bytes": stats.get("bytes").cloned().unwrap_or(json!(0)),
        })
    }

    fn session_store(&mut self) -> Result<&mut FileMemory, Value> {
        if !self.enabled {
            return Err(off("disabled"));
        }
        if self.current().is_none() {
            return Err(off("signed_out"));
        }
        self.when_ready();
        let Some(store) = self.current() else {
            return Err(off("signed_out"));
        };
        store.ensure_index();
        Ok(store)
    }

    /// Classic ka prompt hissa. `opts.indexOnly` = sirf fehrist (Awareness).
    pub fn card(&mut self, opts: &Value) -> Value {
        let now = (self.now.as_ref())();
        let index_only = opts.get("indexOnly").and_then(Value::as_bool).unwrap_or(false);
        let store = match self.session_store() {
            Ok(store) => store,
            Err(error) => return error,
        };
        let index_raw = store.read_index();
        let text = if index_only {
            build_index_only(&index_raw)
        } else {
            build_classic_card(&index_raw, now)
        };
        let notes = store.scan().len();
        json!({
            "ok": true,
            "enabled": true,
            "text": text,
            "notes": notes,
            "chars": text.chars().count(),
        })
    }

    /// New voice (Claude Agent SDK) ka memory hissa.
    pub fn agent_setup(&mut self) -> Value {
        let store = match self.session_store() {
            Ok(store) => store,
            Err(error) => return error,
        };
        let dir = official::dir_for_prompt(&store.dir.to_string_lossy());
        let rules = build_agent_rules(&dir);
        let notes = store.scan().len();
        json!({ "ok": true, "enabled": true, "dir": dir, "rules": rules, "notes": notes })
    }

    /// Classic ka `memory` tool (Anthropic memory_20250818 ke hukm).
    pub fn command(&mut self, input: &Value, ctx: &Value) -> Value {
        match self.tool_store() {
            Ok(store) => store.command(input, ctx),
            Err(error) => error,
        }
    }

    /// Classic ka Grep (sirf yaadash ke folder mein).
    pub fn grep(&mut self, input: &Value) -> Value {
        match self.tool_store() {
            Ok(store) => store.grep(input),
            Err(error) => error,
        }
    }

    fn tool_store(&mut self) -> Result<&mut FileMemory, Value> {
        if !self.enabled {
            return Err(json!({ "ok": false, "text": "Memory is turned off on this PC." }));
        }
        if self.current().is_none() {
            return Err(json!({
                "ok": false,
                "text": "Memory is not available until they sign in to Fonix."
            }));
        }
        self.when_ready();
        match self.current() {
            Some(store) => Ok(store),
            None => Err(json!({
                "ok": false,
                "text": "Memory is not available until they sign in to Fonix."
            })),
        }
    }

    // ── Memory page ──────────────────────────────────────────────────────────

    pub fn list(&mut self) -> Value {
        let Some(store) = self.current() else {
            let mut value = off(if self.enabled { "signed_out" } else { "disabled" });
            if let Value::Object(map) = &mut value {
                map.insert("notes".to_string(), json!([]));
            }
            return value;
        };
        let dir = store.dir.clone();
        let notes = store.list();
        json!({ "ok": true, "enabled": true, "dir": dir.to_string_lossy(), "notes": notes })
    }

    pub fn read(&mut self, note_path: &str) -> Value {
        let Some(store) = self.current() else {
            return json!({ "ok": false, "text": "" });
        };
        store.read(note_path)
    }

    pub fn save(&mut self, note_path: &str, text: &str) -> Value {
        let Some(store) = self.current() else {
            return json!({ "ok": false, "text": "Memory is not available." });
        };
        store.write_note(note_path, text, &json!({}))
    }

    pub fn remove(&mut self, note_path: &str) -> Value {
        let Some(store) = self.current() else {
            return json!({ "ok": false, "text": "Memory is not available." });
        };
        store.delete_note(note_path)
    }

    pub fn folder(&mut self) -> String {
        self.current()
            .map(|store| store.dir.to_string_lossy().to_string())
            .unwrap_or_default()
    }
}
