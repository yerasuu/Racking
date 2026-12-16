//! Receipts and deadlines: the `delivery` object of a job, orthogonal to its `state` so that
//! clients which treat an unknown state as closed keep working. Deadlines are measured on the
//! store's `Clock` from `tracked_at`, the clock's time when the job was stored; a job stored
//! before receipts has no `tracked_at` and never goes overdue.

use std::str::FromStr;
use std::sync::atomic::Ordering;

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

use super::{
    JOB_COLUMNS, Job, Kind, Listing, State, Store, View, bump_counter, job_from_row, load_attachments, load_job,
    not_yours, set_state,
};
use crate::accounts::os_random;
use crate::clock;
use crate::config::Deadlines;
use crate::error::{ApiError, ApiResult, Code};
use crate::types::{AgentName, JobId, Seq, hex};

/// Databases made before receipts lack these; every one is nullable and null means "not yet"
/// (or, for `tracked_at`, "stored before receipts").
pub(super) const COLUMNS: &[(&str, &str, &str)] = &[
    ("jobs", "tracked_at", "INTEGER"),
    ("jobs", "due_secs", "INTEGER"),
    ("jobs", "delivered_at", "INTEGER"),
    ("jobs", "handoff_at", "INTEGER"),
    ("jobs", "handoff_via", "TEXT"),
    ("jobs", "handoff_attempts", "INTEGER"),
    ("jobs", "handoff_error", "TEXT"),
    ("jobs", "read_at", "INTEGER"),
    ("jobs", "overdue_at", "INTEGER"),
    ("jobs", "overdue_stage", "TEXT"),
    ("jobs", "dead_at", "INTEGER"),
    // When the agent's delivery daemon was last seen; null for an agent that never ran one.
    ("agents", "daemon_seen_at", "INTEGER"),
];

/// The sweep runs at most this often, from request handling, so no extra thread lives.
pub const SWEEP_SECS: i64 = 15;

/// States a job can still go overdue in; every other state is terminal.
const OPEN_STATES: &str = "('sent', 'received', 'accepted')";

/// The step a job waits for. `Deliver` and `Handoff` belong to the delivery daemon (`crew daemon`)
/// and apply only to a recipient that has one: its daemon was seen (`agents.daemon_seen_at`) or
/// confirmed a delivery (a job to it has a `delivered_at`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Deliver,
    Handoff,
    Read,
    Result,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Deliver => "deliver",
            Stage::Handoff => "handoff",
            Stage::Read => "read",
            Stage::Result => "result",
        }
    }
}

impl FromStr for Stage {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "deliver" => Ok(Stage::Deliver),
            "handoff" => Ok(Stage::Handoff),
            "read" => Ok(Stage::Read),
            "result" => Ok(Stage::Result),
            other => Err(format!(
                "overdue_stage `{other}` must be deliver, handoff, read or result"
            )),
        }
    }
}

/// The receipts of one job as stored. Only the server writes them: no route takes them as input.
#[derive(Default)]
pub struct Receipts {
    pub delivered_at: Option<i64>,
    pub handoff_at: Option<i64>,
    pub handoff_via: Option<String>,
    pub handoff_attempts: Option<i64>,
    pub handoff_error: Option<String>,
    pub read_at: Option<i64>,
    pub overdue_at: Option<i64>,
    pub overdue_stage: Option<Stage>,
    pub dead_at: Option<i64>,
}

impl Receipts {
    /// Every key is always present, null when unset, so a reader never has to tell a missing
    /// key from an empty one.
    pub fn to_json(&self) -> Value {
        let time = |t: Option<i64>| t.map(clock::rfc3339);
        json!({
            "delivered_at": time(self.delivered_at),
            "handoff_at": time(self.handoff_at),
            "handoff_via": self.handoff_via,
            "handoff_attempts": self.handoff_attempts,
            "handoff_error": self.handoff_error,
            "read_at": time(self.read_at),
            "overdue_at": time(self.overdue_at),
            "overdue_stage": self.overdue_stage.map(Stage::as_str),
            "dead_at": time(self.dead_at),
        })
    }
}

/// Deadlines in seconds of the store's clock, from `[delivery]`.
#[derive(Clone, Copy)]
pub struct Timers {
    deliver: i64,
    handoff: i64,
    read: i64,
    result: i64,
    /// Seconds without a daemon after which an agent is retired; 0 means never.
    retire: i64,
}

impl From<Deadlines> for Timers {
    fn from(d: Deadlines) -> Self {
        // The config caps each at 30 days, so they fit.
        let secs = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        Self {
            deliver: secs(d.deliver_secs),
            handoff: secs(d.handoff_secs),
            read: secs(d.read_secs),
            result: secs(d.result_secs),
            retire: secs(d.retire_secs),
        }
    }
}

impl Default for Timers {
    fn default() -> Self {
        Deadlines::default().into()
    }
}

/// Who asks to close a job: its sender, or an agent the owner trusts with every job (admin or main).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Closer {
    Sender,
    Override,
}

/// One row of `GET /overdue`: a summary, never a body.
pub struct OverdueEntry {
    id: JobId,
    kind: String,
    from: String,
    to: String,
    title: String,
    state: String,
    stage: Option<Stage>,
    overdue_at: i64,
    age: i64,
}

impl OverdueEntry {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id.to_string(),
            "kind": self.kind,
            "from": self.from,
            "to": self.to,
            "title": self.title,
            "state": self.state,
            "stage": self.stage.map(Stage::as_str),
            "overdue_at": clock::rfc3339(self.overdue_at),
            "age_secs": self.age,
        })
    }
}

/// What the sweep needs of a job to find the step it waits for.
struct Candidate {
    id: i64,
    kind: Kind,
    state: State,
    expects_reply: bool,
    to: String,
    tracked_at: i64,
    due_secs: Option<i64>,
    delivered_at: Option<i64>,
    handoff_at: Option<i64>,
    read_at: Option<i64>,
    marked: Option<Stage>,
}

impl Candidate {
    /// The step the job waits for and its deadline, or `None` when it waits for nothing the
    /// server times (a read notice, or a message or report that expects no reply). Once read, a
    /// task waits for its result and a message or report that expects a reply for its answer, both
    /// within `result` (a task's own `due_secs` first); otherwise the asker would never learn that
    /// its question was read and left.
    fn pending(&self, deadlines: Timers, daemon: bool) -> Option<(Stage, i64)> {
        if self.read_at.is_none() {
            // A recipient that reads its inbox itself needs no daemon receipts, so reading ends them.
            return Some(match (daemon, self.delivered_at, self.handoff_at) {
                (true, None, _) => (Stage::Deliver, deadlines.deliver),
                (true, Some(_), None) => (Stage::Handoff, deadlines.handoff),
                _ => (Stage::Read, deadlines.read),
            });
        }
        let waits = match self.kind {
            Kind::Task => matches!(self.state, State::Received | State::Accepted),
            Kind::Message | Kind::Report => self.expects_reply && self.state == State::Received,
            Kind::Notice | Kind::Comment | Kind::Result => false,
        };
        waits.then(|| (Stage::Result, self.due_secs.unwrap_or(deadlines.result)))
    }
}

impl Store {
    /// The random id of this database, made once; a recreated database gets a new one, so a
    /// client that keys what it has seen by (server_id, job id) cannot mistake new jobs for old.
    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    /// Marks the jobs past a deadline, at most once every `SWEEP_SECS` of the store's clock.
    pub fn sweep_if_due(&self) {
        let now = self.clock.now();
        let last = self.last_sweep.load(Ordering::Relaxed);
        if now.saturating_sub(last) < SWEEP_SECS
            || self
                .last_sweep
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        match self.sweep(now) {
            Ok(0) => {}
            Ok(marked) => {
                tracing::info!(target: "crewwire::store", jobs = marked, "marked jobs overdue");
                self.changes.bump();
            }
            Err(e) => tracing::warn!(target: "crewwire::store", error = %e.message, "overdue sweep failed"),
        }
    }

