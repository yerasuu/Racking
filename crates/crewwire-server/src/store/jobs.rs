//! Creating, moving and cancelling jobs, and their attachments.

use super::*;

impl Store {
    pub fn create_job(&self, me: &AgentName, new: NewJob) -> ApiResult<Job> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let now = clock::now();
        let times = Times {
            wall: now,
            tracked: self.clock.now(),
        };
        let mut chained = parent_hops(&tx, me, new.parent)?;
        if let Some(reply_id) = new.reply_to {
            let original = load_job(&tx, reply_id, View::Summary)?;
            // A task starts new work; a comment or result answers within its chain's depth. Two workers
            // talking back and forth would otherwise never get deeper, so their exchanges count too.
            let step = u8::from(new.kind == Kind::Task || worker_exchange(&new, &original));
            chained = chained.max(Some(original.hops.saturating_add(step)));
            if !original.is_party(me) {
                return Err(not_yours(&original));
            }
            let other = if original.from == me.as_str() {
                &original.to
            } else {
                &original.from
            };
            if new.to.as_str() != other {
                return Err(ApiError::bad_request(format!(
                    "to: a reply to {reply_id} goes to {other}, not {}",
                    new.to
                )));
            }
            match (original.kind, new.kind) {
                (Kind::Notice, _) => {
                    return Err(ApiError::new(
                        Code::BadTransition,
                        format!("job {reply_id} is a notice, which takes no reply"),
                        "Send a message instead: kind \"message\" without reply_to.",
                    ));
                }
                (Kind::Message | Kind::Report, Kind::Comment | Kind::Result) => {
                    return Err(ApiError::new(
                        Code::BadTransition,
                        format!(
                            "job {reply_id} is a {}, which takes no comment or result",
                            original.kind.as_str()
                        ),
                        format!(
                            "It needs no reply protocol; answer with a message: kind \"message\", reply_to {reply_id}."
                        ),
                    ));
                }
                _ => {}
            }
            if original.to == me.as_str() {
                // Answering a job is reading it, whichever path the recipient read it by.
                delivery::mark_read(&tx, original.id, times.tracked)?;
            }
            if original.kind.is_delivery()
                && original.expects_reply
                && original.to == me.as_str()
                && matches!(original.state, State::Sent | State::Received)
            {
                set_state(&tx, original.id, State::Answered, None, now)?;
            }
            if new.kind == Kind::Result {
                if original.to != me.as_str() {
                    return Err(ApiError::new(
                        Code::NotYours,
                        format!("only {} can report the result of {reply_id}", original.to),
                        "Send a comment instead: kind \"comment\".",
                    ));
                }
                let outcome = new.outcome.unwrap_or(Outcome::Done);
                apply_move(&tx, &original, Move::Finish(outcome), None, now)?;
            }
        }
        let hops = checked_depth(self.fresh_depth(&tx, me, &new, chained.unwrap_or(new.hops))?)?;
        // A result finishes a task the sender was given, so the cap never keeps a worker from reporting.
        if new.kind != Kind::Result {
            self.check_open_jobs(&tx, me, 1)?;
        }
        if new.kind == Kind::Task {
            let open: u32 = tx.query_row(
                "SELECT count(*) FROM jobs WHERE from_agent = ?1 AND to_agent = ?2 AND kind = 'task' \
                 AND state IN ('sent', 'received', 'accepted')",
                params![me.as_str(), new.to.as_str()],
                |row| row.get(0),
            )?;
            if open >= self.open_task_limit {
                return Err(ApiError::new(
                    Code::RateLimited,
                    format!("{} tasks from {me} to {} are still open", open, new.to),
                    format!(
                        "At most {} open tasks per sender and recipient: wait until some are done, failed or \
                         rejected, or cancel ones still sent.",
                        self.open_task_limit
                    ),
                )
                .with_retry_after(60));
            }
        }
        let id = insert_job(&tx, me, &new.to, &new, hops, None, times)?;
        let job = load_job(&tx, id, View::Full)?;
        tx.commit()?;
        drop(conn);
        self.changes.bump();
        Ok(job)
    }

    /// One job of `new` for each of `recipients`, all in one transaction and one group, so a
    /// broadcast is stored whole or not at all. `new.to` is not used. The caller has checked that
    /// `new` is a kind with no reply protocol (no `reply_to`, no task), so no other job changes.
    pub fn create_group(&self, me: &AgentName, recipients: &[AgentName], new: &NewJob) -> ApiResult<Vec<Job>> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let times = Times {
            wall: clock::now(),
            tracked: self.clock.now(),
        };
        let declared = parent_hops(&tx, me, new.parent)?.unwrap_or(new.hops);
        let hops = checked_depth(self.fresh_depth(&tx, me, new, declared)?)?;
        self.check_open_jobs(&tx, me, recipients.len())?;
        let group = bump_counter(&tx, "group")?;
        let mut jobs = Vec::with_capacity(recipients.len());
        for to in recipients {
            let id = insert_job(&tx, me, to, new, hops, Some(group), times)?;
            jobs.push(load_job(&tx, id, View::Summary)?);
        }
        tx.commit()?;
        drop(conn);
        self.changes.bump();
        Ok(jobs)
    }

    /// The depth of a job that is not a reply: what it declares (or its parent gives), but never
    /// less than one below the task its worker sender is working on, so a worker cannot restart the
    /// count by leaving out `parent`. A reply already takes its depth from the job it answers, and
    /// the main agent's jobs keep the declared depth, since the owner is who drives it.
    fn fresh_depth(&self, tx: &Transaction<'_>, me: &AgentName, new: &NewJob, declared: u8) -> ApiResult<u8> {
        if new.reply_to.is_some() || new.from_role != Role::Worker {
            return Ok(declared);
        }
        let working: Option<u8> = tx
            .query_row(
                "SELECT hops FROM jobs WHERE to_agent = ?1 AND kind = 'task' AND state = 'accepted' \
                 AND dead_at IS NULL ORDER BY updated_seq DESC, id DESC LIMIT 1",
                [me.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(working.map_or(declared, |h| declared.max(h.saturating_add(1))))
    }

    /// `[limits] open_jobs_per_sender`: refuses `adding` more jobs while the sender's open ones (see
    /// `OPEN_JOBS`) would pass the limit. 0 turns it off.
    fn check_open_jobs(&self, tx: &Transaction<'_>, me: &AgentName, adding: usize) -> ApiResult<()> {
        if self.open_job_limit == 0 {
            return Ok(());
        }
        let open: u32 = tx.query_row(OPEN_JOBS, [me.as_str()], |row| row.get(0))?;
        let adding = u32::try_from(adding).unwrap_or(u32::MAX);
        if open.saturating_add(adding) <= self.open_job_limit {
            return Ok(());
        }
        Err(ApiError::new(
            Code::RateLimited,
            format!("{open} jobs from {me} are still open"),
            format!(
                "At most {} open jobs per sender, of every kind: wait until recipients read, answer or finish \
                 them, or cancel ones still sent.",
                self.open_job_limit
            ),
        )
        .with_retry_after(60))
    }

    /// Reading a job as its recipient marks it `received`, as the protocol's
    /// "implicit on first full read" asks; for a message, notice or report that is delivery.
    #[cfg(test)]
    pub fn get_job(&self, me: &AgentName, id: JobId) -> ApiResult<Job> {
        self.get_job_with(me, id, Delivery::Deliver)
    }

    /// `get_job`, or with `Delivery::Peek` the job as it is: no `received`, no `read_at`.
    pub fn get_job_with(&self, me: &AgentName, id: JobId, delivery: Delivery) -> ApiResult<Job> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let job = load_job(&tx, id, View::Full)?;
        if !job.is_party(me) {
            return Err(not_yours(&job));
        }
        if job.to != me.as_str() || delivery == Delivery::Peek {
            return Ok(job);
        }
        if job.state != State::Sent {
            if job.receipts.read_at.is_some() {
                return Ok(job);
            }
            delivery::mark_read(&tx, id, self.clock.now())?;
            let job = load_job(&tx, id, View::Full)?;
            tx.commit()?;
            return Ok(job);
        }
        apply_move(&tx, &job, Move::Receive, None, clock::now())?;
        delivery::mark_read(&tx, id, self.clock.now())?;
        let job = load_job(&tx, id, View::Full)?;
        tx.commit()?;
        drop(conn);
        self.changes.bump();
        Ok(job)
    }

    /// Applies a recipient move. `reason` is stored for `Move::Reject`.
    pub fn move_job(&self, me: &AgentName, id: JobId, mv: Move, reason: Option<&str>) -> ApiResult<Job> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let job = load_job(&tx, id, View::Full)?;
        if !job.is_party(me) {
            return Err(not_yours(&job));
        }
        if job.to != me.as_str() {
            return Err(ApiError::new(
                Code::NotYours,
                format!("only the recipient {} can {} {id}", job.to, mv.verb()),
                format!("As the sender you can cancel while it is sent: POST /jobs/{id}/cancel."),
            ));
        }
        if job.kind.is_delivery() {
            let hint = match job.kind {
                Kind::Notice => "A notice needs nothing back; reading your inbox already received it.".to_owned(),
                _ => format!(
                    "A {} needs no reply protocol; answer with a message (kind \"message\", reply_to {id}) if you want.",
                    job.kind.as_str()
                ),
            };
            return Err(ApiError::new(
                Code::BadTransition,
                format!("job {id} is a {}, it cannot {}", job.kind.as_str(), mv.verb()),
                hint,
            ));
        }
        let changed = apply_move(&tx, &job, mv, reason, clock::now())?;
        delivery::mark_read(&tx, id, self.clock.now())?;
        let job = load_job(&tx, id, View::Full)?;
        tx.commit()?;
        drop(conn);
        if changed {
            self.changes.bump();
        }
        Ok(job)
    }

    /// Deletes a job the caller sent while it is still `sent`.
    pub fn cancel_job(&self, me: &AgentName, id: JobId) -> ApiResult<()> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let job = load_job(&tx, id, View::Summary)?;
        if !job.is_party(me) {
            return Err(not_yours(&job));
        }
        if job.from != me.as_str() {
            return Err(ApiError::new(
                Code::NotYours,
                format!("only the sender {} can cancel {id}", job.from),
                format!("As the recipient, reject it: POST /jobs/{id}/reject with a reason."),
            ));
        }
        if job.state != State::Sent {
            return Err(ApiError::new(
                Code::BadTransition,
                format!("job {id} is {}, cannot cancel", job.state.as_str()),
                "Only a job still `sent` can be cancelled; send a comment to the recipient instead.",
            ));
        }
        let uploads = Self::upload_ids_of_job(&tx, id)?;
        tx.execute("DELETE FROM jobs WHERE id = ?1", [id.get()])?;
        tx.commit()?;
        drop(conn);
        self.remove_job_files(id);
        for upload in uploads {
            self.remove_part(upload);
        }
        self.changes.bump();
        Ok(())
    }

    pub(super) fn job_dir(&self, id: JobId) -> PathBuf {
        self.files.join(id.to_string())
    }

    pub(super) fn remove_job_files(&self, id: JobId) {
        let dir = self.job_dir(id);
        if let Err(e) = fs::remove_dir_all(&dir)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(target: "crewwire::store", job = %id, error = %e, "could not remove attachment files");
        }
    }

    /// Streams an upload to a temporary file, checks size and `claimed` hash,
    /// then moves it into place if the job is still `sent`.
    pub fn put_attachment(
        &self,
        me: &AgentName,
        id: JobId,
        name: &AttachmentName,
        body: &mut dyn Read,
        claimed: &Sha256Hex,
        content_type: Option<&str>,
    ) -> ApiResult<Attachment> {
        let budget = {
            let conn = self.db();
            let job = load_job(&conn, id, View::Summary)?;
            check_upload(&conn, &self.rules, &job, me, name, limits::FILE_BYTES)?
        };
        let tmp_path = self.tmp.join(format!(
            "{}-{}.part",
            std::process::id(),
            self.tmp_counter.fetch_add(1, Ordering::Relaxed)
        ));
        let result = receive_file(&tmp_path, body, budget.max_bytes, || budget.error(), claimed).and_then(|size| {
            let mut conn = self.db();
            let tx = conn.transaction()?;
            let job = load_job(&tx, id, View::Summary)?;
            let budget = check_upload(&tx, &self.rules, &job, me, name, limits::FILE_BYTES)?;
            if size > budget.max_bytes {
                return Err(budget.error());
            }
            let dir = self.job_dir(id);
            fs::create_dir_all(&dir).map_err(|e| ApiError::internal("create the attachment directory", &e))?;
            fs::rename(&tmp_path, dir.join(name.as_str()))
                .map_err(|e| ApiError::internal("store the attachment", &e))?;
            let size = i64::try_from(size).map_err(|e| ApiError::internal("record the attachment size", &e))?;
            tx.execute(
                "INSERT INTO attachments (job, name, size, sha256, content_type) VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (job, name) DO UPDATE SET size = ?3, sha256 = ?4, content_type = ?5",
                params![id.get(), name.as_str(), size, claimed.as_str(), content_type],
            )?;
            tx.commit()?;
            Ok(Attachment {
                name: name.as_str().to_owned(),
                size,
                sha256: claimed.as_str().to_owned(),
            })
        });
        if result.is_err()
            && let Err(e) = fs::remove_file(&tmp_path)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(target: "crewwire::store", path = %tmp_path.display(), error = %e, "could not remove temp file");
        }
        result
    }

    /// Opens an attachment while holding the lock, so a concurrent cancel cannot
    /// delete it between the check and the open.
    pub fn get_attachment(&self, me: &AgentName, id: JobId, name: &AttachmentName) -> ApiResult<Download> {
        let conn = self.db();
        let job = load_job(&conn, id, View::Summary)?;
        if !job.is_party(me) {
            return Err(not_yours(&job));
        }
        let Some(att) = job.attachments.into_iter().find(|a| a.name == name.as_str()) else {
            return Err(ApiError::new(
                Code::NotFound,
                format!("job {id} has no attachment {}", name.as_str()),
                format!("GET /jobs/{id} lists its attachments."),
            ));
        };
        let file = File::open(self.job_dir(id).join(name.as_str()))
            .map_err(|e| ApiError::internal("open the attachment", &e))?;
        Ok(Download {
            file,
            sha256: att.sha256,
        })
    }
}

