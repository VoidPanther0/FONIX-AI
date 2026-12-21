// Port of FONIX-GEN1/Fonix/main/ipc/app-handlers.js.
//
// The channels with native equivalents are answered by the host dispatcher in
// FonixAI/main.rs: local auth store, paths, startup flags, vault, info panel
// and the updater fallbacks. Account/licence Worker calls are not ported.

use serde_json::Value;

pub fn handle(_channel: &str) -> Option<Value> {
    None
}