    /// Retires agents at most every `SWEEP_SECS` of the store's clock, like `sweep_if_due`.
    /// `main` is the main agent, which is never retired.
    pub fn retire_if_due(&self, main: Option<&AgentName>) {
        let now = self.clock.now();
        let last = self.last_retire.load(Ordering::Relaxed);
        if self.deadlines.retire <= 0
            || now.saturating_sub(last) < SWEEP_SECS
            || self
                .last_retire
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        match self.retire(now, main) {
            Ok(retired) if retired.is_empty() => {}
            Ok(retired) => {
                for (agent, jobs) in &retired {
                    tracing::info!(target: "crewwire::store", agent = %agent, jobs, "retired agent: closed its open jobs");
                    let result = format!("{}; closed {jobs} jobs", self.retire_detail());
                    let entry = super::admin::AuditEntry {
                        actor: "server",
                        action: "retire_agent",
                        target: Some(agent),
                        result: &result,
                    };
                    if let Err(e) = self.audit(&entry) {
                        tracing::warn!(target: "crewwire::store", error = %e.message, "could not audit a retirement");
                    }
                }
                self.changes.bump();
            }
            Err(e) => tracing::warn!(target: "crewwire::store", error = %e.message, "retire sweep failed"),
        }
    }

    /// The detail of a retirement, e.g. `retired: no daemon for 14 days`.
    fn retire_detail(&self) -> String {
        let secs = self.deadlines.retire;
        if secs % 86_400 == 0 {
            let days = secs / 86_400;
            format!("retired: no daemon for {days} day{}", if days == 1 { "" } else { "s" })
        } else {
            format!("retired: no daemon for {secs} s")
        }
    }

    /// Closes every open job addressed to an agent whose daemon has not been seen for
    /// `[delivery] retire_secs`, as `close_job` does for an overdue one: a task becomes `failed`
    /// with reason `abandoned`, any other kind keeps its state, and all get `dead_at`, so the purge
    /// treats them as closed (an unread delivery job is no longer kept forever). The age of an
    /// agent counts from `daemon_seen_at`; one that never ran a daemon, from its `last_seen`, and
    /// one never seen at all, from its oldest open job (jobs stored before receipts have no start
    /// time, so such an agent is left alone). Agents with no open job, the `main` agent and
    /// `retire_secs = 0` are never touched. Returns each retired agent with how many jobs it closed.
    pub(super) fn retire(&self, now: i64, main: Option<&AgentName>) -> ApiResult<Vec<(String, usize)>> {
        let limit = self.deadlines.retire;
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let waiting: Vec<(String, Option<i64>)> = {
            let mut stmt = tx.prepare_cached(&format!(
                "SELECT to_agent, MIN(tracked_at) FROM jobs WHERE dead_at IS NULL AND state IN {OPEN_STATES} \
                 GROUP BY to_agent"
            ))?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        let wall = clock::now();
        let mut retired = Vec::new();
        for (agent, oldest) in waiting {
            if main.is_some_and(|m| m.as_str() == agent) {
                continue;
            }
            let (daemon_seen, last_seen) = tx
                .query_row(
                    "SELECT daemon_seen_at, last_seen FROM agents WHERE name = ?1",
                    [&agent],
                    |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
                )
                .optional()?
                .unwrap_or((None, None));
            let Some(since) = daemon_seen.or(last_seen).or(oldest) else {
                continue;
            };
            if now.saturating_sub(since) < limit {
                continue;
            }
            let open: Vec<(i64, Kind)> = {
                let mut stmt = tx.prepare_cached(&format!(
                    "SELECT id, kind FROM jobs WHERE to_agent = ?1 AND dead_at IS NULL AND state IN {OPEN_STATES}"
                ))?;
                let rows = stmt.query_map([&agent], |row| {
                    Ok((row.get(0)?, row.get::<_, super::Parsed<Kind>>(1)?.0))
                })?;
                rows.collect::<Result<_, _>>()?
            };
            for (id, kind) in &open {
                if *kind == Kind::Task {
                    set_state(&tx, JobId::new(*id), State::Failed, Some(ABANDONED), wall)?;
                } else {
                    let updated_seq = bump_counter(&tx, "updated")?;
                    tx.execute(
                        "UPDATE jobs SET updated_seq = ?2, updated_at = ?3 WHERE id = ?1",
                        params![id, updated_seq, wall],
                    )?;
                }
                tx.execute("UPDATE jobs SET dead_at = ?2 WHERE id = ?1", params![id, now])?;
            }
            retired.push((agent, open.len()));
        }
        tx.commit()?;
        Ok(retired)
    }

    /// Sets `overdue_at` and `overdue_stage` on each job past the deadline of the step it waits
    /// for, once per step, and bumps its `updated_seq` so the sender's outbox wait wakes.
    /// Returns how many it marked.
    pub(super) fn sweep(&self, now: i64) -> ApiResult<usize> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let daemon_agents: Vec<String> = {
            // The union keeps working on a database where receipts were written before the
            // presence column existed; either fact says the recipient runs a daemon.
            let mut stmt = tx.prepare_cached(
                "SELECT name FROM agents WHERE daemon_seen_at IS NOT NULL \
                 UNION SELECT DISTINCT to_agent FROM jobs WHERE delivered_at IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        let due: Vec<(i64, Stage)> = {
            let mut stmt = tx.prepare_cached(&format!(
                "SELECT id, kind, state, to_agent, tracked_at, due_secs, delivered_at, handoff_at, read_at, \
                 overdue_stage, expects_reply FROM jobs WHERE tracked_at IS NOT NULL AND tracked_at <= ?1 AND dead_at IS NULL \
                 AND state IN {OPEN_STATES} AND kind IN ('task', 'notice', 'message', 'report')"
            ))?;
            // A task's `due_secs` may be as short as 1 s, so only jobs stored this very second are left out.
            let rows = stmt.query_map([now - 1], |row| {
                Ok(Candidate {
                    id: row.get(0)?,
                    kind: row.get::<_, super::Parsed<Kind>>(1)?.0,
                    state: row.get::<_, super::Parsed<State>>(2)?.0,
                    to: row.get(3)?,
                    tracked_at: row.get(4)?,
                    due_secs: row.get(5)?,
                    delivered_at: row.get(6)?,
                    handoff_at: row.get(7)?,
                    read_at: row.get(8)?,
                    marked: row.get::<_, Option<super::Parsed<Stage>>>(9)?.map(|s| s.0),
                    expects_reply: row.get(10)?,
                })
            })?;
            let mut due = Vec::new();
            for row in rows {
                let c = row?;
                let daemon = daemon_agents.contains(&c.to);
                if let Some((stage, deadline)) = c.pending(self.deadlines, daemon)
                    && now - c.tracked_at >= deadline
                    && c.marked != Some(stage)
                {
                    due.push((c.id, stage));
                }
            }
            due
        };
        let wall = clock::now();
        for (id, stage) in &due {
            let updated_seq = bump_counter(&tx, "updated")?;
            tx.execute(
                "UPDATE jobs SET overdue_at = ?2, overdue_stage = ?3, updated_seq = ?4, updated_at = ?5 WHERE id = ?1",
                params![id, now, stage.as_str(), updated_seq, wall],
            )?;
        }
        tx.commit()?;
        Ok(due.len())
    }

    /// Overdue jobs that are still open and not closed: the caller's own sent jobs, or with
    /// `everyone` (the caller is admin or main, which the HTTP edge checks) every agent's.
    pub fn overdue(&self, me: &AgentName, everyone: bool, limit: u32) -> ApiResult<Vec<OverdueEntry>> {
        let now = self.clock.now();
        let conn = self.db();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT id, kind, from_agent, to_agent, title, state, overdue_stage, overdue_at, tracked_at FROM jobs \
             WHERE overdue_at IS NOT NULL AND dead_at IS NULL AND state IN {OPEN_STATES} \
             AND (?1 IS NULL OR from_agent = ?1) ORDER BY overdue_at, id LIMIT ?2"
        ))?;
        let only = (!everyone).then_some(me.as_str());
        let rows = stmt.query_map(params![only, limit], |row| {
            Ok(OverdueEntry {
                id: JobId::new(row.get(0)?),
                kind: row.get(1)?,
                from: row.get(2)?,
                to: row.get(3)?,
                title: row.get(4)?,
                state: row.get(5)?,
                stage: row.get::<_, Option<super::Parsed<Stage>>>(6)?.map(|s| s.0),
                overdue_at: row.get(7)?,
                age: now - row.get::<_, Option<i64>>(8)?.unwrap_or(now),
            })
        })?;
        rows.map(|r| r.map_err(ApiError::from)).collect()
    }

    /// Gives up on an overdue job: a task becomes `failed` with reason `abandoned`, which frees
    /// its slot in `open_tasks_per_pair` and a worker's `max_open_jobs`; a notice, message or
    /// report keeps its state. Either way `dead_at` is set, so it never goes overdue again and
    /// counts as closed for the purge. Returns the job and whether this call closed it; a job
    /// closed already answers as it is.
    pub fn close_job(&self, me: &AgentName, id: JobId, closer: Closer) -> ApiResult<(Job, bool)> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let job = load_job(&tx, id, View::Full)?;
        if closer == Closer::Sender && job.from != me.as_str() {
            if job.to == me.as_str() {
                return Err(ApiError::new(
                    Code::NotYours,
                    format!(
                        "only the sender {}, an admin or the main agent can close {id}",
                        job.from
                    ),
                    format!("As the recipient, finish it: POST /jobs/{id}/reject, or accept and send a result."),
                ));
            }
            return Err(not_yours(&job));
        }
        if job.receipts.dead_at.is_some() {
            return Ok((job, false));
        }
        if job.receipts.overdue_at.is_none() || !matches!(job.state, State::Sent | State::Received | State::Accepted) {
            return Err(ApiError::new(
                Code::BadTransition,
                format!("job {id} is {} and not overdue, cannot close", job.state.as_str()),
                "Only an overdue job is closed (GET /overdue lists them); a job still sent can be cancelled.",
            ));
        }
        let now = self.clock.now();
        let wall = clock::now();
        if job.kind == Kind::Task {
            set_state(&tx, id, State::Failed, Some(ABANDONED), wall)?;
        } else {
            let updated_seq = bump_counter(&tx, "updated")?;
            tx.execute(
                "UPDATE jobs SET updated_seq = ?2, updated_at = ?3 WHERE id = ?1",
                params![id.get(), updated_seq, wall],
            )?;
        }
        tx.execute("UPDATE jobs SET dead_at = ?2 WHERE id = ?1", params![id.get(), now])?;
        let job = load_job(&tx, id, View::Full)?;
        tx.commit()?;
        drop(conn);
        self.changes.bump();
        Ok((job, true))
    }
}

