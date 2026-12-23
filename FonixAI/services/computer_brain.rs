// One native "computer brain" step: task + screenshot -> one planned action.
//
// JSON shapes
// -----------
// plan_step posts an OpenAI-compatible chat/completions request:
//   { "model": "...", "temperature": 0,
//     "messages": [
//       { "role": "system", "content": "<one-JSON-action instructions>" },
//       { "role": "user", "content": [
//           { "type": "text", "text": "Task: ... Step 3/20 ... Previous steps: ..." },
//           { "type": "image_url", "image_url": { "url": "data:image/jpeg;base64,..." } } ] } ] }
// and returns the assistant's raw text. The model is asked for exactly one
// JSON object, e.g. { "action": "click", "x": 10, "y": 20 }.
//
// Action vocabulary accepted by parse_action (aliases in parentheses):
//   click (left_click, mouse_click, single_click)   { x, y }  -> Click
//   double_click (doubleclick)                     { x, y }  -> DoubleClick
//   right_click (rightclick)                       { x, y }  -> RightClick
//   type (type_text, write, input_text, paste)     { text }  -> Type
//   key (key_press, press, hotkey, shortcut)       { key }   -> Key
//   scroll (scroll_up, scroll_down, wheel)         { delta } -> Scroll
//   wait (sleep, pause)                           { ms }    -> Wait
//   done (finish, complete, stop)                 { summary } -> Done
//   fail (give_up, error, abort) / unknown name   { reason } -> Fail
// The action name may live under "action", "name", "type", "tool" or
// "command". Coordinates are x/y or [x, y] under "coordinate"/"coordinates"/
// "position"/"point"/"target"/"location". The reply may be a bare object, a
// ```json fence``` or JSON embedded in prose.
//
// execute() result:
//   { "ok": true,  "result": "Mouse left click" }   input actions
//   { "ok": false, "error": "..." }                  input action failed
//   { "ok": true,  "result": "..." }                 type / key via SendInput
//   { "ok": true,  "waited_ms": 500 }                wait (capped at 5000)
//   { "ok": true,  "done": true, "summary": "..." }  done
//   { "ok": false, "failed": true, "reason": "..." } fail
//
// step() result:
//   { "ok": bool, "action": "click(10, 20)", "executed": {...}, "reply": "..." }
//   { "ok": false, "action": null, "executed": null, "reply": null|"...",
//     "error": "..." }                                  plan or parse failed
//
// run_task() emits the sidecar's event shapes, without an "id" (the host adds
// the task id when it forwards them to the renderer):
//   { "event": "step", "step": 3, "max_steps": 20, "thought": "<reply>",
//     "action": "click(10, 20)" }
//   { "event": "task_done", "status": "done" | "failed" | "stopped" | "max_steps",
//     "steps": 3, "summary": "..." }
//
// The model's coordinates are in the screenshot's space; execute() scales them
// back to physical pixels (the screenshot is at most 1280 px wide).

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::desktop_manager;

/// Where the planner request goes: the sidecar config's apiUrl.
#[derive(Clone, Debug)]
pub struct BrainConfig {
    pub api_url: String,
    pub api_key: String,
    pub model: String,
}

/// Everything one planning step needs.
pub struct StepInput<'a> {
    pub task: &'a str,
    pub screenshot_jpeg_base64: &'a str,
    pub step: u32,
    pub max_steps: u32,
    pub history: &'a [String],
}

/// One action the model can ask for. `Fail` also carries unknown names.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Click { x: i32, y: i32 },
    DoubleClick { x: i32, y: i32 },
    RightClick { x: i32, y: i32 },
    Type { text: String },
    Key { key: String },
    Scroll { delta: i32 },
    Wait { ms: u64 },
    Done { summary: String },
    Fail { reason: String },
}

