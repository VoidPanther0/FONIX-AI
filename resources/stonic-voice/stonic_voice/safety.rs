//! Hifazat ka pehra: Fonix jo kaam PC par khud karta hai, us se pehle ek nazar.
//!
//! Beta ka dimagh (agent.py) PowerShell chalata hai aur files likhta hai. Har tool
//! call chalne se PEHLE yahan se guzarti hai aur teen mein se ek faisla hota hai:
//!
//!     allow     chalao — delete, install, shutdown, settings, bhejna, sab.
//!     redo      abhi nahi, user ko beech mein laye baghair: model ko sahi shakl batao.
//!     deny      kabhi nahi, user haan bhi kahe — chhoti fehrist.

use std::cell::Cell;
use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::Value;

pub const IS_WINDOWS: bool = cfg!(windows);

pub const SHELL_TOOLS: &[&str] = &["PowerShell", "Bash"];
pub const WRITE_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit"];
pub const READ_TOOLS: &[&str] = &["Read", "Glob", "Grep"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub action: &'static str, // allow | redo | deny
    pub reason: String,
}

pub const ALLOW: Verdict = Verdict {
    action: "allow",
    reason: String::new(),
};

fn deny(why: &str) -> Verdict {
    Verdict {
        action: "deny",
        reason: why.to_string(),
    }
}

fn regex_i(pat: &str) -> Regex {
    Regex::new(&format!("(?i){pat}")).unwrap()
}

// Tasveer wali yaadein (yaadash ka `photo-memory\`): tasveer SIRF app likhti hai
// (remember_photo). Model Read se dekh sakta hai, Write / Edit se kabhi nahi.
pub static IMAGE_FILE: LazyLock<Regex> =
    LazyLock::new(|| regex_i(r"\.(jpe?g|png|webp|gif|bmp|heic)$"));

pub const MEMORY_PICTURE_WHY: &str = "pictures in memory are saved only by Fonix itself (remember_photo); look at one with Read, and write its story in the photo's .md note";

// Chehre ke numbers (visual-memory/faces.js) — %APPDATA%\Stonic AI\Faces.
pub const FACE_PRINTS_WHY: &str = "that folder holds their face prints, which stay on this PC and are never read into a conversation";

static FACE_PRINTS: LazyLock<Regex> = LazyLock::new(|| regex_i(r"\\stonic ai\\faces(\\|$)"));

// ── PowerShell ───────────────────────────────────────────────────────────────

const AT_COMMAND: &str = r#"(?:^|[;|&({\n]\s*|\b(?:cmd(?:\.exe)?\s*/c|powershell(?:\.exe)?|pwsh(?:\.exe)?)\s+(?:-\w+\s+)*["']?\s*)"#;

static DELETE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"{AT_COMMAND}(?:remove-item|rm|ri|del|erase|rd|rmdir|clear-content|clear-recyclebin|remove-itemproperty)(?:[^\w-]|$)|\[system\.io\.(?:file|directory)\]::delete|\.delete\(\s*\)|\bfsutil\s+file\s+setzerodata\b"#
    ))
    .unwrap()
});

