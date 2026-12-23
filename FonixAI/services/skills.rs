// Port of FONIX-GEN1/Fonix/services/skills/library.js (SkillsLibrary subset).
// One folder per skill: Documents\Fonix Data\skills\custom\<slug>\SKILL.md
// plus .state.json for the on/off switch.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const SKILL_FILE: &str = "SKILL.md";
pub const STATE_FILE: &str = ".state.json";
pub const PLUGIN_NAME: &str = "stonic";
const MAX_NAME_CHARS: usize = 64;
const MAX_SKILL_FILE_BYTES: u64 = 512 * 1024;

pub fn skills_dir() -> PathBuf {
    crate::documents_dir().join("Fonix Data").join("skills").join("custom")
}

/// "Write Weekly Report" -> "write-weekly-report".
// shortcut: accents are dropped as separators, not folded (the JS normalizes NFKD first).
pub fn slugify(text: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for ch in text.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(ch);
        } else {
            pending_dash = true;
        }
    }
    out.truncate(MAX_NAME_CHARS);
    while out.ends_with('-') {
        out.pop();
    }
    out
}

pub struct Skill {
    pub name: String,
    pub description: String,
    pub when_to_use: String,
    pub body: String,
    pub files: Vec<String>,
    pub enabled: bool,
    pub usable: bool,
    pub problems: Vec<String>,
    pub folder_path: PathBuf,
}

impl Skill {
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "whenToUse": self.when_to_use,
            "files": self.files,
            "enabled": self.enabled,
            "usable": self.usable,
            "problems": self.problems,
            "folderPath": self.folder_path.to_string_lossy(),
        })
    }
}

/// Minimal YAML frontmatter reader: `key: value` lines between two --- lines.
pub fn split_frontmatter(text: &str) -> Option<(Vec<(String, String)>, String)> {
    let normalized = text.replace("\r\n", "\n");
    let rest = normalized.strip_prefix("---\n")?;
    let pos = rest.find("\n---")?;
    let block = &rest[..pos];
    let mut body = &rest[pos + 4..];
    body = body.strip_prefix('\n').unwrap_or(body);

    let mut data = Vec::new();
    for line in block.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            let value = value.trim().trim_matches('"').trim_matches('\'').to_string();
            data.push((key.to_string(), value));
        }
    }
    Some((data, body.to_string()))
}

fn field<'a>(data: &'a [(String, String)], key: &str) -> Option<&'a str> {
    data.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

pub fn read(name: &str) -> Option<Skill> {
    let slug = slugify(name);
    if slug.is_empty() {
        return None;
    }
    read_folder(&skills_dir().join(slug))
}

pub fn read_by_any_name(raw: &str) -> Option<Skill> {
    let name = raw.trim().trim_start_matches('/');
    let prefix = format!("{PLUGIN_NAME}:");
    let bare = name.strip_prefix(prefix.as_str()).unwrap_or(name);
    read(bare)
}

fn read_folder(folder: &Path) -> Option<Skill> {
    let text = fs::read_to_string(folder.join(SKILL_FILE)).ok()?;
    let parsed = split_frontmatter(&text);
    let has_frontmatter = parsed.is_some();
    let (data, body) = parsed.unwrap_or_else(|| (Vec::new(), text.clone()));

    let name = folder.file_name()?.to_string_lossy().to_string();
    let description = field(&data, "description").unwrap_or("").to_string();
    let when_to_use = field(&data, "when_to_use").unwrap_or("").to_string();
    let enabled = is_enabled(folder);

    let mut problems = Vec::new();
    if text.len() as u64 > MAX_SKILL_FILE_BYTES {
        problems.push(
            "SKILL.md is over 512 KB. Move long reference material into separate files in the skill folder."
                .to_string(),
        );
    }
    if !has_frontmatter {
        problems.push("SKILL.md needs a settings block at the top (between two --- lines) with a name and a description. Open it and save to add one.".to_string());
    } else if description.trim().is_empty() {
        problems.push("SKILL.md needs a description in its settings block. Open it and save to add one.".to_string());
    }

    Some(Skill {
        usable: enabled && problems.is_empty(),
        name,
        description,
        when_to_use,
        body,
        files: files_in(folder),
        enabled,
        problems,
        folder_path: folder.to_path_buf(),
    })
}

fn is_enabled(folder: &Path) -> bool {
    match fs::read_to_string(folder.join(STATE_FILE)) {
        Ok(raw) => serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v.get("enabled").and_then(Value::as_bool))
            .unwrap_or(true),
        Err(_) => true,
    }
}

fn files_in(folder: &Path) -> Vec<String> {
    let mut out = Vec::new();
    collect_files(folder, folder, &mut out, 0);
    out
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>, depth: usize) {
    if depth > 4 || out.len() >= 200 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == STATE_FILE || name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out, depth + 1);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

pub fn list() -> Vec<Skill> {
    let root = skills_dir();
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out: Vec<Skill> = entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter(|e| e.path().is_dir())
        .filter_map(|e| read_folder(&e.path()))
        .collect();
    out.sort_by_key(|s| s.name.to_lowercase());
    out
}

