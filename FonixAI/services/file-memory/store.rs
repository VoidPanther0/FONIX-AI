// Port of FONIX-GEN1/Fonix/services/file-memory/store.js.
//
// The memory folder engine: one directory of Markdown notes plus MEMORY.md,
// with the Anthropic memory-tool commands (view / create / str_replace /
// insert / delete / rename), a Claude-Code-style Grep, the Memory page
// operations (list / read / write / delete / bulk import) and the three guards
// (path stays inside /memories, atomic writes, size limits). Fully ported; the
// EventEmitter is a callback and the async write queue is unnecessary because
// the Rust methods are synchronous (callers hold &mut).
// shortcut: the grep regex engine is a small subset (no groups, alternation,
// backreferences or lookaround) until a regex dependency is available, and
// lengths count characters, not JS UTF-16 code units.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::official;

#[derive(Clone, Copy)]
pub struct Limits {
    pub file_chars: usize,
    pub files: usize,
    pub depth: usize,
    pub segment_chars: usize,
    pub name_chars: usize,
    pub description_chars: usize,
    pub grep_columns: usize,
}

pub const LIMITS: Limits = Limits {
    file_chars: 60_000,
    files: 5_000,
    depth: 6,
    segment_chars: 120,
    name_chars: 120,
    description_chars: 400,
    grep_columns: 500,
};

pub const INDEX_FILE: &str = official::INDEX_FILE;
pub const VIRTUAL_ROOT: &str = official::VIRTUAL_ROOT;
pub const COMMANDS: [&str; 6] = ["view", "create", "str_replace", "insert", "delete", "rename"];

const IMAGE_ONLY_APP: &str = "Error: pictures in memory are saved by Fonix itself (remember_photo). Write the story in the photo's .md note instead.";

#[derive(Debug, Clone)]
pub struct MemoryError(pub String);

impl MemoryError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for MemoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MemoryError {}

impl From<MemoryError> for String {
    fn from(err: MemoryError) -> Self {
        err.0
    }
}

#[derive(Clone, Debug)]
pub struct Target {
    pub rel: String,
    pub abs: PathBuf,
    pub is_root: bool,
    pub is_index: bool,
    pub virtual_path: String,
}

#[derive(Clone)]
pub struct Note {
    pub rel: String,
    pub path: String,
    pub mtime_ms: f64,
    pub size: u64,
    pub name: String,
    pub description: String,
    pub note_type: String,
    pub has_header: bool,
    pub image: String,
}

#[derive(Clone)]
struct CacheEntry {
    mtime_ms: f64,
    size: u64,
    name: String,
    description: String,
    note_type: String,
    has_header: bool,
    image: String,
}

enum Fail {
    Memory(String),
    Io(io::Error),
}

impl From<MemoryError> for Fail {
    fn from(err: MemoryError) -> Self {
        Fail::Memory(err.0)
    }
}

impl From<io::Error> for Fail {
    fn from(err: io::Error) -> Self {
        Fail::Io(err)
    }
}

pub struct FileMemory {
    pub dir: PathBuf,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    log: Arc<dyn Fn(&str, &str) + Send + Sync>,
    changed: Option<Arc<dyn Fn(&Value) + Send + Sync>>,
    cache: HashMap<String, CacheEntry>,
    real_root: Option<PathBuf>,
}

