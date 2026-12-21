// Port of FONIX-GEN1/Fonix/services/visual-memory/service.js.
//
// The single door for photo memories and faces: pictures go into the same
// memory folder through FileMemory (photos.rs), faces stay outside it in the
// Faces folder (faces.js). Picture sources: camera / panel bytes, a file path,
// or the clipboard. Fully ported except the parts that need Electron: the
// nativeImage codec (photo-codec.rs reports it unavailable) and reading the
// clipboard (std has no clipboard), which answer honestly instead.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::faces::{FaceStore, SELF};
use super::photo_codec;
use super::photos::{
    date_from_name, EncodedPhoto, PhotoCodec, PhotoMemory, Thumbnail,
};
use crate::services::file_memory::service::FileMemoryService;

const PICTURE_FILE_EXTENSIONS: [&str; 6] = ["jpg", "jpeg", "png", "webp", "gif", "bmp"];

/// base64 ya data: URL → bytes. Kuch aur = None.
pub fn bytes_from(data: &Value) -> Option<Vec<u8>> {
    match data {
        Value::Array(items) => {
            let bytes: Vec<u8> = items
                .iter()
                .filter_map(|item| item.as_u64())
                .filter_map(|n| u8::try_from(n).ok())
                .collect();
            if bytes.is_empty() { None } else { Some(bytes) }
        }
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("Buffer") {
                bytes_from(map.get("data").unwrap_or(&Value::Null))
            } else {
                None
            }
        }
        Value::String(text) => {
            if text.is_empty() {
                return None;
            }
            let b64 = if text.starts_with("data:") {
                match text.find(',') {
                    Some(comma) => &text[comma + 1..],
                    None => text.as_str(),
                }
            } else {
                text.as_str()
            };
            let head: String = b64.chars().take(200).collect();
            if !head
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=') || c.is_whitespace())
            {
                return None;
            }
            let bytes = base64_decode(b64);
            if bytes.is_empty() { None } else { Some(bytes) }
        }
        _ => None,
    }
}

fn base64_decode(input: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for c in input.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        } as u32;
        buf = (buf << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    out
}

/// Is din ki aadhi raat (ms) — shortcut: UTC, std has no local timezone.
fn start_of_day(ms: i64) -> i64 {
    ms.div_euclid(86_400_000) * 86_400_000
}

fn is_picture_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    PICTURE_FILE_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(&format!(".{ext}")))
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn lower_path(path: &Path) -> String {
    normalize_lexical(path).to_string_lossy().to_lowercase()
}

struct NativeImageCodec;

impl PhotoCodec for NativeImageCodec {
    fn encode(&self, buf: &[u8]) -> EncodedPhoto {
        let value = photo_codec::encode_memory_photo(
            buf,
            photo_codec::MEMORY_MAX_SIDE,
            photo_codec::MEMORY_QUALITY,
        );
        let mut out = EncodedPhoto::default();
        out.ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
        out.reason = value.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
        out.width = value.get("width").and_then(Value::as_u64).unwrap_or(0) as usize;
        out.height = value.get("height").and_then(Value::as_u64).unwrap_or(0) as usize;
        out
    }

    fn thumbnail(&self, buf: &[u8], side: Option<usize>) -> Thumbnail {
        let value = photo_codec::thumbnail_data_url(
            buf,
            side.unwrap_or(photo_codec::THUMB_SIDE),
            photo_codec::THUMB_QUALITY,
        );
        let mut out = Thumbnail::default();
        out.ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
        out.data_url = value.get("dataUrl").and_then(Value::as_str).unwrap_or("").to_string();
        out.width = value.get("width").and_then(Value::as_u64).unwrap_or(0) as usize;
        out.height = value.get("height").and_then(Value::as_u64).unwrap_or(0) as usize;
        out.reason = value.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
        out
    }
}

