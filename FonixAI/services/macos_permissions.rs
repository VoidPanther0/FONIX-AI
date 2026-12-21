// Port of FONIX-GEN1/Fonix/services/macos-permissions.js.
//
// Reports what the macOS permission bootstrap would prompt for (microphone,
// accessibility, screen recording). Electron's systemPreferences is not
// available here, so no prompt can be triggered and nothing is granted.
// Not ported: the actual TCC prompts.

pub const PREFIX: &str = "[macOS Permissions]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionState {
    Granted,
    Denied,
    NotDetermined,
    /// The check or the prompt cannot run in this host.
    Unavailable,
}

impl PermissionState {
    pub fn as_str(self) -> &'static str {
        match self {
            PermissionState::Granted => "granted",
            PermissionState::Denied => "denied",
            PermissionState::NotDetermined => "not-determined",
            PermissionState::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionsReport {
    pub microphone: PermissionState,
    pub accessibility: PermissionState,
    pub screen_recording: PermissionState,
    /// What the Electron version would have logged.
    pub notes: Vec<String>,
}

/// `None` on Windows/Linux, where the JS bootstrap is a no-op.
pub fn bootstrap_mac_permissions() -> Option<PermissionsReport> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    // shortcut: TCC prompts and trusted-accessibility checks need native
    // APIs; upgrade when a macOS host wires them.
    Some(PermissionsReport {
        microphone: PermissionState::Unavailable,
        accessibility: PermissionState::Unavailable,
        screen_recording: PermissionState::Unavailable,
        notes: vec![
            format!("{PREFIX} Microphone and Screen Recording prompts need native TCC APIs."),
            format!("{PREFIX} Desktop automation (mouse/keyboard/window control) needs Accessibility permission."),
        ],
    })
}