const SYSTEM_PROMPT: &str = "You control a Windows desktop from screenshots. Reply with exactly one JSON object and nothing else, like {\"action\":\"click\",\"x\":120,\"y\":340}. Actions: click, double_click, right_click (x,y); type (text); key (key, e.g. \"enter\" or \"ctrl+c\"); scroll (delta, positive = up); wait (ms); done (summary); fail (reason). Coordinates are screenshot pixels. Do one small action per step.";

// ── Planning ──────────────────────────────────────────────────────────────

/// POST one chat/completions request and return the assistant's raw text.
pub fn plan_step(config: &BrainConfig, input: &StepInput) -> Result<String, String> {
    let url = endpoint(&config.api_url);
    let history = if input.history.is_empty() { "(none)".to_string() } else { input.history.join("\n") };
    let user_text = format!(
        "Task: {}\nStep {}/{}.\nPrevious steps:\n{}\nLook at the screenshot and choose the next single action.",
        input.task, input.step, input.max_steps, history
    );
    let body = json!({
        "model": config.model.clone(),
        "temperature": 0,
        "messages": [
            { "role": "system", "content": SYSTEM_PROMPT },
            { "role": "user", "content": [
                { "type": "text", "text": user_text },
                { "type": "image_url", "image_url": {
                    "url": format!("data:image/jpeg;base64,{}", input.screenshot_jpeg_base64)
                } }
            ] }
        ]
    });
    let body = serde_json::to_string(&body).map_err(|e| format!("brain request: {e}"))?;

    let mut cmd = Command::new("curl.exe");
    cmd.args(["-sS", "-L", "--max-time", "120", "-X", "POST", "-H", "Content-Type: application/json"]);
    if !config.api_key.is_empty() {
        cmd.arg("-H").arg(format!("Authorization: Bearer {}", config.api_key));
    }
    // The body carries a full screenshot: Windows caps the command line, so it
    // goes through stdin (same as voice_beta_handlers).
    cmd.arg("--data-binary").arg("@-").arg(&url);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(body.as_bytes()).map_err(|e| format!("curl: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(format!("curl: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let data: Value = serde_json::from_str(&text).map_err(|_| format!("brain: not JSON: {}", snippet(&text)))?;
    if let Some(error) = data.get("error") {
        return Err(format!("brain: {error}"));
    }
    data.get("choices")
        .and_then(|choices| choices.get(0))
        .and_then(|choice| choice.get("message"))
        .and_then(message_text)
        .ok_or_else(|| format!("brain: no message content: {}", snippet(&text)))
}

/// `apiUrl` is a base URL unless it already names the completions route.
fn endpoint(api_url: &str) -> String {
    let base = api_url.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

/// OpenAI content is a string, or an array of text parts on some gateways.
fn message_text(message: &Value) -> Option<String> {
    match message.get("content") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Array(parts)) => {
            let joined = parts
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("");
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

fn snippet(text: &str) -> String {
    text.trim().chars().take(300).collect()
}

// ── Parsing ───────────────────────────────────────────────────────────────

/// The reply's JSON object: bare, fenced, or embedded in prose.
fn json_object(reply: &str) -> Option<Map<String, Value>> {
    if let Ok(Value::Object(object)) = serde_json::from_str(reply.trim()) {
        return Some(object);
    }
    let start = reply.find('{')?;
    let end = reply.rfind('}')?;
    if end <= start {
        return None;
    }
    match serde_json::from_str::<Value>(&reply[start..=end]) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    }
}

fn field<'a>(object: &'a Map<String, Value>, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|name| object.get(*name))
}

fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn string_field(object: &Map<String, Value>, names: &[&str]) -> Option<String> {
    match field(object, names)? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Array(items) => Some(items.iter().filter_map(|item| item.as_str()).collect::<Vec<_>>().join("+")),
        _ => None,
    }
}

