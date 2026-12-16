//! Jobs, attachments, links and idempotency records in SQLite, plus the
//! attachment files under the data directory. Job content is stored as given
//! and never interpreted.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod admin;
mod agents;
mod delivery;
mod history;
mod inbox;
mod jobs;
mod keys;
mod migrations;
mod pairing;
mod purge;
mod receive;
mod rows;
mod uploads;

pub use admin::{AuditEntry, Managed};
pub use delivery::{Closer, Handoff, OverdueEntry, Receipts, SWEEP_SECS, Stage, Timers, Via};
pub use history::{SearchQuery, ThreadQuery};
pub use keys::body_hash;
pub use pairing::{Decision, Invite, InviteState, NewInvite, Redeem, bad_code};
pub use receive::receive_file;
pub use uploads::{NewUpload, Opened, UploadRules, df_free_space};

use self::jobs::{not_found, not_yours, set_state};
use self::migrations::{
    GROUP_COLUMNS, GROUP_INDEX, HINT_COLUMNS, LIMITS_COLUMNS, PROFILE_COLUMNS, ROLE_COLUMNS, add_columns,
    add_reply_columns,
};
use self::receive::check_upload;
use self::rows::{JsonCol, Parsed, bump_counter, job_from_row, load_attachments, load_job};

use crate::clock::{self, Clock};
use crate::config::SenderLimits;
use crate::error::{ApiError, ApiResult, Code};
use crate::policy::Role;
use crate::presence;
use crate::types::{AgentName, AttachmentName, JobId, Seq, Sha256Hex, hex, truncate};

pub mod limits {
    pub const TITLE_CHARS: usize = 200;
    pub const BODY_BYTES: usize = 64 * 1024;
    /// A notice is a heads-up, so it stays short enough to read in one glance.
    pub const NOTICE_BYTES: usize = 1024;
    /// A report is a document to read later, so it may be long; it never comes inline.
    pub const REPORT_BYTES: usize = 1024 * 1024;
    /// Notices and messages up to this size come whole in `/inbox`; longer ones as a preview.
    pub const INLINE_BYTES: usize = 4 * 1024;
    /// Title the server derives from the first line of a message or notice.
    pub const DERIVED_TITLE_CHARS: usize = 80;
    pub const PREVIEW_CHARS: usize = 200;
    pub const TAGS: usize = 16;
    pub const TAG_CHARS: usize = 40;
    /// One `PUT /jobs/{id}/attachments/{name}`; bigger files go through resumable uploads.
    pub const FILE_BYTES: u64 = 64 * 1024 * 1024;
    pub const FILES_PER_JOB: usize = 16;
    /// An upload session with no chunk for this long is dropped with its data.
    pub const UPLOAD_IDLE_SECS: i64 = 24 * 3600;
    /// Files under the data directory that no row points to are deleted once
    /// this old, so a file whose row is being written is never taken for one.
    pub const ORPHAN_AGE_SECS: u64 = 3600;
    /// One published `crew` binary; a release build is a few MiB.
    pub const DIST_BYTES: u64 = 32 * 1024 * 1024;
    pub const WAIT_DEFAULT_SECS: u64 = 25;
    pub const WAIT_MAX_SECS: u64 = 55;
    pub const IDEMPOTENCY_KEY_CHARS: usize = 80;
    pub const LIST_DEFAULT: u32 = 50;
    pub const LIST_MAX: u32 = 200;
    /// One answer of `GET /threads/{id}`; a thread of whole reports goes on over pages.
    pub const THREAD_BYTES: usize = 1024 * 1024;
    /// Search text, so one query cannot make every row's `LIKE` scan arbitrarily long.
    pub const SEARCH_CHARS: usize = 100;
    pub const REASON_CHARS: usize = 2000;
    pub const LINK_FIELD_CHARS: usize = 200;
    /// How far a chain of jobs may go from the job that started it, so agents that
    /// answer each other with new tasks stop before they loop.
    pub const MAX_HOPS: u8 = 3;
    /// Limit strings one job from the main agent may carry, and the bytes of each.
    pub const JOB_LIMITS: usize = 16;
    pub const JOB_LIMIT_BYTES: usize = 256;
    /// Agents one broadcast reaches; each gets a job of its own, so the cap bounds the rows one request writes.
    pub const RECIPIENTS: usize = 16;
    /// Idempotency records live this long, per the protocol.
    pub const IDEMPOTENCY_TTL_SECS: i64 = 24 * 3600;
    /// Closed jobs (done, rejected, failed) are kept this long, per the protocol.
    pub const CLOSED_JOB_TTL_SECS: i64 = 30 * 24 * 3600;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Task,
    Comment,
    Result,
    Message,
    Notice,
    Report,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Task => "task",
            Kind::Comment => "comment",
            Kind::Result => "result",
            Kind::Message => "message",
            Kind::Notice => "notice",
            Kind::Report => "report",
        }
    }

    /// Messages, notices and reports are delivered, not worked on: they have no
    /// accept, reject or result, and the inbox read that hands them over receives them.
    pub fn is_delivery(self) -> bool {
        matches!(self, Kind::Message | Kind::Notice | Kind::Report)
    }

    /// Whether `/inbox` carries the whole body instead of a preview.
    fn inlines(self, body_size: i64) -> bool {
        matches!(self, Kind::Message | Kind::Notice) && body_size <= limits::INLINE_BYTES as i64
    }
}

