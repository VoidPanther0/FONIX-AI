// Port of FONIX-GEN1/Fonix/services/desktop-presence-native.js.
//
// Owner of the Windows presence helper process: one child at a time, kept alive
// only while somebody holds `acquire()`, request/reply ids with timeouts,
// restart backoff, the mic-ignore list and the `{ fullscreen, covered, mic }`
// screen state. The helper itself was PowerShell with compiled C# (wallpaper
// WorkerW parenting, Core Audio mic check); that C# is not ported, so the host
// supplies a script path with `set_helper_script` and otherwise gets an honest
// "unavailable" instead of fake success.

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub const READY_TIMEOUT_MS: u64 = 20_000;
pub const REPLY_TIMEOUT_MS: u64 = 6_000;
pub const MAX_RESTARTS: u32 = 3;

const STDERR_TAIL_CHARS: usize = 2000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenState {
    pub fullscreen: bool,
    pub covered: bool,
    pub mic: bool,
}

impl ScreenState {
    pub fn to_json(self) -> Value {
        json!({ "fullscreen": self.fullscreen, "covered": self.covered, "mic": self.mic })
    }
}

struct Pending {
    sent_at: Instant,
}

/// Helper process owner. Events are pulled with `drain_events` instead of an
/// EventEmitter ('screen', 'exit').
pub struct PresenceNative {
    dir: PathBuf,
    helper_script: Option<PathBuf>,
    child: Option<Child>,
    users: BTreeSet<String>,
    pending: HashMap<u64, Pending>,
    replies: HashMap<u64, Value>,
    next_id: u64,
    screen: ScreenState,
    mic_ignore: Vec<String>,
    restarts: u32,
    started_at: Option<Instant>,
    lines: Option<Receiver<Value>>,
    events: Vec<Value>,
    stderr_tail: Arc<Mutex<String>>,
    ready: bool,
    state: &'static str, // "off" | "starting" | "ready" | "error"
    last_error: Option<String>,
    restart_at: Option<Instant>,
    closing: Option<(Child, Instant)>,
}

