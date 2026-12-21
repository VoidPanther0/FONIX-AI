// Port of FONIX-GEN1/Fonix/main/bootstrap/fonix-migrate.js.
// One-time COPY-MERGE (never move, never overwrite) of data from every earlier
// name this app has used into the Fonix locations, so users keep chats, notes,
// keys, face-lock and memory.
//
//   %APPDATA%\{Fonix, stonic_gen3, Stonic, stonic, Fonix AI, Stonic AI}
//        -> %APPDATA%\Fonix_Gen1   (existing content is kept)
//   Documents\{Stonic Data, Fonix Data}  -> Documents\Fonix Data
//   Documents\{Stonic_Vault}            -> Documents\Fonix_Vault
//
// Runs again whenever a new source folder shows up (per-source marker list).

use std::fs;
use std::path::{Path, PathBuf};

const FINAL_NAME: &str = "Fonix_Gen1";
const MARKER: &str = ".fonix-migrated.json";
const NAMED_SOURCES: &[&str] = &["Fonix", "stonic_gen3", "Stonic", "stonic", "Fonix AI", "Stonic AI"];

pub fn migrate_fonix_data() -> Vec<String> {
    let mut log = Vec::new();
    if let Err(e) = run(&mut log) {
        log.push(format!("migration error: {e}"));
    }
    log
}

fn run(log: &mut Vec<String>) -> std::io::Result<()> {
    let app_data = crate::appdata_dir();
    let documents = crate::documents_dir();
    let user_data = app_data.join(FINAL_NAME);
    fs::create_dir_all(&user_data)?;

    // Documents: merge old names into "Fonix Data" / "Fonix_Vault".
    for (olds, new) in [
        (&["Stonic Data"][..], "Fonix Data"),
        (&["Stonic_Vault"][..], "Fonix_Vault"),
    ] {
        for old in olds {
            let o = documents.join(*old);
            let n = documents.join(new);
            if o.is_dir() && !same(&o, &n) {
                match copy_merge(&o, &n) {
                    Ok(()) => log.push(format!("{old} -> {new}")),
                    Err(e) => log.push(format!("{old} failed: {e}")),
                }
            }
        }    }

    let marker_file = user_data.join(MARKER);
    let mut done: Vec<String> = fs::read_to_string(&marker_file)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|data| data.get("done").and_then(|v| v.as_array()).cloned())
        .map(|items| {
            items
                .iter()
                .filter_map(|x| x.as_str().map(|s| s.to_lowercase()))
                .collect()
        })
        .unwrap_or_default();

    for src in find_sources(&app_data, &user_data) {
        let base = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if done.contains(&base.to_lowercase()) {
            continue;
        }
        match copy_merge(&src, &user_data) {
            Ok(()) => {
                log.push(format!("{base} -> {FINAL_NAME}"));
                done.push(base.to_lowercase());
            }
            Err(e) => log.push(format!("{base} failed: {e}")),
        }
    }

    // Legacy memory-core (userData/memory/<acct>/memory.db) is COPIED to
    // memory-core (the app reads that name); the original is left untouched.
    let legacy = user_data.join("memory");
    let core = user_data.join("memory-core");
    let has_db = legacy.is_dir()
        && fs::read_dir(&legacy)
            .map(|entries| entries.flatten().any(|a| a.path().join("memory.db").exists()))
            .unwrap_or(false);
    if has_db {
        if let Err(e) = copy_merge(&legacy, &core) {
            log.push(format!("memory-core copy failed: {e}"));
        }
    }

    // The JS marker stores an ISO timestamp; epoch millis is enough here.
    let marker = serde_json::json!({ "done": done, "at": crate::now_ms() });
    let _ = fs::write(&marker_file, marker.to_string());
    Ok(())
}

fn find_sources(app_data: &Path, user_data: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(app_data) else {
        return Vec::new();
    };
    let names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    let lower: Vec<(String, String)> = names
        .iter()
        .map(|n| (n.to_lowercase(), n.clone()))
        .collect();

    let mut out: Vec<PathBuf> = Vec::new();
    for wanted in NAMED_SOURCES {
        let wanted = wanted.to_lowercase();
        let Some((_, real)) = lower.iter().find(|(l, _)| *l == wanted) else {
            continue;
        };
        let full = app_data.join(real);
        if full.is_dir() && !same(&full, user_data) && !out.iter().any(|x| same(x, &full)) {
            out.push(full);
        }
    }
    out
}

fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// Recursive copy that keeps existing destination files (fs.cpSync force:false).
fn copy_merge(src: &Path, dest: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dest)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_merge(&entry.path(), &dest.join(entry.file_name()))?;
        }
    } else if !dest.exists() {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(src, dest)?;
    }
    Ok(())
}