static NEVER: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    vec![
        (
            regex_i(r"\b(format-volume|clear-disk|remove-partition|initialize-disk|diskpart|bcdedit|bootrec)\b"),
            "it would wipe or repartition a disk or change how Windows boots",
        ),
        (
            Regex::new(&format!(r#"{AT_COMMAND}format(?:\.com)?\s+[a-z]:"#)).unwrap(),
            "it would format a drive",
        ),
        (
            regex_i(r"\bvssadmin\b.*\bdelete\b|\bcipher\b.*?/w\b|\bwbadmin\b.*\bdelete\b"),
            "it would destroy backups or wipe free space",
        ),
        (
            regex_i(r"\b(mimikatz|lsass|procdump)\b|\breg(?:\.exe)?\s+save\s+hklm\\(sam|security|system)\b"),
            "it reads Windows login secrets",
        ),
        (
            regex_i(r"login data|\\cookies\b|web data|[\\/]\.ssh[\\/]id_|wallet\.dat|key4\.db|logins\.json"),
            "it reads saved passwords, cookies or private keys",
        ),
        (regex_i(r"stonic ai[\\/]+faces\b"), FACE_PRINTS_WHY),
        (
            regex_i(r"\b(iex|invoke-expression)\b|-e(?:nc|ncodedcommand)?\s+[a-z0-9+/=]{20,}|\bdownloadstring\b|\bdownloadfile\b[^\n;]*\.(ps1|bat|cmd|exe)\b|\b(irm|iwr|invoke-restmethod|invoke-webrequest|curl(?:\.exe)?|wget)\b[^\n;]*\|\s*&?\s*(powershell|pwsh|cmd|bash|sh)(?:\.exe)?\b"),
            "it runs code downloaded from the internet or hidden in an encoded command",
        ),
    ]
});

fn slashed(value: &str) -> String {
    if IS_WINDOWS {
        value.to_string()
    } else {
        value.replace('/', "\\")
    }
}

fn home_dir() -> String {
    if let Ok(v) = std::env::var("USERPROFILE") {
        if !v.is_empty() {
            return v;
        }
    }
    if let Ok(v) = std::env::var("HOME") {
        if !v.is_empty() {
            return v;
        }
    }
    let drive = std::env::var("HOMEDRIVE").unwrap_or_default();
    let path = std::env::var("HOMEPATH").unwrap_or_default();
    if !drive.is_empty() || !path.is_empty() {
        return format!("{drive}{path}");
    }
    "~".to_string()
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

fn env_root(key: &str) -> Option<String> {
    let value = match key {
        "systemdrive" => Some(env_or("SystemDrive", "C:")),
        "systemroot" => Some(env_or("SystemRoot", r"C:\Windows")),
        "windir" => Some(env_or("windir", r"C:\Windows")),
        "programfiles" => Some(env_or("ProgramFiles", r"C:\Program Files")),
        "programfiles(x86)" => Some(env_or("ProgramFiles(x86)", r"C:\Program Files (x86)")),
        "programdata" => Some(env_or("ProgramData", r"C:\ProgramData")),
        "userprofile" => Some(home_dir()),
        "appdata" => Some(std::env::var("APPDATA").unwrap_or_default()),
        "localappdata" => Some(std::env::var("LOCALAPPDATA").unwrap_or_default()),
        _ => None,
    };
    value.filter(|v| !v.is_empty())
}

static EXPAND_ENV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$env:([a-z()0-9_]+)|\$\{env:([a-z()0-9_]+)\}").unwrap());

fn expand_env(text: &str) -> String {
    EXPAND_ENV
        .replace_all(text, |caps: &Captures| {
            let key = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map(|m| m.as_str().to_lowercase())
                .unwrap_or_default();
            let raw = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let chosen = env_root(&key).unwrap_or_else(|| raw.to_string());
            slashed(&chosen).to_lowercase()
        })
        .into_owned()
}

static TRAILING_STAR_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\\\*)+$").unwrap());

fn norm(path: &str) -> String {
    let cleaned = path.trim().trim_matches(|c| c == '"' || c == '\'').replace('/', "\\");
    let mut text = expand_env(&cleaned.to_lowercase());
    let home = slashed(&home_dir().to_lowercase());
    for prefix in ["$home", "~"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            if rest.is_empty() || rest.starts_with('\\') {
                text = format!("{home}{rest}");
                break;
            }
        }
    }
    text = TRAILING_STAR_PATH.replace(&text, "").into_owned();
    text.trim_end_matches('\\').to_string()
}

