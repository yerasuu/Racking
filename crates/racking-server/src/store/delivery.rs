//! Receipts and deadlines: the `delivery` object of a job, orthogonal to its `state` so that
//! clients which treat an unknown state as closed keep working. Deadlines are measured on the
//! store's `Clock` from `tracked_at`, the clock's time when the job was stored; a job stored
//! before receipts has no `tracked_at` and never goes overdue.

use std::str::FromStr;
use std::sync::atomic::Ordering;

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

use super::{Job, Kind, State, Store, View, bump_counter, load_job, not_yours, set_state};
use crate::accounts::os_random;
use crate::clock;
use crate::config::Deadlines;
use crate::error::{ApiError, ApiResult, Code};
use crate::types::{AgentName, JobId, hex};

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
];

/// The sweep runs at most this often, from request handling, so no extra thread lives.
pub const SWEEP_SECS: i64 = 15;

/// States a job can still go overdue in; every other state is terminal.
const OPEN_STATES: &str = "('sent', 'received', 'accepted')";

/// The step a job waits for. `Deliver` and `Handoff` belong to the delivery daemon of phase 2
/// and apply only to a recipient that has had a `delivered_at`, which nothing sets yet.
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
    /// server times (a delivered notice, a message that expects a reply).
    fn pending(&self, deadlines: Timers, daemon: bool) -> Option<(Stage, i64)> {
        if self.read_at.is_none() {
            // A recipient that reads its inbox itself needs no daemon receipts, so reading ends them.
            return Some(match (daemon, self.delivered_at, self.handoff_at) {
                (true, None, _) => (Stage::Deliver, deadlines.deliver),
                (true, Some(_), None) => (Stage::Handoff, deadlines.handoff),
                _ => (Stage::Read, deadlines.read),
            });
        }
        (self.kind == Kind::Task && matches!(self.state, State::Received | State::Accepted))
            .then(|| (Stage::Result, self.due_secs.unwrap_or(deadlines.result)))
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
                tracing::info!(target: "racking::store", jobs = marked, "marked jobs overdue");
                self.changes.bump();
            }
            Err(e) => tracing::warn!(target: "racking::store", error = %e.message, "overdue sweep failed"),
        }
    }

    /// Sets `overdue_at` and `overdue_stage` on each job past the deadline of the step it waits
    /// for, once per step, and bumps its `updated_seq` so the sender's outbox wait wakes.
    /// Returns how many it marked.
    pub(super) fn sweep(&self, now: i64) -> ApiResult<usize> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let daemon_agents: Vec<String> = {
            let mut stmt = tx.prepare_cached("SELECT DISTINCT to_agent FROM jobs WHERE delivered_at IS NOT NULL")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        let due: Vec<(i64, Stage)> = {
            let mut stmt = tx.prepare_cached(&format!(
                "SELECT id, kind, state, to_agent, tracked_at, due_secs, delivered_at, handoff_at, read_at, \
                 overdue_stage FROM jobs WHERE tracked_at IS NOT NULL AND tracked_at <= ?1 AND dead_at IS NULL \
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
            "what `rack policy decide` counts against max_open_jobs"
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
    /// `rack`'s `Job` and the MCP server of earlier releases.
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
}
