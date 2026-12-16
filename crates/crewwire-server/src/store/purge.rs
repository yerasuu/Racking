//! Dropping expired idempotency records and closed jobs.

use super::*;

impl Store {
    /// Drops expired idempotency records and closed jobs past their retention,
    /// at most once an hour; called from request handling so no extra thread lives.
    pub fn purge_if_due(&self) {
        let now = clock::now();
        let last = self.last_purge.load(Ordering::Relaxed);
        if now - last < 3600
            || self
                .last_purge
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        match self.purge(now) {
            Ok(purged) => {
                for id in &purged.jobs {
                    self.remove_job_files(*id);
                }
                for id in &purged.uploads {
                    self.remove_part(*id);
                }
                if !purged.jobs.is_empty() || !purged.uploads.is_empty() {
                    tracing::info!(target: "crewwire::store", jobs = purged.jobs.len(), uploads = purged.uploads.len(), "purged closed jobs and idle uploads");
                }
            }
            Err(e) => tracing::warn!(target: "crewwire::store", error = %e.message, "purge failed"),
        }
        self.sweep_orphans(Duration::from_secs(limits::ORPHAN_AGE_SECS));
    }

    /// Deletes the rows past their retention; the caller removes their files.
    /// The sessions of a purged job go with it (`ON DELETE CASCADE`) and the
    /// orphan sweep removes their files.
    pub(super) fn purge(&self, now: i64) -> ApiResult<uploads::Purged> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM idempotency WHERE created_at <= ?1",
            [now - limits::IDEMPOTENCY_TTL_SECS],
        )?;
        let ids = {
            // A delivered notice, message or report that asked for no reply is as closed as a done task,
            // and so is any job its sender closed. One still `sent` waits for its reader, however old.
            let mut stmt = tx.prepare(
                "DELETE FROM jobs WHERE updated_at <= ?1 AND (state IN ('done', 'rejected', 'failed', 'answered') \
                 OR (state = 'received' AND kind IN ('message', 'notice', 'report') AND expects_reply = 0) \
                 OR dead_at IS NOT NULL) RETURNING id",
            )?;
            let rows = stmt.query_map([now - limits::CLOSED_JOB_TTL_SECS], |row| row.get(0).map(JobId::new))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let uploads = {
            let mut stmt = tx.prepare("DELETE FROM uploads WHERE updated_at <= ?1 RETURNING id")?;
            let rows = stmt.query_map([now - limits::UPLOAD_IDLE_SECS], |row| row.get(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        tx.commit()?;
        Ok(uploads::Purged { jobs: ids, uploads })
    }
}