pub struct VisualMemoryService {
    pub file_memory: FileMemoryService,
    pub photos: PhotoMemory,
    pub faces: FaceStore,
    /// nativeImage ka codec is runtime mein nahi hai.
    pub native_image: bool,
    /// Clipboard parhnay ka zariya is runtime mein nahi hai.
    pub clipboard: bool,
    log: Arc<dyn Fn(&str, &str) + Send + Sync>,
}

impl VisualMemoryService {
    pub fn new(
        file_memory: FileMemoryService,
        faces_root: PathBuf,
        owner_provider: Arc<dyn Fn() -> String + Send + Sync>,
    ) -> Self {
        Self {
            file_memory,
            photos: PhotoMemory::new(Box::new(NativeImageCodec)),
            faces: FaceStore::new(faces_root, owner_provider),
            native_image: false,
            clipboard: false,
            log: Arc::new(|_, _| {}),
        }
    }

    pub fn set_now(&mut self, now: Arc<dyn Fn() -> i64 + Send + Sync>) {
        self.photos.set_now(now.clone());
        self.faces.set_now(now);
    }

    pub fn set_log(&mut self, log: Arc<dyn Fn(&str, &str) + Send + Sync>) {
        self.log = log.clone();
        self.photos.set_log(log.clone());
        self.faces.set_log(log);
    }

    // ── Halat ───────────────────────────────────────────────────────────────

    pub fn status(&mut self) -> Value {
        let faces = self.faces.status();
        let store_present = self.file_memory.current().is_some();
        let photos = if store_present {
            match self.file_memory.current() {
                Some(store) => self.photos.count(store),
                None => 0,
            }
        } else {
            0
        };
        let mut map = Map::new();
        map.insert("ok".to_string(), json!(store_present));
        if !store_present {
            map.insert(
                "reason".to_string(),
                json!(if self.file_memory.enabled { "signed_out" } else { "disabled" }),
            );
        }
        map.insert("photos".to_string(), json!(photos));
        let face = match faces.get("self").filter(|me| !me.is_null()) {
            Some(me) => json!({
                "known": true,
                "name": me.get("name").cloned().unwrap_or(json!("")),
                "photo": me.get("photo").cloned().unwrap_or(json!(false)),
                "since": me.get("createdAt").cloned().unwrap_or(json!(0)),
            }),
            None => json!({ "known": false }),
        };
        map.insert("face".to_string(), face);
        Value::Object(map)
    }

    // ── Tasveer ka zariya ───────────────────────────────────────────────────

    /// `{ data }`, `{ path }` ya `{ clipboard: true }` → bytes ya saaf error.
    pub fn picture(&self, image: &Value) -> Result<Vec<u8>, String> {
        let null = Value::Null;
        let src = if image.is_object() { image } else { &null };
        if src.get("clipboard") == Some(&Value::Bool(true)) {
            // shortcut: no clipboard access in std, a platform clipboard can replace this.
            return Err("Reading the clipboard is not available in this build.".to_string());
        }
        if let Some(text) = src.get("path").and_then(Value::as_str).map(str::trim).filter(|p| !p.is_empty()) {
            let file = text;
            if !Path::new(file).is_absolute() || file.contains('\0') {
                return Err("That picture path is not usable.".to_string());
            }
            if !is_picture_file(file) {
                return Err("That file is not a picture Fonix can keep (JPG or PNG).".to_string());
            }
            // Chehron ki file (aur us ka folder) kabhi tasveer ka zariya nahi.
            let faces_root = lower_path(&self.faces.root_dir);
            if lower_path(Path::new(file)).starts_with(&faces_root) {
                return Err("That file cannot be used.".to_string());
            }
            let Ok(stat) = fs::metadata(file) else {
                return Err("That picture was not found on this PC.".to_string());
            };
            if !stat.is_file() {
                return Err("That is not a picture file.".to_string());
            }
            if stat.len() > photo_codec::MAX_INPUT_BYTES as u64 {
                return Err("That picture is too large to keep (over 40 MB).".to_string());
            }
            return fs::read(file).map_err(|_| "That picture could not be opened.".to_string());
        }
        let Some(bytes) = bytes_from(src.get("data").unwrap_or(&Value::Null)) else {
            return Err("There was no picture to save.".to_string());
        };
        if bytes.len() > photo_codec::MAX_INPUT_BYTES {
            return Err("That picture is too large to keep (over 40 MB).".to_string());
        }
        Ok(bytes)
    }

