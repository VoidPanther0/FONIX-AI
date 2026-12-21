// Port of FONIX-GEN1/Fonix/services/memory/jobs.js.
//
// Background work queue: idempotency key, lease, attempts, exponential retry,
// cost accounting, pruning. The whole state machine is ported.
// Not ported: the `jobs` table in memory.db - this build has no SQLite driver,
// so the queue lives in memory only and does not survive a restart.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

pub const LEASE_MS: i64 = 5 * 60 * 1000;
pub const RETRY_BASE_MS: i64 = 2 * 60 * 1000;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub payload: Value,
    pub idempotency_key: String,
    pub state: String,
    pub attempts: i64,
    pub run_after: i64,
    pub leased_until: i64,
    pub cost_usd: f64,
    pub error: Option<String>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct ClaimedJob {
    pub id: i64,
    pub kind: String,
    pub payload: Value,
    pub attempts: i64,
}

impl ClaimedJob {
    pub fn to_json(&self) -> Value {
        json!({ "id": self.id, "kind": &self.kind, "payload": &self.payload, "attempts": self.attempts })
    }
}

pub struct JobQueue {
    jobs: Vec<Job>,
    next_id: i64,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl JobQueue {
    pub fn new() -> Self {
        Self::with_clock(now_ms)
    }

    pub fn with_clock<F: Fn() -> i64 + Send + Sync + 'static>(clock: F) -> Self {
        Self { jobs: Vec::new(), next_id: 0, now: Box::new(clock) }
    }

    fn now(&self) -> i64 {
        (self.now)()
    }

    /// `{ id, created, state }`. The same idempotency key is never queued twice;
    /// a later `run_after` pushes an already queued one further out.
    pub fn enqueue(&mut self, kind: &str, payload: &Value, idempotency_key: &str, run_after: i64) -> Value {
        if let Some(existing) = self.jobs.iter_mut().find(|j| j.idempotency_key == idempotency_key) {
            if existing.state == "queued" && run_after != 0 {
                existing.run_after = existing.run_after.max(run_after);
            }
            return json!({ "id": existing.id, "created": false, "state": &existing.state });
        }
        self.next_id += 1;
        let id = self.next_id;
        let now = self.now();
        self.jobs.push(Job {
            id,
            kind: kind.to_string(),
            payload: payload.clone(),
            idempotency_key: idempotency_key.to_string(),
            state: "queued".to_string(),
            attempts: 0,
            run_after,
            leased_until: 0,
            cost_usd: 0.0,
            error: None,
            created_at: now,
            finished_at: None,
        });
        json!({ "id": id, "created": true, "state": "queued" })
    }

    /// Next ready job, or one whose lease expired. Marks it running.
    pub fn claim(&mut self, kinds: Option<&[&str]>) -> Option<ClaimedJob> {
        let now = self.now();
        let mut best: Option<usize> = None;
        for (index, job) in self.jobs.iter().enumerate() {
            if let Some(kinds) = kinds {
                if !kinds.contains(&job.kind.as_str()) {
                    continue;
                }
            }
            let ready = (job.state == "queued" && job.run_after <= now)
                || (job.state == "running" && job.leased_until <= now);
            if !ready {
                continue;
            }
            best = match best {
                None => Some(index),
                Some(current) => {
                    let other = &self.jobs[current];
                    if (job.run_after, job.id) < (other.run_after, other.id) { Some(index) } else { Some(current) }
                }
            };
        }
        let index = best?;
        let job = &mut self.jobs[index];
        job.state = "running".to_string();
        job.leased_until = now + LEASE_MS;
        job.attempts += 1;
        Some(ClaimedJob {
            id: job.id,
            kind: job.kind.clone(),
            payload: job.payload.clone(),
            attempts: job.attempts,
        })
    }

    pub fn complete(&mut self, id: i64, cost_usd: f64) {
        let now = self.now();
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            job.state = "done".to_string();
            job.finished_at = Some(now);
            job.cost_usd += cost_usd;
            job.error = None;
            job.leased_until = 0;
        }
    }

    /// Failed: retry later while attempts remain, else `dead`.
    /// Returns "queued" or "dead".
    pub fn fail(&mut self, id: i64, error: &str, max_attempts: i64, cost_usd: f64, retry_in_ms: Option<i64>) -> &'static str {
        let now = self.now();
        let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else {
            return "dead";
        };
        let attempts = job.attempts;
        let dead = attempts >= max_attempts;
        let wait = retry_in_ms.unwrap_or(RETRY_BASE_MS * 2i64.pow(attempts.saturating_sub(1).max(0) as u32));
        job.state = if dead { "dead".to_string() } else { "queued".to_string() };
        job.run_after = now + wait;
        job.leased_until = 0;
        job.error = Some(error.chars().take(500).collect());
        job.cost_usd += cost_usd;
        job.finished_at = if dead { Some(now) } else { None };
        if dead { "dead" } else { "queued" }
    }

    /// Back to the queue without counting the attempt (cap hit, voice busy).
    pub fn defer(&mut self, id: i64, wait_ms: i64) {
        let now = self.now();
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            job.state = "queued".to_string();
            job.run_after = now + wait_ms;
            job.leased_until = 0;
            job.attempts = (job.attempts - 1).max(0);
        }
    }

    /// Money spent on jobs created since `since` (USD).
    pub fn spent_since(&self, since: i64) -> f64 {
        self.jobs.iter().filter(|j| j.created_at >= since).map(|j| j.cost_usd).sum()
    }

    /// How many jobs of `kind` with at least one attempt started since `since`.
    pub fn ran_since(&self, since: i64, kind: &str) -> i64 {
        self.jobs.iter().filter(|j| j.kind == kind && j.attempts > 0 && j.created_at >= since).count() as i64
    }

    pub fn counts(&self) -> Value {
        let mut out = Map::new();
        for state in ["queued", "running", "done", "dead"] {
            out.insert(state.to_string(), json!(0));
        }
        for job in &self.jobs {
            let n = out.get(&job.state).and_then(Value::as_i64).unwrap_or(0) + 1;
            out.insert(job.state.clone(), json!(n));
        }
        Value::Object(out)
    }

    /// Removes old finished jobs; returns how many.
    pub fn prune(&mut self, older_than: i64) -> usize {
        let before = self.jobs.len();
        self.jobs.retain(|j| {
            !(matches!(j.state.as_str(), "done" | "dead") && j.finished_at.map(|t| t < older_than).unwrap_or(false))
        });
        before - self.jobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }
}

impl Default for JobQueue {
    fn default() -> Self {
        Self::new()
    }
}