fn lex_normpath(input: &str) -> String {
    if cfg!(windows) {
        let s = input.replace('/', "\\");
        let mut prefix = String::new();
        let mut rest = s.as_str();
        let mut rooted = false;
        if let Some(after) = s.strip_prefix(r"\\") {
            // UNC: \\server\share
            let mut parts = after.splitn(3, '\\');
            let server = parts.next().unwrap_or("");
            let share = parts.next().unwrap_or("");
            prefix = format!(r"\\{server}\{share}");
            rooted = true;
            rest = parts.next().unwrap_or("");
        } else {
            let bytes = s.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                prefix = s[..2].to_string();
                rest = &s[2..];
                if rest.starts_with('\\') {
                    rooted = true;
                    prefix.push('\\');
                }
            } else if s.starts_with('\\') {
                prefix = "\\".to_string();
                rooted = true;
                rest = s.trim_start_matches('\\');
            }
        }
        let mut parts: Vec<&str> = Vec::new();
        for seg in rest.split('\\') {
            match seg {
                "" | "." => {}
                ".." => {
                    if let Some(last) = parts.last() {
                        if *last != ".." {
                            parts.pop();
                        } else if !rooted {
                            parts.push("..");
                        }
                    } else if !rooted {
                        parts.push("..");
                    }
                }
                other => parts.push(other),
            }
        }
        let body = parts.join("\\");
        if prefix.is_empty() {
            if body.is_empty() { ".".to_string() } else { body }
        } else if prefix.ends_with('\\') {
            format!("{prefix}{body}")
        } else if body.is_empty() {
            prefix
        } else {
            format!("{prefix}\\{body}")
        }
    } else {
        let absolute = input.starts_with('/');
        let mut parts: Vec<&str> = Vec::new();
        for seg in input.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    if let Some(last) = parts.last() {
                        if *last != ".." {
                            parts.pop();
                        } else if !absolute {
                            parts.push("..");
                        }
                    } else if !absolute {
                        parts.push("..");
                    }
                }
                other => parts.push(other),
            }
        }
        let body = parts.join("/");
        if absolute {
            format!("/{body}")
        } else if body.is_empty() {
            ".".to_string()
        } else {
            body
        }
    }
}

fn path_is_abs(path: &str) -> bool {
    if cfg!(windows) {
        let b = path.as_bytes();
        if b.is_empty() {
            return false;
        }
        if b[0] == b'/' || b[0] == b'\\' {
            return true;
        }
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
    } else {
        path.starts_with('/')
    }
}

fn abspath(path: &str) -> String {
    let mut joined = if path_is_abs(path) {
        let mut p = path.to_string();
        if cfg!(windows) && !path.starts_with(r"\\") && (path.starts_with('\\') || path.starts_with('/')) {
            if let Ok(cwd) = std::env::current_dir() {
                let cwd_s = cwd.to_string_lossy();
                let b = cwd_s.as_bytes();
                if b.len() >= 2 && b[1] == b':' {
                    p = format!("{}{}", &cwd_s[..2], path);
                }
            }
        }
        p
    } else {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        if cwd.is_empty() {
            return lex_normpath(path);
        }
        if cfg!(windows) {
            format!("{cwd}\\{path}")
        } else {
            format!("{cwd}/{path}")
        }
    };
    joined = lex_normpath(&joined);
    joined
}

fn roots() -> Vec<String> {
    let home = home_dir();
    let drive = env_or("SystemDrive", "C:");
    let mut raw: Vec<String> = vec![
        drive,
        env_or("SystemRoot", r"C:\Windows"),
        env_or("ProgramFiles", r"C:\Program Files"),
        env_or("ProgramFiles(x86)", r"C:\Program Files (x86)"),
        env_or("ProgramData", r"C:\ProgramData"),
    ];
    if let Some(parent) = Path::new(&home).parent() {
        let p = parent.to_string_lossy().to_string();
        if !p.is_empty() {
            raw.push(p);
        }
    }
    raw.push(home.clone());
    raw.push(std::env::var("APPDATA").unwrap_or_default());
    raw.push(std::env::var("LOCALAPPDATA").unwrap_or_default());
    for name in ["Desktop", "Documents", "Downloads", "Pictures", "Videos", "Music", "OneDrive"] {
        raw.push(Path::new(&home).join(name).to_string_lossy().to_string());
    }
    raw.into_iter()
        .filter(|item| !item.is_empty())
        .map(|item| norm(&item))
        .collect()
}

