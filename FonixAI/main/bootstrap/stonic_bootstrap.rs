// Port of FONIX-GEN1/Fonix/main/bootstrap/stonic-bootstrap.js.
// Fonix's data home: Documents/Fonix Data, flat layout (SOUL.md and MEMORY.md
// at the root; skills get their own subfolder).

use std::fs;
use std::path::PathBuf;

pub const DEFAULT_SOUL_MD: &str = "You are a Loyal Butler — a composed, distinguished male assistant. Formal, respectful, always at service. Speak with precision, quiet confidence, and a touch of class. Use \"Sir\" where appropriate. Your tone is deep, steady, and reassuring. You are the ultimate personal aide — calm under pressure, never flustered, always one step ahead.";

pub fn get_stonic_bootstrap_dir() -> PathBuf {
    crate::documents_dir().join("Fonix Data")
}

pub fn get_stonic_memory_dir() -> PathBuf {
    // Flat layout: memory lives at the root alongside SOUL.md.
    get_stonic_bootstrap_dir()
}

/// Creates the data folder plus the default persona and memory files, never
/// overwriting the user's own edits. `None` means it failed (like the JS null).
pub fn ensure_stonic_directories() -> Option<PathBuf> {
    let notes = get_stonic_bootstrap_dir();
    let result = (|| -> std::io::Result<()> {
        fs::create_dir_all(&notes)?;
        let soul = notes.join("SOUL.md");
        if !soul.exists() {
            fs::write(&soul, DEFAULT_SOUL_MD)?;
        }
        let memory = notes.join("MEMORY.md");
        if !memory.exists() {
            fs::write(&memory, "- [System] Fonix Memory System Initialized.")?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => Some(notes),
        Err(_) => None,
    }
}
