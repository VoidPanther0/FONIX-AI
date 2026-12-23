// Port of FONIX-GEN1/Fonix/services/launch-at-login.js.
// Start with Windows: the quiet-launch arguments, the HKCU Run registry entry
// and the pure parts are here.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{json, Value};

/// Windows starts Fonix with this flag, so it knows it is a quiet start.
pub const QUIET_LAUNCH_ARG: &str = "--stonic-startup";
/// The big window's renderer: you came up quietly, skip boot sound / tour.
pub const RENDERER_QUIET_ARG: &str = "--stonic-quiet-launch";

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// Did Windows login start this process (or a dev simulation)?
pub fn is_quiet_launch(argv: &[String], simulate: Option<&str>) -> bool {
    if argv.iter().any(|arg| arg == QUIET_LAUNCH_ARG) {
        return true;
    }
    simulate == Some("1")
}

pub struct LaunchAtLogin {
    exec_path: PathBuf,
    value_name: String,
    #[allow(dead_code)]
    is_packaged: bool,
}

impl LaunchAtLogin {
    pub fn new(_user_data_dir: &Path, is_packaged: bool, exec_path: &Path) -> Self {
        Self {
            exec_path: exec_path.to_path_buf(),
            value_name: "Fonix".to_string(),
            is_packaged,
        }
    }

    pub fn supported(&self) -> bool {
        cfg!(windows)
    }

    /// The run value's shape - identical for set and get.
    pub fn item_options(&self) -> Value {
        json!({
            "path": format!("\"{}\"", self.exec_path.to_string_lossy()),
            "args": [QUIET_LAUNCH_ARG],
        })
    }

    fn command_line(&self) -> String {
        format!("\"{}\" {}", self.exec_path.to_string_lossy(), QUIET_LAUNCH_ARG)
    }

    fn read_registry(&self) -> Result<bool, String> {
        let out = reg_cmd(&["query", RUN_KEY, "/v", &self.value_name])
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            // reg query exits 1 when the value does not exist.
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.to_ascii_lowercase().contains("unable to find") || stderr.trim().is_empty() {
                return Ok(false);
            }
            return Err(stderr.trim().to_string());
        }
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        Ok(text.contains("Fonix") || text.contains(&self.value_name))
    }

    fn write_registry(&self, on: bool) -> Result<(), String> {
        let out = if on {
            reg_cmd(&["add", RUN_KEY, "/v", &self.value_name, "/t", "REG_SZ", "/d", &self.command_line(), "/f"])
        } else {
            reg_cmd(&["delete", RUN_KEY, "/v", &self.value_name, "/f"])
        }
        .output()
        .map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        // Deleting a missing value is already the desired state.
        if !on && (stderr.to_ascii_lowercase().contains("unable to find") || stderr.trim().is_empty()) {
            return Ok(());
        }
        Err(stderr.trim().to_string())
    }

    pub fn get_state(&self) -> Value {
        if !self.supported() {
            return json!({ "supported": false, "enabled": false, "blockedBySystem": false, "dev": false });
        }
        match self.read_registry() {
            Ok(enabled) => json!({ "supported": true, "enabled": enabled, "blockedBySystem": false, "dev": false }),
            Err(error) => json!({ "supported": true, "enabled": false, "blockedBySystem": false, "dev": false, "error": error }),
        }
    }

    pub fn set_enabled(&mut self, on: &Value) -> Value {
        let Some(on) = on.as_bool() else {
            return json!({ "ok": false, "code": "invalid", "state": self.get_state() });
        };
        if !self.supported() {
            return json!({ "ok": false, "code": "unsupported", "state": self.get_state() });
        }
        match self.write_registry(on) {
            Ok(()) => json!({ "ok": true, "state": self.get_state() }),
            Err(error) => json!({ "ok": false, "code": "system", "error": error, "state": self.get_state() }),
        }
    }
}

#[cfg(windows)]
fn reg_cmd(args: &[&str]) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("reg.exe");
    cmd.args(args);
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

#[cfg(not(windows))]
fn reg_cmd(_args: &[&str]) -> std::process::Command {
    std::process::Command::new("reg")
}

// ── after a fresh boot: when to come up ────────────────────────────────────

#[derive(Clone, Copy, Debug)]
pub struct QuietOptions {
    pub fresh_boot_uptime_s: f64,
    pub min_fresh_ms: u64,
    pub min_late_ms: u64,
    pub max_fresh_ms: u64,
    pub max_late_ms: u64,
    pub sample_ms: u64,
    pub calm_busy: f64,
    pub calm_samples: u32,
}

impl Default for QuietOptions {
    fn default() -> Self {
        Self {
            fresh_boot_uptime_s: 180.0,
            min_fresh_ms: 15_000,
            min_late_ms: 4_000,
            max_fresh_ms: 90_000,
            max_late_ms: 30_000,
            sample_ms: 2_000,
            calm_busy: 0.5,
            calm_samples: 2,
        }
    }
}

fn time_field(times: &Value, key: &str) -> f64 {
    times.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN)
}

/// How busy the CPU was between two `os.cpus()`-shaped samples (0..1, all cores).
pub fn cpu_busy(before: &Value, after: &Value) -> f64 {
    let empty = Vec::new();
    let before = before.as_array().unwrap_or(&empty);
    let after = after.as_array().unwrap_or(&empty);
    let mut busy = 0.0;
    let mut total = 0.0;
    for i in 0..before.len().min(after.len()) {
        let a = &before[i]["times"];
        let b = &after[i]["times"];
        let idle = time_field(b, "idle") - time_field(a, "idle");
        let all = (time_field(b, "user") - time_field(a, "user"))
            + (time_field(b, "nice") - time_field(a, "nice"))
            + (time_field(b, "sys") - time_field(a, "sys"))
            + (time_field(b, "irq") - time_field(a, "irq"))
            + idle;
        if all <= 0.0 {
            continue; // NaN also continues, like the JS `if (all <= 0) continue`
        }
        total += all;
        busy += all - idle;
    }
    if total > 0.0 { (busy / total).clamp(0.0, 1.0) } else { 0.0 }
}