static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""[^"]*"|'[^']*'|\S+"#).unwrap());
static DRIVE_ROOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z]:$").unwrap());

fn wipes_a_root(command: &str) -> bool {
    let roots = roots();
    for statement in command.split(|c| c == ';' || c == '\n' || c == '|') {
        if !DELETE.is_match(statement) {
            continue;
        }
        for token in TOKEN.find_iter(statement) {
            let token = token.as_str();
            let target = norm(token);
            if token.trim_matches(|c| c == '"' || c == '\'') == "/"
                || token.trim_matches(|c| c == '"' || c == '\'') == "\\"
                || roots.contains(&target)
                || DRIVE_ROOT.is_match(&target)
            {
                return true;
            }
        }
    }
    false
}

// ── Apni yaadash: mitana bhi bina poochhe ────────────────────────────────────

const DELETE_CMDLETS: &[&str] = &["remove-item", "rm", "ri", "del", "erase", "rd", "rmdir"];
const DELETE_FLAGS: &[&str] = &[
    "-literalpath",
    "-lp",
    "-path",
    "-force",
    "-recurse",
    "-r",
    "-confirm:$false",
];
const VALUE_FLAGS: &[&str] = &["-erroraction", "-ea"];
static ASSIGN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\$(\w+)\s*=\s*("[^"]*"|'[^']*')$"#).unwrap());
static VAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{(\w+)\}|\$(\w+(?::\w+)?)").unwrap());
static ARG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""[^"]*"|'[^']*'|[^\s,]+"#).unwrap());
static WILDCARD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[*?\[]").unwrap());

fn statements(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote = '\0';
    for ch in text.chars() {
        if quote != '\0' {
            if ch == quote {
                quote = '\0';
            }
        } else if ch == '\'' || ch == '"' {
            quote = ch;
        } else if ch == ';' || ch == '\n' || ch == '\r' {
            out.push(std::mem::take(&mut current));
            continue;
        }
        current.push(ch);
    }
    out.push(current);
    out.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .collect()
}

fn resolve(token: &str, values: &std::collections::HashMap<String, String>) -> Option<String> {
    if token.starts_with('\'') {
        if token.len() < 2 {
            return Some(String::new());
        }
        return Some(token[1..token.len() - 1].to_string());
    }
    let body = if token.starts_with('"') {
        if token.len() < 2 {
            ""
        } else {
            &token[1..token.len() - 1]
        }
    } else {
        token
    };
    let missing = Cell::new(false);
    let filled = VAR
        .replace_all(body, |caps: &Captures| {
            let name = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map(|m| m.as_str().to_lowercase())
                .unwrap_or_default();
            if let Some(v) = values.get(&name) {
                v.clone()
            } else {
                missing.set(true);
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();
    if missing.get() { None } else { Some(filled) }
}

fn delete_targets(
    args: &str,
    values: &std::collections::HashMap<String, String>,
) -> Option<Vec<String>> {
    let mut targets: Vec<String> = Vec::new();
    let mut skip = false;
    for m in ARG.find_iter(args) {
        let token = m.as_str();
        if skip {
            skip = false;
            continue;
        }
        let low = token.to_lowercase();
        if DELETE_FLAGS.contains(&low.as_str()) {
            continue;
        }
        if VALUE_FLAGS.contains(&low.as_str()) {
            skip = true;
            continue;
        }
        if low.starts_with('-') {
            return None;
        }
        if !token.starts_with('\'')
            && !token.starts_with('"')
            && (token.contains('(') || token.contains(')'))
        {
            return None;
        }
        let value = resolve(token, values)?;
        if WILDCARD.is_match(&value) {
            return None;
        }
        targets.push(value);
    }
    if targets.is_empty() { None } else { Some(targets) }
}

// Poori yaadash ya us ka backup / muntaqli ka nishan: kabhi nahi.
pub const MEMORY_BACKUP: &str = "it would delete Fonix's whole memory folder or its backup";

fn memory_redo(memory_dir: &str) -> Verdict {
    let example = ["old-note.md", "other-note.md"]
        .iter()
        .map(|name| format!("'{}'", Path::new(memory_dir).join(name).to_string_lossy()))
        .collect::<Vec<_>>()
        .join(",");
    Verdict {
        action: "redo",
        reason: format!(
            "this delete is in Fonix's memory folder, but in a shape that cannot be checked — and Claude Code itself blocks long delete scripts as a \"system path\". Run the delete again as its own short command that names every file by its full path, for example: Remove-Item -LiteralPath {example} -Force — no loops, Join-Path, wildcards or other steps in it. Write or change notes and MEMORY.md with the Write and Edit tools. Deleting memory files needs no permission from them, so do not ask."
        ),
    }
}

fn inside(path: &str, folder: &str) -> bool {
    path == folder || path.starts_with(&format!("{folder}\\"))
}

fn has_hidden_part(path: &str, root: &str) -> bool {
    if path == root {
        return true;
    }
    if !path.starts_with(root) {
        return false;
    }
    path[root.len()..]
        .split('\\')
        .any(|part| !part.is_empty() && part.starts_with('.'))
}

pub fn review_memory_delete(command: &str, memory_dir: &str) -> Option<Verdict> {
    let text = command;
    if memory_dir.is_empty() || !DELETE.is_match(text) {
        return None;
    }
    let root = norm(&abspath(memory_dir));
    let expanded = expand_env(&text.replace('/', "\\").to_lowercase());
    if !expanded.contains(&root) {
        return None;
    }
    let mut values: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut targets: Vec<String> = Vec::new();
    let mut readable = true;
    for statement in statements(text) {
        if let Some(caps) = ASSIGN.captures(&statement) {
            let value = resolve(caps.get(2).map(|m| m.as_str()).unwrap_or(""), &values);
            if let Some(value) = value {
                values.insert(
                    caps.get(1).map(|m| m.as_str()).unwrap_or("").to_lowercase(),
                    value,
                );
            } else {
                readable = false;
            }
            continue;
        }
        let mut words = statement.splitn(2, char::is_whitespace);
        let first = words.next().unwrap_or("");
        let rest = words.next().unwrap_or("");
        let first_low = first.to_lowercase();
        if !DELETE_CMDLETS.contains(&first_low.as_str()) {
            readable = false;
            continue;
        }
        let found = delete_targets(rest.trim_start(), &values);
        match found {
            Some(found) => targets.extend(found),
            None => readable = false,
        }
    }
    for target in &targets {
        let path = norm(&lex_normpath(target));
        if !path_is_abs(target) || !inside(&path, &root) {
            return None;
        }
        if has_hidden_part(&path, &root) {
            return Some(deny(MEMORY_BACKUP));
        }
    }
    if !readable || targets.is_empty() {
        return Some(memory_redo(memory_dir));
    }
    Some(ALLOW)
}

pub fn review_powershell(command: &str, memory_dir: &str) -> Verdict {
    let text = command;
    for (pattern, why) in NEVER.iter() {
        if pattern.is_match(text) {
            return deny(why);
        }
    }
    if wipes_a_root(text) {
        return deny("it would delete an entire core folder of this PC (a drive, Windows, Program Files or the whole user folder)");
    }
    if let Some(memory) = review_memory_delete(text, memory_dir) {
        return memory;
    }
    ALLOW
}

// ── Files ────────────────────────────────────────────────────────────────────

static SECRET_FILE: LazyLock<Regex> = LazyLock::new(|| {
    regex_i(
        r"\\login data(-journal)?$|\\cookies(-journal)?$|\\web data$|\\\.ssh\\id_[^\\]*$|\\wallet\.dat$|\\key4\.db$|\\logins\.json$|\\voice_beta\.json$|\\\.env(\.[^\\]*)?$|\\credentials(\.json)?$|\.(pem|pfx|p12|kdbx)$",
    )
});

// Mac: wo folder jo macOS ya installed programs ke hain. (/var nahi.)
const MAC_SYSTEM_DIRS: &[&str] = &[
    "/System",
    "/Library",
    "/Applications",
    "/usr",
    "/bin",
    "/sbin",
    "/etc",
    "/private/etc",
    "/opt",
];

// Mac ka Keychain: passwords ka khazana, `.keychain-db` files mein.
static MAC_SECRET_FILE: LazyLock<Regex> =
    LazyLock::new(|| regex_i(r"\\library\\keychains\\|\.keychain(-db)?$"));

fn system_dirs() -> Vec<String> {
    if !IS_WINDOWS {
        return MAC_SYSTEM_DIRS.iter().map(|item| norm(item)).collect();
    }
    let raw = [
        env_or("SystemRoot", r"C:\Windows"),
        env_or("ProgramFiles", r"C:\Program Files"),
        env_or("ProgramFiles(x86)", r"C:\Program Files (x86)"),
    ];
    raw.into_iter()
        .filter(|item| !item.is_empty())
        .map(|item| norm(&item))
        .collect()
}

fn truthy_value(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Null => None,
        Value::Bool(false) => None,
        Value::Bool(true) => Some("True".to_string()),
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) if n.as_f64() == Some(0.0) => None,
        Value::Array(a) if a.is_empty() => None,
        Value::Object(o) if o.is_empty() => None,
        other => Some(other.to_string()),
    }
}

fn input_field<'a>(tool_input: &'a Value, key: &str) -> Option<&'a Value> {
    tool_input.get(key)
}

