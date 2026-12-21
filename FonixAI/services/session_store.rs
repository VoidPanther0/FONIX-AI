// Port of FONIX-GEN1/Fonix/services/session-store.js.
//
// Session file (device token + user) behind an ObjectStore seam (key_store fits
// it); the bundled PlainJsonStore is unencrypted. A legacy plain session file is
// migrated on read and removed only after the write succeeds.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub const SESSION_FILE: &str = "fonix-session.json";
pub const LEGACY_SESSION_FILE: &str = "supabase-session.json";

// Same envelope marker key-store writes.
const ENC_MARK: &str = "stonic-dpapi-v1";

/// key-store-like object storage (`readObject`, `writeObject`).
pub trait ObjectStore {
    /// The stored object, or None when missing/unreadable/corrupt.
    fn read_object(&self, file: &Path) -> Option<Value>;
    /// Error text mirrors the JS exception message.
    fn write_object(&self, file: &Path, value: &Value) -> Result<(), String>;
}

/// Plain JSON on disk. NOT encrypted: use it only outside the Windows app or
/// in tests.
// shortcut: no DPAPI, wire key_store in through SessionStore::with_store
pub struct PlainJsonStore;

impl ObjectStore for PlainJsonStore {
    fn read_object(&self, file: &Path) -> Option<Value> {
        let text = fs::read_to_string(file).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        // Encrypted files belong to key-store; do not mistake the envelope
        // for a session.
        if value.get("enc").and_then(Value::as_str) == Some(ENC_MARK) {
            return None;
        }
        Some(value)
    }

    fn write_object(&self, file: &Path, value: &Value) -> Result<(), String> {
        let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
        fs::write(file, text).map_err(|e| e.to_string())
    }
}

pub struct SessionStore {
    file_path: PathBuf,
    legacy_path: PathBuf,
    store: Box<dyn ObjectStore>,
}

impl SessionStore {
    /// Plain JSON fallback: in the Windows app use with_store(key_store) so
    /// the device token is DPAPI-encrypted at rest.
    pub fn new(user_data_dir: impl Into<PathBuf>) -> Self {
        Self::with_store(user_data_dir, Box::new(PlainJsonStore))
    }

    pub fn with_store(user_data_dir: impl Into<PathBuf>, store: Box<dyn ObjectStore>) -> Self {
        let dir = user_data_dir.into();
        Self {
            file_path: dir.join(SESSION_FILE),
            legacy_path: dir.join(LEGACY_SESSION_FILE),
            store,
        }
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    pub fn legacy_path(&self) -> &Path {
        &self.legacy_path
    }

    fn read_file(&self, file: &Path) -> Option<Value> {
        let value = self.store.read_object(file)?;
        if value.is_object() { Some(value) } else { None }
    }

    pub fn write(&self, value: &Value) -> Result<bool, String> {
        if !value.is_object() {
            return Err("A session must be an object".to_string());
        }
        if let Some(parent) = self.file_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        self.store.write_object(&self.file_path, value)?;
        Ok(true)
    }

    /// Current session, or None. A legacy plain file is migrated on first read.
    pub fn read(&self) -> Option<Value> {
        if let Some(current) = self.read_file(&self.file_path) {
            return Some(current);
        }
        let legacy = self.read_file(&self.legacy_path)?;
        if self.write(&legacy).is_err() {
            return Some(legacy); // still usable this run; migration retried next time
        }
        let _ = fs::remove_file(&self.legacy_path);
        Some(legacy)
    }

    pub fn clear(&self) {
        for file in [&self.file_path, &self.legacy_path] {
            let _ = fs::remove_file(file);
        }
    }

    /// Modification time of the session file (ms), or None. Lets callers avoid
    /// re-reading on every use.
    pub fn mtime(&self) -> Option<u128> {
        let metadata = fs::metadata(&self.file_path).ok()?;
        let modified = metadata.modified().ok()?;
        modified.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_millis())
    }
}

