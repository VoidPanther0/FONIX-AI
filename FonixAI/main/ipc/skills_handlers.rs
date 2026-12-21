// Port of FONIX-GEN1/Fonix/main/ipc/skills-handlers.js.

use serde_json::{json, Value};

use crate::services::skills;

pub fn handle(channel: &str, args: &[Value]) -> Option<Value> {
    let payload = args.first().cloned().unwrap_or(Value::Null);
    Some(match channel {
        "skills-get-all" => get_all(),
        "skills-load-content" => load_content(payload),
        "skills-save" => save(payload),
        "skills-delete" => delete(payload),
        "skills-toggle" => toggle(payload),
        "skills-open-folder" => open_folder(payload),
        _ => return None,
    })
}

fn name_from(args: &Value) -> String {
    ["name", "folderName", "skillName"]
        .iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

fn get_all() -> Value {
    let skills: Vec<Value> = skills::list().iter().map(|s| s.to_json()).collect();
    json!({ "success": true, "skills": skills })
}

fn load_content(args: Value) -> Value {
    let raw = name_from(&args);
    let Some(skill) = skills::read_by_any_name(&raw) else {
        return json!({ "error": format!("Skill \"{raw}\" not found") });
    };
    let for_assistant = args.get("forAssistant").and_then(Value::as_bool).unwrap_or(false);
    if for_assistant && !skill.usable {
        let reason = if skill.enabled {
            format!(
                "Skill \"{}\" needs a fix before it can be used: {}",
                skill.name,
                skill.problems.first().cloned().unwrap_or_else(|| "open it in Skills.".to_string())
            )
        } else {
            format!("Skill \"{}\" is turned off in Skills.", skill.name)
        };
        return json!({ "error": reason });
    }
    json!({
        "success": true,
        "content": skill.body.clone(),
        "metadata": {
            "name": skill.name,
            "description": skill.description,
            "whenToUse": skill.when_to_use,
        },
        "files": skill.files,
        "enabled": skill.enabled,
        "usable": skill.usable,
        "problems": skill.problems,
    })
}

fn text(args: &Value, key: &str) -> String {
    args.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn save(args: Value) -> Value {
    let original = {
        let a = text(&args, "originalName");
        if a.is_empty() { text(&args, "folderName") } else { a }
    };
    let input = skills::SaveInput {
        name: text(&args, "name"),
        description: text(&args, "description"),
        when_to_use: text(&args, "whenToUse"),
        body: text(&args, "content"),
        original_name: original,
    };
    match skills::save(input) {
        Ok(skill) => {
            let meta = skill.to_json();
            json!({ "success": true, "skill": meta, "folderName": skill.name })
        }
        Err(e) => json!({ "error": format!("Failed to save skill: {e}") }),
    }
}

fn delete(args: Value) -> Value {
    match skills::remove(&name_from(&args)) {
        Ok(()) => json!({ "success": true }),
        Err(e) => json!({ "error": format!("Failed to delete skill: {e}") }),
    }
}

fn toggle(args: Value) -> Value {
    let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    match skills::set_enabled(&name_from(&args), enabled) {
        Ok(()) => json!({ "success": true }),
        Err(e) => json!({ "error": format!("Failed to toggle skill: {e}") }),
    }
}

fn open_folder(args: Value) -> Value {
    let name = name_from(&args);
    let target = if name.is_empty() {
        skills::skills_dir()
    } else {
        match skills::read_by_any_name(&name) {
            Some(skill) => skill.folder_path.clone(),
            None => return json!({ "error": "That skill could not be found." }),
        }
    };
    let _ = std::fs::create_dir_all(&target);
    let mut cmd = std::process::Command::new("explorer");
    cmd.arg(&target);
    crate::hide_console(&mut cmd);
    match cmd.spawn() {
        Ok(_) => json!({ "success": true }),
        Err(e) => json!({ "error": format!("Failed to open the folder: {e}") }),
    }
}