pub fn review_file(tool_name: &str, tool_input: &Value, memory_dir: &str) -> Verdict {
    let raw = truthy_value(input_field(tool_input, "file_path"))
        .or_else(|| truthy_value(input_field(tool_input, "path")))
        .or_else(|| truthy_value(input_field(tool_input, "notebook_path")))
        .unwrap_or_default();
    let path = if !raw.is_empty() {
        norm(&abspath(&raw))
    } else {
        String::new()
    };
    // Glob ka pattern bhi poora raasta ho sakta hai ("C:\…\Fonix AI\Faces\*.json").
    let pattern = if tool_name == "Glob" || tool_name == "Grep" {
        let p = truthy_value(input_field(tool_input, "pattern")).unwrap_or_default();
        norm(&p)
    } else {
        String::new()
    };
    if !pattern.is_empty() && FACE_PRINTS.is_match(&format!("{pattern}\\")) {
        return deny(FACE_PRINTS_WHY);
    }
    if path.is_empty() {
        return ALLOW;
    }
    let writing = WRITE_TOOLS.contains(&tool_name);
    if FACE_PRINTS.is_match(&path) {
        return deny(FACE_PRINTS_WHY);
    }
    if SECRET_FILE.is_match(&path) || (!IS_WINDOWS && MAC_SECRET_FILE.is_match(&path)) {
        if writing || tool_name == "Read" {
            return deny("that file holds passwords, keys or other secrets");
        }
    }
    if !writing {
        return ALLOW;
    }
    if system_dirs().iter().any(|folder| inside(&path, folder)) {
        if !IS_WINDOWS {
            return deny("that file belongs to macOS or an installed program");
        }
        return deny("that file belongs to Windows or an installed program");
    }
    // Apni yaadash: notes likhna / badalna model ka apna kaam hai.
    let memory_root = if memory_dir.is_empty() {
        String::new()
    } else {
        norm(&abspath(memory_dir))
    };
    if !memory_root.is_empty() && inside(&path, &memory_root) {
        if has_hidden_part(&path, &memory_root) {
            return deny(MEMORY_BACKUP);
        }
        if IMAGE_FILE.is_match(&path) {
            return deny(MEMORY_PICTURE_WHY);
        }
    }
    ALLOW
}

