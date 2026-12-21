// Port of FONIX-GEN1/Fonix/main/ipc/system-handlers.js.
//
// The native subset already lives in the host dispatcher (FonixAI/main.rs):
// clipboard, file read/search, folder/file pickers, image save, process list
// and kill, window controls, external links, vault and http-fetch.
// The remaining channels fall through to the generic not-implemented error.

use serde_json::Value;

pub fn handle(_channel: &str) -> Option<Value> {
    None
}
