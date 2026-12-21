// Port of FONIX-GEN1/Fonix/services/memory/consolidate.js.
//
// "Sleep": while the PC is idle, housekeeping on memory - expire old promises,
// promote guesses that enough separate sessions confirmed, decide whether a
// backup is due and check the newest one once a month, prune old jobs.
// Everything is bounded and harmless; no AI rewrites memory here.
// Not ported: the SQLite statements and `verify_backup` (no SQLite driver),
// so the backup check reports null instead of claiming a check happened.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

const DAY: i64 = 24 * 60 * 60 * 1000;
const BACKUP_MIN_INTERVAL_MS: i64 = 20 * 60 * 60 * 1000;
const BACKUP_CHECK_EVERY_MS: i64 = 30 * DAY;

/// What maintenance needs from the store. A SQLite-backed store elsewhere
/// implements this; here it is the seam, not a fake database.
pub trait MaintenanceStore {
    fn expire_intentions(&mut self, now: i64) -> i64;
    /// Ids of candidate memories confirmed by at least `min_sessions` sessions.
    fn candidate_ids(&self, min_sessions: i64) -> Vec<i64>;
    fn promote_memory(&mut self, id: i64, now: i64);
    fn audit(&mut self, actor: &str, op: &str, target_kind: &str, target_id: i64, before: &Value, after: &Value, cause: &str);
    fn quick_check(&self) -> bool;
    fn get_meta(&self, key: &str, fallback: &str) -> String;
    fn set_meta(&mut self, key: &str, value: &str);
}

pub trait MaintenanceJobs {
    fn prune(&mut self, older_than: i64) -> usize;
}

#[derive(Clone, Debug, PartialEq)]
pub struct MaintenanceReport {
    pub expired: i64,
    pub promoted: i64,
    pub backup_wanted: bool,
    pub backup_check: Option<Value>,
    pub pruned_jobs: usize,
    pub healthy: bool,
}

impl MaintenanceReport {
    pub fn to_json(&self) -> Value {
        json!({
            "expired": self.expired,
            "promoted": self.promoted,
            "backupWanted": self.backup_wanted,
            "backupCheck": &self.backup_check,
            "prunedJobs": self.pruned_jobs,
            "healthy": self.healthy,
        })
    }
}

fn floor_div(a: i64, b: i64) -> i64 {
    a.div_euclid(b)
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Memory backup files: memory-YYYYMMDD-HHMMSS.db.
pub fn list_backups(base_dir: &Path) -> Vec<(PathBuf, i64)> {
    let dir = base_dir.join("backups");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, i64)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let body = name.strip_prefix("memory-")?.strip_suffix(".db")?;
            let (date, time) = body.split_once('-')?;
            if date.len() != 8 || time.len() != 6 {
                return None;
            }
            if !date.chars().chain(time.chars()).all(|c| c.is_ascii_digit()) {
                return None;
            }
            let y: i64 = date[0..4].parse().ok()?;
            let m: i64 = date[4..6].parse().ok()?;
            let d: i64 = date[6..8].parse().ok()?;
            let h: i64 = time[0..2].parse().ok()?;
            let min: i64 = time[2..4].parse().ok()?;
            let sec: i64 = time[4..6].parse().ok()?;
            let at = days_from_civil(y, m, d) * DAY + h * 3_600_000 + min * 60_000 + sec * 1000;
            Some((entry.path(), at))
        })
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1));
    out
}

pub fn backup_due(base_dir: &Path, now: i64) -> bool {
    match list_backups(base_dir).first() {
        Some((_, at)) => now - *at >= BACKUP_MIN_INTERVAL_MS,
        None => true,
    }
}

/// Runs one maintenance pass. `jobs` may be absent. `base_dir` is the memory
/// folder (backups live inside it).
pub fn run_maintenance<S: MaintenanceStore + ?Sized, J: MaintenanceJobs + ?Sized>(
    store: &mut S,
    jobs: Option<&mut J>,
    base_dir: Option<&Path>,
    now: i64,
) -> MaintenanceReport {
    let mut report = MaintenanceReport {
        expired: 0,
        promoted: 0,
        backup_wanted: false,
        backup_check: None,
        pruned_jobs: 0,
        healthy: true,
    };

    report.expired = store.expire_intentions(now);

    let ready = store.candidate_ids(2);
    for id in ready {
        store.promote_memory(id, now);
        store.audit(
            "system",
            "promote",
            "memory",
            id,
            &json!({ "status": "candidate" }),
            &json!({ "status": "active" }),
            "maintenance",
        );
        report.promoted += 1;
    }

    report.healthy = store.quick_check();

    // A broken file is not backed up: rotation would replace a good backup
    // with a bad one. The backup itself is made by the service (async).
    report.backup_wanted = report.healthy && base_dir.map(|dir| backup_due(dir, now)).unwrap_or(false);

    // Once a month open the newest backup for real - "there is a backup" and
    // "the backup opens" are two different claims.
    let last_check: i64 = store.get_meta("last_backup_check_at", "0").parse().unwrap_or(0);
    if let Some(dir) = base_dir {
        if now - last_check >= BACKUP_CHECK_EVERY_MS {
            if let Some((file, _)) = list_backups(dir).into_iter().next() {
                // shortcut: verifying needs SQLite; the meta stays untouched so
                // the check is not marked as done. Upgrade when a driver exists.
                let _ = file;
                report.backup_check = None;
            }
        }
    }

    if let Some(queue) = jobs {
        report.pruned_jobs = queue.prune(now - 45 * DAY);
    }

    // FTS optimize + WAL checkpoint: database work, not available here.

    store.set_meta("last_maintenance_at", &now.to_string());
    report
}

/// True when the newest backup is older than the interval.
pub fn backup_interval() -> i64 {
    BACKUP_MIN_INTERVAL_MS
}

/// Kept for callers that need the same day math as the backup names.
pub fn backup_stamp_parts(ts: i64) -> (i64, i64, i64) {
    civil_from_days(floor_div(ts, DAY))
}