    // ── Tasveer wali yaadein ────────────────────────────────────────────────

    pub fn save_photo(&mut self, input: &Value) -> Value {
        if self.file_memory.current().is_none() {
            return json!({ "ok": false, "text": "Memory is not available until they sign in to Fonix." });
        }
        let picture = match self.picture(input.get("image").unwrap_or(&Value::Null)) {
            Ok(bytes) => bytes,
            Err(text) => return json!({ "ok": false, "text": text }),
        };
        self.file_memory.when_ready();
        let Some(store) = self.file_memory.current() else {
            return json!({ "ok": false, "text": "Memory is not available until they sign in to Fonix." });
        };
        self.photos.save(store, input, &picture)
    }

    pub fn list_photos(&mut self) -> Value {
        let Some(store) = self.file_memory.current() else {
            return json!({ "ok": false, "reason": "signed_out", "photos": [] });
        };
        json!({ "ok": true, "photos": self.photos.list(store) })
    }

    pub fn thumbnail(&mut self, rel: &str, side: Option<usize>) -> Value {
        match self.file_memory.current() {
            Some(store) => self.photos.thumbnail(store, rel, side),
            None => json!({ "ok": false, "text": "Memory is not available." }),
        }
    }

    pub fn open_photo(&mut self, rel: &str) -> Value {
        match self.file_memory.current() {
            Some(store) => self.photos.open(store, rel),
            None => json!({ "ok": false, "text": "Memory is not available." }),
        }
    }

    pub fn update_photo(&mut self, rel: &str, patch: &Value) -> Value {
        match self.file_memory.current() {
            Some(store) => self.photos.update(store, rel, patch),
            None => json!({ "ok": false, "text": "Memory is not available." }),
        }
    }

    pub fn forget_photo(&mut self, rel: &str) -> Value {
        match self.file_memory.current() {
            Some(store) => self.photos.forget(store, rel),
            None => json!({ "ok": false, "text": "Memory is not available." }),
        }
    }

    // ── Chehra ──────────────────────────────────────────────────────────────

    pub fn face_status(&mut self) -> Value {
        let status = self.faces.status();
        let mut map = Map::new();
        map.insert("ok".to_string(), status.get("ok").cloned().unwrap_or(json!(false)));
        if let Some(reason) = status.get("reason") {
            map.insert("reason".to_string(), reason.clone());
        }
        map.insert("self".to_string(), status.get("self").cloned().unwrap_or(Value::Null));
        Value::Object(map)
    }