impl Store {
    /// The caller's jobs its daemon has not confirmed yet, whole (body and attachment summaries),
    /// by `seq`. Acknowledgement-based: a job stays listed until `confirm_delivered`, so `since`
    /// only pages. Reads nothing in the agent's name: no `received`, no `read_at`, no state.
    /// Only jobs stored with receipts, open and not closed, so a first daemon does not pull the
    /// whole history; a page stops after `DELIVERY_PAGE_BYTES` of bodies (at least one job).
    pub fn deliveries(&self, me: &AgentName, since: Seq, limit: u32) -> ApiResult<Listing> {
        let conn = self.db();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {JOB_COLUMNS} FROM jobs WHERE to_agent = ?1 AND seq > ?2 AND delivered_at IS NULL \
             AND tracked_at IS NOT NULL AND dead_at IS NULL AND state IN {OPEN_STATES} ORDER BY seq LIMIT ?3"
        ))?;
        let rows = stmt.query_map(params![me.as_str(), since.get(), limit], job_from_row)?;
        let mut jobs = Vec::new();
        let mut bytes = 0;
        for row in rows {
            let mut job = row?;
            bytes += job.body_size;
            if !jobs.is_empty() && bytes > DELIVERY_PAGE_BYTES {
                break;
            }
            job.attachments = load_attachments(&conn, job.id)?;
            jobs.push(job);
        }
        let next = jobs.last().map_or(since.get(), |j| j.seq);
        Ok(Listing { jobs, next })
    }

    /// The recipient's daemon stored the job on its machine: sets `delivered_at` once, from the
    /// store's clock, and ends a `deliver` mark. A repeat answers the job unchanged. `server_id`
    /// is what the daemon believes this server is: another one means its spool belongs to
    /// another database, whose job ids name other jobs (409).
    pub fn confirm_delivered(&self, me: &AgentName, id: JobId, server_id: &str) -> ApiResult<Job> {
        if server_id != self.server_id {
            return Err(ApiError::new(
                Code::Conflict,
                format!(
                    "server_id {} is not this server's",
                    crate::types::truncate(server_id, 64)
                ),
                "This database is another one than the one your spool came from (it was recreated or you point \
                 at another server): start a new spool for the server_id of GET /whoami, keep the old one.",
            ));
        }
        self.receipt(me, id, "confirm the delivery of", |tx, job, now| {
            if job.receipts.delivered_at.is_some() {
                return Ok(false);
            }
            tx.execute(
                "UPDATE jobs SET delivered_at = ?2, \
                 overdue_at = CASE WHEN overdue_stage = 'deliver' THEN NULL ELSE overdue_at END, \
                 overdue_stage = CASE WHEN overdue_stage = 'deliver' THEN NULL ELSE overdue_stage END \
                 WHERE id = ?1",
                params![id.get(), now],
            )?;
            Ok(true)
        })
    }

    /// One attempt of the recipient's daemon to hand the job to the agent. Attempts only move
    /// forward: one not newer than the stored count changes nothing, so a retried or late report
    /// cannot undo a newer one. A successful one (`held` included: the owner's mode keeps it on
    /// the machine, and the sender sees why) sets `handoff_at` once and ends a `deliver` or
    /// `handoff` mark; a failed one only records the attempt and its error, so the `handoff`
    /// deadline still runs. Needs a delivery receipt first. An attempt more than
    /// `MAX_ATTEMPT_JUMP` past the stored one is refused (400).
    pub fn record_handoff(&self, me: &AgentName, id: JobId, handoff: &Handoff) -> ApiResult<Job> {
        self.receipt(me, id, "record a handoff of", |tx, job, now| {
            if job.receipts.delivered_at.is_none() {
                return Err(ApiError::new(
                    Code::BadTransition,
                    format!("job {id} has no delivery receipt yet"),
                    format!("Confirm it first: POST /jobs/{id}/delivered."),
                ));
            }
            let stored = job.receipts.handoff_attempts.unwrap_or(0);
            if stored >= handoff.attempt {
                return Ok(false);
            }
            if handoff.attempt > stored.saturating_add(MAX_ATTEMPT_JUMP) {
                return Err(ApiError::new(
                    Code::BadRequest,
                    format!(
                        "attempt: {} is more than {MAX_ATTEMPT_JUMP} past the stored {stored}",
                        handoff.attempt
                    ),
                    format!(
                        "Attempts count up one by one from the stored handoff_attempts (GET /jobs/{id}); send the \
                         next one, at most {}.",
                        stored.saturating_add(MAX_ATTEMPT_JUMP)
                    ),
                ));
            }
            tx.execute(
                "UPDATE jobs SET handoff_attempts = ?2, handoff_via = ?3, handoff_error = ?4, \
                 handoff_at = CASE WHEN ?5 THEN coalesce(handoff_at, ?6) ELSE handoff_at END, \
                 overdue_at = CASE WHEN ?5 AND overdue_stage IN ('deliver', 'handoff') THEN NULL ELSE overdue_at END, \
                 overdue_stage = CASE WHEN ?5 AND overdue_stage IN ('deliver', 'handoff') THEN NULL \
                 ELSE overdue_stage END WHERE id = ?1",
                params![
                    id.get(),
                    handoff.attempt,
                    handoff.via.as_str(),
                    handoff.error,
                    handoff.ok,
                    now
                ],
            )?;
            Ok(true)
        })
    }

    /// Runs `write` for a job of which `me` is the recipient; when it changed the row, moves
    /// `updated_seq` so the sender's outbox wait sees the receipt.
    fn receipt(
        &self,
        me: &AgentName,
        id: JobId,
        verb: &str,
        write: impl FnOnce(&Transaction<'_>, &Job, i64) -> ApiResult<bool>,
    ) -> ApiResult<Job> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let job = load_job(&tx, id, View::Summary)?;
        if job.to != me.as_str() {
            if job.from == me.as_str() {
                return Err(ApiError::new(
                    Code::NotYours,
                    format!("only the recipient {} can {verb} {id}", job.to),
                    "Receipts come from the recipient's machine; as the sender, follow them in GET /outbox.",
                ));
            }
            return Err(not_yours(&job));
        }
        if !write(&tx, &job, self.clock.now())? {
            return Ok(job);
        }
        let updated_seq = bump_counter(&tx, "updated")?;
        tx.execute(
            "UPDATE jobs SET updated_seq = ?2, updated_at = ?3 WHERE id = ?1",
            params![id.get(), updated_seq, clock::now()],
        )?;
        let job = load_job(&tx, id, View::Summary)?;
        tx.commit()?;
        drop(conn);
        self.changes.bump();
        Ok(job)
    }
}