pub(super) fn not_found(id: JobId) -> ApiError {
    ApiError::new(
        Code::NotFound,
        format!("job {id} not found"),
        "List your jobs with GET /inbox or GET /outbox; cancelled jobs are deleted.",
    )
}

pub(super) fn not_yours(job: &Job) -> ApiError {
    ApiError::new(
        Code::NotYours,
        format!("job {} is between {} and {}", job.id, job.from, job.to),
        "Only the sender and the recipient can see or change a job.",
    )
}

/// Moves `job` and bumps its `updated_seq`. Returns whether the state changed.
pub(super) fn apply_move(tx: &Transaction<'_>, job: &Job, mv: Move, reason: Option<&str>, now: i64) -> ApiResult<bool> {
    match step(job.state, mv) {
        Step::Repeat => Ok(false),
        Step::Refused => {
            let id = job.id;
            let hint = match (mv, job.state) {
                (Move::Accept, State::Sent) => format!("Receive it first: POST /jobs/{id}/receive or GET /jobs/{id}."),
                (Move::Finish(_), State::Sent | State::Received) => {
                    format!("Accept {id} first (POST /jobs/{id}/accept), then send the result.")
                }
                _ => format!("Nothing to do. Read it with GET /jobs/{id}."),
            };
            Err(ApiError::new(
                Code::BadTransition,
                format!("job {id} is {}, cannot {}", job.state.as_str(), mv.verb()),
                hint,
            ))
        }
        Step::To(state) => {
            set_state(tx, job.id, state, reason, now)?;
            Ok(true)
        }
    }
}