impl FromStr for Kind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "task" => Ok(Kind::Task),
            "comment" => Ok(Kind::Comment),
            "result" => Ok(Kind::Result),
            "message" => Ok(Kind::Message),
            "notice" => Ok(Kind::Notice),
            "report" => Ok(Kind::Report),
            other => Err(format!(
                "kind `{other}` must be task, message, notice, report, comment or result"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Sent,
    Received,
    Accepted,
    Rejected,
    Done,
    Failed,
    /// A message or report that expected a reply got one from its recipient.
    Answered,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Sent => "sent",
            State::Received => "received",
            State::Accepted => "accepted",
            State::Rejected => "rejected",
            State::Done => "done",
            State::Failed => "failed",
            State::Answered => "answered",
        }
    }
}

impl FromStr for State {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "sent" => Ok(State::Sent),
            "received" => Ok(State::Received),
            "accepted" => Ok(State::Accepted),
            "rejected" => Ok(State::Rejected),
            "done" => Ok(State::Done),
            "failed" => Ok(State::Failed),
            "answered" => Ok(State::Answered),
            other => Err(format!(
                "state `{other}` must be sent, received, accepted, rejected, done, failed or answered"
            )),
        }
    }
}

/// Shown to the recipient; the service never orders or filters by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Low,
    Normal,
    High,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Low => "low",
            Priority::Normal => "normal",
            Priority::High => "high",
        }
    }
}

impl FromStr for Priority {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "low" => Ok(Priority::Low),
            "normal" => Ok(Priority::Normal),
            "high" => Ok(Priority::High),
            other => Err(format!("priority `{other}` must be low, normal or high")),
        }
    }
}

/// How a `result` job closes the job it answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Failed,
}

impl Outcome {
    fn state(self) -> State {
        match self {
            Outcome::Done => State::Done,
            Outcome::Failed => State::Failed,
        }
    }
}

impl FromStr for Outcome {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "done" => Ok(Outcome::Done),
            "failed" => Ok(Outcome::Failed),
            other => Err(format!("outcome `{other}` must be done or failed")),
        }
    }
}

/// A request to move a job along the state graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Receive,
    Accept,
    Reject,
    Finish(Outcome),
}