/// How far one handoff report may move `handoff_attempts` past the stored count. Attempts only
/// move forward, so a single report of a huge number would freeze every later receipt of the job;
/// a daemon counts one by one, and a few reports lost on the way stay far below this.
const MAX_ATTEMPT_JUMP: i64 = 100;

/// Bodies a page of `GET /deliveries/wait` carries at most, past its first job: up to 50 reports
/// of 1 MiB would otherwise make one answer of 50 MiB.
const DELIVERY_PAGE_BYTES: i64 = 4 << 20;

/// How the daemon handed a job over: into a live session, by launching an agent, or not at all
/// because the owner's mode holds it on the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    Session,
    Launch,
    Held,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Session => "session",
            Via::Launch => "launch",
            Via::Held => "held",
        }
    }
}

impl FromStr for Via {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "session" => Ok(Via::Session),
            "launch" => Ok(Via::Launch),
            "held" => Ok(Via::Held),
            other => Err(format!(
                "via `{}` must be session, launch or held",
                crate::types::truncate(other, 40)
            )),
        }
    }
}

/// A handoff report, checked at the HTTP edge: `attempt` from 1, `error` already cut and cleaned.
pub struct Handoff {
    pub via: Via,
    pub attempt: i64,
    pub ok: bool,
    pub error: Option<String>,
}

/// The `reason` of a task its sender closed.
pub const ABANDONED: &str = "abandoned";

/// The recipient has read the job: sets `read_at` once and drops an overdue mark of a step
/// before reading, which reading ends. A mark of `result` stays, as the task is still late.
/// `read_at` moves no `updated_seq` on its own: every path that sets it for a job stored with
/// receipts also moves the job to `received`, or the recipient already moved it.
pub(super) fn mark_read(tx: &Transaction<'_>, id: JobId, now: i64) -> ApiResult<()> {
    tx.execute(
        "UPDATE jobs SET read_at = ?2, \
         overdue_at = CASE WHEN overdue_stage = 'result' THEN overdue_at ELSE NULL END, \
         overdue_stage = CASE WHEN overdue_stage = 'result' THEN overdue_stage ELSE NULL END \
         WHERE id = ?1 AND read_at IS NULL",
        params![id.get(), now],
    )?;
    Ok(())
}

