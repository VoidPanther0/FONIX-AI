// Port of FONIX-GEN1/Fonix/main/ipc/onboarding-handlers.js.
// The real machine scan lives in the host (FonixAI/main.rs machine_scan).

use serde_json::Value;

pub fn handle(channel: &str) -> Option<Value> {
    (channel == "onboarding:machine-scan").then(crate::machine_scan)
}