/// Stores a new state and bumps `updated_seq`, which wakes the sender's outbox
/// wait. Returns the new `updated_seq`.
pub(super) fn set_state(
    tx: &Transaction<'_>,
    id: JobId,
    state: State,
    reason: Option<&str>,
    now: i64,
) -> ApiResult<i64> {
    let updated_seq = bump_counter(tx, "updated")?;
    tx.execute(
        "UPDATE jobs SET state = ?2, updated_at = ?3, updated_seq = ?4, reason = coalesce(?5, reason) WHERE id = ?1",
        params![id.get(), state.as_str(), now, updated_seq, reason],
    )?;
    Ok(updated_seq)
}

/// When a job is stored: `wall` for its timestamps, `tracked` on the store's clock for its deadlines.
#[derive(Clone, Copy)]
pub(super) struct Times {
    wall: i64,
    tracked: i64,
}

/// Stores `new` for `to` with its own inbox `seq` and `updated_seq`, so each copy of a broadcast
/// moves through `to`'s inbox and the sender's outbox like any single job.
pub(super) fn insert_job(
    tx: &Transaction<'_>,
    me: &AgentName,
    to: &AgentName,
    new: &NewJob,
    hops: u8,
    group: Option<i64>,
    times: Times,
) -> ApiResult<JobId> {
    let seq = bump_counter(tx, &format!("inbox:{to}"))?;
    let updated_seq = bump_counter(tx, "updated")?;
    let tags = serde_json::to_string(&new.tags).map_err(|e| ApiError::internal("encode tags", &e))?;
    let origin = new
        .origin
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| ApiError::internal("encode origin", &e))?;
    let outcome = (new.kind == Kind::Result).then(|| new.outcome.unwrap_or(Outcome::Done).state().as_str());
    let limits = new
        .limits
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| ApiError::internal("encode limits", &e))?;
    tx.execute(
            "INSERT INTO jobs (from_agent, to_agent, kind, title, body, tags, origin, reply_to, outcome, state, \
             created_at, updated_at, seq, updated_seq, priority, expects_reply, model, from_role, hops, parent, \
             profile, group_id, limits, tracked_at, due_secs) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'sent', ?10, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, \
             ?20, ?21, ?22, ?23)",
            params![
                me.as_str(),
                to.as_str(),
                new.kind.as_str(),
                new.title,
                new.body,
                tags,
                origin,
                new.reply_to.map(JobId::get),
                outcome,
                times.wall,
                seq,
                updated_seq,
                new.priority.as_str(),
                new.expects_reply,
                new.model,
                new.from_role.as_str(),
                hops,
                new.parent.map(JobId::get),
                new.profile,
                group,
                limits,
                times.tracked,
                new.due_secs
            ],
        )?;
    Ok(JobId::new(tx.last_insert_rowid()))
}