/// The id kept in `settings`, made from the OS random source the first time.
pub(super) fn load_server_id(conn: &rusqlite::Connection) -> Result<String, String> {
    let stored: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE name = 'server_id'", [], |row| {
            row.get(0)
        })
        .optional()
        .map_err(|e| format!("cannot read the server id: {e}"))?;
    if let Some(id) = stored {
        return Ok(id);
    }
    let mut bytes = [0u8; 16];
    os_random(&mut bytes).map_err(|e| format!("cannot read the OS random source: {e}"))?;
    let id = hex(&bytes);
    // `OR IGNORE` and a read back, so two servers opening one new database agree on one id.
    conn.execute(
        "INSERT OR IGNORE INTO settings (name, value) VALUES ('server_id', ?1)",
        [&id],
    )
    .and_then(|_| {
        conn.query_row("SELECT value FROM settings WHERE name = 'server_id'", [], |row| {
            row.get(0)
        })
    })
    .map_err(|e| format!("cannot store the server id: {e}"))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rusqlite::Connection;
    use serde::Deserialize;

    use super::super::tests::{TempDir, agent, delivery, task};
    use super::super::{Delivery, Move, NewJob, Outcome};
    use super::*;
    use crate::clock::Clock;
    use crate::types::Seq;

    const T0: i64 = 1_900_000_000;

    fn store_at(clock: &Clock) -> (TempDir, Store) {
        let dir = TempDir::new();
        let s = Store::open(&dir.0)
            .expect("open")
            .with_receipts(clock.clone(), Timers::default());
        (dir, s)
    }

    fn stage_of(s: &Store, me: &AgentName, id: JobId) -> Option<Stage> {
        s.get_job_with(me, id, Delivery::Peek)
            .expect("job")
            .receipts
            .overdue_stage
    }

    #[test]
    fn read_and_result_go_overdue_on_the_fake_clock() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        let t = s.create_job(&linux, task("windows")).expect("task");
        let n = s
            .create_job(&linux, delivery(Kind::Notice, "windows", "heads up"))
            .expect("notice");
        let m = s
            .create_job(&linux, delivery(Kind::Message, "windows", "hi"))
            .expect("message");
        let r = s
            .create_job(&linux, delivery(Kind::Report, "windows", "findings"))
            .expect("report");
        let before = s.outbox(&linux, Seq::new(0), 50).expect("outbox").next;

        clock.advance(899);
        assert_eq!(s.sweep(clock.now()).expect("sweep"), 0, "not yet");
        clock.advance(1);
        assert_eq!(
            s.sweep(clock.now()).expect("sweep"),
            4,
            "every unread kind at read_secs"
        );
        assert_eq!(s.sweep(clock.now()).expect("sweep"), 0, "marked once");
        for id in [t.id, n.id, m.id, r.id] {
            assert_eq!(stage_of(&s, &linux, id), Some(Stage::Read), "{id}");
        }
        let woke = s.outbox(&linux, Seq::new(before), 50).expect("outbox");
        assert_eq!(woke.jobs.len(), 4, "the mark moves updated_seq, so outbox waits wake");
        let json = woke.jobs[0].to_json(View::Summary);
        assert_eq!(json["delivery"]["overdue_stage"], "read");
        assert_eq!(json["delivery"]["overdue_at"], clock::rfc3339(T0 + 900));
        assert_eq!(json["state"], "sent", "state is untouched");

        s.inbox(&windows, Seq::new(0), None, 50).expect("inbox");
        for id in [n.id, m.id, r.id] {
            let job = s.get_job_with(&linux, id, Delivery::Peek).expect("job");
            assert_eq!(job.receipts.read_at, Some(T0 + 900), "{id}");
            assert_eq!(job.receipts.overdue_at, None, "reading ends a read mark: {id}");
        }
        assert_eq!(
            stage_of(&s, &linux, t.id),
            Some(Stage::Read),
            "listing a task does not read it"
        );
        s.get_job(&windows, t.id).expect("read the task");
        assert_eq!(stage_of(&s, &linux, t.id), None);
        s.move_job(&windows, t.id, Move::Accept, None).expect("accept");

        clock.advance(86_400 - 901);
        assert_eq!(s.sweep(clock.now()).expect("sweep"), 0);
        clock.advance(1);
        assert_eq!(
            s.sweep(clock.now()).expect("sweep"),
            1,
            "the accepted task at result_secs"
        );
        assert_eq!(stage_of(&s, &linux, t.id), Some(Stage::Result));
        let listed = s.overdue(&linux, false, 50).expect("overdue");
        assert_eq!(listed.len(), 1);
        let entry = listed[0].to_json();
        assert_eq!(
            (entry["id"].as_str(), entry["stage"].as_str()),
            (Some(t.id.to_string().as_str()), Some("result"))
        );
        assert_eq!(entry["age_secs"], 86_400);
        assert!(entry.get("body").is_none(), "summaries only");
    }

    #[test]
    fn a_task_s_due_secs_replaces_result_secs() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        let t = s
            .create_job(
                &linux,
                NewJob {
                    due_secs: Some(60),
                    ..task("windows")
                },
            )
            .expect("task");
        assert_eq!(t.to_json(View::Full)["due_secs"], 60);
        s.get_job(&windows, t.id).expect("read");
        clock.advance(59);
        assert_eq!(s.sweep(clock.now()).expect("sweep"), 0);
        clock.advance(1);
        assert_eq!(s.sweep(clock.now()).expect("sweep"), 1);
        assert_eq!(
            stage_of(&s, &linux, t.id),
            Some(Stage::Result),
            "received counts as waiting for a result"
        );
    }

    #[test]
    fn deliver_and_handoff_fire_only_for_a_recipient_with_a_delivery_receipt() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let linux = agent("linux");
        let a = s.create_job(&linux, task("windows")).expect("a");
        clock.advance(10 * 86_400);
        s.sweep(clock.now()).expect("sweep");
        assert_eq!(
            stage_of(&s, &linux, a.id),
            Some(Stage::Read),
            "no daemon: never deliver or handoff"
        );
        assert_eq!(
            s.db()
                .query_row(
                    "SELECT count(*) FROM jobs WHERE overdue_stage IN ('deliver', 'handoff')",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .expect("count"),
            0
        );

        // What a phase-2 daemon would write; nothing in phase 1 does.
        s.db()
            .execute(
                "UPDATE jobs SET delivered_at = ?2 WHERE id = ?1",
                params![a.id.get(), T0],
            )
            .expect("receipt");
        let b = s.create_job(&linux, task("windows")).expect("b");
        let other = s.create_job(&linux, task("mac")).expect("other");
        clock.advance(120);
        s.sweep(clock.now()).expect("sweep");
        assert_eq!(stage_of(&s, &linux, a.id), Some(Stage::Handoff));
        assert_eq!(stage_of(&s, &linux, b.id), Some(Stage::Deliver));
        assert_eq!(
            stage_of(&s, &linux, other.id),
            None,
            "another recipient keeps the read deadline"
        );
    }

    fn handoff(via: Via, attempt: i64, ok: bool, error: Option<&str>) -> Handoff {
        Handoff {
            via,
            attempt,
            ok,
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn a_daemon_equipped_recipient_waits_for_deliver_then_handoff_then_read() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        s.save_daemon_seen(&windows, T0).expect("daemon seen");
        let id = s.server_id().to_owned();
        let a = s.create_job(&linux, task("windows")).expect("a");
        let b = s
            .create_job(&linux, delivery(Kind::Message, "windows", "b"))
            .expect("b");
        let failed = s.create_job(&linux, task("windows")).expect("failed");
        let plain = s.create_job(&linux, task("mac")).expect("no daemon");

        clock.advance(119);
        assert_eq!(s.sweep(clock.now()).expect("sweep"), 0, "not yet");
        clock.advance(1);
        assert_eq!(
            s.sweep(clock.now()).expect("sweep"),
            3,
            "every job to windows at deliver_secs"
        );
        for job in [a.id, b.id, failed.id] {
            assert_eq!(stage_of(&s, &linux, job), Some(Stage::Deliver), "{job}");
        }
        assert_eq!(
            stage_of(&s, &linux, plain.id),
            None,
            "an agent without a daemon keeps read_secs"
        );

        let delivered = s.confirm_delivered(&windows, a.id, &id).expect("delivered");
        assert_eq!(delivered.receipts.delivered_at, Some(T0 + 120));
        assert_eq!(
            delivered.receipts.overdue_stage, None,
            "the receipt ends the deliver mark"
        );
        assert_eq!(
            (delivered.state, delivered.receipts.read_at),
            (State::Sent, None),
            "not read"
        );
        s.confirm_delivered(&windows, failed.id, &id).expect("delivered");
        s.record_handoff(
            &windows,
            failed.id,
            &handoff(Via::Session, 1, false, Some("no session")),
        )
        .expect("failed attempt");

        clock.advance(180);
        assert_eq!(
            s.sweep(clock.now()).expect("sweep"),
            2,
            "delivered without a handoff, at handoff_secs"
        );
        assert_eq!(stage_of(&s, &linux, a.id), Some(Stage::Handoff));
        assert_eq!(
            stage_of(&s, &linux, failed.id),
            Some(Stage::Handoff),
            "a failed attempt leaves the deadline running"
        );
        assert_eq!(stage_of(&s, &linux, b.id), Some(Stage::Deliver), "marked once");

        let held = s
            .record_handoff(&windows, a.id, &handoff(Via::Held, 1, true, Some("mode_off")))
            .expect("held");
        assert_eq!(held.receipts.handoff_at, Some(T0 + 300));
        assert_eq!(
            (
                held.receipts.handoff_via.as_deref(),
                held.receipts.handoff_error.as_deref()
            ),
            (Some("held"), Some("mode_off"))
        );
        assert_eq!(held.receipts.overdue_stage, None, "the handoff ends the handoff mark");

        clock.advance(600);
        s.sweep(clock.now()).expect("sweep");
        assert_eq!(
            stage_of(&s, &linux, a.id),
            Some(Stage::Read),
            "handed off, then read_secs"
        );
        assert_eq!(stage_of(&s, &linux, plain.id), Some(Stage::Read));

        s.inbox(&windows, Seq::new(0), None, 50).expect("inbox");
        assert_eq!(stage_of(&s, &linux, b.id), None, "reading ends a deliver mark");
        s.get_job(&windows, failed.id).expect("read");
        assert_eq!(stage_of(&s, &linux, failed.id), None, "reading ends a handoff mark");
        s.get_job(&windows, a.id).expect("read");
        s.move_job(&windows, a.id, Move::Accept, None).expect("accept");
        clock.advance(86_400);
        s.sweep(clock.now()).expect("sweep");
        assert_eq!(stage_of(&s, &linux, a.id), Some(Stage::Result));
        s.confirm_delivered(&windows, a.id, &id).expect("repeat");
        assert_eq!(stage_of(&s, &linux, a.id), Some(Stage::Result), "a result mark stays");
    }

    #[test]
    fn receipts_are_the_recipient_s_once_and_only_move_forward() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows, mac) = (agent("linux"), agent("windows"), agent("mac"));
        let id = s.server_id().to_owned();
        let t = s.create_job(&linux, task("windows")).expect("task");
        let code = |r: ApiResult<Job>| r.err().map(|e| e.code);
        assert_eq!(code(s.confirm_delivered(&windows, t.id, "other")), Some(Code::Conflict));
        assert_eq!(
            code(s.confirm_delivered(&linux, t.id, &id)),
            Some(Code::NotYours),
            "the sender"
        );
        assert_eq!(
            code(s.confirm_delivered(&mac, t.id, &id)),
            Some(Code::NotYours),
            "a stranger"
        );
        assert_eq!(
            code(s.record_handoff(&windows, t.id, &handoff(Via::Session, 1, true, None))),
            Some(Code::BadTransition),
            "a handoff needs a delivery receipt"
        );
        assert_eq!(
            code(s.confirm_delivered(&windows, JobId::new(999), &id)),
            Some(Code::NotFound)
        );

        let first = s.confirm_delivered(&windows, t.id, &id).expect("delivered");
        assert!(
            first.updated_seq > t.updated_seq,
            "the sender's outbox sees the receipt"
        );
        clock.advance(30);
        let again = s.confirm_delivered(&windows, t.id, &id).expect("repeat");
        assert_eq!(
            (again.receipts.delivered_at, again.updated_seq),
            (first.receipts.delivered_at, first.updated_seq),
            "a repeat changes nothing"
        );

        let two = s
            .record_handoff(&windows, t.id, &handoff(Via::Launch, 2, false, Some("busy")))
            .expect("attempt 2");
        assert_eq!(two.receipts.handoff_attempts, Some(2));
        let late = s
            .record_handoff(&windows, t.id, &handoff(Via::Session, 1, true, None))
            .expect("an older attempt");
        assert_eq!(
            (
                late.receipts.handoff_attempts,
                late.receipts.handoff_at,
                late.updated_seq
            ),
            (Some(2), None, two.updated_seq),
            "an older attempt changes nothing"
        );
        let three = s
            .record_handoff(&windows, t.id, &handoff(Via::Session, 3, true, None))
            .expect("attempt 3");
        assert_eq!(
            (
                three.receipts.handoff_attempts,
                three.receipts.handoff_at,
                three.receipts.handoff_via.as_deref(),
                three.receipts.handoff_error.as_deref()
            ),
            (Some(3), Some(T0 + 30), Some("session"), None)
        );
        assert_eq!(
            (three.state, three.receipts.read_at),
            (State::Sent, None),
            "receipts read nothing"
        );
    }

    #[test]
    fn deliveries_list_unconfirmed_jobs_whole_and_change_nothing() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        let id = s.server_id().to_owned();
        let report_body = "r".repeat(3 << 20);
        let t = s.create_job(&linux, task("windows")).expect("task");
        let r1 = s
            .create_job(&linux, delivery(Kind::Report, "windows", &report_body))
            .expect("report");
        let r2 = s
            .create_job(&linux, delivery(Kind::Report, "windows", &report_body))
            .expect("report");
        s.create_job(&windows, task("linux")).expect("the other way");
        let before = s.outbox(&linux, Seq::new(0), 50).expect("outbox").next;

        let page = s.deliveries(&windows, Seq::new(0), 50).expect("deliveries");
        assert_eq!(
            page.jobs.iter().map(|j| j.id).collect::<Vec<_>>(),
            [t.id, r1.id],
            "a page stops past 4 MiB of bodies"
        );
        assert_eq!(page.jobs[1].body.len(), 3 << 20, "whole bodies");
        let rest = s.deliveries(&windows, Seq::new(page.next), 50).expect("next page");
        assert_eq!(rest.jobs.iter().map(|j| j.id).collect::<Vec<_>>(), [r2.id]);
        assert_eq!(
            s.deliveries(&windows, Seq::new(0), 50).expect("again").jobs.len(),
            2,
            "listed again until confirmed"
        );
        assert!(
            s.outbox(&linux, Seq::new(before), 50).expect("outbox").jobs.is_empty(),
            "listing moved nothing"
        );
        let peeked = s.get_job_with(&linux, r1.id, Delivery::Peek).expect("job");
        assert_eq!((peeked.state, peeked.receipts.read_at), (State::Sent, None));

        s.confirm_delivered(&windows, t.id, &id).expect("delivered");
        let left = s.deliveries(&windows, Seq::new(0), 50).expect("after");
        assert_eq!(left.jobs.iter().map(|j| j.id).collect::<Vec<_>>(), [r1.id]);
        clock.advance(900);
        s.sweep(clock.now()).expect("sweep");
        s.close_job(&linux, r1.id, Closer::Sender).expect("close");
        assert_eq!(
            s.deliveries(&windows, Seq::new(0), 50)
                .expect("closed")
                .jobs
                .iter()
                .map(|j| j.id)
                .collect::<Vec<_>>(),
            [r2.id],
            "a closed job is not delivered"
        );
    }

    #[test]
    fn finished_and_closed_jobs_never_go_overdue() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        let rejected = s.create_job(&linux, task("windows")).expect("task");
        s.move_job(&windows, rejected.id, Move::Reject, Some("no"))
            .expect("reject");
        let done = s.create_job(&linux, task("windows")).expect("task");
        s.move_job(&windows, done.id, Move::Receive, None).expect("receive");
        s.move_job(&windows, done.id, Move::Accept, None).expect("accept");
        let result = NewJob {
            kind: Kind::Result,
            reply_to: Some(done.id),
            outcome: Some(Outcome::Done),
            ..task("linux")
        };
        s.create_job(&windows, result).expect("result");
        let asked = s
            .create_job(
                &linux,
                NewJob {
                    expects_reply: true,
                    ..delivery(Kind::Message, "windows", "which branch?")
                },
            )
            .expect("question");
        let answer = NewJob {
            reply_to: Some(asked.id),
            ..delivery(Kind::Message, "linux", "main")
        };
        s.create_job(&windows, answer).expect("answer");
        let unread = s
            .create_job(&linux, delivery(Kind::Notice, "windows", "x"))
            .expect("notice");
        clock.advance(900);
        s.sweep(clock.now()).expect("sweep");
        s.close_job(&linux, unread.id, Closer::Sender).expect("close");
        let before = s.outbox(&linux, Seq::new(0), 50).expect("outbox").next;

        clock.advance(100 * 86_400);
        // The answer of `windows` to `linux` and the result are unread by `linux` and go overdue; the rest must not.
        s.sweep(clock.now()).expect("sweep");
        for id in [rejected.id, done.id, asked.id] {
            assert_eq!(stage_of(&s, &linux, id), None, "{id}");
        }
        assert_eq!(
            stage_of(&s, &linux, unread.id),
            Some(Stage::Read),
            "a closed job keeps its last mark"
        );
        let moved = s.outbox(&linux, Seq::new(before), 50).expect("outbox");
        assert!(moved.jobs.is_empty(), "nothing of linux's moved again");
        assert!(s.overdue(&linux, false, 50).expect("overdue").is_empty());
    }

    #[test]
    fn close_fails_a_task_and_frees_its_slot() {
        let clock = Clock::manual(T0);
        let dir = TempDir::new();
        let s = Store::open(&dir.0)
            .expect("open")
            .with_open_task_limit(1)
            .with_receipts(clock.clone(), Timers::default());
        let (linux, windows, mac) = (agent("linux"), agent("windows"), agent("mac"));
        let t = s.create_job(&linux, task("windows")).expect("task");
        s.get_job(&windows, t.id).expect("read");
        s.move_job(&windows, t.id, Move::Accept, None).expect("accept");
        let accepted = |s: &Store| {
            s.inbox_with(&windows, Seq::new(0), Some(State::Accepted), 50, Delivery::Peek)
                .expect("inbox")
                .jobs
                .len()
        };
        assert_eq!(
            accepted(&s),
            1,
            "what `crew policy decide` counts against max_open_jobs"
        );
        let err = s.close_job(&linux, t.id, Closer::Sender).err().map(|e| e.code);
        assert_eq!(err, Some(Code::BadTransition), "not overdue yet");
        assert_eq!(
            s.create_job(&linux, task("windows")).err().map(|e| e.code),
            Some(Code::RateLimited)
        );

        clock.advance(86_400);
        s.sweep(clock.now()).expect("sweep");
        let err = s.close_job(&windows, t.id, Closer::Sender).err().map(|e| e.code);
        assert_eq!(err, Some(Code::NotYours), "the recipient cannot close");
        let err = s.close_job(&mac, t.id, Closer::Sender).err().map(|e| e.code);
        assert_eq!(err, Some(Code::NotYours), "nor a stranger");

        let (job, closed) = s.close_job(&linux, t.id, Closer::Sender).expect("close");
        assert!(closed);
        assert_eq!(job.state, State::Failed);
        assert_eq!(job.reason.as_deref(), Some(ABANDONED));
        assert_eq!(job.receipts.dead_at, Some(T0 + 86_400));
        let (again, closed) = s.close_job(&linux, t.id, Closer::Sender).expect("repeat");
        assert!(!closed, "a repeat changes nothing");
        assert_eq!(again.updated_seq, job.updated_seq);
        assert_eq!(accepted(&s), 0, "a closed task no longer counts as open for the worker");
        s.create_job(&linux, task("windows"))
            .expect("nor for open_tasks_per_pair");
        assert!(s.overdue(&linux, true, 50).expect("overdue").is_empty());
        let err = s
            .move_job(&windows, t.id, Move::Finish(Outcome::Done), None)
            .err()
            .map(|e| e.code);
        assert_eq!(err, Some(Code::BadTransition), "a late result is refused");

        let n = s
            .create_job(&linux, delivery(Kind::Notice, "windows", "x"))
            .expect("notice");
        clock.advance(900);
        s.sweep(clock.now()).expect("sweep");
        let (job, closed) = s
            .close_job(&mac, n.id, Closer::Override)
            .expect("admin or main close any job");
        assert!(closed);
        assert_eq!(
            (job.state, job.receipts.dead_at.is_some()),
            (State::Sent, true),
            "a notice keeps its state"
        );
    }

    #[test]
    fn purge_keeps_unread_deliveries_until_read_or_closed() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        let unread = s
            .create_job(&linux, delivery(Kind::Message, "windows", "unread"))
            .expect("unread");
        let closed = s
            .create_job(&linux, delivery(Kind::Report, "windows", "closed"))
            .expect("closed");
        clock.advance(900);
        s.sweep(clock.now()).expect("sweep");
        s.close_job(&linux, closed.id, Closer::Sender).expect("close");
        let age = |s: &Store| {
            s.db()
                .execute(
                    "UPDATE jobs SET updated_at = updated_at - ?1",
                    [super::super::limits::CLOSED_JOB_TTL_SECS + 1],
                )
                .expect("age jobs");
        };
        age(&s);
        let purged = s.purge(clock::now()).expect("purge").jobs;
        assert_eq!(purged, vec![closed.id], "a closed job goes, an unread one stays");

        let read = s.inbox(&windows, Seq::new(0), None, 50).expect("inbox");
        assert_eq!(read.jobs[0].id, unread.id);
        age(&s);
        assert_eq!(
            s.purge(clock::now()).expect("purge").jobs,
            vec![unread.id],
            "once read it goes"
        );
    }

    #[test]
    fn peek_changes_nothing() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        let t = s.create_job(&linux, task("windows")).expect("task");
        let m = s
            .create_job(&linux, delivery(Kind::Message, "windows", "hi"))
            .expect("message");
        for id in [t.id, m.id] {
            let peeked = s.get_job_with(&windows, id, Delivery::Peek).expect("peek");
            assert_eq!((peeked.state, peeked.receipts.read_at), (State::Sent, None));
            assert_eq!(peeked.body, if id == t.id { "Run it." } else { "hi" }, "the whole body");
        }
        let after = s.get_job_with(&windows, t.id, Delivery::Peek).expect("peek");
        assert_eq!(after.updated_seq, t.updated_seq);
        let err = s
            .get_job_with(&agent("mac"), t.id, Delivery::Peek)
            .err()
            .map(|e| e.code);
        assert_eq!(err, Some(Code::NotYours), "a peek is for the parties only");
        let read = s.get_job(&windows, t.id).expect("read");
        assert_eq!((read.state, read.receipts.read_at), (State::Received, Some(T0)));
    }

    #[test]
    fn old_databases_gain_the_receipt_columns_and_are_grandfathered() {
        let dir = TempDir::new();
        fs::create_dir_all(&dir.0).expect("dir");
        let conn = Connection::open(dir.0.join("racking.db")).expect("db");
        conn.execute_batch(
            "CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, from_agent TEXT NOT NULL, \
             to_agent TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, \
             tags TEXT NOT NULL, origin TEXT, reply_to INTEGER, outcome TEXT, reason TEXT, state TEXT NOT NULL, \
             created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, seq INTEGER NOT NULL, \
             updated_seq INTEGER NOT NULL, priority TEXT NOT NULL DEFAULT 'normal', \
             expects_reply INTEGER NOT NULL DEFAULT 0, model TEXT, from_role TEXT, \
             hops INTEGER NOT NULL DEFAULT 0, parent INTEGER, profile TEXT, group_id INTEGER, limits TEXT) STRICT;
             CREATE TABLE counters (name TEXT PRIMARY KEY, value INTEGER NOT NULL) STRICT;
             INSERT INTO counters VALUES ('updated', 2), ('inbox:windows', 2);
             INSERT INTO jobs VALUES (1, 'linux', 'windows', 'task', 't', 'b', '[]', NULL, NULL, NULL, NULL, \
             'sent', 1000, 1000, 1, 1, 'normal', 1, NULL, 'worker', 0, NULL, NULL, NULL, NULL);
             INSERT INTO jobs VALUES (2, 'linux', 'windows', 'notice', 'n', 'n', '[]', NULL, NULL, NULL, NULL, \
             'sent', 1000, 1000, 2, 2, 'normal', 0, NULL, 'worker', 0, NULL, NULL, NULL, NULL);",
        )
        .expect("schema before receipts");
        drop(conn);
        let clock = Clock::manual(T0);
        let s = Store::open(&dir.0)
            .expect("open")
            .with_receipts(clock.clone(), Timers::default());
        let id = s.server_id().to_owned();
        assert_eq!(id.len(), 32);
        let (linux, windows) = (agent("linux"), agent("windows"));
        let old = s.get_job_with(&linux, JobId::new(1), Delivery::Peek).expect("old job");
        let json = old.to_json(View::Full);
        assert_eq!(json["due_secs"], Value::Null);
        for key in [
            "delivered_at",
            "read_at",
            "overdue_at",
            "overdue_stage",
            "dead_at",
            "handoff_attempts",
        ] {
            assert_eq!(json["delivery"][key], Value::Null, "{key}");
        }
        let fresh = s.create_job(&linux, task("windows")).expect("new job");
        clock.advance(10 * 86_400);
        assert_eq!(
            s.sweep(clock.now()).expect("sweep"),
            1,
            "only the job stored with receipts"
        );
        assert_eq!(stage_of(&s, &linux, fresh.id), Some(Stage::Read));
        assert!(
            s.overdue(&linux, false, 50)
                .expect("overdue")
                .iter()
                .all(|e| e.id == fresh.id)
        );
        let err = s.close_job(&linux, JobId::new(1), Closer::Sender).err().map(|e| e.code);
        assert_eq!(
            err,
            Some(Code::BadTransition),
            "an old job is never overdue, so never closed"
        );

        let inbox = s.inbox(&windows, Seq::new(0), None, 50).expect("old rows still flow");
        assert_eq!(
            inbox.jobs.iter().map(|j| j.id.get()).collect::<Vec<_>>(),
            [1, 2, fresh.id.get()]
        );
        assert_eq!(inbox.jobs[1].state, State::Received);
        let accepted = s.get_job(&windows, JobId::new(1)).expect("read");
        assert_eq!(accepted.state, State::Received);
        s.move_job(&windows, JobId::new(1), Move::Accept, None)
            .expect("accept old");
        drop(s);
        let again = Store::open(&dir.0).expect("reopen");
        assert_eq!(again.server_id(), id, "the server id survives a restart");
        let other = TempDir::new();
        assert_ne!(
            Store::open(&other.0).expect("other").server_id(),
            id,
            "a new database gets a new id"
        );
    }

    /// A reader written before receipts: no `delivery` field and no `deny_unknown_fields`, like
    /// `crew`'s `Job` and the MCP server of earlier releases.
    #[derive(Deserialize)]
    struct OldReader {
        id: String,
        state: String,
        #[serde(default)]
        reason: Option<String>,
    }

    #[test]
    fn every_view_carries_delivery_and_old_readers_ignore_it() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let linux = agent("linux");
        let t = s.create_job(&linux, task("windows")).expect("task");
        for view in [View::Full, View::Summary, View::Preview] {
            let json = t.to_json(view);
            assert!(json["delivery"].is_object(), "always present");
            let old: OldReader = serde_json::from_value(json).expect("an old reader parses it");
            assert_eq!(
                (old.id.as_str(), old.state.as_str(), old.reason),
                (t.id.to_string().as_str(), "sent", None)
            );
        }
        let listing = s.outbox(&linux, Seq::new(0), 50).expect("outbox").to_json();
        assert!(listing["jobs"][0]["delivery"].is_object());
    }

    const DAY: i64 = 86_400;

    fn seen(s: &Store, who: &AgentName, at: i64) {
        let flush = crate::presence::Flush {
            at,
            rack_version: None,
            os: None,
        };
        s.save_seen(who, &flush).expect("seen");
    }

    fn is_closed(s: &Store, me: &AgentName, id: JobId) -> (State, Option<i64>) {
        let job = s.get_job_with(me, id, Delivery::Peek).expect("job");
        (job.state, job.receipts.dead_at)
    }

    #[test]
    fn a_worker_without_a_daemon_for_14_days_is_retired() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        s.save_daemon_seen(&windows, T0).expect("daemon");
        let t = s.create_job(&linux, task("windows")).expect("task");
        let n = s
            .create_job(&linux, delivery(Kind::Notice, "windows", "heads up"))
            .expect("notice");
        let other = s.create_job(&windows, task("linux")).expect("other");
        seen(&s, &linux, T0 + 14 * DAY);

        clock.advance(14 * DAY - 1);
        assert!(
            s.retire(clock.now(), None).expect("retire").is_empty(),
            "not at 13 days 23:59:59"
        );
        assert_eq!(is_closed(&s, &linux, t.id), (State::Sent, None));

        clock.advance(1);
        let retired = s.retire(clock.now(), None).expect("retire");
        assert_eq!(retired, [("windows".to_owned(), 2)]);
        let now = clock.now();
        let closed = s.get_job_with(&linux, t.id, Delivery::Peek).expect("task");
        assert_eq!((closed.state, closed.receipts.dead_at), (State::Failed, Some(now)));
        assert_eq!(closed.reason.as_deref(), Some(ABANDONED));
        assert_eq!(
            is_closed(&s, &linux, n.id),
            (State::Sent, Some(now)),
            "a notice keeps its state"
        );
        assert_eq!(
            is_closed(&s, &linux, other.id).1,
            None,
            "jobs to other agents stay open"
        );
        assert!(s.retire_detail().contains("retired: no daemon for 14 days"));

        let seq = closed.updated_seq;
        clock.advance(DAY);
        assert!(s.retire(clock.now(), None).expect("again").is_empty(), "idempotent");
        let again = s.get_job_with(&linux, t.id, Delivery::Peek).expect("task");
        assert_eq!((again.updated_seq, again.receipts.dead_at), (seq, Some(now)));
        let (_, closed_now) = s.close_job(&linux, t.id, Closer::Sender).expect("close");
        assert!(!closed_now, "close_job sees it closed");
    }

    #[test]
    fn a_daemon_seen_again_resets_the_clock() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        s.save_daemon_seen(&windows, T0).expect("daemon");
        let t = s.create_job(&linux, task("windows")).expect("task");
        clock.advance(13 * DAY);
        s.save_daemon_seen(&windows, clock.now()).expect("daemon again");
        clock.advance(13 * DAY);
        assert!(s.retire(clock.now(), None).expect("retire").is_empty());
        assert_eq!(is_closed(&s, &linux, t.id).1, None);
        clock.advance(DAY);
        assert_eq!(s.retire(clock.now(), None).expect("retire").len(), 1);
        assert_eq!(is_closed(&s, &linux, t.id).0, State::Failed);
    }

    #[test]
    fn zero_disables_retirement() {
        let clock = Clock::manual(T0);
        let dir = TempDir::new();
        let timers: Timers = Deadlines {
            retire_secs: 0,
            ..Deadlines::default()
        }
        .into();
        let s = Store::open(&dir.0).expect("open").with_receipts(clock.clone(), timers);
        let (linux, windows) = (agent("linux"), agent("windows"));
        s.save_daemon_seen(&windows, T0).expect("daemon");
        let t = s.create_job(&linux, task("windows")).expect("task");
        clock.advance(400 * DAY);
        assert!(s.retire(clock.now(), None).expect("retire").is_empty());
        s.retire_if_due(None);
        assert_eq!(is_closed(&s, &linux, t.id), (State::Sent, None));
    }

    #[test]
    fn the_main_agent_and_agents_without_open_jobs_are_not_retired() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows, boss) = (agent("linux"), agent("windows"), agent("boss"));
        s.save_daemon_seen(&boss, T0).expect("daemon");
        s.save_daemon_seen(&windows, T0).expect("daemon");
        let to_boss = s.create_job(&linux, task("boss")).expect("task");
        let done = s.create_job(&linux, task("windows")).expect("task");
        s.get_job(&windows, done.id).expect("read");
        s.move_job(&windows, done.id, Move::Accept, None).expect("accept");
        s.move_job(&windows, done.id, Move::Finish(Outcome::Done), None)
            .expect("finish");
        clock.advance(100 * DAY);
        assert!(s.retire(clock.now(), Some(&boss)).expect("retire").is_empty());
        assert_eq!(is_closed(&s, &linux, to_boss.id), (State::Sent, None));
        assert_eq!(
            is_closed(&s, &linux, done.id),
            (State::Done, None),
            "a finished job is left as it is"
        );
    }

    #[test]
    fn an_agent_that_never_ran_a_daemon_counts_from_its_last_activity() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows, mac) = (agent("linux"), agent("windows"), agent("mac"));
        seen(&s, &windows, T0 + 10 * DAY);
        let w = s.create_job(&linux, task("windows")).expect("task");
        let m = s.create_job(&linux, task("mac")).expect("task");
        // mac was never seen: it counts from its oldest open job.
        clock.advance(14 * DAY);
        assert_eq!(s.retire(clock.now(), None).expect("retire"), [("mac".to_owned(), 1)]);
        assert_eq!(is_closed(&s, &linux, w.id).1, None, "windows was active 4 days ago");
        assert_eq!(is_closed(&s, &linux, m.id).0, State::Failed);
        clock.advance(10 * DAY);
        assert_eq!(
            s.retire(clock.now(), None).expect("retire"),
            [("windows".to_owned(), 1)]
        );
        let _ = mac;
    }

    #[test]
    fn a_retired_agents_unread_delivery_jobs_can_be_purged() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        s.save_daemon_seen(&windows, T0).expect("daemon");
        let n = s
            .create_job(&linux, delivery(Kind::Notice, "windows", "unread"))
            .expect("notice");
        s.db().execute("UPDATE jobs SET updated_at = 0", []).expect("age");
        assert!(s.purge(clock::now()).expect("purge").jobs.is_empty(), "unread is kept");
        clock.advance(14 * DAY);
        s.retire(clock.now(), None).expect("retire");
        s.db().execute("UPDATE jobs SET updated_at = 0", []).expect("age");
        assert_eq!(s.purge(clock::now()).expect("purge").jobs, [n.id]);
    }

    #[test]
    fn retire_if_due_audits_and_waits_for_the_sweep_interval() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        s.save_daemon_seen(&windows, T0).expect("daemon");
        let t = s.create_job(&linux, task("windows")).expect("task");
        clock.advance(14 * DAY);
        s.retire_if_due(None);
        assert_eq!(is_closed(&s, &linux, t.id).0, State::Failed);
        let audit = s.audit_page(None, 10).expect("audit").to_string();
        assert!(
            audit.contains("retire_agent") && audit.contains("retired: no daemon for 14 days"),
            "{audit}"
        );
    }

    #[test]
    fn a_handoff_attempt_cannot_jump_far_past_the_stored_one() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        let id = s.server_id().to_owned();
        let t = s.create_job(&linux, task("windows")).expect("task");
        s.confirm_delivered(&windows, t.id, &id).expect("delivered");
        let err = s
            .record_handoff(
                &windows,
                t.id,
                &handoff(Via::Session, MAX_ATTEMPT_JUMP + 1, false, None),
            )
            .err()
            .expect("a first report far ahead");
        assert_eq!(err.code, Code::BadRequest);
        assert!(
            err.hint.contains(&format!("at most {MAX_ATTEMPT_JUMP}")),
            "{}",
            err.hint
        );
        let job = s.get_job_with(&linux, t.id, Delivery::Peek).expect("job");
        assert_eq!(job.receipts.handoff_attempts, None, "nothing stored");
        s.record_handoff(&windows, t.id, &handoff(Via::Session, 5, false, Some("busy")))
            .expect("a few lost reports are fine");
        let top = 5 + MAX_ATTEMPT_JUMP;
        let code = |attempt| {
            s.record_handoff(&windows, t.id, &handoff(Via::Session, attempt, true, None))
                .err()
                .map(|e| e.code)
        };
        assert_eq!(
            code(top + 1),
            Some(Code::BadRequest),
            "the cap follows the stored count"
        );
        assert_eq!(code(top), None, "up to the cap");
        let job = s.get_job_with(&linux, t.id, Delivery::Peek).expect("job");
        assert_eq!(job.receipts.handoff_attempts, Some(top));
        assert_eq!(code(top + 1), None, "later receipts still move forward");
    }

    #[test]
    fn a_message_that_expects_a_reply_goes_overdue_once_read_and_unanswered() {
        let clock = Clock::manual(T0);
        let (_dir, s) = store_at(&clock);
        let (linux, windows) = (agent("linux"), agent("windows"));
        let ask = |kind| NewJob {
            expects_reply: true,
            ..delivery(kind, "windows", "question")
        };
        let m = s.create_job(&linux, ask(Kind::Message)).expect("message");
        let r = s.create_job(&linux, ask(Kind::Report)).expect("report");
        let answered = s.create_job(&linux, ask(Kind::Message)).expect("message");
        let plain = s
            .create_job(&linux, delivery(Kind::Message, "windows", "fyi"))
            .expect("no reply wanted");
        clock.advance(10);
        s.inbox(&windows, Seq::new(0), None, 50).expect("read all");
        let reply = NewJob {
            reply_to: Some(answered.id),
            ..delivery(Kind::Message, "linux", "answer")
        };
        s.create_job(&windows, reply).expect("answer one");
        s.inbox(&linux, Seq::new(0), None, 50).expect("the answer is read");

        clock.advance(86_400 - 11);
        assert_eq!(s.sweep(clock.now()).expect("sweep"), 0, "not yet");
        clock.advance(1);
        assert_eq!(
            s.sweep(clock.now()).expect("sweep"),
            2,
            "read and unanswered, at result_secs"
        );
        assert_eq!(stage_of(&s, &linux, m.id), Some(Stage::Result));
        assert_eq!(stage_of(&s, &linux, r.id), Some(Stage::Result));
        assert_eq!(stage_of(&s, &linux, answered.id), None, "answered");
        assert_eq!(stage_of(&s, &linux, plain.id), None, "no reply asked");
        clock.advance(30 * 86_400);
        assert_eq!(s.sweep(clock.now()).expect("sweep"), 0, "marked once");
        let listed = s.overdue(&linux, false, 50).expect("overdue");
        assert_eq!(listed.len(), 2);
        let (job, closed) = s.close_job(&linux, m.id, Closer::Sender).expect("close");
        assert!(closed);
        assert_eq!(job.state, State::Received, "a message keeps its state");
    }
}