impl PresenceNative {
    /// `dir` is where the JS writes `presence-helper.ps1`.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            helper_script: None,
            child: None,
            users: BTreeSet::new(),
            pending: HashMap::new(),
            replies: HashMap::new(),
            next_id: 1,
            screen: ScreenState::default(),
            mic_ignore: Vec::new(),
            restarts: 0,
            started_at: None,
            lines: None,
            events: Vec::new(),
            stderr_tail: Arc::new(Mutex::new(String::new())),
            ready: false,
            state: "off",
            last_error: None,
            restart_at: None,
            closing: None,
        }
    }

    /// The JS writes its embedded helper script here. Until a ported script is
    /// supplied, `acquire` reports unavailable.
    // shortcut: the PowerShell/C# helper is not ported, upgrade when the
    // Win32 wallpaper + Core Audio helper exists in Rust or as a shipped script.
    pub fn set_helper_script(&mut self, path: PathBuf) {
        self.helper_script = Some(path);
    }

    /// The embedded helper script: not ported, so `None`.
    pub fn presence_helper_ps1() -> Option<&'static str> {
        None
    }

    pub fn supported() -> bool {
        cfg!(windows)
    }

    pub fn dir(&self) -> &PathBuf {
        &self.dir
    }

    pub fn screen(&self) -> ScreenState {
        self.screen
    }

    pub fn state(&self) -> &'static str {
        self.state
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Last stderr lines of the helper (what the JS logs on exit).
    pub fn stderr_tail(&self) -> String {
        self.stderr_tail.lock().map(|text| text.clone()).unwrap_or_default()
    }

    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }

    /// The JS emits 'screen' with the new state and 'exit' when the helper dies.
    pub fn drain_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.events)
    }

    /// `who` = any name ('overlay', 'wallpaper'). Starts the helper.
    pub fn acquire(&mut self, who: &str) -> bool {
        if !Self::supported() {
            return false;
        }
        self.users.insert(who.to_string());
        self.ensure()
    }

    pub fn release(&mut self, who: &str) {
        self.users.remove(who);
        if self.users.is_empty() {
            self.stop();
        }
    }

    /// Parent the wallpaper window under the desktop icons. `hwnd` is the
    /// window handle as bytes (what `getNativeWindowHandle()` returned).
    pub fn attach(&mut self, hwnd: &[u8]) -> Value {
        if !self.ensure() {
            return json!({ "ok": false, "error": "helper_unavailable" });
        }
        self.request("attach", &hwnd_to_string(hwnd))
    }

    /// Display changed: lay the window out over the primary screen again.
    pub fn place(&mut self, hwnd: &[u8]) -> Value {
        if self.child.is_none() {
            return json!({ "ok": false });
        }
        self.request("place", &hwnd_to_string(hwnd))
    }

    /// After the window is gone (old Windows): repaint the desktop.
    pub fn refresh(&mut self) -> Value {
        if self.child.is_none() {
            return json!({ "ok": false });
        }
        self.request("refresh", "")
    }

    pub fn probe(&mut self) {
        self.write("probe");
    }

    /// Our own exe / sidecars must not count as a "meeting" mic.
    pub fn set_mic_ignore(&mut self, list: &[String]) {
        self.mic_ignore = list
            .iter()
            .map(|item| {
                item.replace(['|', '\r', '\n'], "")
                    .trim()
                    .to_lowercase()
            })
            .filter(|item| !item.is_empty())
            .take(32)
            .collect();
        let line = format!("mic-ignore {}", self.mic_ignore.join("|"));
        self.write(&line);
    }

    pub fn stop(&mut self) {
        let Some(mut child) = self.child.take() else {
            self.ready = false;
            self.lines = None;
            self.screen = ScreenState::default();
            return;
        };
        self.ready = false;
        self.lines = None;
        self.state = "off";
        self.screen = ScreenState::default();
        for id in self.pending.keys() {
            self.replies.insert(*id, json!({ "ok": false, "error": "stopped" }));
        }
        self.pending.clear();
        if let Some(stdin) = child.stdin.as_mut() {
            let _ = stdin.write_all(b"quit\n");
        }
        if let Some((mut old, _)) = self.closing.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        // The JS gives the helper 800 ms to leave cleanly, then kills it.
        self.closing = Some((child, Instant::now()));
    }

    /// Advance the timers the JS keeps with setTimeout: the 800 ms kill after
    /// `stop`, request timeouts and the restart backoff. Call it periodically.
    pub fn pump(&mut self) {
        let kill_closing = self
            .closing
            .as_ref()
            .map(|(_, at)| at.elapsed() >= Duration::from_millis(800))
            .unwrap_or(false);
        if kill_closing {
            if let Some((mut child, _)) = self.closing.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        let now = Instant::now();
        let expired: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| now.duration_since(p.sent_at) >= Duration::from_millis(REPLY_TIMEOUT_MS))
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            self.pending.remove(&id);
            self.replies.insert(id, json!({ "ok": false, "error": "timeout" }));
        }

        for _ in 0..64 {
            let Some(line) = self.try_line() else { break };
            self.on_message(line);
        }
        self.check_exit();

        if let Some(at) = self.restart_at {
            if Instant::now() >= at {
                self.restart_at = None;
                if !self.users.is_empty() {
                    let _ = self.ensure();
                }
            }
        }
    }

    /// Reply for a request id, if it has arrived.
    pub fn take_reply(&mut self, id: u64) -> Option<Value> {
        self.replies.remove(&id)
    }

    /// Block until this request's reply, its timeout, or helper exit.
    pub fn wait_reply(&mut self, id: u64) -> Value {
        let deadline = Instant::now() + Duration::from_millis(REPLY_TIMEOUT_MS);
        loop {
            self.pump();
            if let Some(reply) = self.replies.remove(&id) {
                return reply;
            }
            if !self.pending.contains_key(&id) {
                return json!({ "ok": false, "error": "helper_exit" });
            }
            if Instant::now() >= deadline {
                self.pending.remove(&id);
                return json!({ "ok": false, "error": "timeout" });
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    // ── Inside ───────────────────────────────────────────────────────────

    fn ensure(&mut self) -> bool {
        if self.ready && self.child.is_some() {
            return true;
        }
        if self.child.is_some() {
            return self.wait_ready();
        }
        let Some(script) = self.helper_script.clone() else {
            self.state = "error";
            self.last_error = Some("helper_unavailable".to_string());
            return false;
        };
        if !Self::supported() {
            return false;
        }
        self.state = "starting";
        self.started_at = Some(Instant::now());

        let mut command = Command::new("powershell.exe");
        command
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass"])
            .arg("-File")
            .arg(&script)
            .arg("-ParentPid")
            .arg(std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                self.state = "error";
                self.last_error = Some(err.to_string());
                return false;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::channel::<Value>();
        if let Some(stdout) = stdout {
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    let line = line.trim_start_matches('\u{feff}').trim();
                    if line.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(line) else { continue };
                    if tx.send(msg).is_err() {
                        break;
                    }
                }
            });
        }
        if let Some(mut stderr) = stderr {
            let tail = self.stderr_tail.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut text) = tail.lock() {
                        text.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if text.chars().count() > STDERR_TAIL_CHARS {
                            let keep: String = text
                                .chars()
                                .rev()
                                .take(STDERR_TAIL_CHARS)
                                .collect::<Vec<_>>()
                                .into_iter()
                                .rev()
                                .collect();
                            *text = keep;
                        }
                    }
                }
            });
        }

        self.child = Some(child);
        self.lines = Some(rx);
        self.wait_ready()
    }

    fn wait_ready(&mut self) -> bool {
        // Wait for the helper's `ready` line, like the JS ready promise.
        let deadline = Instant::now() + Duration::from_millis(READY_TIMEOUT_MS);
        loop {
            self.pump();
            if self.ready {
                if !self.mic_ignore.is_empty() {
                    let line = format!("mic-ignore {}", self.mic_ignore.join("|"));
                    self.write(&line);
                }
                return true;
            }
            if self.child.is_none() {
                return false;
            }
            if Instant::now() >= deadline {
                self.last_error = Some("presence helper did not start".to_string());
                self.state = "error";
                self.kill_child();
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn try_line(&mut self) -> Option<Value> {
        let lines = self.lines.as_ref()?;
        match lines.try_recv() {
            Ok(msg) => Some(msg),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => None,
        }
    }

    fn on_message(&mut self, msg: Value) {
        match msg.get("ev").and_then(Value::as_str) {
            Some("ready") => {
                if self.child.is_some() {
                    self.ready = true;
                    self.state = "ready";
                    self.last_error = None;
                }
            }
            Some("screen") => {
                let next = ScreenState {
                    fullscreen: msg.get("fullscreen").and_then(Value::as_bool).unwrap_or(false),
                    covered: msg.get("covered").and_then(Value::as_bool).unwrap_or(false),
                    mic: msg.get("mic").and_then(Value::as_bool).unwrap_or(false),
                };
                self.screen = next;
                self.events.push(json!({
                    "event": "screen",
                    "fullscreen": next.fullscreen,
                    "covered": next.covered,
                    "mic": next.mic,
                }));
            }
            Some("error") => {
                self.last_error = Some(
                    msg.get("message").and_then(Value::as_str).unwrap_or("helper error").to_string(),
                );
            }
            _ => {
                if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                    if self.pending.remove(&id).is_some() {
                        self.replies.insert(id, msg);
                    }
                }
            }
        }
    }

    fn check_exit(&mut self) {
        // The exit status is the reliable signal; a closed stdout is drained
        // by `pump` itself (never consume a buffered line here).
        let gone = self.child.as_mut().map(|child| matches!(child.try_wait(), Ok(Some(_)) | Err(_))).unwrap_or(false);
        if !gone {
            return;
        }
        if self.child.is_none() {
            return;
        }
        // Lines that arrived before the exit was noticed still count.
        while let Some(msg) = self.try_line() {
            self.on_message(msg);
        }
        self.child = None;
        self.lines = None;
        self.ready = false;
        self.state = "off";
        for id in self.pending.keys() {
            self.replies.insert(*id, json!({ "ok": false, "error": "helper_exit" }));
        }
        self.pending.clear();
        self.screen = ScreenState::default();
        self.events.push(json!({ "event": "exit" }));
        if self.users.is_empty() {
            return;
        }
        // A healthy long run resets the count; a crash loop does not.
        if self.started_at.map(|at| at.elapsed() > Duration::from_secs(600)).unwrap_or(false) {
            self.restarts = 0;
        }
        if self.restarts >= MAX_RESTARTS {
            self.state = "error";
            self.last_error = Some("helper keeps exiting".to_string());
            return;
        }
        self.restarts += 1;
        let step = self.restarts as u64;
        self.restart_at = Some(Instant::now() + Duration::from_millis(3000 * step));
    }

    fn kill_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.lines = None;
        self.ready = false;
        self.state = "off";
    }

    fn write(&mut self, line: &str) -> bool {
        let Some(child) = self.child.as_mut() else { return false };
        let Some(stdin) = child.stdin.as_mut() else { return false };
        stdin.write_all(format!("{line}\n").as_bytes()).is_ok()
    }

    fn request(&mut self, cmd: &str, arg: &str) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, Pending { sent_at: Instant::now() });
        let line = if arg.is_empty() { format!("{cmd} {id}") } else { format!("{cmd} {id} {arg}") };
        if !self.write(&line) {
            self.pending.remove(&id);
            return json!({ "ok": false, "error": "helper_down" });
        }
        self.wait_reply(id)
    }
}

impl Drop for PresenceNative {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some((mut child, _)) = self.closing.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// `getNativeWindowHandle()`'s Buffer → HWND number as a string.
pub fn hwnd_to_string(buffer: &[u8]) -> String {
    if buffer.len() >= 8 {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&buffer[..8]);
        return u64::from_le_bytes(bytes).to_string();
    }
    if buffer.len() >= 4 {
        let mut bytes = [0u8; 4];
        bytes.copy_from_slice(&buffer[..4]);
        return u32::from_le_bytes(bytes).to_string();
    }
    // The JS readUInt32LE would throw on a short Buffer; callers are told "0".
    "0".to_string()
}
