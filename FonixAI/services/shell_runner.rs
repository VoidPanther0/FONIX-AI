// Port of FONIX-GEN1/Fonix/services/shell-runner.js.
// The pure half of os_exec on Windows: pick cmd or PowerShell, rewrite cmd-style
// environment variables, clean PowerShell noise, tidy output and shape the exec
// result. Spawning the shells and killing their process tree is not ported.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

pub const COMMAND_ENV_VAR: &str = "STONIC_OS_EXEC_COMMAND";
pub const PS_EXIT_PARSE_ERROR: i32 = 97;
pub const PS_EXIT_NOT_FOUND: i32 = 98;
pub const PARSE_ERROR_MARKER: &str = "STONIC_PARSE_ERROR:";
pub const NOT_FOUND_MARKER: &str = "STONIC_NOT_FOUND:";

const MAX_CAPTURE_BYTES: usize = 1024 * 1024;
const EXIT_GRACE_MS: u64 = 250;
const MIN_FALLBACK_BUDGET_MS: u64 = 3000;

/// One line, single quotes only - the command itself travels in an env var.
pub const POWERSHELL_WRAPPER: &str = concat!(
    "$ProgressPreference='SilentlyContinue';",
    "try{[Console]::OutputEncoding=[Text.Encoding]::UTF8}catch{};",
    "$__stonicSrc=[Environment]::GetEnvironmentVariable('STONIC_OS_EXEC_COMMAND');",
    "[Environment]::SetEnvironmentVariable('STONIC_OS_EXEC_COMMAND',$null);",
    "$__stonicTok=$null;",
    "$__stonicErr=$null;",
    "$__stonicAst=[Management.Automation.Language.Parser]::ParseInput($__stonicSrc,[ref]$__stonicTok,[ref]$__stonicErr);",
    "if($__stonicErr.Count -gt 0){[Console]::Error.WriteLine('STONIC_PARSE_ERROR: '+$__stonicErr[0].Message);exit 97};",
    "$__stonicFns=@($__stonicAst.FindAll({param($n)$n -is [Management.Automation.Language.FunctionDefinitionAst]},$true)|ForEach-Object{$_.Name});",
    "$__stonicFirst=$__stonicAst.Find({param($n)$n -is [Management.Automation.Language.CommandAst]},$true);",
    "if($__stonicFirst){$__stonicName=$__stonicFirst.GetCommandName();if($__stonicName -and ($__stonicFns -notcontains $__stonicName) -and -not (Get-Command -Name $__stonicName -ErrorAction SilentlyContinue)){[Console]::Error.WriteLine('STONIC_NOT_FOUND: '+$__stonicName);exit 98}};",
    "$global:LASTEXITCODE=0;",
    "try{& ([scriptblock]::Create($__stonicSrc)) | Out-Default}catch{[Console]::Error.WriteLine($_.Exception.Message);exit 1};",
    "if($global:LASTEXITCODE -is [int] -and $global:LASTEXITCODE -ne 0){exit $global:LASTEXITCODE};",
    "exit 0",
);

const PS_VERBS: &str = "Add|Clear|Close|Compare|Compress|Confirm|Connect|Convert|ConvertFrom|ConvertTo|Copy|Debug|Disable|Disconnect|Dismount|Enable|Enter|Exit|Expand|Export|Find|Format|Get|Grant|Group|Hide|Import|Initialize|Install|Invoke|Join|Limit|Lock|Measure|Merge|Mount|Move|New|Open|Optimize|Out|Pop|Protect|Publish|Push|Read|Receive|Register|Remove|Rename|Repair|Request|Reset|Resize|Resolve|Restart|Restore|Resume|Revoke|Save|Search|Select|Send|Set|Show|Skip|Sort|Split|Start|Step|Stop|Suspend|Switch|Sync|Tee|Test|Trace|Unblock|Undo|Uninstall|Unlock|Unprotect|Unregister|Update|Use|Wait|Watch|Where|Write|ForEach";

const PS_PARAMS: &[&str] = &[
    "ErrorAction", "ExpandProperty", "UseBasicParsing", "Uri", "OutFile", "Recurse", "Filter", "Property",
    "ComObject", "ArgumentList", "WindowStyle", "Credential",
];