impl Move {
    fn verb(self) -> &'static str {
        match self {
            Move::Receive => "receive",
            Move::Accept => "accept",
            Move::Reject => "reject",
            Move::Finish(Outcome::Done) => "finish as done",
            Move::Finish(Outcome::Failed) => "finish as failed",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    To(State),
    /// The job is already where the move leads; retries land here.
    Repeat,
    Refused,
}

/// The state graph of the protocol: `sent -> received -> accepted -> done|failed`,
/// and `sent|received -> rejected`.
pub fn step(current: State, mv: Move) -> Step {
    match (mv, current) {
        (Move::Receive, State::Sent) => Step::To(State::Received),
        (Move::Receive, State::Received) => Step::Repeat,
        (Move::Accept, State::Received) => Step::To(State::Accepted),
        (Move::Accept, State::Accepted) => Step::Repeat,
        (Move::Reject, State::Sent | State::Received) => Step::To(State::Rejected),
        (Move::Reject, State::Rejected) => Step::Repeat,
        (Move::Finish(outcome), State::Accepted) => Step::To(outcome.state()),
        (Move::Finish(outcome), s) if s == outcome.state() => Step::Repeat,
        // Every other pair is outside the graph; listing them would only repeat `Refused`.
        _ => Step::Refused,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub repo: String,
    pub id: String,
    #[serde(default)]
    pub url: Option<String>,
}

/// A job checked at the HTTP edge, ready to store.
pub struct NewJob {
    pub to: AgentName,
    pub kind: Kind,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub origin: Option<Origin>,
    pub reply_to: Option<JobId>,
    pub outcome: Option<Outcome>,
    pub priority: Priority,
    pub expects_reply: bool,
    /// The model the sender suggests, already lowercased and checked; a hint, never an order.
    pub model: Option<String>,
    /// The sender's role when it sent the job, from the server config; never from the request.
    pub from_role: Role,
    /// What the sender says for a job with no `reply_to` or `parent`; the store
    /// computes it from those when they are set.
    pub hops: u8,
    /// The job this one follows from, besides any `reply_to`; the sender must be one of its parties.
    pub parent: Option<JobId>,
    /// The local-policy profile a task asks for, checked and lowercased; only the main agent's tasks carry one.
    pub profile: Option<String>,
    /// Limits the main agent asks a worker to add (`task` and `notice` only), opaque to the server:
    /// the worker parses them. Only the main agent's jobs carry them.
    pub limits: Option<Vec<String>>,
    /// A task's own `result` deadline, checked at the edge (1 to 30 days); `None` takes `[delivery]`.
    pub due_secs: Option<i64>,
}

pub struct Attachment {
    pub name: String,
    pub size: i64,
    pub sha256: String,
}

impl Attachment {
    pub fn to_json(&self) -> Value {
        json!({"name": self.name, "size": self.size, "sha256": self.sha256})
    }
}

/// Whether an inbox read hands over the notices, messages and reports it lists.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Deliver,
    /// Lists without moving anything to `received`, so a client can count what is
    /// waiting (a stop guard) without taking the jobs from the agent that reads them.
    Peek,
}

/// Whether a job is shown whole, as an inbox summary, or as a preview.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Full,
    Summary,
    /// Like `Summary`, but never a whole body, not even a short message's: search answers.
    Preview,
}