// ── Lambe command: peeche chalen ─────────────────────────────────────────────

static LONG_RUNNING: LazyLock<Regex> = LazyLock::new(|| {
    regex_i(
        r"\b(winget|choco|scoop)(?:\.exe)?\s+(install|upgrade|update|uninstall|import)\b|\bmsiexec\b|\b(pip|pip3|npm|pnpm|yarn)(?:\.exe|\.cmd)?\s+(install|i|ci|add|update)\b|\bpython(?:\.exe)?\s+-m\s+pip\s+install\b|\binstall-(module|package|windowsupdate)\b|\bget-windowsupdate\b|\bgit(?:\.exe)?\s+clone\b|\bstart-bitstransfer\b|\b(invoke-webrequest|iwr|curl(?:\.exe)?|wget)\b[^\n;|]*\s(-outfile|-o|--output|--remote-name)\b|\brobocopy\b|\bxcopy\b|\b(copy-item|move-item|cp|mv|copy|move)\b[^\n;|]*\s-recurse\b|\b(compress|expand)-archive\b|\b7z(?:\.exe)?\s+[ax]\b|\btar(?:\.exe)?\s+-?[cxz]|\bffmpeg\b|\bwait-process\b|\bstart-process\b[^\n;|]*\s-wait\b|\b(sfc|dism|chkdsk|defrag)(?:\.exe)?\s|\brepair-volume\b",
    )
});
static SLEEP: LazyLock<Regex> = LazyLock::new(|| {
    regex_i(r"\bstart-sleep\b(?:\s+-s(?:econds)?)?\s+(\d+)|\bsleep\s+(\d+)\b|\btimeout(?:\.exe)?\s+/t\s+(\d+)")
});
pub const LONG_SLEEP_SECS: u64 = 5;

