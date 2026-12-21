// Port of FONIX-GEN1/Fonix/services/memory/db.js.
//
// The Memory Core file: paths, backup listing / mirroring / pruning and when a
// backup is due. All of that is plain filesystem work and is fully ported.
// Not ported: opening SQLite (`better-sqlite3` is an Electron native addon and
// this crate has no SQLite driver), so `open_memory_db` reports it honestly,
// and `verify_backup` / `backup_now` cannot inspect or copy a live database.
//
// Backup names: memory-<YYYYMMDD>-<HHMMSS>.db (calendar math is UTC here).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

const DAY: i64 = 24 * 60 * 60 * 1000;
/// Same as config.js BACKUP.minIntervalMs (kept local: this file compiles alone).
const BACKUP_MIN_INTERVAL_MS: i64 = 20 * 60 * 60 * 1000;
const BACKUP_PREFIX: &str = "memory-";
const BACKUP_SUFFIX: &str = ".db";

// ── Paths ──────────────────────────────────────────────────────────────────

pub fn memory_dir(base_dir: &Path) -> PathBuf {
    base_dir.to_path_buf()
}

pub fn db_path(base_dir: &Path) -> PathBuf {
    memory_dir(base_dir).join("memory.db")
}

pub fn backup_dir(base_dir: &Path) -> PathBuf {
    memory_dir(base_dir).join("backups")
}

// ── Calendar helpers (UTC) ─────────────────────────────────────────────────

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

fn pad2(n: i64) -> String {
    format!("{n:02}")
}

/// "YYYYMMDD-HHMMSS" (UTC; the JS version uses local time).
pub fn stamp(t: i64) -> String {
    let days = floor_div(t, DAY);
    let (y, m, d) = civil_from_days(days);
    let secs = floor_div(t - days * DAY, 1000) % 86400;
    format!(
        "{y}{}{}-{}{}{}",
        pad2(m),
        pad2(d),
        pad2(secs / 3600),
        pad2((secs % 3600) / 60),
        pad2(secs % 60)
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub name: String,
    pub file: PathBuf,
    pub at: i64,
    pub size: u64,
}

impl Backup {
    pub fn to_json(&self) -> Value {
        json!({
            "name": &self.name,
            "file": self.file.to_string_lossy(),
            "at": self.at,
            "size": self.size,
        })
    }
}

/// Parses memory-YYYYMMDD-HHMMSS.db; anything else is not a backup.
fn parse_backup_name(name: &str) -> Option<i64> {
    let body = name.strip_prefix(BACKUP_PREFIX)?.strip_suffix(BACKUP_SUFFIX)?;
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
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || min > 59 || sec > 59 {
        return None;
    }
    Some(days_from_civil(y, m, d) * DAY + h * 3_600_000 + min * 60_000 + sec * 1000)
}

/// Backups, newest first.
pub fn list_backups(base_dir: &Path) -> Vec<Backup> {
    let dir = backup_dir(base_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<Backup> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let at = parse_backup_name(&name)?;
            let file = dir.join(&name);
            let size = fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
            Some(Backup { name, file, at, size })
        })
        .collect();
    out.sort_by(|a, b| b.at.cmp(&a.at));
    out
}

// ── Driver ────────────────────────────────────────────────────────────────

/// No native SQLite driver is linked into this build.
pub fn load_driver() -> bool {
    false
}

pub fn get_driver_error() -> &'static str {
    "SQLite driver (better-sqlite3) is not available in this build"
}

pub struct OpenedMemoryDb {
    pub file: PathBuf,
    pub migrated: Value,
    pub pre_migration_backup: Option<PathBuf>,
}

/// Opens the database and migrates it. Not ported: needs SQLite.
pub fn open_memory_db(base_dir: &Path, _now: i64) -> Result<OpenedMemoryDb, String> {
    Err(format!(
        "Memory database driver did not load: {} (folder: {})",
        get_driver_error(),
        memory_dir(base_dir).to_string_lossy()
    ))
}

/// Fast health check. No database handle exists in this build.
pub fn quick_check() -> bool {
    false
}

/// Not ported: there is no open database to close.
pub fn close_memory_db() {}

// ── Backup ────────────────────────────────────────────────────────────────

/// Copies the newest backup elsewhere. Failure (drive gone, folder locked)
/// does not fail the backup - returns None.
pub fn mirror_backup(file: &Path, mirror_dir: &Path, keep: usize) -> Option<PathBuf> {
    fs::create_dir_all(mirror_dir).ok()?;
    let name = file.file_name()?;
    let dest = mirror_dir.join(name);
    fs::copy(file, &dest).ok()?;
    let mut names: Vec<String> = fs::read_dir(mirror_dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| parse_backup_name(n).is_some())
        .collect();
    names.sort();
    names.reverse();
    for old in names.into_iter().skip(keep) {
        let _ = fs::remove_file(mirror_dir.join(old));
    }
    Some(dest)
}

/// Keeps one backup per day for the last N days, then one per week, then one
/// per month. The newest backup always stays.
pub fn prune_backups(base_dir: &Path) -> Vec<String> {
    let all = list_backups(base_dir);
    if all.len() <= 1 {
        return Vec::new();
    }
    let mut keep: std::collections::HashSet<String> = std::collections::HashSet::new();
    keep.insert(all[0].name.clone());

    let pick = |keep: &mut std::collections::HashSet<String>, key_of: &dyn Fn(i64) -> String, count: usize| {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for b in &all {
            let key = key_of(b.at);
            if seen.contains(&key) {
                continue;
            }
            seen.insert(key);
            keep.insert(b.name.clone());
            if seen.len() >= count {
                break;
            }
        }
    };
    let day_key = |t: i64| {
        let (y, m, d) = civil_from_days(floor_div(t, DAY));
        format!("{y}-{m}-{d}")
    };
    let week_key = |t: i64| (t.div_euclid(7 * DAY)).to_string();
    let month_key = |t: i64| {
        let (y, m, _) = civil_from_days(floor_div(t, DAY));
        format!("{y}-{m}")
    };
    pick(&mut keep, &day_key, 7);
    pick(&mut keep, &week_key, 4);
    pick(&mut keep, &month_key, 12);

    let mut pruned = Vec::new();
    for b in &all {
        if keep.contains(&b.name) {
            continue;
        }
        if fs::remove_file(&b.file).is_ok() {
            pruned.push(b.name.clone());
        }
    }
    pruned
}

/// Creates a backup and prunes old ones. Not ported: needs a live database
/// (`db.backup()` is SQLite's own online backup).
pub fn backup_now(_base_dir: &Path, _now: i64, _mirror_dir: Option<&Path>) -> Result<Value, String> {
    Err("backup needs a live SQLite database, which this build does not have".to_string())
}

/// Opens a backup to see whether it really works. Not ported: needs SQLite.
pub fn verify_backup(_file: &Path) -> Value {
    json!({ "ok": false, "error": "driver" })
}

/// Is it time for a backup? (the last one is older than the interval)
pub fn backup_due(base_dir: &Path, now: i64) -> bool {
    match list_backups(base_dir).first() {
        Some(latest) => now - latest.at >= BACKUP_MIN_INTERVAL_MS,
        None => true,
    }
}