const CMD_WORDS: &[&str] = &[
    "dir", "del", "erase", "copy", "move", "ren", "rename", "rd", "rmdir", "md", "mkdir", "type", "start", "cd",
    "chdir",
];

const CMD_ALIAS_WORDS: &[&str] = &["set", "where", "sc", "ver", "vol", "assoc", "ftype", "mklink", "pushd", "popd", "curl"];

fn starts_word_ci(text: &str, word: &str) -> bool {
    text.len() >= word.len()
        && text.is_char_boundary(word.len())
        && text[..word.len()].eq_ignore_ascii_case(word)
        && text[word.len()..].chars().next().map(|c| c.is_whitespace()).unwrap_or(true)
}

fn has_ps_verb(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let verbs: Vec<&str> = PS_VERBS.split('|').collect();
    for (i, byte) in bytes.iter().enumerate() {
        if *byte != b'-' {
            continue;
        }
        let mut start = i;
        while start > 0 && bytes[start - 1].is_ascii_alphabetic() {
            start -= 1;
        }
        if start == i {
            continue;
        }
        let verb = &lower[start..i];
        if !verbs.iter().any(|candidate| candidate.eq_ignore_ascii_case(verb)) {
            continue;
        }
        let before_ok = start == 0 || matches!(bytes[start - 1], b' ' | b'\t' | b'\n' | b'\r' | b'|' | b';' | b'(' | b'{' | b'=' | b'&' | b'!');
        let letters = bytes[i + 1..].iter().take_while(|b| b.is_ascii_alphabetic()).count();
        if before_ok && letters >= 2 {
            return true;
        }
    }
    false
}

pub fn looks_like_powershell(command: &str) -> bool {
    if has_ps_verb(command) {
        return true;
    }
    let bytes = command.as_bytes();
    // $var, $env:X, ${...}, $(...), $_
    for i in 0..bytes.len() {
        if bytes[i] == b'$' {
            if let Some(next) = bytes.get(i + 1) {
                if next.is_ascii_alphabetic() || matches!(next, b'_' | b'?' | b'{' | b'(') {
                    return true;
                }
            }
        }
    }
    // [Math]::Round, [Environment]::...
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' && bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic()) {
            let mut j = i + 2;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'.')) {
                j += 1;
            }
            if bytes.get(j) == Some(&b']') && bytes.get(j + 1) == Some(&b':') && bytes.get(j + 2) == Some(&b':') {
                return true;
            }
        }
        i += 1;
    }
    // whitespace -PowerShellOnlyParam
    for param in PS_PARAMS {
        let needle = format!("-{param}");
        let lower = command.to_ascii_lowercase();
        let needle = needle.to_ascii_lowercase();
        let mut from = 0;
        while let Some(at) = lower[from..].find(&needle) {
            let pos = from + at;
            let preceded_by_space = pos > 0 && lower.as_bytes()[pos - 1].is_ascii_whitespace();
            let end = pos + needle.len();
            let boundary = lower.as_bytes().get(end).map(|b| !(b.is_ascii_alphanumeric() || *b == b'_')).unwrap_or(true);
            if preceded_by_space && boundary {
                return true;
            }
            from = pos + 1;
        }
    }
    false
}

/// %USERPROFILE% -> ${env:USERPROFILE}, but only for names that really exist.
pub fn rewrite_cmd_env_vars(command: &str, env: &HashMap<String, String>) -> String {
    let known: std::collections::HashSet<String> = env.keys().map(|key| key.to_uppercase()).collect();
    let bytes = command.as_bytes();
    let mut out = String::with_capacity(command.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(close) = find_percent_env(bytes, i) {
                let name = &command[i + 1..close];
                if known.contains(&name.to_uppercase()) {
                    out.push_str("${env:");
                    out.push_str(name);
                    out.push('}');
                } else {
                    out.push_str(&command[i..=close]);
                }
                i = close + 1;
                continue;
            }
        }
        let ch = command[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_percent_env(bytes: &[u8], at: usize) -> Option<usize> {
    let first = *bytes.get(at + 1)?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut i = at + 2;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => return Some(i),
            b if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'(' | b')') => i += 1,
            _ => return None,
        }
    }
    None
}