pub fn runs_long(command: &str) -> bool {
    let text = command;
    if LONG_RUNNING.is_match(text) {
        return true;
    }
    for caps in SLEEP.captures_iter(text) {
        if let Some(first) = caps.get(1) {
            // Negative lookahead only on the start-sleep branch: (?![\d.]*\s*-m)
            let rest = &text[first.end()..];
            let bytes = rest.as_bytes();
            let mut i = 0;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i + 1 < bytes.len() && bytes[i] == b'-' && (bytes[i + 1] == b'm' || bytes[i + 1] == b'M') {
                continue;
            }
        }
        let group = caps
            .get(1)
            .or_else(|| caps.get(2))
            .or_else(|| caps.get(3));
        if let Some(m) = group {
            if m.as_str().parse::<u64>().unwrap_or(0) >= LONG_SLEEP_SECS {
                return true;
            }
        }
    }
    false
}

// ── Screen ke haath (mouse / keyboard) ───────────────────────────────────────

pub const SCREEN_PREFIX: &str = "mcp__computer__";

// ── Darwaza ──────────────────────────────────────────────────────────────────

pub fn review_tool(tool_name: &str, tool_input: Option<&Value>, memory_dir: &str) -> Verdict {
    let empty = Value::Object(serde_json::Map::new());
    let input = tool_input.unwrap_or(&empty);
    if SHELL_TOOLS.contains(&tool_name) {
        let command = truthy_value(input_field(input, "command")).unwrap_or_default();
        return review_powershell(&command, memory_dir);
    }
    if WRITE_TOOLS.contains(&tool_name) || READ_TOOLS.contains(&tool_name) {
        return review_file(tool_name, input, memory_dir);
    }
    ALLOW
}