/// createSessionStore({ userDataDir }).
pub fn create_session_store(user_data_dir: impl Into<PathBuf>) -> SessionStore {
    SessionStore::new(user_data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    fn temp_dir() -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fonix-session-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn session() -> Value {
        json!({ "access_token": "fnxd_secret_token_value", "user": { "id": "user-1" } })
    }

    /// In-memory key-store stand-in that records what was written where.
    struct FakeStore {
        files: Rc<RefCell<HashMap<PathBuf, String>>>,
    }

    impl FakeStore {
        fn new() -> (Self, Rc<RefCell<HashMap<PathBuf, String>>>) {
            let files = Rc::new(RefCell::new(HashMap::new()));
            (Self { files: files.clone() }, files)
        }
    }

    impl ObjectStore for FakeStore {
        fn read_object(&self, file: &Path) -> Option<Value> {
            let files = self.files.borrow();
            files.get(file).and_then(|text| serde_json::from_str(text).ok())
        }

        fn write_object(&self, file: &Path, value: &Value) -> Result<(), String> {
            self.files.borrow_mut().insert(file.to_path_buf(), serde_json::to_string(value).unwrap());
            Ok(())
        }
    }

    struct FailingStore {
        legacy_path: PathBuf,
        session: Value,
    }

    impl ObjectStore for FailingStore {
        fn read_object(&self, file: &Path) -> Option<Value> {
            if file == self.legacy_path.as_path() { Some(self.session.clone()) } else { None }
        }

        fn write_object(&self, _file: &Path, _value: &Value) -> Result<(), String> {
            Err("disk full".to_string())
        }
    }

    #[test]
    fn a_written_session_reads_back_through_the_store() {
        let (store, files) = FakeStore::new();
        let sessions = SessionStore::with_store(temp_dir(), Box::new(store));
        sessions.write(&session()).unwrap();
        assert_eq!(sessions.read(), Some(session()));
        assert!(files.borrow().contains_key(sessions.file_path()));
    }

    #[test]
    fn the_file_goes_through_write_object_never_plain_fs_json() {
        let (store, files) = FakeStore::new();
        let sessions = SessionStore::with_store(temp_dir(), Box::new(store));
        sessions.write(&session()).unwrap();
        let raw = files.borrow().get(sessions.file_path()).cloned().unwrap();
        assert!(raw.contains("fnxd_secret_token_value"));
        assert_ne!(raw, serde_json::to_string_pretty(&session()).unwrap());
    }

    #[test]
    fn a_legacy_plain_session_is_migrated_and_then_removed() {
        let root = temp_dir();
        let sessions = SessionStore::new(root.clone());
        fs::write(sessions.legacy_path(), serde_json::to_string(&session()).unwrap()).unwrap();
        assert_eq!(sessions.read(), Some(session()));
        assert!(sessions.file_path().exists(), "target should exist");
        assert!(!sessions.legacy_path().exists(), "legacy file should be removed after migration");
    }

    #[test]
    fn a_legacy_file_survives_when_the_write_fails() {
        let root = temp_dir();
        let legacy_path = root.join(LEGACY_SESSION_FILE);
        fs::write(&legacy_path, serde_json::to_string(&session()).unwrap()).unwrap();
        let sessions = SessionStore::with_store(
            root.clone(),
            Box::new(FailingStore { legacy_path: legacy_path.clone(), session: session() }),
        );
        assert_eq!(sessions.read(), Some(session()));
        assert!(legacy_path.exists(), "legacy file must not be deleted");
    }

    #[test]
    fn clear_removes_both_files() {
        let root = temp_dir();
        let sessions = SessionStore::new(root.clone());
        sessions.write(&session()).unwrap();
        fs::write(sessions.legacy_path(), "{}").unwrap();
        sessions.clear();
        assert!(!sessions.legacy_path().exists());
        assert!(!sessions.file_path().exists());
    }

    #[test]
    fn a_corrupt_file_reads_as_signed_out_instead_of_crashing() {
        let root = temp_dir();
        fs::write(root.join(SESSION_FILE), "{not json").unwrap();
        assert_eq!(SessionStore::new(root).read(), None);
    }

    #[test]
    fn non_objects_do_not_write() {
        let sessions = SessionStore::new(temp_dir());
        assert_eq!(sessions.write(&json!([1, 2])).unwrap_err(), "A session must be an object");
    }

    #[test]
    fn the_well_known_file_names_are_stable() {
        assert_eq!(SESSION_FILE, "fonix-session.json");
        assert_eq!(LEGACY_SESSION_FILE, "supabase-session.json");
    }
}