impl FileMemory {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            now: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0)
            }),
            log: Arc::new(|_, _| {}),
            changed: None,
            cache: HashMap::new(),
            real_root: None,
        }
    }

    pub fn set_now(&mut self, now: Arc<dyn Fn() -> i64 + Send + Sync>) {
        self.now = now;
    }

    pub fn set_log(&mut self, log: Arc<dyn Fn(&str, &str) + Send + Sync>) {
        self.log = log;
    }

    pub fn on_changed(&mut self, callback: Arc<dyn Fn(&Value) + Send + Sync>) {
        self.changed = Some(callback);
    }

    fn now_ms(&self) -> i64 {
        (self.now.as_ref())()
    }

    fn log(&self, level: &str, message: &str) {
        (self.log.as_ref())(level, message);
    }

    pub fn emit_changed(&self, info: Value) {
        if let Some(callback) = &self.changed {
            callback.as_ref()(&info);
        }
    }

    /// Folder bana do aur purani adhoori temp files saaf karo. MEMORY.md NAHI banti.
    pub fn ensure(&mut self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        if let Ok(real) = fs::canonicalize(&self.dir) {
            self.real_root = Some(real);
        }
        let cutoff = self.now_ms() as f64 - 60_000.0;
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.contains(".tmp-") {
                    continue;
                }
                let file = self.dir.join(&name);
                let Ok(meta) = fs::metadata(&file) else { continue };
                if mtime_ms(&meta) < cutoff {
                    let _ = fs::remove_file(&file);
                }
            }
        }
        Ok(())
    }

    pub fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE)
    }

    fn abs_of(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    fn stat(&self, abs: &Path) -> Option<fs::Metadata> {
        fs::metadata(abs).ok()
    }

    // ── Raaste ────────────────────────────────────────────────────────────────

    /// Model ka raasta ("/memories/ammi.md") → folder ke andar ki asal jagah.
    pub fn resolve(&self, input: &str) -> Result<Target, MemoryError> {
        let raw = input.trim();
        let decoded = percent_decode(raw).unwrap_or_else(|| raw.to_string());
        let unified = decoded.replace('\\', "/");
        if !unified.starts_with(VIRTUAL_ROOT)
            || (unified.len() > VIRTUAL_ROOT.len()
                && unified.as_bytes().get(VIRTUAL_ROOT.len()) != Some(&b'/'))
        {
            return Err(MemoryError::new(official::memory_tool::must_start_with_root(raw)));
        }
        let parts: Vec<&str> = unified[VIRTUAL_ROOT.len()..]
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() > LIMITS.depth {
            return Err(MemoryError::new(format!(
                "Path {raw} is nested too deep (at most {} levels inside {VIRTUAL_ROOT}).",
                LIMITS.depth
            )));
        }
        for seg in &parts {
            if *seg == "." || *seg == ".." {
                return Err(MemoryError::new(official::memory_tool::escapes(raw)));
            }
            let bad = seg.starts_with('.')
                || seg.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\'))
                || seg.ends_with('.')
                || seg.ends_with(' ')
                || reserved_name(seg)
                || seg.chars().count() > LIMITS.segment_chars
                || seg.chars().any(|c| is_control(c as u32));
            if bad {
                return Err(MemoryError::new(format!(
                    "Path {raw} is not a usable memory file name. Use letters, numbers and dashes, like {VIRTUAL_ROOT}/sister-ayesha.md."
                )));
            }
        }
        let rel = parts.join("/");
        let mut abs = self.dir.clone();
        for part in &parts {
            abs.push(part);
        }
        if abs != self.dir && !abs.starts_with(&self.dir) {
            return Err(MemoryError::new(official::memory_tool::escapes(raw)));
        }
        self.assert_real_inside(&abs, raw)?;
        Ok(Target {
            is_root: parts.is_empty(),
            is_index: parts.len() == 1 && parts[0].eq_ignore_ascii_case(INDEX_FILE),
            virtual_path: if rel.is_empty() {
                VIRTUAL_ROOT.to_string()
            } else {
                format!("{VIRTUAL_ROOT}/{rel}")
            },
            rel,
            abs,
        })
    }

    /// Folder ke andar koi junction/symlink bahar le jaye — wo bhi rad.
    fn assert_real_inside(&self, abs: &Path, raw: &str) -> Result<(), MemoryError> {
        let root = match &self.real_root {
            Some(root) => root.clone(),
            None => fs::canonicalize(&self.dir).unwrap_or_else(|_| self.dir.clone()),
        };
        let mut probe = abs.to_path_buf();
        while !probe.exists() {
            match probe.parent() {
                Some(parent) if parent != probe.as_path() => probe = parent.to_path_buf(),
                _ => return Ok(()),
            }
        }
        let real = fs::canonicalize(&probe)
            .map_err(|_| MemoryError::new(official::memory_tool::escapes(raw)))?;
        let real_key = path_key(&real);
        let root_key = path_key(&root);
        let under = real_key.starts_with(&format!("{root_key}{}", std::path::MAIN_SEPARATOR));
        if real_key != root_key && !under {
            return Err(MemoryError::new(official::memory_tool::escapes(raw)));
        }
        Ok(())
    }

    // ── Notes ki fehrist ─────────────────────────────────────────────────────

    /// Sab notes (MEMORY.md ke siwa), naye pehle. Badli hui file hi dobara parhi jati hai.
    pub fn scan(&mut self) -> Vec<Note> {
        if self.real_root.is_none() {
            let _ = self.ensure();
        }
        let dir = self.dir.clone();
        let mut rels: Vec<String> = Vec::new();
        self.walk(&dir, "", 0, &mut rels, &|name: &str| {
            name.to_ascii_lowercase().ends_with(".md")
        });
        let mut seen: HashSet<String> = HashSet::new();
        let mut notes: Vec<Note> = Vec::new();
        for rel in rels {
            if !rel.contains('/') && rel.eq_ignore_ascii_case(INDEX_FILE) {
                continue;
            }
            seen.insert(rel.clone());
            let abs = self.abs_of(&rel);
            let Ok(stat) = fs::metadata(&abs) else { continue };
            let mtime = mtime_ms(&stat);
            let size = stat.len();
            let mut meta = self.cache.get(&rel).cloned();
            let stale = meta
                .as_ref()
                .map(|m| m.mtime_ms != mtime || m.size != size)
                .unwrap_or(true);
            if stale {
                let Ok(bytes) = fs::read(&abs) else { continue };
                let raw = String::from_utf8_lossy(&bytes);
                let parsed = parse_note(&raw);
                let image = parsed
                    .get("fields")
                    .and_then(|f| f.get("image"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let image = if note_image_name(&image) { image } else { String::new() };
                let entry = CacheEntry {
                    mtime_ms: mtime,
                    size,
                    name: str_field(&parsed, "name"),
                    description: str_field(&parsed, "description"),
                    note_type: str_field(&parsed, "type"),
                    has_header: parsed.get("hasHeader").and_then(Value::as_bool).unwrap_or(false),
                    image,
                };
                self.cache.insert(rel.clone(), entry.clone());
                meta = Some(entry);
            }
            if let Some(meta) = meta {
                notes.push(Note {
                    rel: rel.clone(),
                    path: format!("{VIRTUAL_ROOT}/{rel}"),
                    mtime_ms: meta.mtime_ms,
                    size: meta.size,
                    name: meta.name,
                    description: meta.description,
                    note_type: meta.note_type,
                    has_header: meta.has_header,
                    image: meta.image,
                });
            }
        }
        let cached: Vec<String> = self.cache.keys().cloned().collect();
        for rel in cached {
            if !seen.contains(&rel) {
                self.cache.remove(&rel);
            }
        }
        notes.sort_by(|a, b| {
            b.mtime_ms
                .partial_cmp(&a.mtime_ms)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.rel.cmp(&b.rel))
        });
        notes
    }

    /// Chhupi cheezein, symlink aur node_modules chhor kar har file.
    fn walk(
        &self,
        dir_abs: &Path,
        rel_prefix: &str,
        depth: usize,
        out: &mut Vec<String>,
        accept: &dyn Fn(&str) -> bool,
    ) {
        let Ok(entries) = fs::read_dir(dir_abs) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            let Ok(file_type) = entry.file_type() else { continue };
            if file_type.is_symlink() {
                continue;
            }
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };
            if file_type.is_dir() {
                if depth + 1 < LIMITS.depth {
                    self.walk(&entry.path(), &rel, depth + 1, out, accept);
                }
                continue;
            }
            if file_type.is_file() && accept(&name) {
                out.push(rel);
            }
        }
    }

    // ── Fehrist (MEMORY.md) ───────────────────────────────────────────────────

    /// Disk wali MEMORY.md jaisi hai ('' = nahi hai).
    pub fn read_index(&self) -> String {
        read_text(&self.index_path()).unwrap_or_default()
    }

    /// MEMORY.md na ho magar notes hon to notes se fehrist bana do (backfill).
    pub fn ensure_index(&mut self) -> bool {
        if self.index_path().exists() {
            return false;
        }
        let notes = self.scan();
        if notes.is_empty() {
            return false;
        }
        let payload: Vec<Value> = notes
            .iter()
            .map(|note| json!({ "rel": note.rel, "description": note.description }))
            .collect();
        let content = official::backfill_index(&payload)
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if content.is_empty() {
            return false;
        }
        // "wx": beech mein kisi aur (SDK) ne bana di ho to us ki rehne do.
        use std::io::Write;
        match fs::OpenOptions::new().write(true).create_new(true).open(self.index_path()) {
            Ok(mut file) => {
                if file.write_all(content.as_bytes()).is_err() {
                    return false;
                }
            }
            Err(err) => {
                if err.kind() != io::ErrorKind::AlreadyExists {
                    self.log("warn", &format!("[FileMemory] MEMORY.md nahi bani: {err}"));
                }
                return false;
            }
        }
        self.emit_changed(json!({ "op": "index", "path": format!("{VIRTUAL_ROOT}/{INDEX_FILE}") }));
        true
    }

    /// Prompt mein jane wali fehrist — CLI ki 200 lines / 25,000 huroof hadd ke saath.
    pub fn prompt_index(&self) -> String {
        official::load_index(&self.read_index())
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    /// In notes ki line fehrist ke aakhir mein jor do (jo pehle se likhi ho wo chhor kar).
    pub fn add_pointers(&mut self, notes: &[Value]) -> usize {
        let current = self.read_index();
        let mut lines: Vec<String> = Vec::new();
        for note in notes {
            let rel = note.get("rel").and_then(Value::as_str).unwrap_or("");
            if self.index_mentions(&current, rel)
                || lines.iter().any(|line| line.contains(format!("]({rel})").as_str()))
            {
                continue;
            }
            if let Value::String(line) = official::backfill_line(note) {
                lines.push(line);
            }
        }
        if lines.is_empty() {
            return 0;
        }
        let base = if !current.is_empty() && !current.ends_with('\n') {
            format!("{current}\n")
        } else {
            current
        };
        let text = format!("{base}{}\n", lines.join("\n"));
        if let Err(err) = write_atomic(&self.index_path(), text.as_bytes()) {
            self.log("warn", &format!("[FileMemory] fehrist nahi likhi gayi: {err}"));
            return 0;
        }
        lines.len()
    }

    /// Fehrist se wo lines hata do jo is note ki taraf ishara karti hain.
    pub fn remove_pointers(&mut self, rel: &str) -> usize {
        let current = self.read_index();
        if current.is_empty() {
            return 0;
        }
        let mut kept: Vec<&str> = Vec::new();
        let mut removed = 0;
        for line in current.split('\n') {
            if self.line_links(line, rel) {
                removed += 1;
                continue;
            }
            kept.push(line);
        }
        if removed > 0 {
            let _ = write_atomic(&self.index_path(), kept.join("\n").as_bytes());
        }
        removed
    }

    /// Taiyar lines fehrist ke aakhir mein. Jis note ki line pehle se ho wo dobara nahi.
    pub fn append_index_lines(&mut self, lines: &[String]) -> usize {
        let current = self.read_index();
        let mut fresh: Vec<String> = Vec::new();
        for line in lines {
            let text: String = line
                .chars()
                .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
                .collect();
            let text = text.trim().to_string();
            if text.is_empty() {
                continue;
            }
            let links = links_in_line(&text);
            if links.iter().any(|rel| self.index_mentions(&current, rel)) {
                continue;
            }
            fresh.push(text);
        }
        if fresh.is_empty() {
            return 0;
        }
        let base = if !current.is_empty() && !current.ends_with('\n') {
            format!("{current}\n")
        } else {
            current
        };
        let _ = write_atomic(&self.index_path(), format!("{base}{}\n", fresh.join("\n")).as_bytes());
        fresh.len()
    }

    /// Note ke `image:` wali tasveer (usi folder mein) — note mitane par saath mit-ti hai.
    fn note_image(&self, target: &Target) -> Option<Target> {
        if !target.abs.to_string_lossy().to_ascii_lowercase().ends_with(".md") {
            return None;
        }
        let raw = read_text(&target.abs)?;
        let parsed = parse_note(&raw);
        let name = parsed
            .get("fields")
            .and_then(|f| f.get("image"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !note_image_name(&name) {
            return None;
        }
        let rel = match target.rel.rsplit_once('/') {
            Some((dir, _)) => format!("{dir}/{name}"),
            None => name,
        };
        let image = self.resolve(&format!("{VIRTUAL_ROOT}/{rel}")).ok()?;
        image.abs.exists().then_some(image)
    }

    fn line_links(&self, line: &str, rel: &str) -> bool {
        if rel.is_empty() {
            return false;
        }
        let target = rel.to_lowercase();
        links_in_line(line).iter().any(|link| {
            let link = link.as_str();
            let link = link.strip_prefix("./").or_else(|| link.strip_prefix('/')).unwrap_or(link);
            let link = strip_prefix_ci(link, "memories/").unwrap_or(link);
            link.to_lowercase() == target
        })
    }

    fn index_mentions(&self, index_text: &str, rel: &str) -> bool {
        index_text.split('\n').any(|line| self.line_links(line, rel))
    }

    // ── Darwaza: Anthropic memory tool ────────────────────────────────────────

    pub fn command(&mut self, input: &Value, ctx: &Value) -> Value {
        let empty = json!({});
        let args = if input.is_object() { input } else { &empty };
        let cmd = args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !COMMANDS.contains(&cmd.as_str()) {
            let shown = if cmd.is_empty() { "(none)" } else { cmd.as_str() };
            return json!({ "ok": false, "text": official::memory_tool::unknown_command(shown) });
        }
        match self.run_command(&cmd, args, ctx) {
            Ok(value) => value,
            Err(Fail::Memory(message)) => json!({ "ok": false, "text": message }),
            Err(Fail::Io(err)) => {
                self.log("error", &format!("[FileMemory] {cmd} nakaam: {err}"));
                let code = err
                    .raw_os_error()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "error".to_string());
                json!({
                    "ok": false,
                    "text": format!("Error: the memory could not do that right now ({code}). Try again in a moment.")
                })
            }
        }
    }

    fn run_command(&mut self, cmd: &str, args: &Value, ctx: &Value) -> Result<Value, Fail> {
        match cmd {
            "view" => self.op_view(args),
            "create" => self.op_create(args, ctx),
            "str_replace" => self.op_str_replace(args, ctx),
            "insert" => self.op_insert(args, ctx),
            "delete" => self.op_delete(args),
            "rename" => self.op_rename(args),
            _ => Err(Fail::Memory(official::memory_tool::unknown_command(cmd))),
        }
    }

    fn op_view(&mut self, args: &Value) -> Result<Value, Fail> {
        let target = self.resolve(args.get("path").and_then(Value::as_str).unwrap_or(""))?;
        let Some(stat) = self.stat(&target.abs) else {
            return Err(MemoryError::new(official::memory_tool::not_found(&target.virtual_path)).into());
        };

        if stat.is_dir() {
            let mut lines =
                vec![format!("{}\t{}", official::format_list_size(stat.len()), target.virtual_path)];
            self.collect_dir(&target.abs, &target.virtual_path, "", 1, &mut lines);
            return Ok(json!({
                "ok": true,
                "text": format!("{}\n{}", official::memory_tool::dir_header(&target.virtual_path), lines.join("\n"))
            }));
        }

        if is_image_file(&target.abs.to_string_lossy()) {
            let note = replace_extension(&target.virtual_path, ".md");
            return Ok(json!({
                "ok": true,
                "text": format!(
                    "{} is a picture ({}). Its memory — what it shows, who is in it, the story — is in {}.",
                    target.virtual_path,
                    official::format_list_size(stat.len()),
                    note
                )
            }));
        }

        let bytes = fs::read(&target.abs)?;
        let content = String::from_utf8_lossy(&bytes).to_string();
        let mut lines: Vec<String> = content.split('\n').map(str::to_string).collect();
        if lines.len() > 1 && lines.last().map(String::as_str) == Some("") {
            lines.pop();
        }
        if lines.len() > 999_999 {
            return Err(MemoryError::new(official::memory_tool::too_many_lines(&target.virtual_path)).into());
        }
        let mut start = 1usize;
        let mut from = 0usize;
        let mut to = lines.len();
        if let Some(range) = args.get("view_range").and_then(Value::as_array) {
            if range.len() == 2 {
                if let (Some(a), Some(b)) = (trunc_number(&range[0]), trunc_number(&range[1])) {
                    from = (a.max(1) - 1) as usize;
                    from = from.min(lines.len());
                    // JS slice: -1 = end of file, any other negative counts from the end.
                    let end: i64 = if b == -1 {
                        lines.len() as i64
                    } else if b < 0 {
                        lines.len() as i64 + b
                    } else {
                        b
                    };
                    to = end.clamp(0, lines.len() as i64) as usize;
                    to = to.max(from.min(lines.len()));
                    start = from + 1;
                }
            }
        }
        let shown = &lines[from..to];

        let mut body = String::new();
        let mut cut = 0usize;
        for (i, line) in shown.iter().enumerate() {
            let numbered = official::numbered_line(i + start, line);
            if body.chars().count() + numbered.chars().count() + 1
                > official::memory_tool::VIEW_CHARS
                && !body.is_empty()
            {
                cut = i + start;
                break;
            }
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(&numbered);
        }
        if cut > 0 {
            body.push_str(&format!(
                "\n[Truncated at line {} of {} (16,000 characters) — use view_range to read the rest.]",
                cut - 1,
                lines.len()
            ));
        }
        let age = if target.is_index {
            String::new()
        } else {
            official::age_note(Some(mtime_ms(&stat)), self.now_ms() as f64)
        };
        Ok(json!({
            "ok": true,
            "text": format!("{age}{}\n{body}", official::memory_tool::file_header(&target.virtual_path))
        }))
    }

    fn collect_dir(
        &self,
        dir_abs: &Path,
        virtual_base: &str,
        rel_prefix: &str,
        depth: usize,
        lines: &mut Vec<String>,
    ) {
        if depth > 2 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir_abs) else { return };
        let mut entries: Vec<fs::DirEntry> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                continue;
            }
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };
            let Ok(item_stat) = fs::metadata(entry.path()) else { continue };
            if item_stat.is_dir() {
                lines.push(format!(
                    "{}\t{virtual_base}/{rel}/",
                    official::format_list_size(item_stat.len())
                ));
                if depth < 2 {
                    self.collect_dir(&entry.path(), virtual_base, &rel, depth + 1, lines);
                }
            } else if item_stat.is_file() {
                lines.push(format!(
                    "{}\t{virtual_base}/{rel}",
                    official::format_list_size(item_stat.len())
                ));
            }
        }
    }

    fn file_target(&self, path_arg: Option<&str>) -> Result<Target, MemoryError> {
        let target = self.resolve(path_arg.unwrap_or(""))?;
        if target.is_root {
            return Err(MemoryError::new(official::memory_tool::file_missing(&target.virtual_path)));
        }
        Ok(target)
    }

    fn text_target(&self, path_arg: Option<&str>) -> Result<Target, MemoryError> {
        let target = self.file_target(path_arg)?;
        if is_image_file(&target.abs.to_string_lossy()) {
            return Err(MemoryError::new(IMAGE_ONLY_APP));
        }
        Ok(target)
    }

    fn check_size(&self, text: &str, virtual_path: &str) -> Result<(), MemoryError> {
        let length = text.chars().count();
        if length > LIMITS.file_chars {
            return Err(MemoryError::new(format!(
                "Error: {virtual_path} would be {length} characters; the limit is {}. Keep each memory to one fact and move detail into separate files.",
                LIMITS.file_chars
            )));
        }
        Ok(())
    }

    /// CLI jo likhai par karta hai: note par mohar (MEMORY.md par nahi).
    fn prepare(&self, target: &Target, text: &str, ctx: &Value) -> String {
        if target.is_index {
            return text.to_string();
        }
        official::stamp_note(
            text,
            &json!({ "sessionId": ctx.get("sessionId").cloned(), "now": self.now_ms() }),
        )
    }

    /// CLI jo MEMORY.md ki likhai ke baad kehta hai.
    fn with_index_notice(&self, target: &Target, text: &str) -> String {
        if !target.is_index {
            return text.to_string();
        }
        let notice = official::index_write_notice(&self.read_index(), INDEX_FILE);
        match notice.get("text").and_then(Value::as_str) {
            Some(notice) => format!("{text}\n\n{notice}"),
            None => text.to_string(),
        }
    }

    fn done(&self, target: &Target, op: &str, text: &str) -> Value {
        self.emit_changed(json!({ "op": op, "path": target.virtual_path.clone() }));
        json!({
            "ok": true,
            "text": self.with_index_notice(target, text),
            "changed": target.virtual_path
        })
    }

    fn op_create(&mut self, args: &Value, ctx: &Value) -> Result<Value, Fail> {
        let target = self.text_target(args.get("path").and_then(Value::as_str))?;
        if target.abs.exists() {
            return Err(MemoryError::new(official::memory_tool::exists(&target.virtual_path)).into());
        }
        let text = args.get("file_text").and_then(Value::as_str).unwrap_or("");
        self.check_size(text, &target.virtual_path)?;
        if self.scan().len() >= LIMITS.files {
            return Err(MemoryError::new(
                "Error: the memory directory is full. Merge or delete files that are no longer relevant first.",
            )
            .into());
        }
        if let Some(parent) = target.abs.parent() {
            fs::create_dir_all(parent)?;
        }
        let prepared = self.prepare(&target, text, ctx);
        write_atomic(&target.abs, prepared.as_bytes())?;
        Ok(self.done(&target, "create", &official::memory_tool::created(&target.virtual_path)))
    }

    fn read_existing(
        &self,
        target: &Target,
        missing: fn(&str) -> String,
    ) -> Result<String, Fail> {
        let Some(stat) = self.stat(&target.abs) else {
            return Err(MemoryError::new(missing(&target.virtual_path)).into());
        };
        if !stat.is_file() {
            return Err(MemoryError::new(missing(&target.virtual_path)).into());
        }
        let bytes = fs::read(&target.abs)?;
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    fn op_str_replace(&mut self, args: &Value, ctx: &Value) -> Result<Value, Fail> {
        let target = self.text_target(args.get("path").and_then(Value::as_str))?;
        let content =
            self.read_existing(&target, official::memory_tool::file_missing)?;
        let old = args.get("old_str").and_then(Value::as_str).unwrap_or("");
        let new = args.get("new_str").and_then(Value::as_str).unwrap_or("");
        let hits = occurrences(&content, old);
        if hits.is_empty() {
            return Err(MemoryError::new(official::memory_tool::no_match(old, &target.virtual_path)).into());
        }
        if hits.len() > 1 {
            let lines: Vec<usize> = hits.iter().map(|i| line_of(&content, *i) + 1).collect();
            return Err(MemoryError::new(official::memory_tool::many_matches(old, &lines)).into());
        }
        let first = hits[0];
        let next = format!("{}{}{}", &content[..first], new, &content[first + old.len()..]);
        self.check_size(&next, &target.virtual_path)?;
        let written = self.prepare(&target, &next, ctx);
        write_atomic(&target.abs, written.as_bytes())?;

        // Snippet reference handler ki tarah (badli line ke 2 upar / 2 neeche).
        let mut changed_line = line_of(&next, first) as i64;
        let fm_next = frontmatter_lines(&next) as i64;
        if changed_line >= fm_next {
            changed_line += frontmatter_lines(&written) as i64 - fm_next;
        }
        let final_lines: Vec<&str> = written.split('\n').collect();
        let from = (changed_line - 2).max(0) as usize;
        let to = ((changed_line + 3).max(0) as usize).min(final_lines.len());
        let mut snippet: Vec<String> = Vec::new();
        let mut n = from + 1;
        while n <= to {
            if n >= 1 && n <= final_lines.len() {
                snippet.push(official::numbered_line(n, final_lines[n - 1]));
            }
            n += 1;
        }
        Ok(self.done(
            &target,
            "update",
            &format!(
                "{} {}\n{}",
                official::memory_tool::edited(),
                official::memory_tool::snippet_header(),
                snippet.join("\n")
            ),
        ))
    }

    fn op_insert(&mut self, args: &Value, ctx: &Value) -> Result<Value, Fail> {
        let target = self.text_target(args.get("path").and_then(Value::as_str))?;
        let content = self.read_existing(&target, official::memory_tool::path_missing)?;
        let mut lines: Vec<String> = content.split('\n').map(str::to_string).collect();
        if lines.len() > 1 && lines.last().map(String::as_str) == Some("") {
            lines.pop();
        }
        let at_value = args.get("insert_line");
        let at = at_value.and_then(integer_number);
        let Some(at) = at.filter(|at| *at >= 0 && (*at as usize) <= lines.len()) else {
            let shown = at_value.map(js_display).unwrap_or_else(|| "undefined".to_string());
            return Err(MemoryError::new(official::memory_tool::bad_insert_line(&shown, lines.len())).into());
        };
        let insert_text = args.get("insert_text").and_then(Value::as_str).unwrap_or("");
        lines.insert(at as usize, insert_text.trim_end_matches('\n').to_string());
        let mut next = lines.join("\n");
        if !next.ends_with('\n') {
            next.push('\n');
        }
        self.check_size(&next, &target.virtual_path)?;
        let written = self.prepare(&target, &next, ctx);
        write_atomic(&target.abs, written.as_bytes())?;
        Ok(self.done(&target, "update", &official::memory_tool::inserted(&target.virtual_path)))
    }

    fn op_delete(&mut self, args: &Value) -> Result<Value, Fail> {
        let target = self.resolve(args.get("path").and_then(Value::as_str).unwrap_or(""))?;
        if target.is_root {
            return Err(MemoryError::new(official::memory_tool::cannot_delete_root()).into());
        }
        let Some(stat) = self.stat(&target.abs) else {
            return Err(MemoryError::new(official::memory_tool::path_missing(&target.virtual_path)).into());
        };
        let image = if stat.is_file() { self.note_image(&target) } else { None };
        if stat.is_dir() {
            if let Err(err) = fs::remove_dir_all(&target.abs) {
                if err.kind() != io::ErrorKind::NotFound {
                    return Err(Fail::Io(err));
                }
            }
        } else {
            fs::remove_file(&target.abs)?;
        }
        // Tasveer wali yaad bhooli: us ki tasveer bhi.
        if let Some(image) = image {
            let _ = fs::remove_file(&image.abs);
        }
        self.emit_changed(json!({ "op": "delete", "path": target.virtual_path.clone() }));
        Ok(json!({
            "ok": true,
            "text": official::memory_tool::deleted(&target.virtual_path),
            "changed": target.virtual_path
        }))
    }

    fn op_rename(&mut self, args: &Value) -> Result<Value, Fail> {
        let from = self.resolve(args.get("old_path").and_then(Value::as_str).unwrap_or(""))?;
        let to = self.resolve(args.get("new_path").and_then(Value::as_str).unwrap_or(""))?;
        if from.is_root {
            return Err(MemoryError::new(official::memory_tool::cannot_rename_root()).into());
        }
        if to.is_root {
            return Err(MemoryError::new(official::memory_tool::destination_exists(&to.virtual_path)).into());
        }
        if is_image_file(&from.abs.to_string_lossy()) || is_image_file(&to.abs.to_string_lossy()) {
            return Err(MemoryError::new(IMAGE_ONLY_APP).into());
        }
        if self.stat(&from.abs).is_none() {
            return Err(MemoryError::new(official::memory_tool::path_missing(&from.virtual_path)).into());
        }
        if self.stat(&to.abs).is_some() {
            return Err(MemoryError::new(official::memory_tool::destination_exists(&to.virtual_path)).into());
        }
        if let Some(parent) = to.abs.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&from.abs, &to.abs)?;
        self.emit_changed(json!({ "op": "rename", "path": to.virtual_path.clone(), "from": from.virtual_path.clone() }));
        Ok(json!({
            "ok": true,
            "text": self.with_index_notice(&to, &official::memory_tool::renamed(&from.virtual_path, &to.virtual_path)),
            "changed": to.virtual_path
        }))
    }

    // ── Grep ─────────────────────────────────────────────────────────────────

    pub fn grep(&mut self, input: &Value) -> Value {
        match self.grep_inner(input) {
            Ok(text) => json!({ "ok": true, "text": text }),
            Err(Fail::Memory(message)) => json!({ "ok": false, "text": message }),
            Err(Fail::Io(err)) => {
                self.log("error", &format!("[FileMemory] grep nakaam: {err}"));
                json!({ "ok": false, "text": "Error: the memory search did not work right now. Try again in a moment." })
            }
        }
    }

    fn grep_inner(&self, input: &Value) -> Result<String, Fail> {
        let mut source = input.get("pattern").and_then(Value::as_str).unwrap_or("").to_string();
        if source.is_empty() {
            return Err(MemoryError::new("Error: pattern is required.").into());
        }
        let mut case_insensitive = false;
        if let Some(rest) = source.strip_prefix("(?i)") {
            source = rest.to_string();
            case_insensitive = true;
        }
        if input.get("case_insensitive").and_then(Value::as_bool) == Some(true)
            || input.get("-i").and_then(Value::as_bool) == Some(true)
        {
            case_insensitive = true;
        }
        let regex = MiniRegex::new(&source, case_insensitive).map_err(|err| {
            MemoryError::new(format!("Error: invalid regular expression: {}", one_line(&err, 200)))
        })?;

        let mode = input
            .get("output_mode")
            .and_then(Value::as_str)
            .filter(|mode| matches!(*mode, "content" | "count" | "files_with_matches"))
            .unwrap_or("files_with_matches");
        let limit = match input.get("head_limit") {
            None | Some(Value::Null) => official::grep_result::DEFAULT_LIMIT,
            Some(value) => match json_number(value) {
                Some(n) if n.is_finite() && n.fract() == 0.0 && n >= 0.0 => n as usize,
                _ => official::grep_result::DEFAULT_LIMIT,
            },
        };
        let offset = match input.get("offset") {
            Some(value) => match json_number(value) {
                Some(n) if n.is_finite() && n.fract() == 0.0 && n > 0.0 => n as usize,
                _ => 0,
            },
            None => 0,
        };
        let context = input
            .get("context")
            .filter(|value| !value.is_null())
            .or_else(|| input.get("-C"))
            .and_then(json_number)
            .map(|n| if n.is_finite() { n.trunc().clamp(0.0, 20.0) as usize } else { 0 })
            .unwrap_or(0);

        let base = self.resolve(input.get("path").and_then(Value::as_str).unwrap_or(VIRTUAL_ROOT))?;
        let Some(base_stat) = self.stat(&base.abs) else {
            return Err(MemoryError::new(format!("Path does not exist: {}.", base.virtual_path)).into());
        };
        let mut rels: Vec<String> = Vec::new();
        if base_stat.is_dir() {
            let depth = if base.rel.is_empty() { 0 } else { base.rel.split('/').count() };
            self.walk(&base.abs, &base.rel, depth, &mut rels, &|name: &str| {
                !is_image_file(name)
            });
        } else if !is_image_file(&base.abs.to_string_lossy()) {
            rels.push(base.rel.clone());
        }

        if let Some(glob) = input.get("glob").and_then(Value::as_str).map(str::trim).filter(|g| !g.is_empty()) {
            let mut globs: Vec<Glob> = Vec::new();
            for token in glob.split_whitespace() {
                if token.contains('{') {
                    globs.push(glob_to_regexp(token));
                } else {
                    for part in token.split(',') {
                        if !part.is_empty() {
                            globs.push(glob_to_regexp(part));
                        }
                    }
                }
            }
            rels.retain(|rel| {
                let name = rel.rsplit('/').next().unwrap_or(rel.as_str());
                globs.iter().any(|glob| glob.test(rel) || glob.test(name))
            });
        }

        struct GrepFile {
            rel: String,
            virtual_path: String,
            lines: Vec<String>,
            matched: Vec<usize>,
            mtime_ms: f64,
        }
        let mut files: Vec<GrepFile> = Vec::new();
        for rel in rels {
            let abs = self.abs_of(&rel);
            let Ok(bytes) = fs::read(&abs) else { continue };
            let text = to_lf(&String::from_utf8_lossy(&bytes));
            let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
            if lines.len() > 1 && lines.last().map(String::as_str) == Some("") {
                lines.pop();
            }
            let matched: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| regex.test(line.as_str()))
                .map(|(i, _)| i)
                .collect();
            if matched.is_empty() {
                continue;
            }
            let mtime = fs::metadata(&abs).map(|m| mtime_ms(&m)).unwrap_or(0.0);
            files.push(GrepFile {
                virtual_path: format!("{VIRTUAL_ROOT}/{rel}"),
                rel,
                lines,
                matched,
                mtime_ms: mtime,
            });
        }
        // Claude Code ka Grep: files naye pehle.
        files.sort_by(|a, b| {
            b.mtime_ms
                .partial_cmp(&a.mtime_ms)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.rel.cmp(&b.rel))
        });

        fn page(items: &[String], limit: usize, offset: usize) -> (Vec<String>, String) {
            let sliced: Vec<String> = if limit == 0 {
                items.iter().skip(offset).cloned().collect()
            } else {
                items.iter().skip(offset).take(limit).cloned().collect()
            };
            let limited = limit != 0 && items.len().saturating_sub(offset) > limit;
            let mut notes: Vec<String> = Vec::new();
            if limited {
                notes.push(format!("limit: {limit}"));
            }
            if offset > 0 {
                notes.push(format!("offset: {offset}"));
            }
            (sliced, notes.join(", "))
        }

        if mode == "files_with_matches" {
            if files.is_empty() {
                return Ok(official::grep_result::NO_FILES.to_string());
            }
            let virtuals: Vec<String> = files.iter().map(|file| file.virtual_path.clone()).collect();
            let (sliced, note) = page(&virtuals, limit, offset);
            if sliced.is_empty() {
                return Ok(official::grep_result::NO_FILES.to_string());
            }
            let note = if note.is_empty() {
                String::new()
            } else {
                format!("[Showing results with pagination = {note}]")
            };
            return Ok(official::grep_result::files(&sliced, &note));
        }
        if mode == "count" {
            if files.is_empty() {
                return Ok(official::grep_result::NO_MATCHES.to_string());
            }
            let rows: Vec<String> = files
                .iter()
                .map(|file| format!("{}:{}", file.virtual_path, file.matched.len()))
                .collect();
            let total: usize = files.iter().map(|file| file.matched.len()).sum();
            let (sliced, note) = page(&rows, limit, offset);
            return Ok(official::grep_result::count(&sliced.join("\n"), total, files.len(), &note));
        }

        let mut out: Vec<String> = Vec::new();
        for file in &files {
            let mut show: BTreeSet<usize> = BTreeSet::new();
            for &i in &file.matched {
                let lo = i.saturating_sub(context);
                let hi = (i + context).min(file.lines.len().saturating_sub(1));
                for j in lo..=hi {
                    show.insert(j);
                }
            }
            let mut prev: Option<usize> = None;
            for j in show {
                if context > 0 {
                    if let Some(prev) = prev {
                        if j > prev + 1 {
                            out.push("--".to_string());
                        }
                    }
                }
                let line = &file.lines[j];
                let is_match = file.matched.contains(&j);
                let shown = if line.chars().count() > LIMITS.grep_columns {
                    format!("[Omitted long line with {} matches]", if is_match { 1 } else { 0 })
                } else {
                    line.clone()
                };
                let sep = if is_match { ':' } else { '-' };
                out.push(format!("{}{sep}{}{sep}{shown}", file.virtual_path, j + 1));
                prev = Some(j);
            }
        }
        if out.is_empty() {
            return Ok(official::grep_result::NO_MATCHES.to_string());
        }
        let (sliced, note) = page(&out, limit, offset);
        let text = sliced.join("\n");
        let text = if text.is_empty() { official::grep_result::NO_MATCHES.to_string() } else { text };
        Ok(official::grep_result::content(&text, &note))
    }

    // ── Hamari tahein: muntaqli, Memory page ─────────────────────────────────

    /// Ek saath kai notes (sirf muntaqli), phir fehrist ki lines.
    pub fn bulk_write(&mut self, notes: &[Value]) -> Value {
        let mut written = 0usize;
        let mut failed: Vec<Value> = Vec::new();
        let mut done: Vec<Value> = Vec::new();
        for note in notes {
            let rel = note.get("rel").and_then(Value::as_str).unwrap_or("");
            match self.bulk_write_one(note) {
                Ok((written_rel, description)) => {
                    written += 1;
                    done.push(json!({ "rel": written_rel, "description": description }));
                }
                Err(error) => failed.push(json!({ "rel": rel, "error": error })),
            }
        }
        if written > 0 {
            if !self.ensure_index() {
                self.add_pointers(&done);
            }
            self.emit_changed(json!({ "op": "import", "count": written }));
        }
        json!({ "written": written, "failed": failed })
    }

    fn bulk_write_one(&mut self, note: &Value) -> Result<(String, String), String> {
        let rel = note.get("rel").and_then(Value::as_str).unwrap_or("");
        let target = self
            .file_target(Some(&format!("{VIRTUAL_ROOT}/{rel}")))
            .map_err(|err| err.0)?;
        if target.is_index {
            return Err("MEMORY.md is the index".to_string());
        }
        let text = to_lf(note.get("text").and_then(Value::as_str).unwrap_or(""));
        self.check_size(&text, &target.virtual_path).map_err(|err| err.0)?;
        if let Some(parent) = target.abs.parent() {
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        write_atomic(&target.abs, text.as_bytes()).map_err(|err| err.to_string())?;
        if let Some(ms) = note.get("mtimeMs").and_then(Value::as_f64) {
            if ms.is_finite() && ms > 0.0 {
                set_mtime(&target.abs, ms);
            }
        }
        let description = parse_note(&text)
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok((target.rel, description))
    }

    pub fn list(&mut self) -> Vec<Value> {
        self.scan()
            .into_iter()
            .map(|note| {
                let mut obj = Map::new();
                obj.insert("path".into(), json!(note.path));
                obj.insert(
                    "name".into(),
                    json!(if note.name.is_empty() { strip_md(&note.rel) } else { note.name }),
                );
                obj.insert("description".into(), json!(note.description));
                obj.insert("type".into(), json!(note.note_type));
                obj.insert("updatedAt".into(), json!(note.mtime_ms));
                obj.insert("size".into(), json!(note.size));
                if !note.image.is_empty() {
                    obj.insert("image".into(), json!(note.image));
                }
                Value::Object(obj)
            })
            .collect()
    }

    /// Memory page: note ka poora matn (MEMORY.md bhi).
    pub fn read(&self, path_arg: &str) -> Value {
        match self.file_target(Some(path_arg)) {
            Ok(target) => match self.stat(&target.abs) {
                Some(stat) if stat.is_file() => {
                    json!({ "ok": true, "text": read_text(&target.abs).unwrap_or_default() })
                }
                _ => json!({ "ok": false, "text": official::memory_tool::not_found(&target.virtual_path) }),
            },
            Err(err) => json!({ "ok": false, "text": err.0 }),
        }
    }

    /// Memory page se user ne note badla (poora likh kar). CLI ki tarah mohar.
    pub fn write_note(&mut self, path_arg: &str, text: &str, ctx: &Value) -> Value {
        let result = (|| -> Result<Value, Fail> {
            let target = self.text_target(Some(path_arg))?;
            let body = to_lf(text);
            self.check_size(&body, &target.virtual_path)?;
            let existed = target.abs.exists();
            if let Some(parent) = target.abs.parent() {
                fs::create_dir_all(parent)?;
            }
            let prepared = self.prepare(&target, &body, ctx);
            write_atomic(&target.abs, prepared.as_bytes())?;
            if !existed && !target.is_index {
                let description = parse_note(&body)
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                self.add_pointers(&[json!({ "rel": target.rel, "description": description })]);
            }
            self.emit_changed(json!({
                "op": if existed { "update" } else { "create" },
                "path": target.virtual_path.clone()
            }));
            Ok(json!({
                "ok": true,
                "text": format!("Saved {}.", target.virtual_path),
                "changed": target.virtual_path
            }))
        })();
        match result {
            Ok(value) => value,
            Err(Fail::Memory(message)) => json!({ "ok": false, "text": message }),
            Err(Fail::Io(err)) => json!({ "ok": false, "text": err.to_string() }),
        }
    }

    /// Memory page se user ne note mitaya — fehrist se us ki line bhi.
    pub fn delete_note(&mut self, path_arg: &str) -> Value {
        let result = (|| -> Result<Value, Fail> {
            let target = self.file_target(Some(path_arg))?;
            if target.is_index {
                return Ok(json!({ "ok": false, "text": "The index cannot be deleted from here." }));
            }
            let Some(stat) = self.stat(&target.abs) else {
                return Ok(json!({ "ok": false, "text": official::memory_tool::path_missing(&target.virtual_path) }));
            };
            if !stat.is_file() {
                return Ok(json!({ "ok": false, "text": official::memory_tool::path_missing(&target.virtual_path) }));
            }
            let image = self.note_image(&target);
            fs::remove_file(&target.abs)?;
            if let Some(image) = image {
                let _ = fs::remove_file(&image.abs);
            }
            self.remove_pointers(&target.rel);
            self.emit_changed(json!({ "op": "delete", "path": target.virtual_path.clone() }));
            Ok(json!({
                "ok": true,
                "text": official::memory_tool::deleted(&target.virtual_path),
                "changed": target.virtual_path
            }))
        })();
        match result {
            Ok(value) => value,
            Err(Fail::Memory(message)) => json!({ "ok": false, "text": message }),
            Err(Fail::Io(err)) => json!({ "ok": false, "text": err.to_string() }),
        }
    }

    pub fn stats(&mut self) -> Value {
        let notes = self.scan();
        json!({
            "notes": notes.len(),
            "bytes": notes.iter().map(|note| note.size).sum::<u64>()
        })
    }
}

