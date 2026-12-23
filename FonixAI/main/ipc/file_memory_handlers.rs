// Port of FONIX-GEN1/Fonix/main/ipc/file-memory-handlers.js, wired to the real
// service (services/file-memory/service.rs) instead of a not-initialised stub.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde_json::{json, Value};

use crate::services::file_memory::migrate::{SqliteConnection, SqliteOpener};
use crate::services::file_memory::service::{FileMemoryService, LegacyOptions};
use crate::services::key_store;
use crate::services::session_store::{ObjectStore, SessionStore};

struct KeyStoreStore;

impl ObjectStore for KeyStoreStore {
    fn read_object(&self, file: &Path) -> Option<Value> {
        key_store::read_object(file)
    }

    fn write_object(&self, file: &Path, value: &Value) -> Result<(), String> {
        key_store::write_object(file, value);
        Ok(())
    }
}

/// Is waqt signed-in account ka id (`''` = koi nahi), as in main.js createOwnerProvider.
// shortcut: no mtime cache; the session file is read (and opened) per call.
pub fn owner_provider() -> Arc<dyn Fn() -> String + Send + Sync> {
    Arc::new(|| {
        SessionStore::with_store(crate::data_dir(), Box::new(KeyStoreStore))
            .read()
            .and_then(|session| {
                session
                    .get("user")
                    .and_then(|user| user.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default()
    })
}

// ── Purani database ka driver ───────────────────────────────────────────────

struct RusqliteConnection(rusqlite::Connection);

impl SqliteConnection for RusqliteConnection {
    fn all(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Value>, String> {
        crate::services::memory::store::query(&self.0, sql, params)
    }

    fn get(&mut self, sql: &str, params: &[Value]) -> Result<Option<Value>, String> {
        crate::services::memory::store::query_one(&self.0, sql, params)
    }

    fn close(&mut self) {}
}

struct RusqliteOpener;

impl SqliteOpener for RusqliteOpener {
    fn open(&self, file: &Path) -> Result<Box<dyn SqliteConnection>, String> {
        let connection =
            rusqlite::Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|err| err.to_string())?;
        Ok(Box::new(RusqliteConnection(connection)))
    }
}

// ── Service ────────────────────────────────────────────────────────────────

static SERVICE: OnceLock<Mutex<FileMemoryService>> = OnceLock::new();
static GATE: Mutex<()> = Mutex::new(());

/// Ek waqt mein ek hi yaadash kaam: visual-memory bhi isi folder par likhta hai.
pub fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Same setup for this handler and the visual-memory one.
pub fn create_file_memory() -> FileMemoryService {
    let data = crate::data_dir();
    // %APPDATA%\Fonix_Gen1\Memory, the same folder memoryRootFor(appDataDir) gives Electron.
    let mut service = FileMemoryService::new(data.join("Memory"), owner_provider());
    service.set_legacy(LegacyOptions {
        memory_root: Some(data.join("memory-core")),
        legacy_hermes_dir: std::env::var_os("LOCALAPPDATA")
            .map(|dir| PathBuf::from(dir).join("hermes")),
        bootstrap_memory: Some(crate::documents_dir().join("Fonix Data").join("MEMORY.md")),
        memories_json: Some(data.join("memories.json")),
    });
    service.set_open_sqlite(Box::new(RusqliteOpener));
    service.set_log(Arc::new(|level, line| println!("[{level}] {line}")));
    service
}

fn service() -> &'static Mutex<FileMemoryService> {
    SERVICE.get_or_init(|| Mutex::new(create_file_memory()))
}

/// The folder the memory service runs on, once it has started. `None` before
/// the first memory call (or when no account folder is open).
pub fn current_folder() -> Option<PathBuf> {
    let service = SERVICE.get()?;
    let mut service = service.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let folder = service.folder();
    (!folder.is_empty()).then(|| PathBuf::from(folder))
}

pub fn handle(channel: &str, args: &[Value]) -> Option<Value> {
    if !channel.starts_with("file-memory:") {
        return None;
    }
    let arg = args.first().cloned().unwrap_or_else(|| json!({}));
    let arg = if arg.is_object() { arg } else { json!({}) };
    let text = |key: &str| arg.get(key).and_then(Value::as_str).unwrap_or("");
    let _gate = gate();
    let mut service = service().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    Some(match channel {
        "file-memory:status" => service.status(),
        "file-memory:card" => service.card(&arg),
        "file-memory:agent" => service.agent_setup(),
        "file-memory:tool" => {
            let ctx = json!({ "sessionId": arg.get("session_id").cloned().unwrap_or(json!("")) });
            service.command(&arg, &ctx)
        }
        "file-memory:grep" => service.grep(&arg),
        "file-memory:list" => service.list(),
        "file-memory:read" => service.read(text("path")),
        "file-memory:save" => service.save(text("path"), text("text")),
        "file-memory:delete" => service.remove(text("path")),
        "file-memory:open-folder" => {
            let dir = service.folder();
            if dir.is_empty() {
                json!({ "ok": false, "reason": "signed_out" })
            } else {
                match std::process::Command::new("explorer.exe").arg(&dir).spawn() {
                    Ok(_) => json!({ "ok": true }),
                    Err(err) => {
                        json!({ "ok": false, "reason": "open_failed", "text": err.to_string() })
                    }
                }
            }
        }
        _ => json!({ "ok": false, "error": "unknown_channel" }),
    })
}
