//! Columns that old databases lack, added when the store opens.

use super::*;

/// Databases made before notices, messages and reports lack `priority` and
/// `expects_reply`. Their tasks expected a reply all along, so they get `expects_reply = 1`.
pub(super) fn add_reply_columns(conn: &Connection) -> rusqlite::Result<()> {
    let present: i64 = conn.query_row(
        "SELECT count(*) FROM pragma_table_info('jobs') WHERE name = 'priority'",
        [],
        |row| row.get(0),
    )?;
    if present > 0 {
        return Ok(());
    }
    conn.execute_batch(
        "BEGIN;
         ALTER TABLE jobs ADD COLUMN priority TEXT NOT NULL DEFAULT 'normal';
         ALTER TABLE jobs ADD COLUMN expects_reply INTEGER NOT NULL DEFAULT 0;
         UPDATE jobs SET expects_reply = 1 WHERE kind = 'task';
         COMMIT;",
    )
}

/// Databases made before the model hint and capabilities lack those columns.
/// Both are nullable and null means "none", so old rows need no update.
pub(super) const HINT_COLUMNS: &[(&str, &str, &str)] = &[("jobs", "model", "TEXT"), ("agents", "capabilities", "TEXT")];
/// Databases made before roles lack `from_role`, `hops` and `parent`; old jobs
/// count as roots, and a null `from_role` means the job predates roles, so it is data.
pub(super) const ROLE_COLUMNS: &[(&str, &str, &str)] = &[
    ("jobs", "from_role", "TEXT"),
    ("jobs", "hops", "INTEGER NOT NULL DEFAULT 0"),
    ("jobs", "parent", "INTEGER"),
];
/// Databases made before the profile field lack it; null means the job names no profile.
pub(super) const PROFILE_COLUMNS: &[(&str, &str, &str)] = &[("jobs", "profile", "TEXT")];
/// Databases made before broadcasts lack `group_id`; null means the job was sent to one agent.
pub(super) const GROUP_COLUMNS: &[(&str, &str, &str)] = &[("jobs", "group_id", "INTEGER")];
/// Databases made before the limits field lack it; null means the job carries no limits.
pub(super) const LIMITS_COLUMNS: &[(&str, &str, &str)] = &[("jobs", "limits", "TEXT")];
/// Outside `SCHEMA` because an old database has no `group_id` until `GROUP_COLUMNS` adds it.
pub(super) const GROUP_INDEX: &str = "CREATE INDEX IF NOT EXISTS jobs_group ON jobs (group_id);";

/// Adds each `(table, column, declaration)` a database lacks. Every declaration
/// is nullable or has a default, so old rows need no update.
pub(super) fn add_columns(conn: &Connection, columns: &[(&str, &str, &str)]) -> rusqlite::Result<()> {
    for (table, column, declaration) in columns {
        let present: i64 = conn.query_row(
            "SELECT count(*) FROM pragma_table_info(?1) WHERE name = ?2",
            [table, column],
            |row| row.get(0),
        )?;
        if present == 0 {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {declaration};"))?;
        }
    }
    Ok(())
}