fn set_mtime(file: &Path, ms: f64) {
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms.max(0.0) as u64);
    if let Ok(handle) = fs::OpenOptions::new().write(true).open(file) {
        let _ = handle.set_modified(time);
    }
}

fn mtime_ms(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy().to_string();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn is_control(code: u32) -> bool {
    code < 32 || (127..=159).contains(&code)
}

fn reserved_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or("").to_ascii_lowercase();
    if matches!(stem.as_str(), "con" | "prn" | "aux" | "nul") {
        return true;
    }
    stem.len() == 4
        && (stem.starts_with("com") || stem.starts_with("lpt"))
        && stem.as_bytes()[3].is_ascii_digit()
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = *bytes.get(i + 1)? as char;
            let lo = *bytes.get(i + 2)? as char;
            let hi = hi.to_digit(16)?;
            let lo = lo.to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    if text.len() >= prefix.len() && text[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&text[prefix.len()..])
    } else {
        None
    }
}

pub fn is_image_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".webp", ".gif", ".bmp", ".heic"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn note_image_name(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else { return false };
    if stem.is_empty() || stem.chars().count() > 151 {
        return false;
    }
    let mut chars = stem.chars();
    let Some(first) = chars.next() else { return false };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-') {
        return false;
    }
    matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "webp")
}