fn has_percent_env(text: &str) -> bool {
    let bytes = text.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'%' && find_percent_env(bytes, i).is_some() {
            return true;
        }
    }
    false
}

fn has_cmd_syntax(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    let trimmed = command.trim_start();
    // %NAME%
    if has_percent_env(&lower) {
        return true;
    }
    // start "" ...
    if trimmed.to_ascii_lowercase().starts_with("start") {
        let rest = trimmed[5..].trim_start();
        if rest.starts_with("\"\"") {
            return true;
        }
    }
    // dir /s /b, del /q, ...
    let first_word = trimmed.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    if CMD_WORDS.contains(&first_word.as_str()) {
        let mut segment = &trimmed[first_word.len()..];
        if let Some(cut) = segment.find(|c| matches!(c, '|' | ';' | '&')) {
            segment = &segment[..cut];
        }
        if has_slash_switch(segment) {
            return true;
        }
    }
    if CMD_ALIAS_WORDS.iter().any(|word| starts_word_ci(trimmed, word)) {
        return true;
    }
    // >nul, 1>nul, 2>nul
    let mut from = 0;
    while let Some(at) = lower[from..].find(">nul") {
        let pos = from + at;
        let after = lower.as_bytes().get(pos + 4).copied();
        if after.map(|b| !(b.is_ascii_alphanumeric() || b == b'_')).unwrap_or(true) {
            return true;
        }
        from = pos + 1;
    }
    // if exist / if not defined / if errorlevel
    let lower_trimmed = trimmed.to_ascii_lowercase();
    if lower_trimmed.starts_with("if") {
        let rest = lower_trimmed[2..].trim_start();
        let rest = rest.strip_prefix("not").map(str::trim_start).unwrap_or(rest);
        if ["exist", "defined", "errorlevel"].iter().any(|word| starts_word_ci(rest, word)) {
            return true;
        }
    }
    // for /f, for %
    if lower_trimmed.starts_with("for") {
        let rest = lower_trimmed[3..].trim_start();
        if rest.starts_with('%') || (rest.starts_with('/') && rest.as_bytes().get(1).is_some_and(|b| b.is_ascii_alphabetic())) {
            return true;
        }
    }
    false
}

fn has_slash_switch(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    for i in 0..bytes.len() {
        if !bytes[i].is_ascii_whitespace() || bytes.get(i + 1) != Some(&b'/') {
            continue;
        }
        let mut j = i + 2;
        let mut count = 0;
        while j < bytes.len() && count < 4 && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'?') {
            j += 1;
            count += 1;
        }
        if count == 0 {
            continue;
        }
        let after = bytes.get(j).copied();
        if after.map(|b| b.is_ascii_whitespace() || b == b':').unwrap_or(true) {
            return true;
        }
    }
    false
}

fn explicit_shell(command: &str, names: &[&str]) -> bool {
    let trimmed = command.trim_start();
    let trimmed = trimmed.strip_prefix('"').unwrap_or(trimmed);
    for name in names {
        if trimmed.len() >= name.len()
            && trimmed.is_char_boundary(name.len())
            && trimmed[..name.len()].eq_ignore_ascii_case(name)
        {
            let mut rest = &trimmed[name.len()..];
            if rest.len() >= 4 && rest.is_char_boundary(4) && rest[..4].eq_ignore_ascii_case(".exe") {
                rest = &rest[4..];
            }
            let rest = rest.strip_prefix('"').unwrap_or(rest);
            return rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace());
        }
    }
    false
}

/// Which shell, and the text that will actually run.
pub fn classify_windows_command(command: &str, env: &HashMap<String, String>) -> Value {
    if explicit_shell(command, &["cmd"]) {
        return json!({ "shell": "cmd", "script": command, "reason": "explicit-cmd" });
    }
    if explicit_shell(command, &["powershell", "pwsh"]) {
        return json!({ "shell": "cmd", "script": command, "reason": "explicit-powershell" });
    }
    if looks_like_powershell(command) {
        return json!({ "shell": "powershell", "script": rewrite_cmd_env_vars(command, env), "reason": "powershell-syntax" });
    }
    if has_cmd_syntax(command) {
        return json!({ "shell": "cmd", "script": command, "reason": "cmd-syntax" });
    }
    json!({ "shell": "powershell", "script": command, "reason": "default" })
}

fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect()
}

fn collapse_newlines(text: &str, keep: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0;
    for ch in text.chars() {
        if ch == '\n' {
            run += 1;
            if run <= keep {
                out.push(ch);
            }
        } else {
            run = 0;
            out.push(ch);
        }
    }
    out
}

fn trim_end_whitespace(line: &str) -> &str {
    line.trim_end()
}

/// Strip PowerShell's CLIXML progress noise and error-record boilerplate.
pub fn clean_powershell_stderr(stderr: &str) -> String {
    if stderr.is_empty() {
        return String::new();
    }
    // #< CLIXML (and the whitespace after it)
    let mut text = String::new();
    let mut rest = stderr;
    while let Some(at) = rest.find("#< CLIXML") {
        text.push_str(&rest[..at]);
        let tail = &rest[at + "#< CLIXML".len()..];
        rest = tail.trim_start();
    }
    text.push_str(rest);
    // <Objs ...> ... </Objs>
    let mut without_objs = String::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("<Objs") {
        without_objs.push_str(&rest[..at]);
        match rest[at..].find("</Objs>") {
            Some(end) => rest = &rest[at + end + "</Objs>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    without_objs.push_str(rest);

    let mut kept = Vec::new();
    for line in split_lines(&without_objs) {
        if at_line_error(line) {
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("+ ") || is_plus_tilde(trimmed) || trimmed == "+" {
            continue;
        }
        if trimmed.starts_with("+ CategoryInfo") || trimmed.starts_with("+ FullyQualifiedErrorId") {
            continue;
        }
        kept.push(trim_end_whitespace(line));
    }
    collapse_newlines(&kept.join("\n"), 2).trim().to_string()
}

fn at_line_error(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("At line:") else { return false };
    let Some((num, rest)) = rest.split_once(" char:") else { return false };
    !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit())
        && rest.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn is_plus_tilde(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix('+') else { return false };
    let rest = rest.trim_start();
    !rest.is_empty() && rest.chars().all(|c| c == '~')
}

/// Drop trailing spaces and the runs of blank lines tables leave behind.
pub fn tidy_output(text: &str) -> String {
    let joined = split_lines(text).iter().map(|line| trim_end_whitespace(line)).collect::<Vec<_>>().join("\n");
    let collapsed = collapse_newlines(&joined, 2);
    collapsed.trim_matches('\n').to_string()
}

/// One-line guidance for the model when the command fails.
pub fn hint_for(text: &str, timed_out: bool, timeout_ms: u64) -> String {
    if timed_out {
        return format!(
            "The command was still running after {}s and was stopped. Narrow it (a smaller folder, -First 20, fewer items) or hand long jobs to an agent.",
            (timeout_ms as f64 / 1000.0).round() as u64
        );
    }
    let lower = text.to_lowercase();
    if lower.contains("is not recognized as the name of a cmdlet")
        || lower.contains("is not recognized as an internal or external command")
        || lower.contains("stonic_not_found")
    {
        return "That program or command name does not exist on this PC. For an installed app use Start-Process with its real name or full .exe path; for a website use Start-Process \"https://...\".".to_string();
    }
    if ["access is denied", "requires elevation", "administrator", "unauthorizedaccess", "permission denied"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return "This needs administrator rights, which this tool does not have. Tell the user; retrying will not help.".to_string();
    }
    let path_problem = lower.contains("cannot find path")
        || lower.contains("could not find a part of the path")
        || lower.contains("could not find the path")
        || lower.contains("the system cannot find the file specified")
        || lower.contains("the system cannot find the path specified")
        || lower.lines().any(|line| line.starts_with("file not found"));
    if path_problem {
        return "The path does not exist. Search for it first (Get-ChildItem -Recurse -Filter ...) and use the exact full path.".to_string();
    }
    String::new()
}

/// The raw process outcome the runner would hand to `to_exec_result`.
#[derive(Clone, Debug, Default)]
pub struct RawRun {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub spawn_error: Option<String>,
    pub setup_error: Option<String>,
    pub shell: String,
    pub fell_back_from: Option<String>,
    pub ps_reason: Option<String>,
    pub timeout_ms: u64,
}

fn strip_ps_marker(reason: &str) -> String {
    let trimmed = reason.trim_start();
    for marker in [PARSE_ERROR_MARKER, NOT_FOUND_MARKER] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            return format!("PowerShell: {}", rest.trim_start());
        }
    }
    reason.to_string()
}

/// The runner's raw result in the old IPC result shape.
pub fn to_exec_result(raw: &RawRun) -> Value {
    let stdout: String = tidy_output(&raw.stdout).chars().take(100_000).collect();
    let mut stderr = if raw.shell == "powershell" {
        clean_powershell_stderr(&raw.stderr)
    } else {
        tidy_output(&raw.stderr)
    };
    if raw.fell_back_from.is_some() && raw.exit_code != Some(0) {
        if let Some(reason) = &raw.ps_reason {
            if !reason.is_empty() {
                let first = strip_ps_marker(reason);
                stderr = [first, stderr].iter().filter(|part| !part.is_empty()).cloned().collect::<Vec<_>>().join("\n");
            }
        }
    }
    let stderr: String = stderr.chars().take(50_000).collect();

    let error: Option<String> = if let Some(setup) = &raw.setup_error {
        Some(setup.clone())
    } else if raw.cancelled {
        Some("Command cancelled by user.".to_string())
    } else if raw.timed_out {
        Some(format!("Command timed out after {}s and was stopped.", (raw.timeout_ms as f64 / 1000.0).round() as u64))
    } else if let Some(spawn) = &raw.spawn_error {
        Some(format!("Could not start {}: {}", raw.shell, spawn))
    } else if raw.exit_code != Some(0) {
        Some(format!("Command failed (exit code {}).", raw.exit_code.map(|code| code.to_string()).unwrap_or_else(|| "null".to_string())))
    } else if raw.shell == "powershell" && stdout.is_empty() && !stderr.is_empty() {
        Some("Command reported an error.".to_string())
    } else {
        None
    };

    let hint = match &error {
        Some(_) => hint_for(&format!("{stderr}\n{stdout}"), raw.timed_out, raw.timeout_ms),
        None => String::new(),
    };

    let mut out = Map::new();
    out.insert("success".into(), json!(error.is_none()));
    out.insert("stdout".into(), json!(stdout));
    out.insert("stderr".into(), json!(stderr));
    if let Some(error) = error {
        out.insert("error".into(), json!(error));
    }
    out.insert("hint".into(), json!(hint));
    out.insert("cancelled".into(), json!(raw.cancelled));
    out.insert("exitCode".into(), json!(raw.exit_code.unwrap_or(-1)));
    out.insert("shell".into(), json!(raw.shell));
    out.insert("fellBack".into(), json!(raw.fell_back_from.is_some()));
    Value::Object(out)
}

fn is_directory(dir: &Path) -> bool {
    dir.is_dir()
}

/// os_exec's real entry point. Spawning shells is not ported: a runnable
/// command reports that honestly, an unusable working directory is still the
/// same setup error the JS returns.
pub fn create_windows_shell_run(command: &str, cwd: Option<&Path>, timeout_ms: u64, env: &HashMap<String, String>) -> Value {
    let plan = classify_windows_command(command, env);
    let shell = plan["shell"].as_str().unwrap_or("powershell").to_string();
    let cwd = cwd.map(Path::to_path_buf).unwrap_or_else(|| std::env::temp_dir());
    // shortcut: the shell child process is not spawned, upgrade when
    // shell-runner gets a process backend.
    let mut raw = RawRun { shell, timeout_ms, ..RawRun::default() };
    if !is_directory(&cwd) {
        raw.setup_error = Some(format!(
            "Working directory does not exist: {}. Omit workingDir or pass a folder that exists.",
            cwd.display()
        ));
    } else {
        raw.spawn_error = Some("shell execution is not available in this build".to_string());
    }
    to_exec_result(&raw)
}

// ── Spawning (the host side of os_exec) ─────────────────────────────────────

/// Cancel handle for one running command: the worker fills in the pid, and
/// `cancel` sets the flag and kills the process tree.
#[derive(Clone, Default)]
pub struct RunControl {
    pub pid: Arc<Mutex<Option<u32>>>,
    pub cancelled: Arc<AtomicBool>,
}

impl RunControl {
    pub fn new() -> Self {
        Self::default()
    }
}

fn home_dir() -> std::path::PathBuf {
    std::env::var_os("USERPROFILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

fn powershell_exe() -> std::path::PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    Path::new(&root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
}

fn cmd_exe() -> String {
    std::env::var("ComSpec").unwrap_or_else(|_| {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
        format!("{root}\\System32\\cmd.exe")
    })
}

/// Kill the shell and everything it started (`taskkill /T /F`).
pub fn kill_tree(pid: u32) {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/pid", &pid.to_string(), "/T", "/F"]);
    crate::hide_console(&mut cmd);
    let _ = cmd.status();
}

pub fn cancel(control: &RunControl) {
    control.cancelled.store(true, Ordering::SeqCst);
    let pid = *control.pid.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pid) = pid {
        kill_tree(pid);
    }
}

fn read_capped<R: Read + Send + 'static>(
    mut reader: R,
    sender: std::sync::mpsc::Sender<(bool, String)>,
    is_stderr: bool,
) {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                // Keep draining after the cap so the child never blocks on a full pipe.
                if buf.len() < MAX_CAPTURE_BYTES {
                    let take = (MAX_CAPTURE_BYTES - buf.len()).min(read);
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
            Err(_) => break,
        }
    }
    let _ = sender.send((is_stderr, String::from_utf8_lossy(&buf).into_owned()));
}

#[allow(clippy::too_many_arguments)]
fn run_process(
    file: &str,
    args: &[&str],
    verbatim_tail: Option<String>,
    env_extra: Option<(&str, &str)>,
    cwd: &Path,
    timeout_ms: u64,
    control: &RunControl,
) -> RawRun {
    let mut cmd = Command::new(file);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(tail) = verbatim_tail {
        // Node's windowsVerbatimArguments: the tail keeps its own quotes.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.raw_arg(tail);
        }
        #[cfg(not(windows))]
        cmd.arg(tail);
    }
    if let Some((key, value)) = env_extra {
        cmd.env(key, value);
    }
    crate::hide_console(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            return RawRun {
                spawn_error: Some(error.to_string()),
                timeout_ms,
                ..RawRun::default()
            };
        }
    };
    let pid = child.id();
    *control.pid.lock().unwrap_or_else(|e| e.into_inner()) = Some(pid);

    let (sender, receiver) = std::sync::mpsc::channel::<(bool, String)>();
    if let Some(stdout) = child.stdout.take() {
        let sender = sender.clone();
        std::thread::spawn(move || read_capped(stdout, sender, false));
    }
    if let Some(stderr) = child.stderr.take() {
        let sender = sender.clone();
        std::thread::spawn(move || read_capped(stderr, sender, true));
    }
    drop(sender);

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1000));
    let mut exit_code: Option<i32> = None;
    let mut timed_out = false;
    loop {
        if control.cancelled.load(Ordering::SeqCst) || Instant::now() >= deadline {
            timed_out = !control.cancelled.load(Ordering::SeqCst);
            kill_tree(pid);
            let _ = child.wait();
            // Electron reports a killed command with a null exit code.
            exit_code = None;
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break,
        }
    }

    // One short grace period after exit, then give up on pipes a grandchild may
    // still hold open (Electron's EXIT_GRACE_MS behavior).
    let mut stdout = String::new();
    let mut stderr = String::new();
    let grace = Instant::now() + Duration::from_millis(EXIT_GRACE_MS);
    let mut pending = 2;
    while pending > 0 {
        let left = grace.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match receiver.recv_timeout(left) {
            Ok((is_stderr, text)) => {
                if is_stderr {
                    stderr = text;
                } else {
                    stdout = text;
                }
                pending -= 1;
            }
            Err(_) => break,
        }
    }

    RawRun {
        stdout,
        stderr,
        exit_code,
        timed_out,
        cancelled: control.cancelled.load(Ordering::SeqCst),
        spawn_error: None,
        setup_error: None,
        shell: String::new(),
        fell_back_from: None,
        ps_reason: None,
        timeout_ms,
    }
}

