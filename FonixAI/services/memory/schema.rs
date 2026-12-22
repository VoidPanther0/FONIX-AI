// Port of FONIX-GEN1/Fonix/services/memory/schema.js.
//
// The Memory Core schema and its migrations. Migrations only ever add
// (never change an old entry); each one must run in a transaction by the
// caller. The SQL is fully ported; `migrate` works against a small trait
// because this crate has no SQLite driver to hand it.

use std::sync::OnceLock;

/// FTS5's three indexes and their triggers for one table.
pub fn fts_block(table: &str, tri: bool) -> String {
    let mut parts = vec![
        format!("create virtual table {table}_uni using fts5(fold, content='{table}', content_rowid='id', tokenize='unicode61 remove_diacritics 2');"),
        format!("create virtual table {table}_skel using fts5(skel, content='{table}', content_rowid='id', tokenize='unicode61');"),
    ];
    if tri {
        parts.push(format!("create virtual table {table}_tri using fts5(fold, content='{table}', content_rowid='id', tokenize='trigram');"));
    }
    let ins = |row: &str| {
        let mut lines = vec![
            format!("insert into {table}_uni(rowid, fold) values ({row}.id, {row}.fold);"),
            format!("insert into {table}_skel(rowid, skel) values ({row}.id, {row}.skel);"),
        ];
        if tri {
            lines.push(format!("insert into {table}_tri(rowid, fold) values ({row}.id, {row}.fold);"));
        }
        lines.join("\n      ")
    };
    let del = |row: &str| {
        let mut lines = vec![
            format!("insert into {table}_uni({table}_uni, rowid, fold) values ('delete', {row}.id, {row}.fold);"),
            format!("insert into {table}_skel({table}_skel, rowid, skel) values ('delete', {row}.id, {row}.skel);"),
        ];
        if tri {
            lines.push(format!("insert into {table}_tri({table}_tri, rowid, fold) values ('delete', {row}.id, {row}.fold);"));
        }
        lines.join("\n      ")
    };
    parts.push(format!(
        "
    create trigger {table}_fts_ai after insert on {table} begin
      {}
    end;
    create trigger {table}_fts_ad after delete on {table} begin
      {}
    end;
    create trigger {table}_fts_au after update of fold, skel on {table} begin
      {}
      {}
    end;",
        ins("new"),
        del("old"),
        del("old"),
        ins("new")
    ));
    parts.join("\n")
}

const V1_HEAD: &str = r#"
  -- Small settings and marks (pause, last backup, import done or not).
  create table meta (
    key text primary key,
    value text not null
  );

  -- One conversation. id = '<channel>:<outside id>' (voice chatId, Hermes session_id).
  create table sessions (
    id text primary key,
    channel text not null,
    character_id text,
    title text,
    started_at integer not null,
    last_turn_at integer not null,
    turn_count integer not null default 0,
    -- turns.id digested up to here; turns after it are "raw".
    digested_upto integer not null default 0,
    digest_attempts integer not null default 0,
    -- 1 = outside content (web/document/email) was read in this session.
    external_content integer not null default 0,
    ended_at integer
  );
  create index sessions_last on sessions(last_turn_at);

  -- THE REAL RECORD. Word for word. Never updated (except redaction).
  create table turns (
    id integer primary key,
    session_id text not null references sessions(id),
    ts integer not null,
    speaker text not null,
    channel text not null,
    character_id text,
    text text not null,
    fold text not null,
    skel text not null,
    script text,
    -- Outside message id; the same turn arriving twice is not written twice.
    source_ref text,
    flags integer not null default 0,
    created_at integer not null
  );
  create unique index turns_source on turns(channel, source_ref) where source_ref is not null;
  create index turns_session on turns(session_id, id);
  create index turns_ts on turns(ts);
"#;