fn replace_extension(path: &str, ext: &str) -> String {
    let slash = path.rfind('/').map(|i| i + 1).unwrap_or(0);
    match path[slash..].rfind('.') {
        Some(dot) => format!("{}{ext}", &path[..slash + dot]),
        None => format!("{path}{ext}"),
    }
}

fn strip_md(rel: &str) -> String {
    if rel.to_ascii_lowercase().ends_with(".md") {
        rel[..rel.len() - 3].to_string()
    } else {
        rel.to_string()
    }
}

/// `](...)` links ki fehrist (fehrist ki lines aur links).
fn links_in_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find("](") {
        let after = &rest[open + 2..];
        let chars: Vec<char> = after.chars().collect();
        let mut idx = 0;
        while idx < chars.len() && chars[idx].is_whitespace() {
            idx += 1;
        }
        if chars.get(idx) == Some(&'<') {
            idx += 1;
        }
        let start = idx;
        while idx < chars.len() && chars[idx] != ')' && chars[idx] != '>' {
            idx += 1;
        }
        let capture: String = chars[start..idx].iter().collect();
        if chars.get(idx) == Some(&'>') {
            idx += 1;
        }
        while idx < chars.len() && chars[idx].is_whitespace() {
            idx += 1;
        }
        if !capture.is_empty() && chars.get(idx) == Some(&')') {
            out.push(capture);
            let consumed: usize = chars[..=idx].iter().map(|c| c.len_utf8()).sum();
            rest = &after[consumed..];
        } else {
            rest = after;
        }
    }
    out
}