/// The sender's jobs still waiting on their recipient: anything not yet read, a task not finished, and
/// a message or report that expects a reply and has none. Closed jobs (`dead_at`) never count.
const OPEN_JOBS: &str = "SELECT count(*) FROM jobs WHERE from_agent = ?1 AND dead_at IS NULL AND (state = 'sent' \
     OR (state IN ('received', 'accepted') AND (kind = 'task' OR (kind IN ('message', 'report') AND expects_reply = 1))))";

/// Whether a reply is one more turn of two workers talking: a message, report or comment from a
/// worker answering a worker's message, report or comment. The first answer to a task keeps its depth.
fn worker_exchange(new: &NewJob, original: &Job) -> bool {
    new.from_role == Role::Worker
        && original.from_role.as_deref() == Some(Role::Worker.as_str())
        && matches!(new.kind, Kind::Message | Kind::Report | Kind::Comment)
        && matches!(original.kind, Kind::Message | Kind::Report | Kind::Comment)
}

/// The depth a job with `parent` gets: one below it. The sender must be a party of the parent.
pub(super) fn parent_hops(tx: &Transaction<'_>, me: &AgentName, parent: Option<JobId>) -> ApiResult<Option<u8>> {
    let Some(parent_id) = parent else {
        return Ok(None);
    };
    let parent = load_job(tx, parent_id, View::Summary)?;
    if !parent.is_party(me) {
        return Err(not_yours(&parent));
    }
    Ok(Some(parent.hops.saturating_add(1)))
}

pub(super) fn checked_depth(hops: u8) -> ApiResult<u8> {
    if hops > limits::MAX_HOPS {
        return Err(ApiError::new(
            Code::TooDeep,
            format!("this job would be {hops} hops deep, over {}", limits::MAX_HOPS),
            "The chain of tasks is too long: report back to whoever started it (a result, comment or message) \
             instead of sending another task.",
        ));
    }
    Ok(hops)
}
