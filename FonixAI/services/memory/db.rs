// Port of FONIX-GEN1/Fonix/services/memory/db.js.
//
// The Memory Core file: opening SQLite (rusqlite, bundled), pragmas, the
// pre-migration copy, health check, closing and backups. File listing /
// mirroring / pruning is the same filesystem work as the JS.
//
// Backup names: memory-<YYYYMMDD>-<HHMMSS>.db (calendar math is UTC here).

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

use crate::services::memory::schema::{self, MigrateResult};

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

/// rusqlite is linked into this build, so the driver is always there.
pub fn load_driver() -> bool {
    true
}

pub fn get_driver_error() -> &'static str {
    ""
}

/// One open SQLite connection to the memory database.
pub struct MemoryDb {
    pub conn: Connection,
}

impl MemoryDb {
    fn tune(conn: &Connection) -> rusqlite::Result<()> {
        // WAL: readers do not block the writer, and a crash leaves the file sane.
        conn.execute_batch(
            "pragma journal_mode = WAL;
             pragma synchronous = NORMAL;
             pragma foreign_keys = ON;
             pragma busy_timeout = 5000;",
        )
    }

    pub fn open_file(file: &Path) -> Result<Self, String> {
        let conn = Connection::open(file).map_err(|e| e.to_string())?;
        Self::tune(&conn).map_err(|e| e.to_string())?;
        Ok(Self { conn })
    }

    pub fn open_readonly(file: &Path) -> Result<Self, String> {
        let conn = Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| e.to_string())?;
        conn.busy_timeout(std::time::Duration::from_millis(5000)).map_err(|e| e.to_string())?;
        Ok(Self { conn })
    }

    /// `pragma quick_check` = "ok".
    pub fn quick_check(&self) -> bool {
        self.conn
            .query_row("pragma quick_check", [], |row| row.get::<_, String>(0))
            .map(|answer| answer == "ok")
            .unwrap_or(false)
    }

    pub fn user_version(&self) -> i64 {
        self.conn.query_row("pragma user_version", [], |row| row.get(0)).unwrap_or(0)
    }

    /// A complete, single-file copy of the live database (WAL included).
    pub fn backup_to(&self, file: &Path) -> Result<u64, String> {
        let quoted = file.to_string_lossy().replace('\'', "''");
        self.conn.execute_batch(&format!("vacuum into '{quoted}'")).map_err(|e| e.to_string())?;
        Ok(fs::metadata(file).map(|m| m.len()).unwrap_or(0))
    }

    /// Flushes the WAL into the main file and closes.
    pub fn close(self) {
        let _ = self.conn.execute_batch("pragma wal_checkpoint(TRUNCATE)");
        drop(self.conn);
    }
}

pub struct OpenedMemoryDb {
    pub db: MemoryDb,
    pub file: PathBuf,
    pub migrated: MigrateResult,
    pub pre_migration_backup: Option<PathBuf>,
}

/// Opens the database and migrates it to the current schema.
pub fn open_memory_db(base_dir: &Path, now: i64) -> Result<OpenedMemoryDb, String> {
    fs::create_dir_all(memory_dir(base_dir)).map_err(|e| e.to_string())?;
    fs::create_dir_all(backup_dir(base_dir)).map_err(|e| e.to_string())?;
    let file = db_path(base_dir);
    let existed = file.exists();

    let mut db = MemoryDb::open_file(&file)?;

    // A copy of the file BEFORE the schema changes. The migration itself is a
    // transaction; this copy is for the case where the new version is wrong.
    let mut pre_migration_backup = None;
    let current = db.user_version();
    if existed && current > 0 && current < schema::schema_version() as i64 {
        let backup = backup_dir(base_dir).join(format!("pre-migrate-v{current}-{}.db", stamp(now)));
        db.backup_to(&backup)?;
        pre_migration_backup = Some(backup);
    }

    let migrated = schema::migrate(&mut db)?;
    Ok(OpenedMemoryDb { db, file, migrated, pre_migration_backup })
}

/// Fast health check.
pub fn quick_check(db: &MemoryDb) -> bool {
    db.quick_check()
}

pub fn close_memory_db(db: MemoryDb) {
    db.close();
}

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

/// Creates a backup and prunes old ones.
pub fn backup_now(db: &MemoryDb, base_dir: &Path, now: i64, mirror_dir: Option<&Path>) -> Result<Value, String> {
    fs::create_dir_all(backup_dir(base_dir)).map_err(|e| e.to_string())?;
    let file = backup_dir(base_dir).join(format!("memory-{}.db", stamp(now)));
    if file.exists() {
        let _ = fs::remove_file(&file);
    }
    let size = db.backup_to(&file)?;
    let pruned = prune_backups(base_dir);
    let mirrored = mirror_dir.and_then(|dir| mirror_backup(&file, dir, 2));
    Ok(json!({
        "file": file.to_string_lossy(),
        "size": size,
        "pruned": pruned,
        "mirrored": mirrored.map(|p| p.to_string_lossy().to_string()),
    }))
}

/// Opens a backup to see whether it really works (read-only).
pub fn verify_backup(file: &Path) -> Value {
    match MemoryDb::open_readonly(file) {
        Err(error) => json!({ "ok": false, "error": error }),
        Ok(db) => {
            let healthy = db.quick_check();
            let version = db.user_version();
            let count = |table: &str| -> i64 {
                db.conn.query_row(&format!("select count(*) from {table}"), [], |row| row.get(0)).unwrap_or(0)
            };
            json!({ "ok": healthy, "turns": count("turns"), "memories": count("memories"), "version": version })
        }
    }
}

/// Is it time for a backup? (the last one is older than the interval)
pub fn backup_due(base_dir: &Path, now: i64) -> bool {
    match list_backups(base_dir).first() {
        Some(latest) => now - latest.at >= BACKUP_MIN_INTERVAL_MS,
        None => true,
    }
}