pub struct Job {
    pub id: JobId,
    pub from: String,
    pub to: String,
    pub kind: Kind,
    pub title: String,
    /// The whole body for `View::Full`; for `View::Summary`, the whole body of a
    /// message or notice that `Kind::inlines`, else the first 200 chars; for
    /// `View::Preview`, always the first 200 chars.
    pub body: String,
    pub body_size: i64,
    pub tags: Vec<String>,
    pub origin: Option<Origin>,
    pub reply_to: Option<JobId>,
    pub outcome: Option<String>,
    pub reason: Option<String>,
    pub state: State,
    pub created_at: i64,
    pub updated_at: i64,
    pub seq: i64,
    pub updated_seq: i64,
    pub priority: Priority,
    pub expects_reply: bool,
    pub model: Option<String>,
    /// `main` or `worker`; null for a job stored before roles existed.
    pub from_role: Option<String>,
    pub hops: u8,
    pub parent: Option<JobId>,
    pub profile: Option<String>,
    /// Opaque limit strings from the main agent; `None` when the job carries none.
    pub limits: Option<Vec<String>>,
    /// The broadcast this job is one copy of; each recipient's copy is a job of its own.
    pub group: Option<i64>,
    pub due_secs: Option<i64>,
    /// The `delivery` object: receipts and deadlines, set by the server only.
    pub receipts: Receipts,
    pub attachments: Vec<Attachment>,
}

impl Job {
    pub fn to_json(&self, view: View) -> Value {
        let mut v = json!({
            "id": self.id.to_string(),
            "from": self.from,
            "to": self.to,
            "kind": self.kind.as_str(),
            "title": self.title,
            "tags": self.tags,
            "origin": self.origin,
            "reply_to": self.reply_to.map(|j| j.to_string()),
            "state": self.state.as_str(),
            "attachments": self.attachments.iter().map(Attachment::to_json).collect::<Vec<_>>(),
            "created_at": clock::rfc3339(self.created_at),
            "updated_at": clock::rfc3339(self.updated_at),
            "seq": self.seq,
            "updated_seq": self.updated_seq,
            "body_size": self.body_size,
            "priority": self.priority.as_str(),
            "expects_reply": self.expects_reply,
            "model": self.model,
            "from_role": self.from_role,
            "hops": self.hops,
            "parent": self.parent.map(|j| j.to_string()),
            "profile": self.profile,
            "limits": self.limits,
            "group": self.group.map(|g| format!("g{g}")),
            "due_secs": self.due_secs,
            "delivery": self.receipts.to_json(),
        });
        if let Some(obj) = v.as_object_mut() {
            let mut insert = |k: &str, value: Value| obj.insert(k.to_owned(), value);
            match view {
                View::Full => {
                    insert("body", Value::from(self.body.as_str()));
                    insert("body_truncated", Value::from(false));
                }
                View::Summary if self.kind.inlines(self.body_size) => {
                    insert("body", Value::from(self.body.as_str()));
                    insert("body_preview", Value::from(truncate(&self.body, limits::PREVIEW_CHARS)));
                    insert("body_truncated", Value::from(false));
                }
                View::Summary | View::Preview => {
                    insert("body_preview", Value::from(self.body.as_str()));
                    insert("body_truncated", Value::from(self.body_size > self.body.len() as i64));
                }
            }
            if let Some(outcome) = &self.outcome {
                obj.insert("outcome".to_owned(), Value::from(outcome.as_str()));
            }
            if let Some(reason) = &self.reason {
                obj.insert("reason".to_owned(), Value::from(reason.as_str()));
            }
        }
        v
    }

    fn is_party(&self, me: &AgentName) -> bool {
        self.from == me.as_str() || self.to == me.as_str()
    }
}

/// A page of jobs and the cursor to pass as `since` next time.
pub struct Listing {
    pub jobs: Vec<Job>,
    pub next: i64,
}

impl Listing {
    pub fn to_json(&self) -> Value {
        json!({
            "jobs": self.jobs.iter().map(|j| j.to_json(View::Summary)).collect::<Vec<_>>(),
            "next": self.next,
        })
    }
}

pub struct Link {
    pub job: JobId,
    pub repo: String,
    pub local_id: String,
    pub url: Option<String>,
    pub set_by: String,
    pub updated_at: i64,
}

impl Link {
    pub fn to_json(&self) -> Value {
        json!({
            "job": self.job.to_string(),
            "repo": self.repo,
            "id": self.local_id,
            "url": self.url,
            "set_by": self.set_by,
            "updated_at": clock::rfc3339(self.updated_at),
        })
    }
}

