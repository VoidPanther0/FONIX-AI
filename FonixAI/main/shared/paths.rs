// Port of FONIX-GEN1/Fonix/main/shared/paths.js.
// All app-private files keep their Electron names, under the Fonix_Gen1
// user-data folder.

#![allow(dead_code)] // consumed by the ported handlers as they land

use std::path::{Path, PathBuf};

/// resources/: the repo's in development, next to the exe when bundled
/// (Tauri's resource layout). STONIC_RESOURCES_DIR overrides both.
pub fn resources_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("STONIC_RESOURCES_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(bundled) = bundled_resources_dir() {
        return bundled;
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap_or(Path::new("."))
        .join("resources")
}

fn bundled_resources_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("resources");
    dir.is_dir().then_some(dir)
}

/// True when resources/ came from the install rather than the repo checkout.
pub fn is_packaged() -> bool {
    std::env::var_os("STONIC_RESOURCES_DIR").is_some() || bundled_resources_dir().is_some()
}

pub struct Paths {
    user_data: PathBuf,
    documents: PathBuf,
}

impl Paths {
    pub fn new(user_data: PathBuf, documents: PathBuf) -> Self {
        Self { user_data, documents }
    }

    pub fn memory_path(&self) -> PathBuf {
        self.user_data.join("memories.json")
    }
    pub fn user_profile_path(&self) -> PathBuf {
        self.user_data.join("user_profile.json")
    }
    pub fn dashboard_settings_path(&self) -> PathBuf {
        self.user_data.join("dashboard_settings.json")
    }
    pub fn folder_config_path(&self) -> PathBuf {
        self.user_data.join("imported_folders.json")
    }
    pub fn vault_path(&self) -> PathBuf {
        self.documents.join("Fonix_Vault")
    }
    pub fn history_path(&self) -> PathBuf {
        self.user_data.join("history.json")
    }
    pub fn history_settings_path(&self) -> PathBuf {
        self.user_data.join("history_settings.json")
    }
    pub fn contacts_path(&self) -> PathBuf {
        self.user_data.join("contacts.json")
    }
    pub fn notes_path(&self) -> PathBuf {
        self.user_data.join("notes.json")
    }
    pub fn tasks_path(&self) -> PathBuf {
        self.user_data.join("tasks.json")
    }
    pub fn secret_key_path(&self) -> PathBuf {
        self.user_data.join("secret_key.json")
    }
    pub fn groq_key_path(&self) -> PathBuf {
        self.user_data.join("groq_key.json")
    }
    pub fn grok_key_path(&self) -> PathBuf {
        self.user_data.join("grok_key.json")
    }
    pub fn openai_key_path(&self) -> PathBuf {
        self.user_data.join("openai_key.json")
    }
    pub fn openrouter_key_path(&self) -> PathBuf {
        self.user_data.join("openrouter_key.json")
    }
    pub fn nvidia_key_path(&self) -> PathBuf {
        self.user_data.join("nvidia_key.json")
    }
    pub fn gemini_preference_path(&self) -> PathBuf {
        self.user_data.join("gemini_preference.json")
    }
    pub fn voice_assistant_mode_path(&self) -> PathBuf {
        self.user_data.join("voice_assistant_mode.json")
    }
    pub fn voice_provider_path(&self) -> PathBuf {
        self.user_data.join("voice_provider_preference.json")
    }
    pub fn chats_path(&self) -> PathBuf {
        self.user_data.join("chats.json")
    }
    pub fn custom_models_path(&self) -> PathBuf {
        self.user_data.join("custom_models.json")
    }
    pub fn whatsapp_settings_path(&self) -> PathBuf {
        self.user_data.join("whatsapp_settings.json")
    }
    pub fn google_auth_path(&self) -> PathBuf {
        self.user_data.join("google_oauth.json")
    }
}