/// x/y, or [x, y] / { x, y } under a common point field.
fn point(object: &Map<String, Value>) -> Option<(i32, i32)> {
    if let (Some(x), Some(y)) = (field(object, &["x"]).and_then(as_number), field(object, &["y"]).and_then(as_number)) {
        return Some((x as i32, y as i32));
    }
    for name in ["coordinate", "coordinates", "position", "point", "target", "location"] {
        match object.get(name) {
            Some(Value::Array(items)) => {
                if let (Some(x), Some(y)) = (items.first().and_then(as_number), items.get(1).and_then(as_number)) {
                    return Some((x as i32, y as i32));
                }
            }
            Some(Value::Object(nested)) => {
                if let (Some(x), Some(y)) = (field(nested, &["x"]).and_then(as_number), field(nested, &["y"]).and_then(as_number)) {
                    return Some((x as i32, y as i32));
                }
            }
            _ => {}
        }
    }
    None
}

/// One action from the model's reply; unknown names become `Fail`.
pub fn parse_action(reply: &str) -> Result<Action, String> {
    let object = json_object(reply).ok_or("reply contains no JSON object")?;
    let raw_name = string_field(&object, &["action", "name", "type", "tool", "command"]).ok_or("action field missing")?;
    let name = raw_name.trim().to_ascii_lowercase().replace(['-', ' '], "_");

    Ok(match name.as_str() {
        "click" | "left_click" | "mouse_click" | "single_click" => {
            let (x, y) = point(&object).ok_or("click needs x,y coordinates")?;
            Action::Click { x, y }
        }
        "double_click" | "doubleclick" => {
            let (x, y) = point(&object).ok_or("double_click needs x,y coordinates")?;
            Action::DoubleClick { x, y }
        }
        "right_click" | "rightclick" => {
            let (x, y) = point(&object).ok_or("right_click needs x,y coordinates")?;
            Action::RightClick { x, y }
        }
        "type" | "type_text" | "write" | "input_text" | "paste" => {
            let text = string_field(&object, &["text", "content", "value", "input"]).ok_or("type needs text")?;
            Action::Type { text }
        }
        "key" | "key_press" | "press" | "hotkey" | "shortcut" => {
            let key = string_field(&object, &["key", "keys", "shortcut", "text"]).ok_or("key needs a key name")?;
            Action::Key { key }
        }
        "scroll" | "scroll_up" | "scroll_down" | "wheel" => {
            let delta = field(&object, &["delta", "deltaY", "amount", "notches"])
                .and_then(as_number)
                .map(|n| n as i32)
                .unwrap_or(match name.as_str() {
                    "scroll_down" => -3,
                    _ => 3,
                });
            Action::Scroll { delta }
        }
        "wait" | "sleep" | "pause" => {
            let ms = field(&object, &["ms", "milliseconds", "duration_ms"])
                .and_then(as_number)
                .or_else(|| field(&object, &["seconds"]).and_then(as_number).map(|s| s * 1000.0))
                .unwrap_or(500.0);
            Action::Wait { ms: ms.max(0.0) as u64 }
        }
        "done" | "finish" | "complete" | "stop" => Action::Done {
            summary: string_field(&object, &["summary", "message", "text", "reason"]).unwrap_or_else(|| "done".to_string()),
        },
        "fail" | "give_up" | "error" | "abort" => Action::Fail {
            reason: string_field(&object, &["reason", "error", "message", "text"]).unwrap_or_else(|| "failed".to_string()),
        },
        other => Action::Fail { reason: format!("unknown action: {other}") },
    })
}

// ── Execution ────────────────────────────────────────────────────────────