    /// Webcam ki photo se chehra sikhao (numbers renderer se, photo yahan).
    pub fn enroll_face(&mut self, input: &Value, photo: Option<&Value>) -> Value {
        let bytes = photo.and_then(bytes_from);
        let mut jpeg: Option<Vec<u8>> = None;
        if let Some(bytes) = &bytes {
            let encoded = NativeImageCodec.encode(bytes);
            if !encoded.ok {
                return json!({ "ok": false, "reason": "bad_photo" });
            }
            jpeg = Some(encoded.jpeg);
        }
        let previous = self.faces.memory_of(SELF);
        let mut result = self.faces.enroll(input, jpeg.as_deref());
        let Some(bytes) = bytes else {
            return result;
        };
        if result.get("ok").and_then(Value::as_bool) != Some(true) {
            return result;
        }
        let name = result
            .get("status")
            .and_then(|status| status.get("self"))
            .and_then(|me| me.get("name"))
            .and_then(Value::as_str)
            .or_else(|| input.get("name").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let album = self.face_to_album(&bytes, &name, &previous, input.get("memory"));
        if !album.is_empty() {
            self.faces.set_memory(SELF, &album);
        }
        if let Value::Object(map) = &mut result {
            map.insert("album".to_string(), json!(!album.is_empty()));
            map.insert("status".to_string(), self.faces.status());
        }
        result
    }

    /// Chehre ki photo album mein (tasveer wali yaad). Rel ('' = nahi bani).
    fn face_to_album(
        &mut self,
        bytes: &[u8],
        name: &str,
        previous: &str,
        memory: Option<&Value>,
    ) -> String {
        let today = start_of_day(self.photos.now_ms());
        self.file_memory.when_ready();
        let Some(store) = self.file_memory.current() else {
            return String::new();
        };
        // Aaj hi ki purani chehre wali photo ho to us ki jagah (ek din, ek photo).
        if !previous.is_empty() && date_from_name(previous) == today {
            self.photos.forget(store, previous);
        }
        let own = memory.filter(|value| value.is_object()).cloned().unwrap_or(json!({}));
        let text = |key: &str| -> String {
            own.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .unwrap_or("")
                .to_string()
        };
        let title = text("title");
        let story = text("story");
        let feeling = text("feeling");
        let mut input = json!({
            "image": Value::Null,
            "title": if title.is_empty() {
                if name.is_empty() { "My face".to_string() } else { format!("{name}'s face") }
            } else {
                title.clone()
            },
            "story": if story.is_empty() {
                format!(
                    "{} own face, taken with the webcam so Fonix knows how {} look{}.",
                    if name.is_empty() { "Their".to_string() } else { format!("{name}'s") },
                    if name.is_empty() { "they" } else { name },
                    if name.is_empty() { "" } else { "s" }
                )
            } else {
                story
            },
            "people": if !title.is_empty() && !name.is_empty() { json!([name]) } else { json!([]) },
            "source": "camera",
        });
        if !feeling.is_empty() {
            if let Value::Object(map) = &mut input {
                map.insert("feeling".to_string(), json!(feeling));
            }
        }
        let saved = self.photos.save(store, &input, bytes);
        if saved.get("ok").and_then(Value::as_bool) != Some(true) {
            return String::new();
        }
        saved
            .get("path")
            .and_then(Value::as_str)
            .map(|path| path.strip_prefix("/memories/").unwrap_or(path).to_string())
            .unwrap_or_default()
    }

    /// Jis photo se chehra seekha — panel ke liye data: URL.
    pub fn face_photo(&mut self, side: Option<usize>) -> Value {
        let file = self.faces.photo_path(SELF);
        if file.as_os_str().is_empty() || !file.exists() {
            return json!({ "ok": false, "text": "No face photo." });
        }
        match fs::read(&file) {
            Ok(bytes) => {
                let thumb = NativeImageCodec.thumbnail(&bytes, side);
                if thumb.ok {
                    json!({ "ok": true, "dataUrl": thumb.data_url })
                } else {
                    json!({ "ok": false, "text": "The face photo could not be read." })
                }
            }
            Err(_) => json!({ "ok": false, "text": "The face photo could not be read." }),
        }
    }

    pub fn identify(&mut self, frames: &Value) -> Value {
        self.faces.identify(frames)
    }

    pub fn forget_face(&mut self) -> Value {
        self.faces.forget(None)
    }

    pub fn rename_face(&mut self, name: &str) -> Value {
        self.faces.rename(SELF, name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_from_accepts_base64_and_data_urls() {
        assert_eq!(bytes_from(&json!("aGVsbG8=")), Some(b"hello".to_vec()));
        assert_eq!(bytes_from(&json!("data:image/png;base64,aGVsbG8=")), Some(b"hello".to_vec()));
        assert_eq!(bytes_from(&json!("!!! not base64")), None);
        assert_eq!(bytes_from(&json!([])), None);
    }
}