/// Where the CPU and uptime samples come from. A sysinfo-backed implementation
/// is not provided: sysinfo reports usage percentages, not cumulative times.
pub trait QuietSensors {
    fn cpus(&self) -> Value;
    fn uptime_seconds(&self) -> f64;
    fn is_online(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug)]
pub struct QuietResult {
    pub reason: &'static str,
    pub waited_ms: u64,
    pub busy: Option<f64>,
    pub online: Option<bool>,
}

/// Waits for a calm moment: minimum time, calm CPU for a few samples, online.
/// Blocks the calling thread; `release` ends the wait early. The JS version
/// returns a promise, this one sleeps between samples.
pub fn wait_for_quiet_moment<S, N, Z>(sensors: &S, now: N, sleep: Z, options: QuietOptions, release: &AtomicBool) -> QuietResult
where
    S: QuietSensors,
    N: Fn() -> u64,
    Z: Fn(u64),
{
    let started = now();
    let fresh = sensors.uptime_seconds() < options.fresh_boot_uptime_s;
    let min_ms = if fresh { options.min_fresh_ms } else { options.min_late_ms };
    let max_ms = if fresh { options.max_fresh_ms } else { options.max_late_ms };

    let mut prev = Some(sensors.cpus());
    let mut calm = 0u32;
    let mut last_busy: Option<f64> = None;
    let mut last_online: Option<bool> = None;

    loop {
        if release.load(Ordering::SeqCst) {
            return QuietResult { reason: "released", waited_ms: now() - started, busy: last_busy, online: last_online };
        }
        let cur = Some(sensors.cpus());
        last_busy = match (&prev, &cur) {
            (Some(before), Some(after)) => Some(cpu_busy(before, after)),
            _ => None,
        };
        prev = cur;
        last_online = Some(sensors.is_online());
        let elapsed = now() - started;
        calm = match last_busy {
            None => calm + 1,
            Some(busy) if busy <= options.calm_busy => calm + 1,
            Some(_) => 0,
        };
        let online = last_online.unwrap_or(true);
        if elapsed >= min_ms && calm >= options.calm_samples && online {
            return QuietResult { reason: "calm", waited_ms: elapsed, busy: last_busy, online: last_online };
        }
        if elapsed >= max_ms {
            return QuietResult { reason: "max-wait", waited_ms: elapsed, busy: last_busy, online: last_online };
        }
        sleep(options.sample_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_launch_reads_the_argument() {
        assert!(is_quiet_launch(&["app.exe".into(), QUIET_LAUNCH_ARG.into()], None));
        assert!(!is_quiet_launch(&["app.exe".into()], None));
        assert!(is_quiet_launch(&[], Some("1")));
        assert!(!is_quiet_launch(&[], Some("0")));
    }

    #[test]
    fn cpu_busy_weights_idle_time() {
        let before = json!([{ "times": { "user": 100, "nice": 0, "sys": 50, "irq": 0, "idle": 850 } }]);
        let after = json!([{ "times": { "user": 150, "nice": 0, "sys": 50, "irq": 0, "idle": 900 } }]);
        // 50 busy, 50 idle -> 0.5
        assert!((cpu_busy(&before, &after) - 0.5).abs() < 1e-9);
        assert_eq!(cpu_busy(&json!([]), &json!([])), 0.0);
    }

    struct FakeSensors {
        calls: std::cell::Cell<u32>,
    }

    impl QuietSensors for FakeSensors {
        fn cpus(&self) -> Value {
            let n = self.calls.get();
            self.calls.set(n + 1);
            // Busy on the first sample, then calm.
            let busy = if n == 1 { 90 } else { 1 };
            json!([{ "times": { "user": busy, "nice": 0, "sys": 0, "irq": 0, "idle": 100 } }])
        }
        fn uptime_seconds(&self) -> f64 {
            10.0
        }
    }

    #[test]
    fn quiet_wait_needs_two_calm_samples() {
        let sensors = FakeSensors { calls: std::cell::Cell::new(0) };
        let clock = std::cell::Cell::new(0u64);
        let release = AtomicBool::new(false);
        let result = wait_for_quiet_moment(
            &sensors,
            || {
                clock.set(clock.get() + 10);
                clock.get()
            },
            |_| {},
            QuietOptions { min_late_ms: 0, max_late_ms: 1000, sample_ms: 1, ..QuietOptions::default() },
            &release,
        );
        assert_eq!(result.reason, "calm");
        assert!(sensors.calls.get() >= 3);
    }

    #[test]
    fn quiet_wait_can_be_released() {
        let sensors = FakeSensors { calls: std::cell::Cell::new(0) };
        let release = AtomicBool::new(true);
        let result = wait_for_quiet_moment(
            &sensors,
            || 0,
            |_| {},
            QuietOptions::default(),
            &release,
        );
        assert_eq!(result.reason, "released");
    }

    #[test]
    fn dev_switch_validates_input() {
        let dir = std::env::temp_dir().join(format!("fonix-login-test-{}", std::process::id()));
        let mut item = LaunchAtLogin::new(&dir, false, Path::new("C:\\Apps\\Fonix\\Fonix.exe"));
        assert_eq!(item.set_enabled(&json!("yes"))["code"], "invalid");
    }
}