/// Run one action through the desktop port; never panics on a bad action.
pub fn execute(action: &Action) -> Value {
    match action {
        Action::Click { x, y } => click(*x, *y, "left"),
        Action::DoubleClick { x, y } => {
            let first = click(*x, *y, "left");
            if first.get("ok").and_then(Value::as_bool) == Some(true) {
                std::thread::sleep(Duration::from_millis(80));
                click(*x, *y, "left")
            } else {
                first
            }
        }
        Action::RightClick { x, y } => click(*x, *y, "right"),
        Action::Type { text } => from_input(desktop_manager::type_text(&json!({ "text": text }))),
        Action::Key { key } => from_input(desktop_manager::key_press(&json!({ "key": key }))),
        Action::Scroll { delta } => from_input(desktop_manager::scroll(&json!({ "deltaY": delta }))),
        Action::Wait { ms } => {
            let ms = (*ms).min(5000);
            std::thread::sleep(Duration::from_millis(ms));
            json!({ "ok": true, "waited_ms": ms })
        }
        Action::Done { summary } => json!({ "ok": true, "done": true, "summary": summary }),
        Action::Fail { reason } => json!({ "ok": false, "failed": true, "reason": reason }),
    }
}

fn click(x: i32, y: i32, button: &str) -> Value {
    let (x, y) = scale_point(x, y);
    from_input(desktop_manager::mouse_click(&json!({ "x": x, "y": y, "button": button })))
}

/// The screenshot is at most 1280 px wide (desktop_manager rescales it), so the
/// model's pixels are in that smaller space while the mouse is physical pixels.
fn scale_point(x: i32, y: i32) -> (i32, i32) {
    let size = desktop_manager::get_screen_size();
    let width = size.get("width").and_then(Value::as_u64).unwrap_or(0) as f64;
    let sent = width.min(1280.0);
    if sent <= 0.0 {
        return (x, y);
    }
    let scale = width / sent;
    ((x as f64 * scale).round() as i32, (y as f64 * scale).round() as i32)
}

/// desktop_manager answers `{ success, result | error }`; normalize it.
fn from_input(result: Value) -> Value {
    if result.get("success").and_then(Value::as_bool).unwrap_or(false) {
        json!({ "ok": true, "result": result.get("result").cloned().unwrap_or(Value::Null) })
    } else {
        json!({ "ok": false, "error": result.get("error").cloned().unwrap_or_else(|| json!("input failed")) })
    }
}

fn describe(action: &Action) -> String {
    match action {
        Action::Click { x, y } => format!("click({x}, {y})"),
        Action::DoubleClick { x, y } => format!("double_click({x}, {y})"),
        Action::RightClick { x, y } => format!("right_click({x}, {y})"),
        Action::Type { text } => format!("type({} chars)", text.chars().count()),
        Action::Key { key } => format!("key({key})"),
        Action::Scroll { delta } => format!("scroll({delta})"),
        Action::Wait { ms } => format!("wait({ms})"),
        Action::Done { summary } => format!("done({summary})"),
        Action::Fail { reason } => format!("fail({reason})"),
    }
}

// ── Step ─────────────────────────────────────────────────────────────────

/// Plan, parse, execute: the whole brain step in one call.
pub fn step(config: &BrainConfig, input: &StepInput) -> Value {
    let reply = match plan_step(config, input) {
        Ok(reply) => reply,
        Err(error) => {
            return json!({ "ok": false, "action": null, "executed": null, "reply": null, "error": error });
        }
    };
    let action = match parse_action(&reply) {
        Ok(action) => action,
        Err(error) => {
            return json!({ "ok": false, "action": null, "executed": null, "reply": reply, "error": error });
        }
    };
    let executed = execute(&action);
    let ok = executed.get("ok").and_then(Value::as_bool).unwrap_or(true);
    json!({ "ok": ok, "action": describe(&action), "executed": executed, "reply": reply })
}

// ── Loop ─────────────────────────────────────────────────────────────────

const HISTORY_LIMIT: usize = 20;

fn task_done(emit: &mut dyn FnMut(Value), status: &str, steps: u32, summary: &str) {
    emit(json!({ "event": "task_done", "status": status, "steps": steps, "summary": summary }));
}