pub struct SaveInput {
    pub name: String,
    pub description: String,
    pub when_to_use: String,
    pub body: String,
    pub original_name: String,
}

pub fn save(input: SaveInput) -> Result<Skill, String> {
    let slug = slugify(&input.name);
    if slug.is_empty() {
        return Err("A skill needs a name.".to_string());
    }
    let root = skills_dir();
    let folder = root.join(&slug);

    let mut extra: Vec<(String, String)> = Vec::new();
    if !input.original_name.is_empty() {
        let old_folder = root.join(slugify(&input.original_name));
        if let Ok(old) = fs::read_to_string(old_folder.join(SKILL_FILE)) {
            if let Some((data, _)) = split_frontmatter(&old) {
                for (key, value) in data {
                    if matches!(key.as_str(), "name" | "description" | "when_to_use") {
                        continue;
                    }
                    extra.push((key, value));
                }
            }
        }
        if old_folder != folder && old_folder.is_dir() {
            let _ = fs::create_dir_all(&root);
            let _ = fs::rename(&old_folder, &folder);
        }
    }

    fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let rendered = render_skill(&slug, &input.description, &input.when_to_use, &extra, &input.body);
    fs::write(folder.join(SKILL_FILE), rendered).map_err(|e| e.to_string())?;
    read(&slug).ok_or_else(|| "Could not read the saved skill.".to_string())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn render_skill(
    name: &str,
    description: &str,
    when_to_use: &str,
    extra: &[(String, String)],
    body: &str,
) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("name: {name}\n"));
    out.push_str(&format!("description: {}\n", one_line(description)));
    if !when_to_use.trim().is_empty() {
        out.push_str(&format!("when_to_use: {}\n", one_line(when_to_use)));
    }
    for (key, value) in extra {
        out.push_str(&format!("{key}: {value}\n"));
    }
    out.push_str("---\n\n");
    out.push_str(body.trim_end());
    out.push('\n');
    out
}

/// Electron moved the folder to the OS trash; std cannot, so rename it into
/// skills/.trash instead of destroying it.
pub fn remove(name: &str) -> Result<(), String> {
    let skill = read_by_any_name(name).ok_or_else(|| format!("Skill \"{name}\" not found"))?;
    let trash = skills_dir().join(".trash");
    fs::create_dir_all(&trash).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let target = trash.join(format!("{}-{stamp}", skill.name));
    fs::rename(&skill.folder_path, target).map_err(|e| e.to_string())
}

pub fn set_enabled(name: &str, enabled: bool) -> Result<(), String> {
    let skill = read_by_any_name(name).ok_or_else(|| format!("Skill \"{name}\" not found"))?;
    let text = json!({ "enabled": enabled }).to_string();
    fs::write(skill.folder_path.join(STATE_FILE), text).map_err(|e| e.to_string())
}

/// The Claude Code plugin the voice engine loads: a manifest plus `skills/`
/// pointing at the user's skills folder (electron/services/skills/library.js
/// built the same). `names` are the enabled skills the engine may open.
pub fn for_engine() -> Value {
    let dir = skills_dir();
    let _ = fs::create_dir_all(&dir);
    let plugin = crate::data_dir().join("skills-plugin");
    let manifest_dir = plugin.join(".claude-plugin");
    let _ = fs::create_dir_all(&manifest_dir);
    let manifest = manifest_dir.join("plugin.json");
    let text = json!({ "name": PLUGIN_NAME }).to_string();
    if fs::read_to_string(&manifest).ok().as_deref() != Some(text.as_str()) {
        let _ = fs::write(&manifest, &text);
    }
    // One junction instead of copies: a skill saved in the card is on disk for
    // the engine at the next conversation without another move.
    let link = plugin.join("skills");
    if fs::canonicalize(&link).ok() != fs::canonicalize(&dir).ok() {
        if fs::symlink_metadata(&link).is_ok() {
            let _ = fs::remove_dir(&link);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&dir)
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .status();
        }
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&dir, &link);
    }
    let skills = list();
    let names: Vec<String> = skills.iter().filter(|skill| skill.usable).map(|skill| skill.name.clone()).collect();
    json!({
        "plugin": plugin.to_string_lossy(),
        "names": names,
        "version": engine_version(&skills, &names),
        "dir": dir.to_string_lossy(),
    })
}

/// A short fingerprint of what the engine will see; a new value means a fresh
/// Claude Code session for Classic work (work.py compares it).
fn engine_version(skills: &[Skill], names: &[String]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |text: &str| {
        for byte in text.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
    };
    eat(&names.join(","));
    for skill in skills.iter().filter(|skill| names.contains(&skill.name)) {
        eat(&skill.name);
        if let Ok(meta) = fs::metadata(skill.folder_path.join(SKILL_FILE)) {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis())
                .unwrap_or(0);
            eat(&format!("{}:{mtime}", meta.len()));
        }
    }
    format!("{hash:016x}")
}