fn read_text(file: &Path) -> Option<String> {
    fs::read(file).ok().map(|bytes| String::from_utf8_lossy(&bytes).to_string())
}

fn to_lf(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

fn one_line(value: &str, max: usize) -> String {
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        return text;
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", head.trim_end())
}

fn occurrences(haystack: &str, needle: &str) -> Vec<usize> {
    let mut at = Vec::new();
    if needle.is_empty() {
        return at;
    }
    let hay = haystack.as_bytes();
    let pat = needle.as_bytes();
    if hay.len() >= pat.len() {
        for i in 0..=hay.len() - pat.len() {
            if &hay[i..i + pat.len()] == pat {
                at.push(i);
            }
        }
    }
    at
}

fn line_of(text: &str, index: usize) -> usize {
    text[..index].matches('\n').count()
}

fn unquote(value: &str) -> String {
    let s = value.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        if let Ok(Value::String(inner)) = serde_json::from_str::<Value>(s) {
            return inner;
        }
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() >= 2 {
        let first = chars[0];
        let last = chars[chars.len() - 1];
        if first == last && (first == '"' || first == '\'') {
            return chars[1..chars.len() - 1].iter().collect();
        }
    }
    s.to_string()
}

struct Frontmatter<'a> {
    content: &'a str,
    end: usize,
}