const V1_EPISODES: &str = r#"
  -- "What happened": a stretch of conversation on one topic, with a short summary.
  create table episodes (
    id integer primary key,
    uid text not null unique,
    session_id text not null references sessions(id),
    channel text not null,
    character_id text,
    first_turn integer not null,
    last_turn integer not null,
    start_ts integer not null,
    end_ts integer not null,
    title text not null,
    summary_en text not null default '',
    fold text not null,
    skel text not null,
    mood text,
    salience real not null default 0,
    digest_version text,
    created_at integer not null
  );
  create index episodes_session on episodes(session_id);
  create index episodes_time on episodes(start_ts);
"#;

const V1_MEMORIES: &str = r#"
  -- "What is true": facts, likes, relations. Not deleted, superseded.
  create table memories (
    id integer primary key,
    uid text not null unique,
    type text not null,
    text_original text not null,
    text_en text not null default '',
    fold text not null,
    skel text not null,
    origin text not null,
    -- 1 = user said it · 2 = inferred from user's words · 3 = outside content
    trust_tier integer not null default 1,
    confidence real not null default 1.0,
    evidence_count integer not null default 1,
    session_count integer not null default 1,
    -- 'user' = for every character · 'character:<id>' = only for that character
    scope text not null default 'user',
    sensitivity text not null default 'normal',
    status text not null default 'active',
    pinned integer not null default 0,
    -- JSON array: folded words that bring this memory up when heard.
    triggers text not null default '[]',
    -- When it really happened / will happen (event time) ...
    event_start integer,
    event_end integer,
    -- ... and when it was said / written (two-clock model).
    mentioned_at integer not null,
    recorded_at integer not null,
    valid_from integer,
    valid_to integer,
    superseded_by integer references memories(id),
    sal_explicit real not null default 0,
    sal_future real not null default 0,
    sal_emotion real not null default 0,
    sal_surprise real not null default 0,
    -- Only grows when a memory really helped, not when it was merely fetched.
    useful_count integer not null default 0,
    last_used_at integer,
    content_hash text not null,
    source_session text,
    created_by text,
    prompt_version text,
    updated_at integer not null,
    deleted integer not null default 0
  );
  create index memories_status on memories(status, scope);
  create index memories_pinned on memories(pinned) where pinned = 1;
  create index memories_hash on memories(content_hash);
  create index memories_type on memories(type, status);
"#;

const V1_AFTER_MEMORY_FTS: &str = r#"
  -- Evidence for every memory: which sentence of which turn made it.
  create table memory_evidence (
    id integer primary key,
    memory_id integer not null references memories(id) on delete cascade,
    turn_id integer references turns(id) on delete set null,
    session_id text,
    quote text not null default '',
    created_at integer not null
  );
  create index evidence_memory on memory_evidence(memory_id);
  create index evidence_turn on memory_evidence(turn_id);

  -- People, places, projects - and their other names (Ammi = Mother = امی).
  create table entities (
    id integer primary key,
    uid text not null unique,
    canonical_name text not null,
    type text not null default 'other',
    created_at integer not null
  );
  create table entity_aliases (
    entity_id integer not null references entities(id) on delete cascade,
    alias_fold text not null,
    alias_skel text not null default '',
    primary key (entity_id, alias_fold)
  );
  create index alias_fold on entity_aliases(alias_fold);
  create index alias_skel on entity_aliases(alias_skel);
  create table memory_entities (
    memory_id integer not null references memories(id) on delete cascade,
    entity_id integer not null references entities(id) on delete cascade,
    primary key (memory_id, entity_id)
  );
  create index memory_entities_entity on memory_entities(entity_id);

  -- "What to do next": promises and follow-ups. Cue code checks them.
  create table intentions (
    id integer primary key,
    uid text not null unique,
    what text not null,
    what_en text not null default '',
    who_for text,
    cue_type text not null default 'time',
    cue_text text,
    due_ts integer,
    expiry_ts integer,
    source_turn integer references turns(id) on delete set null,
    source_session text,
    quote text not null default '',
    confidence real not null default 1.0,
    status text not null default 'open',
    created_by text,
    character_id text,
    scope text not null default 'user',
    created_at integer not null,
    resolved_at integer,
    last_surfaced_at integer,
    surfaced_count integer not null default 0,
    content_hash text not null default ''
  );
  create index intentions_open on intentions(status, due_ts);

  -- The raw record of the character's side: what it thought, said, kept
  -- quiet about, and what came back. Append only; never a user "fact".
  create table character_events (
    id integer primary key,
    ts integer not null,
    character_id text not null,
    kind text not null,
    text text not null default '',
    meta text not null default '{}',
    screen_derived integer not null default 0,
    session_id text,
    source_ref text
  );
  create index character_events_char on character_events(character_id, ts);
  create unique index character_events_source on character_events(character_id, source_ref) where source_ref is not null;

  -- Every change. Append only; everything can be undone from it.
  create table memory_events (
    id integer primary key,
    ts integer not null,
    actor text not null,
    op text not null,
    target_kind text not null,
    target_id text,
    before text,
    after text,
    cause text
  );
  create index memory_events_target on memory_events(target_kind, target_id);

  -- Which memory was fetched when, and whether it helped.
  create table access_log (
    id integer primary key,
    memory_id integer not null references memories(id) on delete cascade,
    ts integer not null,
    mind text not null,
    useful integer not null default 0
  );
  create index access_memory on access_log(memory_id, ts);

  -- After "forget it": the hash stays so the next digest cannot learn it again.
  create table tombstones (
    content_hash text primary key,
    created_at integer not null,
    note text
  );

  -- Background work queue. Survives restarts.
  create table jobs (
    id integer primary key,
    kind text not null,
    payload text not null default '{}',
    idempotency_key text not null unique,
    state text not null default 'queued',
    attempts integer not null default 0,
    run_after integer not null default 0,
    leased_until integer not null default 0,
    cost_usd real not null default 0,
    error text,
    created_at integer not null,
    finished_at integer
  );
  create index jobs_ready on jobs(state, run_after);
