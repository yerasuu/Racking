//! Reading jobs and attachments back from SQLite rows.

use super::*;

pub(super) fn bump_counter(conn: &Connection, name: &str) -> ApiResult<i64> {
    Ok(conn.query_row(
        "INSERT INTO counters (name, value) VALUES (?1, 1) \
         ON CONFLICT (name) DO UPDATE SET value = value + 1 RETURNING value",
        [name],
        |row| row.get(0),
    )?)
}

pub(super) fn load_job(conn: &Connection, id: JobId, view: View) -> ApiResult<Job> {
    let columns = match view {
        View::Full => JOB_COLUMNS,
        View::Summary => SUMMARY_COLUMNS,
        View::Preview => PREVIEW_COLUMNS,
    };
    let job = conn
        .query_row(
            &format!("SELECT {columns} FROM jobs WHERE id = ?1"),
            [id.get()],
            job_from_row,
        )
        .optional()?;
    let mut job = job.ok_or_else(|| not_found(id))?;
    job.attachments = load_attachments(conn, id)?;
    Ok(job)
}

pub(super) fn load_attachments(conn: &Connection, id: JobId) -> ApiResult<Vec<Attachment>> {
    let mut stmt = conn.prepare_cached("SELECT name, size, sha256 FROM attachments WHERE job = ?1 ORDER BY name")?;
    let rows = stmt.query_map([id.get()], |row| {
        Ok(Attachment {
            name: row.get(0)?,
            size: row.get(1)?,
            sha256: row.get(2)?,
        })
    })?;
    rows.map(|r| r.map_err(ApiError::from)).collect()
}

/// Text read back from our own database; a parse failure means corruption, not bad input.
pub(super) struct Parsed<T>(pub(super) T);

impl<T: FromStr<Err = String>> FromSql for Parsed<T> {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let text = value.as_str()?;
        text.parse()
            .map(Parsed)
            .map_err(|e: String| FromSqlError::Other(e.into()))
    }
}

/// JSON column, decoded with serde.
pub(super) struct JsonCol<T>(pub(super) T);

impl<T: for<'de> Deserialize<'de>> FromSql for JsonCol<T> {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        serde_json::from_str(value.as_str()?)
            .map(JsonCol)
            .map_err(|e| FromSqlError::Other(e.into()))
    }
}

pub(super) fn job_from_row(row: &Row<'_>) -> rusqlite::Result<Job> {
    Ok(Job {
        id: JobId::new(row.get(0)?),
        from: row.get(1)?,
        to: row.get(2)?,
        kind: row.get::<_, Parsed<Kind>>(3)?.0,
        title: row.get(4)?,
        body: row.get(5)?,
        body_size: row.get(6)?,
        tags: row.get::<_, JsonCol<Vec<String>>>(7)?.0,
        origin: row.get::<_, Option<JsonCol<Origin>>>(8)?.map(|c| c.0),
        reply_to: row.get::<_, Option<i64>>(9)?.map(JobId::new),
        outcome: row.get(10)?,
        reason: row.get(11)?,
        state: row.get::<_, Parsed<State>>(12)?.0,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        seq: row.get(15)?,
        updated_seq: row.get(16)?,
        priority: row.get::<_, Parsed<Priority>>(17)?.0,
        expects_reply: row.get(18)?,
        model: row.get(19)?,
        from_role: row.get(20)?,
        hops: row.get(21)?,
        parent: row.get::<_, Option<i64>>(22)?.map(JobId::new),
        profile: row.get(23)?,
        group: row.get(24)?,
        limits: row.get::<_, Option<JsonCol<Vec<String>>>>(25)?.map(|c| c.0),
        due_secs: row.get(26)?,
        receipts: Receipts {
            delivered_at: row.get(27)?,
            handoff_at: row.get(28)?,
            handoff_via: row.get(29)?,
            handoff_attempts: row.get(30)?,
            handoff_error: row.get(31)?,
            read_at: row.get(32)?,
            overdue_at: row.get(33)?,
            overdue_stage: row.get::<_, Option<Parsed<Stage>>>(34)?.map(|s| s.0),
            dead_at: row.get(35)?,
        },
        attachments: Vec::new(),
    })
}