fn frontmatter(text: &str) -> Option<Frontmatter<'_>> {
    if !text.starts_with("---") {
        return None;
    }
    let bytes = text.as_bytes();
    let mut i = 3;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if bytes.get(i) != Some(&b'\n') {
        return None;
    }
    let content_start = i + 1;
    let mut from = content_start;
    while let Some(rel) = text[from..].find("\n---") {
        let nl = from + rel;
        let mut after = nl + 4;
        while after < bytes.len() && (bytes[after] == b' ' || bytes[after] == b'\t') {
            after += 1;
        }
        if after == bytes.len() {
            return Some(Frontmatter { content: &text[content_start..nl], end: after });
        }
        if bytes[after] == b'\n' {
            return Some(Frontmatter { content: &text[content_start..nl], end: after + 1 });
        }
        from = nl + 1;
    }
    None
}

fn frontmatter_lines(text: &str) -> usize {
    match frontmatter(text) {
        Some(front) => text[..front.end].matches('\n').count(),
        None => 0,
    }
}

fn top_field(line: &str) -> Option<(String, String)> {
    let bytes = line.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-') {
        i += 1;
    }
    let key = &line[..i];
    let rest = line[i..].trim_start();
    let rest = rest.strip_prefix(':')?;
    Some((key.to_string(), rest.trim_start().to_string()))
}