fn clip(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

/// Screenshot, plan, execute, until done, failed, stopped or out of steps.
/// Events go to `emit`; `stop` is checked between steps.
pub fn run_task(config: &BrainConfig, task: &str, max_steps: u32, stop: &AtomicBool, emit: &mut dyn FnMut(Value)) {
    let mut history: Vec<String> = Vec::new();
    for step_number in 1..=max_steps {
        if stop.load(Ordering::SeqCst) {
            task_done(emit, "stopped", step_number - 1, "stopped");
            return;
        }

        let shot = desktop_manager::screenshot(&json!({}));
        let data = shot.get("data").and_then(Value::as_str);
        let success = shot.get("success").and_then(Value::as_bool).unwrap_or(false);
        let Some(screenshot) = data.filter(|_| success) else {
            let error = shot.get("error").and_then(Value::as_str).unwrap_or("screenshot failed");
            task_done(emit, "failed", step_number - 1, error);
            return;
        };

        let input = StepInput { task, screenshot_jpeg_base64: screenshot, step: step_number, max_steps, history: &history };
        let outcome = step(config, &input);

        let reply = outcome.get("reply").and_then(Value::as_str).unwrap_or("").to_string();
        let action = outcome.get("action").cloned().unwrap_or(Value::Null);
        let action_text = action.as_str().unwrap_or("?").to_string();
        history.push(format!("{step_number}. {action_text} -> {}", clip(&reply, 200)));
        if history.len() > HISTORY_LIMIT {
            history.remove(0);
        }
        emit(json!({
            "event": "step", "step": step_number, "max_steps": max_steps,
            "thought": reply, "action": action,
        }));

        // The whole step was planned and run: stop now rather than next step.
        if stop.load(Ordering::SeqCst) {
            task_done(emit, "stopped", step_number, "stopped");
            return;
        }

        let executed = outcome.get("executed").cloned().unwrap_or(Value::Null);
        if executed.get("done").and_then(Value::as_bool) == Some(true) {
            let summary = executed.get("summary").and_then(Value::as_str).unwrap_or("done");
            task_done(emit, "done", step_number, summary);
            return;
        }
        let failed = executed.get("failed").and_then(Value::as_bool) == Some(true)
            || outcome.get("ok").and_then(Value::as_bool) != Some(true);
        if failed {
            let reason = executed.get("reason").and_then(Value::as_str)
                .or_else(|| executed.get("error").and_then(Value::as_str))
                .or_else(|| outcome.get("error").and_then(Value::as_str))
                .unwrap_or("action failed");
            task_done(emit, "failed", step_number, reason);
            return;
        }
    }
    task_done(emit, "max_steps", max_steps, "step limit reached");
}

#[cfg(test)]
mod tests {
    use super::{parse_action, Action};

    #[test]
    fn parses_bare_fenced_and_prose_json() {
        assert_eq!(
            parse_action(r#"{"action":"click","x":1,"y":2}"#),
            Ok(Action::Click { x: 1, y: 2 })
        );
        assert_eq!(
            parse_action("```json\n{\"name\":\"double_click\",\"coordinate\":[3,4]}\n```"),
            Ok(Action::DoubleClick { x: 3, y: 4 })
        );
        assert_eq!(
            parse_action("I will scroll. {\"type\":\"scroll\",\"delta\":-3} done."),
            Ok(Action::Scroll { delta: -3 })
        );
        assert_eq!(
            parse_action(r#"{"action":"click","position":{"x":"5","y":6}}"#),
            Ok(Action::Click { x: 5, y: 6 })
        );
    }

    #[test]
    fn unknown_action_becomes_fail() {
        assert_eq!(
            parse_action(r#"{"action":"teleport"}"#),
            Ok(Action::Fail { reason: "unknown action: teleport".to_string() })
        );
        assert!(parse_action("no json here").is_err());
        assert!(parse_action(r#"{"action":"click"}"#).is_err());
    }
}