fn run_in_shell(shell: &str, script: &str, cwd: &Path, timeout_ms: u64, control: &RunControl) -> RawRun {
    if shell == "powershell" {
        let exe = powershell_exe();
        let args = [
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            POWERSHELL_WRAPPER,
        ];
        run_process(
            &exe.to_string_lossy(),
            &args,
            None,
            Some((COMMAND_ENV_VAR, script)),
            cwd,
            timeout_ms,
            control,
        )
    } else {
        run_process(
            &cmd_exe(),
            &["/d", "/s", "/c"],
            Some(format!("\"{script}\"")),
            None,
            cwd,
            timeout_ms,
            control,
        )
    }
}

/// Runs one command to completion: classify the shell, spawn it, fall back to
/// cmd when PowerShell stopped before running anything, then shape the result
/// like the old IPC handler (`to_exec_result`).
pub fn run_windows_command(command: &str, cwd: Option<&Path>, timeout_ms: u64, control: &RunControl) -> Value {
    let env: HashMap<String, String> = std::env::vars().collect();
    let plan = classify_windows_command(command, &env);
    let shell = plan["shell"].as_str().unwrap_or("powershell").to_string();
    let script = plan["script"].as_str().unwrap_or(command).to_string();
    let cwd = cwd.map(Path::to_path_buf).unwrap_or_else(home_dir);
    let started = Instant::now();
    let remaining =
        || timeout_ms.saturating_sub(started.elapsed().as_millis() as u64).max(1000);

    let mut raw = if !cwd.is_dir() {
        RawRun {
            shell: shell.clone(),
            timeout_ms,
            setup_error: Some(format!(
                "Working directory does not exist: {}. Omit workingDir or pass a folder that exists.",
                cwd.display()
            )),
            ..RawRun::default()
        }
    } else {
        run_in_shell(&shell, &script, &cwd, remaining(), control)
    };
    raw.shell = shell.clone();
    raw.timeout_ms = timeout_ms;

    let mut fell_back_from = None;
    let mut ps_reason = None;
    if shell == "powershell" && !raw.timed_out && !raw.cancelled {
        let stopped_before_running =
            matches!(raw.exit_code, Some(PS_EXIT_PARSE_ERROR) | Some(PS_EXIT_NOT_FOUND));
        let is_our_marker =
            raw.stderr.contains(PARSE_ERROR_MARKER) || raw.stderr.contains(NOT_FOUND_MARKER);
        if stopped_before_running && is_our_marker && remaining() >= MIN_FALLBACK_BUDGET_MS {
            ps_reason = Some(clean_powershell_stderr(&raw.stderr));
            let mut cmd_raw = run_in_shell("cmd", command, &cwd, remaining(), control);
            cmd_raw.shell = "cmd".to_string();
            cmd_raw.timeout_ms = timeout_ms;
            fell_back_from = Some("powershell".to_string());
            raw = cmd_raw;
        }
    }
    raw.fell_back_from = fell_back_from;
    raw.ps_reason = ps_reason;
    to_exec_result(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> HashMap<String, String> {
        let mut env = HashMap::new();
        env.insert("USERPROFILE".into(), "C:\\Users\\me".into());
        env
    }

    #[test]
    fn classifies_powershell_and_cmd_syntax() {
        assert_eq!(classify_windows_command("Get-ChildItem", &env())["shell"], "powershell");
        assert_eq!(classify_windows_command("$env:PATH", &env())["shell"], "powershell");
        assert_eq!(classify_windows_command("[Math]::Round(1.5)", &env())["shell"], "powershell");
        assert_eq!(classify_windows_command("echo hello", &env())["shell"], "powershell");
        assert_eq!(classify_windows_command("%USERPROFILE%", &env())["shell"], "cmd");
        assert_eq!(classify_windows_command("dir /s /b", &env())["shell"], "cmd");
        assert_eq!(classify_windows_command("sc query", &env())["shell"], "cmd");
        assert_eq!(classify_windows_command("start \"\" https://example.com", &env())["shell"], "cmd");
        assert_eq!(classify_windows_command("powershell -Command \"Get-Date\"", &env())["shell"], "cmd");
        assert_eq!(classify_windows_command("cmd /c dir", &env())["shell"], "cmd");
    }

    #[test]
    fn known_env_vars_are_rewritten() {
        assert_eq!(rewrite_cmd_env_vars("echo %USERPROFILE%", &env()), "echo ${env:USERPROFILE}");
        assert_eq!(rewrite_cmd_env_vars("echo %NOPE%", &env()), "echo %NOPE%");
        assert_eq!(rewrite_cmd_env_vars("50% done", &env()), "50% done");
    }

    #[test]
    fn powershell_stderr_loses_clixml_and_error_boilerplate() {
        let noisy = "#< CLIXML\r\n<Objs Version=\"1.1.0.1\"><S S=\"error\">red</S></Objs>\r\nGet-Item : cannot find path 'C:\\nope'.\r\nAt line:1 char:1\r\n+ Get-Item C:\\nope\r\n+ ~~~~~~~~~~~~~~~\r\n    + CategoryInfo          : ObjectNotFound: (C:\\nope:String) [Get-Item], ItemNotFoundException\r\n    + FullyQualifiedErrorId : PathNotFound,Microsoft.PowerShell.Commands.GetItemCommand\r\n";
        let cleaned = clean_powershell_stderr(noisy);
        assert!(!cleaned.contains("CLIXML"));
        assert!(!cleaned.contains("CategoryInfo"));
        assert!(!cleaned.contains("At line"));
        assert!(cleaned.contains("cannot find path"));
    }

    #[test]
    fn tidy_output_trims_table_padding() {
        let text = "Name   \r\n----   \r\nfoo    \r\n\r\n\r\n\r\nbar   ";
        assert_eq!(tidy_output(text), "Name\n----\nfoo\n\nbar");
    }

    #[test]
    fn hints_cover_timeout_and_missing_program() {
        assert!(hint_for("", true, 30_000).contains("30s"));
        assert!(hint_for("'foo' is not recognized as the name of a cmdlet", false, 1000).contains("does not exist"));
        assert!(hint_for("Access is denied", false, 1000).contains("administrator"));
        assert_eq!(hint_for("everything fine", false, 1000), "");
    }

    #[test]
    fn exec_result_matches_the_old_shape() {
        let raw = RawRun {
            stdout: "hello   \n".into(),
            stderr: String::new(),
            exit_code: Some(0),
            shell: "powershell".into(),
            timeout_ms: 30_000,
            ..RawRun::default()
        };
        let result = to_exec_result(&raw);
        assert_eq!(result["success"], true);
        assert_eq!(result["stdout"], "hello");
        assert_eq!(result["exitCode"], 0);
        assert!(result.get("error").is_none());

        let failed = to_exec_result(&RawRun {
            stderr: "Get-Item : cannot find path 'C:\\nope'.\n".into(),
            exit_code: Some(1),
            shell: "powershell".into(),
            timeout_ms: 30_000,
            ..RawRun::default()
        });
        assert_eq!(failed["success"], false);
        assert!(failed["error"].as_str().unwrap_or("").contains("exit code 1"));
        assert!(failed["hint"].as_str().unwrap_or("").contains("path does not exist"));
    }

    #[test]
    fn shell_run_reports_unavailable_but_checks_the_folder() {
        let missing = create_windows_shell_run("echo hi", Some(Path::new("C:\\definitely-missing-fonix")), 5000, &env());
        assert!(missing["error"].as_str().unwrap_or("").contains("Working directory does not exist"));
        let runnable = create_windows_shell_run("Get-Date", Some(&std::env::temp_dir()), 5000, &env());
        assert_eq!(runnable["success"], false);
        assert_eq!(runnable["shell"], "powershell");
        assert!(runnable["error"].as_str().unwrap_or("").contains("not available"));
    }

    #[test]
    fn wrapper_reads_the_command_from_the_environment() {
        assert!(POWERSHELL_WRAPPER.contains(COMMAND_ENV_VAR));
        assert!(POWERSHELL_WRAPPER.contains("Out-Default"));
    }
}