fn nested_field(line: &str) -> Option<(String, String)> {
    if !line.starts_with(|c: char| c.is_whitespace()) {
        return None;
    }
    let s = line.trim_start();
    let s = s.strip_prefix('"').or_else(|| s.strip_prefix('\'')).unwrap_or(s);
    let key: String = s
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if key.is_empty() {
        return None;
    }
    let rest = &s[key.len()..];
    let rest = rest.strip_prefix('"').or_else(|| rest.strip_prefix('\'')).unwrap_or(rest);
    let rest = rest.trim_start();
    let rest = rest.strip_prefix(':')?;
    Some((key, rest.trim_start().to_string()))
}

fn field_str(fields: &Map<String, Value>, key: &str) -> String {
    fields.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn str_field(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// Note ka frontmatter: upar ki `key: value` aur `metadata:` ke andar ki.
pub fn parse_note(raw: &str) -> Value {
    let lf = to_lf(raw);
    let text = lf.strip_prefix('\u{feff}').unwrap_or(lf.as_str()).to_string();
    let mut fields: Map<String, Value> = Map::new();
    let mut metadata: Map<String, Value> = Map::new();
    let mut body = text.clone();
    let front = frontmatter(&text);
    if let Some(front) = &front {
        body = text[front.end..].to_string();
        let mut in_meta = false;
        for line in front.content.split('\n') {
            if let Some((key, value)) = top_field(line) {
                in_meta = key == "metadata" && value.trim().is_empty();
                if !in_meta {
                    fields.insert(key.to_lowercase(), Value::String(unquote(&value)));
                }
                continue;
            }
            if in_meta {
                if let Some((key, value)) = nested_field(line) {
                    metadata.insert(key, Value::String(unquote(&value)));
                }
            }
        }
    }
    let mut description = field_str(&fields, "description");
    if description.is_empty() {
        description = body
            .split('\n')
            .map(|line| {
                line.trim_start_matches(|c: char| matches!(c, '#' | '>' | '*' | '-') || c.is_whitespace())
                    .trim()
                    .to_string()
            })
            .find(|line| !line.is_empty())
            .unwrap_or_default();
    }
    let metadata_type = field_str(&metadata, "type");
    let note_type = if metadata_type.is_empty() { field_str(&fields, "type") } else { metadata_type };
    json!({
        "name": one_line(&field_str(&fields, "name"), LIMITS.name_chars),
        "description": one_line(&description, LIMITS.description_chars),
        "type": one_line(&note_type, 40),
        "modified": field_str(&metadata, "modified"),
        "body": body,
        "hasHeader": front.is_some() && !field_str(&fields, "description").is_empty(),
        "fields": Value::Object(fields),
        "metadata": Value::Object(metadata),
    })
}

// ── Atomic write ────────────────────────────────────────────────────────────

/// Bijli jaye ya antivirus file pakar le — file phir bhi poori ya purani, aadhi kabhi nahi.
pub fn write_atomic(file: &Path, data: &[u8]) -> io::Result<()> {
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    let base = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(".{base}.tmp-{}-{nanos}", std::process::id()));
    fs::write(&tmp, data)?;
    let mut attempt = 0u32;
    loop {
        match fs::rename(&tmp, file) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let busy = err.kind() == io::ErrorKind::PermissionDenied
                    || matches!(err.raw_os_error(), Some(5) | Some(32) | Some(13));
                if !busy || attempt >= 4 {
                    let _ = fs::remove_file(&tmp);
                    return Err(err);
                }
                std::thread::sleep(std::time::Duration::from_millis(30 * (attempt as u64 + 1)));
                attempt += 1;
            }
        }
    }
}

pub fn write_atomic_text(file: &Path, text: &str) -> io::Result<()> {
    write_atomic(file, text.as_bytes())
}

// ── Glob ───────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct Glob {
    pattern: String,
}

impl Glob {
    pub fn test(&self, text: &str) -> bool {
        glob_match(&self.pattern, text)
    }
}

/// Simple glob (`*`, `?`, `{a,b}`, `**`). "/" na ho to sirf file ke naam se milta hai.
pub fn glob_to_regexp(glob: &str) -> Glob {
    Glob { pattern: glob.to_string() }
}

fn expand_braces(pattern: &str) -> Vec<String> {
    if let Some(open) = pattern.find('{') {
        if let Some(close_rel) = pattern[open..].find('}') {
            let close = open + close_rel;
            let before = &pattern[..open];
            let after = &pattern[close + 1..];
            let mut out = Vec::new();
            for alt in pattern[open + 1..close].split(',') {
                for rest in expand_braces(after) {
                    out.push(format!("{before}{alt}{rest}"));
                }
            }
            return out;
        }
    }
    vec![pattern.to_string()]
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let lower_pattern = pattern.to_lowercase();
    let lower_text = text.to_lowercase();
    expand_braces(&lower_pattern)
        .iter()
        .any(|expanded| glob_match_one(expanded, &lower_text))
}

fn glob_match_one(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    match_from(&p, &t)
}

fn match_from(p: &[char], t: &[char]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    match p[0] {
        '*' => {
            if p.get(1) == Some(&'*') {
                let mut rest = &p[2..];
                if rest.first() == Some(&'/') {
                    rest = &rest[1..];
                }
                (0..=t.len()).any(|i| match_from(rest, &t[i..]))
            } else {
                let mut i = 0;
                loop {
                    if match_from(&p[1..], &t[i..]) {
                        return true;
                    }
                    if i >= t.len() || t[i] == '/' {
                        return false;
                    }
                    i += 1;
                }
            }
        }
        '?' => !t.is_empty() && t[0] != '/' && match_from(&p[1..], &t[1..]),
        c => !t.is_empty() && t[0] == c && match_from(&p[1..], &t[1..]),
    }
}

// ── Grep regex subset ──────────────────────────────────────────────────────

#[derive(Clone)]
enum ClassItem {
    Char(char),
    Range(char, char),
}

#[derive(Clone)]
enum Node {
    Char(char),
    Any,
    Class { neg: bool, items: Vec<ClassItem> },
    Star(Box<Node>),
    Plus(Box<Node>),
    Opt(Box<Node>),
    Start,
    End,
    Digit(bool),
    Word(bool),
    Space(bool),
}

pub struct MiniRegex {
    nodes: Vec<Node>,
    case_insensitive: bool,
}

