//! Listing inboxes and outboxes, waiting for changes, and job links.

use super::*;

impl Store {
    /// Lists the caller's inbox. The answer hands over the messages, notices and
    /// reports in it, so those still `sent` become `received` here, where their
    /// sender's outbox sees it.
    pub fn inbox(&self, me: &AgentName, since: Seq, state: Option<State>, limit: u32) -> ApiResult<Listing> {
        self.inbox_with(me, since, state, limit, Delivery::Deliver)
    }

    /// `inbox`, or with `Delivery::Peek` the same listing with nothing handed over.
    pub fn inbox_with(
        &self,
        me: &AgentName,
        since: Seq,
        state: Option<State>,
        limit: u32,
        delivery: Delivery,
    ) -> ApiResult<Listing> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        let mut jobs = {
            let mut stmt = tx.prepare_cached(&format!(
                "SELECT {SUMMARY_COLUMNS} FROM jobs WHERE to_agent = ?1 AND seq > ?2 \
                 AND (?3 IS NULL OR state = ?3) ORDER BY seq LIMIT ?4"
            ))?;
            let rows = stmt.query_map(
                params![me.as_str(), since.get(), state.map(State::as_str), limit],
                job_from_row,
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let now = clock::now();
        let tracked = self.clock.now();
        let mut delivered = false;
        for job in &mut jobs {
            job.attachments = load_attachments(&tx, job.id)?;
            if delivery == Delivery::Deliver && job.kind.is_delivery() && job.state == State::Sent {
                job.updated_seq = set_state(&tx, job.id, State::Received, None, now)?;
                delivery::mark_read(&tx, job.id, tracked)?;
                job.state = State::Received;
                job.updated_at = now;
                if job.receipts.read_at.is_none() {
                    job.receipts.read_at = Some(tracked);
                    if job.receipts.overdue_stage != Some(Stage::Result) {
                        job.receipts.overdue_at = None;
                        job.receipts.overdue_stage = None;
                    }
                }
                delivered = true;
            }
        }
        tx.commit()?;
        drop(conn);
        if delivered {
            self.changes.bump();
        }
        let next = jobs.last().map_or(since.get(), |j| j.seq);
        Ok(Listing { jobs, next })
    }

    pub fn outbox(&self, me: &AgentName, since: Seq, limit: u32) -> ApiResult<Listing> {
        let conn = self.db();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM jobs WHERE from_agent = ?1 AND updated_seq > ?2 \
             ORDER BY updated_seq LIMIT ?3"
        ))?;
        let rows = stmt.query_map(params![me.as_str(), since.get(), limit], job_from_row)?;
        let mut jobs = Vec::new();
        for row in rows {
            let mut job = row?;
            job.attachments = load_attachments(&conn, job.id)?;
            jobs.push(job);
        }
        let next = jobs.last().map_or(since.get(), |j| j.updated_seq);
        Ok(Listing { jobs, next })
    }

    /// Runs `list` until it returns jobs, `deadline` passes or the server shuts
    /// down. The change version is read before each query so a change between
    /// query and sleep is not missed.
    pub fn wait<F>(&self, deadline: Instant, mut list: F) -> ApiResult<Listing>
    where
        F: FnMut(&Self) -> ApiResult<Listing>,
    {
        loop {
            let seen = self.changes.current();
            let listing = list(self)?;
            if !listing.jobs.is_empty() || Instant::now() >= deadline || self.changes.closing() {
                return Ok(listing);
            }
            self.changes.wait_past(seen, deadline);
        }
    }

    /// Records the receiver's local entry for a job it received.
    pub fn put_link(
        &self,
        me: &AgentName,
        id: JobId,
        repo: &str,
        local_id: &str,
        url: Option<&str>,
    ) -> ApiResult<Link> {
        let conn = self.db();
        let job = load_job(&conn, id, View::Summary)?;
        if !job.is_party(me) {
            return Err(not_yours(&job));
        }
        if job.to != me.as_str() {
            return Err(ApiError::new(
                Code::NotYours,
                format!("only the recipient {} records the link of {id}", job.to),
                "Read it instead: GET /links?job=ID.",
            ));
        }
        let now = clock::now();
        conn.execute(
            "INSERT INTO links (job, repo, local_id, url, set_by, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT (job) DO UPDATE SET repo = ?2, local_id = ?3, url = ?4, set_by = ?5, updated_at = ?6",
            params![id.get(), repo, local_id, url, me.as_str(), now],
        )?;
        Ok(Link {
            job: id,
            repo: repo.to_owned(),
            local_id: local_id.to_owned(),
            url: url.map(str::to_owned),
            set_by: me.as_str().to_owned(),
            updated_at: now,
        })
    }

    /// Links of the caller's jobs (sent or received), or of one job.
    pub fn links(&self, me: &AgentName, job: Option<JobId>) -> ApiResult<Vec<Link>> {
        let conn = self.db();
        if let Some(id) = job {
            let j = load_job(&conn, id, View::Summary)?;
            if !j.is_party(me) {
                return Err(not_yours(&j));
            }
        }
        let mut stmt = conn.prepare_cached(
            "SELECT l.job, l.repo, l.local_id, l.url, l.set_by, l.updated_at FROM links l JOIN jobs j ON j.id = l.job \
             WHERE (j.from_agent = ?1 OR j.to_agent = ?1) AND (?2 IS NULL OR l.job = ?2) ORDER BY l.job LIMIT 1000",
        )?;
        let rows = stmt.query_map(params![me.as_str(), job.map(JobId::get)], |row| {
            Ok(Link {
                job: JobId::new(row.get(0)?),
                repo: row.get(1)?,
                local_id: row.get(2)?,
                url: row.get(3)?,
                set_by: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?;
        rows.map(|r| r.map_err(ApiError::from)).collect()
    }
}
