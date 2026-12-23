//! Reminders aur waqt par chalne wale kaam — Claude Code harness ke APNE tools.
//!
//! Fonix yahan kuch nahi banata. Teen tool Claude Code ke hain, jaise hain waise:
//!
//!     CronCreate   waqt par (ek dafa) ya baar baar chalne wala kaam / reminder banata hai
//!     CronList     jo lage hue hain un ki fehrist
//!     CronDelete   kisi ek ko hatata hai (id se)
//!
//! Harness ke apne qaide (hum nahi badalte):
//!   - sirf chalte dimagh mein bajta hai (baat-cheet band = us lamhe nahi bajta);
//!   - baar baar wala 7 din baad khud khatam, aur apne waqt se 30 minute tak der kar sakta hai;
//!   - `durable` = kaam ke folder mein `.claude/scheduled_tasks.json` (harness ki apni file).
//!
//! Fonix ki taraf sirf jor hai:
//!   - New voice ko ye teen tool milte hain (pipeline);
//!   - har reminder `durable` (agent, PreToolUse hook ka `updatedInput`);
//!   - reminder qareeb ho to khamoshi par baat-cheet band nahi hoti (pipeline);
//!   - Settings mein fehrist: app harness ki file sirf PARHTI hai. Likhna / mitana sirf harness ka kaam.

use std::collections::HashMap;
use std::ffi::c_int;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

pub const CREATE_TOOL: &str = "CronCreate";
pub const LIST_TOOL: &str = "CronList";
pub const DELETE_TOOL: &str = "CronDelete";
pub const SCHEDULE_TOOLS: [&str; 3] = [CREATE_TOOL, LIST_TOOL, DELETE_TOOL];

/// Screen ki chhoti line (agent `describe_tool`).
pub static LABELS: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    HashMap::from([
        (CREATE_TOOL, "Setting a reminder"),
        (LIST_TOOL, "Checking your reminders"),
        (DELETE_TOOL, "Removing a reminder"),
    ])
});

/// Harness ki file, kaam ke folder (cwd) ke andar.
pub const FILE_PARTS: [&str; 2] = [".claude", "scheduled_tasks.json"];
/// Harness khud is se bari file nahi parhta (CLI 2.1.318).
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Ek dafa wala reminder itni der ke andar ho to khamoshi par baat-cheet band nahi
/// hoti. Wohi hadd jo peeche chalte command ki zyada se zyada umar hai (2 ghante).
pub const HOLD_SECS: f64 = 2.0 * 60.0 * 60.0;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Job {
    pub id: String,
    pub cron: String,
    pub prompt: String,
    pub recurring: bool,
    pub created_at: f64,
}

pub fn file_path(cwd: &str) -> String {
    let base: PathBuf = if cwd.is_empty() {
        home_dir().into()
    } else {
        PathBuf::from(cwd)
    };
    let mut path = base;
    for part in FILE_PARTS {
        path.push(part);
    }
    path.to_string_lossy().into_owned()
}

fn home_dir() -> String {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default()
}

/// Lage hue reminders, harness ki file se — sirf parhna. File na ho / kharab ho = khali.
pub fn read(cwd: &str) -> Vec<Job> {
    let path = file_path(cwd);
    let Ok(meta) = std::fs::metadata(&path) else {
        return Vec::new();
    };
    if meta.len() > MAX_FILE_BYTES {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(tasks) = data.get("tasks").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in tasks {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let (Some(job_id), Some(cron), Some(prompt)) = (
            obj.get("id").and_then(Value::as_str),
            obj.get("cron").and_then(Value::as_str),
            obj.get("prompt").and_then(Value::as_str),
        ) else {
            continue;
        };
        let created_at = obj
            .get("createdAt")
            .and_then(Value::as_f64)
            .map(|v| v / 1000.0)
            .unwrap_or(0.0);
        out.push(Job {
            id: job_id.to_string(),
            cron: cron.to_string(),
            prompt: prompt.to_string(),
            recurring: obj.get("recurring") == Some(&Value::Bool(true)),
            created_at,
        });
    }
    out
}

/// Ek dafa wale reminder ka waqt (epoch second), jab cron ka minute / ghanta / din / mahina pakka ho.
///
/// Harness aisa hi likhwata hai ("30 14 28 2 *"). Saal cron mein nahi hota: banne
/// ke baad ka pehla aisa din. Kuch aur shakl (`*/5`, range) = None.
pub fn one_shot_time(cron: &str, created_at: f64) -> Option<f64> {
    let parts: Vec<&str> = cron.split_whitespace().collect();
    if parts.len() != 5 || parts[4] != "*" || !parts[..4].iter().all(|p| p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    // Python str.isdigit() true for Unicode digits too; int() accepts them. Keep ASCII.
    let minute: i32 = parts[0].parse().ok()?;
    let hour: i32 = parts[1].parse().ok()?;
    let day: i32 = parts[2].parse().ok()?;
    let month: i32 = parts[3].parse().ok()?;
    let (base_year, base_ts) = if created_at > 0.0 {
        let year = local_year(created_at)?;
        (year, created_at)
    } else {
        let now = now_secs();
        let year = local_year(now)?;
        (year, now)
    };
    for year in [base_year, base_year + 1] {
        let Some(ts) = local_timestamp(year, month, day, hour, minute) else {
            continue; // 29 Feb / 31 Nov jaisa din is saal nahi
        };
        // Harness :00 / :30 wale ko 90 s tak pehle baja sakta hai: banne se thora pehle ka waqt bhi isi saal ka.
        if ts >= base_ts - 120.0 {
            return Some(ts);
        }
    }
    None
}

/// Koi ek dafa wala reminder agle `secs` second mein bajna hai?
///
/// Baar baar wale yahan nahi gine jate: wo 7 din tak rehte hain — un ke liye
/// baat-cheet (aur mic) ghanton khuli nahi rakhi jati.
pub fn due_within(cwd: &str, secs: f64, now: Option<f64>) -> bool {
    let now = now.unwrap_or_else(now_secs);
    for job in read(cwd) {
        if job.recurring {
            continue;
        }
        if let Some(at) = one_shot_time(&job.cron, job.created_at) {
            if now - 60.0 <= at && at <= now + secs {
                return true;
            }
        }
    }
    false
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

// Local-time conversion via the C runtime (matches Python datetime.timestamp / fromtimestamp).
#[repr(C)]
struct Tm {
    tm_sec: c_int,
    tm_min: c_int,
    tm_hour: c_int,
    tm_mday: c_int,
    tm_mon: c_int,
    tm_year: c_int,
    tm_wday: c_int,
    tm_yday: c_int,
    tm_isdst: c_int,
}

unsafe extern "C" {
    fn _mktime64(tm: *mut Tm) -> i64;
    fn _localtime64_s(tm: *mut Tm, time: *const i64) -> c_int;
}

fn local_year(ts: f64) -> Option<i32> {
    let secs = ts.floor() as i64;
    let mut tm = Tm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
    };
    let rc = unsafe { _localtime64_s(&mut tm, &secs) };
    if rc != 0 {
        return None;
    }
    Some(tm.tm_year + 1900)
}

fn local_timestamp(year: i32, month: i32, day: i32, hour: i32, minute: i32) -> Option<f64> {
    if !(1..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
    {
        return None;
    }
    let mut tm = Tm {
        tm_sec: 0,
        tm_min: minute,
        tm_hour: hour,
        tm_mday: day,
        tm_mon: month - 1,
        tm_year: year - 1900,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: -1,
    };
    let ts = unsafe { _mktime64(&mut tm) };
    if ts == -1 {
        return None;
    }
    Some(ts as f64)
}