impl MiniRegex {
    pub fn new(pattern: &str, case_insensitive: bool) -> Result<Self, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut nodes: Vec<Node> = Vec::new();
        let mut last_atom: Option<usize> = None;
        let mut last_quantified = false;
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            match c {
                '^' if nodes.is_empty() => {
                    nodes.push(Node::Start);
                    last_atom = None;
                    last_quantified = false;
                    i += 1;
                }
                '$' if i == chars.len() - 1 => {
                    nodes.push(Node::End);
                    last_atom = None;
                    last_quantified = false;
                    i += 1;
                }
                '.' => {
                    nodes.push(Node::Any);
                    last_atom = Some(nodes.len() - 1);
                    last_quantified = false;
                    i += 1;
                }
                '*' | '+' | '?' => {
                    if last_quantified {
                        return Err("nothing to repeat".to_string());
                    }
                    let Some(idx) = last_atom else {
                        return Err("nothing to repeat".to_string());
                    };
                    let node = nodes[idx].clone();
                    nodes[idx] = match c {
                        '*' => Node::Star(Box::new(node)),
                        '+' => Node::Plus(Box::new(node)),
                        _ => Node::Opt(Box::new(node)),
                    };
                    last_quantified = true;
                    i += 1;
                }
                '\\' => {
                    i += 1;
                    let Some(esc) = chars.get(i).copied() else {
                        return Err("trailing backslash".to_string());
                    };
                    let node = match esc {
                        'd' => Node::Digit(false),
                        'D' => Node::Digit(true),
                        'w' => Node::Word(false),
                        'W' => Node::Word(true),
                        's' => Node::Space(false),
                        'S' => Node::Space(true),
                        'n' => Node::Char('\n'),
                        't' => Node::Char('\t'),
                        'r' => Node::Char('\r'),
                        other => Node::Char(other),
                    };
                    nodes.push(node);
                    last_atom = Some(nodes.len() - 1);
                    last_quantified = false;
                    i += 1;
                }
                '[' => {
                    let (node, next) = parse_class(&chars, i)?;
                    nodes.push(node);
                    last_atom = Some(nodes.len() - 1);
                    last_quantified = false;
                    i = next;
                }
                '(' | ')' | '|' | '{' | '}' => {
                    return Err(format!("unsupported pattern near '{c}'"));
                }
                other => {
                    nodes.push(Node::Char(other));
                    last_atom = Some(nodes.len() - 1);
                    last_quantified = false;
                    i += 1;
                }
            }
        }
        Ok(Self { nodes, case_insensitive })
    }

    pub fn test(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        (0..=chars.len()).any(|start| self.match_here(0, &chars, start).is_some())
    }

    fn match_here(&self, node_idx: usize, text: &[char], pos: usize) -> Option<usize> {
        let Some(node) = self.nodes.get(node_idx) else {
            return Some(pos);
        };
        match node {
            Node::Start => {
                if pos == 0 {
                    self.match_here(node_idx + 1, text, pos)
                } else {
                    None
                }
            }
            Node::End => {
                if pos == text.len() {
                    self.match_here(node_idx + 1, text, pos)
                } else {
                    None
                }
            }
            Node::Star(inner) => {
                let mut p = pos;
                loop {
                    if let Some(end) = self.match_here(node_idx + 1, text, p) {
                        return Some(end);
                    }
                    if p < text.len() && self.matches_one(inner, text[p]) {
                        p += 1;
                    } else {
                        return None;
                    }
                }
            }
            Node::Plus(inner) => {
                if pos >= text.len() || !self.matches_one(inner, text[pos]) {
                    return None;
                }
                let mut p = pos + 1;
                loop {
                    if let Some(end) = self.match_here(node_idx + 1, text, p) {
                        return Some(end);
                    }
                    if p < text.len() && self.matches_one(inner, text[p]) {
                        p += 1;
                    } else {
                        return None;
                    }
                }
            }
            Node::Opt(inner) => {
                let mut p = pos;
                loop {
                    if let Some(end) = self.match_here(node_idx + 1, text, p) {
                        return Some(end);
                    }
                    if p < text.len() && self.matches_one(inner, text[p]) {
                        p += 1;
                    } else {
                        return None;
                    }
                }
            }
            other => {
                if pos < text.len() && self.matches_one(other, text[pos]) {
                    self.match_here(node_idx + 1, text, pos + 1)
                } else {
                    None
                }
            }
        }
    }

    fn matches_one(&self, node: &Node, ch: char) -> bool {
        match node {
            Node::Char(c) => self.eq(*c, ch),
            Node::Any => true,
            Node::Class { neg, items } => {
                let hit = items.iter().any(|item| match item {
                    ClassItem::Char(c) => self.eq(*c, ch),
                    ClassItem::Range(a, b) => *a <= ch && ch <= *b,
                });
                hit != *neg
            }
            Node::Digit(neg) => ch.is_ascii_digit() != *neg,
            Node::Word(neg) => (ch.is_alphanumeric() || ch == '_') != *neg,
            Node::Space(neg) => ch.is_whitespace() != *neg,
            _ => false,
        }
    }

    fn eq(&self, a: char, b: char) -> bool {
        if self.case_insensitive {
            a.to_lowercase().eq(b.to_lowercase())
        } else {
            a == b
        }
    }
}

fn parse_class(chars: &[char], start: usize) -> Result<(Node, usize), String> {
    let mut i = start + 1;
    let mut neg = false;
    if chars.get(i) == Some(&'^') {
        neg = true;
        i += 1;
    }
    let mut items: Vec<ClassItem> = Vec::new();
    let mut first = true;
    loop {
        let Some(&c) = chars.get(i) else {
            return Err("unterminated character class".to_string());
        };
        if c == ']' && !first {
            i += 1;
            break;
        }
        first = false;
        i += 1;
        let c = if c == '\\' {
            let Some(&esc) = chars.get(i) else {
                return Err("trailing backslash".to_string());
            };
            i += 1;
            match esc {
                'd' => {
                    items.push(ClassItem::Range('0', '9'));
                    continue;
                }
                'w' => {
                    items.push(ClassItem::Range('a', 'z'));
                    items.push(ClassItem::Range('A', 'Z'));
                    items.push(ClassItem::Range('0', '9'));
                    items.push(ClassItem::Char('_'));
                    continue;
                }
                's' => {
                    items.push(ClassItem::Char(' '));
                    items.push(ClassItem::Char('\t'));
                    continue;
                }
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                other => other,
            }
        } else {
            c
        };
        if chars.get(i) == Some(&'-') && chars.get(i + 1).map(|c| *c != ']').unwrap_or(false) {
            let Some(&hi) = chars.get(i + 1) else {
                return Err("unterminated character class".to_string());
            };
            items.push(ClassItem::Range(c, hi));
            i += 2;
        } else {
            items.push(ClassItem::Char(c));
        }
    }
    Ok((Node::Class { neg, items }, i))
}

// ── Numbers / display ──────────────────────────────────────────────────────

fn json_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Null => Some(0.0),
        _ => None,
    }
}

fn trunc_number(value: &Value) -> Option<i64> {
    let n = json_number(value)?;
    if !n.is_finite() {
        return None;
    }
    Some(n.trunc() as i64)
}

fn integer_number(value: &Value) -> Option<i64> {
    let n = json_number(value)?;
    if !n.is_finite() || n.fract() != 0.0 {
        return None;
    }
    Some(n as i64)
}

fn js_display(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_paths_are_guarded() {
        let dir = std::env::temp_dir().join(format!("fonix-store-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let store = FileMemory::new(dir);
        assert!(store.resolve("/memories/ok-name.md").is_ok());
        assert!(store.resolve("/memories/../outside.md").is_err());
        assert!(store.resolve("/memories/.hidden.md").is_err());
        assert!(store.resolve("/elsewhere/x.md").is_err());
    }

    #[test]
    fn note_frontmatter_is_parsed() {
        let parsed = parse_note("---\nname: sister\ndescription: \"Ammi: 60th\"\nmetadata:\n  type: user\n---\n\n# Heading\nbody");
        assert_eq!(parsed["name"], json!("sister"));
        assert_eq!(parsed["description"], json!("Ammi: 60th"));
        assert_eq!(parsed["type"], json!("user"));
        assert_eq!(parsed["hasHeader"], json!(true));
    }

    #[test]
    fn glob_matches_like_the_js_regex() {
        assert!(glob_to_regexp("*.md").test("note.md"));
        assert!(!glob_to_regexp("*.md").test("dir/note.md"));
        assert!(glob_to_regexp("**/*.md").test("dir/note.md"));
        assert!(glob_to_regexp("note.{md,txt}").test("note.txt"));
    }

    #[test]
    fn grep_regex_subset_matches() {
        assert!(MiniRegex::new("^hello\\s+world$", false).unwrap().test("hello world"));
        assert!(MiniRegex::new("a+b", false).unwrap().test("xxaab"));
        assert!(!MiniRegex::new("^a+$", false).unwrap().test("ab"));
    }
}