/// Outcome of looking up an `Idempotency-Key` before running a write.
#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    /// First use: run the request, then `finish_key` or `release_key`.
    Fresh,
    Replay {
        status: u16,
        body: String,
    },
    /// The same key is being served by another request right now.
    InFlight,
    Conflict,
}

/// An open attachment ready to stream back.
pub struct Download {
    pub file: File,
    pub sha256: String,
}

/// Wakes `wait` requests when any job changes. The version is guarded by a
/// mutex only because `Condvar` needs one; it is not a general lock.
struct Changes {
    version: Mutex<u64>,
    cv: Condvar,
    /// Set once at shutdown: every wait returns at once, so in-flight long polls
    /// do not hold the shutdown for their whole timeout.
    closing: AtomicBool,
}

impl Changes {
    fn current(&self) -> u64 {
        *self.version.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bump(&self) {
        let mut v = self.version.lock().unwrap_or_else(PoisonError::into_inner);
        *v = v.wrapping_add(1);
        self.cv.notify_all();
    }

    fn close(&self) {
        self.closing.store(true, Ordering::Relaxed);
        // Taken so that a waiter between its check of `closing` and its sleep cannot miss the notification.
        let _v = self.version.lock().unwrap_or_else(PoisonError::into_inner);
        self.cv.notify_all();
    }

    fn closing(&self) -> bool {
        self.closing.load(Ordering::Relaxed)
    }

    /// Sleeps until the version moves past `seen`, `deadline` passes or the store closes.
    fn wait_past(&self, seen: u64, deadline: Instant) {
        let mut v = self.version.lock().unwrap_or_else(PoisonError::into_inner);
        while *v == seen && !self.closing() {
            let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                return;
            };
            v = self.cv.wait_timeout(v, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

/// The receipt columns that end every job column list, in the order `job_from_row` reads them.
macro_rules! receipt_columns {
    () => {
        ", due_secs, delivered_at, handoff_at, handoff_via, handoff_attempts, handoff_error, read_at, overdue_at, \
         overdue_stage, dead_at"
    };
}
/// How many columns the job column lists select; a query that adds one reads it at this index.
pub(super) const JOB_COLUMN_COUNT: usize = 36;

const JOB_COLUMNS: &str = concat!(
    "id, from_agent, to_agent, kind, title, body, length(CAST(body AS BLOB)), tags, origin, reply_to, outcome, \
     reason, state, created_at, updated_at, seq, updated_seq, priority, expects_reply, model, from_role, hops, \
     parent, profile, group_id, limits",
    receipt_columns!()
);
/// The body column must agree with `Kind::inlines`, `limits::INLINE_BYTES` and `limits::PREVIEW_CHARS`.
const SUMMARY_COLUMNS: &str = concat!(
    "id, from_agent, to_agent, kind, title, \
     CASE WHEN kind IN ('message', 'notice') AND length(CAST(body AS BLOB)) <= 4096 \
     THEN body ELSE substr(body, 1, 200) END, length(CAST(body AS BLOB)), \
     tags, origin, reply_to, outcome, reason, state, created_at, updated_at, seq, updated_seq, \
     priority, expects_reply, model, from_role, hops, parent, profile, group_id, limits",
    receipt_columns!()
);
/// The body column must agree with `limits::PREVIEW_CHARS`.
const PREVIEW_COLUMNS: &str = concat!(
    "id, from_agent, to_agent, kind, title, substr(body, 1, 200), length(CAST(body AS BLOB)), \
     tags, origin, reply_to, outcome, reason, state, created_at, updated_at, seq, updated_seq, \
     priority, expects_reply, model, from_role, hops, parent, profile, group_id, limits",
    receipt_columns!()
);

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS counters (name TEXT PRIMARY KEY, value INTEGER NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    from_agent TEXT NOT NULL,
    to_agent TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    tags TEXT NOT NULL,
    origin TEXT,
    reply_to INTEGER,
    outcome TEXT,
    reason TEXT,
    state TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    updated_seq INTEGER NOT NULL,
    priority TEXT NOT NULL DEFAULT 'normal',
    expects_reply INTEGER NOT NULL DEFAULT 0,
    model TEXT,
    from_role TEXT,
    hops INTEGER NOT NULL DEFAULT 0,
    parent INTEGER,
    profile TEXT,
    group_id INTEGER,
    limits TEXT
) STRICT;
CREATE INDEX IF NOT EXISTS jobs_inbox ON jobs (to_agent, seq);
CREATE INDEX IF NOT EXISTS jobs_outbox ON jobs (from_agent, updated_seq);
-- Walks down a thread (GET /threads/{id}); every schema since the first has reply_to, so old databases get it too.
CREATE INDEX IF NOT EXISTS jobs_reply_to ON jobs (reply_to);
CREATE TABLE IF NOT EXISTS attachments (
    job INTEGER NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    size INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    content_type TEXT,
    PRIMARY KEY (job, name)
) STRICT;
CREATE TABLE IF NOT EXISTS links (
    job INTEGER PRIMARY KEY REFERENCES jobs (id) ON DELETE CASCADE,
    repo TEXT NOT NULL,
    local_id TEXT NOT NULL,
    url TEXT,
    set_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS idempotency (
    agent TEXT NOT NULL,
    key TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,
    body_hash TEXT NOT NULL,
    status INTEGER,
    response TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (agent, key)
) STRICT;
CREATE TABLE IF NOT EXISTS agents (
    name TEXT PRIMARY KEY,
    last_seen INTEGER,
    about TEXT,
    rack_version TEXT,
    os TEXT,
    capabilities TEXT
) STRICT;
";

pub struct Store {
    /// One connection for all requests: `rusqlite::Connection` is not `Sync`,
    /// and two agents never make the lock a bottleneck.
    conn: Mutex<Connection>,
    data_dir: PathBuf,
    files: PathBuf,
    tmp: PathBuf,
    changes: Changes,
    /// `[limits]` upload sizes and `[quota]`.
    rules: UploadRules,
    free_space: uploads::FreeSpace,
    free_space_warned: AtomicBool,
    /// Upload sessions a request is writing right now: a set, since a session is
    /// either in it or not, and the lock is held only to insert or remove an id.
    writing: Mutex<HashSet<i64>>,
    tmp_counter: AtomicU64,
    last_purge: AtomicI64,
    /// `[limits] open_tasks_per_pair`, counted from the jobs table so it survives restarts.
    open_task_limit: u32,
    /// `[limits] open_jobs_per_sender`, counted from the jobs table; 0 turns it off.
    open_job_limit: u32,
    /// The time of receipts and deadlines (`tracked_at`, `read_at`, `overdue_at`, `dead_at`);
    /// tests move it instead of sleeping. Other job timestamps use the system clock.
    clock: Clock,
    deadlines: Timers,
    last_sweep: AtomicI64,
    last_retire: AtomicI64,
    server_id: String,
}

/// The SQLite database in the data directory.
pub const DB_FILE: &str = "racking.db";

impl Store {
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        let files = data_dir.join("attachments");
        let tmp = data_dir.join("tmp");
        for dir in [data_dir, &files, &tmp] {
            fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        // The file keeps its name from before the rename to crewwire, so an existing data directory (a
        // Docker volume, `~/.local/share/racking`) opens unchanged: no data migration (docs/deploy.md).
        let db_path = data_dir.join(DB_FILE);
        let conn = Connection::open(&db_path).map_err(|e| format!("cannot open {}: {e}", db_path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        conn.execute_batch(SCHEMA)
            .and_then(|()| conn.execute_batch(admin::SCHEMA))
            .and_then(|()| conn.execute_batch(pairing::SCHEMA))
            .and_then(|()| conn.execute_batch(uploads::SCHEMA))
            .map_err(|e| format!("cannot set up the schema: {e}"))?;
        add_reply_columns(&conn).map_err(|e| format!("cannot add the priority columns: {e}"))?;
        add_columns(&conn, HINT_COLUMNS).map_err(|e| format!("cannot add the model and capabilities columns: {e}"))?;
        add_columns(&conn, ROLE_COLUMNS).map_err(|e| format!("cannot add the role columns: {e}"))?;
        add_columns(&conn, PROFILE_COLUMNS).map_err(|e| format!("cannot add the profile column: {e}"))?;
        add_columns(&conn, GROUP_COLUMNS)
            .and_then(|()| conn.execute_batch(GROUP_INDEX))
            .map_err(|e| format!("cannot add the group column: {e}"))?;
        add_columns(&conn, LIMITS_COLUMNS).map_err(|e| format!("cannot add the limits column: {e}"))?;
        add_columns(&conn, delivery::COLUMNS).map_err(|e| format!("cannot add the receipt columns: {e}"))?;
        add_columns(&conn, agents::CHILD_COLUMNS).map_err(|e| format!("cannot add the child column: {e}"))?;
        let server_id = delivery::load_server_id(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            data_dir: data_dir.to_owned(),
            files,
            tmp,
            rules: UploadRules::default(),
            free_space: Arc::new(df_free_space),
            free_space_warned: AtomicBool::new(false),
            writing: Mutex::new(HashSet::new()),
            changes: Changes {
                version: Mutex::new(0),
                cv: Condvar::new(),
                closing: AtomicBool::new(false),
            },
            tmp_counter: AtomicU64::new(0),
            last_purge: AtomicI64::new(0),
            open_task_limit: SenderLimits::default().open_tasks_per_pair,
            open_job_limit: SenderLimits::default().open_jobs_per_sender,
            clock: Clock::system(),
            deadlines: Timers::default(),
            last_sweep: AtomicI64::new(i64::MIN),
            last_retire: AtomicI64::new(i64::MIN),
            server_id,
        })
    }

    /// The clock and `[delivery]` deadlines of receipts and overdue marks.
    #[must_use]
    pub fn with_receipts(mut self, clock: Clock, deadlines: Timers) -> Self {
        self.clock = clock;
        self.deadlines = deadlines;
        self
    }

    /// Wakes every long poll for good, at shutdown.
    pub fn close_waits(&self) {
        self.changes.close();
    }

    /// Whether the server is shutting down, for the waits that poll instead of sleeping on `wait`.
    pub fn closing(&self) -> bool {
        self.changes.closing()
    }

    /// Moves the whole WAL into the database and empties it, so a stopped server
    /// leaves one self-contained file behind. Returns whether SQLite reported the
    /// checkpoint as blocked, and the WAL pages it moved
    /// ([SQLite: wal_checkpoint](https://www.sqlite.org/pragma.html#pragma_wal_checkpoint)).
    pub fn checkpoint(&self) -> Result<(bool, i64), String> {
        self.db()
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get::<_, i64>(0)? != 0, row.get::<_, i64>(2)?))
            })
            .map_err(|e| format!("cannot checkpoint the database: {e}"))
    }

    pub fn open_task_limit(&self) -> u32 {
        self.open_task_limit
    }

    #[must_use]
    pub fn with_open_task_limit(mut self, limit: u32) -> Self {
        self.open_task_limit = limit;
        self
    }

    pub fn open_job_limit(&self) -> u32 {
        self.open_job_limit
    }

    #[must_use]
    pub fn with_open_job_limit(mut self, limit: u32) -> Self {
        self.open_job_limit = limit;
        self
    }

    /// A panic while holding the lock cannot leave a transaction open (it rolls
    /// back on drop), so a poisoned connection is still consistent.
    fn db(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
