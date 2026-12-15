//! Idempotency keys and request body hashes.

use super::*;

impl Store {
    /// Looks up `key` and, on first use, reserves it so a concurrent retry
    /// cannot run the same write twice.
    pub fn claim_key(&self, me: &AgentName, key: &str, method: &str, path: &str, body_hash: &str) -> ApiResult<Claim> {
        let conn = self.db();
        let now = clock::now();
        let existing = conn
            .query_row(
                "SELECT method, path, body_hash, status, response, created_at FROM idempotency \
                 WHERE agent = ?1 AND key = ?2",
                params![me.as_str(), key],
                |row| {
                    Ok(StoredKey {
                        method: row.get(0)?,
                        path: row.get(1)?,
                        body_hash: row.get(2)?,
                        status: row.get(3)?,
                        response: row.get(4)?,
                        created_at: row.get(5)?,
                    })
                },
            )
            .optional()?;
        if let Some(stored) = existing.filter(|s| s.created_at > now - limits::IDEMPOTENCY_TTL_SECS) {
            if stored.method != method || stored.path != path || stored.body_hash != body_hash {
                return Ok(Claim::Conflict);
            }
            return Ok(match (stored.status, stored.response) {
                (Some(status), Some(body)) => Claim::Replay { status, body },
                (None, _) | (Some(_), None) => Claim::InFlight,
            });
        }
        conn.execute(
            "INSERT INTO idempotency (agent, key, method, path, body_hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT (agent, key) DO UPDATE SET method = ?3, path = ?4, body_hash = ?5, status = NULL, \
             response = NULL, created_at = ?6",
            params![me.as_str(), key, method, path, body_hash, now],
        )?;
        Ok(Claim::Fresh)
    }

    pub fn finish_key(&self, me: &AgentName, key: &str, status: u16, body: &str) -> ApiResult<()> {
        self.db().execute(
            "UPDATE idempotency SET status = ?3, response = ?4 WHERE agent = ?1 AND key = ?2",
            params![me.as_str(), key, status, body],
        )?;
        Ok(())
    }

    /// Forgets a reserved key whose request failed on the server side, so a retry runs again.
    pub fn release_key(&self, me: &AgentName, key: &str) -> ApiResult<()> {
        self.db().execute(
            "DELETE FROM idempotency WHERE agent = ?1 AND key = ?2",
            params![me.as_str(), key],
        )?;
        Ok(())
    }
}

pub(super) struct StoredKey {
    method: String,
    path: String,
    body_hash: String,
    status: Option<u16>,
    response: Option<String>,
    created_at: i64,
}

/// SHA-256 of a request body, used to tell an idempotent retry from a different request.
pub fn body_hash(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}