"#;

fn v1() -> String {
    let mut sql = String::new();
    sql.push_str(V1_HEAD);
    sql.push_str(&fts_block("turns", true));
    sql.push_str(V1_EPISODES);
    sql.push_str(&fts_block("episodes", false));
    sql.push_str(V1_MEMORIES);
    sql.push_str(&fts_block("memories", true));
    sql.push_str(V1_AFTER_MEMORY_FTS);
    sql
}

/// Ordered migrations; index 0 = version 1. Old entries are never changed.
pub fn migrations() -> &'static [String] {
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    LIST.get_or_init(|| vec![v1()])
}

pub fn schema_version() -> usize {
    migrations().len()
}

pub trait MigrationTarget {
    fn exec(&mut self, sql: &str) -> Result<(), String>;
    fn user_version(&mut self) -> Result<i64, String>;
    fn set_user_version(&mut self, version: i64) -> Result<(), String>;
}

impl MigrationTarget for super::db::MemoryDb {
    fn exec(&mut self, sql: &str) -> Result<(), String> {
        self.conn.execute_batch(sql).map_err(|e| e.to_string())
    }

    fn user_version(&mut self) -> Result<i64, String> {
        self.conn.query_row("pragma user_version", [], |row| row.get(0)).map_err(|e| e.to_string())
    }

    fn set_user_version(&mut self, version: i64) -> Result<(), String> {
        self.conn.execute_batch(&format!("pragma user_version = {version}")).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MigrateResult {
    pub from: i64,
    pub to: i64,
    pub applied: i64,
}

/// Brings the database to the current version. Each migration is one
/// transaction (exec + user_version together), as in the JS.
pub fn migrate<T: MigrationTarget + ?Sized>(db: &mut T) -> Result<MigrateResult, String> {
    let from = db.user_version()?;
    let list = migrations();
    let mut applied = 0i64;
    let mut v = from;
    while v < list.len() as i64 {
        db.exec("begin")?;
        if let Err(err) = db.exec(&list[v as usize]) {
            let _ = db.exec("rollback");
            return Err(err);
        }
        if let Err(err) = db.set_user_version(v + 1) {
            let _ = db.exec("rollback");
            return Err(err);
        }
        db.exec("commit")?;
        applied += 1;
        v += 1;
    }
    let to = db.user_version()?;
    Ok(MigrateResult { from, to, applied })
}
