// Port of FONIX-GEN1/Fonix/services/key-store.js.
//
// Provider API keys on disk as Windows DPAPI blobs (what Electron safeStorage
// does on Windows):
//
//     { "enc": "stonic-dpapi-v1", "data": "<base64 DPAPI blob>" }
//
// Only this Windows user can open them. Readers never crash: a broken or
// unreadable file means "no key". Gen 2 plain-text files are encrypted on the
// first read.

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

pub const ENC_MARK: &str = "stonic-dpapi-v1";

pub fn encryption_available() -> bool {
    cfg!(windows)
}

/// Whole file as an object, decrypted. `None` when missing or unreadable.
pub fn read_object(file_path: &Path) -> Option<Value> {
    let text = fs::read_to_string(file_path).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    if !parsed.is_object() {
        return None;
    }
    if parsed.get("enc").and_then(Value::as_str) == Some(ENC_MARK) {
        let data = parsed.get("data").and_then(Value::as_str)?;
        if !encryption_available() {
            return None;
        }
        let blob = crate::base64_decode(data)?;
        let plain = win_dpapi::unprotect(&blob)?;
        let text = String::from_utf8(plain).ok()?;
        return serde_json::from_str(&text).ok();
    }
    // Old (Gen 2) plain file: write it back encrypted once.
    if encryption_available() {
        write_object(file_path, &parsed);
    }
    Some(parsed)
}

pub fn write_object(file_path: &Path, data: &Value) {
    let text = serde_json::to_string_pretty(data).unwrap_or_else(|_| "{}".to_string());
    if encryption_available() {
        if let Some(blob) = win_dpapi::protect(text.as_bytes()) {
            let wrapped = json!({ "enc": ENC_MARK, "data": crate::base64_encode(&blob) });
            let _ = fs::write(file_path, wrapped.to_string());
            return;
        }
    }
    let _ = fs::write(file_path, text);
}

/// `{ saved, value }` for the first field present in the file.
/// `saved: true` + `value: null` means the user deliberately cleared it.
pub fn read_key(file_path: &Path, fields: &[&str]) -> Value {
    let Some(data) = read_object(file_path) else {
        return json!({ "saved": false, "value": null });
    };
    for field in fields {
        let Some(value) = data.get(*field) else { continue };
        let value = value.as_str().map(str::trim).filter(|v| !v.is_empty());
        return json!({ "saved": true, "value": value });
    }
    json!({ "saved": false, "value": null })
}

/// Writes some fields, keeps the rest of the file (e.g. primary + backup key).
pub fn write_keys(file_path: &Path, fields: &Value) -> bool {
    let mut current = read_object(file_path).unwrap_or_else(|| json!({}));
    if let Value::Object(map) = &mut current {
        map.insert("updatedAt".to_string(), json!(crate::now_ms() as u64));
        if let Some(incoming) = fields.as_object() {
            for (key, value) in incoming {
                let text = match value {
                    Value::Null => String::new(),
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                map.insert(key.clone(), json!(text.trim()));
            }
        }
    }
    write_object(file_path, &current);
    true
}

#[cfg(windows)]
mod win_dpapi {
    use std::os::raw::{c_int, c_void};

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            description: *const u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> c_int;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            description: *mut *mut u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> c_int;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    fn take(blob: DataBlob) -> Vec<u8> {
        if blob.pb_data.is_null() || blob.cb_data == 0 {
            return Vec::new();
        }
        let out = unsafe { std::slice::from_raw_parts(blob.pb_data, blob.cb_data as usize).to_vec() };
        unsafe {
            LocalFree(blob.pb_data as *mut c_void);
        }
        out
    }

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        let input = DataBlob { cb_data: data.len() as u32, pb_data: data.as_ptr() as *mut u8 };
        let mut output = DataBlob { cb_data: 0, pb_data: std::ptr::null_mut() };
        let ok = unsafe {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                &mut output,
            )
        };
        if ok == 0 {
            return None;
        }
        Some(take(output))
    }

    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        let input = DataBlob { cb_data: data.len() as u32, pb_data: data.as_ptr() as *mut u8 };
        let mut output = DataBlob { cb_data: 0, pb_data: std::ptr::null_mut() };
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                &mut output,
            )
        };
        if ok == 0 {
            return None;
        }
        Some(take(output))
    }
}

#[cfg(not(windows))]
mod win_dpapi {
    pub fn protect(_data: &[u8]) -> Option<Vec<u8>> {
        None
    }
    pub fn unprotect(_data: &[u8]) -> Option<Vec<u8>> {
        None
    }
}
